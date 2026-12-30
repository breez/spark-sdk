use std::sync::Arc;

use deadpool_postgres::Pool;
use test_databases::PostgresServer;

/// The version regtest/local and the itests run.
static POSTGRES: PostgresServer = PostgresServer::new("16-alpine");

pub(crate) struct TestDatabase {
    pub(crate) pool: Arc<Pool>,
}

impl TestDatabase {
    pub(crate) async fn new() -> Self {
        let url = POSTGRES.database().await;
        let pool = super::connect(&url, 10)
            .await
            .expect("connect to the test's database");
        super::migrate(&pool)
            .await
            .expect("migrate the test's database");
        Self {
            pool: Arc::new(pool),
        }
    }
}
