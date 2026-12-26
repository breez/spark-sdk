//! Default in-process implementation of [`ExternalSparkSigner`].
//!
//! Backs the foreign Spark-signing trait with the same in-process signer the
//! seed path uses, converting between the FFI mirror types and the native
//! `spark_wallet` types per call. Created via
//! [`default_external_signers`](crate::default_external_signers); also serves
//! as the reference for integrators implementing the trait themselves.

use std::collections::BTreeMap;
use std::sync::Arc;

use frost_secp256k1_tr::{Identifier, round1::SigningCommitments, round2::SignatureShare};

use crate::error::SignerError;
use crate::signer::external_spark::ExternalSparkSigner;
use crate::signer::external_spark_types::{
    ExternalFrostJob, ExternalFrostShareResult, ExternalNewLeafKey, ExternalOperatorPackage,
    ExternalOperatorRecipient, ExternalPrepareClaimRequest, ExternalPrepareLightningReceiveRequest,
    ExternalPrepareStaticDepositClaimRequest, ExternalPrepareStaticDepositRequest,
    ExternalPrepareTokenTransactionRequest, ExternalPrepareTransferRequest, ExternalPreparedClaim,
    ExternalPreparedLightningReceive, ExternalPreparedStaticDeposit,
    ExternalPreparedStaticDepositClaim, ExternalPreparedTokenTransaction, ExternalPreparedTransfer,
    ExternalSignQuoteRequest, ExternalSignSparkInvoiceRequest,
    ExternalSignStaticDepositRefundRequest, ExternalSignWatchtowerExitRecoveryRequest,
    ExternalSignedQuote, ExternalSignedSparkInvoice, ExternalSparkInvoiceKind,
    ExternalStartStaticDepositRefundRequest, ExternalStartWatchtowerExitRecoveryRequest,
    ExternalStartedStaticDepositRefund, ExternalStartedWatchtowerExitRecovery,
    ExternalTokenTransactionKind, ExternalTransferLeafInput,
};
use crate::signer::external_types::{
    EcdsaSignatureBytes, ExternalFrostCommitments, ExternalFrostSignature, ExternalTreeNodeId,
    IdentifierCommitmentPair, IdentifierPublicKeyPair, IdentifierSignaturePair, PublicKeyBytes,
    SchnorrSignatureBytes, SecretBytes,
};
use crate::{Network, SdkError, Seed};
use spark_wallet::{
    ClaimLeafInput, DefaultSigner, PrepareClaimRequest, PrepareLightningReceiveRequest,
    PrepareStaticDepositClaimRequest, PrepareStaticDepositRequest, PrepareTokenTransactionRequest,
    PrepareTransferRequest, SignSparkInvoiceRequest, SignStaticDepositRefundRequest,
    SignWatchtowerExitRecoveryRequest, SigningKeyshare, SparkInvoiceKind, SparkSigner,
    SparkSignerAdapter, StartStaticDepositRefundRequest, StartWatchtowerExitRecoveryRequest,
    TokenTransactionKind, TransferLeafInput, TreeNode, TreeNodeId, TreeNodeStatus,
};

/// Default `ExternalSparkSigner` backed by the in-process `DefaultSigner`.
pub struct DefaultExternalSparkSigner {
    inner: SparkSignerAdapter,
}

impl DefaultExternalSparkSigner {
    /// Creates the signer from a mnemonic, deriving the same keys as the
    /// seed-based connect path.
    pub fn new(
        mnemonic: String,
        passphrase: Option<String>,
        network: Network,
        account_number: Option<u32>,
    ) -> Result<Self, SdkError> {
        let seed_bytes = Seed::Mnemonic {
            mnemonic,
            passphrase,
        }
        .to_bytes()?;
        let master = spark_wallet::account_master_key(&seed_bytes, network.into(), account_number)
            .map_err(|e| SdkError::Generic(e.to_string()))?;
        Ok(Self {
            inner: SparkSignerAdapter::new(Arc::new(DefaultSigner::from_master(master))),
        })
    }
}

fn err(e: impl std::fmt::Display) -> SignerError {
    SignerError::Generic(e.to_string())
}

fn hash_32(bytes: &[u8], what: &str) -> Result<[u8; 32], SignerError> {
    bytes
        .try_into()
        .map_err(|_| SignerError::Generic(format!("{what} must be 32 bytes")))
}

fn public_key(bytes: &[u8]) -> Result<bitcoin::secp256k1::PublicKey, SignerError> {
    bitcoin::secp256k1::PublicKey::from_slice(bytes).map_err(err)
}

