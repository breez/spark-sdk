use std::sync::Arc;

use crate::{
    ConversionEstimate, ConversionOptions, ConversionPurpose, ConversionType, FeePolicy, Payment,
    PaymentDetails, PaymentStatus, PaymentType, SendPaymentMethod, Storage,
    WaitForPaymentIdentifier,
    error::SdkError,
    models::{ConversionStatus, SendPaymentRequest, SendPaymentResponse},
    persist::PaymentMetadata,
    sdk::BreezSdk,
    sdk::payments::send,
    token_conversion::{
        ConversionAmount, DEFAULT_CONVERSION_TIMEOUT_SECS, TokenConversionResponse,
    },
    utils::payments::get_payment_with_conversion_details,
};

/// Gets conversion options for a payment, auto-populating from stable balance config if needed.
///
/// Returns the provided options if set, or auto-populates from stable balance config
/// if configured and there's not enough sats balance to cover the payment.
async fn get_conversion_options_for_payment(
    sdk: &BreezSdk,
    options: Option<&ConversionOptions>,
    token_identifier: Option<&String>,
    payment_amount: u128,
) -> Result<Option<ConversionOptions>, SdkError> {
    if let Some(stable_balance) = &sdk.stable_balance {
        stable_balance
            .get_conversion_options(options, token_identifier, payment_amount)
            .await
            .map_err(Into::into)
    } else {
        Ok(options.cloned())
    }
}

/// Estimates a conversion for a payment, returning `None` when no conversion is needed.
///
/// For `AmountIn`: validates with the given options directly (caller knows what to convert).
/// For `MinAmountOut`: auto-populates conversion options from stable balance config when applicable.
pub(super) async fn estimate_conversion(
    sdk: &BreezSdk,
    request_options: Option<&ConversionOptions>,
    purpose: &ConversionPurpose,
    token_identifier: Option<&String>,
    conversion_amount: ConversionAmount,
) -> Result<Option<ConversionEstimate>, SdkError> {
    match conversion_amount {
        ConversionAmount::AmountIn(_) | ConversionAmount::AmountInWithMinOut { .. } => sdk
            .token_converter
            .validate(
                request_options,
                purpose,
                token_identifier,
                conversion_amount,
            )
            .await
            .map_err(Into::into),
        ConversionAmount::MinAmountOut(amount) => {
            let options =
                get_conversion_options_for_payment(sdk, request_options, token_identifier, amount)
                    .await?;
            sdk.token_converter
                .validate(
                    options.as_ref(),
                    purpose,
                    token_identifier,
                    conversion_amount,
                )
                .await
                .map_err(Into::into)
        }
    }
}

/// Detects whether a token-conversion send should sweep the existing sat balance
/// alongside the converted output (the documented "send-all with stable balance"
/// behavior).
///
/// True iff: caller supplied a `token_identifier` matching the converter's
/// `from_token_identifier`, the requested `amount` equals the user's full token
/// balance, the fee policy is `FeesIncluded`, and stable balance is active for
/// the same token. A mismatch between the request `token_identifier` and the
/// conversion options' `from_token_identifier` returns an error.
async fn is_send_all(
    sdk: &BreezSdk,
    from_token_identifier: &str,
    token_identifier: Option<&String>,
    amount: u128,
    fee_policy: FeePolicy,
) -> Result<bool, SdkError> {
    let Some(token_id) = token_identifier else {
        return Ok(false);
    };
    if token_id != from_token_identifier {
        return Err(SdkError::Generic(
            "Request token identifier must match conversion options".to_string(),
        ));
    }
    let token_balances = sdk.spark_wallet.get_token_balances().await?;
    let token_balance = token_balances.get(token_id).map_or(0, |tb| tb.balance);
    let has_active_stable_token = match &sdk.stable_balance {
        Some(sb) => sb.get_active_token_identifier().await.as_ref() == Some(token_id),
        None => false,
    };
    Ok(amount == token_balance && fee_policy == FeePolicy::FeesIncluded && has_active_stable_token)
}

