use crate::{
    ConversionOptions, ConversionType, FeePolicy, SendPaymentMethod, SparkInvoiceDetails,
    error::SdkError,
    models::{PrepareSendPaymentRequest, PrepareSendPaymentResponse},
    sdk::BreezSdk,
    sdk::payments::{conversion, validation},
};

/// Validates a spark invoice request against the provided request parameters.
fn validate_request(
    spark_invoice_details: &SparkInvoiceDetails,
    request: &PrepareSendPaymentRequest,
    identity_public_key: &str,
) -> Result<(), SdkError> {
    validation::validate_amount(request.amount)?;
    validation::validate_fee_policy_for_conversion(
        request.fee_policy,
        request.conversion_options.as_ref(),
    )?;

    // FeesIncluded is only supported for amountless Spark invoices
    if request.fee_policy == Some(FeePolicy::FeesIncluded) && spark_invoice_details.amount.is_some()
    {
        return Err(SdkError::InvalidInput(
            "FeesIncluded is not supported for invoices with a fixed amount".to_string(),
        ));
    }

    let requested_token_identifier = request.token_identifier.clone();
    let request_amount = request.amount;

    // Validate token identifier
    if let Some(token_identifier) = &spark_invoice_details.token_identifier {
        // Error if token identifier doesn't match (when explicitly provided)
        if let Some(ref req_token_id) = requested_token_identifier
            && req_token_id != token_identifier
        {
            return Err(SdkError::InvalidInput(
                "Requested token identifier does not match invoice token identifier".to_string(),
            ));
        }
        // pay_amount: None is allowed - defers to invoice
        // Validate token conversion to Bitcoin is not supported for tokens invoices
        if matches!(
            &request.conversion_options,
            Some(ConversionOptions {
                conversion_type: ConversionType::ToBitcoin { .. },
                ..
            })
        ) {
            return Err(SdkError::InvalidInput(
                "Conversion must be from Bitcoin for tokens invoice".to_string(),
            ));
        }
    } else if requested_token_identifier.is_some() {
        return Err(SdkError::InvalidInput(
            "Token identifier can't be provided for this payment request: non-tokens invoice"
                .to_string(),
        ));
    } else if matches!(
        &request.conversion_options,
        Some(ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            ..
        })
    ) {
        return Err(SdkError::InvalidInput(
            "Conversion must be to Bitcoin for non-tokens invoice".to_string(),
        ));
    }

    // Validate expiry time and sender public key
    validation::validate_spark_invoice_payable(spark_invoice_details, identity_public_key)?;

    // Validate amount
    if let Some(invoice_amount) = spark_invoice_details.amount
        && let Some(req_amount) = request_amount
        && invoice_amount != req_amount
    {
        return Err(SdkError::InvalidInput(
            "Requested amount does not match invoice amount".to_string(),
        ));
    }

    // Validate amount is provided when invoice has no amount
    if spark_invoice_details.amount.is_none() && request_amount.is_none() {
        return Err(SdkError::InvalidInput(
            "Amount is required when invoice has no amount".to_string(),
        ));
    }

    Ok(())
}

pub(super) async fn prepare(
    sdk: &BreezSdk,
    request: &PrepareSendPaymentRequest,
    details: &SparkInvoiceDetails,
    fee_policy: FeePolicy,
    token_identifier: Option<String>,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    validate_request(
        details,
        request,
        &sdk.spark_wallet.get_identity_public_key().to_string(),
    )?;

    // Use request's token_identifier if provided, otherwise fall back to invoice's
    let effective_token_identifier = token_identifier.or_else(|| details.token_identifier.clone());

    let amount = details
        .amount
        .or(request.amount)
        .ok_or(SdkError::InvalidInput("Amount is required".to_string()))?;

    let purpose = conversion::conversion_purpose_for_identity(
        &sdk.spark_wallet.get_identity_public_key().to_string(),
        &details.identity_public_key,
        details.invoice.clone(),
    );
    let (amount, conversion_estimate) = conversion::resolve_send_amount_with_conversion_estimate(
        sdk,
        request.conversion_options.as_ref(),
        &purpose,
        effective_token_identifier.as_ref(),
        amount,
        fee_policy,
    )
    .await?;

    let response_token_identifier = conversion::response_token_identifier(
        conversion_estimate.as_ref(),
        effective_token_identifier,
    );

    let response = PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::SparkInvoice {
            spark_invoice_details: details.clone(),
            fee: 0,
            token_identifier: response_token_identifier.clone(),
        },
        amount,
        token_identifier: response_token_identifier,
        conversion_estimate,
        fee_policy,
    };

    Ok(response)
}

#[cfg(test)]
mod tests;
