use crate::sync::proto::SetRecordReply;
use crate::sync::storage::{self, MockSyncStorage};
use crate::sync::{
    MockNewRecordHandler, MockSyncSigner, MockSyncerClient, RecordId, RecordOutcome, SigningClient,
    SyncProcessor,
};

use anyhow::anyhow;
use mockall::{Sequence, predicate::eq};
use platform_utils::tokio;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, broadcast, mpsc, watch};

// Helper function to create test records
fn create_record(id_type: &str, id_data: &str, revision: u64) -> crate::sync::storage::Record {
    crate::sync::storage::Record {
        id: RecordId::new(id_type, id_data),
        revision,
        schema_version: "0.2.6".to_string(),
        data: HashMap::new(),
    }
}

fn create_record_with_schema(
    id_type: &str,
    id_data: &str,
    revision: u64,
    schema_version: &str,
) -> crate::sync::storage::Record {
    crate::sync::storage::Record {
        id: RecordId::new(id_type, id_data),
        revision,
        schema_version: schema_version.to_string(),
        data: HashMap::new(),
    }
}

// Helper function to create test outgoing changes
fn create_outgoing_change(
    id_type: &str,
    id_data: &str,
    revision: u64,
) -> crate::sync::storage::OutgoingChange {
    let change = crate::sync::storage::RecordChange {
        id: RecordId::new(id_type, id_data),
        schema_version: "0.2.6".to_string(),
        updated_fields: HashMap::new(),
        local_revision: revision,
    };

    crate::sync::storage::OutgoingChange {
        change,
        parent: None,
    }
}

// Helper to create a SigningClient with mocks
fn create_signing_client(client: MockSyncerClient, mut signer: MockSyncSigner) -> SigningClient {
    // Setup default expectations for the signer methods with .returning() to handle any number of calls

    // For sign_ecdsa_recoverable, which is used in sign_message for all client requests
    // The method needs to return a byte array that will be zbase32 encoded
    signer
        .expect_sign_ecdsa_recoverable()
        .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f])); // Return dummy signature

    // For encrypt_ecies, which is used when encrypting record data in set_record
    // This should take the input data and return an "encrypted" version
    signer.expect_encrypt_ecies().returning(|data| {
        // In a real implementation, this would encrypt the data
        // For testing, we'll just prepend a marker to simulate encryption
        let mut encrypted = vec![0xE5, 0xE5]; // "Encryption" marker
        encrypted.extend_from_slice(&data);
        Ok(encrypted)
    });

    // For decrypt_ecies, which is used when decrypting record data in map_record
    // This needs to return a valid SyncData JSON that can be deserialized
    signer.expect_decrypt_ecies().returning(|data| {
        // In tests with empty data or if it starts with our marker
        if data.is_empty() || (data.len() >= 2 && data[0] == 0xE5 && data[1] == 0xE5) {
            // Return a valid SyncData JSON that can be parsed
            let sync_data = r#"{"id":{"type":"test","data_id":"123"},"data":{}}"#;
            Ok(sync_data.as_bytes().to_vec())
        } else {
            // For other data, just pass through (assume it's already valid JSON)
            Ok(data)
        }
    });

    SigningClient::new(
        Arc::new(client),
        Arc::new(signer),
        "test-client-id".to_string(),
    )
}

#[macros::async_test_all]
async fn test_ensure_outgoing_record_committed_no_record() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .returning(|| Ok(None));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.ensure_outgoing_record_committed().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_ensure_outgoing_record_committed_with_record() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .returning(move || Ok(Some(test_change.clone())));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_replay_outgoing_change()
        .times(1)
        .returning(|_| Ok(()));

    let (_tx, rx) = broadcast::channel(10);
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor =
        SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

    // Execute
    let result = sync_processor.ensure_outgoing_record_committed().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_ensure_outgoing_record_committed_handler_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .returning(move || Ok(Some(test_change.clone())));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_replay_outgoing_change()
        .times(1)
        .returning(|_| Err(anyhow!("Handler error")));

    let (_tx, rx) = broadcast::channel(10);
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor =
        SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

    // Execute
    let result = sync_processor.ensure_outgoing_record_committed().await;

    // Verify
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Handler error");
}

