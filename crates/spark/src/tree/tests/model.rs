//! A test-only reference model of [`TreeStore`](crate::tree::TreeStore): what every
//! store does with its leaves, written as plain maps. [`generate_trace`] builds traces
//! of store calls from it, each step with the result and leaf buckets the model
//! expects, and [`replay_trace`] runs a trace on a store and compares. The committed
//! traces in `model/traces.json` are the cases every store runs; their format is in
//! `model/README.md`.
//!
//! Time is a counter: each call is one tick. A store compares times only against a
//! refresh start, and the replay waits so the store's clock reads every earlier
//! call before a start and every later one at or after it, so the two orders agree.

mod generate;
mod replay;
#[cfg(all(test, not(all(target_family = "wasm", target_os = "unknown"))))]
mod tests;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use generate::{Choices, RecordedChoices, SplitMix64, generate_trace};
pub use replay::{committed_traces, replay_model_traces, replay_trace};

use crate::tree::{
    LeafLike, TargetAmounts, TreeNodeStatus, select_leaves_by_minimum_amount,
    select_leaves_by_target_amounts,
};

/// A leaf as a trace gives it. A trace keeps one value per id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leaf {
    pub id: String,
    pub value: u64,
    #[serde(default = "available", skip_serializing_if = "is_available")]
    pub status: TreeNodeStatus,
}

