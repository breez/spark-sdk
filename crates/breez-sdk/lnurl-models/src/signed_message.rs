//! Canonical messages the identity key signs to authorize an LNURL server
//! request. Shared by the server and every client so both sides build the
//! exact same bytes.
//!
//! A message names the version, the route, the domain it applies to, and the
//! request it authorizes, joined by LF. Field order is fixed and messages are
//! only ever compared, never parsed, so the sole hazard is two different field
//! tuples building identical bytes. LF makes that structural: HTTP forbids LF
//! in a header value so no resolved domain can carry one,
//! `USERNAME_VALIDATION_REGEX` excludes it, hashes and pubkeys are hex,
//! timestamps are digits, and the one free-form field (the description) enters
//! hashed, or as an empty field when a request has none.
//!
//! The `golden_vectors` test below is the byte-level spec a third-party client
//! implements against: it is machine-checked, so unlike prose it cannot drift
//! from what the server verifies.
//!
//! A signature covers the whole message, so it authorizes one request on one
//! domain and nothing else. [`RESERVED_NAMESPACE`] keeps these messages to
//! themselves.

use sha2::{Digest, Sha256};

/// Namespace every message in this module begins with, reserved for the LNURL
/// server across all versions.
///
/// The SDK's public message-signing API refuses it, so these messages stay the
/// SDK's own to produce.
pub const RESERVED_NAMESPACE: &str = "breez-lnurl:";

/// First field of every message: the namespace and the version, so an unknown
/// version is rejected outright rather than falling through to an older
/// interpretation.
const VERSION: &str = "breez-lnurl:v2";

/// Field separator. See the module docs for why it is LF.
const SEPARATOR: char = '\n';

/// How far a message's `timestamp` may sit from the verifier's clock, in either
/// direction.
///
/// Lives here, with the builders whose output it bounds, because the two sides
/// have to agree: the server refuses a message outside this window, and a
/// client that applies a wider one just sends requests that are rejected. It
/// also sets how long the server retains the claim over a spent message, which
/// is what lets a timestamped statement be forgotten at all, so widening it
/// widens retention by the same amount.
pub const VALIDITY_SECS: u64 = 600;

/// `sha256` hex of the exact description bytes the server stores.
///
/// The description is never trimmed or normalized on either side, so the two
/// cannot start now without every signature over it failing to verify.
#[must_use]
pub fn description_hash(description: &str) -> String {
    let digest = Sha256::digest(description.as_bytes());
    let mut hex = String::with_capacity(digest.len().saturating_mul(2));
    for byte in digest {
        // Lowercase hex, two digits per byte.
        hex.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        hex.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    hex
}

/// The description field of a message: the hash of the description, or empty
/// when the request has none. A hash is never empty, so the server never takes
/// a signature made without a description for one over an empty description.
fn description_field(description: Option<&str>) -> String {
    description.map(description_hash).unwrap_or_default()
}

fn join(fields: &[&str]) -> String {
    fields.join(&SEPARATOR.to_string())
}

/// `POST /lnurlpay/{pubkey}`: claim `username` on `domain`.
#[must_use]
pub fn register(domain: &str, username: &str, description: Option<&str>, timestamp: u64) -> String {
    join(&[
        VERSION,
        "register",
        domain,
        username,
        &description_field(description),
        &timestamp.to_string(),
    ])
}

/// `DELETE /lnurlpay/{pubkey}`: give up `username` on `domain`.
#[must_use]
pub fn unregister(domain: &str, username: &str, timestamp: u64) -> String {
    join(&[
        VERSION,
        "unregister",
        domain,
        username,
        &timestamp.to_string(),
    ])
}

/// `POST /lnurlpay/{pubkey}/recover`: read back the address `pubkey` holds on
/// `domain`.
#[must_use]
pub fn recover(domain: &str, pubkey: &str, timestamp: u64) -> String {
    join(&[VERSION, "recover", domain, pubkey, &timestamp.to_string()])
}

/// `POST /lnurlpay/{pubkey}/available`: ask whether `pubkey` may register
/// `username` on `domain`.
///
/// Names the pubkey because the answer is its own: a name held for the pubkey
/// that gave it up is available to that pubkey and to no one else. The
/// unsigned route answers for nobody and calls every held name unavailable.
#[must_use]
pub fn available(domain: &str, pubkey: &str, username: &str, timestamp: u64) -> String {
    join(&[
        VERSION,
        "available",
        domain,
        pubkey,
        username,
        &timestamp.to_string(),
    ])
}

/// `GET /lnurlpay/{pubkey}/metadata`: read `pubkey`'s payment metadata.
///
/// Commits to no pagination parameter: binding them would couple client
/// formatting to server re-serialization, and paging only ever selects among
/// the caller's own rows.
#[must_use]
pub fn metadata(domain: &str, pubkey: &str, timestamp: u64) -> String {
    join(&[VERSION, "metadata", domain, pubkey, &timestamp.to_string()])
}

/// `POST /lnurlpay/{to_pubkey}/transfer`, signed by the current owner A.
///
/// Does not commit to the description: A is handing the username over, so the
/// `text/plain` metadata payers see afterwards is the transferee's to choose.
#[must_use]
pub fn transfer_from(
    domain: &str,
    username: &str,
    from_pubkey: &str,
    to_pubkey: &str,
    timestamp: u64,
) -> String {
    join(&[
        VERSION,
        "transfer-from",
        domain,
        username,
        from_pubkey,
        to_pubkey,
        &timestamp.to_string(),
    ])
}

/// `POST /lnurlpay/{to_pubkey}/transfer`, signed by the transferee B.
///
/// The role tag distinguishes the two signatures, so neither stands in for the
/// other, and B commits to the description because B is the one choosing it.
#[must_use]
pub fn transfer_to(
    domain: &str,
    username: &str,
    from_pubkey: &str,
    to_pubkey: &str,
    description: Option<&str>,
    timestamp: u64,
) -> String {
    join(&[
        VERSION,
        "transfer-to",
        domain,
        username,
        from_pubkey,
        to_pubkey,
        &description_field(description),
        &timestamp.to_string(),
    ])
}

#[cfg(test)]
mod tests;
