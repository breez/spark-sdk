use super::*;

#[tokio::test]
async fn default_config_yields_context_with_shared_clients_and_no_db() {
    let ctx = new_shared_sdk_context(SdkContextConfig::new(Network::Regtest))
        .await
        .expect("default context");
    // Just confirming the Arcs are non-null.
    let _http = Arc::clone(&ctx.http_client);
    let _breez = Arc::clone(&ctx.breez_server);
    let _so = Arc::clone(&ctx.connection_manager);
    // Default config has no api_key, so no JWT provider is constructed.
    assert!(ctx.jwt_header_provider.is_none());
    // Network and api_key are stored verbatim for the builder cross-check.
    assert_eq!(ctx.network, Network::Regtest);
    assert!(ctx.api_key.is_none());
    assert!(ctx.storage_backend.is_none());
}

#[tokio::test]
async fn mainnet_with_api_key_constructs_jwt_provider_and_stores_inputs() {
    let ctx = new_shared_sdk_context(SdkContextConfig {
        api_key: Some("test-key".to_string()),
        ..SdkContextConfig::new(Network::Mainnet)
    })
    .await
    .expect("mainnet context");
    assert!(ctx.jwt_header_provider.is_some());
    assert_eq!(ctx.network, Network::Mainnet);
    assert_eq!(ctx.api_key.as_deref(), Some("test-key"));
}

#[tokio::test]
async fn regtest_with_api_key_skips_jwt_but_still_stores_inputs() {
    let ctx = new_shared_sdk_context(SdkContextConfig {
        api_key: Some("test-key".to_string()),
        ..SdkContextConfig::new(Network::Regtest)
    })
    .await
    .expect("regtest context");
    // Regtest never gets a JWT provider: there's no Breez endpoint to
    // mint a token. But the inputs are still stored so the builder
    // cross-check can detect a network mismatch.
    assert!(ctx.jwt_header_provider.is_none());
    assert_eq!(ctx.network, Network::Regtest);
    assert_eq!(ctx.api_key.as_deref(), Some("test-key"));
}
