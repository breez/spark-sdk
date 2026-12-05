//! Mainnet cross-chain itests (env-gated).
//!
//! Exercises both directions against the funded test account ("Alice") on Spark
//! and a **deterministic EVM wallet derived from the same test mnemonic** at
//! `m/44'/60'/0'/0/0`. All tests target **Arbitrum One**, the only chain
//! offering USD-stable assets on both providers.
//!
//! ## Send tests (Alice → EVM)
//!
//! - `test_cross_chain_01_usdt_send_fees_excluded_evm`: BTC (sats) → USDT.
//!   Provider is selectable via `MAINNET_TEST_CROSS_CHAIN_SEND_USDT_PROVIDER`
//!   (`orchestra` default, `boltz` alternative) so the USDT stash keeps
//!   getting produced when one provider is temporarily down.
//! - `test_cross_chain_02_orchestra_send_fees_excluded_evm`: USDB → USDC via Orchestra.
//!
//! Verifies receipt independently by reading the EVM recipient's ERC-20 balance
//! over JSON-RPC. Both exercise the fees-excluded / target-overpay guarantee.
//!
//! ## Receive tests (EVM → Alice)
//!
//! Each receive test is paired with a send test so the pool an itest pass
//! drains gets refilled by its counterpart, keeping Alice's Spark-side
//! balances roughly conservative across runs:
//!
//! - `test_cross_chain_03_orchestra_receive_fees_excluded_evm`: **USDT → BTC
//!   (sats)**. Alice targets a small USD amount (in USDB base units). The SDK
//!   converts it to sats via the live BTC/USD rate before sizing the USDT
//!   deposit. Counters test 01 so the sats Alice spent to build the USDT
//!   stash come back here. Also exercises the receive branch where the USDB
//!   rounding margin is NOT applied (BTC destination).
//! - `test_cross_chain_04_orchestra_receive_fees_excluded_usdb_evm`: **USDC →
//!   USDB**, fees-excluded. Alice targets a small USD amount. The SDK sizes
//!   the USDC deposit with the USDB rounding margin so delivered lands at or
//!   above target. This is the receive branch where the rounding margin IS
//!   applied.
//! - `test_cross_chain_05_orchestra_receive_fees_included_evm`: **USDC →
//!   USDB**. Sweep the EVM wallet's remaining USDC balance back into Alice's
//!   Spark wallet as USDB. Counters test 02 so the USDB Alice spent to build
//!   the USDC stash comes back here.
//!
//! ## Bridge tests (quote only)
//!
//! - `test_cross_chain_06_bridge_to_cash_app_quote`: quotes USDC on Arbitrum
//!   to the `$cashapp` Cash App account, refunding the deterministic EVM
//!   wallet. Nothing is funded. Also checks an unknown cashtag fails before
//!   quoting.
//! - `test_cross_chain_07_bridge_native_coin_quotes`: quotes ETH on Arbitrum
//!   to the deterministic EVM wallet from Lightning, with fees included and
//!   excluded, and checks a Bitcoin on-chain bridge to Alice's deposit
//!   address below the provider's floor fails. Nothing is funded.
//!
//! Receive tests need Arbitrum ETH at the deterministic EVM address to pay gas
//! for the ERC-20 transfer. The tests read the balance and skip loudly (never
//! hard-fail) if it's below the threshold. Roadmap: when a second cross-chain
//! receive provider ships, one of these should switch to that provider so both
//! providers get exercised in a single run.
//!
//! ## Test ordering
//!
//! Tests are name-prefixed `01_`…`05_` and run in that order under
//! `--test-threads=1` (libtest sorts tests alphabetically). Ordering matters:
//! each send test deposits its destination asset at the EVM recipient, and
//! the three receive tests then consume those balances. Test 03 uses the USDT
//! from test 01. Tests 04 and 05 share the USDC pool from test 02: test 04
//! takes a $1 slice first, then test 05 sweeps whatever's left.
//!
//! NOTE: the cross-chain `amount` semantics depend on both the fee mode and
//! the test direction. See [`ReceivePaymentMethod::CrossChain::amount`] and
//! [`PaymentRequest::CrossChain::amount`] for the full contract.
//!
//! # Required environment variables
//! - `MAINNET_TEST_MNEMONIC`: mnemonic of the funded test account. Primary gate.
//! - `BREEZ_API_KEY`: API key the mainnet SDK requires.
//!
//! # Optional
//! - `MAINNET_TEST_TOKEN_ID`: USD-stable source token. Defaults to USDB.
//! - `MAINNET_TEST_CROSS_CHAIN_SEND_USDB`: Orchestra send source in USDB base
//!   units (6-decimals). Defaults to 2_500_000 (2.50 USDB, ~$2.50 USDC
//!   delivered). Sized to feed both test 04 (fees-excluded slice) and test
//!   05 (sweep) off a single pool.
//! - `MAINNET_TEST_CROSS_CHAIN_SEND_SATS`: BTC → USDT send source in **sats**.
//!   Defaults to 1_500 (~$1.50 USDT delivered). Sized to leave a bit above
//!   what the fees-excluded receive test consumes each pass.
//! - `MAINNET_TEST_CROSS_CHAIN_RECEIVE_USDB_TARGET`: fees-excluded receive
//!   target in USDB base units (6dp). Applies to tests 03 and 04.
//!   Defaults to `1_000_000` ($1). For test 03 (BTC destination) the SDK
//!   converts USD to sats at prepare time via the live BTC/USD rate.
//! - `MAINNET_TEST_CROSS_CHAIN_RECEIVE_USDC_MAX`: cap for the fees-included
//!   USDC sweep, in USDC base units. Unset by default (sweep the full
//!   balance).
//! - `MAINNET_TEST_CROSS_CHAIN_SEND_USDT_PROVIDER`: selects the provider for
//!   the BTC → USDT send in test 01. `orchestra` (default) exercises the
//!   Spark-funded direct transfer. `boltz` exercises the Lightning-funded
//!   reverse swap. Values are case-insensitive. Unknown values fall back to
//!   Orchestra with a warning.
//!
//! # Precondition for the receive tests
//! The EVM address at `m/44'/60'/0'/0/0` needs a small Arbitrum ETH balance for
//! gas (~0.00005 ETH is plenty for a single ERC-20 transfer). Top up manually
//! when needed. Tests skip when it's short.
//!
//! # Run locally
//! ```bash
//! MAINNET_TEST_MNEMONIC="..." BREEZ_API_KEY="..." \
//!   cargo test -p breez-sdk-itest --test mainnet_cross_chain -- --test-threads=1 --nocapture
//! ```

use std::time::{Duration, Instant};

use anyhow::Result;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use tracing::{debug, info, warn};

/// Target chain for all tests: Arbitrum One. Matched on `chain_id` (the
/// decimal EVM chainId), since providers spell the chain *name* differently
/// (Orchestra reports `"arbitrum"`, Boltz reports `"Arbitrum One"`). `chain_id`
/// is the stable cross-provider key.
const TARGET_CHAIN_ID: &str = "42161";

/// Whether a route's destination is Arbitrum One. Prefers `chain_id`. Falls back
/// to the normalized chain name for the (documented) case where a provider
/// doesn't surface a chainId. The name set is exact (not a prefix) so sibling
/// chains like "Arbitrum Nova" (chainId 42170) don't match.
fn is_target_chain(route: &CrossChainRoutePair) -> bool {
    if route.chain_id.as_deref() == Some(TARGET_CHAIN_ID) {
        return true;
    }
    matches!(
        route.chain.to_lowercase().replace(['-', '_'], " ").trim(),
        "arbitrum" | "arbitrum one"
    )
}

