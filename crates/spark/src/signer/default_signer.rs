use std::sync::Arc;

use bitcoin::bip32::{ChildNumber, DerivationPath, Xpriv};
use bitcoin::secp256k1::ecdsa::Signature;
use bitcoin::secp256k1::rand::thread_rng;
use bitcoin::secp256k1::{self, All, Message, PublicKey, SecretKey, schnorr};
use bitcoin::taproot::TapNodeHash;
use bitcoin::{
    hashes::{Hash, sha256},
    key::{Secp256k1, TapTweak},
};
use frost_core::round1::Nonce;
use frost_secp256k1_tr::keys::{EvenY, KeyPackage, SigningShare, Tweak, VerifyingShare};
use frost_secp256k1_tr::round1::{SigningCommitments, SigningNonces};
use frost_secp256k1_tr::round2::SignatureShare;
use frost_secp256k1_tr::{Identifier, VerifyingKey};
use thiserror::Error;

use crate::signer::SecretSource;
use crate::signer::nonce_store::NonceStore;
use crate::signer::{
    CommitAndSignFrostRequest, CommittedFrostShare, EncryptedSecret, SignFrostRequest,
};
use crate::utils::secret_sharing;
use crate::{
    Network,
    signer::{Signer, SignerError},
};

use super::VerifiableSecretShare;

/// The default Spark account number (`m/8797555'/{account}'`) for `network`,
/// used when the caller does not pin one. Every signer backend should apply the
/// same default so a wallet seed derives the same keys regardless of backend.
pub fn default_account_number(network: Network) -> u32 {
    match network {
        Network::Regtest | Network::Signet | Network::Testnet => 0,
        Network::Mainnet => 1,
    }
}

/// Path of the identity / ECIES key under the account master: the `0'` child.
/// The SDK-layer `BreezSigner` roots here and the Spark identity lives here too.
fn identity_path() -> DerivationPath {
    DerivationPath::from(vec![ChildNumber::Hardened { index: 0 }])
}

/// Derives the identity / ECIES public key (the `0'` child under the account
/// master) from any low-level [`Signer`]. Lets callers that only hold a
/// `dyn Signer` (e.g. a self-hosted service) obtain the identity key without a
/// full [`SparkSigner`](crate::signer::SparkSigner).
pub async fn derive_identity_public_key(signer: &dyn Signer) -> Result<PublicKey, SignerError> {
    signer.derive_public_key(&identity_path()).await
}

/// The Spark account master (`base`): `m/8797555'/{account}'`. Every wallet key
/// derives from it (identity at `0'`, leaf signing under `1'`, static deposit
/// under `3'`). `account_no` falls back to a per-network default when unset.
pub fn account_master_key(
    seed: &[u8],
    network: Network,
    account_no: Option<u32>,
) -> Result<Xpriv, DefaultSignerError> {
    let account_number = account_no.unwrap_or_else(|| default_account_number(network));
    let path: DerivationPath = format!("m/8797555'/{account_number}'").parse()?;
    let master = Xpriv::new_master(network, seed)?;
    Ok(master.derive_priv(&Secp256k1::new(), &path)?)
}

/// The wallet identity master (`base/0'`): the `BreezSigner` derivation root and
/// the Spark identity / ECIES key.
pub fn identity_master_key(
    seed: &[u8],
    network: Network,
    account_no: Option<u32>,
) -> Result<Xpriv, DefaultSignerError> {
    let base = account_master_key(seed, network, account_no)?;
    Ok(base.derive_priv(&Secp256k1::new(), &identity_path())?)
}

/// The wallet identity public key (`base/0'`). Lets storage be scoped per wallet
/// before any signer is built.
pub fn identity_public_key(
    seed: &[u8],
    network: Network,
    account_no: Option<u32>,
) -> Result<PublicKey, DefaultSignerError> {
    let master = identity_master_key(seed, network, account_no)?;
    Ok(master.private_key.public_key(&Secp256k1::new()))
}

#[derive(Clone)]
pub struct DefaultSigner {
    /// The master node every key is derived from.
    master: Xpriv,
    secp: Secp256k1<All>,
    /// The nonces this signer has issued and not yet signed with. Shared across
    /// clones so a commitment stays valid for exactly one `sign_frost`.
    nonces: Arc<NonceStore>,
}

