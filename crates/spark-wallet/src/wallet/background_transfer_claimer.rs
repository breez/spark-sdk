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
mod tests {
    use std::pin::pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use futures::FutureExt;
    use platform_utils::tokio::{self, sync::Semaphore};

    use super::*;

    /// Longer than any test runs, for a wait that only the run may end.
    const NO_LIMIT: Duration = Duration::from_secs(60);
    const SHORT_WAIT: Duration = Duration::from_millis(20);

    /// A claimer whose run finds `listed` transfers and then blocks until it is
    /// released. With `listed` unset it reads no page of its list.
    struct FakeClaimer {
        listed: Option<usize>,
        progress: ClaimProgress,
        failing: AtomicBool,
        releases: Semaphore,
        started: watch::Sender<usize>,
        finished: watch::Sender<usize>,
        running: AtomicUsize,
        most_running: AtomicUsize,
    }

    impl FakeClaimer {
        fn new(listed: Option<usize>) -> Arc<Self> {
            Arc::new(Self {
                listed,
                progress: ClaimProgress::default(),
                failing: AtomicBool::new(false),
                releases: Semaphore::new(0),
                started: watch::Sender::default(),
                finished: watch::Sender::default(),
                running: AtomicUsize::new(0),
                most_running: AtomicUsize::new(0),
            })
        }

        fn release_one(&self) {
            self.releases.add_permits(1);
        }

        async fn wait_started(&self, runs: usize) {
            wait_for_runs(&self.started, runs).await;
        }

        async fn wait_finished(&self, runs: usize) {
            wait_for_runs(&self.finished, runs).await;
        }
    }

    async fn wait_for_runs(counter: &watch::Sender<usize>, runs: usize) {
        let mut counter = counter.subscribe();
        in_time(counter.wait_for(|count| *count >= runs))
            .await
            .unwrap();
    }

