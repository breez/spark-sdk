use macros::test_all;

use super::super::BridgeAmountSide;
use super::*;

fn order(status: &str) -> Order {
    serde_json::from_value(serde_json::json!({
        "id": "ord_1",
        "status": status,
        "quoteId": "q_1",
        "sourceTxHash": "0xdeposit",
        "destinationTxHash": "0xdelivery",
        "amountIn": "10000000",
        "amountOut": "9950000",
        "refundTxHash": null,
        "errorCode": null,
        "createdAt": "2026-10-29T10:00:00Z",
        "updatedAt": "2026-10-29T10:05:00Z",
    }))
    .unwrap()
}

/// When `order(..)` was last updated.
const ORDER_UPDATED_SECS: u64 = 1_793_268_300;

#[test_all]
fn a_lightning_order_is_created_until_a_payment_registers() {
    let status = |status| lightning_order_status_response(Some(&order(status)), ORDER_UPDATED_SECS);
    for unpaid in ["processing", "unfulfilled", "expired"] {
        let response = status(unpaid);
        assert_eq!(response.status, BridgeStatus::Created, "{unpaid}");
        assert_eq!(response.order_id, None, "{unpaid}");
    }
    assert_eq!(status("swapping").status, BridgeStatus::Pending);
    assert_eq!(
        lightning_order_status_response(None, ORDER_UPDATED_SECS).status,
        BridgeStatus::Created
    );
}

#[test_all]
fn a_processing_lightning_order_with_a_hold_or_its_spark_transfer_is_pending() {
    let mut held = order("processing");
    held.error_code = Some("xchain_source_requote_timeout".to_string());
    let response = lightning_order_status_response(Some(&held), ORDER_UPDATED_SECS);
    assert_eq!(response.status, BridgeStatus::Pending);
    assert_eq!(response.order_id.as_deref(), Some("ord_1"));
    assert_eq!(
        response.error_code.as_deref(),
        Some("xchain_source_requote_timeout")
    );
    let mut paid = order("processing");
    paid.spark_tx_hash = Some("spark_tx".to_string());
    let response = lightning_order_status_response(Some(&paid), ORDER_UPDATED_SECS);
    assert_eq!(response.status, BridgeStatus::Pending);
    assert_eq!(response.order_id.as_deref(), Some("ord_1"));
}

#[test_all]
fn an_unpaid_lightning_order_expires_once_a_late_payment_cannot_complete() {
    let lapsed = ORDER_UPDATED_SECS + LIGHTNING_RECHECK_SECS;
    let status = |order: &Order, now| lightning_order_status_response(Some(order), now).status;
    let mut timed_out = order("unfulfilled");
    timed_out.error_code = Some(LIGHTNING_DEPOSIT_TIMEOUT.to_string());
    assert_eq!(status(&timed_out, lapsed - 1), BridgeStatus::Created);
    let response = lightning_order_status_response(Some(&timed_out), lapsed);
    assert_eq!(response.status, BridgeStatus::Expired);
    assert_eq!(response.order_id, None);
    assert_eq!(response.provider_status, None);
    assert_eq!(response.error_code, None);
    // `/status` may leave the error code out.
    assert_eq!(status(&order("unfulfilled"), lapsed), BridgeStatus::Expired);
    let mut expired = order("expired");
    expired.error_code = Some("something_else".to_string());
    assert_eq!(status(&expired, lapsed - 1), BridgeStatus::Created);
    assert_eq!(status(&expired, lapsed), BridgeStatus::Expired);
    assert_eq!(status(&order("processing"), lapsed), BridgeStatus::Created);
}

#[test_all]
fn a_lightning_order_unfulfilled_for_another_reason_reads_as_its_order() {
    let mut other = order("unfulfilled");
    other.error_code = Some("something_else".to_string());
    let response = lightning_order_status_response(Some(&other), ORDER_UPDATED_SECS);
    assert_eq!(response.status, BridgeStatus::Pending);
    assert_eq!(response.order_id.as_deref(), Some("ord_1"));
    assert_eq!(response.error_code.as_deref(), Some("something_else"));
}

#[test_all]
fn a_timed_out_lightning_order_with_its_spark_transfer_or_a_refund_reads_as_its_order() {
    let lapsed = ORDER_UPDATED_SECS + LIGHTNING_RECHECK_SECS;
    let mut refunded = order("unfulfilled");
    refunded.refund_tx_hash = Some("refund_tx".to_string());
    let response = lightning_order_status_response(Some(&refunded), lapsed);
    assert_eq!(response.status, BridgeStatus::Pending);
    assert_eq!(response.refund_tx_hash.as_deref(), Some("refund_tx"));
    let mut paid = order("unfulfilled");
    paid.error_code = Some(LIGHTNING_DEPOSIT_TIMEOUT.to_string());
    paid.spark_tx_hash = Some("spark_tx".to_string());
    let response = lightning_order_status_response(Some(&paid), lapsed);
    assert_eq!(response.status, BridgeStatus::Pending);
    assert_eq!(response.order_id.as_deref(), Some("ord_1"));
}

