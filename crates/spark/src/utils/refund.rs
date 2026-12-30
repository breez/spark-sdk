use std::collections::BTreeMap;
use std::sync::Arc;

use bitcoin::Transaction;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{PublicKey, Secp256k1};
use frost_secp256k1_tr::Identifier;
use frost_secp256k1_tr::round1::SigningCommitments;
use tracing::info;

use crate::core::next_lightning_htlc_sequence;
use crate::services::{
    LeafRefundJobs, RefundJob, SignedTx, build_refund_signing_job, into_signed_tx_groups,
    sign_leaf_refunds,
};
use crate::signer::{FrostAdaptor, SignerError, SparkSigner};
use crate::utils::frost::derive_leaf_signing_public_key;
use crate::utils::htlc_transactions::{
    CreateLightningHtlcRefundTxsParams, create_lightning_htlc_refund_txs,
};
use crate::utils::transactions::{
    RefundTransactions, create_refund_txs, first_input, first_output,
};
use crate::{Network, bitcoin::sighash_from_tx, core::next_sequence, services::LeafKeyTweak};

pub(crate) struct SignRefundsParams<'a> {
    pub spark_signer: &'a Arc<dyn SparkSigner>,
    pub leaves: &'a [LeafKeyTweak],
    pub cpfp_signing_commitments: Vec<BTreeMap<Identifier, SigningCommitments>>,
    pub direct_signing_commitments: Vec<BTreeMap<Identifier, SigningCommitments>>,
    pub direct_from_cpfp_signing_commitments: Vec<BTreeMap<Identifier, SigningCommitments>>,
    /// The receiver of each leaf, in the order of `leaves`. One transfer may
    /// pay several receivers.
    pub receiver_pubkeys: &'a [PublicKey],
    pub payment_hash: Option<&'a sha256::Hash>,
    pub network: Network,
    /// Set to make the CPFP refund signatures adaptor signatures (swap v3).
    pub cpfp_adaptor: Option<FrostAdaptor>,
}

pub(crate) struct SignedRefundTransactions {
    pub cpfp_signed_tx: Vec<SignedTx>,
    pub direct_signed_tx: Vec<SignedTx>,
    pub direct_from_cpfp_signed_tx: Vec<SignedTx>,
}

