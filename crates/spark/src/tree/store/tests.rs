use super::*;
use crate::tree::tests as shared_tests;
use macros::async_test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

// ==================== Shared tests ====================

#[async_test_all]
async fn test_new() {
    shared_tests::test_new(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_get_verified_leaf_keys() {
    shared_tests::test_get_verified_leaf_keys(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_get_leaves_with_status() {
    shared_tests::test_get_leaves_with_status(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_upsert_and_get_leaf() {
    shared_tests::test_upsert_and_get_leaf(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_get_exit_chains() {
    shared_tests::test_get_exit_chains(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_get_exit_chain_missing_ancestor() {
    shared_tests::test_get_exit_chain_missing_ancestor(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_incomplete_pedigree_still_spendable() {
    shared_tests::test_incomplete_pedigree_still_spendable(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_exit_chain_after_swap_update() {
    shared_tests::test_exit_chain_after_swap_update(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_exit_chain_after_cancel_reparent() {
    shared_tests::test_exit_chain_after_cancel_reparent(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_leaves_missing_exit_chains() {
    shared_tests::test_leaves_missing_exit_chains(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_swap_completion_reservation_ids() {
    shared_tests::test_swap_completion_reservation_ids(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_swap_completion_finalized_twice() {
    shared_tests::test_swap_completion_finalized_twice(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_swap_completion_finalized_after_cancel() {
    shared_tests::test_swap_completion_finalized_after_cancel(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_stored_chain_survives_refresh() {
    shared_tests::test_stored_chain_survives_refresh(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_stored_chain_survives_refresh_and_dies_with_its_leaf() {
    shared_tests::test_stored_chain_survives_refresh_and_dies_with_its_leaf(
        &InMemoryTreeStore::new(),
    )
    .await;
}

#[async_test_all]
async fn test_reparented_leaf_needs_its_chain_again() {
    shared_tests::test_reparented_leaf_needs_its_chain_again(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_node_update_in_place() {
    shared_tests::test_node_update_in_place(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_leaf_reparented_by_renewal() {
    shared_tests::test_leaf_reparented_by_renewal(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_ancestor_not_returned_as_leaf() {
    shared_tests::test_ancestor_not_returned_as_leaf(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_unshared_ancestor_deleted_with_leaf() {
    shared_tests::test_unshared_ancestor_deleted_with_leaf(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_shared_ancestor_survives_leaf_deletion() {
    shared_tests::test_shared_ancestor_survives_leaf_deletion(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_empty_pedigree_keeps_stored_chain() {
    shared_tests::test_empty_pedigree_keeps_stored_chain(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_stored_chain_replaces_previous() {
    shared_tests::test_stored_chain_replaces_previous(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_store_ancestors_backfills_chain() {
    shared_tests::test_store_ancestors_backfills_chain(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_store_ancestors_does_not_revive_spent_leaf() {
    shared_tests::test_store_ancestors_does_not_revive_spent_leaf(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_store_ancestors_for_absent_leaf() {
    shared_tests::test_store_ancestors_for_absent_leaf(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_add_leaves() {
    shared_tests::test_add_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_add_leaves_duplicate_ids() {
    shared_tests::test_add_leaves_duplicate_ids(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_add_leaves_clears_missing_from_operators() {
    shared_tests::test_add_leaves_clears_missing_from_operators(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_missing_from_operators_leaves_are_not_selectable() {
    shared_tests::test_missing_from_operators_leaves_are_not_selectable(&InMemoryTreeStore::new())
        .await;
}

#[async_test_all]
async fn test_missing_from_operators_leaf_not_available() {
    shared_tests::test_missing_from_operators_leaf_not_available(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves() {
    shared_tests::test_set_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_across_chunk_boundary() {
    shared_tests::test_set_leaves_across_chunk_boundary(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_with_reservations() {
    shared_tests::test_set_leaves_with_reservations(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_preserves_reservations_for_in_flight_swaps() {
    shared_tests::test_set_leaves_preserves_reservations_for_in_flight_swaps(
        &InMemoryTreeStore::new(),
    )
    .await;
}

#[async_test_all]
async fn test_reserve_leaves() {
    shared_tests::test_reserve_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reserve_leaves_by_ids() {
    shared_tests::test_reserve_leaves_by_ids(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reserve_leaves_by_ids_preserves_order() {
    shared_tests::test_reserve_leaves_by_ids_preserves_order(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reserve_leaves_by_ids_not_available() {
    shared_tests::test_reserve_leaves_by_ids_not_available(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_try_select_leaves() {
    shared_tests::test_try_select_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_cancel_reservation() {
    shared_tests::test_cancel_reservation(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_cancel_reservation_drops_unkept_leaves() {
    shared_tests::test_cancel_reservation_drops_unkept_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_cancel_reservation_drops_all_when_keep_empty() {
    shared_tests::test_cancel_reservation_drops_all_when_keep_empty(&InMemoryTreeStore::new())
        .await;
}

#[async_test_all]
async fn test_cancel_reservation_nonexistent() {
    shared_tests::test_cancel_reservation_nonexistent(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_cancel_reservation_nonexistent_keeps_leaves() {
    shared_tests::test_cancel_reservation_nonexistent_keeps_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_finalize_reservation() {
    shared_tests::test_finalize_reservation(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_finalize_reservation_nonexistent() {
    shared_tests::test_finalize_reservation_nonexistent(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_multiple_reservations() {
    shared_tests::test_multiple_reservations(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reservation_ids_are_unique() {
    shared_tests::test_reservation_ids_are_unique(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_non_reservable_leaves() {
    shared_tests::test_non_reservable_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reserve_leaves_empty() {
    shared_tests::test_reserve_leaves_empty(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_swap_reservation_included_in_balance() {
    shared_tests::test_swap_reservation_included_in_balance(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_payment_reservation_excluded_from_balance() {
    shared_tests::test_payment_reservation_excluded_from_balance(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_try_reserve_success() {
    shared_tests::test_try_reserve_success(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_try_reserve_insufficient_funds() {
    shared_tests::test_try_reserve_insufficient_funds(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_try_reserve_wait_for_pending() {
    shared_tests::test_try_reserve_wait_for_pending(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_try_reserve_fail_immediately_when_insufficient() {
    shared_tests::test_try_reserve_fail_immediately_when_insufficient(&InMemoryTreeStore::new())
        .await;
}

#[async_test_all]
async fn test_try_reserve_min_amount_with_leaves_above_individual_target() {
    shared_tests::test_try_reserve_min_amount_with_leaves_above_individual_target(
        &InMemoryTreeStore::new(),
    )
    .await;
}

#[async_test_all]
async fn test_try_reserve_min_amount_exact_denominations_above_individual() {
    shared_tests::test_try_reserve_min_amount_exact_denominations_above_individual(
        &InMemoryTreeStore::new(),
    )
    .await;
}

#[async_test_all]
async fn test_balance_change_notification() {
    shared_tests::test_balance_change_notification(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_pending_cleared_on_cancel() {
    shared_tests::test_pending_cleared_on_cancel(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_pending_cleared_on_finalize() {
    shared_tests::test_pending_cleared_on_finalize(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_notification_after_swap_with_exact_amount() {
    shared_tests::test_notification_after_swap_with_exact_amount(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_notification_on_pending_balance_change() {
    shared_tests::test_notification_on_pending_balance_change(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_spent_leaves_not_restored_by_set_leaves() {
    shared_tests::test_spent_leaves_not_restored_by_set_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_skips_chains_of_spent_leaves() {
    shared_tests::test_set_leaves_skips_chains_of_spent_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_spent_ids_cleaned_up_when_no_longer_in_refresh() {
    shared_tests::test_spent_ids_cleaned_up_when_no_longer_in_refresh(&InMemoryTreeStore::new())
        .await;
}

#[async_test_all]
async fn test_spent_marker_lasts_five_minutes() {
    shared_tests::test_spent_marker_lasts_five_minutes(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_add_leaves_not_deleted_by_set_leaves() {
    shared_tests::test_add_leaves_not_deleted_by_set_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_old_leaves_deleted_by_set_leaves() {
    // The shared test uses future_refresh_start() to ensure leaves added
    // "now" are treated as old relative to the refresh start.
    shared_tests::test_old_leaves_deleted_by_set_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_change_leaves_from_swap_protected() {
    shared_tests::test_change_leaves_from_swap_protected(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_finalize_with_new_leaves_protected() {
    shared_tests::test_finalize_with_new_leaves_protected(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_add_leaves_clears_spent_status() {
    shared_tests::test_add_leaves_clears_spent_status(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_skipped_during_active_swap() {
    shared_tests::test_set_leaves_skipped_during_active_swap(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_skipped_after_swap_completes_during_refresh() {
    shared_tests::test_set_leaves_skipped_after_swap_completes_during_refresh(
        &InMemoryTreeStore::new(),
    )
    .await;
}

#[async_test_all]
async fn test_set_leaves_proceeds_after_swap_when_refresh_starts_later() {
    shared_tests::test_set_leaves_proceeds_after_swap_when_refresh_starts_later(
        &InMemoryTreeStore::new(),
    )
    .await;
}

#[async_test_all]
async fn test_payment_reservation_does_not_block_set_leaves() {
    shared_tests::test_payment_reservation_does_not_block_set_leaves(&InMemoryTreeStore::new())
        .await;
}

#[async_test_all]
async fn test_update_reservation_basic() {
    shared_tests::test_update_reservation_basic(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_update_reservation_nonexistent() {
    shared_tests::test_update_reservation_nonexistent(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_update_reservation_clears_pending() {
    shared_tests::test_update_reservation_clears_pending(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_update_reservation_preserves_purpose() {
    shared_tests::test_update_reservation_preserves_purpose(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_model_traces() {
    shared_tests::test_model_traces(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_finalize_new_leaf_stays_reserved() {
    shared_tests::test_finalize_new_leaf_stays_reserved(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_update_reservation_change_stays_reserved() {
    shared_tests::test_update_reservation_change_stays_reserved(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_update_reservation_takes_leaf_from_pool() {
    shared_tests::test_update_reservation_takes_leaf_from_pool(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_update_reservation_takes_leaf_from_reservation() {
    shared_tests::test_update_reservation_takes_leaf_from_reservation(&InMemoryTreeStore::new())
        .await;
}

#[async_test_all]
async fn test_cancel_keeps_leaf_another_reservation_holds() {
    shared_tests::test_cancel_keeps_leaf_another_reservation_holds(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_get_leaves_not_available() {
    shared_tests::test_get_leaves_not_available(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_get_leaves_missing_operators_filters_spent() {
    shared_tests::test_get_leaves_missing_operators_filters_spent(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_missing_operators_replaced_on_set_leaves() {
    shared_tests::test_missing_operators_replaced_on_set_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reserve_with_none_target_reserves_all() {
    shared_tests::test_reserve_with_none_target_reserves_all(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_reserve_skips_non_available_leaves() {
    shared_tests::test_reserve_skips_non_available_leaves(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_add_leaves_empty_slice() {
    shared_tests::test_add_leaves_empty_slice(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_full_payment_cycle() {
    shared_tests::test_full_payment_cycle(&InMemoryTreeStore::new()).await;
}

#[async_test_all]
async fn test_set_leaves_replaces_fully() {
    shared_tests::test_set_leaves_replaces_fully(&InMemoryTreeStore::new()).await;
}
