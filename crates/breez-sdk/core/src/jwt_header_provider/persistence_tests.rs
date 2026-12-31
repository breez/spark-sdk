use super::*;
use crate::persist::sqlite::SqliteStorage;
use platform_utils::create_http_client;
use std::sync::atomic::{AtomicU32, Ordering};

/// Fresh on-disk `SQLite` storage in a unique temp directory.
fn temp_storage() -> Arc<dyn Storage> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("breez-jwt-test-{}", uuid::Uuid::new_v4()));
    Arc::new(SqliteStorage::new(&dir).expect("create sqlite storage"))
}

/// An `Inner` with the given storage (or none). The HTTP client is unused:
/// these tests exercise only the storage paths, which never fetch.
fn inner_with_storage(storage: Option<Arc<dyn Storage>>) -> Inner {
    let cell = OnceLock::new();
    if let Some(storage) = storage {
        let _ = cell.set(storage);
    }
    Inner {
        token: RwLock::new(None),
        api_key: "test-key".to_string(),
        storage: cell,
        http_client: create_http_client(Some("jwt-test")).expect("http client"),
        last_on_demand_fetch: tokio::sync::Mutex::new(None),
    }
}

#[tokio::test]
async fn store_then_load_round_trips_a_valid_token() {
    let inner = inner_with_storage(Some(temp_storage()));
    let token = make_jwt(u64::from(now()) + 3600);

    store_token(&inner, token.clone()).await;
    // Clear the in-memory copy so the reload must come from storage: this is
    // the warm-start path that `start(Some(storage))` re-enables.
    *inner.token.write().await = None;

    assert!(load_cached_token(&inner).await);
    assert_eq!(
        inner.token.read().await.as_ref().map(|c| c.token.clone()),
        Some(token)
    );
}

#[tokio::test]
async fn expired_persisted_token_is_not_loaded() {
    let storage = temp_storage();
    storage
        .set_cached_item(KEY_BREEZ_JWT.to_string(), make_jwt(1))
        .await
        .expect("persist token");
    let inner = inner_with_storage(Some(storage));

    assert!(!load_cached_token(&inner).await);
    assert!(inner.token.read().await.is_none());
}

#[tokio::test]
async fn store_without_storage_stays_in_memory_only() {
    // `start(None)` binds no storage: `store_token` updates the live token
    // but persists nothing, so a later provider has no warm-start to load.
    let inner = inner_with_storage(None);
    store_token(&inner, make_jwt(u64::from(now()) + 3600)).await;
    assert!(inner.token.read().await.is_some());
}

/// Fails every request, so the refresh task warns on its first fetch.
struct Unreachable;

#[macros::async_trait]
impl HttpClient for Unreachable {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        Err(platform_utils::HttpError::Connect(
            "unreachable".to_string(),
        ))
    }
    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        Err(platform_utils::HttpError::Connect(
            "unreachable".to_string(),
        ))
    }
    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        Err(platform_utils::HttpError::Connect(
            "unreachable".to_string(),
        ))
    }
}

/// Serves one fresh token, counting the fetches.
#[derive(Default)]
struct CountingJwtServer(Mutex<u32>);

#[macros::async_trait]
impl HttpClient for CountingJwtServer {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        let mut fetches = self.0.lock().unwrap();
        *fetches = fetches.saturating_add(1);
        drop(fetches);
        Ok(platform_utils::HttpResponse {
            status: 200,
            body: format!(r#"{{"token":"{}"}}"#, make_jwt(u64::from(now()) + 3600)),
            headers: HashMap::new(),
        })
    }
    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unimplemented!("the JWT is only fetched")
    }
    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unimplemented!("the JWT is only fetched")
    }
}

