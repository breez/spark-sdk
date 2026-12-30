use std::str::FromStr;

use breez_sdk_common::lnurl::{
    error::LnurlError,
    pay::{CallbackResponse, ValidatedCallbackResponse, validate_lnurl_pay},
};
use spark_wallet::TransferId;
use tracing::{info, warn};
use utils::amount::sat_to_msat;

use crate::{
    ConversionEstimate, ConversionPurpose, ConversionType, FeePolicy, InputType, LnurlPayContext,
    LnurlPayInfo, LnurlPayRequest, LnurlPayRequestDetails, LnurlPayResponse,
    PrepareLnurlPayRequest, PrepareLnurlPayResponse, PublishSignedLnurlPayResponse,
    SendPaymentMethod, SendPaymentOptions, SignedTransferPackage, SuccessAction, TransferTarget,
    UnsignedTransferPackage,
    error::SdkError,
    events::SdkEvent,
    models::{PrepareSendPaymentResponse, SendPaymentRequest},
    persist::PaymentMetadata,
    sdk::{
        BreezSdk,
        helpers::process_success_action,
        payments::{client_signing, conversion, send, validation},
    },
    utils::{fees, payments::insert_payment_metadata_with_cache_fallback},
};

/// Validates an LNURL pay request and returns the (possibly upgraded) fee policy.
///
/// Synchronous, input-only checks. Async checks (LNURL min/max sendable, post-conversion
/// dust, converter availability) stay in the prepare flow.
fn validate_request(request: &PrepareLnurlPayRequest) -> Result<(), SdkError> {
    validation::validate_amount(Some(request.amount))?;
    validation::validate_fee_policy_for_conversion(
        request.fee_policy,
        request.conversion_options.as_ref(),
    )?;

    // Token-denominated LNURL pay (`token_identifier` set) requires
    // `FeesIncluded`: the conversion output is the only sat budget, so fees
    // must come out of it.
    if request.token_identifier.is_some() && request.fee_policy != Some(FeePolicy::FeesIncluded) {
        return Err(SdkError::InvalidInput(
            "Token conversion with token_identifier requires FeesIncluded fee policy".to_string(),
        ));
    }

    Ok(())
}

pub(super) async fn prepare(
    sdk: &BreezSdk,
    request: PrepareLnurlPayRequest,
) -> Result<PrepareLnurlPayResponse, SdkError> {
    validate_request(&request)?;
    let fee_policy = request.fee_policy.unwrap_or_default();

    // Only run the token-conversion estimator when a ToBitcoin conversion is
    // actually configured. Otherwise the request is plain sats and the user's
    // amount passes through with no estimate attached.
    let (estimated_sats, conversion_estimate) = match request.conversion_options.as_ref() {
        Some(opts) if matches!(opts.conversion_type, ConversionType::ToBitcoin { .. }) => {
            conversion::estimate_sats_from_token_conversion(
                sdk,
                opts,
                &ConversionPurpose::OngoingPayment {
                    payment_request: request.pay_request.url.clone(),
                },
                request.token_identifier.as_ref(),
                request.amount,
                fee_policy,
            )
            .await?
        }
        _ => (request.amount, None),
    };

    // If the user is denominating in tokens (`token_identifier` set), the
    // conversion must be available — otherwise the request.amount (in token
    // units) would be silently treated as sats by the sats branch below.
    if request.token_identifier.is_some() && conversion_estimate.is_none() {
        return Err(SdkError::InvalidInput(
            "Token conversion is not available for the requested token and amount".to_string(),
        ));
    }
    // `amount` switches from token base units to sats post-conversion.
    // `fee_policy` is already validated; for token-denominated requests it's
    // guaranteed `FeesIncluded` by `validate_request`.
    let amount = estimated_sats;

    // FeesIncluded uses the double-query approach
    if fee_policy == FeePolicy::FeesIncluded {
        let amount_sats: u64 = amount
            .try_into()
            .map_err(|_| SdkError::InvalidInput("Amount too large for LNURL".to_string()))?;
        return prepare_fees_included(sdk, request, amount_sats, conversion_estimate).await;
    }

    // Regular send (no FeesIncluded, no conversion)
    let amount_sats: u64 = amount
        .try_into()
        .map_err(|_| SdkError::InvalidInput("Amount too large for LNURL".to_string()))?;

    let success_data = query_lnurl_invoice(sdk, &request, sat_to_msat(amount_sats)).await?;

    let prepare_response = sdk
        .prepare_send_payment(crate::PrepareSendPaymentRequest {
            payment_request: crate::PaymentRequest::Input {
                input: success_data.pr,
            },
            amount: Some(u128::from(amount_sats)),
            token_identifier: request.token_identifier.clone(),
            conversion_options: request.conversion_options.clone(),
            fee_policy: None,
        })
        .await?;

    let SendPaymentMethod::Bolt11Invoice {
        invoice_details,
        lightning_fee_sats,
        ..
    } = prepare_response.payment_method
    else {
        return Err(SdkError::Generic(
            "Expected Bolt11Invoice payment method".to_string(),
        ));
    };

    Ok(PrepareLnurlPayResponse {
        amount_sats,
        comment: request.comment,
        pay_request: request.pay_request,
        invoice_details,
        fee_sats: lightning_fee_sats,
        success_action: success_data.success_action.map(From::from),
        conversion_estimate: prepare_response.conversion_estimate,
        fee_policy,
    })
}

