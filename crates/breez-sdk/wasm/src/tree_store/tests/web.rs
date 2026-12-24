use std::time::Duration;

use breez_sdk_spark::tree_store_tests::{create_test_tree_node, reserve_leaves};
use spark_wallet::{ReservationPurpose, StoreInstant, TargetAmounts, TreeNode, TreeStore};
use wasm_bindgen::prelude::*;
use wasm_bindgen_test::*;

use crate::tree_store::{TreeStoreJs, WasmTreeStore};

wasm_bindgen_test_configure!(run_in_browser);

// Import the web-tree-store package (IndexedDB).
#[wasm_bindgen(module = "/js/web-tree-store/index.js")]
extern "C" {
    #[wasm_bindgen(js_name = "createWebTreeStore", catch)]
    async fn create_web_tree_store(
        db_name: &str,
        logger: Option<&crate::logger::Logger>,
    ) -> Result<TreeStoreJs, JsValue>;

    #[wasm_bindgen(js_name = "deleteWebTreeStore", catch)]
    async fn delete_web_tree_store(db_name: &str) -> Result<(), JsValue>;
}

/// Each test uses its own IndexedDB database, deleted first so re-runs start
/// clean (IndexedDB persists across the test page's lifetime).
async fn create_test_tree_store(db_name: &str) -> WasmTreeStore {
    let _ = delete_web_tree_store(db_name).await;
    let tree_store_js = create_web_tree_store(db_name, None)
        .await
        .expect("Failed to create web tree store instance");
    WasmTreeStore::new(tree_store_js)
}

/// Opens another store on a database without deleting it first, as a later page
/// load does.
async fn reopen_test_tree_store(db_name: &str) -> WasmTreeStore {
    let tree_store_js = create_web_tree_store(db_name, None)
        .await
        .expect("Failed to reopen web tree store instance");
    WasmTreeStore::new(tree_store_js)
}

/// A refresh start later than every leaf stored so far.
async fn refresh_start(store: &WasmTreeStore) -> StoreInstant {
    platform_utils::tokio::time::sleep(Duration::from_millis(10)).await;
    store.now().await.unwrap()
}

fn ids(leaves: &[TreeNode]) -> Vec<String> {
    let mut ids: Vec<String> = leaves.iter().map(|leaf| leaf.id.to_string()).collect();
    ids.sort();
    ids
}

