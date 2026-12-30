use std::collections::{HashMap, HashSet};

use bitcoin::{
    Address, Amount, OutPoint, Script, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness,
    absolute::LockTime, secp256k1::Secp256k1, transaction::Version,
};
use spark::{
    services::Fee,
    tree::{TreeNode, TreeNodeId, TreeNodeStatus},
};

use crate::unilateral_exit::{ChainQuery, ChainResult, Observation, ObservedIndex};

/// The on-chain output holding a leaf's funds after a watchtower exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchtowerExitOutput {
    pub leaf_id: TreeNodeId,
    pub outpoint: OutPoint,
    pub tx_out: TxOut,
}

/// Where a leaf's funds are after a watchtower exit, read from the results of
/// a scan's queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchtowerExitLookup {
    /// In a direct tx that is in a block.
    Found {
        output: WatchtowerExitOutput,
        /// Unset when the result does not name the block.
        block_height: Option<u32>,
    },
    /// In the direct tx the nearest on-chain ancestor holds. No result has a
    /// direct tx of that ancestor in a block.
    Unconfirmed(WatchtowerExitOutput),
    /// The direct tx has no output to the leaf's key, so the operators co-sign
    /// no recovery of the leaf.
    Unrecoverable,
    /// The leaf's own refunds recover it.
    Unilateral,
    NotFound,
    /// A query the lookup needs has no result.
    Pending,
}

enum Spender {
    NodeTx,
    DirectTx,
    Other,
}

impl Spender {
    fn of(tx: &Transaction, node: &TreeNode, direct_tx: &Transaction) -> Self {
        if tx.compute_txid() == node.node_tx.compute_txid() {
            Self::NodeTx
        } else if is_direct_tx_of(tx, direct_tx) {
            Self::DirectTx
        } else {
            Self::Other
        }
    }
}

/// The confirmed spend of a node's parent output, as far as the chain shows.
enum Spend<'a> {
    NotShown,
    By(&'a Transaction, Option<u32>),
    /// By a transaction in a block, for which the chain service returned something else.
    Unread,
    /// The query for the output's spend has no result.
    OutspendUnknown,
    /// The query for the transaction that spent the output has no result.
    SpenderUnknown,
}

pub struct WatchtowerExitScan {
    pub lookups: HashMap<TreeNodeId, WatchtowerExitLookup>,
    /// The queries the caller has yet to execute.
    pub pending: Vec<ChainQuery>,
}

/// Looks up the on-chain output holding the funds of each of `leaves`. `nodes`
/// holds their ancestors, which an on-chain leaf does not need. Run it again
/// with the results of `pending` until none is left.
#[expect(clippy::implicit_hasher)]
pub fn scan_watchtower_exits(
    leaves: &[TreeNode],
    nodes: &HashMap<TreeNodeId, TreeNode>,
    observed: &[Observation],
) -> WatchtowerExitScan {
    let index = ObservedIndex::new(observed);
    let mut pending = Vec::new();
    let mut lookups = HashMap::new();
    for leaf in leaves {
        let executed = pending.len();
        let lookup = lookup_output(leaf, nodes, &index, &mut pending);
        let lookup = if pending.len() > executed {
            WatchtowerExitLookup::Pending
        } else {
            lookup
        };
        lookups.insert(leaf.id.clone(), lookup);
    }
    let mut seen = HashSet::new();
    pending.retain(|query| seen.insert(query.clone()));
    WatchtowerExitScan { lookups, pending }
}

