use super::*;
use crate::{SparkHtlcDetails, persist::sqlite::SqliteStorage};
use breez_sdk_common::sync::{
    Record as ModelRecord, RecordChange as ModelRecordChange, RecordId as ModelRecordId,
};
use std::path::PathBuf;

fn create_temp_dir(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("breez-test-{}-{}", name, uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn create_test_synced_storage(storage: Arc<dyn Storage>) -> SyncedStorage {
    let sync_storage: Arc<dyn breez_sdk_common::sync::storage::SyncStorage> = Arc::new(
        crate::sync_storage::SyncStorageWrapper::new(Arc::clone(&storage)),
    );
    let sync_service = Arc::new(SyncService::new(sync_storage));
    SyncedStorage::new(storage, sync_service)
}

fn create_test_record_handler(storage: Arc<dyn Storage>) -> SyncedRecordHandler {
    let event_emitter = Arc::new(EventEmitter::new(true));
    SyncedRecordHandler::new(storage, event_emitter, None)
}

fn make_incoming_change(
    record_type: &str,
    data_id: &str,
    schema_version: SchemaVersion,
    data: HashMap<String, Value>,
) -> CommonIncomingChange {
    CommonIncomingChange {
        new_state: ModelRecord {
            id: ModelRecordId::new(record_type, data_id),
            revision: 1,
            schema_version,
            data,
        },
        old_state: None,
    }
}

fn make_outgoing_change(
    record_type: &str,
    data_id: &str,
    schema_version: SchemaVersion,
    updated_fields: HashMap<String, Value>,
) -> CommonOutgoingChange {
    CommonOutgoingChange {
        change: ModelRecordChange {
            id: ModelRecordId::new(record_type, data_id),
            schema_version,
            updated_fields,
            local_revision: 1,
        },
        parent: None,
    }
}

fn make_test_lightning_payment(id: &str) -> crate::Payment {
    crate::Payment {
        id: id.to_string(),
        payment_type: crate::PaymentType::Send,
        status: crate::PaymentStatus::Completed,
        amount: 100,
        fees: 0,
        timestamp: 1000,
        method: crate::PaymentMethod::Lightning,
        details: Some(crate::PaymentDetails::Lightning {
            invoice: "lnbc1test".to_string(),
            destination_pubkey: "02def456".to_string(),
            description: None,
            htlc_details: SparkHtlcDetails {
                payment_hash: "abc123".to_string(),
                preimage: None,
                expiry_time: 0,
                status: crate::SparkHtlcStatus::WaitingForPreimage,
            },
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    }
}

#[tokio::test]
async fn test_incoming_unknown_type_newer_schema() {
    let temp_dir = create_temp_dir("incoming_unknown_newer");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    let change = make_incoming_change(
        "FutureType",
        "id1",
        SchemaVersion::new(99, 0, 0),
        HashMap::new(),
    );
    let result = handler.handle_incoming_change(change).await;
    assert!(result.is_ok());

    // Verify no payment was created as a side effect
    assert!(storage.get_payment_by_id("id1".to_string()).await.is_err());
}

#[tokio::test]
async fn test_incoming_unknown_type_compatible_schema() {
    let temp_dir = create_temp_dir("incoming_unknown_compat");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    let change = make_incoming_change(
        "UnknownType",
        "id1",
        SchemaVersion::new(1, 0, 0),
        HashMap::new(),
    );
    let result = handler.handle_incoming_change(change).await;
    assert!(result.is_ok());

    // Verify no payment metadata was written
    assert!(storage.get_payment_by_id("id1".to_string()).await.is_err());
}

#[tokio::test]
async fn test_incoming_known_type_newer_major_version() {
    let temp_dir = create_temp_dir("incoming_known_newer_major");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    // Insert a payment so we can verify metadata was NOT written
    storage
        .apply_payment_update(make_test_lightning_payment("id1"))
        .await
        .unwrap();

    let mut data = HashMap::new();
    data.insert(
        "lnurl_pay_info".to_string(),
        serde_json::json!({"ln_address": "test@example.com"}),
    );
    let pm_version = RecordType::PaymentMetadata.schema_version();
    let change = make_incoming_change(
        "PaymentMetadata",
        "id1",
        SchemaVersion::new(pm_version.major + 1, 0, 0),
        data,
    );
    let result = handler.handle_incoming_change(change).await;
    assert!(result.is_ok());

    // Verify metadata was NOT applied despite known type (newer major version)
    let payment = storage.get_payment_by_id("id1".to_string()).await.unwrap();
    if let Some(crate::PaymentDetails::Lightning { lnurl_pay_info, .. }) = &payment.details {
        assert!(
            lnurl_pay_info.is_none(),
            "lnurl_pay_info should not be set for newer major version"
        );
    } else {
        panic!("Expected Lightning payment details");
    }
}

#[tokio::test]
async fn test_incoming_known_type_newer_minor_version_applied() {
    let temp_dir = create_temp_dir("incoming_known_newer_minor");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    storage
        .apply_payment_update(make_test_lightning_payment("pay1"))
        .await
        .unwrap();

    let mut data = HashMap::new();
    data.insert(
        "lnurl_pay_info".to_string(),
        serde_json::json!({"ln_address": "test@example.com"}),
    );
    let pm_version = RecordType::PaymentMetadata.schema_version();
    let change = make_incoming_change(
        "PaymentMetadata",
        "pay1",
        SchemaVersion::new(pm_version.major, pm_version.minor + 1, 0),
        data,
    );
    let result = handler.handle_incoming_change(change).await;
    assert!(result.is_ok());

    // Verify metadata WAS applied (compatible minor version bump)
    let payment = storage.get_payment_by_id("pay1".to_string()).await.unwrap();
    if let Some(crate::PaymentDetails::Lightning { lnurl_pay_info, .. }) = &payment.details {
        let info = lnurl_pay_info
            .as_ref()
            .expect("lnurl_pay_info should be set");
        assert_eq!(info.ln_address.as_deref(), Some("test@example.com"));
    } else {
        panic!("Expected Lightning payment details");
    }
}

/// Sync record carrying an untyped (pre-migration) `conversion_info` JSON
/// is upgraded to a tagged `ConversionInfo::Amm` by the lenient
/// deserializer, then persisted by the strict re-serialize on insert.
/// Future direct reads see the tagged row.
#[tokio::test]
async fn test_incoming_payment_metadata_upgrades_pre_migration_conversion_info() {
    let temp_dir = create_temp_dir("incoming_pm_pre_migration");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    storage
        .apply_payment_update(make_test_lightning_payment("pm-upgrade"))
        .await
        .unwrap();

    // Pre-migration shape: no `"type"` tag on the conversion_info object.
    let mut data = HashMap::new();
    data.insert(
        "conversion_info".to_string(),
        serde_json::json!({
            "pool_id": "pool-1",
            "conversion_id": "conv-1",
            "status": "Pending",
            "fee": "100",
            "purpose": null,
        }),
    );
    let pm_version = RecordType::PaymentMetadata.schema_version();
    let change = make_incoming_change("PaymentMetadata", "pm-upgrade", pm_version, data);
    let _ = handler.handle_incoming_change(change).await.unwrap();

    let payment = storage
        .get_payment_by_id("pm-upgrade".to_string())
        .await
        .unwrap();
    let Some(crate::PaymentDetails::Lightning {
        conversion_info, ..
    }) = &payment.details
    else {
        panic!("Expected Lightning payment details");
    };
    match conversion_info
        .as_ref()
        .expect("conversion_info should be set")
    {
        crate::ConversionInfo::Amm {
            pool_id,
            conversion_id,
            ..
        } => {
            assert_eq!(pool_id, "pool-1");
            assert_eq!(conversion_id, "conv-1");
        }
        other => panic!("Expected ConversionInfo::Amm, got {other:?}"),
    }
}

/// Sync record with an already-tagged `conversion_info` passes through
/// unchanged (sanity check that the lenient deserializer doesn't corrupt
/// modern records).
#[tokio::test]
async fn test_incoming_payment_metadata_preserves_tagged_conversion_info() {
    let temp_dir = create_temp_dir("incoming_pm_tagged");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    storage
        .apply_payment_update(make_test_lightning_payment("pm-tagged"))
        .await
        .unwrap();

    let mut data = HashMap::new();
    data.insert(
        "conversion_info".to_string(),
        serde_json::json!({
            "type": "amm",
            "pool_id": "pool-2",
            "conversion_id": "conv-2",
            "status": "Completed",
            "fee": "200",
            "purpose": null,
        }),
    );
    let pm_version = RecordType::PaymentMetadata.schema_version();
    let change = make_incoming_change("PaymentMetadata", "pm-tagged", pm_version, data);
    let _ = handler.handle_incoming_change(change).await.unwrap();

    let payment = storage
        .get_payment_by_id("pm-tagged".to_string())
        .await
        .unwrap();
    let Some(crate::PaymentDetails::Lightning {
        conversion_info, ..
    }) = &payment.details
    else {
        panic!("Expected Lightning payment details");
    };
    assert!(matches!(
        conversion_info,
        Some(crate::ConversionInfo::Amm { .. })
    ));
}

#[tokio::test]
async fn test_outgoing_unknown_type_newer_schema() {
    let temp_dir = create_temp_dir("outgoing_unknown_newer");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    let change = make_outgoing_change(
        "FutureType",
        "id1",
        SchemaVersion::new(99, 0, 0),
        HashMap::new(),
    );
    let result = handler.handle_outgoing_change(change).await;
    assert!(result.is_ok());

    // Verify no payment metadata side effect
    assert!(storage.get_payment_by_id("id1".to_string()).await.is_err());
}

#[tokio::test]
async fn test_outgoing_unknown_type_compatible_schema() {
    let temp_dir = create_temp_dir("outgoing_unknown_compat");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    let change = make_outgoing_change(
        "UnknownType",
        "id1",
        SchemaVersion::new(1, 0, 0),
        HashMap::new(),
    );
    let result = handler.handle_outgoing_change(change).await;
    assert!(result.is_ok());

    // Verify no payment metadata side effect
    assert!(storage.get_payment_by_id("id1".to_string()).await.is_err());
}

fn make_contact_data(name: &str, payment_id: &str) -> HashMap<String, Value> {
    let mut data = HashMap::new();
    data.insert("id".to_string(), serde_json::json!("c1"));
    data.insert("name".to_string(), serde_json::json!(name));
    data.insert(
        "payment_identifier".to_string(),
        serde_json::json!(payment_id),
    );
    data.insert("created_at".to_string(), serde_json::json!(1000));
    data.insert("updated_at".to_string(), serde_json::json!(1000));
    data
}

#[tokio::test]
async fn test_incoming_contact_without_deleted_at_upserts() {
    let temp_dir = create_temp_dir("incoming_contact_upsert");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    let data = make_contact_data("Alice", "alice@example.com");
    let change = make_incoming_change("Contact", "c1", RecordType::Contact.schema_version(), data);
    let result = handler.handle_incoming_change(change).await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), RecordOutcome::Completed);

    let contact = storage.get_contact("c1".to_string()).await.unwrap();
    assert_eq!(contact.name, "Alice");
    assert_eq!(contact.payment_identifier, "alice@example.com");
}

#[tokio::test]
async fn test_incoming_contact_with_deleted_at_deletes() {
    let temp_dir = create_temp_dir("incoming_contact_delete");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    // First insert a contact
    storage
        .insert_contact(Contact {
            id: "c1".to_string(),
            name: "Alice".to_string(),
            payment_identifier: "alice@example.com".to_string(),
            created_at: 1000,
            updated_at: 1000,
        })
        .await
        .unwrap();

    // Incoming change with deleted_at should delete the contact
    let mut data = make_contact_data("Alice", "alice@example.com");
    data.insert("deleted_at".to_string(), serde_json::json!(2000));
    let change = make_incoming_change("Contact", "c1", RecordType::Contact.schema_version(), data);
    let result = handler.handle_incoming_change(change).await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), RecordOutcome::Completed);

    assert!(storage.get_contact("c1".to_string()).await.is_err());
}

