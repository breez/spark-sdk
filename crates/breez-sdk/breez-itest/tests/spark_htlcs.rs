//! TODO: run every test here against the deployed regtest too once Spark allows
//! direct HTLCs again. They are temporarily restricted there to transfers to and
//! from the SSP, so creating one between two wallets is refused with
//! `PermissionDenied`. See github.com/breez/spark-sdk/issues/1123. The local
//! operators allow them, so the tests run on the local stack meanwhile.

use anyhow::Result;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rstest::*;
use tracing::info;

async fn send_htlc_alice_to_bob(
    alice: &BreezSdk,
    bob: &BreezSdk,
    payment_hash: &str,
    expiry_duration_secs: u64,
) -> Result<()> {
    // Bob exposes a Spark address
    let bob_spark_address = bob
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;

    info!("Bob's Spark address: {}", bob_spark_address);

    // Alice prepares and sends 5 sats to Bob using a Spark HTLC
    let prepare = alice
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_spark_address.clone(),
            },
            amount: Some(5),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;

    info!("Sending 5 sats from Alice to Bob via Spark HTLC...");

    let send_resp = alice
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::SparkAddress {
                htlc_options: Some(SparkHtlcOptions {
                    payment_hash: payment_hash.to_string(),
                    expiry_duration_secs,
                }),
            }),
            idempotency_key: None,
        })
        .await?;

    info!("Alice send payment status: {:?}", send_resp.payment.status);
    assert!(
        matches!(send_resp.payment.status, PaymentStatus::Pending),
        "Payment should be pending"
    );

    bob.sync_wallet(SyncWalletRequest {}).await?;
    let bob_list_payments_response = bob
        .list_payments(ListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Pending]),
            type_filter: Some(vec![PaymentType::Receive]),
            payment_details_filter: Some(vec![PaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                conversion_refund_needed: None,
            }]),
            ..Default::default()
        })
        .await?;
    let bob_pending_payment = bob_list_payments_response
        .payments
        .first()
        .ok_or(anyhow::anyhow!("No pending payment found"))?;

    info!("Verifying Bob's pending payment...");

    assert_eq!(bob_pending_payment.status, PaymentStatus::Pending);
    assert_eq!(bob_pending_payment.payment_type, PaymentType::Receive);
    assert_eq!(bob_pending_payment.amount, 5);
    assert!(matches!(
    &bob_pending_payment.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.payment_hash == payment_hash
        && details.preimage.is_none()
        && details.status == SparkHtlcStatus::WaitingForPreimage
    ));

    let alice_list_payments_response = alice
        .list_payments(ListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Pending]),
            type_filter: Some(vec![PaymentType::Send]),
            payment_details_filter: Some(vec![PaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                conversion_refund_needed: None,
            }]),
            ..Default::default()
        })
        .await?;
    let alice_pending_payment = alice_list_payments_response
        .payments
        .first()
        .ok_or(anyhow::anyhow!("No pending payment found"))?;

    info!("Verifying Alice's pending payment...");

    assert_eq!(alice_pending_payment.status, PaymentStatus::Pending);
    assert_eq!(alice_pending_payment.payment_type, PaymentType::Send);
    assert_eq!(alice_pending_payment.amount, 5);
    assert!(matches!(
    &alice_pending_payment.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.payment_hash == payment_hash
        && details.preimage.is_none()
        && details.status == SparkHtlcStatus::WaitingForPreimage
    ));

    Ok(())
}

async fn create_hodl_invoice(sdk: &BreezSdk, payment_hash: &str, amount_sats: u64) -> Result<()> {
    sdk.receive_payment(ReceivePaymentRequest {
        payment_method: ReceivePaymentMethod::Bolt11Invoice {
            description: Bolt11InvoiceDescription::Memo {
                memo: "HODL invoice".to_string(),
            },
            amount_sats: Some(amount_sats),
            expiry_secs: None,
            payment_hash: Some(payment_hash.to_string()),
            receiver_identity_public_key: None,
            preimage: None,
            fee_policy: None,
        },
    })
    .await?;
    Ok(())
}

