use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use breez_sdk_common::utils::now;
use platform_utils::HttpClient;
use platform_utils::time::Duration;
use platform_utils::tokio;
use platform_utils::tokio::sync::RwLock;
use serde::Deserialize;
use spark_wallet::{HeaderProvider, HeaderProviderError};
use tokio::sync::oneshot;
use tracing::warn;

use crate::persist::Storage;

const PARTNER_ID_HEADER: &str = "x-partner-jwt";
const KEY_BREEZ_JWT: &str = "breez_jwt";
const JWT_EXPIRY_GRACE_PERIOD_SECS: u64 = 60 * 5;
/// Stop serving a token this many seconds before its real `exp`, as a
/// clock-skew guard so we never hand out a token the server may already treat
/// as expired. Distinct from the 5-minute refresh lead in
/// [`JWT_EXPIRY_GRACE_PERIOD_SECS`]: the token stays servable through the
/// refresh window, and is only withheld in this final margin before expiry.
const JWT_SERVE_SKEW_SECS: u64 = 30;
/// Fallback refresh interval used only if a freshly-fetched token has no
/// parseable `exp` claim. In practice the server always returns a token with
/// an `exp`, so this path is for malformed-response robustness.
const JWT_FALLBACK_INTERVAL_SECS: u64 = 60;
const JWT_BACKOFF_MAX_SECS: u64 = 60 * 5;
const JWT_BREEZSERVER_URL: &str = "https://nd1.breez.technology:443";
/// How long a token fetched on demand stands before another demand fetches
/// again, so callers refreshing together share one fetch.
const JWT_ON_DEMAND_MIN_INTERVAL_SECS: u64 = 30;
/// Bound on a fetch made on demand, which a payment waits for.
const JWT_ON_DEMAND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct Jwt {
    exp: u64,
}

#[derive(Deserialize)]
struct JwtServerResponse {
    token: String,
}

/// In-memory cache entry: the JWT and its parsed `exp` claim, stored
/// together so neither `headers()` nor the refresh loop has to re-parse the
/// JWT on every call.
struct CachedToken {
    token: String,
    /// Unix timestamp (seconds) at which the JWT expires. `0` is used as a
    /// sentinel for tokens whose `exp` claim couldn't be parsed — those are
    /// treated as already expired by [`is_expired`] and trigger a quick
    /// refresh via [`next_refresh_after_success`].
    exp: u64,
}

struct Inner {
    token: RwLock<Option<CachedToken>>,
    api_key: String,
    /// Bound once by [`BreezJwtHeaderProvider::start`] before the refresh task
    /// spawns; empty when the provider persists nothing (in-memory only).
    storage: OnceLock<Arc<dyn Storage>>,
    http_client: Arc<dyn HttpClient>,
    /// When a token was last fetched on demand, in seconds since the epoch.
    /// Held across the fetch, so demands made meanwhile wait for its result.
    last_on_demand_fetch: tokio::sync::Mutex<Option<u64>>,
}

/// Header provider that injects the Breez partner JWT (`x-partner-jwt`) into
/// outgoing SO requests.
///
/// Best-effort: construction is non-blocking. The initial JWT load (from
/// `storage` cache if available, otherwise via HTTP) and all subsequent
/// refreshes run on a background task. Until the first successful load,
/// [`headers`](Self::headers) returns an empty map, so calls proceed without
/// the `x-partner-jwt` header rather than blocking on the JWT fetch.
/// [`renew`](HeaderProvider::renew) fetches one on demand, for a fee quote the
/// SSP left unpriced for want of a valid token.
///
/// The background task uses exponential backoff (capped at 5 minutes) on
/// fetch failures, and refreshes near token expiry on success.
///
/// The task exits when the last `Arc<BreezJwtHeaderProvider>` is dropped: the
/// held `oneshot::Sender` drops, the receiver inside the task resolves with
/// `Err`, and the loop returns.
pub struct BreezJwtHeaderProvider {
    inner: Arc<Inner>,
    _shutdown_tx: oneshot::Sender<()>,
    /// Holds the refresh task's shutdown receiver until [`start`](Self::start)
    /// spawns the task. Taking it makes `start` idempotent.
    pending_rx: Mutex<Option<oneshot::Receiver<()>>>,
}