/// Draws a fresh hiding/binding nonce pair from the thread RNG.
fn generate_signing_nonces() -> Result<SigningNonces, SignerError> {
    let (binding_sk, hiding_sk) = {
        let mut rng = thread_rng();
        (SecretKey::new(&mut rng), SecretKey::new(&mut rng))
    };
    let binding = Nonce::deserialize(&binding_sk.secret_bytes())
        .map_err(|e| SignerError::NonceCreationError(e.to_string()))?;
    let hiding = Nonce::deserialize(&hiding_sk.secret_bytes())
        .map_err(|e| SignerError::NonceCreationError(e.to_string()))?;
    Ok(SigningNonces::from_nonces(hiding, binding))
}

#[derive(Debug, Error)]
pub enum DefaultSignerError {
    #[error("invalid seed")]
    InvalidSeed,

    #[error("key derivation error: {0}")]
    KeyDerivationError(String),
}

impl From<secp256k1::Error> for DefaultSignerError {
    fn from(e: secp256k1::Error) -> Self {
        DefaultSignerError::KeyDerivationError(e.to_string())
    }
}

impl From<bitcoin::bip32::Error> for DefaultSignerError {
    fn from(e: bitcoin::bip32::Error) -> Self {
        DefaultSignerError::KeyDerivationError(e.to_string())
    }
}

impl DefaultSigner {
    pub fn new(seed: &[u8], network: Network) -> Result<Self, DefaultSignerError> {
        Ok(Self::from_master(account_master_key(seed, network, None)?))
    }

    /// Builds a signer rooted at `master`. Every key derives from it by BIP32
    /// path; the identity / ECIES key is its `0'` child.
    pub fn from_master(master: Xpriv) -> Self {
        Self::with_nonce_store(master, Arc::new(NonceStore::new()))
    }

    /// Builds a signer rooted at `master` that tracks its FROST nonces in
    /// `nonces` rather than a store of its own. Backends that build a
    /// short-lived signer per call need this: a commitment issued by one such
    /// signer is signed with by the next, so the store has to outlive both.
    pub fn with_nonce_store(master: Xpriv, nonces: Arc<NonceStore>) -> Self {
        DefaultSigner {
            master,
            secp: Secp256k1::new(),
            nonces,
        }
    }
}

impl Drop for DefaultSigner {
    fn drop(&mut self) {
        self.master.private_key.non_secure_erase();
    }
}

impl DefaultSigner {
    /// Derives the raw secret key at `path` under the master.
    fn derive_at(&self, path: &DerivationPath) -> Result<SecretKey, SignerError> {
        Ok(self
            .master
            .derive_priv(&self.secp, path)
            .map_err(|e| SignerError::KeyDerivationError(format!("failed to derive child: {e}")))?
            .private_key)
    }

    /// Public key used for ECIES (the key counterparties encrypt to): the
    /// identity key, where the Spark layer derives the wallet identity.
    fn encryption_public_key(&self) -> Result<PublicKey, SignerError> {
        Ok(self.derive_at(&identity_path())?.public_key(&self.secp))
    }

    #[expect(clippy::unused_self)]
    fn encrypt_message_ecies(
        &self,
        message: &[u8],
        receiver_public_key: &PublicKey,
    ) -> Result<Vec<u8>, SignerError> {
        utils::ecies::encrypt(&receiver_public_key.serialize(), message)
            .map_err(|e| SignerError::Generic(format!("failed to encrypt: {e}")))
    }

    fn decrypt_message_ecies(&self, ciphertext: &[u8]) -> Result<Vec<u8>, SignerError> {
        let secret = self.derive_at(&identity_path())?;
        utils::ecies::decrypt(&secret.secret_bytes(), ciphertext)
            .map_err(|e| SignerError::Generic(format!("failed to decrypt: {e}")))
    }

    fn encrypt_private_key_ecies(
        &self,
        private_key: &SecretKey,
        receiver_public_key: &PublicKey,
    ) -> Result<Vec<u8>, SignerError> {
        let ciphertext =
            self.encrypt_message_ecies(&private_key.secret_bytes(), receiver_public_key)?;
        Ok(ciphertext)
    }

    fn decrypt_private_key_ecies(&self, ciphertext: &[u8]) -> Result<SecretKey, SignerError> {
        let plaintext = self.decrypt_message_ecies(ciphertext)?;
        let secret_key = SecretKey::from_slice(&plaintext)
            .map_err(|e| SignerError::Generic(format!("failed to deserialize secret key: {e}")))?;
        Ok(secret_key)
    }

