use crate::{
    BitcoinAddressDetails, ConversionOptions, ConversionPurpose, ConversionType, FeePolicy,
    SendOnchainFeeQuote, SendOnchainSpeedFeeQuote, SendPaymentMethod,
    error::SdkError,
    models::{PrepareSendPaymentRequest, PrepareSendPaymentResponse},
    sdk::BreezSdk,
    sdk::payments::{conversion, validation},
    token_conversion::ConversionAmount,
    utils::{
        bitcoin_dust::get_dust_limit_sats,
        fees::{conversion_min_amount_out, ensure_sats_cover_fee},
    },
};

// A wallet with nothing to price against cannot be quoted by the provider, which
// is the state a stable-balance wallet is in until its token conversion runs.
// These constants estimate the fee locally for that case.

/// How far the provider's per-speed rates sit above a high-priority rate,
/// indexed slow, medium, fast. Measured between 1 and 5 sat/vB, where the
/// network's block targets converge. Under congestion the provider may price
/// the speeds off targets further apart than this.
const ESTIMATE_SPEED_PREMIUM_SAT_PER_VBYTE: [u64; 3] = [1, 2, 3];
/// Headroom on top, for the rate moving while the conversion runs.
const ESTIMATE_DRIFT_HEADROOM_SAT_PER_VBYTE: u64 = 1;
/// The size the provider prices every withdrawal at, whatever the input count:
/// the wallet's funds are spent on the Spark side, not as on-chain inputs.
/// Documented at docs.spark.money/wallets/estimate-fees.
const ESTIMATE_VSIZE_VBYTES: u64 = 250;
/// The provider's flat service fee, the same for every speed and amount.
const ESTIMATE_USER_FEE_SAT: u64 = 750;

/// Validates a Bitcoin address request and returns the validated amount.
fn validate_request(request: &PrepareSendPaymentRequest) -> Result<u128, SdkError> {
    validation::validate_amount(request.amount)?;
    validation::validate_fee_policy_for_conversion(
        request.fee_policy,
        request.conversion_options.as_ref(),
    )?;

    // Token identifier cannot be provided for Bitcoin addresses unless ToBitcoin conversion
    // is present (send-all-with-conversion from stable balance).
    if request.token_identifier.is_some()
        && !matches!(
            &request.conversion_options,
            Some(ConversionOptions {
                conversion_type: ConversionType::ToBitcoin { .. },
                ..
            })
        )
    {
        return Err(SdkError::InvalidInput(
            "Token identifier can't be provided for this payment request: non-spark address"
                .to_string(),
        ));
    }

    // Amount is required for Bitcoin addresses
    let amount = request
        .amount
        .ok_or_else(|| SdkError::InvalidInput("Amount is required".to_string()))?;

    // Validate conversion from Bitcoin is not supported for Bitcoin addresses
    if matches!(
        &request.conversion_options,
        Some(ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            ..
        })
    ) {
        return Err(SdkError::InvalidInput(
            "Conversion must be to Bitcoin for Bitcoin addresses".to_string(),
        ));
    }

    Ok(amount)
}

pub(super) async fn prepare(
    sdk: &BreezSdk,
    request: &PrepareSendPaymentRequest,
    withdrawal_address: &BitcoinAddressDetails,
    fee_policy: FeePolicy,
    token_identifier: Option<String>,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let amount = validate_request(request)?;

    if let Some(opts) = request.conversion_options.as_ref()
        && conversion::is_token_denominated(Some(amount), Some(opts), token_identifier.as_ref())
    {
        return prepare_token_denominated(
            sdk,
            opts,
            amount,
            withdrawal_address,
            token_identifier.as_ref(),
            fee_policy,
        )
        .await;
    }

    prepare_sats_denominated(
        sdk,
        amount,
        request,
        withdrawal_address,
        token_identifier,
        fee_policy,
    )
    .await
}

