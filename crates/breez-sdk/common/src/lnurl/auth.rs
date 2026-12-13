use bitcoin::bip32::ChildNumber;
use bitcoin::secp256k1::PublicKey;
use serde::{Deserialize, Serialize};
use tracing::warn;
use url::Url;

use platform_utils::HttpClient;

use super::{
    LnurlCallbackStatus,
    error::{LnurlError, LnurlResult},
};

/// Wrapped in a [`LnurlAuth`], this is the result of [`parse`] when given a LNURL-auth endpoint.
///
/// It represents the endpoint's parameters for the LNURL workflow.
///
/// See <https://github.com/lnurl/luds/blob/luds/04.md>
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LnurlAuthRequestDetails {
    /// Hex encoded 32 bytes of challenge
    pub k1: String,

    /// When available, one of: register, login, link, auth
    pub action: Option<String>,

    /// Indicates the domain of the LNURL-auth service, to be shown to the user when asking for
    /// auth confirmation, as per LUD-04 spec.
    #[serde(skip_serializing, skip_deserializing)]
    pub domain: String,

    /// Indicates the URL of the LNURL-auth service, including the query arguments. This will be
    /// extended with the signed challenge and the linking key, then called in the second step of the workflow.
    #[serde(skip_serializing, skip_deserializing)]
    pub url: String,
}

#[macros::async_trait]
pub trait LnurlAuthSigner {
    async fn derive_public_key(&self, derivation_path: &[ChildNumber]) -> LnurlResult<PublicKey>;
    async fn sign_ecdsa(&self, msg: &[u8], derivation_path: &[ChildNumber])
    -> LnurlResult<Vec<u8>>;
    async fn hmac_sha256(
        &self,
        key_derivation_path: &[ChildNumber],
        input: &[u8],
    ) -> LnurlResult<Vec<u8>>;
}

/// Performs the third and last step of LNURL-auth, as per
/// <https://github.com/lnurl/luds/blob/luds/04.md>
///
/// Linking key is derived as per LUD-05
/// <https://github.com/lnurl/luds/blob/luds/05.md>
///
/// See the [`parse`] docs for more detail on the full workflow.
pub async fn perform_lnurl_auth<C: HttpClient + ?Sized, S: LnurlAuthSigner>(
    http_client: &C,
    auth_request: &LnurlAuthRequestDetails,
    signer: &S,
) -> LnurlResult<LnurlCallbackStatus> {
    let url = Url::parse(&auth_request.url).map_err(|e| {
        warn!("Lnurl auth URL is invalid: {:?}", e);
        LnurlError::invalid_uri("invalid lnurl auth uri")
    })?;
    let derivation_path = get_derivation_path(signer, url).await?;
    let sig = signer
        .sign_ecdsa(
            &hex::decode(&auth_request.k1).map_err(|_| LnurlError::InvalidK1)?,
            &derivation_path,
        )
        .await?;
    let public_key = signer.derive_public_key(&derivation_path).await?;

    // <LNURL_hostname_and_path>?<LNURL_existing_query_parameters>&sig=<hex(sign(utf8ToBytes(k1), linkingPrivKey))>&key=<hex(linkingKey)>
    let sig_hex = hex::encode(&sig);
    let key_hex = public_key.to_string();

    let mut callback_url =
        Url::parse(&auth_request.url).map_err(|e| LnurlError::InvalidUri(e.to_string()))?;
    callback_url
        .query_pairs_mut()
        .append_pair("sig", sig_hex.as_str())
        .append_pair("key", key_hex.as_str());
    let response = http_client.get(callback_url.to_string(), None).await?;
    Ok(response.json()?)
}

pub fn validate_request(url: &Url) -> Result<LnurlAuthRequestDetails, LnurlError> {
    let k1: String = url
        .query_pairs()
        .find(|(key, _)| key == "k1")
        .map(|(_, v)| v.into_owned())
        .ok_or(LnurlError::MissingK1)?;

    let maybe_action: Option<String> = url
        .query_pairs()
        .find(|(key, _)| key == "action")
        .map(|(_, v)| v.into_owned());

    let k1_bytes = hex::decode(&k1).map_err(|_| LnurlError::InvalidK1)?;
    if k1_bytes.len() != 32 {
        return Err(LnurlError::InvalidK1);
    }

    if let Some(action) = &maybe_action
        && !["register", "login", "link", "auth"].contains(&action.as_str())
    {
        return Err(LnurlError::UnsupportedAction);
    }

    let domain = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if domain.is_empty() {
        return Err(LnurlError::MissingDomain);
    }

    Ok(LnurlAuthRequestDetails {
        k1,
        action: maybe_action,
        domain,
        url: url.to_string(),
    })
}

pub async fn get_derivation_path<S: LnurlAuthSigner>(
    signer: &S,
    url: Url,
) -> LnurlResult<Vec<ChildNumber>> {
    let domain = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if domain.is_empty() {
        return Err(LnurlError::invalid_uri("Invalid lnurl auth uri"));
    }

    let c138 = ChildNumber::from_hardened_idx(138)
        .map_err(|_| LnurlError::General("failed to derive child auth key".to_string()))?;
    let hmac = signer
        .hmac_sha256(&[c138, ChildNumber::from(0)], domain.as_bytes())
        .await?;

    let path_element = |range: std::ops::Range<usize>| -> LnurlResult<ChildNumber> {
        let bytes = hmac
            .get(range)
            .ok_or_else(|| LnurlError::General("hmac output is too short".to_string()))?;
        Ok(ChildNumber::from(build_path_element_u32(bytes.try_into()?)))
    };

    // m/138'/<long1>/<long2>/<long3>/<long4>
    Ok(vec![
        c138,
        path_element(0..4)?,
        path_element(4..8)?,
        path_element(8..12)?,
        path_element(12..16)?,
    ])
}

fn build_path_element_u32(hmac_bytes: [u8; 4]) -> u32 {
    let mut buf = [0u8; 4];
    buf[..4].copy_from_slice(&hmac_bytes);
    u32::from_be_bytes(buf)
}

#[cfg(test)]
mod tests {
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
}
