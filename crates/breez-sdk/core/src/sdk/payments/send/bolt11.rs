use std::ops::ControlFlow;
use std::str::FromStr;

use spark_wallet::{QuotedLightningSend, SendQuoteAmount, TransferId};
use tracing::info;
use utils::amount::msat_to_sat_ceil;

use crate::{
    Bolt11InvoiceDetails, ConversionOptions, ConversionPurpose, FeePolicy, LightningFeeQuote,
    SendPaymentMethod, SendPaymentOptions,
    error::SdkError,
    models::{
        Payment, PaymentStatus, PrepareSendPaymentResponse, SendPaymentRequest, SendPaymentResponse,
    },
    sdk::{
        BreezSdk, InFlightSend, PendingLightningSend, Resumption, issued_quote,
        payments::{send_fee_quote, send_quote_amount},
    },
    signer::{ExternalPrepareTransferRequest, ExternalPreparedTransfer, ExternalSignedQuote},
    token_conversion::{ConversionAmount, TokenConversionResponse},
    utils::fees::{
        bolt11_conversion_floor, bolt11_conversion_min_amount_out, bolt11_deducts_fees,
        bolt11_fee_from_held_sats, bolt11_fees_included_total, bolt11_route_fee,
        conversion_fee_for_delivered, ensure_sats_cover_fee, fee_overpayment,
        fees_included_amount_to_send, fees_included_receiver_amount,
    },
};

/// Whether a Bolt11 send prefers the Spark route, and how long it waits for
/// completion. Without Bolt11 options the SDK's configured preference applies.
fn bolt11_send_preferences(
    options: Option<&SendPaymentOptions>,
    default_prefer_spark: bool,
) -> (bool, Option<u32>) {
    match options {
        Some(SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs,
        }) => (*prefer_spark, *completion_timeout_secs),
        Some(
            SendPaymentOptions::BitcoinAddress { .. } | SendPaymentOptions::SparkAddress { .. },
        )
        | None => (default_prefer_spark, None),
    }
}

/// The least a conversion must deliver for a Bolt11 send, sized with the fee of
/// the route the send takes, or tokens get converted for a fee that is never
/// paid.
fn bolt11_min_amount_out(
    amount: u128,
    options: Option<&SendPaymentOptions>,
    default_prefer_spark: bool,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
) -> u128 {
    let (prefer_spark, _) = bolt11_send_preferences(options, default_prefer_spark);
    let (_, fee_sats) = bolt11_route_fee(prefer_spark, spark_transfer_fee_sats, lightning_fee_sats);
    bolt11_conversion_min_amount_out(amount, fee_sats, fee_policy, invoice_amount_msat)
}

