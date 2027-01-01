use super::{INITIAL_BACKOFF, is_same_server, next_trigger};
use crate::sync::proto::{
    GetLockReply, GetLockRequest, ListChangesReply, ListChangesRequest, ListenChangesRequest,
    Notification, SetLockReply, SetLockRequest, SetRecordReply, SetRecordRequest, SetRecordStatus,
};
use crate::sync::storage::{self, MockSyncStorage};
use crate::sync::{
    IncomingChange, MockNewRecordHandler, MockSyncSigner, MockSyncerClient, NewRecordHandler,
    OutgoingChange, Record, RecordId, RecordOutcome, SigningClient, SyncProcessor, SyncerClient,
};

use anyhow::anyhow;
use mockall::{
    Sequence,
    predicate::{always, eq},
};
use platform_utils::{time::Instant, tokio};
use std::collections::HashMap;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore, broadcast, mpsc, watch};
use tonic::{Status, Streaming};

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

fn expect_newest_change(storage: &mut MockSyncStorage, queue_id: Option<u64>) {
    storage
        .expect_get_latest_outgoing_change()
        .returning(move || Ok(queue_id.map(|id| create_outgoing_change("test", "newest", id))));
}

// Helper to create a SigningClient with mocks
fn create_signing_client(
    client: impl SyncerClient + 'static,
    mut signer: MockSyncSigner,
) -> SigningClient {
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

fn create_processor(
    storage: MockSyncStorage,
    handler: MockNewRecordHandler,
    client: MockSyncerClient,
) -> SyncProcessor {
    SyncProcessor::new(
        create_signing_client(client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(handler),
        Arc::new(storage),
    )
}

/// Skips the check of the server, which the first pull does otherwise.
fn checked(processor: SyncProcessor) -> SyncProcessor {
    processor.server_checked.store(true, Ordering::Relaxed);
    processor
}

#[macros::async_test_all]
async fn test_prepare_without_outgoing_record() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .returning(|| Ok(None));

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

    // Execute
    let result = sync_processor.prepare(false).await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_prepare_replays_latest_outgoing_record() {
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

    mock_storage
        .expect_get_incoming_records()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor =
        SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

    // Execute
    let result = sync_processor.prepare(false).await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_prepare_fails_when_replay_fails() {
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
    let result = sync_processor.prepare(false).await;

    // Verify
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().to_string(), "Handler error");
}

#[macros::async_test_all]
async fn test_push_sync_once_no_pending_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.push_sync_once(true).await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_push_sync_once_with_pending_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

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

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.push_sync_once(true).await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_push_sync_once_client_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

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
        .returning(|_| Err(Status::unavailable("Network error").into()));

    let (_tx, rx) = broadcast::channel(10);
    let mock_handler = Arc::new(MockNewRecordHandler::new());
    let client = create_signing_client(mock_client, MockSyncSigner::new());

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.push_sync_once(true).await;

    // Verify
    let error = result.unwrap_err().downcast::<Status>().unwrap();
    assert_eq!(error.message(), "Network error");
}

#[macros::async_test_all]
async fn test_push_sync_once_unknown_status_keeps_change_queued() {
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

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

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    let result = sync_processor.push_sync_once(true).await;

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

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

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

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.pull_sync_once().await;

    // Verify
    assert!(result.is_ok());
}

#[macros::async_test_all]
async fn test_pull_sync_once_local_with_incoming_changes() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    expect_newest_change(&mut mock_storage, None);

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
    expect_newest_change(&mut mock_storage, None);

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
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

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

    let sync_processor = checked(SyncProcessor::new(
        create_signing_client(mock_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(MockNewRecordHandler::new()),
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.push_sync_once(true).await;

    // Verify: only the non-conflicting record was pushed
    assert_eq!(result.unwrap(), Some(1));
}

#[macros::async_test_all]
async fn test_sync_step_skips_outgoing_when_pull_fails() {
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
    let sync_processor = checked(SyncProcessor::new(
        create_signing_client(mock_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(mock_handler),
        Arc::new(mock_storage),
    ));

    // Execute
    let error = sync_processor.sync_step(true).await.unwrap_err();

    // Verify
    assert_eq!(error.to_string(), "pull failed");
}

#[macros::async_test_all]
#[allow(clippy::too_many_lines)]
async fn test_upgrade_recovery_flow_defers_then_advances_cursor_then_applies() {
    // Phase 1: old client defers incompatible record and keeps it in incoming storage.
    let mut old_storage = MockSyncStorage::new();
    expect_newest_change(&mut old_storage, None);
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

    let old_processor = checked(SyncProcessor::new(
        create_signing_client(old_client, MockSyncSigner::new()),
        broadcast::channel(10).1,
        Arc::new(old_handler),
        Arc::new(old_storage),
    ));

    let first_pull = old_processor.pull_sync_once().await.unwrap();
    let second_pull = old_processor.pull_sync_once().await.unwrap();
    assert_eq!(first_pull, Some(0));
    assert_eq!(second_pull, Some(0));

    // Phase 2: upgraded client can now apply and remove previously deferred row.
    let mut upgraded_storage = MockSyncStorage::new();
    expect_newest_change(&mut upgraded_storage, None);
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
async fn test_prepare_resets_last_and_without_network() {
    let mut storage = MockSyncStorage::new();
    let mut sequence = Sequence::new();
    storage
        .expect_get_latest_outgoing_change()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|| Ok(None));
    storage
        .expect_get_incoming_records()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_reset_sync_state()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|| Ok(()));

    let processor = create_processor(
        storage,
        MockNewRecordHandler::new(),
        MockSyncerClient::new(),
    );

    processor.prepare(true).await.unwrap();
}

/// The reset would delete the stored records that were not applied.
#[macros::async_test_all]
async fn test_prepare_does_not_reset_when_stored_records_cannot_be_read() {
    let mut storage = MockSyncStorage::new();
    storage
        .expect_get_latest_outgoing_change()
        .returning(|| Ok(None));
    storage.expect_get_incoming_records().returning(|_| {
        Err(storage::SyncStorageError::Implementation(
            "disk error".to_string(),
        ))
    });
    storage.expect_reset_sync_state().never();
    let processor = create_processor(
        storage,
        MockNewRecordHandler::new(),
        MockSyncerClient::new(),
    );

    processor.prepare(true).await.unwrap_err();
    processor.prepare(false).await.unwrap();
}

#[macros::async_test_all]
async fn test_prepare_does_not_fail_when_applying_stored_records_fails() {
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

    let processor = create_processor(mock_storage, mock_handler, MockSyncerClient::new());

    processor.prepare(false).await.unwrap();
}

#[macros::async_test_all]
async fn test_sync_loop_handles_push_trigger() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // For initial pull_sync_once
    mock_storage
        .expect_get_last_revision()
        .times(1)
        .returning(|| Ok(0));

    // For initial pull + push_sync_batch after the trigger (checks for pending incoming)
    mock_storage
        .expect_get_incoming_records()
        .times(2)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

    // For push_sync_once
    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

    // Nothing is queued at startup
    mock_storage
        .expect_get_pending_outgoing_changes()
        .times(1)
        .with(eq(u32::MAX))
        .returning(|_| Ok(Vec::new()));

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
    tokio::time::timeout(Duration::from_millis(500), task_handle)
        .await
        .unwrap()
        .unwrap();
}

#[macros::async_test_all]
async fn test_sync_loop_handles_pull_trigger() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();

    // For initial pull_sync_once + triggered pull_sync_once
    mock_storage
        .expect_get_last_revision()
        .times(2)
        .returning(|| Ok(0));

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

    // For push_sync_once after each pull
    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));
    mock_storage
        .expect_get_pending_outgoing_changes()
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
    tokio::time::timeout(Duration::from_millis(500), task_handle)
        .await
        .unwrap()
        .unwrap();
}

