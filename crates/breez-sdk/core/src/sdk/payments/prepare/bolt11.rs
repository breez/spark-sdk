use spark_wallet::{QuotedLightningSend, SparkAddress};
use utils::amount::msat_to_sat_ceil;

use crate::{
    Bolt11InvoiceDetails, ConversionOptions, ConversionPurpose, ConversionType, FeePolicy,
    LightningFeeQuote, SendPaymentMethod,
    error::SdkError,
    models::{PrepareSendPaymentRequest, PrepareSendPaymentResponse},
    sdk::BreezSdk,
    token_conversion::ConversionAmount,
    utils::fees,
};

use super::super::{conversion, send_fee_quote, send_quote_amount, validation};

/// Validates a Bolt11 invoice request.
fn validate_request(
    invoice_details: &Bolt11InvoiceDetails,
    request: &PrepareSendPaymentRequest,
) -> Result<(), SdkError> {
    validation::validate_bolt11_invoice_not_expired(invoice_details)?;
    validation::validate_amount(request.amount)?;
    validation::validate_fee_policy_for_conversion(
        request.fee_policy,
        request.conversion_options.as_ref(),
    )?;

    // FeesIncluded is only supported for amountless Bolt11 invoices
    if request.fee_policy == Some(FeePolicy::FeesIncluded) && invoice_details.amount_msat.is_some()
    {
        return Err(SdkError::InvalidInput(
            "FeesIncluded is not supported for invoices with a fixed amount".to_string(),
        ));
    }

    // Token identifier cannot be provided for Bolt11 invoices unless ToBitcoin conversion
    // is present (send-all-with-conversion from stable balance).
    if request.token_identifier.is_some()
        && !matches!(
            &request.conversion_options,
            Some(ConversionOptions {
                conversion_type: ConversionType::ToBitcoin { .. },
                ..
            })
        )
    {
        return Err(SdkError::InvalidInput(
            "Token identifier can't be provided for this payment request: non-spark address"
                .to_string(),
        ));
    }

    // Token-denominated payment to a fixed-amount Bolt11 invoice is ambiguous:
    // the user's converted sats may not match the invoice amount, causing
    // overpayment or send failure. Omit `amount` so the SDK can derive the
    // conversion from the invoice and fees instead.
    if invoice_details.amount_msat.is_some()
        && request.amount.is_some()
        && request.token_identifier.is_some()
    {
        return Err(SdkError::InvalidInput(
            "Token amount is not supported for invoices with a fixed amount".to_string(),
        ));
    }

    if let Some(amount_msat) = invoice_details.amount_msat
        && let Some(amount) = request.amount
    {
        let invoice_amount_sats = u128::from(msat_to_sat_ceil(amount_msat));
        if amount != invoice_amount_sats {
            return Err(SdkError::InvalidInput(format!(
                "Requested amount ({amount} sats) does not match invoice amount ({invoice_amount_sats} sats)"
            )));
        }
    }

    // Conversion from Bitcoin is not supported for Bolt11 invoices
    if matches!(
        &request.conversion_options,
        Some(ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            ..
        })
    ) {
        return Err(SdkError::InvalidInput(
            "Conversion must be to Bitcoin for Bolt11 invoices".to_string(),
        ));
    }

    Ok(())
}

pub(super) async fn prepare(
    sdk: &BreezSdk,
    input: &str,
    request: &PrepareSendPaymentRequest,
    detailed_bolt11_invoice: &Bolt11InvoiceDetails,
    fee_policy: FeePolicy,
    token_identifier: Option<String>,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    validate_request(detailed_bolt11_invoice, request)?;

    let spark_address: Option<SparkAddress> = sdk.spark_wallet.extract_spark_address(input)?;

    let spark_transfer_fee_sats = if spark_address.is_some() {
        Some(0)
    } else {
        None
    };

    if let Some(opts) = request.conversion_options.as_ref()
        && conversion::is_token_denominated(request.amount, Some(opts), token_identifier.as_ref())
    {
        return prepare_token_denominated(
            sdk,
            input,
            opts,
            request,
            detailed_bolt11_invoice,
            spark_transfer_fee_sats,
            token_identifier.as_ref(),
            fee_policy,
        )
        .await;
    }

    prepare_sats_denominated(
        sdk,
        input,
        request,
        detailed_bolt11_invoice,
        spark_transfer_fee_sats,
        token_identifier,
        fee_policy,
    )
    .await
}

/// The Lightning fee for paying `invoice` for `amount`, with the quote it was
/// priced from when partner fees are quoted and the SSP prices one, otherwise
/// the fee estimate.
async fn fee_and_quote(
    sdk: &BreezSdk,
    input: &str,
    invoice: &Bolt11InvoiceDetails,
    fee_policy: FeePolicy,
    amount: u128,
) -> Result<(u64, Option<QuotedLightningSend>), SdkError> {
    let fee_quote = if sdk.quote_lightning_sends {
        send_fee_quote(
            sdk,
            input,
            send_quote_amount(invoice, fee_policy, amount)?,
            None,
        )
        .await?
    } else {
        None
    };
    let fee_sats = match &fee_quote {
        Some(quote) => quote.total_sats.saturating_sub(quote.amount_sats),
        None => {
            sdk.spark_wallet
                .fetch_lightning_send_fee_estimate(input, Some(amount.try_into()?))
                .await?
        }
    };
    Ok((fee_sats, fee_quote))
}

