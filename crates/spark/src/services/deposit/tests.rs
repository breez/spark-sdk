use super::*;
use bitcoin::key::CompressedPublicKey;
use bitcoin::secp256k1::{Secp256k1, SecretKey};
use macros::test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const NETWORK: bitcoin::Network = bitcoin::Network::Regtest;

fn test_key(seed: u8) -> PublicKey {
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[seed; 32]).unwrap();
    PublicKey::from_secret_key(&secp, &secret)
}

fn p2tr(key: &PublicKey) -> Address {
    let secp = Secp256k1::new();
    Address::p2tr(&secp, key.x_only_public_key().0, None, NETWORK)
}

fn quote_txid(seed: u8) -> Txid {
    Txid::from_slice(&[seed; 32]).unwrap()
}

/// A well-formed DER signature, so a rejection is attributable to the field
/// under test rather than to signature parsing.
fn valid_der_signature() -> String {
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[9u8; 32]).unwrap();
    let message = Message::from_digest([1u8; 32]);
    secp.sign_ecdsa(&message, &secret)
        .serialize_der()
        .to_string()
}

fn ssp_quote(
    txid: Txid,
    output_index: i64,
    network: BitcoinNetwork,
    credit_amount_sats: u64,
) -> crate::ssp::StaticDepositQuote {
    crate::ssp::StaticDepositQuote {
        transaction_id: txid.to_string(),
        output_index,
        network,
        credit_amount_sats,
        signature: valid_der_signature(),
    }
}

fn funding_tx(value_sats: u64) -> Transaction {
    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![],
        output: vec![TxOut {
            value: Amount::from_sat(value_sats),
            script_pubkey: p2tr(&test_key(1)).script_pubkey(),
        }],
    }
}

#[test_all]
fn accepts_quote_for_the_requested_deposit() {
    let txid = quote_txid(3);
    let quote = StaticDepositQuote::from_ssp_response(
        ssp_quote(txid, 1, BitcoinNetwork::Regtest, 900),
        txid,
        1,
        BitcoinNetwork::Regtest,
    )
    .unwrap();

    assert_eq!(quote.txid, txid);
    assert_eq!(quote.output_index, 1);
    assert_eq!(quote.credit_amount_sats, 900);
}

/// A valid quote for a second, larger deposit in the same wallet, credited at
/// the requested deposit's value so the caller's fee ceiling reads zero.
#[test_all]
fn rejects_quote_for_another_deposit() {
    assert!(matches!(
        StaticDepositQuote::from_ssp_response(
            ssp_quote(quote_txid(4), 0, BitcoinNetwork::Regtest, 1_000),
            quote_txid(3),
            0,
            BitcoinNetwork::Regtest,
        ),
        Err(ServiceError::StaticDepositQuoteMismatch(_))
    ));
}

#[test_all]
fn rejects_quote_for_another_output_of_the_requested_tx() {
    let txid = quote_txid(3);
    assert!(matches!(
        StaticDepositQuote::from_ssp_response(
            ssp_quote(txid, 2, BitcoinNetwork::Regtest, 1_000),
            txid,
            0,
            BitcoinNetwork::Regtest,
        ),
        Err(ServiceError::StaticDepositQuoteMismatch(_))
    ));
}

/// A negative index wraps into a plausible `u32` under an `as` cast.
#[test_all]
fn rejects_out_of_range_output_index() {
    let txid = quote_txid(3);
    for output_index in [-1, i64::from(u32::MAX) + 1] {
        assert!(
            matches!(
                StaticDepositQuote::from_ssp_response(
                    ssp_quote(txid, output_index, BitcoinNetwork::Regtest, 1_000),
                    txid,
                    0,
                    BitcoinNetwork::Regtest,
                ),
                Err(ServiceError::StaticDepositQuoteMismatch(_))
            ),
            "output index: {output_index}"
        );
    }
}

#[test_all]
fn rejects_quote_for_another_network() {
    let txid = quote_txid(3);
    assert!(matches!(
        StaticDepositQuote::from_ssp_response(
            ssp_quote(txid, 0, BitcoinNetwork::Mainnet, 1_000),
            txid,
            0,
            BitcoinNetwork::Regtest,
        ),
        Err(ServiceError::StaticDepositQuoteMismatch(_))
    ));
}

#[test_all]
fn accepts_claim_matching_the_funding_tx() {
    let tx = funding_tx(1_000);
    let tx_out = validate_claim_against_funding_tx(&tx, tx.compute_txid(), 0, 900).unwrap();

    assert_eq!(tx_out.value, Amount::from_sat(1_000));
}

#[test_all]
fn rejects_claim_against_another_funding_tx() {
    let tx = funding_tx(1_000);
    assert!(matches!(
        validate_claim_against_funding_tx(&tx, quote_txid(5), 0, 900),
        Err(ServiceError::StaticDepositQuoteMismatch(_))
    ));
}

#[test_all]
fn rejects_claim_for_an_output_the_funding_tx_does_not_have() {
    let tx = funding_tx(1_000);
    assert!(matches!(
        validate_claim_against_funding_tx(&tx, tx.compute_txid(), 1, 900),
        Err(ServiceError::InvalidOutputIndex)
    ));
}

#[test_all]
fn accepts_a_deposit_amount_equal_to_the_output_value() {
    let tx = funding_tx(1_000);

    assert!(validate_quoted_deposit_amount(&tx.output[0], 1_000).is_ok());
}

