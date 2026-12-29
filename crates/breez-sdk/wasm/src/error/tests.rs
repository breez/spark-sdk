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
