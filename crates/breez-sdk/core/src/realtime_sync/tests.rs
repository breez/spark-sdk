//! Several devices of one wallet, each on real `SQLite` storage, against an
//! in-memory server that follows the real revision rules.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use anyhow::{Result, bail};
use breez_sdk_common::sync::{
    IncomingChange, NewRecordHandler, OutgoingChange, Record, RecordId, RecordOutcome,
    SigningClient, SyncProcessor, SyncService, SyncSigner, SyncerClient,
    proto::{
        GetLockReply, GetLockRequest, ListChangesReply, ListChangesRequest, ListenChangesRequest,
        Notification, Record as ProtoRecord, SetLockReply, SetLockRequest, SetRecordReply,
        SetRecordRequest, SetRecordStatus,
    },
    storage::SyncStorage,
};
use serde_json::{Value, json};
use tonic::{Status, Streaming};

use super::{SyncedRecordHandler, SyncedStorage, storage::RecordType};
use crate::{
    Contact, ConversionStatus, EventEmitter, EventListener, ListContactsRequest, LnurlPayInfo,
    Payment, PaymentDetails, PaymentMetadata, PaymentMethod, PaymentStatus, PaymentTokenMetadata,
    PaymentType, SdkEvent, Storage, TokenTransactionType,
    persist::{StoredCrossChainSwap, sqlite::SqliteStorage},
    sync_storage::{Record as StoredRecord, SyncStorageWrapper},
};

const LIST_CHANGES_LIMIT: usize = 1_000;
const MAX_RECORD_SIZE: usize = 65_536;

#[derive(Clone, Default)]
struct Snapshot {
    records: HashMap<String, ProtoRecord>,
    revision: u64,
}

impl Snapshot {
    fn write(&mut self, mut record: ProtoRecord) -> u64 {
        self.revision = self.revision.saturating_add(1);
        record.revision = self.revision;
        self.records.insert(record.id.clone(), record);
        self.revision
    }
}

#[derive(Default)]
struct ServerState {
    stored: Snapshot,
    /// How many more pushes succeed. `None` is no limit.
    pushes_left: Option<usize>,
    write_before_next_push: Option<ProtoRecord>,
    /// Whether records larger than [`MAX_RECORD_SIZE`] are stored.
    takes_large_records: bool,
    push_count: usize,
    last_list_len: usize,
}

/// A data-sync server for a single user.
#[derive(Default)]
struct FakeSyncServer {
    state: Mutex<ServerState>,
}

impl FakeSyncServer {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn state(&self) -> MutexGuard<'_, ServerState> {
        self.state.lock().unwrap()
    }

    fn wipe(&self) {
        self.restore(Snapshot::default());
    }

    fn snapshot(&self) -> Snapshot {
        self.state().stored.clone()
    }

    fn restore(&self, snapshot: Snapshot) {
        self.state().stored = snapshot;
    }

    fn fail_pushes(&self, fail: bool) {
        self.state().pushes_left = fail.then_some(0);
    }

    fn fail_pushes_after(&self, successful: usize) {
        self.state().pushes_left = Some(successful);
    }

    /// Stores the record as another device's write just before the next push.
    fn write_before_next_push(&self, id: &RecordId, data: &HashMap<String, Value>) {
        self.state().write_before_next_push = Some(proto_record(id, data));
    }

    /// Stores the contact as another device's write.
    fn write_contact(&self, id: &str, updated_at: u64) {
        let record = proto_record(&contact_id(id), &contact_data(id, updated_at));
        self.state().stored.write(record);
    }

    fn push_count(&self) -> usize {
        self.state().push_count
    }

    fn last_list_len(&self) -> usize {
        self.state().last_list_len
    }

    fn revision(&self) -> u64 {
        self.state().stored.revision
    }

    fn record(&self, id: &RecordId) -> Option<HashMap<String, Value>> {
        let state = self.state();
        let record = state.stored.records.get(&id.to_id_string())?;
        let mut content: Value = serde_json::from_slice(&record.data).unwrap();
        Some(serde_json::from_value(content["data"].take()).unwrap())
    }

    fn contact_updated_at(&self, id: &str) -> Option<u64> {
        self.record(&contact_id(id))?.get("updated_at")?.as_u64()
    }
}

#[macros::async_trait]
impl SyncerClient for FakeSyncServer {
    async fn set_record(&self, req: SetRecordRequest) -> Result<SetRecordReply> {
        let mut state = self.state();
        if let Some(record) = state.write_before_next_push.take() {
            state.stored.write(record);
        }
        if state.pushes_left == Some(0) {
            bail!("push failed");
        }

        let record = req.record.unwrap();
        if record.data.len() > MAX_RECORD_SIZE && !state.takes_large_records {
            return Err(Status::invalid_argument("record data exceeds maximum size").into());
        }
        if let Some(existing) = state.stored.records.get(&record.id)
            && existing.revision != record.revision
        {
            return Ok(SetRecordReply {
                status: SetRecordStatus::Conflict.into(),
                new_revision: 0,
            });
        }
        let new_revision = state.stored.write(record);
        state.push_count = state.push_count.saturating_add(1);
        state.pushes_left = state.pushes_left.map(|left| left.saturating_sub(1));
        Ok(SetRecordReply {
            status: SetRecordStatus::Success.into(),
            new_revision,
        })
    }

