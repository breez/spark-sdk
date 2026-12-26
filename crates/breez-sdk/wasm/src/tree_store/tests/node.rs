use wasm_bindgen::prelude::*;
use wasm_bindgen_test::*;

use crate::tree_store::{TreeStoreJs, WasmTreeStore};

// Import the node-tree-store package (better-sqlite3).
#[wasm_bindgen(module = "js/node-tree-store")]
extern "C" {
    #[wasm_bindgen(js_name = "createNodeTreeStore", catch)]
    async fn create_node_tree_store(
        db_path: &str,
        logger: Option<&crate::logger::Logger>,
        run_migration: bool,
    ) -> Result<TreeStoreJs, JsValue>;

    #[wasm_bindgen(js_name = "createDefaultTreeStore", catch)]
    async fn create_default_tree_store(
        data_dir: &str,
        logger: Option<&crate::logger::Logger>,
    ) -> Result<TreeStoreJs, JsValue>;
}

/// Each test gets a fresh in-memory `SQLite` database, so no path or cleanup is
/// needed and tests are fully isolated.
async fn create_test_tree_store() -> WasmTreeStore {
    let tree_store_js = create_node_tree_store(":memory:", None, true)
        .await
        .expect("Failed to create node tree store instance");
    WasmTreeStore::new(tree_store_js)
}

/// A file-backed store in a cleared directory: a second store cannot open
/// another store's `:memory:` database.
async fn create_test_tree_store_in_dir(name: &str) -> WasmTreeStore {
    let data_dir = format!("/tmp/breez-sdk-node-tree-store-{name}");
    js_sys::eval(&format!(
        "require('fs').rmSync('{data_dir}', {{ recursive: true, force: true }})"
    ))
    .expect("Failed to clear the test data directory");
    reopen_test_tree_store(name).await
}

/// Opens another store on the same file without clearing it, as a later run does.
async fn reopen_test_tree_store(name: &str) -> WasmTreeStore {
    let data_dir = format!("/tmp/breez-sdk-node-tree-store-{name}");
    let tree_store_js = create_default_tree_store(&data_dir, None)
        .await
        .expect("Failed to open default tree store");
    WasmTreeStore::new(tree_store_js)
}