#[macros::async_test_all]
async fn test_push_sync_once_no_pending_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.push_sync_once().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_push_sync_once_with_pending_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![test_change.clone()]));

    let mut mock_client = MockSyncerClient::new();
    mock_client.expect_set_record().times(1).returning(|_| {
        Ok(crate::sync::proto::SetRecordReply {
            status: crate::sync::proto::SetRecordStatus::Success as i32,
            new_revision: 1,
        })
    });

    mock_storage
        .expect_complete_outgoing_sync()
        .times(1)
        .returning(|_, _| Ok(()));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.push_sync_once().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_push_sync_once_client_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![test_change.clone()]));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_set_record()
        .times(1)
        .returning(|_| Err(anyhow!("Network error")));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.push_sync_once().await;

    // Verify
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Network error");
}

#[macros::async_test_all]
async fn test_push_sync_once_unknown_status_keeps_change_queued() {
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![test_change.clone()]));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    mock_storage.expect_complete_outgoing_sync().times(0);

    let mut mock_client = MockSyncerClient::new();
    mock_client.expect_set_record().times(1).returning(|_| {
        Ok(crate::sync::proto::SetRecordReply {
            status: 99,
            new_revision: 1,
        })
    });

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    let result = sync_processor.push_sync_once().await;

    assert!(result.is_err());
}

#[macros::async_test_all]
async fn test_pull_sync_once_no_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));

    let mut mock_client = MockSyncerClient::new();
    mock_client.expect_list_changes().times(1).returning(|_| {
        Ok(crate::sync::proto::ListChangesReply {
            changes: Vec::new(),
        })
    });

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_pull_sync_once_with_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));

    // Create a dummy proto record
    let proto_record = crate::sync::proto::Record {
        id: "test:123".to_string(),
        revision: 6,
        schema_version: "0.2.6".to_string(),
        data: Vec::new(),
    };

    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_list_changes()
        .times(1)
        .returning(move |_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: vec![proto_record.clone()],
            })
        });

    // Simulate successful decryption in the signer - explicitly setting expectation
    let mut mock_signer = MockSyncSigner::new();
    mock_signer
        .expect_sign_ecdsa_recoverable()
        .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

    mock_signer
        .expect_decrypt_ecies()
        .times(1) // Exactly one call expected for this test
        .returning(|_| {
            // Create a valid JSON for SyncData
            let sync_data = r#"{"id":{"type":"test","data_id":"123"},"data":{}}"#;
            Ok(sync_data.as_bytes().to_vec())
        });

    mock_storage
        .expect_insert_incoming_records()
        .times(1)
        .returning(|_| Ok(()));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(mock_client, mock_signer);

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_pull_sync_once_local_with_incoming_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // Create test records
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record("test", "123", 6),
        old_state: Some(create_record("test", "123", 5)),
    };

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    mock_storage
        .expect_update_record_from_incoming()
        .times(1)
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .returning(|_| Ok(RecordOutcome::Completed));

    mock_storage
        .expect_delete_incoming_record()
        .times(1)
        .returning(|_| Ok(()));

    let (_tx, rx) = broadcast::channel(10);
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor =
        SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once_local().await;

    // Verify
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), 1);
}

#[macros::async_test_all]
async fn test_pull_sync_once_local_handler_error() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // Create test records
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record("test", "123", 6),
        old_state: Some(create_record("test", "123", 5)),
    };

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    mock_storage
        .expect_update_record_from_incoming()
        .times(1)
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .returning(|_| Err(anyhow!("Handler error")));

    // No delete call because the handler failed

    let (_tx, rx) = broadcast::channel(10);
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor =
        SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once_local().await;

    // Verify
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), 0);
}