    async fn list_changes(&self, req: ListChangesRequest) -> Result<ListChangesReply> {
        let mut state = self.state();
        let mut changes: Vec<_> = state
            .stored
            .records
            .values()
            .filter(|record| record.revision > req.since_revision)
            .cloned()
            .collect();
        changes.sort_by_key(|record| record.revision);
        changes.truncate(LIST_CHANGES_LIMIT);
        state.last_list_len = changes.len();
        Ok(ListChangesReply { changes })
    }

    async fn listen_changes(&self, _: ListenChangesRequest) -> Result<Streaming<Notification>> {
        bail!("subscriptions are not supported")
    }

    async fn set_lock(&self, _: SetLockRequest) -> Result<SetLockReply> {
        bail!("locks are not supported")
    }

    async fn get_lock(&self, _: GetLockRequest) -> Result<GetLockReply> {
        bail!("locks are not supported")
    }
}

/// Leaves record data readable by [`FakeSyncServer`].
pub(super) struct PlainSigner;

#[macros::async_trait]
impl SyncSigner for PlainSigner {
    async fn sign_ecdsa_recoverable(&self, _: &[u8]) -> Result<Vec<u8>> {
        Ok(vec![1; 65])
    }

    async fn encrypt_ecies(&self, msg: Vec<u8>) -> Result<Vec<u8>> {
        Ok(msg)
    }

    async fn decrypt_ecies(&self, msg: Vec<u8>) -> Result<Vec<u8>> {
        Ok(msg)
    }
}

/// The record handler of an app too old to read any record.
struct OldAppHandler;

#[macros::async_trait]
impl NewRecordHandler for OldAppHandler {
    async fn on_incoming_change(&self, _: IncomingChange) -> Result<RecordOutcome> {
        Ok(RecordOutcome::Deferred)
    }

    async fn on_replay_outgoing_change(&self, _: OutgoingChange) -> Result<()> {
        Ok(())
    }

    fn merge_unsynced(&self, _: &Record, _: &Record) -> Option<Record> {
        None
    }

    async fn on_sync_completed(&self, _: Option<u32>, _: Option<u32>) -> Result<()> {
        Ok(())
    }

    async fn on_sync_failed(&self) {}
}

/// Edits contact "edited" and deletes contact "deleted", each right before its
/// incoming record is first written to the wallet's tables.
struct UserEditsMeanwhile {
    inner: SyncedRecordHandler,
    changed_ids: Mutex<HashSet<String>>,
    synced_storage: Arc<OnceLock<Arc<dyn Storage>>>,
}

#[macros::async_trait]
impl NewRecordHandler for UserEditsMeanwhile {
    async fn on_incoming_change(&self, change: IncomingChange) -> Result<RecordOutcome> {
        let id = change.new_state.id.data_id.clone();
        if self.changed_ids.lock().unwrap().insert(id.clone()) {
            let storage = self.synced_storage.get().unwrap();
            match id.as_str() {
                "edited" => storage.insert_contact(contact("edited", 40)).await?,
                "deleted" => storage.delete_contact(id).await?,
                _ => {}
            }
        }
        self.inner.on_incoming_change(change).await
    }

    async fn on_replay_outgoing_change(&self, change: OutgoingChange) -> Result<()> {
        self.inner.on_replay_outgoing_change(change).await
    }

    fn merge_unsynced(&self, local: &Record, remote: &Record) -> Option<Record> {
        self.inner.merge_unsynced(local, remote)
    }

    async fn on_sync_completed(&self, incoming: Option<u32>, outgoing: Option<u32>) -> Result<()> {
        self.inner.on_sync_completed(incoming, outgoing).await
    }

    async fn on_sync_failed(&self) {}
}

struct Device {
    storage: Arc<dyn Storage>,
    processor: SyncProcessor,
}

impl Device {
    /// Starts the wallet stored in `dir`. Opening a directory again is a restart.
    async fn open(dir: &Path, server: &Arc<FakeSyncServer>, server_changed: bool) -> Self {
        let local: Arc<dyn Storage> = Arc::new(SqliteStorage::new(dir).unwrap());
        let handler =
            SyncedRecordHandler::new(Arc::clone(&local), Arc::new(EventEmitter::new(true)), None);
        Self::open_with(local, Arc::new(handler), server, server_changed).await
    }