impl BreezJwtHeaderProvider {
    /// Constructs the provider without starting its background refresh task.
    /// Non-blocking. Call [`start`](Self::start) once storage is known to bind
    /// it and begin refreshing.
    ///
    /// `http_client` is the shared client used for the JWT refresh fetch
    /// (typically supplied from the surrounding [`SdkContext`](crate::SdkContext)).
    pub fn new(api_key: String, http_client: Arc<dyn HttpClient>) -> Arc<Self> {
        let inner = Arc::new(Inner {
            token: RwLock::new(None),
            api_key,
            storage: OnceLock::new(),
            http_client,
            last_on_demand_fetch: tokio::sync::Mutex::new(None),
        });

        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        Arc::new(Self {
            inner,
            _shutdown_tx: shutdown_tx,
            pending_rx: Mutex::new(Some(shutdown_rx)),
        })
    }

    /// Binds `storage` (for warm-start and cross-restart persistence) and spawns
    /// the refresh task. Idempotent: only the first call starts the task, so a
    /// provider shared across SDK instances is started once. Pass `None` to run
    /// in-memory only. Storage is bound before the task spawns, so its one-shot
    /// `load_cached_token` observes it.
    pub fn start(&self, storage: Option<Arc<dyn Storage>>) {
        let Some(shutdown_rx) = self
            .pending_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        if let Some(storage) = storage {
            let _ = self.inner.storage.set(storage);
        }
        spawn_refresh_task(Arc::clone(&self.inner), shutdown_rx);
    }
}

#[macros::async_trait]
impl HeaderProvider for BreezJwtHeaderProvider {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        let token_lock = self.inner.token.read().await;
        let Some(cached) = token_lock.as_ref() else {
            return Ok(HashMap::new());
        };

        if is_past_serve_expiry(cached.exp) {
            return Ok(HashMap::new());
        }

        Ok(HashMap::from([(
            PARTNER_ID_HEADER.to_string(),
            cached.token.clone(),
        )]))
    }

    /// Fetches a token now, for a caller the SSP told the token was missing or
    /// rejected. A failed fetch keeps the old one: the background task keeps
    /// retrying.
    async fn renew(&self) -> Result<(), HeaderProviderError> {
        renew_within(&self.inner, JWT_ON_DEMAND_TIMEOUT).await;
        Ok(())
    }
}

/// Fetches a token on demand, giving up after `timeout`, unless an earlier
/// demand did so recently.
async fn renew_within(inner: &Inner, timeout: Duration) {
    let mut last_fetch = inner.last_on_demand_fetch.lock().await;
    let recent = last_fetch
        .is_some_and(|at| u64::from(now()).saturating_sub(at) < JWT_ON_DEMAND_MIN_INTERVAL_SECS);
    if recent {
        return;
    }
    let fetch = fetch_new_jwt(&inner.api_key, &inner.http_client);
    match tokio::time::timeout(timeout, fetch).await {
        Ok(Ok(token)) => store_token(inner, token).await,
        Ok(Err(err)) => warn!("Could not refresh JWT on demand: {err}"),
        Err(_) => warn!("Could not refresh JWT on demand: no answer in {timeout:?}"),
    }
    // Timed from the end, so the callers that waited for this fetch share it.
    *last_fetch = Some(u64::from(now()));
}

async fn load_cached_token(inner: &Inner) -> bool {
    let Some(storage) = inner.storage.get() else {
        return false;
    };
    let stored = match storage.get_cached_item(KEY_BREEZ_JWT.to_string()).await {
        Ok(Some(token)) => token,
        Ok(None) => return false,
        Err(err) => {
            warn!("Could not read cached JWT: {err}");
            return false;
        }
    };
    let Some(exp) = jwt_exp(&stored) else {
        return false;
    };
    // Warm-start gates on is_expired (5-min grace), not the tighter serve skew:
    // a loaded token must be comfortably fresh so the spawn task's refresh-sleep
    // shortcut holds. A near-expiry token would hit the 60s fallback (see
    // spawn_refresh_task), installing an about-to-expire token then sleeping
    // before the first fetch, so a restart in the last 5 min drops it and
    // refetches now.
    if is_expired(exp) {
        return false;
    }
    *inner.token.write().await = Some(CachedToken { token: stored, exp });
    true
}

async fn store_token(inner: &Inner, token: String) {
    // Parse the `exp` claim once up front so subsequent expiry checks and
    // refresh-scheduling don't have to re-decode the JWT. An unparseable
    // claim is recorded as `0` (immediate expiry); the refresh loop will
    // retry on the fallback interval rather than tight-looping.
    let exp = jwt_exp(&token).unwrap_or(0);
    *inner.token.write().await = Some(CachedToken {
        token: token.clone(),
        exp,
    });
    if let Some(storage) = inner.storage.get()
        && let Err(err) = storage
            .set_cached_item(KEY_BREEZ_JWT.to_string(), token)
            .await
    {
        warn!("Could not persist JWT: {err}");
    }
}

