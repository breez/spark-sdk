//! Builds traces a wallet could produce: payments, swaps, incoming leaves and
//! refreshes interleaved in any order, against a record of what the operators
//! hold. A refresh reports that record as it was when the refresh started, and
//! may land after later refreshes, since nothing serializes them.

use std::collections::BTreeMap;

use super::{Command, Leaf, Model, Outcome, Purpose, Step, Target, Trace};
use crate::tree::TreeNodeStatus;

/// The random decisions a trace is built from.
pub trait Choices {
    /// A number below `n`, which is at least 1.
    fn pick(&mut self, n: usize) -> usize;

    /// Whether the decisions have run out, which ends the trace.
    fn exhausted(&self) -> bool {
        false
    }
}

/// `SplitMix64`, written out so the committed traces depend on no rand version
/// and draw the same numbers on a 32-bit host.
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }
}

impl Choices for SplitMix64 {
    fn pick(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        let n = u64::try_from(n).unwrap_or(u64::MAX);
        usize::try_from(z % n).expect("below n, which is a usize")
    }
}

/// Decisions from a list, as a property test draws it. A shorter list or smaller
/// numbers make a simpler trace, so a failing case shrinks to a short one.
pub struct RecordedChoices {
    values: Vec<u32>,
    next: usize,
}

impl RecordedChoices {
    pub fn new(values: Vec<u32>) -> Self {
        Self { values, next: 0 }
    }
}

impl Choices for RecordedChoices {
    fn pick(&mut self, n: usize) -> usize {
        let value = self.values.get(self.next).copied().unwrap_or(0);
        self.next += 1;
        usize::try_from(value).unwrap_or(usize::MAX) % n
    }

    fn exhausted(&self) -> bool {
        self.next >= self.values.len()
    }
}

/// A trace of up to `max_steps` calls before the teardown, which closes every
/// reservation and applies an empty refresh. Leaf ids start with `prefix`, so
/// traces with different prefixes can run on one store in turn.
pub fn generate_trace(
    name: &str,
    prefix: &str,
    choices: &mut impl Choices,
    max_steps: usize,
) -> Trace {
    let mut generator = Generator {
        choices,
        prefix: prefix.to_string(),
        model: Model::default(),
        steps: Vec::new(),
        next_id: 0,
        held: BTreeMap::new(),
        returnable: Vec::new(),
        flows: Vec::new(),
        refreshes: Vec::new(),
        readings: 0,
    };
    let mut attempts = 0;
    while generator.steps.len() < max_steps
        && !generator.choices.exhausted()
        && attempts < max_steps * 10
    {
        attempts += 1;
        generator.act();
    }
    generator.teardown();
    Trace {
        name: name.to_string(),
        steps: generator.steps,
    }
}

const MAX_HELD: usize = 12;
const MAX_FLOWS: usize = 5;
const MAX_REFRESHES: usize = 4;

/// A reservation as its caller sees it.
struct Flow {
    reservation: usize,
    /// The leaves the store returned for it, which another reservation's update
    /// can since have taken.
    view: Vec<Leaf>,
    purpose: Purpose,
    /// What a payment sends. A reservation worth more needs a swap first.
    amount: u64,
    stage: Stage,
}

enum Stage {
    Reserved,
    /// The operators swapped the reserved leaves, and the store has not been told.
    Swapped {
        reserved: Vec<Leaf>,
        change: Vec<Leaf>,
    },
    /// The operators sent the leaves, and the store has not been told.
    Paid,
}

/// A refresh that read the operators' leaves and has not reached the store.
struct Refresh {
    reading: usize,
    leaves: Vec<Leaf>,
    missing_from_operators: Vec<Leaf>,
}

struct Generator<'a, C: Choices> {
    choices: &'a mut C,
    prefix: String,
    model: Model,
    steps: Vec<Step>,
    next_id: usize,
    /// What the operators hold for the wallet.
    held: BTreeMap<String, Leaf>,
    /// Leaves the wallet sent, which can be sent back to it.
    returnable: Vec<Leaf>,
    flows: Vec<Flow>,
    refreshes: Vec<Refresh>,
    readings: usize,
}

