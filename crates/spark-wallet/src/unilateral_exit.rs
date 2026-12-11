use std::collections::{HashMap, HashSet};

use bitcoin::{Address, Amount, FeeRate, OutPoint, Transaction, Txid};
use spark::{
    services::{
        ConfirmedExitNode, CpfpChild, CpfpFunding, CpfpInput, ExitChainState, ExitNodeConfirmation,
        ExitRefund, ExitRefundState, UnilateralExitPlan, build_anchorless_refund_child,
        build_cpfp_child, csv_timelock, p2tr_key_path_input_weight, walk_unilateral_exit_chain,
    },
    signer::LeafSigningKey,
    tree::{LeafPedigree, TreeNode, TreeNodeId, TreeNodeStatus},
    utils::transactions::has_anchor,
};
use tracing::{debug, trace, warn};

use crate::SparkWalletError;

/// Which leaves to unilaterally exit.
#[derive(Clone, Debug)]
pub enum ExitLeafSelection {
    /// Exit every stored leaf that is profitable to exit.
    Auto,
    /// Exit the leaves in one of the [`EXITING_STATUSES`] that are profitable to
    /// exit.
    Exiting,
    /// Exit exactly these leaves, regardless of profitability.
    Specific(Vec<TreeNodeId>),
}

/// The statuses of a leaf whose exit started on-chain.
pub const EXITING_STATUSES: [TreeNodeStatus; 3] = [
    TreeNodeStatus::OnChain,
    TreeNodeStatus::Exited,
    TreeNodeStatus::ParentExited,
];

/// Everything needed to unilaterally exit the wallet's leaves with the
/// operators unreachable: each leaf paired with its ancestor chain.
#[derive(Clone, Debug)]
pub struct ExitStateExport {
    pub pedigrees: Vec<LeafPedigree>,
}

/// How a restored exit state landed in the tree store.
#[derive(Clone, Copy, Debug)]
pub struct ExitStateImport {
    /// Leaves written, with or without their chain.
    pub imported_leaves: usize,
    /// Leaves dropped because they do not record this wallet as their owner.
    pub skipped_foreign_leaves: usize,
    /// Leaves dropped because the entry disagrees with a node the wallet already
    /// holds, on a field fixed for that node's lifetime, so none of the entry
    /// could be trusted. Nothing was written for these, and the wallet is left
    /// without the leaf.
    pub skipped_conflicting_leaves: usize,
    /// Leaves the wallet holds whose incoming chain was not used: it does not
    /// link the leaf to a root, the stored chain already backs an exit, or the
    /// leaf was named more than once. The leaf itself is in the store either way.
    pub skipped_chains: usize,
}

/// The exit's on-chain state; empty drives a fresh cpfp exit.
///
/// The pre-signed txs only continue along the cpfp `node_tx` chain (every child
/// and the cpfp refund spend the parent's `node_tx` output), so a node taken
/// on-chain by any non-cpfp tx cannot be continued.
#[derive(Clone, Debug, Default)]
pub(crate) struct ResolvedExitState {
    /// A node absent from the map is driven: emit its `node_tx` with a fresh child.
    pub nodes: HashMap<TreeNodeId, NodeState>,
    /// A leaf absent from the map has its cpfp `refund_tx` driven fresh.
    pub refunds: HashMap<TreeNodeId, RefundState>,
    /// Leaves whose cpfp lineage was taken on-chain by an uncontinuable tx; the
    /// branch drives nothing and is absent from the built set.
    pub stopped: HashSet<TreeNodeId>,
}

/// How a node was resolved on-chain (absent = driven via cpfp).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NodeState {
    /// Confirmed via the cpfp `node_tx`, its fee paid by a child. What that child
    /// left over is funding like any other, and reaches the build as an input.
    ConfirmedCpfp { block_height: Option<u32> },
    /// Confirmed via the self-fee `direct_tx`. Only ever a leaf: an intermediate's
    /// children spend its cpfp output, which a direct spend never creates.
    ConfirmedDirect { block_height: Option<u32> },
}

/// How a leaf's refund was resolved on-chain (absent = drive its cpfp `refund_tx`).
#[derive(Clone, Debug)]
pub(crate) enum RefundState {
    /// A refund is already on-chain (any variant): adopt its output for the sweep.
    Adopted(ConfirmedRefund),
    /// Leaf went out via `direct_tx`; drive the self-fee `direct_refund_tx` as-is
    /// (pays its own fee, no CPFP child).
    DriveDirect,
    /// Refund confirmed and already swept: nothing to drive or sweep.
    Swept,
}

/// A leaf refund already on-chain (any variant), adopted for the sweep.
#[derive(Clone, Debug)]
pub(crate) struct ConfirmedRefund {
    pub tx: Transaction,
    pub outpoint: bitcoin::OutPoint,
    pub value: u64,
    pub block_height: Option<u32>,
}

/// One unilateral-exit transaction and, when it still needs fee-bumping, the
/// unsigned CPFP child that pays its fee.
#[derive(Clone, Debug)]
pub struct ExitTx {
    pub kind: ExitTxKind,
    /// The tree node this tx belongs to (leaf id for a refund); `None` for the fan-out.
    pub node_id: Option<TreeNodeId>,
    pub txid: bitcoin::Txid,
    /// Broadcast unless `status` marks it already-on-chain. The pre-signed exit tx
    /// for Node/Refund, the unsigned fan-out for `FanOut`.
    pub base_tx: Transaction,
    /// The unsigned PSBT the caller signs; `None` when nothing needs signing (an
    /// adopted fan-out, an already-confirmed step, or a self-fee `direct` tx).
    pub to_sign: Option<bitcoin::Psbt>,
    /// For a refund without a P2A anchor, the CPFP child that pays its fee out
    /// of the refund's own output. The wallet signs it with the leaf's key, so
    /// the caller signs nothing for it.
    pub cpfp_tx: Option<Transaction>,
    /// Relative CSV timelock (blocks) that must mature before `base_tx` confirms.
    pub csv_timelock_blocks: Option<u32>,
    /// Txids this tx spends from, so it must be broadcast after them.
    pub depends_on: Vec<bitcoin::Txid>,
    pub status: ExitTxStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitTxKind {
    FanOut,
    Node,
    Refund,
}

/// A built exit tx's on-chain state, resolved from the chain observations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitTxStatus {
    /// On-chain and confirmed (or an adopted, already-confirmed output), in the
    /// block at this height where that is known.
    Confirmed {
        block_height: Option<u32>,
    },
    Unconfirmed,
    /// A chain lookup this tx depended on failed, so its state is unknown.
    Unverified,
}

/// One selected leaf's exit transactions, ordered root to leaf and ending with
/// the leaf's refund tx.
#[derive(Clone, Debug)]
pub struct ExitBranch {
    pub leaf_id: TreeNodeId,
    pub txs: Vec<ExitTx>,
}

/// A built unilateral exit: the unsigned transactions plus the sweep inputs. The
/// caller signs each `to_sign` and sweeps `refund_outputs` + `cpfp_change_inputs`
/// via [`SparkWallet::create_refund_sweep_transaction`](crate::SparkWallet::create_refund_sweep_transaction).
#[derive(Clone, Debug)]
pub struct UnilateralExitBuild {
    /// Present only when the funding needed splitting across the chains.
    pub fan_out: Option<ExitTx>,
    pub branches: Vec<ExitBranch>,
    /// Every leaf's refund output to sweep (adopted on-chain or freshly driven).
    pub refund_outputs: Vec<RefundOutput>,
    /// The change of the CPFP child of each chain's last parent, where the build
    /// built one, to fold into the sweep.
    pub cpfp_change_inputs: Vec<CpfpChangeInput>,
    pub recoverable_value_sat: u64,
    /// CPFP-package fees of the txs built fresh, paid by the funding UTXOs.
    pub cpfp_fee_sat: u64,
    /// A freshly-broadcast fan-out's fee, paid by the funding UTXO. Zero when
    /// there is no fan-out or it was adopted already-confirmed.
    pub fanout_fee_sat: u64,
    /// The fees paid out of the leaves' value before the sweep: the value of
    /// each leaf with an output in `refund_outputs`, less the value of that
    /// output. A direct transaction's output is its input less its fee.
    pub refund_fee_sat: u64,
}

/// A refund output sitting on-chain after a unilateral exit.
#[derive(Clone, Debug)]
pub struct RefundOutput {
    pub outpoint: bitcoin::OutPoint,
    pub leaf_id: TreeNodeId,
    pub value: u64,
    /// The key the leaf was held under, which the refund pays to.
    pub signing_key: LeafSigningKey,
}

/// A caller-controlled CPFP-change output (the terminal change of a leaf's CPFP
/// chain) that the sweep absorbs alongside the refund outputs.
#[derive(Clone, Debug)]
pub struct CpfpChangeInput {
    pub outpoint: bitcoin::OutPoint,
    pub witness_utxo: bitcoin::TxOut,
    pub signed_input_weight: u64,
}

