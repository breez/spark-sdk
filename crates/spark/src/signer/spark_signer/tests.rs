use macros::test_all;

use super::{FrostDerivation, LeafSigningKey};
use crate::tree::TreeNodeId;

#[test_all]
fn a_leaf_signing_key_signs_as_the_leaf_key_of_the_id_it_derives_from() {
    let derived_from = TreeNodeId::generate();
    let key = LeafSigningKey {
        derived_from: derived_from.clone(),
    };

    assert_eq!(
        FrostDerivation::from(&key),
        FrostDerivation::SigningLeaf {
            leaf_id: derived_from
        }
    );
}
