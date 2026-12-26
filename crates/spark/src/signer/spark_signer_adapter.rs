//! Default in-process [`SparkSigner`] implementation.
//!
//! `SparkSignerAdapter` wraps the low-level [`Signer`] trait and performs the
//! flow orchestration (key-tweak / Feldman split / ECIES / payload signing)
//! that used to live in the service layer. It reproduces the exact key
//! derivation we use today, so a wallet keyed by `DefaultSigner` produces
//! byte-identical keys whether it goes through this adapter or the old direct
//! `Signer` calls.

use std::collections::BTreeMap;
use std::sync::Arc;

use bitcoin::bip32::{ChildNumber, DerivationPath};
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::rand::thread_rng;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use frost_secp256k1_tr::Identifier;
use prost::Message as _;

#[allow(clippy::wildcard_imports)]
use super::spark_signer::*;
use super::{
    AggregateFrostRequest, CommitAndSignFrostRequest, CommittedFrostShare, FrostAdaptor,
    SecretSource, SignFrostRequest, Signer, SignerError, VerifiableSecretShare,
};
use crate::operator::rpc::spark as proto;
use crate::utils::frost::aggregate_frost;
use crate::utils::secret_sharing;
use crate::utils::tagged_hasher::TaggedHasher;

struct OperatorShares {
    statechain_commitments: BTreeMap<Identifier, frost_secp256k1_tr::round1::SigningCommitments>,
    statechain_signatures: BTreeMap<Identifier, frost_secp256k1_tr::round2::SignatureShare>,
    statechain_public_keys: BTreeMap<Identifier, PublicKey>,
}

/// Length of a Lightning payment preimage in bytes.
const PREIMAGE_LEN: usize = 32;

pub struct SparkSignerAdapter {
    signer: Arc<dyn Signer>,
    secp: Secp256k1<bitcoin::secp256k1::All>,
}

impl SparkSignerAdapter {
    pub fn new(signer: Arc<dyn Signer>) -> Self {
        Self {
            signer,
            secp: Secp256k1::new(),
        }
    }

    /// Maps a flow-level [`FrostDerivation`] onto the low-level signer's
    /// [`SecretSource`] derivation path, reproducing the current key derivation
    /// exactly.
    #[expect(clippy::unused_self)]
    fn secret_source_for(&self, derivation: &FrostDerivation) -> Result<SecretSource, SignerError> {
        match derivation {
            FrostDerivation::SigningLeaf { leaf_id } => {
                Ok(SecretSource::Derived(signing_path(leaf_id)?))
            }
            FrostDerivation::StaticDeposit { index } => {
                Ok(SecretSource::Derived(static_deposit_path(*index)?))
            }
            FrostDerivation::HtlcPreimage => Err(SignerError::Generic(
                "HtlcPreimage FROST derivation not yet supported by the default adapter"
                    .to_string(),
            )),
            FrostDerivation::Identity => Err(SignerError::Generic(
                "Identity FROST derivation not supported".to_string(),
            )),
        }
    }

    async fn start_commit_first(
        &self,
        derivation: &FrostDerivation,
        user_statement: &[u8],
    ) -> Result<
        (
            PublicKey,
            frost_secp256k1_tr::round1::SigningCommitments,
            bitcoin::secp256k1::ecdsa::Signature,
        ),
        SignerError,
    > {
        let private_key = self.secret_source_for(derivation)?;
        let signing_public_key = self.signer.public_key_from_secret(&private_key).await?;
        let nonce_commitment = self.signer.generate_random_signing_commitment().await?;
        let user_signature = self
            .signer
            .sign_message_ecdsa(&identity_path()?, user_statement)
            .await?;
        Ok((signing_public_key, nonce_commitment, user_signature))
    }

    async fn finish_commit_first(
        &self,
        derivation: &FrostDerivation,
        sighash: &[u8; 32],
        verifying_key: &PublicKey,
        nonce_commitment: &frost_secp256k1_tr::round1::SigningCommitments,
        operators: OperatorShares,
    ) -> Result<frost_secp256k1_tr::Signature, SignerError> {
        let OperatorShares {
            statechain_commitments,
            statechain_signatures,
            statechain_public_keys,
        } = operators;
        let private_key = self.secret_source_for(derivation)?;
        let aggregating_public_key = self.signer.public_key_from_secret(&private_key).await?;
        let user_signature = self
            .signer
            .sign_frost(SignFrostRequest {
                message: sighash,
                public_key: &aggregating_public_key,
                private_key: &private_key,
                verifying_key,
                self_nonce_commitment: nonce_commitment,
                statechain_commitments: statechain_commitments.clone(),
                adaptor: None,
            })
            .await?;

        aggregate_frost(AggregateFrostRequest {
            message: sighash,
            statechain_signatures,
            statechain_public_keys,
            verifying_key,
            statechain_commitments,
            self_commitment: nonce_commitment,
            public_key: &aggregating_public_key,
            self_signature: &user_signature,
            adaptor: None,
        })
    }

