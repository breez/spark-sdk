use std::str::FromStr;
use std::sync::Arc;

use bitcoin::secp256k1::PublicKey;
use macros::{async_test_all, test_all};

use crate::Network;
use crate::operator::testing::unroutable_operator_pool;
use crate::signer::{SparkSigner, SparkSignerAdapter, create_test_signer};
use crate::token::tests::create_token_outputs;
use crate::token::{
    InMemoryTokenOutputStore, SynchronousTokenOutputService, TokenMetadata, TokenOutputStore,
    TokenOutputs, TokenService, TokensConfig, bech32m_encode_token_id,
};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const OTHER_KEY: &str = "0345b806679a5e63159584db91fec038cffd2ef59cee031abe92e2f30bf0642175";

fn pk(hex: &str) -> PublicKey {
    PublicKey::from_str(hex).unwrap()
}

/// `RaccoonCoin` is from `TestActualProduction*TokenIdentifier` in
/// `spark/common/token_metadata_test.go`. `VectorCoin`, which has extra metadata, was
/// created on Lightspark's regtest operators.
fn operator_tokens() -> Vec<TokenMetadata> {
    let raccoon = |identifier: &str, creation_entity_public_key| TokenMetadata {
        identifier: bech32m_encode_token_id(&hex::decode(identifier).unwrap(), Network::Regtest)
            .unwrap(),
        issuer_public_key: pk("036898ed2b633947f0994b8952fa06da2cfc7d1ee003fcf2cc076752b9ad3b3691"),
        name: "RaccoonCoin".to_string(),
        ticker: "RCC".to_string(),
        decimals: 10,
        max_supply: 0x9c3f,
        is_freezable: false,
        creation_entity_public_key,
        extra_metadata: None,
    };
    vec![
        raccoon(
            "f1ca1e65691d0f65132ce24608594aaccd741e323056c97407a9f625b0ee4251",
            None,
        ),
        raccoon(
            "8b5fde73c803f6ef5c819ae94ddd035f02bee63555a08fc94f6851e289b46a1b",
            Some(pk(OTHER_KEY)),
        ),
        TokenMetadata {
            identifier: "btknrt1m6skvhcmu3c7jr7tumwe6q2vsudzp6w6swgyj6xyw87dx2mjf2rq2eces8"
                .to_string(),
            issuer_public_key: pk(
                "03890a5694eaf8a8340960344c94f6e24aca8492d64a99a23fc32d2e59b016c7d3",
            ),
            name: "VectorCoin".to_string(),
            ticker: "VEC".to_string(),
            decimals: 0,
            max_supply: 0,
            is_freezable: true,
            creation_entity_public_key: Some(pk(
                "0205fe807e8fe1f368df955cc291f16d840b7f28374b0ed80b80c3e2e0921a0674",
            )),
            extra_metadata: Some(b"{k:1}".to_vec()),
        },
    ]
}

#[test_all]
fn identifiers_match_the_operators() {
    for metadata in operator_tokens() {
        assert!(
            metadata.has_valid_identifier(Network::Regtest),
            "{metadata:?}"
        );
        assert!(!metadata.has_valid_identifier(Network::Mainnet));

        let mut other_decimals = metadata.clone();
        other_decimals.decimals += 1;
        assert!(!other_decimals.has_valid_identifier(Network::Regtest));
    }
}

#[test_all]
fn network_magic_matches_bitcoin_network() {
    for (network, bitcoin_network) in [
        (Network::Mainnet, bitcoin::Network::Bitcoin),
        (Network::Testnet, bitcoin::Network::Testnet),
        (Network::Regtest, bitcoin::Network::Regtest),
        (Network::Signet, bitcoin::Network::Signet),
    ] {
        let mut wire = bitcoin_network.magic().to_bytes();
        wire.reverse();
        assert_eq!(super::network_magic(network).to_be_bytes(), wire);
    }
}

#[test_all]
fn issued_by_needs_issuer_key_and_identifier() {
    let own = operator_tokens().remove(0);
    let issuer = own.issuer_public_key;
    assert!(own.is_issued_by(&issuer, Network::Regtest));
    // Another issuer's token, as is and relabelled with this issuer's key.
    let mut other = operator_tokens().remove(2);
    assert!(!other.is_issued_by(&issuer, Network::Regtest));
    other.issuer_public_key = issuer;
    assert!(!other.is_issued_by(&issuer, Network::Regtest));
}

/// The token output store holding another token's outputs under metadata that names the
/// wallet as issuer, as a coordinator can report it.
#[async_test_all]
async fn issuer_token_is_not_another_token_labelled_as_the_wallets() {
    let signer: Arc<dyn SparkSigner> =
        Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer())));
    let identity = signer.get_identity_public_key().await.unwrap();
    let store = Arc::new(InMemoryTokenOutputStore::default());
    let operator_pool = unroutable_operator_pool(&signer).await;
    let service = TokenService::new(
        Arc::new(SynchronousTokenOutputService::new(
            Network::Regtest,
            Arc::clone(&operator_pool),
            store.clone(),
            Arc::clone(&signer),
        )),
        signer,
        operator_pool,
        Network::Regtest,
        TokensConfig {
            expected_withdraw_bond_sats: 10_000,
            expected_withdraw_relative_block_locktime: 1_000,
            transaction_validity_duration_seconds: 180,
            max_tx_inputs: 500,
        },
        None,
    );

    let mut metadata = operator_tokens().remove(0);
    let mut outputs = create_token_outputs(2, vec![1_000]).outputs;
    for output in &mut outputs {
        output.output.token_identifier = metadata.identifier.clone();
    }
    metadata.issuer_public_key = identity;
    store
        .set_tokens_outputs(
            &TokenOutputs::single(metadata, outputs),
            store.now().await.unwrap(),
        )
        .await
        .unwrap();

    assert!(service.get_issuer_token_metadata().await.is_err());
}
