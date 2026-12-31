pub(in crate::sdk) mod batch;
pub(super) mod bitcoin_address;
pub(in crate::sdk) mod bolt11;
pub(in crate::sdk::payments) mod cross_chain;
#[cfg(all(test, feature = "sqlite", not(target_family = "wasm")))]
pub(in crate::sdk) mod quoted_send_fixtures;
pub(super) mod spark_address;
pub(super) mod spark_invoice;

use tracing::warn;

use crate::{
    ConversionEstimate, Payment, SendPaymentMethod,
    error::SdkError,
    events::SdkEvent,
    models::{
        PublishSignedTransferPackageResponse, SendPaymentRequest, SendPaymentResponse,
        SignedTransferPackage, TransferSignature, TransferTarget, UnsignedTransferPackage,
    },
    persist::ObjectCacheRepository,
    sdk::BreezSdk,
    signer::{ExternalPrepareTransferRequest, ExternalPreparedTransfer, ExternalSignedQuote},
    utils::payments::enrich_payment_conversions,
};

use super::{conversion, validation};

/// What publishing a signed package produced: one payment per recipient for a
/// batch package, exactly one for every other kind.
pub(in crate::sdk) enum PublishOutcome {
    SwapCompleted,
    Sent(Vec<Payment>),
    Replayed(Vec<Payment>),
}

#[expect(clippy::too_many_lines, reason = "one match over every package kind")]
pub(in crate::sdk) async fn publish_signed_package(
    sdk: &BreezSdk,
    signed_package: &SignedTransferPackage,
) -> Result<PublishOutcome, SdkError> {
    let cache = ObjectCacheRepository::new(sdk.storage.clone());
    let res = match (&signed_package.unsigned, &signed_package.signature) {
        (UnsignedTransferPackage::Swap { .. }, TransferSignature::Transfer { .. }) => {
            // Idempotent at the spark-wallet layer via the swap's transfer_id: a
            // re-publish (retry or crash after submit) detects the existing
            // transfer and returns without re-submitting.
            super::client_signing::submit_swap(sdk, signed_package).await?;
            return Ok(PublishOutcome::SwapCompleted);
        }
        (
            UnsignedTransferPackage::Transfer {
                prepare_transfer,
                amount_sat,
                fee_sat,
                target,
                ..
            },
            TransferSignature::Transfer {
                signed,
                signed_quote,
            },
        ) => {
            if let Some(payment) = sdk
                .lightning_sender
                .replayed_payment(&prepare_transfer.transfer_id)
                .await
            {
                return Ok(PublishOutcome::Replayed(vec![payment]));
            }
            deferred_transfer_send(
                sdk,
                prepare_transfer,
                signed,
                signed_quote.as_ref(),
                *amount_sat,
                *fee_sat,
                target,
            )
            .await
        }
        (
            UnsignedTransferPackage::Token {
                prepare_token_transaction,
                token_context,
                is_swap,
                ..
            },
            TransferSignature::Token { signed },
        ) => {
            let package_id = hex::encode(&prepare_token_transaction.digest);
            if *is_swap {
                return publish_token_consolidation(
                    sdk,
                    &cache,
                    &package_id,
                    token_context,
                    signed,
                )
                .await;
            }
            if let Ok(Some(payment_id)) = cache.fetch_published_package(&package_id).await
                && let Ok(payment) = sdk.storage.get_payment_by_id(payment_id).await
            {
                return Ok(PublishOutcome::Replayed(vec![payment]));
            }
            let res = spark_address::send_token_signed(sdk, token_context, signed).await?;
            record_published_package(&cache, &package_id, &res.payment.id).await;
            Ok(res)
        }
        (
            UnsignedTransferPackage::TokenBatch {
                prepare_token_transaction,
                token_context,
                is_swap,
                ..
            },
            TransferSignature::Token { signed },
        ) => {
            let package_id = hex::encode(&prepare_token_transaction.digest);
            if *is_swap {
                return publish_token_consolidation(
                    sdk,
                    &cache,
                    &package_id,
                    token_context,
                    signed,
                )
                .await;
            }
            // A published package is never broadcast again: its outputs are spent,
            // so a failed replay returns its own error.
            if let Ok(Some(payment_id)) = cache.fetch_published_package(&package_id).await {
                let payments = batch::payments_for_published_batch(sdk, payment_id).await?;
                return Ok(PublishOutcome::Replayed(payments));
            }
            let payments = batch::send_signed(sdk, token_context, signed).await?;
            // Only the first id is recorded: the rest are recovered through the
            // transaction hash it carries.
            if let Some(payment) = payments.first() {
                record_published_package(&cache, &package_id, &payment.id).await;
            }
            return Ok(PublishOutcome::Sent(payments));
        }
        _ => {
            return Err(SdkError::InvalidInput(
                "signature does not match the unsigned package".to_string(),
            ));
        }
    }?;
    Ok(PublishOutcome::Sent(vec![res.payment]))
}