type OperatorShares = (
    BTreeMap<Identifier, SigningCommitments>,
    BTreeMap<Identifier, SignatureShare>,
    BTreeMap<Identifier, bitcoin::secp256k1::PublicKey>,
);

fn operator_shares(
    commitments: &[IdentifierCommitmentPair],
    signatures: &[IdentifierSignaturePair],
    public_keys: &[IdentifierPublicKeyPair],
) -> Result<OperatorShares, SignerError> {
    let commitments = commitments
        .iter()
        .map(|p| {
            Ok((
                p.identifier.to_identifier().map_err(err)?,
                p.commitment.to_signing_commitments().map_err(err)?,
            ))
        })
        .collect::<Result<_, SignerError>>()?;
    let signatures = signatures
        .iter()
        .map(|p| {
            Ok((
                p.identifier.to_identifier().map_err(err)?,
                p.signature.to_signature_share().map_err(err)?,
            ))
        })
        .collect::<Result<_, SignerError>>()?;
    let public_keys = public_keys
        .iter()
        .map(|p| {
            Ok((
                p.identifier.to_identifier().map_err(err)?,
                public_key(&p.public_key)?,
            ))
        })
        .collect::<Result<_, SignerError>>()?;
    Ok((commitments, signatures, public_keys))
}

/// The native leaf inputs carry a full `TreeNode` so policy-enforcing signers
/// can inspect it, but the external request conveys only the leaf's id, which is
/// all of the node the in-process signer consults. The remaining fields are
/// placeholders.
#[expect(clippy::expect_used, reason = "a constant key that parses")]
fn node_with_id(id: TreeNodeId) -> TreeNode {
    let placeholder_key =
        bitcoin::secp256k1::PublicKey::from_slice(&[2; 33]).expect("valid placeholder public key");
    TreeNode {
        id,
        tree_id: String::new(),
        value: 0,
        parent_node_id: None,
        node_tx: bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: vec![],
            output: vec![],
        },
        refund_tx: None,
        direct_tx: None,
        direct_refund_tx: None,
        direct_from_cpfp_refund_tx: None,
        vout: 0,
        verifying_public_key: placeholder_key,
        owner_identity_public_key: None,
        signing_keyshare: SigningKeyshare {
            owner_identifiers: vec![],
            threshold: 0,
            public_key: placeholder_key,
        },
        status: TreeNodeStatus::Available,
    }
}

impl TryFrom<&ExternalTransferLeafInput> for TransferLeafInput {
    type Error = SignerError;

    fn try_from(leaf: &ExternalTransferLeafInput) -> Result<Self, Self::Error> {
        Ok(TransferLeafInput {
            node: node_with_id(leaf.node_id.to_tree_node_id().map_err(err)?),
            new_leaf_id: leaf.new_leaf_id.to_tree_node_id().map_err(err)?,
            signing_key: leaf.signing_key.to_leaf_signing_key().map_err(err)?,
            receiver_public_key: public_key(&leaf.receiver_public_key)?,
        })
    }
}

fn operator_recipients(
    recipients: &[ExternalOperatorRecipient],
) -> Result<Vec<spark_wallet::OperatorRecipient>, SignerError> {
    recipients
        .iter()
        .map(|r| r.to_operator_recipient().map_err(err))
        .collect()
}

fn operator_packages(
    packages: &[spark_wallet::OperatorPackage],
) -> Result<Vec<ExternalOperatorPackage>, SignerError> {
    packages
        .iter()
        .map(|p| ExternalOperatorPackage::from_operator_package(p).map_err(err))
        .collect()
}

#[macros::async_trait]
impl ExternalSparkSigner for DefaultExternalSparkSigner {
    async fn get_identity_public_key(&self) -> Result<PublicKeyBytes, SignerError> {
        let pk = self.inner.get_identity_public_key().await.map_err(err)?;
        Ok(PublicKeyBytes::from_public_key(&pk))
    }

    async fn get_public_key_for_leaf(
        &self,
        leaf_id: ExternalTreeNodeId,
    ) -> Result<PublicKeyBytes, SignerError> {
        let id = leaf_id.to_tree_node_id().map_err(err)?;
        let pk = self.inner.get_public_key_for_leaf(&id).await.map_err(err)?;
        Ok(PublicKeyBytes::from_public_key(&pk))
    }

