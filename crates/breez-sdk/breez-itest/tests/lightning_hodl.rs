use std::time::Duration;

use anyhow::Result;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rstest::*;
use tokio::time::Instant;
use tracing::info;
use uuid::Uuid;

/// Test 1: Create a Lightning HODL invoice, pay it, and claim with preimage
#[rstest]
#[test_log::test(tokio::test)]
async fn test_01_lightning_hodl_success(
    #[future]
    #[with(&[Needs::Lightning])]
    env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_01_lightning_hodl_success ===");

    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    ensure_funded(&mut bob, 60_000).await?;

    // Bob generates a preimage/hash pair and creates a HODL invoice for Alice.
    let (preimage, payment_hash) = generate_preimage_hash_pair();
    info!("Generated payment_hash: {payment_hash}");
    let alice_identity_pubkey = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .identity_pubkey;

    let invoice = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: "HODL invoice test".to_string(),
                },
                amount_sats: Some(10_000),
                expiry_secs: None,
                payment_hash: Some(payment_hash.clone()),
                receiver_identity_public_key: Some(alice_identity_pubkey),
                preimage: None,
                fee_policy: None,
            },
        })
        .await?
        .payment_request;

    info!("HODL invoice for Alice: {invoice}");

    // Bob prepares and sends. Use a short timeout so it returns while still pending.
    let prepare = bob
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input { input: invoice },
            amount: None,
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;

    info!("Sending 10_000 sats from Bob to Alice via Lightning HODL...");

    let send_resp = bob
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::Bolt11Invoice {
                prefer_spark: false,
                completion_timeout_secs: Some(1),
            }),
            idempotency_key: None,
        })
        .await?;

    info!("Bob send payment status: {:?}", send_resp.payment.status);
    assert!(
        matches!(send_resp.payment.status, PaymentStatus::Pending),
        "Payment should be pending (HODL invoice not yet claimed)"
    );

    // The SSP hands Alice the leaves only once it sees the HTLC held, which can
    // trail the payer's send going Pending.
    let alice_pending = {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            alice.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let pending = alice
                .sdk
                .list_payments(ListPaymentsRequest {
                    status_filter: Some(vec![PaymentStatus::Pending]),
                    type_filter: Some(vec![PaymentType::Receive]),
                    payment_details_filter: Some(vec![PaymentDetailsFilter::Lightning {
                        htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                    }]),
                    ..Default::default()
                })
                .await?;
            if !pending.payments.is_empty() {
                break pending;
            }
            if Instant::now() >= deadline {
                anyhow::bail!("No pending HODL payment found for Alice");
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };

    let alice_pending_payment = alice_pending
        .payments
        .first()
        .expect("loop breaks only on a non-empty page");

    info!("Verifying Alice's pending HODL payment...");
    assert_eq!(alice_pending_payment.status, PaymentStatus::Pending);
    assert_eq!(alice_pending_payment.payment_type, PaymentType::Receive);
    assert_eq!(alice_pending_payment.amount, 10_000);
    assert!(matches!(
        &alice_pending_payment.details,
        Some(PaymentDetails::Lightning {
            htlc_details: details, ..
        })
        if details.payment_hash == payment_hash
            && details.preimage.is_none()
            && details.status == SparkHtlcStatus::WaitingForPreimage
    ));

    info!("Fetching Alice's HODL payment by payment hash...");
    let alice_htlc_payments = alice
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: payment_hash.clone(),
        })
        .await?
        .payments;
    assert_eq!(alice_htlc_payments.len(), 1);
    assert_eq!(alice_htlc_payments[0].id, alice_pending_payment.id);
    assert_eq!(alice_htlc_payments[0].payment_type, PaymentType::Receive);
    assert_eq!(alice_htlc_payments[0].amount_sats, 10_000);
    assert_eq!(
        alice_htlc_payments[0].htlc_details.payment_hash,
        payment_hash
    );
    assert_eq!(
        alice_htlc_payments[0].htlc_details.status,
        SparkHtlcStatus::WaitingForPreimage
    );

    // Alice claims the HODL payment with the preimage.
    info!("Alice claiming HODL payment with preimage...");
    alice
        .sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: preimage.clone(),
            transfer_id: Some(alice_pending_payment.id.clone()),
            min_amount_sats: None,
        })
        .await?;

    // Wait for Alice's payment succeeded event.
    info!("Waiting for Alice to receive payment succeeded event...");
    let received_payment =
        wait_for_payment_succeeded_event(&mut alice.events, PaymentType::Receive, 60).await?;

    // Verify the completed payment details
    let alice_completed = alice
        .sdk
        .get_payment(GetPaymentRequest {
            payment_id: received_payment.id,
        })
        .await?
        .payment;

    assert_eq!(alice_completed.status, PaymentStatus::Completed);
    assert_eq!(alice_completed.payment_type, PaymentType::Receive);
    assert_eq!(alice_completed.amount, 10_000);
    assert!(matches!(
        &alice_completed.details,
        Some(PaymentDetails::Lightning {
            htlc_details: details, ..
        })
        if details.payment_hash == payment_hash
            && details.preimage == Some(preimage.clone())
            && details.status == SparkHtlcStatus::PreimageShared
    ));

    // Wait for Bob's payment succeeded event.
    info!("Waiting for Bob's send payment to complete...");
    let bob_completed_payment =
        wait_for_payment_succeeded_event(&mut bob.events, PaymentType::Send, 60).await?;

    assert_eq!(bob_completed_payment.status, PaymentStatus::Completed);
    assert_eq!(bob_completed_payment.payment_type, PaymentType::Send);
    assert_eq!(bob_completed_payment.amount, 10_000);

    // Verify Alice's balance increased.
    alice.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let alice_final_balance = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    assert_eq!(alice_final_balance, 10_000);

    info!("=== Test test_01_lightning_hodl_success PASSED ===");
    Ok(())
}