/// One on-chain lookup a unilateral exit needs. The caller performs the I/O and
/// reports back an [`Observation`]; `bitcoin` types only, so the wallet owns no
/// chain client.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ChainQuery {
    /// Is this output spent, and by which (confirmed?) transaction?
    Outspend(OutPoint),
    /// Is this transaction in a block? A "no" does not say what took its place;
    /// [`ChainQuery::Outspend`] on one of its inputs answers that.
    TxConfirmed(Txid),
    Transaction(Txid),
    /// Scan this leaf's refund address for its refund output of any variant,
    /// spent or not, so a swept refund is recognized as well as an unspent one.
    RefundAddress {
        leaf_id: TreeNodeId,
        address: Address,
    },
}

/// The result of performing a [`ChainQuery`]. `Unavailable` means the lookup
/// failed; the affected tx is then treated as unverified, not confirmed or absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChainResult {
    /// `None` if unspent.
    Spend(Option<SpendInfo>),
    /// Whether the transaction is in a block, and which one. The height is what
    /// a relative timelock counts from, so a caller that has it need not fetch
    /// the transaction again to work out when a child of it can go out.
    Confirmed {
        confirmed: bool,
        block_height: Option<u32>,
    },
    Transaction(Transaction),
    /// Every output ever paid to the address, spent or not.
    AddressUtxos(Vec<AddressUtxo>),
    Unavailable,
}

/// The transaction spending a queried output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpendInfo {
    pub spender_txid: Txid,
    pub confirmed: bool,
    /// The block the spender is in, when it is in one.
    pub block_height: Option<u32>,
}

/// An output found at a refund address, spent or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressUtxo {
    pub txid: Txid,
    pub vout: u32,
    pub value: u64,
    pub confirmed: bool,
    /// The block it is in, when it is in one.
    pub block_height: Option<u32>,
}

/// A performed [`ChainQuery`] paired with its [`ChainResult`].
#[derive(Clone, Debug)]
pub struct Observation {
    pub query: ChainQuery,
    pub result: ChainResult,
}

/// The outcome of interpreting the observations: resolved state plus the lookups
/// still needed while the walk is incomplete.
struct ChainInterpretation {
    resolved: ResolvedExitState,
    unverified: HashSet<TreeNodeId>,
}

/// An [`ExitChainState`] and the lookups still needed to complete it.
pub struct ExitChainScan {
    pub state: ExitChainState,
    pub pending: Vec<ChainQuery>,
    /// The sweep of each refund that the results show swept, sorted by leaf id.
    pub sweeps: Vec<RefundSweep>,
}

/// The sweep of a leaf's refund, in a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefundSweep {
    pub leaf_id: TreeNodeId,
    pub txid: Txid,
    /// Unset when the chain service did not report the block.
    pub block_height: Option<u32>,
}

/// Whether a sweep of a leaf's refund is in a block, read from the results of
/// a scan's queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefundSweepLookup {
    /// A query the lookup needs has no result.
    Pending,
    /// A sweep of the refund is in a block.
    Swept(RefundSweep),
    /// The results show no sweep in a block: the refund is unspent, its sweep
    /// is in no block, the address has no refund in a block, or its listing
    /// contradicts itself.
    NotSwept,
}

pub struct RefundSweepScan {
    pub lookups: HashMap<TreeNodeId, RefundSweepLookup>,
    /// The queries the caller has yet to execute.
    pub pending: Vec<ChainQuery>,
}

/// The exit's on-chain state as the tree alone shows it: which nodes are
/// confirmed, which refunds landed, which branches can no longer be continued.
/// Answered without any funding, so it can be resolved before an exit is funded.
#[derive(Default)]
struct ExitChainWalk {
    nodes: HashMap<TreeNodeId, NodeState>,
    refunds: HashMap<TreeNodeId, RefundState>,
    sweeps: HashMap<TreeNodeId, (Txid, Option<u32>)>,
    stopped: HashSet<TreeNodeId>,
    unverified: HashSet<TreeNodeId>,
    /// Confirmed nodes whose on-chain spend `scan_funding` cannot see: the
    /// operator-OnChain fallback taken because the chain lookup was unavailable.
    unverifiable_confirmed: HashSet<TreeNodeId>,
    pending: Vec<ChainQuery>,
}

/// An index over the observations for O(1) lookup by query, built once per
/// [`interpret_chain`] pass instead of scanning the growing observation list on
/// every lookup. The first observation of a query wins, matching the prior scan.
pub(crate) struct ObservedIndex<'a> {
    by_query: HashMap<&'a ChainQuery, &'a ChainResult>,
}

impl<'a> ObservedIndex<'a> {
    pub(crate) fn new(observed: &'a [Observation]) -> Self {
        let mut by_query = HashMap::with_capacity(observed.len());
        for obs in observed {
            by_query.entry(&obs.query).or_insert(&obs.result);
        }
        Self { by_query }
    }

    pub(crate) fn get(&self, query: &ChainQuery) -> Option<&'a ChainResult> {
        self.by_query.get(query).copied()
    }
}

/// The funding an exit can spend, and the lookups still needed to know it.
pub struct FundingScan {
    pub inputs: Vec<CpfpInput>,
    pub pending: Vec<ChainQuery>,
}

/// Resolves what the supplied funding is worth now. A UTXO a prior run already
/// spent is replaced by what that spend produced, so a caller can hand back the
/// outpoint it was given and still be funded from the fan-out outputs or CPFP
/// change it turned into.
///
/// Only a descendant paying the same script is followed: it came from money the
/// caller offered and pays a script the caller controls, which is what makes it
/// theirs to spend. Anything the spend paid elsewhere is somebody else's.
///
/// Drive it like the other scans: perform `pending`, feed the results back, and
/// repeat until nothing is pending. An outpoint whose spend cannot be read is
/// kept, not being known to be spent; one known spent by a transaction that
/// cannot be read is dropped, since building over it would double-spend.
pub fn scan_funding(supplied: &[CpfpInput], observed: &[Observation]) -> FundingScan {
    let index = ObservedIndex::new(observed);
    let mut inputs: HashMap<OutPoint, CpfpInput> = HashMap::new();
    let mut pending: Vec<ChainQuery> = Vec::new();
    let mut visited: HashSet<OutPoint> = HashSet::new();
    let mut frontier: Vec<CpfpInput> = supplied.to_vec();

    while let Some(input) = frontier.pop() {
        if !visited.insert(input.outpoint) {
            continue;
        }
        let query = ChainQuery::Outspend(input.outpoint);
        let Some(result) = index.get(&query) else {
            pending.push(query);
            inputs.insert(input.outpoint, input);
            continue;
        };
        let spender = match result {
            // Spent only by an unconfirmed transaction: our own child, which a
            // rebuild replaces, so the outpoint is still ours to spend.
            ChainResult::Spend(Some(info)) if info.confirmed => info.spender_txid,
            _ => {
                inputs.insert(input.outpoint, input);
                continue;
            }
        };

        let tx_query = ChainQuery::Transaction(spender);
        let Some(ChainResult::Transaction(tx)) = index.get(&tx_query) else {
            if index.get(&tx_query).is_none() {
                pending.push(tx_query);
            }
            continue;
        };
        for (vout, out) in tx.output.iter().enumerate() {
            if out.script_pubkey != input.witness_utxo.script_pubkey {
                continue;
            }
            let Ok(vout) = u32::try_from(vout) else {
                continue;
            };
            frontier.push(CpfpInput {
                outpoint: OutPoint {
                    txid: spender,
                    vout,
                },
                witness_utxo: out.clone(),
                // The same script signs the same way, so the bound the caller
                // gave for its own UTXO holds for what it turned into.
                signed_input_weight: input.signed_input_weight,
            });
        }
    }

    let mut inputs: Vec<CpfpInput> = inputs.into_values().collect();
    inputs.sort_by_key(|input| (input.outpoint.txid, input.outpoint.vout));

    let mut seen: HashSet<ChainQuery> = HashSet::new();
    pending.retain(|query| seen.insert(query.clone()));

    FundingScan { inputs, pending }
}

/// One transaction of an exit a caller kept, as the check reads it back.
pub struct ExitCheckInput {
    pub tx: Transaction,
    /// The CPFP child that pays its fee, where it has one.
    pub cpfp: Option<Transaction>,
    /// Whether the caller last recorded it in a block. Where the check starts,
    /// not what it concludes.
    pub confirmed: bool,
}

/// What the chain says about an exit a caller kept.
pub struct ExitCheck {
    /// The transactions now in a block, against the height of that block where
    /// the chain reported one.
    pub confirmed: HashMap<Txid, Option<u32>>,
    /// Whether the chain no longer matches: something other than this exit's own
    /// transaction took an outpoint it still needs.
    pub diverged: bool,
    /// Transactions this check asked the chain about, where the chain replied
    /// that they are not in a block. A txid in neither this nor `confirmed` was
    /// either not asked about or its lookup failed, and neither of those says
    /// anything about where the transaction is.
    pub not_confirmed: HashSet<Txid>,
    /// Transactions in the caller's list that still have to confirm, where the
    /// chain service failed a query for an outpoint that the transaction or its
    /// CPFP child spends.
    pub unverified: HashSet<Txid>,
    pub pending: Vec<ChainQuery>,
}

