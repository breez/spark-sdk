use super::super::{
    orchestrate_send,
    quoted_send_fixtures::{QUOTED, offline_sdk, quoted_request, record_pending, store_payment},
    send_internal,
};
use super::*;
use crate::persist::ObjectCacheRepository;

async fn recorded_ids(sdk: &BreezSdk) -> Vec<String> {
    ObjectCacheRepository::new(sdk.storage.clone())
        .fetch_pending_lightning_sends()
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.transfer_id)
        .collect()
}

/// The operators may hold the leaves of the pending Lightning send, so paying
/// over Spark as well would pay the invoice twice.
#[tokio::test]
async fn a_resend_over_spark_resumes_the_pending_lightning_send() {
    let sdk = offline_sdk().await;
    store_payment(&sdk, PaymentStatus::Pending).await;
    record_pending(&sdk, QUOTED).await;

    let response = orchestrate_send(&sdk, quoted_request(true), false, None).await;

    assert_eq!(response.unwrap().payment.id, QUOTED);
    assert_eq!(recorded_ids(&sdk).await, vec![QUOTED]);
    sdk.disconnect().await.unwrap();
}

fn expired_request() -> SendPaymentRequest {
    let mut request = quoted_request(false);
    let SendPaymentMethod::Bolt11Invoice {
        invoice_details, ..
    } = &mut request.prepare_response.payment_method
    else {
        panic!("expected a bolt11 send");
    };
    invoice_details.timestamp = 1_700_000_000;
    request
}

/// Nobody pays an expired invoice, so its leaves would stay locked. A send on
/// record gets this far when none of its leaves turn out to be committed.
#[tokio::test]
async fn a_send_that_starts_anew_refuses_an_expired_invoice() {
    let sdk = offline_sdk().await;

    let result = send_internal(&sdk, &expired_request(), None).await;

    assert!(
        matches!(&result, Err(SdkError::InvalidInput(e)) if e == "Invoice has expired"),
        "{result:?}"
    );
    sdk.disconnect().await.unwrap();
}

#[tokio::test]
async fn a_pending_send_is_resumed_after_its_invoice_expired() {
    let sdk = offline_sdk().await;
    store_payment(&sdk, PaymentStatus::Pending).await;
    record_pending(&sdk, QUOTED).await;

    let response = orchestrate_send(&sdk, expired_request(), false, None).await;

    assert_eq!(response.unwrap().payment.id, QUOTED);
    sdk.disconnect().await.unwrap();
}