async fn claim_htlc(
    sdk: &BreezSdk,
    preimage: &str,
    min_amount_sats: Option<u64>,
) -> Result<Payment, SdkError> {
    let response = sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: preimage.to_string(),
            transfer_id: None,
            min_amount_sats,
        })
        .await?;
    Ok(response.payment)
}

fn assert_below_minimum(result: &Result<Payment, SdkError>) {
    assert!(
        matches!(result, Err(SdkError::InvalidInput(message))
            if message.contains("less than the minimum")),
        "Claiming less than the minimum should be rejected, got {result:?}"
    );
}

/// Test 1: Send payment from Alice to Bob using Spark transfer
#[rstest]
#[cfg_attr(
    not(feature = "local-itest"),
    ignore = "direct Spark HTLCs are temporarily disabled"
)]
#[test_log::test(tokio::test)]
async fn test_01_htlc_success(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_01_htlc_success ===");

    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    // Ensure Alice is funded (100 sats minimum for small test)
    ensure_funded(&mut alice, 100).await?;

    let (preimage, payment_hash) = generate_preimage_hash_pair();

    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 180).await?;

    info!("Claiming Bob's HTLC payment...");

    bob.sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: preimage.clone(),
            transfer_id: None,
            min_amount_sats: None,
        })
        .await?;

    // Wait for Bob to receive payment succeeded event
    info!("Waiting for Bob to receive payment succeeded event...");
    let received_payment =
        wait_for_payment_succeeded_event(&mut bob.events, PaymentType::Receive, 60).await?;

    let bob_received_payment = bob
        .sdk
        .get_payment(GetPaymentRequest {
            payment_id: received_payment.id,
        })
        .await?
        .payment;
    assert_eq!(bob_received_payment.status, PaymentStatus::Completed);
    assert_eq!(bob_received_payment.payment_type, PaymentType::Receive);
    assert_eq!(bob_received_payment.amount, 5);
    assert!(matches!(
    &bob_received_payment.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.payment_hash == payment_hash
        && details.preimage == Some(preimage)
        && details.status == SparkHtlcStatus::PreimageShared
    ));

    // Verify Bob's balance increased
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let bob_final_balance = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    assert_eq!(bob_final_balance, 5);

    info!("=== Test test_01_htlc_success PASSED ===");
    Ok(())
}

/// Test 2: Send payment from Alice to Bob using Spark transfer and fail to claim before expiry
#[rstest]
#[cfg_attr(
    not(feature = "local-itest"),
    ignore = "direct Spark HTLCs are temporarily disabled"
)]
#[test_log::test(tokio::test)]
async fn test_02_htlc_refund(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_02_htlc_refund ===");

    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    // Ensure Alice is funded (100 sats minimum for small test)
    ensure_funded(&mut alice, 100).await?;

    let alice_balance = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    info!("Alice balance: {} sats", alice_balance);

    let (_, payment_hash) = generate_preimage_hash_pair();

    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 5).await?;

    let alice_balance_after_send = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    info!(
        "Alice balance after send: {} sats",
        alice_balance_after_send
    );
    assert_eq!(alice_balance_after_send, alice_balance - 5);

    info!("Waiting for HTLC to expire...");

    // HTLC fails and is returned a little bit after the expiry
    wait_for_payment_failed_event(&mut bob.events, PaymentType::Receive, 120).await?;

    info!("Verifying Bob's failed payment...");

    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;

    let bob_payments = bob
        .sdk
        .list_payments(ListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Failed]),
            type_filter: Some(vec![PaymentType::Receive]),
            payment_details_filter: Some(vec![PaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::Returned]),
                conversion_refund_needed: None,
            }]),
            ..Default::default()
        })
        .await?;
    let bob_payment = bob_payments
        .payments
        .first()
        .expect("No failed payment found");

    assert_eq!(bob_payment.status, PaymentStatus::Failed);
    assert_eq!(bob_payment.payment_type, PaymentType::Receive);
    assert_eq!(bob_payment.amount, 5);
    assert!(matches!(
    &bob_payment.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.payment_hash == payment_hash
        && details.preimage.is_none()
        && details.status == SparkHtlcStatus::Returned
    ));

    info!("Verifying Alice's failed payment...");

    alice.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let alice_payments = alice
        .sdk
        .list_payments(ListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Failed]),
            type_filter: Some(vec![PaymentType::Send]),
            payment_details_filter: Some(vec![PaymentDetailsFilter::Spark {
                htlc_status: Some(vec![SparkHtlcStatus::Returned]),
                conversion_refund_needed: None,
            }]),
            ..Default::default()
        })
        .await?;
    let alice_payment = alice_payments
        .payments
        .first()
        .expect("No pending payment found");

    assert_eq!(alice_payment.status, PaymentStatus::Failed);
    assert_eq!(alice_payment.payment_type, PaymentType::Send);
    assert_eq!(alice_payment.amount, 5);
    assert!(matches!(
    &alice_payment.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.payment_hash == payment_hash
        && details.preimage.is_none()
        && details.status == SparkHtlcStatus::Returned
    ));

    // Verify Alice's balance went back to the initial balance.
    // The HTLC refund leaf transfer may not have fully settled yet,
    // so poll until the balance is restored.
    let alice_balance_after_refund =
        wait_for_balance(&alice.sdk, Some(alice_balance), None, 30).await?;
    assert_eq!(alice_balance_after_refund, alice_balance);

    info!("=== Test test_02_htlc_refund PASSED ===");
    Ok(())
}