#[macros::async_test_all]
async fn test_sync_signer_encryption_failure() {
    // Setup
    let mut mock_storage = MockSyncStorage::new();
    let test_change = create_outgoing_change("test", "123", 1);

    mock_storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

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

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.push_sync_once(true).await;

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
        .expect_get_sync_records()
        .times(1)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));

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

    let sync_processor = checked(SyncProcessor::new(
        client,
        rx,
        mock_handler,
        Arc::new(mock_storage),
    ));

    // Execute
    let result = sync_processor.push_sync_once(true).await;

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
    expect_newest_change(&mut mock_storage, None);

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
    expect_newest_change(&mut mock_storage, Some(1));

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
    expect_newest_change(&mut mock_storage, Some(2));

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
    expect_newest_change(&mut mock_storage, Some(1));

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

fn create_contact(revision: u64, name: &str) -> storage::Record {
    let data = HashMap::from([("name".to_string(), format!("\"{name}\""))]);
    create_record_with_data("Contact", "c1", revision, data)
}

/// Storage that holds one record at revision 0, with the server's copy at
/// revision 7 waiting to be merged with it, and no queued changes.
fn storage_with_unmerged_record() -> MockSyncStorage {
    let mut storage = MockSyncStorage::new();
    expect_newest_change(&mut storage, None);
    storage.expect_get_incoming_records().returning(|_| {
        Ok(vec![storage::IncomingChange {
            new_state: create_contact(7, "Server"),
            old_state: Some(create_contact(0, "Local")),
        }])
    });
    storage
        .expect_get_sync_records()
        .with(eq(0))
        .returning(|_| Ok(vec![create_contact(0, "Local")]));
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage
}

fn expect_local_win(handler: &mut MockNewRecordHandler) {
    handler.expect_merge_unsynced().returning(|local, remote| {
        Some(Record {
            revision: remote.revision,
            ..local.clone()
        })
    });
}

fn expect_push(client: &mut MockSyncerClient, parent_revision: u64, new_revision: u64) {
    client
        .expect_set_record()
        .times(1)
        .withf(move |req| req.record.as_ref().unwrap().revision == parent_revision)
        .returning(move |_| {
            Ok(SetRecordReply {
                status: crate::sync::proto::SetRecordStatus::Success as i32,
                new_revision,
            })
        });
}

#[macros::async_test_all]
async fn failed_merge_is_not_pushed() {
    for outcome in [None, Some(RecordOutcome::Deferred)] {
        let mut storage = storage_with_unmerged_record();
        storage
            .expect_update_record_from_incoming()
            .returning(|_| Ok(()));
        let mut handler = MockNewRecordHandler::new();
        expect_local_win(&mut handler);
        handler
            .expect_on_incoming_change()
            .times(1)
            .returning(move |_| outcome.ok_or_else(|| anyhow!("Handler error")));
        let mut client = MockSyncerClient::new();
        client.expect_set_record().times(0);
        let processor = checked(create_processor(storage, handler, client));

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
        assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
    }
}

