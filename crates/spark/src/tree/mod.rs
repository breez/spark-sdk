mod chain;
mod error;
mod exit_chain_resolver;
mod leaf_optimizer;
mod select_helper;
mod service;
mod store;

#[cfg(any(test, feature = "test-utils"))]
// Test suites: a panic or overflow there is a failed assertion.
#[allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]
pub mod tests;

pub use chain::{assemble_exit_chains, chain_backs_exit, chain_reaches_root};
pub use error::TreeServiceError;
pub use exit_chain_resolver::ExitChainResolver;
pub use leaf_optimizer::*;
use platform_utils::tokio::sync::{broadcast, watch};
pub use select_helper::{
    partition_by_exact_amounts, select_leaves_by_minimum_amount, select_leaves_by_target_amounts,
    with_reserved_leaves,
};
use serde::{Deserialize, Serialize};
pub use service::SynchronousTreeService;
pub use store::{
    DEFAULT_MAX_CONCURRENT_RESERVATIONS, DEFAULT_RESERVATION_TIMEOUT, InMemoryTreeStore,
};
use tracing::trace;

use crate::services::LeafKeyTweak;
use crate::utils::store_clock::StoreInstant;

use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use bitcoin::{Sequence, Transaction, secp256k1::PublicKey};
use frost_secp256k1_tr::Identifier;
use uuid::Uuid;

/// The refund timelock at or below which the operators refuse to decrement a
/// returned leaf's refunds, and renew it through the arms that reset them.
const OPERATOR_RENEW_TIMELOCK_THRESHOLD: u16 = 300;

/// The relative timelock in blocks: the low 16 bits of the sequence.
fn sequence_timelock(sequence: bitcoin::Sequence) -> u16 {
    let [low, high, ..] = sequence.to_consensus_u32().to_le_bytes();
    u16::from_le_bytes([low, high])
}

#[derive(PartialEq)]
pub struct Leaves {
    pub available: Vec<TreeNode>,
    pub not_available: Vec<TreeNode>,
    pub available_missing_from_operators: Vec<TreeNode>,
    /// Leaves reserved for payment operations - excluded from balance.
    pub reserved_for_payment: Vec<TreeNode>,
    /// Leaves reserved for swap - included in balance and not removed on refresh.
    pub reserved_for_swap: Vec<TreeNode>,
}

impl Leaves {
    pub fn available_balance(&self) -> u64 {
        self.available.iter().map(|leaf| leaf.value).sum()
    }
    pub fn missing_operators_balance(&self) -> u64 {
        self.available_missing_from_operators
            .iter()
            .map(|leaf| leaf.value)
            .sum()
    }
    pub fn payment_reserved_balance(&self) -> u64 {
        self.reserved_for_payment
            .iter()
            .map(|leaf| leaf.value)
            .sum()
    }
    pub fn swap_reserved_balance(&self) -> u64 {
        self.reserved_for_swap.iter().map(|leaf| leaf.value).sum()
    }
    /// Total balance including swap-reserved leaves but excluding
    /// payment-reserved leaves (since those are being spent).
    pub fn balance(&self) -> u64 {
        self.available_balance()
            .saturating_add(self.missing_operators_balance())
            .saturating_add(self.swap_reserved_balance())
    }

    /// Ids of every leaf in the set, across all buckets, deduplicated and
    /// ordered by id.
    pub fn leaf_ids(&self) -> Vec<TreeNodeId> {
        let mut ids: Vec<TreeNodeId> = self
            .available
            .iter()
            .chain(&self.not_available)
            .chain(&self.available_missing_from_operators)
            .chain(&self.reserved_for_payment)
            .chain(&self.reserved_for_swap)
            .map(|leaf| leaf.id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    pub fn with_status(self, statuses: &[TreeNodeStatus]) -> Vec<TreeNode> {
        self.available
            .into_iter()
            .chain(self.not_available)
            .chain(self.available_missing_from_operators)
            .chain(self.reserved_for_payment)
            .chain(self.reserved_for_swap)
            .filter(|leaf| statuses.contains(&leaf.status))
            .collect()
    }
}

/// The two public keys needed to confirm a stored leaf's ownership was already
/// verified, without loading the full node (and its transaction blobs). Its
/// signing pubkey is a deterministic function of the leaf id, so a stored leaf
/// whose verifying and signing-keyshare keys still match the coordinator's is
/// known-good: re-running the ownership check would only confirm it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedLeafKeys {
    pub verifying_public_key: PublicKey,
    pub signing_keyshare_public_key: PublicKey,
}

#[cfg(test)]
mod verified_leaf_keys_tests {
    use super::*;
    use crate::tree::tests::create_test_tree_node;

    #[test]
    fn a_leaf_part_way_through_an_exit_counts_as_verified() {
        // It reached the store, so it passed the ownership check. Leaving it out
        // re-verifies it on every refresh for as long as the exit runs.
        let exiting = create_test_tree_node("exiting", 1_000);
        let leaves = Leaves {
            available: vec![],
            not_available: vec![exiting.clone()],
            available_missing_from_operators: vec![],
            reserved_for_payment: vec![],
            reserved_for_swap: vec![],
        };
        let keys = verified_leaf_keys_from_leaves(&leaves);
        assert_eq!(
            keys.get(&exiting.id).map(|k| k.verifying_public_key),
            Some(exiting.verifying_public_key)
        );
    }
}

#[cfg(test)]
mod malformed_tx_tests {
    use crate::tree::tests::create_test_tree_node;

    #[test]
    fn a_leaf_whose_txs_all_have_inputs_and_outputs_is_well_formed() {
        let mut leaf = create_test_tree_node("leaf", 1_000);
        leaf.refund_tx = Some(leaf.node_tx.clone());
        assert_eq!(leaf.malformed_tx(), None);
    }

    #[test]
    fn names_the_tx_missing_inputs_or_outputs() {
        let mut leaf = create_test_tree_node("leaf", 1_000);
        leaf.node_tx.output.clear();
        assert_eq!(
            leaf.malformed_tx().as_deref(),
            Some("node tx has no outputs")
        );

        let mut leaf = create_test_tree_node("leaf", 1_000);
        let mut direct_refund_tx = leaf.node_tx.clone();
        direct_refund_tx.input.clear();
        leaf.direct_refund_tx = Some(direct_refund_tx);
        assert_eq!(
            leaf.malformed_tx().as_deref(),
            Some("direct refund tx has no inputs")
        );
    }
}

#[cfg(test)]
mod returned_leaf_tests {
    use bitcoin::Sequence;

