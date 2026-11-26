use anyhow::Result;
use bitcoin::hashes::{Hash, sha256};
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rstest::*;
use tracing::info;

#[rstest]
#[test_log::test(tokio::test)]
async fn test_01_description_hash_invoice_is_paid(
    #[future]
    #[with(&[Needs::Lightning])]
    env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_01_description_hash_invoice_is_paid ===");

    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    ensure_funded(&mut alice, 60_000).await?;

    let metadata = r#"[["text/plain","itest"]]"#;
    let hash = hex::encode(sha256::Hash::hash(metadata.as_bytes()).to_byte_array());

    let invoice = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Hash { hash: hash.clone() },
                amount_sats: Some(5_000),
                expiry_secs: None,
                payment_hash: None,
                receiver_identity_public_key: None,
                preimage: None,
                fee_policy: None,
            },
        })
        .await?
        .payment_request;
    info!("Description hash invoice: {invoice}");

    let parsed = bob.sdk.parse(&invoice).await?;
    let InputType::Bolt11Invoice(details) = parsed else {
        anyhow::bail!("Expected a Bolt11 invoice, got {parsed:?}");
    };
    assert_eq!(details.description_hash, Some(hash.clone()));
    assert_eq!(details.description, None);

    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input { input: invoice },
            amount: None,
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;
    alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::Bolt11Invoice {
                prefer_spark: false,
                completion_timeout_secs: Some(10),
            }),
            idempotency_key: None,
        })
        .await?;

    let received =
        wait_for_payment_succeeded_event(&mut bob.events, PaymentType::Receive, 60).await?;
    assert_eq!(received.amount, 5_000);
    assert!(matches!(
        &received.details,
        Some(PaymentDetails::Lightning {
            lnurl_receive_metadata: None,
            ..
        })
    ));

    Ok(())
}
