use super::*;
use spark_wallet::tree_store_tests as shared_tests;
use std::sync::Arc;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::mysql::Mysql;

/// Fixed 33-byte test identity. Tests run in their own ephemeral container,
/// so a single shared identity is fine: the schema still gets exercised.
pub(super) const TEST_IDENTITY: [u8; 33] = [
    0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x20,
];

fn has_add_foreign_key(migrations: &[Vec<Migration>], needle_name: &str) -> bool {
    migrations.iter().flatten().any(|migration| {
        matches!(migration, Migration::AddForeignKey { name, .. } if *name == needle_name)
    })
}

fn has_any_add_foreign_key(migrations: &[Vec<Migration>]) -> bool {
    migrations
        .iter()
        .flatten()
        .any(|migration| matches!(migration, Migration::AddForeignKey { .. }))
}

#[test]
fn enforced_foreign_key_mode_includes_tree_constraints() {
    let migrations = MysqlTreeStore::migrations(&TEST_IDENTITY, MysqlForeignKeyMode::Enforced);

    assert!(has_add_foreign_key(
        &migrations,
        "brz_fk_tree_leaves_reservation"
    ));
    assert!(has_add_foreign_key(
        &migrations,
        "brz_fk_tree_leaves_reservation_user"
    ));
}

#[test]
fn disabled_foreign_key_mode_omits_tree_constraints() {
    let migrations = MysqlTreeStore::migrations(&TEST_IDENTITY, MysqlForeignKeyMode::Disabled);

    assert!(!has_any_add_foreign_key(&migrations));
    assert!(migrations.iter().flatten().any(|migration| matches!(
        migration,
        Migration::DropForeignKey {
            name: "brz_fk_tree_leaves_reservation",
            table: "brz_tree_leaves"
        }
    )));
}

/// Helper struct that holds the container and store together.
/// The container must be kept alive for the duration of the test.
struct MysqlTreeStoreTestFixture {
    store: MysqlTreeStore,
    #[allow(dead_code)]
    container: ContainerAsync<Mysql>,
}

impl MysqlTreeStoreTestFixture {
    async fn new() -> Self {
        Self::new_with_foreign_key_mode(MysqlForeignKeyMode::default()).await
    }

    async fn new_with_foreign_key_mode(foreign_key_mode: MysqlForeignKeyMode) -> Self {
        let container = Mysql::default()
            .start()
            .await
            .expect("Failed to start MySQL container");

        let host_port = container
            .get_host_port_ipv4(3306)
            .await
            .expect("Failed to get host port");

        // testcontainers-modules' default Mysql exposes a database named `test` with user `root`
        // and no password.
        let connection_string = format!("mysql://root@127.0.0.1:{host_port}/test");

        let mut config = MysqlStorageConfig::with_defaults(connection_string);
        config.foreign_key_mode = foreign_key_mode;
        let store = MysqlTreeStore::from_config(config, &TEST_IDENTITY)
            .await
            .expect("Failed to create MysqlTreeStore");

        Self { store, container }
    }
}

fn create_test_tree_node(id: &str, value: u64) -> TreeNode {
    shared_tests::create_test_tree_node(id, value)
}

async fn reserve_leaves(
    store: &MysqlTreeStore,
    target_amounts: Option<&TargetAmounts>,
    exact_only: bool,
    purpose: ReservationPurpose,
) -> Result<LeavesReservation, TreeServiceError> {
    shared_tests::reserve_leaves(store, target_amounts, exact_only, purpose).await
}

// ==================== Shared tests ====================

#[tokio::test]
async fn test_new() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_new(&fixture.store).await;
}

#[tokio::test]
async fn test_get_verified_leaf_keys() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_get_verified_leaf_keys(&fixture.store).await;
}

#[tokio::test]
async fn test_upsert_and_get_leaf() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_upsert_and_get_leaf(&fixture.store).await;
}

#[tokio::test]
async fn test_get_exit_chains() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_get_exit_chains(&fixture.store).await;
}

#[tokio::test]
async fn test_get_exit_chain_missing_ancestor() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_get_exit_chain_missing_ancestor(&fixture.store).await;
}

#[tokio::test]
async fn test_incomplete_pedigree_still_spendable() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_incomplete_pedigree_still_spendable(&fixture.store).await;
}

#[tokio::test]
async fn test_exit_chain_after_swap_update() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_exit_chain_after_swap_update(&fixture.store).await;
}

#[tokio::test]
async fn test_exit_chain_after_cancel_reparent() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_exit_chain_after_cancel_reparent(&fixture.store).await;
}

#[tokio::test]
async fn test_node_update_in_place() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_node_update_in_place(&fixture.store).await;
}

#[tokio::test]
async fn test_leaf_reparented_by_renewal() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_leaf_reparented_by_renewal(&fixture.store).await;
}

#[tokio::test]
async fn test_ancestor_not_returned_as_leaf() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_ancestor_not_returned_as_leaf(&fixture.store).await;
}

#[tokio::test]
async fn test_store_ancestors_backfills_chain() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_store_ancestors_backfills_chain(&fixture.store).await;
}

