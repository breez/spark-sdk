use super::*;
use std::sync::Mutex;

fn make_jwt(exp: u64) -> String {
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
    let payload =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
    format!("{header}.{payload}.sig")
}

/// Cache without hydrator or persistence, pointed at an unreachable JWT
/// endpoint so any fetch fails fast.
fn test_cache(domains: &[(&str, Option<&str>)], default: Option<&str>) -> Arc<JwtCache> {
    test_cache_with_store(domains, default, None)
}

fn test_cache_with_store(
    domains: &[(&str, Option<&str>)],
    default: Option<&str>,
    store: Option<Arc<dyn JwtStore>>,
) -> Arc<JwtCache> {
    let map: HashMap<String, Option<String>> = domains
        .iter()
        .map(|(d, k)| ((*d).to_string(), k.map(str::to_string)))
        .collect();
    Arc::new(JwtCache {
        domains: Arc::new(RwLock::new(map)),
        default_key: default.map(str::to_string),
        cache: RwLock::new(HashMap::new()),
        default_token: RwLock::new(None),
        store,
        // Port 1 refuses instantly, so a fetch fails without real network.
        jwt_url: "http://127.0.0.1:1/api/jwt".to_string(),
        http: reqwest::Client::new(),
    })
}

async fn seed(cache: &JwtCache, domain: &str, exp: u64) {
    let api_key = cache
        .domains
        .read()
        .await
        .get(domain)
        .cloned()
        .flatten()
        .unwrap_or_default();
    cache.cache.write().await.insert(
        domain.to_string(),
        CachedToken {
            api_key,
            token: make_jwt(exp),
            exp,
        },
    );
}

async fn served(cache: &Arc<JwtCache>, domain: &str) -> Option<String> {
    cache
        .provider_for(domain.to_string())
        .headers()
        .await
        .unwrap()
        .get(PARTNER_JWT_HEADER)
        .cloned()
}

async fn served_default(cache: &Arc<JwtCache>) -> Option<String> {
    cache
        .default_provider()
        .headers()
        .await
        .unwrap()
        .get(PARTNER_JWT_HEADER)
        .cloned()
}

/// In-memory [`JwtStore`] indexed by domain.
#[derive(Default)]
struct MapStore(Mutex<HashMap<String, String>>);
#[async_trait::async_trait]
impl JwtStore for MapStore {
    async fn load_all(&self) -> Vec<(String, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(d, j)| (d.clone(), j.clone()))
            .collect()
    }
    async fn store(&self, domain: &str, jwt: &str) {
        self.0
            .lock()
            .unwrap()
            .insert(domain.to_string(), jwt.to_string());
    }
}

