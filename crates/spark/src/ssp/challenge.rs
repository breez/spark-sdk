//! Validation of the SSP authentication challenge before it is signed.
//!
//! The SSP verifies its own HMAC over the challenge it issued, so the client
//! signs those bytes verbatim instead of re-encoding them from a decoded
//! message. That makes the challenge server-chosen input to the identity key,
//! accepted here only as an `ssp_authn.ProtectedChallenge` naming this wallet.
//!
//! How recent the challenge is stays the SSP's to enforce, since it expires its
//! own challenges: checking it against the local clock would reject nothing a
//! hostile server cannot sidestep by sending the current time, and would lock
//! out a device whose clock is unset.

use bitcoin::secp256k1::PublicKey;
use prost::Message;
use thiserror::Error;

use super::ssp_authn::ProtectedChallenge;

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ChallengeError {
    #[error("malformed challenge: {0}")]
    Malformed(&'static str),

    #[error("challenge has no {0}")]
    Missing(&'static str),

    #[error("challenge is issued to another public key")]
    PublicKeyMismatch,
}

/// Accepts `bytes` as a challenge issued to `identity_public_key`, or explains
/// why it is not one. `bytes` are the decoded `protected_challenge`, exactly as
/// they will be signed.
pub(crate) fn validate(
    bytes: &[u8],
    identity_public_key: &PublicKey,
) -> Result<(), ChallengeError> {
    let protected = ProtectedChallenge::decode(bytes)
        .map_err(|_| ChallengeError::Malformed("not a protobuf message"))?;
    let challenge = protected
        .challenge
        .ok_or(ChallengeError::Missing("challenge"))?;
    if challenge.public_key.is_empty() {
        return Err(ChallengeError::Missing("public key"));
    }

    // Parsed and compared as a key rather than as bytes, so either encoding
    // verifies.
    let public_key = PublicKey::from_slice(&challenge.public_key)
        .map_err(|_| ChallengeError::Malformed("public key"))?;
    if public_key != *identity_public_key {
        return Err(ChallengeError::PublicKeyMismatch);
    }

    Ok(())
}

#[cfg(test)]
mod tests;