#[expect(
    clippy::too_many_arguments,
    reason = "the prepared payment method's fields go in one by one"
)]
pub(super) async fn send(
    sdk: &BreezSdk,
    invoice_details: &Bolt11InvoiceDetails,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
    fee_quote: Option<&LightningFeeQuote>,
    request: &SendPaymentRequest,
    amount_override: Option<u64>,
    amount: u128,
) -> Result<SendPaymentResponse, SdkError> {
    // Determine routing preference and actual fee before calculating the send amount,
    // so FeesIncluded deducts the correct fee (Spark=0 vs Lightning).
    let (prefer_spark, completion_timeout_secs) = bolt11_send_preferences(
        request.options.as_ref(),
        sdk.config.prefer_spark_over_lightning,
    );
    let (is_spark_route, mut fee_sats) =
        bolt11_route_fee(prefer_spark, spark_transfer_fee_sats, lightning_fee_sats);

    let is_fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;
    // A quote prices the Lightning route only.
    let fee_quote = fee_quote.filter(|_| !is_spark_route);
    let (transfer_id, _claim) =
        match retried_send(sdk, request, fee_quote, completion_timeout_secs).await? {
            ControlFlow::Break(payment) => return Ok(SendPaymentResponse { payment: *payment }),
            ControlFlow::Continue(send) => send,
        };
    if let Some(quote) = send_quote(
        sdk,
        invoice_details,
        fee_quote,
        lightning_fee_sats,
        request,
        amount_override,
        amount,
        transfer_id.as_ref(),
    )
    .await?
    {
        let payment = sdk
            .lightning_sender
            .pay_and_persist_quoted_lightning_invoice(
                &invoice_details.invoice.bolt11,
                quote,
                completion_timeout_secs.unwrap_or(0).into(),
            )
            .await?;
        return Ok(SendPaymentResponse { payment });
    }

    // A fee priced from a quote that isn't committed carries its partner
    // markup, which an unquoted send must not pay as routing fees.
    if fee_quote.is_some() {
        fee_sats = unquoted_fee(sdk, invoice_details, fee_sats, amount, amount_override).await?;
    }

    // Handle FeesIncluded: deduct fees from the total balance. Applies to
    // amountless invoices, and to fixed-amount invoices with amount_override
    // (a conversion run on its input, as an LNURL payment in tokens does).
    let amount_to_send = if bolt11_deducts_fees(
        request.prepare_response.fee_policy,
        invoice_details.amount_msat,
        amount_override.is_some(),
    ) {
        let prepared_sats: u64 = amount.try_into()?;
        let total_sats = bolt11_fees_included_total(
            amount_override.unwrap_or(prepared_sats),
            prepared_sats,
            invoice_details.amount_msat,
        );
        // Spark route: deduct known fee directly (often 0).
        // Lightning route: re-estimate fees via calculate_fees_included_amount
        // which handles fee changes between prepare and send.
        let amt = if is_spark_route {
            total_sats.saturating_sub(fee_sats)
        } else {
            // On an amountless invoice a conversion can deliver more sats than
            // prepare quoted the fee on. The accepted fee is also the most the
            // payment may pay. A fee from `unquoted_fee` is already estimated
            // on the delivered sats.
            if request.prepare_response.conversion_estimate.is_some() && fee_quote.is_none() {
                fee_sats = conversion_fee_for_delivered(fee_sats, prepared_sats, total_sats);
            }
            calculate_fees_included_amount(
                sdk,
                &invoice_details.invoice.bolt11,
                total_sats,
                fee_sats,
                fee_sats.saturating_sub(lightning_fee_sats),
            )
            .await?
        };
        Some(u128::from(amt))
    } else {
        match amount_override {
            Some(amt) => Some(amt.into()),
            None => match invoice_details.amount_msat {
                Some(_) => None,
                None => Some(amount),
            },
        }
    };
    let amount_to_send_sats = amount_to_send
        .map(|a| Ok::<u64, SdkError>(a.try_into()?))
        .transpose()?;

    let displayed_amount =
        displayed_send_amount(invoice_details, is_fees_included, amount_to_send, amount);
    let payment = sdk
        .lightning_sender
        .pay_and_persist_lightning_invoice(
            &invoice_details.invoice.bolt11,
            amount_to_send_sats,
            fee_sats,
            prefer_spark,
            displayed_amount,
            transfer_id,
            completion_timeout_secs.unwrap_or(0).into(),
        )
        .await?;

    Ok(SendPaymentResponse { payment })
}