#[macros::async_test_all]
async fn unreadable_server_copy_waits_for_an_upgrade() {
    let mut storage = storage_with_unmerged_record();
    storage.expect_update_record_from_incoming().times(0);
    storage.expect_delete_incoming_record().times(0);
    let mut handler = MockNewRecordHandler::new();
    handler
        .expect_merge_unsynced()
        .times(1)
        .returning(|_, _| None);
    handler.expect_on_incoming_change().times(0);
    let mut client = MockSyncerClient::new();
    client.expect_set_record().times(0);
    let processor = checked(create_processor(storage, handler, client));

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
    assert_eq!(processor.push_sync_once(true).await.unwrap(), None);

    let mut storage = storage_with_unmerged_record();
    storage
        .expect_update_record_from_incoming()
        .times(1)
        .withf(|record| record.revision == 0)
        .returning(|_| Ok(()));
    storage
        .expect_complete_outgoing_sync()
        .times(1)
        .withf(|record, local_revision| record.revision == 8 && *local_revision == 0)
        .returning(|_, _| Ok(()));
    storage
        .expect_delete_incoming_record()
        .times(1)
        .withf(|record| record.revision == 7)
        .returning(|_| Ok(()));
    let mut upgraded_handler = MockNewRecordHandler::new();
    expect_local_win(&mut upgraded_handler);
    upgraded_handler
        .expect_on_incoming_change()
        .times(1)
        .returning(|_| Ok(RecordOutcome::Completed));
    let mut client = MockSyncerClient::new();
    expect_push(&mut client, 7, 8);
    let processor = checked(create_processor(storage, upgraded_handler, client));

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
    assert_eq!(processor.push_sync_once(true).await.unwrap(), Some(1));
}

/// A reset puts a record this app could not apply at revision 0 on both sides.
#[macros::async_test_all]
async fn deferred_record_is_pushed_only_once_applied() {
    let mut storage = MockSyncStorage::new();
    expect_newest_change(&mut storage, None);
    let mut sequence = Sequence::new();
    for incoming_count in [1, 1, 1, 0] {
        storage
            .expect_get_incoming_records()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(move |_| {
                let change = storage::IncomingChange {
                    new_state: create_contact(0, "Local"),
                    old_state: Some(create_contact(0, "Local")),
                };
                Ok(vec![change; incoming_count])
            });
    }
    storage
        .expect_get_sync_records()
        .returning(|_| Ok(vec![create_contact(0, "Local")]));
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_delete_incoming_record()
        .times(1)
        .withf(|record| record.revision == 0)
        .returning(|_| Ok(()));
    storage
        .expect_complete_outgoing_sync()
        .times(1)
        .returning(|_, _| Ok(()));
    let mut handler = MockNewRecordHandler::new();
    let mut outcomes = vec![RecordOutcome::Completed, RecordOutcome::Deferred];
    handler
        .expect_on_incoming_change()
        .times(2)
        .returning(move |_| Ok(outcomes.pop().unwrap()));
    let mut client = MockSyncerClient::new();
    expect_push(&mut client, 0, 1);
    let processor = checked(create_processor(storage, handler, client));

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
    assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
    assert_eq!(processor.push_sync_once(true).await.unwrap(), Some(1));
}

/// Storage with queued changes 1 and 3 on record "a", and 2 on record "b".
fn storage_with_changes_to_two_records(completed_ids: Vec<u64>) -> MockSyncStorage {
    let mut storage = MockSyncStorage::new();
    storage
        .expect_get_sync_records()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_get_incoming_records()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| {
            Ok(vec![
                create_outgoing_change("test", "a", 1),
                create_outgoing_change("test", "b", 2),
                create_outgoing_change("test", "a", 3),
            ])
        });
    for id in completed_ids {
        storage
            .expect_complete_outgoing_sync()
            .times(1)
            .with(always(), eq(id))
            .returning(|_, _| Ok(()));
    }
    storage
}

fn refuse_record(client: &mut MockSyncerClient, data_id: &str, times: usize) {
    let id = RecordId::new("test", data_id).to_id_string();
    client
        .expect_set_record()
        .times(times)
        .withf(move |req| req.record.as_ref().is_some_and(|record| record.id == id))
        .returning(|_| Err(Status::invalid_argument("too large").into()));
}

#[macros::async_test_all]
async fn refused_change_holds_back_only_its_record() {
    let mut client = MockSyncerClient::new();
    refuse_record(&mut client, "a", 1);
    expect_push(&mut client, 0, 1);
    let processor = checked(create_processor(
        storage_with_changes_to_two_records(vec![2]),
        MockNewRecordHandler::new(),
        client,
    ));

    assert_eq!(processor.push_sync_once(true).await.unwrap(), Some(1));
}

#[macros::async_test_all]
async fn refused_change_is_sent_once() {
    let mut client = MockSyncerClient::new();
    refuse_record(&mut client, "a", 1);
    refuse_record(&mut client, "b", 1);
    let processor = checked(create_processor(
        storage_with_changes_to_two_records(vec![]),
        MockNewRecordHandler::new(),
        client,
    ));

    for _ in 0..2 {
        assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
    }
}

/// The server gives the same answer when the clock of the device is off.
#[macros::async_test_all]
async fn refused_change_is_not_skipped_without_a_pull() {
    let mut client = MockSyncerClient::new();
    refuse_record(&mut client, "a", 2);
    let mut handler = MockNewRecordHandler::new();
    handler.expect_on_sync_failed().times(2).returning(|| ());
    let processor = checked(create_processor(
        storage_with_changes_to_two_records(vec![]),
        handler,
        client,
    ));

    for _ in 0..2 {
        processor.sync_step(false).await.unwrap_err();
    }
}

#[macros::async_test_all]
async fn outdated_incoming_row_is_dropped() {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_incoming_records().returning(|_| {
        Ok(vec![storage::IncomingChange {
            new_state: create_contact(7, "Server"),
            old_state: Some(create_contact(9, "Local")),
        }])
    });
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_delete_incoming_record()
        .times(1)
        .withf(|record| record.revision == 7)
        .returning(|_| Ok(()));
    let processor = create_processor(
        storage,
        MockNewRecordHandler::new(),
        MockSyncerClient::new(),
    );

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
}

