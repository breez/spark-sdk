use crate::error::SignerError;
#[cfg(test)]
use crate::signer::external_types::derivation_path_to_string;
use crate::signer::external_types::{
    EcdsaSignatureBytes, HashedMessageBytes, MessageBytes, PublicKeyBytes,
    RecoverableEcdsaSignatureBytes, SchnorrSignatureBytes, string_to_derivation_path,
};
use crate::signer::{
    BreezSigner, EciesSigner, ExternalBreezSigner, HmacSigner, breez::BreezSignerImpl,
};
use crate::{Network, SdkError, Seed};

/// Derives the identity master Xpriv (the `BreezSigner` derivation root) from a
/// mnemonic seed. Key derivation lives in the Spark layer; the SDK-layer
/// `BreezSigner` just consumes the resulting master.
fn identity_master_key(
    seed: &Seed,
    network: Network,
    account_number: Option<u32>,
) -> Result<bitcoin::bip32::Xpriv, SdkError> {
    let seed_bytes = seed.to_bytes()?;
    spark_wallet::identity_master_key(&seed_bytes, network.into(), account_number)
        .map_err(|e| SdkError::Generic(e.to_string()))
}

/// Default implementation of `ExternalBreezSigner` that uses the internal `BreezSignerImpl`.
///
/// This provides a reference implementation and allows users to easily create a signer
/// from a mnemonic without implementing the trait themselves.
pub struct DefaultExternalSigner {
    inner: BreezSignerImpl,
}

impl DefaultExternalSigner {
    /// Creates a new `DefaultExternalSigner` from a mnemonic.
    ///
    /// # Arguments
    /// * `mnemonic` - BIP39 mnemonic phrase (12 or 24 words)
    /// * `passphrase` - Optional passphrase for the mnemonic
    /// * `network` - Network to use (Mainnet, Signet, or Regtest)
    /// * `account_number` - Optional account number for key derivation
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub fn new(
        mnemonic: String,
        passphrase: Option<String>,
        network: Network,
        account_number: Option<u32>,
    ) -> Result<Self, SdkError> {
        let seed = Seed::Mnemonic {
            mnemonic,
            passphrase,
        };
        let master = identity_master_key(&seed, network, account_number)?;
        let inner = BreezSignerImpl::new(master);
        Ok(Self { inner })
    }
}

#[macros::async_trait]
impl ExternalBreezSigner for DefaultExternalSigner {
    async fn derive_public_key(&self, path: String) -> Result<PublicKeyBytes, SignerError> {
        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        let pk = self
            .inner
            .derive_public_key(&derivation_path)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        Ok(PublicKeyBytes::from_public_key(&pk))
    }

    async fn sign_ecdsa(
        &self,
        message: MessageBytes,
        path: String,
    ) -> Result<EcdsaSignatureBytes, SignerError> {
        use bitcoin::secp256k1::Message;

        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        let digest = message
            .to_digest()
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        let msg = Message::from_digest(digest);
        let sig = self
            .inner
            .sign_ecdsa(msg, &derivation_path)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        Ok(EcdsaSignatureBytes::from_signature(&sig))
    }

    async fn sign_ecdsa_recoverable(
        &self,
        message: MessageBytes,
        path: String,
    ) -> Result<RecoverableEcdsaSignatureBytes, SignerError> {
        use bitcoin::secp256k1::Message;

        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        let digest = message
            .to_digest()
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        let msg = Message::from_digest(digest);
        let sig = self
            .inner
            .sign_ecdsa_recoverable(msg, &derivation_path)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))?;

        // Serialize the recoverable signature: recovery_id (31 + id) + 64-byte signature
        let (recovery_id, sig_bytes) = sig.serialize_compact();
        let mut bytes =
            vec![
                31u8.saturating_add(
                    u8::try_from(recovery_id.to_i32())
                        .map_err(|e| SignerError::Generic(e.to_string()))?,
                ),
            ];
        bytes.extend_from_slice(&sig_bytes);
        Ok(RecoverableEcdsaSignatureBytes::new(bytes))
    }

    async fn encrypt_ecies(&self, message: Vec<u8>, path: String) -> Result<Vec<u8>, SignerError> {
        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        self.inner
            .encrypt_ecies(&message, &derivation_path)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))
    }

    async fn decrypt_ecies(&self, message: Vec<u8>, path: String) -> Result<Vec<u8>, SignerError> {
        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        self.inner
            .decrypt_ecies(&message, &derivation_path)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))
    }

    async fn sign_hash_schnorr(
        &self,
        hash: Vec<u8>,
        path: String,
    ) -> Result<SchnorrSignatureBytes, SignerError> {
        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        let sig = self
            .inner
            .sign_hash_schnorr(&hash, &derivation_path)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        Ok(SchnorrSignatureBytes::from_signature(&sig))
    }

    async fn hmac_sha256(
        &self,
        message: Vec<u8>,
        path: String,
    ) -> Result<HashedMessageBytes, SignerError> {
        let derivation_path =
            string_to_derivation_path(&path).map_err(|e| SignerError::Generic(e.to_string()))?;
        let sig = self
            .inner
            .hmac_sha256(&derivation_path, &message)
            .await
            .map_err(|e| SignerError::Generic(e.to_string()))?;
        Ok(HashedMessageBytes::from_hmac(&sig))
    }
}

#[cfg(test)]
mod tests;
