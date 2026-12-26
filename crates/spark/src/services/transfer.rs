use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::Network;
use crate::address::SparkAddress;
use crate::operator::OperatorPool;
use crate::operator::rpc as operator_rpc;
use crate::operator::rpc::spark::transfer_filter::Participant;
use crate::operator::rpc::spark::{HashVariant, StartTransferRequest, TransferFilter};
use crate::services::models::{
    LeafKeyTweak, Transfer, convert_page, map_signing_nonce_commitments,
    split_signing_commitments_by_variant,
};
use crate::services::{TransferId, TransferObserver, TransferStatus};
use crate::signer::EncryptedSecret;
use crate::signer::{FrostAdaptor, LeafSigningKey};
use crate::utils::backoff_delay_ms;
use crate::utils::paging::{PagingFilter, PagingResult, pager};
use crate::utils::refund::{SignRefundsParams, SignedRefundTransactions, sign_refunds};
use crate::utils::tagged_hasher::TaggedHasher;
use crate::utils::time::web_time_to_prost_timestamp;

use bitcoin::Sequence;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, XOnlyPublicKey};
use bitcoin::{Transaction, Witness};
use frost_secp256k1_tr::Identifier;
use platform_utils::time::SystemTime;
use platform_utils::tokio;
use tracing::{debug, error, trace, warn};

use crate::{
    bitcoin::sighash_from_tx,
    core::{checked_timelock, current_sequence, enforce_timelock},
    signer::{
        ClaimLeafInput, OperatorRecipient, PrepareClaimRequest, PrepareTransferRequest,
        PreparedTransfer, SparkSigner, TransferLeafInput,
    },
    tree::{TreeNode, TreeNodeId},
    utils::{
        fee_ladder::{LADDER_RUNG_TABLE_VERSION, refund_ladder_fees, refund_rung_tx},
        refund::commitments_at,
        transactions::{RefundTransactions, create_anchorless_refund_tx, create_refund_txs},
    },
};

use super::ServiceError;
use super::models::{
    LeafRefundJobs, PreparedTransferRequest, SignedTx, build_refund_signing_job,
    into_user_signed_job_groups, sign_leaf_refunds,
};

/// Result of preparing a transfer package, containing both the package and the signed transaction data
pub(crate) struct PreparedTransferPackage {
    pub transfer_package: operator_rpc::spark::TransferPackage,
    pub cpfp_signed_txs: Vec<SignedTx>,
}

/// Configuration for claiming transfers
pub struct ClaimTransferConfig {
    pub max_retries: u32,
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
}

impl Default for ClaimTransferConfig {
    fn default() -> Self {
        Self {
            max_retries: 5,
            base_delay_ms: 1000,
            max_delay_ms: 10000,
        }
    }
}

pub struct TransferService {
    spark_signer: Arc<dyn SparkSigner>,
    network: Network,
    split_secret_threshold: u32,
    operator_pool: Arc<OperatorPool>,
    transfer_observer: Option<Arc<dyn TransferObserver>>,
    claim_locks: ClaimLocks,
    /// Whether a claim signs a fee ladder for each leaf's refund, so the
    /// watchtower can pay the fee the mempool needs when it defends the leaf.
    fee_ladder_enabled: bool,
}

/// One lock per transfer being claimed. Callers may drive claims for the same
/// transfer from several concurrent tasks; without the lock, each of those would
/// submit its own claim and race the others at the coordinator.
#[derive(Default)]
struct ClaimLocks {
    locks: Mutex<HashMap<TransferId, ClaimLockEntry>>,
}

/// The claim lock for one transfer. The guarded slot carries the claimed leaves once
/// a claim succeeds, so claims that waited on it reuse them instead of re-fetching
/// the transfer from the coordinator.
type ClaimLock = tokio::sync::Mutex<Option<Vec<TreeNode>>>;

/// A transfer's claim lock, and how many claims are holding it. The count is tracked
/// rather than read back off the `Arc`, so that every change to it happens under
/// `ClaimLocks::locks`: a handle's `Arc` is released after its guard's `Drop` has
/// already let that mutex go, so its strong count is not a sound thing to reason with.
struct ClaimLockEntry {
    lock: Arc<ClaimLock>,
    holders: usize,
}

impl ClaimLocks {
    /// Locks the registry, recovering from poisoning. The map is consistent at every
    /// point a panic could escape the critical sections, and `release` runs from a
    /// `Drop` impl, where propagating the poison panic would abort the process if it
    /// happened during unwinding.
    fn locked(&self) -> MutexGuard<'_, HashMap<TransferId, ClaimLockEntry>> {
        self.locks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a handle on the claim lock for `transfer_id`, creating it if no claim
    /// holds one. The handle releases it on drop.
    fn acquire(&self, transfer_id: &TransferId) -> ClaimLockGuard<'_> {
        let mut locks = self.locked();
        let entry = locks
            .entry(transfer_id.clone())
            .or_insert_with(|| ClaimLockEntry {
                lock: Arc::new(ClaimLock::new(None)),
                holders: 0,
            });
        entry.holders = entry.holders.saturating_add(1);

        ClaimLockGuard {
            claim_locks: self,
            transfer_id: transfer_id.clone(),
            lock: Arc::clone(&entry.lock),
        }
    }

    /// Drops the claim lock for `transfer_id` once no claim still holds it, so the map
    /// does not grow without bound.
    ///
    /// Dropping it while another claim is still waiting on it would leave that claim
    /// blocked on a lock no new arrival can find, letting two claims for the same
    /// transfer run at once.
    fn release(&self, transfer_id: &TransferId) {
        let mut locks = self.locked();
        let Some(entry) = locks.get_mut(transfer_id) else {
            return;
        };
        entry.holders = entry.holders.saturating_sub(1);
        if entry.holders == 0 {
            locks.remove(transfer_id);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.locked().len()
    }
}

/// A claim's handle on a transfer's claim lock. Releasing on drop covers the claim
/// being cancelled as well as it running to completion.
struct ClaimLockGuard<'a> {
    claim_locks: &'a ClaimLocks,
    transfer_id: TransferId,
    lock: Arc<ClaimLock>,
}

impl Drop for ClaimLockGuard<'_> {
    fn drop(&mut self) {
        self.claim_locks.release(&self.transfer_id);
    }
}

/// A leaf being claimed, with the key it arrives under: the sender's new key,
/// ECIES-encrypted to our identity key.
#[derive(Debug)]
struct LeafToClaim {
    node: TreeNode,
    incoming_key: EncryptedSecret,
}

impl TransferService {
    pub fn new(
        spark_signer: Arc<dyn SparkSigner>,
        network: Network,
        split_secret_threshold: u32,
        operator_pool: Arc<OperatorPool>,
        transfer_observer: Option<Arc<dyn TransferObserver>>,
        fee_ladder_enabled: bool,
    ) -> Self {
        Self {
            spark_signer,
            network,
            split_secret_threshold,
            operator_pool,
            transfer_observer,
            claim_locks: ClaimLocks::default(),
            fee_ladder_enabled,
        }
    }

