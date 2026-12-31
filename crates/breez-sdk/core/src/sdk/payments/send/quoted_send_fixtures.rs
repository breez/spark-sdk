//! A send priced by a fee quote, on an SDK whose operators and SSP are
//! unreachable: only what the SDK stored about it can answer a resend.

use crate::{
    FeePolicy, LightningFeeQuote, Payment, PaymentMethod, PaymentStatus, PaymentType,
    PrepareSendPaymentResponse, SendPaymentMethod, SendPaymentOptions, SendPaymentRequest,
    sdk::{
        BreezSdk, PendingLightningSend,
        payments::prepare::test_helpers::create_test_bolt11_invoice, test_sdk::offline_sdk_in,
    },
};

/// The transfer the quote fixes, and so the id of its payment.
pub(in crate::sdk) const QUOTED: &str = "0197f9a0-0000-7000-8000-000000000002";

pub(in crate::sdk) async fn offline_sdk() -> BreezSdk {
    offline_sdk_in(
        std::env::temp_dir()
            .join(format!("breez-sdk-test-quoted-{}", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned(),
    )
    .await
}

/// A quote whose manifest holds its version and its transfer id alone, which is
/// all a resend reads of it.
pub(in crate::sdk) fn fee_quote() -> LightningFeeQuote {
    LightningFeeQuote {
        serialized_manifest: format!("08011224{}", hex::encode(QUOTED)),
        issuer_signature: "3044".to_string(),
        expires_at: 0,
        payment_msats: 1_000_000,
    }
}

/// An unkeyed send of a quoted prepare response, whose invoice Spark can pay too.
pub(in crate::sdk) fn quoted_request(prefer_spark: bool) -> SendPaymentRequest {
    let mut invoice_details = create_test_bolt11_invoice();
    invoice_details.amount_msat = Some(1_000_000);
    SendPaymentRequest {
        prepare_response: PrepareSendPaymentResponse {
            payment_method: SendPaymentMethod::Bolt11Invoice {
                invoice_details,
                spark_transfer_fee_sats: Some(0),
                lightning_fee_sats: 30,
                fee_quote: Some(fee_quote()),
            },
            amount: 1_000,
            token_identifier: None,
            conversion_estimate: None,
            fee_policy: FeePolicy::FeesExcluded,
        },
        options: Some(SendPaymentOptions::Bolt11Invoice {
            prefer_spark,
            completion_timeout_secs: None,
        }),
        idempotency_key: None,
    }
}

/// Stores the quoted send's payment with `status`.
#[expect(
    clippy::unwrap_used,
    reason = "a test cannot go on without its payment"
)]
pub(in crate::sdk) async fn store_payment(sdk: &BreezSdk, status: PaymentStatus) {
    sdk.storage
        .apply_payment_update(Payment {
            id: QUOTED.to_string(),
            payment_type: PaymentType::Send,
            status,
            amount: 1_000,
            fees: 30,
            timestamp: 1_700_000_000,
            method: PaymentMethod::Lightning,
            details: None,
            conversion_details: None,
        })
        .await
        .unwrap();
}

/// Records the quoted send as pending under `transfer_id`, no longer running.
pub(in crate::sdk) async fn record_pending(sdk: &BreezSdk, transfer_id: &str) {
    drop(
        sdk.lightning_sender
            .record_pending_send(&PendingLightningSend {
                transfer_id: transfer_id.to_string(),
                invoice: "lnbc1...".to_string(),
                amount_sats: None,
                displayed_amount: 1_000,
                fee_quote: Some(fee_quote()),
            })
            .await,
    );
}
