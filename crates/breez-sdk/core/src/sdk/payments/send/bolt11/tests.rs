use super::{
    amount_in_fee_from_held_sats, bolt11_min_amount_out, bolt11_send_preferences,
    displayed_send_amount,
};
use crate::sdk::payments::prepare::test_helpers::create_test_bolt11_invoice;
use crate::{
    FeePolicy, LightningFeeQuote, PrepareSendPaymentResponse, SendPaymentMethod, SendPaymentOptions,
};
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

#[test_all]
fn a_fixed_invoice_records_its_own_amount_however_much_is_sent() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(9_900_000);
    assert_eq!(
        displayed_send_amount(&invoice, true, Some(9_930), 9_970),
        9_900
    );
    assert_eq!(displayed_send_amount(&invoice, false, None, 9_900), 9_900);
}

#[test_all]
fn an_amountless_invoice_records_what_reaches_the_receiver() {
    let invoice = create_test_bolt11_invoice();
    assert_eq!(
        displayed_send_amount(&invoice, true, Some(9_930), 9_970),
        9_930
    );
    assert_eq!(
        displayed_send_amount(&invoice, false, Some(5_000), 5_000),
        5_000
    );
}

#[test_all]
fn only_a_quoted_fixed_invoice_takes_its_fee_from_the_conversion() {
    // (case, invoice_amount_msat, quoted, expected) for a 50 sat Lightning fee
    let cases = [
        ("quoted, fixed amount", Some(9_900_000), true, None),
        ("quoted, amountless", None, true, Some(50)),
        ("unquoted, fixed amount", Some(9_900_000), false, Some(50)),
        ("unquoted, amountless", None, false, Some(50)),
    ];
    for (case, amount_msat, quoted, expected) in cases {
        let mut invoice_details = create_test_bolt11_invoice();
        invoice_details.amount_msat = amount_msat;
        let prepare_response = PrepareSendPaymentResponse {
            payment_method: SendPaymentMethod::Bolt11Invoice {
                invoice_details,
                spark_transfer_fee_sats: None,
                lightning_fee_sats: 50,
                fee_quote: quoted.then(|| LightningFeeQuote {
                    serialized_manifest: String::new(),
                    issuer_signature: String::new(),
                    expires_at: 0,
                    payment_msats: 0,
                }),
            },
            amount: 10_000,
            token_identifier: None,
            conversion_estimate: None,
            fee_policy: FeePolicy::FeesExcluded,
        };
        assert_eq!(
            amount_in_fee_from_held_sats(&prepare_response, false, None, 50),
            expected,
            "{case}"
        );
    }
}
