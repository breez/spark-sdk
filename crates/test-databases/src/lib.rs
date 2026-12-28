//! Database servers for unit tests. A test binary starts one server of each kind, the
//! first time a test asks for a database, and every test gets an empty database of its
//! own on it.

#[cfg(feature = "mysql")]
mod mysql;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(any(feature = "mysql", feature = "postgres"))]
mod server;

#[cfg(feature = "mysql")]
pub use mysql::{MYSQL, MysqlServer, unique_identity};
#[cfg(feature = "postgres")]
pub use postgres::{POSTGRES, PostgresServer};

#[cfg(any(feature = "mysql", feature = "postgres"))]
type BoxError = Box<dyn std::error::Error + Send + Sync>;
