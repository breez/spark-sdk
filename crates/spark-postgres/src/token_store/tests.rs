use super::*;
use spark_wallet::token_store_tests as shared_tests;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;

/// Fixed 33-byte test identity. Tests run in their own ephemeral container,
/// so a single shared identity is fine: the schema still gets exercised.
const TEST_IDENTITY: [u8; 33] = [
    0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x20,
];

/// Helper struct that holds the container and store together.
/// The container must be kept alive for the duration of the test.
struct PostgresTokenStoreTestFixture {
    store: PostgresTokenStore,
    #[allow(dead_code)]
    container: ContainerAsync<Postgres>,
}

impl PostgresTokenStoreTestFixture {
    async fn new() -> Self {
        let container = Postgres::default()
            .start()
            .await
            .expect("Failed to start PostgreSQL container");

        let host_port = container
            .get_host_port_ipv4(5432)
            .await
            .expect("Failed to get host port");

        let connection_string = format!(
            "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
        );

        let store = PostgresTokenStore::from_config(
            PostgresStorageConfig::with_defaults(connection_string),
            &TEST_IDENTITY,
        )
        .await
        .expect("Failed to create PostgresTokenStore");

        Self { store, container }
    }
}

// ==================== Shared tests ====================

#[tokio::test]
async fn test_set_tokens_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_get_token_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_get_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_set_tokens_outputs_with_update() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs_with_update(&fixture.store).await;
}

