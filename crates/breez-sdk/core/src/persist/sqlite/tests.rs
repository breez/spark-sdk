use crate::{
    SqliteStorage, Storage,
    persist::{ObjectCacheRepository, PaymentMetadata},
};
use std::{path::PathBuf, sync::Arc};

/// Helper function to create a temporary directory for tests
/// Uses std library to avoid external dependency
fn create_temp_dir(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    // Use UUID for uniqueness to avoid conflicts between parallel tests
    path.push(format!("breez-test-{}-{}", name, uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

#[tokio::test]
async fn test_storage() {
    let temp_dir = create_temp_dir("sqlite_storage");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    Box::pin(crate::persist::tests::test_storage(Box::new(storage))).await;
}

#[tokio::test]
async fn test_watched_deposit_addresses() {
    let temp_dir = create_temp_dir("sqlite_storage_watched_addresses");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_watched_deposit_addresses(Box::new(storage)).await;
}

#[tokio::test]
async fn test_leaf_recoveries() {
    let temp_dir = create_temp_dir("sqlite_storage_leaf_recoveries");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_leaf_recoveries(Box::new(storage)).await;
}

#[tokio::test]
async fn test_unclaimed_deposits_crud() {
    let temp_dir = create_temp_dir("sqlite_storage_deposits");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_unclaimed_deposits_crud(Box::new(storage)).await;
}

#[tokio::test]
async fn test_deposit_refunds() {
    let temp_dir = create_temp_dir("sqlite_storage_refund_tx");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_deposit_refunds(Box::new(storage)).await;
}

#[tokio::test]
async fn test_instant_claim_status() {
    let temp_dir = create_temp_dir("sqlite_storage_instant_claim");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_instant_claim_status(Box::new(storage)).await;
}

#[tokio::test]
async fn test_deposit_max_claim_fee() {
    let temp_dir = create_temp_dir("sqlite_storage_max_claim_fee");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_deposit_max_claim_fee(Box::new(storage)).await;
}

#[tokio::test]
async fn test_payment_type_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_type_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_payment_type_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_payment_status_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_status_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_payment_status_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_payment_asset_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_asset_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_asset_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_timestamp_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_timestamp_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_timestamp_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_spark_htlc_status_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_htlc_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_spark_htlc_status_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_lightning_htlc_details_and_status_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_htlc_details");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_lightning_htlc_details_and_status_filtering(Box::new(storage))
        .await;
}

#[tokio::test]
async fn test_conversion_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_conversion_refund_needed_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_conversion_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_token_transaction_type_filtering() {
    let temp_dir = create_temp_dir("sqlite_storage_token_transaction_type_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_token_transaction_type_filtering(Box::new(storage)).await;
}

#[tokio::test]
async fn test_combined_filters() {
    let temp_dir = create_temp_dir("sqlite_storage_combined_filter");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_combined_filters(Box::new(storage)).await;
}

#[tokio::test]
async fn test_sort_order() {
    let temp_dir = create_temp_dir("sqlite_storage_sort_order");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_sort_order(Box::new(storage)).await;
}

#[tokio::test]
async fn test_paged_payments_with_tied_timestamps() {
    let temp_dir = create_temp_dir("sqlite_storage_paged_payments_with_tied_timestamps");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_paged_payments_with_tied_timestamps(Box::new(storage)).await;
}

#[tokio::test]
async fn test_filtered_payments_offset() {
    let temp_dir = create_temp_dir("sqlite_storage_filtered_payments_offset");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_filtered_payments_offset(Box::new(storage)).await;
}

#[tokio::test]
async fn test_payment_metadata() {
    let temp_dir = create_temp_dir("sqlite_storage_payment_request_metadata");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_payment_metadata(Box::new(storage)).await;
}

/// Not in the shared suite: a `MySQL` settings key cannot hold a whole invoice.
#[tokio::test]
async fn test_payment_metadata_saved_under_the_whole_invoice() {
    let temp_dir = create_temp_dir("sqlite_storage_payment_metadata_whole_invoice");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let cache = ObjectCacheRepository::new(Arc::clone(&storage));
    let invoice = "s".repeat(300);
    let whole_invoice_key = format!("payment_metadata-{invoice}");
    let metadata = |description: &str| PaymentMetadata {
        lnurl_description: Some(description.to_string()),
        ..Default::default()
    };
    storage
        .set_cached_item(
            whole_invoice_key.clone(),
            serde_json::to_string(&metadata("older")).unwrap(),
        )
        .await
        .unwrap();

    let fetched = cache.fetch_payment_metadata(&invoice).await.unwrap();
    assert_eq!(fetched.unwrap().lnurl_description.as_deref(), Some("older"));

    cache
        .save_payment_metadata(&invoice, &metadata("newer"))
        .await
        .unwrap();
    let fetched = cache.fetch_payment_metadata(&invoice).await.unwrap();
    assert_eq!(fetched.unwrap().lnurl_description.as_deref(), Some("newer"));

    cache.delete_payment_metadata(&invoice).await.unwrap();
    assert!(
        cache
            .fetch_payment_metadata(&invoice)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        storage
            .get_cached_item(whole_invoice_key)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn test_payment_details_update_persistence() {
    let temp_dir = create_temp_dir("sqlite_storage_payment_details_update");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_payment_details_update_persistence(Box::new(storage)).await;
}

#[tokio::test]
async fn test_withdraw_details() {
    let temp_dir = create_temp_dir("sqlite_storage_withdraw_details");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_withdraw_details(Box::new(storage)).await;
}

#[tokio::test]
async fn test_payment_terminal_status_is_not_replaced() {
    let temp_dir = create_temp_dir("sqlite_storage_payment_terminal_guard");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_payment_terminal_status_is_not_replaced(Box::new(storage)).await;
}

#[tokio::test]
async fn test_sync_storage() {
    let temp_dir = create_temp_dir("sqlite_sync_storage");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_sync_storage(Box::new(storage)).await;
}

#[tokio::test]
async fn test_sync_cursor() {
    let temp_dir = create_temp_dir("sqlite_sync_cursor");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_sync_cursor(Box::new(storage)).await;
}

#[tokio::test]
async fn test_sync_reset() {
    let temp_dir = create_temp_dir("sqlite_sync_reset");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_sync_reset(Box::new(storage)).await;
}

#[tokio::test]
async fn test_sync_get_records() {
    let temp_dir = create_temp_dir("sqlite_sync_get_records");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_sync_get_records(Box::new(storage)).await;
}

#[tokio::test]
async fn test_payment_metadata_merge() {
    let temp_dir = create_temp_dir("sqlite_payment_metadata_merge");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_payment_metadata_merge(Box::new(storage)).await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_migration_tx_type() {
    use crate::{
        Payment, PaymentDetails, PaymentMethod, PaymentStatus, PaymentTokenMetadata, PaymentType,
        Storage, TokenTransactionType,
        persist::{StorageListPaymentsRequest, StoragePaymentDetailsFilter},
    };
    use rusqlite::{Connection, params};
    use rusqlite_migration::{M, Migrations};

    let temp_dir = create_temp_dir("sqlite_migration_tx_type");
    let db_path = temp_dir.join(super::DEFAULT_DB_FILENAME);

    // Step 1: Create database at version 21 (before tx_type migration)
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let migrations_before_tx_type: Vec<_> = SqliteStorage::current_migrations()
            .iter()
            .take(22) // Migrations 0-21 (index 22 is the tx_type migration)
            .map(|s| M::up(s))
            .collect();
        let migrations = Migrations::new(migrations_before_tx_type);
        migrations.to_latest(&mut conn).unwrap();
    }

    // Step 2: Insert a token payment WITHOUT tx_type column
    {
        let conn = Connection::open(&db_path).unwrap();

        // Insert into payments table
        conn.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                "token-migration-test",
                "send",
                "completed",
                "5000",
                "10",
                1_234_567_890_i64,
                "\"token\""
            ],
        )
        .unwrap();

        // Insert into payment_details_token WITHOUT tx_type (pre-migration)
        let metadata = serde_json::json!({
            "identifier": "test-token-id",
            "issuer_public_key": format!("02{}", "a".repeat(64)),
            "name": "Test Token",
            "ticker": "TST",
            "decimals": 8,
            "max_supply": 1_000_000_u128,
            "is_freezable": false
        });

        conn.execute(
            "INSERT INTO payment_details_token (payment_id, metadata, tx_hash)
                 VALUES (?, ?, ?)",
            params![
                "token-migration-test",
                metadata.to_string(),
                "0xabcdef1234567890"
            ],
        )
        .unwrap();
    }

    // Step 3: Open with SqliteStorage (triggers migration to latest)
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    // Step 4: Verify the migrated token payment
    let migrated_payment = storage
        .get_payment_by_id("token-migration-test".to_string())
        .await
        .unwrap();

    assert_eq!(migrated_payment.id, "token-migration-test");
    assert_eq!(migrated_payment.amount, 5000);
    assert_eq!(migrated_payment.fees, 10);
    assert_eq!(migrated_payment.status, PaymentStatus::Completed);
    assert_eq!(migrated_payment.payment_type, PaymentType::Send);
    assert_eq!(migrated_payment.method, PaymentMethod::Token);

    // Verify token payment details have the default txType
    match migrated_payment.details {
        Some(PaymentDetails::Token {
            metadata,
            tx_hash,
            tx_type,
            ..
        }) => {
            assert_eq!(metadata.identifier, "test-token-id");
            assert_eq!(metadata.name, "Test Token");
            assert_eq!(metadata.ticker, "TST");
            assert_eq!(metadata.decimals, 8);
            assert_eq!(tx_hash, "0xabcdef1234567890");
            // Key assertion: migration added default tx_type
            assert_eq!(
                tx_type,
                TokenTransactionType::Transfer,
                "Migration should add default txType 'transfer' to token payments"
            );
        }
        _ => panic!("Expected Token payment details"),
    }

    // Step 5: Insert a new token payment with explicit tx_type
    let new_payment = Payment {
        id: "new-token-payment".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 8000,
        fees: 20,
        timestamp: 1_234_567_891,
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: PaymentTokenMetadata {
                identifier: "another-token-id".to_string(),
                issuer_public_key: format!("02{}", "b".repeat(64)),
                name: "Another Token".to_string(),
                ticker: "ATK".to_string(),
                decimals: 6,
                max_supply: 2_000_000,
                is_freezable: true,
            },
            tx_hash: "0x1111222233334444".to_string(),
            tx_type: TokenTransactionType::Mint,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage.apply_payment_update(new_payment).await.unwrap();

    // Step 6: List all payments
    let request = StorageListPaymentsRequest {
        type_filter: None,
        status_filter: None,
        asset_filter: None,
        payment_details_filter: None,
        conversion_status_filter: None,
        from_timestamp: None,
        to_timestamp: None,
        offset: None,
        limit: None,
        sort_ascending: Some(true),
    };

    let payments = storage.list_payments(request).await.unwrap();
    assert_eq!(payments.len(), 2, "Should have both payments");

    // Verify migrated payment has Transfer type
    let migrated = payments
        .iter()
        .find(|p| p.id == "token-migration-test")
        .unwrap();
    match &migrated.details {
        Some(PaymentDetails::Token { tx_type, .. }) => {
            assert_eq!(*tx_type, TokenTransactionType::Transfer);
        }
        _ => panic!("Expected Token payment details"),
    }

    // Verify new payment has Mint type
    let new = payments
        .iter()
        .find(|p| p.id == "new-token-payment")
        .unwrap();
    match &new.details {
        Some(PaymentDetails::Token { tx_type, .. }) => {
            assert_eq!(*tx_type, TokenTransactionType::Mint);
        }
        _ => panic!("Expected Token payment details"),
    }

    // Step 7: Test filtering by token transaction type
    let transfer_filter = StorageListPaymentsRequest {
        type_filter: None,
        status_filter: None,
        asset_filter: None,
        payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Token {
            conversion_filter: None,
            tx_hash: None,
            tx_type: Some(TokenTransactionType::Transfer),
        }]),
        conversion_status_filter: None,
        from_timestamp: None,
        to_timestamp: None,
        offset: None,
        limit: None,
        sort_ascending: Some(true),
    };

    let transfer_payments = storage.list_payments(transfer_filter).await.unwrap();
    assert_eq!(
        transfer_payments.len(),
        1,
        "Should find only the Transfer payment"
    );
    assert_eq!(transfer_payments[0].id, "token-migration-test");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn test_migration_htlc_details() {
    use crate::{
        PaymentDetails, SparkHtlcStatus, Storage,
        persist::{StorageListPaymentsRequest, StoragePaymentDetailsFilter},
    };
    use rusqlite::{Connection, params};
    use rusqlite_migration::{M, Migrations};

    let temp_dir = create_temp_dir("sqlite_migration_htlc_details");
    let db_path = temp_dir.join(super::DEFAULT_DB_FILENAME);

    // Step 1: Create database at version 23 (before the htlc_status backfill migration)
    // This includes the ALTER TABLE that adds htlc_status and htlc_expiry_time columns (migration 22)
    // but not the backfill UPDATE (migration 23).
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let migrations_before_backfill: Vec<_> = SqliteStorage::current_migrations()
            .iter()
            .take(23) // Migrations 0-22
            .map(|s| M::up(s))
            .collect();
        let migrations = Migrations::new(migrations_before_backfill);
        migrations.to_latest(&mut conn).unwrap();
    }

    // Step 2: Insert Lightning payments with different statuses to test all branches
    {
        let conn = Connection::open(&db_path).unwrap();

        // Insert a Completed Lightning payment
        conn.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                "ln-completed",
                "send",
                "completed",
                "1000",
                "10",
                1_700_000_001_i64,
                "\"lightning\""
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey, preimage)
                 VALUES (?, ?, ?, ?, ?)",
            params![
                "ln-completed",
                "lnbc_completed",
                "hash_completed_0123456789abcdef0123456789abcdef0123456789abcdef01234567",
                "03pubkey1",
                "preimage_completed"
            ],
        )
        .unwrap();

        // Insert a Pending Lightning payment
        conn.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                "ln-pending",
                "receive",
                "pending",
                "2000",
                "0",
                1_700_000_002_i64,
                "\"lightning\""
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey)
                 VALUES (?, ?, ?, ?)",
            params![
                "ln-pending",
                "lnbc_pending",
                "hash_pending_0123456789abcdef0123456789abcdef0123456789abcdef012345678",
                "03pubkey2"
            ],
        )
        .unwrap();

        // Insert a Failed Lightning payment
        conn.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![
                "ln-failed",
                "send",
                "failed",
                "3000",
                "5",
                1_700_000_003_i64,
                "\"lightning\""
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payment_details_lightning (payment_id, invoice, payment_hash, destination_pubkey)
                 VALUES (?, ?, ?, ?)",
            params![
                "ln-failed",
                "lnbc_failed",
                "hash_failed_0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                "03pubkey3"
            ],
        )
        .unwrap();
    }

    // Step 3: Open with SqliteStorage (triggers migration 23 - the backfill)
    let storage = SqliteStorage::new(&temp_dir).unwrap();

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

