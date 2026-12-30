use spark_wallet::{
    ServiceError, ServiceProviderError, SparkWalletError, TokenOutputServiceError, TreeServiceError,
};

use super::SdkError;
use crate::SyncError;

fn provider(code: Option<u16>) -> SparkWalletError {
    SparkWalletError::SspError(ServiceProviderError::Network {
        reason: "lost".into(),
        code,
    })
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

fn sat_shortfalls() -> [SparkWalletError; 3] {
    [
        TreeServiceError::InsufficientFunds.into(),
        ServiceError::InsufficientFunds.into(),
        TreeServiceError::ServiceError(ServiceError::InsufficientFunds).into(),
    ]
}

#[test]
fn a_sat_shortfall_is_insufficient_funds() {
    for error in sat_shortfalls() {
        let shown = error.to_string();
        assert!(
            matches!(
                SdkError::from(error),
                SdkError::InsufficientFunds {
                    token_identifier: None
                }
            ),
            "{shown}"
        );
    }
}

#[test]
fn a_sat_shortfall_on_a_cross_chain_send_is_insufficient_funds() {
    for error in sat_shortfalls() {
        let shown = error.to_string();
        assert!(
            matches!(
                SdkError::from(flashnet::FlashnetError::from(error)),
                SdkError::InsufficientFunds {
                    token_identifier: None
                }
            ),
            "{shown}"
        );
    }
}

#[test]
fn another_wallet_error_on_a_cross_chain_send_stays_generic() {
    let error = flashnet::FlashnetError::from(provider(Some(400)));
    assert!(matches!(SdkError::from(error), SdkError::Generic(_)));
}

#[test]
fn a_token_shortfall_is_insufficient_funds_for_its_token() {
    for error in token_shortfalls(Some("btkn1test")) {
        let sent = SdkError::from(error.clone());
        let sent_cross_chain = SdkError::from(flashnet::FlashnetError::from(error));
        for error in [sent, sent_cross_chain] {
            assert!(
                matches!(
                    &error,
                    SdkError::InsufficientFunds { token_identifier: Some(token) } if token == "btkn1test"
                ),
                "{error:?}"
            );
        }
    }
}

/// A package whose outputs are spent or held fails this way, also when it
/// is published again after it went out.
#[test]
fn a_token_error_that_names_no_token_is_not_a_shortfall() {
    let [sent, direct] = token_shortfalls(None).map(SdkError::from);
    assert!(
        matches!(&sent, SdkError::SparkError(message) if message == "Service error: insufficient funds"),
        "{sent:?}"
    );
    assert!(matches!(&direct, SdkError::SparkError(_)), "{direct:?}");
}
