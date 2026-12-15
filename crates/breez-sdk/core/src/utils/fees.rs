use crate::{FeePolicy, error::SdkError};
use utils::amount::{msat_to_sat_ceil, msat_to_sat_floor};

/// Pure kernel for the `FeesIncluded` fee reconciliation shared by the Bolt11
/// and LNURL-pay send paths.
///
/// Given the fee stored at prepare time and the fee re-estimated at send time,
/// returns the allowed overpayment (`stored - current`). Fails if the fee
/// increased since prepare, or if the overpayment exceeds the cap of
/// `current_fee.max(1)` (allow up to 100% of the actual fee, minimum 1 sat).
pub(crate) fn fee_overpayment(stored_fee: u64, current_fee: u64) -> Result<u64, SdkError> {
    if current_fee > stored_fee {
        return Err(SdkError::Generic(
            "Fee increased since prepare. Please retry.".to_string(),
        ));
    }

    let overpayment = stored_fee.saturating_sub(current_fee);
    let max_allowed_overpayment = current_fee.max(1);
    if overpayment > max_allowed_overpayment {
        return Err(SdkError::Generic(format!(
            "Fee overpayment ({overpayment} sats) exceeds allowed maximum ({max_allowed_overpayment} sats)"
        )));
    }

    Ok(overpayment)
}

/// What a `FeesIncluded` send pays the receiver once the fee is re-estimated:
/// the receiver amount plus the fee the prepare reserved and no longer needs,
/// so the send still spends the whole prepared amount.
pub(crate) fn receiver_amount_with_overpayment(
    receiver_amount: u64,
    stored_fee: u64,
    current_fee: u64,
) -> Result<u64, SdkError> {
    let overpayment = fee_overpayment(stored_fee, current_fee)?;
    Ok(receiver_amount.saturating_add(overpayment))
}

/// Fits a raised `FeesIncluded` amount to what the prepare reserved: when
/// the fee for `raised` is above the fee for `receiver_amount`, the amount
/// gives up the difference, so amount plus fee stays within
/// `receiver_amount + stored_fee`. Never goes below `receiver_amount`.
pub(crate) fn fit_raised_amount(
    receiver_amount: u64,
    stored_fee: u64,
    raised: u64,
    raised_fee: u64,
) -> u64 {
    let budget = receiver_amount.saturating_add(stored_fee);
    if raised.saturating_add(raised_fee) <= budget {
        return raised;
    }
    receiver_amount.saturating_add(stored_fee.saturating_sub(raised_fee))
}

/// The amount and fee a client-signed Lightning package shows, given what its
/// leaves spend. Under `FeesIncluded` they add up to the leaves, and a
/// fixed-amount invoice keeps its amount: what is sent above it goes to the
/// SSP as fee, not to the receiver.
pub(crate) fn lightning_package_amounts(
    fee_policy: FeePolicy,
    fixed_amount_invoice: bool,
    receiver_sat: u64,
    send_sat: u64,
    spent_sat: u64,
    lightning_fee_sats: u64,
) -> (u64, u64) {
    if fee_policy != FeePolicy::FeesIncluded {
        return (send_sat, lightning_fee_sats);
    }
    let amount = if fixed_amount_invoice {
        receiver_sat
    } else {
        send_sat
    };
    (amount, spent_sat.saturating_sub(amount))
}

/// The amount a Lightning send records as delivered. A fixed-amount invoice
/// delivers its amount whatever is sent above it.
pub(crate) fn lightning_displayed_amount(
    fixed_amount_invoice: bool,
    amount_sat: u64,
    amount_to_send: u64,
) -> u64 {
    if fixed_amount_invoice {
        amount_sat
    } else {
        amount_to_send
    }
}

