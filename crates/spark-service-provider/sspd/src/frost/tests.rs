use std::sync::Arc;

use bitcoin::TapSighash;
use bitcoin::hashes::Hash as _;
use bitcoin::key::TapTweak as _;
use bitcoin::secp256k1::{Message, Secp256k1, schnorr};
use spark::signer::{DefaultSigner, SecretSource, Signer};

use super::sign_share;
use super::testing::TestOperator;

#[tokio::test]
async fn a_share_made_after_the_operators_commit_finishes_into_a_key_spend_signature() {
    let secp = Secp256k1::new();
    let signer: Arc<dyn Signer> =
        Arc::new(DefaultSigner::new(&[7u8; 32], spark::Network::Regtest).expect("signer"));
    let signing_key =
        SecretSource::Derived(vec![bitcoin::bip32::ChildNumber::Hardened { index: 9 }].into());
    let signing_public_key = signer
        .public_key_from_secret(&signing_key)
        .await
        .expect("public key");
    let operator = TestOperator::new(3);
    let verifying_key = signing_public_key
        .combine(&operator.public_key())
        .expect("verifying key");
    let sighash = TapSighash::from_byte_array([5u8; 32]);

    let share = sign_share(
        &signer,
        &sighash,
        &signing_key,
        &signing_public_key,
        &verifying_key,
        operator.commitments(),
    )
    .await
    .expect("share");
    let signature = operator.finish(
        &sighash,
        &verifying_key,
        &signing_public_key,
        share.into_input_signing_data(),
    );

    let (output_key, _) = verifying_key.x_only_public_key().0.tap_tweak(&secp, None);
    secp.verify_schnorr(
        &schnorr::Signature::from_slice(&signature).expect("signature"),
        &Message::from_digest(sighash.to_byte_array()),
        &output_key.to_x_only_public_key(),
    )
    .expect("the signature spends an output of the verifying key");
}
