use super::*;

#[test]
fn leaf_ids_round_trip_from_request() {
    let req = ExternalPrepareTransferRequest {
        transfer_id: "11111111-1111-1111-1111-111111111111".to_string(),
        receiver_public_key: vec![],
        leaves: vec![ExternalTransferLeafInput {
            node_id: ExternalTreeNodeId {
                id: "22222222-2222-2222-2222-222222222222".to_string(),
            },
            new_leaf_id: ExternalTreeNodeId {
                id: "33333333-3333-3333-3333-333333333333".to_string(),
            },
            signing_key: ExternalLeafSigningKey {
                derived_from: ExternalTreeNodeId {
                    id: "22222222-2222-2222-2222-222222222222".to_string(),
                },
            },
            receiver_public_key: vec![2u8; 33],
        }],
        operator_recipients: vec![],
        threshold: 2,
    };
    let ids = req.leaf_ids().unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].to_string(), "22222222-2222-2222-2222-222222222222");
}

fn leaf_to(receiver_seed: u8) -> ExternalTransferLeafInput {
    let receiver = secp256k1::SecretKey::from_slice(&[receiver_seed; 32])
        .unwrap()
        .public_key(&secp256k1::Secp256k1::new());
    let id = || ExternalTreeNodeId {
        id: "22222222-2222-2222-2222-222222222222".to_string(),
    };
    ExternalTransferLeafInput {
        node_id: id(),
        new_leaf_id: id(),
        signing_key: ExternalLeafSigningKey { derived_from: id() },
        receiver_public_key: receiver.serialize().to_vec(),
    }
}

fn request_to(leaves: Vec<ExternalTransferLeafInput>) -> ExternalPrepareTransferRequest {
    ExternalPrepareTransferRequest {
        transfer_id: "11111111-1111-1111-1111-111111111111".to_string(),
        receiver_public_key: vec![],
        leaves,
        operator_recipients: vec![],
        threshold: 2,
    }
}

#[test]
fn a_single_receiver_transfer_names_its_receiver() {
    let req = request_to(vec![leaf_to(3), leaf_to(3)]);
    assert_eq!(
        req.receiver_pubkey().unwrap(),
        leaf_to(3).receiver_pubkey().unwrap()
    );
}

// A transfer published through the single-receiver path must not silently
// send every leaf to the first leaf's receiver.
#[test]
fn a_transfer_split_across_receivers_has_no_single_receiver() {
    assert!(
        request_to(vec![leaf_to(3), leaf_to(4)])
            .receiver_pubkey()
            .is_err()
    );
    assert!(request_to(vec![]).receiver_pubkey().is_err());
}
