use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use platform_utils::time::SystemTime;

use platform_utils::tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};
use tracing::{info, trace, warn};
use uuid::Uuid;

use crate::tree::{
    LeafPedigree, LeafSelection, Leaves, LeavesReservation, LeavesReservationId,
    ReservationPurpose, ReserveResult, TargetAmounts, TreeNode, TreeNodeId, TreeNodeStatus,
    TreeServiceError, TreeStore, assemble_exit_chains, chain_backs_exit, select_helper,
};
use crate::utils::store_clock::StoreInstant;

/// Default maximum number of concurrent reservations allowed.
pub const DEFAULT_MAX_CONCURRENT_RESERVATIONS: usize = 30;

/// Default timeout for acquiring a reservation permit.
pub const DEFAULT_RESERVATION_TIMEOUT: Duration = Duration::from_secs(60);

/// A refresh drops spent markers older than this before its start, as the SQL
/// stores do. Refreshes are not serialized, so one that started before a spend
/// can land after a later one, and the marker must still keep the leaf out.
const SPENT_MARKER_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// A leaf bundled with the timestamp it was added/returned to the pool. A leaf is
/// spendable whenever its status is `Available` and every operator reports it;
/// its ancestor chain matters only at exit time, not for balance or selection.
#[derive(Clone)]
struct StoredLeaf {
    node: TreeNode,
    added_at: SystemTime,
    /// The coordinator returned this leaf but at least one operator did not.
    /// It still counts towards the wallet balance, but cannot be selected to
    /// back a payment or a swap until every operator reports it again.
    /// Mirrors the `is_missing_from_operators` column of the SQL stores.
    missing_from_operators: bool,
}

impl StoredLeaf {
    fn from_node(node: &TreeNode, added_at: SystemTime) -> Self {
        Self {
            node: node.clone(),
            added_at,
            missing_from_operators: false,
        }
    }

    fn from_node_missing(node: &TreeNode, added_at: SystemTime) -> Self {
        Self {
            node: node.clone(),
            added_at,
            missing_from_operators: true,
        }
    }
}

/// Entry in the reservation map, containing leaves, purpose, and the semaphore permit.
/// The permit is automatically released when this entry is dropped.
struct ReservationEntry {
    leaves: Vec<StoredLeaf>,
    purpose: ReservationPurpose,
    /// Semaphore permit held for the duration of this reservation.
    /// Dropped automatically when the reservation is cancelled or finalized.
    permit: OwnedSemaphorePermit,
    /// Expected change amount that will become available after swap completes.
    /// Used for calculating pending balance.
    pending_change_amount: u64,
}

#[derive(Default)]
struct LeavesState {
    /// Every unreserved leaf, whether or not the operators all reported it.
    leaves: HashMap<TreeNodeId, StoredLeaf>,
    /// Each leaf's ancestor chain, keyed by the leaf's own id rather than by
    /// node id: a node shared by several leaves' chains is stored once per
    /// leaf. A leaf lives only in `leaves` or a reservation; the intermediate
    /// nodes its exit walks through live here.
    ancestors: HashMap<TreeNodeId, Vec<TreeNode>>,
    leaves_reservations: HashMap<LeavesReservationId, ReservationEntry>,
    /// Leaf IDs that have been finalized (spent) with their spent timestamp.
    /// A refresh that started before the spend skips the leaf.
    spent_leaf_ids: HashMap<TreeNodeId, SystemTime>,
    /// Timestamp of when the most recent swap finalization completed.
    /// Used to detect if a refresh started before a swap finished,
    /// which would cause stale data to be applied.
    last_swap_completed_at: Option<SystemTime>,
}

impl LeavesState {
    /// The pool leaf selection draws from: unreserved, available, and reported
    /// by every operator.
    fn selectable_leaves(&self) -> impl Iterator<Item = &StoredLeaf> {
        self.leaves.values().filter(|stored| {
            stored.node.status == TreeNodeStatus::Available && !stored.missing_from_operators
        })
    }

    /// Total value of the selectable pool. Not the wallet balance:
    /// `TreeStore::get_available_balance` also counts missing-from-operators and
    /// swap-reserved leaves.
    fn available_balance(&self) -> u64 {
        self.selectable_leaves()
            .map(|stored| stored.node.value)
            .sum()
    }

    /// Calculate the total pending balance from in-flight swaps.
    fn pending_balance(&self) -> u64 {
        self.leaves_reservations
            .values()
            .map(|entry| entry.pending_change_amount)
            .sum()
    }
}

/// Commands sent to the store processor.
enum StoreCommand {
    AddLeaves {
        leaves: Vec<TreeNode>,
        response_tx: oneshot::Sender<Result<(), TreeServiceError>>,
    },
    StoreAncestors {
        pedigrees: Vec<LeafPedigree>,
        response_tx: oneshot::Sender<Result<(), TreeServiceError>>,
    },
    GetLeaves {
        response_tx: oneshot::Sender<Result<Leaves, TreeServiceError>>,
    },
    GetLeavesWithStatus {
        statuses: Vec<TreeNodeStatus>,
        response_tx: oneshot::Sender<Result<Vec<TreeNode>, TreeServiceError>>,
    },
    GetExitChains {
        leaf_ids: Vec<TreeNodeId>,
        response_tx: oneshot::Sender<Result<Vec<LeafPedigree>, TreeServiceError>>,
    },
    LeavesMissingExitChains {
        response_tx: oneshot::Sender<Result<Vec<TreeNodeId>, TreeServiceError>>,
    },
    SwapReservationIds {
        response_tx: oneshot::Sender<Result<Vec<LeavesReservationId>, TreeServiceError>>,
    },
    SetLeaves {
        leaves: Vec<TreeNode>,
        missing_operators_leaves: Vec<TreeNode>,
        refresh_started_at: SystemTime,
        response_tx: oneshot::Sender<Result<(), TreeServiceError>>,
    },
    TryReserveLeaves {
        target_amounts: Option<TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
        permit: OwnedSemaphorePermit,
        response_tx: oneshot::Sender<Result<ReserveResult, TreeServiceError>>,
    },
    CancelReservation {
        id: LeavesReservationId,
        leaves_to_keep: Vec<TreeNode>,
        response_tx: oneshot::Sender<Result<(), TreeServiceError>>,
    },
    FinalizeReservation {
        id: LeavesReservationId,
        new_leaves: Option<Vec<TreeNode>>,
        response_tx: oneshot::Sender<Result<(), TreeServiceError>>,
    },
    UpdateReservation {
        reservation_id: LeavesReservationId,
        reserved_leaves: Vec<TreeNode>,
        change_leaves: Vec<TreeNode>,
        response_tx: oneshot::Sender<Result<LeavesReservation, TreeServiceError>>,
    },
    ReserveLeavesByIds {
        leaf_ids: Vec<TreeNodeId>,
        purpose: ReservationPurpose,
        permit: OwnedSemaphorePermit,
        response_tx: oneshot::Sender<Result<LeavesReservation, TreeServiceError>>,
    },
    TrySelectLeaves {
        target_amounts: Option<TargetAmounts>,
        response_tx: oneshot::Sender<Result<LeafSelection, TreeServiceError>>,
    },
}

