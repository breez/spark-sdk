use bitcoin::consensus::{deserialize, serialize};
use bitcoin::hashes::Hash;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::{
    Amount, OutPoint, ScriptBuf, Transaction, TxIn, TxOut, Txid, absolute::LockTime,
    transaction::Version,
};
use frost_secp256k1_tr::Identifier;
use macros::test_all;
use std::collections::BTreeMap;

use super::{ServiceError, build_refund_signing_job, convert_page, leaf_output_value};
use crate::Network;
use crate::operator::rpc as operator_rpc;
use crate::signer::{FrostDerivation, LeafSigningKey};
use crate::token::TokenOutputWithPrevOut;
use crate::token::bech32m_decode_token_id;
use crate::tree::{TreeNode, TreeNodeId};

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const TEST_PUBKEY_BYTES: [u8; 33] = [
    3, 141, 37, 201, 160, 148, 226, 93, 184, 201, 131, 47, 222, 91, 55, 171, 38, 95, 13, 248, 175,
    190, 44, 132, 189, 75, 131, 204, 215, 82, 93, 167, 177,
];

const TEST_LEAF_VALUE: u64 = 1000;

fn test_verifying_script() -> ScriptBuf {
    let pubkey = PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap();
    ScriptBuf::new_p2tr(&Secp256k1::new(), pubkey.x_only_public_key().0, None)
}

fn anchor_output() -> TxOut {
    TxOut {
        value: Amount::from_sat(0),
        script_pubkey: ScriptBuf::from(vec![0x51, 0x02, 0x4e, 0x73]),
    }
}

/// A node transaction spending the parent's output `vout`, in the shape the
/// operators build: one output plus a trailing ephemeral anchor.
fn node_tx_with(vout: u32, outputs: Vec<TxOut>) -> Vec<u8> {
    serialize(&Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint {
                txid: Txid::all_zeros(),
                vout,
            },
            ..Default::default()
        }],
        output: outputs,
    })
}

fn leaf_node_tx(value: u64, vout: u32) -> Vec<u8> {
    node_tx_with(
        vout,
        vec![
            TxOut {
                value: Amount::from_sat(value),
                script_pubkey: test_verifying_script(),
            },
            anchor_output(),
        ],
    )
}

fn create_proto_tree_node_full(
    owner_identity_public_key: Vec<u8>,
    owner_signing_public_key: Vec<u8>,
) -> operator_rpc::spark::TreeNode {
    let identifier = Identifier::try_from(1u16).unwrap();
    let identifier_hex = hex::encode(identifier.serialize());

    operator_rpc::spark::TreeNode {
        id: "01020304-0506-0708-090a-0b0c0d0e0f10".to_string(),
        tree_id: "test_tree".to_string(),
        value: TEST_LEAF_VALUE,
        parent_node_id: None,
        node_tx: leaf_node_tx(TEST_LEAF_VALUE, 0),
        refund_tx: node_tx_with(0, vec![anchor_output()]),
        direct_tx: vec![],
        direct_refund_tx: vec![],
        direct_from_cpfp_refund_tx: vec![],
        vout: 0,
        verifying_public_key: TEST_PUBKEY_BYTES.to_vec(),
        owner_identity_public_key,
        owner_signing_public_key,
        signing_keyshare: Some(operator_rpc::spark::SigningKeyshare {
            owner_identifiers: vec![identifier_hex],
            threshold: 1,
            public_key: TEST_PUBKEY_BYTES.to_vec(),
            public_shares: std::collections::HashMap::new(),
            updated_time: None,
        }),
        status: "AVAILABLE".to_string(),
        treenode_status: 0,
        network: 0,
        created_time: None,
        updated_time: None,
    }
}

fn create_proto_tree_node(owner_identity_public_key: Vec<u8>) -> operator_rpc::spark::TreeNode {
    create_proto_tree_node_full(owner_identity_public_key, TEST_PUBKEY_BYTES.to_vec())
}

/// A refund is signed with the key the leaf is held under, which need not
/// derive from the node id the operators know the leaf by.
#[test_all]
fn test_refund_signing_job_uses_the_key_the_leaf_is_held_under() {
    let node = TreeNode::try_from(create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec())).unwrap();
    let held_under = TreeNodeId::generate();
    let verifying_key = PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap();

    let job = build_refund_signing_job(
        &node.id,
        &LeafSigningKey {
            derived_from: held_under.clone(),
        },
        &verifying_key,
        &verifying_key,
        Transaction {
            version: Version::non_standard(3),
            lock_time: LockTime::ZERO,
            input: vec![],
            output: vec![],
        },
        [0u8; 32],
        BTreeMap::new(),
        None,
        Network::Regtest,
    );

    assert_eq!(
        job.job.derivation,
        FrostDerivation::SigningLeaf {
            leaf_id: held_under
        }
    );
    assert_eq!(
        job.pending.node_id, node.id,
        "the operator-facing node id must not move with the key"
    );
}

