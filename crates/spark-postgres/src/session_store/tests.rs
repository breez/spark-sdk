use super::*;
use spark_wallet::session_store_tests as shared_tests;
use testcontainers::{ContainerAsync, runners::AsyncRunner};
use testcontainers_modules::postgres::Postgres;

/// Fixed 33-byte test identity. Tests run in their own ephemeral container,
/// so a single shared identity is fine: the schema still gets exercised.
const TEST_IDENTITY: [u8; 33] = [
    0x02, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
    0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    0x20,
];

struct PostgresSessionStoreTestFixture {
    store: PostgresSessionStore,
    #[allow(dead_code)]
    container: ContainerAsync<Postgres>,
}

impl PostgresSessionStoreTestFixture {
    async fn new() -> Self {
        let container = Postgres::default()
            .start()
            .await
            .expect("Failed to start PostgreSQL container");

        let host_port = container
            .get_host_port_ipv4(5432)
            .await
            .expect("Failed to get host port");

        let connection_string = format!(
            "host=127.0.0.1 port={host_port} user=postgres password=postgres dbname=postgres"
        );

        let store = PostgresSessionStore::from_config(
            PostgresStorageConfig::with_defaults(connection_string),
            &TEST_IDENTITY,
        )
        .await
        .expect("Failed to create PostgresSessionStore");

        Self { store, container }
    }
}

#[tokio::test]
async fn test_get_session_not_found() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_get_session_not_found(&fixture.store).await;
}

#[tokio::test]
async fn test_set_and_get() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_set_and_get(&fixture.store).await;
}

#[tokio::test]
async fn test_overwrite_session() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_overwrite_session(&fixture.store).await;
}

#[tokio::test]
async fn test_sessions_are_isolated_by_key() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_sessions_are_isolated_by_key(&fixture.store).await;
}

#[tokio::test]
async fn test_get_after_unrelated_set() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_get_after_unrelated_set(&fixture.store).await;
}

#[tokio::test]
async fn test_refresh_token_round_trip() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_refresh_token_round_trip(&fixture.store).await;
}

#[tokio::test]
async fn test_overwrite_clears_refresh_token() {
    let fixture = PostgresSessionStoreTestFixture::new().await;
    shared_tests::test_overwrite_clears_refresh_token(&fixture.store).await;
}
