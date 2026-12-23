use std::str::FromStr;

use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::PublicKey;
use platform_utils::time::{Duration, SystemTime};
use spark_wallet::{
    InvoiceDescription, InvoicePreimage, LightningReceivePayment, Preimage, ReceiveAmountBasis,
    ReceiveQuoteFee,
};
use tracing::debug;

use breez_sdk_common::fiat::FiatService;

use crate::{
    CrossChainConfig,
    cross_chain::{
        CrossChainContext, CrossChainFeeMode, CrossChainReceivePrepared, CrossChainRoutePair,
        DeliveryMethod, SparkAsset,
    },
    error::SdkError,
    models::{
        Bolt11InvoiceDescription, FeePolicy, ReceiveFee, ReceivePaymentMethod,
        ReceivePaymentRequest, ReceivePaymentResponse,
    },
    persist::ObjectCacheRepository,
};

use super::super::{BreezSdk, helpers::get_deposit_address};
use super::validation::{resolve_slippage_bps, validate_refund_address};

#[allow(clippy::too_many_lines)]
pub(super) async fn receive_payment(
    sdk: &BreezSdk,
    request: ReceivePaymentRequest,
) -> Result<ReceivePaymentResponse, SdkError> {
    sdk.maybe_ensure_spark_private_mode_initialized().await?;
    match request.payment_method {
        ReceivePaymentMethod::SparkAddress => Ok(ReceivePaymentResponse {
            fee: ReceiveFee::none(),
            cross_chain_info: None,
            payment_request: sdk
                .spark_wallet
                .get_spark_address()?
                .to_address_string()
                .map_err(|e| {
                    SdkError::Generic(format!("Failed to convert Spark address to string: {e}"))
                })?,
        }),
        ReceivePaymentMethod::SparkInvoice {
            amount,
            token_identifier,
            expiry_time,
            description,
            sender_public_key,
        } => {
            let sender_public_key = sender_public_key
                .map(|key| PublicKey::from_str(&key))
                .transpose()
                .map_err(|_| SdkError::InvalidInput("Invalid sender public key".to_string()))?;
            let invoice = sdk
                .spark_wallet
                .create_spark_invoice(
                    amount,
                    token_identifier.clone(),
                    expiry_time
                        .map(|time| {
                            SystemTime::UNIX_EPOCH
                                .checked_add(Duration::from_secs(time))
                                .ok_or(SdkError::Generic("Invalid expiry time".to_string()))
                        })
                        .transpose()?,
                    description,
                    sender_public_key,
                )
                .await?;
            Ok(ReceivePaymentResponse {
                fee: ReceiveFee::none(),
                cross_chain_info: None,
                payment_request: invoice,
            })
        }
        ReceivePaymentMethod::BitcoinAddress { new_address } => {
            let address = get_deposit_address(
                &sdk.spark_wallet,
                &sdk.storage,
                new_address.unwrap_or(false),
            )
            .await?;
            Ok(ReceivePaymentResponse {
                payment_request: address,
                fee: ReceiveFee::none(),
                cross_chain_info: None,
            })
        }
        ReceivePaymentMethod::Bolt11Invoice {
            description,
            amount_sats,
            expiry_secs,
            payment_hash,
            receiver_identity_public_key,
            preimage,
            fee_policy,
        } => {
            receive_bolt11_invoice(
                sdk,
                description,
                amount_sats,
                expiry_secs,
                payment_hash,
                receiver_identity_public_key,
                preimage,
                quote_basis(sdk, amount_sats, fee_policy),
            )
            .await
        }
        ReceivePaymentMethod::CrossChain {
            route,
            amount,
            destination,
            fee_mode,
            max_slippage_bps,
            target_overpay_bps,
            refund_address,
        } => receive_cross_chain(
            sdk,
            route,
            amount,
            destination,
            fee_mode,
            max_slippage_bps,
            target_overpay_bps,
            refund_address,
        )
        .await
        .map(Into::into),
    }
}

impl From<CrossChainReceivePrepared> for ReceivePaymentResponse {
    fn from(prepared: CrossChainReceivePrepared) -> Self {
        ReceivePaymentResponse {
            payment_request: prepared.payment_request,
            fee: ReceiveFee::none(),
            cross_chain_info: Some(prepared.info),
        }
    }
}