    /// Signs one FROST job: generates a fresh nonce commitment, derives the
    /// signing key, and produces the round-2 share.
    async fn sign_one_frost(
        &self,
        derivation: &FrostDerivation,
        sighash: &[u8; 32],
        verifying_key: &PublicKey,
        operator_commitments: BTreeMap<Identifier, frost_secp256k1_tr::round1::SigningCommitments>,
        adaptor: Option<FrostAdaptor>,
    ) -> Result<FrostShareResult, SignerError> {
        let private_key = self.secret_source_for(derivation)?;
        let public_key = self.signer.public_key_from_secret(&private_key).await?;
        let CommittedFrostShare {
            commitments,
            signature_share,
        } = self
            .signer
            .commit_and_sign_frost(CommitAndSignFrostRequest {
                message: sighash,
                public_key: &public_key,
                private_key: &private_key,
                verifying_key,
                statechain_commitments: operator_commitments,
                adaptor,
            })
            .await?;
        Ok(FrostShareResult {
            commitment: commitments,
            signature_share,
        })
    }

    /// ECIES-encrypts `data` to an operator's public key (BIP-340 uncompressed
    /// SEC1, matching the rest of the codebase).
    #[expect(clippy::unused_self)]
    fn encrypt_for_operator(
        &self,
        operator_public_key: &PublicKey,
        data: &[u8],
    ) -> Result<Vec<u8>, SignerError> {
        utils::ecies::encrypt(&operator_public_key.serialize_uncompressed(), data)
            .map_err(|e| SignerError::Generic(format!("ECIES encryption failed: {e}")))
    }

    /// Computes the per-operator public-key tweak shares for a Feldman split.
    fn pubkey_shares_tweak(
        &self,
        recipients: &[OperatorRecipient],
        shares: &[VerifiableSecretShare],
    ) -> Result<BTreeMap<String, Vec<u8>>, SignerError> {
        let mut pubkey_shares_tweak = BTreeMap::new();
        for recipient in recipients {
            let share = find_share(shares, recipient.id).ok_or_else(|| {
                SignerError::Generic(format!("Share not found for operator {}", recipient.id))
            })?;
            let pubkey_tweak = SecretKey::from_slice(&share.secret_share.share.to_bytes())
                .map_err(|_| SignerError::Generic("Invalid secret share".to_string()))?
                .public_key(&self.secp);
            pubkey_shares_tweak.insert(
                hex::encode(recipient.identifier.serialize()),
                pubkey_tweak.serialize().to_vec(),
            );
        }
        Ok(pubkey_shares_tweak)
    }

    fn proto_secret_share(share: &VerifiableSecretShare) -> proto::SecretShare {
        proto::SecretShare {
            secret_share: share.secret_share.share.to_bytes().to_vec(),
            proofs: share
                .proofs
                .iter()
                .map(|p| p.to_sec1_bytes().to_vec())
                .collect(),
        }
    }
}

/// Finds the Feldman share belonging to operator `operator_id` (share index is
/// `operator_id + 1`).
fn find_share(
    shares: &[VerifiableSecretShare],
    operator_id: usize,
) -> Option<&VerifiableSecretShare> {
    let target = k256::Scalar::from((operator_id.saturating_add(1)) as u64);
    shares.iter().find(|s| s.secret_share.index == target)
}

fn transfer_id_bytes(transfer_id: &crate::services::TransferId) -> Result<Vec<u8>, SignerError> {
    hex::decode(transfer_id.to_string().replace('-', ""))
        .map_err(|e| SignerError::Generic(format!("Failed to decode transfer ID: {e}")))
}

