use bitcoin::{
    Amount, OutPoint, ScriptBuf, Sequence, TxIn, TxOut, Txid, Witness, absolute::LockTime,
    consensus::encode::serialize_hex, hashes::Hash, transaction::Version,
};
use serde_json::Value;
use spark_wallet::{TreeNodeStatus, tree_store_tests::create_test_node_with_parent};

use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// Shaped like a pre-signed Spark transaction: a key path spend, so it
/// carries a witness and takes the segwit encoding.
fn signed_tx(sequence: u32) -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint::new(Txid::from_byte_array([1; 32]), 0),
            script_sig: ScriptBuf::new(),
            sequence: Sequence(sequence),
            witness: Witness::from_slice(&[[2u8; 64]]),
        }],
        output: vec![TxOut {
            value: Amount::from_sat(1_000),
            script_pubkey: ScriptBuf::new(),
        }],
    }
}

fn regtest_pedigree() -> LeafPedigree {
    let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
    let mut leaf = create_test_node_with_parent("leaf", Some("root"), TreeNodeStatus::Available);
    leaf.node_tx = signed_tx(0);
    leaf.refund_tx = Some(signed_tx(1_900));
    LeafPedigree {
        leaf,
        ancestors: vec![root],
    }
}

fn identity_of(pedigree: &LeafPedigree) -> String {
    pedigree.leaf.owner_identity_public_key.unwrap().to_string()
}

fn encode_regtest(pedigree: &LeafPedigree) -> String {
    encode_exit_state(
        Network::Regtest,
        identity_of(pedigree),
        vec![pedigree.clone()],
    )
    .unwrap()
}

fn assert_same_pedigree(decoded: &LeafPedigree, original: &LeafPedigree) {
    assert_eq!(decoded.leaf, original.leaf);
    assert_eq!(decoded.ancestors, original.ancestors);
}

#[test]
fn envelope_round_trips_through_json() {
    let pedigree = regtest_pedigree();
    let decoded = decode_exit_state(&encode_regtest(&pedigree), Network::Regtest).unwrap();

    assert_eq!(decoded.version, EXIT_STATE_VERSION);
    assert_eq!(decoded.network, Network::Regtest);
    assert_eq!(decoded.identity_public_key, identity_of(&pedigree));
    assert_eq!(decoded.pedigrees.len(), 1);
    assert_same_pedigree(&decoded.pedigrees[0], &pedigree);
}

#[test]
fn envelope_writes_transactions_as_consensus_hex() {
    let pedigree = regtest_pedigree();
    let json: Value = serde_json::from_str(&encode_regtest(&pedigree)).unwrap();
    let leaf = &json["pedigrees"][0]["leaf"];
    let root = &json["pedigrees"][0]["ancestors"][0];

    assert_eq!(leaf["node_tx"], serialize_hex(&pedigree.leaf.node_tx));
    assert_eq!(
        leaf["refund_tx"],
        serialize_hex(pedigree.leaf.refund_tx.as_ref().unwrap())
    );
    assert_eq!(leaf["direct_tx"], Value::Null);
    assert_eq!(
        root["node_tx"],
        serialize_hex(&pedigree.ancestors[0].node_tx)
    );
}

#[test]
fn envelope_with_struct_form_transactions_is_still_read() {
    let pedigree = regtest_pedigree();
    let exit_state = serde_json::to_string(&ExitStateEnvelope {
        version: STRUCT_TX_EXIT_STATE_VERSION,
        network: Network::Regtest,
        identity_public_key: identity_of(&pedigree),
        pedigrees: vec![pedigree.clone()],
    })
    .unwrap();
    let json: Value = serde_json::from_str(&exit_state).unwrap();
    assert!(json["pedigrees"][0]["leaf"]["node_tx"].is_object());

    let decoded = decode_exit_state(&exit_state, Network::Regtest).unwrap();

    assert_eq!(decoded.pedigrees.len(), 1);
    assert_same_pedigree(&decoded.pedigrees[0], &pedigree);
}

#[test]
fn envelope_with_unknown_version_is_rejected() {
    let mut json: Value = serde_json::from_str(&encode_regtest(&regtest_pedigree())).unwrap();
    json["version"] = (EXIT_STATE_VERSION + 1).into();

    match decode_exit_state(&json.to_string(), Network::Regtest) {
        Err(SdkError::InvalidInput(message)) => assert!(
            message.contains("version"),
            "expected a version complaint, got {message}"
        ),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn envelope_from_another_network_is_rejected() {
    match decode_exit_state(&encode_regtest(&regtest_pedigree()), Network::Mainnet) {
        Err(SdkError::InvalidInput(message)) => assert!(
            message.contains("network"),
            "expected a network complaint, got {message}"
        ),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}