    use super::TreeNodeStatus;
    use crate::tree::tests::create_test_tree_node;

    fn leaf_with_refund_timelock(status: TreeNodeStatus, timelock: u32) -> super::TreeNode {
        let mut leaf = create_test_tree_node("leaf", 1_000);
        let mut refund_tx = leaf.node_tx.clone();
        refund_tx.input[0].sequence = Sequence::from_consensus(timelock | (1 << 30));
        leaf.refund_tx = Some(refund_tx);
        leaf.status = status;
        leaf
    }

    #[test]
    fn returned_is_parsed_rather_than_unknown() {
        assert_eq!(TreeNodeStatus::from("RETURNED"), TreeNodeStatus::Returned);
    }

    /// Above the operators' threshold a returned leaf takes the refund decrement;
    /// at or below it, the arms that reset the refund.
    #[test]
    fn only_a_returned_leaf_above_the_threshold_renews_by_decrement() {
        let returned = |timelock| leaf_with_refund_timelock(TreeNodeStatus::Returned, timelock);
        assert!(returned(2_000).renews_by_refund_decrement());
        assert!(returned(301).renews_by_refund_decrement());
        assert!(!returned(300).renews_by_refund_decrement());
        assert!(!returned(150).renews_by_refund_decrement());
        assert!(
            !leaf_with_refund_timelock(TreeNodeStatus::Available, 2_000)
                .renews_by_refund_decrement()
        );
    }

    #[test]
    fn a_returned_leaf_needs_renewal_whatever_its_timelock() {
        for timelock in [2_000, 300, 100] {
            assert!(
                leaf_with_refund_timelock(TreeNodeStatus::Returned, timelock)
                    .needs_renewal()
                    .unwrap()
            );
        }
        assert!(
            !leaf_with_refund_timelock(TreeNodeStatus::Available, 300)
                .needs_renewal()
                .unwrap()
        );
    }
}

/// Projects the verified-leaf categories of `leaves` into the keys keyed by id.
/// Every stored leaf passed the ownership check on its way in, whatever its
/// status, so `not_available` belongs here too: a leaf part-way through an exit
/// would otherwise be re-verified on every refresh, which costs a remote signer
/// a round trip per leaf.
pub fn verified_leaf_keys_from_leaves(leaves: &Leaves) -> HashMap<TreeNodeId, VerifiedLeafKeys> {
    leaves
        .available
        .iter()
        .chain(&leaves.not_available)
        .chain(&leaves.available_missing_from_operators)
        .chain(&leaves.reserved_for_payment)
        .chain(&leaves.reserved_for_swap)
        .map(|leaf| {
            (
                leaf.id.clone(),
                VerifiedLeafKeys {
                    verifying_public_key: leaf.verifying_public_key,
                    signing_keyshare_public_key: leaf.signing_keyshare.public_key,
                },
            )
        })
        .collect()
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum TreeNodeStatus {
    /// Creating is the status of a tree node that is under creation.
    Creating,
    /// Available is the status of a tree node that is available.
    Available,
    /// `FrozenByIssuer` is the status of a tree node that is frozen by the issuer.
    FrozenByIssuer,
    /// `TransferLocked` is the status of a tree node that is transfer locked.
    TransferLocked,
    /// `SplitLocked` is the status of a tree node that is split locked.
    SplitLocked,
    /// Splitted is the status of a tree node that is splitted.
    Splitted,
    /// Aggregated is the status of a tree node that is aggregated, this is a terminal state.
    Aggregated,
    /// `OnChain` is the status of a tree node that is on chain, this is a terminal state.
    OnChain,
    /// Exited is the status of a tree node where the whole tree exited, this is a terminal state.
    Exited,
    /// `AggregateLock` is the status of a tree node that is aggregate locked.
    AggregateLock,
    /// Investigation is the status of a tree node that is investigated.
    Investigation,
    /// Lost is the status of a tree node that is in a unrecoverable bad state.
    Lost,
    /// Reimbursed is the status of a tree node that is reimbursed after LOST.
    Reimbursed,
    /// `RenewLocked` is the status of a tree node that is locked for renewal.
    RenewLocked,
    /// `ParentExited` is the status of a tree node whose parent is exiting,
    /// making this node not valid for transfer, timelock refresh, etc.
    ParentExited,
    /// Consolidated is the status of a tree node whose subtree was aggregated into it.
    Consolidated,
    /// `WatchtowerExited` is the status of a tree node below one whose direct tx confirmed.
    WatchtowerExited,
    /// `WatchtowerExitRecovered` is the status of a watchtower-exited node with a co-signed recovery.
    WatchtowerExitRecovered,
    /// Returned is the status of a leaf whose outbound preimage swap was returned.
    /// The leaf is still owned, but a refund signed for that swap stays valid, so
    /// it cannot be spent until it is renewed.
    Returned,
    /// Unknown is a status not yet recognized by this SDK version.
    Unknown,
}

/// The statuses of a node below a direct tx in a block. Its funds are in an
/// output of that direct tx, which is an input of none of the node's own
/// transactions.
pub const WATCHTOWER_EXITED_STATUSES: [TreeNodeStatus; 2] = [
    TreeNodeStatus::WatchtowerExited,
    TreeNodeStatus::WatchtowerExitRecovered,
];

impl TreeNodeStatus {
    pub fn is_watchtower_exited(self) -> bool {
        WATCHTOWER_EXITED_STATUSES.contains(&self)
    }
}

impl std::fmt::Display for TreeNodeStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TreeNodeStatus::Creating => write!(f, "Creating"),
            TreeNodeStatus::Available => write!(f, "Available"),
            TreeNodeStatus::FrozenByIssuer => write!(f, "FrozenByIssuer"),
            TreeNodeStatus::TransferLocked => write!(f, "TransferLocked"),
            TreeNodeStatus::SplitLocked => write!(f, "SplitLocked"),
            TreeNodeStatus::Splitted => write!(f, "Splitted"),
            TreeNodeStatus::Aggregated => write!(f, "Aggregated"),
            TreeNodeStatus::OnChain => write!(f, "OnChain"),
            TreeNodeStatus::Exited => write!(f, "Exited"),
            TreeNodeStatus::AggregateLock => write!(f, "AggregateLock"),
            TreeNodeStatus::Investigation => write!(f, "Investigation"),
            TreeNodeStatus::Lost => write!(f, "Lost"),
            TreeNodeStatus::Reimbursed => write!(f, "Reimbursed"),
            TreeNodeStatus::RenewLocked => write!(f, "RenewLocked"),
            TreeNodeStatus::ParentExited => write!(f, "ParentExited"),
            TreeNodeStatus::Consolidated => write!(f, "Consolidated"),
            TreeNodeStatus::WatchtowerExited => write!(f, "WatchtowerExited"),
            TreeNodeStatus::WatchtowerExitRecovered => write!(f, "WatchtowerExitRecovered"),
            TreeNodeStatus::Returned => write!(f, "Returned"),
            TreeNodeStatus::Unknown => write!(f, "Unknown"),
        }
    }
}

