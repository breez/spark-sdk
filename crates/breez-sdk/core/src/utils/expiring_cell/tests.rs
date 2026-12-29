use std::time::Duration;

use platform_utils::tokio;

use super::ExpiringCell;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[macros::async_test_all]
async fn test_expiring_cell_set_get() {
    let cell: ExpiringCell<String> = ExpiringCell::new();
    let value = "test_value".to_string();

    cell.set(value.clone(), 1000).await;

    let cached_value = cell.get().await;
    assert_eq!(cached_value, Some(value));
}

#[macros::async_test_all]
async fn test_expiring_cell_expiration() {
    let cell: ExpiringCell<String> = ExpiringCell::new();
    let value = "test_value".to_string();

    cell.set(value, 10).await;

    tokio::time::sleep(Duration::from_millis(20)).await;

    let cached_value = cell.get().await;
    assert_eq!(cached_value, None);
}

#[macros::async_test_all]
async fn test_expiring_cell_empty() {
    let cell: ExpiringCell<String> = ExpiringCell::new();

    let cached_value = cell.get().await;
    assert_eq!(cached_value, None);
}

#[macros::async_test_all]
async fn test_expiring_cell_update() {
    let cell: ExpiringCell<String> = ExpiringCell::new();

    cell.set("value1".to_string(), 1000).await;
    cell.set("value2".to_string(), 1000).await;

    let cached_value = cell.get().await;
    assert_eq!(cached_value, Some("value2".to_string()));
}
