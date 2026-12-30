use super::shared_tests;
use crate::test_support::test_db;

#[tokio::test]
async fn enqueue_webhooks_creates_delivery() {
    let (_pg, db) = test_db().await;
    shared_tests::enqueue_webhooks_creates_delivery(&db).await;
}

#[tokio::test]
async fn enqueue_webhooks_names_the_address_that_was_paid() {
    let (_pg, db) = test_db().await;
    shared_tests::enqueue_webhooks_names_the_address_that_was_paid(&db).await;
}

#[tokio::test]
async fn enqueue_webhooks_skips_invoice_without_domain() {
    let (_pg, db) = test_db().await;
    shared_tests::enqueue_webhooks_skips_invoice_without_domain(&db).await;
}

#[tokio::test]
async fn enqueue_webhooks_is_idempotent() {
    let (_pg, db) = test_db().await;
    shared_tests::enqueue_webhooks_is_idempotent(&db).await;
}
