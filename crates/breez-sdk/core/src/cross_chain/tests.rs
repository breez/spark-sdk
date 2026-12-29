use super::*;
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

struct NoFiat;

#[macros::async_trait]
impl FiatService for NoFiat {
    async fn fetch_fiat_currencies(
        &self,
    ) -> Result<
        Vec<breez_sdk_common::fiat::FiatCurrency>,
        breez_sdk_common::error::ServiceConnectivityError,
    > {
        Ok(Vec::new())
    }

    async fn fetch_fiat_rates(
        &self,
    ) -> Result<Vec<breez_sdk_common::fiat::Rate>, breez_sdk_common::error::ServiceConnectivityError>
    {
        Ok(Vec::new())
    }
}

struct StubProvider;

#[macros::async_trait]
impl CrossChainService for StubProvider {
    async fn get_routes(
        &self,
        _filter: &CrossChainRouteFilter,
    ) -> Result<Vec<CrossChainRoutePair>, SdkError> {
        unimplemented!()
    }

    async fn prepare_send(
        &self,
        _recipient_address: &str,
        _route: &CrossChainRoutePair,
        _amount: u128,
        _delivery_method: Option<DeliveryMethod>,
        _source_token_identifier: Option<String>,
        _max_slippage_bps: u32,
        _fee_mode: CrossChainFeeMode,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        unimplemented!()
    }

    async fn prepare_receive(
        &self,
        _route: &CrossChainRoutePair,
        _recipient_address: &str,
        _amount: u128,
        _max_slippage_bps: u32,
        _destination: &SparkAsset,
        _fee_mode: CrossChainFeeMode,
        _target_overpay_bps: u32,
        _delivery_method: DeliveryMethod,
        _refund_address: Option<&str>,
    ) -> Result<CrossChainReceivePrepared, SdkError> {
        unimplemented!()
    }

    async fn send(
        &self,
        _prepared: &CrossChainSendPrepared,
        _idempotency_key: Option<String>,
    ) -> Result<crate::Payment, SdkError> {
        unimplemented!()
    }
}

fn evm_address_details() -> crate::CrossChainAddressDetails {
    crate::CrossChainAddressDetails {
        address: "0x742d35Cc6634C0532925a3b844Bc454e4438f44e".to_string(),
        address_family: crate::CrossChainAddressFamily::Evm,
        contract_address: None,
        chain_id: None,
        amount: None,
    }
}

const SOLANA_USDC: &str = "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v";
const SOLANA_USDT: &str = "Es9vMFrzaCERmJfrF4H2FYD4KCoNkY11McCe8BenwNYB";
const BASE_USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";

fn token_route(
    chain: &str,
    chain_id: Option<&str>,
    contract: Option<&str>,
    decimals: u8,
) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: chain.to_string(),
        chain_id: chain_id.map(str::to_string),
        asset: "USDC".to_string(),
        contract_address: contract.map(str::to_string),
        decimals,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    }
}

/// A Solana URI's details, requesting `amount` of `contract`.
fn solana_details(contract: Option<&str>, amount: &str) -> crate::CrossChainAddressDetails {
    crate::CrossChainAddressDetails {
        address: "DGSmPaqHiXo1urAjzRnENxVTymUPmocafcnJZMxybw9v".to_string(),
        address_family: crate::CrossChainAddressFamily::Solana,
        contract_address: contract.map(str::to_string),
        chain_id: None,
        amount: Some(CrossChainAmount::Decimal {
            amount: amount.to_string(),
        }),
    }
}

/// Lists the routes it was built with, whatever the filter.
struct ListingProvider(Vec<CrossChainRoutePair>);

#[macros::async_trait]
impl CrossChainService for ListingProvider {
    async fn get_routes(
        &self,
        _filter: &CrossChainRouteFilter,
    ) -> Result<Vec<CrossChainRoutePair>, SdkError> {
        Ok(self.0.clone())
    }

    async fn prepare_send(
        &self,
        _recipient_address: &str,
        _route: &CrossChainRoutePair,
        _amount: u128,
        _delivery_method: Option<DeliveryMethod>,
        _source_token_identifier: Option<String>,
        _max_slippage_bps: u32,
        _fee_mode: CrossChainFeeMode,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        unimplemented!()
    }

    async fn prepare_receive(
        &self,
        _route: &CrossChainRoutePair,
        _recipient_address: &str,
        _amount: u128,
        _max_slippage_bps: u32,
        _destination: &SparkAsset,
        _fee_mode: CrossChainFeeMode,
        _target_overpay_bps: u32,
        _delivery_method: DeliveryMethod,
        _refund_address: Option<&str>,
    ) -> Result<CrossChainReceivePrepared, SdkError> {
        unimplemented!()
    }

    async fn send(
        &self,
        _prepared: &CrossChainSendPrepared,
        _idempotency_key: Option<String>,
    ) -> Result<crate::Payment, SdkError> {
        unimplemented!()
    }
}