#[macros::async_test_all]
async fn only_the_newest_incoming_revision_is_applied() {
    let mut storage = MockSyncStorage::new();
    expect_newest_change(&mut storage, None);
    storage.expect_get_incoming_records().returning(|_| {
        Ok([6, 7]
            .map(|revision| storage::IncomingChange {
                new_state: create_contact(revision, "Server"),
                old_state: Some(create_contact(5, "Local")),
            })
            .to_vec())
    });
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_update_record_from_incoming()
        .times(1)
        .withf(|record| record.revision == 7)
        .returning(|_| Ok(()));
    storage
        .expect_delete_incoming_record()
        .times(2)
        .returning(|_| Ok(()));
    let mut handler = MockNewRecordHandler::new();
    handler
        .expect_on_incoming_change()
        .times(1)
        .withf(|change| change.new_state.revision == 7)
        .returning(|_| Ok(RecordOutcome::Completed));
    let processor = create_processor(storage, handler, MockSyncerClient::new());

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
}

#[macros::async_test_all]
async fn local_win_is_stored_before_the_wallet_tables() {
    let mut storage = storage_with_unmerged_record();
    let mut handler = MockNewRecordHandler::new();
    expect_local_win(&mut handler);
    let mut sequence = Sequence::new();
    storage
        .expect_update_record_from_incoming()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|record| {
            record.revision == 0 && record.data.get("name").map(String::as_str) == Some("\"Local\"")
        })
        .returning(|_| Ok(()));
    handler
        .expect_on_incoming_change()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|change| change.new_state.data.get("name") == Some(&serde_json::json!("Local")))
        .returning(|_| Ok(RecordOutcome::Completed));
    let processor = create_processor(storage, handler, MockSyncerClient::new());

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
    // Waits for its push, and is not applied again.
    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
}

/// Storage with a record at revision 0, the incoming row a reset kept for it, and
/// a newer server copy at revision 7.
fn storage_with_kept_record() -> MockSyncStorage {
    let mut storage = MockSyncStorage::new();
    expect_newest_change(&mut storage, None);
    storage.expect_get_incoming_records().returning(|_| {
        Ok([create_contact(0, "Local"), create_contact(7, "Server")]
            .map(|new_state| storage::IncomingChange {
                new_state,
                old_state: Some(create_contact(0, "Local")),
            })
            .to_vec())
    });
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage
}

#[macros::async_test_all]
async fn kept_record_is_deleted_before_a_resolved_merge_is_stored() {
    let mut storage = storage_with_kept_record();
    let mut handler = MockNewRecordHandler::new();
    let mut sequence = Sequence::new();
    handler
        .expect_merge_unsynced()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|local, _| Some(local.clone()));
    storage
        .expect_delete_incoming_record()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|record| record.revision == 0)
        .returning(|_| Ok(()));
    storage
        .expect_update_record_from_incoming()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(()));
    handler
        .expect_on_incoming_change()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(RecordOutcome::Completed));
    let processor = create_processor(storage, handler, MockSyncerClient::new());

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
}

#[macros::async_test_all]
async fn kept_record_stays_while_the_newer_copy_is_unreadable() {
    let mut storage = storage_with_kept_record();
    storage.expect_delete_incoming_record().times(0);
    let mut handler = MockNewRecordHandler::new();
    handler
        .expect_merge_unsynced()
        .times(1)
        .returning(|_, _| None);
    let processor = create_processor(storage, handler, MockSyncerClient::new());

    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
}

#[macros::async_test_all]
async fn unsynced_records_are_queried_until_none_is_left() {
    let mut storage = MockSyncStorage::new();
    storage
        .expect_get_sync_records()
        .times(2)
        .with(eq(0))
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_get_latest_outgoing_change()
        .returning(|| Ok(None));
    storage
        .expect_get_incoming_records()
        .returning(|_| Ok(Vec::new()));
    storage.expect_reset_sync_state().returning(|| Ok(()));
    let processor = checked(create_processor(
        storage,
        MockNewRecordHandler::new(),
        MockSyncerClient::new(),
    ));

    processor.push_sync_once(true).await.unwrap();
    processor.push_sync_once(true).await.unwrap();
    processor.prepare(true).await.unwrap();
    processor.push_sync_once(true).await.unwrap();
}

fn contact_model(revision: u64, name: &str) -> Record {
    Record::try_from(&create_contact(revision, name)).unwrap()
}

fn other_model(revision: u64) -> Record {
    Record::try_from(&create_record("Contact", "other", revision)).unwrap()
}

#[macros::test_all]
fn server_without_records_is_different() {
    let last_synced = contact_model(5, "Local");
    for reached_end in [true, false] {
        assert_eq!(
            is_same_server(Some(&last_synced), 5, &[], reached_end),
            Some(false)
        );
        assert_eq!(is_same_server(None, 5, &[], reached_end), Some(false));
    }
}

#[macros::test_all]
fn server_is_the_same_without_a_local_record_to_compare() {
    for reached_end in [true, false] {
        assert_eq!(
            is_same_server(None, 5, &[other_model(5)], reached_end),
            Some(true)
        );
    }
}

#[macros::test_all]
fn last_synced_record_at_its_revision_decides_by_its_data() {
    let last_synced = contact_model(5, "Local");
    for reached_end in [true, false] {
        for (name, expected) in [("Local", true), ("Other", false)] {
            let received = [contact_model(5, name), other_model(6)];
            assert_eq!(
                is_same_server(Some(&last_synced), 5, &received, reached_end),
                Some(expected)
            );
        }
    }
}

#[macros::test_all]
fn last_synced_record_edited_since_is_the_same_server() {
    let last_synced = contact_model(5, "Local");
    let received = [other_model(6), contact_model(7, "Edited")];
    for reached_end in [true, false] {
        assert_eq!(
            is_same_server(Some(&last_synced), 5, &received, reached_end),
            Some(true)
        );
    }
}

