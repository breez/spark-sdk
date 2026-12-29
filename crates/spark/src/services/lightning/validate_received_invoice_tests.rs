use super::{
    ServiceError, SparkAddress, validate_received_invoice, validate_received_spark_address,
};
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use lightning_invoice::{Bolt11Invoice, Currency, InvoiceBuilder, PaymentSecret};

const EXPIRY_SECS: u32 = 3600;

fn pubkey(byte: u8) -> PublicKey {
    let secp = Secp256k1::new();
    SecretKey::from_slice(&[byte; 32])
        .unwrap()
        .public_key(&secp)
}

fn hash(byte: u8) -> sha256::Hash {
    sha256::Hash::from_byte_array([byte; 32])
}

fn invoice(
    currency: Currency,
    payment_hash: sha256::Hash,
    amount_msat: Option<u64>,
    desc_hash: Option<sha256::Hash>,
) -> Bolt11Invoice {
    let secp = Secp256k1::new();
    let key = SecretKey::from_slice(&[0x11; 32]).unwrap();
    let sign = |m: &_| secp.sign_ecdsa_recoverable(m, &key);
    // `InvoiceBuilder` encodes description kind and amount in its type, so no
    // shared base builder is possible and each arm chains in full. Only one arm
    // runs, so `sign` moving into each is fine.
    match (desc_hash, amount_msat) {
        (Some(dh), Some(amt)) => InvoiceBuilder::new(currency)
            .description_hash(dh)
            .payment_hash(payment_hash)
            .payment_secret(PaymentSecret([0x22; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(1_700_000_000))
            .min_final_cltv_expiry_delta(144)
            .expiry_time(std::time::Duration::from_secs(u64::from(EXPIRY_SECS)))
            .amount_milli_satoshis(amt)
            .build_signed(sign)
            .unwrap(),
        (Some(dh), None) => InvoiceBuilder::new(currency)
            .description_hash(dh)
            .payment_hash(payment_hash)
            .payment_secret(PaymentSecret([0x22; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(1_700_000_000))
            .min_final_cltv_expiry_delta(144)
            .expiry_time(std::time::Duration::from_secs(u64::from(EXPIRY_SECS)))
            .build_signed(sign)
            .unwrap(),
        (None, Some(amt)) => InvoiceBuilder::new(currency)
            .description("test".to_string())
            .payment_hash(payment_hash)
            .payment_secret(PaymentSecret([0x22; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(1_700_000_000))
            .min_final_cltv_expiry_delta(144)
            .expiry_time(std::time::Duration::from_secs(u64::from(EXPIRY_SECS)))
            .amount_milli_satoshis(amt)
            .build_signed(sign)
            .unwrap(),
        (None, None) => InvoiceBuilder::new(currency)
            .description("test".to_string())
            .payment_hash(payment_hash)
            .payment_secret(PaymentSecret([0x22; 32]))
            .duration_since_epoch(std::time::Duration::from_secs(1_700_000_000))
            .min_final_cltv_expiry_delta(144)
            .expiry_time(std::time::Duration::from_secs(u64::from(EXPIRY_SECS)))
            .build_signed(sign)
            .unwrap(),
    }
}

/// Assert the validation failed, and specifically on the guard identified by
/// `needle`. Every check returns `ValidationError`, so asserting the message
/// keyword proves the intended guard fired rather than an unrelated one.
fn assert_rejected(result: Result<(), ServiceError>, needle: &str) {
    match result {
        Err(ServiceError::ValidationError(msg)) => assert!(
            msg.contains(needle),
            "expected a `{needle}` validation error, got: {msg}"
        ),
        other => panic!("expected a `{needle}` ValidationError, got: {other:?}"),
    }
}

#[test]
fn accepts_matching_invoice() {
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert!(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            50,
            None,
            None,
            EXPIRY_SECS
        )
        .is_ok()
    );
}

#[test]
fn rejects_payment_hash_mismatch() {
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert_rejected(
        validate_received_invoice(
            &inv,
            hash(2),
            bitcoin::Network::Regtest,
            50,
            None,
            None,
            EXPIRY_SECS,
        ),
        "payment hash",
    );
}

#[test]
fn rejects_network_mismatch() {
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert_rejected(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Bitcoin,
            50,
            None,
            None,
            EXPIRY_SECS,
        ),
        "network",
    );
}

#[test]
fn rejects_amount_mismatch() {
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert_rejected(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            60,
            None,
            None,
            EXPIRY_SECS,
        ),
        "amount",
    );
}

#[test]
fn accepts_amountless_invoice_when_amountless_requested() {
    let inv = invoice(Currency::Regtest, hash(1), None, None);
    assert!(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            0,
            None,
            None,
            EXPIRY_SECS
        )
        .is_ok()
    );
}

#[test]
fn accepts_matching_description_hash() {
    let dh = hash(9);
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), Some(dh));
    assert!(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            50,
            Some(dh.to_byte_array()),
            None,
            EXPIRY_SECS,
        )
        .is_ok()
    );
}

