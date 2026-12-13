use wasm_bindgen::prelude::*;
use wasm_bindgen_test::*;

use crate::sdk_builder::MysqlStorageConfig;
use crate::token_store::{TokenStoreJs, WasmTokenStore};

// Import the mysql-token-store package
#[wasm_bindgen(module = "js/mysql-token-store")]
extern "C" {
    #[wasm_bindgen(js_name = "createMysqlTokenStore", catch)]
    async fn create_mysql_token_store(
        config: MysqlStorageConfig,
        identity: &[u8],
        logger: Option<&crate::logger::Logger>,
    ) -> Result<TokenStoreJs, JsValue>;
}

// Import test helpers
#[wasm_bindgen(module = "js/mysql-test-helpers.cjs")]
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

/// Helper to create a `WasmTokenStore` instance for testing
async fn create_test_token_store(test_name: &str) -> WasmTokenStore {
    let conn_string_js = create_test_connection_string(test_name)
        .await
        .expect("Failed to create test connection string");
    let conn_string = conn_string_js
        .as_string()
        .expect("Connection string should be a string");

    let config = crate::sdk_builder::default_mysql_storage_config(&conn_string);

    let token_store_js = create_mysql_token_store(config, &TEST_IDENTITY, None)
        .await
        .expect("Failed to create mysql token store instance");
    WasmTokenStore::new(token_store_js)
}

#[wasm_bindgen_test]
async fn test_remove_token_outputs_by_prev_tx_ref() {
    let store = create_test_token_store("pg_token_remove_outputs_prev_tx_ref").await;
    breez_sdk_spark::token_store_tests::test_remove_token_outputs_by_prev_tx_ref(&store).await;
}

