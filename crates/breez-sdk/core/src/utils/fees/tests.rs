use super::{
    bolt11_conversion_floor, bolt11_conversion_min_amount_out, bolt11_deducts_fees,
    bolt11_fee_from_held_sats, bolt11_fees_included_total, bolt11_route_fee,
    check_bolt11_amount_covers_fee, check_conversion_covers_bolt11, check_lnurl_fee_not_increased,
    check_lnurl_sendable_range, conversion_fee_for_delivered, conversion_min_amount_out,
    ensure_sats_cover_fee, fee_overpayment, fees_included_amount_to_send,
    fees_included_receiver_amount, lnurl_fees_included_invoice_amount, lnurl_receiver_amount_sats,
    slippage_margin_sats,
};
use crate::{FeePolicy, error::SdkError};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_ensure_sats_cover_fee() {
    assert!(ensure_sats_cover_fee(500, 500).is_ok());
    assert!(ensure_sats_cover_fee(501, 500).is_ok());
    assert!(ensure_sats_cover_fee(0, 0).is_ok());
    assert!(matches!(
        ensure_sats_cover_fee(499, 500),
        Err(SdkError::InsufficientFunds {
            token_identifier: None
        })
    ));
    assert!(ensure_sats_cover_fee(0, 500).is_err());
}

#[test_all]
fn test_fee_overpayment_fee_decreased() {
    // Fee dropped from 100 → 60: overpayment is the 40 sat difference,
    // within the cap of current_fee.max(1) = 60.
    assert_eq!(fee_overpayment(100, 60, 0).unwrap(), 40);
}

#[test_all]
fn test_fee_overpayment_fee_unchanged() {
    assert_eq!(fee_overpayment(100, 100, 0).unwrap(), 0);
}

#[test_all]
fn test_fee_overpayment_fee_increased_fails() {
    let result = fee_overpayment(100, 101, 0);
    assert!(
        matches!(result, Err(SdkError::FeesChanged { .. })),
        "Should fail when fee increased"
    );
}

#[test_all]
fn test_fee_overpayment_exceeds_cap_fails() {
    // current_fee = 1 → cap = max(1, 1) = 1, but overpayment = 100 - 1 = 99 > 1.
    let result = fee_overpayment(100, 1, 0);
    assert!(result.is_err(), "Should fail when overpayment exceeds cap");
    if let Err(SdkError::Generic(msg)) = result {
        assert!(
            msg.contains("exceeds allowed maximum"),
            "Error should mention the cap"
        );
    } else {
        panic!("Expected Generic error");
    }
}

#[test_all]
fn test_fee_overpayment_at_cap_succeeds() {
    // current_fee = 50 → cap = 50, overpayment = 100 - 50 = 50 == cap → allowed.
    assert_eq!(fee_overpayment(100, 50, 0).unwrap(), 50);
}

#[test_all]
fn test_fee_overpayment_zero_current_fee_min_cap() {
    // current_fee = 0 → cap = max(0, 1) = 1. stored_fee = 1 → overpayment 1 == cap.
    assert_eq!(fee_overpayment(1, 0, 0).unwrap(), 1);
    // stored_fee = 2, current = 0 → overpayment 2 > cap 1 → fails.
    assert!(fee_overpayment(2, 0, 0).is_err());
}

#[test_all]
fn test_fee_overpayment_allowance_raises_cap() {
    // current_fee = 1 → cap = max(1, 1) + 1 = 2.
    assert_eq!(fee_overpayment(3, 1, 1).unwrap(), 2);
    assert!(fee_overpayment(4, 1, 1).is_err());
    assert_eq!(
        fee_overpayment(u64::MAX, 1, u64::MAX).unwrap(),
        u64::MAX - 1
    );
}

#[test_all]
fn test_conversion_fee_for_delivered() {
    assert_eq!(conversion_fee_for_delivered(1_995, 995_000, 995_000), 1_995);
    assert_eq!(conversion_fee_for_delivered(1_995, 995_000, 990_000), 1_995);
    // 1,995 * 1,000,000 / 995,000 = 2,005.03, rounded up.
    assert_eq!(
        conversion_fee_for_delivered(1_995, 995_000, 1_000_000),
        2_006
    );
    assert_eq!(conversion_fee_for_delivered(0, 995_000, 1_000_000), 0);
    assert_eq!(conversion_fee_for_delivered(1, 0, 1_000), 1);
    assert_eq!(conversion_fee_for_delivered(u64::MAX, 1, 2), u64::MAX);
}