#[tokio::test]
async fn test_stored_chain_survives_refresh_and_dies_with_its_leaf() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_stored_chain_survives_refresh_and_dies_with_its_leaf(&fixture.store).await;
}

#[tokio::test]
async fn test_store_ancestors_does_not_revive_spent_leaf() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_store_ancestors_does_not_revive_spent_leaf(&fixture.store).await;
}

#[tokio::test]
async fn test_store_ancestors_for_absent_leaf() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_store_ancestors_for_absent_leaf(&fixture.store).await;
}

#[tokio::test]
async fn test_leaves_missing_exit_chains() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_leaves_missing_exit_chains(&fixture.store).await;
}

#[tokio::test]
async fn test_swap_completion_reservation_ids() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_swap_completion_reservation_ids(&fixture.store).await;
}

#[tokio::test]
async fn test_swap_completion_finalized_twice() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_swap_completion_finalized_twice(&fixture.store).await;
}

#[tokio::test]
async fn test_swap_completion_finalized_after_cancel() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_swap_completion_finalized_after_cancel(&fixture.store).await;
}

#[tokio::test]
async fn test_stored_chain_survives_refresh() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_stored_chain_survives_refresh(&fixture.store).await;
}

#[tokio::test]
async fn test_reparented_leaf_needs_its_chain_again() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reparented_leaf_needs_its_chain_again(&fixture.store).await;
}

#[tokio::test]
async fn test_unshared_ancestor_deleted_with_leaf() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_unshared_ancestor_deleted_with_leaf(&fixture.store).await;
}

#[tokio::test]
async fn test_shared_ancestor_survives_leaf_deletion() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_shared_ancestor_survives_leaf_deletion(&fixture.store).await;
}

#[tokio::test]
async fn test_empty_pedigree_keeps_stored_chain() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_empty_pedigree_keeps_stored_chain(&fixture.store).await;
}

#[tokio::test]
async fn test_stored_chain_replaces_previous() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_stored_chain_replaces_previous(&fixture.store).await;
}

#[tokio::test]
async fn test_new_with_disabled_foreign_key_mode() {
    let fixture =
        MysqlTreeStoreTestFixture::new_with_foreign_key_mode(MysqlForeignKeyMode::Disabled).await;
    shared_tests::test_new(&fixture.store).await;
    assert_eq!(count_tree_store_foreign_keys(&fixture).await, 0);
}

/// `Enforced` mode runs the initial FK add (`brz_fk_tree_leaves_reservation`)
/// and the multi-tenant rewrite: the original is dropped in migration 4
/// and replaced by the composite `brz_fk_tree_leaves_reservation_user`, so
/// final FK count is 1.
#[tokio::test]
async fn test_new_with_enforced_foreign_key_mode() {
    let fixture =
        MysqlTreeStoreTestFixture::new_with_foreign_key_mode(MysqlForeignKeyMode::Enforced).await;
    shared_tests::test_new(&fixture.store).await;
    assert_eq!(count_tree_store_foreign_keys(&fixture).await, 1);
}

async fn count_tree_store_foreign_keys(fixture: &MysqlTreeStoreTestFixture) -> u64 {
    let mut conn = fixture
        .store
        .pool
        .get_conn()
        .await
        .expect("Failed to get MySQL connection");
    let count: Option<u64> = conn
        .query_first(
            "SELECT COUNT(*)
                 FROM information_schema.table_constraints
                 WHERE constraint_schema = DATABASE()
                   AND constraint_type = 'FOREIGN KEY'
                   AND table_name IN (
                       'brz_tree_leaves',
                       'brz_tree_reservations',
                       'brz_tree_spent_leaves',
                       'brz_tree_swap_status'
                   )",
        )
        .await
        .expect("Failed to count tree store foreign keys");
    count.expect("count_tree_store_foreign_keys returned NULL")
}

#[tokio::test]
async fn test_add_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_add_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_add_leaves_duplicate_ids() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_add_leaves_duplicate_ids(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_leaves_by_ids() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_leaves_by_ids(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_leaves_by_ids_preserves_order() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_leaves_by_ids_preserves_order(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_leaves_by_ids_not_available() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_leaves_by_ids_not_available(&fixture.store).await;
}

#[tokio::test]
async fn test_try_select_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_select_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_reservation() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_cancel_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_reservation() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_finalize_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_full_payment_cycle() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_full_payment_cycle(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_skipped_during_active_swap() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_skipped_during_active_swap(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_skipped_after_swap_completes_during_refresh() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_skipped_after_swap_completes_during_refresh(&fixture.store).await;
}

#[tokio::test]
async fn test_payment_reservation_does_not_block_set_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_payment_reservation_does_not_block_set_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_basic() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_basic(&fixture.store).await;
}

#[tokio::test]
async fn test_try_reserve_min_amount_with_leaves_above_individual_target() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_reserve_min_amount_with_leaves_above_individual_target(&fixture.store)
        .await;
}

#[tokio::test]
async fn test_try_reserve_min_amount_exact_denominations_above_individual() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_reserve_min_amount_exact_denominations_above_individual(&fixture.store)
        .await;
}

// ---- newly wired shared tests, parity with spark-postgres ----

#[tokio::test]
async fn test_add_leaves_clears_spent_status() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_add_leaves_clears_spent_status(&fixture.store).await;
}

