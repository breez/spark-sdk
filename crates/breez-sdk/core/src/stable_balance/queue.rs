//! Unified conversion queue and worker for stable balance.
//!
//! Serializes all conversion tasks (per-receive, auto-convert, and deactivation)
//! through a single queue to eliminate race conditions between the paths.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use platform_utils::tokio;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::sleep;
use tracing::{debug, info, warn};

use crate::events::{SdkEvent, StableBalanceConversionKind};
use crate::persist::{ObjectCacheRepository, Storage};
use crate::token_conversion::{ConversionError, ConversionStatus};
use crate::utils::time::now_secs;

use super::conversions::PerReceiveOutcome;
use super::{StableBalance, per_receive_transfer_id};

/// A conversion task to be processed by the worker.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) enum ConversionTask {
    /// Convert a single received payment's sats to the stable token.
    PerReceive(String),
    /// Batch-convert accumulated BTC above the threshold.
    AutoConvert,
    /// Convert all tokens back to BTC on deactivation.
    Deactivation(String),
}

/// State of a pending per-receive conversion in the queue.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub(crate) enum PendingState {
    /// Ready to be processed by the worker.
    #[default]
    Ready,
    /// Waiting for evidence of how its swap ended. Skipped by the worker until
    /// its sent leg, named by the deterministic `transfer_id`, is seen or its
    /// record changes, or until the timeout hands it back.
    Deferred,
}

/// How long after it was queued a deferred task is handed back to the worker
/// to settle (seconds). Past it, every sync hands the task back until it
/// settles, which also recovers a wake that was missed.
const DEFERRED_TASK_TIMEOUT_SECS: u64 = 120;

/// First wait after a failed conversion, doubling on each further failure.
const CONVERSION_BACKOFF_BASE_SECS: u64 = 30;

/// Ceiling on the retry delay, and the age past which persisted state is
/// discarded. Caps a permanently failing pair at roughly 30 attempts a day.
const CONVERSION_BACKOFF_CAP_SECS: u64 = 3600;

/// How long to wait after `consecutive_failures` failures.
fn backoff_secs(consecutive_failures: u32) -> u64 {
    let doublings = consecutive_failures.saturating_sub(1).min(20);
    CONVERSION_BACKOFF_BASE_SECS
        .saturating_mul(1u64 << doublings)
        .min(CONVERSION_BACKOFF_CAP_SECS)
}

/// How long the worker waits before retrying after a failed conversion.
///
/// One counter covers per-receive, auto-convert and deactivation, since they
/// usually convert against the one active token and a failure in one predicts
/// a failure in the others. A deactivation still owed for a previously active
/// token shares it too, so its failures delay the active token's conversions.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct ConversionBackoff {
    consecutive_failures: u32,
    /// Unix timestamp of the most recent failure. Zero when closed.
    last_failure_at: u64,
}

impl ConversionBackoff {
    /// Remaining wait, or `None` when a task may run now.
    fn retry_delay(&self) -> Option<Duration> {
        if self.consecutive_failures == 0 {
            return None;
        }
        let wait = backoff_secs(self.consecutive_failures);
        let remaining = self
            .last_failure_at
            .saturating_add(wait)
            .saturating_sub(now_secs());
        // Clamped because `last_failure_at` comes from the wall clock: a clock
        // that jumped backwards, or a device that booted without one, would
        // otherwise yield a wait of decades that nothing here can clear.
        match remaining.min(wait) {
            0 => None,
            remaining => Some(Duration::from_secs(remaining)),
        }
    }

    fn record_failure(&mut self) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_failure_at = now_secs();
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether this state is unusable: recorded more than a cap ago, so the
    /// next failure would start at the ceiling, or stamped in the future by a
    /// clock that has since been corrected.
    fn is_stale(&self) -> bool {
        if self.consecutive_failures == 0 {
            return false;
        }
        let now = now_secs();
        now.saturating_sub(self.last_failure_at) > CONVERSION_BACKOFF_CAP_SECS
            || self.last_failure_at > now
    }
}