#[macros::async_test_all]
async fn send_listing_sets_the_requested_amount_on_the_named_token() {
    let mut context = CrossChainContext::new(Arc::new(NoFiat));
    context.insert(
        CrossChainProvider::Orchestra,
        Arc::new(ListingProvider(vec![
            token_route("solana", None, Some(SOLANA_USDC), 6),
            token_route("solana", None, Some(SOLANA_USDT), 6),
        ])),
    );
    let filter = CrossChainRouteFilter::Send {
        address_details: solana_details(Some(SOLANA_USDC), "5.50"),
        delivery_method: None,
    };
    let routes = context.list_routes(&filter).await.unwrap();
    let requested: Vec<_> = routes
        .iter()
        .map(|r| (r.contract_address.as_deref(), r.requested_amount))
        .collect();
    assert!(requested.contains(&(Some(SOLANA_USDC), Some(5_500_000))));
    assert!(requested.contains(&(Some(SOLANA_USDT), None)));
}

#[test_all]
fn requested_decimal_is_scaled_and_rounded_up_to_the_route() {
    let route = token_route("solana", None, Some(SOLANA_USDC), 6);
    for (amount, expected) in [
        ("5.50", 5_500_000),
        ("0.01", 10_000),
        ("0.30000000000000004", 300_001),
    ] {
        let details = solana_details(Some(SOLANA_USDC), amount);
        assert_eq!(
            requested_amount(&route, &details),
            Some(expected),
            "{amount}"
        );
    }
}

#[test_all]
fn requested_base_units_are_copied_for_the_named_token() {
    let route = token_route("base", Some("8453"), Some(BASE_USDC), 6);
    let details = crate::CrossChainAddressDetails {
        contract_address: Some(BASE_USDC.to_lowercase()),
        chain_id: Some(8453),
        amount: Some(CrossChainAmount::BaseUnits { amount: 5_500_000 }),
        ..evm_address_details()
    };
    assert_eq!(requested_amount(&route, &details), Some(5_500_000));
}

#[test_all]
fn requested_evm_decimal_is_scaled_to_the_routes_decimals() {
    // An EVM URI's `amount=`, on a 6-decimal route and an 18-decimal one, as
    // BNB Chain's USDT has.
    let details = crate::CrossChainAddressDetails {
        contract_address: Some(BASE_USDC.to_lowercase()),
        amount: Some(CrossChainAmount::Decimal {
            amount: "5.50".to_string(),
        }),
        ..evm_address_details()
    };
    for (decimals, expected) in [(6, 5_500_000), (18, 5_500_000_000_000_000_000)] {
        let route = token_route("base", Some("8453"), Some(BASE_USDC), decimals);
        assert_eq!(
            requested_amount(&route, &details),
            Some(expected),
            "{decimals}"
        );
    }
}

#[test_all]
fn requested_amount_needs_the_routes_token() {
    let usdc = token_route("solana", None, Some(SOLANA_USDC), 6);
    // Another token, and a native SOL amount, which no route delivers.
    assert_eq!(
        requested_amount(&usdc, &solana_details(Some(SOLANA_USDT), "5.50")),
        None
    );
    assert_eq!(requested_amount(&usdc, &solana_details(None, "5.50")), None);
    assert_eq!(
        requested_amount(
            &token_route("solana", None, None, 6),
            &solana_details(Some(SOLANA_USDC), "5.50")
        ),
        None
    );
    // The same contract on another EVM chain.
    let details = crate::CrossChainAddressDetails {
        contract_address: Some(BASE_USDC.to_string()),
        chain_id: Some(1),
        amount: Some(CrossChainAmount::BaseUnits { amount: 5_500_000 }),
        ..evm_address_details()
    };
    assert_eq!(
        requested_amount(
            &token_route("base", Some("8453"), Some(BASE_USDC), 6),
            &details
        ),
        None
    );
}

#[test_all]
fn empty_context_reports_cross_chain_disabled() {
    let context = CrossChainContext::new(Arc::new(NoFiat));
    assert!(matches!(
        context.ensure_enabled(),
        Err(SdkError::CrossChainDisabled { .. })
    ));
    assert!(matches!(
        context.get(CrossChainProvider::Orchestra),
        Err(SdkError::CrossChainDisabled { .. })
    ));
}

#[test_all]
fn enabled_context_reports_missing_provider() {
    let mut context = CrossChainContext::new(Arc::new(NoFiat));
    context.insert(CrossChainProvider::Orchestra, Arc::new(StubProvider));
    assert!(context.ensure_enabled().is_ok());
    assert!(context.get(CrossChainProvider::Orchestra).is_ok());
    assert!(matches!(
        context.get(CrossChainProvider::Boltz),
        Err(SdkError::InvalidInput(_))
    ));
}

