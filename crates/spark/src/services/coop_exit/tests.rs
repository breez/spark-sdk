use super::*;
use bitcoin::absolute::LockTime;
use bitcoin::consensus::encode::serialize_hex;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::transaction::Version;
use bitcoin::{Amount, ScriptBuf, Sequence, TxIn, TxOut, Witness};
use macros::{async_test_all, test_all};

use crate::operator::testing::unroutable_operator_pool;
use crate::session_store::InMemorySessionStore;
use crate::signer::testing::{RecordingSparkSigner, operator_commitments};
use crate::signer::{FrostDerivation, LeafSigningKey};
use crate::ssp::{RetryConfig, ServiceProviderConfig};
use crate::tree::tests::create_test_leaf_held_under;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn test_address(seed: u8) -> Address {
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[seed; 32]).unwrap();
    let pubkey = PublicKey::from_secret_key(&secp, &secret);
    Address::p2tr(
        &secp,
        pubkey.x_only_public_key().0,
        None,
        bitcoin::Network::Regtest,
    )
}

fn exit_tx(outputs: Vec<TxOut>) -> Transaction {
    Transaction {
        version: Version::TWO,
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            script_sig: ScriptBuf::new(),
            sequence: Sequence::ENABLE_RBF_NO_LOCKTIME,
            witness: Witness::new(),
        }],
        output: outputs,
    }
}

fn paying(addr: &Address, sats: u64) -> (String, String) {
    let tx = exit_tx(vec![TxOut {
        value: Amount::from_sat(sats),
        script_pubkey: addr.script_pubkey(),
    }]);
    (serialize_hex(&tx), tx.compute_txid().to_string())
}

/// A leaf whose node tx pays `sats` to its verifying key, or to an unrelated
/// script when `backed` is false.
fn exit_leaf(seed: u8, reported: u64, sats: u64, backed: bool) -> LeafKeyTweak {
    let secp = Secp256k1::new();
    let verifying_public_key =
        PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[seed; 32]).unwrap());
    let script_pubkey = if backed {
        ScriptBuf::new_p2tr(&secp, verifying_public_key.x_only_public_key().0, None)
    } else {
        ScriptBuf::from(vec![0x51])
    };
    let node = TreeNode {
        id: TreeNodeId::generate(),
        tree_id: "tree".to_string(),
        value: reported,
        parent_node_id: None,
        node_tx: exit_tx(vec![TxOut {
            value: Amount::from_sat(sats),
            script_pubkey,
        }]),
        refund_tx: None,
        direct_tx: None,
        direct_refund_tx: None,
        direct_from_cpfp_refund_tx: None,
        vout: 0,
        verifying_public_key,
        owner_identity_public_key: None,
        signing_keyshare: crate::tree::SigningKeyshare {
            owner_identifiers: Vec::new(),
            threshold: 0,
            public_key: verifying_public_key,
        },
        status: crate::tree::TreeNodeStatus::Available,
    };
    LeafKeyTweak {
        signing_key: LeafSigningKey {
            derived_from: node.id.clone(),
        },
        node,
    }
}

#[test_all]
fn exit_sum_reads_the_amount_the_node_tx_carries() {
    // The deflation that would let the SSP underpay: the operators report
    // less than the transaction the exit spends actually carries.
    let leaves = vec![exit_leaf(1, 600, 1000, true), exit_leaf(2, 500, 500, true)];
    assert_eq!(exit_leaves_sum(&leaves).unwrap(), 1500);
}

#[test_all]
fn exit_sum_refuses_a_leaf_its_node_tx_does_not_back() {
    let leaves = vec![
        exit_leaf(1, 1000, 1000, true),
        exit_leaf(2, 500, 500, false),
    ];
    assert!(exit_leaves_sum(&leaves).is_err());
}