    fn supports_adaptor_v2(&self) -> bool {
        self.inner.supports_adaptor_v2()
    }

    fn supports_split_transfers(&self) -> bool {
        self.inner.supports_split_transfers()
    }

    async fn get_static_deposit_public_key(
        &self,
        index: u32,
    ) -> Result<PublicKeyBytes, SignerError> {
        let pk = self
            .inner
            .get_static_deposit_public_key(index)
            .await
            .map_err(err)?;
        Ok(PublicKeyBytes::from_public_key(&pk))
    }

    async fn sign_authentication_challenge(
        &self,
        challenge: Vec<u8>,
    ) -> Result<EcdsaSignatureBytes, SignerError> {
        let sig = self
            .inner
            .sign_authentication_challenge(&challenge)
            .await
            .map_err(err)?;
        Ok(EcdsaSignatureBytes::from_signature(&sig))
    }

    async fn sign_message(&self, message: Vec<u8>) -> Result<EcdsaSignatureBytes, SignerError> {
        let sig = self.inner.sign_message(&message).await.map_err(err)?;
        Ok(EcdsaSignatureBytes::from_signature(&sig))
    }

    async fn sign_leaf_refund_spend(
        &self,
        leaf_id: ExternalTreeNodeId,
        sighash: Vec<u8>,
    ) -> Result<SchnorrSignatureBytes, SignerError> {
        let id = leaf_id.to_tree_node_id().map_err(err)?;
        let sig = self
            .inner
            .sign_leaf_refund_spend(&id, &sighash)
            .await
            .map_err(err)?;
        Ok(SchnorrSignatureBytes::from_signature(&sig))
    }

    async fn sign_frost(
        &self,
        jobs: Vec<ExternalFrostJob>,
    ) -> Result<Vec<ExternalFrostShareResult>, SignerError> {
        let native_jobs = jobs
            .iter()
            .map(|j| j.to_frost_job().map_err(err))
            .collect::<Result<Vec<_>, _>>()?;
        let results = self.inner.sign_frost(native_jobs).await.map_err(err)?;
        results
            .iter()
            .map(|r| ExternalFrostShareResult::from_frost_share_result(r).map_err(err))
            .collect()
    }

    async fn prepare_transfer(
        &self,
        request: ExternalPrepareTransferRequest,
    ) -> Result<ExternalPreparedTransfer, SignerError> {
        let native_request = PrepareTransferRequest {
            transfer_id: request.transfer_id.parse().map_err(err)?,
            leaves: request
                .leaves
                .iter()
                .map(TransferLeafInput::try_from)
                .collect::<Result<Vec<_>, SignerError>>()?,
            operator_recipients: operator_recipients(&request.operator_recipients)?,
            threshold: request.threshold,
        };
        let prepared = self
            .inner
            .prepare_transfer(native_request)
            .await
            .map_err(err)?;
        Ok(ExternalPreparedTransfer {
            operator_packages: operator_packages(&prepared.operator_packages)?,
            new_leaf_keys: prepared
                .new_leaf_keys
                .iter()
                .map(|k| {
                    Ok(ExternalNewLeafKey {
                        node_id: ExternalTreeNodeId::from_tree_node_id(&k.node_id).map_err(err)?,
                        new_signing_public_key: k.new_signing_public_key.serialize().to_vec(),
                    })
                })
                .collect::<Result<Vec<_>, SignerError>>()?,
            transfer_user_signature: EcdsaSignatureBytes::from_signature(
                &prepared.transfer_user_signature,
            ),
        })
    }

    async fn prepare_claim(
        &self,
        request: ExternalPrepareClaimRequest,
    ) -> Result<ExternalPreparedClaim, SignerError> {
        let native_request = PrepareClaimRequest {
            transfer_id: request.transfer_id.parse().map_err(err)?,
            sender_identity_public_key: public_key(&request.sender_identity_public_key)?,
            leaves: request
                .leaves
                .iter()
                .map(|l| {
                    Ok(ClaimLeafInput {
                        node: node_with_id(l.node_id.to_tree_node_id().map_err(err)?),
                        sender_signature: l.sender_signature.clone(),
                        leaf_key_ciphertext: l.leaf_key_ciphertext.clone(),
                    })
                })
                .collect::<Result<Vec<_>, SignerError>>()?,
            operator_recipients: operator_recipients(&request.operator_recipients)?,
            threshold: request.threshold,
        };
        let prepared = self
            .inner
            .prepare_claim(native_request)
            .await
            .map_err(err)?;
        Ok(ExternalPreparedClaim {
            operator_packages: operator_packages(&prepared.operator_packages)?,
        })
    }

