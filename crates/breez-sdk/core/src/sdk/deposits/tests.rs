use bitcoin::{
    Amount, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, absolute::LockTime, transaction::Version,
};
use spark_wallet::{
    CurrencyAmount, InstantStaticDepositPlan, InstantStaticDepositQuote,
    InstantStaticDepositQuoteResult,
};

use crate::MaxOnchainFee;

use super::{
    CLAIM_TX_SIZE_VBYTES, ClaimDeferredReason, ClaimDepositOutcome, ClaimGuards, Fee,
    InstantClaimOutcome, InstantClaimPlan, MaxFee, Replaced, ResolvedMaxFee, SdkError, TxOutput,
    check_replacement_fee, claim_deposit_quote, fee_paid_sats, instant_claim_response,
    is_already_claimed_error, is_pending_confirmation_error, larger_ceiling,
    needs_own_ceiling_resolution, resolve_claim_ceiling, select_instant_claim_plan,
};

// ---- resolve_claim_ceiling / larger_ceiling ----

fn fixed(amount: u64) -> MaxFee {
    MaxFee {
        onchain: MaxOnchainFee::Fixed { amount },
        proportional_ppm: None,
        fixed_sats: None,
    }
}

#[test]
fn a_requested_ceiling_is_used_and_recorded() {
    let ceiling = resolve_claim_ceiling(Some(fixed(50_000)), Some(fixed(99)));
    assert_eq!(ceiling.effective, Some(fixed(50_000)));
    // Recorded so later automatic attempts are held to what the caller chose,
    // which is what lets a raised ceiling claim a deposit early unattended.
    assert_eq!(ceiling.stored, Some(fixed(50_000)));
}

#[test]
fn requesting_no_ceiling_claims_under_config_and_clears_the_stored_one() {
    let ceiling = resolve_claim_ceiling(None, Some(fixed(99)));
    assert_eq!(ceiling.effective, Some(fixed(99)));
    // A bare claim means "claim under the wallet defaults", so it also retires
    // any ceiling standing on the deposit.
    assert_eq!(ceiling.stored, None);
}

#[test]
fn no_ceiling_anywhere_leaves_nothing_to_claim_within() {
    let ceiling = resolve_claim_ceiling(None, None);
    assert_eq!(ceiling.effective, None);
    assert_eq!(ceiling.stored, None);
}

#[test]
fn a_requested_ceiling_replaces_the_configured_one() {
    // Not combined with it: a request below config must lower the claim, not
    // be raised back up to it.
    let ceiling = resolve_claim_ceiling(Some(fixed(10)), Some(fixed(99)));
    assert_eq!(ceiling.effective, Some(fixed(10)));
}

#[test]
fn a_raised_ceiling_governs_the_claim_at_maturity() {
    assert_eq!(
        larger_ceiling(&fixed(50_000), 50_000, &fixed(99), 99),
        fixed(50_000)
    );
}

#[test]
fn a_ceiling_lowered_to_hold_a_deposit_back_does_not_cap_its_mature_claim() {
    // Lowering it keeps the deposit from being claimed early. Capping the claim
    // at maturity too would leave a deposit set below the on-chain cost stuck
    // until someone intervened.
    assert_eq!(larger_ceiling(&fixed(10), 10, &fixed(99), 99), fixed(99));
}

#[test]
fn ceilings_are_compared_as_sats_not_by_shape() {
    // A rate and a fixed amount are only comparable once resolved, and the rate
    // here admits more despite the smaller number on its face.
    let rate = MaxFee {
        onchain: MaxOnchainFee::Rate { sat_per_vbyte: 5 },
        proportional_ppm: None,
        fixed_sats: None,
    };
    assert_eq!(larger_ceiling(&rate, 495, &fixed(99), 99), rate);
    assert_eq!(larger_ceiling(&fixed(99), 99, &rate, 495), rate);
}

#[test]
fn an_equal_ceiling_keeps_the_deposit_own() {
    // Nothing to gain from swapping, and the deposit's own is the more specific.
    assert_eq!(larger_ceiling(&fixed(99), 99, &fixed(99), 99), fixed(99));
}

