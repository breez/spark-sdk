use super::*;

#[test]
fn test_salt_transformation() {
    // Test that our salt transformation matches the WebAuthn PRF spec
    // actualSalt = SHA-256("WebAuthn PRF" || 0x00 || developerSalt)
    let salt = b"test-salt";
    let transformed = Fido2PrfProvider::transform_salt(salt);

    // Verify it's 32 bytes
    assert_eq!(transformed.len(), 32);

    // Manually compute expected value
    let mut expected_input = b"WebAuthn PRF".to_vec();
    expected_input.push(0x00);
    expected_input.extend_from_slice(salt);
    let expected = sha256::Hash::hash(&expected_input).to_byte_array();

    assert_eq!(transformed, expected);
}

#[test]
fn test_different_salts_produce_different_outputs() {
    let salt1 = Fido2PrfProvider::transform_salt(b"wallet-1");
    let salt2 = Fido2PrfProvider::transform_salt(b"wallet-2");

    assert_ne!(salt1, salt2);
}
