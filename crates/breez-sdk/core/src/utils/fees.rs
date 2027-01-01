use crate::{FeePolicy, error::SdkError};
use utils::amount::{msat_to_sat_ceil, msat_to_sat_floor};

/// Pure kernel for the `FeesIncluded` fee reconciliation shared by the Bolt11
/// and LNURL-pay send paths.
///
/// Given the fee stored at prepare time and the fee re-estimated at send time,
/// returns the allowed overpayment (`stored - current`). Fails if the fee
/// increased since prepare, or if the overpayment exceeds the cap of
/// `current_fee.max(1)` (allow up to 100% of the actual fee, minimum 1 sat)
/// plus `allowance`, the part of `stored_fee` added on top of the prepared fee.
pub(crate) fn fee_overpayment(
    stored_fee: u64,
    current_fee: u64,
    allowance: u64,
) -> Result<u64, SdkError> {
    if current_fee > stored_fee {
        return Err(SdkError::fees_changed());
    }

    let overpayment = stored_fee.saturating_sub(current_fee);
    let max_allowed_overpayment = current_fee.max(1).saturating_add(allowance);
    if overpayment > max_allowed_overpayment {
        return Err(SdkError::Generic(format!(
            "Fee overpayment ({overpayment} sats) exceeds allowed maximum ({max_allowed_overpayment} sats)"
        )));
    }

    Ok(overpayment)
}