#[expect(clippy::too_many_arguments)]
pub(super) async fn send_signed(
    sdk: &BreezSdk,
    prepare_transfer: &ExternalPrepareTransferRequest,
    signed: &ExternalPreparedTransfer,
    bolt11: &str,
    amount_sat: u64,
    fee_sat: u64,
    fee_policy: FeePolicy,
    completion_timeout_secs: Option<u32>,
) -> Result<SendPaymentResponse, SdkError> {
    let amount_to_send = if fee_policy == FeePolicy::FeesIncluded {
        receiver_amount_with_overpayment(sdk, bolt11, amount_sat, fee_sat, 0).await?
    } else {
        amount_sat
    };

    let transfer_id = prepare_transfer.transfer_id()?;
    let _in_flight = sdk
        .lightning_sender
        .record_pending_send(&PendingLightningSend {
            transfer_id: transfer_id.to_string(),
            invoice: bolt11.to_string(),
            amount_sats: Some(amount_to_send),
            displayed_amount: u128::from(amount_to_send),
            fee_quote: None,
        })
        .await;

    let result = Box::pin(sdk.spark_wallet.publish_lightning_send_package(
        transfer_id.clone(),
        prepare_transfer.leaf_ids()?,
        bolt11.to_string(),
        Some(amount_to_send),
        signed.to_prepared_transfer()?,
    ))
    .await?;
    sdk.lightning_sender
        .forget_pending_send(&transfer_id.to_string())
        .await;

    let payment = sdk
        .lightning_sender
        .payment_from_pay_result(
            result,
            u128::from(amount_to_send),
            completion_timeout_secs.unwrap_or(0).into(),
        )
        .await?;
    Ok(SendPaymentResponse { payment })
}

/// Publishes a client-signed Lightning send priced by `fee_quote`. The quote is
/// checked again, and the package must be the one built for it: the same
/// transfer, each leaf going to one of the quote's receivers.
#[expect(
    clippy::too_many_arguments,
    reason = "the signed package's parts go in one by one"
)]
pub(super) async fn send_signed_quoted(
    sdk: &BreezSdk,
    prepare_transfer: &ExternalPrepareTransferRequest,
    signed: &ExternalPreparedTransfer,
    signed_quote: &ExternalSignedQuote,
    bolt11: &str,
    fee_quote: &LightningFeeQuote,
    amount_sat: u64,
    completion_timeout_secs: Option<u32>,
) -> Result<SendPaymentResponse, SdkError> {
    let quote = sdk
        .spark_wallet
        .verify_lightning_send_quote(
            bolt11,
            &issued_quote(fee_quote)?,
            fee_quote.payment_msats,
            SendQuoteAmount::Payment(amount_sat),
        )
        .await?;
    if prepare_transfer.transfer_id()? != quote.transfer_id {
        return Err(SdkError::InvalidInput(
            "The package was not built for its fee quote".to_string(),
        ));
    }
    // A package published before may have committed its leaves: that send is
    // resumed rather than refused, whether or not its quote has expired since.
    let _claim = match sdk
        .lightning_sender
        .resume_if_pending(
            &quote.transfer_id,
            completion_timeout_secs.unwrap_or(0).into(),
        )
        .await?
    {
        Resumption::Resumed(payment) => return Ok(SendPaymentResponse { payment: *payment }),
        Resumption::Send(claim) => claim,
    };
    // Checked before the send is recorded, so a package that lapsed during
    // approval leaves nothing for the resume loop.
    if quote.check_unexpired().is_err() {
        return Err(SdkError::quote_expired());
    }
    let leaves = prepare_transfer
        .leaves
        .iter()
        .map(|leaf| Ok((leaf.node_id.to_tree_node_id()?, leaf.receiver_pubkey()?)))
        .collect::<Result<Vec<_>, SdkError>>()?;
    let manifest_hash_signature = signed_quote.to_signed_quote()?.signature;
    let displayed_amount = u128::from(quote.amount_sats);

    let _in_flight = sdk
        .lightning_sender
        .record_pending_send(&PendingLightningSend {
            transfer_id: quote.transfer_id.to_string(),
            invoice: bolt11.to_string(),
            amount_sats: quote.amount_to_send,
            displayed_amount,
            fee_quote: Some(fee_quote.clone()),
        })
        .await;

    let result = Box::pin(sdk.spark_wallet.publish_quoted_lightning_send_package(
        bolt11.to_string(),
        &quote,
        leaves,
        signed.to_prepared_transfer()?,
        manifest_hash_signature,
    ))
    .await?;
    sdk.lightning_sender
        .forget_pending_send(&quote.transfer_id.to_string())
        .await;

    let payment = sdk
        .lightning_sender
        .payment_from_pay_result(
            result,
            displayed_amount,
            completion_timeout_secs.unwrap_or(0).into(),
        )
        .await?;
    Ok(SendPaymentResponse { payment })
}

