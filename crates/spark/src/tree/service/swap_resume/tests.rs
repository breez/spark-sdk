use std::{str::FromStr, sync::Arc, time::Duration};

use macros::{async_test_all, test_all};
use platform_utils::tokio;

use super::*;
use crate::tree::{
    InMemoryTreeStore, ReservationPurpose,
    service::tests::{leaf_with_refund_sequence, service_over},
    tests::create_test_tree_node,
};

const LOOK_AGAIN: ResumedSwaps = ResumedSwaps {
    output_stored: false,
    unresolved: true,
};

#[test_all]
fn leftover_swap_action_by_status() {
    use TransferStatus::{
        ApplyingSenderKeyTweak, Completed, Expired, ReceiverKeyTweakApplied,
        ReceiverKeyTweakLocked, ReceiverKeyTweaked, ReceiverRefundSigned, Returned,
        SenderInitiated, SenderInitiatedCoordinator, SenderKeyTweakPending, SenderKeyTweaked,
        Unknown,
    };
    assert_eq!(
        leftover_swap_action(Some(Completed)),
        LeftoverSwapAction::Complete
    );
    for status in [
        SenderInitiated,
        SenderInitiatedCoordinator,
        SenderKeyTweakPending,
        ApplyingSenderKeyTweak,
        SenderKeyTweaked,
        ReceiverKeyTweaked,
        ReceiverKeyTweakLocked,
        ReceiverKeyTweakApplied,
        ReceiverRefundSigned,
    ] {
        assert_eq!(
            leftover_swap_action(Some(status)),
            LeftoverSwapAction::LookAgain
        );
    }
    for status in [Expired, Returned, Unknown] {
        assert_eq!(
            leftover_swap_action(Some(status)),
            LeftoverSwapAction::Leave
        );
    }
    assert_eq!(leftover_swap_action(None), LeftoverSwapAction::Leave);
}

#[test_all]
fn leftover_swap_ids_that_are_no_transfer_ids_are_left() {
    let id = "95c1f9b4-51f1-4426-8cc4-177b210273cc".to_string();
    assert_eq!(
        swap_transfer_ids(vec!["fake-reservation-id".to_string(), id.clone()]),
        vec![(id.clone(), TransferId::from_str(&id).unwrap())]
    );
}

/// A service over a store holding one leaf reserved for `purpose`, and the
/// reservation's id.
async fn service_with_reservation(
    purpose: ReservationPurpose,
) -> (SynchronousTreeService, LeavesReservationId) {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let leaf = leaf_with_refund_sequence("leaf", 2_000);
    service
        .state
        .add_leaves(std::slice::from_ref(&leaf))
        .await
        .unwrap();
    let reservation = service
        .reserve_leaves_by_ids(&[leaf.id], purpose)
        .await
        .unwrap();
    (service, reservation.id)
}

#[async_test_all]
async fn resume_swaps_without_reservations_is_over() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;

    assert_eq!(service.resume_swaps().await, ResumedSwaps::default());

    assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
}

#[async_test_all]
async fn resume_swaps_stays_open_when_the_lookup_fails() {
    for purpose in [ReservationPurpose::Payment, ReservationPurpose::Swap] {
        let (service, id) = service_with_reservation(purpose).await;

        assert_eq!(service.resume_swaps().await, LOOK_AGAIN);

        let transfer_id = TransferId::from_str(&id).unwrap();
        assert_eq!(
            *service.leftover_swaps.lock().await,
            Some(vec![(id.clone(), transfer_id)])
        );
        assert_eq!(
            service.state.reservation_ids(purpose).await.unwrap(),
            vec![id]
        );
    }
}

#[async_test_all]
async fn only_a_swap_that_can_still_complete_is_looked_at_again() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let pair = |id: &str| (id.to_string(), TransferId::generate());
    let unknown = pair("unknown");
    let pending = pair("pending");
    // Its claim fails: the service provider is unroutable.
    let completed = pair("completed");
    let statuses = HashMap::from([
        (pending.1.clone(), TransferStatus::SenderKeyTweakPending),
        (completed.1.clone(), TransferStatus::Completed),
    ]);

    let (again, output_stored) = service
        .settle_leftover_swaps(
            service.swap_service.as_ref().unwrap(),
            &[unknown, pending.clone(), completed.clone()],
            &statuses,
        )
        .await;

    assert_eq!(again, [pending, completed]);
    assert!(!output_stored);
}

#[async_test_all]
async fn resume_swaps_drops_a_pair_whose_reservation_is_gone() {
    let (service, id) = service_with_reservation(ReservationPurpose::Swap).await;
    service.resume_swaps().await;
    let listed = service.leftover_swaps.lock().await.clone();
    assert_eq!(listed.map(|swaps| swaps.len()), Some(1));

    service.state.finalize_reservation(&id, None).await.unwrap();
    assert_eq!(service.resume_swaps().await, ResumedSwaps::default());

    assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
}