/// Publishes a package that consolidates our own token outputs instead of paying
/// anyone, which both token package kinds can turn out to be.
async fn publish_token_consolidation(
    sdk: &BreezSdk,
    cache: &ObjectCacheRepository,
    package_id: &str,
    token_context: &[u8],
    signed: &crate::signer::ExternalPreparedTokenTransaction,
) -> Result<PublishOutcome, SdkError> {
    if let Ok(Some(_)) = cache.fetch_published_package(package_id).await {
        return Ok(PublishOutcome::SwapCompleted);
    }
    spark_address::broadcast_signed_token_package(sdk, token_context, signed).await?;
    record_published_package(cache, package_id, "consolidation").await;
    Ok(PublishOutcome::SwapCompleted)
}

/// Records that a token package was published, so a re-publish replays its
/// payments instead of spending the same outputs again.
///
/// A token transaction is queryable at the operator only by its final hash,
/// which is computed during broadcast and so is unknown from the package after a
/// crash. A crash between the broadcast and this record is therefore not
/// recoverable from the package: the integrator must reconcile local state
/// (sync) before rebuilding, or the retry fails on the already-spent outputs
/// rather than double-spending.
async fn record_published_package(
    cache: &ObjectCacheRepository,
    package_id: &str,
    payment_id: &str,
) {
    if let Err(e) = cache.save_published_package(package_id, payment_id).await {
        warn!("Failed to record the published token package: {e:?}");
    }
}

pub(in crate::sdk::payments) async fn publish_signed_transfer_package(
    sdk: &BreezSdk,
    signed_package: &SignedTransferPackage,
) -> Result<PublishSignedTransferPackageResponse, SdkError> {
    if matches!(
        &signed_package.unsigned,
        UnsignedTransferPackage::TokenPull { .. }
    ) {
        return Err(SdkError::InvalidInput(
            "Pull packages must be published with publish_signed_pull_package".to_string(),
        ));
    }
    if matches!(
        &signed_package.unsigned,
        UnsignedTransferPackage::Transfer {
            target: TransferTarget::Lightning {
                lnurl_pay: Some(_),
                ..
            },
            ..
        }
    ) {
        return Err(SdkError::InvalidInput(
            "LNURL pay packages must be published with publish_signed_lnurl_pay_package"
                .to_string(),
        ));
    }
    // Which response shape to return follows the kind of package that was
    // published, not how many payments came out: a batch of one recipient is
    // still a batch.
    let is_batch = matches!(
        signed_package.unsigned,
        UnsignedTransferPackage::TokenBatch { .. }
    );
    match publish_signed_package(sdk, signed_package).await? {
        PublishOutcome::SwapCompleted => Ok(PublishSignedTransferPackageResponse::SwapCompleted),
        PublishOutcome::Replayed(payments) => transfer_package_response(is_batch, payments),
        PublishOutcome::Sent(payments) => {
            emit_payments(sdk, &payments).await;
            transfer_package_response(is_batch, payments)
        }
    }
}

/// Shapes the payments a package produced into the response its kind calls for:
/// every payment for a batch, the single one for anything else.
fn transfer_package_response(
    is_batch: bool,
    payments: Vec<Payment>,
) -> Result<PublishSignedTransferPackageResponse, SdkError> {
    if is_batch {
        return Ok(PublishSignedTransferPackageResponse::PaymentsSent { payments });
    }
    let payment = payments
        .into_iter()
        .next()
        .ok_or_else(|| SdkError::Generic("published package produced no payment".to_string()))?;
    Ok(PublishSignedTransferPackageResponse::PaymentSent { payment })
}

