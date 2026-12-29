use super::*;

/// The rendered message is the only channel bindings that flatten
/// `SdkError` to a string have, so the number has to survive into it.
fn message(too_small: bool, bound_amount: Option<u128>, bound_usd_cents: Option<u64>) -> String {
    // Orchestra's own wording for each direction.
    let reason = if too_small {
        "Amount too small"
    } else {
        "Amount too large"
    };
    SdkError::cross_chain_amount_out_of_range(
        reason.to_string(),
        too_small,
        bound_amount,
        bound_usd_cents,
    )
    .to_string()
}

#[test]
fn names_both_denominations_when_both_are_published() {
    assert_eq!(
        message(true, Some(1200), Some(80)),
        "Amount too small (published minimum: 1200 base units or 0.80 USD)"
    );
}

#[test]
fn a_too_large_rejection_reads_as_a_maximum() {
    assert_eq!(
        message(false, None, Some(8_980_000)),
        "Amount too large (published maximum: 89800.00 USD)"
    );
}

#[test]
fn says_nothing_when_the_provider_publishes_no_bound() {
    assert_eq!(message(true, None, None), "Amount too small");
}

#[test]
fn pads_a_sub_dollar_bound_to_two_decimals() {
    assert!(message(true, None, Some(5)).ends_with("(published minimum: 0.05 USD)"));
}