/// Derivation path for the leaf signing key derived from `leaf_id`: the `1'`
/// signing purpose followed by a hardened child from the id (sha256 of the id,
/// first 4 bytes mod 2^31).
pub fn signing_path(leaf_id: &crate::tree::TreeNodeId) -> Result<DerivationPath, SignerError> {
    let hash = sha256::Hash::hash(leaf_id.to_string().as_bytes());
    let u32_bytes: [u8; 4] = hash.as_byte_array()[..4]
        .try_into()
        .map_err(|_| SignerError::InvalidHash)?;
    let index = u32::from_be_bytes(u32_bytes) % 0x8000_0000;
    Ok(DerivationPath::from(vec![
        ChildNumber::from_hardened_idx(1).map_err(|_| SignerError::InvalidHash)?,
        ChildNumber::from_hardened_idx(index).map_err(|_| SignerError::InvalidHash)?,
    ]))
}

/// Derivation path for a static-deposit key at `index`: the `3'` static-deposit
/// purpose followed by the index as a hardened child.
fn static_deposit_path(index: u32) -> Result<DerivationPath, SignerError> {
    Ok(DerivationPath::from(vec![
        ChildNumber::from_hardened_idx(3)
            .map_err(|e| SignerError::Generic(format!("invalid static-deposit purpose: {e}")))?,
        ChildNumber::from_hardened_idx(index).map_err(|e| {
            SignerError::Generic(format!("failed to create child from {index}: {e}"))
        })?,
    ]))
}

/// Derivation path of the wallet identity / ECIES key: the `0'` child of the
/// account master. Identity signing and authentication use this key.
fn identity_path() -> Result<DerivationPath, SignerError> {
    Ok(DerivationPath::from(vec![
        ChildNumber::from_hardened_idx(0)
            .map_err(|e| SignerError::Generic(format!("invalid identity purpose: {e}")))?,
    ]))
}

#[macros::async_trait]
impl SparkSigner for SparkSignerAdapter {
    async fn get_identity_public_key(&self) -> Result<PublicKey, SignerError> {
        self.signer.derive_public_key(&identity_path()?).await
    }

    async fn get_public_key_for_leaf(
        &self,
        leaf_id: &crate::tree::TreeNodeId,
    ) -> Result<PublicKey, SignerError> {
        self.signer.derive_public_key(&signing_path(leaf_id)?).await
    }

    fn supports_adaptor_v2(&self) -> bool {
        true
    }

    fn supports_split_transfers(&self) -> bool {
        true
    }

    async fn get_static_deposit_public_key(&self, index: u32) -> Result<PublicKey, SignerError> {
        self.signer
            .derive_public_key(&static_deposit_path(index)?)
            .await
    }

    async fn sign_leaf_refund_spend(
        &self,
        leaf_id: &crate::tree::TreeNodeId,
        sighash: &[u8],
    ) -> Result<bitcoin::secp256k1::schnorr::Signature, SignerError> {
        let secret = SecretSource::Derived(signing_path(leaf_id)?);
        self.signer
            .sign_hash_schnorr_with_tweak(&secret, sighash, None)
            .await
    }

    async fn sign_authentication_challenge(
        &self,
        challenge: &[u8],
    ) -> Result<bitcoin::secp256k1::ecdsa::Signature, SignerError> {
        self.signer
            .sign_message_ecdsa(&identity_path()?, challenge)
            .await
    }

    async fn sign_message(
        &self,
        message: &[u8],
    ) -> Result<bitcoin::secp256k1::ecdsa::Signature, SignerError> {
        self.signer
            .sign_message_ecdsa(&identity_path()?, message)
            .await
    }

    async fn sign_frost(&self, jobs: Vec<FrostJob>) -> Result<Vec<FrostShareResult>, SignerError> {
        let mut results = Vec::with_capacity(jobs.len());
        for job in jobs {
            results.push(
                self.sign_one_frost(
                    &job.derivation,
                    &job.sighash,
                    &job.verifying_key,
                    job.operator_commitments,
                    job.adaptor,
                )
                .await?,
            );
        }
        Ok(results)
    }

