//! Throwaway probe for issue 1548. Not for merging.
//!
//! Ends a wallet in the middle of a leaf swap, opens it again on the same storage, and
//! prints the balance and the tree store every few seconds.
//!
//! Environment:
//! - `PROBE_KILL_AFTER_MS` (800): how long after the swap's reservation shows up in the
//!   store the first wallet is ended.
//! - `PROBE_FOLLOW_SECS` (390): how long the second wallet is sampled.
//! - `PROBE_SAMPLE_SECS` (10): time between samples.
//! - `PROBE_REOPEN_AFTER_SECS` (0): how long the wallet stays closed before it is opened
//!   again.
//! - `PROBE_PAY_AT_SECS` (0, off): once this many seconds have passed, try to send all
//!   but 1,000 sats to a second wallet, and print the result.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rstest::*;
use spark_wallet::{Leaves, TreeNode, TreeStore};

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn find_db(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_db(&path) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|n| n == "storage.sql") {
            return Some(path);
        }
    }
    None
}

fn bucket(leaves: &[TreeNode]) -> String {
    let mut values: Vec<u64> = leaves.iter().map(|l| l.value).collect();
    values.sort_unstable();
    format!("{}({values:?})", values.iter().sum::<u64>())
}

fn describe(leaves: &Leaves) -> String {
    format!(
        "store_balance={} available={} swap_reserved={} payment_reserved={} missing={}",
        leaves.balance(),
        bucket(&leaves.available),
        bucket(&leaves.reserved_for_swap),
        bucket(&leaves.reserved_for_payment),
        bucket(&leaves.available_missing_from_operators),
    )
}

async fn sdk_balance(sdk: &BreezSdk) -> Result<u64> {
    Ok(sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats)
}

