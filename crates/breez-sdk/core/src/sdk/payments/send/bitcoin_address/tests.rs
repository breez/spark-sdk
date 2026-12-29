use super::{FEE_QUOTE_EXPIRY_BUFFER_SECS, affordable_speed, fee_for_speed, quote_is_valid};
use crate::{
    OnchainConfirmationSpeed, SendOnchainFeeQuote, SendOnchainSpeedFeeQuote, error::SdkError,
};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const SPEEDS: [OnchainConfirmationSpeed; 3] = [
    OnchainConfirmationSpeed::Slow,
    OnchainConfirmationSpeed::Medium,
    OnchainConfirmationSpeed::Fast,
];

fn quote_with_speeds(slow: u64, medium: u64, fast: u64) -> SendOnchainFeeQuote {
    let speed = |total: u64| SendOnchainSpeedFeeQuote {
        user_fee_sat: total,
        l1_broadcast_fee_sat: 0,
    };
    SendOnchainFeeQuote {
        id: "test".to_string(),
        expires_at: 0,
        speed_slow: speed(slow),
        speed_medium: speed(medium),
        speed_fast: speed(fast),
        is_estimate: false,
    }
}

#[test_all]
fn test_fee_for_speed_slow() {
    let quote = quote_with_speeds(100, 200, 300);
    assert_eq!(fee_for_speed(&quote, &OnchainConfirmationSpeed::Slow), 100);
}

#[test_all]
fn test_fee_for_speed_medium() {
    let quote = quote_with_speeds(100, 200, 300);
    assert_eq!(
        fee_for_speed(&quote, &OnchainConfirmationSpeed::Medium),
        200
    );
}

#[test_all]
fn test_fee_for_speed_fast() {
    let quote = quote_with_speeds(100, 200, 300);
    assert_eq!(fee_for_speed(&quote, &OnchainConfirmationSpeed::Fast), 300);
}

// ============ quote_is_valid ============

#[test_all]
fn test_quote_is_valid_outside_the_buffer() {
    assert!(quote_is_valid(1000, 900, FEE_QUOTE_EXPIRY_BUFFER_SECS));
}

#[test_all]
fn test_quote_is_valid_inside_the_buffer() {
    // Not yet expired, but dies mid-withdrawal.
    assert!(!quote_is_valid(1000, 990, FEE_QUOTE_EXPIRY_BUFFER_SECS));
}

#[test_all]
fn test_quote_is_valid_boundary() {
    // Exactly `buffer` of headroom is not enough (the check is `>`).
    let now = 1000 - FEE_QUOTE_EXPIRY_BUFFER_SECS;
    assert!(!quote_is_valid(1000, now, FEE_QUOTE_EXPIRY_BUFFER_SECS));
    assert!(quote_is_valid(1000, now - 1, FEE_QUOTE_EXPIRY_BUFFER_SECS));
}

#[test_all]
fn test_quote_is_valid_expired() {
    assert!(!quote_is_valid(1000, 1001, FEE_QUOTE_EXPIRY_BUFFER_SECS));
}

#[test_all]
fn test_quote_is_valid_unset_expiry() {
    // An unset expiry reads as long dead, so the quote is refetched.
    assert!(!quote_is_valid(0, 1000, FEE_QUOTE_EXPIRY_BUFFER_SECS));
}

#[test_all]
fn test_quote_is_valid_saturates() {
    assert!(!quote_is_valid(u64::MAX, u64::MAX, 1));
}

// ============ affordable_speed ============

// Tiers sit one step (240 sats) apart, as the provider prices them.
fn ladder(network_rate: u64) -> SendOnchainFeeQuote {
    let fee = |premium: u64| {
        network_rate
            .saturating_add(premium)
            .saturating_mul(240)
            .saturating_add(750)
    };
    quote_with_speeds(fee(1), fee(2), fee(3))
}

#[test_all]
fn test_affordable_speed_keeps_the_chosen_one_when_the_fee_holds() {
    let refreshed = ladder(3);
    for speed in &SPEEDS {
        let budget = fee_for_speed(&refreshed, speed);
        let chosen = affordable_speed(&refreshed, speed, budget).unwrap();
        assert_eq!(fee_for_speed(&refreshed, &chosen), budget);
    }
}

#[test_all]
fn test_affordable_speed_keeps_the_chosen_one_when_the_fee_falls() {
    // A cheaper refreshed quote is spent as-is, not rounded up to the budget.
    let prepared = ladder(3);
    let refreshed = ladder(1);
    let budget = fee_for_speed(&prepared, &OnchainConfirmationSpeed::Slow);
    let chosen = affordable_speed(&refreshed, &OnchainConfirmationSpeed::Slow, budget).unwrap();
    assert_eq!(
        fee_for_speed(&refreshed, &chosen),
        fee_for_speed(&refreshed, &OnchainConfirmationSpeed::Slow)
    );
}

#[test_all]
fn test_affordable_speed_steps_down_rather_than_exceed_the_budget() {
    // The rate rose a step, so the budget now buys the tier below. The sats
    // per vbyte are the same as the caller paid for: only the label moves.
    let prepared = ladder(3);
    let refreshed = ladder(4);

    let budget = fee_for_speed(&prepared, &OnchainConfirmationSpeed::Fast);
    let chosen = affordable_speed(&refreshed, &OnchainConfirmationSpeed::Fast, budget).unwrap();
    assert!(matches!(chosen, OnchainConfirmationSpeed::Medium));
    assert_eq!(fee_for_speed(&refreshed, &chosen), budget);

    let budget = fee_for_speed(&prepared, &OnchainConfirmationSpeed::Medium);
    let chosen = affordable_speed(&refreshed, &OnchainConfirmationSpeed::Medium, budget).unwrap();
    assert!(matches!(chosen, OnchainConfirmationSpeed::Slow));
    assert_eq!(fee_for_speed(&refreshed, &chosen), budget);
}

