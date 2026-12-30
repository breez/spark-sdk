use bitcoin::Sequence;

use super::TreeNodeStatus;
use crate::tree::tests::create_test_tree_node;

fn leaf_with_refund_timelock(status: TreeNodeStatus, timelock: u32) -> super::TreeNode {
    let mut leaf = create_test_tree_node("leaf", 1_000);
    let mut refund_tx = leaf.node_tx.clone();
    refund_tx.input[0].sequence = Sequence::from_consensus(timelock | (1 << 30));
    leaf.refund_tx = Some(refund_tx);
    leaf.status = status;
    leaf
}

#[test]
fn returned_is_parsed_rather_than_unknown() {
    assert_eq!(TreeNodeStatus::from("RETURNED"), TreeNodeStatus::Returned);
}

/// Above the operators' threshold a returned leaf takes the refund decrement;
/// at or below it, the arms that reset the refund.
#[test]
fn only_a_returned_leaf_above_the_threshold_renews_by_decrement() {
    let returned = |timelock| leaf_with_refund_timelock(TreeNodeStatus::Returned, timelock);
    assert!(returned(2_000).renews_by_refund_decrement());
    assert!(returned(301).renews_by_refund_decrement());
    assert!(!returned(300).renews_by_refund_decrement());
    assert!(!returned(150).renews_by_refund_decrement());
    assert!(
        !leaf_with_refund_timelock(TreeNodeStatus::Available, 2_000).renews_by_refund_decrement()
    );
}

#[test]
fn a_returned_leaf_needs_renewal_whatever_its_timelock() {
    for timelock in [2_000, 300, 100] {
        assert!(
            leaf_with_refund_timelock(TreeNodeStatus::Returned, timelock)
                .needs_renewal()
                .unwrap()
        );
    }
    assert!(
        !leaf_with_refund_timelock(TreeNodeStatus::Available, 300)
            .needs_renewal()
            .unwrap()
    );
}
