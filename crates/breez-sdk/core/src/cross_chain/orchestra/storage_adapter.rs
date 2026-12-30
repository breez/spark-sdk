//! Orchestra rows in the provider-agnostic `cross_chain_swaps` table.
//!
//! Orchestra has no money-critical secrets to keep at rest, so `secrets` is
//! always empty. The row's `data` JSON carries the lookup key and the
//! quote-time values that don't appear on the live `Order` polled per tick.
//! Live status / `sparkTxHash` / `amountOut` are read off the `/status`
//! response. Only a failed or refunded receive records its outcome, on the
//! closed row, which syncs so every device can show the same failed payment.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{
    ConversionStatus, PaymentTokenMetadata, Storage,
    error::SdkError,
    persist::{StorageError, StoredCrossChainSwap},
    utils::time::now_secs,
};

pub(crate) const PROVIDER_TAG_ORCHESTRA: &str = "orchestra";

/// Persisted shape of an Orchestra row's `data`. The receive poller drives
/// the row through two states:
///
/// * **Pre-order** (`order_id` absent): look the quote up on
///   `GET /status?quoteId=` with `quote_read_token`. Orchestra picks the
///   deposit up on its own, and an order in the response gives `order_id`. A
///   row without a usable quote token probes `POST /submit` instead, whose
///   200 returns `{ orderId, readToken }` for the adapter to write.
/// * **Order in flight** (`order_id` set): poll `/status` until terminal, by
///   order id with `read_token` when `/submit` issued one, otherwise by quote
///   id with `quote_read_token`. `/submit` is idempotent, so a rejected token
///   is replaced by probing it.
/// * **Lightning-funded** (`source_chain` is `lightning`): `order_id` is set
///   from creation, before anyone pays. The order is polled only once `paid`
///   records its payment, and an unpaid one is closed locally after expiry.
///
/// Live status / `sparkTxHash` / `amountOut` are read off the poll response.
/// Only the outcome of a failed or refunded order is kept, in `failure`.
#[derive(macros::RedactedDebug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OrchestraSwapData {
    pub quote_id: String,
    /// Orchestra order id. Populated once `/status?quoteId=` or `/submit`
    /// returns the order, then stable.
    #[serde(default)]
    pub order_id: Option<String>,
    /// `X-Read-Token` for `/status?id=`, issued by `/submit` and bound to
    /// `order_id`.
    #[serde(default)]
    #[redact]
    pub read_token: Option<String>,
    /// `X-Read-Token` for `/status?quoteId=`, issued by `/quote` and bound to
    /// `quote_id` for 24h from quote creation. Absent on rows written before
    /// quote tokens were stored.
    #[serde(default)]
    #[redact]
    pub quote_read_token: Option<String>,
    /// Wallet's Spark address (the receive destination).
    pub recipient_address: String,
    /// Amountless Spark invoice the provider fulfils on delivery, which ties
    /// the inbound payment to this row. Absent on rows written before
    /// invoice delivery was supported: those link up through the order's
    /// `sparkTxHash` alone.
    #[serde(default)]
    pub spark_invoice: Option<String>,
    /// Whether a payment fulfilling `spark_invoice` has come in. Recorded on
    /// Lightning-funded rows only.
    #[serde(default)]
    pub paid: bool,
    pub source_chain: String,
    pub source_asset: String,
    /// Source chain identifier (e.g. EVM `chainId` as a decimal string).
    /// `None` for non-EVM chains.
    #[serde(default)]
    pub source_chain_id: Option<String>,
    /// Source token contract address. `None` for native-asset routes.
    #[serde(default)]
    pub source_contract_address: Option<String>,
    /// Source asset decimals. Cached here because `ConversionInfo` rendering
    /// needs them and the live `Order` doesn't carry them.
    pub source_decimals: u32,
    pub destination_chain: String,
    pub destination_asset: String,
    /// Destination asset decimals: 8 for BTC sats, the token metadata
    /// decimals (e.g. 6 for USDB) for token destinations.
    #[serde(default = "default_destination_decimals")]
    pub destination_decimals: u32,
    /// Destination Spark token id (`Some("...")` for USDB) or `None` for BTC.
    #[serde(default)]
    pub token_identifier: Option<String>,
    /// Orchestra `amountIn` at quote time. The live `Order.amount_in` may
    /// differ if Orchestra repriced a late deposit, but the quote-time
    /// value is what gets surfaced in `ConversionInfo`.
    pub amount_in: String,
    /// Orchestra `estimatedOut` at quote time. The live `Order.amount_out` is
    /// what the receiver actually gets and is read off the poll response.
    pub expected_amount_out: String,
    /// Quote service fee, in `fee_asset` units.
    #[serde(default)]
    pub fee_amount: Option<String>,
    /// Quote `feeAsset` ticker as Orchestra reports it (`"BTC"` for sats).
    /// Unset on rows written before it was stored.
    #[serde(default)]
    pub fee_asset: Option<String>,
    /// Decimals of `fee_asset`. Unset when Orchestra did not report them.
    #[serde(default)]
    pub fee_asset_decimals: Option<u32>,
    /// Quote expiry, unix seconds. Not authoritative for the receive
    /// lifecycle: Orchestra may reprice late deposits.
    pub expires_at: u64,
    /// How the order ended, when Orchestra failed or refunded it. Written as
    /// the row closes.
    #[serde(default)]
    pub failure: Option<ReceiveFailure>,
}

