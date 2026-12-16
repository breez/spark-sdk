//! Recording the two legs of a conversion: the transfer we send to the
//! provider and the transfer it returns. Shared by every converter.

use std::{sync::Arc, time::Duration};

use flashnet::AssetTransfer;
use spark_wallet::SparkWallet;
use tracing::{debug, warn};

use crate::{
    AmountAdjustmentReason, EventEmitter, Payment, PaymentMetadata, SdkError, Storage,
    persist::ObjectCacheRepository,
    utils::{
        payments::{
            emit_payment_metadata_updated, fetch_and_process_payment,
            insert_payment_metadata_with_cache_fallback, insert_payment_with_metadata,
            resolve_payment_id,
        },
        polling::{PollSchedule, poll_until},
    },
};

use super::{
    ConversionError, ConversionOptions, ConversionPurpose, ConversionStatus,
    DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS,
};

// Polling cadence for the received leg of a freshly-completed conversion.
// The provider typically takes 1-3 seconds to advance its outbound transfer to
// the claimable state, so the timeout is modest: beyond it, the host's next
// sync_wallet picks up the leg.
const RECEIVED_LEG_POLL_INITIAL_DELAY_MS: u64 = 500;
const RECEIVED_LEG_POLL_MAX_DELAY_MS: u64 = 2000;
const RECEIVED_LEG_POLL_TIMEOUT_SECS: u64 = 15;

/// Nests a sent leg under the inbound leg its conversion produced, the delivery
/// or the refund, and marks that leg with the outcome, so the conversion lists
/// as one row that says what it is. Written without the cache fallback, which
/// would replace the conversion info cached for the send.
pub(super) async fn link_legs(
    storage: &Arc<dyn Storage>,
    sent_payment_id: &str,
    inbound_payment_id: &str,
    status: ConversionStatus,
) {
    if sent_payment_id == inbound_payment_id {
        warn!("Not linking {sent_payment_id} to itself");
        return;
    }
    let writes = [
        (
            sent_payment_id,
            PaymentMetadata {
                parent_payment_id: Some(inbound_payment_id.to_string()),
                ..Default::default()
            },
        ),
        (
            inbound_payment_id,
            PaymentMetadata {
                conversion_status: Some(status),
                ..Default::default()
            },
        ),
    ];
    for (payment_id, metadata) in writes {
        if let Err(e) = storage
            .insert_payment_metadata(payment_id.to_string(), metadata)
            .await
        {
            warn!("Could not link {sent_payment_id} to {inbound_payment_id}: {e}");
        }
    }
}

/// Nests a self-transfer's sent leg under its received leg, the payment the
/// user sees.
pub(super) async fn link_self_transfer(
    storage: &Arc<dyn Storage>,
    sent_payment_id: &str,
    received_payment_id: &str,
) {
    let metadata = PaymentMetadata {
        parent_payment_id: Some(received_payment_id.to_string()),
        ..Default::default()
    };
    if let Err(e) = storage
        .insert_payment_metadata(sent_payment_id.to_string(), metadata)
        .await
    {
        warn!("Could not link {sent_payment_id} to {received_payment_id}: {e}");
    }
}

/// The caller's slippage tolerance, refused above 100%.
///
/// A larger value would sign away the floor derived from it.
pub(super) fn resolve_max_slippage_bps(
    options: &ConversionOptions,
) -> Result<u32, ConversionError> {
    let max_slippage_bps = options
        .max_slippage_bps
        .unwrap_or(DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS);
    if max_slippage_bps > 10_000 {
        return Err(ConversionError::ValidationFailed(format!(
            "max slippage {max_slippage_bps} bps is above 10000"
        )));
    }
    Ok(max_slippage_bps)
}

/// The input to convert, given the protocol minimum and the balance held.
///
/// Raises the input to the minimum, and then to the whole balance where what
/// would be left over is itself below the minimum and so could never be
/// converted. The second raise is bounded at twice the first: it needs a
/// remainder below a minimum the raised input already clears.
pub(super) fn adjust_to_min_limit(
    amount_in: u128,
    min_from_amount: u128,
    token_balance: u128,
) -> (u128, Option<AmountAdjustmentReason>) {
    let adjusted = amount_in.max(min_from_amount);
    let remaining = token_balance.saturating_sub(adjusted);
    if remaining > 0 && remaining < min_from_amount {
        return (
            token_balance,
            Some(AmountAdjustmentReason::IncreasedToAvoidDust),
        );
    }
    if adjusted == amount_in {
        return (amount_in, None);
    }
    (adjusted, Some(AmountAdjustmentReason::FlooredToMinLimit))
}

/// Stamps metadata onto a conversion's inbound transfer, its delivery or
/// refund. Returns the payment id when the identifier resolves to one, which
/// it can before sync has stored the row.
pub(super) async fn stamp_inbound_leg(
    storage: &Arc<dyn Storage>,
    spark_wallet: &Arc<SparkWallet>,
    identifier: &str,
    metadata: PaymentMetadata,
) -> Result<Option<String>, ConversionError> {
    let resolved = resolve_payment_id(identifier, spark_wallet, storage, false).await;
    stamp_resolved_inbound_leg(storage, resolved, identifier, metadata).await
}

