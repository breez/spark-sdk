//! Quoted Lightning payments against Lightspark's dev environment, where the SSP
//! prices payments with partner fees. Skips unless the environment is configured;
//! see `breez_sdk_itest::dev` for the variables. The scenarios run in two tests,
//! receives and sends, because the dev faucet is rate limited, so each test's
//! scenarios share the wallet it funds.

use anyhow::{Result, bail};
use breez_sdk_itest::dev::{DevEnv, DevWalletOptions};
use breez_sdk_itest::ssp_fault::SspFaultProxy;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use tracing::info;

/// Each test funds one wallet and its scenarios share it: the dev faucet is
/// rate limited.
const RECEIVES_FUNDING_SATS: u64 = 80_000;
const SENDS_FUNDING_SATS: u64 = 36_000;

fn quoting() -> DevWalletOptions {
    DevWalletOptions {
        partner_jwt: true,
        ..Default::default()
    }
}

async fn invoice(
    wallet: &SdkInstance,
    amount_sats: Option<u64>,
    fee_policy: Option<FeePolicy>,
) -> Result<ReceivePaymentResponse> {
    Ok(wallet
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: "dev quoted payment".to_string(),
                },
                amount_sats,
                expiry_secs: None,
                payment_hash: None,
                receiver_identity_public_key: None,
                preimage: None,
                fee_policy,
            },
        })
        .await?)
}

async fn prepare(
    wallet: &SdkInstance,
    invoice: &str,
    amount: Option<u64>,
) -> Result<PrepareSendPaymentResponse> {
    Ok(wallet
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: invoice.to_string(),
            },
            amount: amount.map(u128::from),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?)
}

async fn pay(
    wallet: &SdkInstance,
    prepare_response: PrepareSendPaymentResponse,
) -> Result<Payment> {
    Ok(wallet
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: None,
        })
        .await?
        .payment)
}

/// The payment once it is completed and its fees are known, which a sync can
/// lag behind the payment event.
async fn settled(wallet: &SdkInstance, payment_id: &str) -> Result<Payment> {
    wait_for(
        || async {
            wallet.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let payment = wallet
                .sdk
                .get_payment(GetPaymentRequest {
                    payment_id: payment_id.to_string(),
                })
                .await?
                .payment;
            if payment.status != PaymentStatus::Completed {
                bail!("payment {payment_id} is {:?}", payment.status);
            }
            Ok(payment)
        },
        120,
    )
    .await
}

/// The payee's side of a paid invoice, once settled.
async fn received(payee: &mut SdkInstance) -> Result<Payment> {
    let event =
        wait_for_payment_succeeded_event(&mut payee.events, PaymentType::Receive, 120).await?;
    settled(payee, &event.id).await
}

fn invoice_amount_sats(prepare_response: &PrepareSendPaymentResponse) -> u64 {
    u64::try_from(prepare_response.amount).expect("an amount in sats")
}

fn fixed_fee(fee: &ReceiveFee) -> u64 {
    match fee {
        ReceiveFee::Fixed { amount } => u64::try_from(*amount).expect("a fee in sats"),
        ReceiveFee::Rate { .. } => panic!("expected a fixed fee, got {fee:?}"),
    }
}

/// Checks the fee payout wallets each recorded their share of `payment_id`, and
/// that together they got less than the fee.
async fn check_fee_shares(dev: &DevEnv, payment_id: &str, fee_sats: u64) -> Result<()> {
    let mut shares = 0u64;
    for payout in dev.payout_wallets().await? {
        let share = settled(payout, payment_id).await?;
        assert_eq!(share.payment_type, PaymentType::Receive);
        assert_eq!(share.method, PaymentMethod::Spark);
        assert_eq!(share.fees, 0);
        let amount = u64::try_from(share.amount)?;
        assert!(amount > 0, "a payout wallet's share is empty");
        info!("Fee share of {payment_id}: {amount} sats");
        shares += amount;
    }
    // Lightspark keeps a cut of every fee, so the payout wallets get less.
    assert!(
        shares < fee_sats,
        "shares {shares} exceed the fee {fee_sats}"
    );
    Ok(())
}

async fn a_quoted_receive_charges_the_payer_the_fee(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;

    let response = invoice(&payee, Some(10_000), None).await?;
    let fee = fixed_fee(&response.fee);
    assert!(
        fee > 0,
        "the quote carries no fee: is the partner JWT attributed?"
    );

    let prepare_response = prepare(payer, &response.payment_request, None).await?;
    assert_eq!(invoice_amount_sats(&prepare_response), 10_000 + fee);
    pay(payer, prepare_response).await?;

    let payment = received(&mut payee).await?;
    assert_eq!(payment.amount, 10_000);
    assert_eq!(u64::try_from(payment.fees)?, fee);
    assert_eq!(payment.method, PaymentMethod::Lightning);

    check_fee_shares(dev, &payment.id, fee).await
}