/// The fee a Bolt11 send pays: the Spark transfer fee when Spark is preferred
/// and the invoice carries a Spark address, otherwise the Lightning fee.
/// Returns whether the Spark route is taken, and the fee.
pub(crate) fn bolt11_route_fee(
    prefer_spark: bool,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> (bool, u64) {
    match (prefer_spark, spark_transfer_fee_sats) {
        (true, Some(fee)) => (true, fee),
        _ => (false, lightning_fee_sats),
    }
}

/// The fee a Bolt11 send of a token amount pays from sats the wallet already
/// holds, or `None` when the fee comes out of the converted amount. With no
/// route picked yet (`prefer_spark` is `None`), as at prepare, it is the
/// cheapest route's fee: send picks the route and checks that route's fee.
pub(crate) fn bolt11_fee_from_held_sats(
    fee_policy: FeePolicy,
    prefer_spark: Option<bool>,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> Option<u64> {
    if fee_policy != FeePolicy::FeesExcluded {
        return None;
    }
    Some(match prefer_spark {
        Some(prefer_spark) => {
            bolt11_route_fee(prefer_spark, spark_transfer_fee_sats, lightning_fee_sats).1
        }
        None => {
            spark_transfer_fee_sats.map_or(lightning_fee_sats, |fee| fee.min(lightning_fee_sats))
        }
    })
}

/// Whether a Bolt11 send takes its fee out of the amount. `FeesIncluded` does
/// so on an amountless invoice, and on a fixed-amount invoice when the caller
/// overrides the amount to send the whole balance.
pub(crate) fn bolt11_deducts_fees(
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
    has_amount_override: bool,
) -> bool {
    fee_policy == FeePolicy::FeesIncluded && (invoice_amount_msat.is_none() || has_amount_override)
}

/// The least a token conversion must deliver for a send of `amount` with a
/// fee of `fee_sats`. A send that takes the fee out of the amount needs only
/// the amount; converting the fee on top leaves it unspent in the wallet.
pub(crate) fn conversion_min_amount_out(amount: u128, fee_sats: u64, deducts_fees: bool) -> u128 {
    if deducts_fees {
        amount
    } else {
        amount.saturating_add(u128::from(fee_sats))
    }
}

/// The least a token conversion must deliver for a Bolt11 send of `amount`,
/// shared by prepare and send so both size the conversion the same way.
pub(crate) fn bolt11_conversion_min_amount_out(
    amount: u128,
    fee_sats: u64,
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
) -> u128 {
    conversion_min_amount_out(
        amount,
        fee_sats,
        bolt11_deducts_fees(fee_policy, invoice_amount_msat, false),
    )
}

/// What a `FeesIncluded` Bolt11 send pays once the fee dropped since prepare:
/// the receiver amount plus the overpayment, unless the fee on that larger
/// amount, `overpaid_fee`, takes the send over the prepared total.
pub(crate) fn fees_included_amount_to_send(
    receiver_amount: u64,
    stored_fee: u64,
    overpayment: u64,
    overpaid_fee: u64,
) -> u64 {
    let overpaid_amount = receiver_amount.saturating_add(overpayment);
    if overpaid_amount.saturating_add(overpaid_fee) > receiver_amount.saturating_add(stored_fee) {
        receiver_amount
    } else {
        overpaid_amount
    }
}

/// The sats a `FeesIncluded` Bolt11 send takes its fee out of, from the
/// `available` sats a conversion left for it. A fixed-amount invoice is paid
/// its amount at the prepared fee, so a conversion that delivered more than
/// prepare quoted sends only the prepared sats and the rest stays in the wallet.
pub(crate) fn bolt11_fees_included_total(
    available_sats: u64,
    prepared_sats: u64,
    invoice_amount_msat: Option<u64>,
) -> u64 {
    if invoice_amount_msat.is_some() {
        available_sats.min(prepared_sats)
    } else {
        available_sats
    }
}

/// The fee a `FeesIncluded` Bolt11 send accepts once its token conversion
/// delivered `delivered_total` sats. Prepare quoted the fee on the conversion's
/// output net of slippage, so a larger delivery scales the fee at the rate
/// prepare showed. A smaller one keeps the prepared fee, which already covers it.
pub(crate) fn conversion_fee_for_delivered(
    prepared_fee: u64,
    prepared_total: u64,
    delivered_total: u64,
) -> u64 {
    if delivered_total <= prepared_total || prepared_total == 0 {
        return prepared_fee;
    }
    let scaled = u128::from(prepared_fee)
        .saturating_mul(u128::from(delivered_total))
        .div_ceil(u128::from(prepared_total));
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

/// What the receiver gets under `FeesIncluded`: the total less the fee, which
/// must leave at least one sat.
pub(crate) fn fees_included_receiver_amount(
    total_sats: u64,
    fee_sats: u64,
) -> Result<u64, SdkError> {
    let receiver_amount = total_sats.saturating_sub(fee_sats);
    if receiver_amount == 0 {
        return Err(SdkError::InvalidInput(
            "Amount too small to cover fees".to_string(),
        ));
    }
    Ok(receiver_amount)
}

/// Prepare-time check for a sats-denominated Bolt11 payment: under
/// `FeesIncluded` on an amountless invoice, the amount must exceed the fee.
pub(crate) fn check_bolt11_amount_covers_fee(
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
    amount_sats: u64,
    lightning_fee_sats: u64,
) -> Result<(), SdkError> {
    if bolt11_deducts_fees(fee_policy, invoice_amount_msat, false) {
        fees_included_receiver_amount(amount_sats, lightning_fee_sats)?;
    }
    Ok(())
}

/// Prepare-time check for a token-denominated Bolt11 payment: the sats the
/// conversion yields must cover the invoice amount plus the fee, or exceed the
/// fee on an amountless invoice.
pub(crate) fn check_conversion_covers_bolt11(
    converted_sats: u64,
    invoice_amount_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> Result<(), SdkError> {
    let insufficient = match invoice_amount_sats {
        Some(invoice_sats) => converted_sats < invoice_sats.saturating_add(lightning_fee_sats),
        None => converted_sats <= lightning_fee_sats,
    };
    if insufficient {
        return Err(SdkError::InvalidInput(
            "Token conversion amount too small to cover invoice amount and fees".to_string(),
        ));
    }
    Ok(())
}

/// Fails when the sats the wallet holds cannot pay a fee charged on top of a
/// token amount, which a send has to check before the conversion.
pub(crate) fn ensure_sats_cover_fee(balance_sats: u64, fee_sats: u64) -> Result<(), SdkError> {
    if balance_sats < fee_sats {
        return Err(SdkError::InsufficientFunds {
            token_identifier: None,
        });
    }
    Ok(())
}

/// Checks a `FeesIncluded` LNURL pay amount against the service's sendable
/// range, given in millisats. Returns the minimum in whole sats, rounded up.
pub(crate) fn check_lnurl_sendable_range(
    amount_sats: u64,
    min_sendable_msat: u64,
    max_sendable_msat: u64,
) -> Result<u64, SdkError> {
    if amount_sats == 0 {
        return Err(SdkError::InvalidInput(
            "Amount must be greater than 0".to_string(),
        ));
    }

    let min_sendable_sats = msat_to_sat_ceil(min_sendable_msat);
    let max_sendable_sats = msat_to_sat_floor(max_sendable_msat);

    if amount_sats < min_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount ({amount_sats} sats) is below LNURL minimum ({min_sendable_sats} sats)"
        )));
    }

    if amount_sats > max_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount ({amount_sats} sats) exceeds LNURL maximum ({max_sendable_sats} sats)"
        )));
    }

    Ok(min_sendable_sats)
}