#[macros::test_all]
fn missing_last_synced_record_decides_only_at_the_end() {
    let last_synced = contact_model(5, "Local");
    // Another record holds the revision of the last synced one.
    let received = [other_model(5)];
    assert_eq!(
        is_same_server(Some(&last_synced), 5, &received, true),
        Some(false)
    );
    assert_eq!(
        is_same_server(Some(&last_synced), 5, &received, false),
        None
    );
}

#[macros::async_test_all]
async fn nothing_is_stored_before_the_check_decides() {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_last_revision().returning(|| Ok(5));
    storage
        .expect_get_sync_records()
        .with(eq(5))
        .returning(|_| Ok(vec![create_contact(5, "Local")]));
    storage.expect_insert_incoming_records().times(0);
    storage.expect_reset_sync_state().times(0);
    let mut client = MockSyncerClient::new();
    client
        .expect_list_changes()
        .times(1)
        .withf(|req| req.since_revision == 4)
        .returning(|_| {
            let changes = (6..1_006)
                .map(|revision| crate::sync::proto::Record {
                    id: format!("test:{revision}"),
                    revision,
                    schema_version: "1.0.0".to_string(),
                    data: format!(
                        r#"{{"id":{{"type":"test","data_id":"{revision}"}},"data":{{}}}}"#
                    )
                    .into_bytes(),
                })
                .collect();
            Ok(crate::sync::proto::ListChangesReply { changes })
        });
    client
        .expect_list_changes()
        .times(1)
        .withf(|req| req.since_revision == 1_005)
        .returning(|_| Err(anyhow!("second page failed")));
    client.expect_set_record().times(0);
    let processor = create_processor(storage, MockNewRecordHandler::new(), client);

    let error = processor.pull_sync_once().await.unwrap_err();

    assert_eq!(error.to_string(), "second page failed");
    assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
}

#[macros::async_test_all]
async fn server_is_checked_once() {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_last_revision().returning(|| Ok(5));
    storage
        .expect_get_sync_records()
        .times(1)
        .with(eq(5))
        .returning(|_| Ok(vec![create_contact(5, "Local")]));
    storage
        .expect_get_incoming_records()
        .returning(|_| Ok(Vec::new()));
    storage.expect_insert_incoming_records().times(0);
    storage.expect_reset_sync_state().times(0);
    let mut client = MockSyncerClient::new();
    let mut sequence = Sequence::new();
    client
        .expect_list_changes()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|req| req.since_revision == 4)
        .returning(|_| {
            let data = r#"{"id":{"type":"Contact","data_id":"c1"},"data":{"name":"Local"}}"#;
            Ok(crate::sync::proto::ListChangesReply {
                changes: vec![crate::sync::proto::Record {
                    id: "Contact:c1".to_string(),
                    revision: 5,
                    schema_version: "1.0.0".to_string(),
                    data: data.as_bytes().to_vec(),
                }],
            })
        });
    client
        .expect_list_changes()
        .times(1)
        .in_sequence(&mut sequence)
        .withf(|req| req.since_revision == 5)
        .returning(|_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: Vec::new(),
            })
        });
    let processor = create_processor(storage, MockNewRecordHandler::new(), client);

    assert_eq!(processor.pull_sync_once().await.unwrap(), Some(0));
    assert_eq!(processor.pull_sync_once().await.unwrap(), Some(0));
}

/// Storage last synced at revision 5, whose server turns out to have no records.
fn storage_of_a_wiped_server(sequence: &mut Sequence) -> MockSyncStorage {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_last_revision().returning(|| Ok(5));
    storage
        .expect_get_sync_records()
        .returning(|_| Ok(vec![create_contact(5, "synced")]));
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    expect_newest_change(&mut storage, None);
    storage
        .expect_get_incoming_records()
        .times(1)
        .in_sequence(sequence)
        .returning(|_| Err(storage_error()));
    storage
}

fn storage_error() -> storage::SyncStorageError {
    storage::SyncStorageError::Implementation("disk error".to_string())
}

fn client_without_records() -> MockSyncerClient {
    let mut client = MockSyncerClient::new();
    client.expect_list_changes().returning(|_| {
        Ok(ListChangesReply {
            changes: Vec::new(),
        })
    });
    client
}

/// The reset deletes the stored records that were not applied.
#[macros::async_test_all]
async fn stored_records_are_applied_before_a_wiped_server_causes_a_reset() {
    let mut sequence = Sequence::new();
    let mut storage = storage_of_a_wiped_server(&mut sequence);
    storage
        .expect_get_incoming_records()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| {
            Ok(vec![storage::IncomingChange {
                new_state: create_record("test", "stored", 5),
                old_state: None,
            }])
        });
    storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));
    let mut handler = MockNewRecordHandler::new();
    handler
        .expect_on_incoming_change()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(RecordOutcome::Completed));
    storage
        .expect_delete_incoming_record()
        .returning(|_| Ok(()));
    storage
        .expect_reset_sync_state()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|| Ok(()));
    storage
        .expect_get_incoming_records()
        .returning(|_| Ok(Vec::new()));
    let processor = create_processor(storage, handler, client_without_records());

    processor.pull_sync_once().await.unwrap_err();
    processor.pull_sync_once().await.unwrap();
}

