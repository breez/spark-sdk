use super::*;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

// Mock implementation of PrfProvider for testing
struct MockPrfProvider {
    seed: [u8; 32],
}

impl MockPrfProvider {
    fn new(seed: [u8; 32]) -> Self {
        Self { seed }
    }
}

#[macros::async_trait]
impl PrfProvider for MockPrfProvider {
    async fn derive_seeds(
        &self,
        request: DeriveSeedsRequest,
    ) -> Result<DeriveSeedsOutput, PrfProviderError> {
        Ok(DeriveSeedsOutput {
            seeds: request
                .salts
                .into_iter()
                .map(|_| self.seed.to_vec())
                .collect(),
            credential_id: None,
            user_id: None,
        })
    }

    async fn is_supported(&self) -> Result<bool, PrfProviderError> {
        Ok(true)
    }
}

// Mock that always fails - for testing error propagation
struct FailingPrfProvider {
    error: PrfProviderError,
}

impl FailingPrfProvider {
    fn new(error: PrfProviderError) -> Self {
        Self { error }
    }
}

#[macros::async_trait]
impl PrfProvider for FailingPrfProvider {
    async fn derive_seeds(
        &self,
        _request: DeriveSeedsRequest,
    ) -> Result<DeriveSeedsOutput, PrfProviderError> {
        Err(self.error.clone())
    }

    async fn is_supported(&self) -> Result<bool, PrfProviderError> {
        Err(self.error.clone())
    }
}

struct UnavailablePrfProvider;

#[macros::async_trait]
impl PrfProvider for UnavailablePrfProvider {
    async fn derive_seeds(
        &self,
        _request: DeriveSeedsRequest,
    ) -> Result<DeriveSeedsOutput, PrfProviderError> {
        Err(PrfProviderError::PrfNotSupported)
    }

    async fn is_supported(&self) -> Result<bool, PrfProviderError> {
        Ok(false)
    }
}

#[macros::test_all]
fn test_passkey_new() {
    let prf_provider = Arc::new(MockPrfProvider::new([0u8; 32]));
    let config = PasskeyConfig::default();

    let _passkey = Passkey::new(prf_provider, None, Some(config)).unwrap();
}

fn passkey_proxy(username: Option<&str>, password: Option<&str>) -> crate::ProxyConfig {
    crate::ProxyConfig {
        host: "127.0.0.1".to_string(),
        port: 9050,
        username: username.map(ToString::to_string),
        password: password.map(ToString::to_string),
    }
}

/// A permanent misconfiguration, not a transient failure: hosts branch
/// on `kind()` to decide whether a retry is worth offering.
#[macros::test_all]
fn test_invalid_config_is_not_retryable() {
    assert_eq!(
        PasskeyError::InvalidConfig("x".to_string()).kind(),
        crate::passkey::ErrorKind::Configuration
    );
}

#[macros::test_all]
fn test_passkey_new_accepts_proxy() {
    for proxy in [
        passkey_proxy(None, None),
        passkey_proxy(Some("user"), Some("pass")),
    ] {
        let prf_provider = Arc::new(MockPrfProvider::new([0u8; 32]));
        let config = PasskeyConfig {
            proxy: Some(proxy),
            ..PasskeyConfig::default()
        };

        // WASM cannot honour any proxy, so the accept case is native-only.
        let result = Passkey::new(prf_provider, None, Some(config));
        if cfg!(all(target_family = "wasm", target_os = "unknown")) {
            assert!(matches!(result, Err(PasskeyError::InvalidConfig(_))));
        } else {
            assert!(result.is_ok());
        }
    }
}

#[macros::async_test_all]
async fn test_check_availability_available() {
    let prf_provider = Arc::new(MockPrfProvider::new([0u8; 32]));
    let passkey = Passkey::new(prf_provider, None, None).unwrap();

    let availability = passkey.check_availability().await.unwrap();
    assert!(matches!(
        availability,
        PasskeyAvailability::Available | PasskeyAvailability::Skipped { .. }
    ));
}

#[macros::async_test_all]
async fn test_check_availability_prf_unsupported() {
    let prf_provider = Arc::new(UnavailablePrfProvider);
    let passkey = Passkey::new(prf_provider, None, None).unwrap();

    let availability = passkey.check_availability().await.unwrap();
    assert!(matches!(availability, PasskeyAvailability::PrfUnsupported));
}

#[macros::async_test_all]
async fn test_check_availability_error() {
    let prf_provider = Arc::new(FailingPrfProvider::new(
        PrfProviderError::AuthenticationFailed("Test error".to_string()),
    ));
    let passkey = Passkey::new(prf_provider, None, None).unwrap();

    let result = passkey.check_availability().await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        PasskeyError::Prf(PrfProviderError::AuthenticationFailed(_))
    ));
}

#[macros::test_all]
fn test_account_master_salt_is_valid_hex() {
    let decoded = hex::decode(ACCOUNT_MASTER_SALT);
    assert!(decoded.is_ok(), "ACCOUNT_MASTER_SALT should be valid hex");

    let decoded_bytes = decoded.unwrap();
    let decoded_str = String::from_utf8(decoded_bytes);
    assert!(decoded_str.is_ok());
    assert_eq!(decoded_str.unwrap(), "NYOASTRTSAOYN");
}

#[macros::async_test_all]
async fn test_derive_keys_deterministic() {
    let prf_provider1 = Arc::new(MockPrfProvider::new([99u8; 32]));
    let prf_provider2 = Arc::new(MockPrfProvider::new([99u8; 32]));

    let passkey1 = Passkey::new(prf_provider1, None, None).unwrap();
    let passkey2 = Passkey::new(prf_provider2, None, None).unwrap();

    let keys1 = passkey1.derive_keys().await.unwrap();
    let keys2 = passkey2.derive_keys().await.unwrap();

    assert_eq!(
        keys1.public_key(),
        keys2.public_key(),
        "Same PRF output should produce same identity"
    );
}

#[macros::async_test_all]
async fn test_derive_keys_different_providers() {
    let prf_provider1 = Arc::new(MockPrfProvider::new([1u8; 32]));
    let prf_provider2 = Arc::new(MockPrfProvider::new([2u8; 32]));

    let passkey1 = Passkey::new(prf_provider1, None, None).unwrap();
    let passkey2 = Passkey::new(prf_provider2, None, None).unwrap();

    let keys1 = passkey1.derive_keys().await.unwrap();
    let keys2 = passkey2.derive_keys().await.unwrap();

    assert_ne!(
        keys1.public_key(),
        keys2.public_key(),
        "Different PRF outputs should produce different identities"
    );
}
