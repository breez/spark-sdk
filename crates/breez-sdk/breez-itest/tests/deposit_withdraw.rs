use anyhow::Result;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use rstest::*;
use tokio::time::{Duration, sleep};
use tracing::{info, warn};

// ---------------------
// Local helpers
// ---------------------

#[cfg(not(feature = "local-itest"))]
async fn wait_for_transaction(env: &Environment, txid: &str) -> Result<bitcoin::Transaction> {
    for _ in 0..60 {
        if let Ok(tx) = env.transaction(txid).await {
            return Ok(tx);
        }
        sleep(Duration::from_secs(2)).await;
    }
    anyhow::bail!("transaction {txid} did not reach the chain")
}

/// The indexes of the outputs of `tx` that an spdk wallet with `receiver`'s
/// keys finds as its own. The wallet decides which inputs count from the
/// scripts of the outputs they spend, so the parents come from the chain.
#[cfg(not(feature = "local-itest"))]
async fn outputs_found_by_silent_payment_wallet(
    env: &Environment,
    tx: &bitcoin::Transaction,
    receiver: &silentpayments::receiving::Receiver,
    scan_secret: &bitcoin::secp256k1::SecretKey,
) -> Result<Vec<usize>> {
    use std::collections::{HashMap, HashSet};

    use bitcoin::secp256k1::XOnlyPublicKey;
    use silentpayments::utils::OutPoint;
    use silentpayments::utils::receiving::{
        calculate_ecdh_shared_secret, calculate_tweak_data, get_pubkey_from_input,
    };

    let mut input_keys = Vec::new();
    let mut outpoints = Vec::new();
    for input in &tx.input {
        let previous = input.previous_output;
        let parent = env.transaction(&previous.txid.to_string()).await?;
        let spent = parent
            .output
            .get(usize::try_from(previous.vout)?)
            .ok_or_else(|| anyhow::anyhow!("the parent of {previous} has no such output"))?;
        if let Some(key) = get_pubkey_from_input(
            input.script_sig.as_bytes(),
            &input.witness.to_vec(),
            spent.script_pubkey.as_bytes(),
        )? {
            input_keys.push(key);
        }
        outpoints.push(OutPoint::from_txid_and_vout(
            &previous.txid.to_string(),
            previous.vout,
        )?);
    }
    let tweak_data = calculate_tweak_data(&input_keys.iter().collect::<Vec<_>>(), &outpoints)?;
    let shared_secret = calculate_ecdh_shared_secret(&tweak_data, scan_secret);

    let taproot_outputs = tx
        .output
        .iter()
        .enumerate()
        .filter(|(_, output)| output.script_pubkey.is_p2tr())
        .map(|(index, output)| {
            let key = XOnlyPublicKey::from_slice(&output.script_pubkey.as_bytes()[2..])?;
            Ok((index, key))
        })
        .collect::<Result<Vec<_>>>()?;
    let keys: Vec<XOnlyPublicKey> = taproot_outputs.iter().map(|(_, key)| *key).collect();
    let found: HashSet<XOnlyPublicKey> = receiver
        .scan_transaction(&shared_secret, &keys)?
        .into_values()
        .flat_map(HashMap::into_keys)
        .collect();
    Ok(taproot_outputs
        .into_iter()
        .filter(|(_, key)| found.contains(key))
        .map(|(index, _)| index)
        .collect())
}

async fn wait_for_unclaimed_event(
    event_rx: &mut tokio::sync::mpsc::Receiver<SdkEvent>,
    timeout: u64,
) -> Result<Vec<DepositInfo>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("Timeout waiting for UnclaimedDeposits event");
        }
        match tokio::time::timeout(remaining, event_rx.recv()).await {
            Ok(Some(SdkEvent::UnclaimedDeposits { unclaimed_deposits })) => {
                return Ok(unclaimed_deposits);
            }
            Ok(Some(other)) => {
                warn!(
                    "Received other SDK event while waiting for failure: {:?}",
                    other
                );
                continue;
            }
            Ok(None) => anyhow::bail!("Event channel closed"),
            Err(_) => anyhow::bail!("Timeout waiting for UnclaimedDeposits event"),
        }
    }
}

/// Waits for `txid` to be announced through a `NewDeposits` event.
/// After an early claim is credited, the chain and the operators keep reporting
/// the UTXO until the provider spends it, so the deposit stays listed. Through
/// that window it must read as claimed rather than failed: it reaches
/// `Claimed` once the credit lands, never carries a claim error, is never named
/// by an `UnclaimedDeposits`, and is never deleted and re-announced. The watch
/// ends after `window` seconds, or after three syncs that find the deposit gone.
async fn assert_settled_while_reported(
    sdk: &BreezSdk,
    event_rx: &mut tokio::sync::mpsc::Receiver<SdkEvent>,
    txid: &str,
    window: u64,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(window);
    let mut went_absent = false;
    let mut syncs_while_absent = 0;
    let mut saw_claimed = false;
    while tokio::time::Instant::now() < deadline {
        while let Ok(event) = event_rx.try_recv() {
            if let SdkEvent::UnclaimedDeposits { unclaimed_deposits } = event {
                assert!(
                    !unclaimed_deposits.iter().any(|d| d.txid == txid),
                    "a credited early claim was reported as unclaimed: {unclaimed_deposits:?}"
                );
            }
        }
        let listed = sdk
            .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
            .await?
            .deposits;
        match listed.iter().find(|d| d.txid == txid) {
            Some(deposit) => {
                // Gone and then back means a claim deleted the row while the
                // operators were still reporting the UTXO, so the next pass
                // re-announced it and claimed it again.
                assert!(
                    !went_absent,
                    "the deposit was deleted and re-announced while still reported"
                );
                assert!(
                    deposit.claim_error.is_none(),
                    "a credited early claim recorded a claim error: {:?}",
                    deposit.claim_error
                );
                // A decline here is a second claim's rejection overwriting the
                // status the first claim left.
                assert!(
                    !matches!(
                        deposit.instant_claim_status,
                        Some(InstantClaimStatus::Declined { .. })
                    ),
                    "a credited early claim was marked declined"
                );
                saw_claimed |= matches!(
                    deposit.instant_claim_status,
                    Some(InstantClaimStatus::Claimed)
                );
            }
            // The provider spent the output and both sources stopped reporting it.
            // If the SDK deleted the row while the UTXO was still reported, its
            // next sync announces the deposit again.
            None => {
                went_absent = true;
                if syncs_while_absent == 3 {
                    break;
                }
                sdk.sync_wallet(SyncWalletRequest {}).await?;
                syncs_while_absent += 1;
                continue;
            }
        }
        sleep(POLL).await;
    }
    // Which branch held decides what the run proved: seeing the deposit marked
    // claimed verifies the mark, going absent only means the output was spent
    // before the first poll.
    info!("settled while reported: saw_claimed={saw_claimed} went_absent={went_absent}");
    assert!(
        saw_claimed || went_absent,
        "a credited deposit was never marked claimed"
    );
    Ok(())
}