#[macros::async_test_all]
async fn test_pull_sync_once_local_deferred_record_kept_for_retry() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // Existing revision equals incoming revision: record was already persisted in sync_state,
    // and should only be retried in the relational handler.
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record("test", "123", 6),
        old_state: Some(create_record("test", "123", 6)),
    };

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    // No state update should happen when the incoming revision is already reflected.
    mock_storage.expect_update_record_from_incoming().times(0);

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .returning(|_| Ok(RecordOutcome::Deferred));

    // Deferred records should remain in sync_incoming for future retries.
    mock_storage.expect_delete_incoming_record().times(0);

    let (_tx, rx) = broadcast::channel(10);
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor =
        SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once_local().await;

    // Verify
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), 0);
}

#[macros::async_test_all]
async fn test_push_sync_once_defers_records_with_pending_incoming() {
    // Setup: two outgoing changes, one has a matching pending incoming record
    let deferred_change = create_outgoing_change("test", "123", 1);
    let pushable_change = create_outgoing_change("test", "456", 2);

    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![deferred_change.clone(), pushable_change.clone()]));

    // Return a pending incoming record for "test"/"123": this should cause
    // the outgoing push for that record to be deferred.
    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| {
            Ok(vec![storage::IncomingChange {
                new_state: storage::Record {
                    id: RecordId::new("test", "123"),
                    revision: 5,
                    schema_version: "0.2.6".to_string(),
                    data: HashMap::new(),
                },
                old_state: None,
            }])
        });

    mock_storage
        .expect_complete_outgoing_sync()
        .times(1)
        .withf(|record, local_revision| {
            record.id.r#type == "test" && record.id.data_id == "456" && *local_revision == 2
        })
        .returning(|_, _| Ok(()));

    let mut mock_client = MockSyncerClient::new();
    mock_client.expect_set_record().times(1).returning(|_| {
        Ok(crate::sync::proto::SetRecordReply {
            status: crate::sync::proto::SetRecordStatus::Success as i32,
            new_revision: 11,
        })
    });

    let sync_processor = SyncProcessor::new(
        create_signing_client(mock_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(MockNewRecordHandler::new()),
        Arc::new(mock_storage),
    );

    // Execute
    let result = sync_processor.push_sync_once().await;

    // Verify: only the non-conflicting record was pushed
    assert_eq!(result.unwrap(), Some(1));
}

#[macros::async_test_all]
async fn test_handle_push_skips_outgoing_when_pull_fails() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));
    mock_storage.expect_get_pending_outgoing_changes().times(0);

    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_list_changes()
        .times(1)
        .returning(|_| Err(anyhow!("pull failed")));
    mock_client.expect_set_record().times(0);

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_sync_failed()
        .times(1)
        .returning(|| ());
    let sync_processor = SyncProcessor::new(
        create_signing_client(mock_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    );

    let (pull_trigger_tx, pull_trigger) = watch::channel(());
    let _ = pull_trigger_tx.send(());
    let backoff_handle = Mutex::new(None);
    let (backoff_trigger_tx, _backoff_trigger_rx) = mpsc::channel::<Duration>(1);

    // Execute
    let result = sync_processor
        .handle_push(
            Ok(RecordId::new("test", "123")),
            &pull_trigger,
            &backoff_handle,
            &backoff_trigger_tx,
        )
        .await;

    // Verify
    assert_eq!(result, (None, None));
}

#[macros::async_test_all]
async fn test_handle_backoff_skips_outgoing_when_pull_fails() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));
    mock_storage.expect_get_pending_outgoing_changes().times(0);

    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_list_changes()
        .times(1)
        .returning(|_| Err(anyhow!("pull failed")));
    mock_client.expect_set_record().times(0);

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_sync_failed()
        .times(1)
        .returning(|| ());
    let sync_processor = SyncProcessor::new(
        create_signing_client(mock_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    );

    let backoff_handle = Mutex::new(None);
    let (backoff_trigger_tx, mut backoff_trigger_rx) = mpsc::channel::<Duration>(1);

    // Execute
    let result = sync_processor
        .handle_backoff(
            &backoff_handle,
            &mut backoff_trigger_rx,
            &backoff_trigger_tx,
            Duration::from_millis(10),
        )
        .await;

    // Verify
    assert_eq!(result, (None, None));
}

