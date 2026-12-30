use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    str::FromStr,
};

use bitcoin::{
    Address, Amount, OutPoint, ScriptBuf, Transaction, TxOut, Txid,
    consensus::encode::{deserialize_hex, serialize_hex},
    hex::{DisplayHex, FromHex},
};
use spark_wallet::{
    ChainQuery, ChainResult, Observation, SparkWalletError, TreeNode, TreeNodeId, TreeNodeStatus,
    UnsignedWatchtowerExitRecovery, WatchtowerExitLookup, WatchtowerExitOutput,
    assumed_watchtower_exit_output, build_watchtower_exit_recovery, scan_watchtower_exits,
};
use tracing::warn;

use crate::{
    ChainTransaction, CooperativeRecoveryError, LeafRecovery, Storage, StoredWatchtowerExitOutput,
    UpdateLeafRecovery, WatchtowerExitRecovery,
    error::SdkError,
    utils::{replacement::Replaced, time::now_secs},
};

use super::{
    BreezSdk,
    chain_queries::{ChainQueries, StoredCheck, StoredInBlock, batches, result_of, without_result},
    recover_funds::{store_checks, store_update},
};

/// A leaf whose funds are in an on-chain output, with the recoveries stored
/// for that output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WatchtowerExit {
    pub(super) leaf_id: String,
    pub(super) value_sats: u64,
    pub(super) output: WatchtowerExitOutput,
    recoveries: Vec<Transaction>,
    /// Whether a recovery of `output` is in a block.
    pub(super) recovered: bool,
    /// Whether the operators co-signed a recovery of `output` before. Only then
    /// can a transaction have `output` as an input.
    recovery_cosigned: bool,
    /// Whether the chain service showed `output` in a block, now or when the
    /// SDK stored it.
    output_in_block: bool,
}

/// A signed recovery of a watchtower exit.
pub(super) struct SignedRecovery {
    pub(super) tx: Transaction,
    pub(super) fee_sats: u64,
    /// Whether the SDK saw the output in a block, and learned what spent it
    /// when a recovery of it was co-signed before.
    pub(super) verified: bool,
}

/// The result of looking up watchtower exits, by leaf id.
#[derive(Default)]
pub(super) struct WatchtowerExits {
    pub(super) exits: HashMap<String, WatchtowerExit>,
    /// Each leaf that has no output to recover.
    pub(super) missing: HashMap<String, MissingExit>,
    /// Whether the SDK could not fetch the leaves' ancestors because it could
    /// not reach the operators or they were too busy.
    pub(super) operators_unavailable: bool,
}

/// A leaf whose lookup gave no output to recover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MissingExit {
    pub(super) lookup: WatchtowerExitLookup,
    /// The output for the leaf in the direct tx its nearest on-chain ancestor
    /// holds, when the SDK has that ancestor.
    pub(super) assumed: Option<WatchtowerExitOutput>,
}

/// What the chain service says spent an output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum OutputSpend {
    /// The chain service returned no result.
    Unknown,
    Unspent,
    InMempool(Txid),
    InBlock {
        txid: Txid,
        /// Unset when the chain service did not report the block.
        block_height: Option<u32>,
    },
}

impl OutputSpend {
    /// The spender, once the chain service reported its block.
    pub(super) fn in_block(&self) -> Option<ChainTransaction> {
        match self {
            Self::InBlock {
                txid,
                block_height: Some(block_height),
            } => Some(ChainTransaction {
                txid: txid.to_string(),
                block_height: *block_height,
            }),
            _ => None,
        }
    }

    /// Whether this completes the check of the output: the chain service
    /// returned a result, and for a spend in a block also the block.
    pub(super) fn is_known(&self) -> bool {
        !matches!(
            self,
            Self::Unknown
                | Self::InBlock {
                    block_height: None,
                    ..
                }
        )
    }
}

/// What spent `outpoint`, read from `observed`.
pub(super) fn output_spend(observed: &[Observation], outpoint: OutPoint) -> OutputSpend {
    match result_of(observed, &ChainQuery::Outspend(outpoint)) {
        Some(ChainResult::Spend(None)) => OutputSpend::Unspent,
        Some(ChainResult::Spend(Some(spend))) if spend.confirmed => OutputSpend::InBlock {
            txid: spend.spender_txid,
            block_height: spend.block_height,
        },
        Some(ChainResult::Spend(Some(spend))) => OutputSpend::InMempool(spend.spender_txid),
        _ => OutputSpend::Unknown,
    }
}