/// A pending per-receive conversion with its processing state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PendingConversion {
    payment_id: String,
    #[serde(default)]
    state: PendingState,
    /// Unix timestamp when this task was queued.
    #[serde(default)]
    created_at: u64,
    /// Set when a deferred entry is handed back to the worker, by its sent leg
    /// being seen or by the timeout. A woken entry is handed out even while a
    /// retry delay runs.
    #[serde(default)]
    woken: bool,
}

impl PendingConversion {
    /// Whether the task has tried to convert and now only settles from how
    /// its swap ended.
    fn is_settling(&self) -> bool {
        self.state == PendingState::Deferred || self.woken
    }

    /// Whether the task was queued longer ago than the timeout.
    fn is_past_timeout(&self, now: u64) -> bool {
        now.saturating_sub(self.created_at) > DEFERRED_TASK_TIMEOUT_SECS
    }
}

/// Result of processing a per-receive conversion task.
enum PerReceiveResult {
    /// The received payment's status is settled.
    Done { converted: bool },
    /// The outcome is not yet known: defer until the sent leg is seen or
    /// the timeout expires.
    Retry,
}

/// The queue as persisted, so a restart restores both halves together and
/// they cannot disagree about what is still pending.
#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct PendingQueue {
    pub(super) per_receive: Vec<PendingConversion>,
    /// Tokens awaiting conversion back to bitcoin. A list because two can be
    /// pending at once, and dropping either strands that balance.
    pub(super) deactivations: Vec<String>,
}

impl<'de> Deserialize<'de> for PendingQueue {
    /// Restores either the current queue shape or the previous per-receive
    /// only pending conversions.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Stored {
            Queue {
                #[serde(default)]
                per_receive: Vec<PendingConversion>,
                #[serde(default)]
                deactivations: Vec<String>,
            },
            PerReceiveOnly(Vec<PendingConversion>),
        }
        Ok(match Stored::deserialize(deserializer)? {
            Stored::Queue {
                per_receive,
                deactivations,
            } => PendingQueue {
                per_receive,
                deactivations,
            },
            Stored::PerReceiveOnly(per_receive) => PendingQueue {
                per_receive,
                deactivations: Vec::new(),
            },
        })
    }
}

/// Internal state of the conversion queue.
struct ConversionQueueState {
    /// Ordered list of pending per-receive conversions.
    per_receive: Vec<PendingConversion>,
    /// Tokens awaiting conversion back to bitcoin, oldest first.
    deactivations: Vec<String>,
    /// Whether a batch sweep of excess bitcoin is due.
    auto_convert_pending: bool,
    /// Delay applied to every task after a failed conversion.
    backoff: ConversionBackoff,
}

/// A priority queue that serializes conversion tasks.
///
/// Per-receive tasks always execute before auto-convert. Items remain in the
/// queue while being processed (dequeue after completion) so that dedup and
/// collapse continue to work during processing.
pub(crate) struct ConversionQueue {
    state: Mutex<ConversionQueueState>,
    pub(crate) notify: Arc<Notify>,
    storage: Arc<dyn Storage>,
}

impl ConversionQueue {
    pub fn new(storage: Arc<dyn Storage>) -> Self {
        Self {
            state: Mutex::new(ConversionQueueState {
                per_receive: Vec::new(),
                deactivations: Vec::new(),
                auto_convert_pending: false,
                backoff: ConversionBackoff::default(),
            }),
            notify: Arc::new(Notify::new()),
            storage,
        }
    }

