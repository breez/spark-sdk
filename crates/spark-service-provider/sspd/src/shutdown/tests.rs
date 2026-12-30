use super::*;

#[test]
fn a_requested_stop_is_not_a_failure() {
    let shutdown = Shutdown::new();
    shutdown.stop("shutdown signal");
    assert!(shutdown.child().is_cancelled());
    assert_eq!(shutdown.failure(), None);
}

#[test]
fn a_subsystem_failure_is_carried_to_the_exit_status() {
    let shutdown = Shutdown::new();
    shutdown.fail("chain monitor", &"no route to bitcoind");
    shutdown.fail("GraphQL API server", &"cancelled");
    assert!(shutdown.child().is_cancelled());
    assert_eq!(
        shutdown.failure().as_deref(),
        Some("chain monitor failed: no route to bitcoind")
    );
}

#[test]
fn a_task_stopping_itself_leaves_the_daemon_running() {
    let shutdown = Shutdown::new();
    let task = shutdown.child();
    task.cancel();
    assert!(task.is_cancelled());
    assert!(
        !shutdown.child().is_cancelled(),
        "one task stopping must not bring the daemon down"
    );
}
