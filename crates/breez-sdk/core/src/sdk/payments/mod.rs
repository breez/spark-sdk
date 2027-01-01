use spark_wallet::LightningReceivePayment;
use tracing::instrument;

use crate::{
    Bolt11InvoiceDescription, ClaimHtlcPaymentRequest, ClaimHtlcPaymentResponse,
    FetchConversionLimitsRequest, FetchConversionLimitsResponse, FetchHtlcPaymentsRequest,
    FetchHtlcPaymentsResponse, FetchLightningSendStatusRequest, FetchLightningSendStatusResponse,
    GetPaymentRequest, GetPaymentResponse, RefundPendingConversionsResponse,
    WaitForPaymentIdentifier,
    error::SdkError,
    models::{
        BuildUnsignedBatchPackageRequest, BuildUnsignedPullPackageRequest,
        BuildUnsignedTransferPackageRequest, ListPaymentsRequest, ListPaymentsResponse, Payment,
        PaymentRequest, PrepareSendBatchRequest, PrepareSendBatchResponse,
        PrepareSendPaymentRequest, PrepareSendPaymentResponse, PublishSignedPullPackageRequest,
        PublishSignedTransferPackageRequest, PublishSignedTransferPackageResponse,
        PullPaymentResponse, ReceivePaymentRequest, ReceivePaymentResponse, SendBatchRequest,
        SendBatchResponse, SendPaymentRequest, SendPaymentResponse, UnsignedTransferPackage,
    },
    utils::payments::get_payment_with_conversion_details,
};

use super::BreezSdk;

pub(in crate::sdk) mod client_signing;
pub(in crate::sdk) mod conversion;
mod htlc;
mod lightning_send_status;
mod polling;
pub(in crate::sdk) mod prepare;
pub(in crate::sdk) mod receive;
pub(in crate::sdk) mod send;
pub(in crate::sdk) mod validation;

#[macros::instance_span]
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
#[allow(clippy::needless_pass_by_value)]
impl BreezSdk {
    pub async fn receive_payment(
        &self,
        request: ReceivePaymentRequest,
    ) -> Result<ReceivePaymentResponse, SdkError> {
        receive::receive_payment(self, request).await
    }

    /// Claims an HTLC payment with its preimage.
    ///
    /// Set `min_amount_sats` to the least you expect to receive, after any partner
    /// fee. An HTLC that pays this wallet less is refused, and the preimage is not
    /// revealed.
    pub async fn claim_htlc_payment(
        &self,
        request: ClaimHtlcPaymentRequest,
    ) -> Result<ClaimHtlcPaymentResponse, SdkError> {
        htlc::claim_htlc_payment(self, request).await
    }

    /// Fetches the payments locked to a payment hash from the Spark operators, without reading
    /// the local payment history. Covers Spark HTLC payments and Lightning payments this wallet
    /// sent or received.
    pub async fn fetch_htlc_payments(
        &self,
        request: FetchHtlcPaymentsRequest,
    ) -> Result<FetchHtlcPaymentsResponse, SdkError> {
        htlc::fetch_htlc_payments(self, request).await
    }

    pub async fn prepare_send_payment(
        &self,
        request: PrepareSendPaymentRequest,
    ) -> Result<PrepareSendPaymentResponse, SdkError> {
        // Cross-chain has its own request type (no parse step required) — early-dispatch
        // before falling through to the generic `Input` path.
        if let PaymentRequest::CrossChain {
            ref address,
            ref route,
            max_slippage_bps,
            target_overpay_bps,
        } = request.payment_request
        {
            return prepare::cross_chain::prepare(
                self,
                address,
                route,
                request.amount,
                request.token_identifier.clone(),
                request.conversion_options.clone(),
                request.fee_policy.unwrap_or_default(),
                max_slippage_bps,
                target_overpay_bps,
            )
            .await;
        }
        prepare::prepare(self, request).await
    }

