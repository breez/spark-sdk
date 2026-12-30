use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};

use super::*;
use crate::persist::sqlite::SqliteStorage;

fn temp_dir(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("breez-test-{}-{}", name, uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn queue(name: &str) -> (ConversionQueue, Arc<dyn Storage>) {
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir(name)).unwrap());
    (ConversionQueue::new(Arc::clone(&storage)), storage)
}

async fn stable_balance(name: &str) -> StableBalance {
    let (queue, storage) = queue(name);
    let core = Arc::new(super::super::StableBalanceCore {
        config: crate::StableBalanceConfig {
            tokens: Vec::new(),
            default_active_label: None,
            threshold_sats: None,
            max_slippage_bps: None,
        },
        active_token: tokio::sync::RwLock::new(None),
        token_converter: Arc::new(crate::token_conversion::UnavailableTokenConverter),
        storage,
        effective_values: crate::utils::expiring_cell::ExpiringCell::new(),
        queue,
        synced_notify: Notify::new(),
        status_lock: Mutex::new(()),
        last_batch_at: AtomicU64::new(0),
        had_claim_backlog: AtomicBool::new(false),
    });
    let signer = Arc::new(spark_wallet::SparkSignerAdapter::new(Arc::new(
        spark_wallet::DefaultSigner::new(&[7u8; 32], spark_wallet::Network::Regtest).unwrap(),
    )));
    let spark_wallet = Arc::new(
        spark_wallet::SparkWallet::connect(
            spark_wallet::SparkWalletConfig::default_config(spark_wallet::Network::Regtest),
            signer,
        )
        .await
        .unwrap(),
    );
    StableBalance {
        core,
        spark_wallet,
        event_emitter: Arc::new(crate::EventEmitter::new(false)),
        payment_counter: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        payment_lock: Arc::new(Mutex::new(())),
    }
}

/// A conversion still settling is not a failure, so it leaves the retry
/// delay alone, unlike one that failed.
#[tokio::test]
async fn a_conversion_still_settling_does_not_back_off() {
    let stable_balance = stable_balance("settling").await;

    let settling = stable_balance
        .try_conversion(StableBalanceConversionKind::AutoConvert, async {
            Err::<bool, _>(ConversionError::Pending(
                "Orchestra quote q_1 has not settled".to_string(),
            ))
        })
        .await;
    assert_eq!(settling, Ok(false));
    assert!(stable_balance.core.queue.retry_delay().await.is_none());

    let failed = stable_balance
        .try_conversion(StableBalanceConversionKind::AutoConvert, async {
            Err::<bool, _>(ConversionError::ConversionFailed("refused".to_string()))
        })
        .await;
    assert_eq!(failed, Err(()));
    assert!(stable_balance.core.queue.retry_delay().await.is_some());
}

/// After a claim backlog, a payment made before the last batch conversion may
/// have had its sats converted by it, so converting its amount again would
/// fail. Until then every payment in a batch was reported before it.
#[tokio::test]
async fn after_a_claim_backlog_a_payment_older_than_the_last_batch_is_left_to_the_next() {
    let stable_balance = stable_balance("made-before-batch").await;
    let core = &stable_balance.core;
    *core.active_token.write().await = Some(crate::StableBalanceToken {
        label: "USD".to_string(),
        token_identifier: "token-usd".to_string(),
    });
    core.effective_values
        .set(
            super::super::EffectiveValues {
                threshold: 0,
                min_from_amount: 0,
            },
            60_000,
        )
        .await;
    let made_at = |timestamp| crate::Payment {
        id: "received".to_string(),
        payment_type: crate::PaymentType::Receive,
        status: crate::PaymentStatus::Completed,
        amount: 5_000,
        fees: 0,
        timestamp,
        method: crate::PaymentMethod::Spark,
        details: None,
        conversion_details: None,
    };
    let before = made_at(now_secs());
    assert!(core.should_trigger_per_receive(&before).await);

    // The sats can be gone even when the conversion fails, as here.
    assert!(stable_balance.auto_convert().await.is_err());
    assert!(core.should_trigger_per_receive(&before).await);

    stable_balance.mark_claim_backlog();
    assert!(!core.should_trigger_per_receive(&before).await);
    // The operators date the payment, and their clock can be ahead of this one.
    let dated_a_minute_after = made_at(now_secs().saturating_add(60));
    assert!(!core.should_trigger_per_receive(&dated_a_minute_after).await);
    let dated_ten_minutes_after = made_at(now_secs().saturating_add(600));
    assert!(
        core.should_trigger_per_receive(&dated_ten_minutes_after)
            .await
    );
}

