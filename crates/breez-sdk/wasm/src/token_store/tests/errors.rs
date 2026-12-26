use breez_sdk_spark::SdkError;
use spark_wallet::{ServiceError, SparkWalletError, TokenOutputServiceError};
use wasm_bindgen::JsValue;
use wasm_bindgen_test::wasm_bindgen_test;

use crate::{error::WasmError, token_store::js_error_to_token_error};

fn thrown_by_the_store(message: &str) -> TokenOutputServiceError {
    js_error_to_token_error(js_sys::Error::new(message).into())
}

/// The error a token send throws to JavaScript: the send reports the store's
/// error as a service error.
fn thrown_by_a_send(error: TokenOutputServiceError) -> JsValue {
    let sdk_error = SdkError::from(SparkWalletError::from(ServiceError::from(error)));
    WasmError::from(sdk_error).into()
}

fn property(error: &JsValue, name: &str) -> Option<String> {
    js_sys::Reflect::get(error, &JsValue::from_str(name))
        .unwrap()
        .as_string()
}

#[wasm_bindgen_test]
fn a_shortfall_keeps_the_token_the_store_named() {
    let error = thrown_by_the_store("InsufficientFunds: btkn1test");
    assert!(
        matches!(
            &error,
            TokenOutputServiceError::InsufficientFunds { token_identifier: Some(token) }
                if token == "btkn1test"
        ),
        "{error:?}"
    );

    let thrown = thrown_by_a_send(error);
    assert_eq!(
        property(&thrown, "kind").as_deref(),
        Some("insufficientFunds")
    );
    assert_eq!(
        property(&thrown, "message").as_deref(),
        Some("Insufficient funds for token btkn1test")
    );
}

#[wasm_bindgen_test]
fn a_shortfall_that_names_no_token_has_none() {
    let error = thrown_by_the_store("InsufficientFunds");
    assert!(
        matches!(
            &error,
            TokenOutputServiceError::InsufficientFunds {
                token_identifier: None
            }
        ),
        "{error:?}"
    );

    let thrown = thrown_by_a_send(error);
    assert_eq!(
        property(&thrown, "kind").as_deref(),
        Some("insufficientFunds")
    );
    assert_eq!(
        property(&thrown, "message").as_deref(),
        Some("Insufficient funds")
    );
}

#[wasm_bindgen_test]
fn another_store_error_is_not_a_shortfall() {
    let error = thrown_by_the_store("connection refused");
    assert!(
        matches!(&error, TokenOutputServiceError::Generic(_)),
        "{error:?}"
    );
    assert_eq!(
        property(&thrown_by_a_send(error), "kind").as_deref(),
        Some("sparkError")
    );
}
