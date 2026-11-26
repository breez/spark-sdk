use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{Debug, Display};
use std::str::FromStr;
use std::sync::{Arc, LazyLock};

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::ecdsa::Signature;
use bitcoin::{ScriptBuf, Transaction, Txid};
use bitcoin::{
    consensus::deserialize,
    secp256k1::{PublicKey, Secp256k1, VerifyOnly},
};
use frost_secp256k1_tr::round2::SignatureShare;
use frost_secp256k1_tr::{
    Identifier,
    round1::{NonceCommitment, SigningCommitments},
};
use platform_utils::time::SystemTime;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::address::SparkAddress;
use crate::core::Network;
use crate::operator::rpc as operator_rpc;
use crate::operator::rpc::spark::PreimageRequestRole;
use crate::signer::{
    FrostAdaptor, FrostJob, FrostShareResult, LeafSigningKey, SignerError, SparkSigner,
};
use crate::ssp::BitcoinNetwork;
use crate::token::bech32m_encode_token_id;
use crate::token::{TokenMetadata, TokenOutput, TokenOutputWithPrevOut};
use crate::tree::{SigningKeyshare, TreeNode, TreeNodeId, TreeNodeStatus};
use crate::utils::byte_padding::BytePadding;
use crate::utils::frost::sign_frost_batch;
use crate::utils::time::{prost_timestamp_to_secs, prost_timestamp_to_web_time};
use crate::utils::transactions::is_ephemeral_anchor_output;

use super::ServiceError;

pub use crate::ssp::LightningSendRequestStatus;

impl From<crate::Network> for operator_rpc::spark::Network {
    fn from(network: crate::Network) -> Self {
        match network {
            crate::Network::Mainnet => operator_rpc::spark::Network::Mainnet,
            crate::Network::Regtest => operator_rpc::spark::Network::Regtest,
            crate::Network::Testnet => operator_rpc::spark::Network::Testnet,
            crate::Network::Signet => operator_rpc::spark::Network::Signet,
        }
    }
}

impl From<BitcoinNetwork> for Network {
    fn from(value: BitcoinNetwork) -> Self {
        match value {
            BitcoinNetwork::Mainnet => Network::Mainnet,
            BitcoinNetwork::Testnet => Network::Testnet,
            BitcoinNetwork::Signet => Network::Signet,
            BitcoinNetwork::Regtest => Network::Regtest,
        }
    }
}

impl From<Network> for BitcoinNetwork {
    fn from(value: Network) -> Self {
        match value {
            Network::Mainnet => BitcoinNetwork::Mainnet,
            Network::Testnet => BitcoinNetwork::Testnet,
            Network::Signet => BitcoinNetwork::Signet,
            Network::Regtest => BitcoinNetwork::Regtest,
        }
    }
}

pub(crate) fn to_proto_signing_commitments(
    signing_commitments: &BTreeMap<Identifier, SigningCommitments>,
) -> Result<HashMap<String, operator_rpc::common::SigningCommitment>, ServiceError> {
    let mut proto_signing_commitments = HashMap::new();
    for (identifier, signing_commitment) in signing_commitments {
        proto_signing_commitments.insert(
            hex::encode(identifier.serialize()),
            operator_rpc::common::SigningCommitment {
                hiding: signing_commitment.hiding().serialize()?,
                binding: signing_commitment.binding().serialize()?,
            },
        );
    }
    Ok(proto_signing_commitments)
}

impl TryFrom<SigningCommitments> for operator_rpc::common::SigningCommitment {
    type Error = ServiceError;

    fn try_from(signing_commitment: SigningCommitments) -> Result<Self, Self::Error> {
        Ok(operator_rpc::common::SigningCommitment {
            hiding: signing_commitment.hiding().serialize()?,
            binding: signing_commitment.binding().serialize()?,
        })
    }
}

impl TryFrom<operator_rpc::common::SigningCommitment> for SigningCommitments {
    type Error = ServiceError;

    fn try_from(
        proto_signing_commitments: operator_rpc::common::SigningCommitment,
    ) -> Result<Self, Self::Error> {
        Ok(SigningCommitments::new(
            NonceCommitment::deserialize(&proto_signing_commitments.hiding)?,
            NonceCommitment::deserialize(&proto_signing_commitments.binding)?,
        ))
    }
}

pub struct SignedTx {
    pub node_id: TreeNodeId,
    pub signing_public_key: PublicKey,
    pub tx: Transaction,
    pub user_signature: SignatureShare,
    pub signing_commitments: BTreeMap<Identifier, SigningCommitments>,
    pub self_nonce_commitment: SigningCommitments,
    pub network: Network,
}

/// Result of preparing a transfer request, containing both the RPC request and
/// the signed transaction data needed for later FROST aggregation (e.g., in swap v3).
pub struct PreparedTransferRequest {
    pub transfer_request: operator_rpc::spark::StartTransferRequest,
    pub cpfp_signed_txs: Vec<SignedTx>,
}

impl AsRef<SignedTx> for SignedTx {
    fn as_ref(&self) -> &SignedTx {
        self
    }
}

impl TryFrom<&SignedTx> for operator_rpc::spark::UserSignedTxSigningJob {
    type Error = ServiceError;

    fn try_from(signed_tx: &SignedTx) -> Result<Self, Self::Error> {
        Ok(operator_rpc::spark::UserSignedTxSigningJob {
            subuser_contributions: Vec::new(),
            leaf_id: signed_tx.node_id.to_string(),
            signing_public_key: signed_tx.signing_public_key.serialize().to_vec(),
            raw_tx: bitcoin::consensus::serialize(&signed_tx.tx),
            signing_nonce_commitment: Some(signed_tx.self_nonce_commitment.try_into()?),
            signing_commitments: Some(operator_rpc::spark::SigningCommitments {
                signing_commitments: to_proto_signing_commitments(&signed_tx.signing_commitments)?,
            }),
            user_signature: signed_tx.user_signature.serialize().clone(),
            additional_inputs: vec![],
            refund_ladder: None,
        })
    }
}

/// One refund transaction's FROST job paired with the metadata that rebuilds its
/// signed form once the batched share returns.
pub(crate) struct RefundJob {
    pub job: FrostJob,
    pub pending: PendingRefundSignature,
}

/// A leaf's refund jobs: the cpfp variant always, the direct variants when the
/// leaf carries them. Field position encodes the variant, so no runtime tag is
/// needed and a share can never be routed to the wrong bucket.
pub(crate) struct LeafRefundJobs {
    pub cpfp: RefundJob,
    pub direct: Option<RefundJob>,
    pub direct_from_cpfp: Option<RefundJob>,
}

/// A leaf's signed refund transactions, mirroring `LeafRefundJobs` field for
/// field.
pub(crate) struct SignedLeafRefunds {
    pub cpfp: SignedTx,
    pub direct: Option<SignedTx>,
    pub direct_from_cpfp: Option<SignedTx>,
}

/// The metadata that rebuilds a refund transaction's signed form once its
/// batched FROST share returns.
pub(crate) struct PendingRefundSignature {
    pub node_id: TreeNodeId,
    pub signing_public_key: PublicKey,
    pub refund_tx: Transaction,
    pub operator_commitments: BTreeMap<Identifier, SigningCommitments>,
    pub network: Network,
}

impl PendingRefundSignature {
    /// Combines the batched share into the signed refund transaction.
    #[expect(clippy::needless_pass_by_value)]
    pub(crate) fn into_signed_tx(self, share: FrostShareResult) -> SignedTx {
        SignedTx {
            node_id: self.node_id,
            signing_public_key: self.signing_public_key,
            tx: self.refund_tx,
            user_signature: share.signature_share,
            signing_commitments: self.operator_commitments,
            self_nonce_commitment: share.commitment,
            network: self.network,
        }
    }
}

/// Which optional refund variants a leaf carries. Regroups a flat, field-ordered
/// stream of signed refunds back into per-leaf buckets, matching the order
/// [`LeafRefundJobs::flatten_into`] emitted them.
struct LeafRefundShape {
    has_direct: bool,
    has_direct_from_cpfp: bool,
}

impl LeafRefundJobs {
    /// Moves this leaf's jobs and pending metadata into the shared batch buffers
    /// in field order (cpfp, then direct, then direct-from-cpfp), returning the
    /// variant shape needed to regroup the shares.
    fn flatten_into(
        self,
        jobs: &mut Vec<FrostJob>,
        pending: &mut Vec<PendingRefundSignature>,
    ) -> LeafRefundShape {
        let shape = LeafRefundShape {
            has_direct: self.direct.is_some(),
            has_direct_from_cpfp: self.direct_from_cpfp.is_some(),
        };
        for refund in std::iter::once(self.cpfp)
            .chain(self.direct)
            .chain(self.direct_from_cpfp)
        {
            jobs.push(refund.job);
            pending.push(refund.pending);
        }
        shape
    }
}

impl LeafRefundShape {
    /// Pulls one signed refund per present variant from `signed`, in the same
    /// field order as [`LeafRefundJobs::flatten_into`].
    fn rebuild(
        self,
        signed: &mut impl Iterator<Item = SignedTx>,
    ) -> Result<SignedLeafRefunds, SignerError> {
        let cpfp = next_signed(signed)?;
        let direct = self.has_direct.then(|| next_signed(signed)).transpose()?;
        let direct_from_cpfp = self
            .has_direct_from_cpfp
            .then(|| next_signed(signed))
            .transpose()?;
        Ok(SignedLeafRefunds {
            cpfp,
            direct,
            direct_from_cpfp,
        })
    }
}

fn next_signed(signed: &mut impl Iterator<Item = SignedTx>) -> Result<SignedTx, SignerError> {
    signed
        .next()
        .ok_or_else(|| SignerError::Generic("sign_frost returned too few shares".to_string()))
}

/// Signs every leaf's refund jobs in one batched `sign_frost` call, then
/// reattaches the shares. Flatten and rebuild walk the same fields in the same
/// order, and the count is length-checked inside `sign_frost_batch`, so the
/// single reliance on share ordering is confined here.
pub(crate) async fn sign_leaf_refunds(
    spark_signer: &Arc<dyn SparkSigner>,
    leaves: Vec<LeafRefundJobs>,
) -> Result<Vec<SignedLeafRefunds>, SignerError> {
    // Flatten to parallel job/pending buffers, remembering each leaf's variant
    // shape so the flat share stream can be regrouped per leaf.
    let mut jobs = Vec::new();
    let mut pending = Vec::new();
    let shapes: Vec<LeafRefundShape> = leaves
        .into_iter()
        .map(|leaf| leaf.flatten_into(&mut jobs, &mut pending))
        .collect();

    let signed = sign_frost_batch(spark_signer, jobs, pending).await?;
    let mut signed = signed.into_iter().map(|(p, share)| p.into_signed_tx(share));
    shapes
        .into_iter()
        .map(|shape| shape.rebuild(&mut signed))
        .collect()
}