    /// Like [`Self::open`], with an app that cannot read any record.
    async fn open_old_app(dir: &Path, server: &Arc<FakeSyncServer>, server_changed: bool) -> Self {
        let local: Arc<dyn Storage> = Arc::new(SqliteStorage::new(dir).unwrap());
        Self::open_with(local, Arc::new(OldAppHandler), server, server_changed).await
    }

    async fn open_with(
        local: Arc<dyn Storage>,
        handler: Arc<dyn NewRecordHandler>,
        server: &Arc<FakeSyncServer>,
        server_changed: bool,
    ) -> Self {
        let sync_storage: Arc<dyn SyncStorage> =
            Arc::new(SyncStorageWrapper::new(Arc::clone(&local)));
        let sync_service = Arc::new(SyncService::new(Arc::clone(&sync_storage)));
        let client = SigningClient::new(
            Arc::clone(server) as Arc<dyn SyncerClient>,
            Arc::new(PlainSigner),
            uuid::Uuid::new_v4().to_string(),
        );
        let processor = SyncProcessor::new(
            client,
            sync_service.get_sync_trigger(),
            handler,
            sync_storage,
        );
        processor.prepare(server_changed).await.unwrap();
        Self {
            storage: Arc::new(SyncedStorage::new(local, sync_service)),
            processor,
        }
    }

    /// Writes through this storage are queued for sync, like the user's.
    fn storage(&self) -> &Arc<dyn Storage> {
        &self.storage
    }

    async fn sync(&self) -> Result<()> {
        self.processor.sync_once().await
    }

    async fn save_contact(&self, id: &str, updated_at: u64) {
        self.storage
            .insert_contact(contact(id, updated_at))
            .await
            .unwrap();
    }

    async fn contact(&self, id: &str) -> Option<Contact> {
        self.storage.get_contact(id.to_string()).await.ok()
    }

    async fn contact_updated_at(&self, id: &str) -> Option<u64> {
        self.contact(id).await.map(|contact| contact.updated_at)
    }

    async fn contact_count(&self) -> usize {
        let all = ListContactsRequest {
            offset: None,
            limit: Some(u32::MAX),
        };
        self.storage.list_contacts(all).await.unwrap().len()
    }

    async fn cursor(&self) -> u64 {
        self.storage.get_last_revision().await.unwrap()
    }
}

fn proto_record(id: &RecordId, data: &HashMap<String, Value>) -> ProtoRecord {
    ProtoRecord {
        id: id.to_id_string(),
        revision: 0,
        schema_version: "1.0.0".to_string(),
        data: serde_json::to_vec(&json!({ "id": id, "data": data })).unwrap(),
    }
}

fn contact(id: &str, updated_at: u64) -> Contact {
    Contact {
        id: id.to_string(),
        name: format!("{id} at {updated_at}"),
        payment_identifier: format!("{id}@example.com"),
        created_at: 1,
        updated_at,
    }
}

fn contact_data(id: &str, updated_at: u64) -> HashMap<String, Value> {
    serde_json::from_value(json!(contact(id, updated_at))).unwrap()
}

fn contact_id(id: &str) -> RecordId {
    RecordId::new(RecordType::Contact.to_string(), id)
}

