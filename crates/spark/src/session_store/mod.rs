use platform_utils::time::{SystemTime, UNIX_EPOCH};
use std::collections::HashMap;

use bitcoin::secp256k1::PublicKey;
use platform_utils::tokio;
use thiserror::Error;

#[cfg(any(test, feature = "test-utils"))]
// Test suites: a panic or overflow there is a failed assertion.
#[allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]
pub mod tests;

#[derive(Debug, Error, Clone)]
pub enum SessionStoreError {
    #[error("Session not found")]
    NotFound,
    #[error("Generic error: {0}")]
    Generic(String),
}

#[derive(Clone)]
pub struct Session {
    pub token: String,
    pub expiration: u64,
    pub refresh_token: Option<String>,
    pub refresh_token_expiration: Option<u64>,
}

/// Sessions within this margin of expiry are treated as already invalid, so a
/// token that would die mid-call is refreshed up front instead of failing the
/// call it authenticates.
const EXPIRY_MARGIN_SECS: u64 = 30;

fn outlives_margin(expiration: u64) -> bool {
    let Ok(duration) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return false;
    };
    expiration > duration.as_secs().saturating_add(EXPIRY_MARGIN_SECS)
}

impl Session {
    pub fn has_valid_token(&self) -> bool {
        outlives_margin(self.expiration)
    }

    pub fn has_valid_refresh_token(&self) -> bool {
        self.refresh_token.is_some() && self.refresh_token_expiration.is_some_and(outlives_margin)
    }
}

#[macros::async_trait]
pub trait SessionStore: Send + Sync {
    async fn get_session(
        &self,
        service_identity_key: &PublicKey,
    ) -> Result<Session, SessionStoreError>;
    async fn set_session(
        &self,
        service_identity_key: &PublicKey,
        session: Session,
    ) -> Result<(), SessionStoreError>;
    async fn invalidate(&self, _service_identity_key: &PublicKey) {}
}

#[derive(Default)]
pub struct InMemorySessionStore {
    sessions: tokio::sync::Mutex<HashMap<PublicKey, Session>>,
}

#[macros::async_trait]
impl SessionStore for InMemorySessionStore {
    async fn get_session(
        &self,
        service_identity_key: &PublicKey,
    ) -> Result<Session, SessionStoreError> {
        self.sessions
            .lock()
            .await
            .get(service_identity_key)
            .cloned()
            .ok_or(SessionStoreError::NotFound)
    }

    async fn set_session(
        &self,
        service_identity_key: &PublicKey,
        session: Session,
    ) -> Result<(), SessionStoreError> {
        self.sessions
            .lock()
            .await
            .insert(*service_identity_key, session);
        Ok(())
    }
}

#[cfg(test)]
mod session_validity_tests;

#[cfg(test)]
mod in_memory_tests;