/// Estimates the sats available from a token→BTC conversion.
///
/// **Caller precondition**: only invoke when you're committed to a token
/// conversion (i.e. `conversion_options` is `ToBitcoin` and `amount > 0`).
/// Callers that may not be in conversion flow should branch upstream — see
/// [`lnurl::pay::prepare`] for an example.
///
/// Branches on `token_identifier`:
/// - **Set** → `amount` is in token base units; uses `AmountIn(amount)` (variable
///   sat output). For send-all, adds the existing sat balance to the conversion
///   output.
/// - **Not set** → `amount` is already in sats; uses `MinAmountOut(amount)` so
///   the converter is guaranteed to deliver at least `amount` sats or fail.
///   `estimated_sats == amount` in this case.
///
/// Returns `(estimated_sats, conversion_estimate)`. The returned `estimated_sats`
/// is the *raw* expected conversion output — callers that need a defensive lower
/// bound (e.g. LNURL invoice sizing on the `AmountIn` path) should apply their
/// own slippage buffer. `conversion_estimate` is `None` only when the converter
/// soft-refuses (callers must treat this as an error, see the token-denominated
/// prepare paths).
pub(in crate::sdk) async fn estimate_sats_from_token_conversion(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    purpose: &ConversionPurpose,
    token_identifier: Option<&String>,
    amount: u128,
    fee_policy: FeePolicy,
) -> Result<(u128, Option<ConversionEstimate>), SdkError> {
    let ConversionType::ToBitcoin {
        from_token_identifier,
    } = &conversion_options.conversion_type
    else {
        return Err(SdkError::Generic(
            "estimate_sats_from_token_conversion expects ToBitcoin conversion options".to_string(),
        ));
    };

    let is_send_all = is_send_all(
        sdk,
        from_token_identifier,
        token_identifier,
        amount,
        fee_policy,
    )
    .await?;

    // When token_identifier is provided, `amount` is in token units → AmountIn.
    // When it's omitted, `amount` is in sats → MinAmountOut (we want at least
    // that many sats out of the conversion).
    let (conversion_amount, estimated_sats_from_conversion) = if token_identifier.is_some() {
        let estimate = estimate_conversion(
            sdk,
            Some(conversion_options),
            purpose,
            token_identifier,
            ConversionAmount::AmountIn(amount),
        )
        .await?;
        let sats = estimate.as_ref().map_or(0, |e| e.amount_out);
        (estimate, sats)
    } else {
        let estimate = estimate_conversion(
            sdk,
            Some(conversion_options),
            purpose,
            token_identifier,
            ConversionAmount::MinAmountOut(amount),
        )
        .await?;
        // For MinAmountOut, the requested sats is the amount we asked for.
        (estimate, amount)
    };

    // For send-all, include existing sats balance — the actual send at execution
    // time will use the full post-conversion balance.
    let estimated_sats = if is_send_all {
        let sat_balance = u128::from(sdk.spark_wallet.get_balance().await?);
        estimated_sats_from_conversion.saturating_add(sat_balance)
    } else {
        estimated_sats_from_conversion
    };

    Ok((estimated_sats, conversion_amount))
}

/// Resolves the effective send amount and conversion estimate for a prepare flow
/// where the destination accepts sats directly (Spark address, Spark invoice).
///
/// - **Token conversion** (`token_identifier` set + `ToBitcoin` options): substitutes
///   `amount` with the post-conversion estimated sats, returns the `AmountIn` estimate.
/// - **Plain send with conversion options** (no `token_identifier`, sats `amount` +
///   options): keeps `amount` as-is, attaches a `MinAmountOut` estimate for display.
/// - **Plain send (no options)**: passes through unchanged with `None` estimate.
pub(super) async fn resolve_send_amount_with_conversion_estimate(
    sdk: &BreezSdk,
    conversion_options: Option<&ConversionOptions>,
    purpose: &ConversionPurpose,
    token_identifier: Option<&String>,
    amount: u128,
    fee_policy: FeePolicy,
) -> Result<(u128, Option<ConversionEstimate>), SdkError> {
    // Token-denominated: substitute `amount` with the post-conversion estimated sats.
    // Errors explicitly if the converter can't produce an estimate, since silently
    // falling through to the sats branch would reinterpret the user's token amount
    // as a sat amount.
    if let Some(opts) = conversion_options
        && is_token_denominated(Some(amount), Some(opts), token_identifier)
    {
        let (estimated_sats, conversion_estimate) = estimate_sats_from_token_conversion(
            sdk,
            opts,
            purpose,
            token_identifier,
            amount,
            fee_policy,
        )
        .await?;
        if conversion_estimate.is_none() {
            return Err(SdkError::InvalidInput(
                "Token conversion is not available for the requested token and amount".to_string(),
            ));
        }
        return Ok((estimated_sats, conversion_estimate));
    }

    // Sats-denominated: keep `amount` as-is, attach a `MinAmountOut` estimate for display
    // (or `None` when no conversion options were set).
    let estimate = estimate_conversion(
        sdk,
        conversion_options,
        purpose,
        token_identifier,
        ConversionAmount::MinAmountOut(amount),
    )
    .await?;
    Ok((amount, estimate))
}

