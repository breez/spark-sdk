//! A measurement to run by hand, not a suite test: leaves many transfers waiting for
//! a wallet that is offline, connects it with empty storage and prints what an app
//! would see. Sizes come from `SCALE_TRANSFERS`, `SCALE_SENDERS` and
//! `SCALE_TIMEOUT_SECS`. Run it as one suite (docs/dev/build-and-test.md), with
//! `--ignored --nocapture` after the `--`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rstest::*;
use tracing::{info, warn};

const AMOUNT_SATS: u64 = 10;
const SEND_ATTEMPTS: usize = 4;

#[derive(Default)]
struct Events {
    synced: usize,
    pending: usize,
    succeeded: usize,
    first_succeeded_secs: Option<f64>,
    last_succeeded_secs: Option<f64>,
}

fn setting(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// `pending_claims` of a response, read through JSON so that this file also
/// compiles against a build whose responses have no such field, to compare with.
fn pending_claims<T: serde::Serialize>(response: &T) -> Option<u64> {
    serde_json::to_value(response)
        .ok()?
        .get("pending_claims")?
        .as_u64()
}

fn shown(value: Option<impl std::fmt::Display>) -> String {
    value.map_or_else(|| "n/a".to_string(), |value| value.to_string())
}

fn secs(value: Option<f64>) -> String {
    value.map_or_else(|| "n/a".to_string(), |value| format!("{value:.1}"))
}

async fn send_once(sender: &BreezSdk, address: &str) -> Result<()> {
    let prepare_response = sender
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: address.to_string(),
            },
            amount: Some(u128::from(AMOUNT_SATS)),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;
    sender
        .send_payment(SendPaymentRequest {
            prepare_response,
            options: None,
            idempotency_key: None,
        })
        .await?;
    Ok(())
}

