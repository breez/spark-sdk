use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_test::wasm_bindgen_test;

use super::SdkBuilder;
use crate::{
    models::{Network, Seed},
    sdk::{default_config, default_external_signers},
};

const MNEMONIC_A: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                          abandon abandon abandon about";
const MNEMONIC_B: &str = "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo wrong";

fn seed_builder(mnemonic: &str) -> SdkBuilder {
    SdkBuilder::new(
        default_config(Network::Regtest),
        Seed::Mnemonic {
            mnemonic: mnemonic.to_string(),
            passphrase: None,
        },
    )
}

fn signer_builder(mnemonic: &str) -> SdkBuilder {
    let signers =
        default_external_signers(mnemonic.to_string(), None, Network::Regtest, None).unwrap();
    SdkBuilder::new_with_signer(
        default_config(Network::Regtest),
        JsValue::from(signers.breez_signer()).unchecked_into(),
        JsValue::from(signers.spark_signer()).unchecked_into(),
    )
}

#[wasm_bindgen_test]
async fn signer_builder_uses_signer_identity() {
    let a = signer_builder(MNEMONIC_A).wallet_identity().await.unwrap();
    let b = signer_builder(MNEMONIC_B).wallet_identity().await.unwrap();

    assert_ne!(a, b);
    assert_eq!(a, seed_builder(MNEMONIC_A).wallet_identity().await.unwrap());
    assert_eq!(b, seed_builder(MNEMONIC_B).wallet_identity().await.unwrap());
}
