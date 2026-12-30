use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::chain::{ChainServiceError, RecommendedFees};
use crate::persist::UpdateWatchedAddressPayload;
use bitcoin::Transaction;
use bitcoin::consensus::encode::serialize_hex;

/// Chain service serving a fixed set of address UTXOs and the transactions
/// behind them. `fail_addresses` makes the address lookup error instead.
struct WatchChainService {
    by_address: HashMap<String, Vec<Utxo>>,
    txs: HashMap<String, String>,
    fail_addresses: bool,
    /// Addresses whose lookup errors while the rest still answer.
    failing_addresses: HashSet<String>,
    /// What `get_outspend` answers, when a test drives that path.
    outspend: Option<Result<Outspend, ChainServiceError>>,
    /// Address lookups running now, and the most that ran at once.
    running: AtomicUsize,
    most_running: AtomicUsize,
}

impl WatchChainService {
    fn new(entries: &[(&str, &Transaction, bool)], fail_addresses: bool) -> Self {
        let mut by_address: HashMap<String, Vec<Utxo>> = HashMap::new();
        let mut txs = HashMap::new();
        for (address, tx, confirmed) in entries {
            let txid = tx.compute_txid().to_string();
            txs.insert(txid.clone(), serialize_hex(*tx));
            by_address
                .entry((*address).to_string())
                .or_default()
                .push(Utxo {
                    txid,
                    vout: 0,
                    value: tx.output[0].value.to_sat(),
                    status: TxStatus {
                        confirmed: *confirmed,
                        block_height: confirmed.then_some(100),
                        block_time: None,
                    },
                });
        }
        Self {
            by_address,
            txs,
            fail_addresses,
            failing_addresses: HashSet::new(),
            outspend: None,
            running: AtomicUsize::new(0),
            most_running: AtomicUsize::new(0),
        }
    }

    fn failing(mut self, address: &str) -> Self {
        self.failing_addresses.insert(address.to_string());
        self
    }

    fn with_outspend(mut self, outspend: Result<Outspend, ChainServiceError>) -> Self {
        self.outspend = Some(outspend);
        self
    }
}

#[macros::async_trait]
impl BitcoinChainService for WatchChainService {
    async fn get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        // Fails before the yield, so a failed lookup answers ahead of the others.
        if self.fail_addresses || self.failing_addresses.contains(&address) {
            return Err(ChainServiceError::Generic("boom".to_string()));
        }
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_running.fetch_max(running, Ordering::SeqCst);
        tokio::task::yield_now().await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        Ok(self.by_address.get(&address).cloned().unwrap_or_default())
    }

    async fn get_address_txos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        unreachable!()
    }

    async fn get_transaction_status(&self, _txid: String) -> Result<TxStatus, ChainServiceError> {
        unreachable!()
    }

    async fn get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError> {
        self.txs
            .get(&txid)
            .cloned()
            .ok_or_else(|| ChainServiceError::Generic(format!("no tx {txid}")))
    }

    async fn get_outspend(&self, _txid: String, _vout: u32) -> Result<Outspend, ChainServiceError> {
        match &self.outspend {
            Some(Ok(outspend)) => Ok(outspend.clone()),
            Some(Err(e)) => Err(e.clone()),
            None => unreachable!(),
        }
    }

    async fn broadcast_transaction(&self, _tx: String) -> Result<(), ChainServiceError> {
        unreachable!()
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        unreachable!()
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        unreachable!()
    }
}

// The chain service stands in for the polling window: while it is
// answering, the address is handed out again.
struct ReissueOnRead {
    storage: Arc<dyn Storage>,
}
#[macros::async_trait]
impl BitcoinChainService for ReissueOnRead {
    async fn get_address_utxos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.storage
            .update_watched_deposit_address(
                "stale".to_string(),
                UpdateWatchedAddressPayload::Watch { issued_at: 100_000 },
            )
            .await
            .unwrap();
        Ok(Vec::new())
    }
    async fn get_address_txos(&self, _address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        unreachable!()
    }
    async fn get_transaction_status(&self, _txid: String) -> Result<TxStatus, ChainServiceError> {
        unreachable!()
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
    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        unreachable!()
    }
}

fn test_tx(value_sat: u64) -> Transaction {
    Transaction {
        version: bitcoin::transaction::Version::TWO,
        lock_time: bitcoin::absolute::LockTime::ZERO,
        input: vec![],
        output: vec![bitcoin::TxOut {
            value: bitcoin::Amount::from_sat(value_sat),
            script_pubkey: bitcoin::ScriptBuf::new(),
        }],
    }
}

fn test_storage() -> Arc<dyn Storage> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("breez-chain-watch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(crate::SqliteStorage::new(&dir).unwrap())
}