#[test_all]
fn test_tree_node_try_from_keeps_the_reported_value_and_vout() {
    let mut proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
    // A deflated value is what would let a cooperative exit underpay, and a
    // stale vout is what an operator reports after renewing a timelock.
    // Both survive here: the paths that act on them read the transaction.
    proto_node.value = TEST_LEAF_VALUE - 400;
    proto_node.vout = 1;
    let tree_node = TreeNode::try_from(proto_node).unwrap();
    assert_eq!(tree_node.value, TEST_LEAF_VALUE - 400);
    assert_eq!(tree_node.vout, 1);
}

#[test_all]
fn test_tree_node_try_from_keeps_a_value_its_transaction_does_not_back() {
    let mut proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
    proto_node.node_tx = node_tx_with(
        0,
        vec![
            TxOut {
                value: Amount::from_sat(TEST_LEAF_VALUE),
                script_pubkey: ScriptBuf::from(vec![0x51]),
            },
            anchor_output(),
        ],
    );
    let tree_node = TreeNode::try_from(proto_node).unwrap();
    assert_eq!(tree_node.value, TEST_LEAF_VALUE);
}

#[test_all]
fn test_leaf_output_value_reads_the_amount_a_leaf_shape_carries() {
    let key = PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap();
    let tx = |outputs| -> Transaction { deserialize(&node_tx_with(0, outputs)).unwrap() };
    let paying_the_leaf = TxOut {
        value: Amount::from_sat(TEST_LEAF_VALUE),
        script_pubkey: test_verifying_script(),
    };

    // One output, or one plus a trailing anchor, is the shape the operators
    // build a leaf in.
    assert_eq!(
        leaf_output_value(&tx(vec![paying_the_leaf.clone()]), &key),
        Some(TEST_LEAF_VALUE)
    );
    assert_eq!(
        leaf_output_value(&tx(vec![paying_the_leaf.clone(), anchor_output()]), &key),
        Some(TEST_LEAF_VALUE)
    );

    // An amount output 0 does not pay to the leaf is not the leaf's.
    assert!(
        leaf_output_value(
            &tx(vec![TxOut {
                script_pubkey: ScriptBuf::from(vec![0x51]),
                ..paying_the_leaf.clone()
            }]),
            &key
        )
        .is_none()
    );

    // A second value-bearing output leaves it undecidable which one carries
    // the leaf's value.
    assert!(
        leaf_output_value(
            &tx(vec![paying_the_leaf.clone(), paying_the_leaf.clone()]),
            &key
        )
        .is_none()
    );

    assert!(leaf_output_value(&tx(Vec::new()), &key).is_none());
}

#[test_all]
fn test_tree_node_try_from_with_valid_owner_identity_public_key() {
    let proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
    let tree_node = TreeNode::try_from(proto_node).unwrap();
    assert_eq!(
        tree_node.owner_identity_public_key,
        Some(PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap())
    );
}

#[test_all]
fn test_tree_node_try_from_sorts_the_keyshare_owners() {
    let node = |owners: [u16; 3]| {
        let mut proto_node = create_proto_tree_node(TEST_PUBKEY_BYTES.to_vec());
        proto_node
            .signing_keyshare
            .as_mut()
            .unwrap()
            .owner_identifiers = owners
            .iter()
            .map(|owner| hex::encode(Identifier::try_from(*owner).unwrap().serialize()))
            .collect();
        TreeNode::try_from(proto_node).unwrap()
    };

    assert_eq!(node([1, 2, 3]), node([3, 1, 2]));
}

#[test_all]
fn test_tree_node_try_from_with_empty_owner_identity_public_key() {
    let proto_node = create_proto_tree_node(vec![]);
    let tree_node = TreeNode::try_from(proto_node).unwrap();
    assert_eq!(tree_node.owner_identity_public_key, None);
}

#[test_all]
fn test_tree_node_try_from_with_invalid_owner_identity_public_key() {
    let proto_node = create_proto_tree_node(vec![0, 1, 2]);
    let result = TreeNode::try_from(proto_node);
    assert!(result.is_err());
}

#[test_all]
fn test_tree_node_try_from_with_empty_owner_signing_public_key() {
    let proto_node = create_proto_tree_node_full(TEST_PUBKEY_BYTES.to_vec(), vec![]);
    let tree_node = TreeNode::try_from(proto_node).unwrap();
    assert_eq!(
        tree_node.owner_identity_public_key,
        Some(PublicKey::from_slice(&TEST_PUBKEY_BYTES).unwrap())
    );
}

