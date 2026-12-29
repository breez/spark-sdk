use macros::test_all;

use super::*;
use crate::tree::TreeNodeStatus;
use crate::tree::tests::create_test_node_with_parent;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[test_all]
fn test_chain_reaches_root() {
    let node = |id, parent| create_test_node_with_parent(id, parent, TreeNodeStatus::Available);

    let leaf = node("leaf", Some("mid"));
    let mid = node("mid", Some("root"));
    let root = node("root", None);

    assert!(chain_reaches_root(&leaf, &[mid.clone(), root.clone()]));
    // What a zero-timelock renewal rebuilds when it resolved no ancestors:
    // the new parent alone, stopping short of a root.
    assert!(!chain_reaches_root(&leaf, std::slice::from_ref(&mid)));
    // The root is there but the link to it is not.
    assert!(!chain_reaches_root(&leaf, &[root]));
    assert!(!chain_reaches_root(&leaf, &[]));
    // A leaf that is itself a root needs none.
    assert!(chain_reaches_root(&node("solo", None), &[]));
    // A cycle terminates rather than spinning.
    assert!(!chain_reaches_root(
        &leaf,
        &[mid, node("root", Some("mid"))]
    ));
}
