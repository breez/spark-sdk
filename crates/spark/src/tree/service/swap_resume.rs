//! Completes the swaps an earlier run left reserved.

use std::collections::HashMap;

use tracing::{info, warn};

use super::SynchronousTreeService;
use crate::{
    services::{Swap, TransferId, TransferStatus},
    tree::{LeavesReservationId, TreeNode, TreeService, TreeServiceError},
};

/// What to do about a swap reservation found by the first call.
#[derive(Debug, PartialEq, Eq)]
enum LeftoverSwapAction {
    /// The service provider took the leaves: claim the swap's incoming transfer.
    Complete,
    /// The transfer can still complete: check again at the next call.
    LookAgain,
    /// Nothing to complete: the reservation is left to its timeout.
    Leave,
}

/// `status` is `None` for a transfer the lookup did not return.
fn leftover_swap_action(status: Option<TransferStatus>) -> LeftoverSwapAction {
    match status {
        Some(TransferStatus::Completed) => LeftoverSwapAction::Complete,
        Some(
            TransferStatus::SenderInitiated
            | TransferStatus::SenderInitiatedCoordinator
            | TransferStatus::SenderKeyTweakPending
            | TransferStatus::ApplyingSenderKeyTweak
            | TransferStatus::SenderKeyTweaked
            | TransferStatus::ReceiverKeyTweaked
            | TransferStatus::ReceiverKeyTweakLocked
            | TransferStatus::ReceiverKeyTweakApplied
            | TransferStatus::ReceiverRefundSigned,
        ) => LeftoverSwapAction::LookAgain,
        None
        | Some(TransferStatus::Expired | TransferStatus::Returned | TransferStatus::Unknown) => {
            LeftoverSwapAction::Leave
        }
    }
}

/// Pairs each reservation with the transfer named by its id, dropping an id
/// that is no transfer id.
fn swap_transfer_ids(
    reservation_ids: Vec<LeavesReservationId>,
) -> Vec<(LeavesReservationId, TransferId)> {
    reservation_ids
        .into_iter()
        .filter_map(|id| {
            let transfer_id = Swap::reservation_transfer_id(&id)?;
            Some((id, transfer_id))
        })
        .collect()
}

impl SynchronousTreeService {
    /// Completes the swaps behind the swap reservations found by the first call,
    /// once the service provider took their leaves. A failure is logged and retried
    /// at the next call, for as long as the reservation is stored. A later
    /// reservation belongs to a live swap and is never looked at. Returns whether a
    /// swap's output was stored.
    pub(super) async fn resume_leftover_swaps(&self) -> bool {
        let Some(swap) = &self.swap_service else {
            return false;
        };
        // Held for the whole pass, so an overlapping call returns.
        let Ok(mut leftover_swaps) = self.leftover_swaps.try_lock() else {
            return false;
        };
        if leftover_swaps.as_ref().is_some_and(Vec::is_empty) {
            return false;
        }
        let reservation_ids = match self.state.swap_reservation_ids().await {
            Ok(ids) => ids,
            Err(e) => {
                warn!("Could not read the swap reservations: {e:?}");
                return false;
            }
        };
        let swaps = match leftover_swaps.as_mut() {
            Some(swaps) => {
                swaps.retain(|(id, _)| reservation_ids.contains(id));
                swaps
            }
            None => leftover_swaps.insert(swap_transfer_ids(reservation_ids)),
        };
        if swaps.is_empty() {
            return false;
        }

        let transfer_ids: Vec<TransferId> = swaps.iter().map(|(_, id)| id.clone()).collect();
        let statuses = match swap.swap_transfer_statuses(&transfer_ids).await {
            Ok(statuses) => statuses,
            Err(e) => {
                warn!("Could not look up the transfers of the leftover swaps: {e:?}");
                return false;
            }
        };

        let (unresolved, output_stored) = self.settle_leftover_swaps(swap, swaps, &statuses).await;
        *swaps = unresolved;
        output_stored
    }

    /// Completes the swaps whose transfer completed, by the `statuses` looked up for
    /// them. Returns the ones to look at again at the next call, and whether a swap's
    /// output was stored.
    async fn settle_leftover_swaps(
        &self,
        swap: &Swap,
        swaps: &[(LeavesReservationId, TransferId)],
        statuses: &HashMap<TransferId, TransferStatus>,
    ) -> (Vec<(LeavesReservationId, TransferId)>, bool) {
        let mut unresolved = Vec::new();
        let mut output_stored = false;
        for (reservation_id, transfer_id) in swaps {
            let resolved = match leftover_swap_action(statuses.get(transfer_id).copied()) {
                LeftoverSwapAction::Leave => true,
                LeftoverSwapAction::LookAgain => false,
                LeftoverSwapAction::Complete => match self
                    .complete_leftover_swap(swap, reservation_id, transfer_id)
                    .await
                {
                    Ok(stored) => {
                        output_stored |= stored;
                        true
                    }
                    Err(e) => {
                        warn!("Could not complete leftover swap {reservation_id}: {e:?}");
                        false
                    }
                },
            };
            if !resolved {
                unresolved.push((reservation_id.clone(), transfer_id.clone()));
            }
        }
        (unresolved, output_stored)
    }