pub(super) async fn convert_token_send_payment_internal(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    request: &SendPaymentRequest,
    caller_amount_override: Option<u64>,
    suppress_payment_event: &mut bool,
) -> Result<SendPaymentResponse, SdkError> {
    // Suppress auto-convert while this send-with-conversion is in flight
    let _payment_guard = match &sdk.stable_balance {
        Some(sb) => Some(sb.acquire_payment_guard().await),
        None => None,
    };

    // Step 1: Execute the token conversion
    let (conversion_response, conversion_purpose, uses_amount_in) =
        execute_pre_send_conversion(sdk, conversion_options, request).await?;

    // A successful conversion proves that token's pool works, so clear the
    // sweep's retry delay for it.
    if let Some(stable_balance) = &sdk.stable_balance {
        stable_balance
            .clear_conversion_backoff_for(conversion_token_identifier(conversion_options, request))
            .await;
    }

    // Step 2: Trigger sync, wait for conversion, then send
    complete_conversion_and_send(
        sdk,
        conversion_options,
        &conversion_response,
        &conversion_purpose,
        request,
        uses_amount_in,
        caller_amount_override,
        suppress_payment_event,
    )
    .await
    // _payment_guard drops here, releasing the lock and waking the conversion worker
}

/// Executes the token conversion for the given payment method.
///
/// Returns the conversion response, purpose (self-transfer vs ongoing payment),
/// and whether the conversion used `AmountIn` (needed by `complete_conversion_and_send`
/// to compute the amount override).
///
/// Chooses the conversion direction based on whether the prepare used `AmountIn`
/// (user specified token amount, `amount == estimate.amount_out`) or `MinAmountOut`
/// (user specified sats). For `MinAmountOut`, the per-payment-method paths add the
/// fees to the amount so the converter delivers enough to cover the send, unless the
/// send takes the fees out of the amount.
async fn execute_pre_send_conversion(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    request: &SendPaymentRequest,
) -> Result<(TokenConversionResponse, ConversionPurpose, bool), SdkError> {
    let amount = request.prepare_response.amount;

    // Extract the token identifier for the conversion.
    // For ToBitcoin, it's embedded in the conversion type.
    // For FromBitcoin, it comes from the prepare response's root token_identifier.
    let from_token_identifier = match &conversion_options.conversion_type {
        ConversionType::ToBitcoin {
            from_token_identifier,
        } => Some(from_token_identifier.clone()),
        ConversionType::FromBitcoin => request.prepare_response.token_identifier.clone(),
    };

    let (conversion_amount, approved_amount_in, uses_amount_in) = pre_send_conversion(
        amount,
        request.prepare_response.conversion_estimate.as_ref(),
    )?;
    let held_sats = checked_held_sats(sdk, request, uses_amount_in).await?;

    match &request.prepare_response.payment_method {
        SendPaymentMethod::SparkAddress { address, .. } => {
            let (response, purpose) = send::spark_address::convert_token(
                sdk,
                conversion_options,
                address,
                conversion_amount,
                approved_amount_in,
                from_token_identifier.as_ref(),
            )
            .await?;
            Ok((response, purpose, uses_amount_in))
        }
        SendPaymentMethod::SparkInvoice {
            spark_invoice_details,
            ..
        } => {
            let (response, purpose) = send::spark_invoice::convert_token(
                sdk,
                conversion_options,
                spark_invoice_details,
                conversion_amount,
                approved_amount_in,
                from_token_identifier.as_ref(),
            )
            .await?;
            Ok((response, purpose, uses_amount_in))
        }
        SendPaymentMethod::Bolt11Invoice {
            spark_transfer_fee_sats,
            lightning_fee_sats,
            invoice_details,
            ..
        } => {
            let (response, purpose) = send::bolt11::convert_token(
                sdk,
                conversion_options,
                invoice_details,
                *spark_transfer_fee_sats,
                *lightning_fee_sats,
                request,
                from_token_identifier.as_ref(),
                conversion_amount,
                held_sats,
                approved_amount_in,
            )
            .await?;
            Ok((response, purpose, uses_amount_in))
        }
        SendPaymentMethod::BitcoinAddress { address, fee_quote } => {
            let (response, purpose) = send::bitcoin_address::convert_token(
                sdk,
                conversion_options,
                address,
                fee_quote,
                request,
                from_token_identifier.as_ref(),
                conversion_amount,
                approved_amount_in,
            )
            .await?;
            Ok((response, purpose, uses_amount_in))
        }
        SendPaymentMethod::CrossChainAddress { .. } => {
            let (response, purpose) = send::cross_chain::convert_token(
                sdk,
                conversion_options,
                &request.prepare_response.payment_method,
                from_token_identifier.as_ref(),
                conversion_amount,
                approved_amount_in,
            )
            .await?;
            Ok((response, purpose, uses_amount_in))
        }
    }
}

