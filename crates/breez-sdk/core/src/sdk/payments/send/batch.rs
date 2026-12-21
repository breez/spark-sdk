use spark_wallet::{SparkAddress, TokenRecipient};
use tracing::warn;

use crate::{
    error::SdkError,
    models::{
        BatchDestination, ListPaymentsRequest, Payment, PaymentDetailsFilter,
        ResolvedBatchRecipient, SendBatchRequest, SendBatchResponse,
    },
    persist::ObjectCacheRepository,
    sdk::BreezSdk,
    signer::ExternalPreparedTokenTransaction,
    utils::token::{map_and_persist_token_transaction_payments, token_transaction_to_payments},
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
/// recorded for its package, `<tx hash>:<vout>`. The operator's copy of the
/// transaction lists a payment whose write failed at the first publish, and the
/// stored rows stand in when the operator cannot be reached. Nothing is written:
/// sync stores the missing rows and raises their events.
pub(in crate::sdk) async fn payments_for_published_batch(
    sdk: &BreezSdk,
    payment_id: String,
) -> Result<Vec<Payment>, SdkError> {
    let Some((tx_hash, _vout)) = payment_id.split_once(':') else {
        return Err(SdkError::Generic(format!(
            "Not a token payment id: {payment_id}"
        )));
    };
    let stored = stored_batch_payments(sdk, tx_hash)
        .await
        .unwrap_or_else(|e| {
            warn!("Failed to list the stored payments of batch {tx_hash}: {e:?}");
            Vec::new()
        });
    let fetched = fetched_batch_payments(sdk, tx_hash)
        .await
        .unwrap_or_else(|e| {
            warn!("Failed to fetch batch {tx_hash} from the operator: {e:?}");
            Vec::new()
        });
    let payments = merge_batch_payments(fetched, stored);
    if payments.is_empty() {
        return Err(SdkError::Generic(format!(
            "No payments found for token transaction {tx_hash}"
        )));
    }
    Ok(payments)
}

async fn stored_batch_payments(sdk: &BreezSdk, tx_hash: &str) -> Result<Vec<Payment>, SdkError> {
    Ok(sdk
        .storage
        .list_payments(
            ListPaymentsRequest {
                payment_details_filter: Some(vec![PaymentDetailsFilter::Token {
                    conversion_refund_needed: None,
                    tx_hash: Some(tx_hash.to_string()),
                    tx_type: None,
                }]),
                ..Default::default()
            }
            .into(),
        )
        .await?)
}

async fn fetched_batch_payments(sdk: &BreezSdk, tx_hash: &str) -> Result<Vec<Payment>, SdkError> {
    let transactions = sdk
        .spark_wallet
        .get_token_transactions_by_hashes(vec![tx_hash.to_string()])
        .await?;
    let Some(transaction) = transactions.first() else {
        return Ok(Vec::new());
    };
    let object_repository = ObjectCacheRepository::new(sdk.storage.clone());
    token_transaction_to_payments(&sdk.spark_wallet, &object_repository, transaction, true).await
}

/// Every payment of the batch in recipient order, which is the order of the
/// outputs. A stored row is taken over the fetched one since it carries the
/// payment's metadata.
fn merge_batch_payments(fetched: Vec<Payment>, mut stored: Vec<Payment>) -> Vec<Payment> {
    let mut payments: Vec<Payment> = fetched
        .into_iter()
        .filter(|f| !stored.iter().any(|s| s.id == f.id))
        .collect();
    payments.append(&mut stored);
    payments.sort_by_key(|p| vout_of(&p.id));
    payments
}

/// The vout a token payment id ends with, or `u32::MAX` for an id that carries
/// none, which sorts it last rather than reordering the batch around it.
fn vout_of(payment_id: &str) -> u32 {
    payment_id
        .rsplit_once(':')
        .and_then(|(_, vout)| vout.parse().ok())
        .unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{PaymentMethod, PaymentStatus, PaymentType};

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn payment(vout: u32, status: PaymentStatus) -> Payment {
        Payment {
            id: format!("hash:{vout}"),
            payment_type: PaymentType::Send,
            status,
            amount: 100,
            fees: 0,
            timestamp: 1,
            method: PaymentMethod::Token,
            details: None,
            conversion_details: None,
        }
    }

    fn ids(payments: &[Payment]) -> Vec<&str> {
        payments.iter().map(|p| p.id.as_str()).collect()
    }

    #[macros::test_all]
    fn merge_returns_a_payment_whose_row_is_missing() {
        let fetched = (0..3)
            .map(|vout| payment(vout, PaymentStatus::Completed))
            .collect();
        // Listed newest first, with the vout 1 row never stored.
        let stored = vec![
            payment(2, PaymentStatus::Pending),
            payment(0, PaymentStatus::Pending),
        ];

        let merged = merge_batch_payments(fetched, stored);

        assert_eq!(ids(&merged), ["hash:0", "hash:1", "hash:2"]);
        let statuses: Vec<_> = merged.iter().map(|p| p.status).collect();
        assert_eq!(
            statuses,
            [
                PaymentStatus::Pending,
                PaymentStatus::Completed,
                PaymentStatus::Pending
            ]
        );
    }

    #[macros::test_all]
    fn merge_falls_back_to_stored_rows_in_vout_order() {
        let stored = vec![
            payment(1, PaymentStatus::Pending),
            payment(0, PaymentStatus::Pending),
        ];

        let merged = merge_batch_payments(Vec::new(), stored);

        assert_eq!(ids(&merged), ["hash:0", "hash:1"]);
    }
}
