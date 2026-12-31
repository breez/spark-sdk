use super::super::{
    orchestrate_send,
    quoted_send_fixtures::{QUOTED, offline_sdk, quoted_request, record_pending, store_payment},
    send_internal,
};
use super::*;
use crate::persist::ObjectCacheRepository;

#[expect(
    clippy::unwrap_used,
    reason = "a test cannot go on without the records"
)]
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
    if let SendPaymentMethod::Bolt11Invoice {
        invoice_details, ..
    } = &mut request.prepare_response.payment_method
    {
        invoice_details.timestamp = 1_700_000_000;
    }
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

#[tokio::test]
async fn the_first_send_of_a_prepare_response_finds_no_prior_one() {
    let sdk = offline_sdk().await;
    record_pending(&sdk, "0197f9a0-0000-7000-8000-000000000003").await;

    let prior = prior_send(&sdk, &quoted_request(false)).await.unwrap();

    assert!(prior.is_none());
    sdk.disconnect().await.unwrap();
}

/// A record means that the SSP may still have to be asked to pay, which a
/// stored payment alone would hide.
#[tokio::test]
async fn a_send_on_record_is_pending_even_with_its_payment_stored() {
    let sdk = offline_sdk().await;
    store_payment(&sdk, PaymentStatus::Pending).await;
    record_pending(&sdk, QUOTED).await;

    let prior = prior_send(&sdk, &quoted_request(false)).await.unwrap();

    assert!(matches!(prior, Some(PriorSend::Pending)));
    sdk.disconnect().await.unwrap();
}

#[tokio::test]
async fn a_send_no_longer_on_record_returns_its_payment() {
    for status in [PaymentStatus::Pending, PaymentStatus::Completed] {
        let sdk = offline_sdk().await;
        store_payment(&sdk, status).await;

        let prior = prior_send(&sdk, &quoted_request(false)).await.unwrap();

        let Some(PriorSend::Recorded(payment)) = prior else {
            panic!("expected the {status} payment");
        };
        assert_eq!((payment.id.as_str(), payment.status), (QUOTED, status));
        sdk.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn a_failed_payment_is_not_sent_again_under_its_spent_quote() {
    let sdk = offline_sdk().await;
    store_payment(&sdk, PaymentStatus::Failed).await;

    let prior = prior_send(&sdk, &quoted_request(false)).await;

    assert!(matches!(prior, Err(SdkError::InvalidInput(_))));
    sdk.disconnect().await.unwrap();
}

/// An idempotency key names the send itself, and without a quote nothing ties
/// two sends of a prepare response together.
#[tokio::test]
async fn a_keyed_or_unquoted_send_has_no_prior_one() {
    let sdk = offline_sdk().await;
    store_payment(&sdk, PaymentStatus::Completed).await;
    let mut keyed = quoted_request(false);
    keyed.idempotency_key = Some("0197f9a0-0000-7000-8000-000000000003".to_string());
    let mut unquoted = quoted_request(false);
    if let SendPaymentMethod::Bolt11Invoice { fee_quote, .. } =
        &mut unquoted.prepare_response.payment_method
    {
        *fee_quote = None;
    }

    for request in [keyed, unquoted] {
        assert!(prior_send(&sdk, &request).await.unwrap().is_none());
    }
    sdk.disconnect().await.unwrap();
}
