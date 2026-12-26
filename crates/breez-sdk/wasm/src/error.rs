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
const SDK_ERROR: &'static str = r#"export type SdkErrorKind =
    | "sparkError"
    | "insufficientFunds"
    | "invalidUuid"
    | "invalidInput"
    | "conversionAmountOutOfRange"
    | "crossChainAmountOutOfRange"
    | "crossChainRouteUnavailable"
    | "crossChainDisabled"
    | "feesChanged"
    | "quoteExpired"
    | "networkError"
    | "storageError"
    | "chainServiceError"
    | "maxDepositClaimFeeExceeded"
    | "missingUtxo"
    | "depositTooSmall"
    | "depositClaimInProgress"
    | "refundReplacementFeeTooLow"
    | "lnurlError"
    | "signer"
    | "optimizationAlreadyRunning"
    | "optimizationCancelled"
    | "insufficientCpfpFunds"
    | "tokenAllowance"
    | "generic";

/**
 * The error SDK methods throw. `kind` names the variant, such as
 * `"networkError"`, so callers can tell errors apart without reading the
 * message. `docsUrl` links to the guide section that explains the error, when
 * it has one.
 */
export interface SdkError extends Error {
    kind: SdkErrorKind;
    docsUrl?: string;
}"#;

/// The variant's name in camelCase, like the package's other `type` tags,
/// which JavaScript reads as the error's `kind`. Keep `SdkErrorKind` above in
/// step with it.
fn kind(err: &SdkError) -> &'static str {
    match err {
        SdkError::SparkError(_) => "sparkError",
        SdkError::InsufficientFunds { .. } => "insufficientFunds",
        SdkError::InvalidUuid(_) => "invalidUuid",
        SdkError::InvalidInput(_) => "invalidInput",
        SdkError::ConversionAmountOutOfRange { .. } => "conversionAmountOutOfRange",
        SdkError::CrossChainAmountOutOfRange { .. } => "crossChainAmountOutOfRange",
        SdkError::CrossChainRouteUnavailable { .. } => "crossChainRouteUnavailable",
        SdkError::CrossChainDisabled { .. } => "crossChainDisabled",
        SdkError::FeesChanged { .. } => "feesChanged",
        SdkError::QuoteExpired { .. } => "quoteExpired",
        SdkError::NetworkError(_) => "networkError",
        SdkError::StorageError(_) => "storageError",
        SdkError::ChainServiceError(_) => "chainServiceError",
        SdkError::MaxDepositClaimFeeExceeded { .. } => "maxDepositClaimFeeExceeded",
        SdkError::MissingUtxo { .. } => "missingUtxo",
        SdkError::DepositTooSmall { .. } => "depositTooSmall",
        SdkError::DepositClaimInProgress { .. } => "depositClaimInProgress",
        SdkError::RefundReplacementFeeTooLow { .. } => "refundReplacementFeeTooLow",
        SdkError::LnurlError(_) => "lnurlError",
        SdkError::Signer(_) => "signer",
        SdkError::OptimizationAlreadyRunning => "optimizationAlreadyRunning",
        SdkError::OptimizationCancelled => "optimizationCancelled",
        SdkError::InsufficientCpfpFunds { .. } => "insufficientCpfpFunds",
        SdkError::TokenAllowance { .. } => "tokenAllowance",
        SdkError::Generic(_) => "generic",
    }
}

impl From<SdkError> for WasmError {
    fn from(err: SdkError) -> Self {
        let js_error: JsValue = JsError::new(&err.to_string()).into();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "setting a property on a fresh `Error` object cannot fail"
        )]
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
        assert_eq!(kind.as_string().as_deref(), Some("networkError"));
    }

    #[wasm_bindgen_test]
    fn leaves_docs_url_undefined_when_the_error_has_none() {
        assert!(docs_url(&thrown(SdkError::Generic("boom".to_string()))).is_undefined());
    }
}
