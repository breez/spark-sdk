use wasm_bindgen::prelude::*;
use wasm_bindgen_test::*;

use crate::persist::{Storage, WasmStorage};

use crate::sdk_builder::PostgresStorageConfig;

// Import the postgres-storage package
#[wasm_bindgen(module = "js/postgres-storage")]
extern "C" {
    #[wasm_bindgen(js_name = "createPostgresStorage", catch)]
    async fn create_postgres_storage(
        config: PostgresStorageConfig,
        identity: &[u8],
        logger: Option<&crate::logger::Logger>,
    ) -> Result<Storage, JsValue>;
}

#[wasm_bindgen(module = "js/postgres-session-store")]
extern "C" {
    #[wasm_bindgen(js_name = "createPostgresSessionStore", catch)]
    async fn create_postgres_session_store(
        pool_config: &JsValue,
        identity: &[u8],
        logger: Option<&crate::logger::Logger>,
    ) -> Result<crate::models::session_store::SessionStore, JsValue>;
}

// Import test helpers
#[wasm_bindgen(module = "js/postgres-test-helpers.cjs")]
extern "C" {
    #[wasm_bindgen(js_name = "createTestConnectionString", catch)]
    async fn create_test_connection_string(test_name: &str) -> Result<JsValue, JsValue>;
}

/// Fixed 33-byte test identity. Each test gets its own isolated DB via
/// `createTestConnectionString`, so a single shared identity is fine.
const TEST_IDENTITY: [u8; 33] = [
    0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x20,
];

/// Helper to create a `WasmStorage` instance for testing using postgres-storage
async fn create_test_storage(test_name: &str) -> WasmStorage {
    let conn_string_js = create_test_connection_string(test_name)
        .await
        .expect("Failed to create test connection string");
    let conn_string = conn_string_js
        .as_string()
        .expect("Connection string should be a string");

    let config = crate::sdk_builder::default_postgres_storage_config(&conn_string);

    let storage = create_postgres_storage(config, &TEST_IDENTITY, None)
        .await
        .expect("Failed to create postgres storage instance");
    WasmStorage { storage }
}

#[wasm_bindgen_test]
async fn test_storage() {
    let storage = create_test_storage("pg_storage").await;
    Box::pin(breez_sdk_spark::storage_tests::test_storage(Box::new(
        storage,
    )))
    .await;
}