#[test]
fn test_jwt_exp() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    assert_eq!(jwt_exp(&make_jwt(9_999_999_999)).unwrap(), 9_999_999_999);
    assert!(jwt_exp("not.a.jwt").is_err());
    assert!(jwt_exp("onlyone").is_err());
    let no_exp = format!("h.{}.sig", URL_SAFE_NO_PAD.encode(r#"{"sub":"x"}"#));
    assert!(jwt_exp(&no_exp).is_err());
}

#[test]
fn test_backoff_secs() {
    assert_eq!(backoff_secs(0), 1);
    assert_eq!(backoff_secs(1), 2);
    assert_eq!(backoff_secs(2), 4);
    assert_eq!(backoff_secs(8), 256);
    assert_eq!(backoff_secs(20), BACKOFF_MAX_SECS);
    assert_eq!(backoff_secs(u32::MAX), BACKOFF_MAX_SECS);
}

#[tokio::test]
async fn serves_cached_token_for_its_domain() {
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    let exp = now_secs() + 3600;
    seed(&cache, "a.com", exp).await;
    assert_eq!(served(&cache, "a.com").await, Some(make_jwt(exp)));
}

#[tokio::test]
async fn token_within_skew_margin_not_served() {
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    seed(&cache, "a.com", now_secs() + 10).await;
    assert_eq!(served(&cache, "a.com").await, None);
}

#[tokio::test]
async fn headers_never_fetches_or_errs() {
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    let result = cache.provider_for("a.com".to_string()).headers().await;
    assert!(result.is_ok(), "headers() must never return Err");
    assert!(result.unwrap().is_empty());
}

#[tokio::test]
async fn unknown_or_expired_yields_empty() {
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    seed(&cache, "a.com", 1).await; // long past
    assert_eq!(served(&cache, "a.com").await, None);
    assert_eq!(served(&cache, "b.com").await, None);
}

#[tokio::test]
async fn providers_are_isolated_by_domain() {
    let cache = test_cache(&[("a.com", Some("key-a")), ("b.com", Some("key-b"))], None);
    let exp_a = now_secs() + 3600;
    let exp_b = now_secs() + 7200;
    seed(&cache, "a.com", exp_a).await;
    seed(&cache, "b.com", exp_b).await;
    assert_eq!(served(&cache, "a.com").await, Some(make_jwt(exp_a)));
    assert_eq!(served(&cache, "b.com").await, Some(make_jwt(exp_b)));
}

#[tokio::test]
async fn hydrate_drops_token_when_key_removed() {
    let cache = test_cache(&[("a.com", None)], None);
    seed(&cache, "a.com", now_secs() + 3600).await;
    cache.hydrate_once(&mut HydrateState::default()).await;
    assert!(cache.cache.read().await.get("a.com").is_none());
}

#[tokio::test]
async fn hydrate_keeps_token_and_backs_off_on_fetch_failure() {
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    let exp = now_secs() + 60; // within the refresh lead
    seed(&cache, "a.com", exp).await;
    let mut state = HydrateState::default();
    cache.hydrate_once(&mut state).await;
    assert_eq!(
        cache.cache.read().await.get("a.com").map(|t| t.exp),
        Some(exp)
    );
    assert!(state.per_domain.contains_key("a.com"));
}

#[tokio::test]
async fn hydrate_refetches_when_key_rotated() {
    // A far-from-expiry token counts as fresh only while the api key it was
    // fetched with still matches the domain's. Rotating the domain to a new
    // key makes it stale, so the hydrator attempts a refetch (which fails
    // against the unreachable endpoint, recording a backoff).
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    seed(&cache, "a.com", now_secs() + 3600).await; // tagged key-a
    let mut state = HydrateState::default();
    cache.hydrate_once(&mut state).await;
    assert!(
        state.per_domain.get("a.com").is_none_or(|b| b.attempt == 0),
        "a fresh same-key token must not be refetched"
    );

    cache
        .domains
        .write()
        .await
        .insert("a.com".to_string(), Some("key-b".to_string()));
    cache.hydrate_once(&mut state).await;
    assert!(
        state.per_domain["a.com"].attempt > 0,
        "a rotated key must trigger a refetch"
    );
}

#[tokio::test]
async fn hydrate_refreshes_the_default_key() {
    let cache = test_cache(&[("a.com", None)], Some("key-default"));
    let mut state = HydrateState::default();
    cache.hydrate_once(&mut state).await;
    // The default fetch failed (unreachable), so a backoff is recorded.
    assert!(state.default.attempt > 0);
}

#[tokio::test]
async fn hydrate_fetches_caches_serves_and_persists() {
    use axum::{Json, Router, routing::get};

    let exp = now_secs() + 3600;
    let token = make_jwt(exp);
    let response_token = token.clone();
    let app = Router::new().route(
        "/api/jwt",
        get(move || {
            let token = response_token.clone();
            async move { Json(serde_json::json!({ "token": token })) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let store: Arc<dyn JwtStore> = Arc::new(MapStore::default());
    let cache = Arc::new(JwtCache {
        domains: Arc::new(RwLock::new(HashMap::from([(
            "a.com".to_string(),
            Some("key-a".to_string()),
        )]))),
        default_key: None,
        cache: RwLock::new(HashMap::new()),
        default_token: RwLock::new(None),
        store: Some(Arc::clone(&store)),
        http: reqwest::Client::new(),
        jwt_url: format!("http://{addr}/api/jwt"),
    });

    cache.hydrate_once(&mut HydrateState::default()).await;

    assert_eq!(served(&cache, "a.com").await, Some(token.clone()));
    assert_eq!(store.load_all().await, vec![("a.com".to_string(), token)]);
}

#[tokio::test]
async fn an_oversized_jwt_response_is_refused() {
    use axum::{Router, routing::get};

    // A JWT endpoint answering with far more than a token wrapper.
    let huge = "x".repeat(MAX_JWT_RESPONSE_BYTES.saturating_mul(4));
    let app = Router::new().route(
        "/api/jwt",
        get(move || {
            let huge = huge.clone();
            async move { huge }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let err = fetch_jwt(
        &reqwest::Client::new(),
        &format!("http://{addr}/api/jwt"),
        "key-a",
    )
    .await
    .expect_err("an oversized body should be refused");
    assert!(
        err.contains("byte limit"),
        "expected the body-limit error, got {err}"
    );
}

#[tokio::test]
async fn load_persisted_loads_valid_skips_expired_and_without_api_key() {
    let store = Arc::new(MapStore::default());
    store.store("a.com", &make_jwt(now_secs() + 3600)).await; // valid + has key
    store.store("b.com", &make_jwt(1)).await; // expired + has key
    store.store("c.com", &make_jwt(now_secs() + 3600)).await; // valid but no key
    let cache = test_cache_with_store(
        &[
            ("a.com", Some("key-a")),
            ("b.com", Some("key-b")),
            ("c.com", None),
        ],
        None,
        Some(store),
    );

    cache.load_persisted().await;

    let c = cache.cache.read().await;
    assert!(c.contains_key("a.com"));
    assert!(!c.contains_key("b.com"));
    assert!(!c.contains_key("c.com"));
}

#[tokio::test]
async fn default_provider_serves_the_default_slot() {
    let cache = test_cache(&[("a.com", None)], Some("key-default"));
    let exp = now_secs() + 3600;
    *cache.default_token.write().await = Some(CachedToken {
        api_key: "key-default".to_string(),
        token: make_jwt(exp),
        exp,
    });
    assert_eq!(served_default(&cache).await, Some(make_jwt(exp)));
    // A domain with no api key of its own falls back to the default token.
    assert_eq!(served(&cache, "a.com").await, Some(make_jwt(exp)));
}

#[tokio::test]
async fn falls_back_to_default_until_own_token_is_cached() {
    let cache = test_cache(&[("a.com", Some("key-a"))], Some("key-default"));
    let default_exp = now_secs() + 3600;
    *cache.default_token.write().await = Some(CachedToken {
        api_key: "key-default".to_string(),
        token: make_jwt(default_exp),
        exp: default_exp,
    });
    // Its own token isn't cached yet (cold start): use the default rather
    // than leave the receive unattributed.
    assert_eq!(served(&cache, "a.com").await, Some(make_jwt(default_exp)));

    // Once its own token is cached, that wins over the default.
    let own_exp = now_secs() + 7200;
    seed(&cache, "a.com", own_exp).await;
    assert_eq!(served(&cache, "a.com").await, Some(make_jwt(own_exp)));
}

struct StubAuth;
#[async_trait::async_trait]
impl HeaderProvider for StubAuth {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        Ok(HashMap::from([(
            "authorization".to_string(),
            "Bearer session".to_string(),
        )]))
    }
}

#[tokio::test]
async fn composes_with_real_combined_header_provider() {
    use spark::header_provider::CombinedHeaderProvider;

    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    let exp = now_secs() + 3600;
    seed(&cache, "a.com", exp).await;

    let combined = CombinedHeaderProvider::new(vec![
        Arc::new(StubAuth) as Arc<dyn HeaderProvider>,
        cache.provider_for("a.com".to_string()) as Arc<dyn HeaderProvider>,
    ]);
    let headers = combined.headers().await.unwrap();
    assert_eq!(
        headers.get("authorization"),
        Some(&"Bearer session".to_string())
    );
    assert_eq!(headers.get(PARTNER_JWT_HEADER), Some(&make_jwt(exp)));
}

/// End-to-end check that a domain-bound provider carries attribution through
/// the real SSP dispatch.
#[tokio::test]
async fn ssp_request_carries_partner_jwt_for_its_domain() {
    use axum::{Json, Router, http::HeaderMap};
    use bitcoin::secp256k1::{PublicKey, Secp256k1, SecretKey};
    use spark::session_store::{InMemorySessionStore, Session, SessionStore};
    use spark::ssp::{RetryConfig, ServiceProvider, ServiceProviderConfig};
    use spark_wallet::{DefaultSigner, Network, SparkSignerAdapter};

    let captured: Arc<Mutex<Option<HeaderMap>>> = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&captured);
    let app = Router::new().fallback(move |headers: HeaderMap| {
        let sink = Arc::clone(&sink);
        async move {
            *sink.lock().unwrap() = Some(headers);
            Json(serde_json::json!({ "data": null }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let secp = Secp256k1::new();
    let identity = PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[1u8; 32]).unwrap());
    let session_store: Arc<dyn SessionStore> = Arc::new(InMemorySessionStore::default());
    session_store
        .set_session(
            &identity,
            Session {
                token: "sess".to_string(),
                expiration: 9_999_999_999,
                refresh_token: None,
                refresh_token_expiration: None,
            },
        )
        .await
        .unwrap();

    let exp = now_secs() + 3600;
    let cache = test_cache(&[("a.com", Some("key-a"))], None);
    seed(&cache, "a.com", exp).await;

    let signer = Arc::new(DefaultSigner::new(&[1u8; 32], Network::Regtest).unwrap());
    let ssp = ServiceProvider::new(
        ServiceProviderConfig {
            base_url: format!("http://{addr}"),
            schema_endpoint: Some("graphql".to_string()),
            identity_public_key: identity,
            user_agent: None,
            retry_config: RetryConfig::default(),
        },
        Arc::new(SparkSignerAdapter::new(signer)),
        session_store,
        Some(cache.provider_for("a.com".to_string()) as Arc<dyn HeaderProvider>),
    )
    .unwrap();

    let _ = ssp.get_swap_fee_estimate(1000).await;

    let headers = captured
        .lock()
        .unwrap()
        .take()
        .expect("server received a request");
    assert_eq!(
        headers
            .get(PARTNER_JWT_HEADER)
            .expect("x-partner-jwt present")
            .to_str()
            .unwrap(),
        make_jwt(exp).as_str()
    );
}