#[test_all]
fn route_filter_normalizes_payment_link_to_lightning_send() {
    let filter = CrossChainRouteFilter::PaymentLink {
        address_details: evm_address_details(),
    };
    let CrossChainRouteFilter::Send {
        address_details,
        delivery_method,
    } = filter.normalized()
    else {
        panic!("expected a send filter");
    };
    assert_eq!(address_details.address, evm_address_details().address);
    assert_eq!(delivery_method, Some(DeliveryMethod::Lightning));
}

#[test_all]
fn ensure_route_delivers_over_checks_listed_methods() {
    let route = |delivery_methods: Vec<DeliveryMethod>| CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "base".to_string(),
        chain_id: None,
        asset: "USDC".to_string(),
        contract_address: None,
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods,
        requested_amount: None,
    };
    let spark = route(vec![DeliveryMethod::Spark]);
    let lightning = route(vec![DeliveryMethod::Lightning]);
    let unlisted = route(Vec::new());

    assert!(ensure_route_delivers_over(&spark, DeliveryMethod::Spark).is_ok());
    assert!(matches!(
        ensure_route_delivers_over(&lightning, DeliveryMethod::Spark),
        Err(SdkError::InvalidInput(_))
    ));
    assert!(ensure_route_delivers_over(&lightning, DeliveryMethod::Lightning).is_ok());
    assert!(ensure_route_delivers_over(&unlisted, DeliveryMethod::Spark).is_ok());
}

#[test_all]
fn delivery_method_display_is_human_readable() {
    assert_eq!(DeliveryMethod::Spark.to_string(), "Spark");
    assert_eq!(DeliveryMethod::Lightning.to_string(), "Lightning");
    assert_eq!(DeliveryMethod::Bitcoin.to_string(), "Bitcoin");
}

#[test_all]
fn derive_btc_leg_transfer_id_uses_caller_key() {
    // A v4 UUID is a valid TransferId: using one here checks that the
    // caller-supplied key wins outright.
    let key = "00000000-0000-4000-8000-000000000001";
    let id = derive_btc_leg_transfer_id(Some(key), "ignored-seed").unwrap();
    assert_eq!(id.to_string(), key);
}

#[test_all]
fn derive_btc_leg_transfer_id_deterministic_from_seed() {
    let a = derive_btc_leg_transfer_id(None, "cross_chain:orchestra:quote-1").unwrap();
    let b = derive_btc_leg_transfer_id(None, "cross_chain:orchestra:quote-1").unwrap();
    assert_eq!(
        a, b,
        "same seed must produce the same TransferId across calls"
    );
}

#[test_all]
fn derive_btc_leg_transfer_id_distinct_seeds_yield_distinct_ids() {
    let a = derive_btc_leg_transfer_id(None, "cross_chain:orchestra:quote-1").unwrap();
    let b = derive_btc_leg_transfer_id(None, "cross_chain:orchestra:quote-2").unwrap();
    assert_ne!(a, b);
}

#[test_all]
fn derive_btc_leg_transfer_id_rejects_invalid_caller_key() {
    let err = derive_btc_leg_transfer_id(Some("not-a-uuid"), "fallback").unwrap_err();
    assert!(matches!(err, SdkError::Generic(_)));
}

#[test_all]
fn convert_sats_to_destination_amount_round_trip_inverts_to_sats() {
    // 10_000 sats at $60_000/BTC → $6.00 = 6_000_000 USDC base units.
    let dest = convert_sats_to_destination_amount(10_000, 60_000.0, 6).unwrap();
    assert_eq!(dest, 6_000_000);
    // Inverse must recover the source sats.
    let sats = convert_destination_amount_to_sats(dest, 60_000.0, 6).unwrap();
    assert_eq!(sats, 10_000);
}

#[test_all]
fn convert_destination_amount_to_sats_typical_stable() {
    // 1 USDC ($1.00 = 1_000_000 base units) at $60_000/BTC → 1666 sats (floor).
    let sats = convert_destination_amount_to_sats(1_000_000, 60_000.0, 6).unwrap();
    assert_eq!(sats, 1_666);
}

#[test_all]
fn convert_destination_amount_to_sats_zero_passes_through() {
    let sats = convert_destination_amount_to_sats(0, 60_000.0, 6).unwrap();
    assert_eq!(sats, 0);
}

#[test_all]
fn convert_destination_amount_to_sats_rejects_non_positive_rate() {
    let err = convert_destination_amount_to_sats(1_000_000, 0.0, 6).unwrap_err();
    assert!(matches!(err, SdkError::Generic(ref m) if m.contains("invalid BTC/USD rate")));
    let err = convert_destination_amount_to_sats(1_000_000, f64::NAN, 6).unwrap_err();
    assert!(matches!(err, SdkError::Generic(_)));
}

