//! A local cluster's starting state: the operators' databases, the daemon's
//! database and bitcoind's chain.
//!
//! The parts reference each other (the daemon's pool leaves are operator tree
//! nodes funded on that chain), so they are captured from one cluster and
//! restored together.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cluster::{
    BITCOIND_IMAGE, BITCOIND_VERSION, LEAVES_PER_DENOMINATION, MAX_DENOMINATION_POWER, MIN_SIGNERS,
    NUM_OPERATORS, POSTGRES_IMAGE, POSTGRES_VERSION, SSPD_DATABASE, SSPD_WALLET_SEED_HEX,
    operator_database,
};
use crate::{images, spark_itest_dir, workspace_root};

/// Where a container that reads or writes the snapshot mounts its directory.
pub const MOUNT_PATH: &str = "/snapshot";

/// Bumped by hand when a change the rest of the manifest does not show makes
/// earlier snapshots wrong: to what the daemon stores, to what the snapshot
/// holds, or to how it is captured.
const BOOTSTRAP_EPOCH: u32 = 5;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotManifest {
    pub bootstrap_epoch: u32,
    /// The operator image the snapshot was captured against, which covers the
    /// pinned commit, the operator's configuration and its entrypoint. The
    /// captured databases depend on these three and on the migrations image.
    pub operator_image: String,
    /// The image that migrated the operators' databases.
    pub migrations_image: String,
    pub num_operators: usize,
    pub min_signers: usize,
    pub postgres_image: String,
    /// The node that wrote the chain the snapshot ships.
    pub bitcoind_image: String,
    pub sspd_migrations: String,
    pub pool_leaves_per_denomination: u32,
    pub pool_max_denomination_power: u32,
    pub sspd_wallet_seed: String,
}