#[tokio::test]
async fn test_add_leaves_empty_slice() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_add_leaves_empty_slice(&fixture.store).await;
}

#[tokio::test]
async fn test_add_leaves_not_deleted_by_set_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_add_leaves_not_deleted_by_set_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_balance_change_notification() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_balance_change_notification(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_reservation_drops_all_when_keep_empty() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_cancel_reservation_drops_all_when_keep_empty(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_reservation_drops_unkept_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_cancel_reservation_drops_unkept_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_reservation_nonexistent() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_cancel_reservation_nonexistent(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_reservation_nonexistent_keeps_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_cancel_reservation_nonexistent_keeps_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_change_leaves_from_swap_protected() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_change_leaves_from_swap_protected(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_reservation_nonexistent() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_finalize_reservation_nonexistent(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_with_new_leaves_protected() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_finalize_with_new_leaves_protected(&fixture.store).await;
}

#[tokio::test]
async fn test_get_leaves_missing_operators_filters_spent() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_get_leaves_missing_operators_filters_spent(&fixture.store).await;
}

#[tokio::test]
async fn test_get_leaves_not_available() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_get_leaves_not_available(&fixture.store).await;
}

#[tokio::test]
async fn test_get_leaves_with_status() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_get_leaves_with_status(&fixture.store).await;
}

#[tokio::test]
async fn test_missing_operators_replaced_on_set_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_missing_operators_replaced_on_set_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_add_leaves_clears_missing_from_operators() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_add_leaves_clears_missing_from_operators(&fixture.store).await;
}

#[tokio::test]
async fn test_missing_from_operators_leaves_are_not_selectable() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_missing_from_operators_leaves_are_not_selectable(&fixture.store).await;
}

#[tokio::test]
async fn test_missing_from_operators_leaf_not_available() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_missing_from_operators_leaf_not_available(&fixture.store).await;
}

#[tokio::test]
async fn test_multiple_reservations() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_multiple_reservations(&fixture.store).await;
}

#[tokio::test]
async fn test_non_reservable_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_non_reservable_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_notification_after_swap_with_exact_amount() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_notification_after_swap_with_exact_amount(&fixture.store).await;
}

#[tokio::test]
async fn test_notification_on_pending_balance_change() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_notification_on_pending_balance_change(&fixture.store).await;
}

#[tokio::test]
async fn test_old_leaves_deleted_by_set_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_old_leaves_deleted_by_set_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_payment_reservation_excluded_from_balance() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_payment_reservation_excluded_from_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_pending_cleared_on_cancel() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_pending_cleared_on_cancel(&fixture.store).await;
}

#[tokio::test]
async fn test_pending_cleared_on_finalize() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_pending_cleared_on_finalize(&fixture.store).await;
}

#[tokio::test]
async fn test_reservation_ids_are_unique() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reservation_ids_are_unique(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_leaves_empty() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_leaves_empty(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_skips_non_available_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_skips_non_available_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_with_none_target_reserves_all() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_reserve_with_none_target_reserves_all(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_preserves_reservations_for_in_flight_swaps() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_preserves_reservations_for_in_flight_swaps(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_proceeds_after_swap_when_refresh_starts_later() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_proceeds_after_swap_when_refresh_starts_later(&fixture.store)
        .await;
}

#[tokio::test]
async fn test_set_leaves_replaces_fully() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_replaces_fully(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_across_chunk_boundary() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_across_chunk_boundary(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_with_reservations() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_with_reservations(&fixture.store).await;
}

#[tokio::test]
async fn test_spent_ids_cleaned_up_when_no_longer_in_refresh() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_spent_ids_cleaned_up_when_no_longer_in_refresh(&fixture.store).await;
}

#[tokio::test]
async fn test_spent_marker_lasts_five_minutes() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_spent_marker_lasts_five_minutes(&fixture.store).await;
}

#[tokio::test]
async fn test_spent_leaves_not_restored_by_set_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_spent_leaves_not_restored_by_set_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_set_leaves_skips_chains_of_spent_leaves() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_set_leaves_skips_chains_of_spent_leaves(&fixture.store).await;
}

#[tokio::test]
async fn test_swap_reservation_included_in_balance() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_swap_reservation_included_in_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_try_reserve_fail_immediately_when_insufficient() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_reserve_fail_immediately_when_insufficient(&fixture.store).await;
}

#[tokio::test]
async fn test_try_reserve_insufficient_funds() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_reserve_insufficient_funds(&fixture.store).await;
}

#[tokio::test]
async fn test_try_reserve_success() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_reserve_success(&fixture.store).await;
}

