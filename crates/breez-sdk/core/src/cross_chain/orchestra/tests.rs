use breez_sdk_common::error::ServiceConnectivityError;
use breez_sdk_common::fiat::{FiatCurrency, Rate};

use flashnet::orchestra::{ModeLimits, RequestAmountLimits, UsdBounds};

use super::*;
use macros::{async_test_all, test_all};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn delivery_method_wire_round_trips_case_insensitively() {
    for chain in [
        DeliveryMethod::Spark,
        DeliveryMethod::Lightning,
        DeliveryMethod::Bitcoin,
    ] {
        assert_eq!(
            delivery_method_from_wire(delivery_method_to_wire(chain)),
            Some(chain)
        );
    }
    assert_eq!(
        delivery_method_from_wire("Lightning"),
        Some(DeliveryMethod::Lightning)
    );
    // A receive route's external source chain is not a delivery method.
    assert_eq!(delivery_method_from_wire("base"), None);
}

/// A `FiatService` that fails every call. The receive-fee builder uses
/// it to exercise the quote-time fallback path.
struct FailingFiat;

#[macros::async_trait]
impl FiatService for FailingFiat {
    async fn fetch_fiat_currencies(&self) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
        Err(ServiceConnectivityError::Other("not used".to_string()))
    }
    async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
        Err(ServiceConnectivityError::Other("upstream down".to_string()))
    }
}

#[async_test_all]
async fn build_receive_conversion_info_pulls_quote_time_and_live_fields() {
    let data = OrchestraSwapData {
        quote_id: "q_xyz".to_string(),
        order_id: Some("ord_xyz".to_string()),
        read_token: Some("rt_xyz".to_string()),
        quote_read_token: None,
        recipient_address: "sp1rcv".to_string(),
        spark_invoice: None,
        paid: false,
        source_chain: "ethereum".to_string(),
        source_asset: "USDC".to_string(),
        source_chain_id: Some("1".to_string()),
        source_contract_address: Some("0xUSDC".to_string()),
        source_decimals: 6,
        destination_chain: "spark".to_string(),
        destination_asset: "BTC".to_string(),
        destination_decimals: 8,
        token_identifier: None,
        amount_in: "100".to_string(),             // quote-time
        expected_amount_out: "50000".to_string(), // quote-time
        fee_amount: Some("250".to_string()),      // quote-time
        fee_asset: Some("USDC".to_string()),
        fee_asset_decimals: Some(6),
        expires_at: 1_700_000_120,
        failure: None,
    };
    let order: Order = serde_json::from_value(serde_json::json!({
        "id": "ord_xyz",
        "status": "completed",
        "type": "order",
        "quoteId": "q_xyz",
        "sourceTxHash": "0xeth-tx",
        "amountOut": "49500", // live
        "sparkTxHash": "spark-tx-hash",
        "createdAt": "now",
        "updatedAt": "now",
    }))
    .unwrap();
    let ConversionInfo::Orchestra {
        order_id,
        quote_id,
        chain,
        asset,
        recipient_address,
        asset_amount_in,
        estimated_out,
        delivered_amount,
        external_tx_hash,
        status,
        fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        ..
    } = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(order_id, "ord_xyz");
    assert_eq!(quote_id, "q_xyz");
    // chain/asset describe the NON-Spark side (source on receive).
    assert_eq!(chain, "ethereum");
    assert_eq!(asset, "USDC");
    assert_eq!(recipient_address, "sp1rcv");
    assert_eq!(asset_amount_in, Some(100));
    assert_eq!(estimated_out, 50_000);
    assert_eq!(delivered_amount, Some(49_500));
    // Receive: the external side is the source.
    assert_eq!(external_tx_hash.as_deref(), Some("0xeth-tx"));
    assert_eq!(status, ConversionStatus::Completed);
    // The fiat lookup fails, so the fee falls back to the quote's,
    // rescaled from the fee asset (6dp) to the source (6dp).
    assert_eq!(fee_amount, Some(250));
    assert_eq!(service_fee_asset.as_deref(), Some("USDC"));
    assert_eq!(service_fee_asset_decimals, Some(6));
}

/// USDB destination: `compute_receive_fee` takes the rescale-and-subtract
/// branch (no fiat lookup needed since source and destination are both
/// USD-stable). Realized fee = `amount_in − rescale(amount_out, dst, src)`.
#[async_test_all]
async fn build_receive_conversion_info_token_destination_realizes_fee_via_rescale() {
    let data = OrchestraSwapData {
        quote_id: "q_usdb".to_string(),
        order_id: Some("ord_usdb".to_string()),
        read_token: Some("rt_usdb".to_string()),
        quote_read_token: None,
        recipient_address: "sp1rcv".to_string(),
        spark_invoice: None,
        paid: false,
        source_chain: "arbitrum".to_string(),
        source_asset: "USDC".to_string(),
        source_chain_id: Some("42161".to_string()),
        source_contract_address: Some("0xUSDC".to_string()),
        source_decimals: 6,
        destination_chain: "spark".to_string(),
        destination_asset: "USDB".to_string(),
        destination_decimals: 6,
        token_identifier: Some(
            "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87".to_string(),
        ),
        amount_in: "1050000".to_string(),
        expected_amount_out: "1000000".to_string(),
        fee_amount: Some("20000".to_string()), // quote-time estimate, superseded on Completed
        fee_asset: Some("USDC".to_string()),
        fee_asset_decimals: Some(6),
        expires_at: 1_700_000_120,
        failure: None,
    };
    let mut order = Order {
        id: "ord_usdb".to_string(),
        status: OrderStatus::Completed,
        kind: Some("order".to_string()),
        quote_id: Some("q_usdb".to_string()),
        source_chain: None,
        source_asset: None,
        source_address: None,
        source_tx_hash: None,
        source_tx_vout: None,
        sweep_tx_hash: None,
        destination_chain: None,
        destination_asset: None,
        destination_address: None,
        destination_tx_hash: None,
        deposit_address: None,
        recipient_address: None,
        amount_in: Some("1050000".to_string()),
        amount_out: Some("1000000".to_string()),
        amount_fiat_usd: None,
        amount_fiat_currency: None,
        spot_usd_per_btc: None,
        fee_bps: None,
        fee_amount: None,
        fee_asset: None,
        rounding_fee_amount: None,
        slippage_bps: None,
        flashnet_request_id: None,
        spark_tx_hash: Some("spark-tx-hash".to_string()),
        lightning_payment_hash: None,
        refund_asset: None,
        refund_amount: None,
        refund_tx_hash: None,
        error_code: None,
        error_message: None,
        total_fee_bps: None,
        total_fee_amount: None,
        created_at: "now".to_string(),
        updated_at: "now".to_string(),
        completed_at: None,
        superseded_by_operation_id: None,
    };
    let info = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await;
    match info {
        ConversionInfo::Orchestra {
            fee_amount,
            service_fee_amount,
            ..
        } => {
            // Realized fee = 1_050_000 - rescale(1_000_000, dst=6, src=6) = 50_000.
            assert_eq!(fee_amount, Some(50_000));
            // Quote-time service_fee is preserved separately.
            assert_eq!(service_fee_amount, Some(20_000));
        }
        _ => panic!("expected Orchestra variant"),
    }

    // If delivered > deposit (shouldn't happen, but guards against
    // silent negative fees), compute_receive_fee falls back to the
    // quote-time estimate rather than producing an underflow.
    order.amount_out = Some("2000000".to_string());
    let info = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await;
    match info {
        ConversionInfo::Orchestra { fee_amount, .. } => {
            assert_eq!(fee_amount, Some(20_000));
        }
        _ => panic!("expected Orchestra variant"),
    }
}

/// Fixed future timestamp pins the conversion so a TZ regression
/// surfaces here, not as a UI bug downstream.
#[test_all]
fn parse_rfc3339_to_unix_seconds_accepts_future_timestamps() {
    let ts = parse_rfc3339_to_unix_seconds("2099-01-01T00:00:00Z").unwrap();
    assert_eq!(ts, 4_070_908_800);
}

/// Malformed input surfaces as a descriptive error, not a panic or a
/// silent zero.
#[test_all]
fn parse_rfc3339_to_unix_seconds_rejects_malformed_input() {
    let err = parse_rfc3339_to_unix_seconds("not-a-date").expect_err("malformed input must fail");
    match err {
        SdkError::Generic(msg) => assert!(msg.contains("invalid expires_at"), "{msg}"),
        other => panic!("expected Generic, got {other:?}"),
    }
}

fn test_route_asset(chain: &str, chain_id: Option<&str>) -> RouteAsset {
    RouteAsset {
        chain: chain.to_string(),
        asset: "USDC".to_string(),
        contract_address: Some("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48".to_string()),
        decimals: 6,
        chain_id: chain_id.map(str::to_string),
    }
}

#[test_all]
fn side_to_pair_passes_through_chain_id() {
    let side = test_route_asset("base", Some("8453"));
    let pair = side_to_route_pair(&side, true);

    assert_eq!(pair.provider, CrossChainProvider::Orchestra);
    assert_eq!(pair.chain, "base");
    assert_eq!(
        pair.chain_id,
        Some("8453".to_string()),
        "chain_id on the route asset should propagate to the pair"
    );
    assert_eq!(pair.asset, "USDC");
    assert_eq!(
        pair.contract_address.as_deref(),
        Some("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48")
    );
    assert_eq!(pair.decimals, 6);
    assert!(pair.exact_out_eligible);
}

#[test_all]
fn side_to_pair_preserves_missing_chain_id() {
    let side = test_route_asset("solana", None);
    let pair = side_to_route_pair(&side, false);

    assert_eq!(
        pair.chain_id, None,
        "chain_id stays None when the route asset doesn't expose one"
    );
    assert!(!pair.exact_out_eligible);
}

// ---- dedupe_routes ----

fn ra(chain: &str, asset: &str, contract: Option<&str>) -> RouteAsset {
    RouteAsset {
        chain: chain.to_string(),
        asset: asset.to_string(),
        contract_address: contract.map(str::to_string),
        decimals: 6,
        chain_id: None,
    }
}

fn route(source: RouteAsset, destination: RouteAsset) -> Route {
    Route {
        source_chain: source.chain.clone(),
        source_asset: source.asset.clone(),
        destination_chain: destination.chain.clone(),
        destination_asset: destination.asset.clone(),
        exact_out_eligible: false,
        source,
        destination,
    }
}

fn no_limits() -> RouteLimits {
    RouteLimits {
        order_notional_usd: None,
        exact_in: None,
        constraints: Vec::new(),
    }
}

/// Attach empty bounds to routes whose test is about route shape alone.
fn unlimited(routes: Vec<Route>) -> Vec<RouteWithLimits> {
    routes
        .into_iter()
        .map(|route| RouteWithLimits {
            route,
            limits: no_limits(),
        })
        .collect()
}

// ---- to_route_limits / per-asset bounds ----

/// Shaped after a live `/limits` entry: Orchestra publishes the USD band on
/// both the route and the `exactIn` leg, and a base-unit floor only on the
/// legs that have one.
fn limits(min_amount: Option<&str>, min_usd: &str, max_usd: &str) -> RouteLimits {
    RouteLimits {
        order_notional_usd: Some(UsdBounds {
            min_cents: Some(min_usd.to_string()),
            max_cents: Some(max_usd.to_string()),
        }),
        exact_in: Some(ModeLimits {
            supported: true,
            request_amount: Some(RequestAmountLimits {
                min_amount_smallest: min_amount.map(str::to_string),
                max_amount_smallest: None,
                min_usd_cents: Some(min_usd.to_string()),
                max_usd_cents: Some(max_usd.to_string()),
            }),
        }),
        constraints: Vec::new(),
    }
}

#[test_all]
fn to_route_limits_reads_both_denominations() {
    let parsed = to_route_limits(&limits(Some("1200"), "80", "8980000"))
        .expect("published bounds should survive");
    assert_eq!(parsed.min_amount, Some(1200));
    assert_eq!(parsed.max_amount, None);
    assert_eq!(parsed.min_usd_cents, Some(80));
    assert_eq!(parsed.max_usd_cents, Some(8_980_000));
}

#[test_all]
fn to_route_limits_falls_back_to_the_route_level_usd_band() {
    // No `exactIn` leg: the route-level notional band still applies.
    let mut raw = limits(None, "500", "1200000000");
    raw.exact_in = None;
    let parsed = to_route_limits(&raw).expect("route-level band should survive");
    assert_eq!(parsed.min_usd_cents, Some(500));
    assert_eq!(parsed.max_usd_cents, Some(1_200_000_000));
    assert_eq!(parsed.min_amount, None);
}

#[test_all]
fn to_route_limits_is_none_when_nothing_is_published() {
    assert!(to_route_limits(&no_limits()).is_none());
}

#[test_all]
fn to_route_limits_drops_unparseable_values() {
    let mut raw = limits(Some("not-a-number"), "80", "8980000");
    raw.order_notional_usd = None;
    let parsed = to_route_limits(&raw).expect("the USD band should still survive");
    assert_eq!(parsed.min_amount, None, "garbage must not fail discovery");
    assert_eq!(parsed.min_usd_cents, Some(80));
}

#[test_all]
fn dedupe_routes_keeps_bounds_per_spark_asset() {
    // Live shape: the same external endpoint carries a sats dust floor when
    // moved as BTC and none when moved as a token.
    let usdb = "btkn1usdb_contract";
    let routes = vec![
        RouteWithLimits {
            route: route(
                ra("spark", "BTC", None),
                ra("tron", "USDT", Some("TXYZtronUsdt")),
            ),
            limits: limits(Some("1200"), "80", "8980000"),
        },
        RouteWithLimits {
            route: route(
                ra("spark", "USDB", Some(usdb)),
                ra("tron", "USDT", Some("TXYZtronUsdt")),
            ),
            limits: limits(None, "80", "8980000"),
        },
    ];

    let pairs = dedupe_routes(&routes, true, None, None);

    assert_eq!(pairs.len(), 1);
    let pair = &pairs[0];
    let btc = pair
        .limits_for(&SparkAsset::Bitcoin)
        .expect("BTC publishes bounds");
    assert_eq!(btc.min_amount, Some(1200), "sats dust floor");
    let token = pair
        .limits_for(&SparkAsset::Token {
            token_identifier: usdb.to_string(),
        })
        .expect("token publishes bounds");
    assert_eq!(token.min_amount, None, "token has no dust floor");
    assert_eq!(token.min_usd_cents, Some(80));
}

#[test_all]
fn attach_route_limits_fills_in_the_published_bound() {
    let pairs = dedupe_routes(
        &[RouteWithLimits {
            route: route(
                ra("spark", "BTC", None),
                ra("tron", "USDT", Some("TXYZtronUsdt")),
            ),
            limits: limits(Some("1200"), "80", "8980000"),
        }],
        true,
        None,
        None,
    );

    let enriched = attach_route_limits(
        SdkError::cross_chain_amount_out_of_range("Amount too small".to_string(), true, None, None),
        &pairs[0],
        &SparkAsset::Bitcoin,
    );

    let SdkError::CrossChainAmountOutOfRange {
        bound_amount,
        bound_usd_cents,
        ..
    } = enriched
    else {
        panic!("variant must be preserved");
    };
    assert_eq!(bound_amount, Some(1200));
    assert_eq!(bound_usd_cents, Some(80));
}

#[test_all]
fn attach_route_limits_leaves_other_errors_alone() {
    let pairs = dedupe_routes(
        &unlimited(vec![route(
            ra("spark", "BTC", None),
            ra("tron", "USDT", Some("TXYZtronUsdt")),
        )]),
        true,
        None,
        None,
    );
    let untouched = attach_route_limits(
        SdkError::NetworkError("boom".to_string()),
        &pairs[0],
        &SparkAsset::Bitcoin,
    );
    assert!(matches!(untouched, SdkError::NetworkError(_)));
}

#[test_all]
fn dedupe_routes_keeps_bounds_on_the_receive_side_too() {
    // On receive the Spark side is the destination, so the bounds land on
    // the Spark-side asset even though Orchestra quotes them against the
    // external source leg.
    let routes = vec![RouteWithLimits {
        route: route(
            ra("arbitrum", "USDC", Some("0xUSDC")),
            ra("spark", "USDB", Some("btkn1usdb")),
        ),
        limits: limits(None, "80", "8980000"),
    }];

    let pairs = dedupe_routes(&routes, false, None, None);

    assert_eq!(pairs.len(), 1);
    assert_eq!(
        pairs[0].chain, "arbitrum",
        "the pair names the external side"
    );
    let bounds = pairs[0]
        .limits_for(&SparkAsset::Token {
            token_identifier: "btkn1usdb".to_string(),
        })
        .expect("bounds keyed by the Spark-side asset");
    assert_eq!(bounds.min_usd_cents, Some(80));
}

#[test_all]
fn dedupe_routes_accumulates_source_variants() {
    // Same external endpoint (tron/USDT) fronted by two Spark sources
    // (BTC and a USDB token). Caller should see one pair with both
    // variants in `accepted_assets`.
    let usdb_contract = "btkn1usdb_contract";
    let routes = vec![
        route(
            ra("spark", "BTC", None),
            ra("tron", "USDT", Some("TXYZtronUsdt")),
        ),
        route(
            ra("spark", "USDB", Some(usdb_contract)),
            ra("tron", "USDT", Some("TXYZtronUsdt")),
        ),
    ];

    let pairs = dedupe_routes(&unlimited(routes), true, None, None);

    assert_eq!(
        pairs.len(),
        1,
        "same external endpoint must dedup to one pair"
    );
    let p = &pairs[0];
    assert_eq!(p.chain, "tron");
    assert_eq!(p.asset, "USDT");
    assert!(p.accepts_asset(&SparkAsset::Bitcoin));
    assert!(p.accepts_asset(&SparkAsset::Token {
        token_identifier: usdb_contract.to_string(),
    }));
    // A Spark-sourced send reports Spark as the delivery method.
    assert_eq!(p.delivery_methods, vec![DeliveryMethod::Spark]);
}

#[test_all]
fn dedupe_routes_accumulates_buy_source_chains() {
    // One buy destination (base/USDC) reachable from both a Lightning and a
    // Bitcoin source dedups to a single pair listing both delivery methods.
    let routes = vec![
        route(
            ra("lightning", "BTC", None),
            ra("base", "USDC", Some("0xUSDC")),
        ),
        route(
            ra("bitcoin", "BTC", None),
            ra("base", "USDC", Some("0xUSDC")),
        ),
    ];

    let pairs = dedupe_routes(&unlimited(routes), true, None, None);

    assert_eq!(pairs.len(), 1);
    let p = &pairs[0];
    assert!(p.delivery_methods.contains(&DeliveryMethod::Lightning));
    assert!(p.delivery_methods.contains(&DeliveryMethod::Bitcoin));
    assert_eq!(p.delivery_methods.len(), 2);
}

#[test_all]
fn dedupe_routes_receive_delivery_method_is_spark() {
    // Receiving into Spark reports Spark as the delivery method, not the
    // external source chain.
    let routes = vec![route(
        ra("base", "USDC", Some("0xUSDC")),
        ra("spark", "BTC", None),
    )];

    let pairs = dedupe_routes(&unlimited(routes), false, None, None);

    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].delivery_methods, vec![DeliveryMethod::Spark]);
}

#[test_all]
fn dedupe_routes_receive_delivery_method_is_lightning() {
    let routes = vec![route(
        ra("solana", "USDT", Some("Es9vMFrz")),
        ra("lightning", "BTC", None),
    )];

    let pairs = dedupe_routes(&unlimited(routes), false, None, None);

    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].delivery_methods, vec![DeliveryMethod::Lightning]);
    assert!(pairs[0].accepts_asset(&SparkAsset::Bitcoin));
}

#[test_all]
fn dedupe_routes_drops_local_rail_external_side() {
    let routes = vec![
        route(
            ra("spark", "USDB", Some("btkn1usdb")),
            ra("lightning", "BTC", None),
        ),
        route(ra("bitcoin", "BTC", None), ra("lightning", "BTC", None)),
        route(
            ra("base", "USDC", Some("0xUSDC")),
            ra("lightning", "BTC", None),
        ),
    ];

    let pairs = dedupe_routes(&unlimited(routes), false, None, None);

    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].chain, "base");
}

#[test_all]
fn dedupe_routes_separates_different_endpoints() {
    let routes = vec![
        route(ra("spark", "BTC", None), ra("tron", "USDT", Some("TXYZ1"))),
        route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xABC"))),
    ];

    let pairs = dedupe_routes(&unlimited(routes), true, None, None);

    assert_eq!(pairs.len(), 2);
    // Insertion order preserved.
    assert_eq!(pairs[0].chain, "tron");
    assert_eq!(pairs[0].asset, "USDT");
    assert_eq!(pairs[1].chain, "base");
    assert_eq!(pairs[1].asset, "USDC");
}

#[test_all]
fn dedupe_routes_applies_contract_filter() {
    let routes = vec![
        route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA"))),
        route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xBBB"))),
    ];

    let pairs = dedupe_routes(&unlimited(routes), true, None, Some("0xBBB"));

    assert_eq!(pairs.len(), 1, "contract filter narrows the result set");
    assert_eq!(pairs[0].contract_address.as_deref(), Some("0xBBB"));
}

#[test_all]
fn dedupe_routes_receive_swaps_spark_side() {
    // For receives, the non-Spark side is the *source* and the Spark
    // side is the *destination*. The same dedup logic should group
    // by the source side.
    let routes = vec![
        route(ra("base", "USDC", Some("0xABC")), ra("spark", "BTC", None)),
        route(
            ra("base", "USDC", Some("0xABC")),
            ra("spark", "USDB", Some("btkn1usdb")),
        ),
    ];

    let pairs = dedupe_routes(&unlimited(routes), false, None, None);

    assert_eq!(pairs.len(), 1, "receive dedup groups by source side");
    assert_eq!(pairs[0].chain, "base");
    assert!(pairs[0].accepts_asset(&SparkAsset::Bitcoin));
    assert!(pairs[0].accepts_asset(&SparkAsset::Token {
        token_identifier: "btkn1usdb".to_string(),
    }));
}

// ---- route_passes_filters ----

#[test_all]
fn route_passes_filters_accepts_when_both_filters_none() {
    let r = route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA")));
    assert!(route_passes_filters(&r, true, None, None));
}