#[test]
fn backoff_doubles_from_thirty_seconds_and_caps_at_an_hour() {
    assert_eq!(backoff_secs(1), 30);
    assert_eq!(backoff_secs(2), 60);
    assert_eq!(backoff_secs(3), 120);
    assert_eq!(backoff_secs(7), 1_920);
    assert_eq!(backoff_secs(8), 3_600);
    assert_eq!(backoff_secs(9), 3_600);
    // The doubling must not overflow on a long-running failure streak.
    assert_eq!(backoff_secs(u32::MAX), 3_600);
}

/// The schedule allows seven attempts in an hour, and the queue withholds a
/// task straight after its failure.
#[tokio::test]
async fn the_schedule_allows_seven_attempts_an_hour() {
    let (queue, _storage) = queue("backoff_bounds_attempts");

    let mut attempts = 0;
    let mut clock = 0u64;
    let mut backoff = ConversionBackoff::default();
    // Walk an hour of wall time, re-queueing the task as often as a sync
    // would and counting the attempts the queue actually hands out.
    while clock <= 3_600 {
        let due = backoff.consecutive_failures == 0
            || clock
                >= backoff
                    .last_failure_at
                    .saturating_add(backoff_secs(backoff.consecutive_failures));
        if due {
            attempts += 1;
            backoff.consecutive_failures = backoff.consecutive_failures.saturating_add(1);
            backoff.last_failure_at = clock;
        }
        clock += 10;
    }
    assert_eq!(
        attempts, 7,
        "roughly 470 an hour before the backoff, 7 after"
    );

    // And the queue agrees that a fresh failure is not immediately due.
    queue.push_auto_convert().await;
    assert!(queue.next_task().await.is_some());
    queue.record_failure().await;
    assert!(
        queue.next_task().await.is_none(),
        "a failed task must not be handed straight back"
    );
}

#[tokio::test]
async fn a_failed_task_stays_queued_and_reports_its_remaining_wait() {
    let (queue, _storage) = queue("backoff_reports_delay");

    queue.push_auto_convert().await;
    assert!(queue.retry_delay().await.is_none());

    let (retry_in_secs, failures) = queue.record_failure().await;
    assert_eq!((retry_in_secs, failures), (30, 1));

    // Still queued, just not due: a second push must not start a parallel attempt.
    queue.push_auto_convert().await;
    assert!(queue.next_task().await.is_none());
    let remaining = queue.retry_delay().await.expect("under backoff");
    assert!(remaining <= Duration::from_secs(30) && remaining > Duration::from_secs(25));

    // Each further failure doubles the wait.
    assert_eq!(queue.record_failure().await, (60, 2));
    assert_eq!(queue.record_failure().await, (120, 3));
}

/// Per-receive is gated by the same delay, not only auto-convert.
#[tokio::test]
async fn a_failed_conversion_also_gates_per_receive() {
    let (queue, _storage) = queue("backoff_gates_per_receive");

    queue.push_per_receive("payment-1".to_string()).await;
    assert!(queue.next_task().await.is_some());

    queue.record_failure().await;
    assert!(
        queue.next_task().await.is_none(),
        "per-receive must be gated too: the pool is failing, not the payment"
    );
}

