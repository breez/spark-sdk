use breez_sdk_common::lnurl::{
    error::LnurlError,
    pay::{CallbackResponse, ValidatedCallbackResponse, validate_lnurl_pay},
};
use tracing::{info, warn};
use utils::amount::sat_to_msat;

use crate::{
    ConversionEstimate, ConversionPurpose, ConversionType, FeePolicy, InputType, LnurlPayContext,
    LnurlPayInfo, LnurlPayRequest, LnurlPayRequestDetails, LnurlPayResponse,
    PrepareLnurlPayRequest, PrepareLnurlPayResponse, PublishSignedLnurlPayResponse,
    SendPaymentMethod, SignedTransferPackage, SuccessAction, TransferTarget,
    UnsignedTransferPackage,
    error::SdkError,
    events::SdkEvent,
    models::{PrepareSendPaymentResponse, SendPaymentRequest},
    persist::{ObjectCacheRepository, PaymentMetadata},
    sdk::{
        BreezSdk,
        helpers::process_success_action,
        payments::{client_signing, conversion, send, validation},
    },
    utils::fees,
};

/// Validates an LNURL pay request and returns the (possibly upgraded) fee policy.
///
/// Synchronous, input-only checks. Async checks (LNURL min/max sendable, post-conversion
/// dust, converter availability) stay in the prepare flow.
fn validate_request(request: &PrepareLnurlPayRequest) -> Result<(), SdkError> {
    validation::validate_amount(Some(request.amount))?;
    validation::validate_fee_policy_for_conversion(
        request.fee_policy,
        request.conversion_options.as_ref(),
    )?;

    // Token-denominated LNURL pay (`token_identifier` set) requires
    // `FeesIncluded`: the conversion output is the only sat budget, so fees
    // must come out of it.
    if request.token_identifier.is_some() && request.fee_policy != Some(FeePolicy::FeesIncluded) {
        return Err(SdkError::InvalidInput(
            "Token conversion with token_identifier requires FeesIncluded fee policy".to_string(),
        ));
    }

    Ok(())
}

pub(super) async fn prepare(
    sdk: &BreezSdk,
    request: PrepareLnurlPayRequest,
) -> Result<PrepareLnurlPayResponse, SdkError> {
    validate_request(&request)?;
    let fee_policy = request.fee_policy.unwrap_or_default();

    // Only run the token-conversion estimator when a ToBitcoin conversion is
    // actually configured. Otherwise the request is plain sats and the user's
    // amount passes through with no estimate attached.
    let (estimated_sats, conversion_estimate) = match request.conversion_options.as_ref() {
        Some(opts) if matches!(opts.conversion_type, ConversionType::ToBitcoin { .. }) => {
            conversion::estimate_sats_from_token_conversion(
                sdk,
                opts,
                &ConversionPurpose::OngoingPayment {
                    payment_request: request.pay_request.url.clone(),
                },
                request.token_identifier.as_ref(),
                request.amount,
                fee_policy,
            )
            .await?
        }
        _ => (request.amount, None),
    };

    // If the user is denominating in tokens (`token_identifier` set), the
    // conversion must be available — otherwise the request.amount (in token
    // units) would be silently treated as sats by the sats branch below.
    if request.token_identifier.is_some() && conversion_estimate.is_none() {
        return Err(SdkError::InvalidInput(
            "Token conversion is not available for the requested token and amount".to_string(),
        ));
    }
    // `amount` switches from token base units to sats post-conversion.
    // `fee_policy` is already validated; for token-denominated requests it's
    // guaranteed `FeesIncluded` by `validate_request`.
    let amount = estimated_sats;

    // FeesIncluded uses the double-query approach
    if fee_policy == FeePolicy::FeesIncluded {
        let amount_sats: u64 = amount
            .try_into()
            .map_err(|_| SdkError::InvalidInput("Amount too large for LNURL".to_string()))?;
        return prepare_fees_included(sdk, request, amount_sats, conversion_estimate).await;
    }

    // Regular send (no FeesIncluded, no conversion)
    let amount_sats: u64 = amount
        .try_into()
        .map_err(|_| SdkError::InvalidInput("Amount too large for LNURL".to_string()))?;

    let success_data = query_lnurl_invoice(sdk, &request, sat_to_msat(amount_sats)).await?;

    let prepare_response = sdk
        .prepare_send_payment(crate::PrepareSendPaymentRequest {
            payment_request: crate::PaymentRequest::Input {
                input: success_data.pr,
            },
            amount: Some(u128::from(amount_sats)),
            token_identifier: request.token_identifier.clone(),
            conversion_options: request.conversion_options.clone(),
            fee_policy: None,
        })
        .await?;

    let SendPaymentMethod::Bolt11Invoice {
        invoice_details,
        lightning_fee_sats,
        ..
    } = prepare_response.payment_method
    else {
        return Err(SdkError::Generic(
            "Expected Bolt11Invoice payment method".to_string(),
        ));
    };

    Ok(PrepareLnurlPayResponse {
        amount_sats,
        comment: request.comment,
        pay_request: request.pay_request,
        invoice_details,
        fee_sats: lightning_fee_sats,
        success_action: success_data.success_action.map(From::from),
        conversion_estimate: prepare_response.conversion_estimate,
        fee_policy,
    })
}