impl SnapshotManifest {
    pub fn expected() -> Result<Self> {
        Ok(Self {
            bootstrap_epoch: BOOTSTRAP_EPOCH,
            operator_image: images::tag(images::SPARK_SO)?,
            migrations_image: images::tag(images::MIGRATIONS)?,
            num_operators: NUM_OPERATORS,
            min_signers: MIN_SIGNERS,
            postgres_image: format!("{POSTGRES_IMAGE}:{POSTGRES_VERSION}"),
            bitcoind_image: format!("{BITCOIND_IMAGE}:{BITCOIND_VERSION}"),
            sspd_migrations: sspd_migrations_digest()?,
            pool_leaves_per_denomination: LEAVES_PER_DENOMINATION,
            pool_max_denomination_power: MAX_DENOMINATION_POWER,
            sspd_wallet_seed: SSPD_WALLET_SEED_HEX.to_string(),
        })
    }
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
    // A manifest this harness cannot read is one an older harness wrote, which is
    // a snapshot to rebuild rather than a file to repair.
    let manifest: SnapshotManifest = serde_json::from_str(&manifest).map_err(|e| {
        anyhow::anyhow!(
            "{} was written by another version of this harness ({e}). Rebuild the \
             snapshot with `make capture-itest-state`.",
            manifest_path.display()
        )
    })?;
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
    required.push(digest_path());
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

/// Images built from the snapshot carry its digest under this label.
const SNAPSHOT_LABEL: &str = "spark-itest-snapshot";

/// Removes the snapshot and the images built from it, which a capture replaces.
pub fn discard() -> Result<()> {
    let dir = snapshot_dir();
    if !dir.exists() {
        return Ok(());
    }
    if let Ok(digest) = digest() {
        remove_images(&digest);
    }
    // The manifest first, so that a discard cut short leaves no snapshot that
    // passes the check.
    if manifest_path().exists() {
        std::fs::remove_file(manifest_path())
            .with_context(|| format!("failed to remove {}", manifest_path().display()))?;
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

/// Removes the images built from the snapshot with `digest`, whichever recipe
/// Docker built them from. Docker keeps an image that a container still uses.
fn remove_images(digest: &str) {
    let Ok(listed) = Command::new("docker")
        .args([
            "image",
            "ls",
            "--format",
            "{{.Repository}}:{{.Tag}}",
            "--filter",
        ])
        .arg(format!("label={SNAPSHOT_LABEL}={digest}"))
        .output()
    else {
        return;
    };
    for image in String::from_utf8_lossy(&listed.stdout).lines() {
        let _ = Command::new("docker")
            .args(["image", "rm", image])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Records a finished capture: its digest, then the manifest, which the check
/// takes to mean that the capture finished.
pub fn record_capture() -> Result<()> {
    write_digest()?;
    write_manifest()
}

fn write_manifest() -> Result<()> {
    std::fs::create_dir_all(snapshot_dir())?;
    let path = manifest_path();
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&SnapshotManifest::expected()?)?,
    )
    .with_context(|| format!("failed to write {}", path.display()))
}

/// The digest of what the capture wrote, recorded beside it. xtask and the harness
/// derive the tags of the snapshot's images from this digest, so the images built
/// from a copy of the snapshot, such as the one CI restores from its cache, get
/// the same tags.
fn digest_path() -> PathBuf {
    snapshot_dir().join("digest")
}

/// Hashes the dumps and the chain, for [`write_digest`] to record.
fn content_digest() -> Result<String> {
    let mut hasher = Sha256::new();
    let mut files: Vec<PathBuf> = (0..NUM_OPERATORS).map(operator_dump).collect();
    files.push(sspd_dump());
    collect_files(&bitcoind_datadir(), &mut files)?;
    files.sort();
    let dir = snapshot_dir();
    for file in files {
        hasher.update(file.strip_prefix(&dir)?.to_string_lossy().as_bytes());
        hasher.update(std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?);
    }
    Ok(hex::encode(&hasher.finalize()[..8]))
}

fn write_digest() -> Result<()> {
    let digest = content_digest()?;
    std::fs::write(digest_path(), &digest)
        .with_context(|| format!("failed to write {}", digest_path().display()))
}

fn digest() -> Result<String> {
    std::fs::read_to_string(digest_path())
        .map(|digest| digest.trim().to_string())
        .with_context(|| format!("failed to read {}", digest_path().display()))
}

/// The Postgres image that holds the snapshot's databases. Restoring the dumps
/// into every test's server takes seconds; a container from this image starts
/// with them in place.
pub const DATABASE_IMAGE: &str = "spark-itest-state";

fn database_dumps() -> Vec<(String, PathBuf)> {
    let operators =
        (0..NUM_OPERATORS).map(|index| (operator_database(index), operator_dump(index)));
    operators
        .chain([(SSPD_DATABASE.to_string(), sspd_dump())])
        .collect()
}

/// Where the snapshot's databases live in [`DATABASE_IMAGE`]: outside the base
/// image's volume, where a build keeps nothing.
const DATABASE_DATADIR: &str = "/var/lib/postgresql/snapshot";

/// Declares the data directory a volume once it is restored, so every container
/// gets a copy outside the image's layers. On overlayfs the first open of a
/// layer's file for writing copies it up, and a backend that waits for another
/// backend's copy is interrupted by any signal: Postgres then fails the query
/// with "could not open file ...: Interrupted system call".
fn database_dockerfile() -> String {
    // The restore's server runs with `wal_recycle=off`: it would otherwise keep the
    // WAL segments the restore filled as spares in the data directory, hundreds of
    // megabytes that no test reads.
    let mut script = String::from(
        "set -eu; \\\n\
         mkdir -p \"$PGDATA\"; chown postgres:postgres \"$PGDATA\"; chmod 700 \"$PGDATA\"; \\\n\
         su-exec postgres initdb --username=postgres --auth=trust > /dev/null; \\\n\
         echo 'host all all all trust' >> \"$PGDATA/pg_hba.conf\"; \\\n\
         su-exec postgres pg_ctl -w -o '-c fsync=off -c wal_recycle=off' start > /dev/null; \\\n",
    );
    for (database, dump) in database_dumps() {
        let file = dump
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        script.push_str(&format!(
            "su-exec postgres createdb -U postgres {database}; \\\n\
             su-exec postgres pg_restore -U postgres -j 4 -d {database} {MOUNT_PATH}/{file}; \\\n"
        ));
    }
    script.push_str("su-exec postgres pg_ctl -w -m fast stop > /dev/null\n");
    format!(
        "FROM {POSTGRES_IMAGE}:{POSTGRES_VERSION}\n\
         ENV PGDATA={DATABASE_DATADIR}\n\
         RUN --mount=type=bind,target={MOUNT_PATH} {script}\
         VOLUME {DATABASE_DATADIR}\n"
    )
}

/// Changes with the manifest, the dumps and the recipe, so a worktree never picks
/// up another snapshot's image.
fn database_image_tag(dockerfile: &str) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(std::fs::read(manifest_path())?);
    hasher.update(dockerfile.as_bytes());
    hasher.update(digest()?.as_bytes());
    Ok(hex::encode(&hasher.finalize()[..8]))
}

/// Builds [`DATABASE_IMAGE`] from the snapshot unless it is already there, and
/// returns its tag.
pub fn build_database_image() -> Result<String> {
    let dockerfile = database_dockerfile();
    let tag = database_image_tag(&dockerfile)?;
    build_snapshot_image(DATABASE_IMAGE, &tag, &dockerfile)?;
    Ok(tag)
}

/// The bitcoind image that holds the snapshot's chain. Copying the data into
/// every test's container costs more than starting one that has it.
pub const CHAIN_IMAGE: &str = "spark-itest-chain";

/// The node's data stays out of the base image's volume, so it lives in the
/// image's own layers rather than being copied into a volume at every start.
pub fn chain_datadir() -> &'static str {
    "/snapshot/bitcoin"
}

fn chain_dockerfile() -> String {
    let datadir = chain_datadir();
    format!(
        "FROM {BITCOIND_IMAGE}:{BITCOIND_VERSION}\n\
         COPY --chown=bitcoin:bitcoin bitcoind/ {datadir}/\n",
    )
}

/// Builds [`CHAIN_IMAGE`] from the snapshot unless it is already there, and
/// returns its tag.
pub fn build_chain_image() -> Result<String> {
    let dockerfile = chain_dockerfile();
    let mut hasher = Sha256::new();
    hasher.update(dockerfile.as_bytes());
    hasher.update(digest()?.as_bytes());
    let tag = hex::encode(&hasher.finalize()[..8]);
    build_snapshot_image(CHAIN_IMAGE, &tag, &dockerfile)?;
    Ok(tag)
}

fn collect_files(dir: &Path, into: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, into)?;
        } else {
            into.push(path);
        }
    }
    Ok(())
}

/// Builds `<image>:<tag>` from `dockerfile` with the snapshot as its context,
/// unless that tag is already there.
fn build_snapshot_image(image: &str, tag: &str, dockerfile: &str) -> Result<()> {
    use std::io::Write;

    let image = format!("{image}:{tag}");
    let present = Command::new("docker")
        .args(["image", "inspect", &image])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("running docker")?
        .success();
    if present {
        return Ok(());
    }

    let mut build = Command::new("docker")
        // The database recipe's `RUN --mount` needs BuildKit, which an engine can
        // have turned off. With it, Docker bind-mounts the context into that step
        // rather than copying it into a layer.
        .env("DOCKER_BUILDKIT", "1")
        .args(["build", "--quiet", "-t", &image, "-f", "-", "--label"])
        .arg(format!("{SNAPSHOT_LABEL}={}", digest()?))
        .arg(snapshot_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("running docker build")?;
    build
        .stdin
        .take()
        .context("docker build's stdin")?
        .write_all(dockerfile.as_bytes())?;
    let status = build.wait()?;
    if !status.success() {
        bail!("building {image} failed with {status}");
    }
    Ok(())
}
