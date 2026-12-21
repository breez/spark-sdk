use spark_wallet::{SparkAddress, TokenRecipient};

use crate::{
    error::SdkError,
    models::{
        BatchDestination, Payment, ResolvedBatchRecipient, SendBatchRequest, SendBatchResponse,
    },
    sdk::BreezSdk,
    signer::ExternalPreparedTokenTransaction,
    utils::token::map_and_persist_token_transaction_payments,
};

pub(in crate::sdk) async fn send(
    sdk: &BreezSdk,
    request: SendBatchRequest,
) -> Result<SendBatchResponse, SdkError> {
    let recipients = to_token_recipients(&request.prepare_response.recipients)?;

    let token_transaction = sdk
        .spark_wallet
        .transfer_tokens(recipients, None, None)
        .await?;

    let payments = map_and_persist_token_transaction_payments(
        &sdk.spark_wallet,
        &sdk.storage,
        &token_transaction,
    )
    .await?;

    super::emit_payments(sdk, &payments).await;

    Ok(SendBatchResponse { payments })
}

/// Turns the prepare response back into what the wallet pays. Invoices are
/// passed on as invoices rather than as their resolved address so the wallet
/// re-validates them and attaches them to the transaction: a prepare response is
/// caller-supplied, and an invoice may have expired since it was built.
pub(in crate::sdk) fn to_token_recipients(
    recipients: &[ResolvedBatchRecipient],
) -> Result<Vec<TokenRecipient>, SdkError> {
    recipients
        .iter()
        .map(|recipient| match &recipient.destination {
            BatchDestination::SparkInvoice { invoice_details } => {
                Ok(TokenRecipient::Invoice {
                    invoice: invoice_details.invoice.clone(),
                    amount: Some(recipient.amount),
                })
            }
            BatchDestination::SparkAddress { address } => Ok(TokenRecipient::Address {
                token_id: recipient.token_identifier.clone().ok_or_else(|| {
                    SdkError::InvalidInput(format!(
                        "A batch cannot send sats yet, so address {address} needs a token identifier"
                    ))
                })?,
                amount: recipient.amount,
                receiver_address: address
                    .parse::<SparkAddress>()
                    .map_err(|_| SdkError::InvalidInput("Invalid spark address".to_string()))?,
            }),
        })
        .collect()
}

/// Broadcasts a batch package signed outside the SDK, returning every payment it
/// produced.
pub(in crate::sdk) async fn send_signed(
    sdk: &BreezSdk,
    token_context: &[u8],
    signed: &ExternalPreparedTokenTransaction,
) -> Result<Vec<Payment>, SdkError> {
    let token_transaction =
        super::spark_address::broadcast_signed_token_package(sdk, token_context, signed).await?;
    map_and_persist_token_transaction_payments(&sdk.spark_wallet, &sdk.storage, &token_transaction)
        .await
}

/// Recovers the payments of an already-published batch from the one payment id
/// recorded for its package. The id is `<tx hash>:<vout>`, so the transaction is
/// fetched by that hash and mapped again rather than read back from storage,
/// which misses a payment whose write failed at the first publish.
pub(in crate::sdk) async fn payments_for_published_batch(
    sdk: &BreezSdk,
    payment_id: String,
) -> Result<Vec<Payment>, SdkError> {
    let Some((tx_hash, _vout)) = payment_id.split_once(':') else {
        return Err(SdkError::Generic(format!(
            "Not a token payment id: {payment_id}"
        )));
    };
    let transactions = sdk
        .spark_wallet
        .get_token_transactions_by_hashes(vec![tx_hash.to_string()])
        .await?;
    let transaction = transactions
        .first()
        .ok_or_else(|| SdkError::Generic(format!("Token transaction {tx_hash} not found")))?;
    map_and_persist_token_transaction_payments(&sdk.spark_wallet, &sdk.storage, transaction).await
}
