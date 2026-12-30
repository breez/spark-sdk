use serde::Serialize;
use tracing::debug;

use crate::repository::{LnurlRepository, LnurlRepositoryError};
use crate::time::now_millis;
use crate::webhooks::{NewWebhookDelivery, WebhookRepository, WebhookService};

/// The JSON payload sent to the webhook URL when a payment is received.
/// Uses adjacently tagged representation so all payloads share the same
/// `{ "template": "...", "data": { ... } }` envelope.
#[derive(Debug, Serialize)]
#[serde(tag = "template", content = "data", rename_all = "snake_case")]
pub enum WebhookPayload {
    SparkPaymentReceived {
        payment_hash: String,
        user_pubkey: String,
        invoice: String,
        preimage: String,
        amount_sat: Option<i64>,
        fee_sat: Option<i64>,
        lightning_address: Option<String>,
        sender_comment: Option<String>,
        timestamp: i64,
        nostr_zap_request: Option<String>,
    },
}

/// Build webhook payloads for the given payment hashes and enqueue them
/// for delivery via the webhook service.
pub async fn notify_webhooks<DB>(
    db: &DB,
    webhook_service: &WebhookService<DB>,
    payment_hashes: &[String],
) -> Result<(), LnurlRepositoryError>
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let data = db.get_webhook_payloads(payment_hashes).await?;
    if data.is_empty() {
        return Ok(());
    }

    let now = now_millis();
    let mut deliveries = Vec::with_capacity(data.len());
    for item in data {
        let payload = WebhookPayload::SparkPaymentReceived {
            payment_hash: item.payment_hash.clone(),
            user_pubkey: item.user_pubkey,
            invoice: item.invoice,
            preimage: item.preimage,
            amount_sat: item.amount_received_sat,
            fee_sat: item.fee_sat,
            lightning_address: item.lightning_address,
            sender_comment: item.sender_comment,
            timestamp: now,
            nostr_zap_request: item.nostr_zap_request,
        };

        let json = serde_json::to_string(&payload).map_err(|e| {
            LnurlRepositoryError::General(anyhow::anyhow!(
                "failed to serialize webhook payload for {}: {}",
                item.payment_hash,
                e
            ))
        })?;

        deliveries.push(NewWebhookDelivery {
            identifier: item.payment_hash,
            domain: item.domain,
            payload: json,
        });
    }

    debug!("Notifying {} webhook deliveries", deliveries.len());
    webhook_service
        .enqueue(&deliveries)
        .await
        .map_err(|e| LnurlRepositoryError::General(e.into()))?;
    Ok(())
}

#[cfg(test)]
mod test_helpers;

#[cfg(test)]
mod shared_tests;

#[cfg(test)]
mod postgres_tests;
