use spark::services::TransferId;

use super::testing::TestDatabase;
use super::{DatabaseError, migrate};

#[test]
fn a_transfer_id_is_stored_as_its_own_uuid() {
    let id = TransferId::generate();
    assert_eq!(super::transfer_uuid(&id).to_string(), id.to_string());
}

#[tokio::test]
async fn sspd_does_not_migrate_a_database_that_sqlx_migrated() {
    let database = TestDatabase::new().await;
    let client = database.pool.get().await.unwrap();
    client
        .batch_execute(
            "DROP TABLE brz_ssp_schema_migrations;
                 CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY)",
        )
        .await
        .unwrap();

    let migrated = migrate(&database.pool).await;

    assert!(
        matches!(migrated, Err(DatabaseError::MigratedBySqlx)),
        "{migrated:?}"
    );
}

#[tokio::test]
async fn sspd_migrates_a_database_with_its_own_record_beside_a_sqlx_record() {
    let database = TestDatabase::new().await;
    let client = database.pool.get().await.unwrap();
    client
        .batch_execute("CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY)")
        .await
        .unwrap();

    migrate(&database.pool).await.unwrap();
}