/// Prepares an LNURL pay `FeesIncluded` operation using a double-query approach.
///
/// This method:
/// 1. Validates amount doesn't exceed LNURL `max_sendable`
/// 2. First query: gets invoice for full amount to estimate fees
/// 3. Calculates actual send amount (amount - estimated fee)
/// 4. Second query: gets invoice for actual amount
/// 5. Returns the prepare response with the second invoice
async fn prepare_fees_included(
    sdk: &BreezSdk,
    request: PrepareLnurlPayRequest,
    amount_sats: u64,
    conversion_estimate: Option<ConversionEstimate>,
) -> Result<PrepareLnurlPayResponse, SdkError> {
    // 1. Validate amount is within LNURL limits
    let min_sendable_sats = fees::check_lnurl_sendable_range(
        amount_sats,
        request.pay_request.min_sendable,
        request.pay_request.max_sendable,
    )?;

    // 2. First query: get invoice for full amount to estimate fees.
    // Note: we don't intend to pay this invoice, it's only for fee estimation.
    let first_data = query_lnurl_invoice(sdk, &request, sat_to_msat(amount_sats)).await?;

    // 3. Get fee estimate for first invoice
    let first_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(&first_data.pr, None)
        .await?;

    // 4. Calculate actual send amount (amount - fee)
    let actual_amount =
        fees::lnurl_fees_included_invoice_amount(amount_sats, first_fee, min_sendable_sats)?;

    // 5. Second query: get invoice for actual amount (back-to-back, no delay).
    let success_data = query_lnurl_invoice(sdk, &request, sat_to_msat(actual_amount)).await?;

    // 6. Get actual fee for the smaller invoice
    let actual_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(&success_data.pr, None)
        .await?;

    fees::check_lnurl_fee_not_increased(first_fee, actual_fee)?;

    // Parse the invoice to get details
    let parsed = sdk.parse(&success_data.pr).await?;
    let InputType::Bolt11Invoice(invoice_details) = parsed else {
        return Err(SdkError::Generic(
            "Expected Bolt11 invoice from LNURL".to_string(),
        ));
    };

    info!(
        "LNURL FeesIncluded prepared: amount={amount_sats}, receiver_amount={actual_amount}, fee={first_fee}"
    );

    Ok(PrepareLnurlPayResponse {
        amount_sats,
        comment: request.comment,
        pay_request: request.pay_request,
        invoice_details,
        fee_sats: first_fee,
        success_action: success_data.success_action.map(From::from),
        conversion_estimate,
        fee_policy: FeePolicy::FeesIncluded,
    })
}

