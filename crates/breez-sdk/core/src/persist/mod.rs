pub(crate) mod backend;
#[cfg(any(feature = "mysql", feature = "db-storage-api"))]
pub mod mysql;
pub(crate) mod path;
#[cfg(any(feature = "postgres", feature = "db-storage-api"))]
pub mod postgres;
#[cfg(feature = "sqlite")]
pub(crate) mod sqlite;

// The `sqlite`, `postgres` and `mysql` storage backends use native-only Rust
// drivers and cannot be built for the wasm32 target. WASM builds use a
// JS-backed storage backend instead, so none of these features apply there.
#[cfg(all(
    any(feature = "sqlite", feature = "postgres", feature = "mysql"),
    target_family = "wasm",
    target_os = "unknown"
))]
compile_error!(
    "the `sqlite`, `postgres` and `mysql` storage features are native-only and \
     cannot be enabled for the wasm32 target"
);

use std::{collections::HashMap, sync::Arc};

use bitcoin::hashes::sha256;
use macros::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AssetFilter, Contact, ConversionInfo, ConversionStatus, DepositClaimError, DepositInfo,
    InstantClaimStatus, LightningAddressInfo, ListContactsRequest, ListPaymentsRequest,
    LnurlPayInfo, LnurlWithdrawInfo, MaxFee, PaymentDetailsFilter, PaymentStatus, PaymentType,
    RefundState, SparkHtlcStatus, TokenBalance, TokenMetadata, TokenTransactionType,
    models::Payment,
    sync_storage::{IncomingChange, OutgoingChange, Record, UnversionedRecordChange},
};

const ACCOUNT_INFO_KEY: &str = "account_info";
const LAST_SYNC_TIME_KEY: &str = "last_sync_time";
const LAST_SYNCED_AT_KEY: &str = "last_synced_at";
pub(crate) const LIGHTNING_ADDRESS_KEY: &str = "lightning_address";
const LNURL_METADATA_UPDATED_AFTER_KEY: &str = "lnurl_metadata_updated_after";
const SYNC_OFFSET_KEY: &str = "sync_offset";
const TX_CACHE_KEY: &str = "tx_cache";
// Note: the key "static_deposit_address" may still exist in storage from older versions.
// Versioned: entries under the unversioned "token_metadata_" prefix lack `extra_metadata`.
const TOKEN_METADATA_KEY_PREFIX: &str = "token_metadata_v2_";
const PAYMENT_METADATA_KEY_PREFIX: &str = "payment_metadata";
const CONVERSION_DELIVERY_INVOICE_KEY_PREFIX: &str = "conversion_delivery_invoice";
const CONVERSION_DELIVERY_METADATA_KEY_PREFIX: &str = "conversion_delivery_metadata";
const CONVERSIONS_IN_FLIGHT_KEY: &str = "conversions_in_flight";
const PUBLISHED_PACKAGE_KEY_PREFIX: &str = "published_package_";
const SPARK_PRIVATE_MODE_INITIALIZED_KEY: &str = "spark_private_mode_initialized";
const FLASHNET_REWARDS_DELEGATION_KEY: &str = "flashnet_rewards_delegation";
pub(crate) const STABLE_BALANCE_ACTIVE_LABEL_KEY: &str = "stable_balance_active_label";
const PENDING_CONVERSIONS_KEY: &str = "pending_conversions";
const PENDING_LIGHTNING_SENDS_KEY: &str = "pending_lightning_sends";
const CONVERSION_BACKOFF_KEY: &str = "conversion_backoff";
const RECOVERABLE_FUNDS_KEY: &str = "recoverable_funds";
/// The longest key every storage accepts: `MySQL` keeps it in a `VARCHAR(255)`.
const MAX_SETTINGS_KEY_LEN: usize = 255;
const HODL_INVOICE_AMOUNT_KEY_PREFIX: &str = "hodl_invoice_amount";

/// Wrapper stored in the cache that carries context about whether the value
/// was written as part of a recovery or a client-initiated change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CachedLightningAddress {
    pub address: Option<LightningAddressInfo>,
    pub recovered: bool,
}

/// Parses a cached lightning address value.
pub(crate) fn parse_cached_lightning_address(
    value: &str,
) -> Result<CachedLightningAddress, StorageError> {
    serde_json::from_str(value).map_err(|e| StorageError::Serialization(e.to_string()))
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum UpdateDepositPayload {
    ClaimError {
        error: DepositClaimError,
    },
    Refund {
        refund_txid: String,
        refund_tx: String,
        state: RefundState,
    },
    InstantClaim {
        status: InstantClaimStatus,
    },
    /// Moves an existing refund between states without touching the refund
    /// itself or the last claim error. Applies only while `refund_txid` is still
    /// the stored refund, so a state decided against one refund cannot land on a
    /// newer one.
    RefundBroadcastState {
        refund_txid: String,
        state: RefundState,
    },
    /// Sets the fee ceiling standing for this deposit, which later automatic
    /// claims run under. `None` clears it, returning the deposit to the
    /// configured ceiling.
    MaxClaimFee {
        max_fee: Option<MaxFee>,
    },
}

/// A static deposit address being watched on-chain for unconfirmed deposits.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct WatchedDepositAddress {
    pub address: String,
    /// When the address was handed out, in seconds since the epoch. The watch
    /// window is measured from here.
    pub issued_at: u64,
    /// Whether a deposit to it has been seen unconfirmed.
    pub seen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum UpdateWatchedAddressPayload {
    /// Starts watching the address, or restarts the window on one already
    /// watched, clearing `seen`.
    Watch { issued_at: u64 },
    /// Records that a deposit to it has been seen unconfirmed.
    Seen,
    /// Stops watching it, removing the row. Applies only while `issued_at` is
    /// still the stored value, so an address handed out again since it was read
    /// is not retired by a decision taken before that.
    Unwatch { issued_at: u64 },
}

/// A transaction the chain service reported in a block.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ChainTransaction {
    pub txid: String,
    pub block_height: u32,
}

