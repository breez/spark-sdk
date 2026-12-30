use super::super::test_helpers::*;
use super::{estimate_from_rate, sats_from_conversion, validate_dust, validate_request};
use crate::{
    ConversionOptions, ConversionType, FeePolicy, OnchainConfirmationSpeed, SendOnchainFeeQuote,
    error::SdkError,
};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

// ============ validate_request ============

// ---- Amount required ----

#[test_all]
fn test_validate_bitcoin_address_with_amount() {
    let request = create_bitcoin_amount_request(1000);
    let result = validate_request(&request);
    assert!(result.is_ok(), "Should succeed when amount is provided");
}

#[test_all]
fn test_validate_bitcoin_address_without_amount() {
    let request = create_test_request(); // No amount
    let result = validate_request(&request);
    assert!(result.is_err(), "Should fail when amount is not provided");
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("Amount is required"),
            "Error message should mention requirement"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}

// ---- Token identifier requires ToBitcoin conversion ----

#[test_all]
fn test_validate_bitcoin_address_with_token_identifier() {
    let request = create_token_amount_request(1000, "token123");
    let result = validate_request(&request);
    assert!(
        result.is_err(),
        "Should fail when token identifier is provided"
    );
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("can't be provided"),
            "Error message should mention it can't be provided"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}

// ---- Token amount ----

fn token_amount_request(fee_policy: Option<FeePolicy>) -> crate::PrepareSendPaymentRequest {
    let mut request = create_token_amount_request(2000, "token123");
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    request.fee_policy = fee_policy;
    request
}

#[test_all]
fn test_validate_bitcoin_address_token_amount_accepts_every_fee_policy() {
    for fee_policy in [
        None,
        Some(FeePolicy::FeesExcluded),
        Some(FeePolicy::FeesIncluded),
    ] {
        let request = token_amount_request(fee_policy);
        assert_eq!(validate_request(&request).unwrap(), 2000, "{fee_policy:?}");
    }
}

// ---- FeesIncluded ----

#[test_all]
fn test_validate_bitcoin_address_with_fees_included() {
    let request = create_fees_included_request(1000);
    let result = validate_request(&request);
    assert!(
        result.is_ok(),
        "Should succeed when FeesIncluded is used for Bitcoin address"
    );
}

// ---- Conversion direction ----

#[test_all]
fn test_validate_bitcoin_address_with_valid_conversion() {
    let mut request = create_bitcoin_amount_request(1000);
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    let result = validate_request(&request);
    assert!(
        result.is_ok(),
        "Should succeed when conversion to Bitcoin is provided"
    );
}

#[test_all]
fn test_validate_bitcoin_address_with_invalid_conversion() {
    let mut request = create_bitcoin_amount_request(1000);
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    let result = validate_request(&request);
    assert!(
        result.is_err(),
        "Should fail when conversion from Bitcoin is provided"
    );
}

// ============ coop-exit fee estimate ============

const SPEEDS: [OnchainConfirmationSpeed; 3] = [
    OnchainConfirmationSpeed::Slow,
    OnchainConfirmationSpeed::Medium,
    OnchainConfirmationSpeed::Fast,
];

fn fee_for(quote: &SendOnchainFeeQuote, speed: &OnchainConfirmationSpeed) -> u64 {
    match speed {
        OnchainConfirmationSpeed::Slow => quote.speed_slow.total_fee_sat(),
        OnchainConfirmationSpeed::Medium => quote.speed_medium.total_fee_sat(),
        OnchainConfirmationSpeed::Fast => quote.speed_fast.total_fee_sat(),
    }
}

/// The step between the provider's speeds, measured at 240 sats. The
/// estimate has to clear a real fee by at least this much to survive the
/// rate moving a rung while the conversion runs, and by no more than two of
/// them, or the conversion is sized against a fee nowhere near the real one.
const MEASURED_RUNG_SAT: u64 = 240;

/// Asserts the estimate bounds `measured` with between one and two rungs of
/// headroom, rather than pinning an exact margin, which the rate moves.
fn assert_bounds(estimated: u64, measured: u64, context: &str) {
    let margin = estimated.saturating_sub(measured);
    assert!(
        estimated >= measured.saturating_add(MEASURED_RUNG_SAT),
        "estimate of {estimated} should clear the {measured} sat fee by a \
         rung, {context}"
    );
    assert!(
        margin <= MEASURED_RUNG_SAT.saturating_mul(2),
        "estimate of {estimated} overshoots the {measured} sat fee by \
         {margin} sats, over two rungs, {context}"
    );
}

#[test_all]
fn test_estimate_bounds_every_measured_fee() {
    // Total fees the mainnet provider quoted on 2026-08-28, by the
    // mempool.space high-priority rate at the time. Written out rather than
    // recomputed from the constants, so that changing any of them fails
    // here instead of scaling both sides of the comparison together.
    let measured: [(u64, [u64; 3]); 4] = [
        (2, [1470, 1710, 1950]),
        (3, [1710, 1950, 2190]),
        (4, [1950, 2190, 2430]),
        (5, [2190, 2430, 2670]),
    ];

    for (network_rate, fees) in measured {
        let quote = estimate_from_rate(network_rate);
        for (speed, measured_fee) in SPEEDS.iter().zip(fees) {
            assert_bounds(
                fee_for(&quote, speed),
                measured_fee,
                &format!("measured at {network_rate} sat/vB for {speed:?}"),
            );
        }
    }
}