#[tokio::test]
async fn a_refresh_fetches_a_token_once_for_callers_close_together() {
    let server = Arc::new(CountingJwtServer::default());
    let provider = BreezJwtHeaderProvider::new("key".to_string(), server.clone());
    assert!(
        provider.headers().await.unwrap().is_empty(),
        "nothing loaded yet"
    );

    provider.renew().await.unwrap();
    assert!(
        provider
            .headers()
            .await
            .unwrap()
            .contains_key(PARTNER_ID_HEADER)
    );
    provider.renew().await.unwrap();
    assert_eq!(*server.0.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_failed_refresh_serves_no_token_rather_than_failing() {
    let provider = BreezJwtHeaderProvider::new("key".to_string(), Arc::new(Unreachable));
    provider.renew().await.unwrap();
    assert!(provider.headers().await.unwrap().is_empty());
}

/// Answers no request until `delay` has passed, then fails it.
struct Hanging {
    delay: Duration,
    requests: AtomicU32,
}

impl Hanging {
    fn for_a(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            delay,
            requests: AtomicU32::default(),
        })
    }
}

#[macros::async_trait]
impl HttpClient for Hanging {
    async fn get(
        &self,
        url: String,
        headers: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        Unreachable.get(url, headers).await
    }
    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unimplemented!("the JWT is only fetched")
    }
    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
        unimplemented!("the JWT is only fetched")
    }
}

/// A payment waits for the token, so it must not wait for as long as the server
/// hangs, nor may the next one start over.
#[tokio::test]
async fn a_refresh_gives_up_on_a_hanging_server_once_for_callers_close_together() {
    let server = Hanging::for_a(Duration::from_secs(3600));
    let mut inner = inner_with_storage(None);
    inner.http_client = server.clone();
    let renewals = async {
        renew_within(&inner, Duration::from_millis(50)).await;
        renew_within(&inner, Duration::from_millis(50)).await;
    };

    tokio::time::timeout(Duration::from_secs(5), renewals)
        .await
        .expect("the fetch is given up on");

    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

/// Callers that waited through a slow fetch find it recent only when it is
/// timed from its end.
#[tokio::test]
async fn a_refresh_is_timed_from_the_end_of_its_fetch() {
    let mut inner = inner_with_storage(None);
    inner.http_client = Hanging::for_a(Duration::from_millis(1_100));
    let started = u64::from(now());

    renew_within(&inner, Duration::from_secs(5)).await;

    let fetched_at = inner.last_on_demand_fetch.lock().await.unwrap();
    assert!(fetched_at > started, "{fetched_at} is not after {started}");
}

#[tokio::test]
async fn a_session_refresh_never_fetches_a_token() {
    let server = Arc::new(CountingJwtServer::default());
    let provider = BreezJwtHeaderProvider::new("key".to_string(), server.clone());
    assert!(provider.headers_refresh().await.unwrap().is_empty());
    assert_eq!(*server.0.lock().unwrap(), 0);
}

/// Records the instance of every warning the provider logs.
#[derive(Clone, Default)]
struct WarningInstances(Arc<Mutex<Vec<Option<String>>>>);

impl<S> tracing_subscriber::Layer<S> for WarningInstances
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        crate::logger::record_instance_id(attrs, id, &ctx);
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: tracing_subscriber::layer::Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() == tracing::Level::WARN
            && meta.target() == "breez_sdk_spark::jwt_header_provider"
        {
            let instance = crate::logger::event_instance_id(event, &ctx);
            self.0.lock().unwrap().push(instance);
        }
    }
}

#[tokio::test]
async fn refresh_task_keeps_no_instance_span() {
    use tracing_subscriber::layer::SubscriberExt;

    let warnings = WarningInstances::default();
    let _guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));
    let provider = BreezJwtHeaderProvider::new("key".to_string(), Arc::new(Unreachable));
    crate::logger::instance_span("alice").in_scope(|| provider.start(None));

    for _ in 0..100 {
        if !warnings.0.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let warnings = warnings.0.lock().unwrap().clone();
    assert!(!warnings.is_empty(), "the refresh task logged no warning");
    assert!(warnings.iter().all(Option::is_none), "got {warnings:?}");
}
