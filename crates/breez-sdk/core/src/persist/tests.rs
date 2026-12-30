use std::collections::HashMap;

use bitcoin::hashes::{Hash, sha256};
use chrono::Utc;

use crate::{
    ChainTransaction, DepositClaimError, InstantClaimStatus, LeafRecovery, LnurlWithdrawInfo,
    MaxFee, MaxOnchainFee, Payment, PaymentDetails, PaymentMetadata, PaymentMethod, PaymentStatus,
    PaymentTokenMetadata, PaymentType, RefundState, SparkHtlcDetails, SparkHtlcStatus, Storage,
    StoredWatchtowerExitOutput, TokenTransactionType, UpdateDepositPayload, UpdateLeafRecovery,
    UpdateWatchedAddressPayload, WatchtowerExitRecovery,
    persist::{ObjectCacheRepository, StorageListPaymentsRequest},
    sync_storage::{Record, RecordId, UnversionedRecordChange},
};

fn test_lightning_htlc(payment_hash: &str) -> SparkHtlcDetails {
    SparkHtlcDetails {
        payment_hash: payment_hash.to_string(),
        preimage: None,
        expiry_time: 0,
        status: SparkHtlcStatus::PreimageShared,
    }
}

#[allow(clippy::too_many_lines)]
pub async fn test_sync_storage(storage: Box<dyn Storage>) {
    use std::collections::HashMap;

    // Test 1: Initial state - get_last_revision should return 0
    let last_revision = storage.get_last_revision().await.unwrap();
    assert_eq!(last_revision, 0, "Initial last revision should be 0");

    // Test 2: No pending outgoing changes initially
    let pending = storage.get_pending_outgoing_changes(10).await.unwrap();
    assert_eq!(pending.len(), 0, "Should have no pending outgoing changes");

    // Test 3: No incoming records initially
    let incoming = storage.get_incoming_records(10).await.unwrap();
    assert_eq!(incoming.len(), 0, "Should have no incoming records");

    // Test 4: No latest outgoing change initially
    let latest = storage.get_latest_outgoing_change().await.unwrap();
    assert!(latest.is_none(), "Should have no latest outgoing change");

    // Test 5: Add outgoing change (create new record)
    let mut updated_fields = HashMap::new();
    updated_fields.insert("name".to_string(), "\"Alice\"".to_string());
    updated_fields.insert("age".to_string(), "30".to_string());

    let change1 = UnversionedRecordChange {
        id: RecordId::new("user".to_string(), "user1".to_string()),
        schema_version: "1.0.0".to_string(),
        updated_fields: updated_fields.clone(),
    };

    let revision1 = storage.add_outgoing_change(change1).await.unwrap();
    assert!(revision1 > 0, "First revision should be greater than 0");

    // Test 6: Check pending outgoing changes
    let pending = storage.get_pending_outgoing_changes(10).await.unwrap();
    assert_eq!(pending.len(), 1, "Should have 1 pending outgoing change");
    assert_eq!(pending[0].change.id.r#type, "user");
    assert_eq!(pending[0].change.id.data_id, "user1");
    assert_eq!(pending[0].change.local_revision, revision1);
    assert_eq!(pending[0].change.schema_version, "1.0.0");
    assert_eq!(pending[0].change.updated_fields, updated_fields);
    assert!(
        pending[0].parent.is_none(),
        "First change should have no parent"
    );

    // Test 7: Get latest outgoing change
    let latest = storage.get_latest_outgoing_change().await.unwrap();
    assert!(latest.is_some());
    let latest = latest.unwrap();
    assert_eq!(latest.change.id.r#type, "user");
    assert_eq!(latest.change.local_revision, revision1);

    // Test 8: Complete outgoing sync (moves to sync_state)
    let mut complete_data = HashMap::new();
    complete_data.insert("name".to_string(), "\"Alice\"".to_string());
    complete_data.insert("age".to_string(), "30".to_string());

    let completed_record = Record {
        id: RecordId::new("user".to_string(), "user1".to_string()),
        revision: revision1,
        schema_version: "1.0.0".to_string(),
        data: complete_data,
    };

    storage
        .complete_outgoing_sync(completed_record.clone(), revision1)
        .await
        .unwrap();

    // Test 9: Pending changes should now be empty
    let pending = storage.get_pending_outgoing_changes(10).await.unwrap();
    assert_eq!(
        pending.len(),
        0,
        "Should have no pending changes after completion"
    );

    // Test 10: Last revision should be updated
    let last_revision = storage.get_last_revision().await.unwrap();
    assert_eq!(
        last_revision, revision1,
        "Last revision should match completed revision"
    );

    // Test 11: Add another outgoing change (update existing record)
    let mut updated_fields2 = HashMap::new();
    updated_fields2.insert("age".to_string(), "31".to_string());

    let change2 = UnversionedRecordChange {
        id: RecordId::new("user".to_string(), "user1".to_string()),
        schema_version: "1.0.0".to_string(),
        updated_fields: updated_fields2,
    };

    let revision2 = storage.add_outgoing_change(change2).await.unwrap();
    assert!(revision2 > 0, "Second local queue id should be positive");

    // Test 12: Check pending changes now includes parent
    let pending = storage.get_pending_outgoing_changes(10).await.unwrap();
    assert_eq!(pending.len(), 1, "Should have 1 pending change");
    assert!(
        pending[0].parent.is_some(),
        "Update should have parent record"
    );
    let parent = pending[0].parent.as_ref().unwrap();
    assert_eq!(parent.revision, revision1);
    assert_eq!(parent.id.r#type, "user");

    // Test 13: Insert incoming records
    let mut incoming_data1 = HashMap::new();
    incoming_data1.insert("title".to_string(), "\"Post 1\"".to_string());
    incoming_data1.insert("content".to_string(), "\"Hello World\"".to_string());

    let incoming_record1 = Record {
        id: RecordId::new("post".to_string(), "post1".to_string()),
        revision: 100,
        schema_version: "1.0.0".to_string(),
        data: incoming_data1,
    };

    let mut incoming_data2 = HashMap::new();
    incoming_data2.insert("title".to_string(), "\"Post 2\"".to_string());

    let incoming_record2 = Record {
        id: RecordId::new("post".to_string(), "post2".to_string()),
        revision: 101,
        schema_version: "1.0.0".to_string(),
        data: incoming_data2,
    };

    storage
        .insert_incoming_records(vec![incoming_record1.clone(), incoming_record2.clone()])
        .await
        .unwrap();

    // Test 14: Get incoming records
    let incoming = storage.get_incoming_records(10).await.unwrap();
    assert_eq!(incoming.len(), 2, "Should have 2 incoming records");
    assert_eq!(incoming[0].new_state.id.r#type, "post");
    assert_eq!(incoming[0].new_state.revision, 100);
    assert_eq!(incoming[0].new_state.data, incoming_record1.data);
    assert!(
        incoming[0].old_state.is_none(),
        "New incoming record should have no old state"
    );

    // Test 15: Update record from incoming (moves to sync_state)
    storage
        .update_record_from_incoming(incoming_record1.clone())
        .await
        .unwrap();

    // Test 16: Delete incoming record
    storage
        .delete_incoming_record(incoming_record1.clone())
        .await
        .unwrap();

    // Test 17: Check incoming records after deletion
    let incoming = storage.get_incoming_records(10).await.unwrap();
    assert_eq!(incoming.len(), 1, "Should have 1 incoming record remaining");
    assert_eq!(incoming[0].new_state.id.data_id, "post2");

    // Test 18: Insert incoming record that updates existing state
    let mut updated_incoming_data = HashMap::new();
    updated_incoming_data.insert("title".to_string(), "\"Post 1 Updated\"".to_string());
    updated_incoming_data.insert("content".to_string(), "\"Updated content\"".to_string());

    let updated_incoming_record = Record {
        id: RecordId::new("post".to_string(), "post1".to_string()),
        revision: 102,
        schema_version: "1.0.0".to_string(),
        data: updated_incoming_data,
    };

    storage
        .insert_incoming_records(vec![updated_incoming_record.clone()])
        .await
        .unwrap();

    // Test 19: Get incoming records with old_state
    let incoming = storage.get_incoming_records(10).await.unwrap();
    let post1_update = incoming.iter().find(|r| r.new_state.id.data_id == "post1");
    assert!(post1_update.is_some(), "Should find post1 update");
    let post1_update = post1_update.unwrap();
    assert!(
        post1_update.old_state.is_some(),
        "Update should have old state"
    );
    assert_eq!(
        post1_update.old_state.as_ref().unwrap().revision,
        100,
        "Old state should be original revision"
    );

    // Test 20: Update sync state with a higher incoming revision.
    let cursor_bump_record = Record {
        id: RecordId::new("cursor".to_string(), "bump".to_string()),
        revision: 150,
        schema_version: "1.0.0".to_string(),
        data: HashMap::new(),
    };
    storage
        .update_record_from_incoming(cursor_bump_record)
        .await
        .unwrap();

    // Test 21: Pending outgoing local queue ids should remain unchanged, while the
    // committed sync cursor advances when incoming state is applied.
    let pending = storage.get_pending_outgoing_changes(10).await.unwrap();
    assert!(
        pending[0].change.local_revision == revision2,
        "Pending outgoing local queue id should remain unchanged"
    );
    let last_revision = storage.get_last_revision().await.unwrap();
    assert_eq!(
        last_revision, 150,
        "Committed sync cursor should be advanced"
    );

    // Test 22: Test limit on pending outgoing changes
    // Add multiple changes
    for i in 0..5 {
        let mut fields = HashMap::new();
        fields.insert("value".to_string(), format!("\"{i}\""));

        let change = UnversionedRecordChange {
            id: RecordId::new("test".to_string(), format!("test{i}")),
            schema_version: "1.0.0".to_string(),
            updated_fields: fields,
        };
        storage.add_outgoing_change(change).await.unwrap();
    }

    let pending_limited = storage.get_pending_outgoing_changes(3).await.unwrap();
    assert_eq!(
        pending_limited.len(),
        3,
        "Should respect limit on pending changes"
    );

    // Test 23: Test limit on incoming records
    let incoming_limited = storage.get_incoming_records(1).await.unwrap();
    assert_eq!(
        incoming_limited.len(),
        1,
        "Should respect limit on incoming records"
    );

    // Test 24: Test ordering - pending outgoing should be ordered by revision ASC
    let all_pending = storage.get_pending_outgoing_changes(100).await.unwrap();
    for i in 1..all_pending.len() {
        assert!(
            all_pending[i].change.local_revision
                >= all_pending[i.saturating_sub(1)].change.local_revision,
            "Pending changes should be ordered by local queue id ascending"
        );
    }

    // Test 25: Test ordering - incoming should be ordered by revision ASC
    let all_incoming = storage.get_incoming_records(100).await.unwrap();
    for i in 1..all_incoming.len() {
        assert!(
            all_incoming[i].new_state.revision
                >= all_incoming[i.saturating_sub(1)].new_state.revision,
            "Incoming records should be ordered by revision ascending"
        );
    }

    // Test 26: Test empty insert_incoming_records
    storage.insert_incoming_records(vec![]).await.unwrap();

    // Test 27: Test different record types
    let mut settings_fields = HashMap::new();
    settings_fields.insert("theme".to_string(), "\"dark\"".to_string());

    let settings_change = UnversionedRecordChange {
        id: RecordId::new("settings".to_string(), "global".to_string()),
        schema_version: "2.0.0".to_string(),
        updated_fields: settings_fields,
    };

    let settings_revision = storage.add_outgoing_change(settings_change).await.unwrap();

    let pending = storage.get_pending_outgoing_changes(100).await.unwrap();
    let settings_pending = pending.iter().find(|p| p.change.id.r#type == "settings");
    assert!(settings_pending.is_some(), "Should find settings change");
    assert_eq!(
        settings_pending.unwrap().change.schema_version,
        "2.0.0",
        "Should preserve schema version"
    );

    // Test 28: Complete multiple types
    let mut complete_settings_data = HashMap::new();
    complete_settings_data.insert("theme".to_string(), "\"dark\"".to_string());

    let completed_settings = Record {
        id: RecordId::new("settings".to_string(), "global".to_string()),
        revision: settings_revision,
        schema_version: "2.0.0".to_string(),
        data: complete_settings_data,
    };

    storage
        .complete_outgoing_sync(completed_settings, settings_revision)
        .await
        .unwrap();

    let last_revision = storage.get_last_revision().await.unwrap();
    assert!(
        last_revision >= settings_revision,
        "Last revision should be at least settings revision"
    );
}

fn sync_record(data_id: &str, revision: u64) -> Record {
    Record {
        id: RecordId::new("test".to_string(), data_id.to_string()),
        revision,
        schema_version: "1.0.0".to_string(),
        data: std::collections::HashMap::from([("value".to_string(), "\"v\"".to_string())]),
    }
}

pub async fn test_sync_cursor(storage: Box<dyn Storage>) {
    storage
        .complete_outgoing_sync(sync_record("a", 1), 0)
        .await
        .unwrap();
    assert_eq!(storage.get_last_revision().await.unwrap(), 1);

    // Revision 2 belongs to another device, so the cursor waits for it.
    storage
        .complete_outgoing_sync(sync_record("b", 3), 0)
        .await
        .unwrap();
    assert_eq!(storage.get_last_revision().await.unwrap(), 1);

    storage
        .insert_incoming_records(vec![sync_record("c", 2), sync_record("b", 3)])
        .await
        .unwrap();
    assert_eq!(storage.get_last_revision().await.unwrap(), 3);

    storage
        .insert_incoming_records(vec![sync_record("a", 1)])
        .await
        .unwrap();
    assert_eq!(storage.get_last_revision().await.unwrap(), 3);
}

/// The records at `revision` as `(data_id, schema_version, data)`, by `data_id`.
async fn sync_records_at(
    storage: &dyn Storage,
    revision: u64,
) -> Vec<(String, String, HashMap<String, String>)> {
    let records = storage.get_sync_records(revision).await.unwrap();
    assert!(records.iter().all(|record| record.revision == revision));
    let mut records: Vec<_> = records
        .into_iter()
        .map(|record| (record.id.data_id, record.schema_version, record.data))
        .collect();
    records.sort_by(|a, b| a.0.cmp(&b.0));
    records
}

fn sync_record_contents(data_id: &str) -> (String, String, HashMap<String, String>) {
    let record = sync_record(data_id, 0);
    (record.id.data_id, record.schema_version, record.data)
}

pub async fn test_sync_get_records(storage: Box<dyn Storage>) {
    storage
        .update_record_from_incoming(sync_record("a", 1))
        .await
        .unwrap();
    storage
        .update_record_from_incoming(sync_record("b", 2))
        .await
        .unwrap();

    assert_eq!(
        sync_records_at(storage.as_ref(), 2).await,
        vec![sync_record_contents("b")]
    );
    assert!(storage.get_sync_records(7).await.unwrap().is_empty());
}

async fn assert_sync_state_reset(storage: &dyn Storage) {
    assert_eq!(storage.get_last_revision().await.unwrap(), 0);
    assert_eq!(
        sync_records_at(storage, 0).await,
        vec![
            sync_record_contents("applied"),
            sync_record_contents("deferred"),
            sync_record_contents("unmerged"),
        ]
    );

    let incoming = storage.get_incoming_records(10).await.unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0].new_state.id.data_id, "deferred");
    assert_eq!(incoming[0].new_state.revision, 0);
    assert_eq!(incoming[0].old_state.as_ref().unwrap().revision, 0);

    let outgoing = storage.get_pending_outgoing_changes(10).await.unwrap();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(outgoing[0].change.id.data_id, "applied");
    assert_eq!(outgoing[0].parent.as_ref().unwrap().revision, 0);
}

pub async fn test_sync_reset(storage: Box<dyn Storage>) {
    for record in [
        sync_record("applied", 1),
        sync_record("deferred", 2),
        sync_record("unmerged", 0),
    ] {
        storage.update_record_from_incoming(record).await.unwrap();
    }
    storage
        .add_outgoing_change(UnversionedRecordChange {
            id: RecordId::new("test".to_string(), "applied".to_string()),
            schema_version: "1.0.0".to_string(),
            updated_fields: HashMap::from([("value".to_string(), "\"w\"".to_string())]),
        })
        .await
        .unwrap();
    storage
        .insert_incoming_records(vec![
            sync_record("deferred", 2),
            sync_record("unmerged", 3),
            // Has no stored version, so the reset drops it.
            sync_record("unknown", 3),
        ])
        .await
        .unwrap();

    storage.reset_sync_state().await.unwrap();
    assert_sync_state_reset(storage.as_ref()).await;
    storage.reset_sync_state().await.unwrap();
    assert_sync_state_reset(storage.as_ref()).await;

    storage
        .update_record_from_incoming(sync_record("applied", 1))
        .await
        .unwrap();
    assert_eq!(storage.get_last_revision().await.unwrap(), 1);
}

#[allow(clippy::too_many_lines)]
pub async fn test_storage(storage: Box<dyn Storage>) {
    use crate::SetLnurlMetadataItem;
    use crate::models::{LnurlPayInfo, PaymentTokenMetadata};

    // Test 1: Spark invoice payment
    let spark_payment = Payment {
        id: "spark_pmt123".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: u128::from(u64::MAX).checked_add(100_000).unwrap(),
        fees: 1_000,
        timestamp: 5_000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: Some(crate::SparkInvoicePaymentDetails {
                description: Some("description".to_string()),
                invoice: "invoice_string".to_string(),
            }),
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 2: Spark HTLC payment
    let spark_htlc_payment = Payment {
        id: "spark_htlc_pmt123".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 2_000,
        timestamp: 10_000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: Some(SparkHtlcDetails {
                payment_hash: "payment_hash123".to_string(),
                preimage: Some("preimage123".to_string()),
                expiry_time: 15_000,
                status: SparkHtlcStatus::PreimageShared,
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 3: Transfer token payment with invoice
    let token_metadata = PaymentTokenMetadata {
        identifier: "token123".to_string(),
        issuer_public_key: "02abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890ab"
            .to_string(),
        name: "Test Token".to_string(),
        ticker: "TTK".to_string(),
        decimals: 8,
        max_supply: 21_000_000,
        is_freezable: false,
    };
    let token_transfer_payment = Payment {
        id: "token_transfer_pmt456".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Pending,
        amount: 50_000,
        fees: 500,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "tx_hash".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: Some(crate::SparkInvoicePaymentDetails {
                description: Some("description_2".to_string()),
                invoice: "invoice_string_2".to_string(),
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 4: Mint token payment
    let token_mint_payment = Payment {
        id: "token_mint_pmt789".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 100_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "tx_hash_mint".to_string(),
            tx_type: TokenTransactionType::Mint,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 5: Burn token payment
    let token_burn_payment = Payment {
        id: "token_burn_pmt012".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "tx_hash_burn".to_string(),
            tx_type: TokenTransactionType::Burn,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 6: Lightning payment with full details
    let pay_metadata = PaymentMetadata {
        lnurl_pay_info: Some(LnurlPayInfo {
            ln_address: Some("test@example.com".to_string()),
            comment: Some("Test comment".to_string()),
            domain: Some("example.com".to_string()),
            metadata: Some("[[\"text/plain\", \"Test metadata\"]]".to_string()),
            processed_success_action: None,
            raw_success_action: None,
        }),
        ..Default::default()
    };

    let lightning_lnurl_pay_payment = Payment {
        id: "lightning_pmt789".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 25_000,
        fees: 250,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("Test lightning payment".to_string()),
            invoice: "lnbc250n1pjqxyz9pp5abc123def456ghi789jkl012mno345pqr678stu901vwx234yz567890abcdefghijklmnopqrstuvwxyz".to_string(),
            destination_pubkey: "03123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01".to_string(),
            htlc_details: test_lightning_htlc("fedcba0987654321fedcba0987654321fedcba0987654321fedcba0987654321"),
            lnurl_pay_info: pay_metadata.lnurl_pay_info.clone(),
            lnurl_withdraw_info: pay_metadata.lnurl_withdraw_info.clone(),
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 7: Lightning payment with full details
    let withdraw_metadata = PaymentMetadata {
        lnurl_withdraw_info: Some(LnurlWithdrawInfo {
            withdraw_url: "http://example.com/withdraw".to_string(),
        }),
        ..Default::default()
    };
    let lightning_lnurl_withdraw_payment = Payment {
        id: "lightning_pmtabc".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 75_000,
        fees: 750,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("Test lightning payment".to_string()),
            invoice: "lnbc250n1pjqxyz9pp5abc123def456ghi789jkl012mno345pqr678stu901vwx234yz567890abcdefghijklmnopqrstuvwxyz".to_string(),
            destination_pubkey: "03123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef01".to_string(),
            htlc_details: test_lightning_htlc("fedcba0987654321fedcba0987654321fedcba0987654321fedcba0987654321"),
            lnurl_pay_info: withdraw_metadata.lnurl_pay_info.clone(),
            lnurl_withdraw_info: withdraw_metadata.lnurl_withdraw_info.clone(),
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 8: Lightning HODL payment with HTLC details
    let lightning_hodl_payment = Payment {
        id: "lightning_hodl_pmt456".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Pending,
        amount: 50_000,
        fees: 500,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("HODL invoice payment".to_string()),
            invoice: "lnbc500n1hodl_invoice_abc123".to_string(),
            destination_pubkey:
                "03hodlpubkey123456789abcdef0123456789abcdef0123456789abcdef01234567".to_string(),
            htlc_details: SparkHtlcDetails {
                payment_hash: "hodlhash1234567890abcdef1234567890abcdef1234567890abcdef12345678"
                    .to_string(),
                preimage: None,
                expiry_time: 30_000,
                status: SparkHtlcStatus::WaitingForPreimage,
            },
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 9: Lightning payment with minimal details
    let lightning_minimal_payment = Payment {
        id: "lightning_minimal_pmt012".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Failed,
        amount: 10_000,
        fees: 100,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: None,
            invoice: "lnbc100n1pjqxyz9pp5def456ghi789jkl012mno345pqr678stu901vwx234yz567890abcdefghijklmnopqrstuvwxyz".to_string(),
            destination_pubkey: "02987654321fedcba0987654321fedcba0987654321fedcba0987654321fedcba09".to_string(),
            htlc_details: test_lightning_htlc("abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890"),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 9: Lightning payment with LNURL receive metadata
    let lnurl_receive_payment_hash =
        "receivehash1234567890abcdef1234567890abcdef1234567890abcdef1234".to_string();
    let lnurl_receive_metadata = crate::LnurlReceiveMetadata {
        sender_comment: Some("Test sender comment".to_string()),
        nostr_zap_request: Some(r#"{"kind":9734,"content":"test zap"}"#.to_string()),
        nostr_zap_receipt: Some(r#"{"kind":9735,"content":"test receipt"}"#.to_string()),
        lightning_address: Some("alice@example.com".to_string()),
    };
    let lightning_lnurl_receive_payment = Payment {
        id: "lightning_lnurl_receive_pmt".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 100_000,
        fees: 1000,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("LNURL receive test".to_string()),
            invoice: "lnbc1000n1pjqxyz9pp5receive123def456ghi789jkl012mno345pqr678stu901vwx234yz567890abcdefghijklmnopqrstuvwxyz".to_string(),
            destination_pubkey: "03receivepubkey123456789abcdef0123456789abcdef0123456789abcdef01234".to_string(),
            htlc_details: test_lightning_htlc(&lnurl_receive_payment_hash),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: Some(lnurl_receive_metadata.clone()),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 10: Withdraw payment
    let withdraw_payment = Payment {
        id: "withdraw_pmt345".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 200_000,
        fees: 2000,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Withdraw,
        details: Some(PaymentDetails::Withdraw {
            tx_id: "1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef12".to_string(),
            vout: 1,
            destination_address: "bcrt1p_withdraw_destination".to_string(),
        }),
        conversion_details: None,
    };

    // Test 11: Deposit payment
    let deposit_payment = Payment {
        id: "deposit_pmt678".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 150_000,
        fees: 1500,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Deposit,
        details: Some(PaymentDetails::Deposit {
            tx_id: "fedcba0987654321fedcba0987654321fedcba0987654321fedcba0987654321fe".to_string(),
            vout: 2,
        }),
        conversion_details: None,
    };

    // Test 12: Payment with no details
    let no_details_payment = Payment {
        id: "no_details_pmt901".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Pending,
        amount: 75_000,
        fees: 750,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Unknown,
        details: None,
        conversion_details: None,
    };

    // Test 13: Successful conversion payment. Carries a degradation, which a
    // completed conversion can: the swap ran and the input is spent, it just
    // did not deliver what was signed for. Every other fixture leaves the field
    // unset, so this is what exercises it on the wire.
    let successful_sent_conversion_payment_metadata = PaymentMetadata {
        parent_payment_id: Some("after_conversion_pmt124".to_string()),
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool_abc".to_string(),
            conversion_id: "conversion_sent_pmt123".to_string(),
            status: crate::ConversionStatus::Completed,
            fee: Some(21),
            purpose: None,
            amount_adjustment: None,
            degradation: Some(crate::SwapDegradation::BelowMinimum),
        }),
        ..Default::default()
    };
    let successful_sent_conversion_payment = Payment {
        id: "conversion_sent_pmt123".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: successful_sent_conversion_payment_metadata
                .conversion_info
                .clone(),
        }),
        conversion_details: None,
    };
    let successful_received_conversion_payment_metadata = PaymentMetadata {
        parent_payment_id: Some("after_conversion_pmt124".to_string()),
        ..Default::default()
    };
    let successful_received_conversion_payment = Payment {
        id: "conversion_received_pmt123".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 10_000_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "conversion_received_pmt123_tx_hash".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    let after_conversion_payment = Payment {
        id: "after_conversion_pmt124".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "after_conversion_pmt124_tx_hash".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Test 14: Failed conversion payment with refund info
    let failed_with_refund_conversion_payment_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool_xyz".to_string(),
            conversion_id: "conversion_pmt789".to_string(),
            status: crate::ConversionStatus::Refunded,
            fee: None,
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }),
        ..Default::default()
    };
    let failed_with_refund_conversion_payment = Payment {
        id: "conversion_pmt789".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: failed_with_refund_conversion_payment_metadata
                .conversion_info
                .clone(),
        }),
        conversion_details: None,
    };

    // Test 15: Failed conversion payment with no refund info
    let failed_no_refund_conversion_payment_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool_xyz".to_string(),
            conversion_id: "conversion_pmt000".to_string(),
            status: crate::ConversionStatus::RefundNeeded,
            fee: None,
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }),
        ..Default::default()
    };
    let failed_no_refund_conversion_payment = Payment {
        id: "conversion_pmt000".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 0,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: failed_no_refund_conversion_payment_metadata
                .conversion_info
                .clone(),
        }),
        conversion_details: None,
    };

    let test_payments = vec![
        spark_payment.clone(),
        spark_htlc_payment.clone(),
        token_transfer_payment.clone(),
        token_mint_payment.clone(),
        token_burn_payment.clone(),
        lightning_lnurl_pay_payment.clone(),
        lightning_lnurl_withdraw_payment.clone(),
        lightning_hodl_payment.clone(),
        lightning_minimal_payment.clone(),
        lightning_lnurl_receive_payment.clone(),
        withdraw_payment.clone(),
        deposit_payment.clone(),
        no_details_payment.clone(),
        successful_sent_conversion_payment.clone(),
        successful_received_conversion_payment.clone(),
        after_conversion_payment.clone(),
        failed_with_refund_conversion_payment.clone(),
        failed_no_refund_conversion_payment.clone(),
    ];
    // Note: Storage layer returns related_payments as empty Vec.
    // The SDK layer is responsible for populating related_payments by calling
    // get_payments_by_parent_ids() and joining the results.
    // This test only verifies the Storage layer behavior.
    let test_related_payment_count = HashMap::from([(after_conversion_payment.id.clone(), 2)]);

    // Insert all payments
    for payment in &test_payments {
        storage.apply_payment_update(payment.clone()).await.unwrap();
    }
    storage
        .insert_payment_metadata(lightning_lnurl_pay_payment.id.clone(), pay_metadata)
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            lightning_lnurl_withdraw_payment.id.clone(),
            withdraw_metadata,
        )
        .await
        .unwrap();
    storage
        .set_lnurl_metadata(vec![SetLnurlMetadataItem {
            nostr_zap_receipt: lnurl_receive_metadata.nostr_zap_receipt.clone(),
            nostr_zap_request: lnurl_receive_metadata.nostr_zap_request.clone(),
            payment_hash: lnurl_receive_payment_hash.clone(),
            sender_comment: lnurl_receive_metadata.sender_comment.clone(),
            lightning_address: lnurl_receive_metadata.lightning_address.clone(),
        }])
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            successful_sent_conversion_payment.id.clone(),
            successful_sent_conversion_payment_metadata,
        )
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            successful_received_conversion_payment.id.clone(),
            successful_received_conversion_payment_metadata,
        )
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            failed_with_refund_conversion_payment.id.clone(),
            failed_with_refund_conversion_payment_metadata,
        )
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            failed_no_refund_conversion_payment.id.clone(),
            failed_no_refund_conversion_payment_metadata,
        )
        .await
        .unwrap();
    // List all payments (excludes child payments with parent_payment_id set)
    let payments = storage
        .list_payments(StorageListPaymentsRequest {
            offset: Some(0),
            limit: Some(20),
            ..Default::default()
        })
        .await
        .unwrap();
    // 18 total payments minus 2 child payments
    // (successful_sent_conversion_payment and successful_received_conversion_payment has parent_payment_id)
    assert_eq!(payments.len(), 16);

    // Test each payment type individually
    for (i, expected_payment) in test_payments.iter().enumerate() {
        let retrieved_payment = storage
            .get_payment_by_id(expected_payment.id.clone())
            .await
            .unwrap();

        // Basic fields
        assert_eq!(retrieved_payment.id, expected_payment.id);
        assert_eq!(
            retrieved_payment.payment_type,
            expected_payment.payment_type
        );
        assert_eq!(retrieved_payment.status, expected_payment.status);
        assert_eq!(retrieved_payment.amount, expected_payment.amount);
        assert_eq!(retrieved_payment.fees, expected_payment.fees);
        assert_eq!(retrieved_payment.method, expected_payment.method);

        // Storage layer always returns empty related_payments.
        // The SDK layer populates this field via get_payments_by_parent_ids().
        assert!(
            retrieved_payment.conversion_details.is_none(),
            "Storage layer should return an unset conversion_details for payment {}",
            expected_payment.id
        );

        // Test related payments retrieval
        let related_payment_count = storage
            .get_payments_by_parent_ids(vec![expected_payment.id.clone()])
            .await
            .unwrap()
            .get(&expected_payment.id)
            .map_or(0, Vec::len);
        let expected_related_count = test_related_payment_count
            .get(&expected_payment.id)
            .copied()
            .unwrap_or(0);
        assert_eq!(
            related_payment_count, expected_related_count,
            "Related payments count mismatch for payment {}",
            expected_payment.id
        );

        // Test payment details persistence
        match (&retrieved_payment.details, &expected_payment.details) {
            (None, None) => {}
            (
                Some(PaymentDetails::Spark {
                    invoice_details: r_invoice,
                    htlc_details: r_htlc,
                    conversion_info: r_conversion_info,
                }),
                Some(PaymentDetails::Spark {
                    invoice_details: e_invoice,
                    htlc_details: e_htlc,
                    conversion_info: e_conversion_info,
                }),
            ) => {
                assert_eq!(r_invoice, e_invoice);
                assert_eq!(r_htlc, e_htlc);
                assert_eq!(r_conversion_info, e_conversion_info);
            }
            (
                Some(PaymentDetails::Token {
                    metadata: r_metadata,
                    tx_hash: r_tx_hash,
                    tx_type: r_tx_type,
                    invoice_details: r_invoice,
                    conversion_info: r_conversion_info,
                }),
                Some(PaymentDetails::Token {
                    metadata: e_metadata,
                    tx_hash: e_tx_hash,
                    tx_type: e_tx_type,
                    invoice_details: e_invoice,
                    conversion_info: e_conversion_info,
                }),
            ) => {
                assert_eq!(r_metadata.identifier, e_metadata.identifier);
                assert_eq!(r_metadata.issuer_public_key, e_metadata.issuer_public_key);
                assert_eq!(r_metadata.name, e_metadata.name);
                assert_eq!(r_metadata.ticker, e_metadata.ticker);
                assert_eq!(r_metadata.decimals, e_metadata.decimals);
                assert_eq!(r_metadata.max_supply, e_metadata.max_supply);
                assert_eq!(r_metadata.is_freezable, e_metadata.is_freezable);
                assert_eq!(r_tx_hash, e_tx_hash);
                assert_eq!(r_tx_type, e_tx_type);
                assert_eq!(r_invoice, e_invoice);
                assert_eq!(r_conversion_info, e_conversion_info);
            }
            (
                Some(PaymentDetails::Lightning {
                    description: r_description,
                    invoice: r_invoice,
                    destination_pubkey: r_dest_pubkey,
                    htlc_details: r_htlc,
                    lnurl_pay_info: r_pay_lnurl,
                    lnurl_withdraw_info: r_withdraw_lnurl,
                    lnurl_receive_metadata: r_receive_metadata,
                    conversion_info: r_conversion_info,
                }),
                Some(PaymentDetails::Lightning {
                    description: e_description,
                    invoice: e_invoice,
                    destination_pubkey: e_dest_pubkey,
                    htlc_details: e_htlc,
                    lnurl_pay_info: e_pay_lnurl,
                    lnurl_withdraw_info: e_withdraw_lnurl,
                    lnurl_receive_metadata: e_receive_metadata,
                    conversion_info: e_conversion_info,
                }),
            ) => {
                assert_eq!(r_description, e_description);
                assert_eq!(r_invoice, e_invoice);
                assert_eq!(r_dest_pubkey, e_dest_pubkey);
                assert_eq!(r_htlc, e_htlc);
                assert_eq!(r_conversion_info, e_conversion_info);

                // Test LNURL pay info if present
                match (r_pay_lnurl, e_pay_lnurl) {
                    (Some(r_info), Some(e_info)) => {
                        assert_eq!(r_info.ln_address, e_info.ln_address);
                        assert_eq!(r_info.comment, e_info.comment);
                        assert_eq!(r_info.domain, e_info.domain);
                        assert_eq!(r_info.metadata, e_info.metadata);
                    }
                    (None, None) => {}
                    _ => panic!(
                        "LNURL pay info mismatch for payment {}",
                        expected_payment.id
                    ),
                }

                // Test LNURL withdraw info if present
                match (r_withdraw_lnurl, e_withdraw_lnurl) {
                    (Some(r_info), Some(e_info)) => {
                        assert_eq!(r_info.withdraw_url, e_info.withdraw_url);
                    }
                    (None, None) => {}
                    _ => panic!(
                        "LNURL withdraw info mismatch for payment {}",
                        expected_payment.id
                    ),
                }

                // Test LNURL receive metadata if present
                match (r_receive_metadata, e_receive_metadata) {
                    (Some(r_info), Some(e_info)) => {
                        assert_eq!(r_info.nostr_zap_request, e_info.nostr_zap_request);
                        assert_eq!(r_info.sender_comment, e_info.sender_comment);
                        assert_eq!(r_info.lightning_address, e_info.lightning_address);
                    }
                    (None, None) => {}
                    _ => panic!(
                        "LNURL receive metadata mismatch for payment {}",
                        expected_payment.id
                    ),
                }
            }
            (
                Some(PaymentDetails::Withdraw {
                    tx_id: r_tx_id,
                    vout: r_vout,
                    destination_address: r_destination_address,
                }),
                Some(PaymentDetails::Withdraw {
                    tx_id: e_tx_id,
                    vout: e_vout,
                    destination_address: e_destination_address,
                }),
            ) => {
                assert_eq!(r_tx_id, e_tx_id);
                assert_eq!(r_vout, e_vout);
                assert_eq!(r_destination_address, e_destination_address);
            }
            (
                Some(PaymentDetails::Deposit {
                    tx_id: r_tx_id,
                    vout: r_vout,
                }),
                Some(PaymentDetails::Deposit {
                    tx_id: e_tx_id,
                    vout: e_vout,
                }),
            ) => {
                assert_eq!(r_tx_id, e_tx_id);
                assert_eq!(r_vout, e_vout);
            }
            _ => panic!(
                "Payment details mismatch for payment {} (index {})",
                expected_payment.id, i
            ),
        }
    }

    // Test filtering by payment type
    let send_payments = payments
        .iter()
        .filter(|p| p.payment_type == PaymentType::Send)
        .count();
    let receive_payments = payments
        .iter()
        .filter(|p| p.payment_type == PaymentType::Receive)
        .count();
    // Send: 9 - 1 child (successful_sent_conversion_payment) = 8
    // Receive: 9 - 1 child (successful_received_conversion_payment) = 8
    assert_eq!(send_payments, 8); // spark, token_burn, lightning_lnurl_pay, withdraw, no_details, after_conversion, failed_with_refund, failed_no_refund
    assert_eq!(receive_payments, 8); // spark_htlc, token_transfer, token_mint, lightning_lnurl_withdraw, lightning_hodl, lightning_minimal, lightning_lnurl_receive, deposit

    // Test filtering by status
    let completed_payments = payments
        .iter()
        .filter(|p| p.status == PaymentStatus::Completed)
        .count();
    let pending_payments = payments
        .iter()
        .filter(|p| p.status == PaymentStatus::Pending)
        .count();
    let failed_payments = payments
        .iter()
        .filter(|p| p.status == PaymentStatus::Failed)
        .count();
    // 14 completed payments minus 2 child payments = 12
    // (successful_sent_conversion_payment and successful_received_conversion_payment both have parent_payment_id)
    assert_eq!(completed_payments, 12); // spark, spark_htlc, token_mint, token_burn, lightning_lnurl_pay, lightning_lnurl_withdraw, lightning_lnurl_receive, withdraw, deposit, after_conversion, failed_with_refund, failed_no_refund
    assert_eq!(pending_payments, 3); // token, lightning_hodl, no_details
    assert_eq!(failed_payments, 1); // lightning_minimal

    // Test filtering by method
    let lightning_count = payments
        .iter()
        .filter(|p| p.method == PaymentMethod::Lightning)
        .count();
    assert_eq!(lightning_count, 5); // lightning_lnurl_pay, lightning_lnurl_withdraw, lightning_hodl, lightning_minimal, lightning_lnurl_receive

    // Test 9: Lightning payment with lnurl receive metadata (zap request and sender comment)
    let lightning_zap_payment = Payment {
        id: "lightning_zap_pmt".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 100_000,
        fees: 1000,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("Zap payment".to_string()),
            invoice: "lnbc1000n1pjqxyz9pp5zap123def456ghi789jkl012mno345pqr678stu901vwx234yz567890abcdefghijklmnopqrstuvwxyz".to_string(),
            destination_pubkey: "03zappubkey123456789abcdef0123456789abcdef0123456789abcdef0123456701".to_string(),
            htlc_details: test_lightning_htlc("zaphash1234567890abcdef1234567890abcdef1234567890abcdef12345678"),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage
        .apply_payment_update(lightning_zap_payment.clone())
        .await
        .unwrap();

    // Add lnurl receive metadata for the zap payment
    storage
        .set_lnurl_metadata(vec![SetLnurlMetadataItem {
            payment_hash: "zaphash1234567890abcdef1234567890abcdef1234567890abcdef12345678"
                .to_string(),
            sender_comment: Some("Great content!".to_string()),
            nostr_zap_request: Some(
                r#"{"kind":9734,"content":"zap request","tags":[]}"#.to_string(),
            ),
            nostr_zap_receipt: Some(
                r#"{"kind":9735,"content":"zap receipt","tags":[]}"#.to_string(),
            ),
            lightning_address: Some("alice@example.com".to_string()),
        }])
        .await
        .unwrap();

    // Retrieve the payment and verify lnurl receive metadata is present
    let retrieved_zap_payment = storage
        .get_payment_by_id(lightning_zap_payment.id.clone())
        .await
        .unwrap();

    match retrieved_zap_payment.details {
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: Some(metadata),
            ..
        }) => {
            assert_eq!(
                metadata.sender_comment,
                Some("Great content!".to_string()),
                "Sender comment should match"
            );
            assert_eq!(
                metadata.nostr_zap_request,
                Some(r#"{"kind":9734,"content":"zap request","tags":[]}"#.to_string()),
                "Nostr zap request should match"
            );
            assert_eq!(
                metadata.nostr_zap_receipt,
                Some(r#"{"kind":9735,"content":"zap receipt","tags":[]}"#.to_string()),
                "Nostr zap receipt should match"
            );
            assert_eq!(
                metadata.lightning_address,
                Some("alice@example.com".to_string()),
                "Lightning address should match"
            );
        }
        _ => panic!("Expected Lightning payment with lnurl receive metadata"),
    }

    // Test 10: Add multiple lnurl receive metadata items at once
    let lightning_zap_payment2 = Payment {
        id: "lightning_zap_pmt2".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 50_000,
        fees: 500,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("Another zap".to_string()),
            invoice: "lnbc500n1pjqxyz9pp5zap2".to_string(),
            destination_pubkey: "03zappubkey2".to_string(),
            htlc_details: test_lightning_htlc("zaphash2"),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let lightning_zap_payment3 = Payment {
        id: "lightning_zap_pmt3".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 25_000,
        fees: 250,
        timestamp: Utc::now().timestamp().try_into().unwrap(),
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("Third zap".to_string()),
            invoice: "lnbc250n1pjqxyz9pp5zap3".to_string(),
            destination_pubkey: "03zappubkey3".to_string(),
            htlc_details: test_lightning_htlc("zaphash3"),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage
        .apply_payment_update(lightning_zap_payment2.clone())
        .await
        .unwrap();
    storage
        .apply_payment_update(lightning_zap_payment3.clone())
        .await
        .unwrap();

    // Add multiple metadata items at once
    storage
        .set_lnurl_metadata(vec![
            SetLnurlMetadataItem {
                payment_hash: "zaphash2".to_string(),
                sender_comment: Some("Nice work!".to_string()),
                nostr_zap_request: None,
                nostr_zap_receipt: None,
                lightning_address: Some("bob@example.com".to_string()),
            },
            SetLnurlMetadataItem {
                payment_hash: "zaphash3".to_string(),
                sender_comment: None,
                nostr_zap_request: Some(r#"{"kind":9734,"content":"zap3"}"#.to_string()),
                nostr_zap_receipt: None,
                lightning_address: None,
            },
        ])
        .await
        .unwrap();

    // Verify both payments have their respective metadata
    let retrieved_zap2 = storage
        .get_payment_by_id(lightning_zap_payment2.id.clone())
        .await
        .unwrap();

    match retrieved_zap2.details {
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: Some(metadata),
            ..
        }) => {
            assert_eq!(
                metadata.sender_comment,
                Some("Nice work!".to_string()),
                "Second payment should have sender comment"
            );
            assert_eq!(
                metadata.nostr_zap_request, None,
                "Second payment should not have zap request"
            );
            assert_eq!(
                metadata.lightning_address,
                Some("bob@example.com".to_string()),
                "Second payment should have Lightning address"
            );
        }
        _ => panic!("Expected Lightning payment with lnurl receive metadata"),
    }

    let retrieved_zap3 = storage
        .get_payment_by_id(lightning_zap_payment3.id.clone())
        .await
        .unwrap();

    match retrieved_zap3.details {
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: Some(metadata),
            ..
        }) => {
            assert_eq!(
                metadata.sender_comment, None,
                "Third payment should not have sender comment"
            );
            assert_eq!(
                metadata.nostr_zap_request,
                Some(r#"{"kind":9734,"content":"zap3"}"#.to_string()),
                "Third payment should have zap request"
            );
            assert_eq!(
                metadata.lightning_address, None,
                "Third payment should not have Lightning address"
            );
        }
        _ => panic!("Expected Lightning payment with lnurl receive metadata"),
    }

    storage
        .set_lnurl_metadata(vec![SetLnurlMetadataItem {
            payment_hash: "zaphash3".to_string(),
            sender_comment: None,
            nostr_zap_request: Some(r#"{"kind":9734,"content":"zap3"}"#.to_string()),
            nostr_zap_receipt: None,
            lightning_address: Some("carol@example.com".to_string()),
        }])
        .await
        .unwrap();

    let updated_zap3 = storage
        .get_payment_by_id(lightning_zap_payment3.id.clone())
        .await
        .unwrap();

    match updated_zap3.details {
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: Some(metadata),
            ..
        }) => {
            assert_eq!(
                metadata.lightning_address,
                Some("carol@example.com".to_string()),
                "Setting metadata again should replace the Lightning address"
            );
        }
        _ => panic!("Expected Lightning payment with lnurl receive metadata"),
    }

    // Test 11: Lightning payment without lnurl receive metadata should return None
    let retrieved_minimal = storage
        .get_payment_by_id(lightning_minimal_payment.id.clone())
        .await
        .unwrap();

    match retrieved_minimal.details {
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata,
            ..
        }) => {
            assert!(
                lnurl_receive_metadata.is_none(),
                "Payment without metadata should have None"
            );
        }
        _ => panic!("Expected Lightning payment"),
    }
}