/// The on-chain output holding a leaf's funds after a watchtower exit.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct StoredWatchtowerExitOutput {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub script_pubkey: String,
    /// The block the output's transaction is in.
    pub block_height: u32,
}

/// A transaction the Spark operators co-signed, with a
/// [`StoredWatchtowerExitOutput`] as its input.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct WatchtowerExitRecovery {
    pub txid: String,
    pub transaction_hex: String,
    /// The amount of the transaction's output. Its fee is its input's amount less this.
    pub output_amount_sats: u64,
}

/// What is stored about a leaf with funds to recover on-chain.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LeafRecovery {
    pub leaf_id: String,
    /// When the SDK last completed a check of the leaf's on-chain state with
    /// the chain service, in seconds since the epoch. Unset while it has
    /// completed none.
    pub chain_checked_at: Option<u64>,
    pub watchtower_exit_output: Option<StoredWatchtowerExitOutput>,
    /// The co-signed recoveries of `watchtower_exit_output`, ordered by txid.
    pub watchtower_exit_recoveries: Vec<WatchtowerExitRecovery>,
    /// The spend of `watchtower_exit_output`, once it is in a block.
    pub watchtower_exit_spend: Option<ChainTransaction>,
    /// The sweep of the leaf's refund, once it is in a block.
    pub unilateral_exit_sweep: Option<ChainTransaction>,
}

/// A change to a stored [`LeafRecovery`]. The storage keeps what it holds for a
/// part left unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct UpdateLeafRecovery {
    pub leaf_id: String,
    /// The storage keeps the later of this time and the one it holds.
    pub chain_checked_at: Option<u64>,
    /// The storage replaces the output it holds with this one. When this one
    /// is at another txid or vout, the storage also removes the recoveries and
    /// the spend it holds, which belong to the replaced output.
    pub watchtower_exit_output: Option<StoredWatchtowerExitOutput>,
    /// The storage adds this recovery unless it holds one with the same txid.
    pub watchtower_exit_recovery: Option<WatchtowerExitRecovery>,
    /// The storage replaces the spend it holds with this one.
    pub watchtower_exit_spend: Option<ChainTransaction>,
    /// The storage replaces the sweep it holds with this one.
    pub unilateral_exit_sweep: Option<ChainTransaction>,
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SetLnurlMetadataItem {
    pub payment_hash: String,
    pub sender_comment: Option<String>,
    pub nostr_zap_request: Option<String>,
    pub nostr_zap_receipt: Option<String>,
    pub lightning_address: Option<String>,
}

impl From<lnurl_models::ListMetadataMetadata> for SetLnurlMetadataItem {
    fn from(value: lnurl_models::ListMetadataMetadata) -> Self {
        SetLnurlMetadataItem {
            payment_hash: value.payment_hash,
            sender_comment: value.sender_comment,
            nostr_zap_request: value.nostr_zap_request,
            nostr_zap_receipt: value.nostr_zap_receipt,
            lightning_address: value.lightning_address,
        }
    }
}

/// Errors that can occur during storage operations
#[derive(Debug, Error, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum StorageError {
    /// Connection-related errors (pool exhaustion, timeouts, connection refused).
    /// These are often transient and may be retried.
    #[error("Connection error: {0}")]
    Connection(String),

    #[error("Underlying implementation error: {0}")]
    Implementation(String),

    /// Database initialization error
    #[error("Failed to initialize database: {0}")]
    InitializationError(String),

    #[error("Failed to serialize/deserialize data: {0}")]
    Serialization(String),

    #[error("Not found")]
    NotFound,
}

impl From<serde_json::Error> for StorageError {
    fn from(e: serde_json::Error) -> Self {
        StorageError::Serialization(e.to_string())
    }
}

impl From<std::num::TryFromIntError> for StorageError {
    fn from(e: std::num::TryFromIntError) -> Self {
        StorageError::Implementation(format!("integer overflow: {e}"))
    }
}

/// Selects payments by conversion type + status for background tasks.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum ConversionFilter {
    /// AMM conversions that need a refund (clawback).
    AmmRefundNeeded,
    /// Orchestra orders that have not yet reached a terminal state.
    OrchestraPending,
    /// AMM conversion legs that have not settled: `Pending` or
    /// `RefundNeeded`. Unlike the other filters it also lists nested
    /// payments, since a conversion's legs usually sit under the payment
    /// they serve.
    AmmUnsettled,
}

#[cfg(any(
    feature = "sqlite",
    feature = "postgres",
    feature = "mysql",
    feature = "db-storage-api"
))]
impl StorageListPaymentsRequest {
    /// Whether nested payments are listed too, which only the
    /// [`ConversionFilter::AmmUnsettled`] filter asks for.
    pub(crate) fn includes_nested(&self) -> bool {
        self.payment_details_filter.iter().flatten().any(|filter| {
            matches!(
                filter,
                StoragePaymentDetailsFilter::Spark {
                    conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    ..
                } | StoragePaymentDetailsFilter::Token {
                    conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    ..
                } | StoragePaymentDetailsFilter::Lightning {
                    conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    ..
                }
            )
        })
    }
}

/// Storage-internal variant of [`PaymentDetailsFilter`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum StoragePaymentDetailsFilter {
    Spark {
        htlc_status: Option<Vec<SparkHtlcStatus>>,
        conversion_filter: Option<ConversionFilter>,
    },
    Token {
        conversion_filter: Option<ConversionFilter>,
        tx_hash: Option<String>,
        tx_type: Option<TokenTransactionType>,
    },
    Lightning {
        htlc_status: Option<Vec<SparkHtlcStatus>>,
        conversion_filter: Option<ConversionFilter>,
    },
}

