use crate::{
    ConversionType, FeePolicy, SendPaymentMethod, SparkAddressDetails,
    error::SdkError,
    models::{PrepareSendPaymentRequest, PrepareSendPaymentResponse},
    sdk::BreezSdk,
    sdk::payments::{conversion, validation},
};

/// Validates a spark address request and returns the validated amount.
fn validate_request(request: &PrepareSendPaymentRequest) -> Result<u128, SdkError> {
    validation::validate_amount(request.amount)?;
    validation::validate_fee_policy_for_conversion(
        request.fee_policy,
        request.conversion_options.as_ref(),
    )?;

    // Amount is required for spark addresses
    let amount = request
        .amount
        .ok_or_else(|| SdkError::InvalidInput("Amount is required".to_string()))?;

    // Check if token identifier is provided
    let has_token_identifier = request.token_identifier.is_some();

    // Validate conversion depending on whether token identifier is provided.
    // token_identifier + ToBitcoin is allowed (send-all-with-conversion from stable balance).
    if let Some(conversion_options) = &request.conversion_options
        && !has_token_identifier
        && matches!(
            conversion_options.conversion_type,
            ConversionType::FromBitcoin
        )
    {
        return Err(SdkError::InvalidInput(
            "Conversion must be to Bitcoin when no token identifier is provided".to_string(),
        ));
    }

    // Token identifier is optional for spark addresses
    Ok(amount)
}

pub(super) async fn prepare(
    sdk: &BreezSdk,
    request: &PrepareSendPaymentRequest,
    details: &SparkAddressDetails,
    fee_policy: FeePolicy,
    token_identifier: Option<String>,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let amount = validate_request(request)?;

    let purpose = conversion::conversion_purpose_for_identity(
        &sdk.spark_wallet.get_identity_public_key().to_string(),
        &details.identity_public_key,
        details.address.clone(),
    );
    let (amount, conversion_estimate) = conversion::resolve_send_amount_with_conversion_estimate(
        sdk,
        request.conversion_options.as_ref(),
        &purpose,
        request.token_identifier.as_ref(),
        amount,
        fee_policy,
    )
    .await?;

    let response_token_identifier =
        conversion::response_token_identifier(conversion_estimate.as_ref(), token_identifier);

    let response = PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::SparkAddress {
            address: details.address.clone(),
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