/// The [`held_sats`] of an `AmountIn` send, refusing it when they left the
/// balance after prepare. Runs before the conversion, which cannot be undone.
async fn checked_held_sats(
    sdk: &BreezSdk,
    request: &SendPaymentRequest,
    uses_amount_in: bool,
) -> Result<u128, SdkError> {
    if !uses_amount_in {
        return Ok(0);
    }
    let held = held_sats(
        request.prepare_response.amount,
        request.prepare_response.conversion_estimate.as_ref(),
    );
    if held > 0 {
        ensure_held_sats_remain(held, sdk.spark_wallet.get_balance().await?)?;
    }
    Ok(held)
}

/// The token a send-with-conversion swaps against, whichever direction it runs.
fn conversion_token_identifier(
    conversion_options: &ConversionOptions,
    request: &SendPaymentRequest,
) -> Option<String> {
    match &conversion_options.conversion_type {
        ConversionType::ToBitcoin {
            from_token_identifier,
        } => Some(from_token_identifier.clone()),
        ConversionType::FromBitcoin => request.prepare_response.token_identifier.clone(),
    }
}

/// Waits for conversion to complete, then sends the actual payment.
///
/// For self-transfers, returns immediately after conversion completes.
/// For ongoing payments, sends the actual payment and links any remaining children.
/// For `AmountIn` conversions, computes `amount_override = converted_sats + sats_change`
/// where `sats_change` is the difference between the prepare amount and the estimated
/// conversion output (representing any existing sat balance included at prepare time).
/// If `caller_amount_override` is provided (e.g. from the LNURL flow which handles
/// its own fee logic), it takes precedence over the computed override.
#[expect(
    clippy::too_many_arguments,
    reason = "a finished conversion and the send it pays for"
)]
async fn complete_conversion_and_send(
    sdk: &BreezSdk,
    conversion_options: &ConversionOptions,
    conversion_response: &TokenConversionResponse,
    conversion_purpose: &ConversionPurpose,
    request: &SendPaymentRequest,
    uses_amount_in: bool,
    caller_amount_override: Option<u64>,
    suppress_payment_event: &mut bool,
) -> Result<SendPaymentResponse, SdkError> {
    // Wait for the received conversion payment to complete
    let payment = sdk
        .wait_for_incoming_payment(
            WaitForPaymentIdentifier::PaymentId(conversion_response.received_payment_id.clone()),
            conversion_options
                .completion_timeout_secs
                .unwrap_or(DEFAULT_CONVERSION_TIMEOUT_SECS),
        )
        .await
        .map_err(|e| {
            SdkError::Generic(format!("Timeout waiting for conversion to complete: {e}"))
        })?;
    check_conversion_delivery(
        &payment,
        conversion_response.delivery_invoice.as_deref(),
        &conversion_options.conversion_type,
    )?;

    // For self-transfers, suppress the event and return the received leg with
    // its conversion details
    if *conversion_purpose == ConversionPurpose::SelfTransfer {
        *suppress_payment_event = true;
        // The conversion has run, so failing to derive its details degrades the
        // response rather than failing the send, which a caller could retry.
        let payment = match get_payment_with_conversion_details(
            payment.id.clone(),
            sdk.storage.clone(),
        )
        .await
        {
            Ok(payment) => payment,
            Err(e) => {
                tracing::warn!(
                    "Failed to derive conversion details for payment {}: {e:?}",
                    payment.id
                );
                payment
            }
        };
        return Ok(SendPaymentResponse { payment });
    }

    // Determine the amount to use for the actual send (see compute_amount_override
    // for the caller-override / AmountIn / MinAmountOut logic). The fallible
    // u128→u64 conversions are only needed (and only performed) on the AmountIn
    // path with no caller override, matching the original short-circuit.
    let (converted_sats, estimated_conversion_out) =
        if caller_amount_override.is_none() && uses_amount_in {
            let converted_sats: u64 = payment
                .amount
                .try_into()
                .map_err(|_| SdkError::Generic("Converted sats too large for u64".to_string()))?;
            let estimated_conversion_out: u64 = request
                .prepare_response
                .conversion_estimate
                .as_ref()
                .map_or(0, |e| e.amount_out)
                .try_into()
                .map_err(|_| SdkError::Generic("Estimated sats too large for u64".to_string()))?;
            (converted_sats, estimated_conversion_out)
        } else {
            (0, 0)
        };
    let amount_override = compute_amount_override(
        caller_amount_override,
        uses_amount_in,
        request.prepare_response.amount,
        estimated_conversion_out,
        converted_sats,
    );
    tracing::trace!(
        ?amount_override,
        uses_amount_in,
        converted_sats,
        estimated_conversion_out,
        prepared_amount = request.prepare_response.amount,
        fee_policy = ?request.prepare_response.fee_policy,
        "complete_conversion_and_send: computed amount_override"
    );

    // Now send the actual payment
    let response = Box::pin(send::send_internal(sdk, request, amount_override)).await?;

    Ok(record_conversion_send(&sdk.storage, conversion_response, response).await)
}