/// Splits signed leaf refunds into per-variant `SignedTx` buckets. Each bucket
/// keeps leaf order.
pub(crate) fn into_signed_tx_groups(
    signed: Vec<SignedLeafRefunds>,
) -> (Vec<SignedTx>, Vec<SignedTx>, Vec<SignedTx>) {
    let mut cpfp = Vec::with_capacity(signed.len());
    let mut direct = Vec::with_capacity(signed.len());
    let mut direct_from_cpfp = Vec::with_capacity(signed.len());
    for s in signed {
        cpfp.push(s.cpfp);
        if let Some(d) = s.direct {
            direct.push(d);
        }
        if let Some(d) = s.direct_from_cpfp {
            direct_from_cpfp.push(d);
        }
    }
    (cpfp, direct, direct_from_cpfp)
}

/// Per-variant operator-facing signing jobs (cpfp, direct, direct-from-cpfp).
pub(crate) type UserSignedJobGroups = (
    Vec<operator_rpc::spark::UserSignedTxSigningJob>,
    Vec<operator_rpc::spark::UserSignedTxSigningJob>,
    Vec<operator_rpc::spark::UserSignedTxSigningJob>,
);

/// Splits signed leaf refunds into per-variant operator-facing signing jobs.
pub(crate) fn into_user_signed_job_groups(
    signed: Vec<SignedLeafRefunds>,
) -> Result<UserSignedJobGroups, ServiceError> {
    let (cpfp, direct, direct_from_cpfp) = into_signed_tx_groups(signed);
    Ok((to_jobs(cpfp)?, to_jobs(direct)?, to_jobs(direct_from_cpfp)?))
}

#[expect(clippy::needless_pass_by_value)]
fn to_jobs(
    txs: Vec<SignedTx>,
) -> Result<Vec<operator_rpc::spark::UserSignedTxSigningJob>, ServiceError> {
    txs.iter().map(std::convert::TryInto::try_into).collect()
}

/// Builds the [`RefundJob`] for one refund transaction: the FROST job plus the
/// metadata that rebuilds its signed form. Pure client-side work: no signing.
/// Signature aggregation happens later, when the returned share is combined with
/// operator signatures.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_refund_signing_job(
    node_id: &TreeNodeId,
    signing_key: &LeafSigningKey,
    verifying_key: &PublicKey,
    signing_public_key: &PublicKey,
    refund_tx: Transaction,
    sighash: [u8; 32],
    operator_commitments: BTreeMap<Identifier, SigningCommitments>,
    adaptor: Option<FrostAdaptor>,
    network: Network,
) -> RefundJob {
    let job = FrostJob {
        derivation: signing_key.into(),
        sighash,
        verifying_key: *verifying_key,
        operator_commitments: operator_commitments.clone(),
        adaptor,
    };
    let pending = PendingRefundSignature {
        node_id: node_id.clone(),
        signing_public_key: *signing_public_key,
        refund_tx,
        operator_commitments,
        network,
    };
    RefundJob { job, pending }
}

pub struct SigningResult {
    pub signing_commitments: BTreeMap<Identifier, SigningCommitments>,
    pub signature_shares: BTreeMap<Identifier, SignatureShare>,
    pub public_keys: BTreeMap<Identifier, PublicKey>,
}

impl TryFrom<&operator_rpc::spark::SigningResult> for SigningResult {
    type Error = ServiceError;

    fn try_from(signing_result: &operator_rpc::spark::SigningResult) -> Result<Self, Self::Error> {
        Ok(SigningResult {
            signing_commitments: map_signing_nonce_commitments(
                &signing_result.signing_nonce_commitments,
            )?,
            signature_shares: map_signature_shares(&signing_result.signature_shares)?,
            public_keys: map_public_keys(&signing_result.public_keys)?,
        })
    }
}

pub(crate) fn map_public_keys(
    source: &HashMap<String, Vec<u8>>,
) -> Result<BTreeMap<Identifier, PublicKey>, ServiceError> {
    let mut public_keys = BTreeMap::new();
    for (identifier, public_key) in source {
        let identifier = Identifier::deserialize(
            &hex::decode(identifier).map_err(|_| ServiceError::InvalidIdentifier)?,
        )
        .map_err(|_| ServiceError::InvalidIdentifier)?;
        let public_key =
            PublicKey::from_slice(public_key).map_err(|_| ServiceError::InvalidPublicKey)?;
        public_keys.insert(identifier, public_key);
    }

    Ok(public_keys)
}

pub(crate) fn map_signature_shares(
    source: &HashMap<String, Vec<u8>>,
) -> Result<BTreeMap<Identifier, SignatureShare>, ServiceError> {
    let mut signature_shares = BTreeMap::new();
    for (identifier, signature_share) in source {
        let identifier = Identifier::deserialize(
            &hex::decode(identifier).map_err(|_| ServiceError::InvalidIdentifier)?,
        )
        .map_err(|_| ServiceError::InvalidIdentifier)?;
        let signature_share = SignatureShare::deserialize(signature_share)
            .map_err(|_| ServiceError::InvalidSignatureShare)?;
        signature_shares.insert(identifier, signature_share);
    }

    Ok(signature_shares)
}

pub(crate) fn map_signing_nonce_commitments(
    source: &HashMap<String, operator_rpc::common::SigningCommitment>,
) -> Result<BTreeMap<Identifier, SigningCommitments>, ServiceError> {
    let mut nonce_commitments = BTreeMap::new();
    for (identifier, commitment) in source {
        let identifier = Identifier::deserialize(
            &hex::decode(identifier).map_err(|_| ServiceError::InvalidIdentifier)?,
        )
        .map_err(|_| ServiceError::InvalidIdentifier)?;
        let commitments = SigningCommitments::new(
            NonceCommitment::deserialize(&commitment.hiding)
                .map_err(|_| ServiceError::InvalidSignatureShare)?,
            NonceCommitment::deserialize(&commitment.binding)
                .map_err(|_| ServiceError::InvalidSignatureShare)?,
        );
        nonce_commitments.insert(identifier, commitments);
    }

    Ok(nonce_commitments)
}

/// Splits a flat list of signing commitments returned by
/// `get_signing_commitments` into the three refund-transaction variants
/// (CPFP, direct, direct-from-CPFP).
///
/// `get_signing_commitments` lays out commitments as
/// `[A1, B1, A2, B2, A3, B3]` for `node_ids = [A, B], count = 3`, i.e.
/// `node_id_count` entries per variant, three variants in a row.
///
/// Returns `InvalidInput` if `node_id_count == 0` (which would otherwise
/// cause `Vec::chunks(0)` to panic) and a generic error if the total
/// length doesn't match `3 * node_id_count`.
pub(crate) fn split_signing_commitments_by_variant<T>(
    commitments: &[T],
    node_id_count: usize,
) -> Result<[&[T]; 3], ServiceError> {
    if node_id_count == 0 {
        return Err(ServiceError::InvalidInput(
            "cannot request signing commitments for zero nodes".to_string(),
        ));
    }
    let expected = node_id_count.checked_mul(3).ok_or_else(|| {
        ServiceError::InvalidInput("node count overflow computing commitment total".to_string())
    })?;
    if commitments.len() != expected {
        return Err(ServiceError::Generic(format!(
            "expected {expected} signing commitments, got {}",
            commitments.len()
        )));
    }
    let (cpfp, rest) = commitments.split_at(node_id_count);
    let (direct, direct_from_cpfp) = rest.split_at(node_id_count);
    Ok([cpfp, direct, direct_from_cpfp])
}

/// A leaf being sent, with the key it is held under.
#[derive(Debug)]
pub struct LeafKeyTweak {
    pub node: TreeNode,
    pub signing_key: LeafSigningKey,
}

// TODO: verify if the optional times should be optional
#[derive(Clone, Debug)]
pub struct Transfer {
    pub id: TransferId,
    pub sender_identity_public_key: PublicKey,
    pub receiver_identity_public_key: PublicKey,
    pub status: TransferStatus,
    pub expiry_time: Option<u64>,
    pub leaves: Vec<TransferLeaf>,
    pub created_time: Option<u64>,
    pub updated_time: Option<u64>,
    pub transfer_type: TransferType,
    pub spark_invoice: Option<String>,
    /// The receivers with the part each gets. A payment that also pays out
    /// fees has several. Every view this wallet reads lists all of them,
    /// since it always asks for `include_all_participants`.
    pub receivers: Vec<TransferReceiver>,
}

impl Transfer {
    /// What the transfer carries in all: its receivers' parts, or its
    /// leaves when no receivers are listed.
    pub fn total_sats(&self) -> u64 {
        if self.receivers.is_empty() {
            return self
                .leaves
                .iter()
                .fold(0u64, |sum, l| sum.saturating_add(l.leaf.value));
        }
        self.receivers
            .iter()
            .fold(0u64, |sum, r| sum.saturating_add(r.amount_sats))
    }

    /// Whether this transfer spends every one of the `submitted` leaves.
    pub(crate) fn spends<'a>(&self, submitted: impl IntoIterator<Item = &'a TreeNodeId>) -> bool {
        let spent: HashSet<&TreeNodeId> = self.leaves.iter().map(|l| &l.leaf.id).collect();
        submitted.into_iter().all(|id| spent.contains(id))
    }

    /// Whether `receiver` has claimed its part. A transfer with several
    /// receivers completes only once every one of them has.
    pub fn claimed_by(&self, receiver: &PublicKey) -> bool {
        self.status == TransferStatus::Completed
            || self.receiver(receiver).is_some_and(|r| r.completed)
    }

    /// `receiver`'s part, when the operators show it.
    pub fn receiver(&self, receiver: &PublicKey) -> Option<&TransferReceiver> {
        self.receivers
            .iter()
            .find(|r| r.identity_public_key == *receiver)
    }

    /// The transfer as `receiver` claims it: only the leaves naming its
    /// receiver row, or every leaf when the leaves name no receiver. The
    /// operators reject a claim of anything but a receiver's whole own set.
    #[must_use]
    pub fn scoped_to(&self, receiver: &PublicKey) -> Transfer {
        let own_id = self.receiver(receiver).map(|r| r.id.clone());
        let mut scoped = self.clone();
        scoped
            .leaves
            .retain(|leaf| match (&leaf.transfer_receiver_id, &own_id) {
                (Some(leaf_receiver), Some(own)) => leaf_receiver == own,
                _ => true,
            });
        scoped
    }
}

