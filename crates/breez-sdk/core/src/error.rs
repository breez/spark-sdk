use crate::{
    lnurl::LnurlServerError,
    persist::{self},
};
use bitcoin::consensus::encode::FromHexError;
use breez_sdk_common::error::ServiceConnectivityError;
use platform_utils::time::SystemTimeError;
use serde::{Deserialize, Serialize};
use spark_wallet::SparkWalletError;
use std::{convert::Infallible, num::TryFromIntError};
use thiserror::Error;
use tracing_subscriber::util::TryInitError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TokenAllowanceErrorReason {
    NotEnabled,
    NotFound,
    Revoked,
    Expired,
    NotSpendable,
    OverPerPaymentLimit,
    OverTotalLimit,
    RecipientNotAllowed,
    PayerInsufficientFunds,
    AlreadyActive,
    QuotaExceeded,
    PreparedPullStale,
}

impl std::fmt::Display for TokenAllowanceErrorReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = match self {
            Self::NotEnabled => "token allowances are not enabled on this network",
            Self::NotFound => "no token allowance from this payer for this token",
            Self::Revoked => "the token allowance was revoked",
            Self::Expired => "the token allowance has expired",
            Self::NotSpendable => "the token allowance was revoked or expired during the pull",
            Self::OverPerPaymentLimit => "the amount exceeds the per-payment limit",
            Self::OverTotalLimit => "the amount exceeds the remaining total limit",
            Self::RecipientNotAllowed => "a receiver is not on the allowance's recipient list",
            Self::PayerInsufficientFunds => "the payer's balance can't cover the pull",
            Self::AlreadyActive => "an active allowance already exists for this spender and token",
            Self::QuotaExceeded => "the owner has too many active allowances",
            Self::PreparedPullStale => "the operators never accepted this pull; prepare a new one",
        };
        f.write_str(text)
    }
}

impl From<spark_wallet::TokenAllowanceFailure> for TokenAllowanceErrorReason {
    fn from(failure: spark_wallet::TokenAllowanceFailure) -> Self {
        use spark_wallet::TokenAllowanceFailure as F;
        match failure {
            F::NotEnabled => Self::NotEnabled,
            F::NotFound => Self::NotFound,
            F::Revoked => Self::Revoked,
            F::Expired => Self::Expired,
            F::NotSpendable => Self::NotSpendable,
            F::OverPerPaymentLimit => Self::OverPerPaymentLimit,
            F::OverTotalLimit => Self::OverTotalLimit,
            F::RecipientNotAllowed => Self::RecipientNotAllowed,
            F::PayerInsufficientFunds => Self::PayerInsufficientFunds,
            F::AlreadyActive => Self::AlreadyActive,
            F::QuotaExceeded => Self::QuotaExceeded,
            F::PreparedPullStale => Self::PreparedPullStale,
        }
    }
}