#[test]
fn rejects_description_hash_mismatch() {
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), Some(hash(9)));
    assert_rejected(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            50,
            Some(hash(8).to_byte_array()),
            None,
            EXPIRY_SECS,
        ),
        "description hash",
    );
}

#[test]
fn rejects_direct_description_when_hash_requested() {
    // The invoice carries a plain-text description, but we requested a
    // description hash: the wrong description *type* must be rejected too.
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert_rejected(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            50,
            Some(hash(9).to_byte_array()),
            None,
            EXPIRY_SECS,
        ),
        "description hash",
    );
}

#[test]
fn rejects_fixed_amount_when_amountless_requested() {
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert_rejected(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            0,
            None,
            None,
            EXPIRY_SECS,
        ),
        "amount",
    );
}

/// Memo and expiry are advisory, so a mismatch must still return `Ok`.
#[test]
fn memo_and_expiry_mismatch_are_accepted() {
    // `invoice` builds a "test" description and an `EXPIRY_SECS` expiry.
    let inv = invoice(Currency::Regtest, hash(1), Some(50_000), None);
    assert!(
        validate_received_invoice(
            &inv,
            hash(1),
            bitcoin::Network::Regtest,
            50,
            None,
            Some("not the memo we asked for"),
            EXPIRY_SECS + 1,
        )
        .is_ok()
    );
}

fn spark_address(byte: u8) -> SparkAddress {
    SparkAddress::new(pubkey(byte), crate::core::Network::Regtest, None)
}

#[test]
fn accepts_requested_spark_address_matching_identity() {
    assert!(
        validate_received_spark_address(Some(&spark_address(0x11)), true, pubkey(0x11)).is_ok()
    );
}

#[test]
fn rejects_requested_spark_address_for_another_identity() {
    assert_rejected(
        validate_received_spark_address(Some(&spark_address(0x22)), true, pubkey(0x11)),
        "does not match our identity",
    );
}

#[test]
fn rejects_missing_spark_address_when_requested() {
    assert_rejected(
        validate_received_spark_address(None, true, pubkey(0x11)),
        "missing the requested Spark address",
    );
}

/// A payer transfers straight to an address found in the invoice, so one we
/// never asked for is a redirect of the funds even when it names our identity.
#[test]
fn rejects_unrequested_spark_address() {
    assert_rejected(
        validate_received_spark_address(Some(&spark_address(0x22)), false, pubkey(0x11)),
        "not requested",
    );
    assert_rejected(
        validate_received_spark_address(Some(&spark_address(0x11)), false, pubkey(0x11)),
        "not requested",
    );
}

#[test]
fn accepts_absent_spark_address_when_not_requested() {
    assert!(validate_received_spark_address(None, false, pubkey(0x11)).is_ok());
}