#[async_test_all]
async fn resume_swaps_is_not_run_twice() {
    let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;
    let leftover_swaps = service.leftover_swaps.lock().await;

    let resumed = tokio::time::timeout(Duration::from_secs(1), service.resume_swaps())
        .await
        .unwrap();

    assert_eq!(resumed, LOOK_AGAIN);
    assert_eq!(*leftover_swaps, None);
}

#[async_test_all]
async fn resume_swaps_ignores_a_later_reservation() {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    service.resume_swaps().await;

    for (id, purpose) in [
        ("later payment", ReservationPurpose::Payment),
        ("later swap", ReservationPurpose::Swap),
    ] {
        let leaf = leaf_with_refund_sequence(id, 2_000);
        service
            .state
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        service
            .reserve_leaves_by_ids(&[leaf.id], purpose)
            .await
            .unwrap();
    }
    service.resume_swaps().await;

    assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
}

#[async_test_all]
async fn refresh_leaves_does_not_resume_swaps() {
    let (service, _) = service_with_reservation(ReservationPurpose::Swap).await;

    // The refresh itself fails: the operators are unroutable.
    assert!(service.refresh_leaves().await.is_err());

    assert_eq!(*service.leftover_swaps.lock().await, None);
}

/// A service over a store holding `old` (300) reserved for `purpose` next to an
/// available `other` (50), and the reservation's id.
async fn service_with_reserved_swap(
    purpose: ReservationPurpose,
) -> (SynchronousTreeService, LeavesReservationId) {
    let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
    let old = create_test_tree_node("old", 300);
    service
        .state
        .add_leaves(&[old.clone(), create_test_tree_node("other", 50)])
        .await
        .unwrap();
    let reservation = service
        .reserve_leaves_by_ids(&[old.id], purpose)
        .await
        .unwrap();
    (service, reservation.id)
}

fn swap_output() -> [TreeNode; 2] {
    [
        create_test_tree_node("new1", 100),
        create_test_tree_node("new2", 200),
    ]
}

fn sorted_ids(leaves: &[TreeNode]) -> Vec<String> {
    let mut ids: Vec<String> = leaves.iter().map(|leaf| leaf.id.to_string()).collect();
    ids.sort();
    ids
}

#[async_test_all]
async fn leftover_swap_output_replaces_the_reserved_leaves() {
    let (service, id) = service_with_reserved_swap(ReservationPurpose::Swap).await;

    let stored = service
        .store_leftover_swap_output(&id, &swap_output())
        .await
        .unwrap();

    assert!(stored);
    assert!(
        service
            .state
            .reservation_ids(ReservationPurpose::Swap)
            .await
            .unwrap()
            .is_empty()
    );
    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(sorted_ids(&leaves.available), ["new1", "new2", "other"]);
    assert_eq!(leaves.available_balance(), 350);
    assert_eq!(leaves.leaf_ids().len(), 3);
}

#[async_test_all]
async fn leftover_swap_output_is_not_stored_when_the_reservation_is_gone() {
    let (service, id) = service_with_reserved_swap(ReservationPurpose::Swap).await;
    service.state.finalize_reservation(&id, None).await.unwrap();

    let stored = service
        .store_leftover_swap_output(&id, &swap_output())
        .await
        .unwrap();

    assert!(!stored);
    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(sorted_ids(&leaves.available), ["other"]);
    assert_eq!(leaves.leaf_ids().len(), 1);
}

#[async_test_all]
async fn leftover_swap_without_output_keeps_the_reservation() {
    let (service, id) = service_with_reserved_swap(ReservationPurpose::Swap).await;

    let stored = service.store_leftover_swap_output(&id, &[]).await.unwrap();

    assert!(!stored);
    assert_eq!(
        service
            .state
            .reservation_ids(ReservationPurpose::Swap)
            .await
            .unwrap(),
        vec![id]
    );
    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(sorted_ids(&leaves.reserved_for_swap), ["old"]);
    assert_eq!(sorted_ids(&leaves.available), ["other"]);
}

#[async_test_all]
async fn leftover_payment_swap_output_goes_to_the_pool() {
    let (service, id) = service_with_reserved_swap(ReservationPurpose::Payment).await;

    let stored = service
        .store_leftover_swap_output(&id, &swap_output())
        .await
        .unwrap();

    assert!(stored);
    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(sorted_ids(&leaves.available), ["new1", "new2", "other"]);
    assert_eq!(leaves.available_balance(), 350);
    assert_eq!(sorted_ids(&leaves.reserved_for_payment), ["old"]);
}

#[async_test_all]
async fn a_payment_past_its_swap_keeps_its_output() {
    let (service, id) = service_with_reserved_swap(ReservationPurpose::Payment).await;
    let [paid, change] = swap_output();
    service
        .state
        .update_reservation(
            &id,
            std::slice::from_ref(&paid),
            std::slice::from_ref(&change),
        )
        .await
        .unwrap();

    service
        .store_leftover_swap_output(&id, &swap_output())
        .await
        .unwrap();

    let leaves = service.list_leaves().await.unwrap();
    assert_eq!(sorted_ids(&leaves.reserved_for_payment), ["new1"]);
    assert_eq!(sorted_ids(&leaves.available), ["new2", "other"]);
}
