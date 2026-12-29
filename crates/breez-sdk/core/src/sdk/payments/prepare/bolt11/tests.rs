use super::super::test_helpers::*;
use super::{invoice_amount_sats, validate_request};
use crate::{ConversionOptions, ConversionType, FeePolicy, error::SdkError};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

// ---- Invoice msat to sats ----

#[test_all]
fn test_invoice_amount_sats_rounds_sub_sat_remainder_up() {
    assert_eq!(invoice_amount_sats(1_500), 2);
    assert_eq!(invoice_amount_sats(1_001), 2);
    assert_eq!(invoice_amount_sats(1), 1);
    assert_eq!(invoice_amount_sats(999), 1);
}

#[test_all]
fn test_invoice_amount_sats_keeps_whole_sats() {
    assert_eq!(invoice_amount_sats(0), 0);
    assert_eq!(invoice_amount_sats(1_000), 1);
    assert_eq!(invoice_amount_sats(1_000_000), 1_000);
}

// ---- Expiry ----

fn expired_invoice() -> crate::Bolt11InvoiceDetails {
    let mut invoice = create_test_bolt11_invoice();
    invoice.timestamp = crate::utils::time::now_secs().saturating_sub(7200);
    invoice.expiry = 3600;
    invoice
}

#[test_all]
fn test_validate_bolt11_expired_invoice_rejected() {
    let result = validate_request(&expired_invoice(), &create_test_request());
    let Err(SdkError::InvalidInput(msg)) = result else {
        panic!("Expected InvalidInput error, got {result:?}");
    };
    assert_eq!(msg, "Invoice has expired");
}

#[test_all]
fn test_validate_bolt11_expired_invoice_rejected_before_other_checks() {
    let mut invoice = expired_invoice();
    invoice.amount_msat = Some(1_000);
    let result = validate_request(&invoice, &create_bitcoin_amount_request(5));
    let Err(SdkError::InvalidInput(msg)) = result else {
        panic!("Expected InvalidInput error, got {result:?}");
    };
    assert_eq!(msg, "Invoice has expired");
}

// ---- Token identifier requires ToBitcoin conversion ----

#[test_all]
fn test_validate_bolt11_invoice_without_token_identifier() {
    let invoice = create_test_bolt11_invoice();
    let request = create_test_request();
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_ok(),
        "Should succeed when token identifier is not provided"
    );
}

#[test_all]
fn test_validate_bolt11_invoice_with_token_identifier() {
    let invoice = create_test_bolt11_invoice();
    let request = create_token_amount_request(1000, "token123");
    let result = validate_request(&invoice, &request);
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

// ---- FeesIncluded only on amountless invoices ----

#[test_all]
fn test_validate_bolt11_invoice_fees_included_with_amountless_invoice() {
    let invoice = create_test_bolt11_invoice(); // No amount
    let request = create_fees_included_request(1000);
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_ok(),
        "Should succeed when FeesIncluded is used for amountless Bolt11 invoice"
    );
}

#[test_all]
fn test_validate_bolt11_invoice_fees_included_with_amount_invoice() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000_000); // Invoice has fixed amount
    let request = create_fees_included_request(1000);
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_err(),
        "Should fail when FeesIncluded is used for Bolt11 invoice with fixed amount"
    );
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("not supported for invoices with a fixed amount"),
            "Error message should mention fixed amount"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}

// ---- Conversion direction ----

#[test_all]
fn test_validate_bolt11_invoice_with_valid_conversion() {
    let invoice = create_test_bolt11_invoice();
    let mut request = create_test_request();
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_ok(),
        "Should succeed when conversion to Bitcoin is provided"
    );
}

#[test_all]
fn test_validate_bolt11_invoice_with_invalid_conversion() {
    let invoice = create_test_bolt11_invoice();
    let mut request = create_test_request();
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_err(),
        "Should fail when conversion from Bitcoin is provided"
    );
}

// ---- Token amount + fixed-amount invoice (anti-pattern) ----

