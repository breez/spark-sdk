use breez_sdk_common::input;

use crate::{
    ConversionEstimate, ConversionOptions, ConversionPurpose, ConversionType, CrossChainFeeMode,
    CrossChainRoutePair, FeePolicy, SendPaymentMethod,
    cross_chain::{
        SparkAsset, convert_destination_amount_to_sats_rounded_up,
        convert_sats_to_destination_amount, fetch_btc_usd_rate, inflate_target_amount,
        is_usd_stable_asset, rescale_decimals, resolve_target_overpay_bps,
    },
    error::SdkError,
    models::PrepareSendPaymentResponse,
    persist::ObjectCacheRepository,
    sdk::BreezSdk,
    token_conversion::ConversionAmount,
    utils::token::get_tokens_metadata_cached_or_query,
};

use super::super::validation::{
    known_token_contracts, resolve_direct_overpay_amount, resolve_slippage_bps,
    validate_address_family_against_route, validate_recipient_not_contract_address,
};
use super::super::{conversion, validation};

/// Dispatcher-side overrides for response fields. `None` leaves the
/// provider's value through; `Some` replaces it with a user-facing figure
/// (e.g. AMM-derived token debit in place of provider-leg sats).
#[derive(Default)]
struct PrepareResponseOverrides {
    amount_in: Option<u128>,
    asset_amount_in: Option<u128>,
    fee_amount: Option<u128>,
}

/// Source-token ticker + decimals from the wallet's balances. The ticker
/// drives the USD-stable checks, the decimals the pricing and the par-rescale.
struct SrcTokenMetadata {
    ticker: String,
    decimals: u32,
}

/// Pre-resolution validation for cross-chain sends. Shared checks
/// (`validate_amount`) plus the cross-chain-specific rule that
/// `FromBitcoin` conversions are unsupported.
fn validate_request(
    amount: u128,
    conversion_options: Option<&ConversionOptions>,
) -> Result<(), SdkError> {
    validation::validate_amount(Some(amount))?;

    if let Some(ConversionOptions {
        conversion_type: ConversionType::FromBitcoin,
        ..
    }) = conversion_options
    {
        return Err(SdkError::InvalidInput(
            "FromBitcoin conversion is not supported for cross-chain sends.".to_string(),
        ));
    }

    Ok(())
}

