use std::{collections::HashMap, sync::Arc};

use breez_sdk_common::input::{
    InputType, PaymentRequestSource, SparkInvoiceDetails, parse_spark_address,
};
use platform_utils::time::UNIX_EPOCH;
use spark_wallet::{BURN_PUBLIC_KEY, PublicKey, SparkWallet};
use tracing::debug;

use crate::{
    Payment, PaymentDetails, PaymentMethod, PaymentStatus, PaymentType, SdkError, Storage,
    TokenMetadata, TokenTransactionType, persist::ObjectCacheRepository,
    utils::payments::store_sent_payment,
};

/// Returns the metadata for the given token identifiers.
///
/// Results are not guaranteed to be in the same order as the input token identifiers.
///
/// If the metadata is not found in the object cache, it will be queried from the Spark network.
/// The metadata is then cached in the object cache.
pub async fn get_tokens_metadata_cached_or_query(
    spark_wallet: &SparkWallet,
    object_repository: &ObjectCacheRepository,
    token_identifiers: &[&str],
) -> Result<Vec<TokenMetadata>, SdkError> {
    let mut cached_results = Vec::new();
    let mut uncached_identifiers = Vec::new();
    for token_identifier in token_identifiers {
        if let Some(metadata) = object_repository
            .fetch_token_metadata(token_identifier)
            .await?
        {
            cached_results.push(metadata);
        } else {
            uncached_identifiers.push(*token_identifier);
        }
    }

    // Skips the token output store: its rows can predate a metadata field, and caching one here
    // would leave that field unset for good.
    let queried_results = spark_wallet
        .query_tokens_metadata(uncached_identifiers.as_slice(), &[])
        .await?
        .into_iter()
        .map(Into::into)
        .collect();

    for result in &queried_results {
        object_repository.save_token_metadata(result).await?;
    }

    Ok([cached_results, queried_results].concat())
}

/// Returns whether the inputs of `transaction` are owned by `identity_public_key`.
///
/// For transfer inputs, the owner is determined by looking up the spent output
/// on `parent_transaction`. For mint and create inputs the answer is always
/// `false`. Assumes all inputs of `transaction` share the same owner public key.
pub fn token_tx_inputs_are_ours(
    transaction: &spark_wallet::TokenTransaction,
    parent_transaction: Option<&spark_wallet::TokenTransaction>,
    identity_public_key: PublicKey,
) -> Result<bool, SdkError> {
    match &transaction.inputs {
        spark_wallet::TokenInputs::Transfer(token_transfer_input) => {
            let first_input = token_transfer_input
                .outputs_to_spend
                .first()
                .ok_or_else(|| SdkError::Generic("No input in token transfer input".to_string()))?;
            let parent = parent_transaction.ok_or_else(|| {
                SdkError::Generic("Parent transaction required for transfer input".to_string())
            })?;
            let output = parent
                .outputs
                .get(first_input.prev_token_tx_vout as usize)
                .ok_or_else(|| SdkError::Generic("Output not found".to_string()))?;
            Ok(output.owner_public_key == identity_public_key)
        }
        spark_wallet::TokenInputs::Mint(_) | spark_wallet::TokenInputs::Create(_) => Ok(false),
    }
}

/// Why a token transaction could not be mapped to payments.
#[derive(Debug)]
pub(crate) enum TokenPaymentsError {
    /// No metadata is known for a token the transaction pays out.
    MissingMetadata(String),
    /// The transaction is malformed.
    Invalid(String),
}

impl From<TokenPaymentsError> for SdkError {
    fn from(value: TokenPaymentsError) -> Self {
        match value {
            TokenPaymentsError::MissingMetadata(msg) | TokenPaymentsError::Invalid(msg) => {
                SdkError::Generic(msg)
            }
        }
    }
}

/// Converts a token transaction to payments
///
/// Each resulting payment corresponds to a tx output (change outputs don't result in payments).
///
/// Assumes all inputs of a token transaction share the same owner public key.
pub async fn token_transaction_to_payments(
    spark_wallet: &SparkWallet,
    object_repository: &ObjectCacheRepository,
    transaction: &spark_wallet::TokenTransaction,
    tx_inputs_are_ours: bool,
) -> Result<Vec<Payment>, SdkError> {
    let metadata_by_token =
        get_token_transaction_metadata(spark_wallet, object_repository, transaction).await?;
    Ok(payments_from_token_transaction(
        transaction,
        &metadata_by_token,
        spark_wallet.get_identity_public_key(),
        tx_inputs_are_ours,
    )?)
}