impl From<&str> for TreeNodeStatus {
    fn from(s: &str) -> Self {
        match s {
            "CREATING" => TreeNodeStatus::Creating,
            "AVAILABLE" => TreeNodeStatus::Available,
            "FROZEN_BY_ISSUER" => TreeNodeStatus::FrozenByIssuer,
            "TRANSFER_LOCKED" => TreeNodeStatus::TransferLocked,
            "SPLIT_LOCKED" => TreeNodeStatus::SplitLocked,
            "SPLITTED" => TreeNodeStatus::Splitted,
            "AGGREGATED" => TreeNodeStatus::Aggregated,
            "ON_CHAIN" => TreeNodeStatus::OnChain,
            "EXITED" => TreeNodeStatus::Exited,
            "AGGREGATE_LOCK" => TreeNodeStatus::AggregateLock,
            "INVESTIGATION" => TreeNodeStatus::Investigation,
            "LOST" => TreeNodeStatus::Lost,
            "REIMBURSED" => TreeNodeStatus::Reimbursed,
            "RENEW_LOCKED" => TreeNodeStatus::RenewLocked,
            "PARENT_EXITED" => TreeNodeStatus::ParentExited,
            "CONSOLIDATED" => TreeNodeStatus::Consolidated,
            "WATCHTOWER_EXITED" => TreeNodeStatus::WatchtowerExited,
            "WATCHTOWER_EXIT_RECOVERED" => TreeNodeStatus::WatchtowerExitRecovered,
            "RETURNED" => TreeNodeStatus::Returned,
            other => {
                tracing::warn!("Unrecognized TreeNodeStatus: {other}");
                TreeNodeStatus::Unknown
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeNode {
    pub id: TreeNodeId,
    pub tree_id: String,
    pub value: u64,
    pub parent_node_id: Option<TreeNodeId>,
    pub node_tx: Transaction,
    // TODO: improve model to only allow empty refunds txs on expected cases
    pub refund_tx: Option<Transaction>,
    /// The direct transaction of the node, this transaction is for the watchtower to broadcast.
    pub direct_tx: Option<Transaction>,
    /// The refund transaction of the node, this transaction is to pay to the user.
    pub direct_refund_tx: Option<Transaction>,
    /// The refund transaction of the node, this transaction is to pay to the user.
    pub direct_from_cpfp_refund_tx: Option<Transaction>,
    /// This vout is the vout to spend the previous transaction, which is in the
    /// parent node.
    pub vout: u32,
    pub verifying_public_key: PublicKey,
    pub owner_identity_public_key: Option<PublicKey>,
    /// The signing keyshare information of the node on the SE side.
    pub signing_keyshare: SigningKeyshare,
    pub status: TreeNodeStatus,
}

impl TreeNode {
    /// `None` for a node tx with no inputs, which [`Self::malformed_tx`] keeps
    /// out of the pool: such a leaf reads as neither due nor zero-timelock.
    fn node_sequence(&self) -> Option<Sequence> {
        self.node_tx.input.first().map(|input| input.sequence)
    }

    fn refund_sequence(&self) -> Result<Sequence, TreeServiceError> {
        self.refund_tx
            .as_ref()
            .ok_or(TreeServiceError::Generic("No refund tx".to_string()))?
            .input
            .first()
            .map(|input| input.sequence)
            .ok_or(TreeServiceError::Generic(
                "Refund tx has no inputs".to_string(),
            ))
    }

    pub fn needs_node_tx_renewed(&self) -> bool {
        let Some(sequence) = self.node_sequence() else {
            return false;
        };
        let sequence_num = sequence_timelock(sequence);
        trace!("Node tx sequence: {} node id: {}", sequence_num, self.id);
        sequence_num <= 100
    }

    pub fn needs_refund_tx_renewed(&self) -> Result<bool, TreeServiceError> {
        let sequence_num = sequence_timelock(self.refund_sequence()?);
        trace!("Refund tx sequence: {} node id: {}", sequence_num, self.id);
        Ok(sequence_num <= 100)
    }

    /// Whether this leaf is due a renewal: its refund timelock is expiring, or it
    /// is returned, which keeps it unspendable until renewed.
    pub fn needs_renewal(&self) -> Result<bool, TreeServiceError> {
        Ok(self.status == TreeNodeStatus::Returned || self.needs_refund_tx_renewed()?)
    }

    /// Whether this leaf renews by re-signing only its refunds one timelock
    /// interval lower. The operators allow it only for a returned leaf whose
    /// refund timelock is above their renewal threshold. At or below it, a
    /// returned leaf renews through the arms that reset the refund.
    pub fn renews_by_refund_decrement(&self) -> bool {
        self.status == TreeNodeStatus::Returned
            && self.refund_sequence().is_ok_and(|sequence| {
                sequence_timelock(sequence) > OPERATOR_RENEW_TIMELOCK_THRESHOLD
            })
    }

    pub fn is_zero_timelock(&self) -> bool {
        self.node_sequence()
            .is_some_and(|sequence| sequence_timelock(sequence) == 0)
    }

    /// Names the first transaction of this leaf that has no inputs or no outputs,
    /// or `None` when every one has both. Such a leaf can be neither renewed,
    /// sent nor exited, so the leaf pool only holds leaves for which this is
    /// `None`.
    pub fn malformed_tx(&self) -> Option<String> {
        [
            ("node tx", Some(&self.node_tx)),
            ("refund tx", self.refund_tx.as_ref()),
            ("direct tx", self.direct_tx.as_ref()),
            ("direct refund tx", self.direct_refund_tx.as_ref()),
            (
                "direct from cpfp refund tx",
                self.direct_from_cpfp_refund_tx.as_ref(),
            ),
        ]
        .into_iter()
        .find_map(|(name, tx)| {
            let tx = tx?;
            match (tx.input.is_empty(), tx.output.is_empty()) {
                (false, false) => None,
                (true, false) => Some(format!("{name} has no inputs")),
                (false, true) => Some(format!("{name} has no outputs")),
                (true, true) => Some(format!("{name} has no inputs and no outputs")),
            }
        })
    }

    pub fn direct_refund_tx(&self) -> Option<&Transaction> {
        // Zero-timelock nodes must not have a direct refund tx (SO enforces this).
        // During renew_zero_timelock, the direct refund tx is intentionally omitted,
        // so we must also omit it during transfers to avoid server rejection.
        if self.is_zero_timelock() {
            None
        } else {
            self.direct_tx.as_ref()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TreeNodeId(String);

impl TreeNodeId {
    pub fn generate() -> Self {
        Self(Uuid::now_v7().to_string())
    }
}

impl std::fmt::Display for TreeNodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for TreeNodeId {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err("TreeNodeId cannot be empty".to_string());
        }
        Ok(TreeNodeId(s.to_string()))
    }
}

pub struct TreeNodeTransactionSequence {
    pub next_sequence: Sequence,
    pub needs_refresh: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SigningKeyshare {
    /// The identifiers of the owners of the keyshare.
    pub owner_identifiers: Vec<Identifier>,
    /// The threshold of the keyshare.
    pub threshold: u32,
    pub public_key: PublicKey,
}

pub type LeavesReservationId = String;

/// Result of a reservation attempt.
#[derive(Debug, Clone)]
pub enum ReserveResult {
    /// Reservation succeeded.
    Success(LeavesReservation),
    /// Not enough balance even with pending changes - fail immediately.
    InsufficientFunds,
    /// Not enough available balance but pending would help - caller should wait.
    WaitForPending {
        /// Amount that would satisfy this request.
        needed: u64,
        /// Current available balance.
        available: u64,
        /// Pending balance that will become available.
        pending: u64,
    },
}

impl ReserveResult {
    /// Converts `ReserveResult` into a `Result<LeavesReservation, TreeServiceError>`.
    ///
    /// - `Success` returns `Ok(reservation)`
    /// - `InsufficientFunds` returns `Err(TreeServiceError::InsufficientFunds)`
    /// - `WaitForPending` returns an error (unexpected after swap completion)
    pub fn into_result(self) -> Result<LeavesReservation, TreeServiceError> {
        match self {
            ReserveResult::Success(r) => Ok(r),
            ReserveResult::InsufficientFunds => Err(TreeServiceError::InsufficientFunds),
            ReserveResult::WaitForPending { .. } => Err(TreeServiceError::Generic(
                "Unexpected WaitForPending after swap".into(),
            )),
        }
    }
}

/// The purpose of a leaf reservation, which determines how the reserved
/// leaves are treated in balance calculations and whether they are removed on refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReservationPurpose {
    /// Leaves being used for a payment - excluded from balance since they
    /// are about to be spent.
    #[default]
    Payment,
    /// Leaves will be swapped. Included in balance since we will receive
    /// the same amount back. Not removed by `set_leaves` to ensure consistent balance calculation.
    Swap,
}

impl std::fmt::Display for ReservationPurpose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReservationPurpose::Payment => write!(f, "Payment"),
            ReservationPurpose::Swap => write!(f, "Swap"),
        }
    }
}

impl std::str::FromStr for ReservationPurpose {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Payment" => Ok(ReservationPurpose::Payment),
            "Swap" => Ok(ReservationPurpose::Swap),
            _ => Err(format!("Unknown ReservationPurpose: {s}")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LeavesReservation {
    pub id: LeavesReservationId,
    pub leaves: Vec<TreeNode>,
}

impl LeavesReservation {
    pub fn new(leaves: Vec<TreeNode>, id: LeavesReservationId) -> Self {
        Self { id, leaves }
    }

    pub fn sum(&self) -> u64 {
        self.leaves.iter().map(|leaf| leaf.value).sum()
    }
}

/// Default maximum time to wait for pending balance before giving up.
pub const DEFAULT_MAX_WAIT_FOR_PENDING: Duration = Duration::from_secs(60);

/// Options for leaf selection behavior.
#[derive(Clone, Debug)]
pub struct SelectLeavesOptions {
    /// Maximum time to wait for pending balance to become available.
    ///
    /// - `Duration::ZERO`: Return immediately without waiting
    /// - Other duration: Wait up to the specified duration
    ///
    /// Default: 60 seconds
    pub max_wait_for_pending: Duration,
}

impl Default for SelectLeavesOptions {
    fn default() -> Self {
        Self {
            max_wait_for_pending: DEFAULT_MAX_WAIT_FOR_PENDING,
        }
    }
}

impl SelectLeavesOptions {
    /// Create options for immediate return without waiting.
    pub fn no_wait() -> Self {
        Self {
            max_wait_for_pending: Duration::ZERO,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TargetAmounts {
    AmountAndFee {
        amount_sats: u64,
        fee_sats: Option<u64>,
    },
    ExactDenominations {
        denominations: Vec<u64>,
    },
}

impl TargetAmounts {
    pub fn new_amount_and_fee(amount_sats: u64, fee_sats: Option<u64>) -> Self {
        Self::AmountAndFee {
            amount_sats,
            fee_sats,
        }
    }

    pub fn new_exact_denominations(denominations: Vec<u64>) -> Self {
        Self::ExactDenominations { denominations }
    }

    pub fn total_sats(&self) -> u64 {
        match self {
            Self::AmountAndFee {
                amount_sats,
                fee_sats,
            } => amount_sats.saturating_add(fee_sats.unwrap_or(0)),
            Self::ExactDenominations { denominations } => denominations.iter().sum(),
        }
    }
}

pub struct TargetLeaves<L = TreeNode> {
    pub amount_leaves: Vec<L>,
    pub fee_leaves: Option<Vec<L>>,
}

impl<L> TargetLeaves<L> {
    pub fn new(amount_leaves: Vec<L>, fee_leaves: Option<Vec<L>>) -> Self {
        Self {
            amount_leaves,
            fee_leaves,
        }
    }
}

/// Minimal "leaf-shaped" interface used by the selection algorithms in
/// [`select_helper`]. Implementing this for a slim `(id, value)` projection
/// lets storage backends (e.g. `PostgresTreeStore`) run the same selection
/// without first deserializing every leaf's full `data` JSON.
pub trait LeafLike: Clone {
    type Id: Eq;
    fn leaf_id(&self) -> &Self::Id;
    fn leaf_value(&self) -> u64;
}

impl LeafLike for TreeNode {
    type Id = TreeNodeId;
    fn leaf_id(&self) -> &Self::Id {
        &self.id
    }
    fn leaf_value(&self) -> u64 {
        self.value
    }
}

/// A leaf together with its ancestor chain up to the root.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LeafPedigree {
    pub leaf: TreeNode,
    pub ancestors: Vec<TreeNode>,
}

/// A low-level storage interface for managing tree nodes and leaf reservations.
///
/// `TreeStore` provides the fundamental storage operations for tree nodes, including
/// adding, retrieving, and updating leaves, as well as managing leaf reservations.
/// This trait abstracts the underlying storage mechanism, allowing for different
/// implementations such as in-memory storage, database storage, or distributed storage.
///
/// # Reservation System
///
/// The trait includes a reservation system that allows leaves to be temporarily
/// reserved for transactions, preventing double-spending while maintaining
/// transactional consistency.
///
/// A leaf is in the pool or in one reservation. A leaf a reservation holds stays
/// with it when another call writes it (the node is updated in place), since a
/// refresh can store a swap's outputs before the swap settles and another
/// reservation can take one. [`TreeStore::update_reservation`] takes the leaves
/// it keeps from the pool or from any other reservation.
#[macros::async_trait]
pub trait TreeStore: Send + Sync {
    /// Adds leaves to the pool. Re-adding an existing id overwrites the stored
    /// node: the operators are the source of truth for every field, including
    /// `value` and the verifying key. Chains are written by
    /// [`Self::store_ancestors`].
    async fn add_leaves(&self, leaves: &[TreeNode]) -> Result<(), TreeServiceError>;

    /// Stores the ancestors of `pedigrees`, leaving the leaf pool untouched.
    ///
    /// Each chain must run from its leaf's current parent to a root, which
    /// [`chain_reaches_root`] decides. A store takes a stored chain to be one that
    /// backs an exit and only looks for the parent, so a partial chain written
    /// here reads as exitable and produces transactions that cannot confirm.
    ///
    /// Unlike [`Self::add_leaves`], this neither inserts a leaf nor clears its spent
    /// marker, so a leaf spent since its pedigree was resolved stays spent, and a
    /// pedigree whose leaf the pool no longer holds is skipped: a chain is only ever
    /// removed with its leaf, so one stored for a leaf that is already gone would
    /// never be collected.
    async fn store_ancestors(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError>;

    /// Ids of the stored leaves that have no chain reaching their current parent,
    /// which is what [`Self::store_ancestors`] guarantees a stored chain does. See
    /// [`chain_backs_exit`], the same rule in Rust. A leaf that is itself a root
    /// needs no ancestors and is never reported.
    ///
    /// Returns ids only, but costs one lookup per stored leaf.
    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError>;

    /// Reconstructs the exit chains for many leaves at once, each as a
    /// [`LeafPedigree`] (the leaf plus its ancestors, nearest first), by walking
    /// `parent_node_id` up from each leaf. A leaf absent from the store is skipped,
    /// and a gap or cycle stops that walk and returns what it reached rather than
    /// erroring. Backends resolve the whole batch in a single query rather than one
    /// round-trip per leaf.
    async fn get_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError>;

    /// Retrieves all leaves currently stored in the store.
    ///
    /// This method returns a complete snapshot of all tree nodes stored
    /// in the store, including both available and reserved leaves.
    ///
    /// # Returns
    ///
    /// * `Result<Leaves, TreeServiceError>` - A vector containing all stored
    ///   tree nodes if successful, or an error if the operation fails
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * Storage access fails
    /// * Data corruption is detected
    /// * Deserialization of stored data fails
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeStore, TreeNodeStatus, TreeServiceError};
    ///
    /// # async fn example(store: &dyn TreeStore) -> Result<(), TreeServiceError> {
    /// let all_leaves = store.get_leaves().await?;
    /// let available_count = all_leaves.available.iter()
    ///     .filter(|leaf| leaf.status == TreeNodeStatus::Available)
    ///     .count();
    /// println!("Found {} available leaves out of {}", available_count, all_leaves.available.len());
    /// # Ok(())
    /// # }
    /// ```
    async fn get_leaves(&self) -> Result<Leaves, TreeServiceError>;

    /// The leaves of [`Self::get_leaves`], reserved or not, whose status is one
    /// of `statuses`. Storage backends override the default to filter in the
    /// database.
    async fn get_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        Ok(self.get_leaves().await?.with_status(statuses))
    }

    /// Returns the wallet's spendable balance: the sum of leaf values that
    /// would be included in `Leaves::balance()` (available + missing-operators
    /// + swap-reserved). Default impl falls through to `get_leaves`; storage
    /// backends that can compute this server-side should override to skip the
    /// per-leaf fetch + deserialization round-trip.
    async fn get_available_balance(&self) -> Result<u64, TreeServiceError> {
        let leaves = self.get_leaves().await?;
        Ok(leaves.balance())
    }

    /// Returns, keyed by leaf id, the keys needed to tell whether a stored
    /// leaf's ownership was already verified (see [`VerifiedLeafKeys`]). Lets a
    /// refresh skip re-deriving a signer pubkey for leaves that are unchanged
    /// since they were stored. Default impl falls through to `get_leaves`;
    /// storage backends should override to project only these columns and skip
    /// loading full nodes (and their transaction blobs).
    async fn get_verified_leaf_keys(
        &self,
    ) -> Result<HashMap<TreeNodeId, VerifiedLeafKeys>, TreeServiceError> {
        Ok(verified_leaf_keys_from_leaves(&self.get_leaves().await?))
    }

    /// Replaces the leaf pool with `leaves`, removing any prior leaf not in the
    /// set. A leaf added after `refresh_started_at` is kept even when absent, so
    /// a leaf added mid-refresh (e.g. from a payment) is not lost. A removed
    /// leaf's chain is removed with it; a surviving leaf keeps the chain
    /// [`Self::store_ancestors`] wrote for it.
    async fn set_leaves(
        &self,
        leaves: &[TreeNode],
        missing_operators_leaves: &[TreeNode],
        refresh_started_at: StoreInstant,
    ) -> Result<(), TreeServiceError>;

    /// Cancels a leaf reservation, replacing its leaves with the given keep-list.
    ///
    /// All leaves currently attached to this reservation are removed from the store.
    /// The reservation row is dropped. The supplied `leaves_to_keep` are then upserted
    /// into the available pool with no reservation, except a leaf another reservation
    /// holds (e.g. one a swap update took), which is updated and stays with it.
    ///
    /// To preserve today's "release everything back to the pool" behavior, callers
    /// pass the original reservation leaves as `leaves_to_keep`. To drop part of the
    /// set (e.g. operator-locked leaves the caller has just verified), callers pass
    /// only the leaves they have confirmed are safe to make available. Only the
    /// leaves are passed: their ancestor chains stayed in the store while they were
    /// reserved, so a returned leaf is already offline-exitable.
    async fn cancel_reservation(
        &self,
        id: &LeavesReservationId,
        leaves_to_keep: &[TreeNode],
    ) -> Result<(), TreeServiceError>;

    /// Finalizes a leaf reservation, marking the leaves as consumed and optionally adding new leaves to the main pool.
    ///
    /// This method permanently removes the reserved leaves from the store,
    /// indicating they have been successfully used in a transaction. Unlike
    /// cancellation, finalized leaves are not returned to the available pool.
    ///
    /// # Parameters
    ///
    /// * `id` - The unique reservation ID to finalize
    /// * `new_leaves` - Optional new leaves to add to the main pool. One another
    ///   reservation holds stays with it.
    ///
    /// # Returns
    ///
    /// * `Result<(), TreeServiceError>` - Ok if the reservation was successfully
    ///   finalized, or an error if the operation fails
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * The reservation ID does not exist
    /// * The reservation has already been cancelled or finalized
    /// * Storage operation fails
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeStore, TargetAmounts, TreeServiceError, ReservationPurpose, ReserveResult};
    ///
    /// # async fn example(store: &dyn TreeStore) -> Result<(), TreeServiceError> {
    /// let target = TargetAmounts::new_amount_and_fee(100_000, Some(2_000));
    /// if let ReserveResult::Success(reservation) = store.try_reserve_leaves(Some(&target), false, ReservationPurpose::Payment).await? {
    ///     // After successfully using the leaves in a transaction
    ///     store.finalize_reservation(&reservation.id, None).await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    async fn finalize_reservation(
        &self,
        id: &LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError>;

    /// Attempts to reserve leaves. Returns `ReserveResult` indicating:
    /// - `Success`: reservation completed
    /// - `InsufficientFunds`: not enough even with pending
    /// - `WaitForPending`: should wait for balance change
    ///
    /// Automatically tracks pending balance when reserved > needed.
    ///
    /// # Parameters
    ///
    /// * `target_amounts` - Optional target amounts for selection
    /// * `exact_only` - If `true`, only exact matches are allowed
    /// * `purpose` - The purpose of the reservation
    ///
    /// # Returns
    ///
    /// * `Result<ReserveResult, TreeServiceError>` - The result of the reservation attempt
    async fn try_reserve_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
    ) -> Result<ReserveResult, TreeServiceError>;

    async fn try_reserve_leaves_by_ids(
        &self,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError>;

    async fn try_select_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError>;

    /// Reads the clock the store stamps its rows with: the local clock for an
    /// in-memory store, the server's for a database store. Callers use
    /// [`Self::now`].
    async fn read_clock(&self) -> Result<platform_utils::time::SystemTime, TreeServiceError>;

    /// The current time on the store's clock, which [`Self::set_leaves`] takes.
    async fn now(&self) -> Result<StoreInstant, TreeServiceError> {
        Ok(StoreInstant::from_store_clock(self.read_clock().await?))
    }

    /// Subscribe to balance change notifications.
    ///
    /// Returns a `watch::Receiver` that notifies when the balance changes.
    /// Callers can use `changed().await` to wait for balance changes.
    /// The value sent is not meaningful - only the notification matters.
    fn subscribe_balance_changes(&self) -> watch::Receiver<()>;

    /// Updates a reservation after a swap operation.
    ///
    /// This method is used when a swap has been performed and we need to
    /// update the reservation to use specific leaves from the swap output.
    /// The operation:
    /// 1. Updates the reservation to use the provided `reserved_leaves`, taking
    ///    them from the pool or from any other reservation
    /// 2. Adds the `change_leaves` to the available pool, except one another
    ///    reservation holds, which stays with it
    ///
    /// The reservation's permit is preserved - no new permit is needed.
    ///
    /// # Parameters
    ///
    /// * `reservation_id` - The ID of the existing reservation to update
    /// * `reserved_leaves` - The exact leaves to keep in the reservation
    /// * `change_leaves` - The change from the swap, added to the available pool
    ///   unless another reservation holds it
    ///
    /// Both sets carry their ancestors: swap outputs are fresh nodes whose chain
    /// is otherwise unstored, so without them the leaf could not be exited offline.
    ///
    /// # Returns
    ///
    /// * `Result<LeavesReservation, TreeServiceError>` - The updated reservation
    async fn update_reservation(
        &self,
        reservation_id: &LeavesReservationId,
        reserved_leaves: &[TreeNode],
        change_leaves: &[TreeNode],
    ) -> Result<LeavesReservation, TreeServiceError>;
}

pub enum LeafSelection {
    Exact(Vec<TreeNode>),
    SwapNeeded(Vec<TreeNode>),
}

#[macros::async_trait]
pub trait TreeService: Send + Sync {
    /// Notifies each time leaves reach the pool, for the work that has to follow
    /// them there: an exit chain to collect, a consolidation to consider.
    ///
    /// A prompt to go and look, not a record of what arrived. It carries no ids,
    /// and a listener that lags misses notifications, so what follows one has to
    /// read the pool for itself. A refresh cannot tell which of the leaves the
    /// operators reported are new and notifies for any of them.
    fn subscribe_leaves_added(&self) -> broadcast::Receiver<()>;

    /// Returns the total balance of all available leaves in the tree.
    ///
    /// This method calculates the sum of all leaf values that have a status of
    /// `TreeNodeStatus::Available`. It first retrieves all leaves from the local cache
    /// and filters out any that are not available before calculating the total.
    ///
    /// # Returns
    ///
    /// * `Result<u64, TreeServiceError>` - The total balance in satoshis if successful,
    ///   or an error if the operation fails.
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TreeServiceError};
    /// use spark::signer::Signer;
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>) -> Result<(), TreeServiceError> {
    /// // Ensure the cache is up to date
    /// tree_service.refresh_leaves().await?;
    ///
    /// // Get the available balance
    /// let balance = tree_service.get_available_balance().await?;
    /// println!("Available balance: {} sats", balance);
    /// # Ok(())
    /// # }
    /// ```
    async fn get_available_balance(&self) -> Result<u64, TreeServiceError>;

    /// Lists all leaves from the local cache.
    ///
    /// This method retrieves the current set of tree nodes stored in the local state
    /// without making any network calls. To update the cache with the latest data
    /// from the server, call [`refresh_leaves`] first.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<TreeNode>, TreeServiceError>` - A vector of tree nodes representing
    ///   the leaves in the local cache, or an error if the operation fails.
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TreeServiceError};
    /// use spark::signer::Signer;
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>) -> Result<(), TreeServiceError> {
    /// // First refresh to get the latest data
    /// tree_service.refresh_leaves().await?;
    ///
    /// // Then list the leaves
    /// let leaves = tree_service.list_leaves().await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn list_leaves(&self) -> Result<Leaves, TreeServiceError>;

    /// Lists the stored leaves whose status is one of `statuses`, reserved or
    /// not.
    async fn list_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError>;

    /// Fetches specific tree nodes by ID from the operators, optionally
    /// including each node's ancestors up to the root.
    async fn fetch_nodes(
        &self,
        node_ids: &[TreeNodeId],
        include_parents: bool,
    ) -> Result<Vec<TreeNode>, TreeServiceError>;

    /// Reads each leaf's exit chain (the leaf plus its ancestors up to the root)
    /// from the durable store, so an exit builds with the operators offline. A
    /// leaf whose stored chain does not reach the root comes back with a partial
    /// one; a leaf absent from the store is omitted.
    async fn load_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError>;

    /// Persists each leaf's ancestor chain, leaving the leaf pool untouched, so a
    /// chain resolved after its leaf was stored completes it in place. Publishes
    /// an exit state change: a leaf that could not be exited offline before now
    /// can.
    async fn store_exit_chains(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError>;

    /// The same write, replaying a chain read back from a backup. Publishes
    /// nothing: the backup is where the chain came from, so it cannot be the
    /// thing that made the backup stale.
    async fn restore_exit_chains(&self, pedigrees: &[LeafPedigree])
    -> Result<(), TreeServiceError>;

    /// Ids of the stored leaves whose chain cannot back a unilateral exit.
    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError>;

    /// Pairs each leaf id with its ancestor chain, fetched from the operators in
    /// one `include_parents` query.
    ///
    /// Best-effort: a failed fetch (e.g. a sporadic network error) is not fatal and
    /// yields nothing rather than erroring, so a caller can try again later. A chain
    /// the operators cannot complete comes back partial, which a caller checks for.
    async fn fetch_pedigrees_from_operators(&self, leaf_ids: &[TreeNodeId]) -> Vec<LeafPedigree>;

    /// Refreshes the tree state by fetching the latest leaves from the server.
    ///
    /// This method clears the current local cache of leaves and fetches all available
    /// leaves from the coordinator, storing them in the local state. It handles pagination
    /// internally and will continue fetching until all leaves have been retrieved.
    ///
    /// # Returns
    ///
    /// * `Result<(), TreeServiceError>` - Ok if the refresh was successful, or an error
    ///   if any part of the operation fails.
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * Communication with the server fails
    /// * Deserialization of leaf data fails
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TreeServiceError};
    /// use spark::signer::Signer;
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>) -> Result<(), TreeServiceError> {
    /// // Refresh the local cache with the latest leaves from the server
    /// tree_service.refresh_leaves().await?;
    ///
    /// // Now you can work with the updated leaves
    /// let leaves = tree_service.list_leaves().await?;
    /// # Ok(())
    /// # }
    /// ```
    async fn refresh_leaves(&self) -> Result<(), TreeServiceError>;

    /// Inserts new leaves into the tree, each with the ancestors the caller
    /// already knows.
    ///
    /// A producer that already holds a leaf's chain (a deposit root has none; a
    /// claim can fetch it) passes it here so the store need not rediscover it.
    /// Any leaf a renewal reparents is completed against the coordinator.
    ///
    /// # Parameters
    ///
    /// * `leaves` - The leaves to insert.
    ///
    /// # Returns
    ///
    /// * `Result<Vec<TreeNode>, TreeServiceError>` - The inserted leaves (renewed
    ///   where a timelock required it), or an error if the operation fails.
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * The leaves contain invalid data
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TreeNode, TreeServiceError};
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>, new_leaves: Vec<TreeNode>) -> Result<(), TreeServiceError> {
    /// // Insert leaves
    /// let result = tree_service.insert_leaves(new_leaves).await?;
    /// println!("Inserted {} leaves", result.len());
    /// # Ok(())
    /// # }
    /// ```
    async fn insert_leaves(&self, leaves: Vec<TreeNode>)
    -> Result<Vec<TreeNode>, TreeServiceError>;

    /// Stores leaves together with their ancestor chains exactly as given, with
    /// no timelock renewal and no operator round-trip. A leaf already stored
    /// keeps its place in the pool, and a chain given for it replaces its stored
    /// one wholesale, complete or not; an empty chain reads as unknown and
    /// leaves the stored one alone. Leaves not named are untouched.
    async fn restore_leaves(&self, leaves: &[LeafPedigree]) -> Result<(), TreeServiceError>;

    /// Selects and reserves leaves from the tree that match the specified target amounts.
    ///
    /// This method finds a combination of available leaves that can satisfy the target
    /// amounts for both the main amount and optional fee. The selected leaves are
    /// automatically reserved to prevent double-spending until the reservation is
    /// either finalized or cancelled.
    ///
    /// # Parameters
    ///
    /// * `target_amounts` - Optional target amounts specifying the desired amount and fee.
    ///   If `None`, all available leaves are selected.
    /// * `purpose` - The purpose of the reservation, which determines how reserved
    ///   leaves affect balance calculations. Use `Payment` for spending operations
    ///   and `Swap` for leaf reorganization.
    /// * `options` - Options controlling selection behavior, such as how long to wait
    ///   for pending balance to become available.
    ///
    /// # Returns
    ///
    /// * `Result<LeavesReservation, TreeServiceError>` - A reservation containing the
    ///   selected leaves and a unique reservation ID, or an error if no suitable
    ///   combination of leaves can be found.
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * No combination of leaves can satisfy the target amounts
    /// * Insufficient funds are available (or pending balance would be needed in no-wait mode)
    /// * The target amounts are invalid (e.g., zero or negative)
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TargetAmounts, ReservationPurpose, SelectLeavesOptions, TreeServiceError};
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>) -> Result<(), TreeServiceError> {
    /// // Select leaves for a specific amount with fee
    /// let target = TargetAmounts::new_amount_and_fee(100_000, Some(1_000)); // 100k sats + 1k fee
    /// let reservation = tree_service.select_leaves(Some(&target), ReservationPurpose::Payment, SelectLeavesOptions::default()).await?;
    /// println!("Reserved {} leaves with ID: {}", reservation.leaves.len(), reservation.id);
    ///
    /// # Ok(())
    /// # }
    /// ```
    async fn select_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        purpose: ReservationPurpose,
        options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError>;

    async fn reserve_leaves_by_ids(
        &self,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError>;

    /// Reserves leaves of which a separate set funds each of `amounts`
    /// exactly, swapping them with the SSP once when the available leaves
    /// cannot be split that way.
    async fn select_leaves_for_amounts(
        &self,
        amounts: &[u64],
        purpose: ReservationPurpose,
        options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError>;

    /// Selects leaves for a deferred-signing send package without reserving
    /// them, renewing the node and refund timelocks of any selected leaf that
    /// needs it so the package is signed over up-to-date leaves. Renewal
    /// briefly reserves the leaves and persists the renewed data; when no
    /// renewal is needed the selection is read-only.
    async fn select_leaves_for_package(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError>;

    /// [`select_leaves_for_package`](Self::select_leaves_for_package) for leaves
    /// of which a separate set funds each of `amounts` exactly, whatever their
    /// denominations. When the available leaves cannot be split that way, the
    /// leaves to swap cover the amounts' total.
    async fn select_leaves_for_package_by_amounts(
        &self,
        amounts: &[u64],
    ) -> Result<LeafSelection, TreeServiceError>;

    /// Cancels a leaf reservation and returns the reserved leaves to the available pool.
    ///
    /// This method releases a previously created reservation, making the reserved leaves
    /// available again for future selections. This is useful when a transaction fails
    /// or is aborted, and the reserved leaves should be returned to the pool.
    ///
    /// # Parameters
    ///
    /// * `reservation` - The reservation to cancel, including its current leaves
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * Storage operation fails
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TargetAmounts, ReservationPurpose, SelectLeavesOptions, TreeServiceError};
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>) -> Result<(), TreeServiceError> {
    /// // Create a reservation
    /// let target = TargetAmounts::new_amount_and_fee(50_000, None);
    /// let reservation = tree_service.select_leaves(Some(&target), ReservationPurpose::Payment, SelectLeavesOptions::default()).await?;
    ///
    /// // Later, if the transaction fails, cancel the reservation
    /// tree_service.cancel_reservation(reservation).await;
    /// println!("Reservation cancelled, leaves returned to pool");
    /// # Ok(())
    /// # }
    /// ```
    async fn cancel_reservation(
        &self,
        reservation: LeavesReservation,
    ) -> Result<(), TreeServiceError>;

    /// Finalizes a leaf reservation, marking the reserved leaves as consumed and optionally adding new leaves to the main pool.
    ///
    /// This method permanently removes the reserved leaves from the available pool,
    /// indicating that they have been successfully used in a transaction. Unlike
    /// [`cancel_reservation`], finalized leaves are not returned to the pool and
    /// are considered spent.
    ///
    /// # Parameters
    ///
    /// * `id` - The unique reservation ID returned from [`select_leaves`]
    /// * `new_leaves` - Optional new leaves to add to the main pool.
    ///
    /// # Errors
    ///
    /// Returns a `TreeServiceError` if:
    /// * The reservation ID does not exist
    /// * The reservation has already been finalized
    /// * Storage operation fails
    ///
    /// # Examples
    ///
    /// ```
    /// use spark::tree::{TreeService, TargetAmounts, ReservationPurpose, SelectLeavesOptions, TreeServiceError};
    ///
    /// # async fn example(tree_service: Box<dyn TreeService>) -> Result<(), TreeServiceError> {
    /// // Create a reservation
    /// let target = TargetAmounts::new_amount_and_fee(75_000, Some(2_000));
    /// let reservation = tree_service.select_leaves(Some(&target), ReservationPurpose::Payment, SelectLeavesOptions::default()).await?;
    ///
    /// // After successfully using the leaves in a transaction, finalize the reservation
    /// tree_service.finalize_reservation(reservation.id, None).await;
    /// println!("Reservation finalized, leaves marked as spent");
    /// # Ok(())
    /// # }
    /// ```
    async fn finalize_reservation(
        &self,
        id: LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError>;

    /// Pairs each of `leaves` with the key derived from its node id, the key
    /// this service signs with, after checking the leaf is held under that key.
    /// Errors on a leaf held under any other key.
    async fn leaves_to_send(
        &self,
        leaves: Vec<TreeNode>,
    ) -> Result<Vec<LeafKeyTweak>, TreeServiceError>;
}