/// Raises a payment event for each of a published package's payments.
pub(in crate::sdk) async fn emit_payments(sdk: &BreezSdk, payments: &[Payment]) {
    for payment in payments {
        sdk.event_emitter
            .emit(&SdkEvent::from_payment(payment.clone()))
            .await;
    }
}

async fn deferred_transfer_send(
    sdk: &BreezSdk,
    prepare_transfer: &ExternalPrepareTransferRequest,
    signed: &ExternalPreparedTransfer,
    signed_quote: Option<&ExternalSignedQuote>,
    amount_sat: u64,
    fee_sat: u64,
    target: &TransferTarget,
) -> Result<SendPaymentResponse, SdkError> {
    match target {
        TransferTarget::Lightning {
            bolt11,
            fee_quote: Some(fee_quote),
            completion_timeout_secs,
            ..
        } => {
            let signed_quote = signed_quote.ok_or_else(|| {
                SdkError::InvalidInput(
                    "The package is priced by a fee quote, but its signature over the quote \
                     is missing"
                        .to_string(),
                )
            })?;
            bolt11::send_signed_quoted(
                sdk,
                prepare_transfer,
                signed,
                signed_quote,
                bolt11,
                fee_quote,
                amount_sat,
                *completion_timeout_secs,
            )
            .await
        }
        TransferTarget::Spark { spark_invoice, .. } => {
            spark_address::send_signed(sdk, prepare_transfer, signed, spark_invoice.clone()).await
        }
        TransferTarget::Lightning {
            bolt11,
            fee_policy,
            completion_timeout_secs,
            ..
        } => {
            bolt11::send_signed(
                sdk,
                prepare_transfer,
                signed,
                bolt11,
                amount_sat,
                fee_sat,
                *fee_policy,
                *completion_timeout_secs,
            )
            .await
        }
        TransferTarget::CoopExit {
            address,
            fee_quote,
            confirmation_speed,
        } => {
            bitcoin_address::send_signed(
                sdk,
                prepare_transfer,
                signed,
                address,
                amount_sat,
                confirmation_speed,
                fee_quote,
            )
            .await
        }
    }
}