/// The invoice amount a `FeesIncluded` LNURL payment asks the service for:
/// the amount less the estimated fee, which must stay at or above the
/// service's minimum.
pub(crate) fn lnurl_fees_included_invoice_amount(
    amount_sats: u64,
    estimated_fee_sats: u64,
    min_sendable_sats: u64,
) -> Result<u64, SdkError> {
    let invoice_amount = amount_sats.saturating_sub(estimated_fee_sats);
    if invoice_amount < min_sendable_sats {
        return Err(SdkError::InvalidInput(format!(
            "Amount after fees ({invoice_amount} sats) is below LNURL minimum ({min_sendable_sats} sats)"
        )));
    }
    Ok(invoice_amount)
}

/// Fails when the fee for the smaller `FeesIncluded` LNURL invoice is above
/// the fee estimated for the full amount, which the amount no longer covers.
pub(crate) fn check_lnurl_fee_not_increased(
    estimated_fee_sats: u64,
    invoice_fee_sats: u64,
) -> Result<(), SdkError> {
    if invoice_fee_sats > estimated_fee_sats {
        return Err(SdkError::Generic(
            "Fee increased between queries. Please retry.".to_string(),
        ));
    }
    Ok(())
}

/// The amount a prepared LNURL payment delivers: the invoice amount in whole
/// sats, rounded down, under `FeesIncluded`, otherwise the prepared amount.
pub(crate) fn lnurl_receiver_amount_sats(
    fee_policy: FeePolicy,
    invoice_amount_msat: Option<u64>,
    prepared_amount_sats: u64,
) -> Result<u64, SdkError> {
    if fee_policy != FeePolicy::FeesIncluded {
        return Ok(prepared_amount_sats);
    }
    invoice_amount_msat
        .map(msat_to_sat_floor)
        .ok_or_else(|| SdkError::Generic("Missing invoice amount".to_string()))
}

/// The fewest sats a token swap paying a fixed-amount Bolt11 invoice may
/// deliver: the invoice plus the route fee, less the `held_sats` the send adds
/// to the swap's output. `None` for an amountless invoice, which pays whatever
/// the swap delivers.
pub(crate) fn bolt11_conversion_floor(
    invoice_amount_msat: Option<u64>,
    fee_sats: u64,
    held_sats: u128,
) -> Option<u128> {
    let needed =
        u128::from(msat_to_sat_ceil(invoice_amount_msat?)).saturating_add(u128::from(fee_sats));
    Some(needed.saturating_sub(held_sats))
}

/// The sats a conversion estimated to deliver `amount_out` may fall short by.
pub(crate) fn slippage_margin_sats(amount_out: u128, max_slippage_bps: u32) -> u64 {
    let margin = amount_out
        .saturating_mul(u128::from(max_slippage_bps))
        .div_ceil(10_000);
    u64::try_from(margin).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
mod property_tests;
