use anyhow::{Context, Result};
use bitcoin::Amount;
use rstest::*;
use spark_itest::helpers::{
    WalletsFixture, deposit_through_ssp, deposit_to_wallet, deposit_with_amount, ssp_wallets,
    sync_until_available, wait_for, wallets,
};
use spark_wallet::TransferId;
use tracing::info;

#[rstest]
#[tokio::test]
#[test_log::test]
async fn test_create_deposit_address(#[future] wallets: WalletsFixture) -> Result<()> {
    let fixture = wallets.await;
    let wallet = fixture.alice_wallet;

    let deposit = wallet.generate_deposit_address().await?;
    info!("Generated deposit address: {}", deposit.address);

    assert!(
        !deposit.address.to_string().is_empty(),
        "Address should not be empty"
    );

    Ok(())
}

#[rstest]
#[tokio::test]
#[test_log::test]
async fn test_claim_unconfirmed_deposit(#[future] wallets: WalletsFixture) -> Result<()> {
    let fixture = wallets.await;
    let wallet = fixture.alice_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    deposit_to_wallet(&wallet, bitcoind).await?;

    Ok(())
}

#[rstest]
#[tokio::test]
#[test_log::test]
async fn test_claim_confirmed_deposit(#[future] ssp_wallets: WalletsFixture) -> Result<()> {
    let fixture = ssp_wallets.await;
    let alice = &fixture.alice_wallet;
    let bob = &fixture.bob_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    // Generate a deposit address
    let deposit = alice.generate_deposit_address().await?;
    let deposit_address = &deposit.address;
    info!("Generated deposit address: {}", deposit_address);

    // Fund the deposit address with a certain amount
    let deposit_amount = Amount::from_sat(100_000);
    let txid = bitcoind
        .fund_address(deposit_address, deposit_amount)
        .await?;
    info!(
        "Funded deposit address with {}, txid: {}",
        deposit_amount, txid
    );

    // Mine blocks to confirm the transaction before claiming
    bitcoind.generate_blocks(1).await?;
    bitcoind.wait_for_tx_confirmation(&txid, 1).await?;
    info!("Transaction confirmed");

    // Wait for the Service Operator to log that the deposit is confirmed
    info!("Waiting for SO to log confirmation message");
    fixture
        .fixtures
        .spark_so
        .wait_for_log("tree not found in available or creating status")
        .await?;
    info!("SO confirmed deposit is ready to claim");

    // Get the transaction to claim
    let tx = bitcoind.get_transaction(&txid).await?;
    info!("Got transaction: {:?}", tx);

    // Find the output index for our address
    let mut output_index = None;
    for (vout, output) in tx.output.iter().enumerate() {
        if let Ok(address) =
            bitcoin::Address::from_script(&output.script_pubkey, bitcoin::Network::Regtest)
            && &address == deposit_address
        {
            output_index = Some(vout as u32);
            break;
        }
    }

    let vout = output_index.expect("Could not find deposit address in transaction outputs");
    info!("Found deposit output at index: {}", vout);

    let leaves = alice.claim_deposit(tx, vout).await?;
    info!("Claimed deposit, got leaves: {:?}", leaves);

    // Check that balance increased immediately after claiming
    let balance = alice.get_balance().await?;
    assert_eq!(balance, 100_000, "Balance should be the deposit amount");

    sync_until_available(alice, &leaves).await?;

    // The operators let a deposit's leaf go only to the SSP, so Alice swaps it
    // before she pays Bob.
    let deposited: Vec<_> = leaves.into_iter().map(|leaf| leaf.id).collect();
    alice.swap_leaves(&deposited, None).await?;

    // Spend the entire balance via a Spark transfer to Bob
    let bob_address = bob.get_spark_address()?;
    info!("Transferring entire balance to Bob at {:?}", bob_address);

    alice.transfer(100_000, &bob_address, None).await?;
    info!("Transfer completed");

    // Wait for Alice to send the funds
    wait_for(
        || async { alice.get_balance().await.unwrap_or(100_000) == 0 },
        30,
        "Alice's balance to become 0",
    )
    .await?;

    // Wait for Bob to receive the funds
    wait_for(
        || async { bob.get_balance().await.unwrap_or(0) == 100_000 },
        30,
        "Bob's balance to become 100000",
    )
    .await?;

    let bob_balance = bob.get_balance().await?;
    info!("Bob balance after transfer: {}", bob_balance);
    assert_eq!(bob_balance, 100_000);

    let alice_balance = alice.get_balance().await?;
    info!("Alice balance after transfer: {}", alice_balance);
    assert_eq!(alice_balance, 0);

    Ok(())
}

/// A sync while an operator other than the coordinator is down succeeds and
/// keeps the leaves the wallet already held.
#[rstest]
#[tokio::test]
#[test_log::test]
async fn test_sync_with_an_operator_down_keeps_the_balance(
    #[future] wallets: WalletsFixture,
) -> Result<()> {
    let fixture = wallets.await;
    let alice = &fixture.alice_wallet;
    deposit_to_wallet(alice, &fixture.fixtures.bitcoind).await?;

    // The wallets' coordinator is operator 0.
    fixture
        .fixtures
        .spark_so
        .operators
        .iter()
        .find(|operator| operator.index == 1)
        .context("no operator 1 in the cluster")?
        .container
        .stop()
        .await?;

    alice.sync().await?;
    assert_eq!(alice.get_balance().await?, 100_000);

    Ok(())
}

