use breez_sdk_spark::{PaymentStatus, PullPaymentResponse, SdkError, TokenAllowanceErrorReason};

use super::may_still_settle;

fn pulled(status: PaymentStatus) -> PullPaymentResponse {
    PullPaymentResponse {
        tx_hash: "pull".to_string(),
        status,
        payment: None,
    }
}

fn allowance(reason: TokenAllowanceErrorReason) -> SdkError {
    SdkError::TokenAllowance {
        reason,
        details: reason.to_string(),
        docs_url: String::new(),
    }
}

#[test]
fn retries_only_while_the_pull_may_still_settle() {
    assert!(may_still_settle(&Ok(pulled(PaymentStatus::Pending))));
    assert!(!may_still_settle(&Ok(pulled(PaymentStatus::Completed))));
    assert!(may_still_settle(&Err(SdkError::NetworkError(
        "timeout".to_string()
    ))));
    assert!(may_still_settle(&Err(SdkError::SparkError(
        "transport error".to_string()
    ))));
    assert!(!may_still_settle(&Err(allowance(
        TokenAllowanceErrorReason::OverTotalLimit
    ))));
    assert!(!may_still_settle(&Err(allowance(
        TokenAllowanceErrorReason::Revoked
    ))));
    assert!(!may_still_settle(&Err(allowance(
        TokenAllowanceErrorReason::PreparedPullStale
    ))));
    assert!(!may_still_settle(&Err(SdkError::InvalidInput(
        "edited prepare response".to_string()
    ))));
    assert!(!may_still_settle(&Err(SdkError::Generic(
        "unexpected".to_string()
    ))));
}