/// What an earlier send of a prepare response left under the transfer its fee
/// quote fixes, when it has no idempotency key.
pub(in crate::sdk) enum PriorSend {
    /// A send to resume.
    Pending,
    Recorded(Box<Payment>),
}

/// Finds what an earlier send of this unkeyed quoted prepare response left. A
/// failed payment is refused, since its quote is spent.
pub(in crate::sdk) async fn prior_send(
    sdk: &BreezSdk,
    request: &SendPaymentRequest,
) -> Result<Option<PriorSend>, SdkError> {
    let (
        None,
        SendPaymentMethod::Bolt11Invoice {
            fee_quote: Some(fee_quote),
            ..
        },
    ) = (
        &request.idempotency_key,
        &request.prepare_response.payment_method,
    )
    else {
        return Ok(None);
    };
    let transfer_id = quote_transfer_id(fee_quote)?;
    if sdk.lightning_sender.is_pending(&transfer_id).await? {
        return Ok(Some(PriorSend::Pending));
    }
    match sdk.storage.get_payment_by_id(transfer_id.to_string()).await {
        Ok(payment) if payment.status == PaymentStatus::Failed => Err(SdkError::InvalidInput(
            "This prepare response's payment failed: prepare the payment again".to_string(),
        )),
        Ok(payment) => Ok(Some(PriorSend::Recorded(Box::new(payment)))),
        Err(_) => Ok(None),
    }
}

pub(in crate::sdk) fn quote_transfer_id(
    fee_quote: &LightningFeeQuote,
) -> Result<TransferId, SdkError> {
    spark_wallet::send_quote_transfer_id(&issued_quote(fee_quote)?)
        .map_err(|e| SdkError::InvalidInput(format!("Invalid fee quote: {e}")))
}

/// A retried send may have committed its leaves the first time, so a pending
/// send under its transfer id is resumed rather than sent again. That id is the
/// idempotency key when one is set, otherwise the one the prepared `fee_quote`
/// commits, under which a payment already recorded is returned. Otherwise the
/// transfer id to send under, with the guard holding it until the send is over.
async fn retried_send(
    sdk: &BreezSdk,
    request: &SendPaymentRequest,
    fee_quote: Option<&LightningFeeQuote>,
    completion_timeout_secs: Option<u32>,
) -> Result<ControlFlow<Box<Payment>, (Option<TransferId>, Option<InFlightSend>)>, SdkError> {
    let (transfer_id, keyed) = match (&request.idempotency_key, fee_quote) {
        (Some(idempotency_key), _) => (TransferId::from_str(idempotency_key)?, true),
        (None, Some(fee_quote)) => (quote_transfer_id(fee_quote)?, false),
        (None, None) => return Ok(ControlFlow::Continue((None, None))),
    };
    let claim = match sdk
        .lightning_sender
        .resume_if_pending(&transfer_id, completion_timeout_secs.unwrap_or(0).into())
        .await?
    {
        Resumption::Resumed(payment) => return Ok(ControlFlow::Break(payment)),
        Resumption::Send(claim) => claim,
    };
    // A resume on sync can finish the send after `prior_send` found it pending.
    if !keyed && let Some(PriorSend::Recorded(payment)) = prior_send(sdk, request).await? {
        return Ok(ControlFlow::Break(payment));
    }
    Ok(ControlFlow::Continue((Some(transfer_id), Some(claim))))
}