impl<C: Choices> Generator<'_, C> {
    fn act(&mut self) {
        match self.choices.pick(16) {
            0 | 1 => self.receive(),
            2..=4 => self.start_payment(),
            5 => self.start_swap(),
            6..=8 => self.advance(),
            9 => self.fail(),
            10 | 11 => self.start_refresh(),
            12 | 13 => self.apply_refresh(),
            14 => self.change_status(),
            _ => {
                if self.choices.pick(4) == 0 {
                    self.update_closed_reservation();
                } else {
                    self.receive_back();
                }
            }
        }
    }

    fn emit(&mut self, command: Command) -> Outcome {
        let result = self.model.apply(&command);
        self.model.check_invariants();
        self.steps.push(Step {
            command,
            result: result.clone(),
            state: self.model.snapshot(),
        });
        result
    }

    /// A number in `0..n`.
    fn below(&mut self, n: u64) -> u64 {
        let picked = self.choices.pick(usize::try_from(n).unwrap_or(usize::MAX));
        u64::try_from(picked).unwrap_or(u64::MAX)
    }

    fn value(&mut self) -> u64 {
        if self.choices.pick(6) == 0 {
            1 + self.below(3_000)
        } else {
            1 << self.choices.pick(12)
        }
    }

    fn fresh_leaf(&mut self, value: u64) -> Leaf {
        self.next_id += 1;
        Leaf {
            id: format!("{}{}", self.prefix, self.next_id),
            value,
            status: TreeNodeStatus::Available,
        }
    }

    /// Fresh leaves of `amount` in power-of-two denominations, as a swap makes.
    fn split(&mut self, amount: u64) -> Vec<Leaf> {
        (0..64)
            .map(|bit| 1u64 << bit)
            .filter(|denomination| amount & denomination != 0)
            .map(|denomination| self.fresh_leaf(denomination))
            .collect()
    }

    fn subset<T: Clone>(&mut self, items: &[T]) -> Vec<T> {
        items
            .iter()
            .filter(|_| self.choices.pick(2) == 0)
            .cloned()
            .collect()
    }

    fn receive(&mut self) {
        if self.held.len() >= MAX_HELD {
            return;
        }
        let count = 1 + self.choices.pick(2);
        let mut leaves = Vec::new();
        for _ in 0..count {
            let value = self.value();
            leaves.push(self.fresh_leaf(value));
        }
        for leaf in &leaves {
            self.held.insert(leaf.id.clone(), leaf.clone());
        }
        // A leaf the wallet has not claimed reaches the store with a refresh.
        if self.choices.pick(4) != 0 {
            self.emit(Command::AddLeaves { leaves });
        }
    }

    fn receive_back(&mut self) {
        if self.returnable.is_empty() || self.held.len() >= MAX_HELD {
            return;
        }
        let index = self.choices.pick(self.returnable.len());
        let leaf = self.returnable.remove(index);
        self.held.insert(leaf.id.clone(), leaf.clone());
        self.emit(Command::AddLeaves { leaves: vec![leaf] });
    }

    fn start_payment(&mut self) {
        if self.flows.len() >= MAX_FLOWS {
            return;
        }
        let selectable = self.model.selectable();
        // Mostly payments there are leaves for, and now and then one that fails.
        if selectable.is_empty() && self.choices.pick(4) != 0 {
            return;
        }
        let values: Vec<u64> = selectable.iter().map(|l| l.value).collect();
        let total: u64 = values.iter().sum();
        let target = match self.choices.pick(6) {
            0..=2 => {
                // Disjoint sets of leaves for the amount and the fee, so most of
                // these have an exact selection.
                let (mut amount_sats, mut fee_sats) = (0, 0);
                for value in &values {
                    match self.choices.pick(6) {
                        0..=2 => amount_sats += value,
                        3 => fee_sats += value,
                        _ => {}
                    }
                }
                Target::AmountAndFee {
                    amount_sats: amount_sats.max(1),
                    fee_sats: (fee_sats > 0 && self.choices.pick(2) == 0).then_some(fee_sats),
                }
            }
            3 => Target::AmountAndFee {
                amount_sats: 1 + self.below(total + 2_000),
                fee_sats: None,
            },
            4 => {
                let mut denominations = self.subset(&values);
                if denominations.is_empty() {
                    denominations.push(self.value());
                }
                Target::ExactDenominations { denominations }
            }
            _ => Target::AmountAndFee {
                amount_sats: total + 1 + self.below(4_000),
                fee_sats: None,
            },
        };
        let exact_only = self.choices.pick(3) == 0;
        let amount = match &target {
            Target::AmountAndFee {
                amount_sats,
                fee_sats,
            } => {
                // amount: a target without a fee costs only its amount.
                amount_sats + fee_sats.unwrap_or(0)
            }
            Target::ExactDenominations { denominations } => denominations.iter().sum(),
        };
        if self.model.reserve_is_unique(Some(&target), exact_only) {
            let result = self.emit(Command::Reserve {
                target: Some(target),
                exact_only,
                purpose: Purpose::Payment,
            });
            self.track(&result, Purpose::Payment, Some(amount));
        } else {
            self.reserve_by_ids(Purpose::Payment);
        }
    }

    fn start_swap(&mut self) {
        if self.flows.len() >= MAX_FLOWS
            || (self.model.selectable().is_empty() && self.choices.pick(4) != 0)
        {
            return;
        }
        if self.choices.pick(3) == 0 {
            let result = self.emit(Command::Reserve {
                target: None,
                exact_only: false,
                purpose: Purpose::Swap,
            });
            self.track(&result, Purpose::Swap, None);
        } else {
            self.reserve_by_ids(Purpose::Swap);
        }
    }

    /// Reserves chosen leaves, now and then with one the store must refuse.
    fn reserve_by_ids(&mut self, purpose: Purpose) {
        let selectable = self.model.selectable();
        let mut ids: Vec<String> = self.subset(&selectable).into_iter().map(|l| l.id).collect();
        if ids.is_empty() && !selectable.is_empty() {
            ids.push(selectable[self.choices.pick(selectable.len())].id.clone());
        }
        if self.choices.pick(6) == 0 {
            let snapshot = self.model.snapshot();
            let refused: Vec<String> = snapshot
                .missing_from_operators
                .into_iter()
                .chain(snapshot.not_available)
                .chain(snapshot.reserved_for_payment)
                .chain(snapshot.reserved_for_swap)
                .chain(self.returnable.iter().map(|l| l.id.clone()))
                .chain(ids.first().cloned())
                .collect();
            if !refused.is_empty() {
                let index = self.choices.pick(refused.len());
                ids.push(refused[index].clone());
            }
        }
        if ids.is_empty() {
            return;
        }
        let result = self.emit(Command::ReserveByIds { ids, purpose });
        // A payment can send less than it reserved, and then swaps first.
        let amount = if matches!(result, Outcome::Reserved { .. })
            && purpose == Purpose::Payment
            && self.choices.pick(2) == 0
        {
            let reserved: u64 = self
                .model
                .reservation_leaves(self.model.reservation_count() - 1)
                .unwrap_or_default()
                .iter()
                .map(|l| l.value)
                .sum();
            Some(1 + self.below(reserved))
        } else {
            None
        };
        self.track(&result, purpose, amount);
    }

    /// Starts a flow for a reservation the store made. A payment of `None` sends
    /// all it reserved.
    fn track(&mut self, result: &Outcome, purpose: Purpose, amount: Option<u64>) {
        if !matches!(result, Outcome::Reserved { .. }) {
            return;
        }
        let reservation = self.model.reservation_count() - 1;
        let view = self
            .model
            .reservation_leaves(reservation)
            .expect("a reservation the model just made");
        let reserved: u64 = view.iter().map(|l| l.value).sum();
        self.flows.push(Flow {
            reservation,
            view,
            purpose,
            amount: amount.unwrap_or(reserved),
            stage: Stage::Reserved,
        });
    }

    /// Whether the store still holds the caller's leaves and the operators still
    /// hold them for the wallet. A refresh can change a held leaf's status.
    fn intact(&self, flow: &Flow) -> bool {
        let ids = |leaves: &[Leaf]| leaves.iter().map(|l| l.id.clone()).collect::<Vec<_>>();
        self.model
            .reservation_leaves(flow.reservation)
            .is_some_and(|held| ids(&held) == ids(&flow.view))
            && flow.view.iter().all(|l| self.held.contains_key(&l.id))
    }

    /// Takes one flow a step on: the operators' side of a swap or a payment, or
    /// telling the store what the operators did.
    fn advance(&mut self) {
        if self.flows.is_empty() {
            return;
        }
        let index = self.choices.pick(self.flows.len());
        let flow = self.flows.remove(index);
        match flow.stage {
            Stage::Reserved if !self.intact(&flow) => self.cancel(&flow),
            Stage::Reserved => {
                let reserved: u64 = flow.view.iter().map(|l| l.value).sum();
                for leaf in &flow.view {
                    self.held.remove(&leaf.id);
                }
                let stage = if flow.purpose == Purpose::Swap || reserved > flow.amount {
                    let reserved_leaves = self.split(flow.amount);
                    let change = self.split(reserved - flow.amount);
                    for leaf in reserved_leaves.iter().chain(&change) {
                        self.held.insert(leaf.id.clone(), leaf.clone());
                    }
                    Stage::Swapped {
                        reserved: reserved_leaves,
                        change,
                    }
                } else {
                    self.returnable.extend(flow.view.iter().cloned());
                    Stage::Paid
                };
                self.flows.push(Flow { stage, ..flow });
            }
            Stage::Swapped { reserved, change } if flow.purpose == Purpose::Payment => {
                self.emit(Command::UpdateReservation {
                    reservation: flow.reservation,
                    reserved_leaves: reserved.clone(),
                    change_leaves: change,
                });
                let view = self
                    .model
                    .reservation_leaves(flow.reservation)
                    .expect("an updated reservation is open");
                self.flows.push(Flow {
                    view,
                    stage: Stage::Reserved,
                    ..flow
                });
            }
            Stage::Swapped { reserved, .. } => {
                self.emit(Command::Finalize {
                    reservation: flow.reservation,
                    new_leaves: Some(reserved),
                });
            }
            Stage::Paid => {
                self.emit(Command::Finalize {
                    reservation: flow.reservation,
                    new_leaves: None,
                });
            }
        }
    }

    /// A payment or swap that fails before the operators act.
    fn fail(&mut self) {
        let waiting: Vec<usize> = (0..self.flows.len())
            .filter(|i| matches!(self.flows[*i].stage, Stage::Reserved))
            .collect();
        if waiting.is_empty() {
            return;
        }
        let index = waiting[self.choices.pick(waiting.len())];
        let flow = self.flows.remove(index);
        self.cancel(&flow);
    }

    /// Cancels with the leaves the operators confirm are the wallet's and
    /// spendable, now and then dropping one the caller could not verify.
    fn cancel(&mut self, flow: &Flow) {
        let mut keep = Vec::new();
        for leaf in &flow.view {
            if let Some(held) = self.held.get(&leaf.id)
                && held.status == TreeNodeStatus::Available
                && self.choices.pick(8) != 0
            {
                keep.push(held.clone());
            }
        }
        self.emit(Command::Cancel {
            reservation: flow.reservation,
            leaves_to_keep: keep,
        });
    }

    fn start_refresh(&mut self) {
        if self.refreshes.len() >= MAX_REFRESHES {
            return;
        }
        self.emit(Command::ReadClock);
        let mut leaves = Vec::new();
        let mut missing_from_operators = Vec::new();
        let held: Vec<Leaf> = self.held.values().cloned().collect();
        for leaf in held {
            if self.choices.pick(8) == 0 {
                missing_from_operators.push(leaf);
            } else {
                leaves.push(leaf);
            }
        }
        self.refreshes.push(Refresh {
            reading: self.readings,
            leaves,
            missing_from_operators,
        });
        self.readings += 1;
    }

    fn apply_refresh(&mut self) {
        if self.refreshes.is_empty() {
            return;
        }
        let index = self.choices.pick(self.refreshes.len());
        let refresh = self.refreshes.remove(index);
        self.emit(Command::SetLeaves {
            leaves: refresh.leaves,
            missing_from_operators: refresh.missing_from_operators,
            refresh_started_at: refresh.reading,
        });
    }

    /// The operators lock or unlock a leaf, which the store learns of from a
    /// refresh.
    fn change_status(&mut self) {
        if self.held.is_empty() {
            return;
        }
        let index = self.choices.pick(self.held.len());
        if let Some(leaf) = self.held.values_mut().nth(index) {
            leaf.status = if leaf.status == TreeNodeStatus::Available {
                TreeNodeStatus::TransferLocked
            } else {
                TreeNodeStatus::Available
            };
        }
    }

    fn update_closed_reservation(&mut self) {
        let closed: Vec<usize> = (0..self.model.reservation_count())
            .filter(|i| self.model.reservation_leaves(*i).is_none())
            .collect();
        if closed.is_empty() {
            return;
        }
        let reservation = closed[self.choices.pick(closed.len())];
        let leaf = self.fresh_leaf(1);
        self.emit(Command::UpdateReservation {
            reservation,
            reserved_leaves: vec![leaf],
            change_leaves: Vec::new(),
        });
    }

    /// Closes every reservation and applies an empty refresh, which leaves the
    /// store empty.
    fn teardown(&mut self) {
        for flow in std::mem::take(&mut self.flows) {
            let command = match flow.stage {
                Stage::Paid => Command::Finalize {
                    reservation: flow.reservation,
                    new_leaves: None,
                },
                Stage::Reserved | Stage::Swapped { .. } => Command::Cancel {
                    reservation: flow.reservation,
                    leaves_to_keep: Vec::new(),
                },
            };
            self.emit(command);
        }
        self.emit(Command::ReadClock);
        self.emit(Command::SetLeaves {
            leaves: Vec::new(),
            missing_from_operators: Vec::new(),
            refresh_started_at: self.readings,
        });
        self.readings += 1;
        assert_eq!(
            self.model.snapshot(),
            super::Snapshot::default(),
            "a trace must leave the store empty"
        );
    }
}