/// [`stamp_inbound_leg`] once the identifier has been resolved, so the lookup
/// can run before the caller takes a lock.
pub(super) async fn stamp_resolved_inbound_leg(
    storage: &Arc<dyn Storage>,
    resolved: Result<String, SdkError>,
    identifier: &str,
    metadata: PaymentMetadata,
) -> Result<Option<String>, ConversionError> {
    match resolved {
        Ok(payment_id) => {
            insert_payment_metadata_with_cache_fallback(
                storage,
                payment_id.clone(),
                identifier,
                metadata,
            )
            .await
            .map_err(ConversionError::Sdk)?;
            Ok(Some(payment_id))
        }
        Err(e) => {
            debug!("Could not resolve {identifier}: {e}, caching its metadata");
            ObjectCacheRepository::new(Arc::clone(storage))
                .save_payment_metadata(identifier, &metadata)
                .await
                .map_err(|e| {
                    ConversionError::Sdk(SdkError::Generic(format!(
                        "Failed to cache payment metadata: {e}"
                    )))
                })?;
            Ok(None)
        }
    }
}

/// Inserts local `Payment` records for both legs of a completed conversion so
/// its `from`/`to` are visible to callers without waiting for the next
/// `sync_wallet`. The received leg is fetched by id (the provider created it,
/// so it is not yet local), and a Spark transfer is claimed so the resulting
/// `Payment` is terminal.
pub(super) async fn process_conversion_payments(
    storage: &Arc<dyn Storage>,
    spark_wallet: &Arc<SparkWallet>,
    event_emitter: Arc<EventEmitter>,
    outbound_asset_transfer: AssetTransfer,
    sent_payment_id: &str,
    received_payment_id: &str,
    purpose: &ConversionPurpose,
) {
    record_sent_leg(
        storage,
        spark_wallet,
        &event_emitter,
        outbound_asset_transfer,
        sent_payment_id,
        received_payment_id,
        purpose,
    )
    .await;

    let received_payment =
        fetch_received_conversion_payment(storage, spark_wallet, received_payment_id).await;
    if let Some(payment) = received_payment {
        insert_payment_with_metadata(
            Arc::clone(spark_wallet),
            Arc::clone(storage),
            event_emitter,
            payment,
        )
        .await;
    }
}

/// Stores the sent leg of a conversion that ran. A self-transfer's received
/// leg takes its conversion details from this leg, so if sync stored the
/// received leg first, its status event went out without them and it is
/// announced again. Nothing is announced while it is not stored.
pub(super) async fn record_sent_leg(
    storage: &Arc<dyn Storage>,
    spark_wallet: &Arc<SparkWallet>,
    event_emitter: &Arc<EventEmitter>,
    outbound_asset_transfer: AssetTransfer,
    sent_payment_id: &str,
    received_payment_id: &str,
    purpose: &ConversionPurpose,
) {
    // The local wallet state is already current for a transfer we just made,
    // so no claim is needed. The payment is inserted even if the operators
    // have not settled it yet; the next sync promotes it.
    let sent_payment = build_sent_conversion_payment(
        storage,
        spark_wallet,
        outbound_asset_transfer,
        sent_payment_id,
    )
    .await;
    if let Some(payment) = sent_payment {
        insert_payment_with_metadata(
            Arc::clone(spark_wallet),
            Arc::clone(storage),
            Arc::clone(event_emitter),
            payment,
        )
        .await;
    }
    if *purpose == ConversionPurpose::SelfTransfer {
        emit_payment_metadata_updated(storage, event_emitter, received_payment_id).await;
    }
}

async fn build_sent_conversion_payment(
    storage: &Arc<dyn Storage>,
    spark_wallet: &Arc<SparkWallet>,
    outbound_asset_transfer: AssetTransfer,
    sent_payment_id: &str,
) -> Option<Payment> {
    match crate::utils::conversions::payment_from_asset_transfer(
        outbound_asset_transfer,
        spark_wallet,
        storage,
        sent_payment_id,
    )
    .await
    {
        Ok(payment) => payment,
        Err(e) => {
            warn!(
                "Failed to build Payment from sent asset transfer for conversion {sent_payment_id}: {e:?}"
            );
            None
        }
    }
}

/// Fetches the received leg of a conversion by its payment id and processes
/// the transfer or token output. Spark transfers are claimed locally before
/// being returned. Polls briefly because the provider's outbound transfer
/// typically becomes claimable a moment after it is sent. A leg not fetched
/// here is picked up by the next `sync_wallet`.
pub(super) async fn fetch_received_conversion_payment(
    storage: &Arc<dyn Storage>,
    spark_wallet: &Arc<SparkWallet>,
    payment_id: &str,
) -> Option<Payment> {
    let schedule = PollSchedule {
        initial_delay: Duration::from_millis(RECEIVED_LEG_POLL_INITIAL_DELAY_MS),
        max_delay: Duration::from_millis(RECEIVED_LEG_POLL_MAX_DELAY_MS),
        timeout: Duration::from_secs(RECEIVED_LEG_POLL_TIMEOUT_SECS),
    };
    let result = poll_until(schedule, None, || {
        fetch_and_process_payment(spark_wallet, Arc::clone(storage), payment_id, false)
    })
    .await;
    match result {
        Ok(payment) => Some(payment),
        Err(e) => {
            warn!("Failed to fetch received conversion payment {payment_id} within timeout: {e:?}");
            None
        }
    }
}