#[allow(clippy::too_many_lines)]
pub(super) async fn send(
    sdk: &BreezSdk,
    request: LnurlPayRequest,
) -> Result<LnurlPayResponse, SdkError> {
    // A retry of a payment that went through returns it before anything that
    // can fail, like a fee that changed since, or the app may prepare again
    // under a new key and pay twice.
    if let Some(idempotency_key) = &request.idempotency_key
        && let Some(payment) = sdk.lightning_sender.replayed_payment(idempotency_key).await
    {
        return finalize_lnurl_pay(
            sdk,
            payment,
            request.prepare_response.pay_request,
            request.prepare_response.comment,
            request.prepare_response.success_action,
            false,
        )
        .await;
    }

    sdk.maybe_ensure_spark_private_mode_initialized().await?;

    let is_fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;

    // For FeesIncluded, extract amount from the invoice (set during prepare)
    let receiver_amount_sats = fees::lnurl_receiver_amount_sats(
        request.prepare_response.fee_policy,
        request.prepare_response.invoice_details.amount_msat,
        request.prepare_response.amount_sats,
    )?;

    // An invoice carrying a Spark address can be paid over Spark for free, so
    // the send and any conversion before it are sized for that route.
    let spark_transfer_fee_sats = sdk
        .spark_wallet
        .extract_spark_address(&request.prepare_response.invoice_details.invoice.bolt11)?
        .map(|_| 0);
    let (is_spark_route, _) = fees::bolt11_route_fee(
        sdk.config.prefer_spark_over_lightning,
        spark_transfer_fee_sats,
        request.prepare_response.fee_sats,
    );

    // Calculate amount override for FeesIncluded operations. Over Spark the
    // Lightning fee is not paid, so the whole prepared amount goes out.
    let amount_override = if is_fees_included && is_spark_route {
        Some(request.prepare_response.amount_sats)
    } else if is_fees_included {
        // Re-estimate current fee for the invoice
        let current_fee = sdk
            .spark_wallet
            .fetch_lightning_send_fee_estimate(
                &request.prepare_response.invoice_details.invoice.bolt11,
                None,
            )
            .await?;

        // fees_included_fee = first_fee (from prepare), which is the total we need to pay in fees
        let fees_included_fee = request.prepare_response.fee_sats;

        // Reconcile the prepare-time fee against the re-estimated fee, overpaying
        // by the difference to respect the prepared amount.
        let overpayment = fees::fee_overpayment(fees_included_fee, current_fee, 0)?;

        if overpayment > 0 {
            tracing::info!(
                overpayment_sats = overpayment,
                fees_included_fee_sats = fees_included_fee,
                current_fee_sats = current_fee,
                "FeesIncluded fee overpayment applied"
            );
        }
        Some(receiver_amount_sats.saturating_add(overpayment))
    } else {
        None
    };

    // For conversions, use FeesIncluded so the send path deducts fees from
    // the post-conversion balance. For non-conversion FeesIncluded, the LNURL
    // flow handles fees via invoice sizing and amount_override.
    let has_conversion = request.prepare_response.conversion_estimate.is_some();
    let internal_fee_policy = if is_fees_included && has_conversion {
        FeePolicy::FeesIncluded
    } else {
        FeePolicy::FeesExcluded
    };
    let send_amount = conversion_send_amount(&request.prepare_response, receiver_amount_sats);

    // Save the LNURL metadata under the payment id before sending, so that a
    // payment found by sync after a lost response still shows it. The payment
    // id is the idempotency key, so use the caller's or create one. Sends with
    // a conversion can't take an idempotency key, so they save it after.
    let idempotency_key = if has_conversion {
        request.idempotency_key
    } else {
        let transfer_id = match request.idempotency_key.as_deref() {
            Some(key) => TransferId::from_str(key)?,
            None => TransferId::generate(),
        };
        save_lnurl_pay_metadata(
            sdk,
            transfer_id.to_string(),
            &request.prepare_response.pay_request,
            request.prepare_response.comment.clone(),
            request.prepare_response.success_action.clone(),
        )
        .await?;
        Some(transfer_id.to_string())
    };

    let payment = Box::pin(send::orchestrate_send(
        sdk,
        SendPaymentRequest {
            prepare_response: PrepareSendPaymentResponse {
                payment_method: SendPaymentMethod::Bolt11Invoice {
                    invoice_details: request.prepare_response.invoice_details,
                    spark_transfer_fee_sats,
                    lightning_fee_sats: request.prepare_response.fee_sats,
                },
                amount: u128::from(send_amount),
                // LNURL always sends sats — token_identifier is None on the
                // internal PrepareSendPaymentResponse even when a conversion
                // is present (the token info is in conversion_estimate).
                token_identifier: None,
                conversion_estimate: request.prepare_response.conversion_estimate,
                fee_policy: internal_fee_policy,
            },
            // The Spark preference goes in explicitly: a conversion reads it
            // only from the options when sizing for the fee.
            options: Some(SendPaymentOptions::Bolt11Invoice {
                prefer_spark: sdk.config.prefer_spark_over_lightning,
                completion_timeout_secs: None,
            }),
            idempotency_key,
        },
        true,
        // For conversions, don't pass amount_override — let
        // complete_conversion_and_send compute it from sats_change.
        // For non-conversions, use the LNURL-computed override.
        if has_conversion {
            None
        } else {
            amount_override
        },
    ))
    .await?
    .payment;

    finalize_lnurl_pay(
        sdk,
        payment,
        request.prepare_response.pay_request,
        request.prepare_response.comment,
        request.prepare_response.success_action,
        true,
    )
    .await
}