#[wasm_bindgen_test]
async fn test_watched_deposit_addresses() {
    let storage = create_test_storage("pg_watched_deposit_addresses").await;
    breez_sdk_spark::storage_tests::test_watched_deposit_addresses(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_leaf_recoveries() {
    let storage = create_test_storage("pg_leaf_recoveries").await;
    breez_sdk_spark::storage_tests::test_leaf_recoveries(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_unclaimed_deposits_crud() {
    let storage = create_test_storage("pg_unclaimed_deposits_crud").await;
    breez_sdk_spark::storage_tests::test_unclaimed_deposits_crud(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_deposit_refunds() {
    let storage = create_test_storage("pg_deposit_refunds").await;
    breez_sdk_spark::storage_tests::test_deposit_refunds(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_instant_claim_status() {
    let storage = create_test_storage("pg_instant_claim_status").await;
    breez_sdk_spark::storage_tests::test_instant_claim_status(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_deposit_max_claim_fee() {
    let storage = create_test_storage("pg_instant_claim_status").await;
    breez_sdk_spark::storage_tests::test_deposit_max_claim_fee(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_payment_type_filtering() {
    let storage = create_test_storage("pg_payment_type_filtering").await;
    breez_sdk_spark::storage_tests::test_payment_type_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_payment_status_filtering() {
    let storage = create_test_storage("pg_payment_status_filtering").await;
    breez_sdk_spark::storage_tests::test_payment_status_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_asset_filtering() {
    let storage = create_test_storage("pg_asset_filtering").await;
    breez_sdk_spark::storage_tests::test_asset_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_timestamp_filtering() {
    let storage = create_test_storage("pg_timestamp_filtering").await;
    breez_sdk_spark::storage_tests::test_timestamp_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_combined_filters() {
    let storage = create_test_storage("pg_combined_filters").await;
    breez_sdk_spark::storage_tests::test_combined_filters(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_sort_order() {
    let storage = create_test_storage("pg_sort_order").await;
    breez_sdk_spark::storage_tests::test_sort_order(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_paged_payments_with_tied_timestamps() {
    let storage = create_test_storage("pg_paged_tied_timestamps").await;
    breez_sdk_spark::storage_tests::test_paged_payments_with_tied_timestamps(Box::new(storage))
        .await;
}

#[wasm_bindgen_test]
async fn test_filtered_payments_offset() {
    let storage = create_test_storage("pg_filtered_payments_offset").await;
    breez_sdk_spark::storage_tests::test_filtered_payments_offset(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_payment_metadata() {
    let storage = create_test_storage("pg_payment_metadata").await;
    breez_sdk_spark::storage_tests::test_payment_metadata(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_payment_metadata_merge() {
    let storage = create_test_storage("pg_payment_metadata_merge").await;
    breez_sdk_spark::storage_tests::test_payment_metadata_merge(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_payment_details_update_persistence() {
    let storage = create_test_storage("pg_payment_details_update").await;
    breez_sdk_spark::storage_tests::test_payment_details_update_persistence(Box::new(storage))
        .await;
}

#[wasm_bindgen_test]
async fn test_withdraw_details() {
    let storage = create_test_storage("pg_withdraw_details").await;
    breez_sdk_spark::storage_tests::test_withdraw_details(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_payment_terminal_status_is_not_replaced() {
    let storage = create_test_storage("pg_payment_terminal_guard").await;
    breez_sdk_spark::storage_tests::test_payment_terminal_status_is_not_replaced(Box::new(storage))
        .await;
}

#[wasm_bindgen_test]
async fn test_spark_htlc_status_filtering() {
    let storage = create_test_storage("pg_spark_htlc_status_filtering").await;
    breez_sdk_spark::storage_tests::test_spark_htlc_status_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_lightning_htlc_details_and_status_filtering() {
    let storage = create_test_storage("pg_lightning_htlc_details").await;
    breez_sdk_spark::storage_tests::test_lightning_htlc_details_and_status_filtering(Box::new(
        storage,
    ))
    .await;
}

#[wasm_bindgen_test]
async fn test_conversion_filtering() {
    let storage = create_test_storage("pg_conversion_refund_needed_filtering").await;
    breez_sdk_spark::storage_tests::test_conversion_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_token_transaction_type_filtering() {
    let storage = create_test_storage("pg_token_tx_type_filtering").await;
    breez_sdk_spark::storage_tests::test_token_transaction_type_filtering(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_contacts_crud() {
    let storage = create_test_storage("pg_contacts_crud").await;
    breez_sdk_spark::storage_tests::test_contacts_crud(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_paged_contacts_with_tied_names() {
    let storage = create_test_storage("pg_paged_contacts_tied_names").await;
    breez_sdk_spark::storage_tests::test_paged_contacts_with_tied_names(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_cross_chain_swaps_crud() {
    let storage = create_test_storage("pg_cross_chain_swaps_crud").await;
    breez_sdk_spark::storage_tests::test_cross_chain_swaps_crud(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_conversion_status_persistence() {
    let storage = create_test_storage("pg_conversion_status_persistence").await;
    breez_sdk_spark::storage_tests::test_conversion_status_persistence(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_insert_boltz_conversion_info() {
    let storage = create_test_storage("pg_insert_boltz_conversion_info").await;
    breez_sdk_spark::storage_tests::test_insert_boltz_conversion_info(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_update_boltz_status_to_completed() {
    let storage = create_test_storage("pg_update_boltz_status_to_completed").await;
    breez_sdk_spark::storage_tests::test_update_boltz_status_to_completed(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_sync_storage() {
    let storage = create_test_storage("pg_sync_storage").await;
    breez_sdk_spark::storage_tests::test_sync_storage(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_sync_cursor() {
    let storage = create_test_storage("pg_sync_cursor").await;
    breez_sdk_spark::storage_tests::test_sync_cursor(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_sync_reset() {
    let storage = create_test_storage("pg_sync_reset").await;
    breez_sdk_spark::storage_tests::test_sync_reset(Box::new(storage)).await;
}

#[wasm_bindgen_test]
async fn test_sync_get_records() {
    let storage = create_test_storage("pg_sync_get_records").await;
    breez_sdk_spark::storage_tests::test_sync_get_records(Box::new(storage)).await;
}

async fn create_test_session_store(test_name: &str) -> breez_sdk_spark::SessionStoreAdapter {
    let conn_string = create_test_connection_string(test_name)
        .await
        .expect("Failed to create test connection string");
    let pool_config = js_sys::Object::new();
    js_sys::Reflect::set(
        &pool_config,
        &JsValue::from_str("connectionString"),
        &conn_string,
    )
    .expect("Failed to build pool config");
    let session_store = create_postgres_session_store(&pool_config, &TEST_IDENTITY, None)
        .await
        .expect("Failed to create postgres session store");
    breez_sdk_spark::SessionStoreAdapter::new(std::sync::Arc::new(
        crate::models::session_store::WasmSessionStore { session_store },
    ))
}

#[wasm_bindgen_test]
async fn test_session_refresh_token_round_trip() {
    let store = create_test_session_store("pg_session_refresh_round_trip").await;
    spark_wallet::session_store_tests::test_refresh_token_round_trip(&store).await;
}

#[wasm_bindgen_test]
async fn test_session_overwrite_clears_refresh_token() {
    let store = create_test_session_store("pg_session_overwrite_refresh").await;
    spark_wallet::session_store_tests::test_overwrite_clears_refresh_token(&store).await;
}

#[wasm_bindgen_test]
async fn test_session_get_session_not_found() {
    let store = create_test_session_store("pg_session_get_session_not_found").await;
    spark_wallet::session_store_tests::test_get_session_not_found(&store).await;
}

#[wasm_bindgen_test]
async fn test_session_set_and_get() {
    let store = create_test_session_store("pg_session_set_and_get").await;
    spark_wallet::session_store_tests::test_set_and_get(&store).await;
}

#[wasm_bindgen_test]
async fn test_session_overwrite_session() {
    let store = create_test_session_store("pg_session_overwrite_session").await;
    spark_wallet::session_store_tests::test_overwrite_session(&store).await;
}

#[wasm_bindgen_test]
async fn test_session_sessions_are_isolated_by_key() {
    let store = create_test_session_store("pg_session_sessions_are_isolated_by_key").await;
    spark_wallet::session_store_tests::test_sessions_are_isolated_by_key(&store).await;
}

#[wasm_bindgen_test]
async fn test_session_get_after_unrelated_set() {
    let store = create_test_session_store("pg_session_get_after_unrelated_set").await;
    spark_wallet::session_store_tests::test_get_after_unrelated_set(&store).await;
}
