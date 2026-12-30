use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use spark::services::{Transfer, TransferId, TransferStatus, TransferType};

use super::{HandoverOutcome, outcome_of_copies};

fn copy(status: TransferStatus, expiry_time: Option<u64>, updated_time: u64) -> Transfer {
    let key =
        PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::from_slice(&[1; 32]).unwrap());
    Transfer {
        id: TransferId::generate(),
        sender_identity_public_key: key,
        receiver_identity_public_key: key,
        status,
        total_value: 1_000,
        expiry_time,
        leaves: Vec::new(),
        created_time: Some(100),
        updated_time: Some(updated_time),
        transfer_type: TransferType::PreimageSwap,
        spark_invoice: None,
        receivers: Vec::new(),
    }
}

#[test]
fn no_copy_anywhere_is_undetermined_and_unheld() {
    assert!(matches!(
        outcome_of_copies(&[]),
        HandoverOutcome::Undetermined { held: false }
    ));
}

#[test]
fn a_prepared_copy_is_held_until_its_call_ends() {
    assert!(matches!(
        outcome_of_copies(&[copy(TransferStatus::SenderKeyTweakPending, Some(0), 150)]),
        HandoverOutcome::Undetermined { held: true }
    ));
}

#[test]
fn a_copy_returned_without_an_expiry_was_rolled_back() {
    let returned = copy(TransferStatus::Returned, Some(0), 150);
    let prepared = copy(TransferStatus::SenderKeyTweakPending, Some(0), 150);
    assert!(matches!(
        outcome_of_copies(&[returned.clone(), prepared]),
        HandoverOutcome::RolledBack { settled: false }
    ));
    assert!(matches!(
        outcome_of_copies(&[returned.clone(), returned]),
        HandoverOutcome::RolledBack { settled: true }
    ));
}

#[test]
fn a_copy_returned_once_its_expiry_passed_proves_nothing() {
    assert!(matches!(
        outcome_of_copies(&[copy(TransferStatus::Returned, Some(200), 250)]),
        HandoverOutcome::Undetermined { held: true }
    ));
    assert!(matches!(
        outcome_of_copies(&[copy(TransferStatus::Returned, Some(200), 150)]),
        HandoverOutcome::RolledBack { settled: true }
    ));
}