#[tokio::test]
async fn test_cross_chain_swaps_crud() {
    let temp_dir = create_temp_dir("cross_chain_swaps_crud");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_cross_chain_swaps_crud(Box::new(storage)).await;
}

#[tokio::test]
async fn test_contacts_crud() {
    let temp_dir = create_temp_dir("contacts_crud");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_contacts_crud(Box::new(storage)).await;
}

#[tokio::test]
async fn test_paged_contacts_with_tied_names() {
    let temp_dir = create_temp_dir("paged_contacts_with_tied_names");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_paged_contacts_with_tied_names(Box::new(storage)).await;
}

/// Migration backfill: an untyped (pre-migration) AMM `conversion_info`
/// row is upgraded to a tagged enum and reads back via the strict
/// `from_json_string_opt::<ConversionInfo>` path that `list_payments` /
/// `get_payment_by_id` use.
#[tokio::test]
async fn test_migration_conversion_info_type_discriminator() {
    use crate::{ConversionInfo, ConversionStatus, PaymentDetails, Storage};
    use rusqlite::{Connection, params};
    use rusqlite_migration::{M, Migrations};

    let temp_dir = create_temp_dir("sqlite_migration_conversion_info_discriminator");
    let db_path = temp_dir.join(super::DEFAULT_DB_FILENAME);

    // Step 1: bring the database up to the state before the discriminator
    // backfill: the conversion_info column exists, but no `"type"` tag has
    // been backfilled yet.
    // Locate it by content so later appended migrations don't shift it off
    // the end.
    let backfill_index = SqliteStorage::current_migrations()
        .iter()
        .position(|s| s.contains("'$.type', 'amm'"))
        .expect("conversion_info backfill migration present");
    {
        let mut conn = Connection::open(&db_path).unwrap();
        let migrations_before_backfill: Vec<_> = SqliteStorage::current_migrations()
            .iter()
            .take(backfill_index)
            .map(|s| M::up(s))
            .collect();
        let migrations = Migrations::new(migrations_before_backfill);
        migrations.to_latest(&mut conn).unwrap();
    }

    // Step 2: insert a payment + a pre-migration conversion_info row
    // (no `"type"` tag: the shape an older SDK would have written).
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method, spark)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                "conv-migration-test",
                "send",
                "completed",
                "5000",
                "10",
                1_234_567_890_i64,
                "\"spark\"",
                1_i32
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payment_details_spark (payment_id) VALUES (?)",
            params!["conv-migration-test"],
        )
        .unwrap();

        let untyped_conversion_info = serde_json::json!({
            "pool_id": "pool-pre",
            "conversion_id": "conv-pre",
            "status": "Completed",
            "fee": "42",
            "purpose": null,
        });
        conn.execute(
            "INSERT INTO payment_metadata (payment_id, conversion_info)
                 VALUES (?, ?)",
            params!["conv-migration-test", untyped_conversion_info.to_string()],
        )
        .unwrap();
    }

    // Step 3: open with `SqliteStorage` so the backfill migration runs.
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    // Step 4: read back via the strict tagged-enum path.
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

