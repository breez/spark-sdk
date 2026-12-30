use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[macros::test_all]
fn test_derive_nostr_keypair() {
    // Use a deterministic 32-byte account master
    let account_master = [0u8; 32];

    let keys = derive_nostr_keypair(&account_master).expect("Should derive keypair");

    // Verify we get a valid public key
    let pubkey = keys.public_key();
    assert!(!pubkey.to_string().is_empty());
}

#[macros::test_all]
fn test_derived_identities_are_stable() {
    // Public keys rust-nostr derived for the same inputs: existing users'
    // labels live under these identities.
    let keys = derive_nostr_keypair(&[0u8; 32]).unwrap();
    assert_eq!(
        keys.x_only_public_key().0.to_string(),
        "d4ab48e5e32905f68d8a7bc4551d51b6ff400edc2191e22c2623b87302908097"
    );
    let keys = derive_nostr_keypair(&[42u8; 32]).unwrap();
    assert_eq!(
        keys.x_only_public_key().0.to_string(),
        "511d49fdbd5af6abf8f925314a081954226c0634c33db1f064af1131915200e7"
    );
    let keys = derive_nip42_keypair("dGVzdC1hcGkta2V5").unwrap();
    assert_eq!(
        keys.x_only_public_key().0.to_string(),
        "ed4e6cd37886596d43b430cfd1da43dbe25c4b7a550603f55a5cc5518dc1df11"
    );
}

#[macros::test_all]
fn test_derive_nostr_keypair_invalid_length() {
    let short_master = [0u8; 16];
    let result = derive_nostr_keypair(&short_master);
    assert!(result.is_err());
}

#[macros::test_all]
fn test_prf_to_mnemonic() {
    // Use deterministic 32-byte PRF output
    let prf_output = [0u8; 32];

    let mnemonic = prf_to_mnemonic(&prf_output).expect("Should create mnemonic");

    // Verify it's a 12-word mnemonic
    let words: Vec<&str> = mnemonic.split_whitespace().collect();
    assert_eq!(words.len(), 12);
}

#[macros::test_all]
fn test_prf_to_mnemonic_invalid_length() {
    let short_output = [0u8; 16];
    let result = prf_to_mnemonic(&short_output);
    assert!(result.is_err());
}

#[macros::test_all]
fn test_deterministic_derivation() {
    // Same input should always produce same output
    let account_master = [42u8; 32];

    let keys1 = derive_nostr_keypair(&account_master).unwrap();
    let keys2 = derive_nostr_keypair(&account_master).unwrap();

    assert_eq!(keys1.public_key(), keys2.public_key());
}

#[macros::test_all]
fn test_deterministic_mnemonic() {
    // Same input should always produce same mnemonic
    let prf_output = [42u8; 32];

    let mnemonic1 = prf_to_mnemonic(&prf_output).unwrap();
    let mnemonic2 = prf_to_mnemonic(&prf_output).unwrap();

    assert_eq!(mnemonic1, mnemonic2);
}

#[macros::test_all]
fn test_derive_nip42_keypair() {
    // Use a sample base64-encoded API key
    let api_key = base64::engine::general_purpose::STANDARD.encode(b"test-api-key");

    let keys = derive_nip42_keypair(&api_key).expect("Should derive keypair");

    // Verify we get a valid public key
    let pubkey = keys.public_key();
    assert!(!pubkey.to_string().is_empty());
}

#[macros::test_all]
fn test_derive_nip42_keypair_deterministic() {
    // Same API key should always produce same keypair
    let api_key = base64::engine::general_purpose::STANDARD.encode(b"test-api-key");

    let keys1 = derive_nip42_keypair(&api_key).unwrap();
    let keys2 = derive_nip42_keypair(&api_key).unwrap();

    assert_eq!(keys1.public_key(), keys2.public_key());
}

#[macros::test_all]
fn test_derive_nip42_keypair_different_keys() {
    // Different API keys should produce different keypairs
    let api_key1 = base64::engine::general_purpose::STANDARD.encode(b"api-key-1");
    let api_key2 = base64::engine::general_purpose::STANDARD.encode(b"api-key-2");

    let keys1 = derive_nip42_keypair(&api_key1).unwrap();
    let keys2 = derive_nip42_keypair(&api_key2).unwrap();

    assert_ne!(keys1.public_key(), keys2.public_key());
}

#[macros::test_all]
fn test_derive_nip42_keypair_invalid_base64() {
    let invalid_api_key = "not-valid-base64!!!";
    let result = derive_nip42_keypair(invalid_api_key);
    assert!(result.is_err());
}
