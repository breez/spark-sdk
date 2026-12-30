use std::time::Duration;

use bitcoin::secp256k1::PublicKey;

use super::*;

#[test]
fn earliest_execute_before_picks_the_soonest_deadline() {
    assert_eq!(
        earliest_execute_before([Some(30), Some(10), Some(20)]),
        Some(10)
    );
}

#[test]
fn earliest_execute_before_ignores_unbounded_invoices() {
    assert_eq!(earliest_execute_before([None, Some(15), None]), Some(15));
}

#[test]
fn earliest_execute_before_none_when_all_unbounded() {
    assert_eq!(earliest_execute_before([None, None]), None);
    assert_eq!(earliest_execute_before([]), None);
}

#[test]
fn execute_before_from_expiry_none_when_absent() {
    assert_eq!(execute_before_from_expiry(None), None);
}

#[test]
fn execute_before_from_expiry_converts_to_micros() {
    let expiry = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    assert_eq!(
        execute_before_from_expiry(Some(expiry)),
        Some(1_700_000_000_000_000)
    );
}

#[test]
fn execute_before_from_expiry_none_before_epoch() {
    let before_epoch = UNIX_EPOCH - Duration::from_secs(1);
    assert_eq!(execute_before_from_expiry(Some(before_epoch)), None);
}

const TOKEN_A: &str = "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87";
const TOKEN_B: &str = "btkn1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";

fn token_output(token_id: &str, invoice: Option<&str>) -> TransferTokenOutput {
    const TEST_PUBKEY_BYTES: [u8; 33] = [
        3, 141, 37, 201, 160, 148, 226, 93, 184, 201, 131, 47, 222, 91, 55, 171, 38, 95, 13, 248,
        175, 190, 44, 132, 189, 75, 131, 204, 215, 82, 93, 167, 177,
    ];
    TransferTokenOutput {
        token_id: token_id.to_string(),
        amount: 100,
        receiver_address: SparkAddress {
            identity_public_key: PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap(),
            network: spark::Network::Mainnet,
            spark_invoice_fields: None,
        },
        spark_invoice: invoice.map(ToString::to_string),
    }
}

#[test]
fn several_tokens_are_allowed_without_an_invoice() {
    let outputs = [token_output(TOKEN_A, None), token_output(TOKEN_B, None)];
    assert!(validate_invoiced_transaction_is_single_token(&outputs).is_ok());
}

#[test]
fn several_invoices_are_allowed_on_one_token() {
    let outputs = [
        token_output(TOKEN_A, Some("spark1first")),
        token_output(TOKEN_A, Some("spark1second")),
        token_output(TOKEN_A, None),
    ];
    assert!(validate_invoiced_transaction_is_single_token(&outputs).is_ok());
}

#[test]
fn an_invoice_alongside_a_second_token_is_rejected() {
    // The other token is paid to an address: the operators read every created
    // output, not only the invoiced ones.
    let outputs = [
        token_output(TOKEN_A, Some("spark1invoice")),
        token_output(TOKEN_B, None),
    ];
    let result = validate_invoiced_transaction_is_single_token(&outputs);
    assert!(matches!(result, Err(SparkWalletError::ValidationError(_))));
}

#[test]
fn invoices_of_two_tokens_are_rejected() {
    let outputs = [
        token_output(TOKEN_A, Some("spark1first")),
        token_output(TOKEN_B, Some("spark1second")),
    ];
    let result = validate_invoiced_transaction_is_single_token(&outputs);
    assert!(matches!(result, Err(SparkWalletError::ValidationError(_))));
}
