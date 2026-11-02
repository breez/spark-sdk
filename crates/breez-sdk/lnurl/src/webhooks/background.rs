use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex, Semaphore};
use tracing::{debug, error, warn};

use bitcoin::hashes::{Hash, HashEngine, Hmac, HmacEngine, sha256};
use platform_utils::read_capped_text;
use reqwest::{StatusCode, redirect};

use super::config::WebhookConfigCache;
use super::repository::{WebhookDelivery, WebhookRepository};
use crate::time::now_millis;

/// HTTP header used for the HMAC-SHA256 signature on outgoing webhooks.
const SIGNATURE_HEADER: &str = "X-Breez-Signature";

/// Retry configuration.
const BASE_RETRY_DELAY_MS: i64 = 30_000; // 30 seconds
const RETRY_MULTIPLIER: f64 = 1.5;

/// Maximum number of concurrent in-flight webhook deliveries per domain.
const MAX_CONCURRENT_PER_DOMAIN: usize = 20;

/// Maximum length of error response body to store.
const MAX_ERROR_BODY_LEN: usize = 512;

/// Maximum error response body to read before truncating it for storage.
///
/// Sits above [`MAX_ERROR_BODY_LEN`] so an endpoint answering with a little
/// more than the stored length still yields a usable diagnostic. Anything past
/// it is dropped rather than buffered: the URL is partner-supplied, so the
/// body is attacker-sized, and truncating only after the whole body is in
/// memory would cap the stored string without bounding the allocation.
const MAX_ERROR_BODY_READ: usize = 64 * 1024;

/// Webhook request timeout in seconds.
const WEBHOOK_TIMEOUT_SECS: u64 = 30;

/// How often to run the webhook delivery cleanup (1 hour).
const CLEANUP_INTERVAL: tokio::time::Duration = tokio::time::Duration::from_hours(1);

/// Per-domain concurrency limiter for webhook delivery.
pub(crate) type DomainSemaphores = Arc<Mutex<HashMap<String, Arc<Semaphore>>>>;

/// Start all webhook-related background processors.
pub fn start_background_processor<DB>(
    db: DB,
    http_client: reqwest::Client,
    trigger_rx: tokio::sync::watch::Receiver<()>,
    webhook_delivery_ttl_days: u32,
    config_cache: WebhookConfigCache,
) where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    tokio::spawn(webhook_delivery_processor(
        db.clone(),
        http_client,
        trigger_rx,
        config_cache,
    ));
    tokio::spawn(webhook_cleanup_processor(db, webhook_delivery_ttl_days));
}

/// The HTTP client that delivers webhooks. Without `allow_insecure_urls` it
/// sends only to https URLs, also after a redirect.
pub(crate) fn webhook_client(allow_insecure_urls: bool) -> reqwest::Result<reqwest::Client> {
    let redirects = redirect::Policy::custom(|attempt| match attempt.status() {
        StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => {
            redirect::Policy::default().redirect(attempt)
        }
        // After a 301, 302 or 303 reqwest would send a GET without the body.
        _ => attempt.stop(),
    });
    reqwest::Client::builder()
        .https_only(!allow_insecure_urls)
        .redirect(redirects)
        // The Referer header contains the query string of the partner's URL.
        .referer(false)
        .build()
}

/// Calculate the next retry delay with exponential backoff.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(crate) fn next_retry_delay(retry_count: i32) -> i64 {
    (BASE_RETRY_DELAY_MS as f64 * RETRY_MULTIPLIER.powi(retry_count)) as i64
}

/// Start the webhook delivery processor.
async fn webhook_delivery_processor<DB>(
    db: DB,
    http_client: reqwest::Client,
    mut trigger_rx: tokio::sync::watch::Receiver<()>,
    config_cache: WebhookConfigCache,
) where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    debug!("Webhook delivery processor started");

    let domain_semaphores: DomainSemaphores = Arc::new(Mutex::new(HashMap::new()));

    // Process any pending items on startup
    process_pending_webhook_deliveries(&db, &http_client, &domain_semaphores, &config_cache).await;

    // Wait for triggers
    loop {
        tokio::select! {
            result = trigger_rx.changed() => {
                if result.is_err() {
                    debug!("Webhook delivery processor trigger channel closed, exiting");
                    return;
                }
            }
            () = tokio::time::sleep(tokio::time::Duration::from_mins(1)) => {}
        }

        process_pending_webhook_deliveries(&db, &http_client, &domain_semaphores, &config_cache)
            .await;
    }
}

/// Start the webhook cleanup processor.
async fn webhook_cleanup_processor<DB>(db: DB, webhook_delivery_ttl_days: u32)
where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let ttl_ms = i64::from(webhook_delivery_ttl_days).saturating_mul(24 * 60 * 60 * 1000);
    let mut cleanup_interval = tokio::time::interval(CLEANUP_INTERVAL);

    loop {
        cleanup_interval.tick().await;
        cleanup_old_webhook_deliveries(&db, ttl_ms).await;
    }
}

