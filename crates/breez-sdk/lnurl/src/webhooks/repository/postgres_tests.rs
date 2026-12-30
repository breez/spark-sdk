use super::shared_tests;
use crate::test_support::test_db;

#[tokio::test]
async fn webhook_delivery_success_marks_succeeded() {
    let (_pg, db) = test_db().await;
    shared_tests::webhook_delivery_success_marks_succeeded(&db).await;
}

#[tokio::test]
async fn webhook_delivery_failure_schedules_retry() {
    let (_pg, db) = test_db().await;
    shared_tests::webhook_delivery_failure_schedules_retry(&db).await;
}

#[tokio::test]
async fn delete_webhook_deliveries_older_than_removes_old() {
    let (_pg, db) = test_db().await;
    shared_tests::delete_webhook_deliveries_older_than_removes_old(&db).await;
}