/// Error type for the `BreezSdk`
#[derive(Debug, Error, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum SdkError {
    #[error("SparkSdkError: {0}")]
    SparkError(String),

    #[error("Insufficient funds{}", .token_identifier.as_deref().map(|t| format!(" for token {t}")).unwrap_or_default())]
    InsufficientFunds {
        /// The token that cannot cover the payment. Unset when the shortfall is
        /// in sats or when no single token can be named.
        token_identifier: Option<String>,
    },

    #[error("Invalid UUID: {0}")]
    InvalidUuid(String),

    /// Invalid input error
    #[error("Invalid input: {0}")]
    InvalidInput(String),

    /// A token conversion's amount is outside what the conversion provider
    /// accepts, or the balance it converts from is below the minimum.
    ///
    /// The message starts with "Conversion amount is below the minimum" or
    /// "Conversion amount is above the maximum", for bindings that only see
    /// the text.
    #[error(
        "Conversion amount is {}: {reason}",
        if *too_small { "below the minimum" } else { "above the maximum" }
    )]
    ConversionAmountOutOfRange {
        reason: String,
        /// `true` for an amount below the minimum, `false` for one above the
        /// maximum.
        too_small: bool,
        /// The bound, in the base units of the asset converted from, when the
        /// SDK knows it.
        bound_amount: Option<u128>,
        /// Guide section explaining conversion limits.
        docs_url: String,
    },

    /// A cross-chain provider rejected the amount as outside what it accepts
    /// for the route.
    ///
    /// The bound fields carry what the route publishes in the direction that
    /// failed, in whichever denominations the provider publishes. A route can
    /// enforce a tighter bound than it publishes, so an amount inside the
    /// published one can still land here.
    ///
    /// The message is the provider's own rejection text with the published
    /// bound appended, so it already names the direction.
    #[error("{reason}{}", render_bound(*too_small, *bound_amount, *bound_usd_cents))]
    CrossChainAmountOutOfRange {
        reason: String,
        /// `true` for a rejection below the minimum, `false` for one above the
        /// maximum or beyond available liquidity.
        too_small: bool,
        /// The published bound in the base units of the asset paid in: the
        /// Spark-side asset on a send, the external asset on a receive.
        bound_amount: Option<u128>,
        /// The published bound as an order value in USD cents.
        bound_usd_cents: Option<u64>,
        /// Guide section explaining amount limits.
        docs_url: String,
    },

    /// A cross-chain provider won't serve the route, for now or at all.
    ///
    /// The message leads with a fixed phrase for each case, for bindings that
    /// only see the text, followed by the provider's own reason.
    #[error("{}: {reason}", if *temporary { "Cross-chain route temporarily unavailable" } else { "Cross-chain route not supported" })]
    CrossChainRouteUnavailable {
        reason: String,
        /// `true` when the provider expects the route back shortly, so the
        /// same request can succeed later. Otherwise try another route.
        temporary: bool,
        /// Guide section explaining unavailable routes.
        docs_url: String,
    },

    /// Cross-chain payments are not enabled on this SDK instance.
    #[error("Cross-chain payments are disabled: set the cross-chain config to enable them")]
    CrossChainDisabled {
        /// Guide section explaining how to enable cross-chain payments.
        docs_url: String,
    },

    /// Network error
    #[error("Network error: {0}")]
    NetworkError(String),

    /// Storage error
    #[error("Storage error: {0}")]
    StorageError(String),

    #[error("Chain service error: {0}")]
    ChainServiceError(String),

    #[error(
        "Max deposit claim fee exceeded for utxo: {tx}:{vout} with max fee: {} and required fee: {required_fee_sats} sats",
        .max_fee_sats.map_or_else(|| "none".to_string(), |sats| format!("{sats} sats"))
    )]
    MaxDepositClaimFeeExceeded {
        tx: String,
        vout: u32,
        /// The most the claim was allowed to cost, in sats. Unset when no max fee
        /// was set.
        max_fee_sats: Option<u64>,
        required_fee_sats: u64,
        /// Guide section explaining how to claim at a higher fee.
        docs_url: String,
    },

    #[error("Missing utxo: {tx}:{vout}")]
    MissingUtxo { tx: String, vout: u32 },

    /// The deposit is worth too little to claim: after the claim fee, what would
    /// be credited is below the dust limit. A drop in on-chain fees can make it
    /// claimable.
    #[error("Deposit too small to claim: {tx}:{vout}")]
    DepositTooSmall {
        tx: String,
        vout: u32,
        /// Guide section explaining when the deposit becomes claimable.
        docs_url: String,
    },

    /// Another claim on this deposit is already running.
    #[error("Deposit claim already in progress: {tx}:{vout}")]
    DepositClaimInProgress {
        tx: String,
        vout: u32,
        /// Guide section explaining why this needs no action.
        docs_url: String,
    },

    /// A refund for this deposit is already on the network, and the requested
    /// replacement does not pay enough to displace it.
    #[error(
        "A refund is already pending at {pending_fee_sats} sats: a replacement must pay at least {required_fee_sats} sats"
    )]
    RefundReplacementFeeTooLow {
        pending_fee_sats: u64,
        required_fee_sats: u64,
        /// Guide section explaining refund replacement.
        docs_url: String,
    },

    #[error("Lnurl error: {0}")]
    LnurlError(String),

    #[error("Signer error: {0}")]
    Signer(String),

    /// `optimize_leaves` was called while another optimization run (auto or
    /// manual) was already in flight.
    #[error("Optimization is already in progress")]
    OptimizationAlreadyRunning,

    /// `optimize_leaves` was preempted by the SDK to free leaves for a
    /// higher-priority operation (typically a payment).
    #[error("Optimization was cancelled by the SDK to free leaves")]
    OptimizationCancelled,

    /// The provided CPFP funding is too low to cover the exit's on-chain fees.
    #[error("Insufficient CPFP funding: need at least {required_sats} sats")]
    InsufficientCpfpFunds {
        required_sats: u64,
        /// Guide section explaining how to fund the exit.
        docs_url: String,
    },

    /// A token allowance operation failed for the given reason, explained in the details.
    #[error("Token allowance error ({reason:?}): {details}")]
    TokenAllowance {
        reason: TokenAllowanceErrorReason,
        details: String,
        /// Guide section explaining token allowance refusals.
        docs_url: String,
    },

    #[error("Error: {0}")]
    Generic(String),
}

/// Sections of the guide's errors page that errors link to through their
/// `docs_url` field. Each section's id is the variant name in kebab-case.
mod docs_url {
    /// Builds the link to a section of the guide's errors page. Released SDKs
    /// keep linking to these sections, so their ids must not change.
    macro_rules! errors_page {
        ($section:literal) => {
            concat!("https://docs.breez.technology/guide/errors.html#", $section)
        };
    }

    pub(super) const CONVERSION_AMOUNT_OUT_OF_RANGE: &str =
        errors_page!("conversion-amount-out-of-range");
    pub(super) const CROSS_CHAIN_AMOUNT_OUT_OF_RANGE: &str =
        errors_page!("cross-chain-amount-out-of-range");
    pub(super) const CROSS_CHAIN_ROUTE_UNAVAILABLE: &str =
        errors_page!("cross-chain-route-unavailable");
    pub(super) const CROSS_CHAIN_DISABLED: &str = errors_page!("cross-chain-disabled");
    pub(super) const MAX_DEPOSIT_CLAIM_FEE_EXCEEDED: &str =
        errors_page!("max-deposit-claim-fee-exceeded");
    pub(super) const DEPOSIT_TOO_SMALL: &str = errors_page!("deposit-too-small");
    pub(super) const DEPOSIT_CLAIM_IN_PROGRESS: &str = errors_page!("deposit-claim-in-progress");
    pub(super) const REFUND_REPLACEMENT_FEE_TOO_LOW: &str =
        errors_page!("refund-replacement-fee-too-low");
    pub(super) const INSUFFICIENT_CPFP_FUNDS: &str = errors_page!("insufficient-cpfp-funds");
    pub(super) const TOKEN_ALLOWANCE: &str = errors_page!("token-allowance");

