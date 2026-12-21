use proptest::collection::vec;
use proptest::prelude::*;
use rand::{SeedableRng, rngs::StdRng};

use super::{
    Command, Leaf, Model, Purpose, RecordedChoices, Step, Target, Trace, Traces, generate_trace,
    replay_trace,
};
use crate::tree::{InMemoryTreeStore, TreeNodeStatus};

const TRACES_PATH: &str = "src/tree/model/traces.json";
const UPDATE_TRACES_VAR: &str = "UPDATE_TREE_MODEL_TRACES";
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
    assert_eq!(model.snapshot(), super::Snapshot::default(), "{name}");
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

fn generate_traces() -> Traces {
    let mut traces = fixed_traces();
    let mut rng = StdRng::seed_from_u64(0x7ee5);
    for i in 0..RANDOM_TRACES {
        traces.push(generate_trace(
            &format!("random {i}"),
            &format!("r{i}."),
            &mut rng,
            RANDOM_TRACE_STEPS,
        ));
    }
    Traces { traces }
}

/// One step per line, so a diff shows which steps changed.
fn to_json(traces: &Traces) -> String {
    let traces: Vec<String> = traces
        .traces
        .iter()
        .map(|trace| {
            let steps: Vec<String> = trace
                .steps
                .iter()
                .map(|step| format!("      {}", serde_json::to_string(step).unwrap()))
                .collect();
            format!(
                "    {{\"name\": {}, \"steps\": [\n{}\n    ]}}",
                serde_json::to_string(&trace.name).unwrap(),
                steps.join(",\n")
            )
        })
        .collect();
    format!("{{\n  \"traces\": [\n{}\n  ]\n}}\n", traces.join(",\n"))
}

#[test]
fn committed_traces_match_the_model() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(TRACES_PATH);
    let generated = generate_traces();
    if std::env::var_os(UPDATE_TRACES_VAR).is_some() {
        std::fs::write(&path, to_json(&generated)).unwrap();
    }
    let committed: Traces = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        committed == generated,
        "{TRACES_PATH} no longer matches the model or the generator. If the change is \
         intended, run with {UPDATE_TRACES_VAR}=1 and check that every store still \
         replays it"
    );
}

#[test]
fn the_json_writer_round_trips() {
    let traces = generate_traces();
    assert_eq!(
        serde_json::from_str::<Traces>(&to_json(&traces)).unwrap(),
        traces
    );
}

fn replay_in_memory(trace: &Trace) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async { replay_trace(&InMemoryTreeStore::new(), trace).await })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn in_memory_store_follows_the_model(choices in vec(any::<u32>(), 0..400)) {
        let trace = generate_trace("random", "", &mut RecordedChoices::new(choices), 60);
        if let Err(e) = replay_in_memory(&trace) {
            prop_assert!(false, "{e}\n{}", trace.describe());
        }
    }
}