/// The amount an unquoted Lightning send records. Under `FeesIncluded` it is
/// the net reaching the receiver (`amount_to_send`), so amount and fees add
/// up to what the user paid as on the coop-exit, Spark and client-signing
/// paths, otherwise the requested `amount`. A fixed invoice receives its own
/// amount either way: an overpayment of it is paid to the SSP as fees, which
/// is how a sync records it too.
fn displayed_send_amount(
    invoice_details: &Bolt11InvoiceDetails,
    is_fees_included: bool,
    amount_to_send: Option<u128>,
    amount: u128,
) -> u128 {
    let displayed = if is_fees_included {
        amount_to_send.unwrap_or(amount)
    } else {
        amount
    };
    invoice_details
        .amount_msat
        .filter(|msat| *msat > 0)
        .map_or(displayed, |msat| {
            displayed.min(u128::from(msat_to_sat_ceil(msat)))
        })
}

/// The routing fee to send a prepared quoted payment unquoted with, once the
/// SSP priced it no partner fee: a fresh estimate on the amount sent, which may
/// not exceed `prepared_fee` on the prepared `amount`.
async fn unquoted_fee(
    sdk: &BreezSdk,
    invoice_details: &Bolt11InvoiceDetails,
    prepared_fee: u64,
    amount: u128,
    amount_override: Option<u64>,
) -> Result<u64, SdkError> {
    let estimate = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(&invoice_details.invoice.bolt11, amount_override)
        .await?;
    let basis = amount_override.map_or(amount, u128::from);
    if estimate > conversion_fee_for_delivered(prepared_fee, amount.try_into()?, basis.try_into()?)
    {
        return Err(SdkError::fees_changed());
    }
    Ok(estimate)
}

/// The quote to commit a Lightning send under: the prepared `fee_quote`, or a
/// new one when a conversion settled the amount it only estimated. `None` for
/// an unquoted send.
#[expect(
    clippy::too_many_arguments,
    reason = "the prepared payment method's fields go in one by one"
)]
async fn send_quote(
    sdk: &BreezSdk,
    invoice_details: &Bolt11InvoiceDetails,
    fee_quote: Option<&LightningFeeQuote>,
    lightning_fee_sats: u64,
    request: &SendPaymentRequest,
    amount_override: Option<u64>,
    amount: u128,
    transfer_id: Option<&TransferId>,
) -> Result<Option<QuotedLightningSend>, SdkError> {
    let Some(fee_quote) = fee_quote else {
        return Ok(None);
    };
    let fee_policy = request.prepare_response.fee_policy;
    let invoice = &invoice_details.invoice.bolt11;
    // A conversion settles the amount of an amountless send, which the prepared
    // quote only priced as an estimate.
    match amount_override.filter(|_| invoice_details.amount_msat.is_none()) {
        Some(converted) => {
            converted_send_quote(
                sdk,
                invoice,
                send_quote_amount(invoice_details, fee_policy, converted.into())?,
                lightning_fee_sats,
                amount.try_into()?,
                transfer_id,
            )
            .await
        }
        None => Ok(Some(
            sdk.lightning_sender
                .committable_send_quote(
                    invoice,
                    fee_quote,
                    send_quote_amount(invoice_details, fee_policy, amount)?,
                    transfer_id,
                )
                .await?,
        )),
    }
}