/// Returns the metadata of the tokens in `transaction`'s outputs, keyed by token identifier.
pub(crate) async fn get_token_transaction_metadata(
    spark_wallet: &SparkWallet,
    object_repository: &ObjectCacheRepository,
    transaction: &spark_wallet::TokenTransaction,
) -> Result<HashMap<String, TokenMetadata>, SdkError> {
    let mut token_identifiers: Vec<&str> = transaction
        .outputs
        .iter()
        .map(|o| o.token_identifier.as_ref())
        .collect();
    token_identifiers.sort_unstable();
    token_identifiers.dedup();
    if token_identifiers.is_empty() {
        return Ok(HashMap::new());
    }

    Ok(
        get_tokens_metadata_cached_or_query(spark_wallet, object_repository, &token_identifiers)
            .await?
            .into_iter()
            .map(|m| (m.identifier.clone(), m))
            .collect(),
    )
}

/// Converts a token transaction to payments using already fetched token metadata.
///
/// See [`token_transaction_to_payments`].
#[allow(clippy::too_many_lines)]
pub(crate) fn payments_from_token_transaction(
    transaction: &spark_wallet::TokenTransaction,
    metadata_by_token: &HashMap<String, TokenMetadata>,
    identity_public_key: PublicKey,
    tx_inputs_are_ours: bool,
) -> Result<Vec<Payment>, TokenPaymentsError> {
    // Transactions with no outputs (e.g. Create) produce no payments
    if transaction.outputs.is_empty() {
        debug!(
            "Skipping token transaction with no outputs: hash={}, inputs={:?}",
            hex::encode(&transaction.hash),
            transaction.inputs,
        );
        return Ok(Vec::new());
    }

    let is_mint_transaction = matches!(&transaction.inputs, spark_wallet::TokenInputs::Mint(..));
    let is_transfer_transaction =
        matches!(&transaction.inputs, spark_wallet::TokenInputs::Transfer(..));

    let timestamp = transaction
        .created_timestamp
        .duration_since(UNIX_EPOCH)
        .map_err(|_| {
            TokenPaymentsError::Invalid(
                "Token transaction created timestamp is before UNIX_EPOCH".to_string(),
            )
        })?
        .as_secs();

    let mut payments = Vec::new();

    let mut unmatched_invoices = Vec::new();
    for invoice_str in &transaction.fulfilled_invoices {
        if let Some(InputType::SparkInvoice(invoice)) =
            parse_spark_address(invoice_str, &PaymentRequestSource::default())
        {
            unmatched_invoices.push(invoice);
        }
    }
    // `fulfilled_invoices` arrives in the caller's order when we broadcast the
    // transaction ourselves, and in the operators' order when we learn of it by
    // syncing. Sort by the invoice string, the order the protocol itself puts
    // attachments in, so that every wallet attributes the same invoice to the
    // same payment regardless of how it saw the transaction.
    unmatched_invoices.sort_by(|a, b| a.invoice.cmp(&b.invoice));

    for (vout, output) in transaction.outputs.iter().enumerate() {
        let payment_type = if tx_inputs_are_ours && output.owner_public_key != identity_public_key {
            // If inputs are ours and outputs are not ours, add an outgoing payment
            PaymentType::Send
        } else if (!tx_inputs_are_ours || is_mint_transaction)
            && output.owner_public_key == identity_public_key
        {
            // Add an incoming payment if:
            // - If inputs are not ours and outputs are ours
            // - If it's a mint transaction and outputs are ours
            PaymentType::Receive
        } else {
            continue;
        };

        let id = format!("{}:{}", transaction.hash, vout);

        let metadata = metadata_by_token
            .get(&output.token_identifier)
            .ok_or_else(|| {
                TokenPaymentsError::MissingMetadata(format!(
                    "Token metadata not found for {}",
                    output.token_identifier
                ))
            })?;

        let invoice = take_invoice_for_output(
            &mut unmatched_invoices,
            &output.owner_public_key.to_string(),
            &output.token_identifier,
            output.token_amount,
        );

        let mut tx_type = match transaction.inputs {
            spark_wallet::TokenInputs::Mint(..) => TokenTransactionType::Mint,
            spark_wallet::TokenInputs::Transfer(..) => TokenTransactionType::Transfer,
            spark_wallet::TokenInputs::Create(..) => {
                return Err(TokenPaymentsError::Invalid(
                    "Create token transactions are not expected to have outputs".to_string(),
                ));
            }
        };

        if output.owner_public_key.serialize() == *BURN_PUBLIC_KEY {
            tx_type = TokenTransactionType::Burn;
        }

        let payment = Payment {
            id,
            payment_type,
            status: PaymentStatus::from_token_transaction_status(
                transaction.status,
                is_transfer_transaction,
            ),
            amount: output.token_amount,
            fees: 0, // TODO: calculate actual fees when they start being charged
            timestamp,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: metadata.clone().into(),
                tx_hash: transaction.hash.clone(),
                tx_type,
                invoice_details: invoice.map(Into::into),
                conversion_info: None,
            }),
            conversion_details: None,
        };
        payments.push(payment);
    }

    if !unmatched_invoices.is_empty() {
        debug!(
            "{} fulfilled invoice(s) on tx {} matched no output",
            unmatched_invoices.len(),
            transaction.hash
        );
    }

    Ok(payments)
}

