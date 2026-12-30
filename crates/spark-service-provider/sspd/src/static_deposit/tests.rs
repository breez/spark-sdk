use super::repository::{
    InstantStaticDepositQuoteRecord, InstantStaticDepositQuoteStore, StaticDepositClaimRecord,
    StaticDepositClaimStore,
};
use super::{
    BoxError, DepositOutput, PendingCredit, PendingCreditSettler, StaticDepositChain,
    StaticDepositSpendCosigner, StaticDepositWorkerDeps, TransferId, build_spend_tx,
    deposit_prevout, is_already_claimed, max_credit_sats, p2tr_script,
    process_pending_static_deposit_claims, signed_spend_transaction, sweep_statement,
};
use super::{StaticDepositError, confirm_deposit_address, pb};
use crate::frost::sign_share;
use crate::frost::testing::TestOperator;
use bitcoin::hashes::Hash as _;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::{Address, Transaction, Txid, Witness};
use spark::bitcoin::sighash_from_tx;
use spark::operator::rpc::OperatorRpcError;
use spark::signer::{DefaultSigner, SecretSource, Signer};
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn pubkey(byte: u8) -> PublicKey {
    let secp = Secp256k1::new();
    PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[byte; 32]).expect("secret"))
}

fn address(byte: u8) -> Address {
    Address::from_script(&p2tr_script(&pubkey(byte)), bitcoin::Network::Regtest).expect("address")
}

fn deposit_txid() -> Txid {
    Txid::from_str("0000000000000000000000000000000000000000000000000000000000000001").unwrap()
}

#[test]
fn spend_tx_weight_matches_the_built_tx() {
    let mut tx = build_spend_tx(&Txid::all_zeros(), 0, 10_000, 300, &address(1));
    tx.input[0].witness = Witness::from_slice(&[[0u8; 64]]);
    assert_eq!(tx.weight(), crate::fees::p2tr_tx_weight(1, 1));
}

#[test]
fn the_collected_output_keeps_the_dust_limit() {
    let dust = crate::fees::P2TR_DUST_SATS;
    let output = |deposit, fee| {
        build_spend_tx(&deposit_txid(), 0, deposit, fee, &address(1)).output[0]
            .value
            .to_sat()
    };
    assert_eq!(output(10_000, 300), 9_700);
    assert_eq!(output(dust + 100, 300), dust);
}

#[test]
fn a_credit_leaves_the_claim_fee_and_dust() {
    let dust = crate::fees::P2TR_DUST_SATS;
    assert_eq!(max_credit_sats(10_000, 500), Some(9_500));
    assert_eq!(max_credit_sats(500 + dust, 500), Some(dust));
    assert_eq!(max_credit_sats(500 + dust - 1, 500), None);
    assert_eq!(max_credit_sats(400, 500), None);
}

#[derive(Default)]
struct StubChain {
    confirmed: AtomicBool,
    broadcasts: AtomicUsize,
}

#[async_trait::async_trait]
impl StaticDepositChain for StubChain {
    async fn deposit_output(
        &self,
        _txid: &Txid,
        _vout: u32,
    ) -> Result<Option<DepositOutput>, BoxError> {
        Ok(None)
    }

    async fn requested_deposit_output(
        &self,
        txid: &Txid,
        vout: u32,
    ) -> Result<Option<DepositOutput>, BoxError> {
        self.deposit_output(txid, vout).await
    }

    async fn new_address(&self) -> Result<Address, BoxError> {
        Ok(address(3))
    }

    async fn confirmed_among(&self, txs: &[Transaction]) -> Result<HashSet<Txid>, BoxError> {
        if !self.confirmed.load(Ordering::SeqCst) {
            return Ok(HashSet::new());
        }
        Ok(txs.iter().map(Transaction::compute_txid).collect())
    }