#[test_all]
fn route_passes_filters_contract_filter_rejects_mismatch() {
    let r = route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA")));
    assert!(!route_passes_filters(&r, true, None, Some("0xBBB")));
    assert!(route_passes_filters(&r, true, None, Some("0xAAA")));
}

#[test_all]
fn route_passes_filters_family_filter_evm_matches_via_contract_address() {
    // EVM family matches when the contract_address parses as EVM hex.
    let r = route(
        ra("spark", "BTC", None),
        ra(
            "arbitrum",
            "USDT",
            Some("0x1234567890123456789012345678901234567890"),
        ),
    );
    assert!(route_passes_filters(
        &r,
        true,
        Some(CrossChainAddressFamily::Evm),
        None
    ));
}

#[test_all]
fn route_passes_filters_family_filter_evm_matches_a_token_by_its_chain_id() {
    // HyperCore names USDC by index, not by an EVM address.
    let hypercore_usdc = RouteAsset {
        chain_id: Some("1337".to_string()),
        ..ra(
            "hypercore",
            "USDC",
            Some("0x00000000000000000000000000000000"),
        )
    };
    let r = route(ra("spark", "BTC", None), hypercore_usdc);
    let evm = Some(CrossChainAddressFamily::Evm);
    assert!(route_passes_filters(&r, true, evm, None));
    assert!(!route_passes_filters(
        &r,
        true,
        Some(CrossChainAddressFamily::Solana),
        None
    ));

    // A native coin is matched by its chain's name alone.
    let base_eth = RouteAsset {
        chain_id: Some("8453".to_string()),
        ..ra("base", "ETH", None)
    };
    assert!(!route_passes_filters(
        &route(ra("lightning", "BTC", None), base_eth),
        true,
        evm,
        None
    ));
}

#[test_all]
fn route_passes_filters_family_filter_rejects_wrong_family() {
    // Tron chain shouldn't match Solana family.
    let r = route(
        ra("spark", "BTC", None),
        ra("tron", "USDT", Some("TXYZtronUsdt")),
    );
    assert!(!route_passes_filters(
        &r,
        true,
        Some(CrossChainAddressFamily::Solana),
        None
    ));
}

#[test_all]
fn route_passes_filters_rejects_same_chain_route() {
    // Orchestra advertises on-Spark AMM swaps (spark→spark) alongside
    // cross-chain bridges; those must not appear in the receive list.
    let r = route(
        ra(
            "spark",
            "USDB",
            Some("btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87"),
        ),
        ra("spark", "BTC", None),
    );
    assert!(!route_passes_filters(&r, false, None, None));
    assert!(!route_passes_filters(&r, true, None, None));
}

#[test_all]
fn route_passes_filters_both_filters_must_match() {
    let r = route(
        ra("spark", "BTC", None),
        ra(
            "arbitrum",
            "USDT",
            Some("0x1234567890123456789012345678901234567890"),
        ),
    );
    // Family matches but contract doesn't → reject.
    assert!(!route_passes_filters(
        &r,
        true,
        Some(CrossChainAddressFamily::Evm),
        Some("0xdeadbeef")
    ));
    // Both match → accept.
    assert!(route_passes_filters(
        &r,
        true,
        Some(CrossChainAddressFamily::Evm),
        Some("0x1234567890123456789012345678901234567890")
    ));
}

// ---- with_orchestra_info ----

fn dummy_payment(method: crate::PaymentMethod, details: PaymentDetails) -> crate::Payment {
    crate::Payment {
        id: "p1".to_string(),
        payment_type: crate::PaymentType::Send,
        status: crate::PaymentStatus::Completed,
        amount: 1_000,
        fees: 0,
        timestamp: 100,
        method,
        details: Some(details),
        conversion_details: None,
    }
}

#[test_all]
fn with_orchestra_info_injects_into_spark_details_and_preserves_status() {
    let original_details = PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: None,
        conversion_info: None,
    };
    let payment = dummy_payment(crate::PaymentMethod::Spark, original_details);
    let info = orchestra_info("ord1", "q1");

    let out = payment_with_conversion_info(payment, Some(info));

    // Status reflects the local Spark transfer (already settled by the
    // time we reach the fallback); cross-chain pending lives in
    // conversion_info.status.
    assert_eq!(out.status, crate::PaymentStatus::Completed);
    assert!(matches!(
        out.details,
        Some(PaymentDetails::Spark {
            conversion_info: Some(ConversionInfo::Orchestra { .. }),
            ..
        })
    ));
}

#[test_all]
fn with_orchestra_info_preserves_spark_invoice_and_htlc_details() {
    // Defensive: invoice_details / htlc_details on Spark payments must
    // not be wiped by the override.
    let original_details = PaymentDetails::Spark {
        invoice_details: Some(crate::SparkInvoicePaymentDetails {
            description: Some("preserved".to_string()),
            invoice: "inv".to_string(),
        }),
        htlc_details: None,
        conversion_info: None,
    };
    let payment = dummy_payment(crate::PaymentMethod::Spark, original_details);

    let out = payment_with_conversion_info(payment, None);

    if let Some(PaymentDetails::Spark {
        invoice_details, ..
    }) = out.details
    {
        assert_eq!(
            invoice_details.and_then(|d| d.description).as_deref(),
            Some("preserved")
        );
    } else {
        panic!("expected Spark details");
    }
}

#[test_all]
fn with_orchestra_info_injects_into_token_details_and_preserves_metadata() {
    let original_details = PaymentDetails::Token {
        metadata: crate::PaymentTokenMetadata {
            identifier: "btkn1usdb".to_string(),
            issuer_public_key: "issuer".to_string(),
            name: "Bitcoin USD".to_string(),
            ticker: "USDB".to_string(),
            decimals: 6,
            max_supply: 0,
            is_freezable: true,
        },
        tx_hash: "hash".to_string(),
        tx_type: crate::TokenTransactionType::Transfer,
        invoice_details: None,
        conversion_info: None,
    };
    let payment = dummy_payment(crate::PaymentMethod::Token, original_details);
    let info = orchestra_info("ord1", "q1");

    let out = payment_with_conversion_info(payment, Some(info));

    // Top-level status reflects the local Token transfer.
    assert_eq!(out.status, crate::PaymentStatus::Completed);
    if let Some(PaymentDetails::Token {
        metadata,
        conversion_info,
        ..
    }) = out.details
    {
        // Real metadata fetched via the shared helper is preserved.
        assert_eq!(metadata.ticker, "USDB");
        assert_eq!(metadata.decimals, 6);
        assert!(matches!(
            conversion_info,
            Some(ConversionInfo::Orchestra { .. })
        ));
    } else {
        panic!("expected Token details");
    }
}

// ---- apply_terminal_status ----

#[test_all]
fn a_spark_deposit_is_named_by_the_payment_id() {
    let payment = dummy_payment(
        crate::PaymentMethod::Spark,
        PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        },
    );
    assert_eq!(
        deposit_submit_identity(&payment),
        Some(("p1".to_string(), true))
    );
}

#[test_all]
fn a_token_deposit_is_named_by_its_transaction_hash() {
    // Not the payment id, which carries the output index: the server keyed
    // the deposit on the hash alone.
    let mut payment = dummy_payment(
        crate::PaymentMethod::Token,
        PaymentDetails::Token {
            metadata: crate::PaymentTokenMetadata {
                identifier: "token123".to_string(),
                issuer_public_key: "02abcdef".to_string(),
                name: "Test Token".to_string(),
                ticker: "TTK".to_string(),
                decimals: 6,
                max_supply: 0,
                is_freezable: false,
            },
            tx_hash: "abc123".to_string(),
            tx_type: crate::TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        },
    );
    payment.id = "abc123:0".to_string();
    assert_eq!(
        deposit_submit_identity(&payment),
        Some(("abc123".to_string(), false))
    );
}

#[test_all]
fn a_recovered_order_replaces_the_empty_one() {
    let info = orchestra_info("", "q1");
    let updated =
        with_submitted_order(&info, "ord9".to_string(), Some("rt_new".to_string())).unwrap();
    let ConversionInfo::Orchestra {
        order_id,
        read_token,
        quote_id,
        estimated_out,
        status,
        ..
    } = updated
    else {
        panic!("not an Orchestra conversion");
    };
    assert_eq!(order_id, "ord9");
    assert_eq!(read_token.as_deref(), Some("rt_new"));
    // Everything else is carried, not rebuilt.
    assert_eq!(quote_id, "q1");
    assert_eq!(estimated_out, 1_000_000);
    assert_eq!(status, ConversionStatus::Pending);
}

#[test_all]
fn a_recovered_order_survives_the_terminal_update() {
    // The terminal update rebuilds the conversion from what it is handed,
    // so handing it the pre-submit one writes the empty order id back over
    // the recovered one.
    let info = orchestra_info("", "q1");
    let recovered =
        with_submitted_order(&info, "ord9".to_string(), Some("rt".to_string())).unwrap();
    let resp = status_response(OrderStatus::Completed, Some("969311"));

    let metadata = apply_terminal_status(&recovered, &resp).expect("terminal");
    let Some(ConversionInfo::Orchestra {
        order_id,
        read_token,
        delivered_amount,
        status,
        ..
    }) = metadata.conversion_info
    else {
        panic!("not an Orchestra conversion");
    };
    assert_eq!(order_id, "ord9");
    assert_eq!(read_token.as_deref(), Some("rt"));
    assert_eq!(delivered_amount, Some(969_311));
    assert_eq!(status, ConversionStatus::Completed);
}

#[test_all]
fn a_stale_credential_is_dropped_but_the_order_kept() {
    // Only the token lapses across an expiry, and a fresh one is minted
    // against the same order.
    let mut info = orchestra_info("ord9", "q1");
    if let ConversionInfo::Orchestra { read_token, .. } = &mut info {
        *read_token = Some("expired".to_string());
    }

    let updated = without_read_token(&info).unwrap();
    let ConversionInfo::Orchestra {
        order_id,
        read_token,
        ..
    } = updated
    else {
        panic!("not an Orchestra conversion");
    };
    assert_eq!(order_id, "ord9");
    assert!(read_token.is_none());
}

#[test_all]
fn only_a_rejected_token_drops_the_token() {
    // A transport failure or a 5xx says nothing about the token, and
    // discarding it there would resubmit on every unrelated blip.
    assert!(is_invalid_read_token(&FlashnetError::Network {
        reason: "Read-token is malformed, expired, or not bound to this order and key.".to_string(),
        code: Some(403),
    }));
    for code in [400, 401, 404, 429, 500, 503] {
        assert!(
            !is_invalid_read_token(&FlashnetError::Network {
                reason: "no".to_string(),
                code: Some(code),
            }),
            "{code} should not drop the token"
        );
    }
    assert!(!is_invalid_read_token(&FlashnetError::Generic(
        "boom".to_string()
    )));
}

/// `/v1/orchestration/quote` for a $50 spark/USDB send to external USDC,
/// with the fee fields the SDK reads.
fn usdb_send_quote(
    rounding: &str,
    total: &str,
    fee_asset_details: Option<serde_json::Value>,
) -> QuoteResponse {
    let mut json = serde_json::json!({
        "quoteId": "q_1", "depositAddress": "spark1dep", "amountIn": "50000000",
        "estimatedOut": "49850000", "feeAmount": "50000", "appFeeAmount": "49950",
        "roundingFeeAmount": rounding, "totalFeeAmount": total, "feeAsset": "USDC",
        "feeBps": 10, "route": ["USDB", "USDC"], "expiresAt": "2026-09-23T07:08:28.560Z",
    });
    if let Some(details) = fee_asset_details {
        json["feeAssetDetails"] = details;
    }
    serde_json::from_value(json).unwrap()
}

fn solana_usdc_details() -> serde_json::Value {
    serde_json::json!({
        "chain": "solana", "asset": "USDC", "decimals": 6,
        "contractAddress": "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
        "chainId": "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp",
    })
}

#[test_all]
fn fee_denomination_maps_btc_to_sats() {
    let mut quote = usdb_send_quote("0", "57", None);
    quote.fee_asset = "BTC".to_string();
    assert_eq!(fee_denomination(&quote), (None, None));
}

#[test_all]
fn fee_denomination_reads_decimals_from_fee_asset_details() {
    let quote = usdb_send_quote("5930", "105880", Some(solana_usdc_details()));
    assert_eq!(
        fee_denomination(&quote),
        (Some("USDC".to_string()), Some(6))
    );
    let quote = usdb_send_quote("5930", "105880", None);
    assert_eq!(fee_denomination(&quote), (Some("USDC".to_string()), None));
}

#[test_all]
fn service_fee_rescales_rounding_reported_in_bsc_units() {
    // Live BSC quote: 50000 + 5119000000000000 + 49950. The rounding fee is
    // 0.005119 USDC at the destination's 18dp.
    let quote = usdb_send_quote(
        "5119000000000000",
        "5119000000099950",
        Some(solana_usdc_details()),
    );
    assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 105_069);
}

#[test_all]
fn service_fee_rescales_rounding_reported_in_hypercore_units() {
    // Live HyperCore quote: 50000 + 882300 + 49950, rounding at 8dp.
    let quote = usdb_send_quote("882300", "982250", Some(solana_usdc_details()));
    assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 108_773);
}

#[test_all]
fn service_fee_keeps_total_when_rounding_is_already_in_fee_units() {
    // A 6dp destination, and a BSC quote once the rounding fee is in
    // `feeAsset` units: both already sum correctly.
    let details = Some(solana_usdc_details());
    let quote = usdb_send_quote("5930", "316577", details.clone());
    assert_eq!(service_fee_from_quote(&quote, "USDC", 6).unwrap(), 316_577);
    let quote = usdb_send_quote("5034", "104984", details);
    assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 104_984);
}

#[test_all]
fn service_fee_keeps_a_corrected_total_with_raw_rounding() {
    // Upstream fixes `totalFeeAmount` but keeps `roundingFeeAmount` in
    // destination units: the total no longer contains the raw value.
    let details = Some(solana_usdc_details());
    let quote = usdb_send_quote("882300", "108773", details.clone());
    assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 108_773);
    let quote = usdb_send_quote("5119000000000000", "105069", details);
    assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 105_069);
}

#[test_all]
fn service_fee_rescales_rounding_alongside_other_components() {
    let mut quote = usdb_send_quote(
        "5119000000000000",
        "5119000000360597",
        Some(solana_usdc_details()),
    );
    quote.network_cost_amount = Some("260647".to_string());
    assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 365_716);
}

#[test_all]
fn service_fee_keeps_total_with_an_unknown_component() {
    // The components don't add up to the total, so the raw rounding may
    // not be in it.
    let quote = usdb_send_quote(
        "5119000000000000",
        "5119000000360597",
        Some(solana_usdc_details()),
    );
    assert_eq!(
        service_fee_from_quote(&quote, "USDC", 18).unwrap(),
        5_119_000_000_360_597
    );
}

#[test_all]
fn service_fee_keeps_total_for_a_btc_destination() {
    // Sats are not cents, so a BTC destination's rounding isn't rescaled
    // at par even when it looks like the bug.
    let quote = usdb_send_quote("882300", "982250", Some(solana_usdc_details()));
    assert_eq!(service_fee_from_quote(&quote, "BTC", 8).unwrap(), 982_250);
}

#[test_all]
fn service_fee_keeps_total_on_an_unparseable_component() {
    let details = Some(solana_usdc_details());
    let quote = usdb_send_quote("0.0", "982250", details.clone());
    assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 982_250);
    let mut quote = usdb_send_quote("882300", "982250", details);
    quote.network_cost_amount = Some(String::new());
    assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 982_250);
}

#[test_all]
fn service_fee_keeps_total_without_fee_decimals_or_for_sats() {
    let quote = usdb_send_quote("5119000000000000", "5119000000099950", None);
    assert_eq!(
        service_fee_from_quote(&quote, "USDC", 18).unwrap(),
        5_119_000_000_099_950
    );

    let mut quote = usdb_send_quote("0", "57", Some(solana_usdc_details()));
    quote.fee_asset = "BTC".to_string();
    assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 57);
}

fn receive_estimate(fee_asset_details: Option<serde_json::Value>) -> EstimateResponse {
    let mut json = serde_json::json!({
        "estimatedOut": "57525", "feeAmount": "49855", "feeBps": 10,
        "totalFeeAmount": "49855", "feeAsset": "USDC", "route": ["USDC", "USDB", "BTC"],
    });
    if let Some(details) = fee_asset_details {
        json["feeAssetDetails"] = details;
    }
    serde_json::from_value(json).unwrap()
}

#[test_all]
fn base_fee_pad_rescales_to_source_decimals() {
    // bsc/USDC deposits are 18dp, the fee is USDC on Solana at 6dp.
    let estimate = receive_estimate(Some(solana_usdc_details()));
    assert_eq!(
        base_fee_pad(&estimate, "USDC", 18).unwrap(),
        49_855_000_000_000_000
    );
    assert_eq!(base_fee_pad(&estimate, "USDC", 6).unwrap(), 49_855);
}

#[test_all]
fn base_fee_pad_without_details_or_in_another_asset() {
    let estimate = receive_estimate(None);
    assert_eq!(base_fee_pad(&estimate, "USDC", 18).unwrap(), 49_855);
    assert_eq!(base_fee_pad(&estimate, "USDT", 18).unwrap(), 0);
}

fn completed_receive_order() -> Order {
    serde_json::from_value(serde_json::json!({
        "id": "ord_bsc", "status": "completed", "sparkTxHash": "spark-tx-hash",
        "createdAt": "now", "updatedAt": "now",
    }))
    .unwrap()
}

fn bsc_receive_data() -> OrchestraSwapData {
    OrchestraSwapData {
        source_chain: "bsc".to_string(),
        source_asset: "USDT".to_string(),
        source_chain_id: Some("56".to_string()),
        source_contract_address: Some("0x55d398326f99059ff775485246999027b3197955".to_string()),
        source_decimals: 18,
        amount_in: "50000000000000000000".to_string(),
        fee_amount: Some("49855".to_string()),
        ..receive_swap_data()
    }
}

#[async_test_all]
async fn receive_conversion_info_labels_fee_with_the_fee_asset() {
    // The order has no `amountOut`, so the realized fee cannot be computed
    // and the quote fee (USDC at 6dp) is rescaled to the 18dp source.
    let info = build_orchestra_receive_conversion_info(
        &bsc_receive_data(),
        &completed_receive_order(),
        &FailingFiat,
    )
    .await;
    let ConversionInfo::Orchestra {
        asset,
        asset_decimals,
        fee_amount,
        service_fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        ..
    } = info
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(asset, "USDT");
    assert_eq!(asset_decimals, 18);
    assert_eq!(fee_amount, Some(49_855_000_000_000_000));
    assert_eq!(service_fee_amount, Some(49_855));
    assert_eq!(service_fee_asset.as_deref(), Some("USDC"));
    assert_eq!(service_fee_asset_decimals, Some(6));
}

#[async_test_all]
async fn receive_conversion_info_for_a_row_without_the_fee_asset() {
    let data = OrchestraSwapData {
        fee_asset: None,
        fee_asset_decimals: None,
        ..bsc_receive_data()
    };
    let info =
        build_orchestra_receive_conversion_info(&data, &completed_receive_order(), &FailingFiat)
            .await;
    let ConversionInfo::Orchestra {
        fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        ..
    } = info
    else {
        panic!("expected Orchestra variant");
    };
    // The fee's units are unknown, so it isn't reported in source units.
    assert_eq!(fee_amount, None);
    assert_eq!(service_fee_asset.as_deref(), Some("USDT"));
    assert_eq!(service_fee_asset_decimals, None);
}

fn receive_swap_data() -> OrchestraSwapData {
    OrchestraSwapData {
        quote_id: "q_xyz".to_string(),
        order_id: None,
        read_token: None,
        quote_read_token: None,
        recipient_address: "sp1rcv".to_string(),
        spark_invoice: None,
        paid: false,
        source_chain: "ethereum".to_string(),
        source_asset: "USDC".to_string(),
        source_chain_id: Some("1".to_string()),
        source_contract_address: Some("0xUSDC".to_string()),
        source_decimals: 6,
        destination_chain: "spark".to_string(),
        destination_asset: "BTC".to_string(),
        destination_decimals: 8,
        token_identifier: None,
        amount_in: "100".to_string(),
        expected_amount_out: "50000".to_string(),
        fee_amount: Some("250".to_string()),
        fee_asset: Some("USDC".to_string()),
        fee_asset_decimals: Some(6),
        expires_at: 1_700_000_120,
        failure: None,
    }
}

fn stored_receive_row(data: &OrchestraSwapData) -> crate::StoredCrossChainSwap {
    crate::StoredCrossChainSwap {
        provider: super::storage_adapter::PROVIDER_TAG_ORCHESTRA.to_string(),
        id: data.quote_id.clone(),
        is_terminal: false,
        updated_at: 0,
        data: serde_json::to_string(data).unwrap(),
        secrets: String::new(),
    }
}

#[test_all]
fn a_rate_limit_is_not_read_as_a_missing_deposit() {
    // The probe treats 4xx as "the deposit isn't there yet", but a 429 is
    // the provider throttling us and deserves a louder log.
    for code in [400, 404] {
        assert!(
            is_expected_no_deposit_error(&FlashnetError::Network {
                reason: "invalid_tx_hash".to_string(),
                code: Some(code),
            }),
            "{code} should read as no deposit yet"
        );
    }
    assert!(is_expected_no_deposit_error(
        &FlashnetError::InvalidRequest {
            reason: "No deposit found".to_string(),
            code: 400,
        }
    ));
    // A rejected key or read token is not a quote waiting on its deposit,
    // and must not log at debug as one.
    for code in [401, 403, 429, 500, 503] {
        assert!(
            !is_expected_no_deposit_error(&FlashnetError::Network {
                reason: "throttled".to_string(),
                code: Some(code),
            }),
            "{code} should surface as a provider issue"
        );
    }
}

#[test_all]
fn an_expired_quote_is_probed_on_the_slower_clock() {
    // A live quote never reaches the backoff: it is probed every tick.
    let mut data = receive_swap_data();
    data.expires_at = u64::MAX;
    assert!(!is_past_quote_expiry(&data));

    data.expires_at = 1_000;
    assert!(is_past_quote_expiry(&data));

    // A quote the clock has never seen is due at once: a restart drops the
    // clock, and one probe per row is the price of not persisting it.
    assert!(is_probe_due_at(None, 1_000));

    // Otherwise, only once the window since the last probe has elapsed.
    assert!(!is_probe_due_at(
        Some(1_000),
        1_000 + RECEIVE_EXPIRED_PROBE_SECS - 1
    ));
    assert!(is_probe_due_at(
        Some(1_000),
        1_000 + RECEIVE_EXPIRED_PROBE_SECS
    ));
}

