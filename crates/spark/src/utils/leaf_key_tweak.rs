use crate::{services::LeafKeyTweak, signer::LeafSigningKey, tree::TreeNode};

/// Pairs each leaf with the key derived from its own node id, the key a claim
/// leaves it under.
pub fn with_node_id_keys(leaves: Vec<TreeNode>) -> Vec<LeafKeyTweak> {
    leaves
        .into_iter()
        .map(|leaf| LeafKeyTweak {
            signing_key: LeafSigningKey {
                derived_from: leaf.id.clone(),
            },
            node: leaf,
        })
        .collect()
}

#[cfg(test)]
mod tests;