    #[cfg(test)]
    #[cfg(not(target_family = "wasm"))]
    pub(super) const SECTION_PREFIX: &str = errors_page!("");
}

impl SdkError {
    pub(crate) fn conversion_amount_out_of_range(
        reason: String,
        too_small: bool,
        bound_amount: Option<u128>,
    ) -> Self {
        Self::ConversionAmountOutOfRange {
            reason,
            too_small,
            bound_amount,
            docs_url: docs_url::CONVERSION_AMOUNT_OUT_OF_RANGE.to_string(),
        }
    }

    pub(crate) fn cross_chain_amount_out_of_range(
        reason: String,
        too_small: bool,
        bound_amount: Option<u128>,
        bound_usd_cents: Option<u64>,
    ) -> Self {
        Self::CrossChainAmountOutOfRange {
            reason,
            too_small,
            bound_amount,
            bound_usd_cents,
            docs_url: docs_url::CROSS_CHAIN_AMOUNT_OUT_OF_RANGE.to_string(),
        }
    }

    pub(crate) fn cross_chain_route_unavailable(reason: String, temporary: bool) -> Self {
        Self::CrossChainRouteUnavailable {
            reason,
            temporary,
            docs_url: docs_url::CROSS_CHAIN_ROUTE_UNAVAILABLE.to_string(),
        }
    }

    pub(crate) fn cross_chain_disabled() -> Self {
        Self::CrossChainDisabled {
            docs_url: docs_url::CROSS_CHAIN_DISABLED.to_string(),
        }
    }

    pub(crate) fn max_deposit_claim_fee_exceeded(
        tx: String,
        vout: u32,
        max_fee_sats: Option<u64>,
        required_fee_sats: u64,
    ) -> Self {
        Self::MaxDepositClaimFeeExceeded {
            tx,
            vout,
            max_fee_sats,
            required_fee_sats,
            docs_url: docs_url::MAX_DEPOSIT_CLAIM_FEE_EXCEEDED.to_string(),
        }
    }

    pub(crate) fn deposit_too_small(tx: String, vout: u32) -> Self {
        Self::DepositTooSmall {
            tx,
            vout,
            docs_url: docs_url::DEPOSIT_TOO_SMALL.to_string(),
        }
    }

    pub(crate) fn deposit_claim_in_progress(tx: String, vout: u32) -> Self {
        Self::DepositClaimInProgress {
            tx,
            vout,
            docs_url: docs_url::DEPOSIT_CLAIM_IN_PROGRESS.to_string(),
        }
    }

    pub(crate) fn refund_replacement_fee_too_low(
        pending_fee_sats: u64,
        required_fee_sats: u64,
    ) -> Self {
        Self::RefundReplacementFeeTooLow {
            pending_fee_sats,
            required_fee_sats,
            docs_url: docs_url::REFUND_REPLACEMENT_FEE_TOO_LOW.to_string(),
        }
    }

    pub(crate) fn insufficient_cpfp_funds(required_sats: u64) -> Self {
        Self::InsufficientCpfpFunds {
            required_sats,
            docs_url: docs_url::INSUFFICIENT_CPFP_FUNDS.to_string(),
        }
    }

    pub(crate) fn token_allowance(reason: TokenAllowanceErrorReason, details: String) -> Self {
        Self::TokenAllowance {
            reason,
            details,
            docs_url: docs_url::TOKEN_ALLOWANCE.to_string(),
        }
    }

    /// Link to the guide page that explains this error, when it has one.
    pub fn docs_url(&self) -> Option<&str> {
        match self {
            Self::ConversionAmountOutOfRange { docs_url, .. }
            | Self::CrossChainAmountOutOfRange { docs_url, .. }
            | Self::CrossChainRouteUnavailable { docs_url, .. }
            | Self::CrossChainDisabled { docs_url }
            | Self::MaxDepositClaimFeeExceeded { docs_url, .. }
            | Self::DepositTooSmall { docs_url, .. }
            | Self::DepositClaimInProgress { docs_url, .. }
            | Self::RefundReplacementFeeTooLow { docs_url, .. }
            | Self::InsufficientCpfpFunds { docs_url, .. }
            | Self::TokenAllowance { docs_url, .. } => Some(docs_url),
            _ => None,
        }
    }
}

impl From<crate::chain::ChainServiceError> for SdkError {
    fn from(e: crate::chain::ChainServiceError) -> Self {
        SdkError::ChainServiceError(e.to_string())
    }
}

