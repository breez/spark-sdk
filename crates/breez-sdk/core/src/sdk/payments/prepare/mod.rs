pub(in crate::sdk::payments) mod batch;
mod bitcoin_address;
mod bolt11;
pub(in crate::sdk::payments) mod cross_chain;
mod spark_address;
mod spark_invoice;

use crate::{
    InputType,
    error::SdkError,
    models::{PaymentRequest, PrepareSendPaymentRequest, PrepareSendPaymentResponse},
    sdk::BreezSdk,
};

pub(super) async fn prepare(
    sdk: &BreezSdk,
    request: PrepareSendPaymentRequest,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let input = match &request.payment_request {
        PaymentRequest::Input { input } => input.clone(),
        PaymentRequest::CrossChain { .. } => {
            return Err(SdkError::Generic(
                "prepare::prepare called with PaymentRequest::CrossChain — \
                 this variant must be dispatched at payments::mod.rs::prepare_send_payment"
                    .to_string(),
            ));
        }
    };
    let parsed_input = sdk.parse(&input).await?;

    let fee_policy = request.fee_policy.unwrap_or_default();
    let token_identifier = request.token_identifier.clone();

    match &parsed_input {
        InputType::SparkAddress(details) => {
            spark_address::prepare(sdk, &request, details, fee_policy, token_identifier).await
        }
        InputType::SparkInvoice(details) => {
            spark_invoice::prepare(sdk, &request, details, fee_policy, token_identifier).await
        }
        InputType::Bolt11Invoice(details) => {
            bolt11::prepare(sdk, &input, &request, details, fee_policy, token_identifier).await
        }
        InputType::BitcoinAddress(details) | InputType::SilentPaymentAddress(details) => {
            bitcoin_address::prepare(sdk, &request, details, fee_policy, token_identifier).await
        }
        InputType::CrossChainAddress(_) => Err(SdkError::InvalidInput(
            "Cross-chain address detected. Use get_cross_chain_routes() to discover \
             routes, then PaymentRequest::CrossChain { address, route }."
                .to_string(),
        )),
        _ => Err(SdkError::InvalidInput(
            "Unsupported payment method".to_string(),
        )),
    }
}

#[cfg(test)]
pub(crate) mod test_helpers;