#[rstest]
#[test_log::test(tokio::test(flavor = "multi_thread", worker_threads = 4))]
#[ignore = "probe for issue 1548, run by hand"]
async fn probe_restart_during_swap(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let kill_after = Duration::from_millis(env_u64("PROBE_KILL_AFTER_MS", 800));
    let follow_secs = env_u64("PROBE_FOLLOW_SECS", 390);
    let sample_secs = env_u64("PROBE_SAMPLE_SECS", 10);
    let pay_at_secs = env_u64("PROBE_PAY_AT_SECS", 0);

    let mut config = regtest_test_config();
    config.leaf_optimization_config = LeafOptimizationConfig {
        auto_enabled: false,
        multiplicity: 15,
    };
    let wallet = Arc::new(ReinitializableSdkInstance::new(
        config,
        tempfile::Builder::new()
            .prefix("probe-swap-restart")
            .tempdir()?,
    )?);
    let storage_dir = PathBuf::from(wallet.storage_path.clone());

    // The first wallet lives on its own runtime: shutting that runtime down ends every
    // task of it at once, with no cleanup, which is what a killed app or a reloaded
    // page does.
    let first_life = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let (funded_tx, funded_rx) = tokio::sync::oneshot::channel::<Result<u64>>();
    let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
    let first_wallet = Arc::clone(&wallet);
    first_life.spawn(async move {
        let funded: Result<(SdkInstance, u64)> = async {
            let mut first = first_wallet.build_sdk().await?;
            ensure_funded(&mut first, 50_000).await?;
            first.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let balance = sdk_balance(&first.sdk).await?;
            Ok((first, balance))
        }
        .await;
        match funded {
            Ok((first, balance)) => {
                let _ = funded_tx.send(Ok(balance));
                let _ = go_rx.await;
                println!("PROBE first life: optimize_leaves starts");
                let outcome = first
                    .sdk
                    .optimize_leaves(OptimizeLeavesRequest::default())
                    .await;
                println!("PROBE first life: optimize_leaves returned before the kill: {outcome:?}");
                std::future::pending::<()>().await;
            }
            Err(e) => {
                let _ = funded_tx.send(Err(e));
            }
        }
    });

    let expected = funded_rx
        .await
        .context("the first wallet ended before it was funded")??;
    let db =
        find_db(&storage_dir).ok_or_else(|| anyhow!("no storage.sql under {storage_dir:?}"))?;
    let db = db.to_string_lossy().to_string();
    // A second handle on the same file, used only to read what is stored.
    let view = spark_sqlite::SqliteTreeStore::new(&db)?;
    println!(
        "PROBE funded: balance={expected} {}",
        describe(&view.get_leaves().await?)
    );

    go_tx
        .send(())
        .map_err(|()| anyhow!("the first wallet is gone"))?;
    let wait_started = Instant::now();
    loop {
        let leaves = view.get_leaves().await?;
        if !leaves.reserved_for_swap.is_empty() {
            println!(
                "PROBE swap reservation seen after {} ms: {}",
                wait_started.elapsed().as_millis(),
                describe(&leaves)
            );
            break;
        }
        if wait_started.elapsed() > Duration::from_secs(60) {
            return Err(anyhow!("no swap reservation showed up within 60 s"));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(kill_after).await;
    first_life.shutdown_background();
    println!(
        "PROBE killed the first wallet {} ms after its swap reservation showed up",
        kill_after.as_millis()
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!(
        "PROBE store after the kill: {}",
        describe(&view.get_leaves().await?)
    );

    let bob_address = if pay_at_secs > 0 {
        let bob = env.create_wallet().await?;
        let address = bob
            .sdk
            .receive_payment(ReceivePaymentRequest {
                payment_method: ReceivePaymentMethod::SparkAddress,
            })
            .await?
            .payment_request;
        Some((bob, address))
    } else {
        None
    };

    let reopen_after = env_u64("PROBE_REOPEN_AFTER_SECS", 0);
    if reopen_after > 0 {
        println!("PROBE the wallet stays closed for {reopen_after} s");
        tokio::time::sleep(Duration::from_secs(reopen_after)).await;
        println!(
            "PROBE store before the reopen: {}",
            describe(&view.get_leaves().await?)
        );
    }
    let restarted = Instant::now();
    let second = wallet.build_sdk().await?;
    println!(
        "PROBE second wallet connected after {} ms",
        restarted.elapsed().as_millis()
    );
    let mut paid = false;
    let mut expected = expected;
    loop {
        let t = restarted.elapsed().as_secs();
        let sync = match second.sdk.sync_wallet(SyncWalletRequest {}).await {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("failed: {e}"),
        };
        let balance = sdk_balance(&second.sdk).await?;
        println!(
            "PROBE sample t={t}s sdk_balance={balance} expected={expected} diff={} sync={sync} {}",
            i128::from(balance) - i128::from(expected),
            describe(&view.get_leaves().await?)
        );

        if let Some((_, address)) = &bob_address
            && !paid
            && t >= pay_at_secs
        {
            paid = true;
            let amount = balance.saturating_sub(1_000);
            let started = Instant::now();
            let result: Result<PaymentStatus> = async {
                let prepare = second
                    .sdk
                    .prepare_send_payment(PrepareSendPaymentRequest {
                        payment_request: PaymentRequest::Input {
                            input: address.clone(),
                        },
                        amount: Some(u128::from(amount)),
                        token_identifier: None,
                        conversion_options: None,
                        fee_policy: None,
                    })
                    .await?;
                let sent = second
                    .sdk
                    .send_payment(SendPaymentRequest {
                        prepare_response: prepare,
                        options: None,
                        idempotency_key: None,
                    })
                    .await?;
                Ok(sent.payment.status)
            }
            .await;
            match result {
                Ok(status) => {
                    expected = expected.saturating_sub(amount);
                    println!(
                        "PROBE payment of {amount} sats at t={t}s: {status:?} after {} ms",
                        started.elapsed().as_millis()
                    );
                }
                Err(e) => println!(
                    "PROBE payment of {amount} sats at t={t}s FAILED after {} ms: {e}",
                    started.elapsed().as_millis()
                ),
            }
        }

        if t >= follow_secs {
            break;
        }
        tokio::time::sleep(Duration::from_secs(sample_secs)).await;
    }
    println!("PROBE done");
    Ok(())
}