/// Test that the greedy leaf selection algorithm's second pass succeeds.
/// When greedy fails due to a non-power-of-two leaf, it retries with only
/// power-of-two leaves and should find a valid combination without triggering a swap.
#[rstest]
#[tokio::test]
#[test_log::test]
async fn test_transfer_with_odd_leaf_greedy_succeeds(
    #[future] ssp_wallets: WalletsFixture,
) -> Result<()> {
    let fixture = ssp_wallets.await;
    let alice = &fixture.alice_wallet;
    let bob = &fixture.bob_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    // Leaves: [3000, 2048, 1024]
    // Total: 6072 sats
    // Only the 2048 and 1024 leaves go to Bob, so only they come from the SSP.
    deposit_with_amount(alice, bitcoind, 3000).await?;
    deposit_through_ssp(alice, bitcoind, 2048).await?;
    deposit_through_ssp(alice, bitcoind, 1024).await?;

    let alice_balance = alice.get_balance().await?;
    info!("Alice balance after deposits: {}", alice_balance);
    assert_eq!(alice_balance, 6072);

    // Transfer 3072 sats
    // Greedy pass 1: picks 3000, remaining=72, can't find → fails
    // Greedy pass 2: filters to [2048, 1024], picks 2048+1024=3072 → succeeds!
    // No swap needed
    let bob_address = bob.get_spark_address()?;
    info!("Bob's Spark address: {:?}", bob_address);

    let sspd = fixture.fixtures.sspd().await?;
    let swaps_before = sspd.swaps().await?.len();
    alice.transfer(3072, &bob_address, None).await?;
    info!("Transfer completed");

    // Wait for Bob's balance to become the expected value
    wait_for(
        || async { bob.get_balance().await.unwrap_or(0) == 3072 },
        30,
        "Bob's balance to become 3072",
    )
    .await?;

    let bob_balance = bob.get_balance().await?;
    info!("Bob balance after transfer: {}", bob_balance);
    assert_eq!(bob_balance, 3072);

    let alice_balance_after = alice.get_balance().await?;
    info!("Alice balance after transfer: {}", alice_balance_after);
    assert_eq!(alice_balance_after, 3000); // Only the odd leaf remains
    // Alice's SSP is real, so a swap would let the transfer succeed too.
    assert_eq!(
        sspd.swaps().await?.len(),
        swaps_before,
        "the transfer needed no swap"
    );

    Ok(())
}

/// Test that sending a transfer with the same transfer_id twice recovers the
/// existing transfer from the operator instead of failing with AlreadyExists.
///
/// This simulates the scenario where `with_leafs_spent_retry!` retries after the
/// operator has already created the transfer record (e.g., due to a leaf-spent error
/// that occurred after transfer creation).
#[rstest]
#[tokio::test]
#[test_log::test]
async fn test_transfer_duplicate_transfer_id_recovers(
    #[future] ssp_wallets: WalletsFixture,
) -> Result<()> {
    let fixture = ssp_wallets.await;
    let alice = &fixture.alice_wallet;
    let bob = &fixture.bob_wallet;
    let bitcoind = &fixture.fixtures.bitcoind;

    // Deposit twice so Alice has funds available for the second transfer
    // attempt (the first transfer locks/spends one deposit's leaves).
    deposit_through_ssp(alice, bitcoind, 5000).await?;
    deposit_through_ssp(alice, bitcoind, 5000).await?;

    let alice_balance = alice.get_balance().await?;
    info!("Alice balance: {} sats", alice_balance);
    assert_eq!(alice_balance, 10_000);

    let bob_address = bob.get_spark_address()?;
    let transfer_id = TransferId::generate();
    info!("Using transfer_id: {}", transfer_id);

    // First transfer with this transfer_id — should succeed normally
    let transfer1 = alice
        .transfer(5000, &bob_address, Some(transfer_id.clone()))
        .await?;
    info!("First transfer succeeded: id={}", transfer1.id);

    // Wait for Bob to receive and for Alice's leaves to settle
    wait_for(
        || async { bob.get_balance().await.unwrap_or(0) == 5000 },
        30,
        "Bob's balance to become 5000",
    )
    .await?;

    // Second transfer with the SAME transfer_id — the operator will return
    // AlreadyExists because it already created the transfer record on the
    // first call. The SDK recovers the existing transfer rather than
    // propagating the error.
    let transfer2 = alice
        .transfer(5000, &bob_address, Some(transfer_id.clone()))
        .await?;
    info!("Second transfer recovered: id={}", transfer2.id);

    assert_eq!(
        transfer1.id, transfer2.id,
        "Both calls should return the same transfer"
    );

    Ok(())
}