/// Test 3: Reconciliation detects a stale pending HTLC that failed on the server
/// A payment stored as Pending at an older sync offset never transitions to Failed
/// because the offset-based sync skips it on subsequent syncs.
#[rstest]
#[cfg_attr(
    not(feature = "local-itest"),
    ignore = "direct Spark HTLCs are temporarily disabled"
)]
#[test_log::test(tokio::test)]
async fn test_03_reconcile_stale_pending_payment(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_03_reconcile_stale_pending_payment ===");

    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    ensure_funded(&mut alice, 200).await?;

    // Step 1: Alice sends a Spark HTLC with a 30-second expiry. The expiry only
    // needs to outlast steps 2-3 below, so the HTLC is still Pending when the
    // offset advances past it. The operators then return it, and Alice's SDK
    // reconciles it in its first sync after the payment is one sync interval old.
    let (_, payment_hash) = generate_preimage_hash_pair();

    let bob_spark_address = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;

    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_spark_address,
            },
            amount: Some(5),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;

    alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::SparkAddress {
                htlc_options: Some(SparkHtlcOptions {
                    payment_hash: payment_hash.clone(),
                    expiry_duration_secs: 30,
                }),
            }),
            idempotency_key: None,
        })
        .await?;

    info!("Alice sent HTLC (30s expiry): payment is Pending at position N");

    // Step 2: Alice sends a regular (non-HTLC) Spark to advance the sync offset past the
    // HTLC's position. Once the auto-sync processes both transfers, the stored
    // offset will be N+1, making the HTLC invisible to subsequent offset-based syncs.
    let bob_spark_address2 = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;

    let prepare2 = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_spark_address2,
            },
            amount: Some(5),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;

    alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare2,
            options: None,
            idempotency_key: None,
        })
        .await?;

    wait_for_payment_succeeded_event(&mut bob.events, PaymentType::Receive, 60).await?;

    info!("Alice sent regular Spark (position N+1) — offset will advance past HTLC");

    // Step 3: Explicit sync to commit the advanced offset. After this the HTLC is
    // invisible to the offset-based sync (which starts from N+1 onwards).
    alice.sdk.sync_wallet(SyncWalletRequest {}).await?;

    let pending = alice
        .sdk
        .list_payments(ListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Pending]),
            ..Default::default()
        })
        .await?
        .payments;
    assert!(
        pending.iter().any(|p| p.payment_type == PaymentType::Send),
        "HTLC should still be Pending locally after the offset advances past it"
    );

    // Step 4: Wait for the paymentFailed event emitted by reconciliation.
    info!("Waiting for paymentFailed event from reconciliation (up to 180s)...");
    let failed_payment =
        wait_for_payment_failed_event(&mut alice.events, PaymentType::Send, 180).await?;

    assert_eq!(failed_payment.status, PaymentStatus::Failed);
    assert_eq!(failed_payment.amount, 5);

    info!(
        "Received paymentFailed event for payment {}",
        failed_payment.id
    );

    // Step 5: Confirm local storage reflects the new status
    let failed_payments = alice
        .sdk
        .list_payments(ListPaymentsRequest {
            status_filter: Some(vec![PaymentStatus::Failed]),
            ..Default::default()
        })
        .await?
        .payments;

    assert!(
        failed_payments
            .iter()
            .any(|p| p.payment_type == PaymentType::Send && p.amount == 5),
        "HTLC payment should be Failed in local storage"
    );

    info!("=== Test test_03_reconcile_stale_pending_payment PASSED ===");
    Ok(())
}