impl BreezSdk {
    /// Checks with the chain service where the funds of each recovered leaf are,
    /// and whether a recovery of them is in a block. The operators report a
    /// recovered leaf the same either way. Stores what it finds, and returns
    /// the leaves whose check is complete.
    pub(super) async fn check_recovered_leaves(
        &self,
        leaves: &[TreeNode],
        stored: &HashMap<String, LeafRecovery>,
        queries: &mut ChainQueries,
    ) -> Vec<String> {
        // A leaf with a stored output needs no lookup, so no ancestors either.
        let (with_output, without_output): (Vec<TreeNode>, Vec<TreeNode>) = leaves
            .iter()
            .cloned()
            .partition(|leaf| stored_outpoint(stored, leaf).is_some());
        let mut checkable = with_output;
        let mut nodes = HashMap::new();
        if !without_output.is_empty() {
            let leaf_ids: Vec<TreeNodeId> =
                without_output.iter().map(|leaf| leaf.id.clone()).collect();
            match self
                .spark_wallet
                .fetch_nodes_with_ancestors(&leaf_ids)
                .await
            {
                Ok(ancestors) => {
                    nodes = ancestors;
                    checkable.extend(without_output);
                }
                Err(e) => warn!("Failed to fetch the ancestors of recovered leaves: {e}"),
            }
        }
        store_recovered_leaf_checks(&checkable, &nodes, stored, queries, self.storage.as_ref())
            .await
    }