async fn a_quoted_receive_with_fees_included_takes_the_fee_from_the_amount(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;

    let response = invoice(&payee, Some(10_000), Some(FeePolicy::FeesIncluded)).await?;
    let fee = fixed_fee(&response.fee);
    assert!(fee > 0);

    let prepare_response = prepare(payer, &response.payment_request, None).await?;
    assert_eq!(invoice_amount_sats(&prepare_response), 10_000);
    pay(payer, prepare_response).await?;

    let payment = received(&mut payee).await?;
    assert_eq!(u64::try_from(payment.amount)?, 10_000 - fee);
    assert_eq!(u64::try_from(payment.fees)?, fee);
    Ok(())
}

async fn an_amountless_quoted_receive_takes_a_rate_of_what_is_sent(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;

    let response = invoice(&payee, None, None).await?;
    let ReceiveFee::Rate { bps, fixed_sats } = response.fee else {
        bail!("expected a rate, got {:?}", response.fee);
    };
    assert!(bps > 0);

    let prepare_response = prepare(payer, &response.payment_request, Some(10_000)).await?;
    pay(payer, prepare_response).await?;

    let payment = received(&mut payee).await?;
    let fees = u64::try_from(payment.fees)?;
    assert_eq!(u64::try_from(payment.amount)? + fees, 10_000);
    let expected = 10_000 * u64::from(bps) / 10_000 + fixed_sats;
    assert!(
        fees.abs_diff(expected) <= 1,
        "fee {fees} is not {bps} bps + {fixed_sats} of 10000"
    );
    Ok(())
}

async fn a_receive_with_a_spark_address_is_not_quoted(dev: &DevEnv) -> Result<()> {
    let payee = dev
        .wallet(DevWalletOptions {
            partner_jwt: true,
            prefer_spark_over_lightning: true,
            ..Default::default()
        })
        .await?;

    let response = invoice(&payee, Some(10_000), None).await?;

    assert_eq!(fixed_fee(&response.fee), 0);
    Ok(())
}

async fn balance(wallet: &SdkInstance) -> Result<u64> {
    Ok(wallet
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(true),
        })
        .await?
        .balance_sats)
}

/// What a quoted send left behind: the payer's settled payment, the fee it was
/// quoted, and the payee's settled receive.
struct QuotedSend {
    sent: Payment,
    quoted_fee: u64,
    debited: u64,
    received: Payment,
}

/// `payer` pays `payee`'s invoice for `invoice_sats` (amountless when unset),
/// sending `send_sats` when the invoice names no amount, under a fee quote.
async fn quoted_send(
    payer: &SdkInstance,
    payee: &mut SdkInstance,
    invoice_sats: Option<u64>,
    send_sats: Option<u64>,
    fee_policy: Option<FeePolicy>,
) -> Result<QuotedSend> {
    let before = balance(payer).await?;
    let response = invoice(payee, invoice_sats, None).await?;
    let prepare_response = payer
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: response.payment_request,
            },
            amount: send_sats.map(u128::from),
            token_identifier: None,
            conversion_options: None,
            fee_policy,
        })
        .await?;
    let SendPaymentMethod::Bolt11Invoice {
        lightning_fee_sats,
        fee_quote,
        ..
    } = &prepare_response.payment_method
    else {
        bail!(
            "not a Lightning send: {:?}",
            prepare_response.payment_method
        );
    };
    assert!(fee_quote.is_some(), "the send was not quoted");
    let quoted_fee = *lightning_fee_sats;
    let sent = pay(payer, prepare_response).await?;

    let sent = settled(payer, &sent.id).await?;
    let received = received(payee).await?;
    let debited = before - balance(payer).await?;
    info!(
        "Quoted send: amount {} fees {} (quoted {quoted_fee}), debited {debited}; received {} fees {}",
        sent.amount, sent.fees, received.amount, received.fees
    );
    Ok(QuotedSend {
        sent,
        quoted_fee,
        debited,
        received,
    })
}

async fn a_quoted_send_pays_the_invoice_and_the_fee(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;

    let send = quoted_send(payer, &mut payee, Some(5_000), None, None).await?;

    assert_eq!(send.sent.amount, 5_000);
    assert_eq!(u64::try_from(send.sent.fees)?, send.quoted_fee);
    assert_eq!(send.debited, 5_000 + send.quoted_fee);
    assert_eq!(send.received.amount, 5_000);
    check_fee_shares(dev, &send.sent.id, send.quoted_fee).await
}

async fn a_quoted_send_pays_an_amountless_invoice(dev: &DevEnv, payer: &SdkInstance) -> Result<()> {
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;

    let send = quoted_send(payer, &mut payee, None, Some(3_000), None).await?;

    assert_eq!(send.sent.amount, 3_000);
    assert_eq!(u64::try_from(send.sent.fees)?, send.quoted_fee);
    assert_eq!(send.debited, 3_000 + send.quoted_fee);
    assert_eq!(send.received.amount, 3_000);
    check_fee_shares(dev, &send.sent.id, send.quoted_fee).await
}

