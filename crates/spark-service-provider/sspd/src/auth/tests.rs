use super::*;
use bitcoin::secp256k1::{Keypair, Secp256k1, SecretKey};

const NOW: i64 = 1_786_974_052;

fn keypair() -> (SecretKey, PublicKey) {
    let secp = Secp256k1::new();
    let sk = SecretKey::from_slice(&[0x11; 32]).unwrap();
    (sk, sk.public_key(&secp))
}

/// Signs as the SDK client does.
fn sign(protected_challenge: &str, sk: &SecretKey) -> String {
    let bytes = B64.decode(protected_challenge).unwrap();
    let digest = sha256::Hash::hash(&bytes).to_byte_array();
    let secp = Secp256k1::new();
    let sig = secp.sign_ecdsa(&Message::from_digest(digest), sk);
    B64.encode(sig.serialize_der())
}

#[test]
fn round_trips_a_valid_handshake() {
    let auth = AuthService::from_seed(b"seed");
    let (sk, pk) = keypair();
    let pk_hex = hex::encode(pk.serialize());

    let challenge = auth.issue_challenge(&pk_hex, NOW).unwrap();
    let signature = sign(&challenge, &sk);
    let (token, valid_until) = auth
        .verify_challenge(&challenge, &signature, &pk_hex, NOW)
        .unwrap();
    assert_eq!(valid_until, NOW + SESSION_TTL_SECS);
    assert_eq!(auth.validate_session(&token, NOW).unwrap(), pk);
}

#[test]
fn rejects_a_challenge_from_another_server() {
    let issuer = AuthService::from_seed(b"issuer-seed");
    let verifier = AuthService::from_seed(b"other-seed");
    let (sk, pk) = keypair();
    let pk_hex = hex::encode(pk.serialize());

    let challenge = issuer.issue_challenge(&pk_hex, NOW).unwrap();
    let signature = sign(&challenge, &sk);
    assert_eq!(
        verifier.verify_challenge(&challenge, &signature, &pk_hex, NOW),
        Err(AuthError::BadChallengeHmac)
    );
}

#[test]
fn rejects_an_expired_challenge() {
    let auth = AuthService::from_seed(b"seed");
    let (sk, pk) = keypair();
    let pk_hex = hex::encode(pk.serialize());

    let challenge = auth.issue_challenge(&pk_hex, NOW).unwrap();
    let signature = sign(&challenge, &sk);
    assert_eq!(
        auth.verify_challenge(
            &challenge,
            &signature,
            &pk_hex,
            NOW + CHALLENGE_TTL_SECS + 1
        ),
        Err(AuthError::ChallengeExpired)
    );
}

#[test]
fn rejects_a_signature_by_the_wrong_key() {
    let auth = AuthService::from_seed(b"seed");
    let (_sk, pk) = keypair();
    let pk_hex = hex::encode(pk.serialize());
    let wrong_sk = SecretKey::from_slice(&[0x22; 32]).unwrap();

    let challenge = auth.issue_challenge(&pk_hex, NOW).unwrap();
    let signature = sign(&challenge, &wrong_sk);
    assert_eq!(
        auth.verify_challenge(&challenge, &signature, &pk_hex, NOW),
        Err(AuthError::BadSignature)
    );
}

#[test]
fn rejects_verifying_under_a_different_identity_than_the_challenge() {
    let auth = AuthService::from_seed(b"seed");
    let (sk, pk) = keypair();
    let pk_hex = hex::encode(pk.serialize());
    let other = Keypair::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(&[0x33; 32]).unwrap(),
    );
    let other_hex = hex::encode(other.public_key().serialize());

    let challenge = auth.issue_challenge(&pk_hex, NOW).unwrap();
    let signature = sign(&challenge, &sk);
    assert_eq!(
        auth.verify_challenge(&challenge, &signature, &other_hex, NOW),
        Err(AuthError::PublicKeyMismatch)
    );
}

#[test]
fn rejects_a_tampered_or_expired_session() {
    let auth = AuthService::from_seed(b"seed");
    let (sk, pk) = keypair();
    let pk_hex = hex::encode(pk.serialize());
    let challenge = auth.issue_challenge(&pk_hex, NOW).unwrap();
    let (token, _) = auth
        .verify_challenge(&challenge, &sign(&challenge, &sk), &pk_hex, NOW)
        .unwrap();

    assert_eq!(
        auth.validate_session(&token, NOW + SESSION_TTL_SECS + 1),
        Err(AuthError::SessionExpired)
    );
    let mut raw = B64.decode(&token).unwrap();
    *raw.last_mut().unwrap() ^= 0x01;
    assert_eq!(
        auth.validate_session(&B64.encode(raw), NOW),
        Err(AuthError::BadSession)
    );
}
