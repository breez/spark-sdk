use super::*;

#[test]
fn the_guard_unmarks_on_drop() {
    let in_flight = Arc::new(StdMutex::new(HashSet::new()));
    {
        let _guard = InFlightSend::mark(&in_flight, "a");
        assert!(lock_in_flight(&in_flight).contains("a"));
    }
    assert!(!lock_in_flight(&in_flight).contains("a"));
}

/// The case that a paired release call got wrong: a `?` between marking the
/// send and starting it. A mark left behind would make every later resume
/// skip this transfer for the life of the process.
#[test]
fn the_guard_unmarks_when_the_send_never_starts() {
    fn fails_before_sending(
        in_flight: &Arc<StdMutex<HashSet<String>>>,
    ) -> Result<(), &'static str> {
        let _guard = InFlightSend::mark(in_flight, "a");
        Err("prepared transfer was unusable")?;
        unreachable!()
    }

    let in_flight = Arc::new(StdMutex::new(HashSet::new()));
    assert!(fails_before_sending(&in_flight).is_err());
    assert!(!lock_in_flight(&in_flight).contains("a"));
}

#[test]
fn concurrent_sends_are_marked_independently() {
    let in_flight = Arc::new(StdMutex::new(HashSet::new()));
    let first = InFlightSend::mark(&in_flight, "a");
    let _second = InFlightSend::mark(&in_flight, "b");

    drop(first);

    assert!(!lock_in_flight(&in_flight).contains("a"));
    assert!(lock_in_flight(&in_flight).contains("b"));
}