fn available() -> TreeNodeStatus {
    TreeNodeStatus::Available
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_available(status: &TreeNodeStatus) -> bool {
    *status == TreeNodeStatus::Available
}

impl LeafLike for Leaf {
    type Id = String;
    fn leaf_id(&self) -> &String {
        &self.id
    }
    fn leaf_value(&self) -> u64 {
        self.value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Purpose {
    Payment,
    Swap,
}

/// `TargetAmounts` in the shape of `select_helper/vectors.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Target {
    AmountAndFee {
        amount_sats: u64,
        fee_sats: Option<u64>,
    },
    ExactDenominations {
        denominations: Vec<u64>,
    },
}

impl From<&Target> for TargetAmounts {
    fn from(target: &Target) -> Self {
        match target {
            Target::AmountAndFee {
                amount_sats,
                fee_sats,
            } => TargetAmounts::new_amount_and_fee(*amount_sats, *fee_sats),
            Target::ExactDenominations { denominations } => {
                TargetAmounts::new_exact_denominations(denominations.clone())
            }
        }
    }
}

/// One store call. `reservation` is the index of a successful reserve in the
/// trace, and `refresh_started_at` the index of a `ReadClock`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Command {
    AddLeaves {
        leaves: Vec<Leaf>,
    },
    /// `TreeStore::now`, kept as a refresh start for a later `SetLeaves`.
    ReadClock,
    SetLeaves {
        leaves: Vec<Leaf>,
        missing_from_operators: Vec<Leaf>,
        refresh_started_at: usize,
    },
    Reserve {
        target: Option<Target>,
        exact_only: bool,
        purpose: Purpose,
    },
    ReserveByIds {
        ids: Vec<String>,
        purpose: Purpose,
    },
    Cancel {
        reservation: usize,
        leaves_to_keep: Vec<Leaf>,
    },
    Finalize {
        reservation: usize,
        new_leaves: Option<Vec<Leaf>>,
    },
    UpdateReservation {
        reservation: usize,
        reserved_leaves: Vec<Leaf>,
        change_leaves: Vec<Leaf>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind {
    NonReservableLeaves,
    Other,
}

/// What a call returned. `Reserved` holds the reservation's leaf ids, sorted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Outcome {
    Ok,
    Reserved {
        leaves: Vec<String>,
    },
    InsufficientFunds,
    WaitForPending {
        needed: u64,
        available: u64,
        pending: u64,
    },
    Error {
        kind: ErrorKind,
    },
}

/// The buckets of `TreeStore::get_leaves` as sorted ids, and
/// `TreeStore::get_available_balance`.
/// An empty bucket is left out of the JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_from_operators: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_available: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reserved_for_payment: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reserved_for_swap: Vec<String>,
    pub balance: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub command: Command,
    pub result: Outcome,
    pub state: Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trace {
    pub name: String,
    pub steps: Vec<Step>,
}

impl Trace {
    /// The steps as JSON lines, to read a failing case.
    pub fn describe(&self) -> String {
        self.steps
            .iter()
            .map(|step| serde_json::to_string(step).expect("a step serializes"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traces {
    pub traces: Vec<Trace>,
}

type Tick = u64;

#[derive(Clone, Debug)]
struct Pooled {
    leaf: Leaf,
    missing_from_operators: bool,
    added_at: Tick,
}

#[derive(Clone, Debug)]
struct Reservation {
    purpose: Purpose,
    leaves: BTreeMap<String, Leaf>,
    pending_change: u64,
}

/// The state every store keeps for its leaves. A leaf is in the pool or in one
/// reservation. A spent marker keeps a refresh that started before the spend from
/// bringing the leaf back, and outlives every refresh of a run: the stores drop
/// one 5 minutes before a refresh start, which no run reaches.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pool: BTreeMap<String, Pooled>,
    /// By trace index; `None` once finalized or cancelled.
    reservations: Vec<Option<Reservation>>,
    spent: BTreeMap<String, Tick>,
    last_swap_completed: Option<Tick>,
    readings: Vec<Tick>,
    clock: Tick,
}

impl Model {
    pub fn apply(&mut self, command: &Command) -> Outcome {
        self.clock += 1;
        let now = self.clock;
        match command {
            Command::AddLeaves { leaves } => {
                for leaf in leaves {
                    self.spent.remove(&leaf.id);
                    if !self.update_reserved(leaf) {
                        self.put_in_pool(leaf, false, now);
                    }
                }
                Outcome::Ok
            }
            Command::ReadClock => {
                self.readings.push(now);
                Outcome::Ok
            }
            Command::SetLeaves {
                leaves,
                missing_from_operators,
                refresh_started_at,
            } => {
                self.set_leaves(leaves, missing_from_operators, *refresh_started_at, now);
                Outcome::Ok
            }
            Command::Reserve {
                target,
                exact_only,
                purpose,
            } => self.reserve(target.as_ref(), *exact_only, *purpose),
            Command::ReserveByIds { ids, purpose } => self.reserve_by_ids(ids, *purpose),
            Command::Cancel {
                reservation,
                leaves_to_keep,
            } => {
                self.take_reservation(*reservation);
                for leaf in leaves_to_keep {
                    if !self.update_reserved(leaf) {
                        self.put_in_pool(leaf, false, now);
                    }
                }
                Outcome::Ok
            }
            Command::Finalize {
                reservation,
                new_leaves,
            } => {
                if let Some(finalized) = self.take_reservation(*reservation) {
                    for id in finalized.leaves.keys() {
                        self.spent.insert(id.clone(), now);
                    }
                    if finalized.purpose == Purpose::Swap && new_leaves.is_some() {
                        self.last_swap_completed = Some(now);
                    }
                }
                for leaf in new_leaves.iter().flatten() {
                    if !self.update_reserved(leaf) {
                        self.put_in_pool(leaf, false, now);
                    }
                }
                Outcome::Ok
            }
            Command::UpdateReservation {
                reservation,
                reserved_leaves,
                change_leaves,
            } => self.update_reservation(*reservation, reserved_leaves, change_leaves, now),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (id, pooled) in &self.pool {
            let bucket = if pooled.leaf.status != TreeNodeStatus::Available {
                &mut snapshot.not_available
            } else if pooled.missing_from_operators {
                &mut snapshot.missing_from_operators
            } else {
                &mut snapshot.available
            };
            bucket.push(id.clone());
            if pooled.leaf.status == TreeNodeStatus::Available {
                snapshot.balance += pooled.leaf.value;
            }
        }
        for reservation in self.reservations.iter().flatten() {
            let bucket = match reservation.purpose {
                Purpose::Payment => &mut snapshot.reserved_for_payment,
                Purpose::Swap => {
                    snapshot.balance += reservation.leaves.values().map(|l| l.value).sum::<u64>();
                    &mut snapshot.reserved_for_swap
                }
            };
            bucket.extend(reservation.leaves.keys().cloned());
        }
        snapshot.reserved_for_payment.sort();
        snapshot.reserved_for_swap.sort();
        snapshot
    }

    /// Whether every store reserves the same leaves for this call. Which of several
    /// leaves of one value a selection takes, and what the minimum-amount fallback
    /// takes, depend on the order a store reads its pool in.
    pub fn reserve_is_unique(&self, target: Option<&Target>, exact_only: bool) -> bool {
        let selectable = self.selectable();
        let amounts = target.map(TargetAmounts::from);
        match select_leaves_by_target_amounts(&selectable, amounts.as_ref()) {
            Ok(selected) => {
                let selected: Vec<&Leaf> = selected
                    .amount_leaves
                    .iter()
                    .chain(selected.fee_leaves.iter().flatten())
                    .collect();
                selected.iter().all(|leaf| {
                    selected.iter().filter(|l| l.value == leaf.value).count()
                        == selectable.iter().filter(|l| l.value == leaf.value).count()
                })
            }
            Err(_) if !exact_only => {
                let total = amounts.as_ref().map_or(0, TargetAmounts::total_sats);
                match select_leaves_by_minimum_amount(&selectable, total) {
                    Ok(Some(_)) => minimum_selections(&selectable, total) == 1,
                    _ => true,
                }
            }
            Err(_) => true,
        }
    }

    /// Leaves selection draws from, by id.
    pub fn selectable(&self) -> Vec<Leaf> {
        self.pool
            .values()
            .filter(|p| p.leaf.status == TreeNodeStatus::Available && !p.missing_from_operators)
            .map(|p| p.leaf.clone())
            .collect()
    }

    /// The leaves an open reservation holds, by id.
    pub fn reservation_leaves(&self, index: usize) -> Option<Vec<Leaf>> {
        self.reservations
            .get(index)?
            .as_ref()
            .map(|r| r.leaves.values().cloned().collect())
    }

    pub fn reservation_count(&self) -> usize {
        self.reservations.len()
    }

    /// Panics when the model breaks its own rules: a leaf held twice, or a pooled
    /// leaf whose spent marker is newer than its return to the pool.
    pub fn check_invariants(&self) {
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for id in self.pool.keys() {
            seen.insert(id, "the pool");
        }
        for reservation in self.reservations.iter().flatten() {
            for id in reservation.leaves.keys() {
                if let Some(other) = seen.insert(id, "a reservation") {
                    panic!("leaf {id} is in {other} and in a reservation");
                }
            }
        }
        for (id, pooled) in &self.pool {
            if let Some(spent_at) = self.spent.get(id) {
                assert!(
                    pooled.added_at > *spent_at,
                    "pooled leaf {id} was spent after it was added"
                );
            }
        }
    }

    fn set_leaves(&mut self, leaves: &[Leaf], missing: &[Leaf], reading: usize, now: Tick) {
        let started = self.readings[reading];
        let swap_open = self
            .reservations
            .iter()
            .flatten()
            .any(|r| r.purpose == Purpose::Swap);
        if swap_open || self.last_swap_completed.is_some_and(|t| t >= started) {
            return;
        }
        self.pool.retain(|_, p| p.added_at >= started);
        for (leaf, missing_from_operators) in leaves
            .iter()
            .map(|l| (l, false))
            .chain(missing.iter().map(|l| (l, true)))
        {
            if self.spent.get(&leaf.id).is_some_and(|t| *t >= started) {
                continue;
            }
            if !self.update_reserved(leaf) {
                self.put_in_pool(leaf, missing_from_operators, now);
            }
        }
    }

    fn reserve(&mut self, target: Option<&Target>, exact_only: bool, purpose: Purpose) -> Outcome {
        let selectable = self.selectable();
        let available: u64 = selectable.iter().map(|l| l.value).sum();
        let pending: u64 = self
            .reservations
            .iter()
            .flatten()
            .map(|r| r.pending_change)
            .sum();
        let amounts = target.map(TargetAmounts::from);
        let total = amounts.as_ref().map_or(0, TargetAmounts::total_sats);
        match select_leaves_by_target_amounts(&selectable, amounts.as_ref()) {
            Ok(selected) => {
                let leaves: Vec<Leaf> = selected
                    .amount_leaves
                    .into_iter()
                    .chain(selected.fee_leaves.into_iter().flatten())
                    .collect();
                return self.make_reservation(leaves, purpose, 0);
            }
            Err(_) if !exact_only => {
                if let Ok(Some(leaves)) = select_leaves_by_minimum_amount(&selectable, total) {
                    let sum: u64 = leaves.iter().map(|l| l.value).sum();
                    return self.make_reservation(leaves, purpose, sum - total);
                }
            }
            Err(_) => {}
        }
        if available + pending >= total {
            Outcome::WaitForPending {
                needed: total,
                available,
                pending,
            }
        } else {
            Outcome::InsufficientFunds
        }
    }

    fn reserve_by_ids(&mut self, ids: &[String], purpose: Purpose) -> Outcome {
        let mut leaves = Vec::new();
        for id in ids {
            let reservable = self.pool.get(id).filter(|p| {
                p.leaf.status == TreeNodeStatus::Available && !p.missing_from_operators
            });
            match reservable {
                Some(p) if !leaves.iter().any(|l: &Leaf| &l.id == id) => {
                    leaves.push(p.leaf.clone());
                }
                _ => {
                    return Outcome::Error {
                        kind: ErrorKind::NonReservableLeaves,
                    };
                }
            }
        }
        self.make_reservation(leaves, purpose, 0)
    }

    fn make_reservation(&mut self, leaves: Vec<Leaf>, purpose: Purpose, pending: u64) -> Outcome {
        if leaves.is_empty() {
            return Outcome::Error {
                kind: ErrorKind::NonReservableLeaves,
            };
        }
        for leaf in &leaves {
            self.pool.remove(&leaf.id);
        }
        let leaves: BTreeMap<String, Leaf> =
            leaves.into_iter().map(|l| (l.id.clone(), l)).collect();
        let ids = leaves.keys().cloned().collect();
        self.reservations.push(Some(Reservation {
            purpose,
            leaves,
            pending_change: pending,
        }));
        Outcome::Reserved { leaves: ids }
    }

    fn update_reservation(
        &mut self,
        index: usize,
        reserved: &[Leaf],
        change: &[Leaf],
        now: Tick,
    ) -> Outcome {
        let Some(old) = self.take_reservation(index) else {
            return Outcome::Error {
                kind: ErrorKind::Other,
            };
        };
        for id in old.leaves.keys() {
            self.spent.insert(id.clone(), now);
        }
        for leaf in change {
            if !self.update_reserved(leaf) {
                self.put_in_pool(leaf, false, now);
            }
        }
        for leaf in reserved {
            self.pool.remove(&leaf.id);
            for other in self.reservations.iter_mut().flatten() {
                other.leaves.remove(&leaf.id);
            }
        }
        let leaves: BTreeMap<String, Leaf> =
            reserved.iter().map(|l| (l.id.clone(), l.clone())).collect();
        let ids = leaves.keys().cloned().collect();
        self.reservations[index] = Some(Reservation {
            purpose: old.purpose,
            leaves,
            pending_change: 0,
        });
        Outcome::Reserved { leaves: ids }
    }

    fn take_reservation(&mut self, index: usize) -> Option<Reservation> {
        self.reservations.get_mut(index).and_then(Option::take)
    }

    /// Writes `leaf` over the copy an open reservation holds. A held leaf stays
    /// with its reservation whatever call writes it.
    fn update_reserved(&mut self, leaf: &Leaf) -> bool {
        for reservation in self.reservations.iter_mut().flatten() {
            if let Some(held) = reservation.leaves.get_mut(&leaf.id) {
                *held = leaf.clone();
                return true;
            }
        }
        false
    }

    fn put_in_pool(&mut self, leaf: &Leaf, missing_from_operators: bool, now: Tick) {
        self.pool.insert(
            leaf.id.clone(),
            Pooled {
                leaf: leaf.clone(),
                missing_from_operators,
                added_at: now,
            },
        );
    }
}

/// How many sets of `leaves` the minimum-amount fallback can return for `target`:
/// it takes leaves in the store's order until they reach the target, so any set
/// reaching it that falls short without its largest leaf. Counts up to 2.
fn minimum_selections(leaves: &[Leaf], target: u64) -> usize {
    if leaves.len() > 12 {
        return 2;
    }
    let mut count = 0;
    for mask in 1u32..(1 << leaves.len()) {
        let picked = leaves
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, l)| l.value);
        let (sum, max) = picked.fold((0u64, 0u64), |(s, m), v| (s + v, m.max(v)));
        if sum >= target && sum - max < target {
            count += 1;
            if count > 1 {
                break;
            }
        }
    }
    count
}
