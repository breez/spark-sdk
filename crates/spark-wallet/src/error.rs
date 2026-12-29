use spark::{
    operator::rpc::is_temporary_code, services::ServiceError, token::TokenOutputServiceError,
};
use thiserror::Error;

#[derive(Error, Debug, Clone)]
pub enum SparkWalletError {
    #[error("Validation error: {0}")]
    ValidationError(String),

    #[error("Insufficient funds")]
    InsufficientFunds,

    #[error("Invalid network")]
    InvalidNetwork,

    #[error("Invalid address: {0}")]
    InvalidAddress(String),

    #[error("Silent payment addresses are not supported for {0}")]
    SilentPaymentAddressNotSupported(&'static str),

    #[error("Invalid output index")]
    InvalidOutputIndex,

    #[error("Self payment not allowed")]
    SelfPaymentNotAllowed,

    #[error("Leaves not found")]
    LeavesNotFound,

    #[error("Not a deposit output")]
    NotADepositOutput,

    #[error("Signer error: {0}")]
    SignerServiceError(#[from] spark::signer::SignerError),

    #[error("Deposit address used")]
    DepositAddressUsed,

    #[error("Operator RPC error: {0}")]
    OperatorRpcError(Box<spark::operator::rpc::OperatorRpcError>),

    #[error("Operator pool error: {0}")]
    OperatorPoolError(String),

    #[error("Address error: {0}")]
    AddressError(#[from] spark::address::error::AddressError),

    #[error("Tree service error: {0}")]
    TreeServiceError(#[from] spark::tree::TreeServiceError),

    #[error("Token output service error: {0}")]
    TokenOutputServiceError(#[from] spark::token::TokenOutputServiceError),

    #[error("Service error: {0}")]
    ServiceError(#[from] spark::services::ServiceError),

    #[error("SSP error: {0}")]
    SspError(#[from] spark::ssp::ServiceProviderError),

    #[error("Generic error: {0}")]
    Generic(String),
}

impl SparkWalletError {
    /// Whether the service provider refused a static deposit because its credit
    /// after fees would be below the dust limit.
    pub fn is_deposit_below_dust_limit(&self) -> bool {
        use spark::{services::ServiceError, ssp::ServiceProviderError};
        matches!(
            self,
            Self::SspError(ServiceProviderError::DepositBelowDustLimit(_))
                | Self::ServiceError(ServiceError::ServiceProviderError(
                    ServiceProviderError::DepositBelowDustLimit(_)
                ))
        )
    }
}

impl From<spark::operator::rpc::OperatorRpcError> for SparkWalletError {
    fn from(error: spark::operator::rpc::OperatorRpcError) -> Self {
        SparkWalletError::OperatorRpcError(Box::new(error))
    }
}

impl SparkWalletError {
    pub fn is_operator_unavailable(&self) -> bool {
        match self {
            SparkWalletError::OperatorRpcError(error)
            | SparkWalletError::ServiceError(ServiceError::ServiceConnectionError(error))
            | SparkWalletError::TreeServiceError(spark::tree::TreeServiceError::RpcError(error))
            | SparkWalletError::TokenOutputServiceError(
                TokenOutputServiceError::RpcError(error)
                | TokenOutputServiceError::ServiceError(ServiceError::ServiceConnectionError(error)),
            ) => error.is_unavailable(),
            SparkWalletError::ServiceError(ServiceError::RequestError(status)) => {
                is_temporary_code(status.code())
            }
            _ => false,
        }
    }

    /// Whether the service provider could not be reached, or failed on its side,
    /// so the request may or may not have been handled. A status the provider
    /// returned for the request itself, such as a 400, is not unavailability.
    pub fn is_service_provider_unavailable(&self) -> bool {
        use spark::ssp::ServiceProviderError;
        matches!(
            self,
            SparkWalletError::SspError(ServiceProviderError::Network { code, .. })
                | SparkWalletError::ServiceError(ServiceError::ServiceProviderError(
                    ServiceProviderError::Network { code, .. },
                ))
                if code.is_none_or(|code| matches!(code, 408 | 429 | 500..=599))
        )
    }
}

#[cfg(test)]
mod tests;