impl From<PaymentDetailsFilter> for StoragePaymentDetailsFilter {
    fn from(filter: PaymentDetailsFilter) -> Self {
        match filter {
            PaymentDetailsFilter::Spark {
                htlc_status,
                conversion_refund_needed,
            } => StoragePaymentDetailsFilter::Spark {
                htlc_status,
                conversion_filter: conversion_refund_needed
                    .and_then(|v| v.then_some(ConversionFilter::AmmRefundNeeded)),
            },
            PaymentDetailsFilter::Token {
                conversion_refund_needed,
                tx_hash,
                tx_type,
            } => StoragePaymentDetailsFilter::Token {
                conversion_filter: conversion_refund_needed
                    .and_then(|v| v.then_some(ConversionFilter::AmmRefundNeeded)),
                tx_hash,
                tx_type,
            },
            PaymentDetailsFilter::Lightning { htlc_status } => {
                StoragePaymentDetailsFilter::Lightning {
                    htlc_status,
                    conversion_filter: None,
                }
            }
        }
    }
}

impl From<StoragePaymentDetailsFilter> for PaymentDetailsFilter {
    fn from(filter: StoragePaymentDetailsFilter) -> Self {
        match filter {
            StoragePaymentDetailsFilter::Spark {
                htlc_status,
                conversion_filter,
            } => PaymentDetailsFilter::Spark {
                htlc_status,
                conversion_refund_needed: conversion_filter
                    .map(|f| matches!(f, ConversionFilter::AmmRefundNeeded)),
            },
            StoragePaymentDetailsFilter::Token {
                conversion_filter,
                tx_hash,
                tx_type,
            } => PaymentDetailsFilter::Token {
                conversion_refund_needed: conversion_filter
                    .map(|f| matches!(f, ConversionFilter::AmmRefundNeeded)),
                tx_hash,
                tx_type,
            },
            StoragePaymentDetailsFilter::Lightning { htlc_status, .. } => {
                PaymentDetailsFilter::Lightning { htlc_status }
            }
        }
    }
}

/// Storage-internal variant of [`ListPaymentsRequest`] that uses
/// [`StoragePaymentDetailsFilter`] instead of the public [`PaymentDetailsFilter`].
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct StorageListPaymentsRequest {
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub type_filter: Option<Vec<PaymentType>>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub status_filter: Option<Vec<PaymentStatus>>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub asset_filter: Option<AssetFilter>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub payment_details_filter: Option<Vec<StoragePaymentDetailsFilter>>,
    /// Only payments whose own conversion status, the one stored with their
    /// metadata, is one of these. Unset, the status is not filtered on.
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub conversion_status_filter: Option<Vec<ConversionStatus>>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub from_timestamp: Option<u64>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub to_timestamp: Option<u64>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub offset: Option<u32>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub limit: Option<u32>,
    #[cfg_attr(feature = "uniffi", uniffi(default=None))]
    pub sort_ascending: Option<bool>,
}

impl From<ListPaymentsRequest> for StorageListPaymentsRequest {
    fn from(request: ListPaymentsRequest) -> Self {
        StorageListPaymentsRequest {
            type_filter: request.type_filter,
            status_filter: request.status_filter,
            asset_filter: request.asset_filter,
            payment_details_filter: request
                .payment_details_filter
                .map(|filters| filters.into_iter().map(Into::into).collect()),
            conversion_status_filter: None,
            from_timestamp: request.from_timestamp,
            to_timestamp: request.to_timestamp,
            offset: request.offset,
            limit: request.limit,
            sort_ascending: request.sort_ascending,
        }
    }
}

impl From<StorageListPaymentsRequest> for ListPaymentsRequest {
    fn from(request: StorageListPaymentsRequest) -> Self {
        ListPaymentsRequest {
            type_filter: request.type_filter,
            status_filter: request.status_filter,
            asset_filter: request.asset_filter,
            payment_details_filter: request
                .payment_details_filter
                .map(|filters| filters.into_iter().map(Into::into).collect()),
            from_timestamp: request.from_timestamp,
            to_timestamp: request.to_timestamp,
            offset: request.offset,
            limit: request.limit,
            sort_ascending: request.sort_ascending,
        }
    }
}

/// Metadata associated with a payment that cannot be extracted from the Spark operator.
#[derive(Clone, Default, Deserialize, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PaymentMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_payment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lnurl_pay_info: Option<LnurlPayInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lnurl_withdraw_info: Option<LnurlWithdrawInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lnurl_description: Option<String>,
    /// Conversion info for this payment. Defaults `"type"` to `"amm"` when the
    /// tag is missing (pre-migration sync records).
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_conversion_info_with_default_type",
        default
    )]
    pub conversion_info: Option<ConversionInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversion_status: Option<ConversionStatus>,
}

