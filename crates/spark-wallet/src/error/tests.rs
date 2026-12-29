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
    let rpc =
        SparkWalletError::TokenOutputServiceError(TokenOutputServiceError::RpcError(unreachable()));
    let connection = SparkWalletError::TokenOutputServiceError(
        TokenOutputServiceError::ServiceError(ServiceError::ServiceConnectionError(unreachable())),
    );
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
    assert!(!SparkWalletError::ValidationError("invalid".to_string()).is_operator_unavailable());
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
            matches!(
                error,
                SparkWalletError::InsufficientFunds {
                    token_identifier: None
                }
            ),
            "{error}"
        );
    }
}

#[test]
fn other_wallet_errors_are_not_a_shortfall() {
    let others: [SparkWalletError; 5] = [
        OperatorRpcError::Transport("refused".to_string()).into(),
        SparkWalletError::ValidationError("invalid".to_string()),
        spark::tree::TreeServiceError::UnselectableAmount.into(),
        ServiceError::NeededTooManyOutputs.into(),
        TokenOutputServiceError::Generic("store".to_string()).into(),
    ];
    for error in others {
        assert!(
            !matches!(error, SparkWalletError::InsufficientFunds { .. }),
            "{error}"
        );
    }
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
fn a_token_shortfall_is_insufficient_funds_for_its_token() {
    for error in token_shortfalls(Some("btkn1test")) {
        assert_eq!(error.to_string(), "Insufficient funds for token btkn1test");
        assert!(matches!(
            error,
            SparkWalletError::InsufficientFunds { token_identifier: Some(token) } if token == "btkn1test"
        ));
    }
}

/// A package whose outputs are spent or held fails this way, also when it
/// is published again after it went out.
#[test]
fn a_token_error_that_names_no_token_is_not_a_shortfall() {
    let [sent, direct] = token_shortfalls(None);
    assert!(
        matches!(
            &sent,
            SparkWalletError::ServiceError(ServiceError::InsufficientTokenFunds {
                token_identifier: None
            })
        ),
        "{sent}"
    );
    assert!(
        matches!(
            &direct,
            SparkWalletError::TokenOutputServiceError(TokenOutputServiceError::InsufficientFunds {
                token_identifier: None
            })
        ),
        "{direct}"
    );
}
