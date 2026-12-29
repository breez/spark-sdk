use super::*;

#[test]
fn a_call_is_running_until_its_guard_drops() {
    let calls = InFlight::default();
    let call = calls.start("claim").expect("nothing is running");
    assert!(calls.start("claim").is_none());
    assert!(calls.start("other").is_some());
    drop(call);
    assert!(calls.start("claim").is_some());
}