/// Drives syncs instead of waiting on the background interval. The 0-conf window
/// on regtest is shorter than a sync tick, so discovery has to be pushed or the
/// deposit confirms first and there is nothing left to observe.
async fn sync_until_new_deposit(
    sdk: &BreezSdk,
    event_rx: &mut tokio::sync::mpsc::Receiver<SdkEvent>,
    txid: &str,
    timeout: u64,
) -> Result<DepositInfo> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    loop {
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("the deposit {txid} was never announced as a new deposit");
        }
        if let Err(e) = sdk.sync_wallet(SyncWalletRequest {}).await {
            warn!("sync while waiting for the mempool deposit failed: {e}");
        }
        while let Ok(event) = event_rx.try_recv() {
            if let SdkEvent::NewDeposits { new_deposits } = event
                && let Some(deposit) = new_deposits.into_iter().find(|d| d.txid == txid)
            {
                return Ok(deposit);
            }
        }
    }
}

async fn wait_for_new_deposit(
    event_rx: &mut tokio::sync::mpsc::Receiver<SdkEvent>,
    txid: &str,
    timeout: u64,
) -> Result<DepositInfo> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            anyhow::bail!("the mempool deposit {txid} was never announced as a new deposit");
        }
        match tokio::time::timeout(remaining, event_rx.recv()).await {
            Ok(Some(SdkEvent::NewDeposits { new_deposits })) => {
                if let Some(deposit) = new_deposits.into_iter().find(|d| d.txid == txid) {
                    return Ok(deposit);
                }
            }
            Ok(Some(_)) => continue,
            Ok(None) => anyhow::bail!("Event channel closed"),
            Err(_) => {
                anyhow::bail!("the mempool deposit {txid} was never announced as a new deposit")
            }
        }
    }
}

// ---------------------
// Tests
// ---------------------

/// Send on-chain from Alice to Bob's static deposit address and verify claim.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_onchain_withdraw_to_static_address(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;

    // Ensure Alice has enough funds for withdraw amount + fees
    ensure_funded(&mut alice, 120_000).await?;

    // Record Bob's initial balance
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let bob_initial = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    // Bob exposes a static deposit address
    let bob_address = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;
    info!("Bob deposit address: {}", bob_address);

    // Alice prepares and sends 15_000 sats on-chain to Bob
    let amount = 15_000u64;
    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_address.clone(),
            },
            amount: Some(amount as u128),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;

    let send_resp = alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: None,
            idempotency_key: None,
        })
        .await?;

    info!("Alice withdraw status: {:?}", send_resp.payment.status);
    assert!(matches!(send_resp.payment.method, PaymentMethod::Withdraw));
    assert!(matches!(send_resp.payment.payment_type, PaymentType::Send));
    let Some(PaymentDetails::Withdraw {
        destination_address,
        ..
    }) = &send_resp.payment.details
    else {
        anyhow::bail!(
            "expected withdraw details, got {:?}",
            send_resp.payment.details
        );
    };
    assert_eq!(destination_address, &bob_address);

    let stored_payment = alice
        .sdk
        .get_payment(GetPaymentRequest {
            payment_id: send_resp.payment.id.clone(),
        })
        .await?;
    assert!(matches!(
        stored_payment.payment.status,
        PaymentStatus::Pending
    ));

    // Trigger Bob sync and wait for receive + claim
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let recv_payment =
        wait_for_payment_succeeded_event(&mut bob.events, PaymentType::Receive, 180).await?;
    assert!(matches!(recv_payment.method, PaymentMethod::Deposit));
    assert!(
        matches!(recv_payment.details, Some(PaymentDetails::Deposit { .. })),
        "Deposit payment must have Deposit details: {:?}",
        recv_payment.details
    );

    info!("Bob deposit fees after claim: {}", recv_payment.fees);
    assert!(recv_payment.fees > 0);

    // Verify Bob's balance increased and no unclaimed deposits remain
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let bob_final = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    assert!(bob_final > bob_initial, "Bob's balance should increase");

    let unclaimed = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    assert!(
        unclaimed.is_empty(),
        "Unclaimed deposits should be empty after auto-claim"
    );

    Ok(())
}

// The local sspd does not support silent payment withdrawals.
#[cfg(not(feature = "local-itest"))]
#[rstest]
#[test_log::test(tokio::test)]
async fn test_onchain_withdraw_to_silent_payment_address(
    #[future] env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    let mut alice = env.create_wallet().await?;
    ensure_funded(&mut alice, 120_000).await?;

    let secp = bitcoin::secp256k1::Secp256k1::new();
    let scan_secret = bitcoin::secp256k1::SecretKey::from_slice(&[21; 32])?;
    let spend_key = bitcoin::secp256k1::SecretKey::from_slice(&[22; 32])?.public_key(&secp);
    let receiver = silentpayments::receiving::Receiver::new(
        silentpayments::SpVersion::ZERO,
        scan_secret.public_key(&secp),
        spend_key,
        silentpayments::receiving::Label::new(scan_secret, 0),
        silentpayments::Network::Regtest,
    )?;
    let address = receiver.receiving_code().to_string();
    info!("Silent payment address: {address}");

    // A BIP-353 record usually contains a URI like this one. The payer picks the
    // silent payment address, since the SDK cannot pay the BOLT12 offer.
    let uri = format!(
        "bitcoin:?sp={address}&lno=lno1zcss9mk8y3wkklfvevcrszlmu23kfrxh49px20665dqwmn4p72pksese"
    );
    let InputType::Bip21(bip_21) = alice.sdk.parse(&uri).await? else {
        anyhow::bail!("expected a BIP-21 URI");
    };
    let [
        InputType::SilentPaymentAddress(silent_payment),
        InputType::Bolt12Offer(_),
    ] = &bip_21.payment_methods[..]
    else {
        anyhow::bail!("unexpected payment methods: {:?}", bip_21.payment_methods);
    };

    let amount = 15_000u64;
    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: silent_payment.address.clone(),
            },
            amount: Some(u128::from(amount)),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;
    let SendPaymentMethod::BitcoinAddress {
        address: details, ..
    } = &prepare.payment_method
    else {
        anyhow::bail!(
            "expected an on-chain send, got {:?}",
            prepare.payment_method
        );
    };
    assert_eq!(details.address, address);

    let send_resp = alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: None,
            idempotency_key: None,
        })
        .await?;
    assert!(matches!(send_resp.payment.method, PaymentMethod::Withdraw));
    let Some(PaymentDetails::Withdraw {
        tx_id,
        vout,
        destination_address,
    }) = send_resp.payment.details
    else {
        anyhow::bail!(
            "expected withdraw details, got {:?}",
            send_resp.payment.details
        );
    };
    assert_eq!(vout, 0);
    assert_eq!(destination_address, address);

    // The recipient's wallet finds the payout without the SSP's proof.
    let tx = wait_for_transaction(&env, &tx_id).await?;
    assert_eq!(
        outputs_found_by_silent_payment_wallet(&env, &tx, &receiver, &scan_secret).await?,
        vec![0]
    );
    assert_eq!(tx.output[0].value.to_sat(), amount);

    Ok(())
}