/// A transaction in the caller's list, or the CPFP child of one.
struct ExitTransaction<'a> {
    txid: Txid,
    tx: &'a Transaction,
    /// Set for a CPFP child: its parent in the caller's list.
    cpfp_parent: Option<Txid>,
    /// Whether the caller last recorded it in a block. The caller records no
    /// CPFP child.
    confirmed: bool,
}

/// The transactions in the caller's list, in its order, each followed by its
/// CPFP child.
fn exit_transactions(txs: &[ExitCheckInput]) -> Vec<ExitTransaction<'_>> {
    let mut transactions = Vec::with_capacity(txs.len().saturating_mul(2));
    for input in txs {
        let txid = input.tx.compute_txid();
        transactions.push(ExitTransaction {
            txid,
            tx: &input.tx,
            cpfp_parent: None,
            confirmed: input.confirmed,
        });
        if let Some(cpfp) = &input.cpfp {
            transactions.push(ExitTransaction {
                txid: cpfp.compute_txid(),
                tx: cpfp,
                cpfp_parent: Some(txid),
                confirmed: false,
            });
        }
    }
    transactions
}

/// Reads back an exit a caller kept, saying which of its transactions are in a
/// block and whether the chain still matches it. Drive it like the other scans:
/// perform `pending`, feed the results back, and repeat until nothing is
/// pending.
///
/// A CPFP child is a transaction of the exit like the ones in the caller's
/// list. For each transaction that still has to confirm, the check reads the
/// spend of every outpoint its inputs refer to.
#[must_use]
pub fn check_exit_chain(txs: &[ExitCheckInput], observed: &[Observation]) -> ExitCheck {
    let index = ObservedIndex::new(observed);
    let mut pending: Vec<ChainQuery> = Vec::new();
    let mut confirmed: HashMap<Txid, Option<u32>> = HashMap::new();
    let mut not_confirmed: HashSet<Txid> = HashSet::new();
    let mut unverified: HashSet<Txid> = HashSet::new();
    let mut diverged = false;

    let transactions = exit_transactions(txs);
    let by_txid: HashMap<Txid, &ExitTransaction> = transactions
        .iter()
        .map(|transaction| (transaction.txid, transaction))
        .collect();
    let spenders = spenders(&transactions, &by_txid);
    let mut expected = expected_in_block(&transactions, &by_txid, &spenders);

    // Deepest first. The check queries a transaction it expects in a block
    // only when no other one it expects in a block has an output of it as an
    // input: when that one is in a block, so is this one. It also queries the
    // parent of a CPFP child, for the parent's block height.
    for transaction in transactions.iter().rev() {
        let txid = transaction.txid;
        if !expected.contains(&txid) || confirmed.contains_key(&txid) {
            continue;
        }
        let spender_expected = spenders.get(&txid).into_iter().flatten().any(|spender| {
            expected.contains(spender)
                && by_txid
                    .get(spender)
                    .is_some_and(|spender| spender.cpfp_parent != Some(txid))
        });
        if spender_expected {
            continue;
        }
        let query = ChainQuery::TxConfirmed(txid);
        match index.get(&query) {
            Some(ChainResult::Confirmed {
                confirmed: true,
                block_height,
            }) => mark_in_block(&by_txid, &index, txid, *block_height, &mut confirmed),
            Some(ChainResult::Confirmed {
                confirmed: false, ..
            }) => {
                expected.remove(&txid);
                not_confirmed.insert(txid);
            }
            // After a failed lookup, the check still expects a transaction the
            // caller recorded in a block there. The caller records no CPFP
            // child, so the check reads the inputs of a CPFP child instead.
            Some(_) => {
                if !transaction.confirmed {
                    expected.remove(&txid);
                }
            }
            None => pending.push(query),
        }
    }

    if pending.is_empty() {
        // Forward, so a transaction found in a block here opens the one below it
        // in the same pass: the list is in the order the exit was built.
        for transaction in &transactions {
            let in_block = |txid: &Txid| confirmed.contains_key(txid) || expected.contains(txid);
            if !has_to_confirm(transaction, &by_txid, &spenders, &in_block) {
                continue;
            }
            // The check skips an output of a transaction of the exit that it has
            // not found in a block: until that transaction is in a block, the
            // output does not exist, so it cannot have been spent.
            let outpoints: Vec<OutPoint> = transaction
                .tx
                .input
                .iter()
                .map(|input| input.previous_output)
                .filter(|outpoint| {
                    !by_txid.contains_key(&outpoint.txid) || in_block(&outpoint.txid)
                })
                .collect();
            match outpoint_spends(transaction.txid, &outpoints, &index) {
                OutpointSpends::InBlock { block_height } => {
                    mark_in_block(
                        &by_txid,
                        &index,
                        transaction.txid,
                        block_height,
                        &mut confirmed,
                    );
                }
                OutpointSpends::Taken => diverged = true,
                OutpointSpends::NotSpentInBlock {
                    without_result,
                    unreadable,
                } => {
                    pending.extend(without_result);
                    if unreadable {
                        unverified.insert(transaction.cpfp_parent.unwrap_or(transaction.txid));
                    }
                }
            }
        }
    }

    let mut seen: HashSet<ChainQuery> = HashSet::new();
    pending.retain(|query| seen.insert(query.clone()));

    not_confirmed.retain(|txid| !confirmed.contains_key(txid));
    unverified.retain(|txid| !confirmed.contains_key(txid) && !expected.contains(txid));

    ExitCheck {
        confirmed,
        diverged,
        not_confirmed,
        unverified,
        pending,
    }
}

/// Whether `transaction` still has to confirm before the exit is finished. A
/// transaction in the caller's list has to until it is in a block. A CPFP child
/// has to while its parent is in no block, or while a transaction that still
/// has to confirm has an output of the child as an input.
fn has_to_confirm(
    transaction: &ExitTransaction,
    by_txid: &HashMap<Txid, &ExitTransaction>,
    spenders: &HashMap<Txid, Vec<Txid>>,
    in_block: &dyn Fn(&Txid) -> bool,
) -> bool {
    if in_block(&transaction.txid) {
        return false;
    }
    let Some(parent) = transaction.cpfp_parent else {
        return true;
    };
    !in_block(&parent)
        || spenders
            .get(&transaction.txid)
            .into_iter()
            .flatten()
            .filter_map(|spender| by_txid.get(spender))
            .any(|spender| has_to_confirm(spender, by_txid, spenders, in_block))
}

/// What the check read about the outpoints of a transaction's inputs. Once one
/// of them is spent in a block, the check needs no other: spent by the
/// transaction itself, the transaction is in a block, and spent by another
/// transaction, the transaction can no longer confirm.
enum OutpointSpends {
    InBlock {
        block_height: Option<u32>,
    },
    Taken,
    NotSpentInBlock {
        without_result: Vec<ChainQuery>,
        /// Whether the chain service failed the query for one of them.
        unreadable: bool,
    },
}

fn outpoint_spends(
    txid: Txid,
    outpoints: &[OutPoint],
    index: &ObservedIndex<'_>,
) -> OutpointSpends {
    let mut without_result = Vec::new();
    let mut unreadable = false;
    for outpoint in outpoints {
        let query = ChainQuery::Outspend(*outpoint);
        let info = match index.get(&query) {
            Some(ChainResult::Spend(Some(info))) if info.confirmed => info,
            Some(ChainResult::Spend(_)) => continue,
            Some(_) => {
                unreadable = true;
                continue;
            }
            None => {
                without_result.push(query);
                continue;
            }
        };
        if info.spender_txid == txid {
            return OutpointSpends::InBlock {
                block_height: info.block_height,
            };
        }
        warn!(%outpoint, spender = %info.spender_txid, "check: outpoint taken");
        return OutpointSpends::Taken;
    }
    OutpointSpends::NotSpentInBlock {
        without_result,
        unreadable,
    }
}

/// For each transaction of the exit, the transactions of the exit with one of
/// its outputs as an input.
fn spenders(
    transactions: &[ExitTransaction],
    by_txid: &HashMap<Txid, &ExitTransaction>,
) -> HashMap<Txid, Vec<Txid>> {
    let mut spenders: HashMap<Txid, Vec<Txid>> = HashMap::new();
    for transaction in transactions {
        for parent in spend_parents(transaction, by_txid) {
            spenders.entry(parent).or_default().push(transaction.txid);
        }
    }
    spenders
}

/// The transactions the check expects in a block: the ones the caller recorded
/// there, every transaction of the exit with an output among their inputs,
/// directly or through others, and the CPFP child of a recorded transaction
/// that, by that record, still has to confirm. The caller records no CPFP
/// child.
fn expected_in_block(
    transactions: &[ExitTransaction],
    by_txid: &HashMap<Txid, &ExitTransaction>,
    spenders: &HashMap<Txid, Vec<Txid>>,
) -> HashSet<Txid> {
    let recorded: HashSet<Txid> = transactions
        .iter()
        .filter(|transaction| transaction.confirmed)
        .map(|transaction| transaction.txid)
        .collect();
    let in_record = |txid: &Txid| recorded.contains(txid);
    let children: Vec<Txid> = transactions
        .iter()
        .filter(|transaction| {
            transaction
                .cpfp_parent
                .is_some_and(|parent| recorded.contains(&parent))
                && has_to_confirm(transaction, by_txid, spenders, &in_record)
        })
        .map(|transaction| transaction.txid)
        .collect();
    let mut expected = recorded.clone();
    let mut stack: Vec<Txid> = recorded.into_iter().collect();
    while let Some(txid) = stack.pop() {
        let Some(transaction) = by_txid.get(&txid) else {
            continue;
        };
        for parent in spend_parents(transaction, by_txid) {
            if expected.insert(parent) {
                stack.push(parent);
            }
        }
    }
    expected.extend(children);
    expected
}