#[test_all]
fn convert_destination_amount_to_sats_rounded_up_covers_the_amount() {
    // 0.50 USDC at $97,000/BTC is 515.46 sats, and 515 sats are worth 0.49955.
    assert_eq!(
        convert_destination_amount_to_sats(500_000, 97_000.0, 6).unwrap(),
        515
    );
    assert_eq!(
        convert_destination_amount_to_sats_rounded_up(500_000, 97_000.0, 6).unwrap(),
        516
    );
    // An exact conversion gains nothing.
    assert_eq!(
        convert_destination_amount_to_sats_rounded_up(6_000_000, 60_000.0, 6).unwrap(),
        10_000
    );
    assert_eq!(
        convert_destination_amount_to_sats_rounded_up(0, 97_000.0, 6).unwrap(),
        0
    );

    for rate in [97_000.0, 63_123.45, 101_999.99] {
        for amount in (0..3_000_000).step_by(997) {
            let floor = convert_destination_amount_to_sats(amount, rate, 6).unwrap();
            let sats = convert_destination_amount_to_sats_rounded_up(amount, rate, 6).unwrap();
            assert!(sats <= floor.saturating_add(1), "{amount} at {rate}");
            assert!(
                convert_sats_to_destination_amount(sats, rate, 6).unwrap() >= amount,
                "{amount} at {rate}"
            );
        }
    }
}

#[test_all]
fn convert_destination_amount_to_sats_rounded_up_rejects_non_positive_rate() {
    assert!(convert_destination_amount_to_sats_rounded_up(1_000_000, 0.0, 6).is_err());
}

#[test_all]
fn rescale_decimals_scales_down_when_dest_decimals_lower() {
    assert_eq!(rescale_decimals(100_000_000, 8, 6).unwrap(), 1_000_000);
}

#[test_all]
fn rescale_decimals_same_decimals_is_identity() {
    assert_eq!(rescale_decimals(123_456_789, 6, 6).unwrap(), 123_456_789);
}

#[test_all]
fn rescale_decimals_scales_up_when_dest_decimals_higher() {
    assert_eq!(rescale_decimals(1_000_000, 6, 8).unwrap(), 100_000_000);
}

#[test_all]
fn rescale_decimals_zero_passes_through() {
    assert_eq!(rescale_decimals(0, 8, 6).unwrap(), 0);
    assert_eq!(rescale_decimals(0, 6, 8).unwrap(), 0);
}

#[test_all]
fn is_usd_stable_asset_recognizes_known_stables() {
    for ticker in ["USDB", "USDC", "USDT", "USDT0", "usdb", "uSdC"] {
        assert!(is_usd_stable_asset(ticker), "{ticker} should be stable");
    }
}

#[test_all]
fn is_usd_stable_asset_rejects_btc_and_unknown() {
    for ticker in ["BTC", "ETH", "DAI", "", "USD"] {
        assert!(
            !is_usd_stable_asset(ticker),
            "{ticker} should not be a recognized USD-stable"
        );
    }
}

// ---- compute_terminal_fee_amount ----

#[test_all]
fn compute_terminal_fee_overwrites_estimate_on_completed() {
    let realized = compute_terminal_fee_amount(
        &crate::ConversionStatus::Completed,
        Some(1_020_434), // asset_amount_in
        Some(997_498),   // delivered_amount
        Some(20_434),    // prepare-time estimate
    );
    assert_eq!(realized, Some(22_936), "= asset_amount_in − delivered");
}

#[test_all]
fn compute_terminal_fee_keeps_estimate_on_refunded() {
    // Refunded payments don't have a realized fee semantic; the estimate
    // is the best we can show (and the realized formula would produce
    // garbage because delivered_amount is 0/None on a refund).
    let realized = compute_terminal_fee_amount(
        &crate::ConversionStatus::Refunded,
        Some(1_020_434),
        None,
        Some(20_434),
    );
    assert_eq!(realized, Some(20_434));
}

#[test_all]
fn compute_terminal_fee_keeps_estimate_on_failed() {
    let realized = compute_terminal_fee_amount(
        &crate::ConversionStatus::Failed,
        Some(1_020_434),
        None,
        Some(20_434),
    );
    assert_eq!(realized, Some(20_434));
}

#[test_all]
fn compute_terminal_fee_keeps_estimate_when_asset_amount_in_missing() {
    // Pre-upgrade rows have no asset_amount_in; realized fee can't be
    // computed, so the stored estimate stays as-is.
    let realized = compute_terminal_fee_amount(
        &crate::ConversionStatus::Completed,
        None, // asset_amount_in missing
        Some(997_498),
        Some(20_434),
    );
    assert_eq!(realized, Some(20_434));
}

#[test_all]
fn compute_terminal_fee_keeps_estimate_when_delivered_amount_missing() {
    // Should never happen on Completed per the contract, but defend
    // against the edge anyway.
    let realized = compute_terminal_fee_amount(
        &crate::ConversionStatus::Completed,
        Some(1_020_434),
        None, // delivered_amount missing
        Some(20_434),
    );
    assert_eq!(realized, Some(20_434));
}

#[test_all]
fn compute_terminal_fee_saturating_sub_on_over_delivery() {
    // Rare but possible: provider over-delivers vs source.
    let realized = compute_terminal_fee_amount(
        &crate::ConversionStatus::Completed,
        Some(1_000_000),
        Some(1_005_000),
        Some(0),
    );
    assert_eq!(
        realized,
        Some(0),
        "saturating_sub must clamp at 0, not underflow"
    );
}