/// A cross-chain receive into this wallet, tracked as a payment.
/// `destination` picks the Spark-side asset, defaulting as
/// [`resolve_receive_destination`] describes.
#[allow(clippy::too_many_arguments)]
async fn receive_cross_chain(
    sdk: &BreezSdk,
    route: CrossChainRoutePair,
    amount: u128,
    destination: Option<SparkAsset>,
    fee_mode: Option<CrossChainFeeMode>,
    max_slippage_bps: Option<u32>,
    target_overpay_bps: Option<u32>,
    refund_address: Option<String>,
) -> Result<CrossChainReceivePrepared, SdkError> {
    let params = resolve_cross_chain_receive_params(
        &sdk.cross_chain_context,
        sdk.config.cross_chain_config.as_ref(),
        &route,
        amount,
        DeliveryMethod::Spark,
        fee_mode,
        max_slippage_bps,
        target_overpay_bps,
    )?;
    let refund_address = validate_refund_address(
        &sdk.cross_chain_context,
        &sdk.input_parser,
        refund_address.as_deref(),
        &route,
    )
    .await?;
    let destination = resolve_receive_destination(sdk, &route, destination).await?;
    let address = sdk
        .spark_wallet
        .get_spark_address()?
        .to_address_string()
        .map_err(|e| {
            SdkError::Generic(format!("Failed to convert Spark address to string: {e}"))
        })?;
    quote_cross_chain_receive(
        &sdk.cross_chain_context,
        &route,
        amount,
        &destination,
        &params,
        &address,
        refund_address.as_deref(),
    )
    .await
}

/// Settings a cross-chain receive quote is made with.
pub(in crate::sdk) struct CrossChainReceiveParams {
    delivery_method: DeliveryMethod,
    fee_mode: CrossChainFeeMode,
    slippage_bps: u32,
    overpay_bps: u32,
}

/// Checks a cross-chain receive request, and resolves its fee mode, slippage
/// and overpay against `cross_chain_config` and the built-in defaults.
#[allow(clippy::too_many_arguments)]
pub(in crate::sdk) fn resolve_cross_chain_receive_params(
    cross_chain_context: &CrossChainContext,
    cross_chain_config: Option<&CrossChainConfig>,
    route: &CrossChainRoutePair,
    amount: u128,
    delivery_method: DeliveryMethod,
    fee_mode: Option<CrossChainFeeMode>,
    max_slippage_bps: Option<u32>,
    target_overpay_bps: Option<u32>,
) -> Result<CrossChainReceiveParams, SdkError> {
    cross_chain_context.ensure_enabled()?;
    if amount == 0 {
        return Err(SdkError::InvalidInput(
            "Cross-chain receive amount must be greater than zero.".to_string(),
        ));
    }
    // `get_cross_chain_routes` filters the discovery list to USD-stable
    // sources. Re-check here so a hand-built route can't bypass the USD-par
    // assumption that `convert_receive_amount_to_provider_units` relies on.
    if !crate::cross_chain::is_usd_stable_asset(&route.asset) {
        return Err(SdkError::InvalidInput(format!(
            "Cross-chain receive source asset must be USD-stable. Got {}",
            route.asset
        )));
    }
    let slippage_bps = resolve_slippage_bps(
        max_slippage_bps,
        cross_chain_config.and_then(|c| c.default_slippage_bps),
    )?;
    let fee_mode = fee_mode.unwrap_or(CrossChainFeeMode::FeesExcluded);
    let overpay_bps = crate::cross_chain::resolve_target_overpay_bps(
        target_overpay_bps,
        cross_chain_config.and_then(|c| c.default_target_overpay_bps),
    )?;
    crate::cross_chain::ensure_route_delivers_over(route, delivery_method)?;
    Ok(CrossChainReceiveParams {
        delivery_method,
        fee_mode,
        slippage_bps,
        overpay_bps,
    })
}

