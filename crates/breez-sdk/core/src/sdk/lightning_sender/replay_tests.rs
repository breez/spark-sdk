use super::*;
use crate::{
    PaymentMethod, PaymentType,
    sdk::{
        BreezSdk,
        payments::send::quoted_send_fixtures::{
            QUOTED, offline_sdk, record_pending as record_quoted, store_payment,
        },
        test_sdk::offline_sdk_in,
    },
};

const REPLAYED: &str = "the-replayed-send";
const OTHER: &str = "another-send";

fn record(transfer_id: &str) -> PendingLightningSend {
    PendingLightningSend {
        transfer_id: transfer_id.to_string(),
        invoice: "lnbc-invoice".to_string(),
        amount_sats: Some(1_000),
        displayed_amount: 1_000,
        fee_quote: None,
    }
}

fn stored_payment(status: PaymentStatus) -> Payment {
    Payment {
        id: REPLAYED.to_string(),
        payment_type: PaymentType::Send,
        status,
        amount: 1_000,
        fees: 0,
        timestamp: 1_700_000_000,
        method: PaymentMethod::Lightning,
        details: None,
        conversion_details: None,
    }
}

/// An SDK holding the payment of one send and the records of two, neither of
/// them running.
async fn sdk_with_two_recorded_sends(status: PaymentStatus) -> BreezSdk {
    let storage_dir = std::env::temp_dir()
        .join(format!("breez-sdk-test-replay-{}", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();
    let sdk = offline_sdk_in(storage_dir).await;
    sdk.storage
        .apply_payment_update(stored_payment(status))
        .await
        .unwrap();
    for transfer_id in [REPLAYED, OTHER] {
        drop(
            sdk.lightning_sender
                .record_pending_send(&record(transfer_id))
                .await,
        );
    }
    sdk
}

async fn recorded_ids(sdk: &BreezSdk) -> Vec<String> {
    sdk.lightning_sender
        .pending_sends()
        .await
        .into_iter()
        .map(|p| p.transfer_id)
        .collect()
}

#[tokio::test]
async fn a_pending_payment_resumes_its_own_record_only() {
    let sdk = sdk_with_two_recorded_sends(PaymentStatus::Pending).await;

    let replayed = sdk.lightning_sender.replayed_payment(REPLAYED).await;

    assert_eq!(replayed.unwrap().status, PaymentStatus::Pending);
    assert_eq!(recorded_ids(&sdk).await, vec![OTHER]);
    sdk.disconnect().await.unwrap();
}

#[tokio::test]
async fn a_payment_no_longer_pending_is_not_resumed() {
    let sdk = sdk_with_two_recorded_sends(PaymentStatus::Completed).await;

    let replayed = sdk.lightning_sender.replayed_payment(REPLAYED).await;

    assert_eq!(replayed.unwrap().status, PaymentStatus::Completed);
    assert_eq!(recorded_ids(&sdk).await, vec![REPLAYED, OTHER]);
    sdk.disconnect().await.unwrap();
}

/// The send that recorded the entry finishes or fails on its own.
#[tokio::test]
async fn a_send_still_running_is_not_resumed() {
    let sdk = sdk_with_two_recorded_sends(PaymentStatus::Pending).await;
    let _running = sdk
        .lightning_sender
        .record_pending_send(&record(REPLAYED))
        .await;

    let replayed = sdk.lightning_sender.replayed_payment(REPLAYED).await;

    assert_eq!(replayed.unwrap().status, PaymentStatus::Pending);
    assert_eq!(recorded_ids(&sdk).await, vec![OTHER, REPLAYED]);
    sdk.disconnect().await.unwrap();
}

/// Two sends under one transfer could each commit leaves for the payment.
#[tokio::test]
async fn a_transfer_with_nothing_pending_is_held_by_one_send_at_a_time() {
    let sdk = offline_sdk().await;
    let transfer_id = TransferId::from_str(QUOTED).unwrap();
    let retry = || sdk.lightning_sender.resume_if_pending(&transfer_id, 0);

    let first = retry().await.unwrap();
    assert!(matches!(first, Resumption::Send(_)));
    assert!(matches!(retry().await, Err(SdkError::InvalidInput(_))));

    drop(first);
    assert!(matches!(retry().await, Ok(Resumption::Send(_))));
    sdk.disconnect().await.unwrap();
}

/// The leaves of a stored payment are committed, so an error would invite the
/// app to pay again.
#[tokio::test]
async fn a_retry_that_cannot_resume_returns_the_stored_payment() {
    let sdk = offline_sdk().await;
    store_payment(&sdk, PaymentStatus::Pending).await;
    record_quoted(&sdk, QUOTED).await;
    let transfer_id = TransferId::from_str(QUOTED).unwrap();

    let resumption = sdk.lightning_sender.resume_if_pending(&transfer_id, 0);

    let Ok(Resumption::Resumed(payment)) = resumption.await else {
        panic!("expected the stored payment");
    };
    assert_eq!(payment.id, QUOTED);
    assert_eq!(recorded_ids(&sdk).await, vec![QUOTED]);
    sdk.disconnect().await.unwrap();
}

/// Nothing tells whether the leaves are committed, so the send must not start
/// anew, and its record stays for the next try.
#[tokio::test]
async fn a_retry_that_cannot_resume_or_find_a_payment_fails() {
    let sdk = offline_sdk().await;
    record_quoted(&sdk, QUOTED).await;
    let transfer_id = TransferId::from_str(QUOTED).unwrap();

    for attempt in ["first", "second"] {
        let resumption = sdk.lightning_sender.resume_if_pending(&transfer_id, 0);
        assert!(
            matches!(&resumption.await, Err(e) if !matches!(e, SdkError::InvalidInput(_))),
            "the {attempt} retry must fail to reach the operators"
        );
    }
    assert_eq!(recorded_ids(&sdk).await, vec![QUOTED]);
    sdk.disconnect().await.unwrap();
}
