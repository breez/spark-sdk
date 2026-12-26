//! The rule for a swap left by an earlier open of a store. The web, `SQLite` and
//! Node `SQLite` stores run these, as one wallet process owns each. Postgres and
//! `MySQL` share a database among SDK instances and keep the reservation timeout,
//! and the in-memory store has nothing to reopen.

use std::time::Duration;

use super::{create_test_tree_node, reserve_leaves};
use crate::tree::{ReservationPurpose, TargetAmounts, TreeNode, TreeStore};
use crate::utils::store_clock::StoreInstant;

/// A refresh start later than every leaf stored so far.
async fn refresh_start(store: &dyn TreeStore) -> StoreInstant {
    platform_utils::tokio::time::sleep(Duration::from_millis(10)).await;
    store.now().await.unwrap()
}

fn ids(leaves: &[TreeNode]) -> Vec<String> {
    let mut ids: Vec<String> = leaves.iter().map(|leaf| leaf.id.to_string()).collect();
    ids.sort();
    ids
}

pub async fn test_leftover_swap_is_released_by_the_first_refresh<S: TreeStore>(
    first: &dyn TreeStore,
    reopen: impl AsyncFnOnce() -> S,
) {
    first
        .add_leaves(&[
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ])
        .await
        .unwrap();
    reserve_leaves(
        first,
        Some(&TargetAmounts::new_amount_and_fee(300, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let second = reopen().await;
    let before = second.get_leaves().await.unwrap();
    assert_eq!(before.reserved_for_swap.len(), 2);
    assert!(before.available.is_empty());

    let started = refresh_start(&second).await;
    second
        .set_leaves(
            &[
                create_test_tree_node("node2", 200),
                create_test_tree_node("node3", 300),
            ],
            &[],
            started,
        )
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert!(after.reserved_for_swap.is_empty());
    assert_eq!(ids(&after.available), ["node2", "node3"]);
    assert_eq!(second.get_available_balance().await.unwrap(), 500);
}

pub async fn test_leftover_swap_waits_for_a_refresh_that_runs<S: TreeStore>(
    first: &dyn TreeStore,
    reopen: impl AsyncFnOnce() -> S,
) {
    first
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    reserve_leaves(
        first,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let second = reopen().await;
    second
        .add_leaves(&[create_test_tree_node("node2", 200)])
        .await
        .unwrap();
    let own = second
        .try_reserve_leaves_by_ids(
            &[create_test_tree_node("node2", 200).id],
            ReservationPurpose::Swap,
        )
        .await
        .unwrap();

    let started = refresh_start(&second).await;
    second
        .set_leaves(&[create_test_tree_node("node3", 300)], &[], started)
        .await
        .unwrap();
    let skipped = second.get_leaves().await.unwrap();
    assert_eq!(ids(&skipped.reserved_for_swap), ["node1", "node2"]);
    assert!(skipped.available.is_empty());

    second
        .cancel_reservation(&own.id, &own.leaves)
        .await
        .unwrap();
    let started = refresh_start(&second).await;
    second
        .set_leaves(
            &[
                create_test_tree_node("node2", 200),
                create_test_tree_node("node3", 300),
            ],
            &[],
            started,
        )
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert!(after.reserved_for_swap.is_empty());
    assert_eq!(ids(&after.available), ["node2", "node3"]);
}

pub async fn test_leftover_swap_leaf_added_again_is_spendable<S: TreeStore>(
    first: &dyn TreeStore,
    reopen: impl AsyncFnOnce() -> S,
) {
    first
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    reserve_leaves(
        first,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let second = reopen().await;
    let started = refresh_start(&second).await;
    second
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    second.set_leaves(&[], &[], started).await.unwrap();
    let after = second.get_leaves().await.unwrap();
    assert!(after.reserved_for_swap.is_empty());
    assert_eq!(second.get_available_balance().await.unwrap(), 100);
    assert_eq!(ids(&after.available), ["node1"]);
}

pub async fn test_leftover_payment_reservation_stays_reserved<S: TreeStore>(
    first: &dyn TreeStore,
    reopen: impl AsyncFnOnce() -> S,
) {
    first
        .add_leaves(&[
            create_test_tree_node("node1", 100),
            create_test_tree_node("node2", 200),
        ])
        .await
        .unwrap();
    first
        .try_reserve_leaves_by_ids(
            &[create_test_tree_node("node1", 100).id],
            ReservationPurpose::Payment,
        )
        .await
        .unwrap();

    let second = reopen().await;
    let started = refresh_start(&second).await;
    second
        .set_leaves(
            &[
                create_test_tree_node("node1", 100),
                create_test_tree_node("node2", 200),
            ],
            &[],
            started,
        )
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert_eq!(ids(&after.reserved_for_payment), ["node1"]);
    assert_eq!(ids(&after.available), ["node2"]);
}

pub async fn test_swap_started_after_open_is_not_a_leftover(
    first: &dyn TreeStore,
    second: &dyn TreeStore,
) {
    first
        .add_leaves(&[create_test_tree_node("node1", 100)])
        .await
        .unwrap();
    reserve_leaves(
        first,
        Some(&TargetAmounts::new_amount_and_fee(100, None)),
        false,
        ReservationPurpose::Swap,
    )
    .await
    .unwrap();

    let started = refresh_start(second).await;
    second
        .set_leaves(&[create_test_tree_node("node3", 300)], &[], started)
        .await
        .unwrap();
    let after = second.get_leaves().await.unwrap();
    assert_eq!(ids(&after.reserved_for_swap), ["node1"]);
    assert!(after.available.is_empty());
}
