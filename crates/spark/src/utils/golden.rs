//! Fixed inputs for the builder tests, and the expected outputs they are checked
//! against in `testdata/transaction_builder_vectors.json`. A vector is a literal:
//! a change to what a builder produces fails here until the vector is updated by
//! hand, which is the point, since the operators rebuild these bytes and compare.

use std::{collections::BTreeMap, sync::LazyLock};

use bitcoin::{
    Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid,
    absolute::LockTime,
    consensus::encode::serialize_hex,
    hashes::{Hash, sha256},
    secp256k1::{PublicKey, Secp256k1, SecretKey},
    transaction::Version,
};

const VECTORS_JSON: &str = include_str!("../../testdata/transaction_builder_vectors.json");

static VECTORS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(VECTORS_JSON).expect("transaction_builder_vectors.json is a map of hex")
});

pub(crate) fn assert_golden_hex(name: &str, actual: &str) {
    let expected = VECTORS
        .get(name)
        .unwrap_or_else(|| panic!("no vector named {name}"));
    assert_eq!(actual, expected, "{name} differs from its vector");
}

pub(crate) fn assert_golden_tx(name: &str, tx: &Transaction) {
    assert_golden_hex(name, &serialize_hex(tx));
}

pub(crate) fn assert_golden_script(name: &str, script: &ScriptBuf) {
    assert_golden_hex(name, &script.to_hex_string());
}

fn pubkey(byte: u8) -> PublicKey {
    PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[byte; 32]).expect("a valid secret key"),
    )
}

pub(crate) fn receiving_pubkey() -> PublicKey {
    pubkey(7)
}

pub(crate) fn hash_lock_pubkey() -> PublicKey {
    pubkey(8)
}

pub(crate) fn sequence_lock_pubkey() -> PublicKey {
    pubkey(9)
}

pub(crate) fn payment_hash() -> sha256::Hash {
    sha256::Hash::from_byte_array([4; 32])
}

pub(crate) fn connector_outpoint() -> OutPoint {
    OutPoint {
        txid: Txid::from_byte_array([2; 32]),
        vout: 3,
    }
}

/// A P2TR script for an arbitrary key, standing in for a leaf's verifying key.
pub(crate) fn leaf_script() -> ScriptBuf {
    let mut bytes = vec![0x51, 0x20];
    bytes.extend_from_slice(&[6; 32]);
    ScriptBuf::from_bytes(bytes)
}

/// A parent with two outputs of different values, so a builder that spends the
/// wrong one, or takes the wrong value, produces other bytes.
pub(crate) fn parent_tx() -> Transaction {
    Transaction {
        version: Version::non_standard(3),
        lock_time: LockTime::ZERO,
        input: vec![TxIn {
            previous_output: OutPoint {
                txid: Txid::from_byte_array([1; 32]),
                vout: 0,
            },
            sequence: Sequence::MAX,
            ..Default::default()
        }],
        output: vec![
            TxOut {
                value: Amount::from_sat(100_000),
                script_pubkey: leaf_script(),
            },
            TxOut {
                value: Amount::from_sat(70_000),
                script_pubkey: leaf_script(),
            },
        ],
    }
}