/// Test 4: A payment hash is locked by a second HTLC after the first one was returned
#[rstest]
#[cfg_attr(
    not(feature = "local-itest"),
    ignore = "direct Spark HTLCs are temporarily disabled"
)]
#[test_log::test(tokio::test)]
async fn test_04_htlc_reused_payment_hash(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_04_htlc_reused_payment_hash ===");

    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    ensure_funded(&mut alice, 100).await?;

    let alice_balance = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    let (preimage, payment_hash) = generate_preimage_hash_pair();

    info!("Sending the first HTLC and waiting for it to be returned...");
    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 5).await?;
    wait_for_payment_failed_event(&mut bob.events, PaymentType::Receive, 120).await?;
    wait_for_balance(&alice.sdk, Some(alice_balance), None, 30).await?;

    info!("Sending the second HTLC with the same payment hash...");
    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 180).await?;

    let bob_htlcs = bob
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: payment_hash.clone(),
        })
        .await?
        .payments;
    let [pending, returned] = bob_htlcs.as_slice() else {
        anyhow::bail!("Expected two HTLC payments, got {}", bob_htlcs.len());
    };

    assert_eq!(pending.payment_type, PaymentType::Receive);
    assert_eq!(pending.amount_sats, 5);
    assert_eq!(pending.htlc_details.payment_hash, payment_hash);
    assert_eq!(
        pending.htlc_details.status,
        SparkHtlcStatus::WaitingForPreimage
    );
    assert_eq!(returned.payment_type, PaymentType::Receive);
    assert_eq!(returned.amount_sats, 5);
    assert_eq!(returned.htlc_details.payment_hash, payment_hash);
    assert_eq!(returned.htlc_details.status, SparkHtlcStatus::Returned);

    info!("Claiming with the returned HTLC's ID...");
    let result = bob
        .sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: preimage.clone(),
            transfer_id: Some(returned.id.clone()),
            min_amount_sats: None,
        })
        .await;
    assert!(
        matches!(result, Err(SdkError::InvalidInput(_))),
        "Claiming the returned HTLC should be rejected"
    );

    info!("Claiming with the pending HTLC's ID...");
    let claimed = bob
        .sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: preimage.clone(),
            transfer_id: Some(pending.id.clone()),
            min_amount_sats: None,
        })
        .await?
        .payment;
    assert_eq!(claimed.id, pending.id);
    assert!(matches!(
    &claimed.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.payment_hash == payment_hash
        && details.preimage.as_ref() == Some(&preimage)
        && details.status == SparkHtlcStatus::PreimageShared
    ));

    info!("Verifying Alice sees the preimage of the claimed HTLC...");
    let alice_htlcs = alice
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: payment_hash.clone(),
        })
        .await?
        .payments;
    assert_eq!(alice_htlcs.len(), 2);
    assert_eq!(alice_htlcs[0].id, pending.id);
    assert_eq!(alice_htlcs[0].payment_type, PaymentType::Send);
    assert_eq!(alice_htlcs[0].htlc_details.preimage, Some(preimage));
    assert_eq!(
        alice_htlcs[0].htlc_details.status,
        SparkHtlcStatus::PreimageShared
    );

    info!("=== Test test_04_htlc_reused_payment_hash PASSED ===");
    Ok(())
}