#[tokio::test]
async fn test_try_reserve_wait_for_pending() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_try_reserve_wait_for_pending(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_clears_pending() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_clears_pending(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_nonexistent() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_nonexistent(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_preserves_purpose() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_preserves_purpose(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_new_leaf_stays_reserved() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_finalize_new_leaf_stays_reserved(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_change_stays_reserved() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_change_stays_reserved(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_takes_leaf_from_pool() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_takes_leaf_from_pool(&fixture.store).await;
}

#[tokio::test]
async fn test_update_reservation_takes_leaf_from_reservation() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_update_reservation_takes_leaf_from_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_keeps_leaf_another_reservation_holds() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_cancel_keeps_leaf_another_reservation_holds(&fixture.store).await;
}

#[tokio::test]
async fn test_model_traces() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    shared_tests::test_model_traces(&fixture.store).await;
}

// ==================== `MySQL`-Specific Tests ====================

#[tokio::test]
async fn test_stale_reservation_cleanup() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let leaves = vec![
        create_test_tree_node("node1", 100),
        create_test_tree_node("node2", 200),
    ];
    fixture.store.add_leaves(&leaves).await.unwrap();

    let reservation = reserve_leaves(
        &fixture.store,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Payment,
    )
    .await
    .unwrap();

    let all_leaves = fixture.store.get_leaves().await.unwrap();
    assert_eq!(all_leaves.reserved_for_payment.len(), 1);
    assert_eq!(all_leaves.available.len(), 1);

    // Backdate the reservation past the timeout.
    let mut conn = fixture.store.pool.get_conn().await.unwrap();
    conn.exec_drop(
        "UPDATE brz_tree_reservations SET created_at = DATE_SUB(UTC_TIMESTAMP(6), INTERVAL 10 MINUTE) WHERE id = ?",
        (&reservation.id,),
    )
    .await
    .unwrap();
    drop(conn);

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let refresh_start = fixture.store.now().await.unwrap();
    let refresh_leaves = vec![
        create_test_tree_node("node1", 100),
        create_test_tree_node("node2", 200),
    ];
    fixture
        .store
        .set_leaves(&refresh_leaves, &[], refresh_start)
        .await
        .unwrap();

    let all_leaves = fixture.store.get_leaves().await.unwrap();
    assert!(
        all_leaves.reserved_for_payment.is_empty(),
        "Stale reservation should be cleaned up"
    );
    assert_eq!(
        all_leaves.available.len(),
        2,
        "Previously reserved leaf should be available again"
    );
}

#[tokio::test]
#[allow(clippy::arithmetic_side_effects)]
async fn test_concurrent_reserve_and_finalize() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let store = Arc::new(fixture.store);

    let mut leaves = Vec::new();
    for i in 0..50 {
        leaves.push(create_test_tree_node(&format!("node{i}"), 10));
    }
    store.add_leaves(&leaves).await.unwrap();

    let mut join_set = tokio::task::JoinSet::new();
    for i in 0..10 {
        let store_clone = Arc::clone(&store);
        join_set.spawn(async move {
            let result = store_clone
                .try_reserve_leaves(
                    Some(&TargetAmounts::new_amount_and_fee(10, None)),
                    true,
                    ReservationPurpose::Payment,
                )
                .await;

            match result {
                Ok(ReserveResult::Success(reservation)) => store_clone
                    .finalize_reservation(&reservation.id, None)
                    .await
                    .map(|()| (i, "reserved and finalized")),
                Ok(ReserveResult::InsufficientFunds) => Ok((i, "insufficient funds")),
                Ok(ReserveResult::WaitForPending { .. }) => Ok((i, "wait for pending")),
                Err(e) => Err(e),
            }
        });
    }

    let mut successes = 0;
    let timeout = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok(Ok((i, msg))) => {
                    tracing::info!("Task {i}: {msg}");
                    if msg.contains("finalized") {
                        successes += 1;
                    }
                }
                Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                Err(e) => panic!("Task panicked: {e:?}"),
            }
        }
        successes
    })
    .await
    .expect("Test timed out - possible deadlock");

    assert!(timeout > 0, "Expected at least one successful reservation");
}

#[tokio::test]
async fn test_finalize_reservation_blocked_by_write_lock() {
    // Regression: `finalize_reservation` must acquire the same named lock
    // as `set_leaves` to serialize them. Without the lock, a concurrent
    // set_leaves could read the spent_leaves snapshot before finalize
    // commits, then upsert the just-spent leaf back as Available.
    //
    // We assert the lock is acquired by holding it manually on a separate
    // connection and verifying that finalize blocks until we release.
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let leaf = create_test_tree_node("locked_leaf", 100);
    fixture
        .store
        .add_leaves(std::slice::from_ref(&leaf))
        .await
        .unwrap();
    let reservation = reserve_leaves(
        &fixture.store,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Payment,
    )
    .await
    .unwrap();

    // Hold the per-tenant named lock on a separate connection so finalize
    // must wait. Must use the same lock name as `acquire_write_lock`.
    let lock_name = fixture.store.lock_name.clone();
    let mut holder = fixture.store.pool.get_conn().await.unwrap();
    let acquired: Option<i64> = holder
        .exec_first(
            "SELECT GET_LOCK(?, ?)",
            (lock_name.as_str(), WRITE_LOCK_TIMEOUT_SECS),
        )
        .await
        .unwrap();
    assert_eq!(acquired, Some(1), "holder failed to acquire the lock");

    let store = Arc::new(fixture.store);
    let store_for_task = store.clone();
    let res_id = reservation.id.clone();
    let finalize_task =
        tokio::spawn(async move { store_for_task.finalize_reservation(&res_id, None).await });

    // Without the fix, finalize would complete almost instantly. With it,
    // it must wait for the held lock.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !finalize_task.is_finished(),
        "finalize_reservation completed while named lock was held: \
         the lock is not being acquired"
    );

    // Release the lock: finalize should complete shortly.
    holder
        .exec_drop("SELECT RELEASE_LOCK(?)", (lock_name.as_str(),))
        .await
        .unwrap();
    drop(holder);

    tokio::time::timeout(std::time::Duration::from_secs(5), finalize_task)
        .await
        .expect("finalize_reservation did not complete after lock released")
        .unwrap()
        .unwrap();

    let leaves = store.get_leaves().await.unwrap();
    assert!(
        !leaves
            .available
            .iter()
            .any(|l| l.id.to_string() == "locked_leaf"),
        "Spent leaf should not be Available"
    );
}