async fn fetch_new_jwt(api_key: &str, http_client: &Arc<dyn HttpClient>) -> Result<String, String> {
    let mut headers = HashMap::new();
    headers.insert("authorization".to_string(), format!("Bearer {api_key}"));
    let res = http_client
        .get(format!("{JWT_BREEZSERVER_URL}/api/jwt"), Some(headers))
        .await
        .map_err(|err| format!("Could not retrieve JWT token: {err}"))?;
    let JwtServerResponse { token } = serde_json::from_str(&res.body)
        .map_err(|err| format!("Could not parse JWT token response: {err}"))?;
    Ok(token)
}

async fn next_refresh_after_success(inner: &Inner) -> Duration {
    let secs = inner
        .token
        .read()
        .await
        .as_ref()
        .map(|c| calculate_expiry(c.exp))
        .filter(|&s| s > 0)
        .unwrap_or(JWT_FALLBACK_INTERVAL_SECS);
    Duration::from_secs(secs)
}

fn backoff_duration(attempt: u32) -> Duration {
    let secs = 1u64
        .checked_shl(attempt)
        .unwrap_or(JWT_BACKOFF_MAX_SECS)
        .min(JWT_BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

fn calculate_expiry(exp: u64) -> u64 {
    exp.saturating_sub(Into::<u64>::into(now()).saturating_add(JWT_EXPIRY_GRACE_PERIOD_SECS))
}

/// Returns `true` when the cached `exp` is within (or past) the
/// [`JWT_EXPIRY_GRACE_PERIOD_SECS`] grace window. Drives refresh scheduling, not
/// the serve decision: a token in this window is refreshed early but still
/// served (see [`is_past_serve_expiry`]).
fn is_expired(exp: u64) -> bool {
    calculate_expiry(exp) == 0
}

/// Returns `true` once the cached `exp` is within [`JWT_SERVE_SKEW_SECS`] of (or
/// past) its real expiry, so the token must no longer be served. Unlike
/// [`is_expired`], this keeps serving a still-valid token through the refresh
/// window and withholds it only in the final clock-skew margin.
fn is_past_serve_expiry(exp: u64) -> bool {
    Into::<u64>::into(now()).saturating_add(JWT_SERVE_SKEW_SECS) >= exp
}

#[cfg(test)]
fn is_jwt_expired(token: &str) -> bool {
    let Some(exp) = jwt_exp(token) else {
        return true;
    };
    is_expired(exp)
}

fn jwt_exp(token: &str) -> Option<u64> {
    let payload_b64 = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let payload = std::str::from_utf8(&decoded).ok()?;
    let Jwt { exp } = serde_json::from_str(payload).ok()?;
    Some(exp)
}

fn spawn_refresh_task(inner: Arc<Inner>, mut shutdown_rx: oneshot::Receiver<()>) {
    // Not `platform_utils::spawn`: the task serves every instance sharing the
    // context, so it must not keep the span of the instance that started it.
    #[allow(clippy::disallowed_methods)]
    tokio::spawn(async move {
        // If a fresh token is already in storage, install it before the
        // first fetch so headers() can start serving it immediately.
        let has_cached = load_cached_token(&inner).await;
        if has_cached {
            let sleep = next_refresh_after_success(&inner).await;
            tokio::select! {
                biased;
                _ = &mut shutdown_rx => return,
                () = tokio::time::sleep(sleep) => {}
            }
        }

        let mut backoff_attempt: u32 = 0;
        loop {
            match fetch_new_jwt(&inner.api_key, &inner.http_client).await {
                Ok(token) => {
                    store_token(&inner, token).await;
                    backoff_attempt = 0;
                    let sleep = next_refresh_after_success(&inner).await;
                    tokio::select! {
                        biased;
                        _ = &mut shutdown_rx => return,
                        () = tokio::time::sleep(sleep) => {}
                    }
                }
                Err(err) => {
                    let sleep = backoff_duration(backoff_attempt);
                    warn!("Could not fetch new JWT (retrying in {:?}): {err}", sleep);
                    backoff_attempt = backoff_attempt.saturating_add(1);
                    tokio::select! {
                        biased;
                        _ = &mut shutdown_rx => return,
                        () = tokio::time::sleep(sleep) => {}
                    }
                }
            }
        }
    });
}

/// Builds a syntactically valid JWT carrying the given `exp` claim (with a
/// fake signature). Shared by the pure-function and persistence test modules.
#[cfg(test)]
fn make_jwt(exp: u64) -> String {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
    format!("{header}.{payload}.fakesignature")
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod persistence_tests;