#[tokio::test]
async fn test_conversion_status_persistence() {
    let temp_dir = create_temp_dir("sqlite_conversion_status_persistence");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    crate::persist::tests::test_conversion_status_persistence(Box::new(storage)).await;
}

#[tokio::test]
async fn test_insert_boltz_conversion_info() {
    let temp_dir = create_temp_dir("sqlite_insert_boltz_conversion_info");
    let storage = SqliteStorage::new(&temp_dir).unwrap();
    crate::persist::tests::test_insert_boltz_conversion_info(Box::new(storage)).await;
}

#[tokio::test]
async fn test_update_boltz_status_to_completed() {
    let temp_dir = create_temp_dir("sqlite_update_boltz_status_to_completed");
    let storage = SqliteStorage::new(&temp_dir).unwrap();
    crate::persist::tests::test_update_boltz_status_to_completed(Box::new(storage)).await;
}

/// Simulates the post-migration state for a legacy deposit: a row exists in
/// `payments` with `method = 'deposit'` but no matching `payment_details_deposit`
/// row (the SSP `user_request` hasn't been re-fetched yet). `list_payments` must
/// return the payment with `details: None` and `method: Deposit` preserved,
/// rather than failing the whole call.
#[tokio::test]
async fn test_legacy_deposit_without_details_row_returns_none() {
    use crate::PaymentMethod;
    use crate::persist::{Storage, StorageListPaymentsRequest};
    use rusqlite::params;

    let temp_dir = create_temp_dir("sqlite_legacy_deposit");
    let storage = SqliteStorage::new(&temp_dir).unwrap();

    // Insert a deposit payments row directly, bypassing insert_payment_in_tx
    // so no payment_details_deposit row is written.
    let conn = storage.get_connection().unwrap();
    conn.execute(
        "INSERT INTO payments (id, payment_type, status, amount, fees, timestamp, method)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            "legacy-deposit-1",
            "receive",
            "completed",
            "1000",
            "0",
            1_000_i64,
            PaymentMethod::Deposit,
        ],
    )
    .unwrap();

    let payments = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap();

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