/// Applying the record may have overwritten the edit in the wallet's tables.
#[macros::async_test_all]
async fn edited_record_is_kept_until_the_edit_is_applied() {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_incoming_records().returning(|_| {
        Ok(vec![storage::IncomingChange {
            new_state: create_contact(5, "incoming"),
            old_state: None,
        }])
    });
    storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));
    let edit =
        || create_outgoing_change_with_fields("Contact", "c1", 1, create_contact(0, "edit").data);
    expect_newest_change(&mut storage, Some(1));
    let mut sequence = Sequence::new();
    let mut handler = MockNewRecordHandler::new();
    let mut expect_read_and_apply = |result: Option<Vec<storage::OutgoingChange>>, name| {
        storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(move |_| result.clone().ok_or_else(storage_error));
        if let Some(name) = name {
            handler
                .expect_on_incoming_change()
                .times(1)
                .in_sequence(&mut sequence)
                .withf(move |change| change.new_state.data["name"] == name)
                .returning(|_| Ok(RecordOutcome::Completed));
        }
    };
    expect_read_and_apply(Some(Vec::new()), Some("incoming"));
    expect_read_and_apply(None, None);
    expect_read_and_apply(Some(vec![edit()]), Some("edit"));
    storage
        .expect_delete_incoming_record()
        .times(1)
        .in_sequence(&mut sequence)
        .returning(|_| Ok(()));
    let processor = create_processor(storage, handler, MockSyncerClient::new());

    processor.pull_sync_once_local().await.unwrap_err();
    assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
}

/// Only a failed sync is retried soon.
#[macros::async_test_all]
async fn failure_to_apply_an_edit_fails_the_sync() {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_incoming_records().returning(|_| {
        Ok(vec![storage::IncomingChange {
            new_state: create_contact(5, "incoming"),
            old_state: None,
        }])
    });
    storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));
    expect_newest_change(&mut storage, Some(1));
    let mut sequence = Sequence::new();
    for changes in [
        vec![],
        vec![create_outgoing_change_with_fields(
            "Contact",
            "c1",
            1,
            HashMap::new(),
        )],
    ] {
        storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(move |_| Ok(changes.clone()));
    }
    storage.expect_delete_incoming_record().never();
    let mut handler = MockNewRecordHandler::new();
    let mut handler_calls = Sequence::new();
    handler
        .expect_on_incoming_change()
        .times(1)
        .in_sequence(&mut handler_calls)
        .returning(|_| Ok(RecordOutcome::Completed));
    handler
        .expect_on_incoming_change()
        .times(1)
        .in_sequence(&mut handler_calls)
        .returning(|_| Err(anyhow!("disk error")));
    let processor = create_processor(storage, handler, MockSyncerClient::new());

    processor.pull_sync_once_local().await.unwrap_err();
}

#[macros::async_test_all]
async fn different_server_makes_earlier_merges_run_again() {
    let mut storage = storage_with_unmerged_record();
    storage
        .expect_get_latest_outgoing_change()
        .returning(|| Ok(None));
    storage.expect_get_last_revision().returning(|| Ok(7));
    storage
        .expect_get_sync_records()
        .with(eq(7))
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_reset_sync_state()
        .times(1)
        .returning(|| Ok(()));
    storage
        .expect_update_record_from_incoming()
        .returning(|_| Ok(()));
    let mut handler = MockNewRecordHandler::new();
    expect_local_win(&mut handler);
    handler
        .expect_on_incoming_change()
        .times(2)
        .returning(|_| Ok(RecordOutcome::Completed));
    let mut client = MockSyncerClient::new();
    let mut sequence = Sequence::new();
    for since_revision in [6, 0] {
        client
            .expect_list_changes()
            .times(1)
            .in_sequence(&mut sequence)
            .withf(move |req| req.since_revision == since_revision)
            .returning(|_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: Vec::new(),
                })
            });
    }
    let processor = create_processor(storage, handler, client);

    processor.prepare(false).await.unwrap();

    assert_eq!(processor.pull_sync_once().await.unwrap(), Some(1));
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Call {
    ListenChanges,
    ListChanges,
    SetRecord,
    Apply,
    Completed(Option<u32>, Option<u32>),
    Failed,
}

/// The server and the wallet around a sync loop. Reports every call to the test
/// before answering it. The server has no changes to pull.
#[derive(Clone)]
struct FakePeers {
    calls: mpsc::UnboundedSender<Call>,
    /// The first call of this kind fails.
    failing_call: Arc<std::sync::Mutex<Option<Call>>>,
    blocked_call: Option<Call>,
    /// `blocked_call` is answered once this is closed.
    gate: Arc<Semaphore>,
}

impl FakePeers {
    async fn report(&self, call: Call) -> anyhow::Result<()> {
        self.calls.send(call).unwrap();
        if self.blocked_call == Some(call) {
            let _ = self.gate.acquire().await;
        }
        let mut failing_call = self.failing_call.lock().unwrap();
        if failing_call.take_if(|failing| *failing == call).is_some() {
            return Err(anyhow!("{call:?} failed"));
        }
        Ok(())
    }
}

#[macros::async_trait]
impl SyncerClient for FakePeers {
    async fn set_record(&self, _: SetRecordRequest) -> anyhow::Result<SetRecordReply> {
        let status = match self.report(Call::SetRecord).await {
            Ok(()) => SetRecordStatus::Success,
            Err(_) => SetRecordStatus::Conflict,
        };
        Ok(SetRecordReply {
            status: status.into(),
            new_revision: 1,
        })
    }

    async fn list_changes(&self, _: ListChangesRequest) -> anyhow::Result<ListChangesReply> {
        self.report(Call::ListChanges).await?;
        Ok(ListChangesReply {
            changes: Vec::new(),
        })
    }

    async fn listen_changes(
        &self,
        _: ListenChangesRequest,
    ) -> anyhow::Result<Streaming<Notification>> {
        self.report(Call::ListenChanges).await?;
        Err(anyhow!("not supported"))
    }

    async fn set_lock(&self, _: SetLockRequest) -> anyhow::Result<SetLockReply> {
        Err(anyhow!("not supported"))
    }

    async fn get_lock(&self, _: GetLockRequest) -> anyhow::Result<GetLockReply> {
        Err(anyhow!("not supported"))
    }
}

#[macros::async_trait]
impl NewRecordHandler for FakePeers {
    async fn on_incoming_change(&self, _: IncomingChange) -> anyhow::Result<RecordOutcome> {
        self.report(Call::Apply).await?;
        Ok(RecordOutcome::Completed)
    }

