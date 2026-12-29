use std::sync::atomic::{AtomicUsize, Ordering};

use bitcoin::hashes::Hash;

use crate::chain::{RecommendedFees, TxStatus, Utxo, stub::ChainStub};

use super::*;

/// A chain service that returns a transaction status after yielding once,
/// so requests overlap. It fails the request for the txid of the `failing`
/// byte, and does not know the txid of the `unknown` byte.
#[derive(Default)]
struct SlowChain {
    failing: Option<u8>,
    unknown: Option<u8>,
    running: AtomicUsize,
    most_running: AtomicUsize,
    requests: AtomicUsize,
}

async fn yield_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if yielded {
            return std::task::Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    })
    .await;
}

fn unreachable_chain() -> ChainServiceError {
    ChainServiceError::ServiceConnectivity("unreachable".to_string())
}

#[macros::async_trait]
impl BitcoinChainService for SlowChain {
    async fn get_address_utxos(&self, _: String) -> Result<Vec<Utxo>, ChainServiceError> {
        Err(unreachable_chain())
    }

    async fn get_address_txos(&self, _: String) -> Result<Vec<Utxo>, ChainServiceError> {
        Err(unreachable_chain())
    }

    async fn get_transaction_status(&self, txid: String) -> Result<TxStatus, ChainServiceError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let running = self
            .running
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.most_running.fetch_max(running, Ordering::SeqCst);
        yield_once().await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        let is = |byte: Option<u8>| byte.is_some_and(|byte| txid == txid_of(byte).to_string());
        if is(self.failing) {
            return Err(unreachable_chain());
        }
        if is(self.unknown) {
            return Err(ChainServiceError::NotFound(txid));
        }
        Ok(TxStatus {
            confirmed: true,
            block_height: Some(100),
            block_time: None,
        })
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        Err(unreachable_chain())
    }

    async fn get_transaction_hex(&self, _: String) -> Result<String, ChainServiceError> {
        Err(unreachable_chain())
    }

    async fn get_outspend(&self, _: String, _: u32) -> Result<Outspend, ChainServiceError> {
        Err(unreachable_chain())
    }

    async fn broadcast_transaction(&self, _: String) -> Result<(), ChainServiceError> {
        Err(unreachable_chain())
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        Err(unreachable_chain())
    }
}

fn txid_of(byte: u8) -> Txid {
    Txid::from_byte_array([byte; 32])
}

fn query(byte: u8) -> ChainQuery {
    ChainQuery::TxConfirmed(txid_of(byte))
}

#[macros::async_test_all]
async fn a_scan_runs_until_it_returns_no_query() {
    let chain = Arc::new(SlowChain::default());
    let mut queries = ChainQueries::new(chain.clone());
    let mut rounds: u32 = 0;

    // The scan returns the second query only once it has the result of the
    // first.
    let state = queries
        .resolve(|observed| {
            rounds = rounds.saturating_add(1);
            let wanted: Vec<ChainQuery> = [query(1), query(2)]
                .into_iter()
                .take(observed.len().saturating_add(1))
                .collect();
            (observed.len(), without_result(wanted.clone(), observed))
        })
        .await;

    assert_eq!(rounds, 3);
    assert_eq!(state, 2);
    assert_eq!(queries.fetched().len(), 2);
    assert!(!queries.failed());
    assert_eq!(chain.requests.load(Ordering::SeqCst), 2);
}

#[test]
fn a_batch_holds_as_many_leaves_as_the_sdk_has_requests_open() {
    let leaves: Vec<u8> = (0..25).collect();

    let sizes: Vec<usize> = batches(&leaves).map(<[u8]>::len).collect();

    assert_eq!(sizes, vec![10, 10, 5]);
    assert_eq!(batches::<u8>(&[]).count(), 0);
}

#[macros::async_test_all]
async fn a_second_scan_reads_the_results_of_the_first() {
    let chain = Arc::new(SlowChain::default());
    let mut queries = ChainQueries::new(chain.clone());
    let first: Vec<ChainQuery> = (0..3).map(query).collect();
    let second: Vec<ChainQuery> = (2..5).map(query).collect();

    queries
        .resolve(|observed| ((), without_result(first.clone(), observed)))
        .await;
    queries
        .resolve(|observed| ((), without_result(second.clone(), observed)))
        .await;

    assert_eq!(chain.requests.load(Ordering::SeqCst), 5);
    assert_eq!(queries.fetched().len(), 5);
}

#[macros::async_test_all]
async fn no_more_than_the_cap_of_requests_run_at_once() {
    let chain = Arc::new(SlowChain::default());
    let mut queries = ChainQueries::new(chain.clone());
    let wanted: Vec<ChainQuery> = (0..30).map(query).collect();

    queries
        .resolve(|observed| ((), without_result(wanted.clone(), observed)))
        .await;

    assert_eq!(queries.fetched().len(), 30);
    assert_eq!(
        chain.most_running.load(Ordering::SeqCst),
        CONCURRENT_CHAIN_REQUESTS
    );
}

