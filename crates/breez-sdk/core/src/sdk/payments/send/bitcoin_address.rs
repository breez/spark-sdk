use std::str::FromStr;

use platform_utils::time::{SystemTime, UNIX_EPOCH};
use spark_wallet::{ExitSpeed, TransferId};
use tracing::{info, warn};

use crate::{
    BitcoinAddressDetails, ConversionOptions, ConversionPurpose, FeePolicy,
    OnchainConfirmationSpeed, SendOnchainFeeQuote, SendPaymentOptions,
    error::SdkError,
    models::{Payment, SendPaymentRequest, SendPaymentResponse},
    sdk::BreezSdk,
    signer::{ExternalPrepareTransferRequest, ExternalPreparedTransfer},
    token_conversion::{ConversionAmount, TokenConversionResponse},
    utils::{
        bitcoin_dust::get_dust_limit_sats,
        fees::{conversion_min_amount_out, ensure_sats_cover_fee},
        payments::store_sent_payment,
    },
};

/// A quote within this buffer of expiry is treated as already dead and refetched.
/// The provider only checks expiry when it receives the quote, which is the first
/// call the withdrawal makes, so this covers the leaf reservation ahead of it and
/// any skew between the client clock and the provider's.
const FEE_QUOTE_EXPIRY_BUFFER_SECS: u64 = 10;

pub(super) async fn send(
    sdk: &BreezSdk,
    address: &BitcoinAddressDetails,
    fee_quote: &SendOnchainFeeQuote,
    request: &SendPaymentRequest,
    amount_override: Option<u64>,
) -> Result<SendPaymentResponse, SdkError> {
    // Extract confirmation speed from options
    let confirmation_speed = match &request.options {
        Some(SendPaymentOptions::BitcoinAddress { confirmation_speed }) => {
            confirmation_speed.clone()
        }
        None => OnchainConfirmationSpeed::Fast, // Default to fast
        _ => {
            return Err(SdkError::InvalidInput(
                "Invalid options for Bitcoin address payment".to_string(),
            ));
        }
    };

    // Compute amount - for FeesIncluded, receiver gets total minus fees.
    // amount_override (send-all post-conversion) is always FeesIncluded.
    let total_sats: u64 = amount_override.unwrap_or(request.prepare_response.amount.try_into()?);

    // What prepare put in front of the caller is the budget, whatever the quote
    // costs by the time the withdrawal goes out.
    let budget_sats = fee_for_speed(fee_quote, &confirmation_speed);
    let fee_quote = refreshed_fee_quote(sdk, address, fee_quote, total_sats).await?;
    let confirmation_speed = affordable_speed(&fee_quote, &confirmation_speed, budget_sats)?;
    let exit_speed: ExitSpeed = confirmation_speed.clone().into();
    let fee_sats = fee_for_speed(&fee_quote, &confirmation_speed);

    let amount_sats = if request.prepare_response.fee_policy == FeePolicy::FeesIncluded {
        total_sats.saturating_sub(fee_sats)
    } else {
        total_sats
    };

    // Validate the output amount meets the dust limit for this address type
    let dust_limit_sats = get_dust_limit_sats(&address.address)?;
    if amount_sats < dust_limit_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount is below the minimum of {dust_limit_sats} sats required for this address"
        )));
    }

    let transfer_id = request
        .idempotency_key
        .as_ref()
        .map(|idempotency_key| TransferId::from_str(idempotency_key))
        .transpose()?;
    let response = Box::pin(sdk.spark_wallet.withdraw(
        &address.address,
        Some(amount_sats),
        exit_speed,
        fee_quote.into(),
        transfer_id,
    ))
    .await?;

    let payment: Payment = response.try_into()?;

    store_sent_payment(&sdk.storage, &payment).await;

    Ok(SendPaymentResponse { payment })
}

/// Runs the token conversion for a Bitcoin-address send, returning the conversion
/// response and its `OngoingPayment` purpose. `AmountIn` passes through;
/// `MinAmountOut` adds the on-chain fee for the selected speed, unless the send
/// takes the fee out of the amount.
#[expect(
    clippy::too_many_arguments,
    reason = "the send's address, fee and request, and the input approved for it"
)]
pub(in crate::sdk::payments) async fn convert_token(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    address: &BitcoinAddressDetails,
    fee_quote: &SendOnchainFeeQuote,
    request: &SendPaymentRequest,
    token_identifier: Option<&String>,
    conversion_amount: ConversionAmount,
    approved_amount_in: Option<u128>,
) -> Result<(TokenConversionResponse, ConversionPurpose), SdkError> {
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: address.address.clone(),
    };

    let speed = match &request.options {
        Some(SendPaymentOptions::BitcoinAddress { confirmation_speed }) => {
            confirmation_speed.clone()
        }
        _ => OnchainConfirmationSpeed::Fast,
    };
    let fee_sats = fee_for_speed(fee_quote, &speed);
    let fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;

    let conversion_amount = match conversion_amount {
        ConversionAmount::AmountIn(_) | ConversionAmount::AmountInWithMinOut { .. } => {
            // The converted sats are the amount sent, so a fee on top has to
            // come from sats the wallet already holds. Checked before the
            // conversion, which cannot be undone.
            if !fees_included {
                ensure_sats_cover_fee(sdk.spark_wallet.get_balance().await?, fee_sats)?;
            }
            conversion_amount
        }
        ConversionAmount::MinAmountOut(amount) => ConversionAmount::MinAmountOut(
            conversion_min_amount_out(amount, fee_sats, fees_included),
        ),
    };

    let response = sdk
        .token_converter
        .convert(
            sdk.event_emitter.clone(),
            conversion_options,
            &purpose,
            token_identifier,
            conversion_amount,
            approved_amount_in,
            None,
        )
        .await?;
    Ok((response, purpose))
}