/// Verify deposit fee limit blocks auto-claim then manually claim
#[rstest]
#[ignore]
#[test_log::test(tokio::test)]
async fn test_deposit_fee_manual_claim(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut bob = env.create_wallet_refusing_claim_fees().await?;

    // Acquire a static deposit address
    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    // Fund address via faucet; strict max fee blocks auto-claim
    let faucet = env.faucet()?;
    let fund_amount = 30_000u64;
    let txid = faucet.fund_address(&addr, fund_amount).await?;
    info!("Faucet txid: {}", txid);

    // Start sync and wait for UnclaimedDeposits due to fee limit
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let failed = wait_for_unclaimed_event(&mut bob.events, 180).await?;
    assert!(!failed.is_empty());
    let (txid_found, vout) = {
        let d = failed
            .iter()
            .find(|d| d.txid == txid)
            .expect("deposit should appear in failed list");
        (d.txid.clone(), d.vout)
    };

    // Verify deposit is listed as unclaimed with claim_error
    let deposits = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    let dep = deposits
        .iter()
        .find(|d| d.txid == txid_found && d.vout == vout)
        .expect("unclaimed deposit not found");
    assert!(dep.claim_error.is_some(), "Expected claim_error to be set");

    // Manually claim with permissive fee
    let claim_resp = bob
        .sdk
        .claim_deposit(ClaimDepositRequest {
            txid: txid_found.clone(),
            vout,
            max_fee: Some(MaxFee {
                onchain: MaxOnchainFee::Fixed { amount: 100_000 },
                proportional_ppm: None,
                fixed_sats: None,
            }),
        })
        .await?;
    // A standard (mature) claim settles synchronously and returns the payment.
    let ClaimDepositOutcome::Settled { payment } = claim_resp.outcome else {
        panic!("standard claim should settle: {:?}", claim_resp.outcome)
    };
    assert!(matches!(payment.payment_type, PaymentType::Receive));
    assert!(matches!(payment.method, PaymentMethod::Deposit));
    assert!(
        matches!(
            &payment.details,
            Some(PaymentDetails::Deposit { vout: v, .. }) if *v == vout
        ),
        "Manual claim payment must carry vout={vout}: {:?}",
        payment.details
    );

    // After manual claim, deposit should be removed from unclaimed list
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let deposits_after_claim = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    assert!(
        !deposits_after_claim
            .iter()
            .any(|d| d.txid == txid_found && d.vout == vout),
        "Deposit should be removed after successful claim"
    );

    Ok(())
}

/// A ceiling passed to `claim_deposit` is recorded on the deposit and governs
/// later automatic attempts, so an app can raise one deposit above the configured
/// ceiling to have it claimed early, or lower one to hold it to maturity.
///
/// Asserts the storage contract rather than the claim outcome, which keeps it
/// independent of whether the deposit matures before the claim lands.
#[rstest]
#[ignore]
#[test_log::test(tokio::test)]
async fn test_claim_deposit_records_the_max_fee(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut bob = env.create_wallet_refusing_claim_fees().await?;

    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    let faucet = env.faucet()?;
    let txid = faucet.fund_address(&addr, 30_000u64).await?;
    info!("Faucet txid: {}", txid);

    let deposit = sync_until_new_deposit(&bob.sdk, &mut bob.events, &txid, 180).await?;
    let vout = deposit.vout;
    // Read the baseline from storage: the event's DepositInfo is built from the
    // UTXO, so its max_claim_fee is None whatever the row holds.
    let stored = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits
        .into_iter()
        .find(|d| d.txid == txid && d.vout == vout)
        .expect("the discovered deposit should be listed");
    assert_eq!(
        stored.max_claim_fee, None,
        "a newly discovered deposit runs under the configured ceiling"
    );

    // A ceiling below what either claim costs. Nothing is claimed, but the ceiling
    // it was held to is what the deposit now stands at. Whether that comes back as
    // a deferral or an error depends on whether the deposit has matured yet, which
    // is a race on regtest, so this asserts only that nothing was claimed.
    let ceiling = MaxFee {
        onchain: MaxOnchainFee::Fixed { amount: 1 },
        proportional_ppm: None,
        fixed_sats: None,
    };
    let refused = bob
        .sdk
        .claim_deposit(ClaimDepositRequest {
            txid: txid.clone(),
            vout,
            max_fee: Some(ceiling.clone()),
        })
        .await;
    match &refused {
        Ok(resp) => {
            assert!(
                matches!(resp.outcome, ClaimDepositOutcome::Deferred { .. }),
                "a 1 sat ceiling cannot cover any claim: {:?}",
                resp.outcome
            );
        }
        Err(e) => info!("Claim at maturity refused as expected: {e}"),
    }

    let deposits = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    let dep = deposits
        .iter()
        .find(|d| d.txid == txid && d.vout == vout)
        .expect("deposit should still be listed");
    assert_eq!(
        dep.max_claim_fee,
        Some(ceiling),
        "the ceiling stands even though no claim was made under it"
    );

    // Claiming with no ceiling means "the wallet defaults", which retires the one
    // standing on the deposit.
    let cleared = bob
        .sdk
        .claim_deposit(ClaimDepositRequest {
            txid: txid.clone(),
            vout,
            max_fee: None,
        })
        .await;
    info!("Claim under the configured ceiling: {cleared:?}");

    let deposits = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    // The fixture's configured ceiling is too strict to claim this deposit, so the
    // row is still there to assert on. Assert that rather than skipping the check
    // when it is not, which would let the clearing go untested.
    let dep = deposits
        .iter()
        .find(|d| d.txid == txid && d.vout == vout)
        .expect("a claim refused by the strict configured ceiling leaves the deposit listed");
    assert_eq!(
        dep.max_claim_fee, None,
        "claiming without a ceiling clears the one standing on the deposit"
    );

    Ok(())
}

/// Test sending full balance to Bitcoin address with speed selection
#[rstest]
#[test_log::test(tokio::test)]
async fn test_send_all_to_bitcoin_address(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut alice = env.create_wallet().await?;
    let bob = env.create_wallet().await?;

    // Fund Alice with exactly a known amount
    let funding_amount = 50_000u64;
    receive_and_fund(&mut alice, funding_amount, false).await?;

    // Get Alice's initial balance (less than funding_amount due to claim fees)
    alice.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let alice_initial = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    info!("Alice initial balance: {} sats", alice_initial);
    assert!(alice_initial > 0, "Alice should have been funded");

    // Bob exposes a static deposit address
    let bob_address = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;
    info!("Bob deposit address: {}", bob_address);

    // Alice gets her balance to prepare FeesIncluded payment
    let alice_balance = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(true),
        })
        .await?
        .balance_sats;

    // Alice prepares FeesIncluded (all balance)
    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_address.clone(),
            },
            amount: Some(alice_balance as u128),
            token_identifier: None,
            conversion_options: None,
            fee_policy: Some(FeePolicy::FeesIncluded),
        })
        .await?;

    // Get fee quote from prepare response
    let SendPaymentMethod::BitcoinAddress { fee_quote, .. } = &prepare.payment_method else {
        panic!("Expected BitcoinAddress payment method");
    };
    info!(
        "Fee estimates - Fast: {}, Medium: {}, Slow: {}",
        fee_quote.speed_fast.total_fee_sat(),
        fee_quote.speed_medium.total_fee_sat(),
        fee_quote.speed_slow.total_fee_sat()
    );

    // Verify fee_policy is FeesIncluded
    assert!(
        matches!(prepare.fee_policy, FeePolicy::FeesIncluded),
        "Fee policy should be FeesIncluded"
    );
    info!(
        "FeesIncluded prepared with fast fee: {} sats",
        fee_quote.speed_fast.total_fee_sat()
    );

    // Send the full balance with Fast speed
    let send_resp = alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::BitcoinAddress {
                confirmation_speed: OnchainConfirmationSpeed::Fast,
            }),
            idempotency_key: None,
        })
        .await?;

    info!("Alice withdraw status: {:?}", send_resp.payment.status);
    assert!(matches!(send_resp.payment.method, PaymentMethod::Withdraw));

    // Verify Alice's balance is now 0
    alice.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let alice_final = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    info!("Alice final balance: {} sats", alice_final);
    assert_eq!(alice_final, 0, "Alice's balance should be fully spent");

    Ok(())
}

