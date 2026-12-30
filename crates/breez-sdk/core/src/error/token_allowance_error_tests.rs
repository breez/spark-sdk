use spark_wallet::{ServiceError, SparkWalletError, TokenAllowanceFailure};

use super::{SdkError, TokenAllowanceErrorReason};

#[test]
fn maps_allowance_refusals_to_reasons() {
    let error = SdkError::from(SparkWalletError::ServiceError(
        ServiceError::TokenAllowance {
            failure: TokenAllowanceFailure::OverTotalLimit,
            message: "metered amount exceeds the allowance remaining budget".to_string(),
        },
    ));
    assert!(matches!(
        &error,
        SdkError::TokenAllowance {
            reason: TokenAllowanceErrorReason::OverTotalLimit,
            details,
            ..
        } if details == "metered amount exceeds the allowance remaining budget"
    ));
    assert_eq!(
        error.to_string(),
        "Token allowance error (OverTotalLimit): metered amount exceeds the allowance remaining \
         budget"
    );
}
