use std::collections::HashMap;
use std::sync::Arc;

use bitcoin::secp256k1::PublicKey;
use platform_utils::tokio;

/// Internal decorator that adds an in-memory cache in front of an inner
/// [`spark_wallet::SessionStore`]. Reads are served from the cache when
/// present and still valid; misses (or expired entries) fall through to the
/// inner store and the result is cached. Writes update both layers — inner
/// first (treating it as the source of truth) and the cache only on success.
///
/// Sits at the outermost layer of the SDK's session-store stack so the
/// auth providers' hot path is plaintext, in-process, and (typically)
/// allocation-free.
pub(crate) struct CachingSessionStore {
    inner: Arc<dyn spark_wallet::SessionStore>,
    cache: tokio::sync::Mutex<HashMap<PublicKey, spark_wallet::Session>>,
}

impl CachingSessionStore {
    pub(crate) fn new(inner: Arc<dyn spark_wallet::SessionStore>) -> Self {
        Self {
            inner,
            cache: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
}

#[macros::async_trait]
impl spark_wallet::SessionStore for CachingSessionStore {
    async fn get_session(
        &self,
        service_identity_key: &PublicKey,
    ) -> Result<spark_wallet::Session, spark_wallet::SessionStoreError> {
        if let Some(cached) = self.cache.lock().await.get(service_identity_key)
            && cached.has_valid_token()
        {
            return Ok(cached.clone());
        }
        let session = self.inner.get_session(service_identity_key).await?;
        self.cache
            .lock()
            .await
            .insert(*service_identity_key, session.clone());
        Ok(session)
    }

    async fn set_session(
        &self,
        service_identity_key: &PublicKey,
        session: spark_wallet::Session,
    ) -> Result<(), spark_wallet::SessionStoreError> {
        self.inner
            .set_session(service_identity_key, session.clone())
            .await?;
        self.cache
            .lock()
            .await
            .insert(*service_identity_key, session);
        Ok(())
    }

    async fn invalidate(&self, service_identity_key: &PublicKey) {
        self.cache.lock().await.remove(service_identity_key);
        self.inner.invalidate(service_identity_key).await;
    }
}

#[cfg(test)]
mod tests;