// ---- instant_claim_response ----

fn declined(reason: ClaimDeferredReason) -> InstantClaimOutcome {
    InstantClaimOutcome::Declined {
        error: SdkError::Generic("declined".to_string()),
        max_fee_sats: None,
        reason,
    }
}

#[test]
fn a_submitted_early_claim_returns_no_payment_yet() {
    let response = instant_claim_response(&InstantClaimOutcome::Submitted("claim-1".to_string()));
    // The transfer settles asynchronously, so the caller watches for it rather
    // than reading it off this response: only Settled carries a payment.
    assert!(matches!(response.outcome, ClaimDepositOutcome::Submitted));
}

#[test]
fn a_declined_early_claim_defers_rather_than_failing() {
    // The deposit falls through to the claim at maturity, so this is an
    // ordinary outcome and the caller is told what it would have cost.
    let response = instant_claim_response(&declined(ClaimDeferredReason::MaxFeeExceeded {
        required_fee_sats: 5_000,
        max_fee_sats: 1_000,
    }));
    let ClaimDepositOutcome::Deferred { reason } = response.outcome else {
        panic!("a declined early claim must defer, not fail")
    };
    assert_eq!(
        reason,
        ClaimDeferredReason::MaxFeeExceeded {
            required_fee_sats: 5_000,
            max_fee_sats: 1_000,
        }
    );
}

#[test]
fn a_deposit_too_shallow_for_any_plan_defers_without_a_fee() {
    let response = instant_claim_response(&declined(ClaimDeferredReason::NoEarlyClaimAvailable));
    let ClaimDepositOutcome::Deferred { reason } = response.outcome else {
        panic!("too shallow for a plan must defer")
    };
    assert_eq!(reason, ClaimDeferredReason::NoEarlyClaimAvailable);
}

#[test]
fn a_provider_decline_is_not_reported_as_a_depth_to_wait_out() {
    // Waiting for a confirmation does not address an unreachable provider, so
    // this must not collapse into NoEarlyClaimAvailable.
    let response = instant_claim_response(&declined(ClaimDeferredReason::ProviderDeclined {
        message: "transport error".to_string(),
    }));
    let ClaimDepositOutcome::Deferred { reason } = response.outcome else {
        panic!("a provider decline must defer")
    };
    assert_eq!(
        reason,
        ClaimDeferredReason::ProviderDeclined {
            message: "transport error".to_string()
        }
    );
}

#[test]
fn only_a_ceiling_differing_from_config_is_resolved_on_its_own() {
    let config = fixed(99);
    // Nothing of its own, so the ceiling resolved once for the pass serves.
    assert!(!needs_own_ceiling_resolution(None, Some(&config)));
    // The same value resolves to the same sats, so re-resolving it would buy a
    // second fee lookup and nothing else.
    assert!(!needs_own_ceiling_resolution(
        Some(&fixed(99)),
        Some(&config)
    ));
    assert!(needs_own_ceiling_resolution(
        Some(&fixed(50_000)),
        Some(&config)
    ));
    // Lower than the configured ceiling counts as differing too: the deposit is
    // being held back, which the pass ceiling would not do.
    assert!(needs_own_ceiling_resolution(
        Some(&fixed(10)),
        Some(&config)
    ));
    // Nothing configured at all, so the pass has no ceiling to fall back on.
    assert!(needs_own_ceiling_resolution(Some(&fixed(10)), None));
    assert!(!needs_own_ceiling_resolution(None, None));
    // Equal values of a different variant are still equal.
    assert!(!needs_own_ceiling_resolution(
        Some(&MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 4 },
            proportional_ppm: None,
            fixed_sats: None,
        }),
        Some(&MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 4 },
            proportional_ppm: None,
            fixed_sats: None,
        })
    ));
    // A different proportional part is a different ceiling.
    assert!(needs_own_ceiling_resolution(
        Some(&MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 4 },
            proportional_ppm: Some(750),
            fixed_sats: None,
        }),
        Some(&MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 4 },
            proportional_ppm: None,
            fixed_sats: None,
        })
    ));
    // A different fixed part is a different ceiling.
    assert!(needs_own_ceiling_resolution(
        Some(&MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 4 },
            proportional_ppm: None,
            fixed_sats: Some(500),
        }),
        Some(&MaxFee {
            onchain: MaxOnchainFee::Rate { sat_per_vbyte: 4 },
            proportional_ppm: None,
            fixed_sats: None,
        })
    ));
}

