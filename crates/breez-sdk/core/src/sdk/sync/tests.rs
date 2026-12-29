use super::{claim_already_made, instant_claim_worth_attempting};
use crate::InstantClaimStatus;

fn declined(max_fee_sats: Option<u64>, confirmations: u32) -> InstantClaimStatus {
    InstantClaimStatus::Declined {
        max_fee_sats,
        confirmations,
    }
}

#[test]
fn instant_retry_declines_once_per_confirmation() {
    // Never attempted -> attempt.
    assert!(instant_claim_worth_attempting(None, 1, 500));
    // A confirmation deeper than the decline: the provider lowers both its
    // spread and its floor with depth, so retry.
    assert!(instant_claim_worth_attempting(
        Some(&declined(Some(500), 1)),
        2,
        500
    ));
    assert!(instant_claim_worth_attempting(
        Some(&declined(None, 1)),
        2,
        500
    ));
    // Same depth, but the ceiling that declined it has been raised.
    assert!(instant_claim_worth_attempting(
        Some(&declined(Some(500), 1)),
        1,
        600
    ));
    // Same depth and the same ceiling: nothing has moved, so do not re-quote.
    assert!(!instant_claim_worth_attempting(
        Some(&declined(Some(500), 1)),
        1,
        500
    ));
    // A decline no ceiling caused does not re-quote on a ceiling change.
    assert!(!instant_claim_worth_attempting(
        Some(&declined(None, 1)),
        1,
        600
    ));
    // A shallower depth than the decline, as a reorg would give.
    assert!(!instant_claim_worth_attempting(
        Some(&declined(Some(500), 2)),
        1,
        500
    ));
}

#[test]
fn a_ceiling_set_on_one_deposit_drives_its_retry() {
    // Declined under the configured ceiling, then given a higher one of its
    // own at the same depth: the deposit is re-quoted without waiting for a
    // confirmation. This is what makes raising a ceiling claim a deposit
    // early unattended.
    assert!(instant_claim_worth_attempting(
        Some(&declined(Some(99), 0)),
        0,
        50_000
    ));
    // Lowered below the ceiling that declined it, at the same depth: nothing
    // has opened up, so the hold-to-maturity direction costs no provider call.
    assert!(!instant_claim_worth_attempting(
        Some(&declined(Some(50_000), 0)),
        0,
        99
    ));
}

#[test]
fn a_claim_already_taken_is_recognised() {
    // The cascade skips these before either claim path runs, so this is the
    // guard rather than a second opinion alongside one.
    let submitted = InstantClaimStatus::Submitted {
        claim_id: "claim-1".to_string(),
    };
    assert!(claim_already_made(Some(&submitted)));
    // A credited deposit is still reported until the provider spends the
    // output, so it has to be skipped for as long as the record lives.
    assert!(claim_already_made(Some(&InstantClaimStatus::Claimed)));
    assert!(!claim_already_made(None));
    // A decline leaves the deposit to be claimed at maturity.
    assert!(!claim_already_made(Some(&declined(Some(500), 1))));
}