    /// Produces the round-2 share for `signing_nonces`.
    fn frost_share(
        &self,
        request: SignFrostRequest<'_>,
        signing_nonces: &SigningNonces,
    ) -> Result<SignatureShare, SignerError> {
        // Derive a deterministic identifier for the local user from the string "user"
        let user_identifier =
            Identifier::derive("user".as_bytes()).map_err(|_| SignerError::IdentifierError)?;

        // Create a signing package containing the message, commitments, and participant groups
        // This is used by the FROST protocol to coordinate the multi-party signing process
        let signing_package = crate::utils::frost::frost_signing_package(
            user_identifier,
            request.message,
            request.statechain_commitments,
            request.self_nonce_commitment,
            request.adaptor,
        )?;

        let secret_key = request.private_key.to_secret_key(self)?;

        // Convert the Bitcoin secret key to FROST SigningShare format
        // This allows it to be used with the FROST API for creating signature shares
        let signing_share = SigningShare::deserialize(&secret_key.secret_bytes()).map_err(|e| {
            SignerError::SerializationError(format!(
                "Failed to deserialize secret key: {e} (culprits: {:?})",
                e.culprits()
            ))
        })?;

        // Convert the Bitcoin public key to FROST VerifyingShare format
        // This represents the user's public verification key in the threshold scheme
        let verifying_share = VerifyingShare::deserialize(
            request.public_key.serialize().as_slice(),
        )
        .map_err(|e| {
            SignerError::SerializationError(format!(
                "Failed to deserialize private as public key: {e} (culprits: {:?})",
                e.culprits()
            ))
        })?;

        // Convert the group's Bitcoin public key to FROST VerifyingKey format
        // This is the aggregate public key that will verify the final threshold signature
        let verifying_key = VerifyingKey::deserialize(request.verifying_key.serialize().as_slice())
            .map_err(|e| {
                SignerError::SerializationError(format!(
                    "Failed to deserialize verifying key: {e} (culprits: {:?})",
                    e.culprits()
                ))
            })?;

        // Create a key package containing all the necessary cryptographic material
        // for the user's participation in the threshold signing protocol
        let untweaked_key_package = KeyPackage::new(
            user_identifier,
            signing_share,
            verifying_share,
            verifying_key,
            1, // Minimum signers required (set to 1 for this user's perspective)
        );

        // We don't want to tweak the key with merkle root, but we need to make sure the key is even.
        // Then the total verifying key will need to tweak with the merkle root.
        let merkle_root = Vec::new(); // For taproot signatures, we provide an empty merkle root
        let tweaked_key_package = untweaked_key_package.clone().tweak(Some(&merkle_root));
        let even_y_key_package = untweaked_key_package
            .clone()
            .into_even_y(Some(verifying_key.has_even_y()));
        let key_package = KeyPackage::new(
            *even_y_key_package.identifier(),
            *even_y_key_package.signing_share(),
            *even_y_key_package.verifying_share(),
            *tweaked_key_package.verifying_key(),
            *tweaked_key_package.min_signers(),
        );

        tracing::trace!("signing_package: {:?}", signing_package);
        tracing::trace!("signing_nonces: {:?}", signing_nonces);
        tracing::trace!("key_package: {:?}", key_package);

        // Generate the user's signature share using the FROST round2 signing algorithm
        // This combines the message, nonces, and key package to produce a partial signature
        let signature_share =
            frost_secp256k1_tr::round2::sign(&signing_package, signing_nonces, &key_package)
                .map_err(|e| {
                    SignerError::FrostError(format!(
                        "Failed to sign: {e} (culprits: {:?})",
                        e.culprits()
                    ))
                })?;

        // Return the generated signature share to be combined with other shares
        // from the statechain participants to form a complete threshold signature
        Ok(signature_share)
    }
}

#[macros::async_trait]
impl Signer for DefaultSigner {
    async fn sign_message_ecdsa(
        &self,
        path: &DerivationPath,
        message: &[u8],
    ) -> Result<Signature, SignerError> {
        let digest = sha256::Hash::hash(message);
        let sig = self.secp.sign_ecdsa(
            &Message::from_digest(digest.to_byte_array()),
            &self.derive_at(path)?,
        );
        Ok(sig)
    }

    async fn sign_digest_ecdsa(
        &self,
        path: &DerivationPath,
        digest: &[u8; 32],
    ) -> Result<Signature, SignerError> {
        // libsecp256k1 always produces low-S signatures.
        Ok(self
            .secp
            .sign_ecdsa(&Message::from_digest(*digest), &self.derive_at(path)?))
    }

