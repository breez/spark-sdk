use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use base64::Engine;
use platform_utils::read_capped_text;
use spark::header_provider::{HeaderProvider, HeaderProviderError};
use tokio::sync::RwLock;
use tracing::warn;

use crate::repository::LnurlRepository;

/// Header carrying the Spark partner attribution JWT.
const PARTNER_JWT_HEADER: &str = "x-partner-jwt";
/// Endpoint that issues a partner JWT from a Breez API key.
const JWT_URL: &str = "https://nd1.breez.technology:443/api/jwt";
/// Refresh a cached token once it is within this window of its expiry.
const REFRESH_LEAD_SECS: u64 = 5 * 60;
/// Stop serving a token this many seconds before its real expiry, as a
/// clock-skew guard so we never hand the SSP a token it may already treat as
/// expired.
const SERVE_SKEW_SECS: u64 = 30;
/// How often the hydrator scans the configured domains.
const HYDRATE_INTERVAL: Duration = Duration::from_secs(30);
/// Bound on a single JWT fetch, so a slow endpoint can't stall the hydrator.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum JWT response body to buffer. The payload is a single-field JSON
/// object wrapping one token.
const MAX_JWT_RESPONSE_BYTES: usize = 64 * 1024;
/// Cap on the per-target fetch backoff.
const BACKOFF_MAX_SECS: u64 = 5 * 60;

/// Shared map of allowed domains to their own Breez API key, or `None` when
/// the domain has none and falls back to the default. Kept in sync with the
/// DB by the `domains` refresher.
pub type DomainKeys = Arc<RwLock<crate::domains::DomainMap>>;

/// Persistence for per-domain JWTs, so restarts and sibling instances start
/// warm instead of re-fetching every token.
#[async_trait::async_trait]
pub trait JwtStore: Send + Sync {
    /// All persisted `(domain, jwt)` pairs, for warming the cache on start.
    async fn load_all(&self) -> Vec<(String, String)>;
    /// Persist a domain's JWT (column-scoped: never touches its api key).
    async fn store(&self, domain: &str, jwt: &str);
}

/// [`JwtStore`] that persists partner JWTs through an [`LnurlRepository`], so the
/// cache survives restarts on the server's own database.
pub struct RepoJwtStore<DB>(pub DB);

#[async_trait::async_trait]
impl<DB> JwtStore for RepoJwtStore<DB>
where
    DB: LnurlRepository + Send + Sync,
{
    async fn load_all(&self) -> Vec<(String, String)> {
        match self.0.list_domains().await {
            Ok(domains) => domains
                .into_iter()
                .filter_map(|d| d.jwt.map(|jwt| (d.domain, jwt)))
                .collect(),
            Err(e) => {
                warn!("could not load persisted partner JWTs: {e}");
                Vec::new()
            }
        }
    }

    async fn store(&self, domain: &str, jwt: &str) {
        if let Err(e) = self.0.set_domain_jwt(domain, jwt).await {
            warn!("could not persist partner JWT for domain '{domain}': {e}");
        }
    }
}

struct CachedToken {
    api_key: String,
    token: String,
    /// Unix expiry (seconds) parsed from the JWT `exp` claim.
    exp: u64,
}

/// Per-target fetch backoff state.
#[derive(Default)]
struct Backoff {
    attempt: u32,
    /// Unix time (seconds) before which no fetch should be attempted.
    next_retry: u64,
}

/// Backoff state carried across hydration passes: one per domain with its own
/// api key, plus one for the default key.
#[derive(Default)]
struct HydrateState {
    per_domain: HashMap<String, Backoff>,
    default: Backoff,
}

/// Shared partner-JWT cache. A background task keeps a token warm for every
/// domain with its own api key (persisted, so restarts start warm) and one for
/// the default key (the catch-all served to domains without their own key).
/// [`provider_for`](Self::provider_for) and [`default_provider`](Self::default_provider)
/// hand out header providers that read this cache.
pub struct JwtCache {
    domains: DomainKeys,
    default_key: Option<String>,
    cache: RwLock<HashMap<String, CachedToken>>,
    default_token: RwLock<Option<CachedToken>>,
    store: Option<Arc<dyn JwtStore>>,
    http: reqwest::Client,
    jwt_url: String,
}