/// Test 5: The operators settle a claim only for the transfer it names
#[cfg(feature = "local-itest")]
#[rstest]
#[test_log::test(tokio::test)]
async fn test_05_htlc_claim_naming_another_transfer(
    #[future] env: Result<Environment>,
) -> Result<()> {
    use spark_wallet::{Preimage, TransferId};

    let env = env.await?;
    info!("=== Starting test_05_htlc_claim_naming_another_transfer ===");

    let mut alice = env.create_wallet().await?;
    let bob = env.local().create_wallet_with_side_channel().await?;

    ensure_funded(&mut alice, 100).await?;

    let (preimage, payment_hash) = generate_preimage_hash_pair();

    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 180).await?;

    info!("Claiming with another transfer's ID through Bob's wallet...");
    let another_transfer = TransferId::generate();
    let refused = bob
        .spark_wallet
        .claim_htlc(&Preimage::from_hex(&preimage)?, Some(&another_transfer))
        .await;
    let Err(refusal) = refused else {
        anyhow::bail!("The operators should refuse a claim naming another transfer");
    };
    info!("Refused: {refusal}");

    let bob_htlcs = bob
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: payment_hash.clone(),
        })
        .await?
        .payments;
    let [pending] = bob_htlcs.as_slice() else {
        anyhow::bail!("Expected one HTLC payment, got {}", bob_htlcs.len());
    };
    assert_eq!(pending.htlc_details.preimage, None);
    assert_eq!(
        pending.htlc_details.status,
        SparkHtlcStatus::WaitingForPreimage
    );

    info!("Claiming with the HTLC's own ID...");
    let claimed = bob
        .sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: preimage.clone(),
            transfer_id: Some(pending.id.clone()),
            min_amount_sats: None,
        })
        .await?
        .payment;
    assert_eq!(claimed.id, pending.id);
    assert!(matches!(
    &claimed.details,
    Some(PaymentDetails::Spark {
        htlc_details: Some(details), .. })
        if details.preimage.as_ref() == Some(&preimage)
        && details.status == SparkHtlcStatus::PreimageShared
    ));

    info!("=== Test test_05_htlc_claim_naming_another_transfer PASSED ===");
    Ok(())
}

/// Test 6: A claim is rejected when the HTLC locks less than the minimum, which is the
/// HODL invoice amount unless the claim sets another
#[rstest]
#[cfg_attr(
    not(feature = "local-itest"),
    ignore = "direct Spark HTLCs are temporarily disabled"
)]
#[test_log::test(tokio::test)]
async fn test_06_htlc_below_minimum_amount(
    #[future]
    #[with(&[Needs::Lightning])]
    env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    info!("=== Starting test_06_htlc_below_minimum_amount ===");

    let mut alice = env.create_wallet().await?;
    let bob = env.create_wallet().await?;

    ensure_funded(&mut alice, 100).await?;

    let (preimage, payment_hash) = generate_preimage_hash_pair();

    create_hodl_invoice(&bob.sdk, &payment_hash, 5).await?;
    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 180).await?;

    info!("Claiming an HTLC of the invoice amount with a higher minimum...");
    let result = claim_htlc(&bob.sdk, &preimage, Some(6)).await;
    assert_below_minimum(&result);

    info!("Claiming an HTLC of the invoice amount...");
    let claimed = claim_htlc(&bob.sdk, &preimage, None).await?;
    assert_eq!(claimed.amount, 5);
    wait_for_payment_succeeded_event(&mut alice.events, PaymentType::Send, 60).await?;

    let (preimage, payment_hash) = generate_preimage_hash_pair();

    create_hodl_invoice(&bob.sdk, &payment_hash, 6).await?;
    send_htlc_alice_to_bob(&alice.sdk, &bob.sdk, &payment_hash, 180).await?;

    info!("Claiming an HTLC below the invoice amount...");
    let result = claim_htlc(&bob.sdk, &preimage, None).await;
    assert_below_minimum(&result);

    let bob_htlcs = bob
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: payment_hash.clone(),
        })
        .await?
        .payments;
    let [pending] = bob_htlcs.as_slice() else {
        anyhow::bail!("Expected one HTLC payment, got {}", bob_htlcs.len());
    };
    assert_eq!(pending.htlc_details.preimage, None);
    assert_eq!(
        pending.htlc_details.status,
        SparkHtlcStatus::WaitingForPreimage
    );

    info!("Claiming an HTLC below the invoice amount with a lower minimum...");
    let claimed = claim_htlc(&bob.sdk, &preimage, Some(5)).await?;
    assert_eq!(claimed.id, pending.id);

    info!("=== Test test_06_htlc_below_minimum_amount PASSED ===");
    Ok(())
}
