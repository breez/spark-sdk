use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use breez_sdk_spark::*;
use log::info;

pub(crate) async fn init_sdk() -> Result<BreezSdk> {
    // ANCHOR: init-sdk
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>".to_string();
    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };

    // Create the default config
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // Connect to the SDK using the simplified connect method
    let sdk = connect(ConnectRequest {
        config,
        seed,
        storage_dir: "./.data".to_string(),
    })
    .await?;

    // ANCHOR_END: init-sdk
    Ok(sdk)
}

pub(crate) async fn getting_started_node_info(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: fetch-balance
    let info = sdk
        .get_info(GetInfoRequest {
            // ensure_synced: true will ensure the SDK is synced with the Spark network
            // before returning the balance
            ensure_synced: Some(false),
        })
        .await?;
    let identity_pubkey = &info.identity_pubkey;
    let balance_sats = info.balance_sats;
    // ANCHOR_END: fetch-balance
    info!("Balance: {balance_sats} sats");
    Ok(())
}

pub(crate) fn getting_started_logging(data_dir: String) -> Result<()> {
    // ANCHOR: logging
    let data_dir_path = PathBuf::from(&data_dir);
    fs::create_dir_all(data_dir_path)?;

    init_logging(Some(data_dir), None, None)?;
    // ANCHOR_END: logging
    Ok(())
}

// ANCHOR: add-event-listener
pub(crate) struct SdkEventListener {}

#[async_trait::async_trait]
impl EventListener for SdkEventListener {
    async fn on_event(&self, e: SdkEvent) {
        match e {
            SdkEvent::Synced => {
                // Data has been synchronized with the network. When this event is received,
                // it is recommended to refresh the payment list and wallet balance.
            }
            SdkEvent::NewDeposits { new_deposits } => {
                // Detected deposits, as DepositInfo. Only those with is_mature set
                // have enough confirmations to be claimed. Show the rest as pending.
            }
            SdkEvent::UnclaimedDeposits { unclaimed_deposits } => {
                // Deposits the SDK could not claim. Each claim_error says why,
                // most often the fee exceeded the configured maximum.
            }
            SdkEvent::ClaimedDeposits { claimed_deposits } => {
                // Deposits claimed into the wallet. An instant (0-conf) claim is
                // reported here on submission and settles shortly after.
            }
            SdkEvent::PaymentSucceeded { payment } => {
                // A payment completed. The cached balance is already refreshed,
                // so get_info returns the new value.
            }
            SdkEvent::PaymentPending { payment } => {
                // A payment is awaiting confirmation. It arrives again as
                // succeeded or failed once it settles.
            }
            SdkEvent::PaymentFailed { payment } => {
                // A payment failed. payment.details carries the method-specific
                // context to show the user.
            }
            SdkEvent::PaymentMetadataUpdated { payment } => {
                // Details of a payment already reported changed, such as the
                // conversion info of a cross-chain receive.
            }
            SdkEvent::AutoOptimization { optimization_event } => {
                // Background optimizer progress: started, round completed, or a
                // terminal outcome. Manual optimize_leaves calls do not emit these.
            }
            SdkEvent::LightningAddressChanged { lightning_address } => {
                // The lightning address changed on another device. Unset when the
                // address was deleted.
            }
            SdkEvent::UnilateralExitStateChanged => {
                // The unilateral exit state changed, so a previously exported
                // one is now out of date. Export it again.
            }
            SdkEvent::StableBalanceConversionFailed {
                conversion,
                error,
                retry_in_secs,
            } => {
                // A stable balance conversion failed. When retry_in_secs is set,
                // the SDK retries after it.
            }
            SdkEvent::RecoverableFunds {
                recoverable_funds_sats,
            } => {
                // Funds left the balance and wait to be recovered on-chain.
                // Quote their recovery with prepare_recover_funds.
            }
        }
    }
}

pub(crate) async fn add_event_listener(
    sdk: &BreezSdk,
    listener: Box<SdkEventListener>,
) -> Result<String> {
    let listener_id = sdk.add_event_listener(listener).await;
    Ok(listener_id)
}
// ANCHOR_END: add-event-listener

// ANCHOR: remove-event-listener
pub(crate) async fn remove_event_listener(sdk: &BreezSdk, listener_id: &str) -> Result<()> {
    sdk.remove_event_listener(listener_id).await;
    Ok(())
}
// ANCHOR_END: remove-event-listener

// ANCHOR: spark-status
pub(crate) async fn getting_started_spark_status() -> Result<()> {
    let spark_status = match get_spark_status(GetSparkStatusRequest::default()).await {
        Ok(spark_status) => spark_status,
        Err(e) => {
            info!("Could not check the Spark status: {e}");
            return Ok(());
        }
    };

    match spark_status.status {
        ServiceStatus::Operational => {
            info!("Spark is fully operational");
        }
        ServiceStatus::Degraded => {
            info!("Spark is experiencing degraded performance");
        }
        ServiceStatus::Partial => {
            info!("Spark is partially unavailable");
        }
        ServiceStatus::Major => {
            info!("Spark is experiencing a major outage");
        }
        ServiceStatus::Unknown => {
            info!("Spark status is unknown");
        }
    }

    info!("Last updated: {}", spark_status.last_updated);
    Ok(())
}
// ANCHOR_END: spark-status

// ANCHOR: disconnect
pub(crate) async fn disconnect(sdk: &BreezSdk) -> Result<()> {
    sdk.disconnect().await?;
    Ok(())
}
// ANCHOR_END: disconnect