/// Verify deposit no fee blocks auto-claim, refund below the minimum relay fee is rejected, then refund succeeds with valid fee
#[rstest]
#[ignore]
#[test_log::test(tokio::test)]
async fn test_deposit_fee_refund(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut bob = env.create_wallet_without_claim_fee_ceiling().await?;

    // Acquire a static deposit address
    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    // Fund address via faucet; no max fee blocks auto-claim
    let faucet = env.faucet()?;
    let fund_amount = 25_000u64;
    let txid = faucet.fund_address(&addr, fund_amount).await?;
    info!("Faucet txid: {}", txid);

    // Start sync and wait for UnclaimedDeposits due to no fee set
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let failed = wait_for_unclaimed_event(&mut bob.events, 180).await?;
    assert!(!failed.is_empty());

    // Get current unclaimed deposit (use the new txid)
    let deposits = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    let dep = deposits
        .iter()
        .find(|d| d.txid == txid)
        .cloned()
        .expect("unclaimed deposit not found");

    // Refund to the same static address (acceptable for test), with a fee below
    // 1 sat/vB for the 111 vbyte refund to a taproot address
    let refund_dest = addr.clone();
    let result_below_min = bob
        .sdk
        .refund_deposit(RefundDepositRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
            destination_address: refund_dest.clone(),
            fee: Fee::Fixed { amount: 50 }, // Below minimum threshold
        })
        .await;

    // Assert the refund was rejected with minimum fee threshold error
    assert!(
        result_below_min.is_err(),
        "Expected refund to fail with fee below minimum"
    );
    let err = result_below_min.unwrap_err();
    let err_msg = format!("{:?}", err);
    assert!(
        err_msg.contains("fee must be at least 111 sats"),
        "Expected error message about minimum fee, got: {}",
        err_msg
    );
    info!(
        "Refund correctly rejected with fee below minimum: {}",
        err_msg
    );

    // Refund to the same static address (acceptable for test), with valid fee
    let refund = bob
        .sdk
        .refund_deposit(RefundDepositRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
            destination_address: refund_dest,
            fee: Fee::Fixed { amount: 500 },
        })
        .await?;
    info!("Refunded deposit with tx_id: {}", refund.tx_id);

    // Sync and assert the unclaimed deposit shows refund tx id or is removed post-confirmation
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    // give a brief moment for chain status to process
    sleep(Duration::from_secs(2)).await;
    let deposits_after_refund = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    if let Some(updated) = deposits_after_refund
        .iter()
        .find(|d| d.txid == dep.txid && d.vout == dep.vout)
    {
        assert_eq!(updated.refund_tx_id.as_deref(), Some(refund.tx_id.as_str()));
        // The broadcast succeeded, so the refund is recorded as on the network
        // rather than still pending.
        assert_eq!(updated.refund_state, Some(RefundState::Broadcast));
    } else {
        // already removed (confirmed); acceptable
    }

    // The rest exercises replacing that refund, which only applies while it is
    // still unconfirmed. Once it confirms there is nothing left to replace.
    if env.transaction(&refund.tx_id).await.is_err() {
        info!(
            "Refund {} already left the mempool, skipping replacement",
            refund.tx_id
        );
        return Ok(());
    }

    // An underpriced replacement is rejected before it can overwrite the stored
    // refund, which is still the wallet's way out of this deposit.
    let cheaper = bob
        .sdk
        .refund_deposit(RefundDepositRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
            destination_address: addr.clone(),
            fee: Fee::Fixed { amount: 600 },
        })
        .await;
    match cheaper {
        Err(SdkError::RefundReplacementFeeTooLow {
            pending_fee_sats,
            required_fee_sats,
            ..
        }) => {
            assert_eq!(pending_fee_sats, 500);
            assert!(
                required_fee_sats > 600,
                "600 sats was accepted against a required {required_fee_sats}"
            );
        }
        other => panic!("Expected RefundReplacementFeeTooLow, got {other:?}"),
    }
    let unchanged = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits
        .into_iter()
        .find(|d| d.txid == dep.txid && d.vout == dep.vout)
        .expect("deposit dropped after a rejected replacement");
    assert_eq!(
        unchanged.refund_tx_id.as_deref(),
        Some(refund.tx_id.as_str())
    );

    // A replacement that outbids it is accepted. The refund is a v3 (TRUC)
    // transaction, so it is replaceable even though it does not signal BIP125.
    let replacement = bob
        .sdk
        .refund_deposit(RefundDepositRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
            destination_address: addr.clone(),
            fee: Fee::Fixed { amount: 3_000 },
        })
        .await?;
    assert_ne!(replacement.tx_id, refund.tx_id);
    info!(
        "Replaced refund {} with {}",
        refund.tx_id, replacement.tx_id
    );

    let replaced = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits
        .into_iter()
        .find(|d| d.txid == dep.txid && d.vout == dep.vout)
        .expect("deposit dropped after a successful replacement");
    assert_eq!(
        replaced.refund_tx_id.as_deref(),
        Some(replacement.tx_id.as_str())
    );
    assert_eq!(replaced.refund_state, Some(RefundState::Broadcast));

    // The replacement is on the network and the refund it displaced is gone,
    // allowing for propagation to the mempool API.
    let mut evicted = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while tokio::time::Instant::now() < deadline {
        let has_replacement = env.transaction(&replacement.tx_id).await.is_ok();
        if has_replacement && env.transaction(&refund.tx_id).await.is_err() {
            evicted = true;
            break;
        }
        sleep(POLL).await;
    }
    assert!(
        evicted,
        "replacement {} did not displace {}",
        replacement.tx_id, refund.tx_id
    );

    Ok(())
}

/// Tests refund with a low deposit amount (1634 sats) using fee rate.
#[rstest]
#[ignore]
#[tokio::test]
async fn test_deposit_low_amount_refund_fee_rate(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet_without_claim_fee_ceiling().await?;

    // Ensure Alice has enough funds
    ensure_funded(&mut alice, 10_000).await?;

    // Bob acquires a static deposit address
    let bob_address = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;
    info!("Bob deposit address: {}", bob_address);

    // Alice sends a low amount (1634 sats) to Bob's deposit address
    let fund_amount = 1634u64;
    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_address.clone(),
            },
            amount: Some(fund_amount as u128),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;

    let send_resp = alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::BitcoinAddress {
                confirmation_speed: OnchainConfirmationSpeed::Fast,
            }),
            idempotency_key: None,
        })
        .await?;
    info!(
        "Alice sent {} sats to Bob, status: {:?}",
        fund_amount, send_resp.payment.status
    );

    // Sync Bob and wait for UnclaimedDeposits (no fee set blocks auto-claim)
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let failed = wait_for_unclaimed_event(&mut bob.events, 180).await?;
    assert!(!failed.is_empty());

    // Get the unclaimed deposit
    let deposits = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    let dep = deposits
        .iter()
        .find(|d| d.amount_sats == fund_amount)
        .cloned()
        .expect("unclaimed deposit not found");

    // Refund at the minimum relay fee rate, which the fee floor must accept
    let refund = bob
        .sdk
        .refund_deposit(RefundDepositRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
            destination_address: bob_address,
            fee: Fee::Rate { sat_per_vbyte: 1 },
        })
        .await?;
    info!(
        "Low amount refund succeeded with fee rate, tx_id: {}",
        refund.tx_id
    );

    Ok(())
}