impl From<breez_sdk_common::lnurl::error::LnurlError> for SdkError {
    fn from(e: breez_sdk_common::lnurl::error::LnurlError) -> Self {
        SdkError::LnurlError(e.to_string())
    }
}

impl From<breez_sdk_common::input::ParseError> for SdkError {
    fn from(e: breez_sdk_common::input::ParseError) -> Self {
        SdkError::InvalidInput(e.to_string())
    }
}

impl From<bitcoin::address::ParseError> for SdkError {
    fn from(e: bitcoin::address::ParseError) -> Self {
        SdkError::InvalidInput(e.to_string())
    }
}

impl From<flashnet::FlashnetError> for SdkError {
    fn from(e: flashnet::FlashnetError) -> Self {
        match e {
            flashnet::FlashnetError::AmountOutOfRange { reason, too_small } => {
                SdkError::cross_chain_amount_out_of_range(reason, too_small, None, None)
            }
            flashnet::FlashnetError::RouteUnavailable { reason, temporary } => {
                SdkError::cross_chain_route_unavailable(reason, temporary)
            }
            flashnet::FlashnetError::Network { reason, code } => {
                let code = match code {
                    Some(c) => format!(" (code: {c})"),
                    None => String::new(),
                };
                SdkError::NetworkError(format!("{reason}{code}"))
            }
            flashnet::FlashnetError::InvalidRequest { reason, code }
            | flashnet::FlashnetError::AffiliateRejected { reason, code, .. } => {
                SdkError::NetworkError(format!("{reason} (code: {code})"))
            }
            flashnet::FlashnetError::RequestInProgress { reason } => {
                SdkError::NetworkError(format!("{reason} (code: 409)"))
            }
            flashnet::FlashnetError::Wallet(SparkWalletError::InsufficientFunds {
                token_identifier,
            }) => SdkError::InsufficientFunds { token_identifier },
            _ => SdkError::Generic(e.to_string()),
        }
    }
}

impl From<crate::token_conversion::ConversionError> for SdkError {
    fn from(e: crate::token_conversion::ConversionError) -> Self {
        use crate::token_conversion::ConversionError;
        match e {
            ConversionError::ConversionFailed(msg)
            | ConversionError::ValidationFailed(msg)
            | ConversionError::RefundFailed(msg) => SdkError::Generic(msg),
            e @ ConversionError::Pending(_) => SdkError::Generic(e.to_string()),
            ConversionError::Sdk(e) => e,
            ConversionError::Storage(e) => SdkError::StorageError(e.to_string()),
            ConversionError::Wallet(e) => SdkError::SparkError(e.to_string()),
        }
    }
}

impl From<persist::StorageError> for SdkError {
    fn from(e: persist::StorageError) -> Self {
        match e {
            persist::StorageError::NotFound => SdkError::InvalidInput("Not found".to_string()),
            _ => SdkError::StorageError(e.to_string()),
        }
    }
}

impl From<Infallible> for SdkError {
    fn from(value: Infallible) -> Self {
        SdkError::Generic(value.to_string())
    }
}

impl From<String> for SdkError {
    fn from(s: String) -> Self {
        Self::Generic(s)
    }
}

impl From<&str> for SdkError {
    fn from(s: &str) -> Self {
        Self::Generic(s.to_string())
    }
}

impl From<SystemTimeError> for SdkError {
    fn from(e: SystemTimeError) -> Self {
        SdkError::Generic(e.to_string())
    }
}

impl From<TryFromIntError> for SdkError {
    fn from(e: TryFromIntError) -> Self {
        SdkError::Generic(e.to_string())
    }
}

impl From<serde_json::Error> for SdkError {
    fn from(e: serde_json::Error) -> Self {
        SdkError::Generic(e.to_string())
    }
}

impl From<SparkWalletError> for crate::SyncError {
    fn from(e: SparkWalletError) -> Self {
        let message = e.to_string();
        if e.is_operator_unavailable() || e.is_service_provider_unavailable() {
            Self::Network { message }
        } else {
            Self::Generic { message }
        }
    }
}

impl From<SparkWalletError> for SdkError {
    fn from(e: SparkWalletError) -> Self {
        match e {
            SparkWalletError::InsufficientFunds { token_identifier } => {
                SdkError::InsufficientFunds { token_identifier }
            }
            SparkWalletError::ServiceError(spark_wallet::ServiceError::InvalidInput(msg)) => {
                SdkError::InvalidInput(msg)
            }
            SparkWalletError::SilentPaymentAddressNotSupported(_) => {
                SdkError::InvalidInput(e.to_string())
            }
            SparkWalletError::ServiceError(
                spark_wallet::ServiceError::InsufficientCpfpBudget { required_sat },
            ) => SdkError::insufficient_cpfp_funds(required_sat),
            SparkWalletError::ServiceError(spark_wallet::ServiceError::TokenAllowance {
                failure,
                message,
            }) => SdkError::token_allowance(failure.into(), message),
            _ if e.is_operator_unavailable() || e.is_service_provider_unavailable() => {
                SdkError::NetworkError(e.to_string())
            }
            _ => SdkError::SparkError(e.to_string()),
        }
    }
}

