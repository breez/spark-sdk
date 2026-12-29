use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    sync::Arc,
};

use bitcoin::{Address, OutPoint, Transaction, Txid, consensus::encode::deserialize_hex};
use futures::StreamExt;
use spark_wallet::{AddressUtxo, ChainQuery, ChainResult, Observation, SpendInfo, TreeNodeId};
use tracing::{trace, warn};

use crate::chain::{BitcoinChainService, ChainServiceError, Outspend, Utxo};

/// How many requests the SDK has open at the chain service at the same time.
const CONCURRENT_CHAIN_REQUESTS: usize = 10;

/// From this many blocks deep on, the SDK takes a transaction to stay in its
/// block.
const SETTLED_DEPTH: u32 = 6;

/// A transaction storage holds as being in a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredInBlock {
    pub(crate) txid: String,
    pub(crate) block_height: u32,
    /// Whether the SDK checks the transaction however deep it is.
    pub(crate) check_always: bool,
}

/// What the chain service shows of a transaction storage holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StoredCheck {
    /// At `block_height`, where the chain service reported one.
    InBlock {
        block_height: Option<u32>,
    },
    NotInBlock,
}

fn is_settled(block_height: u32, tip: u32) -> bool {
    tip.saturating_sub(block_height).saturating_add(1) >= SETTLED_DEPTH
}

/// The batches in which a sync checks `leaves`, one after the other: as many
/// leaves per batch as the SDK has requests open. A failed request then costs
/// the unfinished results of that many leaves at most.
pub(crate) fn batches<T>(leaves: &[T]) -> std::slice::Chunks<'_, T> {
    leaves.chunks(CONCURRENT_CHAIN_REQUESTS)
}

/// The chain queries of one call and their results. The scans of a call share
/// it, so the SDK sends no query twice.
pub(crate) struct ChainQueries {
    chain: Arc<dyn BitcoinChainService>,
    /// Every query executed so far with its result. A query has
    /// [`ChainResult::Unavailable`] when the chain service failed its request
    /// or the SDK did not send it.
    observed: Vec<Observation>,
    /// Whether the SDK sends no other request once the chain service failed
    /// one.
    stops_after_failure: bool,
    /// Set once the chain service failed a request.
    failed: bool,
    /// A call requests the tip height once.
    tip: Tip,
}

#[derive(Clone, Copy)]
enum Tip {
    NotRequested,
    /// The chain service failed the request.
    Unavailable,
    At(u32),
}

impl ChainQueries {
    /// The queries of a call the app makes. A failed request leaves only its
    /// own query without a result.
    pub(crate) fn new(chain: Arc<dyn BitcoinChainService>) -> Self {
        Self {
            chain,
            observed: Vec::new(),
            stops_after_failure: false,
            failed: false,
            tip: Tip::NotRequested,
        }
    }

    /// The queries of a sync. Once the chain service failed a request, the SDK
    /// sends it no other one: a chain service that limits requests gets no
    /// more, and the next sync continues.
    pub(crate) fn for_sync(chain: Arc<dyn BitcoinChainService>) -> Self {
        Self {
            stops_after_failure: true,
            ..Self::new(chain)
        }
    }

    pub(crate) fn chain_service(&self) -> &dyn BitcoinChainService {
        self.chain.as_ref()
    }

    pub(crate) fn observed(&self) -> &[Observation] {
        &self.observed
    }

    /// Whether the chain service failed a request of this call.
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    /// The queries the chain service returned a result for.
    pub(crate) fn fetched(&self) -> Vec<Observation> {
        self.observed
            .iter()
            .filter(|observation| !matches!(observation.result, ChainResult::Unavailable))
            .cloned()
            .collect()
    }