pub(super) fn new_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("breez-test-sync-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Two devices that both hold contact "c" at 10, synced to `server`.
async fn two_devices_sharing_a_contact(server: &Arc<FakeSyncServer>) -> (PathBuf, PathBuf) {
    let (dir_a, dir_b) = (new_dir(), new_dir());
    let a = Device::open(&dir_a, server, false).await;
    a.save_contact("c", 10).await;
    a.sync().await.unwrap();
    let b = Device::open(&dir_b, server, false).await;
    b.sync().await.unwrap();
    assert_eq!(b.contact_updated_at("c").await, Some(10));
    (dir_a, dir_b)
}

/// A device that holds contact "c" at 10, synced to a server of its own.
async fn device_with_a_contact() -> PathBuf {
    let dir = new_dir();
    let device = Device::open(&dir, &FakeSyncServer::new(), false).await;
    device.save_contact("c", 10).await;
    device.sync().await.unwrap();
    dir
}

/// A server that already holds contact "c", written by a device that is gone.
async fn server_with_a_contact(updated_at: u64) -> Arc<FakeSyncServer> {
    let server = FakeSyncServer::new();
    let device = Device::open(&new_dir(), &server, false).await;
    device.save_contact("c", updated_at).await;
    device.sync().await.unwrap();
    server
}

#[tokio::test]
async fn moving_to_an_empty_server_carries_everything() {
    let old_server = FakeSyncServer::new();
    let dir = new_dir();
    let device = Device::open(&dir, &old_server, false).await;
    device.save_contact("kept", 10).await;
    device.save_contact("deleted", 10).await;
    device
        .storage()
        .insert_payment_metadata(
            "payment".to_string(),
            PaymentMetadata {
                lnurl_pay_info: Some(LnurlPayInfo {
                    ln_address: Some("bob@example.com".to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    device
        .storage()
        .set_cross_chain_swap(StoredCrossChainSwap {
            provider: "orchestra".to_string(),
            id: "swap".to_string(),
            is_terminal: false,
            updated_at: 10,
            data: "{}".to_string(),
            secrets: "secret".to_string(),
        })
        .await
        .unwrap();
    device.sync().await.unwrap();
    device
        .storage()
        .delete_contact("deleted".to_string())
        .await
        .unwrap();
    device.sync().await.unwrap();

    let new_server = FakeSyncServer::new();
    let device = Device::open(&dir, &new_server, true).await;
    device.sync().await.unwrap();

    let ids = [
        contact_id("kept"),
        contact_id("deleted"),
        RecordId::new(RecordType::PaymentMetadata.to_string(), "payment"),
        RecordId::new(RecordType::CrossChainSwap.to_string(), "orchestra:swap"),
    ];
    for id in &ids {
        let moved = new_server.record(id);
        assert!(moved.is_some(), "{id:?} is missing");
        assert_eq!(moved, old_server.record(id));
    }
    assert!(
        new_server
            .record(&contact_id("deleted"))
            .unwrap()
            .contains_key("deleted_at")
    );
    assert_eq!(new_server.push_count(), ids.len());
    assert!(
        device
            .storage()
            .get_sync_records(0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn late_device_with_older_data_does_not_overwrite() {
    let (dir_a, dir_b) = two_devices_sharing_a_contact(&FakeSyncServer::new()).await;
    let new_server = FakeSyncServer::new();

    let a = Device::open(&dir_a, &new_server, true).await;
    a.save_contact("c", 20).await;
    a.sync().await.unwrap();
    let b = Device::open(&dir_b, &new_server, true).await;
    b.sync().await.unwrap();
    a.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(20));
    assert_eq!(a.contact_updated_at("c").await, Some(20));
    assert_eq!(b.contact_updated_at("c").await, Some(20));
}

#[tokio::test]
async fn late_device_with_newer_data_wins() {
    let old_server = FakeSyncServer::new();
    let (dir_a, dir_b) = two_devices_sharing_a_contact(&old_server).await;
    let new_server = FakeSyncServer::new();

    let a = Device::open(&dir_a, &new_server, true).await;
    a.save_contact("c", 20).await;
    a.sync().await.unwrap();
    let b = Device::open(&dir_b, &old_server, false).await;
    b.save_contact("c", 30).await;
    b.sync().await.unwrap();
    let b = Device::open(&dir_b, &new_server, true).await;
    b.sync().await.unwrap();
    a.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(30));
    assert_eq!(a.contact_updated_at("c").await, Some(30));
    assert_eq!(b.contact_updated_at("c").await, Some(30));
}

#[tokio::test]
async fn deleted_contact_does_not_come_back() {
    let (dir_a, dir_b) = two_devices_sharing_a_contact(&FakeSyncServer::new()).await;
    let new_server = FakeSyncServer::new();

    let a = Device::open(&dir_a, &new_server, true).await;
    a.storage().delete_contact("c".to_string()).await.unwrap();
    a.sync().await.unwrap();
    let b = Device::open(&dir_b, &new_server, true).await;
    assert!(b.contact("c").await.is_some());
    b.sync().await.unwrap();
    a.sync().await.unwrap();

    assert!(a.contact("c").await.is_none());
    assert!(b.contact("c").await.is_none());
    assert!(
        new_server
            .record(&contact_id("c"))
            .unwrap()
            .contains_key("deleted_at")
    );
}

#[tokio::test]
async fn two_devices_moving_at_once_keep_both_sets() {
    let (dir_a, dir_b) = (new_dir(), new_dir());
    for (dir, own_contact) in [(&dir_a, "only-a"), (&dir_b, "only-b")] {
        let device = Device::open(dir, &FakeSyncServer::new(), false).await;
        device.save_contact("shared", 10).await;
        device.save_contact(own_contact, 10).await;
        device.sync().await.unwrap();
    }

    let new_server = FakeSyncServer::new();
    let a = Device::open(&dir_a, &new_server, true).await;
    let b = Device::open(&dir_b, &new_server, true).await;
    new_server.fail_pushes_after(1);
    a.sync().await.unwrap_err();
    new_server.fail_pushes(false);
    b.sync().await.unwrap();
    a.sync().await.unwrap();
    b.sync().await.unwrap();

    for id in ["shared", "only-a", "only-b"] {
        assert_eq!(new_server.contact_updated_at(id), Some(10), "server, {id}");
        assert_eq!(a.contact_updated_at(id).await, Some(10), "a, {id}");
        assert_eq!(b.contact_updated_at(id).await, Some(10), "b, {id}");
    }
    assert_eq!(new_server.push_count(), 3);
}

#[tokio::test]
async fn local_win_overtaken_before_its_push() {
    let dir_a = device_with_a_contact().await;
    let new_server = server_with_a_contact(5).await;

    let a = Device::open(&dir_a, &new_server, true).await;
    new_server.fail_pushes(true);
    a.sync().await.unwrap_err();
    assert_eq!(a.contact_updated_at("c").await, Some(10));
    new_server.fail_pushes(false);

    let c = Device::open(&new_dir(), &new_server, false).await;
    c.sync().await.unwrap();
    c.save_contact("c", 20).await;
    c.sync().await.unwrap();
    a.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(20));
    assert_eq!(a.contact_updated_at("c").await, Some(20));
    assert_eq!(c.contact_updated_at("c").await, Some(20));
}

#[tokio::test]
async fn local_win_survives_a_restart() {
    let dir_a = device_with_a_contact().await;
    let new_server = server_with_a_contact(5).await;

    let a = Device::open(&dir_a, &new_server, true).await;
    new_server.fail_pushes(true);
    a.sync().await.unwrap_err();
    drop(a);

    let a = Device::open(&dir_a, &new_server, false).await;
    new_server.fail_pushes(false);
    a.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(10));
    assert_eq!(a.contact_updated_at("c").await, Some(10));
}

/// Both servers hold the contact at revision 1, so a merge with the first one must
/// not count as a merge with the second.
#[tokio::test]
async fn second_move_forgets_a_merge_with_the_first_server() {
    let dir = device_with_a_contact().await;
    let first_server = server_with_a_contact(5).await;
    let second_server = server_with_a_contact(20).await;

    let a = Device::open(&dir, &first_server, true).await;
    first_server.fail_pushes(true);
    a.sync().await.unwrap_err();
    let a = Device::open(&dir, &second_server, true).await;
    a.sync().await.unwrap();

    assert_eq!(second_server.contact_updated_at("c"), Some(20));
    assert_eq!(a.contact_updated_at("c").await, Some(20));
}

#[tokio::test]
async fn edit_during_a_move_wins() {
    let dir_a = device_with_a_contact().await;
    let new_server = server_with_a_contact(5).await;

    let a = Device::open(&dir_a, &new_server, true).await;
    new_server.fail_pushes(true);
    a.sync().await.unwrap_err();
    a.save_contact("c", 40).await;
    new_server.fail_pushes(false);
    a.sync().await.unwrap();
    let b = Device::open(&new_dir(), &new_server, false).await;
    b.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(40));
    assert_eq!(a.contact_updated_at("c").await, Some(40));
    assert_eq!(b.contact_updated_at("c").await, Some(40));
}

#[tokio::test]
async fn edits_while_records_are_applied_win() {
    let ids = ["unchanged", "edited", "deleted"];
    let (dir_a, dir_b) = (new_dir(), new_dir());
    for dir in [&dir_a, &dir_b] {
        let device = Device::open(dir, &FakeSyncServer::new(), false).await;
        for id in ids {
            device.save_contact(id, 10).await;
        }
        device.sync().await.unwrap();
    }
    let new_server = FakeSyncServer::new();
    for id in ids {
        new_server.write_contact(id, 10);
    }

    let local: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&dir_a).unwrap());
    let synced_storage = Arc::new(OnceLock::new());
    let handler = UserEditsMeanwhile {
        inner: SyncedRecordHandler::new(
            Arc::clone(&local),
            Arc::new(EventEmitter::new(true)),
            None,
        ),
        changed_ids: Mutex::default(),
        synced_storage: Arc::clone(&synced_storage),
    };
    let a = Device::open_with(local, Arc::new(handler), &new_server, true).await;
    let _ = synced_storage.set(Arc::clone(a.storage()));
    a.sync().await.unwrap();
    let b = Device::open(&dir_b, &new_server, true).await;
    b.sync().await.unwrap();

    for (name, device) in [("a", &a), ("b", &b)] {
        assert_eq!(
            device.contact_updated_at("unchanged").await,
            Some(10),
            "{name}"
        );
        assert_eq!(
            device.contact_updated_at("edited").await,
            Some(40),
            "{name}"
        );
        assert_eq!(device.contact_updated_at("deleted").await, None, "{name}");
    }
}

#[tokio::test]
async fn conflicting_push_is_merged_on_retry() {
    let dir = device_with_a_contact().await;
    let new_server = FakeSyncServer::new();

    let a = Device::open(&dir, &new_server, true).await;
    new_server.write_before_next_push(&contact_id("c"), &contact_data("c", 20));
    a.sync().await.unwrap_err();
    a.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(20));
    assert_eq!(a.contact_updated_at("c").await, Some(20));
}

#[tokio::test]
async fn own_pushes_after_a_gap_are_passed() {
    let server = FakeSyncServer::new();
    let a = Device::open(&new_dir(), &server, false).await;
    for id in ["a1", "a2", "a3"] {
        a.save_contact(id, 10).await;
    }
    server.write_before_next_push(&contact_id("other"), &contact_data("other", 10));

    a.sync().await.unwrap();
    a.sync().await.unwrap();
    for id in ["a1", "a2", "a3", "other"] {
        assert_eq!(a.contact_updated_at(id).await, Some(10), "{id}");
    }
    assert_eq!(a.cursor().await, server.revision());

    a.sync().await.unwrap();
    assert_eq!(server.last_list_len(), 0);
}

#[tokio::test]
async fn interrupted_move_resumes() {
    let dir = new_dir();
    let ids: Vec<String> = (0..10).map(|i| format!("c{i}")).collect();
    let device = Device::open(&dir, &FakeSyncServer::new(), false).await;
    for id in &ids {
        device.save_contact(id, 10).await;
    }
    device.sync().await.unwrap();

    let new_server = FakeSyncServer::new();
    let device = Device::open(&dir, &new_server, true).await;
    new_server.fail_pushes_after(4);
    device.sync().await.unwrap_err();
    drop(device);
    new_server.fail_pushes(false);
    let device = Device::open(&dir, &new_server, false).await;
    device.sync().await.unwrap();

    for id in &ids {
        assert_eq!(new_server.contact_updated_at(id), Some(10), "{id}");
    }
    assert_eq!(new_server.push_count(), 10);
}

#[tokio::test]
async fn moving_back_carries_changes_made_away() {
    let first_server = FakeSyncServer::new();
    let dir = new_dir();
    let device = Device::open(&dir, &first_server, false).await;
    device.save_contact("c", 10).await;
    device.sync().await.unwrap();

    let device = Device::open(&dir, &FakeSyncServer::new(), true).await;
    device.sync().await.unwrap();
    device.save_contact("c", 20).await;
    device.sync().await.unwrap();
    let device = Device::open(&dir, &first_server, true).await;
    device.sync().await.unwrap();

    assert_eq!(first_server.contact_updated_at("c"), Some(20));
    assert_eq!(device.contact_updated_at("c").await, Some(20));
}

#[tokio::test]
async fn false_alarm_changes_nothing() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let ids = ["c1", "c2", "c3"];
    let device = Device::open(&dir, &server, false).await;
    for id in ids {
        device.save_contact(id, 10).await;
    }
    device.sync().await.unwrap();
    device
        .storage()
        .delete_contact("c3".to_string())
        .await
        .unwrap();
    device.sync().await.unwrap();
    let push_count = server.push_count();
    let records = ids.map(|id| server.record(&contact_id(id)));

    let device = Device::open(&dir, &server, true).await;
    device.sync().await.unwrap();

    assert_eq!(server.push_count(), push_count);
    assert_eq!(ids.map(|id| server.record(&contact_id(id))), records);
    assert_eq!(device.contact_updated_at("c1").await, Some(10));
    assert_eq!(device.contact_updated_at("c2").await, Some(10));
    assert_eq!(device.contact_count().await, 2);
    assert_eq!(device.cursor().await, server.revision());
}