impl From<spark_wallet::OptimizationError> for SdkError {
    fn from(e: spark_wallet::OptimizationError) -> Self {
        match e {
            spark_wallet::OptimizationError::AlreadyRunning => SdkError::OptimizationAlreadyRunning,
            spark_wallet::OptimizationError::Cancelled => SdkError::OptimizationCancelled,
            spark_wallet::OptimizationError::Tree(inner) => SdkError::SparkError(inner.to_string()),
        }
    }
}

impl From<FromHexError> for SdkError {
    fn from(e: FromHexError) -> Self {
        SdkError::Generic(e.to_string())
    }
}

impl From<uuid::Error> for SdkError {
    fn from(e: uuid::Error) -> Self {
        SdkError::InvalidUuid(e.to_string())
    }
}

impl From<ServiceConnectivityError> for SdkError {
    fn from(value: ServiceConnectivityError) -> Self {
        SdkError::NetworkError(value.to_string())
    }
}

impl From<LnurlServerError> for SdkError {
    fn from(value: LnurlServerError) -> Self {
        match value {
            LnurlServerError::InvalidApiKey => {
                SdkError::InvalidInput("Invalid api key".to_string())
            }
            LnurlServerError::Network {
                statuscode,
                message,
            } => SdkError::NetworkError(format!(
                "network request failed with status {statuscode}: {}",
                message.unwrap_or(String::new())
            )),
            LnurlServerError::RequestFailure(e) => SdkError::NetworkError(e),
            LnurlServerError::SigningError(e) => {
                SdkError::Generic(format!("Failed to sign message: {e}"))
            }
        }
    }
}

impl From<TryInitError> for SdkError {
    fn from(_value: TryInitError) -> Self {
        SdkError::Generic("Another global tracing subscriber is already installed".to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Error, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum DepositClaimError {
    #[error(
        "Max deposit claim fee exceeded for utxo: {tx}:{vout} with max fee: {} and required fee: {required_fee_sats} sats",
        .max_fee_sats.map_or_else(|| "none".to_string(), |sats| format!("{sats} sats"))
    )]
    MaxDepositClaimFeeExceeded {
        tx: String,
        vout: u32,
        /// The most the claim was allowed to cost, in sats. Unset when no max fee
        /// was set.
        max_fee_sats: Option<u64>,
        required_fee_sats: u64,
    },

    #[error("Missing utxo: {tx}:{vout}")]
    MissingUtxo { tx: String, vout: u32 },

    /// The deposit is worth too little to claim: after the claim fee, what would
    /// be credited is below the dust limit. A drop in on-chain fees can make it
    /// claimable.
    #[error("Deposit too small to claim: {tx}:{vout}")]
    DepositTooSmall { tx: String, vout: u32 },

    #[error("Generic error: {message}")]
    Generic { message: String },
}

impl From<SdkError> for DepositClaimError {
    fn from(value: SdkError) -> Self {
        match value {
            SdkError::MaxDepositClaimFeeExceeded {
                tx,
                vout,
                max_fee_sats,
                required_fee_sats,
                ..
            } => DepositClaimError::MaxDepositClaimFeeExceeded {
                tx,
                vout,
                max_fee_sats,
                required_fee_sats,
            },
            SdkError::MissingUtxo { tx, vout } => DepositClaimError::MissingUtxo { tx, vout },
            SdkError::DepositTooSmall { tx, vout, .. } => {
                DepositClaimError::DepositTooSmall { tx, vout }
            }
            SdkError::Generic(e) => DepositClaimError::Generic { message: e },
            _ => DepositClaimError::Generic {
                message: value.to_string(),
            },
        }
    }
}

/// Why a cooperative recovery was not produced.
#[derive(Debug, Clone, Serialize, Deserialize, Error, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CooperativeRecoveryError {
    /// A recovery of this output is already on the network, and this one pays
    /// too little to replace it.
    #[error(
        "A recovery of this output is already on the network: replacing it takes at least {required_fee_sats} sats or {required_fee_rate_sat_per_vbyte} sats/vbyte"
    )]
    ReplacementFeeTooLow {
        required_fee_sats: u64,
        required_fee_rate_sat_per_vbyte: u64,
    },

    /// The operators could not be reached, or were too busy to answer.
    #[error("Operators unavailable: {message}")]
    OperatorsUnavailable { message: String },

    /// Any other reason, such as the operators refusing to co-sign.
    #[error("Generic error: {message}")]
    Generic { message: String },
}

/// Error type for signer operations
#[derive(Debug, Error, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Error))]
pub enum SignerError {
    #[error("Key derivation error: {0}")]
    KeyDerivation(String),

    #[error("Signing error: {0}")]
    Signing(String),

    #[error("Encryption error: {0}")]
    Encryption(String),

    #[error("Decryption error: {0}")]
    Decryption(String),

    #[error("Encryption unavailable: {0}")]
    EncryptionUnavailable(String),