/// Saves the LNURL metadata for a payment that is about to be sent. The
/// processed success action needs the sent payment, so it is added after.
async fn save_lnurl_pay_metadata(
    sdk: &BreezSdk,
    payment_id: String,
    pay_request: &LnurlPayRequestDetails,
    comment: Option<String>,
    success_action: Option<SuccessAction>,
) -> Result<(), SdkError> {
    let lnurl_info = LnurlPayInfo {
        ln_address: pay_request.address.clone(),
        comment,
        domain: Some(pay_request.domain.clone()),
        metadata: Some(pay_request.metadata_str.clone()),
        processed_success_action: None,
        raw_success_action: success_action,
    };
    sdk.storage
        .insert_payment_metadata(
            payment_id,
            PaymentMetadata {
                lnurl_description: lnurl_info.extract_description(),
                lnurl_pay_info: Some(lnurl_info),
                ..Default::default()
            },
        )
        .await?;
    Ok(())
}

/// The amount an LNURL send hands to the send flow. A conversion quoted for
/// a minimum output converts for that amount plus the fee, so it gets the
/// invoice amount and the fee is added once. A conversion run on its input
/// keeps the prepared amount, from which the send takes the fee.
fn conversion_send_amount(
    prepare_response: &PrepareLnurlPayResponse,
    receiver_amount_sats: u64,
) -> u64 {
    let Some(estimate) = prepare_response.conversion_estimate.as_ref() else {
        return receiver_amount_sats;
    };
    if conversion::uses_amount_in(u128::from(prepare_response.amount_sats), Some(estimate)) {
        prepare_response.amount_sats
    } else {
        receiver_amount_sats
    }
}

async fn finalize_lnurl_pay(
    sdk: &BreezSdk,
    mut payment: crate::Payment,
    pay_request: LnurlPayRequestDetails,
    comment: Option<String>,
    success_action: Option<SuccessAction>,
    emit: bool,
) -> Result<LnurlPayResponse, SdkError> {
    let processed_success_action =
        process_success_action(&payment, success_action.clone().map(Into::into).as_ref())?;

    let lnurl_info = LnurlPayInfo {
        ln_address: pay_request.address,
        comment,
        domain: Some(pay_request.domain),
        metadata: Some(pay_request.metadata_str),
        processed_success_action: processed_success_action.clone().map(From::from),
        raw_success_action: success_action,
    };
    let lnurl_description = lnurl_info.extract_description();

    // The cache key is the identifier the next sync looks cached metadata up by.
    let cache_key = match &mut payment.details {
        Some(crate::PaymentDetails::Lightning {
            lnurl_pay_info,
            description,
            invoice,
            ..
        }) => {
            *lnurl_pay_info = Some(lnurl_info.clone());
            description.clone_from(&lnurl_description);
            invoice.clone()
        }
        // When the LNURL server includes a Spark routing hint, the payment
        // is routed via Spark transfer. The Spark variant doesn't carry
        // lnurl fields, so we just persist the metadata separately below.
        Some(crate::PaymentDetails::Spark { .. }) => payment.id.clone(),
        _ => {
            return Err(SdkError::Generic(
                "Expected Lightning or Spark payment details".to_string(),
            ));
        }
    };

    // Persist the metadata unconditionally: it is an idempotent upsert, so a
    // replay still heals a first attempt that crashed after the payment was
    // stored but before its LNURL metadata was persisted. The payment has gone
    // out, so a failed write is logged rather than returned.
    if let Err(e) = insert_payment_metadata_with_cache_fallback(
        &sdk.storage,
        payment.id.clone(),
        &cache_key,
        PaymentMetadata {
            lnurl_pay_info: Some(lnurl_info),
            lnurl_description,
            ..Default::default()
        },
    )
    .await
    {
        warn!(
            "Failed to store LNURL metadata for payment {}: {e:?}",
            payment.id
        );
    }

    // Only emit on a fresh send; a replay must not re-emit the success event.
    if emit {
        sdk.event_emitter
            .emit(&SdkEvent::from_payment(payment.clone()))
            .await;
    }
    Ok(LnurlPayResponse {
        payment,
        success_action: processed_success_action.map(From::from),
    })
}