    async fn broadcast(&self, _tx: &Transaction) -> Result<(), BoxError> {
        self.broadcasts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn record(id: &str) -> StaticDepositClaimRecord {
    StaticDepositClaimRecord {
        id: id.to_string(),
        user_identity_public_key: pubkey(1),
        txid: deposit_txid().to_string(),
        vout: 0,
        network: spark::Network::Regtest,
        deposit_address: address(9).to_string(),
        credit_amount_sats: 10_000,
        is_instant: false,
        deposit_amount_sats: 50_000,
        encrypted_deposit_secret_key: "deadbeef".to_string(),
        quote_signature: "3045".to_string(),
        user_signature: "3044".to_string(),
        transfer_id: None,
        pending_credit: None,
        utxo_swap_id: None,
        spend_tx: build_spend_tx(&deposit_txid(), 0, 50_000, 300, &address(3)),
        signed_spend_transaction: None,
        spend_broadcast_txid: None,
        spend_confirmed: false,
        deposit_lost: false,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    }
}

#[derive(Default)]
struct StubCreditSettler {
    settled: AtomicUsize,
}

#[async_trait::async_trait]
impl PendingCreditSettler for StubCreditSettler {
    async fn settle(
        &self,
        _record: &StaticDepositClaimRecord,
        _credit: &PendingCredit,
    ) -> Result<(), BoxError> {
        self.settled.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Default)]
struct MockClaimStore {
    claims: Mutex<Vec<StaticDepositClaimRecord>>,
}

impl MockClaimStore {
    fn write(&self, id: &str, change: impl FnOnce(&mut StaticDepositClaimRecord)) {
        let mut claims = self.claims.lock().unwrap();
        change(claims.iter_mut().find(|claim| claim.id == id).unwrap());
    }
}

#[async_trait::async_trait]
impl StaticDepositClaimStore for MockClaimStore {
    async fn insert(&self, _record: &StaticDepositClaimRecord) -> Result<(), String> {
        unimplemented!()
    }

    async fn get(&self, id: &str) -> Result<Option<StaticDepositClaimRecord>, String> {
        let claims = self.claims.lock().unwrap();
        Ok(claims.iter().find(|claim| claim.id == id).cloned())
    }

    async fn get_by_utxo(
        &self,
        _txid: &str,
        _vout: u32,
    ) -> Result<Option<StaticDepositClaimRecord>, String> {
        unimplemented!()
    }

    async fn get_by_transfer_ids(
        &self,
        _transfer_ids: &[String],
    ) -> Result<Vec<StaticDepositClaimRecord>, String> {
        unimplemented!()
    }

    async fn transfers_among(&self, _transfer_ids: &[String]) -> Result<HashSet<String>, String> {
        unimplemented!()
    }

    async fn set_transfer_id(&self, _id: &str, _transfer_id: &str) -> Result<(), String> {
        unimplemented!()
    }

    async fn delete(&self, _id: &str) -> Result<(), String> {
        unimplemented!()
    }

    async fn set_reserved(
        &self,
        _id: &str,
        _transfer_id: &str,
        _utxo_swap_id: &str,
    ) -> Result<(), String> {
        unimplemented!()
    }

    async fn set_signed_spend_transaction(
        &self,
        id: &str,
        _transfer_id: &str,
        transaction: &Transaction,
    ) -> Result<(), String> {
        self.write(id, |claim| {
            claim.signed_spend_transaction = Some(transaction.clone());
        });
        Ok(())
    }

    async fn set_spend_broadcast_txid(&self, id: &str, txid: &str) -> Result<(), String> {
        self.write(id, |claim| {
            claim.spend_broadcast_txid = Some(txid.to_string());
        });
        Ok(())
    }

    async fn set_spend_confirmed(&self, id: &str) -> Result<(), String> {
        self.write(id, |claim| claim.spend_confirmed = true);
        Ok(())
    }

    async fn set_deposit_lost(&self, _id: &str) -> Result<(), String> {
        unimplemented!()
    }

    async fn pending(&self) -> Result<Vec<StaticDepositClaimRecord>, String> {
        let claims = self.claims.lock().unwrap();
        Ok(claims
            .iter()
            .filter(|claim| claim.is_pending())
            .cloned()
            .collect())
    }
}

struct MockQuoteStore;

#[async_trait::async_trait]
impl InstantStaticDepositQuoteStore for MockQuoteStore {
    async fn insert(&self, _record: &InstantStaticDepositQuoteRecord) -> Result<(), String> {
        unimplemented!()
    }

    async fn get(&self, _id: &str) -> Result<Option<InstantStaticDepositQuoteRecord>, String> {
        unimplemented!()
    }

    async fn delete_created_before(
        &self,
        _time: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        Ok(())
    }
}

fn deps(
    store: &Arc<MockClaimStore>,
    chain: &Arc<StubChain>,
    cosigner: Arc<dyn StaticDepositSpendCosigner>,
) -> StaticDepositWorkerDeps {
    StaticDepositWorkerDeps {
        store: Arc::clone(store) as Arc<dyn StaticDepositClaimStore>,
        quotes: Arc::new(MockQuoteStore),
        chain: Arc::clone(chain) as Arc<dyn StaticDepositChain>,
        spend_cosigner: cosigner,
        credit_settler: Arc::new(StubCreditSettler::default()),
        blocks: crate::wakeup::Wakeup::new(),
        claims: crate::wakeup::Wakeup::new(),
    }
}

#[tokio::test]
async fn worker_hands_every_pending_credit_to_the_settler() {
    let store = Arc::new(MockClaimStore::default());
    let chain = Arc::new(StubChain::default());
    let settler = Arc::new(StubCreditSettler::default());
    let deps = StaticDepositWorkerDeps {
        credit_settler: Arc::clone(&settler) as Arc<dyn PendingCreditSettler>,
        ..deps(
            &store,
            &chain,
            Arc::new(StubCosigner::confirmed(&store, false)),
        )
    };
    let credit = PendingCredit {
        transfer_id: TransferId::generate(),
    };
    for id in ["a", "b"] {
        let mut pending = record(id);
        pending.pending_credit = Some(credit.clone());
        store.claims.lock().unwrap().push(pending);
    }

    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    assert_eq!(settler.settled.load(Ordering::SeqCst), 2);
}

#[test]
fn sweep_statement_matches_the_operators() {
    let txid = deposit_txid();
    let mut expected = b"sweep_static_deposits".to_vec();
    expected.extend_from_slice(b"REGTEST");
    expected.extend_from_slice(&txid.to_byte_array());
    assert_eq!(sweep_statement(spark::Network::Regtest, &txid), expected);
}

#[test]
fn only_an_already_exists_answer_means_the_claim_was_made() {
    let answer = |status| OperatorRpcError::Connection(Box::new(status));
    assert!(is_already_claimed(&answer(tonic::Status::already_exists(
        "claimed"
    ))));
    assert!(!is_already_claimed(&answer(
        tonic::Status::failed_precondition("refused")
    )));
    assert!(!is_already_claimed(&answer(tonic::Status::unavailable(
        "down"
    ))));
}

/// A claim of a deposit to the address a derived key and the operator's key
/// make, with that key and its signer.
struct SignableClaim {
    record: StaticDepositClaimRecord,
    signer: Arc<dyn Signer>,
    deposit_key: SecretSource,
    deposit_public_key: PublicKey,
    verifying_key: PublicKey,
}

impl SignableClaim {
    async fn new(operator: &TestOperator) -> Self {
        let signer: Arc<dyn Signer> =
            Arc::new(DefaultSigner::new(&[7u8; 32], spark::Network::Regtest).expect("signer"));
        let deposit_key =
            SecretSource::Derived(vec![bitcoin::bip32::ChildNumber::Hardened { index: 9 }].into());
        let deposit_public_key = signer
            .public_key_from_secret(&deposit_key)
            .await
            .expect("public key");
        let verifying_key = deposit_public_key
            .combine(&operator.public_key())
            .expect("verifying key");
        let mut record = record("s1");
        record.deposit_address =
            Address::from_script(&p2tr_script(&verifying_key), bitcoin::Network::Regtest)
                .expect("address")
                .to_string();
        Self {
            record,
            signer,
            deposit_key,
            deposit_public_key,
            verifying_key,
        }
    }

    /// The signature of `spend`, from a share made against the operator's
    /// commitments and finished by the operator.
    async fn signature(
        &self,
        operator: &TestOperator,
        spend: &StaticDepositClaimRecord,
    ) -> Vec<u8> {
        let sighash =
            sighash_from_tx(&spend.spend_tx, 0, &deposit_prevout(spend).unwrap()).unwrap();
        let share = sign_share(
            &self.signer,
            &sighash,
            &self.deposit_key,
            &self.deposit_public_key,
            &self.verifying_key,
            operator.commitments(),
        )
        .await
        .expect("share");
        operator.finish(
            &sighash,
            &self.verifying_key,
            &self.deposit_public_key,
            share.into_input_signing_data(),
        )
    }
}

#[tokio::test]
async fn a_spend_signed_before_the_operators_sign_spends_the_deposit() {
    let operator = TestOperator::new(3);
    let claim = SignableClaim::new(&operator).await;
    let signature = claim.signature(&operator, &claim.record).await;

    let spend = signed_spend_transaction(&claim.record, &signature).expect("signed spend");
    assert_eq!(spend.compute_txid(), claim.record.spend_tx.compute_txid());
    assert_eq!(spend.input[0].witness.to_vec(), vec![signature]);
}

#[tokio::test]
async fn a_signature_that_does_not_spend_the_deposit_is_refused() {
    let operator = TestOperator::new(3);
    let claim = SignableClaim::new(&operator).await;
    let mut other_spend = claim.record.clone();
    other_spend.spend_tx = build_spend_tx(&deposit_txid(), 0, 50_000, 400, &address(3));
    let signature = claim.signature(&operator, &other_spend).await;

    signed_spend_transaction(&other_spend, &signature).expect("the spend it was made for");
    let refused = signed_spend_transaction(&claim.record, &signature).unwrap_err();
    assert!(refused.to_string().contains("invalid spend signature"));
    assert!(signed_spend_transaction(&claim.record, &[0u8; 64]).is_err());
    assert!(signed_spend_transaction(&claim.record, &[]).is_err());
}

#[tokio::test]
async fn worker_broadcasts_the_spend_until_it_confirms() {
    let store = Arc::new(MockClaimStore::default());
    let chain = Arc::new(StubChain::default());
    let cosigner = Arc::new(StubCosigner::confirmed(&store, false));
    let deps = deps(
        &store,
        &chain,
        Arc::clone(&cosigner) as Arc<dyn StaticDepositSpendCosigner>,
    );

    let mut claim = record("s1");
    claim.transfer_id = Some("transfer-1".to_string());
    store.claims.lock().unwrap().push(claim.clone());
    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    assert_eq!(cosigner.calls.load(Ordering::SeqCst), 1);
    assert_eq!(chain.broadcasts.load(Ordering::SeqCst), 0);

    store.claims.lock().unwrap()[0].signed_spend_transaction = Some(claim.spend_tx.clone());
    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    assert_eq!(chain.broadcasts.load(Ordering::SeqCst), 1);
    process_pending_static_deposit_claims(&deps, true)
        .await
        .unwrap();
    assert_eq!(chain.broadcasts.load(Ordering::SeqCst), 2);
    assert_eq!(cosigner.calls.load(Ordering::SeqCst), 1);
    let broadcast = store.claims.lock().unwrap()[0].clone();
    assert!(broadcast.spend_broadcast_txid.is_some());
    assert!(!broadcast.spend_confirmed);

    chain.confirmed.store(true, Ordering::SeqCst);
    process_pending_static_deposit_claims(&deps, true)
        .await
        .unwrap();
    let confirmed = store.claims.lock().unwrap()[0].clone();
    assert!(confirmed.spend_confirmed);
    assert!(!confirmed.is_pending());
    assert_eq!(chain.broadcasts.load(Ordering::SeqCst), 2);
}

struct StubCosigner {
    store: Arc<MockClaimStore>,
    confirmed: AtomicBool,
    calls: AtomicUsize,
}

impl StubCosigner {
    fn confirmed(store: &Arc<MockClaimStore>, confirmed: bool) -> Self {
        Self {
            store: Arc::clone(store),
            confirmed: AtomicBool::new(confirmed),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl StaticDepositSpendCosigner for StubCosigner {
    async fn cosign_spend(&self, record: &StaticDepositClaimRecord) -> Result<bool, BoxError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.confirmed.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let transfer_id = record.transfer_id.clone().unwrap();
        self.store
            .set_signed_spend_transaction(&record.id, &transfer_id, &record.spend_tx)
            .await?;
        Ok(true)
    }
}

#[tokio::test]
async fn worker_runs_deferred_claim_before_broadcasting() {
    let store = Arc::new(MockClaimStore::default());
    let chain = Arc::new(StubChain::default());
    let claimer = Arc::new(StubCosigner::confirmed(&store, false));
    let deps = deps(
        &store,
        &chain,
        Arc::clone(&claimer) as Arc<dyn StaticDepositSpendCosigner>,
    );

    let mut rec = record("i1");
    rec.is_instant = true;
    rec.transfer_id = Some("transfer-i1".to_string());
    rec.utxo_swap_id = Some("swap-i1".to_string());
    store.claims.lock().unwrap().push(rec);

    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    assert_eq!(claimer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(chain.broadcasts.load(Ordering::SeqCst), 0);

    claimer.confirmed.store(true, Ordering::SeqCst);
    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    assert_eq!(claimer.calls.load(Ordering::SeqCst), 2);
    assert_eq!(chain.broadcasts.load(Ordering::SeqCst), 1);
    let broadcast = store.claims.lock().unwrap()[0].clone();
    assert!(broadcast.spend_broadcast_txid.is_some());

    process_pending_static_deposit_claims(&deps, false)
        .await
        .unwrap();
    assert_eq!(claimer.calls.load(Ordering::SeqCst), 2);
}

fn reported_address(
    verifying: &PublicKey,
    user_signing: &PublicKey,
    reported_verifying: &PublicKey,
) -> (String, pb::DepositAddressQueryResult) {
    let address = Address::p2tr(
        &Secp256k1::new(),
        verifying.x_only_public_key().0,
        None,
        bitcoin::Network::Regtest,
    )
    .to_string();
    let reported = pb::DepositAddressQueryResult {
        deposit_address: address.clone(),
        user_signing_public_key: user_signing.serialize().to_vec(),
        verifying_public_key: reported_verifying.serialize().to_vec(),
        ..Default::default()
    };
    (address, reported)
}

fn public_key(byte: u8) -> PublicKey {
    SecretKey::from_slice(&[byte; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

#[test]
fn an_address_is_confirmed_with_the_keys_the_operators_report() {
    let (user, user_signing, verifying) = (public_key(1), public_key(2), public_key(3));
    let (address, reported) = reported_address(&verifying, &user_signing, &verifying);

    let confirmed =
        confirm_deposit_address(&reported, &user, &address, spark::Network::Regtest).unwrap();

    assert_eq!(confirmed.address, address);
    assert_eq!(confirmed.user_identity_public_key, user);
    assert_eq!(confirmed.user_signing_public_key, user_signing);
    assert_eq!(confirmed.verifying_public_key, verifying);
}

#[test]
fn an_address_whose_reported_verifying_key_is_another_is_not_confirmed() {
    let (user, user_signing) = (public_key(1), public_key(2));
    let (address, reported) = reported_address(&public_key(3), &user_signing, &public_key(4));

    let refused = confirm_deposit_address(&reported, &user, &address, spark::Network::Regtest);

    assert!(matches!(refused, Err(StaticDepositError::InvalidInput(_))));
}