    async fn sign_hash_schnorr(
        &self,
        path: &DerivationPath,
        hash: &[u8],
    ) -> Result<schnorr::Signature, SignerError> {
        if hash.len() != 32 {
            return Err(SignerError::Generic(
                "Hash must be exactly 32 bytes".to_string(),
            ));
        }
        let mut hash_array = [0u8; 32];
        hash_array.copy_from_slice(hash);
        let keypair = self.derive_at(path)?.keypair(&self.secp);
        // Always use auxiliary randomness for enhanced security
        let mut rng = thread_rng();
        let sig =
            self.secp
                .sign_schnorr_with_rng(&Message::from_digest(hash_array), &keypair, &mut rng);
        Ok(sig)
    }

    async fn sign_hash_schnorr_with_tweak(
        &self,
        secret: &SecretSource,
        hash: &[u8],
        tap_tweak: Option<TapNodeHash>,
    ) -> Result<schnorr::Signature, SignerError> {
        if hash.len() != 32 {
            return Err(SignerError::Generic(
                "Hash must be exactly 32 bytes".to_string(),
            ));
        }
        let mut hash_array = [0u8; 32];
        hash_array.copy_from_slice(hash);

        let secret_key = secret.to_secret_key(self)?;
        let keypair = secret_key.keypair(&self.secp);
        let tweaked_keypair = keypair.tap_tweak(&self.secp, tap_tweak).to_keypair();

        let mut rng = thread_rng();
        let sig = self.secp.sign_schnorr_with_rng(
            &Message::from_digest(hash_array),
            &tweaked_keypair,
            &mut rng,
        );
        Ok(sig)
    }

    async fn generate_random_signing_commitment(&self) -> Result<SigningCommitments, SignerError> {
        let nonces = generate_signing_nonces()?;
        let commitments = *nonces.commitments();
        self.nonces.insert(nonces)?;
        Ok(commitments)
    }

    async fn derive_public_key(&self, path: &DerivationPath) -> Result<PublicKey, SignerError> {
        Ok(self.derive_at(path)?.public_key(&self.secp))
    }

    async fn secret_key(&self, path: &DerivationPath) -> Result<SecretKey, SignerError> {
        self.derive_at(path)
    }

    async fn generate_random_secret(&self) -> Result<EncryptedSecret, SignerError> {
        let (secret_key, _) = self.secp.generate_keypair(&mut thread_rng());
        Ok(EncryptedSecret::new(self.encrypt_private_key_ecies(
            &secret_key,
            &self.encryption_public_key()?,
        )?))
    }

    async fn subtract_secrets(
        &self,
        signing_key: &SecretSource,
        new_signing_key: &SecretSource,
    ) -> Result<SecretSource, SignerError> {
        let signing_key = signing_key.to_secret_key(self)?;
        let new_signing_key = new_signing_key.to_secret_key(self)?;

        if signing_key == new_signing_key {
            return Err(SignerError::Generic(
                "Signing key and new signing key are the same".to_string(),
            ));
        }

        let res = signing_key
            .add_tweak(&new_signing_key.negate().into())
            .map_err(|e| SignerError::Generic(format!("failed to add tweak: {e}")))?;

        let ciphertext = self.encrypt_private_key_ecies(&res, &self.encryption_public_key()?)?;

        Ok(SecretSource::new_encrypted(ciphertext))
    }

    #[expect(clippy::similar_names)]
    async fn split_signing_key(
        &self,
        parent_key: &SecretSource,
        n: usize,
    ) -> Result<Vec<(SecretSource, PublicKey)>, SignerError> {
        if n < 2 {
            return Err(SignerError::Generic(
                "Cannot split key into fewer than 2 parts".to_string(),
            ));
        }

        let parent_sk = parent_key.to_secret_key(self)?;
        let encryption_pk = self.encryption_public_key()?;

        // Generate n-1 random keys and set the last to parent - sum(others) so
        // that all child keys sum back to the parent.
        let mut child_keys = Vec::with_capacity(n);
        let mut sum_sk: Option<SecretKey> = None;

        for _ in 1..n {
            let (sk, _) = self.secp.generate_keypair(&mut thread_rng());
            sum_sk = Some(match sum_sk {
                Some(prev) => prev
                    .add_tweak(&sk.into())
                    .map_err(|e| SignerError::Generic(format!("failed to add tweak: {e}")))?,
                None => sk,
            });
            let pk = sk.public_key(&self.secp);
            let ciphertext = self.encrypt_private_key_ecies(&sk, &encryption_pk)?;
            child_keys.push((SecretSource::new_encrypted(ciphertext), pk));
        }

        let sum_sk = sum_sk.ok_or_else(|| SignerError::Generic("no random keys".to_string()))?;
        let last_sk = parent_sk
            .add_tweak(&sum_sk.negate().into())
            .map_err(|e| SignerError::Generic(format!("failed to compute last child key: {e}")))?;
        let last_pk = last_sk.public_key(&self.secp);
        let last_ciphertext = self.encrypt_private_key_ecies(&last_sk, &encryption_pk)?;
        child_keys.push((SecretSource::new_encrypted(last_ciphertext), last_pk));

        Ok(child_keys)
    }