/// The fee a Bolt11 send pays: the Spark transfer fee when Spark is preferred
/// and the invoice carries a Spark address, otherwise the Lightning fee.
/// Returns whether the Spark route is taken, and the fee.
pub(crate) fn bolt11_route_fee(
    prefer_spark: bool,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> (bool, u64) {
    match (prefer_spark, spark_transfer_fee_sats) {
        (true, Some(fee)) => (true, fee),
        _ => (false, lightning_fee_sats),
    }
}

/// Whether a Bolt11 send takes its fee out of the amount. `FeesIncluded` does
/// so on an amountless invoice, and on a fixed-amount invoice when the caller
/// overrides the amount to send the whole balance.
pub(crate) fn bolt11_deducts_fees(
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
    has_amount_override: bool,
) -> bool {
    fee_policy == FeePolicy::FeesIncluded && (invoice_amount_msat.is_none() || has_amount_override)
}

/// What the receiver gets under `FeesIncluded`: the total less the fee, which
/// must leave at least one sat.
pub(crate) fn fees_included_receiver_amount(
    total_sats: u64,
    fee_sats: u64,
) -> Result<u64, SdkError> {
    let receiver_amount = total_sats.saturating_sub(fee_sats);
    if receiver_amount == 0 {
        return Err(SdkError::InvalidInput(
            "Amount too small to cover fees".to_string(),
        ));
    }
    Ok(receiver_amount)
}

/// Prepare-time check for a sats-denominated Bolt11 payment: under
/// `FeesIncluded` on an amountless invoice, the amount must exceed the fee.
pub(crate) fn check_bolt11_amount_covers_fee(
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
    amount_sats: u64,
    lightning_fee_sats: u64,
) -> Result<(), SdkError> {
    if bolt11_deducts_fees(fee_policy, invoice_amount_msat, false) {
        fees_included_receiver_amount(amount_sats, lightning_fee_sats)?;
    }
    Ok(())
}

/// Prepare-time check for a token-denominated Bolt11 payment: the sats the
/// conversion yields must cover the invoice amount plus the fee, or exceed the
/// fee on an amountless invoice.
pub(crate) fn check_conversion_covers_bolt11(
    converted_sats: u64,
    invoice_amount_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> Result<(), SdkError> {
    let insufficient = match invoice_amount_sats {
        Some(invoice_sats) => converted_sats < invoice_sats.saturating_add(lightning_fee_sats),
        None => converted_sats <= lightning_fee_sats,
    };
    if insufficient {
        return Err(SdkError::InvalidInput(
            "Token conversion amount too small to cover invoice amount and fees".to_string(),
        ));
    }
    Ok(())
}

/// Checks a `FeesIncluded` LNURL pay amount against the service's sendable
/// range, given in millisats. Returns the minimum in whole sats, rounded up.
pub(crate) fn check_lnurl_sendable_range(
    amount_sats: u64,
    min_sendable_msat: u64,
    max_sendable_msat: u64,
) -> Result<u64, SdkError> {
    if amount_sats == 0 {
        return Err(SdkError::InvalidInput(
            "Amount must be greater than 0".to_string(),
        ));
    }

    let min_sendable_sats = msat_to_sat_ceil(min_sendable_msat);
    let max_sendable_sats = msat_to_sat_floor(max_sendable_msat);

    if amount_sats < min_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount ({amount_sats} sats) is below LNURL minimum ({min_sendable_sats} sats)"
        )));
    }

    if amount_sats > max_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount ({amount_sats} sats) exceeds LNURL maximum ({max_sendable_sats} sats)"
        )));
    }

    Ok(min_sendable_sats)
}

/// The invoice amount a `FeesIncluded` LNURL payment asks the service for:
/// the amount less the estimated fee, which must stay at or above the
/// service's minimum.
pub(crate) fn lnurl_fees_included_invoice_amount(
    amount_sats: u64,
    estimated_fee_sats: u64,
    min_sendable_sats: u64,
) -> Result<u64, SdkError> {
    let invoice_amount = amount_sats.saturating_sub(estimated_fee_sats);
    if invoice_amount < min_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount after fees ({invoice_amount} sats) is below LNURL minimum ({min_sendable_sats} sats)"
        )));
    }
    Ok(invoice_amount)
}

/// Checks the fee for the smaller `FeesIncluded` LNURL invoice against the
/// fee estimated for the full amount, which the prepare keeps. Fails when it
/// is higher, which the amount no longer covers, or lower by more than the
/// send accepts as overpayment, so a prepare that passes can also be sent.
pub(crate) fn check_lnurl_invoice_fee(
    estimated_fee_sats: u64,
    invoice_fee_sats: u64,
) -> Result<(), SdkError> {
    if invoice_fee_sats > estimated_fee_sats {
        return Err(SdkError::Generic(
            "Fee increased between queries. Please retry.".to_string(),
        ));
    }
    fee_overpayment(estimated_fee_sats, invoice_fee_sats)?;
    Ok(())
}

