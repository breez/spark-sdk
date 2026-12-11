use spark::signer::SignerError;
use spark_wallet::SessionStoreError;
use thiserror::Error;

use crate::AssetTransfer;

#[derive(Error, Debug, Clone)]
pub enum FlashnetError {
    #[error("{}", network_message(.reason, *.code))]
    Network { reason: String, code: Option<u16> },

    /// The provider rejected the request as malformed.
    #[error("{reason}")]
    InvalidRequest { reason: String, code: u16 },

    /// The provider can't use an affiliate on the request, because it is
    /// unknown or disabled.
    #[error("{reason}")]
    AffiliateRejected { reason: String, code: u16 },

    /// A pool execution failed after the outbound asset transfer was already
    /// made. `outbound_asset_transfer` carries the rich wallet-side object
    /// so the SDK can persist a `Payment` row + `ConversionInfo` for the
    /// stranded transfer without re-fetching it from the operators.
    /// Boxed because [`AssetTransfer`] (a `WalletTransfer` or
    /// `TokenTransaction` payload) is large enough to bloat every
    /// `Result<_, FlashnetError>` if inlined.
    #[error("Execution error: {source}")]
    Execution {
        #[source]
        source: Box<FlashnetError>,
        outbound_asset_transfer: Option<Box<AssetTransfer>>,
    },

    /// The provider rejected the amount as outside what it accepts for the
    /// route. `too_small` separates a rejection below the minimum from one
    /// above the maximum or beyond available liquidity. Orchestra does not
    /// report the bound it applied, so there is no number to carry here.
    #[error("{reason}")]
    AmountOutOfRange { reason: String, too_small: bool },

    /// The provider won't serve the route. `temporary` is set when it expects
    /// the route back shortly, so the same request can succeed later.
    #[error("{reason}")]
    RouteUnavailable { reason: String, temporary: bool },

    /// The provider is still running an earlier request with the same
    /// idempotency key. Retrying with that key returns its result once done.
    #[error("{reason}")]
    RequestInProgress { reason: String },

    #[error("Session: {0}")]
    Session(#[from] SessionStoreError),

    #[error("Signer: {0}")]
    Signer(#[from] SignerError),

    #[error("Wallet: {0}")]
    Wallet(#[from] spark_wallet::SparkWalletError),

    /// Success was claimed but the response carries no usable amount or
    /// outbound transfer id.
    #[error("Invalid swap response: {reason}")]
    InvalidSwapResponse { reason: String },

    /// The delivered amount is below the floor carried in the signed intent.
    #[error("Swap delivered {amount_out}, below the signed minimum {min_amount_out}")]
    SlippageViolation {
        amount_out: u128,
        min_amount_out: u128,
    },

    /// An authentication challenge in a format the client does not recognise.
    /// The identity key applies no domain separation, so the format check is
    /// what keeps a challenge distinct from anything else signed with it.
    #[error("Invalid authentication challenge: {reason}")]
    InvalidChallenge { reason: String },
    /// An accepted swap delivered an asset other than the one signed for.
    #[error("Swap delivered asset {delivered}, expected {expected}")]
    UnexpectedAsset { delivered: String, expected: String },

    #[error("Generic: {0}")]
    Generic(String),
}

/// Falls back to the status code when the provider returns a failure with an
/// empty body, which would otherwise render as an empty message.
fn network_message(reason: &str, code: Option<u16>) -> String {
    if !reason.is_empty() {
        return reason.to_string();
    }
    code.map_or_else(
        || "network error".to_string(),
        |code| format!("HTTP {code}"),
    )
}

impl FlashnetError {
    pub fn execution(
        source: FlashnetError,
        outbound_asset_transfer: Option<AssetTransfer>,
    ) -> Self {
        FlashnetError::Execution {
            source: Box::new(source),
            outbound_asset_transfer: outbound_asset_transfer.map(Box::new),
        }
    }
}

impl From<platform_utils::HttpError> for FlashnetError {
    fn from(err: platform_utils::HttpError) -> Self {
        Self::Network {
            code: err.status(),
            reason: err.to_string(),
        }
    }
}