#[allow(clippy::too_many_lines)]
pub async fn test_watched_deposit_addresses(storage: Box<dyn Storage>) {
    assert!(
        storage
            .list_watched_deposit_addresses()
            .await
            .unwrap()
            .is_empty()
    );

    // Watch inserts.
    storage
        .update_watched_deposit_address(
            "addr_a".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 100 },
        )
        .await
        .unwrap();
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].address, "addr_a");
    assert_eq!(watched[0].issued_at, 100);
    assert!(!watched[0].seen);

    // Seen sets the flag.
    storage
        .update_watched_deposit_address("addr_a".to_string(), UpdateWatchedAddressPayload::Seen)
        .await
        .unwrap();
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(watched.len(), 1);
    assert!(watched[0].seen);

    // Re-watching restarts the window and clears the flag.
    storage
        .update_watched_deposit_address(
            "addr_a".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 300 },
        )
        .await
        .unwrap();
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].issued_at, 300);
    assert!(!watched[0].seen);

    // Listing is newest first.
    storage
        .update_watched_deposit_address(
            "addr_b".to_string(),
            UpdateWatchedAddressPayload::Watch { issued_at: 400 },
        )
        .await
        .unwrap();
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(watched.len(), 2);
    assert_eq!(watched[0].address, "addr_b");
    assert_eq!(watched[1].address, "addr_a");

    // Seen on an address that is not watched is a no-op, not an error: the
    // watch may have been retired between the read and the write.
    storage
        .update_watched_deposit_address(
            "addr_missing".to_string(),
            UpdateWatchedAddressPayload::Seen,
        )
        .await
        .unwrap();
    assert_eq!(
        storage
            .list_watched_deposit_addresses()
            .await
            .unwrap()
            .len(),
        2
    );

    // A stale issued_at means the address was handed out again since the caller
    // read it, so the retirement it decided no longer applies.
    storage
        .update_watched_deposit_address(
            "addr_a".to_string(),
            UpdateWatchedAddressPayload::Unwatch { issued_at: 100 },
        )
        .await
        .unwrap();
    assert_eq!(
        storage
            .list_watched_deposit_addresses()
            .await
            .unwrap()
            .len(),
        2,
        "a stale unwatch must not retire a re-issued address"
    );

    // Unwatch removes only its own row.
    storage
        .update_watched_deposit_address(
            "addr_a".to_string(),
            UpdateWatchedAddressPayload::Unwatch { issued_at: 300 },
        )
        .await
        .unwrap();
    let watched = storage.list_watched_deposit_addresses().await.unwrap();
    assert_eq!(watched.len(), 1);
    assert_eq!(watched[0].address, "addr_b");

    storage
        .update_watched_deposit_address(
            "addr_b".to_string(),
            UpdateWatchedAddressPayload::Unwatch { issued_at: 400 },
        )
        .await
        .unwrap();
    assert!(
        storage
            .list_watched_deposit_addresses()
            .await
            .unwrap()
            .is_empty()
    );
}