/// Quotes a cross-chain receive that delivers `destination` to `recipient`.
/// `refund_address` is where the provider returns the deposit if delivery
/// fails.
pub(in crate::sdk) async fn quote_cross_chain_receive(
    cross_chain_context: &CrossChainContext,
    route: &CrossChainRoutePair,
    amount: u128,
    destination: &SparkAsset,
    params: &CrossChainReceiveParams,
    recipient: &str,
    refund_address: Option<&str>,
) -> Result<CrossChainReceivePrepared, SdkError> {
    let provider_amount = convert_receive_amount_to_provider_units(
        cross_chain_context.fiat_service().as_ref(),
        route,
        destination,
        params.fee_mode,
        amount,
    )
    .await?;
    if provider_amount == 0 {
        return Err(SdkError::InvalidInput(format!(
            "Cross-chain receive amount {amount} is too small for this route: it converts to \
             zero units of the requested destination."
        )));
    }

    let service = cross_chain_context.get(route.provider)?.clone();

    debug!(
        "Cross-chain receive: fee_mode={:?} source_amount={amount} \
         source_decimals={} provider_amount={provider_amount} overpay_bps={} \
         slippage_bps={}",
        params.fee_mode, route.decimals, params.overpay_bps, params.slippage_bps,
    );

    service
        .prepare_receive(
            route,
            recipient,
            provider_amount,
            params.slippage_bps,
            destination,
            params.fee_mode,
            params.overpay_bps,
            params.delivery_method,
            refund_address,
        )
        .await
}

/// Converts the caller-facing receive amount (in `route.decimals` base
/// units of the source asset, at USD parity for USD-stable sources) into
/// the units the provider layer expects.
///
/// - `FeesIncluded` (any destination): identity. The source-asset amount
///   IS the sender's deposit, and the receiver gets it minus fees.
/// - `FeesExcluded` + USDB destination: rescale source-asset units to USDB
///   (6dp), at par.
/// - `FeesExcluded` + BTC destination: convert source-asset units to sats
///   via the live BTC/USD rate, at USD parity.
async fn convert_receive_amount_to_provider_units(
    fiat_service: &dyn FiatService,
    route: &CrossChainRoutePair,
    destination: &SparkAsset,
    fee_mode: crate::cross_chain::CrossChainFeeMode,
    amount: u128,
) -> Result<u128, SdkError> {
    use crate::cross_chain::{convert_source_amount_to_sats, fetch_btc_usd_rate, rescale_decimals};
    let src_decimals = u32::from(route.decimals);
    match (fee_mode, destination) {
        (CrossChainFeeMode::FeesIncluded, _) => Ok(amount),
        (CrossChainFeeMode::FeesExcluded, SparkAsset::Token { .. }) => {
            rescale_decimals(amount, src_decimals, 6)
        }
        (CrossChainFeeMode::FeesExcluded, SparkAsset::Bitcoin) => {
            let btc_usd = fetch_btc_usd_rate(fiat_service).await?;
            convert_source_amount_to_sats(amount, src_decimals, btc_usd)
        }
    }
}

/// Picks a Spark-side destination asset for a cross-chain receive.
///
/// * A caller-supplied asset is honoured only if it appears in
///   `route.accepted_assets`. Otherwise `InvalidInput`.
/// * When unset, prefers the wallet's active stable-balance token if the
///   route supports it, otherwise Bitcoin. Returns `InvalidInput` if the
///   route exposes neither.
async fn resolve_receive_destination(
    sdk: &BreezSdk,
    route: &CrossChainRoutePair,
    requested: Option<SparkAsset>,
) -> Result<SparkAsset, SdkError> {
    if let Some(asset) = requested {
        return validate_receive_destination(route, asset);
    }
    if let Some(sb) = &sdk.stable_balance
        && let Some(token_identifier) = sb.get_active_token_identifier().await
    {
        let token_asset = SparkAsset::Token { token_identifier };
        if route.accepts_asset(&token_asset) {
            return Ok(token_asset);
        }
    }
    if route.accepts_asset(&SparkAsset::Bitcoin) {
        return Ok(SparkAsset::Bitcoin);
    }
    Err(SdkError::InvalidInput(
        "Route exposes no usable Spark destination (neither Bitcoin nor a supported token)."
            .to_string(),
    ))
}

/// Accepts `asset` as a receive destination only if `route` lists it in
/// `accepted_assets`.
pub(in crate::sdk) fn validate_receive_destination(
    route: &CrossChainRoutePair,
    asset: SparkAsset,
) -> Result<SparkAsset, SdkError> {
    if route.accepts_asset(&asset) {
        return Ok(asset);
    }
    Err(SdkError::InvalidInput(format!(
        "Requested destination {asset:?} is not supported by this route. \
         Pick one of route.accepted_assets."
    )))
}