/// A quote for an amountless send on the amount a conversion delivered. Its fee
/// may grow with the amount but not beyond what the prepare response showed on
/// the estimate, `prepared_fee` on `prepared_amount`. `None` when the SSP
/// prices no partner fee, and the send goes unquoted.
async fn converted_send_quote(
    sdk: &BreezSdk,
    invoice: &str,
    amount: SendQuoteAmount,
    prepared_fee: u64,
    prepared_amount: u64,
    transfer_id: Option<&TransferId>,
) -> Result<Option<QuotedLightningSend>, SdkError> {
    let Some(quote) = send_fee_quote(sdk, invoice, amount, transfer_id).await? else {
        return Ok(None);
    };
    let basis = match amount {
        SendQuoteAmount::Total(_) => quote.total_sats,
        SendQuoteAmount::Payment(_) | SendQuoteAmount::Invoice => quote.amount_sats,
    };
    let fee = quote.total_sats.saturating_sub(quote.amount_sats);
    let rounding_sats = u64::try_from(quote.buckets.len()).unwrap_or(u64::MAX);
    let allowed = conversion_fee_for_delivered(prepared_fee, prepared_amount, basis);
    if fee > allowed.saturating_add(rounding_sats) {
        return Err(SdkError::fees_changed());
    }
    Ok(Some(quote))
}

/// For `FeesIncluded` + amountless Bolt11: calculates the amount to send
/// (`receiver_amount` + any overpayment from fee decrease).
/// `fee_allowance` is the part of `stored_fee` above the prepared fee.
async fn calculate_fees_included_amount(
    sdk: &BreezSdk,
    invoice: &str,
    user_amount: u64,
    stored_fee: u64,
    fee_allowance: u64,
) -> Result<u64, SdkError> {
    let receiver_amount = fees_included_receiver_amount(user_amount, stored_fee)?;
    receiver_amount_with_overpayment(sdk, invoice, receiver_amount, stored_fee, fee_allowance).await
}

async fn receiver_amount_with_overpayment(
    sdk: &BreezSdk,
    invoice: &str,
    receiver_amount: u64,
    stored_fee: u64,
    fee_allowance: u64,
) -> Result<u64, SdkError> {
    let current_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(invoice, Some(receiver_amount))
        .await?;

    let overpayment = fee_overpayment(stored_fee, current_fee, fee_allowance)?;
    if overpayment == 0 {
        return Ok(receiver_amount);
    }

    // The fee grows with the amount, so the overpaid amount can cost more than
    // `current_fee` and take the send over the total it was prepared with.
    let overpaid_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(
            invoice,
            Some(receiver_amount.saturating_add(overpayment)),
        )
        .await?;
    let amount_to_send =
        fees_included_amount_to_send(receiver_amount, stored_fee, overpayment, overpaid_fee);
    info!(
        overpayment_sats = amount_to_send.saturating_sub(receiver_amount),
        stored_fee_sats = stored_fee,
        current_fee_sats = current_fee,
        overpaid_fee_sats = overpaid_fee,
        "FeesIncluded fee overpayment for Bolt11"
    );

    Ok(amount_to_send)
}

