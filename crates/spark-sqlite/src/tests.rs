use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use spark_wallet::tree_store_tests as shared;

use super::*;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique temp path for a test store's files.
fn temp_db_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "spark_sqlite_tree_test_{}_{}.db",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

/// A file-backed store whose database (and WAL sidecars) are removed when the
/// guard drops. Per-operation connections need a real file, so tests cannot use
/// a private `:memory:` database. Derefs to the store so it passes as a
/// `&dyn TreeStore`.
struct TempStore {
    store: SqliteTreeStore,
    path: PathBuf,
}

impl std::ops::Deref for TempStore {
    type Target = SqliteTreeStore;
    fn deref(&self) -> &SqliteTreeStore {
        &self.store
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.path.display()));
        }
    }
}

fn store() -> TempStore {
    let path = temp_db_path();
    let store = SqliteTreeStore::new(path.to_str().unwrap()).unwrap();
    TempStore { store, path }
}

macro_rules! shared_tests {
    ($($name:ident),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() {
                shared::$name(&*store()).await;
            }
        )*
    };
}

shared_tests!(
    // node / exit chain
    test_upsert_and_get_leaf,
    test_get_exit_chains,
    test_get_exit_chain_missing_ancestor,
    test_node_update_in_place,
    test_leaf_reparented_by_renewal,
    test_ancestor_not_returned_as_leaf,
    test_unshared_ancestor_deleted_with_leaf,
    test_shared_ancestor_survives_leaf_deletion,
    test_incomplete_pedigree_still_spendable,
    test_exit_chain_after_swap_update,
    test_exit_chain_after_cancel_reparent,
    test_empty_pedigree_keeps_stored_chain,
    test_stored_chain_replaces_previous,
    test_store_ancestors_backfills_chain,
    test_stored_chain_survives_refresh_and_dies_with_its_leaf,
    test_store_ancestors_does_not_revive_spent_leaf,
    test_store_ancestors_for_absent_leaf,
    test_leaves_missing_exit_chains,
    test_swap_completion_reservation_ids,
    test_swap_completion_finalized_twice,
    test_swap_completion_finalized_after_cancel,
    test_stored_chain_survives_refresh,
    test_reparented_leaf_needs_its_chain_again,
    // add / get leaves
    test_new,
    test_add_leaves,
    test_add_leaves_duplicate_ids,
    test_add_leaves_empty_slice,
    test_add_leaves_clears_missing_from_operators,
    test_missing_from_operators_leaves_are_not_selectable,
    test_missing_from_operators_leaf_not_available,
    test_get_leaves_not_available,
    test_get_leaves_with_status,
    // set_leaves core
    test_set_leaves,
    test_set_leaves_across_chunk_boundary,
    test_set_leaves_replaces_fully,
    test_set_leaves_with_reservations,
    test_set_leaves_preserves_reservations_for_in_flight_swaps,
    test_old_leaves_deleted_by_set_leaves,
    test_add_leaves_not_deleted_by_set_leaves,
    // set_leaves swap guard
    test_set_leaves_skipped_during_active_swap,
    test_set_leaves_skipped_after_swap_completes_during_refresh,
    test_set_leaves_proceeds_after_swap_when_refresh_starts_later,
    test_payment_reservation_does_not_block_set_leaves,
    // spent markers
    test_spent_leaves_not_restored_by_set_leaves,
    test_set_leaves_skips_chains_of_spent_leaves,
    test_spent_ids_cleaned_up_when_no_longer_in_refresh,
    test_spent_marker_lasts_five_minutes,
    test_add_leaves_clears_spent_status,
    test_change_leaves_from_swap_protected,
    test_finalize_with_new_leaves_protected,
    // missing operators
    test_get_leaves_missing_operators_filters_spent,
    test_missing_operators_replaced_on_set_leaves,
    // reserve
    test_reserve_leaves,
    test_reserve_leaves_empty,
    test_reserve_with_none_target_reserves_all,
    test_reserve_skips_non_available_leaves,
    test_non_reservable_leaves,
    test_multiple_reservations,
    test_reservation_ids_are_unique,
    test_reserve_leaves_by_ids,
    test_reserve_leaves_by_ids_preserves_order,
    test_reserve_leaves_by_ids_not_available,
    test_try_select_leaves,
    test_get_verified_leaf_keys,
    // cancel
    test_cancel_reservation,
    test_cancel_reservation_drops_unkept_leaves,
    test_cancel_reservation_drops_all_when_keep_empty,
    test_cancel_reservation_nonexistent,
    test_cancel_reservation_nonexistent_keeps_leaves,
    // finalize
    test_finalize_reservation,
    test_finalize_reservation_nonexistent,
    test_full_payment_cycle,
    // balance buckets
    test_swap_reservation_included_in_balance,
    test_payment_reservation_excluded_from_balance,
    // try_reserve results
    test_try_reserve_success,
    test_try_reserve_insufficient_funds,
    test_try_reserve_wait_for_pending,
    test_try_reserve_fail_immediately_when_insufficient,
    test_try_reserve_min_amount_with_leaves_above_individual_target,
    test_try_reserve_min_amount_exact_denominations_above_individual,
    // notifications
    test_balance_change_notification,
    test_notification_after_swap_with_exact_amount,
    test_notification_on_pending_balance_change,
    // pending
    test_pending_cleared_on_cancel,
    test_pending_cleared_on_finalize,
    // update reservation
    test_update_reservation_basic,
    test_update_reservation_nonexistent,
    test_update_reservation_clears_pending,
    test_update_reservation_preserves_purpose,
    test_finalize_new_leaf_stays_reserved,
    test_update_reservation_change_stays_reserved,
    test_update_reservation_takes_leaf_from_pool,
    test_update_reservation_takes_leaf_from_reservation,
    test_cancel_keeps_leaf_another_reservation_holds,
);