/// Regression: `CrossChainProviderContext::Boltz.invoice_amount_sats` must
/// be the source of truth for the LN-leg amount, distinct from
/// `CrossChainSendPrepared::amount_in` (which can carry a user-facing display
/// value such as token base units after the dispatcher's conversion-path
/// override). Conflating the two persisted USDB base units into the
/// `invoice_amount_sats` field of `ConversionInfo::Boltz`, showing a
/// ~$1,200,000-sat "from" amount for a ~$1 send. This test asserts the
/// two fields are independently representable + survive a serde
/// round-trip with their distinct values.
#[test_all]
fn boltz_provider_context_invoice_amount_sats_is_independent_of_amount_in() {
    let ctx = CrossChainProviderContext::Boltz {
        swap_id: "swap_1".to_string(),
        invoice: "lnbc19090n1pexample".to_string(),
        invoice_amount_sats: 1_909,
        max_slippage_bps: 100,
    };
    let json = serde_json::to_string(&ctx).unwrap();
    let decoded: CrossChainProviderContext = serde_json::from_str(&json).unwrap();
    let CrossChainProviderContext::Boltz {
        invoice_amount_sats,
        ..
    } = &decoded
    else {
        panic!("expected Boltz variant");
    };
    assert_eq!(*invoice_amount_sats, 1_909);
    assert!(
        *invoice_amount_sats != 1_222_703,
        "the LN invoice sats must never be conflated with a user-facing display value (e.g. USDB base units)"
    );
}

/// Pre-bug-fix persisted contexts lack `invoice_amount_sats`. Serde must
/// default the missing field to 0 rather than failing to deserialize: the
/// downstream send-time error becomes obvious instead of corrupting the
/// stored Payment.
#[test_all]
fn boltz_provider_context_legacy_row_without_invoice_amount_sats_defaults_to_zero() {
    let legacy = r#"{
            "Boltz": {
                "swap_id": "swap_legacy",
                "invoice": "lnbc19090n1p",
                "max_slippage_bps": 100
            }
        }"#;
    let decoded: CrossChainProviderContext = serde_json::from_str(legacy).unwrap();
    let CrossChainProviderContext::Boltz {
        invoice_amount_sats,
        ..
    } = &decoded
    else {
        panic!("expected Boltz variant");
    };
    assert_eq!(*invoice_amount_sats, 0);
}

/// Same invariant for Orchestra: `deposit_amount` is the source of truth
/// for the deposit transfer size and is distinct from
/// `CrossChainSendPrepared::amount_in`.
#[test_all]
fn orchestra_provider_context_deposit_amount_is_independent_of_amount_in() {
    let ctx = CrossChainProviderContext::Orchestra {
        quote_id: "q_1".to_string(),
        deposit_address: "spark1...".to_string(),
        deposit_amount: 1_020_434,
    };
    let json = serde_json::to_string(&ctx).unwrap();
    let decoded: CrossChainProviderContext = serde_json::from_str(&json).unwrap();
    let CrossChainProviderContext::Orchestra { deposit_amount, .. } = &decoded else {
        panic!("expected Orchestra variant");
    };
    assert_eq!(*deposit_amount, 1_020_434);
}

fn boltz_info(swap_id: &str) -> ConversionInfo {
    ConversionInfo::Boltz {
        swap_id: swap_id.to_string(),
        invoice: "lnbc1".to_string(),
        invoice_amount_sats: 1_000,
        bridge_ref: None,
        max_slippage_bps: 100,
        quote_degraded: false,
        chain: "polygon".to_string(),
        chain_id: None,
        asset: "USDC".to_string(),
        recipient_address: "0xabc".to_string(),
        estimated_out: 1_000_000,
        delivered_amount: None,
        status: crate::ConversionStatus::Pending,
        asset_amount_in: None,
        fee_amount: None,
        service_fee_amount: None,
        service_fee_asset: None,
        asset_decimals: 6,
        asset_contract: None,
    }
}

