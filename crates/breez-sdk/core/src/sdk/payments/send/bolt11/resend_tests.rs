use super::super::{
    orchestrate_send,
    quoted_send_fixtures::{QUOTED, offline_sdk, quoted_request, record_pending, store_payment},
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