/// The transactions of this exit with an output among the inputs of `transaction`.
fn spend_parents<'a>(
    transaction: &'a ExitTransaction,
    by_txid: &'a HashMap<Txid, &ExitTransaction>,
) -> impl Iterator<Item = Txid> + 'a {
    transaction
        .tx
        .input
        .iter()
        .map(|i| i.previous_output.txid)
        .filter(|txid| by_txid.contains_key(txid))
}

/// Records `txid` in a block at `block_height`, and with it every transaction
/// of the exit with an output among its inputs, directly or through others.
/// Each of those gets the height of its own query's result, where the check
/// has one.
fn mark_in_block(
    by_txid: &HashMap<Txid, &ExitTransaction>,
    index: &ObservedIndex<'_>,
    txid: Txid,
    block_height: Option<u32>,
    confirmed: &mut HashMap<Txid, Option<u32>>,
) {
    confirmed.insert(txid, block_height);
    let mut stack: Vec<Txid> = by_txid
        .get(&txid)
        .map(|transaction| spend_parents(transaction, by_txid).collect())
        .unwrap_or_default();
    while let Some(txid) = stack.pop() {
        if confirmed.contains_key(&txid) {
            continue;
        }
        let reported = match index.get(&ChainQuery::TxConfirmed(txid)) {
            Some(ChainResult::Confirmed {
                confirmed: true,
                block_height,
            }) => *block_height,
            _ => None,
        };
        confirmed.insert(txid, reported);
        if let Some(transaction) = by_txid.get(&txid) {
            stack.extend(spend_parents(transaction, by_txid));
        }
    }
}

/// Restores the walk's own reading from an [`ExitChainState`] resolved earlier,
/// so a build needs no chain of its own for the tree.
fn restore_exit_chain_walk(state: &ExitChainState, leaf_ids: &[TreeNodeId]) -> ExitChainWalk {
    let confirmed: HashMap<&TreeNodeId, ExitNodeConfirmation> = state
        .nodes
        .iter()
        .map(|node| (&node.node_id, node.confirmed_by))
        .collect();

    let nodes: HashMap<TreeNodeId, NodeState> = state
        .nodes
        .iter()
        .map(|node| {
            let restored = match node.confirmed_by {
                // Change is funding-dependent, so it is resolved separately, by
                // the caller that holds a funding script.
                ExitNodeConfirmation::Cpfp => NodeState::ConfirmedCpfp {
                    block_height: node.block_height,
                },
                ExitNodeConfirmation::Direct => NodeState::ConfirmedDirect {
                    block_height: node.block_height,
                },
            };
            (node.node_id.clone(), restored)
        })
        .collect();

    let stopped: HashSet<TreeNodeId> = state.stopped_leaves.iter().cloned().collect();

    // A leaf taken on-chain by its direct spend is refunded by the self-fee
    // direct refund, which pays its own fee.
    let mut refunds: HashMap<TreeNodeId, RefundState> = HashMap::new();
    for leaf_id in leaf_ids {
        if !stopped.contains(leaf_id)
            && confirmed.get(leaf_id) == Some(&ExitNodeConfirmation::Direct)
        {
            refunds.insert(leaf_id.clone(), RefundState::DriveDirect);
        }
    }

    // A refund the chain reports overrides what the branch alone implies.
    for refund in &state.refunds {
        let restored = match &refund.state {
            ExitRefundState::OnChain {
                tx,
                vout,
                value,
                block_height,
            } => RefundState::Adopted(ConfirmedRefund {
                outpoint: OutPoint {
                    txid: tx.compute_txid(),
                    vout: *vout,
                },
                tx: tx.clone(),
                value: *value,
                block_height: *block_height,
            }),
            ExitRefundState::Swept => RefundState::Swept,
        };
        refunds.insert(refund.leaf_id.clone(), restored);
    }

    ExitChainWalk {
        nodes,
        refunds,
        sweeps: HashMap::new(),
        stopped,
        unverified: state.unverified_nodes.iter().cloned().collect(),
        unverifiable_confirmed: state.unverifiable_confirmed_nodes.iter().cloned().collect(),
        pending: Vec::new(),
    }
}

/// The address each leaf's refund lands on. Every refund variant pays the leaf's
/// key, and the leaf's own `refund_tx` is built to pay exactly that, so the
/// address is read off the tree rather than derived from the signer.
///
/// A leaf with no `refund_tx` is unexitable and is left out.
#[expect(clippy::implicit_hasher)]
pub fn leaf_refund_addresses(
    tree_nodes: &HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    network: bitcoin::Network,
) -> HashMap<TreeNodeId, Address> {
    let mut addresses = HashMap::new();
    for leaf_id in leaf_ids {
        let address = tree_nodes
            .get(leaf_id)
            .and_then(|node| node.refund_tx.as_ref())
            .and_then(|tx| tx.output.first())
            .and_then(|out| Address::from_script(&out.script_pubkey, network).ok());
        if let Some(address) = address {
            addresses.insert(leaf_id.clone(), address);
        }
    }
    addresses
}

/// The fee of one refund input of a sweep at `fee_rate`. `None` when the fee
/// overflows.
pub fn refund_sweep_input_fee(fee_rate: FeeRate) -> Option<Amount> {
    fee_rate.fee_wu(p2tr_key_path_input_weight())
}

/// Reads what the chain has already done to each leaf's branch, with no funding
/// involved. Drive it like the full walk: perform `pending`, feed the results
/// back, and repeat until nothing is pending.
///
/// A step the lookups could not resolve is left out of the state rather than
/// guessed, so an unreadable chain reports less progress than there is, never
/// more.
#[expect(clippy::implicit_hasher)]
pub fn scan_exit_chain(
    tree_nodes: &HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    refund_addresses: &HashMap<TreeNodeId, Address>,
    observed: &[Observation],
) -> ExitChainScan {
    let index = ObservedIndex::new(observed);
    let walk = walk_exit_chain(tree_nodes, leaf_ids, refund_addresses, &index);

    let mut pending = walk.pending;
    let mut seen: HashSet<ChainQuery> = HashSet::new();
    pending.retain(|query| seen.insert(query.clone()));

    let mut nodes: Vec<ConfirmedExitNode> = walk
        .nodes
        .into_iter()
        .map(|(node_id, state)| ConfirmedExitNode {
            node_id,
            confirmed_by: match state {
                NodeState::ConfirmedCpfp { .. } => ExitNodeConfirmation::Cpfp,
                NodeState::ConfirmedDirect { .. } => ExitNodeConfirmation::Direct,
            },
            block_height: match state {
                NodeState::ConfirmedCpfp { block_height }
                | NodeState::ConfirmedDirect { block_height } => block_height,
            },
        })
        .collect();
    nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));

    // DriveDirect is not carried: a leaf's direct refund is the one to broadcast
    // exactly when its own node is confirmed via the direct spend, which `nodes`
    // already says.
    let mut refunds: Vec<ExitRefund> = walk
        .refunds
        .into_iter()
        .filter_map(|(leaf_id, state)| {
            let state = match state {
                RefundState::Adopted(refund) => ExitRefundState::OnChain {
                    block_height: refund.block_height,
                    tx: refund.tx,
                    vout: refund.outpoint.vout,
                    value: refund.value,
                },
                RefundState::Swept => ExitRefundState::Swept,
                RefundState::DriveDirect => return None,
            };
            Some(ExitRefund { leaf_id, state })
        })
        .collect();
    refunds.sort_by(|a, b| a.leaf_id.cmp(&b.leaf_id));

    let sorted = |ids: HashSet<TreeNodeId>| {
        let mut ids: Vec<TreeNodeId> = ids.into_iter().collect();
        ids.sort();
        ids
    };
    let mut sweeps: Vec<RefundSweep> = walk
        .sweeps
        .into_iter()
        .map(|(leaf_id, (txid, block_height))| RefundSweep {
            leaf_id,
            txid,
            block_height,
        })
        .collect();
    sweeps.sort_by(|a, b| a.leaf_id.cmp(&b.leaf_id));

    ExitChainScan {
        state: ExitChainState {
            nodes,
            refunds,
            stopped_leaves: sorted(walk.stopped),
            unverified_nodes: sorted(walk.unverified),
            unverifiable_confirmed_nodes: sorted(walk.unverifiable_confirmed),
        },
        pending,
        sweeps,
    }
}