#[tokio::test]
async fn test_insert_token_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_insert_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_select_token_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_select_token_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_by_outpoints() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_by_outpoints(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_rolls_back_on_shortfall() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_rolls_back_on_shortfall(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_rolls_back_on_first_token() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_rolls_back_on_first_token(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_rolls_back_on_unknown_token() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_rolls_back_on_unknown_token(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_cancel_restores_every_token() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_cancel_restores_every_token(&fixture.store).await;
}

#[tokio::test]
async fn test_multi_token_reservation_finalize_spends_every_token() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_multi_token_reservation_finalize_spends_every_token(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_by_outpoints_rolls_back_on_missing() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_by_outpoints_rolls_back_on_missing(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_by_outpoints_spans_tokens() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_by_outpoints_spans_tokens(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_cancel() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_cancel(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_finalize() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_finalize(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_set_add_output() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_set_add_output(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_and_set_remove_reserved_output() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_and_set_remove_reserved_output(&fixture.store).await;
}

#[tokio::test]
async fn test_multiple_parallel_reservations() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_multiple_parallel_reservations(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_with_preferred_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_with_preferred_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_insufficient_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_insufficient_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_nonexistent_token() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_nonexistent_token(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_exact_amount_match() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_exact_amount_match(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_multiple_outputs_combination() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_multiple_outputs_combination(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_all_available_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_all_available_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_with_preferred_outputs_insufficient() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_with_preferred_outputs_insufficient(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_zero_amount() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_zero_amount(&fixture.store).await;
}

#[tokio::test]
async fn test_cancel_nonexistent_reservation() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_cancel_nonexistent_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_nonexistent_reservation() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_finalize_nonexistent_reservation(&fixture.store).await;
}

#[tokio::test]
async fn test_set_removes_all_tokens() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_set_removes_all_tokens(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_single_large_output() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_single_large_output(&fixture.store).await;
}

#[tokio::test]
async fn test_get_token_outputs_none_found() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_get_token_outputs_none_found(&fixture.store).await;
}

#[tokio::test]
async fn test_set_reconciles_reservation_with_empty_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_set_reconciles_reservation_with_empty_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_token_outputs_selection_strategy_smallest_first() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_selection_strategy_smallest_first(&fixture.store)
        .await;
}

#[tokio::test]
async fn test_reserve_token_outputs_selection_strategy_largest_first() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_token_outputs_selection_strategy_largest_first(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_smallest_first() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_smallest_first(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_largest_first() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_largest_first(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_more_than_available() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_more_than_available(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_max_output_count_zero_rejected() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_max_output_count_zero_rejected(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_for_payment_affects_balance() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_for_payment_affects_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_get_token_balances_includes_zero_spendable() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_get_token_balances_includes_zero_spendable(&fixture.store).await;
}

#[tokio::test]
async fn test_reserve_for_swap_does_not_affect_balance() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_reserve_for_swap_does_not_affect_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_mixed_reservation_purposes_balance() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_mixed_reservation_purposes_balance(&fixture.store).await;
}

#[tokio::test]
async fn test_set_tokens_outputs_skipped_during_active_swap() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs_skipped_during_active_swap(&fixture.store).await;
}

#[tokio::test]
async fn test_set_tokens_outputs_skipped_after_swap_completes_during_refresh() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_set_tokens_outputs_skipped_after_swap_completes_during_refresh(
        &fixture.store,
    )
    .await;
}

#[tokio::test]
async fn test_insert_outputs_preserved_by_set_tokens_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_insert_outputs_preserved_by_set_tokens_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_spent_outputs_not_restored_by_set_tokens_outputs() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_spent_outputs_not_restored_by_set_tokens_outputs(&fixture.store).await;
}

#[tokio::test]
async fn test_finalize_swap_marks_spent_and_tracks_completion() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_finalize_swap_marks_spent_and_tracks_completion(&fixture.store).await;
}

#[tokio::test]
async fn test_update_token_outputs_skips_reserved_output() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_update_token_outputs_skips_reserved_output(&fixture.store).await;
}

#[tokio::test]
async fn test_update_token_outputs_skips_spent_output() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_update_token_outputs_skips_spent_output(&fixture.store).await;
}

#[tokio::test]
async fn test_remove_token_outputs_by_prev_tx_ref() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_remove_token_outputs_by_prev_tx_ref(&fixture.store).await;
}

#[tokio::test]
async fn test_remove_token_outputs_prevents_refresh_re_add() {
    let fixture = PostgresTokenStoreTestFixture::new().await;
    shared_tests::test_remove_token_outputs_prevents_refresh_re_add(&fixture.store).await;
}

#[tokio::test]
async fn test_stale_swap_reservation_does_not_block_set_tokens_outputs() {
    // Regression test mirroring the tree store fix: a stale Swap reservation
    // must be cleaned up before has_active_swap is evaluated, otherwise the
    // reservation pins itself in place and the local token-output set freezes.
    let fixture = PostgresTokenStoreTestFixture::new().await;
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
    let client = fixture.store.pool.get().await.unwrap();
    client
        .execute(
            "UPDATE brz_token_reservations SET created_at = NOW() - INTERVAL '10 minutes' WHERE id = $1",
            &[&reservation.id],
        )
        .await
        .unwrap();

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

#[tokio::test]
async fn test_finalize_reservation_blocked_by_write_lock() {
    // Regression: `finalize_reservation` must acquire the same advisory
    // lock as `set_tokens_outputs` so they serialize. Otherwise a
    // concurrent set_tokens_outputs could read the spent_outputs snapshot
    // before our marker commits and re-insert the just-spent output as
    // Available.
    let fixture = PostgresTokenStoreTestFixture::new().await;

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

    // Hold the token-store write lock on a separate connection. Must use
    // the same key as `acquire_write_lock`.
    let lock_key = fixture.store.lock_key;
    let mut holder = fixture.store.pool.get().await.unwrap();
    let holder_tx = holder.transaction().await.unwrap();
    holder_tx
        .execute("SELECT pg_advisory_xact_lock($1)", &[&lock_key])
        .await
        .unwrap();

    let store = Arc::new(fixture.store);
    let store_for_task = store.clone();
    let res_id = reservation.id.clone();
    let finalize_task =
        tokio::spawn(async move { store_for_task.finalize_reservation(&res_id).await });

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !finalize_task.is_finished(),
        "finalize_reservation completed while advisory lock was held: \
         the lock is not being acquired"
    );

    holder_tx.commit().await.unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(5), finalize_task)
        .await
        .expect("finalize_reservation did not complete after lock released")
        .unwrap()
        .unwrap();
}

// ==================== Multi-tenant isolation ====================

/// A second 33-byte test identity (must differ from `TEST_IDENTITY`).
const TEST_IDENTITY_B: [u8; 33] = [
    0x03, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
    0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf,
    0xc0,
];

/// Two `PostgresTokenStore` instances with distinct identities sharing one
/// connection pool / DB. The container must be kept alive for the test.
struct TwoTenantTokenFixture {
    a: PostgresTokenStore,
    b: PostgresTokenStore,
    #[allow(dead_code)]
    container: ContainerAsync<Postgres>,
}

impl TwoTenantTokenFixture {
    async fn new() -> Self {
        let container = Postgres::default()
            .start()
            .await
            .expect("Failed to start PostgreSQL container");

        let host_port = container
            .get_host_port_ipv4(5432)
            .await
            .expect("Failed to get host port");

        let connection_string = format!(
            "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
        );

        let config = PostgresStorageConfig::with_defaults(connection_string);
        let pool = create_pool(&config).expect("Failed to create pool");

        let a = PostgresTokenStore::from_pool(pool.clone(), &TEST_IDENTITY, true)
            .await
            .expect("Failed to create tenant A");
        let b = PostgresTokenStore::from_pool(pool, &TEST_IDENTITY_B, true)
            .await
            .expect("Failed to create tenant B");

        Self { a, b, container }
    }
}

/// End-to-end isolation: every `TokenOutputStore` method must keep tenants
/// A and B from observing each other's data. Critically, `brz_token_metadata`
/// is per-tenant: both tenants seeding the same `identifier` ("token-1")
/// must coexist without collision and without leaking each other's
/// balances. Exercises set/insert/list/get/balance/reserve/finalize and
/// the per-tenant swap-status row.
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
async fn test_two_tenant_isolation() {
    let fx = TwoTenantTokenFixture::new().await;

    // Both tenants seed the SAME token identifier with different output sets.
    // shared_tests::create_token_outputs derives output IDs from identifier
    // and amount, so tenants picking different amounts get different IDs:
    // that's deliberate so we don't fight the schema's composite output PK
    // unrelated to what we're checking here. The metadata identifier is
    // identical across tenants and is the privacy-sensitive surface.
    let a_token1 = shared_tests::create_token_outputs(1, vec![100, 200]);
    let b_token1 = shared_tests::create_token_outputs(1, vec![500, 1_000, 2_000]);
    // Plus a token only B holds: A must never see it (0-balance leakage).
    let b_only_token2 = shared_tests::create_token_outputs(2, vec![777]);

    fx.a.set_tokens_outputs(&a_token1, shared_tests::future_refresh_start(&fx.a).await)
        .await
        .unwrap();
    fx.b.set_tokens_outputs(
        &shared_tests::merge_token_outputs([b_token1, b_only_token2]),
        shared_tests::future_refresh_start(&fx.b).await,
    )
    .await
    .unwrap();

    // --- list_tokens_outputs respects tenant scope ---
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

    // --- get_token_balances per tenant ---
    let bal_a = fx.a.get_token_balances().await.unwrap();
    let bal_b = fx.b.get_token_balances().await.unwrap();
    assert_eq!(bal_a.len(), 1);
    assert_eq!(bal_a[0].0.identifier, "token-1");
    assert_eq!(bal_a[0].1, 300, "A's token-1 balance is just A's outputs");
    let bal_b_map: std::collections::HashMap<String, u128> =
        bal_b.into_iter().map(|(m, v)| (m.identifier, v)).collect();
    assert_eq!(bal_b_map.get("token-1"), Some(&3_500));
    assert_eq!(bal_b_map.get("token-2"), Some(&777));

    // --- get_token_outputs by identifier respects scope ---
    let got_a =
        fx.a.get_token_outputs(GetTokenOutputsFilter::Identifier("token-1"))
            .await
            .unwrap();
    assert_eq!(got_a.available.len(), 2);

    // A must NOT find B's "token-2".
    let got_a_t2 =
        fx.a.get_token_outputs(GetTokenOutputsFilter::Identifier("token-2"))
            .await;
    assert!(
        matches!(got_a_t2, Err(TokenOutputServiceError::Generic(_))),
        "A must not be able to read B's token-2 metadata"
    );

    // --- reserve on A must not consume B's outputs ---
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

    // --- A reserving "token-2" must fail (B's token, A doesn't see it) ---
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

    // --- finalize on A must not affect B's outputs ---
    fx.a.finalize_reservation(&res_a.id).await.unwrap();
    let view_b = fx.b.list_tokens_outputs().await.unwrap();
    let view_b_t1 = view_b
        .iter()
        .find(|t| t.metadata.identifier == "token-1")
        .unwrap();
    assert_eq!(view_b_t1.available.len(), 3, "B's outputs untouched");
    assert_eq!(fx.b.get_token_balances().await.unwrap().len(), 2);

    // --- swap-status row is per tenant: B's swap finalize lazily upserts
    // B's row even though only A had ever set_tokens_outputs first. ---
    let res_b_swap =
        fx.b.reserve_token_outputs(
            &[("token-1".to_string(), ReservationTarget::MinTotalValue(500))],
            TokenReservationPurpose::Swap,
            None,
            None,
        )
        .await
        .unwrap();
    // A sees nothing about B's swap.
    let listed_a = fx.a.list_tokens_outputs().await.unwrap();
    assert!(
        listed_a.iter().all(|t| t.reserved_for_swap.is_empty()),
        "A must not see B's swap reservation"
    );
    fx.b.finalize_reservation(&res_b_swap.id).await.unwrap();

    // --- update_token_outputs on A only inserts into A's namespace ---
    // Use identifier_no=2 so the metadata identifier ("token-2") collides
    // with B's existing entry: that exercises per-tenant `brz_token_metadata`:
    // both tenants must end up with their own row, and A's outputs/balance
    // for "token-2" must differ from B's.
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
