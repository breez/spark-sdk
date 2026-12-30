use super::*;

#[test]
fn test_build_tree_single_leaf() {
    let bp = build_tree_blueprint(vec![1024], 2).unwrap();
    assert!(bp.is_leaf());
    assert_eq!(bp.value(), 1024);
    assert_eq!(bp.leaf_count(), 1);
}

#[test]
fn test_build_tree_two_leaves() {
    let bp = build_tree_blueprint(vec![512, 256], 2).unwrap();
    assert!(!bp.is_leaf());
    assert_eq!(bp.value(), 768);
    assert_eq!(bp.leaf_count(), 2);
    assert_eq!(bp.children().len(), 2);
}

#[test]
fn test_build_tree_multiple_leaves_binary() {
    let bp = build_tree_blueprint(vec![8, 4, 1], 2).unwrap();
    assert_eq!(bp.value(), 13);
    assert_eq!(bp.leaf_count(), 3);

    let mut leaf_vals = bp.leaf_values();
    leaf_vals.sort_unstable();
    assert_eq!(leaf_vals, vec![1, 4, 8]);
}

#[test]
fn test_build_tree_duplicate_denominations() {
    let bp = build_tree_blueprint(vec![64, 64, 32, 32, 16, 16], 2).unwrap();
    assert_eq!(bp.value(), 224);
    assert_eq!(bp.leaf_count(), 6);
}

#[test]
fn test_build_tree_branch_factor_4() {
    let bp = build_tree_blueprint(vec![8, 4, 2, 1], 4).unwrap();
    assert_eq!(bp.value(), 15);
    assert_eq!(bp.leaf_count(), 4);
    assert_eq!(bp.children().len(), 4);
    for child in bp.children() {
        assert!(child.is_leaf());
    }
}

#[test]
fn test_build_tree_branch_factor_wider_than_leaves() {
    let bp = build_tree_blueprint(vec![8, 4, 2], 8).unwrap();
    assert_eq!(bp.leaf_count(), 3);
    assert_eq!(bp.children().len(), 3);
}

#[test]
fn test_build_tree_branch_factor_deeper() {
    let bp = build_tree_blueprint(vec![1, 1, 1, 1, 1, 1, 1, 1], 4).unwrap();
    assert_eq!(bp.leaf_count(), 8);
    assert_eq!(bp.children().len(), 4);
    for child in bp.children() {
        assert_eq!(child.leaf_count(), 2);
        assert_eq!(child.children().len(), 2);
    }
}

#[test]
fn test_build_tree_empty_fails() {
    assert!(build_tree_blueprint(vec![], 2).is_err());
}

#[test]
fn test_build_tree_branch_factor_1_fails() {
    assert!(build_tree_blueprint(vec![1], 1).is_err());
}

#[test]
fn test_build_tree_non_power_of_two_fails() {
    assert!(build_tree_blueprint(vec![3], 2).is_err());
    assert!(build_tree_blueprint(vec![6], 2).is_err());
    assert!(build_tree_blueprint(vec![0], 2).is_err());
}

fn bp12(n: usize) -> TreeBlueprint {
    build_tree_blueprint(vec![1; n], 12).unwrap()
}

#[test]
fn test_bf12_11_leaves_depth_1() {
    let bp = bp12(11);
    assert_eq!(bp.leaf_count(), 11);
    assert_eq!(bp.depth(), 1);
    assert_eq!(bp.children().len(), 11);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_12_leaves_depth_1() {
    let bp = bp12(12);
    assert_eq!(bp.leaf_count(), 12);
    assert_eq!(bp.depth(), 1);
    assert_eq!(bp.children().len(), 12);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_13_leaves_depth_2() {
    let bp = bp12(13);
    assert_eq!(bp.leaf_count(), 13);
    assert_eq!(bp.depth(), 2);
    assert!(bp.children().len() <= 12);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_143_leaves_depth_2() {
    let bp = bp12(143);
    assert_eq!(bp.leaf_count(), 143);
    assert_eq!(bp.depth(), 2);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_144_leaves_depth_2() {
    let bp = bp12(144);
    assert_eq!(bp.leaf_count(), 144);
    assert_eq!(bp.depth(), 2);
    assert_eq!(bp.children().len(), 12);
    for child in bp.children() {
        assert_eq!(child.children().len(), 12);
        for grandchild in child.children() {
            assert!(grandchild.is_leaf());
        }
    }
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_145_leaves_depth_3() {
    let bp = bp12(145);
    assert_eq!(bp.leaf_count(), 145);
    assert_eq!(bp.depth(), 3);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_1727_leaves_depth_3() {
    let bp = bp12(1727);
    assert_eq!(bp.leaf_count(), 1727);
    assert_eq!(bp.depth(), 3);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_1728_leaves_depth_3() {
    let bp = bp12(1728);
    assert_eq!(bp.leaf_count(), 1728);
    assert_eq!(bp.depth(), 3);
    assert_eq!(bp.children().len(), 12);
    for child in bp.children() {
        assert_eq!(child.children().len(), 12);
        for grandchild in child.children() {
            assert_eq!(grandchild.children().len(), 12);
            for leaf in grandchild.children() {
                assert!(leaf.is_leaf());
            }
        }
    }
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_bf12_1729_leaves_depth_4() {
    let bp = bp12(1729);
    assert_eq!(bp.leaf_count(), 1729);
    assert_eq!(bp.depth(), 4);
    assert!(bp.max_children() <= 12);
}

#[test]
fn test_branch_tx_output_count() {
    let outpoint = OutPoint::default();
    let children = vec![
        (Amount::from_sat(100), ScriptBuf::default()),
        (Amount::from_sat(200), ScriptBuf::default()),
    ];

    let tx = create_branch_spark_tx(outpoint, Sequence::ZERO, &children, false);
    assert_eq!(tx.output.len(), 2);

    let tx_with_anchor = create_branch_spark_tx(outpoint, Sequence::ZERO, &children, true);
    assert_eq!(tx_with_anchor.output.len(), 3);
    assert_eq!(tx_with_anchor.output[2].value.to_sat(), 0);
}
