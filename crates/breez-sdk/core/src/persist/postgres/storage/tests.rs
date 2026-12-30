use super::*;
use spark_postgres::pool::parse_pem_to_root_store;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;

/// Helper struct that holds the container and storage together.
/// The container must be kept alive for the duration of the test.
struct PostgresTestFixture {
    storage: PostgresStorage,
    #[allow(dead_code)]
    container: ContainerAsync<Postgres>,
}

/// A fixed 33-byte test identity used by single-tenant test fixtures.
/// Two-tenant isolation tests use a different identity for the second tenant.
pub(super) const TEST_IDENTITY_A: [u8; 33] = [
    0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x20,
];

impl PostgresTestFixture {
    async fn new() -> Self {
        // Start a PostgreSQL container using testcontainers
        let container = Postgres::default()
            .start()
            .await
            .expect("Failed to start PostgreSQL container");

        // Get the host port that maps to PostgreSQL's port 5432
        let host_port = container
            .get_host_port_ipv4(5432)
            .await
            .expect("Failed to get host port");

        // Build connection string for the container
        let connection_string = format!(
            "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
        );

        let storage = PostgresStorage::new(
            PostgresStorageConfig::with_defaults(connection_string),
            &TEST_IDENTITY_A,
        )
        .await
        .expect("Failed to create PostgresStorage");

        Self { storage, container }
    }
}

#[tokio::test]
async fn test_postgres_storage() {
    let fixture = PostgresTestFixture::new().await;
    Box::pin(crate::persist::tests::test_storage(Box::new(
        fixture.storage,
    )))
    .await;
}