    async fn prepare_transfer(
        &self,
        request: PrepareTransferRequest,
    ) -> Result<PreparedTransfer, SignerError> {
        let PrepareTransferRequest {
            transfer_id,
            leaves,
            operator_recipients,
            threshold,
        } = request;

        // Per-operator accumulator of this transfer's leaf key tweaks.
        let mut per_operator: BTreeMap<Identifier, Vec<proto::SendLeafKeyTweak>> = BTreeMap::new();
        let mut new_leaf_keys = Vec::with_capacity(leaves.len());

        for leaf in &leaves {
            let signing_key = SecretSource::Derived(signing_path(&leaf.signing_key.derived_from)?);
            let new_signing_key =
                SecretSource::Encrypted(self.signer.generate_random_secret().await?);

            new_leaf_keys.push(NewLeafKey {
                node_id: leaf.node.id.clone(),
                new_signing_public_key: self
                    .signer
                    .public_key_from_secret(&new_signing_key)
                    .await?,
            });

            // tweak = old - new
            let privkey_tweak = self
                .signer
                .subtract_secrets(&signing_key, &new_signing_key)
                .await?;
            let shares = self
                .signer
                .split_secret_with_proofs(&privkey_tweak, threshold, operator_recipients.len())
                .await?;
            let pubkey_shares_tweak = self.pubkey_shares_tweak(&operator_recipients, &shares)?;

            // The new leaf key, encrypted for the receiver to claim with.
            let secret_cipher = self
                .signer
                .encrypt_secret_for_receiver(&new_signing_key, &leaf.receiver_public_key)
                .await?;

            // Per-leaf signature: leaf_id || transfer_id || secret_cipher.
            let mut payload = Vec::new();
            payload.extend_from_slice(leaf.node.id.to_string().as_bytes());
            payload.extend_from_slice(transfer_id.to_string().as_bytes());
            payload.extend_from_slice(&secret_cipher);
            let signature = self
                .signer
                .sign_message_ecdsa(&identity_path()?, &payload)
                .await?;

            for recipient in &operator_recipients {
                let share = find_share(&shares, recipient.id).ok_or_else(|| {
                    SignerError::Generic(format!("Share not found for operator {}", recipient.id))
                })?;
                let tweak = proto::SendLeafKeyTweak {
                    leaf_id: leaf.node.id.to_string(),
                    secret_share_tweak: Some(Self::proto_secret_share(share)),
                    pubkey_shares_tweak: pubkey_shares_tweak.clone().into_iter().collect(),
                    secret_cipher: secret_cipher.clone(),
                    sig: Some(proto::send_leaf_key_tweak::Sig::Signature(
                        signature.serialize_compact().to_vec(),
                    )),
                    refund_signature: Vec::new(),
                    direct_refund_signature: Vec::new(),
                    direct_from_cpfp_refund_signature: Vec::new(),
                };
                per_operator
                    .entry(recipient.identifier)
                    .or_default()
                    .push(tweak);
            }
        }

        // ECIES-encrypt each operator's bundle of leaf key tweaks.
        let mut key_tweak_package: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut operator_packages = Vec::with_capacity(operator_recipients.len());
        for recipient in &operator_recipients {
            let leaves_to_send = per_operator
                .remove(&recipient.identifier)
                .unwrap_or_default();
            let proto_bytes = proto::SendLeafKeyTweaks { leaves_to_send }.encode_to_vec();
            let encrypted = self.encrypt_for_operator(&recipient.public_key, &proto_bytes)?;
            key_tweak_package.insert(
                hex::encode(recipient.identifier.serialize()),
                encrypted.clone(),
            );
            operator_packages.push(OperatorPackage {
                operator_identifier: recipient.identifier,
                encrypted_package: encrypted,
            });
        }

        // Transfer-package payload signature: tag || transfer_id || tweak map.
        let signing_payload = TaggedHasher::new(&["spark", "transfer", "signing payload"])
            .add_bytes(&transfer_id_bytes(&transfer_id)?)
            .add_map_string_to_bytes(&key_tweak_package)
            .signable_message();
        let transfer_user_signature = self
            .signer
            .sign_message_ecdsa(&identity_path()?, &signing_payload)
            .await?;

        Ok(PreparedTransfer {
            operator_packages,
            new_leaf_keys,
            transfer_user_signature,
        })
    }

