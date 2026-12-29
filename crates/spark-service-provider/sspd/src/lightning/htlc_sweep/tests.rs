use bitcoin::secp256k1::{Secp256k1, SecretKey};
use bitcoin::{FeeRate, Network, OutPoint};
use spark::services::Preimage;
use spark::signer::DefaultSigner;

use super::*;
use crate::bitcoind::testing::TestBitcoind;
use crate::postgresql::PostgresLightningStore;
use crate::postgresql::testing::TestDatabase;

struct FixedFeeRate(FeeRate);

#[async_trait::async_trait]
impl FeeRateSource for FixedFeeRate {
    async fn fee_rate(&self) -> Result<FeeRate, BoxError> {
        Ok(self.0)
    }
}

fn pubkey(byte: u8) -> PublicKey {
    PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[byte; 32]).expect("secret"),
    )
}

#[test]
fn the_rebuilt_htlc_output_matches_spark() {
    let output = HtlcOutput {
        send_id: "s1".to_string(),
        user_identity_public_key: pubkey(2),
        preimage: Preimage::try_from(vec![5u8; 32]).unwrap(),
        sweep_address: None,
        outpoint: OutPoint::null(),
        value_sats: 10_000,
    };
    let (script_pubkey, script, control_block) =
        hash_lock_spend(&output, &pubkey(1), spark::Network::Regtest).unwrap();
    assert!(control_block.verify_taproot_commitment(
        &Secp256k1::verification_only(),
        XOnlyPublicKey::from_slice(&script_pubkey.as_bytes()[2..]).unwrap(),
        &script,
    ));
}

#[test]
fn the_input_weight_matches_its_witness() {
    let script = create_hash_lock_script(
        &Preimage::try_from(vec![5u8; 32]).unwrap().compute_hash(),
        &pubkey(1),
    );
    assert_eq!(script.len(), HASH_LOCK_SCRIPT_LEN);
}

/// bitcoind accepts the sweep only if each input's script, witness and signature
/// are valid.
#[tokio::test]
async fn bitcoind_accepts_the_sweep_of_htlc_outputs() {
    let database = TestDatabase::new().await;
    let bitcoind = TestBitcoind::new().await;
    let signer: Arc<dyn Signer> =
        Arc::new(DefaultSigner::new(&[7u8; 32], spark::Network::Regtest).expect("signer"));
    let ssp = spark::signer::derive_identity_public_key(signer.as_ref())
        .await
        .unwrap();
    let user = pubkey(2);
    let preimage = Preimage::try_from(vec![5u8; 32]).unwrap();
    let htlc = create_htlc_taproot_address(
        &preimage.compute_hash(),
        &ssp,
        Sequence::from_height(EXPECTED_HTLC_TIMELOCK_BLOCKS),
        &user,
        spark::Network::Regtest,
    )
    .unwrap();
    let htlc_address = Address::from_script(&htlc, Network::Regtest).unwrap();
    let sweep_address = Address::p2tr(
        &Secp256k1::new(),
        pubkey(3).x_only_public_key().0,
        None,
        Network::Regtest,
    );

    // Two leaves of the send went on chain. A coinbase is spendable after 100 blocks.
    let coinbases = bitcoind.mine_to(2, &htlc_address).await.unwrap();
    bitcoind.mine_to(100, &sweep_address).await.unwrap();
    let outputs: Vec<HtlcOutput> = coinbases
        .iter()
        .map(|coinbase| HtlcOutput {
            send_id: "s1".to_string(),
            user_identity_public_key: user,
            preimage: preimage.clone(),
            sweep_address: Some(sweep_address.to_string()),
            outpoint: OutPoint::new(coinbase.compute_txid(), 0),
            value_sats: coinbase.output[0].value.to_sat(),
        })
        .collect();

    let deps = HtlcSweepDeps {
        store: Arc::new(PostgresLightningStore::new(Arc::clone(&database.pool))),
        chain_client: Arc::clone(&bitcoind.client) as Arc<dyn ChainClient + Send + Sync>,
        fee_rates: Arc::new(FixedFeeRate(fees::MIN_FEE_RATE)),
        signer,
        onchain: Arc::new(
            OnchainWallet::new(
                &[8u8; 32],
                Network::Regtest,
                Arc::new(crate::postgresql::ChainRepository::new(
                    Arc::clone(&database.pool),
                    Network::Regtest,
                )),
                Arc::clone(&database.pool),
            )
            .unwrap(),
        ),
        network: spark::Network::Regtest,
        blocks: Wakeup::new(),
    };
    sweep(&deps, &outputs).await.unwrap();

    for output in &outputs {
        let unspent = bitcoind.client.unspent_output(&output.outpoint).await;
        assert!(
            unspent.unwrap().is_none(),
            "{} is not spent",
            output.outpoint
        );
    }
}