#[tokio::test]
async fn a_successful_conversion_closes_the_breaker() {
    let (queue, _storage) = queue("backoff_cleared_on_success");

    queue.push_auto_convert().await;
    queue.record_failure().await;
    assert!(queue.next_task().await.is_none());

    queue.clear_backoff().await;
    assert!(queue.retry_delay().await.is_none());
    assert!(queue.next_task().await.is_some());
}

#[tokio::test]
async fn the_breaker_survives_a_restart() {
    let dir = temp_dir("backoff_persisted");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&dir).unwrap());

    let first = ConversionQueue::new(Arc::clone(&storage));
    first.record_failure().await;
    first.record_failure().await;

    // A new queue over the same storage, as a restarted client would build.
    let second = ConversionQueue::load(Arc::clone(&storage)).await;

    second.push_auto_convert().await;
    assert!(
        second.next_task().await.is_none(),
        "restarting must not reset the backoff and resume the loop"
    );
    assert_eq!(
        second.record_failure().await,
        (120, 3),
        "count carried over"
    );
}

#[tokio::test]
async fn a_backoff_older_than_the_cap_is_discarded() {
    let (queue, storage) = queue("backoff_decays");

    let stale = ConversionBackoff {
        consecutive_failures: 8,
        last_failure_at: now_secs().saturating_sub(CONVERSION_BACKOFF_CAP_SECS + 1),
    };
    queue.restore_backoff(stale).await;

    // A user returning after a break starts clean rather than inheriting
    // an hour-long wait on their first failure.
    assert!(queue.retry_delay().await.is_none());
    assert_eq!(queue.record_failure().await, (30, 1));
    assert!(
        ObjectCacheRepository::new(storage)
            .fetch_conversion_backoff()
            .await
            .unwrap()
            .is_some_and(|b| b.consecutive_failures == 1)
    );
}

/// A user's own payment proving the provider works must not be made to
/// wait out a delay the background sweeps built up.
#[tokio::test]
async fn a_conversion_outside_the_worker_clears_the_delay() {
    let (queue, _storage) = queue("backoff_cleared_by_user_conversion");

    queue.push_auto_convert().await;
    for _ in 0..8 {
        queue.record_failure().await;
    }
    let cap = Duration::from_secs(CONVERSION_BACKOFF_CAP_SECS);
    let remaining = queue.retry_delay().await.expect("at the cap");
    assert!(remaining <= cap && remaining > cap.saturating_sub(Duration::from_secs(10)));

    queue.clear_backoff().await;
    assert!(queue.retry_delay().await.is_none());
    assert!(
        queue.next_task().await.is_some(),
        "the sweep resumes at once"
    );
}

/// A payment received during the delay waits for it. A refund the SDK has
/// not recognised arrives like any payment, so this is what stops it being
/// retried at its own pace instead of the schedule's.
#[tokio::test]
async fn a_payment_received_during_the_delay_waits_for_it() {
    let (queue, _storage) = queue("arrival_waits");

    queue
        .restore_backoff(ConversionBackoff {
            consecutive_failures: 2,
            last_failure_at: now_secs().saturating_sub(5),
        })
        .await;
    queue.push_per_receive("payment-1".to_string()).await;

    assert!(queue.next_task().await.is_none());
    assert!(queue.retry_delay().await.is_some());
}

/// A backoff stamped by a clock that has since moved backwards must not
/// survive: `retry_delay` would otherwise report decades and nothing in the
/// worker could clear it.
#[tokio::test]
async fn a_backoff_from_the_future_is_discarded() {
    let (queue, _storage) = queue("backoff_future_timestamp");

    queue
        .restore_backoff(ConversionBackoff {
            consecutive_failures: 3,
            last_failure_at: now_secs().saturating_add(86_400),
        })
        .await;

    assert!(queue.retry_delay().await.is_none());
    assert_eq!(queue.record_failure().await, (30, 1));
}

