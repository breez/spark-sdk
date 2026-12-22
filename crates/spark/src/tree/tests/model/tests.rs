use proptest::collection::vec;
use proptest::prelude::*;

use super::{RecordedChoices, Trace, generate_trace, replay_trace};
use crate::tree::InMemoryTreeStore;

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