    /// A queue holding what the previous session left pending, and its retry
    /// delay. Built before the queue is shared, so no token change or arriving
    /// payment can overwrite the saved state before it is read.
    pub async fn load(storage: Arc<dyn Storage>) -> Self {
        let queue = Self::new(Arc::clone(&storage));
        let cache = ObjectCacheRepository::new(storage);
        match cache.fetch_pending_conversions().await {
            Ok(Some(saved)) => {
                if !saved.per_receive.is_empty() || !saved.deactivations.is_empty() {
                    info!(
                        "Recovering {} pending conversion(s) and {:?} from previous session",
                        saved.per_receive.len(),
                        saved.deactivations
                    );
                }
                queue.restore_pending(saved).await;
            }
            Ok(None) => {}
            Err(e) => warn!("Failed to load pending conversions for recovery: {e:?}"),
        }
        match cache.fetch_conversion_backoff().await {
            Ok(Some(backoff)) => queue.restore_backoff(backoff).await,
            Ok(None) => {}
            Err(e) => warn!("Failed to load conversion backoff for recovery: {e:?}"),
        }
        queue
    }

    /// How long until the next task may run, or `None` if one may run now.
    pub async fn retry_delay(&self) -> Option<Duration> {
        self.state.lock().await.backoff.retry_delay()
    }

    /// Record a failed conversion. Returns how long until the next attempt is
    /// due, and how many failures have now run consecutively.
    pub async fn record_failure(&self) -> (u64, u32) {
        let mut state = self.state.lock().await;
        state.backoff.record_failure();
        let failures = state.backoff.consecutive_failures;
        self.persist_backoff(&state).await;
        (backoff_secs(failures), failures)
    }

    /// Reset the failure count to zero, so the next task is due immediately.
    pub async fn clear_backoff(&self) {
        let mut state = self.state.lock().await;
        state.backoff.reset();
        self.persist_backoff(&state).await;
        self.notify.notify_one();
    }

    /// Install the delay saved by a previous session, dropping it if stale.
    async fn restore_backoff(&self, backoff: ConversionBackoff) {
        if backoff.is_stale() {
            debug!("Discarding stale conversion backoff: {backoff:?}");
            let cache = ObjectCacheRepository::new(self.storage.clone());
            if let Err(e) = cache.delete_conversion_backoff().await {
                warn!("Failed to delete stale conversion backoff: {e:?}");
            }
            return;
        }
        self.state.lock().await.backoff = backoff;
    }

    async fn persist_backoff(&self, state: &ConversionQueueState) {
        let cache = ObjectCacheRepository::new(self.storage.clone());
        let result = if state.backoff == ConversionBackoff::default() {
            cache.delete_conversion_backoff().await
        } else {
            cache.save_conversion_backoff(&state.backoff).await
        };
        if let Err(e) = result {
            warn!("Failed to persist conversion backoff: {e:?}");
        }
    }

    /// Queue a per-receive conversion task. Deduplicates by `payment_id`.
    /// Persists the pending list for restart recovery.
    pub async fn push_per_receive(&self, payment_id: String) {
        let mut state = self.state.lock().await;
        if !state.per_receive.iter().any(|p| p.payment_id == payment_id) {
            state.per_receive.push(PendingConversion {
                payment_id,
                state: PendingState::Ready,
                created_at: now_secs(),
                woken: false,
            });
            self.persist_pending(&state).await;
            self.notify.notify_one();
        }
    }

    /// Queue an auto-convert task. Collapses multiple triggers into one.
    /// Does not override a pending deactivation task.
    pub async fn push_auto_convert(&self) {
        let mut state = self.state.lock().await;
        if !state.auto_convert_pending {
            state.auto_convert_pending = true;
            self.notify.notify_one();
        }
    }

    /// Queue a deactivation conversion task. Overrides any pending auto-convert.
    pub async fn push_deactivation(&self, token_identifier: String) {
        let mut state = self.state.lock().await;
        if state.deactivations.contains(&token_identifier) {
            return;
        }
        debug!("Queuing deactivation conversion for token {token_identifier}");
        state.deactivations.push(token_identifier);
        self.persist_pending(&state).await;
        self.notify.notify_one();
    }

    /// Clear a pending auto-convert task if one exists.
    /// Used after a successful per-receive conversion to prevent auto-convert
    /// from running with a stale balance before the next sync completes.
    pub async fn clear_pending_auto_convert(&self) {
        let mut state = self.state.lock().await;
        state.auto_convert_pending = false;
    }