pub async fn test_unclaimed_deposits_crud(storage: Box<dyn Storage>) {
    // Initially, list should be empty
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 0);

    // Add first deposit (pending)
    storage
        .add_deposit("tx123".to_string(), 0, 50000, false)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].txid, "tx123");
    assert_eq!(deposits[0].vout, 0);
    assert_eq!(deposits[0].amount_sats, 50000);
    assert!(!deposits[0].is_mature);
    assert!(deposits[0].claim_error.is_none());

    // Upsert: mark as confirmed
    storage
        .add_deposit("tx123".to_string(), 0, 50000, true)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert!(deposits[0].is_mature);

    // Add second deposit (confirmed)
    storage
        .add_deposit("tx456".to_string(), 1, 75000, true)
        .await
        .unwrap();
    storage
        .update_deposit(
            "tx456".to_string(),
            1,
            UpdateDepositPayload::ClaimError {
                error: DepositClaimError::Generic {
                    message: "Test error".to_string(),
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 2);

    // Find deposit2 in the list
    let deposit2_found = deposits.iter().find(|d| d.txid == "tx456").unwrap();
    assert_eq!(deposit2_found.vout, 1);
    assert_eq!(deposit2_found.amount_sats, 75000);
    assert!(deposit2_found.is_mature);
    assert!(deposit2_found.claim_error.is_some());

    // Remove first deposit
    storage
        .delete_deposit("tx123".to_string(), 0)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].txid, "tx456");

    // Remove second deposit
    storage
        .delete_deposit("tx456".to_string(), 1)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 0);
}