#[tokio::test]
async fn test_cancel_reservation_blocked_by_write_lock() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let leaf = create_test_tree_node("locked_leaf", 100);
    fixture
        .store
        .add_leaves(std::slice::from_ref(&leaf))
        .await
        .unwrap();
    let reservation = reserve_leaves(
        &fixture.store,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Payment,
    )
    .await
    .unwrap();

    let lock_name = fixture.store.lock_name.clone();
    let mut holder = fixture.store.pool.get_conn().await.unwrap();
    let acquired: Option<i64> = holder
        .exec_first(
            "SELECT GET_LOCK(?, ?)",
            (lock_name.as_str(), WRITE_LOCK_TIMEOUT_SECS),
        )
        .await
        .unwrap();
    assert_eq!(acquired, Some(1), "holder failed to acquire the lock");

    let store = Arc::new(fixture.store);
    let store_for_task = store.clone();
    let res_id = reservation.id.clone();
    let leaves_to_keep = reservation.leaves.clone();
    let cancel_task = tokio::spawn(async move {
        store_for_task
            .cancel_reservation(&res_id, &leaves_to_keep)
            .await
    });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !cancel_task.is_finished(),
        "cancel_reservation completed while named lock was held: \
         the lock is not being acquired"
    );

    holder
        .exec_drop("SELECT RELEASE_LOCK(?)", (lock_name.as_str(),))
        .await
        .unwrap();
    drop(holder);

    tokio::time::timeout(std::time::Duration::from_secs(5), cancel_task)
        .await
        .expect("cancel_reservation did not complete after lock released")
        .unwrap()
        .unwrap();

    let leaves = store.get_leaves().await.unwrap();
    assert!(
        leaves
            .available
            .iter()
            .any(|l| l.id.to_string() == "locked_leaf"),
        "Cancelled leaf should be Available again"
    );
}

#[tokio::test]
async fn test_update_reservation_blocked_by_write_lock() {
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let leaf = create_test_tree_node("locked_leaf", 100);
    fixture
        .store
        .add_leaves(std::slice::from_ref(&leaf))
        .await
        .unwrap();
    let reservation = reserve_leaves(
        &fixture.store,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let lock_name = fixture.store.lock_name.clone();
    let mut holder = fixture.store.pool.get_conn().await.unwrap();
    let acquired: Option<i64> = holder
        .exec_first(
            "SELECT GET_LOCK(?, ?)",
            (lock_name.as_str(), WRITE_LOCK_TIMEOUT_SECS),
        )
        .await
        .unwrap();
    assert_eq!(acquired, Some(1), "holder failed to acquire the lock");

    let store = Arc::new(fixture.store);
    let store_for_task = store.clone();
    let res_id = reservation.id.clone();
    let swap_output = create_test_tree_node("swap_output", 100);
    let update_task = tokio::spawn(async move {
        store_for_task
            .update_reservation(&res_id, std::slice::from_ref(&swap_output), &[])
            .await
    });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !update_task.is_finished(),
        "update_reservation completed while named lock was held: \
         the lock is not being acquired"
    );

    holder
        .exec_drop("SELECT RELEASE_LOCK(?)", (lock_name.as_str(),))
        .await
        .unwrap();
    drop(holder);

    tokio::time::timeout(std::time::Duration::from_secs(5), update_task)
        .await
        .expect("update_reservation did not complete after lock released")
        .unwrap()
        .unwrap();

    let leaves = store.get_leaves().await.unwrap();
    assert!(
        leaves
            .reserved_for_swap
            .iter()
            .any(|l| l.id.to_string() == "swap_output"),
        "Swap output should be reserved"
    );
}

#[tokio::test]
async fn test_fresh_reservation_not_cleaned_up() {
    // Test that fresh (non-stale) reservations are NOT cleaned up during set_leaves
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let leaves = vec![
        create_test_tree_node("node1", 100),
        create_test_tree_node("node2", 200),
    ];
    fixture.store.add_leaves(&leaves).await.unwrap();

    // Create a reservation (this will have a fresh created_at timestamp)
    let _reservation = reserve_leaves(
        &fixture.store,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Payment,
    )
    .await
    .unwrap();

    // Verify the reservation exists
    let all_leaves = fixture.store.get_leaves().await.unwrap();
    assert_eq!(all_leaves.reserved_for_payment.len(), 1);

    // Call set_leaves - should NOT clean up fresh reservation
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let refresh_start = fixture.store.now().await.unwrap();
    let refresh_leaves = vec![
        create_test_tree_node("node1", 100),
        create_test_tree_node("node2", 200),
    ];
    fixture
        .store
        .set_leaves(&refresh_leaves, &[], refresh_start)
        .await
        .unwrap();

    // Verify the fresh reservation was NOT cleaned up
    let all_leaves = fixture.store.get_leaves().await.unwrap();
    assert_eq!(
        all_leaves.reserved_for_payment.len(),
        1,
        "Fresh reservation should NOT be cleaned up"
    );
    assert_eq!(all_leaves.available.len(), 1);
}

