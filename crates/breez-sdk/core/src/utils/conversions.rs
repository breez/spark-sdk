//! Builders for the per-step [`Conversion`] entries that populate the public
//! API, from AMM child payments and from cross-chain `ConversionInfo`.
//!
//! The public types live in [`crate::models`]. Assembling these entries into a
//! [`Payment`]'s conversion details is [`crate::utils::payments`]'s job.

use std::sync::Arc;

use flashnet::AssetTransfer;
use spark_wallet::SparkWallet;

use crate::{
    ConversionInfo, ConversionStatus, Payment, PaymentDetails, PaymentMetadata, PaymentType,
    Storage,
    error::SdkError,
    models::{Conversion, ConversionAsset, ConversionChain, ConversionProvider, ConversionSide},
    persist::ObjectCacheRepository,
    utils::token::token_transaction_to_payments,
};

/// Converts a freshly-produced [`AssetTransfer`] into the [`Payment`] row the
/// SDK would surface once operator-side sync catches up.
///
/// - `AssetTransfer::Spark` → uses the [`Payment::try_from`] adapter on
///   the wallet transfer (no network IO).
/// - `AssetTransfer::Token` → calls [`token_transaction_to_payments`] (cache-
///   backed metadata lookup) and filters to the output matching
///   `payment_id`. Returns `Ok(None)` when no output matches (e.g. token
///   transactions with only a change output, or a `payment_id` mismatch).
pub(crate) async fn payment_from_asset_transfer(
    transfer: AssetTransfer,
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    payment_id: &str,
) -> Result<Option<Payment>, SdkError> {
    match transfer {
        AssetTransfer::Spark(wallet_transfer) => Ok(Some(Payment::try_from(wallet_transfer)?)),
        AssetTransfer::Token(token_tx) => {
            let object_repository = ObjectCacheRepository::new(Arc::clone(storage));
            let payments =
                token_transaction_to_payments(spark_wallet, &object_repository, &token_tx, true)
                    .await?;
            Ok(payments.into_iter().find(|p| p.id == payment_id))
        }
    }
}

/// Persists `metadata` against the payment row corresponding to a
/// freshly-produced [`AssetTransfer`], resolving the payment id directly
/// from the in-hand transfer instead of round-tripping back to the
/// operators.
///
/// The string-identifier variant
/// [`crate::utils::payments::resolve_and_insert_payment_metadata`] calls
/// `get_token_transactions_by_hashes` on the token branch to re-fetch the
/// transaction it needs to derive the payment id; for callers that
/// already received the [`AssetTransfer`] from `transfer_to_deposit` /
/// `transfer_asset`, that fetch is wasted work. This helper takes the
/// transfer by reference and skips the network step.
///
/// The payment id is locally resolvable from the in-hand transfer, so the row
/// insert is attempted directly. On a storage write failure the `metadata` is
/// instead cached under `transfer.id()` (the sync-time identifier: the Spark
/// `payment.id` or the token `tx_hash`), so the next sync's
/// [`crate::sync::SparkSyncService::apply_payment_metadata`] reapplies it into
/// the row. Errors only if both the insert and the cache write fail.
pub(crate) async fn resolve_and_insert_payment_metadata_for_transfer(
    transfer: &AssetTransfer,
    metadata: PaymentMetadata,
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    tx_inputs_are_ours: bool,
) -> Result<String, SdkError> {
    let payment_id = match transfer {
        AssetTransfer::Spark(wallet_transfer) => wallet_transfer.id.to_string(),
        AssetTransfer::Token(token_tx) => {
            let object_repository = ObjectCacheRepository::new(Arc::clone(storage));
            let payments = token_transaction_to_payments(
                spark_wallet,
                &object_repository,
                token_tx,
                tx_inputs_are_ours,
            )
            .await?;
            payments.first().map(|p| p.id.clone()).ok_or_else(|| {
                SdkError::Generic(
                    "Token transaction has no outputs that produce a Payment row".to_string(),
                )
            })?
        }
    };

    // Cache key is the sync-time identifier (`transfer.id()`), not the resolved
    // `payment_id`: token payment ids carry a `:vout` suffix that
    // `apply_payment_metadata` does not key on.
    crate::utils::payments::insert_payment_metadata_with_cache_fallback(
        storage,
        payment_id.clone(),
        &transfer.id(),
        metadata,
    )
    .await?;

    Ok(payment_id)
}

/// Extract `ConversionInfo` from whichever [`PaymentDetails`] variant carries
/// it. Cross-chain conversion info can sit on `Lightning` (Boltz hold-invoice
/// pays), `Spark`, or `Token` details — this helper hides the variant match
/// so callers can write a single destructure regardless of provider.
pub(crate) fn extract_conversion_info(details: Option<PaymentDetails>) -> Option<ConversionInfo> {
    match details? {
        PaymentDetails::Spark {
            conversion_info, ..
        }
        | PaymentDetails::Token {
            conversion_info, ..
        }
        | PaymentDetails::Lightning {
            conversion_info, ..
        } => conversion_info,
        _ => None,
    }
}

/// Components extracted from a payment's details for building a conversion side.
struct SideInfo<'a> {
    chain: ConversionChain,
    asset: ConversionAsset,
    conversion_info: Option<&'a ConversionInfo>,
}

