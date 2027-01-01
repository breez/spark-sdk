use super::*;
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const HASH_ERROR: &str = "Invalid description hash: expected 32 hex-encoded bytes";

fn hash(hash: String) -> Bolt11InvoiceDescription {
    Bolt11InvoiceDescription::Hash { hash }
}

fn assert_invalid_hash(hex: String) {
    let result = resolve_invoice_description(hash(hex));
    assert!(matches!(result, Err(SdkError::InvalidInput(msg)) if msg == HASH_ERROR));
}

fn pk(fill_byte: u8) -> PublicKey {
    let mut bytes = [fill_byte; 33];
    bytes[0] = 2;
    PublicKey::from_slice(&bytes).unwrap()
}

#[test_all]
fn only_a_hodl_invoice_with_an_amount_for_this_wallet_is_kept() {
    let payment_hash = sha256::Hash::hash(b"preimage");
    let hodl = InvoicePreimage::Hodl(payment_hash);
    let (own, other) = (pk(1), pk(7));
    let kept = Some((payment_hash, 1_000));

    assert_eq!(hodl_amount_to_keep(&hodl, Some(1_000), None, own), kept);
    assert_eq!(
        hodl_amount_to_keep(&hodl, Some(1_000), Some(own), own),
        kept
    );
    assert_eq!(
        hodl_amount_to_keep(&hodl, Some(1_000), Some(other), own),
        None
    );
    assert_eq!(hodl_amount_to_keep(&hodl, Some(0), None, own), None);
    assert_eq!(hodl_amount_to_keep(&hodl, None, None, own), None);
    assert_eq!(
        hodl_amount_to_keep(&InvoicePreimage::FromSigner, Some(1_000), None, own),
        None
    );
}

#[test_all]
fn resolve_description_uses_memo() {
    let memo = Bolt11InvoiceDescription::Memo {
        memo: "coffee".to_string(),
    };
    let d = resolve_invoice_description(memo).unwrap();
    assert!(matches!(d, InvoiceDescription::Memo(m) if m == "coffee"));
}

#[test_all]
fn resolve_description_uses_hash() {
    let d = resolve_invoice_description(hash("ab".repeat(32))).unwrap();
    assert!(matches!(d, InvoiceDescription::DescriptionHash(b) if b == [0xab; 32]));
}

#[test_all]
fn resolve_description_accepts_uppercase_hash() {
    let d = resolve_invoice_description(hash("AB".repeat(32))).unwrap();
    assert!(matches!(d, InvoiceDescription::DescriptionHash(b) if b == [0xab; 32]));
}

#[test_all]
fn resolve_description_rejects_short_hash() {
    assert_invalid_hash("ab".repeat(31));
}

#[test_all]
fn resolve_description_rejects_long_hash() {
    assert_invalid_hash("ab".repeat(33));
}

#[test_all]
fn resolve_description_rejects_odd_length_hash() {
    assert_invalid_hash(format!("{}a", "ab".repeat(32)));
}

#[test_all]
fn resolve_description_rejects_non_hex_hash() {
    assert_invalid_hash("zz".repeat(32));
}

#[test_all]
fn resolve_description_rejects_prefixed_hash() {
    assert_invalid_hash(format!("0x{}", "ab".repeat(32)));
}

#[test_all]
fn resolve_description_rejects_hash_with_whitespace() {
    assert_invalid_hash(format!("{}\n", "ab".repeat(32)));
}

#[test_all]
fn the_receiver_keeps_the_amount_unless_fees_are_included() {
    assert_eq!(
        receive_amount_basis(Some(1_000), None),
        ReceiveAmountBasis::Net
    );
    assert_eq!(
        receive_amount_basis(Some(1_000), Some(FeePolicy::FeesExcluded)),
        ReceiveAmountBasis::Net
    );
    assert_eq!(
        receive_amount_basis(Some(1_000), Some(FeePolicy::FeesIncluded)),
        ReceiveAmountBasis::Gross
    );
}

#[test_all]
fn only_an_included_fee_lowers_what_the_receiver_gets() {
    let fee = Some(ReceiveQuoteFee {
        flat_sats: 20,
        rate_bps: 0,
    });
    let (net, gross) = (ReceiveAmountBasis::Net, ReceiveAmountBasis::Gross);

    assert_eq!(amount_after_fee(1_000, Some(gross), fee), 980);
    assert_eq!(amount_after_fee(1_000, Some(gross), None), 1_000);
    assert_eq!(amount_after_fee(1_000, Some(net), fee), 1_000);
    assert_eq!(amount_after_fee(1_000, None, None), 1_000);
}

// An amountless invoice has no net to pin.
#[test_all]
fn an_amountless_invoice_always_deducts_the_fee() {
    for amount in [None, Some(0)] {
        for policy in [
            None,
            Some(FeePolicy::FeesExcluded),
            Some(FeePolicy::FeesIncluded),
        ] {
            assert_eq!(
                receive_amount_basis(amount, policy),
                ReceiveAmountBasis::Gross
            );
        }
    }
}

#[test_all]
fn a_quote_fee_is_fixed_unless_it_carries_a_rate() {
    assert_eq!(
        receive_fee(ReceiveQuoteFee {
            flat_sats: 2_000,
            rate_bps: 0
        }),
        ReceiveFee::Fixed { amount: 2_000 }
    );
    assert_eq!(
        receive_fee(ReceiveQuoteFee {
            flat_sats: 5,
            rate_bps: 200
        }),
        ReceiveFee::Rate {
            bps: 200,
            fixed_sats: 5
        }
    );
}
