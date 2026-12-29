use super::*;

#[test]
fn reads_the_same_as_a_plain_provider_error() {
    let invalid: SdkError = flashnet::FlashnetError::InvalidRequest {
        reason: "Unknown affiliateId: breez_ff".to_string(),
        code: 400,
    }
    .into();
    let plain: SdkError = flashnet::FlashnetError::Network {
        reason: "Unknown affiliateId: breez_ff".to_string(),
        code: Some(400),
    }
    .into();
    assert!(matches!(invalid, SdkError::NetworkError(_)));
    assert_eq!(invalid.to_string(), plain.to_string());
}

#[test]
fn an_affiliate_rejection_reads_the_same_as_a_plain_provider_error() {
    let rejected: SdkError = flashnet::FlashnetError::AffiliateRejected {
        reason: "Affiliate is disabled".to_string(),
        code: 400,
    }
    .into();
    let plain: SdkError = flashnet::FlashnetError::Network {
        reason: "Affiliate is disabled".to_string(),
        code: Some(400),
    }
    .into();
    assert!(matches!(rejected, SdkError::NetworkError(_)));
    assert_eq!(rejected.to_string(), plain.to_string());
}

#[test]
fn a_request_in_progress_reads_the_same_as_a_plain_conflict() {
    let in_progress: SdkError = flashnet::FlashnetError::RequestInProgress {
        reason: "Request in progress".to_string(),
    }
    .into();
    let plain: SdkError = flashnet::FlashnetError::Network {
        reason: "Request in progress".to_string(),
        code: Some(409),
    }
    .into();
    assert!(matches!(in_progress, SdkError::NetworkError(_)));
    assert_eq!(in_progress.to_string(), plain.to_string());
}