/// The fee a send of whatever a conversion delivers pays from sats the wallet
/// already holds, as the converted sats are the amount sent. `None` when the
/// fee comes out of those sats: a quoted send of a fixed-amount invoice spends
/// the invoice and its fee alone, and the conversion's floor covers both.
fn amount_in_fee_from_held_sats(
    prepare_response: &PrepareSendPaymentResponse,
    prefer_spark: bool,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> Option<u64> {
    let quoted_fixed_amount = matches!(
        &prepare_response.payment_method,
        SendPaymentMethod::Bolt11Invoice {
            invoice_details,
            fee_quote: Some(_),
            ..
        } if invoice_details.amount_msat.is_some()
    );
    if quoted_fixed_amount {
        return None;
    }
    bolt11_fee_from_held_sats(
        prepare_response.fee_policy,
        Some(prefer_spark),
        spark_transfer_fee_sats,
        lightning_fee_sats,
    )
}

/// Runs the token conversion for a Bolt11 send, returning the conversion response
/// and its `OngoingPayment` purpose. For a fixed-amount invoice, `AmountIn` becomes
/// `AmountInWithMinOut`, floored at the invoice plus the route fee less the
/// `held_sats` the send adds to the conversion's output. `MinAmountOut` adds
/// the routing fee (Spark transfer when preferred and available, otherwise
/// Lightning), unless the send takes the fee out of the amount.
#[expect(clippy::too_many_arguments)]
pub(in crate::sdk::payments) async fn convert_token(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    invoice_details: &Bolt11InvoiceDetails,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
    request: &SendPaymentRequest,
    token_identifier: Option<&String>,
    conversion_amount: ConversionAmount,
    held_sats: u128,
    approved_amount_in: Option<u128>,
) -> Result<(TokenConversionResponse, ConversionPurpose), SdkError> {
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: invoice_details.invoice.bolt11.clone(),
    };

    let (prefer_spark, _) = bolt11_send_preferences(
        request.options.as_ref(),
        sdk.config.prefer_spark_over_lightning,
    );
    let (_, fee_sats) = bolt11_route_fee(prefer_spark, spark_transfer_fee_sats, lightning_fee_sats);
    let conversion_amount = match conversion_amount {
        ConversionAmount::AmountIn(amount_in) => {
            // Checked before the conversion, which cannot be undone.
            if let Some(fee_sats) = amount_in_fee_from_held_sats(
                &request.prepare_response,
                prefer_spark,
                spark_transfer_fee_sats,
                lightning_fee_sats,
            ) {
                ensure_sats_cover_fee(sdk.spark_wallet.get_balance().await?, fee_sats)?;
            }
            match bolt11_conversion_floor(invoice_details.amount_msat, fee_sats, held_sats) {
                Some(min_amount_out) => ConversionAmount::AmountInWithMinOut {
                    amount_in,
                    min_amount_out,
                },
                None => ConversionAmount::AmountIn(amount_in),
            }
        }
        ConversionAmount::AmountInWithMinOut { .. } => conversion_amount,
        ConversionAmount::MinAmountOut(amount) => {
            ConversionAmount::MinAmountOut(bolt11_min_amount_out(
                amount,
                request.options.as_ref(),
                sdk.config.prefer_spark_over_lightning,
                spark_transfer_fee_sats,
                lightning_fee_sats,
                request.prepare_response.fee_policy,
                invoice_details.amount_msat,
            ))
        }
    };

    let response = sdk
        .token_converter
        .convert(
            sdk.event_emitter.clone(),
            conversion_options,
            &purpose,
            token_identifier,
            conversion_amount,
            approved_amount_in,
            None,
        )
        .await?;
    Ok((response, purpose))
}

