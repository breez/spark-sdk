use std::path::PathBuf;

use super::tests::*; // sample_data
use super::*;
use crate::persist::sqlite::SqliteStorage;

fn temp_dir(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "breez-orchestra-storage-test-{}-{}",
        name,
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn make_adapter() -> OrchestraStorageAdapter {
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&temp_dir("adapter")).unwrap());
    OrchestraStorageAdapter::new(storage)
}

fn stored_row_for(data: &OrchestraSwapData) -> StoredCrossChainSwap {
    StoredCrossChainSwap {
        provider: PROVIDER_TAG_ORCHESTRA.to_string(),
        id: data.quote_id.clone(),
        is_terminal: false,
        updated_at: 0,
        data: serde_json::to_string(data).unwrap(),
        secrets: String::new(),
    }
}

/// Mid-flight write: populates `order_id` + `read_token`, preserves
/// the rest of `data`, keeps the row non-terminal.
#[tokio::test]
async fn attach_order_handle_persists_handle_and_keeps_row_active() {
    let adapter = make_adapter();
    let initial_data = sample_data();
    adapter
        .storage
        .set_cross_chain_swap(stored_row_for(&initial_data))
        .await
        .unwrap();

    let row = adapter
        .storage
        .get_cross_chain_swap(
            PROVIDER_TAG_ORCHESTRA.to_string(),
            initial_data.quote_id.clone(),
        )
        .await
        .unwrap()
        .expect("seeded row");

    adapter
        .attach_order_handle(
            row,
            initial_data.clone(),
            "ord_xyz".to_string(),
            Some("rt_xyz".to_string()),
        )
        .await
        .unwrap();

    let after_row = adapter
        .storage
        .get_cross_chain_swap(
            PROVIDER_TAG_ORCHESTRA.to_string(),
            initial_data.quote_id.clone(),
        )
        .await
        .unwrap()
        .expect("row still present");
    assert!(!after_row.is_terminal, "still active until terminal poll");

    let after: OrchestraSwapData = serde_json::from_str(&after_row.data).unwrap();
    assert_eq!(after.order_id.as_deref(), Some("ord_xyz"));
    assert_eq!(after.read_token.as_deref(), Some("rt_xyz"));
    // Every other field stays exactly as written at quote time.
    assert_eq!(after.quote_id, initial_data.quote_id);
    assert_eq!(after.recipient_address, initial_data.recipient_address);
    assert_eq!(after.amount_in, initial_data.amount_in);
    assert_eq!(after.expected_amount_out, initial_data.expected_amount_out);
    assert_eq!(after.fee_amount, initial_data.fee_amount);
}

/// `list_active` returns non-terminal rows only.
#[tokio::test]
async fn list_active_returns_only_non_terminal_rows() {
    let adapter = make_adapter();
    let row_data = sample_data();
    adapter
        .storage
        .set_cross_chain_swap(stored_row_for(&row_data))
        .await
        .unwrap();

    let active = adapter.list_active().await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].1.quote_id, "q_abc");
}

/// `mark_terminal` flips `is_terminal` and drops the row from the next
/// `list_active`.
#[tokio::test]
async fn mark_terminal_flips_flag_and_drops_from_active_list() {
    let adapter = make_adapter();
    let data = sample_data();
    adapter
        .storage
        .set_cross_chain_swap(stored_row_for(&data))
        .await
        .unwrap();
    let row = adapter
        .storage
        .get_cross_chain_swap(PROVIDER_TAG_ORCHESTRA.to_string(), data.quote_id.clone())
        .await
        .unwrap()
        .unwrap();
    adapter.mark_terminal(row).await.unwrap();

    let after = adapter
        .storage
        .get_cross_chain_swap(PROVIDER_TAG_ORCHESTRA.to_string(), data.quote_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(after.is_terminal);

    let active = adapter.list_active().await.unwrap();
    assert!(active.is_empty());
}

/// `close_with` writes the data and closes the row in one update.
#[tokio::test]
async fn close_with_writes_the_data_and_closes_the_row() {
    let adapter = make_adapter();
    let mut data = sample_data();
    adapter.upsert(&data).await.unwrap();
    let (row, _) = adapter.list_active().await.unwrap().remove(0);

    data.failure = Some(sample_failure());
    adapter.close_with(row, &data).await.unwrap();

    let after = adapter
        .storage
        .get_cross_chain_swap(PROVIDER_TAG_ORCHESTRA.to_string(), data.quote_id.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(after.is_terminal);
    let stored: OrchestraSwapData = serde_json::from_str(&after.data).unwrap();
    assert_eq!(stored.failure, Some(sample_failure()));
    assert!(adapter.list_active().await.unwrap().is_empty());
}