#[expect(clippy::too_many_lines)]
pub(crate) async fn sign_refunds(
    params: SignRefundsParams<'_>,
) -> Result<SignedRefundTransactions, SignerError> {
    let SignRefundsParams {
        spark_signer,
        leaves,
        cpfp_signing_commitments,
        direct_signing_commitments,
        direct_from_cpfp_signing_commitments,
        receiver_pubkeys,
        payment_hash,
        network,
        cpfp_adaptor,
    } = params;
    let identity_pubkey = spark_signer.get_identity_public_key().await?;

    // Build every FROST job up front (all local work), tagging each with what's
    // needed to rebuild its SignedTx once the batched shares return. A leaf
    // contributes up to three jobs: cpfp, direct, direct-from-cpfp.
    let mut leaf_jobs: Vec<LeafRefundJobs> = Vec::new();
    let secp = Secp256k1::new();

    if receiver_pubkeys.len() != leaves.len() {
        return Err(SignerError::Generic(format!(
            "{} receivers for {} leaves",
            receiver_pubkeys.len(),
            leaves.len()
        )));
    }

    for (i, (leaf, receiver_pubkey)) in leaves.iter().zip(receiver_pubkeys).enumerate() {
        let node_tx = &leaf.node.node_tx;
        let direct_tx = leaf.node.direct_refund_tx();

        let old_sequence = first_input(
            leaf.node
                .refund_tx
                .as_ref()
                .ok_or(SignerError::Generic("No refund transaction".to_string()))?,
        )
        .map_err(|e| SignerError::Generic(e.to_string()))?
        .sequence;

        let RefundTransactions {
            cpfp_tx: cpfp_refund_tx,
            direct_tx: direct_refund_tx,
            direct_from_cpfp_tx: direct_from_cpfp_refund_tx,
        } = if let Some(payment_hash) = payment_hash {
            let (cpfp_sequence, direct_sequence) = next_lightning_htlc_sequence(old_sequence)
                .ok_or(SignerError::Generic(
                    "Failed to get next lightning HTLC sequences".to_string(),
                ))?;
            create_lightning_htlc_refund_txs(CreateLightningHtlcRefundTxsParams {
                node_tx,
                direct_tx,
                cpfp_sequence,
                direct_sequence,
                hash: payment_hash,
                hash_lock_pubkey: receiver_pubkey,
                sequence_lock_pubkey: &identity_pubkey,
                network,
            })?
        } else {
            let (cpfp_sequence, direct_sequence) = next_sequence(old_sequence).ok_or(
                SignerError::Generic("Failed to get next sequence".to_string()),
            )?;
            create_refund_txs(
                node_tx,
                direct_tx,
                cpfp_sequence,
                direct_sequence,
                receiver_pubkey,
                network,
            )
            .map_err(|e| SignerError::Generic(e.to_string()))?
        };

        info!(
            "sign_refunds for leaf {}: Current sequence: {old_sequence}, next sequence: {:?}",
            leaf.node.id,
            cpfp_refund_tx.input.first().map(|input| input.sequence)
        );

        let signing_public_key = derive_leaf_signing_public_key(&leaf.node, &secp)?;

        let cpfp = build_refund_job(
            leaf,
            node_tx,
            cpfp_refund_tx,
            signing_public_key,
            commitments_at(&cpfp_signing_commitments, i)?,
            network,
            cpfp_adaptor,
        )?;

        let direct = if let Some(direct_tx) = direct_tx {
            let Some(direct_refund_tx) = direct_refund_tx else {
                return Err(SignerError::Generic(
                    "Direct refund transaction is missing".to_string(),
                ));
            };

            Some(build_refund_job(
                leaf,
                direct_tx,
                direct_refund_tx,
                signing_public_key,
                commitments_at(&direct_signing_commitments, i)?,
                network,
                None, // Direct transactions don't use adaptor signatures
            )?)
        } else {
            None
        };

        // direct_from_cpfp_refund_tx spends from the CPFP (node_tx) output, not from
        // direct_tx, so it must be signed regardless of whether direct_tx exists.
        let direct_from_cpfp = if let Some(direct_from_cpfp_refund_tx) = direct_from_cpfp_refund_tx
        {
            Some(build_refund_job(
                leaf,
                node_tx,
                direct_from_cpfp_refund_tx,
                signing_public_key,
                commitments_at(&direct_from_cpfp_signing_commitments, i)?,
                network,
                None, // Direct transactions don't use adaptor signatures
            )?)
        } else {
            None
        };

        leaf_jobs.push(LeafRefundJobs {
            cpfp,
            direct,
            direct_from_cpfp,
        });
    }

    // Sign every leaf's jobs in one batched call, then split by variant.
    let signed = sign_leaf_refunds(spark_signer, leaf_jobs).await?;
    let (cpfp_signed_tx, direct_signed_tx, direct_from_cpfp_signed_tx) =
        into_signed_tx_groups(signed);

    Ok(SignedRefundTransactions {
        cpfp_signed_tx,
        direct_signed_tx,
        direct_from_cpfp_signed_tx,
    })
}

/// The operators' signing commitments for the `index`th leaf, erroring when
/// they returned fewer than one per leaf.
pub(crate) fn commitments_at(
    commitments: &[BTreeMap<Identifier, SigningCommitments>],
    index: usize,
) -> Result<BTreeMap<Identifier, SigningCommitments>, SignerError> {
    commitments.get(index).cloned().ok_or_else(|| {
        SignerError::Generic(format!(
            "operators returned {} signing commitments, none for leaf {index}",
            commitments.len()
        ))
    })
}

/// Builds the shared refund FROST job, computing the sighash from the parent
/// output first. A thin wrapper over `build_refund_signing_job` that keeps the
/// send-path call sites terse (they pass the leaf and its parent tx rather than
/// a precomputed sighash).
fn build_refund_job(
    leaf: &LeafKeyTweak,
    tx: &Transaction,
    refund_tx: Transaction,
    signing_public_key: PublicKey,
    spark_commitments: BTreeMap<Identifier, SigningCommitments>,
    network: Network,
    adaptor: Option<FrostAdaptor>,
) -> Result<RefundJob, SignerError> {
    let parent_output = first_output(tx).map_err(|e| SignerError::Generic(e.to_string()))?;
    let sighash = sighash_from_tx(&refund_tx, 0, parent_output)
        .map_err(|e| SignerError::Generic(e.to_string()))?;
    Ok(build_refund_signing_job(
        &leaf.node.id,
        &leaf.signing_key,
        &leaf.node.verifying_public_key,
        &signing_public_key,
        refund_tx,
        sighash.to_raw_hash().to_byte_array(),
        spark_commitments,
        adaptor,
        network,
    ))
}

#[cfg(test)]
mod tests;
