use std::str::FromStr;

use breez_sdk_common::lnurl::{
    error::LnurlError,
    pay::{CallbackResponse, ValidatedCallbackResponse, validate_lnurl_pay},
};
use spark_wallet::TransferId;
use tracing::info;
use utils::amount::sat_to_msat;

use crate::{
    ConversionEstimate, ConversionType, FeePolicy, InputType, LnurlPayContext, LnurlPayInfo,
    LnurlPayRequest, LnurlPayRequestDetails, LnurlPayResponse, PrepareLnurlPayRequest,
    PrepareLnurlPayResponse, PublishSignedLnurlPayResponse, SendPaymentMethod,
    SignedTransferPackage, SuccessAction, TransferTarget, UnsignedTransferPackage,
    error::SdkError,
    events::SdkEvent,
    models::{PrepareSendPaymentResponse, SendPaymentRequest},
    persist::{ObjectCacheRepository, PaymentMetadata},
    sdk::{
        BreezSdk, PendingLightningSend,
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

    fees::check_lnurl_invoice_fee(first_fee, actual_fee)?;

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
    // A retry of a payment that went through returns it before anything that
    // can fail, like a fee that changed since, or the app may prepare again
    // under a new key and pay twice.
    if let Some(idempotency_key) = &request.idempotency_key
        && let Ok(payment) = sdk.storage.get_payment_by_id(idempotency_key.clone()).await
    {
        return finalize_lnurl_pay(
            sdk,
            payment,
            request.prepare_response.pay_request,
            request.prepare_response.comment,
            request.prepare_response.success_action,
            false,
        )
        .await;
    }

    sdk.maybe_ensure_spark_private_mode_initialized().await?;

    let is_fees_included = request.prepare_response.fee_policy == FeePolicy::FeesIncluded;

    // For FeesIncluded, extract amount from the invoice (set during prepare)
    let receiver_amount_sats = fees::lnurl_receiver_amount_sats(
        request.prepare_response.fee_policy,
        request.prepare_response.invoice_details.amount_msat,
        request.prepare_response.amount_sats,
    )?;

    // Pays the invoice amount plus the part of the prepare-time fee the
    // re-estimated fee no longer needs, so the send spends the prepared amount.
    let amount_override = if !is_fees_included {
        None
    } else if let Some(amount) = in_flight_amount(sdk, request.idempotency_key.as_deref()).await {
        Some(amount)
    } else {
        Some(
            send::bolt11::receiver_amount_with_overpayment(
                sdk,
                &request.prepare_response.invoice_details.invoice.bolt11,
                receiver_amount_sats,
                request.prepare_response.fee_sats,
            )
            .await?,
        )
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
    let send_amount = conversion_send_amount(&request.prepare_response, receiver_amount_sats);

    let payment = Box::pin(send::orchestrate_send(
        sdk,
        SendPaymentRequest {
            prepare_response: PrepareSendPaymentResponse {
                payment_method: SendPaymentMethod::Bolt11Invoice {
                    invoice_details: request.prepare_response.invoice_details,
                    spark_transfer_fee_sats: None,
                    lightning_fee_sats: request.prepare_response.fee_sats,
                },
                amount: u128::from(send_amount),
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
    .await?
    .payment;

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

/// The amount an earlier send under this idempotency key committed, while it
/// is still pending. A retry resends it under the same transfer id, which the
/// SSP answers with that same send, so it skips the fee re-estimate that
/// could fail it.
async fn in_flight_amount(sdk: &BreezSdk, idempotency_key: Option<&str>) -> Option<u64> {
    let idempotency_key = idempotency_key?;
    let pending = ObjectCacheRepository::new(sdk.storage.clone())
        .fetch_pending_lightning_sends()
        .await
        .ok()?;
    pending_send_amount(&pending, idempotency_key)
}

fn pending_send_amount(pending: &[PendingLightningSend], idempotency_key: &str) -> Option<u64> {
    let transfer_id = TransferId::from_str(idempotency_key).ok()?.to_string();
    pending
        .iter()
        .find(|entry| entry.transfer_id == transfer_id)
        .and_then(|entry| entry.amount_sats)
}

/// The amount an LNURL send hands to the send flow. A conversion quoted for
/// a minimum output converts for that amount plus the fee, so it gets the
/// invoice amount and the fee is added once. A conversion run on its input
/// keeps the prepared amount, from which the send takes the fee.
fn conversion_send_amount(
    prepare_response: &PrepareLnurlPayResponse,
    receiver_amount_sats: u64,
) -> u64 {
    let Some(estimate) = prepare_response.conversion_estimate.as_ref() else {
        return receiver_amount_sats;
    };
    if conversion::uses_amount_in(u128::from(prepare_response.amount_sats), Some(estimate)) {
        prepare_response.amount_sats
    } else {
        receiver_amount_sats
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

    let lnurl_info = LnurlPayInfo {
        ln_address: pay_request.address,
        comment,
        domain: Some(pay_request.domain),
        metadata: Some(pay_request.metadata_str),
        processed_success_action: processed_success_action.clone().map(From::from),
        raw_success_action: success_action,
    };
    let lnurl_description = lnurl_info.extract_description();

    match &mut payment.details {
        Some(crate::PaymentDetails::Lightning {
            lnurl_pay_info,
            description,
            ..
        }) => {
            *lnurl_pay_info = Some(lnurl_info.clone());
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
        .insert_payment_metadata(
            payment.id.clone(),
            PaymentMetadata {
                lnurl_pay_info: Some(lnurl_info),
                lnurl_description,
                ..Default::default()
            },
        )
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
    use super::validate_request;
    use crate::{
        BitcoinNetwork, Bolt11Invoice, Bolt11InvoiceDetails, ConversionOptions, ConversionType,
        FeePolicy, LnurlPayRequestDetails, PaymentRequestSource, PrepareLnurlPayRequest,
        error::SdkError,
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

    const BOLT11: &str = "lnbc_test";

    fn invoice_details() -> Bolt11InvoiceDetails {
        Bolt11InvoiceDetails {
            amount_msat: Some(9_970_000),
            description: None,
            description_hash: None,
            expiry: 3_600,
            invoice: Bolt11Invoice {
                bolt11: BOLT11.to_string(),
                source: PaymentRequestSource {
                    bip_21_uri: None,
                    bip_353_address: None,
                },
            },
            min_final_cltv_expiry_delta: 18,
            network: BitcoinNetwork::Signet,
            payee_pubkey: "02aa".to_string(),
            payment_hash: "11".repeat(32),
            payment_secret: "33".repeat(32),
            routing_hints: Vec::new(),
            timestamp: 1_700_000_000,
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
    fn test_pending_send_amount_table() {
        use super::pending_send_amount;
        use crate::sdk::PendingLightningSend;

        const KEY: &str = "019b1f8e-5e0b-7b5c-9d43-2a1f3c4d5e6f";
        let entry = |transfer_id: &str, amount_sats| PendingLightningSend {
            transfer_id: transfer_id.to_string(),
            invoice: BOLT11.to_string(),
            amount_sats,
            displayed_amount: 9_970,
        };
        let other = "019b1f8e-5e0b-7b5c-9d43-ffffffffffff";
        // (case, pending, idempotency_key, expected)
        let cases = [
            (
                "pending under the key",
                vec![entry(KEY, Some(9_988))],
                KEY,
                Some(9_988),
            ),
            (
                "key in another case",
                vec![entry(KEY, Some(9_988))],
                "019B1F8E-5E0B-7B5C-9D43-2A1F3C4D5E6F",
                Some(9_988),
            ),
            (
                "among others",
                vec![entry(other, Some(1)), entry(KEY, Some(9_988))],
                KEY,
                Some(9_988),
            ),
            (
                "pending under another key",
                vec![entry(other, Some(1))],
                KEY,
                None,
            ),
            (
                "pending without an amount",
                vec![entry(KEY, None)],
                KEY,
                None,
            ),
            ("nothing pending", vec![], KEY, None),
            (
                "key not a transfer id",
                vec![entry(KEY, Some(9_988))],
                "retry-1",
                None,
            ),
        ];
        for (case, pending, key, expected) in cases {
            assert_eq!(pending_send_amount(&pending, key), expected, "{case}");
        }
    }

    #[test_all]
    fn test_conversion_send_amount_table() {
        use super::conversion_send_amount;
        use crate::{ConversionEstimate, PrepareLnurlPayResponse};

        let prepared = |amount_sats: u64, amount_out: Option<u128>| PrepareLnurlPayResponse {
            amount_sats,
            comment: None,
            pay_request: pay_request_details(),
            fee_sats: 30,
            invoice_details: invoice_details(),
            success_action: None,
            conversion_estimate: amount_out.map(|amount_out| ConversionEstimate {
                options: to_bitcoin_options(),
                amount_in: 1_000,
                amount_out,
                fee: 0,
                amount_adjustment: None,
            }),
            fee_policy: FeePolicy::FeesIncluded,
        };
        // (case, prepared_amount_sats, conversion_amount_out, receiver_amount_sats, expected)
        let cases = [
            ("no conversion", 10_000, None, 9_970, 9_970),
            // The send adds the fee to the invoice amount, so 9_970 + 30 is
            // converted, not 10_030.
            (
                "min amount out with slack",
                10_000,
                Some(10_005),
                9_970,
                9_970,
            ),
            (
                "min amount out, one sat of slack",
                10_000,
                Some(10_001),
                9_970,
                9_970,
            ),
            // Quoted exactly, as a token amount always is: the send takes
            // the fee out of what the conversion delivers.
            (
                "output equals prepared",
                10_000,
                Some(10_000),
                9_970,
                10_000,
            ),
            // Send all: the prepared amount adds the sat balance.
            ("send all", 12_000, Some(10_000), 11_970, 12_000),
        ];
        for (case, amount_sats, amount_out, receiver, expected) in cases {
            assert_eq!(
                conversion_send_amount(&prepared(amount_sats, amount_out), receiver),
                expected,
                "{case}"
            );
        }
    }

    /// A retry of a sent payment, on an SDK whose operators and SSP are
    /// unreachable, so anything that re-estimates the fee fails it.
    #[cfg(all(feature = "sqlite", not(target_family = "wasm")))]
    mod replay {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        use super::{BOLT11, invoice_details, pay_request_details};
        use crate::{
            EventListener, FeePolicy, LnurlPayRequest, Network, Payment, PaymentDetails,
            PaymentMethod, PaymentStatus, PaymentType, PrepareLnurlPayResponse, SdkEvent, Seed,
            SparkConfig, SparkHtlcDetails, SparkHtlcStatus, SparkSigningOperator, SparkSspConfig,
            default_server_config, sdk::BreezSdk, sdk_builder::SdkBuilder,
        };

        const PAYMENT_ID: &str = "019b1f8e-5e0b-7b5c-9d43-2a1f3c4d5e6f";

        struct PaymentEvents(Arc<AtomicUsize>);

        #[macros::async_trait]
        impl EventListener for PaymentEvents {
            async fn on_event(&self, event: SdkEvent) {
                if matches!(
                    event,
                    SdkEvent::PaymentSucceeded { .. }
                        | SdkEvent::PaymentPending { .. }
                        | SdkEvent::PaymentFailed { .. }
                ) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        async fn offline_sdk() -> BreezSdk {
            let identifier = format!("{:064x}", 1);
            let public_key = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
            let mut config = default_server_config(Network::Signet);
            config.spark_config = Some(SparkConfig {
                coordinator_identifier: identifier.clone(),
                threshold: 1,
                signing_operators: vec![SparkSigningOperator {
                    id: 0,
                    identifier,
                    address: "https://signet-operator.invalid".to_string(),
                    identity_public_key: public_key.to_string(),
                    ca_cert_pem: None,
                }],
                ssp_config: SparkSspConfig {
                    base_url: "https://signet-ssp.invalid".to_string(),
                    identity_public_key: public_key.to_string(),
                    schema_endpoint: None,
                },
                expected_withdraw_bond_sats: 10_000,
                expected_withdraw_relative_block_locktime: 1_000,
                max_token_transaction_inputs: None,
            });
            let seed = Seed::Mnemonic {
                mnemonic: "abandon abandon abandon abandon abandon abandon abandon abandon \
                           abandon abandon abandon about"
                    .to_string(),
                passphrase: None,
            };
            let storage_dir = std::env::temp_dir()
                .join(format!(
                    "breez-sdk-test-lnurl-replay-{}",
                    uuid::Uuid::new_v4()
                ))
                .to_string_lossy()
                .into_owned();
            SdkBuilder::new(config, seed)
                .with_rest_chain_service(
                    "https://signet-chain.invalid/api".to_string(),
                    crate::ChainApiType::Esplora,
                    None,
                )
                .with_default_storage(storage_dir)
                .build()
                .await
                .unwrap()
        }

        fn sent_payment() -> Payment {
            Payment {
                id: PAYMENT_ID.to_string(),
                payment_type: PaymentType::Send,
                status: PaymentStatus::Completed,
                amount: 9_970,
                fees: 30,
                timestamp: 1_700_000_000,
                method: PaymentMethod::Lightning,
                details: Some(PaymentDetails::Lightning {
                    description: None,
                    invoice: BOLT11.to_string(),
                    destination_pubkey: "02aa".to_string(),
                    htlc_details: SparkHtlcDetails {
                        payment_hash: "11".repeat(32),
                        preimage: Some("22".repeat(32)),
                        expiry_time: 0,
                        status: SparkHtlcStatus::PreimageShared,
                    },
                    lnurl_pay_info: None,
                    lnurl_withdraw_info: None,
                    lnurl_receive_metadata: None,
                    conversion_info: None,
                }),
                conversion_details: None,
            }
        }

        fn retry_request() -> LnurlPayRequest {
            LnurlPayRequest {
                prepare_response: PrepareLnurlPayResponse {
                    amount_sats: 10_000,
                    comment: Some("thanks".to_string()),
                    pay_request: pay_request_details(),
                    fee_sats: 30,
                    invoice_details: invoice_details(),
                    success_action: None,
                    conversion_estimate: None,
                    fee_policy: FeePolicy::FeesIncluded,
                },
                idempotency_key: Some(PAYMENT_ID.to_string()),
            }
        }

        #[tokio::test]
        async fn retry_of_a_sent_payment_returns_it_without_reaching_the_network() {
            let sdk = offline_sdk().await;
            sdk.storage
                .apply_payment_update(sent_payment())
                .await
                .unwrap();
            let events = Arc::new(AtomicUsize::new(0));
            sdk.add_event_listener(Box::new(PaymentEvents(events.clone())))
                .await;

            let response = super::super::send(&sdk, retry_request()).await.unwrap();

            assert_eq!(response.payment.id, PAYMENT_ID);
            assert_eq!(response.payment.amount, 9_970);
            let Some(PaymentDetails::Lightning { lnurl_pay_info, .. }) = response.payment.details
            else {
                panic!("expected lightning details");
            };
            let lnurl_pay_info = lnurl_pay_info.expect("lnurl pay info attached");
            assert_eq!(lnurl_pay_info.comment.as_deref(), Some("thanks"));
            assert_eq!(lnurl_pay_info.domain.as_deref(), Some("example.com"));
            assert_eq!(events.load(Ordering::SeqCst), 0, "a replay emits no event");
            sdk.disconnect().await.unwrap();
        }

        #[tokio::test]
        async fn send_under_a_new_key_still_re_estimates_the_fee() {
            let sdk = offline_sdk().await;
            let mut request = retry_request();
            request.idempotency_key = Some("019b1f8e-5e0b-7b5c-9d43-ffffffffffff".to_string());

            assert!(super::super::send(&sdk, request).await.is_err());
            sdk.disconnect().await.unwrap();
        }
    }
}
