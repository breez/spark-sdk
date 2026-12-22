//! The traces every store replays: hand-written cases, then random ones from a
//! fixed seed.

use super::{
    Command, Leaf, Model, Purpose, Snapshot, SplitMix64, Step, Target, Trace, generate_trace,
};
use crate::tree::TreeNodeStatus;

const RANDOM_TRACES: usize = 16;
const RANDOM_TRACE_STEPS: usize = 40;

fn leaf(id: &str, value: u64) -> Leaf {
    Leaf {
        id: id.to_string(),
        value,
        status: TreeNodeStatus::Available,
    }
}

/// The model's steps for `commands`, which must leave the store empty.
fn fixed_trace(name: &str, commands: Vec<Command>) -> Trace {
    let mut model = Model::default();
    let steps: Vec<Step> = commands
        .into_iter()
        .map(|command| {
            let result = model.apply(&command);
            model.check_invariants();
            Step {
                command,
                result,
                state: model.snapshot(),
            }
        })
        .collect();
    assert_eq!(model.snapshot(), Snapshot::default(), "{name}");
    Trace {
        name: name.to_string(),
        steps,
    }
}

fn set_leaves(leaves: Vec<Leaf>, refresh_started_at: usize) -> Command {
    Command::SetLeaves {
        leaves,
        missing_from_operators: Vec::new(),
        refresh_started_at,
    }
}

fn reserve(amount_sats: u64, exact_only: bool) -> Command {
    Command::Reserve {
        target: Some(Target::AmountAndFee {
            amount_sats,
            fee_sats: None,
        }),
        exact_only,
        purpose: Purpose::Payment,
    }
}

fn finalize(reservation: usize) -> Command {
    Command::Finalize {
        reservation,
        new_leaves: None,
    }
}

#[expect(clippy::too_many_lines, reason = "a list of cases, one per entry")]
fn fixed_traces() -> Vec<Trace> {
    vec![
        fixed_trace(
            "a refresh that started before a swap does not bring back the swapped leaf",
            vec![
                Command::AddLeaves {
                    leaves: vec![leaf("a.1", 1024)],
                },
                Command::ReadClock,
                reserve(512, false),
                Command::UpdateReservation {
                    reservation: 0,
                    reserved_leaves: vec![leaf("a.2", 512)],
                    change_leaves: vec![leaf("a.3", 512)],
                },
                set_leaves(vec![leaf("a.1", 1024)], 0),
                finalize(0),
                Command::ReadClock,
                set_leaves(Vec::new(), 1),
            ],
        ),
        fixed_trace(
            "a swap's change another payment reserved stays with that payment",
            vec![
                Command::AddLeaves {
                    leaves: vec![leaf("b.1", 1024)],
                },
                reserve(512, false),
                // The operators swapped b.1 for b.2 and b.3; a refresh reports them
                // before the store hears of the swap.
                Command::ReadClock,
                set_leaves(vec![leaf("b.2", 512), leaf("b.3", 512)], 0),
                Command::ReserveByIds {
                    ids: vec!["b.3".to_string()],
                    purpose: Purpose::Payment,
                },
                Command::UpdateReservation {
                    reservation: 0,
                    reserved_leaves: vec![leaf("b.2", 512)],
                    change_leaves: vec![leaf("b.3", 512)],
                },
                finalize(0),
                finalize(1),
                Command::ReadClock,
                set_leaves(Vec::new(), 1),
            ],
        ),
        fixed_trace(
            "a refresh applied after a later one keeps a spent leaf out",
            vec![
                Command::AddLeaves {
                    leaves: vec![leaf("c.1", 128), leaf("c.2", 256)],
                },
                Command::ReadClock,
                reserve(128, true),
                finalize(0),
                Command::ReadClock,
                set_leaves(vec![leaf("c.2", 256)], 1),
                set_leaves(vec![leaf("c.1", 128), leaf("c.2", 256)], 0),
                Command::ReadClock,
                set_leaves(Vec::new(), 2),
            ],
        ),
        fixed_trace(
            "a leaf spent twice stays out of a refresh that started between the spends",
            vec![
                Command::AddLeaves {
                    leaves: vec![leaf("d.1", 512)],
                },
                reserve(512, true),
                finalize(0),
                // The leaf comes back to the wallet, and a refresh brings it in.
                Command::ReadClock,
                set_leaves(vec![leaf("d.1", 512)], 0),
                Command::ReadClock,
                Command::ReserveByIds {
                    ids: vec!["d.1".to_string()],
                    purpose: Purpose::Payment,
                },
                finalize(1),
                set_leaves(vec![leaf("d.1", 512)], 1),
                Command::ReadClock,
                set_leaves(Vec::new(), 2),
            ],
        ),
        fixed_trace(
            "receiving a reserved leaf clears its spent marker",
            vec![
                Command::AddLeaves {
                    leaves: vec![leaf("e.1", 512)],
                },
                Command::ReadClock,
                reserve(512, true),
                finalize(0),
                Command::ReadClock,
                set_leaves(vec![leaf("e.1", 512)], 1),
                Command::ReserveByIds {
                    ids: vec!["e.1".to_string()],
                    purpose: Purpose::Payment,
                },
                Command::AddLeaves {
                    leaves: vec![leaf("e.1", 512)],
                },
                Command::Cancel {
                    reservation: 1,
                    leaves_to_keep: vec![leaf("e.1", 512)],
                },
                // With no marker left, the refresh from before the spend applies.
                set_leaves(
                    vec![Leaf {
                        status: TreeNodeStatus::TransferLocked,
                        ..leaf("e.1", 512)
                    }],
                    0,
                ),
                Command::ReadClock,
                set_leaves(Vec::new(), 2),
            ],
        ),
    ]
}

/// The traces every store replays. The seed is fixed, so each harness, native or
/// wasm, builds the same ones.
pub fn model_traces() -> Vec<Trace> {
    let mut traces = fixed_traces();
    let mut rng = SplitMix64::new(0x7ee5);
    for i in 0..RANDOM_TRACES {
        traces.push(generate_trace(
            &format!("random {i}"),
            &format!("r{i}."),
            &mut rng,
            RANDOM_TRACE_STEPS,
        ));
    }
    traces
}
