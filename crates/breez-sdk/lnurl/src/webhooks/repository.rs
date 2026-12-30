#[derive(Debug, thiserror::Error)]
pub enum WebhookRepositoryError {
    #[error("database error: {0}")]
    General(anyhow::Error),
}

impl From<spark_postgres::tokio_postgres::Error> for WebhookRepositoryError {
    fn from(e: spark_postgres::tokio_postgres::Error) -> Self {
        Self::General(e.into())
    }
}

impl From<spark_postgres::deadpool_postgres::PoolError> for WebhookRepositoryError {
    fn from(e: spark_postgres::deadpool_postgres::PoolError) -> Self {
        Self::General(e.into())
    }
}

#[derive(Debug, Clone)]
pub struct NewWebhookDelivery {
    pub identifier: String,
    pub domain: String,
    pub payload: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct WebhookDelivery {
    pub id: i64,
    pub identifier: String,
    pub domain: String,
    pub url: Option<String>,
    pub payload: String,
    pub created_at: i64,
    pub retry_count: i32,
    pub next_retry_at: i64,
}

/// Webhook endpoint configuration loaded from `domain_webhooks`.
#[derive(Debug, Clone)]
pub struct WebhookConfig {
    pub domain: String,
    pub url: String,
    pub secret: String,
}

#[async_trait::async_trait]
pub trait WebhookRepository {
    /// Batch insert pending webhook deliveries (idempotent via ON CONFLICT DO NOTHING).
    async fn insert_webhook_deliveries(
        &self,
        deliveries: &[NewWebhookDelivery],
    ) -> Result<(), WebhookRepositoryError>;

    /// Claim pending webhook deliveries ready for processing
    /// (`next_retry_at` <= now, not yet succeeded, not recently claimed).
    /// Returns at most one delivery per unique domain so that one slow domain
    /// cannot starve others.
    async fn take_pending_webhook_deliveries(
        &self,
    ) -> Result<Vec<WebhookDelivery>, WebhookRepositoryError>;

    /// Mark a webhook delivery as successfully delivered.
    async fn update_webhook_delivery_success(
        &self,
        id: i64,
        succeeded_at: i64,
        url: &str,
    ) -> Result<(), WebhookRepositoryError>;

    /// Record a webhook delivery failure and schedule the next retry.
    async fn update_webhook_delivery_failure(
        &self,
        id: i64,
        retry_count: i32,
        next_retry_at: i64,
        status_code: Option<i32>,
        body: Option<&str>,
        url: &str,
    ) -> Result<(), WebhookRepositoryError>;

    /// Release claimed webhook deliveries back to the queue so they can be
    /// picked up again in a future poll cycle.
    async fn unclaim_webhook_deliveries(&self, ids: &[i64]) -> Result<(), WebhookRepositoryError>;

    /// Delete webhook deliveries older than the given timestamp.
    async fn delete_webhook_deliveries_older_than(
        &self,
        before: i64,
    ) -> Result<u64, WebhookRepositoryError>;

    /// Delete a single webhook delivery by ID.
    async fn delete_webhook_delivery(&self, id: i64) -> Result<(), WebhookRepositoryError>;

    /// Park a webhook delivery so it is never picked up again
    /// (`next_retry_at = i64::MAX`). Preserves existing error fields for audit.
    async fn park_webhook_delivery(&self, id: i64) -> Result<(), WebhookRepositoryError>;

    /// Load all webhook endpoint configurations (domain, url, secret).
    async fn list_webhook_configs(&self) -> Result<Vec<WebhookConfig>, WebhookRepositoryError>;
}

#[cfg(test)]
pub mod shared_tests;

#[cfg(test)]
mod postgres_tests;