#[tokio::test]
async fn test_watched_deposit_addresses() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_watched_deposit_addresses(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_leaf_recoveries() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_leaf_recoveries(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_unclaimed_deposits_crud() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_unclaimed_deposits_crud(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_deposit_refunds() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_deposit_refunds(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_instant_claim_status() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_instant_claim_status(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_deposit_max_claim_fee() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_deposit_max_claim_fee(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_type_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_payment_type_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_status_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_payment_status_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_asset_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_asset_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_timestamp_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_timestamp_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_spark_htlc_status_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_spark_htlc_status_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_lightning_htlc_details_and_status_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_lightning_htlc_details_and_status_filtering(Box::new(
        fixture.storage,
    ))
    .await;
}

#[tokio::test]
async fn test_conversion_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_conversion_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_token_transaction_type_filtering() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_token_transaction_type_filtering(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_combined_filters() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_combined_filters(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sort_order() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_sort_order(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_paged_payments_with_tied_timestamps() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_paged_payments_with_tied_timestamps(Box::new(fixture.storage))
        .await;
}

#[tokio::test]
async fn test_filtered_payments_offset() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_filtered_payments_offset(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_metadata() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_payment_metadata(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_details_update_persistence() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_payment_details_update_persistence(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_withdraw_details() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_withdraw_details(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_payment_terminal_status_is_not_replaced() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_payment_terminal_status_is_not_replaced(Box::new(fixture.storage))
        .await;
}

#[tokio::test]
async fn test_payment_metadata_merge() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_payment_metadata_merge(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_storage() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_sync_storage(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_cursor() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_sync_cursor(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_reset() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_sync_reset(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_sync_get_records() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_sync_get_records(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_contacts_crud() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_contacts_crud(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_paged_contacts_with_tied_names() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_paged_contacts_with_tied_names(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_cross_chain_swaps_crud() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_cross_chain_swaps_crud(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_conversion_status_persistence() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_conversion_status_persistence(Box::new(fixture.storage)).await;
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

    let fixture = PostgresTestFixture::new().await;

    // Insert a deposit brz_payments row directly via the pool, bypassing
    // insert_payment_in_tx so no brz_payment_details_deposit row is written.
    let client = fixture.storage.pool.get().await.expect("get_client");
    client
        .execute(
            "INSERT INTO brz_payments
                 (user_id, id, payment_type, status, amount, fees, timestamp, method)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            &[
                &TEST_IDENTITY_A.to_vec(),
                &"legacy-deposit-1",
                &"receive",
                &"completed",
                &"1000",
                &"0",
                &1_000_i64,
                &"deposit",
            ],
        )
        .await
        .expect("seed legacy deposit");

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

/// Two `PostgresStorage` instances with distinct identities sharing one
/// connection pool / DB. The container must be kept alive for the test.
struct TwoTenantFixture {
    a: PostgresStorage,
    b: PostgresStorage,
    #[allow(dead_code)]
    container: ContainerAsync<Postgres>,
}

impl TwoTenantFixture {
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

        let a = PostgresStorage::new_with_pool(pool.clone(), &TEST_IDENTITY_A, true)
            .await
            .expect("Failed to create tenant A");
        let b = PostgresStorage::new_with_pool(pool, &TEST_IDENTITY_B, true)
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

    // Each tenant's list contains only its own row.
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

    // get_payment_by_id is per-tenant: same id, different details, no leakage.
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

    // get_payment_by_invoice is also per-tenant.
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
    // get_contact for the shared id should return NotFound for B.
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
    // Deleting in B must not affect A.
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
    // Each tenant's get_payment_by_id surfaces its own lnurl metadata via
    // the SELECT_PAYMENT_SQL JOIN: confirms the lrm join is user-scoped.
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
    // B's pending queue must be empty.
    let b_pending = fx.b.get_pending_outgoing_changes(100).await.unwrap();
    assert!(
        b_pending.is_empty(),
        "tenant B must not see tenant A's pending outgoing"
    );
    // B's revision must be 0 even after A's queue is populated.
    assert_eq!(fx.b.get_last_revision().await.unwrap(), 0);

    // A completes the change with revision 1; B's revision remains untouched.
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

    // Incoming records: insert via A; B must not see them, and B's deletes
    // of an identical key must not affect A's.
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
    fx.b.delete_incoming_record(rec_b.clone()).await.unwrap(); // no-op for B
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

    // --- final cross-check: tenant B's full payment list still has only its row ---
    let list_b_final =
        fx.b.list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap();
    assert_eq!(list_b_final.len(), 1);
    assert_eq!(list_b_final[0].id, "pmt_shared_id");
}

#[tokio::test]
async fn test_insert_boltz_conversion_info() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_insert_boltz_conversion_info(Box::new(fixture.storage)).await;
}

#[tokio::test]
async fn test_update_boltz_status_to_completed() {
    let fixture = PostgresTestFixture::new().await;
    crate::persist::tests::test_update_boltz_status_to_completed(Box::new(fixture.storage)).await;
}

/// Generates a self-signed CA certificate in PEM format for testing.
fn generate_test_ca_pem(common_name: &str) -> String {
    let mut params = rcgen::CertificateParams::new(vec![]).expect("valid params");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, common_name);
    let cert = params
        .self_signed(&rcgen::KeyPair::generate().expect("valid keypair"))
        .expect("valid cert");
    cert.pem()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_migration_htlc_details() {
    use crate::{
        PaymentDetails, SparkHtlcStatus, Storage,
        persist::{StorageListPaymentsRequest, StoragePaymentDetailsFilter},
    };

    // Start a PostgreSQL container
    let container = Postgres::default()
        .start()
        .await
        .expect("Failed to start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("Failed to get host port");
    let connection_string =
        format!("host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres");

    // Step 1: Connect directly and apply migrations 1-6 (before the htlc_status backfill)
    {
        let (client, conn) = tokio_postgres::connect(&connection_string, tokio_postgres::NoTls)
            .await
            .expect("Failed to connect");
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                eprintln!("connection error: {e}");
            }
        });

        // Create the brz_schema_migrations table
        client
            .execute(
                "CREATE TABLE IF NOT EXISTS brz_schema_migrations (
                        version INTEGER PRIMARY KEY,
                        applied_at TIMESTAMPTZ DEFAULT NOW()
                    )",
                &[],
            )
            .await
            .unwrap();

        // Apply migrations 1-6 (index 0-5)
        let migrations = PostgresStorage::migrations(&TEST_IDENTITY_A);
        for (i, migration) in migrations.iter().take(6).enumerate() {
            let version = i32::try_from(i + 1).unwrap();
            for statement in migration {
                client.execute(statement.as_str(), &[]).await.unwrap();
            }
            client
                .execute(
                    "INSERT INTO brz_schema_migrations (version) VALUES ($1)",
                    &[&version],
                )
                .await
                .unwrap();
        }

        // Step 2: Insert Lightning payments with different statuses
        // Completed payment
        client
            .execute(
                "INSERT INTO brz_payments (id, payment_type, status, amount, fees, timestamp, method)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                &[
                    &"ln-completed",
                    &"send",
                    &"completed",
                    &"1000",
                    &"10",
                    &1_700_000_001_i64,
                    &"\"lightning\"",
                ],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO brz_payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey, preimage)
                     VALUES ($1, $2, $3, $4, $5)",
                &[
                    &"ln-completed",
                    &"lnbc_completed",
                    &"hash_completed_0123456789abcdef0123456789abcdef0123456789abcdef01234567",
                    &"03pubkey1",
                    &"preimage_completed",
                ],
            )
            .await
            .unwrap();

        // Pending payment
        client
            .execute(
                "INSERT INTO brz_payments (id, payment_type, status, amount, fees, timestamp, method)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                &[
                    &"ln-pending",
                    &"receive",
                    &"pending",
                    &"2000",
                    &"0",
                    &1_700_000_002_i64,
                    &"\"lightning\"",
                ],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO brz_payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey)
                     VALUES ($1, $2, $3, $4)",
                &[
                    &"ln-pending",
                    &"lnbc_pending",
                    &"hash_pending_0123456789abcdef0123456789abcdef0123456789abcdef012345678",
                    &"03pubkey2",
                ],
            )
            .await
            .unwrap();

        // Failed payment
        client
            .execute(
                "INSERT INTO brz_payments (id, payment_type, status, amount, fees, timestamp, method)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                &[
                    &"ln-failed",
                    &"send",
                    &"failed",
                    &"3000",
                    &"5",
                    &1_700_000_003_i64,
                    &"\"lightning\"",
                ],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO brz_payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey)
                     VALUES ($1, $2, $3, $4)",
                &[
                    &"ln-failed",
                    &"lnbc_failed",
                    &"hash_failed_0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                    &"03pubkey3",
                ],
            )
            .await
            .unwrap();
    }

    // Step 3: Open with PostgresStorage (triggers migration 7 - the backfill)
    let storage = PostgresStorage::new(
        PostgresStorageConfig::with_defaults(connection_string),
        &TEST_IDENTITY_A,
    )
    .await
    .expect("Failed to create PostgresStorage");

    // Step 4: Verify Completed → PreimageShared
    let completed = storage
        .get_payment_by_id("ln-completed".to_string())
        .await
        .unwrap();
    match &completed.details {
        Some(PaymentDetails::Lightning { htlc_details, .. }) => {
            assert_eq!(htlc_details.status, SparkHtlcStatus::PreimageShared);
            assert_eq!(htlc_details.expiry_time, 0);
            assert_eq!(
                htlc_details.payment_hash,
                "hash_completed_0123456789abcdef0123456789abcdef0123456789abcdef01234567"
            );
            assert_eq!(htlc_details.preimage.as_deref(), Some("preimage_completed"));
        }
        _ => panic!("Expected Lightning payment details for ln-completed"),
    }

    // Step 5: Verify Pending → WaitingForPreimage
    let pending = storage
        .get_payment_by_id("ln-pending".to_string())
        .await
        .unwrap();
    match &pending.details {
        Some(PaymentDetails::Lightning { htlc_details, .. }) => {
            assert_eq!(htlc_details.status, SparkHtlcStatus::WaitingForPreimage);
            assert_eq!(htlc_details.expiry_time, 0);
            assert_eq!(
                htlc_details.payment_hash,
                "hash_pending_0123456789abcdef0123456789abcdef0123456789abcdef012345678"
            );
            assert!(htlc_details.preimage.is_none());
        }
        _ => panic!("Expected Lightning payment details for ln-pending"),
    }

    // Step 6: Verify Failed → Returned
    let failed = storage
        .get_payment_by_id("ln-failed".to_string())
        .await
        .unwrap();
    match &failed.details {
        Some(PaymentDetails::Lightning { htlc_details, .. }) => {
            assert_eq!(htlc_details.status, SparkHtlcStatus::Returned);
            assert_eq!(htlc_details.expiry_time, 0);
        }
        _ => panic!("Expected Lightning payment details for ln-failed"),
    }

    // Step 7: Verify filtering by htlc_status works on migrated data
    let waiting_payments = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Lightning {
                htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(waiting_payments.len(), 1);
    assert_eq!(waiting_payments[0].id, "ln-pending");

    let preimage_shared = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Lightning {
                htlc_status: Some(vec![SparkHtlcStatus::PreimageShared]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(preimage_shared.len(), 1);
    assert_eq!(preimage_shared[0].id, "ln-completed");

    let returned = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Lightning {
                htlc_status: Some(vec![SparkHtlcStatus::Returned]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0].id, "ln-failed");
}

/// Migration backfill: an untyped (pre-migration) AMM `conversion_info`
/// row is upgraded to a tagged enum and reads back via the strict
/// `from_json_string_opt::<ConversionInfo>` path that `list_payments` /
/// `get_payment_by_id` use.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_migration_conversion_info_type_discriminator() {
    use crate::{ConversionInfo, ConversionStatus, PaymentDetails, Storage};

    let container = Postgres::default()
        .start()
        .await
        .expect("Failed to start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("Failed to get host port");
    let connection_string =
        format!("host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres");

    // Bring the DB up to the state right before the discriminator backfill.
    // Locate it by content so later appended migrations don't shift it off
    // the end.
    let migrations = PostgresStorage::migrations(&TEST_IDENTITY_A);
    let backfill_index = migrations
        .iter()
        .position(|m| m.iter().any(|s| s.contains("\"type\": \"amm\"")))
        .expect("conversion_info backfill migration present");
    {
        let (client, conn) = tokio_postgres::connect(&connection_string, tokio_postgres::NoTls)
            .await
            .expect("Failed to connect");
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                eprintln!("connection error: {e}");
            }
        });
        client
            .execute(
                "CREATE TABLE IF NOT EXISTS brz_schema_migrations (
                        version INTEGER PRIMARY KEY,
                        applied_at TIMESTAMPTZ DEFAULT NOW()
                    )",
                &[],
            )
            .await
            .unwrap();
        for (i, migration) in migrations.iter().take(backfill_index).enumerate() {
            let version = i32::try_from(i + 1).unwrap();
            for statement in migration {
                client.execute(statement.as_str(), &[]).await.unwrap();
            }
            client
                .execute(
                    "INSERT INTO brz_schema_migrations (version) VALUES ($1)",
                    &[&version],
                )
                .await
                .unwrap();
        }

        // Insert a Spark payment + an untyped (pre-migration) AMM row.
        // user_id is required (multi-tenant scoping migration is in the
        // applied set above).
        let user_id_bytes: &[u8] = &TEST_IDENTITY_A;
        client
            .execute(
                "INSERT INTO brz_payments (user_id, id, payment_type, status, amount, fees, timestamp, method, spark)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                &[
                    &user_id_bytes,
                    &"conv-migration-test",
                    &"send",
                    &"completed",
                    &"5000",
                    &"10",
                    &1_700_000_001_i64,
                    &"\"spark\"",
                    &true,
                ],
            )
            .await
            .unwrap();
        client
            .execute(
                "INSERT INTO brz_payment_details_spark (user_id, payment_id) VALUES ($1, $2)",
                &[&user_id_bytes, &"conv-migration-test"],
            )
            .await
            .unwrap();
        let untyped = serde_json::json!({
            "pool_id": "pool-pre",
            "conversion_id": "conv-pre",
            "status": "Completed",
            "fee": "42",
            "purpose": null,
        });
        client
            .execute(
                "INSERT INTO brz_payment_metadata (user_id, payment_id, conversion_info)
                     VALUES ($1, $2, $3)",
                &[&user_id_bytes, &"conv-migration-test", &untyped],
            )
            .await
            .unwrap();
    }

    // Now open via PostgresStorage to trigger the remaining backfill migration.
    let config = PostgresStorageConfig::with_defaults(connection_string);
    let storage = PostgresStorage::new(config, &TEST_IDENTITY_A)
        .await
        .unwrap();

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

#[test]
fn test_parse_valid_pem_in_storage() {
    let test_ca_pem = generate_test_ca_pem("testca1");
    let result = parse_pem_to_root_store(&test_ca_pem);
    assert!(result.is_ok(), "Expected valid PEM to parse successfully");
    let store = result.unwrap();
    assert_eq!(store.len(), 1, "Expected exactly one certificate in store");
}

/// Validates the real `SCHEMA_RENAMES` constant against a hand-rolled
/// snapshot of the pre-`brz_*` post-multi-tenant schema (i.e. a customer
/// upgrading from the version of the SDK immediately prior to this PR).
/// Seeds a payment, runs the SDK's `migrate()` (which fires the rename),
/// then verifies the renamed schema is functional via the storage trait.
///
/// A typo in `SCHEMA_RENAMES` (wrong table, index, or constraint name)
/// would fail here either at the rename step or when storage queries
/// hit a missing identifier.
#[tokio::test]
async fn test_rename_against_real_legacy_schema() {
    let container = Postgres::default()
        .start()
        .await
        .expect("Failed to start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("Failed to get host port");
    let connection_string =
        format!("host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres");

    // Seed the legacy (pre-prefix) post-multi-tenant schema directly.
    // Captures the state of a customer at the migration version
    // immediately prior to this PR: `schema_migrations` at version 16,
    // every table user_id-scoped, post-tenant indexes in place.
    let pool = create_pool(&PostgresStorageConfig::with_defaults(
        connection_string.clone(),
    ))
    .expect("create pool");
    let id_lit = format!("'\\x{}'::bytea", hex::encode(TEST_IDENTITY_A));
    {
        let client = pool.get().await.expect("get_conn");
        for stmt in legacy_schema_sql() {
            client
                .batch_execute(&stmt)
                .await
                .unwrap_or_else(|e| panic!("legacy schema setup failed at\n{stmt}\n=> {e}"));
        }
        // Seed: a payment + a setting. Both must survive the rename
        // and be readable via the storage trait after.
        client
            .execute(
                &format!(
                    "INSERT INTO payments
                         (user_id, id, payment_type, status, amount, fees, timestamp, method)
                         VALUES ({id_lit}, 'p1', 'receive', 'completed', '1000', '0', 100, 'lightning')"
                ),
                &[],
            )
            .await
            .expect("seed payment");
        client
            .execute(
                &format!(
                    "INSERT INTO settings (user_id, key, value)
                         VALUES ({id_lit}, 'seed_key', 'seed_value')"
                ),
                &[],
            )
            .await
            .expect("seed setting");
    }

    // Build storage with run_migration=true: fires the rename block,
    // then run_migrations sees schema_migrations at version 16 (now
    // renamed to brz_schema_migrations) and runs only migrations strictly
    // newer than 16 (currently: migration 17, which moves deposit details
    // into the brz_payment_details_deposit table).
    let storage = PostgresStorage::new(
        PostgresStorageConfig::with_defaults(connection_string),
        &TEST_IDENTITY_A,
    )
    .await
    .expect("migrate against legacy schema");

    // Legacy tracker is gone; new one carries the same version row.
    let client = pool.get().await.expect("get_conn");
    let legacy_gone: bool = client
        .query_one(
            "SELECT NOT EXISTS (SELECT 1 FROM information_schema.tables
                                    WHERE table_schema = current_schema()
                                      AND table_name = 'schema_migrations')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(legacy_gone, "legacy schema_migrations must be renamed");

    let version: i32 = client
        .query_one("SELECT MAX(version) FROM brz_schema_migrations", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(version, 28, "migration version must advance to 28");

    // Seed payment row is preserved on the renamed table: proves the
    // table + PK constraint rename worked and the columns line up.
    let payment_row_count: i64 = client
        .query_one("SELECT COUNT(*) FROM brz_payments WHERE id = 'p1'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(payment_row_count, 1, "seed payment must survive rename");

    // Settings round-trip via the trait: proves brz_settings is wired.
    let setting = storage
        .get_cached_item("seed_key".to_string())
        .await
        .expect("get_cached_item");
    assert_eq!(setting.as_deref(), Some("seed_value"));

    // Write through the trait: proves the post-rename schema accepts
    // new writes via every index/constraint the SDK uses.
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

/// Hand-rolled snapshot of the pre-PR schema in its terminal
/// (post-multi-tenant, version-16) state. Maintained alongside
/// `SCHEMA_RENAMES`: when adding a new table, index, or constraint
/// to the SDK schema, mirror the addition here so this test continues
/// to validate that the rename map covers it.
#[allow(clippy::too_many_lines)]
fn legacy_schema_sql() -> Vec<String> {
    vec![
        "CREATE TABLE schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TIMESTAMPTZ DEFAULT NOW()
            )"
        .to_string(),
        "INSERT INTO schema_migrations (version)
             SELECT generate_series(1, 16)"
            .to_string(),
        "CREATE TABLE payments (
                user_id BYTEA NOT NULL,
                id TEXT NOT NULL,
                payment_type TEXT NOT NULL,
                status TEXT NOT NULL,
                amount TEXT NOT NULL,
                fees TEXT NOT NULL,
                timestamp BIGINT NOT NULL,
                method TEXT,
                withdraw_tx_id TEXT,
                deposit_tx_id TEXT,
                spark BOOLEAN,
                PRIMARY KEY (user_id, id)
            )"
        .to_string(),
        "CREATE INDEX idx_payments_user_timestamp ON payments(user_id, timestamp)".to_string(),
        "CREATE INDEX idx_payments_user_payment_type ON payments(user_id, payment_type)"
            .to_string(),
        "CREATE INDEX idx_payments_user_status ON payments(user_id, status)".to_string(),
        "CREATE TABLE settings (
                user_id BYTEA NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY (user_id, key)
            )"
        .to_string(),
        "CREATE TABLE unclaimed_deposits (
                user_id BYTEA NOT NULL,
                txid TEXT NOT NULL,
                vout INTEGER NOT NULL,
                amount_sats BIGINT,
                claim_error JSONB,
                refund_tx TEXT,
                refund_tx_id TEXT,
                is_mature BOOLEAN NOT NULL DEFAULT TRUE,
                PRIMARY KEY (user_id, txid, vout)
            )"
        .to_string(),
        "CREATE TABLE payment_metadata (
                user_id BYTEA NOT NULL,
                payment_id TEXT NOT NULL,
                parent_payment_id TEXT,
                lnurl_pay_info JSONB,
                lnurl_withdraw_info JSONB,
                lnurl_description TEXT,
                conversion_info JSONB,
                conversion_status TEXT,
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE INDEX idx_payment_metadata_user_parent
             ON payment_metadata(user_id, parent_payment_id)"
            .to_string(),
        "CREATE TABLE payment_details_lightning (
                user_id BYTEA NOT NULL,
                payment_id TEXT NOT NULL,
                invoice TEXT NOT NULL,
                payment_hash TEXT NOT NULL,
                destination_pubkey TEXT NOT NULL,
                description TEXT,
                htlc_status TEXT NOT NULL DEFAULT 'WaitingForPreimage',
                htlc_expiry_time BIGINT NOT NULL DEFAULT 0,
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE INDEX idx_payment_details_lightning_user_invoice
             ON payment_details_lightning(user_id, invoice)"
            .to_string(),
        "CREATE INDEX idx_payment_details_lightning_user_payment_hash
             ON payment_details_lightning(user_id, payment_hash)"
            .to_string(),
        "CREATE TABLE payment_details_token (
                user_id BYTEA NOT NULL,
                payment_id TEXT NOT NULL,
                metadata JSONB NOT NULL,
                tx_hash TEXT NOT NULL,
                invoice_details JSONB,
                tx_type TEXT NOT NULL DEFAULT 'transfer',
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE TABLE payment_details_spark (
                user_id BYTEA NOT NULL,
                payment_id TEXT NOT NULL,
                invoice_details JSONB,
                htlc_details JSONB,
                PRIMARY KEY (user_id, payment_id)
            )"
        .to_string(),
        "CREATE TABLE lnurl_receive_metadata (
                user_id BYTEA NOT NULL,
                payment_hash TEXT NOT NULL,
                nostr_zap_request TEXT,
                nostr_zap_receipt TEXT,
                sender_comment TEXT,
                PRIMARY KEY (user_id, payment_hash)
            )"
        .to_string(),
        "CREATE TABLE sync_revision (
                user_id BYTEA NOT NULL,
                revision BIGINT NOT NULL DEFAULT 0,
                PRIMARY KEY (user_id)
            )"
        .to_string(),
        "CREATE TABLE sync_outgoing (
                user_id BYTEA NOT NULL,
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time BIGINT NOT NULL,
                updated_fields_json JSONB NOT NULL,
                revision BIGINT NOT NULL
            )"
        .to_string(),
        "CREATE INDEX idx_sync_outgoing_user_record_type_data_id
             ON sync_outgoing(user_id, record_type, data_id)"
            .to_string(),
        "CREATE TABLE sync_state (
                user_id BYTEA NOT NULL,
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSONB NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY (user_id, record_type, data_id)
            )"
        .to_string(),
        "CREATE TABLE sync_incoming (
                user_id BYTEA NOT NULL,
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSONB NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY (user_id, record_type, data_id, revision)
            )"
        .to_string(),
        "CREATE INDEX idx_sync_incoming_user_revision
             ON sync_incoming(user_id, revision)"
            .to_string(),
        "CREATE TABLE contacts (
                user_id BYTEA NOT NULL,
                id TEXT NOT NULL,
                name TEXT NOT NULL,
                payment_identifier TEXT NOT NULL,
                created_at BIGINT NOT NULL,
                updated_at BIGINT NOT NULL,
                PRIMARY KEY (user_id, id)
            )"
        .to_string(),
    ]
}

/// End-to-end rename against a **pre-multi-tenant** legacy schema
/// (version=15): unprefixed tables without `user_id`, pre-tenant
/// indexes only. After `migrate()`, the rename moves pre-tenant indexes
/// under `brz_*`, then migration 16 (multi-tenant) drops them and
/// creates `brz_*_user_*` variants. No unprefixed `idx_*` should
/// survive on any brz_ table.
#[tokio::test]
async fn test_rename_against_pre_tenant_legacy_schema() {
    let container = Postgres::default()
        .start()
        .await
        .expect("Failed to start PostgreSQL container");
    let host_port = container
        .get_host_port_ipv4(5432)
        .await
        .expect("Failed to get host port");
    let connection_string =
        format!("host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres");

    let pool = create_pool(&PostgresStorageConfig::with_defaults(
        connection_string.clone(),
    ))
    .expect("create pool");
    {
        let client = pool.get().await.expect("get_conn");
        for stmt in pre_tenant_legacy_schema_sql() {
            client.batch_execute(&stmt).await.unwrap_or_else(|e| {
                panic!("pre-tenant legacy schema setup failed at\n{stmt}\n=> {e}")
            });
        }
        // Seed data must survive the rename + the multi-tenant
        // migration's user_id backfill.
        client
            .execute(
                "INSERT INTO payments
                     (id, payment_type, status, amount, fees, timestamp, method)
                     VALUES ('p1', 'receive', 'completed', '1000', '0', 100, 'lightning')",
                &[],
            )
            .await
            .expect("seed payment");
        client
            .execute(
                "INSERT INTO settings (key, value) VALUES ('seed_key', 'seed_value')",
                &[],
            )
            .await
            .expect("seed setting");
    }

    // Build storage with run_migration=true: fires rename then runs
    // migration 16 (the only one left after seed at version=15).
    let storage = PostgresStorage::new(
        PostgresStorageConfig::with_defaults(connection_string),
        &TEST_IDENTITY_A,
    )
    .await
    .expect("migrate against pre-tenant schema");

    let client = pool.get().await.expect("get_conn");

    // The bug check: no unprefixed `idx_*` index should remain on any
    // brz_ table after the rename + multi-tenant migration.
    let orphan_rows = client
        .query(
            "SELECT indexname, tablename FROM pg_indexes
                 WHERE schemaname = current_schema()
                   AND tablename LIKE 'brz_%'
                   AND indexname LIKE 'idx_%'",
            &[],
        )
        .await
        .expect("scan orphan indexes");
    let orphans: Vec<(String, String)> = orphan_rows
        .iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
        .collect();
    assert!(
        orphans.is_empty(),
        "found orphan unprefixed indexes after upgrade: {orphans:?}"
    );

    // Migration version advanced from 15 through 18 (16: multi-tenant scope,
    // 17: brz_payment_details_deposit table, 18: conversion_info
    // type-discriminator backfill, 19: brz_cross_chain_swaps table).
    let version: i32 = client
        .query_one("SELECT MAX(version) FROM brz_schema_migrations", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(version, 28, "migration must advance to 28");

    // Seed data preserved (multi-tenant backfilled user_id to current tenant).
    let payment_count: i64 = client
        .query_one("SELECT COUNT(*) FROM brz_payments WHERE id = 'p1'", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(payment_count, 1, "seed payment must survive upgrade");

    let setting = storage
        .get_cached_item("seed_key".to_string())
        .await
        .expect("get_cached_item");
    assert_eq!(setting.as_deref(), Some("seed_value"));
}

/// Pre-multi-tenant schema snapshot (version=15): unprefixed tables
/// without `user_id`, pre-tenant indexes, no post-tenant indexes.
/// Captures the SDK schema state just before migration 16.
#[allow(clippy::too_many_lines)]
fn pre_tenant_legacy_schema_sql() -> Vec<String> {
    vec![
        "CREATE TABLE schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at TIMESTAMPTZ DEFAULT NOW()
            )"
        .to_string(),
        "INSERT INTO schema_migrations (version)
             SELECT generate_series(1, 15)"
            .to_string(),
        // Core tables (migration 1): no user_id, simple PKs.
        "CREATE TABLE payments (
                id TEXT PRIMARY KEY,
                payment_type TEXT NOT NULL,
                status TEXT NOT NULL,
                amount TEXT NOT NULL,
                fees TEXT NOT NULL,
                timestamp BIGINT NOT NULL,
                method TEXT,
                withdraw_tx_id TEXT,
                deposit_tx_id TEXT,
                spark BOOLEAN
            )"
        .to_string(),
        "CREATE TABLE settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )"
        .to_string(),
        "CREATE TABLE unclaimed_deposits (
                txid TEXT NOT NULL,
                vout INTEGER NOT NULL,
                amount_sats BIGINT,
                claim_error JSONB,
                refund_tx TEXT,
                refund_tx_id TEXT,
                is_mature BOOLEAN NOT NULL DEFAULT TRUE,
                PRIMARY KEY (txid, vout)
            )"
        .to_string(),
        "CREATE TABLE payment_metadata (
                payment_id TEXT PRIMARY KEY,
                parent_payment_id TEXT,
                lnurl_pay_info JSONB,
                lnurl_withdraw_info JSONB,
                lnurl_description TEXT,
                conversion_info JSONB,
                conversion_status TEXT
            )"
        .to_string(),
        "CREATE TABLE payment_details_lightning (
                payment_id TEXT PRIMARY KEY,
                invoice TEXT NOT NULL,
                payment_hash TEXT NOT NULL,
                destination_pubkey TEXT NOT NULL,
                description TEXT,
                htlc_status TEXT NOT NULL DEFAULT 'WaitingForPreimage',
                htlc_expiry_time BIGINT NOT NULL DEFAULT 0
            )"
        .to_string(),
        "CREATE TABLE payment_details_token (
                payment_id TEXT PRIMARY KEY,
                metadata JSONB NOT NULL,
                tx_hash TEXT NOT NULL,
                invoice_details JSONB,
                tx_type TEXT NOT NULL DEFAULT 'transfer'
            )"
        .to_string(),
        "CREATE TABLE payment_details_spark (
                payment_id TEXT PRIMARY KEY,
                invoice_details JSONB,
                htlc_details JSONB
            )"
        .to_string(),
        "CREATE TABLE lnurl_receive_metadata (
                payment_hash TEXT PRIMARY KEY,
                nostr_zap_request TEXT,
                nostr_zap_receipt TEXT,
                sender_comment TEXT
            )"
        .to_string(),
        // Sync tables (migration 2): including pre-tenant indexes.
        "CREATE TABLE sync_revision (
                id INTEGER PRIMARY KEY DEFAULT 1,
                revision BIGINT NOT NULL DEFAULT 0,
                CHECK (id = 1)
            )"
        .to_string(),
        "INSERT INTO sync_revision (id, revision) VALUES (1, 0)".to_string(),
        "CREATE TABLE sync_outgoing (
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time BIGINT NOT NULL,
                updated_fields_json JSONB NOT NULL,
                revision BIGINT NOT NULL
            )"
        .to_string(),
        "CREATE INDEX idx_sync_outgoing_data_id_record_type
             ON sync_outgoing(record_type, data_id)"
            .to_string(),
        "CREATE TABLE sync_state (
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSONB NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY(record_type, data_id)
            )"
        .to_string(),
        "CREATE TABLE sync_incoming (
                record_type TEXT NOT NULL,
                data_id TEXT NOT NULL,
                schema_version TEXT NOT NULL,
                commit_time BIGINT NOT NULL,
                data JSONB NOT NULL,
                revision BIGINT NOT NULL,
                PRIMARY KEY(record_type, data_id, revision)
            )"
        .to_string(),
        "CREATE INDEX idx_sync_incoming_revision ON sync_incoming(revision)".to_string(),
        // Pre-tenant indexes on payments etc. (migration 3).
        "CREATE INDEX idx_payments_timestamp ON payments(timestamp)".to_string(),
        "CREATE INDEX idx_payments_payment_type ON payments(payment_type)".to_string(),
        "CREATE INDEX idx_payments_status ON payments(status)".to_string(),
        "CREATE INDEX idx_payment_details_lightning_invoice
             ON payment_details_lightning(invoice)"
            .to_string(),
        "CREATE INDEX idx_payment_metadata_parent
             ON payment_metadata(parent_payment_id)"
            .to_string(),
        // Migration 10 index on payment_hash.
        "CREATE INDEX idx_payment_details_lightning_payment_hash
             ON payment_details_lightning(payment_hash)"
            .to_string(),
        // Migration 11 contacts table.
        "CREATE TABLE contacts (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                payment_identifier TEXT NOT NULL,
                created_at BIGINT NOT NULL,
                updated_at BIGINT NOT NULL
            )"
        .to_string(),
    ]
}
