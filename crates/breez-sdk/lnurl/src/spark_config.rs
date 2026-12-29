//! The Spark deployment this server issues invoices through, read from a file.
//! Either the JSON a deployment publishes, which every wallet reads as well, so
//! one file configures the wallets and the server that serves their addresses,
//! or a wallet config a caller serialized itself.

use std::{fs, path::Path};

use anyhow::Context;
use serde::Deserialize;
use spark_wallet::{Network, SparkDeployment, SparkWalletConfig};

#[derive(Deserialize)]
#[serde(untagged)]
enum SparkConfigFile {
    Deployment(SparkDeployment),
    Wallet(Box<SparkWalletConfig>),
}

pub fn load(network: Network, path: &Path) -> Result<SparkWalletConfig, anyhow::Error> {
    let json = fs::read_to_string(path)
        .with_context(|| format!("failed to read spark config {}", path.display()))?;
    let config: SparkConfigFile = serde_json::from_str(&json)
        .with_context(|| format!("failed to parse spark config {}", path.display()))?;
    match config {
        SparkConfigFile::Deployment(deployment) => Ok(deployment.wallet_config(network)?),
        SparkConfigFile::Wallet(config) => Ok(*config),
    }
}

#[cfg(test)]
mod tests;