#[test_all]
fn accepts_payout_to_requested_address() {
    let addr = test_address(1);
    let (raw, txid) = paying(&addr, 1000);

    assert!(validate_coop_exit_payout_transaction(&raw, &txid, &addr, 1000).is_ok());
    assert!(validate_coop_exit_payout_transaction(&raw, &txid, &addr, 900).is_ok());
}

#[test_all]
fn rejects_short_amount() {
    let addr = test_address(1);
    let (raw, txid) = paying(&addr, 1000);

    assert!(validate_coop_exit_payout_transaction(&raw, &txid, &addr, 1001).is_err());
}

#[test_all]
fn rejects_wrong_address() {
    let addr = test_address(1);
    let attacker = test_address(2);
    let (raw, txid) = paying(&attacker, 1000);

    assert!(validate_coop_exit_payout_transaction(&raw, &txid, &addr, 1000).is_err());
}

#[test_all]
fn rejects_mismatched_txid() {
    let addr = test_address(1);
    let (raw, _) = paying(&addr, 1000);
    let wrong_txid = Txid::all_zeros().to_string();

    assert!(validate_coop_exit_payout_transaction(&raw, &wrong_txid, &addr, 1000).is_err());
}

#[test_all]
fn rejects_missing_fields() {
    let addr = test_address(1);
    let (raw, txid) = paying(&addr, 1000);

    assert!(validate_coop_exit_payout_transaction("", &txid, &addr, 1000).is_err());
    assert!(validate_coop_exit_payout_transaction(&raw, "", &addr, 1000).is_err());
}

fn key(seed: u8) -> PublicKey {
    PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[seed; 32]).unwrap(),
    )
}

fn silent_payment_address(network: Network) -> SilentPaymentAddress {
    SilentPaymentAddress::new(key(1), key(2), network)
}

#[test_all]
fn parses_withdrawal_addresses_for_their_network() {
    let bitcoin_address = test_address(1);
    let regtest = silent_payment_address(Network::Regtest);
    let signet = silent_payment_address(Network::Signet);

    assert_eq!(
        WithdrawalAddress::parse(&bitcoin_address.to_string(), Network::Regtest),
        Ok(WithdrawalAddress::Bitcoin(bitcoin_address.clone()))
    );
    assert_eq!(
        WithdrawalAddress::parse(&regtest.to_string(), Network::Regtest),
        Ok(WithdrawalAddress::SilentPayment(regtest))
    );
    assert_eq!(
        WithdrawalAddress::parse(&signet.to_string(), Network::Testnet),
        Ok(WithdrawalAddress::SilentPayment(signet))
    );
    assert_eq!(
        WithdrawalAddress::SilentPayment(regtest).to_string(),
        regtest.to_string()
    );
    for address in [bitcoin_address.to_string(), regtest.to_string()] {
        assert_eq!(
            WithdrawalAddress::parse(&address, Network::Mainnet),
            Err(WithdrawalAddressError::WrongNetwork(Network::Mainnet))
        );
    }
    assert!(matches!(
        WithdrawalAddress::parse("not an address", Network::Regtest),
        Err(WithdrawalAddressError::Invalid(_))
    ));
}

fn proof(input_public_key: &str) -> SspSilentPaymentProof {
    SspSilentPaymentProof {
        output_index: 0,
        input_public_keys: vec![input_public_key.to_string()],
        input_outpoints: vec![OutPoint::new(Txid::all_zeros(), 0).to_string()],
        input_prevout_scripts: vec![format!("0014{}", "00".repeat(20))],
        input_prevout_transactions: vec![serialize_hex(&exit_tx(Vec::new()))],
        ecdh_share: key(3).to_string(),
        dleq_proof: "00".repeat(64),
    }
}

fn silent_payment_validation_error(proof: Option<SspSilentPaymentProof>) -> String {
    let address = WithdrawalAddress::SilentPayment(silent_payment_address(Network::Regtest));
    let (raw, txid) = paying(&test_address(1), 1000);
    match validate_coop_exit_payout(&raw, &txid, &address, proof, 1000) {
        Err(ServiceError::ValidationError(message)) => message,
        other => panic!("expected a validation error, got {other:?}"),
    }
}