    /// Creates and initiates a new transfer with the given leaves.
    ///
    /// Generates a transfer package containing encrypted key material, refund signatures,
    /// and proofs that are distributed to the statechain operators.
    pub async fn transfer_leaves_to(
        &self,
        leaves: &[LeafKeyTweak],
        receiver_id: &PublicKey,
        transfer_id: Option<TransferId>,
        spark_invoice: Option<String>,
    ) -> Result<Transfer, ServiceError> {
        let unwrapped_transfer_id = transfer_id.unwrap_or_else(TransferId::generate);
        self.send_transfer_inner(
            &unwrapped_transfer_id,
            leaves,
            receiver_id,
            spark_invoice,
            None,
        )
        .await
    }

    async fn send_transfer_inner(
        &self,
        transfer_id: &TransferId,
        leaves: &[LeafKeyTweak],
        receiver_id: &PublicKey,
        spark_invoice: Option<String>,
        prepared: Option<PreparedTransfer>,
    ) -> Result<Transfer, ServiceError> {
        self.notify_before_send_transfer(transfer_id, receiver_id, leaves, spark_invoice.as_ref())
            .await?;

        let prepared = if let Some(prepared) = prepared {
            prepared
        } else {
            let request = self.build_prepare_transfer_request(
                transfer_id,
                leaves.iter().map(|l| (l, *receiver_id)),
            );
            self.spark_signer.prepare_transfer(request).await?
        };
        let prepared_package = self
            .assemble_transfer_package(
                leaves,
                &vec![*receiver_id; leaves.len()],
                None,
                None,
                prepared,
            )
            .await?;

        match self
            .start_transfer_from_package(
                transfer_id,
                receiver_id,
                prepared_package.transfer_package,
                spark_invoice,
            )
            .await
        {
            Ok(transfer) => Ok(transfer),
            // The transfer id is ours whether the caller supplied it or it was
            // generated here, so a lost response is always recoverable.
            Err(e) => self.recover_committed_transfer(transfer_id, e).await,
        }
    }

    /// Resolves a submission whose outcome is unknown: if the operators already
    /// hold `transfer_id`, returns that transfer, otherwise returns `error`.
    ///
    /// A failed submission does not mean the operators rejected it. The response
    /// can be lost after they committed, and the status code does not say which
    /// happened: a severed connection surfaces as `Unknown` ("transport error")
    /// and the endpoint's own request timeout as `Cancelled`, neither of which is
    /// distinguishable from a pre-commit failure. So the transfer's existence is
    /// the only sound test, and every error is put to it. A transfer id is
    /// single-use, so a probe that finds nothing costs one query and a probe that
    /// finds something recovers funds that would otherwise be stranded.
    pub(crate) async fn recover_committed_transfer(
        &self,
        transfer_id: &TransferId,
        error: ServiceError,
    ) -> Result<Transfer, ServiceError> {
        match self.query_own_transfer(transfer_id).await {
            Ok(Some(transfer)) => {
                let transfer: Transfer = transfer.try_into()?;
                debug!("Recovered committed transfer {transfer_id} after a failed submission");
                Ok(transfer)
            }
            Ok(None) => Err(error),
            // The probe is a diagnosis of `error`, so its own failure must not
            // replace it: the caller needs the reason the submission failed.
            Err(probe_error) => {
                warn!(
                    "Could not determine whether transfer {transfer_id} committed: {probe_error:?}"
                );
                Err(error)
            }
        }
    }

    /// Looks up a transfer the local identity sent, by id.
    async fn query_own_transfer(
        &self,
        transfer_id: &TransferId,
    ) -> Result<Option<operator_rpc::spark::Transfer>, ServiceError> {
        let operator_transfers = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_transfers(TransferFilter {
                transfer_ids: vec![transfer_id.to_string()],
                network: self.network.to_proto_network() as i32,
                include_all_participants: true,
                participant: Some(Participant::SenderIdentityPublicKey(
                    self.spark_signer
                        .get_identity_public_key()
                        .await?
                        .serialize()
                        .to_vec(),
                )),
                ..Default::default()
            })
            .await?;
        Ok(operator_transfers.transfers.into_iter().next())
    }

    async fn notify_before_send_transfer(
        &self,
        transfer_id: &TransferId,
        receiver_id: &PublicKey,
        leaves: &[LeafKeyTweak],
        spark_invoice: Option<&String>,
    ) -> Result<(), ServiceError> {
        let Some(transfer_observer) = &self.transfer_observer else {
            return Ok(());
        };
        if &self.spark_signer.get_identity_public_key().await? == receiver_id {
            return Ok(());
        }
        let receiver_address = SparkAddress::new(*receiver_id, self.network, None);
        let amount_sats: u64 = leaves.iter().map(|l| l.node.value).sum();
        let pay_request = spark_invoice
            .cloned()
            .or(receiver_address.to_address_string().ok())
            .ok_or(ServiceError::Generic(
                "No pay request available".to_string(),
            ))?;
        transfer_observer
            .before_send_transfer(transfer_id, &pay_request, amount_sats)
            .await?;
        Ok(())
    }

    pub fn build_transfer_approval_request(
        &self,
        transfer_id: &TransferId,
        leaves: &[LeafKeyTweak],
        receiver_public_key: &PublicKey,
    ) -> PrepareTransferRequest {
        self.build_prepare_transfer_request(
            transfer_id,
            leaves.iter().map(|l| (l, *receiver_public_key)),
        )
    }

    pub async fn submit_transfer_with_prepared(
        &self,
        transfer_id: &TransferId,
        leaves: &[LeafKeyTweak],
        receiver_public_key: &PublicKey,
        prepared: PreparedTransfer,
        spark_invoice: Option<String>,
    ) -> Result<Transfer, ServiceError> {
        self.send_transfer_inner(
            transfer_id,
            leaves,
            receiver_public_key,
            spark_invoice,
            Some(prepared),
        )
        .await
    }

    async fn start_transfer_from_package(
        &self,
        transfer_id: &TransferId,
        receiver_id: &PublicKey,
        transfer_package: operator_rpc::spark::TransferPackage,
        spark_invoice: Option<String>,
    ) -> Result<Transfer, ServiceError> {
        let start_transfer_request = operator_rpc::spark::StartTransferRequest {
            transfer_id: transfer_id.to_string(),
            owner_identity_public_key: self
                .spark_signer
                .get_identity_public_key()
                .await?
                .serialize()
                .to_vec(),
            receiver_identity_public_key: receiver_id.serialize().to_vec(),
            transfer_package: Some(transfer_package),
            spark_invoice: spark_invoice.unwrap_or_default(),
            ..Default::default()
        };
        let transfer = self
            .operator_pool
            .get_coordinator()
            .client
            .start_transfer_v2(start_transfer_request)
            .await?
            .transfer
            .ok_or(ServiceError::Generic(
                "No transfer from operator".to_string(),
            ))?;

        transfer.try_into()
    }

