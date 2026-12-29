use super::{account_master_key, default_account_number, identity_public_key};
use bitcoin::secp256k1::rand::thread_rng;
use bitcoin::secp256k1::{self, PublicKey, Secp256k1, SecretKey};
use macros::async_test_all;
use std::str::FromStr;

use crate::signer::{
    CommitAndSignFrostRequest, EncryptedSecret, NonceStore, SecretSource, SignFrostRequest, Signer,
    SignerError,
};
use crate::utils::verify_signature::verify_signature_ecdsa;
use crate::{Network, signer::default_signer::DefaultSigner};
use bitcoin::bip32::DerivationPath;
use frost_core::round1::Nonce;
use frost_secp256k1_tr::round1::{SigningCommitments, SigningNonces};
use std::sync::Arc;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

pub(crate) fn create_test_signer() -> DefaultSigner {
    let test_seed = [42u8; 32]; // Deterministic seed for testing
    DefaultSigner::new(&test_seed, Network::Regtest).expect("Failed to create test signer")
}

#[test]
fn signet_defaults_to_regtest_account() {
    let seed = [42; 32];
    for (network, account) in [
        (Network::Mainnet, 1),
        (Network::Testnet, 0),
        (Network::Regtest, 0),
        (Network::Signet, 0),
    ] {
        assert_eq!(default_account_number(network), account);
        assert_eq!(
            account_master_key(&seed, network, None).unwrap(),
            account_master_key(&seed, network, Some(account)).unwrap()
        );
    }
    let signet_key = identity_public_key(&seed, Network::Signet, None).unwrap();
    assert_eq!(
        signet_key,
        identity_public_key(&seed, Network::Regtest, None).unwrap()
    );
    assert_ne!(
        signet_key,
        identity_public_key(&seed, Network::Mainnet, None).unwrap()
    );
    // Pinning account 1 still recovers wallets created with the old default.
    assert_eq!(
        identity_public_key(&seed, Network::Signet, Some(1)).unwrap(),
        identity_public_key(&seed, Network::Mainnet, None).unwrap()
    );
}

/// Splitting a key and combining the parts gets the key back. A tree's node
/// keys are derived this way, so children that did not sum to their parent
/// would produce leaves the operators cannot co-sign for.
#[async_test_all]
async fn test_split_signing_key_children_sum_to_the_parent() {
    let signer = create_test_signer();
    let parent = SecretSource::Derived("m/0'".parse::<DerivationPath>().unwrap());
    let parent_pk = signer
        .public_key_from_secret(&parent)
        .await
        .expect("parent public key");

    for n in [2usize, 3, 8] {
        let children = signer
            .split_signing_key(&parent, n)
            .await
            .expect("split the parent key");
        assert_eq!(children.len(), n);

        let sources: Vec<SecretSource> =
            children.iter().map(|(source, _)| source.clone()).collect();
        let (_, combined_pk) = signer
            .combine_signing_keys(&sources)
            .await
            .expect("combine the children");
        assert_eq!(
            combined_pk, parent_pk,
            "{n} children must combine back to the parent they came from"
        );
    }
}

/// Every split is fresh, so the same parent never yields the same children
/// twice and one tree's keys say nothing about another's.
#[async_test_all]
async fn test_split_signing_key_is_not_deterministic() {
    let signer = create_test_signer();
    let parent = SecretSource::Derived("m/0'".parse::<DerivationPath>().unwrap());

    let first = signer
        .split_signing_key(&parent, 3)
        .await
        .expect("first split");
    let second = signer
        .split_signing_key(&parent, 3)
        .await
        .expect("second split");

    let first_pks: Vec<PublicKey> = first.iter().map(|(_, pk)| *pk).collect();
    let second_pks: Vec<PublicKey> = second.iter().map(|(_, pk)| *pk).collect();
    assert_ne!(first_pks, second_pks);
}

/// A split of fewer than two is not a split, and silently returning the
/// parent would hand the same key to two places.
#[async_test_all]
async fn test_split_signing_key_refuses_fewer_than_two() {
    let signer = create_test_signer();
    let parent = SecretSource::Derived("m/0'".parse::<DerivationPath>().unwrap());

    for n in [0usize, 1] {
        assert!(
            signer.split_signing_key(&parent, n).await.is_err(),
            "splitting into {n} must be refused"
        );
    }
}

