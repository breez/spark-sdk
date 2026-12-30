use testcontainers::ImageExt;
use testcontainers_modules::postgres::Postgres;
use tokio_postgres::NoTls;

use crate::server::Server;

pub static POSTGRES: PostgresServer = PostgresServer::new("11-alpine");

pub struct PostgresServer {
    server: Server,
    tag: &'static str,
}

impl PostgresServer {
    /// A server that runs the `postgres` image with this tag.
    pub const fn new(tag: &'static str) -> Self {
        Self {
            server: Server::new(),
            tag,
        }
    }

    /// Creates an empty database and returns its URL.
    pub async fn database(&self) -> String {
        let tag = self.tag;
        let request = move || {
            Postgres::default().with_tag(tag).with_cmd([
                "-c",
                "fsync=off",
                "-c",
                "max_connections=1000",
                // The databases of a whole test run stay on the server's disk.
                "-c",
                "max_wal_size=100MB",
                "-c",
                "full_page_writes=off",
            ])
        };
        let port = self
            .server
            .port(5432, request, async |port| {
                execute(port, "SELECT 1").await?;
                Ok(())
            })
            .await;
        let name = self.server.database_name();
        execute(port, &format!("CREATE DATABASE {name}"))
            .await
            .expect("create a Postgres database");
        format!("{}/{name}", url(port))
    }
}

fn url(port: u16) -> String {
    format!("postgres://postgres:postgres@127.0.0.1:{port}")
}

async fn execute(port: u16, sql: &str) -> Result<(), tokio_postgres::Error> {
    let (client, connection) =
        tokio_postgres::connect(&format!("{}/postgres", url(port)), NoTls).await?;
    let statement = async move { client.batch_execute(sql).await };
    // The connection ends once the statement has run and dropped the client.
    let (result, _) = tokio::join!(statement, connection);
    result
}