    /// Checks whether the transactions of `stored` are still in a block, and
    /// returns what the chain service showed, by txid. The SDK checks a
    /// transaction fewer than [`SETTLED_DEPTH`] blocks deep, and one to check
    /// always. Without the tip height it cannot tell the depth, and checks only
    /// the latter. A transaction without a result is not in the map.
    pub(crate) async fn check_stored_in_block(
        &mut self,
        stored: &[StoredInBlock],
    ) -> HashMap<String, StoredCheck> {
        let tip = if stored.iter().all(|transaction| transaction.check_always) {
            None
        } else {
            self.tip_height().await
        };
        let checked: Vec<(&str, ChainQuery)> = stored
            .iter()
            .filter(|transaction| {
                transaction.check_always
                    || tip.is_some_and(|tip| !is_settled(transaction.block_height, tip))
            })
            .filter_map(|transaction| {
                let txid = Txid::from_str(&transaction.txid).ok()?;
                Some((transaction.txid.as_str(), ChainQuery::TxConfirmed(txid)))
            })
            .collect();
        let queries: Vec<ChainQuery> = checked.iter().map(|(_, query)| query.clone()).collect();
        self.resolve(|observed| ((), without_result(queries.clone(), observed)))
            .await;
        checked
            .into_iter()
            .filter_map(|(txid, query)| {
                let check = match result_of(&self.observed, &query)? {
                    ChainResult::Confirmed {
                        confirmed: true,
                        block_height,
                    } => StoredCheck::InBlock {
                        block_height: *block_height,
                    },
                    ChainResult::Confirmed {
                        confirmed: false, ..
                    } => StoredCheck::NotInBlock,
                    _ => return None,
                };
                Some((txid.to_string(), check))
            })
            .collect()
    }

    /// Whether a transaction in the block at `block_height` is at least
    /// [`SETTLED_DEPTH`] blocks deep. `false` when the chain service fails the
    /// tip height.
    pub(crate) async fn settled(&mut self, block_height: u32) -> bool {
        self.tip_height()
            .await
            .is_some_and(|tip| is_settled(block_height, tip))
    }

    /// The tip height, requested once per call. `None` when the chain service
    /// failed the request.
    pub(crate) async fn tip_height(&mut self) -> Option<u32> {
        if matches!(self.tip, Tip::NotRequested) {
            self.tip = match self.chain.tip_height().await {
                Ok(tip) => Tip::At(tip),
                Err(e) => {
                    warn!("Failed to read the tip height: {e}");
                    Tip::Unavailable
                }
            };
        }
        match self.tip {
            Tip::At(tip) => Some(tip),
            Tip::NotRequested | Tip::Unavailable => None,
        }
    }

    /// Runs `scan` over the results so far, executes the queries it returns, and
    /// repeats until it returns none. Returns the state of the last run.
    pub(crate) async fn resolve<T>(
        &mut self,
        mut scan: impl FnMut(&[Observation]) -> (T, Vec<ChainQuery>),
    ) -> T {
        loop {
            let (state, pending) = scan(&self.observed);
            if pending.is_empty() {
                return state;
            }
            self.execute(pending).await;
        }
    }

    /// Records a result for each of `queries`: the one the chain service
    /// returned, or [`ChainResult::Unavailable`].
    async fn execute(&mut self, queries: Vec<ChainQuery>) {
        let mut recorded: HashSet<ChainQuery> = HashSet::new();
        if !(self.stops_after_failure && self.failed) {
            let mut results = futures::stream::iter(queries.iter().cloned().map(|query| {
                let chain = self.chain.clone();
                async move {
                    let result = execute_chain_query(chain.as_ref(), &query).await;
                    (query, result)
                }
            }))
            .buffer_unordered(CONCURRENT_CHAIN_REQUESTS);
            while let Some((query, result)) = results.next().await {
                let Some(result) = result else {
                    self.failed = true;
                    if self.stops_after_failure {
                        break;
                    }
                    continue;
                };
                recorded.insert(query.clone());
                self.observed.push(Observation { query, result });
            }
        }
        for query in queries {
            if recorded.insert(query.clone()) {
                self.observed.push(Observation {
                    query,
                    result: ChainResult::Unavailable,
                });
            }
        }
    }
}

/// The result of `query` among `observed`.
pub(crate) fn result_of<'a>(
    observed: &'a [Observation],
    query: &ChainQuery,
) -> Option<&'a ChainResult> {
    observed
        .iter()
        .find(|observation| observation.query == *query)
        .map(|observation| &observation.result)
}

/// The queries of `queries` that `observed` has no result for.
pub(crate) fn without_result(
    queries: Vec<ChainQuery>,
    observed: &[Observation],
) -> Vec<ChainQuery> {
    queries
        .into_iter()
        .filter(|query| result_of(observed, query).is_none())
        .collect()
}

