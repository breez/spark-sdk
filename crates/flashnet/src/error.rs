use thiserror::Error;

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

    #[error("Wallet: {0}")]
    Wallet(#[from] spark_wallet::SparkWalletError),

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

impl From<platform_utils::HttpError> for FlashnetError {
    fn from(err: platform_utils::HttpError) -> Self {
        Self::Network {
            code: err.status(),
            reason: err.to_string(),
        }
    }
}