/// A fees-included send to an amountless invoice is quoted GROSS: the quote
/// pins what the wallet spends and pays the invoice what is left.
async fn a_fees_included_send_is_quoted_gross_and_spends_the_total(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;

    let send = quoted_send(
        payer,
        &mut payee,
        None,
        Some(4_000),
        Some(FeePolicy::FeesIncluded),
    )
    .await?;

    assert_eq!(send.debited, 4_000);
    assert_eq!(send.sent.amount + send.sent.fees, 4_000);
    assert_eq!(u64::try_from(send.sent.fees)?, send.quoted_fee);
    assert_eq!(send.received.amount, send.sent.amount);
    check_fee_shares(dev, &send.sent.id, send.quoted_fee).await
}

async fn a_quoted_send_pays_a_quoted_invoice(dev: &DevEnv, payer: &SdkInstance) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;

    let send = quoted_send(payer, &mut payee, Some(3_000), None, None).await?;

    // The payee's quote adds its fee to the invoice, which the payer pays.
    let invoice_sats = u64::try_from(send.sent.amount)?;
    assert!(invoice_sats > 3_000);
    assert_eq!(send.debited, invoice_sats + send.quoted_fee);
    assert_eq!(send.received.amount, 3_000);
    assert_eq!(u64::try_from(send.received.fees)?, invoice_sats - 3_000);
    Ok(())
}

async fn a_quoted_send_pays_a_quoted_amountless_invoice(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;

    let send = quoted_send(payer, &mut payee, None, Some(3_000), None).await?;

    assert_eq!(send.sent.amount, 3_000);
    assert_eq!(send.debited, 3_000 + send.quoted_fee);
    assert!(send.received.fees > 0, "the payee's rate takes nothing");
    assert_eq!(send.received.amount + send.received.fees, 3_000);
    Ok(())
}

/// The payment of a quoted send whose leaves the operators hold while the SSP has
/// no request for it: pending, with the quoted amount and fee.
fn assert_unrequested_send(payment: &Payment, amount_sats: u64, fee_sats: u64) {
    assert_eq!(payment.status, PaymentStatus::Pending);
    assert_eq!(payment.amount, u128::from(amount_sats));
    assert_eq!(payment.fees, u128::from(fee_sats));
}

/// The SSP refuses a commit whose total disagrees with the signed split, which
/// it does before opening a send request, so the leaves stay with the
/// operators' swap. The send stays pending and its quote is committed again,
/// which completes it once the SSP accepts.
async fn a_refused_quoted_commit_is_committed_again(
    dev: &DevEnv,
    funder: &SdkInstance,
) -> Result<()> {
    let proxy = SspFaultProxy::start(
        &dev.spark_config.ssp_config.base_url,
        "RequestLightningSend",
    )
    .await?;
    proxy.rewrite_requests(|body| {
        if let Some(total) = body.pointer_mut("/variables/input/committed_quote/total_sats") {
            *total = serde_json::json!(total.as_u64().unwrap_or_default() + 1);
        }
    });
    let payer = dev
        .wallet(DevWalletOptions {
            partner_jwt: true,
            ssp_base_url: Some(proxy.base_url()),
            ..Default::default()
        })
        .await?;
    send_over_spark(funder, &payer, 5_000).await?;
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let before = balance(&payer).await?;

    let response = invoice(&payee, Some(2_000), None).await?;
    let prepare_response = prepare(&payer, &response.payment_request, None).await?;
    let SendPaymentMethod::Bolt11Invoice {
        fee_quote,
        lightning_fee_sats,
        ..
    } = &prepare_response.payment_method
    else {
        bail!("not a Lightning send");
    };
    assert!(fee_quote.is_some(), "the send was not quoted");
    let quoted_fee = *lightning_fee_sats;
    let refused = payer
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: None,
        })
        .await?
        .payment;
    info!("Refused quoted commit: {refused:?}");
    assert_unrequested_send(&refused, 2_000, quoted_fee);

    proxy.stop_rewriting();
    let received = received(&mut payee).await?;
    assert_eq!(received.amount, 2_000);
    let sent = settled(&payer, &refused.id).await?;
    assert_eq!(sent.amount, 2_000);
    assert_eq!(u64::try_from(sent.fees)?, quoted_fee);
    assert_eq!(before - balance(&payer).await?, 2_000 + quoted_fee);
    Ok(())
}

/// The caller's idempotency key becomes the quoted transfer, so a retry with
/// the same key finds the payment instead of paying again.
async fn a_quoted_send_commits_its_idempotency_key(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let key = uuid::Uuid::now_v7().to_string();
    let before = balance(payer).await?;

    let response = invoice(&payee, Some(1_000), None).await?;
    let prepare_response = prepare(payer, &response.payment_request, None).await?;
    let SendPaymentMethod::Bolt11Invoice { fee_quote, .. } = &prepare_response.payment_method
    else {
        bail!("not a Lightning send");
    };
    assert!(fee_quote.is_some(), "the send was not quoted");
    let send = |prepare_response: PrepareSendPaymentResponse| {
        payer.sdk.send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: Some(key.clone()),
        })
    };
    let sent = send(prepare_response.clone()).await?.payment;
    assert_eq!(sent.id, key, "the send did not commit the idempotency key");
    let sent = settled(payer, &sent.id).await?;
    assert_eq!(received(&mut payee).await?.amount, 1_000);
    let debited = before - balance(payer).await?;

    let retried = send(prepare_response).await?.payment;
    assert_eq!(retried.id, key);
    assert_eq!(retried.amount, sent.amount);
    assert_eq!(
        before - balance(payer).await?,
        debited,
        "the retry paid again"
    );
    Ok(())
}

