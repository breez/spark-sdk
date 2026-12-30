use std::collections::{HashMap, HashSet};

use bitcoin::{
    Amount, OutPoint, Psbt, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid, Weight, Witness,
    absolute::LockTime,
    psbt,
    secp256k1::constants::{MAX_SIGNATURE_SIZE, PUBLIC_KEY_SIZE, SCHNORR_SIGNATURE_SIZE},
    transaction::Version,
};
use tracing::{debug, trace, warn};

use crate::{
    services::ServiceError,
    tree::{TreeNode, TreeNodeId, TreeNodeStatus},
    utils::{
        fee_ladder::{refund_rung_tx, signed_key_path_vsize},
        transactions::{has_anchor, is_ephemeral_anchor_output},
    },
};

/// Returns a leaf's ancestor chain, root → leaf. The walk is purely structural:
/// it crosses a node whatever its status, because what the exit broadcasts is the
/// pre-signed transaction lineage, not the operator's label for it. An ancestor
/// that is `TransferLocked`, `RenewLocked` or under `Investigation` still holds an
/// unspent output whose `node_tx` every node below it spends. `Err(parent_id)`
/// names the first ancestor missing from `node_map` for the caller to re-fetch.
#[expect(clippy::implicit_hasher)]
pub fn walk_unilateral_exit_chain<'a>(
    node_map: &'a HashMap<TreeNodeId, TreeNode>,
    leaf: &'a TreeNode,
) -> Result<Vec<&'a TreeNode>, TreeNodeId> {
    let mut chain = Vec::new();
    let mut visited: HashSet<TreeNodeId> = HashSet::new();
    let mut current = leaf;
    loop {
        // Cycle guard on semi-trusted parent ids. Returning an id already in the
        // map is how a caller tells a cycle from a missing parent.
        if !visited.insert(current.id.clone()) {
            return Err(current.id.clone());
        }
        chain.push(current);
        let Some(parent_node_id) = &current.parent_node_id else {
            break;
        };
        let Some(parent) = node_map.get(parent_node_id) else {
            return Err(parent_node_id.clone());
        };
        current = parent;
    }
    chain.reverse();
    Ok(chain)
}

/// A funding UTXO for CPFP fee-bumping.
#[derive(Clone, Debug)]
pub struct CpfpInput {
    pub outpoint: OutPoint,
    pub witness_utxo: TxOut,
    /// Upper bound on the signed weight: fees size from it, so a shorter real
    /// signature overpays slightly, never underpays.
    pub signed_input_weight: u64,
}

pub struct CpfpChild {
    pub psbt: Psbt,
    pub change_input: CpfpInput,
    pub fee_sat: u64,
}

/// How funding UTXOs pay the CPFP children of a unilateral exit: which of a
/// leaf's CPFP parents share one funding UTXO.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CpfpFundingStrategy {
    /// One UTXO per branch. Each child after the first has the change of the one
    /// before it as its funding input, and the sweep spends the change of the
    /// last.
    #[default]
    PerBranch,
    /// One UTXO per fee-bumped transaction. No child has another's output as an
    /// input, so each can be signed at any fee rate without knowing the others.
    /// The sweep spends none of their change, so it stays valid whichever of
    /// them the caller broadcasts.
    PerNode,
}

/// A transaction of the exit that needs a CPFP child: a node's `node_tx` or a
/// leaf's `refund_tx`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpfpParent {
    pub txid: Txid,
    pub weight: Weight,
}

/// CPFP parents funded from one UTXO, ordered root to leaf. The inputs of the
/// first parent's CPFP child are the chain's funding, and the input of each
/// later CPFP child is the change output of the CPFP child before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpfpChain {
    pub parents: Vec<CpfpParent>,
    /// Whether the sweep spends the change of the chain's last CPFP child.
    pub sweep_change: bool,
}

impl CpfpChain {
    /// Each parent with the weight of its CPFP child's funding inputs: `first`
    /// for the first parent, `change` for each later one.
    fn input_weights(
        &self,
        first: Weight,
        change: Weight,
    ) -> impl Iterator<Item = (&CpfpParent, Weight)> + '_ {
        self.parents
            .iter()
            .enumerate()
            .map(move |(i, parent)| (parent, if i == 0 { first } else { change }))
    }

    /// The fees of the chain's CPFP children, for funding of the kind `params`
    /// describes.
    fn cpfp_fee(&self, params: &UnilateralExitLeafCostParams) -> u64 {
        self.input_weights(
            params.initial_cpfp_input_weight,
            params.single_cpfp_input_weight,
        )
        .map(|(parent, input_weight)| {
            compute_cpfp_package_fee(
                parent.weight,
                input_weight,
                params.change_script_len,
                params.fee_rate_sat_per_kw,
            )
        })
        .fold(0u64, u64::saturating_add)
    }

    /// The least value of the one UTXO from which [`build_cpfp_child`] builds every
    /// CPFP child of the chain. The first child has inputs of `first_input_weight`,
    /// and each later one the change of the child before it, of
    /// `change_input_weight`.
    fn floor_sat(
        &self,
        first_input_weight: Weight,
        change_input_weight: Weight,
        change_script_len: usize,
        change_dust_limit: u64,
        fee_rate_sat_per_kw: u64,
    ) -> u64 {
        let children: Vec<CpfpChildFloor> = self
            .input_weights(first_input_weight, change_input_weight)
            .map(|(parent, input_weight)| {
                cpfp_child_floor(
                    parent.weight,
                    input_weight,
                    change_script_len,
                    change_dust_limit,
                    fee_rate_sat_per_kw,
                )
            })
            .collect();
        // Every child pays its fee, and the last one also leaves a change at the
        // dust limit.
        children.split_last().map_or(0, |(last, earlier)| {
            earlier
                .iter()
                .map(|child| child.fee_sat)
                .fold(last.required_sat, u64::saturating_add)
        })
    }

    /// The weight whose fee the chain's CPFP children pay. The first child has
    /// inputs of `first_input_weight`, and each later one the change of the
    /// child before it, of `change_input_weight`.
    fn package_weight(
        &self,
        first_input_weight: Weight,
        change_input_weight: Weight,
        change_script_len: usize,
    ) -> Weight {
        self.input_weights(first_input_weight, change_input_weight)
            .fold(Weight::ZERO, |total, (parent, input_weight)| {
                weight_sum([
                    total,
                    cpfp_package_weight(parent.weight, input_weight, change_script_len),
                ])
            })
    }
}

/// A chain and the UTXOs that are the inputs of its first CPFP child.
#[derive(Clone, Debug)]
pub struct CpfpFunding {
    pub chain: CpfpChain,
    pub inputs: Vec<CpfpInput>,
}

impl CpfpFunding {
    fn value_sat(&self) -> u64 {
        self.inputs
            .iter()
            .map(|input| input.witness_utxo.value.to_sat())
            .fold(0u64, u64::saturating_add)
    }