#[wasm_bindgen_test]
async fn test_remove_token_outputs_prevents_refresh_re_add() {
    let store = create_test_token_store("pg_token_remove_outputs_prevents_refresh").await;
    breez_sdk_spark::token_store_tests::test_remove_token_outputs_prevents_refresh_re_add(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_update_token_outputs_skips_reserved_output() {
    let store = create_test_token_store("mysql_token_skips_reserved_output").await;
    breez_sdk_spark::token_store_tests::test_update_token_outputs_skips_reserved_output(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_update_token_outputs_skips_spent_output() {
    let store = create_test_token_store("mysql_token_skips_spent_output").await;
    breez_sdk_spark::token_store_tests::test_update_token_outputs_skips_spent_output(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_token_outputs() {
    let store = create_test_token_store("mysql_token_get_outputs").await;
    breez_sdk_spark::token_store_tests::test_get_token_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_select_token_outputs() {
    let store = create_test_token_store("mysql_token_select_outputs").await;
    breez_sdk_spark::token_store_tests::test_select_token_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_by_outpoints() {
    let store = create_test_token_store("mysql_token_reserve_by_outpoints").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_by_outpoints(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs() {
    let store = create_test_token_store("mysql_token_reserve_outputs").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_with_preferred_outputs() {
    let store = create_test_token_store("mysql_token_reserve_preferred").await;
    breez_sdk_spark::token_store_tests::test_reserve_with_preferred_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_with_preferred_outputs_insufficient() {
    let store = create_test_token_store("mysql_token_reserve_preferred_insufficient").await;
    breez_sdk_spark::token_store_tests::test_reserve_with_preferred_outputs_insufficient(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_multi_token_reservation_rolls_back_on_shortfall() {
    let store = create_test_token_store("mysql_token_multi_rolls_back_on_shortfall").await;
    breez_sdk_spark::token_store_tests::test_multi_token_reservation_rolls_back_on_shortfall(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_multi_token_reservation_rolls_back_on_first_token() {
    let store = create_test_token_store("mysql_token_multi_rolls_back_on_first_token").await;
    breez_sdk_spark::token_store_tests::test_multi_token_reservation_rolls_back_on_first_token(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_multi_token_reservation_rolls_back_on_unknown_token() {
    let store = create_test_token_store("mysql_token_multi_rolls_back_on_unknown_token").await;
    breez_sdk_spark::token_store_tests::test_multi_token_reservation_rolls_back_on_unknown_token(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_multi_token_reservation_cancel_restores_every_token() {
    let store = create_test_token_store("mysql_token_multi_cancel_restores_every_token").await;
    breez_sdk_spark::token_store_tests::test_multi_token_reservation_cancel_restores_every_token(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_multi_token_reservation_finalize_spends_every_token() {
    let store = create_test_token_store("mysql_token_multi_finalize_spends_every_token").await;
    breez_sdk_spark::token_store_tests::test_multi_token_reservation_finalize_spends_every_token(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_reserve_by_outpoints_rolls_back_on_missing() {
    let store = create_test_token_store("mysql_token_by_outpoints_rolls_back_on_missing").await;
    breez_sdk_spark::token_store_tests::test_reserve_by_outpoints_rolls_back_on_missing(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_reserve_by_outpoints_spans_tokens() {
    let store = create_test_token_store("mysql_token_by_outpoints_spans_tokens").await;
    breez_sdk_spark::token_store_tests::test_reserve_by_outpoints_spans_tokens(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_tokens_outputs() {
    let store = create_test_token_store("my_tok_set_tokens_outputs").await;
    breez_sdk_spark::token_store_tests::test_set_tokens_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_tokens_outputs_with_update() {
    let store = create_test_token_store("my_tok_set_tokens_outputs_with_update").await;
    breez_sdk_spark::token_store_tests::test_set_tokens_outputs_with_update(&store).await;
}

#[wasm_bindgen_test]
async fn test_insert_token_outputs() {
    let store = create_test_token_store("my_tok_insert_token_outputs").await;
    breez_sdk_spark::token_store_tests::test_insert_token_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_and_cancel() {
    let store = create_test_token_store("my_tok_reserve_token_outputs_and_cancel").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_and_cancel(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_and_finalize() {
    let store = create_test_token_store("my_tok_reserve_token_outputs_and_finalize").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_and_finalize(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_and_set_add_output() {
    let store = create_test_token_store("my_tok_reserve_token_outputs_and_set_add_ou").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_and_set_add_output(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_and_set_remove_reserved_output() {
    let store = create_test_token_store("my_tok_reserve_token_outputs_and_set_remove").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_and_set_remove_reserved_output(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_multiple_parallel_reservations() {
    let store = create_test_token_store("my_tok_multiple_parallel_reservations").await;
    breez_sdk_spark::token_store_tests::test_multiple_parallel_reservations(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_insufficient_outputs() {
    let store = create_test_token_store("my_tok_reserve_insufficient_outputs").await;
    breez_sdk_spark::token_store_tests::test_reserve_insufficient_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_nonexistent_token() {
    let store = create_test_token_store("my_tok_reserve_nonexistent_token").await;
    breez_sdk_spark::token_store_tests::test_reserve_nonexistent_token(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_exact_amount_match() {
    let store = create_test_token_store("my_tok_reserve_exact_amount_match").await;
    breez_sdk_spark::token_store_tests::test_reserve_exact_amount_match(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_multiple_outputs_combination() {
    let store = create_test_token_store("my_tok_reserve_multiple_outputs_combination").await;
    breez_sdk_spark::token_store_tests::test_reserve_multiple_outputs_combination(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_all_available_outputs() {
    let store = create_test_token_store("my_tok_reserve_all_available_outputs").await;
    breez_sdk_spark::token_store_tests::test_reserve_all_available_outputs(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_zero_amount() {
    let store = create_test_token_store("my_tok_reserve_zero_amount").await;
    breez_sdk_spark::token_store_tests::test_reserve_zero_amount(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_nonexistent_reservation() {
    let store = create_test_token_store("my_tok_cancel_nonexistent_reservation").await;
    breez_sdk_spark::token_store_tests::test_cancel_nonexistent_reservation(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_nonexistent_reservation() {
    let store = create_test_token_store("my_tok_finalize_nonexistent_reservation").await;
    breez_sdk_spark::token_store_tests::test_finalize_nonexistent_reservation(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_removes_all_tokens() {
    let store = create_test_token_store("my_tok_set_removes_all_tokens").await;
    breez_sdk_spark::token_store_tests::test_set_removes_all_tokens(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_single_large_output() {
    let store = create_test_token_store("my_tok_reserve_single_large_output").await;
    breez_sdk_spark::token_store_tests::test_reserve_single_large_output(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_token_outputs_none_found() {
    let store = create_test_token_store("my_tok_get_token_outputs_none_found").await;
    breez_sdk_spark::token_store_tests::test_get_token_outputs_none_found(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_reconciles_reservation_with_empty_outputs() {
    let store = create_test_token_store("my_tok_set_reconciles_reservation_with_empt").await;
    breez_sdk_spark::token_store_tests::test_set_reconciles_reservation_with_empty_outputs(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_selection_strategy_smallest_first() {
    let store = create_test_token_store("my_tok_reserve_token_outputs_selection_stra").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_selection_strategy_smallest_first(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_reserve_token_outputs_selection_strategy_largest_first() {
    let store = create_test_token_store("my_tok_reserve_token_outputs_selection_stra").await;
    breez_sdk_spark::token_store_tests::test_reserve_token_outputs_selection_strategy_largest_first(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_reserve_max_output_count_smallest_first() {
    let store = create_test_token_store("my_tok_reserve_max_output_count_smallest_fi").await;
    breez_sdk_spark::token_store_tests::test_reserve_max_output_count_smallest_first(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_max_output_count_largest_first() {
    let store = create_test_token_store("my_tok_reserve_max_output_count_largest_fir").await;
    breez_sdk_spark::token_store_tests::test_reserve_max_output_count_largest_first(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_max_output_count_more_than_available() {
    let store = create_test_token_store("my_tok_reserve_max_output_count_more_than_a").await;
    breez_sdk_spark::token_store_tests::test_reserve_max_output_count_more_than_available(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_reserve_max_output_count_zero_rejected() {
    let store = create_test_token_store("my_tok_reserve_max_output_count_zero_reject").await;
    breez_sdk_spark::token_store_tests::test_reserve_max_output_count_zero_rejected(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_for_payment_affects_balance() {
    let store = create_test_token_store("my_tok_reserve_for_payment_affects_balance").await;
    breez_sdk_spark::token_store_tests::test_reserve_for_payment_affects_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_token_balances_includes_zero_spendable() {
    let store = create_test_token_store("my_tok_get_token_balances_includes_zero_spe").await;
    breez_sdk_spark::token_store_tests::test_get_token_balances_includes_zero_spendable(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_reserve_for_swap_does_not_affect_balance() {
    let store = create_test_token_store("my_tok_reserve_for_swap_does_not_affect_bal").await;
    breez_sdk_spark::token_store_tests::test_reserve_for_swap_does_not_affect_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_mixed_reservation_purposes_balance() {
    let store = create_test_token_store("my_tok_mixed_reservation_purposes_balance").await;
    breez_sdk_spark::token_store_tests::test_mixed_reservation_purposes_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_tokens_outputs_skipped_during_active_swap() {
    let store = create_test_token_store("my_tok_set_tokens_outputs_skipped_during_ac").await;
    breez_sdk_spark::token_store_tests::test_set_tokens_outputs_skipped_during_active_swap(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_set_tokens_outputs_skipped_after_swap_completes_during_refresh() {
    let store = create_test_token_store("my_tok_set_tokens_outputs_skipped_after_swa").await;
    breez_sdk_spark::token_store_tests::test_set_tokens_outputs_skipped_after_swap_completes_during_refresh(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_insert_outputs_preserved_by_set_tokens_outputs() {
    let store = create_test_token_store("my_tok_insert_outputs_preserved_by_set_toke").await;
    breez_sdk_spark::token_store_tests::test_insert_outputs_preserved_by_set_tokens_outputs(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_spent_outputs_not_restored_by_set_tokens_outputs() {
    let store = create_test_token_store("my_tok_spent_outputs_not_restored_by_set_to").await;
    breez_sdk_spark::token_store_tests::test_spent_outputs_not_restored_by_set_tokens_outputs(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_finalize_swap_marks_spent_and_tracks_completion() {
    let store = create_test_token_store("my_tok_finalize_swap_marks_spent_and_tracks").await;
    breez_sdk_spark::token_store_tests::test_finalize_swap_marks_spent_and_tracks_completion(
        &store,
    )
    .await;
}