impl JwtCache {
    /// Build the cache, warm it from `store`, and spawn the hydrator.
    pub async fn start(
        domains: DomainKeys,
        default_key: Option<String>,
        store: Arc<dyn JwtStore>,
    ) -> Arc<Self> {
        let cache = Arc::new(Self {
            domains,
            default_key,
            cache: RwLock::new(HashMap::new()),
            default_token: RwLock::new(None),
            store: Some(store),
            http: build_http_client(),
            jwt_url: JWT_URL.to_string(),
        });
        cache.load_persisted().await;
        let hydrator = Arc::clone(&cache);
        tokio::spawn(async move { hydrator.hydrate_loop().await });
        cache
    }

    /// A header provider for `domain`: emits its own partner's `x-partner-jwt`,
    /// falling back to the default key's when its own is not cached.
    pub fn provider_for(self: &Arc<Self>, domain: String) -> Arc<JwtHeaderProvider> {
        Arc::new(JwtHeaderProvider {
            cache: Arc::clone(self),
            target: Target::Domain(domain),
        })
    }

    /// A header provider that always emits the default key's `x-partner-jwt`.
    pub fn default_provider(self: &Arc<Self>) -> Arc<JwtHeaderProvider> {
        Arc::new(JwtHeaderProvider {
            cache: Arc::clone(self),
            target: Target::Default,
        })
    }

    /// Warm the per-domain cache from persisted, still-valid tokens for domains
    /// with their own api key.
    async fn load_persisted(&self) {
        let Some(store) = &self.store else {
            return;
        };
        let now = now_secs();
        let domains = self.domains.read().await.clone();
        for (domain, token) in store.load_all().await {
            let Some(Some(api_key)) = domains.get(&domain) else {
                continue;
            };
            if let Ok(exp) = jwt_exp(&token)
                && now < exp
            {
                self.cache.write().await.insert(
                    domain,
                    CachedToken {
                        api_key: api_key.clone(),
                        token,
                        exp,
                    },
                );
            }
        }
    }

    async fn serve_domain(&self, domain: &str) -> Option<String> {
        let deadline = now_secs().saturating_add(SERVE_SKEW_SECS);
        self.cache
            .read()
            .await
            .get(domain)
            .filter(|t| deadline < t.exp)
            .map(|t| t.token.clone())
    }

    async fn serve_default(&self) -> Option<String> {
        let deadline = now_secs().saturating_add(SERVE_SKEW_SECS);
        self.default_token
            .read()
            .await
            .as_ref()
            .filter(|t| deadline < t.exp)
            .map(|t| t.token.clone())
    }

    /// Serve `domain`'s own token, falling back to the default api key's token
    /// whenever its own is not cached: the domain has no api key, or its token
    /// has not been fetched yet.
    async fn serve_domain_or_default(&self, domain: &str) -> Option<String> {
        match self.serve_domain(domain).await {
            Some(token) => Some(token),
            None => self.serve_default().await,
        }
    }

    async fn hydrate_loop(&self) {
        let mut state = HydrateState::default();
        loop {
            self.hydrate_once(&mut state).await;
            tokio::time::sleep(HYDRATE_INTERVAL).await;
        }
    }

    /// One hydration pass: refresh the token of each domain with its own api key
    /// (persisting each success) and the default api key's token. A token whose
    /// api key no longer matches the domain's counts as stale (domain rotated).
    /// Tokens for domains whose api key was removed are pruned.
    async fn hydrate_once(&self, state: &mut HydrateState) {
        let now = now_secs();
        let domains = self.domains.read().await.clone();
        self.cache
            .write()
            .await
            .retain(|d, _| matches!(domains.get(d), Some(Some(_))));
        state
            .per_domain
            .retain(|d, _| matches!(domains.get(d), Some(Some(_))));

        for (domain, key) in &domains {
            let Some(api_key) = key else {
                continue;
            };
            let current_exp = self.cache.read().await.get(domain).and_then(|t| {
                // Fresh only if from the current key and not within the refresh lead.
                (t.api_key == *api_key).then_some(t.exp)
            });
            let backoff = state.per_domain.entry(domain.clone()).or_default();
            if let Some(token) = self
                .refetch(Some(domain.as_str()), api_key, current_exp, backoff, now)
                .await
            {
                if let Some(store) = &self.store {
                    store.store(domain, &token.token).await;
                }
                self.cache.write().await.insert(domain.clone(), token);
            }
        }

        if let Some(default_key) = &self.default_key {
            let current_exp = self.default_token.read().await.as_ref().map(|t| t.exp);
            if let Some(token) = self
                .refetch(None, default_key, current_exp, &mut state.default, now)
                .await
            {
                *self.default_token.write().await = Some(token);
            }
        }
    }