#[async_test_all]
async fn test_clone_keeps_signing_after_original_is_dropped() {
    let signer = create_test_signer();
    let path = "m/0'".parse::<DerivationPath>().unwrap();
    let public_key = signer.derive_public_key(&path).await.unwrap();
    let clone = signer.clone();
    drop(signer);

    assert_eq!(clone.derive_public_key(&path).await.unwrap(), public_key);
}

#[async_test_all]
async fn test_sign_verify_signature_ecdsa_round_trip() {
    let signer = create_test_signer();
    let message = "test message";
    let signature = signer
        .sign_message_ecdsa(
            &"m/0'".parse::<DerivationPath>().unwrap(),
            message.as_bytes(),
        )
        .await
        .expect("Failed to sign message");

    verify_signature_ecdsa(
        &signer.secp,
        message,
        &signature,
        &signer
            .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
            .await
            .unwrap(),
    )
    .expect("Failed to verify signature");
}

#[async_test_all]
async fn test_verify_signature_ecdsa_invalid_signature() {
    let signer = create_test_signer();
    let signature = signer
        .sign_message_ecdsa(
            &"m/0'".parse::<DerivationPath>().unwrap(),
            "signed message".as_bytes(),
        )
        .await
        .expect("Failed to sign message");

    // Wrong message
    let result = verify_signature_ecdsa(
        &signer.secp,
        "another message",
        &signature,
        &signer
            .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
            .await
            .unwrap(),
    );
    assert!(result.is_err());
    assert!(matches!(result, Err(secp256k1::Error::IncorrectSignature)));

    // Wrong public key
    let result = verify_signature_ecdsa(
        &signer.secp,
        "signed message",
        &signature,
        &PublicKey::from_secret_key(&Secp256k1::new(), &SecretKey::new(&mut thread_rng())),
    );
    assert!(result.is_err());
    assert!(matches!(result, Err(secp256k1::Error::IncorrectSignature)));
}

#[async_test_all]
async fn test_encrypt_decrypt_private_key_ecies_round_trip() {
    let signer = create_test_signer();
    let secp = Secp256k1::new();
    let mut rng = thread_rng();

    // Generate a test private key to encrypt
    let test_private_key = SecretKey::new(&mut rng);

    // Get the signer's identity public key (receiver)
    let receiver_public_key = signer
        .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
        .await
        .expect("Failed to get identity public key");

    // Encrypt the private key
    let ciphertext = signer
        .encrypt_private_key_ecies(&test_private_key, &receiver_public_key)
        .expect("Failed to encrypt private key");

    // Verify ciphertext is not empty
    assert!(!ciphertext.is_empty());

    // Decrypt the private key
    let decrypted_private_key = signer
        .decrypt_private_key_ecies(&ciphertext)
        .expect("Failed to decrypt private key");

    // Verify the decrypted key matches the original
    assert_eq!(
        test_private_key.secret_bytes(),
        decrypted_private_key.secret_bytes()
    );

    // Verify the public keys match
    let original_public_key = test_private_key.public_key(&secp);
    let decrypted_public_key = decrypted_private_key.public_key(&secp);
    assert_eq!(original_public_key, decrypted_public_key);
}

#[async_test_all]
async fn test_subtract_secrets_success() {
    let signer = create_test_signer();
    let mut rng = thread_rng();

    // Generate two different private keys
    let key_a = SecretKey::new(&mut rng);
    let key_b = SecretKey::new(&mut rng);

    // Encrypt both keys using the signer's identity public key
    let identity_public_key = signer
        .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
        .await
        .expect("Failed to get identity public key");

    let encrypted_a = signer
        .encrypt_private_key_ecies(&key_a, &identity_public_key)
        .expect("Failed to encrypt key A");
    let encrypted_b = signer
        .encrypt_private_key_ecies(&key_b, &identity_public_key)
        .expect("Failed to encrypt key B");

    let source_a = SecretSource::new_encrypted(encrypted_a);
    let source_b = SecretSource::new_encrypted(encrypted_b);

    // Perform subtraction: A - B = C
    let result = signer
        .subtract_secrets(&source_a, &source_b)
        .await
        .expect("Failed to subtract private keys");

    // Verify result is encrypted
    assert!(matches!(result, SecretSource::Encrypted(_)));

    // Verify mathematical correctness: C + B should equal A
    let result_key = result
        .to_secret_key(&signer)
        .expect("Failed to decrypt result");
    let reconstructed_a = result_key
        .add_tweak(&key_b.into())
        .expect("Failed to add tweak");

    assert_eq!(key_a.secret_bytes(), reconstructed_a.secret_bytes());
}