/// A conversion that delivers more than the slippage floor prepare quoted
/// on re-quotes a higher fee for the larger receiver amount. The fee scaled
/// to the delivered sats still covers it, where the prepared fee did not.
#[allow(clippy::arithmetic_side_effects)]
#[test_all]
fn test_conversion_fee_for_delivered_covers_the_requote() {
    // A 5 sat base fee plus 0.2%, rounded up.
    let fee = |amount: u64| 5 + amount.div_ceil(500);
    let floor = 995_000;
    let delivered = 1_000_000;
    let prepared_fee = fee(floor);

    let receiver = fees_included_receiver_amount(delivered, prepared_fee).unwrap();
    assert!(fee_overpayment(prepared_fee, fee(receiver), 0).is_err());

    let accepted_fee = conversion_fee_for_delivered(prepared_fee, floor, delivered);
    let receiver = fees_included_receiver_amount(delivered, accepted_fee).unwrap();
    let overpayment =
        fee_overpayment(accepted_fee, fee(receiver), accepted_fee - prepared_fee).unwrap();
    let amount_to_send = fees_included_amount_to_send(
        receiver,
        accepted_fee,
        overpayment,
        fee(receiver + overpayment),
    );
    assert!(amount_to_send + fee(amount_to_send) <= delivered);
}

/// Scaling a 2 sat fee to the delivered sats rounds it up to 3, which the
/// cap alone counts as overpayment. The allowance accepts the scale-up.
#[allow(clippy::arithmetic_side_effects)]
#[test_all]
fn test_conversion_fee_for_delivered_small_fee() {
    // 0.1% with no base fee, rounded up.
    let fee = |amount: u64| amount.div_ceil(1_000);
    let floor = 1_001;
    let delivered = 1_002;
    let prepared_fee = fee(floor);
    assert_eq!(prepared_fee, 2);

    let accepted_fee = conversion_fee_for_delivered(prepared_fee, floor, delivered);
    assert_eq!(accepted_fee, 3);
    let receiver = fees_included_receiver_amount(delivered, accepted_fee).unwrap();
    let overpayment =
        fee_overpayment(accepted_fee, fee(receiver), accepted_fee - prepared_fee).unwrap();
    let amount_to_send = fees_included_amount_to_send(
        receiver,
        accepted_fee,
        overpayment,
        fee(receiver + overpayment),
    );
    assert!(amount_to_send + fee(amount_to_send) <= delivered);
}

#[test_all]
fn test_bolt11_fees_included_total() {
    let invoice_msat = Some(993_005_000);
    assert_eq!(
        bolt11_fees_included_total(1_000_000, 995_000, invoice_msat),
        995_000
    );
    assert_eq!(
        bolt11_fees_included_total(990_000, 995_000, invoice_msat),
        990_000
    );
    assert_eq!(
        bolt11_fees_included_total(1_000_000, 995_000, None),
        1_000_000
    );
}

/// An LNURL payment in tokens holds an invoice for the slippage floor less
/// the fee. A conversion that delivers more still pays that invoice, at no
/// more than the prepared fee, and the rest of its sats stay in the wallet.
#[allow(clippy::arithmetic_side_effects)]
#[test_all]
fn test_fixed_invoice_after_conversion_pays_the_invoice() {
    // A 5 sat base fee plus 0.2%, rounded up.
    let fee = |amount: u64| 5 + amount.div_ceil(500);
    let floor = 995_000;
    let delivered = 1_000_000;
    let prepared_fee = fee(floor);
    let invoice_amount = lnurl_fees_included_invoice_amount(floor, prepared_fee, 1).unwrap();

    let total = bolt11_fees_included_total(delivered, floor, Some(invoice_amount * 1_000));
    let accepted_fee = conversion_fee_for_delivered(prepared_fee, floor, total);
    assert_eq!(accepted_fee, prepared_fee);
    let receiver = fees_included_receiver_amount(total, accepted_fee).unwrap();
    assert_eq!(receiver, invoice_amount);

    let overpayment = fee_overpayment(accepted_fee, fee(receiver), 0).unwrap();
    let amount_to_send = fees_included_amount_to_send(
        receiver,
        accepted_fee,
        overpayment,
        fee(receiver + overpayment),
    );
    assert!(fee(amount_to_send) <= prepared_fee);
    assert!(amount_to_send + fee(amount_to_send) <= floor);
}

