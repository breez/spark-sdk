//! The images a local itest cluster runs and the state snapshot it starts from:
//! their tags, and the builds that need neither the harness nor a cluster.

pub mod cluster;
pub mod images;
pub mod snapshot;

use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn spark_itest_dir() -> PathBuf {
    workspace_root().join("crates/spark-itest")
}
