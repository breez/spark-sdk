use super::shared_tests;
use crate::test_support::test_db;

#[tokio::test]
async fn invoice_paid_enqueues_zap_when_preimage_already_stored() {
    let db = test_db().await;
    shared_tests::invoice_paid_enqueues_zap_when_preimage_already_stored(&db).await;
}

#[tokio::test]
async fn invoice_paid_keeps_the_fee_out_of_the_amount_received() {
    let db = test_db().await;
    shared_tests::invoice_paid_keeps_the_fee_out_of_the_amount_received(&db).await;
}

#[tokio::test]
async fn create_invoice_records_the_address_it_was_requested_for() {
    let db = test_db().await;
    shared_tests::create_invoice_records_the_address_it_was_requested_for(&db).await;
}

#[tokio::test]
async fn get_or_create_setting_returns_default_on_first_call() {
    let db = test_db().await;
    shared_tests::get_or_create_setting_returns_default_on_first_call(&db).await;
}

#[tokio::test]
async fn get_or_create_setting_returns_existing_on_subsequent_calls() {
    let db = test_db().await;
    shared_tests::get_or_create_setting_returns_existing_on_subsequent_calls(&db).await;
}
