use super::*;
use crate::{ConversionStatus, PaymentMethod};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn seed_debug_redacts_secrets() {
    let mnemonic = Seed::Mnemonic {
        mnemonic: "abandon ability able".to_string(),
        passphrase: Some("hunter2".to_string()),
    };
    let rendered = format!("{mnemonic:?}");
    assert!(!rendered.contains("abandon"), "{rendered}");
    assert!(!rendered.contains("hunter2"), "{rendered}");

    let entropy = format!("{:?}", Seed::Entropy(vec![0xab; 16]));
    assert!(!entropy.contains("171"), "{entropy}");
}

#[test_all]
fn debug_fmt_redacts_the_preimage_of_a_bolt11_receive() {
    let preimage = "ab".repeat(32);
    let method = ReceivePaymentMethod::Bolt11Invoice {
        description: Bolt11InvoiceDescription::Memo {
            memo: "test".to_string(),
        },
        amount_sats: Some(1_000),
        expiry_secs: None,
        payment_hash: None,
        receiver_identity_public_key: None,
        preimage: Some(preimage.clone()),
        fee_policy: None,
    };

    let written = format!("{method:?}");

    assert!(
        written.contains(r#"preimage: Some("<redacted>")"#),
        "{written}"
    );
    assert!(!written.contains(&preimage), "{written}");
}

#[test_all]
fn debug_fmt_redacts_the_preimage_of_a_lightning_send_status() {
    let preimage = "ab".repeat(32);
    let response = FetchLightningSendStatusResponse {
        status: Some(PaymentStatus::Completed),
        preimage: Some(preimage.clone()),
    };

    let written = format!("{response:?}");

    assert!(
        written.contains(r#"preimage: Some("<redacted>")"#),
        "{written}"
    );
    assert!(!written.contains(&preimage), "{written}");
}

#[test_all]
fn payment_link_types_map_to_bridge_from_cash_app() {
    let route = crate::CrossChainRoutePair {
        provider: crate::CrossChainProvider::Orchestra,
        chain: "base".to_string(),
        chain_id: None,
        asset: "USDC".to_string(),
        contract_address: None,
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    };
    let request: BridgeFromCashAppRequest = PreparePaymentLinkRequest {
        address: "0xabc".to_string(),
        route: route.clone(),
        amount: 1_000_000,
        fee_policy: Some(FeePolicy::FeesIncluded),
        max_slippage_bps: Some(50),
    }
    .into();
    assert_eq!(request.address, "0xabc");
    assert_eq!(request.route, route);
    assert_eq!(request.amount, 1_000_000);
    assert_eq!(request.fee_policy, Some(FeePolicy::FeesIncluded));
    assert_eq!(request.max_slippage_bps, Some(50));

    let response: PreparePaymentLinkResponse = BridgeFromCashAppResponse {
        url: "https://cash.app/launch/lightning/lnbc1".to_string(),
        amount_sats: 1_500,
        estimated_out: 990_000,
        asset: "USDC".to_string(),
        service_fee_amount: 10_000,
        service_fee_asset: Some("USDC".to_string()),
        service_fee_asset_decimals: Some(6),
        expires_at: 1_791_374_400,
    }
    .into();
    assert_eq!(response.url, "https://cash.app/launch/lightning/lnbc1");
    assert_eq!(response.amount_sats, 1_500);
    assert_eq!(response.estimated_out, 990_000);
    assert_eq!(response.asset, "USDC");
    assert_eq!(response.service_fee_amount, 10_000);
    assert_eq!(response.service_fee_asset.as_deref(), Some("USDC"));
    assert_eq!(response.service_fee_asset_decimals, Some(6));
    assert_eq!(response.expires_at, "2026-10-07T12:00:00Z");
}

fn spark_payment(conversion_info: Option<ConversionInfo>) -> Payment {
    Payment {
        id: "pmt".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 1_000,
        fees: 0,
        timestamp: 0,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info,
        }),
        conversion_details: None,
    }
}

fn amm_info() -> ConversionInfo {
    ConversionInfo::Amm {
        pool_id: "pool".to_string(),
        conversion_id: "conv".to_string(),
        status: ConversionStatus::Completed,
        fee: None,
        purpose: None,
        amount_adjustment: None,
        degradation: None,
    }
}

fn orchestra_info() -> ConversionInfo {
    ConversionInfo::Orchestra {
        order_id: "ord".to_string(),
        quote_id: "q".to_string(),
        read_token: None,
        chain: "base".to_string(),
        chain_id: Some("8453".to_string()),
        asset: "USDC".to_string(),
        recipient_address: "sp1rcv".to_string(),
        asset_amount_in: Some(1_000_000),
        estimated_out: 990_000,
        delivered_amount: Some(990_000),
        external_tx_hash: None,
        refund_tx_hash: None,
        status: ConversionStatus::Completed,
        fee_amount: Some(10_000),
        service_fee_amount: None,
        service_fee_asset: None,
        service_fee_asset_decimals: None,
        asset_decimals: 6,
        asset_contract: None,
    }
}