#[tokio::test]
async fn test_stale_swap_reservation_does_not_block_set_leaves() {
    // Regression test: a stale Swap reservation must be cleaned up before
    // has_active_swap is evaluated, otherwise the reservation pins itself in
    // place: set_leaves early-returns on has_active_swap, never reaches the
    // cleanup, and the wallet's leaf set freezes at the snapshot when the swap
    // started.
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let leaves = vec![
        create_test_tree_node("node1", 100),
        create_test_tree_node("node2", 200),
    ];
    fixture.store.add_leaves(&leaves).await.unwrap();

    let reservation = reserve_leaves(
        &fixture.store,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let all_leaves = fixture.store.get_leaves().await.unwrap();
    assert_eq!(all_leaves.reserved_for_swap.len(), 1);
    assert_eq!(all_leaves.available.len(), 1);

    // Backdate the swap reservation past the 5-minute timeout.
    let mut conn = fixture.store.pool.get_conn().await.unwrap();
    conn.exec_drop(
        "UPDATE brz_tree_reservations SET created_at = DATE_SUB(UTC_TIMESTAMP(6), INTERVAL 10 MINUTE) WHERE id = ?",
        (&reservation.id,),
    )
    .await
    .unwrap();
    drop(conn);

    // set_leaves brings fresh data from the operator that includes both leaves
    // plus a new one. Pre-fix: skipped on has_active_swap, the new leaf is lost
    // and the reservation lingers forever. Post-fix: cleanup runs first, the
    // stale reservation is dropped, has_active_swap is false, set_leaves applies.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let refresh_start = fixture.store.now().await.unwrap();
    let refresh_leaves = vec![
        create_test_tree_node("node1", 100),
        create_test_tree_node("node2", 200),
        create_test_tree_node("node3", 300),
    ];
    fixture
        .store
        .set_leaves(&refresh_leaves, &[], refresh_start)
        .await
        .unwrap();

    let all_leaves = fixture.store.get_leaves().await.unwrap();
    assert!(
        all_leaves.reserved_for_swap.is_empty(),
        "Stale swap reservation should be cleaned up"
    );
    assert_eq!(
        all_leaves.available.len(),
        3,
        "set_leaves should have proceeded and applied the operator's view (3 leaves)"
    );
    assert!(
        all_leaves
            .available
            .iter()
            .any(|l| l.id.to_string() == "node3"),
        "node3 from the refresh should be present"
    );
}

#[tokio::test]
async fn test_concurrent_reserve_cancel_cycle() {
    // Test rapid reserve/cancel cycles don't deadlock
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let store = Arc::new(fixture.store);

    // Add leaves
    let mut leaves = Vec::new();
    for i in 0..20 {
        leaves.push(create_test_tree_node(&format!("node{i}"), 10));
    }
    store.add_leaves(&leaves).await.unwrap();

    // Spawn concurrent reserve/cancel cycles using JoinSet
    let mut join_set = tokio::task::JoinSet::new();
    for i in 0..5 {
        let store_clone = Arc::clone(&store);
        join_set.spawn(async move {
            for cycle in 0..3 {
                let result = store_clone
                    .try_reserve_leaves(
                        Some(&TargetAmounts::new_amount_and_fee(10, None)),
                        true,
                        ReservationPurpose::Payment,
                    )
                    .await?;

                if let ReserveResult::Success(reservation) = result {
                    store_clone
                        .cancel_reservation(&reservation.id, &reservation.leaves)
                        .await?;
                }
                tracing::debug!("Task {i} cycle {cycle} complete");
            }
            Ok::<_, TreeServiceError>((i, "completed cycles"))
        });
    }

    // Wait for all with global timeout
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok(Ok((i, msg))) => tracing::info!("Task {i}: {msg}"),
                Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                Err(e) => panic!("Task panicked: {e:?}"),
            }
        }
    })
    .await
    .expect("Test timed out - possible deadlock");
}