#[wasm_bindgen_test]
async fn test_add_leaves() {
    let store = create_test_tree_store("wtree_test_add_leaves").await;
    breez_sdk_spark::tree_store_tests::test_add_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_clears_spent_status() {
    let store = create_test_tree_store("wtree_test_add_leaves_clears_spent_status").await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_clears_spent_status(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_duplicate_ids() {
    let store = create_test_tree_store("wtree_test_add_leaves_duplicate_ids").await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_duplicate_ids(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_empty_slice() {
    let store = create_test_tree_store("wtree_test_add_leaves_empty_slice").await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_empty_slice(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_clears_missing_from_operators() {
    let store = create_test_tree_store("wtree_test_add_leaves_clears_missing_ops").await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_clears_missing_from_operators(&store).await;
}

#[wasm_bindgen_test]
async fn test_missing_from_operators_leaves_are_not_selectable() {
    let store = create_test_tree_store("wtree_test_missing_ops_not_selectable").await;
    breez_sdk_spark::tree_store_tests::test_missing_from_operators_leaves_are_not_selectable(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_missing_from_operators_leaf_not_available() {
    let store = create_test_tree_store("wtree_test_missing_ops_not_available").await;
    breez_sdk_spark::tree_store_tests::test_missing_from_operators_leaf_not_available(&store).await;
}

#[wasm_bindgen_test]
async fn test_add_leaves_not_deleted_by_set_leaves() {
    let store = create_test_tree_store("wtree_test_add_leaves_not_deleted_by_set_leaves").await;
    breez_sdk_spark::tree_store_tests::test_add_leaves_not_deleted_by_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_ancestor_not_returned_as_leaf() {
    let store = create_test_tree_store("wtree_test_ancestor_not_returned_as_leaf").await;
    breez_sdk_spark::tree_store_tests::test_ancestor_not_returned_as_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_balance_change_notification() {
    let store = create_test_tree_store("wtree_test_balance_change_notification").await;
    breez_sdk_spark::tree_store_tests::test_balance_change_notification(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation() {
    let store = create_test_tree_store("wtree_test_cancel_reservation").await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_drops_all_when_keep_empty() {
    let store =
        create_test_tree_store("wtree_test_cancel_reservation_drops_all_when_keep_empty").await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_drops_all_when_keep_empty(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_drops_unkept_leaves() {
    let store = create_test_tree_store("wtree_test_cancel_reservation_drops_unkept_leaves").await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_drops_unkept_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_nonexistent() {
    let store = create_test_tree_store("wtree_test_cancel_reservation_nonexistent").await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_nonexistent(&store).await;
}

#[wasm_bindgen_test]
async fn test_cancel_reservation_nonexistent_keeps_leaves() {
    let store =
        create_test_tree_store("wtree_test_cancel_reservation_nonexistent_keeps_leaves").await;
    breez_sdk_spark::tree_store_tests::test_cancel_reservation_nonexistent_keeps_leaves(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_change_leaves_from_swap_protected() {
    let store = create_test_tree_store("wtree_test_change_leaves_from_swap_protected").await;
    breez_sdk_spark::tree_store_tests::test_change_leaves_from_swap_protected(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_reservation() {
    let store = create_test_tree_store("wtree_test_finalize_reservation").await;
    breez_sdk_spark::tree_store_tests::test_finalize_reservation(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_reservation_nonexistent() {
    let store = create_test_tree_store("wtree_test_finalize_reservation_nonexistent").await;
    breez_sdk_spark::tree_store_tests::test_finalize_reservation_nonexistent(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_with_new_leaves_protected() {
    let store = create_test_tree_store("wtree_test_finalize_with_new_leaves_protected").await;
    breez_sdk_spark::tree_store_tests::test_finalize_with_new_leaves_protected(&store).await;
}

#[wasm_bindgen_test]
async fn test_full_payment_cycle() {
    let store = create_test_tree_store("wtree_test_full_payment_cycle").await;
    breez_sdk_spark::tree_store_tests::test_full_payment_cycle(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_exit_chains() {
    let store = create_test_tree_store("wtree_test_get_exit_chains").await;
    breez_sdk_spark::tree_store_tests::test_get_exit_chains(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_exit_chain_missing_ancestor() {
    let store = create_test_tree_store("wtree_test_get_exit_chain_missing_ancestor").await;
    breez_sdk_spark::tree_store_tests::test_get_exit_chain_missing_ancestor(&store).await;
}

#[wasm_bindgen_test]
async fn test_incomplete_pedigree_still_spendable() {
    let store = create_test_tree_store("wtree_incomplete_pedigree_withheld").await;
    breez_sdk_spark::tree_store_tests::test_incomplete_pedigree_still_spendable(&store).await;
}

#[wasm_bindgen_test]
async fn test_exit_chain_after_swap_update() {
    let store = create_test_tree_store("wtree_exit_chain_after_swap_update").await;
    breez_sdk_spark::tree_store_tests::test_exit_chain_after_swap_update(&store).await;
}

#[wasm_bindgen_test]
async fn test_exit_chain_after_cancel_reparent() {
    let store = create_test_tree_store("wtree_exit_chain_after_cancel_reparent").await;
    breez_sdk_spark::tree_store_tests::test_exit_chain_after_cancel_reparent(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_leaves_missing_operators_filters_spent() {
    let store =
        create_test_tree_store("wtree_test_get_leaves_missing_operators_filters_spent").await;
    breez_sdk_spark::tree_store_tests::test_get_leaves_missing_operators_filters_spent(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_get_leaves_not_available() {
    let store = create_test_tree_store("wtree_test_get_leaves_not_available").await;
    breez_sdk_spark::tree_store_tests::test_get_leaves_not_available(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_leaves_with_status() {
    let store = create_test_tree_store("wtree_test_get_leaves_with_status").await;
    breez_sdk_spark::tree_store_tests::test_get_leaves_with_status(&store).await;
}

#[wasm_bindgen_test]
async fn test_get_verified_leaf_keys() {
    let store = create_test_tree_store("wtree_test_get_verified_leaf_keys").await;
    breez_sdk_spark::tree_store_tests::test_get_verified_leaf_keys(&store).await;
}

#[wasm_bindgen_test]
async fn test_leaf_reparented_by_renewal() {
    let store = create_test_tree_store("wtree_test_leaf_reparented_by_renewal").await;
    breez_sdk_spark::tree_store_tests::test_leaf_reparented_by_renewal(&store).await;
}

#[wasm_bindgen_test]
async fn test_missing_operators_replaced_on_set_leaves() {
    let store = create_test_tree_store("wtree_test_missing_operators_replaced_on_set_leaves").await;
    breez_sdk_spark::tree_store_tests::test_missing_operators_replaced_on_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_multiple_reservations() {
    let store = create_test_tree_store("wtree_test_multiple_reservations").await;
    breez_sdk_spark::tree_store_tests::test_multiple_reservations(&store).await;
}

#[wasm_bindgen_test]
async fn test_new() {
    let store = create_test_tree_store("wtree_test_new").await;
    breez_sdk_spark::tree_store_tests::test_new(&store).await;
}

#[wasm_bindgen_test]
async fn test_node_update_in_place() {
    let store = create_test_tree_store("wtree_test_node_update_in_place").await;
    breez_sdk_spark::tree_store_tests::test_node_update_in_place(&store).await;
}

#[wasm_bindgen_test]
async fn test_non_reservable_leaves() {
    let store = create_test_tree_store("wtree_test_non_reservable_leaves").await;
    breez_sdk_spark::tree_store_tests::test_non_reservable_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_notification_after_swap_with_exact_amount() {
    let store =
        create_test_tree_store("wtree_test_notification_after_swap_with_exact_amount").await;
    breez_sdk_spark::tree_store_tests::test_notification_after_swap_with_exact_amount(&store).await;
}

#[wasm_bindgen_test]
async fn test_notification_on_pending_balance_change() {
    let store = create_test_tree_store("wtree_test_notification_on_pending_balance_change").await;
    breez_sdk_spark::tree_store_tests::test_notification_on_pending_balance_change(&store).await;
}

#[wasm_bindgen_test]
async fn test_old_leaves_deleted_by_set_leaves() {
    let store = create_test_tree_store("wtree_test_old_leaves_deleted_by_set_leaves").await;
    breez_sdk_spark::tree_store_tests::test_old_leaves_deleted_by_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_payment_reservation_does_not_block_set_leaves() {
    let store =
        create_test_tree_store("wtree_test_payment_reservation_does_not_block_set_leaves").await;
    breez_sdk_spark::tree_store_tests::test_payment_reservation_does_not_block_set_leaves(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_payment_reservation_excluded_from_balance() {
    let store =
        create_test_tree_store("wtree_test_payment_reservation_excluded_from_balance").await;
    breez_sdk_spark::tree_store_tests::test_payment_reservation_excluded_from_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_pending_cleared_on_cancel() {
    let store = create_test_tree_store("wtree_test_pending_cleared_on_cancel").await;
    breez_sdk_spark::tree_store_tests::test_pending_cleared_on_cancel(&store).await;
}

#[wasm_bindgen_test]
async fn test_pending_cleared_on_finalize() {
    let store = create_test_tree_store("wtree_test_pending_cleared_on_finalize").await;
    breez_sdk_spark::tree_store_tests::test_pending_cleared_on_finalize(&store).await;
}

#[wasm_bindgen_test]
async fn test_reservation_ids_are_unique() {
    let store = create_test_tree_store("wtree_test_reservation_ids_are_unique").await;
    breez_sdk_spark::tree_store_tests::test_reservation_ids_are_unique(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves() {
    let store = create_test_tree_store("wtree_test_reserve_leaves").await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_by_ids() {
    let store = create_test_tree_store("wtree_test_reserve_leaves_by_ids").await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_by_ids(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_by_ids_not_available() {
    let store = create_test_tree_store("wtree_test_reserve_leaves_by_ids_not_available").await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_by_ids_not_available(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_by_ids_preserves_order() {
    let store = create_test_tree_store("wtree_test_reserve_leaves_by_ids_preserves_order").await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_by_ids_preserves_order(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_leaves_empty() {
    let store = create_test_tree_store("wtree_test_reserve_leaves_empty").await;
    breez_sdk_spark::tree_store_tests::test_reserve_leaves_empty(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_skips_non_available_leaves() {
    let store = create_test_tree_store("wtree_test_reserve_skips_non_available_leaves").await;
    breez_sdk_spark::tree_store_tests::test_reserve_skips_non_available_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_reserve_with_none_target_reserves_all() {
    let store = create_test_tree_store("wtree_test_reserve_with_none_target_reserves_all").await;
    breez_sdk_spark::tree_store_tests::test_reserve_with_none_target_reserves_all(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves() {
    let store = create_test_tree_store("wtree_test_set_leaves").await;
    breez_sdk_spark::tree_store_tests::test_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_preserves_reservations_for_in_flight_swaps() {
    let store =
        create_test_tree_store("wtree_test_set_leaves_preserves_reservations_for_in_flight_swaps")
            .await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_preserves_reservations_for_in_flight_swaps(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_proceeds_after_swap_when_refresh_starts_later() {
    let store = create_test_tree_store(
        "wtree_test_set_leaves_proceeds_after_swap_when_refresh_starts_later",
    )
    .await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_proceeds_after_swap_when_refresh_starts_later(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_replaces_fully() {
    let store = create_test_tree_store("wtree_test_set_leaves_replaces_fully").await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_replaces_fully(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_skipped_after_swap_completes_during_refresh() {
    let store =
        create_test_tree_store("wtree_test_set_leaves_skipped_after_swap_completes_during_refresh")
            .await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_skipped_after_swap_completes_during_refresh(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_skipped_during_active_swap() {
    let store = create_test_tree_store("wtree_test_set_leaves_skipped_during_active_swap").await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_skipped_during_active_swap(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_with_reservations() {
    let store = create_test_tree_store("wtree_test_set_leaves_with_reservations").await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_with_reservations(&store).await;
}

#[wasm_bindgen_test]
async fn test_shared_ancestor_survives_leaf_deletion() {
    let store = create_test_tree_store("wtree_test_shared_ancestor_survives_leaf_deletion").await;
    breez_sdk_spark::tree_store_tests::test_shared_ancestor_survives_leaf_deletion(&store).await;
}

#[wasm_bindgen_test]
async fn test_spent_ids_cleaned_up_when_no_longer_in_refresh() {
    let store =
        create_test_tree_store("wtree_test_spent_ids_cleaned_up_when_no_longer_in_refresh").await;
    breez_sdk_spark::tree_store_tests::test_spent_ids_cleaned_up_when_no_longer_in_refresh(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_spent_marker_lasts_five_minutes() {
    let store = create_test_tree_store("wtree_test_spent_marker_lasts_five_minutes").await;
    breez_sdk_spark::tree_store_tests::test_spent_marker_lasts_five_minutes(&store).await;
}

#[wasm_bindgen_test]
async fn test_spent_leaves_not_restored_by_set_leaves() {
    let store = create_test_tree_store("wtree_test_spent_leaves_not_restored_by_set_leaves").await;
    breez_sdk_spark::tree_store_tests::test_spent_leaves_not_restored_by_set_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_skips_chains_of_spent_leaves() {
    let store = create_test_tree_store("wtree_test_set_leaves_skips_chains_of_spent_leaves").await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_skips_chains_of_spent_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_store_ancestors_backfills_chain() {
    let store = create_test_tree_store("wtree_store_anc_backfill").await;
    breez_sdk_spark::tree_store_tests::test_store_ancestors_backfills_chain(&store).await;
}

#[wasm_bindgen_test]
async fn test_stored_chain_survives_refresh_and_dies_with_its_leaf() {
    let store = create_test_tree_store("wtree_store_chain_survives").await;
    breez_sdk_spark::tree_store_tests::test_stored_chain_survives_refresh_and_dies_with_its_leaf(
        &store,
    )
    .await;
}

#[wasm_bindgen_test]
async fn test_store_ancestors_does_not_revive_spent_leaf() {
    let store = create_test_tree_store("wtree_store_anc_no_revive").await;
    breez_sdk_spark::tree_store_tests::test_store_ancestors_does_not_revive_spent_leaf(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_store_ancestors_for_absent_leaf() {
    let store = create_test_tree_store("wtree_store_anc_absent").await;
    breez_sdk_spark::tree_store_tests::test_store_ancestors_for_absent_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_swap_reservation_included_in_balance() {
    let store = create_test_tree_store("wtree_test_swap_reservation_included_in_balance").await;
    breez_sdk_spark::tree_store_tests::test_swap_reservation_included_in_balance(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_fail_immediately_when_insufficient() {
    let store =
        create_test_tree_store("wtree_test_try_reserve_fail_immediately_when_insufficient").await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_fail_immediately_when_insufficient(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_insufficient_funds() {
    let store = create_test_tree_store("wtree_test_try_reserve_insufficient_funds").await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_insufficient_funds(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_min_amount_exact_denominations_above_individual() {
    let store = create_test_tree_store(
        "wtree_test_try_reserve_min_amount_exact_denominations_above_individual",
    )
    .await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_min_amount_exact_denominations_above_individual(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_min_amount_with_leaves_above_individual_target() {
    let store = create_test_tree_store(
        "wtree_test_try_reserve_min_amount_with_leaves_above_individual_target",
    )
    .await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_min_amount_with_leaves_above_individual_target(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_success() {
    let store = create_test_tree_store("wtree_test_try_reserve_success").await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_success(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_reserve_wait_for_pending() {
    let store = create_test_tree_store("wtree_test_try_reserve_wait_for_pending").await;
    breez_sdk_spark::tree_store_tests::test_try_reserve_wait_for_pending(&store).await;
}

#[wasm_bindgen_test]
async fn test_try_select_leaves() {
    let store = create_test_tree_store("wtree_test_try_select_leaves").await;
    breez_sdk_spark::tree_store_tests::test_try_select_leaves(&store).await;
}

#[wasm_bindgen_test]
async fn test_unshared_ancestor_deleted_with_leaf() {
    let store = create_test_tree_store("wtree_test_unshared_ancestor_deleted_with_leaf").await;
    breez_sdk_spark::tree_store_tests::test_unshared_ancestor_deleted_with_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_empty_pedigree_keeps_stored_chain() {
    let store = create_test_tree_store("wtree_test_empty_pedigree_keeps_stored_chain").await;
    breez_sdk_spark::tree_store_tests::test_empty_pedigree_keeps_stored_chain(&store).await;
}

#[wasm_bindgen_test]
async fn test_stored_chain_replaces_previous() {
    let store = create_test_tree_store("wtree_test_stored_chain_replaces_previous").await;
    breez_sdk_spark::tree_store_tests::test_stored_chain_replaces_previous(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_basic() {
    let store = create_test_tree_store("wtree_test_update_reservation_basic").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_basic(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_clears_pending() {
    let store = create_test_tree_store("wtree_test_update_reservation_clears_pending").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_clears_pending(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_nonexistent() {
    let store = create_test_tree_store("wtree_test_update_reservation_nonexistent").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_nonexistent(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_preserves_purpose() {
    let store = create_test_tree_store("wtree_test_update_reservation_preserves_purpose").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_preserves_purpose(&store).await;
}

#[wasm_bindgen_test]
async fn test_finalize_new_leaf_stays_reserved() {
    let store = create_test_tree_store("wtree_test_finalize_new_leaf_stays_reserved").await;
    breez_sdk_spark::tree_store_tests::test_finalize_new_leaf_stays_reserved(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_change_stays_reserved() {
    let store = create_test_tree_store("wtree_test_update_reservation_change_stays_reserved").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_change_stays_reserved(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_takes_leaf_from_pool() {
    let store = create_test_tree_store("wtree_test_update_reservation_takes_leaf_from_pool").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_takes_leaf_from_pool(&store).await;
}

#[wasm_bindgen_test]
async fn test_update_reservation_takes_leaf_from_reservation() {
    let store =
        create_test_tree_store("wtree_test_update_reservation_takes_leaf_from_reservation").await;
    breez_sdk_spark::tree_store_tests::test_update_reservation_takes_leaf_from_reservation(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_cancel_keeps_leaf_another_reservation_holds() {
    let store =
        create_test_tree_store("wtree_test_cancel_keeps_leaf_another_reservation_holds").await;
    breez_sdk_spark::tree_store_tests::test_cancel_keeps_leaf_another_reservation_holds(&store)
        .await;
}

#[wasm_bindgen_test]
async fn test_upsert_and_get_leaf() {
    let store = create_test_tree_store("wtree_test_upsert_and_get_leaf").await;
    breez_sdk_spark::tree_store_tests::test_upsert_and_get_leaf(&store).await;
}

#[wasm_bindgen_test]
async fn test_leaves_missing_exit_chains() {
    let store = create_test_tree_store("wtree_test_leaves_missing_exit_chains").await;
    breez_sdk_spark::tree_store_tests::test_leaves_missing_exit_chains(&store).await;
}

#[wasm_bindgen_test]
async fn test_stored_chain_survives_refresh() {
    let store = create_test_tree_store("wtree_test_stored_chain_survives_refresh").await;
    breez_sdk_spark::tree_store_tests::test_stored_chain_survives_refresh(&store).await;
}

#[wasm_bindgen_test]
async fn test_reparented_leaf_needs_its_chain_again() {
    let store = create_test_tree_store("wtree_test_reparented_leaf_needs_its_chain_again").await;
    breez_sdk_spark::tree_store_tests::test_reparented_leaf_needs_its_chain_again(&store).await;
}

#[wasm_bindgen_test]
async fn test_set_leaves_across_chunk_boundary() {
    let store = create_test_tree_store("wtree_test_set_leaves_across_chunk_boundary").await;
    breez_sdk_spark::tree_store_tests::test_set_leaves_across_chunk_boundary(&store).await;
}

#[wasm_bindgen_test]
async fn test_model_traces() {
    let store = create_test_tree_store("wtree_test_model_traces").await;
    breez_sdk_spark::tree_store_tests::test_model_traces(&store).await;
}

#[wasm_bindgen_test]
async fn test_leftover_swap_is_released_by_the_first_refresh() {
    let db = "wtree_leftover_swap_released";
    let first = create_test_tree_store(db).await;
    first
        .add_leaves(&[
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ])
        .await
        .unwrap();
    reserve_leaves(
        &first,
        Some(&TargetAmounts::new_amount_and_fee(300, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let second = reopen_test_tree_store(db).await;
    let before = second.get_leaves().await.unwrap();
    assert_eq!(before.reserved_for_swap.len(), 2);
    assert!(before.available.is_empty());

    let started = refresh_start(&second).await;
    second
        .set_leaves(
            &[
                create_test_tree_node("node2", 200),
                create_test_tree_node("node3", 300),
            ],
            &[],
            started,
        )
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert!(after.reserved_for_swap.is_empty());
    assert_eq!(ids(&after.available), ["node2", "node3"]);
    assert_eq!(second.get_available_balance().await.unwrap(), 500);
}

#[wasm_bindgen_test]
async fn test_leftover_swap_waits_for_a_refresh_that_runs() {
    let db = "wtree_leftover_swap_waits";
    let first = create_test_tree_store(db).await;
    first
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    reserve_leaves(
        &first,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let second = reopen_test_tree_store(db).await;
    second
        .add_leaves(&[create_test_tree_node("node2", 200)])
        .await
        .unwrap();
    let own = second
        .try_reserve_leaves_by_ids(
            &[create_test_tree_node("node2", 200).id],
            ReservationPurpose::Swap,
        )
        .await
        .unwrap();

    let started = refresh_start(&second).await;
    second
        .set_leaves(&[create_test_tree_node("node3", 300)], &[], started)
        .await
        .unwrap();
    let skipped = second.get_leaves().await.unwrap();
    assert_eq!(ids(&skipped.reserved_for_swap), ["node1", "node2"]);
    assert!(skipped.available.is_empty());

    second
        .cancel_reservation(&own.id, &own.leaves)
        .await
        .unwrap();
    let started = refresh_start(&second).await;
    second
        .set_leaves(
            &[
                create_test_tree_node("node2", 200),
                create_test_tree_node("node3", 300),
            ],
            &[],
            started,
        )
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert!(after.reserved_for_swap.is_empty());
    assert_eq!(ids(&after.available), ["node2", "node3"]);
}

#[wasm_bindgen_test]
async fn test_leftover_swap_leaf_added_again_is_spendable() {
    let db = "wtree_leftover_swap_readded";
    let first = create_test_tree_store(db).await;
    first
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    reserve_leaves(
        &first,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let second = reopen_test_tree_store(db).await;
    let started = refresh_start(&second).await;
    second
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    second.set_leaves(&[], &[], started).await.unwrap();
    let after = second.get_leaves().await.unwrap();
    assert!(after.reserved_for_swap.is_empty());
    assert_eq!(second.get_available_balance().await.unwrap(), 100);
    assert_eq!(ids(&after.available), ["node1"]);
}

#[wasm_bindgen_test]
async fn test_swap_started_after_open_still_holds_the_refresh() {
    let db = "wtree_swap_after_open_holds";
    let first = create_test_tree_store(db).await;
    let second = reopen_test_tree_store(db).await;
    first
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    reserve_leaves(
        &first,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let started = refresh_start(&second).await;
    second
        .set_leaves(&[create_test_tree_node("node3", 300)], &[], started)
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert_eq!(ids(&after.reserved_for_swap), ["node1"]);
    assert!(after.available.is_empty());
}

#[wasm_bindgen_test]
async fn test_leftover_payment_reservation_stays_reserved() {
    let db = "wtree_leftover_payment_stays";
    let first = create_test_tree_store(db).await;
    first
        .add_leaves(&[
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ])
        .await
        .unwrap();
    first
        .try_reserve_leaves_by_ids(
            &[create_test_tree_node("node1", 100).id],
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();

    let second = reopen_test_tree_store(db).await;
    let started = refresh_start(&second).await;
    second
        .set_leaves(
            &[
                create_test_tree_node("node1", 100),
                create_test_tree_node("node2", 200),
            ],
            &[],
            started,
        )
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert_eq!(ids(&after.reserved_for_payment), ["node1"]);
    assert_eq!(ids(&after.available), ["node2"]);
}