    /// The signer request for a transfer that sends each leaf to the receiver
    /// paired with it.
    pub(crate) fn build_prepare_transfer_request<'a>(
        &self,
        transfer_id: &TransferId,
        leaves: impl IntoIterator<Item = (&'a LeafKeyTweak, PublicKey)>,
    ) -> PrepareTransferRequest {
        PrepareTransferRequest {
            transfer_id: transfer_id.clone(),
            leaves: leaves
                .into_iter()
                .map(|(leaf, receiver)| TransferLeafInput {
                    node: leaf.node.clone(),
                    new_leaf_id: TreeNodeId::generate(),
                    signing_key: leaf.signing_key.clone(),
                    receiver_public_key: receiver,
                })
                .collect(),
            operator_recipients: self.operator_recipients(),
            threshold: self.split_secret_threshold,
        }
    }

    /// Signs the refunds of `leaf_key_tweaks`, each to its receiver in
    /// `receiver_public_keys`, and packages them with the signer's key tweaks.
    pub(crate) async fn assemble_transfer_package(
        &self,
        leaf_key_tweaks: &[LeafKeyTweak],
        receiver_public_keys: &[PublicKey],
        payment_hash: Option<&sha256::Hash>,
        cpfp_adaptor: Option<FrostAdaptor>,
        prepared: PreparedTransfer,
    ) -> Result<PreparedTransferPackage, ServiceError> {
        if leaf_key_tweaks.is_empty() {
            return Err(ServiceError::InvalidInput(
                "assemble_transfer_package requires at least one leaf".to_string(),
            ));
        }

        let signing_commitments = self
            .operator_pool
            .get_coordinator()
            .client
            .get_signing_commitments(operator_rpc::spark::GetSigningCommitmentsRequest {
                node_ids: leaf_key_tweaks
                    .iter()
                    .map(|l| l.node.id.to_string())
                    .collect(),
                count: 3,
                node_id_count: 0,
            })
            .await?
            .signing_commitments
            .iter()
            .map(|sc| map_signing_nonce_commitments(&sc.signing_nonce_commitments))
            .collect::<Result<Vec<_>, _>>()?;

        let [cpfp_chunk, direct_chunk, direct_from_cpfp_chunk] =
            split_signing_commitments_by_variant(&signing_commitments, leaf_key_tweaks.len())?;
        let cpfp_signing_commitments = cpfp_chunk.to_vec();
        let direct_signing_commitments = direct_chunk.to_vec();
        let direct_from_cpfp_signing_commitments = direct_from_cpfp_chunk.to_vec();

        // Refund signing (operator-commits-first) with the old leaf key.
        let SignedRefundTransactions {
            cpfp_signed_tx,
            direct_signed_tx,
            direct_from_cpfp_signed_tx,
        } = sign_refunds(SignRefundsParams {
            spark_signer: &self.spark_signer,
            leaves: leaf_key_tweaks,
            cpfp_signing_commitments,
            direct_signing_commitments,
            direct_from_cpfp_signing_commitments,
            receiver_pubkeys: receiver_public_keys,
            payment_hash,
            network: self.network,
            cpfp_adaptor,
        })
        .await?;

        let transfer_package = operator_rpc::spark::TransferPackage {
            delegation_intent: None,
            leaves_to_send: cpfp_signed_tx
                .iter()
                .map(std::convert::TryInto::try_into)
                .collect::<Result<Vec<_>, _>>()?,
            direct_leaves_to_send: direct_signed_tx
                .iter()
                .map(std::convert::TryInto::try_into)
                .collect::<Result<Vec<_>, _>>()?,
            direct_from_cpfp_leaves_to_send: direct_from_cpfp_signed_tx
                .iter()
                .map(std::convert::TryInto::try_into)
                .collect::<Result<Vec<_>, _>>()?,
            key_tweak_package: prepared
                .operator_packages
                .into_iter()
                .map(|p| {
                    (
                        hex::encode(p.operator_identifier.serialize()),
                        p.encrypted_package,
                    )
                })
                .collect(),
            user_signature: prepared.transfer_user_signature.serialize_der().to_vec(),
            hash_variant: HashVariant::V2.into(),
        };

        Ok(PreparedTransferPackage {
            transfer_package,
            cpfp_signed_txs: cpfp_signed_tx,
        })
    }