#[expect(
    clippy::too_many_arguments,
    reason = "the invoice request's fields go in one by one"
)]
pub(super) async fn receive_bolt11_invoice(
    sdk: &BreezSdk,
    description: Bolt11InvoiceDescription,
    amount_sats: Option<u64>,
    expiry_secs: Option<u32>,
    payment_hash: Option<String>,
    receiver_identity_public_key: Option<String>,
    preimage: Option<String>,
    quote_basis: Option<ReceiveAmountBasis>,
) -> Result<ReceivePaymentResponse, SdkError> {
    let receive = receive_bolt11_invoice_inner(
        sdk,
        description,
        amount_sats,
        expiry_secs,
        payment_hash,
        receiver_identity_public_key,
        preimage,
        quote_basis,
    )
    .await?;
    Ok(ReceivePaymentResponse {
        payment_request: receive.invoice,
        fee: receive.quote_fee.map_or_else(ReceiveFee::none, receive_fee),
        cross_chain_info: None,
    })
}

/// The basis to quote a Bolt11 receive on, when this SDK quotes them at all.
fn quote_basis(
    sdk: &BreezSdk,
    amount_sats: Option<u64>,
    fee_policy: Option<FeePolicy>,
) -> Option<ReceiveAmountBasis> {
    sdk.quote_lightning_payments
        .then(|| receive_amount_basis(amount_sats, fee_policy))
}

/// The basis a receive quote reads the requested amount on. An amountless
/// invoice has no net to pin, so the fee always comes out of what is sent.
fn receive_amount_basis(
    amount_sats: Option<u64>,
    fee_policy: Option<FeePolicy>,
) -> ReceiveAmountBasis {
    match (amount_sats, fee_policy) {
        (None | Some(0), _) | (_, Some(FeePolicy::FeesIncluded)) => ReceiveAmountBasis::Gross,
        (Some(_), None | Some(FeePolicy::FeesExcluded)) => ReceiveAmountBasis::Net,
    }
}

fn receive_fee(fee: ReceiveQuoteFee) -> ReceiveFee {
    if fee.rate_bps == 0 {
        ReceiveFee::Fixed {
            amount: fee.flat_sats.into(),
        }
    } else {
        ReceiveFee::Rate {
            bps: fee.rate_bps,
            fixed_sats: fee.flat_sats,
        }
    }
}

/// Internal variant of [`receive_bolt11_invoice`] that keeps the
/// full SSP receive object (id + invoice + status + …). Used by
/// `lnurl_withdraw` to get the SSP id for the synchronous wait via
/// `WaitForPaymentIdentifier::LightningReceive`.
#[expect(
    clippy::too_many_arguments,
    reason = "the invoice request's fields go in one by one"
)]
pub(super) async fn receive_bolt11_invoice_inner(
    sdk: &BreezSdk,
    description: Bolt11InvoiceDescription,
    amount_sats: Option<u64>,
    expiry_secs: Option<u32>,
    payment_hash: Option<String>,
    receiver_identity_public_key: Option<String>,
    preimage: Option<String>,
    quote_basis: Option<ReceiveAmountBasis>,
) -> Result<LightningReceivePayment, SdkError> {
    let receiver_identity_public_key = receiver_identity_public_key
        .map(|key| PublicKey::from_str(&key))
        .transpose()
        .map_err(|_| SdkError::InvalidInput("Invalid receiver identity public key".to_string()))?;
    if payment_hash.is_some() && preimage.is_some() {
        return Err(SdkError::InvalidInput(
            "Set either a payment hash or a preimage, not both".to_string(),
        ));
    }
    let (invoice_preimage, include_spark_address) = if let Some(payment_hash_hex) = payment_hash {
        let hash = sha256::Hash::from_str(&payment_hash_hex)
            .map_err(|e| SdkError::InvalidInput(format!("Invalid payment hash: {e}")))?;
        // No Spark address: a payer who pays by a direct Spark transfer bypasses the hold.
        (InvoicePreimage::Hodl(hash), false)
    } else if let Some(preimage_hex) = preimage {
        let preimage = Preimage::from_hex(&preimage_hex).map_err(|_| {
            SdkError::InvalidInput("Invalid preimage: expected 32 hex-encoded bytes".to_string())
        })?;
        // No Spark address: a payer who pays by a direct Spark transfer never learns the preimage.
        (InvoicePreimage::FromCaller(preimage), false)
    } else {
        // An app preferring Spark gives up the partner fee on these invoices:
        // one carrying a Spark address is never quoted.
        (
            InvoicePreimage::FromSigner,
            sdk.config.prefer_spark_over_lightning,
        )
    };
    let invoice_description = resolve_invoice_description(description)?;
    let amount_to_keep = hodl_amount_to_keep(
        &invoice_preimage,
        amount_sats,
        receiver_identity_public_key,
        sdk.spark_wallet.get_identity_public_key(),
    );
    let receive = sdk
        .spark_wallet
        .create_lightning_invoice(
            amount_sats.unwrap_or_default(),
            Some(invoice_description),
            invoice_preimage,
            receiver_identity_public_key,
            expiry_secs,
            include_spark_address,
            quote_basis,
        )
        .await?;
    if let Some((payment_hash, amount_sats)) = amount_to_keep {
        ObjectCacheRepository::new(sdk.storage.clone())
            .save_hodl_invoice_amount(
                &payment_hash,
                amount_after_fee(amount_sats, quote_basis, receive.quote_fee),
            )
            .await?;
    }
    Ok(receive)
}