#[tokio::test]
async fn second_switch_before_the_first_finished() {
    let dir = new_dir();
    let ids: Vec<String> = (0..10).map(|i| format!("c{i}")).collect();
    let device = Device::open(&dir, &FakeSyncServer::new(), false).await;
    for id in &ids {
        device.save_contact(id, 10).await;
    }
    device.sync().await.unwrap();

    let second_server = FakeSyncServer::new();
    let device = Device::open(&dir, &second_server, true).await;
    second_server.fail_pushes_after(4);
    device.sync().await.unwrap_err();
    drop(device);
    let third_server = FakeSyncServer::new();
    let device = Device::open(&dir, &third_server, true).await;
    device.sync().await.unwrap();

    for id in &ids {
        assert_eq!(third_server.contact_updated_at(id), Some(10), "{id}");
    }
}

#[tokio::test]
async fn unreadable_record_is_applied_by_an_upgrade_after_two_moves() {
    let dir = new_dir();
    let device = Device::open_old_app(&dir, &server_with_a_contact(10).await, false).await;
    device.sync().await.unwrap();
    let device = Device::open_old_app(&dir, &server_with_a_contact(10).await, true).await;
    device.sync().await.unwrap();
    let last_server = FakeSyncServer::new();
    let device = Device::open_old_app(&dir, &last_server, true).await;
    device.sync().await.unwrap();
    assert!(device.contact("c").await.is_none());

    let device = Device::open(&dir, &last_server, false).await;
    device.sync().await.unwrap();

    assert_eq!(device.contact_updated_at("c").await, Some(10));
    assert_eq!(last_server.contact_updated_at("c"), Some(10));
}

