use std::fmt::Display;

use breez_sdk_spark::{ParseError, SdkError, SignerError, passkey::PasskeyError};
use wasm_bindgen::{JsError, JsValue, prelude::wasm_bindgen};

#[derive(Clone, Debug)]
pub struct WasmError(JsValue);

pub type WasmResult<T> = Result<T, WasmError>;

impl WasmError {
    pub fn new<T: Display>(val: T) -> Self {
        WasmError(JsValue::from(format!("{val}")))
    }
}

impl From<WasmError> for JsValue {
    fn from(err: WasmError) -> Self {
        err.0
    }
}

impl From<JsValue> for WasmError {
    fn from(err: JsValue) -> Self {
        Self(err)
    }
}

macro_rules! wasm_error_wrapper {
    ($($t:ty),*) => {
        $(
            impl From<$t> for WasmError {
                fn from(err: $t) -> Self {
                    WasmError(JsError::new(format!("{}", err).as_str()).into())
                }
            }
        )*
    }
}

wasm_error_wrapper!(ParseError, PasskeyError, SignerError);

#[wasm_bindgen(typescript_custom_section)]
const SDK_ERROR: &'static str = r#"/**
 * The error SDK methods throw. `kind` names the variant, such as
 * `"NetworkError"`, so callers can tell errors apart without reading the
 * message. `docsUrl` links to the guide section that explains the error, when
 * it has one.
 */
export interface SdkError extends Error {
    kind: string;
    docsUrl?: string;
}"#;

/// The variant's name, which JavaScript reads as the error's `kind`.
fn kind(err: &SdkError) -> &'static str {
    match err {
        SdkError::SparkError(_) => "SparkError",
        SdkError::InsufficientFunds { .. } => "InsufficientFunds",
        SdkError::InvalidUuid(_) => "InvalidUuid",
        SdkError::InvalidInput(_) => "InvalidInput",
        SdkError::CrossChainAmountOutOfRange { .. } => "CrossChainAmountOutOfRange",
        SdkError::CrossChainRouteUnavailable { .. } => "CrossChainRouteUnavailable",
        SdkError::CrossChainDisabled { .. } => "CrossChainDisabled",
        SdkError::NetworkError(_) => "NetworkError",
        SdkError::StorageError(_) => "StorageError",
        SdkError::ChainServiceError(_) => "ChainServiceError",
        SdkError::MaxDepositClaimFeeExceeded { .. } => "MaxDepositClaimFeeExceeded",
        SdkError::MissingUtxo { .. } => "MissingUtxo",
        SdkError::DepositTooSmall { .. } => "DepositTooSmall",
        SdkError::DepositClaimInProgress { .. } => "DepositClaimInProgress",
        SdkError::RefundReplacementFeeTooLow { .. } => "RefundReplacementFeeTooLow",
        SdkError::LnurlError(_) => "LnurlError",
        SdkError::Signer(_) => "Signer",
        SdkError::OptimizationAlreadyRunning => "OptimizationAlreadyRunning",
        SdkError::OptimizationCancelled => "OptimizationCancelled",
        SdkError::InsufficientCpfpFunds { .. } => "InsufficientCpfpFunds",
        SdkError::TokenAllowance { .. } => "TokenAllowance",
        SdkError::Generic(_) => "Generic",
    }
}

impl From<SdkError> for WasmError {
    fn from(err: SdkError) -> Self {
        let js_error: JsValue = JsError::new(&err.to_string()).into();
        // Setting a property on a fresh `Error` object cannot fail.
        let _ = js_sys::Reflect::set(
            &js_error,
            &JsValue::from_str("kind"),
            &JsValue::from_str(kind(&err)),
        );
        if let Some(docs_url) = err.docs_url() {
            let _ = js_sys::Reflect::set(
                &js_error,
                &JsValue::from_str("docsUrl"),
                &JsValue::from_str(docs_url),
            );
        }
        WasmError(js_error)
    }
}

#[cfg(test)]
mod tests {
    use breez_sdk_spark::SdkError;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_test::wasm_bindgen_test;

    use super::WasmError;

    fn thrown(err: SdkError) -> js_sys::Error {
        JsValue::from(WasmError::from(err))
            .dyn_into()
            .expect("SdkError is thrown as a JS Error")
    }

    fn docs_url(err: &js_sys::Error) -> JsValue {
        js_sys::Reflect::get(err, &JsValue::from_str("docsUrl")).unwrap()
    }

    #[wasm_bindgen_test]
    fn exposes_the_docs_url_as_a_property() {
        let err = thrown(SdkError::CrossChainDisabled {
            docs_url: "https://example.com/guide".to_string(),
        });
        assert_eq!(
            docs_url(&err).as_string().as_deref(),
            Some("https://example.com/guide")
        );
        assert!(!String::from(err.message()).contains("https://"));
    }

    #[wasm_bindgen_test]
    fn exposes_the_variant_as_its_kind() {
        let err = thrown(SdkError::NetworkError("error sending request".to_string()));
        let kind = js_sys::Reflect::get(&err, &JsValue::from_str("kind")).unwrap();
        assert_eq!(kind.as_string().as_deref(), Some("NetworkError"));
    }

    #[wasm_bindgen_test]
    fn leaves_docs_url_undefined_when_the_error_has_none() {
        assert!(docs_url(&thrown(SdkError::Generic("boom".to_string()))).is_undefined());
    }
}
