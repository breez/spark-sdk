use std::sync::Arc;

use macros::async_test_all;

use bitcoin::{OutPoint, Sequence, Transaction};

use super::{RenewalArm, RenewalCandidate, TimelockManager, decrement_refund_signing_jobs};
use crate::Network;
use crate::operator::testing::unroutable_operator_pool;
use crate::signer::{LeafSigningKey, SparkSigner, SparkSignerAdapter, create_test_signer};
use crate::tree::tests::create_test_leaf_held_under;
use crate::tree::{LeafPedigree, TreeNode, TreeNodeId, TreeNodeStatus};
use crate::utils::{signing_job::SigningJobType, transactions::is_ephemeral_anchor_output};

async fn timelock_manager() -> (TimelockManager, Arc<dyn SparkSigner>) {
    let signer: Arc<dyn SparkSigner> =
        Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer())));
    let manager = TimelockManager::new(
        Arc::clone(&signer),
        Network::Regtest,
        unroutable_operator_pool(&signer).await,
        false,
    );
    (manager, signer)
}

/// A renewal pays its refunds to the public key of the key the leaf is held
/// under, as the signer derives it, not to the key derived from the node id.
#[async_test_all]
async fn a_renewal_pays_the_key_the_leaf_is_held_under() {
    let (manager, signer) = timelock_manager().await;
    let held_under = TreeNodeId::generate();

    let refund_key = manager
        .signing_public_key(&LeafSigningKey {
            derived_from: held_under.clone(),
        })
        .await
        .unwrap();

    assert_eq!(
        refund_key,
        signer.get_public_key_for_leaf(&held_under).await.unwrap()
    );
    assert_ne!(
        refund_key,
        signer
            .get_public_key_for_leaf(&"leaf".parse().unwrap())
            .await
            .unwrap()
    );
}

/// A leaf whose refund timelock is not expiring comes back as it went in,
/// without a call to the operators.
#[async_test_all]
async fn a_leaf_not_due_comes_back_as_it_went_in() {
    let (manager, signer) = timelock_manager().await;
    let held_under = TreeNodeId::generate();
    let held_key = signer.get_public_key_for_leaf(&held_under).await.unwrap();
    let pedigree = LeafPedigree {
        leaf: create_test_leaf_held_under("leaf", held_key),
        ancestors: Vec::new(),
    };

    let checked = manager
        .check_renew_nodes(vec![RenewalCandidate {
            pedigree: pedigree.clone(),
            signing_key: LeafSigningKey {
                derived_from: held_under,
            },
        }])
        .await
        .unwrap();

    assert_eq!(checked.len(), 1);
    assert_eq!(checked[0].leaf, pedigree.leaf);
    assert_eq!(checked[0].ancestors, pedigree.ancestors);
}

const SPARK_SEQUENCE_FLAG: u32 = 1 << 30;

/// A returned leaf with a refund at `refund_timelock` and, as most leaves
/// have, a direct tx with both direct refunds.
#[expect(clippy::decimal_bitwise_operands)]
fn returned_leaf(user_key: bitcoin::secp256k1::PublicKey, refund_timelock: u32) -> TreeNode {
    let mut leaf = create_test_leaf_held_under("leaf", user_key);
    leaf.status = TreeNodeStatus::Returned;
    leaf.node_tx.input[0].sequence = Sequence::from_consensus(1_000 | SPARK_SEQUENCE_FLAG);
    let mut direct_tx = leaf.node_tx.clone();
    direct_tx.input[0].sequence = Sequence::from_consensus(1_050 | SPARK_SEQUENCE_FLAG);
    leaf.direct_tx = Some(direct_tx);
    let refund_tx = leaf.refund_tx.as_mut().unwrap();
    refund_tx.input[0].sequence = Sequence::from_consensus(refund_timelock | SPARK_SEQUENCE_FLAG);
    leaf.direct_refund_tx = leaf.refund_tx.clone();
    leaf.direct_from_cpfp_refund_tx = leaf.refund_tx.clone();
    leaf
}

/// A returned leaf above the operators' threshold takes the decrement; at or
/// below it, the same arm an expiring available leaf would.
#[async_test_all]
async fn a_returned_leaf_takes_the_decrement_only_above_the_threshold() {
    let (_, signer) = timelock_manager().await;
    let key = signer
        .get_public_key_for_leaf(&"leaf".parse().unwrap())
        .await
        .unwrap();
    let with_node_timelock = |refund_timelock, node_timelock: u32| {
        let mut leaf = returned_leaf(key, refund_timelock);
        leaf.node_tx.input[0].sequence =
            Sequence::from_consensus(node_timelock | SPARK_SEQUENCE_FLAG);
        leaf
    };

    assert_eq!(
        RenewalArm::for_leaf(&with_node_timelock(500, 1_000)),
        RenewalArm::DecrementRefund
    );
    assert_eq!(
        RenewalArm::for_leaf(&with_node_timelock(300, 1_000)),
        RenewalArm::Refund
    );
    assert_eq!(
        RenewalArm::for_leaf(&with_node_timelock(300, 100)),
        RenewalArm::Node
    );
    assert_eq!(
        RenewalArm::for_leaf(&with_node_timelock(200, 0)),
        RenewalArm::ZeroTimelock
    );
    assert!(!RenewalArm::DecrementRefund.builds_on_parent());
}

