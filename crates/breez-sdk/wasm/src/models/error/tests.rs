use breez_sdk_spark::SessionStoreError;
use wasm_bindgen::JsValue;
use wasm_bindgen_test::wasm_bindgen_test;

use super::js_error_to_session_store_error;

#[wasm_bindgen_test]
fn a_rejection_with_the_not_found_message_is_not_found() {
    let error = JsValue::from_str(&SessionStoreError::NotFound.to_string());
    assert!(matches!(
        js_error_to_session_store_error(error),
        SessionStoreError::NotFound
    ));
    assert!(matches!(
        js_error_to_session_store_error(JsValue::from_str("connection lost")),
        SessionStoreError::Generic(_)
    ));
}