/// A deposit whose credit after the claim fee falls below the dust limit is
/// reported as `DepositTooSmall` by the automatic claim, the quote and a manual
/// claim alike. The faucet sends no less than 1000 sats, so Alice sends it.
/// Deployed only: it pins the live SSP's claim fee and its refusal.
#[cfg(not(feature = "local-itest"))]
#[rstest]
#[test_log::test(tokio::test)]
async fn test_deposit_too_small_to_claim(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let mut alice = env.create_wallet().await?;
    let mut bob = env.create_wallet().await?;
    ensure_funded(&mut alice, 5_000).await?;

    let bob_address = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    // Regtest charges 99 sats to claim, leaving 241: below the 330 sat dust limit.
    let fund_amount = 340u64;
    let prepare = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::Input {
                input: bob_address.clone(),
            },
            amount: Some(fund_amount as u128),
            token_identifier: None,
            conversion_options: None,
            fee_policy: None,
        })
        .await?;
    alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepare,
            options: Some(SendPaymentOptions::BitcoinAddress {
                confirmation_speed: OnchainConfirmationSpeed::Fast,
            }),
            idempotency_key: None,
        })
        .await?;

    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let unclaimed = wait_for_unclaimed_event(&mut bob.events, 300).await?;
    let dep = unclaimed
        .iter()
        .find(|d| d.amount_sats == fund_amount)
        .cloned()
        .expect("unclaimed deposit not found");
    assert!(
        matches!(
            &dep.claim_error,
            Some(DepositClaimError::DepositTooSmall { tx, vout }) if *tx == dep.txid && *vout == dep.vout
        ),
        "unexpected claim error: {:?}",
        dep.claim_error
    );

    let quote = bob
        .sdk
        .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
        })
        .await;
    assert!(
        matches!(quote, Err(SdkError::DepositTooSmall { .. })),
        "unexpected quote: {quote:?}"
    );

    let claim = bob
        .sdk
        .claim_deposit(ClaimDepositRequest {
            txid: dep.txid.clone(),
            vout: dep.vout,
            max_fee: Some(MaxFee {
                onchain: MaxOnchainFee::Fixed { amount: 100_000 },
                proportional_ppm: None,
                fixed_sats: None,
            }),
        })
        .await;
    assert!(
        matches!(claim, Err(SdkError::DepositTooSmall { .. })),
        "unexpected claim: {claim:?}"
    );

    Ok(())
}

/// Verify deposits to multiple rotated addresses are all discovered and claimed.
///
/// This test:
/// 1. Generates several deposit addresses (each call rotates to a new one)
/// 2. Funds the first (oldest) and last (newest) address via faucet
/// 3. Waits until both deposits are claimed by polling balance
#[rstest]
#[test_log::test(tokio::test)]
async fn test_deposits_to_multiple_addresses(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let alice = env.create_wallet().await?;

    // Generate several deposit addresses; each call rotates to a new one.
    let mut addresses = Vec::new();
    for _ in 0..5 {
        let addr = alice
            .sdk
            .receive_payment(ReceivePaymentRequest {
                payment_method: ReceivePaymentMethod::BitcoinAddress {
                    new_address: Some(true),
                },
            })
            .await?
            .payment_request;
        info!("Generated deposit address: {}", addr);
        addresses.push(addr);
    }

    // All addresses must be distinct.
    let unique: std::collections::HashSet<&String> = addresses.iter().collect();
    assert_eq!(
        unique.len(),
        addresses.len(),
        "Every new address should be unique"
    );

    // Calling with new_address=false (or None) should return the same address.
    let reused_1 = alice
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress {
                new_address: Some(false),
            },
        })
        .await?
        .payment_request;
    let reused_2 = alice
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;
    assert_eq!(
        reused_1, reused_2,
        "new_address=false and None should return the same address"
    );
    // The reused address should match the last one obtained with new_address=true.
    assert_eq!(
        reused_1,
        *addresses.last().unwrap(),
        "new_address=false should return the latest address"
    );

    let first_addr = &addresses[0];
    let last_addr = addresses.last().unwrap();
    info!("Funding oldest ({}) and newest ({})", first_addr, last_addr);

    // Fund both the oldest and the newest address.
    let faucet = env.faucet()?;
    let amount_first = 20_000u64;
    let amount_last = 30_000u64;
    let txid_first = faucet.fund_address(first_addr, amount_first).await?;
    let txid_last = faucet.fund_address(last_addr, amount_last).await?;
    info!("Faucet txids: first={}, last={}", txid_first, txid_last);

    // Wait until balance reflects both deposits (minus claim fees).
    let expected_min = amount_first + amount_last - 1_000;
    wait_for_balance(&alice.sdk, Some(expected_min), None, 200).await?;

    let info = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(true),
        })
        .await?;
    info!("Final balance: {} sats", info.balance_sats);

    // No unclaimed deposits should remain.
    let unclaimed = alice
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    assert!(
        unclaimed.is_empty(),
        "All deposits should be auto-claimed, but found: {:?}",
        unclaimed
    );

    Ok(())
}

/// Whether an instant claim has taken the deposit `txid` funded: one still
/// settling, or one whose credit has arrived.
async fn instant_claim_made(sdk: &BreezSdk, txid: &str) -> Result<bool> {
    let deposits = sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    Ok(deposits.iter().any(|deposit| {
        deposit.txid == txid
            && matches!(
                deposit.instant_claim_status,
                Some(InstantClaimStatus::Submitted { .. } | InstantClaimStatus::Claimed)
            )
    }))
}