#[tokio::test]
async fn test_concurrent_set_leaves_and_reserve() {
    // Test that concurrent set_leaves and reserve operations don't deadlock
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let store = Arc::new(fixture.store);

    // Add initial leaves
    let mut leaves = Vec::new();
    for i in 0..50 {
        leaves.push(create_test_tree_node(&format!("node{i}"), 10));
    }
    store.add_leaves(&leaves).await.unwrap();

    // Small delay to ensure leaves are added
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // Spawn concurrent operations using JoinSet
    let mut join_set = tokio::task::JoinSet::new();

    // Spawn set_leaves tasks
    for i in 0..2 {
        let store_clone = Arc::clone(&store);
        join_set.spawn(async move {
            let refresh_start = store_clone.now().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;

            let mut new_leaves = Vec::new();
            for j in 0..50 {
                new_leaves.push(create_test_tree_node(&format!("node{j}"), 10));
            }

            store_clone
                .set_leaves(&new_leaves, &[], refresh_start)
                .await
                .map(|()| (i, "set_leaves complete"))
        });
    }

    // Spawn reserve tasks
    for i in 0..5 {
        let store_clone = Arc::clone(&store);
        join_set.spawn(async move {
            let result = store_clone
                .try_reserve_leaves(
                    Some(&TargetAmounts::new_amount_and_fee(10, None)),
                    true,
                    ReservationPurpose::Payment,
                )
                .await;

            match result {
                Ok(ReserveResult::Success(reservation)) => {
                    store_clone
                        .cancel_reservation(&reservation.id, &reservation.leaves)
                        .await?;
                    Ok((100 + i, "reserve success"))
                }
                Ok(_) => Ok((100 + i, "no leaves available")),
                Err(e) => Err(e),
            }
        });
    }

    // Wait for all with global timeout
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok(Ok((i, msg))) => tracing::info!("Task {i}: {msg}"),
                Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                Err(e) => panic!("Task panicked: {e:?}"),
            }
        }
    })
    .await
    .expect("Test timed out - possible deadlock");
}

#[tokio::test]
#[allow(clippy::arithmetic_side_effects)]
async fn test_high_concurrency_reserve_finalize() {
    // Stress test: 50 concurrent payment-like operations (reserve -> finalize)
    // This simulates the parallel_perf benchmark scenario.
    let fixture = MysqlTreeStoreTestFixture::new().await;
    let store = Arc::new(fixture.store);

    // Add many small leaves
    let mut leaves = Vec::new();
    for i in 0..200 {
        leaves.push(create_test_tree_node(&format!("leaf{i}"), 1));
    }
    store.add_leaves(&leaves).await.unwrap();

    // Spawn 50 concurrent reserve->finalize operations
    let start_time = std::time::Instant::now();
    let mut join_set: tokio::task::JoinSet<Result<(i32, &'static str), TreeServiceError>> =
        tokio::task::JoinSet::new();
    for i in 0..50 {
        let store_clone = Arc::clone(&store);
        join_set.spawn(async move {
            // Reserve 1 sat
            let result = store_clone
                .try_reserve_leaves(
                    Some(&TargetAmounts::new_amount_and_fee(1, None)),
                    true,
                    ReservationPurpose::Payment,
                )
                .await?;

            match result {
                ReserveResult::Success(reservation) => {
                    // Finalize immediately (simulating successful payment)
                    store_clone
                        .finalize_reservation(&reservation.id, None)
                        .await?;
                    Ok((i, "success"))
                }
                ReserveResult::InsufficientFunds => Ok((i, "insufficient")),
                ReserveResult::WaitForPending { .. } => Ok((i, "wait_pending")),
            }
        });
    }

    // Wait for all with timeout
    let mut successes = 0;
    let mut insufficient = 0;
    let timeout_result = tokio::time::timeout(std::time::Duration::from_secs(2 * 60), async {
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok(Ok((i, status))) => {
                    tracing::debug!("Task {i}: {status}");
                    if status == "success" {
                        successes += 1;
                    } else if status == "insufficient" {
                        insufficient += 1;
                    }
                }
                Ok(Err(e)) => panic!("Task failed with error: {e:?}"),
                Err(e) => panic!("Task panicked: {e:?}"),
            }
        }
        (successes, insufficient)
    })
    .await
    .expect("Test timed out after 120s - possible deadlock");

    let elapsed = start_time.elapsed();
    eprintln!(
        "50 concurrent reserve+finalize completed in {:?} ({} successes, {} insufficient)",
        elapsed, timeout_result.0, timeout_result.1
    );

    // With 200 leaves and 50 concurrent requests for 1 sat each,
    // we should have at least some successes
    assert!(
        timeout_result.0 > 0,
        "Expected at least one successful reservation"
    );
}

// ==================== Multi-tenant isolation ====================

/// A second 33-byte test identity (must differ from `TEST_IDENTITY`).
const TEST_IDENTITY_B: [u8; 33] = [
    0x03, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
    0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf,
    0xc0,
];

/// Two `MysqlTreeStore` instances with distinct identities sharing one
/// connection pool / DB. The container must be kept alive for the test.
struct TwoTenantTreeFixture {
    a: MysqlTreeStore,
    b: MysqlTreeStore,
    #[allow(dead_code)]
    container: ContainerAsync<Mysql>,
}

impl TwoTenantTreeFixture {
    async fn new() -> Self {
        let container = Mysql::default()
            .start()
            .await
            .expect("Failed to start MySQL container");

        let host_port = container
            .get_host_port_ipv4(3306)
            .await
            .expect("Failed to get host port");

        let connection_string = format!("mysql://root@127.0.0.1:{host_port}/test");

        let config = MysqlStorageConfig::with_defaults(connection_string);
        let pool = create_pool(&config).expect("Failed to create pool");

        let a = MysqlTreeStore::from_pool(
            pool.clone(),
            &TEST_IDENTITY,
            true,
            MysqlForeignKeyMode::default(),
        )
        .await
        .expect("Failed to create tenant A");
        let b =
            MysqlTreeStore::from_pool(pool, &TEST_IDENTITY_B, true, MysqlForeignKeyMode::default())
                .await
                .expect("Failed to create tenant B");

        Self { a, b, container }
    }
}

