use super::repository::{CoopExitRecord, CoopExitStore};
use super::{
    BoxError, CoopExitExecutor, CoopExitWorkerDeps, MAX_COOP_EXIT_LEAVES, TransferId,
    check_leaf_count, connector_tx_weight, process_pending_coop_exits,
};
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[test]
fn the_most_leaves_an_exit_carries_fit_a_relayable_connector_tx() {
    let one_more = MAX_COOP_EXIT_LEAVES.saturating_add(1);
    assert!(connector_tx_weight(MAX_COOP_EXIT_LEAVES) <= bitcoin::Weight::from_wu(40_000));
    assert!(connector_tx_weight(one_more) > bitcoin::Weight::from_wu(40_000));
    assert!(check_leaf_count(MAX_COOP_EXIT_LEAVES).is_ok());
    assert!(check_leaf_count(one_more).is_err());
}

fn pubkey(byte: u8) -> PublicKey {
    let secp = Secp256k1::new();
    PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[byte; 32]).expect("secret"))
}

#[derive(Default)]
struct StubExecutor {
    signs: AtomicUsize,
    broadcasts: AtomicUsize,
    claims: AtomicUsize,
    confirmations: AtomicUsize,
    refuse_broadcasts: bool,
}

#[async_trait::async_trait]
impl CoopExitExecutor for StubExecutor {
    async fn sign(&self, record: &CoopExitRecord) -> Result<(Vec<u8>, String), BoxError> {
        self.signs.fetch_add(1, Ordering::SeqCst);
        Ok((
            record.raw_coop_exit_tx.clone(),
            format!("txid-{}", record.raw_coop_exit_tx.len()),
        ))
    }
    async fn broadcast(&self, _signed_tx: &[u8]) -> Result<(), BoxError> {
        self.broadcasts.fetch_add(1, Ordering::SeqCst);
        if self.refuse_broadcasts {
            return Err("bad-txns-inputs-missingorspent".into());
        }
        Ok(())
    }
    async fn claim(&self, _transfer_id: &TransferId) -> Result<bool, BoxError> {
        let claims = self.claims.fetch_add(1, Ordering::SeqCst);
        Ok(claims > 0)
    }
    async fn committed_transfer_is_valid(
        &self,
        _record: &CoopExitRecord,
    ) -> Result<bool, BoxError> {
        Ok(false)
    }
    async fn exit_confirmations(
        &self,
        records: &[CoopExitRecord],
    ) -> Result<HashMap<String, u64>, BoxError> {
        let confirmations = self.confirmations.load(Ordering::SeqCst) as u64;
        Ok(records
            .iter()
            .map(|record| (record.id.clone(), confirmations))
            .collect())
    }
}

#[derive(Default)]
struct MockStore {
    requests: Mutex<Vec<CoopExitRecord>>,
}

impl MockStore {
    fn matching(&self, matches: impl Fn(&CoopExitRecord) -> bool) -> Vec<CoopExitRecord> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|request| matches(request))
            .cloned()
            .collect()
    }

    fn change(&self, id: &str, set: impl FnOnce(&mut CoopExitRecord)) {
        let mut requests = self.requests.lock().unwrap();
        let request = requests.iter_mut().find(|request| request.id == id);
        set(request.unwrap());
    }
}

#[async_trait::async_trait]
impl CoopExitStore for MockStore {
    async fn insert(&self, _record: &CoopExitRecord, _leaf_ids: &[String]) -> Result<(), String> {
        unimplemented!()
    }

    async fn any_leaf_in_open_request(&self, _leaf_ids: &[String]) -> Result<bool, String> {
        unimplemented!()
    }

    async fn abandon(&self, id: &str) -> Result<(), String> {
        let mut requests = self.requests.lock().unwrap();
        requests.retain(|request| request.id != id);
        Ok(())
    }

    async fn set_completed(&self, id: &str) -> Result<(), String> {
        self.change(id, |request| request.completed = true);
        Ok(())
    }

    async fn set_broadcast_txid(&self, id: &str, txid: &str) -> Result<(), String> {
        let txid = Some(txid.to_string());
        self.change(id, |request| request.broadcast_txid = txid);
        Ok(())
    }

    async fn set_leaves_claimed(&self, id: &str) -> Result<(), String> {
        self.change(id, |request| request.leaves_claimed = true);
        Ok(())
    }

    async fn set_settled(&self, id: &str) -> Result<(), String> {
        self.change(id, |request| request.settled = true);
        Ok(())
    }

    async fn get(&self, _id: &str) -> Result<Option<CoopExitRecord>, String> {
        unimplemented!()
    }

    async fn get_by_transfer_id(
        &self,
        _transfer_id: &TransferId,
    ) -> Result<Option<CoopExitRecord>, String> {
        unimplemented!()
    }