    /// Packages a transfer that pays each leaf to the receiver paired with it,
    /// under the manifest that describes the split. With `payment_hash`, each
    /// leaf's refund is an HTLC on it, as a Lightning send needs.
    /// `manifest_hash_signature` is this wallet's consent to the manifest, as
    /// its sole sender.
    #[expect(
        clippy::too_many_arguments,
        reason = "the transfer's parts, manifest and consent go in together"
    )]
    pub async fn assemble_manifest_transfer(
        &self,
        transfer_id: &TransferId,
        leaves: &[(LeafKeyTweak, PublicKey)],
        payment_hash: Option<&sha256::Hash>,
        expiry_time: SystemTime,
        transfer_manifest: operator_rpc::spark::TransferManifest,
        manifest_hash_signature: &bitcoin::secp256k1::ecdsa::Signature,
        prepared: PreparedTransfer,
    ) -> Result<operator_rpc::spark::StartTransferV3Request, ServiceError> {
        let (leaf_key_tweaks, receivers): (Vec<LeafKeyTweak>, Vec<PublicKey>) = leaves
            .iter()
            .map(|(leaf, receiver)| {
                (
                    LeafKeyTweak {
                        node: leaf.node.clone(),
                        signing_key: leaf.signing_key.clone(),
                    },
                    *receiver,
                )
            })
            .unzip();
        let prepared_package = self
            .assemble_transfer_package(&leaf_key_tweaks, &receivers, payment_hash, None, prepared)
            .await?;
        let owner = self.spark_signer.get_identity_public_key().await?;
        Ok(operator_rpc::spark::StartTransferV3Request {
            transfer_id: transfer_id.to_string(),
            sender_packages: vec![operator_rpc::spark::SenderTransferPackage {
                owner_identity_public_key: owner.serialize().to_vec(),
                transfer_package: Some(prepared_package.transfer_package),
                receiver_identity_public_keys: leaves
                    .iter()
                    .map(|(leaf, receiver)| {
                        (leaf.node.id.to_string(), receiver.serialize().to_vec())
                    })
                    .collect(),
                manifest_hash_signature: manifest_hash_signature.serialize_der().to_vec(),
            }],
            expiry_time: Some(
                web_time_to_prost_timestamp(&expiry_time)
                    .map_err(|e| ServiceError::Generic(format!("Invalid expiry time: {e}")))?,
            ),
            transfer_manifest: Some(transfer_manifest),
        })
    }

    /// The Feldman-split threshold this service is configured with.
    pub(crate) fn split_secret_threshold(&self) -> u32 {
        self.split_secret_threshold
    }

    /// Builds the operator-recipient list for share-encryption from the pool.
    fn operator_recipients(&self) -> Vec<OperatorRecipient> {
        self.operator_pool
            .get_all_operators()
            .map(|op| OperatorRecipient {
                id: op.id,
                identifier: op.identifier,
                public_key: op.identity_public_key,
            })
            .collect()
    }

    pub async fn prepare_transfer_request(
        &self,
        transfer_id: &TransferId,
        leaves: &[LeafKeyTweak],
        receiver_public_key: &PublicKey,
        payment_hash: Option<&sha256::Hash>,
        expiry_time: Option<SystemTime>,
        cpfp_adaptor: Option<FrostAdaptor>,
    ) -> Result<PreparedTransferRequest, ServiceError> {
        let request = self.build_prepare_transfer_request(
            transfer_id,
            leaves.iter().map(|l| (l, *receiver_public_key)),
        );
        let prepared = self.spark_signer.prepare_transfer(request).await?;
        self.assemble_transfer_request_with_prepared(
            transfer_id,
            leaves,
            receiver_public_key,
            payment_hash,
            expiry_time,
            cpfp_adaptor,
            prepared,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn assemble_transfer_request_with_prepared(
        &self,
        transfer_id: &TransferId,
        leaves: &[LeafKeyTweak],
        receiver_public_key: &PublicKey,
        payment_hash: Option<&sha256::Hash>,
        expiry_time: Option<SystemTime>,
        cpfp_adaptor: Option<FrostAdaptor>,
        prepared: PreparedTransfer,
    ) -> Result<PreparedTransferRequest, ServiceError> {
        let prepared_package = self
            .assemble_transfer_package(
                leaves,
                &vec![*receiver_public_key; leaves.len()],
                payment_hash,
                cpfp_adaptor,
                prepared,
            )
            .await?;

        Ok(PreparedTransferRequest {
            transfer_request: StartTransferRequest {
                transfer_id: transfer_id.to_string(),
                owner_identity_public_key: self
                    .spark_signer
                    .get_identity_public_key()
                    .await?
                    .serialize()
                    .to_vec(),
                receiver_identity_public_key: receiver_public_key.serialize().to_vec(),
                expiry_time: expiry_time
                    .map(|t| web_time_to_prost_timestamp(&t))
                    .transpose()
                    .map_err(|_| ServiceError::Generic("Invalid expiry time".to_string()))?,
                transfer_package: Some(prepared_package.transfer_package),
                ..Default::default()
            },
            cpfp_signed_txs: prepared_package.cpfp_signed_txs,
        })
    }

    /// Claims a transfer with retry logic and automatic leaf preparation.
    ///
    /// Returns the claimed leaves on success. If another claim for this transfer
    /// wins the race and finalizes it, whether from this wallet or a concurrent
    /// instance of it, the coordinator's finalized leaves are returned uniformly:
    /// callers do not need to distinguish this case.
    pub async fn claim_transfer(
        &self,
        transfer: &Transfer,
        config: Option<ClaimTransferConfig>,
    ) -> Result<Vec<TreeNode>, ServiceError> {
        let own = self.spark_signer.get_identity_public_key().await?;
        let transfer = &transfer.scoped_to(&own);
        let claim_lock = self.claim_locks.acquire(&transfer.id);
        self.claim_transfer_locked(&claim_lock, transfer, config)
            .await
    }

    /// Claims a transfer while holding its claim lock.
    ///
    /// If a claim for this transfer is already in flight, waits for it and takes its
    /// outcome instead of submitting a competing one: two claims for the same
    /// transfer race at the coordinator, and the loser wastes a full verify / sign /
    /// finalize round before failing. The outcome is normally read straight from the
    /// lock's slot; an empty slot after waiting means the claim we waited for failed,
    /// or was cancelled after the coordinator finalized the transfer, so the
    /// coordinator is checked before claiming ourselves.
    async fn claim_transfer_locked(
        &self,
        claim_lock: &ClaimLockGuard<'_>,
        transfer: &Transfer,
        config: Option<ClaimTransferConfig>,
    ) -> Result<Vec<TreeNode>, ServiceError> {
        let (mut permit, waited) = if let Ok(permit) = claim_lock.lock.try_lock() {
            (permit, false)
        } else {
            debug!(
                "Claim already in flight for transfer {}, waiting for it",
                transfer.id
            );
            (claim_lock.lock.lock().await, true)
        };

        if let Some(leaves) = permit.as_ref() {
            return Ok(leaves.clone());
        }

        if waited && let Some(leaves) = self.finalized_leaves_if_already_claimed(&transfer.id).await
        {
            *permit = Some(leaves.clone());
            return Ok(leaves);
        }

        // Boxed to keep the retry loop's large future out of the size of every
        // future that awaits a claim.
        let leaves = Box::pin(self.claim_transfer_with_retries(transfer, config)).await?;
        *permit = Some(leaves.clone());
        Ok(leaves)
    }

    /// Claims a transfer, retrying on failure with exponential backoff.
    async fn claim_transfer_with_retries(
        &self,
        transfer: &Transfer,
        config: Option<ClaimTransferConfig>,
    ) -> Result<Vec<TreeNode>, ServiceError> {
        let config = config.unwrap_or_default();

        let mut retry_count = 0;
        loop {
            if retry_count >= config.max_retries {
                error!(
                    "Giving up claiming transfer {} after {retry_count} attempts",
                    transfer.id
                );
                return Err(ServiceError::MaxRetriesExceeded);
            }

            // Introduce an exponential backoff delay before retrying.
            if retry_count > 0 {
                let delay_ms =
                    backoff_delay_ms(config.base_delay_ms, retry_count, config.max_delay_ms);
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }

            match self.try_claim_transfer(transfer).await {
                Ok(nodes) => return Ok(nodes),
                Err(ServiceError::NoLeavesToClaim) => {
                    debug!("There are no leaves to claim for this transfer");
                    return Ok(Vec::new());
                }
                Err(e) => {
                    // Retried below; only giving up is an error.
                    warn!("Failed to claim transfer {}: {e}", transfer.id);
                    // A concurrent instance of this wallet may have finalized the
                    // transfer. If so, use its leaves instead of retrying.
                    if let Some(leaves) =
                        self.finalized_leaves_if_already_claimed(&transfer.id).await
                    {
                        return Ok(leaves);
                    }
                    retry_count = retry_count.saturating_add(1);
                }
            }
        }
    }

    /// Single claim attempt: verify, prepare leaves, and run the 3-step claim flow.
    async fn try_claim_transfer(&self, transfer: &Transfer) -> Result<Vec<TreeNode>, ServiceError> {
        let leaf_key_map = self.verify_pending_transfer(transfer).await?;
        let leaves_to_claim = self.prepare_leaves_for_claiming(transfer, &leaf_key_map)?;
        self.claim_transfer_with_leaves(transfer, leaves_to_claim)
            .await
    }

    /// If this wallet's part of the transfer is claimed on the coordinator,
    /// returns its finalized leaves. Lets a claim that lost to a concurrent one,
    /// whether an in-process claim it waited on via `ClaimLocks` or one from
    /// another instance of this wallet, adopt the finalized result instead of
    /// resubmitting.
    ///
    /// A failed coordinator query is non-fatal here: it's logged and treated as
    /// "not completed" so the caller falls through to its normal error handling.
    async fn finalized_leaves_if_already_claimed(
        &self,
        transfer_id: &TransferId,
    ) -> Option<Vec<TreeNode>> {
        let our_pubkey = self.spark_signer.get_identity_public_key().await.ok()?;
        let completed = match self.claimed_transfer(transfer_id, &our_pubkey).await {
            Ok(Some(t)) => t.scoped_to(&our_pubkey),
            Ok(None) => return None,
            Err(e) => {
                warn!("Failed to check if transfer {transfer_id} was claimed concurrently: {e:?}");
                return None;
            }
        };
        debug!(
            "Transfer {transfer_id} already claimed concurrently; using coordinator's finalized leaves"
        );
        let leaves: Vec<TreeNode> = completed
            .leaves
            .into_iter()
            .map(|l| l.leaf)
            .filter(|leaf| {
                let is_ours = leaf.owner_identity_public_key == Some(our_pubkey);
                if !is_ours {
                    debug!(
                        "Dropping leaf {} from already-claimed transfer {transfer_id} — \
                         owner {:?} is no longer us",
                        leaf.id, leaf.owner_identity_public_key
                    );
                }
                is_ours
            })
            .collect();
        Some(leaves)
    }

    /// The transfer once `receiver`'s part of it is claimed, `None` before.
    ///
    /// The coordinator reads a transfer's leaves before its receivers, so a
    /// read racing the claim can show the receiver claimed beside its leaves
    /// from before the claim. The transfer's own status is read ahead of both,
    /// so only a claim seen on the receiver alone is read again.
    async fn claimed_transfer(
        &self,
        transfer_id: &TransferId,
        receiver: &PublicKey,
    ) -> Result<Option<Transfer>, ServiceError> {
        match self.query_transfer(transfer_id).await? {
            Some(t) if t.status == TransferStatus::Completed => Ok(Some(t)),
            Some(t) if t.claimed_by(receiver) => Ok(self
                .query_transfer(transfer_id)
                .await?
                .filter(|t| t.claimed_by(receiver))),
            _ => Ok(None),
        }
    }

    /// Pairs each leaf of `transfer` with the key it arrives under.
    #[expect(clippy::unused_self)]
    fn prepare_leaves_for_claiming(
        &self,
        transfer: &Transfer,
        leaf_key_map: &HashMap<TreeNodeId, EncryptedSecret>,
    ) -> Result<Vec<LeafToClaim>, ServiceError> {
        let mut leaves_to_claim = Vec::new();

        for leaf in &transfer.leaves {
            let Some(leaf_key) = leaf_key_map.get(&leaf.leaf.id) else {
                continue;
            };

            leaves_to_claim.push(LeafToClaim {
                node: leaf.leaf_with_intermediate_txs(),
                incoming_key: leaf_key.clone(),
            });
        }

        if leaves_to_claim.is_empty() {
            return Err(ServiceError::NoLeavesToClaim);
        }

        Ok(leaves_to_claim)
    }

    /// Low-level claim transfer operation
    async fn claim_transfer_with_leaves(
        &self,
        transfer: &Transfer,
        leaves_to_claim: Vec<LeafToClaim>,
    ) -> Result<Vec<TreeNode>, ServiceError> {
        trace!("Claiming transfer with leaves: {:?}", leaves_to_claim);

        let claim_package = self
            .prepare_claim_package(transfer, &leaves_to_claim)
            .await?;

        let response = self
            .operator_pool
            .get_coordinator()
            .client
            .claim_transfer(operator_rpc::spark::ClaimTransferRequest {
                transfer_id: transfer.id.to_string(),
                owner_identity_public_key: self
                    .spark_signer
                    .get_identity_public_key()
                    .await?
                    .serialize()
                    .to_vec(),
                claim_package: Some(claim_package),
            })
            .await?;

        let claimed_transfer: Transfer = response
            .transfer
            .ok_or_else(|| {
                ServiceError::Generic("claim_transfer returned no transfer".to_string())
            })?
            .try_into()?;

        Ok(claimed_transfer
            .leaves
            .into_iter()
            .map(|l| l.leaf)
            .collect())
    }

    /// Assembles a signed `ClaimPackage` for the coordinator: per-operator
    /// ECIES-encrypted key tweaks, user-signed refund jobs, and an
    /// identity-key signature over the package payload.
    async fn prepare_claim_package(
        &self,
        transfer: &Transfer,
        leaves: &[LeafToClaim],
    ) -> Result<operator_rpc::spark::ClaimPackage, ServiceError> {
        if leaves.is_empty() {
            return Err(ServiceError::NoLeavesToClaim);
        }
        let node_id_count: u32 = leaves
            .len()
            .try_into()
            .map_err(|_| ServiceError::InvalidInput("too many leaves to claim".to_string()))?;

        // Fetch operator signing commitments. The receiver does not yet own the
        // leaves, so request commitments by count rather than by node id.
        let signing_commitments = self
            .operator_pool
            .get_coordinator()
            .client
            .get_signing_commitments(operator_rpc::spark::GetSigningCommitmentsRequest {
                node_ids: Vec::new(),
                count: 3,
                node_id_count,
            })
            .await?
            .signing_commitments
            .iter()
            .map(|sc| map_signing_nonce_commitments(&sc.signing_nonce_commitments))
            .collect::<Result<Vec<_>, _>>()?;

        let [cpfp_chunk, direct_chunk, direct_from_cpfp_chunk] =
            split_signing_commitments_by_variant(&signing_commitments, leaves.len())?;

        // Key-tweak step (decrypt incoming key, derive new key, compute tweak,
        // Feldman-split, ECIES per operator). Run before signing the refunds:
        // prepare_claim resolves every new leaf pubkey up front, so the per-leaf
        // get_public_key_for_leaf inside sign_claim_refunds can reuse those rather
        // than resolving each one again.
        let claim_leaves = leaves
            .iter()
            .map(|leaf| {
                let sender_signature = transfer
                    .leaves
                    .iter()
                    .find(|tl| tl.leaf.id == leaf.node.id)
                    .and_then(|tl| tl.signature)
                    .map(|s| s.serialize_compact().to_vec())
                    .unwrap_or_default();
                ClaimLeafInput {
                    node: leaf.node.clone(),
                    sender_signature,
                    leaf_key_ciphertext: leaf.incoming_key.as_slice().to_vec(),
                }
            })
            .collect();

        let prepared = self
            .spark_signer
            .prepare_claim(PrepareClaimRequest {
                transfer_id: transfer.id.clone(),
                sender_identity_public_key: transfer.sender_identity_public_key,
                leaves: claim_leaves,
                operator_recipients: self.operator_recipients(),
                threshold: self.split_secret_threshold,
            })
            .await?;

        let key_tweak_package: std::collections::BTreeMap<String, Vec<u8>> = prepared
            .operator_packages
            .into_iter()
            .map(|p| {
                (
                    hex::encode(p.operator_identifier.serialize()),
                    p.encrypted_package,
                )
            })
            .collect();

        // Sign the claim refunds (current timelock) operator-commits-first via
        // sign_frost; the operators aggregate server-side during `claim_transfer`.
        let (cpfp_jobs, direct_jobs, direct_from_cpfp_jobs) = self
            .sign_claim_refunds(leaves, cpfp_chunk, direct_chunk, direct_from_cpfp_chunk)
            .await?;

        // Claim-package user signature: identity-key ECDSA over the tagged
        // payload (tag || transfer_id || tweak map). Done here, not in the
        // signer, so signers stay free of claim-payload construction.
        let transfer_id_bytes = hex::decode(transfer.id.to_string().replace('-', ""))
            .map_err(|e| ServiceError::Generic(format!("invalid transfer id: {e}")))?;
        let signing_payload = TaggedHasher::new(&["spark", "claim", "signing payload"])
            .add_bytes(&transfer_id_bytes)
            .add_map_string_to_bytes(&key_tweak_package)
            .signable_message();
        let user_signature = self.spark_signer.sign_message(&signing_payload).await?;

        Ok(operator_rpc::spark::ClaimPackage {
            leaves_to_claim: cpfp_jobs,
            direct_leaves_to_claim: direct_jobs,
            direct_from_cpfp_leaves_to_claim: direct_from_cpfp_jobs,
            key_tweak_package: key_tweak_package.into_iter().collect(),
            user_signature: user_signature.serialize_der().to_vec(),
            hash_variant: HashVariant::V2.into(),
        })
    }

    /// Signs claim refund transactions operator-commits-first. The operator
    /// aggregates server-side during `claim_transfer`.
    #[expect(clippy::too_many_lines)]
    async fn sign_claim_refunds(
        &self,
        leaves: &[LeafToClaim],
        cpfp_commitments: &[std::collections::BTreeMap<
            Identifier,
            frost_secp256k1_tr::round1::SigningCommitments,
        >],
        direct_commitments: &[std::collections::BTreeMap<
            Identifier,
            frost_secp256k1_tr::round1::SigningCommitments,
        >],
        direct_from_cpfp_commitments: &[std::collections::BTreeMap<
            Identifier,
            frost_secp256k1_tr::round1::SigningCommitments,
        >],
    ) -> Result<
        (
            Vec<operator_rpc::spark::UserSignedTxSigningJob>,
            Vec<operator_rpc::spark::UserSignedTxSigningJob>,
            Vec<operator_rpc::spark::UserSignedTxSigningJob>,
        ),
        ServiceError,
    > {
        // Build every leaf-variant claim-refund FROST job up front, then sign the
        // whole batch in one call.
        let mut leaf_jobs: Vec<LeafRefundJobs> = Vec::new();
        let mut refund_ladders: Vec<Option<operator_rpc::spark::FeeBumpLadder>> = Vec::new();
        for (i, leaf) in leaves.iter().enumerate() {
            // The claim refund is signed with the receiver's new leaf key, which
            // is the derived key for this node id.
            let signing_key = LeafSigningKey {
                derived_from: leaf.node.id.clone(),
            };
            let signing_public_key = self
                .spark_signer
                .get_public_key_for_leaf(&leaf.node.id)
                .await?;
            let verifying_key = leaf.node.verifying_public_key;
            let node_tx = &leaf.node.node_tx;
            // A node tx with no inputs cannot be claimed, so this one fails the
            // leaf. An out-of-range timelock still can be, so it only warns.
            let node_sequence = node_timelock(node_tx, &leaf.node.id)?;
            if checked_timelock(node_sequence).is_none() {
                warn!(
                    "Proceeding with the claim despite leaf {} node tx timelock {:#x}",
                    leaf.node.id,
                    node_sequence.to_consensus_u32()
                );
            }
            let node_tx_out = first_output(node_tx, &leaf.node.id, "node tx")?;

            // Build the claim refund transactions at the current (enforced)
            // timelock. The receiver receives the funds, so it is also the
            // receiving pubkey.
            let refund_tx = leaf
                .node
                .refund_tx
                .clone()
                .ok_or_else(|| ServiceError::Generic("No refund tx".to_string()))?;
            let old_sequence = refund_tx
                .input
                .first()
                .map(|input| input.sequence)
                .ok_or_else(|| {
                    ServiceError::ValidationError(format!(
                        "leaf {} refund tx has no inputs",
                        leaf.node.id
                    ))
                })?;
            // This sequence is carried into the refund txs signed below, so an
            // out-of-range one leaves the leaf with a much longer wait before it
            // can be exited unilaterally. Claiming still beats leaving the funds
            // unclaimed, so it only warns.
            if checked_timelock(old_sequence).is_none() {
                warn!(
                    "Proceeding with the claim despite leaf {} refund tx timelock {:#x}",
                    leaf.node.id,
                    old_sequence.to_consensus_u32()
                );
            }
            let (cpfp_sequence, direct_sequence) = current_sequence(enforce_timelock(old_sequence))
                .ok_or_else(|| {
                    ServiceError::ValidationError(format!(
                        "leaf {} refund tx timelock {:#x} leaves no room for the direct offset",
                        leaf.node.id,
                        old_sequence.to_consensus_u32()
                    ))
                })?;
            let direct_tx = leaf.node.direct_refund_tx();
            let RefundTransactions {
                cpfp_tx: cpfp_refund_tx,
                direct_tx: direct_refund_tx,
                direct_from_cpfp_tx: direct_from_cpfp_refund_tx,
            } = create_refund_txs(
                node_tx,
                direct_tx,
                cpfp_sequence,
                direct_sequence,
                &signing_public_key,
                self.network,
            )?;
            // The operators accept an anchorless refund only together with its
            // ladder, so a leaf without one keeps the anchored refund.
            let (cpfp_refund_tx, refund_ladder) = if self.fee_ladder_enabled {
                let anchorless = create_anchorless_refund_tx(
                    node_tx,
                    cpfp_sequence,
                    &signing_public_key,
                    self.network,
                )?;
                match self.sign_refund_ladder(&leaf.node.id, &anchorless).await {
                    Some(ladder) => (anchorless, Some(ladder)),
                    None => (cpfp_refund_tx, None),
                }
            } else {
                (cpfp_refund_tx, None)
            };
            refund_ladders.push(refund_ladder);

            let cpfp_sighash = sighash_from_tx(&cpfp_refund_tx, 0, node_tx_out)?;
            let cpfp = build_refund_signing_job(
                &leaf.node.id,
                &signing_key,
                &verifying_key,
                &signing_public_key,
                cpfp_refund_tx,
                *cpfp_sighash.as_byte_array(),
                commitments_at(cpfp_commitments, i)?,
                None, // claim refunds never use adaptor signatures
                self.network,
            );

            let direct = if let (Some(direct_tx), Some(direct_refund_tx)) =
                (leaf.node.direct_tx.as_ref(), direct_refund_tx)
            {
                let direct_tx_out = first_output(direct_tx, &leaf.node.id, "direct tx")?;
                let sighash = sighash_from_tx(&direct_refund_tx, 0, direct_tx_out)?;
                Some(build_refund_signing_job(
                    &leaf.node.id,
                    &signing_key,
                    &verifying_key,
                    &signing_public_key,
                    direct_refund_tx,
                    *sighash.as_byte_array(),
                    commitments_at(direct_commitments, i)?,
                    None, // claim refunds never use adaptor signatures
                    self.network,
                ))
            } else {
                None
            };

            let direct_from_cpfp = if let Some(dfc_refund_tx) = direct_from_cpfp_refund_tx {
                let sighash = sighash_from_tx(&dfc_refund_tx, 0, node_tx_out)?;
                Some(build_refund_signing_job(
                    &leaf.node.id,
                    &signing_key,
                    &verifying_key,
                    &signing_public_key,
                    dfc_refund_tx,
                    *sighash.as_byte_array(),
                    commitments_at(direct_from_cpfp_commitments, i)?,
                    None, // claim refunds never use adaptor signatures
                    self.network,
                ))
            } else {
                None
            };

            leaf_jobs.push(LeafRefundJobs {
                cpfp,
                direct,
                direct_from_cpfp,
            });
        }

        let signed = sign_leaf_refunds(&self.spark_signer, leaf_jobs).await?;
        let (mut cpfp, direct, direct_from_cpfp) = into_user_signed_job_groups(signed)?;
        for (job, ladder) in cpfp.iter_mut().zip(refund_ladders) {
            job.refund_ladder = ladder;
        }
        Ok((cpfp, direct, direct_from_cpfp))
    }

    /// Signs the fee ladder for `refund_tx` with the leaf's key. `None` when the
    /// leaf is too small for one, or when the signer fails or returns a
    /// signature that does not verify: a claim should not fail over a ladder.
    async fn sign_refund_ladder(
        &self,
        leaf_id: &TreeNodeId,
        refund_tx: &Transaction,
    ) -> Option<operator_rpc::spark::FeeBumpLadder> {
        let fees = refund_ladder_fees(refund_tx);
        let prevout = refund_tx.output.first()?;
        let owner_key =
            XOnlyPublicKey::from_slice(prevout.script_pubkey.as_bytes().get(2..)?).ok()?;
        let value = prevout.value.to_sat();
        let mut rungs: Vec<Transaction> = fees
            .iter()
            .map(|fee| refund_rung_tx(refund_tx, value.saturating_sub(*fee)))
            .collect();
        if rungs.is_empty() {
            debug!("Leaf {leaf_id} is too small for a refund fee ladder");
            return None;
        }
        let sighashes = rungs
            .iter()
            .map(|rung| sighash_from_tx(rung, 0, prevout).map(bitcoin::hashes::Hash::to_byte_array))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let mut signatures = Vec::with_capacity(sighashes.len());
        for sighash in &sighashes {
            match self
                .spark_signer
                .sign_leaf_refund_spend(leaf_id, sighash)
                .await
            {
                Ok(signature) => signatures.push(signature),
                Err(e) => {
                    warn!(
                        "Keeping the anchored refund for leaf {leaf_id}: signing its fee ladder failed: {e}"
                    );
                    return None;
                }
            }
        }
        let secp = Secp256k1::verification_only();
        for ((rung, sighash), signature) in rungs.iter_mut().zip(&sighashes).zip(&signatures) {
            let message = Message::from_digest(*sighash);
            if secp
                .verify_schnorr(signature, &message, &owner_key)
                .is_err()
            {
                warn!(
                    "Keeping the anchored refund for leaf {leaf_id}: a fee ladder signature does not verify"
                );
                return None;
            }
            rung.input.first_mut()?.witness = Witness::from_slice(&[signature.serialize()]);
        }
        debug!(
            "Signed a refund fee ladder of {} rungs for leaf {leaf_id}",
            rungs.len()
        );
        Some(operator_rpc::spark::FeeBumpLadder {
            rung_table_version: LADDER_RUNG_TABLE_VERSION,
            rungs: rungs
                .iter()
                .map(|rung| operator_rpc::spark::FeeBumpRung {
                    signed_tx: bitcoin::consensus::serialize(rung),
                })
                .collect(),
        })
    }

    #[expect(clippy::unused_async)]
    pub async fn verify_pending_transfer(
        &self,
        transfer: &Transfer,
    ) -> Result<HashMap<TreeNodeId, EncryptedSecret>, ServiceError> {
        let mut leaf_key_map = HashMap::new();
        let secp = bitcoin::secp256k1::Secp256k1::new();

        for transfer_leaf in &transfer.leaves {
            // Build the payload: leaf_id + transfer_id + secret_cipher
            let leaf_id_string = transfer_leaf.leaf.id.to_string();
            let transfer_id_string = transfer.id.to_string();

            let mut payload = Vec::new();
            payload.extend_from_slice(leaf_id_string.as_bytes());
            payload.extend_from_slice(transfer_id_string.as_bytes());
            payload.extend_from_slice(&transfer_leaf.secret_cipher);

            // Hash the payload
            let digest = sha256::Hash::hash(&payload);
            let message = bitcoin::secp256k1::Message::from_digest(digest.to_byte_array());

            let Some(signature) = transfer_leaf.signature else {
                return Err(ServiceError::Generic(
                    "Transfer leaf signature is missing".to_string(),
                ));
            };
            // Verify the signature (signature is already a Signature type in TransferLeaf)
            secp.verify_ecdsa(&message, &signature, &transfer.sender_identity_public_key)
                .map_err(|e| ServiceError::SignatureVerificationFailed(e.to_string()))?;

            // Decrypt the secret cipher and get the corresponding public key
            // The signer persists the private key internally and returns the public key
            let private_key = EncryptedSecret::new(transfer_leaf.secret_cipher.clone());

            leaf_key_map.insert(transfer_leaf.leaf.id.clone(), private_key);
        }

        Ok(leaf_key_map)
    }

    async fn query_transfers_inner(
        &self,
        transfer_ids: &[TransferId],
        paging: PagingFilter,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        trace!(
            "Querying transfers with limit: {:?}, offset: {:?}",
            paging.limit, paging.offset
        );
        let order: crate::operator::rpc::spark::Order = paging.order.into();
        let resp = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_transfers(TransferFilter {
                // A payment's amount and fees read every receiver's part.
                include_all_participants: true,
                order: order.into(),
                transfer_ids: transfer_ids
                    .iter()
                    .map(std::string::ToString::to_string)
                    .collect(),
                participant: Some(Participant::SenderOrReceiverIdentityPublicKey(
                    self.spark_signer
                        .get_identity_public_key()
                        .await?
                        .serialize()
                        .to_vec(),
                )),
                network: self.network.to_proto_network() as i32,
                limit: paging.limit_i64(),
                offset: paging.offset_i64(),
                types: vec![
                    operator_rpc::spark::TransferType::Transfer.into(),
                    operator_rpc::spark::TransferType::PreimageSwap.into(),
                    operator_rpc::spark::TransferType::CooperativeExit.into(),
                    operator_rpc::spark::TransferType::UtxoSwap.into(),
                ],
                ..Default::default()
            })
            .await?;

        Ok(PagingResult {
            items: convert_page(resp.transfers, "transfer")?,
            next: paging.next_from_offset(resp.offset),
        })
    }

    /// Queries transfers for the current identity
    pub async fn query_transfers(
        &self,
        transfer_ids: &[TransferId],
        paging: Option<PagingFilter>,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        let transfers = match paging {
            Some(paging) => self.query_transfers_inner(transfer_ids, paging).await?,
            None => {
                pager(
                    |f| self.query_transfers_inner(transfer_ids, f),
                    PagingFilter::default(),
                )
                .await?
            }
        };
        Ok(transfers)
    }

    async fn query_pending_transfers_inner(
        &self,
        paging: PagingFilter,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        trace!(
            "Querying pending transfers with limit: {:?}, offset: {:?}",
            paging.limit, paging.offset
        );
        let resp = self
            .operator_pool
            .get_coordinator()
            .client
            .query_pending_transfers(operator_rpc::spark::TransferFilter {
                participant: Some(Participant::SenderOrReceiverIdentityPublicKey(
                    self.spark_signer
                        .get_identity_public_key()
                        .await?
                        .serialize()
                        .to_vec(),
                )),
                offset: paging.offset_i64(),
                limit: paging.limit_i64(),
                network: self.network.to_proto_network() as i32,
                include_all_participants: true,
                ..Default::default()
            })
            .await?;

        Ok(PagingResult {
            items: convert_page(resp.transfers, "transfer")?,
            next: paging.next_from_offset(resp.offset),
        })
    }

    /// Queries pending transfers from the operator
    pub async fn query_pending_transfers(
        &self,
        paging: Option<PagingFilter>,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        let transfers = match paging {
            Some(paging) => self.query_pending_transfers_inner(paging).await?,
            None => {
                pager(
                    |f| self.query_pending_transfers_inner(f),
                    PagingFilter::default(),
                )
                .await?
            }
        };
        Ok(transfers)
    }

    async fn query_claimable_receiver_transfers_inner(
        &self,
        paging: PagingFilter,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        trace!(
            "Querying pending (claimable) receiver transfers with limit: {:?}, offset: {:?}",
            paging.limit, paging.offset
        );
        let resp = self
            .operator_pool
            .get_coordinator()
            .client
            .query_pending_transfers(operator_rpc::spark::TransferFilter {
                network: self.network.to_proto_network() as i32,
                participant: Some(Participant::ReceiverIdentityPublicKey(
                    self.spark_signer
                        .get_identity_public_key()
                        .await?
                        .serialize()
                        .to_vec(),
                )),
                offset: paging.offset_i64(),
                limit: paging.limit_i64(),
                // A transfer is returned while this wallet's own part of it is
                // unclaimed, whatever its other receivers have claimed. This
                // flag only adds their parts to each transfer returned.
                include_all_participants: true,
                ..Default::default()
            })
            .await?;

        Ok(PagingResult {
            items: convert_page(resp.transfers, "transfer")?,
            next: paging.next_from_offset(resp.offset),
        })
    }

    /// Queries pending transfers from the operator
    pub async fn query_claimable_receiver_transfers(
        &self,
        paging: Option<PagingFilter>,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        let transfers = match paging {
            Some(paging) => {
                self.query_claimable_receiver_transfers_inner(paging)
                    .await?
            }
            None => {
                pager(
                    |f| self.query_claimable_receiver_transfers_inner(f),
                    PagingFilter::default(),
                )
                .await?
            }
        };
        Ok(transfers)
    }

    /// Queries the HTLCs this wallet receives that still wait for their preimage.
    /// The pending queries leave these out: they are not claimable yet.
    pub async fn query_held_receiver_transfers(
        &self,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        pager(
            |f| self.query_held_receiver_transfers_inner(f),
            PagingFilter::default(),
        )
        .await
    }

    async fn query_held_receiver_transfers_inner(
        &self,
        paging: PagingFilter,
    ) -> Result<PagingResult<Transfer>, ServiceError> {
        let resp = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_transfers(TransferFilter {
                participant: Some(Participant::ReceiverIdentityPublicKey(
                    self.spark_signer
                        .get_identity_public_key()
                        .await?
                        .serialize()
                        .to_vec(),
                )),
                network: self.network.to_proto_network().into(),
                limit: paging.limit_i64(),
                offset: paging.offset_i64(),
                types: vec![operator_rpc::spark::TransferType::PreimageSwap.into()],
                statuses: vec![
                    operator_rpc::spark::TransferStatus::SenderKeyTweakPending.into(),
                    operator_rpc::spark::TransferStatus::SenderInitiatedCoordinator.into(),
                ],
                include_all_participants: true,
                ..Default::default()
            })
            .await?;

        Ok(PagingResult {
            items: convert_page(resp.transfers, "transfer")?,
            next: paging.next_from_offset(resp.offset),
        })
    }

    pub async fn query_transfer(
        &self,
        transfer_id: &TransferId,
    ) -> Result<Option<Transfer>, ServiceError> {
        trace!("Querying transfer with id: {}", transfer_id);
        let response = self
            .operator_pool
            .get_coordinator()
            .client
            .query_all_transfers(TransferFilter {
                participant: Some(Participant::SenderOrReceiverIdentityPublicKey(
                    self.spark_signer
                        .get_identity_public_key()
                        .await?
                        .serialize()
                        .to_vec(),
                )),
                transfer_ids: vec![transfer_id.to_string()],
                network: self.network.to_proto_network() as i32,
                include_all_participants: true,
                ..Default::default()
            })
            .await?;

        match response.transfers.first() {
            Some(transfer) => {
                let transfer = transfer.clone().try_into()?;
                Ok(Some(transfer))
            }
            None => Ok(None),
        }
    }
}

fn first_output<'a>(
    tx: &'a bitcoin::Transaction,
    node_id: &TreeNodeId,
    what: &str,
) -> Result<&'a bitcoin::TxOut, ServiceError> {
    tx.output.first().ok_or_else(|| {
        ServiceError::ValidationError(format!("leaf {node_id} {what} has no outputs"))
    })
}

/// Reads the node tx timelock sequence, erroring when the tx has no inputs.
fn node_timelock(
    node_tx: &bitcoin::Transaction,
    node_id: &TreeNodeId,
) -> Result<Sequence, ServiceError> {
    node_tx
        .input
        .first()
        .map(|input| input.sequence)
        .ok_or_else(|| {
            ServiceError::ValidationError(format!("leaf {node_id} node tx has no inputs"))
        })
}

#[cfg(test)]
mod tests {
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
        Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Witness,
        absolute::LockTime, transaction::Version,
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
}
