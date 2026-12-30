use std::sync::Arc;

use bitcoin::{
    Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, absolute::LockTime,
    transaction::Version,
};
use macros::async_test_all;

use super::{SigningJob, SigningJobType, sign_signing_jobs};
use crate::Network;
use crate::signer::testing::{RecordingSparkSigner, operator_commitments};
use crate::signer::{FrostDerivation, LeafSigningKey, SparkSigner};
use crate::tree::TreeNodeId;

fn spend() -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            sequence: Sequence::ZERO,
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

/// Every transaction of a renewal is signed with the key the leaf is held
/// under, whatever id that key derives from, while the signed transactions
/// keep naming the leaf by its node id.
#[async_test_all]
#[expect(clippy::similar_names)]
async fn every_renewal_transaction_is_signed_with_the_key_the_leaf_is_held_under() {
    let node_id: TreeNodeId = "leaf".parse().unwrap();
    for held_under in [TreeNodeId::generate(), node_id.clone()] {
        let recorder = Arc::new(RecordingSparkSigner::new());
        let signer: Arc<dyn SparkSigner> = recorder.clone();
        let signing_public_key = signer.get_public_key_for_leaf(&held_under).await.unwrap();
        let job_types = [
            SigningJobType::CpfpNode,
            SigningJobType::DirectNode,
            SigningJobType::CpfpRefund,
        ];
        let jobs = job_types
            .iter()
            .map(|job_type| SigningJob {
                job_type: *job_type,
                node_id: node_id.clone(),
                tx: spend(),
                parent_tx_out: spend().output[0].clone(),
                signing_public_key,
                verifying_public_key: signing_public_key,
            })
            .collect();
        let mut commitments = Vec::new();
        for _ in job_types {
            commitments.push(operator_commitments(3).await);
        }

        let signed = sign_signing_jobs(
            &signer,
            &LeafSigningKey {
                derived_from: held_under.clone(),
            },
            jobs,
            commitments,
            Network::Regtest,
        )
        .await
        .unwrap();

        assert_eq!(
            recorder.frost_derivations(),
            vec![
                FrostDerivation::SigningLeaf {
                    leaf_id: held_under.clone()
                };
                job_types.len()
            ]
        );
        assert_eq!(signed.len(), job_types.len());
        for (signed, job_type) in signed.iter().zip(job_types) {
            assert_eq!(signed.job_type, job_type);
            assert_eq!(signed.signed_tx.node_id, node_id);
            assert_eq!(signed.signed_tx.signing_public_key, signing_public_key);
        }
    }
}