/// What to do with an incoming payment, given the status already stored.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaymentUpdate {
    /// Leave the stored row: a final status is never replaced by another.
    Skip,
    /// Write the payment. `emit` is whether it is new or its status changed.
    Write { emit: bool },
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
pub(crate) fn payment_update(
    stored: Option<PaymentStatus>,
    incoming: PaymentStatus,
) -> PaymentUpdate {
    match stored {
        Some(stored) if stored == incoming => PaymentUpdate::Write { emit: false },
        Some(stored) if stored.is_final() => PaymentUpdate::Skip,
        None | Some(_) => PaymentUpdate::Write { emit: true },
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
pub(crate) fn parse_payment_status(value: &str) -> Result<PaymentStatus, StorageError> {
    value
        .parse()
        .map_err(|e| StorageError::Implementation(format!("invalid payment status: {e}")))
}

/// Deserializes `ConversionInfo` leniently — ensures the `"type"` tag exists
/// (defaulting to `"amm"` for pre-migration sync records), then deserializes.
/// The `entry().or_insert_with()` is a no-op hash lookup when the tag already
/// exists, so the happy path has minimal overhead beyond the `Value` intermediary.
fn deserialize_conversion_info_with_default_type<'de, D>(
    deserializer: D,
) -> Result<Option<ConversionInfo>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Deserialize;

    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    match value {
        None => Ok(None),
        Some(mut v) => {
            if let Some(obj) = v.as_object_mut() {
                obj.entry("type")
                    .or_insert_with(|| serde_json::Value::String("amm".to_string()));
            }
            match serde_json::from_value::<ConversionInfo>(v) {
                Ok(info) => Ok(Some(info)),
                Err(_) => Ok(None),
            }
        }
    }
}

/// A cross-chain swap row as persisted and synced. Shared across providers
/// (Boltz, Orchestra, future) so each provider's adapter writes opaque
/// JSON into `data` and (optionally) opaque ciphertext into `secrets`.
///
/// For providers with money-critical secrets, the adapter lifts them out of
/// the swap JSON, ECIES-encrypts them, and carries only the ciphertext in
/// `secrets`. The storage layer treats both fields as opaque, so it needs
/// no signer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct StoredCrossChainSwap {
    /// Provider tag (e.g. `"boltz"`, `"orchestra"`).
    pub provider: String,
    /// Provider-scoped swap id (boltz swap id, orchestra quote-or-order id).
    pub id: String,
    /// Lifted from the underlying swap's terminal flag into an indexed column
    /// so `list_active_cross_chain_swaps` filters without parsing `data`.
    pub is_terminal: bool,
    /// Lifted from the underlying swap's `updated_at` into a column so the
    /// row's freshness is inspectable without parsing `data`.
    pub updated_at: u64,
    /// Serialized JSON owned by the cross-chain provider's storage adapter.
    pub data: String,
    /// Base64 of the ECIES ciphertext of the provider's lifted secrets.
    /// Empty for providers with no money-critical secrets to protect at rest.
    pub secrets: String,
}

/// Trait for persistent storage
#[cfg_attr(feature = "uniffi", uniffi::export(with_foreign))]
#[async_trait]
pub trait Storage: Send + Sync {
    async fn delete_cached_item(&self, key: String) -> Result<(), StorageError>;
    async fn get_cached_item(&self, key: String) -> Result<Option<String>, StorageError>;
    async fn set_cached_item(&self, key: String, value: String) -> Result<(), StorageError>;
    /// Lists payments with optional filters and pagination
    ///
    /// Leaves out payments nested under another (with a parent payment id),
    /// unless a payment details filter asks for
    /// [`ConversionFilter::AmmUnsettled`]: then nested payments are listed too.
    ///
    /// Payments are ordered by timestamp, then by id in the same direction, so a
    /// page boundary never splits payments that share a timestamp differently.
    /// `offset` and `limit` count only the payments this call lists, as SQL
    /// applies `OFFSET` after `WHERE`.
    ///
    /// # Arguments
    ///
    /// * `list_payments_request` - The request to list payments
    ///
    /// # Returns
    ///
    /// A vector of payments or a `StorageError`
    async fn list_payments(
        &self,
        request: StorageListPaymentsRequest,
    ) -> Result<Vec<Payment>, StorageError>;

    /// Inserts or updates a payment unless it would replace a terminal status.
    ///
    /// Same-status updates are still persisted so details can be enriched.
    ///
    /// Returns `true` if the caller should emit a payment event (new payment was
    /// inserted, or status transitioned). Returns `false` for redundant
    /// same-status updates and for rejected updates against a terminal stored
    /// status
    async fn apply_payment_update(&self, payment: Payment) -> Result<bool, StorageError>;

    /// Inserts payment metadata into storage
    ///
    /// # Arguments
    ///
    /// * `payment_id` - The ID of the payment
    /// * `metadata` - The metadata to insert
    ///
    /// # Returns
    ///
    /// Success or a `StorageError`
    async fn insert_payment_metadata(
        &self,
        payment_id: String,
        metadata: PaymentMetadata,
    ) -> Result<(), StorageError>;

    /// Gets a payment by its ID
    /// # Arguments
    ///
    /// * `id` - The ID of the payment to retrieve
    ///
    /// # Returns
    ///
    /// The payment if found or None if not found
    async fn get_payment_by_id(&self, id: String) -> Result<Payment, StorageError>;

    /// Gets a payment by its invoice
    /// # Arguments
    ///
    /// * `invoice` - The invoice of the payment to retrieve
    /// # Returns
    ///
    /// The payment if found or None if not found
    async fn get_payment_by_invoice(
        &self,
        invoice: String,
    ) -> Result<Option<Payment>, StorageError>;

    /// Gets payments that have any of the specified parent payment IDs.
    /// Used to load related payments for a set of parent payments.
    ///
    /// # Arguments
    ///
    /// * `parent_payment_ids` - The IDs of the parent payments
    ///
    /// # Returns
    ///
    /// A map of `parent_payment_id` -> Vec<Payment> or a `StorageError`
    async fn get_payments_by_parent_ids(
        &self,
        parent_payment_ids: Vec<String>,
    ) -> Result<HashMap<String, Vec<Payment>>, StorageError>;

    /// Add a deposit to storage (upsert: updates `is_mature` and `amount_sats` on conflict)
    /// # Arguments
    ///
    /// * `txid` - The transaction ID of the deposit
    /// * `vout` - The output index of the deposit
    /// * `amount_sats` - The amount of the deposit in sats
    /// * `is_mature` - Whether the deposit UTXO has enough confirmations to be claimable
    ///
    /// # Returns
    ///
    /// Success or a `StorageError`
    async fn add_deposit(
        &self,
        txid: String,
        vout: u32,
        amount_sats: u64,
        is_mature: bool,
    ) -> Result<(), StorageError>;