/// Asserts the route publishes amount bounds for `asset`.
///
/// Orchestra route discovery reads `GET /v1/orchestration/limits`, so a change
/// in that response's shape would silently strip every route of its bounds
/// (and losing the endpoint outright would drop the provider). Nothing else in
/// the suite would notice, so assert it here against the live API. Either
/// denomination alone satisfies this: every Orchestra route published a USD
/// notional band as of writing, and only some publish a base-unit floor.
fn assert_publishes_limits(route: &CrossChainRoutePair, asset: &SparkAsset) -> Result<()> {
    let limits = route.limits_for(asset).cloned().ok_or_else(|| {
        anyhow::anyhow!(
            "Route {}/{} publishes no amount limits for {asset:?}. Orchestra's \
             /limits response has probably changed shape: check `to_route_limits`.",
            route.chain,
            route.asset,
        )
    })?;
    anyhow::ensure!(
        limits.min_amount.is_some()
            || limits.max_amount.is_some()
            || limits.min_usd_cents.is_some()
            || limits.max_usd_cents.is_some(),
        "Route {}/{} published an empty limits block for {asset:?}: {limits:?}",
        route.chain,
        route.asset,
    );
    info!("Published limits for {asset:?}: {limits:?}");
    Ok(())
}

// SEND-side note: `amount` on `PaymentRequest::CrossChain` is denominated in
// the **source** asset's units. Token-source sends use token base units (USDB
// for test 02). BTC-source sends use **sats** (test 01). Sized and asserted
// separately.

/// Orchestra source budget in USDB base units (6-decimals), so 2_500_000 = 2.50
/// USDB. USDB↔USDC are ~1:1, so this also approximates the USDC the recipient
/// lands. Override via `MAINNET_TEST_CROSS_CHAIN_SEND_USDB`. A too-small value (below
/// the route minimum) makes `prepare` error (loudly).
///
/// Sized to feed BOTH downstream receive tests off a single USDC pool: test
/// 04 (fees-excluded, ~$1.05 deposit for a $1 target) then test 05 (sweep,
/// $1 minimum). ~$2.50 delivered leaves headroom for both plus dust.
const DEFAULT_ORCHESTRA_SEND_USDB: u128 = 2_500_000;

/// BTC → USDT send source budget in **sats**. Override via
/// `MAINNET_TEST_CROSS_CHAIN_SEND_SATS`. Note this is sats, NOT a USD amount:
/// the recipient lands the fiat-equivalent in USDT. A value below the route
/// minimum makes `prepare` error (loudly).
///
/// Sized to leave a small amount of USDT headroom at the deterministic
/// recipient beyond what the fees-excluded receive test (test 03) consumes
/// per pass (~$1.10 deposit for a $1 target).
const DEFAULT_USDT_SEND_SATS: u128 = 1_500;

/// Tolerance (bps) allowed between the SDK-reported `delivered_amount` and the
/// balance actually observed on-chain, to absorb rounding / settlement timing.
const ONCHAIN_TOLERANCE_BPS: u128 = 100;

/// How far below the *requested* amount a successful delivery may legitimately
/// land, in bps. The SDK tolerates up to its default slippage (~100 bps) between
/// quote and execution, while the fees-excluded overpay pad is only ~15 bps, so
/// a fully successful send can land somewhat under target. Sized above the SDK
/// slippage default with headroom for bridge/rounding dust, so a real success
/// isn't flagged as a shortfall.
const SLIPPAGE_TOLERANCE_BPS: u128 = 150;

/// Settlement timeout for both the SDK status poll and the on-chain balance
/// poll. Cross-chain bridging (CCTP / LayerZero) adds minutes of latency.
const SETTLE_TIMEOUT_SECS: u64 = 600;

/// Poll interval while waiting on the SDK's conversion status to go terminal.
const STATUS_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// Minimum Arbitrum ETH balance (in wei) the deterministic recipient needs to
/// broadcast an ERC-20 transfer. Set at 0.00005 ETH: an ERC-20 transfer on
/// Arbitrum costs a fraction of that at typical fees, so this is a generous
/// skip gate (not a tuning knob).
const MIN_ARBITRUM_ETH_WEI: u128 = 50_000_000_000_000;

/// Default receive target in the route's source-asset base units (6-decimal
/// for the USDC/USDT routes exercised here, so `1_000_000 = $1`). USD-stable
/// parity holds. The SDK translates to sats or USDB on the Spark side at
/// prepare time.
const DEFAULT_RECEIVE_USDB_TARGET: u128 = 1_000_000;

/// Minimum stable-source balance (base units, 6-decimal) needed at the
/// deterministic recipient to run the fees-excluded receive test. Sized to
/// cover the $1 USDB target plus Orchestra fees + external overhead.
const MIN_STABLE_FEES_EXCLUDED: u128 = 1_100_000;

/// Minimum stable-source balance (base units, 6-decimal) needed to run the
/// fees-included sweep test. Set at Orchestra's route minimum of $1.
const MIN_STABLE_SWEEP: u128 = 1_000_000;

/// Timeout for `eth_getTransactionReceipt` polling. An Arbitrum transaction
/// lands in a few seconds under normal conditions. Give it 5 minutes so a
/// public-endpoint latency spike doesn't fail the test.
const TX_CONFIRM_TIMEOUT_SECS: u64 = 300;

/// How long to wait for the delivery's payment event after its balance has
/// already landed. The event trails the balance by a sync pass at most.
const RECEIVE_EVENT_TIMEOUT_SECS: u64 = 120;

/// The conversion info a payment carries, whichever details variant holds it.
fn conversion_info_of(payment: &Payment) -> Option<&ConversionInfo> {
    match payment.details.as_ref()? {
        PaymentDetails::Spark {
            conversion_info, ..
        }
        | PaymentDetails::Token {
            conversion_info, ..
        }
        | PaymentDetails::Lightning {
            conversion_info, ..
        } => conversion_info.as_ref(),
        _ => None,
    }
}

/// Empties the event channel so a later assertion only sees what the deposit
/// caused.
fn drain_events(alice: &mut SdkInstance) {
    let mut drained = 0;
    while alice.events.try_recv().is_ok() {
        drained += 1;
    }
    debug!("Drained {drained} queued SDK events");
}

