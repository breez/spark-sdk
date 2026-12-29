use super::*;
use crate::session_store::tests as shared_tests;
use macros::async_test_all;

#[async_test_all]
async fn test_get_session_not_found() {
    shared_tests::test_get_session_not_found(&InMemorySessionStore::default()).await;
}

#[async_test_all]
async fn test_set_and_get() {
    shared_tests::test_set_and_get(&InMemorySessionStore::default()).await;
}

#[async_test_all]
async fn test_overwrite_session() {
    shared_tests::test_overwrite_session(&InMemorySessionStore::default()).await;
}

#[async_test_all]
async fn test_sessions_are_isolated_by_key() {
    shared_tests::test_sessions_are_isolated_by_key(&InMemorySessionStore::default()).await;
}

#[async_test_all]
async fn test_get_after_unrelated_set() {
    shared_tests::test_get_after_unrelated_set(&InMemorySessionStore::default()).await;
}

#[async_test_all]
async fn test_refresh_token_round_trip() {
    shared_tests::test_refresh_token_round_trip(&InMemorySessionStore::default()).await;
}

#[async_test_all]
async fn test_overwrite_clears_refresh_token() {
    shared_tests::test_overwrite_clears_refresh_token(&InMemorySessionStore::default()).await;
}