/// Executes one [`ChainQuery`] and returns the result in the wallet's types.
/// `None` when the chain service failed the request. A transaction or output
/// the chain service does not know is a result.
async fn execute_chain_query(
    chain: &dyn BitcoinChainService,
    query: &ChainQuery,
) -> Option<ChainResult> {
    match query {
        ChainQuery::TxConfirmed(txid) => get_confirmation(chain, txid).await,
        ChainQuery::Outspend(outpoint) => get_outspend(chain, outpoint).await,
        ChainQuery::Transaction(txid) => get_transaction(chain, txid).await,
        ChainQuery::RefundAddress { leaf_id, address } => {
            get_refund_address_txos(chain, leaf_id, address).await
        }
    }
}

async fn get_confirmation(chain: &dyn BitcoinChainService, txid: &Txid) -> Option<ChainResult> {
    match chain.get_transaction_status(txid.to_string()).await {
        Ok(status) => Some(ChainResult::Confirmed {
            confirmed: status.confirmed,
            block_height: status.block_height,
        }),
        Err(ChainServiceError::NotFound(_)) => Some(ChainResult::Confirmed {
            confirmed: false,
            block_height: None,
        }),
        Err(e) => {
            warn!(%txid, error = %e, "chain lookup failed: transaction status");
            None
        }
    }
}

async fn get_outspend(chain: &dyn BitcoinChainService, outpoint: &OutPoint) -> Option<ChainResult> {
    let outspend = match chain
        .get_outspend(outpoint.txid.to_string(), outpoint.vout)
        .await
    {
        Ok(outspend) => outspend,
        Err(ChainServiceError::NotFound(_)) => Outspend::Unspent,
        Err(e) => {
            warn!("get_outspend for {outpoint} failed: {e}");
            return None;
        }
    };
    let Outspend::Spent { txid, status, .. } = outspend else {
        trace!(%outpoint, "chain: outpoint unspent");
        return Some(ChainResult::Spend(None));
    };
    let spender_txid = match Txid::from_str(&txid) {
        Ok(spender_txid) => spender_txid,
        Err(e) => {
            warn!("outspend of {outpoint} has an unparsable spender txid {txid}: {e}");
            return Some(ChainResult::Unavailable);
        }
    };
    trace!(%outpoint, spender = %spender_txid, confirmed = status.confirmed, "chain: outpoint spent");
    Some(ChainResult::Spend(Some(SpendInfo {
        spender_txid,
        confirmed: status.confirmed,
        block_height: status.block_height,
    })))
}

async fn get_transaction(chain: &dyn BitcoinChainService, txid: &Txid) -> Option<ChainResult> {
    let hex = match chain.get_transaction_hex(txid.to_string()).await {
        Ok(hex) => hex,
        Err(ChainServiceError::NotFound(_)) => return Some(ChainResult::Unavailable),
        Err(e) => {
            warn!("get_transaction_hex for {txid} failed: {e}");
            return None;
        }
    };
    match deserialize_hex::<Transaction>(&hex) {
        Ok(tx) => {
            trace!(%txid, outputs = tx.output.len(), "chain: transaction fetched");
            Some(ChainResult::Transaction(tx))
        }
        Err(e) => {
            warn!("failed to decode transaction {txid}: {e}");
            Some(ChainResult::Unavailable)
        }
    }
}

async fn get_refund_address_txos(
    chain: &dyn BitcoinChainService,
    leaf_id: &TreeNodeId,
    address: &Address,
) -> Option<ChainResult> {
    let txos = match chain.get_address_txos(address.to_string()).await {
        Ok(txos) => txos,
        Err(ChainServiceError::NotFound(_)) => return Some(ChainResult::Unavailable),
        Err(e) => {
            warn!("get_address_txos for leaf {leaf_id} failed: {e}");
            return None;
        }
    };
    let txos: Vec<AddressUtxo> = txos
        .iter()
        .filter_map(|txo| address_utxo(txo, leaf_id))
        .collect();
    trace!(
        %leaf_id,
        txos = txos.len(),
        confirmed = txos.iter().filter(|u| u.confirmed).count(),
        "chain: refund address scanned"
    );
    Some(ChainResult::AddressUtxos(txos))
}

/// `None` for an output whose txid does not parse.
fn address_utxo(txo: &Utxo, leaf_id: &TreeNodeId) -> Option<AddressUtxo> {
    match Txid::from_str(&txo.txid) {
        Ok(txid) => Some(AddressUtxo {
            txid,
            vout: txo.vout,
            value: txo.value,
            confirmed: txo.status.confirmed,
            block_height: txo.status.block_height,
        }),
        Err(e) => {
            warn!("skipping refund txo {} for leaf {leaf_id}: {e}", txo.txid);
            None
        }
    }
}

#[cfg(test)]
mod tests;
