use crate::tree::tests::create_test_tree_node;

#[test]
fn a_leaf_whose_txs_all_have_inputs_and_outputs_is_well_formed() {
    let mut leaf = create_test_tree_node("leaf", 1_000);
    leaf.refund_tx = Some(leaf.node_tx.clone());
    assert_eq!(leaf.malformed_tx(), None);
}

#[test]
fn names_the_tx_missing_inputs_or_outputs() {
    let mut leaf = create_test_tree_node("leaf", 1_000);
    leaf.node_tx.output.clear();
    assert_eq!(
        leaf.malformed_tx().as_deref(),
        Some("node tx has no outputs")
    );

    let mut leaf = create_test_tree_node("leaf", 1_000);
    let mut direct_refund_tx = leaf.node_tx.clone();
    direct_refund_tx.input.clear();
    leaf.direct_refund_tx = Some(direct_refund_tx);
    assert_eq!(
        leaf.malformed_tx().as_deref(),
        Some("direct refund tx has no inputs")
    );
}