    /// Install the queue saved by a previous session.
    ///
    /// Entries keep the creation time they were saved with, so one that
    /// predates a restored failure is gated like any other stale entry.
    async fn restore_pending(&self, queue: PendingQueue) {
        let mut state = self.state.lock().await;
        state.per_receive = queue.per_receive;
        state.deactivations = queue.deactivations;
    }

    /// Whether a per-receive task is queued that may still convert.
    pub async fn has_runnable_per_receive(&self) -> bool {
        let state = self.state.lock().await;
        state.per_receive.iter().any(|p| !p.is_settling())
    }

    /// Drops the work queued for the token being left: every per-receive task
    /// yet to convert, the batch sweep, and a deactivation owed for the token
    /// being activated. A per-receive task that already tried to convert is
    /// kept to settle from how its swap ended, as is a deactivation owed for
    /// any other token. Returns the payment ids of the cleared per-receive tasks.
    pub async fn clear_for_token_change(&self, new_token: Option<&str>) -> Vec<String> {
        let mut state = self.state.lock().await;
        let (settling, cleared): (Vec<_>, Vec<_>) = state
            .per_receive
            .drain(..)
            .partition(PendingConversion::is_settling);
        state.per_receive = settling;
        let cleared: Vec<String> = cleared.into_iter().map(|p| p.payment_id).collect();
        state.auto_convert_pending = false;
        // A deactivation for any other token still has to run: dropping it
        // strands that balance with nothing left to convert it back.
        if let Some(new_token) = new_token {
            state.deactivations.retain(|pending| pending != new_token);
        }
        self.persist_pending(&state).await;
        cleared
    }

    /// Defers a per-receive task until its sent leg is seen or the timeout
    /// hands it back. A task a token change dropped during its attempt is
    /// queued again, to settle from how its swap ended.
    pub async fn defer_task(&self, payment_id: &str) {
        let mut state = self.state.lock().await;
        match state
            .per_receive
            .iter_mut()
            .find(|p| p.payment_id == payment_id)
        {
            Some(pending) => {
                pending.state = PendingState::Deferred;
                pending.woken = false;
            }
            None => state.per_receive.push(PendingConversion {
                payment_id: payment_id.to_string(),
                state: PendingState::Deferred,
                created_at: now_secs(),
                woken: false,
            }),
        }
        self.persist_pending(&state).await;
    }

    /// Returns the next task to process without removing it.
    /// Per-receive tasks take priority over auto-convert/deactivation.
    /// Skips deferred per-receive tasks, and while the delay from a previous
    /// failure runs yields only a woken one.
    #[cfg(test)]
    #[cfg(feature = "sqlite")]
    pub async fn next_task(&self) -> Option<ConversionTask> {
        self.next_task_or_delay().await.ok()?
    }

    /// The next task, or `Err(remaining)` when one is queued but the retry
    /// delay has not elapsed. Both come from a single read of the clock, so a
    /// caller cannot see "delayed" here and "not delayed" a moment later and
    /// park itself with no timer armed.
    pub async fn next_task_or_delay(&self) -> Result<Option<ConversionTask>, Duration> {
        let state = self.state.lock().await;
        if let Some(pending) = state.per_receive.iter().find(|p| p.woken) {
            return Ok(Some(ConversionTask::PerReceive(pending.payment_id.clone())));
        }
        // Every other task waits out the delay, a newly received payment included.
        if let Some(remaining) = state.backoff.retry_delay() {
            return Err(remaining);
        }
        let ready = state
            .per_receive
            .iter()
            .find(|p| p.state != PendingState::Deferred);
        if let Some(pending) = ready {
            return Ok(Some(ConversionTask::PerReceive(pending.payment_id.clone())));
        }
        // A deactivation is a user action, so it outranks the batch sweep.
        if let Some(token) = state.deactivations.first() {
            return Ok(Some(ConversionTask::Deactivation(token.clone())));
        }
        Ok(state
            .auto_convert_pending
            .then_some(ConversionTask::AutoConvert))
    }

