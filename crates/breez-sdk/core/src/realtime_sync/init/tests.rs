use std::collections::HashMap;

use super::*;
use crate::{
    persist::sqlite::SqliteStorage,
    realtime_sync::tests::{PlainSigner, new_dir},
    sync_storage::{Record, RecordId},
};

const OTHER_URL: &str = "https://sync.example.com";

fn new_storage() -> Arc<dyn Storage> {
    Arc::new(SqliteStorage::new(&new_dir()).unwrap())
}

async fn remember(storage: &Arc<dyn Storage>, url: &str) {
    storage
        .set_cached_item(SYNC_SERVER_URL_CACHE_KEY.to_string(), url.to_string())
        .await
        .unwrap();
}

async fn changed(storage: &Arc<dyn Storage>, url: &str) -> bool {
    sync_server_changed(storage, url).await.unwrap()
}

#[tokio::test]
async fn nothing_remembered_counts_as_the_breez_server() {
    let storage = new_storage();

    assert!(!changed(&storage, BREEZ_SYNC_SERVICE_URL).await);
    assert!(changed(&storage, OTHER_URL).await);
}

#[tokio::test]
async fn remembered_url_is_compared() {
    let storage = new_storage();
    remember(&storage, OTHER_URL).await;

    assert!(!changed(&storage, OTHER_URL).await);
    assert!(changed(&storage, BREEZ_SYNC_SERVICE_URL).await);
}

#[tokio::test]
async fn unchanged_url_is_remembered_too() {
    let storage = new_storage();

    remember_sync_server(&storage, BREEZ_SYNC_SERVICE_URL.to_string())
        .await
        .unwrap();

    let remembered = storage
        .get_cached_item(SYNC_SERVER_URL_CACHE_KEY.to_string())
        .await
        .unwrap();
    assert_eq!(remembered.as_deref(), Some(BREEZ_SYNC_SERVICE_URL));
}

async fn set_synced_at_5(storage: &Arc<dyn Storage>) {
    storage
        .update_record_from_incoming(Record {
            id: RecordId::new("Contact".to_string(), "c".to_string()),
            revision: 5,
            schema_version: "1.0.0".to_string(),
            data: HashMap::new(),
        })
        .await
        .unwrap();
}

async fn records_at(storage: &Arc<dyn Storage>, revision: u64) -> usize {
    storage.get_sync_records(revision).await.unwrap().len()
}

/// Starts sync against a server that cannot be reached.
async fn start(storage: &Arc<dyn Storage>, url: &str) -> tokio::sync::watch::Sender<()> {
    let (shutdown, shutdown_receiver) = tokio::sync::watch::channel(());
    init_and_start_real_time_sync(RealTimeSyncParams {
        server_url: url.to_string(),
        api_key: None,
        user_agent: "test".to_string(),
        proxy: None,
        signer: Arc::new(PlainSigner),
        storage: Arc::clone(storage),
        shutdown_receiver,
        event_emitter: Arc::new(EventEmitter::new(true)),
        lnurl_server_client: None,
    })
    .await
    .unwrap();
    shutdown
}

async fn stop(shutdown: tokio::sync::watch::Sender<()>) {
    shutdown.send(()).unwrap();
    shutdown.closed().await;
}

#[tokio::test]
async fn changed_url_is_remembered_after_the_reset() {
    let url = "http://127.0.0.1:9";
    let storage = new_storage();
    set_synced_at_5(&storage).await;

    stop(start(&storage, url).await).await;

    assert_eq!(records_at(&storage, 0).await, 1);
    let remembered = storage
        .get_cached_item(SYNC_SERVER_URL_CACHE_KEY.to_string())
        .await
        .unwrap();
    assert_eq!(remembered.as_deref(), Some(url));

    set_synced_at_5(&storage).await;
    stop(start(&storage, url).await).await;

    assert_eq!(records_at(&storage, 5).await, 1);
}
