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
fn other_quote_errors_stay_spark_errors() {
    let error = SdkError::from(SparkWalletError::ServiceError(ServiceError::Quote(
        QuoteError::invalid("bad split"),
    )));
    assert!(matches!(error, SdkError::SparkError(_)));
}