/// Picks the invoice that `output` pays, removing it so no invoice is attached to
/// two payments.
///
/// The protocol carries no output-to-invoice mapping: `InvoiceAttachment` holds
/// only the invoice string, and attachments are sorted before broadcast, so even
/// their order says nothing about which output pays which. The match is therefore
/// inferred from payee, token and amount, preferring an exact amount over an
/// invoice that left the amount to the sender.
///
/// Two invoices from the same payee for the same token and amount are
/// indistinguishable, so either assignment is equally correct. Which one is taken
/// depends on the order of `unmatched`, so callers must put it in a canonical
/// order first, or two wallets seeing the same transaction from different sources
/// would attribute those invoices differently.
///
/// An output paid to a plain address matches on the same three fields, so in a
/// batch paying one payee the same token and amount both by address and by
/// invoice, the address output can take the invoice. Only which of the two
/// payments carries the invoice differs: both pay that payee that amount.
fn take_invoice_for_output(
    unmatched: &mut Vec<SparkInvoiceDetails>,
    owner_public_key: &str,
    token_identifier: &str,
    amount: u128,
) -> Option<SparkInvoiceDetails> {
    let payable = |invoice: &SparkInvoiceDetails| {
        invoice.identity_public_key == owner_public_key
            && invoice.token_identifier.as_deref() == Some(token_identifier)
    };

    let position = unmatched
        .iter()
        .position(|i| payable(i) && i.amount == Some(amount))
        .or_else(|| {
            unmatched
                .iter()
                .position(|i| payable(i) && i.amount.is_none())
        })?;
    Some(unmatched.remove(position))
}

/// Persists every payment the transaction produced, one per output paying
/// someone else, in vout order.
pub(crate) async fn map_and_persist_token_transaction_payments(
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    token_transaction: &spark_wallet::TokenTransaction,
) -> Result<Vec<Payment>, SdkError> {
    let object_repository = ObjectCacheRepository::new(storage.clone());
    let payments =
        token_transaction_to_payments(spark_wallet, &object_repository, token_transaction, true)
            .await?;
    for payment in &payments {
        store_sent_payment(storage, payment).await;
    }

    if payments.is_empty() {
        return Err(SdkError::Generic(
            "No payment created from token transaction".to_string(),
        ));
    }
    Ok(payments)
}

pub(crate) async fn map_and_persist_token_transaction(
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    token_transaction: &spark_wallet::TokenTransaction,
) -> Result<Payment, SdkError> {
    let payments =
        map_and_persist_token_transaction_payments(spark_wallet, storage, token_transaction)
            .await?;
    payments.into_iter().next().ok_or(SdkError::Generic(
        "No payment created from token transaction".to_string(),
    ))
}

#[cfg(test)]
mod tests;