use FeePolicy::{FeesExcluded, FeesIncluded};

/// Asserts `result` is `Ok` with the wanted value, or an error whose full
/// text, variant prefix included, is the wanted string.
fn assert_outcome<T: std::fmt::Debug + PartialEq>(
    case: &str,
    result: Result<T, SdkError>,
    expected: Result<T, &str>,
) {
    match (result, expected) {
        (Ok(got), Ok(want)) => assert_eq!(got, want, "{case}"),
        (Err(err), Err(want)) => assert_eq!(err.to_string(), want, "{case}"),
        (got, want) => panic!("{case}: got {got:?}, want {want:?}"),
    }
}

#[test_all]
fn test_bolt11_route_fee_table() {
    // (case, prefer_spark, spark_transfer_fee_sats, lightning_fee_sats, expected)
    let cases = [
        (
            "spark preferred and available",
            true,
            Some(0),
            50,
            (true, 0),
        ),
        (
            "spark preferred with a nonzero spark fee",
            true,
            Some(3),
            50,
            (true, 3),
        ),
        (
            "spark preferred but unavailable",
            true,
            None,
            50,
            (false, 50),
        ),
        (
            "spark available but not preferred",
            false,
            Some(0),
            50,
            (false, 50),
        ),
        ("lightning only", false, None, 50, (false, 50)),
        ("zero lightning fee", false, None, 0, (false, 0)),
    ];
    for (case, prefer_spark, spark_fee, lightning_fee, expected) in cases {
        assert_eq!(
            bolt11_route_fee(prefer_spark, spark_fee, lightning_fee),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_bolt11_fee_from_held_sats_table() {
    // (case, fee_policy, prefer_spark, spark_transfer_fee_sats, expected) for a 50 sat
    // Lightning fee. A `None` route is prepare's, before send picks one.
    let cases = [
        (
            "prepare, spark address",
            FeesExcluded,
            None,
            Some(0),
            Some(0),
        ),
        (
            "prepare, spark fee above lightning",
            FeesExcluded,
            None,
            Some(80),
            Some(50),
        ),
        (
            "prepare, no spark address",
            FeesExcluded,
            None,
            None,
            Some(50),
        ),
        (
            "send spark, spark address",
            FeesExcluded,
            Some(true),
            Some(0),
            Some(0),
        ),
        (
            "send spark, no spark address",
            FeesExcluded,
            Some(true),
            None,
            Some(50),
        ),
        (
            "send lightning, spark address",
            FeesExcluded,
            Some(false),
            Some(0),
            Some(50),
        ),
        (
            "send lightning, no spark address",
            FeesExcluded,
            Some(false),
            None,
            Some(50),
        ),
        ("included, prepare", FeesIncluded, None, Some(0), None),
        (
            "included, send spark",
            FeesIncluded,
            Some(true),
            Some(0),
            None,
        ),
        (
            "included, send lightning",
            FeesIncluded,
            Some(false),
            None,
            None,
        ),
    ];
    for (case, fee_policy, prefer_spark, spark_fee, expected) in cases {
        assert_eq!(
            bolt11_fee_from_held_sats(fee_policy, prefer_spark, spark_fee, 50),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_conversion_min_amount_out_table() {
    // (case, deducts_fees, expected) for 10,000 sats and a 30 sat fee
    let cases = [
        ("fee taken out of the amount", true, 10_000),
        ("fee added to the amount", false, 10_030),
    ];
    for (case, deducts_fees, expected) in cases {
        assert_eq!(
            conversion_min_amount_out(10_000, 30, deducts_fees),
            expected,
            "{case}"
        );
    }
    assert_eq!(conversion_min_amount_out(u128::MAX, 30, false), u128::MAX);
}

#[test_all]
fn test_bolt11_conversion_floor_table() {
    // (case, invoice_amount_msat, fee_sats, held_sats, expected)
    let cases = [
        ("amountless", None, 20, 0, None),
        ("fixed amount", Some(9_970_000), 20, 0, Some(9_990)),
        ("spark route", Some(9_970_000), 0, 0, Some(9_970)),
        ("send-all", Some(9_970_000), 20, 500, Some(9_490)),
        ("msat rounds up", Some(9_970_001), 20, 0, Some(9_991)),
        ("held sats cover it", Some(100_000), 0, 500, Some(0)),
    ];
    for (case, invoice_msat, fee, held, expected) in cases {
        assert_eq!(
            bolt11_conversion_floor(invoice_msat, fee, held),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_bolt11_conversion_min_amount_out_table() {
    // (case, fee_policy, invoice_amount_msat, expected) for 10,000 sats and a 30 sat fee
    let cases = [
        ("included, amountless", FeesIncluded, None, 10_000),
        (
            "included, fixed amount",
            FeesIncluded,
            Some(10_000_000),
            10_030,
        ),
        ("excluded, amountless", FeesExcluded, None, 10_030),
        (
            "excluded, fixed amount",
            FeesExcluded,
            Some(10_000_000),
            10_030,
        ),
    ];
    for (case, fee_policy, invoice_msat, expected) in cases {
        assert_eq!(
            bolt11_conversion_min_amount_out(10_000, 30, fee_policy, invoice_msat),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_bolt11_deducts_fees_table() {
    // (case, fee_policy, invoice_amount_msat, has_amount_override, expected)
    let cases = [
        ("included, amountless", FeesIncluded, None, false, true),
        (
            "included, amountless, override",
            FeesIncluded,
            None,
            true,
            true,
        ),
        (
            "included, fixed amount",
            FeesIncluded,
            Some(1_000),
            false,
            false,
        ),
        (
            "included, fixed amount, override",
            FeesIncluded,
            Some(1_000),
            true,
            true,
        ),
        ("excluded, amountless", FeesExcluded, None, false, false),
        (
            "excluded, amountless, override",
            FeesExcluded,
            None,
            true,
            false,
        ),
        (
            "excluded, fixed amount",
            FeesExcluded,
            Some(1_000),
            false,
            false,
        ),
        (
            "excluded, fixed amount, override",
            FeesExcluded,
            Some(1_000),
            true,
            false,
        ),
    ];
    for (case, fee_policy, invoice_msat, has_override, expected) in cases {
        assert_eq!(
            bolt11_deducts_fees(fee_policy, invoice_msat, has_override),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_fees_included_amount_to_send_table() {
    // (case, receiver_amount, stored_fee, overpayment, overpaid_fee, expected)
    // A 0.25% fee rounded up: 10,026 sats prepared with a 26 sat fee leave
    // 10,000 for the receiver, whose fee is 25, but 10,001 costs 26 again.
    let cases = [
        ("overpaid fee unchanged", 10_000, 26, 1, 25, 10_001),
        ("overpaid fee over the total", 10_000, 26, 1, 26, 10_000),
        ("overpaid fee lands on the total", 10_000, 30, 5, 25, 10_005),
        ("no overpayment", 10_000, 26, 0, 26, 10_000),
        ("saturates", u64::MAX, 2, 1, 1, u64::MAX),
    ];
    for (case, receiver, stored, overpayment, overpaid_fee, expected) in cases {
        assert_eq!(
            fees_included_amount_to_send(receiver, stored, overpayment, overpaid_fee),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_fees_included_receiver_amount_table() {
    const TOO_SMALL: &str = "Invalid input: Amount too small to cover fees";
    // (case, total_sats, fee_sats, expected)
    let cases = [
        ("fee leaves the rest", 1_000, 10, Ok(990)),
        ("fee leaves one sat", 11, 10, Ok(1)),
        ("zero fee", 1_000, 0, Ok(1_000)),
        ("fee equals total", 10, 10, Err(TOO_SMALL)),
        ("fee exceeds total", 5, 10, Err(TOO_SMALL)),
        ("zero total", 0, 0, Err(TOO_SMALL)),
        ("max total", u64::MAX, 1, Ok(u64::MAX - 1)),
    ];
    for (case, total, fee, expected) in cases {
        assert_outcome(case, fees_included_receiver_amount(total, fee), expected);
    }
}

#[test_all]
fn test_check_bolt11_amount_covers_fee_table() {
    const TOO_SMALL: &str = "Invalid input: Amount too small to cover fees";
    // (case, fee_policy, invoice_amount_msat, amount_sats, lightning_fee_sats, expected)
    let cases = [
        (
            "included, amountless, above fee",
            FeesIncluded,
            None,
            11,
            10,
            Ok(()),
        ),
        (
            "included, amountless, equals fee",
            FeesIncluded,
            None,
            10,
            10,
            Err(TOO_SMALL),
        ),
        (
            "included, amountless, below fee",
            FeesIncluded,
            None,
            9,
            10,
            Err(TOO_SMALL),
        ),
        (
            "included, amountless, zero both",
            FeesIncluded,
            None,
            0,
            0,
            Err(TOO_SMALL),
        ),
        (
            "included, amountless, zero fee",
            FeesIncluded,
            None,
            1,
            0,
            Ok(()),
        ),
        (
            "included, fixed amount, below fee",
            FeesIncluded,
            Some(5_000),
            5,
            10,
            Ok(()),
        ),
        (
            "excluded, amountless, below fee",
            FeesExcluded,
            None,
            5,
            10,
            Ok(()),
        ),
        (
            "excluded, fixed amount, below fee",
            FeesExcluded,
            Some(5_000),
            5,
            10,
            Ok(()),
        ),
    ];
    for (case, fee_policy, invoice_msat, amount, fee, expected) in cases {
        assert_outcome(
            case,
            check_bolt11_amount_covers_fee(fee_policy, invoice_msat, amount, fee),
            expected,
        );
    }
}

#[test_all]
fn test_check_conversion_covers_bolt11_table() {
    const TOO_SMALL: &str =
        "Invalid input: Token conversion amount too small to cover invoice amount and fees";
    // (case, converted_sats, invoice_amount_sats, lightning_fee_sats, expected)
    let cases = [
        (
            "fixed, covers amount and fee exactly",
            1_010,
            Some(1_000),
            10,
            Ok(()),
        ),
        ("fixed, covers with room", 2_000, Some(1_000), 10, Ok(())),
        (
            "fixed, one sat short",
            1_009,
            Some(1_000),
            10,
            Err(TOO_SMALL),
        ),
        (
            "fixed, covers amount but not fee",
            1_000,
            Some(1_000),
            10,
            Err(TOO_SMALL),
        ),
        ("fixed, zero fee, exact", 1_000, Some(1_000), 0, Ok(())),
        (
            "fixed, fee sum saturates",
            u64::MAX,
            Some(u64::MAX),
            1,
            Ok(()),
        ),
        ("amountless, above fee", 11, None, 10, Ok(())),
        ("amountless, equals fee", 10, None, 10, Err(TOO_SMALL)),
        ("amountless, below fee", 9, None, 10, Err(TOO_SMALL)),
        ("amountless, zero both", 0, None, 0, Err(TOO_SMALL)),
    ];
    for (case, converted, invoice_sats, fee, expected) in cases {
        assert_outcome(
            case,
            check_conversion_covers_bolt11(converted, invoice_sats, fee),
            expected,
        );
    }
}

#[test_all]
fn test_check_lnurl_sendable_range_table() {
    // (case, amount_sats, min_sendable_msat, max_sendable_msat, expected)
    let cases = [
        ("within range", 500, 1_000, 1_000_000, Ok(1)),
        ("at minimum", 1, 1_000, 1_000_000, Ok(1)),
        ("at maximum", 1_000, 1_000, 1_000_000, Ok(1)),
        (
            "zero amount",
            0,
            0,
            1_000_000,
            Err("Invalid input: Amount must be greater than 0"),
        ),
        (
            "below minimum",
            9,
            10_000,
            1_000_000,
            Err("Invalid input: Amount (9 sats) is below LNURL minimum (10 sats)"),
        ),
        (
            "above maximum",
            1_001,
            1_000,
            1_000_000,
            Err("Invalid input: Amount (1001 sats) exceeds LNURL maximum (1000 sats)"),
        ),
        // A sub-sat minimum rounds up, so 1_001 msat needs 2 sats.
        (
            "minimum rounds up",
            1,
            1_001,
            1_000_000,
            Err("Invalid input: Amount (1 sats) is below LNURL minimum (2 sats)"),
        ),
        ("minimum rounds up, met", 2, 1_001, 1_000_000, Ok(2)),
        // A sub-sat maximum rounds down, so 1_999 msat allows 1 sat.
        (
            "maximum rounds down",
            2,
            1_000,
            1_999,
            Err("Invalid input: Amount (2 sats) exceeds LNURL maximum (1 sats)"),
        ),
        ("maximum rounds down, met", 1, 1_000, 1_999, Ok(1)),
    ];
    for (case, amount, min_msat, max_msat, expected) in cases {
        assert_outcome(
            case,
            check_lnurl_sendable_range(amount, min_msat, max_msat),
            expected,
        );
    }
}

#[test_all]
fn test_lnurl_fees_included_invoice_amount_table() {
    // (case, amount_sats, estimated_fee_sats, min_sendable_sats, expected)
    let cases = [
        ("fee leaves room", 1_000, 10, 1, Ok(990)),
        ("lands on minimum", 1_000, 10, 990, Ok(990)),
        ("zero fee", 1_000, 0, 1, Ok(1_000)),
        (
            "one below minimum",
            1_000,
            11,
            990,
            Err("Invalid input: Amount after fees (989 sats) is below LNURL minimum (990 sats)"),
        ),
        (
            "fee exceeds amount",
            10,
            20,
            1,
            Err("Invalid input: Amount after fees (0 sats) is below LNURL minimum (1 sats)"),
        ),
        // A zero minimum lets a fee that takes the whole amount through.
        ("fee takes it all, zero minimum", 10, 10, 0, Ok(0)),
    ];
    for (case, amount, fee, min_sats, expected) in cases {
        assert_outcome(
            case,
            lnurl_fees_included_invoice_amount(amount, fee, min_sats),
            expected,
        );
    }
}

#[test_all]
fn test_check_lnurl_fee_not_increased_table() {
    const INCREASED: &str = "Error: Fee increased between queries. Please retry.";
    // (case, estimated_fee_sats, invoice_fee_sats, expected)
    let cases = [
        ("unchanged", 10, 10, Ok(())),
        ("decreased", 10, 9, Ok(())),
        ("decreased to zero", 10, 0, Ok(())),
        ("both zero", 0, 0, Ok(())),
        ("increased by one", 10, 11, Err(INCREASED)),
        ("increased from zero", 0, 1, Err(INCREASED)),
    ];
    for (case, estimated, invoice_fee, expected) in cases {
        assert_outcome(
            case,
            check_lnurl_fee_not_increased(estimated, invoice_fee),
            expected,
        );
    }
}

#[test_all]
fn test_lnurl_receiver_amount_sats_table() {
    // (case, fee_policy, invoice_amount_msat, prepared_amount_sats, expected)
    let cases = [
        (
            "included, whole sats",
            FeesIncluded,
            Some(990_000),
            1_000,
            Ok(990),
        ),
        (
            "included, sub-sat rounds down",
            FeesIncluded,
            Some(990_999),
            1_000,
            Ok(990),
        ),
        (
            "included, below one sat",
            FeesIncluded,
            Some(999),
            1_000,
            Ok(0),
        ),
        (
            "included, missing amount",
            FeesIncluded,
            None,
            1_000,
            Err("Error: Missing invoice amount"),
        ),
        (
            "excluded, uses prepared",
            FeesExcluded,
            Some(990_000),
            1_000,
            Ok(1_000),
        ),
        ("excluded, amountless", FeesExcluded, None, 1_000, Ok(1_000)),
    ];
    for (case, fee_policy, invoice_msat, prepared, expected) in cases {
        assert_outcome(
            case,
            lnurl_receiver_amount_sats(fee_policy, invoice_msat, prepared),
            expected,
        );
    }
}

#[test_all]
fn the_slippage_margin_rounds_up() {
    assert_eq!(slippage_margin_sats(100_000, 10), 100);
    assert_eq!(slippage_margin_sats(100_001, 10), 101);
    assert_eq!(slippage_margin_sats(100_000, 0), 0);
    assert_eq!(slippage_margin_sats(u128::MAX, 10_000), u64::MAX);
}