    async fn prepare_lightning_receive(
        &self,
        request: ExternalPrepareLightningReceiveRequest,
    ) -> Result<ExternalPreparedLightningReceive, SignerError> {
        let native_request = PrepareLightningReceiveRequest {
            operator_recipients: operator_recipients(&request.operator_recipients)?,
            threshold: request.threshold,
        };
        let prepared = self
            .inner
            .prepare_lightning_receive(native_request)
            .await
            .map_err(err)?;
        Ok(ExternalPreparedLightningReceive {
            payment_hash: prepared.payment_hash.to_vec(),
            operator_preimage_packages: operator_packages(&prepared.operator_preimage_packages)?,
        })
    }

    async fn prepare_static_deposit(
        &self,
        request: ExternalPrepareStaticDepositRequest,
    ) -> Result<ExternalPreparedStaticDeposit, SignerError> {
        let native_request = PrepareStaticDepositRequest {
            index: request.index,
            ssp_public_key: public_key(&request.ssp_public_key)?,
            frost_jobs: request
                .frost_jobs
                .iter()
                .map(|j| j.to_frost_job().map_err(err))
                .collect::<Result<Vec<_>, _>>()?,
        };
        let prepared = self
            .inner
            .prepare_static_deposit(native_request)
            .await
            .map_err(err)?;
        Ok(ExternalPreparedStaticDeposit {
            exported_secret: prepared.exported_secret,
            frost_shares: prepared
                .frost_shares
                .iter()
                .map(|r| ExternalFrostShareResult::from_frost_share_result(r).map_err(err))
                .collect::<Result<Vec<_>, _>>()?,
        })
    }

    async fn start_static_deposit_refund(
        &self,
        request: ExternalStartStaticDepositRefundRequest,
    ) -> Result<ExternalStartedStaticDepositRefund, SignerError> {
        let started = self
            .inner
            .start_static_deposit_refund(StartStaticDepositRefundRequest {
                index: request.index,
                user_statement: request.user_statement,
            })
            .await
            .map_err(err)?;
        Ok(ExternalStartedStaticDepositRefund {
            signing_public_key: started.signing_public_key.serialize().to_vec(),
            nonce_commitment: ExternalFrostCommitments::from_frost_commitments(
                &started.nonce_commitment,
            )
            .map_err(err)?,
            user_signature: EcdsaSignatureBytes::from_signature(&started.user_signature),
        })
    }

    async fn sign_static_deposit_refund(
        &self,
        request: ExternalSignStaticDepositRefundRequest,
    ) -> Result<ExternalFrostSignature, SignerError> {
        let (statechain_commitments, statechain_signatures, statechain_public_keys) =
            operator_shares(
                &request.statechain_commitments,
                &request.statechain_signatures,
                &request.statechain_public_keys,
            )?;
        let signature = self
            .inner
            .sign_static_deposit_refund(SignStaticDepositRefundRequest {
                index: request.index,
                sighash: hash_32(&request.sighash, "refund sighash")?,
                verifying_key: public_key(&request.verifying_key)?,
                nonce_commitment: request
                    .nonce_commitment
                    .to_frost_commitments()
                    .map_err(err)?,
                statechain_commitments,
                statechain_signatures,
                statechain_public_keys,
            })
            .await
            .map_err(err)?;
        ExternalFrostSignature::from_frost_signature(&signature).map_err(err)
    }

    async fn start_watchtower_exit_recovery(
        &self,
        request: ExternalStartWatchtowerExitRecoveryRequest,
    ) -> Result<ExternalStartedWatchtowerExitRecovery, SignerError> {
        let started = self
            .inner
            .start_watchtower_exit_recovery(StartWatchtowerExitRecoveryRequest {
                leaf_id: request.leaf_id.to_tree_node_id().map_err(err)?,
                user_statement: request.user_statement,
            })
            .await
            .map_err(err)?;
        Ok(ExternalStartedWatchtowerExitRecovery {
            signing_public_key: started.signing_public_key.serialize().to_vec(),
            nonce_commitment: ExternalFrostCommitments::from_frost_commitments(
                &started.nonce_commitment,
            )
            .map_err(err)?,
            user_signature: EcdsaSignatureBytes::from_signature(&started.user_signature),
        })
    }

