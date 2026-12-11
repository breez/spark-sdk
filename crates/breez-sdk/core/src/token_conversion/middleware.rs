//! Middleware that suppresses events for conversion child payments.
//!
//! Conversion operations (stable balance, ongoing sends) create child payments
//! (send sats→Flashnet, receive tokens). These child events are internal plumbing
//! and should not reach external listeners. Internal listeners (like
//! `ClientSyncListener`) bypass middleware and still see them.
//!
//! The one exception is a completed self-transfer's received leg: it is the
//! payment the user sees, so its events reach listeners like any incoming
//! payment's.

use tracing::info;

use crate::{
    ConversionInfo, ConversionPurpose, ConversionStatus, Payment, PaymentType,
    events::{EventMiddleware, SdkEvent},
    utils::conversions::extract_conversion_info,
};

pub struct TokenConversionMiddleware;

/// Whether this is a completed self-transfer's received leg. Its conversion
/// info names the purpose, which is what lets a listener tell it apart from a
/// payment someone sent. A refund stays suppressed like any other conversion
/// leg.
fn is_reported_self_transfer(payment: &Payment) -> bool {
    payment.payment_type == PaymentType::Receive
        && matches!(
            extract_conversion_info(payment.details.clone()),
            Some(ConversionInfo::Amm {
                purpose: Some(ConversionPurpose::SelfTransfer),
                status: ConversionStatus::Completed,
                ..
            })
        )
}

#[macros::async_trait]
impl EventMiddleware for TokenConversionMiddleware {
    async fn process(&self, event: SdkEvent) -> Option<SdkEvent> {
        match &event {
            SdkEvent::PaymentSucceeded { payment }
            | SdkEvent::PaymentPending { payment }
            | SdkEvent::PaymentFailed { payment }
            | SdkEvent::PaymentMetadataUpdated { payment }
                if payment.is_conversion_child() && !is_reported_self_transfer(payment) =>
            {
                info!(
                    "Suppressing {} event for conversion child payment {}",
                    event, payment.id
                );
                None
            }
            _ => Some(event),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ConversionInfo, ConversionStatus, Payment, PaymentDetails, PaymentMethod, PaymentStatus,
        PaymentType,
    };
    use macros::async_test_all;

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    fn spark_payment(conversion_info: Option<ConversionInfo>) -> Payment {
        Payment {
            id: "p1".to_string(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 1_000,
            fees: 0,
            timestamp: 100,
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info,
            }),
            conversion_details: None,
        }
    }

    fn amm_info() -> ConversionInfo {
        ConversionInfo::Amm {
            pool_id: "pool_1".to_string(),
            conversion_id: "conv_1".to_string(),
            status: ConversionStatus::Completed,
            fee: None,
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }
    }

    #[async_test_all]
    async fn metadata_update_of_a_conversion_child_is_suppressed() {
        let event = SdkEvent::PaymentMetadataUpdated {
            payment: spark_payment(Some(amm_info())),
        };

        assert!(TokenConversionMiddleware.process(event).await.is_none());
    }

    #[async_test_all]
    async fn success_of_a_conversion_child_with_conversion_details_is_suppressed() {
        let mut payment = spark_payment(Some(amm_info()));
        payment.conversion_details = Some(crate::ConversionDetails {
            status: ConversionStatus::Completed,
            conversions: vec![],
        });
        let event = SdkEvent::PaymentSucceeded { payment };

        assert!(TokenConversionMiddleware.process(event).await.is_none());
    }

    /// A conversion leg as enrichment leaves it: tagged with `purpose` and
    /// `status`, with conversion details derived from its nested sent leg.
    fn conversion_leg(purpose: ConversionPurpose, status: ConversionStatus) -> Payment {
        let mut payment = spark_payment(Some(ConversionInfo::Amm {
            pool_id: "pool_1".to_string(),
            conversion_id: "conv_1".to_string(),
            status: status.clone(),
            fee: None,
            purpose: Some(purpose),
            amount_adjustment: None,
            degradation: None,
        }));
        payment.conversion_details = Some(crate::ConversionDetails {
            status,
            conversions: vec![],
        });
        payment
    }

    fn self_transfer_receive() -> Payment {
        conversion_leg(ConversionPurpose::SelfTransfer, ConversionStatus::Completed)
    }

    #[async_test_all]
    async fn events_of_a_self_transfer_receive_pass_through() {
        let payment = self_transfer_receive();

        for event in [
            SdkEvent::PaymentPending {
                payment: payment.clone(),
            },
            SdkEvent::PaymentSucceeded { payment },
        ] {
            assert!(TokenConversionMiddleware.process(event).await.is_some());
        }
    }

    #[async_test_all]
    async fn the_sent_leg_of_a_self_transfer_is_suppressed() {
        let mut payment = self_transfer_receive();
        payment.payment_type = PaymentType::Send;
        let event = SdkEvent::PaymentSucceeded { payment };

        assert!(TokenConversionMiddleware.process(event).await.is_none());
    }

    #[async_test_all]
    async fn a_refunded_self_transfer_is_suppressed() {
        let event = SdkEvent::PaymentSucceeded {
            payment: conversion_leg(ConversionPurpose::SelfTransfer, ConversionStatus::Refunded),
        };

        assert!(TokenConversionMiddleware.process(event).await.is_none());
    }

    /// The details come from the nested sent leg, which may not be stored yet.
    /// Storage reports each status once, so a dropped event would not come back.
    #[async_test_all]
    async fn a_self_transfer_receive_without_conversion_details_passes_through() {
        let mut payment = self_transfer_receive();
        payment.conversion_details = None;
        let event = SdkEvent::PaymentSucceeded { payment };

        assert!(TokenConversionMiddleware.process(event).await.is_some());
    }

    #[async_test_all]
    async fn a_receive_of_another_conversion_purpose_is_suppressed() {
        for purpose in [
            ConversionPurpose::AutoConversion,
            ConversionPurpose::OngoingPayment {
                payment_request: "destination".to_string(),
            },
        ] {
            let event = SdkEvent::PaymentSucceeded {
                payment: conversion_leg(purpose, ConversionStatus::Completed),
            };
            assert!(TokenConversionMiddleware.process(event).await.is_none());
        }
    }

    #[async_test_all]
    async fn metadata_update_of_a_regular_payment_passes_through() {
        let event = SdkEvent::PaymentMetadataUpdated {
            payment: spark_payment(None),
        };

        assert!(TokenConversionMiddleware.process(event).await.is_some());
    }
}
