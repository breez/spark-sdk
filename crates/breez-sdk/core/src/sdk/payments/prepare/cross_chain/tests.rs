use super::*;
use crate::{CrossChainProvider, cross_chain::DeliveryMethod, error::SdkError};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

// ---- validate_request ----

#[test_all]
fn validate_request_rejects_zero_amount() {
    let err = validate_request(0, None).unwrap_err();
    assert!(matches!(err, SdkError::InvalidInput(_)));
}

#[test_all]
fn validate_request_rejects_from_bitcoin_conversion() {
    let opts = ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    };
    let err = validate_request(1000, Some(&opts)).unwrap_err();
    let SdkError::InvalidInput(msg) = err else {
        panic!("expected InvalidInput, got {err:?}");
    };
    assert!(msg.contains("FromBitcoin"));
}

#[test_all]
fn validate_request_allows_to_bitcoin_conversion() {
    let opts = ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "USDB".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    };
    assert!(validate_request(1000, Some(&opts)).is_ok());
}

#[test_all]
fn validate_request_allows_no_conversion() {
    assert!(validate_request(1000, None).is_ok());
}

// ---- decide_cross_chain_source ----

fn route_with_sources(sources: Vec<SparkAsset>) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: "base".to_string(),
        chain_id: Some("8453".to_string()),
        asset: "USDC".to_string(),
        contract_address: None,
        decimals: 6,
        exact_out_eligible: false,
        accepted_assets: sources
            .into_iter()
            .map(|asset| crate::cross_chain::CrossChainAcceptedAsset {
                asset,
                limits: None,
            })
            .collect(),
        delivery_methods: vec![DeliveryMethod::Spark],
        requested_amount: None,
    }
}

fn to_bitcoin(token: &str) -> ConversionOptions {
    ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: token.to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    }
}

/// A top-up from a token the route takes is paid in that token instead.
#[test_all]
fn a_stable_top_up_pays_in_the_token_when_the_route_takes_it() {
    let route = route_with_sources(vec![
        SparkAsset::Bitcoin,
        SparkAsset::Token {
            token_identifier: "usdb".to_string(),
        },
    ]);

    assert_eq!(
        direct_stable_token(&route, Some(&to_bitcoin("usdb"))),
        Some("usdb".to_string())
    );
}

/// A route that takes only sats keeps the conversion step.
#[test_all]
fn a_stable_top_up_converts_when_the_route_takes_only_sats() {
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);

    assert_eq!(direct_stable_token(&route, Some(&to_bitcoin("usdb"))), None);
    assert_eq!(direct_stable_token(&route, None), None);
}

#[test_all]
fn source_resolution_explicit_options_win() {
    let opts = ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    };
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    let result = decide_cross_chain_source(&route, None, Some(&opts), None, None);
    assert!(matches!(result, CrossChainSourceDecision::UseAsIs(Some(_))));
}

#[test_all]
fn source_resolution_token_directly_supported() {
    let token = "USDB".to_string();
    let route = route_with_sources(vec![SparkAsset::Token {
        token_identifier: "USDB".to_string(),
    }]);
    let result = decide_cross_chain_source(&route, Some(&token), None, None, None);
    assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
}

#[test_all]
fn source_resolution_auto_inject_to_bitcoin_for_active_stable_token() {
    let token = "USDB".to_string();
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    let result = decide_cross_chain_source(&route, Some(&token), None, Some(&token), Some(150));
    match result {
        CrossChainSourceDecision::UseAsIs(Some(opts)) => {
            assert!(matches!(
                opts.conversion_type,
                ConversionType::ToBitcoin { ref from_token_identifier } if from_token_identifier == "USDB"
            ));
            assert_eq!(opts.max_slippage_bps, Some(150));
        }
        other => panic!("expected ToBitcoin auto-inject, got {other:?}"),
    }
}

#[test_all]
fn source_resolution_token_not_supported_no_stable() {
    let token = "USDC".to_string();
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    // Active stable is a different token → don't auto-inject.
    let other = "USDB".to_string();
    let result = decide_cross_chain_source(&route, Some(&token), None, Some(&other), None);
    assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
}

#[test_all]
fn source_resolution_no_token_route_accepts_bitcoin_defers_to_stable() {
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    let result = decide_cross_chain_source(&route, None, None, None, None);
    assert_eq!(result, CrossChainSourceDecision::DeferToStableBalance);
}