/// The wait can never exceed the schedule, whatever the stored timestamp.
#[tokio::test]
async fn the_reported_delay_never_exceeds_the_schedule() {
    let (queue, _storage) = queue("backoff_delay_clamped");

    // Past is_stale, but still ahead of the clock.
    queue
        .restore_backoff(ConversionBackoff {
            consecutive_failures: 1,
            last_failure_at: now_secs().saturating_add(5),
        })
        .await;

    let remaining = queue.retry_delay().await;
    assert!(
        remaining.is_none_or(|d| d <= Duration::from_secs(backoff_secs(1))),
        "got {remaining:?}"
    );
}

/// The task and the delay must come from one read of the clock: a caller
/// that is told "delayed" and then reads "not delayed" parks with no timer.
#[tokio::test]
async fn a_withheld_task_reports_the_delay_that_withheld_it() {
    let (queue, _storage) = queue("backoff_single_clock_read");

    queue.push_auto_convert().await;
    queue.record_failure().await;

    match queue.next_task_or_delay().await {
        Err(remaining) => assert!(remaining > Duration::ZERO),
        other => panic!("expected a delay, got {other:?}"),
    }
}

/// An entry that predates the failure waits, whether it was queued in this
/// session or restored from the last one.
#[tokio::test]
async fn an_entry_older_than_the_failure_waits() {
    let (queue, _storage) = queue("stale_entry_waits");

    queue.push_per_receive("payment-1".to_string()).await;
    queue.record_failure().await;

    assert!(
        queue.next_task().await.is_none(),
        "the failure is newer than the entry"
    );
}

/// A failed task must stay queued, or the `retry_in_secs` the event
/// carries names an attempt that never comes.
#[tokio::test]
async fn a_failed_task_is_retried_once_the_delay_elapses() {
    let (queue, _storage) = queue("failed_task_stays_queued");

    queue.push_deactivation("token-1".to_string()).await;
    let task = queue.next_task().await.expect("the deactivation");
    assert!(matches!(task, ConversionTask::Deactivation(_)));

    // The worker leaves a failed task in place, unlike a settled one.
    queue.record_failure().await;
    assert!(queue.next_task().await.is_none(), "delayed");

    queue.clear_backoff().await;
    assert!(
        matches!(
            queue.next_task().await,
            Some(ConversionTask::Deactivation(id)) if id == "token-1"
        ),
        "the same task is still there to retry"
    );
}

/// A settled auto-convert is not handed back without a re-queue.
///
/// Only the queue half. Whether `process_task` settles a *failed*
/// auto-convert runs through `StableBalance`, which holds a concrete
/// `SparkWallet` and is not constructible here.
#[tokio::test]
async fn a_settled_auto_convert_is_not_handed_back() {
    let (queue, _storage) = queue("auto_convert_settles_on_failure");

    queue.push_auto_convert().await;
    let task = queue.next_task().await.expect("the auto-convert");
    assert!(matches!(task, ConversionTask::AutoConvert));

    queue.complete_task(&task).await;
    queue.record_failure().await;
    queue.clear_backoff().await;

    assert!(
        queue.next_task().await.is_none(),
        "only a Synced re-queue may bring it back"
    );
}

/// Switching to another token must not drop a deactivation pending for the
/// one being left: nothing else would convert that balance back.
#[tokio::test]
async fn a_token_change_keeps_a_deactivation_for_another_token() {
    let (queue, _storage) = queue("token_change_keeps_deactivation");

    queue.push_deactivation("token-a".to_string()).await;
    queue.push_per_receive("payment-1".to_string()).await;

    let cleared = queue.clear_for_token_change(Some("token-b")).await;
    assert_eq!(cleared, vec!["payment-1".to_string()]);
    assert!(matches!(
        queue.next_task().await,
        Some(ConversionTask::Deactivation(id)) if id == "token-a"
    ));
}

