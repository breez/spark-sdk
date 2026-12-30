#![allow(
    clippy::arithmetic_side_effects,
    reason = "generated inputs stay in range"
)]

use proptest::prelude::*;

use super::{check_lnurl_sendable_range, lnurl_fees_included_invoice_amount};

/// Millisat bounds: small ones, where sub-sat rounding decides, and any.
fn msat() -> impl Strategy<Value = u64> {
    prop_oneof![0u64..=5_000, any::<u64>()]
}

/// Bounds with an amount in whole sats next to one of them, or any amount.
fn bounds_and_amount(
    min: impl Strategy<Value = u64>,
    max: impl Strategy<Value = u64>,
) -> impl Strategy<Value = ((u64, u64), u64)> {
    (min, max).prop_flat_map(|(min, max)| {
        let near =
            |bound: u64| (-2i64..=2).prop_map(move |d| (bound / 1000).saturating_add_signed(d));
        (
            Just((min, max)),
            prop_oneof![near(min), near(max), any::<u64>()],
        )
    })
}

fn in_range(amount_sats: u64, min_msat: u64, max_msat: u64) -> bool {
    let msat = u128::from(amount_sats) * 1000;
    amount_sats > 0 && u128::from(min_msat) <= msat && msat <= u128::from(max_msat)
}

proptest! {
    #[test]
    fn an_amount_is_in_range_exactly_when_its_millisats_are(
        ((min, max), amount) in bounds_and_amount(msat(), msat()),
    ) {
        let result = check_lnurl_sendable_range(amount, min, max);
        prop_assert_eq!(result.is_ok(), in_range(amount, min, max), "{:?}", result);
        if let Ok(min_sats) = result {
            prop_assert!(min_sats == 0 || in_range(min_sats, min, max), "{}", min_sats);
            prop_assert!(min_sats <= 1 || !in_range(min_sats - 1, min, max), "{}", min_sats);
        }
    }

    #[test]
    fn a_range_within_one_sat_takes_that_sat_or_nothing(
        sat in prop_oneof![0u64..=3, 0..u64::MAX / 1000],
        low in prop_oneof![Just(0u64), 0u64..1000],
        high in 0u64..1000,
    ) {
        let (min, max) = (sat * 1000 + low.min(high), sat * 1000 + low.max(high));
        let accepted: Vec<u64> = [sat.saturating_sub(1), sat, sat + 1]
            .into_iter()
            .filter(|amount| check_lnurl_sendable_range(*amount, min, max).is_ok())
            .collect();
        let takes_sat = sat > 0 && low.min(high) == 0;
        prop_assert_eq!(accepted, if takes_sat { vec![sat] } else { vec![] });
    }

    /// LUD-06 puts the minimum at 1 msat or more.
    #[test]
    fn a_fees_included_invoice_stays_in_range(
        (min, max, amount, fee) in (prop_oneof![1u64..=5_000, 1..=u64::MAX], msat())
            .prop_filter("no whole sat in range", |(min, max)| min.div_ceil(1000) <= max / 1000)
            .prop_flat_map(|(min, max)| (Just(min), Just(max), min.div_ceil(1000)..=max / 1000))
            .prop_flat_map(|(min, max, amount)| {
                let room = amount - min.div_ceil(1000);
                let fee = prop_oneof![Just(room), Just(room + 1), 0..=room, room + 1..=u64::MAX];
                (Just(min), Just(max), Just(amount), fee)
            }),
    ) {
        let min_sats = check_lnurl_sendable_range(amount, min, max).unwrap();
        match lnurl_fees_included_invoice_amount(amount, fee, min_sats) {
            Ok(invoice) => {
                prop_assert_eq!(invoice + fee, amount);
                prop_assert!(in_range(invoice, min, max), "{}", invoice);
            }
            Err(_) => prop_assert!(fee > amount - min_sats, "{}", fee),
        }
    }
}