fn invoice_amount_sats(amount_msat: u64) -> u64 {
    msat_to_sat_ceil(amount_msat)
}

/// Sats-denominated Bolt11 prepare: `request.amount` (or the invoice's `amount_msat`)
/// is in sats. Fetches the lightning fee for the user's amount, validates the
/// receiver covers fees for `FeesIncluded` amountless invoices, and attaches a
/// `MinAmountOut` conversion estimate for display when conversion options are set.
async fn prepare_sats_denominated(
    sdk: &BreezSdk,
    input: &str,
    request: &PrepareSendPaymentRequest,
    invoice: &Bolt11InvoiceDetails,
    spark_transfer_fee_sats: Option<u64>,
    token_identifier: Option<String>,
    fee_policy: FeePolicy,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let amount = request
        .amount
        .or(invoice
            .amount_msat
            .map(|msat| u128::from(invoice_amount_sats(msat))))
        .ok_or(SdkError::InvalidInput("Amount is required".to_string()))?;

    // For FeesIncluded, the fee is priced on the user's full amount.
    let amount_sats: u64 = amount.try_into()?;
    let (lightning_fee_sats, fee_quote) =
        fee_and_quote(sdk, input, invoice, fee_policy, amount).await?;

    fees::check_bolt11_amount_covers_fee(
        fee_policy,
        invoice.amount_msat,
        amount_sats,
        lightning_fee_sats,
    )?;

    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: invoice.invoice.bolt11.clone(),
    };
    let conversion_estimate = conversion::estimate_conversion(
        sdk,
        request.conversion_options.as_ref(),
        &purpose,
        token_identifier.as_ref(),
        ConversionAmount::MinAmountOut(fees::bolt11_conversion_min_amount_out(
            amount,
            lightning_fee_sats,
            fee_policy,
            invoice.amount_msat,
        )),
    )
    .await?;

    let response = PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::Bolt11Invoice {
            invoice_details: invoice.clone(),
            spark_transfer_fee_sats,
            lightning_fee_sats,
            fee_quote: fee_quote.as_ref().map(LightningFeeQuote::from),
        },
        amount,
        token_identifier,
        conversion_estimate,
        fee_policy,
    };

    Ok(response)
}

/// Token-denominated Bolt11 prepare: `request.amount` is in token base units and
/// `conversion_options` is `ToBitcoin`. Estimates the conversion, fetches lightning
/// fees based on the estimated sats, and validates the conversion output covers
/// the invoice + fees.
///
/// Returns an explicit `InvalidInput` error when the converter can't validate the
/// requested conversion (rare — unsupported config / temporary outage). The
/// caller must not silently fall back to the sats-denominated path, since the
/// user's `amount` is in token units and would be misinterpreted as sats.
#[allow(clippy::too_many_arguments)]
async fn prepare_token_denominated(
    sdk: &BreezSdk,
    input: &str,
    conversion_options: &ConversionOptions,
    request: &PrepareSendPaymentRequest,
    invoice: &Bolt11InvoiceDetails,
    spark_transfer_fee_sats: Option<u64>,
    token_identifier: Option<&String>,
    fee_policy: FeePolicy,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    // The is_token_denominated gate at the call site guarantees amount.is_some().
    let token_amount = request.amount.ok_or_else(|| {
        SdkError::Generic("prepare_token_denominated called without amount".to_string())
    })?;
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: invoice.invoice.bolt11.clone(),
    };
    let (estimated_sats, conversion_estimate) = conversion::estimate_sats_from_token_conversion(
        sdk,
        conversion_options,
        &purpose,
        token_identifier,
        token_amount,
        fee_policy,
    )
    .await?;
    if conversion_estimate.is_none() {
        return Err(SdkError::InvalidInput(
            "Token conversion is not available for the requested token and amount".to_string(),
        ));
    }

    // The sats are only known once the conversion lands, so this quote prices
    // the estimate for the fee shown and the send is quoted again on them.
    let (lightning_fee_sats, fee_quote) =
        fee_and_quote(sdk, input, invoice, fee_policy, estimated_sats).await?;

    fees::check_conversion_covers_bolt11(
        estimated_sats.try_into()?,
        invoice.amount_msat.map(invoice_amount_sats),
        lightning_fee_sats,
    )?;
    // Send has not picked the route yet, so this checks the cheapest one.
    if let Some(fee_sats) = fees::bolt11_fee_from_held_sats(
        fee_policy,
        None,
        spark_transfer_fee_sats,
        lightning_fee_sats,
    ) {
        fees::ensure_sats_cover_fee(sdk.spark_wallet.get_balance().await?, fee_sats)?;
    }

    Ok(PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::Bolt11Invoice {
            invoice_details: invoice.clone(),
            spark_transfer_fee_sats,
            lightning_fee_sats,
            fee_quote: fee_quote.as_ref().map(LightningFeeQuote::from),
        },
        amount: estimated_sats,
        // ToBitcoin conversion outputs sats — token_identifier is None
        token_identifier: None,
        conversion_estimate,
        fee_policy,
    })
}

#[cfg(test)]
mod tests;