#[tokio::test]
async fn pull_reads_every_page() {
    let server = FakeSyncServer::new();
    for i in 0..2_500 {
        server.write_contact(&format!("c{i}"), 10);
    }

    let device = Device::open(&new_dir(), &server, false).await;
    device.sync().await.unwrap();

    assert_eq!(device.contact_count().await, 2_500);
    assert_eq!(device.cursor().await, server.revision());
}

#[tokio::test]
async fn wiped_server_is_refilled() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let ids = ["c1", "c2", "c3", "c4", "c5"];
    let device = Device::open(&dir, &server, false).await;
    for id in ids {
        device.save_contact(id, 10).await;
    }
    device.sync().await.unwrap();

    server.wipe();
    let device = Device::open(&dir, &server, false).await;
    device.sync().await.unwrap();

    for id in ids {
        assert_eq!(server.contact_updated_at(id), Some(10), "{id}");
    }
}

#[tokio::test]
async fn restored_backup_gets_the_missing_records() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let device = Device::open(&dir, &server, false).await;
    device.save_contact("before", 10).await;
    device.sync().await.unwrap();
    let backup = server.snapshot();
    device.save_contact("before", 20).await;
    device.save_contact("after", 20).await;
    device.sync().await.unwrap();

    server.restore(backup);
    let device = Device::open(&dir, &server, false).await;
    device.sync().await.unwrap();

    assert_eq!(server.contact_updated_at("before"), Some(20));
    assert_eq!(server.contact_updated_at("after"), Some(20));
}