/// The quoted transfer of a prepare response without an idempotency key is
/// fixed by its quote, so sending it again once paid returns that payment.
async fn a_paid_prepare_response_sent_again_returns_its_payment(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let response = invoice(&payee, Some(1_000), None).await?;
    let prepare_response = prepare(payer, &response.payment_request, None).await?;
    let SendPaymentMethod::Bolt11Invoice { fee_quote, .. } = &prepare_response.payment_method
    else {
        bail!("not a Lightning send");
    };
    assert!(fee_quote.is_some(), "the send was not quoted");
    let sent = pay(payer, prepare_response.clone()).await?;
    settled(payer, &sent.id).await?;
    assert_eq!(received(&mut payee).await?.amount, 1_000);
    let before = balance(payer).await?;

    let again = payer
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: None,
        })
        .await;

    assert_eq!(again?.payment.id, sent.id);
    assert_eq!(balance(payer).await?, before, "the second send paid again");
    Ok(())
}

/// A send whose SSP request failed after the operators took its leaves is
/// pending, and sending the same prepare response again finishes it rather
/// than paying a second time.
async fn a_retry_resumes_a_send_whose_commit_failed(
    dev: &DevEnv,
    funder: &SdkInstance,
) -> Result<()> {
    let proxy = SspFaultProxy::start(
        &dev.spark_config.ssp_config.base_url,
        "RequestLightningSend",
    )
    .await?;
    proxy.start_failing();
    let payer = dev
        .wallet(DevWalletOptions {
            partner_jwt: true,
            ssp_base_url: Some(proxy.base_url()),
            ..Default::default()
        })
        .await?;
    send_over_spark(funder, &payer, 5_000).await?;
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let before = balance(&payer).await?;

    let response = invoice(&payee, Some(2_000), None).await?;
    let prepare_response = prepare(&payer, &response.payment_request, None).await?;
    let SendPaymentMethod::Bolt11Invoice {
        fee_quote,
        lightning_fee_sats,
        ..
    } = &prepare_response.payment_method
    else {
        bail!("not a Lightning send");
    };
    assert!(fee_quote.is_some(), "the send was not quoted");
    let quoted_fee = *lightning_fee_sats;
    let first = pay(&payer, prepare_response.clone()).await?;
    assert_unrequested_send(&first, 2_000, quoted_fee);

    proxy.stop_failing();
    let retried = pay(&payer, prepare_response).await?;
    assert_eq!(retried.id, first.id);

    settled(&payer, &retried.id).await?;
    assert_eq!(received(&mut payee).await?.amount, 2_000);
    assert_eq!(before - balance(&payer).await?, 2_000 + quoted_fee);
    let sends = payer
        .sdk
        .list_payments(ListPaymentsRequest {
            type_filter: Some(vec![PaymentType::Send]),
            ..Default::default()
        })
        .await?
        .payments;
    assert_eq!(sends.len(), 1, "{sends:?}");
    Ok(())
}

/// The quotes of a partner's payout wallet pay it its own fee, so it sends
/// unquoted.
async fn a_payout_wallet_sends_without_the_fee(dev: &DevEnv) -> Result<()> {
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let request = invoice(&payee, Some(1_000), None).await?.payment_request;
    let mut prepared = Vec::new();
    for wallet in dev.payout_wallets().await? {
        let response = prepare(wallet, &request, None).await?;
        let SendPaymentMethod::Bolt11Invoice { fee_quote, .. } = &response.payment_method else {
            bail!("not a Lightning send: {:?}", response.payment_method);
        };
        assert!(fee_quote.is_none(), "the send was quoted");
        prepared.push((wallet, response));
    }

    let (partner, response) = prepared.pop().expect("the partner's payout wallet");
    let sent = pay(partner, response).await?;

    assert_eq!(settled(partner, &sent.id).await?.amount, 1_000);
    assert_eq!(received(&mut payee).await?.amount, 1_000);
    Ok(())
}

async fn send_over_spark(from: &SdkInstance, to: &SdkInstance, amount_sats: u64) -> Result<()> {
    let address = to
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;
    let initial = to
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    let prepare_response = prepare(from, &address, Some(amount_sats)).await?;
    pay(from, prepare_response).await?;
    wait_for_balance(&to.sdk, Some(initial + amount_sats), None, 120).await?;
    Ok(())
}

