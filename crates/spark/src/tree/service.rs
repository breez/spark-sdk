use futures::future::join_all;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bitcoin::secp256k1::PublicKey;
use platform_utils::tokio;
use platform_utils::tokio::sync::broadcast;
use tracing::{debug, error, info, trace, warn};

use crate::tree::{
    LeafPedigree, LeafSelection, Leaves, ReservationPurpose, ReserveResult, SelectLeavesOptions,
    TreeNodeStatus,
};
use crate::{
    Network,
    operator::{
        OperatorPool,
        rpc::{
            SparkRpcClient,
            spark::{
                QueryNodesRequest, TreeNodeIds, TreeNodeStatus as ProtoTreeNodeStatus,
                query_nodes_request::Source,
            },
        },
    },
    services::{RenewalCandidate, Swap, TimelockManager, TransferId, TransferStatus},
    signer::{LeafSigningKey, SparkSigner},
    tree::{
        LeavesReservation, LeavesReservationId, TargetAmounts, TreeNodeId, TreeService, TreeStore,
        assemble_exit_chains, chain_reaches_root, select_helper,
    },
    utils::{
        backoff_delay_ms,
        leaf_key_tweak::with_node_id_keys,
        paging::{PagingFilter, PagingResult, pager},
    },
};

use super::{
    LeafKeyTweak, TreeNode, error::TreeServiceError, exit_chain_resolver::LEAVES_PER_FETCH,
};

pub struct SynchronousTreeService {
    identity_pubkey: PublicKey,
    network: Network,
    operator_pool: Arc<OperatorPool>,
    state: Arc<dyn TreeStore>,
    timelock_manager: Arc<TimelockManager>,
    spark_signer: Arc<dyn SparkSigner>,
    /// Absent for an owner with no service provider to swap with, which is what
    /// a service provider itself is. Swapping is then refused; nothing else on
    /// the service depends on it.
    swap_service: Option<Arc<Swap>>,
    /// The swap reservations found at the first refresh that are not resolved yet.
    /// `None` until that first read succeeded.
    leftover_swaps: tokio::sync::Mutex<Option<Vec<(LeavesReservationId, TransferId)>>>,
    leaves_added: broadcast::Sender<()>,
    /// Published to when a timelock renewal rebuilds the transactions a leaf is
    /// exited with, replacing the data a unilateral exit is built from.
    exit_state_changed: Option<tokio::sync::watch::Sender<()>>,
    /// Stands in for the renewal the timelock manager performs, so a test can
    /// drive one without an operator to sign it.
    #[cfg(test)]
    renew_stub: Option<RenewStub>,
}

#[cfg(test)]
type RenewStub = Box<dyn Fn(Vec<RenewalCandidate>) -> Vec<LeafPedigree> + Send + Sync>;

/// Leaves after a renewal pass, the renewed and the untouched alike. A renewed
/// leaf comes back with rebuilt transactions, usually under the parent it
/// already had; the renewal that injects a split node reparents it onto that.
struct RenewalOutcome {
    pedigrees: Vec<LeafPedigree>,
    /// Whether the pass actually rebuilt a leaf's refund transaction. Not the
    /// same as one being due: the operators can refuse a renewal, and the leaf
    /// is handed back exactly as it came to be tried again next pass, with
    /// nothing for a listener to act on.
    any_renewal_landed: bool,
}

/// Splits a refresh's leaves into the ones worth renewing and the ones already on
/// their way out. Only a spendable leaf, or a returned one that renewal makes
/// spendable again, is renewed: the statuses the exit added are either part-way
/// out or already locked by the operators, and asking for a new timelock on one
/// of those is at best refused, while a node that no longer carries a refund
/// fails the check outright and would take the whole refresh down with it.
///
/// Named as what is kept rather than what is excluded, so a status added later is
/// left out until someone decides it belongs.
fn partition_renewable(leaves: Vec<TreeNode>) -> (Vec<TreeNode>, Vec<TreeNode>) {
    leaves.into_iter().partition(|leaf| {
        matches!(
            leaf.status,
            TreeNodeStatus::Available | TreeNodeStatus::Returned
        )
    })
}

/// Whether `leaf` may enter the pool, logging why not. A leaf is kept out when
/// one of its transactions has no inputs or no outputs (see
/// [`TreeNode::malformed_tx`]), which leaves it as if the operators had not
/// reported it: a well-formed copy served later is picked up as usual.
fn well_formed(leaf: &TreeNode, source: &str) -> bool {
    match leaf.malformed_tx() {
        None => true,
        Some(defect) => {
            error!("Leaving out leaf {} from {source}: its {defect}", leaf.id);
            false
        }
    }
}

/// What to do about a swap reservation found at the first refresh.
#[derive(Debug, PartialEq, Eq)]
enum LeftoverSwapAction {
    /// The service provider took the leaves: claim the swap's incoming transfer.
    Complete,
    /// The transfer can still complete: check again at the next refresh.
    LookAgain,
    /// Nothing to complete: the reservation is left to its timeout.
    Leave,
}

/// `status` is `None` for a transfer the lookup did not return.
fn leftover_swap_action(status: Option<TransferStatus>) -> LeftoverSwapAction {
    match status {
        Some(TransferStatus::Completed) => LeftoverSwapAction::Complete,
        Some(
            TransferStatus::SenderInitiated
            | TransferStatus::SenderInitiatedCoordinator
            | TransferStatus::SenderKeyTweakPending
            | TransferStatus::ApplyingSenderKeyTweak
            | TransferStatus::SenderKeyTweaked
            | TransferStatus::ReceiverKeyTweaked
            | TransferStatus::ReceiverKeyTweakLocked
            | TransferStatus::ReceiverKeyTweakApplied
            | TransferStatus::ReceiverRefundSigned,
        ) => LeftoverSwapAction::LookAgain,
        None
        | Some(TransferStatus::Expired | TransferStatus::Returned | TransferStatus::Unknown) => {
            LeftoverSwapAction::Leave
        }
    }
}

/// Pairs each reservation with the transfer named by its id, dropping an id
/// that is no transfer id.
fn swap_transfer_ids(
    reservation_ids: Vec<LeavesReservationId>,
) -> Vec<(LeavesReservationId, TransferId)> {
    reservation_ids
        .into_iter()
        .filter_map(|id| {
            let transfer_id = Swap::reservation_transfer_id(&id)?;
            Some((id, transfer_id))
        })
        .collect()
}

/// Notifications buffered per listener before it starts missing them. Each one
/// says only that the pool grew, so a listener that falls behind loses nothing
/// a single later notification does not tell it just as well.
const LEAVES_ADDED_CAPACITY: usize = 16;

#[macros::async_trait]
impl TreeService for SynchronousTreeService {
    fn subscribe_leaves_added(&self) -> broadcast::Receiver<()> {
        self.leaves_added.subscribe()
    }

    async fn list_leaves(&self) -> Result<Leaves, TreeServiceError> {
        self.state.get_leaves().await
    }