    #[instrument(
        level = "info",
        target = "breez_sdk_core::send_payment",
        skip_all,
        fields(payment_id = tracing::field::Empty),
    )]
    pub async fn send_payment(
        &self,
        request: SendPaymentRequest,
    ) -> Result<SendPaymentResponse, SdkError> {
        self.maybe_ensure_spark_private_mode_initialized().await?;
        if let Some(key) = request.idempotency_key.as_deref() {
            tracing::Span::current().record("payment_id", key);
        }
        Box::pin(send::orchestrate_send(self, request, false, None)).await
    }

    /// Prepares a send to several payees, all paid by one transaction.
    ///
    /// Each recipient is a Spark address or a Spark invoice, and one batch may
    /// span several tokens. The response resolves every invoice into the asset
    /// and amount it requests, and reports what the batch debits per asset.
    ///
    /// A batch pays tokens: sending sats to several payees at once is not
    /// supported yet, so a recipient that resolves to sats is rejected.
    ///
    /// A batch that pays a Spark invoice is limited to a single token: the
    /// operators reject a transaction that carries an invoice and pays more
    /// than one. Send those as one batch per token.
    pub async fn prepare_send_batch(
        &self,
        request: PrepareSendBatchRequest,
    ) -> Result<PrepareSendBatchResponse, SdkError> {
        prepare::batch::prepare(self, request).await
    }

    /// Sends the batch prepared by [`BreezSdk::prepare_send_batch`], returning
    /// one payment per recipient in recipient order.
    ///
    /// Retrying after a failure that leaves the outcome unknown may pay twice:
    /// a token transfer has no idempotency key, since the operator can only be
    /// asked about a transaction by a hash that is computed while broadcasting.
    /// Look for the batch with a `Token` payment details filter on the
    /// transaction hash before sending it again.
    #[instrument(level = "info", target = "breez_sdk_core::send_batch", skip_all)]
    pub async fn send_batch(
        &self,
        request: SendBatchRequest,
    ) -> Result<SendBatchResponse, SdkError> {
        self.maybe_ensure_spark_private_mode_initialized().await?;
        Box::pin(send::batch::send(self, request)).await
    }

    /// Builds the unsigned package for the batch prepared by
    /// [`BreezSdk::prepare_send_batch`], for signing outside the SDK.
    ///
    /// Publish the signed package with
    /// [`BreezSdk::publish_signed_transfer_package`], which returns every payment.
    pub async fn build_unsigned_batch_package(
        &self,
        request: BuildUnsignedBatchPackageRequest,
    ) -> Result<UnsignedTransferPackage, SdkError> {
        Box::pin(client_signing::build_unsigned_batch_package(
            self,
            &request.prepare_response,
        ))
        .await
    }

    pub async fn build_unsigned_transfer_package(
        &self,
        request: BuildUnsignedTransferPackageRequest,
    ) -> Result<UnsignedTransferPackage, SdkError> {
        Box::pin(client_signing::build_unsigned_transfer_package(
            self,
            &request.prepare_response,
            request.options.as_ref(),
        ))
        .await
    }

    /// Builds the package a client signs to approve a prepared pull.
    #[allow(clippy::unused_async)]
    pub async fn build_unsigned_pull_package(
        &self,
        request: BuildUnsignedPullPackageRequest,
    ) -> Result<UnsignedTransferPackage, SdkError> {
        client_signing::build_unsigned_pull_package(&request, self.config.network)
    }

    #[instrument(
        level = "info",
        target = "breez_sdk_core::publish_signed_transfer_package",
        skip_all
    )]
    pub async fn publish_signed_transfer_package(
        &self,
        request: PublishSignedTransferPackageRequest,
    ) -> Result<PublishSignedTransferPackageResponse, SdkError> {
        self.maybe_ensure_spark_private_mode_initialized().await?;
        Box::pin(send::publish_signed_transfer_package(
            self,
            &request.signed_package,
        ))
        .await
    }

    /// Broadcasts a pull signed by a client, returning the same result when the same package is published again.
    #[instrument(
        level = "info",
        target = "breez_sdk_core::publish_signed_pull_package",
        skip_all
    )]
    pub async fn publish_signed_pull_package(
        &self,
        request: PublishSignedPullPackageRequest,
    ) -> Result<PullPaymentResponse, SdkError> {
        self.maybe_ensure_spark_private_mode_initialized().await?;
        Box::pin(client_signing::publish_signed_pull_package(
            self,
            &request.signed_package,
        ))
        .await
    }

    pub async fn fetch_conversion_limits(
        &self,
        request: FetchConversionLimitsRequest,
    ) -> Result<FetchConversionLimitsResponse, SdkError> {
        self.token_converter
            .fetch_limits(&request)
            .await
            .map_err(Into::into)
    }

    /// Runs one pass over conversions that had not settled when their call
    /// returned, recording each as delivered or refunded once the provider has
    /// settled it, and returns how many were refunded, skipped or failed.
    ///
    /// The SDK runs this in the background. In server mode the host calls it.
    pub async fn refund_pending_conversions(
        &self,
    ) -> Result<RefundPendingConversionsResponse, SdkError> {
        self.token_converter
            .refund_pending(&self.event_emitter)
            .await
            .map_err(Into::into)
    }

    /// Lists payments from the storage with pagination
    ///
    /// This method provides direct access to the payment history stored in the database.
    /// It returns payments in reverse chronological order (newest first).
    ///
    /// # Arguments
    ///
    /// * `request` - Contains pagination parameters (offset and limit)
    ///
    /// # Returns
    ///
    /// * `Ok(ListPaymentsResponse)` - Contains the list of payments if successful
    /// * `Err(SdkError)` - If there was an error accessing the storage
    pub async fn list_payments(
        &self,
        request: ListPaymentsRequest,
    ) -> Result<ListPaymentsResponse, SdkError> {
        use crate::utils::conversions::extract_conversion_info;
        use crate::utils::payments::{apply_conversion_details, may_have_amm_children};

        let mut payments = self.storage.list_payments(request.into()).await?;

        let parent_ids: Vec<String> = payments
            .iter()
            .filter(|p| may_have_amm_children(p))
            .map(|p| p.id.clone())
            .collect();

        let related_payments_map = if parent_ids.is_empty() {
            std::collections::HashMap::default()
        } else {
            self.storage.get_payments_by_parent_ids(parent_ids).await?
        };

        for payment in &mut payments {
            let has_amm_children = may_have_amm_children(payment);
            let has_crosschain_info = extract_conversion_info(payment.details.clone())
                .is_some_and(|info| !matches!(info, crate::ConversionInfo::Amm { .. }));

            if !has_amm_children && !has_crosschain_info {
                continue;
            }

            let child_payments = if has_amm_children {
                related_payments_map.get(&payment.id).map(Vec::as_slice)
            } else {
                None
            };

            apply_conversion_details(payment, child_payments);
        }

        Ok(ListPaymentsResponse { payments })
    }

    pub async fn get_payment(
        &self,
        request: GetPaymentRequest,
    ) -> Result<GetPaymentResponse, SdkError> {
        let payment =
            get_payment_with_conversion_details(request.payment_id, self.storage.clone()).await?;

        Ok(GetPaymentResponse { payment })
    }

    /// Fetches the status of this wallet's Lightning payment of a Bolt11 invoice from the Spark
    /// operators, without reading the local payment history. A payment made by a direct Spark
    /// transfer to the invoice's Spark address is not covered.
    pub async fn fetch_lightning_send_status(
        &self,
        request: FetchLightningSendStatusRequest,
    ) -> Result<FetchLightningSendStatusResponse, SdkError> {
        lightning_send_status::fetch_lightning_send_status(self, request).await
    }
}

