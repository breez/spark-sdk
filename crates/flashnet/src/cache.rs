use std::collections::HashMap;

use platform_utils::time::{SystemTime, UNIX_EPOCH};
use platform_utils::tokio;
use tokio::sync::Mutex;

use crate::FlashnetError;

struct CacheItem {
    data: String,
    expiration: u128,
}

pub struct CacheStore {
    cache: Mutex<HashMap<String, CacheItem>>,
}

impl Default for CacheStore {
    fn default() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }
}

impl CacheStore {
    pub async fn get<D>(&self, key: &str) -> Result<Option<D>, FlashnetError>
    where
        D: serde::de::DeserializeOwned,
    {
        let cache = self.cache.lock().await;
        let Some(item) = cache.get(key) else {
            return Ok(None);
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| FlashnetError::Generic(format!("System time error: {e}")))?
            .as_millis();
        if item.expiration < now {
            return Ok(None);
        }
        let res = serde_json::from_str(&item.data).map_err(|e| {
            FlashnetError::Generic(format!("Failed to deserialize cache item: {e}"))
        })?;
        Ok(Some(res))
    }

    pub async fn set<S>(&self, key: &str, data: &S, ttl_ms: u128) -> Result<(), FlashnetError>
    where
        S: serde::Serialize,
    {
        let mut cache = self.cache.lock().await;
        let data = serde_json::to_string(data)
            .map_err(|e| FlashnetError::Generic(format!("Failed to serialize cache item: {e}")))?;
        let expiration = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| FlashnetError::Generic(format!("System time error: {e}")))?
            .as_millis()
            .saturating_add(ttl_ms);
        cache.insert(key.to_string(), CacheItem { data, expiration });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