// ---- ResolvedMaxFee ----

#[test]
fn a_fixed_part_adds_to_a_rate() {
    let max_fee = ResolvedMaxFee::new(Fee::Rate { sat_per_vbyte: 1 }, 500, 0);
    assert_eq!(max_fee.ceiling_sats(0), 599);
    assert_eq!(max_fee.ceiling_sats(100_000_000), 599);
}

#[test]
fn rate_fixed_and_proportional_parts_add_up() {
    let max_fee = ResolvedMaxFee::new(Fee::Rate { sat_per_vbyte: 2 }, 500, 750);
    assert_eq!(
        max_fee.ceiling_sats(1_000_000),
        2 * CLAIM_TX_SIZE_VBYTES + 500 + 750
    );
}

#[test]
fn a_zero_fixed_part_adds_nothing() {
    let max_fee = ResolvedMaxFee::new(Fee::Rate { sat_per_vbyte: 1 }, 0, 0);
    assert_eq!(max_fee.ceiling_sats(1_000), CLAIM_TX_SIZE_VBYTES);
}

#[test]
fn a_huge_fixed_part_saturates() {
    let max_fee = ResolvedMaxFee::new(Fee::Rate { sat_per_vbyte: 1 }, u64::MAX, 1_000);
    assert_eq!(max_fee.ceiling_sats(u64::MAX), u64::MAX);
}

#[test]
fn a_proportional_part_scales_the_ceiling_with_the_deposit() {
    // 2 sat/vbyte over the claim tx, plus 750 ppm of the deposit.
    let max_fee = ResolvedMaxFee::new(Fee::Rate { sat_per_vbyte: 2 }, 0, 750);
    let onchain = 2 * CLAIM_TX_SIZE_VBYTES;
    assert_eq!(max_fee.ceiling_sats(0), onchain);
    assert_eq!(max_fee.ceiling_sats(1_000_000), onchain + 750);
    assert_eq!(max_fee.ceiling_sats(100_000_000), onchain + 75_000);
    // Rounded down: 999 sats at 750 ppm is 0.749 sats.
    assert_eq!(max_fee.ceiling_sats(999), onchain);
}

#[test]
fn a_ceiling_without_a_proportional_part_ignores_the_deposit() {
    let max_fee = ResolvedMaxFee::new(Fee::Fixed { amount: 500 }, 0, 0);
    assert_eq!(max_fee.ceiling_sats(1_000), 500);
    assert_eq!(max_fee.ceiling_sats(100_000_000), 500);
}

#[test]
fn a_fixed_amount_takes_a_proportional_part_too() {
    let max_fee = ResolvedMaxFee::new(Fee::Fixed { amount: 500 }, 0, 1_000);
    assert_eq!(max_fee.ceiling_sats(0), 500);
    assert_eq!(max_fee.ceiling_sats(1_000_000), 1_500);
}

#[test]
fn a_huge_proportional_part_saturates() {
    let max_fee = ResolvedMaxFee::new(Fee::Fixed { amount: 1 }, 0, u32::MAX);
    assert_eq!(max_fee.ceiling_sats(u64::MAX), u64::MAX);
}

fn sats(value: u64) -> CurrencyAmount {
    CurrencyAmount {
        original_value: value,
        ..Default::default()
    }
}