#[tokio::test]
async fn test_outgoing_replay_contact_without_deleted_at_upserts() {
    let temp_dir = create_temp_dir("outgoing_contact_upsert");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    let data = make_contact_data("Bob", "bob@example.com");
    let change = make_outgoing_change("Contact", "c2", RecordType::Contact.schema_version(), data);
    let result = handler.handle_outgoing_change(change).await;
    assert!(result.is_ok());

    let contact = storage.get_contact("c2".to_string()).await.unwrap();
    assert_eq!(contact.name, "Bob");
}

#[tokio::test]
async fn test_outgoing_replay_contact_with_deleted_at_deletes() {
    let temp_dir = create_temp_dir("outgoing_contact_delete");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&storage));

    // First insert a contact
    storage
        .insert_contact(Contact {
            id: "c3".to_string(),
            name: "Charlie".to_string(),
            payment_identifier: "charlie@example.com".to_string(),
            created_at: 1000,
            updated_at: 1000,
        })
        .await
        .unwrap();

    // Outgoing replay with deleted_at should delete the contact
    let mut data = HashMap::new();
    data.insert("deleted_at".to_string(), serde_json::json!(2000));
    let change = make_outgoing_change("Contact", "c3", RecordType::Contact.schema_version(), data);
    let result = handler.handle_outgoing_change(change).await;
    assert!(result.is_ok());

    assert!(storage.get_contact("c3".to_string()).await.is_err());
}

