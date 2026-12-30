use super::*;
use spark_wallet::token_store_tests as shared_tests;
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
fn enforced_foreign_key_mode_includes_token_constraints() {
    let migrations = MysqlTokenStore::migrations(&TEST_IDENTITY, MysqlForeignKeyMode::Enforced);

    assert!(has_add_foreign_key(
        &migrations,
        "brz_fk_token_outputs_metadata"
    ));
    assert!(has_add_foreign_key(
        &migrations,
        "brz_fk_token_outputs_reservation"
    ));
    assert!(has_add_foreign_key(
        &migrations,
        "brz_fk_token_outputs_metadata_user"
    ));
    assert!(has_add_foreign_key(
        &migrations,
        "brz_fk_token_outputs_reservation_user"
    ));
}

#[test]
fn disabled_foreign_key_mode_omits_token_constraints() {
    let migrations = MysqlTokenStore::migrations(&TEST_IDENTITY, MysqlForeignKeyMode::Disabled);

    assert!(!has_any_add_foreign_key(&migrations));
    assert!(migrations.iter().flatten().any(|migration| matches!(
        migration,
        Migration::DropForeignKey {
            name: "brz_fk_token_outputs_metadata",
            table: "brz_token_outputs"
        }
    )));
    assert!(migrations.iter().flatten().any(|migration| matches!(
        migration,
        Migration::DropForeignKey {
            name: "brz_fk_token_outputs_reservation",
            table: "brz_token_outputs"
        }
    )));
}

struct MysqlTokenStoreTestFixture {
    store: MysqlTokenStore,
    #[allow(dead_code)]
    container: ContainerAsync<Mysql>,
}

impl MysqlTokenStoreTestFixture {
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

        let connection_string = format!("mysql://root@127.0.0.1:{host_port}/test");

        let mut config = MysqlStorageConfig::with_defaults(connection_string);
        config.foreign_key_mode = foreign_key_mode;
        let store = MysqlTokenStore::from_config(config, &TEST_IDENTITY)
            .await
            .expect("Failed to create MysqlTokenStore");

        Self { store, container }
    }
}

#[tokio::test]
async fn test_set_tokens_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_new_with_disabled_foreign_key_mode() {
    let fixture =
        MysqlTokenStoreTestFixture::new_with_foreign_key_mode(MysqlForeignKeyMode::Disabled).await;
    assert_eq!(count_token_store_foreign_keys(&fixture).await, 0);
}

/// `Enforced` mode runs both initial-FK adds and the multi-tenant
/// rewrites: the originals (`brz_fk_token_outputs_metadata`,
/// `brz_fk_token_outputs_reservation`) are dropped in migration 2 and
/// replaced by the composite `*_user` variants, so final FK count is 2.
#[tokio::test]
async fn test_new_with_enforced_foreign_key_mode() {
    let fixture =
        MysqlTokenStoreTestFixture::new_with_foreign_key_mode(MysqlForeignKeyMode::Enforced).await;
    assert_eq!(count_token_store_foreign_keys(&fixture).await, 2);
}

async fn count_token_store_foreign_keys(fixture: &MysqlTokenStoreTestFixture) -> u64 {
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
                       'brz_token_metadata',
                       'brz_token_outputs',
                       'brz_token_reservations',
                       'brz_token_spent_outputs',
                       'brz_token_swap_status'
                   )",
        )
        .await
        .expect("Failed to count token store foreign keys");
    count.expect("count_token_store_foreign_keys returned NULL")
}

