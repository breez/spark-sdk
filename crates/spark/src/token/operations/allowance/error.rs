use tonic::{Code, Status};
use tonic_types::StatusExt;

use crate::operator::rpc::OperatorRpcError;
use crate::services::ServiceError;
use crate::token::TokenAllowanceFailure;

impl TokenAllowanceFailure {
    pub(crate) fn into_error(self, message: impl Into<String>) -> ServiceError {
        ServiceError::TokenAllowance {
            failure: self,
            message: message.into(),
        }
    }
}

const OPERATOR_MESSAGES: [(&str, TokenAllowanceFailure); 9] = [
    ("token allowance not found", TokenAllowanceFailure::NotFound),
    (
        "token allowance has been revoked",
        TokenAllowanceFailure::Revoked,
    ),
    (
        "token allowance has expired",
        TokenAllowanceFailure::Expired,
    ),
    (
        "metered amount exceeds the allowance per-transaction cap",
        TokenAllowanceFailure::OverPerPaymentLimit,
    ),
    (
        "metered amount exceeds the allowance remaining budget",
        TokenAllowanceFailure::OverTotalLimit,
    ),
    (
        "output recipient is not in the allowance recipient allowlist",
        TokenAllowanceFailure::RecipientNotAllowed,
    ),
    (
        "token allowance is not in a spendable state",
        TokenAllowanceFailure::NotSpendable,
    ),
    (
        "an active allowance already exists for this owner, spender, and token",
        TokenAllowanceFailure::AlreadyActive,
    ),
    ("the per-owner cap is", TokenAllowanceFailure::QuotaExceeded),
];

pub(super) fn operator_status(error: &ServiceError) -> Option<&Status> {
    match error {
        ServiceError::ServiceConnectionError(rpc_error) => match rpc_error.as_ref() {
            OperatorRpcError::Connection(status) => Some(status),
            _ => None,
        },
        ServiceError::RequestError(status) => Some(status),
        _ => None,
    }
}

fn allowance_failure(status: &Status) -> Option<TokenAllowanceFailure> {
    if status.code() == Code::Unimplemented {
        return Some(TokenAllowanceFailure::NotEnabled);
    }
    OPERATOR_MESSAGES
        .iter()
        .find(|(needle, _)| status.message().contains(needle))
        .map(|(_, failure)| *failure)
}

pub(crate) fn classify_allowance_error(error: ServiceError) -> ServiceError {
    let classified = operator_status(&error).and_then(|status| {
        allowance_failure(status).map(|failure| (failure, status.message().to_string()))
    });
    match classified {
        Some((failure, message)) => failure.into_error(message),
        None => error,
    }
}

const PUBLIC_KEY_MISMATCH: &str = "PUBLIC_KEY_MISMATCH";

fn revoke_target_missing(status: &Status) -> bool {
    let reason = status.get_details_error_info().map(|info| info.reason);
    matches!(
        (status.code(), reason.as_deref()),
        (Code::NotFound, _) | (Code::InvalidArgument, Some(PUBLIC_KEY_MISMATCH))
    )
}

pub(crate) fn classify_revoke_error(error: ServiceError) -> ServiceError {
    let missing = operator_status(&error)
        .filter(|status| revoke_target_missing(status))
        .map(|status| status.message().to_string());
    match missing {
        Some(message) => TokenAllowanceFailure::NotFound.into_error(message),
        None => classify_allowance_error(error),
    }
}

#[cfg(test)]
mod tests;