#[macros::async_test_all]
#[allow(clippy::too_many_lines)]
async fn test_upgrade_recovery_flow_defers_then_advances_cursor_then_applies() {
    // Phase 1: old client defers incompatible record and keeps it in incoming storage.
    let mut old_storage = MockSyncStorage::new();
    let initial_incoming = crate::sync::storage::IncomingChange {
        new_state: create_record_with_schema("FutureType", "abc", 6, "2.0.0"),
        old_state: None,
    };
    let deferred_retry_incoming = crate::sync::storage::IncomingChange {
        new_state: create_record_with_schema("FutureType", "abc", 6, "2.0.0"),
        old_state: Some(create_record_with_schema("FutureType", "abc", 6, "2.0.0")),
    };

    let mut revision_seq = Sequence::new();
    old_storage
        .expect_get_last_revision()
        .times(1)
        .in_sequence(&mut revision_seq)
        .return_once(|| Ok(5));
    old_storage
        .expect_get_last_revision()
        .times(1)
        .in_sequence(&mut revision_seq)
        .return_once(|| Ok(6));

    old_storage
        .expect_insert_incoming_records()
        .times(1)
        .returning(|_| Ok(()));

    let mut incoming_seq = Sequence::new();
    old_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .in_sequence(&mut incoming_seq)
        .return_once(move |_| Ok(vec![initial_incoming]));
    old_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .in_sequence(&mut incoming_seq)
        .return_once(move |_| Ok(vec![deferred_retry_incoming]));
    old_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));
    old_storage
        .expect_update_record_from_incoming()
        .times(1)
        .returning(|_| Ok(()));
    old_storage.expect_delete_incoming_record().times(0);

    let mut old_handler = MockNewRecordHandler::new();
    old_handler
        .expect_on_incoming_change()
        .times(2)
        .returning(|_| Ok(RecordOutcome::Deferred));

    let mut old_client = MockSyncerClient::new();
    let mut list_changes_seq = Sequence::new();
    let proto_record = crate::sync::proto::Record {
        id: "future:abc".to_string(),
        revision: 6,
        schema_version: "2.0.0".to_string(),
        data: Vec::new(),
    };
    old_client
        .expect_list_changes()
        .times(1)
        .withf(|req| req.since_revision == 5)
        .in_sequence(&mut list_changes_seq)
        .return_once(move |_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: vec![proto_record],
            })
        });
    old_client
        .expect_list_changes()
        .times(1)
        .withf(|req| req.since_revision == 6)
        .in_sequence(&mut list_changes_seq)
        .return_once(|_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: Vec::new(),
            })
        });

    let old_processor = SyncProcessor::new(
        create_signing_client(old_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(old_handler),
        Arc::new(old_storage),
    );

    let first_pull = old_processor.pull_sync_once().await.unwrap();
    let second_pull = old_processor.pull_sync_once().await.unwrap();
    assert_eq!(first_pull, Some(0));
    assert_eq!(second_pull, Some(0));

    // Phase 2: upgraded client can now apply and remove previously deferred row.
    let mut upgraded_storage = MockSyncStorage::new();
    let deferred_for_upgrade = crate::sync::storage::IncomingChange {
        new_state: create_record_with_schema("FutureType", "abc", 6, "2.0.0"),
        old_state: Some(create_record_with_schema("FutureType", "abc", 6, "2.0.0")),
    };
    upgraded_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .return_once(move |_| Ok(vec![deferred_for_upgrade]));
    upgraded_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));
    upgraded_storage
        .expect_update_record_from_incoming()
        .times(0);
    upgraded_storage
        .expect_delete_incoming_record()
        .times(1)
        .returning(|_| Ok(()));

    let mut upgraded_handler = MockNewRecordHandler::new();
    upgraded_handler
        .expect_on_incoming_change()
        .times(1)
        .returning(|_| Ok(RecordOutcome::Completed));

    let upgraded_processor = SyncProcessor::new(
        create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(upgraded_handler),
        Arc::new(upgraded_storage),
    );

    let applied_count = upgraded_processor.pull_sync_once_local().await.unwrap();
    assert_eq!(applied_count, 1);
}

