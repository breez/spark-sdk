use super::*;
use crate::persist::sqlite::SqliteStorage;

fn cache(name: &str) -> (ObjectCacheRepository, std::path::PathBuf) {
    let mut dir = std::env::temp_dir();
    dir.push(format!("breez-test-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let storage = SqliteStorage::new(&dir).expect("Failed to create storage");
    (
        ObjectCacheRepository::new(Arc::new(storage) as Arc<dyn Storage>),
        dir,
    )
}

fn entry(transfer_id: &str, invoice: &str) -> PendingLightningSend {
    PendingLightningSend {
        transfer_id: transfer_id.to_string(),
        invoice: invoice.to_string(),
        amount_sats: Some(1_000),
        displayed_amount: 1_000,
    }
}

#[tokio::test]
async fn no_records_before_any_send() {
    let (cache, _dir) = cache("no_records");
    assert!(
        cache
            .fetch_pending_lightning_sends()
            .await
            .unwrap()
            .is_empty()
    );
}

/// The failure path leaves the record in place: this is what lets a send that
/// never reached the SSP be resumed after a restart.
#[tokio::test]
async fn a_recorded_send_survives_until_forgotten() {
    let (cache, _dir) = cache("survives");
    record_pending(&cache, &entry("a", "lnbc-a")).await;

    let pending = cache.fetch_pending_lightning_sends().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].invoice, "lnbc-a");

    forget_pending(&cache, "a").await;
    assert!(
        cache
            .fetch_pending_lightning_sends()
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn concurrent_sends_are_recorded_independently() {
    let (cache, _dir) = cache("independent");
    record_pending(&cache, &entry("a", "lnbc-a")).await;
    record_pending(&cache, &entry("b", "lnbc-b")).await;

    forget_pending(&cache, "a").await;

    let pending = cache.fetch_pending_lightning_sends().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].transfer_id, "b");
}

/// A retry reusing the caller's idempotency key sends under the same transfer
/// id. A duplicated record would be resumed twice.
#[tokio::test]
async fn re_recording_one_transfer_id_replaces_it() {
    let (cache, _dir) = cache("replaces");
    record_pending(&cache, &entry("a", "lnbc-first")).await;
    record_pending(&cache, &entry("a", "lnbc-second")).await;

    let pending = cache.fetch_pending_lightning_sends().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].invoice, "lnbc-second");
}

#[tokio::test]
async fn forgetting_an_unknown_send_leaves_the_rest() {
    let (cache, _dir) = cache("unknown");
    record_pending(&cache, &entry("a", "lnbc-a")).await;
    forget_pending(&cache, "does-not-exist").await;
    assert_eq!(
        cache.fetch_pending_lightning_sends().await.unwrap().len(),
        1
    );
}