#[tokio::test]
async fn test_model_traces() {
    shared::test_model_traces(&*store()).await;
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    #[test]
    fn store_follows_the_model(
        choices in proptest::collection::vec(proptest::prelude::any::<u32>(), 0..400)
    ) {
        let mut choices = shared::model::RecordedChoices::new(choices);
        let trace = shared::model::generate_trace("random", "", &mut choices, 60);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result =
            runtime.block_on(async { shared::model::replay_trace(&*store(), &trace).await });
        if let Err(e) = result {
            proptest::prop_assert!(false, "{e}\n{}", trace.describe());
        }
    }
}

#[test]
fn test_leaves_with_status_reads_through_indexes() {
    let store = store();
    let conn = store.get_connection().unwrap();
    let mut stmt = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {LEAVES_WITH_STATUS_SQL}"))
        .unwrap();
    let plan: Vec<String> = stmt
        .query_map(
            params![status_json(TreeNodeStatus::OnChain).unwrap()],
            |row| row.get(3),
        )
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.iter().all(|step| !step.starts_with("SCAN")),
        "{plan:?}"
    );
}

// Durability: persisted nodes survive dropping and reopening the database.
#[tokio::test]
async fn test_nodes_persist_across_reopen() {
    let store = store();
    let path_str = store.path.to_str().unwrap().to_string();

    let root = shared::create_test_node_with_parent("root", None, TreeNodeStatus::Available);
    let leaf =
        shared::create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
    store.add_leaves(std::slice::from_ref(&leaf)).await.unwrap();
    store
        .store_ancestors(&[LeafPedigree {
            leaf: leaf.clone(),
            ancestors: vec![root.clone()],
        }])
        .await
        .unwrap();

    let reopened = SqliteTreeStore::new(&path_str).unwrap();
    let pedigrees = reopened
        .get_exit_chains(std::slice::from_ref(&leaf.id))
        .await
        .unwrap();
    assert_eq!(pedigrees[0].leaf.id, leaf.id);
    let ids: Vec<String> = pedigrees[0]
        .ancestors
        .iter()
        .map(|n| n.id.to_string())
        .collect();
    assert_eq!(ids, vec!["root"]);
}

// Sharing: the tree store coexists in the wallet's main database file and does
// not disturb the `user_version` the main storage tracks its own schema with.
#[tokio::test]
async fn test_shares_db_file_without_clobbering_user_version() {
    let path = temp_db_path();
    let path_str = path.to_str().unwrap().to_string();

    // Stand in for the main storage: it owns `user_version` and its own tables.
    {
        let conn = Connection::open(&path_str).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
                 CREATE TABLE main_payments (id TEXT PRIMARY KEY);
                 PRAGMA user_version = 42;",
        )
        .unwrap();
    }

    // The tree store opens the same file and runs its own migrations.
    let store = SqliteTreeStore::new(&path_str).unwrap();
    let leaf = shared::create_test_node_with_parent("leaf", None, TreeNodeStatus::Available);
    store.add_leaves(std::slice::from_ref(&leaf)).await.unwrap();
    assert_eq!(
        store
            .get_exit_chains(std::slice::from_ref(&leaf.id))
            .await
            .unwrap()
            .len(),
        1,
        "the tree store works in the shared file"
    );

    // The main storage's schema version and tables survive, and the tree store
    // tracks its own schema in a separate table.
    let conn = Connection::open(&path_str).unwrap();
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, 42, "main storage's user_version must survive");
    let main_table: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='main_payments'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(main_table, 1, "main storage's tables must survive");
    let tree_version: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM brz_tree_schema_migrations",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(tree_version, i64::try_from(TREE_MIGRATIONS.len()).unwrap());
    drop(conn);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{path_str}-wal"));
    let _ = std::fs::remove_file(format!("{path_str}-shm"));
}