    /// Lowers the number of runs in progress also when a run is dropped halfway.
    struct Running<'a>(&'a AtomicUsize);

    impl Drop for Running<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[macros::async_trait]
    impl ClaimAll for FakeClaimer {
        async fn claim_all(&self) -> ClaimResult {
            let running = self
                .running
                .fetch_add(1, Ordering::SeqCst)
                .saturating_add(1);
            let _running = Running(&self.running);
            self.most_running.fetch_max(running, Ordering::SeqCst);
            self.progress.list_started();
            if let Some(listed) = self.listed {
                self.progress.set_left(listed);
            }
            self.started.send_modify(|started| *started += 1);

            self.releases.acquire().await.unwrap().forget();

            self.finished.send_modify(|finished| *finished += 1);
            if self.failing.load(Ordering::SeqCst) {
                return Err(SparkWalletError::Generic(
                    "operators unreachable".to_string(),
                ));
            }
            Ok(Vec::new())
        }
    }

    fn start(claimer: &Arc<FakeClaimer>) -> (BackgroundTransferClaimer, watch::Sender<()>) {
        let (cancel, cancellation_token) = watch::channel(());
        let background = BackgroundTransferClaimer::start(
            claimer.clone(),
            claimer.progress.clone(),
            cancellation_token,
        );
        (background, cancel)
    }

    async fn in_time<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .expect("still waiting after 5 seconds")
    }

    #[macros::async_test_all]
    async fn callers_share_the_run_after_the_one_in_progress() {
        let claimer = FakeClaimer::new(None);
        let (background, _cancel) = start(&claimer);

        // The first poll of a call sends its request.
        let mut first = pin!(background.request_claim_and_wait(NO_LIMIT));
        assert!(first.as_mut().now_or_never().is_none());
        claimer.wait_started(1).await;
        let mut later = pin!(async {
            tokio::join!(
                background.request_claim_and_wait(NO_LIMIT),
                background.request_claim_and_wait(NO_LIMIT),
                background.request_claim_and_wait(NO_LIMIT)
            )
        });
        assert!(later.as_mut().now_or_never().is_none());

        claimer.release_one();
        in_time(first).await.unwrap();
        claimer.wait_started(2).await;
        assert!(
            later.as_mut().now_or_never().is_none(),
            "a run that started before the call must not answer it"
        );

        claimer.release_one();
        let (second, third, fourth) = in_time(later).await;
        assert!(second.is_ok() && third.is_ok() && fourth.is_ok());
        assert_eq!(*claimer.started.borrow(), 2);
        assert_eq!(claimer.most_running.load(Ordering::SeqCst), 1);
    }

    #[macros::async_test_all]
    async fn a_wait_ends_at_max_wait_while_the_run_goes_on() {
        let claimer = FakeClaimer::new(Some(5));
        let (background, _cancel) = start(&claimer);

        in_time(background.request_claim_and_wait(SHORT_WAIT))
            .await
            .unwrap();
        assert_eq!(claimer.progress.left(), 5);
        assert_eq!(*claimer.finished.borrow(), 0);

        claimer.release_one();
        claimer.wait_finished(1).await;
        // Leaves the task time to start a run it should not start.
        tokio::time::sleep(SHORT_WAIT).await;
        assert_eq!(*claimer.started.borrow(), 1);
    }

    #[macros::async_test_all]
    async fn a_run_older_than_max_wait_is_not_waited_for_again() {
        let claimer = FakeClaimer::new(Some(5));
        let (background, _cancel) = start(&claimer);
        in_time(background.request_claim_and_wait(SHORT_WAIT))
            .await
            .unwrap();
        // The run started after that call, so it can still be younger than the wait.
        tokio::time::sleep(SHORT_WAIT).await;

        let at_once = background.request_claim_and_wait(SHORT_WAIT).now_or_never();

        assert!(matches!(at_once, Some(Ok(()))), "{at_once:?}");
        assert_eq!(*claimer.finished.borrow(), 0);
    }

    #[macros::async_test_all]
    async fn a_wait_lasts_until_the_first_page_of_the_list_is_read() {
        let claimer = FakeClaimer::new(None);
        let (background, _cancel) = start(&claimer);

        let mut waiting = pin!(background.request_claim_and_wait(SHORT_WAIT));
        let well_after_max_wait =
            tokio::time::timeout(Duration::from_millis(100), waiting.as_mut()).await;
        assert!(well_after_max_wait.is_err());

        claimer.progress.raise_left_to(5);
        in_time(waiting).await.unwrap();
        assert_eq!(*claimer.finished.borrow(), 0);
    }

    #[macros::async_test_all]
    async fn a_page_read_by_an_earlier_run_does_not_end_the_wait() {
        let claimer = FakeClaimer::new(None);
        let (background, _cancel) = start(&claimer);
        claimer.progress.set_left(0);

        let mut waiting = pin!(background.request_claim_and_wait(SHORT_WAIT));
        let well_after_max_wait =
            tokio::time::timeout(Duration::from_millis(100), waiting.as_mut()).await;
        assert!(well_after_max_wait.is_err());

        claimer.progress.raise_left_to(5);
        in_time(waiting).await.unwrap();
        assert_eq!(claimer.progress.left(), 5);
    }

    #[macros::async_test_all]
    async fn a_list_that_could_not_be_read_is_reported_until_it_is_read() {
        let claimer = FakeClaimer::new(None);
        let (background, _cancel) = start(&claimer);
        // A first page was read, and a later one failed after the wait ended.
        let mut waiting = pin!(background.request_claim_and_wait(SHORT_WAIT));
        assert!(waiting.as_mut().now_or_never().is_none());
        claimer.wait_started(1).await;
        claimer.progress.raise_left_to(100);
        in_time(waiting).await.unwrap();
        claimer.progress.list_failed(SparkWalletError::Generic(
            "operators unreachable".to_string(),
        ));

        let failed = in_time(background.request_claim_and_wait(SHORT_WAIT)).await;
        assert!(
            matches!(&failed, Err(SparkWalletError::Generic(m)) if m == "operators unreachable"),
            "{failed:?}"
        );

        claimer.progress.set_left(5);
        in_time(background.request_claim_and_wait(SHORT_WAIT))
            .await
            .unwrap();
    }

    #[macros::async_test_all]
    async fn a_failed_run_reaches_the_waiting_caller() {
        let claimer = FakeClaimer::new(None);
        let (background, _cancel) = start(&claimer);

        claimer.failing.store(true, Ordering::SeqCst);
        claimer.release_one();
        let failed = in_time(background.request_claim_and_wait(NO_LIMIT)).await;
        assert!(
            matches!(&failed, Err(SparkWalletError::Generic(m)) if m == "operators unreachable"),
            "{failed:?}"
        );

        claimer.failing.store(false, Ordering::SeqCst);
        claimer.release_one();
        in_time(background.request_claim_and_wait(NO_LIMIT))
            .await
            .unwrap();
    }

    #[macros::async_test_all]
    async fn shutdown_stops_a_run_in_progress() {
        let claimer = FakeClaimer::new(None);
        let (background, cancel) = start(&claimer);
        let mut waiting = pin!(background.request_claim_and_wait(NO_LIMIT));
        assert!(waiting.as_mut().now_or_never().is_none());
        claimer.wait_started(1).await;

        cancel.send(()).unwrap();

        in_time(cancel.closed()).await;
        assert_eq!(claimer.running.load(Ordering::SeqCst), 0);
        assert!(in_time(waiting).await.is_err());
        let after_shutdown = in_time(background.request_claim_and_wait(NO_LIMIT)).await;
        assert!(
            matches!(&after_shutdown, Err(SparkWalletError::Generic(m)) if m.contains("claiming has stopped")),
            "{after_shutdown:?}"
        );
        assert_eq!(*claimer.finished.borrow(), 0);
    }
}