/// Test 2: get_payment returns a Lightning send while send_payment waits for it to complete
#[rstest]
#[test_log::test(tokio::test)]
async fn test_02_lightning_send_stored_while_in_flight(
    #[future]
    #[with(&[Needs::Lightning])]
    env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_02_lightning_send_stored_while_in_flight ===");

    let alice = env.create_wallet().await?;
    // A server wallet syncs only when asked to, so only send_payment can have
    // stored the payment.
    let mut bob = env.create_server_wallet_with(|_cfg| {}).await?;
    ensure_funded_via_polling(&mut bob, 20_000).await?;
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;

    // Alice never claims the HODL payment, so the send stays in flight.
    let (_preimage, payment_hash) = generate_preimage_hash_pair();
    let alice_identity_pubkey = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .identity_pubkey;
    let invoice = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: "In-flight send test".to_string(),
                },
                amount_sats: Some(10_000),
                expiry_secs: None,
                payment_hash: Some(payment_hash),
                receiver_identity_public_key: Some(alice_identity_pubkey),
                preimage: None,
                fee_policy: None,
            },
        })
        .await?
        .payment_request;

    let prepare = bob
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input { input: invoice },
            amount: None,
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;
    let payment_id = Uuid::now_v7().to_string();
    let send = bob.sdk.send_payment(SendPaymentRequest {
        prepare_response: prepare,
        options: Some(SendPaymentOptions::Bolt11Invoice {
            prefer_spark: false,
            completion_timeout_secs: Some(120),
        }),
        idempotency_key: Some(payment_id.clone()),
    });

    let stored = tokio::select! {
        result = send => {
            anyhow::bail!("send_payment returned before the payment was stored: {result:?}")
        }
        stored = wait_for_stored_payment(&bob.sdk, &payment_id) => stored?,
    };
    assert_eq!(stored.status, PaymentStatus::Pending);

    info!("=== Test test_02_lightning_send_stored_while_in_flight PASSED ===");
    Ok(())
}

async fn wait_for_stored_payment(sdk: &BreezSdk, payment_id: &str) -> Result<Payment> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(response) = sdk
            .get_payment(GetPaymentRequest {
                payment_id: payment_id.to_string(),
            })
            .await
        {
            return Ok(response.payment);
        }
        if Instant::now() >= deadline {
            anyhow::bail!("Payment {payment_id} was not stored within 60 seconds");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
