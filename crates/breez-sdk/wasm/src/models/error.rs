use breez_sdk_spark::ServiceConnectivityError;
use wasm_bindgen::JsValue;

pub(crate) fn js_error_to_chain_service_error(
    js_error: JsValue,
) -> breez_sdk_spark::ChainServiceError {
    let error_message = js_error
        .as_string()
        .unwrap_or_else(|| "Chain service error occurred".to_string());
    breez_sdk_spark::ChainServiceError::Generic(error_message)
}

pub(crate) fn js_error_to_payment_observer_error(
    js_error: JsValue,
) -> breez_sdk_spark::PaymentObserverError {
    let error_message = js_error
        .as_string()
        .unwrap_or_else(|| "Payment observer error occurred".to_string());
    breez_sdk_spark::PaymentObserverError::Generic(error_message)
}

pub(crate) fn js_error_to_session_store_error(
    js_error: JsValue,
) -> breez_sdk_spark::SessionStoreError {
    let error_message = js_error
        .as_string()
        .unwrap_or_else(|| "Session store error occurred".to_string());
    // `DefaultSessionStore` rejects with this message, and a store that wraps it passes it on.
    if error_message == breez_sdk_spark::SessionStoreError::NotFound.to_string() {
        return breez_sdk_spark::SessionStoreError::NotFound;
    }
    breez_sdk_spark::SessionStoreError::Generic(error_message)
}

pub(crate) fn js_error_to_service_connectivity_error(
    js_error: JsValue,
) -> ServiceConnectivityError {
    let error_message = js_error
        .as_string()
        .unwrap_or_else(|| "Service connectivity error occurred".to_string());
    ServiceConnectivityError::Other(error_message)
}

#[cfg(test)]
mod tests {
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
}