#[test_all]
fn test_tree_node_try_from_with_both_keys_empty() {
    let proto_node = create_proto_tree_node_full(vec![], vec![]);
    let tree_node = TreeNode::try_from(proto_node).unwrap();
    assert_eq!(tree_node.owner_identity_public_key, None);
}

#[test_all]
fn test_token_output_with_prev_out_roundtrip() {
    let token_id = "123";
    let owner_public_key = PublicKey::from_slice(&[
        3, 141, 37, 201, 160, 148, 226, 93, 184, 201, 131, 47, 222, 91, 55, 171, 38, 95, 13, 248,
        175, 190, 44, 132, 189, 75, 131, 204, 215, 82, 93, 167, 177,
    ])
    .unwrap();
    let revocation_commitment = vec![1, 2, 3, 4, 5, 6];
    let withdraw_bond_sats = 5;
    let withdraw_relative_block_locktime = 10;
    let token_public_key = PublicKey::from_slice(&[
        2, 127, 55, 243, 159, 164, 203, 75, 127, 192, 114, 94, 161, 176, 56, 167, 40, 38, 14, 107,
        203, 243, 227, 234, 184, 42, 180, 200, 218, 192, 76, 120, 108,
    ])
    .unwrap();
    let token_identifier = "btknrt1sn0g08xew2y6fzcvlca3kpdmy5ftkd7skg2m8dxh5kmwfnm7lpaq487jlc";
    let token_amount = 100_000_000_u128;
    let previous_transaction_hash = vec![1, 2, 3];
    let previous_transaction_vout = 5;

    let output_with_previous_transaction_data =
        operator_rpc::spark_token::OutputWithPreviousTransactionData {
            output: Some(operator_rpc::spark_token::TokenOutput {
                id: Some(token_id.to_string()),
                owner_public_key: owner_public_key.serialize().to_vec(),
                revocation_commitment: Some(revocation_commitment.clone()),
                withdraw_bond_sats: Some(withdraw_bond_sats),
                withdraw_relative_block_locktime: Some(withdraw_relative_block_locktime),
                token_public_key: Some(token_public_key.serialize().to_vec()),
                token_identifier: Some(
                    bech32m_decode_token_id(token_identifier, Some(Network::Regtest)).unwrap(),
                ),
                token_amount: token_amount.to_be_bytes().to_vec(),
                se_withdrawal_signature: None,
                status: None,
            }),
            previous_transaction_hash: previous_transaction_hash.clone(),
            previous_transaction_vout,
        };

    let output_with_prev_out = TokenOutputWithPrevOut::try_from((
        output_with_previous_transaction_data.clone(),
        Network::Regtest,
    ))
    .unwrap();

    assert_eq!(
        output_with_prev_out.output.owner_public_key,
        owner_public_key
    );
    assert_eq!(
        output_with_prev_out.output.revocation_commitment,
        hex::encode(revocation_commitment)
    );
    assert_eq!(
        output_with_prev_out.output.withdraw_bond_sats,
        withdraw_bond_sats
    );
    assert_eq!(
        output_with_prev_out.output.withdraw_relative_block_locktime,
        withdraw_relative_block_locktime
    );
    assert_eq!(
        output_with_prev_out.output.token_public_key,
        Some(token_public_key)
    );
    assert_eq!(
        output_with_prev_out.output.token_identifier,
        token_identifier
    );
    assert_eq!(output_with_prev_out.output.token_amount, token_amount);
    assert_eq!(
        output_with_prev_out.prev_tx_hash,
        hex::encode(previous_transaction_hash)
    );
    assert_eq!(output_with_prev_out.prev_tx_vout, previous_transaction_vout);
}

struct Converted(u32);

impl TryFrom<u32> for Converted {
    type Error = ServiceError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Err(ServiceError::ValidationError("poisoned".to_string())),
            v => Ok(Converted(v)),
        }
    }
}

#[test_all]
fn convert_page_drops_a_poisoned_record() {
    let converted = convert_page::<u32, Converted>(vec![1, 0, 2], "record").unwrap();
    assert_eq!(
        converted.iter().map(|c| c.0).collect::<Vec<_>>(),
        vec![1, 2]
    );
}

#[test_all]
fn convert_page_rejects_a_page_where_nothing_converts() {
    assert!(convert_page::<u32, Converted>(vec![0, 0], "record").is_err());
}

#[test_all]
fn convert_page_keeps_an_empty_page_empty() {
    assert!(
        convert_page::<u32, Converted>(vec![], "record")
            .unwrap()
            .is_empty()
    );
}

