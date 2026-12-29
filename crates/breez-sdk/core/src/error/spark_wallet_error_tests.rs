use spark_wallet::{ServiceProviderError, SparkWalletError};

use super::SdkError;
use crate::SyncError;

fn provider(code: Option<u16>) -> SparkWalletError {
    SparkWalletError::SspError(ServiceProviderError::Network {
        reason: "lost".into(),
        code,
    })
}

#[test]
fn an_unreachable_service_provider_is_a_network_error() {
    for code in [None, Some(503)] {
        assert!(
            matches!(SdkError::from(provider(code)), SdkError::NetworkError(_)),
            "{code:?}"
        );
        assert!(
            matches!(SyncError::from(provider(code)), SyncError::Network { .. }),
            "{code:?}"
        );
    }
}

#[test]
fn a_refusal_by_the_service_provider_stays_a_spark_error() {
    assert!(matches!(
        SdkError::from(provider(Some(400))),
        SdkError::SparkError(_)
    ));
    assert!(matches!(
        SyncError::from(provider(Some(400))),
        SyncError::Generic { .. }
    ));
}