    async fn prepare_claim(
        &self,
        request: PrepareClaimRequest,
    ) -> Result<PreparedClaim, SignerError> {
        let PrepareClaimRequest {
            transfer_id: _,
            sender_identity_public_key: _,
            leaves,
            operator_recipients,
            threshold,
        } = request;

        let mut per_operator: BTreeMap<Identifier, Vec<proto::ClaimLeafKeyTweak>> = BTreeMap::new();

        for leaf in &leaves {
            // Incoming leaf key (ECIES-encrypted to our identity key by the
            // sender) and the receiver's new derived key.
            let incoming_key = SecretSource::new_encrypted(leaf.leaf_key_ciphertext.clone());
            let new_signing_key = SecretSource::Derived(signing_path(&leaf.node.id)?);

            // tweak = incoming - new
            let privkey_tweak = self
                .signer
                .subtract_secrets(&incoming_key, &new_signing_key)
                .await?;
            let shares = self
                .signer
                .split_secret_with_proofs(&privkey_tweak, threshold, operator_recipients.len())
                .await?;
            let pubkey_shares_tweak = self.pubkey_shares_tweak(&operator_recipients, &shares)?;

            for recipient in &operator_recipients {
                let share = find_share(&shares, recipient.id).ok_or_else(|| {
                    SignerError::Generic(format!("Share not found for operator {}", recipient.id))
                })?;
                let tweak = proto::ClaimLeafKeyTweak {
                    leaf_id: leaf.node.id.to_string(),
                    secret_share_tweak: Some(Self::proto_secret_share(share)),
                    pubkey_shares_tweak: pubkey_shares_tweak.clone().into_iter().collect(),
                };
                per_operator
                    .entry(recipient.identifier)
                    .or_default()
                    .push(tweak);
            }
        }

        // ECIES-encrypt each operator's bundle of claim key tweaks. The
        // claim-package user signature is produced by the orchestration layer.
        let mut operator_packages = Vec::with_capacity(operator_recipients.len());
        for recipient in &operator_recipients {
            let leaves_to_receive = per_operator
                .remove(&recipient.identifier)
                .unwrap_or_default();
            let proto_bytes = proto::ClaimLeafKeyTweaks { leaves_to_receive }.encode_to_vec();
            let encrypted = self.encrypt_for_operator(&recipient.public_key, &proto_bytes)?;
            operator_packages.push(OperatorPackage {
                operator_identifier: recipient.identifier,
                encrypted_package: encrypted,
            });
        }

        Ok(PreparedClaim { operator_packages })
    }

    async fn prepare_lightning_receive(
        &self,
        request: PrepareLightningReceiveRequest,
    ) -> Result<PreparedLightningReceive, SignerError> {
        let PrepareLightningReceiveRequest {
            operator_recipients,
            threshold,
        } = request;

        // Generate a preimage in-process; only its hash leaves this method.
        let preimage: [u8; PREIMAGE_LEN] = {
            let mut rng = thread_rng();
            let sk = SecretKey::new(&mut rng);
            sk.secret_bytes()
        };
        let payment_hash = sha256::Hash::hash(&preimage).to_byte_array();

        let shares = secret_sharing::split_secret_with_proofs(
            &secret_sharing::from_bytes_to_scalar(&preimage)?,
            threshold as usize,
            operator_recipients.len(),
        )?;

        let mut operator_preimage_packages = Vec::with_capacity(operator_recipients.len());
        for recipient in &operator_recipients {
            let share = find_share(&shares, recipient.id).ok_or_else(|| {
                SignerError::Generic(format!("Share not found for operator {}", recipient.id))
            })?;
            let proto_bytes = Self::proto_secret_share(share).encode_to_vec();
            let encrypted = self.encrypt_for_operator(&recipient.public_key, &proto_bytes)?;
            operator_preimage_packages.push(OperatorPackage {
                operator_identifier: recipient.identifier,
                encrypted_package: encrypted,
            });
        }

        Ok(PreparedLightningReceive {
            payment_hash,
            operator_preimage_packages,
        })
    }

    async fn prepare_static_deposit(
        &self,
        request: PrepareStaticDepositRequest,
    ) -> Result<PreparedStaticDeposit, SignerError> {
        let PrepareStaticDepositRequest {
            index,
            ssp_public_key,
            frost_jobs,
        } = request;

        // Export the static-deposit secret (encrypted) to the SSP.
        let exported_secret = self
            .signer
            .encrypt_secret_for_receiver(
                &SecretSource::Derived(static_deposit_path(index)?),
                &ssp_public_key,
            )
            .await?;

        let frost_shares = self.sign_frost(frost_jobs).await?;

        Ok(PreparedStaticDeposit {
            exported_secret,
            frost_shares,
        })
    }

    async fn start_static_deposit_refund(
        &self,
        request: StartStaticDepositRefundRequest,
    ) -> Result<StartedStaticDepositRefund, SignerError> {
        let StartStaticDepositRefundRequest {
            index,
            user_statement,
        } = request;
        let (signing_public_key, nonce_commitment, user_signature) = self
            .start_commit_first(&FrostDerivation::StaticDeposit { index }, &user_statement)
            .await?;
        Ok(StartedStaticDepositRefund {
            signing_public_key,
            nonce_commitment,
            user_signature,
        })
    }