    /// Remove a completed task from the queue.
    /// Persists the updated pending list for per-receive tasks.
    pub async fn complete_task(&self, task: &ConversionTask) {
        let mut state = self.state.lock().await;
        match task {
            ConversionTask::PerReceive(id) => {
                state.per_receive.retain(|p| p.payment_id != *id);
                self.persist_pending(&state).await;
            }
            ConversionTask::AutoConvert => state.auto_convert_pending = false,
            ConversionTask::Deactivation(token) => {
                state.deactivations.retain(|pending| pending != token);
                self.persist_pending(&state).await;
            }
        }
    }

    /// Wakes the deferred task whose deterministic `transfer_id` is
    /// `sent_leg_id`, and returns the task's payment id.
    pub async fn wake_by_sent_leg(&self, sent_leg_id: &str) -> Option<String> {
        let mut state = self.state.lock().await;
        let payment_id = {
            let pending = state.per_receive.iter_mut().find(|p| {
                p.state == PendingState::Deferred
                    && per_receive_transfer_id(&p.payment_id).to_string() == sent_leg_id
            })?;
            pending.state = PendingState::Ready;
            pending.woken = true;
            pending.payment_id.clone()
        };
        self.persist_pending(&state).await;
        self.notify.notify_one();
        Some(payment_id)
    }

    /// Hands deferred tasks past the timeout back to the worker, and returns
    /// their payment ids.
    pub async fn wake_expired_tasks(&self) -> Vec<String> {
        let now = now_secs();
        let mut state = self.state.lock().await;
        let mut timed_out = Vec::new();
        for pending in &mut state.per_receive {
            if pending.state == PendingState::Deferred && pending.is_past_timeout(now) {
                pending.state = PendingState::Ready;
                pending.woken = true;
                timed_out.push(pending.payment_id.clone());
            }
        }
        if !timed_out.is_empty() {
            self.persist_pending(&state).await;
            self.notify.notify_one();
        }
        timed_out
    }

    /// Whether the task was handed back after being deferred and was queued
    /// longer ago than the timeout.
    pub async fn is_timed_out(&self, payment_id: &str) -> bool {
        let now = now_secs();
        let state = self.state.lock().await;
        state
            .per_receive
            .iter()
            .any(|p| p.payment_id == payment_id && p.woken && p.is_past_timeout(now))
    }

    /// Persist the per-receive queue for restart recovery.
    async fn persist_pending(&self, state: &ConversionQueueState) {
        let cache = ObjectCacheRepository::new(self.storage.clone());
        if state.per_receive.is_empty() && state.deactivations.is_empty() {
            if let Err(e) = cache.delete_pending_conversions().await {
                warn!("Failed to delete pending conversions cache: {e:?}");
            }
            return;
        }
        let queue = PendingQueue {
            per_receive: state.per_receive.clone(),
            deactivations: state.deactivations.clone(),
        };
        if let Err(e) = cache.save_pending_conversions(&queue).await {
            warn!("Failed to persist pending conversions: {e:?}");
        }
    }
}

