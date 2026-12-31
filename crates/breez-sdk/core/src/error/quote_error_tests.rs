use spark_wallet::{QuoteError, ServiceError, SparkWalletError};

use super::SdkError;

#[test]
fn an_expired_quote_reads_as_quote_expired() {
    let error = SdkError::from(SparkWalletError::ServiceError(ServiceError::Quote(
        QuoteError::Expired,
    )));
    assert!(matches!(error, SdkError::QuoteExpired { .. }));
}

#[test]
fn a_fee_above_the_accepted_one_reads_as_fees_changed() {
    let error = SdkError::from(SparkWalletError::ServiceError(ServiceError::FeesChanged {
        fee_sat: 21,
        max_fee_sat: 20,
    }));
    assert!(matches!(error, SdkError::FeesChanged { .. }));
}

#[test]
fn other_quote_errors_stay_spark_errors() {
    let error = SdkError::from(SparkWalletError::ServiceError(ServiceError::Quote(
        QuoteError::invalid("bad split"),
    )));
    assert!(matches!(error, SdkError::SparkError(_)));
}
