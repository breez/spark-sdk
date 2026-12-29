use tonic::Request;
use tonic::service::Interceptor;

use super::{ApiKeyInterceptor, BreezServer, PRODUCTION_BREEZSERVER_URL};

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

fn authorization_header(api_key: Option<&str>) -> Option<String> {
    let server = BreezServer::new(
        PRODUCTION_BREEZSERVER_URL,
        api_key.map(str::to_string),
        "test",
        None,
    )
    .unwrap();
    let mut interceptor = ApiKeyInterceptor {
        api_key_metadata: server.api_key_metadata().unwrap(),
    };
    let req = interceptor.call(Request::new(())).unwrap();
    req.metadata()
        .get("authorization")
        .map(|v| v.to_str().unwrap().to_string())
}

#[macros::async_test_all]
async fn api_key_is_sent_as_bearer_authorization() {
    assert_eq!(
        authorization_header(Some("dGVzdA==")).as_deref(),
        Some("Bearer dGVzdA==")
    );
}

#[macros::async_test_all]
async fn no_authorization_without_api_key() {
    assert_eq!(authorization_header(None), None);
}
