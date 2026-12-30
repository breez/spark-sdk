use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{Engine, prelude::BASE64_STANDARD};
use serde::{Deserialize, Serialize};

use crate::{
    ensure_sdk,
    input::parse_invoice,
    invoice::{InvoiceError, validate_network},
    lnurl::{
        LnurlErrorDetails,
        error::{LnurlError, LnurlResult},
        parse_endpoint_error, security,
    },
    network::BitcoinNetwork,
    utils::default_true,
};

use platform_utils::HttpClient;

pub type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
pub type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

/// Validates invoice and performs the second and last step of LNURL-pay, as per
/// <https://github.com/lnurl/luds/blob/luds/06.md>
///
/// See the [parse] docs for more detail on the full workflow.
pub async fn validate_lnurl_pay<C: HttpClient + ?Sized>(
    http_client: &C,
    user_amount_msat: u64,
    comment: &Option<String>,
    pay_request: &LnurlPayRequestDetails,
    network: BitcoinNetwork,
    validate_success_action_url: Option<bool>,
    dns_preflight: bool,
) -> LnurlResult<ValidatedCallbackResponse> {
    validate_user_input(user_amount_msat, comment, pay_request)?;

    let callback_url = build_pay_callback_url(user_amount_msat, comment, pay_request)?;
    let trust = security::callback_trust(&pay_request.url);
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

    let mut callback_resp: CallbackResponse = response
        .json()
        .map_err(|e| LnurlError::InvalidResponse(e.to_string()))?;
    if let Some(ref sa) = callback_resp.success_action {
        match sa {
            SuccessAction::Aes { data } => data.validate()?,
            SuccessAction::Message { data } => data.validate()?,
            SuccessAction::Url { data } => {
                callback_resp.success_action = Some(SuccessAction::Url {
                    data: data
                        .validate(pay_request, validate_success_action_url.unwrap_or(true))?,
                });
            }
        }
    }

    validate_invoice(user_amount_msat, &callback_resp.pr, network)?;
    Ok(ValidatedCallbackResponse::EndpointSuccess {
        data: callback_resp,
    })
}

pub fn build_pay_callback_url(
    user_amount_msat: u64,
    user_comment: &Option<String>,
    pay_request: &LnurlPayRequestDetails,
) -> LnurlResult<String> {
    let amount_msat = user_amount_msat.to_string();
    let mut url = url::Url::parse(&pay_request.callback)
        .map_err(|_| LnurlError::invalid_uri("invalid callback uri"))?;

    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("amount", amount_msat.as_str());
        if let Some(comment) = user_comment {
            pairs.append_pair("comment", comment.as_str());
        }
    }
    Ok(url.to_string())
}

/// Checks the amount and comment against the bounds `pay_request` sets.
pub fn validate_user_input(
    user_amount_msat: u64,
    comment: &Option<String>,
    pay_request: &LnurlPayRequestDetails,
) -> LnurlResult<()> {
    ensure_sdk!(
        user_amount_msat >= pay_request.min_sendable,
        LnurlError::general("Amount is smaller than the minimum allowed")
    );

    ensure_sdk!(
        user_amount_msat <= pay_request.max_sendable,
        LnurlError::general("Amount is bigger than the maximum allowed")
    );

    let Some(comment) = comment else {
        return Ok(());
    };

    if comment.len() > pay_request.comment_allowed as usize {
        return Err(LnurlError::general(
            "Comment is longer than the maximum allowed comment length",
        ));
    }

    Ok(())
}

