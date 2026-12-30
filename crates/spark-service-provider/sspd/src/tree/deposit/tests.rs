use super::{fits_in_one_call, frontier_at_depth, nodes_needed, split_depth, truncate_at_depth};
use crate::tree::builder::{TreeBlueprint, build_tree_blueprint};

const MAX_NODES: usize = 1000;

fn uniform(leaves: usize) -> TreeBlueprint {
    build_tree_blueprint(vec![1; leaves], 2).expect("blueprint")
}

#[test]
fn a_tree_within_the_limit_needs_no_split() {
    assert!(fits_in_one_call(&uniform(256), MAX_NODES));
}

#[test]
fn the_limit_counts_branches_as_well_as_leaves() {
    let blueprint = uniform(512);
    assert_eq!(nodes_needed(&blueprint), 1023);
    assert!(!fits_in_one_call(&blueprint, MAX_NODES));
}

#[test]
fn the_cut_is_the_shallowest_whose_subtrees_fit() {
    let blueprint = uniform(1024);
    let depth = split_depth(&blueprint, MAX_NODES);
    assert_eq!(depth, 2);

    assert!(fits_in_one_call(
        &truncate_at_depth(&blueprint, depth),
        MAX_NODES
    ));
    let frontier = frontier_at_depth(&blueprint, depth);
    assert_eq!(frontier.len(), 4);
    assert!(
        frontier
            .iter()
            .all(|subtree| fits_in_one_call(subtree, MAX_NODES))
    );
}

#[test]
fn a_higher_limit_splits_the_same_tree_into_fewer_calls() {
    assert!(fits_in_one_call(&uniform(1024), 4000));
}

#[test]
fn the_top_layer_ends_in_splits() {
    let blueprint = uniform(1024);
    let top = truncate_at_depth(&blueprint, 2);
    let frontier: Vec<&TreeBlueprint> = frontier_at_depth(&top, 2);
    assert_eq!(frontier.len(), 4);
    assert!(
        frontier
            .iter()
            .all(|node| matches!(node, TreeBlueprint::Split { value: 256 }))
    );
    assert_eq!(top.leaf_count(), 0);
    assert_eq!(nodes_needed(&top), 7);
}

#[test]
fn a_cut_preserves_every_leaf() {
    let blueprint = uniform(1024);
    let frontier = frontier_at_depth(&blueprint, split_depth(&blueprint, MAX_NODES));
    let leaves: usize = frontier.iter().map(|subtree| subtree.leaf_count()).sum();
    assert_eq!(leaves, 1024);
    let value: u64 = frontier.iter().map(|subtree| subtree.value()).sum();
    assert_eq!(value, blueprint.value());
}