    /// Removes an unclaimed deposit from storage
    /// # Arguments
    ///
    /// * `txid` - The transaction ID of the deposit
    /// * `vout` - The output index of the deposit
    ///
    /// # Returns
    ///
    /// Success or a `StorageError`
    async fn delete_deposit(&self, txid: String, vout: u32) -> Result<(), StorageError>;

    /// Lists all unclaimed deposits from storage
    /// # Returns
    ///
    /// A vector of `DepositInfo` or a `StorageError`
    async fn list_deposits(&self) -> Result<Vec<DepositInfo>, StorageError>;

    /// Updates or inserts unclaimed deposit details
    /// # Arguments
    ///
    /// * `txid` - The transaction ID of the deposit
    /// * `vout` - The output index of the deposit
    /// * `payload` - The payload for the update
    ///
    /// # Returns
    ///
    /// Success or a `StorageError`
    async fn update_deposit(
        &self,
        txid: String,
        vout: u32,
        payload: UpdateDepositPayload,
    ) -> Result<(), StorageError>;

    /// Lists the deposit addresses currently being watched for unconfirmed
    /// deposits, most recently issued first.
    async fn list_watched_deposit_addresses(
        &self,
    ) -> Result<Vec<WatchedDepositAddress>, StorageError>;

    /// Applies one change to a watched deposit address. `Watch` inserts or
    /// restarts it, `Seen` marks it, and `Unwatch` removes it.
    async fn update_watched_deposit_address(
        &self,
        address: String,
        payload: UpdateWatchedAddressPayload,
    ) -> Result<(), StorageError>;

    /// Lists every stored leaf recovery, ordered by leaf id.
    async fn list_leaf_recoveries(&self) -> Result<Vec<LeafRecovery>, StorageError>;

    /// Stores a leaf recovery when the leaf has none, then applies the parts of
    /// `update` that are set, all in one atomic write. A txid has one block
    /// height: the one given last.
    async fn update_leaf_recovery(&self, update: UpdateLeafRecovery) -> Result<(), StorageError>;

    async fn set_lnurl_metadata(
        &self,
        metadata: Vec<SetLnurlMetadataItem>,
    ) -> Result<(), StorageError>;

    /// Lists contacts from storage with optional pagination
    async fn list_contacts(
        &self,
        request: ListContactsRequest,
    ) -> Result<Vec<Contact>, StorageError>;

    /// Gets a single contact by its ID
    async fn get_contact(&self, id: String) -> Result<Contact, StorageError>;

    /// Inserts or updates a contact in storage (upsert by id).
    /// Preserves `created_at` on update.
    async fn insert_contact(&self, contact: Contact) -> Result<(), StorageError>;

    /// Deletes a contact by its ID
    async fn delete_contact(&self, id: String) -> Result<(), StorageError>;

    /// Inserts or overwrites a cross-chain swap row (upsert by `(provider, id)`).
    async fn set_cross_chain_swap(&self, swap: StoredCrossChainSwap) -> Result<(), StorageError>;

    /// Gets a single cross-chain swap row by its `(provider, id)`, or `None` if absent.
    async fn get_cross_chain_swap(
        &self,
        provider: String,
        id: String,
    ) -> Result<Option<StoredCrossChainSwap>, StorageError>;

    /// Lists all non-terminal cross-chain swap rows for a single provider
    /// (`provider = ? AND is_terminal = false`).
    async fn list_active_cross_chain_swaps(
        &self,
        provider: String,
    ) -> Result<Vec<StoredCrossChainSwap>, StorageError>;

    // Sync storage methods

    /// Queue a local change, and return its queue id.
    ///
    /// Ids start at 1 and go up in queue order. 0 is never one, since it means
    /// "no queued change" to `complete_outgoing_sync`.
    async fn add_outgoing_change(
        &self,
        record: UnversionedRecordChange,
    ) -> Result<u64, StorageError>;
    /// Store a record the server accepted and drop its queued change.
    ///
    /// `local_revision` is the id of the queued change, or 0 when there is none.
    /// The cursor moves to `record.revision` only when that is the next one, so
    /// it never skips a revision another device wrote.
    async fn complete_outgoing_sync(
        &self,
        record: Record,
        local_revision: u64,
    ) -> Result<(), StorageError>;
    async fn get_pending_outgoing_changes(
        &self,
        limit: u32,
    ) -> Result<Vec<OutgoingChange>, StorageError>;

    /// Get the last committed sync revision.
    ///
    /// The `sync_revision` table tracks the revision up to which this device has
    /// stored what the server holds. It does NOT include pending outgoing queue
    /// ids. This value is used by the sync protocol to request changes from the
    /// server.
    async fn get_last_revision(&self) -> Result<u64, StorageError>;

    /// Insert incoming records from remote sync, and raise the cursor to the
    /// highest of their revisions in the same transaction.
    async fn insert_incoming_records(&self, records: Vec<Record>) -> Result<(), StorageError>;

    /// Delete an incoming record after it has been processed
    async fn delete_incoming_record(&self, record: Record) -> Result<(), StorageError>;

    /// Get incoming records that need to be processed, up to the specified limit
    async fn get_incoming_records(&self, limit: u32) -> Result<Vec<IncomingChange>, StorageError>;

    /// Get the latest outgoing record if any exists
    async fn get_latest_outgoing_change(&self) -> Result<Option<OutgoingChange>, StorageError>;

    /// Update the sync state record from an incoming record
    async fn update_record_from_incoming(&self, record: Record) -> Result<(), StorageError>;

