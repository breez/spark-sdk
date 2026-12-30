use macros::test_all;

use crate::{Network, operator::rpc};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_bech32m_decode_token_id() {
    let token_id = "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87";
    let decoded = super::bech32m_decode_token_id(token_id, Some(Network::Mainnet)).unwrap();
    assert_eq!(
        hex::encode(&decoded),
        "3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca"
    );
}

#[test_all]
fn test_bech32m_encode_token_id() {
    let raw_token_id =
        hex::decode("ee2f1dc42cf0866420f2b0195bb3607199a730c85d7138214b6ad09b55e47542").unwrap();
    let encoded = super::bech32m_encode_token_id(&raw_token_id, Network::Regtest).unwrap();
    assert_eq!(
        encoded,
        "btknrt1ach3m3pv7zrxgg8jkqv4hvmqwxv6wvxgt4cnsg2tdtgfk40yw4pq98h0dl"
    );

    let decoded = super::bech32m_decode_token_id(&encoded, Some(Network::Regtest)).unwrap();
    assert_eq!(decoded, raw_token_id);
}

#[test_all]
fn test_final_token_output_conversion_populates_payment_required_fields() {
    use crate::token::TokenOutput;

    // secp256k1 generator G: on-curve, so PublicKey::from_slice accepts it.
    let owner_pubkey =
        hex::decode("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798").unwrap();
    let token_id = vec![0xab; 32];
    let amount_bytes = 1000u128.to_be_bytes().to_vec();
    let revocation_commitment = vec![0xcd; 33];

    let final_output = rpc::spark_token::FinalTokenOutput {
        partial_token_output: Some(rpc::spark_token::PartialTokenOutput {
            owner_public_key: owner_pubkey.clone(),
            withdraw_bond_sats: 10_000,
            withdraw_relative_block_locktime: 1_000,
            token_identifier: token_id.clone(),
            token_amount: amount_bytes,
        }),
        revocation_commitment: revocation_commitment.clone(),
    };

    let local: TokenOutput = (final_output, Network::Regtest)
        .try_into()
        .expect("FinalTokenOutput must convert to local TokenOutput");

    assert_eq!(local.owner_public_key.serialize().to_vec(), owner_pubkey);
    assert_eq!(local.token_amount, 1000);
    assert!(
        local.token_identifier.starts_with("btknrt1"),
        "expected regtest btknrt1 prefix, got {}",
        local.token_identifier
    );
    assert_eq!(local.withdraw_bond_sats, 10_000);
    assert_eq!(local.withdraw_relative_block_locktime, 1_000);
    assert_eq!(
        local.revocation_commitment,
        hex::encode(&revocation_commitment)
    );
    assert!(local.token_public_key.is_none());
}
