use std::str::FromStr;
use std::sync::Arc;

use bitcoin::{Transaction, Txid, consensus::encode::deserialize_hex};

use super::{BitcoinChainService, ChainServiceError, Outspend, RecommendedFees, TxStatus, Utxo};

/// Wraps a [`BitcoinChainService`] and rebinds every fetched transaction to
/// the requested txid, so callers of the trait get the integrity check
/// regardless of which backend (built-in or user-supplied) is configured.
pub(crate) struct ValidatingChainService {
    inner: Arc<dyn BitcoinChainService>,
}

impl ValidatingChainService {
    pub(crate) fn new(inner: Arc<dyn BitcoinChainService>) -> Self {
        Self { inner }
    }
}

#[macros::async_trait]
impl BitcoinChainService for ValidatingChainService {
    async fn get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.inner.get_address_utxos(address).await
    }

    async fn get_address_txos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.inner.get_address_txos(address).await
    }

    async fn get_transaction_status(&self, txid: String) -> Result<TxStatus, ChainServiceError> {
        self.inner.get_transaction_status(txid).await
    }

    async fn get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError> {
        let tx_hex = self.inner.get_transaction_hex(txid.clone()).await?;
        verify_transaction_hex(&txid, &tx_hex)?;
        Ok(tx_hex)
    }

    async fn get_outspend(&self, txid: String, vout: u32) -> Result<Outspend, ChainServiceError> {
        self.inner.get_outspend(txid, vout).await
    }

    async fn broadcast_transaction(&self, tx: String) -> Result<(), ChainServiceError> {
        self.inner.broadcast_transaction(tx).await
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        self.inner.recommended_fees().await
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        self.inner.tip_height().await
    }
}

/// Requires the recomputed txid of `tx_hex` to equal the requested `txid`,
/// rejecting a substituted or malformed backend response.
fn verify_transaction_hex(txid: &str, tx_hex: &str) -> Result<(), ChainServiceError> {
    let requested_txid = Txid::from_str(txid)
        .map_err(|e| ChainServiceError::Generic(format!("invalid txid {txid}: {e}")))?;
    let tx: Transaction = deserialize_hex(tx_hex).map_err(|e| {
        ChainServiceError::Generic(format!("invalid transaction hex for {txid}: {e}"))
    })?;
    let actual_txid = tx.compute_txid();
    if actual_txid != requested_txid {
        return Err(ChainServiceError::Generic(format!(
            "integrity check failed: requested transaction {requested_txid}, backend returned {actual_txid}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
