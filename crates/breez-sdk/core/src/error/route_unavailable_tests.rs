use super::*;

fn from_provider(temporary: bool, reason: &str) -> SdkError {
    flashnet::FlashnetError::RouteUnavailable {
        reason: reason.to_string(),
        temporary,
    }
    .into()
}

#[test]
fn keeps_whether_a_retry_can_succeed() {
    assert!(matches!(
        from_provider(true, "busy"),
        SdkError::CrossChainRouteUnavailable {
            temporary: true,
            ..
        }
    ));
}

#[test]
fn the_message_names_the_case_before_the_provider_reason() {
    assert_eq!(
        from_provider(
            true,
            "This route is temporarily unavailable. Please try again later."
        )
        .to_string(),
        "Cross-chain route temporarily unavailable: This route is temporarily unavailable. \
         Please try again later."
    );
    assert_eq!(
        from_provider(false, "Unsupported route").to_string(),
        "Cross-chain route not supported: Unsupported route"
    );
}
