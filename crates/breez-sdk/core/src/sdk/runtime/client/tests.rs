use std::sync::atomic::{AtomicUsize, Ordering};

use spark_wallet::TransferId;
use tokio::sync::Notify;

use super::*;
use crate::token_conversion::{
    ConversionAmount, ConversionError, ConversionEstimate, ConversionOptions, ConversionPurpose,
    FetchConversionLimitsRequest, FetchConversionLimitsResponse, TokenConversionResponse,
};
use crate::{EventEmitter, RefundPendingConversionsResponse};

/// Counts the local passes the refunder runs.
struct RecordingConverter {
    requests: broadcast::Sender<RefundRequest>,
    passes: AtomicUsize,
    pass_ran: Notify,
}

#[macros::async_trait]
impl TokenConverter for RecordingConverter {
    async fn convert(
        &self,
        _: Arc<EventEmitter>,
        _: &ConversionOptions,
        _: &ConversionPurpose,
        _: Option<&String>,
        _: ConversionAmount,
        _: Option<u128>,
        _: Option<TransferId>,
    ) -> Result<TokenConversionResponse, ConversionError> {
        unreachable!("the refunder does not convert")
    }

    async fn find_completed_conversion(
        &self,
        _: &TransferId,
        _: &ConversionPurpose,
    ) -> Result<Option<TokenConversionResponse>, ConversionError> {
        unreachable!("the refunder does not look up conversions")
    }

    async fn validate(
        &self,
        _: Option<&ConversionOptions>,
        _: &ConversionPurpose,
        _: Option<&String>,
        _: ConversionAmount,
    ) -> Result<Option<ConversionEstimate>, ConversionError> {
        Ok(None)
    }

    async fn fetch_limits(
        &self,
        _: &FetchConversionLimitsRequest,
    ) -> Result<FetchConversionLimitsResponse, ConversionError> {
        Ok(FetchConversionLimitsResponse {
            min_from_amount: None,
            min_to_amount: None,
        })
    }

    async fn refund_pending(
        &self,
        _: &EventEmitter,
    ) -> Result<RefundPendingConversionsResponse, ConversionError> {
        Ok(RefundPendingConversionsResponse::default())
    }

    async fn refund_local_pending(
        &self,
        _: &EventEmitter,
    ) -> Result<RefundPendingConversionsResponse, ConversionError> {
        self.passes.fetch_add(1, Ordering::SeqCst);
        self.pass_ran.notify_one();
        Ok(RefundPendingConversionsResponse::default())
    }

    fn subscribe_refund_requests(&self) -> Option<broadcast::Receiver<RefundRequest>> {
        Some(self.requests.subscribe())
    }
}

/// Starts the refunder over a recording converter. Subscribes before
/// spawning, as production does, so no request sent after this is lost.
fn start() -> (Arc<RecordingConverter>, watch::Sender<()>) {
    let converter = Arc::new(RecordingConverter {
        requests: broadcast::channel(10).0,
        passes: AtomicUsize::new(0),
        pass_ran: Notify::new(),
    });
    let requests = converter.subscribe_refund_requests();
    let (shutdown, receiver) = watch::channel(());
    tokio::spawn(run_conversion_refunder(
        converter.clone(),
        Arc::new(EventEmitter::new(false)),
        requests,
        receiver,
    ));
    (converter, shutdown)
}

#[tokio::test]
async fn a_requested_pass_runs_at_once() {
    let (converter, _shutdown) = start();
    converter.requests.send(RefundRequest::Pass).unwrap();

    tokio::time::timeout(Duration::from_secs(2), converter.pass_ran.notified())
        .await
        .expect("the refunder runs the pass without waiting for its timer");
    assert_eq!(converter.passes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn shutdown_stops_the_refunder() {
    let (_converter, shutdown) = start();
    tokio::time::sleep(Duration::from_millis(50)).await;

    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(1), shutdown.closed())
        .await
        .expect("the refunder stops on shutdown");
}
