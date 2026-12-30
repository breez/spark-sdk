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
mod tests;