/// Links the conversion to the send it paid for and returns the send with its
/// conversion details. The payment has gone out, so a storage failure degrades
/// the response rather than failing the send, which a caller could retry and
/// pay twice.
async fn record_conversion_send(
    storage: &Arc<dyn Storage>,
    conversion_response: &TokenConversionResponse,
    response: SendPaymentResponse,
) -> SendPaymentResponse {
    link_conversion_to_send(storage, conversion_response, &response.payment.id).await;
    match get_payment_with_conversion_details(response.payment.id.clone(), Arc::clone(storage))
        .await
    {
        Ok(payment) => SendPaymentResponse { payment },
        Err(e) => {
            tracing::warn!(
                "Failed to derive conversion details for payment {}: {e:?}",
                response.payment.id
            );
            response
        }
    }
}

/// Links both conversion legs to the send they paid for and marks the send's
/// conversion completed. A failure is logged, not returned, and stops the
/// writes after it: a send marked completed with one leg linked would pair
/// itself with that leg as the conversion.
async fn link_conversion_to_send(
    storage: &Arc<dyn Storage>,
    conversion_response: &TokenConversionResponse,
    send_payment_id: &str,
) {
    let child = PaymentMetadata {
        parent_payment_id: Some(send_payment_id.to_string()),
        ..Default::default()
    };
    let metadata = [
        (conversion_response.sent_payment_id.clone(), child.clone()),
        (conversion_response.received_payment_id.clone(), child),
        (
            send_payment_id.to_string(),
            PaymentMetadata {
                conversion_status: Some(ConversionStatus::Completed),
                ..Default::default()
            },
        ),
    ];
    for (payment_id, metadata) in metadata {
        if let Err(e) = storage
            .insert_payment_metadata(payment_id.clone(), metadata)
            .await
        {
            tracing::warn!("Failed to store conversion metadata for payment {payment_id}: {e:?}");
            return;
        }
    }
}

