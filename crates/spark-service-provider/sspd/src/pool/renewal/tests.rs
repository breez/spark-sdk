use super::*;

#[test]
fn a_leaf_that_was_renewed_starts_over() {
    let leaf: TreeNodeId = "leaf".parse().unwrap();
    let mut attempts = Attempts::default();
    attempts.failed(&leaf);
    attempts.failed(&leaf);
    assert_eq!(attempts.0.get(&leaf), Some(&2));

    attempts.renewed(&leaf);

    assert_eq!(attempts.0.get(&leaf), None);
}