/// Builds a quote for a `deposit_sats` UTXO with one fulfillment plan per
/// `(confirmations, credit_sats)` pair. The quote-level credit mirrors the
/// first plan's.
fn quote_result(deposit_sats: u64, plans: &[(i64, u64)]) -> InstantStaticDepositQuoteResult {
    InstantStaticDepositQuoteResult {
        quote: InstantStaticDepositQuote {
            id: "quote-id".to_string(),
            transaction_id: "tx".to_string(),
            output_index: 0,
            deposit_amount: sats(deposit_sats),
            credit_amount: sats(plans.first().map_or(0, |(_, credit)| *credit)),
            quote_signature: "00".to_string(),
        },
        fulfillment_plans: plans
            .iter()
            .enumerate()
            .map(
                |(i, (confirmations, credit_sats))| InstantStaticDepositPlan {
                    id: format!("plan-{i}"),
                    amount: sats(*credit_sats),
                    confirmations: *confirmations,
                },
            )
            .collect(),
    }
}

#[test]
fn quotes_the_fee_as_the_credit_shortfall() {
    // 20_000 deposit crediting 18_810 costs 1_190.
    let quote = claim_deposit_quote(1, 20_000, 18_810, false);
    assert_eq!(quote.confirmations_required, 1);
    assert_eq!(quote.credit_amount_sats, 18_810);
    assert_eq!(quote.fee_sats, 1_190);
    assert!(!quote.is_estimate);
}

#[test]
fn quotes_a_free_claim_at_a_zero_fee() {
    let quote = claim_deposit_quote(3, 20_000, 20_000, true);
    assert_eq!(quote.fee_sats, 0);
    assert!(quote.is_estimate);
}

#[test]
fn quotes_zero_rather_than_underflowing_on_a_credit_above_the_deposit() {
    // Not something the provider should return, but the arithmetic must not
    // wrap into an enormous fee if it ever does.
    let quote = claim_deposit_quote(0, 20_000, 25_000, false);
    assert_eq!(quote.fee_sats, 0);
}

#[test]
fn selects_zero_conf_plan_within_ceiling() {
    // Spread 1_000, ceiling 2_000 -> claim.
    let q = quote_result(100_000, &[(0, 99_000), (1, 99_500)]);
    let InstantClaimPlan::Claimable(plan) = select_instant_claim_plan(&q, 100_000, 2_000, 0, 3)
    else {
        panic!("expected a claimable 0-conf plan");
    };
    assert_eq!(plan.confirmations, 0);
}

#[test]
fn selects_shallowest_plan_when_no_zero_conf_plan() {
    // A deposit that has already confirmed gets no 0-conf plan: claim at the
    // shallowest depth offered rather than waiting for maturity.
    let q = quote_result(100_000, &[(1, 99_000), (2, 99_500)]);
    let InstantClaimPlan::Claimable(plan) = select_instant_claim_plan(&q, 100_000, 2_000, 1, 3)
    else {
        panic!("expected the 1-conf plan to be claimable");
    };
    assert_eq!(plan.confirmations, 1);
}

#[test]
fn selects_shallowest_plan_regardless_of_order() {
    let q = quote_result(100_000, &[(3, 99_900), (1, 99_500), (0, 99_000)]);
    let InstantClaimPlan::Claimable(plan) = select_instant_claim_plan(&q, 100_000, 2_000, 0, 3)
    else {
        panic!("expected a claimable plan");
    };
    assert_eq!(plan.confirmations, 0);
}

#[test]
fn skips_a_plan_that_credits_no_sooner_than_maturity() {
    // The SSP quotes its floor, not this deposit's depth, so a deposit well
    // past maturity is still offered a shallow plan. Claiming it would pay a
    // spread for a wait the deposit no longer has.
    let q = quote_result(100_000, &[(1, 99_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 10_000, 1, 1),
        InstantClaimPlan::NoPlan
    ));
    // The same plan is worth claiming when maturity really is further out.
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 10_000, 1, 3),
        InstantClaimPlan::Claimable(_)
    ));
}

#[test]
fn skips_when_the_deposit_is_already_deep_enough_to_mature() {
    // The operator feed can lag the chain, so a deposit past maturity depth
    // still reaches the selector. Paying a spread buys no time.
    let q = quote_result(100_000, &[(1, 99_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 10_000, 5, 3),
        InstantClaimPlan::NoPlan
    ));
}

