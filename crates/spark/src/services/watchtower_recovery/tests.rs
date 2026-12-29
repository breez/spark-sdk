use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
use bitcoin::{Amount, ScriptBuf, TxOut};

use super::{recovery_statement, spent_output_key};
use crate::{Network, services::ServiceError, tree::TreeNodeId};

fn key(byte: u8) -> PublicKey {
    PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[byte; 32]).unwrap(),
    )
}

fn paying(key: &PublicKey) -> TxOut {
    TxOut {
        value: Amount::from_sat(10_000),
        script_pubkey: ScriptBuf::new_p2tr(
            &Secp256k1::verification_only(),
            key.x_only_public_key().0,
            None,
        ),
    }
}

#[test]
fn only_the_key_the_output_pays_is_used() {
    let ours = key(1);
    let output = paying(&ours);

    assert_eq!(spent_output_key(&ours.serialize(), &output).unwrap(), ours);
    assert!(matches!(
        spent_output_key(&key(2).serialize(), &output),
        Err(ServiceError::InvalidVerifyingKey)
    ));
    assert!(matches!(
        spent_output_key(&[2; 5], &output),
        Err(ServiceError::InvalidVerifyingKey)
    ));
}

#[test]
fn the_statement_is_the_operators_concatenation() {
    let leaf_id: TreeNodeId = "11111111-2222-3333-4444-555555555555".parse().unwrap();
    let sighash = [7u8; 32];

    let statement = recovery_statement(Network::Regtest, &leaf_id, &sighash);

    let mut expected = b"recover_watchtower_exited_leaf".to_vec();
    expected.extend_from_slice(b"REGTEST");
    expected.extend_from_slice(b"11111111-2222-3333-4444-555555555555");
    expected.extend_from_slice(&sighash);
    assert_eq!(statement, expected);
}