/// Refuses a payment that is not the completed delivery of this conversion.
///
/// Orchestra names the delivery, and the send that follows pays out its amount.
/// Only the delivery can pay the invoice created for the conversion, so a match
/// means the amount came in for this send.
fn check_conversion_delivery(
    payment: &Payment,
    delivery_invoice: Option<&str>,
    conversion_type: &ConversionType,
) -> Result<(), SdkError> {
    let paid_invoice = match (conversion_type, &payment.details) {
        (
            ConversionType::ToBitcoin { .. },
            Some(PaymentDetails::Spark {
                invoice_details, ..
            }),
        )
        | (
            ConversionType::FromBitcoin,
            Some(PaymentDetails::Token {
                invoice_details, ..
            }),
        ) => invoice_details.as_ref().map(|i| i.invoice.as_str()),
        _ => None,
    };
    if paid_invoice.is_some()
        && paid_invoice == delivery_invoice
        && payment.payment_type == PaymentType::Receive
        && payment.status == PaymentStatus::Completed
    {
        return Ok(());
    }
    Err(SdkError::Generic(format!(
        "The conversion was paid for, but {} is not its completed delivery, so the payment was not sent. Check the balance before trying again.",
        payment.id
    )))
}

/// The conversion to run at send time, the input approved for it, and whether
/// it is `AmountIn`.
///
/// `AmountIn` runs the prepared input itself. `MinAmountOut` derives its input
/// again from the pool's current terms, so it is held to the prepared one.
fn pre_send_conversion(
    amount: u128,
    conversion_estimate: Option<&ConversionEstimate>,
) -> Result<(ConversionAmount, Option<u128>, bool), SdkError> {
    let estimate = conversion_estimate.ok_or(SdkError::InvalidInput(
        "Conversion estimate required for token conversion".to_string(),
    ))?;
    // AmountIn vs MinAmountOut at convert time (see uses_amount_in for the invariant).
    if uses_amount_in(amount, Some(estimate)) {
        Ok((ConversionAmount::AmountIn(estimate.amount_in), None, true))
    } else {
        Ok((
            ConversionAmount::MinAmountOut(amount),
            Some(estimate.amount_in),
            false,
        ))
    }
}

/// Returns whether the conversion options request a token→sats conversion.
///
/// Used by [`is_token_denominated`] for routing decisions, and by per-type
/// prepare paths that need to know whether the destination sats will be
/// produced by a conversion (so leaf selection should be skipped at fee-quote
/// time — see `prepare/bitcoin_address.rs`).
pub(super) fn is_to_bitcoin(conversion_options: Option<&ConversionOptions>) -> bool {
    matches!(
        conversion_options,
        Some(ConversionOptions {
            conversion_type: ConversionType::ToBitcoin { .. },
            ..
        })
    )
}

/// Returns the `ConversionPurpose` for a Spark-rail send: `SelfTransfer` when
/// the destination is our own identity (the conversion stays in-wallet),
/// otherwise an `OngoingPayment` toward the destination's payment request.
pub(super) fn conversion_purpose_for_identity(
    own_identity_pubkey: &str,
    target_identity_pubkey: &str,
    payment_request: String,
) -> ConversionPurpose {
    if target_identity_pubkey == own_identity_pubkey {
        ConversionPurpose::SelfTransfer
    } else {
        ConversionPurpose::OngoingPayment { payment_request }
    }
}