#[macros::async_test_all]
async fn test_start_includes_all_initialization_steps() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // For ensure_outgoing_record_committed
    mock_storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .returning(|| Ok(None));

    // For pull_sync_once_local
    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel::<RecordId>(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_listen_changes()
        .returning(|_| Err(anyhow!("subscription not configured in this test")));
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = Arc::new(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(());

    // Execute
    let result = sync_processor.start(shutdown_rx).await;

    // Verify
    assert!(result.is_ok());

    // Allow background tasks to run briefly
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Send shutdown signal to clean up
    let _ = shutdown_tx.send(());
}

#[macros::async_test_all]
async fn test_start_does_not_fail_when_pull_sync_once_local_fails() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let pending_incoming = crate::sync::storage::IncomingChange {
        new_state: create_record("test", "123", 3),
        old_state: Some(create_record("test", "123", 2)),
    };

    // For ensure_outgoing_record_committed (succeeds)
    mock_storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .returning(|| Ok(None));

    // For pull_sync_once_local (handler fails)
    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![pending_incoming.clone()]));

    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    mock_storage
        .expect_update_record_from_incoming()
        .times(1)
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .returning(|_| Err(anyhow!("incoming failed")));

    let (_tx, rx) = broadcast::channel::<RecordId>(10);
    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_listen_changes()
        .returning(|_| Err(anyhow!("subscription not configured in this test")));
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = Arc::new(SyncProcessor::new(
        client,
        rx,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(());

    // Execute
    let result = sync_processor.start(shutdown_rx).await;

    // Verify - pull_sync_once_local failure should not cause start to fail
    assert!(result.is_ok());

    // Send shutdown signal to clean up
    let _ = shutdown_tx.send(());
}

#[macros::async_test_all]
async fn test_sync_loop_handles_push_trigger() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // For initial pull_sync_once
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));

    // For initial pull + push_sync_batch (checks for pending incoming)
    mock_storage
        .expect_get_incoming_records()
        .times(2)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    // For push_sync_once
    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| {
            Ok(vec![storage::OutgoingChange {
                parent: None,
                change: storage::RecordChange {
                    id: RecordId {
                        r#type: "test".to_string(),
                        data_id: "123".to_string(),
                    },
                    schema_version: "1.0.0".to_string(),
                    updated_fields: [("field".to_string(), "\"value\"".to_string())].into(),
                    local_revision: 1,
                },
            }])
        });

    mock_storage
        .expect_complete_outgoing_sync()
        .times(1)
        .returning(|_, _| Ok(()));

    let (tx, rx) = broadcast::channel::<RecordId>(10);
    let mut mock_handler = MockNewRecordHandler::new();
    // Initial pull + push sync
    mock_handler
        .expect_on_sync_completed()
        .times(2)
        .returning(|_, _| Ok(()));
    let mock_handler = Arc::new(mock_handler);
    let mut syncer_client = MockSyncerClient::new();
    // Initial pull
    syncer_client.expect_list_changes().times(1).returning(|_| {
        Ok(crate::sync::proto::ListChangesReply {
            changes: Vec::new(),
        })
    });
    syncer_client.expect_set_record().times(1).returning(|_| {
        Ok(SetRecordReply {
            ..Default::default()
        })
    });
    let client = create_signing_client(syncer_client, MockSyncSigner::new());

    let sync_processor = Arc::new(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let (_pull_trigger_sender, pull_trigger) = watch::channel(());

    // Start the sync loop in a separate task
    let sync_processor_clone = sync_processor.clone();
    let task_handle = tokio::spawn(async move {
        sync_processor_clone
            .sync_loop(shutdown_rx, pull_trigger)
            .await;
    });

    // Wait a bit to ensure the loop is listening to changes
    tokio::time::sleep(Duration::from_millis(10)).await;

    // Send a push trigger
    tx.send(RecordId::new("test", "123")).unwrap();

    // Allow time for processing
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Shutdown and cleanup
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_millis(500), task_handle).await;
}