pub(super) async fn build_package(
    sdk: &BreezSdk,
    prepare_response: &PrepareLnurlPayResponse,
) -> Result<UnsignedTransferPackage, SdkError> {
    if prepare_response.conversion_estimate.is_some() {
        return Err(SdkError::InvalidInput(
            "client signing is not supported for conversion sends".to_string(),
        ));
    }

    let receiver_amount_sats = fees::lnurl_receiver_amount_sats(
        prepare_response.fee_policy,
        prepare_response.invoice_details.amount_msat,
        prepare_response.amount_sats,
    )?;

    let internal = PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::Bolt11Invoice {
            invoice_details: prepare_response.invoice_details.clone(),
            spark_transfer_fee_sats: None,
            lightning_fee_sats: prepare_response.fee_sats,
        },
        amount: u128::from(receiver_amount_sats),
        token_identifier: None,
        conversion_estimate: None,
        fee_policy: prepare_response.fee_policy,
    };

    let mut package = client_signing::build_unsigned_transfer_package(sdk, &internal, None).await?;
    if let UnsignedTransferPackage::Transfer {
        target: TransferTarget::Lightning { lnurl_pay, .. },
        ..
    } = &mut package
    {
        *lnurl_pay = Some(LnurlPayContext {
            pay_request: prepare_response.pay_request.clone(),
            comment: prepare_response.comment.clone(),
            success_action: prepare_response.success_action.clone(),
        });
    }
    Ok(package)
}

pub(super) async fn publish_signed_package(
    sdk: &BreezSdk,
    signed_package: SignedTransferPackage,
) -> Result<PublishSignedLnurlPayResponse, SdkError> {
    let context = match &signed_package.unsigned {
        UnsignedTransferPackage::Transfer {
            prepare_transfer,
            target:
                TransferTarget::Lightning {
                    lnurl_pay: Some(context),
                    ..
                },
            ..
        } => {
            // Same as `send`: save the LNURL metadata under the payment id,
            // which is the transfer id, before publishing.
            save_lnurl_pay_metadata(
                sdk,
                prepare_transfer.transfer_id()?.to_string(),
                &context.pay_request,
                context.comment.clone(),
                context.success_action.clone(),
            )
            .await?;
            Some(context.clone())
        }
        UnsignedTransferPackage::Swap { .. } => None,
        _ => {
            return Err(SdkError::InvalidInput(
                "package does not carry LNURL pay context; \
                 use publish_signed_transfer_package"
                    .to_string(),
            ));
        }
    };

    let (payments, fresh_send) = match send::publish_signed_package(sdk, &signed_package).await? {
        send::PublishOutcome::SwapCompleted => {
            return Ok(PublishSignedLnurlPayResponse::SwapCompleted);
        }
        send::PublishOutcome::Sent(payments) => (payments, true),
        send::PublishOutcome::Replayed(payments) => (payments, false),
    };
    // An LNURL pay package is a lightning transfer, which pays a single payee.
    let [payment] = <[_; 1]>::try_from(payments).map_err(|payments: Vec<_>| {
        SdkError::Generic(format!(
            "LNURL pay package produced {} payments, expected one",
            payments.len()
        ))
    })?;
    let Some(context) = context else {
        return Err(SdkError::Generic(
            "swap package unexpectedly produced a payment".to_string(),
        ));
    };
    let response = finalize_lnurl_pay(
        sdk,
        payment,
        context.pay_request,
        context.comment,
        context.success_action,
        fresh_send,
    )
    .await?;
    Ok(PublishSignedLnurlPayResponse::PaymentSent { response })
}

/// Calls the LNURL pay endpoint for the given `amount_msat` and unwraps the
/// success branch into a `CallbackResponse`, mapping `EndpointError` into an
/// `SdkError`.
async fn query_lnurl_invoice(
    sdk: &BreezSdk,
    request: &PrepareLnurlPayRequest,
    amount_msat: u64,
) -> Result<CallbackResponse, SdkError> {
    let response = validate_lnurl_pay(
        sdk.lnurl_client.as_ref(),
        amount_msat,
        &request.comment,
        &request.pay_request.clone().into(),
        sdk.config.network.into(),
        request.validate_success_action_url,
        // DNS preflight of the callback host runs only when unproxied: with a
        // proxy the lookup would run outside it and leak hostnames.
        sdk.config.proxy.is_none(),
    )
    .await?;
    match response {
        ValidatedCallbackResponse::EndpointError { data } => {
            Err(LnurlError::EndpointError(data.reason).into())
        }
        ValidatedCallbackResponse::EndpointSuccess { data } => Ok(data),
    }
}

#[cfg(test)]
mod tests;
