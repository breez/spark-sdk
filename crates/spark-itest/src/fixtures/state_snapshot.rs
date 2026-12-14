//! A local cluster's starting state: see [`spark_itest_images::snapshot`]. What
//! needs a cluster's containers to restore, verify or capture it lives here.

use anyhow::{Context, Result, bail};
use testcontainers::core::wait::ExitWaitStrategy;
use testcontainers::core::{Mount, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::{GenericImage, ImageExt};

use crate::fixtures::spark_so::NUM_OPERATORS;

pub use spark_itest_images::snapshot::{
    MOUNT_PATH, bitcoind_datadir, chain_datadir, check, discard, record_capture, snapshot_dir,
};

pub fn mount() -> Mount {
    Mount::bind_mount(snapshot_dir().display().to_string(), MOUNT_PATH)
}

/// Fails unless the snapshot's database image holds the keyshares a cluster
/// signs with, and a non-empty pool for `identity_public_key` in which every
/// leaf has its exit chain.
pub async fn verify(identity_public_key: bitcoin::secp256k1::PublicKey) -> Result<()> {
    let database = crate::fixtures::database::DatabaseFixture::start(
        &crate::fixtures::setup::FixtureId::new(),
        true,
    )
    .await
    .context("starting the database the bootstrap is checked in")?;
    verify_keyshares(&database).await?;

    let url = database.host_url(crate::fixtures::database::SSPD_DATABASE);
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

/// Every operator's database must hold keyshares for every coordinator: a
/// coordinator reserves the id it picks on all of them, and one that has fewer
/// than the operator's own DKG floor starts a refill instead of signing.
async fn verify_keyshares(database: &crate::fixtures::database::DatabaseFixture) -> Result<()> {
    use crate::fixtures::database::operator_database;
    use crate::fixtures::keyshares::{MIN_AVAILABLE_KEYS, available_per_coordinator};

    for operator in 0..NUM_OPERATORS {
        let url = database.host_url(&operator_database(operator));
        let counts = available_per_coordinator(&url).await?;
        for coordinator in 0..NUM_OPERATORS {
            let available = counts.get(&(coordinator as i64)).copied().unwrap_or(0);
            if available <= MIN_AVAILABLE_KEYS {
                bail!(
                    "operator {operator}'s database holds {available} keyshares for coordinator \
                     {coordinator}, need more than {MIN_AVAILABLE_KEYS}"
                );
            }
        }
    }
    Ok(())
}

/// Dumps `database` on `host` to the snapshot's `<name>.dump`.
pub async fn capture_database(network: &str, host: &str, database: &str, name: &str) -> Result<()> {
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
            crate::fixtures::database::USER,
            "-f",
            &format!("{MOUNT_PATH}/{name}.dump"),
            database,
        ],
    )
    .await
    .with_context(|| format!("dumping {name}"))
}

/// The Postgres image that holds the snapshot's databases, built from the dumps
/// on first use.
pub async fn database_image() -> Result<(String, String)> {
    static IMAGE: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let tag = IMAGE
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(spark_itest_images::snapshot::build_database_image).await?
        })
        .await?;
    Ok((
        spark_itest_images::snapshot::DATABASE_IMAGE.to_string(),
        tag.clone(),
    ))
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
    .with_env_var("PGPASSWORD", crate::fixtures::database::PASSWORD)
    .with_log_consumer(crate::fixtures::log::TracingConsumer::new(
        container_name.to_string(),
    ))
    .with_cmd(argv.iter().copied())
    .start()
    .await
    .with_context(|| format!("running {argv:?}"))?;
    Ok(())
}