/// The 0-conf statement carries no outpoint, so a deposit amount belonging to
/// another UTXO at the same static address would authorize claiming that one.
#[test_all]
fn rejects_a_deposit_amount_that_is_not_the_output_value() {
    let tx = funding_tx(1_000);

    for deposit_amount_sats in [999, 1_001, 199_000] {
        assert!(
            matches!(
                validate_quoted_deposit_amount(&tx.output[0], deposit_amount_sats),
                Err(ServiceError::StaticDepositQuoteMismatch(_))
            ),
            "deposit amount: {deposit_amount_sats}"
        );
    }
}

#[test_all]
fn reads_a_satoshi_denominated_quote_amount() {
    let amount = CurrencyAmount {
        original_value: 1_000,
        ..Default::default()
    };

    assert_eq!(quoted_amount_sats(&amount, "credit amount").unwrap(), 1_000);
}

/// A millisatoshi value read as satoshis is a thousandfold overstatement, and
/// rescaling it would sign a number the quote does not carry.
#[test_all]
fn rejects_a_quote_amount_that_is_not_in_satoshis() {
    for original_unit in [CurrencyUnit::Millisatoshi, CurrencyUnit::Bitcoin] {
        let amount = CurrencyAmount {
            original_value: 1_000,
            original_unit,
            ..Default::default()
        };
        assert!(
            matches!(
                quoted_amount_sats(&amount, "credit amount"),
                Err(ServiceError::StaticDepositQuoteMismatch(_))
            ),
            "unit: {original_unit:?}"
        );
    }
}

#[test_all]
fn rejects_claim_crediting_more_than_the_deposit_is_worth() {
    let tx = funding_tx(1_000);
    assert!(matches!(
        validate_claim_against_funding_tx(&tx, tx.compute_txid(), 0, 1_001),
        Err(ServiceError::StaticDepositQuoteMismatch(_))
    ));
}

#[test_all]
fn accepts_p2tr_over_the_verifying_key() {
    let service = BitcoinService::new(NETWORK);
    let verifying_key = test_key(1);

    assert!(
        validate_address_pays_to_verifying_key(&service, &p2tr(&verifying_key), &verifying_key)
            .is_ok()
    );
}

#[test_all]
fn rejects_p2tr_over_another_key() {
    let service = BitcoinService::new(NETWORK);
    let operator_key = test_key(2);

    assert!(matches!(
        validate_address_pays_to_verifying_key(&service, &p2tr(&operator_key), &test_key(1)),
        Err(ServiceError::DepositAddressKeyMismatch)
    ));
}

/// The untweaked key spends nothing on its own: only the BIP-341 tweaked
/// output key does, so an address over the raw key must not pass.
#[test_all]
fn rejects_untweaked_key_output() {
    let service = BitcoinService::new(NETWORK);
    let verifying_key = test_key(1);
    let untweaked = Address::p2tr_tweaked(
        bitcoin::key::TweakedPublicKey::dangerous_assume_tweaked(
            verifying_key.x_only_public_key().0,
        ),
        NETWORK,
    );

    assert!(matches!(
        validate_address_pays_to_verifying_key(&service, &untweaked, &verifying_key),
        Err(ServiceError::DepositAddressKeyMismatch)
    ));
}

#[test_all]
fn rejects_non_taproot_output_for_the_verifying_key() {
    let service = BitcoinService::new(NETWORK);
    let verifying_key = test_key(1);
    let p2wpkh = Address::p2wpkh(&CompressedPublicKey(verifying_key), NETWORK);

    assert!(matches!(
        validate_address_pays_to_verifying_key(&service, &p2wpkh, &verifying_key),
        Err(ServiceError::DepositAddressKeyMismatch)
    ));
}

fn tx_out(address: &Address) -> TxOut {
    TxOut {
        value: Amount::from_sat(10_000),
        script_pubkey: address.script_pubkey(),
    }
}

#[test_all]
fn accepts_output_paying_to_the_verifying_key() {
    let service = BitcoinService::new(NETWORK);
    let verifying_key = test_key(1);

    assert!(
        validate_output_pays_to_verifying_key(
            &service,
            &tx_out(&p2tr(&verifying_key)),
            &verifying_key
        )
        .is_ok()
    );
}

#[test_all]
fn rejects_output_paying_to_another_key() {
    let service = BitcoinService::new(NETWORK);
    let operator_key = test_key(2);

    assert!(matches!(
        validate_output_pays_to_verifying_key(
            &service,
            &tx_out(&p2tr(&operator_key)),
            &test_key(1)
        ),
        Err(ServiceError::DepositAddressKeyMismatch)
    ));
}

/// The fee floor is `MIN_RELAY_FEE_SAT_PER_VBYTE * signed_vsize`, so the
/// unsigned vsize plus `SCHNORR_SIG_WITNESS_VBYTES` must equal the vsize the
/// transaction actually has once the key-path signature is attached.
#[test_all]
fn signed_vsize_estimate_matches_the_signed_transaction() {
    let outpoint = OutPoint {
        txid: Txid::from_slice(&[7u8; 32]).unwrap(),
        vout: 0,
    };
    let key = test_key(1);
    let refund_addresses = [
        p2tr(&key),
        Address::p2wpkh(&CompressedPublicKey(key), NETWORK),
        Address::p2pkh(CompressedPublicKey(key), NETWORK),
    ];

    for address in refund_addresses {
        let mut tx = create_static_deposit_refund_tx(outpoint, 0, &address);
        let estimated = tx.vsize() as u64 + SCHNORR_SIG_WITNESS_VBYTES;

        tx.input[0].witness = Witness::from_slice(&[[0u8; 64]]);

        assert_eq!(estimated, tx.vsize() as u64, "address: {address}");
    }
}