/// The WASM bridge hands both stores the wallet's data *directory*, so this
/// factory has to resolve the file itself. Passing the directory straight to
/// `SQLite` fails with "unable to open database file".
#[wasm_bindgen_test]
async fn test_default_tree_store_takes_a_directory() {
    let data_dir = "/tmp/breez-sdk-node-tree-store-default-dir-test";
    js_sys::eval(&format!(
        "require('fs').rmSync('{data_dir}', {{ recursive: true, force: true }})"
    ))
    .expect("Failed to clear the test data directory");

    let tree_store_js = create_default_tree_store(data_dir, None)
        .await
        .expect("Failed to create default tree store from a data directory");

    // Lands in the main storage's file: the two share one database.
    let stat = js_sys::eval(&format!(
        "require('fs').existsSync('{data_dir}/storage.sql')"
    ))
    .expect("Failed to stat the database file");
    assert!(
        stat.as_bool().unwrap_or_default(),
        "default tree store did not open the wallet's storage.sql"
    );

    let store = WasmTreeStore::new(tree_store_js);
    breez_sdk_spark::tree_store_tests::test_add_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_add_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_clears_spent_status() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_clears_spent_status(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_duplicate_ids() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_duplicate_ids(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_empty_slice() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_empty_slice(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_clears_missing_from_operators() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_clears_missing_from_operators(&store).await;
}

#[wasm_bindgen_test]
async fn test_missing_from_operators_leaves_are_not_selectable() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_missing_from_operators_leaves_are_not_selectable(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_missing_from_operators_leaf_not_available() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_missing_from_operators_leaf_not_available(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_not_deleted_by_set_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_not_deleted_by_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_ancestor_not_returned_as_leaf() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_ancestor_not_returned_as_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_balance_change_notification() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_balance_change_notification(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_drops_all_when_keep_empty() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_drops_all_when_keep_empty(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_drops_unkept_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_drops_unkept_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_nonexistent() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_nonexistent(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_nonexistent_keeps_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_nonexistent_keeps_leaves(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_change_leaves_from_swap_protected() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_change_leaves_from_swap_protected(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_reservation() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_finalize_reservation(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_reservation_nonexistent() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_finalize_reservation_nonexistent(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_with_new_leaves_protected() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_finalize_with_new_leaves_protected(&store).await;
}

#[wasm_bindgen_test]
async fn test_full_payment_cycle() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_full_payment_cycle(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_exit_chains() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_get_exit_chains(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_exit_chain_missing_ancestor() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_get_exit_chain_missing_ancestor(&store).await;
}

#[wasm_bindgen_test]
async fn test_incomplete_pedigree_still_spendable() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_incomplete_pedigree_still_spendable(&store).await;
}

#[wasm_bindgen_test]
async fn test_exit_chain_after_swap_update() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_exit_chain_after_swap_update(&store).await;
}

#[wasm_bindgen_test]
async fn test_exit_chain_after_cancel_reparent() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_exit_chain_after_cancel_reparent(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_leaves_missing_operators_filters_spent() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_get_leaves_missing_operators_filters_spent(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_get_leaves_not_available() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_get_leaves_not_available(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_leaves_with_status() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_get_leaves_with_status(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_verified_leaf_keys() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_get_verified_leaf_keys(&store).await;
}

#[wasm_bindgen_test]
async fn test_leaf_reparented_by_renewal() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_leaf_reparented_by_renewal(&store).await;
}

#[wasm_bindgen_test]
async fn test_missing_operators_replaced_on_set_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_missing_operators_replaced_on_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_multiple_reservations() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_multiple_reservations(&store).await;
}

#[wasm_bindgen_test]
async fn test_new() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_new(&store).await;
}

#[wasm_bindgen_test]
async fn test_node_update_in_place() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_node_update_in_place(&store).await;
}

#[wasm_bindgen_test]
async fn test_non_reservable_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_non_reservable_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_notification_after_swap_with_exact_amount() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_notification_after_swap_with_exact_amount(&store).await;
}

#[wasm_bindgen_test]
async fn test_notification_on_pending_balance_change() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_notification_on_pending_balance_change(&store).await;
}

#[wasm_bindgen_test]
async fn test_old_leaves_deleted_by_set_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_old_leaves_deleted_by_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_payment_reservation_does_not_block_set_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_payment_reservation_does_not_block_set_leaves(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_payment_reservation_excluded_from_balance() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_payment_reservation_excluded_from_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_pending_cleared_on_cancel() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_pending_cleared_on_cancel(&store).await;
}

#[wasm_bindgen_test]
async fn test_pending_cleared_on_finalize() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_pending_cleared_on_finalize(&store).await;
}

#[wasm_bindgen_test]
async fn test_reservation_ids_are_unique() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reservation_ids_are_unique(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_by_ids() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_by_ids(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_by_ids_not_available() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_by_ids_not_available(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_by_ids_preserves_order() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_by_ids_preserves_order(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_empty() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_empty(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_skips_non_available_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_skips_non_available_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_with_none_target_reserves_all() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reserve_with_none_target_reserves_all(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_preserves_reservations_for_in_flight_swaps() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_preserves_reservations_for_in_flight_swaps(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_proceeds_after_swap_when_refresh_starts_later() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_proceeds_after_swap_when_refresh_starts_later(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_replaces_fully() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_replaces_fully(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_skipped_after_swap_completes_during_refresh() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_skipped_after_swap_completes_during_refresh(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_skipped_during_active_swap() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_skipped_during_active_swap(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_with_reservations() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_with_reservations(&store).await;
}

#[wasm_bindgen_test]
async fn test_shared_ancestor_survives_leaf_deletion() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_shared_ancestor_survives_leaf_deletion(&store).await;
}

#[wasm_bindgen_test]
async fn test_spent_ids_cleaned_up_when_no_longer_in_refresh() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_spent_ids_cleaned_up_when_no_longer_in_refresh(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_spent_marker_lasts_five_minutes() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_spent_marker_lasts_five_minutes(&store).await;
}

#[wasm_bindgen_test]
async fn test_spent_leaves_not_restored_by_set_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_spent_leaves_not_restored_by_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_skips_chains_of_spent_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_skips_chains_of_spent_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_store_ancestors_backfills_chain() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_store_ancestors_backfills_chain(&store).await;
}

#[wasm_bindgen_test]
async fn test_stored_chain_survives_refresh_and_dies_with_its_leaf() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_stored_chain_survives_refresh_and_dies_with_its_leaf(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_store_ancestors_does_not_revive_spent_leaf() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_store_ancestors_does_not_revive_spent_leaf(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_store_ancestors_for_absent_leaf() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_store_ancestors_for_absent_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_swap_reservation_included_in_balance() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_swap_reservation_included_in_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_fail_immediately_when_insufficient() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_fail_immediately_when_insufficient(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_insufficient_funds() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_insufficient_funds(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_min_amount_exact_denominations_above_individual() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_min_amount_exact_denominations_above_individual(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_min_amount_with_leaves_above_individual_target() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_min_amount_with_leaves_above_individual_target(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_success() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_success(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_wait_for_pending() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_wait_for_pending(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_select_leaves() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_try_select_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_unshared_ancestor_deleted_with_leaf() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_unshared_ancestor_deleted_with_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_empty_pedigree_keeps_stored_chain() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_empty_pedigree_keeps_stored_chain(&store).await;
}

#[wasm_bindgen_test]
async fn test_stored_chain_replaces_previous() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_stored_chain_replaces_previous(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_basic() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_basic(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_clears_pending() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_clears_pending(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_nonexistent() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_nonexistent(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_preserves_purpose() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_preserves_purpose(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_new_leaf_stays_reserved() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_finalize_new_leaf_stays_reserved(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_change_stays_reserved() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_change_stays_reserved(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_takes_leaf_from_pool() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_takes_leaf_from_pool(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_takes_leaf_from_reservation() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_takes_leaf_from_reservation(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_cancel_keeps_leaf_another_reservation_holds() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_cancel_keeps_leaf_another_reservation_holds(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_upsert_and_get_leaf() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_upsert_and_get_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_leaves_missing_exit_chains() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_leaves_missing_exit_chains(&store).await;
}

#[wasm_bindgen_test]
async fn test_stored_chain_survives_refresh() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_stored_chain_survives_refresh(&store).await;
}

#[wasm_bindgen_test]
async fn test_reparented_leaf_needs_its_chain_again() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_reparented_leaf_needs_its_chain_again(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_across_chunk_boundary() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_across_chunk_boundary(&store).await;
}

#[wasm_bindgen_test]
async fn test_model_traces() {
    let store = create_test_tree_store().await;
    breez_sdk_spark::tree_store_tests::test_model_traces(&store).await;
}

#[wasm_bindgen_test]
async fn test_leftover_swap_is_released_by_the_first_refresh() {
    let dir = "leftover-swap-released";
    let first = create_test_tree_store_in_dir(dir).await;
    breez_sdk_spark::tree_store_tests::leftover_swap::test_leftover_swap_is_released_by_the_first_refresh(
        &first,
        async || reopen_test_tree_store(dir).await,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_leftover_swap_waits_for_a_refresh_that_runs() {
    let dir = "leftover-swap-waits";
    let first = create_test_tree_store_in_dir(dir).await;
    breez_sdk_spark::tree_store_tests::leftover_swap::test_leftover_swap_waits_for_a_refresh_that_runs(
        &first,
        async || reopen_test_tree_store(dir).await,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_leftover_swap_leaf_added_again_is_spendable() {
    let dir = "leftover-swap-readded";
    let first = create_test_tree_store_in_dir(dir).await;
    breez_sdk_spark::tree_store_tests::leftover_swap::test_leftover_swap_leaf_added_again_is_spendable(
        &first,
        async || reopen_test_tree_store(dir).await,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_swap_started_after_open_is_not_a_leftover() {
    let dir = "swap-after-open-holds";
    let first = create_test_tree_store_in_dir(dir).await;
    let second = reopen_test_tree_store(dir).await;
    breez_sdk_spark::tree_store_tests::leftover_swap::test_swap_started_after_open_is_not_a_leftover(
        &first, &second,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_leftover_payment_reservation_stays_reserved() {
    let dir = "leftover-payment-stays";
    let first = create_test_tree_store_in_dir(dir).await;
    breez_sdk_spark::tree_store_tests::leftover_swap::test_leftover_payment_reservation_stays_reserved(
        &first,
        async || reopen_test_tree_store(dir).await,
    )
    .await;
}
