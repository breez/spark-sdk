use std::str::FromStr;

use breez_sdk_common::lnurl::{
    error::LnurlError,
    pay::{CallbackResponse, ValidatedCallbackResponse, validate_lnurl_pay},
};
use spark_wallet::{SendQuoteAmount, TransferId};
use tracing::{debug, info, warn};
use utils::amount::sat_to_msat;

use crate::{
    ConversionEstimate, ConversionPurpose, ConversionType, FeePolicy, InputType, LightningFeeQuote,
    LnurlPayContext, LnurlPayInfo, LnurlPayRequest, LnurlPayRequestDetails, LnurlPayResponse,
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
    token_conversion::DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS,
    utils::{
        fees::{self, slippage_margin_sats},
        payments::insert_payment_metadata_with_cache_fallback,
    },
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
        fee_quote,
        ..
    } = prepare_response.payment_method
    else {
        return Err(SdkError::Generic(
            "Expected Bolt11Invoice payment method".to_string(),
        ));
    };
    let (lightning_fee_sats, fee_quote) = match fee_quote {
        Some(_) if pays_over_spark(sdk, &invoice_details.invoice.bolt11)? => (
            sdk.spark_wallet
                .fetch_lightning_send_fee_estimate(
                    &invoice_details.invoice.bolt11,
                    Some(amount_sats),
                )
                .await?,
            None,
        ),
        fee_quote => (lightning_fee_sats, fee_quote),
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
        fee_quote,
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

    let mut sizing_invoice = None;
    if sdk.quote_lightning_sends {
        match prepare_quoted_fees_included(
            sdk,
            &request,
            amount_sats,
            min_sendable_sats,
            conversion_estimate.as_ref(),
        )
        .await?
        {
            QuotedFeesIncluded::Quoted(response) => return Ok(*response),
            QuotedFeesIncluded::NoPartnerFee(invoice) => sizing_invoice = invoice,
        }
        debug!("Sending without a fee quote: it carries no partner fee");
    }

    // 2. First query: get invoice for full amount to estimate fees.
    // Note: we don't intend to pay this invoice, it's only for fee estimation.
    let first_data = match sizing_invoice {
        Some(invoice) => invoice,
        None => query_lnurl_invoice(sdk, &request, sat_to_msat(amount_sats)).await?,
    };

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
        // Unquoted: the send overpays the invoice to spend the whole amount.
        fee_quote: None,
    })
}

/// A `FeesIncluded` LNURL pay priced by a send quote, or, when it carries no
/// partner fee, the invoice it was sized with if that one is for the full
/// amount.
enum QuotedFeesIncluded {
    Quoted(Box<PrepareLnurlPayResponse>),
    NoPartnerFee(Option<CallbackResponse>),
}

