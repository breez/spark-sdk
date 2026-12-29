use super::*;

/// Verbatim `/v1/orchestration/limits` entry for spark/USDB to tron/USDT,
/// including the groups the SDK does not model.
const LIVE_ENTRY: &str = r#"{"routes":[{
        "sourceChain":"spark","sourceAsset":"USDB",
        "destinationChain":"tron","destinationAsset":"USDT",
        "exactOutEligible":false,"fixedEligible":true,
        "source":{"chain":"spark","asset":"USDB","contractAddress":"btkn1xgrv","decimals":6,"chainId":null},
        "destination":{"chain":"tron","asset":"USDT","contractAddress":"TR7NHqje","decimals":6,"chainId":"728126428"},
        "direction":"sell",
        "limits":{
            "orderNotionalUsd":{"minCents":"80","maxCents":"9030000","source":"runtime_order_bounds"},
            "exactIn":{"supported":true,"requestAmount":{"leg":"source","chain":"spark","asset":"USDB",
                "minAmountSmallest":null,"maxAmountSmallest":null,
                "minUsdCents":"80","maxUsdCents":"9030000"},
                "constraints":["order_notional_usd","provider_dynamic_limits"]},
            "exactOut":{"supported":false,"requestAmount":null,"constraints":[]},
            "fiatUsd":null,
            "dynamicProviderLimits":{"possible":true,"components":["relay"],"description":"..."},
            "constraints":[{"id":"order_notional_usd","amountMode":"all","leg":"route"}]
        }}]}"#;

#[test]
fn deserializes_a_live_limits_entry() {
    let parsed: LimitsResponse = serde_json::from_str(LIVE_ENTRY).expect("live shape parses");
    let entry = &parsed.routes[0];
    // The route fields are flattened alongside `limits`.
    assert_eq!(entry.route.source_chain, "spark");
    assert_eq!(entry.route.destination.decimals, 6);

    let exact_in = entry.limits.exact_in.as_ref().expect("exactIn present");
    assert!(exact_in.supported);
    let request = exact_in.request_amount.as_ref().expect("bounds present");
    assert_eq!(request.min_amount_smallest, None);
    assert_eq!(request.min_usd_cents.as_deref(), Some("80"));
    assert_eq!(
        entry
            .limits
            .order_notional_usd
            .as_ref()
            .and_then(|b| b.max_cents.as_deref()),
        Some("9030000")
    );
}

#[test]
fn deserializes_an_explorer_operation_as_an_order() {
    let response: ExplorerOperationsResponse = serde_json::from_value(serde_json::json!({
        "operations": [{
            "operation": {
                "id": "ord_1",
                "type": "order",
                "status": "completed",
                "quoteId": "q_1",
                "sourceChain": "base",
                "sourceAsset": "USDC",
                "sourceTxHash": "0xdeposit",
                "sourceTxVout": null,
                "destinationChain": "polygon",
                "destinationAsset": "USDC",
                "destinationTxHash": "0xdelivery",
                "amountIn": "4000000",
                "amountOut": "3950396",
                "slippageBps": 50,
                "attempts": 1,
                "refundTxHash": null,
                "errorCode": null,
                "createdAt": "2026-11-02T10:54:40.000Z",
                "updatedAt": "2026-11-02T10:55:49.973Z",
                "completedAt": "2026-11-02T10:55:49.973Z",
            },
            "partner": null,
            "refs": [{ "type": "source", "value": "0xdeposit", "chain": "base" }],
        }],
        "nextOffset": null,
    }))
    .unwrap();
    let order = &response.operations[0].operation;
    assert_eq!(order.status, OrderStatus::Completed);
    assert_eq!(order.quote_id.as_deref(), Some("q_1"));
    assert_eq!(order.amount_out.as_deref(), Some("3950396"));
    assert_eq!(order.destination_tx_hash.as_deref(), Some("0xdelivery"));
}

#[test]
fn deserializes_the_payment_hash_of_a_lightning_delivery() {
    let response: StatusResponse = serde_json::from_value(serde_json::json!({
        "order": {
            "id": "ord_1",
            "type": "order",
            "status": "completed",
            "sourceChain": "solana",
            "destinationChain": "lightning",
            "destinationTxHash": "01a26028-17f0-7a42-aaa9-09a462310c4e",
            "sparkTxHash": "01a26028-17f0-7a42-aaa9-09a462310c4e",
            "lightningPaymentHash":
                "50785b7896996d3266f179af22edd0feba84b7941f383ebb55f0a6f4c9f473f8",
            "createdAt": "2026-12-10T13:32:37.664Z",
            "updatedAt": "2026-12-10T13:32:54.816Z",
        },
        "stages": [],
    }))
    .unwrap();
    assert_eq!(
        response.order.lightning_payment_hash.as_deref(),
        Some("50785b7896996d3266f179af22edd0feba84b7941f383ebb55f0a6f4c9f473f8")
    );
}

#[test]
fn deserializes_documented_order_statuses() {
    for (wire, status) in [
        ("fallback_delivered", OrderStatus::FallbackDelivered),
        ("expired", OrderStatus::Expired),
        ("unfulfilled", OrderStatus::Unfulfilled),
        ("something_new", OrderStatus::Unknown),
    ] {
        let parsed: OrderStatus = serde_json::from_str(&format!("\"{wire}\"")).unwrap();
        assert_eq!(parsed, status);
    }
}

#[test]
fn survives_a_cache_round_trip() {
    // Cached responses are re-read through serde, and the flattened `route`
    // fields go through serde's buffered representation on the way back in.
    let parsed: LimitsResponse = serde_json::from_str(LIVE_ENTRY).unwrap();
    let round_tripped: LimitsResponse =
        serde_json::from_str(&serde_json::to_string(&parsed).unwrap())
            .expect("a cached response must re-read");
    let entry = &round_tripped.routes[0];
    assert_eq!(entry.route.destination.decimals, 6);
    assert!(!entry.route.exact_out_eligible);
    assert_eq!(
        entry
            .limits
            .exact_in
            .as_ref()
            .and_then(|m| m.request_amount.as_ref())
            .and_then(|r| r.min_usd_cents.as_deref()),
        Some("80")
    );
}