// Private payment methods
impl BreezSdk {
    pub(crate) async fn receive_bolt11_invoice_inner(
        &self,
        description: Bolt11InvoiceDescription,
        amount_sats: Option<u64>,
        expiry_secs: Option<u32>,
        payment_hash: Option<String>,
        receiver_identity_public_key: Option<String>,
        preimage: Option<String>,
    ) -> Result<LightningReceivePayment, SdkError> {
        // Unquoted: callers of this path need an invoice for exactly the
        // amount they name.
        receive::receive_bolt11_invoice_inner(
            self,
            description,
            amount_sats,
            expiry_secs,
            payment_hash,
            receiver_identity_public_key,
            preimage,
            None,
        )
        .await
    }

    pub(crate) async fn wait_for_incoming_payment(
        &self,
        identifier: WaitForPaymentIdentifier,
        completion_timeout_secs: u32,
    ) -> Result<Payment, SdkError> {
        polling::wait_for_incoming_payment(self, identifier, completion_timeout_secs).await
    }

    pub(crate) async fn finalize_payment(&self, payment: Payment) -> bool {
        polling::finalize_payment(self, payment).await
    }
}

/// A partner fee quote for paying `invoice` for `amount`, committing
/// `transfer_id` when set, or `None` when the send goes unquoted: the SSP prices
/// no partner fee, or this wallet is one the fee is paid to. A quote that can't
/// be had or doesn't check out fails, like the fee estimate it replaces.
pub(in crate::sdk) async fn send_fee_quote(
    sdk: &BreezSdk,
    invoice: &str,
    amount: spark_wallet::SendQuoteAmount,
    transfer_id: Option<&spark_wallet::TransferId>,
) -> Result<Option<spark_wallet::QuotedLightningSend>, crate::error::SdkError> {
    fee_bearing_quote(
        sdk.spark_wallet
            .fetch_lightning_send_quote(invoice, amount, transfer_id)
            .await,
    )
}

fn fee_bearing_quote(
    fetched: Result<spark_wallet::QuotedLightningSend, spark_wallet::SparkWalletError>,
) -> Result<Option<spark_wallet::QuotedLightningSend>, crate::error::SdkError> {
    match fetched {
        Ok(quote) if quote.carries_partner_fee() => Ok(Some(quote)),
        Ok(_) => {
            tracing::debug!("Sending without a fee quote: it carries no partner fee");
            Ok(None)
        }
        Err(spark_wallet::SparkWalletError::ServiceError(spark_wallet::ServiceError::Quote(
            spark_wallet::QuoteError::PaysSender,
        ))) => {
            tracing::debug!("Sending without a fee quote: this wallet is paid the partner fee");
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// What a send quote prices for a Lightning payment of `amount`: the total
/// spent when fees are included, otherwise the invoice's own amount or, on an
/// amountless invoice, the payment with the fees on top.
pub(in crate::sdk) fn send_quote_amount(
    invoice: &crate::Bolt11InvoiceDetails,
    fee_policy: crate::FeePolicy,
    amount: u128,
) -> Result<spark_wallet::SendQuoteAmount, crate::error::SdkError> {
    Ok(match (invoice.amount_msat, fee_policy) {
        (_, crate::FeePolicy::FeesIncluded) => {
            spark_wallet::SendQuoteAmount::Total(amount.try_into()?)
        }
        (Some(_), crate::FeePolicy::FeesExcluded) => spark_wallet::SendQuoteAmount::Invoice,
        (None, crate::FeePolicy::FeesExcluded) => {
            spark_wallet::SendQuoteAmount::Payment(amount.try_into()?)
        }
    })
}

#[cfg(test)]
mod tests;