#[tokio::test]
async fn test_cross_chain_swap_sync_round_trip_orchestra() {
    run_cross_chain_swap_round_trip("orchestra", "quote-1").await;
}

async fn run_cross_chain_swap_round_trip(provider: &str, id: &str) {
    let stored = StoredCrossChainSwap {
        provider: provider.to_string(),
        id: id.to_string(),
        is_terminal: false,
        updated_at: 1700,
        data: format!(r#"{{"id":"{id}","status":"Created"}}"#),
        secrets: "c2VjcmV0".to_string(),
    };
    let reader_inner = sync_cross_chain_swap(&stored).await;

    // Instance B's local store now holds an identical row.
    let fetched = reader_inner
        .get_cross_chain_swap(provider.to_string(), id.to_string())
        .await
        .unwrap()
        .expect("swap applied to reader store");
    assert_eq!(fetched.provider, stored.provider);
    assert_eq!(fetched.id, stored.id);
    assert_eq!(fetched.is_terminal, stored.is_terminal);
    assert_eq!(fetched.updated_at, stored.updated_at);
    assert_eq!(fetched.data, stored.data);
    assert_eq!(fetched.secrets, stored.secrets);
}

/// A receive that closed refunded on one device is recorded as a failed
/// payment on the device it syncs to.
#[tokio::test]
async fn test_closed_refunded_receive_syncs_as_a_failed_payment() {
    let data = serde_json::json!({
        "quoteId": "q_refunded",
        "orderId": "ord_refunded",
        "recipientAddress": "sp1rcv",
        "sourceChain": "base",
        "sourceAsset": "USDC",
        "sourceDecimals": 6,
        "destinationChain": "spark",
        "destinationAsset": "BTC",
        "amountIn": "100",
        "expectedAmountOut": "50000",
        "expiresAt": 1_700_000_120,
        "failure": {
            "status": "Refunded",
            "refundTxHash": "0xrefund",
            "createdAt": 1_700_000_000,
        },
    });
    let stored = StoredCrossChainSwap {
        provider: "orchestra".to_string(),
        id: "q_refunded".to_string(),
        is_terminal: true,
        updated_at: 1700,
        data: data.to_string(),
        secrets: String::new(),
    };

    let reader_inner = sync_cross_chain_swap(&stored).await;

    let payment = reader_inner
        .get_payment_by_id("q_refunded".to_string())
        .await
        .unwrap();
    assert_eq!(payment.payment_type, crate::PaymentType::Receive);
    assert_eq!(payment.status, crate::PaymentStatus::Failed);
    assert_eq!(payment.timestamp, 1_700_000_000);
}

/// Writes `stored` through one instance's synced storage, applies the
/// record it emitted on a second instance, and returns that instance's
/// local store.
async fn sync_cross_chain_swap(stored: &StoredCrossChainSwap) -> Arc<dyn Storage> {
    let provider = &stored.provider;
    // Instance A: set_cross_chain_swap emits an outgoing record and writes
    // locally.
    let writer_dir = create_temp_dir(&format!("cross_chain_sync_writer_{provider}"));
    let writer_inner: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&writer_dir).unwrap());
    let synced = create_test_synced_storage(Arc::clone(&writer_inner));
    synced.set_cross_chain_swap(stored.clone()).await.unwrap();

    let expected_data_id = format!("{provider}:{}", stored.id);

    // Exactly the fields the writer emitted are replayed (not re-serialized
    // here), so the test catches any emit/apply field mismatch.
    let emitted = writer_inner
        .get_pending_outgoing_changes(100)
        .await
        .unwrap()
        .into_iter()
        .find(|c| {
            c.change.id.r#type == RecordType::CrossChainSwap.to_string()
                && c.change.id.data_id == expected_data_id
        })
        .expect("set_cross_chain_swap must queue a CrossChainSwap outgoing record");
    let fields: HashMap<String, Value> = emitted
        .change
        .updated_fields
        .into_iter()
        .map(|(k, v)| (k, serde_json::from_str(&v).unwrap()))
        .collect();

    // Instance B: apply the emitted record as an incoming change.
    let reader_dir = create_temp_dir(&format!("cross_chain_sync_reader_{provider}"));
    let reader_inner: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&reader_dir).unwrap());
    let handler = create_test_record_handler(Arc::clone(&reader_inner));

    let change = make_incoming_change(
        &RecordType::CrossChainSwap.to_string(),
        &expected_data_id,
        RecordType::CrossChainSwap.schema_version(),
        fields,
    );
    let outcome = handler.handle_incoming_change(change).await.unwrap();
    assert_eq!(outcome, RecordOutcome::Completed);
    reader_inner
}