impl StableBalance {
    /// Spawns the unified conversion worker that processes all conversion tasks.
    ///
    /// The worker:
    /// 1. Waits for the initial sync to complete
    /// 2. Queues a cold-start auto-convert
    /// 3. Processes tasks serially (per-receive first, then auto-convert)
    pub(crate) fn spawn_conversion_worker(&self, mut shutdown_receiver: watch::Receiver<()>) {
        let stable_balance = self.clone();

        platform_utils::spawn(async move {
            // Pre-warm effective values cache
            if let Some(token_id) = stable_balance.get_active_token_identifier().await
                && let Err(e) = stable_balance
                    .core
                    .get_or_init_effective_values(&token_id)
                    .await
            {
                warn!("Failed to pre-warm effective values: {e:?}");
            }

            // Wait for initial sync before processing any tasks
            tokio::select! {
                _ = shutdown_receiver.changed() => {
                    info!("Conversion worker shutdown before initial sync");
                    return;
                }
                () = stable_balance.core.synced_notify.notified() => {
                    debug!("Conversion worker: initial sync completed");
                }
            }

            // Cold-start: queue auto-convert for any existing excess balance
            stable_balance.core.queue.push_auto_convert().await;

            // Main processing loop
            debug!("Conversion worker: entering main loop");
            loop {
                // Register notify future BEFORE checking the queue to avoid missed wakeups
                let notified = stable_balance.core.queue.notify.notified();

                // Drain all available tasks. The delay comes back from the
                // same call that withheld the task, so the sleep below
                // cannot miss a deadline that passed between two reads.
                let retry_delay = loop {
                    match stable_balance.core.queue.next_task_or_delay().await {
                        Ok(Some(task)) => stable_balance.process_task(&task).await,
                        Ok(None) => break None,
                        Err(remaining) => break Some(remaining),
                    }
                };

                debug!(
                    "Conversion worker: queue drained, waiting for new tasks (retry in {retry_delay:?})"
                );
                tokio::select! {
                    _ = shutdown_receiver.changed() => {
                        info!("Conversion worker shutdown");
                        return;
                    }
                    () = notified => {
                        debug!("Conversion worker: woken by notify");
                    }
                    () = sleep(retry_delay.unwrap_or_default()), if retry_delay.is_some() => {
                        debug!("Conversion worker: woken by backoff expiry");
                    }
                }
            }
        });
    }

    /// Run one dequeued task and settle it on the queue.
    async fn process_task(&self, task: &ConversionTask) {
        debug!("Conversion worker: processing task {task:?}");
        let converted = match task {
            ConversionTask::PerReceive(payment_id) => {
                match self.process_per_receive(payment_id.clone()).await {
                    PerReceiveResult::Done { converted } => {
                        self.core.queue.complete_task(task).await;
                        if converted {
                            // Clear any pending auto-convert: the local balance
                            // is stale until sync completes. The next Synced event
                            // will re-queue auto-convert if there's still excess.
                            self.core.queue.clear_pending_auto_convert().await;
                        }
                        converted
                    }
                    PerReceiveResult::Retry => {
                        // Mark as deferred so next_task skips it until its
                        // sent leg is seen or the timeout hands it back
                        debug!("Conversion worker: deferring task {task:?}");
                        self.core.queue.defer_task(payment_id).await;
                        return;
                    }
                }
            }
            ConversionTask::AutoConvert => {
                // Settled either way. `auto_convert` reads a local balance
                // snapshot, so retrying it without a sync in between can send
                // sats that are already at the pool. `Synced` re-queues it, and
                // the retry delay decides when it may run.
                let converted = self
                    .try_conversion(
                        StableBalanceConversionKind::AutoConvert,
                        self.auto_convert(),
                    )
                    .await
                    .unwrap_or(false);
                self.core.queue.complete_task(task).await;
                converted
            }
            ConversionTask::Deactivation(token_id) => {
                let Ok(converted) = self
                    .try_conversion(
                        StableBalanceConversionKind::Deactivation,
                        self.deactivation_convert(token_id),
                    )
                    .await
                else {
                    return;
                };
                self.core.queue.complete_task(task).await;
                // Cleared on any settled outcome, not just a conversion. There
                // is nothing left to convert when the token balance is zero or
                // below the pool minimum, and keeping it in the saved queue
                // would run it again on every start.
                converted
            }
        };

        debug!("Conversion worker: completed task {task:?} (converted={converted})");
        if converted {
            self.emit_conversion_completed().await;
        }
    }

    /// Await a conversion, recording its outcome against the retry delay.
    /// `Ok(false)` means it settled with nothing to convert, or is still
    /// settling in the background.
    async fn try_conversion(
        &self,
        kind: StableBalanceConversionKind,
        conversion: impl Future<Output = Result<bool, ConversionError>>,
    ) -> Result<bool, ()> {
        match conversion.await {
            Ok(converted) => {
                self.record_conversion_success(converted).await;
                Ok(converted)
            }
            Err(e) if e.is_pending() => {
                info!("{kind:?} conversion is still settling: {e}");
                Ok(false)
            }
            Err(e) => {
                self.record_conversion_failure(kind, &e).await;
                Err(())
            }
        }
    }