/// Sats-denominated Bitcoin-address prepare: `request.amount` is in sats. Validates
/// against the address dust limit (before fetching a fee quote, then again on the
/// post-fee output for `FeesIncluded`), fetches the coop-exit fee quote, and
/// attaches a `MinAmountOut` conversion estimate for display when conversion options
/// are set.
async fn prepare_sats_denominated(
    sdk: &BreezSdk,
    amount: u128,
    request: &PrepareSendPaymentRequest,
    withdrawal_address: &BitcoinAddressDetails,
    token_identifier: Option<String>,
    fee_policy: FeePolicy,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    // Validate the amount meets the dust limit before making any network calls.
    // For FeesIncluded the output will be smaller after fees, but if the total
    // amount is already below dust there's no point fetching a fee quote.
    let dust_limit_sats = get_dust_limit_sats(&withdrawal_address.address)?;
    let amount_u64: u64 = amount.try_into()?;
    if amount_u64 < dust_limit_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount is below the minimum of {dust_limit_sats} sats required for this address"
        )));
    }

    // A wallet short of the amount funds the send by converting tokens, and the
    // SSP will not price an exit before that conversion has produced the sats,
    // so bound the fee locally and quote at send instead.
    let stable_balance_active = match &sdk.stable_balance {
        Some(sb) => sb.get_active_label().await.is_some(),
        None => false,
    };
    let balance_sats = sdk.spark_wallet.get_balance().await?;
    let conversion_funds_the_send = sats_from_conversion(
        stable_balance_active,
        request.conversion_options.as_ref(),
        balance_sats,
        amount_u64,
    );
    let fee_quote: SendOnchainFeeQuote = if conversion_funds_the_send && balance_sats == 0 {
        estimate_coop_exit_fee_quote(sdk).await?
    } else {
        // Short of the amount but holding something, the wallet still has funds
        // to price against, and the fee does not vary with what is selected.
        // With no conversion behind it, the send is priced against the amount
        // it will spend rather than every leaf the wallet holds.
        let target_sats = if conversion_funds_the_send {
            None
        } else {
            Some(amount_u64)
        };
        sdk.spark_wallet
            .fetch_coop_exit_fee_quote(&withdrawal_address.address, target_sats)
            .await?
            .into()
    };

    // For FeesIncluded, validate the output after fees using the best case
    // (slow/lowest fee). Only reject if even the cheapest option results in dust.
    validate_dust(
        amount_u64,
        dust_limit_sats,
        fee_policy,
        fee_quote.speed_slow.total_fee_sat(),
    )?;

    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: withdrawal_address.address.clone(),
    };
    // For conversion estimate, use fast fee as worst case
    let conversion_estimate = conversion::estimate_conversion(
        sdk,
        request.conversion_options.as_ref(),
        &purpose,
        token_identifier.as_ref(),
        ConversionAmount::MinAmountOut(conversion_min_amount_out(
            amount,
            fee_quote.speed_fast.total_fee_sat(),
            fee_policy == FeePolicy::FeesIncluded,
        )),
    )
    .await?;

    Ok(PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::BitcoinAddress {
            address: withdrawal_address.clone(),
            fee_quote,
        },
        amount,
        token_identifier,
        conversion_estimate,
        fee_policy,
    })
}

/// Token-denominated Bitcoin-address prepare: `token_amount` is in token base
/// units and `conversion_options` is `ToBitcoin`. Estimates the conversion, fetches
/// the onchain fee quote based on the estimated sats, and validates the output
/// after fees meets the dust limit.
///
/// Returns an explicit `InvalidInput` error when the converter can't validate the
/// requested conversion (rare — unsupported config / temporary outage). The
/// caller must not silently fall back to the sats-denominated path, since the
/// user's `token_amount` is in token units and would be misinterpreted as sats.
async fn prepare_token_denominated(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    token_amount: u128,
    withdrawal_address: &BitcoinAddressDetails,
    token_identifier: Option<&String>,
    fee_policy: FeePolicy,
) -> Result<PrepareSendPaymentResponse, SdkError> {
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: withdrawal_address.address.clone(),
    };
    let (estimated_sats, conversion_estimate) = conversion::estimate_sats_from_token_conversion(
        sdk,
        conversion_options,
        &purpose,
        token_identifier,
        token_amount,
        fee_policy,
    )
    .await?;
    if conversion_estimate.is_none() {
        return Err(SdkError::InvalidInput(
            "Token conversion is not available for the requested token and amount".to_string(),
        ));
    }

    // Early dust check on the raw conversion output so we short-circuit
    // before the fee-quote network call when there's no chance of success.
    let dust_limit_sats = get_dust_limit_sats(&withdrawal_address.address)?;
    let total_u64: u64 = estimated_sats.try_into()?;
    if total_u64 < dust_limit_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount is below the minimum of {dust_limit_sats} sats required for this address"
        )));
    }

    // Estimate only when the wallet holds nothing to price against. Any balance
    // at all, as a send-all wallet holding both tokens and sats has, gives a
    // real quote: the fee does not vary with what is selected.
    let balance_sats = sdk.spark_wallet.get_balance().await?;
    let fee_quote: SendOnchainFeeQuote = if balance_sats == 0 {
        estimate_coop_exit_fee_quote(sdk).await?
    } else {
        sdk.spark_wallet
            .fetch_coop_exit_fee_quote(&withdrawal_address.address, None)
            .await?
            .into()
    };

    let min_fee_sats = fee_quote.speed_slow.total_fee_sat();
    validate_dust(total_u64, dust_limit_sats, fee_policy, min_fee_sats)?;
    if fee_policy == FeePolicy::FeesExcluded {
        ensure_sats_cover_fee(balance_sats, min_fee_sats)?;
    }

    Ok(PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::BitcoinAddress {
            address: withdrawal_address.clone(),
            fee_quote,
        },
        amount: estimated_sats,
        // ToBitcoin conversion outputs sats — token_identifier is None
        token_identifier: None,
        conversion_estimate,
        fee_policy,
    })
}