    #[error("FROST error: {0}")]
    Frost(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Generic signer error: {0}")]
    Generic(String),
}

impl From<String> for SignerError {
    fn from(s: String) -> Self {
        SignerError::Generic(s)
    }
}

impl From<&str> for SignerError {
    fn from(s: &str) -> Self {
        SignerError::Generic(s.to_string())
    }
}

// Maps an exception that an app's implementation of an SDK interface throws
// but doesn't declare. UniFFI uses this conversion when the interface's error
// type has it, and panics otherwise.
#[cfg(feature = "uniffi")]
macro_rules! from_unexpected_callback_error {
    ($($error:ty => $variant:path),* $(,)?) => {
        $(
            impl From<uniffi::UnexpectedUniFFICallbackError> for $error {
                fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
                    $variant(e.reason)
                }
            }
        )*
    };
}

#[cfg(feature = "uniffi")]
from_unexpected_callback_error! {
    SignerError => SignerError::Generic,
    crate::ChainServiceError => crate::ChainServiceError::Generic,
    crate::PaymentObserverError => crate::PaymentObserverError::Generic,
    crate::ServiceConnectivityError => crate::ServiceConnectivityError::Other,
    crate::SessionStoreError => crate::SessionStoreError::Generic,
    crate::StorageError => crate::StorageError::Implementation,
}

#[cfg(all(feature = "uniffi", feature = "passkey"))]
from_unexpected_callback_error! {
    crate::passkey::PrfProviderError => crate::passkey::PrfProviderError::Generic,
}

/// Renders the bound an amount rejection ran into, for the error message.
/// Empty when the provider publishes nothing in that direction.
///
/// Both denominations are named when both are published: which one the provider
/// applied is not reported, and they are not interconvertible without a rate.
/// The bound is the published one, which a route can enforce more tightly than,
/// so the wording says "published" rather than naming it as the limit.
fn render_bound(
    too_small: bool,
    bound_amount: Option<u128>,
    bound_usd_cents: Option<u64>,
) -> String {
    let mut bounds = Vec::new();
    if let Some(amount) = bound_amount {
        bounds.push(format!("{amount} base units"));
    }
    if let Some(cents) = bound_usd_cents {
        bounds.push(format!("{}.{:02} USD", cents / 100, cents % 100));
    }
    if bounds.is_empty() {
        return String::new();
    }
    let label = if too_small { "minimum" } else { "maximum" };
    format!(" (published {label}: {})", bounds.join(" or "))
}

#[cfg(test)]
mod render_bound_tests {
    use super::*;

    /// The rendered message is the only channel bindings that flatten
    /// `SdkError` to a string have, so the number has to survive into it.
    fn message(
        too_small: bool,
        bound_amount: Option<u128>,
        bound_usd_cents: Option<u64>,
    ) -> String {
        // Orchestra's own wording for each direction.
        let reason = if too_small {
            "Amount too small"
        } else {
            "Amount too large"
        };
        SdkError::cross_chain_amount_out_of_range(
            reason.to_string(),
            too_small,
            bound_amount,
            bound_usd_cents,
        )
        .to_string()
    }

    #[test]
    fn names_both_denominations_when_both_are_published() {
        assert_eq!(
            message(true, Some(1200), Some(80)),
            "Amount too small (published minimum: 1200 base units or 0.80 USD)"
        );
    }

    #[test]
    fn a_too_large_rejection_reads_as_a_maximum() {
        assert_eq!(
            message(false, None, Some(8_980_000)),
            "Amount too large (published maximum: 89800.00 USD)"
        );
    }

    #[test]
    fn says_nothing_when_the_provider_publishes_no_bound() {
        assert_eq!(message(true, None, None), "Amount too small");
    }

    #[test]
    fn pads_a_sub_dollar_bound_to_two_decimals() {
        assert!(message(true, None, Some(5)).ends_with("(published minimum: 0.05 USD)"));
    }
}

#[cfg(test)]
mod route_unavailable_tests {
    use super::*;

    fn from_provider(temporary: bool, reason: &str) -> SdkError {
        flashnet::FlashnetError::RouteUnavailable {
            reason: reason.to_string(),
            temporary,
        }
        .into()
    }

    #[test]
    fn keeps_whether_a_retry_can_succeed() {
        assert!(matches!(
            from_provider(true, "busy"),
            SdkError::CrossChainRouteUnavailable {
                temporary: true,
                ..
            }
        ));
    }

    #[test]
    fn the_message_names_the_case_before_the_provider_reason() {
        assert_eq!(
            from_provider(
                true,
                "This route is temporarily unavailable. Please try again later."
            )
            .to_string(),
            "Cross-chain route temporarily unavailable: This route is temporarily unavailable. \
             Please try again later."
        );
        assert_eq!(
            from_provider(false, "Unsupported route").to_string(),
            "Cross-chain route not supported: Unsupported route"
        );
    }
}

#[cfg(test)]
mod invalid_request_tests {
    use super::*;

    #[test]
    fn reads_the_same_as_a_plain_provider_error() {
        let invalid: SdkError = flashnet::FlashnetError::InvalidRequest {
            reason: "Unknown affiliateId: breez_ff".to_string(),
            code: 400,
        }
        .into();
        let plain: SdkError = flashnet::FlashnetError::Network {
            reason: "Unknown affiliateId: breez_ff".to_string(),
            code: Some(400),
        }
        .into();
        assert!(matches!(invalid, SdkError::NetworkError(_)));
        assert_eq!(invalid.to_string(), plain.to_string());
    }