fn receiver_key(seed: u8) -> PublicKey {
    SecretKey::from_slice(&[seed; 32])
        .unwrap()
        .public_key(&Secp256k1::new())
}

fn proto_receiver(
    identity_public_key: &[u8],
    amount_sats: u64,
) -> operator_rpc::spark::TransferReceiver {
    operator_rpc::spark::TransferReceiver {
        identity_public_key: identity_public_key.to_vec(),
        amount_sats,
        ..Default::default()
    }
}

#[allow(deprecated)]
fn proto_transfer(
    receivers: Vec<operator_rpc::spark::TransferReceiver>,
) -> operator_rpc::spark::Transfer {
    operator_rpc::spark::Transfer {
        id: super::TransferId::generate().to_string(),
        sender_identity_public_key: TEST_PUBKEY_BYTES.to_vec(),
        receiver_identity_public_key: TEST_PUBKEY_BYTES.to_vec(),
        total_value: 1_000,
        receivers,
        ..Default::default()
    }
}

#[test_all]
fn a_transfer_keeps_the_part_of_each_receiver() {
    let (payee, fee_payee) = (receiver_key(1), receiver_key(2));

    let transfer = super::Transfer::try_from(proto_transfer(vec![
        proto_receiver(&payee.serialize(), 800),
        proto_receiver(&fee_payee.serialize(), 200),
    ]))
    .unwrap();

    let part = |key| transfer.receiver(key).map(|r| r.amount_sats);
    assert_eq!(part(&payee), Some(800));
    assert_eq!(part(&fee_payee), Some(200));
    assert_eq!(part(&receiver_key(3)), None);
    assert_eq!(transfer.total_value, 1_000);
}

#[test_all]
fn a_transfer_keeps_which_receivers_have_claimed() {
    use operator_rpc::spark::TransferReceiverStatus;

    let (payee, fee_payee) = (receiver_key(1), receiver_key(2));
    let mut claimed = proto_receiver(&payee.serialize(), 800);
    claimed.id = "payee".to_string();
    claimed.set_status(TransferReceiverStatus::Completed);
    let mut waiting = proto_receiver(&fee_payee.serialize(), 200);
    waiting.set_status(TransferReceiverStatus::KeyTweaked);

    let transfer = super::Transfer::try_from(proto_transfer(vec![claimed, waiting])).unwrap();

    let payee_part = transfer.receiver(&payee).unwrap();
    assert_eq!(payee_part.id, "payee");
    assert!(payee_part.completed);
    assert!(!transfer.receiver(&fee_payee).unwrap().completed);
}

#[test_all]
fn a_transfer_with_an_unreadable_receiver_key_is_rejected() {
    let result = super::Transfer::try_from(proto_transfer(vec![proto_receiver(&[0; 33], 800)]));

    assert!(
        matches!(result, Err(ServiceError::Generic(_))),
        "{result:?}"
    );
}

#[test_all]
fn decode_proto_enum_maps_unrecognized_values_to_unknown() {
    use super::{PreimageRequestStatus, TransferStatus, TransferType, decode_proto_enum};

    let status = decode_proto_enum::<operator_rpc::spark::TransferStatus, _>(
        99,
        TransferStatus::Unknown,
        "transfer status",
    );
    assert_eq!(status, TransferStatus::Unknown);

    let transfer_type = decode_proto_enum::<operator_rpc::spark::TransferType, _>(
        99,
        TransferType::Unknown,
        "transfer type",
    );
    assert_eq!(transfer_type, TransferType::Unknown);

    let preimage_status = decode_proto_enum::<operator_rpc::spark::PreimageRequestStatus, _>(
        99,
        PreimageRequestStatus::Unknown,
        "preimage request status",
    );
    assert_eq!(preimage_status, PreimageRequestStatus::Unknown);
}

#[test_all]
fn decode_proto_enum_keeps_recognized_values() {
    use super::{TransferType, decode_proto_enum};

    let transfer_type = decode_proto_enum::<operator_rpc::spark::TransferType, _>(
        operator_rpc::spark::TransferType::PreimageSwap as i32,
        TransferType::Unknown,
        "transfer type",
    );
    assert_eq!(transfer_type, TransferType::PreimageSwap);
}

#[test_all]
fn debug_fmt_writes_the_hash_not_the_preimage() {
    let preimage = super::Preimage::try_from(vec![7u8; 32]).unwrap();

    let written = format!("{preimage:?}");

    assert_eq!(
        written,
        format!("Preimage {{ hash: {} }}", preimage.compute_hash())
    );
    assert!(!written.contains(&preimage.encode_hex()));
}