/// Manual instant claim path, end to end against the deployed SSP: it exercises
/// the ported user statement, the ECIES key-share transport, and the claim
/// mutation. A configured `max_deposit_claim_fee` of 0 keeps the SDK from claiming
/// the deposit on its own, both instantly and at maturity, until the SDK records
/// the ceiling of the test's `claim_deposit` call for the deposit. From then on the
/// SDK's background sync can claim the deposit with that ceiling too, and the test
/// accepts a claim the sync submits.
///
/// It reads the vout straight from the funding tx to claim as early as possible,
/// but the claim does not depend on winning that race: a deposit that confirms
/// first is claimed at the shallowest plan the SSP still offers. Only a quote with
/// no fulfillment plans leaves nothing to assert, and the test skips. Otherwise
/// it asserts no synchronous payment, a credited balance net of the SSP spread,
/// and the deposit leaving the unclaimed list. A rejected statement is neither of
/// those nor transient, so it fails fast. Requires faucet creds and the deployed
/// regtest SSP to have instant claims enabled.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_manual_instant_deposit_claim(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let bob = env.create_wallet_refusing_claim_fees().await?;

    let start_balance = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    let faucet = env.faucet()?;
    let fund_amount = 50_000u64;

    // Static deposit address.
    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    // Fund it and read the vout straight from the funding tx. Waiting for the SDK
    // to list the deposit is too slow: the operators mark it mature within the
    // indexing window, so by then the 0-conf window is already gone.
    let txid = faucet.fund_address(&addr, fund_amount).await?;
    info!("Funded static deposit, txid: {txid}");
    let tx = env.transaction(&txid).await?;
    let vout = tx
        .output
        .iter()
        .enumerate()
        .find(|(_, o)| {
            bitcoin::Address::from_script(&o.script_pubkey, bitcoin::Network::Regtest)
                .is_ok_and(|a| a.to_string() == addr)
        })
        .map(|(i, _)| i as u32)
        .expect("funding tx has no output paying the deposit address");

    // Claim instantly, retrying only while the SSP indexes the mempool tx, and stop
    // once an instant claim has taken the deposit, whichever claim made it. A
    // quote with no fulfillment plans leaves nothing to claim: skip. Any other
    // error (a rejected statement, the failure worth catching) fails fast.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let claim_resp = loop {
        if instant_claim_made(&bob.sdk, &txid).await? {
            break ClaimDepositResponse {
                outcome: ClaimDepositOutcome::Submitted,
            };
        }
        match bob
            .sdk
            .claim_deposit(ClaimDepositRequest {
                txid: txid.clone(),
                vout,
                // regtest quotes a 0-conf plan, whose spread carries a 3% term:
                // ~1_700 sats at 50k, so the ceiling has to clear that.
                max_fee: Some(MaxFee {
                    onchain: MaxOnchainFee::Fixed { amount: 3_000 },
                    proportional_ppm: None,
                    fixed_sats: None,
                }),
            })
            .await
        {
            Ok(resp) => break resp,
            // Three transient stages: the SSP has not indexed the tx yet
            // ("Transaction not found"), it has but the UTXO is not deep enough
            // on every operator yet ("...confirmations..."), and a background
            // sync pass holds the deposit's claim guard. Retry only those. A
            // submission rejection phrased with "not found" (unknown/consumed
            // quote) falls through and fails fast.
            Err(e)
                if matches!(e, SdkError::DepositClaimInProgress { .. }) || {
                    let msg = e.to_string().to_lowercase();
                    msg.contains("transaction not found") || msg.contains("confirmation")
                } =>
            {
                if tokio::time::Instant::now() >= deadline {
                    warn!(
                        "SKIP test_manual_instant_deposit_claim: deposit was not claimable within timeout"
                    );
                    return Ok(());
                }
                info!("instant claim not ready yet, retrying: {e}");
                // Poll tightly: the window closes as soon as the deposit matures
                // (regtest mines fast), so claim as early as the SSP allows.
                sleep(POLL).await;
            }
            // A call that failed transiently still recorded its fee ceiling, which
            // lets a background sync pass claim the deposit first. The SDK reports
            // that as an error, since this call's claim did not happen.
            Err(e) if e.to_string().contains("already been claimed") => {
                warn!(
                    "SKIP early-claim assertions: a background sync pass claimed the deposit \
                     first, with the fee ceiling an earlier attempt recorded"
                );
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    };
    // Which path the claim took is decided by maturity and by what the provider
    // offers, not by the caller, and on regtest a deposit matures at one
    // confirmation. Winning the race to claim early is therefore not guaranteed,
    // and only a submitted early claim leaves anything for the assertions below.
    match &claim_resp.outcome {
        ClaimDepositOutcome::Submitted => {}
        ClaimDepositOutcome::Settled { .. } => {
            warn!(
                "SKIP early-claim assertions: the deposit matured before the claim \
                 landed, so it settled at maturity"
            );
            return Ok(());
        }
        ClaimDepositOutcome::Deferred { reason } => {
            warn!("SKIP early-claim assertions: no early claim was made ({reason:?})");
            return Ok(());
        }
    }

    // Mark-not-delete contract. claim_deposit marks the deposit Submitted, creating
    // the row first if the background sync has not (the create-if-missing path), so
    // right after the call the deposit is present and Submitted. It leaves the
    // list once the credit settles, which the poll below waits for, so it is
    // checked here first.
    let deposits = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits;
    let dep = deposits
        .iter()
        .find(|d| d.txid == txid)
        .expect("a submitted instant claim must be listed (created and marked)");
    assert!(
        matches!(
            dep.instant_claim_status,
            Some(InstantClaimStatus::Submitted { .. } | InstantClaimStatus::Claimed)
        ),
        "instant-claimed deposit must be marked Submitted or Claimed: {:?}",
        dep.instant_claim_status
    );

    // Poll until the async credit settles. This is the end-to-end proof: the SSP
    // accepted the signed statement, key share, and claim, and fronted the credit.
    let balance = wait_for_balance(&bob.sdk, Some(start_balance + 1), None, 180).await?;
    info!("Manual instant credit settled: {balance} (was {start_balance})");
    // Instant credit takes the SSP spread, so it is below the funded amount.
    assert!(
        balance < start_balance + fund_amount,
        "instant credit should be below the funded amount (SSP spread): {balance}"
    );

    Ok(())
}

