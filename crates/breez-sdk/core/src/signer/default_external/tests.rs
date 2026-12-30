use super::*;
use bitcoin::bip32::DerivationPath;
use bitcoin::hashes::Hash;
use std::str::FromStr;

fn create_test_signer() -> (DefaultExternalSigner, BreezSignerImpl) {
    let mnemonic = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".to_string();
    let network = Network::Regtest;
    let account_number = Some(0);

    let external = DefaultExternalSigner::new(mnemonic.clone(), None, network, account_number)
        .expect("Failed to create DefaultExternalSigner");

    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };
    let master = identity_master_key(&seed, network, account_number)
        .expect("Failed to derive identity master key");
    let internal = BreezSignerImpl::new(master);

    (external, internal)
}

#[macros::async_test_all]
async fn test_derive_public_key() {
    let (external, internal) = create_test_signer();

    let path = DerivationPath::from_str("m/0'/0'/0'").unwrap();
    let path_str = derivation_path_to_string(&path);

    let external_pk = external.derive_public_key(path_str).await.unwrap();
    let internal_pk = internal.derive_public_key(&path).await.unwrap();

    assert_eq!(
        external_pk.to_public_key().unwrap(),
        internal_pk,
        "Derived public keys should match"
    );
}

#[macros::async_test_all]
async fn test_sign_ecdsa() {
    use bitcoin::secp256k1::Message;

    let (external, internal) = create_test_signer();

    let message = b"test message";
    let path = DerivationPath::from_str("m/0'/0'/0'").unwrap();
    let path_str = derivation_path_to_string(&path);

    // Hash the message first (as required by the new API)
    let hash = bitcoin::hashes::sha256::Hash::hash(message);
    let msg_bytes = MessageBytes::new(hash.to_byte_array().to_vec());
    let msg = Message::from_digest(hash.to_byte_array());

    let external_sig = external.sign_ecdsa(msg_bytes, path_str).await.unwrap();
    let internal_sig = internal.sign_ecdsa(msg, &path).await.unwrap();

    assert_eq!(
        external_sig.to_signature().unwrap(),
        internal_sig,
        "ECDSA signatures should match"
    );
}

#[macros::async_test_all]
async fn test_sign_ecdsa_recoverable() {
    use bitcoin::secp256k1::Message;

    let (external, internal) = create_test_signer();

    let message = b"test message";
    let path = DerivationPath::from_str("m/0'/0'/0'").unwrap();
    let path_str = derivation_path_to_string(&path);

    // Double-hash the message (as it was done internally before)
    let hash =
        bitcoin::hashes::sha256::Hash::hash(bitcoin::hashes::sha256::Hash::hash(message).as_ref());
    let msg_bytes = MessageBytes::new(hash.to_byte_array().to_vec());
    let msg = Message::from_digest(hash.to_byte_array());

    let external_sig = external
        .sign_ecdsa_recoverable(msg_bytes, path_str)
        .await
        .unwrap();
    let internal_sig = internal.sign_ecdsa_recoverable(msg, &path).await.unwrap();

    // Serialize internal signature for comparison
    let (recovery_id, sig_bytes) = internal_sig.serialize_compact();
    let mut internal_bytes = vec![31u8.saturating_add(u8::try_from(recovery_id.to_i32()).unwrap())];
    internal_bytes.extend_from_slice(&sig_bytes);

    assert_eq!(
        external_sig.bytes, internal_bytes,
        "Recoverable ECDSA signatures should match"
    );
}

#[macros::async_test_all]
async fn test_encrypt_decrypt_ecies() {
    let (external, internal) = create_test_signer();

    let message = b"secret message";
    let path = DerivationPath::from_str("m/0'/0'/0'").unwrap();
    let path_str = derivation_path_to_string(&path);

    // Test encryption
    let external_encrypted = external
        .encrypt_ecies(message.to_vec(), path_str.clone())
        .await
        .unwrap();
    let internal_encrypted = internal.encrypt_ecies(message, &path).await.unwrap();

    // Both should be able to decrypt
    let external_decrypted = external
        .decrypt_ecies(external_encrypted.clone(), path_str.clone())
        .await
        .unwrap();
    let internal_decrypted = internal
        .decrypt_ecies(&internal_encrypted, &path)
        .await
        .unwrap();

    assert_eq!(
        external_decrypted, message,
        "External decrypt should recover original message"
    );
    assert_eq!(
        internal_decrypted, message,
        "Internal decrypt should recover original message"
    );
}

#[macros::async_test_all]
async fn test_sign_hash_schnorr() {
    use bitcoin::secp256k1::{Message, XOnlyPublicKey};

    let (external, internal) = create_test_signer();

    let hash = bitcoin::hashes::sha256::Hash::hash(b"test")
        .to_byte_array()
        .to_vec();
    let path = DerivationPath::from_str("m/0'/0'/0'").unwrap();
    let path_str = derivation_path_to_string(&path);

    // Get the public key for this derivation path
    let pubkey = internal.derive_public_key(&path).await.unwrap();
    let x_only_pubkey = XOnlyPublicKey::from(pubkey);

    // Sign with both signers
    let external_sig = external
        .sign_hash_schnorr(hash.clone(), path_str)
        .await
        .unwrap();
    let internal_sig = internal.sign_hash_schnorr(&hash, &path).await.unwrap();

    // Schnorr signatures use random nonces, so they won't be identical
    // but both should be valid signatures over the same message with the same key
    let external_schnorr = external_sig.to_signature().unwrap();

    // Verify both signatures are valid
    let message = Message::from_digest_slice(&hash).unwrap();
    let secp = bitcoin::secp256k1::Secp256k1::verification_only();

    secp.verify_schnorr(&external_schnorr, &message, &x_only_pubkey)
        .expect("External signature should be valid");
    secp.verify_schnorr(&internal_sig, &message, &x_only_pubkey)
        .expect("Internal signature should be valid");

    assert_eq!(
        external_sig.bytes.len(),
        64,
        "Schnorr signature should be 64 bytes"
    );
}