/// Looks up whether a sweep of each leaf's refund is in a block, from the
/// leaf's refund address alone. Run it again with the results of `pending`
/// until none is left.
#[expect(clippy::implicit_hasher)]
pub fn scan_refund_sweeps(
    refund_addresses: &HashMap<TreeNodeId, Address>,
    observed: &[Observation],
) -> RefundSweepScan {
    let index = ObservedIndex::new(observed);
    let mut pending = Vec::new();
    let lookups = refund_addresses
        .iter()
        .map(|(leaf_id, address)| {
            let lookup = match follow_refund(leaf_id, address, &index, &mut pending) {
                RefundTrail::Pending | RefundTrail::Unavailable => RefundSweepLookup::Pending,
                RefundTrail::Swept { txid, block_height } => {
                    RefundSweepLookup::Swept(RefundSweep {
                        leaf_id: leaf_id.clone(),
                        txid,
                        block_height,
                    })
                }
                RefundTrail::Unreadable | RefundTrail::NotOnChain | RefundTrail::Unspent(_) => {
                    RefundSweepLookup::NotSwept
                }
            };
            (leaf_id.clone(), lookup)
        })
        .collect();
    RefundSweepScan { lookups, pending }
}

/// Walks each leaf's branch and reads back its refund, emitting the lookups still
/// needed. Reads the tree and nothing else: no funding is consulted, so the answer
/// holds whatever an exit is later funded with.
///
/// The walk follows the confirmed spender down each branch (a non-`node_tx` spend
/// breaks it); each leaf's refund is recovered independently by an address scan, so
/// it survives a broken branch.
fn walk_exit_chain(
    node_map: &HashMap<TreeNodeId, TreeNode>,
    leaf_ids: &[TreeNodeId],
    refund_addresses: &HashMap<TreeNodeId, Address>,
    observed: &ObservedIndex<'_>,
) -> ExitChainWalk {
    let mut walk = ExitChainWalk::default();

    for leaf_id in leaf_ids {
        walk_branch(node_map, leaf_id, observed, &mut walk);
    }

    // Runs per leaf independently of the walk; an adopted refund overrides it.
    for (leaf_id, address) in refund_addresses {
        interpret_refund(
            leaf_id,
            address,
            observed,
            &mut walk.refunds,
            &mut walk.sweeps,
            &mut walk.unverified,
            &mut walk.pending,
        );
    }

    walk
}

/// Restates the tree's on-chain state, read while preparing, in the terms the
/// build works in: which nodes are confirmed, which refunds are there to sweep,
/// and which branches can no longer be continued. Reads no chain of its own.
fn interpret_chain(plan: &UnilateralExitPlan, state: &ExitChainState) -> ChainInterpretation {
    let node_map = &plan.tree_nodes;

    let leaf_ids: Vec<TreeNodeId> = plan
        .selected_leaves
        .iter()
        .map(|leaf| leaf.id.clone())
        .collect();
    let ExitChainWalk {
        nodes,
        refunds,
        stopped,
        mut unverified,
        unverifiable_confirmed,
        sweeps: _,
        pending: _,
    } = restore_exit_chain_walk(state, &leaf_ids);

    flag_unverifiable_confirmation_branches(
        node_map,
        plan,
        &unverifiable_confirmed,
        &mut unverified,
    );

    trace!(
        resolved_nodes = nodes.len(),
        resolved_refunds = refunds.len(),
        unverified = unverified.len(),
        "interpret_chain: exit state"
    );
    ChainInterpretation {
        resolved: ResolvedExitState {
            nodes,
            refunds,
            stopped,
        },
        unverified,
    }
}

/// Marks a branch's driven txs unverified when one of its nodes is confirmed but
/// its on-chain spend can't be verified: either confirmed via the operator-OnChain
/// fallback (the node's own chain lookup was unavailable), or chain-confirmed with
/// its CPFP child's spend or body lookup unavailable, so its change is unresolved.
/// In both cases the confirmed child's spend is invisible to `scan_funding`, so a
/// re-supplied input the child already spent wouldn't be dropped and the next driven
/// child would double-spend; flagging (not the `Unconfirmed` the build would
/// otherwise emit) tells the caller not to broadcast until a later run confirms it on
/// a healthy chain. Chain-verified confirmations with a resolved (or safely absent)
/// change are left alone. Only `Unconfirmed` txs are upgraded, so confirmed nodes
/// keep their state.
fn flag_unverifiable_confirmation_branches(
    node_map: &HashMap<TreeNodeId, TreeNode>,
    plan: &UnilateralExitPlan,
    unverifiable_confirmed: &HashSet<TreeNodeId>,
    unverified: &mut HashSet<TreeNodeId>,
) {
    for selected in &plan.selected_leaves {
        let Some(leaf) = node_map.get(&selected.id) else {
            continue;
        };
        let Ok(chain) = walk_unilateral_exit_chain(node_map, leaf) else {
            continue;
        };
        if chain.iter().any(|n| unverifiable_confirmed.contains(&n.id)) {
            for n in &chain {
                unverified.insert(n.id.clone());
            }
        }
    }
}

/// Where to start walking a branch, and what it proves.
///
/// The operators label a node they believe on-chain, so the deepest such node is
/// where the walk can pick up: a node's `node_tx` spends its parent's, so one in
/// a block puts every one above it in a block too, and by that same spend each
/// was confirmed via its cpfp transaction rather than any other way.
///
/// The label is only where to look. A block can be reorganised out, so the node
/// itself is checked, and the walk steps up to its parent for as long as the
/// answer is no.
fn resume_point(
    chain_nodes: &[&TreeNode],
    observed: &ObservedIndex<'_>,
    pending: &mut Vec<ChainQuery>,
) -> ResumePoint {
    let mut candidates = chain_nodes
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, node)| node.status == TreeNodeStatus::OnChain);

    for (index, node) in candidates.by_ref() {
        let query = ChainQuery::TxConfirmed(node.node_tx.compute_txid());
        match observed.get(&query) {
            Some(ChainResult::Confirmed {
                confirmed: true,
                block_height,
            }) => {
                trace!(node = %node.id, "walk: resuming below the deepest confirmed node");
                return ResumePoint::Below {
                    index,
                    block_height: *block_height,
                };
            }
            // Not in a block: a label that was never true, or one a reorg undid.
            // Its parent is the next place to look.
            Some(ChainResult::Confirmed {
                confirmed: false, ..
            }) => {}
            // Unreadable, so nothing is known. Start from the deposit, where the
            // walk's own fallbacks apply.
            Some(_) => return ResumePoint::Deposit,
            None => {
                pending.push(query);
                return ResumePoint::Awaiting;
            }
        }
    }
    ResumePoint::Deposit
}

/// Where [`resume_point`] says a branch walk should begin.
enum ResumePoint {
    /// Start below the node at this index, which is confirmed, along with every
    /// node above it.
    Below {
        index: usize,
        /// The block the node at `index` is in. The nodes above it are in a block
        /// too, by the same spend chain, but which one was never asked.
        block_height: Option<u32>,
    },
    /// Nothing is known to be on-chain: start at the deposit.
    Deposit,
    /// A lookup is outstanding; nothing to do until it is answered.
    Awaiting,
}