/// The claim quote API against the deployed SSP and a real chain, which is the
/// only place its two unknowns can be answered: whether the SSP will quote a
/// claim at maturity for a deposit that has not matured (and so whether the
/// estimate fallback is the normal path or the exception), and whether the
/// confirmation count derived from the chain tip is sane.
///
/// Polls until the SSP has indexed the funding tx and offers an early claim,
/// since before that the quote is all fallbacks and asserts little. If it never
/// does, the invariants that do not depend on it are still checked.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_fetch_claim_deposit_quote(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    let bob = env.create_wallet_refusing_claim_fees().await?;
    let faucet = env.faucet()?;
    let fund_amount = 50_000u64;

    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    let txid = faucet.fund_address(&addr, fund_amount).await?;
    info!("Funded static deposit, txid: {txid}");
    let tx = env.transaction(&txid).await?;
    let vout = tx
        .output
        .iter()
        .enumerate()
        .find(|(_, o)| {
            bitcoin::Address::from_script(&o.script_pubkey, bitcoin::Network::Regtest)
                .is_ok_and(|a| a.to_string() == addr)
        })
        .map(|(i, _)| i as u32)
        .expect("funding tx has no output paying the deposit address");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let quote = loop {
        let quote = bob
            .sdk
            .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
                txid: txid.clone(),
                vout,
            })
            .await?;
        // Stop as soon as there is nothing left to wait for: an early claim is
        // only ever offered before maturity, so once the deposit matures the
        // answer will not change. regtest matures at one confirmation, so losing
        // this race to the next block is routine rather than a failure.
        if quote.instant.is_some()
            || quote.confirmations >= quote.mature.confirmations_required
            || tokio::time::Instant::now() >= deadline
        {
            break quote;
        }
        sleep(POLL).await;
    };
    info!("Deposit claim quote: {quote:?}");

    assert_eq!(
        quote.amount_sats, fund_amount,
        "the quote prices the funded UTXO"
    );
    // Freshly funded, so it is at most a block or two deep.
    assert!(
        quote.confirmations <= 2,
        "unexpected depth for a just-funded deposit: {}",
        quote.confirmations
    );

    // Waiting always has an answer, real or estimated, and always costs something.
    // regtest matures at 1 confirmation, unlike mainnet's 3.
    assert_eq!(quote.mature.confirmations_required, 1);
    assert!(quote.mature.fee_sats > 0, "a claim is never free");
    assert_eq!(
        quote.mature.credit_amount_sats,
        fund_amount - quote.mature.fee_sats
    );

    match &quote.instant {
        Some(instant) => {
            // Only ever offered when it credits strictly sooner than waiting would.
            // The provider's shallowest plan often lands at maturity's depth, and
            // that is filtered out rather than shown as a choice worth nothing.
            assert!(
                instant.confirmations_required < quote.mature.confirmations_required,
                "an early claim was offered at maturity's own depth ({}), which buys \
                 no time",
                instant.confirmations_required
            );
            assert!(
                instant.fee_sats > quote.mature.fee_sats,
                "claiming early costs more than waiting: {} vs {}",
                instant.fee_sats,
                quote.mature.fee_sats
            );
            assert!(!instant.is_estimate, "an offered plan is a real quote");
            assert_eq!(instant.credit_amount_sats, fund_amount - instant.fee_sats);
        }
        None => warn!(
            "SKIP early-claim assertions: no early claim on offer at {} confirmations \
             (maturity {}), either matured before the first quote or the provider \
             declined to front it",
            quote.confirmations, quote.mature.confirmations_required
        ),
    }

    // The estimate is only needed while the provider refuses to quote, so pair it
    // with the real quote once the deposit matures. The two numbers are logged
    // together because the estimate is derived from on-chain fees alone and has
    // no calibration against what the provider actually charges.
    let estimate = quote.mature.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let matured = loop {
        let quote = bob
            .sdk
            .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
                txid: txid.clone(),
                vout,
            })
            .await?
            .mature;
        if !quote.is_estimate {
            break Some(quote);
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        sleep(POLL).await;
    };

    match matured {
        Some(matured) => {
            info!(
                "mature claim fee: estimated {} sats, provider quoted {} sats",
                estimate.fee_sats, matured.fee_sats
            );
            assert!(matured.fee_sats > 0, "a claim is never free");
            assert_eq!(
                matured.credit_amount_sats,
                fund_amount - matured.fee_sats,
                "the real quote's credit must reconcile with its fee"
            );
        }
        None => warn!(
            "SKIP estimate calibration: the provider never quoted a claim at maturity \
             within the timeout (estimated {} sats)",
            estimate.fee_sats
        ),
    }

    // Does a plan's `confirmations_required` track the deposit's actual depth, or
    // is it a fixed floor? Quote once the deposit is several blocks deep: a plan
    // still reading shallower than the deposit is a floor, and then it says
    // nothing about whether claiming early would actually be earlier.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(180);
    let deep = loop {
        let quote = bob
            .sdk
            .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
                txid: txid.clone(),
                vout,
            })
            .await?;
        if quote.confirmations >= 3 {
            break Some(quote);
        }
        if tokio::time::Instant::now() >= deadline {
            break None;
        }
        sleep(POLL).await;
    };

    match deep {
        Some(deep) => {
            info!(
                "at {} confirmations the quote returned an early claim at depth {:?} \
                 (maturity is {}); the provider still offers one, this is what \
                 survives filtering",
                deep.confirmations,
                deep.instant.as_ref().map(|i| i.confirmations_required),
                deep.mature.confirmations_required
            );
            // The provider keeps offering a plan long past maturity (measured: depth
            // 1 while the deposit sat at 4 confirmations), and taking it would cost a
            // spread for no time saved. A matured deposit must therefore be quoted
            // one option only, matching what claim_deposit would actually do.
            assert!(
                deep.instant.is_none(),
                "a matured deposit was quoted an early claim at depth {:?}, which \
                 claim_deposit would refuse: the app would show a choice the SDK \
                 will not take",
                deep.instant.as_ref().map(|i| i.confirmations_required)
            );
        }
        None => warn!("SKIP depth-tracking measurement: deposit stayed under 3 confirmations"),
    }

    Ok(())
}

/// Concurrent `claim_deposit` calls on the same deposit must reject one with
/// `DepositClaimInProgress`.
///
/// The guard is taken before the maturity branch, so the winner's outcome is
/// irrelevant: it may claim early, claim at maturity, or decline on fee. Only the
/// loser's typed rejection is asserted, which keeps this off the SSP's plan
/// offering and off maturity timing.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_claim_deposit_rejects_concurrent_calls(
    #[future] env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    let bob = env.create_wallet_refusing_claim_fees().await?;

    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    // Read the vout from the funding tx so the claims can start immediately, while
    // the first is still in flight.
    let faucet = env.faucet()?;
    let txid = faucet.fund_address(&addr, 50_000).await?;
    info!("Funded static deposit, txid: {txid}");
    let tx = env.transaction(&txid).await?;
    let vout = tx
        .output
        .iter()
        .enumerate()
        .find(|(_, o)| {
            bitcoin::Address::from_script(&o.script_pubkey, bitcoin::Network::Regtest)
                .is_ok_and(|a| a.to_string() == addr)
        })
        .map(|(i, _)| i as u32)
        .expect("funding tx has no output paying the deposit address");

    let request = || ClaimDepositRequest {
        txid: txid.clone(),
        vout,
        max_fee: Some(MaxFee {
            onchain: MaxOnchainFee::Fixed { amount: 3_000 },
            proportional_ppm: None,
            fixed_sats: None,
        }),
    };
    let (r1, r2) = tokio::join!(
        bob.sdk.claim_deposit(request()),
        bob.sdk.claim_deposit(request()),
    );

    let rejected = [&r1, &r2]
        .iter()
        .filter(|r| matches!(r, Err(SdkError::DepositClaimInProgress { .. })))
        .count();
    assert_eq!(
        rejected, 1,
        "exactly one concurrent claim should be rejected as in progress (r1={r1:?}, r2={r2:?})"
    );

    Ok(())
}

