//! TTL + single-flight wrapper around [`FiatService`].
//!
//! Cross-chain prepare issues 2-3 rate fetches per user action; this wrapper
//! collapses them into one cached call per TTL window. Concurrent cold callers
//! single-flight: while one fetch is in flight, others block on the `Mutex`
//! and pick up the populated cache. Entries are JSON-encoded under a string
//! key so any `Serialize + DeserializeOwned` response works.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use breez_sdk_common::{
    error::ServiceConnectivityError,
    fiat::{FiatCurrency, FiatService, Rate},
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::Mutex;
use tracing::trace;

use crate::utils::time::now_ms;

/// Default cache TTL. Long enough to amortize repeated fetches in a session,
/// short enough to bound fiat-rate drift between estimate and quote.
pub(crate) const DEFAULT_FIAT_CACHE_TTL: Duration = Duration::from_secs(60);

const RATES_KEY: &str = "fiat_rates";
const CURRENCIES_KEY: &str = "fiat_currencies";

/// [`FiatService`] wrapper with TTL caching and single-flight semantics.
pub(crate) struct CachedFiatService {
    inner: Arc<dyn FiatService>,
    ttl_ms: u128,
    cache: Mutex<HashMap<&'static str, CachedEntry>>,
}

struct CachedEntry {
    data: String,
    expires_at_ms: u128,
}

impl CachedFiatService {
    pub(crate) fn new(inner: Arc<dyn FiatService>, ttl: Duration) -> Self {
        Self {
            inner,
            ttl_ms: ttl.as_millis(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Look up `key` or invoke `fetch` to populate it. Single-flight: the lock
    /// is intentionally held across `fetch().await` so concurrent cold callers
    /// serialize and the second arrival reads the fresh cache instead of
    /// re-fetching. Do not release between check and fetch — that's a TOCTOU
    /// and defeats single-flight.
    async fn get_or_fetch<F, Fut, T>(
        &self,
        key: &'static str,
        fetch: F,
    ) -> Result<T, ServiceConnectivityError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, ServiceConnectivityError>>,
        T: Serialize + DeserializeOwned,
    {
        let mut cache = self.cache.lock().await;
        let now = now_ms();
        if let Some(entry) = cache.get(key)
            && entry.expires_at_ms > now
        {
            trace!("CachedFiatService: cache hit for {key}");
            return serde_json::from_str(&entry.data).map_err(|e| {
                ServiceConnectivityError::Json(format!(
                    "CachedFiatService: decode failed for {key}: {e}"
                ))
            });
        }
        trace!("CachedFiatService: cache miss for {key}, fetching upstream");
        let response = fetch().await?;
        let data = serde_json::to_string(&response).map_err(|e| {
            ServiceConnectivityError::Json(format!(
                "CachedFiatService: encode failed for {key}: {e}"
            ))
        })?;
        cache.insert(
            key,
            CachedEntry {
                data,
                expires_at_ms: now.saturating_add(self.ttl_ms),
            },
        );
        Ok(response)
    }
}

#[macros::async_trait]
impl FiatService for CachedFiatService {
    async fn fetch_fiat_currencies(&self) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
        self.get_or_fetch(CURRENCIES_KEY, || self.inner.fetch_fiat_currencies())
            .await
    }

    async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
        self.get_or_fetch(RATES_KEY, || self.inner.fetch_fiat_rates())
            .await
    }
}

#[cfg(test)]
mod tests;
