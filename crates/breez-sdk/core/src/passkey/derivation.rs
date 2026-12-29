use super::error::PasskeyError;
use super::nostr::keypair;
use base64::{Engine, engine::general_purpose::STANDARD};
use bitcoin::{
    Network,
    bip32::{DerivationPath, Xpriv},
    hashes::{Hash, sha256},
    secp256k1::{Keypair, Secp256k1, SecretKey},
};

/// The magic salt for deriving the account master.
///
/// This is the hex-encoded ASCII string "NYOASTRTSAOYN", used as a domain separator
/// to derive the Nostr identity keypair. The account master is produced by
/// `PRF(passkey, ACCOUNT_MASTER_SALT)` and then used for BIP32 derivation of the
/// Nostr signing key at [`NOSTR_SALT_DERIVATION_PATH`].
pub const ACCOUNT_MASTER_SALT: &str = "4e594f415354525453414f594e";

/// Nostr derivation path for salt storage identity.
/// Uses account 55 which is dedicated to salt storage per the seedless-restore spec.
const NOSTR_SALT_DERIVATION_PATH: &str = "m/44'/1237'/55'/0/0";

/// Derives the Nostr keypair for salt storage from the account master.
///
/// The account master (32 bytes from PRF) is used as the seed for BIP32 derivation.
/// The Nostr key is derived at path `m/44'/1237'/55'/0/0` (account 55).
///
/// # Arguments
/// * `account_master` - The 32-byte PRF output from the magic salt
///
/// # Returns
/// * `Ok(Keypair)` - The Nostr keypair for signing salt events
/// * `Err(PasskeyError)` - If derivation fails
pub fn derive_nostr_keypair(account_master: &[u8]) -> Result<Keypair, PasskeyError> {
    if account_master.len() != 32 {
        return Err(PasskeyError::InvalidPrfOutput(format!(
            "Account master must be 32 bytes, got {}",
            account_master.len()
        )));
    }

    let secp = Secp256k1::new();

    // Use account_master as seed for BIP32 master key
    let master = Xpriv::new_master(Network::Bitcoin, account_master)?;

    // Derive at Nostr salt path: m/44'/1237'/55'/0/0
    let path: DerivationPath = NOSTR_SALT_DERIVATION_PATH
        .parse()
        .map_err(|e| PasskeyError::KeyDerivationError(format!("Invalid derivation path: {e}")))?;

    let derived = master.derive_priv(&secp, &path)?;

    Ok(keypair(&derived.private_key))
}

/// Derives a Nostr keypair for NIP-42 authentication from a Breez API key.
///
/// The derivation is: `sha256(base64_decode(api_key))` → 32-byte secret key → Nostr keypair.
/// This keypair is used to authenticate with the Breez relay via NIP-42.
///
/// # Arguments
/// * `api_key` - The Breez API key (base64 encoded)
///
/// # Returns
/// * `Ok(Keypair)` - The Nostr keypair for NIP-42 authentication
/// * `Err(PasskeyError)` - If the API key is invalid base64 or derivation fails
pub fn derive_nip42_keypair(api_key: &str) -> Result<Keypair, PasskeyError> {
    // 1. Base64 decode the API key
    let decoded = STANDARD
        .decode(api_key)
        .map_err(|e| PasskeyError::KeyDerivationError(format!("Invalid base64 API key: {e}")))?;

    // 2. SHA256 hash to get 32-byte secret key
    let hash = sha256::Hash::hash(&decoded);

    // 3. Create Nostr keypair from hash
    let secret_key = SecretKey::from_slice(hash.as_byte_array())
        .map_err(|e| PasskeyError::KeyDerivationError(e.to_string()))?;

    Ok(keypair(&secret_key))
}

/// Converts PRF output to a BIP39 mnemonic.
///
/// The first 16 bytes of the 32-byte PRF output are used as entropy for a 12-word mnemonic.
/// Truncation is safe because the PRF output is uniformly random (HMAC-SHA256),
/// so any 16-byte subset is itself uniformly distributed.
///
/// # Arguments
/// * `prf_output` - The 32-byte PRF output from the wallet salt
///
/// # Returns
/// * `Ok(String)` - The 12-word BIP39 mnemonic
/// * `Err(PasskeyError)` - If conversion fails
pub fn prf_to_mnemonic(prf_output: &[u8]) -> Result<String, PasskeyError> {
    let prf_output: &[u8; 32] = prf_output.try_into().map_err(|_| {
        PasskeyError::InvalidPrfOutput(format!(
            "PRF output must be 32 bytes, got {}",
            prf_output.len()
        ))
    })?;

    // Use first 16 bytes (128 bits) for a 12-word BIP39 mnemonic
    let mnemonic = bip39::Mnemonic::from_entropy(&prf_output[..16])?;
    Ok(mnemonic.to_string())
}

#[cfg(test)]
mod tests;