/// A token change drops the per-receive tasks yet to convert. One that
/// already tried is kept, to settle from how its swap ended.
#[tokio::test]
async fn a_token_change_keeps_a_task_that_already_tried() {
    let (queue, _storage) = queue("token_change_keeps_settling");

    queue.push_per_receive("untried".to_string()).await;
    queue.push_per_receive("tried".to_string()).await;
    queue.defer_task("tried").await;

    let cleared = queue.clear_for_token_change(Some("token-b")).await;
    assert_eq!(cleared, vec!["untried".to_string()]);
    queue.wake_by_sent_leg(&sent_leg_of("tried")).await.unwrap();
    assert!(
        queue.clear_for_token_change(None).await.is_empty(),
        "a woken task is kept too"
    );
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("tried".to_string()))
    );
}

/// A token change during an attempt drops the task as untried. Deferring it
/// afterwards queues it again, so its swap is still followed.
#[tokio::test]
async fn a_task_dropped_during_its_attempt_is_deferred_again() {
    let (queue, _storage) = queue("token_change_mid_attempt");

    queue.push_per_receive("attempting".to_string()).await;
    assert_eq!(
        queue.clear_for_token_change(Some("token-b")).await,
        vec!["attempting".to_string()]
    );

    queue.defer_task("attempting").await;
    queue
        .wake_by_sent_leg(&sent_leg_of("attempting"))
        .await
        .unwrap();
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("attempting".to_string()))
    );
}

/// Turning the same token back on cancels its pending deactivation.
#[tokio::test]
async fn a_token_change_drops_a_deactivation_for_the_token_being_activated() {
    let (queue, _storage) = queue("token_change_drops_own_deactivation");

    queue.push_deactivation("token-a".to_string()).await;
    queue.clear_for_token_change(Some("token-a")).await;

    assert!(queue.next_task().await.is_none());
}

/// The queue is persisted whole, so a restart resumes exactly what was
/// pending, with no second marker to disagree with.
#[tokio::test]
async fn a_queued_deactivation_survives_a_restart() {
    let dir = temp_dir("deactivation_persisted");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&dir).unwrap());

    let first = ConversionQueue::new(Arc::clone(&storage));
    first.push_deactivation("token-a".to_string()).await;

    let second = ConversionQueue::load(Arc::clone(&storage)).await;

    assert!(matches!(
        second.next_task().await,
        Some(ConversionTask::Deactivation(id)) if id == "token-a"
    ));
}

/// The key kept its name when its shape changed, so a queue written by the
/// previous release has to still load. Dropping it would lose the user's
/// pending conversions on the first start after an upgrade.
#[test]
fn a_queue_saved_before_the_pending_task_was_persisted_still_loads() {
    let stored = r#"[{"payment_id":"p1","state":"Ready","created_at":100}]"#;
    let queue: PendingQueue = serde_json::from_str(stored).expect("old shape");
    assert_eq!(queue.per_receive.len(), 1);
    assert_eq!(queue.per_receive[0].payment_id, "p1");
    assert!(queue.deactivations.is_empty());

    // And the shape written now round-trips.
    let current = PendingQueue {
        per_receive: queue.per_receive.clone(),
        deactivations: vec!["token-a".to_string()],
    };
    let reloaded: PendingQueue =
        serde_json::from_str(&serde_json::to_string(&current).unwrap()).unwrap();
    assert_eq!(reloaded.per_receive.len(), 1);
    assert_eq!(reloaded.deactivations, vec!["token-a".to_string()]);
}

/// Two tokens can be awaiting deactivation at once. Neither may be
/// dropped: nothing else would convert that balance back.
#[tokio::test]
async fn two_tokens_can_await_deactivation() {
    let (queue, _storage) = queue("two_deactivations");

    queue.push_deactivation("token-a".to_string()).await;
    queue.push_deactivation("token-b".to_string()).await;

    let first = queue.next_task().await.expect("the first pending");
    assert!(matches!(&first, ConversionTask::Deactivation(id) if id == "token-a"));
    queue.complete_task(&first).await;

    assert!(matches!(
        queue.next_task().await,
        Some(ConversionTask::Deactivation(id)) if id == "token-b"
    ));
}