/// The subject of mempool deposit monitoring: a deposit is discovered while it
/// is still unconfirmed, by the background sync rather than by the caller
/// supplying a txid.
///
/// `receive_payment` is called first, because handing out the address is what
/// starts the watch on it. Nothing is mined afterwards, so a discovery here can
/// only have come from the address watch finding the mempool transaction: the
/// operators do not report a deposit until it confirms, which is the gap this
/// closes.
///
/// Asserted on the {{`NewDeposits`}} event rather than by polling
/// `list_unclaimed_deposits`, because a deposit can be discovered, claimed and
/// dropped between two polls, which would look like it was never found.
///
/// The deterministic half is discovery, which depends on nothing but the chain
/// backend. Whether the claim then lands is up to the SSP and, on the deployed
/// regtest, the block race (regtest matures a deposit at one confirmation), so
/// there it is asserted best-effort. The deployed regtest also needs faucet
/// credentials.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_zero_conf_deposit_auto_claim(#[future] env: Result<Environment>) -> Result<()> {
    let env = env.await?;
    // The regtest spread carries a ~3% term, so 3000 clears it at the amounts
    // this test funds.
    let mut bob = env
        .create_wallet_seeing_mempool(|cfg| {
            cfg.max_deposit_claim_fee = Some(MaxFee {
                onchain: MaxOnchainFee::Fixed { amount: 3_000 },
                proportional_ppm: None,
                fixed_sats: None,
            });
        })
        .await?;

    let start_balance = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    // Order matters: handing out the address is what puts it under watch.
    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    let faucet = env.faucet()?;
    let fund_amount = 50_000u64;
    // Held until the early claim is credited, so a local stack's deposit is still
    // unconfirmed when the syncs look and when the claim is made.
    let hold = env.hold_blocks().await;
    let txid = faucet.fund_address(&addr, fund_amount).await?;
    info!("Funded watched deposit address, txid: {txid}");

    // Push the syncs: the address watch has to look while the deposit is still
    // unconfirmed, and a block lands well inside the background interval.
    let discovered = sync_until_new_deposit(&bob.sdk, &mut bob.events, &txid, 120).await?;

    // Regtest mines fast, so the deposit can confirm before any sync observes it.
    // That is the pre-existing path, not a discovery failure, and it leaves this
    // test nothing to prove.
    if discovered.is_mature {
        anyhow::ensure!(hold.is_none(), "the deposit matured while blocks were held");
        warn!(
            "SKIP test_zero_conf_deposit_auto_claim: the deposit confirmed before a sync observed it"
        );
        return Ok(());
    }

    // Discovery is the subject: an unconfirmed deposit, announced, with the
    // amount read off the funding transaction rather than from the operators.
    assert_eq!(
        discovered.amount_sats, fund_amount,
        "the deposit amount comes from the funding transaction"
    );
    info!(
        "Discovered mempool deposit {txid}:{} before it confirmed",
        discovered.vout
    );

    // The cascade should now claim it early. On the deployed regtest this is
    // best-effort: the SSP may offer no 0-conf plan, or the deposit may mature
    // first, and neither is a failure of the discovery this test covers.
    match wait_for_balance(&bob.sdk, Some(start_balance + 1), None, 180).await {
        Ok(balance) => {
            info!("Background claim credited {balance} (was {start_balance})");
            assert!(
                balance < start_balance + fund_amount,
                "a claim before maturity takes the SSP spread: {balance}"
            );
            // The deposit is credited but the operators go on reporting it, and
            // once they report it mature the claim at maturity is attempted and
            // refused. That must stay invisible to the app.
            drop(hold);
            assert_settled_while_reported(&bob.sdk, &mut bob.events, &txid, 60).await?;
        }
        Err(e) => {
            anyhow::ensure!(
                hold.is_none(),
                "the held deposit was not claimed early: {e}"
            );
            warn!(
                "SKIP claim assertions: the deposit was discovered but not credited within the timeout: {e}"
            );
        }
    }

    Ok(())
}

/// The `max_deposit_claim_fee = None` path, which is the documented setup for
/// running your own claim logic. Automatic claiming is off, so nothing is
/// claimed, but the deposit is still discovered in the mempool and surfaced.
/// That discovery is the input such an app acts on.
///
/// Deterministic in a way the auto-claim test is not: with no ceiling the SDK never
/// asks the SSP to claim, so only the block race can cut it short, and a local
/// stack holds its blocks.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_zero_conf_deposit_discovered_without_auto_claim(
    #[future] env: Result<Environment>,
) -> Result<()> {
    let env = env.await?;
    let mut bob = env
        .create_wallet_seeing_mempool(|cfg| cfg.max_deposit_claim_fee = None)
        .await?;

    let start_balance = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;

    // Order matters: handing out the address is what puts it under watch.
    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;

    let faucet = env.faucet()?;
    let fund_amount = 50_000u64;
    let hold = env.hold_blocks().await;
    let txid = faucet.fund_address(&addr, fund_amount).await?;
    info!("Funded watched deposit address with no claim ceiling, txid: {txid}");

    // Sync at once rather than waiting for the background tick: on regtest the
    // deposit can mature within a few seconds, and the 0-conf window with it.
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let discovered = wait_for_new_deposit(&mut bob.events, &txid, 120).await?;

    if discovered.is_mature {
        anyhow::ensure!(hold.is_none(), "the deposit matured while blocks were held");
        warn!(
            "SKIP test_zero_conf_deposit_discovered_without_auto_claim: the deposit confirmed before a sync observed it"
        );
        return Ok(());
    }

    assert_eq!(
        discovered.amount_sats, fund_amount,
        "the deposit amount comes from the funding transaction"
    );

    // Discovery does not depend on the ceiling, but claiming does. Once the SSP
    // offers an early claim, a sync that tried one would mark the deposit before
    // it reports the sync done, while the claim's credit would land only later.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let quote = bob
            .sdk
            .fetch_claim_deposit_quote(FetchClaimDepositQuoteRequest {
                txid: txid.clone(),
                vout: discovered.vout,
            })
            .await?;
        if quote.instant.is_some() {
            break;
        }
        // The SSP offers an early claim only before maturity.
        if quote.confirmations >= quote.mature.confirmations_required {
            anyhow::ensure!(hold.is_none(), "the deposit matured while blocks were held");
            warn!(
                "SKIP test_zero_conf_deposit_discovered_without_auto_claim: the deposit matured before the SSP offered an early claim"
            );
            return Ok(());
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "the SSP offered no early claim of the deposit within 60 seconds"
        );
        sleep(POLL).await;
    }
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let deposit = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits
        .into_iter()
        .find(|d| d.txid == txid)
        .ok_or_else(|| {
            anyhow::anyhow!("the deposit must stay listed for the app to claim itself")
        })?;
    assert_eq!(
        deposit.instant_claim_status, None,
        "nothing should be claimed without a fee ceiling"
    );
    let balance = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    assert_eq!(
        balance, start_balance,
        "nothing should be credited without a fee ceiling"
    );

    Ok(())
}

/// A deposit is announced and listed with its amount while the chain service
/// cannot serve its transaction, and is claimed once it can again.
#[rstest]
#[test_log::test(tokio::test)]
async fn test_deposit_listed_while_tx_lookups_are_down(
    #[future] env: Result<Environment>,
) -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let env = env.await?;
    let down = Arc::new(AtomicBool::new(true));
    let outage = Arc::clone(&down);
    let mut bob = env
        .create_wallet_with_chain_service(move |chain| Arc::new(TxLookupOutage::new(chain, outage)))
        .await?;

    let addr = bob
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;
    let fund_amount = 25_000u64;
    let txid = env.faucet()?.fund_address(&addr, fund_amount).await?;
    info!("Funded {fund_amount} sats while tx lookups are down, txid {txid}");

    let announced = sync_until_new_deposit(&bob.sdk, &mut bob.events, &txid, 180).await?;
    assert_eq!(announced.amount_sats, fund_amount);

    let listed = bob
        .sdk
        .list_unclaimed_deposits(ListUnclaimedDepositsRequest {})
        .await?
        .deposits
        .into_iter()
        .find(|d| d.txid == txid)
        .expect("the deposit should be listed while tx lookups are down");
    assert_eq!(listed.amount_sats, fund_amount);

    // Every claim path needs the transaction, so nothing was credited yet.
    let balance = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    assert_eq!(balance, 0);

    down.store(false, Ordering::SeqCst);
    let balance = wait_for_balance(&bob.sdk, Some(1), None, 180).await?;
    info!("Claimed once tx lookups recovered, balance {balance}");

    Ok(())
}
