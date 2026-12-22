//! Runs traces on a store and compares every step with the model's result and
//! leaf buckets.

use std::time::Duration;

use crate::utils::store_clock::StoreInstant;

use super::{Command, ErrorKind, Leaf, Outcome, Purpose, Snapshot, Target, Trace, Traces};
use crate::tree::tests::create_test_tree_node;
use crate::tree::{
    Leaves, LeavesReservation, LeavesReservationId, ReservationPurpose, ReserveResult,
    TargetAmounts, TreeNode, TreeNodeId, TreeServiceError, TreeStore,
};

const TRACES: &str = include_str!("traces.json");

pub fn committed_traces() -> Traces {
    serde_json::from_str(TRACES).expect("model/traces.json parses")
}

/// Runs every trace in `model/traces.json` on `store`, one after another. Each
/// trace uses its own leaf ids and ends with an empty store, so one store runs
/// them all.
pub async fn replay_model_traces(store: &dyn TreeStore) {
    for trace in committed_traces().traces {
        if let Err(e) = replay_trace(store, &trace).await {
            panic!("trace \"{}\": {e}", trace.name);
        }
    }
}

/// Runs `trace` on `store`, stopping at the first step whose result or buckets
/// differ from the model's.
pub async fn replay_trace(store: &dyn TreeStore, trace: &Trace) -> Result<(), String> {
    let mut replay = Replay {
        store,
        reservations: Vec::new(),
        readings: Vec::new(),
    };
    for (n, step) in trace.steps.iter().enumerate() {
        let result = replay.run(&step.command).await;
        if result != step.result {
            return Err(format!(
                "step {n}, {:?}: the store returned {result:?}, the model {:?}",
                step.command, step.result
            ));
        }
        let state = read_state(store)
            .await
            .map_err(|e| format!("step {n}, {:?}: {e}", step.command))?;
        if state != step.state {
            return Err(format!(
                "step {n}, {:?}: the store holds {state:?}, the model {:?}",
                step.command, step.state
            ));
        }
    }
    Ok(())
}

struct Replay<'a> {
    store: &'a dyn TreeStore,
    /// The store's id for each reservation the trace made, in order.
    reservations: Vec<LeavesReservationId>,
    readings: Vec<StoreInstant>,
}

impl Replay<'_> {
    async fn run(&mut self, command: &Command) -> Outcome {
        let store = self.store;
        match command {
            Command::AddLeaves { leaves } => done(store.add_leaves(&nodes(leaves)).await),
            Command::ReadClock => match read_clock(store).await {
                Ok(reading) => {
                    self.readings.push(reading);
                    Outcome::Ok
                }
                Err(e) => error(&e),
            },
            Command::SetLeaves {
                leaves,
                missing_from_operators,
                refresh_started_at,
            } => {
                let started = self.readings[*refresh_started_at];
                done(
                    store
                        .set_leaves(&nodes(leaves), &nodes(missing_from_operators), started)
                        .await,
                )
            }
            Command::Reserve {
                target,
                exact_only,
                purpose,
            } => self.reserve(target.as_ref(), *exact_only, *purpose).await,
            Command::ReserveByIds { ids, purpose } => {
                let ids: Vec<TreeNodeId> = ids.iter().map(|id| node_id(id)).collect();
                match store
                    .try_reserve_leaves_by_ids(&ids, reservation_purpose(*purpose))
                    .await
                {
                    Ok(reservation) => self.reserved(reservation),
                    Err(e) => error(&e),
                }
            }
            Command::Cancel {
                reservation,
                leaves_to_keep,
            } => done(
                store
                    .cancel_reservation(&self.reservations[*reservation], &nodes(leaves_to_keep))
                    .await,
            ),
            Command::Finalize {
                reservation,
                new_leaves,
            } => {
                let new_leaves = new_leaves.as_deref().map(nodes);
                done(
                    store
                        .finalize_reservation(
                            &self.reservations[*reservation],
                            new_leaves.as_deref(),
                        )
                        .await,
                )
            }
            Command::UpdateReservation {
                reservation,
                reserved_leaves,
                change_leaves,
            } => match store
                .update_reservation(
                    &self.reservations[*reservation],
                    &nodes(reserved_leaves),
                    &nodes(change_leaves),
                )
                .await
            {
                Ok(updated) => Outcome::Reserved {
                    leaves: sorted_ids(&updated.leaves),
                },
                Err(e) => error(&e),
            },
        }
    }

    async fn reserve(
        &mut self,
        target: Option<&Target>,
        exact_only: bool,
        purpose: Purpose,
    ) -> Outcome {
        let amounts = target.map(TargetAmounts::from);
        match self
            .store
            .try_reserve_leaves(amounts.as_ref(), exact_only, reservation_purpose(purpose))
            .await
        {
            Ok(ReserveResult::Success(reservation)) => self.reserved(reservation),
            Ok(ReserveResult::InsufficientFunds) => Outcome::InsufficientFunds,
            Ok(ReserveResult::WaitForPending {
                needed,
                available,
                pending,
            }) => Outcome::WaitForPending {
                needed,
                available,
                pending,
            },
            Err(e) => error(&e),
        }
    }

    fn reserved(&mut self, reservation: LeavesReservation) -> Outcome {
        self.reservations.push(reservation.id);
        Outcome::Reserved {
            leaves: sorted_ids(&reservation.leaves),
        }
    }
}