    async fn sign_static_deposit_refund(
        &self,
        request: SignStaticDepositRefundRequest,
    ) -> Result<frost_secp256k1_tr::Signature, SignerError> {
        let SignStaticDepositRefundRequest {
            index,
            sighash,
            verifying_key,
            nonce_commitment,
            statechain_commitments,
            statechain_signatures,
            statechain_public_keys,
        } = request;
        self.finish_commit_first(
            &FrostDerivation::StaticDeposit { index },
            &sighash,
            &verifying_key,
            &nonce_commitment,
            OperatorShares {
                statechain_commitments,
                statechain_signatures,
                statechain_public_keys,
            },
        )
        .await
    }

    async fn start_watchtower_exit_recovery(
        &self,
        request: StartWatchtowerExitRecoveryRequest,
    ) -> Result<StartedWatchtowerExitRecovery, SignerError> {
        let StartWatchtowerExitRecoveryRequest {
            leaf_id,
            user_statement,
        } = request;
        let (signing_public_key, nonce_commitment, user_signature) = self
            .start_commit_first(&FrostDerivation::SigningLeaf { leaf_id }, &user_statement)
            .await?;
        Ok(StartedWatchtowerExitRecovery {
            signing_public_key,
            nonce_commitment,
            user_signature,
        })
    }

    async fn sign_watchtower_exit_recovery(
        &self,
        request: SignWatchtowerExitRecoveryRequest,
    ) -> Result<frost_secp256k1_tr::Signature, SignerError> {
        let SignWatchtowerExitRecoveryRequest {
            leaf_id,
            sighash,
            verifying_key,
            nonce_commitment,
            statechain_commitments,
            statechain_signatures,
            statechain_public_keys,
        } = request;
        self.finish_commit_first(
            &FrostDerivation::SigningLeaf { leaf_id },
            &sighash,
            &verifying_key,
            &nonce_commitment,
            OperatorShares {
                statechain_commitments,
                statechain_signatures,
                statechain_public_keys,
            },
        )
        .await
    }

    async fn prepare_static_deposit_claim(
        &self,
        request: PrepareStaticDepositClaimRequest,
    ) -> Result<PreparedStaticDepositClaim, SignerError> {
        let PrepareStaticDepositClaimRequest {
            index,
            user_statement,
        } = request;

        // The SSP co-signs the claim, so it needs the static-deposit secret in
        // the clear (the exported/local-key path).
        let deposit_secret_key = self.signer.secret_key(&static_deposit_path(index)?).await?;
        let user_signature = self
            .signer
            .sign_message_ecdsa(&identity_path()?, &user_statement)
            .await?;

        Ok(PreparedStaticDepositClaim {
            deposit_secret_key,
            user_signature,
        })
    }

    async fn sign_spark_invoice(
        &self,
        request: SignSparkInvoiceRequest,
    ) -> Result<SignedSparkInvoice, SignerError> {
        let signature = self
            .signer
            .sign_hash_schnorr(&identity_path()?, &request.invoice_hash)
            .await?;
        Ok(SignedSparkInvoice { signature })
    }

    async fn prepare_token_transaction(
        &self,
        request: PrepareTokenTransactionRequest,
    ) -> Result<PreparedTokenTransaction, SignerError> {
        let signature = self
            .signer
            .sign_hash_schnorr(&identity_path()?, &request.digest)
            .await?;
        Ok(PreparedTokenTransaction { signature })
    }