    async fn list_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        self.state.get_leaves_with_status(statuses).await
    }

    async fn fetch_nodes(
        &self,
        node_ids: &[TreeNodeId],
        include_parents: bool,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        let client = &self.operator_pool.get_coordinator().client;
        let mut nodes = Vec::new();
        for batch in node_ids.chunks(LEAVES_PER_FETCH) {
            let source = Source::NodeIds(TreeNodeIds {
                node_ids: batch.iter().map(ToString::to_string).collect(),
            });
            nodes.extend(
                self.query_nodes(client, include_parents, Some(source), vec![])
                    .await?,
            );
        }
        Ok(nodes)
    }

    async fn load_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError> {
        // The store resolves every chain in one query; no operator top-up, so this
        // stays usable with the operators offline.
        self.state.get_exit_chains(leaf_ids).await
    }

    async fn store_exit_chains(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        if pedigrees.is_empty() {
            return Ok(());
        }
        self.state.store_ancestors(pedigrees).await?;
        self.signal_exit_state_changed();
        Ok(())
    }

    async fn restore_exit_chains(
        &self,
        pedigrees: &[LeafPedigree],
    ) -> Result<(), TreeServiceError> {
        if pedigrees.is_empty() {
            return Ok(());
        }
        self.state.store_ancestors(pedigrees).await
    }

    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError> {
        self.state.leaves_missing_exit_chains().await
    }

    async fn cancel_reservation(
        &self,
        reservation: LeavesReservation,
    ) -> Result<(), TreeServiceError> {
        let leaves_to_keep = self.verify_leaves_against_coordinator(&reservation).await;
        self.state
            .cancel_reservation(&reservation.id, &leaves_to_keep)
            .await
    }

    async fn finalize_reservation(
        &self,
        id: LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError> {
        let new_leaves: Option<Vec<TreeNode>> = new_leaves.map(|leaves| {
            leaves
                .iter()
                .filter(|leaf| well_formed(leaf, "a finalized reservation"))
                .cloned()
                .collect()
        });
        self.state
            .finalize_reservation(&id, new_leaves.as_deref())
            .await?;
        // A swap's change, which the reservation being finalized paid for.
        self.notify_leaves_added(new_leaves.as_deref().unwrap_or_default());
        Ok(())
    }

    async fn insert_leaves(
        &self,
        leaves: Vec<TreeNode>,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        // The leaves go in without a chain; a renewal resolves the one parent it
        // needs and returns the reparented leaf with the chain it rebuilt.
        let RenewalOutcome {
            pedigrees,
            any_renewal_landed,
        } = self.check_renew_nodes(bare_pedigrees(leaves)).await?;
        let leaves: Vec<TreeNode> = pedigrees.iter().map(|p| p.leaf.clone()).collect();
        self.state.add_leaves(&leaves).await?;
        self.store_renewed_chains(&pedigrees, any_renewal_landed)
            .await;
        self.notify_leaves_added(&leaves);
        Ok(leaves)
    }

    async fn restore_leaves(&self, leaves: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        // The only leaves whose data comes from outside the SDK, so the only ones
        // whose ownership nothing else has established. A refresh will not do it
        // later either: it skips a leaf whose stored keys match the ones reported,
        // which an unchecked import satisfies by definition.
        let owned = self
            .retain_owned(&leaves.iter().map(|p| &p.leaf).collect::<Vec<_>>())
            .await?;
        let leaves: Vec<LeafPedigree> = leaves
            .iter()
            .filter(|p| owned.contains(&p.leaf.id) && well_formed(&p.leaf, "a restore"))
            .cloned()
            .collect();
        let nodes: Vec<TreeNode> = leaves.iter().map(|p| p.leaf.clone()).collect();
        self.state.add_leaves(&nodes).await?;
        // The chains ride in on the backup rather than the leaf lifecycle, so they
        // go through the ancestor-only write, and only once they still span their
        // leaf: an import predating a renewal describes a parent it no longer has.
        let restorable: Vec<LeafPedigree> = leaves
            .iter()
            .filter(|p| !p.ancestors.is_empty() && chain_reaches_root(&p.leaf, &p.ancestors))
            .cloned()
            .collect();
        self.restore_exit_chains(&restorable).await
    }

    async fn fetch_pedigrees_from_operators(&self, leaf_ids: &[TreeNodeId]) -> Vec<LeafPedigree> {
        if leaf_ids.is_empty() {
            return Vec::new();
        }
        match self.fetch_nodes(leaf_ids, true).await {
            Ok(nodes) => {
                let node_map: HashMap<TreeNodeId, TreeNode> =
                    nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
                assemble_exit_chains(&node_map, leaf_ids)
            }
            Err(e) => {
                // Not fatal: these leaves stay un-exitable offline until a later
                // attempt resolves them.
                warn!("Failed to fetch ancestors from operators: {e:?}");
                Vec::new()
            }
        }
    }

    /// Selects leaves from the tree that sum up to exactly the target amounts.
    /// If such a combination of leaves does not exist, it performs a swap to get a set of leaves matching the target amounts.
    /// If no leaves can be selected, returns an error.
    ///
    /// Uses notification-based waiting: if balance is insufficient but pending
    /// balance from in-flight swaps would help, waits for balance changes
    /// instead of failing immediately (unless `options.max_wait_for_pending` is `Duration::ZERO`).
    async fn select_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        purpose: ReservationPurpose,
        options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError> {
        trace!(
            "Selecting leaves for target amounts: {target_amounts:?}, purpose: {purpose:?}, options: {options:?}"
        );

        let max_wait = options.max_wait_for_pending;

        let mut balance_rx = self.state.subscribe_balance_changes();
        let wait_start = platform_utils::time::Instant::now();
        let mut wait_count = 0u32;

        loop {
            let reserve_result = self
                .state
                .try_reserve_leaves(target_amounts, false, purpose)
                .await?;

            // Handle non-success cases first with early continue/return
            let reservation = match reserve_result {
                ReserveResult::InsufficientFunds => {
                    return Err(TreeServiceError::InsufficientFunds);
                }
                ReserveResult::WaitForPending {
                    needed,
                    available,
                    pending,
                } => {
                    // If configured for no waiting, return InsufficientFunds immediately
                    if max_wait.is_zero() {
                        return Err(TreeServiceError::InsufficientFunds);
                    }
                    info!(
                        "Waiting for pending balance: available={available}, needed={needed}, pending={pending}",
                    );
                    self.wait_for_pending_balance(
                        &mut balance_rx,
                        &wait_start,
                        &mut wait_count,
                        max_wait,
                        available,
                        pending,
                    )
                    .await?;
                    continue;
                }
                ReserveResult::Success(r) => r,
            };

            let reservation = self.renew_reservation_timelocks(reservation).await?;

            // Check if swap is needed
            if self.reservation_matches_target(&reservation, target_amounts) {
                trace!("Selected leaves match requirements, no swap needed");
                return Ok(reservation);
            }

            // Perform swap and update reservation
            return self
                .perform_swap_and_update_reservation(reservation, target_amounts)
                .await;
        }
    }

    async fn reserve_leaves_by_ids(
        &self,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError> {
        self.state
            .try_reserve_leaves_by_ids(leaf_ids, purpose)
            .await
    }

    async fn select_leaves_for_package(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError> {
        match self.state.try_select_leaves(target_amounts).await? {
            LeafSelection::Exact(leaves) => Ok(LeafSelection::Exact(
                self.renew_leaves_timelocks(leaves).await?,
            )),
            LeafSelection::SwapNeeded(leaves) => Ok(LeafSelection::SwapNeeded(
                self.renew_leaves_timelocks(leaves).await?,
            )),
        }
    }

    #[expect(clippy::too_many_lines)]
    async fn refresh_leaves(&self) -> Result<(), TreeServiceError> {
        self.check_leftover_swaps().await;

        // Capture the start time before any network calls from the store's clock.
        // This uses the DB server time for database-backed stores to avoid clock skew.
        // Leaves added after this time will be preserved even if not in the refresh data.
        let refresh_started_at = self.state.now().await?;

        // Prepare queries for coordinator and all operators and run them in parallel
        let coordinator_client = self.operator_pool.get_coordinator().client.clone();
        let operators: Vec<_> = self
            .operator_pool
            .get_non_coordinator_operators()
            .map(|op| (op.id, op.client.clone()))
            .collect();

        // Leaves only. Asking for each leaf's ancestors here would re-download every
        // chain on every refresh, including the ones already stored.
        let coord_fut = self.query_nodes(&coordinator_client, false, None, held_leaf_statuses());
        let op_futs = operators.iter().map(|(id, client)| async move {
            (
                *id,
                self.query_nodes(client, false, None, held_leaf_statuses())
                    .await,
            )
        });

        let (coordinator_leaves_res, operator_results) = tokio::join!(coord_fut, join_all(op_futs));
        // Status cannot pick the leaves out of the response any more: now that a
        // mid-exit leaf is asked for, an ancestor of one is just as able to come
        // back `OnChain` as the leaf below it. Go by shape instead, and drop what
        // another node in the same response calls its parent: an ancestor is not
        // a leaf, whatever status it is in.
        let coordinator_nodes = coordinator_leaves_res?;
        let parent_ids: HashSet<TreeNodeId> = coordinator_nodes
            .iter()
            .filter_map(|n| n.parent_node_id.clone())
            .collect();
        let coordinator_leaves: Vec<TreeNode> = coordinator_nodes
            .into_iter()
            .filter(|n| !parent_ids.contains(&n.id) && well_formed(n, "a refresh"))
            .collect();
        debug!(
            leaves = coordinator_leaves.len(),
            "refresh_leaves: fetched leaves"
        );

        // Propagate any operator query error to preserve original behavior and
        // collect successful operator leaves for later comparison
        let mut operator_leaves_vec: Vec<Vec<TreeNode>> = Vec::new();
        for (id, res) in operator_results {
            match res {
                Ok(leaves) => operator_leaves_vec.push(leaves),
                Err(e) => {
                    error!("Failed to query operator {id}: {e:?}");
                    return Err(e);
                }
            }
        }

        let mut missing_operator_leaves_map: HashMap<TreeNodeId, TreeNode> = HashMap::new();
        let mut ignored_leaves_map: HashMap<TreeNodeId, TreeNode> = HashMap::new();

        // For each operator's leaves, compare against coordinator in the same way as before
        for (operator_id, operator_leaves) in operators.into_iter().zip(operator_leaves_vec) {
            // Paging over a set the operator is concurrently mutating can return the
            // same leaf on more than one page, so keep the first occurrence.
            let mut operator_leaves_by_id: HashMap<&TreeNodeId, &TreeNode> =
                HashMap::with_capacity(operator_leaves.len());
            for operator_leaf in &operator_leaves {
                operator_leaves_by_id
                    .entry(&operator_leaf.id)
                    .or_insert(operator_leaf);
            }

            for leaf in &coordinator_leaves {
                if let Some(operator_leaf) = operator_leaves_by_id.get(&leaf.id).copied() {
                    if leaf_copies_disagree(leaf, operator_leaf) {
                        warn!(
                            "Ignoring leaf due to mismatch between coordinator and operator {}. Coordinator: {:?}, Operator: {:?}",
                            operator_id.0, leaf, operator_leaf
                        );
                        missing_operator_leaves_map.insert(leaf.id.clone(), leaf.clone());
                    }
                } else {
                    warn!(
                        "Ignoring leaf due to missing from operator {}: {:?}",
                        operator_id.0, leaf.id
                    );
                    missing_operator_leaves_map.insert(leaf.id.clone(), leaf.clone());
                }
            }
        }

        // Every reported leaf needs an ownership check (our signing share plus the
        // operators' share must equal the verifying key). The check is not gated on
        // status: a leaf part-way through an exit is still ours, and dropping it
        // here would strand the chain that exit resumes from.
        let reported_leaves: Vec<&TreeNode> = coordinator_leaves.iter().collect();

        // Deriving our leaf pubkey is a network round-trip on a remote signer, so
        // re-deriving every leaf each refresh would flood the signer and stall
        // payments behind its rate limiter on large wallets. For remote signers we
        // skip leaves already stored with matching keys (see `VerifiedLeafKeys`),
        // re-checking only new or changed leaves. Local signers derive cheaply, so
        // they skip the store read and verify every available leaf. Remaining
        // fetches run concurrently, leaving the signer to bound its own
        // concurrency; order is preserved for the zip below.
        let already_verified = if self.spark_signer.is_remote() {
            self.state.get_verified_leaf_keys().await?
        } else {
            HashMap::new()
        };
        let unverified_leaves: Vec<&TreeNode> = reported_leaves
            .iter()
            .copied()
            .filter(|leaf| {
                !already_verified.get(&leaf.id).is_some_and(|keys| {
                    keys.verifying_public_key == leaf.verifying_public_key
                        && keys.signing_keyshare_public_key == leaf.signing_keyshare.public_key
                })
            })
            .collect();

        let owned = self.retain_owned(&unverified_leaves).await?;
        for leaf in &unverified_leaves {
            if !owned.contains(&leaf.id) {
                ignored_leaves_map.insert(leaf.id.clone(), (*leaf).clone());
            }
        }

        let new_leaves = coordinator_leaves
            .into_iter()
            .filter(|leaf| {
                !missing_operator_leaves_map.contains_key(&leaf.id)
                    && !ignored_leaves_map.contains_key(&leaf.id)
            })
            .collect::<Vec<_>>();
        let missing_operator_leaves = missing_operator_leaves_map
            .values()
            .filter(|leaf_id| !ignored_leaves_map.contains_key(&leaf_id.id))
            .cloned()
            .collect::<Vec<_>>();
        // A refresh writes no chains, so an already-stored one is left alone
        // rather than rewritten every minute. Collecting the chains of anything
        // newly reported is what the notification below sets off.
        let (renewable, exiting) = partition_renewable(new_leaves);
        let RenewalOutcome {
            pedigrees,
            any_renewal_landed,
        } = self.check_renew_nodes(bare_pedigrees(renewable)).await?;
        let mut renewed_leaves: Vec<TreeNode> = pedigrees.iter().map(|p| p.leaf.clone()).collect();
        renewed_leaves.extend(exiting);
        self.state
            .set_leaves(
                &renewed_leaves,
                &missing_operator_leaves,
                refresh_started_at,
            )
            .await?;
        self.store_renewed_chains(&pedigrees, any_renewal_landed)
            .await;
        // Which of the reported leaves the store already held is the store's to
        // know, so anything reported at all is announced.
        self.notify_leaves_added(&renewed_leaves);
        Ok(())
    }

    async fn get_available_balance(&self) -> Result<u64, TreeServiceError> {
        self.state.get_available_balance().await
    }

    async fn leaves_to_send(
        &self,
        leaves: Vec<TreeNode>,
    ) -> Result<Vec<LeafKeyTweak>, TreeServiceError> {
        let owned = self
            .retain_owned(&leaves.iter().collect::<Vec<_>>())
            .await?;
        if let Some(leaf) = leaves.iter().find(|leaf| !owned.contains(&leaf.id)) {
            return Err(TreeServiceError::Generic(format!(
                "leaf {} is not held under the key derived from its node id",
                leaf.id
            )));
        }
        Ok(with_node_id_keys(leaves))
    }
}

impl SynchronousTreeService {
    /// The ids of `leaves` this wallet can prove it owns: our signing share plus
    /// the operators' must come to the leaf's verifying key.
    async fn retain_owned(
        &self,
        leaves: &[&TreeNode],
    ) -> Result<HashSet<TreeNodeId>, TreeServiceError> {
        let signer = &self.spark_signer;
        let our_pubkeys: Vec<PublicKey> = futures::future::try_join_all(
            leaves
                .iter()
                .map(|leaf| async move { signer.get_public_key_for_leaf(&leaf.id).await }),
        )
        .await?;

        let mut owned = HashSet::with_capacity(leaves.len());
        for (leaf, our_node_pubkey) in leaves.iter().zip(our_pubkeys) {
            let combined = our_node_pubkey
                .combine(&leaf.signing_keyshare.public_key)
                .map_err(|_| {
                    TreeServiceError::Generic("Failed to combine public keys".to_string())
                })?;
            if combined == leaf.verifying_public_key {
                owned.insert(leaf.id.clone());
            } else {
                warn!(
                    "Leaf {}'s verifying public key does not match the expected value",
                    leaf.id
                );
            }
        }
        Ok(owned)
    }

    /// The service renews and swaps only leaves it has checked are held under the
    /// key derived from their node id, the key it signs with, and
    /// `refresh_leaves` drops any other leaf.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        identity_pubkey: PublicKey,
        network: Network,
        operator_pool: Arc<OperatorPool>,
        state: Arc<dyn TreeStore>,
        timelock_manager: Arc<TimelockManager>,
        spark_signer: Arc<dyn SparkSigner>,
        // Absent for an owner with no service provider to swap with, which is
        // what a service provider itself is. Swapping is then refused; nothing
        // else on the service depends on it.
        swap_service: Option<Arc<Swap>>,
        exit_state_changed: Option<tokio::sync::watch::Sender<()>>,
    ) -> Self {
        SynchronousTreeService {
            identity_pubkey,
            network,
            operator_pool,
            state,
            timelock_manager,
            spark_signer,
            swap_service,
            leftover_swaps: tokio::sync::Mutex::new(None),
            leaves_added: broadcast::channel(LEAVES_ADDED_CAPACITY).0,
            exit_state_changed,
            #[cfg(test)]
            renew_stub: None,
        }
    }

    /// Completes the swaps behind the swap reservations found at the first refresh,
    /// once the service provider took their leaves. A failure is logged and retried
    /// at the next refresh, for as long as the reservation is stored. A later
    /// reservation belongs to a live swap and is never looked at.
    async fn check_leftover_swaps(&self) {
        let Some(swap) = &self.swap_service else {
            return;
        };
        // Held for the whole pass, so an overlapping refresh skips the check.
        let Ok(mut leftover_swaps) = self.leftover_swaps.try_lock() else {
            return;
        };
        if leftover_swaps.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        let reservation_ids = match self.state.swap_reservation_ids().await {
            Ok(ids) => ids,
            Err(e) => {
                warn!("Could not read the swap reservations: {e:?}");
                return;
            }
        };
        let swaps = match leftover_swaps.as_mut() {
            Some(swaps) => {
                swaps.retain(|(id, _)| reservation_ids.contains(id));
                swaps
            }
            None => leftover_swaps.insert(swap_transfer_ids(reservation_ids)),
        };
        if swaps.is_empty() {
            return;
        }

        let transfer_ids: Vec<TransferId> = swaps.iter().map(|(_, id)| id.clone()).collect();
        let statuses = match swap.swap_transfer_statuses(&transfer_ids).await {
            Ok(statuses) => statuses,
            Err(e) => {
                warn!("Could not look up the transfers of the leftover swaps: {e:?}");
                return;
            }
        };

        let mut unresolved = Vec::new();
        for (reservation_id, transfer_id) in swaps.iter() {
            let resolved = match leftover_swap_action(statuses.get(transfer_id).copied()) {
                LeftoverSwapAction::Leave => true,
                LeftoverSwapAction::LookAgain => false,
                LeftoverSwapAction::Complete => self
                    .complete_leftover_swap(swap, reservation_id, transfer_id)
                    .await
                    .inspect_err(|e| {
                        warn!("Could not complete leftover swap {reservation_id}: {e:?}");
                    })
                    .is_ok(),
            };
            if !resolved {
                unresolved.push((reservation_id.clone(), transfer_id.clone()));
            }
        }
        *swaps = unresolved;
    }

    async fn complete_leftover_swap(
        &self,
        swap: &Swap,
        reservation_id: &LeavesReservationId,
        transfer_id: &TransferId,
    ) -> Result<(), TreeServiceError> {
        let leaves = swap.complete_swap(transfer_id).await?;
        self.store_leftover_swap_output(reservation_id, &leaves)
            .await
    }

    /// Stores the leaves claimed for a leftover swap in place of the reserved ones.
    /// Without leaves, or once the reservation is gone, nothing is stored.
    async fn store_leftover_swap_output(
        &self,
        reservation_id: &LeavesReservationId,
        leaves: &[TreeNode],
    ) -> Result<(), TreeServiceError> {
        if leaves.is_empty() {
            info!("Leftover swap {reservation_id} has no leaves to store, keeping its reservation");
            return Ok(());
        }
        let reservation_ids = self.state.swap_reservation_ids().await?;
        if !reservation_ids.contains(reservation_id) {
            info!("Leftover swap {reservation_id} is no longer reserved, storing nothing");
            return Ok(());
        }
        self.finalize_reservation(reservation_id.clone(), Some(leaves))
            .await?;
        info!(
            "Completed leftover swap {reservation_id} with {} new leaves",
            leaves.len()
        );
        Ok(())
    }

    /// Publishes an exit state change. Raised by the write that changed it, once
    /// the write has landed: a listener told any earlier would export the very
    /// state the write is replacing.
    fn signal_exit_state_changed(&self) {
        if let Some(sender) = &self.exit_state_changed {
            let _ = sender.send(());
        }
    }

    /// Announces leaves reaching the pool, so their chains get collected. Errors
    /// when nobody is listening, which is the usual case and not a failure.
    fn notify_leaves_added(&self, leaves: &[TreeNode]) {
        if leaves.is_empty() {
            return;
        }
        let _ = self.leaves_added.send(());
    }

    /// Checks if the reservation already matches the target amounts without needing a swap.
    #[expect(clippy::unused_self)]
    fn reservation_matches_target(
        &self,
        reservation: &LeavesReservation,
        target_amounts: Option<&TargetAmounts>,
    ) -> bool {
        let total_amount_sats = target_amounts.map_or(0, super::TargetAmounts::total_sats);
        (total_amount_sats == 0 || reservation.sum() == total_amount_sats)
            && select_helper::select_leaves_by_target_amounts(&reservation.leaves, target_amounts)
                .is_ok()
    }

    /// Waits for pending balance to become available.
    async fn wait_for_pending_balance(
        &self,
        balance_rx: &mut tokio::sync::watch::Receiver<()>,
        wait_start: &platform_utils::time::Instant,
        wait_count: &mut u32,
        max_wait: Duration,
        available: u64,
        pending: u64,
    ) -> Result<(), TreeServiceError> {
        *wait_count = wait_count.saturating_add(1);
        let elapsed = wait_start.elapsed();

        if elapsed > max_wait {
            warn!(
                "Timeout waiting for pending balance after {:?} ({} attempts): available={available}, pending={pending}",
                elapsed, wait_count
            );
            return Err(TreeServiceError::Generic(format!(
                "Timeout waiting for pending balance after {elapsed:?}"
            )));
        }

        trace!(
            "Waiting for pending balance (attempt {}, elapsed {:?}): available={available}, pending={pending}",
            wait_count, elapsed
        );

        let wait_timeout = Duration::from_secs(5);
        match tokio::time::timeout(wait_timeout, balance_rx.changed()).await {
            Ok(Ok(())) => {
                trace!("Balance change notification received, retrying");
            }
            Ok(Err(_)) => {
                return Err(TreeServiceError::Generic("Store closed".into()));
            }
            Err(_) => {
                trace!("Wait timeout after {:?}, retrying anyway", wait_timeout);
            }
        }
        Ok(())
    }

    /// Settles a reservation whose leaves a swap consumed, keeping the swap's output
    /// and the chains a renewal rebuilt for it.
    async fn finalize_swapped(
        &self,
        id: &LeavesReservationId,
        new_leaves: &[LeafPedigree],
        any_renewal_landed: bool,
    ) {
        let nodes: Vec<TreeNode> = new_leaves.iter().map(|p| p.leaf.clone()).collect();
        match self.state.finalize_reservation(id, Some(&nodes)).await {
            Ok(()) => {
                self.store_renewed_chains(new_leaves, any_renewal_landed)
                    .await;
                self.notify_leaves_added(&nodes);
            }
            Err(e) => error!("Failed to finalize reservation {id} after a swap: {e:?}"),
        }
    }

    /// Performs a swap and updates the reservation with the new leaves.
    async fn perform_swap_and_update_reservation(
        &self,
        reservation: LeavesReservation,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeavesReservation, TreeServiceError> {
        trace!("Swapping leaves to match target amount");

        let swap_result = self
            .swap_leaves_internal(&reservation.leaves, target_amounts)
            .await;

        let claimed_nodes = match swap_result {
            Ok(claimed_nodes) => claimed_nodes,
            Err(e) => {
                let reserved_leaf_ids: Vec<String> = reservation
                    .leaves
                    .iter()
                    .map(|l| l.id.to_string())
                    .collect();
                warn!(
                    "leaf_lifecycle swap_failed_in_select: reservation={} leaf_ids={:?} error={:?}",
                    reservation.id, reserved_leaf_ids, e
                );
                if let Err(cancel_err) = self.cancel_reservation(reservation).await {
                    error!("Failed to cancel reservation after swap error: {cancel_err:?}");
                }
                return Err(e);
            }
        };

        trace!(
            "Swapped leaves to match target amount, got {} new leaves",
            claimed_nodes.len()
        );

        // The swap outputs go on without their chains: resolving them here would
        // spend a round trip on leaves this operation is about to send back out.
        // Renewal fetches the one parent it needs for an expiring timelock.
        let outcome = match self
            .check_renew_nodes(bare_pedigrees(claimed_nodes.clone()))
            .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                error!("Failed to renew the swapped leaves: {e:?}, finalizing");
                self.finalize_swapped(&reservation.id, &bare_pedigrees(claimed_nodes), false)
                    .await;
                return Err(e);
            }
        };
        self.reserve_swap_output(&reservation.id, target_amounts, outcome)
            .await
    }

    /// Moves a reservation whose leaves a swap consumed onto the swap's output:
    /// the leaves matching `target_amounts` are reserved and the rest become
    /// available. When no selection fits, the reservation is settled instead and
    /// every output becomes available.
    async fn reserve_swap_output(
        &self,
        reservation_id: &LeavesReservationId,
        target_amounts: Option<&TargetAmounts>,
        outcome: RenewalOutcome,
    ) -> Result<LeavesReservation, TreeServiceError> {
        let RenewalOutcome {
            pedigrees: new_leaves,
            any_renewal_landed,
        } = outcome;

        // Select the exact leaves that match the target amounts
        let new_leaf_nodes: Vec<TreeNode> = new_leaves.iter().map(|p| p.leaf.clone()).collect();
        let target_leaves =
            match select_helper::select_leaves_by_target_amounts(&new_leaf_nodes, target_amounts) {
                Ok(target_leaves) => target_leaves,
                Err(e) => {
                    error!("No selection from the swapped leaves: {e:?}, finalizing");
                    self.finalize_swapped(reservation_id, &new_leaves, any_renewal_landed)
                        .await;
                    return Err(e);
                }
            };
        let reserved_leaves = [
            target_leaves.amount_leaves,
            target_leaves.fee_leaves.unwrap_or_default(),
        ]
        .concat();

        let reserved_ids: HashSet<_> = reserved_leaves.iter().map(|l| l.id.clone()).collect();
        let (reserved_pedigrees, change_pedigrees): (Vec<LeafPedigree>, Vec<LeafPedigree>) =
            new_leaves
                .into_iter()
                .partition(|p| reserved_ids.contains(&p.leaf.id));

        let reserved_nodes: Vec<TreeNode> =
            reserved_pedigrees.iter().map(|p| p.leaf.clone()).collect();
        let change_nodes: Vec<TreeNode> = change_pedigrees.iter().map(|p| p.leaf.clone()).collect();

        // Update the existing reservation with the selected leaves.
        // Change leaves are added to the pool atomically, preventing
        // race conditions where another request could grab them.
        let update_result = self
            .state
            .update_reservation(reservation_id, &reserved_nodes, &change_nodes)
            .await;

        match update_result {
            Ok(final_reservation) => {
                trace!(
                    "Selected leaves got reservation after swap: {:?} ({})",
                    final_reservation.id,
                    final_reservation.sum()
                );
                // The swap outputs are in the pool now, so a chain a renewal
                // rebuilt for one of them can be stored against it.
                let renewed: Vec<LeafPedigree> = reserved_pedigrees
                    .into_iter()
                    .chain(change_pedigrees)
                    .collect();
                self.store_renewed_chains(&renewed, any_renewal_landed)
                    .await;
                self.notify_leaves_added(&change_nodes);
                Ok(final_reservation)
            }
            Err(e) => {
                // Update failed - finalize the reservation to release the permit.
                // We use finalize (not cancel) because the OLD leaves were
                // consumed by the swap and no longer exist.
                // Preserve the new swap output in the pool.
                error!("Failed to update reservation after swap: {e:?}, finalizing");
                let new_leaves: Vec<LeafPedigree> = reserved_pedigrees
                    .into_iter()
                    .chain(change_pedigrees)
                    .collect();
                self.finalize_swapped(reservation_id, &new_leaves, any_renewal_landed)
                    .await;
                Err(e)
            }
        }
    }

    /// The leaves to return to the pool. When the coordinator cannot be asked,
    /// those the store still holds as reserved, unchanged, go back.
    async fn verify_leaves_against_coordinator(
        &self,
        reservation: &LeavesReservation,
    ) -> Vec<TreeNode> {
        const MAX_ATTEMPTS: u32 = 3;
        const BASE_DELAY_MS: u64 = 100;
        const MAX_DELAY_MS: u64 = 1000;

        if reservation.leaves.is_empty() {
            return Vec::new();
        }

        let node_ids: Vec<String> = reservation
            .leaves
            .iter()
            .map(|l| l.id.to_string())
            .collect();
        let coordinator_client = self.operator_pool.get_coordinator().client.clone();

        let mut last_err: Option<TreeServiceError> = None;
        for attempt in 1..=MAX_ATTEMPTS {
            let source = Source::NodeIds(TreeNodeIds {
                node_ids: node_ids.clone(),
            });
            match self
                .query_nodes(&coordinator_client, false, Some(source), vec![])
                .await
            {
                Ok(nodes) => {
                    let ClassifiedCancelledLeaves {
                        mut keep,
                        changed,
                        mut dropped,
                    } = classify_cancelled_leaves(
                        &reservation.leaves,
                        nodes,
                        &self.identity_pubkey,
                    );
                    if !changed.is_empty() {
                        let (confirmed, unconfirmed) =
                            self.confirm_leaves_with_operators(changed).await;
                        keep.extend(confirmed);
                        dropped.extend(unconfirmed);
                    }
                    if dropped.is_empty() {
                        debug!(
                            "leaf_lifecycle cancel_verified_available: reservation={} kept={}",
                            reservation.id,
                            keep.len()
                        );
                    } else {
                        warn!(
                            "leaf_lifecycle cancel_verify_dropped: reservation={} kept={} dropped={:?}",
                            reservation.id,
                            keep.len(),
                            dropped
                        );
                    }
                    return keep;
                }
                Err(e) => {
                    warn!(
                        "leaf_lifecycle cancel_verify_query_attempt: reservation={} attempt={}/{} error={:?}",
                        reservation.id, attempt, MAX_ATTEMPTS, e
                    );
                    last_err = Some(e);
                    if attempt < MAX_ATTEMPTS {
                        let delay_ms = backoff_delay_ms(BASE_DELAY_MS, attempt, MAX_DELAY_MS);
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                }
            }
        }

        let keep = self.current_reserved_copies(reservation).await;
        let kept_ids: HashSet<&TreeNodeId> = keep.iter().map(|leaf| &leaf.id).collect();
        let dropped: Vec<&TreeNodeId> = reservation
            .leaves
            .iter()
            .map(|leaf| &leaf.id)
            .filter(|id| !kept_ids.contains(id))
            .collect();
        warn!(
            "leaf_lifecycle cancel_verify_kept_stored: reservation={} reason=query_failed kept={} dropped={:?} error={:?}",
            reservation.id,
            keep.len(),
            dropped,
            last_err
        );
        keep
    }

    /// The reservation's own copy can be out of date: a refresh rewrites a
    /// reserved leaf, and a swap or a stale release takes it out of reservation.
    /// A leaf the store no longer holds as reserved, or holds differently, is
    /// left out: the reservation's copy could revive a spent leaf, and the
    /// store's could be one only the coordinator reported.
    async fn current_reserved_copies(&self, reservation: &LeavesReservation) -> Vec<TreeNode> {
        let leaves = match self.state.get_leaves().await {
            Ok(leaves) => leaves,
            Err(e) => {
                warn!(
                    "leaf_lifecycle cancel_read_reserved_failed: reservation={} error={e:?}",
                    reservation.id
                );
                return Vec::new();
            }
        };
        let mut stored: HashMap<TreeNodeId, TreeNode> = leaves
            .reserved_for_payment
            .into_iter()
            .chain(leaves.reserved_for_swap)
            .map(|leaf| (leaf.id.clone(), leaf))
            .collect();
        reservation
            .leaves
            .iter()
            .filter_map(|own| {
                stored
                    .remove(&own.id)
                    .filter(|now| !leaf_copies_disagree(now, own))
            })
            .collect()
    }

    /// The changed leaves every other operator confirms, and the ids dropped.
    /// A failed query drops them all, leaving them to the next refresh.
    async fn confirm_leaves_with_operators(
        &self,
        changed: Vec<TreeNode>,
    ) -> (Vec<TreeNode>, Vec<(TreeNodeId, String)>) {
        let source = Source::NodeIds(TreeNodeIds {
            node_ids: changed.iter().map(|l| l.id.to_string()).collect(),
        });
        let clients: Vec<SparkRpcClient> = self
            .operator_pool
            .get_non_coordinator_operators()
            .map(|op| op.client.clone())
            .collect();
        let replies = join_all(
            clients
                .iter()
                .map(|client| self.query_nodes(client, false, Some(source.clone()), vec![])),
        )
        .await;
        match replies.into_iter().collect::<Result<Vec<_>, _>>() {
            Ok(operator_nodes) => confirm_changed_leaves(changed, &operator_nodes),
            Err(e) => {
                warn!("leaf_lifecycle cancel_confirm_query_failed: error={e:?}");
                let dropped = changed
                    .into_iter()
                    .map(|leaf| (leaf.id, "operator_query_failed".to_string()))
                    .collect();
                (Vec::new(), dropped)
            }
        }
    }

    async fn query_nodes_inner(
        &self,
        client: &SparkRpcClient,
        include_parents: bool,
        source: Option<Source>,
        statuses: Vec<i32>,
        paging: PagingFilter,
    ) -> Result<PagingResult<TreeNode>, TreeServiceError> {
        let nodes = client
            .query_nodes(query_nodes_request(
                &self.identity_pubkey,
                source,
                include_parents,
                self.network,
                &paging,
                statuses,
            ))
            .await?;
        let items: Vec<TreeNode> = nodes
            .nodes
            .into_values()
            .map(TreeNode::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                TreeServiceError::Generic(format!("Failed to deserialize leaves: {e:?}"))
            })?;

        Ok(PagingResult {
            items,
            next: paging.next_from_offset(nodes.offset),
        })
    }

    async fn query_nodes(
        &self,
        client: &SparkRpcClient,
        include_parents: bool,
        source: Option<Source>,
        statuses: Vec<i32>,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        let nodes = pager(
            |f| {
                self.query_nodes_inner(client, include_parents, source.clone(), statuses.clone(), f)
            },
            PagingFilter::default(),
        )
        .await?;
        Ok(nodes.items)
    }

    async fn check_renew_nodes(
        &self,
        pedigrees: Vec<LeafPedigree>,
    ) -> Result<RenewalOutcome, TreeServiceError> {
        // One such leaf would otherwise fail the whole pass on its refund sequence.
        let pedigrees: Vec<LeafPedigree> = pedigrees
            .into_iter()
            .filter(|p| well_formed(&p.leaf, "a renewal pass"))
            .collect();
        let before = refund_sequences(&pedigrees);
        // A due leaf held under any key but the one derived from its node id is
        // left as it is: that is the key a renewal here signs with.
        let mut due = Vec::new();
        for pedigree in &pedigrees {
            if pedigree.leaf.needs_renewal()? {
                due.push(&pedigree.leaf);
            }
        }
        let owned = self.retain_owned(&due).await?;
        let due: HashSet<TreeNodeId> = due.iter().map(|leaf| leaf.id.clone()).collect();
        let (renewable, left_alone): (Vec<_>, Vec<_>) = pedigrees
            .into_iter()
            .partition(|p| !due.contains(&p.leaf.id) || owned.contains(&p.leaf.id));
        let candidates: Vec<RenewalCandidate> = renewable
            .into_iter()
            .map(|pedigree| RenewalCandidate {
                signing_key: LeafSigningKey {
                    derived_from: pedigree.leaf.id.clone(),
                },
                pedigree,
            })
            .collect();
        #[cfg(test)]
        if let Some(renew) = &self.renew_stub {
            let mut pedigrees = renew(candidates);
            pedigrees.extend(left_alone);
            return Ok(RenewalOutcome {
                any_renewal_landed: any_renewal_landed(&before, &pedigrees),
                pedigrees,
            });
        }
        let mut pedigrees = self
            .timelock_manager
            .check_renew_nodes(candidates)
            .await
            .map_err(|e| TreeServiceError::Generic(format!("Failed to check time lock: {e:?}")))?;
        pedigrees.extend(left_alone);
        Ok(RenewalOutcome {
            any_renewal_landed: any_renewal_landed(&before, &pedigrees),
            pedigrees,
        })
    }

    /// Stores the chains a renewal rebuilt and publishes the exit state change,
    /// so every renewal path announces itself by calling this rather than by
    /// remembering to. Renewal reparents the leaf, so its stored chain no longer
    /// starts at its parent and has to be replaced; every other chain is written
    /// by the exit chain resolver. Call after the leaves are in the pool: a chain
    /// is only kept for a leaf the store holds.
    ///
    /// Takes what the pass actually renewed rather than what it was owed: a
    /// renewal the operators refuse leaves the leaf as it was and is retried on
    /// the next pass, so announcing one would announce again on every refresh
    /// until it lands.
    ///
    /// Best-effort, and deliberately not fallible to the caller: the leaves are
    /// already committed by then, so failing here would report a completed
    /// operation as failed. A chain left unwritten is reported by
    /// `leaves_missing_exit_chains` and re-resolved in the background.
    async fn store_renewed_chains(&self, pedigrees: &[LeafPedigree], any_renewal_landed: bool) {
        // A pass that renewed nothing hands back the leaves as they arrived, so
        // the chains here are the stored ones read back. Rewriting them, and
        // announcing them, would say an exit state changed that did not.
        if !any_renewal_landed {
            return;
        }
        // A renewal that resolved no ancestors rebuilds a chain of just the new
        // split node, which stops short of a root. Storing it would leave the
        // leaf reading as complete and never fetched again.
        let renewed: Vec<LeafPedigree> = pedigrees
            .iter()
            .filter(|p| !p.ancestors.is_empty() && chain_reaches_root(&p.leaf, &p.ancestors))
            .cloned()
            .collect();
        if !renewed.is_empty()
            && let Err(e) = self.state.store_ancestors(&renewed).await
        {
            warn!("Failed to store renewed exit chains: {e:?}");
        }
        // Announced even with nothing written: the ordinary renewal leaves a leaf
        // where it is and re-signs it there, so the leaf a backup holds is stale
        // though no chain moved.
        self.signal_exit_state_changed();
    }

    async fn renew_leaves_timelocks(
        &self,
        leaves: Vec<TreeNode>,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        if !any_needs_renewal(&leaves)? {
            return Ok(leaves);
        }

        let leaf_ids: Vec<TreeNodeId> = leaves.iter().map(|l| l.id.clone()).collect();
        let reservation = self
            .state
            .try_reserve_leaves_by_ids(&leaf_ids, ReservationPurpose::Payment)
            .await?;
        let reservation = self.renew_reservation_timelocks(reservation).await?;
        let renewed = reservation.leaves.clone();
        self.cancel_reservation(reservation).await?;
        Ok(renewed)
    }

    /// Renew timelocks for reserved leaves. On a renewal failure the reservation is
    /// cancelled so its leaves return to the pool.
    async fn renew_reservation_timelocks(
        &self,
        reservation: LeavesReservation,
    ) -> Result<LeavesReservation, TreeServiceError> {
        // Renewal reparents and re-signs a leaf. When no reserved leaf has an
        // expiring refund timelock there is nothing to renew, so skip the storage
        // read and rewrite that would otherwise run on every send.
        if !any_needs_renewal(&reservation.leaves)? {
            return Ok(reservation);
        }

        let id = reservation.id.clone();
        let cancel_input = reservation.clone();

        // The reserved leaves' chains are already in local storage (gc keeps a
        // reservation's ancestors), so read them there rather than fetching.
        let leaf_ids: Vec<TreeNodeId> = reservation.leaves.iter().map(|l| l.id.clone()).collect();
        let pedigrees = self.state.get_exit_chains(&leaf_ids).await?;

        let RenewalOutcome {
            pedigrees,
            any_renewal_landed,
        } = match self.check_renew_nodes(pedigrees).await {
            Ok(checked) => checked,
            Err(e) => {
                if let Err(err) = self.cancel_reservation(cancel_input).await {
                    error!("Failed to cancel reservation: {err:?}");
                }
                return Err(e);
            }
        };

        // Persist so a later cancel or finalize returns the (possibly renewed) leaves
        // from local state.
        let new_leaves: Vec<TreeNode> = pedigrees.iter().map(|p| p.leaf.clone()).collect();
        self.state.add_leaves(&new_leaves).await?;
        self.store_renewed_chains(&pedigrees, any_renewal_landed)
            .await;
        // Renewal reparents rather than adds, and rebuilds the chain itself. The
        // rebuild is best-effort though, so a listener is given the chance to
        // notice one that did not make it.
        self.notify_leaves_added(&new_leaves);
        Ok(LeavesReservation::new(new_leaves, id))
    }

    /// Performs a swap operation and returns the new leaves.
    ///
    /// Note: This method does NOT add the new leaves to the store. The caller
    /// is responsible for adding them (e.g., via `update_reservation`
    /// which adds and reserves atomically to avoid race conditions).
    async fn swap_leaves_internal(
        &self,
        leaves: &[TreeNode],
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        if leaves.is_empty() {
            return Err(TreeServiceError::Generic("no leaves to swap".to_string()));
        }

        let target_amounts = target_amounts.map(|ta| match ta {
            TargetAmounts::AmountAndFee {
                amount_sats,
                fee_sats,
            } => {
                let mut amounts = vec![*amount_sats];
                if let Some(fee_sats) = fee_sats {
                    amounts.push(*fee_sats);
                }
                amounts
            }
            TargetAmounts::ExactDenominations { denominations } => denominations.clone(),
        });
        self.swap_service
            .as_ref()
            .ok_or_else(|| {
                TreeServiceError::Generic(
                    "leaves cannot be swapped without a service provider to swap with".to_string(),
                )
            })?
            .swap_leaves(&self.leaves_to_send(leaves.to_vec()).await?, target_amounts)
            .await
            .map_err(Into::into)
    }
}

