use serde::{Deserialize, Serialize};

use crate::lnurl::{
    LnurlErrorDetails,
    error::{LnurlError, LnurlResult},
    parse_endpoint_error, security,
};

use platform_utils::HttpClient;
use utils::amount::sat_to_msat;

/// Performs the second and last step of LNURL-withdraw,
/// as per <https://github.com/lnurl/luds/blob/luds/03.md>
pub async fn execute_lnurl_withdraw<C: HttpClient + ?Sized>(
    http_client: &C,
    withdraw_request: &LnurlWithdrawRequestDetails,
    invoice: &str,
    dns_preflight: bool,
) -> LnurlResult<ValidatedCallbackResponse> {
    // Send invoice to the LNURL-w endpoint via the callback
    let callback_url = build_withdraw_callback_url(withdraw_request, invoice)?;
    let trust = security::callback_trust(&withdraw_request.url);
    let validated = security::validate_callback_url(&callback_url, trust)?;
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    if dns_preflight && trust != security::CallbackTrust::Loopback {
        security::ensure_host_resolves_public(&validated).await?;
    }
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    let _ = (dns_preflight, &validated);
    let response = http_client.get(callback_url, None).await?;
    if let Some(err) = parse_endpoint_error(&response.body) {
        return Ok(ValidatedCallbackResponse::EndpointError { data: err });
    }
    Ok(ValidatedCallbackResponse::EndpointSuccess)
}

pub fn build_withdraw_callback_url(
    withdraw_request: &LnurlWithdrawRequestDetails,
    invoice: &str,
) -> LnurlResult<String> {
    let mut url = url::Url::parse(&withdraw_request.callback)
        .map_err(|e| LnurlError::InvalidUri(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("k1", withdraw_request.k1.as_str())
        .append_pair("pr", invoice);
    Ok(url.to_string())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LnurlWithdrawRequestDetails {
    pub callback: String,
    pub k1: String,
    pub default_description: String,
    /// The minimum amount, in millisats, that this LNURL-withdraw endpoint accepts
    pub min_withdrawable: u64,
    /// The maximum amount, in millisats, that this LNURL-withdraw endpoint accepts
    pub max_withdrawable: u64,
    /// The URL of the LNURL-withdraw endpoint these details were fetched from,
    /// set by the parser rather than the endpoint's response. Determines how
    /// far the flow trusts the endpoint-chosen `callback`: a loopback or
    /// `.onion` endpoint is exempt from the public-host callback rules.
    #[serde(skip)]
    pub url: String,
}

impl LnurlWithdrawRequestDetails {
    pub fn is_amount_valid(&self, amount_sats: u64) -> bool {
        let amount_msat = sat_to_msat(amount_sats);
        amount_msat >= self.min_withdrawable && amount_msat <= self.max_withdrawable
    }
}

pub enum ValidatedCallbackResponse {
    EndpointSuccess,
    EndpointError { data: LnurlErrorDetails },
}

#[cfg(test)]
mod tests;
