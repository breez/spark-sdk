use super::*;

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