    async fn sign_watchtower_exit_recovery(
        &self,
        request: ExternalSignWatchtowerExitRecoveryRequest,
    ) -> Result<ExternalFrostSignature, SignerError> {
        let (statechain_commitments, statechain_signatures, statechain_public_keys) =
            operator_shares(
                &request.statechain_commitments,
                &request.statechain_signatures,
                &request.statechain_public_keys,
            )?;
        let signature = self
            .inner
            .sign_watchtower_exit_recovery(SignWatchtowerExitRecoveryRequest {
                leaf_id: request.leaf_id.to_tree_node_id().map_err(err)?,
                sighash: hash_32(&request.sighash, "recovery sighash")?,
                verifying_key: public_key(&request.verifying_key)?,
                nonce_commitment: request
                    .nonce_commitment
                    .to_frost_commitments()
                    .map_err(err)?,
                statechain_commitments,
                statechain_signatures,
                statechain_public_keys,
            })
            .await
            .map_err(err)?;
        ExternalFrostSignature::from_frost_signature(&signature).map_err(err)
    }

    async fn sign_spark_invoice(
        &self,
        request: ExternalSignSparkInvoiceRequest,
    ) -> Result<ExternalSignedSparkInvoice, SignerError> {
        let signed = self
            .inner
            .sign_spark_invoice(SignSparkInvoiceRequest {
                kind: match request.kind {
                    ExternalSparkInvoiceKind::Sats => SparkInvoiceKind::Sats,
                    ExternalSparkInvoiceKind::Tokens => SparkInvoiceKind::Tokens,
                },
                invoice_hash: hash_32(&request.invoice_hash, "invoice hash")?,
            })
            .await
            .map_err(err)?;
        Ok(ExternalSignedSparkInvoice {
            signature: SchnorrSignatureBytes::from_signature(&signed.signature),
        })
    }

    async fn prepare_token_transaction(
        &self,
        request: ExternalPrepareTokenTransactionRequest,
    ) -> Result<ExternalPreparedTokenTransaction, SignerError> {
        let prepared = self
            .inner
            .prepare_token_transaction(PrepareTokenTransactionRequest {
                kind: match request.kind {
                    ExternalTokenTransactionKind::Freeze => TokenTransactionKind::Freeze,
                    ExternalTokenTransactionKind::Partial => TokenTransactionKind::Partial,
                    ExternalTokenTransactionKind::Final => TokenTransactionKind::Final,
                    ExternalTokenTransactionKind::AllowanceGrant => {
                        TokenTransactionKind::AllowanceGrant
                    }
                    ExternalTokenTransactionKind::AllowanceRevoke => {
                        TokenTransactionKind::AllowanceRevoke
                    }
                    ExternalTokenTransactionKind::AllowanceSpend => {
                        TokenTransactionKind::AllowanceSpend
                    }
                },
                digest: hash_32(&request.digest, "token transaction digest")?,
            })
            .await
            .map_err(err)?;
        Ok(ExternalPreparedTokenTransaction {
            signature: SchnorrSignatureBytes::from_signature(&prepared.signature),
        })
    }

    async fn prepare_static_deposit_claim(
        &self,
        request: ExternalPrepareStaticDepositClaimRequest,
    ) -> Result<ExternalPreparedStaticDepositClaim, SignerError> {
        let prepared = self
            .inner
            .prepare_static_deposit_claim(PrepareStaticDepositClaimRequest {
                index: request.index,
                user_statement: request.user_statement,
            })
            .await
            .map_err(err)?;
        Ok(ExternalPreparedStaticDepositClaim {
            deposit_secret_key: SecretBytes::from_secret_key(&prepared.deposit_secret_key),
            user_signature: EcdsaSignatureBytes::from_signature(&prepared.user_signature),
        })
    }

