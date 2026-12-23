//! Prints where to fund the mainnet test account (env-gated). Moves no funds.
//!
//! Shows Alice's Spark address, her Lightning address if one is registered,
//! and the Arbitrum address derived from the same mnemonic (gas and stablecoins
//! for the cross-chain tests), with current balances. Bob needs no funding: the
//! teardown drains him back to Alice after every run.
//!
//! # Run locally
//! ```bash
//! MAINNET_TEST_MNEMONIC="..." BREEZ_API_KEY="..." \
//!   cargo test -p breez-sdk-itest --test mainnet_funding_addresses -- --nocapture
//! ```

use std::fmt::Write as _;

use anyhow::{Result, anyhow};
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use tracing::warn;

#[test_log::test(tokio::test)]
async fn test_mainnet_funding_addresses() -> Result<()> {
    let Some((mnemonic, api_key)) = mainnet_test_creds() else {
        warn!("Skipping: set MAINNET_TEST_MNEMONIC and BREEZ_API_KEY to run it");
        return Ok(());
    };

    let alice_dir = tempfile::Builder::new()
        .prefix("breez-sdk-mainnet-funding")
        .tempdir()?;
    let alice_path = alice_dir.path().to_string_lossy().to_string();
    let alice = build_mainnet_sdk_from_mnemonic(
        alice_path,
        mnemonic.clone(),
        None,
        api_key,
        Some(alice_dir),
        None,
        None,
    )
    .await?;

    let info = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(true),
        })
        .await?;
    let spark_address = alice
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;
    let lightning_address = alice
        .sdk
        .get_lightning_address()
        .await?
        .map_or_else(|| "none registered".to_string(), |i| i.lightning_address);

    let (evm_address, _) = mainnet_evm_recipient(&mnemonic)?;
    let rpc_url = evm_rpc_url("arbitrum").ok_or_else(|| anyhow!("no Arbitrum RPC URL"))?;
    let eth_wei = match evm_native_balance(&rpc_url, &evm_address).await {
        Ok(wei) => wei.to_string(),
        Err(e) => format!("unknown ({e:#})"),
    };

    let mut report = String::new();
    writeln!(report, "## Mainnet test account funding")?;
    writeln!(report)?;
    writeln!(report, "- Spark address: `{spark_address}`")?;
    writeln!(report, "- Lightning address: `{lightning_address}`")?;
    writeln!(report, "- Arbitrum address (ETH for gas): `{evm_address}`")?;
    writeln!(report, "- Balance: {} sats", info.balance_sats)?;
    for (token_id, balance) in &info.token_balances {
        writeln!(
            report,
            "- Token {} ({token_id}): {} base units",
            balance.token_metadata.ticker, balance.balance
        )?;
    }
    writeln!(report, "- Arbitrum ETH: {eth_wei} wei")?;

    println!("{report}");
    if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY") {
        let mut summary = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?;
        std::io::Write::write_all(&mut summary, report.as_bytes())?;
    }
    Ok(())
}
