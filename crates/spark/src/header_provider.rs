use std::collections::HashMap;
use std::sync::Arc;

use thiserror::Error;

#[derive(Debug, Error, Clone)]
pub enum HeaderProviderError {
    #[error("{0}")]
    Generic(String),
    #[error("{0}")]
    Unavailable(String),
}

#[macros::async_trait]
pub trait HeaderProvider: Send + Sync {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError>;

    /// Like [`headers`](Self::headers), but forces any cached authentication to
    /// refresh before returning. Request layers call this after the server
    /// rejects a request with an auth error (HTTP 401 / gRPC `Unauthenticated`)
    /// so a stale-but-unexpired cached token is re-minted instead of failing
    /// until its TTL. The default delegates to `headers`; auth providers
    /// override it to bypass their session cache and re-authenticate.
    async fn headers_refresh(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        self.headers().await
    }

    /// Fetches anew a credential that a server reported missing or rejected in
    /// a response it otherwise served, such as a partner token on a fee quote.
    /// Unlike [`headers_refresh`](Self::headers_refresh), it never touches an
    /// authenticated session. The default does nothing.
    async fn renew(&self) -> Result<(), HeaderProviderError> {
        Ok(())
    }
}

/// Composes multiple [`HeaderProvider`]s by resolving their `headers()` in
/// order and merging the results. On key collisions, later providers win.
///
/// Resolution is sequential, not parallel, so a later provider benefits from an
/// earlier one's latency: pairing an auth provider (whose first call performs a
/// challenge/response handshake) before a best-effort provider gives the latter
/// the handshake window to hydrate before its header is snapshotted.
pub struct CombinedHeaderProvider {
    providers: Vec<Arc<dyn HeaderProvider>>,
}

impl CombinedHeaderProvider {
    pub fn new(providers: Vec<Arc<dyn HeaderProvider>>) -> Self {
        Self { providers }
    }
}

#[macros::async_trait]
impl HeaderProvider for CombinedHeaderProvider {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        let mut merged = HashMap::new();
        for provider in &self.providers {
            merged.extend(provider.headers().await?);
        }
        Ok(merged)
    }

    async fn headers_refresh(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        let mut merged = HashMap::new();
        for provider in &self.providers {
            merged.extend(provider.headers_refresh().await?);
        }
        Ok(merged)
    }

    async fn renew(&self) -> Result<(), HeaderProviderError> {
        for provider in &self.providers {
            provider.renew().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
