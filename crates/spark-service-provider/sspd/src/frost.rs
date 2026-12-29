//! Signing a transaction against commitments the operators made first, so the SSP
//! makes its nonce and signs with it in one step.

use std::collections::HashMap;
use std::sync::Arc;

use bitcoin::hashes::Hash as _;
use bitcoin::secp256k1::PublicKey;
use bitcoin::{TapSighash, Transaction};
use spark::operator::rpc::SparkRpcClient;
use spark::operator::rpc::common::SigningCommitment;
use spark::operator::rpc::spark as pb;
use spark::services::{ServiceError, SigningResult};
use spark::signer::{CommitAndSignFrostRequest, SecretSource, Signer};

/// The operators' commitments for one signature, by operator identifier.
pub type OperatorCommitments = HashMap<String, SigningCommitment>;

/// Returns `node_id_count * count` sets of commitments, all from the same operators.
pub async fn operator_commitments(
    client: &SparkRpcClient,
    node_id_count: u32,
    count: u32,
) -> Result<Vec<OperatorCommitments>, ServiceError> {
    let response = client
        .get_signing_commitments(pb::GetSigningCommitmentsRequest {
            node_ids: Vec::new(),
            count,
            node_id_count,
        })
        .await?;
    Ok(response
        .signing_commitments
        .into_iter()
        .map(|commitments| commitments.signing_nonce_commitments)
        .collect())
}

/// The SSP's share of a signature, with the commitments it was made against.
pub struct SignedShare {
    signing_nonce_commitment: SigningCommitment,
    user_signature: Vec<u8>,
    operator_commitments: OperatorCommitments,
}

impl SignedShare {
    #[must_use]
    pub fn into_signing_job(
        self,
        signing_public_key: &PublicKey,
        tx: &Transaction,
    ) -> pb::UserSignedTxSigningJob {
        pb::UserSignedTxSigningJob {
            signing_public_key: signing_public_key.serialize().to_vec(),
            raw_tx: bitcoin::consensus::serialize(tx),
            signing_nonce_commitment: Some(self.signing_nonce_commitment),
            user_signature: self.user_signature,
            signing_commitments: Some(pb::SigningCommitments {
                signing_commitments: self.operator_commitments,
            }),
            ..Default::default()
        }
    }

    #[must_use]
    pub fn into_input_signing_data(self) -> pb::InputSigningData {
        pb::InputSigningData {
            signing_nonce_commitment: Some(self.signing_nonce_commitment),
            user_signature: self.user_signature,
            signing_commitments: Some(pb::SigningCommitments {
                signing_commitments: self.operator_commitments,
            }),
        }
    }
}

/// Signs `sighash` with a nonce made for this signature alone.
pub async fn sign_share(
    signer: &Arc<dyn Signer>,
    sighash: &TapSighash,
    signing_key: &SecretSource,
    signing_public_key: &PublicKey,
    verifying_key: &PublicKey,
    operator_commitments: OperatorCommitments,
) -> Result<SignedShare, ServiceError> {
    let statechain_commitments = SigningResult::try_from(&pb::SigningResult {
        signing_nonce_commitments: operator_commitments.clone(),
        ..Default::default()
    })?
    .signing_commitments;
    let share = signer
        .commit_and_sign_frost(CommitAndSignFrostRequest {
            message: sighash.as_byte_array(),
            public_key: signing_public_key,
            private_key: signing_key,
            verifying_key,
            statechain_commitments,
            adaptor: None,
        })
        .await?;
    Ok(SignedShare {
        signing_nonce_commitment: share.commitments.try_into()?,
        user_signature: share.signature_share.serialize(),
        operator_commitments,
    })
}

#[cfg(test)]
pub(crate) mod testing;

#[cfg(test)]
mod tests;
