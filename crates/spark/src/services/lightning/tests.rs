use super::*;
use crate::utils::time::web_time_to_prost_timestamp;

const EVERY_STATUS: [TransferStatus; 12] = [
    TransferStatus::SenderInitiated,
    TransferStatus::SenderKeyTweakPending,
    TransferStatus::SenderKeyTweaked,
    TransferStatus::ReceiverKeyTweaked,
    TransferStatus::ReceiverRefundSigned,
    TransferStatus::Completed,
    TransferStatus::Expired,
    TransferStatus::Returned,
    TransferStatus::SenderInitiatedCoordinator,
    TransferStatus::ReceiverKeyTweakLocked,
    TransferStatus::ReceiverKeyTweakApplied,
    TransferStatus::ApplyingSenderKeyTweak,
];

const EVERY_TYPE: [TransferType; 8] = [
    TransferType::PreimageSwap,
    TransferType::CooperativeExit,
    TransferType::Transfer,
    TransferType::UtxoSwap,
    TransferType::Swap,
    TransferType::CounterSwap,
    TransferType::PrimarySwapV3,
    TransferType::CounterSwapV3,
];

/// The money-critical case: a Spark-routed send pays the invoice itself, so
/// resuming one would pay the same invoice a second time over Lightning.
#[test]
fn only_preimage_swaps_resume() {
    for transfer_type in EVERY_TYPE {
        for status in EVERY_STATUS {
            if transfer_type != TransferType::PreimageSwap {
                assert!(
                    !is_resumable_send(transfer_type, status),
                    "{transfer_type:?} at {status} must never be resumed"
                );
            }
        }
    }
}

/// A settled or released transfer has no leaves left under the preimage
/// condition, so asking the SSP to pay again would open a request against
/// leaves that are gone.
#[test]
fn terminal_preimage_swaps_do_not_resume() {
    for status in [
        TransferStatus::Completed,
        TransferStatus::Expired,
        TransferStatus::Returned,
    ] {
        assert!(!is_resumable_send(TransferType::PreimageSwap, status));
    }
}

#[test]
fn in_flight_preimage_swaps_resume() {
    for status in EVERY_STATUS {
        if matches!(
            status,
            TransferStatus::Completed | TransferStatus::Expired | TransferStatus::Returned
        ) {
            continue;
        }
        assert!(
            is_resumable_send(TransferType::PreimageSwap, status),
            "{status} still holds committed leaves and must resume"
        );
    }
}
fn manifest_expiring_in(secs: u64) -> TransferManifest {
    let expiry = SystemTime::now() + Duration::from_secs(secs);
    TransferManifest {
        transfer_expiry_time: Some(web_time_to_prost_timestamp(&expiry).unwrap()),
        ..Default::default()
    }
}

#[test]
fn a_quoted_send_expires_when_its_manifest_says() {
    let manifest = manifest_expiring_in(DEFAULT_SEND_EXPIRY_SECS);
    assert_eq!(
        quoted_send_expiry(&manifest).unwrap(),
        prost_timestamp_to_web_time(manifest.transfer_expiry_time.as_ref().unwrap()).unwrap()
    );
}

#[test]
fn a_manifest_may_run_past_the_default_by_clock_skew_alone() {
    let within = manifest_expiring_in(DEFAULT_SEND_EXPIRY_SECS + MANIFEST_EXPIRY_SKEW_SECS / 2);
    assert!(quoted_send_expiry(&within).is_ok());
    let beyond = manifest_expiring_in(DEFAULT_SEND_EXPIRY_SECS + 2 * MANIFEST_EXPIRY_SKEW_SECS);
    assert!(quoted_send_expiry(&beyond).is_err());
}

#[test]
fn a_quoted_send_whose_manifest_names_no_expiry_gets_the_default() {
    let before = SystemTime::now() + Duration::from_secs(DEFAULT_SEND_EXPIRY_SECS);
    let expiry = quoted_send_expiry(&TransferManifest::default()).unwrap();
    assert!(expiry >= before);
    assert!(expiry <= SystemTime::now() + Duration::from_secs(DEFAULT_SEND_EXPIRY_SECS));
}

#[test]
fn an_unreadable_manifest_expiry_refuses_the_quote() {
    let manifest = TransferManifest {
        transfer_expiry_time: Some(prost_types::Timestamp {
            seconds: -1,
            nanos: 0,
        }),
        ..Default::default()
    };
    assert!(quoted_send_expiry(&manifest).is_err());
}