#[macros::async_test_all]
async fn test_sync_loop_handles_pull_trigger() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // For initial pull_sync_once + triggered pull_sync_once
    mock_storage
        .expect_get_last_revision()
        .times(2)
        .returning(|| Ok(5));

    let mut mock_client = MockSyncerClient::new();
    // Initial pull + triggered pull
    mock_client.expect_list_changes().times(2).returning(|_| {
        Ok(crate::sync::proto::ListChangesReply {
            changes: Vec::new(),
        })
    });

    // Initial pull + triggered pull
    mock_storage
        .expect_get_incoming_records()
        .times(2)
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel::<RecordId>(10);
    let mut mock_handler = MockNewRecordHandler::new();
    // Initial pull + triggered pull
    mock_handler
        .expect_on_sync_completed()
        .times(2)
        .returning(|_, _| Ok(()));
    let mock_handler = Arc::new(mock_handler);
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = Arc::new(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(());
    let (pull_tx, pull_trigger) = watch::channel(());

    // Start the sync loop in a separate task
    let sync_processor_clone = sync_processor.clone();
    let task_handle = tokio::spawn(async move {
        sync_processor_clone
            .sync_loop(shutdown_rx, pull_trigger)
            .await;
    });

    // Send a pull trigger
    let _ = pull_tx.send(());

    // Allow time for processing
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Shutdown and cleanup
    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_millis(500), task_handle).await;
}

#[macros::async_test_all]
async fn test_sync_signer_encryption_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![test_change.clone()]));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let mock_client = MockSyncerClient::new();

    // Create mock signer that fails on encryption
    let mut mock_signer = MockSyncSigner::new();
    mock_signer
        .expect_encrypt_ecies()
        .times(1)
        .returning(|_| Err(anyhow!("Encryption failure")));

    mock_signer
        .expect_sign_ecdsa_recoverable()
        .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

    let client = create_signing_client(mock_client, mock_signer);

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.push_sync_once().await;

    // Verify
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Encryption failure");
}

#[macros::async_test_all]
async fn test_sync_signer_decryption_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));

    // Create a dummy proto record
    let proto_record = crate::sync::proto::Record {
        id: "test:123".to_string(),
        revision: 6,
        schema_version: "0.2.6".to_string(),
        data: vec![1, 2, 3, 4], // Some non-empty data
    };

    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_list_changes()
        .times(1)
        .returning(move |_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: vec![proto_record.clone()],
            })
        });

    // Simulate decryption failure in the signer
    let mut mock_signer = MockSyncSigner::new();
    mock_signer
        .expect_sign_ecdsa_recoverable()
        .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

    mock_signer
        .expect_decrypt_ecies()
        .times(1)
        .returning(|_| Err(anyhow!("Decryption failure")));

    let client = create_signing_client(mock_client, mock_signer);

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once().await;

    // Verify
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Decryption failure");
}

