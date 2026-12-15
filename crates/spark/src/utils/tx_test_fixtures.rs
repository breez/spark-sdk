//! Fixed inputs for the builder tests, and the serialized bytes each builder must
//! produce from them, kept as literal hex in
//! `testdata/transaction_builder_expected_bytes.json`. A change to a builder's
//! output fails until that hex is edited by hand: the operators rebuild these
//! transactions and compare them byte for byte.

use std::{collections::BTreeMap, sync::LazyLock};

use bitcoin::{
    Amount, OutPoint, ScriptBuf, Sequence, Transaction, TxIn, TxOut, Txid,
    absolute::LockTime,
    consensus::encode::serialize_hex,
    hashes::{Hash, sha256},
    secp256k1::{PublicKey, Secp256k1, SecretKey},
    transaction::Version,
};

const EXPECTED_BYTES_JSON: &str =
    include_str!("../../testdata/transaction_builder_expected_bytes.json");

static EXPECTED_BYTES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(EXPECTED_BYTES_JSON)
        .expect("transaction_builder_expected_bytes.json maps names to hex")
});

pub(crate) fn assert_hex_bytes(name: &str, actual: &str) {
    let expected = EXPECTED_BYTES
        .get(name)
        .unwrap_or_else(|| panic!("no expected bytes named {name}"));
    assert_eq!(actual, expected, "{name} differs from its expected bytes");
}

pub(crate) fn assert_tx_bytes(name: &str, tx: &Transaction) {
    assert_hex_bytes(name, &serialize_hex(tx));
}

pub(crate) fn assert_script_bytes(name: &str, script: &ScriptBuf) {
    assert_hex_bytes(name, &script.to_hex_string());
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
    parent_paying(leaf_script())
}

/// A deposit at output 1, paying another script than output 0, so a root node
/// that reads its script or value off the wrong output produces other bytes.
pub(crate) fn deposit_tx() -> Transaction {
    let mut bytes = vec![0x51, 0x20];
    bytes.extend_from_slice(&[5; 32]);
    parent_paying(ScriptBuf::from_bytes(bytes))
}

fn parent_paying(second_script: ScriptBuf) -> Transaction {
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
                script_pubkey: second_script,
            },
        ],
    }
}