    async fn sign_quote(
        &self,
        request: ExternalSignQuoteRequest,
    ) -> Result<ExternalSignedQuote, SignerError> {
        let signed = self
            .inner
            .sign_quote(request.to_sign_quote_request().map_err(err)?)
            .await
            .map_err(err)?;
        Ok(ExternalSignedQuote {
            signature: EcdsaSignatureBytes::from_signature(&signed.signature),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use bitcoin::hashes::{Hash, sha256};
    use bitcoin::key::TapTweak;
    use bitcoin::secp256k1::rand::thread_rng;
    use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, SecretKey, schnorr};
    use frost_secp256k1_tr::keys::{KeyPackage, SigningShare, VerifyingShare};
    use frost_secp256k1_tr::{Identifier, SigningPackage, VerifyingKey};
    use spark_wallet::{
        DefaultSigner, LeafSigningKey, PrepareTransferRequest, SignQuoteRequest,
        SignWatchtowerExitRecoveryRequest, SparkSigner, SparkSignerAdapter,
        StartWatchtowerExitRecoveryRequest, TransferId, TransferLeafInput, TreeNodeId,
    };

    use super::{DefaultExternalSparkSigner, node_with_id};
    use crate::signer::external_spark_types::{
        ExternalLeafSigningKey, ExternalPrepareTransferRequest, ExternalSignedQuote,
        ExternalTransferLeafInput,
    };
    use crate::signer::external_types::EcdsaSignatureBytes;
    use crate::signer::{ExternalSparkSigner, ExternalSparkSignerAdapter};
    use crate::{Network, Seed};

    const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                            abandon abandon abandon about";

    /// One operator standing in for the statechain: its key adds to the user's
    /// leaf key, and its share carries the taproot tweak, as the operators' does.
    struct Operator {
        identifier: Identifier,
        secret: SecretKey,
    }

    impl Operator {
        fn public_key(&self) -> PublicKey {
            self.secret.public_key(&Secp256k1::new())
        }

        fn sign(
            &self,
            signing_package: &SigningPackage,
            nonces: &frost_secp256k1_tr::round1::SigningNonces,
            verifying_key: &PublicKey,
        ) -> frost_secp256k1_tr::round2::SignatureShare {
            let key_package = KeyPackage::new(
                self.identifier,
                SigningShare::deserialize(&self.secret.secret_bytes()).unwrap(),
                VerifyingShare::deserialize(&self.public_key().serialize()).unwrap(),
                VerifyingKey::deserialize(&verifying_key.serialize()).unwrap(),
                1,
            );
            frost_secp256k1_tr::round2::sign_with_tweak(
                signing_package,
                nonces,
                &key_package,
                Some(&[]),
            )
            .unwrap()
        }
    }

    async fn assert_recovery_round_signs(signer: &dyn SparkSigner) {
        let secp = Secp256k1::new();
        let leaf_id = TreeNodeId::generate();
        let sighash = [7u8; 32];
        let statement = b"statement".to_vec();
        let started = signer
            .start_watchtower_exit_recovery(StartWatchtowerExitRecoveryRequest {
                leaf_id: leaf_id.clone(),
                user_statement: statement.clone(),
            })
            .await
            .unwrap();
        secp.verify_ecdsa(
            &Message::from_digest(sha256::Hash::hash(&statement).to_byte_array()),
            &started.user_signature,
            &signer.get_identity_public_key().await.unwrap(),
        )
        .expect("the statement is signed with the identity key");

        let operator = Operator {
            identifier: Identifier::derive(b"operator").unwrap(),
            secret: SecretKey::from_slice(&[9; 32]).unwrap(),
        };
        let verifying_key = started
            .signing_public_key
            .combine(&operator.public_key())
            .unwrap();
        let (nonces, commitments) = frost_secp256k1_tr::round1::commit(
            &SigningShare::deserialize(&operator.secret.secret_bytes()).unwrap(),
            &mut thread_rng(),
        );
        let user = Identifier::derive(b"user").unwrap();
        let signing_package = SigningPackage::new_with_adaptor(
            BTreeMap::from([
                (operator.identifier, commitments),
                (user, started.nonce_commitment),
            ]),
            Some(vec![
                BTreeSet::from([operator.identifier]),
                BTreeSet::from([user]),
            ]),
            &sighash,
            None,
        );
        let share = operator.sign(&signing_package, &nonces, &verifying_key);

        let signature = signer
            .sign_watchtower_exit_recovery(SignWatchtowerExitRecoveryRequest {
                leaf_id,
                sighash,
                verifying_key,
                nonce_commitment: started.nonce_commitment,
                statechain_commitments: BTreeMap::from([(operator.identifier, commitments)]),
                statechain_signatures: BTreeMap::from([(operator.identifier, share)]),
                statechain_public_keys: BTreeMap::from([(
                    operator.identifier,
                    operator.public_key(),
                )]),
            })
            .await
            .unwrap();

        let (output_key, _) = verifying_key.x_only_public_key().0.tap_tweak(&secp, None);
        secp.verify_schnorr(
            &schnorr::Signature::from_slice(&signature.serialize().unwrap()).unwrap(),
            &Message::from_digest(sighash),
            &output_key.to_x_only_public_key(),
        )
        .expect("the aggregate spends the output the leaf key and the operator key pay");
    }

    /// Partner fees on Lightning sends need it, so the default must not drop it.
    #[macros::test_all]
    fn the_seed_signer_sends_one_transfer_to_several_receivers() {
        let signer =
            DefaultExternalSparkSigner::new(MNEMONIC.to_string(), None, Network::Regtest, None)
                .unwrap();
        assert!(signer.supports_split_transfers());
        assert!(ExternalSparkSignerAdapter::new(Arc::new(signer)).supports_split_transfers());
    }

    #[macros::async_test_all]
    async fn the_recovery_round_signs_through_either_signer() {
        let seed = Seed::Mnemonic {
            mnemonic: MNEMONIC.to_string(),
            passphrase: None,
        }
        .to_bytes()
        .unwrap();
        let master =
            spark_wallet::account_master_key(&seed, Network::Regtest.into(), None).unwrap();
        let seed_signer = SparkSignerAdapter::new(Arc::new(DefaultSigner::from_master(master)));
        let external_signer = ExternalSparkSignerAdapter::new(Arc::new(
            DefaultExternalSparkSigner::new(MNEMONIC.to_string(), None, Network::Regtest, None)
                .unwrap(),
        ));

        assert_recovery_round_signs(&seed_signer).await;
        assert_recovery_round_signs(&external_signer).await;
    }

    #[test]
    fn a_leaf_signing_key_crosses_the_ffi_unchanged() {
        let key = LeafSigningKey {
            derived_from: TreeNodeId::generate(),
        };

        let external = ExternalLeafSigningKey::from_leaf_signing_key(&key).unwrap();

        assert_eq!(external.derived_from.id, key.derived_from.to_string());
        assert_eq!(external.to_leaf_signing_key().unwrap(), key);
    }

    /// A leaf sent through an external signer keeps the key it is held under
    /// on the way out and on the way back, next to its node id and new leaf id.
    #[test]
    fn a_sent_leaf_keeps_its_key_across_the_ffi() {
        let node_id: TreeNodeId = "leaf".parse().unwrap();
        let receiver = SecretKey::from_slice(&[3; 32])
            .unwrap()
            .public_key(&Secp256k1::new());
        let native = TransferLeafInput {
            node: node_with_id(node_id.clone()),
            new_leaf_id: TreeNodeId::generate(),
            signing_key: LeafSigningKey {
                derived_from: TreeNodeId::generate(),
            },
            receiver_public_key: receiver,
        };

        let external = ExternalTransferLeafInput::from_transfer_leaf_input(&native).unwrap();
        assert_eq!(external.node_id.id, "leaf");
        assert_eq!(
            external.signing_key.derived_from.id,
            native.signing_key.derived_from.to_string()
        );

        let back = TransferLeafInput::try_from(&external).unwrap();
        assert_eq!(back.receiver_public_key, receiver);
        assert_eq!(back.node.id, node_id);
        assert_eq!(back.new_leaf_id, native.new_leaf_id);
        assert_eq!(back.signing_key, native.signing_key);
    }

    /// Signers that read only the request's receiver still sign a transfer to
    /// one receiver, and fail on one split across receivers.
    #[test]
    fn a_request_names_its_receiver_only_when_every_leaf_goes_to_it() {
        let receiver = |seed: u8| {
            SecretKey::from_slice(&[seed; 32])
                .unwrap()
                .public_key(&Secp256k1::new())
        };
        let request = |receivers: &[u8]| {
            let native = PrepareTransferRequest {
                transfer_id: TransferId::generate(),
                leaves: receivers
                    .iter()
                    .map(|seed| TransferLeafInput {
                        node: node_with_id(TreeNodeId::generate()),
                        new_leaf_id: TreeNodeId::generate(),
                        signing_key: LeafSigningKey {
                            derived_from: TreeNodeId::generate(),
                        },
                        receiver_public_key: receiver(*seed),
                    })
                    .collect(),
                operator_recipients: vec![],
                threshold: 2,
            };
            ExternalPrepareTransferRequest::from_prepare_transfer_request(&native).unwrap()
        };

        assert_eq!(
            request(&[3, 3]).receiver_public_key,
            receiver(3).serialize().to_vec()
        );
        assert!(request(&[3, 4]).receiver_public_key.is_empty());
    }

    /// A one-edge regtest manifest, protobuf-encoded by hand: this crate does
    /// not depend on the generated types.
    fn test_manifest() -> Vec<u8> {
        let key = |seed: u8| {
            SecretKey::from_slice(&[seed; 32])
                .unwrap()
                .public_key(&Secp256k1::new())
                .serialize()
        };
        // sender (1), receiver (2), amount (3) of 1_000 sats.
        let mut edge = vec![0x0a, 33];
        edge.extend(key(0x51));
        edge.extend([0x12, 33]);
        edge.extend(key(0x52));
        edge.extend([0x1a, 0x03, 0x08, 0xe8, 0x07]);
        // version (1), transfer id (2), network (3) regtest, edge (5).
        let transfer_id = b"0197f9a0-0000-7000-8000-000000000001";
        let mut manifest = vec![0x08, 0x01, 0x12, 36];
        manifest.extend(transfer_id);
        manifest.extend([0x18, 0x02, 0x2a, 75]);
        manifest.extend(edge);
        manifest
    }

    /// A custom signer that signs `quote_signing_digest` makes the signature
    /// the SDK's own signer makes.
    #[macros::async_test_all]
    async fn quote_signing_digest_is_what_the_signer_signs() {
        let external_signer =
            DefaultExternalSparkSigner::new(MNEMONIC.to_string(), None, Network::Regtest, None)
                .unwrap();
        let request = crate::signer::ExternalSignQuoteRequest::TransferManifest {
            serialized_manifest: test_manifest(),
        };
        let signed = external_signer
            .sign_quote(request.clone())
            .await
            .unwrap()
            .to_signed_quote()
            .unwrap();
        let digest: [u8; 32] = crate::quote_signing_digest(request)
            .unwrap()
            .try_into()
            .unwrap();
        let identity = PublicKey::from_slice(
            &external_signer
                .get_identity_public_key()
                .await
                .unwrap()
                .bytes,
        )
        .unwrap();
        Secp256k1::verification_only()
            .verify_ecdsa(&Message::from_digest(digest), &signed.signature, &identity)
            .unwrap();
        assert!(
            crate::quote_signing_digest(
                crate::signer::ExternalSignQuoteRequest::TransferManifest {
                    serialized_manifest: vec![0x5a; 32],
                }
            )
            .is_err(),
            "only a manifest has a quote digest"
        );
    }

    /// The seed signer and the same seed behind the FFI produce the same quote
    /// signature: ECDSA here is deterministic (RFC 6979), so any difference is
    /// a digest hashed again or a different key.
    #[macros::async_test_all]
    async fn a_quote_signs_identically_through_either_signer() {
        let seed = Seed::Mnemonic {
            mnemonic: MNEMONIC.to_string(),
            passphrase: None,
        }
        .to_bytes()
        .unwrap();
        let master =
            spark_wallet::account_master_key(&seed, Network::Regtest.into(), None).unwrap();
        let seed_signer = SparkSignerAdapter::new(Arc::new(DefaultSigner::from_master(master)));
        let external_signer = ExternalSparkSignerAdapter::new(Arc::new(
            DefaultExternalSparkSigner::new(MNEMONIC.to_string(), None, Network::Regtest, None)
                .unwrap(),
        ));
        let request = SignQuoteRequest::ReceiveAttestation {
            serialized_manifest: test_manifest(),
            payment_hash: [7; 32],
        };

        assert_eq!(
            seed_signer
                .sign_quote(request.clone())
                .await
                .unwrap()
                .signature,
            external_signer.sign_quote(request).await.unwrap().signature
        );
    }

    /// A foreign signer may hand back a high-S signature, which the operators
    /// refuse; the FFI conversion normalizes it.
    #[test]
    fn a_high_s_quote_signature_is_normalized_across_the_ffi() {
        let secp = Secp256k1::new();
        let digest = Message::from_digest([0x5a; 32]);
        let secret = SecretKey::from_slice(&[7; 32]).unwrap();
        let low_s = secp.sign_ecdsa(&digest, &secret);
        let mut compact = low_s.serialize_compact();
        let s_bytes = compact.get_mut(32..).unwrap();
        let negated = SecretKey::from_slice(s_bytes).unwrap().negate();
        s_bytes.copy_from_slice(&negated.secret_bytes());

        let external = ExternalSignedQuote {
            signature: EcdsaSignatureBytes {
                bytes: compact.to_vec(),
            },
        };
        assert_ne!(external.signature.to_signature().unwrap(), low_s);
        assert_eq!(external.to_signed_quote().unwrap().signature, low_s);
    }
}