/// A wallet that quotes an invoice for another one attests to it; the payee,
/// which made no request of its own, still sees the receive complete.
async fn a_receive_quoted_for_another_wallet_completes_for_its_payee(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let creator = dev.wallet(quoting()).await?;
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let payee_key = payee
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .identity_pubkey;

    let response = creator
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: "dev delegated quoted receive".to_string(),
                },
                amount_sats: Some(10_000),
                expiry_secs: None,
                payment_hash: None,
                receiver_identity_public_key: Some(payee_key),
                preimage: None,
                fee_policy: None,
            },
        })
        .await?;
    let fee = fixed_fee(&response.fee);
    assert!(fee > 0, "the receive was not quoted");
    let prepare_response = prepare(payer, &response.payment_request, None).await?;
    pay(payer, prepare_response).await?;

    let payment = received(&mut payee).await?;
    assert_eq!(payment.amount, 10_000);
    assert_eq!(u64::try_from(payment.fees)?, fee);
    check_fee_shares(dev, &payment.id, fee).await
}

/// `creator`'s quoted HODL invoice for 10,000 sats, paid by `payer` and held.
struct HeldReceive {
    preimage: String,
    payment_hash: String,
    fee_sats: u64,
}

async fn held_receive(
    creator: &SdkInstance,
    payer: &SdkInstance,
    receiver_identity_public_key: Option<String>,
    fee_policy: Option<FeePolicy>,
) -> Result<HeldReceive> {
    let (preimage, payment_hash) = generate_preimage_hash_pair();
    let response = creator
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: "dev quoted hodl".to_string(),
                },
                amount_sats: Some(10_000),
                expiry_secs: None,
                payment_hash: Some(payment_hash.clone()),
                receiver_identity_public_key,
                preimage: None,
                fee_policy,
            },
        })
        .await?;
    let fee_sats = fixed_fee(&response.fee);
    assert!(fee_sats > 0, "the HODL invoice was not quoted");

    let prepare_response = prepare(payer, &response.payment_request, None).await?;
    let invoiced_sats = match fee_policy {
        Some(FeePolicy::FeesIncluded) => 10_000,
        Some(FeePolicy::FeesExcluded) | None => 10_000 + fee_sats,
    };
    assert_eq!(invoice_amount_sats(&prepare_response), invoiced_sats);
    let sent = payer
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: Some(SendPaymentOptions::Bolt11Invoice {
                prefer_spark: false,
                completion_timeout_secs: Some(1),
            }),
            idempotency_key: None,
        })
        .await?
        .payment;
    assert_eq!(sent.status, PaymentStatus::Pending, "the HTLC was not held");
    Ok(HeldReceive {
        preimage,
        payment_hash,
        fee_sats,
    })
}

/// The receive as `payee` lists it among those waiting for a preimage, once the SSP,
/// holding the HTLC, hands over the leaves.
async fn pending_receive(payee: &SdkInstance) -> Result<Payment> {
    wait_for(
        || async {
            payee.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let pending = payee
                .sdk
                .list_payments(ListPaymentsRequest {
                    status_filter: Some(vec![PaymentStatus::Pending]),
                    type_filter: Some(vec![PaymentType::Receive]),
                    payment_details_filter: Some(vec![PaymentDetailsFilter::Lightning {
                        htlc_status: Some(vec![SparkHtlcStatus::WaitingForPreimage]),
                    }]),
                    ..Default::default()
                })
                .await?
                .payments;
            match pending.first() {
                Some(payment) => Ok(payment.clone()),
                None => bail!("no held receive yet"),
            }
        },
        90,
    )
    .await
}

async fn claim(
    wallet: &SdkInstance,
    held: &HeldReceive,
    transfer_id: Option<String>,
    min_amount_sats: Option<u64>,
) -> Result<Payment, SdkError> {
    Ok(wallet
        .sdk
        .claim_htlc_payment(ClaimHtlcPaymentRequest {
            preimage: held.preimage.clone(),
            transfer_id,
            min_amount_sats,
        })
        .await?
        .payment)
}

/// The payer pays, the HTLC is held, and the payee releases the preimage.
async fn a_quoted_hodl_receive_is_claimed_by_its_payee(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;
    let held = held_receive(&payee, payer, None, None).await?;
    let pending = pending_receive(&payee).await?;
    let looked_up = payee
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: held.payment_hash.clone(),
        })
        .await?
        .payments;
    assert_eq!(looked_up.len(), 1, "{looked_up:?}");
    assert_eq!(looked_up[0].id, pending.id);
    assert_eq!(u128::from(looked_up[0].amount_sats), pending.amount);
    claim(&payee, &held, None, None).await?;

    let payment = received(&mut payee).await?;
    assert_eq!(payment.amount, 10_000);
    assert_eq!(payment.amount, pending.amount);
    assert_eq!(u64::try_from(payment.fees)?, held.fee_sats);
    check_fee_shares(dev, &payment.id, held.fee_sats).await
}