/// Queue-based in-memory tree store.
///
/// Uses a single processor task to handle all state mutations, eliminating
/// mutex contention. Balance change notifications are broadcast via a watch channel.
/// Concurrent reservations are limited by a configurable semaphore.
///
/// # Lifecycle
///
/// The store spawns a background processor task in `new()`. This task runs until
/// the command channel is closed, which happens automatically when the
/// `InMemoryTreeStore` is dropped (dropping the `command_tx` sender closes the channel).
/// No explicit shutdown is required.
///
/// # Backpressure
///
/// The command channel is bounded to 1024 messages. If the channel fills up
/// (e.g., under extreme load), senders will wait until space is available.
/// This provides natural backpressure to prevent unbounded memory growth.
pub struct InMemoryTreeStore {
    command_tx: mpsc::Sender<StoreCommand>,
    /// Watch channel for balance change notifications.
    balance_changed_rx: watch::Receiver<()>,
    /// Semaphore to limit concurrent reservations.
    reservation_semaphore: Arc<Semaphore>,
    /// Maximum concurrent reservations (stored for trace logging).
    max_concurrent_reservations: usize,
    /// Timeout for acquiring a reservation permit.
    reservation_timeout: Duration,
}

impl InMemoryTreeStore {
    /// Creates a new `InMemoryTreeStore` with default configuration.
    ///
    /// Uses [`DEFAULT_MAX_CONCURRENT_RESERVATIONS`] and [`DEFAULT_RESERVATION_TIMEOUT`].
    pub fn new() -> Self {
        Self::with_config(
            DEFAULT_MAX_CONCURRENT_RESERVATIONS,
            DEFAULT_RESERVATION_TIMEOUT,
        )
    }

    /// Creates a new `InMemoryTreeStore` with custom configuration.
    ///
    /// # Arguments
    ///
    /// * `max_concurrent_reservations` - Maximum number of concurrent reservations allowed.
    ///   Additional reservation attempts will wait up to `reservation_timeout`.
    /// * `reservation_timeout` - How long to wait for a reservation permit before
    ///   returning [`TreeServiceError::ResourceBusy`].
    pub fn with_config(max_concurrent_reservations: usize, reservation_timeout: Duration) -> Self {
        // Bounded channel provides backpressure under extreme load
        let (command_tx, command_rx) = mpsc::channel(1024);
        let (balance_changed_tx, balance_changed_rx) = watch::channel(());
        let reservation_semaphore = Arc::new(Semaphore::new(max_concurrent_reservations));

        // Spawn the processor task - it will exit when command_tx is dropped
        platform_utils::spawn(Self::run_processor(command_rx, balance_changed_tx));

        Self {
            command_tx,
            balance_changed_rx,
            reservation_semaphore,
            max_concurrent_reservations,
            reservation_timeout,
        }
    }

