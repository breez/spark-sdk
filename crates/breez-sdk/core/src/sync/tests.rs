use macros::{async_test_all, test_all};

use super::*;
use crate::{PaymentMethod, PaymentType};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const JUST_NOW: Option<Duration> = Some(Duration::ZERO);
const FIVE_MINUTES_AGO: Option<Duration> = Some(Duration::from_secs(300));
const ALMOST_FIVE_MINUTES_AGO: Option<Duration> = Some(Duration::from_secs(299));

fn pending_payment(id: &str) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Pending,
        amount: 1_000,
        fees: 0,
        timestamp: 0,
        method: PaymentMethod::Spark,
        details: None,
        conversion_details: None,
    }
}

#[test_all]
fn every_sync_is_a_full_one_with_few_transfers_left_to_claim() {
    assert!(full_sync_is_due_after(0, JUST_NOW));
    assert!(full_sync_is_due_after(50, JUST_NOW));
}

#[test_all]
fn a_full_sync_is_due_every_five_minutes_with_many_transfers_left_to_claim() {
    assert!(full_sync_is_due_after(51, None));
    assert!(!full_sync_is_due_after(51, JUST_NOW));
    assert!(!full_sync_is_due_after(6_500, ALMOST_FIVE_MINUTES_AGO));
    assert!(full_sync_is_due_after(6_500, FIVE_MINUTES_AGO));
}

#[async_test_all]
async fn a_recorded_full_sync_holds_off_the_next_while_many_transfers_are_left_to_claim() {
    let throttle = FullPaymentSyncThrottle::default();

    assert!(throttle.full_sync_is_due(6_600).await);
    throttle.record_full_sync().await;

    assert!(!throttle.full_sync_is_due(6_500).await);
    assert!(throttle.full_sync_is_due(50).await);
}

#[async_test_all]
async fn a_full_sync_stays_due_until_one_is_recorded() {
    let throttle = FullPaymentSyncThrottle::default();

    assert!(throttle.full_sync_is_due(6_600).await);
    assert!(throttle.full_sync_is_due(6_600).await);
}

#[test_all]
fn a_payment_just_read_as_pending_is_not_reconciled() {
    let read = TransferId::generate();
    let not_read = TransferId::generate();
    let stored = [
        pending_payment(&read.to_string()),
        pending_payment(&not_read.to_string()),
        pending_payment("token_transaction_hash:0"),
    ];

    assert_eq!(
        transfers_to_reconcile(&stored, &HashSet::from([read])),
        vec![not_read]
    );
}