/// The minimum of a claim is compared with what the payee gets, which the fee lowers
/// when it comes out of the invoice's amount.
async fn a_quoted_hodl_receive_with_fees_included_is_claimed_for_the_amount_after_fees(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let mut payee = dev.wallet(quoting()).await?;
    let held = held_receive(&payee, payer, None, Some(FeePolicy::FeesIncluded)).await?;
    let pending = pending_receive(&payee).await?;
    let net_sats = 10_000 - held.fee_sats;
    assert_eq!(pending.amount, u128::from(net_sats));

    let above_net = claim(&payee, &held, None, Some(net_sats + 1)).await;
    assert!(
        matches!(above_net, Err(SdkError::InvalidInput(_))),
        "{above_net:?}"
    );
    claim(&payee, &held, None, None).await?;

    let payment = received(&mut payee).await?;
    assert_eq!(payment.amount, u128::from(net_sats));
    check_fee_shares(dev, &payment.id, held.fee_sats).await
}

/// The payee of a HODL invoice another wallet quoted for it claims the payment.
/// The invoice's creator, which receives nothing, neither sees nor claims it.
async fn a_hodl_receive_quoted_for_another_wallet_is_claimed_by_its_payee(
    dev: &DevEnv,
    payer: &SdkInstance,
) -> Result<()> {
    let creator = dev.wallet(quoting()).await?;
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let payee_key = payee
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .identity_pubkey;
    let held = held_receive(&creator, payer, Some(payee_key), None).await?;
    let pending = pending_receive(&payee).await?;

    let by_creator = claim(&creator, &held, None, None).await;
    assert!(
        matches!(by_creator, Err(SdkError::InvalidInput(_))),
        "{by_creator:?}"
    );
    let another_id = "00000000-0000-7000-8000-000000000001".to_string();
    let of_another_payment = claim(&payee, &held, Some(another_id), None).await;
    assert!(
        matches!(of_another_payment, Err(SdkError::InvalidInput(_))),
        "{of_another_payment:?}"
    );
    let claimed = claim(&payee, &held, Some(pending.id.clone()), None).await?;
    assert_eq!(claimed.id, pending.id);
    assert_eq!(claimed.amount, 10_000);
    assert_eq!(u64::try_from(claimed.fees)?, held.fee_sats);
    let Some(PaymentDetails::Lightning { htlc_details, .. }) = claimed.details else {
        bail!("expected Lightning details, got {:?}", claimed.details);
    };
    assert_eq!(htlc_details.status, SparkHtlcStatus::PreimageShared);
    assert_eq!(htlc_details.preimage.as_ref(), Some(&held.preimage));

    let payment = received(&mut payee).await?;
    assert_eq!(payment.id, pending.id);
    assert_eq!(payment.amount, 10_000);
    // A leaf being swapped is briefly out of the balance.
    wait_for_balance(&payee.sdk, Some(10_000), Some(10_000), 120).await?;

    creator.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let listed = creator
        .sdk
        .list_payments(ListPaymentsRequest::default())
        .await?
        .payments;
    assert!(listed.is_empty(), "{listed:?}");
    let htlcs = creator
        .sdk
        .fetch_htlc_payments(FetchHtlcPaymentsRequest {
            payment_hash: held.payment_hash.clone(),
        })
        .await?
        .payments;
    assert!(htlcs.is_empty(), "{htlcs:?}");
    check_fee_shares(dev, &payment.id, held.fee_sats).await
}

#[test_log::test(tokio::test)]
async fn quoted_receives_on_dev() -> Result<()> {
    let Some(dev) = DevEnv::from_env() else {
        return Ok(());
    };
    let payer = dev.wallet(DevWalletOptions::default()).await?;
    dev.fund(&payer, RECEIVES_FUNDING_SATS).await?;

    a_quoted_receive_charges_the_payer_the_fee(&dev, &payer).await?;
    a_quoted_receive_with_fees_included_takes_the_fee_from_the_amount(&dev, &payer).await?;
    an_amountless_quoted_receive_takes_a_rate_of_what_is_sent(&dev, &payer).await?;
    a_receive_with_a_spark_address_is_not_quoted(&dev).await?;
    a_quoted_hodl_receive_is_claimed_by_its_payee(&dev, &payer).await?;
    a_quoted_hodl_receive_with_fees_included_is_claimed_for_the_amount_after_fees(&dev, &payer)
        .await?;
    a_receive_quoted_for_another_wallet_completes_for_its_payee(&dev, &payer).await?;
    a_hodl_receive_quoted_for_another_wallet_is_claimed_by_its_payee(&dev, &payer).await
}