async fn watch(storage: &Arc<dyn Storage>, address: &str) {
    storage
        .update_watched_deposit_address(
            address.to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 1_000 },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn records_an_unconfirmed_deposit_as_immature() {
    let tx = test_tx(50_000);
    let storage = test_storage();
    watch(&storage, "addr").await;
    let chain = WatchChainService::new(&[("addr", &tx, false)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, false)], false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    assert!(complete);
    assert_eq!(unconfirmed.len(), 1);
    let (_, is_mature) = unconfirmed.values().next().unwrap();
    assert!(!is_mature, "chain-discovered deposits are never mature");

    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].txid, tx.compute_txid().to_string());
    assert_eq!(deposits[0].amount_sats, 50_000);
    assert!(!deposits[0].is_mature);
}

#[tokio::test]
async fn skips_a_confirmed_output() {
    // Anything at a confirmation is the operator feed's job.
    let tx = test_tx(50_000);
    let storage = test_storage();
    watch(&storage, "addr").await;
    let chain = WatchChainService::new(&[("addr", &tx, true)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, true)], false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    assert!(complete);
    assert!(unconfirmed.is_empty());
    assert!(storage.list_deposits().await.unwrap().is_empty());
}

/// Drives reconciliation for a deposit neither source reported, with the
/// given `get_outspend` answer, and reports whether the row survived.
async fn row_survives_reconcile(outspend: Result<Outspend, ChainServiceError>) -> bool {
    let tx = test_tx(50_000);
    let txid = tx.compute_txid();
    let storage = test_storage();
    storage
        .add_deposit(txid.to_string(), 0, 50_000, false)
        .await
        .unwrap();
    storage
        .update_deposit(
            txid.to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Submitted {
                    claim_id: "claim-1".to_string(),
                },
            },
        )
        .await
        .unwrap();

    let chain = WatchChainService::new(&[], false).with_outspend(outspend);
    let deposit = storage.list_deposits().await.unwrap().remove(0);
    !can_drop_unobserved_deposit(&chain, &deposit).await
}

#[tokio::test]
async fn a_claimed_deposit_is_kept_while_its_outpoint_is_unspent() {
    assert!(row_survives_reconcile(Ok(Outspend::Unspent)).await);
}

#[tokio::test]
async fn a_claimed_deposit_is_kept_when_the_lookup_fails() {
    // A connectivity failure says nothing about the deposit.
    assert!(
        row_survives_reconcile(Err(ChainServiceError::ServiceConnectivity("down".into()))).await
    );
}

#[tokio::test]
async fn a_claimed_deposit_is_dropped_when_its_funding_tx_is_gone() {
    // The backend answers that it does not know the outpoint, so the
    // transaction left the mempool without confirming.
    assert!(!row_survives_reconcile(Err(ChainServiceError::NotFound("404".into()))).await);
}

#[tokio::test]
async fn a_confirmed_output_is_reported_apart_from_the_claimable_ones() {
    // It must not reach the claim cascade: the operators own anything
    // confirmed, and it would go down the immature branch from `unconfirmed`.
    let tx = test_tx(50_000);
    let txid = tx.compute_txid();
    let storage = test_storage();
    watch(&storage, "addr").await;
    let chain = WatchChainService::new(&[("addr", &tx, true)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, true)], false)),
        storage.clone(),
    );

    let watch_result = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;

    assert!(watch_result.complete);
    assert!(
        watch_result.unconfirmed.is_empty(),
        "must not reach the cascade"
    );
    assert!(watch_result.confirmed.contains(&TxOutput {
        txid: txid.to_string(),
        vout: 0,
    }));
}

#[tokio::test]
async fn skips_an_outpoint_the_operators_already_reported() {
    let tx = test_tx(50_000);
    let txid = tx.compute_txid();
    let storage = test_storage();
    watch(&storage, "addr").await;
    let chain = WatchChainService::new(&[("addr", &tx, false)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, false)], false)),
        storage.clone(),
    );
    let already_seen: HashSet<TxOutput> = [TxOutput {
        txid: txid.to_string(),
        vout: 0,
    }]
    .into_iter()
    .collect();

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &already_seen, 1_000).await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    assert!(complete);
    assert!(unconfirmed.is_empty());
    // Still live for retirement purposes, so the address stays watched.
    assert_eq!(
        storage
            .list_watched_deposit_addresses()
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn an_address_read_failure_reports_incomplete() {
    // An incomplete pass must not let reconciliation delete live rows.
    let tx = test_tx(50_000);
    let storage = test_storage();
    watch(&storage, "addr").await;
    let chain = WatchChainService::new(&[("addr", &tx, false)], true);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, false)], false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    assert!(!complete);
    assert!(unconfirmed.is_empty());
}

