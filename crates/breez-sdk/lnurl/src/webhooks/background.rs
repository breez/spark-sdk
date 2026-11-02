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
mod tests;
