use super::*;
use crate::{
    PaymentMethod, PaymentType,
    sdk::{BreezSdk, test_sdk::offline_sdk_in},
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
