use super::*;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::mysql::Mysql;

/// A fixed 33-byte test identity used by single-tenant test fixtures.
/// Two-tenant isolation tests use a different identity for the second tenant.
pub(super) const TEST_IDENTITY_A: [u8; 33] = [
    0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x20,
];

struct MysqlTestFixture {
    storage: MysqlStorage,
    #[allow(dead_code)]
    container: ContainerAsync<Mysql>,
}

impl MysqlTestFixture {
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

        let storage = MysqlStorage::new(
            MysqlStorageConfig::with_defaults(connection_string),
            &TEST_IDENTITY_A,
        )
        .await
        .expect("Failed to create MysqlStorage");

        Self { storage, container }
    }
}

#[tokio::test]
async fn test_mysql_storage() {
    let fixture = MysqlTestFixture::new().await;
    Box::pin(crate::persist::tests::test_storage(Box::new(
        fixture.storage,
    )))
    .await;
}

#[tokio::test]
async fn test_watched_deposit_addresses() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_watched_deposit_addresses(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_leaf_recoveries() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_leaf_recoveries(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_unclaimed_deposits_crud() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_unclaimed_deposits_crud(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_deposit_refunds() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_deposit_refunds(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_instant_claim_status() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_instant_claim_status(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_deposit_max_claim_fee() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_deposit_max_claim_fee(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_type_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_payment_type_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_status_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_payment_status_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_metadata() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_payment_metadata(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_storage() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_sync_storage(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_cursor() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_sync_cursor(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_reset() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_sync_reset(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_get_records() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_sync_get_records(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_contacts_crud() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_contacts_crud(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_paged_contacts_with_tied_names() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_paged_contacts_with_tied_names(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_cross_chain_swaps_crud() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_cross_chain_swaps_crud(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_asset_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_asset_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_timestamp_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_timestamp_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_spark_htlc_status_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_spark_htlc_status_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_lightning_htlc_details_and_status_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_lightning_htlc_details_and_status_filtering(Box::new(
        fixture.storage,
    ))
    .await;
}

#[tokio::test]
async fn test_conversion_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_conversion_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_token_transaction_type_filtering() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_token_transaction_type_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_combined_filters() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_combined_filters(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sort_order() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_sort_order(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_paged_payments_with_tied_timestamps() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_paged_payments_with_tied_timestamps(Box::new(fixture.storage))
        .await;
}

#[tokio::test]
async fn test_filtered_payments_offset() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_filtered_payments_offset(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_details_update_persistence() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_payment_details_update_persistence(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_withdraw_details() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_withdraw_details(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_terminal_status_is_not_replaced() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_payment_terminal_status_is_not_replaced(Box::new(fixture.storage))
        .await;
}

#[tokio::test]
async fn test_payment_metadata_merge() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_payment_metadata_merge(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_conversion_status_persistence() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_conversion_status_persistence(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_insert_boltz_conversion_info() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_insert_boltz_conversion_info(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_update_boltz_status_to_completed() {
    let fixture = MysqlTestFixture::new().await;
    crate::persist::tests::test_update_boltz_status_to_completed(Box::new(fixture.storage)).await;
}

/// Migration backfill: an untyped (pre-migration) AMM `conversion_info`
/// row is upgraded to a tagged enum and reads back via the strict
/// `from_json_string_opt::<ConversionInfo>` path that `list_payments` /
/// `get_payment_by_id` use.
#[tokio::test]
async fn test_migration_conversion_info_type_discriminator() {
    use crate::{ConversionInfo, ConversionStatus, PaymentDetails, Storage};

    let container = Mysql::default()
        .start()
        .await
        .expect("Failed to start MySQL container");
    let host_port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("Failed to get host port");
    let connection_string = format!("mysql://root@127.0.0.1:{host_port}/test");

    // Apply all migrations up to (but not including) the discriminator
    // backfill. Locate it by content so later appended migrations don't
    // shift it off the end.
    let migrations = MysqlStorage::migrations(&TEST_IDENTITY_A);
    let backfill_index = migrations
        .iter()
        .position(|m| {
            m.iter()
                .any(|step| matches!(step, Migration::Sql(s) if s.contains("'$.type', 'amm'")))
        })
        .expect("conversion_info backfill migration present");
    let pool = create_pool(&MysqlStorageConfig::with_defaults(
        connection_string.clone(),
    ))
    .expect("create pool");
    run_migrations(
        &pool,
        MIGRATIONS_TABLE,
        &migrations[..backfill_index],
        Some(&SCHEMA_RENAMES),
    )
    .await
    .expect("partial migrations");

    // Insert a Spark payment + an untyped (pre-migration) AMM row.
    let id_lit = format!("UNHEX('{}')", hex::encode(TEST_IDENTITY_A));
    let untyped = serde_json::json!({
        "pool_id": "pool-pre",
        "conversion_id": "conv-pre",
        "status": "Completed",
        "fee": "42",
        "purpose": null,
    });
    {
        let mut conn = pool.get_conn().await.expect("get_conn");
        conn.query_drop(format!(
            "INSERT INTO brz_payments
                 (user_id, id, payment_type, status, amount, fees, timestamp, method, spark)
                 VALUES ({id_lit}, 'conv-migration-test', 'send', 'completed', '5000', '10', \
              1700000001, '\"spark\"', 1)"
        ))
        .await
        .expect("insert payment");
        conn.query_drop(format!(
            "INSERT INTO brz_payment_details_spark (user_id, payment_id) \
             VALUES ({id_lit}, 'conv-migration-test')"
        ))
        .await
        .expect("insert payment_details_spark");
        conn.exec_drop(
            format!(
                "INSERT INTO brz_payment_metadata (user_id, payment_id, conversion_info) \
                 VALUES ({id_lit}, 'conv-migration-test', ?)"
            ),
            (untyped.to_string(),),
        )
        .await
        .expect("insert payment_metadata");
    }

    // Open via MysqlStorage to trigger the remaining backfill migration.
    let storage = MysqlStorage::new(
        MysqlStorageConfig::with_defaults(connection_string),
        &TEST_IDENTITY_A,
    )
    .await
    .expect("MysqlStorage::new (runs backfill)");

    let payment = storage
        .get_payment_by_id("conv-migration-test".to_string())
        .await
        .unwrap();
    let Some(PaymentDetails::Spark {
        conversion_info, ..
    }) = payment.details
    else {
        panic!("Expected Spark payment details");
    };
    match conversion_info.expect("conversion_info should be set") {
        ConversionInfo::Amm {
            pool_id,
            conversion_id,
            status,
            fee,
            ..
        } => {
            assert_eq!(pool_id, "pool-pre");
            assert_eq!(conversion_id, "conv-pre");
            assert_eq!(status, ConversionStatus::Completed);
            assert_eq!(fee, Some(42));
        }
        other => panic!("Expected ConversionInfo::Amm, got {other:?}"),
    }
}

/// Simulates the post-migration state for a legacy deposit: a row exists in
/// `brz_payments` with `method = 'deposit'` but no matching
/// `brz_payment_details_deposit` row (the SSP `user_request` hasn't been
/// re-fetched yet). `list_payments` must return the payment with
/// `details: None` and `method: Deposit` preserved.
#[tokio::test]
async fn test_legacy_deposit_without_details_row_returns_none() {
    use crate::PaymentMethod;
    use crate::persist::StorageListPaymentsRequest;
    use mysql_async::prelude::Queryable;

    let fixture = MysqlTestFixture::new().await;

    // Insert a deposit brz_payments row directly via the pool, bypassing
    // insert_payment_in_tx so no brz_payment_details_deposit row is written.
    let mut conn = fixture.storage.pool.get_conn().await.expect("get_conn");
    conn.exec_drop(
        "INSERT INTO brz_payments
             (user_id, id, payment_type, status, amount, fees, timestamp, method)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        (
            TEST_IDENTITY_A.to_vec(),
            "legacy-deposit-1",
            "receive",
            "completed",
            "1000",
            "0",
            1_000_i64,
            "deposit",
        ),
    )
    .await
    .expect("seed legacy deposit");
    drop(conn);

    let payments = fixture
        .storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .expect("list_payments");

    let p = payments
        .iter()
        .find(|p| p.id == "legacy-deposit-1")
        .expect("legacy deposit must appear in list_payments");
    assert!(
        p.details.is_none(),
        "legacy deposit must surface with details: None, got {:?}",
        p.details
    );
    assert_eq!(p.method, PaymentMethod::Deposit);
}

/// A second 33-byte test identity (must differ from `TEST_IDENTITY_A`).
const TEST_IDENTITY_B: [u8; 33] = [
    0x03, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
    0xb0, 0xb1, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xbb, 0xbc, 0xbd, 0xbe, 0xbf,
    0xc0,
];

/// Two `MysqlStorage` instances with distinct identities sharing one
/// connection pool / DB. The container must be kept alive for the test.
struct TwoTenantFixture {
    a: MysqlStorage,
    b: MysqlStorage,
    #[allow(dead_code)]
    container: ContainerAsync<Mysql>,
}

impl TwoTenantFixture {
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

        let a = MysqlStorage::new_with_pool(pool.clone(), &TEST_IDENTITY_A, true)
            .await
            .expect("Failed to create tenant A");
        let b = MysqlStorage::new_with_pool(pool, &TEST_IDENTITY_B, true)
            .await
            .expect("Failed to create tenant B");

        Self { a, b, container }
    }
}

/// End-to-end isolation: every Storage method must keep tenants A and B
/// from observing each other's data. The test exercises each per-user
/// table (`brz_payments`, `brz_payment_metadata`, `brz_lnurl_receive_metadata`,
/// `brz_contacts`, `brz_unclaimed_deposits`, `brz_settings`, and the sync mirror
/// tables) and asserts that writes by A are invisible to B (and vice
/// versa). It is the regression net for "forgot the WHERE clause" bugs
/// in any future query.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_two_tenant_isolation() {
    use crate::models::{Contact, ListContactsRequest};
    use crate::persist::{Payment, StorageListPaymentsRequest};
    use crate::sync_storage::{Record, RecordId, UnversionedRecordChange};
    use crate::{
        PaymentDetails, PaymentMethod, PaymentStatus, PaymentType, SetLnurlMetadataItem,
        SparkHtlcDetails, SparkHtlcStatus, Storage,
    };
    use std::collections::HashMap;

    let fx = TwoTenantFixture::new().await;

    // --- payments (incl. lightning details) ---
    let pmt_a = Payment {
        id: "pmt_shared_id".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 1_000,
        fees: 10,
        timestamp: 100,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc_a".to_string(),
            destination_pubkey: "pkA".to_string(),
            description: None,
            htlc_details: SparkHtlcDetails {
                payment_hash: "shared_payment_hash".to_string(),
                preimage: Some("preimage_a".to_string()),
                expiry_time: 0,
                status: SparkHtlcStatus::PreimageShared,
            },
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    let mut pmt_b = pmt_a.clone();
    if let Some(PaymentDetails::Lightning {
        invoice,
        destination_pubkey,
        ..
    }) = &mut pmt_b.details
    {
        *invoice = "lnbc_b".to_string();
        *destination_pubkey = "pkB".to_string();
    }

    fx.a.apply_payment_update(pmt_a.clone()).await.unwrap();
    fx.b.apply_payment_update(pmt_b.clone()).await.unwrap();

    let list_a =
        fx.a.list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap();
    let list_b =
        fx.b.list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap();
    assert_eq!(list_a.len(), 1, "tenant A should see exactly 1 payment");
    assert_eq!(list_b.len(), 1, "tenant B should see exactly 1 payment");
    if let Some(PaymentDetails::Lightning { invoice, .. }) = &list_a[0].details {
        assert_eq!(invoice, "lnbc_a");
    } else {
        panic!("expected lightning payment for A");
    }
    if let Some(PaymentDetails::Lightning { invoice, .. }) = &list_b[0].details {
        assert_eq!(invoice, "lnbc_b");
    } else {
        panic!("expected lightning payment for B");
    }

    let by_id_a =
        fx.a.get_payment_by_id("pmt_shared_id".to_string())
            .await
            .unwrap();
    let by_id_b =
        fx.b.get_payment_by_id("pmt_shared_id".to_string())
            .await
            .unwrap();
    match (&by_id_a.details, &by_id_b.details) {
        (
            Some(PaymentDetails::Lightning { invoice: ia, .. }),
            Some(PaymentDetails::Lightning { invoice: ib, .. }),
        ) => assert!(ia != ib, "tenants must not see each other's invoice"),
        _ => panic!("expected lightning details for both"),
    }

    assert!(
        fx.a.get_payment_by_invoice("lnbc_b".to_string())
            .await
            .unwrap()
            .is_none(),
        "tenant A must not find tenant B's invoice"
    );
    assert!(
        fx.b.get_payment_by_invoice("lnbc_a".to_string())
            .await
            .unwrap()
            .is_none(),
        "tenant B must not find tenant A's invoice"
    );

    // --- contacts ---
    let now = 0u64;
    fx.a.insert_contact(Contact {
        id: "shared_contact_id".to_string(),
        name: "Alice".to_string(),
        payment_identifier: "alice@a".to_string(),
        created_at: now,
        updated_at: now,
    })
    .await
    .unwrap();
    let b_contacts =
        fx.b.list_contacts(ListContactsRequest::default())
            .await
            .unwrap();
    assert!(
        b_contacts.is_empty(),
        "tenant B must not see tenant A's contact"
    );
    assert!(
        fx.b.get_contact("shared_contact_id".to_string())
            .await
            .is_err(),
        "tenant B must not retrieve tenant A's contact by id"
    );

    // --- unclaimed deposits ---
    fx.a.add_deposit("shared_txid".to_string(), 0, 5_000, true)
        .await
        .unwrap();
    let b_deposits = fx.b.list_deposits().await.unwrap();
    assert!(
        b_deposits.is_empty(),
        "tenant B must not see tenant A's deposit"
    );

    // --- settings (cached items) ---
    fx.a.set_cached_item("k".to_string(), "value_a".to_string())
        .await
        .unwrap();
    fx.b.set_cached_item("k".to_string(), "value_b".to_string())
        .await
        .unwrap();
    assert_eq!(
        fx.a.get_cached_item("k".to_string()).await.unwrap(),
        Some("value_a".to_string())
    );
    assert_eq!(
        fx.b.get_cached_item("k".to_string()).await.unwrap(),
        Some("value_b".to_string())
    );
    fx.b.delete_cached_item("k".to_string()).await.unwrap();
    assert_eq!(
        fx.a.get_cached_item("k".to_string()).await.unwrap(),
        Some("value_a".to_string())
    );
    assert_eq!(fx.b.get_cached_item("k".to_string()).await.unwrap(), None);

    // --- lnurl receive metadata ---
    fx.a.set_lnurl_metadata(vec![SetLnurlMetadataItem {
        payment_hash: "shared_payment_hash".to_string(),
        nostr_zap_request: Some("zap_a".to_string()),
        nostr_zap_receipt: None,
        sender_comment: None,
        lightning_address: None,
    }])
    .await
    .unwrap();
    fx.b.set_lnurl_metadata(vec![SetLnurlMetadataItem {
        payment_hash: "shared_payment_hash".to_string(),
        nostr_zap_request: Some("zap_b".to_string()),
        nostr_zap_receipt: None,
        sender_comment: None,
        lightning_address: None,
    }])
    .await
    .unwrap();
    let by_id_a =
        fx.a.get_payment_by_id("pmt_shared_id".to_string())
            .await
            .unwrap();
    let by_id_b =
        fx.b.get_payment_by_id("pmt_shared_id".to_string())
            .await
            .unwrap();
    if let (
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: Some(ma),
            ..
        }),
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: Some(mb),
            ..
        }),
    ) = (&by_id_a.details, &by_id_b.details)
    {
        assert_eq!(ma.nostr_zap_request.as_deref(), Some("zap_a"));
        assert_eq!(mb.nostr_zap_request.as_deref(), Some("zap_b"));
    } else {
        panic!("expected lnurl metadata to be visible to each tenant");
    }

    // --- sync state (brz_sync_outgoing, brz_sync_state, brz_sync_revision) ---
    // B has no revision row yet: it counts as 0, so revision 7 is not next.
    let rec_b_only = Record {
        id: RecordId::new("contact".to_string(), "rec_b_only".to_string()),
        schema_version: "1".to_string(),
        data: HashMap::new(),
        revision: 7,
    };
    fx.b.reset_sync_state().await.unwrap();
    fx.b.complete_outgoing_sync(rec_b_only, 0).await.unwrap();
    assert_eq!(fx.b.get_last_revision().await.unwrap(), 0);

    let rec_id = RecordId::new("contact".to_string(), "rec_shared".to_string());
    let updated_a: HashMap<String, String> = HashMap::new();
    fx.a.add_outgoing_change(UnversionedRecordChange {
        id: rec_id.clone(),
        schema_version: "1".to_string(),
        updated_fields: updated_a,
    })
    .await
    .unwrap();
    let b_pending = fx.b.get_pending_outgoing_changes(100).await.unwrap();
    assert!(
        b_pending.is_empty(),
        "tenant B must not see tenant A's pending outgoing"
    );
    assert_eq!(fx.b.get_last_revision().await.unwrap(), 0);

    let rec = Record {
        id: rec_id.clone(),
        schema_version: "1".to_string(),
        data: HashMap::new(),
        revision: 1,
    };
    let a_pending = fx.a.get_pending_outgoing_changes(100).await.unwrap();
    let a_local_rev = a_pending[0].change.local_revision;
    fx.a.complete_outgoing_sync(rec.clone(), a_local_rev)
        .await
        .unwrap();
    assert_eq!(fx.a.get_last_revision().await.unwrap(), 1);
    assert_eq!(
        fx.b.get_last_revision().await.unwrap(),
        0,
        "tenant B's revision must remain isolated from tenant A's bumps"
    );

    let rec_b = Record {
        id: rec_id.clone(),
        schema_version: "1".to_string(),
        data: HashMap::new(),
        revision: 11,
    };
    fx.a.insert_incoming_records(vec![rec_b.clone()])
        .await
        .unwrap();
    assert_eq!(fx.a.get_last_revision().await.unwrap(), 11);
    assert_eq!(fx.b.get_last_revision().await.unwrap(), 0);
    let b_incoming = fx.b.get_incoming_records(100).await.unwrap();
    assert!(
        b_incoming.is_empty(),
        "tenant B must not see tenant A's incoming records"
    );
    fx.b.delete_incoming_record(rec_b.clone()).await.unwrap();
    let a_incoming = fx.a.get_incoming_records(100).await.unwrap();
    assert_eq!(
        a_incoming.len(),
        1,
        "tenant A's incoming must survive B's delete on the same key"
    );

    // A reset stays within its tenant. B's stored version of the record
    // matches A's incoming one, and must not make A keep it.
    fx.b.update_record_from_incoming(rec_b.clone())
        .await
        .unwrap();
    fx.a.reset_sync_state().await.unwrap();
    assert_eq!(fx.a.get_last_revision().await.unwrap(), 0);
    assert!(fx.a.get_incoming_records(100).await.unwrap().is_empty());
    assert_eq!(fx.b.get_last_revision().await.unwrap(), 11);
    assert_eq!(fx.b.get_sync_records(11).await.unwrap().len(), 1);

    let list_b_final =
        fx.b.list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap();
    assert_eq!(list_b_final.len(), 1);
    assert_eq!(list_b_final[0].id, "pmt_shared_id");
}

/// `MySQL` counterpart of the Postgres `test_rename_against_real_legacy_schema`.
/// Validates the real `SCHEMA_RENAMES` constant against a hand-rolled
/// snapshot of the pre-`brz_*` post-multi-tenant schema. A typo in the
/// rename map (table, index, or FK name) would fail here.
#[tokio::test]
async fn test_rename_against_real_legacy_schema() {
    let container = Mysql::default()
        .start()
        .await
        .expect("Failed to start MySQL container");
    let host_port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("Failed to get host port");
    let connection_string = format!("mysql://root@127.0.0.1:{host_port}/test");

    let pool = create_pool(&MysqlStorageConfig::with_defaults(
        connection_string.clone(),
    ))
    .expect("create pool");
    let id_lit = format!("UNHEX('{}')", hex::encode(TEST_IDENTITY_A));
    {
        let mut conn = pool.get_conn().await.expect("get_conn");
        for stmt in legacy_schema_sql() {
            conn.query_drop(&stmt)
                .await
                .unwrap_or_else(|e| panic!("legacy schema setup failed at\n{stmt}\n=> {e}"));
        }
        conn.query_drop(format!(
            "INSERT INTO payments
                 (user_id, id, payment_type, status, amount, fees, timestamp, method)
                 VALUES ({id_lit}, 'p1', 'receive', 'completed', '1000', '0', 100, 'lightning')"
        ))
        .await
        .expect("seed payment");
        conn.query_drop(format!(
            "INSERT INTO settings (user_id, `key`, value)
                 VALUES ({id_lit}, 'seed_key', 'seed_value')"
        ))
        .await
        .expect("seed setting");
    }

    let storage = MysqlStorage::new(
        MysqlStorageConfig::with_defaults(connection_string),
        &TEST_IDENTITY_A,
    )
    .await
    .expect("migrate against legacy schema");

    let mut conn = pool.get_conn().await.expect("get_conn");

    let legacy_count: Option<i64> = conn
        .exec_first(
            "SELECT COUNT(*) FROM information_schema.tables
                 WHERE table_schema = DATABASE() AND table_name = 'schema_migrations'",
            (),
        )
        .await
        .unwrap();
    assert_eq!(
        legacy_count,
        Some(0),
        "legacy schema_migrations must be renamed"
    );

    let version: Option<i32> = conn
        .exec_first("SELECT MAX(version) FROM brz_schema_migrations", ())
        .await
        .unwrap();
    assert_eq!(version, Some(28), "migration version must advance to 28");

    let payment_count: Option<i64> = conn
        .exec_first("SELECT COUNT(*) FROM brz_payments WHERE id = 'p1'", ())
        .await
        .unwrap();
    assert_eq!(payment_count, Some(1), "seed payment must survive rename");

    let setting = storage
        .get_cached_item("seed_key".to_string())
        .await
        .expect("get_cached_item");
    assert_eq!(setting.as_deref(), Some("seed_value"));

    storage
        .set_cached_item(
            "post_rename_key".to_string(),
            "post_rename_value".to_string(),
        )
        .await
        .expect("set_cached_item");
    let written = storage
        .get_cached_item("post_rename_key".to_string())
        .await
        .expect("get_cached_item");
    assert_eq!(written.as_deref(), Some("post_rename_value"));
}

/// Hand-rolled snapshot of the pre-PR `MySQL` schema in its terminal
/// (post-multi-tenant, version-16) state. Mirror additions here when
/// extending the SDK schema, so this test continues to validate that
/// `SCHEMA_RENAMES` covers every new identifier.
#[allow(clippy::too_many_lines)]
fn legacy_schema_sql() -> Vec<String> {
    vec![
        "CREATE TABLE schema_migrations (
                version INT PRIMARY KEY,
                applied_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
            )"
        .to_string(),
        (1..=16)
            .map(|v| format!("INSERT INTO schema_migrations (version) VALUES ({v})"))
            .collect::<Vec<_>>()
            .join(";"),
        "CREATE TABLE payments (
                user_id VARBINARY(33) NOT NULL,
                id VARCHAR(255) NOT NULL,
                payment_type VARCHAR(64) NOT NULL,
                status VARCHAR(64) NOT NULL,
                amount VARCHAR(64) NOT NULL,
                fees VARCHAR(64) NOT NULL,
                timestamp BIGINT NOT NULL,
                method VARCHAR(64) NULL,
                withdraw_tx_id VARCHAR(255) NULL,
                deposit_tx_id VARCHAR(255) NULL,
                spark TINYINT(1) NULL,
                PRIMARY KEY (user_id, id)
            )"
        .to_string(),
        "CREATE INDEX idx_payments_user_timestamp ON payments(user_id, timestamp)".to_string(),
        "CREATE INDEX idx_payments_user_payment_type ON payments(user_id, payment_type)"
            .to_string(),
        "CREATE INDEX idx_payments_user_status ON payments(user_id, status)".to_string(),
        "CREATE TABLE settings (
                user_id VARBINARY(33) NOT NULL,
                `key` VARCHAR(255) NOT NULL,
                value LONGTEXT NOT NULL,
                PRIMARY KEY (user_id, `key`)
            )"
        .to_string(),
        "CREATE TABLE unclaimed_deposits (
                user_id VARBINARY(33) NOT NULL,
                txid VARCHAR(255) NOT NULL,
                vout INT NOT NULL,
                amount_sats BIGINT NULL,
                claim_error JSON NULL,
                refund_tx LONGTEXT NULL,
                refund_tx_id VARCHAR(255) NULL,
                is_mature TINYINT(1) NOT NULL DEFAULT 1,
                PRIMARY KEY (user_id, txid, vout)
            )"
        .to_string(),
        "CREATE TABLE payment_metadata (
                user_id VARBINARY(33) NOT NULL,
                payment_id VARCHAR(255) NOT NULL,
                parent_payment_id VARCHAR(255) NULL,
                lnurl_pay_info JSON NULL,
                lnurl_withdraw_info JSON NULL,
                lnurl_description LONGTEXT NULL,
                conversion_info JSON NULL,
                conversion_status VARCHAR(64) NULL,
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE INDEX idx_payment_metadata_user_parent
             ON payment_metadata(user_id, parent_payment_id)"
            .to_string(),
        "CREATE TABLE payment_details_lightning (
                user_id VARBINARY(33) NOT NULL,
                payment_id VARCHAR(255) NOT NULL,
                invoice LONGTEXT NOT NULL,
                payment_hash VARCHAR(255) NOT NULL,
                destination_pubkey VARCHAR(255) NOT NULL,
                description LONGTEXT NULL,
                htlc_status VARCHAR(64) NOT NULL DEFAULT 'WaitingForPreimage',
                htlc_expiry_time BIGINT NOT NULL DEFAULT 0,
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE INDEX idx_payment_details_lightning_user_invoice
             ON payment_details_lightning(user_id, invoice(255))"
            .to_string(),
        "CREATE INDEX idx_payment_details_lightning_user_payment_hash
             ON payment_details_lightning(user_id, payment_hash)"
            .to_string(),
        "CREATE TABLE payment_details_token (
                user_id VARBINARY(33) NOT NULL,
                payment_id VARCHAR(255) NOT NULL,
                metadata JSON NOT NULL,
                tx_hash VARCHAR(255) NOT NULL,
                invoice_details JSON NULL,
                tx_type VARCHAR(64) NOT NULL DEFAULT 'transfer',
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE TABLE payment_details_spark (
                user_id VARBINARY(33) NOT NULL,
                payment_id VARCHAR(255) NOT NULL,
                invoice_details JSON NULL,
                htlc_details JSON NULL,
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE TABLE lnurl_receive_metadata (
                user_id VARBINARY(33) NOT NULL,
                payment_hash VARCHAR(255) NOT NULL,
                nostr_zap_request LONGTEXT NULL,
                nostr_zap_receipt LONGTEXT NULL,
                sender_comment LONGTEXT NULL,
                PRIMARY KEY (user_id, payment_hash)
            )"
        .to_string(),
        "CREATE TABLE sync_revision (
                user_id VARBINARY(33) NOT NULL,
                revision BIGINT NOT NULL DEFAULT 0,
                PRIMARY KEY (user_id)
            )"
        .to_string(),
        "CREATE TABLE sync_outgoing (
                user_id VARBINARY(33) NOT NULL,
                record_type VARCHAR(255) NOT NULL,
                data_id VARCHAR(255) NOT NULL,
                schema_version VARCHAR(64) NOT NULL,
                commit_time BIGINT NOT NULL,
                updated_fields_json JSON NOT NULL,
                revision BIGINT NOT NULL
            )"
        .to_string(),
        "CREATE INDEX idx_sync_outgoing_user_record_type_data_id
             ON sync_outgoing(user_id, record_type, data_id)"
            .to_string(),
        "CREATE TABLE sync_state (
                user_id VARBINARY(33) NOT NULL,
                record_type VARCHAR(255) NOT NULL,
                data_id VARCHAR(255) NOT NULL,
                schema_version VARCHAR(64) NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSON NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY (user_id, record_type, data_id)
            )"
        .to_string(),
        "CREATE TABLE sync_incoming (
                user_id VARBINARY(33) NOT NULL,
                record_type VARCHAR(255) NOT NULL,
                data_id VARCHAR(255) NOT NULL,
                schema_version VARCHAR(64) NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSON NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY (user_id, record_type, data_id, revision)
            )"
        .to_string(),
        "CREATE INDEX idx_sync_incoming_user_revision
             ON sync_incoming(user_id, revision)"
            .to_string(),
        "CREATE TABLE contacts (
                user_id VARBINARY(33) NOT NULL,
                id VARCHAR(255) NOT NULL,
                name VARCHAR(255) NOT NULL,
                payment_identifier VARCHAR(255) NOT NULL,
                created_at BIGINT NOT NULL,
                updated_at BIGINT NOT NULL,
                PRIMARY KEY (user_id, id)
            )"
        .to_string(),
    ]
}

/// `MySQL` counterpart of the Postgres
/// `test_rename_against_pre_tenant_legacy_schema`. Validates that the
/// rename + multi-tenant migration leaves no orphan unprefixed indexes
/// on any brz_ table.
#[tokio::test]
async fn test_rename_against_pre_tenant_legacy_schema() {
    let container = Mysql::default()
        .start()
        .await
        .expect("Failed to start MySQL container");
    let host_port = container
        .get_host_port_ipv4(3306)
        .await
        .expect("Failed to get host port");
    let connection_string = format!("mysql://root@127.0.0.1:{host_port}/test");

    let pool = create_pool(&MysqlStorageConfig::with_defaults(
        connection_string.clone(),
    ))
    .expect("create pool");
    {
        let mut conn = pool.get_conn().await.expect("get_conn");
        for stmt in pre_tenant_legacy_schema_sql() {
            conn.query_drop(&stmt).await.unwrap_or_else(|e| {
                panic!("pre-tenant legacy schema setup failed at\n{stmt}\n=> {e}")
            });
        }
        conn.query_drop(
            "INSERT INTO payments
                 (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES ('p1', 'receive', 'completed', '1000', '0', 100, 'lightning')",
        )
        .await
        .expect("seed payment");
        conn.query_drop("INSERT INTO settings (`key`, value) VALUES ('seed_key', 'seed_value')")
            .await
            .expect("seed setting");
    }

    let storage = MysqlStorage::new(
        MysqlStorageConfig::with_defaults(connection_string),
        &TEST_IDENTITY_A,
    )
    .await
    .expect("migrate against pre-tenant schema");

    let mut conn = pool.get_conn().await.expect("get_conn");

    // The bug check: no unprefixed `idx_*` index on any brz_ table.
    // `information_schema.statistics` lists one row per (table, index,
    // column): DISTINCT collapses to unique (table, index) pairs.
    let orphan_rows: Vec<(String, String)> = conn
        .exec(
            "SELECT DISTINCT table_name, index_name
                 FROM information_schema.statistics
                 WHERE table_schema = DATABASE()
                   AND table_name LIKE 'brz\\_%'
                   AND index_name LIKE 'idx\\_%'",
            (),
        )
        .await
        .expect("scan orphan indexes");
    assert!(
        orphan_rows.is_empty(),
        "found orphan unprefixed indexes after upgrade: {orphan_rows:?}"
    );

    let version: Option<i32> = conn
        .exec_first("SELECT MAX(version) FROM brz_schema_migrations", ())
        .await
        .unwrap();
    assert_eq!(version, Some(28), "migration must advance to 28");

    let payment_count: Option<i64> = conn
        .exec_first("SELECT COUNT(*) FROM brz_payments WHERE id = 'p1'", ())
        .await
        .unwrap();
    assert_eq!(payment_count, Some(1), "seed payment must survive upgrade");

    let setting = storage
        .get_cached_item("seed_key".to_string())
        .await
        .expect("get_cached_item");
    assert_eq!(setting.as_deref(), Some("seed_value"));
}

/// Pre-multi-tenant `MySQL` schema snapshot (version=15).
#[allow(clippy::too_many_lines)]
fn pre_tenant_legacy_schema_sql() -> Vec<String> {
    vec![
        "CREATE TABLE schema_migrations (
                version INT PRIMARY KEY,
                applied_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
            )"
        .to_string(),
        (1..=15)
            .map(|v| format!("INSERT INTO schema_migrations (version) VALUES ({v})"))
            .collect::<Vec<_>>()
            .join(";"),
        "CREATE TABLE payments (
                id VARCHAR(255) NOT NULL PRIMARY KEY,
                payment_type VARCHAR(64) NOT NULL,
                status VARCHAR(64) NOT NULL,
                amount VARCHAR(64) NOT NULL,
                fees VARCHAR(64) NOT NULL,
                timestamp BIGINT NOT NULL,
                method VARCHAR(64) NULL,
                withdraw_tx_id VARCHAR(255) NULL,
                deposit_tx_id VARCHAR(255) NULL,
                spark TINYINT(1) NULL
            )"
        .to_string(),
        "CREATE TABLE settings (
                `key` VARCHAR(255) NOT NULL PRIMARY KEY,
                value LONGTEXT NOT NULL
            )"
        .to_string(),
        "CREATE TABLE unclaimed_deposits (
                txid VARCHAR(255) NOT NULL,
                vout INT NOT NULL,
                amount_sats BIGINT NULL,
                claim_error JSON NULL,
                refund_tx LONGTEXT NULL,
                refund_tx_id VARCHAR(255) NULL,
                is_mature TINYINT(1) NOT NULL DEFAULT 1,
                PRIMARY KEY (txid, vout)
            )"
        .to_string(),
        "CREATE TABLE payment_metadata (
                payment_id VARCHAR(255) NOT NULL PRIMARY KEY,
                parent_payment_id VARCHAR(255) NULL,
                lnurl_pay_info JSON NULL,
                lnurl_withdraw_info JSON NULL,
                lnurl_description LONGTEXT NULL,
                conversion_info JSON NULL,
                conversion_status VARCHAR(64) NULL
            )"
        .to_string(),
        "CREATE TABLE payment_details_lightning (
                payment_id VARCHAR(255) NOT NULL PRIMARY KEY,
                invoice LONGTEXT NOT NULL,
                payment_hash VARCHAR(255) NOT NULL,
                destination_pubkey VARCHAR(255) NOT NULL,
                description LONGTEXT NULL,
                htlc_status VARCHAR(64) NOT NULL DEFAULT 'WaitingForPreimage',
                htlc_expiry_time BIGINT NOT NULL DEFAULT 0
            )"
        .to_string(),
        "CREATE TABLE payment_details_token (
                payment_id VARCHAR(255) NOT NULL PRIMARY KEY,
                metadata JSON NOT NULL,
                tx_hash VARCHAR(255) NOT NULL,
                invoice_details JSON NULL,
                tx_type VARCHAR(64) NOT NULL DEFAULT 'transfer'
            )"
        .to_string(),
        "CREATE TABLE payment_details_spark (
                payment_id VARCHAR(255) NOT NULL PRIMARY KEY,
                invoice_details JSON NULL,
                htlc_details JSON NULL
            )"
        .to_string(),
        "CREATE TABLE lnurl_receive_metadata (
                payment_hash VARCHAR(255) NOT NULL PRIMARY KEY,
                nostr_zap_request LONGTEXT NULL,
                nostr_zap_receipt LONGTEXT NULL,
                sender_comment LONGTEXT NULL
            )"
        .to_string(),
        "CREATE TABLE sync_revision (
                id INT NOT NULL PRIMARY KEY DEFAULT 1,
                revision BIGINT NOT NULL DEFAULT 0,
                CHECK (id = 1)
            )"
        .to_string(),
        "INSERT INTO sync_revision (id, revision) VALUES (1, 0)".to_string(),
        "CREATE TABLE sync_outgoing (
                record_type VARCHAR(255) NOT NULL,
                data_id VARCHAR(255) NOT NULL,
                schema_version VARCHAR(64) NOT NULL,
                commit_time BIGINT NOT NULL,
                updated_fields_json JSON NOT NULL,
                revision BIGINT NOT NULL
            )"
        .to_string(),
        "CREATE INDEX idx_sync_outgoing_data_id_record_type
             ON sync_outgoing(record_type, data_id)"
            .to_string(),
        "CREATE TABLE sync_state (
                record_type VARCHAR(255) NOT NULL,
                data_id VARCHAR(255) NOT NULL,
                schema_version VARCHAR(64) NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSON NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY(record_type, data_id)
            )"
        .to_string(),
        "CREATE TABLE sync_incoming (
                record_type VARCHAR(255) NOT NULL,
                data_id VARCHAR(255) NOT NULL,
                schema_version VARCHAR(64) NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSON NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY(record_type, data_id, revision)
            )"
        .to_string(),
        "CREATE INDEX idx_sync_incoming_revision ON sync_incoming(revision)".to_string(),
        "CREATE INDEX idx_payments_timestamp ON payments(timestamp)".to_string(),
        "CREATE INDEX idx_payments_payment_type ON payments(payment_type)".to_string(),
        "CREATE INDEX idx_payments_status ON payments(status)".to_string(),
        "CREATE INDEX idx_payment_details_lightning_invoice
             ON payment_details_lightning(invoice(255))"
            .to_string(),
        "CREATE INDEX idx_payment_metadata_parent
             ON payment_metadata(parent_payment_id)"
            .to_string(),
        "CREATE INDEX idx_payment_details_lightning_payment_hash
             ON payment_details_lightning(payment_hash)"
            .to_string(),
        "CREATE TABLE contacts (
                id VARCHAR(255) NOT NULL PRIMARY KEY,
                name VARCHAR(255) NOT NULL,
                payment_identifier VARCHAR(255) NOT NULL,
                created_at BIGINT NOT NULL,
                updated_at BIGINT NOT NULL
            )"
        .to_string(),
    ]
}