/// The amount a prepared LNURL payment delivers: the invoice amount in whole
/// sats, rounded down, under `FeesIncluded`, otherwise the prepared amount.
pub(crate) fn lnurl_receiver_amount_sats(
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
    prepared_amount_sats: u64,
) -> Result<u64, SdkError> {
    if fee_policy != FeePolicy::FeesIncluded {
        return Ok(prepared_amount_sats);
    }
    invoice_amount_msat
        .map(msat_to_sat_floor)
        .ok_or_else(|| SdkError::Generic("Missing invoice amount".to_string()))
}

#[cfg(test)]
mod tests {
    use super::{
        bolt11_deducts_fees, bolt11_route_fee, check_bolt11_amount_covers_fee,
        check_conversion_covers_bolt11, check_lnurl_invoice_fee, check_lnurl_sendable_range,
        fee_overpayment, fees_included_receiver_amount, fit_raised_amount,
        lightning_displayed_amount, lightning_package_amounts, lnurl_fees_included_invoice_amount,
        lnurl_receiver_amount_sats, receiver_amount_with_overpayment,
    };
    use crate::{FeePolicy, error::SdkError};
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    #[test_all]
    fn test_fee_overpayment_fee_decreased() {
        // Fee dropped from 100 → 60: overpayment is the 40 sat difference,
        // within the cap of current_fee.max(1) = 60.
        assert_eq!(fee_overpayment(100, 60).unwrap(), 40);
    }

    #[test_all]
    fn test_fee_overpayment_fee_unchanged() {
        assert_eq!(fee_overpayment(100, 100).unwrap(), 0);
    }

    #[test_all]
    fn test_fee_overpayment_fee_increased_fails() {
        let result = fee_overpayment(100, 101);
        assert!(result.is_err(), "Should fail when fee increased");
        if let Err(SdkError::Generic(msg)) = result {
            assert!(
                msg.contains("Fee increased since prepare"),
                "Error should mention fee increase"
            );
        } else {
            panic!("Expected Generic error");
        }
    }

    #[test_all]
    fn test_fee_overpayment_exceeds_cap_fails() {
        // current_fee = 1 → cap = max(1, 1) = 1, but overpayment = 100 - 1 = 99 > 1.
        let result = fee_overpayment(100, 1);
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
        assert_eq!(fee_overpayment(100, 50).unwrap(), 50);
    }