#[test]
fn skips_a_plan_the_deposit_is_not_deep_enough_for() {
    // The SSP quotes a floor above this deposit's depth: submitting it is
    // rejected on depth, so wait for a confirmation and re-quote.
    let q = quote_result(100_000, &[(2, 99_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 10_000, 1, 3),
        InstantClaimPlan::NoPlan
    ));
    // The same plan is claimable once the deposit reaches the floor.
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 10_000, 2, 3),
        InstantClaimPlan::Claimable(_)
    ));
}

#[test]
fn skips_when_no_plans_offered() {
    let q = quote_result(100_000, &[]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 100_000, 0, 3),
        InstantClaimPlan::NoPlan
    ));
}

/// The substitution the claim-time binding rejects, seen from the fee gate: a
/// credit above the deposit's value has no spread to price, and saturating it
/// to zero would admit it against any ceiling.
#[test]
fn declines_a_credit_above_the_deposit_value() {
    let q = quote_result(100_000, &[(0, 125_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 0, 0, 3),
        InstantClaimPlan::CreditAboveDeposit {
            credit_sats: 125_000
        }
    ));
}

#[test]
fn declines_when_no_ceiling_is_set() {
    // An unset max fee reaches the gate as zero, which admits nothing. It is
    // recorded as a real ceiling, so configuring one later still retries.
    let q = quote_result(100_000, &[(0, 99_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 0, 0, 3),
        InstantClaimPlan::FeeExceeded { .. }
    ));
}

#[test]
fn gates_on_the_credit_the_claim_signs() {
    // The user statement signs the quote's credit, so that is what the ceiling
    // has to be checked against. Here the quote credits 90_000 while the plan
    // that gets selected (the shallowest) names 99_000: gating on the plan
    // would see a 1_000 spread and admit it, when the claim actually authorizes
    // a 10_000 one.
    let q = quote_result(100_000, &[(3, 90_000), (0, 99_000)]);
    assert_eq!(q.quote.credit_amount.original_value, 90_000);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 2_000, 0, 3),
        InstantClaimPlan::FeeExceeded {
            quoted_sats: 10_000,
            ..
        }
    ));
}

#[test]
fn skips_when_spread_over_ceiling() {
    // Spread 5_000 against a 1_000 ceiling -> skip.
    let q = quote_result(100_000, &[(0, 95_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 1_000, 0, 3),
        InstantClaimPlan::FeeExceeded { quoted_sats: 5_000 }
    ));
}

#[test]
fn rejects_any_spread_at_a_zero_ceiling() {
    let q = quote_result(100_000, &[(0, 99_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 0, 0, 3),
        InstantClaimPlan::FeeExceeded { .. }
    ));
}

#[test]
fn accepts_spread_equal_to_ceiling() {
    // Inclusive at the ceiling.
    let q = quote_result(100_000, &[(0, 99_000)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 100_000, 1_000, 0, 3),
        InstantClaimPlan::Claimable(_)
    ));
}

#[test]
fn one_ceiling_admits_small_declines_large() {
    // The SSP spread carries a term proportional to the deposit, so an absolute
    // ceiling admits small deposits and makes large ones wait: the inverse of a
    // bps cap. Spreads model `100 flat + 990 on-chain + 50 bps`.
    let ceiling = 2_000;
    // 20_000 deposit: spread 1_190 -> claimed.
    let small = quote_result(20_000, &[(0, 18_810)]);
    assert!(matches!(
        select_instant_claim_plan(&small, 20_000, ceiling, 0, 3),
        InstantClaimPlan::Claimable(_)
    ));
    // 1_000_000 deposit: spread 6_090 -> declined, waits for maturity.
    let large = quote_result(1_000_000, &[(0, 993_910)]);
    assert!(matches!(
        select_instant_claim_plan(&large, 1_000_000, ceiling, 0, 3),
        InstantClaimPlan::FeeExceeded { .. }
    ));
}