#[tokio::test]
async fn refilled_server_is_noticed() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let first_set = ["a1", "a2"];
    let second_set = ["b1", "b2", "b3"];
    let a = Device::open(&dir, &server, false).await;
    for id in first_set {
        a.save_contact(id, 10).await;
    }
    a.sync().await.unwrap();

    server.wipe();
    let b = Device::open(&new_dir(), &server, false).await;
    for id in second_set {
        b.save_contact(id, 10).await;
    }
    b.sync().await.unwrap();
    assert!(server.revision() > a.cursor().await);
    let a = Device::open(&dir, &server, false).await;
    a.sync().await.unwrap();

    for id in first_set.into_iter().chain(second_set) {
        assert_eq!(server.contact_updated_at(id), Some(10), "server, {id}");
        assert_eq!(a.contact_updated_at(id).await, Some(10), "a, {id}");
    }
}

#[tokio::test]
async fn unchanged_server_is_not_merged() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let device = Device::open(&dir, &server, false).await;
    device.save_contact("c1", 10).await;
    device.save_contact("c2", 10).await;
    device.sync().await.unwrap();
    let push_count = server.push_count();

    let device = Device::open(&dir, &server, false).await;
    device.sync().await.unwrap();

    assert_eq!(server.push_count(), push_count);
    assert_eq!(server.last_list_len(), 1);
}

#[tokio::test]
async fn last_record_edited_past_the_first_page() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let device = Device::open(&dir, &server, false).await;
    device.save_contact("last", 10).await;
    device.sync().await.unwrap();
    let push_count = server.push_count();

    for i in 0..1_500 {
        server.write_contact(&format!("c{i}"), 10);
    }
    server.write_contact("last", 20);
    let device = Device::open(&dir, &server, false).await;
    device.sync().await.unwrap();

    assert_eq!(device.contact_count().await, 1_501);
    assert_eq!(device.contact_updated_at("last").await, Some(20));
    assert_eq!(device.cursor().await, server.revision());
    assert_eq!(server.push_count(), push_count);
}

/// Some Node.js wallets hold synced rows whose data is empty.
#[tokio::test]
async fn emptied_rows_are_restored_from_the_server() {
    let server = FakeSyncServer::new();
    let dir = new_dir();
    let device = Device::open(&dir, &server, false).await;
    device.save_contact("c", 10).await;
    device.sync().await.unwrap();
    let revision = device.cursor().await;
    let synced_rows = device.storage().get_sync_records(revision).await.unwrap();
    device
        .storage()
        .update_record_from_incoming(StoredRecord {
            data: HashMap::new(),
            ..synced_rows[0].clone()
        })
        .await
        .unwrap();

    let device = Device::open(&dir, &server, false).await;
    device.sync().await.unwrap();

    let restored_rows = device.storage().get_sync_records(revision).await.unwrap();
    assert_eq!(restored_rows.len(), 1);
    assert_eq!(restored_rows[0].data, synced_rows[0].data);
    assert_eq!(server.contact_updated_at("c"), Some(10));
    assert_eq!(device.contact_updated_at("c").await, Some(10));
}