    /// Fetch `api_key`'s token if the cached one (whose expiry is `current_exp`,
    /// `None` if absent or from a different key) is missing or within the refresh
    /// lead, respecting `backoff`. Returns the new token, or `None` to keep the
    /// existing one and try again later.
    async fn refetch(
        &self,
        domain: Option<&str>,
        api_key: &str,
        current_exp: Option<u64>,
        backoff: &mut Backoff,
        now: u64,
    ) -> Option<CachedToken> {
        let fresh = current_exp.is_some_and(|exp| now.saturating_add(REFRESH_LEAD_SECS) < exp);
        if fresh || now < backoff.next_retry {
            return None;
        }
        let fetched = fetch_jwt(&self.http, &self.jwt_url, api_key)
            .await
            .and_then(|token| {
                jwt_exp(&token)
                    .map(|exp| (token, exp))
                    .map_err(|e| format!("invalid token exp: {e}"))
            });
        match fetched {
            Ok((token, exp)) => {
                *backoff = Backoff::default();
                Some(CachedToken {
                    api_key: api_key.to_string(),
                    token,
                    exp,
                })
            }
            Err(e) => {
                let target = domain.unwrap_or("default key");
                warn!("could not fetch a partner JWT for {target}: {e}");
                backoff.next_retry = now.saturating_add(backoff_secs(backoff.attempt));
                backoff.attempt = backoff.attempt.saturating_add(1);
                None
            }
        }
    }
}

enum Target {
    Domain(String),
    Default,
}

/// Emits `x-partner-jwt` from the shared [`JwtCache`]: for a domain, its own
/// token or the default when its own is not cached; or always the default.
pub struct JwtHeaderProvider {
    cache: Arc<JwtCache>,
    target: Target,
}

#[async_trait::async_trait]
impl HeaderProvider for JwtHeaderProvider {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        let token = match &self.target {
            Target::Domain(domain) => self.cache.serve_domain_or_default(domain).await,
            Target::Default => self.cache.serve_default().await,
        };
        Ok(match token {
            Some(token) => HashMap::from([(PARTNER_JWT_HEADER.to_string(), token)]),
            None => HashMap::new(),
        })
    }
}

fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .unwrap_or_default()
}

fn backoff_secs(attempt: u32) -> u64 {
    1u64.checked_shl(attempt)
        .unwrap_or(BACKOFF_MAX_SECS)
        .min(BACKOFF_MAX_SECS)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(serde::Deserialize)]
struct JwtResponse {
    token: String,
}

#[derive(serde::Deserialize)]
struct JwtClaims {
    exp: u64,
}

async fn fetch_jwt(http: &reqwest::Client, url: &str, api_key: &str) -> Result<String, String> {
    let resp = http
        .get(url)
        .header("authorization", format!("Bearer {api_key}"))
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("unexpected status {}", resp.status()));
    }
    let body = read_capped_text(resp, MAX_JWT_RESPONSE_BYTES)
        .await
        .map_err(|e| format!("body read failed: {e}"))?;
    let parsed: JwtResponse =
        serde_json::from_str(&body).map_err(|e| format!("response parse failed: {e}"))?;
    Ok(parsed.token)
}

/// Parse the `exp` claim from a JWT without verifying the signature.
fn jwt_exp(token: &str) -> anyhow::Result<u64> {
    let payload_b64 = token
        .split('.')
        .nth(1)
        .context("missing JWT payload segment")?;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload_b64)?;
    let claims: JwtClaims = serde_json::from_slice(&decoded)?;
    Ok(claims.exp)
}

#[cfg(test)]
mod tests;