/// Returns the `token_identifier` to surface on a prepare response.
///
/// For `ToBitcoin` conversions the prepared output is sats, so the response
/// reflects the output denomination by clearing the (input) token identifier.
/// Otherwise the input token identifier is preserved.
pub(super) fn response_token_identifier(
    conversion_estimate: Option<&ConversionEstimate>,
    input_token_identifier: Option<String>,
) -> Option<String> {
    let is_to_bitcoin = matches!(
        conversion_estimate,
        Some(ConversionEstimate {
            options: ConversionOptions {
                conversion_type: ConversionType::ToBitcoin { .. },
                ..
            },
            ..
        })
    );
    if is_to_bitcoin {
        None
    } else {
        input_token_identifier
    }
}

/// Returns whether the request is token-denominated: the user supplied an
/// `amount` (in token base units), declared the source token via
/// `token_identifier`, and the conversion is `ToBitcoin`.
///
/// Used at the top of each per-type prepare to branch between the token-denominated
/// and sats-denominated paths explicitly, instead of probing further down. When
/// `token_identifier` is unset, the user's `amount` is in sats and the conversion
/// (if any) just sources the sats — that's the sats-denominated path.
pub(super) fn is_token_denominated(
    amount: Option<u128>,
    conversion_options: Option<&ConversionOptions>,
    token_identifier: Option<&String>,
) -> bool {
    amount.is_some() && token_identifier.is_some() && is_to_bitcoin(conversion_options)
}

/// Returns whether the prepare used `AmountIn` (user specified the token amount)
/// rather than `MinAmountOut` (user specified sats).
///
/// At prepare time the `AmountIn` path derives `amount` from `estimate.amount_out`
/// (plus any existing sat balance), so `amount >= amount_out`. The `MinAmountOut`
/// path guarantees `amount_out >= amount`. Only a `ToBitcoin` estimate can be
/// `AmountIn`: a `FromBitcoin` one is rounded to the token's cent, so its
/// `amount_out` can equal `amount`. With no estimate the send isn't a conversion.
pub(in crate::sdk) fn uses_amount_in(
    amount: u128,
    conversion_estimate: Option<&ConversionEstimate>,
) -> bool {
    conversion_estimate.is_some_and(|e| {
        matches!(e.options.conversion_type, ConversionType::ToBitcoin { .. })
            && amount >= e.amount_out
    })
}

/// The sats a send-all prepare added to the conversion's estimated output. Zero
/// for an `AmountIn` send that isn't a send-all.
fn held_sats(prepared_amount: u128, conversion_estimate: Option<&ConversionEstimate>) -> u128 {
    conversion_estimate.map_or(0, |e| prepared_amount.saturating_sub(e.amount_out))
}

fn ensure_held_sats_remain(held_sats: u128, balance_sats: u64) -> Result<(), SdkError> {
    if u128::from(balance_sats) < held_sats {
        return Err(SdkError::InsufficientFunds {
            token_identifier: None,
        });
    }
    Ok(())
}

/// Computes the amount override for the actual send after a token conversion.
///
/// - A caller-provided override (e.g. the LNURL flow, which runs its own fee
///   logic) takes precedence.
/// - For `AmountIn` conversions the prepare amount bundled the estimated
///   conversion output plus any existing sat balance (`sats_change`); at send
///   time we use the *actual* converted sats plus that change, honoring the
///   prepare estimate while accounting for slippage. This unifies send-all
///   (`sats_change > 0`) and non-send-all (`sats_change == 0`).
/// - For `MinAmountOut` conversions the conversion guarantees ≥ the requested
///   sats, so no override is needed — send exactly the prepared amount.
fn compute_amount_override(
    caller_override: Option<u64>,
    uses_amount_in: bool,
    prepared_amount: u128,
    estimated_out: u64,
    converted_sats: u64,
) -> Option<u64> {
    if let Some(override_amount) = caller_override {
        return Some(override_amount);
    }
    if !uses_amount_in {
        return None;
    }
    let sats_change =
        u64::try_from(prepared_amount).map_or(0, |amount| amount.saturating_sub(estimated_out));
    Some(converted_sats.saturating_add(sats_change))
}

#[cfg(test)]
mod tests;