/// End-to-end isolation: every `TreeStore` method must keep tenants A and B
/// from observing each other's data. Exercises leaves, reservations, the
/// finalize→spent path, and the per-tenant swap-status row, asserting that
/// writes by A are invisible to B (and vice versa). Uses identical leaf
/// IDs across tenants to also confirm the composite primary keys land.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_two_tenant_isolation() {
    let fx = TwoTenantTreeFixture::new().await;

    // --- add_leaves: same IDs, different per-tenant values ---
    let leaves_a = vec![
        create_test_tree_node("shared_leaf_1", 100),
        create_test_tree_node("shared_leaf_2", 200),
    ];
    let leaves_b = vec![
        create_test_tree_node("shared_leaf_1", 1_000),
        create_test_tree_node("shared_leaf_2", 2_000),
        create_test_tree_node("only_b_leaf", 500),
    ];
    fx.a.add_leaves(&leaves_a).await.unwrap();
    fx.b.add_leaves(&leaves_b).await.unwrap();

    let view_a = fx.a.get_leaves().await.unwrap();
    let view_b = fx.b.get_leaves().await.unwrap();
    assert_eq!(view_a.available.len(), 2, "A sees its 2 leaves");
    assert_eq!(view_b.available.len(), 3, "B sees its 3 leaves");
    assert!(
        !view_a
            .available
            .iter()
            .any(|l| l.id.to_string() == "only_b_leaf")
    );
    assert_eq!(
        view_a.available.iter().map(|l| l.value).sum::<u64>(),
        300,
        "A's total reflects A's amounts only"
    );
    assert_eq!(
        view_b.available.iter().map(|l| l.value).sum::<u64>(),
        3_500,
        "B's total reflects B's amounts only"
    );

    assert_eq!(fx.a.get_available_balance().await.unwrap(), 300);
    assert_eq!(fx.b.get_available_balance().await.unwrap(), 3_500);

    // --- reserve_leaves on A must not consume B's leaves ---
    let res_a = shared_tests::reserve_leaves(
        &fx.a,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        true,
        ReservationPurpose::Payment,
    )
    .await
    .unwrap();
    assert_eq!(res_a.leaves.len(), 1);

    let view_b = fx.b.get_leaves().await.unwrap();
    assert!(view_b.reserved_for_payment.is_empty());
    assert_eq!(view_b.available.len(), 3);
    assert_eq!(fx.b.get_available_balance().await.unwrap(), 3_500);

    let view_a = fx.a.get_leaves().await.unwrap();
    assert_eq!(view_a.reserved_for_payment.len(), 1);
    assert_eq!(view_a.available.len(), 1);

    // --- finalize on A (spent marker) does not touch B's identical-ID leaf ---
    fx.a.finalize_reservation(&res_a.id, None).await.unwrap();

    let view_a = fx.a.get_leaves().await.unwrap();
    assert!(
        !view_a
            .available
            .iter()
            .any(|l| l.id.to_string() == "shared_leaf_1")
    );
    let view_b = fx.b.get_leaves().await.unwrap();
    assert!(
        view_b
            .available
            .iter()
            .any(|l| l.id.to_string() == "shared_leaf_1"),
        "B's shared_leaf_1 must survive A's finalize"
    );

    // --- set_leaves on A must not touch B's data ---
    let refresh_start = fx.a.now().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let refresh_a = vec![create_test_tree_node("a_only_post_refresh", 42)];
    fx.a.set_leaves(&refresh_a, &[], refresh_start)
        .await
        .unwrap();

    let view_a = fx.a.get_leaves().await.unwrap();
    assert_eq!(view_a.available.len(), 1);
    assert_eq!(view_a.available[0].id.to_string(), "a_only_post_refresh");
    let view_b = fx.b.get_leaves().await.unwrap();
    assert_eq!(view_b.available.len(), 3, "B unaffected by A's set_leaves");

    // --- B can perform a swap-finalize without A's swap-status row ever
    // existing (lazy upsert per tenant). B's reservation must not block A. ---
    let res_b_swap = shared_tests::reserve_leaves(
        &fx.b,
        Some(&TargetAmounts::new_amount_and_fee(1_000, None)),
        true,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();
    let view_a = fx.a.get_leaves().await.unwrap();
    assert!(
        view_a.reserved_for_swap.is_empty(),
        "A must not see B's swap reservation"
    );
    let new_b_leaf = create_test_tree_node("b_swap_change", 600);
    fx.b.finalize_reservation(&res_b_swap.id, Some(&[new_b_leaf]))
        .await
        .unwrap();

    let view_a = fx.a.get_leaves().await.unwrap();
    assert_eq!(view_a.available.len(), 1);
    assert_eq!(view_a.available[0].id.to_string(), "a_only_post_refresh");
}
