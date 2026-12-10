//! The images a cluster's containers run, each tagged by what it is built from:
//! see [`spark_itest_images::images`].

use anyhow::Result;

pub use spark_itest_images::images::{LDK_SERVER, MIGRATIONS, SPARK_SO, SSPD, tag};

/// The image a fixture runs, under the tag it is built with.
pub fn image(name: &str) -> Result<testcontainers::GenericImage> {
    Ok(testcontainers::GenericImage::new(name, tag(name)?.as_str()))
}
