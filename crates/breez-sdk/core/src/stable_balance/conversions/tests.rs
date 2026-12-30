use super::*;
use crate::models::{ConversionInfo, PaymentDetails, PaymentMethod, PaymentStatus, PaymentType};

fn sent_leg(status: Option<ConversionStatus>) -> Payment {
    Payment {
        id: "sent-leg".to_string(),
        payment_type: PaymentType::Send,
        status: PaymentStatus::Completed,
        amount: 5_000,
        fees: 0,
        timestamp: 1,
        method: PaymentMethod::Spark,
        details: Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: status.map(|status| ConversionInfo::Amm {
                pool_id: "pool".to_string(),
                conversion_id: "conversion".to_string(),
                status,
                fee: None,
                purpose: None,
                amount_adjustment: None,
                degradation: None,
            }),
        }),
        conversion_details: None,
    }
}

/// The sent leg's own record decides the outcome.
#[test]
fn a_sent_leg_is_classified_by_how_its_swap_ended() {
    let cases = [
        (
            Some(ConversionStatus::Completed),
            PerReceiveOutcome::AlreadyConverted,
        ),
        (
            Some(ConversionStatus::Refunded),
            PerReceiveOutcome::ConversionFailed,
        ),
        (
            Some(ConversionStatus::RefundNeeded),
            PerReceiveOutcome::Undetermined,
        ),
        (
            Some(ConversionStatus::Failed),
            PerReceiveOutcome::ConversionFailed,
        ),
        (
            Some(ConversionStatus::Pending),
            PerReceiveOutcome::Undetermined,
        ),
        (None, PerReceiveOutcome::Undetermined),
    ];
    for (status, expected) in cases {
        assert_eq!(
            classify_per_receive_outcome(&sent_leg(status.clone())),
            expected,
            "{status:?}"
        );
    }
}

/// Only an unknown outcome leaves the payment unsettled.
#[test]
fn each_outcome_settles_to_its_status() {
    use PerReceiveOutcome::*;
    let cases = [
        (Converted, Some(ConversionStatus::Completed), true),
        (AlreadyConverted, Some(ConversionStatus::Completed), false),
        (ConversionFailed, Some(ConversionStatus::Failed), false),
        (Declined, Some(ConversionStatus::Failed), false),
        (Undetermined, None, false),
    ];
    for (outcome, status, converted) in cases {
        assert_eq!(outcome.terminal_status(), status, "{outcome:?}");
        assert_eq!(outcome.converted(), converted, "{outcome:?}");
    }
}
