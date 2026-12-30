use super::*;
use crate::tree::tests::create_test_tree_node;

#[test]
fn a_leaf_part_way_through_an_exit_counts_as_verified() {
    // It reached the store, so it passed the ownership check. Leaving it out
    // re-verifies it on every refresh for as long as the exit runs.
    let exiting = create_test_tree_node("exiting", 1_000);
    let leaves = Leaves {
        available: vec![],
        not_available: vec![exiting.clone()],
        available_missing_from_operators: vec![],
        reserved_for_payment: vec![],
        reserved_for_swap: vec![],
    };
    let keys = verified_leaf_keys_from_leaves(&leaves);
    assert_eq!(
        keys.get(&exiting.id).map(|k| k.verifying_public_key),
        Some(exiting.verifying_public_key)
    );
}