#[test_all]
fn source_resolution_no_token_route_token_only() {
    let route = route_with_sources(vec![SparkAsset::Token {
        token_identifier: "USDB".to_string(),
    }]);
    let result = decide_cross_chain_source(&route, None, None, None, None);
    assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
}

#[test_all]
fn source_resolution_explicit_options_override_token_and_stable() {
    // Even when token is supported AND it's the active stable token, an
    // explicit conversion_options from the caller wins.
    let token = "USDB".to_string();
    let explicit = ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "USDC".to_string(),
        },
        max_slippage_bps: Some(75),
        completion_timeout_secs: None,
    };
    let route = route_with_sources(vec![
        SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        },
        SparkAsset::Bitcoin,
    ]);
    let result =
        decide_cross_chain_source(&route, Some(&token), Some(&explicit), Some(&token), None);
    match result {
        CrossChainSourceDecision::UseAsIs(Some(opts)) => {
            // Got the caller's options verbatim, not the auto-injected
            // ToBitcoin-from-USDB.
            assert!(matches!(
                opts.conversion_type,
                ConversionType::ToBitcoin { ref from_token_identifier } if from_token_identifier == "USDC"
            ));
            assert_eq!(opts.max_slippage_bps, Some(75));
        }
        other => panic!("explicit options should win; got {other:?}"),
    }
}

#[test_all]
fn source_resolution_token_directly_supported_wins_over_stable_auto_inject() {
    // When the token is in the route's accepted_assets AND it's the
    // active stable token, prefer the direct token path over auto-injecting
    // ToBitcoin.
    let token = "USDB".to_string();
    let route = route_with_sources(vec![
        SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        },
        SparkAsset::Bitcoin,
    ]);
    let result = decide_cross_chain_source(&route, Some(&token), None, Some(&token), Some(150));
    assert_eq!(
        result,
        CrossChainSourceDecision::UseAsIs(None),
        "direct token send should be preferred when supported"
    );
}

#[test_all]
fn source_resolution_stable_token_but_route_token_only() {
    // Token is the active stable, but route only accepts tokens (a
    // different one). Can't auto-inject ToBitcoin because the route
    // doesn't accept sats. Falls through to UseAsIs(None) and the
    // post-validation will surface the route-mismatch error.
    let token = "USDB".to_string();
    let route = route_with_sources(vec![SparkAsset::Token {
        token_identifier: "USDC".to_string(),
    }]);
    let result = decide_cross_chain_source(&route, Some(&token), None, Some(&token), Some(150));
    assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
}

// ---- validate_route_supports_effective_source ----

#[test_all]
fn validate_effective_source_no_token_no_conversion_route_accepts_bitcoin() {
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    assert!(validate_route_supports_effective_source(&route, None, None).is_ok());
}

#[test_all]
fn validate_effective_source_no_token_no_conversion_route_token_only_errors() {
    let route = route_with_sources(vec![SparkAsset::Token {
        token_identifier: "USDB".to_string(),
    }]);
    let err = validate_route_supports_effective_source(&route, None, None).unwrap_err();
    let SdkError::InvalidInput(msg) = err else {
        panic!("expected InvalidInput, got {err:?}");
    };
    assert!(
        msg.contains("sats") && msg.contains("USDB"),
        "error should mention 'sats' and list supported token (got: {msg})"
    );
}

#[test_all]
fn validate_effective_source_token_supported_directly() {
    let token = "USDB".to_string();
    let route = route_with_sources(vec![SparkAsset::Token {
        token_identifier: "USDB".to_string(),
    }]);
    assert!(validate_route_supports_effective_source(&route, Some(&token), None).is_ok());
}

#[test_all]
fn validate_effective_source_token_unsupported_errors() {
    let token = "USDC".to_string();
    let route = route_with_sources(vec![
        SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        },
        SparkAsset::Bitcoin,
    ]);
    let err = validate_route_supports_effective_source(&route, Some(&token), None).unwrap_err();
    let SdkError::InvalidInput(msg) = err else {
        panic!("expected InvalidInput, got {err:?}");
    };
    assert!(
        msg.contains("USDC") && msg.contains("USDB") && msg.contains("sats"),
        "error should mention unsupported token + supported list (got: {msg})"
    );
}

