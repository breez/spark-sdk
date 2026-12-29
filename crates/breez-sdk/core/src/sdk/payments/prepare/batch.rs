use std::collections::HashSet;

use spark_wallet::MAX_TOKEN_TX_OUTPUTS;

use crate::{
    InputType, SparkInvoiceDetails,
    error::SdkError,
    models::{
        BatchDestination, BatchRecipient, BatchTotal, PrepareSendBatchRequest,
        PrepareSendBatchResponse, ResolvedBatchRecipient,
    },
    sdk::BreezSdk,
    sdk::payments::validation,
};

pub(in crate::sdk::payments) async fn prepare(
    sdk: &BreezSdk,
    request: PrepareSendBatchRequest,
) -> Result<PrepareSendBatchResponse, SdkError> {
    if request.recipients.is_empty() {
        return Err(SdkError::InvalidInput(
            "At least one recipient is required".to_string(),
        ));
    }

    let identity_public_key = sdk.spark_wallet.get_identity_public_key().to_string();

    let mut recipients = Vec::with_capacity(request.recipients.len());
    let mut invoices = HashSet::new();
    for recipient in request.recipients {
        let resolved = resolve(sdk, recipient, &identity_public_key).await?;
        // The same invoice twice would attach twice and pay twice for one
        // request. A repeated plain address is two outputs to one payee, which
        // is a legitimate batch.
        if let BatchDestination::SparkInvoice { invoice_details } = &resolved.destination
            && !invoices.insert(invoice_details.invoice.clone())
        {
            return Err(SdkError::InvalidInput(format!(
                "Invoice appears more than once: {}",
                invoice_details.invoice
            )));
        }
        recipients.push(resolved);
    }

    let totals = totals(&recipients)?;
    validate_output_cap(recipients.len(), totals.len())?;
    validate_invoiced_batch_is_single_token(&recipients, &totals)?;

    Ok(PrepareSendBatchResponse { recipients, totals })
}

/// Rejects a batch that cannot fit the transaction output cap even before input
/// selection decides how many change outputs there really are.
///
/// The builder appends one change output per token with a remainder, and rejects
/// the transaction past the cap with a message from deep inside construction.
/// Failing here instead lets the caller act on it. The count is worst-case (one
/// change output assumed per token): whether a token produces change is only
/// known once inputs are selected at send time, and a verdict that depended on
/// the balance at prepare time could flip by the time the caller sends.
fn validate_output_cap(recipient_count: usize, token_count: usize) -> Result<(), SdkError> {
    let outputs = recipient_count
        .checked_add(token_count)
        .ok_or_else(|| SdkError::InvalidInput("Too many recipients".to_string()))?;
    if outputs > MAX_TOKEN_TX_OUTPUTS {
        return Err(SdkError::InvalidInput(format!(
            "A batch is limited to {MAX_TOKEN_TX_OUTPUTS} outputs, counting one change output \
             per token: {recipient_count} recipients across {token_count} token(s) needs {outputs}"
        )));
    }
    Ok(())
}

/// Rejects a batch that pays a Spark invoice and spans more than one token.
///
/// The operators read a token transaction carrying an invoice as paying the
/// token of its first output, and require every attached invoice to name that
/// same token. Such a batch has to be sent as one batch per token.
fn validate_invoiced_batch_is_single_token(
    recipients: &[ResolvedBatchRecipient],
    totals: &[BatchTotal],
) -> Result<(), SdkError> {
    let pays_an_invoice = recipients
        .iter()
        .any(|r| matches!(r.destination, BatchDestination::SparkInvoice { .. }));
    if pays_an_invoice && totals.len() > 1 {
        return Err(SdkError::InvalidInput(format!(
            "A batch that pays a Spark invoice is limited to a single token, but this one spans \
             {}: send one batch per token",
            totals.len()
        )));
    }
    Ok(())
}