/// Prepares an LNURL pay `FeesIncluded` operation using a double-query approach.
///
/// This method:
/// 1. Validates amount doesn't exceed LNURL `max_sendable`
/// 2. First query: gets invoice for full amount to estimate fees
/// 3. Calculates actual send amount (amount - estimated fee)
/// 4. Second query: gets invoice for actual amount
/// 5. Returns the prepare response with the second invoice
async fn prepare_fees_included(
    sdk: &BreezSdk,
    request: PrepareLnurlPayRequest,
    amount_sats: u64,
    conversion_estimate: Option<ConversionEstimate>,
) -> Result<PrepareLnurlPayResponse, SdkError> {
    // 1. Validate amount is within LNURL limits
    let min_sendable_sats = fees::check_lnurl_sendable_range(
        amount_sats,
        request.pay_request.min_sendable,
        request.pay_request.max_sendable,
    )?;

    // 2. First query: get invoice for full amount to estimate fees.
    // Note: we don't intend to pay this invoice, it's only for fee estimation.
    let first_data = query_lnurl_invoice(sdk, &request, sat_to_msat(amount_sats)).await?;

    // 3. Get fee estimate for first invoice
    let first_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(&first_data.pr, None)
        .await?;

    // 4. Calculate actual send amount (amount - fee)
    let actual_amount =
        fees::lnurl_fees_included_invoice_amount(amount_sats, first_fee, min_sendable_sats)?;

    // 5. Second query: get invoice for actual amount (back-to-back, no delay).
    let success_data = query_lnurl_invoice(sdk, &request, sat_to_msat(actual_amount)).await?;

    // 6. Get actual fee for the smaller invoice
    let actual_fee = sdk
        .spark_wallet
        .fetch_lightning_send_fee_estimate(&success_data.pr, None)
        .await?;

    fees::check_lnurl_fee_not_increased(first_fee, actual_fee)?;

    // Parse the invoice to get details
    let parsed = sdk.parse(&success_data.pr).await?;
    let InputType::Bolt11Invoice(invoice_details) = parsed else {
        return Err(SdkError::Generic(
            "Expected Bolt11 invoice from LNURL".to_string(),
        ));
    };

    info!(
        "LNURL FeesIncluded prepared: amount={amount_sats}, receiver_amount={actual_amount}, fee={first_fee}"
    );

    Ok(PrepareLnurlPayResponse {
        amount_sats,
        comment: request.comment,
        pay_request: request.pay_request,
        invoice_details,
        fee_sats: first_fee,
        success_action: success_data.success_action.map(From::from),
        conversion_estimate,
        fee_policy: FeePolicy::FeesIncluded,
    })
}