#[test_all]
fn validate_effective_source_conversion_present_route_must_accept_sats() {
    // With conversion active, the effective source is sats regardless
    // of the user's token_identifier: so the route must accept sats.
    let token = "USDB".to_string();
    let opts = ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "USDB".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    };
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    assert!(
        validate_route_supports_effective_source(&route, Some(&token), Some(&opts)).is_ok(),
        "conversion → sats should pass when route accepts sats"
    );
}

#[test_all]
fn validate_effective_source_conversion_present_but_route_token_only_errors() {
    // Conversion makes effective source sats, but route only accepts tokens:
    // the user can't get there even with a conversion.
    let token = "USDB".to_string();
    let opts = ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "USDB".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    };
    let route = route_with_sources(vec![SparkAsset::Token {
        token_identifier: "USDC".to_string(),
    }]);
    let err =
        validate_route_supports_effective_source(&route, Some(&token), Some(&opts)).unwrap_err();
    assert!(matches!(err, SdkError::InvalidInput(_)));
}

// ---- requested_amount ----

#[test_all]
fn requested_amount_is_delivered_with_fees_on_top() {
    let route = CrossChainRoutePair {
        requested_amount: Some(5_500_000),
        ..route_with_sources(vec![SparkAsset::Bitcoin])
    };
    assert_eq!(
        requested_amount(&route, FeePolicy::FeesExcluded).unwrap(),
        5_500_000
    );
    assert!(matches!(
        requested_amount(&route, FeePolicy::FeesIncluded),
        Err(SdkError::InvalidInput(_))
    ));
}

#[test_all]
fn route_without_a_request_needs_an_amount() {
    let route = route_with_sources(vec![SparkAsset::Bitcoin]);
    let err = requested_amount(&route, FeePolicy::FeesExcluded).unwrap_err();
    assert!(matches!(err, SdkError::InvalidInput(msg) if msg.contains("Amount is required")));
}

#[test_all]
fn rescale_up_never_loses_value() {
    assert_eq!(rescale_decimals_up(5_500_000, 6, 6).unwrap(), 5_500_000);
    assert_eq!(
        rescale_decimals_up(5_500_000, 6, 18).unwrap(),
        5_500_000_000_000_000_000
    );
    assert_eq!(
        rescale_decimals_up(5_500_000_000_000_000_000, 18, 6).unwrap(),
        5_500_000
    );
    assert_eq!(
        rescale_decimals_up(5_500_000_000_000_000_001, 18, 6).unwrap(),
        5_500_001
    );
}

// ---- compute_conversion_overrides ----

fn estimate_with_amount_in(amount_in: u128, amount_out: u128) -> ConversionEstimate {
    ConversionEstimate {
        options: ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "tok".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        },
        amount_in,
        amount_out,
        fee: 0,
        amount_adjustment: None,
    }
}

#[test_all]
fn compute_overrides_returns_default_when_estimate_is_none() {
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(None, &src_meta, "USDC", 6, 1_000_000).expect("pure helper");
    assert!(overrides.amount_in.is_none());
    assert!(overrides.asset_amount_in.is_none());
    assert!(overrides.fee_amount.is_none());
}

#[test_all]
fn compute_overrides_stable_pair_populates_all_three_fields() {
    let est = estimate_with_amount_in(1_020_434, 1_002_502);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 1_000_000).unwrap();
    assert_eq!(overrides.amount_in, Some(1_020_434));
    // src/dest both 6 decimals → rescale is identity.
    assert_eq!(overrides.asset_amount_in, Some(1_020_434));
    // fee = asset_amount_in - provider_estimated_out
    assert_eq!(overrides.fee_amount, Some(20_434));
}

#[test_all]
fn compute_overrides_rescales_decimals_when_source_dest_differ() {
    // Hypothetical USDB at 8 decimals → USDC at 6 decimals.
    let est = estimate_with_amount_in(102_043_400, 0);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 8,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 1_000_000).unwrap();
    // 102_043_400 / 10^2 = 1_020_434
    assert_eq!(overrides.asset_amount_in, Some(1_020_434));
    assert_eq!(overrides.fee_amount, Some(20_434));
}

#[test_all]
fn compute_overrides_saturating_sub_clamps_when_delivery_over_input() {
    // Edge: AMM happens to over-deliver vs provider's estimated_out.
    let est = estimate_with_amount_in(1_000_000, 0);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 2_000_000).unwrap();
    assert_eq!(
        overrides.fee_amount,
        Some(0),
        "saturating_sub must clamp at 0 instead of underflowing"
    );
}