#[test_all]
fn test_validate_bolt11_token_payment_to_fixed_amount_invoice_rejected() {
    // Fixed-amount invoice + user-supplied token amount + token_identifier
    // is ambiguous (would overpay or fail); the SDK-derive path requires
    // omitting `amount`.
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000_000); // 1000 sats fixed
    let mut request = create_token_amount_request(2000, "token123");
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_err(),
        "Should reject token amount supplied for a fixed-amount Bolt11 invoice"
    );
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("Token amount") && msg.contains("fixed amount"),
            "Error should explain the ambiguity (got: {msg})"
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
fn test_validate_bolt11_token_amount_accepts_every_fee_policy() {
    let invoice = create_test_bolt11_invoice();
    for fee_policy in [
        None,
        Some(FeePolicy::FeesExcluded),
        Some(FeePolicy::FeesIncluded),
    ] {
        let result = validate_request(&invoice, &token_amount_request(fee_policy));
        assert!(result.is_ok(), "{fee_policy:?}: {result:?}");
    }
}

// ---- Sats amount + fixed-amount invoice ----

#[test_all]
fn test_validate_bolt11_mismatched_amount_to_fixed_amount_invoice_rejected() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000);
    let request = create_bitcoin_amount_request(5);
    let result = validate_request(&invoice, &request);
    assert!(
        result.is_err(),
        "Should reject an amount that differs from the fixed invoice amount"
    );
    if let Err(SdkError::InvalidInput(msg)) = result {
        assert!(
            msg.contains("5 sats") && msg.contains("1 sats"),
            "Error should report both amounts (got: {msg})"
        );
    } else {
        panic!("Expected InvalidInput error");
    }
}

#[test_all]
fn test_validate_bolt11_amount_below_fixed_amount_invoice_rejected() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000_000);
    let request = create_bitcoin_amount_request(999);
    assert!(
        validate_request(&invoice, &request).is_err(),
        "Should reject an amount below the fixed invoice amount"
    );
}

#[test_all]
fn test_validate_bolt11_matching_amount_to_fixed_amount_invoice_ok() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000_000);
    let request = create_bitcoin_amount_request(1000);
    assert!(
        validate_request(&invoice, &request).is_ok(),
        "Should accept an amount equal to the fixed invoice amount"
    );
}

#[test_all]
fn test_validate_bolt11_sub_sat_invoice_amount_rounds_up() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_500);
    assert!(
        validate_request(&invoice, &create_bitcoin_amount_request(2)).is_ok(),
        "Should accept the rounded-up sats amount of a sub-sat invoice"
    );
    assert!(
        validate_request(&invoice, &create_bitcoin_amount_request(1)).is_err(),
        "Should reject the rounded-down sats amount of a sub-sat invoice"
    );
}

#[test_all]
fn test_validate_bolt11_amount_omitted_for_fixed_amount_invoice_ok() {
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000_000);
    let request = create_test_request();
    assert!(
        validate_request(&invoice, &request).is_ok(),
        "Should accept an omitted amount for a fixed-amount invoice"
    );
}

#[test_all]
fn test_validate_bolt11_amount_with_amountless_invoice_ok() {
    let invoice = create_test_bolt11_invoice();
    let request = create_bitcoin_amount_request(5);
    assert!(
        validate_request(&invoice, &request).is_ok(),
        "Should accept an amount for an amountless invoice"
    );
}

#[test_all]
fn test_validate_bolt11_token_payment_to_fixed_amount_invoice_no_amount_ok() {
    // The supported path for paying a fixed-amount invoice with tokens:
    // user omits `amount`, SDK derives the conversion from the invoice + fees.
    let mut invoice = create_test_bolt11_invoice();
    invoice.amount_msat = Some(1_000_000);
    let mut request = create_test_request();
    request.token_identifier = Some("token123".to_string());
    request.conversion_options = Some(ConversionOptions {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "token123".to_string(),
        },
        max_slippage_bps: None,
        completion_timeout_secs: None,
    });
    assert!(
        validate_request(&invoice, &request).is_ok(),
        "Token payment to fixed-amount invoice should be allowed when amount is omitted"
    );
}