#[allow(clippy::too_many_lines)]
pub(super) async fn send(
    sdk: &BreezSdk,
    request: LnurlPayRequest,
) -> Result<LnurlPayResponse, SdkError> {
    sdk.maybe_ensure_spark_private_mode_initialized().await?;

    let is_fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;

    // For FeesIncluded, extract amount from the invoice (set during prepare)
    let receiver_amount_sats = fees::lnurl_receiver_amount_sats(
        request.prepare_response.fee_policy,
        request.prepare_response.invoice_details.amount_msat,
        request.prepare_response.amount_sats,
    )?;

    // Calculate amount override for FeesIncluded operations
    let amount_override = if is_fees_included {
        // Re-estimate current fee for the invoice
        let current_fee = sdk
            .spark_wallet
            .fetch_lightning_send_fee_estimate(
                &request.prepare_response.invoice_details.invoice.bolt11,
                None,
            )
            .await?;

        // fees_included_fee = first_fee (from prepare), which is the total we need to pay in fees
        let fees_included_fee = request.prepare_response.fee_sats;

        // Reconcile the prepare-time fee against the re-estimated fee, overpaying
        // by the difference to respect the prepared amount.
        let overpayment = fees::fee_overpayment(fees_included_fee, current_fee)?;

        if overpayment > 0 {
            tracing::info!(
                overpayment_sats = overpayment,
                fees_included_fee_sats = fees_included_fee,
                current_fee_sats = current_fee,
                "FeesIncluded fee overpayment applied"
            );
        }
        Some(receiver_amount_sats.saturating_add(overpayment))
    } else {
        None
    };

    // For conversions, use FeesIncluded so the send path deducts fees from
    // the post-conversion balance. For non-conversion FeesIncluded, the LNURL
    // flow handles fees via invoice sizing and amount_override.
    let has_conversion = request.prepare_response.conversion_estimate.is_some();
    let internal_fee_policy = if is_fees_included && has_conversion {
        FeePolicy::FeesIncluded
    } else {
        FeePolicy::FeesExcluded
    };

    // Kept for the case where the send's outcome is unknown, see below.
    let unknown_outcome_keys = lnurl_metadata_keys(&request);
    let unknown_outcome_metadata = lnurl_pay_metadata(
        request.prepare_response.pay_request.clone(),
        request.prepare_response.comment.clone(),
        request.prepare_response.success_action.clone(),
        None,
    );

    let send_result = Box::pin(send::orchestrate_send(
        sdk,
        SendPaymentRequest {
            prepare_response: PrepareSendPaymentResponse {
                payment_method: SendPaymentMethod::Bolt11Invoice {
                    invoice_details: request.prepare_response.invoice_details,
                    spark_transfer_fee_sats: None,
                    lightning_fee_sats: request.prepare_response.fee_sats,
                },
                // For conversions, use the prepare's total amount (before fee
                // deduction) so the sats_change logic in complete_conversion_and_send
                // correctly computes the post-conversion amount override.
                // For non-conversions, use the invoice amount.
                amount: if has_conversion {
                    u128::from(request.prepare_response.amount_sats)
                } else {
                    u128::from(receiver_amount_sats)
                },
                // LNURL always sends sats — token_identifier is None on the
                // internal PrepareSendPaymentResponse even when a conversion
                // is present (the token info is in conversion_estimate).
                token_identifier: None,
                conversion_estimate: request.prepare_response.conversion_estimate,
                fee_policy: internal_fee_policy,
            },
            options: None,
            idempotency_key: request.idempotency_key,
        },
        true,
        // For conversions, don't pass amount_override — let
        // complete_conversion_and_send compute it from sats_change.
        // For non-conversions, use the LNURL-computed override.
        if has_conversion {
            None
        } else {
            amount_override
        },
    ))
    .await;

    let payment = match send_result {
        Ok(response) => response.payment,
        // A network error leaves the outcome unknown: the payment may still go
        // through and only turn up in a later sync. Cache the LNURL metadata so
        // that sync attaches it, and the payment keeps its Lightning address
        // and comment.
        Err(e @ SdkError::NetworkError(_)) => {
            cache_lnurl_metadata(sdk, &unknown_outcome_keys, &unknown_outcome_metadata).await;
            return Err(e);
        }
        Err(e) => return Err(e),
    };

    // A retry with the same idempotency key can succeed after an earlier
    // attempt cached the metadata. Drop that copy, so a later sync can't
    // overwrite the final metadata with it.
    forget_cached_lnurl_metadata(sdk, &unknown_outcome_keys).await;

    finalize_lnurl_pay(
        sdk,
        payment,
        request.prepare_response.pay_request,
        request.prepare_response.comment,
        request.prepare_response.success_action,
        true,
    )
    .await
}