pub(super) async fn send_signed(
    sdk: &BreezSdk,
    prepare_transfer: &ExternalPrepareTransferRequest,
    signed: &ExternalPreparedTransfer,
    address: &str,
    amount_sat: u64,
    confirmation_speed: &OnchainConfirmationSpeed,
    fee_quote: &SendOnchainFeeQuote,
) -> Result<SendPaymentResponse, SdkError> {
    let transfer = sdk
        .spark_wallet
        .publish_coop_exit_package(
            prepare_transfer.transfer_id()?,
            prepare_transfer.leaf_ids()?,
            address,
            amount_sat,
            confirmation_speed.clone().into(),
            fee_quote.clone().into(),
            signed.to_prepared_transfer()?,
        )
        .await?;
    let payment: Payment = transfer.try_into()?;
    store_sent_payment(&sdk.storage, &payment).await;
    Ok(SendPaymentResponse { payment })
}

/// Returns the quote to withdraw against, refetching the prepare-time one when it
/// is at or near expiry.
///
/// A token conversion runs between prepare and send and can outlive the quote's
/// roughly one-minute lifetime.
async fn refreshed_fee_quote(
    sdk: &BreezSdk,
    address: &BitcoinAddressDetails,
    prepared: &SendOnchainFeeQuote,
    total_sats: u64,
) -> Result<SendOnchainFeeQuote, SdkError> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SdkError::Generic("Failed to read current time".to_string()))?
        .as_secs();
    if quote_is_valid(prepared.expires_at, now_secs, FEE_QUOTE_EXPIRY_BUFFER_SECS) {
        return Ok(prepared.clone());
    }

    let refreshed: SendOnchainFeeQuote = match sdk
        .spark_wallet
        .fetch_coop_exit_fee_quote(&address.address, Some(total_sats))
        .await
    {
        Ok(quote) => quote.into(),
        Err(e) => {
            // An estimate is not something the provider will honour, so there
            // is nothing to fall back to. Otherwise leave the provider to
            // adjudicate the old quote rather than stranding a balance a token
            // conversion has already spent.
            if prepared.is_estimate {
                return Err(e.into());
            }
            warn!(
                "Failed to refresh the expiring onchain fee quote, using the prepared one: {e:?}"
            );
            return Ok(prepared.clone());
        }
    };

    Ok(refreshed)
}

/// Whether `expires_at` (Unix seconds) still leaves `buffer_secs` of headroom.
fn quote_is_valid(expires_at: u64, now_secs: u64, buffer_secs: u64) -> bool {
    expires_at > now_secs.saturating_add(buffer_secs)
}

/// The speed to withdraw at: the one the caller chose, or the fastest cheaper
/// one that still fits the fee they were shown.
///
/// Speeds are priced relative to the current network rate, so when the rate
/// rises the same fee buys a lower-labelled speed. Stepping down holds the
/// caller to the fee they agreed while keeping the confirmation priority they
/// paid for, as long as the provider's speeds stay evenly spaced. Once even the
/// slowest speed costs more than that, failing is all
/// that is left, and on a conversion-funded send their tokens are already spent
/// by then.
fn affordable_speed(
    refreshed: &SendOnchainFeeQuote,
    selected: &OnchainConfirmationSpeed,
    budget_sats: u64,
) -> Result<OnchainConfirmationSpeed, SdkError> {
    let candidates: &[OnchainConfirmationSpeed] = match selected {
        OnchainConfirmationSpeed::Fast => &[
            OnchainConfirmationSpeed::Fast,
            OnchainConfirmationSpeed::Medium,
            OnchainConfirmationSpeed::Slow,
        ],
        OnchainConfirmationSpeed::Medium => &[
            OnchainConfirmationSpeed::Medium,
            OnchainConfirmationSpeed::Slow,
        ],
        OnchainConfirmationSpeed::Slow => &[OnchainConfirmationSpeed::Slow],
    };

    for (index, candidate) in candidates.iter().enumerate() {
        let fee_sats = fee_for_speed(refreshed, candidate);
        if fee_sats <= budget_sats {
            let stepped_down = index > 0;
            if stepped_down {
                info!(
                    "Onchain fee rose past the {budget_sats} sats quoted for {selected:?}, \
                     withdrawing at {candidate:?} for {fee_sats} sats instead"
                );
            }
            return Ok(candidate.clone());
        }
    }

    let slowest_fee_sats = fee_for_speed(refreshed, &OnchainConfirmationSpeed::Slow);
    Err(SdkError::InvalidInput(format!(
        "The onchain fee rose to {slowest_fee_sats} sats at the slowest speed, above the \
         {budget_sats} sats quoted for this payment. Please re-prepare the payment."
    )))
}

fn fee_for_speed(fee_quote: &SendOnchainFeeQuote, speed: &OnchainConfirmationSpeed) -> u64 {
    match speed {
        OnchainConfirmationSpeed::Fast => fee_quote.speed_fast.total_fee_sat(),
        OnchainConfirmationSpeed::Medium => fee_quote.speed_medium.total_fee_sat(),
        OnchainConfirmationSpeed::Slow => fee_quote.speed_slow.total_fee_sat(),
    }
}

#[cfg(test)]
mod tests;
