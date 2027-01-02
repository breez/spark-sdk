//! Completes the swaps an earlier run left reserved.

use std::collections::HashMap;

use tracing::{info, warn};

use super::{SynchronousTreeService, well_formed};
use crate::{
    services::{Swap, TransferId, TransferStatus},
    tree::{
        LeavesReservationId, ReservationPurpose, ResumedSwaps, TreeNode, TreeService,
        TreeServiceError,
    },
};

/// What to do about a reservation found by the first call.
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
    /// Completes the swaps behind the reservations found by the first call, once the
    /// service provider took their leaves. A failure is logged and retried at the
    /// next call, for as long as the reservation is stored. A later reservation
    /// belongs to a live swap or payment and is never looked at.
    pub(super) async fn resume_leftover_swaps(&self) -> ResumedSwaps {
        let done = ResumedSwaps::default();
        let look_again = ResumedSwaps {
            unresolved: true,
            ..done
        };
        let Some(swap) = &self.swap_service else {
            return done;
        };
        // Held for the whole pass, so an overlapping call returns.
        let Ok(mut leftover_swaps) = self.leftover_swaps.try_lock() else {
            return look_again;
        };
        if leftover_swaps.as_ref().is_some_and(Vec::is_empty) {
            return done;
        }
        let reservation_ids = match self.stored_reservation_ids().await {
            Ok(ids) => ids,
            Err(e) => {
                warn!("Could not read the reservations: {e:?}");
                return look_again;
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
            return done;
        }

        let transfer_ids: Vec<TransferId> = swaps.iter().map(|(_, id)| id.clone()).collect();
        let statuses = match swap.swap_transfer_statuses(&transfer_ids).await {
            Ok(statuses) => statuses,
            Err(e) => {
                warn!("Could not look up the transfers of the leftover swaps: {e:?}");
                return look_again;
            }
        };

        let (unresolved, output_stored) = self.settle_leftover_swaps(swap, swaps, &statuses).await;
        *swaps = unresolved;
        ResumedSwaps {
            output_stored,
            unresolved: !swaps.is_empty(),
        }
    }

    /// Ids of the stored reservations of both purposes: a payment whose leaves do not
    /// match its amount swaps them too.
    async fn stored_reservation_ids(&self) -> Result<Vec<LeavesReservationId>, TreeServiceError> {
        let mut ids = self.state.reservation_ids(ReservationPurpose::Swap).await?;
        ids.extend(
            self.state
                .reservation_ids(ReservationPurpose::Payment)
                .await?,
        );
        Ok(ids)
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

    /// Stores the leaves claimed for a leftover swap. Those of a swap reservation take
    /// the place of the reserved ones. Those of a payment go to the pool, and its
    /// reservation stays. Without leaves, or once the reservation is gone, nothing is
    /// stored. Returns whether leaves were written.
    async fn store_leftover_swap_output(
        &self,
        reservation_id: &LeavesReservationId,
        leaves: &[TreeNode],
    ) -> Result<bool, TreeServiceError> {
        if leaves.is_empty() {
            info!("Leftover swap {reservation_id} has no leaves to store, keeping its reservation");
            return Ok(false);
        }
        let swaps = self.state.reservation_ids(ReservationPurpose::Swap).await?;
        if swaps.contains(reservation_id) {
            self.finalize_reservation(reservation_id.clone(), Some(leaves))
                .await?;
            info!(
                "Completed leftover swap {reservation_id} with {} leaves",
                leaves.len()
            );
            return Ok(true);
        }
        let payments = self
            .state
            .reservation_ids(ReservationPurpose::Payment)
            .await?;
        if payments.contains(reservation_id) {
            let added = self.add_payment_swap_output(leaves).await?;
            info!("Completed leftover payment swap {reservation_id} with {added} leaves");
            return Ok(added > 0);
        }
        info!("Leftover swap {reservation_id} is no longer reserved, storing nothing");
        Ok(false)
    }

    /// Adds the output of a payment's swap to the pool and returns how many leaves
    /// were written. A running payment can hold some of them: the store keeps those in
    /// its reservation.
    async fn add_payment_swap_output(
        &self,
        leaves: &[TreeNode],
    ) -> Result<usize, TreeServiceError> {
        let leaves: Vec<TreeNode> = leaves
            .iter()
            .filter(|leaf| well_formed(leaf, "a leftover payment swap"))
            .cloned()
            .collect();
        // Not `insert_leaves`, which renews the timelocks that are due: a running
        // payment can be renewing or sending the same leaf.
        self.state.add_leaves(&leaves).await?;
        self.notify_leaves_added(&leaves);
        Ok(leaves.len())
    }
}

#[cfg(test)]
mod tests;