#[tokio::test]
async fn one_unreadable_address_does_not_stop_the_others() {
    let tx = test_tx(50_000);
    let storage = test_storage();
    // Lookups start newest first, so the failed one is the first answer the
    // pass handles, with the readable address still to come.
    for (address, issued_at) in [("good", 1_000), ("bad", 2_000)] {
        storage
            .update_watched_deposit_address(
                address.to_string(),
                UpdateWatchedAddressPayload::Watch { issued_at },
            )
            .await
            .unwrap();
    }
    let chain = WatchChainService::new(&[("good", &tx, false)], false).failing("bad");
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("good", &tx, false)], false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;

    assert!(
        !watch.complete,
        "an unreadable address leaves the pass incomplete"
    );
    assert_eq!(
        watch.unconfirmed.len(),
        1,
        "the readable address still had to be polled"
    );
}

#[tokio::test]
async fn no_more_than_the_cap_of_addresses_are_read_at_once() {
    let storage = test_storage();
    let txs: Vec<(String, Transaction)> = (0..25)
        .map(|i| (format!("addr-{i}"), test_tx(50_000 + i)))
        .collect();
    for (address, _) in &txs {
        watch(&storage, address).await;
    }
    let entries: Vec<(&str, &Transaction, bool)> = txs
        .iter()
        .map(|(address, tx)| (address.as_str(), tx, false))
        .collect();
    let chain = WatchChainService::new(&entries, false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&entries, false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;

    assert!(watch.complete);
    assert_eq!(watch.unconfirmed.len(), 25);
    assert_eq!(
        chain.most_running.load(Ordering::SeqCst),
        CONCURRENT_ADDRESS_LOOKUPS
    );
}

#[tokio::test]
async fn no_watched_addresses_costs_no_requests() {
    let storage = test_storage();
    let chain = WatchChainService::new(&[], true);
    let fetcher =
        CachedUtxoFetcher::new(Arc::new(WatchChainService::new(&[], true)), storage.clone());

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    // `fail_addresses` is set, so a request would have reported incomplete.
    assert!(complete);
    assert!(unconfirmed.is_empty());
}

#[tokio::test]
async fn an_address_requested_mid_pass_is_not_retired() {
    // `receive_payment` restarts an address's window while the pass is out
    // polling. Retiring it off the pre-poll snapshot would drop one that was
    // just asked for.
    let storage = test_storage();
    storage
        .update_watched_deposit_address(
            "current".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 50_000 },
        )
        .await
        .unwrap();
    storage
        .update_watched_deposit_address(
            "stale".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 0 },
        )
        .await
        .unwrap();

    let chain = ReissueOnRead {
        storage: storage.clone(),
    };
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[], false)),
        storage.clone(),
    );

    // "current" is inside its window so it is polled, which is what re-issues
    // "stale"; "stale" is past its window on the pre-poll snapshot.
    sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 100_000).await;

    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert!(
        watched.iter().any(|w| w.address == "stale"),
        "retired an address that was handed out again during the pass"
    );
}

#[tokio::test]
async fn a_read_failure_does_not_retire_an_address_it_never_reached() {
    // The pass gives up on the first read error, so later addresses are
    // unread. One of those may still be holding an unconfirmed deposit, and
    // silence is not evidence its window should close.
    let storage = test_storage();
    storage
        .update_watched_deposit_address(
            "current".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 50_000 },
        )
        .await
        .unwrap();
    storage
        .update_watched_deposit_address(
            "old".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 0 },
        )
        .await
        .unwrap();
    storage
        .update_watched_deposit_address("old".to_string(), UpdateWatchedAddressPayload::Seen)
        .await
        .unwrap();

    // Every address read fails, so nothing is observed.
    let chain = WatchChainService::new(&[], true);
    let fetcher =
        CachedUtxoFetcher::new(Arc::new(WatchChainService::new(&[], true)), storage.clone());

    let complete = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 100_000)
        .await
        .complete;

    assert!(!complete);
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(
        watched.len(),
        2,
        "an unread address must survive the pass that could not read it"
    );
}

