use std::sync::{Arc, OnceLock};
use std::time::Duration;

use platform_utils::time::Instant;
use platform_utils::tokio;
use platform_utils::tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::{SparkWalletError, model::WalletTransfer};

pub(super) type ClaimResult = Result<Vec<WalletTransfer>, SparkWalletError>;

/// The number of transfers found but not claimed.
#[derive(Clone, Default)]
pub(super) struct ClaimCount(watch::Sender<Found>);

#[derive(Default)]
struct Found {
    /// Unset until the list has been read once.
    left: Option<u32>,
    /// Why the list could not be read, until it is read to the end again.
    list_error: Option<SparkWalletError>,
}

impl ClaimCount {
    /// Sets the count once the whole list has been read.
    pub(super) fn set(&self, count: usize) {
        self.0.send_replace(Found {
            left: Some(saturated(count)),
            list_error: None,
        });
    }

    /// Sets the count unless it is already higher.
    pub(super) fn raise_to(&self, count: usize) {
        self.0
            .send_modify(|found| found.left = found.left.max(Some(saturated(count))));
    }

    pub(super) fn one_claimed(&self) {
        self.0
            .send_modify(|found| found.left = found.left.map(|left| left.saturating_sub(1)));
    }

    pub(super) fn list_failed(&self, error: SparkWalletError) {
        self.0.send_modify(|found| found.list_error = Some(error));
    }

    /// Zero while unset.
    pub(super) fn get(&self) -> u32 {
        self.0.borrow().left.unwrap_or_default()
    }

    pub(super) fn list_error(&self) -> Option<SparkWalletError> {
        self.0.borrow().list_error.clone()
    }

    async fn wait_until_set(&self) {
        drop(
            self.0
                .subscribe()
                .wait_for(|found| found.left.is_some())
                .await,
        );
    }
}