/// A per-receive task that may still convert goes before the batch sweep,
/// since both would spend the same sats. A deferred one does not hold the
/// sweep back: it never converts again.
#[tokio::test]
async fn only_a_runnable_per_receive_holds_back_the_batch_sweep() {
    let (queue, _storage) = queue("runnable_per_receive_first");

    queue.push_per_receive("received".to_string()).await;
    queue.push_auto_convert().await;
    assert!(queue.has_runnable_per_receive().await);
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("received".to_string()))
    );

    queue.defer_task("received").await;
    assert!(!queue.has_runnable_per_receive().await);
    assert_eq!(queue.next_task().await, Some(ConversionTask::AutoConvert));
}

/// A deactivation is a user's request, so it outranks the batch sweep.
#[tokio::test]
async fn a_deactivation_outranks_the_batch_sweep() {
    let (queue, _storage) = queue("deactivation_outranks_sweep");

    queue.push_auto_convert().await;
    queue.push_deactivation("token-a".to_string()).await;

    assert!(matches!(
        queue.next_task().await,
        Some(ConversionTask::Deactivation(id)) if id == "token-a"
    ));
}

/// A token change made as soon as the SDK is up must not erase a
/// deactivation the previous session still owed for another token.
#[tokio::test]
async fn a_token_change_at_startup_keeps_a_saved_deactivation() {
    let dir = temp_dir("startup_token_change");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&dir).unwrap());
    ConversionQueue::new(Arc::clone(&storage))
        .push_deactivation("token-a".to_string())
        .await;

    let restarted = ConversionQueue::load(Arc::clone(&storage)).await;
    restarted.clear_for_token_change(Some("token-b")).await;

    assert!(matches!(
        restarted.next_task().await,
        Some(ConversionTask::Deactivation(id)) if id == "token-a"
    ));
    assert_eq!(
        ObjectCacheRepository::new(storage)
            .fetch_pending_conversions()
            .await
            .unwrap()
            .expect("persisted")
            .deactivations,
        vec!["token-a".to_string()],
        "and is still saved for the next restart"
    );
}

#[tokio::test]
async fn clearing_the_backoff_wakes_the_worker() {
    let (queue, _storage) = queue("backoff_wakes_worker");
    queue.record_failure().await;

    let notified = queue.notify.notified();
    queue.clear_backoff().await;
    // Already-armed notify resolves immediately; a missed wake would hang.
    tokio::time::timeout(Duration::from_secs(1), notified)
        .await
        .expect("clearing the backoff must wake the worker");
}

fn sent_leg_of(payment_id: &str) -> String {
    per_receive_transfer_id(payment_id).to_string()
}

/// Seeing a deferred task's sent leg hands the task back to the worker
/// rather than dropping it, so its status can be settled from that record.
#[tokio::test]
async fn a_deferred_task_is_woken_by_its_sent_leg() {
    let (queue, _) = queue("wake-by-sent-leg");
    queue.push_per_receive("received".to_string()).await;
    queue.defer_task("received").await;

    assert_eq!(queue.wake_by_sent_leg("unrelated").await, None);
    assert_eq!(
        queue.next_task().await,
        None,
        "an unrelated payment wakes nothing"
    );

    assert_eq!(
        queue.wake_by_sent_leg(&sent_leg_of("received")).await,
        Some("received".to_string())
    );
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("received".to_string()))
    );
}

/// A woken task settles without converting, so it runs through a
/// retry delay that holds every other task back. Deferring it again puts
/// it back behind the delay.
#[tokio::test]
async fn a_woken_task_runs_through_the_delay() {
    let (queue, _) = queue("woken-through-delay");
    queue.push_per_receive("deferred".to_string()).await;
    queue.defer_task("deferred").await;
    queue.push_per_receive("ready".to_string()).await;
    queue.record_failure().await;

    assert_eq!(queue.next_task().await, None);

    queue
        .wake_by_sent_leg(&sent_leg_of("deferred"))
        .await
        .unwrap();
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("deferred".to_string()))
    );

    queue.defer_task("deferred").await;
    assert_eq!(queue.next_task().await, None);
}

