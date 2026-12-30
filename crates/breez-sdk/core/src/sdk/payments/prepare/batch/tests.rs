use super::*;
use crate::BitcoinNetwork;
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const TOKEN: &str = "btkn1token";
const OTHER_TOKEN: &str = "btkn1other";

fn invoice(amount: Option<u128>, token: Option<&str>) -> SparkInvoiceDetails {
    SparkInvoiceDetails {
        invoice: "sparkrt1invoice".to_string(),
        identity_public_key: "payee".to_string(),
        network: BitcoinNetwork::Regtest,
        amount,
        token_identifier: token.map(ToString::to_string),
        expiry_time: None,
        description: None,
        sender_public_key: None,
    }
}

fn recipient(amount: Option<u128>, token: Option<&str>) -> BatchRecipient {
    BatchRecipient {
        payment_request: "sparkrt1invoice".to_string(),
        amount,
        token_identifier: token.map(ToString::to_string),
    }
}

fn resolved(token: &str, amount: u128) -> ResolvedBatchRecipient {
    ResolvedBatchRecipient {
        destination: BatchDestination::SparkAddress {
            address: "sparkrt1address".to_string(),
        },
        amount,
        token_identifier: Some(token.to_string()),
    }
}

#[test_all]
fn invoice_amount_wins_over_an_unset_request() {
    let resolved = resolve_invoice(
        &invoice(Some(250), Some(TOKEN)),
        &recipient(None, None),
        "us",
    )
    .unwrap();
    assert_eq!(resolved, (TOKEN.to_string(), 250));
}

#[test_all]
fn amountless_invoice_takes_the_requested_amount() {
    let resolved = resolve_invoice(
        &invoice(None, Some(TOKEN)),
        &recipient(Some(70), None),
        "us",
    )
    .unwrap();
    assert_eq!(resolved, (TOKEN.to_string(), 70));
}

#[test_all]
fn amountless_invoice_with_no_requested_amount_is_rejected() {
    let result = resolve_invoice(&invoice(None, Some(TOKEN)), &recipient(None, None), "us");
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn a_request_contradicting_the_invoice_amount_is_rejected() {
    let result = resolve_invoice(
        &invoice(Some(250), Some(TOKEN)),
        &recipient(Some(70), None),
        "us",
    );
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn a_request_contradicting_the_invoice_token_is_rejected() {
    let result = resolve_invoice(
        &invoice(Some(250), Some(TOKEN)),
        &recipient(None, Some(OTHER_TOKEN)),
        "us",
    );
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn a_sats_invoice_is_rejected() {
    let result = resolve_invoice(
        &invoice(Some(250), None),
        &recipient(None, Some(TOKEN)),
        "us",
    );
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn an_invoice_bound_to_another_sender_is_rejected() {
    let mut details = invoice(Some(250), Some(TOKEN));
    details.sender_public_key = Some("someone else".to_string());
    let result = resolve_invoice(&details, &recipient(None, None), "us");
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

fn resolved_invoice(token: &str, amount: u128) -> ResolvedBatchRecipient {
    ResolvedBatchRecipient {
        destination: BatchDestination::SparkInvoice {
            invoice_details: invoice(Some(amount), Some(token)),
        },
        amount,
        token_identifier: Some(token.to_string()),
    }
}

fn single_token_check(recipients: &[ResolvedBatchRecipient]) -> Result<(), SdkError> {
    validate_invoiced_batch_is_single_token(recipients, &totals(recipients).unwrap())
}

#[test_all]
fn an_address_only_batch_may_span_tokens() {
    assert!(single_token_check(&[resolved(TOKEN, 100), resolved(OTHER_TOKEN, 5)]).is_ok());
}

#[test_all]
fn an_invoiced_batch_may_pay_one_token() {
    assert!(
        single_token_check(&[
            resolved_invoice(TOKEN, 30),
            resolved_invoice(TOKEN, 55),
            resolved(TOKEN, 70),
        ])
        .is_ok()
    );
}

#[test_all]
fn an_invoiced_batch_spanning_two_tokens_is_rejected() {
    // The second token is paid to an address: the operators read every
    // created output, not only the invoiced ones.
    let result = single_token_check(&[resolved_invoice(TOKEN, 30), resolved(OTHER_TOKEN, 70)]);
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn invoices_of_two_tokens_are_rejected() {
    let result = single_token_check(&[
        resolved_invoice(TOKEN, 30),
        resolved_invoice(OTHER_TOKEN, 55),
    ]);
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn totals_are_summed_per_token_in_first_requested_order() {
    let totals = totals(&[
        resolved(TOKEN, 100),
        resolved(OTHER_TOKEN, 5),
        resolved(TOKEN, 250),
    ])
    .unwrap();

    assert_eq!(totals.len(), 2);
    assert_eq!(totals[0].token_identifier.as_deref(), Some(TOKEN));
    assert_eq!(totals[0].amount, 350);
    assert_eq!(totals[1].token_identifier.as_deref(), Some(OTHER_TOKEN));
    assert_eq!(totals[1].amount, 5);
}

#[test_all]
fn totals_reject_an_overflowing_token() {
    let result = totals(&[resolved(TOKEN, u128::MAX), resolved(TOKEN, 1)]);
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn output_cap_admits_a_batch_that_fits_with_change() {
    assert!(validate_output_cap(MAX_TOKEN_TX_OUTPUTS - 1, 1).is_ok());
}

#[test_all]
fn output_cap_rejects_a_batch_one_change_output_over() {
    let result = validate_output_cap(MAX_TOKEN_TX_OUTPUTS, 1);
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn output_cap_counts_every_token_of_the_batch() {
    assert!(validate_output_cap(MAX_TOKEN_TX_OUTPUTS - 2, 2).is_ok());
    let result = validate_output_cap(MAX_TOKEN_TX_OUTPUTS - 1, 2);
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}

#[test_all]
fn output_cap_rejects_an_overflowing_count() {
    let result = validate_output_cap(usize::MAX, 1);
    assert!(matches!(result, Err(SdkError::InvalidInput(_))));
}