#[async_test_all]
async fn test_subtract_secrets_same_key_error() {
    let signer = create_test_signer();
    let mut rng = thread_rng();

    // Generate a private key
    let key = SecretKey::new(&mut rng);

    // Encrypt the key using the signer's identity public key
    let identity_public_key = signer
        .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
        .await
        .expect("Failed to get identity public key");

    let encrypted_key = signer
        .encrypt_private_key_ecies(&key, &identity_public_key)
        .expect("Failed to encrypt key");

    let source = SecretSource::new_encrypted(encrypted_key);

    // Try to subtract the same key from itself
    let result = signer.subtract_secrets(&source, &source).await;

    // Should return an error
    assert!(result.is_err());
    if let Err(SignerError::Generic(msg)) = result {
        assert_eq!(msg, "Signing key and new signing key are the same");
    } else {
        panic!("Expected Generic error about same keys");
    }
}

#[async_test_all]
async fn test_encrypt_secret_for_receiver_success() {
    let signer = create_test_signer();
    let mut rng = thread_rng();

    // Generate a private key and encrypt it with identity key
    let private_key = SecretKey::new(&mut rng);
    let identity_public_key = signer
        .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
        .await
        .expect("Failed to get identity public key");

    let encrypted_private_key = signer
        .encrypt_private_key_ecies(&private_key, &identity_public_key)
        .expect("Failed to encrypt private key");

    // Generate receiver's key pair
    let receiver_private_key = SecretKey::new(&mut rng);
    let receiver_public_key = receiver_private_key.public_key(&signer.secp);

    // Encrypt for receiver
    let result = signer
        .encrypt_secret_for_receiver(
            &SecretSource::Encrypted(EncryptedSecret::new(encrypted_private_key)),
            &receiver_public_key,
        )
        .await
        .expect("Failed to encrypt for receiver");

    // Verify result is not empty
    assert!(!result.is_empty());

    // Verify receiver can decrypt it
    let decrypted = utils::ecies::decrypt(&receiver_private_key.secret_bytes(), &result)
        .expect("Failed to decrypt with receiver key");
    let decrypted_key = SecretKey::from_slice(&decrypted).expect("Failed to parse decrypted key");

    assert_eq!(private_key.secret_bytes(), decrypted_key.secret_bytes());
}

#[async_test_all]
async fn test_public_key_from_secret() {
    let signer = create_test_signer();
    let secp = Secp256k1::new();
    let mut rng = thread_rng();

    // Test with encrypted private key source
    let private_key = SecretKey::new(&mut rng);
    let expected_public_key = private_key.public_key(&secp);

    let identity_public_key = signer
        .derive_public_key(&"m/0'".parse::<DerivationPath>().unwrap())
        .await
        .expect("Failed to get identity public key");

    let encrypted_private_key = signer
        .encrypt_private_key_ecies(&private_key, &identity_public_key)
        .expect("Failed to encrypt private key");

    let encrypted_source = SecretSource::new_encrypted(encrypted_private_key);

    let result_public_key = signer
        .public_key_from_secret(&encrypted_source)
        .await
        .expect("Failed to get public key from encrypted source");

    assert_eq!(expected_public_key, result_public_key);

    // Test with derived private key source
    let path = DerivationPath::from_str("m/1'/0'").expect("Failed to parse path");
    let derived_source = SecretSource::Derived(path.clone());

    let result_public_key = signer
        .public_key_from_secret(&derived_source)
        .await
        .expect("Failed to get public key from derived source");

    // Verify it matches what derive_public_key returns for the same path
    let expected_public_key = signer
        .derive_public_key(&path)
        .await
        .expect("Failed to derive public key");

    assert_eq!(expected_public_key, result_public_key);
}

/// Builds a `sign_frost` request over `commitment` for the static-deposit
/// key, with no operator commitments (the signer's own share is all this
/// exercises).
fn frost_request<'a>(
    message: &'a [u8],
    public_key: &'a PublicKey,
    private_key: &'a SecretSource,
    commitment: &'a SigningCommitments,
) -> SignFrostRequest<'a> {
    SignFrostRequest {
        message,
        public_key,
        private_key,
        verifying_key: public_key,
        self_nonce_commitment: commitment,
        statechain_commitments: std::collections::BTreeMap::new(),
        adaptor: None,
    }
}