#[test_all]
fn only_amm_legs_are_conversion_children() {
    // The AMM settles a conversion as its own payments, and those are the
    // ones the event middleware keeps to itself.
    assert!(spark_payment(Some(amm_info())).is_conversion_child());

    // A cross-chain conversion annotates the payment the user made or
    // received. Treating it as a child would swallow its events, which on
    // receive is the only signal the funds arrived.
    assert!(!spark_payment(Some(orchestra_info())).is_conversion_child());

    assert!(!spark_payment(None).is_conversion_child());
}

#[test_all]
fn claim_error_stored_with_a_fee_and_rate_still_loads() {
    let stored = r#"{"MaxDepositClaimFeeExceeded":{"tx":"tx","vout":1,
            "max_fee":{"Rate":{"sat_per_vbyte":2}},"required_fee_sats":500,
            "required_fee_rate_sat_per_vbyte":6}}"#;
    let error: crate::DepositClaimError = serde_json::from_str(stored).unwrap();
    assert_eq!(
        error,
        crate::DepositClaimError::MaxDepositClaimFeeExceeded {
            tx: "tx".to_string(),
            vout: 1,
            max_fee_sats: None,
            required_fee_sats: 500,
        }
    );
}

#[test_all]
fn max_fee_stored_without_a_proportional_part_still_loads() {
    for (stored, onchain) in [
        (
            r#"{"Fixed":{"amount":500}}"#,
            MaxOnchainFee::Fixed { amount: 500 },
        ),
        (
            r#"{"Rate":{"sat_per_vbyte":12}}"#,
            MaxOnchainFee::Rate { sat_per_vbyte: 12 },
        ),
        (
            r#"{"NetworkRecommended":{"leeway_sat_per_vbyte":3}}"#,
            MaxOnchainFee::NetworkRecommended {
                leeway_sat_per_vbyte: 3,
            },
        ),
    ] {
        let max_fee: MaxFee = serde_json::from_str(stored).unwrap();
        assert_eq!(
            max_fee,
            MaxFee {
                onchain,
                proportional_ppm: None,
                fixed_sats: None,
            }
        );
    }
}

#[test_all]
fn max_fee_is_stored_in_its_flat_shape() {
    let max_fee = MaxFee {
        onchain: MaxOnchainFee::Fixed { amount: 500 },
        proportional_ppm: Some(1_000),
        fixed_sats: None,
    };
    let stored = serde_json::to_string(&max_fee).unwrap();
    assert_eq!(
        stored,
        r#"{"Fixed":{"amount":500,"proportional_ppm":1000}}"#
    );
    assert_eq!(serde_json::from_str::<MaxFee>(&stored).unwrap(), max_fee);
    let without_ppm = MaxFee {
        onchain: MaxOnchainFee::Rate { sat_per_vbyte: 2 },
        proportional_ppm: None,
        fixed_sats: None,
    };
    assert_eq!(
        serde_json::to_string(&without_ppm).unwrap(),
        r#"{"Rate":{"sat_per_vbyte":2}}"#
    );
}

#[test_all]
fn max_fee_stores_its_fixed_part() {
    let max_fee = MaxFee {
        onchain: MaxOnchainFee::Rate { sat_per_vbyte: 1 },
        proportional_ppm: None,
        fixed_sats: Some(500),
    };
    let stored = serde_json::to_string(&max_fee).unwrap();
    assert_eq!(stored, r#"{"Rate":{"sat_per_vbyte":1,"fixed_sats":500}}"#);
    assert_eq!(serde_json::from_str::<MaxFee>(&stored).unwrap(), max_fee);
}

#[test_all]
fn max_fee_ignores_unknown_stored_fields() {
    let max_fee: MaxFee =
        serde_json::from_str(r#"{"Rate":{"sat_per_vbyte":1,"not_yet_known":7}}"#).unwrap();
    assert_eq!(max_fee.onchain, MaxOnchainFee::Rate { sat_per_vbyte: 1 });
    assert_eq!(max_fee.fixed_sats, None);
}

#[test_all]
fn max_fee_display_shows_its_fixed_part() {
    let mut max_fee = MaxFee {
        onchain: MaxOnchainFee::Rate { sat_per_vbyte: 1 },
        proportional_ppm: Some(1_000),
        fixed_sats: Some(500),
    };
    assert_eq!(max_fee.to_string(), "Rate: 1 + 500 sats + 1000 ppm");
    max_fee.fixed_sats = Some(0);
    assert_eq!(max_fee.to_string(), "Rate: 1 + 1000 ppm");
}

#[test_all]
fn recovery_funding_without_a_strategy_reads_as_per_branch() {
    // A quote is held while its funding is gathered, so one stored before the
    // field existed still has to read back, as the funding it always was.
    let stored = r#"{"single_utxo_sats":5000,"per_branch":[{"leaf_id":"a","funding_sats":5000}]}"#;
    let funding: RecoveryFunding = serde_json::from_str(stored).unwrap();
    assert_eq!(funding.strategy, CpfpFundingStrategy::PerBranch);

    let per_node = RecoveryFunding {
        strategy: CpfpFundingStrategy::PerNode,
        ..funding
    };
    let round_trip: RecoveryFunding =
        serde_json::from_str(&serde_json::to_string(&per_node).unwrap()).unwrap();
    assert_eq!(round_trip.strategy, CpfpFundingStrategy::PerNode);
}
