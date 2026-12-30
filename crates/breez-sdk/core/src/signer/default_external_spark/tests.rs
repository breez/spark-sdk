use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bitcoin::hashes::{Hash, sha256};
use bitcoin::key::TapTweak;
use bitcoin::secp256k1::rand::thread_rng;
use bitcoin::secp256k1::{Message, PublicKey, Secp256k1, SecretKey, schnorr};
use frost_secp256k1_tr::keys::{KeyPackage, SigningShare, VerifyingShare};
use frost_secp256k1_tr::{Identifier, SigningPackage, VerifyingKey};
use spark_wallet::{
    DefaultSigner, LeafSigningKey, SignWatchtowerExitRecoveryRequest, SparkSigner,
    SparkSignerAdapter, StartWatchtowerExitRecoveryRequest, TransferLeafInput, TreeNodeId,
};

use super::{DefaultExternalSparkSigner, node_with_id};
use crate::signer::ExternalSparkSignerAdapter;
use crate::signer::external_spark_types::{ExternalLeafSigningKey, ExternalTransferLeafInput};
use crate::{Network, Seed};

const MNEMONIC: &str = "abandon abandon abandon abandon abandon abandon abandon abandon \
                        abandon abandon abandon about";

/// One operator standing in for the statechain: its key adds to the user's
/// leaf key, and its share carries the taproot tweak, as the operators' does.
struct Operator {
    identifier: Identifier,
    secret: SecretKey,
}

impl Operator {
    fn public_key(&self) -> PublicKey {
        self.secret.public_key(&Secp256k1::new())
    }

    fn sign(
        &self,
        signing_package: &SigningPackage,
        nonces: &frost_secp256k1_tr::round1::SigningNonces,
        verifying_key: &PublicKey,
    ) -> frost_secp256k1_tr::round2::SignatureShare {
        let key_package = KeyPackage::new(
            self.identifier,
            SigningShare::deserialize(&self.secret.secret_bytes()).unwrap(),
            VerifyingShare::deserialize(&self.public_key().serialize()).unwrap(),
            VerifyingKey::deserialize(&verifying_key.serialize()).unwrap(),
            1,
        );
        frost_secp256k1_tr::round2::sign_with_tweak(
            signing_package,
            nonces,
            &key_package,
            Some(&[]),
        )
        .unwrap()
    }
}

async fn assert_recovery_round_signs(signer: &dyn SparkSigner) {
    let secp = Secp256k1::new();
    let leaf_id = TreeNodeId::generate();
    let sighash = [7u8; 32];
    let statement = b"statement".to_vec();
    let started = signer
        .start_watchtower_exit_recovery(StartWatchtowerExitRecoveryRequest {
            leaf_id: leaf_id.clone(),
            user_statement: statement.clone(),
        })
        .await
        .unwrap();
    secp.verify_ecdsa(
        &Message::from_digest(sha256::Hash::hash(&statement).to_byte_array()),
        &started.user_signature,
        &signer.get_identity_public_key().await.unwrap(),
    )
    .expect("the statement is signed with the identity key");

    let operator = Operator {
        identifier: Identifier::derive(b"operator").unwrap(),
        secret: SecretKey::from_slice(&[9; 32]).unwrap(),
    };
    let verifying_key = started
        .signing_public_key
        .combine(&operator.public_key())
        .unwrap();
    let (nonces, commitments) = frost_secp256k1_tr::round1::commit(
        &SigningShare::deserialize(&operator.secret.secret_bytes()).unwrap(),
        &mut thread_rng(),
    );
    let user = Identifier::derive(b"user").unwrap();
    let signing_package = SigningPackage::new_with_adaptor(
        BTreeMap::from([
            (operator.identifier, commitments),
            (user, started.nonce_commitment),
        ]),
        Some(vec![
            BTreeSet::from([operator.identifier]),
            BTreeSet::from([user]),
        ]),
        &sighash,
        None,
    );
    let share = operator.sign(&signing_package, &nonces, &verifying_key);

    let signature = signer
        .sign_watchtower_exit_recovery(SignWatchtowerExitRecoveryRequest {
            leaf_id,
            sighash,
            verifying_key,
            nonce_commitment: started.nonce_commitment,
            statechain_commitments: BTreeMap::from([(operator.identifier, commitments)]),
            statechain_signatures: BTreeMap::from([(operator.identifier, share)]),
            statechain_public_keys: BTreeMap::from([(operator.identifier, operator.public_key())]),
        })
        .await
        .unwrap();

    let (output_key, _) = verifying_key.x_only_public_key().0.tap_tweak(&secp, None);
    secp.verify_schnorr(
        &schnorr::Signature::from_slice(&signature.serialize().unwrap()).unwrap(),
        &Message::from_digest(sighash),
        &output_key.to_x_only_public_key(),
    )
    .expect("the aggregate spends the output the leaf key and the operator key pay");
}

#[macros::async_test_all]
async fn the_recovery_round_signs_through_either_signer() {
    let seed = Seed::Mnemonic {
        mnemonic: MNEMONIC.to_string(),
        passphrase: None,
    }
    .to_bytes()
    .unwrap();
    let master = spark_wallet::account_master_key(&seed, Network::Regtest.into(), None).unwrap();
    let seed_signer = SparkSignerAdapter::new(Arc::new(DefaultSigner::from_master(master)));
    let external_signer = ExternalSparkSignerAdapter::new(Arc::new(
        DefaultExternalSparkSigner::new(MNEMONIC.to_string(), None, Network::Regtest, None)
            .unwrap(),
    ));

    assert_recovery_round_signs(&seed_signer).await;
    assert_recovery_round_signs(&external_signer).await;
}

#[test]
fn a_leaf_signing_key_crosses_the_ffi_unchanged() {
    let key = LeafSigningKey {
        derived_from: TreeNodeId::generate(),
    };

    let external = ExternalLeafSigningKey::from_leaf_signing_key(&key).unwrap();

    assert_eq!(external.derived_from.id, key.derived_from.to_string());
    assert_eq!(external.to_leaf_signing_key().unwrap(), key);
}

/// A leaf sent through an external signer keeps the key it is held under
/// on the way out and on the way back, next to its node id and new leaf id.
#[test]
fn a_sent_leaf_keeps_its_key_across_the_ffi() {
    let node_id: TreeNodeId = "leaf".parse().unwrap();
    let native = TransferLeafInput {
        node: node_with_id(node_id.clone()),
        new_leaf_id: TreeNodeId::generate(),
        signing_key: LeafSigningKey {
            derived_from: TreeNodeId::generate(),
        },
    };

    let external = ExternalTransferLeafInput::from_transfer_leaf_input(&native).unwrap();
    assert_eq!(external.node_id.id, "leaf");
    assert_eq!(
        external.signing_key.derived_from.id,
        native.signing_key.derived_from.to_string()
    );

    let back = TransferLeafInput::try_from(&external).unwrap();
    assert_eq!(back.node.id, node_id);
    assert_eq!(back.new_leaf_id, native.new_leaf_id);
    assert_eq!(back.signing_key, native.signing_key);
}