    /// The least total value of the inputs from which [`build_cpfp_child`] builds
    /// every CPFP child of the chain. The first child has all of the inputs, and
    /// every change output has the script and signed weight of the first input.
    /// `None` without inputs.
    fn required_sat(&self, fee_rate_sat_per_kw: u64) -> Option<u64> {
        let first = self.inputs.first()?;
        let all_inputs = self
            .inputs
            .iter()
            .map(|input| input.signed_input_weight)
            .fold(0u64, u64::saturating_add);
        let script = &first.witness_utxo.script_pubkey;
        Some(self.chain.floor_sat(
            Weight::from_wu(all_inputs),
            Weight::from_wu(first.signed_input_weight),
            script.len(),
            script.minimal_non_dust().to_sat(),
            fee_rate_sat_per_kw,
        ))
    }
}

#[derive(Clone, Debug)]
pub struct UnilateralExitPlan {
    pub selected_leaves: Vec<UnilateralExitSelectedLeaf>,
    /// Set when the inputs can't be split over the chains; one output per chain.
    pub fan_out_psbt: Option<psbt::Psbt>,
    /// Every chain of the exit, in the order of the selected leaves, with the
    /// inputs of its first CPFP child.
    pub funding: Vec<CpfpFunding>,
    /// The exit tree, keyed by node id. Every selected leaf's full ancestor chain
    /// is present, so the build resolves offline without re-fetching.
    pub tree_nodes: HashMap<TreeNodeId, TreeNode>,
}

/// What of an exit's tree is on-chain. Resolved before the exit is funded, and
/// everything an exit does follows from it: a node already there is not built
/// again, a refund already there is not built again and its output is what the
/// sweep pulls from, and the builder spends the funding on the CPFP children of
/// the transactions that still get one.
///
/// Ordered by id, so the same chain gives the same state.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ExitChainState {
    pub nodes: Vec<ConfirmedExitNode>,
    pub refunds: Vec<ExitRefund>,
    /// Leaves whose cpfp lineage was taken on-chain by a transaction the exit
    /// cannot continue from.
    pub stopped_leaves: Vec<TreeNodeId>,
    /// Nodes whose own lookup failed. Their state is unknown, not absent.
    pub unverified_nodes: Vec<TreeNodeId>,
    /// Nodes taken to be confirmed on the operators' word because the chain
    /// could not be read. Their spend is invisible, so anything built over them
    /// risks double-spending an output already gone.
    pub unverifiable_confirmed_nodes: Vec<TreeNodeId>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ConfirmedExitNode {
    pub node_id: TreeNodeId,
    pub confirmed_by: ExitNodeConfirmation,
    /// The block it is in, where that is known. A relative timelock counts from
    /// this height, so a caller holding it can tell when a child of this node
    /// can go out. Unknown for a node put in a block by a descendant's
    /// confirmation rather than read directly.
    pub block_height: Option<u32>,
}