/// Resolves one requested recipient into the concrete destination, asset and
/// amount that will be sent, decoding an invoice payment request when there is
/// one.
///
/// A bare address with no token identifier names sats, which a batch cannot
/// send yet: only a token transaction can pay several recipients today.
async fn resolve(
    sdk: &BreezSdk,
    recipient: BatchRecipient,
    identity_public_key: &str,
) -> Result<ResolvedBatchRecipient, SdkError> {
    let (token_identifier, amount, destination) =
        match sdk.parse(&recipient.payment_request).await? {
            InputType::SparkInvoice(details) => {
                let (token_identifier, amount) =
                    resolve_invoice(&details, &recipient, identity_public_key)?;
                (
                    token_identifier,
                    amount,
                    BatchDestination::SparkInvoice {
                        invoice_details: details,
                    },
                )
            }
            InputType::SparkAddress(_) => {
                let token_identifier = recipient.token_identifier.clone().ok_or_else(|| {
                    SdkError::InvalidInput(format!(
                        "A batch cannot send sats yet, so address {} needs a token identifier",
                        recipient.payment_request
                    ))
                })?;
                let amount = recipient.amount.ok_or_else(|| {
                    SdkError::InvalidInput(format!(
                        "Amount is required for address {}",
                        recipient.payment_request
                    ))
                })?;
                (
                    token_identifier,
                    amount,
                    BatchDestination::SparkAddress {
                        address: recipient.payment_request.clone(),
                    },
                )
            }
            _ => {
                return Err(SdkError::InvalidInput(format!(
                    "A batch recipient must be a Spark address or a Spark invoice: {}",
                    recipient.payment_request
                )));
            }
        };

    if amount == 0 {
        return Err(SdkError::InvalidInput(format!(
            "Amount must be greater than 0 for {}",
            recipient.payment_request
        )));
    }

    Ok(ResolvedBatchRecipient {
        destination,
        amount,
        token_identifier: Some(token_identifier),
    })
}

/// Reads the token and amount an invoice recipient pays, taking what the invoice
/// itself specifies and rejecting a request that contradicts it.
fn resolve_invoice(
    details: &SparkInvoiceDetails,
    recipient: &BatchRecipient,
    identity_public_key: &str,
) -> Result<(String, u128), SdkError> {
    validation::validate_spark_invoice_payable(details, identity_public_key)?;

    let token_identifier = details.token_identifier.clone().ok_or_else(|| {
        SdkError::InvalidInput(format!(
            "A batch cannot send sats yet, but this invoice requests them: {}",
            recipient.payment_request
        ))
    })?;
    if let Some(requested) = &recipient.token_identifier
        && requested != &token_identifier
    {
        return Err(SdkError::InvalidInput(format!(
            "Requested token identifier does not match invoice token identifier: {}",
            recipient.payment_request
        )));
    }

    match (details.amount, recipient.amount) {
        (Some(invoice_amount), Some(requested)) if invoice_amount != requested => {
            Err(SdkError::InvalidInput(format!(
                "Requested amount does not match invoice amount: {}",
                recipient.payment_request
            )))
        }
        (Some(amount), _) | (None, Some(amount)) => Ok((token_identifier, amount)),
        (None, None) => Err(SdkError::InvalidInput(format!(
            "Amount is required when the invoice has no amount: {}",
            recipient.payment_request
        ))),
    }
}

/// Sums what the batch debits per asset, in the order each asset is first
/// requested.
fn totals(recipients: &[ResolvedBatchRecipient]) -> Result<Vec<BatchTotal>, SdkError> {
    let mut totals: Vec<BatchTotal> = Vec::new();
    for recipient in recipients {
        if let Some(total) = totals
            .iter_mut()
            .find(|t| t.token_identifier == recipient.token_identifier)
        {
            total.amount = total.amount.checked_add(recipient.amount).ok_or_else(|| {
                SdkError::InvalidInput(format!(
                    "Total amount overflows for token {:?}",
                    recipient.token_identifier
                ))
            })?;
        } else {
            totals.push(BatchTotal {
                token_identifier: recipient.token_identifier.clone(),
                amount: recipient.amount,
            });
        }
    }
    Ok(totals)
}

#[cfg(test)]
mod tests;