#[async_test_all]
async fn test_commit_and_sign_frost_leaves_no_replayable_nonce() {
    let signer = create_test_signer();
    let private_key = SecretSource::Derived(DerivationPath::from_str("m/3'/0'").unwrap());
    let public_key = signer.public_key_from_secret(&private_key).await.unwrap();

    let share = signer
        .commit_and_sign_frost(CommitAndSignFrostRequest {
            message: &[1u8; 32],
            public_key: &public_key,
            private_key: &private_key,
            verifying_key: &public_key,
            statechain_commitments: std::collections::BTreeMap::new(),
            adaptor: None,
        })
        .await
        .expect("commit_and_sign_frost should succeed");

    // The nonce was consumed inside the call, so its commitment cannot be
    // carried round to the commit-then-sign path.
    let commitment = share.commitments;
    let err = signer
        .sign_frost(frost_request(
            &[1u8; 32],
            &public_key,
            &private_key,
            &commitment,
        ))
        .await
        .expect_err("a committed-and-signed nonce must not sign again");
    assert!(matches!(err, SignerError::UnknownNonceCommitment));
}

#[async_test_all]
async fn test_sign_frost_rejects_reused_nonce_commitment() {
    let signer = create_test_signer();
    let private_key = SecretSource::Derived(DerivationPath::from_str("m/3'/0'").unwrap());
    let public_key = signer.public_key_from_secret(&private_key).await.unwrap();
    let commitment = signer
        .generate_random_signing_commitment()
        .await
        .expect("Failed to generate frost signing commitments");

    signer
        .sign_frost(frost_request(
            &[1u8; 32],
            &public_key,
            &private_key,
            &commitment,
        ))
        .await
        .expect("first sign_frost should succeed");

    // Same message again: two shares under one nonce leak the signing share
    // even over one message, because the operators choose the commitments
    // that go into the binding factor and can vary them between attempts.
    let err = signer
        .sign_frost(frost_request(
            &[1u8; 32],
            &public_key,
            &private_key,
            &commitment,
        ))
        .await
        .expect_err("second sign_frost over the same nonce must fail");
    assert!(matches!(err, SignerError::UnknownNonceCommitment));
}

#[async_test_all]
async fn test_sign_frost_rejects_foreign_nonce_commitment() {
    let signer = create_test_signer();
    let private_key = SecretSource::Derived(DerivationPath::from_str("m/3'/0'").unwrap());
    let public_key = signer.public_key_from_secret(&private_key).await.unwrap();

    // Nothing stops a caller presenting a well-formed commitment of its own
    // choosing; it is rejected because the signer never issued it.
    let nonces = {
        let mut rng = thread_rng();
        SigningNonces::from_nonces(
            Nonce::deserialize(&SecretKey::new(&mut rng).secret_bytes()).unwrap(),
            Nonce::deserialize(&SecretKey::new(&mut rng).secret_bytes()).unwrap(),
        )
    };
    let forged = *nonces.commitments();

    let err = signer
        .sign_frost(frost_request(
            &[1u8; 32],
            &public_key,
            &private_key,
            &forged,
        ))
        .await
        .expect_err("sign_frost must reject a commitment it did not issue");
    assert!(matches!(err, SignerError::UnknownNonceCommitment));
}

/// Backends that build a short-lived signer per call commit on one signer and
/// sign on another. A shared store keeps the commitment usable across that
/// gap, and still only once.
#[async_test_all]
async fn test_sign_frost_accepts_nonce_from_signer_sharing_the_store() {
    let store = Arc::new(NonceStore::new());
    let master = account_master_key(&[42u8; 32], Network::Regtest, None).unwrap();
    let committing = DefaultSigner::with_nonce_store(master, Arc::clone(&store));
    let signing = DefaultSigner::with_nonce_store(master, store);

    let private_key = SecretSource::Derived(DerivationPath::from_str("m/3'/0'").unwrap());
    let public_key = signing.public_key_from_secret(&private_key).await.unwrap();
    let commitment = committing
        .generate_random_signing_commitment()
        .await
        .unwrap();

    signing
        .sign_frost(frost_request(
            &[1u8; 32],
            &public_key,
            &private_key,
            &commitment,
        ))
        .await
        .expect("a shared store carries the commitment across signers");

    let err = signing
        .sign_frost(frost_request(
            &[1u8; 32],
            &public_key,
            &private_key,
            &commitment,
        ))
        .await
        .expect_err("the shared nonce is still single-use");
    assert!(matches!(err, SignerError::UnknownNonceCommitment));
}