    /// Mark every synced record as not yet known to the current sync server.
    ///
    /// The records keep their data. Their revisions and the cursor become 0.
    /// Incoming records at the stored record's revision are kept, with revision 0.
    /// All others are deleted.
    /// Implementations must do this atomically.
    async fn reset_sync_state(&self) -> Result<(), StorageError>;

    /// Get the synced records whose revision is exactly `revision`
    async fn get_sync_records(&self, revision: u64) -> Result<Vec<Record>, StorageError>;
}

pub(crate) struct ObjectCacheRepository {
    storage: Arc<dyn Storage>,
}

fn hodl_invoice_amount_key(payment_hash: &sha256::Hash) -> String {
    format!("{HODL_INVOICE_AMOUNT_KEY_PREFIX}-{payment_hash}")
}

fn conversion_delivery_metadata_key(invoice: &str) -> String {
    use bitcoin::hashes::Hash;
    format!(
        "{CONVERSION_DELIVERY_METADATA_KEY_PREFIX}-{}",
        sha256::Hash::hash(invoice.as_bytes())
    )
}

/// The key a payment's pending metadata is cached under, and an older key it
/// may still be under. A BOLT11 invoice can make the key longer than a `MySQL`
/// settings key allows, so a long identifier goes in as its SHA-256. The other
/// storages can hold a record an older SDK saved under the whole identifier.
fn payment_metadata_keys(identifier: &str) -> (String, Option<String>) {
    use bitcoin::hashes::{Hash, sha256};
    let key = format!("{PAYMENT_METADATA_KEY_PREFIX}-{identifier}");
    if key.len() <= MAX_SETTINGS_KEY_LEN {
        return (key, None);
    }
    let hashed_key = format!(
        "{PAYMENT_METADATA_KEY_PREFIX}-{}",
        sha256::Hash::hash(identifier.as_bytes())
    );
    (hashed_key, Some(key))
}

impl ObjectCacheRepository {
    pub(crate) fn new(storage: Arc<dyn Storage>) -> Self {
        ObjectCacheRepository { storage }
    }

