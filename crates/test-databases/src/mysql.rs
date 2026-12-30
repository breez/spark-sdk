use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use testcontainers::ImageExt;
use testcontainers::core::Mount;
use testcontainers_modules::mysql::Mysql;
use uuid::Uuid;

use crate::server::Server;

pub static MYSQL: MysqlServer = MysqlServer(Server::new());

pub struct MysqlServer(Server);

impl MysqlServer {
    /// Creates an empty database and returns its URL.
    ///
    /// `GET_LOCK` names belong to the whole server, so a store whose lock names come
    /// from its identity needs a [`unique_identity`] too.
    pub async fn database(&self) -> String {
        let request = || {
            Mysql::default()
                .with_cmd(["--max-connections=1000"])
                // Every migration takes the same `GET_LOCK` name, so the tests migrate
                // one after another. In memory, that takes a fraction of the time.
                .with_mount(Mount::tmpfs_mount("/var/lib/mysql"))
        };
        let port = self
            .0
            .port(3306, request, async |port| {
                Ok(Conn::from_url(url(port, "")).await?.disconnect().await?)
            })
            .await;
        let name = self.0.database_name();
        let mut conn = Conn::from_url(url(port, ""))
            .await
            .expect("connect to the MySQL server");
        conn.query_drop(format!("CREATE DATABASE {name}"))
            .await
            .expect("create a MySQL database");
        conn.disconnect().await.expect("disconnect from MySQL");
        url(port, &name)
    }
}

/// With `prefer_socket` on, the client opens the socket path that the container reports
/// on the host, where it can lead to another MySQL server.
fn url(port: u16, database: &str) -> String {
    format!("mysql://root@127.0.0.1:{port}/{database}?prefer_socket=false")
}

/// A 33-byte wallet identity that no other test has.
pub fn unique_identity() -> [u8; 33] {
    let mut identity = [2; 33];
    identity[1..17].copy_from_slice(Uuid::new_v4().as_bytes());
    identity[17..].copy_from_slice(Uuid::new_v4().as_bytes());
    identity
}