/// Builds the metadata stored for an LNURL pay. `processed_success_action` is
/// only known once the payment has its preimage.
fn lnurl_pay_metadata(
    pay_request: LnurlPayRequestDetails,
    comment: Option<String>,
    success_action: Option<SuccessAction>,
    processed_success_action: Option<crate::SuccessActionProcessed>,
) -> PaymentMetadata {
    let lnurl_info = LnurlPayInfo {
        ln_address: pay_request.address,
        comment,
        domain: Some(pay_request.domain),
        metadata: Some(pay_request.metadata_str),
        processed_success_action,
        raw_success_action: success_action,
    };
    let lnurl_description = lnurl_info.extract_description();
    PaymentMetadata {
        lnurl_pay_info: Some(lnurl_info),
        lnurl_description,
        ..Default::default()
    }
}

/// The keys a later sync looks the payment up by: the invoice for a Lightning
/// payment, and the idempotency key (which is the payment id) for a payment
/// routed as a Spark transfer.
fn lnurl_metadata_keys(request: &LnurlPayRequest) -> Vec<String> {
    let mut keys = vec![
        request
            .prepare_response
            .invoice_details
            .invoice
            .bolt11
            .clone(),
    ];
    if let Some(key) = &request.idempotency_key {
        keys.push(key.clone());
    }
    keys
}

/// A failure to cache is logged: the send error is what the caller needs.
async fn cache_lnurl_metadata(sdk: &BreezSdk, keys: &[String], metadata: &PaymentMetadata) {
    let cache = ObjectCacheRepository::new(sdk.storage.clone());
    for key in keys {
        if let Err(e) = cache.save_payment_metadata(key, metadata).await {
            warn!("Failed to cache LNURL pay metadata after a network error: {e:?}");
        }
    }
}

async fn forget_cached_lnurl_metadata(sdk: &BreezSdk, keys: &[String]) {
    let cache = ObjectCacheRepository::new(sdk.storage.clone());
    for key in keys {
        if let Err(e) = cache.delete_payment_metadata(key).await {
            warn!("Failed to delete cached LNURL pay metadata: {e:?}");
        }
    }
}

async fn finalize_lnurl_pay(
    sdk: &BreezSdk,
    mut payment: crate::Payment,
    pay_request: LnurlPayRequestDetails,
    comment: Option<String>,
    success_action: Option<SuccessAction>,
    emit: bool,
) -> Result<LnurlPayResponse, SdkError> {
    let processed_success_action =
        process_success_action(&payment, success_action.clone().map(Into::into).as_ref())?;

    let metadata = lnurl_pay_metadata(
        pay_request,
        comment,
        success_action,
        processed_success_action.clone().map(From::from),
    );
    let (Some(lnurl_info), lnurl_description) = (
        metadata.lnurl_pay_info.clone(),
        metadata.lnurl_description.clone(),
    ) else {
        return Err(SdkError::Generic(
            "LNURL pay metadata is missing its pay info".to_string(),
        ));
    };

    match &mut payment.details {
        Some(crate::PaymentDetails::Lightning {
            lnurl_pay_info,
            description,
            ..
        }) => {
            *lnurl_pay_info = Some(lnurl_info);
            description.clone_from(&lnurl_description);
        }
        // When the LNURL server includes a Spark routing hint, the payment
        // is routed via Spark transfer. The Spark variant doesn't carry
        // lnurl fields, so we just persist the metadata separately below.
        Some(crate::PaymentDetails::Spark { .. }) => {}
        _ => {
            return Err(SdkError::Generic(
                "Expected Lightning or Spark payment details".to_string(),
            ));
        }
    }

    // Persist the metadata unconditionally: it is an idempotent upsert, so a
    // replay still heals a first attempt that crashed after the payment was
    // stored but before its LNURL metadata was persisted.
    sdk.storage
        .insert_payment_metadata(payment.id.clone(), metadata)
        .await?;

    // Only emit on a fresh send; a replay must not re-emit the success event.
    if emit {
        sdk.event_emitter
            .emit(&SdkEvent::from_payment(payment.clone()))
            .await;
    }
    Ok(LnurlPayResponse {
        payment,
        success_action: processed_success_action.map(From::from),
    })
}

