//! An SDK for tests of flows that must not reach the network.

use crate::{
    Network, Seed, SparkConfig, SparkSigningOperator, SparkSspConfig, default_server_config,
    sdk::BreezSdk, sdk_builder::SdkBuilder,
};

/// Builds an SDK whose operator, SSP and chain service are unreachable.
#[expect(clippy::unwrap_used, reason = "a test cannot go on without its SDK")]
pub(crate) async fn offline_sdk_in(storage_dir: String) -> BreezSdk {
    let identifier = format!("{:064x}", 1);
    let public_key = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let mut config = default_server_config(Network::Signet);
    config.spark_config = Some(SparkConfig {
        coordinator_identifier: identifier.clone(),
        threshold: 1,
        signing_operators: vec![SparkSigningOperator {
            id: 0,
            identifier,
            address: "https://signet-operator.invalid".to_string(),
            identity_public_key: public_key.to_string(),
            ca_cert_pem: None,
        }],
        ssp_config: SparkSspConfig {
            base_url: "https://signet-ssp.invalid".to_string(),
            identity_public_key: public_key.to_string(),
            schema_endpoint: None,
        },
        expected_withdraw_bond_sats: 10_000,
        expected_withdraw_relative_block_locktime: 1_000,
        max_token_transaction_inputs: None,
    });
    let seed = Seed::Mnemonic {
        mnemonic: "abandon abandon abandon abandon abandon abandon abandon abandon \
                   abandon abandon abandon about"
            .to_string(),
        passphrase: None,
    };
    SdkBuilder::new(config, seed)
        .with_rest_chain_service(
            "https://signet-chain.invalid/api".to_string(),
            crate::ChainApiType::Esplora,
            None,
        )
        .with_default_storage(storage_dir)
        .build()
        .await
        .unwrap()
}
