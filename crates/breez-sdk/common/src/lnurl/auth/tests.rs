use bitcoin::bip32::ChildNumber;
use bitcoin::secp256k1::PublicKey;
use url::Url;

use super::*;

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

struct MockSigner;

#[macros::async_trait]
#[allow(clippy::unimplemented, reason = "methods these tests never call")]
impl LnurlAuthSigner for MockSigner {
    async fn derive_public_key(&self, _: &[ChildNumber]) -> LnurlResult<PublicKey> {
        unimplemented!()
    }

    async fn sign_ecdsa(&self, _: &[u8], _: &[ChildNumber]) -> LnurlResult<Vec<u8>> {
        unimplemented!()
    }

    async fn hmac_sha256(
        &self,
        _key_derivation_path: &[ChildNumber],
        input: &[u8],
    ) -> LnurlResult<Vec<u8>> {
        // Assert the domain passed to HMAC is always lowercase
        assert_eq!(
            input, b"example.com",
            "HMAC domain input should be lowercase"
        );
        Ok(vec![0u8; 16])
    }
}

#[macros::test_all]
fn test_validate_request_lowercases_domain() {
    let k1 = "aa".repeat(32); // 32 hex bytes
    let url = Url::parse(&format!("https://EXAMPLE.COM/lnurl-auth?tag=login&k1={k1}")).unwrap();
    let result = validate_request(&url).unwrap();
    assert_eq!(result.domain, "example.com");
}

#[macros::async_test_all]
async fn test_get_derivation_path_lowercases_domain() {
    // MockSigner::hmac_sha256 asserts input == b"example.com".
    // If the domain is not lowercased before calling HMAC, the assertion will fail.
    let k1 = "aa".repeat(32);
    let url_upper =
        Url::parse(&format!("https://EXAMPLE.COM/lnurl-auth?tag=login&k1={k1}")).unwrap();
    let result = get_derivation_path(&MockSigner, url_upper).await;
    assert!(result.is_ok(), "Expected ok but got: {result:?}");
}
