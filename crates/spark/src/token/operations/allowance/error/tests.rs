use std::collections::HashMap;

use macros::test_all;
use tonic::{Code, Status};
use tonic_types::{ErrorDetails, StatusExt};

use super::{TokenAllowanceFailure, classify_allowance_error, classify_revoke_error};
use crate::{operator::rpc::OperatorRpcError, services::ServiceError};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn rpc_error(code: Code, message: &str) -> ServiceError {
    ServiceError::ServiceConnectionError(Box::new(OperatorRpcError::Connection(Box::new(
        Status::new(code, message),
    ))))
}

fn error_with_reason(code: Code, reason: &str) -> ServiceError {
    let details = ErrorDetails::with_error_info(reason, "spark", HashMap::new());
    ServiceError::ServiceConnectionError(Box::new(OperatorRpcError::Connection(Box::new(
        Status::with_error_details(code, "operator rejected", details),
    ))))
}

#[expect(clippy::needless_pass_by_value)]
fn failure(error: ServiceError) -> Option<TokenAllowanceFailure> {
    match error {
        ServiceError::TokenAllowance { failure, .. } => Some(failure),
        _ => None,
    }
}

#[test_all]
fn classifies_operator_refusals() {
    let cases = [
        (
            Code::Unimplemented,
            "token allowances are not enabled",
            TokenAllowanceFailure::NotEnabled,
        ),
        (
            Code::NotFound,
            "token allowance not found",
            TokenAllowanceFailure::NotFound,
        ),
        (
            Code::FailedPrecondition,
            "sign phase failed: token allowance has been revoked",
            TokenAllowanceFailure::Revoked,
        ),
        (
            Code::FailedPrecondition,
            "failed to meter allowance spend transaction: metered amount exceeds the allowance per-transaction cap",
            TokenAllowanceFailure::OverPerPaymentLimit,
        ),
        (
            Code::FailedPrecondition,
            "metered amount exceeds the allowance remaining budget",
            TokenAllowanceFailure::OverTotalLimit,
        ),
        (
            Code::FailedPrecondition,
            "output recipient is not in the allowance recipient allowlist",
            TokenAllowanceFailure::RecipientNotAllowed,
        ),
        (
            Code::AlreadyExists,
            "an active allowance already exists for this owner, spender, and token",
            TokenAllowanceFailure::AlreadyActive,
        ),
        (
            Code::ResourceExhausted,
            "the per-owner cap is 100",
            TokenAllowanceFailure::QuotaExceeded,
        ),
    ];
    for (code, message, expected) in cases {
        assert_eq!(
            failure(classify_allowance_error(rpc_error(code, message))),
            Some(expected)
        );
    }
}

#[test_all]
fn leaves_unrelated_errors_alone() {
    let unrelated = [
        (Code::Unavailable, "connection reset"),
        (
            Code::Aborted,
            "inputs cannot be spent: token transaction with these inputs is already in progress or finalized",
        ),
        (
            Code::FailedPrecondition,
            "failed to commit transaction: at least one input is frozen. Cannot proceed with transaction",
        ),
    ];
    for (code, message) in unrelated {
        assert!(matches!(
            classify_allowance_error(rpc_error(code, message)),
            ServiceError::ServiceConnectionError(_)
        ));
    }
}

#[test_all]
fn revoking_an_unknown_or_foreign_allowance_is_not_found() {
    let missing = [
        error_with_reason(Code::NotFound, "MISSING_ENTITY"),
        rpc_error(Code::NotFound, "allowance 0190 not found"),
        error_with_reason(Code::InvalidArgument, "PUBLIC_KEY_MISMATCH"),
    ];
    for error in missing {
        assert_eq!(
            failure(classify_revoke_error(error)),
            Some(TokenAllowanceFailure::NotFound)
        );
    }
    assert!(matches!(
        classify_revoke_error(error_with_reason(Code::InvalidArgument, "OUT_OF_RANGE")),
        ServiceError::ServiceConnectionError(_)
    ));
}
