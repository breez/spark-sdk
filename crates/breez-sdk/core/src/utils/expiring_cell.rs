use platform_utils::tokio;
use tokio::sync::RwLock;

use super::time::{checked_now_ms, now_ms};

/// A cell that holds a value with a time-to-live (TTL) expiration.
///
/// Similar to `OnceCell`, but the cached value expires after a specified duration.
/// After expiration, `get()` returns `None` and a new value can be set.
pub(crate) struct ExpiringCell<T> {
    inner: RwLock<Option<(T, u128)>>, // (value, expiration_ms)
}

impl<T> ExpiringCell<T> {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(None),
        }
    }

    /// Clears the cached value, if any.
    pub async fn clear(&self) {
        *self.inner.write().await = None;
    }
}

impl<T: Clone> ExpiringCell<T> {
    /// Returns the cached value if it exists and hasn't expired.
    pub async fn get(&self) -> Option<T> {
        let guard = self.inner.read().await;
        let (value, expiration) = guard.as_ref()?;
        if checked_now_ms()? < *expiration {
            Some(value.clone())
        } else {
            None
        }
    }

    /// Sets a new value with the specified TTL in milliseconds.
    pub async fn set(&self, value: T, ttl_ms: u128) {
        let expiration = now_ms().saturating_add(ttl_ms);
        *self.inner.write().await = Some((value, expiration));
    }
}

#[cfg(test)]
mod tests;
