use super::{
    build_unsigned_transfer_package,
    send::quoted_send_fixtures::{offline_sdk, quoted_request, store_payment},
};
use crate::{PaymentStatus, error::SdkError};

/// Publishing would find the failed payment and return it, so the user would
/// approve a package that pays nothing.
#[tokio::test]
async fn a_package_is_not_built_from_the_quote_of_a_failed_payment() {
    let sdk = offline_sdk().await;
    let prepare_response = quoted_request(false).prepare_response;
    store_payment(&sdk, PaymentStatus::Failed).await;

    let result = build_unsigned_transfer_package(&sdk, &prepare_response, None).await;

    assert!(
        matches!(&result, Err(SdkError::InvalidInput(e)) if e.contains("prepare the payment again")),
        "{:?}",
        result.err()
    );
    sdk.disconnect().await.unwrap();
}