#[test_all]
fn rejects_silent_payment_withdrawal_without_proof() {
    assert_eq!(
        silent_payment_validation_error(None),
        "the SSP returned no proof for a silent payment withdrawal"
    );
}

#[test_all]
fn rejects_unreadable_silent_payment_proof() {
    let uncompressed = bitcoin::PublicKey::new_uncompressed(key(4)).to_string();
    assert_eq!(
        silent_payment_validation_error(Some(proof(&uncompressed))),
        "the SSP's silent payment proof contains an invalid input public key"
    );
}

#[test_all]
fn rejects_silent_payment_proof_that_does_not_verify() {
    let message = silent_payment_validation_error(Some(proof(&key(4).to_string())));
    assert!(
        message.starts_with("SSP silent payment proof rejected: "),
        "{message}"
    );
}

/// A coop exit signs every connector refund with the key the leaf is held
/// under, and records them under that key, whatever id the key derives from.
#[async_test_all]
async fn a_coop_exit_signs_its_refunds_with_the_key_the_leaf_is_held_under() {
    for held_under in [TreeNodeId::generate(), "leaf".parse().unwrap()] {
        let recorder = Arc::new(RecordingSparkSigner::new());
        let signer: Arc<dyn SparkSigner> = recorder.clone();
        let identity = signer.get_identity_public_key().await.unwrap();
        let operator_pool = unroutable_operator_pool(&signer).await;
        let ssp_client = Arc::new(
            ServiceProvider::new(
                ServiceProviderConfig {
                    base_url: "http://127.0.0.1:1".to_string(),
                    schema_endpoint: None,
                    identity_public_key: identity,
                    user_agent: None,
                    retry_config: RetryConfig::default(),
                },
                Arc::clone(&signer),
                Arc::new(InMemorySessionStore::default()),
                None,
            )
            .unwrap(),
        );
        let transfer_service = Arc::new(TransferService::new(
            Arc::clone(&signer),
            Network::Regtest,
            2,
            Arc::clone(&operator_pool),
            None,
            false,
        ));
        let service = CoopExitService::new(
            operator_pool,
            ssp_client,
            transfer_service,
            Network::Regtest,
            Arc::clone(&signer),
            None,
        );
        let held_key = signer.get_public_key_for_leaf(&held_under).await.unwrap();
        let leaf = LeafKeyTweak {
            node: create_test_leaf_held_under("leaf", held_key),
            signing_key: LeafSigningKey {
                derived_from: held_under.clone(),
            },
        };
        let connector_tx = exit_tx(vec![TxOut {
            value: Amount::from_sat(330),
            script_pubkey: ScriptBuf::new(),
        }]);

        let (cpfp, direct, direct_from_cpfp) = service
            .sign_coop_exit_refunds_into_jobs(
                std::slice::from_ref(&leaf),
                &identity,
                connector_tx.compute_txid(),
                &connector_tx,
                &[operator_commitments(3).await],
                &[operator_commitments(3).await],
                &[operator_commitments(3).await],
            )
            .await
            .unwrap();

        let derivations = recorder.frost_derivations();
        assert!(!derivations.is_empty());
        assert!(
            derivations.iter().all(|d| *d
                == FrostDerivation::SigningLeaf {
                    leaf_id: held_under.clone()
                }),
            "{derivations:?}"
        );
        let jobs: Vec<_> = cpfp
            .iter()
            .chain(&direct)
            .chain(&direct_from_cpfp)
            .collect();
        assert_eq!(jobs.len(), derivations.len());
        for job in jobs {
            assert_eq!(job.leaf_id, "leaf");
            assert_eq!(job.signing_public_key, held_key.serialize().to_vec());
        }
    }
}