fn default_destination_decimals() -> u32 {
    8
}

/// The outcome of a receive whose order Orchestra failed or refunded: what a
/// device needs to record the failed payment without calling Orchestra or
/// Spark.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReceiveFailure {
    /// `Refunded` or `Failed`.
    pub status: ConversionStatus,
    /// The deposit Orchestra received, in source-asset base units.
    #[serde(default)]
    pub deposit_amount: Option<String>,
    /// The deposit transaction on the source chain.
    #[serde(default)]
    pub deposit_tx_hash: Option<String>,
    /// The transaction that returned the deposit to the sender.
    #[serde(default)]
    pub refund_tx_hash: Option<String>,
    /// When Orchestra created the order, unix seconds.
    pub created_at: u64,
    /// Metadata of `token_identifier`, set on token destinations.
    #[serde(default)]
    pub token_metadata: Option<PaymentTokenMetadata>,
}

/// Thin wrapper over [`Storage`]'s `cross_chain_swaps` methods, keyed to
/// the Orchestra provider tag.
pub(crate) struct OrchestraStorageAdapter {
    storage: Arc<dyn Storage>,
}

impl OrchestraStorageAdapter {
    pub(crate) fn new(storage: Arc<dyn Storage>) -> Self {
        Self { storage }
    }

    /// Assembles a `StoredCrossChainSwap` row for the given Orchestra data.
    /// Pure (no I/O): Orchestra keeps no money-critical secrets, so
    /// `secrets` stays empty and no signer is involved.
    fn to_stored(data: &OrchestraSwapData) -> Result<StoredCrossChainSwap, SdkError> {
        let serialized = serde_json::to_string(data)
            .map_err(|e| SdkError::Generic(format!("Failed to serialize Orchestra row: {e}")))?;
        Ok(StoredCrossChainSwap {
            provider: PROVIDER_TAG_ORCHESTRA.to_string(),
            id: data.quote_id.clone(),
            is_terminal: false,
            updated_at: now_secs(),
            data: serialized,
            secrets: String::new(),
        })
    }

    /// Upsert an Orchestra row.
    pub(crate) async fn upsert(&self, data: &OrchestraSwapData) -> Result<(), SdkError> {
        let stored = Self::to_stored(data)?;
        self.storage
            .set_cross_chain_swap(stored)
            .await
            .map_err(|e| map_storage_err(&e))
    }

    /// Returns the active rows the receive poller should sweep. Corrupt
    /// rows are logged and skipped so one bad row doesn't stall the rest.
    pub(crate) async fn list_active(
        &self,
    ) -> Result<Vec<(StoredCrossChainSwap, OrchestraSwapData)>, SdkError> {
        let rows = self
            .storage
            .list_active_cross_chain_swaps(PROVIDER_TAG_ORCHESTRA.to_string())
            .await
            .map_err(|e| map_storage_err(&e))?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            match serde_json::from_str::<OrchestraSwapData>(&row.data) {
                Ok(data) => out.push((row, data)),
                Err(e) => {
                    tracing::warn!(
                        "Skipping Orchestra row '{}': failed to parse data: {e}",
                        row.id
                    );
                }
            }
        }
        Ok(out)
    }

    /// Pre-order to in-flight transition: persist `order_id` and
    /// `read_token` once Orchestra reports the order, returning the updated
    /// `(row, data)` so the caller can poll `/status` in the same tick.
    /// `data` is stable after this until `mark_terminal`.
    pub(crate) async fn attach_order_handle(
        &self,
        mut row: StoredCrossChainSwap,
        mut data: OrchestraSwapData,
        order_id: String,
        read_token: Option<String>,
    ) -> Result<(StoredCrossChainSwap, OrchestraSwapData), SdkError> {
        data.order_id = Some(order_id);
        data.read_token = read_token;
        row.data = serde_json::to_string(&data).map_err(|e| {
            SdkError::Generic(format!(
                "Failed to serialize Orchestra row with its order handle: {e}"
            ))
        })?;
        row.updated_at = now_secs();
        self.storage
            .set_cross_chain_swap(row.clone())
            .await
            .map_err(|e| map_storage_err(&e))?;
        Ok((row, data))
    }

    /// Closes a row, writing `data` in the same update so the closed row
    /// syncs with it.
    pub(crate) async fn close_with(
        &self,
        mut row: StoredCrossChainSwap,
        data: &OrchestraSwapData,
    ) -> Result<(), SdkError> {
        row.data = serde_json::to_string(data)
            .map_err(|e| SdkError::Generic(format!("Failed to serialize Orchestra row: {e}")))?;
        self.mark_terminal(row).await
    }

    /// Flip a row terminal.
    pub(crate) async fn mark_terminal(
        &self,
        mut row: StoredCrossChainSwap,
    ) -> Result<(), SdkError> {
        row.is_terminal = true;
        row.updated_at = now_secs();
        self.storage
            .set_cross_chain_swap(row)
            .await
            .map_err(|e| map_storage_err(&e))
    }
}

fn map_storage_err(e: &StorageError) -> SdkError {
    SdkError::StorageError(e.to_string())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod storage_tests;