pub(super) async fn build_package(
    sdk: &BreezSdk,
    prepare_response: &PrepareLnurlPayResponse,
) -> Result<UnsignedTransferPackage, SdkError> {
    if prepare_response.conversion_estimate.is_some() {
        return Err(SdkError::InvalidInput(
            "client signing is not supported for conversion sends".to_string(),
        ));
    }

    let receiver_amount_sats = fees::lnurl_receiver_amount_sats(
        prepare_response.fee_policy,
        prepare_response.invoice_details.amount_msat,
        prepare_response.amount_sats,
    )?;

    let internal = PrepareSendPaymentResponse {
        payment_method: SendPaymentMethod::Bolt11Invoice {
            invoice_details: prepare_response.invoice_details.clone(),
            spark_transfer_fee_sats: None,
            lightning_fee_sats: prepare_response.fee_sats,
        },
        amount: u128::from(receiver_amount_sats),
        token_identifier: None,
        conversion_estimate: None,
        fee_policy: prepare_response.fee_policy,
    };

    let mut package = client_signing::build_unsigned_transfer_package(sdk, &internal, None).await?;
    if let UnsignedTransferPackage::Transfer {
        target: TransferTarget::Lightning { lnurl_pay, .. },
        ..
    } = &mut package
    {
        *lnurl_pay = Some(LnurlPayContext {
            pay_request: prepare_response.pay_request.clone(),
            comment: prepare_response.comment.clone(),
            success_action: prepare_response.success_action.clone(),
        });
    }
    Ok(package)
}

pub(super) async fn publish_signed_package(
    sdk: &BreezSdk,
    signed_package: SignedTransferPackage,
) -> Result<PublishSignedLnurlPayResponse, SdkError> {
    let context = match &signed_package.unsigned {
        UnsignedTransferPackage::Transfer {
            target:
                TransferTarget::Lightning {
                    lnurl_pay: Some(context),
                    ..
                },
            ..
        } => Some(context.clone()),
        UnsignedTransferPackage::Swap { .. } => None,
        _ => {
            return Err(SdkError::InvalidInput(
                "package does not carry LNURL pay context; \
                 use publish_signed_transfer_package"
                    .to_string(),
            ));
        }
    };

    let (payments, fresh_send) = match send::publish_signed_package(sdk, &signed_package).await? {
        send::PublishOutcome::SwapCompleted => {
            return Ok(PublishSignedLnurlPayResponse::SwapCompleted);
        }
        send::PublishOutcome::Sent(payments) => (payments, true),
        send::PublishOutcome::Replayed(payments) => (payments, false),
    };
    // An LNURL pay package is a lightning transfer, which pays a single payee.
    let [payment] = <[_; 1]>::try_from(payments).map_err(|payments: Vec<_>| {
        SdkError::Generic(format!(
            "LNURL pay package produced {} payments, expected one",
            payments.len()
        ))
    })?;
    let Some(context) = context else {
        return Err(SdkError::Generic(
            "swap package unexpectedly produced a payment".to_string(),
        ));
    };
    let response = finalize_lnurl_pay(
        sdk,
        payment,
        context.pay_request,
        context.comment,
        context.success_action,
        fresh_send,
    )
    .await?;
    Ok(PublishSignedLnurlPayResponse::PaymentSent { response })
}

/// Calls the LNURL pay endpoint for the given `amount_msat` and unwraps the
/// success branch into a `CallbackResponse`, mapping `EndpointError` into an
/// `SdkError`.
async fn query_lnurl_invoice(
    sdk: &BreezSdk,
    request: &PrepareLnurlPayRequest,
    amount_msat: u64,
) -> Result<CallbackResponse, SdkError> {
    let response = validate_lnurl_pay(
        sdk.lnurl_client.as_ref(),
        amount_msat,
        &request.comment,
        &request.pay_request.clone().into(),
        sdk.config.network.into(),
        request.validate_success_action_url,
        // DNS preflight of the callback host runs only when unproxied: with a
        // proxy the lookup would run outside it and leak hostnames.
        sdk.config.proxy.is_none(),
    )
    .await?;
    match response {
        ValidatedCallbackResponse::EndpointError { data } => {
            Err(LnurlError::EndpointError(data.reason).into())
        }
        ValidatedCallbackResponse::EndpointSuccess { data } => Ok(data),
    }
}

