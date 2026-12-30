use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use macros::async_test_all;

#[derive(Default)]
struct MockSource {
    calls: AtomicUsize,
    /// When armed, the next call blocks on this until released, giving a
    /// window where a pass is genuinely in progress.
    gate: Mutex<Option<Arc<Notify>>>,
    /// When set, every call fails with this message.
    fail_with: Mutex<Option<String>>,
}

impl MockSource {
    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    async fn arm_gate(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        *self.gate.lock().await = Some(Arc::clone(&gate));
        gate
    }

    async fn fail_with(&self, message: &str) {
        *self.fail_with.lock().await = Some(message.to_string());
    }
}

#[macros::async_trait]
impl ExitChainSource for MockSource {
    async fn fetch_missing_exit_chains(&self) -> Result<(), SdkError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let gate = self.gate.lock().await.take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        match self.fail_with.lock().await.clone() {
            Some(message) => Err(SdkError::Generic(message)),
            None => Ok(()),
        }
    }
}

/// Polls `condition` for up to five seconds. Counted rather than clock-based:
/// the wasm target has no monotonic `Instant`.
async fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    for _ in 0..500 {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    condition()
}

#[async_test_all]
async fn test_coalesced_trigger_causes_exactly_one_more_pass() {
    let source = Arc::new(MockSource::default());
    let trigger = ExitChainTrigger::new();
    let (cancel_tx, cancel_rx) = watch::channel(());

    let handle = tokio::spawn(run_downloader(
        trigger.clone(),
        Arc::clone(&source) as Arc<dyn ExitChainSource>,
        cancel_rx,
        true,
    ));

    // The loop collects once immediately, without waiting for a trigger.
    assert!(
        wait_until(|| source.call_count() >= 1).await,
        "expected the initial pass to run without a trigger"
    );
    let after_first_pass = source.call_count();
    let expected_total = after_first_pass.saturating_add(2);

    // Arm the gate and trigger once so the next pass starts and blocks
    // partway through.
    let gate = source.arm_gate().await;
    trigger.trigger();
    assert!(
        wait_until(|| source.call_count() > after_first_pass).await,
        "expected the trigger to start another pass"
    );

    // While that pass is in flight, a burst of triggers must coalesce into
    // exactly one more pass, not one per trigger.
    trigger.trigger();
    trigger.trigger();
    trigger.trigger();
    gate.notify_one();

    assert!(
        wait_until(|| source.call_count() >= expected_total).await,
        "expected the coalesced triggers to cause one further pass"
    );
    // Give a slow scheduler room to run any extra (incorrect) passes before
    // asserting the count settles instead of continuing to climb.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        source.call_count(),
        expected_total,
        "a burst of triggers must not cause a pass each"
    );

    // Cancellation has to end the loop: disconnect relies on it to avoid
    // leaking the task.
    drop(cancel_tx);
    assert!(
        wait_until(|| handle.is_finished()).await,
        "the downloader must stop when its cancellation token is dropped"
    );
}

/// With automatic collection off the downloader still runs, but it sweeps
/// nothing until asked: the startup pass is the cost the config turned off.
#[async_test_all]
async fn test_no_startup_pass_without_collect_on_start() {
    let source = Arc::new(MockSource::default());
    let trigger = ExitChainTrigger::new();
    let (cancel_tx, cancel_rx) = watch::channel(());
    tokio::spawn(run_downloader(
        trigger.clone(),
        Arc::clone(&source) as Arc<dyn ExitChainSource>,
        cancel_rx,
        false,
    ));

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        source.call_count(),
        0,
        "nothing must be collected until a caller asks"
    );

    trigger.collect().await.expect("collect");
    assert_eq!(
        source.call_count(),
        1,
        "an explicit request must still be served"
    );

    drop(cancel_tx);
}

/// A waiter is reported to by a pass that started after it asked, never by
/// the one already running: that pass took its snapshot before the caller
/// stored the leaves it is waiting to hear about.
#[async_test_all]
async fn test_collect_waits_for_a_pass_that_began_after_it() {
    let source = Arc::new(MockSource::default());
    let trigger = ExitChainTrigger::new();
    let (cancel_tx, cancel_rx) = watch::channel(());
    tokio::spawn(run_downloader(
        trigger.clone(),
        Arc::clone(&source) as Arc<dyn ExitChainSource>,
        cancel_rx,
        true,
    ));
    assert!(
        wait_until(|| source.call_count() >= 1).await,
        "expected the initial pass to run"
    );

    // Put a pass in flight, then ask while it is running.
    let gate = source.arm_gate().await;
    trigger.trigger();
    let before = source.call_count();
    assert!(
        wait_until(|| source.call_count() > before).await,
        "expected a pass to be in flight"
    );

    // Two callers ask while that pass is running, so both are in the list
    // when the next one claims them.
    let (a, b) = (trigger.clone(), trigger.clone());
    let first = tokio::spawn(async move { a.collect().await });
    let second = tokio::spawn(async move { b.collect().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let in_flight = source.call_count();

    // Hold the follow-up pass too, so releasing the in-flight one is the
    // only thing that could report to them. If it does, that is the
    // regression: they heard about a snapshot older than their request.
    let next_gate = source.arm_gate().await;
    gate.notify_one();
    assert!(
        wait_until(|| source.call_count() > in_flight).await,
        "expected a further pass to start for the waiters"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !first.is_finished() && !second.is_finished(),
        "collect must not be reported to by a pass that began before it"
    );
    let serving = source.call_count();

    next_gate.notify_one();
    assert!(
        first.await.expect("waiter panicked").is_ok(),
        "a successful pass must report success"
    );
    assert!(
        second.await.expect("waiter panicked").is_ok(),
        "both waiters must be reported to by the same pass"
    );
    assert_eq!(
        source.call_count(),
        serving,
        "callers waiting together must share one pass"
    );

    // A failing pass reports its error rather than a bare success.
    source.fail_with("operators unreachable").await;
    let failed = trigger.collect().await;
    assert!(
        matches!(failed, Err(SdkError::Generic(m)) if m == "operators unreachable"),
        "a failed pass must report its error"
    );

    // A waiter must not hang once the downloader is gone.
    drop(cancel_tx);
    let orphaned = trigger.clone();
    let after_shutdown = tokio::spawn(async move { orphaned.collect().await });
    assert!(
        wait_until(|| after_shutdown.is_finished()).await,
        "collect must return once the downloader has stopped"
    );
}