fn saturated(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[macros::async_trait]
pub(super) trait ClaimPass: Send + Sync {
    /// Lists the transfers waiting for this wallet and claims each of them.
    async fn run(&self, count: &ClaimCount) -> ClaimResult;
}

type ClaimRequest = oneshot::Sender<ClaimResult>;

/// Runs claim passes: on one background job once it is started, on the caller's
/// task until then.
pub(super) struct PendingClaims {
    pass: Arc<dyn ClaimPass>,
    count: ClaimCount,
    max_wait: Duration,
    /// Set once the job is started, and kept after it stops, so that a later
    /// caller gets an error instead of running a pass itself.
    requests: OnceLock<mpsc::UnboundedSender<ClaimRequest>>,
    /// When the job started the pass it is running. Unset between passes.
    pass_started: watch::Sender<Option<Instant>>,
}

impl PendingClaims {
    pub(super) fn new(pass: Arc<dyn ClaimPass>, max_wait: Duration) -> Self {
        Self {
            pass,
            count: ClaimCount::default(),
            max_wait,
            requests: OnceLock::new(),
            pass_started: watch::Sender::default(),
        }
    }

    pub(super) fn count(&self) -> u32 {
        self.count.get()
    }

    /// From here on passes run on a spawned job, one at a time, until cancelled.
    pub(super) fn start_job(&self, mut cancellation_token: watch::Receiver<()>) {
        let (requests, queue) = mpsc::unbounded_channel();
        if self.requests.set(requests).is_err() {
            return;
        }
        let pass = Arc::clone(&self.pass);
        let count = self.count.clone();
        let pass_started = self.pass_started.clone();
        platform_utils::spawn(async move {
            tokio::select! {
                biased;
                _ = cancellation_token.changed() => info!("Stopping the claim job"),
                () = run_requested_passes(pass, count, pass_started, queue) => {}
            }
        });
    }

    /// Waits for a whole pass that starts after this call.
    pub(super) async fn claim(&self) -> ClaimResult {
        match self.requests.get() {
            Some(requests) => request_pass(requests).await,
            None => self.pass.run(&self.count).await,
        }
    }

    /// Like [`Self::claim`], but leaves the job to it after `max_wait`, or at once
    /// when the running pass has already lasted that long: it will not end in time
    /// for this caller either. The wait also lasts until the list has been read
    /// once: before that, a count of zero would only mean that nobody has looked.
    /// If the list could not be read the last time, it returns that error, because
    /// nothing is claimed then. Without a job it waits for the whole pass.
    pub(super) async fn claim_within_limit(&self) -> Result<(), SparkWalletError> {
        let Some(requests) = self.requests.get() else {
            return self.pass.run(&self.count).await.map(drop);
        };
        let outran_the_limit = self
            .pass_started
            .borrow()
            .is_some_and(|started| started.elapsed() >= self.max_wait);
        let limit = async {
            if !outran_the_limit {
                tokio::time::sleep(self.max_wait).await;
            }
            self.count.wait_until_set().await;
        };
        tokio::select! {
            biased;
            result = request_pass(requests) => result.map(drop),
            () = limit => {
                debug!("Claiming goes on in the background, {} left", self.count());
                self.count.list_error().map_or(Ok(()), Err)
            }
        }
    }
}

async fn request_pass(requests: &mpsc::UnboundedSender<ClaimRequest>) -> ClaimResult {
    let (request, answer) = oneshot::channel();
    if requests.send(request).is_err() {
        return Err(stopped_error());
    }
    answer.await.unwrap_or_else(|_| Err(stopped_error()))
}

fn stopped_error() -> SparkWalletError {
    SparkWalletError::Generic("claiming has stopped: the wallet is shutting down".to_string())
}

async fn run_requested_passes(
    pass: Arc<dyn ClaimPass>,
    count: ClaimCount,
    pass_started: watch::Sender<Option<Instant>>,
    mut queue: mpsc::UnboundedReceiver<ClaimRequest>,
) {
    while let Some(request) = queue.recv().await {
        // Taken before the pass: a request that arrives while it runs may be about
        // a transfer the pass did not list, so it waits for the next one.
        let mut answered = vec![request];
        while let Ok(request) = queue.try_recv() {
            answered.push(request);
        }
        pass_started.send_replace(Some(Instant::now()));
        let result = pass.run(&count).await;
        pass_started.send_replace(None);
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

    /// Longer than any test runs, for a wait that the limit must not end.
    const NO_LIMIT: Duration = Duration::from_secs(60);

    /// A pass that finds `listed` transfers and then blocks until it is released.
    /// Unset `listed` leaves the count alone, as when the list is not read yet.
    struct FakePass {
        listed: Option<usize>,
        failing: AtomicBool,
        releases: Semaphore,
        started: watch::Sender<usize>,
        finished: watch::Sender<usize>,
        running: AtomicUsize,
        most_running: AtomicUsize,
    }

    impl FakePass {
        fn new(listed: Option<usize>) -> Arc<Self> {
            Arc::new(Self {
                listed,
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

        async fn wait_started(&self, passes: usize) {
            wait_for_passes(&self.started, passes).await;
        }

        async fn wait_finished(&self, passes: usize) {
            wait_for_passes(&self.finished, passes).await;
        }
    }

    async fn wait_for_passes(counter: &watch::Sender<usize>, passes: usize) {
        let mut counter = counter.subscribe();
        in_time(counter.wait_for(|count| *count >= passes))
            .await
            .unwrap();
    }

    /// Lowers the number of running passes also when a pass is dropped halfway.
    struct Running<'a>(&'a AtomicUsize);

    impl Drop for Running<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[macros::async_trait]
    impl ClaimPass for FakePass {
        async fn run(&self, count: &ClaimCount) -> ClaimResult {
            let running = self
                .running
                .fetch_add(1, Ordering::SeqCst)
                .saturating_add(1);
            let _running = Running(&self.running);
            self.most_running.fetch_max(running, Ordering::SeqCst);
            if let Some(listed) = self.listed {
                count.set(listed);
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

    fn with_job(pass: &Arc<FakePass>, max_wait: Duration) -> (PendingClaims, watch::Sender<()>) {
        let claims = PendingClaims::new(pass.clone(), max_wait);
        let (cancel, cancellation_token) = watch::channel(());
        claims.start_job(cancellation_token);
        (claims, cancel)
    }

    async fn in_time<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .expect("still waiting after 5 seconds")
    }

    #[macros::async_test_all]
    async fn callers_share_the_pass_after_the_running_one() {
        let pass = FakePass::new(None);
        let (claims, _cancel) = with_job(&pass, NO_LIMIT);

        // The first poll of a claim sends its request.
        let mut first = pin!(claims.claim());
        assert!(first.as_mut().now_or_never().is_none());
        pass.wait_started(1).await;
        let mut later =
            pin!(async { tokio::join!(claims.claim(), claims.claim(), claims.claim()) });
        assert!(later.as_mut().now_or_never().is_none());

        pass.release_one();
        in_time(first).await.unwrap();
        pass.wait_started(2).await;
        assert!(
            later.as_mut().now_or_never().is_none(),
            "a pass that started before the call must not answer it"
        );

        pass.release_one();
        let (second, third, fourth) = in_time(later).await;
        assert!(second.is_ok() && third.is_ok() && fourth.is_ok());
        assert_eq!(*pass.started.borrow(), 2);
        assert_eq!(pass.most_running.load(Ordering::SeqCst), 1);
    }

    #[macros::async_test_all]
    async fn a_limited_wait_ends_while_the_pass_goes_on() {
        let pass = FakePass::new(Some(5));
        let (claims, _cancel) = with_job(&pass, Duration::from_millis(20));

        in_time(claims.claim_within_limit()).await.unwrap();
        assert_eq!(claims.count(), 5);
        assert_eq!(*pass.finished.borrow(), 0);

        pass.release_one();
        pass.wait_finished(1).await;
        // Leaves the job time to start a pass it should not start.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(*pass.started.borrow(), 1);
    }

    #[macros::async_test_all]
    async fn a_pass_that_outran_the_limit_is_not_waited_for_again() {
        let limit = Duration::from_millis(20);
        let pass = FakePass::new(Some(5));
        let (claims, _cancel) = with_job(&pass, limit);
        in_time(claims.claim_within_limit()).await.unwrap();
        // The pass started after that call, so it can still be younger than the limit.
        tokio::time::sleep(limit).await;

        let at_once = claims.claim_within_limit().now_or_never();

        assert!(matches!(at_once, Some(Ok(()))), "{at_once:?}");
        assert_eq!(*pass.finished.borrow(), 0);
    }

    #[macros::async_test_all]
    async fn a_limited_wait_lasts_until_the_list_is_read() {
        let pass = FakePass::new(None);
        let (claims, _cancel) = with_job(&pass, Duration::from_millis(20));

        let mut waiting = pin!(claims.claim_within_limit());
        let well_after_the_limit =
            tokio::time::timeout(Duration::from_millis(100), waiting.as_mut()).await;
        assert!(well_after_the_limit.is_err());

        claims.count.set(5);
        in_time(waiting).await.unwrap();
        assert_eq!(*pass.finished.borrow(), 0);
    }

    #[macros::async_test_all]
    async fn a_list_that_could_not_be_read_is_reported_until_it_is_read() {
        let pass = FakePass::new(None);
        let (claims, _cancel) = with_job(&pass, Duration::from_millis(20));
        // A first page was read, and a later one failed after the limit.
        claims.count.raise_to(100);
        in_time(claims.claim_within_limit()).await.unwrap();
        claims.count.list_failed(SparkWalletError::Generic(
            "operators unreachable".to_string(),
        ));

        let failed = in_time(claims.claim_within_limit()).await;
        assert!(
            matches!(&failed, Err(SparkWalletError::Generic(m)) if m == "operators unreachable"),
            "{failed:?}"
        );

        claims.count.set(5);
        in_time(claims.claim_within_limit()).await.unwrap();
    }

    #[macros::async_test_all]
    async fn a_failed_pass_reaches_the_waiting_caller() {
        let pass = FakePass::new(None);
        let (claims, _cancel) = with_job(&pass, NO_LIMIT);

        pass.failing.store(true, Ordering::SeqCst);
        pass.release_one();
        let failed = in_time(claims.claim_within_limit()).await;
        assert!(
            matches!(&failed, Err(SparkWalletError::Generic(m)) if m == "operators unreachable"),
            "{failed:?}"
        );

        pass.failing.store(false, Ordering::SeqCst);
        pass.release_one();
        in_time(claims.claim()).await.unwrap();
    }

    #[macros::async_test_all]
    async fn without_a_job_the_caller_runs_the_whole_pass() {
        let pass = FakePass::new(Some(5));
        let claims = PendingClaims::new(pass.clone(), Duration::from_millis(1));

        let waiting = async {
            claims.claim_within_limit().await.unwrap();
            *pass.finished.borrow()
        };
        let release = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            pass.release_one();
        };
        let (finished_on_return, ()) = in_time(async { tokio::join!(waiting, release) }).await;

        assert_eq!(finished_on_return, 1);
    }

    #[macros::async_test_all]
    async fn shutdown_stops_a_running_pass() {
        let pass = FakePass::new(None);
        let (claims, cancel) = with_job(&pass, NO_LIMIT);
        let mut waiting = pin!(claims.claim());
        assert!(waiting.as_mut().now_or_never().is_none());
        pass.wait_started(1).await;

        cancel.send(()).unwrap();

        in_time(cancel.closed()).await;
        assert_eq!(pass.running.load(Ordering::SeqCst), 0);
        assert!(in_time(waiting).await.is_err());
        assert!(in_time(claims.claim()).await.is_err());
        assert_eq!(*pass.finished.borrow(), 0);
    }
}
