//! Shared validation building blocks for the send-payment prepare flow, and
//! for the refund address a cross-chain receive or bridge takes.
//!
//! These are the cross-cutting checks that every payment type enforces. Each
//! per-type `prepare/<type>.rs::validate_request` calls them first, so the
//! complete set of rules for an input type is visible in that type's own file.

use breez_sdk_common::input;

use crate::sdk::SdkInputParser;
use crate::utils::time::try_now_secs;
use crate::{
    Bolt11InvoiceDetails, ConversionOptions, ConversionType, CrossChainRouteFilter,
    CrossChainRoutePair, FeePolicy, InputType, SparkInvoiceDetails,
    cross_chain::{
        CrossChainContext, DEFAULT_CROSS_CHAIN_SLIPPAGE_BPS, MAX_CROSS_CHAIN_SLIPPAGE_BPS,
        MIN_CROSS_CHAIN_SLIPPAGE_BPS,
    },
    error::SdkError,
};

/// Validates that a Spark invoice can be paid by us: it has not expired, and it
/// is not bound to a different sender.
pub(in crate::sdk) fn validate_spark_invoice_payable(
    details: &SparkInvoiceDetails,
    identity_public_key: &str,
) -> Result<(), SdkError> {
    if let Some(expiry_time) = details.expiry_time
        && try_now_secs()? > expiry_time
    {
        return Err(SdkError::InvalidInput("Invoice has expired".to_string()));
    }

    if let Some(sender_public_key) = &details.sender_public_key
        && identity_public_key != sender_public_key
    {
        return Err(SdkError::InvalidInput(format!(
            "Invoice can only be paid by sender public key {sender_public_key}"
        )));
    }

    Ok(())
}

/// Validates that a Bolt11 invoice has not expired.
pub(in crate::sdk) fn validate_bolt11_invoice_not_expired(
    details: &Bolt11InvoiceDetails,
) -> Result<(), SdkError> {
    if try_now_secs()? > details.timestamp.saturating_add(details.expiry) {
        return Err(SdkError::InvalidInput("Invoice has expired".to_string()));
    }
    Ok(())
}

/// Validates that amount is > 0 if provided.
pub(in crate::sdk) fn validate_amount(amount: Option<u128>) -> Result<(), SdkError> {
    if let Some(0) = amount {
        return Err(SdkError::InvalidInput(
            "Amount must be greater than 0".to_string(),
        ));
    }
    Ok(())
}

/// Validates that `FeesIncluded` is not combined with a `FromBitcoin` conversion.
/// `FeesIncluded` + `ToBitcoin` is allowed (send-all-with-conversion from stable balance).
pub(in crate::sdk) fn validate_fee_policy_for_conversion(
    fee_policy: Option<FeePolicy>,
    conversion_options: Option<&ConversionOptions>,
) -> Result<(), SdkError> {
    if fee_policy == Some(FeePolicy::FeesIncluded)
        && conversion_options.is_some()
        && !matches!(
            conversion_options,
            Some(ConversionOptions {
                conversion_type: ConversionType::ToBitcoin { .. },
                ..
            })
        )
    {
        return Err(SdkError::InvalidInput(
            "FeesIncluded cannot be combined with FromBitcoin conversion".to_string(),
        ));
    }
    Ok(())
}

/// Human-readable label for a [`input::CrossChainAddressFamily`] suitable
/// for user-facing error messages.
fn address_family_label(family: input::CrossChainAddressFamily) -> &'static str {
    match family {
        input::CrossChainAddressFamily::Evm => "EVM",
        input::CrossChainAddressFamily::Solana => "Solana",
        input::CrossChainAddressFamily::Tron => "Tron",
        input::CrossChainAddressFamily::Xrp => "XRP",
        input::CrossChainAddressFamily::Zcash => "Zcash",
    }
}

/// Fails when the parsed address's family doesn't match the route's
/// inferable destination family. Skipped when the route is for a
/// native-asset destination (no contract address), so the family can't be
/// inferred from the route alone — the provider validates at submit time.
pub(in crate::sdk) fn validate_address_family_against_route(
    address_family: input::CrossChainAddressFamily,
    route: &CrossChainRoutePair,
) -> Result<(), SdkError> {
    if let Some(route_family) = route.destination_address_family()
        && route_family != address_family
    {
        return Err(SdkError::InvalidInput(format!(
            "Address family ({}) does not match the selected route's chain ({}).",
            address_family_label(address_family),
            route.chain,
        )));
    }
    Ok(())
}

/// Rejects a recipient that is a token contract.
///
/// A TRC20/ERC20 `transfer` to a token's own contract credits the contract's
/// balance, and these contracts expose no way to spend it, so the funds are
/// unrecoverable. Providers screen for this server-side but coverage varies
/// by chain, and by then the Spark leg has already settled.
///
/// `known_contracts` is best-effort: it holds the contracts the route listing
/// surfaced, so an unlisted one still reaches the provider.
pub(in crate::sdk) fn validate_recipient_not_contract_address(
    address: &str,
    address_family: input::CrossChainAddressFamily,
    known_contracts: &[(String, String, String)],
) -> Result<(), SdkError> {
    let matched = known_contracts
        .iter()
        .find(|(contract, ..)| address_family.addresses_equal(contract, address));

    if let Some((_, asset, chain)) = matched {
        return Err(SdkError::InvalidInput(format!(
            "Recipient address is the {asset} token contract on {chain}. \
             Funds sent to a token contract cannot be recovered. \
             Use the wallet address of the recipient instead."
        )));
    }
    Ok(())
}

