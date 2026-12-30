//! Schedules the collection of the data a unilateral exit needs.
//!
//! The work itself lives in the spark wallet, which knows which leaves are still
//! missing a chain and how to fetch and store one. Deciding *when* to do it is a
//! wallet-level policy, so it is driven from here: the SDK is what knows an
//! operation has finished and what the integrator configured.

use std::sync::Arc;

use platform_utils::tokio;
use platform_utils::tokio::sync::{Mutex, Notify, oneshot, watch};
use tracing::{trace, warn};

use crate::error::SdkError;

#[macros::async_trait]
impl ExitChainSource for spark_wallet::SparkWallet {
    async fn fetch_missing_exit_chains(&self) -> Result<(), SdkError> {
        Ok(spark_wallet::SparkWallet::fetch_missing_exit_chains(self).await?)
    }
}

/// The collection step this schedules. Implemented by the spark wallet; a
/// separate trait so the scheduling can be tested without one.
#[macros::async_trait]
pub(crate) trait ExitChainSource: Send + Sync {
    async fn fetch_missing_exit_chains(&self) -> Result<(), SdkError>;
}

struct Inner {
    /// Set once the downloader has stopped, so a later waiter is told rather
    /// than left waiting for a pass that will never run.
    stopped: bool,
    /// Callers waiting on the outcome of the pass that is running or about to.
    /// Drained by whichever pass finishes next, so several waiters share one.
    waiters: Vec<oneshot::Sender<Result<(), SdkError>>>,
}

/// Asks the downloader for a collection pass, and can wait for its outcome.
/// Cloneable, and cheap to hold at every call site that finishes an operation.
#[derive(Clone)]
pub(crate) struct ExitChainTrigger {
    notify: Arc<Notify>,
    inner: Arc<Mutex<Inner>>,
}

impl ExitChainTrigger {
    pub(crate) fn new() -> Self {
        Self {
            notify: Arc::new(Notify::new()),
            inner: Arc::new(Mutex::new(Inner {
                stopped: false,
                waiters: Vec::new(),
            })),
        }
    }

    /// Asks for a collection pass and returns. Requests that arrive while one is
    /// running coalesce into a single further pass rather than queueing up.
    pub(crate) fn trigger(&self) {
        self.notify.notify_one();
    }

    /// Asks for a collection pass and waits for one to finish, reporting what it
    /// did. The pass reported on always starts after this call, so it sees
    /// whatever the caller stored before making it. Callers arriving together
    /// share one pass.
    pub(crate) async fn collect(&self) -> Result<(), SdkError> {
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner.lock().await;
            if inner.stopped {
                return Err(stopped_error());
            }
            inner.waiters.push(tx);
        }
        self.notify.notify_one();
        rx.await.unwrap_or_else(|_| Err(stopped_error()))
    }
}

fn stopped_error() -> SdkError {
    SdkError::Generic("exit chain collection is not running".to_string())
}

/// Collects until cancelled, on each request. With `collect_on_start`, the first
/// pass happens without waiting, so chains missed while the wallet was down are
/// picked up at startup; without it the loop only ever collects when asked, which
/// is what a wallet that has turned automatic collection off wants.
pub(crate) async fn run_downloader(
    trigger: ExitChainTrigger,
    source: Arc<dyn ExitChainSource>,
    mut cancellation_token: watch::Receiver<()>,
    collect_on_start: bool,
) {
    let mut collect = collect_on_start;
    loop {
        if collect {
            // Claimed before the pass rather than after it, so a waiter is only
            // ever reported to by a pass that started once it had asked. One
            // reported to by the pass already running would learn about a
            // snapshot taken before its own leaves were stored.
            let waiters = {
                let mut inner = trigger.inner.lock().await;
                inner.waiters.drain(..).collect::<Vec<_>>()
            };
            let result = source.fetch_missing_exit_chains().await;
            if let Err(e) = &result {
                warn!("Failed to collect exit chains: {e:?}");
            }
            for waiter in waiters {
                let _ = waiter.send(result.clone());
            }
        }
        // Only the startup pass is ever skipped; every request is served.
        collect = true;

        tokio::select! {
            // Cancellation first: with a request already pending, both arms are
            // ready and shutdown should not run one more pass.
            biased;
            _ = cancellation_token.changed() => {
                trace!("Stopping exit chain downloader");
                // Dropping the senders reports the stop to anyone still waiting,
                // and the flag reports it to anyone arriving later.
                let mut inner = trigger.inner.lock().await;
                inner.stopped = true;
                inner.waiters.clear();
                return;
            }
            () = trigger.notify.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests;