// Top-level dispatcher for `send_payment`: routes between the convert-then-send
// pipeline and the direct send, then emits the payment event.
//
// Send-with-token-conversion pipeline (orchestrate_send → ...):
//
//   1. validate idempotency key + check existing payment by key
//   2. no conversion_estimate → send_internal directly, return
//   3. acquire stable-balance payment guard (suppresses auto-convert)
//   4. execute_pre_send_conversion: decide AmountIn vs MinAmountOut, dispatch to
//      send::<type>::convert_token (per-type fee shape)
//   5. complete_conversion_and_send: wait for the conversion receive payment,
//      compute amount_override, send_internal, link children, persist Completed,
//      fetch payment with conversion details
//   6. emit payment event (unless suppressed)
pub(in crate::sdk) async fn orchestrate_send(
    sdk: &BreezSdk,
    request: SendPaymentRequest,
    mut suppress_payment_event: bool,
    amount_override: Option<u64>,
) -> Result<SendPaymentResponse, SdkError> {
    let token_identifier = request.prepare_response.token_identifier.clone();

    // Token transfers have no idempotency hook; retrying would re-spend the
    // source. Sats-only sends are covered by the provider's TransferId.
    let has_token_leg =
        token_identifier.is_some() || request.prepare_response.conversion_estimate.is_some();
    if request.idempotency_key.is_some() && has_token_leg {
        return Err(SdkError::InvalidInput(
            "Idempotency key is not supported for payments with a token \
             transfer leg (direct token send or AMM conversion)."
                .to_string(),
        ));
    }
    if let Some(idempotency_key) = &request.idempotency_key {
        // If an idempotency key is provided, check if a payment with that id already exists.
        // Storage carries only the conversion's status, so the `conversions` array is derived
        // here, matching the shape the first call returned. Only a missing payment may fall
        // through to sending: a failure to derive degrades the response instead, since
        // re-sending is what this guard exists to prevent.
        if let Some(mut payment) = sdk.lightning_sender.replayed_payment(idempotency_key).await {
            if let Err(e) = enrich_payment_conversions(&mut payment, &sdk.storage).await {
                warn!(
                    "Failed to derive conversion details for payment {}: {e:?}",
                    payment.id
                );
            }
            return Ok(SendPaymentResponse { payment });
        }
    }
    // Before conversion, which a resend would otherwise repeat for nothing.
    let resuming = match bolt11::prior_send(sdk, &request).await? {
        Some(bolt11::PriorSend::Recorded(mut payment)) => {
            if let Err(e) = enrich_payment_conversions(&mut payment, &sdk.storage).await {
                warn!(
                    "Failed to derive conversion details for payment {}: {e:?}",
                    payment.id
                );
            }
            return Ok(SendPaymentResponse { payment: *payment });
        }
        Some(bolt11::PriorSend::Pending) => true,
        None => false,
    };
    // Before conversion, so tokens are not converted for an expired invoice. A
    // pending send is resumed whatever the invoice's expiry, as on sync.
    if let SendPaymentMethod::Bolt11Invoice {
        invoice_details, ..
    } = &request.prepare_response.payment_method
        && !resuming
    {
        validation::validate_bolt11_invoice_not_expired(invoice_details)?;
    }
    // The first send converted already, and resuming needs none of it.
    let conversion_estimate = request
        .prepare_response
        .conversion_estimate
        .clone()
        .filter(|_| !resuming);
    // Perform the send payment, with conversion if requested
    let res = if let Some(ConversionEstimate {
        options: conversion_options,
        ..
    }) = &conversion_estimate
    {
        Box::pin(conversion::convert_token_send_payment_internal(
            sdk,
            conversion_options,
            &request,
            amount_override,
            &mut suppress_payment_event,
        ))
        .await
    } else {
        Box::pin(send_internal(sdk, &request, amount_override)).await
    };
    // Emit payment status event. Client runtime listens to payment events
    // and schedules a wallet-state refresh when background sync is active.
    if let Ok(response) = &res
        && !suppress_payment_event
    {
        // Emit the payment with metadata already included
        sdk.event_emitter
            .emit(&SdkEvent::from_payment(response.payment.clone()))
            .await;
    }
    res
}

pub(super) async fn send_internal(
    sdk: &BreezSdk,
    request: &SendPaymentRequest,
    amount_override: Option<u64>,
) -> Result<SendPaymentResponse, SdkError> {
    let amount = request.prepare_response.amount;
    let token_identifier = request.prepare_response.token_identifier.clone();

    match &request.prepare_response.payment_method {
        SendPaymentMethod::SparkAddress { address, .. } => {
            Box::pin(spark_address::send(
                sdk,
                address,
                token_identifier,
                amount_override.map_or(amount, u128::from),
                request.options.as_ref(),
                request.idempotency_key.clone(),
            ))
            .await
        }
        SendPaymentMethod::SparkInvoice {
            spark_invoice_details,
            ..
        } => {
            spark_invoice::send(
                sdk,
                &spark_invoice_details.invoice,
                request,
                amount_override.map_or(amount, u128::from),
            )
            .await
        }
        SendPaymentMethod::Bolt11Invoice {
            invoice_details,
            spark_transfer_fee_sats,
            lightning_fee_sats,
            fee_quote,
        } => {
            Box::pin(bolt11::send(
                sdk,
                invoice_details,
                *spark_transfer_fee_sats,
                *lightning_fee_sats,
                fee_quote.as_ref(),
                request,
                amount_override,
                amount,
            ))
            .await
        }
        SendPaymentMethod::BitcoinAddress { address, fee_quote } => {
            Box::pin(bitcoin_address::send(
                sdk,
                address,
                fee_quote,
                request,
                amount_override,
            ))
            .await
        }
        method @ SendPaymentMethod::CrossChainAddress { .. } => {
            cross_chain::send(
                sdk,
                method,
                token_identifier,
                request.idempotency_key.clone(),
            )
            .await
        }
    }
}