    async fn get_by_transfer_ids(
        &self,
        _transfer_ids: &[TransferId],
    ) -> Result<Vec<CoopExitRecord>, String> {
        unimplemented!()
    }

    async fn pending(&self) -> Result<Vec<CoopExitRecord>, String> {
        Ok(self.matching(|request| request.completed && !request.settled))
    }

    async fn incomplete_before(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<CoopExitRecord>, String> {
        Ok(self.matching(|request| !request.completed && request.created_at < cutoff))
    }

    async fn list(&self, _limit: u32) -> Result<Vec<CoopExitRecord>, String> {
        unimplemented!()
    }
}

fn record(id: &str) -> CoopExitRecord {
    CoopExitRecord {
        id: id.to_string(),
        user_identity_public_key: pubkey(1),
        user_transfer_id: TransferId::generate(),
        withdrawal_address: "bcrt1qexample".to_string(),
        amount_sats: 10_000,
        fee_sats: 500,
        raw_coop_exit_tx: vec![1, 2, 3, 4],
        raw_connector_tx: vec![5, 6],
        coop_exit_txid: "txid-4".to_string(),
        prevouts: Vec::new(),
        completed: false,
        broadcast_txid: None,
        leaves_claimed: false,
        settled: false,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    }
}

#[tokio::test]
async fn worker_rebroadcasts_until_the_exit_is_buried() {
    let store = Arc::new(MockStore::default());
    let executor = Arc::new(StubExecutor::default());
    let deps = CoopExitWorkerDeps {
        store: Arc::clone(&store) as Arc<dyn CoopExitStore>,
        executor: Arc::clone(&executor) as Arc<dyn CoopExitExecutor>,
    };

    store.requests.lock().unwrap().push(record("c1"));
    process_pending_coop_exits(&deps).await.unwrap();
    assert_eq!(executor.broadcasts.load(Ordering::SeqCst), 0);

    store.requests.lock().unwrap()[0].completed = true;
    process_pending_coop_exits(&deps).await.unwrap();
    assert_eq!(executor.broadcasts.load(Ordering::SeqCst), 1);
    let after_broadcast = store.requests.lock().unwrap()[0].clone();
    assert!(after_broadcast.broadcast_txid.is_some());
    assert!(!after_broadcast.leaves_claimed);

    process_pending_coop_exits(&deps).await.unwrap();
    assert_eq!(executor.broadcasts.load(Ordering::SeqCst), 2);
    assert!(store.requests.lock().unwrap()[0].leaves_claimed);

    process_pending_coop_exits(&deps).await.unwrap();
    assert_eq!(executor.broadcasts.load(Ordering::SeqCst), 3);
    assert_eq!(executor.claims.load(Ordering::SeqCst), 2);

    executor.confirmations.store(6, Ordering::SeqCst);
    process_pending_coop_exits(&deps).await.unwrap();
    assert!(store.requests.lock().unwrap()[0].settled);
    process_pending_coop_exits(&deps).await.unwrap();
    assert_eq!(executor.broadcasts.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn a_refused_broadcast_does_not_hold_up_the_claim() {
    let store = Arc::new(MockStore::default());
    let executor = Arc::new(StubExecutor {
        refuse_broadcasts: true,
        ..StubExecutor::default()
    });
    let deps = CoopExitWorkerDeps {
        store: Arc::clone(&store) as Arc<dyn CoopExitStore>,
        executor: Arc::clone(&executor) as Arc<dyn CoopExitExecutor>,
    };
    store.requests.lock().unwrap().push(CoopExitRecord {
        completed: true,
        ..record("c1")
    });

    process_pending_coop_exits(&deps).await.unwrap();
    process_pending_coop_exits(&deps).await.unwrap();
    assert!(store.requests.lock().unwrap()[0].leaves_claimed);
}

#[tokio::test]
async fn an_incomplete_request_without_a_transfer_is_abandoned_after_its_ttl() {
    let store = Arc::new(MockStore::default());
    let executor = Arc::new(StubExecutor::default());
    let deps = CoopExitWorkerDeps {
        store: Arc::clone(&store) as Arc<dyn CoopExitStore>,
        executor: Arc::clone(&executor) as Arc<dyn CoopExitExecutor>,
    };
    let mut old = record("old");
    old.created_at = chrono::Utc::now() - chrono::Duration::hours(2);
    store.requests.lock().unwrap().extend([old, record("new")]);

    process_pending_coop_exits(&deps).await.unwrap();
    let requests = store.requests.lock().unwrap();
    let ids: Vec<&str> = requests.iter().map(|request| request.id.as_str()).collect();
    assert_eq!(ids, ["new"]);
}