/// Delete webhook deliveries older than the configured TTL. Applies to both
/// succeeded and failed deliveries, serving as the final retention window for
/// audit/debugging purposes.
async fn cleanup_old_webhook_deliveries<DB>(db: &DB, ttl_ms: i64)
where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let cutoff = now_millis().saturating_sub(ttl_ms);
    match db.delete_webhook_deliveries_older_than(cutoff).await {
        Ok(0) => {}
        Ok(count) => debug!("Cleaned up {count} old webhook deliveries"),
        Err(e) => error!("Failed to clean up old webhook deliveries: {e}"),
    }
}

/// Get or create the semaphore for a given domain.
async fn get_semaphore(semaphores: &DomainSemaphores, domain: &str) -> Arc<Semaphore> {
    let mut map = semaphores.lock().await;
    Arc::clone(
        map.entry(domain.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_PER_DOMAIN))),
    )
}

/// Claim and deliver pending webhooks. The query returns at most one
/// delivery per domain, so one slow domain cannot starve others.
pub(crate) async fn process_pending_webhook_deliveries<DB>(
    db: &DB,
    http_client: &reqwest::Client,
    domain_semaphores: &DomainSemaphores,
    config_cache: &WebhookConfigCache,
) where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let deliveries = match db.take_pending_webhook_deliveries().await {
        Ok(d) => d,
        Err(e) => {
            error!("Failed to claim webhook deliveries: {}", e);
            return;
        }
    };

    if deliveries.is_empty() {
        return;
    }

    debug!("Claimed {} webhook deliveries", deliveries.len());

    let mut unclaim_ids = Vec::new();

    for delivery in deliveries {
        let sem = get_semaphore(domain_semaphores, &delivery.domain).await;

        if let Ok(permit) = sem.clone().try_acquire_owned() {
            let db = db.clone();
            let client = http_client.clone();
            let config_cache = Arc::clone(config_cache);
            tokio::spawn(async move {
                process_webhook_delivery(&db, &client, &delivery, &config_cache).await;
                drop(permit);
            });
        } else {
            unclaim_ids.push(delivery.id);
        }
    }

    if !unclaim_ids.is_empty() {
        debug!("Unclaiming {} webhook deliveries", unclaim_ids.len());
        if let Err(e) = db.unclaim_webhook_deliveries(&unclaim_ids).await {
            error!("Failed to unclaim webhook deliveries: {}", e);
        }
    }
}

/// Process a single webhook delivery attempt.
async fn process_webhook_delivery<DB>(
    db: &DB,
    http_client: &reqwest::Client,
    delivery: &WebhookDelivery,
    config_cache: &WebhookConfigCache,
) where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let config = config_cache.read().await.get(&delivery.domain).cloned();

    let Some(config) = config else {
        // No webhook config for this domain.
        if delivery.url.is_some() {
            // Previously attempted — park the delivery so it's preserved for
            // audit but never picked up again.
            debug!(
                "Webhook delivery {} for domain '{}': config removed, parking",
                delivery.id, delivery.domain
            );
            if let Err(e) = db.park_webhook_delivery(delivery.id).await {
                error!("Failed to park webhook delivery {}: {}", delivery.id, e);
            }
        } else {
            // Never attempted — delete the delivery.
            debug!(
                "Webhook delivery {} for domain '{}': no config, deleting",
                delivery.id, delivery.domain
            );
            if let Err(e) = db.delete_webhook_delivery(delivery.id).await {
                error!("Failed to delete webhook delivery {}: {}", delivery.id, e);
            }
        }
        return;
    };

    let now = now_millis();

    match send_webhook(http_client, &config.url, &delivery.payload, &config.secret).await {
        Ok(()) => {
            debug!("Webhook delivery {} succeeded", delivery.id);
            if let Err(e) = db
                .update_webhook_delivery_success(delivery.id, now, &config.url)
                .await
            {
                error!(
                    "Failed to update webhook delivery success {}: {}",
                    delivery.id, e
                );
            }
        }
        Err(WebhookError { status_code, body }) => {
            warn!(
                "Webhook delivery {} failed: status={:?}",
                delivery.id, status_code
            );

            let retry_count = delivery.retry_count.saturating_add(1);
            let next_retry_at = now.saturating_add(next_retry_delay(retry_count));

            if let Err(e) = db
                .update_webhook_delivery_failure(
                    delivery.id,
                    retry_count,
                    next_retry_at,
                    status_code,
                    body.as_deref(),
                    &config.url,
                )
                .await
            {
                error!(
                    "Failed to update webhook delivery failure {}: {}",
                    delivery.id, e
                );
            }
        }
    }
}

struct WebhookError {
    status_code: Option<i32>,
    body: Option<String>,
}