#[cfg(test)]
mod tests {
    use super::{
        amount_in_fee_from_held_sats, bolt11_min_amount_out, bolt11_send_preferences,
        displayed_send_amount,
    };
    use crate::sdk::payments::prepare::test_helpers::create_test_bolt11_invoice;
    use crate::{
        FeePolicy, LightningFeeQuote, PrepareSendPaymentResponse, SendPaymentMethod,
        SendPaymentOptions,
    };
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    #[test_all]
    fn test_bolt11_send_preferences_table() {
        let bolt11 = |prefer_spark| SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs: Some(5),
        };
        let other = SendPaymentOptions::SparkAddress { htlc_options: None };
        // (case, options, default_prefer_spark, expected)
        let cases = [
            ("no options, config prefers spark", None, true, (true, None)),
            (
                "no options, config prefers lightning",
                None,
                false,
                (false, None),
            ),
            (
                "options prefer spark over config",
                Some(&bolt11(true)),
                false,
                (true, Some(5)),
            ),
            (
                "options prefer lightning over config",
                Some(&bolt11(false)),
                true,
                (false, Some(5)),
            ),
            (
                "options for another method fall back to config",
                Some(&other),
                true,
                (true, None),
            ),
        ];
        for (case, options, default_prefer_spark, expected) in cases {
            assert_eq!(
                bolt11_send_preferences(options, default_prefer_spark),
                expected,
                "{case}"
            );
        }
    }

    #[test_all]
    fn test_bolt11_min_amount_out_table() {
        let bolt11 = |prefer_spark| SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs: None,
        };
        // (case, options, default_prefer_spark, spark_transfer_fee_sats, expected)
        // for 10,000 sats and a 50 sat Lightning fee
        let cases = [
            (
                "no options, config prefers spark",
                None,
                true,
                Some(0),
                10_000,
            ),
            (
                "no options, config prefers lightning",
                None,
                false,
                Some(0),
                10_050,
            ),
            (
                "options prefer spark over config",
                Some(&bolt11(true)),
                false,
                Some(0),
                10_000,
            ),
            (
                "options prefer lightning over config",
                Some(&bolt11(false)),
                true,
                Some(0),
                10_050,
            ),
            ("invoice without a spark route", None, true, None, 10_050),
            ("spark route with a fee", None, true, Some(3), 10_003),
        ];
        for (case, options, default_prefer_spark, spark_fee, expected) in cases {
            assert_eq!(
                bolt11_min_amount_out(
                    10_000,
                    options,
                    default_prefer_spark,
                    spark_fee,
                    50,
                    FeePolicy::FeesExcluded,
                    Some(10_000_000),
                ),
                expected,
                "{case}"
            );
        }
        // A fees-included send on an amountless invoice takes the fee out of
        // the amount, on either route.
        for default_prefer_spark in [true, false] {
            assert_eq!(
                bolt11_min_amount_out(
                    10_000,
                    None,
                    default_prefer_spark,
                    Some(3),
                    50,
                    FeePolicy::FeesIncluded,
                    None,
                ),
                10_000,
                "fees included, prefer spark {default_prefer_spark}"
            );
        }
    }

    #[test_all]
    fn a_fixed_invoice_records_its_own_amount_however_much_is_sent() {
        let mut invoice = create_test_bolt11_invoice();
        invoice.amount_msat = Some(9_900_000);
        assert_eq!(
            displayed_send_amount(&invoice, true, Some(9_930), 9_970),
            9_900
        );
        assert_eq!(displayed_send_amount(&invoice, false, None, 9_900), 9_900);
    }

    #[test_all]
    fn an_amountless_invoice_records_what_reaches_the_receiver() {
        let invoice = create_test_bolt11_invoice();
        assert_eq!(
            displayed_send_amount(&invoice, true, Some(9_930), 9_970),
            9_930
        );
        assert_eq!(
            displayed_send_amount(&invoice, false, Some(5_000), 5_000),
            5_000
        );
    }

    #[test_all]
    fn only_a_quoted_fixed_invoice_takes_its_fee_from_the_conversion() {
        // (case, invoice_amount_msat, quoted, expected) for a 50 sat Lightning fee
        let cases = [
            ("quoted, fixed amount", Some(9_900_000), true, None),
            ("quoted, amountless", None, true, Some(50)),
            ("unquoted, fixed amount", Some(9_900_000), false, Some(50)),
            ("unquoted, amountless", None, false, Some(50)),
        ];
        for (case, amount_msat, quoted, expected) in cases {
            let mut invoice_details = create_test_bolt11_invoice();
            invoice_details.amount_msat = amount_msat;
            let prepare_response = PrepareSendPaymentResponse {
                payment_method: SendPaymentMethod::Bolt11Invoice {
                    invoice_details,
                    spark_transfer_fee_sats: None,
                    lightning_fee_sats: 50,
                    fee_quote: quoted.then(|| LightningFeeQuote {
                        serialized_manifest: String::new(),
                        issuer_signature: String::new(),
                        expires_at: 0,
                        payment_msats: 0,
                    }),
                },
                amount: 10_000,
                token_identifier: None,
                conversion_estimate: None,
                fee_policy: FeePolicy::FeesExcluded,
            };
            assert_eq!(
                amount_in_fee_from_held_sats(&prepare_response, false, None, 50),
                expected,
                "{case}"
            );
        }
    }
}