/// One receiver of a transfer and its part of the transfer's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferReceiver {
    /// What this receiver's leaves name as their `transfer_receiver_id`.
    pub id: String,
    pub identity_public_key: PublicKey,
    pub amount_sats: u64,
    /// Whether this receiver has claimed its part.
    pub completed: bool,
}

impl TryFrom<operator_rpc::spark::TransferReceiver> for TransferReceiver {
    type Error = ServiceError;

    fn try_from(receiver: operator_rpc::spark::TransferReceiver) -> Result<Self, Self::Error> {
        Ok(TransferReceiver {
            id: receiver.id.clone(),
            identity_public_key: PublicKey::from_slice(&receiver.identity_public_key).map_err(
                |e| ServiceError::Generic(format!("Invalid transfer receiver public key: {e}")),
            )?,
            amount_sats: receiver.amount_sats,
            completed: receiver.status() == operator_rpc::spark::TransferReceiverStatus::Completed,
        })
    }
}

/// Converts a page of operator records, dropping the ones that fail.
///
/// Nothing converting is an error: an empty page terminates paging, so returning one
/// would truncate the history instead of reporting the bad data.
pub(crate) fn convert_page<T, U>(records: Vec<T>, kind: &str) -> Result<Vec<U>, ServiceError>
where
    T: TryInto<U, Error = ServiceError>,
{
    let total = records.len();
    let converted: Vec<U> = records
        .into_iter()
        .enumerate()
        .filter_map(|(index, record)| {
            record
                .try_into()
                .inspect_err(|e| warn!("Skipping malformed {kind} at page index {index}: {e:?}"))
                .ok()
        })
        .collect();

    if total > 0 && converted.is_empty() {
        return Err(ServiceError::ValidationError(format!(
            "no valid {kind} in a page of {total}"
        )));
    }

    Ok(converted)
}

/// Rejects an out-of-range timestamp rather than returning `None`, which is already taken:
/// it means the operator did not set the field.
fn transfer_timestamp_secs(
    timestamp: Option<prost_types::Timestamp>,
    field: &str,
) -> Result<Option<u64>, ServiceError> {
    timestamp
        .map(|ts| {
            prost_timestamp_to_secs(&ts)
                .ok_or_else(|| ServiceError::ValidationError(format!("invalid transfer {field}")))
        })
        .transpose()
}

impl TryFrom<operator_rpc::spark::Transfer> for Transfer {
    type Error = ServiceError;

    // The single-sender and single-receiver fields are deprecated upstream in favour of
    // `senders` and `receivers`, which this SDK does not read yet.
    #[allow(deprecated)]
    fn try_from(transfer: operator_rpc::spark::Transfer) -> Result<Self, Self::Error> {
        let id = TransferId::from_str(&transfer.id)
            .map_err(|_| ServiceError::Generic("Invalid transfer id".to_string()))?;

        let sender_identity_public_key =
            PublicKey::from_slice(&transfer.sender_identity_public_key).map_err(|_| {
                ServiceError::Generic("Invalid sender identity public key".to_string())
            })?;

        let receiver_identity_public_key =
            PublicKey::from_slice(&transfer.receiver_identity_public_key).map_err(|_| {
                ServiceError::Generic("Invalid receiver identity public key".to_string())
            })?;

        let status = decode_proto_enum::<operator_rpc::spark::TransferStatus, _>(
            transfer.status,
            TransferStatus::Unknown,
            "transfer status",
        );

        let transfer_type = decode_proto_enum::<operator_rpc::spark::TransferType, _>(
            transfer.r#type,
            TransferType::Unknown,
            "transfer type",
        );

        let leaves = transfer
            .leaves
            .into_iter()
            .map(std::convert::TryInto::try_into)
            .collect::<Result<Vec<_>, _>>()?;

        let expiry_time = transfer_timestamp_secs(transfer.expiry_time, "expiry_time")?;

        let created_time = transfer_timestamp_secs(transfer.created_time, "created_time")?;

        let updated_time = transfer_timestamp_secs(transfer.updated_time, "updated_time")?;

        let spark_invoice = if transfer.spark_invoice.is_empty() {
            None
        } else {
            Some(transfer.spark_invoice)
        };

        let receivers = transfer
            .receivers
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<Vec<_>, _>>()?;

        Ok(Transfer {
            id,
            sender_identity_public_key,
            receiver_identity_public_key,
            status,
            expiry_time,
            leaves,
            created_time,
            updated_time,
            transfer_type,
            spark_invoice,
            receivers,
        })
    }
}

#[derive(Clone, Debug)]
pub struct TransferLeaf {
    pub leaf: TreeNode,
    pub secret_cipher: Vec<u8>,
    pub signature: Option<Signature>,
    pub intermediate_refund_tx: Transaction,
    pub intermediate_direct_refund_tx: Option<Transaction>,
    pub intermediate_direct_from_cpfp_refund_tx: Option<Transaction>,
    /// The receiver of a transfer with several receivers this leaf goes to.
    /// `None` when the operators name none.
    pub transfer_receiver_id: Option<String>,
}

impl TransferLeaf {
    pub fn leaf_with_intermediate_txs(&self) -> TreeNode {
        TreeNode {
            refund_tx: Some(self.intermediate_refund_tx.clone()),
            direct_refund_tx: self.intermediate_direct_refund_tx.clone(),
            direct_from_cpfp_refund_tx: self.intermediate_direct_from_cpfp_refund_tx.clone(),
            ..self.leaf.clone()
        }
    }
}

impl TryFrom<operator_rpc::spark::TransferLeaf> for TransferLeaf {
    type Error = ServiceError;

    fn try_from(leaf: operator_rpc::spark::TransferLeaf) -> Result<Self, Self::Error> {
        let tree_node = leaf
            .leaf
            .ok_or_else(|| ServiceError::Generic("Missing leaf node".to_string()))?
            .try_into()?;

        let intermediate_refund_tx = deserialize(&leaf.intermediate_refund_tx).map_err(|_| {
            ServiceError::Generic("Invalid intermediate refund transaction".to_string())
        })?;
        let intermediate_direct_refund_tx = if leaf.intermediate_direct_refund_tx.is_empty() {
            None
        } else {
            Some(
                deserialize(&leaf.intermediate_direct_refund_tx).map_err(|_| {
                    ServiceError::Generic(
                        "Invalid intermediate direct refund transaction".to_string(),
                    )
                })?,
            )
        };
        let intermediate_direct_from_cpfp_refund_tx =
            if leaf.intermediate_direct_from_cpfp_refund_tx.is_empty() {
                None
            } else {
                Some(
                    deserialize(&leaf.intermediate_direct_from_cpfp_refund_tx).map_err(|_| {
                        ServiceError::Generic(
                            "Invalid intermediate direct from CPFP refund transaction".to_string(),
                        )
                    })?,
                )
            };

        // The operators send the signature as raw bytes or as a typed signature;
        // both carry the same DER or compact encoding.
        let signature_bytes = match &leaf.sig {
            Some(operator_rpc::spark::transfer_leaf::Sig::Signature(bytes)) => bytes.as_slice(),
            Some(operator_rpc::spark::transfer_leaf::Sig::TypedSignature(typed)) => {
                typed.signature.as_slice()
            }
            None => &[],
        };
        let signature = match signature_bytes.len() {
            0 => None,
            64 => Some(
                bitcoin::secp256k1::ecdsa::Signature::from_compact(signature_bytes)
                    .map_err(|_| ServiceError::Generic("Invalid signature format".to_string()))?,
            ),
            _ => Some(
                bitcoin::secp256k1::ecdsa::Signature::from_der(signature_bytes)
                    .map_err(|_| ServiceError::Generic("Invalid signature format".to_string()))?,
            ),
        };

        Ok(TransferLeaf {
            leaf: tree_node,
            secret_cipher: leaf.secret_cipher,
            signature,
            intermediate_refund_tx,
            intermediate_direct_refund_tx,
            intermediate_direct_from_cpfp_refund_tx,
            transfer_receiver_id: Some(leaf.transfer_receiver_id).filter(|id| !id.is_empty()),
        })
    }
}

/// Shared context: `Secp256k1::new()` allocates on every call, and leaf
/// validation runs once per node per operator on every refresh.
static SECP_VERIFY: LazyLock<Secp256k1<VerifyOnly>> = LazyLock::new(Secp256k1::verification_only);

/// Attempts to find the leaf's value from the node transaction's output.
/// Returns `None` if we don't understand the node transaction's shape.
pub(crate) fn leaf_output_value(
    node_tx: &Transaction,
    verifying_public_key: &PublicKey,
) -> Option<u64> {
    let output = match node_tx.output.as_slice() {
        [output] => output,
        [output, anchor] if is_ephemeral_anchor_output(anchor) => output,
        _ => return None,
    };
    let expected_script = ScriptBuf::new_p2tr(
        &SECP_VERIFY,
        verifying_public_key.x_only_public_key().0,
        None,
    );
    (output.script_pubkey == expected_script).then(|| output.value.to_sat())
}

impl TryFrom<operator_rpc::spark::TreeNode> for TreeNode {
    type Error = ServiceError;