/// A refund state change comes from the sync path, which must not disturb the
/// refund itself or the last claim error the way a fresh refund does.
async fn assert_refund_state_keeps_claim_error(storage: &dyn Storage) {
    // The sync path moves the state on its own, so record a claim error first
    // and check the narrow update leaves it, and the refund, untouched.
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::ClaimError {
                error: DepositClaimError::Generic {
                    message: "claim failed before the refund".to_string(),
                },
            },
        )
        .await
        .unwrap();
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::Refund {
                refund_txid: "refund_tx_id_456".to_string(),
                refund_tx: "0200000001abcd1234...".to_string(),
                state: RefundState::Broadcast,
            },
        )
        .await
        .unwrap();
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::ClaimError {
                error: DepositClaimError::Generic {
                    message: "kept across a state change".to_string(),
                },
            },
        )
        .await
        .unwrap();
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::RefundBroadcastState {
                refund_txid: "refund_tx_id_456".to_string(),
                state: RefundState::BroadcastPending {
                    last_error: Some("evicted".to_string()),
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(
        deposits[0].refund_state,
        Some(RefundState::BroadcastPending {
            last_error: Some("evicted".to_string())
        })
    );
    assert!(
        deposits[0].claim_error.is_some(),
        "a refund state change must not clear the claim error"
    );

    // The sync path decides a state from a deposit it read earlier, so a state
    // meant for a refund that has since been replaced must not land on the new one.
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::RefundBroadcastState {
                refund_txid: "a_refund_that_was_replaced".to_string(),
                state: RefundState::Broadcast,
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(
        deposits[0].refund_state,
        Some(RefundState::BroadcastPending {
            last_error: Some("evicted".to_string())
        }),
        "a state decided for a superseded refund must not apply"
    );

    // Leave the refund back in its recorded state for the caller.
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::Refund {
                refund_txid: "refund_tx_id_456".to_string(),
                refund_tx: "0200000001abcd1234...".to_string(),
                state: RefundState::Broadcast,
            },
        )
        .await
        .unwrap();
}

/// A claim failure is a diagnostic. The refund is what the wallet rebroadcasts to
/// get out of the deposit. Recording the first must never destroy the second.
async fn assert_claim_error_keeps_refund(storage: &dyn Storage) {
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::ClaimError {
                error: DepositClaimError::Generic {
                    message: "Test error".to_string(),
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert!(deposits[0].claim_error.is_some());
    assert_eq!(
        deposits[0].refund_tx,
        Some("0200000001abcd1234...".to_string())
    );
    assert_eq!(
        deposits[0].refund_tx_id,
        Some("refund_tx_id_456".to_string())
    );
    assert_eq!(deposits[0].refund_state, Some(RefundState::Broadcast));
}

pub async fn test_deposit_refunds(storage: Box<dyn Storage>) {
    // Add the initial deposit
    storage
        .add_deposit("test_tx_123".to_string(), 0, 100_000, true)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].txid, "test_tx_123");
    assert_eq!(deposits[0].vout, 0);
    assert_eq!(deposits[0].amount_sats, 100_000);
    assert!(deposits[0].claim_error.is_none());

    // A deposit with no refund has no refund state.
    assert_eq!(deposits[0].refund_state, None);

    // Update the deposit refund information
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::Refund {
                refund_txid: "refund_tx_id_456".to_string(),
                refund_tx: "0200000001abcd1234...".to_string(),
                state: RefundState::BroadcastPending { last_error: None },
            },
        )
        .await
        .unwrap();

    // Verify that the deposit information remains unchanged
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].txid, "test_tx_123");
    assert_eq!(deposits[0].vout, 0);
    assert_eq!(deposits[0].amount_sats, 100_000);
    assert!(deposits[0].claim_error.is_none());
    assert_eq!(
        deposits[0].refund_tx_id,
        Some("refund_tx_id_456".to_string())
    );
    assert_eq!(
        deposits[0].refund_tx,
        Some("0200000001abcd1234...".to_string())
    );
    assert_eq!(
        deposits[0].refund_state,
        Some(RefundState::BroadcastPending { last_error: None })
    );

    // A failed broadcast records its reason on the state.
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::Refund {
                refund_txid: "refund_tx_id_456".to_string(),
                refund_tx: "0200000001abcd1234...".to_string(),
                state: RefundState::BroadcastPending {
                    last_error: Some("min relay fee not met".to_string()),
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(
        deposits[0].refund_state,
        Some(RefundState::BroadcastPending {
            last_error: Some("min relay fee not met".to_string())
        })
    );

    // A successful broadcast overwrites the state, dropping the stale reason.
    storage
        .update_deposit(
            "test_tx_123".to_string(),
            0,
            UpdateDepositPayload::Refund {
                refund_txid: "refund_tx_id_456".to_string(),
                refund_tx: "0200000001abcd1234...".to_string(),
                state: RefundState::Broadcast,
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits[0].refund_state, Some(RefundState::Broadcast));

    assert_refund_state_keeps_claim_error(storage.as_ref()).await;

    assert_claim_error_keeps_refund(storage.as_ref()).await;
}

#[allow(clippy::too_many_lines)]
pub async fn test_instant_claim_status(storage: Box<dyn Storage>) {
    // A freshly-added deposit has no instant-claim status.
    storage
        .add_deposit("tx_instant".to_string(), 0, 100_000, false)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].instant_claim_status, None);

    // A decline no ceiling would fix persists with no ceiling recorded.
    storage
        .update_deposit(
            "tx_instant".to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Declined {
                    max_fee_sats: None,
                    confirmations: 0,
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(
        deposits[0].instant_claim_status,
        Some(InstantClaimStatus::Declined {
            max_fee_sats: None,
            confirmations: 0,
        })
    );

    // A fee decline round-trips the ceiling that declined it, overwriting the
    // previous status.
    storage
        .update_deposit(
            "tx_instant".to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Declined {
                    max_fee_sats: Some(1_000),
                    confirmations: 2,
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(
        deposits[0].instant_claim_status,
        Some(InstantClaimStatus::Declined {
            max_fee_sats: Some(1_000),
            confirmations: 2
        })
    );

    // A submitted status persists together with its claim id, overwriting the
    // previous status.
    storage
        .update_deposit(
            "tx_instant".to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Submitted {
                    claim_id: "claim-123".to_string(),
                },
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(
        deposits[0].instant_claim_status,
        Some(InstantClaimStatus::Submitted {
            claim_id: "claim-123".to_string()
        })
    );

    // Settling replaces the in-flight status. The record outlives the credit, so
    // this is what keeps the deposit from being claimed again while the provider
    // still reports the UTXO.
    storage
        .update_deposit(
            "tx_instant".to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Claimed,
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(
        deposits[0].instant_claim_status,
        Some(InstantClaimStatus::Claimed)
    );

    storage
        .update_deposit(
            "tx_instant".to_string(),
            0,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Submitted {
                    claim_id: "claim-123".to_string(),
                },
            },
        )
        .await
        .unwrap();

    // Re-observing the UTXO (the syncer upserts is_mature/amount) must preserve
    // the status, otherwise a still-in-flight deposit could be re-claimed.
    storage
        .add_deposit("tx_instant".to_string(), 0, 100_000, true)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert!(deposits[0].is_mature);
    assert_eq!(
        deposits[0].instant_claim_status,
        Some(InstantClaimStatus::Submitted {
            claim_id: "claim-123".to_string()
        }),
        "instant_claim_status must survive an add_deposit upsert"
    );

    storage
        .delete_deposit("tx_instant".to_string(), 0)
        .await
        .unwrap();
}

#[allow(clippy::too_many_lines)]
pub async fn test_deposit_max_claim_fee(storage: Box<dyn Storage>) {
    // A freshly-added deposit has no ceiling of its own, so the configured one
    // applies.
    storage
        .add_deposit("tx_max_fee".to_string(), 0, 100_000, false)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits.len(), 1);
    assert_eq!(deposits[0].max_claim_fee, None);

    // Every variant round-trips: each encodes differently, so one standing in for
    // the others would leave two encodings unexercised.
    for max_fee in [
        MaxFee {
            onchain: MaxOnchainFee::Fixed { amount: 25_000 },
            proportional_ppm: None,
            fixed_sats: None,
        },
        MaxFee {
            onchain: MaxOnchainFee::Fixed { amount: 25_000 },
            proportional_ppm: Some(500),
            fixed_sats: None,
        },
        MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 12 },
            proportional_ppm: None,
            fixed_sats: None,
        },
        MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 12 },
            proportional_ppm: Some(750),
            fixed_sats: None,
        },
        MaxFee {
            onchain: MaxOnchainFee::NetworkRecommended {
                leeway_sat_per_vbyte: 3,
            },
            proportional_ppm: Some(1_000),
            fixed_sats: None,
        },
        MaxFee {
            onchain: MaxOnchainFee::Fixed { amount: 25_000 },
            proportional_ppm: None,
            fixed_sats: Some(500),
        },
        MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 1 },
            proportional_ppm: None,
            fixed_sats: Some(500),
        },
        MaxFee {
            onchain: MaxOnchainFee::NetworkRecommended {
                leeway_sat_per_vbyte: 3,
            },
            proportional_ppm: Some(1_000),
            fixed_sats: Some(500),
        },
    ] {
        storage
            .update_deposit(
                "tx_max_fee".to_string(),
                0,
                UpdateDepositPayload::MaxClaimFee {
                    max_fee: Some(max_fee.clone()),
                },
            )
            .await
            .unwrap();
        let deposits = storage.list_deposits().await.unwrap();
        assert_eq!(deposits.len(), 1);
        assert_eq!(
            deposits[0].max_claim_fee,
            Some(max_fee),
            "each write replaces the last rather than merging with it"
        );
    }

    // Clearing returns the deposit to the configured ceiling.
    storage
        .update_deposit(
            "tx_max_fee".to_string(),
            0,
            UpdateDepositPayload::MaxClaimFee { max_fee: None },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits[0].max_claim_fee, None);

    let ceiling = MaxFee {
        onchain: MaxOnchainFee::Fixed { amount: 7_000 },
        proportional_ppm: None,
        fixed_sats: None,
    };
    storage
        .update_deposit(
            "tx_max_fee".to_string(),
            0,
            UpdateDepositPayload::MaxClaimFee {
                max_fee: Some(ceiling.clone()),
            },
        )
        .await
        .unwrap();

    // Re-observing the UTXO (the syncer upserts is_mature/amount) must preserve
    // the ceiling, otherwise a deposit would silently fall back to the configured
    // one on the next sync.
    storage
        .add_deposit("tx_max_fee".to_string(), 0, 100_000, true)
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert!(deposits[0].is_mature);
    assert_eq!(
        deposits[0].max_claim_fee,
        Some(ceiling.clone()),
        "max_claim_fee must survive an add_deposit upsert"
    );

    assert_max_claim_fee_coexists(storage.as_ref(), &ceiling).await;

    storage
        .delete_deposit("tx_max_fee".to_string(), 0)
        .await
        .unwrap();
}

/// The ceiling shares a row with the claim status, the last claim error and the
/// refund. Each is written by a different path, so a narrow update in any one of
/// them must leave the others standing.
async fn assert_max_claim_fee_coexists(storage: &dyn Storage, ceiling: &MaxFee) {
    let status = InstantClaimStatus::Declined {
        max_fee_sats: Some(7_000),
        confirmations: 1,
    };
    let claim_error = DepositClaimError::Generic {
        message: "claim failed under the deposit's own ceiling".to_string(),
    };
    for payload in [
        UpdateDepositPayload::InstantClaim {
            status: status.clone(),
        },
        UpdateDepositPayload::ClaimError {
            error: claim_error.clone(),
        },
        UpdateDepositPayload::Refund {
            refund_txid: "refund_tx_max_fee".to_string(),
            refund_tx: "0200000000".to_string(),
            state: RefundState::BroadcastPending { last_error: None },
        },
    ] {
        storage
            .update_deposit("tx_max_fee".to_string(), 0, payload)
            .await
            .unwrap();
        let deposits = storage.list_deposits().await.unwrap();
        assert_eq!(
            deposits[0].max_claim_fee.as_ref(),
            Some(ceiling),
            "a write to another field must leave the ceiling standing"
        );
    }

    // And the reverse: setting the ceiling must not disturb what the claim and
    // refund paths recorded. The refund write clears claim_error by design, so
    // the error is re-recorded before the check.
    storage
        .update_deposit(
            "tx_max_fee".to_string(),
            0,
            UpdateDepositPayload::ClaimError {
                error: claim_error.clone(),
            },
        )
        .await
        .unwrap();
    storage
        .update_deposit(
            "tx_max_fee".to_string(),
            0,
            UpdateDepositPayload::MaxClaimFee {
                max_fee: Some(ceiling.clone()),
            },
        )
        .await
        .unwrap();
    let deposits = storage.list_deposits().await.unwrap();
    assert_eq!(deposits[0].instant_claim_status, Some(status));
    assert_eq!(deposits[0].claim_error, Some(claim_error));
    assert_eq!(
        deposits[0].refund_tx_id,
        Some("refund_tx_max_fee".to_string())
    );
    assert_eq!(
        deposits[0].refund_state,
        Some(RefundState::BroadcastPending { last_error: None })
    );
}