#[test_all]
fn a_pass_visits_live_then_least_recently_checked_rows() {
    let now = 10_000;
    let row = |quote_id: &str, expires_at: u64| {
        let mut data = receive_swap_data();
        data.quote_id = quote_id.to_string();
        data.expires_at = expires_at;
        data
    };
    let rows = [
        row("q_checked_long_ago", 1_000),
        row("q_checked_recently", 2_000),
        row("q_live", now + 60),
        row("q_unchecked_old", 3_000),
        row("q_unchecked_new", 4_000),
    ];
    let mut probe_clock = HashMap::new();
    probe_clock.insert("q_checked_long_ago".to_string(), 5_000);
    probe_clock.insert("q_checked_recently".to_string(), 9_000);
    probe_clock.insert("q_live".to_string(), 9_990);

    let mut ordered: Vec<_> = rows.iter().collect();
    ordered.sort_by_key(|data| receive_poll_priority(data, &probe_clock, now));
    let ids: Vec<_> = ordered.iter().map(|d| d.quote_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "q_live",
            "q_unchecked_new",
            "q_unchecked_old",
            "q_checked_long_ago",
            "q_checked_recently",
        ]
    );
}

#[test_all]
fn only_order_not_found_reads_as_a_quote_without_a_deposit() {
    let err = |reason: &str, code| FlashnetError::Network {
        reason: reason.to_string(),
        code: Some(code),
    };
    assert!(is_quote_not_ordered_error(&err("Order not found", 404)));
    assert!(is_quote_not_ordered_error(&FlashnetError::InvalidRequest {
        reason: "Order not found".to_string(),
        code: 404,
    }));
    // A 404 for anything else is a misrouted request, not a missing deposit.
    assert!(!is_quote_not_ordered_error(&err("Not Found", 404)));
    assert!(!is_quote_not_ordered_error(&err("Order not found", 400)));
}

#[test_all]
fn only_a_429_reads_as_throttling() {
    assert!(is_rate_limited(&FlashnetError::Network {
        reason: "Too many requests from this client".to_string(),
        code: Some(429),
    }));
    for code in [400, 403, 500] {
        assert!(!is_rate_limited(&FlashnetError::Network {
            reason: "other".to_string(),
            code: Some(code),
        }));
    }
}

#[test_all]
fn a_probe_clock_entry_dies_with_its_row() {
    let mut probe_clock = HashMap::new();
    record_probe(&mut probe_clock, "q_live");
    record_probe(&mut probe_clock, "q_gone");

    let mut live = receive_swap_data();
    live.quote_id = "q_live".to_string();
    let active = vec![(stored_receive_row(&live), live)];
    prune_probe_clock(&mut probe_clock, &active);

    assert!(!is_probe_due(&probe_clock, "q_live"));
    // The row is gone, so its entry no longer holds off a probe.
    assert!(is_probe_due(&probe_clock, "q_gone"));
}

#[test_all]
fn a_failed_payment_leaves_the_pending_set() {
    // The pending filter reads the conversion's status, not the payment's,
    // so only a terminal conversion takes the row out of the set.
    let info = orchestra_info("", "q1");
    let updated = with_status(&info, ConversionStatus::Failed).unwrap();
    assert_eq!(*updated.status(), ConversionStatus::Failed);

    let amm = ConversionInfo::Amm {
        degradation: None,
        pool_id: "pool".to_string(),
        conversion_id: "conv".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: None,
        amount_adjustment: None,
    };
    assert!(with_status(&amm, ConversionStatus::Failed).is_none());
}

#[test_all]
fn a_row_marked_refundable_stops_being_so_once_recovered() {
    // Rows stranded before this path existed are the ones it is for, and
    // they carry RefundNeeded. Once the order is recovered they are in
    // flight, and the deposit was never refundable by the client anyway.
    let mut info = orchestra_info("", "q1");
    if let ConversionInfo::Orchestra { status, .. } = &mut info {
        *status = ConversionStatus::RefundNeeded;
    }

    let updated = with_submitted_order(&info, "ord9".to_string(), Some("rt".to_string())).unwrap();
    let ConversionInfo::Orchestra {
        status, order_id, ..
    } = updated
    else {
        panic!("not an Orchestra conversion");
    };
    assert_eq!(status, ConversionStatus::Pending);
    assert_eq!(order_id, "ord9");
}

#[test_all]
fn a_submit_without_a_read_token_clears_the_stale_one() {
    // The field is the credential for reading the order, so carrying an old
    // value forward would authorise nothing and hide that.
    let info = orchestra_info("", "q1");
    let updated = with_submitted_order(&info, "ord9".to_string(), None).unwrap();
    let ConversionInfo::Orchestra { read_token, .. } = updated else {
        panic!("not an Orchestra conversion");
    };
    assert!(read_token.is_none());
}

#[test_all]
fn a_non_orchestra_conversion_is_not_given_an_order() {
    let info = ConversionInfo::Amm {
        degradation: None,
        pool_id: "pool".to_string(),
        conversion_id: "conv".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: None,
        amount_adjustment: None,
    };
    assert!(with_submitted_order(&info, "ord9".to_string(), None).is_none());
}

fn orchestra_info(order_id: &str, quote_id: &str) -> ConversionInfo {
    ConversionInfo::Orchestra {
        order_id: order_id.to_string(),
        quote_id: quote_id.to_string(),
        chain: "base".to_string(),
        chain_id: Some("8453".to_string()),
        asset: "USDC".to_string(),
        recipient_address: "0xabc".to_string(),
        asset_amount_in: Some(1_010_000),
        estimated_out: 1_000_000,
        delivered_amount: None,
        external_tx_hash: None,
        refund_tx_hash: None,
        status: ConversionStatus::Pending,
        fee_amount: Some(10_000),
        service_fee_amount: Some(50),
        service_fee_asset: Some("USDC".to_string()),
        service_fee_asset_decimals: Some(6),
        read_token: Some("rt_token".to_string()),
        asset_decimals: 6,
        asset_contract: Some("0xUSDC".to_string()),
    }
}

const EXTERNAL_TX_HASH: &str = "0xdeadbeef";

fn status_response(status: OrderStatus, amount_out: Option<&str>) -> StatusResponse {
    status_response_with_destination(status, amount_out, Some(EXTERNAL_TX_HASH))
}

fn status_response_with_destination(
    status: OrderStatus,
    amount_out: Option<&str>,
    external_tx_hash: Option<&str>,
) -> StatusResponse {
    StatusResponse {
        order: flashnet::orchestra::Order {
            id: "ord1".to_string(),
            status,
            kind: Some("order".to_string()),
            quote_id: Some("q1".to_string()),
            source_chain: Some("spark".to_string()),
            source_asset: Some("BTC".to_string()),
            source_address: None,
            source_tx_hash: Some("txh".to_string()),
            source_tx_vout: None,
            sweep_tx_hash: None,
            deposit_address: Some("dep".to_string()),
            destination_chain: Some("base".to_string()),
            destination_asset: Some("USDC".to_string()),
            destination_address: None,
            destination_tx_hash: external_tx_hash.map(str::to_string),
            recipient_address: Some("0xabc".to_string()),
            amount_in: Some("1000".to_string()),
            amount_out: amount_out.map(str::to_string),
            amount_fiat_usd: None,
            amount_fiat_currency: None,
            spot_usd_per_btc: None,
            fee_bps: Some(50),
            fee_amount: Some("50".to_string()),
            fee_asset: None,
            rounding_fee_amount: None,
            slippage_bps: Some(100),
            flashnet_request_id: None,
            spark_tx_hash: None,
            lightning_payment_hash: None,
            refund_asset: None,
            refund_amount: None,
            refund_tx_hash: None,
            error_code: None,
            error_message: None,
            total_fee_bps: None,
            total_fee_amount: None,
            created_at: "0".to_string(),
            updated_at: "0".to_string(),
            completed_at: None,
            superseded_by_operation_id: None,
        },
        stages: Vec::new(),
    }
}

fn assert_orchestra_status(metadata: &crate::PaymentMetadata, expected: &ConversionStatus) {
    let info = metadata
        .conversion_info
        .as_ref()
        .expect("metadata should have conversion_info");
    match info {
        ConversionInfo::Orchestra { status, .. } => assert_eq!(status, expected),
        other => panic!("expected Orchestra variant, got {other:?}"),
    }
}

#[test_all]
fn record_order_status_reports_only_changes() {
    let mut seen = HashMap::new();
    assert!(record_order_status(
        &mut seen,
        "p1",
        OrderStatus::Processing
    ));
    assert!(!record_order_status(
        &mut seen,
        "p1",
        OrderStatus::Processing
    ));
    assert!(record_order_status(
        &mut seen,
        "p1",
        OrderStatus::AwaitingApproval
    ));
    assert!(!record_order_status(
        &mut seen,
        "p1",
        OrderStatus::AwaitingApproval
    ));
    assert_eq!(seen.len(), 1);
}

#[test_all]
fn record_order_status_logs_a_repeated_terminal_status_once() {
    let mut seen = HashMap::new();
    record_order_status(&mut seen, "p1", OrderStatus::Delivering);
    assert!(record_order_status(&mut seen, "p1", OrderStatus::Completed));
    assert!(!record_order_status(
        &mut seen,
        "p1",
        OrderStatus::Completed
    ));
}

#[test_all]
fn retain_pending_orders_drops_finished_payments() {
    let mut seen = HashMap::new();
    record_order_status(&mut seen, "p1", OrderStatus::Completed);
    record_order_status(&mut seen, "p2", OrderStatus::Processing);
    record_order_status(&mut seen, "p3", OrderStatus::AwaitingApproval);
    retain_pending_orders(&mut seen, ["p2", "p3"]);
    assert!(!seen.contains_key("p1"));
    assert!(seen.contains_key("p2"));
    assert!(seen.contains_key("p3"));
}

#[test_all]
fn blocking_order_statuses() {
    assert!(is_blocking_order_status(OrderStatus::AwaitingApproval));
    assert!(is_blocking_order_status(OrderStatus::FallbackDelivered));
    assert!(is_blocking_order_status(OrderStatus::Expired));
    assert!(is_blocking_order_status(OrderStatus::Unfulfilled));
    assert!(is_blocking_order_status(OrderStatus::Unknown));
    assert!(!is_blocking_order_status(OrderStatus::Processing));
    assert!(!is_blocking_order_status(OrderStatus::Refunding));
}

#[test_all]
fn apply_terminal_status_skips_pending() {
    let info = orchestra_info("ord1", "q1");
    let resp = status_response(OrderStatus::Processing, Some("999000"));
    assert!(apply_terminal_status(&info, &resp).is_none());
}

#[test_all]
fn apply_terminal_status_skips_non_orchestra_variant() {
    let amm_info = ConversionInfo::Amm {
        pool_id: "pool".to_string(),
        conversion_id: "cid".to_string(),
        status: ConversionStatus::Pending,
        fee: None,
        purpose: None,
        amount_adjustment: None,
        degradation: None,
    };
    let resp = status_response(OrderStatus::Completed, Some("999000"));
    assert!(apply_terminal_status(&amm_info, &resp).is_none());
}

#[test_all]
fn apply_terminal_status_maps_completed() {
    let info = orchestra_info("ord1", "q1");
    let resp = status_response(OrderStatus::Completed, Some("999000"));
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    assert_orchestra_status(&updated, &ConversionStatus::Completed);
    if let Some(ConversionInfo::Orchestra {
        delivered_amount,
        estimated_out,
        fee_amount,
        external_tx_hash,
        ..
    }) = &updated.conversion_info
    {
        assert_eq!(*delivered_amount, Some(999_000));
        assert_eq!(*estimated_out, 1_000_000, "estimated_out stays frozen");
        // Realized fee = asset_amount_in (1_010_000) − delivered_amount (999_000)
        // = 11_000, overriding the prepare-time estimate of 10_000.
        assert_eq!(*fee_amount, Some(11_000));
        assert_eq!(
            external_tx_hash.as_deref(),
            Some(EXTERNAL_TX_HASH),
            "settlement tx hash is carried over from the order"
        );
    }
}

#[test_all]
fn apply_terminal_status_without_an_external_tx_hash() {
    let info = orchestra_info("ord1", "q1");
    let resp = status_response_with_destination(OrderStatus::Completed, Some("999000"), None);
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    let Some(ConversionInfo::Orchestra {
        external_tx_hash, ..
    }) = &updated.conversion_info
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(*external_tx_hash, None);
}

#[test_all]
fn apply_terminal_status_maps_refunded() {
    let info = orchestra_info("ord1", "q1");
    let resp = status_response(OrderStatus::Refunded, None);
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    assert_orchestra_status(&updated, &ConversionStatus::Refunded);
    if let Some(ConversionInfo::Orchestra {
        delivered_amount,
        fee_amount,
        ..
    }) = &updated.conversion_info
    {
        assert_eq!(*delivered_amount, None, "no amount_out → None");
        // Refunds keep the prepare-time estimate; the realized fee
        // formula (`asset_amount_in − 0`) would be misleading.
        assert_eq!(
            *fee_amount,
            Some(10_000),
            "refund retains the prepare-time estimate"
        );
    }
}

#[test_all]
fn apply_terminal_status_completed_without_asset_amount_in_keeps_estimate() {
    // Pre-upgrade row: `asset_amount_in` is None so the realized fee
    // cannot be computed. Stored estimate stays as-is.
    let info = match orchestra_info("ord1", "q1") {
        ConversionInfo::Orchestra {
            order_id,
            quote_id,
            chain,
            chain_id,
            asset,
            recipient_address,
            estimated_out,
            delivered_amount,
            external_tx_hash,
            status,
            service_fee_amount,
            service_fee_asset,
            service_fee_asset_decimals,
            read_token,
            asset_decimals,
            asset_contract,
            ..
        } => ConversionInfo::Orchestra {
            order_id,
            quote_id,
            chain,
            chain_id,
            asset,
            recipient_address,
            asset_amount_in: None,
            estimated_out,
            delivered_amount,
            external_tx_hash,
            refund_tx_hash: None,
            status,
            fee_amount: Some(10_000),
            service_fee_amount,
            service_fee_asset,
            service_fee_asset_decimals,
            read_token,
            asset_decimals,
            asset_contract,
        },
        _ => unreachable!(),
    };
    let resp = status_response(OrderStatus::Completed, Some("999000"));
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    if let Some(ConversionInfo::Orchestra { fee_amount, .. }) = &updated.conversion_info {
        assert_eq!(
            *fee_amount,
            Some(10_000),
            "missing `asset_amount_in` falls back to the stored estimate"
        );
    }
}

#[test_all]
fn apply_terminal_status_maps_failed() {
    let info = orchestra_info("ord1", "q1");
    let resp = status_response(OrderStatus::Failed, None);
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    assert_orchestra_status(&updated, &ConversionStatus::Failed);
}

#[test_all]
fn apply_terminal_status_ignores_unparseable_amount_out() {
    let info = orchestra_info("ord1", "q1");
    let resp = status_response(OrderStatus::Completed, Some("not-a-number"));
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    if let Some(ConversionInfo::Orchestra {
        delivered_amount, ..
    }) = &updated.conversion_info
    {
        assert_eq!(*delivered_amount, None, "unparseable amount_out → None");
    }
}

// ---- find_source_asset ----

fn dest_pair(chain: &str, asset: &str, contract: Option<&str>) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: chain.to_string(),
        chain_id: None,
        asset: asset.to_string(),
        contract_address: contract.map(str::to_string),
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    }
}

#[test_all]
fn find_source_asset_matches_btc_source_case_insensitively() {
    // Source side asset is "btc" lowercase; lookup should still match.
    let routes = vec![route(
        ra("spark", "btc", None),
        ra("base", "USDC", Some("0xUSDC")),
    )];
    let dest = dest_pair("base", "USDC", Some("0xUSDC"));
    let found = find_source_asset(&routes, &dest, None).expect("route should match");
    assert_eq!(found.asset, "btc");
}

#[test_all]
fn find_source_asset_matches_token_source_by_contract_address() {
    let routes = vec![
        route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xUSDC"))),
        route(
            ra("spark", "USDB", Some("btkn1usdb_contract")),
            ra("base", "USDC", Some("0xUSDC")),
        ),
    ];
    let dest = dest_pair("base", "USDC", Some("0xUSDC"));
    let found =
        find_source_asset(&routes, &dest, Some("btkn1usdb_contract")).expect("route should match");
    assert_eq!(found.asset, "USDB");
}

#[test_all]
fn find_source_asset_returns_none_when_destination_mismatch() {
    let routes = vec![route(
        ra("spark", "BTC", None),
        ra("base", "USDC", Some("0xUSDC")),
    )];
    // Different destination chain.
    let dest = dest_pair("tron", "USDC", Some("0xUSDC"));
    assert!(find_source_asset(&routes, &dest, None).is_none());
}

#[test_all]
fn find_source_asset_returns_none_when_token_identifier_mismatch() {
    let routes = vec![route(
        ra("spark", "USDB", Some("btkn1usdb")),
        ra("base", "USDC", Some("0xUSDC")),
    )];
    let dest = dest_pair("base", "USDC", Some("0xUSDC"));
    assert!(find_source_asset(&routes, &dest, Some("btkn1other")).is_none());
}

#[test_all]
fn find_source_asset_distinguishes_contract_address_when_chain_repeats() {
    // Two routes to the same chain/asset but different destination contracts.
    let routes = vec![
        route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA"))),
        route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xBBB"))),
    ];
    let dest = dest_pair("base", "USDC", Some("0xBBB"));
    // The match logic uses contract_address as part of the destination
    // identity, so this picks the second route.
    let found = find_source_asset(&routes, &dest, None).expect("route should match");
    assert_eq!(found.asset, "BTC");
}

// ---- find_destination_asset_symbol ----

/// Build a [`CrossChainRoutePair`] describing the external (source)
/// side of a receive-direction route. Mirrors `dest_pair` in shape but
/// reads naturally from receive call sites.
fn external_pair(chain: &str, asset: &str, contract: Option<&str>) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: chain.to_string(),
        chain_id: None,
        asset: asset.to_string(),
        contract_address: contract.map(str::to_string),
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    }
}

/// Bitcoin destination resolves to the wire symbol "BTC" from the
/// matching raw route's Spark side.
#[test_all]
fn find_destination_asset_symbol_resolves_bitcoin() {
    let routes = vec![
        // On receive routes, source = external, destination = Spark.
        route(ra("base", "USDC", Some("0xUSDC")), ra("spark", "BTC", None)),
        route(
            ra("base", "USDC", Some("0xUSDC")),
            ra("spark", "USDB", Some("btkn1usdb")),
        ),
    ];
    let pair = external_pair("base", "USDC", Some("0xUSDC"));
    let sym = find_destination_asset_symbol(&routes, &pair, &SparkAsset::Bitcoin);
    assert_eq!(sym.as_deref(), Some("BTC"));
}

/// Token destination picks the raw route whose Spark-side
/// `contract_address` matches the requested token id, and surfaces
/// that route's asset symbol.
#[test_all]
fn find_destination_asset_symbol_resolves_token_by_identifier() {
    let routes = vec![
        route(ra("base", "USDC", Some("0xUSDC")), ra("spark", "BTC", None)),
        route(
            ra("base", "USDC", Some("0xUSDC")),
            ra("spark", "USDB", Some("btkn1usdb")),
        ),
    ];
    let pair = external_pair("base", "USDC", Some("0xUSDC"));
    let sym = find_destination_asset_symbol(
        &routes,
        &pair,
        &SparkAsset::Token {
            token_identifier: "btkn1usdb".to_string(),
        },
    );
    assert_eq!(sym.as_deref(), Some("USDB"));
}

/// A token id that no raw route exposes returns `None`.
#[test_all]
fn find_destination_asset_symbol_returns_none_for_unknown_token() {
    let routes = vec![route(
        ra("base", "USDC", Some("0xUSDC")),
        ra("spark", "BTC", None),
    )];
    let pair = external_pair("base", "USDC", Some("0xUSDC"));
    let sym = find_destination_asset_symbol(
        &routes,
        &pair,
        &SparkAsset::Token {
            token_identifier: "btkn1nothing".to_string(),
        },
    );
    assert!(sym.is_none());
}

/// An external pair the route catalogue doesn't carry returns `None`.
#[test_all]
fn find_destination_asset_symbol_returns_none_when_external_pair_unknown() {
    let routes = vec![route(
        ra("base", "USDC", Some("0xUSDC")),
        ra("spark", "BTC", None),
    )];
    let pair = external_pair("solana", "USDC", Some("USDCsol"));
    let sym = find_destination_asset_symbol(&routes, &pair, &SparkAsset::Bitcoin);
    assert!(sym.is_none());
}

// `rescale_decimals` and `is_usd_stable_asset` live in cross_chain/mod.rs;
// tests for them are colocated there.

#[test_all]
fn proportional_inflation_scales_source_to_hit_target() {
    // 10_000 sats delivered 5_980_000 → to deliver 6_000_000 we need
    // 10_000 * 6_000_000 / 5_980_000 = 10_033 sats.
    let inflated = proportional_inflation(10_000, 6_000_000, 5_980_000).unwrap();
    assert_eq!(inflated, 10_033);
}

#[test_all]
fn proportional_inflation_floors_at_source_amount() {
    // Estimate over-delivers (probe rate temporarily favourable). The
    // formula would suggest a smaller source, but we never inflate to less
    // than `source_amount`: fees-on-top means sender pays at least amount.
    let inflated = proportional_inflation(10_000, 6_000_000, 6_010_000).unwrap();
    assert_eq!(inflated, 10_000);
}

#[test_all]
fn proportional_inflation_exact_target_returns_source() {
    // Estimate delivers exactly the target → no inflation, just pass through.
    let inflated = proportional_inflation(10_000, 6_000_000, 6_000_000).unwrap();
    assert_eq!(inflated, 10_000);
}