#[tokio::test]
async fn an_unconfirmed_deposit_survives_its_address_window() {
    // End to end: the address is long past its window but has taken a
    // deposit that has not confirmed, so it is still polled and the deposit
    // is still contributed. Asserting this through `sync_chain_watch` rather
    // than `watch_actions` alone, because the bug it guards was the poll set
    // and the retirement rules disagreeing.
    let tx = test_tx(50_000);
    let storage = test_storage();
    storage
        .update_watched_deposit_address(
            "old".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 0 },
        )
        .await
        .unwrap();
    storage
        .update_watched_deposit_address("old".to_string(), UpdateWatchedAddressPayload::Seen)
        .await
        .unwrap();

    let chain = WatchChainService::new(&[("old", &tx, false)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("old", &tx, false)], false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(
        &chain,
        &fetcher,
        &storage,
        &HashSet::new(),
        10 * 24 * 60 * 60,
    )
    .await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    assert!(complete);
    assert_eq!(
        unconfirmed.len(),
        1,
        "a live deposit must still be contributed"
    );
    assert_eq!(
        storage
            .list_watched_deposit_addresses()
            .await
            .unwrap()
            .len(),
        1,
        "the address must not be retired while its deposit is unconfirmed"
    );
}

#[tokio::test]
async fn a_deposit_the_provider_refused_stays_visible() {
    // Refusing an early claim does not settle the deposit: it is still
    // pending and unclaimed, and only the operators reporting it at a
    // confirmation takes over from the watch.
    let tx = test_tx(50_000);
    let txid = tx.compute_txid();
    let storage = test_storage();
    watch(&storage, "current").await;
    storage
        .update_watched_deposit_address(
            "old".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 500 },
        )
        .await
        .unwrap();
    storage
        .add_deposit(txid.to_string(), 0, 50_000, false)
        .await
        .unwrap();
    storage
        .update_deposit(
            txid.to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Declined {
                    max_fee_sats: None,
                    confirmations: 0,
                },
            },
        )
        .await
        .unwrap();

    let chain = WatchChainService::new(&[("old", &tx, false)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("old", &tx, false)], false)),
        storage.clone(),
    );

    let watch = sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;
    let (unconfirmed, complete) = (watch.unconfirmed, watch.complete);

    assert!(complete);
    // Still contributed, so reconciliation keeps the row and the deposit
    // stays in list_unclaimed_deposits.
    assert_eq!(unconfirmed.len(), 1);
    // And the address is still polled.
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(watched.len(), 2);
}

#[tokio::test]
async fn a_first_sighting_marks_the_address_seen() {
    let tx = test_tx(50_000);
    let storage = test_storage();
    watch(&storage, "current").await;
    storage
        .update_watched_deposit_address(
            "old".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 500 },
        )
        .await
        .unwrap();

    let chain = WatchChainService::new(&[("old", &tx, false)], false);
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("old", &tx, false)], false)),
        storage.clone(),
    );

    sync_chain_watch(&chain, &fetcher, &storage, &HashSet::new(), 1_000).await;

    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    let old = watched.iter().find(|w| w.address == "old").unwrap();
    assert!(old.seen);
}

#[tokio::test]
async fn a_cached_transaction_outranks_the_reported_amount() {
    let tx = test_tx(50_000);
    let txid = tx.compute_txid().to_string();
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, true)], false)),
        test_storage(),
    );
    fetcher.fetch_detailed_utxo(&txid, 0).await.unwrap();

    for reported in [0, 1, 999_999] {
        assert_eq!(
            deposit_amount(&fetcher, &txid, 0, reported).await,
            Some(50_000)
        );
    }
}

#[tokio::test]
async fn the_reported_amount_stands_in_without_a_chain_lookup() {
    let tx = test_tx(50_000);
    let txid = tx.compute_txid().to_string();
    let storage = test_storage();
    // The chain could answer, so a cache still empty afterwards shows it was
    // never asked.
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, true)], false)),
        storage.clone(),
    );

    assert_eq!(
        deposit_amount(&fetcher, &txid, 0, 50_000).await,
        Some(50_000)
    );
    let cached = crate::persist::ObjectCacheRepository::new(storage)
        .fetch_tx(&txid)
        .await
        .unwrap();
    assert!(cached.is_none());
}

#[tokio::test]
async fn a_zero_amount_is_taken_from_the_transaction() {
    let tx = test_tx(50_000);
    let txid = tx.compute_txid().to_string();
    let fetcher = CachedUtxoFetcher::new(
        Arc::new(WatchChainService::new(&[("addr", &tx, true)], false)),
        test_storage(),
    );

    assert_eq!(deposit_amount(&fetcher, &txid, 0, 0).await, Some(50_000));
}

#[tokio::test]
async fn a_zero_amount_without_its_transaction_is_not_recorded() {
    let txid = test_tx(50_000).compute_txid().to_string();
    let fetcher =
        CachedUtxoFetcher::new(Arc::new(WatchChainService::new(&[], false)), test_storage());

    assert_eq!(deposit_amount(&fetcher, &txid, 0, 0).await, None);
}