    async fn combine_signing_keys(
        &self,
        keys: &[SecretSource],
    ) -> Result<(SecretSource, PublicKey), SignerError> {
        let Some((first, rest)) = keys.split_first() else {
            return Err(SignerError::Generic("no keys to combine".into()));
        };
        let mut combined = first.to_secret_key(self)?;
        for key in rest {
            let sk = key.to_secret_key(self)?;
            combined = combined
                .add_tweak(&sk.into())
                .map_err(|e| SignerError::Generic(format!("failed to add key: {e}")))?;
        }
        let pk = combined.public_key(&self.secp);
        let ciphertext =
            self.encrypt_private_key_ecies(&combined, &self.encryption_public_key()?)?;
        Ok((SecretSource::new_encrypted(ciphertext), pk))
    }

    async fn encrypt_secret_for_receiver(
        &self,
        secret: &SecretSource,
        receiver_public_key: &PublicKey,
    ) -> Result<Vec<u8>, SignerError> {
        let private_key = secret.to_secret_key(self)?;
        self.encrypt_private_key_ecies(&private_key, receiver_public_key)
    }

    async fn public_key_from_secret(
        &self,
        private_key: &SecretSource,
    ) -> Result<PublicKey, SignerError> {
        let private_key = private_key.to_secret_key(self)?;
        Ok(private_key.public_key(&self.secp))
    }

    async fn split_secret_with_proofs(
        &self,
        secret: &SecretSource,
        threshold: u32,
        num_shares: usize,
    ) -> Result<Vec<VerifiableSecretShare>, SignerError> {
        let secret_bytes = secret.to_secret_key(self)?.secret_bytes();
        let secret_as_scalar = secret_sharing::from_bytes_to_scalar(&secret_bytes)?;
        let shares = secret_sharing::split_secret_with_proofs(
            &secret_as_scalar,
            threshold as usize,
            num_shares,
        )?;

        Ok(shares)
    }

    async fn commit_and_sign_frost<'a>(
        &self,
        request: CommitAndSignFrostRequest<'a>,
    ) -> Result<CommittedFrostShare, SignerError> {
        tracing::trace!("default_signer::commit_and_sign_frost");

        let signing_nonces = generate_signing_nonces()?;
        let commitments = *signing_nonces.commitments();
        let signature_share = self.frost_share(
            SignFrostRequest {
                message: request.message,
                public_key: request.public_key,
                private_key: request.private_key,
                verifying_key: request.verifying_key,
                self_nonce_commitment: &commitments,
                statechain_commitments: request.statechain_commitments,
                adaptor: request.adaptor,
            },
            &signing_nonces,
        )?;

        Ok(CommittedFrostShare {
            commitments,
            signature_share,
        })
    }

    async fn sign_frost<'a>(
        &self,
        request: SignFrostRequest<'a>,
    ) -> Result<SignatureShare, SignerError> {
        tracing::trace!("default_signer::sign_frost");

        // Taken before anything else that can fail, so a caller cannot trip a
        // later step and retry the nonce.
        let signing_nonces = self.nonces.take(request.self_nonce_commitment)?;

        self.frost_share(request, &signing_nonces)
    }
}

impl SecretSource {
    fn to_secret_key(&self, signer: &DefaultSigner) -> Result<SecretKey, SignerError> {
        match self {
            SecretSource::Derived(path) => signer.derive_at(path),
            SecretSource::Encrypted(ciphertext) => {
                signer.decrypt_private_key_ecies(ciphertext.as_slice())
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
