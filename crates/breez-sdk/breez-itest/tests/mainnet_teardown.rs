//! Mainnet teardown (env-gated).
//!
//! Drains the deterministic "Bob" wallet back to the test account ("Alice"),
//! converting any tokens to **sats** as they are sent so Alice stays
//! sats-denominated and fundable for future runs. This doubles as a real test of
//! sending a full token balance through a token→sats conversion.
//!
//! Run **last** in CI (as an `if: always()` step) so funds are recovered even
//! when the conversion tests fail. Because Bob is deterministic, funds left by a
//! crashed run are recovered by the next teardown. Skips automatically (logging a
//! warning, returning `Ok`) unless the credentials below are set.
//!
//! # Required environment variables
//! - `MAINNET_TEST_MNEMONIC` — mnemonic of the test account. Also the primary gate.
//! - `BREEZ_API_KEY` — API key the mainnet SDK requires to function.
//!
//! # Optional
//! - `MAINNET_TEST_TOKEN_ID` — token to drain/convert; defaults to USDB.
//!
//! # Run locally
//! ```bash
//! MAINNET_TEST_MNEMONIC="..." BREEZ_API_KEY="..." \
//!   cargo test -p breez-sdk-itest --test mainnet_teardown -- --test-threads=1 --nocapture
//! ```

use anyhow::Result;
use breez_sdk_itest::*;
use breez_sdk_spark::*;
use tracing::{info, warn};

/// Generous slippage for the teardown conversion — returning liquid sats matters
/// more than price here.
const TEARDOWN_MAX_SLIPPAGE_BPS: u32 = 500;

/// Drain Bob back to Alice: first his tokens, converted to sats, then his sats.
#[test_log::test(tokio::test)]
async fn test_mainnet_teardown_drain_bob_to_alice() -> Result<()> {
    // Bob has no stable balance here: its worker would convert his sats to tokens
    // while they are being drained, and the tokens would land after the drain.
    // Alice needn't be funded, since she's the recipient.
    let Some((mut alice, bob, token_id, snap)) = mainnet_test_setup(false, false).await? else {
        return Ok(());
    };

    // Reclaim anything stuck mid-conversion first.
    if let Err(e) = bob.sdk.refund_pending_conversions().await {
        warn!("refund_pending_conversions failed (continuing): {e:#}");
    }

    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let bob_info = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?;
    let bob_token_balance = bob_info
        .token_balances
        .get(&token_id)
        .map(|b| b.balance)
        .unwrap_or(0);
    let bob_sats = bob_info.balance_sats;
    info!("Teardown: Bob holds {bob_token_balance} units of {token_id}, {bob_sats} sats");

    let alice_addr = alice
        .sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::SparkAddress,
        })
        .await?
        .payment_request;

    if bob_token_balance > 0 {
        info!("Teardown: draining {bob_token_balance} tokens to Alice via token→sats conversion");
        let prepare = bob
            .sdk
            .prepare_send_payment(PrepareSendPaymentRequest {
                payment_request: PaymentRequest::Input {
                    input: alice_addr.clone(),
                },
                amount: Some(bob_token_balance),
                token_identifier: Some(token_id.clone()),
                conversion_options: Some(ConversionOptions {
                    conversion_type: ConversionType::ToBitcoin {
                        from_token_identifier: token_id.clone(),
                    },
                    max_slippage_bps: Some(TEARDOWN_MAX_SLIPPAGE_BPS),
                    completion_timeout_secs: None,
                }),
                fee_policy: Some(FeePolicy::FeesIncluded),
            })
            .await?;

        let estimate = prepare
            .conversion_estimate
            .as_ref()
            .expect("Drain conversion should produce an estimate");
        assert!(
            matches!(
                estimate.options.conversion_type,
                ConversionType::ToBitcoin { .. }
            ),
            "Drain conversion should be Token→Bitcoin"
        );

        let resp = bob
            .sdk
            .send_payment(SendPaymentRequest {
                prepare_response: prepare,
                options: None,
                idempotency_key: None,
            })
            .await?;
        let details = resp
            .payment
            .conversion_details
            .expect("Drain should include conversion details");
        assert_eq!(
            details.conversions.len(),
            1,
            "Should have exactly one conversion (AMM)"
        );
        assert_ne!(
            details.conversions[0].from.asset.ticker, "BTC",
            "From asset should be a token"
        );

        // Confirm Alice receives the converted sats.
        wait_for_payment_succeeded_event(&mut alice.events, PaymentType::Receive, 120).await?;
    }

    // Drain Bob's sats. Runs before the final assertion so a partially-drained
    // Bob is still cleaned up.
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let remaining_sats = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .balance_sats;
    if remaining_sats > 0 {
        info!("Teardown: draining {remaining_sats} sats to Alice");
        let prepare = bob
            .sdk
            .prepare_send_payment(PrepareSendPaymentRequest {
                payment_request: PaymentRequest::Input {
                    input: alice_addr.clone(),
                },
                amount: Some(u128::from(remaining_sats)),
                token_identifier: None,
                conversion_options: None,
                fee_policy: Some(FeePolicy::FeesIncluded),
            })
            .await?;
        bob.sdk
            .send_payment(SendPaymentRequest {
                prepare_response: prepare,
                options: None,
                idempotency_key: None,
            })
            .await?;
        wait_for_payment_succeeded_event(&mut alice.events, PaymentType::Receive, 60).await?;
    }

    // Final assertion: Bob's tokens are fully drained. Deferred to the end so
    // the sat drain above still runs even on partial token cleanup.
    bob.sdk.sync_wallet(SyncWalletRequest {}).await?;
    let final_tokens = bob
        .sdk
        .get_info(GetInfoRequest {
            ensure_synced: Some(false),
        })
        .await?
        .token_balances
        .get(&token_id)
        .map(|b| b.balance)
        .unwrap_or(0);
    assert_eq!(final_tokens, 0, "Bob's tokens should be fully drained");

    log_test_diff(
        "test_mainnet_teardown_drain_bob_to_alice",
        &alice,
        &bob,
        &token_id,
        &snap,
    )
    .await?;
    info!("Teardown complete: Bob drained to Alice");
    Ok(())
}