#[test_all]
fn a_quote_funded_over_lightning_reads_as_a_lightning_order() {
    let lapsed = ORDER_UPDATED_SECS + LIGHTNING_RECHECK_SECS;
    let with = |status: &str, source: Option<&str>, error: Option<&str>| {
        let mut order = order(status);
        order.source_chain = source.map(str::to_string);
        order.error_code = error.map(str::to_string);
        order
    };
    let status = |order: &Order| quote_status_response(Some(order), lapsed).status;
    assert_eq!(
        status(&with("processing", Some("lightning"), None)),
        BridgeStatus::Created
    );
    assert_eq!(
        status(&with("unfulfilled", None, Some(LIGHTNING_DEPOSIT_TIMEOUT))),
        BridgeStatus::Expired
    );
    assert_eq!(
        status(&with("swapping", Some("lightning"), None)),
        BridgeStatus::Pending
    );
    // Any other quote's order exists once paid.
    assert_eq!(
        status(&with("processing", None, None)),
        BridgeStatus::Pending
    );
    assert_eq!(
        status(&with("processing", Some("base"), None)),
        BridgeStatus::Pending
    );
    assert_eq!(
        quote_status_response(None, lapsed).status,
        BridgeStatus::Created
    );
}

#[test_all]
fn bridge_status_response_is_created_without_an_order() {
    let response = bridge_status_response(None);
    assert_eq!(response.status, BridgeStatus::Created);
    assert_eq!(response.order_id, None);
    assert_eq!(response.provider_status, None);
}

#[test_all]
fn bridge_status_response_maps_order_statuses() {
    for (wire, expected) in [
        ("processing", BridgeStatus::Pending),
        ("confirming", BridgeStatus::Pending),
        ("bridging", BridgeStatus::Pending),
        ("swapping", BridgeStatus::Pending),
        ("awaiting_approval", BridgeStatus::Pending),
        ("delivering", BridgeStatus::Pending),
        ("unfulfilled", BridgeStatus::Pending),
        ("something_new", BridgeStatus::Pending),
        ("refunding", BridgeStatus::Refunding),
        ("completed", BridgeStatus::Completed),
        ("fallback_delivered", BridgeStatus::Completed),
        ("refunded", BridgeStatus::Refunded),
        ("failed", BridgeStatus::Failed),
        ("expired", BridgeStatus::Expired),
    ] {
        let response = bridge_status_response(Some(&order(wire)));
        assert_eq!(response.status, expected, "{wire}");
    }
}

#[test_all]
fn bridge_status_response_carries_the_order_details() {
    let response = bridge_status_response(Some(&order("completed")));
    assert_eq!(response.provider_status.as_deref(), Some("completed"));
    assert_eq!(response.order_id.as_deref(), Some("ord_1"));
    assert_eq!(response.amount_in, Some(10_000_000));
    assert_eq!(response.amount_out, Some(9_950_000));
    assert_eq!(response.deposit_tx_hash.as_deref(), Some("0xdeposit"));
    assert_eq!(response.delivery_tx_hash.as_deref(), Some("0xdelivery"));
}

#[test_all]
fn bridge_status_response_names_the_delivery_once_completed() {
    let mut delivering = order("delivering");
    delivering.spark_tx_hash = Some("spark-leg".to_string());
    let response = bridge_status_response(Some(&delivering));
    assert_eq!(response.amount_out, None);
    assert_eq!(response.delivery_tx_hash, None);

    // A Spark recipient is paid by the Spark transfer.
    let mut to_spark = order("completed");
    to_spark.destination_chain = Some("spark".to_string());
    to_spark.destination_tx_hash = None;
    to_spark.spark_tx_hash = Some("spark-transfer".to_string());
    let response = bridge_status_response(Some(&to_spark));
    assert_eq!(response.delivery_tx_hash.as_deref(), Some("spark-transfer"));

    // Elsewhere a Spark transfer is an internal leg of the order.
    to_spark.destination_chain = Some("base".to_string());
    let response = bridge_status_response(Some(&to_spark));
    assert_eq!(response.delivery_tx_hash, None);
}

#[test_all]
fn a_lightning_delivery_carries_its_payment_hash_once_completed() {
    let mut to_lightning = order("completed");
    to_lightning.destination_chain = Some("lightning".to_string());
    to_lightning.destination_tx_hash = Some("spark-transfer".to_string());
    to_lightning.lightning_payment_hash = Some("payment-hash".to_string());
    let response = bridge_status_response(Some(&to_lightning));
    assert_eq!(response.delivery_tx_hash.as_deref(), Some("spark-transfer"));
    assert_eq!(
        response.delivery_payment_hash.as_deref(),
        Some("payment-hash")
    );

    let mut delivering = to_lightning.clone();
    delivering.status = OrderStatus::Delivering;
    let response = bridge_status_response(Some(&delivering));
    assert_eq!(response.delivery_payment_hash, None);

    // To another chain the payment hash isn't the delivery's.
    to_lightning.destination_chain = Some("base".to_string());
    let response = bridge_status_response(Some(&to_lightning));
    assert_eq!(response.delivery_payment_hash, None);
}

