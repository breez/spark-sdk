use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum QuoteError {
    /// The manifest or envelope inputs cannot be hashed into a signable digest.
    #[error("quote not hashable: {0}")]
    NotHashable(String),
    /// The quoted manifest does not describe the payment it was requested for.
    #[error("invalid quoted manifest: {0}")]
    InvalidManifest(String),
    /// A send quote pays part of its fees to the sending wallet itself.
    #[error("the quote pays the sending wallet")]
    PaysSender,
    #[error("invalid quote signature: {0}")]
    InvalidSignature(String),
    /// The quote is past its expiry, so the SSP no longer commits it.
    #[error("quote has expired")]
    Expired,
}

impl QuoteError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::InvalidManifest(message.into())
    }
}

#[cfg(feature = "quotes")]
impl From<spark_primitives::SparkPrimitivesError> for QuoteError {
    fn from(err: spark_primitives::SparkPrimitivesError) -> Self {
        let spark_primitives::SparkPrimitivesError::Spark(message) = err;
        Self::NotHashable(message)
    }
}
