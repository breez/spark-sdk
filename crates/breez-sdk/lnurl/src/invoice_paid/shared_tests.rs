use super::*;

use super::test_helpers::generate_test_invoice;

/// Regression: a prior attempt stored the preimage but failed before
/// enqueueing the zap receipt. A subsequent call must still enqueue it,
/// rather than skip because the preimage is already present.
pub async fn invoice_paid_enqueues_zap_when_preimage_already_stored<DB>(db: &DB)
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let (trigger, _rx) = watch::channel(());
    let webhook_service = WebhookService::new(db.clone());

    let preimage_bytes = [7u8; 32];
    let (preimage_hex, payment_hash, invoice_str) = generate_test_invoice(&preimage_bytes);
    let user_pubkey = "test_user_pubkey";

    db.upsert_zap(&crate::zap::Zap {
        payment_hash: payment_hash.clone(),
        zap_request: r#"{"kind":9734}"#.to_string(),
        zap_event: None,
        user_pubkey: user_pubkey.to_string(),
        invoice_expiry: i64::MAX,
        updated_at: 1000,
        is_user_nostr_key: false,
    })
    .await
    .unwrap();

    // Simulate the stuck state: preimage already stored, no zap enqueued.
    db.upsert_invoice(&Invoice {
        payment_hash: payment_hash.clone(),
        user_pubkey: user_pubkey.to_string(),
        invoice: invoice_str,
        preimage: Some(preimage_hex.clone()),
        invoice_expiry: i64::MAX,
        created_at: 1000,
        updated_at: 1000,
        domain: None,
        actual_domain: None,
        username: None,
        amount_received_sat: None,
        fee_sat: None,
    })
    .await
    .unwrap();

    handle_invoice_paid(
        db,
        &webhook_service,
        &payment_hash,
        &preimage_hex,
        None,
        &trigger,
    )
    .await
    .unwrap();

    let pending = db.take_pending_zap_receipts(100).await.unwrap();
    assert!(
        pending.iter().any(|p| p.payment_hash == payment_hash),
        "zap receipt must be enqueued even when the preimage was already stored"
    );
}

/// The HTLC pays the whole invoice, but the user receives it less the
/// partner fee it was priced with, and the webhook reports what they got.
pub async fn invoice_paid_keeps_the_fee_out_of_the_amount_received<DB>(db: &DB)
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let (trigger, _rx) = watch::channel(());
    let webhook_service = WebhookService::new(db.clone());
    let (preimage_hex, payment_hash, invoice_str) = generate_test_invoice(&[8u8; 32]);
    let domain = "fee.example.com";
    db.add_domain(domain).await.unwrap();

    let user = crate::user::User {
        domain: domain.to_string(),
        pubkey: "fee_user_pubkey".to_string(),
        name: "fee_user".to_string(),
        description: None,
    };
    create_invoice(
        db,
        &payment_hash,
        &user,
        &invoice_str,
        i64::MAX,
        domain,
        Some(20),
    )
    .await
    .unwrap();
    handle_invoice_paid(
        db,
        &webhook_service,
        &payment_hash,
        &preimage_hex,
        Some(1000),
        &trigger,
    )
    .await
    .unwrap();

    let invoice = db
        .get_invoice_by_payment_hash(&payment_hash)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(invoice.amount_received_sat, Some(980));
    assert_eq!(invoice.fee_sat, Some(20));

    let deliveries = db.take_pending_webhook_deliveries().await.unwrap();
    assert_eq!(deliveries.len(), 1);
    let payload: serde_json::Value = serde_json::from_str(&deliveries[0].payload).unwrap();
    assert_eq!(payload["data"]["amount_sat"], 980);
    assert_eq!(payload["data"]["fee_sat"], 20);
}

pub async fn create_invoice_records_the_address_it_was_requested_for<DB>(db: &DB)
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let user = crate::user::User {
        domain: "tips.example".to_string(),
        pubkey: "requested_pubkey".to_string(),
        name: "alice".to_string(),
        description: None,
    };

    create_invoice(
        db,
        "requested",
        &user,
        "lnbc1",
        i64::MAX,
        "cash.example",
        None,
    )
    .await
    .unwrap();

    let invoice = db
        .get_invoice_by_payment_hash("requested")
        .await
        .unwrap()
        .expect("the invoice is stored");
    assert_eq!(invoice.user_pubkey, "requested_pubkey");
    assert_eq!(invoice.domain.as_deref(), Some("tips.example"));
    assert_eq!(invoice.actual_domain.as_deref(), Some("cash.example"));
    assert_eq!(invoice.username.as_deref(), Some("alice"));
}

pub async fn get_or_create_setting_returns_default_on_first_call<DB>(db: &DB)
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let value = db
        .get_or_create_setting("webhook_secret", "my_secret")
        .await
        .unwrap();
    assert_eq!(value, "my_secret");
}

pub async fn get_or_create_setting_returns_existing_on_subsequent_calls<DB>(db: &DB)
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let first = db
        .get_or_create_setting("webhook_secret", "first_secret")
        .await
        .unwrap();
    let second = db
        .get_or_create_setting("webhook_secret", "different_secret")
        .await
        .unwrap();
    assert_eq!(first, "first_secret");
    assert_eq!(
        second, "first_secret",
        "should return the first value, not the new default"
    );
}
