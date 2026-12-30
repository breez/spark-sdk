use super::*;
use crate::orchestra::models::AmountMode;

#[test]
fn onramp_created_order_carries_its_invoice() {
    let body = serde_json::json!({
        "orderId": "ord_1", "quoteId": "q_1", "depositAddress": "lnbc65u1pinvoice",
        "paymentLinks": {
            "cashApp": "https://cash.app/launch/lightning/lnbc65u1pinvoice",
            "shortUrl": "https://flashnet.xyz/p/abc"
        },
        "amountIn": "6500", "estimatedOut": "6450", "feeAmount": "50",
        "totalFeeAmount": "50", "feeAsset": "BTC", "feeBps": 30, "route": ["BTC"],
        "expiresAt": "2026-11-05T12:00:00Z", "tag": "partner", "readToken": "rt_1",
        "effectiveSlippageBps": 1000, "ignoredFields": ["refundAddress"]
    })
    .to_string();
    let Ok(OnrampOutcome::Created(order)) = onramp_outcome(200, &body) else {
        panic!("expected a created order");
    };
    assert_eq!(order.order_id, "ord_1");
    assert_eq!(order.quote.deposit_address, "lnbc65u1pinvoice");
    assert_eq!(
        order.payment_links.unwrap().cash_app,
        "https://cash.app/launch/lightning/lnbc65u1pinvoice"
    );
    assert_eq!(order.quote.read_token.unwrap().0, "rt_1");
    assert_eq!(order.ignored_fields, vec!["refundAddress".to_string()]);
}

#[test]
fn onramp_202_is_held_for_review() {
    let body = r#"{"orderId":"ord_2","status":"paused"}"#;
    let Ok(OnrampOutcome::HeldForReview { order_id, status }) = onramp_outcome(202, body) else {
        panic!("expected an order held for review");
    };
    assert_eq!(order_id, "ord_2");
    assert_eq!(status, "paused");
}

#[test]
fn onramp_200_without_an_invoice_fails_to_parse() {
    let body = r#"{"orderId":"ord_2","status":"paused"}"#;
    assert!(matches!(
        onramp_outcome(200, body),
        Err(FlashnetError::Generic(_))
    ));
}

#[test]
fn onramp_request_skips_unset_fields() {
    let request = OnrampRequest {
        destination_chain: "spark".to_string(),
        destination_asset: "BTC".to_string(),
        recipient_address: "spark1inv".to_string(),
        amount: "6500".to_string(),
        amount_mode: Some(AmountMode::ExactIn),
        refund_address: None,
        tag: None,
        affiliate_ids: Vec::new(),
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        serde_json::json!({
            "destinationChain": "spark", "destinationAsset": "BTC",
            "recipientAddress": "spark1inv", "amount": "6500", "amountMode": "exact_in"
        })
    );
}

/// Same scope + same input must always produce the same key.
#[test]
fn derive_idempotency_key_is_deterministic() {
    let a = derive_idempotency_key("submit", "q_abc");
    let b = derive_idempotency_key("submit", "q_abc");
    assert_eq!(a, b);
}

/// Different inputs (or scopes) must produce different keys: a single
/// collision would conflate two logically distinct requests.
#[test]
fn derive_idempotency_key_disambiguates_inputs_and_scopes() {
    let by_input = derive_idempotency_key("submit", "q_abc");
    let other_input = derive_idempotency_key("submit", "q_xyz");
    assert_ne!(by_input, other_input);

    let other_scope = derive_idempotency_key("refund", "q_abc");
    assert_ne!(by_input, other_scope);
}