fn lookup_output(
    leaf: &TreeNode,
    nodes: &HashMap<TreeNodeId, TreeNode>,
    observed: &ObservedIndex<'_>,
    pending: &mut Vec<ChainQuery>,
) -> WatchtowerExitLookup {
    // The funds of a recovered leaf are in a direct tx of its nearest on-chain
    // ancestor, or in the leaf's own direct tx: at another fee, or the one it
    // holds when it has no direct refund. A direct tx of the ancestor and the
    // ancestor's node tx have the same input, so when the direct tx is in a
    // block, no transaction below the ancestor is, and the leaf's own input is
    // unspent. The SDK therefore queries the ancestor's input first, and the
    // leaf's own input only when the ancestor's direct tx is in no block. It
    // does so only when that direct tx has an output to the leaf's key: without
    // one it holds the leaf's funds at no fee.
    if leaf.status == TreeNodeStatus::WatchtowerExitRecovered
        && let Some(ancestor) = nearest_on_chain_ancestor(leaf, nodes)
        && let Some(direct_tx) = ancestor.direct_tx.as_ref()
        && output_paying_leaf(leaf, direct_tx).is_some()
    {
        let queued = pending.len();
        match confirmed_spend(ancestor, direct_tx, observed, pending) {
            Spend::By(spender, block_height)
                if matches!(Spender::of(spender, ancestor, direct_tx), Spender::DirectTx) =>
            {
                return output_paying_leaf(leaf, spender).map_or(
                    WatchtowerExitLookup::Unrecoverable,
                    |output| WatchtowerExitLookup::Found {
                        output,
                        block_height,
                    },
                );
            }
            _ if pending.len() > queued => return WatchtowerExitLookup::Pending,
            _ => {}
        }
    }

    let mut visited = HashSet::new();
    let mut node = nodes.get(&leaf.id).unwrap_or(leaf);
    // Whether the spend of the leaf's own parent output has no result.
    let mut own_spend_unknown = false;
    loop {
        // The operators supply the parent ids, so a cycle is possible.
        if !visited.insert(node.id.clone()) {
            return WatchtowerExitLookup::NotFound;
        }
        let is_leaf = node.id == leaf.id;
        let on_chain = node.status == TreeNodeStatus::OnChain;
        // The operators report an on-chain leaf as recovered once they co-sign
        // its recovery.
        let recovered = is_leaf && node.status == TreeNodeStatus::WatchtowerExitRecovered;
        if (on_chain || recovered)
            && let Some(direct_tx) = node.direct_tx.as_ref()
        {
            let queued = pending.len();
            match confirmed_spend(node, direct_tx, observed, pending) {
                Spend::By(spender, block_height) => {
                    let held = spender.compute_txid() == direct_tx.compute_txid();
                    // A leaf's direct refund spends the direct tx it holds and
                    // no other. A leaf renewed at a zero timelock has none.
                    let refunded = is_leaf && held && node.direct_refund_tx.is_some();
                    return match Spender::of(spender, node, direct_tx) {
                        Spender::DirectTx if !refunded => output_paying_leaf(leaf, spender).map_or(
                            WatchtowerExitLookup::Unrecoverable,
                            |output| WatchtowerExitLookup::Found {
                                output,
                                block_height,
                            },
                        ),
                        // A leaf's other refunds spend the output of its node tx.
                        Spender::NodeTx | Spender::DirectTx if is_leaf && on_chain => {
                            WatchtowerExitLookup::Unilateral
                        }
                        _ => WatchtowerExitLookup::NotFound,
                    };
                }
                Spend::Unread => return WatchtowerExitLookup::NotFound,
                Spend::SpenderUnknown => return WatchtowerExitLookup::Pending,
                // The SDK waits for the result of the leaf's own input before it
                // queries an ancestor: the leaf's own direct tx may be the one
                // in a block.
                Spend::OutspendUnknown if is_leaf && pending.len() > queued => {
                    return WatchtowerExitLookup::Pending;
                }
                Spend::OutspendUnknown if is_leaf => own_spend_unknown = true,
                Spend::NotShown | Spend::OutspendUnknown if on_chain && !is_leaf => {
                    // The leaf's own direct tx may be the one in a block.
                    if own_spend_unknown {
                        return WatchtowerExitLookup::Pending;
                    }
                    return output_paying_leaf(leaf, direct_tx).map_or(
                        WatchtowerExitLookup::Unrecoverable,
                        WatchtowerExitLookup::Unconfirmed,
                    );
                }
                Spend::NotShown | Spend::OutspendUnknown => {}
            }
        }
        let not_found = if own_spend_unknown {
            WatchtowerExitLookup::Pending
        } else {
            WatchtowerExitLookup::NotFound
        };
        // The ancestors of an on-chain node confirmed through their node txs, so
        // none of them holds the funds.
        if on_chain {
            return not_found;
        }
        let Some(parent) = node.parent_node_id.as_ref().and_then(|id| nodes.get(id)) else {
            return not_found;
        };
        node = parent;
    }
}

/// The output for `leaf` in the direct tx its nearest on-chain ancestor holds:
/// where the leaf's funds are when that direct tx is the one in a block.
#[expect(clippy::implicit_hasher)]
pub fn assumed_watchtower_exit_output(
    leaf: &TreeNode,
    nodes: &HashMap<TreeNodeId, TreeNode>,
) -> Option<WatchtowerExitOutput> {
    let direct_tx = nearest_on_chain_ancestor(leaf, nodes)?.direct_tx.as_ref()?;
    output_paying_leaf(leaf, direct_tx)
}

/// The nearest ancestor of `leaf` among `nodes` that the operators report as
/// on-chain.
fn nearest_on_chain_ancestor<'a>(
    leaf: &TreeNode,
    nodes: &'a HashMap<TreeNodeId, TreeNode>,
) -> Option<&'a TreeNode> {
    let mut visited = HashSet::new();
    let mut parent_id = nodes.get(&leaf.id).unwrap_or(leaf).parent_node_id.clone();
    while let Some(id) = parent_id.take() {
        // The operators supply the parent ids, so a cycle is possible.
        if !visited.insert(id.clone()) {
            return None;
        }
        let node = nodes.get(&id)?;
        if node.status == TreeNodeStatus::OnChain {
            return Some(node);
        }
        parent_id.clone_from(&node.parent_node_id);
    }
    None
}

