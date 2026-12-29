use bitcoin::secp256k1::{Secp256k1, SecretKey};

use super::held_under_after_tweak;

#[test]
fn a_tweaked_leaf_is_held_under_the_new_key() {
    let secp = Secp256k1::new();
    let old = SecretKey::from_slice(&[1; 32]).unwrap();
    let operators = SecretKey::from_slice(&[2; 32]).unwrap();
    let new = SecretKey::from_slice(&[3; 32]).unwrap();
    let verifying = old
        .public_key(&secp)
        .combine(&operators.public_key(&secp))
        .unwrap();
    let tweak = old
        .public_key(&secp)
        .combine(&new.public_key(&secp).negate(&secp))
        .unwrap();

    assert_eq!(
        held_under_after_tweak(&verifying, &operators.public_key(&secp), &tweak),
        Some(new.public_key(&secp))
    );
}