/// A `FeesIncluded` LNURL pay priced by a send quote. The invoice is sized by
/// the fees quoted on paying the full amount, and the quote spends exactly
/// that amount on it: whatever the fees leave beyond the invoice goes to them.
///
/// With a conversion the sats are only known once it lands, so the invoice is
/// sized below the estimate by the conversion's slippage allowance and the
/// quote prices the invoice alone: whatever the conversion delivers beyond it
/// stays in the wallet.
async fn prepare_quoted_fees_included(
    sdk: &BreezSdk,
    request: &PrepareLnurlPayRequest,
    amount_sats: u64,
    min_sendable_sats: u64,
    conversion_estimate: Option<&ConversionEstimate>,
) -> Result<QuotedFeesIncluded, SdkError> {
    let budget_sats = match conversion_estimate {
        // A conversion of a token amount may deliver less than estimated.
        Some(estimate) if request.token_identifier.is_some() => {
            amount_sats.saturating_sub(slippage_margin_sats(
                estimate.amount_out,
                estimate
                    .options
                    .max_slippage_bps
                    .unwrap_or(DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS),
            ))
        }
        _ => amount_sats,
    };
    let sizing_invoice = query_lnurl_invoice(sdk, request, sat_to_msat(budget_sats)).await?;
    if pays_over_spark(sdk, &sizing_invoice.pr)? {
        return Ok(QuotedFeesIncluded::NoPartnerFee(
            (budget_sats == amount_sats).then_some(sizing_invoice),
        ));
    }
    let sizing_quote = sdk
        .spark_wallet
        .fetch_lightning_send_quote(&sizing_invoice.pr, SendQuoteAmount::Invoice, None)
        .await?;
    if !sizing_quote.carries_partner_fee() {
        return Ok(QuotedFeesIncluded::NoPartnerFee(
            (budget_sats == amount_sats).then_some(sizing_invoice),
        ));
    }
    let actual_amount = budget_sats.saturating_sub(
        sizing_quote
            .total_sats
            .saturating_sub(sizing_quote.amount_sats),
    );
    if actual_amount < min_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount after fees ({actual_amount} sats) is below LNURL minimum ({min_sendable_sats} sats)"
        )));
    }

    let success_data = query_lnurl_invoice(sdk, request, sat_to_msat(actual_amount)).await?;
    let quote_amount = if conversion_estimate.is_some() {
        SendQuoteAmount::Invoice
    } else {
        SendQuoteAmount::Total(amount_sats)
    };
    let quote = sdk
        .spark_wallet
        .fetch_lightning_send_quote(&success_data.pr, quote_amount, None)
        .await?;
    if quote.total_sats > budget_sats {
        return Err(SdkError::Generic(
            "The quoted fees exceed the amount to send".to_string(),
        ));
    }
    let InputType::Bolt11Invoice(invoice_details) = sdk.parse(&success_data.pr).await? else {
        return Err(SdkError::Generic(
            "Expected Bolt11 invoice from LNURL".to_string(),
        ));
    };
    let fee_sats = quote.total_sats.saturating_sub(quote.amount_sats);
    info!(
        "LNURL FeesIncluded quoted: amount={amount_sats}, receiver_amount={}, fee={fee_sats}",
        quote.amount_sats
    );

    Ok(QuotedFeesIncluded::Quoted(Box::new(
        PrepareLnurlPayResponse {
            amount_sats,
            comment: request.comment.clone(),
            pay_request: request.pay_request.clone(),
            invoice_details,
            fee_sats,
            success_action: success_data.success_action.map(From::from),
            conversion_estimate: conversion_estimate.cloned(),
            fee_policy: FeePolicy::FeesIncluded,
            fee_quote: Some(LightningFeeQuote::from(&quote)),
        },
    )))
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
        && let Ok(payment) = sdk.storage.get_payment_by_id(idempotency_key.clone()).await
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

    let is_fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;
    let has_conversion = request.prepare_response.conversion_estimate.is_some();
    // Conversions and quoted sends spend the whole prepared amount.
    let spends_amount =
        has_conversion || (is_fees_included && request.prepare_response.fee_quote.is_some());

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

    // For conversions, use FeesIncluded so the send path deducts fees from
    // the post-conversion balance, and for quoted sends so the quote spends
    // the whole amount. A quoted conversion's quote prices the invoice alone.
    // Otherwise the LNURL flow handles fees via invoice sizing and
    // amount_override.
    let quoted_conversion = has_conversion && request.prepare_response.fee_quote.is_some();
    let internal_fee_policy = if is_fees_included && spends_amount && !quoted_conversion {
        FeePolicy::FeesIncluded
    } else {
        FeePolicy::FeesExcluded
    };
    let send_amount = lnurl_send_amount(&request.prepare_response, receiver_amount_sats);

    // The LNURL metadata is saved under the payment id before sending, so that
    // a payment found by sync after a lost response still shows it.
    let quote_transfer_id = match &request.prepare_response.fee_quote {
        Some(fee_quote) if !is_spark_route => Some(send::bolt11::quote_transfer_id(fee_quote)?),
        _ => None,
    };
    let (metadata_payment_id, idempotency_key) =
        metadata_payment_id(request.idempotency_key, quote_transfer_id, has_conversion)?;

    let send_request = SendPaymentRequest {
        prepare_response: PrepareSendPaymentResponse {
            payment_method: SendPaymentMethod::Bolt11Invoice {
                invoice_details: request.prepare_response.invoice_details.clone(),
                spark_transfer_fee_sats,
                lightning_fee_sats: request.prepare_response.fee_sats,
                fee_quote: request.prepare_response.fee_quote.clone(),
            },
            amount: u128::from(send_amount),
            // LNURL always sends sats: token_identifier is None on the
            // internal PrepareSendPaymentResponse even when a conversion
            // is present (the token info is in conversion_estimate).
            token_identifier: None,
            conversion_estimate: request.prepare_response.conversion_estimate.clone(),
            fee_policy: internal_fee_policy,
        },
        // The Spark preference goes in explicitly: a conversion reads it
        // only from the options when sizing for the fee.
        options: Some(SendPaymentOptions::Bolt11Invoice {
            prefer_spark: sdk.config.prefer_spark_over_lightning,
            completion_timeout_secs: None,
        }),
        idempotency_key,
    };

    // A quoted send that went through without an idempotency key is found
    // under the transfer its quote fixes, and returned as a keyed one is above.
    if let Some(send::bolt11::PriorSend::Recorded(payment)) =
        send::bolt11::prior_send(sdk, &send_request).await?
    {
        return finalize_lnurl_pay(
            sdk,
            *payment,
            request.prepare_response.pay_request,
            request.prepare_response.comment,
            request.prepare_response.success_action,
            false,
        )
        .await;
    }

    sdk.maybe_ensure_spark_private_mode_initialized().await?;

    // Calculate amount override for unquoted FeesIncluded operations. Over
    // Spark the Lightning fee is not paid, so the whole prepared amount goes out.
    let amount_override = if is_fees_included && is_spark_route {
        Some(request.prepare_response.amount_sats)
    } else if is_fees_included && !spends_amount {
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

    if let Some(payment_id) = metadata_payment_id {
        save_lnurl_pay_metadata(
            sdk,
            payment_id,
            &request.prepare_response.pay_request,
            request.prepare_response.comment.clone(),
            request.prepare_response.success_action.clone(),
        )
        .await?;
    }

    let payment = Box::pin(send::orchestrate_send(
        sdk,
        send_request,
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

/// The id an LNURL send's payment will have, to save its metadata under before
/// sending, and the idempotency key to send with. The id is the caller's key,
/// or for an unkeyed quoted Lightning send the transfer its quote fixes, which
/// keeps it unkeyed so a retry finds it, else a generated key. Sends with a
/// conversion can't take an idempotency key, so they save it after.
fn metadata_payment_id(
    idempotency_key: Option<String>,
    quote_transfer_id: Option<TransferId>,
    has_conversion: bool,
) -> Result<(Option<String>, Option<String>), SdkError> {
    if has_conversion {
        return Ok((None, idempotency_key));
    }
    Ok(match (idempotency_key, quote_transfer_id) {
        (Some(key), _) => {
            let key = TransferId::from_str(&key)?.to_string();
            (Some(key.clone()), Some(key))
        }
        (None, Some(transfer_id)) => (Some(transfer_id.to_string()), None),
        (None, None) => {
            let key = TransferId::generate().to_string();
            (Some(key.clone()), Some(key))
        }
    })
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

/// The amount an LNURL send hands to the send flow. A fees-included fee quote
/// spends the whole prepared amount. A conversion quoted for a minimum output
/// converts for that amount plus the fee, so it gets the invoice amount and the
/// fee is added once. A conversion run on its input keeps the prepared amount,
/// from which the send takes the fee.
fn lnurl_send_amount(prepare_response: &PrepareLnurlPayResponse, receiver_amount_sats: u64) -> u64 {
    let Some(estimate) = prepare_response.conversion_estimate.as_ref() else {
        let quote_spends_amount = prepare_response.fee_policy == FeePolicy::FeesIncluded
            && prepare_response.fee_quote.is_some();
        return if quote_spends_amount {
            prepare_response.amount_sats
        } else {
            receiver_amount_sats
        };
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

    let receiver_amount_sats = if prepare_response.fee_quote.is_some() {
        // A fees-included quote spends the whole amount.
        prepare_response.amount_sats
    } else {
        fees::lnurl_receiver_amount_sats(
            prepare_response.fee_policy,
            prepare_response.invoice_details.amount_msat,
            prepare_response.amount_sats,
        )?
    };

    let internal = PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::Bolt11Invoice {
            invoice_details: prepare_response.invoice_details.clone(),
            spark_transfer_fee_sats: None,
            lightning_fee_sats: prepare_response.fee_sats,
            fee_quote: prepare_response.fee_quote.clone(),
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

/// Whether paying `invoice` goes by a direct Spark transfer, which no partner
/// fee prices: the app prefers Spark and the invoice carries a Spark address.
fn pays_over_spark(sdk: &BreezSdk, invoice: &str) -> Result<bool, SdkError> {
    Ok(sdk.config.prefer_spark_over_lightning
        && sdk.spark_wallet.extract_spark_address(invoice)?.is_some())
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
mod tests {
    use super::validate_request;
    use crate::{
        BitcoinNetwork, Bolt11Invoice, Bolt11InvoiceDetails, ConversionOptions, ConversionType,
        FeePolicy, LnurlPayRequestDetails, PaymentRequestSource, PrepareLnurlPayRequest,
        error::SdkError,
    };
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn pay_request_details() -> LnurlPayRequestDetails {
        LnurlPayRequestDetails {
            callback: "https://example.com/callback".to_string(),
            min_sendable: 1_000,
            max_sendable: 100_000_000_000,
            metadata_str: "[]".to_string(),
            comment_allowed: 0,
            domain: "example.com".to_string(),
            url: "https://example.com".to_string(),
            address: None,
            allows_nostr: None,
            nostr_pubkey: None,
        }
    }

    const BOLT11: &str = "lnbc_test";

    fn invoice_details() -> Bolt11InvoiceDetails {
        Bolt11InvoiceDetails {
            amount_msat: Some(9_970_000),
            description: None,
            description_hash: None,
            expiry: 3_600,
            invoice: Bolt11Invoice {
                bolt11: BOLT11.to_string(),
                source: PaymentRequestSource {
                    bip_21_uri: None,
                    bip_353_address: None,
                },
            },
            min_final_cltv_expiry_delta: 18,
            network: BitcoinNetwork::Signet,
            payee_pubkey: "02aa".to_string(),
            payment_hash: "11".repeat(32),
            payment_secret: "33".repeat(32),
            routing_hints: Vec::new(),
            timestamp: 1_700_000_000,
        }
    }

    fn request_with(
        amount: u128,
        token_identifier: Option<&str>,
        fee_policy: Option<FeePolicy>,
    ) -> PrepareLnurlPayRequest {
        PrepareLnurlPayRequest {
            amount,
            pay_request: pay_request_details(),
            comment: None,
            validate_success_action_url: None,
            token_identifier: token_identifier.map(String::from),
            conversion_options: None,
            fee_policy,
        }
    }

    fn to_bitcoin_options() -> ConversionOptions {
        ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "token123".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        }
    }

    fn from_bitcoin_options() -> ConversionOptions {
        ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            max_slippage_bps: None,
            completion_timeout_secs: None,
        }
    }

    // ---- Amount ----

    #[test_all]
    fn test_validate_lnurl_pay_amount_zero_rejected() {
        let request = request_with(0, None, None);
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("must be greater than 0"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_positive_amount_ok() {
        assert!(validate_request(&request_with(1_000, None, None)).is_ok());
    }

    // ---- FeesIncluded + FromBitcoin (shared rule) ----

    #[test_all]
    fn test_validate_lnurl_pay_fees_included_with_from_bitcoin_rejected() {
        let mut request = request_with(1_000, None, Some(FeePolicy::FeesIncluded));
        request.conversion_options = Some(from_bitcoin_options());
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("FeesIncluded cannot be combined with FromBitcoin"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_fees_included_with_to_bitcoin_ok() {
        let mut request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesIncluded));
        request.conversion_options = Some(to_bitcoin_options());
        assert!(validate_request(&request).is_ok());
    }

    // ---- Token-denominated requires FeesIncluded ----

    #[test_all]
    fn test_validate_lnurl_pay_token_identifier_with_fees_excluded_rejected() {
        let request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesExcluded));
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("requires FeesIncluded"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_token_identifier_with_default_fee_policy_rejected() {
        // None defaults to FeesExcluded, which is rejected for token-denominated.
        let request = request_with(1_000, Some("token123"), None);
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("requires FeesIncluded"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_token_identifier_with_fees_included_ok() {
        let request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesIncluded));
        assert!(validate_request(&request).is_ok());
    }

    #[test_all]
    fn test_validate_lnurl_pay_no_token_identifier_no_fee_policy_ok() {
        // Plain LNURL pay (no token, no fee policy) — must work.
        assert!(validate_request(&request_with(1_000, None, None)).is_ok());
    }

    #[test_all]
    fn test_metadata_payment_id() {
        use super::metadata_payment_id;
        use spark_wallet::TransferId;

        let key = TransferId::generate().to_string();
        let quoted = TransferId::generate();

        // The caller's key is the id and is sent, quoted or not.
        for quote in [None, Some(quoted.clone())] {
            assert_eq!(
                metadata_payment_id(Some(key.clone()), quote, false).unwrap(),
                (Some(key.clone()), Some(key.clone()))
            );
        }
        // An unkeyed quoted send stays unkeyed, under its quote's transfer.
        assert_eq!(
            metadata_payment_id(None, Some(quoted.clone()), false).unwrap(),
            (Some(quoted.to_string()), None)
        );
        // Any other unkeyed send gets a generated key.
        let (id, sent_key) = metadata_payment_id(None, None, false).unwrap();
        assert!(id.is_some());
        assert_eq!(id, sent_key);
        // A conversion saves after the send, and passes the key on as is.
        assert_eq!(
            metadata_payment_id(Some(key.clone()), Some(quoted), true).unwrap(),
            (None, Some(key))
        );
        assert!(metadata_payment_id(Some("not a uuid".to_string()), None, false).is_err());
    }

    #[test_all]
    fn test_lnurl_send_amount_table() {
        use super::lnurl_send_amount;
        use crate::{ConversionEstimate, LightningFeeQuote, PrepareLnurlPayResponse};

        let prepared =
            |amount_sats: u64, amount_out: Option<u128>, quoted: bool| PrepareLnurlPayResponse {
                amount_sats,
                comment: None,
                pay_request: pay_request_details(),
                fee_sats: 30,
                invoice_details: invoice_details(),
                success_action: None,
                conversion_estimate: amount_out.map(|amount_out| ConversionEstimate {
                    options: to_bitcoin_options(),
                    amount_in: 1_000,
                    amount_out,
                    fee: 0,
                    amount_adjustment: None,
                }),
                fee_policy: FeePolicy::FeesIncluded,
                fee_quote: quoted.then(|| LightningFeeQuote {
                    serialized_manifest: String::new(),
                    issuer_signature: String::new(),
                    expires_at: 0,
                    payment_msats: 0,
                }),
            };
        // (case, prepared_amount_sats, conversion_amount_out, quoted, receiver_amount_sats, expected)
        let cases = [
            ("no conversion", 10_000, None, false, 9_970, 9_970),
            // The quote's total is the prepared amount, the fee included.
            ("quoted, no conversion", 10_000, None, true, 9_970, 10_000),
            // The send adds the fee to the invoice amount, so 9_970 + 30 is
            // converted, not 10_030.
            (
                "min amount out with slack",
                10_000,
                Some(10_005),
                false,
                9_970,
                9_970,
            ),
            (
                "min amount out, one sat of slack",
                10_000,
                Some(10_001),
                false,
                9_970,
                9_970,
            ),
            // A quoted conversion's quote prices the invoice, and the send
            // adds its fee once, as unquoted.
            (
                "quoted, min amount out",
                10_000,
                Some(10_005),
                true,
                9_970,
                9_970,
            ),
            // Quoted exactly, as a token amount always is: the send takes
            // the fee out of what the conversion delivers.
            (
                "output equals prepared",
                10_000,
                Some(10_000),
                false,
                9_970,
                10_000,
            ),
            (
                "quoted, output equals prepared",
                10_000,
                Some(10_000),
                true,
                9_970,
                10_000,
            ),
            // Send all: the prepared amount adds the sat balance.
            ("send all", 12_000, Some(10_000), false, 11_970, 12_000),
        ];
        for (case, amount_sats, amount_out, quoted, receiver, expected) in cases {
            assert_eq!(
                lnurl_send_amount(&prepared(amount_sats, amount_out, quoted), receiver),
                expected,
                "{case}"
            );
        }
    }

    /// A retry of a sent payment, on an SDK whose operators and SSP are
    /// unreachable, so anything that re-estimates the fee fails it.
    #[cfg(all(feature = "sqlite", not(target_family = "wasm")))]
    mod replay {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        use super::{BOLT11, invoice_details, pay_request_details};
        use crate::{
            EventListener, FeePolicy, LnurlPayRequest, Network, Payment, PaymentDetails,
            PaymentMethod, PaymentStatus, PaymentType, PrepareLnurlPayResponse, SdkEvent, Seed,
            SparkConfig, SparkHtlcDetails, SparkHtlcStatus, SparkSigningOperator, SparkSspConfig,
            default_server_config, persist::ObjectCacheRepository, sdk::BreezSdk,
            sdk_builder::SdkBuilder,
        };

        const PAYMENT_ID: &str = "019b1f8e-5e0b-7b5c-9d43-2a1f3c4d5e6f";

        struct PaymentEvents(Arc<AtomicUsize>);

        #[macros::async_trait]
        impl EventListener for PaymentEvents {
            async fn on_event(&self, event: SdkEvent) {
                if matches!(
                    event,
                    SdkEvent::PaymentSucceeded { .. }
                        | SdkEvent::PaymentPending { .. }
                        | SdkEvent::PaymentFailed { .. }
                ) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        async fn offline_sdk() -> BreezSdk {
            offline_sdk_in(temp_storage_dir()).await
        }

        fn temp_storage_dir() -> String {
            std::env::temp_dir()
                .join(format!(
                    "breez-sdk-test-lnurl-replay-{}",
                    uuid::Uuid::new_v4()
                ))
                .to_string_lossy()
                .into_owned()
        }

        async fn offline_sdk_in(storage_dir: String) -> BreezSdk {
            let identifier = format!("{:064x}", 1);
            let public_key = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
            let mut config = default_server_config(Network::Signet);
            config.spark_config = Some(SparkConfig {
                coordinator_identifier: identifier.clone(),
                threshold: 1,
                signing_operators: vec![SparkSigningOperator {
                    id: 0,
                    identifier,
                    address: "https://signet-operator.invalid".to_string(),
                    identity_public_key: public_key.to_string(),
                    ca_cert_pem: None,
                }],
                ssp_config: SparkSspConfig {
                    base_url: "https://signet-ssp.invalid".to_string(),
                    identity_public_key: public_key.to_string(),
                    schema_endpoint: None,
                },
                expected_withdraw_bond_sats: 10_000,
                expected_withdraw_relative_block_locktime: 1_000,
                max_token_transaction_inputs: None,
            });
            let seed = Seed::Mnemonic {
                mnemonic: "abandon abandon abandon abandon abandon abandon abandon abandon \
                           abandon abandon abandon about"
                    .to_string(),
                passphrase: None,
            };
            SdkBuilder::new(config, seed)
                .with_rest_chain_service(
                    "https://signet-chain.invalid/api".to_string(),
                    crate::ChainApiType::Esplora,
                    None,
                )
                .with_default_storage(storage_dir)
                .build()
                .await
                .unwrap()
        }

        fn sent_payment() -> Payment {
            Payment {
                id: PAYMENT_ID.to_string(),
                payment_type: PaymentType::Send,
                status: PaymentStatus::Completed,
                amount: 9_970,
                fees: 30,
                timestamp: 1_700_000_000,
                method: PaymentMethod::Lightning,
                details: Some(PaymentDetails::Lightning {
                    description: None,
                    invoice: BOLT11.to_string(),
                    destination_pubkey: "02aa".to_string(),
                    htlc_details: SparkHtlcDetails {
                        payment_hash: "11".repeat(32),
                        preimage: Some("22".repeat(32)),
                        expiry_time: 0,
                        status: SparkHtlcStatus::PreimageShared,
                    },
                    lnurl_pay_info: None,
                    lnurl_withdraw_info: None,
                    lnurl_receive_metadata: None,
                    conversion_info: None,
                }),
                conversion_details: None,
            }
        }

        fn retry_request() -> LnurlPayRequest {
            LnurlPayRequest {
                prepare_response: PrepareLnurlPayResponse {
                    amount_sats: 10_000,
                    comment: Some("thanks".to_string()),
                    pay_request: pay_request_details(),
                    fee_sats: 30,
                    invoice_details: invoice_details(),
                    success_action: None,
                    conversion_estimate: None,
                    fee_policy: FeePolicy::FeesIncluded,
                    fee_quote: None,
                },
                idempotency_key: Some(PAYMENT_ID.to_string()),
            }
        }

        #[tokio::test]
        async fn retry_of_a_sent_payment_returns_it_without_reaching_the_network() {
            let sdk = offline_sdk().await;
            sdk.storage
                .apply_payment_update(sent_payment())
                .await
                .unwrap();
            let events = Arc::new(AtomicUsize::new(0));
            sdk.add_event_listener(Box::new(PaymentEvents(events.clone())))
                .await;

            let response = super::super::send(&sdk, retry_request()).await.unwrap();

            assert_eq!(response.payment.id, PAYMENT_ID);
            assert_eq!(response.payment.amount, 9_970);
            let Some(PaymentDetails::Lightning { lnurl_pay_info, .. }) = response.payment.details
            else {
                panic!("expected lightning details");
            };
            let lnurl_pay_info = lnurl_pay_info.expect("lnurl pay info attached");
            assert_eq!(lnurl_pay_info.comment.as_deref(), Some("thanks"));
            assert_eq!(lnurl_pay_info.domain.as_deref(), Some("example.com"));
            assert_eq!(events.load(Ordering::SeqCst), 0, "a replay emits no event");
            sdk.disconnect().await.unwrap();
        }

        /// The payment has gone out by the time its LNURL metadata is written,
        /// so a failed write still returns it and emits its event, and leaves
        /// the metadata cached for the next sync.
        #[tokio::test]
        async fn failed_metadata_write_still_returns_the_payment() {
            let storage_dir = temp_storage_dir();
            let sdk = offline_sdk_in(storage_dir.clone()).await;
            let db_path = crate::default_storage_path(
                &storage_dir,
                &Network::Signet,
                &sdk.spark_wallet.get_identity_public_key(),
            )
            .unwrap()
            .join("storage.sql");
            rusqlite::Connection::open(db_path)
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER fail_metadata BEFORE INSERT ON payment_metadata
                     BEGIN SELECT RAISE(ABORT, 'database is busy'); END;",
                )
                .unwrap();
            sdk.storage
                .apply_payment_update(sent_payment())
                .await
                .unwrap();
            let events = Arc::new(AtomicUsize::new(0));
            sdk.add_event_listener(Box::new(PaymentEvents(events.clone())))
                .await;

            let response = super::super::finalize_lnurl_pay(
                &sdk,
                sent_payment(),
                pay_request_details(),
                Some("thanks".to_string()),
                None,
                true,
            )
            .await
            .unwrap();

            assert_eq!(response.payment.id, PAYMENT_ID);
            assert_eq!(events.load(Ordering::SeqCst), 1, "a fresh send emits");
            let cached = ObjectCacheRepository::new(sdk.storage.clone())
                .fetch_payment_metadata(BOLT11)
                .await
                .unwrap()
                .expect("metadata cached under the invoice");
            let lnurl_pay_info = cached.lnurl_pay_info.expect("lnurl pay info cached");
            assert_eq!(lnurl_pay_info.comment.as_deref(), Some("thanks"));
            sdk.disconnect().await.unwrap();
        }

        /// Offline, the stored-payment return is the only way a send succeeds,
        /// so an error shows the new key went on to send.
        #[tokio::test]
        async fn send_under_a_new_key_does_not_return_the_stored_payment() {
            let sdk = offline_sdk().await;
            sdk.storage
                .apply_payment_update(sent_payment())
                .await
                .unwrap();
            let mut request = retry_request();
            request.idempotency_key = Some("019b1f8e-5e0b-7b5c-9d43-ffffffffffff".to_string());

            let result = super::super::send(&sdk, request).await;

            assert!(result.is_err(), "{result:?}");
            sdk.disconnect().await.unwrap();
        }
    }
}