/// The payment hash and amount to check a later claim against.
/// Another wallet's invoice is left out: only the receiver claims, from its own storage.
fn hodl_amount_to_keep(
    invoice_preimage: &InvoicePreimage,
    amount_sats: Option<u64>,
    receiver: Option<PublicKey>,
    own: PublicKey,
) -> Option<(sha256::Hash, u64)> {
    let InvoicePreimage::Hodl(payment_hash) = invoice_preimage else {
        return None;
    };
    if receiver.is_some_and(|receiver| receiver != own) {
        return None;
    }
    amount_sats
        .filter(|amount| *amount > 0)
        .map(|amount| (*payment_hash, amount))
}

/// What the receiver gets of a fixed amount: less the fee when it comes out of it.
fn amount_after_fee(
    amount_sats: u64,
    basis: Option<ReceiveAmountBasis>,
    fee: Option<ReceiveQuoteFee>,
) -> u64 {
    match (basis, fee) {
        (Some(ReceiveAmountBasis::Gross), Some(fee)) => amount_sats.saturating_sub(fee.flat_sats),
        _ => amount_sats,
    }
}

fn resolve_invoice_description(
    description: Bolt11InvoiceDescription,
) -> Result<InvoiceDescription, SdkError> {
    match description {
        Bolt11InvoiceDescription::Memo { memo } => Ok(InvoiceDescription::Memo(memo)),
        Bolt11InvoiceDescription::Hash { hash } => {
            let hash = sha256::Hash::from_str(&hash).map_err(|_| {
                SdkError::InvalidInput(
                    "Invalid description hash: expected 32 hex-encoded bytes".to_string(),
                )
            })?;
            Ok(InvoiceDescription::DescriptionHash(hash.to_byte_array()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    const HASH_ERROR: &str = "Invalid description hash: expected 32 hex-encoded bytes";

    fn hash(hash: String) -> Bolt11InvoiceDescription {
        Bolt11InvoiceDescription::Hash { hash }
    }

    fn assert_invalid_hash(hex: String) {
        let result = resolve_invoice_description(hash(hex));
        assert!(matches!(result, Err(SdkError::InvalidInput(msg)) if msg == HASH_ERROR));
    }

    fn pk(fill_byte: u8) -> PublicKey {
        let mut bytes = [fill_byte; 33];
        bytes[0] = 2;
        PublicKey::from_slice(&bytes).unwrap()
    }

    #[test_all]
    fn only_a_hodl_invoice_with_an_amount_for_this_wallet_is_kept() {
        let payment_hash = sha256::Hash::hash(b"preimage");
        let hodl = InvoicePreimage::Hodl(payment_hash);
        let (own, other) = (pk(1), pk(7));
        let kept = Some((payment_hash, 1_000));

        assert_eq!(hodl_amount_to_keep(&hodl, Some(1_000), None, own), kept);
        assert_eq!(
            hodl_amount_to_keep(&hodl, Some(1_000), Some(own), own),
            kept
        );
        assert_eq!(
            hodl_amount_to_keep(&hodl, Some(1_000), Some(other), own),
            None
        );
        assert_eq!(hodl_amount_to_keep(&hodl, Some(0), None, own), None);
        assert_eq!(hodl_amount_to_keep(&hodl, None, None, own), None);
        assert_eq!(
            hodl_amount_to_keep(&InvoicePreimage::FromSigner, Some(1_000), None, own),
            None
        );
    }

    #[test_all]
    fn resolve_description_uses_memo() {
        let memo = Bolt11InvoiceDescription::Memo {
            memo: "coffee".to_string(),
        };
        let d = resolve_invoice_description(memo).unwrap();
        assert!(matches!(d, InvoiceDescription::Memo(m) if m == "coffee"));
    }

    #[test_all]
    fn resolve_description_uses_hash() {
        let d = resolve_invoice_description(hash("ab".repeat(32))).unwrap();
        assert!(matches!(d, InvoiceDescription::DescriptionHash(b) if b == [0xab; 32]));
    }

    #[test_all]
    fn resolve_description_accepts_uppercase_hash() {
        let d = resolve_invoice_description(hash("AB".repeat(32))).unwrap();
        assert!(matches!(d, InvoiceDescription::DescriptionHash(b) if b == [0xab; 32]));
    }

    #[test_all]
    fn resolve_description_rejects_short_hash() {
        assert_invalid_hash("ab".repeat(31));
    }

    #[test_all]
    fn resolve_description_rejects_long_hash() {
        assert_invalid_hash("ab".repeat(33));
    }

    #[test_all]
    fn resolve_description_rejects_odd_length_hash() {
        assert_invalid_hash(format!("{}a", "ab".repeat(32)));
    }

    #[test_all]
    fn resolve_description_rejects_non_hex_hash() {
        assert_invalid_hash("zz".repeat(32));
    }

    #[test_all]
    fn resolve_description_rejects_prefixed_hash() {
        assert_invalid_hash(format!("0x{}", "ab".repeat(32)));
    }

    #[test_all]
    fn resolve_description_rejects_hash_with_whitespace() {
        assert_invalid_hash(format!("{}\n", "ab".repeat(32)));
    }

    #[test_all]
    fn the_receiver_keeps_the_amount_unless_fees_are_included() {
        assert_eq!(
            receive_amount_basis(Some(1_000), None),
            ReceiveAmountBasis::Net
        );
        assert_eq!(
            receive_amount_basis(Some(1_000), Some(FeePolicy::FeesExcluded)),
            ReceiveAmountBasis::Net
        );
        assert_eq!(
            receive_amount_basis(Some(1_000), Some(FeePolicy::FeesIncluded)),
            ReceiveAmountBasis::Gross
        );
    }

    #[test_all]
    fn only_an_included_fee_lowers_what_the_receiver_gets() {
        let fee = Some(ReceiveQuoteFee {
            flat_sats: 20,
            rate_bps: 0,
        });
        let (net, gross) = (ReceiveAmountBasis::Net, ReceiveAmountBasis::Gross);

        assert_eq!(amount_after_fee(1_000, Some(gross), fee), 980);
        assert_eq!(amount_after_fee(1_000, Some(gross), None), 1_000);
        assert_eq!(amount_after_fee(1_000, Some(net), fee), 1_000);
        assert_eq!(amount_after_fee(1_000, None, None), 1_000);
    }

    // An amountless invoice has no net to pin.
    #[test_all]
    fn an_amountless_invoice_always_deducts_the_fee() {
        for amount in [None, Some(0)] {
            for policy in [
                None,
                Some(FeePolicy::FeesExcluded),
                Some(FeePolicy::FeesIncluded),
            ] {
                assert_eq!(
                    receive_amount_basis(amount, policy),
                    ReceiveAmountBasis::Gross
                );
            }
        }
    }

    #[test_all]
    fn a_quote_fee_is_fixed_unless_it_carries_a_rate() {
        assert_eq!(
            receive_fee(ReceiveQuoteFee {
                flat_sats: 2_000,
                rate_bps: 0
            }),
            ReceiveFee::Fixed { amount: 2_000 }
        );
        assert_eq!(
            receive_fee(ReceiveQuoteFee {
                flat_sats: 5,
                rate_bps: 200
            }),
            ReceiveFee::Rate {
                bps: 200,
                fixed_sats: 5
            }
        );
    }
}
