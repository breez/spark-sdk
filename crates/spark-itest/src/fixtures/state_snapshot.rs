//! A local cluster's starting state: see [`spark_itest_images::snapshot`]. What
//! needs a cluster's containers to restore, verify or capture it lives here.

use anyhow::{Context, Result, bail};
use testcontainers::core::wait::ExitWaitStrategy;
use testcontainers::core::{Mount, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{GenericImage, ImageExt};

pub use spark_itest_images::snapshot::{
    MOUNT_PATH, bitcoind_datadir, chain_datadir, check, discard, is_current, record_capture,
    snapshot_dir,
};

pub fn mount() -> Mount {
    Mount::bind_mount(snapshot_dir().display().to_string(), MOUNT_PATH)
}

/// Fails unless the daemon's dump holds a non-empty pool for
/// `identity_public_key` in which every leaf has its exit chain.
pub async fn verify(identity_public_key: bitcoin::secp256k1::PublicKey) -> Result<()> {
    use testcontainers_modules::postgres::Postgres;

    let network = format!("bootstrap-verify-{}", std::process::id());
    let host = format!("bootstrap-verify-postgres-{}", std::process::id());
    let postgres = Postgres::default()
        .with_tag(spark_itest_images::cluster::POSTGRES_VERSION)
        .with_network(&network)
        .with_container_name(&host)
        .with_mount(mount())
        .start()
        .await
        .context("starting the database the bootstrap is checked in")?;
    restore_database(&network, &host, "sspd").await?;

    let port = postgres.get_host_port_ipv4(5432).await?;
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let network = bitcoin::Network::Regtest;
    let store =
        sspd_lib::postgresql::PostgresLeafStore::connect(&url, identity_public_key, network)
            .await
            .context("opening the restored leaf store")?;

    let available = store
        .counts()
        .await
        .context("reading the restored leaf pool")?
        .available;
    if available.is_empty() {
        bail!("the bootstrap restored an empty leaf pool");
    }

    let missing = store
        .leaves_missing_exit_chains()
        .await
        .context("reading the restored exit chains")?;
    if !missing.is_empty() {
        bail!(
            "{} of the bootstrap's leaves have no chain to exit along",
            missing.len()
        );
    }
    Ok(())
}

const DATABASE: &str = "postgres";
const DATABASE_USER: &str = "postgres";
const DATABASE_PASSWORD: &str = "postgres";

pub async fn capture_database(network: &str, host: &str, name: &str) -> Result<()> {
    std::fs::create_dir_all(snapshot_dir())?;
    run_client(
        network,
        &format!("snapshot-dump-{name}-{network}"),
        &[
            "pg_dump",
            "-Fc",
            "-h",
            host,
            "-U",
            DATABASE_USER,
            "-f",
            &format!("{MOUNT_PATH}/{name}.dump"),
            DATABASE,
        ],
    )
    .await
    .with_context(|| format!("dumping {name}"))
}

/// The dump carries the schema, so this has to run before anything migrates the
/// database: restoring over existing tables fails.
pub async fn restore_database(network: &str, host: &str, name: &str) -> Result<()> {
    run_client(
        network,
        // Named per network, since concurrent restores would otherwise collide on
        // the container name.
        &format!("snapshot-restore-{name}-{network}"),
        &[
            "pg_restore",
            "-h",
            host,
            "-U",
            DATABASE_USER,
            "-d",
            DATABASE,
            "-j",
            "4",
            &format!("{MOUNT_PATH}/{name}.dump"),
        ],
    )
    .await
    .with_context(|| format!("restoring {name}"))
}

/// The bitcoind image that holds the snapshot's chain, built on first use.
pub async fn chain_image() -> Result<(String, String)> {
    static IMAGE: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let tag = IMAGE
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(spark_itest_images::snapshot::build_chain_image).await?
        })
        .await?;
    Ok((
        spark_itest_images::snapshot::CHAIN_IMAGE.to_string(),
        tag.clone(),
    ))
}

/// A container of its own rather than an exec in the database's container:
/// testcontainers' exec future is not `Send`, so it cannot be awaited in a
/// spawned task.
async fn run_client(network: &str, container_name: &str, argv: &[&str]) -> Result<()> {
    GenericImage::new(
        spark_itest_images::cluster::POSTGRES_IMAGE,
        spark_itest_images::cluster::POSTGRES_VERSION,
    )
    .with_wait_for(WaitFor::Exit(ExitWaitStrategy::new().with_exit_code(0)))
    .with_network(network)
    .with_container_name(container_name)
    .with_mount(mount())
    .with_env_var("PGPASSWORD", DATABASE_PASSWORD)
    .with_log_consumer(crate::fixtures::log::TracingConsumer::new(
        container_name.to_string(),
    ))
    .with_cmd(argv.iter().copied())
    .start()
    .await
    .with_context(|| format!("running {argv:?}"))?;
    Ok(())
}