#[test_all]
fn proportional_inflation_rejects_zero_delivered() {
    let err = proportional_inflation(10_000, 6_000_000, 0).unwrap_err();
    assert!(matches!(err, SdkError::Generic(ref m) if m.contains("zero delivered")));
}

#[test_all]
fn pad_required_in_passes_pad_through_when_within_scaled() {
    // Real-world case: on a $1 receive, scaled=1_000_244 USDC, pad=10_000
    // (Orchestra's per-order settlement fee). Pad is a small fraction of
    // scaled, so it passes through untouched.
    let (required_in, applied) = pad_required_in(1_000_244, 10_000);
    assert_eq!(required_in, 1_010_244);
    assert_eq!(applied, 10_000);
}

#[test_all]
fn pad_required_in_caps_pad_at_scaled() {
    // Malformed or adversarial estimate returning fee_amount > scaled.
    // Cap fires so required_in is at most 2x scaled.
    let (required_in, applied) = pad_required_in(1000, 10_000_000);
    assert_eq!(required_in, 2000);
    assert_eq!(applied, 1000);
}

#[test_all]
fn pad_required_in_zero_pad_returns_scaled_unchanged() {
    // No base fee pad (the send path) resolves to pad = 0 upstream.
    let (required_in, applied) = pad_required_in(1_000_244, 0);
    assert_eq!(required_in, 1_000_244);
    assert_eq!(applied, 0);
}

#[test_all]
fn pad_required_in_exact_scaled_pad_still_within_cap() {
    // pad == scaled sits exactly at the cap boundary; both flow through.
    let (required_in, applied) = pad_required_in(500, 500);
    assert_eq!(required_in, 1000);
    assert_eq!(applied, 500);
}

#[test_all]
fn verify_quote_not_drifted_accepts_exact_target() {
    assert!(verify_quote_not_drifted(1_000_000, 1_000_000, 100).is_ok());
}

#[test_all]
fn verify_quote_not_drifted_accepts_within_slippage() {
    // 1% slippage on 1_000_000 = 10_000 → minimum acceptable 990_000.
    assert!(verify_quote_not_drifted(1_000_000, 990_000, 100).is_ok());
    assert!(verify_quote_not_drifted(1_000_000, 995_000, 100).is_ok());
}

#[test_all]
fn verify_quote_not_drifted_rejects_below_buffer() {
    // 1% slippage tolerates down to 990_000; 989_999 must fail.
    let err = verify_quote_not_drifted(1_000_000, 989_999, 100).unwrap_err();
    match err {
        SdkError::InvalidInput(ref msg) => {
            assert!(
                msg.contains("rate drift") && msg.contains("1000000") && msg.contains("989999"),
                "unexpected message: {msg}"
            );
            // Error must name the slippage budget and the observed drift,
            // and point the caller at `target_overpay_bps`.
            assert!(
                msg.contains("100 bps") && msg.contains("target_overpay_bps"),
                "expected drift/slippage bps and overpay hint in message: {msg}"
            );
        }
        other => panic!("expected InvalidInput rate-drift error, got {other:?}"),
    }
}

#[test_all]
fn verify_quote_not_drifted_extreme_slippage_accepts_anything() {
    // 100% slippage = no floor.
    assert!(verify_quote_not_drifted(1_000_000, 0, 10_000).is_ok());
}

#[test_all]
fn min_acceptable_out_is_the_drift_floor() {
    assert_eq!(min_acceptable_out(1_000_000, 100), 990_000);
    assert!(verify_quote_not_drifted(1_000_000, min_acceptable_out(1_000_000, 100), 100).is_ok());
}

// ---- top_up_for_shortfall ----

#[test_all]
fn top_up_for_shortfall_restores_a_fixed_cost_at_the_probe_rate() {
    // A $5 USDC receive from Ethereum: the probe priced 5_007_150 units at
    // 6_141 sats, and the firm quote came back 2_051 sats short.
    let (probe_in, probe_out): (u128, u128) = (5_007_150, 6_141);
    let delivered_for = |units: u128| {
        units
            .checked_mul(probe_out)
            .and_then(|v| v.checked_div(probe_in))
            .unwrap()
    };
    let top_up = top_up_for_shortfall(2_051, probe_in, probe_out).unwrap();
    assert!(delivered_for(top_up) >= 2_051);
    assert!(delivered_for(top_up.checked_sub(1).unwrap()) < 2_051);
}

#[test_all]
fn top_up_for_shortfall_rounds_up() {
    assert_eq!(top_up_for_shortfall(1, 3, 2).unwrap(), 2);
    assert_eq!(top_up_for_shortfall(0, 3, 2).unwrap(), 0);
}

#[test_all]
fn top_up_for_shortfall_rejects_a_zero_probe_delivery() {
    assert!(top_up_for_shortfall(1, 3, 0).is_err());
}

#[test_all]
fn top_up_for_shortfall_rejects_overflow() {
    assert!(top_up_for_shortfall(u128::MAX, 2, 1).is_err());
}

#[test_all]
fn requote_amount_tops_up_the_requested_deposit_not_the_quotes_echo() {
    // 1 sat delivers 1,000 units. The quote echoes 50,000 sats for the
    // 1,000 asked and delivers 100,000 units short.
    let sized = SizedDeposit {
        required_in: 1_000,
        target: 1_000_000,
        probe_in: 1_000,
        probe_out: 1_000_000,
        fee_bps: 0,
    };
    let mut quote = native_quote("900000", "0", "USDC");
    quote["amountIn"] = "50000".into();
    let quote: QuoteResponse = serde_json::from_value(quote).unwrap();
    assert_eq!(
        requote_amount(&quote, 1_000, &sized, sized.target, 100).unwrap(),
        Some(1_100)
    );

    let mut quote = native_quote("990000", "0", "USDC");
    quote["amountIn"] = "50000".into();
    let quote: QuoteResponse = serde_json::from_value(quote).unwrap();
    assert_eq!(
        requote_amount(&quote, 1_000, &sized, sized.target, 100).unwrap(),
        None
    );
}

#[test_all]
fn proportional_inflation_scales_two_18_decimal_amounts() {
    // 100.15 USDT on both sides of an 18-decimal pair: the product
    // overflows u128.
    let target = 100_150_000_000_000_000_000_u128;
    let delivered = 99_850_000_000_000_000_000_u128;
    let inflated = proportional_inflation(target, target, delivered).unwrap();
    assert_eq!(inflated, 100_450_901_352_028_042_063);
}

#[test_all]
fn mul_div_rounds_as_asked() {
    assert_eq!(mul_div(7, 3, 2, false), Some(10));
    assert_eq!(mul_div(7, 3, 2, true), Some(11));
    assert_eq!(mul_div(1, 1, 0, false), None);
}

#[test_all]
fn mul_div_rejects_an_overflow_it_cannot_scale_away() {
    // Dropping digits would wipe out `b` long before the product fits.
    assert_eq!(mul_div(u128::MAX, 1_000, 10u128.pow(20), false), None);
}

// ---- verify_quote_amount_in ----

#[test_all]
fn verify_quote_amount_in_accepts_exact_match() {
    assert!(verify_quote_amount_in(1_000_000, 1_000_000).is_ok());
}

#[test_all]
fn verify_quote_amount_in_accepts_within_tolerance() {
    // 10 bps of 1_000_000 = 1000, so 999_000..=1_001_000 is fine.
    assert!(verify_quote_amount_in(1_000_000, 999_000).is_ok());
    assert!(verify_quote_amount_in(1_000_000, 1_001_000).is_ok());
}