#[test_all]
fn bridge_route_pairs_keep_both_sides_and_the_limits() {
    let route: RouteWithLimits = serde_json::from_value(serde_json::json!({
        "sourceChain": "tron",
        "sourceAsset": "USDT",
        "destinationChain": "base",
        "destinationAsset": "USDC",
        "source": {
            "chain": "tron", "asset": "USDT", "contractAddress": "TXYZtronUsdt",
            "decimals": 6, "chainId": null,
        },
        "destination": {
            "chain": "base", "asset": "USDC", "contractAddress": "0xUSDC",
            "decimals": 6, "chainId": "8453",
        },
        "limits": { "orderNotionalUsd": { "minCents": "200", "maxCents": "1200000000" } },
    }))
    .unwrap();
    let pair = to_bridge_route_pair(&route);
    assert_eq!(pair.provider, CrossChainProvider::Orchestra);
    assert_eq!(pair.source.chain, "tron");
    assert_eq!(
        pair.source.contract_address.as_deref(),
        Some("TXYZtronUsdt")
    );
    assert_eq!(pair.destination.chain, "base");
    assert_eq!(pair.destination.chain_id.as_deref(), Some("8453"));
    assert_eq!(pair.amount_side, BridgeAmountSide::Destination);
    assert_eq!(pair.limits.and_then(|l| l.min_usd_cents), Some(200));
}

#[test_all]
fn a_native_coin_route_takes_the_amount_in_source_units() {
    let route: RouteWithLimits = serde_json::from_value(serde_json::json!({
        "sourceChain": "lightning",
        "sourceAsset": "BTC",
        "destinationChain": "base",
        "destinationAsset": "ETH",
        "source": {
            "chain": "lightning", "asset": "BTC", "contractAddress": null,
            "decimals": 8, "chainId": null,
        },
        "destination": {
            "chain": "base", "asset": "ETH", "contractAddress": null,
            "decimals": 18, "chainId": "8453",
        },
        "limits": {},
    }))
    .unwrap();
    let pair = to_bridge_route_pair(&route);
    assert_eq!(pair.destination.contract_address, None);
    assert_eq!(pair.amount_side, BridgeAmountSide::Source);
}

#[test_all]
fn a_bitcoin_on_chain_route_lists_its_delivery_floor() {
    let route: RouteWithLimits = serde_json::from_value(serde_json::json!({
        "sourceChain": "lightning",
        "sourceAsset": "BTC",
        "destinationChain": "bitcoin",
        "destinationAsset": "BTC",
        "source": {
            "chain": "lightning", "asset": "BTC", "contractAddress": null,
            "decimals": 8, "chainId": null,
        },
        "destination": {
            "chain": "bitcoin", "asset": "BTC", "contractAddress": null,
            "decimals": 8, "chainId": null,
        },
        "limits": {
            "orderNotionalUsd": { "minCents": "80", "maxCents": "5240000" },
            "exactIn": { "supported": true, "requestAmount": {
                "minAmountSmallest": null, "minUsdCents": "80", "maxUsdCents": "5230000",
            }},
            "constraints": [
                { "id": "order_notional_usd", "leg": "route", "minUsdCents": "80" },
                { "id": "bitcoin_l1_delivery_min", "leg": "destination",
                  "minAmountSmallest": "8530" },
            ],
        },
    }))
    .unwrap();
    let limits = to_bridge_route_pair(&route).limits.unwrap();
    assert_eq!(limits.min_amount, Some(8_530));
    assert_eq!(limits.min_usd_cents, None);
    assert_eq!(limits.max_usd_cents, Some(5_230_000));
}

#[test_all]
fn an_on_chain_bitcoin_delivery_is_its_bitcoin_transaction() {
    let mut to_bitcoin = order("completed");
    to_bitcoin.destination_chain = Some("bitcoin".to_string());
    to_bitcoin.destination_tx_hash = Some("btc-txid".to_string());
    to_bitcoin.spark_tx_hash = Some("spark-leg".to_string());
    let response = bridge_status_response(Some(&to_bitcoin));
    assert_eq!(response.delivery_tx_hash.as_deref(), Some("btc-txid"));

    // The Spark transfer is an internal leg, never the delivery.
    to_bitcoin.destination_tx_hash = None;
    let response = bridge_status_response(Some(&to_bitcoin));
    assert_eq!(response.delivery_tx_hash, None);
}