/// Each leaf's refund timelock, keyed by id. Cheap enough to hold for a whole
/// refresh: a sequence per leaf rather than a second copy of the leaf set.
/// A leaf carrying no refund tx maps to `None` on both sides of the pass, which
/// reads as unchanged.
fn refund_sequences(pedigrees: &[LeafPedigree]) -> HashMap<TreeNodeId, Option<bitcoin::Sequence>> {
    pedigrees
        .iter()
        .map(|p| (p.leaf.id.clone(), p.leaf.refund_sequence().ok()))
        .collect()
}

/// Whether a renewal pass rebuilt any leaf's refund transaction, by comparing the
/// timelocks it handed back with the ones it was given. A renewal always moves
/// that timelock, so a leaf that comes back on the one it arrived with was not
/// renewed, whether or not it was due: the operators refuse one from time to
/// time, and the leaf is retried on the next pass. Deciding from what was due
/// instead would announce a change on every pass until the retry succeeds.
fn any_renewal_landed(
    before: &HashMap<TreeNodeId, Option<bitcoin::Sequence>>,
    after: &[LeafPedigree],
) -> bool {
    after.iter().any(|p| {
        before
            .get(&p.leaf.id)
            .is_none_or(|seq| *seq != p.leaf.refund_sequence().ok())
    })
}