#[macros::async_test_all]
async fn test_sync_signer_invalid_json_after_decryption() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(5));

    // Create a dummy proto record
    let proto_record = crate::sync::proto::Record {
        id: "test:123".to_string(),
        revision: 6,
        schema_version: "0.2.6".to_string(),
        data: vec![1, 2, 3, 4], // Some non-empty data
    };

    let mut mock_client = MockSyncerClient::new();
    mock_client
        .expect_list_changes()
        .times(1)
        .returning(move |_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: vec![proto_record.clone()],
            })
        });

    // Simulate successful decryption but with invalid JSON
    let mut mock_signer = MockSyncSigner::new();
    mock_signer
        .expect_sign_ecdsa_recoverable()
        .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

    mock_signer.expect_decrypt_ecies().times(1).returning(|_| {
        // Return invalid JSON that will fail to parse as SyncData
        let invalid_json = r#"{"not_valid_sync_data": true}"#;
        Ok(invalid_json.as_bytes().to_vec())
    });

    let client = create_signing_client(mock_client, mock_signer);

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.pull_sync_once().await;

    // Verify
    assert!(result.is_err());
    // The error should be related to JSON deserialization
    assert!(result.unwrap_err().to_string().contains("missing field"));
}

#[macros::async_test_all]
async fn test_signing_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![test_change.clone()]));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let mock_client = MockSyncerClient::new();

    // Create mock signer that fails on signing
    let mut mock_signer = MockSyncSigner::new();
    mock_signer.expect_encrypt_ecies().times(1).returning(Ok);

    mock_signer
        .expect_sign_ecdsa_recoverable()
        .times(1)
        .returning(|_| Err(anyhow!("Signing failure")));

    let client = create_signing_client(mock_client, mock_signer);

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.push_sync_once().await;

    // Verify
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Signing failure");
}

// Helper to create an outgoing change with specific fields
fn create_outgoing_change_with_fields(
    id_type: &str,
    id_data: &str,
    local_revision: u64,
    fields: HashMap<String, String>,
) -> crate::sync::storage::OutgoingChange {
    let change = crate::sync::storage::RecordChange {
        id: RecordId::new(id_type, id_data),
        schema_version: "1.0.0".to_string(),
        updated_fields: fields,
        local_revision,
    };
    crate::sync::storage::OutgoingChange {
        change,
        parent: None,
    }
}

// Helper to create an incoming record with specific data fields
fn create_record_with_data(
    id_type: &str,
    id_data: &str,
    revision: u64,
    data: HashMap<String, String>,
) -> crate::sync::storage::Record {
    crate::sync::storage::Record {
        id: RecordId::new(id_type, id_data),
        revision,
        schema_version: "1.0.0".to_string(),
        data,
    }
}

#[macros::async_test_all]
async fn test_pull_merge_no_pending_outgoing_sees_raw_incoming() {
    let mut mock_storage = MockSyncStorage::new();

    let mut data = HashMap::new();
    data.insert("name".to_string(), "\"Alice\"".to_string());
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record_with_data("Contact", "c1", 5, data),
        old_state: None,
    };

    mock_storage
        .expect_get_incoming_records()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    mock_storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .withf(|change| {
            change.new_state.data.get("name") == Some(&serde_json::json!("Alice"))
                && !change.new_state.data.contains_key("deleted_at")
        })
        .returning(|_| Ok(RecordOutcome::Completed));

    mock_storage
        .expect_delete_incoming_record()
        .returning(|_| Ok(()));

    let sync_processor = SyncProcessor::new(
        create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    );

    let result = sync_processor.pull_sync_once_local().await;
    assert_eq!(result.unwrap(), 1);
}

#[macros::async_test_all]
async fn test_pull_merge_one_pending_outgoing_overlays_fields() {
    let mut mock_storage = MockSyncStorage::new();

    let mut incoming_data = HashMap::new();
    incoming_data.insert("name".to_string(), "\"Alice\"".to_string());
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record_with_data("Contact", "c1", 5, incoming_data),
        old_state: None,
    };

    let mut outgoing_fields = HashMap::new();
    outgoing_fields.insert("deleted_at".to_string(), "1234567890".to_string());
    let outgoing = create_outgoing_change_with_fields("Contact", "c1", 1, outgoing_fields);

    mock_storage
        .expect_get_incoming_records()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    let outgoing_clone = outgoing.clone();
    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![outgoing_clone.clone()]));

    mock_storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .withf(|change| {
            // Handler should see both the original incoming field and the overlaid outgoing field
            change.new_state.data.get("name") == Some(&serde_json::json!("Alice"))
                && change.new_state.data.get("deleted_at")
                    == Some(&serde_json::json!(1_234_567_890))
        })
        .returning(|_| Ok(RecordOutcome::Completed));

    mock_storage
        .expect_delete_incoming_record()
        .returning(|_| Ok(()));

    let sync_processor = SyncProcessor::new(
        create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    );

    let result = sync_processor.pull_sync_once_local().await;
    assert_eq!(result.unwrap(), 1);
}

