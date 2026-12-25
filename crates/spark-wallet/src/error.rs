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
    TreeServiceError(#[source] spark::tree::TreeServiceError),

    #[error("Token output service error: {0}")]
    TokenOutputServiceError(#[from] spark::token::TokenOutputServiceError),

    #[error("Service error: {0}")]
    ServiceError(#[source] spark::services::ServiceError),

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

/// A sats shortfall becomes [`SparkWalletError::InsufficientFunds`], whichever
/// service reports it.
impl From<spark::tree::TreeServiceError> for SparkWalletError {
    fn from(error: spark::tree::TreeServiceError) -> Self {
        use spark::tree::TreeServiceError;
        if matches!(
            error,
            TreeServiceError::InsufficientFunds
                | TreeServiceError::ServiceError(ServiceError::InsufficientFunds)
        ) {
            SparkWalletError::InsufficientFunds
        } else {
            SparkWalletError::TreeServiceError(error)
        }
    }
}

impl From<ServiceError> for SparkWalletError {
    fn from(error: ServiceError) -> Self {
        if matches!(error, ServiceError::InsufficientFunds) {
            SparkWalletError::InsufficientFunds
        } else {
            SparkWalletError::ServiceError(error)
        }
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
mod tests {
    use spark::operator::rpc::OperatorRpcError;
    use tonic::{Code, Status};

    use super::*;

    fn operator_status(code: Code) -> SparkWalletError {
        SparkWalletError::ServiceError(ServiceError::ServiceConnectionError(Box::new(
            OperatorRpcError::Connection(Box::new(Status::new(code, "operator"))),
        )))
    }

    #[test]
    fn unreachable_or_busy_operators_are_unavailable() {
        for code in [
            Code::Unavailable,
            Code::DeadlineExceeded,
            Code::ResourceExhausted,
            Code::Aborted,
        ] {
            assert!(operator_status(code).is_operator_unavailable(), "{code:?}");
        }
        let transport = SparkWalletError::from(OperatorRpcError::Transport("refused".to_string()));
        assert!(transport.is_operator_unavailable());
        let tree_service = SparkWalletError::from(spark::tree::TreeServiceError::from(
            OperatorRpcError::Transport("refused".to_string()),
        ));
        assert!(tree_service.is_operator_unavailable());
    }

    #[test]
    fn unreachable_operators_are_unavailable_to_the_token_service() {
        let unreachable = || Box::new(OperatorRpcError::Transport("refused".to_string()));
        let rpc = SparkWalletError::TokenOutputServiceError(TokenOutputServiceError::RpcError(
            unreachable(),
        ));
        let connection =
            SparkWalletError::TokenOutputServiceError(TokenOutputServiceError::ServiceError(
                ServiceError::ServiceConnectionError(unreachable()),
            ));
        assert!(rpc.is_operator_unavailable());
        assert!(connection.is_operator_unavailable());
    }

    fn service_provider_network(code: Option<u16>) -> [SparkWalletError; 2] {
        let error = || spark::ssp::ServiceProviderError::Network {
            reason: "error sending request".to_string(),
            code,
        };
        [
            SparkWalletError::SspError(error()),
            SparkWalletError::ServiceError(ServiceError::ServiceProviderError(error())),
        ]
    }

    #[test]
    fn a_lost_or_failing_service_provider_is_unavailable() {
        for code in [None, Some(408), Some(429), Some(500), Some(503)] {
            for error in service_provider_network(code) {
                assert!(error.is_service_provider_unavailable(), "{error}");
            }
        }
    }

    #[test]
    fn a_service_provider_refusal_is_not_unavailability() {
        for code in [Some(400), Some(401), Some(404)] {
            for error in service_provider_network(code) {
                assert!(!error.is_service_provider_unavailable(), "{error}");
            }
        }
        let graphql = SparkWalletError::SspError(spark::ssp::ServiceProviderError::GraphQL(
            "invalid".to_string(),
        ));
        assert!(!graphql.is_service_provider_unavailable());
    }

    #[test]
    fn a_refusal_is_not_unavailability() {
        for code in [
            Code::FailedPrecondition,
            Code::InvalidArgument,
            Code::NotFound,
            Code::PermissionDenied,
            Code::Internal,
        ] {
            assert!(!operator_status(code).is_operator_unavailable(), "{code:?}");
        }
        assert!(
            !SparkWalletError::ValidationError("invalid".to_string()).is_operator_unavailable()
        );
        let tree_service = SparkWalletError::from(spark::tree::TreeServiceError::from(
            OperatorRpcError::from(Status::internal("operator")),
        ));
        assert!(!tree_service.is_operator_unavailable());
    }

    #[test]
    fn a_sat_shortfall_is_insufficient_funds() {
        use spark::tree::TreeServiceError;
        let shortfalls: [SparkWalletError; 3] = [
            TreeServiceError::InsufficientFunds.into(),
            ServiceError::InsufficientFunds.into(),
            TreeServiceError::ServiceError(ServiceError::InsufficientFunds).into(),
        ];
        for error in shortfalls {
            assert!(
                matches!(error, SparkWalletError::InsufficientFunds),
                "{error}"
            );
        }
    }

    #[test]
    fn other_wallet_errors_are_not_a_shortfall() {
        let others: [SparkWalletError; 4] = [
            TokenOutputServiceError::InsufficientFunds {
                token_identifier: None,
            }
            .into(),
            OperatorRpcError::Transport("refused".to_string()).into(),
            SparkWalletError::ValidationError("invalid".to_string()),
            spark::tree::TreeServiceError::UnselectableAmount.into(),
        ];
        for error in others {
            assert!(
                !matches!(error, SparkWalletError::InsufficientFunds),
                "{error}"
            );
        }
    }

    #[test]
    fn a_token_shortfall_from_the_token_service_is_not_a_sat_shortfall() {
        let flattened: ServiceError = TokenOutputServiceError::InsufficientFunds {
            token_identifier: Some("btkn1test".to_string()),
        }
        .into();
        assert!(!matches!(
            SparkWalletError::from(flattened),
            SparkWalletError::InsufficientFunds
        ));
    }
}