#[test_log::test(tokio::test)]
async fn quoted_sends_on_dev() -> Result<()> {
    let Some(dev) = DevEnv::from_env() else {
        return Ok(());
    };
    let funder = dev.wallet(DevWalletOptions::default()).await?;
    dev.fund(&funder, SENDS_FUNDING_SATS).await?;
    let payer = dev.wallet(quoting()).await?;
    send_over_spark(&funder, &payer, SENDS_FUNDING_SATS - 12_000).await?;

    a_quoted_send_pays_the_invoice_and_the_fee(&dev, &payer).await?;
    a_quoted_send_pays_an_amountless_invoice(&dev, &payer).await?;
    a_fees_included_send_is_quoted_gross_and_spends_the_total(&dev, &payer).await?;
    a_quoted_send_pays_a_quoted_invoice(&dev, &payer).await?;
    a_quoted_send_pays_a_quoted_amountless_invoice(&dev, &payer).await?;
    a_quoted_send_commits_its_idempotency_key(&dev, &payer).await?;
    a_paid_prepare_response_sent_again_returns_its_payment(&dev, &payer).await?;
    a_refused_quoted_commit_is_committed_again(&dev, &funder).await?;
    a_retry_resumes_a_send_whose_commit_failed(&dev, &funder).await?;
    a_payout_wallet_sends_without_the_fee(&dev).await
}

/// A send committed after its quote expired, as when an app stops between the
/// preimage swap and the SSP request and resumes later: the operators hold the
/// swap whatever the quote's expiry. Waits out the quote's lifetime, so it runs
/// only when asked for.
#[test_log::test(tokio::test)]
#[ignore = "waits out a quote's five minute lifetime"]
async fn a_commit_after_the_quote_expires_on_dev() -> Result<()> {
    let Some(dev) = DevEnv::from_env() else {
        return Ok(());
    };
    let proxy = SspFaultProxy::start(
        &dev.spark_config.ssp_config.base_url,
        "RequestLightningSend",
    )
    .await?;
    proxy.start_failing();
    let payer = dev
        .wallet(DevWalletOptions {
            partner_jwt: true,
            ssp_base_url: Some(proxy.base_url()),
            ..Default::default()
        })
        .await?;
    dev.fund(&payer, 10_000).await?;
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let before = balance(&payer).await?;

    let response = invoice(&payee, Some(2_000), None).await?;
    let prepare_response = prepare(&payer, &response.payment_request, None).await?;
    let SendPaymentMethod::Bolt11Invoice {
        fee_quote: Some(fee_quote),
        lightning_fee_sats,
        ..
    } = &prepare_response.payment_method
    else {
        bail!("the send was not quoted");
    };
    let (expires_at, quoted_fee) = (fee_quote.expires_at, *lightning_fee_sats);
    let result = payer
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: None,
        })
        .await;
    info!(
        "Send while the SSP is unreachable: {:?}",
        result.as_ref().err()
    );
    info!(
        "Balance with the swap held: {} of {before}",
        balance(&payer).await?
    );

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let wait = expires_at.saturating_sub(now) + 10;
    info!("Waiting {wait}s for the quote to expire at {expires_at}");
    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    proxy.stop_failing();

    let outcome = wait_for(
        || async {
            payer.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let send = payer
                .sdk
                .list_payments(ListPaymentsRequest {
                    type_filter: Some(vec![PaymentType::Send]),
                    ..Default::default()
                })
                .await?
                .payments
                .into_iter()
                .next();
            let after = balance(&payer).await?;
            let status = send.as_ref().map(|p| p.status);
            info!(
                "After expiry: send {status:?}, balance {after} of {before}, commits {}",
                proxy.forwarded()
            );
            match status {
                Some(PaymentStatus::Completed) => Ok(format!("completed, balance {after}")),
                Some(PaymentStatus::Failed) if after == before => {
                    Ok("failed, balance restored".to_string())
                }
                _ => bail!("send {status:?}, balance {after} of {before}"),
            }
        },
        300,
    )
    .await;
    let commits = proxy.forwarded();
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    info!(
        "Commits reaching the SSP in the 30s after the outcome: {}",
        proxy.forwarded() - commits
    );
    let outcome = outcome?;
    info!("Commit after expiry: {outcome} (quoted fee {quoted_fee})");
    if outcome.starts_with("completed") {
        assert_eq!(received(&mut payee).await?.amount, 2_000);
    }
    Ok(())
}