#[macros::async_test_all]
async fn test_pull_merge_multiple_pending_outgoing_applied_in_order() {
    let mut mock_storage = MockSyncStorage::new();

    let mut incoming_data = HashMap::new();
    incoming_data.insert("name".to_string(), "\"Alice\"".to_string());
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record_with_data("Contact", "c1", 5, incoming_data),
        old_state: None,
    };

    // First outgoing change: sets name to Bob (local_revision=1)
    let mut fields1 = HashMap::new();
    fields1.insert("name".to_string(), "\"Bob\"".to_string());
    let outgoing1 = create_outgoing_change_with_fields("Contact", "c1", 1, fields1);

    // Second outgoing change: sets name to Charlie (local_revision=2): should win
    let mut fields2 = HashMap::new();
    fields2.insert("name".to_string(), "\"Charlie\"".to_string());
    let outgoing2 = create_outgoing_change_with_fields("Contact", "c1", 2, fields2);

    mock_storage
        .expect_get_incoming_records()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    // Return outgoing changes in reverse order to verify sorting
    let out1 = outgoing1.clone();
    let out2 = outgoing2.clone();
    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![out2.clone(), out1.clone()]));

    mock_storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .withf(|change| {
            // After sorting by local_revision and applying in order,
            // the second change (Charlie) should overwrite the first (Bob)
            change.new_state.data.get("name") == Some(&serde_json::json!("Charlie"))
        })
        .returning(|_| Ok(RecordOutcome::Completed));

    mock_storage
        .expect_delete_incoming_record()
        .returning(|_| Ok(()));

    let sync_processor = SyncProcessor::new(
        create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    );

    let result = sync_processor.pull_sync_once_local().await;
    assert_eq!(result.unwrap(), 1);
}

#[macros::async_test_all]
async fn test_pull_merge_different_record_id_no_merge() {
    let mut mock_storage = MockSyncStorage::new();

    let mut incoming_data = HashMap::new();
    incoming_data.insert("name".to_string(), "\"Alice\"".to_string());
    let incoming_record = crate::sync::storage::IncomingChange {
        new_state: create_record_with_data("Contact", "c1", 5, incoming_data),
        old_state: None,
    };

    // Outgoing change for a DIFFERENT RecordId: should NOT be merged
    let mut fields = HashMap::new();
    fields.insert("deleted_at".to_string(), "999".to_string());
    let outgoing = create_outgoing_change_with_fields("Contact", "c2", 1, fields);

    mock_storage
        .expect_get_incoming_records()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![incoming_record.clone()]));

    let outgoing_clone = outgoing.clone();
    mock_storage
        .expect_get_pending_outgoing_changes()
        .with(eq(u32::MAX))
        .returning(move |_| Ok(vec![outgoing_clone.clone()]));

    mock_storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));

    let mut mock_handler = MockNewRecordHandler::new();
    mock_handler
        .expect_on_incoming_change()
        .times(1)
        .withf(|change| {
            // No merge: handler sees raw incoming without deleted_at
            change.new_state.data.get("name") == Some(&serde_json::json!("Alice"))
                && !change.new_state.data.contains_key("deleted_at")
        })
        .returning(|_| Ok(RecordOutcome::Completed));

    mock_storage
        .expect_delete_incoming_record()
        .returning(|_| Ok(()));

    let sync_processor = SyncProcessor::new(
        create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    );

    let result = sync_processor.pull_sync_once_local().await;
    assert_eq!(result.unwrap(), 1);
}