fn spent_outpoint(tx: &Transaction) -> OutPoint {
    tx.input[0].previous_output
}

fn timelock(tx: &Transaction) -> u32 {
    tx.input[0].sequence.to_consensus_u32()
}

/// The refunds land one interval lower, where the operators expect them,
/// each spending the node tx it spent before.
#[async_test_all]
#[expect(clippy::decimal_bitwise_operands)]
async fn a_decrement_re_signs_every_refund_one_interval_lower() {
    let (_, signer) = timelock_manager().await;
    let key = signer
        .get_public_key_for_leaf(&"leaf".parse().unwrap())
        .await
        .unwrap();
    let leaf = returned_leaf(key, 500);
    let node_outpoint = OutPoint {
        txid: leaf.node_tx.compute_txid(),
        vout: 0,
    };
    let direct_outpoint = OutPoint {
        txid: leaf.direct_tx.as_ref().unwrap().compute_txid(),
        vout: 0,
    };

    let jobs = decrement_refund_signing_jobs(&leaf, key, Network::Regtest).unwrap();

    let job = |job_type| {
        jobs.iter()
            .find(|j| j.job_type == job_type)
            .unwrap_or_else(|| panic!("no {job_type:?} job"))
    };
    assert_eq!(jobs.len(), 3);
    let cpfp = job(SigningJobType::CpfpRefund);
    assert_eq!(timelock(&cpfp.tx), 400 | SPARK_SEQUENCE_FLAG);
    assert_eq!(spent_outpoint(&cpfp.tx), node_outpoint);
    assert!(cpfp.tx.output.iter().any(is_ephemeral_anchor_output));
    let direct = job(SigningJobType::DirectRefund);
    assert_eq!(timelock(&direct.tx), 450 | SPARK_SEQUENCE_FLAG);
    assert_eq!(spent_outpoint(&direct.tx), direct_outpoint);
    let direct_from_cpfp = job(SigningJobType::DirectFromCpfpRefund);
    assert_eq!(timelock(&direct_from_cpfp.tx), 450 | SPARK_SEQUENCE_FLAG);
    assert_eq!(spent_outpoint(&direct_from_cpfp.tx), node_outpoint);
    // The refunds pay the key the leaf is held under.
    let script = bitcoin::ScriptBuf::new_p2tr(
        &bitcoin::secp256k1::Secp256k1::new(),
        key.x_only_public_key().0,
        None,
    );
    for job in &jobs {
        assert_eq!(job.tx.output[0].script_pubkey, script);
    }
}

/// An unaligned refund lands on the interval boundary at or below one
/// interval lower, as the operators compute it.
#[async_test_all]
#[expect(clippy::decimal_bitwise_operands)]
async fn a_decrement_of_an_unaligned_refund_rounds_down() {
    let (_, signer) = timelock_manager().await;
    let key = signer
        .get_public_key_for_leaf(&"leaf".parse().unwrap())
        .await
        .unwrap();

    let jobs =
        decrement_refund_signing_jobs(&returned_leaf(key, 550), key, Network::Regtest).unwrap();

    assert_eq!(timelock(&jobs[0].tx), 400 | SPARK_SEQUENCE_FLAG);
}

/// The operators require exactly the refunds the leaf already has.
#[async_test_all]
async fn a_decrement_replaces_only_the_refunds_the_leaf_has() {
    let (_, signer) = timelock_manager().await;
    let key = signer
        .get_public_key_for_leaf(&"leaf".parse().unwrap())
        .await
        .unwrap();
    let mut leaf = returned_leaf(key, 500);
    leaf.direct_refund_tx = None;
    leaf.direct_from_cpfp_refund_tx = None;

    let jobs = decrement_refund_signing_jobs(&leaf, key, Network::Regtest).unwrap();

    assert_eq!(
        jobs.iter().map(|j| j.job_type).collect::<Vec<_>>(),
        [SigningJobType::CpfpRefund]
    );

    let mut leaf = returned_leaf(key, 500);
    leaf.direct_tx = None;
    assert!(decrement_refund_signing_jobs(&leaf, key, Network::Regtest).is_err());
}