#[test_all]
fn test_estimate_covers_the_fee_the_production_send_paid() {
    // The withdrawal that verified this fix paid 1,710 sats at the fast
    // speed with the network rate at 1 sat/vB.
    let quote = estimate_from_rate(1);
    assert_bounds(
        quote.speed_fast.total_fee_sat(),
        1710,
        "paid by the production send at 1 sat/vB for Fast",
    );
}

#[test_all]
fn test_estimate_speeds_are_ordered() {
    let quote = estimate_from_rate(3);
    assert!(quote.speed_slow.total_fee_sat() < quote.speed_medium.total_fee_sat());
    assert!(quote.speed_medium.total_fee_sat() < quote.speed_fast.total_fee_sat());
}

#[test_all]
fn test_estimate_is_marked_and_carries_no_provider_identity() {
    // `expires_at` of zero also reads as long expired, so the send refetches.
    let quote = estimate_from_rate(3);
    assert!(quote.is_estimate);
    assert!(quote.id.is_empty());
    assert_eq!(quote.expires_at, 0);
}

#[test_all]
fn test_estimate_saturates() {
    let quote = estimate_from_rate(u64::MAX);
    assert!(quote.speed_fast.total_fee_sat() > 0);
}

// ============ sats_from_conversion ============

// This predicate decides whether the prepare response carries a fee quote:
// true means the sats do not exist yet, so the quote is fetched at send.

fn to_bitcoin() -> ConversionOptions {
    ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    }
}

#[test_all]
fn test_sats_from_conversion_stable_balance_and_short() {
    // The reported case: stable balance holding no sats at all.
    assert!(sats_from_conversion(true, None, 0, 10_000));
}

#[test_all]
fn test_sats_from_conversion_explicit_to_bitcoin_and_short() {
    assert!(sats_from_conversion(false, Some(&to_bitcoin()), 0, 10_000));
}

#[test_all]
fn test_sats_from_conversion_covered_balance_still_quotes() {
    // A wallet that can already cover the amount has funds to quote
    // against, so it keeps its prepare-time fee quote whether or not stable
    // balance is on or a conversion was asked for.
    assert!(!sats_from_conversion(true, None, 50_000, 10_000));
    assert!(!sats_from_conversion(
        false,
        Some(&to_bitcoin()),
        50_000,
        10_000
    ));
}

#[test_all]
fn test_sats_from_conversion_boundary() {
    // Exactly covering the amount is covered: the check is `<`.
    assert!(!sats_from_conversion(true, None, 10_000, 10_000));
    assert!(sats_from_conversion(true, None, 9_999, 10_000));
}

#[test_all]
fn test_sats_from_conversion_needs_a_conversion_in_play() {
    // Short of the amount with nothing to convert from is insufficient
    // funds, not a deferred quote.
    assert!(!sats_from_conversion(false, None, 0, 10_000));
}

#[test_all]
fn test_sats_from_conversion_from_bitcoin_is_not_a_source() {
    // FromBitcoin spends sats to buy tokens, so it does not produce the
    // sats this send needs. `validate_request` rejects it for this
    // destination anyway.
    let options = ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    };
    assert!(!sats_from_conversion(false, Some(&options), 0, 10_000));
}

// ============ validate_dust ============

// ---- Base dust limit ----

#[test_all]
fn test_validate_dust_above_limit() {
    assert!(validate_dust(1000, 546, FeePolicy::FeesExcluded, 0).is_ok());
}

#[test_all]
fn test_validate_dust_below_limit() {
    let result = validate_dust(500, 546, FeePolicy::FeesExcluded, 0);
    assert!(result.is_err(), "Should fail below dust limit");
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("below the minimum") && !msg.contains("after lowest fees"),
            "Should use the base (pre-fee) message"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_dust_amount_equals_limit() {
    // Boundary: amount == dust is allowed (check is `<`, not `<=`).
    assert!(validate_dust(546, 546, FeePolicy::FeesExcluded, 0).is_ok());
}

// ---- FeesExcluded ignores fee ----

#[test_all]
fn test_validate_dust_fees_excluded_ignores_fee() {
    // FeesExcluded: a large fee is irrelevant as long as amount >= dust.
    assert!(validate_dust(600, 546, FeePolicy::FeesExcluded, 1000).is_ok());
}

// ---- FeesIncluded post-fee output ----

#[test_all]
fn test_validate_dust_fees_included_output_above_limit() {
    // 1000 - 400 = 600 >= 546 → ok.
    assert!(validate_dust(1000, 546, FeePolicy::FeesIncluded, 400).is_ok());
}

#[test_all]
fn test_validate_dust_fees_included_output_equals_limit() {
    // Boundary: post-fee output exactly equals dust is allowed. 946 - 400 = 546.
    assert!(validate_dust(946, 546, FeePolicy::FeesIncluded, 400).is_ok());
}

#[test_all]
fn test_validate_dust_fees_included_output_below_limit() {
    // 1000 - 500 = 500 < 546 → fail with the post-fee message.
    let result = validate_dust(1000, 546, FeePolicy::FeesIncluded, 500);
    assert!(result.is_err(), "Should fail when post-fee output dusts");
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("after lowest fees of 500 sats"),
            "Should use the post-fee message"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_dust_fees_included_fee_exceeds_amount() {
    // min_fee_sats > amount_sats: output saturates to 0 (no underflow) and
    // dusts → error with the post-fee message.
    let result = validate_dust(600, 546, FeePolicy::FeesIncluded, 1000);
    assert!(result.is_err(), "Should fail when fee exceeds amount");
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("after lowest fees of 1000 sats"),
            "Should use the post-fee message"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}