    /// The nodes of `leaf_ids` with their ancestors as the operators hold them,
    /// or, when the SDK cannot fetch those, as the wallet stored them at an
    /// earlier fetch, with the error of the fetch.
    async fn nodes_with_ancestors(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> (HashMap<TreeNodeId, TreeNode>, Option<SparkWalletError>) {
        let fetch_error = match self.spark_wallet.fetch_nodes_with_ancestors(leaf_ids).await {
            Ok(nodes) => return (nodes, None),
            Err(e) => e,
        };
        warn!("Failed to fetch the ancestors of watchtower-exited leaves: {fetch_error}");
        let stored = self
            .spark_wallet
            .stored_nodes_with_ancestors(leaf_ids)
            .await
            .unwrap_or_else(|e| {
                warn!("Failed to read the stored ancestors of watchtower-exited leaves: {e}");
                HashMap::new()
            });
        (stored, Some(fetch_error))
    }

    /// Looks up the output each of `leaves` is recovered from and whether a
    /// recovery of it is in a block, and stores what the chain service showed
    /// in a block. For a leaf in `from_storage` it takes the stored output
    /// without a lookup.
    pub(super) async fn lookup_watchtower_exits(
        &self,
        leaves: &[TreeNode],
        stored: &HashMap<String, LeafRecovery>,
        from_storage: &HashSet<String>,
        queries: &mut ChainQueries,
    ) -> Result<WatchtowerExits, SdkError> {
        if leaves.is_empty() {
            return Ok(WatchtowerExits::default());
        }
        // The output of an on-chain leaf is in its own direct tx, so only the
        // other leaves the SDK looks up need their ancestors.
        let exited: Vec<TreeNodeId> = leaves
            .iter()
            .filter(|leaf| leaf.status != TreeNodeStatus::OnChain)
            .filter(|leaf| !from_storage.contains(&leaf.id.to_string()))
            .map(|leaf| leaf.id.clone())
            .collect();
        let (nodes, fetch_error) = if exited.is_empty() {
            (HashMap::new(), None)
        } else {
            self.nodes_with_ancestors(&exited).await
        };
        let found = store_watchtower_exit_lookups(
            leaves,
            &nodes,
            fetch_error.is_none(),
            stored,
            from_storage,
            queries,
            self.storage.as_ref(),
        )
        .await?;
        Ok(WatchtowerExits {
            operators_unavailable: fetch_error.is_some_and(|e| e.is_operator_unavailable()),
            ..found
        })
    }

    /// The signed recovery of `exit` and its fee: one stored before, or else one
    /// the operators co-sign, unless they were found `unreachable`. `None` once
    /// a recovery of the output is in a block.
    pub(super) async fn cooperative_recovery(
        &self,
        exit: &WatchtowerExit,
        destination: &Address,
        fee_rate_sat_per_vbyte: u64,
        unreachable: Option<&str>,
        queries: &mut ChainQueries,
    ) -> Result<Option<SignedRecovery>, CooperativeRecoveryError> {
        if exit.recovered {
            return Ok(None);
        }
        let unsigned = build_recovery(&exit.output, destination, fee_rate_sat_per_vbyte)
            .ok_or_else(|| generic("The output is too small to pay this fee"))?;
        let spend = exit_output_spend(exit, queries).await;
        if let OutputSpend::InBlock { .. } = spend {
            if let Some(spend) = spend.in_block() {
                self.store_leaf_recovery(UpdateLeafRecovery {
                    leaf_id: exit.leaf_id.clone(),
                    chain_checked_at: Some(now_secs()),
                    watchtower_exit_spend: Some(spend),
                    ..Default::default()
                })
                .await;
            }
            return Ok(None);
        }
        let in_mempool = match &spend {
            OutputSpend::InMempool(txid) if exit.stored_recovery(*txid).is_none() => {
                let transaction = ChainQuery::Transaction(*txid);
                queries
                    .resolve(|observed| ((), without_result(vec![transaction.clone()], observed)))
                    .await;
                match result_of(queries.observed(), &transaction) {
                    Some(ChainResult::Transaction(tx)) => Some(tx.clone()),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((txid, replaced)) = recovery_to_outbid(exit, &spend, in_mempool.as_ref())? {
            outbid(&unsigned, txid, &replaced)?;
        }
        let verified = exit.output_in_block && spend.is_known();
        if let Some(signed) = exit.signed_recovery(&unsigned.tx) {
            return Ok(Some(SignedRecovery {
                tx: signed,
                fee_sats: unsigned.fee_sat,
                verified,
            }));
        }
        if let Some(message) = unreachable {
            return Err(CooperativeRecoveryError::OperatorsUnavailable {
                message: message.to_string(),
            });
        }

        let signed = self
            .spark_wallet
            .cosign_watchtower_exit_recovery(&exit.output, unsigned.tx)
            .await
            .map_err(|e| {
                if e.is_operator_unavailable() {
                    CooperativeRecoveryError::OperatorsUnavailable {
                        message: e.to_string(),
                    }
                } else {
                    generic(e)
                }
            })?;
        // The transaction is signed either way: losing it here only costs asking
        // the operators again next time.
        self.store_leaf_recovery(UpdateLeafRecovery {
            leaf_id: exit.leaf_id.clone(),
            watchtower_exit_recovery: Some(WatchtowerExitRecovery {
                txid: signed.compute_txid().to_string(),
                transaction_hex: serialize_hex(&signed),
                output_amount_sats: paid_out(&signed),
            }),
            ..Default::default()
        })
        .await;
        Ok(Some(SignedRecovery {
            tx: signed,
            fee_sats: unsigned.fee_sat,
            verified,
        }))
    }
}

impl WatchtowerExit {
    /// Takes from `stored` the recoveries with `output` as input. The exit is
    /// recovered when `spend` or a stored spend of `output` is in a block.
    pub(super) fn new(
        leaf_id: String,
        value_sats: u64,
        output: WatchtowerExitOutput,
        stored: Option<&LeafRecovery>,
        spend: &OutputSpend,
        recovery_cosigned: bool,
    ) -> Self {
        let recoveries: Vec<Transaction> = stored
            .into_iter()
            .flat_map(|stored| &stored.watchtower_exit_recoveries)
            .filter_map(|recovery| deserialize_hex::<Transaction>(&recovery.transaction_hex).ok())
            .filter(|tx| {
                tx.input
                    .first()
                    .is_some_and(|input| input.previous_output == output.outpoint)
            })
            .collect();
        // The SDK stores a recovery when the operators co-sign it. The wallet's
        // copy of the leaf shows that only after a refresh.
        let recovery_cosigned = recovery_cosigned || !recoveries.is_empty();
        // A stored spend belongs to the stored output.
        let stored_spend = stored.is_some_and(|stored| {
            stored.watchtower_exit_spend.is_some()
                && stored
                    .watchtower_exit_output
                    .as_ref()
                    .is_none_or(|stored| same_outpoint(stored, &output))
        });
        Self {
            leaf_id,
            value_sats,
            output,
            recoveries,
            recovered: stored_spend || matches!(spend, OutputSpend::InBlock { .. }),
            recovery_cosigned,
            output_in_block: true,
        }
    }

    /// The same exit, from an output the chain service showed in no block: the
    /// SDK assumes it from the direct tx a node holds.
    pub(super) fn assumed(mut self) -> Self {
        self.output_in_block = false;
        self
    }

    /// The exit of a leaf from its stored output alone. `None` when none is
    /// stored. Without the leaf the SDK does not know whether the operators
    /// co-signed a recovery, so it takes that they did.
    pub(super) fn from_stored(
        value_sats: u64,
        stored: &LeafRecovery,
    ) -> Result<Option<Self>, SdkError> {
        let Some(output) = &stored.watchtower_exit_output else {
            return Ok(None);
        };
        let output = exited_output(&stored.leaf_id, output)?;
        Ok(Some(Self::new(
            stored.leaf_id.clone(),
            value_sats,
            output,
            Some(stored),
            &OutputSpend::Unknown,
            true,
        )))
    }

    /// The leaf's value less what `output` holds.
    pub(super) fn exit_fee_sats(&self) -> u64 {
        self.value_sats
            .saturating_sub(self.output.tx_out.value.to_sat())
    }

    /// The stored recovery with the same txid as `unsigned`: a txid does not
    /// cover the signature.
    fn signed_recovery(&self, unsigned: &Transaction) -> Option<Transaction> {
        self.stored_recovery(unsigned.compute_txid()).cloned()
    }

    fn stored_recovery(&self, txid: Txid) -> Option<&Transaction> {
        self.recoveries
            .iter()
            .find(|stored| stored.compute_txid() == txid)
    }

    /// The stored recovery with the smallest output, so with the highest fee.
    fn highest_fee_recovery(&self) -> Option<&Transaction> {
        self.recoveries.iter().min_by_key(|tx| paid_out(tx))
    }
}

/// What spent the output of `exit`. No transaction has it as an input before
/// the operators co-sign a recovery, so the SDK sends no request until then.
async fn exit_output_spend(exit: &WatchtowerExit, queries: &mut ChainQueries) -> OutputSpend {
    if !exit.recovery_cosigned {
        return OutputSpend::Unspent;
    }
    let outspend = ChainQuery::Outspend(exit.output.outpoint);
    queries
        .resolve(|observed| ((), without_result(vec![outspend.clone()], observed)))
        .await;
    output_spend(queries.observed(), exit.output.outpoint)
}

/// Whether the operators report `leaf` as recovered: they co-signed a recovery
/// of its output. `nodes` holds the leaf as the operators last returned it.
fn is_recovered(leaf: &TreeNode, nodes: &HashMap<TreeNodeId, TreeNode>) -> bool {
    nodes.get(&leaf.id).unwrap_or(leaf).status == TreeNodeStatus::WatchtowerExitRecovered
}

/// The lookup of each leaf's output over `observed`, and the queries the caller
/// has yet to execute: those of the scan, and what spent the output it found
/// for a recovered leaf. Such an output is an input of recoveries only, and the
/// operators report a leaf as recovered from the moment they co-sign one.
fn scan_outputs(
    leaves: &[TreeNode],
    nodes: &HashMap<TreeNodeId, TreeNode>,
    observed: &[Observation],
) -> (HashMap<TreeNodeId, WatchtowerExitLookup>, Vec<ChainQuery>) {
    let scan = scan_watchtower_exits(leaves, nodes, observed);
    let outspends = leaves
        .iter()
        .filter(|leaf| is_recovered(leaf, nodes))
        .filter_map(|leaf| match scan.lookups.get(&leaf.id) {
            Some(WatchtowerExitLookup::Found { output, .. }) => {
                Some(ChainQuery::Outspend(output.outpoint))
            }
            _ => None,
        })
        .collect();
    let mut pending = scan.pending;
    pending.extend(without_result(outspends, observed));
    (scan.lookups, pending)
}

/// The lookup of `leaf`. Over ancestors that are not the operators' current
/// ones, a lookup that found no output does not show that there is none: a
/// stored ancestor has the status of the last fetch, or is missing. An on-chain
/// leaf needs no ancestors: its output is in its own direct tx.
fn lookup_with(
    lookup: Option<WatchtowerExitLookup>,
    leaf: &TreeNode,
    ancestors_current: bool,
) -> WatchtowerExitLookup {
    match lookup {
        Some(WatchtowerExitLookup::NotFound)
            if !ancestors_current && leaf.status != TreeNodeStatus::OnChain =>
        {
            WatchtowerExitLookup::Pending
        }
        Some(lookup) => lookup,
        None => WatchtowerExitLookup::Pending,
    }
}

/// The result of a lookup for one leaf.
struct LookedUpExit {
    /// The lookup instead, when the leaf has no output to recover.
    exit: Result<WatchtowerExit, WatchtowerExitLookup>,
    /// What the chain service showed in a block that `stored` does not hold.
    update: Option<UpdateLeafRecovery>,
}

/// The exit of `leaf` from the first source that has its output: the `lookup`
/// when it found the output in a block, then `stored`, then the direct tx the
/// node holds. `recovered` is whether the operators report `leaf` as recovered.
fn looked_up_exit(
    leaf: &TreeNode,
    recovered: bool,
    lookup: WatchtowerExitLookup,
    stored: Option<&LeafRecovery>,
    observed: &[Observation],
    now: u64,
) -> Result<LookedUpExit, SdkError> {
    let leaf_id = leaf.id.to_string();
    let exit = |output, spend| {
        WatchtowerExit::new(
            leaf_id.clone(),
            leaf.value,
            output,
            stored,
            spend,
            recovered,
        )
    };
    if let WatchtowerExitLookup::Found {
        output,
        block_height,
    } = lookup
    {
        let spend = output_spend(observed, output.outpoint);
        let update = found_output_update(
            &leaf_id,
            recovered,
            &output,
            block_height,
            stored,
            &spend,
            now,
        );
        return Ok(LookedUpExit {
            exit: Ok(exit(output, &spend)),
            update,
        });
    }
    if let Some(stored_exit) = stored_exit(leaf, recovered, stored, observed, now)? {
        return Ok(stored_exit);
    }
    let WatchtowerExitLookup::Unconfirmed(output) = lookup else {
        return Ok(LookedUpExit {
            exit: Err(lookup),
            update: None,
        });
    };
    Ok(LookedUpExit {
        exit: Ok(exit(output, &OutputSpend::Unknown).assumed()),
        update: None,
    })
}

/// The exit of `leaf` from the output `stored` holds, with the spend of that
/// output as far as `observed` shows it. `None` when `stored` holds no output.
fn stored_exit(
    leaf: &TreeNode,
    recovered: bool,
    stored: Option<&LeafRecovery>,
    observed: &[Observation],
    now: u64,
) -> Result<Option<LookedUpExit>, SdkError> {
    let Some(stored) = stored else {
        return Ok(None);
    };
    let Some(stored_output) = stored.watchtower_exit_output.as_ref() else {
        return Ok(None);
    };
    let leaf_id = leaf.id.to_string();
    let output = exited_output(&leaf_id, stored_output)?;
    let spend = output_spend(observed, output.outpoint);
    let update = stored_output_update(stored, &spend, now);
    let exit = WatchtowerExit::new(leaf_id, leaf.value, output, Some(stored), &spend, recovered);
    Ok(Some(LookedUpExit {
        exit: Ok(exit),
        update,
    }))
}

/// What to store for a leaf once the chain service showed the `spend` of its
/// stored output: a spend in a block that `stored` does not hold, and the check
/// time when `stored` has none.
fn stored_output_update(
    stored: &LeafRecovery,
    spend: &OutputSpend,
    now: u64,
) -> Option<UpdateLeafRecovery> {
    let in_block = spend
        .in_block()
        .filter(|spend| stored.watchtower_exit_spend.as_ref() != Some(spend));
    let first_check = spend.is_known() && stored.chain_checked_at.is_none();
    (in_block.is_some() || first_check).then(|| UpdateLeafRecovery {
        leaf_id: stored.leaf_id.clone(),
        chain_checked_at: Some(now),
        watchtower_exit_spend: in_block,
        ..Default::default()
    })
}

/// What to store for a leaf whose `output` the chain service showed in a
/// block, with `spend` as what it showed of that output's spend. `None` when
/// `stored` holds it all. `block_height` is unset when the chain service did
/// not name the block of the output.
fn found_output_update(
    leaf_id: &str,
    recovered: bool,
    output: &WatchtowerExitOutput,
    block_height: Option<u32>,
    stored: Option<&LeafRecovery>,
    spend: &OutputSpend,
    now: u64,
) -> Option<UpdateLeafRecovery> {
    let stored_output = stored.and_then(|stored| stored.watchtower_exit_output.as_ref());
    let in_block = block_height.map(|height| stored_output_of(output, height));
    // The SDK stores a spend only when storage holds its output.
    let spent_output_stored =
        in_block.is_some() || stored_output.is_none_or(|stored| same_outpoint(stored, output));
    // Only a recovered leaf has a spend to check.
    let complete = !recovered || spend.is_known();
    // The SDK stores the output as soon as it finds it, and the check time
    // once the check is complete.
    let update = UpdateLeafRecovery {
        leaf_id: leaf_id.to_string(),
        chain_checked_at: complete.then_some(now),
        watchtower_exit_output: in_block,
        watchtower_exit_spend: spend.in_block().filter(|_| spent_output_stored),
        ..Default::default()
    };
    let stored_spend = stored.and_then(|stored| stored.watchtower_exit_spend.as_ref());
    let new = update
        .watchtower_exit_output
        .as_ref()
        .is_some_and(|output| stored_output != Some(output))
        || update
            .watchtower_exit_spend
            .as_ref()
            .is_some_and(|spend| stored_spend != Some(spend))
        || (complete && unchecked_output(stored, output));
    new.then_some(update)
}

/// The leaves among `leaves` whose stored output prepare takes without looking
/// it up again: every one with a stored output, unless the chain service no
/// longer shows that output's transaction in a block. The SDK checks that only
/// while the transaction is not settled.
pub(super) async fn outputs_from_storage(
    leaves: &[TreeNode],
    stored: &HashMap<String, LeafRecovery>,
    queries: &mut ChainQueries,
    storage: &dyn Storage,
) -> HashSet<String> {
    let outputs: Vec<(String, &StoredWatchtowerExitOutput)> = leaves
        .iter()
        .filter_map(|leaf| {
            let leaf_id = leaf.id.to_string();
            let output = stored.get(&leaf_id)?.watchtower_exit_output.as_ref()?;
            Some((leaf_id, output))
        })
        .collect();
    let transactions: Vec<StoredInBlock> = outputs
        .iter()
        .map(|(_, output)| StoredInBlock {
            txid: output.txid.clone(),
            block_height: output.block_height,
            check_always: false,
        })
        .collect();
    let checks = queries.check_stored_in_block(&transactions).await;
    let mut from_storage = HashSet::new();
    for (leaf_id, output) in outputs {
        match checks.get(&output.txid) {
            Some(StoredCheck::NotInBlock) => continue,
            Some(StoredCheck::InBlock {
                block_height: Some(block_height),
            }) if *block_height != output.block_height => {
                let moved = UpdateLeafRecovery {
                    leaf_id: leaf_id.clone(),
                    watchtower_exit_output: Some(StoredWatchtowerExitOutput {
                        block_height: *block_height,
                        ..output.clone()
                    }),
                    ..Default::default()
                };
                store_update(storage, moved).await;
            }
            _ => {}
        }
        from_storage.insert(leaf_id);
    }
    from_storage
}

/// Looks up the watchtower exit of each of `leaves` and stores what the chain
/// service showed in a block. `nodes` holds the ancestors of the leaves: the
/// operators' current ones when `ancestors_current`, else the stored ones. For
/// a leaf in `from_storage` the SDK takes the stored output without a lookup,
/// and only checks what spent it.
pub(super) async fn store_watchtower_exit_lookups(
    leaves: &[TreeNode],
    nodes: &HashMap<TreeNodeId, TreeNode>,
    ancestors_current: bool,
    stored: &HashMap<String, LeafRecovery>,
    from_storage: &HashSet<String>,
    queries: &mut ChainQueries,
    storage: &dyn Storage,
) -> Result<WatchtowerExits, SdkError> {
    let (taken, looked_up): (Vec<TreeNode>, Vec<TreeNode>) = leaves
        .iter()
        .cloned()
        .partition(|leaf| from_storage.contains(&leaf.id.to_string()));
    let stored_spends: Vec<ChainQuery> = taken
        .iter()
        .filter(|leaf| is_recovered(leaf, nodes))
        .filter_map(|leaf| stored_outpoint(stored, leaf))
        .map(ChainQuery::Outspend)
        .collect();
    queries
        .resolve(|observed| {
            let mut pending = scan_outputs(&looked_up, nodes, observed).1;
            pending.extend(without_result(stored_spends.clone(), observed));
            ((), pending)
        })
        .await;
    let (mut lookups, _) = scan_outputs(&looked_up, nodes, queries.observed());

    let mut found = WatchtowerExits::default();
    let now = now_secs();
    for leaf in leaves {
        let leaf_id = leaf.id.to_string();
        let recovered = is_recovered(leaf, nodes);
        let stored = stored.get(&leaf_id);
        let observed = queries.observed();
        let lookup = lookup_with(lookups.remove(&leaf.id), leaf, ancestors_current);
        if lookup == WatchtowerExitLookup::Unrecoverable {
            warn!(
                "Watchtower-exited leaf {leaf_id} has no cooperative recovery: the direct \
                 tx in a block above it has no output for the leaf's key"
            );
        }
        let taken = if from_storage.contains(&leaf_id) {
            stored_exit(leaf, recovered, stored, observed, now)?
        } else {
            None
        };
        let looked_up = match taken {
            Some(taken) => taken,
            None => looked_up_exit(leaf, recovered, lookup, stored, observed, now)?,
        };
        if let Some(update) = looked_up.update {
            store_update(storage, update).await;
        }
        match looked_up.exit {
            Ok(exit) => {
                found.exits.insert(leaf_id, exit);
            }
            Err(lookup) => {
                let assumed = assumed_watchtower_exit_output(leaf, nodes);
                found
                    .missing
                    .insert(leaf_id, MissingExit { lookup, assumed });
            }
        }
    }
    Ok(found)
}

/// Checks `leaves` batch by batch. It stores what a batch established before
/// it starts the next one, and starts none after a failed request. Returns the
/// leaves whose check is complete.
pub(super) async fn store_recovered_leaf_checks(
    leaves: &[TreeNode],
    nodes: &HashMap<TreeNodeId, TreeNode>,
    stored: &HashMap<String, LeafRecovery>,
    queries: &mut ChainQueries,
    storage: &dyn Storage,
) -> Vec<String> {
    let mut complete = Vec::new();
    for batch in batches(leaves) {
        if queries.failed() {
            break;
        }
        queries
            .resolve(|observed| ((), recovered_leaf_queries(batch, nodes, stored, observed)))
            .await;
        let checks = recovered_leaf_checks(batch, nodes, stored, &queries.fetched(), now_secs());
        complete.extend(store_checks(storage, checks).await);
    }
    complete
}

/// The outpoint of the output stored for `leaf`.
fn stored_outpoint(stored: &HashMap<String, LeafRecovery>, leaf: &TreeNode) -> Option<OutPoint> {
    let leaf_id = leaf.id.to_string();
    let output = stored.get(&leaf_id)?.watchtower_exit_output.as_ref()?;
    Some(exited_output(&leaf_id, output).ok()?.outpoint)
}

/// The queries the check of `leaves` has yet to execute. For a leaf with a
/// stored output that is only whether the output is spent.
fn recovered_leaf_queries(
    leaves: &[TreeNode],
    nodes: &HashMap<TreeNodeId, TreeNode>,
    stored: &HashMap<String, LeafRecovery>,
    observed: &[Observation],
) -> Vec<ChainQuery> {
    let (with_output, without_output): (Vec<TreeNode>, Vec<TreeNode>) = leaves
        .iter()
        .cloned()
        .partition(|leaf| stored_outpoint(stored, leaf).is_some());
    let outspends = with_output
        .iter()
        .filter_map(|leaf| stored_outpoint(stored, leaf))
        .map(ChainQuery::Outspend)
        .collect();
    let mut pending = scan_outputs(&without_output, nodes, observed).1;
    pending.extend(without_result(outspends, observed));
    pending
}

/// What to store for each recovered leaf, from the queries with a result. An
/// output found in a block is stored as soon as it is found, also while the
/// query for its spend has no result, so that the next sync starts from it. The
/// check time is stored once the check is complete: the SDK knows whether the
/// output is spent, or the results show the leaf's funds in no block.
fn recovered_leaf_checks(
    leaves: &[TreeNode],
    nodes: &HashMap<TreeNodeId, TreeNode>,
    stored: &HashMap<String, LeafRecovery>,
    fetched: &[Observation],
    now: u64,
) -> Vec<UpdateLeafRecovery> {
    let without_output: Vec<TreeNode> = leaves
        .iter()
        .filter(|leaf| stored_outpoint(stored, leaf).is_none())
        .cloned()
        .collect();
    let (lookups, _) = scan_outputs(&without_output, nodes, fetched);
    let mut checks = Vec::new();
    for leaf in leaves {
        let checked = UpdateLeafRecovery {
            leaf_id: leaf.id.to_string(),
            chain_checked_at: Some(now),
            ..Default::default()
        };
        if let Some(outpoint) = stored_outpoint(stored, leaf) {
            let spend = output_spend(fetched, outpoint);
            if spend.is_known() {
                checks.push(UpdateLeafRecovery {
                    watchtower_exit_spend: spend.in_block(),
                    ..checked
                });
            }
            continue;
        }
        match lookups.get(&leaf.id) {
            None | Some(WatchtowerExitLookup::Pending) => {}
            Some(WatchtowerExitLookup::Found {
                output,
                block_height,
            }) => {
                // The SDK stores a transaction only with the height of its block.
                let Some(block_height) = block_height else {
                    continue;
                };
                let found = Some(stored_output_of(output, *block_height));
                let spend = output_spend(fetched, output.outpoint);
                checks.push(if spend.is_known() {
                    UpdateLeafRecovery {
                        watchtower_exit_output: found,
                        watchtower_exit_spend: spend.in_block(),
                        ..checked
                    }
                } else {
                    UpdateLeafRecovery {
                        leaf_id: leaf.id.to_string(),
                        watchtower_exit_output: found,
                        ..Default::default()
                    }
                });
            }
            Some(_) => checks.push(checked),
        }
    }
    checks
}

/// Whether storage holds `output` for the leaf without a check time: the SDK
/// found the output and has yet to learn whether it is spent.
fn unchecked_output(stored: Option<&LeafRecovery>, output: &WatchtowerExitOutput) -> bool {
    stored.is_some_and(|stored| {
        stored.chain_checked_at.is_none()
            && stored
                .watchtower_exit_output
                .as_ref()
                .is_some_and(|stored| same_outpoint(stored, output))
    })
}

fn same_outpoint(stored: &StoredWatchtowerExitOutput, output: &WatchtowerExitOutput) -> bool {
    stored.vout == output.outpoint.vout && stored.txid == output.outpoint.txid.to_string()
}

fn stored_output_of(
    output: &WatchtowerExitOutput,
    block_height: u32,
) -> StoredWatchtowerExitOutput {
    StoredWatchtowerExitOutput {
        txid: output.outpoint.txid.to_string(),
        vout: output.outpoint.vout,
        amount_sats: output.tx_out.value.to_sat(),
        script_pubkey: output.tx_out.script_pubkey.as_bytes().to_lower_hex_string(),
        block_height,
    }
}

fn exited_output(
    leaf_id: &str,
    stored: &StoredWatchtowerExitOutput,
) -> Result<WatchtowerExitOutput, SdkError> {
    let txid = Txid::from_str(&stored.txid)
        .map_err(|e| SdkError::Generic(format!("invalid stored txid: {e}")))?;
    let script_pubkey = Vec::<u8>::from_hex(&stored.script_pubkey)
        .map_err(|e| SdkError::Generic(format!("invalid stored script: {e}")))?;
    Ok(WatchtowerExitOutput {
        leaf_id: leaf_id
            .parse()
            .map_err(|e| SdkError::Generic(format!("invalid stored leaf id: {e}")))?,
        outpoint: OutPoint {
            txid,
            vout: stored.vout,
        },
        tx_out: TxOut {
            value: Amount::from_sat(stored.amount_sats),
            script_pubkey: ScriptBuf::from_bytes(script_pubkey),
        },
    })
}

fn paid_out(tx: &Transaction) -> u64 {
    tx.output
        .iter()
        .map(|output| output.value.to_sat())
        .fold(0, u64::saturating_add)
}

/// The recovery of `exit` that is on the network and in no block, with what
/// replacing it takes. `in_mempool` is the spender the chain service returned,
/// when it is not a stored recovery. Without a result from the chain service,
/// the SDK takes the stored recovery with the highest fee to be on the network.
fn recovery_to_outbid(
    exit: &WatchtowerExit,
    spend: &OutputSpend,
    in_mempool: Option<&Transaction>,
) -> Result<Option<(Txid, Replaced)>, CooperativeRecoveryError> {
    let amount_sats = exit.output.tx_out.value.to_sat();
    match spend {
        OutputSpend::Unspent | OutputSpend::InBlock { .. } => Ok(None),
        OutputSpend::Unknown => Ok(exit.highest_fee_recovery().and_then(|tx| {
            Replaced::spending(tx, amount_sats).map(|replaced| (tx.compute_txid(), replaced))
        })),
        OutputSpend::InMempool(txid) => {
            let tx = exit
                .stored_recovery(*txid)
                .or(in_mempool.filter(|tx| tx.compute_txid() == *txid))
                .ok_or_else(|| {
                    generic(format!(
                        "The chain service did not return recovery {txid} from its mempool"
                    ))
                })?;
            Replaced::spending(tx, amount_sats)
                .map(|replaced| Some((*txid, replaced)))
                .ok_or_else(|| {
                    generic(format!(
                        "Recovery {txid} pays out more than the output holds"
                    ))
                })
        }
    }
}

fn outbid(
    unsigned: &UnsignedWatchtowerExitRecovery,
    txid: Txid,
    replaced: &Replaced,
) -> Result<(), CooperativeRecoveryError> {
    if unsigned.tx.compute_txid() == txid {
        return Ok(());
    }
    let required_fee_sats = replaced.min_replacement_fee_sats(unsigned.vsize);
    if unsigned.fee_sat < required_fee_sats {
        return Err(CooperativeRecoveryError::ReplacementFeeTooLow {
            required_fee_sats,
            required_fee_rate_sat_per_vbyte: required_fee_sats.div_ceil(unsigned.vsize),
        });
    }
    Ok(())
}

pub(super) fn build_recovery(
    output: &WatchtowerExitOutput,
    destination: &Address,
    fee_rate_sat_per_vbyte: u64,
) -> Option<UnsignedWatchtowerExitRecovery> {
    build_watchtower_exit_recovery(
        output,
        destination,
        spark_wallet::Fee::Rate {
            sat_per_vbyte: fee_rate_sat_per_vbyte,
        },
    )
}

fn generic(error: impl Display) -> CooperativeRecoveryError {
    CooperativeRecoveryError::Generic {
        message: error.to_string(),
    }
}

#[cfg(test)]
mod tests;