/// A refresh start between the calls before it and the calls after it: later
/// than the store's clock now, and passed by it before this returns. Stores that
/// keep milliseconds see the same order.
async fn read_clock(store: &dyn TreeStore) -> Result<StoreInstant, TreeServiceError> {
    let reading = store
        .now()
        .await?
        .checked_add(Duration::from_millis(1))
        .ok_or_else(|| TreeServiceError::Generic("clock overflow".to_string()))?;
    while store.now().await? < reading {
        platform_utils::tokio::time::sleep(Duration::from_millis(1)).await;
    }
    Ok(reading)
}

async fn read_state(store: &dyn TreeStore) -> Result<Snapshot, String> {
    let leaves: Leaves = store
        .get_leaves()
        .await
        .map_err(|e| format!("get_leaves failed: {e}"))?;
    let balance = store
        .get_available_balance()
        .await
        .map_err(|e| format!("get_available_balance failed: {e}"))?;
    if balance != leaves.balance() {
        return Err(format!(
            "get_available_balance is {balance}, and the buckets of get_leaves sum to {}",
            leaves.balance()
        ));
    }
    let snapshot = Snapshot {
        available: sorted_ids(&leaves.available),
        missing_from_operators: sorted_ids(&leaves.available_missing_from_operators),
        not_available: sorted_ids(&leaves.not_available),
        reserved_for_payment: sorted_ids(&leaves.reserved_for_payment),
        reserved_for_swap: sorted_ids(&leaves.reserved_for_swap),
        balance,
    };
    let count = snapshot.available.len()
        + snapshot.missing_from_operators.len()
        + snapshot.not_available.len()
        + snapshot.reserved_for_payment.len()
        + snapshot.reserved_for_swap.len();
    if leaves.leaf_ids().len() != count {
        return Err(format!("a leaf is in two buckets: {snapshot:?}"));
    }
    Ok(snapshot)
}

fn done(result: Result<(), TreeServiceError>) -> Outcome {
    match result {
        Ok(()) => Outcome::Ok,
        Err(e) => error(&e),
    }
}

fn error(e: &TreeServiceError) -> Outcome {
    let kind = if matches!(e, TreeServiceError::NonReservableLeaves) {
        ErrorKind::NonReservableLeaves
    } else {
        ErrorKind::Other
    };
    Outcome::Error { kind }
}

fn reservation_purpose(purpose: Purpose) -> ReservationPurpose {
    match purpose {
        Purpose::Payment => ReservationPurpose::Payment,
        Purpose::Swap => ReservationPurpose::Swap,
    }
}

fn node_id(id: &str) -> TreeNodeId {
    id.parse().expect("a trace leaf id is not empty")
}

fn nodes(leaves: &[Leaf]) -> Vec<TreeNode> {
    leaves
        .iter()
        .map(|leaf| {
            let mut node = create_test_tree_node(&leaf.id, leaf.value);
            node.status = leaf.status;
            node
        })
        .collect()
}

fn sorted_ids(leaves: &[TreeNode]) -> Vec<String> {
    let mut ids: Vec<String> = leaves.iter().map(|l| l.id.to_string()).collect();
    ids.sort();
    ids
}
