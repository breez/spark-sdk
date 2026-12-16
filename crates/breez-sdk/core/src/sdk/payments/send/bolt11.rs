use std::str::FromStr;

use spark_wallet::TransferId;
use tracing::info;

use crate::{
    Bolt11InvoiceDetails, ConversionOptions, ConversionPurpose, FeePolicy, SendPaymentOptions,
    error::SdkError,
    models::{SendPaymentRequest, SendPaymentResponse},
    sdk::{BreezSdk, PendingLightningSend},
    signer::{ExternalPrepareTransferRequest, ExternalPreparedTransfer},
    token_conversion::{ConversionAmount, TokenConversionResponse},
    utils::fees::{
        bolt11_deducts_fees, bolt11_route_fee, fee_overpayment, fees_included_receiver_amount,
    },
};

/// Whether a Bolt11 send prefers the Spark route, and how long it waits for
/// completion. Without Bolt11 options the SDK's configured preference applies.
fn bolt11_send_preferences(
    options: Option<&SendPaymentOptions>,
    default_prefer_spark: bool,
) -> (bool, Option<u32>) {
    match options {
        Some(SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs,
        }) => (*prefer_spark, *completion_timeout_secs),
        Some(
            SendPaymentOptions::BitcoinAddress { .. } | SendPaymentOptions::SparkAddress { .. },
        )
        | None => (default_prefer_spark, None),
    }
}

/// The least a conversion must deliver for a Bolt11 send: the amount plus the
/// fee of the route the send takes, or tokens get converted for a fee that is
/// never paid.
fn bolt11_min_amount_out(
    amount: u128,
    options: Option<&SendPaymentOptions>,
    default_prefer_spark: bool,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
) -> u128 {
    let (prefer_spark, _) = bolt11_send_preferences(options, default_prefer_spark);
    let (_, fee_sats) = bolt11_route_fee(prefer_spark, spark_transfer_fee_sats, lightning_fee_sats);
    amount.saturating_add(u128::from(fee_sats))
}

pub(super) async fn send(
    sdk: &BreezSdk,
    invoice_details: &Bolt11InvoiceDetails,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
    request: &SendPaymentRequest,
    amount_override: Option<u64>,
    amount: u128,
) -> Result<SendPaymentResponse, SdkError> {
    // Determine routing preference and actual fee before calculating the send amount,
    // so FeesIncluded deducts the correct fee (Spark=0 vs Lightning).
    let (prefer_spark, completion_timeout_secs) = bolt11_send_preferences(
        request.options.as_ref(),
        sdk.config.prefer_spark_over_lightning,
    );
    let (is_spark_route, fee_sats) =
        bolt11_route_fee(prefer_spark, spark_transfer_fee_sats, lightning_fee_sats);

    // Handle FeesIncluded: deduct fees from the total balance.
    // Applies to both amountless invoices and fixed-amount invoices with amount_override
    // (send-all-with-conversion via LNURL — overpays the invoice to drain the wallet).
    let is_fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;
    let amount_to_send = if bolt11_deducts_fees(
        request.prepare_response.fee_policy,
        invoice_details.amount_msat,
        amount_override.is_some(),
    ) {
        let total_sats: u64 = match amount_override {
            Some(sat_balance) => sat_balance,
            None => amount.try_into()?,
        };
        // Spark route: deduct known fee directly (often 0).
        // Lightning route: re-estimate fees via calculate_fees_included_amount
        // which handles fee changes between prepare and send.
        let amt = if is_spark_route {
            total_sats.saturating_sub(fee_sats)
        } else {
            calculate_fees_included_amount(
                sdk,
                &invoice_details.invoice.bolt11,
                total_sats,
                fee_sats,
            )
            .await?
        };
        Some(u128::from(amt))
    } else {
        match amount_override {
            Some(amt) => Some(amt.into()),
            None => match invoice_details.amount_msat {
                Some(_) => None,
                None => Some(amount),
            },
        }
    };
    let transfer_id = request
        .idempotency_key
        .as_ref()
        .map(|idempotency_key| TransferId::from_str(idempotency_key))
        .transpose()?;
    let amount_to_send_sats = amount_to_send
        .map(|a| Ok::<u64, SdkError>(a.try_into()?))
        .transpose()?;

    // Under FeesIncluded, record the net amount reaching the receiver (the
    // fee-deducted amount_to_send) rather than the gross total, so amount + fees
    // equals what the user paid, consistent with the coop-exit, spark, and
    // client-signing paths. Other flows keep the requested amount: LNURL runs
    // internally as FeesExcluded and overpays the fixed invoice to drain the
    // wallet, but that overpayment is paid to the SSP as fees, not to the
    // receiver, so the displayed amount must stay the invoice amount.
    let displayed_amount = if is_fees_included {
        amount_to_send.unwrap_or(amount)
    } else {
        amount
    };

    let payment = sdk
        .lightning_sender
        .pay_and_persist_lightning_invoice(
            &invoice_details.invoice.bolt11,
            amount_to_send_sats,
            fee_sats,
            prefer_spark,
            displayed_amount,
            transfer_id,
            completion_timeout_secs.unwrap_or(0).into(),
        )
        .await?;

    Ok(SendPaymentResponse { payment })
}

