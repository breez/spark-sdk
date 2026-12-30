use std::sync::Arc;

use macros::async_test_all;

use super::{ClaimLocks, LeafToClaim, TransferId, TransferService, node_timelock};
use crate::Network;
use crate::operator::testing::unroutable_operator_pool;
use crate::services::LeafKeyTweak;
use crate::signer::testing::{RecordingSparkSigner, operator_commitments};
use crate::signer::{EncryptedSecret, FrostDerivation, LeafSigningKey, SparkSigner};
use crate::tree::TreeNodeId;
use crate::tree::tests::{create_test_leaf_held_under, create_test_tree_node};
use bitcoin::{
    Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness, absolute::LockTime,
    transaction::Version,
};

fn node_tx_with_sequence(sequence: Option<Sequence>) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: sequence
            .map(|sequence| TxIn {
                previous_output: OutPoint::null(),
                script_sig: ScriptBuf::new(),
                sequence,
                witness: Witness::new(),
            })
            .into_iter()
            .collect(),
        output: vec![TxOut {
            value: Amount::from_sat(1000),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

#[test]
fn reads_the_node_tx_timelock() {
    let tx = node_tx_with_sequence(Some(Sequence::from_consensus(2000)));
    assert_eq!(
        node_timelock(&tx, &TreeNodeId::generate()).unwrap(),
        Sequence::from_consensus(2000)
    );
}

/// An out-of-range timelock is only warned about, so it must still be read
/// back rather than failing the leaf.
#[test]
fn reads_a_node_tx_timelock_above_the_protocol_max() {
    let tx = node_tx_with_sequence(Some(Sequence::from_consensus(0xFFFF)));
    assert_eq!(
        node_timelock(&tx, &TreeNodeId::generate()).unwrap(),
        Sequence::from_consensus(0xFFFF)
    );
}

#[test]
fn rejects_a_node_tx_without_inputs() {
    let tx = node_tx_with_sequence(None);
    assert!(node_timelock(&tx, &TreeNodeId::generate()).is_err());
}

#[test]
fn claim_lock_serializes_claims_for_the_same_transfer() {
    let claim_locks = ClaimLocks::default();
    let transfer = TransferId::generate();

    let claiming = claim_locks.acquire(&transfer);
    let permit = claiming
        .lock
        .try_lock()
        .expect("first claim should take the lock");

    // A second trigger for the same transfer finds the claim in flight, so it
    // waits for it rather than submitting a competing claim.
    let contending = claim_locks.acquire(&transfer);
    assert!(
        contending.lock.try_lock().is_err(),
        "a claim for a transfer already being claimed must not proceed"
    );

    // An unrelated transfer is unaffected.
    let other = TransferId::generate();
    assert!(
        claim_locks.acquire(&other).lock.try_lock().is_ok(),
        "an unrelated transfer should still be claimable"
    );

    // Once the in-flight claim finishes, the next trigger can claim again. This
    // is what lets a failed claim be retried.
    drop(permit);
    assert!(
        contending.lock.try_lock().is_ok(),
        "the lock must be reusable once the in-flight claim finishes"
    );
}

#[test]
fn claim_lock_is_released_only_once_no_claim_holds_it() {
    let claim_locks = ClaimLocks::default();
    let transfer = TransferId::generate();

    let claiming = claim_locks.acquire(&transfer);
    let waiter = claim_locks.acquire(&transfer);
    assert_eq!(claim_locks.len(), 1);

    // A claim finishing while another still holds the lock must leave it in place,
    // otherwise the waiter would serialize against a lock nobody else can see and
    // the coalescing would silently stop working.
    drop(claiming);
    assert_eq!(claim_locks.len(), 1, "lock dropped while still in use");

    // The last claim to finish drops it, so the map does not grow without bound.
    drop(waiter);
    assert_eq!(claim_locks.len(), 0, "lock outlived the last claim");
}

#[test]
fn claim_lock_is_released_when_holders_finish_together() {
    let claim_locks = ClaimLocks::default();
    let transfer = TransferId::generate();

    let first = claim_locks.acquire(&transfer);
    let second = claim_locks.acquire(&transfer);
    assert_eq!(claim_locks.len(), 1);

    // Two claims finishing at once must still hand the lock back. Inferring the
    // holder count from the Arc cannot see this: each guard releases its reference
    // after it has already stopped looking at the map, so both can believe the other
    // is still holding on and neither cleans up.
    drop((first, second));

    assert_eq!(
        claim_locks.len(),
        0,
        "concurrent claims finishing together stranded their lock"
    );
}

#[test]
fn waiters_see_the_outcome_published_by_the_winning_claim() {
    let claim_locks = ClaimLocks::default();
    let transfer = TransferId::generate();

    let winner = claim_locks.acquire(&transfer);
    let waiter = claim_locks.acquire(&transfer);

    // A successful claim publishes its leaves before releasing the lock.
    let mut permit = winner.lock.try_lock().expect("winner takes the lock");
    *permit = Some(Vec::new());
    drop(permit);

    // The waiter reads them from the slot instead of asking the coordinator. An
    // empty slot here would send it down the fallback path, re-fetching a result
    // the process already holds.
    let permit = waiter.lock.try_lock().expect("waiter takes the lock next");
    assert!(
        permit.is_some(),
        "the winner's outcome must be visible to the claims that waited on it"
    );
}

#[test]
fn cancelled_claim_releases_its_lock() {
    let claim_locks = ClaimLocks::default();
    let transfer = TransferId::generate();

    // A claim's future can be dropped before it finishes. Releasing on drop is
    // what keeps the map from growing for the lifetime of the service.
    let cancelled = claim_locks.acquire(&transfer);
    assert_eq!(claim_locks.len(), 1);
    drop(cancelled);

    assert_eq!(claim_locks.len(), 0, "a cancelled claim stranded its lock");
}

#[async_test_all]
async fn no_transfer_ids_are_answered_without_a_request() {
    let signer: Arc<dyn SparkSigner> = Arc::new(RecordingSparkSigner::new());
    let service = TransferService::new(
        Arc::clone(&signer),
        Network::Regtest,
        2,
        unroutable_operator_pool(&signer).await,
        None,
        true,
    );

    // The operators are unroutable, so a request would be an error.
    assert!(service.query_transfers_by_id(&[]).await.unwrap().is_empty());
}

/// With the fee ladder on, a claim signs an anchorless cpfp refund and a
/// ladder of rungs spending it, each signed by the leaf key the refund pays.
#[async_test_all]
async fn a_claim_signs_a_refund_fee_ladder() {
    use crate::utils::{fee_ladder::LADDER_RUNG_TABLE_VERSION, transactions::has_anchor};
    use bitcoin::consensus::deserialize;
    use bitcoin::hashes::Hash;
    use bitcoin::secp256k1::{Message, Secp256k1, XOnlyPublicKey};

    let signer: Arc<dyn SparkSigner> = Arc::new(RecordingSparkSigner::new());
    let service = TransferService::new(
        Arc::clone(&signer),
        Network::Regtest,
        2,
        unroutable_operator_pool(&signer).await,
        None,
        true,
    );
    let incoming_key = signer
        .get_public_key_for_leaf(&TreeNodeId::generate())
        .await
        .unwrap();
    let leaf = LeafToClaim {
        node: create_test_leaf_held_under("leaf", incoming_key),
        incoming_key: EncryptedSecret::new(Vec::new()),
    };

    let (cpfp, direct, direct_from_cpfp) = service
        .sign_claim_refunds(
            std::slice::from_ref(&leaf),
            &[operator_commitments(3).await],
            &[operator_commitments(3).await],
            &[operator_commitments(3).await],
        )
        .await
        .unwrap();

    let refund: bitcoin::Transaction = deserialize(&cpfp[0].raw_tx).unwrap();
    assert!(!has_anchor(&refund));
    let ladder = cpfp[0].refund_ladder.as_ref().expect("a ladder");
    assert_eq!(ladder.rung_table_version, LADDER_RUNG_TABLE_VERSION);
    assert!(!ladder.rungs.is_empty());
    assert!(
        direct
            .iter()
            .chain(&direct_from_cpfp)
            .all(|job| job.refund_ladder.is_none()),
        "only the cpfp refund carries a ladder"
    );

    let prevout = &refund.output[0];
    let owner_key = XOnlyPublicKey::from_slice(&prevout.script_pubkey.as_bytes()[2..]).unwrap();
    let secp = Secp256k1::verification_only();
    let mut previous_fee = 0;
    for rung in &ladder.rungs {
        let rung: bitcoin::Transaction = deserialize(&rung.signed_tx).unwrap();
        assert_eq!(rung.input[0].previous_output.txid, refund.compute_txid());
        let fee = prevout.value.to_sat() - rung.output[0].value.to_sat();
        assert!(fee * 100 >= previous_fee * 125);
        previous_fee = fee;
        let sighash = crate::bitcoin::sighash_from_tx(&rung, 0, prevout).unwrap();
        let signature = bitcoin::secp256k1::schnorr::Signature::from_slice(
            rung.input[0].witness.nth(0).unwrap(),
        )
        .unwrap();
        secp.verify_schnorr(
            &signature,
            &Message::from_digest(sighash.to_byte_array()),
            &owner_key,
        )
        .unwrap();
    }
}

/// A claim signs its refunds with the key derived from the node id, the key
/// it moves the leaf to, and records them under that key, whatever key the
/// leaf arrived under.
#[async_test_all]
async fn a_claim_signs_its_refunds_with_the_node_id_key() {
    let recorder = Arc::new(RecordingSparkSigner::new());
    let signer: Arc<dyn SparkSigner> = recorder.clone();
    let service = TransferService::new(
        Arc::clone(&signer),
        Network::Regtest,
        2,
        unroutable_operator_pool(&signer).await,
        None,
        false,
    );
    let node_id: TreeNodeId = "leaf".parse().unwrap();
    let node_key = signer.get_public_key_for_leaf(&node_id).await.unwrap();
    let incoming_key = signer
        .get_public_key_for_leaf(&TreeNodeId::generate())
        .await
        .unwrap();
    let leaf = LeafToClaim {
        node: create_test_leaf_held_under("leaf", incoming_key),
        incoming_key: EncryptedSecret::new(Vec::new()),
    };

    let (cpfp, direct, direct_from_cpfp) = service
        .sign_claim_refunds(
            std::slice::from_ref(&leaf),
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
                leaf_id: node_id.clone()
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
        assert_eq!(job.leaf_id, node_id.to_string());
        assert_eq!(job.signing_public_key, node_key.serialize().to_vec());
    }
}

/// The request a send is approved and signed from names each leaf by its
/// node id, with the key it is held under and a fresh id for its new key.
#[async_test_all]
async fn a_send_request_names_the_key_each_leaf_is_held_under() {
    let signer: Arc<dyn SparkSigner> = Arc::new(RecordingSparkSigner::new());
    let service = TransferService::new(
        Arc::clone(&signer),
        Network::Regtest,
        2,
        unroutable_operator_pool(&signer).await,
        None,
        false,
    );
    let leaves = vec![
        LeafKeyTweak {
            node: create_test_tree_node("created", 1_000),
            signing_key: LeafSigningKey {
                derived_from: TreeNodeId::generate(),
            },
        },
        LeafKeyTweak {
            node: create_test_tree_node("received", 2_000),
            signing_key: LeafSigningKey {
                derived_from: "received".parse().unwrap(),
            },
        },
    ];
    let receiver = signer.get_identity_public_key().await.unwrap();

    let request =
        service.build_transfer_approval_request(&TransferId::generate(), &leaves, &receiver);

    assert_eq!(request.leaves.len(), leaves.len());
    for (input, leaf) in request.leaves.iter().zip(&leaves) {
        assert_eq!(input.node.id, leaf.node.id);
        assert_eq!(input.signing_key, leaf.signing_key);
        assert_ne!(input.new_leaf_id, leaf.signing_key.derived_from);
    }
    assert_ne!(request.leaves[0].new_leaf_id, request.leaves[1].new_leaf_id);
}