    fn try_from(node: operator_rpc::spark::TreeNode) -> Result<Self, Self::Error> {
        let id = node
            .id
            .parse()
            .map_err(|_| ServiceError::Generic(format!("Invalid node id: {}", node.id)))?;

        let parent_node_id = match node.parent_node_id {
            Some(parent_id) => Some(parent_id.parse().map_err(|_| {
                ServiceError::Generic(format!("Invalid parent node id: {parent_id}"))
            })?),
            None => None,
        };

        let node_tx: Transaction = deserialize(&node.node_tx)
            .map_err(|_| ServiceError::Generic("Invalid node transaction".to_string()))?;

        let refund_tx = if node.refund_tx.is_empty() {
            None
        } else {
            Some(
                deserialize(&node.refund_tx)
                    .map_err(|_| ServiceError::Generic("Invalid refund transaction".to_string()))?,
            )
        };

        let direct_tx = if node.direct_tx.is_empty() {
            None
        } else {
            Some(
                deserialize(&node.direct_tx)
                    .map_err(|_| ServiceError::Generic("Invalid direct transaction".to_string()))?,
            )
        };

        let direct_refund_tx = if node.direct_refund_tx.is_empty() {
            None
        } else {
            Some(deserialize(&node.direct_refund_tx).map_err(|_| {
                ServiceError::Generic("Invalid direct refund transaction".to_string())
            })?)
        };

        let direct_from_cpfp_refund_tx = if node.direct_from_cpfp_refund_tx.is_empty() {
            None
        } else {
            Some(deserialize(&node.direct_from_cpfp_refund_tx).map_err(|_| {
                ServiceError::Generic("Invalid direct from CPFP refund transaction".to_string())
            })?)
        };

        let verifying_public_key = PublicKey::from_slice(&node.verifying_public_key)
            .map_err(|_| ServiceError::Generic("Invalid verifying public key".to_string()))?;

        let owner_identity_public_key = if node.owner_identity_public_key.is_empty() {
            warn!("Node {} has empty owner_identity_public_key", node.id);
            None
        } else {
            Some(
                PublicKey::from_slice(&node.owner_identity_public_key).map_err(|_| {
                    ServiceError::Generic("Invalid owner identity public key".to_string())
                })?,
            )
        };

        let signing_keyshare = node
            .signing_keyshare
            .ok_or_else(|| ServiceError::Generic("Missing signing keyshare".to_string()))?
            .try_into()?;

        let status = TreeNodeStatus::from(node.status.as_str());

        if refund_tx.is_some() {
            match leaf_output_value(&node_tx, &verifying_public_key) {
                Some(value) if value != node.value => warn!(
                    "Node {} reports value {} but its transaction carries {value}",
                    node.id, node.value
                ),
                None => warn!(
                    "Node {} transaction backs no value for the reported {}",
                    node.id, node.value
                ),
                Some(_) => {}
            }
        }

        // `vout` is the index the node's transaction spends in its parent.
        // Operators predating buildonspark/spark@c8bfcfcf ("Use leaf parent vout
        // in renew signing") report the index the leaf held under its previous
        // parent when renewing a timelock, and that fix only rewrites the index
        // on a leaf's next renewal.
        if let Some(vout) = node_tx
            .input
            .first()
            .map(|input| input.previous_output.vout)
            && vout != node.vout
        {
            warn!(
                "Node {} reports vout {} but its transaction spends index {vout}",
                node.id, node.vout
            );
        }

        Ok(TreeNode {
            id,
            tree_id: node.tree_id,
            value: node.value,
            parent_node_id,
            node_tx,
            refund_tx,
            direct_tx,
            direct_refund_tx,
            direct_from_cpfp_refund_tx,
            vout: node.vout,
            verifying_public_key,
            owner_identity_public_key,
            signing_keyshare,
            status,
        })
    }
}

impl TryFrom<operator_rpc::spark::SigningKeyshare> for SigningKeyshare {
    type Error = ServiceError;