/// Funds a new wallet and sends `count` transfers from it. Returns how many went out.
async fn send_from_new_wallet(
    env: &Environment,
    name: usize,
    address: &str,
    count: usize,
) -> Result<usize> {
    let mut sender = env.create_wallet().await?;
    ensure_funded(&mut sender, count as u64 * AMOUNT_SATS + 1_000).await?;

    let mut sent = 0;
    for index in 0..count {
        let mut attempt = 1;
        loop {
            match send_once(&sender.sdk, address).await {
                Ok(()) => {
                    sent += 1;
                    break;
                }
                Err(error) if attempt < SEND_ATTEMPTS => {
                    warn!("sender {name}: transfer {index} attempt {attempt} failed: {error}");
                    attempt += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err(error) => {
                    warn!("sender {name}: gave up on transfer {index}: {error}");
                    break;
                }
            }
        }
        if (index + 1) % 25 == 0 {
            println!("SCALE setup sender={name} sent={sent} of={count}");
        }
    }
    sender.sdk.disconnect().await?;
    Ok(sent)
}

#[rstest]
#[test_log::test(tokio::test)]
#[ignore = "a measurement to run by hand"]
async fn claim_backlog_scale(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    // A local stack claims the default within seconds, so the limit on how long a
    // sync waits for claims only shows with a few thousand, from more senders.
    let transfers = setting("SCALE_TRANSFERS", 300);
    let senders = setting("SCALE_SENDERS", 6).clamp(1, transfers.max(1));
    let timeout = Duration::from_secs(setting("SCALE_TIMEOUT_SECS", 1800) as u64);

    let seed: [u8; 32] = rand::random();
    let receiver = env.create_wallet_from_seed(seed, |_| {}).await?;
    let address = receiver
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;
    receiver.sdk.disconnect().await?;
    drop(receiver);

    let setup_started = Instant::now();
    let shares = (0..senders).map(|name| {
        let count = transfers / senders + usize::from(name < transfers % senders);
        send_from_new_wallet(&env, name, &address, count)
    });
    let mut sent = 0;
    for outcome in futures::future::join_all(shares).await {
        sent += outcome?;
    }
    let total_sats = sent as u64 * AMOUNT_SATS;
    println!(
        "SCALE setup done sent={sent} of={transfers} total_sats={total_sats} setup_secs={:.1}",
        setup_started.elapsed().as_secs_f64()
    );
    if sent == 0 {
        bail!("no transfer was sent");
    }

    // From here every wallet but the receiver is disconnected, so each "Received
    // SDK event" log line after this marker is one of the receiver's events.
    println!("SCALE receiver connect start");
    let started = Instant::now();
    let mut receiver = env.create_wallet_from_seed(seed, |_| {}).await?;
    let connect_secs = started.elapsed().as_secs_f64();
    let buffered_at_connect = receiver.events.len();

    let events = Arc::new(Mutex::new(Events::default()));
    let mut incoming = std::mem::replace(&mut receiver.events, tokio::sync::mpsc::channel(1).1);
    let counted = Arc::clone(&events);
    let drain = platform_utils::spawn(async move {
        while let Some(event) = incoming.recv().await {
            let at = started.elapsed().as_secs_f64();
            let mut events = counted.lock().unwrap();
            match event {
                SdkEvent::Synced => events.synced += 1,
                SdkEvent::PaymentPending { .. } => events.pending += 1,
                SdkEvent::PaymentSucceeded { .. } => {
                    events.succeeded += 1;
                    events.first_succeeded_secs.get_or_insert(at);
                    events.last_succeeded_secs = Some(at);
                }
                _ => {}
            }
        }
    });

    let mut sync_secs: Vec<f64> = Vec::new();
    let mut first_pending_claims = None;
    let mut claims_zero_secs = None;
    let mut balance_complete_secs = None;
    let mut payments_complete_secs = None;
    let mut done = false;

    while started.elapsed() < timeout {
        let sync_started = Instant::now();
        let synced = receiver.sdk.sync_wallet(SyncWalletRequest {}).await?;
        let sync_took = sync_started.elapsed().as_secs_f64();
        sync_secs.push(sync_took);

        let info = receiver
            .sdk
            .get_info(GetInfoRequest {
                ensure_synced: Some(false),
            })
            .await?;
        let payments = receiver
            .sdk
            .list_payments(ListPaymentsRequest {
                type_filter: Some(vec![PaymentType::Receive]),
                limit: Some(100_000),
                ..Default::default()
            })
            .await?
            .payments;
        let completed = payments
            .iter()
            .filter(|payment| payment.status == PaymentStatus::Completed)
            .count();
        let pending = payments
            .iter()
            .filter(|payment| payment.status == PaymentStatus::Pending)
            .count();

        let at = started.elapsed().as_secs_f64();
        let sync_claims = pending_claims(&synced);
        let info_claims = pending_claims(&info);
        if first_pending_claims.is_none() {
            first_pending_claims = sync_claims;
        }
        if claims_zero_secs.is_none() && sync_claims == Some(0) && info_claims == Some(0) {
            claims_zero_secs = Some(at);
        }
        if balance_complete_secs.is_none() && info.balance_sats == total_sats {
            balance_complete_secs = Some(at);
        }
        if payments_complete_secs.is_none() && completed == sent && pending == 0 {
            payments_complete_secs = Some(at);
        }
        let succeeded_events = events.lock().unwrap().succeeded;
        println!(
            "SCALE sample at={at:.1} sync_secs={sync_took:.2} sync_pending_claims={} \
             info_pending_claims={} balance={} completed={completed} pending={pending} \
             succeeded_events={succeeded_events}",
            shown(sync_claims),
            shown(info_claims),
            info.balance_sats,
        );

        if balance_complete_secs.is_some() && payments_complete_secs.is_some() {
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // Events for the last payments may still be on their way.
    tokio::time::sleep(Duration::from_secs(10)).await;
    let info = receiver
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?;
    receiver.sdk.disconnect().await?;
    drain.abort();

    let mut sorted = sync_secs.clone();
    sorted.sort_by(f64::total_cmp);
    let first_syncs: Vec<String> = sync_secs
        .iter()
        .take(5)
        .map(|took| format!("{took:.2}"))
        .collect();
    let events = events.lock().unwrap();
    println!(
        "SCALE RESULT done={done} transfers={sent} total_sats={total_sats} \
         final_balance={} connect_secs={connect_secs:.1} first_pending_claims={} \
         sync_calls={} first_sync_secs=[{}] median_sync_secs={:.2} max_sync_secs={:.2} \
         claims_zero_secs={} balance_complete_secs={} payments_complete_secs={} \
         events_buffered_at_connect={buffered_at_connect} synced_events={} \
         pending_events={} succeeded_events={} first_succeeded_secs={} \
         last_succeeded_secs={}",
        info.balance_sats,
        shown(first_pending_claims),
        sync_secs.len(),
        first_syncs.join(","),
        sorted.get(sorted.len() / 2).copied().unwrap_or_default(),
        sorted.last().copied().unwrap_or_default(),
        secs(claims_zero_secs),
        secs(balance_complete_secs),
        secs(payments_complete_secs),
        events.synced,
        events.pending,
        events.succeeded,
        secs(events.first_succeeded_secs),
        secs(events.last_succeeded_secs),
    );
    info!("scale run finished");

    if !done {
        bail!("the wallet did not report every transfer within {timeout:?}");
    }
    Ok(())
}
