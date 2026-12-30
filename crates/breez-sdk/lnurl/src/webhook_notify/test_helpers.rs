use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use lightning_invoice::{Currency, InvoiceBuilder};

/// Generate a valid bolt11 invoice for the given preimage bytes.
/// Returns (`preimage_hex`, `payment_hash_hex`, `invoice_string`).
pub fn generate_test_invoice(preimage_bytes: &[u8; 32]) -> (String, String, String) {
    let preimage_hex = hex::encode(preimage_bytes);
    let payment_hash = sha256::Hash::hash(preimage_bytes);

    let secp = Secp256k1::new();
    let key = SecretKey::from_slice(&[42u8; 32]).unwrap();

    let invoice = InvoiceBuilder::new(Currency::Regtest)
        .description("test invoice".to_string())
        .payment_hash(payment_hash)
        .payment_secret(lightning_invoice::PaymentSecret([0u8; 32]))
        .current_timestamp()
        .min_final_cltv_expiry_delta(144)
        .amount_milli_satoshis(1_000_000)
        .build_signed(|hash| secp.sign_ecdsa_recoverable(hash, &key))
        .unwrap();

    (preimage_hex, payment_hash.to_string(), invoice.to_string())
}