    async fn on_replay_outgoing_change(&self, _: OutgoingChange) -> anyhow::Result<()> {
        Ok(())
    }

    fn merge_unsynced(&self, _: &Record, _: &Record) -> Option<Record> {
        None
    }

    async fn on_sync_completed(
        &self,
        incoming_count: Option<u32>,
        outgoing_count: Option<u32>,
    ) -> anyhow::Result<()> {
        self.report(Call::Completed(incoming_count, outgoing_count))
            .await
    }

    async fn on_sync_failed(&self) {
        let _ = self.report(Call::Failed).await;
    }
}

type Queue = Arc<std::sync::Mutex<Vec<storage::OutgoingChange>>>;

fn storage_with_queue(queue: &Queue) -> MockSyncStorage {
    let mut storage = MockSyncStorage::new();
    storage.expect_get_last_revision().returning(|| Ok(0));
    storage
        .expect_get_incoming_records()
        .returning(|_| Ok(Vec::new()));
    storage
        .expect_get_sync_records()
        .returning(|_| Ok(Vec::new()));
    let pending = Arc::clone(queue);
    storage
        .expect_get_pending_outgoing_changes()
        .returning(move |_| Ok(pending.lock().unwrap().clone()));
    let pending = Arc::clone(queue);
    storage
        .expect_complete_outgoing_sync()
        .returning(move |_, local_revision| {
            pending
                .lock()
                .unwrap()
                .retain(|change| change.change.local_revision != local_revision);
            Ok(())
        });
    storage
}

/// A running sync loop that starts with one queued change.
struct RunningLoop {
    queue: Queue,
    calls: mpsc::UnboundedReceiver<Call>,
    gate: Arc<Semaphore>,
    push_trigger: broadcast::Sender<RecordId>,
    pull_trigger: watch::Sender<()>,
    shutdown: watch::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl RunningLoop {
    fn start(failing_call: Option<Call>, blocked_call: Option<Call>) -> Self {
        let queue = Queue::default();
        queue
            .lock()
            .unwrap()
            .push(create_outgoing_change("test", "1", 1));
        let storage = storage_with_queue(&queue);
        Self {
            queue,
            ..Self::start_with(storage, failing_call, blocked_call)
        }
    }

    fn start_with(
        storage: MockSyncStorage,
        failing_call: Option<Call>,
        blocked_call: Option<Call>,
    ) -> Self {
        let (calls_tx, calls) = mpsc::unbounded_channel();
        let gate = Arc::new(Semaphore::new(0));
        let peers = FakePeers {
            calls: calls_tx,
            failing_call: Arc::new(std::sync::Mutex::new(failing_call)),
            blocked_call,
            gate: Arc::clone(&gate),
        };
        let (push_trigger, push_trigger_rx) = broadcast::channel(10);
        let processor = SyncProcessor::new(
            create_signing_client(peers.clone(), MockSyncSigner::new()),
            push_trigger_rx,
            Arc::new(peers),
            Arc::new(storage),
        );
        let (pull_trigger, pull_trigger_rx) = watch::channel(());
        let (shutdown, shutdown_rx) = watch::channel(());
        let task =
            tokio::spawn(async move { processor.sync_loop(shutdown_rx, pull_trigger_rx).await });
        Self {
            queue: Queue::default(),
            calls,
            gate,
            push_trigger,
            pull_trigger,
            shutdown,
            task,
        }
    }

    async fn expect_calls(&mut self, expected: &[Call]) {
        for expected in expected {
            let call = tokio::time::timeout(Duration::from_secs(3), self.calls.recv())
                .await
                .unwrap_or_else(|_| panic!("{expected:?} did not come within 3 seconds"));
            assert_eq!(call.as_ref(), Some(expected));
        }
    }

    /// Expects the loop to end soon, without further calls.
    async fn shut_down(self) {
        self.shutdown.send(()).unwrap();
        self.expect_end().await;
    }

    async fn expect_end(mut self) {
        tokio::time::timeout(Duration::from_secs(1), self.task)
            .await
            .expect("the sync loop is still running")
            .unwrap();
        assert_eq!(self.calls.recv().await, None);
    }
}

const PULLED: Call = Call::Completed(Some(0), None);
const PUSHED: Call = Call::Completed(None, Some(1));

#[macros::async_test_all]
async fn queued_changes_are_pushed_at_startup() {
    let mut sync = RunningLoop::start(None, None);

    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
        .await;
    sync.shut_down().await;
}

#[macros::async_test_all]
async fn change_queued_during_the_startup_push_is_pushed() {
    let mut sync = RunningLoop::start(None, Some(Call::SetRecord));
    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord])
        .await;

    sync.queue
        .lock()
        .unwrap()
        .push(create_outgoing_change("test", "2", 2));
    sync.push_trigger.send(RecordId::new("test", "2")).unwrap();
    sync.gate.close();

    sync.expect_calls(&[PUSHED, Call::SetRecord, PUSHED]).await;
    sync.shut_down().await;
}

#[macros::async_test_all]
async fn queued_changes_are_pushed_after_a_notification() {
    let started_at = Instant::now();
    let mut sync = RunningLoop::start(Some(Call::ListChanges), None);
    sync.expect_calls(&[Call::ListChanges, Call::Failed]).await;

    sync.pull_trigger.send(()).unwrap();

    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
        .await;
    assert!(
        started_at.elapsed() < INITIAL_BACKOFF,
        "only the retry pulled"
    );
    sync.shut_down().await;
}

#[macros::async_test_all]
async fn failed_startup_pull_is_retried() {
    let mut sync = RunningLoop::start(Some(Call::ListChanges), None);

    sync.expect_calls(&[Call::ListChanges, Call::Failed, Call::ListChanges])
        .await;
    sync.expect_calls(&[PULLED, Call::SetRecord, PUSHED]).await;
    sync.shut_down().await;
}