/// Follows the confirmed spender from the deposit down one branch, classifying
/// each node into `nodes`/`refunds`. Stops (emitting the next lookup into
/// `pending`) at the first output whose spender is not yet observed.
#[expect(clippy::too_many_lines)]
fn walk_branch(
    node_map: &HashMap<TreeNodeId, TreeNode>,
    leaf_id: &TreeNodeId,
    observed: &ObservedIndex<'_>,
    walk: &mut ExitChainWalk,
) {
    let ExitChainWalk {
        nodes,
        refunds,
        stopped,
        unverified,
        unverifiable_confirmed,
        sweeps: _,
        pending,
    } = walk;
    let Some(leaf) = node_map.get(leaf_id) else {
        return;
    };
    let Ok(chain_nodes) = walk_unilateral_exit_chain(node_map, leaf) else {
        return;
    };
    let Some(root) = chain_nodes.first() else {
        return;
    };
    let Some(deposit_outpoint) = root.node_tx.input.first().map(|i| i.previous_output) else {
        return;
    };

    let resume = resume_point(&chain_nodes, observed, pending);
    let start = match resume {
        ResumePoint::Awaiting => return,
        ResumePoint::Deposit => 0,
        ResumePoint::Below {
            index,
            block_height,
        } => {
            for (i, node) in chain_nodes.iter().take(index.saturating_add(1)).enumerate() {
                nodes.insert(
                    node.id.clone(),
                    NodeState::ConfirmedCpfp {
                        // Only the node that was checked has a known height.
                        block_height: if i == index { block_height } else { None },
                    },
                );
            }
            // The leaf itself was the confirmed one, so its refund is all that is
            // left, and that is read separately.
            if index.saturating_add(1) >= chain_nodes.len() {
                return;
            }
            index.saturating_add(1)
        }
    };

    // Confirmed parent's node_tx txid; `None` at the root (spends the deposit).
    let mut prev_confirmed_txid: Option<Txid> = start
        .checked_sub(1)
        .and_then(|i| chain_nodes.get(i))
        .map(|node| node.node_tx.compute_txid());
    for node in chain_nodes.iter().skip(start) {
        let is_leaf = &node.id == leaf_id;
        let live_outpoint = match prev_confirmed_txid {
            Some(txid) => OutPoint {
                txid,
                // The index the node spends in its parent is the one its own
                // transaction carries, not the one the operators report:
                // operators predating buildonspark/spark@c8bfcfcf ("Use leaf
                // parent vout in renew signing") report the index the leaf held
                // under its previous parent after a timelock renewal, which
                // would walk the wrong output. This path has to hold without
                // the operators, so a stale index cannot wait for a swap.
                vout: node
                    .node_tx
                    .input
                    .first()
                    .map_or(node.vout, |input| input.previous_output.vout),
            },
            None => deposit_outpoint,
        };
        let query = ChainQuery::Outspend(live_outpoint);
        let Some(result) = observed.get(&query) else {
            trace!(%leaf_id, node = %node.id, %live_outpoint, "walk: awaiting outspend");
            pending.push(query);
            return;
        };
        let info = match result {
            ChainResult::Spend(Some(info)) if info.confirmed => *info,
            // The scan ignores a spender that is only in the mempool. No spender
            // in a block: the frontier, built from here. Its confirmed parent funds
            // it from its on-chain CPFP change.
            ChainResult::Spend(_) => {
                trace!(%leaf_id, node = %node.id, "walk: frontier reached (no spender in a block)");
                return;
            }
            ChainResult::Unavailable => {
                // Chain lookup failed. Fall back to operator status: OnChain =>
                // assume cpfp-confirmed (skip the child, continue) so we don't
                // double-spend an already-spent anchor. It can't tell cpfp from a
                // direct/foreign confirmation; a wrong guess surfaces on the next
                // lookup, and any refund is still adopted independently.
                if node.status == TreeNodeStatus::OnChain {
                    warn!(
                        %leaf_id, node = %node.id,
                        "walk: chain lookup failed, operators report OnChain; assuming cpfp-confirmed"
                    );
                    nodes.insert(
                        node.id.clone(),
                        NodeState::ConfirmedCpfp { block_height: None },
                    );
                    unverifiable_confirmed.insert(node.id.clone());
                    if is_leaf {
                        return;
                    }
                    prev_confirmed_txid = Some(node.node_tx.compute_txid());
                    continue;
                }
                trace!(%leaf_id, node = %node.id, "walk: lookup unavailable, node unverified");
                unverified.insert(node.id.clone());
                return;
            }
            _ => return,
        };
        let node_txid = node.node_tx.compute_txid();
        let direct_txid = node.direct_tx.as_ref().map(Transaction::compute_txid);

        if info.spender_txid == node_txid {
            trace!(%leaf_id, node = %node.id, is_leaf, "walk: confirmed via cpfp node_tx");
            nodes.insert(
                node.id.clone(),
                NodeState::ConfirmedCpfp {
                    block_height: info.block_height,
                },
            );
            if is_leaf {
                return;
            }
            prev_confirmed_txid = Some(node_txid);
        } else if is_leaf && direct_txid == Some(info.spender_txid) {
            // A leaf is terminal, so its own direct spend is recoverable via the
            // direct refund, if held.
            if node.direct_refund_tx.is_some() {
                trace!(%leaf_id, node = %node.id, "walk: leaf went direct, driving direct refund");
                nodes.insert(
                    node.id.clone(),
                    NodeState::ConfirmedDirect {
                        block_height: info.block_height,
                    },
                );
                refunds.insert(leaf_id.clone(), RefundState::DriveDirect);
            } else {
                trace!(%leaf_id, node = %node.id, "walk: leaf went direct but no direct refund held; branch stopped");
                stopped.insert(leaf_id.clone());
            }
            return;
        } else {
            // A foreign/renewed tx, or an intermediate's own direct split whose
            // children can't continue (they spend the cpfp output it never makes).
            trace!(%leaf_id, node = %node.id, spender = %info.spender_txid, "walk: cpfp lineage taken by an uncontinuable tx, branch stopped");
            stopped.insert(leaf_id.clone());
            return;
        }
    }
}

/// Where following a leaf's refund through `observed` ends.
enum RefundTrail {
    /// A query it needs has no result yet. The query is in `pending`.
    Pending,
    /// The chain service returned no result for a query.
    Unavailable,
    /// The listing of the address contradicts itself.
    Unreadable,
    /// No output of the address is in a block: the refund is not on-chain.
    NotOnChain,
    /// The output in a block that no transaction in a block has as input: the
    /// refund's, or that of the child paying the refund's fee.
    Unspent(AddressUtxo),
    /// The sweep of the refund, in a block.
    Swept {
        txid: Txid,
        block_height: Option<u32>,
    },
}

/// Follows a leaf's refund from its address. The address scan returns every
/// output paid to it, spent or not, so its one refund output is found even after
/// a sweep has it as input. The [`ChainQuery::Outspend`] of that output then
/// tells the states apart:
///
/// - unspent, or an input of a transaction in no block: [`RefundTrail::Unspent`],
/// - an input of a transaction in a block that pays the address again: that
///   output takes the refund's place and is followed the same way,
/// - an input of any other transaction in a block: [`RefundTrail::Swept`].
fn follow_refund(
    leaf_id: &TreeNodeId,
    address: &Address,
    observed: &ObservedIndex<'_>,
    pending: &mut Vec<ChainQuery>,
) -> RefundTrail {
    let scan_query = ChainQuery::RefundAddress {
        leaf_id: leaf_id.clone(),
        address: address.clone(),
    };
    let Some(result) = observed.get(&scan_query) else {
        pending.push(scan_query);
        return RefundTrail::Pending;
    };
    let txos = match result {
        ChainResult::AddressUtxos(txos) => txos,
        ChainResult::Unavailable => return RefundTrail::Unavailable,
        _ => return RefundTrail::NotOnChain,
    };
    // Only one refund variant lands, but once it has the address is public and a
    // later payment to it is listed first, so the refund is the largest confirmed
    // output. No confirmed output means the refund is not on-chain yet.
    let Some(mut txo) = txos.iter().filter(|t| t.confirmed).max_by_key(|t| t.value) else {
        return RefundTrail::NotOnChain;
    };
    let mut steps: usize = 0;
    loop {
        // Each step moves to another listed output, so more steps than outputs
        // means the listing contradicts itself.
        steps = steps.saturating_add(1);
        if steps > txos.len() {
            return RefundTrail::Unreadable;
        }
        let outspend_query = ChainQuery::Outspend(OutPoint {
            txid: txo.txid,
            vout: txo.vout,
        });
        let Some(spend) = observed.get(&outspend_query) else {
            pending.push(outspend_query);
            return RefundTrail::Pending;
        };
        let (spender, block_height) = match spend {
            ChainResult::Spend(Some(info)) if info.confirmed => {
                (info.spender_txid, info.block_height)
            }
            ChainResult::Unavailable => return RefundTrail::Unavailable,
            _ => return RefundTrail::Unspent(*txo),
        };
        // A child that pays the refund's fee out of its value pays the leaf's key
        // again.
        let Some(next) = txos
            .iter()
            .filter(|t| t.confirmed && t.txid == spender)
            .max_by_key(|t| t.value)
        else {
            return RefundTrail::Swept {
                txid: spender,
                block_height,
            };
        };
        txo = next;
    }
}

/// Resolves a leaf's refund from its address, see [`follow_refund`]:
///
/// - unspent: [`RefundState::Adopted`], swept by the build,
/// - swept: [`RefundState::Swept`], nothing left to do,
/// - spent by an unconfirmed tx: still [`RefundState::Adopted`], so a sweep sitting
///   in the mempool is rebuilt and handed back to rebroadcast rather than dropped.
///
/// No confirmed output means the refund was never broadcast: left unresolved to
/// drive fresh.
fn interpret_refund(
    leaf_id: &TreeNodeId,
    address: &Address,
    observed: &ObservedIndex<'_>,
    refunds: &mut HashMap<TreeNodeId, RefundState>,
    sweeps: &mut HashMap<TreeNodeId, (Txid, Option<u32>)>,
    unverified: &mut HashSet<TreeNodeId>,
    pending: &mut Vec<ChainQuery>,
) {
    let txo = match follow_refund(leaf_id, address, observed, pending) {
        RefundTrail::Pending | RefundTrail::NotOnChain => return,
        RefundTrail::Unavailable | RefundTrail::Unreadable => {
            unverified.insert(leaf_id.clone());
            return;
        }
        RefundTrail::Swept { txid, block_height } => {
            trace!(%leaf_id, sweep = %txid, "interpret_chain: refund swept");
            refunds.insert(leaf_id.clone(), RefundState::Swept);
            sweeps.insert(leaf_id.clone(), (txid, block_height));
            return;
        }
        RefundTrail::Unspent(txo) => txo,
    };
    let refund_outpoint = OutPoint {
        txid: txo.txid,
        vout: txo.vout,
    };

    let tx_query = ChainQuery::Transaction(txo.txid);
    let Some(result) = observed.get(&tx_query) else {
        pending.push(tx_query);
        return;
    };
    let tx = match result {
        ChainResult::Transaction(tx) => tx.clone(),
        ChainResult::Unavailable => {
            unverified.insert(leaf_id.clone());
            return;
        }
        _ => return,
    };
    trace!(%leaf_id, txid = %txo.txid, value = txo.value, "interpret_chain: adopting on-chain refund");
    refunds.insert(
        leaf_id.clone(),
        RefundState::Adopted(ConfirmedRefund {
            tx,
            outpoint: refund_outpoint,
            value: txo.value,
            block_height: txo.block_height,
        }),
    );
}