    async fn sign_quote(&self, request: SignQuoteRequest) -> Result<SignedQuote, SignerError> {
        let digest = request
            .digest()
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        let signature = self
            .signer
            .sign_digest_ecdsa(&identity_path()?, &digest)
            .await?;
        Ok(SignedQuote { signature })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
    use frost_secp256k1_tr::Identifier;
    use macros::async_test_all;
    use prost::Message as _;

    use super::SparkSignerAdapter;
    use crate::operator::rpc::spark as proto;
    use crate::services::TransferId;
    use crate::signer::{
        LeafSigningKey, OperatorRecipient, PrepareTransferRequest, SignQuoteRequest, SparkSigner,
        TransferLeafInput, create_test_signer,
    };
    use crate::tree::TreeNodeId;
    use crate::tree::tests::create_test_tree_node;

    /// Operators whose identity keys the test holds, so it can open the
    /// packages the adapter encrypts to them.
    fn operators() -> Vec<(OperatorRecipient, SecretKey)> {
        let secp = Secp256k1::new();
        (0..3u8)
            .map(|id| {
                let secret = SecretKey::from_slice(&[id + 1; 32]).unwrap();
                let recipient = OperatorRecipient {
                    id: usize::from(id),
                    identifier: Identifier::try_from(u16::from(id) + 1).unwrap(),
                    public_key: PublicKey::from_secret_key(&secp, &secret),
                };
                (recipient, secret)
            })
            .collect()
    }

    /// Sends one leaf held under the key derived from `held_under`, and returns
    /// the leaf's key tweak as each operator reads it (the public key of the
    /// split secret, `proofs[0]`), plus the new key it tweaks towards.
    async fn tweak_seen_by_operators(
        adapter: &SparkSignerAdapter,
        node_id: &str,
        held_under: &TreeNodeId,
    ) -> (Vec<PublicKey>, PublicKey) {
        let operators = operators();
        let prepared = adapter
            .prepare_transfer(PrepareTransferRequest {
                transfer_id: TransferId::generate(),
                leaves: vec![TransferLeafInput {
                    node: create_test_tree_node(node_id, 1_000),
                    new_leaf_id: TreeNodeId::generate(),
                    signing_key: LeafSigningKey {
                        derived_from: held_under.clone(),
                    },
                    receiver_public_key: adapter.get_identity_public_key().await.unwrap(),
                }],
                operator_recipients: operators.iter().map(|(r, _)| r.clone()).collect(),
                threshold: 2,
            })
            .await
            .unwrap();

        let new_key = prepared.new_leaf_keys[0].new_signing_public_key;

        let mut tweaks = Vec::new();
        for (recipient, secret) in &operators {
            let package = prepared
                .operator_packages
                .iter()
                .find(|p| p.operator_identifier == recipient.identifier)
                .expect("a package for every operator");
            let plain = utils::ecies::decrypt(&secret.secret_bytes(), &package.encrypted_package)
                .expect("the package opens with the operator's key");
            let leaves = proto::SendLeafKeyTweaks::decode(plain.as_slice())
                .unwrap()
                .leaves_to_send;
            assert_eq!(leaves.len(), 1);
            assert_eq!(
                leaves[0].leaf_id, node_id,
                "the operators know the leaf by its node id"
            );
            let proofs = &leaves[0].secret_share_tweak.as_ref().unwrap().proofs;
            tweaks.push(PublicKey::from_slice(&proofs[0]).unwrap());
        }
        (tweaks, new_key)
    }

    /// A leaf held under a key derived from another id is tweaked away from that
    /// key: the operators' view of the tweak plus the new key adds back up to
    /// it, not to the key derived from the node id.
    #[async_test_all]
    async fn a_transfer_tweaks_away_from_the_key_the_leaf_is_held_under() {
        let adapter = SparkSignerAdapter::new(Arc::new(create_test_signer()));
        let held_under = TreeNodeId::generate();
        let held_key = adapter.get_public_key_for_leaf(&held_under).await.unwrap();
        let node_key = adapter
            .get_public_key_for_leaf(&"leaf".parse().unwrap())
            .await
            .unwrap();

        let (tweaks, new_key) = tweak_seen_by_operators(&adapter, "leaf", &held_under).await;

        for tweak in tweaks {
            let old_key = tweak.combine(&new_key).unwrap();
            assert_eq!(old_key, held_key);
            assert_ne!(old_key, node_key);
        }
    }

    /// A leaf held under the key derived from its own node id, as every leaf a
    /// wallet receives is, is tweaked away from that key.
    #[async_test_all]
    async fn a_transfer_of_a_received_leaf_tweaks_away_from_its_node_id_key() {
        let adapter = SparkSignerAdapter::new(Arc::new(create_test_signer()));
        let node_id: TreeNodeId = "leaf".parse().unwrap();
        let node_key = adapter.get_public_key_for_leaf(&node_id).await.unwrap();

        let (tweaks, new_key) = tweak_seen_by_operators(&adapter, "leaf", &node_id).await;

        for tweak in tweaks {
            assert_eq!(tweak.combine(&new_key).unwrap(), node_key);
        }
    }

    #[cfg(feature = "quotes")]
    fn test_manifest() -> Vec<u8> {
        let key = |seed: u8| {
            SecretKey::from_slice(&[seed; 32])
                .unwrap()
                .public_key(&Secp256k1::new())
                .serialize()
                .to_vec()
        };
        proto::TransferManifest {
            version: 1,
            transfer_id: "0197f9a0-0000-7000-8000-000000000001".to_string(),
            network: proto::Network::Regtest.into(),
            edges: vec![proto::ManifestEdge {
                sender_identity_public_key: key(0x51),
                receiver_identity_public_key: key(0x52),
                amount: Some(proto::ManifestAmount {
                    amount: Some(proto::manifest_amount::Amount::Sats(1_000)),
                }),
            }],
            ..Default::default()
        }
        .encode_to_vec()
    }

    /// The signer signs the digest it derives from the quote, low-S and
    /// unhashed, so it verifies the way the operators and the SSP check it.
    #[cfg(feature = "quotes")]
    #[async_test_all]
    async fn a_quote_is_signed_over_the_digest_derived_from_it() {
        let adapter = SparkSignerAdapter::new(Arc::new(create_test_signer()));
        let identity = adapter.get_identity_public_key().await.unwrap();
        for request in [
            SignQuoteRequest::TransferManifest {
                serialized_manifest: test_manifest(),
            },
            SignQuoteRequest::ReceiveAttestation {
                serialized_manifest: test_manifest(),
                payment_hash: [7; 32],
            },
        ] {
            let signed = adapter.sign_quote(request.clone()).await.unwrap();
            crate::quote::verify_identity_signature(
                &request.digest().unwrap(),
                &signed.signature.serialize_der(),
                &identity,
            )
            .unwrap();

            let mut normalized = signed.signature;
            normalized.normalize_s();
            assert_eq!(normalized, signed.signature, "the signature is low-S");
        }
    }

    #[async_test_all]
    async fn a_quote_that_is_not_a_manifest_is_refused() {
        let adapter = SparkSignerAdapter::new(Arc::new(create_test_signer()));
        let result = adapter
            .sign_quote(SignQuoteRequest::TransferManifest {
                serialized_manifest: vec![0x5a; 32],
            })
            .await;
        assert!(result.is_err());
    }

    /// One transfer can pay several receivers: each leaf's new key is encrypted
    /// for its own receiver, so each of them, and only it, can claim the leaf.
    #[async_test_all]
    async fn each_leaf_is_encrypted_for_its_own_receiver() {
        let adapter = SparkSignerAdapter::new(Arc::new(create_test_signer()));
        let operators = operators();
        let secp = Secp256k1::new();
        let receivers: Vec<SecretKey> = [0x41u8, 0x42]
            .iter()
            .map(|seed| SecretKey::from_slice(&[*seed; 32]).unwrap())
            .collect();
        let leaves: Vec<TransferLeafInput> = ["leaf-a", "leaf-b"]
            .iter()
            .zip(&receivers)
            .map(|(node_id, receiver)| TransferLeafInput {
                node: create_test_tree_node(node_id, 1_000),
                new_leaf_id: TreeNodeId::generate(),
                signing_key: LeafSigningKey {
                    derived_from: TreeNodeId::generate(),
                },
                receiver_public_key: receiver.public_key(&secp),
            })
            .collect();

        let prepared = adapter
            .prepare_transfer(PrepareTransferRequest {
                transfer_id: TransferId::generate(),
                leaves: leaves.clone(),
                operator_recipients: operators.iter().map(|(r, _)| r.clone()).collect(),
                threshold: 2,
            })
            .await
            .unwrap();

        let (recipient, operator_secret) = &operators[0];
        let package = prepared
            .operator_packages
            .iter()
            .find(|p| p.operator_identifier == recipient.identifier)
            .unwrap();
        let plain =
            ::utils::ecies::decrypt(&operator_secret.secret_bytes(), &package.encrypted_package)
                .unwrap();
        let tweaks = proto::SendLeafKeyTweaks::decode(plain.as_slice())
            .unwrap()
            .leaves_to_send;
        for (leaf, receiver) in leaves.iter().zip(&receivers) {
            let tweak = tweaks
                .iter()
                .find(|t| t.leaf_id == leaf.node.id.to_string())
                .unwrap();
            let new_key = ::utils::ecies::decrypt(&receiver.secret_bytes(), &tweak.secret_cipher)
                .expect("the leaf's own receiver opens its key");
            let expected = prepared
                .new_leaf_keys
                .iter()
                .find(|k| k.node_id == leaf.node.id)
                .unwrap()
                .new_signing_public_key;
            assert_eq!(
                SecretKey::from_slice(&new_key).unwrap().public_key(&secp),
                expected
            );
            let other = receivers.iter().find(|r| *r != receiver).unwrap();
            assert!(::utils::ecies::decrypt(&other.secret_bytes(), &tweak.secret_cipher).is_err());
        }
    }
}