#[expect(clippy::too_many_arguments)]
pub(super) async fn send_signed(
    sdk: &BreezSdk,
    prepare_transfer: &ExternalPrepareTransferRequest,
    signed: &ExternalPreparedTransfer,
    bolt11: &str,
    amount_sat: u64,
    fee_sat: u64,
    fee_policy: FeePolicy,
    completion_timeout_secs: Option<u32>,
) -> Result<SendPaymentResponse, SdkError> {
    let amount_to_send = if fee_policy == FeePolicy::FeesIncluded {
        receiver_amount_with_overpayment(sdk, bolt11, amount_sat, fee_sat).await?
    } else {
        amount_sat
    };

    let transfer_id = prepare_transfer.transfer_id()?;
    let _in_flight = sdk
        .lightning_sender
        .record_pending_send(&PendingLightningSend {
            transfer_id: transfer_id.to_string(),
            invoice: bolt11.to_string(),
            amount_sats: Some(amount_to_send),
            displayed_amount: u128::from(amount_to_send),
        })
        .await;

    let result = Box::pin(sdk.spark_wallet.publish_lightning_send_package(
        transfer_id.clone(),
        prepare_transfer.leaf_ids()?,
        bolt11.to_string(),
        Some(amount_to_send),
        signed.to_prepared_transfer()?,
    ))
    .await?;
    sdk.lightning_sender
        .forget_pending_send(&transfer_id.to_string())
        .await;

    let payment = sdk
        .lightning_sender
        .payment_from_pay_result(
            result,
            u128::from(amount_to_send),
            completion_timeout_secs.unwrap_or(0).into(),
        )
        .await?;
    Ok(SendPaymentResponse { payment })
}

/// For `FeesIncluded` + amountless Bolt11: calculates the amount to send
/// (`receiver_amount` + any overpayment from fee decrease).
async fn calculate_fees_included_amount(
    sdk: &BreezSdk,
    invoice: &str,
    user_amount: u64,
    stored_fee: u64,
) -> Result<u64, SdkError> {
    let receiver_amount = fees_included_receiver_amount(user_amount, stored_fee)?;
    receiver_amount_with_overpayment(sdk, invoice, receiver_amount, stored_fee).await
}

async fn receiver_amount_with_overpayment(
    sdk: &BreezSdk,
    invoice: &str,
    receiver_amount: u64,
    stored_fee: u64,
) -> Result<u64, SdkError> {
    let current_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(invoice, Some(receiver_amount))
        .await?;

    let overpayment = fee_overpayment(stored_fee, current_fee)?;
    if overpayment > 0 {
        info!(
            overpayment_sats = overpayment,
            stored_fee_sats = stored_fee,
            current_fee_sats = current_fee,
            "FeesIncluded fee overpayment applied for Bolt11"
        );
    }

    Ok(receiver_amount.saturating_add(overpayment))
}