    #[test]
    fn an_affiliate_rejection_reads_the_same_as_a_plain_provider_error() {
        let rejected: SdkError = flashnet::FlashnetError::AffiliateRejected {
            reason: "Affiliate is disabled".to_string(),
            code: 400,
        }
        .into();
        let plain: SdkError = flashnet::FlashnetError::Network {
            reason: "Affiliate is disabled".to_string(),
            code: Some(400),
        }
        .into();
        assert!(matches!(rejected, SdkError::NetworkError(_)));
        assert_eq!(rejected.to_string(), plain.to_string());
    }

    #[test]
    fn a_request_in_progress_reads_the_same_as_a_plain_conflict() {
        let in_progress: SdkError = flashnet::FlashnetError::RequestInProgress {
            reason: "Request in progress".to_string(),
        }
        .into();
        let plain: SdkError = flashnet::FlashnetError::Network {
            reason: "Request in progress".to_string(),
            code: Some(409),
        }
        .into();
        assert!(matches!(in_progress, SdkError::NetworkError(_)));
        assert_eq!(in_progress.to_string(), plain.to_string());
    }
}

#[cfg(test)]
mod token_allowance_error_tests {
    use spark_wallet::{ServiceError, SparkWalletError, TokenAllowanceFailure};

    use super::{SdkError, TokenAllowanceErrorReason};

    #[test]
    fn maps_allowance_refusals_to_reasons() {
        let error = SdkError::from(SparkWalletError::ServiceError(
            ServiceError::TokenAllowance {
                failure: TokenAllowanceFailure::OverTotalLimit,
                message: "metered amount exceeds the allowance remaining budget".to_string(),
            },
        ));
        assert!(matches!(
            &error,
            SdkError::TokenAllowance {
                reason: TokenAllowanceErrorReason::OverTotalLimit,
                details,
                ..
            } if details == "metered amount exceeds the allowance remaining budget"
        ));
        assert_eq!(
            error.to_string(),
            "Token allowance error (OverTotalLimit): metered amount exceeds the allowance remaining \
             budget"
        );
    }
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod docs_url_tests {
    use super::*;

    fn errors_page() -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../docs/breez-sdk/src/guide/errors.md");
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
    }

    fn has_section(page: &str, id: &str) -> bool {
        page.contains(&format!("id=\"{id}\""))
    }

    /// `CrossChainDisabled` to `cross-chain-disabled`.
    fn kebab_case(name: &str) -> String {
        let mut id = String::new();
        for c in name.chars() {
            if c.is_ascii_uppercase() && !id.is_empty() {
                id.push('-');
            }
            id.push(c.to_ascii_lowercase());
        }
        id
    }

    /// This file's `SdkError` definition.
    fn sdk_error_source() -> &'static str {
        let source = include_str!("error.rs");
        let start = source
            .find("pub enum SdkError {")
            .expect("SdkError definition");
        let body = &source[start..];
        &body[..body.find("\n}\n").expect("end of SdkError")]
    }

    fn sdk_error_variants() -> Vec<String> {
        sdk_error_source()
            .lines()
            .filter_map(|line| {
                let name = line.strip_prefix("    ")?;
                let name: String = name
                    .chars()
                    .take_while(char::is_ascii_alphanumeric)
                    .collect();
                name.starts_with(|c: char| c.is_ascii_uppercase())
                    .then_some(name)
            })
            .collect()
    }

    /// One of each variant that links to the guide, from its constructor.
    fn linked_errors() -> Vec<SdkError> {
        vec![
            SdkError::conversion_amount_out_of_range(String::new(), true, None),
            SdkError::cross_chain_amount_out_of_range(String::new(), true, None, None),
            SdkError::cross_chain_route_unavailable(String::new(), true),
            SdkError::cross_chain_disabled(),
            SdkError::max_deposit_claim_fee_exceeded(String::new(), 0, None, 0),
            SdkError::deposit_too_small(String::new(), 0),
            SdkError::deposit_claim_in_progress(String::new(), 0),
            SdkError::refund_replacement_fee_too_low(0, 0),
            SdkError::insufficient_cpfp_funds(0),
            SdkError::token_allowance(TokenAllowanceErrorReason::NotFound, String::new()),
        ]
    }

    #[test]
    fn every_linked_variant_points_at_its_own_section_of_the_errors_page() {
        let page = errors_page();
        let errors = linked_errors();
        assert_eq!(
            errors.len(),
            sdk_error_source().matches("docs_url: String,").count(),
            "linked_errors() must list every variant with a docs_url field"
        );
        for err in errors {
            let name: String = format!("{err:?}")
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            let url = err
                .docs_url()
                .unwrap_or_else(|| panic!("{name} has no docs_url"));
            let anchor = url
                .strip_prefix(docs_url::SECTION_PREFIX)
                .unwrap_or_else(|| panic!("{url} is not a section of the errors page"));
            assert_eq!(anchor, kebab_case(&name), "{name} links to another section");
            assert!(
                has_section(&page, anchor),
                "errors.md has no section #{anchor}"
            );
        }
    }

    #[test]
    fn every_sdk_error_variant_has_a_section_on_the_errors_page() {
        let page = errors_page();
        let variants = sdk_error_variants();
        assert!(variants.contains(&"CrossChainDisabled".to_string()));
        let missing: Vec<String> = variants
            .iter()
            .map(|v| kebab_case(v))
            .filter(|id| !has_section(&page, id))
            .collect();
        assert!(
            missing.is_empty(),
            "errors.md has no section for: {missing:?}"
        );
    }

    /// The `SdkErrorKind` union the WASM package declares for TypeScript.
    fn wasm_error_kinds() -> Vec<String> {
        let source = include_str!("../../wasm/src/error.rs");
        let start = source
            .find("export type SdkErrorKind =")
            .expect("SdkErrorKind definition");
        let body = &source[start..];
        body[..body.find(';').expect("end of SdkErrorKind")]
            .split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn every_sdk_error_variant_has_a_javascript_kind() {
        let kinds = wasm_error_kinds();
        let expected: Vec<String> = sdk_error_variants()
            .iter()
            .map(|v| {
                let mut chars = v.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_ascii_lowercase().to_string() + chars.as_str()
                })
            })
            .collect();
        assert_eq!(kinds, expected, "SdkErrorKind in wasm/src/error.rs");
    }

    #[test]
    fn messages_leave_the_link_to_docs_url() {
        for err in linked_errors() {
            assert!(!err.to_string().contains("https://"), "{err:?}");
        }
    }
}