    #[test_all]
    fn test_fee_overpayment_zero_current_fee_min_cap() {
        // current_fee = 0 → cap = max(0, 1) = 1. stored_fee = 1 → overpayment 1 == cap.
        assert_eq!(fee_overpayment(1, 0).unwrap(), 1);
        // stored_fee = 2, current = 0 → overpayment 2 > cap 1 → fails.
        assert!(fee_overpayment(2, 0).is_err());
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
    fn test_fit_raised_amount_table() {
        // (case, receiver_amount, stored_fee, raised, raised_fee, expected)
        let cases = [
            ("raised fee unchanged", 9_980, 20, 9_988, 12, 9_988),
            // The whole balance is 10_041: 9_999 plus a 42 sat fee. The raise
            // to 10_000 costs 42 too, so it gives up the extra sat.
            ("raised fee one sat more", 9_999, 42, 10_000, 42, 9_999),
            ("raised fee two sats more", 9_980, 20, 9_988, 14, 9_986),
            (
                "raised fee above the stored fee",
                9_980,
                20,
                9_988,
                21,
                9_980,
            ),
            ("nothing raised", 9_980, 20, 9_980, 20, 9_980),
            ("saturates", u64::MAX, 2, u64::MAX, 1, u64::MAX),
        ];
        for (case, receiver, stored, raised, raised_fee, expected) in cases {
            assert_eq!(
                fit_raised_amount(receiver, stored, raised, raised_fee),
                expected,
                "{case}"
            );
        }
    }

    #[test_all]
    fn test_lightning_package_amounts_table() {
        // (case, fee_policy, fixed_amount_invoice, receiver_sat, send_sat, spent_sat,
        //  lightning_fee_sats, expected)
        let cases = [
            // Draining 10_000 with a 20 sat prepare fee and 12 at build: the
            // drop is paid to the receiver and the leaves cover all 10_000.
            (
                "included, amountless, fee dropped",
                FeesIncluded,
                false,
                9_980,
                9_988,
                10_000,
                20,
                (9_988, 12),
            ),
            (
                "included, amountless, fee unchanged",
                FeesIncluded,
                false,
                9_980,
                9_980,
                10_000,
                20,
                (9_980, 20),
            ),
            // An LNURL invoice for 9_980: the drop is sent but kept as fee.
            (
                "included, fixed amount, fee dropped",
                FeesIncluded,
                true,
                9_980,
                9_988,
                10_000,
                20,
                (9_980, 20),
            ),
            (
                "excluded, fixed amount",
                FeesExcluded,
                true,
                9_980,
                9_980,
                10_050,
                20,
                (9_980, 20),
            ),
            (
                "excluded, amountless",
                FeesExcluded,
                false,
                5_000,
                5_000,
                6_000,
                20,
                (5_000, 20),
            ),
        ];
        for (case, fee_policy, fixed, receiver, send, spent, fee, expected) in cases {
            let (amount, fee_sat) =
                lightning_package_amounts(fee_policy, fixed, receiver, send, spent, fee);
            assert_eq!((amount, fee_sat), expected, "{case}");
            if fee_policy == FeesIncluded {
                assert_eq!(
                    amount.saturating_add(fee_sat),
                    spent,
                    "{case}: the leaves add up"
                );
            }
        }
    }

    #[test_all]
    fn test_lightning_displayed_amount_table() {
        // (case, fixed_amount_invoice, amount_sat, amount_to_send, expected)
        let cases = [
            ("fixed amount, overpaid", true, 9_980, 9_988, 9_980),
            ("fixed amount, exact", true, 9_980, 9_980, 9_980),
            ("amountless, overpaid", false, 9_980, 9_988, 9_988),
            ("amountless, exact", false, 9_980, 9_980, 9_980),
        ];
        for (case, fixed, amount_sat, amount_to_send, expected) in cases {
            assert_eq!(
                lightning_displayed_amount(fixed, amount_sat, amount_to_send),
                expected,
                "{case}"
            );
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
                Err(
                    "Invalid input: Amount after fees (989 sats) is below LNURL minimum (990 sats)",
                ),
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
    fn test_check_lnurl_invoice_fee_table() {
        const INCREASED: &str = "Error: Fee increased between queries. Please retry.";
        // (case, estimated_fee_sats, invoice_fee_sats, expected)
        let cases = [
            ("unchanged", 10, 10, Ok(())),
            ("decreased", 10, 9, Ok(())),
            ("decreased to half", 10, 5, Ok(())),
            ("both zero", 0, 0, Ok(())),
            ("decreased to zero from one", 1, 0, Ok(())),
            // Send caps the overpayment at the current fee, so a drop past it
            // fails here rather than on every send of this prepare.
            (
                "decreased past half",
                10,
                4,
                Err("Error: Fee overpayment (6 sats) exceeds allowed maximum (4 sats)"),
            ),
            (
                "decreased to zero",
                10,
                0,
                Err("Error: Fee overpayment (10 sats) exceeds allowed maximum (1 sats)"),
            ),
            ("increased by one", 10, 11, Err(INCREASED)),
            ("increased from zero", 0, 1, Err(INCREASED)),
        ];
        for (case, estimated, invoice_fee, expected) in cases {
            assert_outcome(
                case,
                check_lnurl_invoice_fee(estimated, invoice_fee),
                expected,
            );
        }
    }

    #[test_all]
    fn test_check_lnurl_invoice_fee_accepts_what_send_accepts() {
        for estimated in 0..=40 {
            for invoice_fee in 0..=estimated {
                assert_eq!(
                    check_lnurl_invoice_fee(estimated, invoice_fee).is_ok(),
                    fee_overpayment(estimated, invoice_fee).is_ok(),
                    "estimated {estimated}, invoice fee {invoice_fee}"
                );
            }
        }
    }

    #[test_all]
    fn test_receiver_amount_with_overpayment_table() {
        // (case, receiver_amount, stored_fee, current_fee, expected)
        let cases = [
            ("fee unchanged", 9_980, 20, 20, Ok(9_980)),
            // The drained wallet still spends the whole 10_000.
            ("fee dropped", 9_980, 20, 12, Ok(9_988)),
            ("fee halved", 9_980, 20, 10, Ok(9_990)),
            (
                "fee dropped past the cap",
                9_980,
                20,
                9,
                Err("Error: Fee overpayment (11 sats) exceeds allowed maximum (9 sats)"),
            ),
            (
                "fee increased",
                9_980,
                20,
                21,
                Err("Error: Fee increased since prepare. Please retry."),
            ),
            ("saturates", u64::MAX, 2, 1, Ok(u64::MAX)),
        ];
        for (case, receiver, stored, current, expected) in cases {
            assert_outcome(
                case,
                receiver_amount_with_overpayment(receiver, stored, current),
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
}
