use std::str::FromStr;
use std::sync::Arc;

use bitcoin::bip32::DerivationPath;
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{Message, Secp256k1, XOnlyPublicKey};

use super::ExternalSigningSignerAdapter;
use crate::Network;
use crate::error::SignerError;
use crate::signer::breez::BreezSignerImpl;
use crate::signer::external_types::{
    EcdsaSignatureBytes, MessageBytes, PublicKeyBytes, RecoverableEcdsaSignatureBytes,
    SchnorrSignatureBytes,
};
use crate::signer::{
    BreezSigner, DefaultExternalSigner, ExternalBreezSigner, ExternalSigningSigner,
};

const MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

/// A signing-only external signer delegating to a seed-derived
/// `DefaultExternalSigner` (whose first four methods are the signing ones).
struct SigningOnlyView(DefaultExternalSigner);

#[macros::async_trait]
impl ExternalSigningSigner for SigningOnlyView {
    async fn derive_public_key(&self, path: String) -> Result<PublicKeyBytes, SignerError> {
        self.0.derive_public_key(path).await
    }
    async fn sign_ecdsa(
        &self,
        message: MessageBytes,
        path: String,
    ) -> Result<EcdsaSignatureBytes, SignerError> {
        self.0.sign_ecdsa(message, path).await
    }
    async fn sign_ecdsa_recoverable(
        &self,
        message: MessageBytes,
        path: String,
    ) -> Result<RecoverableEcdsaSignatureBytes, SignerError> {
        self.0.sign_ecdsa_recoverable(message, path).await
    }
    async fn sign_hash_schnorr(
        &self,
        hash: Vec<u8>,
        path: String,
    ) -> Result<SchnorrSignatureBytes, SignerError> {
        self.0.sign_hash_schnorr(hash, path).await
    }
}

fn reference_signer() -> BreezSignerImpl {
    let seed = crate::Seed::Mnemonic {
        mnemonic: MNEMONIC.to_string(),
        passphrase: None,
    };
    let seed_bytes = seed.to_bytes().unwrap();
    let master =
        spark_wallet::identity_master_key(&seed_bytes, Network::Regtest.into(), Some(0)).unwrap();
    BreezSignerImpl::new(master)
}

/// The signing-only adapter's `BreezSigner` methods delegate through the FFI
/// conversions and produce the same keys/signatures as the reference signer.
#[macros::async_test_all]
async fn signing_only_adapter_matches_reference_signer() {
    let external =
        DefaultExternalSigner::new(MNEMONIC.to_string(), None, Network::Regtest, Some(0)).unwrap();
    let adapter = ExternalSigningSignerAdapter::new(Arc::new(SigningOnlyView(external)));
    let reference = reference_signer();

    let path = DerivationPath::from_str("m/0'/0'/0'").unwrap();

    // derive_public_key round-trips through the string-path + bytes conversion.
    assert_eq!(
        adapter.derive_public_key(&path).await.unwrap(),
        reference.derive_public_key(&path).await.unwrap(),
    );

    // sign_ecdsa is deterministic (low-r), so the signatures match exactly.
    let digest = sha256::Hash::hash(b"external signer round trip").to_byte_array();
    let msg = Message::from_digest(digest);
    assert_eq!(
        adapter.sign_ecdsa(msg, &path).await.unwrap(),
        reference.sign_ecdsa(msg, &path).await.unwrap(),
    );

    // sign_ecdsa_recoverable exercises the 65-byte `[31 + recovery_id] +
    // compact` round-trip through `recoverable_from_bytes`; deterministic
    // (RFC6979), so it matches the reference exactly.
    assert_eq!(
        adapter
            .sign_ecdsa_recoverable(msg, &path)
            .await
            .unwrap()
            .serialize_compact(),
        reference
            .sign_ecdsa_recoverable(msg, &path)
            .await
            .unwrap()
            .serialize_compact(),
    );

    // Schnorr uses random nonces, so verify the adapter's signature is valid
    // over the same digest and key.
    let sig = adapter.sign_hash_schnorr(&digest, &path).await.unwrap();
    let pk = reference.derive_public_key(&path).await.unwrap();
    let secp = Secp256k1::verification_only();
    secp.verify_schnorr(
        &sig,
        &Message::from_digest(digest),
        &XOnlyPublicKey::from(pk),
    )
    .expect("adapter schnorr signature must verify");
}