#[cfg(test)]
mod spark_wallet_error_tests {
    use spark_wallet::{
        ServiceError, ServiceProviderError, SparkWalletError, TokenOutputServiceError,
        TreeServiceError,
    };

    use super::SdkError;
    use crate::SyncError;

    fn provider(code: Option<u16>) -> SparkWalletError {
        SparkWalletError::SspError(ServiceProviderError::Network {
            reason: "lost".into(),
            code,
        })
    }

    /// A token send reports its shortfall as a service error, any other use of
    /// the token outputs as the token service's own error.
    fn token_shortfalls(token_identifier: Option<&str>) -> [SparkWalletError; 2] {
        let shortfall = || TokenOutputServiceError::InsufficientFunds {
            token_identifier: token_identifier.map(ToString::to_string),
        };
        [ServiceError::from(shortfall()).into(), shortfall().into()]
    }

    #[test]
    fn an_unreachable_service_provider_is_a_network_error() {
        for code in [None, Some(503)] {
            assert!(
                matches!(SdkError::from(provider(code)), SdkError::NetworkError(_)),
                "{code:?}"
            );
            assert!(
                matches!(SyncError::from(provider(code)), SyncError::Network { .. }),
                "{code:?}"
            );
        }
    }

    #[test]
    fn a_refusal_by_the_service_provider_stays_a_spark_error() {
        assert!(matches!(
            SdkError::from(provider(Some(400))),
            SdkError::SparkError(_)
        ));
        assert!(matches!(
            SyncError::from(provider(Some(400))),
            SyncError::Generic { .. }
        ));
    }

    fn sat_shortfalls() -> [SparkWalletError; 3] {
        [
            TreeServiceError::InsufficientFunds.into(),
            ServiceError::InsufficientFunds.into(),
            TreeServiceError::ServiceError(ServiceError::InsufficientFunds).into(),
        ]
    }

    #[test]
    fn a_sat_shortfall_is_insufficient_funds() {
        for error in sat_shortfalls() {
            let shown = error.to_string();
            assert!(
                matches!(
                    SdkError::from(error),
                    SdkError::InsufficientFunds {
                        token_identifier: None
                    }
                ),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_sat_shortfall_on_a_cross_chain_send_is_insufficient_funds() {
        for error in sat_shortfalls() {
            let shown = error.to_string();
            assert!(
                matches!(
                    SdkError::from(flashnet::FlashnetError::from(error)),
                    SdkError::InsufficientFunds {
                        token_identifier: None
                    }
                ),
                "{shown}"
            );
        }
    }

    #[test]
    fn another_wallet_error_on_a_cross_chain_send_stays_generic() {
        let error = flashnet::FlashnetError::from(provider(Some(400)));
        assert!(matches!(SdkError::from(error), SdkError::Generic(_)));
    }

    #[test]
    fn a_token_shortfall_is_insufficient_funds_for_its_token() {
        for error in token_shortfalls(Some("btkn1test")) {
            let sent = SdkError::from(error.clone());
            let sent_cross_chain = SdkError::from(flashnet::FlashnetError::from(error));
            for error in [sent, sent_cross_chain] {
                assert!(
                    matches!(
                        &error,
                        SdkError::InsufficientFunds { token_identifier: Some(token) } if token == "btkn1test"
                    ),
                    "{error:?}"
                );
            }
        }
    }

    /// A package whose outputs are spent or held fails this way, also when it
    /// is published again after it went out.
    #[test]
    fn a_token_error_that_names_no_token_is_not_a_shortfall() {
        let [sent, direct] = token_shortfalls(None).map(SdkError::from);
        assert!(
            matches!(&sent, SdkError::SparkError(message) if message == "Service error: insufficient funds"),
            "{sent:?}"
        );
        assert!(matches!(&direct, SdkError::SparkError(_)), "{direct:?}");
    }
}