/// Token contracts to screen the recipient against, as
/// `(contract_address, asset, chain)`, drawn from the route listing plus the
/// selected route itself.
///
/// Both providers scope a `Send` listing to the recipient's address family,
/// so every contract here is comparable to the recipient. Contracts on chains
/// other than the selected route's stay in: pasting another chain's contract
/// is just as unrecoverable, and only an address whose private key is known
/// can be a legitimate recipient, so no wallet address can collide with one.
///
/// A listing that can't be fetched yields whatever the selected route
/// contributes rather than an error: this feeds a best-effort guard, and a
/// provider being briefly unreachable must not block a valid send.
pub(in crate::sdk) async fn known_token_contracts(
    cross_chain_context: &CrossChainContext,
    address: &str,
    address_family: input::CrossChainAddressFamily,
    route: &CrossChainRoutePair,
) -> Vec<(String, String, String)> {
    let filter = CrossChainRouteFilter::Send {
        address_details: crate::common::models::CrossChainAddressDetails {
            address: address.to_string(),
            address_family: address_family.into(),
            // Left unset so the listing isn't narrowed to a single asset: a
            // paste of some *other* token's contract has to match too.
            contract_address: None,
            chain_id: None,
            amount: None,
        },
        delivery_method: None,
    };

    let mut listed = match cross_chain_context.list_routes(&filter).await {
        Ok(routes) => routes,
        Err(e) => {
            tracing::warn!(
                "Cross-chain: contract-address guard falling back to the selected route: {e}"
            );
            Vec::new()
        }
    };
    listed.push(route.clone());

    listed
        .into_iter()
        .filter_map(|r| r.contract_address.map(|c| (c, r.asset, r.chain)))
        .collect()
}

/// Parses the payer's refund address, when given, and checks it is an address
/// on `route`'s chain that isn't a token contract.
pub(in crate::sdk) async fn validate_refund_address(
    cross_chain_context: &CrossChainContext,
    input_parser: &SdkInputParser,
    refund_address: Option<&str>,
    route: &CrossChainRoutePair,
) -> Result<Option<String>, SdkError> {
    let Some(refund_address) = refund_address else {
        return Ok(None);
    };
    let parsed: InputType = input_parser.parse(refund_address).await?.into();
    let InputType::CrossChainAddress(refund) = parsed else {
        return Err(SdkError::InvalidInput(
            "Refund address must be a cross-chain (EVM/Solana/Tron) address".to_string(),
        ));
    };
    let refund_family: input::CrossChainAddressFamily = refund.address_family.into();
    validate_address_family_against_route(refund_family, route)?;
    let known_contracts =
        known_token_contracts(cross_chain_context, &refund.address, refund_family, route).await;
    validate_recipient_not_contract_address(&refund.address, refund_family, &known_contracts)
        .map_err(|_| {
            SdkError::InvalidInput(
                "Refund address is a token contract. Funds refunded to it cannot be \
             recovered. Use the payer's wallet address instead."
                    .to_string(),
            )
        })?;
    Ok(Some(refund.address))
}

/// Resolves the slippage bps to use for the provider leg.
///
/// Caller-supplied values must lie in `MIN_…..=MAX_…`. Otherwise falls back
/// to the config default and finally to the built-in default.
/// Config defaults are validated at SDK startup in `Config::validate`, so
/// only the request-supplied value is bound-checked here.
pub(in crate::sdk) fn resolve_slippage_bps(
    requested: Option<u32>,
    config_default: Option<u32>,
) -> Result<u32, SdkError> {
    if let Some(bps) = requested
        && !(MIN_CROSS_CHAIN_SLIPPAGE_BPS..=MAX_CROSS_CHAIN_SLIPPAGE_BPS).contains(&bps)
    {
        return Err(SdkError::InvalidInput(format!(
            "max_slippage_bps {bps} must be in \
             {MIN_CROSS_CHAIN_SLIPPAGE_BPS} to {MAX_CROSS_CHAIN_SLIPPAGE_BPS}",
        )));
    }
    Ok(requested
        .or(config_default)
        .unwrap_or(DEFAULT_CROSS_CHAIN_SLIPPAGE_BPS))
}

/// Pads a sats-denominated order for `FeesExcluded` so the recipient lands at
/// or above target despite provider slippage (`FeesIncluded` fixes the payer's
/// spend, so it passes through). Padding the source by a share scales the
/// delivery by the same share, whatever the destination asset.
pub(in crate::sdk) fn resolve_direct_overpay_amount(
    amount: u128,
    fee_policy: FeePolicy,
    overpay_bps: u32,
) -> u128 {
    if overpay_bps == 0 || !matches!(fee_policy, FeePolicy::FeesExcluded) {
        return amount;
    }
    crate::cross_chain::inflate_target_amount(amount, overpay_bps)
}

#[cfg(test)]
mod tests;
