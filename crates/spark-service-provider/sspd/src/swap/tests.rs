use bitcoin::secp256k1::{Secp256k1, SecretKey};

use super::*;

#[test]
fn a_swap_is_not_answered_to_another_caller() {
    let key = |byte: u8| {
        SecretKey::from_slice(&[byte; 32])
            .unwrap()
            .public_key(&Secp256k1::new())
    };
    let swap_of = |id: &str, user: PublicKey| SwapRecord {
        id: id.to_string(),
        user_identity_public_key: user.serialize().to_vec(),
        user_transfer_id: TransferId::generate(),
        counter_transfer_id: TransferId::generate(),
        total_amount_sats: 3000,
        target_amount_sats: 3000,
        fee_sats: 0,
    };
    let records = vec![swap_of("mine", key(1)), swap_of("theirs", key(2))];

    let kept: Vec<String> = swaps_of(records, &key(1))
        .into_iter()
        .map(|record| record.id)
        .collect();

    assert_eq!(kept, ["mine"]);
}