/// A lookup missing from `observed` is added to `pending`.
fn confirmed_spend<'a>(
    node: &'a TreeNode,
    direct_tx: &'a Transaction,
    observed: &ObservedIndex<'a>,
    pending: &mut Vec<ChainQuery>,
) -> Spend<'a> {
    let Some(input) = direct_tx.input.first() else {
        return Spend::NotShown;
    };
    let query = ChainQuery::Outspend(input.previous_output);
    let (txid, block_height) = match observed.get(&query) {
        None => {
            pending.push(query);
            return Spend::OutspendUnknown;
        }
        Some(ChainResult::Unavailable) => return Spend::OutspendUnknown,
        Some(ChainResult::Spend(Some(spend))) if spend.confirmed => {
            (spend.spender_txid, spend.block_height)
        }
        Some(_) => return Spend::NotShown,
    };
    for held in [&node.node_tx, direct_tx] {
        if held.compute_txid() == txid {
            return Spend::By(held, block_height);
        }
    }
    let query = ChainQuery::Transaction(txid);
    match observed.get(&query) {
        None => {
            pending.push(query);
            Spend::SpenderUnknown
        }
        Some(ChainResult::Unavailable) => Spend::SpenderUnknown,
        Some(ChainResult::Transaction(tx)) if tx.compute_txid() == txid => {
            Spend::By(tx, block_height)
        }
        Some(_) => Spend::Unread,
    }
}

// The operators hold the direct tx at other fees as well, which differ only in
// the amount paid.
fn is_direct_tx_of(tx: &Transaction, direct_tx: &Transaction) -> bool {
    matches!(
        (tx.input.as_slice(), direct_tx.input.first()),
        ([input], Some(direct)) if input.previous_output == direct.previous_output
            && input.sequence == direct.sequence
    )
}

fn output_paying_leaf(leaf: &TreeNode, direct_tx: &Transaction) -> Option<WatchtowerExitOutput> {
    let leaf_script = ScriptBuf::new_p2tr(
        &Secp256k1::verification_only(),
        leaf.verifying_public_key.x_only_public_key().0,
        None,
    );
    let (vout, tx_out) = direct_tx
        .output
        .iter()
        .enumerate()
        .find(|(_, output)| output.script_pubkey == leaf_script)?;
    Some(WatchtowerExitOutput {
        leaf_id: leaf.id.clone(),
        outpoint: OutPoint {
            txid: direct_tx.compute_txid(),
            vout: u32::try_from(vout).ok()?,
        },
        tx_out: tx_out.clone(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsignedWatchtowerExitRecovery {
    pub tx: Transaction,
    pub fee_sat: u64,
    /// The size the transaction has once signed.
    pub vsize: u64,
}

/// `None` when the fee leaves the destination nothing. A fee below the relay
/// minimum, or one that leaves less than the dust limit, is built as asked, for
/// a miner reached directly.
pub fn build_watchtower_exit_recovery(
    output: &WatchtowerExitOutput,
    destination: &Address,
    fee: Fee,
) -> Option<UnsignedWatchtowerExitRecovery> {
    recovery_of(
        output.outpoint,
        output.tx_out.value,
        destination.script_pubkey(),
        fee,
    )
}

/// The amount of a recovery's output to `script_pubkey`, for an input holding
/// `value` and at `fee`. `None` when it is below the dust limit of
/// `script_pubkey`: nodes do not relay such a recovery.
pub fn watchtower_exit_recovery_payout(
    value: Amount,
    script_pubkey: &Script,
    fee: Fee,
) -> Option<Amount> {
    let recovery = recovery_of(OutPoint::null(), value, script_pubkey.to_owned(), fee)?;
    let payout = recovery.tx.output.first()?.value;
    (payout >= script_pubkey.minimal_non_dust()).then_some(payout)
}

fn recovery_of(
    outpoint: OutPoint,
    value: Amount,
    script_pubkey: ScriptBuf,
    fee: Fee,
) -> Option<UnsignedWatchtowerExitRecovery> {
    let mut recovery_tx = Transaction {
        // The version of the recovery the operators' own SDK builds.
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: outpoint,
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            // Sized with the key-path signature it will carry.
            witness: Witness::from_slice(&[[0u8; 64]]),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::ZERO,
            script_pubkey,
        }],
    };
    let vsize = recovery_tx.vsize() as u64;
    recovery_tx.input.first_mut()?.witness = Witness::new();

    let fee_sat = fee.to_sats(vsize);
    let payout = value.to_sat().checked_sub(fee_sat)?;
    if payout == 0 {
        return None;
    }
    recovery_tx.output.first_mut()?.value = Amount::from_sat(payout);
    Some(UnsignedWatchtowerExitRecovery {
        tx: recovery_tx,
        fee_sat,
        vsize,
    })
}

#[cfg(test)]
mod tests;