    fn try_from(keyshare: operator_rpc::spark::SigningKeyshare) -> Result<Self, Self::Error> {
        use frost_secp256k1_tr::Identifier;

        let mut owner_identifiers = keyshare
            .owner_identifiers
            .into_iter()
            .map(|id_hex| {
                let id_bytes = hex::decode(&id_hex)
                    .map_err(|_| ServiceError::Generic("Invalid hex identifier".to_string()))?;
                Identifier::deserialize(&id_bytes)
                    .map_err(|_| ServiceError::Generic("Invalid identifier".to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // The operators return the owners in no particular order. Sorted, two
        // responses for the same keyshare compare equal.
        owner_identifiers.sort();

        let public_key = PublicKey::from_slice(&keyshare.public_key)
            .map_err(|_| ServiceError::Generic("Invalid public key".to_string()))?;

        Ok(SigningKeyshare {
            owner_identifiers,
            threshold: keyshare.threshold,
            public_key,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TransferId(Uuid);

impl TransferId {
    pub fn generate() -> Self {
        Self(Uuid::now_v7())
    }

    pub fn to_bytes(&self) -> [u8; 16] {
        self.0.to_bytes_le()
    }

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        TransferId(Uuid::from_bytes(bytes))
    }

    /// Creates a deterministic `TransferId` from a name using UUID v5.
    ///
    /// Uses `NAMESPACE_OID` as the namespace, ensuring all instances
    /// derive the same transfer ID for the same input name.
    pub fn from_name(name: &str) -> Self {
        Self(Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes()))
    }
}

impl std::fmt::Display for TransferId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for TransferId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err("TransferId cannot be empty".to_string());
        }

        // Validate the format of the transfer id
        let uuid = Uuid::from_str(s).map_err(|_| "Invalid TransferId format".to_string())?;
        Ok(TransferId(uuid))
    }
}

impl Serialize for TransferId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for TransferId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        TransferId::from_str(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferStatus {
    SenderInitiated,
    SenderKeyTweakPending,
    SenderKeyTweaked,
    ReceiverKeyTweaked,
    ReceiverRefundSigned,
    Completed,
    Expired,
    Returned,
    SenderInitiatedCoordinator,
    ReceiverKeyTweakLocked,
    ReceiverKeyTweakApplied,
    ApplyingSenderKeyTweak,
    /// A status not yet recognized by this SDK version.
    Unknown,
}

impl Display for TransferStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let status_str = match self {
            TransferStatus::SenderInitiated => "SenderInitiated",
            TransferStatus::SenderKeyTweakPending => "SenderKeyTweakPending",
            TransferStatus::SenderKeyTweaked => "SenderKeyTweaked",
            TransferStatus::ReceiverKeyTweaked => "ReceiverKeyTweaked",
            TransferStatus::ReceiverRefundSigned => "ReceiverRefundSigned",
            TransferStatus::Completed => "Completed",
            TransferStatus::Expired => "Expired",
            TransferStatus::Returned => "Returned",
            TransferStatus::SenderInitiatedCoordinator => "SenderInitiatedCoordinator",
            TransferStatus::ReceiverKeyTweakLocked => "ReceiverKeyTweakLocked",
            TransferStatus::ReceiverKeyTweakApplied => "ReceiverKeyTweakApplied",
            TransferStatus::ApplyingSenderKeyTweak => "ApplyingSenderKeyTweak",
            TransferStatus::Unknown => "Unknown",
        };
        write!(f, "{status_str}")
    }
}

impl From<operator_rpc::spark::TransferStatus> for TransferStatus {
    fn from(status: operator_rpc::spark::TransferStatus) -> Self {
        match status {
            operator_rpc::spark::TransferStatus::SenderInitiated => TransferStatus::SenderInitiated,
            operator_rpc::spark::TransferStatus::SenderKeyTweakPending => {
                TransferStatus::SenderKeyTweakPending
            }
            operator_rpc::spark::TransferStatus::SenderKeyTweaked => {
                TransferStatus::SenderKeyTweaked
            }
            operator_rpc::spark::TransferStatus::ReceiverKeyTweaked => {
                TransferStatus::ReceiverKeyTweaked
            }
            operator_rpc::spark::TransferStatus::ReceiverRefundSigned => {
                TransferStatus::ReceiverRefundSigned
            }
            operator_rpc::spark::TransferStatus::Completed => TransferStatus::Completed,
            operator_rpc::spark::TransferStatus::Expired => TransferStatus::Expired,
            operator_rpc::spark::TransferStatus::Returned => TransferStatus::Returned,
            operator_rpc::spark::TransferStatus::SenderInitiatedCoordinator => {
                TransferStatus::SenderInitiatedCoordinator
            }
            operator_rpc::spark::TransferStatus::ReceiverKeyTweakLocked => {
                TransferStatus::ReceiverKeyTweakLocked
            }
            operator_rpc::spark::TransferStatus::ReceiverKeyTweakApplied => {
                TransferStatus::ReceiverKeyTweakApplied
            }
            operator_rpc::spark::TransferStatus::ApplyingSenderKeyTweak => {
                TransferStatus::ApplyingSenderKeyTweak
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferType {
    PreimageSwap,
    CooperativeExit,
    Transfer,
    UtxoSwap,
    Swap,
    CounterSwap,
    PrimarySwapV3,
    CounterSwapV3,
    /// A type not yet recognized by this SDK version.
    Unknown,
}

impl From<operator_rpc::spark::TransferType> for TransferType {
    fn from(transfer_type: operator_rpc::spark::TransferType) -> Self {
        match transfer_type {
            operator_rpc::spark::TransferType::PreimageSwap => TransferType::PreimageSwap,
            operator_rpc::spark::TransferType::CooperativeExit => TransferType::CooperativeExit,
            operator_rpc::spark::TransferType::Transfer => TransferType::Transfer,
            operator_rpc::spark::TransferType::UtxoSwap => TransferType::UtxoSwap,
            operator_rpc::spark::TransferType::Swap => TransferType::Swap,
            operator_rpc::spark::TransferType::CounterSwap => TransferType::CounterSwap,
            operator_rpc::spark::TransferType::PrimarySwapV3 => TransferType::PrimarySwapV3,
            operator_rpc::spark::TransferType::CounterSwapV3 => TransferType::CounterSwapV3,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ExitSpeed {
    Fast,
    Medium,
    Slow,
}

impl From<ExitSpeed> for crate::ssp::ExitSpeed {
    fn from(speed: ExitSpeed) -> Self {
        match speed {
            ExitSpeed::Fast => crate::ssp::ExitSpeed::Fast,
            ExitSpeed::Medium => crate::ssp::ExitSpeed::Medium,
            ExitSpeed::Slow => crate::ssp::ExitSpeed::Slow,
        }
    }
}

impl TryFrom<(operator_rpc::spark_token::TokenMetadata, Network)> for TokenMetadata {
    type Error = ServiceError;

    fn try_from(
        (metadata, network): (operator_rpc::spark_token::TokenMetadata, Network),
    ) -> Result<Self, Self::Error> {
        let identifier = bech32m_encode_token_id(&metadata.token_identifier, network)?;
        let issuer_public_key = PublicKey::from_slice(&metadata.issuer_public_key)
            .map_err(|_| ServiceError::Generic("Invalid issuer public key".to_string()))?;
        let name = metadata.token_name;
        let ticker = metadata.token_ticker;
        let decimals = metadata.decimals;
        let max_supply = u128::from_be_bytes(
            metadata
                .max_supply
                .try_into()
                .map_err(|_| ServiceError::Generic("Invalid max supply".to_string()))?,
        );
        let is_freezable = metadata.is_freezable;
        let creation_entity_public_key = metadata
            .creation_entity_public_key
            .map(|pk| {
                PublicKey::from_slice(&pk).map_err(|_| {
                    ServiceError::Generic("Invalid creation entity public key".to_string())
                })
            })
            .transpose()?;

        Ok(TokenMetadata {
            identifier,
            issuer_public_key,
            name,
            ticker,
            decimals,
            max_supply,
            is_freezable,
            creation_entity_public_key,
            extra_metadata: metadata.extra_metadata,
        })
    }
}

impl TryFrom<(operator_rpc::spark_token::TokenOutput, Network)> for TokenOutput {
    type Error = ServiceError;

    fn try_from(
        (output, network): (operator_rpc::spark_token::TokenOutput, Network),
    ) -> Result<Self, Self::Error> {
        let owner_public_key = PublicKey::from_slice(&output.owner_public_key)
            .map_err(|_| ServiceError::Generic("Invalid owner public key".to_string()))?;
        let revocation_commitment =
            hex::encode(output.revocation_commitment.ok_or_else(|| {
                ServiceError::Generic("Missing revocation commitment".to_string())
            })?);
        let withdraw_bond_sats = output
            .withdraw_bond_sats
            .ok_or_else(|| ServiceError::Generic("Missing withdraw bond sats".to_string()))?;
        let withdraw_relative_block_locktime =
            output.withdraw_relative_block_locktime.ok_or_else(|| {
                ServiceError::Generic("Missing withdraw relative block locktime".to_string())
            })?;
        let token_public_key = output
            .token_public_key
            .map(|pk| {
                PublicKey::from_slice(&pk)
                    .map_err(|_| ServiceError::Generic("Invalid token public key".to_string()))
            })
            .transpose()?;
        let token_identifier = bech32m_encode_token_id(
            &output
                .token_identifier
                .ok_or_else(|| ServiceError::Generic("Missing token identifier".to_string()))?,
            network,
        )?;
        let token_amount = u128::from_be_bytes(
            output
                .token_amount
                .try_into()
                .map_err(|_| ServiceError::Generic("Invalid token amount".to_string()))?,
        );

        Ok(TokenOutput {
            owner_public_key,
            revocation_commitment,
            withdraw_bond_sats,
            withdraw_relative_block_locktime,
            token_public_key,
            token_identifier,
            token_amount,
        })
    }
}

impl TryFrom<(operator_rpc::spark_token::FinalTokenOutput, Network)> for TokenOutput {
    type Error = ServiceError;

    fn try_from(
        (output, network): (operator_rpc::spark_token::FinalTokenOutput, Network),
    ) -> Result<Self, Self::Error> {
        let partial = output.partial_token_output.ok_or_else(|| {
            ServiceError::Generic("FinalTokenOutput missing partial_token_output".to_string())
        })?;
        let owner_public_key = PublicKey::from_slice(&partial.owner_public_key)
            .map_err(|_| ServiceError::Generic("Invalid owner public key".to_string()))?;
        let revocation_commitment = hex::encode(output.revocation_commitment);
        let token_identifier = bech32m_encode_token_id(&partial.token_identifier, network)?;
        let token_amount = u128::from_be_bytes(
            partial
                .token_amount
                .try_into()
                .map_err(|_| ServiceError::Generic("Invalid token amount".to_string()))?,
        );
        Ok(TokenOutput {
            owner_public_key,
            revocation_commitment,
            withdraw_bond_sats: partial.withdraw_bond_sats,
            withdraw_relative_block_locktime: partial.withdraw_relative_block_locktime,
            token_public_key: None,
            token_identifier,
            token_amount,
        })
    }
}

impl
    TryFrom<(
        operator_rpc::spark_token::OutputWithPreviousTransactionData,
        Network,
    )> for TokenOutputWithPrevOut
{
    type Error = ServiceError;

    fn try_from(
        (output_with_prev_tx_data, network): (
            operator_rpc::spark_token::OutputWithPreviousTransactionData,
            Network,
        ),
    ) -> Result<Self, Self::Error> {
        let output = output_with_prev_tx_data
            .output
            .ok_or_else(|| ServiceError::Generic("Missing token output".to_string()))?;
        let output = TokenOutput::try_from((output, network))?;
        let prev_tx_hash = hex::encode(output_with_prev_tx_data.previous_transaction_hash);
        let prev_tx_vout = output_with_prev_tx_data.previous_transaction_vout;
        Ok(TokenOutputWithPrevOut {
            output,
            prev_tx_hash,
            prev_tx_vout,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TokenTransaction {
    pub hash: String,
    pub inputs: TokenInputs,
    pub outputs: Vec<TokenOutput>,
    pub status: TokenTransactionStatus,
    pub created_timestamp: SystemTime,
    pub fulfilled_invoices: Vec<String>,
}

impl
    TryFrom<(
        operator_rpc::spark_token::TokenTransactionWithStatus,
        Network,
    )> for TokenTransaction
{
    type Error = ServiceError;

    fn try_from(
        (transaction, network): (
            operator_rpc::spark_token::TokenTransactionWithStatus,
            Network,
        ),
    ) -> Result<Self, Self::Error> {
        let token_transaction = transaction.token_transaction.ok_or(ServiceError::Generic(
            "Missing token transaction".to_string(),
        ))?;

        let hash = hex::encode(transaction.token_transaction_hash);

        let inputs = token_transaction
            .token_inputs
            .ok_or(ServiceError::Generic("Missing token inputs".to_string()))?
            .try_into()?;

        let outputs = token_transaction
            .token_outputs
            .into_iter()
            .map(|output| (output, network).try_into())
            .collect::<Result<Vec<TokenOutput>, _>>()?;

        let status = decode_proto_enum::<operator_rpc::spark_token::TokenTransactionStatus, _>(
            transaction.status,
            TokenTransactionStatus::Unknown,
            "token transaction status",
        );

        // client_created_timestamp will always be filled for V2 transactions and V1 transactions will be discontinued soon
        let created_timestamp = token_transaction
            .client_created_timestamp
            .ok_or(ServiceError::Generic(
                "Missing client created timestamp. Could this be a V1 transaction?".to_string(),
            ))
            .and_then(|ts| {
                prost_timestamp_to_web_time(&ts).ok_or_else(|| {
                    ServiceError::ValidationError("invalid client created timestamp".to_string())
                })
            })?;

        let invoice_attachments = token_transaction
            .invoice_attachments
            .into_iter()
            .map(|attachment| attachment.spark_invoice)
            .collect();

        Ok(TokenTransaction {
            hash,
            inputs,
            outputs,
            status,
            created_timestamp,
            fulfilled_invoices: invoice_attachments,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum TokenInputs {
    Mint(TokenMintInput),
    Transfer(TokenTransferInput),
    Create(TokenCreateInput),
}

impl TryFrom<operator_rpc::spark_token::token_transaction::TokenInputs> for TokenInputs {
    type Error = ServiceError;

    fn try_from(
        inputs: operator_rpc::spark_token::token_transaction::TokenInputs,
    ) -> Result<Self, Self::Error> {
        match inputs {
            operator_rpc::spark_token::token_transaction::TokenInputs::MintInput(input) => {
                Ok(TokenInputs::Mint(input.try_into()?))
            }
            operator_rpc::spark_token::token_transaction::TokenInputs::TransferInput(input) => {
                Ok(TokenInputs::Transfer(input.try_into()?))
            }
            operator_rpc::spark_token::token_transaction::TokenInputs::CreateInput(input) => {
                Ok(TokenInputs::Create(input.try_into()?))
            }
        }
    }
}

impl TryFrom<operator_rpc::spark_token::final_token_transaction::TokenInputs> for TokenInputs {
    type Error = ServiceError;

    fn try_from(
        inputs: operator_rpc::spark_token::final_token_transaction::TokenInputs,
    ) -> Result<Self, Self::Error> {
        match inputs {
            operator_rpc::spark_token::final_token_transaction::TokenInputs::MintInput(input) => {
                Ok(TokenInputs::Mint(input.try_into()?))
            }
            operator_rpc::spark_token::final_token_transaction::TokenInputs::TransferInput(
                input,
            ) => Ok(TokenInputs::Transfer(input.try_into()?)),
            operator_rpc::spark_token::final_token_transaction::TokenInputs::CreateInput(input) => {
                Ok(TokenInputs::Create(input.try_into()?))
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TokenMintInput {
    pub issuer_public_key: PublicKey,
    pub token_id: Option<Vec<u8>>,
}

impl TryFrom<operator_rpc::spark_token::TokenMintInput> for TokenMintInput {
    type Error = ServiceError;

    fn try_from(input: operator_rpc::spark_token::TokenMintInput) -> Result<Self, Self::Error> {
        let issuer_public_key = PublicKey::from_slice(&input.issuer_public_key)
            .map_err(|_| ServiceError::Generic("Invalid issuer public key".to_string()))?;
        let token_id = input.token_identifier;
        Ok(TokenMintInput {
            issuer_public_key,
            token_id,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TokenTransferInput {
    pub outputs_to_spend: Vec<TokenOutputToSpend>,
}

impl TryFrom<operator_rpc::spark_token::TokenTransferInput> for TokenTransferInput {
    type Error = ServiceError;

    fn try_from(input: operator_rpc::spark_token::TokenTransferInput) -> Result<Self, Self::Error> {
        let outputs_to_spend = input
            .outputs_to_spend
            .into_iter()
            .map(std::convert::TryInto::try_into)
            .collect::<Result<Vec<TokenOutputToSpend>, _>>()?;
        Ok(TokenTransferInput { outputs_to_spend })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TokenOutputToSpend {
    pub prev_token_tx_hash: String,
    pub prev_token_tx_vout: u32,
}

impl TryFrom<operator_rpc::spark_token::TokenOutputToSpend> for TokenOutputToSpend {
    type Error = ServiceError;

    fn try_from(
        output: operator_rpc::spark_token::TokenOutputToSpend,
    ) -> Result<Self, Self::Error> {
        let prev_token_tx_hash = hex::encode(output.prev_token_transaction_hash);
        let prev_token_tx_vout = output.prev_token_transaction_vout;

        Ok(TokenOutputToSpend {
            prev_token_tx_hash,
            prev_token_tx_vout,
        })
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TokenCreateInput {
    issuer_public_key: PublicKey,
    name: String,
    ticker: String,
    decimals: u32,
    max_supply: u128,
    is_freezable: bool,
    creation_entity_public_key: Option<PublicKey>,
}

impl TryFrom<operator_rpc::spark_token::TokenCreateInput> for TokenCreateInput {
    type Error = ServiceError;

    fn try_from(input: operator_rpc::spark_token::TokenCreateInput) -> Result<Self, Self::Error> {
        let issuer_public_key = PublicKey::from_slice(&input.issuer_public_key)
            .map_err(|_| ServiceError::Generic("Invalid issuer public key".to_string()))?;
        let name = input.token_name;
        let ticker = input.token_ticker;
        let decimals = input.decimals;
        let max_supply = u128::from_be_bytes(
            input
                .max_supply
                .try_into()
                .map_err(|_| ServiceError::Generic("Invalid max supply".to_string()))?,
        );
        let is_freezable = input.is_freezable;
        let creation_entity_public_key = input
            .creation_entity_public_key
            .map(|pk| {
                PublicKey::from_slice(&pk).map_err(|_| {
                    ServiceError::Generic("Invalid creation entity public key".to_string())
                })
            })
            .transpose()?;

        Ok(TokenCreateInput {
            issuer_public_key,
            name,
            ticker,
            decimals,
            max_supply,
            is_freezable,
            creation_entity_public_key,
        })
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub enum TokenTransactionStatus {
    /// Transaction was successfully constructed and validated by the Operator.
    Started,
    /// If not transfer transaction, transaction was accepted by the Operator and outputs are spendable.
    /// Else, transaction was accepted by the Operator, inputs are 'locked' until consensus or until transaction expiry (in the event that consensus is not reached)
    Signed,
    /// Operator has shared its revocation secret shares with other operators and is waiting for the system to collect enough shares to finalize the transaction.
    Revealed,
    /// Transaction has reached consensus across operators. Transaction is final.
    Finalized,
    /// Transaction was cancelled and cannot be recovered.
    StartedCancelled,
    /// Transaction was cancelled and cannot be recovered.
    SignedCancelled,
    Unknown,
}

impl From<operator_rpc::spark_token::TokenTransactionStatus> for TokenTransactionStatus {
    fn from(status: operator_rpc::spark_token::TokenTransactionStatus) -> Self {
        match status {
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionStarted => {
                TokenTransactionStatus::Started
            }
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionSigned => {
                TokenTransactionStatus::Signed
            }
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionRevealed => {
                TokenTransactionStatus::Revealed
            }
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionFinalized => {
                TokenTransactionStatus::Finalized
            }
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionStartedCancelled => {
                TokenTransactionStatus::StartedCancelled
            }
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionSignedCancelled => {
                TokenTransactionStatus::SignedCancelled
            }
            operator_rpc::spark_token::TokenTransactionStatus::TokenTransactionUnknown => {
                TokenTransactionStatus::Unknown
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueryTokenTransactionsFilter {
    /// If not provided, will use our own public key
    pub owner_public_keys: Option<Vec<PublicKey>>,
    pub issuer_public_keys: Vec<PublicKey>,
    pub token_ids: Vec<String>,
    pub output_ids: Vec<String>,
}

pub struct Utxo {
    pub tx: Option<Transaction>,
    pub vout: u32,
    pub network: Network,
    pub txid: Txid,
    pub is_mature: bool,
    /// On-chain output value, not the amount credited on claim.
    pub amount_sats: u64,
}

impl Utxo {
    pub fn from_proto(
        utxo: operator_rpc::spark::Utxo,
        is_mature: bool,
        amount_sats: u64,
    ) -> Result<Self, ServiceError> {
        let network = Network::from_proto_network(utxo.network)
            .map_err(|_| ServiceError::InvalidNetwork(utxo.network))?;
        let mut tx: Option<Transaction> = None;
        if let Ok(t) = deserialize(&utxo.raw_tx) {
            tx = Some(t);
        }
        Ok(Utxo {
            tx,
            vout: utxo.vout,
            network,
            txid: Txid::from_str(&hex::encode(utxo.txid))
                .map_err(|_| ServiceError::InvalidTransaction)?,
            is_mature,
            amount_sats,
        })
    }
}

#[derive(Clone, Debug)]
pub struct TransferTokenOutput {
    pub token_id: String,
    pub amount: u128,
    pub receiver_address: SparkAddress,
    pub spark_invoice: Option<String>,
}

pub struct FreezeIssuerTokenResponse {
    pub impacted_output_ids: Vec<String>,
    pub impacted_token_amount: u128,
}

impl TryFrom<operator_rpc::spark_token::FreezeTokensResponse> for FreezeIssuerTokenResponse {
    type Error = ServiceError;

    fn try_from(
        response: operator_rpc::spark_token::FreezeTokensResponse,
    ) -> Result<Self, Self::Error> {
        #[allow(deprecated)]
        let impacted_output_ids = response.impacted_output_ids;
        Ok(FreezeIssuerTokenResponse {
            impacted_output_ids,
            impacted_token_amount: u128::from_unpadded_be_bytes(
                response.impacted_token_amount.as_slice(),
            )
            .map_err(|_| ServiceError::Generic("Invalid impacted token amount".to_string()))?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct QueryHtlcFilter {
    pub transfer_ids: Vec<String>,
    pub payment_hashes: Vec<String>,
    pub identity_public_key: PublicKey,
    pub status: Option<PreimageRequestStatus>,
    pub match_role: PreimageRequestRole,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
pub struct Preimage([u8; 32]);

// Writes the hash: the preimage stays secret until its payment settles.
impl Debug for Preimage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preimage")
            .field("hash", &format_args!("{}", self.compute_hash()))
            .finish()
    }
}

impl TryFrom<Vec<u8>> for Preimage {
    type Error = ServiceError;

    fn try_from(value: Vec<u8>) -> Result<Self, Self::Error> {
        let array: [u8; 32] = value
            .try_into()
            .map_err(|_| ServiceError::InvalidPreimage("Invalid preimage length".to_string()))?;
        Ok(Preimage(array))
    }
}

impl Preimage {
    pub fn from_hex(hex: &str) -> Result<Self, ServiceError> {
        let bytes = hex::decode(hex)
            .map_err(|_| ServiceError::InvalidPreimage("Invalid preimage hex".to_string()))?;
        Self::try_from(bytes)
    }

    pub fn encode_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn compute_hash(&self) -> sha256::Hash {
        sha256::Hash::hash(&self.0)
    }

    pub fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }
}

#[derive(Debug, Clone)]
pub struct PreimageRequestWithTransfer {
    pub payment_hash: sha256::Hash,
    pub receiver_identity_pubkey: PublicKey,
    pub status: PreimageRequestStatus,
    pub created_time: SystemTime,
    pub expiry_time: SystemTime,
    pub transfer: Option<Transfer>,
    pub preimage: Option<Preimage>,
}

impl TryFrom<operator_rpc::spark::PreimageRequestWithTransfer> for PreimageRequestWithTransfer {
    type Error = ServiceError;

    fn try_from(
        request: operator_rpc::spark::PreimageRequestWithTransfer,
    ) -> Result<Self, Self::Error> {
        let expiry_time = request
            .transfer
            .as_ref()
            .ok_or(ServiceError::Generic("Missing transfer".to_string()))?
            .expiry_time
            .ok_or(ServiceError::Generic("Missing expiry time".to_string()))?;
        let expiry_time = prost_timestamp_to_web_time(&expiry_time).ok_or_else(|| {
            ServiceError::ValidationError("invalid preimage request expiry time".to_string())
        })?;
        Ok(PreimageRequestWithTransfer {
            payment_hash: sha256::Hash::from_slice(&request.payment_hash).map_err(|_| {
                ServiceError::InvalidPaymentHash(hex::encode(request.payment_hash.clone()))
            })?,
            receiver_identity_pubkey: PublicKey::from_slice(&request.receiver_identity_pubkey)
                .map_err(|_| ServiceError::InvalidPublicKey)?,
            status: decode_proto_enum::<operator_rpc::spark::PreimageRequestStatus, _>(
                request.status,
                PreimageRequestStatus::Unknown,
                "preimage request status",
            ),
            created_time: request
                .created_time
                .ok_or(ServiceError::Generic("Missing created time".to_string()))
                .and_then(|ts| {
                    prost_timestamp_to_web_time(&ts).ok_or_else(|| {
                        ServiceError::ValidationError(
                            "invalid preimage request created time".to_string(),
                        )
                    })
                })?,
            expiry_time,
            transfer: request
                .transfer
                .map(std::convert::TryInto::try_into)
                .transpose()?,
            preimage: request
                .preimage
                .map(TryInto::try_into)
                .transpose()
                .map_err(|_| ServiceError::ValidationError("Invalid preimage".to_string()))?,
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum PreimageRequestStatus {
    WaitingForPreimage,
    PreimageShared,
    Returned,
    /// A status not yet recognized by this SDK version.
    Unknown,
}

impl TryFrom<PreimageRequestStatus> for operator_rpc::spark::PreimageRequestStatus {
    type Error = ServiceError;

    fn try_from(status: PreimageRequestStatus) -> Result<Self, Self::Error> {
        match status {
            PreimageRequestStatus::WaitingForPreimage => {
                Ok(operator_rpc::spark::PreimageRequestStatus::WaitingForPreimage)
            }
            PreimageRequestStatus::PreimageShared => {
                Ok(operator_rpc::spark::PreimageRequestStatus::PreimageShared)
            }
            PreimageRequestStatus::Returned => {
                Ok(operator_rpc::spark::PreimageRequestStatus::Returned)
            }
            PreimageRequestStatus::Unknown => Err(ServiceError::ValidationError(
                "cannot filter by an unknown preimage request status".to_string(),
            )),
        }
    }
}

impl From<operator_rpc::spark::PreimageRequestStatus> for PreimageRequestStatus {
    fn from(status: operator_rpc::spark::PreimageRequestStatus) -> Self {
        match status {
            operator_rpc::spark::PreimageRequestStatus::WaitingForPreimage => {
                PreimageRequestStatus::WaitingForPreimage
            }
            operator_rpc::spark::PreimageRequestStatus::PreimageShared => {
                PreimageRequestStatus::PreimageShared
            }
            operator_rpc::spark::PreimageRequestStatus::Returned => PreimageRequestStatus::Returned,
        }
    }
}

/// Decodes a proto enum field, mapping values this SDK version doesn't know to `unknown`.
/// The prost getters map them to the enum's first variant, which reads as a real state.
fn decode_proto_enum<P, T>(value: i32, unknown: T, field: &str) -> T
where
    P: TryFrom<i32>,
    T: From<P>,
{
    P::try_from(value).map_or_else(
        |_| {
            warn!("Unrecognized {field} {value}, treating it as unknown");
            unknown
        },
        T::from,
    )
}

#[cfg(test)]
mod tests {
    use bitcoin::consensus::{deserialize, serialize};
    use bitcoin::hashes::Hash;
    use bitcoin::secp256k1::{PublicKey, Secp256k1};
    use bitcoin::{
        Amount, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, Txid, absolute::LockTime,
        transaction::Version,
    };
    use frost_secp256k1_tr::Identifier;
    use macros::test_all;
    use std::collections::BTreeMap;

    use super::{ServiceError, build_refund_signing_job, convert_page, leaf_output_value};
    use crate::Network;
    use crate::operator::rpc as operator_rpc;
    use crate::signer::{FrostDerivation, LeafSigningKey};
    use crate::token::TokenOutputWithPrevOut;
    use crate::token::bech32m_decode_token_id;
    use crate::tree::{TreeNode, TreeNodeId};

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    const TEST_PUBKEY_BYTES: [u8; 33] = [
        3, 141, 37, 201, 160, 148, 226, 93, 184, 201, 131, 47, 222, 91, 55, 171, 38, 95, 13, 248,
        175, 190, 44, 132, 189, 75, 131, 204, 215, 82, 93, 167, 177,
    ];

    const TEST_LEAF_VALUE: u64 = 1000;

    fn test_verifying_script() -> ScriptBuf {
        let pubkey = PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap();
        ScriptBuf::new_p2tr(&Secp256k1::new(), pubkey.x_only_public_key().0, None)
    }

    fn anchor_output() -> TxOut {
        TxOut {
            value: Amount::from_sat(0),
            script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
        }
    }

    /// A node transaction spending the parent's output `vout`, in the shape the
    /// operators build: one output plus a trailing ephemeral anchor.
    fn node_tx_with(vout: u32, outputs: Vec<TxOut>) -> Vec<u8> {
        serialize(&Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::ZERO,
            input: vec![TxIn {
                previous_output: OutPoint {
                    txid: Txid::all_zeros(),
                    vout,
                },
                ..Default::default()
            }],
            output: outputs,
        })
    }

    fn leaf_node_tx(value: u64, vout: u32) -> Vec<u8> {
        node_tx_with(
            vout,
            vec![
                TxOut {
                    value: Amount::from_sat(value),
                    script_pubkey: test_verifying_script(),
                },
                anchor_output(),
            ],
        )
    }

    fn create_proto_tree_node_full(
        owner_identity_public_key: Vec<u8>,
        owner_signing_public_key: Vec<u8>,
    ) -> operator_rpc::spark::TreeNode {
        let identifier = Identifier::try_from(1u16).unwrap();
        let identifier_hex = hex::encode(identifier.serialize());

        operator_rpc::spark::TreeNode {
            id: "01020304-0506-0708-090a-0b0c0d0e0f10".to_string(),
            tree_id: "test_tree".to_string(),
            value: TEST_LEAF_VALUE,
            parent_node_id: None,
            node_tx: leaf_node_tx(TEST_LEAF_VALUE, 0),
            refund_tx: node_tx_with(0, vec![anchor_output()]),
            direct_tx: vec![],
            direct_refund_tx: vec![],
            direct_from_cpfp_refund_tx: vec![],
            vout: 0,
            verifying_public_key: TEST_PUBKEY_BYTES.to_vec(),
            owner_identity_public_key,
            owner_signing_public_key,
            signing_keyshare: Some(operator_rpc::spark::SigningKeyshare {
                owner_identifiers: vec![identifier_hex],
                threshold: 1,
                public_key: TEST_PUBKEY_BYTES.to_vec(),
                public_shares: std::collections::HashMap::new(),
                updated_time: None,
            }),
            status: "AVAILABLE".to_string(),
            treenode_status: 0,
            network: 0,
            created_time: None,
            updated_time: None,
        }
    }

    fn create_proto_tree_node(owner_identity_public_key: Vec<u8>) -> operator_rpc::spark::TreeNode {
        create_proto_tree_node_full(owner_identity_public_key, TEST_PUBKEY_BYTES.to_vec())
    }

    /// A refund is signed with the key the leaf is held under, which need not
    /// derive from the node id the operators know the leaf by.
    #[test_all]
    fn test_refund_signing_job_uses_the_key_the_leaf_is_held_under() {
        let node = TreeNode::try_from(create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec())).unwrap();
        let held_under = TreeNodeId::generate();
        let verifying_key = PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap();

        let job = build_refund_signing_job(
            &node.id,
            &LeafSigningKey {
                derived_from: held_under.clone(),
            },
            &verifying_key,
            &verifying_key,
            Transaction {
                version: Version::non_standard(3),
                lock_time: LockTime::ZERO,
                input: vec![],
                output: vec![],
            },
            [0u8; 32],
            BTreeMap::new(),
            None,
            Network::Regtest,
        );

        assert_eq!(
            job.job.derivation,
            FrostDerivation::SigningLeaf {
                leaf_id: held_under
            }
        );
        assert_eq!(
            job.pending.node_id, node.id,
            "the operator-facing node id must not move with the key"
        );
    }

    #[test_all]
    fn test_tree_node_try_from_keeps_the_reported_value_and_vout() {
        let mut proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
        // A deflated value is what would let a cooperative exit underpay, and a
        // stale vout is what an operator reports after renewing a timelock.
        // Both survive here: the paths that act on them read the transaction.
        proto_node.value = TEST_LEAF_VALUE - 400;
        proto_node.vout = 1;
        let tree_node = TreeNode::try_from(proto_node).unwrap();
        assert_eq!(tree_node.value, TEST_LEAF_VALUE - 400);
        assert_eq!(tree_node.vout, 1);
    }

    #[test_all]
    fn test_tree_node_try_from_keeps_a_value_its_transaction_does_not_back() {
        let mut proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
        proto_node.node_tx = node_tx_with(
            0,
            vec![
                TxOut {
                    value: Amount::from_sat(TEST_LEAF_VALUE),
                    script_pubkey: ScriptBuf::from(vec![0x51]),
                },
                anchor_output(),
            ],
        );
        let tree_node = TreeNode::try_from(proto_node).unwrap();
        assert_eq!(tree_node.value, TEST_LEAF_VALUE);
    }

    #[test_all]
    fn test_leaf_output_value_reads_the_amount_a_leaf_shape_carries() {
        let key = PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap();
        let tx = |outputs| -> Transaction { deserialize(&node_tx_with(0, outputs)).unwrap() };
        let paying_the_leaf = TxOut {
            value: Amount::from_sat(TEST_LEAF_VALUE),
            script_pubkey: test_verifying_script(),
        };

        // One output, or one plus a trailing anchor, is the shape the operators
        // build a leaf in.
        assert_eq!(
            leaf_output_value(&tx(vec![paying_the_leaf.clone()]), &key),
            Some(TEST_LEAF_VALUE)
        );
        assert_eq!(
            leaf_output_value(&tx(vec![paying_the_leaf.clone(), anchor_output()]), &key),
            Some(TEST_LEAF_VALUE)
        );

        // An amount output 0 does not pay to the leaf is not the leaf's.
        assert!(
            leaf_output_value(
                &tx(vec![TxOut {
                    script_pubkey: ScriptBuf::from(vec![0x51]),
                    ..paying_the_leaf.clone()
                }]),
                &key
            )
            .is_none()
        );

        // A second value-bearing output leaves it undecidable which one carries
        // the leaf's value.
        assert!(
            leaf_output_value(
                &tx(vec![paying_the_leaf.clone(), paying_the_leaf.clone()]),
                &key
            )
            .is_none()
        );

        assert!(leaf_output_value(&tx(Vec::new()), &key).is_none());
    }

    #[test_all]
    fn test_tree_node_try_from_with_valid_owner_identity_public_key() {
        let proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
        let tree_node = TreeNode::try_from(proto_node).unwrap();
        assert_eq!(
            tree_node.owner_identity_public_key,
            Some(PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap())
        );
    }

    #[test_all]
    fn test_tree_node_try_from_sorts_the_keyshare_owners() {
        let node = |owners: [u16; 3]| {
            let mut proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
            proto_node
                .signing_keyshare
                .as_mut()
                .unwrap()
                .owner_identifiers = owners
                .iter()
                .map(|owner| hex::encode(Identifier::try_from(*owner).unwrap().serialize()))
                .collect();
            TreeNode::try_from(proto_node).unwrap()
        };

        assert_eq!(node([1, 2, 3]), node([3, 1, 2]));
    }

    #[test_all]
    fn test_tree_node_try_from_with_empty_owner_identity_public_key() {
        let proto_node = create_proto_tree_node(vec![]);
        let tree_node = TreeNode::try_from(proto_node).unwrap();
        assert_eq!(tree_node.owner_identity_public_key, None);
    }

    #[test_all]
    fn test_tree_node_try_from_with_invalid_owner_identity_public_key() {
        let proto_node = create_proto_tree_node(vec![0, 1, 2]);
        let result = TreeNode::try_from(proto_node);
        assert!(result.is_err());
    }

    #[test_all]
    fn test_tree_node_try_from_with_empty_owner_signing_public_key() {
        let proto_node = create_proto_tree_node_full(TEST_PUBKEY_BYTES.to_vec(), vec![]);
        let tree_node = TreeNode::try_from(proto_node).unwrap();
        assert_eq!(
            tree_node.owner_identity_public_key,
            Some(PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap())
        );
    }

    #[test_all]
    fn test_tree_node_try_from_with_both_keys_empty() {
        let proto_node = create_proto_tree_node_full(vec![], vec![]);
        let tree_node = TreeNode::try_from(proto_node).unwrap();
        assert_eq!(tree_node.owner_identity_public_key, None);
    }

    #[test_all]
    fn test_token_output_with_prev_out_roundtrip() {
        let token_id = "123";
        let owner_public_key = PublicKey::from_slice(&[
            3, 141, 37, 201, 160, 148, 226, 93, 184, 201, 131, 47, 222, 91, 55, 171, 38, 95, 13,
            248, 175, 190, 44, 132, 189, 75, 131, 204, 215, 82, 93, 167, 177,
        ])
        .unwrap();
        let revocation_commitment = vec![1, 2, 3, 4, 5, 6];
        let withdraw_bond_sats = 5;
        let withdraw_relative_block_locktime = 10;
        let token_public_key = PublicKey::from_slice(&[
            2, 127, 55, 243, 159, 164, 203, 75, 127, 192, 114, 94, 161, 176, 56, 167, 40, 38, 14,
            107, 203, 243, 227, 234, 184, 42, 180, 200, 218, 192, 76, 120, 108,
        ])
        .unwrap();
        let token_identifier = "btknrt1sn0g08xew2y6fzcvlca3kpdmy5ftkd7skg2m8dxh5kmwfnm7lpaq487jlc";
        let token_amount = 100_000_000_u128;
        let previous_transaction_hash = vec![1, 2, 3];
        let previous_transaction_vout = 5;

        let output_with_previous_transaction_data =
            operator_rpc::spark_token::OutputWithPreviousTransactionData {
                output: Some(operator_rpc::spark_token::TokenOutput {
                    id: Some(token_id.to_string()),
                    owner_public_key: owner_public_key.serialize().to_vec(),
                    revocation_commitment: Some(revocation_commitment.clone()),
                    withdraw_bond_sats: Some(withdraw_bond_sats),
                    withdraw_relative_block_locktime: Some(withdraw_relative_block_locktime),
                    token_public_key: Some(token_public_key.serialize().to_vec()),
                    token_identifier: Some(
                        bech32m_decode_token_id(token_identifier, Some(Network::Regtest)).unwrap(),
                    ),
                    token_amount: token_amount.to_be_bytes().to_vec(),
                    se_withdrawal_signature: None,
                    status: None,
                }),
                previous_transaction_hash: previous_transaction_hash.clone(),
                previous_transaction_vout,
            };

        let output_with_prev_out = TokenOutputWithPrevOut::try_from((
            output_with_previous_transaction_data.clone(),
            Network::Regtest,
        ))
        .unwrap();

        assert_eq!(
            output_with_prev_out.output.owner_public_key,
            owner_public_key
        );
        assert_eq!(
            output_with_prev_out.output.revocation_commitment,
            hex::encode(revocation_commitment)
        );
        assert_eq!(
            output_with_prev_out.output.withdraw_bond_sats,
            withdraw_bond_sats
        );
        assert_eq!(
            output_with_prev_out.output.withdraw_relative_block_locktime,
            withdraw_relative_block_locktime
        );
        assert_eq!(
            output_with_prev_out.output.token_public_key,
            Some(token_public_key)
        );
        assert_eq!(
            output_with_prev_out.output.token_identifier,
            token_identifier
        );
        assert_eq!(output_with_prev_out.output.token_amount, token_amount);
        assert_eq!(
            output_with_prev_out.prev_tx_hash,
            hex::encode(previous_transaction_hash)
        );
        assert_eq!(output_with_prev_out.prev_tx_vout, previous_transaction_vout);
    }

    struct Converted(u32);

    impl TryFrom<u32> for Converted {
        type Error = ServiceError;

        fn try_from(value: u32) -> Result<Self, Self::Error> {
            match value {
                0 => Err(ServiceError::ValidationError("poisoned".to_string())),
                v => Ok(Converted(v)),
            }
        }
    }

    #[test_all]
    fn convert_page_drops_a_poisoned_record() {
        let converted = convert_page::<u32, Converted>(vec![1, 0, 2], "record").unwrap();
        assert_eq!(
            converted.iter().map(|c| c.0).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test_all]
    fn convert_page_rejects_a_page_where_nothing_converts() {
        assert!(convert_page::<u32, Converted>(vec![0, 0], "record").is_err());
    }

    #[test_all]
    fn convert_page_keeps_an_empty_page_empty() {
        assert!(
            convert_page::<u32, Converted>(vec![], "record")
                .unwrap()
                .is_empty()
        );
    }

    #[test_all]
    fn decode_proto_enum_maps_unrecognized_values_to_unknown() {
        use super::{PreimageRequestStatus, TransferStatus, TransferType, decode_proto_enum};

        let status = decode_proto_enum::<operator_rpc::spark::TransferStatus, _>(
            99,
            TransferStatus::Unknown,
            "transfer status",
        );
        assert_eq!(status, TransferStatus::Unknown);

        let transfer_type = decode_proto_enum::<operator_rpc::spark::TransferType, _>(
            99,
            TransferType::Unknown,
            "transfer type",
        );
        assert_eq!(transfer_type, TransferType::Unknown);

        let preimage_status = decode_proto_enum::<operator_rpc::spark::PreimageRequestStatus, _>(
            99,
            PreimageRequestStatus::Unknown,
            "preimage request status",
        );
        assert_eq!(preimage_status, PreimageRequestStatus::Unknown);
    }

    #[test_all]
    fn decode_proto_enum_keeps_recognized_values() {
        use super::{TransferType, decode_proto_enum};

        let transfer_type = decode_proto_enum::<operator_rpc::spark::TransferType, _>(
            operator_rpc::spark::TransferType::PreimageSwap as i32,
            TransferType::Unknown,
            "transfer type",
        );
        assert_eq!(transfer_type, TransferType::PreimageSwap);
    }

    #[test_all]
    fn debug_fmt_writes_the_hash_not_the_preimage() {
        let preimage = super::Preimage::try_from(vec![7u8; 32]).unwrap();

        let written = format!("{preimage:?}");

        assert_eq!(
            written,
            format!("Preimage {{ hash: {} }}", preimage.compute_hash())
        );
        assert!(!written.contains(&preimage.encode_hex()));
    }
}

#[cfg(test)]
mod transfer_receiver_tests {
    use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};

    use super::{Transfer, TransferId, TransferReceiver, TransferStatus, TransferType};

    fn key(seed: u8) -> PublicKey {
        SecretKey::from_slice(&[seed; 32])
            .unwrap()
            .public_key(&Secp256k1::new())
    }

    fn receiver(id: &str, seed: u8, amount_sats: u64) -> TransferReceiver {
        TransferReceiver {
            id: id.to_string(),
            identity_public_key: key(seed),
            amount_sats,
            completed: false,
        }
    }

    fn transfer(receivers: Vec<TransferReceiver>) -> Transfer {
        Transfer {
            id: TransferId::generate(),
            sender_identity_public_key: key(9),
            receiver_identity_public_key: key(1),
            status: TransferStatus::SenderKeyTweaked,
            expiry_time: None,
            leaves: Vec::new(),
            created_time: None,
            updated_time: None,
            transfer_type: TransferType::PreimageSwap,
            spark_invoice: None,
            receivers,
        }
    }

    fn leaf(id: &str, receiver_id: Option<&str>) -> super::TransferLeaf {
        super::TransferLeaf {
            leaf: crate::tree::tests::create_test_tree_node(id, 1_000),
            secret_cipher: Vec::new(),
            signature: None,
            intermediate_refund_tx: bitcoin::Transaction {
                version: bitcoin::transaction::Version::TWO,
                lock_time: bitcoin::absolute::LockTime::ZERO,
                input: Vec::new(),
                output: Vec::new(),
            },
            intermediate_direct_refund_tx: None,
            intermediate_direct_from_cpfp_refund_tx: None,
            transfer_receiver_id: receiver_id.map(str::to_string),
        }
    }

    #[test]
    fn a_receiver_claims_only_its_own_leaves() {
        let mut shared = transfer(vec![receiver("a", 1, 1_000), receiver("b", 2, 1_000)]);
        shared.leaves = vec![leaf("leaf-a", Some("a")), leaf("leaf-b", Some("b"))];

        let scoped = shared.scoped_to(&key(2));

        let ids: Vec<String> = scoped
            .leaves
            .iter()
            .map(|l| l.leaf.id.to_string())
            .collect();
        assert_eq!(ids, vec!["leaf-b".to_string()]);
    }

    #[test]
    fn leaves_naming_no_receiver_are_all_claimed() {
        let mut single = transfer(vec![receiver("a", 1, 2_000)]);
        single.leaves = vec![leaf("leaf-1", None), leaf("leaf-2", None)];

        assert_eq!(single.scoped_to(&key(1)).leaves.len(), 2);
    }

    #[test]
    fn a_receiver_has_claimed_once_its_own_part_is_complete() {
        let mut shared = transfer(vec![receiver("a", 1, 1_000), receiver("b", 2, 1_000)]);
        assert!(!shared.claimed_by(&key(2)));
        shared.receivers[1].completed = true;
        assert!(shared.claimed_by(&key(2)));
        assert!(!shared.claimed_by(&key(1)));
        shared.status = TransferStatus::Completed;
        assert!(shared.claimed_by(&key(1)));
    }

    #[test]
    fn the_total_is_every_receivers_part() {
        let full = transfer(vec![receiver("a", 1, 10_000), receiver("b", 2, 200)]);
        assert_eq!(full.total_sats(), 10_200);
    }

    #[test]
    fn a_transfer_spends_only_the_leaves_it_carries() {
        let mut committed = transfer(Vec::new());
        committed.leaves = vec![leaf("leaf-1", None), leaf("leaf-2", None)];
        let id = |id: &str| crate::tree::tests::create_test_tree_node(id, 1).id;

        assert!(committed.spends(&[id("leaf-1"), id("leaf-2")]));
        assert!(committed.spends(&[id("leaf-2")]));
        assert!(!committed.spends(&[id("leaf-1"), id("leaf-3")]));
    }

    #[test]
    fn with_no_receivers_listed_the_total_is_every_leaf() {
        let mut unlisted = transfer(Vec::new());
        unlisted.leaves = vec![leaf("leaf-1", None), leaf("leaf-2", None)];
        assert_eq!(unlisted.total_sats(), 2_000);
    }
}
