/// Inline ECIES implementation compatible with the `ecies` 0.2.x crate (pure / aes-rust feature,
/// default configuration: uncompressed ephemeral key, uncompressed HKDF points, 16-byte nonce).
///
/// Wire format:
///   `ephemeral_pk` (65 B, uncompressed) || nonce (16 B) || GCM-tag (16 B) || ciphertext
///
/// KDF: HKDF-SHA256, IKM = `sender_pk_uncompressed` (65 B) || `ecdh_point_uncompressed` (65 B),
///      salt = none, info = empty → 32-byte AES-256 key.
use aes_gcm::{
    AesGcm, Key, KeyInit,
    aead::{AeadInPlace, consts::U16, generic_array::GenericArray},
    aes::Aes256,
};
use hkdf::Hkdf;
use rand::{RngCore, rngs::OsRng};
use secp256k1::{PublicKey, Secp256k1, SecretKey, ecdh::shared_secret_point};
use sha2::Sha256;
use thiserror::Error;

/// AES-256-GCM with 16-byte nonce (matches ecies default, distinct from the standard 12-byte one).
type Cipher = AesGcm<Aes256, U16>;
type Nonce = GenericArray<u8, U16>;

const UNCOMPRESSED_PK_SIZE: usize = 65;
const NONCE_SIZE: usize = 16;
const TAG_SIZE: usize = 16;
const OVERHEAD: usize = UNCOMPRESSED_PK_SIZE + NONCE_SIZE + TAG_SIZE;

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid public key")]
    InvalidPublicKey,
    #[error("invalid message")]
    InvalidMessage,
    #[error("HKDF key derivation failed")]
    KdfFailed,
}

/// Encrypt `msg` for `receiver_pub_bytes` (compressed 33 B or uncompressed 65 B SEC1 pubkey).
pub fn encrypt(receiver_pub_bytes: &[u8], msg: &[u8]) -> Result<Vec<u8>, Error> {
    let secp = Secp256k1::new();
    let receiver_pubkey =
        PublicKey::from_slice(receiver_pub_bytes).map_err(|_| Error::InvalidPublicKey)?;

    let ephemeral_seckey = SecretKey::new(&mut OsRng);
    let ephemeral_pubkey = PublicKey::from_secret_key(&secp, &ephemeral_seckey);

    let sym_key = derive_sym_key(&ephemeral_pubkey, &ephemeral_seckey, &receiver_pubkey)?;

    let mut nonce_bytes = [0u8; NONCE_SIZE];
    OsRng.fill_bytes(&mut nonce_bytes);

    let cipher = Cipher::new(Key::<Cipher>::from_slice(&sym_key));
    let mut ciphertext = msg.to_vec();
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(&nonce_bytes), b"", &mut ciphertext)
        .map_err(|_| Error::InvalidMessage)?;

    let mut out = Vec::with_capacity(OVERHEAD.saturating_add(msg.len()));
    out.extend_from_slice(&ephemeral_pubkey.serialize_uncompressed());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(tag.as_slice());
    out.extend_from_slice(&ciphertext);

    Ok(out)
}

/// Decrypt `msg` using the 32-byte raw secret key `receiver_sec_bytes`.
pub fn decrypt(receiver_sec_bytes: &[u8], msg: &[u8]) -> Result<Vec<u8>, Error> {
    let (ephemeral_pk, rest) = msg
        .split_at_checked(UNCOMPRESSED_PK_SIZE)
        .ok_or(Error::InvalidMessage)?;
    let (nonce, rest) = rest
        .split_at_checked(NONCE_SIZE)
        .ok_or(Error::InvalidMessage)?;
    let (tag, ciphertext) = rest
        .split_at_checked(TAG_SIZE)
        .ok_or(Error::InvalidMessage)?;

    let receiver_sk =
        SecretKey::from_slice(receiver_sec_bytes).map_err(|_| Error::InvalidMessage)?;
    let ephemeral_pk = PublicKey::from_slice(ephemeral_pk).map_err(|_| Error::InvalidPublicKey)?;

    let sym_key = derive_sym_key(&ephemeral_pk, &receiver_sk, &ephemeral_pk)?;

    let nonce = Nonce::from_slice(nonce);
    let tag = GenericArray::<u8, U16>::from_slice(tag);
    let mut plaintext = ciphertext.to_vec();

    let cipher = Cipher::new(Key::<Cipher>::from_slice(&sym_key));
    cipher
        .decrypt_in_place_detached(nonce, b"", &mut plaintext, tag)
        .map_err(|_| Error::InvalidMessage)?;

    Ok(plaintext)
}

/// ECDH + HKDF-SHA256 key derivation.
///
/// `shared_secret_point` returns the raw (x, y) coordinates of the Diffie-Hellman point as
/// `[u8; 64]`. We prepend `0x04` to form the standard 65-byte uncompressed SEC1 encoding before
/// feeding it into the KDF, matching the wire format produced by the `ecies` 0.2.x crate.
///
/// - `sender_pk`:  the ephemeral public key (always)
/// - `scalar_sk`:  the private key performing the ECDH multiply
/// - `ecdh_pk`:    the public key being multiplied (receiver pk on encrypt, ephemeral pk on decrypt)
fn derive_sym_key(
    sender_pk: &PublicKey,
    scalar_sk: &SecretKey,
    ecdh_pk: &PublicKey,
) -> Result<[u8; 32], Error> {
    // Returns raw x || y (64 bytes) with no hashing — identity callback inside the C library.
    let xy = shared_secret_point(ecdh_pk, scalar_sk);

    let sender_bytes = sender_pk.serialize_uncompressed(); // 65 B: 0x04 || x || y

    let mut ikm = [0u8; 130]; // 65 + 65
    ikm[..65].copy_from_slice(&sender_bytes);
    ikm[65] = 0x04; // uncompressed point prefix for the shared point
    ikm[66..].copy_from_slice(&xy);

    let h = Hkdf::<Sha256>::new(None, &ikm);
    let mut out = [0u8; 32];
    h.expand(&[], &mut out).map_err(|_| Error::KdfFailed)?;
    Ok(out)
}

#[cfg(test)]
mod tests;
