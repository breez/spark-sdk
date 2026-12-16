use crate::SdkError;

/// Error type for conversion operations
#[derive(Debug, thiserror::Error)]
pub enum ConversionError {
    #[error("Conversion failed: {0}")]
    ConversionFailed(String),
    /// The funds were sent but the order has not settled. It settles in the
    /// background, so this is not a failure.
    #[error("Conversion pending: {0}")]
    Pending(String),
    #[error("Validation failed: {0}")]
    ValidationFailed(String),
    #[error("Refund failed: {0}")]
    RefundFailed(String),
    #[error("SDK error: {0}")]
    Sdk(#[from] SdkError),
    #[error("Storage error: {0}")]
    Storage(#[from] crate::persist::StorageError),
    #[error("Wallet error: {0}")]
    Wallet(#[from] spark_wallet::SparkWalletError),
}

impl ConversionError {
    /// Whether the conversion is still settling rather than failed.
    pub fn is_pending(&self) -> bool {
        matches!(self, ConversionError::Pending(_))
    }
}
