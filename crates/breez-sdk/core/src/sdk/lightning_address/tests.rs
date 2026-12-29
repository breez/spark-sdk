use std::{path::PathBuf, sync::Arc};

use crate::{LightningAddressInfo, LnurlInfo, Storage, persist::sqlite::SqliteStorage};

use crate::persist::ObjectCacheRepository;

use super::clear_address_on_other_domain;

fn create_temp_dir(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("breez-test-{}-{}", name, uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn create_temp_storage(name: &str) -> (Arc<SqliteStorage>, PathBuf) {
    let dir = create_temp_dir(name);
    let storage = SqliteStorage::new(&dir).expect("Failed to create storage");
    (Arc::new(storage), dir)
}

fn sample_address_info() -> LightningAddressInfo {
    LightningAddressInfo {
        lightning_address: "test@example.com".to_string(),
        username: "test".to_string(),
        description: "Test address".to_string(),
        lnurl: LnurlInfo::new("https://example.com/.well-known/lnurlp/test".to_string()),
    }
}

#[tokio::test]
async fn test_fetch_returns_none_when_never_recovered() {
    let (storage, _dir) = create_temp_storage("never_recovered");
    let cache = ObjectCacheRepository::new(storage as Arc<_>);

    // Key absent -> None (never recovered)
    let result = cache.fetch_lightning_address().await.unwrap();
    assert!(result.is_none());
}

#[tokio::test]
async fn test_fetch_returns_some_none_after_delete() {
    let (storage, _dir) = create_temp_storage("after_delete");
    let cache = ObjectCacheRepository::new(storage as Arc<_>);

    // Save an address, then delete it
    cache
        .save_lightning_address(&sample_address_info(), false)
        .await
        .unwrap();
    cache.delete_lightning_address(false).await.unwrap();

    // Key present, value null -> Some(None) (recovered, no address)
    let result = cache.fetch_lightning_address().await.unwrap();
    assert!(
        matches!(result, Some(None)),
        "Expected Some(None) after delete"
    );
}

#[tokio::test]
async fn test_fetch_returns_some_some_after_save() {
    let (storage, _dir) = create_temp_storage("after_save");
    let cache = ObjectCacheRepository::new(storage as Arc<_>);

    cache
        .save_lightning_address(&sample_address_info(), false)
        .await
        .unwrap();

    // Key present, value non-null -> Some(Some(info))
    let result = cache.fetch_lightning_address().await.unwrap();
    let info = result
        .flatten()
        .expect("Expected Some(Some(info)) after save");
    assert_eq!(info.lightning_address, "test@example.com");
}

#[tokio::test]
async fn an_address_on_another_domain_is_cleared() {
    let (storage, _dir) = create_temp_storage("other_domain");
    let storage: Arc<dyn Storage> = storage;
    let cache = ObjectCacheRepository::new(Arc::clone(&storage));
    cache
        .save_lightning_address(&sample_address_info(), true)
        .await
        .unwrap();

    clear_address_on_other_domain(&storage, "https://other.example.com")
        .await
        .unwrap();

    assert!(cache.fetch_lightning_address().await.unwrap().is_none());
}

#[tokio::test]
async fn an_address_on_the_configured_domain_stays() {
    let (storage, _dir) = create_temp_storage("configured_domain");
    let storage: Arc<dyn Storage> = storage;
    let cache = ObjectCacheRepository::new(Arc::clone(&storage));
    let address = LightningAddressInfo {
        lightning_address: "test@127.0.0.1:8080".to_string(),
        ..sample_address_info()
    };
    cache.save_lightning_address(&address, true).await.unwrap();

    clear_address_on_other_domain(&storage, "http://127.0.0.1:8080/")
        .await
        .unwrap();

    assert_eq!(
        cache.fetch_lightning_address().await.unwrap(),
        Some(Some(address))
    );
}

/// A cached record that the wallet has no address names no domain to
/// compare.
#[tokio::test]
async fn a_record_of_no_address_stays() {
    let (storage, _dir) = create_temp_storage("no_address");
    let storage: Arc<dyn Storage> = storage;
    let cache = ObjectCacheRepository::new(Arc::clone(&storage));
    cache.delete_lightning_address(true).await.unwrap();

    clear_address_on_other_domain(&storage, "https://other.example.com")
        .await
        .unwrap();

    assert!(matches!(
        cache.fetch_lightning_address().await.unwrap(),
        Some(None)
    ));
}