    /// Main processor loop that handles all commands sequentially.
    #[expect(clippy::too_many_lines)]
    async fn run_processor(
        mut command_rx: mpsc::Receiver<StoreCommand>,
        balance_changed_tx: watch::Sender<()>,
    ) {
        let mut state = LeavesState::default();

        while let Some(command) = command_rx.recv().await {
            let balance_before = state.available_balance();
            let pending_before = state.pending_balance();
            // Track if we should always notify (e.g., after swap update)
            let mut force_notify = false;

            match command {
                StoreCommand::AddLeaves {
                    leaves,
                    response_tx,
                } => {
                    Self::process_add_leaves(&mut state, &leaves);
                    let _ = response_tx.send(Ok(()));
                }
                StoreCommand::StoreAncestors {
                    pedigrees,
                    response_tx,
                } => {
                    Self::process_store_ancestors(&mut state, &pedigrees);
                    let _ = response_tx.send(Ok(()));
                }
                StoreCommand::GetLeaves { response_tx } => {
                    let _ = response_tx.send(Ok(Self::process_get_leaves(&state)));
                }
                StoreCommand::GetLeavesWithStatus {
                    statuses,
                    response_tx,
                } => {
                    let _ = response_tx
                        .send(Ok(Self::process_get_leaves_with_status(&state, &statuses)));
                }
                StoreCommand::GetExitChains {
                    leaf_ids,
                    response_tx,
                } => {
                    let _ = response_tx.send(Ok(Self::process_get_exit_chains(&state, &leaf_ids)));
                }
                StoreCommand::LeavesMissingExitChains { response_tx } => {
                    let _ = response_tx.send(Ok(Self::process_leaves_missing_exit_chains(&state)));
                }
                StoreCommand::SwapReservationIds { response_tx } => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a caller that stopped waiting needs no answer"
                    )]
                    let _ = response_tx.send(Ok(Self::process_swap_reservation_ids(&state)));
                }
                StoreCommand::SetLeaves {
                    leaves,
                    missing_operators_leaves,
                    refresh_started_at,
                    response_tx,
                } => {
                    Self::process_set_leaves(
                        &mut state,
                        &leaves,
                        &missing_operators_leaves,
                        refresh_started_at,
                    );
                    let _ = response_tx.send(Ok(()));
                }
                StoreCommand::TryReserveLeaves {
                    target_amounts,
                    exact_only,
                    purpose,
                    permit,
                    response_tx,
                } => {
                    let result = Self::process_try_reserve_leaves(
                        &mut state,
                        target_amounts.as_ref(),
                        exact_only,
                        purpose,
                        permit,
                    );
                    let _ = response_tx.send(result);
                }
                StoreCommand::CancelReservation {
                    id,
                    leaves_to_keep,
                    response_tx,
                } => {
                    Self::process_cancel_reservation(&mut state, &id, &leaves_to_keep);
                    let _ = response_tx.send(Ok(()));
                }
                StoreCommand::FinalizeReservation {
                    id,
                    new_leaves,
                    response_tx,
                } => {
                    // Permit is automatically released when ReservationEntry is dropped
                    Self::process_finalize_reservation(&mut state, &id, new_leaves.as_deref());
                    let _ = response_tx.send(Ok(()));
                }
                StoreCommand::UpdateReservation {
                    reservation_id,
                    reserved_leaves,
                    change_leaves,
                    response_tx,
                } => {
                    let result = Self::process_update_reservation(
                        &mut state,
                        &reservation_id,
                        &reserved_leaves,
                        &change_leaves,
                    );
                    // Always notify after swap update - waiters need to know a swap completed
                    // even if the net balance didn't change (e.g., swap returned exact amount)
                    if result.is_ok() {
                        force_notify = true;
                    }
                    let _ = response_tx.send(result);
                }
                StoreCommand::ReserveLeavesByIds {
                    leaf_ids,
                    purpose,
                    permit,
                    response_tx,
                } => {
                    let result =
                        Self::process_reserve_leaves_by_ids(&mut state, &leaf_ids, purpose, permit);
                    let _ = response_tx.send(result);
                }
                StoreCommand::TrySelectLeaves {
                    target_amounts,
                    response_tx,
                } => {
                    let result = Self::process_try_select_leaves(&state, target_amounts.as_ref());
                    let _ = response_tx.send(result);
                }
            }

            // Notify waiters if available or pending balance changed, or if forced
            let balance_after = state.available_balance();
            let pending_after = state.pending_balance();
            let should_notify =
                balance_after != balance_before || pending_after != pending_before || force_notify;

            if should_notify {
                trace!(
                    "Sending balance notification: available {}→{}, pending {}→{}, force={}",
                    balance_before, balance_after, pending_before, pending_after, force_notify
                );
                // Send notification - subscribers only use this as a trigger, not the value
                let _ = balance_changed_tx.send(());
            }
        }
    }

    /// Writes `leaf` over the copy a reservation holds, and returns that
    /// reservation's id. A leaf lives in the pool or in one reservation, so a
    /// caller that gets an id back must not insert the leaf into the pool.
    fn update_reserved_leaf(
        state: &mut LeavesState,
        leaf: &TreeNode,
    ) -> Option<LeavesReservationId> {
        #[expect(
            clippy::iter_over_hash_type,
            reason = "a leaf is in at most one reservation, so the order cannot change the result"
        )]
        for (res_id, entry) in &mut state.leaves_reservations {
            if let Some(stored) = entry.leaves.iter_mut().find(|s| s.node.id == leaf.id) {
                stored.node = leaf.clone();
                return Some(res_id.clone());
            }
        }
        None
    }

    fn process_add_leaves(state: &mut LeavesState, leaves: &[TreeNode]) {
        let now = SystemTime::now();
        for leaf in leaves {
            let was_spent = state.spent_leaf_ids.remove(&leaf.id).is_some();
            if let Some(res_id) = Self::update_reserved_leaf(state, leaf) {
                info!(
                    "leaf_lifecycle add_leaves: leaf={} value={} updated in reservation={} (skipped re-insert) cleared_spent_marker={}",
                    leaf.id, leaf.value, res_id, was_spent
                );
                continue;
            }
            trace!(
                "leaf_lifecycle add_leaves: leaf={} value={} cleared_spent_marker={}",
                leaf.id, leaf.value, was_spent
            );
            state
                .leaves
                .insert(leaf.id.clone(), StoredLeaf::from_node(leaf, now));
        }
    }

    fn process_get_leaves(state: &LeavesState) -> Leaves {
        // Separate reserved leaves by purpose
        let mut reserved_for_payment = Vec::new();
        let mut reserved_for_swap = Vec::new();
        for entry in state.leaves_reservations.values() {
            let nodes = entry.leaves.iter().map(|stored| stored.node.clone());
            match entry.purpose {
                ReservationPurpose::Payment => {
                    reserved_for_payment.extend(nodes);
                }
                ReservationPurpose::Swap => {
                    reserved_for_swap.extend(nodes);
                }
            }
        }

        let mut available = Vec::new();
        let mut not_available = Vec::new();
        let mut available_missing_from_operators = Vec::new();
        for stored in state.leaves.values() {
            if stored.node.status != TreeNodeStatus::Available {
                not_available.push(stored.node.clone());
            } else if stored.missing_from_operators {
                available_missing_from_operators.push(stored.node.clone());
            } else {
                available.push(stored.node.clone());
            }
        }

        Leaves {
            available,
            not_available,
            available_missing_from_operators,
            reserved_for_payment,
            reserved_for_swap,
        }
    }

    fn process_get_leaves_with_status(
        state: &LeavesState,
        statuses: &[TreeNodeStatus],
    ) -> Vec<TreeNode> {
        state
            .leaves
            .values()
            .chain(
                state
                    .leaves_reservations
                    .values()
                    .flat_map(|entry| entry.leaves.iter()),
            )
            .map(|stored| &stored.node)
            .filter(|node| statuses.contains(&node.status))
            .cloned()
            .collect()
    }

    /// Replaces `leaf_id`'s stored ancestor chain with `nodes`. An empty `nodes`
    /// means the chain is unknown and leaves any already-stored chain alone; a
    /// non-empty chain replaces the previous one wholesale, so a leaf reparented
    /// onto a new branch does not keep nodes it no longer descends from.
    fn upsert_ancestors(state: &mut LeavesState, leaf_id: &TreeNodeId, nodes: &[TreeNode]) {
        if nodes.is_empty() {
            return;
        }
        // Replaced wholesale rather than merged: a chain is one walk, and a node
        // stored under another leaf backs only that leaf's exit.
        state.ancestors.insert(leaf_id.clone(), nodes.to_vec());
    }

    /// Looks up a leaf by id in the pool or a reservation, without considering
    /// ancestors.
    fn find_stored_leaf(state: &LeavesState, id: &TreeNodeId) -> Option<TreeNode> {
        if let Some(stored) = state.leaves.get(id) {
            return Some(stored.node.clone());
        }
        state.leaves_reservations.values().find_map(|entry| {
            entry
                .leaves
                .iter()
                .find(|s| &s.node.id == id)
                .map(|s| s.node.clone())
        })
    }

    fn process_swap_reservation_ids(state: &LeavesState) -> Vec<LeavesReservationId> {
        state
            .leaves_reservations
            .iter()
            .filter(|(_, entry)| entry.purpose == ReservationPurpose::Swap)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Leaf ids whose stored chain cannot back an exit, by the same rule the SQL
    /// stores evaluate in their queries.
    fn process_leaves_missing_exit_chains(state: &LeavesState) -> Vec<TreeNodeId> {
        state
            .leaves
            .values()
            .map(|stored| &stored.node)
            .chain(
                state
                    .leaves_reservations
                    .values()
                    .flat_map(|entry| entry.leaves.iter().map(|stored| &stored.node)),
            )
            .filter(|leaf| {
                let stored = state.ancestors.get(&leaf.id).map_or(&[][..], Vec::as_slice);
                !chain_backs_exit(leaf, stored)
            })
            .map(|leaf| leaf.id.clone())
            .collect()
    }

    fn process_get_exit_chains(state: &LeavesState, leaf_ids: &[TreeNodeId]) -> Vec<LeafPedigree> {
        // Each leaf's chain is assembled from only its own ancestor rows, so a
        // node id shared with another leaf's chain cannot cross-contaminate.
        let mut pedigrees = Vec::with_capacity(leaf_ids.len());
        for leaf_id in leaf_ids {
            let Some(leaf) = Self::find_stored_leaf(state, leaf_id) else {
                continue;
            };
            let mut nodes: HashMap<TreeNodeId, TreeNode> = state
                .ancestors
                .get(leaf_id)
                .into_iter()
                .flatten()
                .map(|n| (n.id.clone(), n.clone()))
                .collect();
            nodes.insert(leaf.id.clone(), leaf);
            pedigrees.extend(assemble_exit_chains(&nodes, std::slice::from_ref(leaf_id)));
        }
        pedigrees
    }

    fn drop_expired_spent_markers(state: &mut LeavesState, refresh_started_at: SystemTime) {
        let Some(expired_before) = refresh_started_at.checked_sub(SPENT_MARKER_LIFETIME) else {
            return;
        };
        state.spent_leaf_ids.retain(|id, spent_at| {
            let keep = *spent_at >= expired_before;
            if !keep {
                info!(
                    "leaf_lifecycle set_leaves: clearing spent marker for leaf={} spent_at={:?} refresh_started_at={:?}",
                    id, spent_at, refresh_started_at
                );
            }
            keep
        });
    }

    fn process_set_leaves(
        state: &mut LeavesState,
        leaves: &[TreeNode],
        missing_operators_leaves: &[TreeNode],
        refresh_started_at: SystemTime,
    ) {
        let has_active_swap = state
            .leaves_reservations
            .values()
            .any(|entry| entry.purpose == ReservationPurpose::Swap);
        let swap_completed_during_refresh = state
            .last_swap_completed_at
            .is_some_and(|completed_at| completed_at >= refresh_started_at);
        if has_active_swap || swap_completed_during_refresh {
            info!(
                "leaf_lifecycle set_leaves: SKIP active_swap={has_active_swap} \
                 swap_completed_during_refresh={swap_completed_during_refresh} \
                 refresh_started_at={refresh_started_at:?} \
                 last_swap_completed_at={:?}",
                state.last_swap_completed_at
            );
            return;
        }
        info!(
            "leaf_lifecycle set_leaves: PROCEED refresh_started_at={refresh_started_at:?} \
             last_swap_completed_at={:?} spent_ids_before_clean={}",
            state.last_swap_completed_at,
            state.spent_leaf_ids.len()
        );

        Self::drop_expired_spent_markers(state, refresh_started_at);
        let spent_since_start = |state: &LeavesState, id: &TreeNodeId| {
            state
                .spent_leaf_ids
                .get(id)
                .is_some_and(|spent_at| *spent_at >= refresh_started_at)
        };

        let old_leaves = std::mem::take(&mut state.leaves);
        let old_leaf_ids: Vec<TreeNodeId> = old_leaves.keys().cloned().collect();

        let now = SystemTime::now();
        for leaf in leaves {
            if spent_since_start(state, &leaf.id) {
                trace!(
                    "leaf_lifecycle set_leaves: skipped leaf={} (in spent_leaf_ids)",
                    leaf.id
                );
            } else {
                let was_present = old_leaves.contains_key(&leaf.id);
                if !was_present {
                    info!(
                        "leaf_lifecycle set_leaves: re-adding leaf={} value={} (from refresh)",
                        leaf.id, leaf.value
                    );
                }
                state
                    .leaves
                    .insert(leaf.id.clone(), StoredLeaf::from_node(leaf, now));
            }
        }
        // Applied after the available leaves so that a leaf the coordinator
        // reports in both lists ends up flagged missing, matching the upsert
        // order of the SQL stores.
        for leaf in missing_operators_leaves {
            if !spent_since_start(state, &leaf.id) {
                state
                    .leaves
                    .insert(leaf.id.clone(), StoredLeaf::from_node_missing(leaf, now));
            }
        }

        let mut preserved_count = 0u32;
        for (id, stored) in old_leaves {
            if stored.added_at >= refresh_started_at && !state.leaves.contains_key(&id) {
                trace!(
                    "leaf_lifecycle set_leaves: preserved old leaf={} value={} missing_from_operators={} (added after refresh started)",
                    id, stored.node.value, stored.missing_from_operators
                );
                state.leaves.insert(id, stored);
                preserved_count = preserved_count.saturating_add(1);
            }
        }

        // Update reserved leaves with fresh data, removing them from the unreserved pool
        for entry in state.leaves_reservations.values_mut() {
            for stored in &mut entry.leaves {
                if let Some(fresh) = state.leaves.remove(&stored.node.id) {
                    *stored = fresh;
                }
            }
        }

        // A chain is only ever removed with its leaf: a leaf still in the pool
        // keeps whatever `store_ancestors` wrote for it, and only an id absent
        // from the pool afterward has its chain dropped.
        for id in &old_leaf_ids {
            if !state.leaves.contains_key(id) {
                state.ancestors.remove(id);
            }
        }

        trace!(
            "set_leaves: {} leaves ({} missing from operators), {} preserved from previous state",
            state.leaves.len(),
            state
                .leaves
                .values()
                .filter(|stored| stored.missing_from_operators)
                .count(),
            preserved_count
        );
    }

    /// Writes only the ancestor chain of each pedigree: unlike `process_add_leaves`,
    /// the leaf itself is never touched, so a spent leaf stays spent.
    fn process_store_ancestors(state: &mut LeavesState, pedigrees: &[LeafPedigree]) {
        for pedigree in pedigrees {
            // The leaf can be spent between its chain being resolved and this write,
            // and a chain is only ever removed with its leaf. Writing one for a leaf
            // that is already gone would leave it behind for good.
            if Self::find_stored_leaf(state, &pedigree.leaf.id).is_none() {
                continue;
            }
            Self::upsert_ancestors(state, &pedigree.leaf.id, &pedigree.ancestors);
        }
    }

    /// Try to reserve - returns `WaitForPending` if should wait.
    /// Automatically tracks pending when reserved > needed.
    /// On success, the permit is stored in the reservation entry.
    /// On non-success, the permit is dropped immediately, releasing the semaphore slot.
    fn process_try_reserve_leaves(
        state: &mut LeavesState,
        target_amounts: Option<&TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
        permit: OwnedSemaphorePermit,
    ) -> Result<ReserveResult, TreeServiceError> {
        let target_amount = target_amounts.map_or(0, super::TargetAmounts::total_sats);
        let available = state.available_balance();
        let pending = state.pending_balance();

        // Filter to the selectable pool (available and reported by all operators)
        let leaves: Vec<TreeNode> = state
            .selectable_leaves()
            .map(|stored| stored.node.clone())
            .collect();

        let selected = select_helper::select_leaves_by_target_amounts(&leaves, target_amounts);

        match selected {
            Ok(target_leaves) => {
                // Can satisfy exactly - no pending change needed
                let selected = [
                    target_leaves.amount_leaves,
                    target_leaves.fee_leaves.unwrap_or_default(),
                ]
                .concat();
                let id = Self::reserve_internal(state, &selected, purpose, permit, 0)?;
                Ok(ReserveResult::Success(LeavesReservation::new(selected, id)))
            }
            Err(_) if !exact_only => {
                // Try minimum amount selection (may reserve more than needed)
                if let Ok(Some(selected)) =
                    select_helper::select_leaves_by_minimum_amount(&leaves, target_amount)
                {
                    let reserved_amount: u64 = selected.iter().map(|l| l.value).sum();

                    // Calculate pending change if we reserved more than needed
                    let pending_change_amount = if target_amount > 0 {
                        reserved_amount.saturating_sub(target_amount)
                    } else {
                        0
                    };

                    let id = Self::reserve_internal(
                        state,
                        &selected,
                        purpose,
                        permit,
                        pending_change_amount,
                    )?;

                    return Ok(ReserveResult::Success(LeavesReservation::new(selected, id)));
                }

                // Can't satisfy now - check if waiting would help
                // Permit is dropped here, releasing the semaphore slot
                if available.saturating_add(pending) >= target_amount {
                    Ok(ReserveResult::WaitForPending {
                        needed: target_amount,
                        available,
                        pending,
                    })
                } else {
                    Ok(ReserveResult::InsufficientFunds)
                }
            }
            Err(_) => {
                // Exact only and can't satisfy
                // Permit is dropped here, releasing the semaphore slot
                if available.saturating_add(pending) >= target_amount {
                    Ok(ReserveResult::WaitForPending {
                        needed: target_amount,
                        available,
                        pending,
                    })
                } else {
                    Ok(ReserveResult::InsufficientFunds)
                }
            }
        }
    }

    fn process_try_select_leaves(
        state: &LeavesState,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError> {
        let leaves: Vec<TreeNode> = state
            .selectable_leaves()
            .map(|stored| stored.node.clone())
            .collect();

        if let Ok(target_leaves) =
            select_helper::select_leaves_by_target_amounts(&leaves, target_amounts)
        {
            let selected = [
                target_leaves.amount_leaves,
                target_leaves.fee_leaves.unwrap_or_default(),
            ]
            .concat();
            return Ok(LeafSelection::Exact(selected));
        }
        let target_amount = target_amounts.map_or(0, super::TargetAmounts::total_sats);
        match select_helper::select_leaves_by_minimum_amount(&leaves, target_amount) {
            Ok(Some(selected)) => Ok(LeafSelection::SwapNeeded(selected)),
            _ => Err(TreeServiceError::InsufficientFunds),
        }
    }

    /// Cancel a reservation. The reservation entry and all of its currently-held leaves
    /// are removed; the supplied `leaves_to_keep` are inserted into the available pool
    /// with a fresh `added_at`, except one another reservation holds, which stays with
    /// it. To release the original leaves unchanged, callers pass them as `leaves_to_keep`.
    fn process_cancel_reservation(
        state: &mut LeavesState,
        id: &LeavesReservationId,
        leaves_to_keep: &[TreeNode],
    ) {
        let removed = state.leaves_reservations.remove(id);
        let purpose = removed.as_ref().map(|e| e.purpose);
        let prior_ids: Vec<TreeNodeId> = removed
            .as_ref()
            .map(|e| e.leaves.iter().map(|s| s.node.id.clone()).collect())
            .unwrap_or_default();
        let keep_ids: Vec<&TreeNodeId> = leaves_to_keep.iter().map(|l| &l.id).collect();
        let dropped_ids: Vec<&TreeNodeId> = prior_ids
            .iter()
            .filter(|pid| !keep_ids.contains(pid))
            .collect();
        trace!(
            "leaf_lifecycle cancel: reservation={} purpose={:?} prior_leaves={:?} keeping={:?} dropping={:?}",
            id, purpose, prior_ids, keep_ids, dropped_ids
        );
        // A kept leaf's ancestor chain (owned by its own id) is untouched here;
        // only a dropped leaf's chain goes with it.
        for dropped in &dropped_ids {
            state.ancestors.remove(*dropped);
        }

        // A swap update can take a leaf this reservation held into its own
        // reservation, and that one keeps it.
        let now = SystemTime::now();
        for leaf in leaves_to_keep {
            if let Some(holder) = Self::update_reserved_leaf(state, leaf) {
                info!(
                    "leaf_lifecycle cancel: kept leaf={} value={} reservation={} updated in reservation={} (skipped re-insert)",
                    leaf.id, leaf.value, id, holder
                );
                continue;
            }
            state
                .leaves
                .insert(leaf.id.clone(), StoredLeaf::from_node(leaf, now));
        }
    }

    /// Finalize a reservation (leaves are consumed) and optionally add new leaves.
    /// The permit is automatically released when the `ReservationEntry` is dropped.
    fn process_finalize_reservation(
        state: &mut LeavesState,
        id: &LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) {
        let removed = state.leaves_reservations.remove(id);
        if let Some(entry) = &removed {
            let now = SystemTime::now();
            for stored in &entry.leaves {
                trace!(
                    "leaf_lifecycle finalize: marking spent leaf={} reservation={} purpose={:?}",
                    stored.node.id, id, entry.purpose
                );
                state.spent_leaf_ids.insert(stored.node.id.clone(), now);
                state.ancestors.remove(&stored.node.id);
            }

            if entry.purpose == ReservationPurpose::Swap && new_leaves.is_some() {
                state.last_swap_completed_at = Some(now);
            }
        } else {
            warn!("Tried to finalize a non existing reservation");
        }

        if let Some(resulting_leaves) = new_leaves {
            let now = SystemTime::now();
            for leaf in resulting_leaves {
                // A refresh can store a swap output before the swap's
                // reservation settles, and another payment can reserve it
                // from there.
                if let Some(holder) = Self::update_reserved_leaf(state, leaf) {
                    info!(
                        "leaf_lifecycle finalize: new leaf={} value={} reservation={} updated in reservation={} (skipped re-insert)",
                        leaf.id, leaf.value, id, holder
                    );
                    continue;
                }
                trace!(
                    "leaf_lifecycle finalize: adding new leaf={} value={} reservation={}",
                    leaf.id, leaf.value, id
                );
                state
                    .leaves
                    .insert(leaf.id.clone(), StoredLeaf::from_node(leaf, now));
            }
        }
        trace!("Finalized leaves reservation: {}", id);
    }

    /// Updates a reservation after a swap operation.
    /// Replaces the reservation's leaves with `reserved_leaves`, taken from the
    /// pool or any other reservation, and adds `change_leaves` to the available
    /// pool unless another reservation holds them.
    /// The permit is preserved from the original reservation.
    fn process_update_reservation(
        state: &mut LeavesState,
        reservation_id: &LeavesReservationId,
        reserved_leaves: &[TreeNode],
        change_leaves: &[TreeNode],
    ) -> Result<LeavesReservation, TreeServiceError> {
        // Remove the existing reservation to get the permit
        let old_entry = state
            .leaves_reservations
            .remove(reservation_id)
            .ok_or_else(|| {
                TreeServiceError::Generic(format!("Reservation {reservation_id} not found"))
            })?;
        let purpose = old_entry.purpose;
        let permit = old_entry.permit;
        // The pre-swap reserved leaves are consumed; their chains go with them.
        let now = SystemTime::now();
        for stored in &old_entry.leaves {
            state.spent_leaf_ids.insert(stored.node.id.clone(), now);
            state.ancestors.remove(&stored.node.id);
        }

        // A refresh can store the swap's outputs before this update, and another
        // payment can reserve one from there. A change leaf that payment holds
        // stays with it. A leaf this reservation keeps is taken out of the pool
        // and out of any other reservation, as the SQL stores do by row.
        for leaf in change_leaves {
            if let Some(holder) = Self::update_reserved_leaf(state, leaf) {
                info!(
                    "leaf_lifecycle update_reservation: change leaf={} value={} reservation={} updated in reservation={} (skipped re-insert)",
                    leaf.id, leaf.value, reservation_id, holder
                );
                continue;
            }
            trace!(
                "leaf_lifecycle update_reservation: adding change leaf={} value={} reservation={}",
                leaf.id, leaf.value, reservation_id
            );
            state
                .leaves
                .insert(leaf.id.clone(), StoredLeaf::from_node(leaf, now));
        }
        for leaf in reserved_leaves {
            state.leaves.remove(&leaf.id);
            #[expect(
                clippy::iter_over_hash_type,
                reason = "removes the leaf from every reservation, so the order does not matter"
            )]
            for entry in state.leaves_reservations.values_mut() {
                entry.leaves.retain(|stored| stored.node.id != leaf.id);
            }
        }

        // Re-insert the reservation with updated leaves but same permit
        // Pending change is cleared since the swap completed
        let reserved: Vec<StoredLeaf> = reserved_leaves
            .iter()
            .map(|leaf| StoredLeaf::from_node(leaf, now))
            .collect();
        state.leaves_reservations.insert(
            reservation_id.clone(),
            ReservationEntry {
                leaves: reserved.clone(),
                purpose,
                permit,
                pending_change_amount: 0,
            },
        );

        let reserved_nodes: Vec<TreeNode> = reserved.iter().map(|s| s.node.clone()).collect();
        trace!(
            "Updated reservation {}: reserved {} leaves, added {} change leaves to pool",
            reservation_id,
            reserved_nodes.len(),
            change_leaves.len()
        );

        Ok(LeavesReservation::new(
            reserved_nodes,
            reservation_id.clone(),
        ))
    }

    /// Internal helper to reserve leaves (moves them from main pool to reservations).
    /// The permit is stored in the reservation entry and released when the entry is dropped.
    fn reserve_internal(
        state: &mut LeavesState,
        leaves: &[TreeNode],
        purpose: ReservationPurpose,
        permit: OwnedSemaphorePermit,
        pending_change_amount: u64,
    ) -> Result<LeavesReservationId, TreeServiceError> {
        if leaves.is_empty() {
            return Err(TreeServiceError::NonReservableLeaves);
        }
        for leaf in leaves {
            if !state.leaves.contains_key(&leaf.id) {
                return Err(TreeServiceError::NonReservableLeaves);
            }
        }
        let id = Uuid::now_v7().to_string();
        let stored_leaves: Vec<StoredLeaf> = leaves
            .iter()
            .filter_map(|leaf| state.leaves.remove(&leaf.id))
            .collect();
        for stored in &stored_leaves {
            trace!(
                "leaf_lifecycle reserve: leaf={} value={} reservation={} purpose={:?}",
                stored.node.id, stored.node.value, id, purpose
            );
        }
        state.leaves_reservations.insert(
            id.clone(),
            ReservationEntry {
                leaves: stored_leaves,
                purpose,
                permit,
                pending_change_amount,
            },
        );
        trace!("New leaves reservation {}: {:?}", id, leaves);
        Ok(id)
    }

    fn process_reserve_leaves_by_ids(
        state: &mut LeavesState,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
        permit: OwnedSemaphorePermit,
    ) -> Result<LeavesReservation, TreeServiceError> {
        let unique_ids: HashSet<&TreeNodeId> = leaf_ids.iter().collect();
        if leaf_ids.is_empty() || unique_ids.len() != leaf_ids.len() {
            return Err(TreeServiceError::NonReservableLeaves);
        }
        let mut selected = Vec::with_capacity(leaf_ids.len());
        for id in leaf_ids {
            let stored = state
                .leaves
                .get(id)
                .ok_or(TreeServiceError::NonReservableLeaves)?;
            // A leaf the operators no longer report cannot back a payment or a
            // swap, even though it still counts towards the balance.
            if stored.node.status != TreeNodeStatus::Available || stored.missing_from_operators {
                return Err(TreeServiceError::NonReservableLeaves);
            }
            selected.push(stored.node.clone());
        }
        let id = Self::reserve_internal(state, &selected, purpose, permit, 0)?;
        Ok(LeavesReservation::new(selected, id))
    }

    /// Sends a command to the processor and returns the response.
    async fn send_command<T>(
        &self,
        f: impl FnOnce(oneshot::Sender<Result<T, TreeServiceError>>) -> StoreCommand,
    ) -> Result<T, TreeServiceError> {
        let (response_tx, response_rx) = oneshot::channel();
        self.command_tx
            .send(f(response_tx))
            .await
            .map_err(|_| TreeServiceError::ProcessorShutdown)?;
        response_rx
            .await
            .map_err(|_| TreeServiceError::ProcessorShutdown)?
    }
}