    /// Process a per-receive conversion task, settling the received payment's
    /// status whenever the outcome is known.
    ///
    /// Returns `Retry` while it is not, so the task is deferred until its sent leg
    /// is seen or the timeout hands it back.
    async fn process_per_receive(&self, payment_id: String) -> PerReceiveResult {
        if self.core.queue.is_timed_out(&payment_id).await {
            warn!("Per-receive conversion timed out for {payment_id}");
            return if self
                .core
                .settle_timed_out(&self.event_emitter, &payment_id)
                .await
            {
                PerReceiveResult::Done { converted: false }
            } else {
                PerReceiveResult::Retry
            };
        }
        match self.per_receive_convert(&payment_id).await {
            Ok(outcome) => self.settle_per_receive(&payment_id, outcome).await,
            Err(e) if e.is_pending() => {
                info!("Per-receive conversion for {payment_id} is still settling: {e}");
                PerReceiveResult::Retry
            }
            Err(e) => match self.core.sent_leg_outcome(&payment_id).await {
                Some(PerReceiveOutcome::AlreadyConverted) => {
                    warn!("Per-receive conversion for {payment_id} ran, then failed: {e:?}");
                    self.settle_per_receive(&payment_id, PerReceiveOutcome::Converted)
                        .await
                }
                Some(PerReceiveOutcome::ConversionFailed) => {
                    self.record_conversion_failure(StableBalanceConversionKind::PerReceive, &e)
                        .await;
                    self.settle_per_receive(&payment_id, PerReceiveOutcome::ConversionFailed)
                        .await
                }
                _ => {
                    self.record_conversion_failure(StableBalanceConversionKind::PerReceive, &e)
                        .await;
                    warn!("Per-receive conversion failed for {payment_id}, deferring: {e:?}");
                    PerReceiveResult::Retry
                }
            },
        }
    }

    /// Finalises the received payment's status for `outcome`, or defers the
    /// task while the outcome is unknown.
    async fn settle_per_receive(
        &self,
        payment_id: &str,
        outcome: PerReceiveOutcome,
    ) -> PerReceiveResult {
        let Some(status) = outcome.terminal_status() else {
            debug!("Per-receive conversion for {payment_id}: swap outcome unknown, deferring");
            return PerReceiveResult::Retry;
        };
        if status == ConversionStatus::Completed {
            self.core.link_legs_if_unlinked(payment_id).await;
        }
        if self
            .core
            .finalize_and_emit(&self.event_emitter, payment_id, status)
            .await
            .is_err()
        {
            return PerReceiveResult::Retry;
        }
        self.record_conversion_success(outcome.converted()).await;
        PerReceiveResult::Done {
            converted: outcome.converted(),
        }
    }

    /// Delay the next attempt and emit `StableBalanceConversionFailed`, so a
    /// conversion that keeps failing is visible rather than only slow.
    async fn record_conversion_failure(
        &self,
        conversion: StableBalanceConversionKind,
        error: &ConversionError,
    ) {
        let (delay_secs, failures) = self.core.queue.record_failure().await;
        // A per-receive is not retried: its sats go to the batch sweep, which
        // reports its own failures.
        let retry_in_secs =
            (conversion != StableBalanceConversionKind::PerReceive).then_some(delay_secs);
        warn!(
            "{conversion:?} conversion failed ({failures} in a row), conversions delayed {delay_secs}s: {error:?}"
        );
        self.event_emitter
            .emit(&SdkEvent::StableBalanceConversionFailed {
                conversion,
                error: error.to_string(),
                retry_in_secs,
            })
            .await;
    }

    /// Reset the delay once a conversion has actually run. A skipped
    /// conversion leaves it alone: declining to convert says nothing about
    /// whether the pool works.
    async fn record_conversion_success(&self, converted: bool) {
        if converted {
            self.core.queue.clear_backoff().await;
        }
    }
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests;