/// Builds a complete unilateral exit from a `prepared` quote, the `state` a
/// [`scan_exit_chain`] resolved. A default `state` builds a fresh full exit.
///
/// Reads no chain of its own: the tree is in `state` and the funding was
/// resolved into the plan by [`scan_funding`]. Each not-yet-confirmed tx gets an
/// unsigned CPFP child that pays its fee; confirmed nodes and adopted refunds
/// are emitted without one. Each refund output is swept under the key derived
/// from its leaf's node id, the key a wallet's leaves are held under. The child
/// of a refund without an anchor is left unsigned for
/// [`SparkWallet::build_unilateral_exit`](crate::SparkWallet::build_unilateral_exit)
/// to sign.
pub(crate) fn build_unilateral_exit(
    plan: &UnilateralExitPlan,
    state: &ExitChainState,
    fee_rate_sat_per_kw: u64,
) -> Result<UnilateralExitBuild, SparkWalletError> {
    let interpretation = interpret_chain(plan, state);
    let mut build = build_exit(plan, &interpretation.resolved, fee_rate_sat_per_kw)?;
    flag_unverified_txs(&mut build, &interpretation);
    Ok(build)
}

/// Upgrades `Unconfirmed` to `Unverified` for txs whose chain lookup failed (the
/// build is chain-blind, so this is applied afterward).
fn flag_unverified_txs(build: &mut UnilateralExitBuild, interpretation: &ChainInterpretation) {
    for tx in build.branches.iter_mut().flat_map(|b| b.txs.iter_mut()) {
        if tx.status == ExitTxStatus::Unconfirmed
            && let Some(id) = &tx.node_id
            && interpretation.unverified.contains(id)
        {
            tx.status = ExitTxStatus::Unverified;
        }
    }
}

/// Assembles the unsigned transactions from a `plan` and a `resolved` on-chain
/// state, chain-independently. See [`build_unilateral_exit`].
#[expect(clippy::too_many_lines)]
pub(crate) fn build_exit(
    plan: &UnilateralExitPlan,
    resolved: &ResolvedExitState,
    fee_rate_sat_per_kw: u64,
) -> Result<UnilateralExitBuild, SparkWalletError> {
    let node_map = &plan.tree_nodes;

    // Always the plan's own fan-out. One that already confirmed never reaches
    // here: its outputs were traced back as funding, so the plan assigned them
    // to branches and built none.
    let fan_out = plan.fan_out_psbt.as_ref().map(|psbt| ExitTx {
        kind: ExitTxKind::FanOut,
        node_id: None,
        txid: psbt.unsigned_tx.compute_txid(),
        base_tx: psbt.unsigned_tx.clone(),
        to_sign: Some(psbt.clone()),
        cpfp_tx: None,
        csv_timelock_blocks: None,
        depends_on: vec![],
        status: ExitTxStatus::Unconfirmed,
    });
    let fan_out_txid = fan_out.as_ref().map(|f| f.txid);
    // A CPFP child with a fan-out output as an input depends on the fan-out.
    let fan_out_dependency = |child: &CpfpChild| {
        fan_out_txid.filter(|fan_out| {
            child
                .psbt
                .unsigned_tx
                .input
                .iter()
                .any(|input| input.previous_output.txid == *fan_out)
        })
    };
    let mut children = CpfpChildren::new(&plan.funding, fee_rate_sat_per_kw);

    // A shared ancestor is bumped once, by the first branch that reaches it.
    let mut emitted: HashSet<Txid> = HashSet::new();
    let mut branches = Vec::with_capacity(plan.selected_leaves.len());
    let mut refund_outputs: Vec<RefundOutput> = Vec::new();
    let mut cpfp_fee_sat: u64 = 0;

    for selected in &plan.selected_leaves {
        let leaf_id = &selected.id;
        let leaf = node_map.get(leaf_id).ok_or_else(|| {
            SparkWalletError::Generic(format!("Leaf {leaf_id} missing from exit plan"))
        })?;
        let chain = walk_unilateral_exit_chain(node_map, leaf).map_err(|missing| {
            SparkWalletError::Generic(format!(
                "Incomplete ancestor chain for leaf {leaf_id}: parent {missing} missing"
            ))
        })?;

        let stopped = resolved.stopped.contains(leaf_id);
        if stopped {
            warn!(
                %leaf_id,
                "unilateral exit: branch STOPPED. Its cpfp lineage was taken on-chain by a \
                 transaction this SDK cannot continue (a foreign or timelock-renewed tx, or an \
                 intermediate node's own self-fee direct split). The branch drives no \
                 transactions. If a refund surfaces at the leaf's refund address it is still \
                 swept; otherwise these funds are not recoverable via unilateral exit (they \
                 were spent to, or reclaimed by, another owner)."
            );
        }
        let mut txs: Vec<ExitTx> = Vec::new();
        // Tracked so dependencies survive skipped shared ancestors.
        let mut prev_txid: Option<Txid> = None;

        let mut leaf_node_txid: Option<Txid> = None;

        // A stopped branch drives no nodes; only an adopted refund is swept below.
        if !stopped {
            for node in chain {
                let node_state = resolved.nodes.get(&node.id);
                let base_tx = if matches!(node_state, Some(NodeState::ConfirmedDirect { .. })) {
                    node.direct_tx.clone().ok_or_else(|| {
                        SparkWalletError::Generic(format!(
                            "Node {} resolved as direct but has no direct_tx",
                            node.id
                        ))
                    })?
                } else {
                    node.node_tx.clone()
                };
                let node_txid = base_tx.compute_txid();
                let parent_txid = prev_txid.replace(node_txid);
                if &node.id == leaf_id {
                    leaf_node_txid = Some(node_txid);
                }

                if emitted.insert(node_txid) {
                    let child = match node_state {
                        // Confirmed: its child already paid, and what that child
                        // left over came back as funding like any other input, so
                        // the chain keeps what it was assigned.
                        Some(_) => None,
                        None => Some(children.child_for(&node.node_tx)?),
                    };
                    let mut depends_on = Vec::new();
                    if let Some(p) = parent_txid {
                        depends_on.push(p);
                    }
                    if let Some(child) = &child {
                        cpfp_fee_sat = cpfp_fee_sat.saturating_add(child.fee_sat);
                        depends_on.extend(fan_out_dependency(child));
                    }
                    let to_sign = child.map(|child| child.psbt);
                    let status = match node_state {
                        Some(
                            NodeState::ConfirmedCpfp { block_height }
                            | NodeState::ConfirmedDirect { block_height },
                        ) => ExitTxStatus::Confirmed {
                            block_height: *block_height,
                        },
                        None => ExitTxStatus::Unconfirmed,
                    };
                    txs.push(ExitTx {
                        kind: ExitTxKind::Node,
                        node_id: Some(node.id.clone()),
                        txid: node_txid,
                        csv_timelock_blocks: csv_timelock(&base_tx),
                        base_tx,
                        to_sign,
                        cpfp_tx: None,
                        depends_on,
                        status,
                    });
                }
            }
        }

        // Resolved independently of the node walk, so an on-chain refund is
        // adopted even on a stopped branch.
        match resolved.refunds.get(leaf_id) {
            Some(RefundState::Adopted(adopted)) => {
                refund_outputs.push(RefundOutput {
                    outpoint: adopted.outpoint,
                    leaf_id: leaf_id.clone(),
                    value: adopted.value,
                    signing_key: LeafSigningKey {
                        derived_from: leaf_id.clone(),
                    },
                });
                txs.push(ExitTx {
                    kind: ExitTxKind::Refund,
                    node_id: Some(leaf_id.clone()),
                    txid: adopted.outpoint.txid,
                    csv_timelock_blocks: csv_timelock(&adopted.tx),
                    base_tx: adopted.tx.clone(),
                    to_sign: None,
                    cpfp_tx: None,
                    depends_on: vec![],
                    status: ExitTxStatus::Confirmed {
                        block_height: adopted.block_height,
                    },
                });
            }
            Some(RefundState::DriveDirect) => {
                let direct_refund = leaf.direct_refund_tx.clone().ok_or_else(|| {
                    SparkWalletError::Generic(format!(
                        "Leaf {leaf_id} went direct but has no direct_refund_tx"
                    ))
                })?;
                let refund_txid = direct_refund.compute_txid();
                let refund_value = refund_output_value(&direct_refund, leaf_id)?;
                let refund_csv = csv_timelock(&direct_refund);
                refund_outputs.push(RefundOutput {
                    outpoint: OutPoint {
                        txid: refund_txid,
                        vout: 0,
                    },
                    leaf_id: leaf_id.clone(),
                    value: refund_value,
                    signing_key: LeafSigningKey {
                        derived_from: leaf_id.clone(),
                    },
                });
                txs.push(ExitTx {
                    kind: ExitTxKind::Refund,
                    node_id: Some(leaf_id.clone()),
                    txid: refund_txid,
                    base_tx: direct_refund,
                    to_sign: None,
                    cpfp_tx: None,
                    csv_timelock_blocks: refund_csv,
                    depends_on: leaf_node_txid.into_iter().collect(),
                    status: ExitTxStatus::Unconfirmed,
                });
            }
            // Drive the cpfp refund with a fresh child; skipped on a stopped branch.
            None if !stopped => {
                let refund_tx = leaf.refund_tx.clone().ok_or_else(|| {
                    SparkWalletError::Generic(format!(
                        "Leaf {leaf_id} cannot be exited: no refund transaction"
                    ))
                })?;
                let refund_txid = refund_tx.compute_txid();
                let refund_value = refund_output_value(&refund_tx, leaf_id)?;
                let refund_csv = csv_timelock(&refund_tx);
                if has_anchor(&refund_tx) {
                    let child = children.child_for(&refund_tx)?;
                    cpfp_fee_sat = cpfp_fee_sat.saturating_add(child.fee_sat);
                    refund_outputs.push(RefundOutput {
                        outpoint: OutPoint {
                            txid: refund_txid,
                            vout: 0,
                        },
                        leaf_id: leaf_id.clone(),
                        value: refund_value,
                        signing_key: LeafSigningKey {
                            derived_from: leaf_id.clone(),
                        },
                    });
                    let mut depends_on: Vec<Txid> = leaf_node_txid.into_iter().collect();
                    depends_on.extend(fan_out_dependency(&child));
                    txs.push(ExitTx {
                        kind: ExitTxKind::Refund,
                        node_id: Some(leaf_id.clone()),
                        txid: refund_txid,
                        base_tx: refund_tx,
                        to_sign: Some(child.psbt),
                        cpfp_tx: None,
                        csv_timelock_blocks: refund_csv,
                        depends_on,
                        status: ExitTxStatus::Unconfirmed,
                    });
                } else {
                    let child = build_anchorless_refund_child(&refund_tx, fee_rate_sat_per_kw)?;
                    refund_outputs.push(RefundOutput {
                        outpoint: OutPoint {
                            txid: child.tx.compute_txid(),
                            vout: 0,
                        },
                        leaf_id: leaf_id.clone(),
                        value: refund_value.saturating_sub(child.fee_sat),
                        signing_key: LeafSigningKey {
                            derived_from: leaf_id.clone(),
                        },
                    });
                    txs.push(ExitTx {
                        kind: ExitTxKind::Refund,
                        node_id: Some(leaf_id.clone()),
                        txid: refund_txid,
                        base_tx: refund_tx,
                        to_sign: None,
                        cpfp_tx: Some(child.tx),
                        csv_timelock_blocks: refund_csv,
                        depends_on: leaf_node_txid.into_iter().collect(),
                        status: ExitTxStatus::Unconfirmed,
                    });
                }
            }
            Some(RefundState::Swept) | None => {}
        }

        branches.push(ExitBranch {
            leaf_id: leaf_id.clone(),
            txs,
        });
    }

    let cpfp_change_inputs: Vec<CpfpChangeInput> = children
        .swept_changes()
        .into_iter()
        .map(|change| CpfpChangeInput {
            outpoint: change.outpoint,
            witness_utxo: change.witness_utxo,
            signed_input_weight: change.signed_input_weight,
        })
        .collect();
    let recoverable_value_sat = plan
        .selected_leaves
        .iter()
        .map(|l| l.value)
        .fold(0u64, u64::saturating_add);
    let fanout_fee_sat = fresh_fan_out_fee(plan, fan_out.as_ref());
    let refund_fee_sat = refund_outputs
        .iter()
        .filter_map(|output| {
            let leaf = node_map.get(&output.leaf_id)?;
            Some(leaf.value.saturating_sub(output.value))
        })
        .fold(0u64, u64::saturating_add);

    debug!(
        has_fan_out = fan_out.is_some(),
        branches = branches.len(),
        refund_outputs = refund_outputs.len(),
        cpfp_change_inputs = cpfp_change_inputs.len(),
        recoverable_value_sat,
        cpfp_fee_sat,
        fanout_fee_sat,
        refund_fee_sat,
        "build_unilateral_exit: assembled"
    );
    Ok(UnilateralExitBuild {
        fan_out,
        branches,
        refund_outputs,
        cpfp_change_inputs,
        recoverable_value_sat,
        cpfp_fee_sat,
        fanout_fee_sat,
        refund_fee_sat,
    })
}

