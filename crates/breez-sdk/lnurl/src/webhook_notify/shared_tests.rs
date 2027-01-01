use crate::repository::{Invoice, LnurlRepository};
use crate::time::now_millis;
use crate::webhooks::{WebhookRepository, WebhookService};

pub async fn enqueue_webhooks_creates_delivery<DB>(db: &DB)
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let webhook_service = WebhookService::new(db.clone());
    let preimage_bytes = [10u8; 32];
    let (preimage_hex, payment_hash, invoice_str) =
        super::test_helpers::generate_test_invoice(&preimage_bytes);

    let domain = "enqueue-test.example.com";

    db.add_domain(domain).await.unwrap();
    db.upsert_user(
        &crate::user::User {
            name: "alice".to_string(),
            pubkey: "enqueue_pubkey".to_string(),
            domain: domain.to_string(),
            description: None,
        },
        None,
    )
    .await
    .unwrap();

    let now = now_millis();
    let invoice = Invoice {
        payment_hash: payment_hash.clone(),
        user_pubkey: "enqueue_pubkey".to_string(),
        invoice: invoice_str,
        preimage: Some(preimage_hex.clone()),
        invoice_expiry: i64::MAX,
        created_at: now,
        updated_at: now,
        domain: Some(domain.to_string()),
        actual_domain: None,
        username: None,
        amount_received_sat: Some(1000),
        fee_sat: None,
    };
    db.upsert_invoice(&invoice).await.unwrap();

    crate::webhook_notify::notify_webhooks(
        db,
        &webhook_service,
        std::slice::from_ref(&payment_hash),
    )
    .await
    .unwrap();

    let deliveries = db.take_pending_webhook_deliveries().await.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].identifier, payment_hash);
    assert_eq!(deliveries[0].domain, domain);

    let payload: serde_json::Value = serde_json::from_str(&deliveries[0].payload).unwrap();
    assert_eq!(payload["template"], "spark_payment_received");
    let data = &payload["data"];
    assert_eq!(data["payment_hash"], payment_hash);
    assert_eq!(data["user_pubkey"], "enqueue_pubkey");
    assert_eq!(data["preimage"], preimage_hex);
    assert_eq!(data["lightning_address"], "alice@enqueue-test.example.com");
    assert_eq!(data["amount_sat"], 1000);
}

/// The webhook names the address the invoice was requested for. The user
/// may have given the username up since, and the server may have handled
/// the request as another domain, whose webhook then gets the delivery.
pub async fn enqueue_webhooks_names_the_address_that_was_paid<DB>(db: &DB)
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let webhook_service = WebhookService::new(db.clone());
    let preimage_bytes = [13u8; 32];
    let (preimage_hex, payment_hash, invoice_str) =
        super::test_helpers::generate_test_invoice(&preimage_bytes);

    let user = |name: &str| crate::user::User {
        name: name.to_string(),
        pubkey: "paid_pubkey".to_string(),
        domain: "tips.example".to_string(),
        description: None,
    };
    db.upsert_user(&user("alice"), None).await.unwrap();
    crate::invoice_paid::create_invoice(
        db,
        &payment_hash,
        &user("alice"),
        &invoice_str,
        i64::MAX,
        "cash.example",
        None,
    )
    .await
    .unwrap();
    db.upsert_user(&user("alicia"), None).await.unwrap();
    let mut invoice = db
        .get_invoice_by_payment_hash(&payment_hash)
        .await
        .unwrap()
        .unwrap();
    invoice.preimage = Some(preimage_hex);
    db.upsert_invoice(&invoice).await.unwrap();

    crate::webhook_notify::notify_webhooks(db, &webhook_service, &[payment_hash])
        .await
        .unwrap();

    let deliveries = db.take_pending_webhook_deliveries().await.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].domain, "tips.example");
    let payload: serde_json::Value = serde_json::from_str(&deliveries[0].payload).unwrap();
    assert_eq!(payload["data"]["lightning_address"], "alice@cash.example");
}

pub async fn enqueue_webhooks_skips_invoice_without_domain<DB>(db: &DB)
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let webhook_service = WebhookService::new(db.clone());
    let preimage_bytes = [11u8; 32];
    let (preimage_hex, payment_hash, invoice_str) =
        super::test_helpers::generate_test_invoice(&preimage_bytes);

    let now = now_millis();
    let invoice = Invoice {
        payment_hash: payment_hash.clone(),
        user_pubkey: "no_domain_pubkey".to_string(),
        invoice: invoice_str,
        preimage: Some(preimage_hex),
        invoice_expiry: i64::MAX,
        created_at: now,
        updated_at: now,
        domain: None,
        actual_domain: None,
        username: None,
        amount_received_sat: None,
        fee_sat: None,
    };
    db.upsert_invoice(&invoice).await.unwrap();

    crate::webhook_notify::notify_webhooks(db, &webhook_service, &[payment_hash])
        .await
        .unwrap();

    let deliveries = db.take_pending_webhook_deliveries().await.unwrap();
    assert!(
        deliveries.is_empty(),
        "no delivery should be created for invoices without a domain"
    );
}

pub async fn enqueue_webhooks_is_idempotent<DB>(db: &DB)
where
    DB: LnurlRepository + WebhookRepository + Clone + Send + Sync + 'static,
{
    let webhook_service = WebhookService::new(db.clone());
    let preimage_bytes = [12u8; 32];
    let (preimage_hex, payment_hash, invoice_str) =
        super::test_helpers::generate_test_invoice(&preimage_bytes);

    let domain = "idempotent-test.example.com";

    db.add_domain(domain).await.unwrap();

    let now = now_millis();
    let invoice = Invoice {
        payment_hash: payment_hash.clone(),
        user_pubkey: "idem_pubkey".to_string(),
        invoice: invoice_str,
        preimage: Some(preimage_hex),
        invoice_expiry: i64::MAX,
        created_at: now,
        updated_at: now,
        domain: Some(domain.to_string()),
        actual_domain: None,
        username: None,
        amount_received_sat: Some(1000),
        fee_sat: None,
    };
    db.upsert_invoice(&invoice).await.unwrap();

    // Enqueue twice: second should be a no-op (ON CONFLICT DO NOTHING)
    crate::webhook_notify::notify_webhooks(
        db,
        &webhook_service,
        std::slice::from_ref(&payment_hash),
    )
    .await
    .unwrap();
    crate::webhook_notify::notify_webhooks(
        db,
        &webhook_service,
        std::slice::from_ref(&payment_hash),
    )
    .await
    .unwrap();

    let deliveries = db.take_pending_webhook_deliveries().await.unwrap();
    assert_eq!(
        deliveries.len(),
        1,
        "duplicate enqueue should not create a second delivery"
    );
}