#[tokio::test]
async fn test_get_token_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_get_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_insert_token_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_insert_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_select_token_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_select_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_by_outpoints() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_by_outpoints(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_rolls_back_on_shortfall() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_rolls_back_on_shortfall(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_rolls_back_on_first_token() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_rolls_back_on_first_token(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_rolls_back_on_unknown_token() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_rolls_back_on_unknown_token(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_cancel_restores_every_token() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_cancel_restores_every_token(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_finalize_spends_every_token() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_finalize_spends_every_token(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_by_outpoints_rolls_back_on_missing() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_by_outpoints_rolls_back_on_missing(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_by_outpoints_spans_tokens() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_by_outpoints_spans_tokens(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_finalize() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_finalize(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_swap_marks_spent_and_tracks_completion() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_finalize_swap_marks_spent_and_tracks_completion(&fixture.store).await;
}

#[tokio::test]
async fn test_get_token_balances_includes_zero_spendable() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_get_token_balances_includes_zero_spendable(&fixture.store).await;
}

// ---- newly wired shared tests, parity with spark-postgres ----

#[tokio::test]
async fn test_cancel_nonexistent_reservation() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_cancel_nonexistent_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_nonexistent_reservation() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_finalize_nonexistent_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_get_token_outputs_none_found() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_get_token_outputs_none_found(&fixture.store).await;
}

#[tokio::test]
async fn test_update_token_outputs_skips_reserved_output() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_update_token_outputs_skips_reserved_output(&fixture.store).await;
}

#[tokio::test]
async fn test_update_token_outputs_skips_spent_output() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_update_token_outputs_skips_spent_output(&fixture.store).await;
}

#[tokio::test]
async fn test_remove_token_outputs_by_prev_tx_ref() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_remove_token_outputs_by_prev_tx_ref(&fixture.store).await;
}

#[tokio::test]
async fn test_remove_token_outputs_prevents_refresh_re_add() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_remove_token_outputs_prevents_refresh_re_add(&fixture.store).await;
}

#[tokio::test]
async fn test_insert_outputs_preserved_by_set_tokens_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_insert_outputs_preserved_by_set_tokens_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_mixed_reservation_purposes_balance() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_mixed_reservation_purposes_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_multiple_parallel_reservations() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_multiple_parallel_reservations(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_all_available_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_all_available_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_exact_amount_match() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_exact_amount_match(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_for_payment_affects_balance() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_for_payment_affects_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_for_swap_does_not_affect_balance() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_for_swap_does_not_affect_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_insufficient_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_insufficient_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_largest_first() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_largest_first(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_more_than_available() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_more_than_available(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_smallest_first() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_smallest_first(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_zero_rejected() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_zero_rejected(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_multiple_outputs_combination() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_multiple_outputs_combination(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_nonexistent_token() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_nonexistent_token(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_single_large_output() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_single_large_output(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_cancel() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_cancel(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_set_add_output() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_set_add_output(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_set_remove_reserved_output() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_set_remove_reserved_output(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_selection_strategy_largest_first() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_selection_strategy_largest_first(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_selection_strategy_smallest_first() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_selection_strategy_smallest_first(&fixture.store)
        .await;
}

#[tokio::test]
async fn test_reserve_with_preferred_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_with_preferred_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_with_preferred_outputs_insufficient() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_with_preferred_outputs_insufficient(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_zero_amount() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_zero_amount(&fixture.store).await;
}

#[tokio::test]
async fn test_set_reconciles_reservation_with_empty_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_set_reconciles_reservation_with_empty_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_set_removes_all_tokens() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_set_removes_all_tokens(&fixture.store).await;
}

#[tokio::test]
async fn test_set_tokens_outputs_skipped_after_swap_completes_during_refresh() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs_skipped_after_swap_completes_during_refresh(
        &fixture.store,
    )
    .await;
}

#[tokio::test]
async fn test_set_tokens_outputs_skipped_during_active_swap() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs_skipped_during_active_swap(&fixture.store).await;
}

#[tokio::test]
async fn test_set_tokens_outputs_with_update() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs_with_update(&fixture.store).await;
}

#[tokio::test]
async fn test_spent_outputs_not_restored_by_set_tokens_outputs() {
    let fixture = MysqlTokenStoreTestFixture::new().await;
    shared_tests::test_spent_outputs_not_restored_by_set_tokens_outputs(&fixture.store).await;
}

// ==================== `MySQL`-Specific Tests ====================

#[tokio::test]
async fn test_finalize_reservation_blocked_by_write_lock() {
    // Regression: `finalize_reservation` must acquire the same named lock
    // as `set_tokens_outputs` so they serialize. Otherwise a concurrent
    // set_tokens_outputs could read the spent_outputs snapshot before our
    // marker commits and re-insert the just-spent output as Available.
    let fixture = MysqlTokenStoreTestFixture::new().await;

    let token_outputs = shared_tests::create_token_outputs(1, vec![100, 200]);
    fixture
        .store
        .set_tokens_outputs(
            &token_outputs,
            shared_tests::future_refresh_start(&fixture.store).await,
        )
        .await
        .unwrap();
    let reservation = fixture
        .store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            TokenReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();

    // Hold the per-tenant named lock on a separate connection.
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
        tokio::spawn(async move { store_for_task.finalize_reservation(&res_id).await });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !finalize_task.is_finished(),
        "finalize_reservation completed while named lock was held: \
         the lock is not being acquired"
    );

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
}

#[tokio::test]
async fn test_stale_swap_reservation_does_not_block_set_tokens_outputs() {
    // Regression test mirroring the tree store fix: a stale Swap reservation
    // must be cleaned up before has_active_swap is evaluated, otherwise the
    // reservation pins itself in place and the local token-output set freezes.
    let fixture = MysqlTokenStoreTestFixture::new().await;
    let token1 = shared_tests::create_token_outputs(1, vec![100, 200]);
    fixture
        .store
        .set_tokens_outputs(
            &token1,
            shared_tests::future_refresh_start(&fixture.store).await,
        )
        .await
        .unwrap();

    let reservation = fixture
        .store
        .reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            TokenReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();

    let stored = fixture
        .store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert!(!stored.reserved_for_swap.is_empty());

    // Backdate the swap reservation past the 5-minute timeout.
    let mut conn = fixture.store.pool.get_conn().await.unwrap();
    conn.exec_drop(
        "UPDATE brz_token_reservations SET created_at = DATE_SUB(UTC_TIMESTAMP(6), INTERVAL 10 MINUTE) WHERE id = ?",
        (&reservation.id,),
    )
    .await
    .unwrap();
    drop(conn);

    // set_tokens_outputs brings fresh data including a new output. Pre-fix:
    // skipped on has_active_swap, the new output is dropped and the reservation
    // lingers forever. Post-fix: cleanup runs first, the stale reservation is
    // dropped, has_active_swap is false, set_tokens_outputs applies.
    let token1_refresh = shared_tests::create_token_outputs(1, vec![100, 200, 300]);
    fixture
        .store
        .set_tokens_outputs(
            &token1_refresh,
            shared_tests::future_refresh_start(&fixture.store).await,
        )
        .await
        .unwrap();

    let stored = fixture
        .store
        .get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
        .await
        .unwrap();
    assert!(
        stored.reserved_for_swap.is_empty(),
        "Stale swap reservation should be cleaned up"
    );
    assert_eq!(
        stored.available.len(),
        3,
        "set_tokens_outputs should have proceeded and applied the operator's view (3 outputs)"
    );
    assert!(
        stored
            .available
            .iter()
            .any(|o| o.output.token_amount == 300),
        "the 300-amount output from the refresh should be present"
    );
}

// ==================== Multi-tenant isolation ====================

/// A second 33-byte test identity (must differ from `TEST_IDENTITY`).
const TEST_IDENTITY_B: [u8; 33] = [
    0x03, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
    0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf,
    0xc0,
];

/// Two `MysqlTokenStore` instances with distinct identities sharing one
/// connection pool / DB. The container must be kept alive for the test.
struct TwoTenantTokenFixture {
    a: MysqlTokenStore,
    b: MysqlTokenStore,
    #[allow(dead_code)]
    container: ContainerAsync<Mysql>,
}

impl TwoTenantTokenFixture {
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

        let a = MysqlTokenStore::from_pool(
            pool.clone(),
            &TEST_IDENTITY,
            true,
            MysqlForeignKeyMode::default(),
        )
        .await
        .expect("Failed to create tenant A");
        let b = MysqlTokenStore::from_pool(
            pool,
            &TEST_IDENTITY_B,
            true,
            MysqlForeignKeyMode::default(),
        )
        .await
        .expect("Failed to create tenant B");

        Self { a, b, container }
    }
}

/// End-to-end isolation: every `TokenOutputStore` method must keep tenants
/// A and B from observing each other's data. Critically, `brz_token_metadata`
/// is per-tenant: both tenants seeding the same `identifier` ("token-1")
/// must coexist without collision and without leaking each other's
/// balances.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
async fn test_two_tenant_isolation() {
    let fx = TwoTenantTokenFixture::new().await;

    let a_token1 = shared_tests::create_token_outputs(1, vec![100, 200]);
    let b_token1 = shared_tests::create_token_outputs(1, vec![500, 1_000, 2_000]);
    let b_only_token2 = shared_tests::create_token_outputs(2, vec![777]);
    // B holds two tokens; a single multi-token set carries both.
    let b_tokens = TokenOutputs {
        metadata: [b_token1.metadata, b_only_token2.metadata].concat(),
        outputs: [b_token1.outputs, b_only_token2.outputs].concat(),
    };

    fx.a.set_tokens_outputs(&a_token1, shared_tests::future_refresh_start(&fx.a).await)
        .await
        .unwrap();
    fx.b.set_tokens_outputs(&b_tokens, shared_tests::future_refresh_start(&fx.b).await)
        .await
        .unwrap();

    let listed_a = fx.a.list_tokens_outputs().await.unwrap();
    let listed_b = fx.b.list_tokens_outputs().await.unwrap();
    assert_eq!(listed_a.len(), 1, "A only sees its own token");
    assert_eq!(listed_b.len(), 2, "B sees its two tokens");
    assert!(
        !listed_a.iter().any(|t| t.metadata.identifier == "token-2"),
        "A must not see B's token-2 (no zero-balance leakage)"
    );
    assert_eq!(listed_a[0].available.len(), 2, "A has 2 outputs of token-1");
    let listed_b_t1 = listed_b
        .iter()
        .find(|t| t.metadata.identifier == "token-1")
        .unwrap();
    assert_eq!(listed_b_t1.available.len(), 3, "B has 3 outputs of token-1");

    let bal_a = fx.a.get_token_balances().await.unwrap();
    let bal_b = fx.b.get_token_balances().await.unwrap();
    assert_eq!(bal_a.len(), 1);
    assert_eq!(bal_a[0].0.identifier, "token-1");
    assert_eq!(bal_a[0].1, 300, "A's token-1 balance is just A's outputs");
    let bal_b_map: HashMap<String, u128> =
        bal_b.into_iter().map(|(m, v)| (m.identifier, v)).collect();
    assert_eq!(bal_b_map.get("token-1"), Some(&3_500));
    assert_eq!(bal_b_map.get("token-2"), Some(&777));

    let got_a =
        fx.a.get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
            .await
            .unwrap();
    assert_eq!(got_a.available.len(), 2);

    let got_a_t2 =
        fx.a.get_token_outputs(GetTokenOutputsFilter::Identifier("token-2"))
            .await;
    assert!(
        matches!(got_a_t2, Err(TokenOutputServiceError::Generic(_))),
        "A must not be able to read B's token-2 metadata"
    );

    let res_a =
        fx.a.reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(100))],
            TokenReservationPurpose::Payment,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!res_a.token_outputs.outputs.is_empty());

    let view_b = fx.b.list_tokens_outputs().await.unwrap();
    let view_b_t1 = view_b
        .iter()
        .find(|t| t.metadata.identifier == "token-1")
        .unwrap();
    assert!(
        view_b_t1.reserved_for_payment.is_empty(),
        "B must not see A's reservation"
    );
    assert_eq!(view_b_t1.available.len(), 3);

    let res_a_t2 =
        fx.a.reserve_token_outputs(
            &[("token-2".to_string(), ReservationTarget::MinTotalValue(100))],
            TokenReservationPurpose::Payment,
            None,
            None,
        )
        .await;
    assert!(
        res_a_t2.is_err(),
        "A must not be able to reserve from B's token-2"
    );

    fx.a.finalize_reservation(&res_a.id).await.unwrap();
    let view_b = fx.b.list_tokens_outputs().await.unwrap();
    let view_b_t1 = view_b
        .iter()
        .find(|t| t.metadata.identifier == "token-1")
        .unwrap();
    assert_eq!(view_b_t1.available.len(), 3, "B's outputs untouched");
    assert_eq!(fx.b.get_token_balances().await.unwrap().len(), 2);

    // swap-status row is per tenant.
    let res_b_swap =
        fx.b.reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(500))],
            TokenReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();
    let listed_a = fx.a.list_tokens_outputs().await.unwrap();
    assert!(
        listed_a.iter().all(|t| t.reserved_for_swap.is_empty()),
        "A must not see B's swap reservation"
    );
    fx.b.finalize_reservation(&res_b_swap.id).await.unwrap();

    // update_token_outputs on A only inserts into A's namespace. Use
    // identifier_no=2 so the metadata identifier ("token-2") collides
    // with B's existing entry: both tenants must end up with their own
    // row.
    let a_token2 = shared_tests::create_token_outputs(2, vec![999]);
    fx.a.update_token_outputs(&[], &a_token2).await.unwrap();

    let bal_a = fx.a.get_token_balances().await.unwrap();
    let bal_a_t2 = bal_a
        .iter()
        .find(|(m, _)| m.identifier == "token-2")
        .expect("A should now have its own token-2");
    assert_eq!(bal_a_t2.1, 999, "A's token-2 balance is A's output only");

    let bal_b = fx.b.get_token_balances().await.unwrap();
    let bal_b_t2 = bal_b
        .iter()
        .find(|(m, _)| m.identifier == "token-2")
        .expect("B's token-2 still present");
    assert_eq!(
        bal_b_t2.1, 777,
        "B's token-2 balance unchanged by A's insert"
    );
}
