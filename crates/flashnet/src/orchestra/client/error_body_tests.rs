use super::*;

#[test]
fn amount_rejections_become_typed_errors() {
    let small = error_from_body(
        r#"{"error":{"code":"amount_too_small","message":"Amount too small"}}"#,
        400,
    );
    assert!(matches!(
        small,
        FlashnetError::AmountOutOfRange {
            too_small: true,
            ref reason
        } if reason == "Amount too small"
    ));

    // As Orchestra rejects an order too small to cover its gas.
    let gas = error_from_body(
        r#"{"error":{"code":"xchain_amount_too_small","message":"Order too small to fund execution gas: source gas reserve exceeds 2500 bps of its input; the estimated minimum order size is ~$6.20"}}"#,
        400,
    );
    assert!(matches!(
        gas,
        FlashnetError::AmountOutOfRange {
            too_small: true,
            ref reason
        } if reason.ends_with("~$6.20")
    ));

    for code in ["amount_too_large", "amount_exceeds_liquidity"] {
        let body = format!(r#"{{"error":{{"code":"{code}","message":"Amount too large"}}}}"#);
        assert!(matches!(
            error_from_body(&body, 400),
            FlashnetError::AmountOutOfRange {
                too_small: false,
                ..
            }
        ));
    }
}

#[test]
fn route_refusals_become_typed_errors() {
    // Bodies as Orchestra returns them for a HyperCore estimate and an
    // Arc to Spark BTC estimate.
    let busy = error_from_body(
        r#"{"error":{"code":"estimate_unavailable","message":"This route is temporarily unavailable. Please try again later."}}"#,
        503,
    );
    assert!(matches!(
        busy,
        FlashnetError::RouteUnavailable {
            temporary: true,
            ..
        }
    ));
    let unsupported = error_from_body(
        r#"{"error":{"code":"unsupported_route","message":"Unsupported route"}}"#,
        400,
    );
    assert!(matches!(
        unsupported,
        FlashnetError::RouteUnavailable {
            temporary: false,
            ref reason
        } if reason == "Unsupported route"
    ));
}

#[test]
fn affiliate_rejections_become_typed_errors() {
    for code in ["affiliate_not_found", "affiliate_disabled"] {
        let body = format!(r#"{{"error":{{"code":"{code}","message":"Affiliate rejected"}}}}"#);
        assert!(
            matches!(
                error_from_body(&body, 400),
                FlashnetError::AffiliateRejected { code: 400, ref reason }
                    if reason == "Affiliate rejected"
            ),
            "{code}"
        );
    }
}

#[test]
fn invalid_requests_keep_the_message_and_status() {
    for message in [
        "Unknown affiliateId: breez_3f0f749007e24b",
        "recipientAddress is required",
    ] {
        let body = format!(r#"{{"error":{{"code":"invalid_request","message":"{message}"}}}}"#);
        assert!(matches!(
            error_from_body(&body, 400),
            FlashnetError::InvalidRequest { code: 400, ref reason } if reason == message
        ));
    }
}

#[test]
fn a_request_still_in_progress_becomes_a_typed_error() {
    let err = error_from_body(
        r#"{"error":{"code":"idempotency_in_progress","message":"Request in progress"}}"#,
        409,
    );
    assert!(matches!(
        err,
        FlashnetError::RequestInProgress { ref reason } if reason == "Request in progress"
    ));
}

#[test]
fn another_conflict_keeps_the_message_and_status() {
    let err = error_from_body(
        r#"{"error":{"code":"idempotency_key_reused","message":"Key reused"}}"#,
        409,
    );
    assert!(matches!(
        err,
        FlashnetError::Network { code: Some(409), ref reason } if reason == "Key reused"
    ));
}

#[test]
fn other_errors_keep_the_message_and_status() {
    let err = error_from_body(
        r#"{"error":{"code":"internal_error","message":"Something broke"}}"#,
        500,
    );
    assert!(matches!(
        err,
        FlashnetError::Network { code: Some(500), ref reason } if reason == "Something broke"
    ));
}

#[test]
fn a_non_json_body_is_carried_through_verbatim() {
    let err = error_from_body("upstream timeout", 502);
    assert!(matches!(
        err,
        FlashnetError::Network { code: Some(502), ref reason } if reason == "upstream timeout"
    ));
}