/// Extracts chain, asset, and conversion info from a payment's details.
fn extract_side_info(payment: &Payment) -> Result<SideInfo<'_>, SdkError> {
    match &payment.details {
        Some(PaymentDetails::Token {
            metadata,
            conversion_info,
            ..
        }) => Ok(SideInfo {
            chain: ConversionChain::Spark,
            asset: ConversionAsset {
                ticker: metadata.ticker.clone(),
                identifier: Some(metadata.identifier.clone()),
                decimals: metadata.decimals,
            },
            conversion_info: conversion_info.as_ref(),
        }),
        Some(PaymentDetails::Spark {
            conversion_info, ..
        }) => Ok(SideInfo {
            chain: ConversionChain::Spark,
            asset: btc_asset(),
            conversion_info: conversion_info.as_ref(),
        }),
        Some(PaymentDetails::Lightning {
            conversion_info, ..
        }) => Ok(SideInfo {
            chain: ConversionChain::Lightning,
            asset: btc_asset(),
            conversion_info: conversion_info.as_ref(),
        }),
        _ => Err(SdkError::Generic(format!(
            "Unsupported payment details for conversion side on payment {}",
            payment.id
        ))),
    }
}

/// The BTC/sats asset — amounts are already in the smallest unit.
fn btc_asset() -> ConversionAsset {
    ConversionAsset {
        ticker: "BTC".to_string(),
        identifier: None,
        decimals: 0,
    }
}

/// Builds an AMM conversion from a send/receive child payment pair.
pub fn build_amm_conversion(send: &Payment, recv: &Payment) -> Result<Conversion, SdkError> {
    let from_side = extract_side_info(send)?;
    let to_side = extract_side_info(recv)?;

    let from_conv_fee = from_side
        .conversion_info
        .and_then(ConversionInfo::fee)
        .unwrap_or(0);
    let to_conv_fee = to_side
        .conversion_info
        .and_then(ConversionInfo::fee)
        .unwrap_or(0);

    let amm_info = from_side
        .conversion_info
        .filter(|i| i.is_amm())
        .or_else(|| to_side.conversion_info.filter(|i| i.is_amm()));
    let (status, amount_adjustment) = match amm_info {
        Some(ConversionInfo::Amm {
            status,
            amount_adjustment,
            ..
        }) => (status.clone(), amount_adjustment.clone()),
        _ => (ConversionStatus::Completed, None),
    };

    Ok(Conversion {
        provider: ConversionProvider::Amm,
        status,
        from: ConversionSide {
            chain: from_side.chain,
            asset: from_side.asset,
            amount: send.amount,
            fee: send.fees.saturating_add(from_conv_fee),
        },
        to: ConversionSide {
            chain: to_side.chain,
            asset: to_side.asset,
            amount: recv.amount,
            fee: recv.fees.saturating_add(to_conv_fee),
        },
        amount_adjustment,
    })
}

/// Builds a cross-chain conversion from an Orchestra or Boltz `ConversionInfo`.
/// Returns None for AMM conversion info (handled separately via child payments).
pub fn build_crosschain_conversion(
    info: &ConversionInfo,
    source_payment: &Payment,
) -> Option<Conversion> {
    let from_side = extract_side_info(source_payment).ok()?;

    match info {
        ConversionInfo::Orchestra {
            chain,
            chain_id,
            asset,
            asset_amount_in,
            estimated_out,
            delivered_amount,
            status,
            fee_amount,
            asset_decimals,
            asset_contract,
            ..
        } => {
            let external_side = |amount| ConversionSide {
                chain: ConversionChain::External {
                    name: chain.clone(),
                    chain_id: chain_id.clone(),
                },
                asset: ConversionAsset {
                    ticker: asset.clone(),
                    identifier: asset_contract.clone(),
                    decimals: *asset_decimals,
                },
                amount,
                fee: fee_amount.unwrap_or(0),
            };
            let spark_side = ConversionSide {
                chain: from_side.chain,
                asset: from_side.asset,
                amount: source_payment.amount,
                fee: 0,
            };
            // The payment row sits on the Spark side (outgoing on send,
            // inbound on receive). `asset_amount_in` is the source-asset
            // amount the sender deposited on receive.
            let (from, to) = match source_payment.payment_type {
                PaymentType::Send => (
                    spark_side,
                    external_side(delivered_amount.unwrap_or(*estimated_out)),
                ),
                PaymentType::Receive => (external_side(asset_amount_in.unwrap_or(0)), spark_side),
            };
            Some(Conversion {
                provider: ConversionProvider::Orchestra,
                status: status.clone(),
                from,
                to,
                amount_adjustment: None,
            })
        }
        ConversionInfo::Boltz {
            chain,
            chain_id,
            asset,
            invoice_amount_sats,
            estimated_out,
            delivered_amount,
            status,
            fee_amount,
            asset_decimals,
            asset_contract,
            ..
        } => Some(Conversion {
            provider: ConversionProvider::Boltz,
            status: status.clone(),
            from: ConversionSide {
                chain: from_side.chain,
                asset: from_side.asset,
                amount: u128::from(*invoice_amount_sats),
                fee: 0,
            },
            to: ConversionSide {
                chain: ConversionChain::External {
                    name: chain.clone(),
                    chain_id: chain_id.clone(),
                },
                asset: ConversionAsset {
                    ticker: asset.clone(),
                    identifier: asset_contract.clone(),
                    decimals: *asset_decimals,
                },
                amount: delivered_amount.unwrap_or(*estimated_out),
                fee: fee_amount.unwrap_or(0),
            },
            amount_adjustment: None,
        }),
        ConversionInfo::Amm { .. } => None,
    }
}

#[cfg(test)]
mod tests;