/// An older server stored records of any size.
#[tokio::test]
async fn record_the_new_server_refuses_does_not_stop_a_move() {
    let old_server = FakeSyncServer::new();
    old_server.state().takes_large_records = true;
    let dir = new_dir();
    let device = Device::open(&dir, &old_server, false).await;
    let large_contact = Contact {
        name: "x".repeat(MAX_RECORD_SIZE),
        ..contact("large", 10)
    };
    let storage = device.storage();
    storage.insert_contact(large_contact).await.unwrap();
    device.save_contact("c", 10).await;
    device.sync().await.unwrap();

    let new_server = FakeSyncServer::new();
    let device = Device::open(&dir, &new_server, true).await;
    device.save_contact("queued", 10).await;
    device.sync().await.unwrap();

    assert_eq!(new_server.contact_updated_at("c"), Some(10));
    assert_eq!(new_server.contact_updated_at("queued"), Some(10));
    assert_eq!(new_server.contact_updated_at("large"), None);
}

fn payment(id: &str) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 1_000,
        fees: 0,
        timestamp: 1,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    }
}

/// A payment of a token whose supply only fits in 128 bits.
fn token_payment(id: &str) -> Payment {
    Payment {
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: PaymentTokenMetadata {
                identifier: "token".to_string(),
                issuer_public_key: "issuer".to_string(),
                name: "Token".to_string(),
                ticker: "TKN".to_string(),
                decimals: 18,
                max_supply: u128::MAX,
                is_freezable: false,
            },
            tx_hash: "hash".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        }),
        ..payment(id)
    }
}

fn conversion_metadata(status: ConversionStatus) -> PaymentMetadata {
    PaymentMetadata {
        conversion_status: Some(status),
        ..Default::default()
    }
}

/// Collects the ids of the payments announced as updated.
#[derive(Clone, Default)]
struct UpdatedPayments(Arc<Mutex<Vec<String>>>);

impl UpdatedPayments {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

#[macros::async_trait]
impl EventListener for UpdatedPayments {
    async fn on_event(&self, event: SdkEvent) {
        if let SdkEvent::PaymentMetadataUpdated { payment } = event {
            self.0.lock().unwrap().push(payment.id);
        }
    }
}

/// A handler on `local` that finished its first pull, so that it announces updates.
async fn announcing_handler(local: &Arc<dyn Storage>) -> (SyncedRecordHandler, UpdatedPayments) {
    let updated = UpdatedPayments::default();
    let emitter = Arc::new(EventEmitter::new(true));
    emitter
        .add_external_listener(Box::new(updated.clone()))
        .await;
    let handler = SyncedRecordHandler::new(Arc::clone(local), emitter, None);
    handler.on_sync_completed(Some(0), None).await.unwrap();
    (handler, updated)
}

#[tokio::test]
async fn own_pushes_after_a_gap_are_not_announced() {
    let server = FakeSyncServer::new();
    let local: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&new_dir()).unwrap());
    let (handler, updated) = announcing_handler(&local).await;
    let a = Device::open_with(local, Arc::new(handler), &server, false).await;
    for id in ["p1", "p2"] {
        a.storage().apply_payment_update(payment(id)).await.unwrap();
        a.storage()
            .insert_payment_metadata(
                id.to_string(),
                conversion_metadata(ConversionStatus::Pending),
            )
            .await
            .unwrap();
    }
    server.write_before_next_push(&contact_id("other"), &contact_data("other", 10));
    a.sync().await.unwrap();
    a.sync().await.unwrap();
    assert_eq!(a.contact_updated_at("other").await, Some(10));
    assert_eq!(updated.take(), Vec::<String>::new());

    let b = Device::open(&new_dir(), &server, false).await;
    b.sync().await.unwrap();
    b.storage()
        .insert_payment_metadata(
            "p1".to_string(),
            conversion_metadata(ConversionStatus::Completed),
        )
        .await
        .unwrap();
    b.sync().await.unwrap();
    a.sync().await.unwrap();
    assert_eq!(updated.take(), ["p1"]);
}

/// The record is stored before the wallet's tables, so a retry finds it unchanged.
#[tokio::test]
async fn payment_updated_by_a_retry_is_announced() {
    let local: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&new_dir()).unwrap());
    let (handler, updated) = announcing_handler(&local).await;
    let record = |id: &str| Record {
        id: RecordId::new(RecordType::PaymentMetadata.to_string(), id),
        revision: 1,
        schema_version: RecordType::PaymentMetadata.schema_version(),
        data: serde_json::from_value(json!(conversion_metadata(ConversionStatus::Completed)))
            .unwrap(),
    };

    for payment in [payment("spark"), token_payment("token")] {
        let id = payment.id.clone();
        local.apply_payment_update(payment).await.unwrap();
        for expected in [vec![id.as_str()], vec![]] {
            let retried = IncomingChange {
                new_state: record(&id),
                old_state: Some(record(&id)),
            };
            let _ = handler.on_incoming_change(retried).await.unwrap();
            assert_eq!(updated.take(), expected, "{id}");
        }
    }
}
