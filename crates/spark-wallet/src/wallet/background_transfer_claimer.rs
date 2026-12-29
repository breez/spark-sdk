use std::sync::Arc;
use std::time::Duration;

use platform_utils::time::Instant;
use platform_utils::tokio;
use platform_utils::tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::{SparkWalletError, model::WalletTransfer};

pub(super) type ClaimResult = Result<Vec<WalletTransfer>, SparkWalletError>;

/// How far the claiming of incoming transfers has come.
#[derive(Clone, Default)]
pub(super) struct ClaimProgress(watch::Sender<Progress>);

#[derive(Default)]
struct Progress {
    /// The number of transfers found but not claimed.
    left: u32,
    /// Whether the latest run has read the first page of its list. Until then
    /// `left` is what the run before it left.
    first_page_read: bool,
    /// Why the list could not be read, until it is read to the end again.
    list_error: Option<SparkWalletError>,
}

impl ClaimProgress {
    /// Called when a run starts to read its list.
    pub(super) fn list_started(&self) {
        self.0
            .send_modify(|progress| progress.first_page_read = false);
    }

    /// Sets the number left once the whole list has been read.
    pub(super) fn set_left(&self, count: usize) {
        self.0.send_replace(Progress {
            left: saturated(count),
            first_page_read: true,
            list_error: None,
        });
    }

    /// Sets the number left after a page has been read, unless it is already higher.
    pub(super) fn raise_left_to(&self, count: usize) {
        self.0.send_modify(|progress| {
            progress.left = progress.left.max(saturated(count));
            progress.first_page_read = true;
        });
    }

    pub(super) fn one_claimed(&self) {
        self.0.send_modify(|progress| {
            progress.left = progress.left.saturating_sub(1);
        });
    }

    pub(super) fn list_failed(&self, error: SparkWalletError) {
        self.0
            .send_modify(|progress| progress.list_error = Some(error));
    }

    pub(super) fn left(&self) -> u32 {
        self.0.borrow().left
    }

    pub(super) fn list_error(&self) -> Option<SparkWalletError> {
        self.0.borrow().list_error.clone()
    }

    pub(super) async fn wait_for_first_page(&self) {
        drop(
            self.0
                .subscribe()
                .wait_for(|progress| progress.first_page_read)
                .await,
        );
    }
}

fn saturated(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// What the background task runs. A trait so that the tests of the waiting
/// rules run without operators.
#[macros::async_trait]
pub(super) trait ClaimAll: Send + Sync {
    /// Claims every transfer waiting for this wallet.
    async fn claim_all(&self) -> ClaimResult;
}

type ClaimRequest = oneshot::Sender<ClaimResult>;

/// Claims incoming transfers on one background task, so that a caller can stop
/// waiting while the claiming goes on.
pub(super) struct BackgroundTransferClaimer {
    requests: mpsc::UnboundedSender<ClaimRequest>,
    progress: ClaimProgress,
    /// When the task started the run it is in. Unset between runs.
    run_started: watch::Sender<Option<Instant>>,
}

impl BackgroundTransferClaimer {
    /// Spawns the task. It calls `claimer.claim_all()` when asked, one call at a
    /// time, until cancelled.
    pub(super) fn start(
        claimer: Arc<impl ClaimAll + 'static>,
        progress: ClaimProgress,
        mut cancellation_token: watch::Receiver<()>,
    ) -> Self {
        let (requests, queue) = mpsc::unbounded_channel();
        let run_started = watch::Sender::default();
        let task = claim_when_requested(claimer, run_started.clone(), queue);
        platform_utils::spawn(async move {
            tokio::select! {
                biased;
                _ = cancellation_token.changed() => info!("Stopping the background transfer claimer"),
                () = task => {}
            }
        });
        Self {
            requests,
            progress,
            run_started,
        }
    }

    /// Asks the task for a run and waits for its result, at most `max_wait`. A caller
    /// that arrives when the run in progress is already older than `max_wait` does
    /// not wait. Neither returns before that run has read the first page of its list:
    /// until then, zero left only means that nobody has looked. A caller that stops
    /// waiting gets the error of the last list read if it failed, because nothing
    /// is being claimed then.
    pub(super) async fn request_claim_and_wait(
        &self,
        max_wait: Duration,
    ) -> Result<(), SparkWalletError> {
        let outran_max_wait = self
            .run_started
            .borrow()
            .is_some_and(|started| started.elapsed() >= max_wait);
        let give_up = async {
            if !outran_max_wait {
                tokio::time::sleep(max_wait).await;
            }
            self.progress.wait_for_first_page().await;
        };
        tokio::select! {
            biased;
            result = self.request_claim() => result.map(drop),
            () = give_up => {
                debug!("Claiming goes on in the background, {} left", self.progress.left());
                self.progress.list_error().map_or(Ok(()), Err)
            }
        }
    }

    /// Waits for a whole run that starts after this call.
    async fn request_claim(&self) -> ClaimResult {
        let (request, answer) = oneshot::channel();
        if self.requests.send(request).is_err() {
            return Err(stopped_error());
        }
        answer.await.unwrap_or_else(|_| Err(stopped_error()))
    }
}

fn stopped_error() -> SparkWalletError {
    SparkWalletError::Generic("claiming has stopped: the wallet is shutting down".to_string())
}

async fn claim_when_requested(
    claimer: Arc<dyn ClaimAll>,
    run_started: watch::Sender<Option<Instant>>,
    mut queue: mpsc::UnboundedReceiver<ClaimRequest>,
) {
    while let Some(request) = queue.recv().await {
        // Taken before the run: a request that arrives while it goes on may be about
        // a transfer the run did not list, so it waits for the next one.
        let mut answered = vec![request];
        while let Ok(request) = queue.try_recv() {
            answered.push(request);
        }
        run_started.send_replace(Some(Instant::now()));
        let result = claimer.claim_all().await;
        run_started.send_replace(None);
        if let Err(e) = &result {
            warn!("Failed to claim pending transfers: {e:?}");
        }
        for request in answered {
            // The result can hold thousands of transfers, so it is not copied for a
            // caller that stopped waiting.
            if !request.is_closed() {
                request.send(result.clone()).ok();
            }
        }
    }
}

#[cfg(test)]
mod tests;