/// Runs the token conversion for a Bolt11 send, returning the conversion response
/// and its `OngoingPayment` purpose. `AmountIn` passes through; `MinAmountOut` is
/// expanded to cover the routing fee (Spark transfer when preferred and available,
/// otherwise Lightning) so the converter delivers enough to complete the send.
#[expect(clippy::too_many_arguments)]
pub(in crate::sdk::payments) async fn convert_token(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    invoice_details: &Bolt11InvoiceDetails,
    spark_transfer_fee_sats: Option<u64>,
    lightning_fee_sats: u64,
    request: &SendPaymentRequest,
    token_identifier: Option<&String>,
    conversion_amount: ConversionAmount,
) -> Result<(TokenConversionResponse, ConversionPurpose), SdkError> {
    let purpose = ConversionPurpose::OngoingPayment {
        payment_request: invoice_details.invoice.bolt11.clone(),
    };

    let conversion_amount = match conversion_amount {
        ConversionAmount::AmountIn(_) => conversion_amount,
        ConversionAmount::MinAmountOut(amount) => {
            ConversionAmount::MinAmountOut(bolt11_min_amount_out(
                amount,
                request.options.as_ref(),
                sdk.config.prefer_spark_over_lightning,
                spark_transfer_fee_sats,
                lightning_fee_sats,
            ))
        }
    };

    let response = sdk
        .token_converter
        .convert(
            sdk.event_emitter.clone(),
            conversion_options,
            &purpose,
            token_identifier,
            conversion_amount,
            None,
        )
        .await?;
    Ok((response, purpose))
}

#[cfg(test)]
mod tests {
    use super::{bolt11_min_amount_out, bolt11_send_preferences};
    use crate::SendPaymentOptions;
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    #[test_all]
    fn test_bolt11_send_preferences_table() {
        let bolt11 = |prefer_spark| SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs: Some(5),
        };
        let other = SendPaymentOptions::SparkAddress { htlc_options: None };
        // (case, options, default_prefer_spark, expected)
        let cases = [
            ("no options, config prefers spark", None, true, (true, None)),
            (
                "no options, config prefers lightning",
                None,
                false,
                (false, None),
            ),
            (
                "options prefer spark over config",
                Some(&bolt11(true)),
                false,
                (true, Some(5)),
            ),
            (
                "options prefer lightning over config",
                Some(&bolt11(false)),
                true,
                (false, Some(5)),
            ),
            (
                "options for another method fall back to config",
                Some(&other),
                true,
                (true, None),
            ),
        ];
        for (case, options, default_prefer_spark, expected) in cases {
            assert_eq!(
                bolt11_send_preferences(options, default_prefer_spark),
                expected,
                "{case}"
            );
        }
    }

    #[test_all]
    fn test_bolt11_min_amount_out_table() {
        let bolt11 = |prefer_spark| SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs: None,
        };
        // (case, options, default_prefer_spark, spark_transfer_fee_sats, expected)
        // for 10,000 sats and a 50 sat Lightning fee
        let cases = [
            (
                "no options, config prefers spark",
                None,
                true,
                Some(0),
                10_000,
            ),
            (
                "no options, config prefers lightning",
                None,
                false,
                Some(0),
                10_050,
            ),
            (
                "options prefer spark over config",
                Some(&bolt11(true)),
                false,
                Some(0),
                10_000,
            ),
            (
                "options prefer lightning over config",
                Some(&bolt11(false)),
                true,
                Some(0),
                10_050,
            ),
            ("invoice without a spark route", None, true, None, 10_050),
            ("spark route with a fee", None, true, Some(3), 10_003),
        ];
        for (case, options, default_prefer_spark, spark_fee, expected) in cases {
            assert_eq!(
                bolt11_min_amount_out(10_000, options, default_prefer_spark, spark_fee, 50),
                expected,
                "{case}"
            );
        }
    }
}
