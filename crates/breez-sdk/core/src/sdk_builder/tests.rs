use super::SdkBuilder;
use crate::{Network, SdkError, default_config};

fn signet_test_spark_config() -> crate::SparkConfig {
    let identifier = format!("{:064x}", 1);
    let public_key = "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    crate::SparkConfig {
        coordinator_identifier: identifier.clone(),
        threshold: 1,
        signing_operators: vec![crate::SparkSigningOperator {
            id: 0,
            identifier,
            address: "https://signet-operator.invalid".to_string(),
            identity_public_key: public_key.to_string(),
            ca_cert_pem: None,
        }],
        ssp_config: crate::SparkSspConfig {
            base_url: "https://signet-ssp.invalid".to_string(),
            identity_public_key: public_key.to_string(),
            schema_endpoint: None,
        },
        expected_withdraw_bond_sats: 10_000,
        expected_withdraw_relative_block_locktime: 1_000,
        max_token_transaction_inputs: None,
    }
}

#[tokio::test]
async fn signet_requires_explicit_spark_config() {
    for config in [
        default_config(Network::Signet),
        crate::default_server_config(Network::Signet),
    ] {
        assert!(config.spark_config.is_none());
        assert!(matches!(
            config.validate(),
            Err(SdkError::InvalidInput(message)) if message.contains("spark_config")
        ));
        assert!(matches!(
            SdkBuilder::new(config, test_seed()).build().await,
            Err(SdkError::InvalidInput(message)) if message.contains("spark_config")
        ));
    }
}

#[tokio::test]
async fn signet_requires_explicit_chain_service() {
    for mut config in [
        default_config(Network::Signet),
        crate::default_server_config(Network::Signet),
    ] {
        config.spark_config = Some(signet_test_spark_config());
        assert!(matches!(
            SdkBuilder::new(config, test_seed()).build().await,
            Err(SdkError::InvalidInput(message)) if message.contains("explicit chain service")
        ));
    }
}

#[tokio::test]
async fn signet_sdk_builds_without_api_key_and_preserves_network() {
    let mut config = crate::default_server_config("signet".parse().unwrap());
    config.spark_config = Some(signet_test_spark_config());
    assert!(config.api_key.is_none());
    assert!(config.lnurl_domain.is_none());
    let sdk = SdkBuilder::new(config, test_seed())
        .with_rest_chain_service(
            "https://signet-chain.invalid/api".to_string(),
            crate::ChainApiType::Esplora,
            None,
        )
        .with_default_storage(unique_storage_dir("signet"))
        .build()
        .await
        .expect("Signet SDK should initialize without a Breez API key");

    let address = sdk.spark_wallet.get_spark_address().unwrap();
    assert_eq!(address.network, spark_wallet::Network::Signet);
    let encoded = address.to_address_string().unwrap();
    let decoded: spark_wallet::SparkAddress = encoded.parse().unwrap();
    assert_eq!(decoded.network, spark_wallet::Network::Signet);
    assert_eq!(
        bitcoin::Network::from(Network::Signet),
        bitcoin::Network::Signet
    );
    assert!(matches!(
        crate::BitcoinNetwork::from(Network::Signet),
        crate::BitcoinNetwork::Signet
    ));
    assert!(matches!(
        breez_sdk_common::network::BitcoinNetwork::from(Network::Signet),
        breez_sdk_common::network::BitcoinNetwork::Signet
    ));
    sdk.disconnect().await.unwrap();
}