/// Post-resolution check: the effective source asset (the one the wallet
/// actually pays on, after the source-selection decision tree) must be in
/// the route's `accepted_assets`.
fn validate_route_supports_effective_source(
    route: &CrossChainRoutePair,
    token_identifier: Option<&String>,
    effective_conversion_options: Option<&ConversionOptions>,
) -> Result<(), SdkError> {
    let effective_source = if effective_conversion_options.is_some() {
        // Conversion runs before the provider leg → source is always sats.
        SparkAsset::Bitcoin
    } else {
        match token_identifier {
            Some(tid) => SparkAsset::Token {
                token_identifier: tid.clone(),
            },
            None => SparkAsset::Bitcoin,
        }
    };

    if !route.accepts_asset(&effective_source) {
        let supported_list = route
            .accepted_assets
            .iter()
            .map(|s| match &s.asset {
                SparkAsset::Bitcoin => "sats".to_string(),
                SparkAsset::Token {
                    token_identifier: t,
                } => t.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(SdkError::InvalidInput(match token_identifier {
            Some(tid) => format!(
                "Route does not accept source asset {tid}. Supported: {supported_list}. Provide a token_identifier matching one of the supported sources, or pick another route."
            ),
            None => format!(
                "Route does not accept sats. Provide a token_identifier matching one of: {supported_list}."
            ),
        }));
    }

    Ok(())
}

/// Runs the token-conversion estimate for the source leg and validates the
/// caller's token balance covers the conversion input.
///
/// Returns the estimated sats output (used as the provider-leg amount) and
/// the `ConversionEstimate` to attach to the prepare response.
async fn estimate_and_validate_conversion(
    sdk: &BreezSdk,
    opts: &ConversionOptions,
    purpose: &ConversionPurpose,
    token_identifier: Option<&String>,
    amount: u128,
    fee_policy: FeePolicy,
) -> Result<(u128, Option<ConversionEstimate>), SdkError> {
    let (estimated_sats, estimate) = conversion::estimate_sats_from_token_conversion(
        sdk,
        opts,
        purpose,
        token_identifier,
        amount,
        fee_policy,
    )
    .await?;

    ensure_token_balance_covers(sdk, estimate.as_ref()).await?;

    Ok((estimated_sats, estimate))
}

/// Rejects a token-funded (`ToBitcoin`) conversion whose source-token balance
/// can't cover `estimate.amount_in`. The AMM estimate is computed independently
/// of the wallet, so this is the gate that fails a stable-balance top-up fast,
/// before any provider prepare or transfer. No-op when there is no conversion
/// or it is not token-funded.
async fn ensure_token_balance_covers(
    sdk: &BreezSdk,
    estimate: Option<&ConversionEstimate>,
) -> Result<(), SdkError> {
    let Some(estimate) = estimate else {
        return Ok(());
    };
    let ConversionType::ToBitcoin {
        from_token_identifier,
    } = &estimate.options.conversion_type
    else {
        return Ok(());
    };

    ensure_token_balance(sdk, from_token_identifier, estimate.amount_in).await
}

/// Rejects a send paid in the stable token when its balance can't cover what
/// the quote debits: the provider takes its fees on top of the priced amount.
async fn ensure_quote_debit_covered(
    sdk: &BreezSdk,
    pays_stable_token: bool,
    response: &PrepareSendPaymentResponse,
) -> Result<(), SdkError> {
    if pays_stable_token
        && let (Some(token_id), SendPaymentMethod::CrossChainAddress { amount_in, .. }) =
            (&response.token_identifier, &response.payment_method)
    {
        ensure_token_balance(sdk, token_id, *amount_in).await?;
    }
    Ok(())
}

/// Rejects a send whose `token_identifier` balance can't cover `need`.
async fn ensure_token_balance(
    sdk: &BreezSdk,
    token_identifier: &str,
    need: u128,
) -> Result<(), SdkError> {
    let balances = sdk.spark_wallet.get_token_balances().await?;
    let have = balances.get(token_identifier).map_or(0u128, |b| b.balance);
    if have < need {
        tracing::warn!(
            token = %token_identifier,
            have,
            need,
            "Cross-chain: insufficient token balance (need includes conversion and bridge fees)"
        );
        return Err(SdkError::InsufficientFunds {
            token_identifier: Some(token_identifier.to_string()),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare(
    sdk: &BreezSdk,
    address: &str,
    route: &CrossChainRoutePair,
    amount: Option<u128>,
    token_identifier: Option<String>,
    conversion_options: Option<ConversionOptions>,
    fee_policy: FeePolicy,
    max_slippage_bps: Option<u32>,
    target_overpay_bps: Option<u32>,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    sdk.cross_chain_context.ensure_enabled()?;
    let amount = match amount {
        Some(amount) => amount,
        None => requested_source_amount(sdk, route, token_identifier.as_ref(), fee_policy).await?,
    };
    validate_request(amount, conversion_options.as_ref())?;

    let address_family = input::detect_address_family(address).ok_or_else(|| {
        SdkError::InvalidInput("Address is not a recognized cross-chain address".to_string())
    })?;
    validate_address_family_against_route(address_family, route)?;

    let known_contracts =
        known_token_contracts(&sdk.cross_chain_context, address, address_family, route).await;
    validate_recipient_not_contract_address(address, address_family, &known_contracts)?;

    let provider_slippage_bps = resolve_slippage_bps(
        max_slippage_bps,
        sdk.config
            .cross_chain_config
            .as_ref()
            .and_then(|c| c.default_slippage_bps),
    )?;
    let overpay_bps = resolve_target_overpay_bps(
        target_overpay_bps,
        sdk.config
            .cross_chain_config
            .as_ref()
            .and_then(|c| c.default_target_overpay_bps),
    )?;

    // Source-selection decision tree → effective conversion options.
    let source = resolve_cross_chain_source(
        sdk,
        route,
        token_identifier.as_ref(),
        conversion_options.as_ref(),
        amount,
    )
    .await?;
    let pays_stable_token = matches!(source, CrossChainSource::StableToken { .. });
    let (token_identifier, amount, effective_conversion_options) =
        source.apply(token_identifier, amount);
    validate_route_supports_effective_source(
        route,
        token_identifier.as_ref(),
        effective_conversion_options.as_ref(),
    )?;

    match (effective_conversion_options.as_ref(), fee_policy) {
        (None, _) => {
            let response = prepare_sats_denominated(
                sdk,
                address,
                route,
                amount,
                token_identifier,
                provider_slippage_bps,
                overpay_bps,
                fee_policy,
            )
            .await?;
            ensure_quote_debit_covered(sdk, pays_stable_token, &response).await?;
            Ok(response)
        }
        // Conversion options are injected with sats denominated amount given.
        (Some(opts), _) if token_identifier.is_none() => {
            prepare_sats_denominated_with_conversion(
                sdk,
                address,
                route,
                amount,
                opts,
                provider_slippage_bps,
                overpay_bps,
                fee_policy,
            )
            .await
        }
        // Conversion options are injected with token denominated amount and
        // fees included.
        (Some(opts), FeePolicy::FeesIncluded) => {
            prepare_token_denominated_fees_included(
                sdk,
                address,
                route,
                amount,
                token_identifier.as_ref(),
                opts,
                provider_slippage_bps,
            )
            .await
        }
        // Conversion options are injected with token denominated amount and
        // fees excluded.
        (Some(opts), FeePolicy::FeesExcluded) => {
            prepare_token_denominated_fees_excluded(
                sdk,
                address,
                route,
                amount,
                token_identifier.as_ref(),
                opts,
                provider_slippage_bps,
                overpay_bps,
            )
            .await
        }
    }
}

/// No-conversion path: `amount` is in the route's source-asset units. The
/// provider's `prepared` flows straight to the response.
///
/// For `FeesExcluded` with a USD-stable token source bridging to a USD-stable
/// destination, inflates `amount` by `overpay_bps` so the provider sizes the
/// quote against a slightly higher target. `response.amount` keeps the
/// user's original input; `payment_method.amount_in` reflects the actual
/// debit after the provider's own fee scaling.
#[allow(clippy::too_many_arguments)]
async fn prepare_sats_denominated(
    sdk: &BreezSdk,
    address: &str,
    route: &CrossChainRoutePair,
    amount: u128,
    token_identifier: Option<String>,
    provider_slippage_bps: u32,
    overpay_bps: u32,
    fee_policy: FeePolicy,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let provider_amount = resolve_direct_overpay_amount(amount, fee_policy, overpay_bps);
    tracing::debug!(
        provider = ?route.provider,
        chain = %route.chain,
        asset = %route.asset,
        amount,
        token_identifier = ?token_identifier,
        provider_slippage_bps,
        overpay_bps,
        provider_amount,
        "Cross-chain dispatcher: prepare_sats_denominated start"
    );

    let service = sdk.cross_chain_context.get(route.provider)?;
    let prepared = service
        .prepare_send(
            address,
            route,
            provider_amount,
            None,
            token_identifier.clone(),
            provider_slippage_bps,
            fee_policy.into(),
        )
        .await?;
    let response_token_identifier = conversion::response_token_identifier(None, token_identifier);
    Ok(build_response(
        prepared,
        amount,
        response_token_identifier,
        None,
        fee_policy,
        &PrepareResponseOverrides::default(),
    ))
}

/// Conversion + sats-denominated: `amount` is **sats** (no `token_identifier`),
/// funded by a token→sats conversion (a stable-balance top-up when the sats
/// balance can't cover the send). The provider leg is sized in sats exactly
/// like the direct path — the amount is NOT a destination/token-unit value, so
/// it is not fiat-inverted — and the AMM then produces enough sats to cover the
/// provider invoice plus the source-leg transfer fee.
#[allow(clippy::too_many_arguments)]
async fn prepare_sats_denominated_with_conversion(
    sdk: &BreezSdk,
    address: &str,
    route: &CrossChainRoutePair,
    amount: u128,
    conversion_options: &ConversionOptions,
    provider_slippage_bps: u32,
    overpay_bps: u32,
    fee_policy: FeePolicy,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let provider_amount = resolve_direct_overpay_amount(amount, fee_policy, overpay_bps);
    tracing::debug!(
        provider = ?route.provider,
        chain = %route.chain,
        asset = %route.asset,
        amount,
        provider_slippage_bps,
        overpay_bps,
        provider_amount,
        "Cross-chain dispatcher: prepare_sats_denominated_with_conversion start"
    );

    let service = sdk.cross_chain_context.get(route.provider)?;
    let prepared = service
        .prepare_send(
            address,
            route,
            provider_amount,
            None,
            None,
            provider_slippage_bps,
            fee_policy.into(),
        )
        .await?;

    // AMM must produce enough sats to cover the provider invoice AND the
    // source-leg transfer fee (Boltz LN routing; 0 for Orchestra).
    let amm_target_sats = prepared
        .amount_in
        .saturating_add(u128::from(prepared.source_transfer_fee_sats));
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: address.to_string(),
    };
    let conversion_estimate = conversion::estimate_conversion(
        sdk,
        Some(conversion_options),
        &purpose,
        None,
        ConversionAmount::MinAmountOut(amm_target_sats),
    )
    .await?;

    ensure_token_balance_covers(sdk, conversion_estimate.as_ref()).await?;

    let response_token_identifier =
        conversion::response_token_identifier(conversion_estimate.as_ref(), None);
    // Response `amount` must be the provider invoice, not the user's pre-fee
    // request: the send stage feeds `prepare_response.amount` to the conversion
    // as its `MinAmountOut` target (see `execute_pre_send_conversion`), so it
    // has to cover the invoice + source transfer fee, or the conversion yields
    // too few sats to pay it. Matches `prepare_token_denominated_fees_excluded`.
    let provider_amount_in = prepared.amount_in;
    Ok(build_response(
        prepared,
        provider_amount_in,
        response_token_identifier,
        conversion_estimate,
        fee_policy,
        &PrepareResponseOverrides::default(),
    ))
}

/// Conversion + `FeesIncluded` ("send all"): `amount` is the user's
/// source-token budget (USDB base units). The AMM `AmountIn` step converts
/// it to a sats budget that the provider treats as send-all; the recipient
/// gets the post-fee remainder.
async fn prepare_token_denominated_fees_included(
    sdk: &BreezSdk,
    address: &str,
    route: &CrossChainRoutePair,
    amount: u128,
    token_identifier: Option<&String>,
    conversion_options: &ConversionOptions,
    provider_slippage_bps: u32,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    // The conversion path always converts FROM a token; the authoritative id
    // lives on `conversion_options`. Upstream `validate_request` rejects the
    // `FromBitcoin` variant, so this match is structurally exhaustive.
    let ConversionType::ToBitcoin {
        from_token_identifier,
    } = &conversion_options.conversion_type
    else {
        return Err(SdkError::Generic(
            "Cross-chain conversion path requires ToBitcoin options".to_string(),
        ));
    };
    // Fetched up front: cheap wallet check before the provider quote.
    let src_meta = src_token_metadata(sdk, from_token_identifier).await?;

    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: address.to_string(),
    };
    let (sats, conversion_estimate) = estimate_and_validate_conversion(
        sdk,
        conversion_options,
        &purpose,
        token_identifier,
        amount,
        FeePolicy::FeesIncluded,
    )
    .await?;

    let service = sdk.cross_chain_context.get(route.provider)?;
    let prepared = service
        .prepare_send(
            address,
            route,
            sats,
            None,
            None,
            provider_slippage_bps,
            CrossChainFeeMode::FeesIncluded,
        )
        .await?;

    let overrides = compute_conversion_overrides(
        conversion_estimate.as_ref(),
        &src_meta,
        &route.asset,
        route.decimals.into(),
        prepared.estimated_out,
    )?;

    let response_token_identifier = conversion::response_token_identifier(
        conversion_estimate.as_ref(),
        token_identifier.cloned(),
    );
    Ok(build_response(
        prepared,
        sats,
        response_token_identifier,
        conversion_estimate,
        FeePolicy::FeesIncluded,
        &overrides,
    ))
}

/// Conversion + `FeesExcluded` ("fees on top"): `amount` is in source-token
/// base units, and the recipient gets its USD value in the destination asset.
///
/// Pipeline: price the padded amount in sats at the fiat rate (no AMM
/// spread), get the provider invoice that delivers those sats, then
/// reverse-estimate the AMM to find the wallet token debit.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn prepare_token_denominated_fees_excluded(
    sdk: &BreezSdk,
    address: &str,
    route: &CrossChainRoutePair,
    amount: u128,
    token_identifier: Option<&String>,
    conversion_options: &ConversionOptions,
    provider_slippage_bps: u32,
    overpay_bps: u32,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    tracing::debug!(
        provider = ?route.provider,
        chain = %route.chain,
        asset = %route.asset,
        amount,
        token_identifier = ?token_identifier,
        provider_slippage_bps,
        overpay_bps,
        "Cross-chain dispatcher: prepare_token_denominated_fees_excluded start"
    );

    // The conversion path always converts FROM a token; the authoritative id
    // lives on `conversion_options`. Upstream `validate_request` rejects the
    // `FromBitcoin` variant, so this match is structurally exhaustive.
    let ConversionType::ToBitcoin {
        from_token_identifier,
    } = &conversion_options.conversion_type
    else {
        return Err(SdkError::Generic(
            "Cross-chain conversion path requires ToBitcoin options".to_string(),
        ));
    };
    // `amount` is read in the converted token's units.
    if token_identifier != Some(from_token_identifier) {
        return Err(SdkError::InvalidInput(
            "Request token identifier must match the conversion's source token".to_string(),
        ));
    }
    let src_meta = src_token_metadata(sdk, from_token_identifier).await?;

    // Read through the cross-chain-scoped cache so this fetch shares the TTL
    // window with the providers' own rate lookups.
    let btc_usd = fetch_btc_usd_rate(sdk.cross_chain_context.fiat_service().as_ref()).await?;
    let sats_for_provider = fees_excluded_provider_sats(&src_meta, amount, overpay_bps, btc_usd)?;
    tracing::debug!(
        btc_usd,
        src_decimals = src_meta.decimals,
        sats_for_provider,
        "Cross-chain dispatcher: priced amount as sats_for_provider"
    );

    let service = sdk.cross_chain_context.get(route.provider)?;
    let prepared = service
        .prepare_send(
            address,
            route,
            sats_for_provider,
            None,
            None,
            provider_slippage_bps,
            CrossChainFeeMode::FeesExcluded,
        )
        .await?;
    tracing::debug!(
        provider_amount_in = prepared.amount_in,
        provider_asset_amount_in = prepared.asset_amount_in,
        provider_estimated_out = prepared.estimated_out,
        provider_fee_amount = prepared.fee_amount,
        "Cross-chain dispatcher: provider returned"
    );

    // AMM must produce enough sats to cover the provider invoice AND the
    // source-leg transfer fee (Boltz LN routing; 0 for Orchestra).
    let amm_target_sats = prepared
        .amount_in
        .saturating_add(u128::from(prepared.source_transfer_fee_sats));
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: address.to_string(),
    };
    let conversion_estimate = conversion::estimate_conversion(
        sdk,
        Some(conversion_options),
        &purpose,
        token_identifier,
        ConversionAmount::MinAmountOut(amm_target_sats),
    )
    .await?;
    tracing::debug!(
        amm_target_sats,
        source_transfer_fee_sats = prepared.source_transfer_fee_sats,
        amm_amount_in = ?conversion_estimate.as_ref().map(|e| e.amount_in),
        amm_amount_out = ?conversion_estimate.as_ref().map(|e| e.amount_out),
        amm_fee = ?conversion_estimate.as_ref().map(|e| e.fee),
        "Cross-chain dispatcher: AMM MinAmountOut reverse-estimate"
    );

    ensure_token_balance_covers(sdk, conversion_estimate.as_ref()).await?;

    let overrides = compute_conversion_overrides(
        conversion_estimate.as_ref(),
        &src_meta,
        &route.asset,
        route.decimals.into(),
        prepared.estimated_out,
    )?;

    // response.amount = provider invoice. LN routing lives on
    // source_transfer_fee_sats; send-side convert_token folds it in.
    let response_token_identifier = conversion::response_token_identifier(
        conversion_estimate.as_ref(),
        token_identifier.cloned(),
    );
    let provider_amount_in = prepared.amount_in;
    Ok(build_response(
        prepared,
        provider_amount_in,
        response_token_identifier,
        conversion_estimate,
        FeePolicy::FeesExcluded,
        &overrides,
    ))
}

/// The prepare amount that delivers the route's `requested_amount`, in the
/// base units of the asset paid with: at parity for a USD-stable token, and at
/// the BTC/USD rate for sats, both rounded up.
async fn requested_source_amount(
    sdk: &BreezSdk,
    route: &CrossChainRoutePair,
    token_identifier: Option<&String>,
    fee_policy: FeePolicy,
) -> Result<u128, SdkError> {
    let requested = requested_amount(route, fee_policy)?;
    let Some(token_id) = token_identifier else {
        let btc_usd = fetch_btc_usd_rate(sdk.cross_chain_context.fiat_service().as_ref()).await?;
        return convert_destination_amount_to_sats_rounded_up(
            requested,
            btc_usd,
            route.decimals.into(),
        );
    };
    // Read from the token's metadata rather than the wallet's balances, which
    // are empty until the first sync.
    let src_meta = get_tokens_metadata_cached_or_query(
        &sdk.spark_wallet,
        &ObjectCacheRepository::new(sdk.storage.clone()),
        &[token_id.as_str()],
    )
    .await?
    .into_iter()
    .next()
    .ok_or_else(|| SdkError::InvalidInput(format!("Unknown source token {token_id}")))?;
    if !is_usd_stable_asset(&src_meta.ticker) {
        return Err(SdkError::InvalidInput(format!(
            "The requested amount can't be paid in {}. Pay it in sats or a USD stable token.",
            src_meta.ticker
        )));
    }
    rescale_decimals_up(requested, route.decimals.into(), src_meta.decimals)
}

/// The route's `requested_amount`, which a send without an amount delivers
/// with its fees on top.
fn requested_amount(route: &CrossChainRoutePair, fee_policy: FeePolicy) -> Result<u128, SdkError> {
    let requested = route.requested_amount.ok_or_else(|| {
        SdkError::InvalidInput("Amount is required for cross-chain sends".to_string())
    })?;
    if fee_policy == FeePolicy::FeesIncluded {
        return Err(SdkError::InvalidInput(
            "FeesIncluded is not compatible with the amount the recipient requests. \
             Set an amount to include the fees."
                .to_string(),
        ));
    }
    Ok(requested)
}

/// Rescales a USD-stable amount between precisions, rounding up so the
/// result is never worth less than `amount`.
fn rescale_decimals_up(
    amount: u128,
    src_decimals: u32,
    dest_decimals: u32,
) -> Result<u128, SdkError> {
    let rescaled = rescale_decimals(amount, src_decimals, dest_decimals)?;
    if rescale_decimals(rescaled, dest_decimals, src_decimals)? < amount {
        return rescaled
            .checked_add(1)
            .ok_or_else(|| SdkError::Generic("Cross-chain: decimal rescale overflow".to_string()));
    }
    Ok(rescaled)
}

/// Errors if `token_id` isn't in the wallet's balances — the caller is
/// proceeding under the assumption that the source token exists.
async fn src_token_metadata(sdk: &BreezSdk, token_id: &str) -> Result<SrcTokenMetadata, SdkError> {
    let balances = sdk.spark_wallet.get_token_balances().await?;
    let tb = balances.get(token_id).ok_or_else(|| {
        SdkError::InvalidInput(format!(
            "Source token {token_id} not found in wallet balances"
        ))
    })?;
    Ok(SrcTokenMetadata {
        ticker: tb.token_metadata.ticker.clone(),
        decimals: tb.token_metadata.decimals,
    })
}

/// Sats the provider leg carries so the recipient gets the USD value of
/// `amount` (source-token base units), padded by `overpay_bps` against
/// provider slippage. Errors unless the source token is USD-stable, so one
/// unit is worth $1.
fn fees_excluded_provider_sats(
    src_meta: &SrcTokenMetadata,
    amount: u128,
    overpay_bps: u32,
    btc_usd: f64,
) -> Result<u128, SdkError> {
    if !is_usd_stable_asset(&src_meta.ticker) {
        return Err(SdkError::InvalidInput(
            "Cross-chain sends with fees excluded need a USD-stable source token. \
             Send with fees included instead."
                .to_string(),
        ));
    }
    let target = inflate_target_amount(amount, overpay_bps);
    convert_destination_amount_to_sats_rounded_up(target, btc_usd, src_meta.decimals)
}

/// Surfaces the token debit as `amount_in`. When source and destination are
/// both USD-stable, also restates it at par in destination units as
/// `asset_amount_in`, with `fee_amount = asset_amount_in - provider_estimated_out`.
/// Other pairs have no par, so those two stay the provider's. Missing estimate
/// (no AMM step) defers to provider values.
fn compute_conversion_overrides(
    estimate: Option<&ConversionEstimate>,
    src_meta: &SrcTokenMetadata,
    dest_asset: &str,
    dest_decimals: u32,
    provider_estimated_out: u128,
) -> Result<PrepareResponseOverrides, SdkError> {
    let Some(estimate) = estimate else {
        tracing::debug!("Cross-chain dispatcher: no AMM estimate; deferring to provider amounts");
        return Ok(PrepareResponseOverrides::default());
    };
    if !(is_usd_stable_asset(&src_meta.ticker) && is_usd_stable_asset(dest_asset)) {
        tracing::debug!(
            src_ticker = %src_meta.ticker,
            dest_asset,
            user_token_amount_in = estimate.amount_in,
            "Cross-chain dispatcher: pair not USD-stable, keeping provider asset amounts"
        );
        return Ok(PrepareResponseOverrides {
            amount_in: Some(estimate.amount_in),
            ..PrepareResponseOverrides::default()
        });
    }
    let asset_amount_in = rescale_decimals(estimate.amount_in, src_meta.decimals, dest_decimals)?;
    let fee_amount = asset_amount_in.saturating_sub(provider_estimated_out);
    tracing::debug!(
        src_ticker = %src_meta.ticker,
        src_decimals = src_meta.decimals,
        user_token_amount_in = estimate.amount_in,
        asset_amount_in,
        response_fee_amount = fee_amount,
        "Cross-chain dispatcher: overrides computed"
    );
    Ok(PrepareResponseOverrides {
        amount_in: Some(estimate.amount_in),
        asset_amount_in: Some(asset_amount_in),
        fee_amount: Some(fee_amount),
    })
}

fn build_response(
    prepared: crate::cross_chain::CrossChainSendPrepared,
    response_amount: u128,
    response_token_identifier: Option<String>,
    conversion_estimate: Option<ConversionEstimate>,
    fee_policy: FeePolicy,
    overrides: &PrepareResponseOverrides,
) -> PrepareSendPaymentResponse {
    let amount_in = overrides.amount_in.unwrap_or(prepared.amount_in);
    let asset_amount_in = overrides
        .asset_amount_in
        .unwrap_or(prepared.asset_amount_in);
    let fee_amount = overrides.fee_amount.unwrap_or(prepared.fee_amount);
    PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::CrossChainAddress {
            route: prepared.pair,
            recipient_address: prepared.recipient_address,
            amount_in,
            asset_amount_in,
            estimated_out: prepared.estimated_out,
            fee_amount,
            service_fee_amount: prepared.service_fee_amount,
            service_fee_asset: prepared.service_fee_asset,
            service_fee_asset_decimals: prepared.service_fee_asset_decimals,
            source_transfer_fee_sats: prepared.source_transfer_fee_sats,
            fee_mode: prepared.fee_mode,
            expires_at: prepared.expires_at,
            provider_context: prepared.provider_context,
        },
        amount: response_amount,
        token_identifier: response_token_identifier,
        conversion_estimate,
        fee_policy,
    }
}

/// Resolves the effective `conversion_options` for a cross-chain send.
///
/// Decision tree: explicit caller intent wins; then direct send if the route
/// accepts the user's `token_identifier`; then auto-inject `ToBitcoin` if the
/// token is the stable-balance active token and the route accepts sats; then
/// defer to the stable-balance sats-side auto-inject when no
/// `token_identifier` was supplied. The inner
/// `stable_balance.get_conversion_options` checks `balance_sats >= amount` to
/// decide whether a top-up is needed, and a route that takes the stable token
/// is paid in it directly instead.
async fn resolve_cross_chain_source(
    sdk: &BreezSdk,
    route: &CrossChainRoutePair,
    token_identifier: Option<&String>,
    conversion_options: Option<&ConversionOptions>,
    amount: u128,
) -> Result<CrossChainSource, SdkError> {
    let active_stable_token = match &sdk.stable_balance {
        Some(sb) => sb.get_active_token_identifier().await,
        None => None,
    };
    let stable_max_slippage_bps = sdk
        .stable_balance
        .as_ref()
        .and_then(|sb| sb.core.config.max_slippage_bps);

    match decide_cross_chain_source(
        route,
        token_identifier,
        conversion_options,
        active_stable_token.as_ref(),
        stable_max_slippage_bps,
    ) {
        CrossChainSourceDecision::UseAsIs(opts) => Ok(CrossChainSource::AsRequested(opts)),
        CrossChainSourceDecision::DeferToStableBalance => {
            let Some(stable_balance) = &sdk.stable_balance else {
                return Ok(CrossChainSource::AsRequested(None));
            };
            let top_up = stable_balance
                .get_conversion_options(None, None, amount)
                .await?;
            // Converting the stable token to sats would pay the provider
            // twice, so a route that takes the token is paid in it directly.
            if let Some(token_id) = direct_stable_token(route, top_up.as_ref())
                && let Some(token_amount) = stable_token_amount(sdk, &token_id, amount).await
            {
                tracing::info!(
                    "Cross-chain: paying {amount} sats worth in {token_id} directly instead of converting it"
                );
                return Ok(CrossChainSource::StableToken {
                    token_identifier: token_id,
                    amount: token_amount,
                });
            }
            Ok(CrossChainSource::AsRequested(top_up))
        }
    }
}

/// Where a cross-chain send's source funds come from.
#[derive(Debug, PartialEq)]
enum CrossChainSource {
    /// The request's own source, converted first when options are set.
    AsRequested(Option<ConversionOptions>),
    /// The stable-balance token, spent directly in place of a sats top-up.
    StableToken {
        token_identifier: String,
        amount: u128,
    },
}

impl CrossChainSource {
    /// The send's token, amount and conversion options with this source in
    /// place of the request's.
    fn apply(
        self,
        token_identifier: Option<String>,
        amount: u128,
    ) -> (Option<String>, u128, Option<ConversionOptions>) {
        match self {
            Self::AsRequested(options) => (token_identifier, amount, options),
            Self::StableToken {
                token_identifier,
                amount,
            } => (Some(token_identifier), amount, None),
        }
    }
}

/// The stable token a stable-balance top-up would convert from, when the
/// route accepts that token as its source.
fn direct_stable_token(
    route: &CrossChainRoutePair,
    top_up: Option<&ConversionOptions>,
) -> Option<String> {
    let ConversionType::ToBitcoin {
        from_token_identifier,
    } = &top_up?.conversion_type
    else {
        return None;
    };
    let accepted = route.accepted_assets.iter().any(|accepted| {
        matches!(
            &accepted.asset,
            SparkAsset::Token { token_identifier } if token_identifier == from_token_identifier
        )
    });
    accepted.then(|| from_token_identifier.clone())
}

/// `sats` priced in the stable token at the BTC/USD rate, when the token is
/// USD-pegged and its balance covers it. `None` keeps the sats top-up.
async fn stable_token_amount(sdk: &BreezSdk, token_id: &str, sats: u128) -> Option<u128> {
    let balances = sdk.spark_wallet.get_token_balances().await.ok()?;
    let balance = balances.get(token_id)?;
    if !is_usd_stable_asset(&balance.token_metadata.ticker) {
        return None;
    }
    let btc_usd = fetch_btc_usd_rate(sdk.cross_chain_context.fiat_service().as_ref())
        .await
        .inspect_err(|e| tracing::warn!("Cross-chain: keeping the sats top-up: {e}"))
        .ok()?;
    let amount =
        convert_sats_to_destination_amount(sats, btc_usd, balance.token_metadata.decimals).ok()?;
    (amount > 0 && amount <= balance.balance).then_some(amount)
}

#[derive(Debug, PartialEq)]
enum CrossChainSourceDecision {
    UseAsIs(Option<ConversionOptions>),
    DeferToStableBalance,
}

/// Decides the source-side conversion options for a cross-chain send.
///
/// Separated from [`resolve_cross_chain_source`] so the decision tree can be
/// unit-tested without an `SdkContext`. The wrapper feeds in the
/// stable-balance state and acts on the [`DeferToStableBalance`] outcome.
///
/// Inputs:
/// - `active_stable_token` — `Some(id)` when stable-balance is configured AND
///   has an active token; `None` otherwise.
/// - `stable_max_slippage_bps` — slippage from `StableBalanceConfig` to put on
///   the auto-injected `ToBitcoin` options when stable-balance fires.
///
/// [`DeferToStableBalance`]: CrossChainSourceDecision::DeferToStableBalance
fn decide_cross_chain_source(
    route: &CrossChainRoutePair,
    token_identifier: Option<&String>,
    conversion_options: Option<&ConversionOptions>,
    active_stable_token: Option<&String>,
    stable_max_slippage_bps: Option<u32>,
) -> CrossChainSourceDecision {
    // 1) Explicit caller intent wins.
    if let Some(opts) = conversion_options {
        return CrossChainSourceDecision::UseAsIs(Some(opts.clone()));
    }

    match token_identifier {
        // 2) Caller specified a token.
        Some(token_id) => {
            let route_accepts_token = route.accepted_assets.iter().any(
                |s| matches!(&s.asset, SparkAsset::Token { token_identifier: t } if t == token_id),
            );
            if route_accepts_token {
                // Direct token send — no conversion needed.
                return CrossChainSourceDecision::UseAsIs(None);
            }

            let route_accepts_bitcoin = route.accepts_asset(&SparkAsset::Bitcoin);
            if !route_accepts_bitcoin {
                // Neither direct nor auto-inject; caller must handle.
                return CrossChainSourceDecision::UseAsIs(None);
            }

            // Auto-inject ToBitcoin if and only if `token_id` is the
            // stable-balance active token.
            if active_stable_token == Some(token_id) {
                return CrossChainSourceDecision::UseAsIs(Some(ConversionOptions {
                    conversion_type: ConversionType::ToBitcoin {
                        from_token_identifier: token_id.clone(),
                    },
                    max_slippage_bps: stable_max_slippage_bps,
                    completion_timeout_secs: None,
                }));
            }
            CrossChainSourceDecision::UseAsIs(None)
        }
        // 3) No token specified.
        None => {
            if route.accepts_asset(&SparkAsset::Bitcoin) {
                // Defer to stable_balance auto-inject: fires when the sats
                // balance is insufficient to cover `amount`.
                CrossChainSourceDecision::DeferToStableBalance
            } else {
                // Route only accepts tokens but user didn't specify one.
                // FromBitcoin + CrossChain is out of scope; nothing to
                // auto-inject. Leave as None; post-validation will error.
                CrossChainSourceDecision::UseAsIs(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CrossChainProvider, cross_chain::DeliveryMethod, error::SdkError};
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    // ---- validate_request ----

    #[test_all]
    fn validate_request_rejects_zero_amount() {
        let err = validate_request(0, None).unwrap_err();
        assert!(matches!(err, SdkError::InvalidInput(_)));
    }

    #[test_all]
    fn validate_request_rejects_from_bitcoin_conversion() {
        let opts = ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            max_slippage_bps: None,
            completion_timeout_secs: None,
        };
        let err = validate_request(1000, Some(&opts)).unwrap_err();
        let SdkError::InvalidInput(msg) = err else {
            panic!("expected InvalidInput, got {err:?}");
        };
        assert!(msg.contains("FromBitcoin"));
    }

    #[test_all]
    fn validate_request_allows_to_bitcoin_conversion() {
        let opts = ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "USDB".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        };
        assert!(validate_request(1000, Some(&opts)).is_ok());
    }

    #[test_all]
    fn validate_request_allows_no_conversion() {
        assert!(validate_request(1000, None).is_ok());
    }

    // ---- decide_cross_chain_source ----

    fn route_with_sources(sources: Vec<SparkAsset>) -> CrossChainRoutePair {
        CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            contract_address: None,
            decimals: 6,
            exact_out_eligible: false,
            accepted_assets: sources
                .into_iter()
                .map(|asset| crate::cross_chain::CrossChainAcceptedAsset {
                    asset,
                    limits: None,
                })
                .collect(),
            delivery_methods: vec![DeliveryMethod::Spark],
            requested_amount: None,
        }
    }

    fn to_bitcoin(token: &str) -> ConversionOptions {
        ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: token.to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        }
    }

    /// A top-up from a token the route takes is paid in that token instead.
    #[test_all]
    fn a_stable_top_up_pays_in_the_token_when_the_route_takes_it() {
        let route = route_with_sources(vec![
            SparkAsset::Bitcoin,
            SparkAsset::Token {
                token_identifier: "usdb".to_string(),
            },
        ]);

        assert_eq!(
            direct_stable_token(&route, Some(&to_bitcoin("usdb"))),
            Some("usdb".to_string())
        );
    }

    /// A route that takes only sats keeps the conversion step.
    #[test_all]
    fn a_stable_top_up_converts_when_the_route_takes_only_sats() {
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);

        assert_eq!(direct_stable_token(&route, Some(&to_bitcoin("usdb"))), None);
        assert_eq!(direct_stable_token(&route, None), None);
    }

    #[test_all]
    fn source_resolution_explicit_options_win() {
        let opts = ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            max_slippage_bps: None,
            completion_timeout_secs: None,
        };
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        let result = decide_cross_chain_source(&route, None, Some(&opts), None, None);
        assert!(matches!(result, CrossChainSourceDecision::UseAsIs(Some(_))));
    }

    #[test_all]
    fn source_resolution_token_directly_supported() {
        let token = "USDB".to_string();
        let route = route_with_sources(vec![SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        }]);
        let result = decide_cross_chain_source(&route, Some(&token), None, None, None);
        assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
    }

    #[test_all]
    fn source_resolution_auto_inject_to_bitcoin_for_active_stable_token() {
        let token = "USDB".to_string();
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        let result = decide_cross_chain_source(&route, Some(&token), None, Some(&token), Some(150));
        match result {
            CrossChainSourceDecision::UseAsIs(Some(opts)) => {
                assert!(matches!(
                    opts.conversion_type,
                    ConversionType::ToBitcoin { ref from_token_identifier } if from_token_identifier == "USDB"
                ));
                assert_eq!(opts.max_slippage_bps, Some(150));
            }
            other => panic!("expected ToBitcoin auto-inject, got {other:?}"),
        }
    }

    #[test_all]
    fn source_resolution_token_not_supported_no_stable() {
        let token = "USDC".to_string();
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        // Active stable is a different token → don't auto-inject.
        let other = "USDB".to_string();
        let result = decide_cross_chain_source(&route, Some(&token), None, Some(&other), None);
        assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
    }

    #[test_all]
    fn source_resolution_no_token_route_accepts_bitcoin_defers_to_stable() {
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        let result = decide_cross_chain_source(&route, None, None, None, None);
        assert_eq!(result, CrossChainSourceDecision::DeferToStableBalance);
    }

    #[test_all]
    fn source_resolution_no_token_route_token_only() {
        let route = route_with_sources(vec![SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        }]);
        let result = decide_cross_chain_source(&route, None, None, None, None);
        assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
    }

    #[test_all]
    fn source_resolution_explicit_options_override_token_and_stable() {
        // Even when token is supported AND it's the active stable token, an
        // explicit conversion_options from the caller wins.
        let token = "USDB".to_string();
        let explicit = ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "USDC".to_string(),
            },
            max_slippage_bps: Some(75),
            completion_timeout_secs: None,
        };
        let route = route_with_sources(vec![
            SparkAsset::Token {
                token_identifier: "USDB".to_string(),
            },
            SparkAsset::Bitcoin,
        ]);
        let result =
            decide_cross_chain_source(&route, Some(&token), Some(&explicit), Some(&token), None);
        match result {
            CrossChainSourceDecision::UseAsIs(Some(opts)) => {
                // Got the caller's options verbatim, not the auto-injected
                // ToBitcoin-from-USDB.
                assert!(matches!(
                    opts.conversion_type,
                    ConversionType::ToBitcoin { ref from_token_identifier } if from_token_identifier == "USDC"
                ));
                assert_eq!(opts.max_slippage_bps, Some(75));
            }
            other => panic!("explicit options should win; got {other:?}"),
        }
    }

    #[test_all]
    fn source_resolution_token_directly_supported_wins_over_stable_auto_inject() {
        // When the token is in the route's accepted_assets AND it's the
        // active stable token, prefer the direct token path over auto-injecting
        // ToBitcoin.
        let token = "USDB".to_string();
        let route = route_with_sources(vec![
            SparkAsset::Token {
                token_identifier: "USDB".to_string(),
            },
            SparkAsset::Bitcoin,
        ]);
        let result = decide_cross_chain_source(&route, Some(&token), None, Some(&token), Some(150));
        assert_eq!(
            result,
            CrossChainSourceDecision::UseAsIs(None),
            "direct token send should be preferred when supported"
        );
    }

    #[test_all]
    fn source_resolution_stable_token_but_route_token_only() {
        // Token is the active stable, but route only accepts tokens (a
        // different one). Can't auto-inject ToBitcoin because the route
        // doesn't accept sats. Falls through to UseAsIs(None) and the
        // post-validation will surface the route-mismatch error.
        let token = "USDB".to_string();
        let route = route_with_sources(vec![SparkAsset::Token {
            token_identifier: "USDC".to_string(),
        }]);
        let result = decide_cross_chain_source(&route, Some(&token), None, Some(&token), Some(150));
        assert_eq!(result, CrossChainSourceDecision::UseAsIs(None));
    }

    // ---- validate_route_supports_effective_source ----

    #[test_all]
    fn validate_effective_source_no_token_no_conversion_route_accepts_bitcoin() {
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        assert!(validate_route_supports_effective_source(&route, None, None).is_ok());
    }

    #[test_all]
    fn validate_effective_source_no_token_no_conversion_route_token_only_errors() {
        let route = route_with_sources(vec![SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        }]);
        let err = validate_route_supports_effective_source(&route, None, None).unwrap_err();
        let SdkError::InvalidInput(msg) = err else {
            panic!("expected InvalidInput, got {err:?}");
        };
        assert!(
            msg.contains("sats") && msg.contains("USDB"),
            "error should mention 'sats' and list supported token (got: {msg})"
        );
    }

    #[test_all]
    fn validate_effective_source_token_supported_directly() {
        let token = "USDB".to_string();
        let route = route_with_sources(vec![SparkAsset::Token {
            token_identifier: "USDB".to_string(),
        }]);
        assert!(validate_route_supports_effective_source(&route, Some(&token), None).is_ok());
    }

    #[test_all]
    fn validate_effective_source_token_unsupported_errors() {
        let token = "USDC".to_string();
        let route = route_with_sources(vec![
            SparkAsset::Token {
                token_identifier: "USDB".to_string(),
            },
            SparkAsset::Bitcoin,
        ]);
        let err = validate_route_supports_effective_source(&route, Some(&token), None).unwrap_err();
        let SdkError::InvalidInput(msg) = err else {
            panic!("expected InvalidInput, got {err:?}");
        };
        assert!(
            msg.contains("USDC") && msg.contains("USDB") && msg.contains("sats"),
            "error should mention unsupported token + supported list (got: {msg})"
        );
    }

    #[test_all]
    fn validate_effective_source_conversion_present_route_must_accept_sats() {
        // With conversion active, the effective source is sats regardless
        // of the user's token_identifier — so the route must accept sats.
        let token = "USDB".to_string();
        let opts = ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "USDB".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        };
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        assert!(
            validate_route_supports_effective_source(&route, Some(&token), Some(&opts)).is_ok(),
            "conversion → sats should pass when route accepts sats"
        );
    }

    #[test_all]
    fn validate_effective_source_conversion_present_but_route_token_only_errors() {
        // Conversion makes effective source sats, but route only accepts tokens —
        // the user can't get there even with a conversion.
        let token = "USDB".to_string();
        let opts = ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "USDB".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        };
        let route = route_with_sources(vec![SparkAsset::Token {
            token_identifier: "USDC".to_string(),
        }]);
        let err = validate_route_supports_effective_source(&route, Some(&token), Some(&opts))
            .unwrap_err();
        assert!(matches!(err, SdkError::InvalidInput(_)));
    }

    // ---- requested_amount ----

    #[test_all]
    fn requested_amount_is_delivered_with_fees_on_top() {
        let route = CrossChainRoutePair {
            requested_amount: Some(5_500_000),
            ..route_with_sources(vec![SparkAsset::Bitcoin])
        };
        assert_eq!(
            requested_amount(&route, FeePolicy::FeesExcluded).unwrap(),
            5_500_000
        );
        assert!(matches!(
            requested_amount(&route, FeePolicy::FeesIncluded),
            Err(SdkError::InvalidInput(_))
        ));
    }

    #[test_all]
    fn route_without_a_request_needs_an_amount() {
        let route = route_with_sources(vec![SparkAsset::Bitcoin]);
        let err = requested_amount(&route, FeePolicy::FeesExcluded).unwrap_err();
        assert!(matches!(err, SdkError::InvalidInput(msg) if msg.contains("Amount is required")));
    }

    #[test_all]
    fn rescale_up_never_loses_value() {
        assert_eq!(rescale_decimals_up(5_500_000, 6, 6).unwrap(), 5_500_000);
        assert_eq!(
            rescale_decimals_up(5_500_000, 6, 18).unwrap(),
            5_500_000_000_000_000_000
        );
        assert_eq!(
            rescale_decimals_up(5_500_000_000_000_000_000, 18, 6).unwrap(),
            5_500_000
        );
        assert_eq!(
            rescale_decimals_up(5_500_000_000_000_000_001, 18, 6).unwrap(),
            5_500_001
        );
    }

    // ---- compute_conversion_overrides ----

    fn estimate_with_amount_in(amount_in: u128, amount_out: u128) -> ConversionEstimate {
        ConversionEstimate {
            options: ConversionOptions {
                conversion_type: ConversionType::ToBitcoin {
                    from_token_identifier: "tok".to_string(),
                },
                max_slippage_bps: None,
                completion_timeout_secs: None,
            },
            amount_in,
            amount_out,
            fee: 0,
            amount_adjustment: None,
        }
    }

    #[test_all]
    fn compute_overrides_returns_default_when_estimate_is_none() {
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides = compute_conversion_overrides(None, &src_meta, "USDC", 6, 1_000_000)
            .expect("pure helper");
        assert!(overrides.amount_in.is_none());
        assert!(overrides.asset_amount_in.is_none());
        assert!(overrides.fee_amount.is_none());
    }

    #[test_all]
    fn compute_overrides_stable_pair_populates_all_three_fields() {
        let est = estimate_with_amount_in(1_020_434, 1_002_502);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 1_000_000).unwrap();
        assert_eq!(overrides.amount_in, Some(1_020_434));
        // src/dest both 6 decimals → rescale is identity.
        assert_eq!(overrides.asset_amount_in, Some(1_020_434));
        // fee = asset_amount_in - provider_estimated_out
        assert_eq!(overrides.fee_amount, Some(20_434));
    }

    #[test_all]
    fn compute_overrides_rescales_decimals_when_source_dest_differ() {
        // Hypothetical USDB at 8 decimals → USDC at 6 decimals.
        let est = estimate_with_amount_in(102_043_400, 0);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 8,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 1_000_000).unwrap();
        // 102_043_400 / 10^2 = 1_020_434
        assert_eq!(overrides.asset_amount_in, Some(1_020_434));
        assert_eq!(overrides.fee_amount, Some(20_434));
    }

    #[test_all]
    fn compute_overrides_saturating_sub_clamps_when_delivery_over_input() {
        // Edge: AMM happens to over-deliver vs provider's estimated_out.
        let est = estimate_with_amount_in(1_000_000, 0);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 2_000_000).unwrap();
        assert_eq!(
            overrides.fee_amount,
            Some(0),
            "saturating_sub must clamp at 0 instead of underflowing"
        );
    }

    #[test_all]
    fn compute_overrides_non_stable_source_keeps_only_token_debit() {
        let est = estimate_with_amount_in(1_020_434, 1_002_502);
        let src_meta = SrcTokenMetadata {
            ticker: "ACME".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, 1_000_000).unwrap();
        assert_eq!(overrides.amount_in, Some(1_020_434));
        assert!(overrides.asset_amount_in.is_none());
        assert!(overrides.fee_amount.is_none());
    }

    #[test_all]
    fn compute_overrides_native_destination_keeps_only_token_debit() {
        // USDB has no par with ETH: restating 1.02 USDB as 18dp ETH units
        // would claim 1.02 ETH.
        let est = estimate_with_amount_in(1_020_434, 1_002_502);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "ETH", 18, 400_000_000_000_000)
                .unwrap();
        assert_eq!(overrides.amount_in, Some(1_020_434));
        assert!(overrides.asset_amount_in.is_none());
        assert!(overrides.fee_amount.is_none());
    }

    // ---- fees_excluded_provider_sats ----

    fn usdb_meta(decimals: u32) -> SrcTokenMetadata {
        SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals,
        }
    }

    #[test_all]
    fn provider_sats_read_amount_in_source_decimals() {
        // $1,000 of 6dp USDB, padded 15 bps, at $100,000/BTC: $1,001.50.
        let sats =
            fees_excluded_provider_sats(&usdb_meta(6), 1_000_000_000, 15, 100_000.0).unwrap();
        assert_eq!(sats, 1_001_500);
    }

    #[test_all]
    fn provider_sats_follow_a_higher_decimal_source() {
        // $10 of an 8dp USD token, padded 15 bps: $10.015.
        let sats =
            fees_excluded_provider_sats(&usdb_meta(8), 1_000_000_000, 15, 100_000.0).unwrap();
        assert_eq!(sats, 10_015);
    }

    #[test_all]
    fn provider_sats_without_overpay_price_the_amount_itself() {
        let sats = fees_excluded_provider_sats(&usdb_meta(6), 1_000_000, 0, 100_000.0).unwrap();
        assert_eq!(sats, 1000);
    }

    #[test_all]
    fn provider_sats_reject_non_stable_source() {
        let src_meta = SrcTokenMetadata {
            ticker: "ACME".to_string(),
            decimals: 6,
        };
        let err = fees_excluded_provider_sats(&src_meta, 1_000_000, 15, 100_000.0).unwrap_err();
        assert!(matches!(err, SdkError::InvalidInput(_)), "{err:?}");
    }

    // ---- build_response: ToBitcoin convention ----

    fn mk_prepared(
        amount_in: u128,
        source_transfer_fee_sats: u64,
    ) -> crate::cross_chain::CrossChainSendPrepared {
        crate::cross_chain::CrossChainSendPrepared {
            amount_in,
            asset_amount_in: amount_in,
            estimated_out: amount_in.saturating_sub(30),
            fee_amount: 30,
            service_fee_amount: 20,
            service_fee_asset: None,
            service_fee_asset_decimals: None,
            source_transfer_fee_sats,
            fee_mode: CrossChainFeeMode::FeesExcluded,
            expires_at: "2099-01-01T00:00:00Z".to_string(),
            pair: CrossChainRoutePair {
                provider: crate::cross_chain::CrossChainProvider::Orchestra,
                chain: "base".to_string(),
                chain_id: Some("8453".to_string()),
                asset: "USDC".to_string(),
                contract_address: None,
                decimals: 6,
                exact_out_eligible: false,
                accepted_assets: vec![],
                delivery_methods: vec![],
                requested_amount: None,
            },
            recipient_address: "0xabc".to_string(),
            token_identifier: None,
            provider_context: crate::cross_chain::CrossChainProviderContext::Orchestra {
                quote_id: "q1".to_string(),
                deposit_address: "sp1...".to_string(),
                deposit_amount: amount_in,
            },
            quote_read_token: None,
        }
    }

    #[test_all]
    fn response_token_identifier_clears_on_to_bitcoin_for_cross_chain() {
        // ToBitcoin: cleared (outbound leg is sats). No conversion: passthrough.
        let est = estimate_with_amount_in(1_015_000, 1_050);
        let cleared = conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
        assert!(cleared.is_none());

        let preserved = conversion::response_token_identifier(None, Some("USDB".to_string()));
        assert_eq!(preserved, Some("USDB".to_string()));
    }

    /// Helper for `build_response` assertions: extracts the relevant fields
    /// off the `CrossChainAddress` variant. Panics if the variant doesn't
    /// match.
    fn extract_cross_chain(method: &SendPaymentMethod) -> (u128, u128, u128, u64) {
        let SendPaymentMethod::CrossChainAddress {
            amount_in,
            asset_amount_in,
            fee_amount,
            source_transfer_fee_sats,
            ..
        } = method
        else {
            panic!("expected CrossChainAddress");
        };
        (
            *amount_in,
            *asset_amount_in,
            *fee_amount,
            *source_transfer_fee_sats,
        )
    }

    #[test_all]
    fn build_response_feesexcluded_orchestra_shape_applies_token_debit_override() {
        // Orchestra shape: source_transfer_fee_sats = 0.
        let prepared = mk_prepared(1_050, 0);
        let est = estimate_with_amount_in(1_020_000, 1_050);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, prepared.estimated_out)
                .expect("pure helper");
        let response_token_identifier =
            conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
        let resp = build_response(
            prepared,
            1_050,
            response_token_identifier,
            Some(est),
            FeePolicy::FeesExcluded,
            &overrides,
        );
        assert_eq!(resp.amount, 1_050, "response.amount = provider invoice");
        assert!(resp.token_identifier.is_none(), "ToBitcoin clears it");
        let (amount_in, asset_amount_in, fee_amount, sttf) =
            extract_cross_chain(&resp.payment_method);
        assert_eq!(amount_in, 1_020_000, "amount_in = USDB debit");
        assert_eq!(
            asset_amount_in, 1_020_000,
            "USDB in USDC base units (parity)"
        );
        // fee = USDB_in_USDC_units - provider_estimated_out = 1_020_000 - (1_050 - 30)
        assert_eq!(fee_amount, 1_020_000 - 1_020);
        assert_eq!(sttf, 0);
    }

    #[test_all]
    fn build_response_feesexcluded_boltz_shape_applies_token_debit_override_and_carries_ln_fee() {
        // Boltz shape: non-zero source_transfer_fee_sats for LN routing.
        let prepared = mk_prepared(1_050, 25);
        let est = estimate_with_amount_in(1_020_000, 1_075);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, prepared.estimated_out)
                .expect("pure helper");
        let response_token_identifier =
            conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
        let resp = build_response(
            prepared,
            1_050,
            response_token_identifier,
            Some(est),
            FeePolicy::FeesExcluded,
            &overrides,
        );
        assert_eq!(resp.amount, 1_050, "response.amount = invoice only");
        assert!(resp.token_identifier.is_none());
        let (amount_in, asset_amount_in, fee_amount, sttf) =
            extract_cross_chain(&resp.payment_method);
        assert_eq!(amount_in, 1_020_000, "amount_in = USDB debit (override)");
        assert_eq!(asset_amount_in, 1_020_000);
        assert_eq!(fee_amount, 1_020_000 - 1_020);
        assert_eq!(
            sttf, 25,
            "LN routing fee carried separately for send-side MinAmountOut expansion"
        );
    }

    #[test_all]
    fn build_response_feesincluded_conversion_applies_token_debit_override_symmetrically() {
        // FeesIncluded conversion: response.amount is the user's gross sats
        // budget; payment_method still carries the USDB debit override.
        let prepared = mk_prepared(1_050, 25);
        let est = estimate_with_amount_in(1_020_000, 1_075);
        let src_meta = SrcTokenMetadata {
            ticker: "USDB".to_string(),
            decimals: 6,
        };
        let overrides =
            compute_conversion_overrides(Some(&est), &src_meta, "USDC", 6, prepared.estimated_out)
                .expect("pure helper");
        let response_token_identifier =
            conversion::response_token_identifier(Some(&est), Some("USDB".to_string()));
        let resp = build_response(
            prepared,
            1_075,
            response_token_identifier,
            Some(est),
            FeePolicy::FeesIncluded,
            &overrides,
        );
        assert_eq!(
            resp.amount, 1_075,
            "FeesIncluded response.amount = user's gross sats budget"
        );
        assert!(resp.token_identifier.is_none());
        let (amount_in, asset_amount_in, fee_amount, sttf) =
            extract_cross_chain(&resp.payment_method);
        assert_eq!(amount_in, 1_020_000, "amount_in = USDB debit (override)");
        assert_eq!(asset_amount_in, 1_020_000);
        assert_eq!(fee_amount, 1_020_000 - 1_020);
        assert_eq!(sttf, 25);
    }
}