impl Default for InMemoryTreeStore {
    fn default() -> Self {
        Self::new()
    }
}

#[macros::async_trait]
impl TreeStore for InMemoryTreeStore {
    async fn add_leaves(&self, leaves: &[TreeNode]) -> Result<(), TreeServiceError> {
        let leaves = leaves.to_vec();
        self.send_command(|tx| StoreCommand::AddLeaves {
            leaves,
            response_tx: tx,
        })
        .await
    }

    async fn store_ancestors(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        let pedigrees = pedigrees.to_vec();
        self.send_command(|tx| StoreCommand::StoreAncestors {
            pedigrees,
            response_tx: tx,
        })
        .await
    }

    async fn get_leaves(&self) -> Result<Leaves, TreeServiceError> {
        self.send_command(|tx| StoreCommand::GetLeaves { response_tx: tx })
            .await
    }

    async fn get_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        let statuses = statuses.to_vec();
        self.send_command(|tx| StoreCommand::GetLeavesWithStatus {
            statuses,
            response_tx: tx,
        })
        .await
    }

    async fn get_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError> {
        let leaf_ids = leaf_ids.to_vec();
        self.send_command(|tx| StoreCommand::GetExitChains {
            leaf_ids,
            response_tx: tx,
        })
        .await
    }

    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError> {
        self.send_command(|tx| StoreCommand::LeavesMissingExitChains { response_tx: tx })
            .await
    }

    async fn swap_reservation_ids(&self) -> Result<Vec<LeavesReservationId>, TreeServiceError> {
        self.send_command(|tx| StoreCommand::SwapReservationIds { response_tx: tx })
            .await
    }

    async fn set_leaves(
        &self,
        leaves: &[TreeNode],
        missing_operators_leaves: &[TreeNode],
        refresh_started_at: StoreInstant,
    ) -> Result<(), TreeServiceError> {
        let leaves = leaves.to_vec();
        let missing_operators_leaves = missing_operators_leaves.to_vec();
        self.send_command(|tx| StoreCommand::SetLeaves {
            leaves,
            missing_operators_leaves,
            refresh_started_at: refresh_started_at.to_system_time(),
            response_tx: tx,
        })
        .await
    }

    async fn cancel_reservation(
        &self,
        id: &LeavesReservationId,
        leaves_to_keep: &[TreeNode],
    ) -> Result<(), TreeServiceError> {
        let id = id.clone();
        let leaves_to_keep = leaves_to_keep.to_vec();
        self.send_command(|tx| StoreCommand::CancelReservation {
            id,
            leaves_to_keep,
            response_tx: tx,
        })
        .await
    }

    async fn finalize_reservation(
        &self,
        id: &LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError> {
        let id = id.clone();
        let new_leaves = new_leaves.map(<[TreeNode]>::to_vec);
        self.send_command(|tx| StoreCommand::FinalizeReservation {
            id,
            new_leaves,
            response_tx: tx,
        })
        .await
    }

    async fn try_reserve_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
    ) -> Result<ReserveResult, TreeServiceError> {
        // Acquire permit with timeout (waits if max_concurrent_reservations are already in use)
        let available_permits = self.reservation_semaphore.available_permits();
        trace!(
            "try_reserve_leaves: waiting for permit (available: {}/{})",
            available_permits, self.max_concurrent_reservations
        );

        let permit = platform_utils::tokio::time::timeout(
            self.reservation_timeout,
            self.reservation_semaphore.clone().acquire_owned(),
        )
        .await
        .map_err(|_| TreeServiceError::ResourceBusy {
            max_concurrent: self.max_concurrent_reservations,
            timeout: self.reservation_timeout,
        })?
        .map_err(|_| TreeServiceError::ProcessorShutdown)?;
        trace!("try_reserve_leaves: acquired permit");

        let target_amounts = target_amounts.cloned();
        self.send_command(|tx| StoreCommand::TryReserveLeaves {
            target_amounts,
            exact_only,
            purpose,
            permit,
            response_tx: tx,
        })
        .await
    }

    async fn try_reserve_leaves_by_ids(
        &self,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError> {
        let permit = platform_utils::tokio::time::timeout(
            self.reservation_timeout,
            self.reservation_semaphore.clone().acquire_owned(),
        )
        .await
        .map_err(|_| TreeServiceError::ResourceBusy {
            max_concurrent: self.max_concurrent_reservations,
            timeout: self.reservation_timeout,
        })?
        .map_err(|_| TreeServiceError::ProcessorShutdown)?;

        let leaf_ids = leaf_ids.to_vec();
        self.send_command(|tx| StoreCommand::ReserveLeavesByIds {
            leaf_ids,
            purpose,
            permit,
            response_tx: tx,
        })
        .await
    }

    async fn try_select_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError> {
        let target_amounts = target_amounts.cloned();
        self.send_command(|tx| StoreCommand::TrySelectLeaves {
            target_amounts,
            response_tx: tx,
        })
        .await
    }

    async fn read_clock(&self) -> Result<SystemTime, TreeServiceError> {
        Ok(SystemTime::now())
    }

    fn subscribe_balance_changes(&self) -> watch::Receiver<()> {
        self.balance_changed_rx.clone()
    }

    async fn update_reservation(
        &self,
        reservation_id: &LeavesReservationId,
        reserved_leaves: &[TreeNode],
        change_leaves: &[TreeNode],
    ) -> Result<LeavesReservation, TreeServiceError> {
        let reservation_id = reservation_id.clone();
        let reserved_leaves = reserved_leaves.to_vec();
        let change_leaves = change_leaves.to_vec();
        self.send_command(|tx| StoreCommand::UpdateReservation {
            reservation_id,
            reserved_leaves,
            change_leaves,
            response_tx: tx,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::tests as shared_tests;
    use macros::async_test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    // ==================== Shared tests ====================

    #[async_test_all]
    async fn test_new() {
        shared_tests::test_new(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_get_verified_leaf_keys() {
        shared_tests::test_get_verified_leaf_keys(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_get_leaves_with_status() {
        shared_tests::test_get_leaves_with_status(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_upsert_and_get_leaf() {
        shared_tests::test_upsert_and_get_leaf(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_get_exit_chains() {
        shared_tests::test_get_exit_chains(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_get_exit_chain_missing_ancestor() {
        shared_tests::test_get_exit_chain_missing_ancestor(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_incomplete_pedigree_still_spendable() {
        shared_tests::test_incomplete_pedigree_still_spendable(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_exit_chain_after_swap_update() {
        shared_tests::test_exit_chain_after_swap_update(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_exit_chain_after_cancel_reparent() {
        shared_tests::test_exit_chain_after_cancel_reparent(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_leaves_missing_exit_chains() {
        shared_tests::test_leaves_missing_exit_chains(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_swap_completion_reservation_ids() {
        shared_tests::test_swap_completion_reservation_ids(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_swap_completion_finalized_twice() {
        shared_tests::test_swap_completion_finalized_twice(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_swap_completion_finalized_after_cancel() {
        shared_tests::test_swap_completion_finalized_after_cancel(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_stored_chain_survives_refresh() {
        shared_tests::test_stored_chain_survives_refresh(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_stored_chain_survives_refresh_and_dies_with_its_leaf() {
        shared_tests::test_stored_chain_survives_refresh_and_dies_with_its_leaf(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_reparented_leaf_needs_its_chain_again() {
        shared_tests::test_reparented_leaf_needs_its_chain_again(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_node_update_in_place() {
        shared_tests::test_node_update_in_place(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_leaf_reparented_by_renewal() {
        shared_tests::test_leaf_reparented_by_renewal(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_ancestor_not_returned_as_leaf() {
        shared_tests::test_ancestor_not_returned_as_leaf(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_unshared_ancestor_deleted_with_leaf() {
        shared_tests::test_unshared_ancestor_deleted_with_leaf(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_shared_ancestor_survives_leaf_deletion() {
        shared_tests::test_shared_ancestor_survives_leaf_deletion(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_empty_pedigree_keeps_stored_chain() {
        shared_tests::test_empty_pedigree_keeps_stored_chain(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_stored_chain_replaces_previous() {
        shared_tests::test_stored_chain_replaces_previous(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_store_ancestors_backfills_chain() {
        shared_tests::test_store_ancestors_backfills_chain(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_store_ancestors_does_not_revive_spent_leaf() {
        shared_tests::test_store_ancestors_does_not_revive_spent_leaf(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_store_ancestors_for_absent_leaf() {
        shared_tests::test_store_ancestors_for_absent_leaf(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_add_leaves() {
        shared_tests::test_add_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_add_leaves_duplicate_ids() {
        shared_tests::test_add_leaves_duplicate_ids(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_add_leaves_clears_missing_from_operators() {
        shared_tests::test_add_leaves_clears_missing_from_operators(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_missing_from_operators_leaves_are_not_selectable() {
        shared_tests::test_missing_from_operators_leaves_are_not_selectable(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_missing_from_operators_leaf_not_available() {
        shared_tests::test_missing_from_operators_leaf_not_available(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_set_leaves() {
        shared_tests::test_set_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_across_chunk_boundary() {
        shared_tests::test_set_leaves_across_chunk_boundary(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_with_reservations() {
        shared_tests::test_set_leaves_with_reservations(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_preserves_reservations_for_in_flight_swaps() {
        shared_tests::test_set_leaves_preserves_reservations_for_in_flight_swaps(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_reserve_leaves() {
        shared_tests::test_reserve_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_reserve_leaves_by_ids() {
        shared_tests::test_reserve_leaves_by_ids(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_reserve_leaves_by_ids_preserves_order() {
        shared_tests::test_reserve_leaves_by_ids_preserves_order(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_reserve_leaves_by_ids_not_available() {
        shared_tests::test_reserve_leaves_by_ids_not_available(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_try_select_leaves() {
        shared_tests::test_try_select_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_cancel_reservation() {
        shared_tests::test_cancel_reservation(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_cancel_reservation_drops_unkept_leaves() {
        shared_tests::test_cancel_reservation_drops_unkept_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_cancel_reservation_drops_all_when_keep_empty() {
        shared_tests::test_cancel_reservation_drops_all_when_keep_empty(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_cancel_reservation_nonexistent() {
        shared_tests::test_cancel_reservation_nonexistent(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_cancel_reservation_nonexistent_keeps_leaves() {
        shared_tests::test_cancel_reservation_nonexistent_keeps_leaves(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_finalize_reservation() {
        shared_tests::test_finalize_reservation(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_finalize_reservation_nonexistent() {
        shared_tests::test_finalize_reservation_nonexistent(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_multiple_reservations() {
        shared_tests::test_multiple_reservations(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_reservation_ids_are_unique() {
        shared_tests::test_reservation_ids_are_unique(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_non_reservable_leaves() {
        shared_tests::test_non_reservable_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_reserve_leaves_empty() {
        shared_tests::test_reserve_leaves_empty(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_swap_reservation_included_in_balance() {
        shared_tests::test_swap_reservation_included_in_balance(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_payment_reservation_excluded_from_balance() {
        shared_tests::test_payment_reservation_excluded_from_balance(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_try_reserve_success() {
        shared_tests::test_try_reserve_success(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_try_reserve_insufficient_funds() {
        shared_tests::test_try_reserve_insufficient_funds(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_try_reserve_wait_for_pending() {
        shared_tests::test_try_reserve_wait_for_pending(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_try_reserve_fail_immediately_when_insufficient() {
        shared_tests::test_try_reserve_fail_immediately_when_insufficient(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_try_reserve_min_amount_with_leaves_above_individual_target() {
        shared_tests::test_try_reserve_min_amount_with_leaves_above_individual_target(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_try_reserve_min_amount_exact_denominations_above_individual() {
        shared_tests::test_try_reserve_min_amount_exact_denominations_above_individual(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_balance_change_notification() {
        shared_tests::test_balance_change_notification(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_pending_cleared_on_cancel() {
        shared_tests::test_pending_cleared_on_cancel(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_pending_cleared_on_finalize() {
        shared_tests::test_pending_cleared_on_finalize(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_notification_after_swap_with_exact_amount() {
        shared_tests::test_notification_after_swap_with_exact_amount(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_notification_on_pending_balance_change() {
        shared_tests::test_notification_on_pending_balance_change(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_spent_leaves_not_restored_by_set_leaves() {
        shared_tests::test_spent_leaves_not_restored_by_set_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_skips_chains_of_spent_leaves() {
        shared_tests::test_set_leaves_skips_chains_of_spent_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_spent_ids_cleaned_up_when_no_longer_in_refresh() {
        shared_tests::test_spent_ids_cleaned_up_when_no_longer_in_refresh(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_spent_marker_lasts_five_minutes() {
        shared_tests::test_spent_marker_lasts_five_minutes(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_add_leaves_not_deleted_by_set_leaves() {
        shared_tests::test_add_leaves_not_deleted_by_set_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_old_leaves_deleted_by_set_leaves() {
        // The shared test uses future_refresh_start() to ensure leaves added
        // "now" are treated as old relative to the refresh start.
        shared_tests::test_old_leaves_deleted_by_set_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_change_leaves_from_swap_protected() {
        shared_tests::test_change_leaves_from_swap_protected(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_finalize_with_new_leaves_protected() {
        shared_tests::test_finalize_with_new_leaves_protected(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_add_leaves_clears_spent_status() {
        shared_tests::test_add_leaves_clears_spent_status(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_skipped_during_active_swap() {
        shared_tests::test_set_leaves_skipped_during_active_swap(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_skipped_after_swap_completes_during_refresh() {
        shared_tests::test_set_leaves_skipped_after_swap_completes_during_refresh(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_set_leaves_proceeds_after_swap_when_refresh_starts_later() {
        shared_tests::test_set_leaves_proceeds_after_swap_when_refresh_starts_later(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_payment_reservation_does_not_block_set_leaves() {
        shared_tests::test_payment_reservation_does_not_block_set_leaves(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_update_reservation_basic() {
        shared_tests::test_update_reservation_basic(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_update_reservation_nonexistent() {
        shared_tests::test_update_reservation_nonexistent(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_update_reservation_clears_pending() {
        shared_tests::test_update_reservation_clears_pending(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_update_reservation_preserves_purpose() {
        shared_tests::test_update_reservation_preserves_purpose(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_model_traces() {
        shared_tests::test_model_traces(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_finalize_new_leaf_stays_reserved() {
        shared_tests::test_finalize_new_leaf_stays_reserved(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_update_reservation_change_stays_reserved() {
        shared_tests::test_update_reservation_change_stays_reserved(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_update_reservation_takes_leaf_from_pool() {
        shared_tests::test_update_reservation_takes_leaf_from_pool(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_update_reservation_takes_leaf_from_reservation() {
        shared_tests::test_update_reservation_takes_leaf_from_reservation(
            &InMemoryTreeStore::new(),
        )
        .await;
    }

    #[async_test_all]
    async fn test_cancel_keeps_leaf_another_reservation_holds() {
        shared_tests::test_cancel_keeps_leaf_another_reservation_holds(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_get_leaves_not_available() {
        shared_tests::test_get_leaves_not_available(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_get_leaves_missing_operators_filters_spent() {
        shared_tests::test_get_leaves_missing_operators_filters_spent(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_missing_operators_replaced_on_set_leaves() {
        shared_tests::test_missing_operators_replaced_on_set_leaves(&InMemoryTreeStore::new())
            .await;
    }

    #[async_test_all]
    async fn test_reserve_with_none_target_reserves_all() {
        shared_tests::test_reserve_with_none_target_reserves_all(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_reserve_skips_non_available_leaves() {
        shared_tests::test_reserve_skips_non_available_leaves(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_add_leaves_empty_slice() {
        shared_tests::test_add_leaves_empty_slice(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_full_payment_cycle() {
        shared_tests::test_full_payment_cycle(&InMemoryTreeStore::new()).await;
    }

    #[async_test_all]
    async fn test_set_leaves_replaces_fully() {
        shared_tests::test_set_leaves_replaces_fully(&InMemoryTreeStore::new()).await;
    }
}