#[test_all]
fn compute_overrides_non_stable_source_keeps_only_token_debit() {
    let est = estimate_with_amount_in(1_020_434, 1_002_502);
    let src_meta = SrcTokenMetadata {
        ticker: "ACME".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 1_000_000).unwrap();
    assert_eq!(overrides.amount_in, Some(1_020_434));
    assert!(overrides.asset_amount_in.is_none());
    assert!(overrides.fee_amount.is_none());
}

#[test_all]
fn compute_overrides_native_destination_keeps_only_token_debit() {
    // USDB has no par with ETH: restating 1.02 USDB as 18dp ETH units
    // would claim 1.02 ETH.
    let est = estimate_with_amount_in(1_020_434, 1_002_502);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "ETH", 18, 400_000_000_000_000)
            .unwrap();
    assert_eq!(overrides.amount_in, Some(1_020_434));
    assert!(overrides.asset_amount_in.is_none());
    assert!(overrides.fee_amount.is_none());
}

// ---- fees_excluded_provider_sats ----

fn usdb_meta(decimals: u32) -> SrcTokenMetadata {
    SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals,
    }
}

#[test_all]
fn provider_sats_read_amount_in_source_decimals() {
    // $1,000 of 6dp USDB, padded 15 bps, at $100,000/BTC: $1,001.50.
    let sats = fees_excluded_provider_sats(&usdb_meta(6), 1_000_000_000, 15, 100_000.0).unwrap();
    assert_eq!(sats, 1_001_500);
}

#[test_all]
fn provider_sats_follow_a_higher_decimal_source() {
    // $10 of an 8dp USD token, padded 15 bps: $10.015.
    let sats = fees_excluded_provider_sats(&usdb_meta(8), 1_000_000_000, 15, 100_000.0).unwrap();
    assert_eq!(sats, 10_015);
}

#[test_all]
fn provider_sats_without_overpay_price_the_amount_itself() {
    let sats = fees_excluded_provider_sats(&usdb_meta(6), 1_000_000, 0, 100_000.0).unwrap();
    assert_eq!(sats, 1000);
}

#[test_all]
fn provider_sats_reject_non_stable_source() {
    let src_meta = SrcTokenMetadata {
        ticker: "ACME".to_string(),
        decimals: 6,
    };
    let err = fees_excluded_provider_sats(&src_meta, 1_000_000, 15, 100_000.0).unwrap_err();
    assert!(matches!(err, SdkError::InvalidInput(_)), "{err:?}");
}

// ---- build_response: ToBitcoin convention ----

fn mk_prepared(
    amount_in: u128,
    source_transfer_fee_sats: u64,
) -> crate::cross_chain::CrossChainSendPrepared {
    crate::cross_chain::CrossChainSendPrepared {
        amount_in,
        asset_amount_in: amount_in,
        estimated_out: amount_in.saturating_sub(30),
        fee_amount: 30,
        service_fee_amount: 20,
        service_fee_asset: None,
        service_fee_asset_decimals: None,
        source_transfer_fee_sats,
        fee_mode: CrossChainFeeMode::FeesExcluded,
        expires_at: "2099-01-01T00:00:00Z".to_string(),
        pair: CrossChainRoutePair {
            provider: crate::cross_chain::CrossChainProvider::Orchestra,
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            contract_address: None,
            decimals: 6,
            exact_out_eligible: false,
            accepted_assets: vec![],
            delivery_methods: vec![],
            requested_amount: None,
        },
        recipient_address: "0xabc".to_string(),
        token_identifier: None,
        provider_context: crate::cross_chain::CrossChainProviderContext::Orchestra {
            quote_id: "q1".to_string(),
            deposit_address: "sp1...".to_string(),
            deposit_amount: amount_in,
        },
        quote_read_token: None,
    }
}

#[test_all]
fn response_token_identifier_clears_on_to_bitcoin_for_cross_chain() {
    // ToBitcoin: cleared (outbound leg is sats). No conversion: passthrough.
    let est = estimate_with_amount_in(1_015_000, 1_050);
    let cleared = conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
    assert!(cleared.is_none());

    let preserved = conversion::response_token_identifier(None, Some("USDB".to_string()));
    assert_eq!(preserved, Some("USDB".to_string()));
}