    pub(crate) async fn save_account_info(
        &self,
        value: &CachedAccountInfo,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(ACCOUNT_INFO_KEY.to_string(), serde_json::to_string(value)?)
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_account_info(
        &self,
    ) -> Result<Option<CachedAccountInfo>, StorageError> {
        let value = self
            .storage
            .get_cached_item(ACCOUNT_INFO_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn save_sync_info(&self, value: &CachedSyncInfo) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(SYNC_OFFSET_KEY.to_string(), serde_json::to_string(value)?)
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_sync_info(&self) -> Result<Option<CachedSyncInfo>, StorageError> {
        let value = self
            .storage
            .get_cached_item(SYNC_OFFSET_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    /// Records a successfully published signed package under its package id
    /// (swap transfer id or token partial-transaction digest), mapping to the
    /// resulting payment id ("swap" for swap packages), so a replayed publish
    /// can answer without re-submitting.
    pub(crate) async fn save_published_package(
        &self,
        package_id: &str,
        payment_id: &str,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                format!("{PUBLISHED_PACKAGE_KEY_PREFIX}{package_id}"),
                payment_id.to_string(),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_published_package(
        &self,
        package_id: &str,
    ) -> Result<Option<String>, StorageError> {
        self.storage
            .get_cached_item(format!("{PUBLISHED_PACKAGE_KEY_PREFIX}{package_id}"))
            .await
    }

    pub(crate) async fn save_recoverable_funds(&self, sats: u64) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(RECOVERABLE_FUNDS_KEY.to_string(), sats.to_string())
            .await
    }

    pub(crate) async fn fetch_recoverable_funds(&self) -> Result<Option<u64>, StorageError> {
        let value = self
            .storage
            .get_cached_item(RECOVERABLE_FUNDS_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    /// Keeps the highest amount saved for a payment hash, because an earlier
    /// invoice for that hash may still be payable.
    pub(crate) async fn save_hodl_invoice_amount(
        &self,
        payment_hash: &sha256::Hash,
        amount_sats: u64,
    ) -> Result<(), StorageError> {
        let kept = self.fetch_hodl_invoice_amount(payment_hash).await?;
        let highest = kept.map_or(amount_sats, |kept| kept.max(amount_sats));
        self.storage
            .set_cached_item(hodl_invoice_amount_key(payment_hash), highest.to_string())
            .await
    }

    pub(crate) async fn fetch_hodl_invoice_amount(
        &self,
        payment_hash: &sha256::Hash,
    ) -> Result<Option<u64>, StorageError> {
        let value = self
            .storage
            .get_cached_item(hodl_invoice_amount_key(payment_hash))
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn delete_hodl_invoice_amount(
        &self,
        payment_hash: &sha256::Hash,
    ) -> Result<(), StorageError> {
        self.storage
            .delete_cached_item(hodl_invoice_amount_key(payment_hash))
            .await
    }

    pub(crate) async fn save_tx(&self, txid: &str, value: &CachedTx) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                format!("{TX_CACHE_KEY}-{txid}"),
                serde_json::to_string(value)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn delete_tx(&self, txid: &str) -> Result<(), StorageError> {
        self.storage
            .delete_cached_item(format!("{TX_CACHE_KEY}-{txid}"))
            .await
    }

    pub(crate) async fn fetch_tx(&self, txid: &str) -> Result<Option<CachedTx>, StorageError> {
        let value = self
            .storage
            .get_cached_item(format!("{TX_CACHE_KEY}-{txid}"))
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn save_lightning_address(
        &self,
        value: &LightningAddressInfo,
        recovered: bool,
    ) -> Result<(), StorageError> {
        let cached = CachedLightningAddress {
            address: Some(value.clone()),
            recovered,
        };
        self.storage
            .set_cached_item(
                LIGHTNING_ADDRESS_KEY.to_string(),
                serde_json::to_string(&cached)?,
            )
            .await?;
        Ok(())
    }

    /// Marks the lightning address as "no address registered" by storing `None`.
    pub(crate) async fn delete_lightning_address(
        &self,
        recovered: bool,
    ) -> Result<(), StorageError> {
        let cached = CachedLightningAddress {
            address: None,
            recovered,
        };
        self.storage
            .set_cached_item(
                LIGHTNING_ADDRESS_KEY.to_string(),
                serde_json::to_string(&cached)?,
            )
            .await?;
        Ok(())
    }

    /// Returns:
    /// - `Ok(None)` — key absent, never recovered
    /// - `Ok(Some(None))` — recovered, no address registered
    /// - `Ok(Some(Some(info)))` — recovered, has address
    pub(crate) async fn fetch_lightning_address(
        &self,
    ) -> Result<Option<Option<LightningAddressInfo>>, StorageError> {
        let value = self
            .storage
            .get_cached_item(LIGHTNING_ADDRESS_KEY.to_string())
            .await?;
        match value {
            Some(value) => {
                let cached = parse_cached_lightning_address(&value)?;
                Ok(Some(cached.address))
            }
            None => Ok(None),
        }
    }

    pub(crate) async fn save_token_metadata(
        &self,
        value: &TokenMetadata,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                format!("{TOKEN_METADATA_KEY_PREFIX}{}", value.identifier),
                serde_json::to_string(value)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_token_metadata(
        &self,
        identifier: &str,
    ) -> Result<Option<TokenMetadata>, StorageError> {
        let value = self
            .storage
            .get_cached_item(format!("{TOKEN_METADATA_KEY_PREFIX}{identifier}"))
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn save_payment_metadata(
        &self,
        identifier: &str,
        value: &PaymentMetadata,
    ) -> Result<(), StorageError> {
        let (key, _) = payment_metadata_keys(identifier);
        self.storage
            .set_cached_item(key, serde_json::to_string(value)?)
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_payment_metadata(
        &self,
        identifier: &str,
    ) -> Result<Option<PaymentMetadata>, StorageError> {
        let (key, older_key) = payment_metadata_keys(identifier);
        let mut value = self.storage.get_cached_item(key).await?;
        if value.is_none()
            && let Some(older_key) = older_key
        {
            value = self.storage.get_cached_item(older_key).await?;
        }
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn delete_payment_metadata(
        &self,
        identifier: &str,
    ) -> Result<(), StorageError> {
        let (key, older_key) = payment_metadata_keys(identifier);
        self.storage.delete_cached_item(key).await?;
        if let Some(older_key) = older_key {
            self.storage.delete_cached_item(older_key).await?;
        }
        Ok(())
    }

    /// The pending record of a conversion delivery, cached under the Spark
    /// invoice it pays. Keyed by the invoice's SHA-256, since a token invoice
    /// is longer than a `MySQL` settings key allows.
    pub(crate) async fn save_conversion_delivery_metadata(
        &self,
        invoice: &str,
        value: &PaymentMetadata,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                conversion_delivery_metadata_key(invoice),
                serde_json::to_string(value)?,
            )
            .await
    }

    pub(crate) async fn fetch_conversion_delivery_metadata(
        &self,
        invoice: &str,
    ) -> Result<Option<PaymentMetadata>, StorageError> {
        let value = self
            .storage
            .get_cached_item(conversion_delivery_metadata_key(invoice))
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn delete_conversion_delivery_metadata(
        &self,
        invoice: &str,
    ) -> Result<(), StorageError> {
        self.storage
            .delete_cached_item(conversion_delivery_metadata_key(invoice))
            .await
    }

    /// The Spark invoice a conversion quote delivers to, kept until the
    /// delivery's record is final.
    pub(crate) async fn save_conversion_delivery_invoice(
        &self,
        quote_id: &str,
        invoice: &str,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                format!("{CONVERSION_DELIVERY_INVOICE_KEY_PREFIX}-{quote_id}"),
                invoice.to_string(),
            )
            .await
    }

    pub(crate) async fn fetch_conversion_delivery_invoice(
        &self,
        quote_id: &str,
    ) -> Result<Option<String>, StorageError> {
        self.storage
            .get_cached_item(format!(
                "{CONVERSION_DELIVERY_INVOICE_KEY_PREFIX}-{quote_id}"
            ))
            .await
    }

    pub(crate) async fn delete_conversion_delivery_invoice(
        &self,
        quote_id: &str,
    ) -> Result<(), StorageError> {
        self.storage
            .delete_cached_item(format!(
                "{CONVERSION_DELIVERY_INVOICE_KEY_PREFIX}-{quote_id}"
            ))
            .await
    }

    /// The conversions this device placed whose orders have not settled, as
    /// the converter's JSON.
    pub(crate) async fn save_conversions_in_flight(&self, json: &str) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(CONVERSIONS_IN_FLIGHT_KEY.to_string(), json.to_string())
            .await
    }

    pub(crate) async fn fetch_conversions_in_flight(&self) -> Result<Option<String>, StorageError> {
        self.storage
            .get_cached_item(CONVERSIONS_IN_FLIGHT_KEY.to_string())
            .await
    }

    pub(crate) async fn save_spark_private_mode_initialized(&self) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                SPARK_PRIVATE_MODE_INITIALIZED_KEY.to_string(),
                "true".to_string(),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_spark_private_mode_initialized(&self) -> Result<bool, StorageError> {
        let value = self
            .storage
            .get_cached_item(SPARK_PRIVATE_MODE_INITIALIZED_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(value == "true"),
            None => Ok(false),
        }
    }

    pub(crate) async fn save_rewards_delegation(
        &self,
        value: &CachedRewardsDelegation,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                FLASHNET_REWARDS_DELEGATION_KEY.to_string(),
                serde_json::to_string(value)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_rewards_delegation(
        &self,
    ) -> Result<Option<CachedRewardsDelegation>, StorageError> {
        let value = self
            .storage
            .get_cached_item(FLASHNET_REWARDS_DELEGATION_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn save_stable_balance_active_label(
        &self,
        label: &str,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                STABLE_BALANCE_ACTIVE_LABEL_KEY.to_string(),
                label.to_string(),
            )
            .await
    }

    pub(crate) async fn fetch_stable_balance_active_label(
        &self,
    ) -> Result<Option<String>, StorageError> {
        self.storage
            .get_cached_item(STABLE_BALANCE_ACTIVE_LABEL_KEY.to_string())
            .await
    }

    /// Records that the user turned stable balance off. Stored as an empty
    /// label rather than deleted, so a configured default does not turn it
    /// back on at the next start.
    pub(crate) async fn save_stable_balance_deactivated(&self) -> Result<(), StorageError> {
        self.save_stable_balance_active_label("").await
    }

    /// Records a Lightning send whose preimage swap is about to be committed
    /// with the operators. Written before that commit so a send interrupted
    /// before the SSP is asked to pay can still be resumed: the invoice is the
    /// one thing neither the operators nor the SSP can tell us afterwards.
    pub(crate) async fn save_pending_lightning_sends(
        &self,
        pending: &[super::sdk::PendingLightningSend],
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                PENDING_LIGHTNING_SENDS_KEY.to_string(),
                serde_json::to_string(pending)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_pending_lightning_sends(
        &self,
    ) -> Result<Vec<super::sdk::PendingLightningSend>, StorageError> {
        let value = self
            .storage
            .get_cached_item(PENDING_LIGHTNING_SENDS_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(serde_json::from_str(&value)?),
            None => Ok(Vec::new()),
        }
    }

    pub(crate) async fn save_pending_conversions(
        &self,
        pending: &super::stable_balance::PendingQueue,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                PENDING_CONVERSIONS_KEY.to_string(),
                serde_json::to_string(pending)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_pending_conversions(
        &self,
    ) -> Result<Option<super::stable_balance::PendingQueue>, StorageError> {
        let value = self
            .storage
            .get_cached_item(PENDING_CONVERSIONS_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn delete_pending_conversions(&self) -> Result<(), StorageError> {
        self.storage
            .delete_cached_item(PENDING_CONVERSIONS_KEY.to_string())
            .await
    }

    pub(crate) async fn save_conversion_backoff(
        &self,
        backoff: &super::stable_balance::ConversionBackoff,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                CONVERSION_BACKOFF_KEY.to_string(),
                serde_json::to_string(backoff)?,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_conversion_backoff(
        &self,
    ) -> Result<Option<super::stable_balance::ConversionBackoff>, StorageError> {
        let value = self
            .storage
            .get_cached_item(CONVERSION_BACKOFF_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(Some(serde_json::from_str(&value)?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn delete_conversion_backoff(&self) -> Result<(), StorageError> {
        self.storage
            .delete_cached_item(CONVERSION_BACKOFF_KEY.to_string())
            .await
    }

    pub(crate) async fn save_lnurl_metadata_updated_after(
        &self,
        offset: i64,
    ) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(
                LNURL_METADATA_UPDATED_AFTER_KEY.to_string(),
                offset.to_string(),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_lnurl_metadata_updated_after(&self) -> Result<i64, StorageError> {
        let value = self
            .storage
            .get_cached_item(LNURL_METADATA_UPDATED_AFTER_KEY.to_string())
            .await?;
        match value {
            Some(value) => Ok(value.parse().map_err(|_| {
                StorageError::Serialization("invalid lnurl_metadata_updated_after".to_string())
            })?),
            None => Ok(0),
        }
    }

    pub(crate) async fn get_last_sync_time(&self) -> Result<Option<u64>, StorageError> {
        let value = self
            .storage
            .get_cached_item(LAST_SYNC_TIME_KEY.to_string())
            .await?;
        match value {
            Some(v) => Ok(Some(v.parse().map_err(|_| {
                StorageError::Serialization("invalid last_sync_time".to_string())
            })?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn set_last_sync_time(&self, time: u64) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(LAST_SYNC_TIME_KEY.to_string(), time.to_string())
            .await
    }

    pub(crate) async fn get_last_synced_at(&self) -> Result<Option<u64>, StorageError> {
        let value = self
            .storage
            .get_cached_item(LAST_SYNCED_AT_KEY.to_string())
            .await?;
        match value {
            Some(v) => Ok(Some(v.parse().map_err(|_| {
                StorageError::Serialization("invalid last_synced_at".to_string())
            })?)),
            None => Ok(None),
        }
    }

    pub(crate) async fn set_last_synced_at(&self, time: u64) -> Result<(), StorageError> {
        self.storage
            .set_cached_item(LAST_SYNCED_AT_KEY.to_string(), time.to_string())
            .await
    }
}

/// Outcome of the Flashnet rewards delegation.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CachedRewardsDelegation {
    /// Delegation is checked and settled.
    Done,
    /// No attempt before this unix time.
    RetryAfter(u64),
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct CachedAccountInfo {
    pub(crate) balance_sats: u64,
    #[serde(default)]
    pub(crate) token_balances: HashMap<String, TokenBalance>,
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct CachedSyncInfo {
    pub(crate) offset: u64,
    pub(crate) last_synced_final_token_payment_id: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct CachedTx {
    pub(crate) raw_tx: String,
}

#[cfg(feature = "test-utils")]
#[allow(
    clippy::expect_used,
    clippy::get_unwrap,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "the shared storage test suite: a panic is a failed test"
)]
pub mod tests;