/// Whether any leaf is due a renewal, using the same predicate
/// `TimelockManager::check_renew_nodes` partitions on.
fn any_needs_renewal<'a>(
    leaves: impl IntoIterator<Item = &'a TreeNode>,
) -> Result<bool, TreeServiceError> {
    for leaf in leaves {
        if leaf.needs_renewal()? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Leaves as chainless pedigrees, the input shape renewal takes: it fills in the
/// chain only for a leaf it reparents.
fn bare_pedigrees(leaves: Vec<TreeNode>) -> Vec<LeafPedigree> {
    leaves
        .into_iter()
        .map(|leaf| LeafPedigree {
            leaf,
            ancestors: Vec::new(),
        })
        .collect()
}

/// Whether a leaf we still hold can be reported in `status`. A leaf of ours in
/// `TransferLocked` is one we are sending, so re-reading it would undo the send.
fn is_held_leaf_status(status: ProtoTreeNodeStatus) -> bool {
    match status {
        ProtoTreeNodeStatus::Available
        | ProtoTreeNodeStatus::OnChain
        | ProtoTreeNodeStatus::Exited
        | ProtoTreeNodeStatus::ParentExited
        | ProtoTreeNodeStatus::RenewLocked
        | ProtoTreeNodeStatus::WatchtowerExited
        | ProtoTreeNodeStatus::WatchtowerExitRecovered
        | ProtoTreeNodeStatus::Returned => true,
        ProtoTreeNodeStatus::Creating
        | ProtoTreeNodeStatus::FrozenByIssuer
        | ProtoTreeNodeStatus::TransferLocked
        | ProtoTreeNodeStatus::SplitLocked
        | ProtoTreeNodeStatus::Splitted
        | ProtoTreeNodeStatus::Aggregated
        | ProtoTreeNodeStatus::AggregateLock
        | ProtoTreeNodeStatus::Unavailable
        | ProtoTreeNodeStatus::Consolidated => false,
    }
}

/// The statuses a leaf we still hold can be reported in. Scans every proto value
/// up to `u8::MAX`, well past the highest, so a status added with a gap is still seen.
fn held_leaf_statuses() -> Vec<i32> {
    (0..=i32::from(u8::MAX))
        .filter_map(|value| ProtoTreeNodeStatus::try_from(value).ok())
        .filter(|status| is_held_leaf_status(*status))
        .map(|status| status as i32)
        .collect()
}

fn query_nodes_request(
    identity_pubkey: &PublicKey,
    source: Option<Source>,
    include_parents: bool,
    network: Network,
    paging: &PagingFilter,
    statuses: Vec<i32>,
) -> QueryNodesRequest {
    let source = source.unwrap_or(Source::OwnerIdentityPubkey(
        identity_pubkey.serialize().to_vec(),
    ));
    QueryNodesRequest {
        include_parents,
        limit: paging.limit_i64(),
        offset: paging.offset_i64(),
        network: network.to_proto_network().into(),
        source: Some(source),
        statuses,
    }
}

/// A cancelled reservation's leaves, sorted by the coordinator's copies.
struct ClassifiedCancelledLeaves {
    /// Stored copies of the leaves the coordinator reports unchanged.
    keep: Vec<TreeNode>,
    /// Coordinator copies that differ from the stored one. The coordinator alone
    /// could misreport a leaf's value or transactions, so one of these goes
    /// back to the pool only once every other operator reports it too.
    changed: Vec<TreeNode>,
    dropped: Vec<(TreeNodeId, String)>,
}

fn classify_cancelled_leaves(
    reserved: &[TreeNode],
    coordinator_nodes: Vec<TreeNode>,
    identity_pubkey: &PublicKey,
) -> ClassifiedCancelledLeaves {
    let by_id: HashMap<TreeNodeId, TreeNode> = coordinator_nodes
        .into_iter()
        .map(|n| (n.id.clone(), n))
        .collect();
    let mut classified = ClassifiedCancelledLeaves {
        keep: Vec::new(),
        changed: Vec::new(),
        dropped: Vec::new(),
    };
    for stored in reserved {
        let drop_reason = match by_id.get(&stored.id) {
            None => "missing_from_response".to_string(),
            Some(reported) if reported.owner_identity_public_key != Some(*identity_pubkey) => {
                "not_owned".to_string()
            }
            Some(reported) if reported.status != TreeNodeStatus::Available => {
                format!("status:{:?}", reported.status)
            }
            Some(reported) if !leaf_copies_disagree(reported, stored) => {
                classified.keep.push(stored.clone());
                continue;
            }
            // A new key needs the ownership check a refresh runs.
            Some(reported)
                if reported.verifying_public_key != stored.verifying_public_key
                    || reported.signing_keyshare.public_key
                        != stored.signing_keyshare.public_key =>
            {
                "keys_changed".to_string()
            }
            Some(reported) => {
                if let Some(defect) = reported.malformed_tx() {
                    defect
                } else {
                    classified.changed.push(reported.clone());
                    continue;
                }
            }
        };
        classified.dropped.push((stored.id.clone(), drop_reason));
    }
    classified
}

/// Splits changed leaves into those every other operator reports the same, and
/// the ids dropped for want of that. `operator_nodes` holds one reply per
/// operator other than the coordinator.
fn confirm_changed_leaves(
    changed: Vec<TreeNode>,
    operator_nodes: &[Vec<TreeNode>],
) -> (Vec<TreeNode>, Vec<(TreeNodeId, String)>) {
    let by_operator: Vec<HashMap<&TreeNodeId, &TreeNode>> = operator_nodes
        .iter()
        .map(|nodes| nodes.iter().map(|n| (&n.id, n)).collect())
        .collect();
    let (confirmed, unconfirmed): (Vec<TreeNode>, Vec<TreeNode>) =
        changed.into_iter().partition(|leaf| {
            by_operator.iter().all(|nodes| {
                nodes
                    .get(&leaf.id)
                    .is_some_and(|operator_leaf| !leaf_copies_disagree(leaf, operator_leaf))
            })
        });
    let dropped = unconfirmed
        .into_iter()
        .map(|leaf| (leaf.id, "unconfirmed_by_operators".to_string()))
        .collect();
    (confirmed, dropped)
}

/// Whether two copies of a leaf describe different leaves. Compares every field
/// a spend commits to: `value` is the amount the wallet pays or exits a leaf
/// for, so a copy reporting it differently is as disqualifying as a different
/// transaction.
fn leaf_copies_disagree(a: &TreeNode, b: &TreeNode) -> bool {
    a.status != b.status
        || a.value != b.value
        || a.signing_keyshare.public_key != b.signing_keyshare.public_key
        || a.node_tx != b.node_tx
        || a.refund_tx != b.refund_tx
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use bitcoin::{Transaction, absolute::LockTime, transaction::Version};
    use frost_secp256k1_tr::Identifier;
    use macros::{async_test_all, test_all};
    use uuid::Uuid;

    use super::*;
    use crate::{
        operator::{OperatorConfig, OperatorPoolConfig, rpc::DefaultConnectionManager},
        services::TransferService,
        session_store::{InMemorySessionStore, SessionStore},
        signer::{SparkSignerAdapter, create_test_signer},
        ssp::{RetryConfig, ServiceProvider, ServiceProviderConfig},
        tree::{
            InMemoryTreeStore, SigningKeyshare, TreeNode, TreeNodeId, TreeNodeStatus,
            select_helper::{find_exact_multiple_match, find_exact_single_match},
            tests::{create_test_node_with_parent, create_test_tree_node},
        },
    };

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    // Helper function to create test leaves with specific values
    fn create_test_leaves(values: &[u64]) -> Vec<TreeNode> {
        values
            .iter()
            .map(|&value| TreeNode {
                id: TreeNodeId::generate(),
                tree_id: Uuid::now_v7().to_string(),
                value,
                parent_node_id: None,
                node_tx: Transaction {
                    version: Version::non_standard(3),
                    lock_time: LockTime::ZERO,
                    input: vec![],
                    output: vec![],
                },
                refund_tx: None,
                direct_tx: None,
                direct_refund_tx: None,
                direct_from_cpfp_refund_tx: None,
                vout: 0,
                verifying_public_key: PublicKey::from_slice(&[2; 33]).unwrap(),
                owner_identity_public_key: Some(PublicKey::from_slice(&[2; 33]).unwrap()),
                signing_keyshare: SigningKeyshare {
                    owner_identifiers: Vec::new(),
                    threshold: 0,
                    public_key: PublicKey::from_slice(&[2; 33]).unwrap(),
                },
                status: TreeNodeStatus::Available,
            })
            .collect()
    }

    fn empty_leaves() -> Leaves {
        Leaves {
            available: Vec::new(),
            not_available: Vec::new(),
            available_missing_from_operators: Vec::new(),
            reserved_for_payment: Vec::new(),
            reserved_for_swap: Vec::new(),
        }
    }

    #[test_all]
    fn operators_agree_on_an_identical_leaf() {
        let leaf = create_test_leaves(&[1000]).remove(0);
        assert!(!leaf_copies_disagree(&leaf, &leaf.clone()));
    }

    #[test_all]
    fn a_value_reported_differently_by_an_operator_is_a_disagreement() {
        // A coordinator deflating or inflating a leaf's value on its own: the
        // operators that validated the leaf's transaction still hold the amount
        // it carries.
        let leaf = create_test_leaves(&[1000]).remove(0);
        let mut deflated = leaf.clone();
        deflated.value = 600;
        assert!(leaf_copies_disagree(&deflated, &leaf));
        let mut inflated = leaf.clone();
        inflated.value = 1400;
        assert!(leaf_copies_disagree(&inflated, &leaf));
    }

    #[test_all]
    fn a_different_transaction_or_status_is_a_disagreement() {
        let leaf = create_test_leaves(&[1000]).remove(0);
        let mut other_status = leaf.clone();
        other_status.status = TreeNodeStatus::TransferLocked;
        assert!(leaf_copies_disagree(&leaf, &other_status));
        let mut other_tx = leaf.clone();
        other_tx.node_tx.lock_time = LockTime::from_consensus(1);
        assert!(leaf_copies_disagree(&leaf, &other_tx));
    }

    /// How a cancel sorts the single reserved leaf `stored` when the coordinator
    /// reports `reported` for it.
    fn classify_on_cancel(
        stored: &TreeNode,
        reported: Option<TreeNode>,
    ) -> ClassifiedCancelledLeaves {
        let identity = stored.owner_identity_public_key.unwrap();
        let classified = classify_cancelled_leaves(
            std::slice::from_ref(stored),
            reported.into_iter().collect(),
            &identity,
        );
        assert_eq!(
            classified.keep.len() + classified.changed.len() + classified.dropped.len(),
            1
        );
        classified
    }

    /// `stored` as the coordinator reports it after a change to its value.
    fn revalued(stored: &TreeNode, value: u64) -> TreeNode {
        let mut leaf = stored.clone();
        leaf.value = value;
        leaf
    }

    #[test_all]
    fn a_cancel_returns_the_stored_copy_of_a_leaf_still_held_for_us() {
        let stored = leaf_with_refund_sequence("leaf", 2_000);
        let mut reported = stored.clone();
        reported.direct_tx = Some(stored.node_tx.clone());

        assert_eq!(
            classify_on_cancel(&stored, Some(reported)).keep,
            vec![stored]
        );
    }

    #[test_all]
    fn a_cancel_holds_back_a_leaf_the_coordinator_reports_changed() {
        let stored = leaf_with_refund_sequence("leaf", 2_000);
        let mut other_refund = stored.clone();
        set_refund_sequence(&mut other_refund, 1_000);
        let mut other_node_tx = stored.clone();
        other_node_tx.node_tx.lock_time = LockTime::from_consensus(1);

        for reported in [
            revalued(&stored, stored.value / 2),
            revalued(&stored, stored.value * 2),
            other_refund,
            other_node_tx,
        ] {
            assert_eq!(
                classify_on_cancel(&stored, Some(reported.clone())).changed,
                vec![reported]
            );
        }
    }

    #[test_all]
    fn a_cancel_drops_a_changed_leaf_with_new_keys_or_a_malformed_tx() {
        let stored = leaf_with_refund_sequence("leaf", 2_000);
        let other_key = PublicKey::from_slice(&[2; 33]).unwrap();
        let mut new_verifying_key = revalued(&stored, 500);
        new_verifying_key.verifying_public_key = other_key;
        let mut new_keyshare = stored.clone();
        new_keyshare.signing_keyshare.public_key = other_key;
        let mut malformed = revalued(&stored, 500);
        malformed.refund_tx.as_mut().unwrap().input.clear();

        for reported in [new_verifying_key, new_keyshare, malformed] {
            assert_eq!(classify_on_cancel(&stored, Some(reported)).dropped.len(), 1);
        }
    }

    #[test_all]
    fn a_cancel_drops_a_leaf_no_longer_ours_or_available() {
        let stored = leaf_with_refund_sequence("leaf", 2_000);
        let mut not_ours = stored.clone();
        not_ours.owner_identity_public_key = Some(PublicKey::from_slice(&[2; 33]).unwrap());
        let mut locked = stored.clone();
        locked.status = TreeNodeStatus::TransferLocked;

        for reported in [Some(not_ours), Some(locked), None] {
            assert_eq!(classify_on_cancel(&stored, reported).dropped.len(), 1);
        }
    }

    #[test_all]
    fn a_changed_leaf_every_operator_reports_goes_back_as_reported() {
        let stored = leaf_with_refund_sequence("leaf", 2_000);
        let changed = revalued(&stored, 500);
        let operators = vec![vec![changed.clone()], vec![changed.clone()]];

        let (confirmed, dropped) = confirm_changed_leaves(vec![changed.clone()], &operators);

        assert_eq!(confirmed, vec![changed]);
        assert!(dropped.is_empty());
    }

    #[test_all]
    fn a_changed_leaf_an_operator_reports_differently_or_not_at_all_is_dropped() {
        // A coordinator deflating a leaf on its own: the other operators still
        // report the value it carries. Back in the pool at the deflated value,
        // the next payment would hand over its real one.
        let stored = leaf_with_refund_sequence("leaf", 2_000);
        let deflated = revalued(&stored, stored.value / 2);

        for operators in [
            vec![vec![deflated.clone()], vec![stored.clone()]],
            vec![vec![deflated.clone()], vec![]],
        ] {
            let (confirmed, dropped) = confirm_changed_leaves(vec![deflated.clone()], &operators);
            assert!(confirmed.is_empty());
            assert_eq!(dropped.len(), 1);
        }
    }

    #[test_all]
    fn leaf_ids_unions_every_bucket() {
        let leaves = create_test_leaves(&[1_000, 2_000, 3_000]);

        let all_available = Leaves {
            available: leaves.clone(),
            ..empty_leaves()
        };
        let spread = Leaves {
            available: vec![leaves[2].clone()],
            not_available: vec![leaves[2].clone()],
            reserved_for_payment: vec![leaves[0].clone()],
            reserved_for_swap: vec![leaves[1].clone()],
            ..empty_leaves()
        };

        assert_eq!(all_available.leaf_ids().len(), 3);
        assert_eq!(all_available.leaf_ids(), spread.leaf_ids());
    }

    /// A service whose only reachable dependency is `store`, publishing exit
    /// state changes to `exit_state_changed`. Its operator and SSP endpoints are
    /// unroutable, so a test that accidentally leaves local storage fails
    /// instead of reaching a real deployment.
    async fn service_over(
        store: Arc<dyn TreeStore>,
        exit_state_changed: Option<tokio::sync::watch::Sender<()>>,
    ) -> SynchronousTreeService {
        const UNROUTABLE: &str = "http://127.0.0.1:1";

        let spark_signer: Arc<dyn SparkSigner> =
            Arc::new(SparkSignerAdapter::new(Arc::new(create_test_signer())));
        let identity_pubkey = spark_signer.get_identity_public_key().await.unwrap();
        let session_store: Arc<dyn SessionStore> = Arc::new(InMemorySessionStore::default());
        let operator_pool_config = OperatorPoolConfig::new(
            0,
            vec![OperatorConfig {
                id: 0,
                identifier: Identifier::try_from(1u16).unwrap(),
                address: UNROUTABLE.to_string(),
                ca_cert: None,
                identity_public_key: identity_pubkey,
                user_agent: None,
            }],
        )
        .unwrap();
        let operator_pool = Arc::new(
            OperatorPool::connect(
                &operator_pool_config,
                Arc::new(DefaultConnectionManager::new()),
                Arc::clone(&session_store),
                Arc::clone(&spark_signer),
                None,
            )
            .await
            .unwrap(),
        );
        let ssp_client = Arc::new(
            ServiceProvider::new(
                ServiceProviderConfig {
                    base_url: UNROUTABLE.to_string(),
                    schema_endpoint: None,
                    identity_public_key: identity_pubkey,
                    user_agent: None,
                    retry_config: RetryConfig::default(),
                },
                Arc::clone(&spark_signer),
                session_store,
                None,
            )
            .unwrap(),
        );
        let transfer_service = Arc::new(TransferService::new(
            Arc::clone(&spark_signer),
            Network::Regtest,
            1,
            Arc::clone(&operator_pool),
            None,
            false,
        ));
        let swap_service = Arc::new(Swap::new(
            Network::Regtest,
            Arc::clone(&operator_pool),
            Arc::clone(&spark_signer),
            ssp_client,
            transfer_service,
        ));
        let timelock_manager = Arc::new(TimelockManager::new(
            Arc::clone(&spark_signer),
            Network::Regtest,
            Arc::clone(&operator_pool),
            false,
        ));

        SynchronousTreeService::new(
            identity_pubkey,
            Network::Regtest,
            operator_pool,
            store,
            timelock_manager,
            spark_signer,
            Some(swap_service),
            exit_state_changed,
        )
    }

    /// Sets the refund timelock the renewal check reads to decide whether a
    /// leaf's refund is about to expire.
    fn set_refund_sequence(leaf: &mut TreeNode, sequence: u32) {
        leaf.refund_tx = Some(Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::ZERO,
            input: vec![bitcoin::TxIn {
                sequence: bitcoin::Sequence::from_consensus(sequence),
                ..Default::default()
            }],
            output: vec![bitcoin::TxOut {
                value: bitcoin::Amount::from_sat(1_000),
                script_pubkey: bitcoin::ScriptBuf::new(),
            }],
        });
    }

    /// A leaf held under the key derived from its node id, as the service's own
    /// leaves are, carrying a refund tx with `sequence`.
    async fn our_leaf_with_refund_sequence(
        service: &SynchronousTreeService,
        id: &str,
        sequence: u32,
    ) -> TreeNode {
        let mut leaf = owned_leaf(service, id, Some("root"), TreeNodeStatus::Available).await;
        set_refund_sequence(&mut leaf, sequence);
        leaf
    }

    /// A leaf carrying a refund tx with `sequence`.
    fn leaf_with_refund_sequence(id: &str, sequence: u32) -> TreeNode {
        let mut leaf = create_test_node_with_parent(id, Some("root"), TreeNodeStatus::Available);
        set_refund_sequence(&mut leaf, sequence);
        leaf
    }

    #[test_all]
    fn renewal_is_pending_only_for_an_expiring_refund_timelock() {
        let expiring = leaf_with_refund_sequence("expiring", 50);
        let fresh = leaf_with_refund_sequence("fresh", 2_000);

        assert!(any_needs_renewal(std::slice::from_ref(&expiring)).unwrap());
        assert!(!any_needs_renewal(std::slice::from_ref(&fresh)).unwrap());
        assert!(any_needs_renewal(&[fresh, expiring]).unwrap());
    }

    /// A returned leaf is unspendable until renewed, however far out its refund
    /// timelock is.
    #[test_all]
    fn renewal_is_pending_for_a_returned_leaf() {
        let mut returned = leaf_with_refund_sequence("returned", 2_000);
        returned.status = TreeNodeStatus::Returned;

        assert!(any_needs_renewal(std::slice::from_ref(&returned)).unwrap());
    }

    /// The refund timelock a renewal resets a leaf's to, far enough out that a
    /// leaf handed back by one is no longer due.
    const RENEWED_REFUND_SEQUENCE: u32 = 2_000;

    /// What the timelock manager returns for the ordinary renewal: the leaf
    /// where it was, its refund transaction rebuilt.
    fn renew_in_place(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
        candidates
            .into_iter()
            .map(|RenewalCandidate { mut pedigree, .. }| {
                set_refund_sequence(&mut pedigree.leaf, RENEWED_REFUND_SEQUENCE);
                pedigree
            })
            .collect()
    }

    /// What it returns for a renewal the operators refused: the leaf exactly as
    /// it arrived, to be tried again on the next pass.
    fn renewal_refused(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
        candidates.into_iter().map(|c| c.pedigree).collect()
    }

    /// What it returns for the renewal that injects a split node: the same
    /// rebuilt leaf, reparented onto the split node the chain now leads with.
    fn reparent_onto_split(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
        renew_in_place(candidates)
            .into_iter()
            .map(|mut pedigree| {
                let split =
                    create_test_node_with_parent("split", Some("root"), TreeNodeStatus::Splitted);
                pedigree.leaf.parent_node_id = Some(split.id.clone());
                pedigree.ancestors.insert(0, split);
                pedigree
            })
            .collect()
    }

    #[test]
    fn a_leaf_on_its_way_out_is_not_offered_for_renewal() {
        let node = |id, status| create_test_node_with_parent(id, Some("root"), status);
        let available = node("available", TreeNodeStatus::Available);
        let returned = node("returned", TreeNodeStatus::Returned);
        // Every status but Available and Returned, so one added later is held
        // out until someone decides it belongs.
        let others: Vec<TreeNode> = [
            TreeNodeStatus::OnChain,
            TreeNodeStatus::Exited,
            TreeNodeStatus::TransferLocked,
            TreeNodeStatus::SplitLocked,
            TreeNodeStatus::Splitted,
            TreeNodeStatus::RenewLocked,
            TreeNodeStatus::Investigation,
            TreeNodeStatus::Lost,
            TreeNodeStatus::Aggregated,
            TreeNodeStatus::Reimbursed,
            TreeNodeStatus::ParentExited,
            TreeNodeStatus::Consolidated,
            TreeNodeStatus::WatchtowerExited,
            TreeNodeStatus::WatchtowerExitRecovered,
            TreeNodeStatus::Unknown,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, status)| node(Box::leak(format!("other-{i}").into_boxed_str()), status))
        .collect();

        let mut all = vec![available.clone(), returned.clone()];
        all.extend(others.iter().cloned());
        let (renewable, kept) = partition_renewable(all);

        assert_eq!(
            renewable.iter().map(|l| l.id.clone()).collect::<Vec<_>>(),
            vec![available.id, returned.id],
            "only a leaf that is or becomes spendable is worth a new timelock"
        );
        assert_eq!(
            kept.len(),
            others.len(),
            "the rest are kept, just not renewed"
        );
    }

    /// The service renews each of its leaves under the key derived from the
    /// leaf's node id.
    #[async_test_all]
    async fn leaves_are_renewed_under_the_key_derived_from_their_node_id() {
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        service.renew_stub = Some(Box::new(move |candidates: Vec<RenewalCandidate>| {
            recorded.lock().unwrap().extend(
                candidates
                    .iter()
                    .map(|c| (c.pedigree.leaf.id.clone(), c.signing_key.clone())),
            );
            renewal_refused(candidates)
        }));

        service
            .insert_leaves(vec![
                our_leaf_with_refund_sequence(&service, "due", 50).await,
                leaf_with_refund_sequence("fresh", 2_000),
            ])
            .await
            .unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        for (leaf_id, key) in seen.iter() {
            assert_eq!(key.derived_from, *leaf_id);
        }
    }

    /// A due leaf held under a key other than the one derived from its node id
    /// is left as it arrived: the service never renews it under the wrong key.
    #[async_test_all]
    async fn a_due_leaf_held_under_another_key_is_left_alone() {
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let offered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&offered);
        service.renew_stub = Some(Box::new(move |candidates: Vec<RenewalCandidate>| {
            recorded
                .lock()
                .unwrap()
                .extend(candidates.iter().map(|c| c.pedigree.leaf.id.to_string()));
            renew_in_place(candidates)
        }));
        let mut elsewhere = leaf_held_elsewhere(&service, "elsewhere").await;
        set_refund_sequence(&mut elsewhere, 50);
        let ours = our_leaf_with_refund_sequence(&service, "ours", 50).await;

        let inserted = service
            .insert_leaves(vec![elsewhere.clone(), ours])
            .await
            .unwrap();

        assert_eq!(*offered.lock().unwrap(), ["ours"]);
        assert!(inserted.contains(&elsewhere));
    }

    /// What the timelock manager returns for a returned leaf the operators
    /// renewed: its refunds one interval lower and the leaf available again.
    fn decrement_returned(candidates: Vec<RenewalCandidate>) -> Vec<LeafPedigree> {
        candidates
            .into_iter()
            .map(|RenewalCandidate { mut pedigree, .. }| {
                set_refund_sequence(&mut pedigree.leaf, 1_900);
                pedigree.leaf.status = TreeNodeStatus::Available;
                pedigree
            })
            .collect()
    }

    async fn our_returned_leaf(service: &SynchronousTreeService, id: &str) -> TreeNode {
        let mut leaf = owned_leaf(service, id, Some("root"), TreeNodeStatus::Returned).await;
        set_refund_sequence(&mut leaf, 2_000);
        leaf
    }

    #[async_test_all]
    async fn a_renewed_returned_leaf_counts_towards_the_balance() {
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        service.renew_stub = Some(Box::new(decrement_returned));

        let returned = our_returned_leaf(&service, "returned").await;
        service.insert_leaves(vec![returned.clone()]).await.unwrap();

        let leaves = service.list_leaves().await.unwrap();
        assert_eq!(
            leaves.available.iter().map(|l| &l.id).collect::<Vec<_>>(),
            [&returned.id]
        );
        assert_eq!(
            service.get_available_balance().await.unwrap(),
            returned.value
        );
    }

    /// A returned leaf the operators would not renew is kept out of the balance
    /// and of selection, and offered again on the next pass: they keep
    /// reporting it returned until it is renewed.
    #[async_test_all]
    async fn a_returned_leaf_not_renewed_stays_unspendable_and_is_retried() {
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let offered = Arc::new(std::sync::Mutex::new(0));
        let recorded = Arc::clone(&offered);
        service.renew_stub = Some(Box::new(move |candidates: Vec<RenewalCandidate>| {
            *recorded.lock().unwrap() += candidates.len();
            renewal_refused(candidates)
        }));

        let returned = our_returned_leaf(&service, "returned").await;
        for pass in 1..=2 {
            service.insert_leaves(vec![returned.clone()]).await.unwrap();
            assert_eq!(*offered.lock().unwrap(), pass);
        }

        let leaves = service.list_leaves().await.unwrap();
        assert!(leaves.available.is_empty());
        assert_eq!(
            leaves
                .not_available
                .iter()
                .map(|l| &l.id)
                .collect::<Vec<_>>(),
            [&returned.id]
        );
        assert_eq!(service.get_available_balance().await.unwrap(), 0);
        assert!(matches!(
            service
                .reserve_leaves_by_ids(
                    std::slice::from_ref(&returned.id),
                    ReservationPurpose::Payment
                )
                .await,
            Err(TreeServiceError::NonReservableLeaves)
        ));
    }

    #[async_test_all]
    async fn renewing_a_leaf_signals_the_exit_state_changed() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
        service.renew_stub = Some(Box::new(reparent_onto_split));

        let expiring = our_leaf_with_refund_sequence(&service, "leaf", 50).await;
        service.insert_leaves(vec![expiring]).await.unwrap();

        assert!(rx.has_changed().unwrap());
        // The chain the renewal rebuilt is the new split node alone, which stops
        // short of a root, so it is not stored: the leaf stays one the exit chain
        // resolver will fetch a whole chain for.
        assert_eq!(stored_chain(&service, "leaf").await, ["leaf"]);
    }

    #[async_test_all]
    async fn a_due_leaf_signals_though_the_renewal_moves_it_nowhere() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
        // The ordinary renewal leaves a leaf where it is, so a signal cannot
        // wait on the tree changing shape around it.
        service.renew_stub = Some(Box::new(renew_in_place));

        let expiring = our_leaf_with_refund_sequence(&service, "leaf", 50).await;
        service.insert_leaves(vec![expiring]).await.unwrap();

        assert!(rx.has_changed().unwrap());
    }

    #[async_test_all]
    async fn a_due_leaf_the_operators_would_not_renew_stays_quiet() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
        // A refused renewal is not fatal: the leaf is kept as it arrived and
        // retried next pass. It stays due, so deciding the signal on what was due
        // would re-announce on every refresh for an exit state that never moved.
        service.renew_stub = Some(Box::new(renewal_refused));

        let expiring = our_leaf_with_refund_sequence(&service, "leaf", 50).await;
        service.insert_leaves(vec![expiring]).await.unwrap();

        assert!(!rx.has_changed().unwrap());
    }

    #[async_test_all]
    async fn a_leaf_not_due_stays_quiet_though_the_renewal_moves_it() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let mut service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;
        service.renew_stub = Some(Box::new(reparent_onto_split));

        let fresh = leaf_with_refund_sequence("leaf", 2_000);
        service.insert_leaves(vec![fresh]).await.unwrap();

        // The renewal left the leaf on the timelock it arrived with, so there is
        // nothing an export would hold differently. The rebuilt chain stops short
        // of a root either way, so it is not stored.
        assert_eq!(stored_chain(&service, "leaf").await, ["leaf"]);
        assert!(!rx.has_changed().unwrap());
    }

    #[async_test_all]
    async fn inserting_leaves_without_a_renewal_does_not_signal() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;

        let leaf = leaf_with_refund_sequence("leaf", 2_000);
        let inserted = service.insert_leaves(vec![leaf.clone()]).await.unwrap();

        assert_eq!(inserted, vec![leaf]);
        assert!(!rx.has_changed().unwrap());
    }

    /// A refund tx with no inputs is what the renewal check would read input 0 of.
    fn malformed_leaf(id: &str) -> TreeNode {
        let mut leaf = leaf_with_refund_sequence(id, 2_000);
        leaf.refund_tx.as_mut().unwrap().input.clear();
        leaf
    }

    #[async_test_all]
    async fn inserting_leaves_leaves_out_a_malformed_one() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let good = leaf_with_refund_sequence("good", 2_000);

        let inserted = service
            .insert_leaves(vec![malformed_leaf("malformed"), good.clone()])
            .await
            .unwrap();

        assert_eq!(inserted, vec![good.clone()]);
        assert_eq!(service.list_leaves().await.unwrap().available, vec![good]);
    }

    /// A reservation whose leaves a swap spent, with `outputs` as what the swap
    /// returned.
    async fn reservation_spent_by_a_swap(
        service: &SynchronousTreeService,
        outputs: &[u64],
    ) -> (LeavesReservation, RenewalOutcome) {
        let mut spent = leaf_with_refund_sequence("spent", 2_000);
        spent.value = outputs.iter().sum();
        service
            .state
            .add_leaves(std::slice::from_ref(&spent))
            .await
            .unwrap();
        let reservation = service
            .reserve_leaves_by_ids(&[spent.id], ReservationPurpose::Payment)
            .await
            .unwrap();
        let outputs = outputs
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let mut leaf = leaf_with_refund_sequence(&format!("output-{i}"), 2_000);
                leaf.value = *value;
                leaf
            })
            .collect();
        let outcome = RenewalOutcome {
            pedigrees: bare_pedigrees(outputs),
            any_renewal_landed: false,
        };
        (reservation, outcome)
    }

    #[async_test_all]
    async fn swap_output_matching_the_target_is_reserved() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let (reservation, outcome) = reservation_spent_by_a_swap(&service, &[512, 256]).await;
        let target = TargetAmounts::new_amount_and_fee(512, None);

        let reserved = service
            .reserve_swap_output(&reservation.id, Some(&target), outcome)
            .await
            .unwrap();

        assert_eq!(reserved.sum(), 512);
        let leaves = service.list_leaves().await.unwrap();
        assert_eq!(leaves.available.iter().map(|l| l.value).sum::<u64>(), 256);
    }

    #[async_test_all]
    async fn swap_output_no_selection_fits_is_released() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let mut added = service.subscribe_leaves_added();
        let (reservation, outcome) = reservation_spent_by_a_swap(&service, &[1_024, 1_024]).await;
        let target = TargetAmounts::new_amount_and_fee(600, None);

        let result = service
            .reserve_swap_output(&reservation.id, Some(&target), outcome)
            .await;

        assert!(matches!(result, Err(TreeServiceError::UnselectableAmount)));
        let leaves = service.list_leaves().await.unwrap();
        assert!(leaves.reserved_for_payment.is_empty());
        assert_eq!(
            leaves.available.iter().map(|l| l.value).collect::<Vec<_>>(),
            vec![1_024, 1_024]
        );
        assert!(added.try_recv().is_ok(), "the outputs are announced");
    }

    #[async_test_all]
    async fn finalizing_a_reservation_leaves_out_a_malformed_leaf() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let spent = leaf_with_refund_sequence("spent", 2_000);
        service
            .state
            .add_leaves(std::slice::from_ref(&spent))
            .await
            .unwrap();
        let reservation = service
            .reserve_leaves_by_ids(&[spent.id], ReservationPurpose::Swap)
            .await
            .unwrap();
        let change = leaf_with_refund_sequence("change", 2_000);

        service
            .finalize_reservation(
                reservation.id,
                Some(&[malformed_leaf("malformed"), change.clone()]),
            )
            .await
            .unwrap();

        assert_eq!(service.list_leaves().await.unwrap().available, vec![change]);
    }

    #[async_test_all]
    async fn restore_leaves_leaves_out_a_malformed_leaf() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let mut malformed = owned_leaf(
            &service,
            "malformed",
            Some("root"),
            TreeNodeStatus::Available,
        )
        .await;
        malformed.node_tx.output.clear();

        service
            .restore_leaves(&bare_pedigrees(vec![malformed]))
            .await
            .unwrap();

        assert!(service.list_leaves().await.unwrap().available.is_empty());
    }

    /// A leaf this wallet owns: our signing share plus the operators' comes to its
    /// verifying key, which is what the ownership check asks for.
    async fn owned_leaf(
        service: &SynchronousTreeService,
        id: &str,
        parent: Option<&str>,
        status: TreeNodeStatus,
    ) -> TreeNode {
        let mut leaf = create_test_node_with_parent(id, parent, status);
        let ours = service
            .spark_signer
            .get_public_key_for_leaf(&leaf.id)
            .await
            .unwrap();
        leaf.verifying_public_key = ours.combine(&leaf.signing_keyshare.public_key).unwrap();
        leaf
    }

    /// Import is the one path whose leaves come from outside the SDK, and a
    /// refresh will not check them later: it skips a leaf whose stored keys match
    /// the ones reported, which an unchecked import satisfies by definition.
    #[async_test_all]
    async fn restore_leaves_keeps_only_the_leaves_this_wallet_owns() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let ours = owned_leaf(&service, "ours", Some("root"), TreeNodeStatus::Available).await;
        // Somebody else's: its verifying key is not our share plus the operators'.
        let theirs =
            create_test_node_with_parent("theirs", Some("root"), TreeNodeStatus::Available);

        service
            .restore_leaves(&[
                LeafPedigree {
                    leaf: ours,
                    ancestors: vec![root.clone()],
                },
                LeafPedigree {
                    leaf: theirs,
                    ancestors: vec![root],
                },
            ])
            .await
            .unwrap();

        let stored = service.list_leaves().await.unwrap();
        let ids: Vec<String> = stored
            .available
            .iter()
            .chain(&stored.not_available)
            .map(|l| l.id.to_string())
            .collect();
        assert_eq!(ids, vec!["ours".to_string()]);
    }

    /// Root-to-leaf ids of a stored chain.
    async fn stored_chain(service: &SynchronousTreeService, leaf_id: &str) -> Vec<String> {
        let leaf_id = TreeNodeId::from_str(leaf_id).unwrap();
        let pedigrees = service
            .load_exit_chains(std::slice::from_ref(&leaf_id))
            .await
            .unwrap();
        let pedigree = pedigrees.first().expect("leaf is not stored");
        let mut ids: Vec<String> = pedigree
            .ancestors
            .iter()
            .rev()
            .map(|a| a.id.to_string())
            .collect();
        ids.push(pedigree.leaf.id.to_string());
        ids
    }

    #[async_test_all]
    async fn restore_leaves_keeps_the_given_chain_of_every_leaf() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let mid = create_test_node_with_parent("mid", Some("root"), TreeNodeStatus::Splitted);
        let leaf_a = owned_leaf(&service, "leaf-a", Some("mid"), TreeNodeStatus::Available).await;
        let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;

        service
            .restore_leaves(&[LeafPedigree {
                leaf: leaf_a,
                ancestors: vec![mid, root.clone()],
            }])
            .await
            .unwrap();
        service
            .restore_leaves(&[LeafPedigree {
                leaf: leaf_b,
                ancestors: vec![root],
            }])
            .await
            .unwrap();

        assert_eq!(
            stored_chain(&service, "leaf-a").await,
            ["root", "mid", "leaf-a"]
        );
        assert_eq!(stored_chain(&service, "leaf-b").await, ["root", "leaf-b"]);
    }

    /// The coordinator is unroutable in `service_over`, so the cancel's check
    /// fails every attempt.
    #[async_test_all]
    async fn a_cancel_the_coordinator_cannot_check_returns_every_leaf() {
        let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::new());
        let service = service_over(Arc::clone(&store), None).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let leaf_a = owned_leaf(&service, "leaf-a", Some("root"), TreeNodeStatus::Available).await;
        let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;
        let ids = [leaf_a.id.clone(), leaf_b.id.clone()];
        service
            .restore_leaves(&[
                LeafPedigree {
                    leaf: leaf_a,
                    ancestors: vec![root.clone()],
                },
                LeafPedigree {
                    leaf: leaf_b,
                    ancestors: vec![root],
                },
            ])
            .await
            .unwrap();
        let reservation = store
            .try_reserve_leaves_by_ids(&ids, ReservationPurpose::Payment)
            .await
            .unwrap();

        service.cancel_reservation(reservation).await.unwrap();

        let leaves = service.list_leaves().await.unwrap();
        let mut ids: Vec<String> = leaves.available.iter().map(|l| l.id.to_string()).collect();
        ids.sort();
        assert_eq!(ids, ["leaf-a", "leaf-b"]);
        assert_eq!(service.get_available_balance().await.unwrap(), 2_000);
        assert_eq!(stored_chain(&service, "leaf-a").await, ["root", "leaf-a"]);
    }

    #[async_test_all]
    async fn a_cancel_the_coordinator_cannot_check_leaves_out_a_leaf_a_refresh_changed() {
        let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::new());
        let service = service_over(Arc::clone(&store), None).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let leaf_a = owned_leaf(&service, "leaf-a", Some("root"), TreeNodeStatus::Available).await;
        let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;
        let ids = [leaf_a.id.clone(), leaf_b.id.clone()];
        service
            .restore_leaves(&[
                LeafPedigree {
                    leaf: leaf_a.clone(),
                    ancestors: vec![root.clone()],
                },
                LeafPedigree {
                    leaf: leaf_b.clone(),
                    ancestors: vec![root],
                },
            ])
            .await
            .unwrap();
        let reservation = store
            .try_reserve_leaves_by_ids(&ids, ReservationPurpose::Payment)
            .await
            .unwrap();

        let mut leaf_a_locked = leaf_a;
        leaf_a_locked.status = TreeNodeStatus::TransferLocked;
        let refresh_started_at = store.now().await.unwrap();
        store
            .set_leaves(&[leaf_a_locked, leaf_b], &[], refresh_started_at)
            .await
            .unwrap();

        service.cancel_reservation(reservation).await.unwrap();

        let leaves = service.list_leaves().await.unwrap();
        let available: Vec<String> = leaves.available.iter().map(|l| l.id.to_string()).collect();
        assert_eq!(available, ["leaf-b"]);
        assert!(leaves.not_available.is_empty());
        assert_eq!(service.get_available_balance().await.unwrap(), 1_000);
    }

    #[async_test_all]
    async fn a_cancel_the_coordinator_cannot_check_leaves_out_a_leaf_a_swap_spent() {
        let store: Arc<dyn TreeStore> = Arc::new(InMemoryTreeStore::new());
        let service = service_over(Arc::clone(&store), None).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let leaf_a = owned_leaf(&service, "leaf-a", Some("root"), TreeNodeStatus::Available).await;
        let leaf_b = owned_leaf(&service, "leaf-b", Some("root"), TreeNodeStatus::Available).await;
        let leaf_c = owned_leaf(&service, "leaf-c", Some("root"), TreeNodeStatus::Available).await;
        service
            .restore_leaves(&[
                LeafPedigree {
                    leaf: leaf_a.clone(),
                    ancestors: vec![root.clone()],
                },
                LeafPedigree {
                    leaf: leaf_b.clone(),
                    ancestors: vec![root.clone()],
                },
                LeafPedigree {
                    leaf: leaf_c.clone(),
                    ancestors: vec![root],
                },
            ])
            .await
            .unwrap();
        let payment = store
            .try_reserve_leaves_by_ids(&[leaf_a.id, leaf_b.id.clone()], ReservationPurpose::Payment)
            .await
            .unwrap();
        let swap = store
            .try_reserve_leaves_by_ids(&[leaf_c.id], ReservationPurpose::Swap)
            .await
            .unwrap();
        store
            .update_reservation(&swap.id, &[leaf_b], &[])
            .await
            .unwrap();
        store.finalize_reservation(&swap.id, None).await.unwrap();

        service.cancel_reservation(payment).await.unwrap();

        let leaves = service.list_leaves().await.unwrap();
        let available: Vec<String> = leaves.available.iter().map(|l| l.id.to_string()).collect();
        assert_eq!(available, ["leaf-a"]);
        assert_eq!(service.get_available_balance().await.unwrap(), 1_000);
    }

    #[async_test_all]
    async fn a_chain_reaching_the_leaf_signals_when_stored() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
        service
            .restore_leaves(&bare_pedigrees(vec![leaf.clone()]))
            .await
            .unwrap();
        // Nothing yet: the leaf went in with no chain, so it is no more exitable
        // offline than it was.
        assert!(!rx.has_changed().unwrap());

        service
            .store_exit_chains(&[LeafPedigree {
                leaf,
                ancestors: vec![root],
            }])
            .await
            .unwrap();

        assert!(rx.has_changed().unwrap());
    }

    #[async_test_all]
    async fn a_chain_replayed_from_a_backup_does_not_signal() {
        let (tx, rx) = tokio::sync::watch::channel(());
        let service = service_over(Arc::new(InMemoryTreeStore::new()), Some(tx)).await;

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
        let pedigree = LeafPedigree {
            leaf,
            ancestors: vec![root],
        };
        service
            .restore_leaves(std::slice::from_ref(&pedigree))
            .await
            .unwrap();
        service.restore_exit_chains(&[pedigree]).await.unwrap();

        assert!(!rx.has_changed().unwrap());
    }

    /// The refresh asks for the statuses a leaf we hold can be reported in, so a
    /// leaf part-way through an exit keeps coming back instead of vanishing from
    /// every operator at once. `TransferLocked` is deliberately not among them: a
    /// leaf of ours in that status is one we are sending, and re-reading it would
    /// undo the send.
    #[test_all]
    fn refresh_query_requests_held_leaf_statuses() {
        let owner = PublicKey::from_slice(&[2; 33]).unwrap();
        let req = query_nodes_request(
            &owner,
            None,
            false,
            Network::Mainnet,
            &PagingFilter::default(),
            held_leaf_statuses(),
        );
        assert_eq!(
            req.statuses,
            vec![
                ProtoTreeNodeStatus::Available as i32,
                ProtoTreeNodeStatus::OnChain as i32,
                ProtoTreeNodeStatus::Exited as i32,
                ProtoTreeNodeStatus::RenewLocked as i32,
                ProtoTreeNodeStatus::ParentExited as i32,
                ProtoTreeNodeStatus::WatchtowerExited as i32,
                ProtoTreeNodeStatus::WatchtowerExitRecovered as i32,
                ProtoTreeNodeStatus::Returned as i32,
            ]
        );
        assert!(
            !req.statuses
                .contains(&(ProtoTreeNodeStatus::TransferLocked as i32))
        );
        assert!(matches!(req.source, Some(Source::OwnerIdentityPubkey(_))));
    }

    #[test_all]
    fn node_id_query_is_not_status_filtered() {
        let owner = PublicKey::from_slice(&[2; 33]).unwrap();
        let source = Source::NodeIds(TreeNodeIds {
            node_ids: vec!["n".to_string()],
        });
        let req = query_nodes_request(
            &owner,
            Some(source),
            false,
            Network::Mainnet,
            &PagingFilter::default(),
            vec![],
        );
        assert!(req.statuses.is_empty());
        assert!(matches!(req.source, Some(Source::NodeIds(_))));
    }

    #[test_all]
    fn test_find_exact_single_match() {
        let leaves = create_test_leaves(&[8192, 4096, 2048, 1024]);

        // Should find an exact match
        let result = find_exact_single_match(&leaves, 4096);
        assert!(result.is_some());
        assert_eq!(result.unwrap().value, 4096);

        // Should not find a match
        let result = find_exact_single_match(&leaves, 7000);
        assert!(result.is_none());
    }

    #[test_all]
    fn test_find_exact_multiple_match_simple_case() {
        let leaves = create_test_leaves(&[8192, 4096, 2048, 1024]);

        // Should find 4096 + 1024 = 5120
        let result = find_exact_multiple_match(&leaves, 5120);
        assert!(result.is_some());

        let selected = result.unwrap();
        let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
        assert_eq!(total, 5120);

        // Verify we're using the correct leaves (greedy picks largest first)
        let values: Vec<u64> = selected.iter().map(|leaf| leaf.value).collect();
        assert!(values.contains(&4096));
        assert!(values.contains(&1024));
    }

    #[test_all]
    fn test_find_exact_multiple_match_complex_case() {
        let leaves = create_test_leaves(&[16384, 8192, 4096, 2048, 1024, 512]);

        // Should find a combination adding up to 12288 (8192 + 4096)
        let result = find_exact_multiple_match(&leaves, 12288);
        assert!(result.is_some());

        let selected = result.unwrap();
        let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
        assert_eq!(total, 12288);
    }

    #[test_all]
    fn test_find_exact_multiple_match_edge_cases() {
        // Empty leaves
        let leaves = Vec::<TreeNode>::new();
        assert!(find_exact_multiple_match(&leaves, 1024).is_none());

        // Zero target
        let leaves = create_test_leaves(&[1024, 512]);
        assert_eq!(find_exact_multiple_match(&leaves, 0).unwrap().len(), 0);

        // Impossible combination (greedy picks 8192, remaining=1808, can't make it)
        let leaves = create_test_leaves(&[8192, 4096, 2048]);
        assert!(find_exact_multiple_match(&leaves, 10000).is_none());

        // Target equals single leaf value
        let leaves = create_test_leaves(&[8192, 4096, 2048]);
        let result = find_exact_multiple_match(&leaves, 4096);
        assert!(result.is_some());
        let result = result.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].value, 4096);
    }

    #[test_all]
    fn test_find_exact_multiple_match_large_values() {
        // Test with larger power-of-two values to ensure our algorithm scales properly
        let leaves = create_test_leaves(&[
            134_217_728, // 2^27
            67_108_864,  // 2^26
            33_554_432,  // 2^25
            16_777_216,  // 2^24
            8_388_608,   // 2^23
        ]);

        // Should find a combination adding up to 100_663_296 (2^26 + 2^25)
        let result = find_exact_multiple_match(&leaves, 100_663_296);
        assert!(result.is_some());

        let selected = result.unwrap();
        let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
        assert_eq!(total, 100_663_296);
    }

    #[test_all]
    fn test_greedy_with_non_power_of_two_success() {
        // [3000, 2048, 1024] targeting 3072
        // Pass 1: picks 3000, remaining=72, can't find → fails
        // Pass 2: filters to [2048, 1024], picks 2048, remaining=1024, picks 1024 → success!
        let leaves = create_test_leaves(&[3000, 2048, 1024]);

        let result = find_exact_multiple_match(&leaves, 3072);
        assert!(result.is_some());

        let selected = result.unwrap();
        let total: u64 = selected.iter().map(|leaf| leaf.value).sum();
        assert_eq!(total, 3072);

        // Verify we selected the power-of-two leaves, not the odd one
        let values: Vec<u64> = selected.iter().map(|leaf| leaf.value).collect();
        assert!(values.contains(&2048));
        assert!(values.contains(&1024));
        assert!(!values.contains(&3000));
    }

    #[test_all]
    fn test_greedy_with_non_power_of_two_failure() {
        // [3000, 2048, 1024] targeting 3080
        // Pass 1: picks 3000, remaining=80, can't find → fails
        // Pass 2: filters to [2048, 1024], picks 2048, remaining=1032, can't find → returns None
        let leaves = create_test_leaves(&[3000, 2048, 1024]);

        let result = find_exact_multiple_match(&leaves, 3080);
        assert!(result.is_none());
    }

    /// A leaf held under a key other than the one derived from its node id, the
    /// key the service signs with.
    async fn leaf_held_elsewhere(service: &SynchronousTreeService, id: &str) -> TreeNode {
        let mut leaf = create_test_node_with_parent(id, Some("root"), TreeNodeStatus::Available);
        let elsewhere = service
            .spark_signer
            .get_public_key_for_leaf(&TreeNodeId::generate())
            .await
            .unwrap();
        leaf.verifying_public_key = elsewhere
            .combine(&leaf.signing_keyshare.public_key)
            .unwrap();
        set_refund_sequence(&mut leaf, 2_000);
        leaf
    }

    /// The service sends a leaf under the key derived from its node id only
    /// once it has checked the leaf is held under that key.
    #[async_test_all]
    async fn leaves_are_sent_only_under_the_key_they_are_held_under() {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let ours = owned_leaf(&service, "ours", Some("root"), TreeNodeStatus::Available).await;
        let elsewhere = leaf_held_elsewhere(&service, "elsewhere").await;

        let tweaks = service.leaves_to_send(vec![ours.clone()]).await.unwrap();
        assert_eq!(tweaks.len(), 1);
        assert_eq!(tweaks[0].node, ours);
        assert_eq!(tweaks[0].signing_key.derived_from, ours.id);

        let refused = service.leaves_to_send(vec![ours, elsewhere]).await;
        assert!(
            matches!(&refused, Err(TreeServiceError::Generic(message)) if message.contains("elsewhere")),
            "{refused:?}"
        );
    }

    /// A payment that needs a swap refuses a leaf held under another key before
    /// asking the service provider for anything.
    #[async_test_all]
    async fn a_swap_refuses_a_leaf_held_under_another_key() {
        let store = Arc::new(InMemoryTreeStore::new());
        let service = service_over(Arc::clone(&store) as Arc<dyn TreeStore>, None).await;
        let elsewhere = leaf_held_elsewhere(&service, "elsewhere").await;
        store.add_leaves(&[elsewhere]).await.unwrap();

        let result = service
            .select_leaves(
                Some(&TargetAmounts::new_amount_and_fee(600, None)),
                ReservationPurpose::Payment,
                SelectLeavesOptions::no_wait(),
            )
            .await;

        assert!(
            matches!(&result, Err(TreeServiceError::Generic(message))
                if message.contains("not held under the key derived from its node id")),
            "{result:?}"
        );
    }

    #[test_all]
    fn leftover_swap_action_by_status() {
        use TransferStatus::{
            ApplyingSenderKeyTweak, Completed, Expired, ReceiverKeyTweakApplied,
            ReceiverKeyTweakLocked, ReceiverKeyTweaked, ReceiverRefundSigned, Returned,
            SenderInitiated, SenderInitiatedCoordinator, SenderKeyTweakPending, SenderKeyTweaked,
            Unknown,
        };
        assert_eq!(
            leftover_swap_action(Some(Completed)),
            LeftoverSwapAction::Complete
        );
        for status in [
            SenderInitiated,
            SenderInitiatedCoordinator,
            SenderKeyTweakPending,
            ApplyingSenderKeyTweak,
            SenderKeyTweaked,
            ReceiverKeyTweaked,
            ReceiverKeyTweakLocked,
            ReceiverKeyTweakApplied,
            ReceiverRefundSigned,
        ] {
            assert_eq!(
                leftover_swap_action(Some(status)),
                LeftoverSwapAction::LookAgain
            );
        }
        for status in [Expired, Returned, Unknown] {
            assert_eq!(
                leftover_swap_action(Some(status)),
                LeftoverSwapAction::Leave
            );
        }
        assert_eq!(leftover_swap_action(None), LeftoverSwapAction::Leave);
    }

    #[test_all]
    fn leftover_swap_ids_that_are_no_transfer_ids_are_left() {
        let id = "95c1f9b4-51f1-4426-8cc4-177b210273cc".to_string();
        assert_eq!(
            swap_transfer_ids(vec!["fake-reservation-id".to_string(), id.clone()]),
            vec![(id.clone(), TransferId::from_str(&id).unwrap())]
        );
    }

    /// A service over a store holding one leaf reserved for `purpose`, and the
    /// reservation's id.
    async fn service_with_reservation(
        purpose: ReservationPurpose,
    ) -> (SynchronousTreeService, LeavesReservationId) {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let leaf = leaf_with_refund_sequence("leaf", 2_000);
        service
            .state
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        let reservation = service
            .reserve_leaves_by_ids(&[leaf.id], purpose)
            .await
            .unwrap();
        (service, reservation.id)
    }

    #[async_test_all]
    async fn leftover_swap_check_without_reservations_is_over() {
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;

        service.check_leftover_swaps().await;

        assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
    }

    #[async_test_all]
    async fn leftover_swap_check_stays_open_when_the_lookup_fails() {
        let (service, id) = service_with_reservation(ReservationPurpose::Swap).await;

        service.check_leftover_swaps().await;

        let transfer_id = TransferId::from_str(&id).unwrap();
        assert_eq!(
            *service.leftover_swaps.lock().await,
            Some(vec![(id.clone(), transfer_id)])
        );
        assert_eq!(
            service.state.swap_reservation_ids().await.unwrap(),
            vec![id]
        );
    }

    #[async_test_all]
    async fn leftover_swap_check_drops_a_pair_whose_reservation_is_gone() {
        let (service, id) = service_with_reservation(ReservationPurpose::Swap).await;
        service.check_leftover_swaps().await;
        let listed = service.leftover_swaps.lock().await.clone();
        assert_eq!(listed.map(|swaps| swaps.len()), Some(1));

        service.state.finalize_reservation(&id, None).await.unwrap();
        service.check_leftover_swaps().await;

        assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
    }

    #[async_test_all]
    async fn leftover_swap_check_is_not_run_twice() {
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;
        let leftover_swaps = service.leftover_swaps.lock().await;

        tokio::time::timeout(Duration::from_secs(1), service.check_leftover_swaps())
            .await
            .unwrap();

        assert_eq!(*leftover_swaps, None);
    }

    #[async_test_all]
    async fn leftover_swap_check_ignores_a_later_reservation() {
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;
        service.check_leftover_swaps().await;

        let leaf = leaf_with_refund_sequence("later", 2_000);
        service
            .state
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        service
            .reserve_leaves_by_ids(&[leaf.id], ReservationPurpose::Swap)
            .await
            .unwrap();
        service.check_leftover_swaps().await;

        assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
    }

    #[async_test_all]
    async fn leftover_swap_check_runs_in_refresh_leaves() {
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;

        // The refresh itself fails: the operators are unroutable.
        assert!(service.refresh_leaves().await.is_err());

        assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
    }

    /// A service over a store holding `old` (300) reserved for a swap next to an
    /// available `other` (50), and the reservation's id.
    async fn service_with_reserved_swap() -> (SynchronousTreeService, LeavesReservationId) {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let old = create_test_tree_node("old", 300);
        service
            .state
            .add_leaves(&[old.clone(), create_test_tree_node("other", 50)])
            .await
            .unwrap();
        let reservation = service
            .reserve_leaves_by_ids(&[old.id], ReservationPurpose::Swap)
            .await
            .unwrap();
        (service, reservation.id)
    }

    fn swap_output() -> [TreeNode; 2] {
        [
            create_test_tree_node("new1", 100),
            create_test_tree_node("new2", 200),
        ]
    }

    fn sorted_ids(leaves: &[TreeNode]) -> Vec<String> {
        let mut ids: Vec<String> = leaves.iter().map(|leaf| leaf.id.to_string()).collect();
        ids.sort();
        ids
    }

    #[async_test_all]
    async fn leftover_swap_output_replaces_the_reserved_leaves() {
        let (service, id) = service_with_reserved_swap().await;

        service
            .store_leftover_swap_output(&id, &swap_output())
            .await
            .unwrap();

        assert!(
            service
                .state
                .swap_reservation_ids()
                .await
                .unwrap()
                .is_empty()
        );
        let leaves = service.list_leaves().await.unwrap();
        assert_eq!(sorted_ids(&leaves.available), ["new1", "new2", "other"]);
        assert_eq!(leaves.available_balance(), 350);
        assert_eq!(leaves.leaf_ids().len(), 3);
    }

    #[async_test_all]
    async fn leftover_swap_output_is_not_stored_when_the_reservation_is_gone() {
        let (service, id) = service_with_reserved_swap().await;
        service.state.finalize_reservation(&id, None).await.unwrap();

        service
            .store_leftover_swap_output(&id, &swap_output())
            .await
            .unwrap();

        let leaves = service.list_leaves().await.unwrap();
        assert_eq!(sorted_ids(&leaves.available), ["other"]);
        assert_eq!(leaves.leaf_ids().len(), 1);
    }

    #[async_test_all]
    async fn leftover_swap_without_output_keeps_the_reservation() {
        let (service, id) = service_with_reserved_swap().await;

        service.store_leftover_swap_output(&id, &[]).await.unwrap();

        assert_eq!(
            service.state.swap_reservation_ids().await.unwrap(),
            vec![id]
        );
        let leaves = service.list_leaves().await.unwrap();
        assert_eq!(sorted_ids(&leaves.reserved_for_swap), ["old"]);
        assert_eq!(sorted_ids(&leaves.available), ["other"]);
    }
}
