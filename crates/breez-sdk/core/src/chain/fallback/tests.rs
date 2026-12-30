use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

use macros::async_test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Answers `tip_height` with a fixed result and counts the calls.
/// Every other method is unreachable in these tests.
struct TipChainService {
    result: Result<u32, ChainServiceError>,
    calls: AtomicUsize,
}

impl TipChainService {
    fn new(result: Result<u32, ChainServiceError>) -> Arc<Self> {
        Arc::new(Self {
            result,
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[macros::async_trait]
impl BitcoinChainService for TipChainService {
    async fn get_address_utxos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        unreachable!()
    }

    async fn get_address_txos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        unreachable!()
    }

    async fn get_transaction_status(&self, _txid: String) -> Result<TxStatus, ChainServiceError> {
        unreachable!()
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.clone()
    }

    async fn get_transaction_hex(&self, _txid: String) -> Result<String, ChainServiceError> {
        unreachable!()
    }

    async fn get_outspend(&self, _txid: String, _vout: u32) -> Result<Outspend, ChainServiceError> {
        unreachable!()
    }

    async fn broadcast_transaction(&self, _tx: String) -> Result<(), ChainServiceError> {
        unreachable!()
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        unreachable!()
    }
}

fn down() -> Result<u32, ChainServiceError> {
    Err(ChainServiceError::ServiceConnectivity("down".to_string()))
}

fn fallback(backends: &[&Arc<TipChainService>]) -> FallbackChainService {
    FallbackChainService::new(
        backends
            .iter()
            .map(|b| (*b).clone() as Arc<dyn BitcoinChainService>)
            .collect(),
    )
}

#[async_test_all]
async fn uses_primary_while_it_answers() {
    let primary = TipChainService::new(Ok(1));
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);

    assert_eq!(service.tip_height().await.unwrap(), 1);
    assert_eq!(secondary.calls(), 0);
}

#[async_test_all]
async fn falls_back_and_demotes_unreachable_primary() {
    let primary = TipChainService::new(down());
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);

    assert_eq!(service.tip_height().await.unwrap(), 2);
    assert_eq!(service.tip_height().await.unwrap(), 2);
    // Demoted after the first failure, so the second call skips it.
    assert_eq!(primary.calls(), 1);
    assert_eq!(secondary.calls(), 2);
}

#[async_test_all]
async fn falls_back_on_generic_errors() {
    let primary = TipChainService::new(Err(ChainServiceError::Generic("garbage".into())));
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);

    assert_eq!(service.tip_height().await.unwrap(), 2);
}

#[async_test_all]
async fn does_not_fall_back_on_not_found() {
    let primary = TipChainService::new(Err(ChainServiceError::NotFound("nope".into())));
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);

    assert!(matches!(
        service.tip_height().await,
        Err(ChainServiceError::NotFound(_))
    ));
    assert_eq!(secondary.calls(), 0);
}

#[async_test_all]
async fn all_failing_returns_first_error_and_demotes_nothing() {
    let primary = TipChainService::new(Err(ChainServiceError::Generic("first".into())));
    let secondary = TipChainService::new(down());
    let service = fallback(&[&primary, &secondary]);

    assert!(matches!(
        service.tip_height().await,
        Err(ChainServiceError::Generic(message)) if message == "first"
    ));
    assert_eq!(service.attempt_order(), vec![0, 1]);
}

#[async_test_all]
async fn demoted_backend_is_still_tried_last() {
    let primary = TipChainService::new(down());
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);
    service.record_success(1, &[0]);

    assert_eq!(service.attempt_order(), vec![1, 0]);
}

#[async_test_all]
async fn demotion_expires() {
    let primary = TipChainService::new(Ok(1));
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);
    service.demotions.lock().unwrap()[0].until = Some(Instant::now());

    assert_eq!(service.attempt_order(), vec![0, 1]);
}

#[test]
fn demotion_period_doubles_up_to_the_cap() {
    assert_eq!(demotion_period(0), BASE_DEMOTION_PERIOD);
    assert_eq!(demotion_period(1), BASE_DEMOTION_PERIOD * 2);
    assert_eq!(demotion_period(2), BASE_DEMOTION_PERIOD * 4);
    assert_eq!(demotion_period(4), MAX_DEMOTION_PERIOD);
    assert_eq!(demotion_period(u32::MAX), MAX_DEMOTION_PERIOD);
}

#[async_test_all]
async fn repeated_demotions_count_until_an_answer() {
    let primary = TipChainService::new(Ok(1));
    let secondary = TipChainService::new(Ok(2));
    let service = fallback(&[&primary, &secondary]);
    service.record_success(1, &[0]);
    // A concurrent call reporting the same failure does not escalate it.
    service.record_success(1, &[0]);
    assert_eq!(service.demotions.lock().unwrap()[0].count, 1);

    service.demotions.lock().unwrap()[0].until = Some(Instant::now());
    service.record_success(1, &[0]);
    assert_eq!(service.demotions.lock().unwrap()[0].count, 2);

    service.record_success(0, &[]);
    let demotion = service.demotions.lock().unwrap()[0];
    assert_eq!(demotion.count, 0);
    assert!(demotion.until.is_none());
}