#[macros::async_test_all]
async fn a_failed_request_costs_a_call_only_its_own_result() {
    let chain = Arc::new(SlowChain {
        failing: Some(0),
        ..Default::default()
    });
    let mut queries = ChainQueries::new(chain.clone());
    let wanted: Vec<ChainQuery> = (0..30).map(query).collect();

    queries
        .resolve(|observed| ((), without_result(wanted.clone(), observed)))
        .await;

    assert_eq!(chain.requests.load(Ordering::SeqCst), 30);
    assert_eq!(queries.fetched().len(), 29);
    assert!(queries.failed());
    assert_eq!(
        result_of(queries.observed(), &query(0)),
        Some(&ChainResult::Unavailable)
    );

    // A later scan of the same call sends its requests as well.
    queries
        .resolve(|observed| ((), without_result(vec![query(40)], observed)))
        .await;
    assert_eq!(chain.requests.load(Ordering::SeqCst), 31);
}

#[macros::async_test_all]
async fn a_failed_request_leaves_the_rest_of_a_sync_unsent() {
    let chain = Arc::new(SlowChain {
        failing: Some(0),
        ..Default::default()
    });
    let mut queries = ChainQueries::for_sync(chain.clone());
    let wanted: Vec<ChainQuery> = (0..30).map(query).collect();

    queries
        .resolve(|observed| ((), without_result(wanted.clone(), observed)))
        .await;

    // The SDK sent one more request for each result it read, until it read
    // the failure.
    let requests = chain.requests.load(Ordering::SeqCst);
    let fetched = queries.fetched().len();
    assert!(requests <= fetched.saturating_add(CONCURRENT_CHAIN_REQUESTS));
    assert!(requests < 30);
    assert!(queries.failed());
    assert_eq!(queries.observed().len(), 30);
    assert_eq!(
        result_of(queries.observed(), &query(0)),
        Some(&ChainResult::Unavailable)
    );

    // Nor does it send one for a later scan of the same sync.
    queries
        .resolve(|observed| ((), without_result(vec![query(40)], observed)))
        .await;
    assert_eq!(chain.requests.load(Ordering::SeqCst), requests);
}

#[macros::async_test_all]
async fn a_stored_transaction_is_checked_while_it_is_not_settled() {
    let txid = |byte: u8| txid_of(byte).to_string();
    let stored = |byte: u8, block_height: u32, check_always: bool| StoredInBlock {
        txid: txid(byte),
        block_height,
        check_always,
    };
    let transactions = [
        stored(1, 100, false),
        stored(2, 101, false),
        stored(3, 103, false),
        stored(4, 50, true),
    ];
    let heights = HashMap::from([(txid(2), 101), (txid(4), 50)]);
    let in_block = |block_height: u32| StoredCheck::InBlock {
        block_height: Some(block_height),
    };

    // The tip is at 105, so the transaction at 100 is six blocks deep.
    let chain = Arc::new(ChainStub {
        tip: Some(105),
        heights: heights.clone(),
        not_in_block: HashSet::from([txid(3)]),
        ..Default::default()
    });
    let mut queries = ChainQueries::new(chain.clone());
    let checks = queries.check_stored_in_block(&transactions).await;
    assert_eq!(
        checks,
        HashMap::from([
            (txid(2), in_block(101)),
            (txid(3), StoredCheck::NotInBlock),
            (txid(4), in_block(50)),
        ])
    );
    assert_eq!(chain.requests.load(Ordering::SeqCst), 4);

    // Without the tip height the SDK checks only the transaction it
    // checks however deep it is.
    let chain = Arc::new(ChainStub {
        heights,
        ..Default::default()
    });
    let mut queries = ChainQueries::new(chain.clone());
    let checks = queries.check_stored_in_block(&transactions).await;
    assert_eq!(checks, HashMap::from([(txid(4), in_block(50))]));
    assert_eq!(chain.requests.load(Ordering::SeqCst), 2);

    // It needs no tip height for that one alone.
    let mut queries = ChainQueries::new(chain.clone());
    queries.check_stored_in_block(&transactions[3..]).await;
    assert_eq!(chain.requests.load(Ordering::SeqCst), 3);

    // A call requests the tip height once, also when the request fails.
    queries.check_stored_in_block(&transactions).await;
    queries.check_stored_in_block(&transactions).await;
    assert_eq!(chain.requests.load(Ordering::SeqCst), 4);
}

#[macros::async_test_all]
async fn a_transaction_the_chain_service_does_not_know_is_a_result() {
    let chain = Arc::new(SlowChain {
        unknown: Some(0),
        ..Default::default()
    });
    let mut queries = ChainQueries::new(chain.clone());
    let wanted: Vec<ChainQuery> = (0..30).map(query).collect();

    queries
        .resolve(|observed| ((), without_result(wanted.clone(), observed)))
        .await;

    assert_eq!(chain.requests.load(Ordering::SeqCst), 30);
    assert_eq!(queries.fetched().len(), 30);
    assert_eq!(
        result_of(queries.observed(), &query(0)),
        Some(&ChainResult::Confirmed {
            confirmed: false,
            block_height: None,
        })
    );
}