#[tokio::test]
async fn signet_explicit_chain_service_uses_esplora() {
    use platform_utils::{HttpClient, HttpError, HttpResponse};
    use std::{collections::HashMap, sync::Arc};

    struct SignetChainClient;

    #[macros::async_trait]
    impl HttpClient for SignetChainClient {
        async fn get(
            &self,
            url: String,
            headers: Option<HashMap<String, String>>,
        ) -> Result<HttpResponse, HttpError> {
            assert_eq!(url, "https://signet-chain.invalid/api/fee-estimates");
            assert!(
                !headers
                    .unwrap_or_default()
                    .keys()
                    .any(|key| key.eq_ignore_ascii_case("authorization"))
            );
            Ok(HttpResponse {
                status: 200,
                body: r#"{"1":5.0,"3":3.0,"6":2.0,"144":1.0}"#.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn post(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
            _body: Option<String>,
        ) -> Result<HttpResponse, HttpError> {
            panic!("fee estimation must not POST")
        }

        async fn delete(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
            _body: Option<String>,
        ) -> Result<HttpResponse, HttpError> {
            panic!("fee estimation must not DELETE")
        }
    }

    let mut context = crate::new_shared_sdk_context(crate::SdkContextConfig::new(Network::Signet))
        .await
        .unwrap();
    Arc::get_mut(&mut context).unwrap().http_client = Arc::new(SignetChainClient);
    let chain_service = super::resolve_chain_service(
        None,
        vec![super::RestChainServiceConfig {
            url: "https://signet-chain.invalid/api".to_string(),
            api_type: crate::ChainApiType::Esplora,
            credentials: None,
        }],
        &context,
        Network::Signet,
    )
    .unwrap();
    // A caller-supplied trait implementation must also satisfy the requirement.
    let chain_service =
        super::resolve_chain_service(Some(chain_service), vec![], &context, Network::Signet)
            .unwrap();
    let fees = chain_service.recommended_fees().await.unwrap();
    assert_eq!(fees.fastest_fee, 5);
    assert_eq!(fees.half_hour_fee, 3);
    assert_eq!(fees.hour_fee, 2);
}

#[tokio::test]
async fn mainnet_default_chain_service_falls_back_to_blockstream() {
    use platform_utils::{HttpClient, HttpError, HttpResponse};
    use std::{collections::HashMap, sync::Arc};

    /// Refuses every mempool.space request and serves blockstream.info.
    struct BlockedMempoolClient;

    #[macros::async_trait]
    impl HttpClient for BlockedMempoolClient {
        async fn get(
            &self,
            url: String,
            _headers: Option<HashMap<String, String>>,
        ) -> Result<HttpResponse, HttpError> {
            if url.starts_with("https://mempool.space/") {
                return Err(HttpError::Status {
                    status: 403,
                    body: "blocked".to_string(),
                });
            }
            assert_eq!(url, "https://blockstream.info/api/fee-estimates");
            Ok(HttpResponse {
                status: 200,
                body: r#"{"1":5.0,"3":3.0,"6":2.0,"144":1.0}"#.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn post(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
            _body: Option<String>,
        ) -> Result<HttpResponse, HttpError> {
            panic!("fee estimation must not POST")
        }

        async fn delete(
            &self,
            _url: String,
            _headers: Option<HashMap<String, String>>,
            _body: Option<String>,
        ) -> Result<HttpResponse, HttpError> {
            panic!("fee estimation must not DELETE")
        }
    }

    let mut context = crate::new_shared_sdk_context(crate::SdkContextConfig::new(Network::Mainnet))
        .await
        .unwrap();
    Arc::get_mut(&mut context).unwrap().http_client = Arc::new(BlockedMempoolClient);
    let chain_service =
        super::resolve_chain_service(None, vec![], &context, Network::Mainnet).unwrap();
    let fees = chain_service.recommended_fees().await.unwrap();
    assert_eq!(fees.fastest_fee, 5);
}

#[test]
fn default_config_spark_config_builds_valid_wallet_config() {
    for network in [Network::Mainnet, Network::Regtest] {
        let config = default_config(network);
        let spark_config = config
            .spark_config
            .as_ref()
            .expect("default_config must populate spark_config");
        SdkBuilder::build_spark_wallet_config(network.into(), spark_config).unwrap_or_else(|e| {
            panic!(
                "default_config({network:?}).spark_config failed to build SparkWalletConfig: {e}"
            )
        });
    }
}

#[test]
fn validate_signer_capabilities_gates_encryption_features() {
    // ECIES/HMAC supported: encryption-dependent features are allowed.
    let mut config = default_config(Network::Regtest);
    config.real_time_sync_server_url = Some("https://example.com".to_string());
    assert!(super::validate_signer_capabilities(&config, true).is_ok());

    // No ECIES/HMAC + real-time sync: rejected with a clear error.
    let mut config = default_config(Network::Regtest);
    config.real_time_sync_server_url = Some("https://example.com".to_string());
    config.cross_chain_config = None;
    match super::validate_signer_capabilities(&config, false) {
        Err(SdkError::InvalidInput(m)) => {
            assert!(m.contains("Real-time sync"), "got: {m}");
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }

    // No ECIES/HMAC + no encryption-dependent feature: allowed, so a
    // payments-only wallet still builds.
    let mut config = default_config(Network::Regtest);
    config.real_time_sync_server_url = None;
    config.cross_chain_config = None;
    assert!(super::validate_signer_capabilities(&config, false).is_ok());
}

/// A signing-only signer yields no ECIES/HMAC, so `build_signers` leaves the
/// dependent signers (real-time sync, lnurl-auth) unbuilt; a full/seed signer
/// builds them.
#[test]
fn build_signers_signing_only_omits_ecies_dependent_signers() {
    use crate::error::SignerError;
    use crate::signer::external_types::{
        EcdsaSignatureBytes, MessageBytes, PublicKeyBytes, RecoverableEcdsaSignatureBytes,
        SchnorrSignatureBytes,
    };
    use crate::signer::{DefaultExternalSparkSigner, ExternalSigningSigner, ExternalSparkSigner};
    use std::sync::Arc;

    // A signing-only signer; `build_signers` only wraps it, never calls it.
    struct StubSigningSigner;
    #[macros::async_trait]
    impl ExternalSigningSigner for StubSigningSigner {
        async fn derive_public_key(&self, _p: String) -> Result<PublicKeyBytes, SignerError> {
            unreachable!("build_signers must not call the signer")
        }
        async fn sign_ecdsa(
            &self,
            _m: MessageBytes,
            _p: String,
        ) -> Result<EcdsaSignatureBytes, SignerError> {
            unreachable!("build_signers must not call the signer")
        }
        async fn sign_ecdsa_recoverable(
            &self,
            _m: MessageBytes,
            _p: String,
        ) -> Result<RecoverableEcdsaSignatureBytes, SignerError> {
            unreachable!("build_signers must not call the signer")
        }
        async fn sign_hash_schnorr(
            &self,
            _h: Vec<u8>,
            _p: String,
        ) -> Result<SchnorrSignatureBytes, SignerError> {
            unreachable!("build_signers must not call the signer")
        }
    }

    let config = default_config(Network::Regtest);

    // Seed source: full capability, so rtsync + lnurl-auth signers are built.
    let full = super::build_signers(
        &config,
        &super::SignerSource::Seed {
            seed: test_seed(),
            account_number: None,
        },
    )
    .unwrap();
    assert!(full.ecies.is_some());
    assert!(full.rtsync.is_some());
    assert!(full.lnurl_auth.is_some());

    // Signing-only external source: no ECIES/HMAC, so both are left unbuilt.
    let breez: Arc<dyn ExternalSigningSigner> = Arc::new(StubSigningSigner);
    let spark: Arc<dyn ExternalSparkSigner> = Arc::new(
        DefaultExternalSparkSigner::new(TEST_MNEMONIC.to_string(), None, Network::Regtest, None)
            .unwrap(),
    );
    let signing_only = super::build_signers(
        &config,
        &super::SignerSource::External {
            breez: super::ExternalBreez::SigningOnly(breez),
            spark,
        },
    )
    .unwrap();
    assert!(signing_only.ecies.is_none());
    assert!(signing_only.rtsync.is_none());
    assert!(signing_only.lnurl_auth.is_none());
}

/// End to end: an offline SDK built with a signing-only signer has no
/// lnurl-auth signer, and `lnurl_auth` rejects with `InvalidInput`.
#[tokio::test]
async fn signing_only_signer_build_disables_lnurl_auth() {
    use crate::error::SignerError;
    use crate::signer::external_types::{
        EcdsaSignatureBytes, MessageBytes, PublicKeyBytes, RecoverableEcdsaSignatureBytes,
        SchnorrSignatureBytes,
    };
    use crate::signer::{
        DefaultExternalSigner, DefaultExternalSparkSigner, ExternalBreezSigner,
        ExternalSigningSigner, ExternalSparkSigner,
    };
    use std::sync::Arc;

    // A real signing-only signer: delegates its four methods to a
    // seed-derived reference signer.
    struct SigningOnly(DefaultExternalSigner);
    #[macros::async_trait]
    impl ExternalSigningSigner for SigningOnly {
        async fn derive_public_key(&self, path: String) -> Result<PublicKeyBytes, SignerError> {
            self.0.derive_public_key(path).await
        }
        async fn sign_ecdsa(
            &self,
            message: MessageBytes,
            path: String,
        ) -> Result<EcdsaSignatureBytes, SignerError> {
            self.0.sign_ecdsa(message, path).await
        }
        async fn sign_ecdsa_recoverable(
            &self,
            message: MessageBytes,
            path: String,
        ) -> Result<RecoverableEcdsaSignatureBytes, SignerError> {
            self.0.sign_ecdsa_recoverable(message, path).await
        }
        async fn sign_hash_schnorr(
            &self,
            hash: Vec<u8>,
            path: String,
        ) -> Result<SchnorrSignatureBytes, SignerError> {
            self.0.sign_hash_schnorr(hash, path).await
        }
    }

    let mut config = default_config(Network::Regtest);
    // Keep the build offline: no real-time sync, no network private-mode init.
    config.real_time_sync_server_url = None;
    config.private_enabled_default = false;

    let breez: Arc<dyn ExternalSigningSigner> = Arc::new(SigningOnly(
        DefaultExternalSigner::new(TEST_MNEMONIC.to_string(), None, Network::Regtest, None)
            .unwrap(),
    ));
    let spark: Arc<dyn ExternalSparkSigner> = Arc::new(
        DefaultExternalSparkSigner::new(TEST_MNEMONIC.to_string(), None, Network::Regtest, None)
            .unwrap(),
    );

    let sdk = SdkBuilder::new_with_signing_only_signer(config, breez, spark)
        .with_default_storage(unique_storage_dir("signing-only-lnurl"))
        .build()
        .await
        .expect("signing-only build should succeed");

    assert!(
        sdk.lnurl_auth_signer.is_none(),
        "a signing-only signer must not build an lnurl-auth signer"
    );

    let err = sdk
        .lnurl_auth(crate::LnurlAuthRequestDetails {
            k1: "00".repeat(32),
            action: None,
            domain: "example.com".to_string(),
            url: "https://example.com/lnurl-auth".to_string(),
        })
        .await
        .expect_err("lnurl_auth must fail for a signing-only signer");
    assert!(
        matches!(err, SdkError::Generic(_)),
        "expected Generic, got {err:?}"
    );

    sdk.disconnect().await.expect("disconnect should succeed");
}

/// A signing-only signer is rejected at build when a feature that needs ECIES
/// is configured. Here real-time sync is set, so `build()` returns
/// `InvalidInput` before any signer method runs.
#[tokio::test]
async fn signing_only_signer_build_rejects_ecies_features() {
    use crate::error::SignerError;
    use crate::signer::external_types::{
        EcdsaSignatureBytes, MessageBytes, PublicKeyBytes, RecoverableEcdsaSignatureBytes,
        SchnorrSignatureBytes,
    };
    use crate::signer::{DefaultExternalSparkSigner, ExternalSigningSigner, ExternalSparkSigner};
    use std::sync::Arc;

    // Never called: the build fails at capability validation before signing.
    struct StubSigningSigner;
    #[macros::async_trait]
    impl ExternalSigningSigner for StubSigningSigner {
        async fn derive_public_key(&self, _p: String) -> Result<PublicKeyBytes, SignerError> {
            unreachable!("build must fail before calling the signer")
        }
        async fn sign_ecdsa(
            &self,
            _m: MessageBytes,
            _p: String,
        ) -> Result<EcdsaSignatureBytes, SignerError> {
            unreachable!("build must fail before calling the signer")
        }
        async fn sign_ecdsa_recoverable(
            &self,
            _m: MessageBytes,
            _p: String,
        ) -> Result<RecoverableEcdsaSignatureBytes, SignerError> {
            unreachable!("build must fail before calling the signer")
        }
        async fn sign_hash_schnorr(
            &self,
            _h: Vec<u8>,
            _p: String,
        ) -> Result<SchnorrSignatureBytes, SignerError> {
            unreachable!("build must fail before calling the signer")
        }
    }

    let mut config = default_config(Network::Regtest);
    config.real_time_sync_server_url = Some("https://example.com".to_string());

    let breez: Arc<dyn ExternalSigningSigner> = Arc::new(StubSigningSigner);
    let spark: Arc<dyn ExternalSparkSigner> = Arc::new(
        DefaultExternalSparkSigner::new(TEST_MNEMONIC.to_string(), None, Network::Regtest, None)
            .unwrap(),
    );

    let result = SdkBuilder::new_with_signing_only_signer(config, breez, spark)
        .with_default_storage(unique_storage_dir("signing-only-reject-rtsync"))
        .build()
        .await;
    match result {
        Err(SdkError::InvalidInput(_)) => {}
        Ok(_) => panic!("build must reject real-time sync for a signing-only signer"),
        Err(other) => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[tokio::test]
async fn wrap_session_store_stores_token_verbatim() {
    use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
    use spark_wallet::{Session, SessionStore, SessionStoreError};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    // Inner store that exposes the raw bytes the wrapper writes through.
    #[derive(Default)]
    struct InspectableInner {
        sessions: Mutex<HashMap<PublicKey, Session>>,
    }
    #[macros::async_trait]
    impl SessionStore for InspectableInner {
        async fn get_session(&self, key: &PublicKey) -> Result<Session, SessionStoreError> {
            self.sessions
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .ok_or(SessionStoreError::NotFound)
        }
        async fn set_session(
            &self,
            key: &PublicKey,
            session: Session,
        ) -> Result<(), SessionStoreError> {
            self.sessions.lock().unwrap().insert(*key, session);
            Ok(())
        }
    }
    fn key() -> PublicKey {
        let secp = Secp256k1::new();
        PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[3u8; 32]).unwrap())
    }

    let inner = Arc::new(InspectableInner::default());
    let store = super::wrap_session_store(Some(inner.clone()));
    let token = "bearer-token".to_string();
    store
        .set_session(
            &key(),
            Session {
                token: token.clone(),
                expiration: 1,
                refresh_token: None,
                refresh_token_expiration: None,
            },
        )
        .await
        .unwrap();

    // The SDK applies no encryption or tagging: the inner store holds the
    // token verbatim, and it round-trips through the caching wrapper.
    let raw = inner.sessions.lock().unwrap().get(&key()).cloned().unwrap();
    assert_eq!(raw.token, token, "the SDK must store the token as-is");
    assert_eq!(store.get_session(&key()).await.unwrap().token, token);
}

#[tokio::test]
async fn server_mode_rejects_stable_balance_config() {
    use crate::{SdkError, StableBalanceConfig, StableBalanceToken, default_server_config};

    let mut config = default_server_config(Network::Regtest);
    config.stable_balance_config = Some(StableBalanceConfig {
        tokens: vec![StableBalanceToken {
            label: "USDB".to_string(),
            token_identifier: REGTEST_TOKEN.to_string(),
        }],
        default_active_label: None,
        threshold_sats: None,
        max_slippage_bps: None,
    });

    let seed = test_seed();
    let result = SdkBuilder::new(config, seed).build().await;
    match result {
        Err(SdkError::InvalidInput(message)) => {
            assert!(message.contains("stable_balance_config"));
        }
        Err(err) => panic!("expected InvalidInput error, got {err:?}"),
        Ok(_) => panic!("expected server mode with Stable Balance config to fail"),
    }
}

#[tokio::test]
async fn server_mode_rejects_real_time_sync_server_url() {
    use crate::{SdkError, default_server_config};

    let mut config = default_server_config(Network::Regtest);
    config.real_time_sync_server_url = Some("https://example.com".to_string());

    let seed = test_seed();
    let result = SdkBuilder::new(config, seed).build().await;
    match result {
        Err(SdkError::InvalidInput(message)) => {
            assert!(message.contains("real_time_sync_server_url"));
        }
        Err(err) => panic!("expected InvalidInput error, got {err:?}"),
        Ok(_) => panic!("expected server mode with real_time_sync_server_url to fail"),
    }
}

#[tokio::test]
async fn server_mode_rejects_leaf_optimization_auto_enabled() {
    use crate::{SdkError, default_server_config};

    let mut config = default_server_config(Network::Regtest);
    config.leaf_optimization_config.auto_enabled = true;

    let seed = test_seed();
    let result = SdkBuilder::new(config, seed).build().await;
    match result {
        Err(SdkError::InvalidInput(message)) => {
            assert!(message.contains("leaf_optimization_config.auto_enabled"));
        }
        Err(err) => panic!("expected InvalidInput error, got {err:?}"),
        Ok(_) => panic!("expected server mode with optimization auto_enabled to fail"),
    }
}

#[tokio::test]
async fn server_mode_rejects_token_optimization_auto_enabled() {
    use crate::{SdkError, default_server_config};

    let mut config = default_server_config(Network::Regtest);
    config.token_optimization_config.auto_enabled = true;

    let seed = test_seed();
    let result = SdkBuilder::new(config, seed).build().await;
    match result {
        Err(SdkError::InvalidInput(message)) => {
            assert!(message.contains("token_optimization_config.auto_enabled"));
        }
        Err(err) => panic!("expected InvalidInput error, got {err:?}"),
        Ok(_) => panic!("expected server mode with optimization auto_enabled to fail"),
    }
}

// ---- proxy ----

fn test_proxy() -> crate::ProxyConfig {
    crate::ProxyConfig {
        host: "127.0.0.1".to_string(),
        port: 9050,
        username: None,
        password: None,
    }
}

/// Orchestra honours the proxy through the shared client.
#[test]
fn validate_accepts_proxy_with_cross_chain_config() {
    use crate::{CrossChainConfig, default_config};
    let mut config = default_config(Network::Mainnet);
    config.proxy = Some(test_proxy());
    config.cross_chain_config = Some(CrossChainConfig::default());

    assert!(config.validate().is_ok());
}

#[test]
fn validate_rejects_half_specified_proxy_credentials() {
    use crate::{SdkError, default_config};
    let mut config = default_config(Network::Mainnet);
    let mut proxy = test_proxy();
    proxy.username = Some("user".to_string());
    config.proxy = Some(proxy);

    match config.validate() {
        Err(SdkError::InvalidInput(m)) => assert!(
            m.contains("username and password"),
            "expected credential-pair rejection, got: {m}"
        ),
        other => panic!("expected a username without a password to fail, got {other:?}"),
    }
}

#[test]
fn validate_rejects_empty_proxy_host_and_zero_port() {
    use crate::{SdkError, default_config};
    let mut config = default_config(Network::Mainnet);

    let mut proxy = test_proxy();
    proxy.host = String::new();
    config.proxy = Some(proxy);
    assert!(matches!(config.validate(), Err(SdkError::InvalidInput(_))));

    let mut proxy = test_proxy();
    proxy.port = 0;
    config.proxy = Some(proxy);
    assert!(matches!(config.validate(), Err(SdkError::InvalidInput(_))));
}

/// A host that cannot appear in a URL authority has to be caught at
/// connect: the client build downstream would otherwise be the first
/// thing to notice, far from the config that caused it.
#[test]
fn validate_rejects_proxy_host_that_cannot_form_a_url() {
    use crate::{SdkError, default_config};
    for host in ["local host", "user@host", "socks5://127.0.0.1", "[::g]"] {
        let mut config = default_config(Network::Mainnet);
        let mut proxy = test_proxy();
        proxy.host = host.to_string();
        config.proxy = Some(proxy);

        match config.validate() {
            Err(SdkError::InvalidInput(m)) => {
                assert!(m.contains(host), "expected the host in the error, got: {m}");
            }
            other => panic!("expected host {host:?} to be rejected, got {other:?}"),
        }
    }
}

/// A bare IPv6 literal is bracketed before it reaches a URL, so it stays
/// valid rather than tripping the check above.
#[test]
fn validate_accepts_bare_ipv6_proxy_host() {
    use crate::default_config;
    let mut config = default_config(Network::Mainnet);
    let mut proxy = test_proxy();
    proxy.host = "::1".to_string();
    config.proxy = Some(proxy);

    assert!(config.validate().is_ok());
}

/// Balanced operator connections build their own connectors, so a proxy
/// there would silently open the extra channels direct.
#[tokio::test]
async fn shared_context_rejects_proxy_with_balanced_connections() {
    use crate::{SdkContextConfig, SdkError, new_shared_sdk_context};
    let result = new_shared_sdk_context(SdkContextConfig {
        proxy: Some(test_proxy()),
        connections_per_operator: Some(4),
        ..SdkContextConfig::new(Network::Regtest)
    })
    .await;

    match result.err() {
        Some(SdkError::InvalidInput(m)) => assert!(
            m.contains("connections_per_operator"),
            "expected balanced-connection rejection, got: {m}"
        ),
        other => panic!("expected proxy + balanced connections to fail, got {other:?}"),
    }
}

/// The context owns the shared clients, so a config that disagrees with it
/// would leave part of the traffic unproxied.
#[tokio::test]
async fn resolve_context_errors_on_proxy_mismatch() {
    use crate::{SdkContextConfig, default_config, new_shared_sdk_context};
    let mut config = default_config(Network::Regtest);
    config.proxy = Some(test_proxy());

    let ctx = new_shared_sdk_context(SdkContextConfig::new(Network::Regtest))
        .await
        .expect("regtest context");

    let err = super::resolve_context(Some(ctx), &config)
        .await
        .err()
        .expect("expected mismatch error");
    assert!(
        err.to_string().contains("proxy does not match"),
        "unexpected error: {err}"
    );
}

/// Regtest + `cross_chain_config` trips the Mainnet-only gate in
/// `Config::validate` before reaching the server-mode reject in
/// `build`. The server-mode gate is still in place (verified by the
/// inline check in `build`); this test pins the more specific failure.
#[tokio::test]
async fn build_rejects_cross_chain_config_on_regtest() {
    use crate::{CrossChainConfig, SdkError, default_config};
    let mut config = default_config(Network::Regtest);
    config.cross_chain_config = Some(CrossChainConfig::default());

    let seed = test_seed();
    let result = SdkBuilder::new(config, seed).build().await;
    match result {
        Err(SdkError::InvalidInput(m)) => {
            assert!(
                m.contains("only available on Mainnet"),
                "expected mainnet-only rejection, got: {m}"
            );
        }
        Err(err) => panic!("expected InvalidInput error, got {err:?}"),
        Ok(_) => panic!("expected regtest with cross_chain_config to fail"),
    }
}

/// Mainnet SDK with a caller-supplied Regtest context errors at `build()`:
/// the context has no JWT provider so the partner JWT would be silently
/// disabled.
#[tokio::test]
async fn build_errors_on_network_mismatch() {
    use crate::{SdkContextConfig, new_shared_sdk_context};
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("partner-key".to_string());
    let ctx = new_shared_sdk_context(SdkContextConfig {
        api_key: Some("partner-key".to_string()),
        ..SdkContextConfig::new(Network::Regtest)
    })
    .await
    .expect("regtest context");
    let err = SdkBuilder::new(config, test_seed())
        .with_shared_context(ctx)
        .with_default_storage("/tmp/breez-sdk-test-network-mismatch".to_string())
        .build()
        .await
        .err()
        .expect("expected network-mismatch error");
    assert!(
        err.to_string().contains("network/api_key do not match"),
        "unexpected error: {err}"
    );
}

/// Mainnet SDK with a Mainnet context whose `api_key` differs from
/// `Config`'s errors at `build()`: the JWT provider would sign with a
/// different key than the integrator intended.
#[tokio::test]
#[allow(clippy::manual_assert)]
async fn build_errors_on_api_key_mismatch() {
    use crate::{SdkContextConfig, new_shared_sdk_context};
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("intended-key".to_string());
    let ctx = new_shared_sdk_context(SdkContextConfig {
        api_key: Some("wrong-key".to_string()),
        ..SdkContextConfig::new(Network::Mainnet)
    })
    .await
    .expect("mainnet context");
    let err = SdkBuilder::new(config, test_seed())
        .with_shared_context(ctx)
        .with_default_storage("/tmp/breez-sdk-test-key-mismatch".to_string())
        .build()
        .await
        .err()
        .expect("expected api_key-mismatch error");
    assert!(
        err.to_string().contains("network/api_key do not match"),
        "unexpected error: {err}"
    );
}

const TEST_MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

fn test_seed() -> crate::Seed {
    crate::Seed::Mnemonic {
        mnemonic: TEST_MNEMONIC.to_string(),
        passphrase: None,
    }
}

fn unique_storage_dir(name: &str) -> String {
    std::env::temp_dir()
        .join(format!("breez-sdk-test-{}-{}", name, uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned()
}

/// Waits for the SDK object graph to be released. Background tasks drop
/// their `BreezSdk` clones asynchronously after the shutdown signal, so
/// poll briefly instead of asserting immediately after `drop`.
async fn assert_sdk_graph_freed(
    event_emitter: std::sync::Weak<crate::EventEmitter>,
    spark_wallet: std::sync::Weak<spark_wallet::SparkWallet>,
) {
    for _ in 0..100 {
        if event_emitter.upgrade().is_none() && spark_wallet.upgrade().is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "SDK object graph leaked after drop (EventEmitter alive: {}, SparkWallet alive: {})",
        event_emitter.upgrade().is_some(),
        spark_wallet.upgrade().is_some(),
    );
}

#[tokio::test]
async fn rewards_delegator_is_not_built_off_mainnet() {
    let sdk = SdkBuilder::new(default_config(Network::Regtest), test_seed())
        .with_default_storage(unique_storage_dir("rewards-off-mainnet"))
        .build()
        .await
        .expect("build should succeed");

    assert!(sdk.rewards_delegator.is_none());
    sdk.disconnect().await.expect("disconnect should succeed");
}

/// Regression test for <https://github.com/breez/spark-sdk/issues/947>:
/// each server-mode build → disconnect → drop lifecycle must release the
/// whole per-instance object graph.
#[tokio::test]
async fn server_mode_sdk_graph_is_freed_on_drop() {
    use crate::default_server_config;

    let config = default_server_config(Network::Regtest);
    let sdk = SdkBuilder::new(config, test_seed())
        .with_default_storage(unique_storage_dir("leak-server"))
        .build()
        .await
        .expect("server-mode build should succeed");

    let event_emitter = std::sync::Arc::downgrade(&sdk.event_emitter);
    let spark_wallet = std::sync::Arc::downgrade(&sdk.spark_wallet);

    sdk.disconnect().await.expect("disconnect should succeed");
    drop(sdk);

    assert_sdk_graph_freed(event_emitter, spark_wallet).await;
}

/// Network-dependent variant of `server_mode_sdk_graph_is_freed_on_drop`
/// that runs a real `sync_wallet` against the regtest operators before
/// dropping, proving the sync path retains nothing either.
#[tokio::test]
#[ignore = "requires network access to the regtest operators"]
async fn server_mode_sdk_graph_is_freed_on_drop_after_sync() {
    use crate::{SyncWalletRequest, default_server_config};

    let config = default_server_config(Network::Regtest);
    let sdk = SdkBuilder::new(config, test_seed())
        .with_default_storage(unique_storage_dir("leak-server-sync"))
        .build()
        .await
        .expect("server-mode build should succeed");

    let event_emitter = std::sync::Arc::downgrade(&sdk.event_emitter);
    let spark_wallet = std::sync::Arc::downgrade(&sdk.spark_wallet);

    sdk.sync_wallet(SyncWalletRequest {})
        .await
        .expect("sync_wallet should succeed");

    sdk.disconnect().await.expect("disconnect should succeed");
    drop(sdk);

    assert_sdk_graph_freed(event_emitter, spark_wallet).await;
}

/// Client-mode counterpart of the issue #947 regression test: after
/// `disconnect`, dropping the SDK must release the whole object graph.
#[tokio::test]
async fn client_mode_sdk_graph_is_freed_after_disconnect_and_drop() {
    let mut config = default_config(Network::Regtest);
    // Keep the build offline: no real-time sync connection and no
    // network-backed private-mode setup on startup.
    config.real_time_sync_server_url = None;
    config.private_enabled_default = false;

    let sdk = SdkBuilder::new(config, test_seed())
        .with_default_storage(unique_storage_dir("leak-client"))
        .build()
        .await
        .expect("client-mode build should succeed");

    let event_emitter = std::sync::Arc::downgrade(&sdk.event_emitter);
    let spark_wallet = std::sync::Arc::downgrade(&sdk.spark_wallet);

    tokio::time::timeout(std::time::Duration::from_secs(30), sdk.disconnect())
        .await
        .expect("disconnect should not hang")
        .expect("disconnect should succeed");
    drop(sdk);

    assert_sdk_graph_freed(event_emitter, spark_wallet).await;
}

/// An SDK the app releases without calling `disconnect` stops its
/// background tasks, which then release the object graph.
#[tokio::test]
async fn client_mode_sdk_graph_is_freed_when_dropped_without_disconnect() {
    let mut config = default_config(Network::Regtest);
    config.real_time_sync_server_url = None;
    config.private_enabled_default = false;

    let sdk = SdkBuilder::new(config, test_seed())
        .with_default_storage(unique_storage_dir("drop-client"))
        .build()
        .await
        .expect("client-mode build should succeed");

    let event_emitter = std::sync::Arc::downgrade(&sdk.event_emitter);
    let spark_wallet = std::sync::Arc::downgrade(&sdk.spark_wallet);
    drop(sdk);

    assert_sdk_graph_freed(event_emitter, spark_wallet).await;
}

/// Variant of the client-mode leak regression test with real-time sync
/// and stable balance enabled: the sync record handler and the conversion
/// worker hold the emitter strongly, so their tasks must release it on
/// `disconnect`.
#[tokio::test]
async fn client_mode_sdk_graph_is_freed_with_real_time_sync_enabled() {
    use crate::{StableBalanceConfig, StableBalanceToken};

    let mut config = default_config(Network::Regtest);
    // Unreachable sync server: the gRPC client connects lazily, so the
    // build succeeds offline and the sync tasks just retry in the
    // background until shutdown.
    config.real_time_sync_server_url = Some("http://127.0.0.1:9".to_string());
    config.private_enabled_default = false;
    // No active token, so the conversion worker spawns without making
    // network calls.
    config.stable_balance_config = Some(StableBalanceConfig {
        tokens: vec![StableBalanceToken {
            label: "USDB".to_string(),
            token_identifier: REGTEST_TOKEN.to_string(),
        }],
        default_active_label: None,
        threshold_sats: None,
        max_slippage_bps: None,
    });

    let sdk = SdkBuilder::new(config, test_seed())
        .with_default_storage(unique_storage_dir("leak-client-rtsync"))
        .build()
        .await
        .expect("client-mode build with real-time sync should succeed");

    let event_emitter = std::sync::Arc::downgrade(&sdk.event_emitter);
    let spark_wallet = std::sync::Arc::downgrade(&sdk.spark_wallet);

    tokio::time::timeout(std::time::Duration::from_secs(30), sdk.disconnect())
        .await
        .expect("disconnect should not hang")
        .expect("disconnect should succeed");
    drop(sdk);

    assert_sdk_graph_freed(event_emitter, spark_wallet).await;
}

/// Variant of the drop-without-disconnect test with real-time sync, stable
/// balance and private mode on, whose tasks must also stop when the app
/// releases the SDK.
#[tokio::test]
async fn client_mode_sdk_graph_is_freed_when_dropped_with_real_time_sync() {
    use crate::{StableBalanceConfig, StableBalanceToken};

    let mut config = default_config(Network::Regtest);
    // Unreachable sync server, as in the variant above.
    config.real_time_sync_server_url = Some("http://127.0.0.1:9".to_string());
    config.stable_balance_config = Some(StableBalanceConfig {
        tokens: vec![StableBalanceToken {
            label: "USDB".to_string(),
            token_identifier: REGTEST_TOKEN.to_string(),
        }],
        default_active_label: None,
        threshold_sats: None,
        max_slippage_bps: None,
    });

    let sdk = SdkBuilder::new(config, test_seed())
        .with_default_storage(unique_storage_dir("drop-client-rtsync"))
        .build()
        .await
        .expect("client-mode build with real-time sync should succeed");

    let event_emitter = std::sync::Arc::downgrade(&sdk.event_emitter);
    let spark_wallet = std::sync::Arc::downgrade(&sdk.spark_wallet);
    drop(sdk);

    assert_sdk_graph_freed(event_emitter, spark_wallet).await;
}

/// `disconnect` must unregister event listeners, so a listener that
/// references the SDK instance cannot keep it alive afterwards.
#[tokio::test]
async fn disconnect_unregisters_event_listeners() {
    use crate::{SdkEvent, default_server_config, events::EventListener};

    struct NoopListener;

    #[macros::async_trait]
    impl EventListener for NoopListener {
        async fn on_event(&self, _event: SdkEvent) {}
    }

    let storage_dir = std::env::temp_dir()
        .join(format!(
            "breez-sdk-test-listener-clear-{}",
            uuid::Uuid::new_v4()
        ))
        .to_string_lossy()
        .into_owned();
    let sdk = SdkBuilder::new(default_server_config(Network::Regtest), test_seed())
        .with_default_storage(storage_dir)
        .build()
        .await
        .expect("server-mode build should succeed");

    let id = sdk.add_event_listener(Box::new(NoopListener)).await;

    sdk.disconnect().await.expect("disconnect should succeed");

    assert!(
        !sdk.remove_event_listener(&id).await,
        "listener should already be unregistered by disconnect"
    );
}

/// Off mainnet there is no bridging client, and the Cash App bridges fail
/// with "Only available on mainnet".
#[tokio::test]
async fn bridging_client_is_mainnet_only() {
    use crate::{BridgeToCashAppRequest, CrossChainProvider, CrossChainRoutePair, SdkError};

    let storage_dir = std::env::temp_dir()
        .join(format!("breez-sdk-test-bridging-{}", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();
    let sdk = SdkBuilder::new(crate::default_server_config(Network::Regtest), test_seed())
        .with_default_storage(storage_dir)
        .build()
        .await
        .expect("server-mode build should succeed");

    assert!(matches!(
        sdk.get_bridging_client(),
        Err(SdkError::Generic(message)) if message == "Only available on mainnet"
    ));
    let bridge = sdk
        .bridge_to_cash_app(BridgeToCashAppRequest {
            recipient: "alice".to_string(),
            route: CrossChainRoutePair {
                provider: CrossChainProvider::Orchestra,
                chain: "base".to_string(),
                chain_id: None,
                asset: "USDC".to_string(),
                contract_address: None,
                decimals: 6,
                exact_out_eligible: false,
                accepted_assets: vec![],
                delivery_methods: vec![],
                requested_amount: None,
            },
            amount: 1_000_000,
            fee_policy: None,
            refund_address: "0x0000000000000000000000000000000000000001".to_string(),
            max_slippage_bps: None,
        })
        .await;
    assert!(
        matches!(bridge, Err(SdkError::Generic(message)) if message == "Only available on mainnet")
    );

    sdk.disconnect().await.expect("disconnect should succeed");
}

fn test_spark_signer() -> std::sync::Arc<dyn spark_wallet::SparkSigner> {
    use std::sync::Arc;

    let seed = test_seed();
    let seed_bytes = seed.to_bytes().unwrap();
    let master =
        spark_wallet::account_master_key(&seed_bytes, Network::Regtest.into(), None).unwrap();
    Arc::new(spark_wallet::SparkSignerAdapter::new(Arc::new(
        spark_wallet::DefaultSigner::from_master(master),
    )))
}

const REGTEST_TOKEN: &str = "btknrt14w46h2at4w46h2at4w46h2at4w46h2at4w46h2at4w46h2at4w4sh59f4v";

fn stable_balance_with(token_identifier: &str) -> crate::StableBalanceConfig {
    crate::StableBalanceConfig {
        tokens: vec![crate::StableBalanceToken {
            label: "USDB".to_string(),
            token_identifier: token_identifier.to_string(),
        }],
        default_active_label: None,
        threshold_sats: None,
        max_slippage_bps: None,
    }
}

fn assert_rejects_token(config: &crate::Config) {
    match config.validate() {
        Err(SdkError::InvalidInput(m)) => assert!(
            m.contains("bech32m"),
            "expected a token identifier rejection, got: {m}"
        ),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn validate_accepts_a_bech32m_stable_balance_token() {
    let mut config = crate::default_config(Network::Regtest);
    config.stable_balance_config = Some(stable_balance_with(REGTEST_TOKEN));
    assert!(config.validate().is_ok());
}

#[test]
fn validate_rejects_a_hex_stable_balance_token() {
    let mut config = crate::default_config(Network::Mainnet);
    config.stable_balance_config = Some(stable_balance_with(
        "3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca",
    ));
    assert_rejects_token(&config);
}

#[test]
fn validate_rejects_a_stable_balance_token_for_another_network() {
    let mut config = crate::default_config(Network::Regtest);
    config.stable_balance_config = Some(stable_balance_with(
        "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87",
    ));
    assert_rejects_token(&config);
}

fn with_slippage(mut config: crate::StableBalanceConfig, bps: u32) -> crate::StableBalanceConfig {
    config.max_slippage_bps = Some(bps);
    config
}

const MAINNET_USDB: &str = "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87";

#[test]
fn validate_rejects_stable_balance_slippage_below_the_mainnet_minimum() {
    let mut config = crate::default_config(Network::Mainnet);
    config.stable_balance_config = Some(with_slippage(stable_balance_with(MAINNET_USDB), 9));
    match config.validate() {
        Err(SdkError::InvalidInput(m)) => assert!(m.contains("at least 10"), "{m}"),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn validate_accepts_stable_balance_slippage_at_the_mainnet_minimum() {
    let mut config = crate::default_config(Network::Mainnet);
    config.stable_balance_config = Some(with_slippage(stable_balance_with(MAINNET_USDB), 10));
    assert!(config.validate().is_ok());
}

/// The Orchestra floor applies on mainnet only. Other networks do not convert.
#[test]
fn validate_accepts_low_stable_balance_slippage_off_mainnet() {
    let mut config = crate::default_config(Network::Regtest);
    config.stable_balance_config = Some(with_slippage(stable_balance_with(REGTEST_TOKEN), 1));
    assert!(config.validate().is_ok());
}

// ---- validate_server_mode ----

#[test]
fn validate_server_mode_ok_when_background_enabled() {
    use crate::{StableBalanceConfig, StableBalanceToken, default_server_config};
    let mut config = default_server_config(Network::Regtest);
    config.stable_balance_config = Some(StableBalanceConfig {
        tokens: vec![StableBalanceToken {
            label: "USDB".to_string(),
            token_identifier: REGTEST_TOKEN.to_string(),
        }],
        default_active_label: None,
        threshold_sats: None,
        max_slippage_bps: None,
    });
    config.real_time_sync_server_url = Some("https://example.com".to_string());
    config.leaf_optimization_config.auto_enabled = true;
    config.token_optimization_config.auto_enabled = true;
    // background_services_enabled = true → none of the gates fire.
    assert!(super::validate_server_mode(&config, true).is_ok());
}

#[test]
fn validate_server_mode_ok_in_server_mode_without_background_features() {
    use crate::default_server_config;
    let config = default_server_config(Network::Regtest);
    assert!(super::validate_server_mode(&config, false).is_ok());
}

#[test]
fn validate_server_mode_rejects_stable_balance_directly() {
    use crate::{StableBalanceConfig, StableBalanceToken, default_server_config};
    let mut config = default_server_config(Network::Regtest);
    config.stable_balance_config = Some(StableBalanceConfig {
        tokens: vec![StableBalanceToken {
            label: "USDB".to_string(),
            token_identifier: REGTEST_TOKEN.to_string(),
        }],
        default_active_label: None,
        threshold_sats: None,
        max_slippage_bps: None,
    });
    match super::validate_server_mode(&config, false) {
        Err(SdkError::InvalidInput(m)) => assert!(m.contains("stable_balance_config")),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn validate_server_mode_rejects_real_time_sync_directly() {
    use crate::default_server_config;
    let mut config = default_server_config(Network::Regtest);
    config.real_time_sync_server_url = Some("https://example.com".to_string());
    match super::validate_server_mode(&config, false) {
        Err(SdkError::InvalidInput(m)) => assert!(m.contains("real_time_sync_server_url")),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn validate_server_mode_rejects_leaf_auto_optimize_directly() {
    use crate::default_server_config;
    let mut config = default_server_config(Network::Regtest);
    config.leaf_optimization_config.auto_enabled = true;
    match super::validate_server_mode(&config, false) {
        Err(SdkError::InvalidInput(m)) => {
            assert!(m.contains("leaf_optimization_config.auto_enabled"));
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn validate_server_mode_rejects_token_auto_optimize_directly() {
    use crate::default_server_config;
    let mut config = default_server_config(Network::Regtest);
    config.token_optimization_config.auto_enabled = true;
    match super::validate_server_mode(&config, false) {
        Err(SdkError::InvalidInput(m)) => {
            assert!(m.contains("token_optimization_config.auto_enabled"));
        }
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

#[test]
fn validate_server_mode_rejects_cross_chain_directly() {
    use crate::{CrossChainConfig, default_server_config};
    let mut config = default_server_config(Network::Regtest);
    config.cross_chain_config = Some(CrossChainConfig::default());
    match super::validate_server_mode(&config, false) {
        Err(SdkError::InvalidInput(m)) => assert!(m.contains("Cross-chain config")),
        other => panic!("expected InvalidInput, got {other:?}"),
    }
}

// ---- finalize_spark_wallet_config ----

#[test]
fn finalize_spark_wallet_config_disabled_background_forces_leaf_auto_off() {
    let mut config = default_config(Network::Regtest);
    config.leaf_optimization_config.auto_enabled = true;
    let result = super::finalize_spark_wallet_config(&config, "test-agent", false, false).unwrap();
    assert!(!result.leaf_auto_optimize_enabled);
}

#[test]
fn finalize_spark_wallet_config_disabled_background_clears_token_auto_interval() {
    let mut config = default_config(Network::Regtest);
    config.token_optimization_config.auto_enabled = true;
    let result = super::finalize_spark_wallet_config(&config, "test-agent", false, false).unwrap();
    assert!(
        result
            .token_outputs_optimization_options
            .auto_optimize_interval
            .is_none()
    );
}

#[test]
fn finalize_spark_wallet_config_enabled_background_respects_leaf_auto_optimize() {
    let mut config = default_config(Network::Regtest);
    config.leaf_optimization_config.auto_enabled = true;
    let result = super::finalize_spark_wallet_config(&config, "test-agent", true, false).unwrap();
    assert!(result.leaf_auto_optimize_enabled);
}

#[test]
fn finalize_spark_wallet_config_applies_user_agent() {
    let config = default_config(Network::Regtest);
    let result = super::finalize_spark_wallet_config(&config, "my-app/1.0", true, false).unwrap();
    assert_eq!(
        result.service_provider_config.user_agent.as_deref(),
        Some("my-app/1.0")
    );
}

#[test]
fn finalize_spark_wallet_config_keeps_the_fee_ladder_off_for_a_remote_signer() {
    let mut config = default_config(Network::Regtest);
    let ladder = |config: &crate::Config, remote_signer| {
        super::finalize_spark_wallet_config(config, "test-agent", true, remote_signer)
            .map(|wallet_config| wallet_config.fee_ladder_enabled)
    };
    assert!(ladder(&config, false).unwrap());
    assert!(!ladder(&config, true).unwrap());

    config.watchtower_fee_ladder_enabled = Some(false);
    assert!(!ladder(&config, false).unwrap());
    assert!(!ladder(&config, true).unwrap());

    config.watchtower_fee_ladder_enabled = Some(true);
    assert!(ladder(&config, false).unwrap());
    assert!(matches!(
        ladder(&config, true),
        Err(SdkError::InvalidInput(_))
    ));
}

// ---- resolve_context ----

#[tokio::test]
async fn resolve_context_errors_on_network_mismatch() {
    use crate::{SdkContextConfig, new_shared_sdk_context};
    let config = default_config(Network::Mainnet);
    let ctx = new_shared_sdk_context(SdkContextConfig::new(Network::Regtest))
        .await
        .expect("regtest context");
    let err = super::resolve_context(Some(ctx), &config)
        .await
        .err()
        .expect("expected mismatch error");
    assert!(
        err.to_string().contains("network/api_key do not match"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn resolve_context_errors_on_api_key_mismatch() {
    use crate::{SdkContextConfig, new_shared_sdk_context};
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("intended-key".to_string());
    let ctx = new_shared_sdk_context(SdkContextConfig {
        api_key: Some("wrong-key".to_string()),
        ..SdkContextConfig::new(Network::Mainnet)
    })
    .await
    .expect("mainnet context");
    let err = super::resolve_context(Some(ctx), &config)
        .await
        .err()
        .expect("expected mismatch error");
    assert!(
        err.to_string().contains("network/api_key do not match"),
        "unexpected error: {err}"
    );
}

// ---- resolve_storage ----

#[tokio::test]
async fn resolve_storage_errors_when_neither_supplied() {
    use crate::{SdkContextConfig, new_shared_sdk_context};
    let config = default_config(Network::Regtest);
    let ctx = new_shared_sdk_context(SdkContextConfig::new(Network::Regtest))
        .await
        .expect("regtest context");
    let identity_public_key = test_spark_signer().get_identity_public_key().await.unwrap();
    let err = super::resolve_storage(None, &ctx, &identity_public_key, &config)
        .await
        .err()
        .expect("expected no-storage error");
    assert!(
        err.to_string().contains("No storage configured"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn resolve_storage_errors_when_supplied_on_both_builder_and_context() {
    use crate::{SdkContextConfig, default_storage, new_shared_sdk_context};
    let config = default_config(Network::Regtest);
    let ctx = new_shared_sdk_context(SdkContextConfig {
        storage: Some(default_storage(
            "/tmp/breez-sdk-test-resolve-storage-ctx".to_string(),
        )),
        ..SdkContextConfig::new(Network::Regtest)
    })
    .await
    .expect("regtest context");
    let identity_public_key = test_spark_signer().get_identity_public_key().await.unwrap();
    let builder_storage =
        default_storage("/tmp/breez-sdk-test-resolve-storage-builder".to_string());
    let err = super::resolve_storage(Some(builder_storage), &ctx, &identity_public_key, &config)
        .await
        .err()
        .expect("expected duplicate-storage error");
    assert!(
        err.to_string()
            .contains("storage is configured on both the SdkBuilder and the shared SdkContext"),
        "unexpected error: {err}"
    );
}