/// A woken task leaves the deferred state, so the timeout does not hand it
/// back again before the worker settles it. One woken past the timeout
/// still settles as timed out.
#[tokio::test]
async fn a_woken_task_is_not_handed_back_again() {
    let (queue, _) = queue("woken-not-swept");
    let deferred = |payment_id: &str, created_at| PendingConversion {
        payment_id: payment_id.to_string(),
        state: PendingState::Deferred,
        created_at,
        woken: false,
    };
    queue
        .restore_pending(PendingQueue {
            per_receive: vec![
                deferred(
                    "late",
                    now_secs().saturating_sub(DEFERRED_TASK_TIMEOUT_SECS * 2),
                ),
                deferred("early", now_secs()),
            ],
            deactivations: Vec::new(),
        })
        .await;

    for parent in ["late", "early"] {
        queue.wake_by_sent_leg(&sent_leg_of(parent)).await.unwrap();
    }

    assert!(queue.wake_expired_tasks().await.is_empty());
    assert!(queue.is_timed_out("late").await);
    assert!(!queue.is_timed_out("early").await);
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("late".to_string()))
    );
}

/// Past the timeout a deferred task goes back to the worker timed out, and
/// runs even during a retry delay. A younger one stays deferred.
#[tokio::test]
async fn an_expired_task_is_handed_back_timed_out() {
    let (queue, _) = queue("expired-handed-back");
    let deferred = |payment_id: &str, created_at| PendingConversion {
        payment_id: payment_id.to_string(),
        state: PendingState::Deferred,
        created_at,
        woken: false,
    };
    queue
        .restore_pending(PendingQueue {
            per_receive: vec![
                deferred(
                    "expired",
                    now_secs().saturating_sub(DEFERRED_TASK_TIMEOUT_SECS * 2),
                ),
                deferred("recent", now_secs()),
            ],
            deactivations: Vec::new(),
        })
        .await;
    queue.record_failure().await;

    assert_eq!(
        queue.wake_expired_tasks().await,
        vec!["expired".to_string()]
    );
    assert!(queue.is_timed_out("expired").await);
    assert!(!queue.is_timed_out("recent").await);
    assert_eq!(
        queue.next_task().await,
        Some(ConversionTask::PerReceive("expired".to_string()))
    );
}

/// Only a task that has been deferred times out. One that waited in the
/// queue past the timeout is still converted, and once it fails it is
/// handed back on the next sweep. Deferring it again does not restart the
/// count.
#[tokio::test]
async fn only_a_deferred_task_times_out() {
    let (queue, _) = queue("timeout-deferred-only");
    let queued = |payment_id: &str, created_at| PendingConversion {
        payment_id: payment_id.to_string(),
        state: PendingState::Ready,
        created_at,
        woken: false,
    };
    queue
        .restore_pending(PendingQueue {
            per_receive: vec![
                queued(
                    "queued-long-ago",
                    now_secs().saturating_sub(DEFERRED_TASK_TIMEOUT_SECS * 100),
                ),
                queued("queued-just-now", now_secs()),
            ],
            deactivations: Vec::new(),
        })
        .await;

    assert!(!queue.is_timed_out("queued-long-ago").await);
    assert!(queue.wake_expired_tasks().await.is_empty());

    queue.defer_task("queued-long-ago").await;
    queue.defer_task("queued-just-now").await;
    let expired = vec!["queued-long-ago".to_string()];
    assert_eq!(queue.wake_expired_tasks().await, expired);
    assert!(queue.is_timed_out("queued-long-ago").await);

    queue.defer_task("queued-long-ago").await;
    assert_eq!(
        queue.wake_expired_tasks().await,
        expired,
        "deferring again does not restart the count"
    );
}