/// Helper for `build_response` assertions: extracts the relevant fields
/// off the `CrossChainAddress` variant. Panics if the variant doesn't
/// match.
fn extract_cross_chain(method: &SendPaymentMethod) -> (u128, u128, u128, u64) {
    let SendPaymentMethod::CrossChainAddress {
        amount_in,
        asset_amount_in,
        fee_amount,
        source_transfer_fee_sats,
        ..
    } = method
    else {
        panic!("expected CrossChainAddress");
    };
    (
        *amount_in,
        *asset_amount_in,
        *fee_amount,
        *source_transfer_fee_sats,
    )
}

#[test_all]
fn build_response_feesexcluded_orchestra_shape_applies_token_debit_override() {
    // Orchestra shape: source_transfer_fee_sats = 0.
    let prepared = mk_prepared(1_050, 0);
    let est = estimate_with_amount_in(1_020_000, 1_050);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, prepared.estimated_out)
            .expect("pure helper");
    let response_token_identifier =
        conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
    let resp = build_response(
        prepared,
        1_050,
        response_token_identifier,
        Some(est),
        FeePolicy::FeesExcluded,
        &overrides,
    );
    assert_eq!(resp.amount, 1_050, "response.amount = provider invoice");
    assert!(resp.token_identifier.is_none(), "ToBitcoin clears it");
    let (amount_in, asset_amount_in, fee_amount, sttf) = extract_cross_chain(&resp.payment_method);
    assert_eq!(amount_in, 1_020_000, "amount_in = USDB debit");
    assert_eq!(
        asset_amount_in, 1_020_000,
        "USDB in USDC base units (parity)"
    );
    // fee = USDB_in_USDC_units - provider_estimated_out = 1_020_000 - (1_050 - 30)
    assert_eq!(fee_amount, 1_020_000 - 1_020);
    assert_eq!(sttf, 0);
}

#[test_all]
fn build_response_feesexcluded_boltz_shape_applies_token_debit_override_and_carries_ln_fee() {
    // Boltz shape: non-zero source_transfer_fee_sats for LN routing.
    let prepared = mk_prepared(1_050, 25);
    let est = estimate_with_amount_in(1_020_000, 1_075);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, prepared.estimated_out)
            .expect("pure helper");
    let response_token_identifier =
        conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
    let resp = build_response(
        prepared,
        1_050,
        response_token_identifier,
        Some(est),
        FeePolicy::FeesExcluded,
        &overrides,
    );
    assert_eq!(resp.amount, 1_050, "response.amount = invoice only");
    assert!(resp.token_identifier.is_none());
    let (amount_in, asset_amount_in, fee_amount, sttf) = extract_cross_chain(&resp.payment_method);
    assert_eq!(amount_in, 1_020_000, "amount_in = USDB debit (override)");
    assert_eq!(asset_amount_in, 1_020_000);
    assert_eq!(fee_amount, 1_020_000 - 1_020);
    assert_eq!(
        sttf, 25,
        "LN routing fee carried separately for send-side MinAmountOut expansion"
    );
}

#[test_all]
fn build_response_feesincluded_conversion_applies_token_debit_override_symmetrically() {
    // FeesIncluded conversion: response.amount is the user's gross sats
    // budget; payment_method still carries the USDB debit override.
    let prepared = mk_prepared(1_050, 25);
    let est = estimate_with_amount_in(1_020_000, 1_075);
    let src_meta = SrcTokenMetadata {
        ticker: "USDB".to_string(),
        decimals: 6,
    };
    let overrides =
        compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, prepared.estimated_out)
            .expect("pure helper");
    let response_token_identifier =
        conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
    let resp = build_response(
        prepared,
        1_075,
        response_token_identifier,
        Some(est),
        FeePolicy::FeesIncluded,
        &overrides,
    );
    assert_eq!(
        resp.amount, 1_075,
        "FeesIncluded response.amount = user's gross sats budget"
    );
    assert!(resp.token_identifier.is_none());
    let (amount_in, asset_amount_in, fee_amount, sttf) = extract_cross_chain(&resp.payment_method);
    assert_eq!(amount_in, 1_020_000, "amount_in = USDB debit (override)");
    assert_eq!(asset_amount_in, 1_020_000);
    assert_eq!(fee_amount, 1_020_000 - 1_020);
    assert_eq!(sttf, 25);
}