#[test]
fn treats_ssp_depth_rejections_as_retryable() {
    // Verbatim SSP rejections: the UTXO is not deep enough yet, or is deep
    // enough but has not propagated to every operator.
    assert!(is_pending_confirmation_error(
        "graphql error: UTXO does not have enough confirmations. Required: 1, got: 0"
    ));
    assert!(is_pending_confirmation_error(
        "graphql error: UTXO needs 1 confirmations on every Spark operator before it \
         can be claimed. Some operators have not seen it that deep yet. Retry in a \
         few seconds."
    ));
    // The Spark operators phrase it differently again, with a contraction.
    assert!(is_pending_confirmation_error(
        "deposit tx doesn't have enough confirmations: confirmation height: 100 \
         current block height: 100"
    ));
    // A rejected statement is terminal and must stay that way.
    assert!(!is_pending_confirmation_error(
        "graphql error: Something went wrong."
    ));
}

#[test]
fn prices_spread_off_passed_deposit_not_quote() {
    // The quote claims a 100_000 deposit, but we pass the real on-chain value
    // (50_000). Spread is priced off the passed value: 50_000 - 49_500 = 500,
    // within the 1_000 ceiling -> claim. Pricing off the quote's 100_000 would
    // give a 50_500 spread and decline, so a claim proves the passed value
    // drives the gate.
    let q = quote_result(100_000, &[(0, 49_500)]);
    assert!(matches!(
        select_instant_claim_plan(&q, 50_000, 1_000, 0, 3),
        InstantClaimPlan::Claimable(_)
    ));
}

fn outpoint(vout: u32) -> TxOutput {
    TxOutput {
        txid: "tx".to_string(),
        vout,
    }
}