/// Which of a node's two pre-signed spends took it on-chain. The cpfp one is
/// fee-bumped by a child; the direct one pays its own fee, and a leaf that went
/// out that way is refunded by its `direct_refund_tx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ExitNodeConfirmation {
    Cpfp,
    Direct,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ExitRefund {
    pub leaf_id: TreeNodeId,
    pub state: ExitRefundState,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum ExitRefundState {
    /// On-chain with its output still there to sweep. A sweep sitting unconfirmed
    /// in the mempool leaves the refund here, so that sweep is rebuilt rather
    /// than dropped.
    OnChain {
        tx: Transaction,
        vout: u32,
        value: u64,
        block_height: Option<u32>,
    },
    /// Spent by a confirmed transaction: the sweep landed.
    Swept,
}

impl ExitChainState {
    /// Whether this node's transaction is on-chain.
    #[must_use]
    pub fn has_node(&self, node_id: &TreeNodeId) -> bool {
        self.nodes.iter().any(|node| node.node_id == *node_id)
    }

    /// Whether this leaf's refund is on-chain, swept or not: either way it is
    /// not built again.
    #[must_use]
    pub fn has_refund(&self, leaf_id: &TreeNodeId) -> bool {
        self.refunds.iter().any(|refund| refund.leaf_id == *leaf_id)
    }

    /// Whether the scan recorded this leaf's node as confirmed by its direct tx.
    fn went_direct(&self, leaf_id: &TreeNodeId) -> bool {
        self.nodes.iter().any(|node| {
            node.node_id == *leaf_id && node.confirmed_by == ExitNodeConfirmation::Direct
        })
    }

    /// Whether nothing is left of this leaf's exit: its refund was swept, or its
    /// branch was taken by a spend the exit cannot continue from and no refund
    /// surfaced.
    #[must_use]
    pub fn is_finished(&self, leaf_id: &TreeNodeId) -> bool {
        match self.refunds.iter().find(|r| r.leaf_id == *leaf_id) {
            Some(refund) => matches!(refund.state, ExitRefundState::Swept),
            None => self.stopped_leaves.contains(leaf_id),
        }
    }
}

/// Selects which leaves to exit and assigns the funding inputs to their CPFP
/// chains. Never fetches: works offline as long as `tree_nodes` holds each
/// selected leaf's full ancestor chain.
#[expect(clippy::too_many_arguments, clippy::implicit_hasher)]
pub fn plan_unilateral_exit(
    tree_nodes: HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    filter: UnilateralExitLeafFilter,
    inputs: Vec<CpfpInput>,
    funding_strategy: CpfpFundingStrategy,
    fee_rate_sat_per_kw: u64,
    destination_script_len: usize,
    on_chain: &ExitChainState,
) -> Result<UnilateralExitPlan, ServiceError> {
    if leaf_ids.is_empty() {
        return Ok(UnilateralExitPlan {
            selected_leaves: vec![],
            fan_out_psbt: None,
            funding: vec![],
            tree_nodes,
        });
    }

    // Without inputs no CPFP child is built, so the weight is not used.
    let input_weight = Weight::from_wu(inputs.first().map_or(0, |i| i.signed_input_weight));
    let change_dust_limit = inputs.first().map_or(0, |i| {
        i.witness_utxo.script_pubkey.minimal_non_dust().to_sat()
    });
    let params = UnilateralExitLeafCostParams {
        initial_cpfp_input_weight: input_weight,
        single_cpfp_input_weight: input_weight,
        change_script_len: inputs
            .first()
            .map_or(0, |i| i.witness_utxo.script_pubkey.len()),
        change_dust_limit,
        destination_script_len,
        fee_rate_sat_per_kw,
        funding_strategy,
    };

    let selected =
        evaluate_unilateral_exit_leaf_costs(&tree_nodes, leaf_ids, &params, filter, on_chain)?;
    let entries: Vec<FundingEntry> = selected
        .iter()
        .flat_map(|leaf| leaf.funding.iter().cloned())
        .collect();
    let (funding, fan_out_psbt) =
        fund_chains(entries, inputs, fee_rate_sat_per_kw, change_dust_limit)?;

    let plan = UnilateralExitPlan {
        selected_leaves: selected,
        fan_out_psbt,
        funding,
        tree_nodes,
    };
    debug!(
        selected_leaves = plan.selected_leaves.len(),
        chains = plan.funding.len(),
        has_fan_out = plan.fan_out_psbt.is_some(),
        tree_nodes = plan.tree_nodes.len(),
        ?funding_strategy,
        "plan_unilateral_exit: planned"
    );
    Ok(plan)
}

/// A chain of a selected leaf and the least value of the one UTXO that funds it.
#[derive(Clone, Debug)]
pub struct FundingEntry {
    pub leaf_id: TreeNodeId,
    pub chain: CpfpChain,
    /// The fees of the chain's CPFP children plus a last change at the dust
    /// limit. On the leaf's last chain whose change the sweep spends, also the
    /// leaf's share of the sweep fee, which ends up in that change.
    pub amount_sat: u64,
    /// The weight whose fee `amount_sat` pays: the chain's transactions and
    /// their CPFP children, and on that chain also the leaf's share of the
    /// sweep.
    pub weight: Weight,
}

/// Assigns the inputs to the chains. A single chain gets every input. Several
/// chains each get inputs of their own when [`assign_inputs`] finds such a split,
/// and otherwise one output each of a fan-out that has every input.
fn fund_chains(
    entries: Vec<FundingEntry>,
    inputs: Vec<CpfpInput>,
    fee_rate_sat_per_kw: u64,
    change_dust_limit: u64,
) -> Result<(Vec<CpfpFunding>, Option<psbt::Psbt>), ServiceError> {
    if entries.is_empty() {
        return Ok((Vec::new(), None));
    }
    if inputs.is_empty() {
        return Err(ServiceError::InvalidInput(
            "At least one funding input is required".to_string(),
        ));
    }
    if let [entry] = entries.as_slice() {
        // The sweep pays its fee from the value it sweeps, so the floor is what
        // build_cpfp_child needs: the chain's CPFP fees on these inputs, and dust.
        let funding = CpfpFunding {
            chain: entry.chain.clone(),
            inputs,
        };
        let required = funding
            .required_sat(fee_rate_sat_per_kw)
            .unwrap_or_default();
        if funding.value_sat() < required {
            return Err(ServiceError::InsufficientCpfpBudget {
                required_sat: required,
            });
        }
        return Ok((vec![funding], None));
    }
    if let Some(funding) = assign_inputs(&inputs, &entries, fee_rate_sat_per_kw) {
        return Ok((funding, None));
    }

    let amounts: Vec<u64> = entries.iter().map(|entry| entry.amount_sat).collect();
    let surplus_weights: Vec<u64> = amounts
        .iter()
        .map(|amount| amount.saturating_sub(change_dust_limit))
        .collect();
    let (psbt, outputs) = build_fan_out(&inputs, &amounts, &surplus_weights, fee_rate_sat_per_kw)?;
    let funding = entries
        .into_iter()
        .zip(outputs)
        .map(|(entry, output)| CpfpFunding {
            chain: entry.chain,
            inputs: vec![output],
        })
        .collect();
    Ok((funding, Some(psbt)))
}

/// Splits the inputs over the entries' chains so that each chain has inputs of
/// its own and the exit needs no fan-out. Greedy: gives the entry with the
/// largest amount the largest inputs until they cover it, keeping one input back
/// for each entry still without any. Returned in the order of `entries`. `None`
/// when the split leaves a chain short of what [`build_cpfp_child`] needs.
fn assign_inputs(
    inputs: &[CpfpInput],
    entries: &[FundingEntry],
    fee_rate_sat_per_kw: u64,
) -> Option<Vec<CpfpFunding>> {
    if inputs.len() < entries.len() {
        return None;
    }
    let mut largest_first: Vec<&CpfpInput> = inputs.iter().collect();
    largest_first.sort_by(|a, b| {
        b.witness_utxo
            .value
            .cmp(&a.witness_utxo.value)
            .then_with(|| a.outpoint.cmp(&b.outpoint))
    });
    let mut remaining = largest_first.into_iter();
    // The planner orders equal amounts by the weight whose fee they pay, before
    // the leaf id. At a zero fee rate every amount is the dust limit, and the
    // planner then pairs the inputs as it does at other rates, apart from
    // rounding.
    let mut largest_amount_first: Vec<(usize, &FundingEntry)> =
        entries.iter().enumerate().collect();
    largest_amount_first.sort_by(|(_, a), (_, b)| {
        b.amount_sat
            .cmp(&a.amount_sat)
            .then_with(|| b.weight.cmp(&a.weight))
            .then_with(|| a.leaf_id.cmp(&b.leaf_id))
            .then_with(|| {
                let first_txid = |chain: &CpfpChain| chain.parents.first().map(|p| p.txid);
                first_txid(&a.chain).cmp(&first_txid(&b.chain))
            })
    });

    let mut assigned: Vec<(usize, CpfpFunding)> = Vec::with_capacity(entries.len());
    for (position, (index, entry)) in largest_amount_first.into_iter().enumerate() {
        let entries_left_after = entries.len().saturating_sub(position.saturating_add(1));
        let mut chain_inputs: Vec<CpfpInput> = Vec::new();
        let mut sum: u64 = 0;
        while sum < entry.amount_sat {
            if remaining.len() <= entries_left_after {
                return None;
            }
            let input = remaining.next()?;
            sum = sum.saturating_add(input.witness_utxo.value.to_sat());
            chain_inputs.push(input.clone());
        }
        assigned.push((
            index,
            CpfpFunding {
                chain: entry.chain.clone(),
                inputs: chain_inputs,
            },
        ));
    }
    assigned.sort_by_key(|(index, _)| *index);
    let funding: Vec<CpfpFunding> = assigned.into_iter().map(|(_, funding)| funding).collect();
    funding
        .iter()
        .all(|f| {
            f.required_sat(fee_rate_sat_per_kw)
                .is_some_and(|required| f.value_sat() >= required)
        })
        .then_some(funding)
}

/// A chain-independent unilateral-exit quote: which leaves would exit and the
/// funding they need, sized from the funding kind's weight with no actual UTXOs.
pub struct UnilateralExitQuote {
    pub selected_leaves: Vec<UnilateralExitSelectedLeaf>,
    /// The requested leaves the quote leaves out.
    pub skipped_leaves: Vec<UnilateralExitSkippedLeaf>,
    /// Funding to avoid a fan-out: (leaf id, minimum sats), one entry per
    /// branch, or under per-node funding one per fee-bumped transaction. Only
    /// the transactions that still get a CPFP child are funded.
    pub per_branch_funding: Vec<(TreeNodeId, u64)>,
    pub single_utxo_funding_sat: u64,
    /// CPFP children's fees, paid by the funding UTXOs.
    pub cpfp_fee_sat: u64,
    /// The fan-out's fee, paid by the funding UTXO. Zero for a single entry.
    pub fanout_fee_sat: u64,
    /// The fees paid out of the leaves' value before the sweep: the sum of each
    /// selected leaf's `refund_fee`.
    pub refund_fee_sat: u64,
    /// The sweep's fee, paid out of the value being swept rather than by the
    /// funding.
    pub sweep_fee_sat: u64,
    /// `cpfp_fee_sat + fanout_fee_sat + refund_fee_sat + sweep_fee_sat`.
    pub total_fee_sat: u64,
}

pub struct UnilateralExitSkippedLeaf {
    pub id: TreeNodeId,
    pub value: u64,
    pub reason: UnilateralExitSkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnilateralExitSkipReason {
    /// Its exit costs at least the value of its refund.
    Unprofitable,
    /// It cannot be exited, for the reason given.
    Unexitable(String),
}

/// Like [`plan_unilateral_exit`] but sizes fees from a funding kind's weight with no actual
/// UTXOs and never rejects on budget: it only reports the funding required.
#[expect(clippy::too_many_arguments, clippy::implicit_hasher)]
pub fn quote_unilateral_exit(
    tree_nodes: &HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    filter: UnilateralExitLeafFilter,
    funding_input_weight: u64,
    funding_output_script_len: usize,
    change_dust_limit: u64,
    funding_strategy: CpfpFundingStrategy,
    fee_rate_sat_per_kw: u64,
    destination_script_len: usize,
    on_chain: &ExitChainState,
) -> Result<UnilateralExitQuote, ServiceError> {
    let params = UnilateralExitLeafCostParams {
        initial_cpfp_input_weight: Weight::from_wu(funding_input_weight),
        single_cpfp_input_weight: Weight::from_wu(funding_input_weight),
        change_script_len: funding_output_script_len,
        change_dust_limit,
        destination_script_len,
        fee_rate_sat_per_kw,
        funding_strategy,
    };

    let selected =
        evaluate_unilateral_exit_leaf_costs(tree_nodes, leaf_ids, &params, filter, on_chain)?;
    let skipped_leaves = leaf_ids
        .iter()
        .filter(|id| !selected.iter().any(|leaf| leaf.id == **id))
        .filter_map(|id| {
            let leaf = tree_nodes.get(id)?;
            let reason = match exit_transactions(tree_nodes, leaf, on_chain) {
                Ok(_) => UnilateralExitSkipReason::Unprofitable,
                Err(reason) => UnilateralExitSkipReason::Unexitable(reason),
            };
            Some(UnilateralExitSkippedLeaf {
                id: id.clone(),
                value: leaf.value,
                reason,
            })
        })
        .collect();
    if selected.is_empty() {
        return Ok(UnilateralExitQuote {
            selected_leaves: vec![],
            skipped_leaves,
            per_branch_funding: vec![],
            single_utxo_funding_sat: 0,
            cpfp_fee_sat: 0,
            fanout_fee_sat: 0,
            refund_fee_sat: 0,
            sweep_fee_sat: 0,
            total_fee_sat: 0,
        });
    }

    let per_branch_funding: Vec<(TreeNodeId, u64)> = selected
        .iter()
        .flat_map(|leaf| &leaf.funding)
        .map(|entry| (entry.leaf_id.clone(), entry.amount_sat))
        .collect();
    let leaves_total: u64 = per_branch_funding
        .iter()
        .map(|(_, sat)| *sat)
        .fold(0u64, u64::saturating_add);
    let cpfp_fee_sat: u64 = selected
        .iter()
        .map(|l| l.cpfp_cost)
        .fold(0u64, u64::saturating_add);
    let refund_fee_sat: u64 = selected
        .iter()
        .map(|l| l.refund_fee)
        .fold(0u64, u64::saturating_add);
    // Each leaf's sweep share is the marginal cost of adding its input, so the
    // shares telescope to the fee of the one sweep that spends all of them.
    let sweep_fee_sat: u64 = selected
        .iter()
        .map(|l| l.estimated_cost.saturating_sub(l.cpfp_cost))
        .fold(0u64, u64::saturating_add);

    let fanout_fee_sat = if per_branch_funding.len() <= 1 {
        0
    } else {
        fan_out_fee(
            Weight::from_wu(funding_input_weight),
            funding_output_script_len,
            per_branch_funding.len(),
            fee_rate_sat_per_kw,
        )
    };

    Ok(UnilateralExitQuote {
        single_utxo_funding_sat: leaves_total.saturating_add(fanout_fee_sat),
        total_fee_sat: cpfp_fee_sat
            .saturating_add(fanout_fee_sat)
            .saturating_add(refund_fee_sat)
            .saturating_add(sweep_fee_sat),
        selected_leaves: selected,
        skipped_leaves,
        per_branch_funding,
        cpfp_fee_sat,
        fanout_fee_sat,
        refund_fee_sat,
        sweep_fee_sat,
    })
}

/// `tx`'s relative CSV timelock in blocks, or `None` when it has no block-based
/// relative timelock.
pub fn csv_timelock(tx: &Transaction) -> Option<u32> {
    tx.input
        .iter()
        .filter_map(|input| match input.sequence.to_relative_lock_time()? {
            bitcoin::relative::LockTime::Blocks(h) => {
                let v = u32::from(h.value());
                (v > 0).then_some(v)
            }
            bitcoin::relative::LockTime::Time(_) => None,
        })
        .max()
}

pub fn p2tr_key_path_input_weight() -> Weight {
    input_segwit_weight(&[SCHNORR_SIGNATURE_SIZE])
}

pub fn p2wpkh_input_weight() -> Weight {
    input_segwit_weight(&[MAX_SIGNATURE_SIZE, PUBLIC_KEY_SIZE])
}

#[derive(Debug, Clone)]
pub struct UnilateralExitSelectedLeaf {
    pub id: TreeNodeId,
    pub value: u64,
    /// Marginal exit cost (CPFP fees + sweep input fee). Order-dependent: a shared
    /// ancestor is charged to the first selected leaf reaching it, not a fair share.
    pub estimated_cost: u64,
    /// CPFP package fees only, without the sweep input fee: the physical funding
    /// floor, since the sweep is paid from the swept value rather than the funding
    /// UTXO. Always `<= estimated_cost`.
    pub cpfp_cost: u64,
    /// The fees paid out of the leaf's value before the sweep: its value less
    /// the value of its refund, where a direct transaction's output is its input
    /// less its fee, plus the fee of the child of a refund without an anchor.
    pub refund_fee: u64,
    /// Its CPFP parents grouped into chains, each with the value of the UTXO that
    /// funds it. The parents are its refund, when a CPFP child pays the refund's
    /// fee, and each node above it that is neither on-chain in the scan's state
    /// nor a CPFP parent of an earlier leaf. Empty when no transaction of the
    /// leaf's exit still gets a CPFP child.
    pub funding: Vec<FundingEntry>,
}

pub struct UnilateralExitLeafCostParams {
    /// Weight of the first CPFP child's inputs in a leaf's chain.
    pub initial_cpfp_input_weight: Weight,
    /// Weight of each subsequent child's single (chained-change) input.
    pub single_cpfp_input_weight: Weight,
    pub change_script_len: usize,
    /// The least value of a change output to the funding script.
    pub change_dust_limit: u64,
    pub destination_script_len: usize,
    pub fee_rate_sat_per_kw: u64,
    /// How the leaf's CPFP parents are grouped into chains.
    pub funding_strategy: CpfpFundingStrategy,
}

/// Signed weight of one input with the given witness-element lengths.
/// `TxIn::segwit_weight` counts the empty-witness `00` varint even for a
/// witness-less input, matching `SegWit` serialization.
fn input_segwit_weight(witness_element_lens: &[usize]) -> Weight {
    let mut witness = Witness::new();
    for &len in witness_element_lens {
        witness.push(vec![0u8; len]);
    }
    TxIn {
        witness,
        ..Default::default()
    }
    .segwit_weight()
}

fn anchor_input_weight() -> Weight {
    input_segwit_weight(&[])
}

/// `SegWit` transaction overhead. A zero-input tx still serializes in `SegWit`
/// format, so its weight already includes the marker + flag every CPFP,
/// fan-out, and sweep tx carries.
fn tx_overhead_weight() -> Weight {
    Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![],
        output: vec![],
    }
    .weight()
}

fn output_weight(script_len: usize) -> Weight {
    TxOut {
        value: Amount::ZERO,
        script_pubkey: ScriptBuf::from_bytes(vec![0u8; script_len]),
    }
    .weight()
}

/// The weights summed. `Weight` has no saturating addition of its own.
fn weight_sum<const N: usize>(weights: [Weight; N]) -> Weight {
    Weight::from_wu(
        weights
            .iter()
            .map(|w| w.to_wu())
            .fold(0, u64::saturating_add),
    )
}

fn fee_sat(fee_rate_sat_per_kw: u64, weight: Weight) -> u64 {
    fee_rate_sat_per_kw
        .saturating_mul(weight.to_wu())
        .div_ceil(1000)
}

/// Fee for a parent-child CPFP pair: the child pays for both, since the parent
/// carries no fee of its own (it spends via an ephemeral anchor).
pub fn compute_cpfp_package_fee(
    parent_weight: Weight,
    cpfp_input_weight: Weight,
    change_script_len: usize,
    fee_rate_sat_per_kw: u64,
) -> u64 {
    fee_sat(
        fee_rate_sat_per_kw,
        cpfp_package_weight(parent_weight, cpfp_input_weight, change_script_len),
    )
}

/// The weight of a parent and its CPFP child, whose fee the child pays.
fn cpfp_package_weight(
    parent_weight: Weight,
    cpfp_input_weight: Weight,
    change_script_len: usize,
) -> Weight {
    weight_sum([
        parent_weight,
        cpfp_input_weight,
        anchor_input_weight(),
        output_weight(change_script_len),
        tx_overhead_weight(),
    ])
}

/// The fee of a CPFP child and the least value of its funding inputs.
struct CpfpChildFloor {
    fee_sat: u64,
    required_sat: u64,
}

/// The CPFP child of a parent of `parent_weight` whose funding inputs weigh
/// `input_weight` and whose change output has a script of `change_script_len`
/// bytes: its fee, and the least value of its inputs, which is that fee plus a
/// change of `change_dust_limit`.
fn cpfp_child_floor(
    parent_weight: Weight,
    input_weight: Weight,
    change_script_len: usize,
    change_dust_limit: u64,
    fee_rate_sat_per_kw: u64,
) -> CpfpChildFloor {
    let fee_sat = compute_cpfp_package_fee(
        parent_weight,
        input_weight,
        change_script_len,
        fee_rate_sat_per_kw,
    );
    CpfpChildFloor {
        fee_sat,
        required_sat: fee_sat.saturating_add(change_dust_limit),
    }
}

/// The child that pays a refund's fee when the refund has no P2A anchor: it
/// spends the refund's output back to the same key, so the fee comes out of the
/// leaf rather than out of the funding. Unsigned: only the leaf key can sign it.
#[derive(Clone, Debug)]
pub struct AnchorlessRefundChild {
    pub tx: Transaction,
    pub fee_sat: u64,
}

/// Fee for an anchorless refund plus the child that pays for it.
#[must_use]
pub fn anchorless_refund_package_fee(refund_tx: &Transaction, fee_rate_sat_per_kw: u64) -> u64 {
    let value = refund_tx.output.first().map_or(0, |out| out.value.to_sat());
    let child = refund_rung_tx(refund_tx, value);
    let child_weight = Weight::from_vb_unchecked(signed_key_path_vsize(&child));
    fee_sat(
        fee_rate_sat_per_kw,
        weight_sum([refund_tx.weight(), child_weight]),
    )
}

/// Builds the child that pays `refund_tx`'s fee out of its own output. Errors
/// when what is left after the fee would be dust.
pub fn build_anchorless_refund_child(
    refund_tx: &Transaction,
    fee_rate_sat_per_kw: u64,
) -> Result<AnchorlessRefundChild, ServiceError> {
    let output = refund_tx
        .output
        .first()
        .ok_or_else(|| ServiceError::ValidationError("Refund has no outputs".to_string()))?;
    let value = output.value.to_sat();
    let fee_sat = anchorless_refund_package_fee(refund_tx, fee_rate_sat_per_kw);
    let output_value = value
        .checked_sub(fee_sat)
        .filter(|v| *v >= output.script_pubkey.minimal_non_dust().to_sat())
        .ok_or_else(|| {
            ServiceError::ValidationError(format!(
                "Refund of {value} sats cannot pay its own fee of {fee_sat} sats"
            ))
        })?;
    Ok(AnchorlessRefundChild {
        tx: refund_rung_tx(refund_tx, output_value),
        fee_sat,
    })
}

/// Fee for the sweep. The caller passes the total input weight directly because
/// the sweep mixes P2TR refund inputs and external CPFP-change inputs.
pub fn compute_sweep_fee(
    total_input_weight: Weight,
    destination_script_len: usize,
    fee_rate_sat_per_kw: u64,
) -> u64 {
    fee_sat(
        fee_rate_sat_per_kw,
        sweep_weight(total_input_weight, destination_script_len),
    )
}

fn sweep_weight(total_input_weight: Weight, destination_script_len: usize) -> Weight {
    weight_sum([
        total_input_weight,
        output_weight(destination_script_len),
        tx_overhead_weight(),
    ])
}

fn fan_out_weight(
    total_input_weight: Weight,
    output_script_len: usize,
    output_count: usize,
) -> Weight {
    let outputs = output_weight(output_script_len)
        .to_wu()
        .saturating_mul(output_count as u64);
    weight_sum([
        total_input_weight,
        Weight::from_wu(outputs),
        tx_overhead_weight(),
    ])
}

/// Fee for a fan-out (no change output).
pub fn fan_out_fee(
    total_input_weight: Weight,
    output_script_len: usize,
    output_count: usize,
    fee_rate_sat_per_kw: u64,
) -> u64 {
    fee_sat(
        fee_rate_sat_per_kw,
        fan_out_weight(total_input_weight, output_script_len, output_count),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnilateralExitLeafFilter {
    /// Keep every requested leaf, even when its exit cost exceeds the value of
    /// its refund.
    All,
    /// Keep only leaves whose refund's value strictly exceeds their marginal
    /// exit cost.
    ProfitableOnly,
}

fn is_unilaterally_exitable(status: TreeNodeStatus) -> bool {
    match status {
        // A direct tx took the leaf's funds on-chain, into an output none of its
        // own transactions spends.
        TreeNodeStatus::WatchtowerExited | TreeNodeStatus::WatchtowerExitRecovered => false,
        // Any other status is the operators' label for the leaf: the chain
        // settles whether its stored transactions still exit it.
        TreeNodeStatus::Creating
        | TreeNodeStatus::Available
        | TreeNodeStatus::FrozenByIssuer
        | TreeNodeStatus::TransferLocked
        | TreeNodeStatus::SplitLocked
        | TreeNodeStatus::Splitted
        | TreeNodeStatus::Aggregated
        | TreeNodeStatus::OnChain
        | TreeNodeStatus::Exited
        | TreeNodeStatus::AggregateLock
        | TreeNodeStatus::Investigation
        | TreeNodeStatus::Lost
        | TreeNodeStatus::Reimbursed
        | TreeNodeStatus::RenewLocked
        | TreeNodeStatus::ParentExited
        | TreeNodeStatus::Consolidated
        | TreeNodeStatus::Returned
        | TreeNodeStatus::Unknown => true,
    }
}

/// A leaf the caller named ([`UnilateralExitLeafFilter::All`]) that can't be exited is an
/// error; under [`UnilateralExitLeafFilter::ProfitableOnly`] it is warned and skipped.
fn report_unexitable(
    filter: UnilateralExitLeafFilter,
    leaf_id: &TreeNodeId,
    reason: &str,
) -> Result<(), ServiceError> {
    if filter == UnilateralExitLeafFilter::All {
        return Err(ServiceError::ValidationError(format!(
            "Leaf {leaf_id} cannot be exited: {reason}"
        )));
    }
    warn!("Leaf {leaf_id} cannot be exited: {reason}; skipping");
    Ok(())
}

/// How the builder pays the fee of a leaf's refund.
enum RefundFee<'a> {
    /// It builds nothing for the refund: the refund is on-chain, is the direct
    /// refund, which pays its own fee, or the branch is stopped.
    None,
    /// A CPFP child spends the refund's anchor, paid by the funding.
    Cpfp(&'a Transaction),
    /// The refund has no anchor: a child spending its output pays the fee out of
    /// the leaf.
    Anchorless(&'a Transaction),
}

/// The transactions of `leaf`'s exit that the builder still builds a child for,
/// or why the leaf cannot be exited. They are the refund, when it gets a child,
/// and the nodes that the scan did not record as on-chain, which get a CPFP one.
fn exit_transactions<'a>(
    tree_nodes: &'a HashMap<TreeNodeId, TreeNode>,
    leaf: &'a TreeNode,
    on_chain: &ExitChainState,
) -> Result<(RefundFee<'a>, Vec<&'a TreeNode>), String> {
    if !is_unilaterally_exitable(leaf.status) {
        return Err(format!("a {} leaf has no unilateral exit", leaf.status));
    }
    let Some(refund_tx) = &leaf.refund_tx else {
        return Err("no refund transaction".to_string());
    };
    let ancestors = walk_unilateral_exit_chain(tree_nodes, leaf).map_err(|missing| {
        format!("incomplete ancestor chain (parent {missing} missing from the tree map)")
    })?;
    // The builder builds nothing in a stopped branch. It still lists a refund
    // that is on-chain at the leaf's address for the sweep.
    if on_chain.stopped_leaves.contains(&leaf.id) {
        return Ok((RefundFee::None, Vec::new()));
    }
    // A leaf that went out through its direct tx is refunded by its
    // `direct_refund_tx`, which pays its own fee.
    let refund_fee = if on_chain.has_refund(&leaf.id) || on_chain.went_direct(&leaf.id) {
        RefundFee::None
    } else if !has_anchor(refund_tx) {
        RefundFee::Anchorless(refund_tx)
    } else {
        RefundFee::Cpfp(refund_tx)
    };
    let nodes = ancestors
        .into_iter()
        .filter(|node| !on_chain.has_node(&node.id))
        .collect();
    Ok((refund_fee, nodes))
}

/// The value of the refund output that the builder lists for `leaf`. It can
/// differ from `leaf.value`, which the operators report: the output of a direct
/// transaction holds what its input holds less its fee.
fn refund_value(leaf: &TreeNode, on_chain: &ExitChainState) -> u64 {
    for refund in &on_chain.refunds {
        if refund.leaf_id == leaf.id
            && let ExitRefundState::OnChain { value, .. } = &refund.state
        {
            return *value;
        }
    }
    let refund_tx = if on_chain.went_direct(&leaf.id) {
        &leaf.direct_refund_tx
    } else {
        &leaf.refund_tx
    };
    refund_tx
        .as_ref()
        .and_then(|tx| tx.output.first())
        .map_or(leaf.value, |output| output.value.to_sat())
}

/// Selects the leaves to exit, highest value first, and groups each leaf's CPFP
/// parents into chains by `params.funding_strategy`. Greedy: a leaf is kept when
/// the value of its refund exceeds its marginal cost (the fees of its CPFP
/// children, plus the incremental sweep inputs). A shared ancestor is a CPFP
/// parent of only the first leaf reaching it, so order matters; `All` keeps all.
#[expect(clippy::implicit_hasher, clippy::too_many_lines)]
pub fn evaluate_unilateral_exit_leaf_costs(
    tree_nodes: &HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    params: &UnilateralExitLeafCostParams,
    filter: UnilateralExitLeafFilter,
    on_chain: &ExitChainState,
) -> Result<Vec<UnilateralExitSelectedLeaf>, ServiceError> {
    let mut leaves: Vec<(&TreeNodeId, &TreeNode)> = Vec::with_capacity(leaf_ids.len());
    for id in leaf_ids {
        match tree_nodes.get(id) {
            Some(node) => leaves.push((id, node)),
            None => report_unexitable(filter, id, "not found in the tree node map")?,
        }
    }
    leaves.sort_by(|a, b| b.1.value.cmp(&a.1.value).then_with(|| a.0.cmp(b.0)));

    let mut selected: Vec<UnilateralExitSelectedLeaf> = Vec::new();
    let mut covered_txids: HashSet<Txid> = HashSet::new();
    // The sweep of the leaves selected so far.
    let mut sweep_input_weight = Weight::ZERO;
    let mut sweep_fee: u64 = 0;

    for (leaf_id, leaf) in &leaves {
        let (refund_fee, nodes) = match exit_transactions(tree_nodes, leaf, on_chain) {
            Ok(transactions) => transactions,
            Err(reason) => {
                report_unexitable(filter, leaf_id, &reason)?;
                continue;
            }
        };

        // A node above several selected leaves is a CPFP parent of the first of
        // them only.
        let mut parents: Vec<CpfpParent> = nodes
            .iter()
            .map(|node| CpfpParent {
                txid: node.node_tx.compute_txid(),
                weight: node.node_tx.weight(),
            })
            .filter(|parent| !covered_txids.contains(&parent.txid))
            .collect();
        let cpfp_refund = match refund_fee {
            RefundFee::Cpfp(refund_tx) => Some(refund_tx),
            RefundFee::None | RefundFee::Anchorless(_) => None,
        };
        if let Some(refund_tx) = cpfp_refund {
            parents.push(CpfpParent {
                txid: refund_tx.compute_txid(),
                weight: refund_tx.weight(),
            });
        }
        let chains: Vec<CpfpChain> = match params.funding_strategy {
            CpfpFundingStrategy::PerBranch if parents.is_empty() => Vec::new(),
            CpfpFundingStrategy::PerBranch => vec![CpfpChain {
                parents,
                sweep_change: true,
            }],
            CpfpFundingStrategy::PerNode => parents
                .into_iter()
                .map(|parent| CpfpChain {
                    parents: vec![parent],
                    sweep_change: false,
                })
                .collect(),
        };
        let cpfp_cost = chains
            .iter()
            .map(|chain| chain.cpfp_fee(params))
            .fold(0u64, u64::saturating_add);

        // What the funding of a chain with `sweep_change` has left after its last
        // CPFP child is an input of the sweep too.
        let swept_changes = chains.iter().filter(|chain| chain.sweep_change).count();
        let leaf_input_weight = weight_sum([
            p2tr_key_path_input_weight(),
            Weight::from_wu(
                params
                    .single_cpfp_input_weight
                    .to_wu()
                    .saturating_mul(swept_changes as u64),
            ),
        ]);
        let sweep_cost = compute_sweep_fee(
            weight_sum([sweep_input_weight, leaf_input_weight]),
            params.destination_script_len,
            params.fee_rate_sat_per_kw,
        )
        .saturating_sub(sweep_fee);
        // The weight whose fee sweep_cost is: the leaf's inputs of the sweep, and
        // for the first selected leaf the rest of the sweep too.
        let sweep_before = if selected.is_empty() {
            Weight::ZERO
        } else {
            sweep_weight(sweep_input_weight, params.destination_script_len)
        };
        let sweep_cost_weight = sweep_weight(
            weight_sum([sweep_input_weight, leaf_input_weight]),
            params.destination_script_len,
        )
        .checked_sub(sweep_before)
        .unwrap_or(Weight::ZERO);

        let total_marginal_cost = cpfp_cost.saturating_add(sweep_cost);

        // The sweep takes the child's output of a refund without an anchor.
        let refund_value = refund_value(leaf, on_chain);
        let child_fee = match refund_fee {
            RefundFee::Anchorless(refund_tx) => {
                if let Ok(child) =
                    build_anchorless_refund_child(refund_tx, params.fee_rate_sat_per_kw)
                {
                    child.fee_sat
                } else {
                    report_unexitable(
                        filter,
                        leaf_id,
                        "its refund cannot pay its own fee at this fee rate",
                    )?;
                    continue;
                }
            }
            RefundFee::None | RefundFee::Cpfp(_) => 0,
        };
        let swept_value = refund_value.saturating_sub(child_fee);
        if filter == UnilateralExitLeafFilter::All || swept_value > total_marginal_cost {
            // The leaf's share of the sweep fee goes with the last change the
            // sweep spends.
            let sweep_entry = chains.iter().rposition(|chain| chain.sweep_change);
            let funding = chains
                .into_iter()
                .enumerate()
                .map(|(i, chain)| FundingEntry {
                    leaf_id: (*leaf_id).clone(),
                    amount_sat: chain
                        .floor_sat(
                            params.initial_cpfp_input_weight,
                            params.single_cpfp_input_weight,
                            params.change_script_len,
                            params.change_dust_limit,
                            params.fee_rate_sat_per_kw,
                        )
                        .saturating_add(if Some(i) == sweep_entry {
                            sweep_cost
                        } else {
                            0
                        }),
                    weight: weight_sum([
                        chain.package_weight(
                            params.initial_cpfp_input_weight,
                            params.single_cpfp_input_weight,
                            params.change_script_len,
                        ),
                        if Some(i) == sweep_entry {
                            sweep_cost_weight
                        } else {
                            Weight::ZERO
                        },
                    ]),
                    chain,
                })
                .collect();
            selected.push(UnilateralExitSelectedLeaf {
                id: (*leaf_id).clone(),
                value: leaf.value,
                estimated_cost: total_marginal_cost,
                cpfp_cost,
                refund_fee: leaf.value.saturating_sub(swept_value),
                funding,
            });
            covered_txids.extend(nodes.iter().map(|node| node.node_tx.compute_txid()));
            sweep_input_weight = weight_sum([sweep_input_weight, leaf_input_weight]);
            sweep_fee = sweep_fee.saturating_add(sweep_cost);
        }
    }

    Ok(selected)
}

/// An unsigned fan-out PSBT paying `output_values`, in order, to the first
/// input's script, and those outputs as funding inputs. Surplus input value is
/// shared over the outputs in proportion to `surplus_weights`, the remainder to
/// the first. RBF-signaled so an unconfirmed fan-out can be replaced.
#[expect(clippy::too_many_lines)]
fn build_fan_out(
    inputs: &[CpfpInput],
    output_values: &[u64],
    surplus_weights: &[u64],
    fee_rate_sat_per_kw: u64,
) -> Result<(psbt::Psbt, Vec<CpfpInput>), ServiceError> {
    let Some(first_input) = inputs.first() else {
        return Err(ServiceError::ValidationError(
            "fan-out: at least one CPFP input is required".to_string(),
        ));
    };
    if output_values.is_empty() {
        return Err(ServiceError::ValidationError(
            "fan-out: at least one output is required".to_string(),
        ));
    }

    let script_pubkey = first_input.witness_utxo.script_pubkey.clone();
    let signed_input_weight = first_input.signed_input_weight;

    let total_input_value: u64 = inputs
        .iter()
        .map(|i| i.witness_utxo.value.to_sat())
        .fold(0u64, u64::saturating_add);
    let total_input_weight: u64 = inputs
        .iter()
        .map(|i| i.signed_input_weight)
        .fold(0u64, u64::saturating_add);

    let outputs_total: u64 = output_values
        .iter()
        .copied()
        .fold(0u64, u64::saturating_add);

    let fee_no_change = fan_out_fee(
        Weight::from_wu(total_input_weight),
        script_pubkey.len(),
        output_values.len(),
        fee_rate_sat_per_kw,
    );

    if total_input_value < outputs_total.saturating_add(fee_no_change) {
        return Err(ServiceError::InsufficientCpfpBudget {
            required_sat: outputs_total.saturating_add(fee_no_change),
        });
    }

    let surplus = total_input_value
        .saturating_sub(outputs_total)
        .saturating_sub(fee_no_change);
    let mut output_values: Vec<u64> = output_values.to_vec();
    if surplus > 0 {
        let weight_total: u128 = surplus_weights.iter().map(|&w| u128::from(w)).sum();
        let mut distributed: u64 = 0;
        for (value, &weight) in output_values.iter_mut().zip(surplus_weights) {
            // checked_div guards weight_total == 0 (all weights zero): no share is
            // distributed and the whole surplus falls to the first output below.
            let share = u128::from(surplus)
                .saturating_mul(u128::from(weight))
                .checked_div(weight_total)
                .and_then(|s| u64::try_from(s).ok())
                .unwrap_or(0);
            *value = value.saturating_add(share);
            distributed = distributed.saturating_add(share);
        }
        // Never `None`: there is at least one output.
        if let Some(first) = output_values.first_mut() {
            *first = first.saturating_add(surplus.saturating_sub(distributed));
        }
    }

    let tx_inputs: Vec<TxIn> = inputs
        .iter()
        .map(|i| TxIn {
            previous_output: i.outpoint,
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            ..Default::default()
        })
        .collect();
    let tx_outputs: Vec<TxOut> = output_values
        .iter()
        .map(|&v| TxOut {
            value: Amount::from_sat(v),
            script_pubkey: script_pubkey.clone(),
        })
        .collect();

    let tx = Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: tx_inputs,
        output: tx_outputs,
    };
    let txid = tx.compute_txid();

    let mut psbt_unsigned = psbt::Psbt::from_unsigned_tx(tx).map_err(|e| {
        ServiceError::ValidationError(format!("Failed to create fan-out PSBT: {e}"))
    })?;
    for (psbt_input, cpfp_input) in psbt_unsigned.inputs.iter_mut().zip(inputs) {
        *psbt_input = psbt::Input {
            witness_utxo: Some(cpfp_input.witness_utxo.clone()),
            ..Default::default()
        };
    }

    let outputs: Vec<CpfpInput> = output_values
        .iter()
        .enumerate()
        .map(|(idx, &value)| CpfpInput {
            outpoint: OutPoint {
                txid,
                vout: crate::utils::index_u32(idx),
            },
            witness_utxo: TxOut {
                value: Amount::from_sat(value),
                script_pubkey: script_pubkey.clone(),
            },
            signed_input_weight,
        })
        .collect();
    trace!(
        inputs = inputs.len(),
        outputs = outputs.len(),
        total_input_value,
        fee = fee_no_change,
        "build_fan_out"
    );
    Ok((psbt_unsigned, outputs))
}

/// Builds a single CPFP child for `parent_tx`, spending the parent's ephemeral
/// anchor plus the funding inputs at the exact fee for `fee_rate`. Its one change
/// output (the first input's script) is returned as [`CpfpChild::change_input`]
/// to fund the next child in a chain.
pub fn build_cpfp_child(
    parent_tx: &Transaction,
    funding_inputs: &[CpfpInput],
    fee_rate_sat_per_kw: u64,
) -> Result<CpfpChild, ServiceError> {
    use bitcoin::psbt::{Input as PsbtInput, Psbt};

    let (vout, anchor_tx_out) = parent_tx
        .output
        .iter()
        .enumerate()
        .find(|(_, tx_out)| is_ephemeral_anchor_output(tx_out))
        .ok_or(ServiceError::ValidationError(
            "Ephemeral anchor output not found".to_string(),
        ))?;

    let Some(first_funding_input) = funding_inputs.first() else {
        return Err(ServiceError::ValidationError(
            "At least one CPFP input is required for fee bumping".to_string(),
        ));
    };

    let total_input_value: u64 = funding_inputs
        .iter()
        .map(|i| i.witness_utxo.value.to_sat())
        .fold(0u64, u64::saturating_add);
    let change_script_pubkey = first_funding_input.witness_utxo.script_pubkey.clone();
    let first_signed_input_weight = first_funding_input.signed_input_weight;

    let rbf_sequence = Sequence::ENABLE_RBF_NO_LOCKTIME;
    let mut tx_inputs = Vec::with_capacity(funding_inputs.len().saturating_add(1));
    for cpfp_input in funding_inputs {
        tx_inputs.push(TxIn {
            previous_output: cpfp_input.outpoint,
            sequence: rbf_sequence,
            ..Default::default()
        });
    }
    tx_inputs.push(TxIn {
        previous_output: OutPoint {
            txid: parent_tx.compute_txid(),
            vout: crate::utils::index_u32(vout),
        },
        sequence: rbf_sequence,
        ..Default::default()
    });

    let input_weight: u64 = funding_inputs
        .iter()
        .map(|i| i.signed_input_weight)
        .fold(0u64, u64::saturating_add);
    let floor = cpfp_child_floor(
        parent_tx.weight(),
        Weight::from_wu(input_weight),
        change_script_pubkey.len(),
        change_script_pubkey.minimal_non_dust().to_sat(),
        fee_rate_sat_per_kw,
    );
    if total_input_value < floor.required_sat {
        // The authoritative funding check: computed from the real inputs, this is
        // where a branch the plan sized on one input but funded with several
        // surfaces.
        return Err(ServiceError::InsufficientCpfpBudget {
            required_sat: floor.required_sat,
        });
    }
    let fee_amount = floor.fee_sat;
    let adjusted_output_value = total_input_value.saturating_sub(fee_amount);
    trace!(
        parent_txid = %parent_tx.compute_txid(),
        funding_inputs = funding_inputs.len(),
        total_input_value,
        fee_amount,
        change_value = adjusted_output_value,
        "build_cpfp_child"
    );

    let fee_bump_tx = Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: tx_inputs,
        output: vec![TxOut {
            value: Amount::from_sat(adjusted_output_value),
            script_pubkey: change_script_pubkey.clone(),
        }],
    };

    let mut psbt = Psbt::from_unsigned_tx(fee_bump_tx.clone())
        .map_err(|e| ServiceError::ValidationError(format!("Failed to create PSBT: {e}")))?;
    // The funding inputs come first and the anchor last, as in `tx_inputs`.
    let prevouts = funding_inputs
        .iter()
        .map(|cpfp_input| &cpfp_input.witness_utxo)
        .chain(std::iter::once(anchor_tx_out));
    for (psbt_input, prevout) in psbt.inputs.iter_mut().zip(prevouts) {
        *psbt_input = PsbtInput {
            witness_utxo: Some(prevout.clone()),
            ..Default::default()
        };
    }

    let change_input = CpfpInput {
        outpoint: OutPoint {
            txid: fee_bump_tx.compute_txid(),
            vout: 0,
        },
        witness_utxo: TxOut {
            value: Amount::from_sat(adjusted_output_value),
            script_pubkey: change_script_pubkey,
        },
        signed_input_weight: first_signed_input_weight,
    };

    Ok(CpfpChild {
        psbt,
        change_input,
        fee_sat: fee_amount,
    })
}

#[cfg(test)]
mod tests;
