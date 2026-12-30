use std::collections::{BTreeMap, BTreeSet};

use bitcoin::TapSighash;
use bitcoin::hashes::Hash as _;
use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey, rand::thread_rng};
use frost_secp256k1_tr::keys::{KeyPackage, SigningShare, VerifyingShare};
use frost_secp256k1_tr::round1::{SigningCommitments, SigningNonces};
use frost_secp256k1_tr::round2::SignatureShare;
use frost_secp256k1_tr::{Identifier, SigningPackage, VerifyingKey};
use spark::operator::rpc::spark as pb;
use spark::signer::AggregateFrostRequest;
use spark::utils::frost::aggregate_frost;

use super::OperatorCommitments;

/// One operator holding the whole operator key. It signs as the operators'
/// signer does and aggregates as their coordinator does.
pub(crate) struct TestOperator {
    identifier: Identifier,
    secret: SecretKey,
    nonces: SigningNonces,
}

impl TestOperator {
    pub(crate) fn new(secret_byte: u8) -> Self {
        let secret = SecretKey::from_slice(&[secret_byte; 32]).expect("secret");
        let share = SigningShare::deserialize(&secret.secret_bytes()).expect("share");
        let (nonces, _) = frost_secp256k1_tr::round1::commit(&share, &mut thread_rng());
        Self {
            identifier: Identifier::try_from(1u16).expect("identifier"),
            secret,
            nonces,
        }
    }

    pub(crate) fn public_key(&self) -> PublicKey {
        self.secret.public_key(&Secp256k1::new())
    }

    pub(crate) fn commitments(&self) -> OperatorCommitments {
        OperatorCommitments::from([(
            hex::encode(self.identifier.serialize()),
            (*self.nonces.commitments()).try_into().expect("commitment"),
        )])
    }

    /// The signature `share` was made for, finished with this operator's share.
    pub(crate) fn finish(
        &self,
        sighash: &TapSighash,
        verifying_key: &PublicKey,
        user_public_key: &PublicKey,
        share: pb::InputSigningData,
    ) -> Vec<u8> {
        let user_commitment: SigningCommitments = share
            .signing_nonce_commitment
            .expect("user commitment")
            .try_into()
            .expect("user commitment");
        let user_share = SignatureShare::deserialize(&share.user_signature).expect("share");
        let user = Identifier::derive(b"user").expect("identifier");

        let signing_package = SigningPackage::new_with_adaptor(
            BTreeMap::from([
                (self.identifier, *self.nonces.commitments()),
                (user, user_commitment),
            ]),
            Some(vec![
                BTreeSet::from([self.identifier]),
                BTreeSet::from([user]),
            ]),
            sighash.as_byte_array(),
            None,
        );
        let key_package = KeyPackage::new(
            self.identifier,
            SigningShare::deserialize(&self.secret.secret_bytes()).expect("share"),
            VerifyingShare::deserialize(&self.public_key().serialize()).expect("share"),
            VerifyingKey::deserialize(&verifying_key.serialize()).expect("verifying key"),
            1,
        );
        let operator_share = frost_secp256k1_tr::round2::sign_with_tweak(
            &signing_package,
            &self.nonces,
            &key_package,
            Some(&[]),
        )
        .expect("operator share");

        aggregate_frost(AggregateFrostRequest {
            message: sighash.as_byte_array(),
            statechain_signatures: BTreeMap::from([(self.identifier, operator_share)]),
            statechain_public_keys: BTreeMap::from([(self.identifier, self.public_key())]),
            verifying_key,
            statechain_commitments: BTreeMap::from([(self.identifier, *self.nonces.commitments())]),
            self_commitment: &user_commitment,
            public_key: user_public_key,
            self_signature: &user_share,
            adaptor: None,
        })
        .expect("aggregate")
        .serialize()
        .expect("signature")
    }
}