/// Builds each CPFP child from the inputs its chain has left: the chain's
/// funding for the first child, and the change output of the previous child for
/// each later one.
struct CpfpChildren {
    /// The index of each CPFP parent's chain, by the parent's txid, and whether
    /// the sweep spends the change of its CPFP child: the child of the last
    /// parent of a chain with `sweep_change`.
    chain_of: HashMap<Txid, (usize, bool)>,
    /// Per chain, the inputs of its next CPFP child.
    next: Vec<Vec<CpfpInput>>,
    /// Per chain, whether `child_for` built the child whose change the sweep
    /// spends, in which case `next` holds that change.
    swept: Vec<bool>,
    fee_rate_sat_per_kw: u64,
}

impl CpfpChildren {
    fn new(funding: &[CpfpFunding], fee_rate_sat_per_kw: u64) -> Self {
        let chain_of = funding
            .iter()
            .enumerate()
            .flat_map(|(index, f)| {
                let last = f.chain.parents.len().saturating_sub(1);
                let sweep_change = f.chain.sweep_change;
                f.chain
                    .parents
                    .iter()
                    .enumerate()
                    .map(move |(i, p)| (p.txid, (index, sweep_change && i == last)))
            })
            .collect();
        Self {
            chain_of,
            next: funding.iter().map(|f| f.inputs.clone()).collect(),
            swept: vec![false; funding.len()],
            fee_rate_sat_per_kw,
        }
    }

    /// Builds the CPFP child of `parent`. The parents of one chain have to come
    /// in the chain's order, root to leaf: each child has the change of the
    /// child before it as its input.
    fn child_for(&mut self, parent: &Transaction) -> Result<CpfpChild, SparkWalletError> {
        let txid = parent.compute_txid();
        let (index, swept) = *self.chain_of.get(&txid).ok_or_else(|| {
            SparkWalletError::Generic(format!("The exit plan has no funding for {txid}"))
        })?;
        let (Some(next), Some(chain_swept)) = (self.next.get_mut(index), self.swept.get_mut(index))
        else {
            return Err(SparkWalletError::Generic(format!(
                "The exit plan has no chain {index}"
            )));
        };
        let child = build_cpfp_child(parent, next, self.fee_rate_sat_per_kw)?;
        *next = vec![child.change_input.clone()];
        *chain_swept |= swept;
        Ok(child)
    }

    /// The changes the sweep spends: that of the last parent's CPFP child, for
    /// every chain with `sweep_change` whose last parent got one.
    fn swept_changes(self) -> Vec<CpfpInput> {
        self.next
            .into_iter()
            .zip(self.swept)
            .filter(|(_, swept)| *swept)
            .flat_map(|(change, _)| change)
            .collect()
    }
}

/// The fee a freshly-broadcast fan-out pays (its inputs minus its outputs). Zero
/// when there is no fan-out or it was adopted already-confirmed (fee paid).
fn fresh_fan_out_fee(plan: &UnilateralExitPlan, fan_out: Option<&ExitTx>) -> u64 {
    let (Some(psbt), Some(fan_out)) = (&plan.fan_out_psbt, fan_out) else {
        return 0;
    };
    // A fan-out with nothing to sign was adopted from a confirmed one.
    if fan_out.to_sign.is_none() {
        return 0;
    }
    let in_value: u64 = psbt
        .inputs
        .iter()
        .filter_map(|i| i.witness_utxo.as_ref())
        .map(|o| o.value.to_sat())
        .fold(0u64, u64::saturating_add);
    let out_value: u64 = fan_out
        .base_tx
        .output
        .iter()
        .map(|o| o.value.to_sat())
        .fold(0u64, u64::saturating_add);
    in_value.saturating_sub(out_value)
}

/// The value of a refund tx's swept output (vout 0).
fn refund_output_value(
    refund_tx: &Transaction,
    leaf_id: &TreeNodeId,
) -> Result<u64, SparkWalletError> {
    Ok(refund_tx
        .output
        .first()
        .ok_or_else(|| {
            SparkWalletError::Generic(format!("refund tx for leaf {leaf_id} has no outputs"))
        })?
        .value
        .to_sat())
}

#[cfg(test)]
fn to_node_map(nodes: Vec<TreeNode>) -> HashMap<TreeNodeId, TreeNode> {
    nodes.into_iter().map(|n| (n.id.clone(), n)).collect()
}

#[cfg(test)]
mod exit_build_tests;

#[cfg(test)]
mod interpret_tests;

#[cfg(test)]
mod per_node_build_tests;