#[test_all]
fn payment_with_conversion_info_injects_into_lightning_details() {
    let payment = crate::Payment {
        id: "p1".to_string(),
        payment_type: crate::PaymentType::Send,
        status: crate::PaymentStatus::Pending,
        amount: 1_000,
        fees: 0,
        timestamp: 100,
        method: crate::PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("desc".to_string()),
            invoice: "lnbc1".to_string(),
            destination_pubkey: "02aa".to_string(),
            htlc_details: crate::SparkHtlcDetails {
                payment_hash: "hash1".to_string(),
                preimage: None,
                expiry_time: 0,
                status: crate::SparkHtlcStatus::PreimageShared,
            },
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let out = payment_with_conversion_info(payment, Some(boltz_info("swap1")));

    assert_eq!(out.status, crate::PaymentStatus::Pending);
    let Some(PaymentDetails::Lightning {
        invoice,
        description,
        conversion_info,
        ..
    }) = out.details
    else {
        panic!("expected Lightning details");
    };
    // Sibling fields survive the rebuild.
    assert_eq!(invoice, "lnbc1");
    assert_eq!(description.as_deref(), Some("desc"));
    assert!(matches!(
        conversion_info,
        Some(ConversionInfo::Boltz { ref swap_id, .. }) if swap_id == "swap1"
    ));
}

#[test_all]
fn payment_with_conversion_info_passes_through_variants_without_a_slot() {
    let payment = crate::Payment {
        id: "p1".to_string(),
        payment_type: crate::PaymentType::Send,
        status: crate::PaymentStatus::Completed,
        amount: 1_000,
        fees: 0,
        timestamp: 100,
        method: crate::PaymentMethod::Withdraw,
        details: Some(PaymentDetails::Withdraw {
            tx_id: "tx1".to_string(),
            vout: 0,
            destination_address: "bcrt1p_destination".to_string(),
        }),
        conversion_details: None,
    };

    let out = payment_with_conversion_info(payment, Some(boltz_info("swap1")));

    assert!(matches!(
        out.details,
        Some(PaymentDetails::Withdraw { tx_id, .. }) if tx_id == "tx1"
    ));
}

// ---- resolve_target_overpay_bps ----

#[test_all]
fn resolve_target_overpay_uses_request_when_in_range() {
    assert_eq!(resolve_target_overpay_bps(Some(50), Some(75)).unwrap(), 50);
}

#[test_all]
fn resolve_target_overpay_falls_back_to_config_default() {
    assert_eq!(resolve_target_overpay_bps(None, Some(75)).unwrap(), 75);
}

#[test_all]
fn resolve_target_overpay_falls_back_to_built_in_default() {
    assert_eq!(
        resolve_target_overpay_bps(None, None).unwrap(),
        DEFAULT_TARGET_OVERPAY_BPS
    );
}

#[test_all]
fn resolve_target_overpay_request_zero_opts_out() {
    assert_eq!(resolve_target_overpay_bps(Some(0), Some(50)).unwrap(), 0);
}

#[test_all]
fn resolve_target_overpay_rejects_out_of_range_request() {
    let too_high = MAX_TARGET_OVERPAY_BPS + 1;
    assert!(matches!(
        resolve_target_overpay_bps(Some(too_high), None),
        Err(SdkError::InvalidInput(_))
    ));
}

// ---- inflate_target_amount ----

#[test_all]
fn inflate_target_amount_zero_bps_is_identity() {
    assert_eq!(inflate_target_amount(1_000_000, 0), 1_000_000);
}

#[test_all]
fn inflate_target_amount_applies_bps_pad() {
    // 25 bps on 1_000_000 → 2_500 pad.
    assert_eq!(inflate_target_amount(1_000_000, 25), 1_002_500);
}

#[test_all]
fn inflate_target_amount_truncates_sub_unit_pad() {
    // 25 bps on 100 → 0.25 pad, truncates to 0.
    assert_eq!(inflate_target_amount(100, 25), 100);
}

// ---- convert_source_amount_to_sats ----

#[test_all]
fn convert_stable_to_sats_at_par_6dp() {
    // BTC/USD = 100_000, 1 USD = 1000 sats. 1_000_000 (6dp) = $1 = 1000 sats.
    assert_eq!(
        convert_source_amount_to_sats(1_000_000, 6, 100_000.0).unwrap(),
        1000
    );
}

#[test_all]
fn convert_stable_to_sats_at_a_different_rate() {
    // BTC/USD = 50_000, $1 = 2000 sats.
    assert_eq!(
        convert_source_amount_to_sats(1_000_000, 6, 50_000.0).unwrap(),
        2000
    );
}

#[test_all]
fn convert_stable_to_sats_matches_across_decimals_at_same_usd_value() {
    // $1 at 6dp and at 18dp must produce the same sats.
    let sats_6 = convert_source_amount_to_sats(1_000_000, 6, 100_000.0).unwrap();
    let sats_18 = convert_source_amount_to_sats(1_000_000_000_000_000_000, 18, 100_000.0).unwrap();
    assert_eq!(sats_6, sats_18);
    assert_eq!(sats_6, 1000);
}

#[test_all]
fn convert_stable_to_sats_zero_input_is_zero() {
    assert_eq!(convert_source_amount_to_sats(0, 6, 100_000.0).unwrap(), 0);
}

#[test_all]
fn convert_stable_to_sats_rejects_nan_rate() {
    // Infinity is intentionally allowed (produces 0 sats, a finite result);
    // NaN is the pathological input we guard against.
    assert!(matches!(
        convert_source_amount_to_sats(1_000_000, 6, f64::NAN),
        Err(SdkError::Generic(_))
    ));
}

#[test_all]
fn convert_stable_to_sats_rejects_negative_rate() {
    assert!(matches!(
        convert_source_amount_to_sats(1_000_000, 6, -100_000.0),
        Err(SdkError::Generic(_))
    ));
}

// ---- build_receive_payment_request ----

/// EVM destinations produce an EIP-681 URI (with `chain_id` and token
/// contract when present) so wallets like `MetaMask` auto-fill.
#[test_all]
fn build_receive_payment_request_evm_emits_eip_681_uri() {
    let uri = build_receive_payment_request(
        "0x00Df20df75800ca8f40080505a7a802331C1321c",
        "arbitrum",
        Some("42161"),
        Some("0xaf88d065e77c8cC2239327C5EDb3A432268e5831"),
        1_000_000,
    )
    .unwrap();
    assert!(uri.starts_with("ethereum:"), "got {uri}");
    assert!(uri.contains("42161"), "chain_id must appear: {uri}");
    assert!(
        uri.contains("0xaf88d065e77c8cC2239327C5EDb3A432268e5831"),
        "token contract must appear: {uri}"
    );
    assert!(uri.contains("1000000"), "amount must appear: {uri}");
}

/// Solana falls back to the bare deposit address: current wallets don't
/// honor solana: URI parameters reliably.
#[test_all]
fn build_receive_payment_request_solana_returns_bare_address() {
    let addr = "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM";
    let out = build_receive_payment_request(addr, "solana", None, None, 1_000_000).unwrap();
    assert_eq!(out, addr);
}

/// Tron falls back to the bare deposit address for the same reason.
#[test_all]
fn build_receive_payment_request_tron_returns_bare_address() {
    let addr = "TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t";
    let out = build_receive_payment_request(addr, "tron", None, None, 1_000_000).unwrap();
    assert_eq!(out, addr);
}

/// An unrecognized address surfaces a Generic error rather than silently
/// returning something usable.
#[test_all]
fn build_receive_payment_request_rejects_unrecognized_address() {
    let err = build_receive_payment_request("not-an-address", "arbitrum", None, None, 1_000_000)
        .unwrap_err();
    assert!(matches!(err, SdkError::Generic(_)));
}

/// An EVM-looking deposit address for a Solana route must be rejected:
/// a provider that miswires chains cannot silently redirect funds by
/// returning an EVM address where a Solana address was expected.
#[test_all]
fn build_receive_payment_request_rejects_family_chain_mismatch() {
    let evm_addr = "0x00Df20df75800ca8f40080505a7a802331C1321c";
    let err = build_receive_payment_request(evm_addr, "solana", None, None, 1_000_000).unwrap_err();
    match err {
        SdkError::Generic(msg) => {
            assert!(
                msg.contains("Evm") && msg.contains("solana"),
                "unexpected message: {msg}"
            );
        }
        other => panic!("expected Generic mismatch error, got {other:?}"),
    }

    let solana_addr = "9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM";
    assert!(
        build_receive_payment_request(solana_addr, "tron", None, None, 1_000_000).is_err(),
        "solana address must not be accepted for tron route",
    );
}

#[cfg(feature = "sqlite")]
mod receive_matching {
    use super::*;
    use crate::{
        PaymentDetails, PaymentMethod, PaymentStatus, PaymentTokenMetadata, PaymentType,
        SparkInvoicePaymentDetails, TokenTransactionType,
    };

    fn sqlite_storage() -> Arc<dyn crate::Storage> {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "breez-xchain-receive-match-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Arc::new(crate::SqliteStorage::new(&dir).unwrap())
    }

    async fn storage_with_open_receive(invoice: &str) -> Arc<dyn crate::Storage> {
        let storage = sqlite_storage();
        let data = orchestra::storage_adapter::OrchestraSwapData {
            quote_id: "q_match".to_string(),
            order_id: None,
            read_token: None,
            quote_read_token: None,
            recipient_address: "sp1rcv".to_string(),
            spark_invoice: Some(invoice.to_string()),
            paid: false,
            source_chain: "arbitrum".to_string(),
            source_asset: "USDC".to_string(),
            source_chain_id: Some("42161".to_string()),
            source_contract_address: Some("0xUSDC".to_string()),
            source_decimals: 6,
            destination_chain: "spark".to_string(),
            destination_asset: "BTC".to_string(),
            destination_decimals: 8,
            token_identifier: None,
            amount_in: "1000000".to_string(),
            expected_amount_out: "1146".to_string(),
            fee_amount: Some("10000".to_string()),
            fee_asset: Some("USDC".to_string()),
            fee_asset_decimals: Some(6),
            expires_at: 1_700_000_120,
            failure: None,
        };
        orchestra::storage_adapter::OrchestraStorageAdapter::new(Arc::clone(&storage))
            .upsert(&data)
            .await
            .unwrap();
        storage
    }

    fn invoice_details(invoice: &str) -> SparkInvoicePaymentDetails {
        SparkInvoicePaymentDetails {
            description: None,
            invoice: invoice.to_string(),
        }
    }

    fn payment(payment_type: PaymentType, details: PaymentDetails) -> crate::Payment {
        crate::Payment {
            id: "p1".to_string(),
            payment_type,
            status: PaymentStatus::Completed,
            amount: 1146,
            fees: 0,
            timestamp: 100,
            method: PaymentMethod::Spark,
            details: Some(details),
            conversion_details: None,
        }
    }

    fn spark_details(invoice: Option<&str>) -> PaymentDetails {
        PaymentDetails::Spark {
            invoice_details: invoice.map(invoice_details),
            htlc_details: None,
            conversion_info: None,
        }
    }

    fn token_details(invoice: &str) -> PaymentDetails {
        PaymentDetails::Token {
            metadata: PaymentTokenMetadata {
                identifier: "btkn1usdb".to_string(),
                issuer_public_key: "02aa".to_string(),
                name: "Bitcoin USD".to_string(),
                ticker: "USDB".to_string(),
                decimals: 6,
                max_supply: 0,
                is_freezable: true,
            },
            tx_hash: "abcd".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: Some(invoice_details(invoice)),
            conversion_info: None,
        }
    }

    async fn stored_conversion_status(
        storage: &Arc<dyn crate::Storage>,
        payment_id: &str,
    ) -> Option<crate::ConversionStatus> {
        let stored = storage
            .get_payment_by_id(payment_id.to_string())
            .await
            .unwrap();
        match extract_conversion_info(stored.details) {
            Some(ConversionInfo::Orchestra { status, .. }) => Some(status),
            _ => None,
        }
    }

    #[tokio::test]
    async fn spark_receive_fulfilling_an_open_invoice_gets_pending_conversion_info() {
        let storage = storage_with_open_receive("spark1inv").await;
        let payment = payment(PaymentType::Receive, spark_details(Some("spark1inv")));
        storage.apply_payment_update(payment.clone()).await.unwrap();

        let attached = attach_receive_metadata_for_payment(&storage, &payment)
            .await
            .unwrap();

        assert!(attached);
        assert_eq!(
            stored_conversion_status(&storage, &payment.id).await,
            Some(crate::ConversionStatus::Pending)
        );
    }

    #[tokio::test]
    async fn token_receive_fulfilling_an_open_invoice_gets_pending_conversion_info() {
        let storage = storage_with_open_receive("spark1inv").await;
        let payment = payment(PaymentType::Receive, token_details("spark1inv"));
        storage.apply_payment_update(payment.clone()).await.unwrap();

        let attached = attach_receive_metadata_for_payment(&storage, &payment)
            .await
            .unwrap();

        assert!(attached);
        assert_eq!(
            stored_conversion_status(&storage, &payment.id).await,
            Some(crate::ConversionStatus::Pending)
        );
    }

    #[tokio::test]
    async fn a_payment_already_carrying_a_conversion_is_left_alone() {
        let storage = storage_with_open_receive("spark1inv").await;
        let payment = payment(PaymentType::Receive, spark_details(Some("spark1inv")));
        storage.apply_payment_update(payment.clone()).await.unwrap();
        let mut completed = orchestra_receive_info_placeholder();
        if let ConversionInfo::Orchestra { status, .. } = &mut completed {
            *status = crate::ConversionStatus::Completed;
        }
        storage
            .insert_payment_metadata(
                payment.id.clone(),
                crate::PaymentMetadata {
                    conversion_info: Some(completed),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let attached = attach_receive_metadata_for_payment(&storage, &payment)
            .await
            .unwrap();

        assert!(!attached);
        assert_eq!(
            stored_conversion_status(&storage, &payment.id).await,
            Some(crate::ConversionStatus::Completed)
        );
    }

    #[tokio::test]
    async fn other_payments_get_nothing() {
        let storage = storage_with_open_receive("spark1inv").await;

        for payment in [
            payment(PaymentType::Receive, spark_details(Some("spark1other"))),
            payment(PaymentType::Receive, spark_details(None)),
            payment(PaymentType::Send, spark_details(Some("spark1inv"))),
        ] {
            let attached = attach_receive_metadata_for_payment(&storage, &payment)
                .await
                .unwrap();
            assert!(!attached, "{payment:?}");
        }
    }

    fn orchestra_receive_info_placeholder() -> ConversionInfo {
        ConversionInfo::Orchestra {
            order_id: "ord".to_string(),
            quote_id: "q_match".to_string(),
            read_token: None,
            chain: "arbitrum".to_string(),
            chain_id: Some("42161".to_string()),
            asset: "USDC".to_string(),
            recipient_address: "sp1rcv".to_string(),
            asset_amount_in: Some(1_000_000),
            estimated_out: 1146,
            delivered_amount: Some(1146),
            external_tx_hash: Some("0xdeposit".to_string()),
            refund_tx_hash: None,
            status: crate::ConversionStatus::Pending,
            fee_amount: Some(10_000),
            service_fee_amount: Some(10_000),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            asset_decimals: 6,
            asset_contract: Some("0xUSDC".to_string()),
        }
    }
}
