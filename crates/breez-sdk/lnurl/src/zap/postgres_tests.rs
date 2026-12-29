use super::shared_tests;
use crate::test_support::test_db;

#[tokio::test]
async fn take_pending_zap_receipts_claims_items() {
    let (_pg, db) = test_db().await;
    shared_tests::take_pending_zap_receipts_claims_items(&db).await;
}

#[tokio::test]
async fn take_pending_zap_receipts_respects_next_retry_at() {
    let (_pg, db) = test_db().await;
    shared_tests::take_pending_zap_receipts_respects_next_retry_at(&db).await;
}

#[tokio::test]
async fn take_pending_zap_receipts_respects_limit() {
    let (_pg, db) = test_db().await;
    shared_tests::take_pending_zap_receipts_respects_limit(&db).await;
}