/// Estimates what a withdrawal will cost at each speed, for a wallet holding
/// nothing the provider can price against.
///
/// Each speed is estimated one rung high, so the estimate bounds the real fee
/// and the payment can be sized against it.
fn estimate_from_rate(fastest_fee_sat_per_vbyte: u64) -> SendOnchainFeeQuote {
    let speed = |premium: u64| SendOnchainSpeedFeeQuote {
        user_fee_sat: ESTIMATE_USER_FEE_SAT,
        l1_broadcast_fee_sat: fastest_fee_sat_per_vbyte
            .saturating_add(premium)
            .saturating_add(ESTIMATE_DRIFT_HEADROOM_SAT_PER_VBYTE)
            .saturating_mul(ESTIMATE_VSIZE_VBYTES),
    };
    SendOnchainFeeQuote {
        id: String::new(),
        expires_at: 0,
        speed_slow: speed(ESTIMATE_SPEED_PREMIUM_SAT_PER_VBYTE[0]),
        speed_medium: speed(ESTIMATE_SPEED_PREMIUM_SAT_PER_VBYTE[1]),
        speed_fast: speed(ESTIMATE_SPEED_PREMIUM_SAT_PER_VBYTE[2]),
        is_estimate: true,
    }
}

async fn estimate_coop_exit_fee_quote(sdk: &BreezSdk) -> Result<SendOnchainFeeQuote, SdkError> {
    let fees = sdk.chain_service.recommended_fees().await?;
    Ok(estimate_from_rate(fees.fastest_fee))
}

/// Whether the sats being sent will have to come from a token conversion.
///
/// The provider cannot price a cooperative exit without funds to quote against,
/// so this decides whether prepare quotes the fee or bounds it locally and
/// leaves the send to fetch a quote.
///
/// A conversion has to be in play, either auto-filled by an active stable
/// balance or asked for outright with `ToBitcoin` options, *and* the wallet has
/// to be short of the amount today. A wallet that can already cover it has
/// funds to quote against, whatever it converts afterwards.
fn sats_from_conversion(
    stable_balance_active: bool,
    conversion_options: Option<&ConversionOptions>,
    balance_sats: u64,
    amount_sats: u64,
) -> bool {
    (stable_balance_active || conversion::is_to_bitcoin(conversion_options))
        && balance_sats < amount_sats
}

/// Validates a Bitcoin send amount against the address dust limit.
///
/// Always rejects amounts below the dust limit. For `FeesIncluded`, also rejects
/// when the output after deducting `min_fee_sats` (the cheapest fee tier) would
/// dust — so callers should pass the lowest fee tier as the best case.
fn validate_dust(
    amount_sats: u64,
    dust_limit_sats: u64,
    fee_policy: FeePolicy,
    min_fee_sats: u64,
) -> Result<(), SdkError> {
    if amount_sats < dust_limit_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount is below the minimum of {dust_limit_sats} sats required for this address"
        )));
    }

    if fee_policy == FeePolicy::FeesIncluded {
        let output_amount_sats = amount_sats.saturating_sub(min_fee_sats);
        if output_amount_sats < dust_limit_sats {
            return Err(SdkError::InvalidInput(format!(
                "Amount is below the minimum of {dust_limit_sats} sats required for this address after lowest fees of {min_fee_sats} sats"
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests;
