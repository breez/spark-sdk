//! A local cluster's starting state: the operators' databases, the daemon's
//! database and bitcoind's chain.
//!
//! The parts reference each other (the daemon's pool leaves are operator tree
//! nodes funded on that chain), so they are captured from one cluster and
//! restored together.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cluster::{
    LEAVES_PER_DENOMINATION, MAX_DENOMINATION_POWER, MIN_SIGNERS, NUM_OPERATORS, POSTGRES_IMAGE,
    POSTGRES_VERSION, SSPD_WALLET_SEED_HEX,
};
use crate::{images, spark_itest_dir, workspace_root};

/// Where a container that reads or writes the snapshot mounts its directory.
pub const MOUNT_PATH: &str = "/snapshot";

/// Bumped by hand when a change the rest of the manifest does not show makes
/// earlier snapshots wrong: to what the daemon stores, or to how a snapshot is
/// captured.
const BOOTSTRAP_EPOCH: u32 = 3;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotManifest {
    pub bootstrap_epoch: u32,
    pub operator_version: String,
    pub num_operators: usize,
    pub min_signers: usize,
    pub postgres_image: String,
    pub sspd_migrations: String,
    pub pool_leaves_per_denomination: u32,
    pub pool_max_denomination_power: u32,
    pub sspd_wallet_seed: String,
}

impl SnapshotManifest {
    pub fn expected() -> Result<Self> {
        Ok(Self {
            bootstrap_epoch: BOOTSTRAP_EPOCH,
            operator_version: pinned_operator_version()?,
            num_operators: NUM_OPERATORS,
            min_signers: MIN_SIGNERS,
            postgres_image: format!("{POSTGRES_IMAGE}:{POSTGRES_VERSION}"),
            sspd_migrations: sspd_migrations_digest()?,
            pool_leaves_per_denomination: LEAVES_PER_DENOMINATION,
            pool_max_denomination_power: MAX_DENOMINATION_POWER,
            sspd_wallet_seed: SSPD_WALLET_SEED_HEX.to_string(),
        })
    }
}

fn pinned_operator_version() -> Result<String> {
    let dockerfile = images::docker_dir().join("spark-so-private.dockerfile");
    let contents = std::fs::read_to_string(&dockerfile)
        .with_context(|| format!("failed to read {}", dockerfile.display()))?;
    contents
        .lines()
        .find_map(|line| line.trim().strip_prefix("ARG VERSION="))
        .map(str::to_string)
        .with_context(|| format!("no `ARG VERSION=` in {}", dockerfile.display()))
}

fn sspd_migrations_digest() -> Result<String> {
    let dir = workspace_root().join("crates/spark-service-provider/sspd/src/postgresql/migrations");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("failed to read {}", dir.display()))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    names.sort();

    let mut hasher = Sha256::new();
    for path in names {
        hasher.update(path.file_name().unwrap_or_default().as_encoded_bytes());
        hasher.update(std::fs::read(&path)?);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn snapshot_dir() -> PathBuf {
    spark_itest_dir().join("state-snapshot")
}

fn manifest_path() -> PathBuf {
    snapshot_dir().join("manifest.json")
}

pub fn operator_dump(index: usize) -> PathBuf {
    snapshot_dir().join(format!("operator-{index}.dump"))
}

pub fn sspd_dump() -> PathBuf {
    snapshot_dir().join("sspd.dump")
}

pub fn bitcoind_datadir() -> PathBuf {
    snapshot_dir().join("bitcoind")
}

/// Fails unless a snapshot for the current cluster is on disk and complete.
pub fn check() -> Result<()> {
    let manifest_path = manifest_path();
    let manifest = std::fs::read_to_string(&manifest_path).map_err(|e| {
        anyhow::anyhow!(
            "no state snapshot at {}: {e}. Build one with `make capture-itest-state`.",
            manifest_path.display()
        )
    })?;
    let manifest: SnapshotManifest = serde_json::from_str(&manifest)
        .with_context(|| format!("{} is not a snapshot manifest", manifest_path.display()))?;
    let expected = SnapshotManifest::expected()?;
    if manifest != expected {
        bail!(
            "the state snapshot was captured against {manifest:?} but this cluster is \
             {expected:?}. Rebuild it with `make capture-itest-state`."
        );
    }

    let mut required: Vec<PathBuf> = (0..NUM_OPERATORS).map(operator_dump).collect();
    required.push(sspd_dump());
    required.push(bitcoind_datadir());
    for path in required {
        if !path.exists() {
            bail!(
                "the state snapshot manifest is current but {} is missing. Rebuild it with \
                 `make capture-itest-state`.",
                path.display()
            );
        }
    }
    Ok(())
}

pub fn bootstrap_key() -> Result<String> {
    let manifest = serde_json::to_string(&SnapshotManifest::expected()?)?;
    let digest = Sha256::digest(manifest.as_bytes());
    Ok(format!("{digest:x}"))
}

pub fn discard() -> Result<()> {
    let dir = snapshot_dir();
    if !dir.exists() {
        return Ok(());
    }
    for entry in
        std::fs::read_dir(&dir).with_context(|| format!("failed to read {}", dir.display()))?
    {
        let path = entry?.path();
        // The directory's .gitignore is committed.
        if path.file_name().is_some_and(|n| n == ".gitignore") {
            continue;
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        }
        .with_context(|| format!("failed to remove {}", path.display()))?;
    }
    Ok(())
}

pub fn is_current() -> bool {
    check().is_ok()
}

pub fn write_manifest() -> Result<()> {
    std::fs::create_dir_all(snapshot_dir())?;
    let path = manifest_path();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&SnapshotManifest::expected()?)?,
    )
    .with_context(|| format!("failed to write {}", path.display()))
}
