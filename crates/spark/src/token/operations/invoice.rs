use platform_utils::time::UNIX_EPOCH;
use spark_primitives::{
    FinalizeTokenInvoiceRequest, PrepareTokenInvoiceRequest, PreparedTokenInvoice,
    finalize_token_invoice, prepare_token_invoice,
};

use crate::{
    Network,
    address::{SparkAddress, TokensPayment, error::AddressError, sign_invoice},
    signer::{SparkInvoiceKind, SparkSigner},
    token::bech32m_decode_token_id,
    utils::byte_padding::BytePadding,
};

pub(crate) fn hash(
    address: &SparkAddress,
    payment: &TokensPayment,
) -> Result<Vec<u8>, AddressError> {
    Ok(prepare(address, payment)?.spark_invoice_hash)
}

pub(crate) async fn encode(
    address: &SparkAddress,
    payment: &TokensPayment,
    spark_signer: &dyn SparkSigner,
) -> Result<String, AddressError> {
    let prepared = prepare(address, payment)?;
    let signature = sign_invoice(
        spark_signer,
        SparkInvoiceKind::Tokens,
        &prepared.spark_invoice_hash,
    )
    .await?;
    finalize_token_invoice(FinalizeTokenInvoiceRequest {
        receiver_identity_public_key: address.identity_public_key.serialize().to_vec(),
        network: network_as_u32(address.network),
        spark_invoice_fields_bytes: prepared.spark_invoice_fields_bytes,
        signature: Some(signature.serialize().to_vec()),
    })
    .map_err(|e| AddressError::Other(format!("Failed to finalize token invoice: {e}")))
}

fn prepare(
    address: &SparkAddress,
    payment: &TokensPayment,
) -> Result<PreparedTokenInvoice, AddressError> {
    let invoice_fields = address
        .spark_invoice_fields
        .as_ref()
        .ok_or_else(|| AddressError::Other("No invoice fields".to_string()))?;

    let token_identifier = payment
        .token_identifier
        .as_deref()
        .map(|id| {
            bech32m_decode_token_id(id, None)
                .map_err(|e| AddressError::Other(format!("Invalid token identifier: {e}")))
        })
        .transpose()?;

    let token_amount = payment.amount.map(|a| a.to_unpadded_be_bytes());

    let sender_spark_address = invoice_fields
        .sender_public_key
        .map(|pk| SparkAddress::new(pk, address.network, None).to_address_string())
        .transpose()?;

    let expiry_time_unix_millis = invoice_fields.expiry_time.map(|t| {
        t.duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    });

    prepare_token_invoice(PrepareTokenInvoiceRequest {
        receiver_identity_public_key: address.identity_public_key.serialize().to_vec(),
        network: network_as_u32(address.network),
        token_identifier,
        token_amount,
        memo: invoice_fields.memo.clone(),
        sender_spark_address,
        expiry_time_unix_millis,
        invoice_id: Some(invoice_fields.id.as_bytes().to_vec()),
    })
    .map_err(|e| AddressError::Other(format!("Failed to prepare token invoice: {e}")))
}

fn network_as_u32(network: Network) -> u32 {
    u32::try_from(network.to_proto_network() as i32).unwrap_or_default()
}

#[cfg(test)]
mod tests;

/// Cross-language signing-hash fixtures. JS is the source of truth; these vectors are
/// shared with Go and spark-primitives. If this test fails, Breez's hash has drifted
/// from the rest of the ecosystem and signatures produced elsewhere will not verify.
#[cfg(test)]
mod invoice_hash_fixtures;