pub fn validate_invoice(
    user_amount_msat: u64,
    bolt11: &str,
    network: BitcoinNetwork,
) -> LnurlResult<()> {
    let invoice = parse_invoice(bolt11).ok_or(InvoiceError::general("invalid invoice"))?;
    // Valid the invoice network against the config network
    validate_network(&invoice, network)?;

    let Some(invoice_amount_msat) = invoice.amount_msat else {
        return Err(LnurlError::general(
            "Amount is bigger than the maximum allowed",
        ));
    };

    if invoice_amount_msat != user_amount_msat {
        return Err(LnurlError::general(
            "Invoice amount is different than the user chosen amount",
        ));
    }

    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LnurlPayRequestDetails {
    pub callback: String,
    /// The minimum amount, in millisats, that this LNURL-pay endpoint accepts
    pub min_sendable: u64,
    /// The maximum amount, in millisats, that this LNURL-pay endpoint accepts
    pub max_sendable: u64,
    /// As per LUD-06, `metadata` is a raw string (e.g. a json representation of the inner map).
    /// Use `metadata_vec()` to get the parsed items.
    #[serde(rename(deserialize = "metadata"))]
    pub metadata_str: String,
    /// The comment length accepted by this endpoint
    ///
    /// See <https://github.com/lnurl/luds/blob/luds/12.md>
    #[serde(default)]
    pub comment_allowed: u16,

    /// Indicates the domain of the LNURL-pay service, to be shown to the user when asking for
    /// payment input, as per LUD-06 spec.
    ///
    /// Note: this is not the domain of the callback, but the domain of the LNURL-pay endpoint.
    #[serde(skip)]
    pub domain: String,

    #[serde(skip)]
    pub url: String,

    /// Optional lightning address if that was used to resolve the lnurl.
    #[serde(skip)]
    pub address: Option<String>,

    /// Value indicating whether the recipient supports Nostr Zaps through NIP-57.
    ///
    /// See <https://github.com/nostr-protocol/nips/blob/master/57.md>
    pub allows_nostr: Option<bool>,
    /// Optional recipient's lnurl provider's Nostr pubkey for NIP-57. If it exists it should be a
    /// valid BIP 340 public key in hex.
    ///
    /// See <https://github.com/nostr-protocol/nips/blob/master/57.md>
    /// See <https://github.com/bitcoin/bips/blob/master/bip-0340.mediawiki>
    pub nostr_pubkey: Option<String>,
}

pub enum ValidatedCallbackResponse {
    EndpointSuccess { data: CallbackResponse },
    EndpointError { data: LnurlErrorDetails },
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CallbackResponse {
    pub pr: String,
    pub success_action: Option<SuccessAction>,
}

/// Supported success action types
///
/// Receiving any other (unsupported) success action type will result in a failed parsing,
/// which will abort the LNURL-pay workflow, as per LUD-09.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[serde(tag = "tag")]
pub enum SuccessAction {
    /// AES type, described in LUD-10
    Aes {
        #[serde(flatten)]
        data: AesSuccessActionData,
    },

    /// Message type, described in LUD-09
    Message {
        #[serde(flatten)]
        data: MessageSuccessActionData,
    },

    /// URL type, described in LUD-09
    Url {
        #[serde(flatten)]
        data: UrlSuccessActionData,
    },
}

/// [`SuccessAction`] where contents are ready to be consumed by the caller
///
/// Contents are identical to [`SuccessAction`], except for AES where the ciphertext is decrypted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum SuccessActionProcessed {
    /// See [`SuccessAction::Aes`] for received payload
    ///
    /// See [`AesSuccessActionDataDecrypted`] for decrypted payload
    Aes { result: AesSuccessActionDataResult },

    /// See [`SuccessAction::Message`]
    Message { data: MessageSuccessActionData },

    /// See [`SuccessAction::Url`]
    Url { data: UrlSuccessActionData },
}

/// Payload of the AES success action, as received from the LNURL endpoint
///
/// See [`AesSuccessActionDataDecrypted`] for a similar wrapper containing the decrypted payload
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AesSuccessActionData {
    /// Contents description, up to 144 characters
    pub description: String,

    /// Base64, AES-encrypted data where encryption key is payment preimage, up to 4kb of characters
    pub ciphertext: String,

    /// Base64, initialization vector, exactly 24 characters
    pub iv: String,
}

impl AesSuccessActionData {
    /// Decrypts the ciphertext as a UTF-8 string, given the key (invoice preimage) parameter.
    pub fn decrypt(&self, key: &[u8; 32]) -> anyhow::Result<String> {
        let plaintext_bytes =
            Aes256CbcDec::new_from_slices(key, &BASE64_STANDARD.decode(&self.iv)?)?
                .decrypt_padded_vec_mut::<Pkcs7>(&BASE64_STANDARD.decode(&self.ciphertext)?)?;

        Ok(String::from_utf8(plaintext_bytes)?)
    }

    /// Helper method that encrypts a given plaintext, with a given key and IV.
    pub fn encrypt(key: &[u8; 32], iv: &[u8; 16], plaintext: &str) -> anyhow::Result<String> {
        let ciphertext_bytes = Aes256CbcEnc::new_from_slices(key, iv)?
            .encrypt_padded_vec_mut::<Pkcs7>(plaintext.as_bytes());

        Ok(BASE64_STANDARD.encode(ciphertext_bytes))
    }

    /// Validates the fields, but does not decrypt and validate the ciphertext.
    pub fn validate(&self) -> LnurlResult<()> {
        ensure_sdk!(
            self.description.len() <= 144,
            LnurlError::general("AES action description length is larger than the maximum allowed")
        );

        ensure_sdk!(
            self.ciphertext.len() <= 4096,
            LnurlError::general("AES action ciphertext length is larger than the maximum allowed")
        );

        BASE64_STANDARD.decode(&self.ciphertext)?;

        ensure_sdk!(
            self.iv.len() == 24,
            LnurlError::general("AES action iv has unexpected length")
        );

        BASE64_STANDARD.decode(&self.iv)?;

        Ok(())
    }
}

/// Result of decryption of [`AesSuccessActionData`] payload
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum AesSuccessActionDataResult {
    Decrypted { data: AesSuccessActionDataDecrypted },
    ErrorStatus { reason: String },
}

/// Wrapper for the decrypted [`AesSuccessActionData`] payload
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AesSuccessActionDataDecrypted {
    /// Contents description, up to 144 characters
    pub description: String,

    /// Decrypted content
    pub plaintext: String,
}

impl TryFrom<(&AesSuccessActionData, &[u8; 32])> for AesSuccessActionDataDecrypted {
    type Error = anyhow::Error;

    fn try_from(
        value: (&AesSuccessActionData, &[u8; 32]),
    ) -> std::result::Result<Self, Self::Error> {
        let data = value.0;
        let key = value.1;

        Ok(AesSuccessActionDataDecrypted {
            description: data.description.clone(),
            plaintext: data.decrypt(key)?,
        })
    }
}

#[derive(PartialEq, Eq, Debug, Clone, Deserialize, Serialize)]
pub struct MessageSuccessActionData {
    pub message: String,
}

impl MessageSuccessActionData {
    pub fn validate(&self) -> LnurlResult<()> {
        ensure_sdk!(
            self.message.len() <= 144,
            LnurlError::general("Success action message is longer than the maximum allowed length",)
        );

        Ok(())
    }
}

#[derive(PartialEq, Eq, Debug, Clone, Deserialize, Serialize)]
pub struct UrlSuccessActionData {
    /// Contents description, up to 144 characters
    pub description: String,

    /// URL of the success action
    pub url: String,

    /// Indicates the success URL domain matches the LNURL callback domain.
    ///
    /// See <https://github.com/lnurl/luds/blob/luds/09.md>
    #[serde(default = "default_true")]
    pub matches_callback_domain: bool,
}

impl UrlSuccessActionData {
    pub fn validate(
        &self,
        pay_request: &LnurlPayRequestDetails,
        validate_url: bool,
    ) -> LnurlResult<UrlSuccessActionData> {
        let mut validated_data = self.clone();
        ensure_sdk!(
            self.description.len() <= 144,
            LnurlError::general(
                "Success action description is longer than the maximum allowed length",
            )
        );

        let req_url = url::Url::parse(&pay_request.callback)
            .map_err(|e| LnurlError::InvalidUri(e.to_string()))?;
        let req_domain = req_url
            .host_str()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if req_domain.is_empty() {
            return Err(LnurlError::InvalidUri(
                "Could not determine callback domain".into(),
            ));
        }

        let action_res_url =
            url::Url::parse(&self.url).map_err(|e| LnurlError::InvalidUri(e.to_string()))?;
        let action_res_domain = action_res_url
            .host_str()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if action_res_domain.is_empty() {
            return Err(LnurlError::invalid_uri(
                "Could not determine Success Action URL domain",
            ));
        }

        if validate_url && req_domain != action_res_domain {
            return Err(LnurlError::general(
                "Success Action URL has different domain than the callback domain",
            ));
        }

        validated_data.matches_callback_domain = req_domain == action_res_domain;
        Ok(validated_data)
    }
}

#[cfg(test)]
pub(crate) mod tests;