#[cfg(test)]
mod tests {
    use super::{lnurl_pay_metadata, validate_request};
    use crate::{
        ConversionOptions, ConversionType, FeePolicy, LnurlPayRequestDetails,
        PrepareLnurlPayRequest, error::SdkError,
    };
    use macros::test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn pay_request_details() -> LnurlPayRequestDetails {
        LnurlPayRequestDetails {
            callback: "https://example.com/callback".to_string(),
            min_sendable: 1_000,
            max_sendable: 100_000_000_000,
            metadata_str: "[]".to_string(),
            comment_allowed: 0,
            domain: "example.com".to_string(),
            url: "https://example.com".to_string(),
            address: None,
            allows_nostr: None,
            nostr_pubkey: None,
        }
    }

    fn request_with(
        amount: u128,
        token_identifier: Option<&str>,
        fee_policy: Option<FeePolicy>,
    ) -> PrepareLnurlPayRequest {
        PrepareLnurlPayRequest {
            amount,
            pay_request: pay_request_details(),
            comment: None,
            validate_success_action_url: None,
            token_identifier: token_identifier.map(String::from),
            conversion_options: None,
            fee_policy,
        }
    }

    fn to_bitcoin_options() -> ConversionOptions {
        ConversionOptions {
            conversion_type: ConversionType::ToBitcoin {
                from_token_identifier: "token123".to_string(),
            },
            max_slippage_bps: None,
            completion_timeout_secs: None,
        }
    }

    fn from_bitcoin_options() -> ConversionOptions {
        ConversionOptions {
            conversion_type: ConversionType::FromBitcoin,
            max_slippage_bps: None,
            completion_timeout_secs: None,
        }
    }

    // ---- Amount ----

    #[test_all]
    fn test_validate_lnurl_pay_amount_zero_rejected() {
        let request = request_with(0, None, None);
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("must be greater than 0"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_positive_amount_ok() {
        assert!(validate_request(&request_with(1_000, None, None)).is_ok());
    }

    // ---- FeesIncluded + FromBitcoin (shared rule) ----

    #[test_all]
    fn test_validate_lnurl_pay_fees_included_with_from_bitcoin_rejected() {
        let mut request = request_with(1_000, None, Some(FeePolicy::FeesIncluded));
        request.conversion_options = Some(from_bitcoin_options());
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("FeesIncluded cannot be combined with FromBitcoin"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_fees_included_with_to_bitcoin_ok() {
        let mut request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesIncluded));
        request.conversion_options = Some(to_bitcoin_options());
        assert!(validate_request(&request).is_ok());
    }

    // ---- Token-denominated requires FeesIncluded ----

    #[test_all]
    fn test_validate_lnurl_pay_token_identifier_with_fees_excluded_rejected() {
        let request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesExcluded));
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("requires FeesIncluded"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_token_identifier_with_default_fee_policy_rejected() {
        // None defaults to FeesExcluded, which is rejected for token-denominated.
        let request = request_with(1_000, Some("token123"), None);
        let result = validate_request(&request);
        assert!(result.is_err());
        if let Err(SdkError::InvalidInput(msg)) = result {
            assert!(msg.contains("requires FeesIncluded"));
        } else {
            panic!("Expected InvalidInput error");
        }
    }

    #[test_all]
    fn test_validate_lnurl_pay_token_identifier_with_fees_included_ok() {
        let request = request_with(1_000, Some("token123"), Some(FeePolicy::FeesIncluded));
        assert!(validate_request(&request).is_ok());
    }

    #[test_all]
    fn test_validate_lnurl_pay_no_token_identifier_no_fee_policy_ok() {
        // Plain LNURL pay (no token, no fee policy) — must work.
        assert!(validate_request(&request_with(1_000, None, None)).is_ok());
    }

    #[test_all]
    fn test_lnurl_pay_metadata_before_send_keeps_address_and_comment() {
        let mut details = pay_request_details();
        details.address = Some("alice@example.com".to_string());
        details.metadata_str = r#"[["text/plain","Pay alice"]]"#.to_string();

        let metadata = lnurl_pay_metadata(details, Some("thanks".to_string()), None, None);

        let info = metadata.lnurl_pay_info.expect("pay info is set");
        assert_eq!(info.ln_address.as_deref(), Some("alice@example.com"));
        assert_eq!(info.comment.as_deref(), Some("thanks"));
        assert_eq!(info.domain.as_deref(), Some("example.com"));
        assert!(info.processed_success_action.is_none());
        assert_eq!(metadata.lnurl_description.as_deref(), Some("Pay alice"));
    }
}