/// A retry near its quote's expiry finds the pending send before quoting
/// again, so it needs no new quote: here none can be had. Waits out most of
/// the quote's lifetime, so it runs only when asked for.
#[test_log::test(tokio::test)]
#[ignore = "waits out most of a quote's five minute lifetime"]
async fn a_retry_near_the_quote_expiry_resumes_without_a_new_quote_on_dev() -> Result<()> {
    let Some(dev) = DevEnv::from_env() else {
        return Ok(());
    };
    let sends = SspFaultProxy::start(
        &dev.spark_config.ssp_config.base_url,
        "RequestLightningSend",
    )
    .await?;
    let quotes = SspFaultProxy::start(&sends.base_url(), "LightningSendQuote").await?;
    sends.start_failing();
    let payer = dev
        .wallet(DevWalletOptions {
            partner_jwt: true,
            ssp_base_url: Some(quotes.base_url()),
            ..Default::default()
        })
        .await?;
    dev.fund(&payer, 10_000).await?;
    let mut payee = dev.wallet(DevWalletOptions::default()).await?;
    let before = balance(&payer).await?;

    let response = invoice(&payee, Some(2_000), None).await?;
    let prepare_response = prepare(&payer, &response.payment_request, None).await?;
    let SendPaymentMethod::Bolt11Invoice {
        fee_quote: Some(fee_quote),
        lightning_fee_sats,
        ..
    } = &prepare_response.payment_method
    else {
        bail!("the send was not quoted");
    };
    let (expires_at, quoted_fee) = (fee_quote.expires_at, *lightning_fee_sats);
    let first = pay(&payer, prepare_response.clone()).await?;
    assert_unrequested_send(&first, 2_000, quoted_fee);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    // Inside the margin under which a send no longer commits the prepared quote.
    let wait = expires_at.saturating_sub(now).saturating_sub(30);
    info!("Waiting {wait}s, to 30s before the quote expires at {expires_at}");
    tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    quotes.start_failing();
    sends.stop_failing();

    let retried = payer
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: None,
        })
        .await;
    info!(
        "Retry near expiry: {:?}",
        retried.as_ref().map(|r| &r.payment.id)
    );
    // A resume on sync may run the send first, and the retry then finds it
    // being sent, or returns it. What it must not do is ask for a quote.
    let sends = || async {
        anyhow::Ok(
            payer
                .sdk
                .list_payments(ListPaymentsRequest {
                    type_filter: Some(vec![PaymentType::Send]),
                    ..Default::default()
                })
                .await?
                .payments,
        )
    };
    match &retried {
        Ok(_) => {}
        Err(SdkError::InvalidInput(msg)) if msg.contains("being sent") => {}
        Err(e) => bail!("the retry failed: {e:?}"),
    }

    let sent = wait_for(
        || async {
            payer.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let sends = sends().await?;
            match sends.as_slice() {
                [send] if send.status == PaymentStatus::Completed => Ok(send.clone()),
                _ => bail!("sends {sends:?}"),
            }
        },
        120,
    )
    .await?;
    assert_eq!(sent.amount, 2_000);
    assert_eq!(received(&mut payee).await?.amount, 2_000);
    assert_eq!(before - balance(&payer).await?, 2_000 + quoted_fee);
    Ok(())
}

/// A commit the SSP keeps refusing strands the leaves until the operators
/// release them, about an hour later. The SDK backs off between commits and
/// records the payment failed when the leaves come back. Runs for over an hour, so only when asked for.
#[test_log::test(tokio::test)]
#[ignore = "waits about an hour for stranded leaves to return"]
async fn a_refused_commit_fails_once_the_leaves_return_on_dev() -> Result<()> {
    let Some(dev) = DevEnv::from_env() else {
        return Ok(());
    };
    let proxy = SspFaultProxy::start(
        &dev.spark_config.ssp_config.base_url,
        "RequestLightningSend",
    )
    .await?;
    proxy.rewrite_requests(|body| {
        if let Some(total) = body.pointer_mut("/variables/input/committed_quote/total_sats") {
            *total = serde_json::json!(total.as_u64().unwrap_or_default() + 1);
        }
    });
    let payer = dev
        .wallet(DevWalletOptions {
            partner_jwt: true,
            ssp_base_url: Some(proxy.base_url()),
            ..Default::default()
        })
        .await?;
    dev.fund(&payer, 10_000).await?;
    let payee = dev.wallet(DevWalletOptions::default()).await?;
    let before = balance(&payer).await?;

    let response = invoice(&payee, Some(2_000), None).await?;
    let prepare_response = prepare(&payer, &response.payment_request, None).await?;
    let refused = pay(&payer, prepare_response).await?;
    info!("Refused commit: {refused:?}");
    assert_eq!(refused.status, PaymentStatus::Pending);

    let started = std::time::Instant::now();
    let outcome = wait_for(
        || async {
            payer.sdk.sync_wallet(SyncWalletRequest {}).await?;
            let send = payer
                .sdk
                .list_payments(ListPaymentsRequest {
                    type_filter: Some(vec![PaymentType::Send]),
                    ..Default::default()
                })
                .await?
                .payments
                .into_iter()
                .next();
            let after = balance(&payer).await?;
            let status = send.as_ref().map(|p| p.status);
            info!(
                "After {}s: send {status:?}, balance {after} of {before}, commits {}",
                started.elapsed().as_secs(),
                proxy.forwarded()
            );
            match status {
                Some(PaymentStatus::Failed) if after == before => Ok(()),
                _ => {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    bail!("send {status:?}, balance {after} of {before}")
                }
            }
        },
        100 * 60,
    )
    .await;
    let commits = proxy.forwarded();
    info!(
        "Stranded leaves: {:?} after {}s, {commits} commits",
        outcome.as_ref().err(),
        started.elapsed().as_secs()
    );
    outcome?;
    // Backing off from 30s doubling to 15 minutes keeps the commits to about
    // a dozen before the leaves return.
    assert!(commits <= 15, "{commits} commits");
    Ok(())
}
