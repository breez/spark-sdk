use futures::future::join_all;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bitcoin::secp256k1::PublicKey;
use platform_utils::tokio;
use platform_utils::tokio::sync::broadcast;
use tracing::{debug, error, info, trace, warn};

use crate::tree::{
    LeafPedigree, LeafSelection, Leaves, ReservationPurpose, ReserveResult, ResumedSwaps,
    SelectLeavesOptions, TreeNodeStatus,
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
    services::{RenewalCandidate, Swap, TimelockManager, TransferId},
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

mod swap_resume;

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
    /// The swap reservations found by the first `resume_swaps` that are not resolved
    /// yet. `None` until that first read succeeded.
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
        let reservation = self
            .reserve_leaves(target_amounts, purpose, options)
            .await?;
        if self.reservation_matches_target(&reservation, target_amounts) {
            trace!("Selected leaves match requirements, no swap needed");
            return Ok(reservation);
        }
        self.perform_swap_and_update_reservation(reservation, target_amounts)
            .await
    }

    async fn select_leaves_for_amounts(
        &self,
        amounts: &[u64],
        purpose: ReservationPurpose,
        options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError> {
        // A reservation for the total rarely splits back into the amounts, so
        // look for the split among every available leaf first.
        let available = self.state.get_leaves().await?.available;
        if let Some(leaves) = select_helper::select_resplittable_leaves(&available, amounts) {
            let ids: Vec<TreeNodeId> = leaves.into_iter().map(|l| l.id).collect();
            // Another reservation may have taken some of them meanwhile.
            if let Ok(reservation) = self.state.try_reserve_leaves_by_ids(&ids, purpose).await {
                return self.renew_reservation_timelocks(reservation).await;
            }
        }
        let total = amounts.iter().copied().fold(0u64, u64::saturating_add);
        let reservation = self
            .reserve_leaves(
                Some(&TargetAmounts::new_amount_and_fee(total, None)),
                purpose,
                options,
            )
            .await?;
        if select_helper::partition_by_exact_amounts(&reservation.leaves, amounts).is_some() {
            return Ok(reservation);
        }
        // A swap returns each amount in leaves of its own, so a set of them
        // funds each amount exactly, and the rest goes back as change.
        let targets = TargetAmounts::new_exact_denominations(amounts.to_vec());
        self.swap_into_reservation(reservation, Some(&targets), |leaves| {
            select_helper::select_resplittable_leaves(leaves, amounts)
                .ok_or(TreeServiceError::UnselectableAmount)
        })
        .await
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

    async fn resume_swaps(&self) -> ResumedSwaps {
        self.resume_leftover_swaps().await
    }

    async fn select_leaves_for_package_by_amounts(
        &self,
        amounts: &[u64],
    ) -> Result<LeafSelection, TreeServiceError> {
        let available = self.state.get_leaves().await?.available;
        if let Some(leaves) = select_helper::select_resplittable_leaves(&available, amounts) {
            return Ok(LeafSelection::Exact(
                self.renew_leaves_timelocks(leaves).await?,
            ));
        }
        let total = amounts.iter().copied().fold(0u64, u64::saturating_add);
        let target = TargetAmounts::new_amount_and_fee(total, None);
        match self.select_leaves_for_package(Some(&target)).await? {
            LeafSelection::Exact(leaves) | LeafSelection::SwapNeeded(leaves) => {
                Ok(LeafSelection::SwapNeeded(leaves))
            }
        }
    }

    #[expect(clippy::too_many_lines)]
    async fn refresh_leaves(&self) -> Result<(), TreeServiceError> {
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

    /// Reserves leaves covering `target_amounts`, without swapping them,
    /// waiting for pending balance as `options` allow. Their timelocks are
    /// renewed where needed.
    async fn reserve_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        purpose: ReservationPurpose,
        options: SelectLeavesOptions,
    ) -> Result<LeavesReservation, TreeServiceError> {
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

            return self.renew_reservation_timelocks(reservation).await;
        }
    }

    /// Performs a swap and updates the reservation with the new leaves.
    async fn perform_swap_and_update_reservation(
        &self,
        reservation: LeavesReservation,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeavesReservation, TreeServiceError> {
        self.swap_into_reservation(reservation, target_amounts, |leaves| {
            target_leaves(leaves, target_amounts)
        })
        .await
    }

    /// Swaps the leaves of `reservation` for `target_amounts`, keeps the swap
    /// outputs `select` picks in the reservation and returns the rest to the
    /// pool as change.
    async fn swap_into_reservation(
        &self,
        reservation: LeavesReservation,
        target_amounts: Option<&TargetAmounts>,
        select: impl FnOnce(&[TreeNode]) -> Result<Vec<TreeNode>, TreeServiceError>,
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
        self.reserve_swap_output(&reservation.id, outcome, select)
            .await
    }

    /// Moves a reservation whose leaves a swap consumed onto the swap's output:
    /// the leaves `select` picks are reserved and the rest become available.
    /// When no selection fits, the reservation is settled instead and every
    /// output becomes available.
    async fn reserve_swap_output(
        &self,
        reservation_id: &LeavesReservationId,
        outcome: RenewalOutcome,
        select: impl FnOnce(&[TreeNode]) -> Result<Vec<TreeNode>, TreeServiceError>,
    ) -> Result<LeavesReservation, TreeServiceError> {
        let RenewalOutcome {
            pedigrees: new_leaves,
            any_renewal_landed,
        } = outcome;

        // Select the exact leaves that match the target amounts
        let new_leaf_nodes: Vec<TreeNode> = new_leaves.iter().map(|p| p.leaf.clone()).collect();
        let reserved_leaves = match select(&new_leaf_nodes) {
            Ok(leaves) => leaves,
            Err(e) => {
                error!("No selection from the swapped leaves: {e:?}, finalizing");
                self.finalize_swapped(reservation_id, &new_leaves, any_renewal_landed)
                    .await;
                return Err(e);
            }
        };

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
            .swap_leaves(
                &self.leaves_to_send(leaves.to_vec()).await?,
                target_amounts,
                None,
            )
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

/// The leaves of `leaves` matching `target_amounts`, amount and fee together.
fn target_leaves(
    leaves: &[TreeNode],
    target_amounts: Option<&TargetAmounts>,
) -> Result<Vec<TreeNode>, TreeServiceError> {
    let target_leaves = select_helper::select_leaves_by_target_amounts(leaves, target_amounts)?;
    Ok([
        target_leaves.amount_leaves,
        target_leaves.fee_leaves.unwrap_or_default(),
    ]
    .concat())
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
mod tests;
