use std::time::Duration;

use platform_utils::tokio;

use super::CacheStore;

#[macros::async_test_all]
async fn test_cache_store_set_get() {
    let cache_store = CacheStore::default();
    let key = "test_key";
    let value = "test_value";

    // Set the value in the cache
    cache_store.set(key, &value, 1000).await.unwrap();

    // Get the value from the cache
    let cached_value: Option<String> = cache_store.get(key).await.unwrap();
    assert_eq!(cached_value, Some(value.to_string()));
}

#[macros::async_test_all]
async fn test_cache_store_expiration() {
    let cache_store = CacheStore::default();
    let key = "test_key_expire";
    let value = "test_value_expire";
    // Set the value in the cache with a short TTL
    cache_store.set(key, &value, 10).await.unwrap();
    // Wait for the TTL to expire
    tokio::time::sleep(Duration::from_millis(20)).await;
    // Try to get the value from the cache
    let cached_value: Option<String> = cache_store.get(key).await.unwrap();
    assert_eq!(cached_value, None);
}

#[macros::async_test_all]
async fn test_cache_store_nonexistent_key() {
    let cache_store = CacheStore::default();
    let key = "nonexistent_key";
    // Try to get a value for a nonexistent key
    let cached_value: Option<String> = cache_store.get(key).await.unwrap();
    assert_eq!(cached_value, None);
}

#[macros::async_test_all]
async fn test_cache_store_update() {
    let cache_store = CacheStore::default();
    let key = "update_key";
    let value1 = "value1";
    let value2 = "value2";
    // Set the first value in the cache
    cache_store.set(key, &value1, 1000).await.unwrap();
    // Update the value in the cache
    cache_store.set(key, &value2, 1000).await.unwrap();
    // Get the updated value from the cache
    let cached_value: Option<String> = cache_store.get(key).await.unwrap();
    assert_eq!(cached_value, Some(value2.to_string()));
}