fn refund_paying_out(out_sats: u64) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::null(),
            ..Default::default()
        }],
        output: vec![TxOut {
            value: Amount::from_sat(out_sats),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

#[test]
fn a_second_attempt_on_the_same_outpoint_is_refused() {
    let guards = ClaimGuards::default();
    let first = guards.try_acquire(outpoint(0));
    assert!(first.is_some());
    assert!(guards.try_acquire(outpoint(0)).is_none());
    drop(first);
    assert!(guards.try_acquire(outpoint(0)).is_some());
}

#[test]
fn different_outpoints_do_not_block_each_other() {
    let guards = ClaimGuards::default();
    let _first = guards.try_acquire(outpoint(0));
    assert!(guards.try_acquire(outpoint(1)).is_some());
}

#[test]
fn replacement_is_rejected_until_it_outbids_the_pending_refund() {
    let deposit = 100_000u64;
    let pending = 500u64;
    let vsize = refund_paying_out(0).vsize() as u64;
    let required = Replaced {
        fee_sats: pending,
        vsize,
    }
    .min_replacement_fee_sats(vsize);

    // Nothing on the network to outbid, so any fee is fine.
    assert!(check_replacement_fee(&refund_paying_out(deposit - 1), deposit, None).is_ok());

    let pending_refund = Replaced {
        fee_sats: pending,
        vsize,
    };

    // A single sat short of the floor is not enough, even though it pays
    // more than the refund it is trying to displace.
    let short = refund_paying_out(deposit - required + 1);
    assert!(fee_paid_sats(&short, deposit).unwrap() > pending);
    assert!(matches!(
        check_replacement_fee(&short, deposit, Some(pending_refund)),
        Err(SdkError::RefundReplacementFeeTooLow {
            pending_fee_sats,
            required_fee_sats,
            ..
        }) if pending_fee_sats == pending && required_fee_sats == required
    ));

    // Paying exactly the floor is accepted.
    let exact = refund_paying_out(deposit - required);
    assert!(check_replacement_fee(&exact, deposit, Some(pending_refund)).is_ok());
}

#[test]
fn an_already_claimed_deposit_is_not_a_claim_failure() {
    // What the SSP answers a claim at maturity with when an early claim has
    // already taken the UTXO.
    assert!(is_already_claimed_error(
        "SparkSdkError: Service error: service provider error: graphql error: \
         Static deposit has already been claimed, transaction_id: abc, output_index: 0, \
         transfer_id: 01a0"
    ));
    // A genuine failure still records why.
    assert!(!is_already_claimed_error(
        "deposit does not have enough confirmations"
    ));
    assert!(!is_already_claimed_error("insufficient funds"));
}

// ---- store_early_claim_status ----

#[cfg(all(feature = "sqlite", not(target_family = "wasm")))]
mod early_claim_status {
    use bitcoin::{
        Amount, ScriptBuf, Transaction, TxOut, absolute::LockTime, transaction::Version,
    };

    use crate::{
        InstantClaimStatus, MaxFee, MaxOnchainFee,
        sdk::{BreezSdk, test_sdk::offline_sdk_in},
        utils::utxo_fetcher::DetailedUtxo,
    };

    async fn offline_sdk() -> BreezSdk {
        let dir = std::env::temp_dir().join(format!(
            "breez-sdk-test-early-claim-{}",
            uuid::Uuid::new_v4()
        ));
        offline_sdk_in(dir.to_string_lossy().into_owned()).await
    }

    fn deposit() -> DetailedUtxo {
        let tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: vec![],
            output: vec![TxOut {
                value: Amount::from_sat(50_000),
                script_pubkey: ScriptBuf::new(),
            }],
        };
        DetailedUtxo {
            txid: tx.compute_txid(),
            tx,
            vout: 0,
            value: 50_000,
        }
    }

    fn submitted() -> InstantClaimStatus {
        InstantClaimStatus::Submitted {
            claim_id: "claim".to_string(),
        }
    }

    #[tokio::test]
    async fn a_submitted_claim_is_recorded_after_a_sync_removed_the_deposit() {
        let sdk = offline_sdk().await;
        let deposit = deposit();
        let txid = deposit.txid.to_string();
        sdk.storage
            .add_deposit(txid.clone(), 0, deposit.value, false)
            .await
            .unwrap();
        sdk.storage.delete_deposit(txid.clone(), 0).await.unwrap();

        sdk.store_early_claim_status(&deposit, None, submitted())
            .await
            .unwrap();

        let stored = sdk.stored_deposit(&txid, 0).await.unwrap().unwrap();
        assert_eq!(stored.instant_claim_status, Some(submitted()));
        assert_eq!(stored.amount_sats, deposit.value);
        sdk.disconnect().await.unwrap();
    }

    #[tokio::test]
    async fn a_deposit_that_matured_during_the_claim_stays_mature() {
        let sdk = offline_sdk().await;
        let deposit = deposit();
        let txid = deposit.txid.to_string();
        sdk.storage
            .add_deposit(txid.clone(), 0, deposit.value, true)
            .await
            .unwrap();

        sdk.store_early_claim_status(&deposit, None, submitted())
            .await
            .unwrap();

        let stored = sdk.stored_deposit(&txid, 0).await.unwrap().unwrap();
        assert!(stored.is_mature);
        assert_eq!(stored.instant_claim_status, Some(submitted()));
        sdk.disconnect().await.unwrap();
    }

    #[tokio::test]
    async fn a_deposit_added_back_keeps_the_max_fee_of_its_claim() {
        let sdk = offline_sdk().await;
        let deposit = deposit();
        let txid = deposit.txid.to_string();
        let max_fee = MaxFee {
            onchain: MaxOnchainFee::Fixed { amount: 1_000 },
            proportional_ppm: None,
            fixed_sats: None,
        };
        let declined = InstantClaimStatus::Declined {
            max_fee_sats: Some(1_000),
            confirmations: 0,
        };

        sdk.store_early_claim_status(&deposit, Some(max_fee.clone()), declined.clone())
            .await
            .unwrap();

        let stored = sdk.stored_deposit(&txid, 0).await.unwrap().unwrap();
        assert_eq!(stored.max_claim_fee, Some(max_fee));
        assert_eq!(stored.instant_claim_status, Some(declined));
        sdk.disconnect().await.unwrap();
    }
}
