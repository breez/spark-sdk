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