async fn send_webhook(
    http_client: &reqwest::Client,
    url: &str,
    payload_json: &str,
    secret: &str,
) -> Result<(), WebhookError> {
    let mut engine = HmacEngine::<sha256::Hash>::new(secret.as_bytes());
    engine.input(payload_json.as_bytes());
    let hmac: Hmac<sha256::Hash> = Hmac::from_engine(engine);
    let signature_hex = hex::encode(hmac.to_byte_array());

    let response = http_client
        .post(url)
        .header("Content-Type", "application/json")
        .header(SIGNATURE_HEADER, &signature_hex)
        .body(payload_json.to_string())
        .timeout(tokio::time::Duration::from_secs(WEBHOOK_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|e| {
            // The row stores the URL already, and a long one would leave no
            // room for the reason.
            let reason = format!("{:#}", anyhow::Error::from(e.without_url()));
            WebhookError {
                status_code: None,
                body: Some(truncate_string(&reason, MAX_ERROR_BODY_LEN)),
            }
        })?;

    let status = response.status();
    if status.is_success() {
        return Ok(());
    }

    let location = response.headers().get(reqwest::header::LOCATION);
    let body = match location.filter(|_| status.is_redirection()) {
        Some(location) => {
            let location = String::from_utf8_lossy(location.as_bytes());
            let target = match response.url().join(&location) {
                Ok(url) => url.to_string(),
                Err(_) => location.into_owned(),
            };
            Some(format!(
                "the server did not follow the redirect to {target}"
            ))
        }
        None => read_capped_text(response, MAX_ERROR_BODY_READ).await.ok(),
    };
    let body = body.map(|b| truncate_string(&b, MAX_ERROR_BODY_LEN));

    Err(WebhookError {
        status_code: Some(i32::from(status.as_u16())),
        body,
    })
}

fn truncate_string(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        return s.to_string();
    }
    let end = s.floor_char_boundary(max_len);
    format!("{}...", &s[..end])
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use axum::Router;
    use axum::routing::{any, post};
    use spark_postgres::deadpool_postgres::Pool;
    use spark_postgres::tokio_postgres::Row;
    use testcontainers::ContainerAsync;
    use testcontainers_modules::postgres::Postgres;
    use tokio::sync::{RwLock, Semaphore};

    use super::*;
    use crate::webhooks::WebhookRepository;
    use crate::webhooks::repository::{NewWebhookDelivery, WebhookConfig};

    // ── Test helpers ────────────────────────────────────────────────────

    const TEST_DOMAIN: &str = "test.example.com";
    const TEST_SECRET: &str = "test_webhook_secret";

    async fn setup_test_db() -> (
        ContainerAsync<Postgres>,
        crate::postgresql::LnurlRepository,
        Pool,
    ) {
        let (container, pool) = crate::test_support::test_pool().await;
        let db = crate::postgresql::LnurlRepository::new(pool.clone());
        (container, db, pool)
    }

    async fn insert_delivery(db: &impl WebhookRepository, identifier: &str, domain: &str) {
        let delivery = NewWebhookDelivery {
            identifier: identifier.to_string(),
            domain: domain.to_string(),
            payload: r#"{"event":"invoice.paid","id":"test123"}"#.to_string(),
        };
        db.insert_webhook_deliveries(&[delivery]).await.unwrap();
    }

    async fn insert_domain_webhook(pool: &Pool, domain: &str, url: &str, secret: &str) {
        pool.get()
            .await
            .unwrap()
            .execute(
                "INSERT INTO domain_webhooks (domain, url, webhook_secret)
                 VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
                &[&domain, &url, &secret],
            )
            .await
            .unwrap();
    }

    async fn get_delivery_by_identifier(pool: &Pool, identifier: &str) -> Row {
        pool.get()
            .await
            .unwrap()
            .query_one(
                "SELECT id, identifier, domain, url, payload, created_at, succeeded_at,
                        retry_count, next_retry_at, claimed_at,
                        last_error_status_code, last_error_body
                 FROM webhook_deliveries WHERE identifier = $1",
                &[&identifier],
            )
            .await
            .unwrap()
    }

    const POLL_INTERVAL: Duration = Duration::from_millis(25);
    const POLL_TIMEOUT: Duration = Duration::from_secs(10);

    /// Polls `check` until it yields a value, panicking once `POLL_TIMEOUT`
    /// elapses.
    ///
    /// `process_pending_webhook_deliveries` spawns each delivery onto its own
    /// task and returns without awaiting it, so an outcome has to be waited
    /// for rather than read after a fixed sleep.
    async fn wait_for<T, F, Fut>(description: &str, check: F) -> T
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Option<T>>,
    {
        let started = tokio::time::Instant::now();
        loop {
            if let Some(value) = check().await {
                return value;
            }
            assert!(
                started.elapsed() < POLL_TIMEOUT,
                "timed out after {POLL_TIMEOUT:?} waiting for {description}"
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Polls the delivery row for `identifier` until `predicate` accepts it.
    async fn wait_for_delivery<F>(
        pool: &Pool,
        identifier: &str,
        description: &str,
        predicate: F,
    ) -> Row
    where
        F: Fn(&Row) -> bool,
    {
        wait_for(description, || async {
            let row = get_delivery_by_identifier(pool, identifier).await;
            predicate(&row).then_some(row)
        })
        .await
    }

    fn new_semaphores() -> DomainSemaphores {
        Arc::new(tokio::sync::Mutex::new(HashMap::new()))
    }

    fn config_cache_with(domain: &str, url: &str, secret: &str) -> WebhookConfigCache {
        let mut map = HashMap::new();
        map.insert(
            domain.to_string(),
            WebhookConfig {
                domain: domain.to_string(),
                url: url.to_string(),
                secret: secret.to_string(),
            },
        );
        Arc::new(RwLock::new(map))
    }

    fn empty_config_cache() -> WebhookConfigCache {
        Arc::new(RwLock::new(HashMap::new()))
    }

    /// Start a mock HTTP server. Returns the base URL (e.g. `http://127.0.0.1:12345`).
    async fn start_mock_server(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// Start a mock HTTP server that answers every request to `/hook` with a
    /// 200 and counts them. Returns its base URL and the count.
    async fn start_counting_server() -> (String, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let router = Router::new().route(
            "/hook",
            any({
                let requests = Arc::clone(&requests);
                move || {
                    requests.fetch_add(1, Ordering::SeqCst);
                    async { axum::http::StatusCode::OK }
                }
            }),
        );
        (start_mock_server(router).await, requests)
    }

    /// Start a mock HTTP server that redirects every request to `location`.
    /// Returns the URL to post to.
    async fn start_redirecting_server(status: axum::http::StatusCode, location: String) -> String {
        let router = Router::new().route(
            "/hook",
            post(move || {
                let location = location.clone();
                async move { (status, [(axum::http::header::LOCATION, location)]) }
            }),
        );
        format!("{}/hook", start_mock_server(router).await)
    }

    /// A client that delivers to the mock servers, which serve plain http.
    fn local_client() -> reqwest::Client {
        webhook_client(true).expect("build webhook client")
    }

    // ── Tests ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn successful_delivery_marks_succeeded() {
        let (_pg, db, pool) = setup_test_db().await;

        let router = Router::new().route("/hook", post(|| async { axum::http::StatusCode::OK }));
        let base_url = start_mock_server(router).await;
        let url = format!("{base_url}/hook");

        insert_domain_webhook(&pool, TEST_DOMAIN, &url, TEST_SECRET).await;
        insert_delivery(&db, "success_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = config_cache_with(TEST_DOMAIN, &url, TEST_SECRET);

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "success_1", "the delivery to succeed", |row| {
            row.try_get::<_, Option<i64>>("succeeded_at")
                .unwrap()
                .is_some()
        })
        .await;
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();
        let retry_count: i32 = row.try_get("retry_count").unwrap();
        let stored_url: Option<String> = row.try_get("url").unwrap();

        assert!(succeeded_at.is_some(), "succeeded_at should be set");
        assert_eq!(retry_count, 0, "retry_count should be 0");
        assert_eq!(
            stored_url.as_deref(),
            Some(url.as_str()),
            "url should be stored"
        );
    }

    #[tokio::test]
    async fn server_error_causes_retry() {
        let (_pg, db, pool) = setup_test_db().await;

        let router = Router::new().route(
            "/hook",
            post(|| async {
                (
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal Server Error",
                )
            }),
        );
        let base_url = start_mock_server(router).await;
        let url = format!("{base_url}/hook");

        insert_domain_webhook(&pool, TEST_DOMAIN, &url, TEST_SECRET).await;
        insert_delivery(&db, "error_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = config_cache_with(TEST_DOMAIN, &url, TEST_SECRET);

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "error_1", "the delivery to be retried", |row| {
            row.try_get::<_, i32>("retry_count").unwrap() == 1
        })
        .await;
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();
        let retry_count: i32 = row.try_get("retry_count").unwrap();
        let next_retry_at: i64 = row.try_get("next_retry_at").unwrap();
        let last_error_status_code: Option<i32> = row.try_get("last_error_status_code").unwrap();
        let last_error_body: Option<String> = row.try_get("last_error_body").unwrap();

        assert!(succeeded_at.is_none(), "succeeded_at should be NULL");
        assert_eq!(retry_count, 1, "retry_count should be 1");
        assert!(
            next_retry_at > now_millis(),
            "next_retry_at should be in the future"
        );
        assert_eq!(last_error_status_code, Some(500));
        assert_eq!(last_error_body.as_deref(), Some("Internal Server Error"));
    }

    #[tokio::test]
    async fn connection_error_causes_retry() {
        let (_pg, db, pool) = setup_test_db().await;

        // Port 1 — nothing is listening there.
        let url = "http://127.0.0.1:1/hook";
        insert_domain_webhook(&pool, TEST_DOMAIN, url, TEST_SECRET).await;
        insert_delivery(&db, "conn_err_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = config_cache_with(TEST_DOMAIN, url, TEST_SECRET);

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "conn_err_1", "the delivery to be retried", |row| {
            row.try_get::<_, i32>("retry_count").unwrap() == 1
        })
        .await;
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();
        let retry_count: i32 = row.try_get("retry_count").unwrap();
        let last_error_status_code: Option<i32> = row.try_get("last_error_status_code").unwrap();
        let last_error_body: Option<String> = row.try_get("last_error_body").unwrap();

        assert!(succeeded_at.is_none(), "succeeded_at should be NULL");
        assert_eq!(retry_count, 1, "retry_count should be 1");
        assert!(
            last_error_status_code.is_none(),
            "no HTTP response means no status code"
        );
        assert!(
            last_error_body.is_some(),
            "error body should contain the connection error description"
        );
    }

    #[tokio::test]
    async fn failed_delivery_is_retried_and_succeeds() {
        let (_pg, db, pool) = setup_test_db().await;

        let counter = Arc::new(AtomicUsize::new(0));

        let router = Router::new().route(
            "/hook",
            post({
                let counter = Arc::clone(&counter);
                move || {
                    let counter = Arc::clone(&counter);
                    async move {
                        let n = counter.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "oops")
                        } else {
                            (axum::http::StatusCode::OK, "ok")
                        }
                    }
                }
            }),
        );
        let base_url = start_mock_server(router).await;
        let url = format!("{base_url}/hook");

        insert_domain_webhook(&pool, TEST_DOMAIN, &url, TEST_SECRET).await;
        insert_delivery(&db, "retry_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = config_cache_with(TEST_DOMAIN, &url, TEST_SECRET);

        // First attempt — should fail.
        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "retry_1", "the first attempt to fail", |row| {
            row.try_get::<_, i32>("retry_count").unwrap() == 1
        })
        .await;
        let retry_count: i32 = row.try_get("retry_count").unwrap();
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();
        assert_eq!(retry_count, 1);
        assert!(succeeded_at.is_none());

        // Manually make the delivery eligible for retry by setting next_retry_at to now.
        let id: i64 = row.try_get("id").unwrap();
        pool.get()
            .await
            .unwrap()
            .execute(
                "UPDATE webhook_deliveries SET next_retry_at = $1, claimed_at = NULL WHERE id = $2",
                &[&now_millis(), &id],
            )
            .await
            .unwrap();

        // Second attempt — should succeed.
        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "retry_1", "the retry to succeed", |row| {
            row.try_get::<_, Option<i64>>("succeeded_at")
                .unwrap()
                .is_some()
        })
        .await;
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();
        assert!(
            succeeded_at.is_some(),
            "delivery should have succeeded on retry"
        );
    }

    #[tokio::test]
    async fn error_body_is_truncated() {
        let (_pg, db, pool) = setup_test_db().await;

        let long_body: String = "x".repeat(1000);
        let router = Router::new().route(
            "/hook",
            post({
                let long_body = long_body.clone();
                move || {
                    let body = long_body.clone();
                    async move { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, body) }
                }
            }),
        );
        let base_url = start_mock_server(router).await;
        let url = format!("{base_url}/hook");

        insert_domain_webhook(&pool, TEST_DOMAIN, &url, TEST_SECRET).await;
        insert_delivery(&db, "truncate_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = config_cache_with(TEST_DOMAIN, &url, TEST_SECRET);

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "truncate_1", "the error body to be stored", |row| {
            row.try_get::<_, Option<String>>("last_error_body")
                .unwrap()
                .is_some()
        })
        .await;
        let last_error_body: Option<String> = row.try_get("last_error_body").unwrap();
        let body = last_error_body.expect("error body should be present");

        // 512 chars + "..." = 515 max
        assert!(
            body.len() <= 515,
            "error body should be at most 515 chars, got {}",
            body.len()
        );
        assert!(
            body.ends_with("..."),
            "truncated body should end with '...'"
        );
    }

    #[tokio::test]
    async fn failure_with_a_nul_in_the_error_body_is_recorded() {
        let (_pg, db, pool) = setup_test_db().await;

        let router = Router::new().route(
            "/hook",
            post(|| async { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "bad\0body") }),
        );
        let url = format!("{}/hook", start_mock_server(router).await);
        insert_delivery(&db, "nul_1", TEST_DOMAIN).await;

        let config = config_cache_with(TEST_DOMAIN, &url, TEST_SECRET);
        process_pending_webhook_deliveries(&db, &local_client(), &new_semaphores(), &config).await;

        let row = wait_for_delivery(&pool, "nul_1", "the failure to be recorded", |row| {
            row.try_get::<_, i32>("retry_count").unwrap() == 1
        })
        .await;
        let last_error_body: Option<String> = row.try_get("last_error_body").unwrap();
        assert_eq!(last_error_body.as_deref(), Some("badbody"));
    }

    /// Serves `body` on `/hook` with a 500 and returns the delivery error.
    ///
    /// Drives `send_webhook` directly: the cap is in the response read, so this
    /// needs no database or background worker.
    async fn error_from_hook_returning(body: String) -> WebhookError {
        let router = Router::new().route(
            "/hook",
            post(move || {
                let body = body.clone();
                async move { (axum::http::StatusCode::INTERNAL_SERVER_ERROR, body) }
            }),
        );
        let base_url = start_mock_server(router).await;
        send_webhook(
            &reqwest::Client::new(),
            &format!("{base_url}/hook"),
            "{}",
            TEST_SECRET,
        )
        .await
        .expect_err("a 500 should be reported as a delivery error")
    }

    #[tokio::test]
    async fn oversized_error_body_is_dropped_rather_than_buffered() {
        let huge = "x".repeat(MAX_ERROR_BODY_READ.saturating_mul(4));
        let err = error_from_hook_returning(huge).await;

        assert_eq!(err.status_code, Some(500));
        assert!(
            err.body.is_none(),
            "an oversized body should be dropped, got {:?} chars",
            err.body.map(|b| b.len())
        );
    }

    #[tokio::test]
    async fn error_body_past_the_stored_length_still_yields_a_diagnostic() {
        // Between MAX_ERROR_BODY_LEN and MAX_ERROR_BODY_READ: still truncated
        // for storage rather than refused.
        let body = "x".repeat(MAX_ERROR_BODY_LEN.saturating_mul(4));
        let err = error_from_hook_returning(body).await;

        let stored = err.body.expect("body within the read cap should be kept");
        assert!(stored.ends_with("..."), "expected a truncated body");
        assert!(stored.len() <= MAX_ERROR_BODY_LEN.saturating_add(3));
    }

    #[tokio::test]
    async fn exponential_backoff_delays() {
        assert_eq!(next_retry_delay(0), 30_000);
        assert_eq!(next_retry_delay(1), 45_000);

        // retry 5: 30_000 * 1.5^5 = 30_000 * 7.59375 = 227_812.5 → 227_812
        let delay5 = next_retry_delay(5);
        assert!(
            (227_812..=227_813).contains(&delay5),
            "retry 5 delay should be ~227_812, got {delay5}"
        );

        // Very high retry counts keep growing (no cap).
        assert!(next_retry_delay(100) > next_retry_delay(5));
    }

    #[tokio::test]
    async fn slow_server_does_not_block_fast_server() {
        let (_pg, db, pool) = setup_test_db().await;

        let slow_domain = "slow.example.com";
        let fast_domain = "fast.example.com";

        // Slow server: sleeps 2 seconds before responding.
        let slow_router = Router::new().route(
            "/hook",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                axum::http::StatusCode::OK
            }),
        );
        let slow_url = format!("{}/hook", start_mock_server(slow_router).await);

        // Fast server: responds immediately.
        let fast_router =
            Router::new().route("/hook", post(|| async { axum::http::StatusCode::OK }));
        let fast_url = format!("{}/hook", start_mock_server(fast_router).await);

        insert_domain_webhook(&pool, slow_domain, &slow_url, TEST_SECRET).await;
        insert_domain_webhook(&pool, fast_domain, &fast_url, TEST_SECRET).await;
        insert_delivery(&db, "slow_1", slow_domain).await;
        insert_delivery(&db, "fast_1", fast_domain).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let mut config_map = HashMap::new();
        config_map.insert(
            slow_domain.to_string(),
            WebhookConfig {
                domain: slow_domain.to_string(),
                url: slow_url,
                secret: TEST_SECRET.to_string(),
            },
        );
        config_map.insert(
            fast_domain.to_string(),
            WebhookConfig {
                domain: fast_domain.to_string(),
                url: fast_url,
                secret: TEST_SECRET.to_string(),
            },
        );
        let config: WebhookConfigCache = Arc::new(RwLock::new(config_map));

        let result = tokio::time::timeout(Duration::from_secs(4), async {
            process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;
            // Wait enough for the slow server to finish.
            tokio::time::sleep(Duration::from_millis(2500)).await;
        })
        .await;
        assert!(result.is_ok(), "both deliveries should complete within 4s");

        let slow_row = get_delivery_by_identifier(&pool, "slow_1").await;
        let fast_row = get_delivery_by_identifier(&pool, "fast_1").await;

        let slow_succeeded: Option<i64> = slow_row.try_get("succeeded_at").unwrap();
        let fast_succeeded: Option<i64> = fast_row.try_get("succeeded_at").unwrap();

        assert!(
            slow_succeeded.is_some(),
            "slow delivery should have succeeded"
        );
        assert!(
            fast_succeeded.is_some(),
            "fast delivery should have succeeded"
        );
    }

    #[tokio::test]
    async fn per_domain_throttling_unclaims_excess() {
        let (_pg, db, pool) = setup_test_db().await;

        let router = Router::new().route("/hook", post(|| async { axum::http::StatusCode::OK }));
        let base_url = start_mock_server(router).await;
        let url = format!("{base_url}/hook");

        insert_domain_webhook(&pool, TEST_DOMAIN, &url, TEST_SECRET).await;
        insert_delivery(&db, "throttle_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let config = config_cache_with(TEST_DOMAIN, &url, TEST_SECRET);

        // Pre-fill semaphores so this domain has 0 available permits.
        let semaphores = new_semaphores();
        {
            let mut map: tokio::sync::MutexGuard<'_, HashMap<String, Arc<Semaphore>>> =
                semaphores.lock().await;
            map.insert(TEST_DOMAIN.to_string(), Arc::new(Semaphore::new(0)));
        }

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "throttle_1", "the delivery to be unclaimed", |row| {
            row.try_get::<_, Option<i64>>("claimed_at")
                .unwrap()
                .is_none()
        })
        .await;
        let claimed_at: Option<i64> = row.try_get("claimed_at").unwrap();
        let retry_count: i32 = row.try_get("retry_count").unwrap();
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();

        assert!(claimed_at.is_none(), "delivery should have been unclaimed");
        assert_eq!(retry_count, 0, "retry_count should remain 0");
        assert!(succeeded_at.is_none(), "delivery should not have succeeded");
    }

    #[tokio::test]
    async fn no_config_deletes_unattempted_delivery() {
        let (_pg, db, pool) = setup_test_db().await;

        insert_delivery(&db, "no_config_1", "unknown.example.com").await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = empty_config_cache();

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        wait_for("the unattempted delivery to be deleted", || async {
            let count: i64 = pool
                .get()
                .await
                .unwrap()
                .query_one(
                    "SELECT COUNT(*) FROM webhook_deliveries WHERE identifier = $1",
                    &[&"no_config_1"],
                )
                .await
                .unwrap()
                .get(0);
            (count == 0).then_some(())
        })
        .await;
    }

    #[tokio::test]
    async fn no_config_parks_previously_attempted_delivery() {
        let (_pg, db, pool) = setup_test_db().await;

        // Insert a delivery that looks like it was previously attempted (url is set).
        insert_delivery(&db, "parked_1", TEST_DOMAIN).await;
        pool.get()
            .await
            .unwrap()
            .execute(
                "UPDATE webhook_deliveries SET url = 'http://old.example.com/hook'
                 WHERE identifier = $1",
                &[&"parked_1"],
            )
            .await
            .unwrap();

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = empty_config_cache();

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let row = wait_for_delivery(&pool, "parked_1", "the delivery to be parked", |row| {
            row.try_get::<_, i64>("next_retry_at").unwrap() == i64::MAX
        })
        .await;
        let next_retry_at: i64 = row.try_get("next_retry_at").unwrap();
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();

        assert_eq!(next_retry_at, i64::MAX, "should be parked at i64::MAX");
        assert!(succeeded_at.is_none(), "should not be marked as succeeded");
    }

    #[tokio::test]
    async fn webhook_includes_signature_header() {
        use axum::body::Bytes;
        use axum::http::HeaderMap;

        let (_pg, db, pool) = setup_test_db().await;

        let received_sig = Arc::new(tokio::sync::Mutex::new(String::new()));
        let received_body = Arc::new(tokio::sync::Mutex::new(String::new()));

        let router = Router::new().route(
            "/hook",
            post({
                let sig = Arc::clone(&received_sig);
                let body = Arc::clone(&received_body);
                move |headers: HeaderMap, raw_body: Bytes| {
                    let sig = Arc::clone(&sig);
                    let body = Arc::clone(&body);
                    async move {
                        if let Some(v) = headers.get("X-Breez-Signature") {
                            *sig.lock().await = v.to_str().unwrap_or("").to_string();
                        }
                        *body.lock().await =
                            String::from_utf8(raw_body.to_vec()).unwrap_or_default();
                        axum::http::StatusCode::OK
                    }
                }
            }),
        );
        let base_url = start_mock_server(router).await;
        let url = format!("{base_url}/hook");

        let secret = "my_secret_key";
        insert_domain_webhook(&pool, TEST_DOMAIN, &url, secret).await;
        insert_delivery(&db, "sig_1", TEST_DOMAIN).await;

        let client = reqwest::Client::new();
        let semaphores = new_semaphores();
        let config = config_cache_with(TEST_DOMAIN, &url, secret);

        process_pending_webhook_deliveries(&db, &client, &semaphores, &config).await;

        let sig = wait_for("the webhook request to arrive", || async {
            let sig = received_sig.lock().await.clone();
            (!sig.is_empty()).then_some(sig)
        })
        .await;
        let body = received_body.lock().await.clone();

        assert!(!sig.is_empty(), "signature header should be present");
        assert!(!body.is_empty(), "body should be present");

        // Verify the signature manually.
        let mut engine = HmacEngine::<sha256::Hash>::new(secret.as_bytes());
        engine.input(body.as_bytes());
        let expected: Hmac<sha256::Hash> = Hmac::from_engine(engine);
        let expected_hex = hex::encode(expected.to_byte_array());
        assert_eq!(sig, expected_hex, "signature should match HMAC-SHA256");
    }

    /// Makes one delivery attempt to `url`, and returns the status code and the
    /// error body stored for its failure.
    async fn stored_failure(client: &reqwest::Client, url: &str) -> (Option<i32>, Option<String>) {
        let (_pg, db, pool) = setup_test_db().await;
        insert_delivery(&db, "failure_1", TEST_DOMAIN).await;
        let config = config_cache_with(TEST_DOMAIN, url, TEST_SECRET);
        process_pending_webhook_deliveries(&db, client, &new_semaphores(), &config).await;

        let row = wait_for_delivery(&pool, "failure_1", "the attempt to fail", |row| {
            row.try_get::<_, i32>("retry_count").unwrap() == 1
        })
        .await;
        let succeeded_at: Option<i64> = row.try_get("succeeded_at").unwrap();
        assert!(succeeded_at.is_none(), "succeeded_at should be NULL");
        (
            row.try_get("last_error_status_code").unwrap(),
            row.try_get("last_error_body").unwrap(),
        )
    }

    #[tokio::test]
    async fn plain_http_url_is_refused() {
        let (base_url, requests) = start_counting_server().await;
        let client = webhook_client(false).expect("build webhook client");

        let failure = stored_failure(&client, &format!("{base_url}/hook")).await;

        let reason = "builder error: URL scheme is not allowed";
        assert_eq!(failure, (None, Some(reason.to_string())));
        assert_eq!(requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn long_url_leaves_room_for_the_failure_reason() {
        let url = format!("http://127.0.0.1:1/{}", "x".repeat(MAX_ERROR_BODY_LEN));
        let (_, reason) = stored_failure(&local_client(), &url).await;
        let reason = reason.expect("the reason should be stored");
        assert!(reason.contains("Connection refused"), "{reason}");
    }

    #[tokio::test]
    async fn redirect_307_and_308_are_followed_with_the_signed_payload() {
        for status in [
            axum::http::StatusCode::TEMPORARY_REDIRECT,
            axum::http::StatusCode::PERMANENT_REDIRECT,
        ] {
            let received = Arc::new(tokio::sync::Mutex::new(None));
            let router = Router::new().route(
                "/moved",
                any({
                    let received = Arc::clone(&received);
                    move |method: axum::http::Method,
                          headers: axum::http::HeaderMap,
                          body: String| async move {
                        *received.lock().await = Some((method, headers, body));
                    }
                }),
            );
            let target = format!("{}/moved", start_mock_server(router).await);
            let url = start_redirecting_server(status, target).await;

            let result =
                send_webhook(&local_client(), &format!("{url}?key=1"), "{}", TEST_SECRET).await;

            assert!(result.is_ok(), "a {status} should be followed");
            let (method, headers, body) = received.lock().await.take().expect("a request");
            assert_eq!(method, axum::http::Method::POST);
            assert_eq!(body, "{}");
            assert!(headers.contains_key(SIGNATURE_HEADER));
            assert!(!headers.contains_key(axum::http::header::REFERER));
        }
    }

    #[tokio::test]
    async fn other_redirects_are_failed_attempts() {
        let (target_url, target_requests) = start_counting_server().await;
        let location = format!("{target_url}/hook");
        let reason = format!("the server did not follow the redirect to {location}");
        for status in [
            axum::http::StatusCode::MOVED_PERMANENTLY,
            axum::http::StatusCode::FOUND,
            axum::http::StatusCode::SEE_OTHER,
        ] {
            let url = start_redirecting_server(status, location.clone()).await;

            let result = send_webhook(&local_client(), &url, "{}", TEST_SECRET).await;

            let Err(error) = result else {
                panic!("a {status} should be a failed attempt");
            };
            assert_eq!(error.status_code, Some(i32::from(status.as_u16())));
            assert_eq!(error.body.as_ref(), Some(&reason));
        }
        assert_eq!(
            target_requests.load(Ordering::SeqCst),
            0,
            "the server should not follow the redirects"
        );
    }

    #[tokio::test]
    async fn redirect_loop_is_a_failed_attempt() {
        let status = axum::http::StatusCode::TEMPORARY_REDIRECT;
        let url = start_redirecting_server(status, "/hook".to_string()).await;

        let result = send_webhook(&local_client(), &url, "{}", TEST_SECRET).await;

        let Err(error) = result else {
            panic!("a redirect loop should be a failed attempt");
        };
        let reason = "error following redirect: too many redirects";
        assert_eq!(error.body.as_deref(), Some(reason));
    }

    #[tokio::test]
    async fn relative_redirect_stores_the_full_target() {
        let url =
            start_redirecting_server(axum::http::StatusCode::FOUND, "/moved".to_string()).await;

        let result = send_webhook(&local_client(), &url, "{}", TEST_SECRET).await;

        let error = result.expect_err("a 302 should be a failed attempt");
        let target = url.replace("/hook", "/moved");
        let expected = format!("the server did not follow the redirect to {target}");
        assert_eq!(error.body, Some(expected));
    }
}