#[test_all]
fn verify_quote_amount_in_rejects_inflated_echo() {
    // Provider returns 10x the requested deposit: refuse rather than
    // ask the sender to deposit an inflated amount.
    let err = verify_quote_amount_in(1_000_000, 10_000_000).unwrap_err();
    match err {
        SdkError::InvalidInput(msg) => {
            assert!(
                msg.contains("amountIn out of range")
                    && msg.contains("1000000")
                    && msg.contains("10000000"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test_all]
fn verify_quote_amount_in_rejects_deflated_echo() {
    // Below tolerance floor: quote does not honor our ExactIn contract.
    assert!(verify_quote_amount_in(1_000_000, 500_000).is_err());
}

// ---- validate_quote_expiry ----

#[test_all]
fn validate_quote_expiry_accepts_future_rfc3339() {
    use platform_utils::time::{SystemTime, UNIX_EPOCH};
    let future_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .saturating_add(600);
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(future_secs.cast_signed(), 0).unwrap();
    let s = dt.to_rfc3339();
    assert!(validate_quote_expiry(&s).is_ok());
}

#[test_all]
fn validate_quote_expiry_rejects_past_rfc3339() {
    // 2001-09-09, well in the past.
    let err = validate_quote_expiry("2001-09-09T01:46:40Z").unwrap_err();
    assert!(matches!(err, SdkError::InvalidInput(ref m) if m.contains("expired")));
}

#[test_all]
fn validate_quote_expiry_rejects_malformed() {
    let err = validate_quote_expiry("not-a-timestamp").unwrap_err();
    assert!(matches!(err, SdkError::Generic(ref m) if m.contains("invalid expires_at")));
}

#[test_all]
fn dedupe_routes_skips_non_btc_spark_source_without_contract() {
    // Defensive: a non-BTC Spark side missing `contract_address` would
    // be silently dropped as a source variant. This shouldn't happen
    // in practice but the path is exercised here.
    let routes = vec![route(
        ra("spark", "MYSTERY", None),
        ra("base", "USDC", Some("0xABC")),
    )];

    let pairs = dedupe_routes(&unlimited(routes), true, None, None);

    // The route still produces a pair (the destination still matters),
    // but `accepted_assets` is empty.
    assert_eq!(pairs.len(), 1);
    assert!(pairs[0].accepted_assets.is_empty());
}

#[test_all]
fn a_receive_from_ton_needs_a_refund_address() {
    assert!(needs_refund_address_to_receive("ton"));
    assert!(needs_refund_address_to_receive("TON"));
    assert!(!needs_refund_address_to_receive("base"));
}

fn inbound_listener(active: bool) -> (InboundPaymentListener, broadcast::Receiver<Option<String>>) {
    let (trigger, receiver) = broadcast::channel(4);
    let listener = InboundPaymentListener {
        monitor_trigger: trigger,
        has_active_receives: Arc::new(AtomicBool::new(active)),
    };
    (listener, receiver)
}

fn inbound_spark_payment() -> crate::Payment {
    let mut payment = dummy_payment(
        crate::PaymentMethod::Spark,
        PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        },
    );
    payment.payment_type = PaymentType::Receive;
    payment
}

#[async_test_all]
async fn inbound_payment_wakes_the_monitor_while_a_receive_is_open() {
    let (listener, mut receiver) = inbound_listener(true);

    listener
        .on_event(SdkEvent::PaymentSucceeded {
            payment: inbound_spark_payment(),
        })
        .await;

    assert!(receiver.try_recv().is_ok());
}

#[async_test_all]
async fn inbound_payment_wakes_the_monitor_for_the_invoice_it_fulfilled() {
    let (listener, mut receiver) = inbound_listener(true);
    let mut payment = inbound_spark_payment();
    payment.details = Some(PaymentDetails::Spark {
        invoice_details: Some(crate::SparkInvoicePaymentDetails {
            description: None,
            invoice: "spark1paid".to_string(),
        }),
        htlc_details: None,
        conversion_info: None,
    });

    listener
        .on_event(SdkEvent::PaymentPending { payment })
        .await;

    assert_eq!(receiver.try_recv().unwrap().as_deref(), Some("spark1paid"));
}

#[test_all]
fn a_paid_invoice_narrows_the_pass_to_its_row() {
    let row = |quote_id: &str, invoice: Option<&str>| {
        let mut data = receive_swap_data();
        data.quote_id = quote_id.to_string();
        data.spark_invoice = invoice.map(str::to_string);
        (stored_receive_row(&data), data)
    };
    let active = || {
        vec![
            row("q_paid", Some("spark1paid")),
            row("q_other", Some("spark1other")),
            row("q_legacy", None),
        ]
    };
    let ids = |rows: &[(crate::StoredCrossChainSwap, OrchestraSwapData)]| {
        rows.iter()
            .map(|(_, d)| d.quote_id.clone())
            .collect::<Vec<_>>()
    };

    let (rows, invoice_paid) = select_receive_rows(active(), Some("spark1paid"));
    assert_eq!(ids(&rows), ["q_paid"]);
    assert!(invoice_paid);

    // An invoice no open row carries, or no invoice at all, polls every row.
    for paid_invoice in [Some("spark1unknown"), None] {
        let (rows, invoice_paid) = select_receive_rows(active(), paid_invoice);
        assert_eq!(ids(&rows), ["q_paid", "q_other", "q_legacy"]);
        assert!(!invoice_paid);
    }
}

#[async_test_all]
async fn inbound_payment_is_ignored_without_an_open_receive() {
    let (listener, mut receiver) = inbound_listener(false);

    listener
        .on_event(SdkEvent::PaymentSucceeded {
            payment: inbound_spark_payment(),
        })
        .await;

    assert!(receiver.try_recv().is_err());
}

#[async_test_all]
async fn outbound_payment_does_not_wake_the_monitor() {
    let (listener, mut receiver) = inbound_listener(true);
    let mut payment = inbound_spark_payment();
    payment.payment_type = PaymentType::Send;

    listener
        .on_event(SdkEvent::PaymentSucceeded { payment })
        .await;

    assert!(receiver.try_recv().is_err());
}

#[test_all]
fn quote_time_receive_conversion_info_is_pending_with_quote_amounts() {
    let mut data = receive_swap_data();
    data.spark_invoice = Some("spark1inv".to_string());

    let info = quote_time_receive_conversion_info(&data);

    let ConversionInfo::Orchestra {
        order_id,
        quote_id,
        recipient_address,
        asset_amount_in,
        estimated_out,
        delivered_amount,
        external_tx_hash,
        status,
        fee_amount,
        ..
    } = info
    else {
        panic!("expected Orchestra conversion info");
    };
    assert_eq!(order_id, "");
    assert_eq!(quote_id, "q_xyz");
    assert_eq!(recipient_address, "sp1rcv");
    assert_eq!(asset_amount_in, Some(100));
    assert_eq!(estimated_out, 50_000);
    assert_eq!(delivered_amount, None);
    assert_eq!(external_tx_hash, None);
    assert_eq!(status, ConversionStatus::Pending);
    assert_eq!(fee_amount, Some(250));
}

#[cfg(feature = "sqlite")]
fn sqlite_storage() -> Arc<dyn Storage> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("breez-orchestra-invoice-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(crate::SqliteStorage::new(&dir).unwrap())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn invoice_of_an_open_receive_row_resolves_to_its_conversion_info() {
    let storage = sqlite_storage();
    let adapter = OrchestraStorageAdapter::new(Arc::clone(&storage));
    let mut data = receive_swap_data();
    data.spark_invoice = Some("spark1inv".to_string());
    adapter.upsert(&data).await.unwrap();

    let matched = link_receive_for_invoice(&storage, "spark1inv")
        .await
        .unwrap();
    assert!(matches!(
        matched,
        Some(ConversionInfo::Orchestra { quote_id, status: ConversionStatus::Pending, .. })
            if quote_id == "q_xyz"
    ));

    let other = link_receive_for_invoice(&storage, "spark1other")
        .await
        .unwrap();
    assert!(other.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn invoice_of_a_closed_receive_row_does_not_match() {
    let storage = sqlite_storage();
    let adapter = OrchestraStorageAdapter::new(Arc::clone(&storage));
    let mut data = receive_swap_data();
    data.spark_invoice = Some("spark1inv".to_string());
    adapter.upsert(&data).await.unwrap();
    let (row, _) = adapter.list_active().await.unwrap().remove(0);
    adapter.mark_terminal(row).await.unwrap();

    let matched = link_receive_for_invoice(&storage, "spark1inv")
        .await
        .unwrap();
    assert!(matched.is_none());
}

// ---- failed and refunded receives ----

fn refunded_receive_order() -> Order {
    let mut order = status_response_with_destination(OrderStatus::Refunded, None, None).order;
    order.amount_in = Some("98".to_string());
    order.source_tx_hash = Some("0xdeposit".to_string());
    order.refund_tx_hash = Some("0xrefund".to_string());
    order.created_at = "2023-11-14T22:13:20Z".to_string();
    order
}

fn ordered_receive_swap_data() -> OrchestraSwapData {
    OrchestraSwapData {
        order_id: Some("ord1".to_string()),
        ..receive_swap_data()
    }
}

fn usdb_metadata() -> PaymentTokenMetadata {
    PaymentTokenMetadata {
        identifier: "btkn1usdb".to_string(),
        issuer_public_key: "02issuer".to_string(),
        name: "USDB".to_string(),
        ticker: "USDB".to_string(),
        decimals: 6,
        max_supply: u128::MAX,
        is_freezable: false,
    }
}

#[test_all]
fn a_refunded_receive_order_records_its_refund() {
    let failure = receive_failure(&refunded_receive_order(), None);
    assert_eq!(failure.status, ConversionStatus::Refunded);
    assert_eq!(failure.deposit_amount.as_deref(), Some("98"));
    assert_eq!(failure.deposit_tx_hash.as_deref(), Some("0xdeposit"));
    assert_eq!(failure.refund_tx_hash.as_deref(), Some("0xrefund"));
    assert_eq!(failure.created_at, 1_700_000_000);

    let mut order = refunded_receive_order();
    order.status = OrderStatus::Failed;
    assert_eq!(
        receive_failure(&order, None).status,
        ConversionStatus::Failed
    );
}

#[test_all]
fn a_failed_receive_conversion_reports_the_deposit_and_refund() {
    let data = ordered_receive_swap_data();
    let failure = receive_failure(&refunded_receive_order(), None);
    let ConversionInfo::Orchestra {
        order_id,
        quote_id,
        asset_amount_in,
        delivered_amount,
        external_tx_hash,
        refund_tx_hash,
        status,
        fee_amount,
        ..
    } = failed_receive_conversion_info(&data, &failure)
    else {
        panic!("expected Orchestra conversion info");
    };
    assert_eq!(order_id, "ord1");
    assert_eq!(quote_id, "q_xyz");
    assert_eq!(status, ConversionStatus::Refunded);
    assert_eq!(asset_amount_in, Some(98));
    assert_eq!(delivered_amount, None);
    assert_eq!(external_tx_hash.as_deref(), Some("0xdeposit"));
    assert_eq!(refund_tx_hash.as_deref(), Some("0xrefund"));
    let ConversionInfo::Orchestra {
        fee_amount: quote_fee,
        ..
    } = quote_time_receive_conversion_info(&data)
    else {
        unreachable!();
    };
    assert_eq!(fee_amount, quote_fee, "the fee stays the quote estimate");
}

#[test_all]
fn a_failed_receive_is_a_failed_spark_receive_named_after_its_quote() {
    let data = ordered_receive_swap_data();
    let failure = receive_failure(&refunded_receive_order(), None);
    let info = failed_receive_conversion_info(&data, &failure);
    let payment = failed_receive_payment(&data, &failure, info);
    assert_eq!(payment.id, "q_xyz");
    assert_eq!(payment.payment_type, PaymentType::Receive);
    assert_eq!(payment.status, PaymentStatus::Failed);
    assert_eq!(payment.amount, 50_000, "the quoted amount");
    assert_eq!(payment.fees, 0);
    assert_eq!(payment.timestamp, 1_700_000_000);
    assert_eq!(payment.method, PaymentMethod::Spark);
    assert!(matches!(
        payment.details,
        Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(ConversionInfo::Orchestra { .. }),
        })
    ));
}

#[test_all]
fn a_failed_receive_to_a_token_is_a_token_receive() {
    let data = ordered_receive_swap_data();
    let failure = receive_failure(&refunded_receive_order(), Some(usdb_metadata()));
    let info = failed_receive_conversion_info(&data, &failure);
    let payment = failed_receive_payment(&data, &failure, info);
    assert_eq!(payment.method, PaymentMethod::Token);
    let Some(PaymentDetails::Token {
        metadata,
        tx_type,
        conversion_info,
        ..
    }) = payment.details
    else {
        panic!("expected Token details");
    };
    assert_eq!(metadata, usdb_metadata());
    assert_eq!(tx_type, TokenTransactionType::Transfer);
    assert!(conversion_info.is_some());
}

#[test_all]
fn a_refunded_send_carries_its_refund_transaction() {
    let info = orchestra_info("ord1", "q1");
    let mut resp = status_response(OrderStatus::Refunded, None);
    resp.order.refund_tx_hash = Some("refund_tx".to_string());
    let updated = apply_terminal_status(&info, &resp).expect("terminal");
    let Some(ConversionInfo::Orchestra { refund_tx_hash, .. }) = updated.conversion_info else {
        panic!("expected Orchestra conversion info");
    };
    assert_eq!(refund_tx_hash.as_deref(), Some("refund_tx"));
}

#[cfg(feature = "sqlite")]
struct RecordingListener(Arc<std::sync::Mutex<Vec<SdkEvent>>>);

#[cfg(feature = "sqlite")]
#[macros::async_trait]
impl EventListener for RecordingListener {
    async fn on_event(&self, event: SdkEvent) {
        self.0.lock().unwrap().push(event);
    }
}

#[cfg(feature = "sqlite")]
async fn recording_emitter() -> (EventEmitter, Arc<std::sync::Mutex<Vec<SdkEvent>>>) {
    let emitter = EventEmitter::new(false);
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    emitter
        .add_external_listener(Box::new(RecordingListener(Arc::clone(&events))))
        .await;
    (emitter, events)
}

#[cfg(feature = "sqlite")]
fn closed_receive_row(failure: Option<ReceiveFailure>) -> crate::StoredCrossChainSwap {
    let data = OrchestraSwapData {
        failure,
        ..ordered_receive_swap_data()
    };
    crate::StoredCrossChainSwap {
        is_terminal: true,
        ..stored_receive_row(&data)
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn recording_a_refunded_receive_stores_a_failed_payment_once() {
    let storage = sqlite_storage();
    let data = ordered_receive_swap_data();
    let failure = receive_failure(&refunded_receive_order(), None);

    let recorded = record_failed_receive(&storage, &data, &failure)
        .await
        .unwrap();
    assert!(recorded.is_some());

    let payment = crate::utils::payments::get_payment_with_conversion_details(
        "q_xyz".to_string(),
        Arc::clone(&storage),
    )
    .await
    .unwrap();
    assert_eq!(payment.status, PaymentStatus::Failed);
    assert_eq!(
        payment.conversion_details.map(|details| details.status),
        Some(ConversionStatus::Refunded)
    );
    assert!(matches!(
        payment.details,
        Some(PaymentDetails::Spark {
            conversion_info: Some(ConversionInfo::Orchestra { refund_tx_hash: Some(hash), .. }),
            ..
        }) if hash == "0xrefund"
    ));

    let again = record_failed_receive(&storage, &data, &failure)
        .await
        .unwrap();
    assert!(
        again.is_none(),
        "an unchanged payment is not announced twice"
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_refunded_receive_is_recorded_closed_and_announced() {
    let storage = sqlite_storage();
    let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
    let (emitter, events) = recording_emitter().await;
    swap_storage
        .upsert(&ordered_receive_swap_data())
        .await
        .unwrap();
    let (row, data) = swap_storage.list_active().await.unwrap().remove(0);
    let failure = receive_failure(&refunded_receive_order(), None);

    record_and_close_failed_receive(
        &storage,
        &swap_storage,
        &emitter,
        row,
        data,
        failure.clone(),
    )
    .await
    .unwrap();

    assert!(swap_storage.list_active().await.unwrap().is_empty());
    let closed = storage
        .get_cross_chain_swap(
            super::storage_adapter::PROVIDER_TAG_ORCHESTRA.to_string(),
            "q_xyz".to_string(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(closed.is_terminal);
    let closed: OrchestraSwapData = serde_json::from_str(&closed.data).unwrap();
    assert_eq!(closed.failure, Some(failure));
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        SdkEvent::PaymentFailed { payment } if payment.id == "q_xyz"
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_failed_receive_into_an_unknown_token_closes_after_the_grace_window() {
    let live = now_secs().saturating_add(60);
    let past_grace = 1_700_000_120;
    for (expires_at, closed) in [(live, false), (past_grace, true)] {
        let storage = sqlite_storage();
        let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
        swap_storage
            .upsert(&OrchestraSwapData {
                expires_at,
                token_identifier: Some("btkn1usdb".to_string()),
                ..ordered_receive_swap_data()
            })
            .await
            .unwrap();
        let (row, data) = swap_storage.list_active().await.unwrap().remove(0);

        close_receive_into_unknown_token(&swap_storage, row, &data, "btkn1usdb")
            .await
            .unwrap();

        assert_eq!(
            swap_storage.list_active().await.unwrap().is_empty(),
            closed,
            "expires_at {expires_at}"
        );
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_refunded_token_receive_is_stored_as_a_token_payment() {
    let storage = sqlite_storage();
    let data = ordered_receive_swap_data();
    let failure = receive_failure(&refunded_receive_order(), Some(usdb_metadata()));

    record_failed_receive(&storage, &data, &failure)
        .await
        .unwrap();

    let payment = crate::utils::payments::get_payment_with_conversion_details(
        "q_xyz".to_string(),
        Arc::clone(&storage),
    )
    .await
    .unwrap();
    assert_eq!(payment.method, PaymentMethod::Token);
    assert!(matches!(
        payment.details,
        Some(PaymentDetails::Token { metadata, conversion_info: Some(_), .. })
            if metadata == usdb_metadata()
    ));
    assert_eq!(
        payment.conversion_details.map(|details| details.status),
        Some(ConversionStatus::Refunded)
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_synced_closed_receive_records_and_announces_the_failed_payment() {
    let storage = sqlite_storage();
    let (emitter, events) = recording_emitter().await;
    let failure = receive_failure(&refunded_receive_order(), None);
    let row = closed_receive_row(Some(failure));

    crate::cross_chain::apply_synced_swap(&storage, &emitter, &row, true)
        .await
        .unwrap();
    crate::cross_chain::apply_synced_swap(&storage, &emitter, &row, true)
        .await
        .unwrap();

    let payment = storage
        .get_payment_by_id("q_xyz".to_string())
        .await
        .unwrap();
    assert_eq!(payment.status, PaymentStatus::Failed);
    let events = events.lock().unwrap();
    assert_eq!(events.len(), 1, "announced once");
    assert!(matches!(
        &events[0],
        SdkEvent::PaymentFailed { payment } if payment.id == "q_xyz"
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_replayed_closed_receive_records_the_failed_payment_silently() {
    let storage = sqlite_storage();
    let (emitter, events) = recording_emitter().await;
    let failure = receive_failure(&refunded_receive_order(), None);

    crate::cross_chain::apply_synced_swap(
        &storage,
        &emitter,
        &closed_receive_row(Some(failure)),
        false,
    )
    .await
    .unwrap();

    assert!(storage.get_payment_by_id("q_xyz".to_string()).await.is_ok());
    assert!(events.lock().unwrap().is_empty());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_synced_receive_without_a_failure_records_nothing() {
    let storage = sqlite_storage();
    let (emitter, events) = recording_emitter().await;
    let failure = receive_failure(&refunded_receive_order(), None);
    let open = crate::StoredCrossChainSwap {
        is_terminal: false,
        ..closed_receive_row(Some(failure))
    };

    for row in [closed_receive_row(None), open] {
        crate::cross_chain::apply_synced_swap(&storage, &emitter, &row, true)
            .await
            .unwrap();
    }

    assert!(
        storage
            .get_payment_by_id("q_xyz".to_string())
            .await
            .is_err()
    );
    assert!(events.lock().unwrap().is_empty());
}

// ---- order lookup ----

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

/// Answers Orchestra's `/status`, `/submit` and its public explorer the way an
/// order lookup sees them, recording each request.
struct FakeOrchestra {
    quote_status: (u16, serde_json::Value),
    /// Explorer answers by the looked-up id. Any other id is not found.
    explorer: HashMap<String, (u16, serde_json::Value)>,
    /// The answers to `/submit` in turn. The last one repeats, and
    /// `NO_ANSWER` never answers.
    submit: std::sync::Mutex<Vec<(u16, serde_json::Value)>>,
    requests: std::sync::Mutex<Vec<String>>,
    /// The idempotency key of each `/submit`.
    submit_keys: std::sync::Mutex<Vec<String>>,
}

impl FakeOrchestra {
    fn new(
        quote_status: (u16, serde_json::Value),
        explorer: &[(&str, (u16, serde_json::Value))],
    ) -> Arc<Self> {
        Self::with_submit(quote_status, explorer, None)
    }

    fn with_submit(
        quote_status: (u16, serde_json::Value),
        explorer: &[(&str, (u16, serde_json::Value))],
        submit: Option<(u16, serde_json::Value)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            quote_status,
            explorer: explorer
                .iter()
                .map(|(id, response)| ((*id).to_string(), response.clone()))
                .collect(),
            submit: std::sync::Mutex::new(vec![submit.unwrap_or_else(unused)]),
            requests: std::sync::Mutex::new(Vec::new()),
            submit_keys: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// An Orchestra that answers `/submit` with `answers` in turn, the
    /// last one repeating.
    fn submitting(answers: Vec<(u16, serde_json::Value)>) -> Arc<Self> {
        Arc::new(Self {
            quote_status: unused(),
            explorer: HashMap::new(),
            submit: std::sync::Mutex::new(answers),
            requests: std::sync::Mutex::new(Vec::new()),
            submit_keys: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn respond((status, body): &(u16, serde_json::Value)) -> platform_utils::HttpResponse {
        platform_utils::HttpResponse {
            status: *status,
            body: body.to_string(),
            headers: HashMap::new(),
        }
    }
}

fn status_body(status: &str) -> serde_json::Value {
    let order = order(status);
    serde_json::json!({
        "order": {
            "id": order.id,
            "status": status,
            "sourceTxHash": order.source_tx_hash,
            "destinationTxHash": order.destination_tx_hash,
            "amountIn": order.amount_in,
            "amountOut": order.amount_out,
            "createdAt": order.created_at,
            "updatedAt": order.updated_at,
        },
        "stages": [],
    })
}

/// An explorer answer listing `(order id, status, superseded by)` orders
/// under quote `q_1`.
fn explorer_body(orders: &[(&str, &str, Option<&str>)]) -> serde_json::Value {
    let operations: Vec<serde_json::Value> = orders
        .iter()
        .map(|(id, status, successor)| {
            let mut operation = status_body(status)["order"].clone();
            operation["id"] = (*id).into();
            operation["quoteId"] = "q_1".into();
            operation["supersededByOperationId"] =
                successor.map_or(serde_json::Value::Null, Into::into);
            serde_json::json!({ "operation": operation, "partner": null, "refs": [] })
        })
        .collect();
    serde_json::json!({ "operations": operations, "nextOffset": null })
}

fn error_body(code: &str, message: &str) -> serde_json::Value {
    serde_json::json!({ "error": { "code": code, "message": message } })
}

fn unused() -> (u16, serde_json::Value) {
    (500, error_body("internal", "unused"))
}

/// A `/submit` status that makes the fake hang instead of answering.
const NO_ANSWER: u16 = 0;

#[macros::async_trait]
impl platform_utils::HttpClient for FakeOrchestra {
    async fn get(
        &self,
        url: String,
        headers: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        let headers = headers.unwrap_or_default();
        let token = headers.get("X-Read-Token").cloned().unwrap_or_default();
        let key = if headers.contains_key("Authorization") {
            ""
        } else {
            " (no key)"
        };
        let request = format!("GET {url} {token}").trim_end().to_string() + key;
        self.requests.lock().unwrap().push(request);
        match url.split_once("/explorer/operations?q=") {
            Some((_, id)) => Ok(Self::respond(
                self.explorer
                    .get(id)
                    .unwrap_or(&(404, error_body("not_found", "Operation not found"))),
            )),
            None => Ok(Self::respond(&self.quote_status)),
        }
    }

    async fn post(
        &self,
        url: String,
        headers: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        assert!(
            url.ends_with("/v1/orchestration/submit"),
            "unexpected POST {url}"
        );
        let key = headers
            .unwrap_or_default()
            .get("X-Idempotency-Key")
            .cloned()
            .unwrap_or_default();
        self.submit_keys.lock().unwrap().push(key);
        self.requests
            .lock()
            .unwrap()
            .push(format!("POST {url} {}", body.unwrap_or_default()));
        let answer = {
            let mut answers = self.submit.lock().unwrap();
            if answers.len() > 1 {
                answers.remove(0)
            } else {
                answers[0].clone()
            }
        };
        if answer.0 == NO_ANSWER {
            std::future::pending::<()>().await;
        }
        Ok(Self::respond(&answer))
    }

    async fn delete(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        _: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unreachable!("unexpected DELETE {url}")
    }
}

struct FixedOrchestraConfig;

#[macros::async_trait]
impl OrchestraConfigResolver for FixedOrchestraConfig {
    async fn resolve(&self) -> Result<OrchestraConfig, FlashnetError> {
        Ok(OrchestraConfig {
            base_url: "https://orchestra.test".to_string(),
            api_key: "key".to_string(),
        })
    }
}

fn quoter(http: Arc<FakeOrchestra>) -> OrchestraQuoter {
    OrchestraQuoter::new(
        Arc::new(FixedOrchestraConfig),
        None,
        Arc::new(FailingFiat),
        http,
    )
}

const QUOTE_STATUS: &str =
    "GET https://orchestra.test/v1/orchestration/status?quoteId=q_1 rt_quote";

fn explorer_request(id: &str) -> String {
    format!("GET https://orchestra.test/v1/explorer/operations?q={id} (no key)")
}

const SUBMIT_TIMEOUT: Duration = Duration::from_secs(10);

#[async_test_all]
async fn submit_quote_sends_only_the_quote_id() {
    let http = FakeOrchestra::submitting(vec![submitted("ord_1")]);
    let response = quoter(Arc::clone(&http))
        .submit_quote("q_1", SUBMIT_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(response.order_id, "ord_1");
    assert_eq!(
        response.read_token.map(|t| t.0).as_deref(),
        Some("rt_order")
    );
    assert_eq!(
        http.requests(),
        vec![r#"POST https://orchestra.test/v1/orchestration/submit {"quoteId":"q_1"}"#]
    );
}

#[async_test_all]
async fn submit_quote_retries_a_server_error_under_one_key() {
    let http = FakeOrchestra::submitting(vec![
        (500, error_body("internal", "down")),
        (502, error_body("bad_gateway", "down")),
        submitted("ord_1"),
    ]);
    let response = quoter(Arc::clone(&http))
        .submit_quote("q_1", SUBMIT_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(response.order_id, "ord_1");
    let keys = http.submit_keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 3);
    assert!(!keys[0].is_empty());
    assert!(keys.iter().all(|key| *key == keys[0]));
}

#[async_test_all]
async fn submit_quote_retries_a_submit_still_in_progress_under_one_key() {
    let http = FakeOrchestra::submitting(vec![
        (
            409,
            error_body("idempotency_in_progress", "Request in progress"),
        ),
        submitted("ord_1"),
    ]);
    let response = quoter(Arc::clone(&http))
        .submit_quote("q_1", SUBMIT_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(response.order_id, "ord_1");
    let keys = http.submit_keys.lock().unwrap().clone();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
}

#[async_test_all]
async fn submit_quote_gives_up_after_its_retries() {
    let http = FakeOrchestra::submitting(vec![(500, error_body("internal", "down"))]);
    assert!(
        quoter(Arc::clone(&http))
            .submit_quote("q_1", SUBMIT_TIMEOUT)
            .await
            .is_err()
    );
    assert_eq!(http.requests().len(), 3);
}

#[async_test_all]
async fn submit_quote_does_not_retry_a_rejection() {
    for rejection in [
        (409, error_body("conflict", "Conflict")),
        (429, error_body("rate_limited", "Too many requests")),
    ] {
        let http = FakeOrchestra::submitting(vec![rejection]);
        assert!(
            quoter(Arc::clone(&http))
                .submit_quote("q_1", SUBMIT_TIMEOUT)
                .await
                .is_err()
        );
        assert_eq!(http.requests().len(), 1);
    }
}

#[async_test_all]
async fn submit_quote_gives_up_at_its_timeout() {
    let http = FakeOrchestra::submitting(vec![(NO_ANSWER, serde_json::Value::Null)]);
    let result = quoter(Arc::clone(&http))
        .submit_quote("q_1", Duration::from_millis(50))
        .await;
    assert!(
        matches!(result, Err(FlashnetError::Network { code: None, .. })),
        "{result:?}"
    );
    assert_eq!(http.requests().len(), 1);
}

#[test_all]
fn a_submit_is_retried_after_a_transport_or_server_failure() {
    let network = |code| FlashnetError::Network {
        reason: String::new(),
        code,
    };
    assert!(is_retryable_submit_error(&network(None)));
    assert!(is_retryable_submit_error(&network(Some(408))));
    assert!(is_retryable_submit_error(&network(Some(503))));
    assert!(is_retryable_submit_error(
        &FlashnetError::RequestInProgress {
            reason: String::new(),
        }
    ));
    assert!(is_retryable_submit_error(
        &FlashnetError::RouteUnavailable {
            reason: String::new(),
            temporary: true,
        }
    ));
    assert!(!is_retryable_submit_error(&network(Some(429))));
    assert!(!is_retryable_submit_error(&FlashnetError::InvalidRequest {
        reason: String::new(),
        code: 400,
    }));
    assert!(!is_retryable_submit_error(&FlashnetError::Generic(
        String::new()
    )));
}

fn submitted(order_id: &str) -> (u16, serde_json::Value) {
    (
        200,
        serde_json::json!({
            "orderId": order_id, "status": "processing", "readToken": "rt_order",
        }),
    )
}

#[async_test_all]
async fn find_order_reads_by_quote_with_a_token() {
    let http = FakeOrchestra::new((200, status_body("completed")), &[]);
    let order = quoter(Arc::clone(&http))
        .find_order("q_1", Some("rt_quote"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::Completed);
    assert_eq!(http.requests(), vec![QUOTE_STATUS]);
}

#[async_test_all]
async fn find_order_finds_none_before_a_deposit() {
    let http = FakeOrchestra::new((404, error_body("not_found", "Order not found")), &[]);
    let order = quoter(Arc::clone(&http))
        .find_order("q_1", Some("rt_quote"))
        .await
        .unwrap();
    assert!(order.is_none());
    assert_eq!(http.requests(), vec![QUOTE_STATUS]);
}

#[async_test_all]
async fn find_order_reads_the_explorer_once_the_token_is_refused() {
    for refused in [
        (
            403,
            error_body("invalid_read_token", "readToken is invalid or expired"),
        ),
        (401, error_body("unauthorized", "Invalid API key")),
    ] {
        let http = FakeOrchestra::new(
            refused,
            &[("q_1", (200, explorer_body(&[("ord_1", "completed", None)])))],
        );
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", Some("rt_quote"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.status, OrderStatus::Completed);
        assert_eq!(
            http.requests(),
            vec![QUOTE_STATUS.to_string(), explorer_request("q_1")]
        );
    }
}

#[async_test_all]
async fn find_order_reads_the_explorer_without_a_token() {
    let http = FakeOrchestra::new(
        unused(),
        &[("q_1", (200, explorer_body(&[("ord_1", "swapping", None)])))],
    );
    let order = quoter(Arc::clone(&http))
        .find_order("q_1", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::Swapping);
    assert_eq!(http.requests(), vec![explorer_request("q_1")]);
}

#[async_test_all]
async fn find_order_finds_none_when_the_explorer_has_no_order() {
    let http = FakeOrchestra::new(unused(), &[]);
    assert!(
        quoter(http)
            .find_order("q_1", None)
            .await
            .unwrap()
            .is_none()
    );
}

#[async_test_all]
async fn find_order_skips_an_explorer_order_for_another_quote() {
    let http = FakeOrchestra::new(
        unused(),
        &[("q_2", (200, explorer_body(&[("ord_1", "completed", None)])))],
    );
    assert!(
        quoter(http)
            .find_order("q_2", None)
            .await
            .unwrap()
            .is_none()
    );
}

#[async_test_all]
async fn find_order_surfaces_a_misrouted_explorer_404() {
    let http = FakeOrchestra::new(
        unused(),
        &[("q_1", (404, serde_json::json!("404 Not Found")))],
    );
    assert!(quoter(http).find_order("q_1", None).await.is_err());
}

#[async_test_all]
async fn find_order_rejects_an_id_the_explorer_cannot_look_up() {
    let http = FakeOrchestra::new(
        unused(),
        &[(
            "q_typo",
            (
                400,
                error_body(
                    "invalid_query",
                    "q must be an order id, quote id, transaction id, or address",
                ),
            ),
        )],
    );
    assert!(matches!(
        quoter(http).find_order("q_typo", None).await,
        Err(SdkError::InvalidInput(_))
    ));
}

#[async_test_all]
async fn find_order_surfaces_a_provider_outage() {
    let http = FakeOrchestra::new(
        unused(),
        &[("q_1", (503, error_body("internal", "Down for maintenance")))],
    );
    assert!(quoter(http).find_order("q_1", None).await.is_err());
}

const SUBMIT: &str = r#"POST https://orchestra.test/v1/orchestration/submit {"quoteId":"q_1"}"#;

/// Order `ord_1` under quote `q_1`, paying out on `chain`.
fn delivery(status: &str, chain: &str, payment_hash: Option<&str>) -> Order {
    Order {
        destination_chain: Some(chain.to_string()),
        lightning_payment_hash: payment_hash.map(str::to_string),
        ..order(status)
    }
}

#[async_test_all]
async fn a_lightning_delivery_is_reread_for_its_payment_hash() {
    let mut status = status_body("completed");
    status["order"]["destinationChain"] = "lightning".into();
    status["order"]["lightningPaymentHash"] = "hash".into();
    let http = FakeOrchestra::with_submit((200, status), &[], Some(submitted("ord_1")));
    let order = quoter(Arc::clone(&http))
        .reread_lightning_delivery("q_1", delivery("completed", "lightning", None))
        .await;
    assert_eq!(order.lightning_payment_hash.as_deref(), Some("hash"));
    assert_eq!(http.requests(), vec![SUBMIT, ORDER_STATUS]);
}

#[async_test_all]
async fn a_failed_reread_keeps_the_delivery_read() {
    // A submit naming another order is a deposit another order recovered.
    for submit in [
        (429, error_body("rate_limited", "Too many requests")),
        submitted("ord_0"),
    ] {
        let http = FakeOrchestra::with_submit(unused(), &[], Some(submit));
        let order = quoter(Arc::clone(&http))
            .reread_lightning_delivery("q_1", delivery("completed", "lightning", None))
            .await;
        assert_eq!(order.status, OrderStatus::Completed);
        assert_eq!(order.lightning_payment_hash, None);
        assert_eq!(http.requests(), vec![SUBMIT]);
    }
}

#[async_test_all]
async fn only_a_completed_lightning_delivery_without_its_hash_is_reread() {
    for (status, chain, payment_hash) in [
        ("processing", "lightning", None),
        ("completed", "spark", None),
        ("completed", "lightning", Some("hash")),
    ] {
        let http = FakeOrchestra::new(unused(), &[]);
        let order = quoter(Arc::clone(&http))
            .reread_lightning_delivery("q_1", delivery(status, chain, payment_hash))
            .await;
        assert_eq!(order.lightning_payment_hash.as_deref(), payment_hash);
        assert!(http.requests().is_empty());
    }
}

const ORDER_STATUS: &str = "GET https://orchestra.test/v1/orchestration/status?id=ord_1 rt_order";

#[async_test_all]
async fn find_order_by_id_reads_with_the_token() {
    let http = FakeOrchestra::new((200, status_body("processing")), &[]);
    let order = quoter(Arc::clone(&http))
        .find_order_by_id("ord_1", Some("rt_order"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::Processing);
    assert_eq!(http.requests(), vec![ORDER_STATUS]);
}

#[async_test_all]
async fn find_order_by_id_reads_the_explorer_once_the_token_is_refused() {
    let http = FakeOrchestra::new(
        (
            403,
            error_body("invalid_read_token", "readToken is invalid or expired"),
        ),
        &[(
            "ord_1",
            (
                200,
                explorer_body(&[("ord_2", "completed", None), ("ord_1", "expired", None)]),
            ),
        )],
    );
    let order = quoter(Arc::clone(&http))
        .find_order_by_id("ord_1", Some("rt_order"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.id, "ord_1");
    assert_eq!(order.status, OrderStatus::Expired);
    assert_eq!(
        http.requests(),
        vec![ORDER_STATUS.to_string(), explorer_request("ord_1")]
    );
}

#[async_test_all]
async fn find_order_by_id_finds_none_when_the_explorer_has_no_order() {
    let http = FakeOrchestra::new(unused(), &[]);
    assert!(
        quoter(Arc::clone(&http))
            .find_order_by_id("ord_1", None)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(http.requests(), vec![explorer_request("ord_1")]);
}

#[async_test_all]
async fn find_order_prefers_the_order_that_recovered_a_replaced_deposit() {
    let http = FakeOrchestra::new(
        unused(),
        &[(
            "q_1",
            (
                200,
                explorer_body(&[
                    ("ord_1", "unfulfilled", Some("ord_2")),
                    ("ord_2", "completed", None),
                ]),
            ),
        )],
    );
    let order = quoter(Arc::clone(&http))
        .find_order("q_1", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.id, "ord_2");
    assert_eq!(http.requests(), vec![explorer_request("q_1")]);
}

#[async_test_all]
async fn find_order_follows_a_replaced_deposit_to_its_recovery() {
    let mut replaced = status_body("unfulfilled");
    replaced["order"]["supersededByOperationId"] = "ord_2".into();
    let http = FakeOrchestra::new(
        (200, replaced),
        &[(
            "ord_2",
            (200, explorer_body(&[("ord_2", "completed", None)])),
        )],
    );
    let order = quoter(Arc::clone(&http))
        .find_order("q_1", Some("rt_quote"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.id, "ord_2");
    assert_eq!(order.status, OrderStatus::Completed);
    assert_eq!(
        http.requests(),
        vec![QUOTE_STATUS.to_string(), explorer_request("ord_2")]
    );
}

#[async_test_all]
async fn find_order_keeps_the_order_read_when_its_successor_cannot_be_read() {
    let mut replaced = status_body("unfulfilled");
    replaced["order"]["supersededByOperationId"] = "ord_2".into();
    let http = FakeOrchestra::new(
        (200, replaced),
        &[(
            "ord_2",
            (429, error_body("rate_limited", "Too many requests")),
        )],
    );
    let order = quoter(http)
        .find_order("q_1", Some("rt_quote"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.id, "ord_1");
    assert_eq!(order.status, OrderStatus::Unfulfilled);
}

#[async_test_all]
async fn find_order_takes_the_oldest_of_several_live_orders() {
    let mut body = explorer_body(&[("ord_2", "refunded", None), ("ord_1", "completed", None)]);
    body["operations"][0]["operation"]["createdAt"] = "2026-10-29T11:00:00Z".into();
    let http = FakeOrchestra::new(unused(), &[("q_1", (200, body))]);
    let order = quoter(http).find_order("q_1", None).await.unwrap().unwrap();
    assert_eq!(order.id, "ord_1");
}

#[async_test_all]
async fn find_order_stops_following_a_recovery_loop() {
    let http = FakeOrchestra::new(
        unused(),
        &[
            (
                "q_1",
                (
                    200,
                    explorer_body(&[("ord_1", "unfulfilled", Some("ord_2"))]),
                ),
            ),
            (
                "ord_1",
                (
                    200,
                    explorer_body(&[("ord_1", "unfulfilled", Some("ord_2"))]),
                ),
            ),
            (
                "ord_2",
                (
                    200,
                    explorer_body(&[("ord_2", "unfulfilled", Some("ord_1"))]),
                ),
            ),
        ],
    );
    let order = quoter(Arc::clone(&http))
        .find_order("q_1", None)
        .await
        .unwrap();
    assert!(order.is_some());
    assert_eq!(http.requests().len(), 1 + MAX_RECOVERY_HOPS);
}

/// Answers Orchestra's `/estimate` and `/quote`, quoting whatever amount
/// is asked for, and records each request.
struct FakeQuoting {
    estimated_out: &'static str,
    quoted_out: &'static str,
    requests: std::sync::Mutex<Vec<String>>,
}

#[macros::async_trait]
impl platform_utils::HttpClient for FakeQuoting {
    async fn get(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        self.requests.lock().unwrap().push(format!("GET {url}"));
        let body = serde_json::json!({
            "estimatedOut": self.estimated_out, "feeAmount": "0", "feeBps": 0,
            "totalFeeAmount": "0", "feeAsset": "USDC",
        });
        Ok(platform_utils::HttpResponse {
            status: 200,
            body: body.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn post(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        let body = body.unwrap_or_default();
        self.requests
            .lock()
            .unwrap()
            .push(format!("POST {url} {body}"));
        let request: serde_json::Value = serde_json::from_str(&body).unwrap();
        let quote = serde_json::json!({
            "quoteId": "q_c2c", "depositAddress": "0x00000000000000000000000000000000000000d0",
            "amountIn": request["amount"], "estimatedOut": self.quoted_out,
            "feeAmount": "0", "totalFeeAmount": "0", "feeAsset": "USDC", "feeBps": 0,
            "expiresAt": "2026-09-23T07:08:28.560Z", "readToken": "rt_c2c",
        });
        Ok(platform_utils::HttpResponse {
            status: 200,
            body: quote.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn delete(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        _: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unreachable!("unexpected DELETE {url}")
    }
}

/// A `FiatService` quoting BTC at $75,000.
struct FixedFiat;

#[macros::async_trait]
impl FiatService for FixedFiat {
    async fn fetch_fiat_currencies(&self) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
        Ok(Vec::new())
    }
    async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
        Ok(vec![Rate {
            coin: "USD".to_string(),
            value: 75_000.0,
        }])
    }
}

/// Lists a Lightning to Base USDC route, estimates a 1% fee on it, and
/// answers `/onramp` with `responses` in turn, recording each order
/// request's body. Each order charges the amount it was asked for.
struct FakeOnramp {
    responses: std::sync::Mutex<Vec<(u16, serde_json::Value)>>,
    orders: std::sync::Mutex<Vec<serde_json::Value>>,
}

impl FakeOnramp {
    fn new(responses: Vec<(u16, serde_json::Value)>) -> Arc<Self> {
        Arc::new(Self {
            responses: std::sync::Mutex::new(responses),
            orders: std::sync::Mutex::new(Vec::new()),
        })
    }
}

#[macros::async_trait]
impl platform_utils::HttpClient for FakeOnramp {
    async fn get(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        if url.contains("/v1/orchestration/estimate") {
            let estimate = serde_json::json!({
                "estimatedOut": "8910000", "feeAmount": "90000", "feeBps": 100,
                "totalFeeAmount": "90000", "feeAsset": "USDC",
            });
            return Ok(platform_utils::HttpResponse {
                status: 200,
                body: estimate.to_string(),
                headers: HashMap::new(),
            });
        }
        assert!(
            url.contains("/v1/orchestration/limits"),
            "unexpected GET {url}"
        );
        let routes = serde_json::json!({ "routes": [{
            "sourceChain": "lightning", "sourceAsset": "BTC",
            "destinationChain": "base", "destinationAsset": "USDC",
            "source": {
                "chain": "lightning", "asset": "BTC", "contractAddress": null,
                "decimals": 8, "chainId": null,
            },
            "destination": {
                "chain": "base", "asset": "USDC", "contractAddress": BASE_USDC,
                "decimals": 6, "chainId": "8453",
            },
            "limits": {},
        }]});
        Ok(platform_utils::HttpResponse {
            status: 200,
            body: routes.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn post(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        assert!(
            url.ends_with("/v1/orchestration/onramp") || url.ends_with("/v1/orchestration/quote"),
            "unexpected POST {url}"
        );
        let order: serde_json::Value = serde_json::from_str(&body.unwrap_or_default()).unwrap();
        let (status, mut body) = self.responses.lock().unwrap().remove(0);
        if body.get("amountIn").is_some() {
            body["amountIn"] = order["amount"].clone();
        }
        self.orders.lock().unwrap().push(order);
        Ok(platform_utils::HttpResponse {
            status,
            body: body.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn delete(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        _: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unreachable!("unexpected DELETE {url}")
    }
}

const BASE_USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";

fn base_usdc_route() -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "base".to_string(),
        chain_id: Some("8453".to_string()),
        asset: "USDC".to_string(),
        contract_address: Some(BASE_USDC.to_string()),
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: vec![DeliveryMethod::Lightning],
        requested_amount: None,
    }
}

/// An onramp order for 12,320 sats delivering 9.17 USDC, as Orchestra
/// answered one with the `breez_sdk` affiliate.
fn base_usdc_onramp_order() -> serde_json::Value {
    serde_json::json!({
        "orderId": "ord_1", "quoteId": "q_1",
        "depositAddress": "lnbc123200n1pinvoice",
        "amountIn": "12320", "estimatedOut": "9170000",
        "feeAmount": "59241", "roundingFeeAmount": "1624", "feeBps": 64,
        "totalFeeAmount": "70062", "feeAsset": "USDC",
        "feeAssetDetails": {
            "chain": "solana", "asset": "USDC", "contractAddress": "EPjF", "decimals": 6,
        },
        "appFees": [{
            "affiliateId": "breez_sdk", "recipient": "spark1fees", "feeBps": 10,
            "amount": "9197",
        }],
        "expiresAt": "2026-11-10T22:47:46.800Z",
        "amountMode": "exact_in", "effectiveSlippageBps": 1000,
        "readToken": "rt_order",
    })
}

fn onramp_quoter(http: &Arc<FakeOnramp>, partner_id: Option<&str>) -> OrchestraQuoter {
    OrchestraQuoter::new(
        Arc::new(FixedOrchestraConfig),
        partner_id.map(str::to_string),
        Arc::new(FixedFiat),
        Arc::clone(http) as Arc<dyn platform_utils::HttpClient>,
    )
}

#[async_test_all]
async fn onramp_send_orders_exact_in_with_the_affiliates_and_refund_address() {
    let http = FakeOnramp::new(vec![(200, base_usdc_onramp_order())]);
    let order = onramp_quoter(&http, Some("p1"))
        .prepare_onramp_send(
            "0xrecipient",
            &base_usdc_route(),
            12_320,
            100,
            CrossChainFeeMode::FeesIncluded,
            Some("alice@cash.app"),
        )
        .await
        .unwrap();

    assert_eq!(
        *http.orders.lock().unwrap(),
        vec![serde_json::json!({
            "destinationChain": "base", "destinationAsset": "USDC",
            "recipientAddress": "0xrecipient", "amount": "12320",
            "amountMode": "exact_in", "refundAddress": "alice@cash.app",
            "tag": "p1", "affiliateIds": ["breez_sdk", "breez_p1"],
        })]
    );
    assert_eq!(order.order_id, "ord_1");
    let prepared = order.prepared;
    assert_eq!(prepared.quote_read_token.as_deref(), Some("rt_order"));
    let CrossChainProviderContext::Orchestra {
        quote_id,
        deposit_address,
        deposit_amount,
    } = prepared.provider_context
    else {
        panic!("not an Orchestra order");
    };
    assert_eq!(quote_id, "q_1");
    assert_eq!(deposit_address, "lnbc123200n1pinvoice");
    assert_eq!(deposit_amount, 12_320);
    assert_eq!(prepared.estimated_out, 9_170_000);
    assert_eq!(prepared.service_fee_amount, 70_062);
    assert_eq!(prepared.service_fee_asset.as_deref(), Some("USDC"));
    // 12,320 sats at $75,000 is $9.24.
    assert_eq!(prepared.asset_amount_in, 9_240_000);
    assert_eq!(prepared.expires_at, "2026-11-10T22:47:46.800Z");
}

/// A delivery that `reserve` plus `bps` of the amount come off, rejected
/// below `floor` and above `ceiling`. A Bitcoin on-chain exit in sats, or
/// with `usd_per_btc` set, a 6-decimal USD stablecoin rounded down to the
/// cent.
#[derive(Clone, Copy)]
struct FakeExit {
    reserve: u128,
    bps: u32,
    floor: u128,
    ceiling: Option<u128>,
    usd_per_btc: Option<u128>,
}

/// Lists one Lightning route to `destination`, answers `/estimate` with
/// `estimate` and `/quote` with `quote`, charging the amount each quote
/// asks for. Records the estimate URLs and the quote request bodies.
struct FakeNativeQuoting {
    destination: serde_json::Value,
    estimate: serde_json::Value,
    /// When set, `/estimate` prices a Bitcoin on-chain exit.
    exit: Option<FakeExit>,
    quote: serde_json::Value,
    /// Answers to `/quote` ahead of `quote`, in order.
    queued_quotes: std::sync::Mutex<Vec<serde_json::Value>>,
    estimates: std::sync::Mutex<Vec<String>>,
    quotes: std::sync::Mutex<Vec<serde_json::Value>>,
}

impl FakeNativeQuoting {
    fn new(
        destination: serde_json::Value,
        estimate: serde_json::Value,
        quote: serde_json::Value,
    ) -> Arc<Self> {
        Arc::new(Self {
            destination,
            estimate,
            exit: None,
            quote,
            queued_quotes: std::sync::Mutex::new(Vec::new()),
            estimates: std::sync::Mutex::new(Vec::new()),
            quotes: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn bitcoin_exit(exit: FakeExit, quote: serde_json::Value) -> Arc<Self> {
        Self::exit_to(&native_route("bitcoin", None, "BTC", 8), exit, quote)
    }

    fn exit_to(route: &CrossChainRoutePair, exit: FakeExit, quote: serde_json::Value) -> Arc<Self> {
        Arc::new(Self {
            destination: native_destination(route),
            estimate: serde_json::json!({}),
            exit: Some(exit),
            quote,
            queued_quotes: std::sync::Mutex::new(Vec::new()),
            estimates: std::sync::Mutex::new(Vec::new()),
            quotes: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn exit_estimate(&self, url: &str) -> (u16, serde_json::Value) {
        let Some(exit) = self.exit else {
            return (200, self.estimate.clone());
        };
        let amount: u128 = url
            .split(['?', '&'])
            .find_map(|param| param.strip_prefix("amount="))
            .unwrap()
            .parse()
            .unwrap();
        let value = exit
            .usd_per_btc
            .map_or(amount, |rate| amount.saturating_mul(rate) / 100);
        // Orchestra reports its own fee, but not the reserve.
        let provider_fee = value.saturating_mul(exit.bps.into()) / 10_000;
        let mut delivered = value
            .saturating_sub(exit.reserve)
            .saturating_sub(provider_fee);
        if exit.usd_per_btc.is_some() {
            delivered = delivered.saturating_sub(delivered % 10_000);
        }
        if delivered < exit.floor {
            let message = format!("Estimated output ({delivered}) is too small");
            return (
                400,
                serde_json::json!({ "error": {
                    "code": "amount_too_small", "message": message,
                }}),
            );
        }
        if exit.ceiling.is_some_and(|ceiling| delivered > ceiling) {
            let message = format!("Estimated output ({delivered}) is too large");
            return (
                400,
                serde_json::json!({ "error": {
                    "code": "amount_too_large", "message": message,
                }}),
            );
        }
        let fee_asset = if exit.usd_per_btc.is_some() {
            "USDC"
        } else {
            "BTC"
        };
        let mut estimate =
            native_quote(&delivered.to_string(), &provider_fee.to_string(), fee_asset);
        estimate["feeBps"] = exit.bps.into();
        (200, estimate)
    }

    fn quoter(self: &Arc<Self>, fiat: Arc<dyn FiatService>) -> OrchestraQuoter {
        OrchestraQuoter::new(
            Arc::new(FixedOrchestraConfig),
            None,
            fiat,
            Arc::clone(self) as Arc<dyn platform_utils::HttpClient>,
        )
    }
}

#[macros::async_trait]
impl platform_utils::HttpClient for FakeNativeQuoting {
    async fn get(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        let (status, body) = if url.contains("/v1/orchestration/estimate") {
            let answer = self.exit_estimate(&url);
            self.estimates.lock().unwrap().push(url);
            answer
        } else {
            assert!(
                url.contains("/v1/orchestration/limits"),
                "unexpected GET {url}"
            );
            let routes = serde_json::json!({ "routes": [{
                "sourceChain": "lightning", "sourceAsset": "BTC",
                "destinationChain": self.destination["chain"],
                "destinationAsset": self.destination["asset"],
                "source": {
                    "chain": "lightning", "asset": "BTC", "contractAddress": null,
                    "decimals": 8, "chainId": null,
                },
                "destination": self.destination,
                "limits": {},
            }]});
            (200, routes)
        };
        Ok(platform_utils::HttpResponse {
            status,
            body: body.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn post(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        assert!(
            url.ends_with("/v1/orchestration/quote") || url.ends_with("/v1/orchestration/onramp"),
            "unexpected POST {url}"
        );
        let request: serde_json::Value = serde_json::from_str(&body.unwrap_or_default()).unwrap();
        let mut queued = self.queued_quotes.lock().unwrap();
        let mut quote = if queued.is_empty() {
            self.quote.clone()
        } else {
            queued.remove(0)
        };
        drop(queued);
        quote["amountIn"] = request["amount"].clone();
        self.quotes.lock().unwrap().push(request);
        Ok(platform_utils::HttpResponse {
            status: 200,
            body: quote.to_string(),
            headers: HashMap::new(),
        })
    }

    async fn delete(
        &self,
        url: String,
        _: Option<HashMap<String, String>>,
        _: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unreachable!("unexpected DELETE {url}")
    }
}

fn native_route(
    chain: &str,
    chain_id: Option<&str>,
    asset: &str,
    decimals: u8,
) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: chain.to_string(),
        chain_id: chain_id.map(str::to_string),
        asset: asset.to_string(),
        contract_address: None,
        decimals,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: vec![DeliveryMethod::Lightning],
        requested_amount: None,
    }
}

fn native_destination(route: &CrossChainRoutePair) -> serde_json::Value {
    serde_json::json!({
        "chain": route.chain, "asset": route.asset, "contractAddress": null,
        "decimals": route.decimals, "chainId": route.chain_id,
    })
}

fn native_quote(estimated_out: &str, total_fee: &str, fee_asset: &str) -> serde_json::Value {
    serde_json::json!({
        "quoteId": "q_1", "depositAddress": "lnbc1pinvoice",
        "amountIn": "0", "estimatedOut": estimated_out,
        "feeAmount": total_fee, "totalFeeAmount": total_fee, "feeAsset": fee_asset,
        "feeAssetDetails": { "decimals": if fee_asset == "BTC" { 8 } else { 6 } },
        "feeBps": 65, "expiresAt": "2026-11-23T12:02:00.000Z",
    })
}

/// Each affiliate plan's ids reach Orchestra on estimates and quotes.
#[async_test_all]
async fn estimates_and_quotes_carry_the_affiliate_ids_of_their_plan() {
    for (plan, ids) in [
        (AffiliatePlan::Sdk, vec!["breez_sdk", "breez_p1"]),
        (AffiliatePlan::StableBalance, vec!["breez_sdk_stable"]),
    ] {
        let answer = native_quote("1290000", "12059", "USDB");
        let http = FakeNativeQuoting::new(serde_json::json!({}), answer.clone(), answer);
        let quoter = OrchestraQuoter::new(
            Arc::new(FixedOrchestraConfig),
            Some("p1".to_string()),
            Arc::new(FixedFiat),
            Arc::clone(&http) as Arc<dyn platform_utils::HttpClient>,
        );
        quoter
            .estimate(
                &EstimateRequest {
                    source_chain: "spark".to_string(),
                    source_asset: "BTC".to_string(),
                    destination_chain: "spark".to_string(),
                    destination_asset: "USDB".to_string(),
                    amount: "3000".to_string(),
                    amount_mode: Some(AmountMode::ExactIn),
                    affiliate_ids: Vec::new(),
                    affiliate_error_mode: None,
                },
                plan,
            )
            .await
            .unwrap();
        quoter
            .quote(
                &QuoteRequest {
                    source_chain: "spark".to_string(),
                    source_asset: "BTC".to_string(),
                    destination_chain: "spark".to_string(),
                    destination_asset: "USDB".to_string(),
                    amount: "3000".to_string(),
                    recipient_address: "spark1invoice".to_string(),
                    amount_mode: Some(AmountMode::ExactIn),
                    refund_address: None,
                    slippage_bps: Some(10),
                    zeroconf_enabled: None,
                    app_fees: Vec::new(),
                    affiliate_ids: Vec::new(),
                    affiliate_error_mode: None,
                    tag: None,
                },
                plan,
            )
            .await
            .unwrap();

        let estimate = http.estimates.lock().unwrap()[0].replace("%2C", ",");
        assert!(
            estimate.contains(&format!("affiliateIds={}", ids.join(","))),
            "{plan:?}: {estimate}"
        );
        assert_eq!(
            http.quotes.lock().unwrap()[0]["affiliateIds"],
            serde_json::json!(ids),
            "{plan:?}"
        );
    }
}

#[async_test_all]
async fn lightning_send_to_a_native_coin_adds_the_fees_on_top_in_sats() {
    let route = native_route("base", Some("8453"), "ETH", 18);
    // 100,000 sats buy 0.0395 ETH after a 0.377 USDC fee.
    let http = FakeNativeQuoting::new(
        native_destination(&route),
        native_quote("39500000000000000", "377000", "USDC"),
        native_quote("39600000000000000", "377000", "USDC"),
    );
    let prepared = http
        .quoter(Arc::new(FixedFiat))
        .quote_send(
            "0xrecipient",
            &route,
            100_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await
        .unwrap();

    let estimates = http.estimates.lock().unwrap().clone();
    let [estimate] = estimates.as_slice() else {
        panic!("expected one estimate, got {estimates:?}");
    };
    // The amount is probed as given, not converted at USD parity.
    assert!(estimate.contains("amount=100000"), "{estimate}");
    assert!(estimate.contains("affiliateIds=breez_sdk"), "{estimate}");
    let quote = http.quotes.lock().unwrap()[0].clone();
    // 0.377 USDC at $75,000 is 502.67 sats, rounded up.
    assert_eq!(quote["amount"], "100503");
    assert_eq!(quote["affiliateIds"], serde_json::json!(["breez_sdk"]));
    assert_eq!(prepared.amount_in, 100_503);
    assert_eq!(prepared.estimated_out, 39_600_000_000_000_000);
    assert_eq!(prepared.asset_amount_in, prepared.estimated_out);
    assert_eq!(prepared.fee_amount, 0);
    assert_eq!(prepared.service_fee_amount, 377_000);
    assert_eq!(prepared.service_fee_asset.as_deref(), Some("USDC"));
}

#[async_test_all]
async fn lightning_send_to_a_native_coin_rejects_a_quote_short_of_the_estimate() {
    let route = native_route("base", Some("8453"), "ETH", 18);
    let http = FakeNativeQuoting::new(
        native_destination(&route),
        native_quote("39500000000000000", "377000", "USDC"),
        // 2% short of what the payment buys before fees.
        native_quote("38900000000000000", "377000", "USDC"),
    );
    let result = http
        .quoter(Arc::new(FixedFiat))
        .quote_send(
            "0xrecipient",
            &route,
            100_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await;
    assert!(
        matches!(&result, Err(SdkError::InvalidInput(message)) if message.contains("drift")),
        "{result:?}"
    );
    // Quoted again with the 0.0008 ETH shortfall at the estimate's rate.
    let amounts: Vec<_> = http
        .quotes
        .lock()
        .unwrap()
        .iter()
        .map(|quote| quote["amount"].clone())
        .collect();
    assert_eq!(amounts, ["100503", "102528"]);
}

#[async_test_all]
async fn lightning_send_to_a_native_coin_quotes_again_past_a_cost_the_estimate_leaves_out() {
    let route = native_route("tron", Some("728126428"), "TRX", 6);
    // 2,000 sats buy 4.4 TRX after a 0.01 USDC fee. The quote takes 1 TRX
    // more, as Tron does to activate a new account.
    let http = FakeNativeQuoting::new(
        native_destination(&route),
        native_quote("4400000", "10000", "USDC"),
        native_quote("4432000", "10000", "USDC"),
    );
    http.queued_quotes
        .lock()
        .unwrap()
        .push(native_quote("3431000", "10000", "USDC"));
    let prepared = http
        .quoter(Arc::new(FixedFiat))
        .quote_send(
            "Trecipient",
            &route,
            2_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await
        .unwrap();

    // The 1 TRX shortfall of 4.431017 TRX is 455 sats at the estimate's
    // rate.
    let amounts: Vec<_> = http
        .quotes
        .lock()
        .unwrap()
        .iter()
        .map(|quote| quote["amount"].clone())
        .collect();
    assert_eq!(amounts, ["2014", "2469"]);
    assert_eq!(prepared.amount_in, 2_469);
    assert_eq!(prepared.estimated_out, 4_432_000);
}

#[async_test_all]
async fn lightning_send_to_bitcoin_on_chain_counts_the_exit_reserve_as_fee() {
    let route = native_route("bitcoin", None, "BTC", 8);
    // Orchestra reports a 100-sat fee at 10 bp, but 2,290 sats never
    // arrive.
    let mut estimate = native_quote("97710", "100", "BTC");
    estimate["feeBps"] = 10.into();
    let http = FakeNativeQuoting::new(
        native_destination(&route),
        estimate,
        native_quote("99990", "100", "BTC"),
    );
    let prepared = http
        .quoter(Arc::new(FailingFiat))
        .quote_send(
            "bc1qrecipient",
            &route,
            100_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await
        .unwrap();

    // 102,293 sats pay the 2,190-sat reserve and 10 bp, and deliver 100,000.
    assert_eq!(prepared.amount_in, 102_293);
    assert_eq!(prepared.estimated_out, 99_990);
    assert_eq!(prepared.service_fee_amount, 2_303);
    assert_eq!(prepared.service_fee_asset, None);
    // Orchestra rejects a fee plan on a route that only moves BTC.
    let estimate = http.estimates.lock().unwrap()[0].clone();
    assert!(!estimate.contains("affiliateIds"), "{estimate}");
    let quote = http.quotes.lock().unwrap()[0].clone();
    assert!(quote.get("affiliateIds").is_none(), "{quote}");
    assert!(quote.get("affiliateErrorMode").is_none(), "{quote}");
}

const EXIT: FakeExit = FakeExit {
    reserve: 1_470,
    bps: 25,
    floor: 8_530,
    ceiling: None,
    usd_per_btc: None,
};

#[async_test_all]
async fn lightning_send_to_bitcoin_on_chain_sizes_the_fee_above_the_exit_minimum() {
    // 9,000 sats clear the 8,530-sat minimum, but less the 1,492-sat fee
    // they don't.
    let http = FakeNativeQuoting::bitcoin_exit(EXIT, native_quote("9000", "25", "BTC"));
    let prepared = http
        .quoter(Arc::new(FailingFiat))
        .quote_send(
            "bc1qrecipient",
            &native_route("bitcoin", None, "BTC", 8),
            9_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await
        .unwrap();

    let estimates = http.estimates.lock().unwrap().clone();
    let [first, doubled, sized] = estimates.as_slice() else {
        panic!("expected three estimates, got {estimates:?}");
    };
    assert!(first.contains("amount=9000"), "{first}");
    // 18,000 sats pay a 1,515-sat fee. 10,497 sats pay the 1,470-sat
    // reserve and 25 bp, and deliver at least 9,000.
    assert!(doubled.contains("amount=18000"), "{doubled}");
    assert!(sized.contains("amount=10515"), "{sized}");
    assert_eq!(prepared.amount_in, 10_497);
    assert_eq!(prepared.estimated_out, 9_000);
    assert_eq!(prepared.service_fee_amount, 1_497);
}

#[async_test_all]
async fn lightning_send_to_bitcoin_on_chain_below_the_exit_minimum_fails() {
    let http = FakeNativeQuoting::bitcoin_exit(EXIT, native_quote("8000", "25", "BTC"));
    let result = http
        .quoter(Arc::new(FailingFiat))
        .quote_send(
            "bc1qrecipient",
            &native_route("bitcoin", None, "BTC", 8),
            8_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await;

    assert!(
        matches!(
            result,
            Err(SdkError::CrossChainAmountOutOfRange {
                too_small: true,
                ..
            })
        ),
        "{result:?}"
    );
    assert!(http.quotes.lock().unwrap().is_empty());
}

/// USDT on Tron: a $1.15 delivery cost and 10 bp come off, at $74,250 a
/// bitcoin, and less than $5 delivered is rejected.
const TRON_USDT_EXIT: FakeExit = FakeExit {
    reserve: 1_150_000,
    bps: 10,
    floor: 5_000_000,
    ceiling: None,
    usd_per_btc: Some(74_250),
};

fn tron_usdt_route() -> CrossChainRoutePair {
    let mut route = native_route("tron", Some("728126428"), "USDT", 6);
    route.accepted_assets = vec![CrossChainAcceptedAsset {
        asset: SparkAsset::Bitcoin,
        limits: Some(CrossChainRouteLimits {
            min_amount: Some(1_200),
            max_amount: None,
            min_usd_cents: Some(500),
            max_usd_cents: None,
        }),
    }];
    route
}

async fn send_to_tron_usdt(
    http: &Arc<FakeNativeQuoting>,
    amount: u128,
) -> Result<CrossChainSendPrepared, SdkError> {
    http.quoter(Arc::new(FixedFiat))
        .quote_send(
            "Trecipient",
            &tron_usdt_route(),
            amount,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await
}

fn estimated_amounts(http: &FakeNativeQuoting) -> Vec<u128> {
    http.estimates
        .lock()
        .unwrap()
        .iter()
        .map(|url| {
            url.split(['?', '&'])
                .find_map(|param| param.strip_prefix("amount="))
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect()
}

#[async_test_all]
async fn send_to_a_stablecoin_sizes_past_a_fixed_cost_the_first_probe_misses() {
    let http = FakeNativeQuoting::exit_to(
        &tron_usdt_route(),
        TRON_USDT_EXIT,
        native_quote("5100000", "6260", "USDC"),
    );
    // 6,680 sats is $5.01 at $75,000.
    let prepared = send_to_tron_usdt(&http, 6_680).await.unwrap();

    // 6,680 sats deliver $3.80 and 13,360 deliver $8.75. $3.73 less at
    // $75,000 less the 10 bp fee, with 1% of that kept in, is 8,432 sats,
    // which deliver $5.10 at Orchestra's price.
    assert_eq!(estimated_amounts(&http), vec![6_680, 13_360, 8_432]);
    assert_eq!(http.quotes.lock().unwrap()[0]["amount"], "8432");
    assert_eq!(prepared.amount_in, 8_432);
    assert_eq!(prepared.estimated_out, 5_100_000);
}

#[async_test_all]
async fn send_to_a_stablecoin_below_its_delivery_minimum_fails() {
    let http = FakeNativeQuoting::exit_to(
        &tron_usdt_route(),
        TRON_USDT_EXIT,
        native_quote("3760000", "4950", "USDC"),
    );
    // 5,000 sats is $3.75 at $75,000.
    let result = send_to_tron_usdt(&http, 5_000).await;

    assert_eq!(estimated_amounts(&http), vec![5_000, 10_000, 6_698]);
    assert!(
        matches!(
            result,
            Err(SdkError::CrossChainAmountOutOfRange {
                too_small: true,
                bound_usd_cents: Some(500),
                ..
            })
        ),
        "{result:?}"
    );
    assert!(http.quotes.lock().unwrap().is_empty());
}

#[async_test_all]
async fn send_to_a_stablecoin_stops_doubling_a_rejected_probe() {
    let http = FakeNativeQuoting::exit_to(
        &tron_usdt_route(),
        TRON_USDT_EXIT,
        native_quote("0", "0", "USDC"),
    );
    let result = send_to_tron_usdt(&http, 500).await;

    assert_eq!(estimated_amounts(&http), vec![500, 1_000, 2_000, 4_000]);
    assert!(
        matches!(
            result,
            Err(SdkError::CrossChainAmountOutOfRange {
                too_small: true,
                ..
            })
        ),
        "{result:?}"
    );
}

#[async_test_all]
async fn send_to_a_stablecoin_adds_a_fixed_cost_rather_than_scaling_it() {
    let http = FakeNativeQuoting::exit_to(
        &tron_usdt_route(),
        TRON_USDT_EXIT,
        native_quote("7010000", "8171", "USDC"),
    );
    // 9,333 sats is $7.00 at $75,000.
    let prepared = send_to_tron_usdt(&http, 9_333).await.unwrap();

    // 9,333 sats deliver $5.77. Scaling by that asks 11,322 sats. The $1.24
    // short at $75,000 less the 10 bp fee, plus 1%, asks 11,005, which
    // deliver $7.01 at Orchestra's price.
    assert_eq!(estimated_amounts(&http), vec![9_333]);
    assert_eq!(http.quotes.lock().unwrap()[0]["amount"], "11005");
    assert_eq!(prepared.amount_in, 11_005);
}

#[async_test_all]
async fn send_to_a_stablecoin_at_its_minimum_clears_a_higher_provider_price() {
    // Orchestra prices bitcoin 0.5% above the SDK's $75,000.
    let exit = FakeExit {
        usd_per_btc: Some(75_375),
        ..TRON_USDT_EXIT
    };
    let http = FakeNativeQuoting::exit_to(
        &tron_usdt_route(),
        exit,
        native_quote("5030000", "6186", "USDC"),
    );
    // 6,667 sats is $5.00 at $75,000.
    let prepared = send_to_tron_usdt(&http, 6_667).await.unwrap();

    // 13,334 sats deliver $8.89. Moving $3.88 back at the SDK's price
    // without the 1% kept in leaves under $5.
    assert_eq!(estimated_amounts(&http), vec![6_667, 13_334, 8_208]);
    assert_eq!(prepared.amount_in, 8_208);
}

#[async_test_all]
async fn send_to_a_stablecoin_keeps_the_rejection_when_doubling_overshoots() {
    let exit = FakeExit {
        ceiling: Some(6_000_000),
        ..TRON_USDT_EXIT
    };
    let http = FakeNativeQuoting::exit_to(&tron_usdt_route(), exit, native_quote("0", "0", "USDC"));
    // 6,680 sats deliver $3.80 and 13,360 deliver $8.75, over the $6 ceiling.
    let result = send_to_tron_usdt(&http, 6_680).await;

    assert_eq!(estimated_amounts(&http), vec![6_680, 13_360]);
    assert!(
        matches!(
            result,
            Err(SdkError::CrossChainAmountOutOfRange {
                too_small: true,
                bound_usd_cents: Some(500),
                ..
            })
        ),
        "{result:?}"
    );
}

fn probe(probe_in: u128, probe_out: u128) -> SizedDeposit {
    SizedDeposit {
        required_in: probe_in,
        target: probe_out,
        probe_in,
        probe_out,
        fee_bps: 0,
    }
}

#[test_all]
fn deposit_at_rate_moves_from_the_probe_at_the_rate_with_a_margin() {
    // A probe of 100,000 delivering 30,000, at 2 in per 1 out. 1% of each
    // move goes toward the larger deposit.
    let accepted = probe(100_000, 30_000);
    assert_eq!(deposit_at_rate(30_000, &accepted, 2, 1).unwrap(), 100_000);
    assert_eq!(deposit_at_rate(10_000, &accepted, 2, 1).unwrap(), 60_400);
    assert_eq!(deposit_at_rate(55_000, &accepted, 2, 1).unwrap(), 150_500);
}

#[test_all]
fn deposit_at_rate_rounds_toward_the_larger_deposit() {
    let accepted = probe(100_000, 30_000);
    // 3,333.3 less in, of which 34 stays, and 3,333.3 more in, plus 34.
    assert_eq!(deposit_at_rate(29_000, &accepted, 10, 3).unwrap(), 96_701);
    assert_eq!(deposit_at_rate(31_000, &accepted, 10, 3).unwrap(), 103_368);
}

#[test_all]
fn deposit_at_rate_rejects_a_zero_rate() {
    assert!(deposit_at_rate(30, &probe(100, 20), 2, 0).is_err());
}

#[test_all]
fn one_cent_follows_the_decimals() {
    assert_eq!(one_cent(6), 10_000);
    assert_eq!(one_cent(8), 1_000_000);
    assert_eq!(one_cent(18), 10_000_000_000_000_000);
    assert_eq!(one_cent(0), 1);
}

#[test_all]
fn only_a_route_that_moves_btc_alone_takes_no_fee_plan() {
    assert!(!takes_fee_plan("BTC", "BTC"));
    assert!(!takes_fee_plan("btc", "BTC"));
    assert!(takes_fee_plan("BTC", "ETH"));
    assert!(takes_fee_plan("BTC", "USDC"));
    assert!(takes_fee_plan("USDC", "BTC"));
}

#[async_test_all]
async fn onramp_send_to_bitcoin_on_chain_names_no_affiliates() {
    let route = native_route("bitcoin", None, "BTC", 8);
    let http = FakeNativeQuoting::new(
        native_destination(&route),
        serde_json::json!({}),
        base_usdc_onramp_order(),
    );
    http.quoter(Arc::new(FailingFiat))
        .prepare_onramp_send(
            "bc1qrecipient",
            &route,
            20_000,
            100,
            CrossChainFeeMode::FeesIncluded,
            Some("alice@cash.app"),
        )
        .await
        .unwrap();

    let order = http.quotes.lock().unwrap()[0].clone();
    assert_eq!(order["destinationChain"], "bitcoin");
    assert_eq!(order["refundAddress"], "alice@cash.app");
    assert!(order.get("affiliateIds").is_none(), "{order}");
}

#[async_test_all]
async fn lightning_send_to_a_native_coin_with_fees_included_charges_the_amount() {
    let route = native_route("solana", Some("solana:5eykt"), "SOL", 9);
    let http = FakeNativeQuoting::new(
        native_destination(&route),
        serde_json::json!({}),
        native_quote("423086746", "200000", "USDC"),
    );
    let prepared = http
        .quoter(Arc::new(FailingFiat))
        .quote_send(
            "So1recipient",
            &route,
            50_000,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesIncluded,
            None,
        )
        .await
        .unwrap();

    assert!(http.estimates.lock().unwrap().is_empty());
    assert_eq!(prepared.amount_in, 50_000);
    assert_eq!(prepared.asset_amount_in, 423_086_746);
}

#[async_test_all]
async fn lightning_quote_send_carries_the_refund_address() {
    let http = FakeOnramp::new(vec![(200, base_usdc_onramp_order())]);
    let prepared = onramp_quoter(&http, None)
        .quote_send(
            "0xrecipient",
            &base_usdc_route(),
            12_320,
            DeliveryMethod::Lightning,
            None,
            100,
            CrossChainFeeMode::FeesIncluded,
            Some("alice@cash.app"),
        )
        .await
        .unwrap();

    let requests = http.orders.lock().unwrap().clone();
    let [request] = requests.as_slice() else {
        panic!("expected one quote, got {requests:?}");
    };
    assert_eq!(request["sourceChain"], "lightning");
    assert_eq!(request["refundAddress"], "alice@cash.app");
    assert_eq!(prepared.amount_in, 12_320);
}

#[async_test_all]
async fn onramp_send_fails_when_the_refund_address_is_ignored() {
    let mut order = base_usdc_onramp_order();
    order["ignoredFields"] = serde_json::json!(["refundAddress"]);
    let http = FakeOnramp::new(vec![(200, order)]);
    let result = onramp_quoter(&http, None)
        .prepare_onramp_send(
            "0xrecipient",
            &base_usdc_route(),
            12_320,
            100,
            CrossChainFeeMode::FeesIncluded,
            Some("alice@cash.app"),
        )
        .await;
    assert!(
        matches!(&result, Err(SdkError::InvalidInput(m)) if m.contains("refund")),
        "{:?}",
        result.err()
    );
}

#[async_test_all]
async fn onramp_send_retries_without_a_rejected_partner_affiliate() {
    let rejected = serde_json::json!({ "error": {
        "code": "invalid_request", "message": "Unknown affiliateId: breez_p1",
    }});
    let http = FakeOnramp::new(vec![(400, rejected), (200, base_usdc_onramp_order())]);
    let order = onramp_quoter(&http, Some("p1"))
        .prepare_onramp_send(
            "0xrecipient",
            &base_usdc_route(),
            12_320,
            100,
            CrossChainFeeMode::FeesIncluded,
            None,
        )
        .await
        .unwrap();

    assert_eq!(order.order_id, "ord_1");
    let affiliates: Vec<_> = http
        .orders
        .lock()
        .unwrap()
        .iter()
        .map(|order| order["affiliateIds"].clone())
        .collect();
    assert_eq!(
        affiliates,
        vec![
            serde_json::json!(["breez_sdk", "breez_p1"]),
            serde_json::json!(["breez_sdk"]),
        ]
    );
}

#[async_test_all]
async fn onramp_send_with_fees_excluded_rejects_an_order_short_of_the_target() {
    let order_out = |estimated_out: &str| {
        let mut order = base_usdc_onramp_order();
        order["estimatedOut"] = estimated_out.into();
        order
    };
    let send = |http: Arc<FakeOnramp>| async move {
        // 12,000 sats at $75,000 is a 9 USDC target.
        onramp_quoter(&http, None)
            .prepare_onramp_send(
                "0xrecipient",
                &base_usdc_route(),
                12_000,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
    };

    // The source is sized up to cover the estimated 1% fee.
    let http = FakeOnramp::new(vec![(200, order_out("8910000"))]);
    let order = send(Arc::clone(&http)).await.unwrap();
    let amount = http.orders.lock().unwrap()[0]["amount"].clone();
    assert_eq!(amount, "12121");
    assert_eq!(order.prepared.amount_in, 12_121);

    // 1% short of 9 USDC is the most 100 bps allows. The order is
    // replaced once, sized up by the shortfall.
    let http = FakeOnramp::new(vec![
        (200, order_out("8909999")),
        (200, order_out("8909999")),
    ]);
    let result = send(Arc::clone(&http)).await;
    assert!(
        matches!(&result, Err(SdkError::InvalidInput(msg)) if msg.contains("slippage")),
        "{:?}",
        result.err()
    );
    let amounts: Vec<_> = http
        .orders
        .lock()
        .unwrap()
        .iter()
        .map(|order| order["amount"].clone())
        .collect();
    assert_eq!(amounts, ["12121", "12243"]);
}

#[async_test_all]
async fn onramp_send_with_fees_excluded_replaces_an_order_short_by_a_fixed_cost() {
    let order_out = |estimated_out: &str| {
        let mut order = base_usdc_onramp_order();
        order["estimatedOut"] = estimated_out.into();
        order
    };
    // The first order delivers 1 USDC less than the estimate.
    let http = FakeOnramp::new(vec![
        (200, order_out("7910000")),
        (200, order_out("9010000")),
    ]);
    let order = onramp_quoter(&http, None)
        .prepare_onramp_send(
            "0xrecipient",
            &base_usdc_route(),
            12_000,
            100,
            CrossChainFeeMode::FeesExcluded,
            None,
        )
        .await
        .unwrap();

    // The 1.09 USDC shortfall of 9 USDC is 1,469 sats at the estimate's rate.
    let amounts: Vec<_> = http
        .orders
        .lock()
        .unwrap()
        .iter()
        .map(|order| order["amount"].clone())
        .collect();
    assert_eq!(amounts, ["12121", "13590"]);
    assert_eq!(order.prepared.amount_in, 13_590);
    assert_eq!(order.prepared.estimated_out, 9_010_000);
}

#[async_test_all]
async fn onramp_send_rejects_an_order_held_for_review() {
    let held = serde_json::json!({ "orderId": "ord_1", "status": "awaiting_approval" });
    let http = FakeOnramp::new(vec![(202, held)]);
    let result = onramp_quoter(&http, None)
        .prepare_onramp_send(
            "0xrecipient",
            &base_usdc_route(),
            12_320,
            100,
            CrossChainFeeMode::FeesIncluded,
            None,
        )
        .await;
    assert!(
        matches!(&result, Err(SdkError::Generic(msg)) if msg.contains("reviewing")),
        "{:?}",
        result.err()
    );
}

#[async_test_all]
async fn quote_deposit_sizes_a_deposit_between_two_18_decimal_stablecoins() {
    // 100 USDT is 10^20 base units on both sides of BSC USDC to BSC USDT.
    let http = Arc::new(FakeQuoting {
        estimated_out: "99850000000000000000",
        quoted_out: "100000000000000000000",
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let quoter = OrchestraQuoter::new(
        Arc::new(FixedOrchestraConfig),
        None,
        Arc::new(FailingFiat),
        Arc::clone(&http) as Arc<dyn platform_utils::HttpClient>,
    );
    let source = CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "bsc".to_string(),
        chain_id: Some("56".to_string()),
        asset: "USDC".to_string(),
        contract_address: Some("0x8AC76a51cc950d9822D68b83fE1Ad97B32Cd580d".to_string()),
        decimals: 18,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    };
    let destination = DepositDestination {
        chain: "bsc".to_string(),
        asset: "USDT".to_string(),
        decimals: 18,
        token_identifier: None,
    };

    let quote = quoter
        .quote_deposit(
            &source,
            &destination,
            None,
            "0x0000000000000000000000000000000000000001",
            100_000_000_000_000_000_000,
            100,
            CrossChainFeeMode::FeesExcluded,
            0,
            None,
        )
        .await
        .unwrap();

    let deposit = quote.prepared.info.deposit_amount;
    assert!(
        (100_150_000_000_000_000_000..100_160_000_000_000_000_000).contains(&deposit),
        "the deposit covers the 0.15% the estimate falls short: {deposit}"
    );
}

#[async_test_all]
async fn quote_deposit_sizes_a_deposit_between_two_chains() {
    let http = Arc::new(FakeQuoting {
        estimated_out: "10000000",
        quoted_out: "10000000",
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let quoter = OrchestraQuoter::new(
        Arc::new(FixedOrchestraConfig),
        None,
        Arc::new(FailingFiat),
        Arc::clone(&http) as Arc<dyn platform_utils::HttpClient>,
    );
    // USDT on BSC has 18 decimals, USDC on Base 6.
    let source = CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "bsc".to_string(),
        chain_id: Some("56".to_string()),
        asset: "USDT".to_string(),
        contract_address: Some("0x55d398326f99059fF775485246999027B3197955".to_string()),
        decimals: 18,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    };
    let destination = DepositDestination {
        chain: "base".to_string(),
        asset: "USDC".to_string(),
        decimals: 6,
        token_identifier: None,
    };

    let quote = quoter
        .quote_deposit(
            &source,
            &destination,
            None,
            "0x0000000000000000000000000000000000000001",
            10_000_000,
            100,
            CrossChainFeeMode::FeesExcluded,
            0,
            Some("0x0000000000000000000000000000000000000002"),
        )
        .await
        .unwrap();

    let requests = http.requests.lock().unwrap().clone();
    let [estimate, quote_request] = requests.as_slice() else {
        panic!("expected an estimate and a quote, got {requests:?}");
    };
    assert!(estimate.contains("sourceChain=bsc"), "{estimate}");
    assert!(estimate.contains("destinationChain=base"), "{estimate}");
    assert!(
        estimate.contains("amount=10000000000000000000"),
        "the probe is 10 USDC rescaled to 18 decimals: {estimate}"
    );
    assert!(quote_request.contains("\"destinationAsset\":\"USDC\""));
    assert!(
        quote_request.contains("\"refundAddress\":\"0x0000000000000000000000000000000000000002\"")
    );

    let prepared = quote.prepared;
    assert_eq!(prepared.info.quote_id, "q_c2c");
    assert_eq!(prepared.quote_read_token.as_deref(), Some("rt_c2c"));
    assert!(prepared.info.deposit_amount >= 10_000_000_000_000_000_000);
    assert_eq!(prepared.info.expected_received_amount, 10_000_000);
    assert_eq!(prepared.info.destination_asset, "USDC");
    assert_eq!(prepared.info.token_identifier, None);
    // The deposit, in the payer's token's base units, on its contract and chain.
    assert_eq!(
        prepared.payment_request,
        format!(
            "ethereum:0x55d398326f99059fF775485246999027B3197955@56/transfer\
                 ?address=0x00000000000000000000000000000000000000d0&uint256={}",
            prepared.info.deposit_amount
        )
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn linking_a_payment_marks_a_lightning_row_paid() {
    let storage = sqlite_storage();
    let adapter = OrchestraStorageAdapter::new(Arc::clone(&storage));
    let lightning = lightning_receive_row("6500");
    let other = OrchestraSwapData {
        quote_id: "q_other".to_string(),
        spark_invoice: Some("spark1other".to_string()),
        ..receive_swap_data()
    };
    adapter.upsert(&lightning).await.unwrap();
    adapter.upsert(&other).await.unwrap();

    for invoice in ["spark1inv", "spark1other"] {
        assert!(
            link_receive_for_invoice(&storage, invoice)
                .await
                .unwrap()
                .is_some()
        );
    }

    let rows = adapter.list_active().await.unwrap();
    let paid = |quote_id: &str| {
        rows.iter()
            .find(|(_, data)| data.quote_id == quote_id)
            .map(|(_, data)| data.paid)
            .unwrap()
    };
    assert!(paid("q_ln"));
    // Only a Lightning-funded row records it.
    assert!(!paid("q_other"));
}

/// An onramp order Orchestra created for 6,500 sats.
fn onramp_order(amount_in: &str) -> OnrampResponse {
    serde_json::from_value(serde_json::json!({
        "orderId": "ord_ln", "quoteId": "q_ln", "depositAddress": "lnbc65u1pinvoice",
        "amountIn": amount_in, "estimatedOut": "6450", "feeAmount": "50",
        "totalFeeAmount": "50", "feeAsset": "BTC", "feeBps": 30,
        "expiresAt": "2026-11-05T12:00:00Z", "readToken": "rt_order",
    }))
    .unwrap()
}

fn lightning_receive_row(amount_in: &str) -> OrchestraSwapData {
    lightning_receive_from_order(
        onramp_order(amount_in),
        6_500,
        "spark1wallet".to_string(),
        "spark1inv".to_string(),
    )
    .unwrap()
    .0
}

#[test_all]
fn lightning_receive_request_has_no_fee_fields() {
    let request = lightning_receive_request(
        6_500,
        "spark1inv".to_string(),
        Some("alice@breez.tips"),
        Some("partner".to_string()),
    );
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        serde_json::json!({
            "destinationChain": "spark", "destinationAsset": "BTC",
            "recipientAddress": "spark1inv", "amount": "6500", "amountMode": "exact_in",
            "refundAddress": "alice@breez.tips", "tag": "partner",
        })
    );
    // Without a refund address the field is left out.
    let request = lightning_receive_request(6_500, "spark1inv".to_string(), None, None);
    assert!(
        serde_json::to_value(&request)
            .unwrap()
            .get("refundAddress")
            .is_none()
    );
}

#[test_all]
fn lightning_receive_order_is_tracked_by_its_order_id() {
    let (data, info) = lightning_receive_from_order(
        onramp_order("6500"),
        6_500,
        "spark1wallet".to_string(),
        "spark1inv".to_string(),
    )
    .unwrap();

    assert_eq!(info.quote_id, "q_ln");
    assert_eq!(info.deposit_address, "lnbc65u1pinvoice");
    assert_eq!(info.deposit_amount, 6_500);
    assert_eq!(info.expected_received_amount, 6_450);
    assert_eq!(info.destination_asset, "BTC");
    assert_eq!(info.token_identifier, None);
    assert_eq!(info.service_fee_amount, 50);
    assert_eq!(info.service_fee_asset, None);

    assert_eq!(data.quote_id, "q_ln");
    assert_eq!(data.order_id.as_deref(), Some("ord_ln"));
    assert_eq!(data.read_token.as_deref(), Some("rt_order"));
    assert_eq!(data.quote_read_token, None);
    assert_eq!(data.recipient_address, "spark1wallet");
    assert_eq!(data.spark_invoice.as_deref(), Some("spark1inv"));
    assert!(is_lightning_funded(&data));
    assert_eq!(
        (data.source_chain.as_str(), data.source_asset.as_str()),
        ("lightning", "BTC")
    );
    assert_eq!(
        (
            data.destination_chain.as_str(),
            data.destination_asset.as_str()
        ),
        ("spark", "BTC")
    );
    assert_eq!((data.source_decimals, data.destination_decimals), (8, 8));
    assert_eq!(data.amount_in, "6500");
    assert_eq!(data.expected_amount_out, "6450");
    assert_eq!(data.fee_amount.as_deref(), Some("50"));
    assert_eq!(data.expires_at, info.expires_at);
}

#[test_all]
fn lightning_receive_order_for_another_amount_is_rejected() {
    let result = lightning_receive_from_order(
        onramp_order("7000"),
        6_500,
        "spark1wallet".to_string(),
        "spark1inv".to_string(),
    );
    assert!(matches!(result, Err(SdkError::Generic(_))));
}

#[async_test_all]
async fn a_late_lightning_order_counts_as_paid_once_it_took_the_payment() {
    for (status, paid) in [
        ("processing", false),
        ("expired", false),
        ("unfulfilled", false),
        ("delivering", true),
        ("completed", true),
        ("refunded", true),
    ] {
        let http = FakeOrchestra::new(
            unused(),
            &[("q_1", (200, explorer_body(&[("ord_1", status, None)])))],
        );
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(took_lightning_payment(order.status), paid, "{status}");
        assert_eq!(http.requests(), vec![explorer_request("q_1")]);
    }
}

#[test_all]
fn the_monitor_idles_only_with_nothing_in_flight() {
    assert_eq!(monitor_interval(Some(0), true), IDLE_MONITOR_INTERVAL);
    for (pending_sends, no_open_receives) in [(Some(1), true), (Some(0), false), (None, true)] {
        assert_eq!(
            monitor_interval(pending_sends, no_open_receives),
            super::super::MONITOR_INTERVAL
        );
    }
}

#[test_all]
fn only_lightning_funded_rows_are_lightning_funded() {
    assert!(!is_lightning_funded(&receive_swap_data()));
    assert!(!is_lightning_funded(&bsc_receive_data()));
}

#[test_all]
fn an_unpaid_lightning_order_awaits_its_payment_until_it_comes_in() {
    let data = lightning_receive_row("6500");
    assert!(is_awaiting_lightning_payment(&data, false));
    assert!(is_unfunded(&data));
    // Its payment just woke the monitor.
    assert!(!is_awaiting_lightning_payment(&data, true));
    // Its payment was linked to it.
    let paid = OrchestraSwapData { paid: true, ..data };
    assert!(!is_awaiting_lightning_payment(&paid, false));
    assert!(!is_unfunded(&paid));
    // Other receives poll their order as soon as they have one.
    let ordered = OrchestraSwapData {
        order_id: Some("ord".to_string()),
        ..receive_swap_data()
    };
    assert!(!is_awaiting_lightning_payment(&ordered, false));
    assert!(!is_unfunded(&ordered));
    assert!(is_unfunded(&receive_swap_data()));
}

#[test_all]
fn an_unpaid_lightning_order_is_rechecked_once_a_late_payment_could_have_settled() {
    let lightning = lightning_receive_row("6500");
    let due = lightning.expires_at.saturating_add(LIGHTNING_RECHECK_SECS);
    assert!(!is_unfunded_recheck_due(&lightning, due.saturating_sub(1)));
    assert!(is_unfunded_recheck_due(&lightning, due));
    // A quote with no order waits the grace window for a late deposit.
    let quote = receive_swap_data();
    assert!(!is_unfunded_recheck_due(
        &quote,
        quote.expires_at.saturating_add(LIGHTNING_RECHECK_SECS)
    ));
    assert!(is_unfunded_recheck_due(
        &quote,
        quote.expires_at.saturating_add(RECEIVE_GRACE_SECS)
    ));
}

#[test_all]
fn a_lightning_order_still_waiting_after_the_grace_window_is_abandoned() {
    let data = lightning_receive_row("6500");
    let closed_at = data.expires_at.saturating_add(RECEIVE_GRACE_SECS);
    for status in [
        OrderStatus::Processing,
        OrderStatus::Expired,
        OrderStatus::Unfulfilled,
    ] {
        assert!(!is_abandoned_lightning_order(
            &data,
            status,
            closed_at.saturating_sub(1)
        ));
        assert!(is_abandoned_lightning_order(&data, status, closed_at));
    }
    // An order that took the payment is not abandoned.
    for status in [OrderStatus::Delivering, OrderStatus::Completed] {
        assert!(!is_abandoned_lightning_order(&data, status, closed_at));
    }
    // Nor is a waiting order of another receive.
    let other = receive_swap_data();
    assert!(!is_abandoned_lightning_order(
        &other,
        OrderStatus::Processing,
        other.expires_at.saturating_add(RECEIVE_GRACE_SECS)
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_late_lightning_order_closed_unfulfilled_is_not_recorded_paid() {
    for (status, paid) in [("unfulfilled", false), ("delivering", true)] {
        let storage = sqlite_storage();
        let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
        // `explorer_body` lists its orders under quote `q_1`, and the
        // lookup drops orders of other quotes.
        let data = OrchestraSwapData {
            quote_id: "q_1".to_string(),
            ..lightning_receive_row("6500")
        };
        swap_storage.upsert(&data).await.unwrap();
        let http = FakeOrchestra::new(
            unused(),
            &[("q_1", (200, explorer_body(&[("ord_1", status, None)])))],
        );

        let cutoff = data.expires_at.saturating_add(LIGHTNING_RECHECK_SECS);

        let outcome =
            OrchestraService::recheck_unfunded_row(&quoter(http), &swap_storage, data, cutoff)
                .await;

        if paid {
            assert!(matches!(outcome, UnfundedRow::Paid(_)), "{status}");
        } else {
            assert!(matches!(outcome, UnfundedRow::Close), "{status}");
        }
        let (_, stored) = swap_storage.list_active().await.unwrap().remove(0);
        assert_eq!(stored.paid, paid, "{status}");
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn an_unpaid_lightning_order_is_kept_open_until_a_late_payment_can_no_longer_settle() {
    let storage = sqlite_storage();
    let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
    let data = OrchestraSwapData {
        quote_id: "q_1".to_string(),
        ..lightning_receive_row("6500")
    };
    swap_storage.upsert(&data).await.unwrap();
    let cutoff = data.expires_at.saturating_add(LIGHTNING_RECHECK_SECS);
    let recheck = |status: &str, now: u64| {
        let http = FakeOrchestra::new(
            unused(),
            &[("q_1", (200, explorer_body(&[("ord_1", status, None)])))],
        );
        let (swap_storage, data) = (&swap_storage, data.clone());
        async move {
            OrchestraService::recheck_unfunded_row(&quoter(http), swap_storage, data, now).await
        }
    };

    // A payment made before expiry can still settle.
    for now in [data.expires_at, cutoff.saturating_sub(1)] {
        for status in ["processing", "unfulfilled", "expired"] {
            let outcome = recheck(status, now).await;
            assert!(matches!(outcome, UnfundedRow::Keep), "{status} at {now}");
        }
    }
    assert!(matches!(
        recheck("unfulfilled", cutoff).await,
        UnfundedRow::Close
    ));
    // A refund is seen before expiry, without waiting for the cutoff.
    let outcome = recheck("refunded", data.expires_at.saturating_sub(1)).await;
    assert!(matches!(outcome, UnfundedRow::Paid(_)));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn closing_an_abandoned_lightning_row_puts_it_back_to_unpaid() {
    let storage = sqlite_storage();
    let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
    let data = OrchestraSwapData {
        paid: true,
        ..lightning_receive_row("6500")
    };
    swap_storage.upsert(&data).await.unwrap();
    let (row, data) = swap_storage.list_active().await.unwrap().remove(0);

    close_unpaid_lightning_row(&swap_storage, row, data.clone())
        .await
        .unwrap();

    assert!(swap_storage.list_active().await.unwrap().is_empty());
    let closed = storage
        .get_cross_chain_swap(
            super::storage_adapter::PROVIDER_TAG_ORCHESTRA.to_string(),
            data.quote_id,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(closed.is_terminal);
    let closed: OrchestraSwapData = serde_json::from_str(&closed.data).unwrap();
    assert!(!closed.paid);
}

#[async_test_all]
async fn lightning_receive_conversion_info_reports_the_fee_in_sats() {
    let data = lightning_receive_row("6500");

    // Quote time: the fee is already in sats.
    let ConversionInfo::Orchestra { fee_amount, .. } = quote_time_receive_conversion_info(&data)
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(fee_amount, Some(50));

    // Delivered: sats in minus sats out, with no fiat rate needed.
    let order: Order = serde_json::from_value(serde_json::json!({
        "id": "ord_ln", "status": "completed", "sparkTxHash": "spark-tx-hash",
        "amountIn": "6500", "amountOut": "6448", "createdAt": "now", "updatedAt": "now",
    }))
    .unwrap();
    let ConversionInfo::Orchestra {
        chain,
        asset,
        asset_amount_in,
        delivered_amount,
        fee_amount,
        service_fee_amount,
        service_fee_asset,
        ..
    } = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!((chain.as_str(), asset.as_str()), ("lightning", "BTC"));
    assert_eq!(asset_amount_in, Some(6_500));
    assert_eq!(delivered_amount, Some(6_448));
    assert_eq!(fee_amount, Some(52));
    assert_eq!(service_fee_amount, Some(50));
    assert_eq!(service_fee_asset, None);
}

/// An onramp order for `amount_in` sats charging Orchestra's observed
/// mainnet fee on this route: 30 bps with a 50 sat minimum.
fn priced_lightning_order(amount_in: u64) -> LightningReceiveOrder {
    let fee = (amount_in.saturating_mul(30) / 10_000).max(50);
    let order: OnrampResponse = serde_json::from_value(serde_json::json!({
        "orderId": "ord_ln", "quoteId": "q_ln", "depositAddress": "lnbc1pinvoice",
        "amountIn": amount_in.to_string(),
        "estimatedOut": amount_in.saturating_sub(fee).to_string(),
        "feeAmount": fee.to_string(), "totalFeeAmount": fee.to_string(),
        "feeAsset": "BTC", "feeBps": 30,
        "expiresAt": "2026-11-05T12:00:00Z", "readToken": "rt_order",
    }))
    .unwrap();
    let (data, info) = lightning_receive_from_order(
        order,
        amount_in,
        "spark1wallet".to_string(),
        "spark1inv".to_string(),
    )
    .unwrap();
    LightningReceiveOrder {
        data,
        info,
        fee_bps: 30,
    }
}

/// Runs [`resize_lightning_receive`] against `price`, returning the
/// amounts it ordered and its result.
async fn resize_with(
    receive_sats: u64,
    price: impl Fn(u64) -> LightningReceiveOrder,
) -> (Vec<u64>, Result<LightningReceiveOrder, SdkError>) {
    let ordered = std::cell::RefCell::new(Vec::new());
    let result = resize_lightning_receive(receive_sats, |amount| {
        ordered.borrow_mut().push(amount);
        let order = price(amount);
        async move { Ok(order) }
    })
    .await;
    (ordered.into_inner(), result)
}

#[test_all]
fn deposit_delivering_matches_mainnet_orders() {
    // Orders Orchestra created on mainnet, and the deposit each one's
    // rate gives for delivering its own amount in.
    assert_eq!(deposit_delivering(5_000, 5_000, 4_950).unwrap(), 5_051);
    assert_eq!(deposit_delivering(20_000, 20_000, 19_940).unwrap(), 20_061);
    assert_eq!(
        deposit_delivering(1_000_000, 1_000_000, 997_000).unwrap(),
        1_003_010
    );
    assert!(deposit_delivering(5_000, 5_000, 0).is_err());
}

#[test_all]
fn deposit_covering_fee_adds_a_minimum_fee_and_grosses_up_a_proportional_one() {
    // Under the 50 sat minimum the fee is the probe's.
    assert_eq!(deposit_covering_fee(100, 100, 50, 30), 150);
    assert_eq!(deposit_covering_fee(5_000, 5_000, 4_950, 30), 5_050);
    // Above it the deposit is grossed up by the rate.
    assert_eq!(deposit_covering_fee(20_000, 20_000, 19_940, 30), 20_061);
    assert_eq!(
        deposit_covering_fee(1_000_000, 1_000_000, 997_000, 30),
        1_003_010
    );
    // A rate of 100% or more leaves only the flat fee.
    assert_eq!(deposit_covering_fee(100, 100, 50, 10_000), 150);
}

#[async_test_all]
async fn lightning_receive_puts_the_fee_on_top() {
    for receive_sats in [100u64, 1_000, 5_000, 16_650, 16_700, 20_000, 1_000_000] {
        let (ordered, result) = resize_with(receive_sats, priced_lightning_order).await;
        let order = result.unwrap();
        assert_eq!(ordered.len(), 2, "{receive_sats}: {ordered:?}");
        // Delivers what was asked, overpaying by at most a sat of rounding.
        let over = order
            .info
            .expected_received_amount
            .checked_sub(u128::from(receive_sats))
            .unwrap();
        assert!(over <= 1, "{receive_sats}: delivers {over} sats more");
    }
}

#[async_test_all]
async fn lightning_receive_without_a_fee_creates_one_order() {
    let (ordered, result) = resize_with(5_000, |amount| {
        let mut order = priced_lightning_order(amount);
        order.info.expected_received_amount = u128::from(amount);
        order
    })
    .await;
    assert_eq!(ordered, vec![5_000]);
    assert_eq!(result.unwrap().info.expected_received_amount, 5_000);
}

#[async_test_all]
async fn lightning_receive_gives_up_on_a_provider_that_stays_short() {
    let (ordered, result) = resize_with(5_000, |amount| {
        let mut order = priced_lightning_order(amount);
        order.info.expected_received_amount = 4_999;
        order
    })
    .await;
    assert_eq!(
        u32::try_from(ordered.len()).unwrap(),
        MAX_LIGHTNING_RECEIVE_RESIZES.saturating_add(1)
    );
    assert!(matches!(result, Err(SdkError::Generic(_))));
}

#[async_test_all]
async fn lightning_receive_payment_carries_the_quote_id_of_its_receive() {
    let (data, info) = lightning_receive_from_order(
        onramp_order("6500"),
        6_500,
        "spark1wallet".to_string(),
        "spark1inv".to_string(),
    )
    .unwrap();

    // On the payment's first event, and once the order completes.
    let ConversionInfo::Orchestra { quote_id, .. } = quote_time_receive_conversion_info(&data)
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(quote_id, info.quote_id);
    let order: Order = serde_json::from_value(serde_json::json!({
        "id": "ord_ln", "status": "completed", "sparkTxHash": "spark-tx-hash",
        "amountIn": "6500", "amountOut": "6450", "createdAt": "now", "updatedAt": "now",
    }))
    .unwrap();
    let ConversionInfo::Orchestra { quote_id, .. } =
        build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await
    else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(quote_id, info.quote_id);
}