fn env_amount_or(var: &str, default: u128) -> u128 {
    std::env::var(var)
        .ok()
        .and_then(|s| s.trim().parse::<u128>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// `amount` reduced by `bps` basis points (floored), e.g. a lower bound that
/// allows for slippage. Saturating, so it never underflows.
fn reduce_by_bps(amount: u128, bps: u128) -> u128 {
    amount.saturating_sub(amount.saturating_mul(bps) / 10_000)
}

/// Alice's `(sats, token)` balances, for the per-test cost breadcrumb. Syncs
/// first so the read reflects the latest state.
async fn alice_balances(alice: &SdkInstance, token_id: &str) -> Result<(u64, u128)> {
    alice.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let info = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?;
    let tokens = info
        .token_balances
        .get(token_id)
        .map(|b| b.balance)
        .unwrap_or(0);
    Ok((info.balance_sats, tokens))
}

/// Log Alice's net sats/token movement over a test as a per-test cost
/// breadcrumb. Direction depends on the test: on send her balances drain,
/// on receive they gain. The raw deltas surface both.
fn log_cost(label: &str, token_id: &str, pre: (u64, u128), post: (u64, u128)) {
    let sats_delta = i128::from(post.0) - i128::from(pre.0);
    let token_delta =
        i128::try_from(post.1).unwrap_or(i128::MAX) - i128::try_from(pre.1).unwrap_or(i128::MAX);
    info!("[cross-chain-cost] {label}: alice sats Δ {sats_delta}, {token_id} Δ {token_delta}");
}

/// Orchestra: USD-stable token (USDB) → USDC on Arbitrum, fees-excluded. This is
/// the case that exercises target-overpay (USD-stable source→destination).
#[test_log::test(tokio::test)]
async fn test_cross_chain_02_orchestra_send_fees_excluded_evm() -> Result<()> {
    let Some((mut alice, token_id, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    info!("=== Starting test_cross_chain_02_orchestra_send_fees_excluded_evm ===");
    let pre = alice_balances(&alice, &token_id).await?;

    // Source budget in USDB base units (USD-stable, ~1:1 with the USDC delivered).
    let usdb_amount = env_amount_or(
        "MAINNET_TEST_CROSS_CHAIN_SEND_USDB",
        DEFAULT_ORCHESTRA_SEND_USDB,
    );

    // Alice needs USDB to spend. Ensure she holds ~1.3x the source amount (to
    // cover the send plus fees with a little headroom), topping up from her own
    // sats if short.
    let required_usdb = usdb_amount.saturating_mul(13) / 10;
    if !ensure_wallet_has_tokens(
        &alice,
        &alice,
        "Alice",
        &token_id,
        required_usdb,
        required_usdb,
    )
    .await?
    {
        warn!("Could not top up Alice with {token_id}; skipping");
        return Ok(());
    }

    let (recipient, _signer) = mainnet_evm_recipient(&mnemonic)?;
    // No conversion_options: Orchestra accepts USDB directly as a source, so the
    // dispatcher uses the direct USDB-source path (no AMM hop) and applies the
    // fees-excluded target-overpay on the stable-token source.
    run_cross_chain_evm_send(
        &mut alice,
        &recipient,
        CrossChainProvider::Orchestra,
        "USDC",
        Some(token_id.clone()),
        None,
        usdb_amount,
        // USDB↔USDC parity: the recipient should land at least the requested USDB
        // amount in USDC base units (the fees-excluded / overpay guarantee).
        Some(usdb_amount),
    )
    .await?;

    log_cost(
        "orchestra",
        &token_id,
        pre,
        alice_balances(&alice, &token_id).await?,
    );
    Ok(())
}

/// BTC (Alice's sats) → USDT on Arbitrum, fees-excluded. The provider is
/// selectable via `MAINNET_TEST_CROSS_CHAIN_SEND_USDT_PROVIDER` (`orchestra`
/// default, `boltz` alternative) so downstream receive tests keep their USDT
/// stash when one provider is temporarily broken. Orchestra funds over Spark
/// (direct transfer). Boltz funds over Lightning (reverse swap).
#[test_log::test(tokio::test)]
async fn test_cross_chain_01_usdt_send_fees_excluded_evm() -> Result<()> {
    let Some((mut alice, token_id, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    let provider = usdt_send_provider();
    info!(
        "=== Starting test_cross_chain_01_usdt_send_fees_excluded_evm (provider={provider:?}) ==="
    );
    let pre = alice_balances(&alice, &token_id).await?;

    // Source budget in SATS (BTC source). The recipient lands the fiat-equivalent
    // in USDT, so there's no parity unit to assert against the sats amount.
    let sats_amount = env_amount_or("MAINNET_TEST_CROSS_CHAIN_SEND_SATS", DEFAULT_USDT_SEND_SATS);
    let (recipient, _signer) = mainnet_evm_recipient(&mnemonic)?;
    run_cross_chain_evm_send(
        &mut alice,
        &recipient,
        provider,
        "USDT",
        None, // BTC source
        None, // no conversion: amount is sats
        sats_amount,
        None, // sats source has no parity with the USDT delivered
    )
    .await?;

    log_cost(
        match provider {
            CrossChainProvider::Orchestra => "orchestra-usdt",
            CrossChainProvider::Boltz => "boltz-usdt",
        },
        &token_id,
        pre,
        alice_balances(&alice, &token_id).await?,
    );
    Ok(())
}

/// Reads `MAINNET_TEST_CROSS_CHAIN_SEND_USDT_PROVIDER` (`orchestra` default,
/// `boltz` alternative) for the BTC → USDT send in test 01.
/// Case-insensitive. Unknown values fall back to Orchestra with a warning.
fn usdt_send_provider() -> CrossChainProvider {
    match std::env::var("MAINNET_TEST_CROSS_CHAIN_SEND_USDT_PROVIDER")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("orchestra") => CrossChainProvider::Orchestra,
        Some("boltz") => CrossChainProvider::Boltz,
        Some(other) => {
            warn!("Unknown MAINNET_TEST_CROSS_CHAIN_SEND_USDT_PROVIDER={other:?}, using orchestra");
            CrossChainProvider::Orchestra
        }
    }
}

/// Orchestra: USDT on Arbitrum → BTC (sats) on Spark, fees-excluded. Alice
/// specifies a target in USDB base units (6dp). The SDK converts to sats
/// internally via the live BTC/USD rate at prepare time, then sizes the USDT
/// deposit. The deterministic EVM wallet signs & broadcasts it.
///
/// Landing as BTC (not USDB) is the counterpart to test 01 (BTC → USDT):
/// the send drains Alice's sats to fund the EVM wallet's USDT. This receive
/// returns those sats. Also exercises the receive branch where the USDB
/// rounding margin is not applied (BTC destination).
#[test_log::test(tokio::test)]
async fn test_cross_chain_03_orchestra_receive_fees_excluded_evm() -> Result<()> {
    let Some((mut alice, usdb_token_id, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    info!("=== Starting test_cross_chain_03_orchestra_receive_fees_excluded_evm ===");
    let pre = alice_balances(&alice, &usdb_token_id).await?;

    let target_usdb = env_amount_or(
        "MAINNET_TEST_CROSS_CHAIN_RECEIVE_USDB_TARGET",
        DEFAULT_RECEIVE_USDB_TARGET,
    );

    run_cross_chain_evm_receive(
        &mut alice,
        &mnemonic,
        &usdb_token_id,
        "USDT",
        SparkAsset::Bitcoin,
        ReceiveTestPlan::FeesExcluded {
            target: target_usdb,
            min_source: MIN_STABLE_FEES_EXCLUDED,
        },
    )
    .await?;

    log_cost(
        "orchestra-receive-excluded",
        &usdb_token_id,
        pre,
        alice_balances(&alice, &usdb_token_id).await?,
    );
    Ok(())
}

/// Orchestra: USDC on Arbitrum → USDB on Spark, fees-excluded. Alice targets
/// a $1 delivery (in USDB base units). The SDK sizes the USDC deposit with
/// the USDB rounding margin so delivery lands at or above target. Consumes
/// ~$1.05 from the USDC pool. The sweep test (05) picks up the remainder.
///
/// This is the receive branch where the USDB rounding margin IS applied, so
/// regressions in the probe-time inflation or the reported-value shave
/// surface as a delivery below the parity floor.
#[test_log::test(tokio::test)]
async fn test_cross_chain_04_orchestra_receive_fees_excluded_usdb_evm() -> Result<()> {
    let Some((mut alice, usdb_token_id, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    info!("=== Starting test_cross_chain_04_orchestra_receive_fees_excluded_usdb_evm ===");
    let pre = alice_balances(&alice, &usdb_token_id).await?;

    let target_usdb = env_amount_or(
        "MAINNET_TEST_CROSS_CHAIN_RECEIVE_USDB_TARGET",
        DEFAULT_RECEIVE_USDB_TARGET,
    );

    run_cross_chain_evm_receive(
        &mut alice,
        &mnemonic,
        &usdb_token_id,
        "USDC",
        SparkAsset::Token {
            token_identifier: usdb_token_id.clone(),
        },
        ReceiveTestPlan::FeesExcluded {
            target: target_usdb,
            min_source: MIN_STABLE_FEES_EXCLUDED,
        },
    )
    .await?;

    log_cost(
        "orchestra-receive-excluded-usdb",
        &usdb_token_id,
        pre,
        alice_balances(&alice, &usdb_token_id).await?,
    );
    Ok(())
}

/// Orchestra: sweep the deterministic EVM wallet's remaining USDC (Arbitrum)
/// balance back into Alice's Spark wallet as USDB, fees-included. USDC is
/// the counterpart to the Orchestra USDB → USDC send test, so sweeping it
/// back closes the loop and drains the dust each pass. Alice lands whatever's
/// left after Orchestra's fees + external overhead.
#[test_log::test(tokio::test)]
async fn test_cross_chain_05_orchestra_receive_fees_included_evm() -> Result<()> {
    let Some((mut alice, usdb_token_id, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    info!("=== Starting test_cross_chain_05_orchestra_receive_fees_included_evm ===");
    let pre = alice_balances(&alice, &usdb_token_id).await?;

    let cap = std::env::var("MAINNET_TEST_CROSS_CHAIN_RECEIVE_USDC_MAX")
        .ok()
        .and_then(|s| s.trim().parse::<u128>().ok())
        .filter(|v| *v > 0);

    run_cross_chain_evm_receive(
        &mut alice,
        &mnemonic,
        &usdb_token_id,
        "USDC",
        SparkAsset::Token {
            token_identifier: usdb_token_id.clone(),
        },
        ReceiveTestPlan::FeesIncludedSweep {
            min_source: MIN_STABLE_SWEEP,
            cap,
        },
    )
    .await?;

    log_cost(
        "orchestra-receive-included",
        &usdb_token_id,
        pre,
        alice_balances(&alice, &usdb_token_id).await?,
    );
    Ok(())
}

/// Quotes a $1 USDC (Arbitrum) bridge to the `$cashapp` Cash App account
/// without funding it, then checks an unknown cashtag is rejected up front.
#[test_log::test(tokio::test)]
async fn test_cross_chain_06_bridge_to_cash_app_quote() -> Result<()> {
    let Some((alice, _, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    info!("=== Starting test_cross_chain_06_bridge_to_cash_app_quote ===");
    let (refund_address, _) = mainnet_evm_recipient(&mnemonic)?;

    let routes = alice
        .sdk
        .get_cross_chain_routes(&CrossChainRouteFilter::Receive {
            contract_address: None,
            delivery_method: Some(DeliveryMethod::Lightning),
        })
        .await?;
    let Some(route) = routes
        .into_iter()
        .find(|r| is_target_chain(r) && r.asset.eq_ignore_ascii_case("USDC"))
    else {
        anyhow::bail!("No Orchestra USDC route on Arbitrum One delivers over Lightning");
    };
    assert_publishes_limits(&route, &SparkAsset::Bitcoin)?;

    let request = |recipient: &str| BridgeToCashAppRequest {
        recipient: recipient.to_string(),
        route: route.clone(),
        amount: 1_000_000,
        fee_policy: None,
        refund_address: refund_address.clone(),
        max_slippage_bps: None,
    };

    let response = alice.sdk.bridge_to_cash_app(request("$cashapp")).await?;
    info!("Bridge quote: {response:?}");
    let info = response.info;
    assert!(info.deposit_amount > 0, "quote asks for no deposit");
    assert!(info.expected_received_amount > 0, "quote delivers no sats");
    assert_eq!(info.destination_asset, "BTC");
    assert!(
        response
            .payment_request
            .to_lowercase()
            .contains(&info.deposit_address.to_lowercase()),
        "payment request {} does not pay the deposit address {}",
        response.payment_request,
        info.deposit_address
    );

    let unknown = alice
        .sdk
        .bridge_to_cash_app(request("$zzqxnonexistent987"))
        .await;
    assert!(
        matches!(unknown, Err(SdkError::InvalidInput(_))),
        "unknown cashtag should fail before quoting, got {unknown:?}"
    );
    Ok(())
}

#[test_log::test(tokio::test)]
async fn test_cross_chain_07_bridge_native_coin_quotes() -> Result<()> {
    let Some((alice, _, mnemonic)) = mainnet_cross_chain_setup().await? else {
        return Ok(());
    };
    info!("=== Starting test_cross_chain_07_bridge_native_coin_quotes ===");
    let (evm_address, _) = mainnet_evm_recipient(&mnemonic)?;
    let bridging = alice.sdk.get_bridging_client()?;

    let recipient = format!("ethereum:{evm_address}@{TARGET_CHAIN_ID}");
    let routes = bridging
        .get_routes(GetBridgeRoutesRequest {
            recipient: recipient.clone(),
        })
        .await?
        .routes;
    let from_lightning: Vec<&BridgeRoutePair> = routes
        .iter()
        .filter(|r| r.source.chain == "lightning")
        .collect();
    let Some(route) = from_lightning
        .iter()
        .find(|r| r.destination.asset == "ETH")
        .map(|r| (*r).clone())
    else {
        anyhow::bail!("No Lightning route to ETH on Arbitrum One");
    };
    assert_eq!(route.amount_side, BridgeAmountSide::Source);
    assert_eq!(route.destination.contract_address, None);
    assert_eq!(
        from_lightning.last().map(|r| r.destination.asset.as_str()),
        Some("ETH"),
        "stablecoins should list ahead of the native coin"
    );

    let request = |fee_policy| CreateBridgeRequest {
        recipient: recipient.clone(),
        route: route.clone(),
        amount: Some(20_000),
        refund_address: None,
        fee_policy: Some(fee_policy),
        max_slippage_bps: None,
    };
    let included = bridging
        .create_bridge(request(FeePolicy::FeesIncluded))
        .await?;
    info!("ETH bridge, fees included: {:?}", included.info);
    assert_eq!(included.info.deposit_amount, 20_000);
    assert_eq!(included.info.destination_asset, "ETH");
    assert!(included.info.expected_received_amount > 0);
    let excluded = bridging
        .create_bridge(request(FeePolicy::FeesExcluded))
        .await?;
    info!("ETH bridge, fees excluded: {:?}", excluded.info);
    assert!(
        (20_001..=21_000).contains(&excluded.info.deposit_amount),
        "fees excluded should add the fee on top of 20,000 sats, got {}",
        excluded.info.deposit_amount
    );
    assert!(excluded.info.expected_received_amount > included.info.expected_received_amount);

    let bitcoin_address = alice
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::BitcoinAddress { new_address: None },
        })
        .await?
        .payment_request;
    let routes = bridging
        .get_routes(GetBridgeRoutesRequest {
            recipient: bitcoin_address.clone(),
        })
        .await?
        .routes;
    let [route] = routes.as_slice() else {
        anyhow::bail!("expected one route to a Bitcoin address, got {routes:?}");
    };
    assert_eq!(route.destination.chain, "bitcoin");
    let Some(floor) = route.limits.as_ref().and_then(|l| l.min_amount) else {
        anyhow::bail!("the Bitcoin route publishes no delivery minimum: {route:?}");
    };
    let bitcoin_request = |amount| CreateBridgeRequest {
        recipient: bitcoin_address.clone(),
        route: route.clone(),
        amount: Some(amount),
        refund_address: None,
        fee_policy: None,
        max_slippage_bps: None,
    };
    let at_floor = bridging.create_bridge(bitcoin_request(floor)).await?;
    info!(
        "Bitcoin bridge at the {floor}-sat floor: {:?}",
        at_floor.info
    );
    assert!(
        at_floor.info.expected_received_amount >= floor,
        "fees excluded should deliver the {floor}-sat floor, got {}",
        at_floor.info.expected_received_amount
    );
    let below_floor = bridging.create_bridge(bitcoin_request(5_000)).await;
    assert!(
        matches!(
            below_floor,
            Err(SdkError::CrossChainAmountOutOfRange {
                too_small: true,
                ..
            })
        ),
        "5,000 sats should be below the on-chain floor, got {below_floor:?}"
    );
    Ok(())
}

/// Shared flow: discover the route, baseline the recipient's on-chain balance,
/// prepare+send fees-excluded, wait for the SDK to report `Completed`, then
/// verify the on-chain receipt. Skips (warn + `Ok`) when no matching route
/// exists or Alice is underfunded.
///
/// - `amount` is in the route's **source** units (USDB base units for a token
///   source, sats for a BTC source).
/// - `parity_min_out` is the minimum delivery to assert in **destination** base
///   units, set only when the source is parity-equivalent to the destination
///   (USDB→USDC). `None` for non-parity sources (BTC→USDT), where we instead
///   verify the on-chain balance against the SDK's reported `delivered_amount`.
#[allow(clippy::too_many_arguments)]
async fn run_cross_chain_evm_send(
    alice: &mut SdkInstance,
    recipient: &str,
    provider: CrossChainProvider,
    asset: &str,
    token_identifier: Option<String>,
    conversion_options: Option<ConversionOptions>,
    amount: u128,
    parity_min_out: Option<u128>,
) -> Result<()> {
    // Log the destination up front (derived at m/44'/60'/0'/0/0 of the test
    // mnemonic) so it's captured before any send — this is the address holding
    // any funds that need manual recovery.
    info!("Cross-chain {provider:?} {asset} send → EVM recipient {recipient} (m/44'/60'/0'/0/0)");

    // 1. Discover the route for this EVM recipient, then pick provider+chain+asset.
    let address_details = CrossChainAddressDetails {
        address: recipient.to_string(),
        address_family: CrossChainAddressFamily::Evm,
        contract_address: None,
        chain_id: None,
        amount: None,
    };
    let routes = alice
        .sdk
        .get_cross_chain_routes(&CrossChainRouteFilter::Send {
            address_details,
            delivery_method: None,
        })
        .await?;
    let Some(route) = routes.into_iter().find(|r| {
        r.provider == provider && is_target_chain(r) && r.asset.eq_ignore_ascii_case(asset)
    }) else {
        warn!("No {provider:?} {asset} route on Arbitrum One; skipping");
        return Ok(());
    };
    let contract = route
        .contract_address
        .clone()
        .ok_or_else(|| anyhow::anyhow!("{provider:?} {asset} route has no contract address"))?;
    let Some(rpc_url) = evm_rpc_url(&route.chain) else {
        warn!("No JSON-RPC endpoint for chain {}; skipping", route.chain);
        return Ok(());
    };
    info!(
        "Selected route: {asset} on {} ({contract}) [{provider:?}], recipient {recipient}",
        route.chain
    );
    let funding_asset = match &token_identifier {
        Some(token_identifier) => SparkAsset::Token {
            token_identifier: token_identifier.clone(),
        },
        None => SparkAsset::Bitcoin,
    };
    assert_publishes_limits(&route, &funding_asset)?;

    // 2. Baseline the recipient's on-chain balance before sending.
    let baseline = evm_erc20_balance(&rpc_url, &contract, recipient).await?;
    info!("Recipient baseline {asset} balance: {baseline}");

    // 3. Prepare fees-excluded with default target-overpay.
    let prepared = alice
        .sdk
        .prepare_send_payment(PrepareSendPaymentRequest {
            payment_request: PaymentRequest::CrossChain {
                address: recipient.to_string(),
                route,
                max_slippage_bps: None,
                target_overpay_bps: None,
            },
            amount: Some(amount),
            token_identifier: token_identifier.clone(),
            conversion_options,
            fee_policy: Some(FeePolicy::FeesExcluded),
        })
        .await?;

    // 4. Assert the fees-excluded contract.
    let (fee_mode, estimated_out, amount_in, source_transfer_fee_sats) = match &prepared
        .payment_method
    {
        SendPaymentMethod::CrossChainAddress {
            fee_mode,
            estimated_out,
            amount_in,
            asset_amount_in,
            fee_amount,
            service_fee_amount,
            service_fee_asset,
            source_transfer_fee_sats,
            expires_at,
            ..
        } => {
            info!(
                "Cross-chain quote [{provider:?} {asset}]: amount_in={amount_in} \
                     asset_amount_in={asset_amount_in} estimated_out={estimated_out} \
                     fee_amount={fee_amount} service_fee={service_fee_amount} {service_fee_asset:?} \
                     source_transfer_fee_sats={source_transfer_fee_sats} fee_mode={fee_mode:?} \
                     expires_at={expires_at}"
            );
            (
                *fee_mode,
                *estimated_out,
                *amount_in,
                *source_transfer_fee_sats,
            )
        }
        other => anyhow::bail!("expected CrossChainAddress payment method, got {other:?}"),
    };
    assert_eq!(
        fee_mode,
        CrossChainFeeMode::FeesExcluded,
        "cross-chain prepare should run under FeesExcluded"
    );
    assert!(
        estimated_out > 0,
        "prepare should estimate a positive delivery"
    );
    // For parity sources, the prepare-time estimate (in destination units)
    // should be ~the requested amount: the fees-excluded / overpay guarantee.
    // Allow a slippage band below it — the SDK tolerates quote-vs-execution
    // slippage larger than the overpay pad, so the estimate can sit slightly
    // under target without the send being wrong.
    if let Some(min_out) = parity_min_out {
        let floor = reduce_by_bps(min_out, SLIPPAGE_TOLERANCE_BPS);
        assert!(
            estimated_out >= floor,
            "fees-excluded estimated_out {estimated_out} should be >= {floor} \
             (requested {min_out} less {SLIPPAGE_TOLERANCE_BPS} bps)"
        );
    }

    // 5. Funding check (skip if Alice can't cover the source leg + transfer fee).
    if !alice_can_cover(
        alice,
        token_identifier.as_deref(),
        amount_in,
        source_transfer_fee_sats,
    )
    .await?
    {
        warn!("Alice underfunded for the cross-chain send; skipping");
        return Ok(());
    }

    // 6. Send.
    let resp = alice
        .sdk
        .send_payment(SendPaymentRequest {
            prepare_response: prepared,
            options: None,
            idempotency_key: None,
        })
        .await?;
    let payment_id = resp.payment.id.clone();
    info!("Cross-chain send dispatched: payment {payment_id}");

    // 7. Wait for the SDK's background monitor to report a terminal status.
    let CompletedConversion {
        delivered_amount: delivered,
        external_tx_hash,
    } = wait_for_cross_chain_completion(&alice.sdk, &payment_id, SETTLE_TIMEOUT_SECS).await?;
    info!(
        "SDK reports conversion Completed, delivered_amount = {delivered:?}, \
         external_tx_hash = {external_tx_hash:?}"
    );

    // 8. Verify delivery (all in destination base units).
    //
    // `delivered_amount` (SDK-reported, per-payment) is the source of truth for
    // "how much this send delivered". The on-chain read is independent
    // corroboration that those funds actually landed. Anchoring the pass
    // criterion on `delivered_amount` (not the raw balance delta) is what keeps
    // standing funds from prior runs at this reused address from masking a
    // genuine shortfall — a short delivery shows up in `delivered_amount`, and
    // stale funds can only ever help the on-chain floor be met sooner.
    // (A fresh recipient per run would fully isolate runs, but conflicts with
    // the deterministic-recovery design. The residual is a narrow window where
    // the SDK over-reports AND stale funds happen to cover it.)
    //
    // For a parity (USD-stable) source, also assert the fees-excluded guarantee:
    // the recipient lands ~the requested amount, within the slippage band.
    if let (Some(target), Some(d)) = (parity_min_out, delivered) {
        let floor = reduce_by_bps(target, SLIPPAGE_TOLERANCE_BPS);
        assert!(
            d >= floor,
            "fees-excluded: delivered {d} should be >= {floor} \
             (requested {target} less {SLIPPAGE_TOLERANCE_BPS} bps) — recipient landed short"
        );
    }

    // Minimum increase we require to observe on-chain.
    let onchain_floor = match (delivered, parity_min_out) {
        // Trust the SDK's per-payment delivered amount. Confirm it landed.
        (Some(d), _) => reduce_by_bps(d, ONCHAIN_TOLERANCE_BPS),
        // delivered unknown (terminal reached before the amount was recorded)
        // but we have a parity target: require ~that amount, slippage-adjusted.
        (None, Some(target)) => reduce_by_bps(target, SLIPPAGE_TOLERANCE_BPS),
        // No SDK amount and no parity target: only confirm some funds arrived.
        (None, None) => {
            warn!(
                "Conversion Completed without a delivered_amount and no parity target; \
                 verifying only that some funds arrived on-chain"
            );
            1
        }
    };
    let final_balance = wait_for_evm_balance_increase(
        &rpc_url,
        &contract,
        recipient,
        baseline,
        onchain_floor,
        SETTLE_TIMEOUT_SECS,
    )
    .await?;
    let on_chain_delta = final_balance.saturating_sub(baseline);
    info!(
        "On-chain {asset} delta = {on_chain_delta} (required floor {onchain_floor}, \
         SDK delivered {delivered:?})"
    );

    // 9. Verify the reported settlement transaction is the real thing: it must
    // exist on the destination chain, have succeeded, and credit the recipient.
    // A balance that merely went up proves funds arrived; this proves the hash
    // the SDK handed the integrator is the transaction that delivered them.
    match (provider, external_tx_hash.as_deref()) {
        (CrossChainProvider::Orchestra, None) => {
            panic!(
                "Orchestra reported Completed without an external_tx_hash; \
                 the settlement hash should be recorded on delivery"
            );
        }
        (_, Some(tx_hash)) => {
            let credited = wait_for_evm_settlement_tx(
                &rpc_url,
                tx_hash,
                &contract,
                recipient,
                SETTLE_TIMEOUT_SECS,
            )
            .await?;
            info!("Settlement tx {tx_hash} credited {credited} {asset} to {recipient}");
            assert!(
                credited > 0,
                "settlement tx {tx_hash} credited nothing to {recipient}"
            );
            if let Some(d) = delivered {
                let floor = reduce_by_bps(d, ONCHAIN_TOLERANCE_BPS);
                assert!(
                    credited >= floor,
                    "settlement tx {tx_hash} credited {credited}, below the {floor} implied \
                     by the SDK-reported delivered_amount {d}"
                );
            }
        }
        // Boltz does not carry a settlement hash yet; nothing to verify.
        (CrossChainProvider::Boltz, None) => {}
    }

    log_evm_recovery_balance(&rpc_url, &contract, recipient, asset).await;
    Ok(())
}

/// How a receive test decides on the source amount and the min-out assertion.
enum ReceiveTestPlan {
    /// Alice targets a specific delivery amount, always in USDB base units
    /// (6dp, `1_000_000 = $1`) regardless of the destination asset. The SDK
    /// translates internally to destination-native units (sats for BTC
    /// destinations via the live BTC/USD rate). EVM wallet needs at least
    /// `min_source` in the source token + gas ETH.
    FeesExcluded { target: u128, min_source: u128 },
    /// Sweep the EVM wallet's source-token balance (optionally capped by
    /// `cap`). Amount passed to the SDK is the source balance numerically:
    /// safe because Arbitrum USDC is 6dp, same as USDB.
    FeesIncludedSweep { min_source: u128, cap: Option<u128> },
}

/// Shared flow for the three receive tests: discover the Arbitrum
/// source-asset receive route (`source_asset` is the external-chain ticker,
/// e.g. `"USDT"` or `"USDC"`), gate on ETH-for-gas and source-token balance,
/// call `receive_payment`, sign + broadcast the source-token deposit from
/// the EVM wallet, wait for both the tx to confirm and Alice's Spark-side
/// balance (BTC sats or USDB, per `destination`) to increase.
///
/// Skips (warn + `Ok`) when no matching route, the EVM wallet lacks ETH for
/// gas, or its source-token balance is below the plan's minimum.
async fn run_cross_chain_evm_receive(
    alice: &mut SdkInstance,
    mnemonic: &str,
    usdb_token_id: &str,
    source_asset: &str,
    destination: SparkAsset,
    plan: ReceiveTestPlan,
) -> Result<()> {
    let (recipient, signer) = mainnet_evm_recipient(mnemonic)?;
    let dest_label = spark_asset_label(&destination, usdb_token_id);
    info!(
        "Cross-chain receive: Arbitrum {source_asset} → {dest_label}. Sender EVM wallet \
         {recipient} (m/44'/60'/0'/0/0)"
    );

    // 1. Discover the Orchestra {source_asset}-on-Arbitrum receive route.
    let routes = alice
        .sdk
        .get_cross_chain_routes(&CrossChainRouteFilter::Receive {
            contract_address: None,
            delivery_method: None,
        })
        .await?;
    let Some(route) = routes.into_iter().find(|r| {
        r.provider == CrossChainProvider::Orchestra
            && is_target_chain(r)
            && r.asset.eq_ignore_ascii_case(source_asset)
    }) else {
        warn!("No Orchestra {source_asset} receive route on Arbitrum One; skipping");
        return Ok(());
    };
    let source_contract = route
        .contract_address
        .clone()
        .ok_or_else(|| anyhow::anyhow!("{source_asset} receive route has no contract address"))?;
    let Some(rpc_url) = evm_rpc_url(&route.chain) else {
        warn!("No JSON-RPC endpoint for chain {}; skipping", route.chain);
        return Ok(());
    };
    info!(
        "Selected receive route: {source_asset} on {} ({source_contract})",
        route.chain
    );

    // Confirm the route lands the requested destination.
    if !route.accepts_asset(&destination) {
        warn!(
            "Route {source_asset}→Arbitrum does not offer {dest_label} destination \
             (accepted_assets={:?}); skipping",
            route.accepted_assets
        );
        return Ok(());
    }
    assert_publishes_limits(&route, &destination)?;

    // 2. Gas-for-broadcast check.
    let eth_balance = evm_native_balance(&rpc_url, &recipient).await?;
    if eth_balance < MIN_ARBITRUM_ETH_WEI {
        warn!(
            "Recipient {recipient} has {eth_balance} wei on Arbitrum \
             (< {MIN_ARBITRUM_ETH_WEI} needed to pay gas); skipping"
        );
        return Ok(());
    }
    info!("Recipient ETH balance: {eth_balance} wei");

    // 3. Source-balance check + plan resolution.
    let source_balance = evm_erc20_balance(&rpc_url, &source_contract, &recipient).await?;
    info!("Recipient {source_asset} balance: {source_balance}");
    let (fee_mode, amount, parity_min_out): (CrossChainFeeMode, u128, Option<u128>) = match &plan {
        ReceiveTestPlan::FeesExcluded { target, min_source } => {
            if source_balance < *min_source {
                warn!(
                    "Recipient {source_asset} balance {source_balance} below fees-excluded \
                     minimum {min_source}; skipping"
                );
                return Ok(());
            }
            // Parity assertion needs target and delivered in matching units.
            // USDB destinations do. BTC destinations land sats and would need
            // a BTC/USD conversion (skipped for the signal it adds).
            let parity = match &destination {
                SparkAsset::Token { .. } => Some(*target),
                SparkAsset::Bitcoin => None,
            };
            (CrossChainFeeMode::FeesExcluded, *target, parity)
        }
        ReceiveTestPlan::FeesIncludedSweep { min_source, cap } => {
            if source_balance < *min_source {
                warn!(
                    "Recipient {source_asset} balance {source_balance} below sweep minimum \
                     {min_source}; skipping"
                );
                return Ok(());
            }
            let sweep = cap.map(|c| c.min(source_balance)).unwrap_or(source_balance);
            info!("Sweep amount: {sweep} (from balance {source_balance}, cap {cap:?})");
            (CrossChainFeeMode::FeesIncluded, sweep, None)
        }
    };

    // 4. Baseline Alice's destination-side balance (sats for BTC, token base
    //    units for USDB).
    let (baseline_sats, baseline_usdb) = alice_balances(alice, usdb_token_id).await?;
    let baseline: u128 = match &destination {
        SparkAsset::Bitcoin => u128::from(baseline_sats),
        SparkAsset::Token { .. } => baseline_usdb,
    };
    info!("Alice baseline {dest_label}: {baseline}");

    // On BTC destinations, one cent of Orchestra rounding is ~100 bps of a $1
    // sat target (cent quantum ÷ $1 = 1%), which sits right on the SDK's
    // default drift threshold and flakes over integer rounding. Widen the
    // budget for this test class only. USDB destinations already survive the
    // default because the SDK compensates via the USDB rounding margin.
    let max_slippage_bps = match &destination {
        SparkAsset::Bitcoin => Some(200),
        SparkAsset::Token { .. } => None,
    };

    // 5. Ask the SDK to prepare the cross-chain receive.
    let response = alice
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::CrossChain {
                route: route.clone(),
                amount,
                destination: Some(destination.clone()),
                fee_mode: Some(fee_mode),
                max_slippage_bps,
                target_overpay_bps: None,
                refund_address: None,
            },
        })
        .await?;
    let info = response
        .cross_chain_info
        .ok_or_else(|| anyhow::anyhow!("receive_payment returned no cross_chain_info"))?;
    info!(
        "Receive prepared: deposit_address={} deposit_amount={} expected_received={} \
         service_fee_amount={} service_fee_asset={:?} service_fee_asset_decimals={:?} \
         expires_at={}",
        info.deposit_address,
        info.deposit_amount,
        info.expected_received_amount,
        info.service_fee_amount,
        info.service_fee_asset,
        info.service_fee_asset_decimals,
        info.expires_at
    );
    // Locks the fee-wiring plumbing in place: `service_fee_amount` is the
    // quote's total fee in `service_fee_asset` units and is always populated
    // on a receive quote. `service_fee_asset` is `Some(fee_asset)` unless the
    // quote reports BTC as the fee unit, which none of these USD-stable-source
    // routes does.
    assert!(
        info.service_fee_amount > 0,
        "cross-chain receive {source_asset}→{dest_label}: expected nonzero \
         service_fee_amount, got 0",
    );
    assert!(
        info.service_fee_asset.is_some(),
        "cross-chain receive {source_asset}→{dest_label}: expected some \
         service_fee_asset for a USD-stable source, got None",
    );

    // Prepare-time reconciliation for eyeballing in the log. Meaningful only
    // when deposit and expected share units (USDB destination). For BTC
    // destinations `deposit_amount` is in source-asset units and
    // `expected_received_amount` is in sats, so the delta is nonsense and
    // labeled as such.
    let implied_fee_from_prepare = i128::try_from(info.deposit_amount).unwrap_or(i128::MAX)
        - i128::try_from(info.expected_received_amount).unwrap_or(i128::MAX);
    let reconciliation_scope = match &destination {
        SparkAsset::Token { .. } => {
            "matched-units: implied_fee = service_fee + external bridge/gas cost"
        }
        SparkAsset::Bitcoin => "unmatched-units: source USDC vs sats, implied_fee not comparable",
    };
    info!(
        "[cross-chain-fee-check] {source_asset}→{dest_label} fee_mode={fee_mode:?} \
         deposit={} expected={} service_fee={} {:?} implied_fee={implied_fee_from_prepare} \
         ({reconciliation_scope})",
        info.deposit_amount,
        info.expected_received_amount,
        info.service_fee_amount,
        info.service_fee_asset,
    );

    // 6. Confirm the EVM wallet holds enough source-token for the SDK-sized
    //    deposit. Only meaningful for fees-excluded (sweep case has
    //    `deposit_amount == source_balance` by construction).
    if source_balance < info.deposit_amount {
        warn!(
            "Recipient {source_asset} balance {source_balance} < SDK-computed deposit {} \
             (fees + overpay pushed it over the balance); skipping",
            info.deposit_amount
        );
        return Ok(());
    }

    // 7. Broadcast the ERC-20 transfer.
    drain_events(alice);
    let tx_hash = evm_send_erc20(
        &rpc_url,
        &signer,
        &source_contract,
        &info.deposit_address,
        info.deposit_amount,
    )
    .await?;
    wait_for_evm_tx_confirmation(&rpc_url, &tx_hash, TX_CONFIRM_TIMEOUT_SECS).await?;
    info!("{source_asset} deposit confirmed on Arbitrum: {tx_hash}");

    // 8. Wait for the delivered amount to land on Alice's Spark side.
    //    Orchestra's background monitor reconciles once bridging completes.
    let final_balance: u128 = match &destination {
        SparkAsset::Bitcoin => u128::from(
            wait_for_balance(
                &alice.sdk,
                Some(
                    u64::try_from(baseline)
                        .unwrap_or(u64::MAX)
                        .saturating_add(1),
                ),
                None,
                SETTLE_TIMEOUT_SECS,
            )
            .await?,
        ),
        SparkAsset::Token { .. } => {
            wait_for_token_balance_increase(
                &alice.sdk,
                usdb_token_id,
                baseline,
                SETTLE_TIMEOUT_SECS,
            )
            .await?
        }
    };
    let delivered = final_balance.saturating_sub(baseline);
    info!(
        "Alice {dest_label} delivered: {delivered} (baseline {baseline} → final {final_balance})"
    );

    // Cost decomposition:
    //   `expected_received - delivered`: how much reality fell BELOW the SDK's
    //     prepare-time estimate. On USDB destinations the estimate is already
    //     shaved by the rounding margin, so any negative delta signals under-
    //     delivery beyond the expected margin. Meaningful across both kinds.
    //   `total_spread = deposit - delivered`: single-number cost, only
    //     meaningful for stable-to-stable routes where deposit and delivery
    //     share units. Omitted for BTC destinations (source is 6dp USD-stable,
    //     delivery is sats).
    let expected_vs_delivered = i128::try_from(delivered).unwrap_or(i128::MAX)
        - i128::try_from(info.expected_received_amount).unwrap_or(i128::MAX);
    match &destination {
        SparkAsset::Token { .. } => {
            let total_spread = info.deposit_amount.saturating_sub(delivered);
            info!(
                "[cross-chain-breakdown] {source_asset} → USDB: deposit={} expected={} \
                 delivered={} total_spread={total_spread} \
                 expected_vs_delivered={expected_vs_delivered}",
                info.deposit_amount, info.expected_received_amount, delivered
            );
        }
        SparkAsset::Bitcoin => {
            info!(
                "[cross-chain-breakdown] {source_asset} → BTC: deposit={} (source units) \
                 expected={} sats delivered={} sats expected_vs_delivered={expected_vs_delivered}",
                info.deposit_amount, info.expected_received_amount, delivered
            );
        }
    }

    // 9. The delivery has to reach event listeners, not just the balance.
    //    The inbound payment carries Orchestra conversion info, and treating a
    //    conversion-tagged payment as an internal leg has the event middleware
    //    swallow it, leaving an app with no signal that the money arrived.
    let event_payment = wait_for_payment_succeeded_event(
        &mut alice.events,
        PaymentType::Receive,
        RECEIVE_EVENT_TIMEOUT_SECS,
    )
    .await
    .map_err(|e| {
        anyhow::anyhow!(
            "cross-chain receive {source_asset}→{dest_label} delivered {delivered} but emitted \
             no PaymentSucceeded event: {e}"
        )
    })?;
    info!(
        "Receive event: payment {} for {} ({:?}), conversion_info present: {}",
        event_payment.id,
        event_payment.amount,
        event_payment.method,
        conversion_info_of(&event_payment).is_some()
    );

    // Delivery fulfils the invoice the receive was quoted against, so the
    // success event already names the conversion. The delivered amount and
    // deposit hash follow in a PaymentMetadataUpdated event once Orchestra
    // confirms the order, unless the monitor confirmed it first.
    let Some(ConversionInfo::Orchestra { status, .. }) = conversion_info_of(&event_payment) else {
        anyhow::bail!(
            "cross-chain receive {source_asset}→{dest_label}: PaymentSucceeded for {} carried \
             no Orchestra conversion info",
            event_payment.id
        );
    };
    let event_payment = if *status == ConversionStatus::Completed {
        event_payment
    } else {
        wait_for_completed_conversion_event(
            &mut alice.events,
            &event_payment.id,
            SETTLE_TIMEOUT_SECS,
        )
        .await?
    };

    // On a receive the external side is the source, so the hash has to be the
    // deposit this test broadcast at step 7.
    let Some(ConversionInfo::Orchestra {
        external_tx_hash: Some(hash),
        ..
    }) = conversion_info_of(&event_payment)
    else {
        anyhow::bail!(
            "cross-chain receive {source_asset}→{dest_label}: completed conversion on {} \
             carries no external_tx_hash",
            event_payment.id
        );
    };
    assert_eq!(
        hash.to_lowercase(),
        tx_hash.to_lowercase(),
        "external_tx_hash should be the {source_asset} deposit this test sent"
    );
    info!(
        "Receive external tx {hash} matches the deposit sent for payment {}",
        event_payment.id
    );

    // 10. Assert the fees-excluded contract when a parity target is set.
    if let Some(target) = parity_min_out {
        let floor = reduce_by_bps(target, SLIPPAGE_TOLERANCE_BPS);
        assert!(
            delivered >= floor,
            "fees-excluded receive: delivered {delivered} should be >= {floor} \
             (target {target} less {SLIPPAGE_TOLERANCE_BPS} bps)"
        );
    } else {
        assert!(
            delivered > 0,
            "sweep receive: expected some {dest_label} delivered, got {delivered}"
        );
        let deposit_pct = delivered.saturating_mul(10_000) / amount.max(1);
        info!(
            "Sweep receive: {delivered} {dest_label} delivered for {amount} {source_asset} \
             deposit ({deposit_pct} bps of source, i.e. {}%)",
            deposit_pct / 100
        );
    }

    log_evm_recovery_balance(&rpc_url, &source_contract, &recipient, source_asset).await;
    Ok(())
}

/// Short label for a receive destination, used in log lines. Distinguishes
/// BTC (sats) from USDB by matching the token identifier against Alice's
/// active USDB token id. Any other token identifier renders as
/// `Token(...prefix)` for debuggability.
fn spark_asset_label(destination: &SparkAsset, usdb_token_id: &str) -> String {
    match destination {
        SparkAsset::Bitcoin => "BTC".to_string(),
        SparkAsset::Token { token_identifier } if token_identifier == usdb_token_id => {
            "USDB".to_string()
        }
        SparkAsset::Token { token_identifier } => {
            format!(
                "Token({}...)",
                &token_identifier[..token_identifier.len().min(12)]
            )
        }
    }
}

/// Whether Alice can cover the source leg of a cross-chain send. For a token
/// source she needs `amount_in` token base units plus the sats transfer fee. For
/// a BTC source she needs `amount_in + source_transfer_fee_sats` sats.
async fn alice_can_cover(
    alice: &SdkInstance,
    token_identifier: Option<&str>,
    amount_in: u128,
    source_transfer_fee_sats: u64,
) -> Result<bool> {
    let info = alice
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?;
    match token_identifier {
        Some(tid) => {
            let token_balance = info.token_balances.get(tid).map(|b| b.balance).unwrap_or(0);
            let ok = token_balance >= amount_in
                && u128::from(info.balance_sats) >= u128::from(source_transfer_fee_sats);
            if !ok {
                warn!(
                    "Funding check: have {token_balance} {tid} + {} sats; \
                     need {amount_in} {tid} + {source_transfer_fee_sats} sats",
                    info.balance_sats
                );
            }
            Ok(ok)
        }
        None => {
            let need = amount_in.saturating_add(u128::from(source_transfer_fee_sats));
            let ok = u128::from(info.balance_sats) >= need;
            if !ok {
                warn!(
                    "Funding check: have {} sats; need {need} sats \
                     (amount_in {amount_in} + transfer fee {source_transfer_fee_sats})",
                    info.balance_sats
                );
            }
            Ok(ok)
        }
    }
}

/// Short description of a conversion's provider handles, for correlating a run
/// with the provider dashboard / chain explorer when debugging.
fn describe_conversion(info: &ConversionInfo) -> String {
    match info {
        ConversionInfo::Orchestra {
            order_id,
            quote_id,
            chain,
            asset,
            recipient_address,
            ..
        } => format!(
            "Orchestra order_id={order_id} quote_id={quote_id} chain={chain} \
             asset={asset} recipient={recipient_address}"
        ),
        ConversionInfo::Boltz {
            swap_id,
            chain,
            asset,
            bridge_ref,
            recipient_address,
            ..
        } => format!(
            "Boltz swap_id={swap_id} chain={chain} asset={asset} \
             bridge_ref={bridge_ref:?} recipient={recipient_address}"
        ),
        ConversionInfo::Amm { conversion_id, .. } => {
            format!("AMM conversion_id={conversion_id} (unexpected for a cross-chain send)")
        }
    }
}

/// Waits for the PaymentMetadataUpdated event that carries `payment_id`'s
/// conversion as Completed. Earlier updates on the payment are skipped.
async fn wait_for_completed_conversion_event(
    events: &mut tokio::sync::mpsc::Receiver<SdkEvent>,
    payment_id: &str,
    timeout_secs: u64,
) -> Result<Payment> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now()).as_secs();
        let payment =
            wait_for_payment_metadata_updated_event(events, payment_id, remaining.max(1)).await?;
        if let Some(ConversionInfo::Orchestra {
            status: ConversionStatus::Completed,
            ..
        }) = conversion_info_of(&payment)
        {
            return Ok(payment);
        }
        info!(
            "PaymentMetadataUpdated for {payment_id} not Completed yet: {:?}",
            conversion_info_of(&payment).map(describe_conversion)
        );
    }
}

/// What a terminal `Completed` conversion reported about its delivery.
struct CompletedConversion {
    delivered_amount: Option<u128>,
    /// Settlement transaction on the destination chain. Orchestra reports one;
    /// Boltz does not yet carry it.
    external_tx_hash: Option<String>,
}

/// Poll the payment until its cross-chain `ConversionInfo` reaches a terminal
/// state. Returns what `Completed` reported. Errors on a failed/refunded
/// outcome or timeout. Logs the provider handles once and every status change,
/// so a debugging run has a trail to correlate against the provider/explorer.
async fn wait_for_cross_chain_completion(
    sdk: &BreezSdk,
    payment_id: &str,
    timeout_secs: u64,
) -> Result<CompletedConversion> {
    let start = Instant::now();
    let mut handles_logged = false;
    let mut last_status: Option<String> = None;
    loop {
        let payment = sdk
            .get_payment(GetPaymentRequest {
                payment_id: payment_id.to_string(),
            })
            .await?
            .payment;

        let conversion_info = payment.details.as_ref().and_then(|d| match d {
            PaymentDetails::Spark {
                conversion_info, ..
            }
            | PaymentDetails::Token {
                conversion_info, ..
            }
            | PaymentDetails::Lightning {
                conversion_info, ..
            } => conversion_info.as_ref(),
            _ => None,
        });

        if let Some(info) = conversion_info {
            if !handles_logged {
                info!("Cross-chain conversion: {}", describe_conversion(info));
                handles_logged = true;
            }
            let (status, delivered, external_tx_hash) = match info {
                ConversionInfo::Orchestra {
                    status,
                    delivered_amount,
                    external_tx_hash,
                    ..
                } => (status, *delivered_amount, external_tx_hash.clone()),
                ConversionInfo::Boltz {
                    status,
                    delivered_amount,
                    ..
                } => (status, *delivered_amount, None),
                // A cross-chain send should carry an Orchestra/Boltz conversion,
                // never a plain AMM one. Fail fast rather than spin to timeout.
                ConversionInfo::Amm { status, .. } => anyhow::bail!(
                    "cross-chain payment {payment_id} has an unexpected AMM conversion_info \
                     (status {status:?})"
                ),
            };
            let status_str = format!("{status:?}");
            if last_status.as_deref() != Some(status_str.as_str()) {
                info!(
                    "Cross-chain status: {status_str} (delivered_amount={delivered:?}, \
                     external_tx_hash={external_tx_hash:?}, elapsed {}s)",
                    start.elapsed().as_secs()
                );
                last_status = Some(status_str);
            }
            match status {
                ConversionStatus::Completed => {
                    return Ok(CompletedConversion {
                        delivered_amount: delivered,
                        external_tx_hash,
                    });
                }
                ConversionStatus::Failed
                | ConversionStatus::Refunded
                | ConversionStatus::RefundNeeded => {
                    anyhow::bail!("cross-chain conversion for {payment_id} ended in {status:?}")
                }
                ConversionStatus::Pending => {}
            }
        } else {
            debug!(
                "payment {payment_id} has no conversion_info yet (status {:?})",
                payment.status
            );
        }

        if start.elapsed() >= Duration::from_secs(timeout_secs) {
            anyhow::bail!(
                "timeout after {timeout_secs}s waiting for cross-chain completion on \
                 {payment_id} (last status {last_status:?})"
            );
        }
        // The status update arrives via the background monitor. Nudge a sync so
        // the locally-read payment reflects it promptly.
        let _ = sdk.sync_wallet(SyncWalletRequest {}).await;
        tokio::time::sleep(STATUS_POLL_INTERVAL).await;
    }
}
