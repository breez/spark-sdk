use secp256k1::{Secp256k1, SecretKey};

use super::*;

/// Round-trip: anything encrypted with a pubkey decrypts with the matching privkey.
#[test]
fn test_round_trip() {
    let secp = Secp256k1::new();
    let sk = SecretKey::new(&mut OsRng);
    let pk = PublicKey::from_secret_key(&secp, &sk);

    let msg = b"hello world";
    let ct = encrypt(&pk.serialize_uncompressed(), msg).unwrap();
    let pt = decrypt(&sk.secret_bytes(), &ct).unwrap();

    assert_eq!(pt, msg);
}

/// Both compressed (33 B) and uncompressed (65 B) receiver pubkey encodings are accepted.
#[test]
fn test_compressed_and_uncompressed_pubkey() {
    let secp = Secp256k1::new();
    let sk = SecretKey::new(&mut OsRng);
    let pk = PublicKey::from_secret_key(&secp, &sk);
    let sk_bytes = sk.secret_bytes();

    let msg = b"key encoding test";

    let ct_uncompressed = encrypt(&pk.serialize_uncompressed(), msg).unwrap();
    assert_eq!(decrypt(&sk_bytes, &ct_uncompressed).unwrap(), msg);

    let ct_compressed = encrypt(&pk.serialize(), msg).unwrap();
    assert_eq!(decrypt(&sk_bytes, &ct_compressed).unwrap(), msg);
}

/// Known-vector from the ecies 0.2.x crate test suite (secp256k1, pure/aes-rust feature,
/// default config: uncompressed ephemeral key, 16-byte nonce, no short-nonce, no xchacha20).
/// Source: <https://github.com/ecies/rs/blob/947eeb682558667a35a8a7ffb70f5c58c390e8a0/src/elliptic/secp256k1.rs#L117>
#[test]
fn test_known_vector_compatibility() {
    let sk_hex = "e520872701d9ec44dbac2eab85512ad14ad0c42e01de56d7b528abd8524fcb47";
    let ct_hex = concat!(
        "047be1885aeb48d4d4db0c992996725d3264784fef88c5b60782f8d0f940c21",
        "3227fc3f904f846d5ec3d0fba6653754501e8ebadc421aa3892a20fef33cff0",
        "206047058a4cfb4efbeae96b2d019b4ab2edce33328748a0d008a69c8f5816b",
        "72d45bd9b5a41bb6ea0127ab23057ec6fcd"
    );

    let sk = hex::decode(sk_hex).unwrap();
    let ct = hex::decode(ct_hex).unwrap();

    let plaintext = decrypt(&sk, &ct).unwrap();
    assert_eq!(plaintext, "hello world🌍".as_bytes());
}

/// Decryption with the wrong private key must fail (GCM tag rejects it).
#[test]
fn test_wrong_key_fails() {
    let secp = Secp256k1::new();
    let sk = SecretKey::new(&mut OsRng);
    let pk = PublicKey::from_secret_key(&secp, &sk);
    let other_sk = SecretKey::new(&mut OsRng);

    let ct = encrypt(&pk.serialize_uncompressed(), b"secret").unwrap();
    let result = decrypt(&other_sk.secret_bytes(), &ct);

    assert!(matches!(result, Err(Error::InvalidMessage)));
}

/// Ciphertexts shorter than OVERHEAD bytes must be rejected immediately.
#[test]
fn test_truncated_ciphertext_fails() {
    assert!(matches!(
        decrypt(&[1u8; 32], &[]),
        Err(Error::InvalidMessage)
    ));
    assert!(matches!(
        decrypt(&[1u8; 32], &[0u8; OVERHEAD - 1]),
        Err(Error::InvalidMessage)
    ));
}
