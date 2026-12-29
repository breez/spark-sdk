use std::cmp::Reverse;
use std::str::FromStr;

use bitcoin::hashes::sha256;
use spark_wallet::{Preimage, TransferId, WalletTransfer};
use tracing::warn;

use crate::{
    ClaimHtlcPaymentRequest, ClaimHtlcPaymentResponse, FetchHtlcPaymentsRequest,
    FetchHtlcPaymentsResponse, HtlcPayment,
    error::SdkError,
    models::{Payment, adaptors::own_amount_sat},
    persist::ObjectCacheRepository,
    sdk::BreezSdk,
};

pub(super) async fn claim_htlc_payment(
    sdk: &BreezSdk,
    request: ClaimHtlcPaymentRequest,
) -> Result<ClaimHtlcPaymentResponse, SdkError> {
    let preimage = Preimage::from_hex(&request.preimage)
        .map_err(|_| SdkError::InvalidInput("Invalid preimage".to_string()))?;
    let transfer_id = request
        .transfer_id
        .as_deref()
        .map(TransferId::from_str)
        .transpose()
        .map_err(|e| SdkError::InvalidInput(format!("Invalid transfer id: {e}")))?;
    let payment_hash = preimage.compute_hash();

    let claimable_htlc_transfers = sdk
        .spark_wallet
        .list_claimable_htlc_transfers(Some(&payment_hash.to_string()), None)
        .await?;
    let cache = ObjectCacheRepository::new(sdk.storage.clone());
    let min_amount_sats = match request.min_amount_sats {
        Some(min_amount_sats) => Some(min_amount_sats),
        None => cache.fetch_hodl_invoice_amount(&payment_hash).await?,
    };
    let htlc = claimable_htlc(
        &claimable_htlc_transfers,
        payment_hash,
        transfer_id.as_ref(),
        min_amount_sats,
    )?;

    let transfer = sdk
        .spark_wallet
        .claim_htlc(&preimage, Some(&htlc.id))
        .await?;
    let payment: Payment = transfer.try_into()?;

    // Insert the payment into storage to make it immediately available for listing
    sdk.storage.apply_payment_update(payment.clone()).await?;
    if let Err(e) = cache.delete_hodl_invoice_amount(&payment_hash).await {
        warn!("Failed to delete the amount of a claimed HODL invoice: {e}");
    }

    Ok(ClaimHtlcPaymentResponse { payment })
}

fn claimable_htlc<'a>(
    claimable: &'a [WalletTransfer],
    payment_hash: sha256::Hash,
    transfer_id: Option<&TransferId>,
    min_amount_sats: Option<u64>,
) -> Result<&'a WalletTransfer, SdkError> {
    let transfer = claimable
        .iter()
        .find(|t| {
            t.htlc_preimage_request
                .as_ref()
                .is_some_and(|p| p.payment_hash == payment_hash)
        })
        .ok_or_else(|| {
            SdkError::InvalidInput("No claimable HTLC with the given payment hash".to_string())
        })?;
    if let Some(transfer_id) = transfer_id
        && transfer.id != *transfer_id
    {
        return Err(SdkError::InvalidInput(format!(
            "The claimable HTLC with the given payment hash is {}, not {transfer_id}",
            transfer.id
        )));
    }
    let own_amount_sats = own_amount_sat(transfer);
    if let Some(min_amount_sats) = min_amount_sats
        && own_amount_sats < min_amount_sats
    {
        return Err(SdkError::InvalidInput(format!(
            "The claimable HTLC with the given payment hash pays this wallet {own_amount_sats} \
             sats, less than the minimum of {min_amount_sats} sats"
        )));
    }
    Ok(transfer)
}

pub(super) async fn fetch_htlc_payments(
    sdk: &BreezSdk,
    request: FetchHtlcPaymentsRequest,
) -> Result<FetchHtlcPaymentsResponse, SdkError> {
    let payment_hash = sha256::Hash::from_str(&request.payment_hash)
        .map_err(|e| SdkError::InvalidInput(format!("Invalid payment hash: {e}")))?;
    let transfers = sdk
        .spark_wallet
        .list_htlc_transfers(&payment_hash.to_string())
        .await?;
    Ok(FetchHtlcPaymentsResponse {
        payments: htlc_payments(&transfers)?,
    })
}

fn htlc_payments(transfers: &[WalletTransfer]) -> Result<Vec<HtlcPayment>, SdkError> {
    let mut payments = transfers
        .iter()
        .map(HtlcPayment::try_from)
        .collect::<Result<Vec<_>, _>>()?;
    payments.sort_by_key(|payment| Reverse(payment.timestamp));
    Ok(payments)
}

#[cfg(test)]
mod tests;
