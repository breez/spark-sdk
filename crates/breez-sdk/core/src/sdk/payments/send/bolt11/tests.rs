use super::{bolt11_min_amount_out, bolt11_send_preferences};
use crate::{FeePolicy, SendPaymentOptions};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_bolt11_send_preferences_table() {
    let bolt11 = |prefer_spark| SendPaymentOptions::Bolt11Invoice {
        prefer_spark,
        completion_timeout_secs: Some(5),
    };
    let other = SendPaymentOptions::SparkAddress { htlc_options: None };
    // (case, options, default_prefer_spark, expected)
    let cases = [
        ("no options, config prefers spark", None, true, (true, None)),
        (
            "no options, config prefers lightning",
            None,
            false,
            (false, None),
        ),
        (
            "options prefer spark over config",
            Some(&bolt11(true)),
            false,
            (true, Some(5)),
        ),
        (
            "options prefer lightning over config",
            Some(&bolt11(false)),
            true,
            (false, Some(5)),
        ),
        (
            "options for another method fall back to config",
            Some(&other),
            true,
            (true, None),
        ),
    ];
    for (case, options, default_prefer_spark, expected) in cases {
        assert_eq!(
            bolt11_send_preferences(options, default_prefer_spark),
            expected,
            "{case}"
        );
    }
}

#[test_all]
fn test_bolt11_min_amount_out_table() {
    let bolt11 = |prefer_spark| SendPaymentOptions::Bolt11Invoice {
        prefer_spark,
        completion_timeout_secs: None,
    };
    // (case, options, default_prefer_spark, spark_transfer_fee_sats, expected)
    // for 10,000 sats and a 50 sat Lightning fee
    let cases = [
        (
            "no options, config prefers spark",
            None,
            true,
            Some(0),
            10_000,
        ),
        (
            "no options, config prefers lightning",
            None,
            false,
            Some(0),
            10_050,
        ),
        (
            "options prefer spark over config",
            Some(&bolt11(true)),
            false,
            Some(0),
            10_000,
        ),
        (
            "options prefer lightning over config",
            Some(&bolt11(false)),
            true,
            Some(0),
            10_050,
        ),
        ("invoice without a spark route", None, true, None, 10_050),
        ("spark route with a fee", None, true, Some(3), 10_003),
    ];
    for (case, options, default_prefer_spark, spark_fee, expected) in cases {
        assert_eq!(
            bolt11_min_amount_out(
                10_000,
                options,
                default_prefer_spark,
                spark_fee,
                50,
                FeePolicy::FeesExcluded,
                Some(10_000_000),
            ),
            expected,
            "{case}"
        );
    }
    // A fees-included send on an amountless invoice takes the fee out of
    // the amount, on either route.
    for default_prefer_spark in [true, false] {
        assert_eq!(
            bolt11_min_amount_out(
                10_000,
                None,
                default_prefer_spark,
                Some(3),
                50,
                FeePolicy::FeesIncluded,
                None,
            ),
            10_000,
            "fees included, prefer spark {default_prefer_spark}"
        );
    }
}
