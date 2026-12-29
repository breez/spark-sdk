use breez_sdk_common::input;
use spark_wallet::{Preimage, PreimageRequest, PreimageRequestStatus};

use crate::{
    FetchLightningSendStatusRequest, FetchLightningSendStatusResponse, PaymentStatus,
    error::SdkError, sdk::BreezSdk,
};

pub(in crate::sdk) async fn fetch_lightning_send_status(
    sdk: &BreezSdk,
    request: FetchLightningSendStatusRequest,
) -> Result<FetchLightningSendStatusResponse, SdkError> {
    let invoice = input::parse_invoice(&request.invoice)
        .ok_or_else(|| SdkError::InvalidInput("Invalid Bolt11 invoice".to_string()))?;
    let preimage_requests = sdk
        .spark_wallet
        .query_sent_preimage_requests(&invoice.payment_hash)
        .await?;
    send_status(&preimage_requests)
}

fn send_status(
    preimage_requests: &[PreimageRequest],
) -> Result<FetchLightningSendStatusResponse, SdkError> {
    if let Some(completed) = preimage_requests
        .iter()
        .find(|r| r.preimage.is_some() || r.status == PreimageRequestStatus::PreimageShared)
    {
        return Ok(FetchLightningSendStatusResponse {
            status: Some(PaymentStatus::Completed),
            preimage: completed.preimage.as_ref().map(Preimage::encode_hex),
        });
    }
    if preimage_requests
        .iter()
        .any(|r| r.status == PreimageRequestStatus::Unknown)
    {
        return Err(SdkError::Generic(
            "Unrecognized preimage request status".to_string(),
        ));
    }
    let status = if preimage_requests
        .iter()
        .any(|r| r.status == PreimageRequestStatus::WaitingForPreimage)
    {
        Some(PaymentStatus::Pending)
    } else if preimage_requests.is_empty() {
        None
    } else {
        Some(PaymentStatus::Failed)
    };
    Ok(FetchLightningSendStatusResponse {
        status,
        preimage: None,
    })
}

#[cfg(test)]
mod tests;
