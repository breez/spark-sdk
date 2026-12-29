use std::{str::FromStr, sync::Arc};

use bitcoin::{Transaction, Txid, consensus::encode::deserialize_hex};
use tracing::warn;

use crate::{
    BitcoinChainService, DepositInfo, SdkError,
    persist::{CachedTx, ObjectCacheRepository, Storage},
};

#[derive(Debug, Clone)]
pub(crate) struct DetailedUtxo {
    pub tx: Transaction,
    pub vout: u32,
    pub txid: Txid,
    pub value: u64,
}

impl DetailedUtxo {
    pub fn into_deposit_info(self, is_mature: bool) -> DepositInfo {
        DepositInfo {
            txid: self.txid.to_string(),
            vout: self.vout,
            amount_sats: self.value,
            is_mature,
            refund_tx: None,
            refund_tx_id: None,
            refund_state: None,
            claim_error: None,
            instant_claim_status: None,
            max_claim_fee: None,
        }
    }
}

pub(crate) struct CachedUtxoFetcher {
    pub chain_service: Arc<dyn BitcoinChainService>,
    pub storage: Arc<dyn Storage>,
}

impl CachedUtxoFetcher {
    pub fn new(chain_service: Arc<dyn BitcoinChainService>, storage: Arc<dyn Storage>) -> Self {
        Self {
            chain_service,
            storage,
        }
    }

    pub async fn fetch_detailed_utxo(
        &self,
        txid: &str,
        vout: u32,
    ) -> Result<DetailedUtxo, SdkError> {
        let requested_txid = Txid::from_str(txid)
            .map_err(|_| SdkError::Generic("Failed to parse txid".to_string()))?;
        let cache = ObjectCacheRepository::new(self.storage.clone());

        // Cached entries are revalidated on every read: one that fails the
        // txid rebind (poisoned by a misbehaving backend, or corrupt) is
        // evicted and refetched instead of being served forever. A read error
        // (e.g. an entry whose stored JSON does not parse) is a miss too: the
        // refetch overwrites the bad entry.
        let tx = match cache.fetch_tx(txid).await {
            Ok(Some(cached)) => match verify_tx_hex(&cached.raw_tx, requested_txid) {
                Ok(tx) => tx,
                Err(e) => {
                    warn!("Evicting cached tx {txid} failing integrity check: {e}");
                    cache.delete_tx(txid).await?;
                    self.fetch_verified(&cache, txid, requested_txid).await?
                }
            },
            Ok(None) => self.fetch_verified(&cache, txid, requested_txid).await?,
            Err(e) => {
                warn!("Failed to read cached tx {txid}, refetching: {e}");
                self.fetch_verified(&cache, txid, requested_txid).await?
            }
        };

        let txout = tx.output.get(vout as usize).ok_or(SdkError::MissingUtxo {
            tx: txid.to_string(),
            vout,
        })?;
        let amount_sats = txout.value.to_sat();
        Ok(DetailedUtxo {
            tx,
            vout,
            txid: requested_txid,
            value: amount_sats,
        })
    }

    /// The value of `txid:vout` from a transaction already in the cache, without
    /// reaching the chain service. `None` when it is not cached, or the cached
    /// entry does not check out.
    pub async fn cached_value(&self, txid: &str, vout: u32) -> Option<u64> {
        let requested_txid = Txid::from_str(txid).ok()?;
        let cached = ObjectCacheRepository::new(self.storage.clone())
            .fetch_tx(txid)
            .await
            .ok()??;
        let tx = verify_tx_hex(&cached.raw_tx, requested_txid).ok()?;
        tx.output
            .get(vout as usize)
            .map(|txout| txout.value.to_sat())
    }

    /// Fetches the tx from the chain backend and rebinds it to the requested
    /// txid before cache insertion, so a wrong response is rejected instead of
    /// poisoning the cache.
    async fn fetch_verified(
        &self,
        cache: &ObjectCacheRepository,
        txid: &str,
        requested_txid: Txid,
    ) -> Result<Transaction, SdkError> {
        let tx_hex = self
            .chain_service
            .get_transaction_hex(txid.to_string())
            .await?;
        let tx = verify_tx_hex(&tx_hex, requested_txid)?;
        cache.save_tx(txid, &CachedTx { raw_tx: tx_hex }).await?;
        Ok(tx)
    }
}

/// Parses `tx_hex` and requires its recomputed txid to equal `requested_txid`,
/// surfacing a mismatch as an explicit integrity error rather than a missing
/// UTXO.
fn verify_tx_hex(tx_hex: &str, requested_txid: Txid) -> Result<Transaction, SdkError> {
    let tx: Transaction = deserialize_hex(tx_hex)?;
    let actual_txid = tx.compute_txid();
    if actual_txid != requested_txid {
        return Err(SdkError::ChainServiceError(format!(
            "integrity check failed: requested transaction {requested_txid}, backend returned {actual_txid}"
        )));
    }
    Ok(tx)
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests;