/// Helper: returns the number of pending outgoing sync changes with record type
/// `LightningAddress`.
async fn lightning_address_outgoing_count(storage: &Arc<dyn Storage>) -> usize {
    storage
        .get_pending_outgoing_changes(100)
        .await
        .unwrap()
        .iter()
        .filter(|c| c.change.id.r#type == RecordType::LightningAddress.to_string())
        .count()
}

#[tokio::test]
async fn test_set_cached_lightning_address_with_recovered_false_triggers_sync() {
    let temp_dir = create_temp_dir("la_sync_not_recovered");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let synced = create_test_synced_storage(Arc::clone(&storage));

    assert_eq!(lightning_address_outgoing_count(&storage).await, 0);

    // A client-initiated save (recovered: false) should trigger a sync push
    let cache = ObjectCacheRepository::new(Arc::new(synced) as Arc<dyn Storage>);
    let address = crate::LightningAddressInfo {
        lightning_address: "test@example.com".to_string(),
        username: "test".to_string(),
        description: "Test".to_string(),
        lnurl: crate::LnurlInfo::new("https://example.com/.well-known/lnurlp/test".to_string()),
    };
    cache.save_lightning_address(&address, false).await.unwrap();

    assert_eq!(lightning_address_outgoing_count(&storage).await, 1);
}

#[tokio::test]
async fn test_set_cached_lightning_address_with_recovered_true_does_not_trigger_sync() {
    let temp_dir = create_temp_dir("la_sync_recovered");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let synced = create_test_synced_storage(Arc::clone(&storage));

    assert_eq!(lightning_address_outgoing_count(&storage).await, 0);

    // A recovery save (recovered: true) should NOT trigger a sync push
    let cache = ObjectCacheRepository::new(Arc::new(synced) as Arc<dyn Storage>);
    let address = crate::LightningAddressInfo {
        lightning_address: "test@example.com".to_string(),
        username: "test".to_string(),
        description: "Test".to_string(),
        lnurl: crate::LnurlInfo::new("https://example.com/.well-known/lnurlp/test".to_string()),
    };
    cache.save_lightning_address(&address, true).await.unwrap();

    assert_eq!(lightning_address_outgoing_count(&storage).await, 0);
}

#[tokio::test]
async fn test_delete_cached_lightning_address_with_recovered_false_triggers_sync() {
    let temp_dir = create_temp_dir("la_delete_sync_not_recovered");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let synced = create_test_synced_storage(Arc::clone(&storage));

    let cache = ObjectCacheRepository::new(Arc::new(synced) as Arc<dyn Storage>);
    // A client-initiated delete (recovered: false) should trigger a sync push
    cache.delete_lightning_address(false).await.unwrap();

    assert_eq!(lightning_address_outgoing_count(&storage).await, 1);
}

#[tokio::test]
async fn test_delete_cached_lightning_address_with_recovered_true_does_not_trigger_sync() {
    let temp_dir = create_temp_dir("la_delete_sync_recovered");
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir).unwrap());
    let synced = create_test_synced_storage(Arc::clone(&storage));

    let cache = ObjectCacheRepository::new(Arc::new(synced) as Arc<dyn Storage>);
    // A recovery delete (recovered: true) should NOT trigger a sync push
    cache.delete_lightning_address(true).await.unwrap();

    assert_eq!(lightning_address_outgoing_count(&storage).await, 0);
}