#[macros::async_test_all]
async fn conflicting_push_is_retried_after_a_pull() {
    let mut sync = RunningLoop::start(Some(Call::SetRecord), None);

    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, Call::Failed])
        .await;
    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
        .await;
    sync.shut_down().await;
}

#[macros::async_test_all]
async fn pending_notification_is_pulled_whichever_trigger_wins() {
    let (_backoff_trigger, mut backoff_trigger_rx) = mpsc::channel(1);
    // The winner is random, so each trigger wins some of the rounds.
    for _ in 0..64 {
        let (pull_trigger, mut pull_trigger_rx) = watch::channel(());
        let (push_trigger, mut push_trigger_rx) = broadcast::channel(1);
        pull_trigger.send(()).unwrap();
        push_trigger.send(RecordId::new("test", "1")).unwrap();

        let (pull, _) = next_trigger(
            &mut pull_trigger_rx,
            &mut push_trigger_rx,
            &mut backoff_trigger_rx,
        )
        .await;

        assert!(pull);
    }
}

/// Only a WASM build can fail this, by hanging: elsewhere tokio makes a task
/// yield that keeps polling a closed channel.
#[macros::async_test_all]
async fn shutdown_is_seen_after_the_push_trigger_closed() {
    let mut sync = RunningLoop::start(None, None);
    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
        .await;

    sync.push_trigger = broadcast::channel(1).0;
    // Lets the loop see the closed channel before the shutdown.
    tokio::time::sleep(Duration::from_millis(50)).await;

    sync.shut_down().await;
}

#[macros::async_test_all]
async fn backoff_timer_ends_with_its_handle() {
    let processor = create_processor(
        MockSyncStorage::new(),
        MockNewRecordHandler::new(),
        MockSyncerClient::new(),
    );
    let (backoff_trigger, mut backoff_trigger_rx) = mpsc::channel(1);
    let backoff_handle = Mutex::new(None);
    processor
        .schedule_backoff(&backoff_handle, &backoff_trigger, Duration::from_secs(60))
        .await;
    drop(backoff_trigger);

    drop(backoff_handle);

    let trigger = tokio::time::timeout(Duration::from_secs(1), backoff_trigger_rx.recv())
        .await
        .expect("the backoff timer is still running");
    assert_eq!(trigger, None);
}

#[macros::async_test_all]
async fn synced_is_reported_before_the_push() {
    let mut sync = RunningLoop::start(None, Some(Call::SetRecord));

    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord])
        .await;
}

#[macros::async_test_all]
async fn shutdown_interrupts_a_push() {
    let mut sync = RunningLoop::start(None, Some(Call::SetRecord));
    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord])
        .await;

    sync.shut_down().await;
}

#[macros::async_test_all]
async fn shutdown_interrupts_a_pull() {
    let mut sync = RunningLoop::start(None, Some(Call::ListChanges));
    sync.expect_calls(&[Call::ListChanges]).await;

    sync.shut_down().await;
}

/// A write to a JavaScript storage goes on when the call that started it is dropped,
/// so it could land after the wallet connected again.
#[macros::async_test_all]
async fn shutdown_waits_for_a_running_write() {
    let mut storage = MockSyncStorage::new();
    expect_newest_change(&mut storage, None);
    storage.expect_get_last_revision().returning(|| Ok(0));
    storage
        .expect_get_pending_outgoing_changes()
        .returning(|_| Ok(Vec::new()));
    storage.expect_get_incoming_records().returning(|_| {
        let incoming = |data_id| storage::IncomingChange {
            new_state: create_record("test", data_id, 1),
            old_state: None,
        };
        Ok(vec![incoming("1"), incoming("2")])
    });
    storage
        .expect_update_record_from_incoming()
        .times(1)
        .returning(|_| Ok(()));
    storage
        .expect_delete_incoming_record()
        .times(1)
        .returning(|_| Ok(()));
    let mut sync = RunningLoop::start_with(storage, None, Some(Call::Apply));
    sync.expect_calls(&[Call::ListChanges, Call::Apply]).await;

    sync.shutdown.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!sync.task.is_finished(), "the write is still running");

    sync.gate.close();
    sync.expect_end().await;
}

#[macros::async_test_all]
async fn shutdown_interrupts_a_subscription() {
    let (calls_tx, mut calls) = mpsc::unbounded_channel();
    let peers = FakePeers {
        calls: calls_tx,
        failing_call: Arc::default(),
        blocked_call: Some(Call::ListenChanges),
        gate: Arc::new(Semaphore::new(0)),
    };
    let processor = SyncProcessor::new(
        create_signing_client(peers.clone(), MockSyncSigner::new()),
        broadcast::channel(1).1,
        Arc::new(peers),
        Arc::new(MockSyncStorage::new()),
    );
    let (shutdown, shutdown_rx) = watch::channel(());
    let (pull_trigger, _pull_trigger_rx) = watch::channel(());
    let task = tokio::spawn(async move {
        processor
            .subscribe_updates_forever(shutdown_rx, pull_trigger)
            .await;
    });
    assert_eq!(calls.recv().await, Some(Call::ListenChanges));

    shutdown.send(()).unwrap();

    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the subscription is still running")
        .unwrap();
}

#[macros::async_test_all]
async fn nothing_is_pushed_before_the_check() {
    let started_at = Instant::now();
    let mut sync = RunningLoop::start(Some(Call::ListChanges), None);
    sync.expect_calls(&[Call::ListChanges, Call::Failed]).await;

    sync.push_trigger.send(RecordId::new("test", "1")).unwrap();

    sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
        .await;
    assert!(
        started_at.elapsed() < INITIAL_BACKOFF,
        "only the retry pulled"
    );
    sync.shut_down().await;
}
