use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};

use super::{Transfer, TransferId, TransferReceiver, TransferStatus, TransferType};

fn key(seed: u8) -> PublicKey {
    SecretKey::from_slice(&[seed; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

fn receiver(id: &str, seed: u8, amount_sats: u64) -> TransferReceiver {
    TransferReceiver {
        id: id.to_string(),
        identity_public_key: key(seed),
        amount_sats,
        completed: false,
    }
}

fn transfer(receivers: Vec<TransferReceiver>) -> Transfer {
    Transfer {
        id: TransferId::generate(),
        sender_identity_public_key: key(9),
        receiver_identity_public_key: key(1),
        status: TransferStatus::SenderKeyTweaked,
        total_value: 2_000,
        expiry_time: None,
        leaves: Vec::new(),
        created_time: None,
        updated_time: None,
        transfer_type: TransferType::PreimageSwap,
        spark_invoice: None,
        receivers,
    }
}

fn leaf(id: &str, receiver_id: Option<&str>) -> super::TransferLeaf {
    super::TransferLeaf {
        leaf: crate::tree::tests::create_test_tree_node(id, 1_000),
        secret_cipher: Vec::new(),
        signature: None,
        intermediate_refund_tx: bitcoin::Transaction {
            version: bitcoin::transaction::Version::TWO,
            lock_time: bitcoin::absolute::LockTime::ZERO,
            input: Vec::new(),
            output: Vec::new(),
        },
        intermediate_direct_refund_tx: None,
        intermediate_direct_from_cpfp_refund_tx: None,
        transfer_receiver_id: receiver_id.map(str::to_string),
    }
}

#[test]
fn a_receiver_claims_only_its_own_leaves() {
    let mut shared = transfer(vec![receiver("a", 1, 1_000), receiver("b", 2, 1_000)]);
    shared.leaves = vec![leaf("leaf-a", Some("a")), leaf("leaf-b", Some("b"))];

    let scoped = shared.scoped_to(&key(2));

    let ids: Vec<String> = scoped
        .leaves
        .iter()
        .map(|l| l.leaf.id.to_string())
        .collect();
    assert_eq!(ids, vec!["leaf-b".to_string()]);
}

#[test]
fn leaves_naming_no_receiver_are_all_claimed() {
    let mut single = transfer(vec![receiver("a", 1, 2_000)]);
    single.leaves = vec![leaf("leaf-1", None), leaf("leaf-2", None)];

    assert_eq!(single.scoped_to(&key(1)).leaves.len(), 2);
}

#[test]
fn a_receiver_has_claimed_once_its_own_part_is_complete() {
    let mut shared = transfer(vec![receiver("a", 1, 1_000), receiver("b", 2, 1_000)]);
    assert!(!shared.claimed_by(&key(2)));
    shared.receivers[1].completed = true;
    assert!(shared.claimed_by(&key(2)));
    assert!(!shared.claimed_by(&key(1)));
    shared.status = TransferStatus::Completed;
    assert!(shared.claimed_by(&key(1)));
}