    async fn complete_leftover_swap(
        &self,
        swap: &Swap,
        reservation_id: &LeavesReservationId,
        transfer_id: &TransferId,
    ) -> Result<bool, TreeServiceError> {
        let leaves = swap.complete_swap(transfer_id).await?;
        self.store_leftover_swap_output(reservation_id, &leaves)
            .await
    }

    /// Stores the leaves claimed for a leftover swap in place of the reserved ones.
    /// Without leaves, or once the reservation is gone, nothing is stored. Returns
    /// whether the leaves were stored.
    async fn store_leftover_swap_output(
        &self,
        reservation_id: &LeavesReservationId,
        leaves: &[TreeNode],
    ) -> Result<bool, TreeServiceError> {
        if leaves.is_empty() {
            info!("Leftover swap {reservation_id} has no leaves to store, keeping its reservation");
            return Ok(false);
        }
        let reservation_ids = self.state.swap_reservation_ids().await?;
        if !reservation_ids.contains(reservation_id) {
            info!("Leftover swap {reservation_id} is no longer reserved, storing nothing");
            return Ok(false);
        }
        self.finalize_reservation(reservation_id.clone(), Some(leaves))
            .await?;
        info!(
            "Completed leftover swap {reservation_id} with {} new leaves",
            leaves.len()
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::{str::FromStr, sync::Arc, time::Duration};

    use macros::{async_test_all, test_all};
    use platform_utils::tokio;

    use super::*;
    use crate::tree::{
        InMemoryTreeStore, ReservationPurpose,
        service::tests::{leaf_with_refund_sequence, service_over},
        tests::create_test_tree_node,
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
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;

        service.resume_swaps().await;

        assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
    }

    #[async_test_all]
    async fn resume_swaps_stays_open_when_the_lookup_fails() {
        let (service, id) = service_with_reservation(ReservationPurpose::Swap).await;

        service.resume_swaps().await;

        let transfer_id = TransferId::from_str(&id).unwrap();
        assert_eq!(
            *service.leftover_swaps.lock().await,
            Some(vec![(id.clone(), transfer_id)])
        );
        assert_eq!(
            service.state.swap_reservation_ids().await.unwrap(),
            vec![id]
        );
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
        service.resume_swaps().await;

        assert_eq!(*service.leftover_swaps.lock().await, Some(vec![]));
    }

    #[async_test_all]
    async fn resume_swaps_is_not_run_twice() {
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;
        let leftover_swaps = service.leftover_swaps.lock().await;

        tokio::time::timeout(Duration::from_secs(1), service.resume_swaps())
            .await
            .unwrap();

        assert_eq!(*leftover_swaps, None);
    }

    #[async_test_all]
    async fn resume_swaps_ignores_a_later_reservation() {
        let (service, _) = service_with_reservation(ReservationPurpose::Payment).await;
        service.resume_swaps().await;

        let leaf = leaf_with_refund_sequence("later", 2_000);
        service
            .state
            .add_leaves(std::slice::from_ref(&leaf))
            .await
            .unwrap();
        service
            .reserve_leaves_by_ids(&[leaf.id], ReservationPurpose::Swap)
            .await
            .unwrap();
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

    /// A service over a store holding `old` (300) reserved for a swap next to an
    /// available `other` (50), and the reservation's id.
    async fn service_with_reserved_swap() -> (SynchronousTreeService, LeavesReservationId) {
        let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
        let old = create_test_tree_node("old", 300);
        service
            .state
            .add_leaves(&[old.clone(), create_test_tree_node("other", 50)])
            .await
            .unwrap();
        let reservation = service
            .reserve_leaves_by_ids(&[old.id], ReservationPurpose::Swap)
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
        let (service, id) = service_with_reserved_swap().await;

        let stored = service
            .store_leftover_swap_output(&id, &swap_output())
            .await
            .unwrap();

        assert!(stored);
        assert!(
            service
                .state
                .swap_reservation_ids()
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
        let (service, id) = service_with_reserved_swap().await;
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
        let (service, id) = service_with_reserved_swap().await;

        let stored = service.store_leftover_swap_output(&id, &[]).await.unwrap();

        assert!(!stored);
        assert_eq!(
            service.state.swap_reservation_ids().await.unwrap(),
            vec![id]
        );
        let leaves = service.list_leaves().await.unwrap();
        assert_eq!(sorted_ids(&leaves.reserved_for_swap), ["old"]);
        assert_eq!(sorted_ids(&leaves.available), ["other"]);
    }
}