#[test_all]
fn test_affordable_speed_never_steps_up() {
    // A generous budget does not buy a faster confirmation than was asked for.
    let refreshed = ladder(3);
    let budget = fee_for_speed(&refreshed, &OnchainConfirmationSpeed::Fast);
    let chosen = affordable_speed(&refreshed, &OnchainConfirmationSpeed::Slow, budget).unwrap();
    assert!(matches!(chosen, OnchainConfirmationSpeed::Slow));
}

#[test_all]
fn test_affordable_speed_fails_when_the_slowest_is_out_of_reach() {
    // Slow has nothing below it, so a rise leaves no tier within budget.
    let prepared = ladder(3);
    let refreshed = ladder(4);
    let budget = fee_for_speed(&prepared, &OnchainConfirmationSpeed::Slow);

    let Err(SdkError::InvalidInput(msg)) =
        affordable_speed(&refreshed, &OnchainConfirmationSpeed::Slow, budget)
    else {
        panic!("Expected InvalidInput when no speed fits the budget");
    };
    assert!(
        msg.contains("re-prepare"),
        "Error should tell the caller to re-prepare: {msg}"
    );
}

// ---- Budgets that do not land on a provider tier ----
//
// A budget from a real quote equals a tier. One from prepare's estimate
// clears it by a whole step plus part of another, the estimate being priced
// at a different vbyte size. Fees move in whole steps, so only the whole
// steps in that margin change which tier is affordable. The partial step is
// what makes a step down land under the budget rather than on it.

/// The gap between the provider's tiers, and the amount a 1 sat/vB move
/// shifts every tier by.
const TIER_STEP_SAT: u64 = 240;
/// The shape an estimated budget has: one whole step of tolerance, plus a
/// partial one.
const ESTIMATED_MARGIN_SAT: u64 = TIER_STEP_SAT + 50;

fn estimated_budget(network_rate: u64, speed: &OnchainConfirmationSpeed, margin_sat: u64) -> u64 {
    fee_for_speed(&ladder(network_rate), speed).saturating_add(margin_sat)
}

fn speed_index(speed: &OnchainConfirmationSpeed) -> usize {
    match speed {
        OnchainConfirmationSpeed::Slow => 0,
        OnchainConfirmationSpeed::Medium => 1,
        OnchainConfirmationSpeed::Fast => 2,
    }
}

#[test_all]
fn test_affordable_speed_steps_down_against_an_estimated_budget() {
    // Two steps outrun the margin. The tier below fits, and fits with room
    // to spare, since the budget does not sit on a tier boundary.
    let budget = estimated_budget(3, &OnchainConfirmationSpeed::Fast, ESTIMATED_MARGIN_SAT);
    let refreshed = ladder(5);
    let chosen = affordable_speed(&refreshed, &OnchainConfirmationSpeed::Fast, budget).unwrap();

    assert!(matches!(chosen, OnchainConfirmationSpeed::Medium));
    assert!(
        fee_for_speed(&refreshed, &chosen) < budget,
        "a budget between tiers leaves the tier below strictly cheaper than it"
    );
}

#[test_all]
fn test_affordable_speed_never_exceeds_an_estimated_budget() {
    // The guarantee the caller is given: whatever comes back is within the
    // fee prepare showed, and never faster than what they picked. It holds
    // for any budget, so the margins span the whole band prepare is allowed
    // to hand over rather than the values it derives at these rates.
    let margins = [TIER_STEP_SAT, ESTIMATED_MARGIN_SAT, TIER_STEP_SAT * 2];
    let (mut stepped_down, mut failed) = (0u32, 0u32);

    for network_rate in 1..=10 {
        for selected in &SPEEDS {
            for margin_sat in margins {
                let budget = estimated_budget(network_rate, selected, margin_sat);
                for rise in 0..=5 {
                    let refreshed = ladder(network_rate.saturating_add(rise));
                    let Ok(chosen) = affordable_speed(&refreshed, selected, budget) else {
                        failed = failed.saturating_add(1);
                        continue;
                    };
                    if speed_index(&chosen) < speed_index(selected) {
                        stepped_down = stepped_down.saturating_add(1);
                    }
                    assert!(
                        fee_for_speed(&refreshed, &chosen) <= budget,
                        "at {network_rate} sat/vB with a {rise} step rise and a \
                         {margin_sat} sat margin, {chosen:?} costs more than the \
                         {budget} sat budget"
                    );
                    assert!(
                        speed_index(&chosen) <= speed_index(selected),
                        "at {network_rate} sat/vB with a {rise} step rise and a \
                         {margin_sat} sat margin, {chosen:?} is faster than the \
                         {selected:?} asked for"
                    );
                }
            }
        }
    }
    // Without these the sweep would still pass if every case errored.
    assert!(stepped_down > 0, "the sweep never exercised a step down");
    assert!(failed > 0, "the sweep never exercised an unaffordable rise");
}
