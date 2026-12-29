use super::*;

#[test]
fn leaf_ids_round_trip_from_request() {
    let req = ExternalPrepareTransferRequest {
        transfer_id: "11111111-1111-1111-1111-111111111111".to_string(),
        receiver_public_key: vec![2u8; 33],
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
        }],
        operator_recipients: vec![],
        threshold: 2,
    };
    let ids = req.leaf_ids().unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].to_string(), "22222222-2222-2222-2222-222222222222");
}
