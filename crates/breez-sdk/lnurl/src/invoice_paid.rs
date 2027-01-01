use bitcoin::hashes::{Hash, sha256};
use tokio::sync::watch;
use tracing::{debug, error};

use crate::repository::{Invoice, LnurlRepository, LnurlRepositoryError};
use crate::time::now_millis;
use crate::user::User;
use crate::webhooks::{WebhookRepository, WebhookService};

#[derive(Debug, thiserror::Error)]
pub enum HandleInvoicePaidError {
    #[error("invalid preimage: {0}")]
    InvalidPreimage(String),
    #[error(transparent)]
    Repository(#[from] LnurlRepositoryError),
}

/// Verify that the SHA-256 hash of the preimage matches the expected payment hash.
/// Both values are hex-encoded strings.
fn verify_preimage(payment_hash: &str, preimage: &str) -> Result<(), HandleInvoicePaidError> {
    let preimage_bytes = hex::decode(preimage).map_err(|e| {
        HandleInvoicePaidError::InvalidPreimage(format!("could not hex-decode preimage: {e}"))
    })?;
    let computed_hash = sha256::Hash::hash(&preimage_bytes).to_string();
    if computed_hash != payment_hash {
        return Err(HandleInvoicePaidError::InvalidPreimage(
            "preimage does not match payment hash".to_string(),
        ));
    }
    Ok(())
}

/// Handle an invoice being paid by storing the preimage and queueing for background processing.
pub async fn handle_invoice_paid<DB>(
    db: &DB,
    webhook_service: &WebhookService<DB>,
    payment_hash: &str,
    preimage: &str,
    amount_received_sat: Option<i64>,
    trigger: &watch::Sender<()>,
) -> Result<(), HandleInvoicePaidError>
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    verify_preimage(payment_hash, preimage)?;

    let now = now_millis();

    // Get the existing invoice
    let Some(mut invoice) = db.get_invoice_by_payment_hash(payment_hash).await? else {
        debug!(
            "Invoice not found for payment hash {}, cannot mark as paid",
            payment_hash
        );
        return Ok(());
    };

    if invoice.preimage.is_none() {
        invoice.preimage = Some(preimage.to_string());
        // The SSP's `htlc_amount` is what the payer sent: the gross, partner fee
        // included.
        invoice.amount_received_sat =
            amount_received_sat.map(|htlc| htlc.saturating_sub(invoice.fee_sat.unwrap_or(0)));
        invoice.updated_at = now;
        db.upsert_invoice(&invoice).await?;
        debug!("Stored preimage for invoice {}", payment_hash);
    }

    // Enqueue on every call, not just when the preimage was newly stored, so the
    // zap receipt is still queued if a prior attempt stored the preimage but
    // failed before enqueueing. Idempotent via ON CONFLICT DO NOTHING, and the
    // background publisher drops receipts that were already published.
    crate::zap::enqueue_zap_receipt(db, payment_hash).await?;

    // Notify for all payment hashes, not just newly-affected ones, so that
    // webhooks are delivered even if the server crashed after storing preimages
    // but before enqueueing webhooks. Idempotent via ON CONFLICT DO NOTHING.
    if let Err(e) =
        crate::webhook_notify::notify_webhooks(db, webhook_service, &[payment_hash.to_string()])
            .await
    {
        error!("Failed to enqueue webhook for {}: {}", payment_hash, e);
    }

    if trigger.send(()).is_err() {
        error!("Failed to trigger background processor - receiver dropped");
    }

    Ok(())
}

/// Create a new invoice record for LUD-21 and NIP-57 support.
pub async fn create_invoice<DB>(
    db: &DB,
    payment_hash: &str,
    user: &User,
    invoice: &str,
    invoice_expiry: i64,
    actual_domain: &str,
    fee_sat: Option<i64>,
) -> Result<(), LnurlRepositoryError>
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let now = now_millis();
    let invoice_record = Invoice {
        payment_hash: payment_hash.to_string(),
        user_pubkey: user.pubkey.clone(),
        invoice: invoice.to_string(),
        preimage: None,
        invoice_expiry,
        created_at: now,
        updated_at: now,
        domain: Some(user.domain.clone()),
        actual_domain: Some(actual_domain.to_string()),
        username: Some(user.name.clone()),
        amount_received_sat: None,
        fee_sat,
    };
    db.upsert_invoice(&invoice_record).await?;
    debug!("Created invoice record for payment hash {}", payment_hash);
    Ok(())
}

#[cfg(test)]
mod test_helpers;

/// Shared test logic that runs against any `LnurlRepository` implementation.
#[cfg(test)]
mod shared_tests;

#[cfg(test)]
mod postgres_tests;