pub async fn test_payment_type_filtering(storage: Box<dyn Storage>) {
    // Create test payments with different types
    let send_payment = Payment {
        id: "send_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc1".to_string(),
            destination_pubkey: "pubkey1".to_string(),
            htlc_details: test_lightning_htlc("hash1"),
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let receive_payment = Payment {
        id: "receive_1".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc2".to_string(),
            destination_pubkey: "pubkey2".to_string(),
            htlc_details: test_lightning_htlc("hash2"),
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage.apply_payment_update(send_payment).await.unwrap();
    storage.apply_payment_update(receive_payment).await.unwrap();

    // Test filter by Send type only
    let send_only = storage
        .list_payments(StorageListPaymentsRequest {
            type_filter: Some(vec![PaymentType::Send]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(send_only.len(), 1);
    assert_eq!(send_only[0].id, "send_1");

    // Test filter by Receive type only
    let receive_only = storage
        .list_payments(StorageListPaymentsRequest {
            type_filter: Some(vec![PaymentType::Receive]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(receive_only.len(), 1);
    assert_eq!(receive_only[0].id, "receive_1");

    // Test filter by both types
    let both_types = storage
        .list_payments(StorageListPaymentsRequest {
            type_filter: Some(vec![PaymentType::Send, PaymentType::Receive]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(both_types.len(), 2);

    // Test with no filter (should return all)
    let all_payments = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap();
    assert_eq!(all_payments.len(), 2);
}

pub async fn test_payment_status_filtering(storage: Box<dyn Storage>) {
    // Create test payments with different statuses
    let completed_payment = Payment {
        id: "completed_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let pending_payment = Payment {
        id: "pending_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Pending,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let failed_payment = Payment {
        id: "failed_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Failed,
        amount: 30_000,
        fees: 300,
        timestamp: 3000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage
        .apply_payment_update(completed_payment)
        .await
        .unwrap();
    storage.apply_payment_update(pending_payment).await.unwrap();
    storage.apply_payment_update(failed_payment).await.unwrap();

    // Test filter by Completed status only
    let completed_only = storage
        .list_payments(StorageListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Completed]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(completed_only.len(), 1);
    assert_eq!(completed_only[0].id, "completed_1");

    // Test filter by Pending status only
    let pending_only = storage
        .list_payments(StorageListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Pending]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(pending_only.len(), 1);
    assert_eq!(pending_only[0].id, "pending_1");

    // Test filter by multiple statuses
    let completed_or_failed = storage
        .list_payments(StorageListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Completed, PaymentStatus::Failed]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(completed_or_failed.len(), 2);
}

#[allow(clippy::too_many_lines)]
pub async fn test_asset_filtering(storage: Box<dyn Storage>) {
    use crate::models::PaymentTokenMetadata;

    // Create payments with different asset types
    let spark_payment = Payment {
        id: "spark_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let lightning_payment = Payment {
        id: "lightning_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc1".to_string(),
            destination_pubkey: "pubkey1".to_string(),
            htlc_details: test_lightning_htlc("hash1"),
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let token_payment = Payment {
        id: "token_1".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 30_000,
        fees: 300,
        timestamp: 3000,
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: PaymentTokenMetadata {
                identifier: "token_id_1".to_string(),
                issuer_public_key: "pubkey".to_string(),
                name: "Token 1".to_string(),
                ticker: "TK1".to_string(),
                decimals: 8,
                max_supply: 1_000_000,
                is_freezable: false,
            },
            tx_hash: "tx_hash_1".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let withdraw_payment = Payment {
        id: "withdraw_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 40_000,
        fees: 400,
        timestamp: 4000,
        method: PaymentMethod::Withdraw,
        details: Some(PaymentDetails::Withdraw {
            tx_id: "withdraw_tx_1".to_string(),
            vout: 0,
            destination_address: "bcrt1p_withdraw_1_destination".to_string(),
        }),
        conversion_details: None,
    };

    let deposit_payment = Payment {
        id: "deposit_1".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 50_000,
        fees: 500,
        timestamp: 5000,
        method: PaymentMethod::Deposit,
        details: Some(PaymentDetails::Deposit {
            tx_id: "deposit_tx_1".to_string(),
            vout: 0,
        }),
        conversion_details: None,
    };

    storage.apply_payment_update(spark_payment).await.unwrap();
    storage
        .apply_payment_update(lightning_payment)
        .await
        .unwrap();
    storage.apply_payment_update(token_payment).await.unwrap();
    storage
        .apply_payment_update(withdraw_payment)
        .await
        .unwrap();
    storage.apply_payment_update(deposit_payment).await.unwrap();

    // Test filter by Bitcoin
    let spark_only = storage
        .list_payments(StorageListPaymentsRequest {
            asset_filter: Some(crate::AssetFilter::Bitcoin),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(spark_only.len(), 4);

    // Test filter by Token (no identifier)
    let token_only = storage
        .list_payments(StorageListPaymentsRequest {
            asset_filter: Some(crate::AssetFilter::Token {
                token_identifier: None,
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(token_only.len(), 1);
    assert_eq!(token_only[0].id, "token_1");

    // Test filter by Token with specific identifier
    let token_specific = storage
        .list_payments(StorageListPaymentsRequest {
            asset_filter: Some(crate::AssetFilter::Token {
                token_identifier: Some("token_id_1".to_string()),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(token_specific.len(), 1);
    assert_eq!(token_specific[0].id, "token_1");

    // Test filter by Token with non-existent identifier
    let token_no_match = storage
        .list_payments(StorageListPaymentsRequest {
            asset_filter: Some(crate::AssetFilter::Token {
                token_identifier: Some("nonexistent".to_string()),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(token_no_match.len(), 0);

    let spark = crate::StoragePaymentDetailsFilter::Spark {
        htlc_status: None,
        conversion_filter: None,
    };
    let lightning = crate::StoragePaymentDetailsFilter::Lightning {
        htlc_status: None,
        conversion_filter: None,
    };
    let token = crate::StoragePaymentDetailsFilter::Token {
        tx_type: None,
        tx_hash: None,
        conversion_filter: None,
    };
    for (filters, expected) in [
        (vec![spark.clone()], vec!["spark_1"]),
        (vec![lightning.clone()], vec!["lightning_1"]),
        (vec![token], vec!["token_1"]),
        (vec![spark, lightning], vec!["lightning_1", "spark_1"]),
    ] {
        let listed = storage
            .list_payments(StorageListPaymentsRequest {
                payment_details_filter: Some(filters.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        let ids: Vec<&str> = listed.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, expected, "{filters:?}");
    }
}

#[allow(clippy::too_many_lines)]
pub async fn test_spark_htlc_status_filtering(storage: Box<dyn Storage>) {
    // Create payments with different HTLC statuses
    let htlc_waiting = Payment {
        id: "htlc_waiting".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Pending,
        amount: 10_000,
        fees: 0,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: Some(SparkHtlcDetails {
                payment_hash: "hash1".to_string(),
                preimage: None,
                expiry_time: 2000,
                status: SparkHtlcStatus::WaitingForPreimage,
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let htlc_shared = Payment {
        id: "htlc_shared".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 0,
        timestamp: 2000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: Some(SparkHtlcDetails {
                payment_hash: "hash2".to_string(),
                preimage: Some("preimage123".to_string()),
                expiry_time: 3000,
                status: SparkHtlcStatus::PreimageShared,
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let htlc_returned = Payment {
        id: "htlc_returned".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Failed,
        amount: 30_000,
        fees: 0,
        timestamp: 3000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: Some(SparkHtlcDetails {
                payment_hash: "hash3".to_string(),
                preimage: None,
                expiry_time: 4000,
                status: SparkHtlcStatus::Returned,
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Create a payment that is not HTLC-related
    let non_htlc_payment = Payment {
        id: "non_htlc".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 40_000,
        fees: 100,
        timestamp: 4000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: Some(crate::SparkInvoicePaymentDetails {
                description: Some("Test invoice".to_string()),
                invoice: "spark_invoice".to_string(),
            }),
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Insert all payments
    storage.apply_payment_update(htlc_waiting).await.unwrap();
    storage.apply_payment_update(htlc_shared).await.unwrap();
    storage.apply_payment_update(htlc_returned).await.unwrap();
    storage
        .apply_payment_update(non_htlc_payment)
        .await
        .unwrap();

    // Test filter for WaitingForPreimage
    let waiting_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(waiting_filter.len(), 1);
    assert_eq!(waiting_filter[0].id, "htlc_waiting");

    // Test filter for PreimageShared
    let shared_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::PreimageShared]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(shared_filter.len(), 1);
    assert_eq!(shared_filter[0].id, "htlc_shared");

    // Test filter for Returned
    let returned_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::Returned]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(returned_filter.len(), 1);
    assert_eq!(returned_filter[0].id, "htlc_returned");

    // Test filter for multiple statuses (WaitingForPreimage and PreimageShared)
    let multiple_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: Some(vec![
                    SparkHtlcStatus::WaitingForPreimage,
                    SparkHtlcStatus::PreimageShared,
                ]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(multiple_filter.len(), 2);
    assert!(multiple_filter.iter().any(|p| p.id == "htlc_waiting"));
    assert!(multiple_filter.iter().any(|p| p.id == "htlc_shared"));

    // Test that non-HTLC payment is not included in any HTLC status filter
    let all_htlc_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: Some(vec![
                    SparkHtlcStatus::WaitingForPreimage,
                    SparkHtlcStatus::PreimageShared,
                    SparkHtlcStatus::Returned,
                ]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all_htlc_filter.len(), 3);
    assert!(all_htlc_filter.iter().all(|p| p.id != "non_htlc"));
}

#[allow(clippy::too_many_lines)]
pub async fn test_conversion_filtering(storage: Box<dyn Storage>) {
    // Create payments with and without conversion info
    let payment_with_refund_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool1".to_string(),
            conversion_id: "with_refund".to_string(),
            status: crate::ConversionStatus::Refunded,
            fee: None,
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }),
        ..Default::default()
    };
    let payment_with_refund = Payment {
        id: "with_refund".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000_000,
        fees: 0,
        timestamp: 1000,
        method: PaymentMethod::Token,
        details: Some(PaymentDetails::Token {
            metadata: crate::PaymentTokenMetadata {
                identifier: "token1".to_string(),
                issuer_public_key: "pubkey1".to_string(),
                name: "Test Token".to_string(),
                ticker: "TTK".to_string(),
                decimals: 8,
                max_supply: 1_000_000_000,
                is_freezable: false,
            },
            tx_hash: "txhash1".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let successful_conversion_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool1".to_string(),
            conversion_id: "successful_conversion".to_string(),
            status: crate::ConversionStatus::Completed,
            fee: Some(100),
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }),
        ..Default::default()
    };
    let successful_conversion = Payment {
        id: "successful_conversion".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 0,
        timestamp: 2000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment_without_refund_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool1".to_string(),
            conversion_id: "without_refund".to_string(),
            status: crate::ConversionStatus::RefundNeeded,
            fee: None,
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }),
        ..Default::default()
    };
    let payment_without_refund = Payment {
        id: "without_refund".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 0,
        timestamp: 3000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage
        .apply_payment_update(payment_with_refund)
        .await
        .unwrap();
    storage
        .apply_payment_update(successful_conversion)
        .await
        .unwrap();
    storage
        .apply_payment_update(payment_without_refund)
        .await
        .unwrap();
    storage
        .insert_payment_metadata("with_refund".to_string(), payment_with_refund_metadata)
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            "successful_conversion".to_string(),
            successful_conversion_metadata,
        )
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            "without_refund".to_string(),
            payment_without_refund_metadata,
        )
        .await
        .unwrap();

    let payments = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap();
    assert_eq!(payments.len(), 3);

    // Test filter for payments missing transfer refund info
    let missing_refund_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: Some(crate::persist::ConversionFilter::AmmRefundNeeded),
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(missing_refund_filter.len(), 1);
    assert_eq!(missing_refund_filter[0].id, "without_refund");

    // Test no conversion filter returns all token payments (only 1 is a Token payment)
    let all_token_payments = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Token {
                conversion_filter: None,
                tx_hash: None,
                tx_type: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all_token_payments.len(), 1);
    assert_eq!(all_token_payments[0].id, "with_refund");

    // Test multiple payment detail filters (AmmRefundNeeded spark + all token)
    let multiple_filters = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![
                crate::StoragePaymentDetailsFilter::Spark {
                    htlc_status: None,
                    conversion_filter: Some(crate::persist::ConversionFilter::AmmRefundNeeded),
                },
                crate::StoragePaymentDetailsFilter::Token {
                    conversion_filter: None,
                    tx_hash: None,
                    tx_type: None,
                },
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    // 1 spark with refund_needed + 1 token payment (only 1 token in test data)
    assert_eq!(multiple_filters.len(), 2);

    // Test filter for token payments missing transfer refund info
    let token_no_refund_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Token {
                conversion_filter: Some(crate::persist::ConversionFilter::AmmRefundNeeded),
                tx_hash: None,
                tx_type: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(token_no_refund_filter.len(), 0);

    // Test no conversion filter returns all spark payments (2 in test data)
    let spark_all_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(spark_all_filter.len(), 2);

    // Test filter for all spark payments (same as above, verifies consistency)
    let all_spark_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all_spark_filter.len(), 2);

    // -----------------------------------------------------------------
    // Orchestra-specific filter tests
    // -----------------------------------------------------------------

    // Add a Spark payment with Orchestra pending conversion_info
    let orchestra_pending_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Orchestra {
            order_id: "ord_123".to_string(),
            quote_id: "q_456".to_string(),
            chain: "base".to_string(),
            chain_id: None,
            asset: "USDC".to_string(),
            recipient_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string(),
            asset_amount_in: Some(100_000_000),
            estimated_out: 99_500_000,
            delivered_amount: None,
            external_tx_hash: None,
            refund_tx_hash: None,
            status: crate::ConversionStatus::Pending,
            fee_amount: Some(500_000),
            service_fee_amount: Some(500),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            read_token: Some("rt_test_token".to_string()),
            asset_decimals: 6,
            asset_contract: None,
        }),
        ..Default::default()
    };
    let orchestra_payment = Payment {
        id: "orchestra_pending".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 100_000,
        fees: 0,
        timestamp: 4000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    storage
        .apply_payment_update(orchestra_payment)
        .await
        .unwrap();
    storage
        .insert_payment_metadata("orchestra_pending".to_string(), orchestra_pending_metadata)
        .await
        .unwrap();

    // Add a completed Orchestra payment (should NOT match OrchestraPending)
    let orchestra_completed_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Orchestra {
            order_id: "ord_789".to_string(),
            quote_id: "q_012".to_string(),
            chain: "solana".to_string(),
            chain_id: None,
            asset: "USDC".to_string(),
            recipient_address: "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v".to_string(),
            asset_amount_in: Some(50_500_000),
            estimated_out: 50_000_000,
            delivered_amount: None,
            external_tx_hash: Some("3hNfQ8xLpQqZ1vJm5rWt7YkC2dGbApS9eFhNzUvXwR4t".to_string()),
            refund_tx_hash: None,
            status: crate::ConversionStatus::Completed,
            fee_amount: Some(500_000),
            service_fee_amount: Some(250),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            read_token: None,
            asset_decimals: 6,
            asset_contract: None,
        }),
        ..Default::default()
    };
    let orchestra_completed_payment = Payment {
        id: "orchestra_completed".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 50_000,
        fees: 0,
        timestamp: 5000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    storage
        .apply_payment_update(orchestra_completed_payment)
        .await
        .unwrap();
    storage
        .insert_payment_metadata(
            "orchestra_completed".to_string(),
            orchestra_completed_metadata,
        )
        .await
        .unwrap();

    // Add a refunded Orchestra receive (should NOT match OrchestraPending).
    // Nothing arrived over Spark, so the row carries only the conversion.
    let orchestra_refunded_metadata = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Orchestra {
            order_id: "ord_345".to_string(),
            quote_id: "q_678".to_string(),
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            recipient_address: "spark1recipient".to_string(),
            asset_amount_in: Some(2_000_000),
            estimated_out: 3_000,
            delivered_amount: None,
            external_tx_hash: Some("0xdeposit".to_string()),
            refund_tx_hash: Some("0xrefund".to_string()),
            status: crate::ConversionStatus::Refunded,
            fee_amount: Some(20_000),
            service_fee_amount: Some(20_000),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            read_token: None,
            asset_decimals: 6,
            asset_contract: Some("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string()),
        }),
        ..Default::default()
    };
    let orchestra_refunded_payment = Payment {
        id: "q_678".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Failed,
        amount: 3_000,
        fees: 0,
        timestamp: 6000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    storage
        .insert_payment_metadata("q_678".to_string(), orchestra_refunded_metadata)
        .await
        .unwrap();
    storage
        .apply_payment_update(orchestra_refunded_payment)
        .await
        .unwrap();
    let refunded = storage
        .get_payment_by_id("q_678".to_string())
        .await
        .unwrap();
    assert_eq!(refunded.status, PaymentStatus::Failed);
    let Some(PaymentDetails::Spark {
        conversion_info:
            Some(crate::ConversionInfo::Orchestra {
                status,
                refund_tx_hash,
                ..
            }),
        ..
    }) = refunded.details
    else {
        panic!("Expected Spark details with Orchestra conversion info");
    };
    assert_eq!(status, crate::ConversionStatus::Refunded);
    assert_eq!(refund_tx_hash.as_deref(), Some("0xrefund"));

    // OrchestraPending should return only the pending orchestra payment
    let orchestra_pending_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: Some(crate::persist::ConversionFilter::OrchestraPending),
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(orchestra_pending_filter.len(), 1);
    assert_eq!(orchestra_pending_filter[0].id, "orchestra_pending");

    // AmmRefundNeeded should still only return the AMM refund payment (not orchestra ones)
    let amm_only = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: Some(crate::persist::ConversionFilter::AmmRefundNeeded),
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(amm_only.len(), 1);
    assert_eq!(amm_only[0].id, "without_refund");

    // No filter should return all spark payments (original 2 + 3 orchestra = 5)
    let all_spark_with_orchestra = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all_spark_with_orchestra.len(), 5);

    // AmmUnsettled lists pending and refund-needed AMM legs, nested ones too
    let nested_pending = Payment {
        id: "amm_pending_child".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 5_000,
        fees: 0,
        timestamp: 4000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    storage.apply_payment_update(nested_pending).await.unwrap();
    storage
        .insert_payment_metadata(
            "amm_pending_child".to_string(),
            PaymentMetadata {
                parent_payment_id: Some("successful_conversion".to_string()),
                conversion_info: Some(crate::ConversionInfo::Amm {
                    pool_id: "orchestra:q_1".to_string(),
                    conversion_id: "pending_child".to_string(),
                    status: crate::ConversionStatus::Pending,
                    fee: None,
                    purpose: None,
                    amount_adjustment: None,
                    degradation: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let unsettled = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Spark {
                htlc_status: None,
                conversion_filter: Some(crate::persist::ConversionFilter::AmmUnsettled),
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut unsettled_ids: Vec<&str> = unsettled.iter().map(|p| p.id.as_str()).collect();
    unsettled_ids.sort_unstable();
    assert_eq!(unsettled_ids, vec!["amm_pending_child", "without_refund"]);
}

#[allow(clippy::too_many_lines)]
pub async fn test_token_transaction_type_filtering(storage: Box<dyn Storage>) {
    let token_metadata = PaymentTokenMetadata {
        identifier: "token123".to_string(),
        issuer_public_key: "02abcdef1234567890abcdef1234567890abcdef1234567890abcdef1234567890ab"
            .to_string(),
        name: "Test Token".to_string(),
        ticker: "TTK".to_string(),
        decimals: 8,
        max_supply: 21_000_000,
        is_freezable: false,
    };
    // Create payments with different transaction types
    let payment1 = Payment {
        id: "transfer_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "tx_hash_transfer".to_string(),
            tx_type: TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    let payment2 = Payment {
        id: "mint_2".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "tx_hash_mint".to_string(),
            tx_type: TokenTransactionType::Mint,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    let payment3 = Payment {
        id: "burn_3".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 30_000,
        fees: 300,
        timestamp: 3000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Token {
            metadata: token_metadata.clone(),
            tx_hash: "tx_hash_burn".to_string(),
            tx_type: TokenTransactionType::Burn,
            invoice_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    // Non-token payment (should never appear in Token filters)
    let lightning_payment = Payment {
        id: "lightning_4".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 40_000,
        fees: 400,
        timestamp: 4000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc_token_test".to_string(),
            destination_pubkey: "pubkey_token_test".to_string(),
            htlc_details: SparkHtlcDetails {
                payment_hash: "hash_token_test".to_string(),
                preimage: Some("preimage_token_test".to_string()),
                expiry_time: 1_700_000_000,
                status: SparkHtlcStatus::PreimageShared,
            },
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    storage.apply_payment_update(payment1).await.unwrap();
    storage.apply_payment_update(payment2).await.unwrap();
    storage.apply_payment_update(payment3).await.unwrap();
    storage
        .apply_payment_update(lightning_payment)
        .await
        .unwrap();

    // Test filter with no sub-filter: all token payments, no others
    let token_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Token {
                tx_type: None,
                tx_hash: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(token_filter.len(), 3);
    assert!(token_filter.iter().all(|p| p.id != "lightning_4"));

    // Test filter by transaction type
    let transfer_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Token {
                tx_type: Some(TokenTransactionType::Transfer),
                tx_hash: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(transfer_filter.len(), 1);
    assert_eq!(transfer_filter[0].id, "transfer_1");

    // Test filter by mint transaction type

    let mint_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Token {
                tx_type: Some(TokenTransactionType::Mint),
                tx_hash: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(mint_filter.len(), 1);
    assert_eq!(mint_filter[0].id, "mint_2");

    // Test filter by burn transaction type
    let burn_filter = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Token {
                tx_type: Some(TokenTransactionType::Burn),
                tx_hash: None,
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(burn_filter.len(), 1);
    assert_eq!(burn_filter[0].id, "burn_3");
}

pub async fn test_timestamp_filtering(storage: Box<dyn Storage>) {
    // Create payments at different timestamps
    let payment1 = Payment {
        id: "ts_1000".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment2 = Payment {
        id: "ts_2000".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment3 = Payment {
        id: "ts_3000".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 30_000,
        fees: 300,
        timestamp: 3000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage.apply_payment_update(payment1).await.unwrap();
    storage.apply_payment_update(payment2).await.unwrap();
    storage.apply_payment_update(payment3).await.unwrap();

    // Test filter by from_timestamp
    let from_2000 = storage
        .list_payments(StorageListPaymentsRequest {
            from_timestamp: Some(2000),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(from_2000.len(), 2);
    assert!(from_2000.iter().any(|p| p.id == "ts_2000"));
    assert!(from_2000.iter().any(|p| p.id == "ts_3000"));

    // Test filter by to_timestamp
    let to_2000 = storage
        .list_payments(StorageListPaymentsRequest {
            to_timestamp: Some(2000),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(to_2000.len(), 1);
    assert!(to_2000.iter().any(|p| p.id == "ts_1000"));

    // Test filter by both from_timestamp and to_timestamp
    let range = storage
        .list_payments(StorageListPaymentsRequest {
            from_timestamp: Some(1500),
            to_timestamp: Some(2500),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(range.len(), 1);
    assert_eq!(range[0].id, "ts_2000");
}

pub async fn test_combined_filters(storage: Box<dyn Storage>) {
    // Create diverse test payments
    let payment1 = Payment {
        id: "combined_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment2 = Payment {
        id: "combined_2".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Pending,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc1".to_string(),
            destination_pubkey: "pubkey1".to_string(),
            htlc_details: test_lightning_htlc("hash1"),
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment3 = Payment {
        id: "combined_3".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 30_000,
        fees: 300,
        timestamp: 3000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc2".to_string(),
            destination_pubkey: "pubkey2".to_string(),
            htlc_details: test_lightning_htlc("hash2"),
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage.apply_payment_update(payment1).await.unwrap();
    storage.apply_payment_update(payment2).await.unwrap();
    storage.apply_payment_update(payment3).await.unwrap();

    // Test: Send + Completed
    let send_completed = storage
        .list_payments(StorageListPaymentsRequest {
            type_filter: Some(vec![PaymentType::Send]),
            status_filter: Some(vec![PaymentStatus::Completed]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(send_completed.len(), 1);
    assert_eq!(send_completed[0].id, "combined_1");

    // Test: Bitcoin + timestamp range
    let bitcoin_recent = storage
        .list_payments(StorageListPaymentsRequest {
            asset_filter: Some(crate::AssetFilter::Bitcoin),
            from_timestamp: Some(2500),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(bitcoin_recent.len(), 1);
    assert_eq!(bitcoin_recent[0].id, "combined_3");

    // Test: Type + Status + Asset
    let send_pending_bitcoin = storage
        .list_payments(StorageListPaymentsRequest {
            type_filter: Some(vec![PaymentType::Send]),
            status_filter: Some(vec![PaymentStatus::Pending]),
            asset_filter: Some(crate::AssetFilter::Bitcoin),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(send_pending_bitcoin.len(), 1);
    assert_eq!(send_pending_bitcoin[0].id, "combined_2");
}

pub async fn test_sort_order(storage: Box<dyn Storage>) {
    // Create payments at different timestamps
    let payment1 = Payment {
        id: "sort_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment2 = Payment {
        id: "sort_2".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 200,
        timestamp: 2000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let payment3 = Payment {
        id: "sort_3".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 30_000,
        fees: 300,
        timestamp: 3000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage.apply_payment_update(payment1).await.unwrap();
    storage.apply_payment_update(payment2).await.unwrap();
    storage.apply_payment_update(payment3).await.unwrap();

    // Test default sort (descending by timestamp)
    let desc_payments = storage
        .list_payments(StorageListPaymentsRequest::default())
        .await
        .unwrap();
    assert_eq!(desc_payments.len(), 3);
    assert_eq!(desc_payments[0].id, "sort_3"); // Most recent first
    assert_eq!(desc_payments[1].id, "sort_2");
    assert_eq!(desc_payments[2].id, "sort_1");

    // Test ascending sort
    let asc_payments = storage
        .list_payments(StorageListPaymentsRequest {
            sort_ascending: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(asc_payments.len(), 3);
    assert_eq!(asc_payments[0].id, "sort_1"); // Oldest first
    assert_eq!(asc_payments[1].id, "sort_2");
    assert_eq!(asc_payments[2].id, "sort_3");

    // Test explicit descending sort
    let desc_explicit = storage
        .list_payments(StorageListPaymentsRequest {
            sort_ascending: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(desc_explicit.len(), 3);
    assert_eq!(desc_explicit[0].id, "sort_3");
    assert_eq!(desc_explicit[1].id, "sort_2");
    assert_eq!(desc_explicit[2].id, "sort_1");
}

/// Payments that share a timestamp are ordered by id, the same way on every
/// page, so paging lists each payment exactly once.
pub async fn test_paged_payments_with_tied_timestamps(storage: Box<dyn Storage>) {
    // Stored out of id order, so an order that falls back to storage order shows.
    let stored = [
        ("tie_3", 2_000),
        ("tie_newer", 3_000),
        ("tie_0", 2_000),
        ("tie_5", 2_000),
        ("tie_older", 1_000),
        ("tie_1", 2_000),
        ("tie_4", 2_000),
        ("tie_2", 2_000),
    ];
    for (id, timestamp) in stored {
        storage
            .apply_payment_update(Payment {
                id: id.to_string(),
                payment_type: PaymentType::Send,
                status: PaymentStatus::Completed,
                amount: 1_000,
                fees: 0,
                timestamp,
                method: PaymentMethod::Spark,
                details: Some(PaymentDetails::Spark {
                    invoice_details: None,
                    htlc_details: None,
                    conversion_info: None,
                }),
                conversion_details: None,
            })
            .await
            .unwrap();
    }

    let newest_first = [
        "tie_newer",
        "tie_5",
        "tie_4",
        "tie_3",
        "tie_2",
        "tie_1",
        "tie_0",
        "tie_older",
    ];
    for sort_ascending in [false, true] {
        let mut listed = Vec::new();
        for offset in [0, 3, 6] {
            let page = storage
                .list_payments(StorageListPaymentsRequest {
                    sort_ascending: Some(sort_ascending),
                    offset: Some(offset),
                    limit: Some(3),
                    ..Default::default()
                })
                .await
                .unwrap();
            listed.extend(page.into_iter().map(|p| p.id));
        }
        let mut expected = newest_first.to_vec();
        if sort_ascending {
            expected.reverse();
        }
        assert_eq!(listed, expected, "sort_ascending: {sort_ascending}");
    }
}

/// The offset skips payments that match the filter, not every stored payment.
pub async fn test_filtered_payments_offset(storage: Box<dyn Storage>) {
    // Five Spark payments sit newer than ten Lightning ones.
    for i in 0..15u64 {
        let details = if i < 10 {
            PaymentDetails::Lightning {
                invoice: format!("lnbc_offset_{i}"),
                destination_pubkey: "pubkey".to_string(),
                htlc_details: test_lightning_htlc(&format!("offset_hash_{i}")),
                description: None,
                lnurl_pay_info: None,
                lnurl_withdraw_info: None,
                lnurl_receive_metadata: None,
                conversion_info: None,
            }
        } else {
            PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: None,
            }
        };
        let method = if i < 10 {
            PaymentMethod::Lightning
        } else {
            PaymentMethod::Spark
        };
        storage
            .apply_payment_update(Payment {
                id: format!("offset_{i}"),
                payment_type: PaymentType::Send,
                status: PaymentStatus::Completed,
                amount: 1_000,
                fees: 0,
                timestamp: 1_000_u64.saturating_add(i),
                method,
                details: Some(details),
                conversion_details: None,
            })
            .await
            .unwrap();
    }

    let lightning_page = |offset| StorageListPaymentsRequest {
        payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Lightning {
            htlc_status: None,
            conversion_filter: None,
        }]),
        offset: Some(offset),
        limit: Some(3),
        ..Default::default()
    };
    let ids = |payments: Vec<Payment>| payments.into_iter().map(|p| p.id).collect::<Vec<_>>();

    let page1 = ids(storage.list_payments(lightning_page(0)).await.unwrap());
    let page2 = ids(storage.list_payments(lightning_page(3)).await.unwrap());
    let last = ids(storage.list_payments(lightning_page(9)).await.unwrap());
    assert_eq!(page1, ["offset_9", "offset_8", "offset_7"]);
    assert_eq!(page2, ["offset_6", "offset_5", "offset_4"]);
    assert_eq!(last, ["offset_0"]);
}

#[allow(clippy::too_many_lines)]
pub async fn test_payment_metadata(storage: Box<dyn Storage>) {
    let cache = ObjectCacheRepository::new(storage.into());

    // Prepare test data
    let payment_request1 = "pr1".to_string();
    let metadata1 = PaymentMetadata {
        lnurl_description: Some("desc1".to_string()),
        lnurl_withdraw_info: Some(LnurlWithdrawInfo {
            withdraw_url: "https://callback.url".to_string(),
        }),
        ..Default::default()
    };

    let payment_request2 = "pr2".to_string();
    let metadata2 = PaymentMetadata {
        lnurl_description: Some("desc2".to_string()),
        lnurl_withdraw_info: Some(LnurlWithdrawInfo {
            withdraw_url: "https://callback2.url".to_string(),
        }),
        ..Default::default()
    };

    // set_payment_request_metadata
    cache
        .save_payment_metadata(&payment_request1, &metadata1)
        .await
        .unwrap();
    cache
        .save_payment_metadata(&payment_request2, &metadata2)
        .await
        .unwrap();

    // get_payment_request_metadata
    let fetched1 = cache
        .fetch_payment_metadata(&payment_request1)
        .await
        .unwrap();
    assert!(fetched1.is_some());
    let fetched1 = fetched1.unwrap();
    assert_eq!(fetched1.lnurl_description.unwrap(), "desc1");
    assert_eq!(
        fetched1.lnurl_withdraw_info.unwrap().withdraw_url,
        "https://callback.url"
    );

    let fetched2 = cache
        .fetch_payment_metadata(&payment_request2)
        .await
        .unwrap();
    assert!(fetched2.is_some());

    // delete_payment_request_metadata
    cache
        .delete_payment_metadata(&payment_request1)
        .await
        .unwrap();
    let deleted = cache
        .fetch_payment_metadata(&payment_request1)
        .await
        .unwrap();
    assert!(deleted.is_none());

    // An invoice runs past 255 characters, the longest MySQL key.
    let invoice = "s".repeat(300);
    cache
        .save_payment_metadata(&invoice, &metadata1)
        .await
        .unwrap();
    let fetched = cache
        .fetch_payment_metadata(&invoice)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.lnurl_description.as_deref(), Some("desc1"));
    cache.delete_payment_metadata(&invoice).await.unwrap();
    assert!(
        cache
            .fetch_payment_metadata(&invoice)
            .await
            .unwrap()
            .is_none()
    );

    cache
        .save_conversion_delivery_metadata(&invoice, &metadata1)
        .await
        .unwrap();
    let fetched = cache
        .fetch_conversion_delivery_metadata(&invoice)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.lnurl_description.as_deref(), Some("desc1"));
    cache
        .delete_conversion_delivery_metadata(&invoice)
        .await
        .unwrap();
    assert!(
        cache
            .fetch_conversion_delivery_metadata(&invoice)
            .await
            .unwrap()
            .is_none()
    );

    // The highest amount saved for a payment hash is kept until it is deleted.
    let payment_hash = sha256::Hash::hash(b"preimage");
    let other_hash = sha256::Hash::hash(b"another preimage");
    for (saved, expected) in [(1_000, 1_000), (500, 1_000), (2_000, 2_000)] {
        cache
            .save_hodl_invoice_amount(&payment_hash, saved)
            .await
            .unwrap();
        let kept = cache.fetch_hodl_invoice_amount(&payment_hash).await;
        assert_eq!(kept.unwrap(), Some(expected));
    }
    let other = cache.fetch_hodl_invoice_amount(&other_hash).await;
    assert_eq!(other.unwrap(), None);
    cache
        .delete_hodl_invoice_amount(&payment_hash)
        .await
        .unwrap();
    let deleted = cache.fetch_hodl_invoice_amount(&payment_hash).await;
    assert_eq!(deleted.unwrap(), None);
}

pub async fn test_payment_details_update_persistence(storage: Box<dyn Storage>) {
    // Create a payment with incomplete details
    let mut payment = Payment {
        id: "payment_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Pending,
        amount: 15_000,
        fees: 150,
        timestamp: 1_234_567_890,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: Some(SparkHtlcDetails {
                payment_hash: "hash_123".to_string(),
                preimage: None,
                expiry_time: 1_234_567_990,
                status: SparkHtlcStatus::WaitingForPreimage,
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Insert the payment into storage
    storage.apply_payment_update(payment.clone()).await.unwrap();

    // Simulate payment completion by updating status
    payment.status = PaymentStatus::Completed;
    storage.apply_payment_update(payment.clone()).await.unwrap();

    // Check the payment details
    let updated_payment = storage
        .get_payment_by_id("payment_1".to_string())
        .await
        .unwrap();
    assert_eq!(updated_payment.status, PaymentStatus::Completed);
    let Some(PaymentDetails::Spark { htlc_details, .. }) = &updated_payment.details else {
        panic!("Payment details are not of Spark type");
    };
    assert_eq!(
        htlc_details.as_ref().unwrap().status,
        SparkHtlcStatus::WaitingForPreimage
    );

    // Now, update the payment details
    payment.details = Some(PaymentDetails::Spark {
        invoice_details: None,
        htlc_details: Some(SparkHtlcDetails {
            payment_hash: "hash_123".to_string(),
            preimage: Some("preimage_123".to_string()),
            expiry_time: 1_234_567_990,
            status: SparkHtlcStatus::PreimageShared,
        }),
        conversion_info: None,
    });
    let should_emit = storage.apply_payment_update(payment.clone()).await.unwrap();
    assert!(!should_emit, "redundant same-status update should not emit");

    // Check the updated payment details
    let updated_payment = storage
        .get_payment_by_id("payment_1".to_string())
        .await
        .unwrap();
    let Some(PaymentDetails::Spark { htlc_details, .. }) = &updated_payment.details else {
        panic!("Payment details are not of Spark type");
    };
    assert_eq!(
        htlc_details.as_ref().unwrap().status,
        SparkHtlcStatus::PreimageShared
    );
    assert_eq!(
        htlc_details.as_ref().unwrap().preimage.as_ref().unwrap(),
        "preimage_123"
    );
}

fn withdraw_payment(id: &str, vout: u32, destination_address: &str) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 10_000,
        fees: 100,
        timestamp: 1_700_000_000,
        method: PaymentMethod::Withdraw,
        details: Some(PaymentDetails::Withdraw {
            tx_id: format!("{id}_tx"),
            vout,
            destination_address: destination_address.to_string(),
        }),
        conversion_details: None,
    }
}

async fn stored_withdraw_details(storage: &dyn Storage, id: &str) -> (String, u32, String) {
    let payment = storage.get_payment_by_id(id.to_string()).await.unwrap();
    let Some(PaymentDetails::Withdraw {
        tx_id,
        vout,
        destination_address,
    }) = payment.details
    else {
        panic!(
            "expected withdraw details for {id}, got {:?}",
            payment.details
        );
    };
    (tx_id, vout, destination_address)
}

pub async fn test_withdraw_details(storage: Box<dyn Storage>) {
    storage
        .apply_payment_update(withdraw_payment("withdraw", 1, "bcrt1p_destination"))
        .await
        .unwrap();
    assert_eq!(
        stored_withdraw_details(storage.as_ref(), "withdraw").await,
        (
            "withdraw_tx".to_string(),
            1,
            "bcrt1p_destination".to_string()
        )
    );

    // After an upgrade, the SDK rewrites past withdrawals with this kind of update.
    storage
        .apply_payment_update(withdraw_payment("withdraw", 0, "sprt1q_destination"))
        .await
        .unwrap();
    assert_eq!(
        stored_withdraw_details(storage.as_ref(), "withdraw").await,
        (
            "withdraw_tx".to_string(),
            0,
            "sprt1q_destination".to_string()
        )
    );
}

pub async fn test_payment_terminal_status_is_not_replaced(storage: Box<dyn Storage>) {
    let mut payment = Payment {
        id: "payment_terminal_guard".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Pending,
        amount: 15_000,
        fees: 150,
        timestamp: 1_234_567_890,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: Some(SparkHtlcDetails {
                payment_hash: "terminal_guard_hash".to_string(),
                preimage: None,
                expiry_time: 1_234_567_990,
                status: SparkHtlcStatus::WaitingForPreimage,
            }),
            conversion_info: None,
        }),
        conversion_details: None,
    };

    let should_emit = storage.apply_payment_update(payment.clone()).await.unwrap();
    assert!(should_emit, "first insert should emit");

    payment.status = PaymentStatus::Completed;
    let should_emit = storage.apply_payment_update(payment.clone()).await.unwrap();
    assert!(should_emit, "status transition should emit");

    let mut stale_pending = payment.clone();
    stale_pending.status = PaymentStatus::Pending;
    stale_pending.amount = 1;
    let should_emit = storage.apply_payment_update(stale_pending).await.unwrap();
    assert!(
        !should_emit,
        "downgrade from terminal status should not emit"
    );

    let stored_payment = storage.get_payment_by_id(payment.id.clone()).await.unwrap();
    assert_eq!(stored_payment.status, PaymentStatus::Completed);
    assert_eq!(stored_payment.amount, 15_000);

    let mut conflicting_final = payment.clone();
    conflicting_final.status = PaymentStatus::Failed;
    storage
        .apply_payment_update(conflicting_final)
        .await
        .unwrap();

    let stored_payment = storage.get_payment_by_id(payment.id.clone()).await.unwrap();
    assert_eq!(stored_payment.status, PaymentStatus::Completed);

    // Every stored status against every incoming one.
    for stored in all_payment_statuses() {
        for incoming in all_payment_statuses() {
            let mut pair = payment.clone();
            pair.id = format!("payment_terminal_guard_{stored}_{incoming}");
            pair.status = stored;
            assert!(storage.apply_payment_update(pair.clone()).await.unwrap());

            pair.status = incoming;
            let should_emit = storage.apply_payment_update(pair.clone()).await.unwrap();
            let (expect_emit, expect_status) = expected_status_update(stored, incoming);
            assert_eq!(should_emit, expect_emit, "{stored} then {incoming}: emit");
            let kept = storage.get_payment_by_id(pair.id).await.unwrap().status;
            assert_eq!(
                kept, expect_status,
                "{stored} then {incoming}: stored status"
            );
        }
    }
}

fn all_payment_statuses() -> [PaymentStatus; 3] {
    // Fails to compile when a status is added, until it is listed below.
    match PaymentStatus::Pending {
        PaymentStatus::Pending | PaymentStatus::Completed | PaymentStatus::Failed => {}
    }
    [
        PaymentStatus::Pending,
        PaymentStatus::Completed,
        PaymentStatus::Failed,
    ]
}

/// Whether a payment stored as `stored` and updated to `incoming` emits an event, and
/// the status it keeps. Written out rather than derived from `is_final`, so that a
/// change to the rule shows up here.
fn expected_status_update(stored: PaymentStatus, incoming: PaymentStatus) -> (bool, PaymentStatus) {
    if stored == incoming {
        return (false, stored);
    }
    match stored {
        PaymentStatus::Pending => (true, incoming),
        PaymentStatus::Completed | PaymentStatus::Failed => (false, stored),
    }
}

/// Tests that `insert_payment_metadata` preserves existing fields when updating with partial data.
/// This verifies the COALESCE behavior in the SQL upsert.
pub async fn test_payment_metadata_merge(storage: Box<dyn Storage>) {
    let payment_id = "merge_test_payment".to_string();
    let parent_id = "parent_payment_456".to_string();

    // Create the payment first so we can fetch it via get_payment_by_id
    let payment = Payment {
        id: payment_id.clone(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 1000,
        fees: 10,
        timestamp: 1_700_000_000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };
    storage.apply_payment_update(payment).await.unwrap();

    // Create the parent payment so get_payments_by_parent_ids works
    let parent_payment = Payment {
        id: parent_id.clone(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 2000,
        fees: 20,
        timestamp: 1_700_000_001,
        method: PaymentMethod::Spark,
        details: None,
        conversion_details: None,
    };
    storage.apply_payment_update(parent_payment).await.unwrap();

    // Step 1: Set metadata with only conversion_info
    let metadata1 = PaymentMetadata {
        conversion_info: Some(crate::ConversionInfo::Amm {
            pool_id: "pool_123".to_string(),
            conversion_id: "conv_123".to_string(),
            status: crate::ConversionStatus::Completed,
            fee: Some(100),
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }),
        ..Default::default()
    };
    storage
        .insert_payment_metadata(payment_id.clone(), metadata1)
        .await
        .unwrap();

    // Verify conversion_info is set via get_payment_by_id
    let fetched = storage.get_payment_by_id(payment_id.clone()).await.unwrap();
    let Some(PaymentDetails::Spark {
        conversion_info, ..
    }) = &fetched.details
    else {
        panic!("Expected Spark payment details");
    };
    assert!(conversion_info.is_some());
    assert!(matches!(
        conversion_info.as_ref().unwrap(),
        crate::ConversionInfo::Amm { conversion_id, .. } if conversion_id == "conv_123"
    ));

    // Step 2: Set metadata with only parent_payment_id (conversion_info is None)
    let metadata2 = PaymentMetadata {
        parent_payment_id: Some(parent_id.clone()),
        ..Default::default()
    };
    storage
        .insert_payment_metadata(payment_id.clone(), metadata2)
        .await
        .unwrap();

    // Verify parent_payment_id was set via get_payments_by_parent_ids
    let related = storage
        .get_payments_by_parent_ids(vec![parent_id.clone()])
        .await
        .unwrap();
    assert!(
        related.contains_key(&parent_id),
        "parent_payment_id should be set"
    );
    assert_eq!(related.get(&parent_id).unwrap().len(), 1);
    assert_eq!(related.get(&parent_id).unwrap()[0].id, payment_id);

    // Verify conversion_info is STILL present (not cleared by partial update)
    let fetched = storage.get_payment_by_id(payment_id.clone()).await.unwrap();
    let Some(PaymentDetails::Spark {
        conversion_info, ..
    }) = &fetched.details
    else {
        panic!("Expected Spark payment details");
    };
    assert!(
        conversion_info.is_some(),
        "conversion_info should be preserved, not cleared by partial update"
    );
    assert!(matches!(
        conversion_info.as_ref().unwrap(),
        crate::ConversionInfo::Amm { conversion_id, .. } if conversion_id == "conv_123"
    ));
}

#[allow(clippy::too_many_lines)]
pub async fn test_lightning_htlc_details_and_status_filtering(storage: Box<dyn Storage>) {
    // Lightning payment with htlc_details WaitingForPreimage
    let htlc_waiting = Payment {
        id: "htlc_waiting".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Pending,
        amount: 10_000,
        fees: 0,
        timestamp: 1000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc_htlc1".to_string(),
            destination_pubkey: "pubkey1".to_string(),
            htlc_details: SparkHtlcDetails {
                payment_hash: "htlc_hash1".to_string(),
                preimage: None,
                expiry_time: 1_700_000_000,
                status: SparkHtlcStatus::WaitingForPreimage,
            },
            description: Some("hodl invoice".to_string()),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Lightning payment with htlc_details PreimageShared (claimed)
    let htlc_claimed = Payment {
        id: "htlc_claimed".to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Completed,
        amount: 20_000,
        fees: 0,
        timestamp: 2000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc_htlc2".to_string(),
            destination_pubkey: "pubkey2".to_string(),
            htlc_details: SparkHtlcDetails {
                payment_hash: "htlc_hash2".to_string(),
                preimage: Some("preimage_abc".to_string()),
                expiry_time: 1_700_001_000,
                status: SparkHtlcStatus::PreimageShared,
            },
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Regular Lightning payment
    let regular_lightning = Payment {
        id: "regular_ln".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 5_000,
        fees: 10,
        timestamp: 3000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            invoice: "lnbc_regular".to_string(),
            destination_pubkey: "pubkey3".to_string(),
            htlc_details: SparkHtlcDetails {
                payment_hash: "regular_hash".to_string(),
                preimage: Some("preimage_def".to_string()),
                expiry_time: 1_700_002_000,
                status: SparkHtlcStatus::PreimageShared,
            },
            description: None,
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // Non-Lightning payment (should never appear in Lightning filters)
    let spark_payment = Payment {
        id: "spark_1".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 1_000,
        fees: 0,
        timestamp: 4000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    storage
        .apply_payment_update(htlc_waiting.clone())
        .await
        .unwrap();
    storage
        .apply_payment_update(htlc_claimed.clone())
        .await
        .unwrap();
    storage
        .apply_payment_update(regular_lightning.clone())
        .await
        .unwrap();
    storage.apply_payment_update(spark_payment).await.unwrap();

    // Verify htlc_details is persisted and fetched correctly
    let fetched = storage
        .get_payment_by_id("htlc_waiting".to_string())
        .await
        .unwrap();
    let Some(PaymentDetails::Lightning { htlc_details, .. }) = &fetched.details else {
        panic!("Expected Lightning payment details");
    };
    assert_eq!(htlc_details.status, SparkHtlcStatus::WaitingForPreimage);
    assert_eq!(htlc_details.expiry_time, 1_700_000_000);

    let fetched = storage
        .get_payment_by_id("regular_ln".to_string())
        .await
        .unwrap();
    let Some(PaymentDetails::Lightning { htlc_details, .. }) = &fetched.details else {
        panic!("Expected Lightning payment details");
    };
    assert_eq!(htlc_details.status, SparkHtlcStatus::PreimageShared);

    // Filter: htlc_status = WaitingForPreimage → only WaitingForPreimage Lightning payments
    let waiting = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Lightning {
                htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].id, "htlc_waiting");

    // Filter: htlc_status = PreimageShared → PreimageShared Lightning payments
    let claimed = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Lightning {
                htlc_status: Some(vec![SparkHtlcStatus::PreimageShared]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(claimed.len(), 2);
    assert!(claimed.iter().any(|p| p.id == "htlc_claimed"));
    assert!(claimed.iter().any(|p| p.id == "regular_ln"));

    // Filter: htlc_status = [WaitingForPreimage, PreimageShared] → all Lightning payments
    let all_htlc = storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Lightning {
                htlc_status: Some(vec![
                    SparkHtlcStatus::WaitingForPreimage,
                    SparkHtlcStatus::PreimageShared,
                ]),
                conversion_filter: None,
            }]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all_htlc.len(), 3);
    assert!(all_htlc.iter().any(|p| p.id == "htlc_waiting"));
    assert!(all_htlc.iter().any(|p| p.id == "htlc_claimed"));
    assert!(all_htlc.iter().any(|p| p.id == "regular_ln"));

    // Filter: no htlc_status, or an empty list → all Lightning payments, no others
    for htlc_status in [None, Some(vec![])] {
        let lightning = storage
            .list_payments(StorageListPaymentsRequest {
                payment_details_filter: Some(vec![crate::StoragePaymentDetailsFilter::Lightning {
                    htlc_status: htlc_status.clone(),
                    conversion_filter: None,
                }]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(lightning.len(), 3, "htlc_status: {htlc_status:?}");
        assert!(lightning.iter().all(|p| p.id != "spark_1"));
    }
}

#[allow(clippy::too_many_lines)]
pub async fn test_contacts_crud(storage: Box<dyn Storage>) {
    use crate::{Contact, ListContactsRequest, StorageError};

    // Test insert
    let c1 = Contact {
        id: "c1".to_string(),
        name: "Alice".to_string(),
        payment_identifier: "alice@example.com".to_string(),
        created_at: 1000,
        updated_at: 1000,
    };
    storage.insert_contact(c1.clone()).await.unwrap();

    // Test get_contact
    let fetched = storage.get_contact("c1".to_string()).await.unwrap();
    assert_eq!(fetched.id, "c1");
    assert_eq!(fetched.name, "Alice");
    assert_eq!(fetched.payment_identifier, "alice@example.com");
    assert_eq!(fetched.created_at, 1000);
    assert_eq!(fetched.updated_at, 1000);

    // Test get_contact not found
    assert!(matches!(
        storage.get_contact("nonexistent".to_string()).await,
        Err(StorageError::NotFound)
    ));

    // Test list
    let contacts = storage
        .list_contacts(ListContactsRequest::default())
        .await
        .unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].name, "Alice");

    // Test upsert - preserves created_at from existing row
    let to_update = Contact {
        id: "c1".to_string(),
        name: "Alice B".to_string(),
        payment_identifier: "alice@example.com".to_string(),
        created_at: 0, // Should be ignored by ON CONFLICT
        updated_at: 2000,
    };
    storage.insert_contact(to_update).await.unwrap();
    let updated = storage.get_contact("c1".to_string()).await.unwrap();
    assert_eq!(updated.name, "Alice B");
    assert_eq!(updated.created_at, 1000); // Verify created_at preserved

    // Test delete
    storage.delete_contact("c1".to_string()).await.unwrap();
    let contacts = storage
        .list_contacts(ListContactsRequest::default())
        .await
        .unwrap();
    assert!(contacts.is_empty());

    // Test duplicate (name, payment_identifier) with different id — allowed at storage layer
    let c2 = Contact {
        id: "c2".to_string(),
        name: "Bob".to_string(),
        payment_identifier: "bob@example.com".to_string(),
        created_at: 1000,
        updated_at: 1000,
    };
    storage.insert_contact(c2).await.unwrap();
    let c3 = Contact {
        id: "c3".to_string(),
        name: "Bob".to_string(),
        payment_identifier: "bob@example.com".to_string(),
        created_at: 1000,
        updated_at: 1000,
    };
    storage.insert_contact(c3).await.unwrap();

    // Test upsert to duplicate (name, payment_identifier) — allowed at storage layer
    let c4 = Contact {
        id: "c4".to_string(),
        name: "Carol".to_string(),
        payment_identifier: "carol@example.com".to_string(),
        created_at: 1000,
        updated_at: 1000,
    };
    storage.insert_contact(c4).await.unwrap();
    let c4_dup = Contact {
        id: "c4".to_string(),
        name: "Bob".to_string(),
        payment_identifier: "bob@example.com".to_string(),
        created_at: 0,
        updated_at: 2000,
    };
    storage.insert_contact(c4_dup).await.unwrap();

    // Test pagination
    storage.delete_contact("c2".to_string()).await.unwrap();
    storage.delete_contact("c3".to_string()).await.unwrap();
    storage.delete_contact("c4".to_string()).await.unwrap();
    for i in 0..5 {
        let c = Contact {
            id: format!("p{i}"),
            name: format!("User{i}"),
            payment_identifier: format!("u{i}@example.com"),
            created_at: 1000,
            updated_at: 1000,
        };
        storage.insert_contact(c).await.unwrap();
    }
    let page1 = storage
        .list_contacts(ListContactsRequest {
            offset: Some(0),
            limit: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(page1.len(), 2);
    let page2 = storage
        .list_contacts(ListContactsRequest {
            offset: Some(2),
            limit: Some(2),
        })
        .await
        .unwrap();
    assert_eq!(page2.len(), 2);
    assert_ne!(page1[0].id, page2[0].id);
}

/// Contacts that share a name are ordered by id, the same way on every page,
/// so paging lists each contact exactly once.
pub async fn test_paged_contacts_with_tied_names(storage: Box<dyn Storage>) {
    use crate::{Contact, ListContactsRequest};

    // Stored out of id order, so an order that falls back to storage order shows.
    let stored = [
        ("tie_3", "Bob"),
        ("tie_carol", "Carol"),
        ("tie_0", "Bob"),
        ("tie_4", "Bob"),
        ("tie_alice", "Alice"),
        ("tie_1", "Bob"),
        ("tie_2", "Bob"),
    ];
    for (id, name) in stored {
        storage
            .insert_contact(Contact {
                id: id.to_string(),
                name: name.to_string(),
                payment_identifier: format!("{id}@example.com"),
                created_at: 1000,
                updated_at: 1000,
            })
            .await
            .unwrap();
    }

    let mut listed = Vec::new();
    for offset in [0, 3, 6] {
        let page = storage
            .list_contacts(ListContactsRequest {
                offset: Some(offset),
                limit: Some(3),
            })
            .await
            .unwrap();
        listed.extend(page.into_iter().map(|c| c.id));
    }
    assert_eq!(
        listed,
        [
            "tie_alice",
            "tie_0",
            "tie_1",
            "tie_2",
            "tie_3",
            "tie_4",
            "tie_carol"
        ]
    );
}

/// Storage-layer CRUD for cross-chain swap rows. Exercises the opaque
/// [`StoredCrossChainSwap`] shape; the encrypt/lift logic is each adapter's
/// job and is tested there.
pub async fn test_cross_chain_swaps_crud(storage: Box<dyn Storage>) {
    use crate::persist::StoredCrossChainSwap;

    let make =
        |provider: &str, id: &str, is_terminal: bool, updated_at: u64| StoredCrossChainSwap {
            provider: provider.to_string(),
            id: id.to_string(),
            is_terminal,
            updated_at,
            data: format!(r#"{{"id":"{id}","status":"Created","extra":1}}"#),
            secrets: format!("c2VjcmV0-{provider}-{id}"),
        };

    storage
        .set_cross_chain_swap(make("boltz", "s1", false, 1000))
        .await
        .unwrap();
    let fetched = storage
        .get_cross_chain_swap("boltz".to_string(), "s1".to_string())
        .await
        .unwrap()
        .expect("s1 present");
    assert_eq!(fetched.provider, "boltz");
    assert_eq!(fetched.id, "s1");
    assert!(!fetched.is_terminal);
    assert_eq!(fetched.updated_at, 1000);
    assert_eq!(fetched.data, r#"{"id":"s1","status":"Created","extra":1}"#);
    assert_eq!(fetched.secrets, "c2VjcmV0-boltz-s1");

    // Missing (provider, id) returns None (not an error).
    assert!(
        storage
            .get_cross_chain_swap("boltz".to_string(), "nope".to_string())
            .await
            .unwrap()
            .is_none()
    );

    // Upsert overwrites every mutable column.
    storage
        .set_cross_chain_swap(make("boltz", "s1", true, 2000))
        .await
        .unwrap();
    let updated = storage
        .get_cross_chain_swap("boltz".to_string(), "s1".to_string())
        .await
        .unwrap()
        .expect("s1 still present");
    assert!(updated.is_terminal);
    assert_eq!(updated.updated_at, 2000);

    // list_active filters out terminal rows for the given provider.
    storage
        .set_cross_chain_swap(make("boltz", "s2", false, 1500))
        .await
        .unwrap();
    storage
        .set_cross_chain_swap(make("boltz", "s3", true, 1500))
        .await
        .unwrap();
    let mut active = storage
        .list_active_cross_chain_swaps("boltz".to_string())
        .await
        .unwrap();
    active.sort_by(|a, b| a.id.cmp(&b.id));
    let active_ids: Vec<_> = active.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(active_ids, vec!["s2"], "only non-terminal rows are active");

    let s3 = storage
        .get_cross_chain_swap("boltz".to_string(), "s3".to_string())
        .await
        .unwrap()
        .expect("terminal row retained");
    assert!(s3.is_terminal);

    // Composite primary key: same id under a different provider is a distinct
    // row, not a collision.
    storage
        .set_cross_chain_swap(make("orchestra", "s1", false, 3000))
        .await
        .unwrap();
    let boltz_s1 = storage
        .get_cross_chain_swap("boltz".to_string(), "s1".to_string())
        .await
        .unwrap()
        .expect("boltz/s1 still present");
    assert!(boltz_s1.is_terminal, "boltz/s1 unchanged by orchestra/s1");
    assert_eq!(boltz_s1.updated_at, 2000);
    let orchestra_s1 = storage
        .get_cross_chain_swap("orchestra".to_string(), "s1".to_string())
        .await
        .unwrap()
        .expect("orchestra/s1 present");
    assert!(!orchestra_s1.is_terminal);
    assert_eq!(orchestra_s1.updated_at, 3000);

    // list_active is provider-scoped: a non-terminal orchestra row does not
    // appear in the boltz list, and vice versa.
    let boltz_active = storage
        .list_active_cross_chain_swaps("boltz".to_string())
        .await
        .unwrap();
    let boltz_ids: Vec<_> = boltz_active.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(boltz_ids, vec!["s2"]);
    let orchestra_active = storage
        .list_active_cross_chain_swaps("orchestra".to_string())
        .await
        .unwrap();
    let orchestra_ids: Vec<_> = orchestra_active.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(orchestra_ids, vec!["s1"]);
}

/// Tests that `conversion_status` in `PaymentMetadata` is correctly persisted and
/// read back as `conversion_details` on the `Payment`. Also verifies COALESCE
/// behavior preserves it across partial metadata updates, and that all
/// `ConversionStatus` variants round-trip correctly.
#[allow(clippy::too_many_lines)]
pub async fn test_conversion_status_persistence(storage: Box<dyn Storage>) {
    // Helper: create a simple Spark payment
    let make_payment = |id: &str| Payment {
        id: id.to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 1000,
        fees: 10,
        timestamp: 1_700_000_000,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        }),
        conversion_details: None,
    };

    // --- Test 1: All ConversionStatus variants round-trip ---
    let variants = vec![
        ("cs_pending", crate::ConversionStatus::Pending),
        ("cs_completed", crate::ConversionStatus::Completed),
        ("cs_failed", crate::ConversionStatus::Failed),
        ("cs_refund_needed", crate::ConversionStatus::RefundNeeded),
        ("cs_refunded", crate::ConversionStatus::Refunded),
    ];

    for (id, status) in &variants {
        let payment = make_payment(id);
        storage.apply_payment_update(payment).await.unwrap();

        let metadata = PaymentMetadata {
            conversion_status: Some(status.clone()),
            ..Default::default()
        };
        storage
            .insert_payment_metadata(id.to_string(), metadata)
            .await
            .unwrap();

        let fetched = storage.get_payment_by_id(id.to_string()).await.unwrap();
        assert!(
            fetched.conversion_details.is_some(),
            "conversion_details should be set for payment {id}"
        );
        assert_eq!(
            fetched.conversion_details.as_ref().unwrap().status,
            *status,
            "conversion_status mismatch for payment {id}"
        );
        // Conversions are not populated at storage layer (rebuilt on retrieval)
        assert!(
            fetched
                .conversion_details
                .as_ref()
                .unwrap()
                .conversions
                .is_empty()
        );
    }

    // --- Test 2: Payment without conversion_status has no conversion_details ---
    let no_status_payment = make_payment("cs_none");
    storage
        .apply_payment_update(no_status_payment)
        .await
        .unwrap();

    let fetched = storage
        .get_payment_by_id("cs_none".to_string())
        .await
        .unwrap();
    assert!(
        fetched.conversion_details.is_none(),
        "conversion_details should be None when no conversion_status is set"
    );

    // --- Test 3: COALESCE — conversion_status preserved across partial metadata updates ---
    let coalesce_payment = make_payment("cs_coalesce");
    storage
        .apply_payment_update(coalesce_payment)
        .await
        .unwrap();

    // Set conversion_status
    let metadata1 = PaymentMetadata {
        conversion_status: Some(crate::ConversionStatus::Pending),
        ..Default::default()
    };
    storage
        .insert_payment_metadata("cs_coalesce".to_string(), metadata1)
        .await
        .unwrap();

    // Update with unrelated field only (conversion_status is None in this update)
    let metadata2 = PaymentMetadata {
        lnurl_description: Some("test description".to_string()),
        ..Default::default()
    };
    storage
        .insert_payment_metadata("cs_coalesce".to_string(), metadata2)
        .await
        .unwrap();

    let fetched = storage
        .get_payment_by_id("cs_coalesce".to_string())
        .await
        .unwrap();
    assert!(
        fetched.conversion_details.is_some(),
        "conversion_status should be preserved after partial metadata update"
    );
    assert_eq!(
        fetched.conversion_details.as_ref().unwrap().status,
        crate::ConversionStatus::Pending
    );

    // --- Test 4: conversion_status can be updated to a new value ---
    let metadata3 = PaymentMetadata {
        conversion_status: Some(crate::ConversionStatus::Completed),
        ..Default::default()
    };
    storage
        .insert_payment_metadata("cs_coalesce".to_string(), metadata3)
        .await
        .unwrap();

    let fetched = storage
        .get_payment_by_id("cs_coalesce".to_string())
        .await
        .unwrap();
    assert_eq!(
        fetched.conversion_details.as_ref().unwrap().status,
        crate::ConversionStatus::Completed,
        "conversion_status should be updated to Completed"
    );

    // --- Test 5: listing filters on conversion_status ---
    let listed = |statuses: Vec<crate::ConversionStatus>| {
        let storage = &storage;
        async move {
            let mut ids: Vec<String> = storage
                .list_payments(StorageListPaymentsRequest {
                    conversion_status_filter: Some(statuses),
                    ..Default::default()
                })
                .await
                .unwrap()
                .into_iter()
                .map(|p| p.id)
                .collect();
            ids.sort();
            ids
        }
    };
    assert_eq!(
        listed(vec![crate::ConversionStatus::Pending]).await,
        vec!["cs_pending"]
    );
    assert_eq!(
        listed(vec![
            crate::ConversionStatus::Completed,
            crate::ConversionStatus::RefundNeeded,
        ])
        .await,
        vec!["cs_coalesce", "cs_completed", "cs_refund_needed"]
    );
}

fn boltz_conversion_info(
    swap_id: &str,
    status: crate::ConversionStatus,
    estimated_out: u128,
    delivered_amount: Option<u128>,
    bridge_ref: Option<String>,
) -> crate::ConversionInfo {
    crate::ConversionInfo::Boltz {
        swap_id: swap_id.to_string(),
        chain: "arbitrum".to_string(),
        chain_id: None,
        asset: "USDT".to_string(),
        recipient_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".to_string(),
        invoice: "lnbc1000n1pexample".to_string(),
        invoice_amount_sats: 100_000,
        asset_amount_in: Some(71_500_000),
        estimated_out,
        delivered_amount,
        bridge_ref,
        status,
        fee_amount: Some(500_000),
        service_fee_amount: Some(1_500),
        service_fee_asset: None,
        max_slippage_bps: 100,
        quote_degraded: false,
        asset_decimals: 6,
        asset_contract: None,
    }
}

fn boltz_payment(id: &str) -> Payment {
    // Boltz reverse swaps pay a BOLT11 hold invoice, so the source-side
    // Payment row is Lightning-flavored. Test coverage must reflect this —
    // using Spark details here masked the listener bug that shipped in the
    // Boltz cross-chain provider rollout.
    Payment {
        id: id.to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 100_000,
        fees: 0,
        timestamp: 6000,
        method: PaymentMethod::Lightning,
        details: Some(PaymentDetails::Lightning {
            description: Some("Boltz hold invoice".to_string()),
            invoice: "lnbc1000n1pexample".to_string(),
            destination_pubkey: "02boltznode".to_string(),
            htlc_details: test_lightning_htlc("deadbeefcafebabe"),
            lnurl_pay_info: None,
            lnurl_withdraw_info: None,
            lnurl_receive_metadata: None,
            conversion_info: None,
        }),
        conversion_details: None,
    }
}

pub async fn test_insert_boltz_conversion_info(storage: Box<dyn Storage>) {
    let metadata = PaymentMetadata {
        conversion_info: Some(boltz_conversion_info(
            "boltz_swap_pending",
            crate::ConversionStatus::Pending,
            71_000_000,
            None,
            None,
        )),
        ..Default::default()
    };
    let payment = boltz_payment("boltz_pending_payment");
    storage.apply_payment_update(payment).await.unwrap();
    storage
        .insert_payment_metadata("boltz_pending_payment".to_string(), metadata)
        .await
        .unwrap();

    let fetched = storage
        .get_payment_by_id("boltz_pending_payment".to_string())
        .await
        .unwrap();

    let Some(PaymentDetails::Lightning {
        conversion_info:
            Some(crate::ConversionInfo::Boltz {
                swap_id,
                chain,
                asset,
                recipient_address,
                invoice_amount_sats,
                estimated_out,
                delivered_amount,
                bridge_ref,
                status,
                fee_amount,
                service_fee_amount,
                max_slippage_bps,
                quote_degraded,
                ..
            }),
        ..
    }) = fetched.details
    else {
        panic!("expected Boltz ConversionInfo on Lightning details after insert");
    };
    assert_eq!(swap_id, "boltz_swap_pending");
    assert_eq!(chain, "arbitrum");
    assert_eq!(asset, "USDT");
    assert_eq!(
        recipient_address,
        "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"
    );
    assert_eq!(invoice_amount_sats, 100_000);
    assert_eq!(estimated_out, 71_000_000);
    assert_eq!(delivered_amount, None);
    assert_eq!(bridge_ref, None);
    assert_eq!(status, crate::ConversionStatus::Pending);
    assert_eq!(fee_amount, Some(500_000));
    assert_eq!(service_fee_amount, Some(1_500));
    assert_eq!(max_slippage_bps, 100);
    assert!(!quote_degraded);
    assert!(fetched.conversion_details.is_none());
}

pub async fn test_update_boltz_status_to_completed(storage: Box<dyn Storage>) {
    // Insert a pending Boltz payment with no delivered amount / lz guid yet.
    let pending_metadata = PaymentMetadata {
        conversion_info: Some(boltz_conversion_info(
            "boltz_swap_terminal",
            crate::ConversionStatus::Pending,
            71_000_000,
            None,
            None,
        )),
        ..Default::default()
    };
    let payment = boltz_payment("boltz_terminal_payment");
    storage.apply_payment_update(payment).await.unwrap();
    storage
        .insert_payment_metadata("boltz_terminal_payment".to_string(), pending_metadata)
        .await
        .unwrap();

    // Simulate the event listener transitioning the swap to Completed and
    // populating delivered_amount + bridge_ref from the claim receipt.
    // estimated_out must stay frozen at the prepare-time value.
    let completed_metadata = PaymentMetadata {
        conversion_info: Some(boltz_conversion_info(
            "boltz_swap_terminal",
            crate::ConversionStatus::Completed,
            71_000_000,
            Some(70_900_000),
            Some("0xabc123".to_string()),
        )),
        ..Default::default()
    };
    storage
        .insert_payment_metadata("boltz_terminal_payment".to_string(), completed_metadata)
        .await
        .unwrap();

    let fetched = storage
        .get_payment_by_id("boltz_terminal_payment".to_string())
        .await
        .unwrap();
    let Some(PaymentDetails::Lightning {
        conversion_info:
            Some(crate::ConversionInfo::Boltz {
                status,
                estimated_out,
                delivered_amount,
                bridge_ref,
                ..
            }),
        ..
    }) = fetched.details
    else {
        panic!("expected Boltz ConversionInfo on Lightning details after update");
    };
    assert_eq!(status, crate::ConversionStatus::Completed);
    // Regression guard: estimated_out is frozen at prepare time, never
    // overwritten by the event listener.
    assert_eq!(estimated_out, 71_000_000);
    assert_eq!(delivered_amount, Some(70_900_000));
    assert_eq!(bridge_ref, Some("0xabc123".to_string()));
    assert!(fetched.conversion_details.is_none());
}

#[allow(clippy::too_many_lines)]
pub async fn test_leaf_recoveries(storage: Box<dyn Storage>) {
    let update = |leaf_id: &str| UpdateLeafRecovery {
        leaf_id: leaf_id.to_string(),
        ..Default::default()
    };
    let transaction = |txid: &str, block_height| ChainTransaction {
        txid: txid.to_string(),
        block_height,
    };
    let output = |txid: &str, vout, block_height| StoredWatchtowerExitOutput {
        txid: txid.to_string(),
        vout,
        amount_sats: 5_000_000_000,
        script_pubkey: "5120aa".to_string(),
        block_height,
    };
    let recovery = |txid: &str, output_amount_sats| WatchtowerExitRecovery {
        txid: txid.to_string(),
        transaction_hex: format!("hex-of-{txid}"),
        output_amount_sats,
    };
    let stored = |leaf_recoveries: Vec<LeafRecovery>, leaf_id: &str| {
        leaf_recoveries
            .into_iter()
            .find(|leaf| leaf.leaf_id == leaf_id)
            .unwrap()
    };

    assert!(storage.list_leaf_recoveries().await.unwrap().is_empty());

    // For an update with no part set, the storage stores the leaf alone, and
    // only once.
    storage
        .update_leaf_recovery(update("leaf_b"))
        .await
        .unwrap();
    storage
        .update_leaf_recovery(update("leaf_b"))
        .await
        .unwrap();
    assert_eq!(
        storage.list_leaf_recoveries().await.unwrap(),
        vec![LeafRecovery {
            leaf_id: "leaf_b".to_string(),
            chain_checked_at: None,
            watchtower_exit_output: None,
            watchtower_exit_recoveries: Vec::new(),
            watchtower_exit_spend: None,
            unilateral_exit_sweep: None,
        }]
    );

    // The storage keeps the later check time, and compares the times as numbers.
    for (given, expected) in [(200, 200), (100, 200), (1_000, 1_000), (999, 1_000)] {
        storage
            .update_leaf_recovery(UpdateLeafRecovery {
                chain_checked_at: Some(given),
                ..update("leaf_b")
            })
            .await
            .unwrap();
        let leaf = stored(storage.list_leaf_recoveries().await.unwrap(), "leaf_b");
        assert_eq!(leaf.chain_checked_at, Some(expected));
    }

    // The storage stores each part on its own, and keeps what it holds for an
    // unset part.
    storage
        .update_leaf_recovery(UpdateLeafRecovery {
            watchtower_exit_output: Some(output("direct_tx", 1, 100)),
            ..update("leaf_b")
        })
        .await
        .unwrap();
    storage
        .update_leaf_recovery(UpdateLeafRecovery {
            watchtower_exit_recovery: Some(recovery("recovery_b", 4_999_999_000)),
            ..update("leaf_b")
        })
        .await
        .unwrap();
    storage
        .update_leaf_recovery(UpdateLeafRecovery {
            watchtower_exit_recovery: Some(recovery("recovery_a", 9_200)),
            watchtower_exit_spend: Some(transaction("recovery_a", 101)),
            ..update("leaf_b")
        })
        .await
        .unwrap();
    let leaf = stored(storage.list_leaf_recoveries().await.unwrap(), "leaf_b");
    assert_eq!(leaf.chain_checked_at, Some(1_000));
    assert_eq!(
        leaf.watchtower_exit_output,
        Some(output("direct_tx", 1, 100))
    );
    assert_eq!(
        leaf.watchtower_exit_recoveries,
        vec![
            recovery("recovery_a", 9_200),
            recovery("recovery_b", 4_999_999_000)
        ],
        "recoveries are listed by txid"
    );
    assert_eq!(
        leaf.watchtower_exit_spend,
        Some(transaction("recovery_a", 101))
    );
    assert_eq!(leaf.unilateral_exit_sweep, None);

    // The storage keeps a recovery it already holds under that txid as it is.
    storage
        .update_leaf_recovery(UpdateLeafRecovery {
            watchtower_exit_recovery: Some(WatchtowerExitRecovery {
                transaction_hex: "another".to_string(),
                ..recovery("recovery_a", 1)
            }),
            ..update("leaf_b")
        })
        .await
        .unwrap();
    let leaf = stored(storage.list_leaf_recoveries().await.unwrap(), "leaf_b");
    assert_eq!(
        leaf.watchtower_exit_recoveries,
        vec![
            recovery("recovery_a", 9_200),
            recovery("recovery_b", 4_999_999_000)
        ]
    );

    // The storage replaces the block height of a txid with the one given again,
    // wherever the txid is used.
    storage
        .update_leaf_recovery(UpdateLeafRecovery {
            watchtower_exit_output: Some(output("direct_tx", 1, 102)),
            watchtower_exit_spend: Some(transaction("recovery_a", 103)),
            ..update("leaf_b")
        })
        .await
        .unwrap();
    let leaf = stored(storage.list_leaf_recoveries().await.unwrap(), "leaf_b");
    assert_eq!(
        leaf.watchtower_exit_output,
        Some(output("direct_tx", 1, 102))
    );
    assert_eq!(
        leaf.watchtower_exit_spend,
        Some(transaction("recovery_a", 103))
    );
    assert_eq!(
        leaf.watchtower_exit_recoveries.len(),
        2,
        "the same output keeps what was built on it"
    );

    // Two leaves with the same sweep share its block height.
    for leaf_id in ["leaf_a", "leaf_b"] {
        storage
            .update_leaf_recovery(UpdateLeafRecovery {
                unilateral_exit_sweep: Some(transaction("sweep", 110)),
                ..update(leaf_id)
            })
            .await
            .unwrap();
    }
    storage
        .update_leaf_recovery(UpdateLeafRecovery {
            unilateral_exit_sweep: Some(transaction("sweep", 111)),
            ..update("leaf_a")
        })
        .await
        .unwrap();
    let leaf_recoveries = storage.list_leaf_recoveries().await.unwrap();
    assert_eq!(
        leaf_recoveries
            .iter()
            .map(|leaf| leaf.leaf_id.as_str())
            .collect::<Vec<_>>(),
        vec!["leaf_a", "leaf_b"],
        "leaf recoveries are listed by leaf id"
    );
    for leaf in &leaf_recoveries {
        assert_eq!(leaf.unilateral_exit_sweep, Some(transaction("sweep", 111)));
    }
    assert_eq!(
        stored(leaf_recoveries, "leaf_a").watchtower_exit_output,
        None
    );

    // For an output at another vout or txid, the storage removes the recoveries
    // and the spend of the replaced one, and stores a new recovery in the same
    // write.
    for (replacement, kept) in [
        (output("direct_tx", 0, 102), "recovery_c"),
        (output("another_direct_tx", 0, 104), "recovery_d"),
    ] {
        storage
            .update_leaf_recovery(UpdateLeafRecovery {
                watchtower_exit_spend: Some(transaction("recovery_a", 103)),
                ..update("leaf_b")
            })
            .await
            .unwrap();
        storage
            .update_leaf_recovery(UpdateLeafRecovery {
                watchtower_exit_output: Some(replacement.clone()),
                watchtower_exit_recovery: Some(recovery(kept, 8_000)),
                ..update("leaf_b")
            })
            .await
            .unwrap();
        let leaf = stored(storage.list_leaf_recoveries().await.unwrap(), "leaf_b");
        assert_eq!(leaf.watchtower_exit_output, Some(replacement));
        assert_eq!(leaf.watchtower_exit_recoveries, vec![recovery(kept, 8_000)]);
        assert_eq!(leaf.watchtower_exit_spend, None);
        assert_eq!(leaf.unilateral_exit_sweep, Some(transaction("sweep", 111)));
    }
}
