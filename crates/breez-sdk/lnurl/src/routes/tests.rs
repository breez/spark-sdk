use super::*;
use crate::repository::{
    DomainConfig, Invoice, LnurlRepositoryError, LnurlSenderComment, PendingZapReceipt,
};
use crate::user::User;
use crate::webhooks::repository::WebhookRepositoryError;
use crate::zap::Zap;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use bitcoin::hashes::{Hash, HashEngine, Hmac, HmacEngine, sha256};
use lnurl_models::ListMetadataMetadata;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::sync::watch;

// -- Mock repository -------------------------------------------------------

/// Claimed statement hash to the route that claimed it.
type ClaimedMessages = std::sync::Arc<Mutex<HashMap<Vec<u8>, String>>>;

#[derive(Clone, Default)]
struct MockRepository {
    invoices: std::sync::Arc<Mutex<HashMap<String, Invoice>>>,
    pending_zap_receipts: std::sync::Arc<Mutex<HashMap<String, PendingZapReceipt>>>,
    claimed_messages: ClaimedMessages,
}

#[async_trait::async_trait]
impl LnurlRepository for MockRepository {
    async fn delete_user(&self, _: &str, _: &str, _: &str) -> Result<bool, LnurlRepositoryError> {
        Ok(true)
    }
    async fn claim_signed_message(
        &self,
        statement_hash: &[u8],
        route: &str,
        _: i64,
    ) -> Result<bool, LnurlRepositoryError> {
        let mut claimed = self.claimed_messages.lock().unwrap();
        match claimed.entry(statement_hash.to_vec()) {
            std::collections::hash_map::Entry::Occupied(_) => Ok(false),
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(route.to_string());
                Ok(true)
            }
        }
    }
    async fn delete_expired_signed_messages(&self, _: i64) -> Result<u64, LnurlRepositoryError> {
        Ok(0)
    }
    async fn delete_old_registrations(&self, _: i64) -> Result<u64, LnurlRepositoryError> {
        Ok(0)
    }
    async fn get_user_by_name(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Option<User>, LnurlRepositoryError> {
        Ok(None)
    }
    async fn get_user_by_pubkey(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Option<User>, LnurlRepositoryError> {
        Ok(None)
    }
    async fn upsert_user(
        &self,
        _: &User,
        _: Option<crate::repository::RegistrationLimit>,
    ) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }
    async fn name_status(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<NameStatus, LnurlRepositoryError> {
        Ok(NameStatus::Free)
    }
    async fn transfer_username(
        &self,
        _: TransferRequest<'_>,
        _: StatementClaim<'_>,
    ) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }
    async fn upsert_zap(&self, _: &Zap) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }
    async fn insert_lnurl_sender_comment(
        &self,
        _: &LnurlSenderComment,
    ) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }
    async fn get_metadata_by_pubkey(
        &self,
        _: &str,
        _: u32,
        _: u32,
        _: Option<i64>,
    ) -> Result<Vec<ListMetadataMetadata>, LnurlRepositoryError> {
        Ok(vec![])
    }
    async fn list_domains(&self) -> Result<Vec<DomainConfig>, LnurlRepositoryError> {
        Ok(vec![])
    }
    async fn add_domain(&self, _: &str) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }
    async fn list_domain_aliases(
        &self,
    ) -> Result<Vec<crate::repository::DomainAliasConfig>, LnurlRepositoryError> {
        Ok(vec![])
    }
    async fn upsert_invoice(&self, invoice: &Invoice) -> Result<(), LnurlRepositoryError> {
        self.invoices
            .lock()
            .unwrap()
            .insert(invoice.payment_hash.clone(), invoice.clone());
        Ok(())
    }
    async fn get_invoice_by_payment_hash(
        &self,
        payment_hash: &str,
    ) -> Result<Option<Invoice>, LnurlRepositoryError> {
        Ok(self.invoices.lock().unwrap().get(payment_hash).cloned())
    }
    async fn get_zap_and_invoice_by_payment_hash(
        &self,
        payment_hash: &str,
    ) -> Result<(Option<Zap>, Option<Invoice>), LnurlRepositoryError> {
        Ok((
            None,
            self.invoices.lock().unwrap().get(payment_hash).cloned(),
        ))
    }
    async fn insert_pending_zap_receipt(
        &self,
        pending: &PendingZapReceipt,
    ) -> Result<(), LnurlRepositoryError> {
        self.pending_zap_receipts
            .lock()
            .unwrap()
            .insert(pending.payment_hash.clone(), pending.clone());
        Ok(())
    }
    async fn take_pending_zap_receipts(
        &self,
        _limit: u32,
    ) -> Result<Vec<PendingZapReceipt>, LnurlRepositoryError> {
        Ok(self
            .pending_zap_receipts
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect())
    }
    async fn update_pending_zap_receipt_retry(
        &self,
        _: &str,
        _: i32,
        _: i64,
    ) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }
    async fn delete_pending_zap_receipt(
        &self,
        payment_hash: &str,
    ) -> Result<(), LnurlRepositoryError> {
        self.pending_zap_receipts
            .lock()
            .unwrap()
            .remove(payment_hash);
        Ok(())
    }
    async fn get_or_create_setting(
        &self,
        _key: &str,
        default_value: &str,
    ) -> Result<String, LnurlRepositoryError> {
        Ok(default_value.to_string())
    }

    async fn set_domain_jwt(
        &self,
        _domain: &str,
        _jwt: &str,
        _key_hash: &str,
    ) -> Result<(), LnurlRepositoryError> {
        Ok(())
    }

    async fn get_webhook_payloads(
        &self,
        _: &[String],
    ) -> Result<Vec<crate::repository::WebhookPayloadData>, LnurlRepositoryError> {
        Ok(vec![])
    }
}

#[async_trait::async_trait]
impl crate::webhooks::WebhookRepository for MockRepository {
    async fn insert_webhook_deliveries(
        &self,
        _: &[crate::webhooks::NewWebhookDelivery],
    ) -> Result<(), WebhookRepositoryError> {
        Ok(())
    }
    async fn take_pending_webhook_deliveries(
        &self,
    ) -> Result<Vec<crate::webhooks::repository::WebhookDelivery>, WebhookRepositoryError> {
        Ok(vec![])
    }
    async fn update_webhook_delivery_success(
        &self,
        _: i64,
        _: i64,
        _: &str,
    ) -> Result<(), WebhookRepositoryError> {
        Ok(())
    }
    async fn update_webhook_delivery_failure(
        &self,
        _: i64,
        _: i32,
        _: i64,
        _: Option<i32>,
        _: Option<&str>,
        _: &str,
    ) -> Result<(), WebhookRepositoryError> {
        Ok(())
    }
    async fn unclaim_webhook_deliveries(&self, _: &[i64]) -> Result<(), WebhookRepositoryError> {
        Ok(())
    }
    async fn delete_webhook_deliveries_older_than(
        &self,
        _: i64,
    ) -> Result<u64, WebhookRepositoryError> {
        Ok(0)
    }
    async fn delete_webhook_delivery(&self, _: i64) -> Result<(), WebhookRepositoryError> {
        Ok(())
    }
    async fn park_webhook_delivery(&self, _: i64) -> Result<(), WebhookRepositoryError> {
        Ok(())
    }
    async fn list_webhook_configs(
        &self,
    ) -> Result<Vec<crate::webhooks::repository::WebhookConfig>, WebhookRepositoryError> {
        Ok(vec![])
    }
}

// -- Test helpers ----------------------------------------------------------

const TEST_WEBHOOK_SECRET: &str = "test_webhook_secret_0123456789abcdef";
const TEST_PREIMAGE_HEX: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";
const TEST_RECEIVER_PUBKEY: &str = "02abc123";

fn compute_payment_hash(preimage_hex: &str) -> String {
    let preimage_bytes = hex::decode(preimage_hex).unwrap();
    sha256::Hash::hash(&preimage_bytes).to_string()
}

fn compute_hmac(secret: &str, body: &[u8]) -> String {
    let mut engine = HmacEngine::<sha256::Hash>::new(secret.as_bytes());
    engine.input(body);
    let hmac: Hmac<sha256::Hash> = Hmac::from_engine(engine);
    hex::encode(hmac.to_byte_array())
}

fn make_webhook_payload(
    event_type: &str,
    preimage: Option<&str>,
    receiver_pubkey: Option<&str>,
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "id": "018677b5-e419-99d1-0000-a7030393c9af",
        "created_at": "2025-03-09T12:00:00Z",
        "updated_at": "2025-03-09T12:00:05Z",
        "network": "MAINNET",
        "request_status": "SUCCEEDED",
        "status": "TRANSFER_COMPLETED",
        "type": event_type,
        "timestamp": "2025-03-09T12:00:06Z",
        "invoice_amount": {"value": 50_000, "unit": "SATOSHI"},
        "htlc_amount": {"value": 50_000, "unit": "SATOSHI"},
    });
    if let Some(p) = preimage {
        payload["payment_preimage"] = serde_json::Value::String(p.to_string());
    }
    if let Some(r) = receiver_pubkey {
        payload["receiver_identity_public_key"] = serde_json::Value::String(r.to_string());
    }
    payload
}

fn signed_headers_and_body(secret: &str, payload: &serde_json::Value) -> (HeaderMap, Bytes) {
    let body = serde_json::to_vec(payload).unwrap();
    let sig = compute_hmac(secret, &body);
    let mut headers = HeaderMap::new();
    headers.insert("X-Spark-Signature", sig.parse().unwrap());
    (headers, Bytes::from(body))
}

fn setup_repo_with_invoice(preimage_hex: &str, receiver_pubkey: &str) -> MockRepository {
    let repo = MockRepository::default();
    let payment_hash = compute_payment_hash(preimage_hex);
    repo.invoices.lock().unwrap().insert(
        payment_hash.clone(),
        Invoice {
            payment_hash,
            user_pubkey: receiver_pubkey.to_string(),
            invoice: "lnbc1...".to_string(),
            preimage: None,
            invoice_expiry: i64::MAX,
            created_at: 0,
            updated_at: 0,
            domain: None,
            actual_domain: None,
            username: None,
            amount_received_sat: None,
            fee_sat: None,
        },
    );
    repo
}

// -- Tests -----------------------------------------------------------------

#[tokio::test]
async fn webhook_valid_payment_marks_invoice_paid() {
    let repo = setup_repo_with_invoice(TEST_PREIMAGE_HEX, TEST_RECEIVER_PUBKEY);
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());

    let payment_hash = compute_payment_hash(TEST_PREIMAGE_HEX);
    let invoice = repo
        .invoices
        .lock()
        .unwrap()
        .get(&payment_hash)
        .cloned()
        .unwrap();
    assert_eq!(invoice.preimage.as_deref(), Some(TEST_PREIMAGE_HEX));

    assert!(
        repo.pending_zap_receipts
            .lock()
            .unwrap()
            .contains_key(&payment_hash)
    );
}

#[tokio::test]
async fn webhook_millisatoshi_htlc_amount_converts_to_sat() {
    let repo = setup_repo_with_invoice(TEST_PREIMAGE_HEX, TEST_RECEIVER_PUBKEY);
    let (trigger, _rx) = watch::channel(());

    let mut payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    payload["htlc_amount"] = serde_json::json!({"value": 50_000_000, "unit": "MILLISATOSHI"});
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());

    let payment_hash = compute_payment_hash(TEST_PREIMAGE_HEX);
    let invoice = repo
        .invoices
        .lock()
        .unwrap()
        .get(&payment_hash)
        .cloned()
        .unwrap();
    assert_eq!(invoice.preimage.as_deref(), Some(TEST_PREIMAGE_HEX));
    assert_eq!(invoice.amount_received_sat, Some(50_000));
}

#[tokio::test]
async fn webhook_missing_signature_returns_unauthorized() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());
    let headers = HeaderMap::new();
    let body = Bytes::from(b"{}".to_vec());

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webhook_invalid_signature_returns_unauthorized() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    let body_bytes = serde_json::to_vec(&payload).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("X-Spark-Signature", "deadbeef".repeat(8).parse().unwrap());
    let body = Bytes::from(body_bytes);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webhook_non_hex_signature_returns_unauthorized() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let body = Bytes::from(b"{}".to_vec());
    let mut headers = HeaderMap::new();
    headers.insert("X-Spark-Signature", "not-valid-hex!".parse().unwrap());

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webhook_invalid_json_returns_bad_request() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let body_bytes = b"not json";
    let sig = compute_hmac(TEST_WEBHOOK_SECRET, body_bytes);
    let mut headers = HeaderMap::new();
    headers.insert("X-Spark-Signature", sig.parse().unwrap());
    let body = Bytes::from(body_bytes.to_vec());

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn webhook_non_receive_event_type_is_ignored() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload("SOME_OTHER_EVENT", None, None);
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn webhook_missing_preimage_returns_bad_request() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        None,
        Some(TEST_RECEIVER_PUBKEY),
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn webhook_missing_receiver_pubkey_returns_bad_request() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        None,
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn webhook_invalid_preimage_hex_returns_bad_request() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some("not-valid-hex"),
        Some(TEST_RECEIVER_PUBKEY),
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn webhook_no_matching_invoice_succeeds_silently() {
    let repo = MockRepository::default(); // no invoices
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn webhook_pubkey_mismatch_succeeds_silently() {
    let repo = setup_repo_with_invoice(TEST_PREIMAGE_HEX, "02different_pubkey");
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY), // doesn't match invoice's pubkey
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());

    // Invoice should NOT have been updated
    let payment_hash = compute_payment_hash(TEST_PREIMAGE_HEX);
    let invoice = repo
        .invoices
        .lock()
        .unwrap()
        .get(&payment_hash)
        .cloned()
        .unwrap();
    assert!(invoice.preimage.is_none());
}

#[tokio::test]
async fn webhook_already_paid_invoice_is_idempotent() {
    let repo = MockRepository::default();
    let payment_hash = compute_payment_hash(TEST_PREIMAGE_HEX);
    repo.invoices.lock().unwrap().insert(
        payment_hash.clone(),
        Invoice {
            payment_hash: payment_hash.clone(),
            user_pubkey: TEST_RECEIVER_PUBKEY.to_string(),
            invoice: "lnbc1...".to_string(),
            preimage: Some(TEST_PREIMAGE_HEX.to_string()),
            invoice_expiry: i64::MAX,
            created_at: 0,
            updated_at: 0,
            domain: None,
            actual_domain: None,
            username: None,
            amount_received_sat: None,
            fee_sat: None,
        },
    );
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    // Process the same webhook twice; it must be idempotent.
    for _ in 0..2 {
        let result = process_webhook(
            &repo,
            &crate::webhooks::WebhookService::new(repo.clone()),
            TEST_WEBHOOK_SECRET,
            &trigger,
            &headers,
            &body,
        )
        .await;
        assert!(result.is_ok());
    }

    // The zap receipt is enqueued so a prior partial failure can recover, but
    // repeated processing does not create duplicate pending entries
    // (ON CONFLICT DO NOTHING), and the publisher drops it if already published.
    assert_eq!(repo.pending_zap_receipts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn webhook_triggers_invoice_paid_notification() {
    let repo = setup_repo_with_invoice(TEST_PREIMAGE_HEX, TEST_RECEIVER_PUBKEY);
    let (trigger, rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());

    // The watch channel should have been notified
    assert!(rx.has_changed().unwrap());
}

#[tokio::test]
async fn webhook_signature_uses_correct_secret() {
    let repo = setup_repo_with_invoice(TEST_PREIMAGE_HEX, TEST_RECEIVER_PUBKEY);
    let (trigger, _rx) = watch::channel(());

    let payload = make_webhook_payload(
        "SPARK_LIGHTNING_RECEIVE_FINISHED",
        Some(TEST_PREIMAGE_HEX),
        Some(TEST_RECEIVER_PUBKEY),
    );
    // Sign with a different secret than the server expects
    let (headers, body) = signed_headers_and_body("wrong_secret", &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    let Err((status, _)) = result else {
        panic!("expected error");
    };
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webhook_lightning_send_finished_is_ignored() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = serde_json::json!({
        "id": "018677b5-e419-99d1-0000-a7030393c9af",
        "created_at": "2025-03-09T12:00:00Z",
        "updated_at": "2025-03-09T12:00:05Z",
        "network": "MAINNET",
        "request_status": "SUCCEEDED",
        "status": "PREIMAGE_PROVIDED",
        "type": "SPARK_LIGHTNING_SEND_FINISHED",
        "timestamp": "2025-03-09T12:00:06Z",
        "encoded_invoice": "lnbc50u1p...",
        "fee": {"value": 100, "unit": "SATOSHI"},
        "idempotency_key": "user-defined-key-123",
        "invoice_amount": {"value": 50_000, "unit": "SATOSHI"}
    });
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn webhook_coop_exit_finished_is_ignored() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = serde_json::json!({
        "id": "018677b5-e419-99d1-0000-a7030393c9af",
        "created_at": "2025-03-09T12:00:00Z",
        "updated_at": "2025-03-09T12:00:05Z",
        "network": "MAINNET",
        "request_status": "SUCCEEDED",
        "status": "SUCCEEDED",
        "type": "SPARK_COOP_EXIT_FINISHED",
        "timestamp": "2025-03-09T12:00:06Z",
        "fee": {"value": 500, "unit": "SATOSHI"},
        "withdrawal_address": "bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh",
        "l1_broadcast_fee": {"value": 200, "unit": "SATOSHI"},
        "exit_speed": "MEDIUM",
        "coop_exit_txid": "a1b2c3d4...",
        "expires_at": "2025-03-10T12:00:00Z",
        "total_amount": {"value": 49_300, "unit": "SATOSHI"}
    });
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn webhook_static_deposit_finished_is_ignored() {
    let repo = MockRepository::default();
    let (trigger, _rx) = watch::channel(());

    let payload = serde_json::json!({
        "id": "018677b5-e419-99d1-0000-a7030393c9af",
        "created_at": "2025-03-09T12:00:00Z",
        "updated_at": "2025-03-09T12:00:05Z",
        "network": "MAINNET",
        "request_status": "SUCCEEDED",
        "status": "TRANSFER_COMPLETED",
        "type": "SPARK_STATIC_DEPOSIT_FINISHED",
        "timestamp": "2025-03-09T12:00:06Z",
        "deposit_amount": {"value": 100_000, "unit": "SATOSHI"},
        "credit_amount": {"value": 99_500, "unit": "SATOSHI"},
        "max_fee": {"value": 1000, "unit": "SATOSHI"},
        "transaction_id": "d4e5f6a7b8c9...",
        "output_index": 0,
        "bitcoin_network": "MAINNET",
        "static_deposit_address": "bc1q..."
    });
    let (headers, body) = signed_headers_and_body(TEST_WEBHOOK_SECRET, &payload);

    let result = process_webhook(
        &repo,
        &crate::webhooks::WebhookService::new(repo.clone()),
        TEST_WEBHOOK_SECRET,
        &trigger,
        &headers,
        &body,
    )
    .await;
    assert!(result.is_ok());
}

/// A payer on an alias is sent metadata that names the alias.
/// `handle_invoice` hashes what `metadata_sent_to_payer` returns, which has
/// to be that string. No test creates an invoice.
#[tokio::test]
async fn a_payer_is_sent_the_metadata_an_invoice_is_hashed_from() {
    use crate::domain_aliases::Alias;
    use crate::test_support::{TestServer, test_db, test_state};
    use axum::http::Method;

    let db = test_db().await;
    let user = User {
        domain: "tips.example".to_string(),
        pubkey: "02abc123".to_string(),
        name: "alice".to_string(),
        description: Some("Tips \"for\" alice@tips.example\n(https://tips.example/a)".to_string()),
    };
    db.upsert_user(&user, None).await.unwrap();
    let state = test_state(db).await;
    state.domains.write().await.insert(
        "tips.example".to_string(),
        crate::domains::DomainSettings::default(),
    );
    state.aliases.write().await.insert(
        "cash.example".to_string(),
        Alias {
            target: "tips.example".to_string(),
            refusal: None,
        },
    );
    let server = TestServer::start(crate::router(state)).await;

    let pay: Value = server
        .request(Method::GET, "cash.example", "/lnurlp/alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let sent = pay["metadata"].as_str().unwrap();
    assert_eq!(sent, metadata_sent_to_payer(&user, "cash.example"));
    let sent: Value = serde_json::from_str(sent).unwrap();
    assert_eq!(
        sent,
        json!([
            [
                "text/plain",
                "Tips \"for\" alice@cash.example\n(https://cash.example/a)"
            ],
            ["text/identifier", "alice@cash.example"],
        ])
    );
}

/// A wallet that sends no description leaves the description to the server,
/// which stores none and shows its default to payers and wallets.
#[tokio::test]
async fn an_address_without_a_description_shows_the_servers_default() {
    use crate::test_support::{TestServer, test_db, test_state};
    use axum::http::Method;

    let db = test_db().await;
    let state = test_state(db.clone()).await;
    state.domains.write().await.insert(
        "tips.example".to_string(),
        crate::domains::DomainSettings::default(),
    );
    let server = TestServer::start(crate::router(state)).await;
    let ((alice_secret, alice), (bob_secret, bob)) = (transfer_key(1), transfer_key(2));
    let signed = |secret, message: &str| hex::encode(sign(secret, message).serialize_der());
    let shown = "Pay to alice@tips.example";

    let timestamp = now_u64();
    let message = signed_message::register("tips.example", "alice", None, timestamp);
    let registered: RegisterLnurlPayResponse = server
        .request(Method::POST, "tips.example", &format!("/lnurlpay/{alice}"))
        .json(&RegisterLnurlPayRequest {
            username: "alice".to_string(),
            signature: signed(&alice_secret, &message),
            timestamp,
            description: None,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(registered.description.as_deref(), Some(shown));
    let stored = db.get_user_by_name("tips.example", "alice").await.unwrap();
    assert_eq!(stored.map(|user| user.description), Some(None));

    let message = signed_message::recover("tips.example", &alice.to_string(), timestamp);
    let recovered: RecoverLnurlPayResponse = server
        .request(
            Method::POST,
            "tips.example",
            &format!("/lnurlpay/{alice}/recover"),
        )
        .json(&RecoverLnurlPayRequest {
            signature: signed(&alice_secret, &message),
            timestamp,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recovered.description, shown);

    let pay: Value = server
        .request(Method::GET, "tips.example", "/lnurlp/alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let metadata: Value = serde_json::from_str(pay["metadata"].as_str().unwrap()).unwrap();
    assert_eq!(metadata[0], json!(["text/plain", shown]));

    let (alice, bob) = (alice.to_string(), bob.to_string());
    let from_message =
        signed_message::transfer_from("tips.example", "alice", &alice, &bob, timestamp);
    let to_message =
        signed_message::transfer_to("tips.example", "alice", &alice, &bob, None, timestamp);
    let handed_over: TransferLnurlPayResponse = server
        .request(
            Method::POST,
            "tips.example",
            &format!("/lnurlpay/{bob}/transfer"),
        )
        .json(&TransferLnurlPayRequest {
            username: "alice".to_string(),
            description: None,
            from_pubkey: alice,
            from_signature: signed(&alice_secret, &from_message),
            to_signature: signed(&bob_secret, &to_message),
            timestamp: Some(timestamp),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(handed_over.description.as_deref(), Some(shown));
}

/// A wallet that sends an empty description gets an empty description: the
/// server stores and shows it as it is.
#[tokio::test]
async fn an_empty_description_stays_empty() {
    use crate::test_support::{TestServer, test_db, test_state};
    use axum::http::Method;

    let db = test_db().await;
    let state = test_state(db.clone()).await;
    state.domains.write().await.insert(
        "tips.example".to_string(),
        crate::domains::DomainSettings::default(),
    );
    let server = TestServer::start(crate::router(state)).await;
    let (secret, alice) = transfer_key(1);

    let timestamp = now_u64();
    let message = signed_message::register("tips.example", "alice", Some(""), timestamp);
    let registered: RegisterLnurlPayResponse = server
        .request(Method::POST, "tips.example", &format!("/lnurlpay/{alice}"))
        .json(&RegisterLnurlPayRequest {
            username: "alice".to_string(),
            signature: hex::encode(sign(&secret, &message).serialize_der()),
            timestamp,
            description: Some(String::new()),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(registered.description.as_deref(), Some(""));
    let stored = db.get_user_by_name("tips.example", "alice").await.unwrap();
    assert_eq!(
        stored.map(|user| user.description),
        Some(Some(String::new()))
    );

    let pay: Value = server
        .request(Method::GET, "tips.example", "/lnurlp/alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let metadata: Value = serde_json::from_str(pay["metadata"].as_str().unwrap()).unwrap();
    assert_eq!(metadata[0], json!(["text/plain", ""]));
}

// -- Signed messages -------------------------------------------------------
//
// Routes verify via SparkWallet::verify_message, which delegates to
// verify_signature_ecdsa. These exercise the candidate sets and that
// verification directly, without constructing a wallet.

use crate::test_support::{sign, transfer_key};
use spark::utils::verify_signature::verify_signature_ecdsa;

const TEST_DOMAIN: &str = "lnurl.example.com";
const OTHER_DOMAIN: &str = "other.example.com";
const TEST_DESCRIPTION: &str = "Pay to alice";

/// The candidate `signature` verifies against, mirroring what
/// [`verify_candidates`] accepts.
fn matching<'a>(
    candidates: &'a [Candidate],
    signature: &Signature,
    public_key: &PublicKey,
) -> Option<&'a Candidate> {
    let secp = Secp256k1::new();
    candidates.iter().find(|candidate| {
        verify_signature_ecdsa(&secp, &candidate.message, signature, public_key).is_ok()
    })
}

fn verifies(candidates: &[Candidate], signature: &Signature, public_key: &PublicKey) -> bool {
    matching(candidates, signature, public_key).is_some()
}

// -- Byte-level golden vectors ---------------------------------------------

/// Pins the exact bytes each route's v2 candidate covers, from the server's
/// side of the wire: a refactor of the builders that changes them changes
/// the protocol, and every deployed client with it.
#[test]
fn v2_candidate_messages_are_pinned() {
    let (_, alice) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);
    let desc_hash = signed_message::description_hash(TEST_DESCRIPTION);

    assert_eq!(
        register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP)[0]
            .message,
        format!("breez-lnurl:v2\nregister\n{TEST_DOMAIN}\nalice\n{desc_hash}\n{TEST_TIMESTAMP}")
    );
    assert_eq!(
        unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP)[0].message,
        format!("breez-lnurl:v2\nunregister\n{TEST_DOMAIN}\nalice\n{TEST_TIMESTAMP}")
    );
    assert_eq!(
        recover_candidates(TEST_DOMAIN, &alice, &alice.to_string(), TEST_TIMESTAMP)[0].message,
        format!("breez-lnurl:v2\nrecover\n{TEST_DOMAIN}\n{alice}\n{TEST_TIMESTAMP}")
    );
    assert_eq!(
        metadata_candidates(TEST_DOMAIN, &alice, &alice.to_string(), TEST_TIMESTAMP)[0].message,
        format!("breez-lnurl:v2\nmetadata\n{TEST_DOMAIN}\n{alice}\n{TEST_TIMESTAMP}")
    );
    assert_eq!(
        transfer_from_candidates(
            TEST_DOMAIN,
            "alice",
            &alice,
            &bob,
            &bob.to_string(),
            Some(TEST_TIMESTAMP)
        )[0]
        .message,
        format!(
            "breez-lnurl:v2\ntransfer-from\n{TEST_DOMAIN}\nalice\n{alice}\n{bob}\n{TEST_TIMESTAMP}"
        )
    );
    assert_eq!(
        transfer_to_candidates(
            TEST_DOMAIN,
            "alice",
            &alice,
            &bob,
            &bob.to_string(),
            Some(TEST_DESCRIPTION),
            Some(TEST_TIMESTAMP)
        )[0]
        .message,
        format!(
            "breez-lnurl:v2\ntransfer-to\n{TEST_DOMAIN}\nalice\n{alice}\n{bob}\n{desc_hash}\n{TEST_TIMESTAMP}"
        )
    );
}

/// No two distinct request tuples build the same message, across every
/// route and both transfer roles.
#[test]
fn no_two_request_tuples_build_the_same_message() {
    let (_, alice) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);
    let hex_alice = alice.to_string();
    let mut messages: Vec<String> = Vec::new();
    for domain in [TEST_DOMAIN, OTHER_DOMAIN] {
        for name in ["alice", "bob"] {
            messages.extend(
                register_candidates(domain, name, Some(TEST_DESCRIPTION), TEST_TIMESTAMP)
                    .into_iter()
                    .chain(unregister_candidates(domain, name, TEST_TIMESTAMP))
                    .chain(transfer_from_candidates(
                        domain,
                        name,
                        &alice,
                        &bob,
                        &hex_alice,
                        Some(TEST_TIMESTAMP),
                    ))
                    .chain(transfer_to_candidates(
                        domain,
                        name,
                        &alice,
                        &bob,
                        &hex_alice,
                        Some(TEST_DESCRIPTION),
                        Some(TEST_TIMESTAMP),
                    ))
                    .filter(|candidate| !candidate.legacy)
                    .map(|candidate| candidate.message),
            );
        }
        messages.extend(
            recover_candidates(domain, &alice, &hex_alice, TEST_TIMESTAMP)
                .into_iter()
                .chain(metadata_candidates(
                    domain,
                    &alice,
                    &hex_alice,
                    TEST_TIMESTAMP,
                ))
                .filter(|candidate| !candidate.legacy)
                .map(|candidate| candidate.message),
        );
        // Built inline by its route rather than by a candidate builder: it
        // is v2-only, so it has nothing to choose between.
        messages.extend(
            ["alice", "bob"]
                .map(|name| signed_message::available(domain, &hex_alice, name, TEST_TIMESTAMP)),
        );
    }

    let unique: std::collections::HashSet<&String> = messages.iter().collect();
    assert_eq!(unique.len(), messages.len(), "messages must be distinct");
}

// -- Domain binding --------------------------------------------------------

/// The whole of the fix: a v2 signature is refused once a caller-supplied
/// `Forwarded` / `X-Forwarded-Host` steers the request at another served
/// domain. The header still wins domain resolution; the signature is what
/// refuses the result.
#[test]
fn a_v2_signature_does_not_verify_for_another_served_domain() {
    let (secret, public) = transfer_key(0x11);
    let signature = sign(
        &secret,
        &register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP)[0]
            .message,
    );

    assert!(verifies(
        &register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP),
        &signature,
        &public
    ));
    assert!(
        !verifies(
            &register_candidates(
                OTHER_DOMAIN,
                "alice",
                Some(TEST_DESCRIPTION),
                TEST_TIMESTAMP
            ),
            &signature,
            &public
        ),
        "a v2 signature must not verify against a different resolved domain"
    );
}

// -- Backward compatibility -----------------------------------------------
//
// These drive the real `verify_candidates`, over the exact bytes a pre-v2
// client signs, so a client that has not migrated keeps working for the
// whole compatibility window. Every one of them flips to `is_err()` at the
// cutoff (see the TODOs on the candidate builders).

/// Serializes the tests that verify a legacy candidate, since doing so
/// increments the process-wide legacy counters that
/// `a_legacy_verify_is_counted_and_a_v2_verify_is_not` asserts on.
fn legacy_counter_guard() -> std::sync::MutexGuard<'static, ()> {
    static GUARD: Mutex<()> = Mutex::new(());
    // A test that fails while holding the guard must not cascade into the
    // others reporting a poisoned mutex instead of their own result.
    GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a pre-v2 client signs on each route, paired with the candidate set
/// the route offers it against.
///
/// The messages are reproduced literally rather than built from the
/// candidate helpers: a helper that stopped emitting the legacy form would
/// otherwise silently make the assertions vacuous.
fn old_client_requests(
    pubkey: &PublicKey,
    to_pubkey: &PublicKey,
) -> Vec<(&'static str, String, Vec<Candidate>)> {
    let hex_pubkey = pubkey.to_string();
    let hex_to = to_pubkey.to_string();
    vec![
        (
            "register",
            format!("alice-{TEST_TIMESTAMP}"),
            register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP),
        ),
        (
            "unregister, prefixed",
            format!("unregister:alice-{TEST_TIMESTAMP}"),
            unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP),
        ),
        (
            "unregister, bare",
            format!("alice-{TEST_TIMESTAMP}"),
            unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP),
        ),
        (
            "recover",
            format!("{hex_pubkey}-{TEST_TIMESTAMP}"),
            recover_candidates(TEST_DOMAIN, pubkey, &hex_pubkey, TEST_TIMESTAMP),
        ),
        (
            "metadata",
            format!("{hex_pubkey}-{TEST_TIMESTAMP}"),
            metadata_candidates(TEST_DOMAIN, pubkey, &hex_pubkey, TEST_TIMESTAMP),
        ),
        (
            "transfer",
            format!("transfer:alice-{hex_to}"),
            transfer_from_candidates(TEST_DOMAIN, "alice", pubkey, to_pubkey, &hex_to, None),
        ),
    ]
}

/// Every route still accepts the signature a pre-v2 client produces.
#[test]
fn every_route_still_accepts_a_pre_v2_signature() {
    let _guard = legacy_counter_guard();
    let (secret, public) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);

    for (label, message, candidates) in old_client_requests(&public, &bob) {
        let signature = sign(&secret, &message);
        let matched = verify_candidates(&public, &signature, &candidates, TEST_DOMAIN)
            .unwrap_or_else(|_| panic!("{label}: a pre-v2 signature must still verify"));

        assert!(matched.legacy, "{label}: must match the legacy candidate");
        assert_eq!(matched.message, message, "{label}");
    }
}

/// The pre-v2 transfer message is signed identically by both parties, so
/// one signature pair verifies in both slots. The v2 role tags are what end
/// that, and only for requests that carry a timestamp.
#[test]
fn a_pre_v2_transfer_still_verifies_in_both_slots() {
    let _guard = legacy_counter_guard();
    let (alice_secret, alice) = transfer_key(0x11);
    let (bob_secret, bob) = transfer_key(0x22);
    let hex_bob = bob.to_string();
    let from = transfer_from_candidates(TEST_DOMAIN, "alice", &alice, &bob, &hex_bob, None);
    let to = transfer_to_candidates(
        TEST_DOMAIN,
        "alice",
        &alice,
        &bob,
        &hex_bob,
        Some(TEST_DESCRIPTION),
        None,
    );

    assert_eq!(
        from[0].message, to[0].message,
        "both parties signed the same bytes before v2"
    );

    let legacy = format!("transfer:alice-{hex_bob}");
    assert!(verify_candidates(&alice, &sign(&alice_secret, &legacy), &from, TEST_DOMAIN).is_ok());
    assert!(verify_candidates(&bob, &sign(&bob_secret, &legacy), &to, TEST_DOMAIN).is_ok());
}

/// A v2 signature is preferred over the legacy candidate, so a migrated
/// client is never recorded as legacy traffic and never claims the bare
/// statement a pre-v2 client would.
#[test]
fn the_v2_candidate_is_matched_before_the_legacy_one() {
    let (secret, public) = transfer_key(0x11);
    let candidates =
        register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP);
    let signature = sign(&secret, &candidates[0].message);

    let matched = verify_candidates(&public, &signature, &candidates, TEST_DOMAIN)
        .expect("a v2 signature must verify");

    assert!(!matched.legacy);
    assert_eq!(matched.expiry, ClaimExpiry::Bounded(TEST_TIMESTAMP));
}

/// The counters are the gate on dropping the legacy candidates, so a legacy
/// verify that failed to increment one would make the tail look empty while
/// clients still depend on it.
#[test]
fn a_legacy_verify_is_counted_and_a_v2_verify_is_not() {
    let _guard = legacy_counter_guard();
    let (secret, public) = transfer_key(0x33);
    let candidates = unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP);
    drain_legacy_verifies();

    verify_candidates(
        &public,
        &sign(&secret, &candidates[0].message),
        &candidates,
        TEST_DOMAIN,
    )
    .expect("v2 verifies");
    assert!(
        drain_legacy_verifies().iter().all(|(_, count)| *count == 0),
        "a v2 verify must not be counted as legacy"
    );

    verify_candidates(
        &public,
        &sign(&secret, &format!("unregister:alice-{TEST_TIMESTAMP}")),
        &candidates,
        TEST_DOMAIN,
    )
    .expect("legacy verifies");
    let counts = drain_legacy_verifies();
    assert_eq!(
        counts
            .iter()
            .find(|(route, _)| *route == "unregister")
            .map(|(_, count)| *count),
        Some(1),
        "the legacy verify must be counted against its own route"
    );
    assert!(
        counts
            .iter()
            .filter(|(route, _)| *route != "unregister")
            .all(|(_, count)| *count == 0),
        "and against no other route"
    );

    // Draining resets, so each interval reports only its own traffic.
    assert!(drain_legacy_verifies().iter().all(|(_, count)| *count == 0));
}

/// A legacy signature stays domain-free for the whole compatibility window,
/// so it can still be aimed elsewhere by header. Flip at the cutoff.
#[test]
fn a_legacy_signature_still_verifies_for_any_served_domain() {
    let (secret, public) = transfer_key(0x11);
    let signature = sign(&secret, &format!("alice-{TEST_TIMESTAMP}"));

    for domain in [TEST_DOMAIN, OTHER_DOMAIN] {
        assert!(verifies(
            &register_candidates(domain, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP),
            &signature,
            &public
        ));
    }
}

// -- Description binding ---------------------------------------------------

#[test]
fn a_tampered_description_rejects_the_register_signature() {
    let (secret, public) = transfer_key(0x11);
    let signature = sign(
        &secret,
        &register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP)[0]
            .message,
    );

    assert!(
        !verifies(
            &register_candidates(TEST_DOMAIN, "alice", Some("Pay to mallory"), TEST_TIMESTAMP)
                .into_iter()
                .filter(|candidate| !candidate.legacy)
                .collect::<Vec<_>>(),
            &signature,
            &public
        ),
        "the description is covered by the signature"
    );
}

#[test]
fn a_tampered_description_rejects_the_transferee_signature() {
    let (secret, bob) = transfer_key(0x22);
    let (_, alice) = transfer_key(0x11);
    let to_candidates = |description| {
        transfer_to_candidates(
            TEST_DOMAIN,
            "alice",
            &alice,
            &bob,
            &bob.to_string(),
            description,
            Some(TEST_TIMESTAMP),
        )
    };
    let signature = sign(&secret, &to_candidates(Some(TEST_DESCRIPTION))[0].message);

    assert!(verifies(
        &to_candidates(Some(TEST_DESCRIPTION)),
        &signature,
        &bob
    ));
    assert!(!verifies(
        &to_candidates(Some("Pay to mallory")),
        &signature,
        &bob
    ));
}

// -- Role separation -------------------------------------------------------

/// The role tags are what keep the current owner's signature from serving
/// as the transferee's, and the other way round.
#[test]
fn the_two_transfer_roles_sign_different_bytes() {
    let (alice_secret, alice) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);
    let hex_bob = bob.to_string();
    let from = transfer_from_candidates(
        TEST_DOMAIN,
        "alice",
        &alice,
        &bob,
        &hex_bob,
        Some(TEST_TIMESTAMP),
    );
    let to = transfer_to_candidates(
        TEST_DOMAIN,
        "alice",
        &alice,
        &bob,
        &hex_bob,
        Some(TEST_DESCRIPTION),
        Some(TEST_TIMESTAMP),
    );
    let signature = sign(&alice_secret, &from[0].message);

    assert!(verifies(&from, &signature, &alice));
    assert!(
        !verifies(&to, &signature, &alice),
        "the current owner's signature must not fill the transferee's slot"
    );
}

/// A transfer authorization names the direction, so the reversed pair is a
/// different transfer rather than the same one.
#[test]
fn a_transfer_authorization_names_its_direction() {
    let (alice_secret, alice) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);
    let forward = transfer_from_candidates(
        TEST_DOMAIN,
        "alice",
        &alice,
        &bob,
        &bob.to_string(),
        Some(TEST_TIMESTAMP),
    );
    let reversed = transfer_from_candidates(
        TEST_DOMAIN,
        "alice",
        &bob,
        &alice,
        &alice.to_string(),
        Some(TEST_TIMESTAMP),
    );
    let signature = sign(&alice_secret, &forward[0].message);

    assert!(!verifies(&reversed, &signature, &alice));
}

/// A recover signature is not a metadata credential, and the reverse. Until
/// the cutoff the shared legacy message keeps both interchangeable, which is
/// what the second half asserts; flip it then.
#[test]
fn recover_and_metadata_sign_different_bytes() {
    let (secret, public) = transfer_key(0x11);
    let hex = public.to_string();
    let recover = recover_candidates(TEST_DOMAIN, &public, &hex, TEST_TIMESTAMP);
    let metadata = metadata_candidates(TEST_DOMAIN, &public, &hex, TEST_TIMESTAMP);
    let v2_only = |candidates: Vec<Candidate>| {
        candidates
            .into_iter()
            .filter(|candidate| !candidate.legacy)
            .collect::<Vec<_>>()
    };

    let signature = sign(&secret, &recover[0].message);
    assert!(!verifies(&v2_only(metadata), &signature, &public));

    let legacy = sign(&secret, &format!("{hex}-{TEST_TIMESTAMP}"));
    assert!(
        verifies(&recover, &legacy, &public)
            && verifies(
                &metadata_candidates(TEST_DOMAIN, &public, &hex, TEST_TIMESTAMP),
                &legacy,
                &public
            ),
        "the shared legacy message keeps the two interchangeable until the cutoff"
    );
}

// -- Transfer timestamp ----------------------------------------------------

/// Stripping `timestamp` from a v2 transfer request must fail rather than
/// fall back to the legacy path: the absent timestamp selects the legacy
/// candidate alone, and the v2 signature does not verify against it.
#[test]
fn stripping_the_transfer_timestamp_does_not_downgrade() {
    let (alice_secret, alice) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);
    let hex_bob = bob.to_string();
    let signed = transfer_from_candidates(
        TEST_DOMAIN,
        "alice",
        &alice,
        &bob,
        &hex_bob,
        Some(TEST_TIMESTAMP),
    );
    let signature = sign(&alice_secret, &signed[0].message);

    let stripped = transfer_from_candidates(TEST_DOMAIN, "alice", &alice, &bob, &hex_bob, None);
    assert!(
        stripped.iter().all(|candidate| candidate.legacy),
        "an absent timestamp offers only the legacy message"
    );
    assert!(!verifies(&stripped, &signature, &alice));
}

#[test]
fn a_v2_transfer_claim_is_bounded_and_a_legacy_one_is_not() {
    let (_, alice) = transfer_key(0x11);
    let (_, bob) = transfer_key(0x22);
    let hex_bob = bob.to_string();

    assert_eq!(
        transfer_from_candidates(
            TEST_DOMAIN,
            "alice",
            &alice,
            &bob,
            &hex_bob,
            Some(TEST_TIMESTAMP)
        )[0]
        .expiry,
        ClaimExpiry::Bounded(TEST_TIMESTAMP)
    );
    assert_eq!(
        transfer_from_candidates(TEST_DOMAIN, "alice", &alice, &bob, &hex_bob, None)[0].expiry,
        ClaimExpiry::Unbounded,
        "nothing bounds the legacy message in time, so its claim is never pruned"
    );
}

#[test]
fn a_bounded_claim_outlives_the_timestamp_it_covers() {
    // Pruning the claim any earlier would put the statement back in play
    // while `timestamp_is_fresh` still accepts it.
    assert!(
        ClaimExpiry::Bounded(TEST_TIMESTAMP).expires_at()
            >= i64::try_from(TEST_TIMESTAMP + ACCEPTABLE_TIME_DIFF_SECS).unwrap()
    );
    assert_eq!(ClaimExpiry::Unbounded.expires_at(), i64::MAX);
}

/// Bounded symmetrically, so a device whose clock runs fast still works.
/// An asymmetric future bound would cap a stolen authorization slightly
/// tighter at the cost of a route that fails where every other one works.
#[test]
fn the_accept_window_is_symmetric_around_now() {
    // Fixed `now`, so a clock tick between the bound and the check cannot
    // move the boundary by a second.
    let now = TEST_TIMESTAMP;

    assert!(is_fresh_at(now, now));
    assert!(is_fresh_at(now - ACCEPTABLE_TIME_DIFF_SECS, now));
    assert!(is_fresh_at(now + ACCEPTABLE_TIME_DIFF_SECS, now));
    assert!(!is_fresh_at(now - ACCEPTABLE_TIME_DIFF_SECS - 1, now));
    assert!(!is_fresh_at(now + ACCEPTABLE_TIME_DIFF_SECS + 1, now));
}

#[test]
fn a_transfer_outside_the_window_is_told_apart_from_a_bad_signature() {
    assert_ne!(transfer_expired().1.0, invalid_timestamp().1.0);
    assert_ne!(
        invalid_signature_for_domain(TEST_DOMAIN).1.0,
        invalid_signature_for_domain(OTHER_DOMAIN).1.0
    );
}

// -- Metadata credential source --------------------------------------------

fn header_map(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        headers.insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            axum::http::HeaderValue::from_str(value).unwrap(),
        );
    }
    headers
}

#[test]
fn the_metadata_signature_header_wins_over_the_query_param() {
    let headers = header_map(&[
        (METADATA_SIGNATURE_HEADER, "beef"),
        (METADATA_TIMESTAMP_HEADER, "1752000000"),
    ]);

    assert_eq!(
        metadata_credentials(&headers, Some("dead".into()), Some(1)).unwrap(),
        ("beef".to_string(), 1_752_000_000)
    );
}

#[test]
fn the_metadata_query_params_are_the_fallback() {
    assert_eq!(
        metadata_credentials(&HeaderMap::new(), Some("dead".into()), Some(7)).unwrap(),
        ("dead".to_string(), 7)
    );
}

#[test]
fn a_malformed_metadata_header_is_refused_rather_than_falling_through() {
    let headers = header_map(&[(METADATA_TIMESTAMP_HEADER, "not-a-number")]);
    let err = metadata_credentials(&headers, Some("dead".into()), Some(7))
        .expect_err("a header that fails to parse must not fall back to the query param");

    assert_eq!(err.0, StatusCode::BAD_REQUEST);
}

#[test]
fn a_metadata_request_with_no_credential_at_all_is_refused() {
    assert_eq!(
        metadata_credentials(&HeaderMap::new(), None, None)
            .expect_err("neither source present")
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn amount_bounds_accepts_within_range() {
    for amount in [1_000, 2_500_000, 4_000_000_000] {
        assert!(
            validate_amount_bounds(amount, 1_000, 4_000_000_000).is_ok(),
            "{amount} msat is within bounds and must be accepted"
        );
    }
}

#[test]
fn amount_bounds_rejects_out_of_range() {
    // Below min (including zero) and above max must both be rejected.
    for amount in [0, 999, 4_000_000_001] {
        let err = validate_amount_bounds(amount, 1_000, 4_000_000_000)
            .expect_err("out-of-bounds amount must be rejected");
        assert_eq!(err.0, StatusCode::OK, "LNURL errors use HTTP 200");
        assert_eq!(err.1.0["reason"], "amount out of bounds");
    }
}

// -- unregister signature domain separation --------------------------------

const TEST_TIMESTAMP: u64 = 1_752_000_000;

/// Whether `signature` authorizes unregistering `username`, mirroring what
/// the route accepts.
fn authorizes_unregister(
    public_key: &PublicKey,
    signature: &Signature,
    username: &str,
    timestamp: u64,
) -> bool {
    verifies(
        &unregister_candidates(TEST_DOMAIN, username, timestamp),
        signature,
        public_key,
    )
}

fn registered_as(name: &str) -> User {
    User {
        domain: "example.com".to_string(),
        pubkey: "02abc123".to_string(),
        name: name.to_string(),
        description: None,
    }
}

#[test]
fn unregister_accepts_the_v2_and_both_legacy_messages() {
    let messages: Vec<String> = unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP)
        .into_iter()
        .map(|candidate| candidate.message)
        .collect();

    assert_eq!(
        messages,
        vec![
            format!("breez-lnurl:v2\nunregister\n{TEST_DOMAIN}\nalice\n{TEST_TIMESTAMP}"),
            format!("unregister:alice-{TEST_TIMESTAMP}"),
            format!("alice-{TEST_TIMESTAMP}"),
        ]
    );
}

#[test]
fn unregister_signature_authorizes_unregister() {
    let (secret_key, public_key) = transfer_key(0x11);
    let signature = sign(&secret_key, &format!("unregister:alice-{TEST_TIMESTAMP}"));

    assert!(authorizes_unregister(
        &public_key,
        &signature,
        "alice",
        TEST_TIMESTAMP
    ));
}

#[test]
fn register_signature_still_verifies_against_the_legacy_message() {
    let (secret_key, public_key) = transfer_key(0x11);
    let signature = sign(&secret_key, &format!("alice-{TEST_TIMESTAMP}"));

    // Register's format keeps verifying while clients migrate. What stops it
    // deleting the address is the claim register takes on the same
    // statement, covered by
    // `register_and_legacy_unregister_claim_one_statement`. Flip this to
    // assert!(!...) when the legacy candidate is removed.
    assert!(authorizes_unregister(
        &public_key,
        &signature,
        "alice",
        TEST_TIMESTAMP
    ));
}

#[test]
fn register_and_legacy_unregister_claim_one_statement() {
    let (_, public_key) = transfer_key(0x11);

    // Register signs "{username}-{timestamp}" and the legacy unregister
    // candidate covers those exact bytes, so both routes claim one
    // statement and the second to present it is refused.
    let registered = statement_hash(&public_key, &format!("alice-{TEST_TIMESTAMP}"));
    let mut candidates = unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP)
        .into_iter()
        .map(|candidate| statement_hash(&public_key, &candidate.message));

    assert!(candidates.any(|hash| hash == registered));
}

/// The v2 messages carry distinct route tags, so the two no longer share a
/// statement once both sides speak v2.
#[test]
fn v2_register_and_unregister_claim_different_statements() {
    let (_, public_key) = transfer_key(0x11);

    assert_ne!(
        statement_hash(
            &public_key,
            &register_candidates(TEST_DOMAIN, "alice", Some(TEST_DESCRIPTION), TEST_TIMESTAMP)[0]
                .message
        ),
        statement_hash(
            &public_key,
            &unregister_candidates(TEST_DOMAIN, "alice", TEST_TIMESTAMP)[0].message
        )
    );
}

#[test]
fn prefixed_unregister_claims_a_different_statement_than_register() {
    let (_, public_key) = transfer_key(0x11);

    assert_ne!(
        statement_hash(&public_key, &format!("alice-{TEST_TIMESTAMP}")),
        statement_hash(&public_key, &format!("unregister:alice-{TEST_TIMESTAMP}"))
    );
}

#[test]
fn a_statement_is_bound_to_the_pubkey_that_signed_it() {
    let (_, first) = transfer_key(0x11);
    let (_, second) = transfer_key(0x22);
    let signed = format!("alice-{TEST_TIMESTAMP}");

    assert_ne!(
        statement_hash(&first, &signed),
        statement_hash(&second, &signed)
    );
}

#[test]
fn a_pubkey_signature_does_not_delete_the_registered_address() {
    // recover and list_metadata sign "{pubkey}-{timestamp}", and a metadata
    // signature travels in the request URL. That signature does verify against
    // the legacy candidate, so the name it covers is what stops the deletion.
    let (secret_key, public_key) = transfer_key(0x11);
    let pubkey_hex = public_key.to_string();
    let signature = sign(&secret_key, &format!("{pubkey_hex}-{TEST_TIMESTAMP}"));

    assert!(
        authorizes_unregister(&public_key, &signature, &pubkey_hex, TEST_TIMESTAMP),
        "the signature itself still verifies while the legacy form is accepted"
    );
    assert_eq!(
        unregister_action(&pubkey_hex, Some(&registered_as("alice"))),
        UnregisterAction::NameMismatch
    );
}

#[test]
fn deleting_requires_the_signed_name_to_be_the_registered_one() {
    assert_eq!(
        unregister_action("alice", Some(&registered_as("alice"))),
        UnregisterAction::Delete
    );
    assert_eq!(
        unregister_action("bob", Some(&registered_as("alice"))),
        UnregisterAction::NameMismatch
    );
}

#[test]
fn unregistering_an_address_that_is_already_gone_succeeds() {
    // Nothing to remove, so the request's goal already holds. Reporting
    // success is what lets a client holding a stale name clear it.
    assert_eq!(
        unregister_action("alice", None),
        UnregisterAction::AlreadyGone
    );
}

#[test]
fn a_username_cannot_produce_the_unregister_prefix() {
    // The prefix only separates because ':' is outside the username charset.
    assert!(validate_username("unregister:alice").is_err());
}

#[test]
fn a_username_may_hold_the_lud16_characters() {
    for name in ["alice", "0", "a-b", "a_b", "a.b", "a.b.c", "_a-"] {
        assert!(validate_username(name).is_ok(), "{name} was refused");
    }
}

#[test]
fn a_username_cannot_hold_a_tag() {
    for name in ["alice+shop", "+shop", "+"] {
        assert!(validate_username(name).is_err(), "{name} was accepted");
    }
}

#[test]
fn a_username_cannot_hold_characters_outside_lud16() {
    let names = [
        "a?b", "a#b", "a/b", "a%b", "a&b", "a=b", "a!b", "a$b", "a'b", "a*b", "a^b", "a`b", "a{b",
        "a|b", "a}b", "a~b", "a b", "a@b", "a\nb", "Alice", "\u{e9}",
    ];
    for name in names {
        assert!(validate_username(name).is_err(), "{name:?} was accepted");
    }
}

#[test]
fn a_username_cannot_start_end_or_repeat_a_dot() {
    for name in [".a", "a.", "a..b", "."] {
        assert!(validate_username(name).is_err(), "{name} was accepted");
    }
}

#[test]
fn a_username_needs_a_letter_or_digit() {
    for name in ["_", "-", "__", "-_-", "-.-"] {
        assert!(validate_username(name).is_err(), "{name} was accepted");
    }
}

// -- Zap request validation ------------------------------------------------

fn zap_request(tags: Vec<nostr::Tag>, keys: &nostr::Keys) -> Event {
    nostr::EventBuilder::new(nostr::Kind::ZapRequest, "")
        .tags(tags)
        .sign_with_keys(keys)
        .unwrap()
}

/// The tags every zap request needs to get past the earlier rules.
fn base_tags() -> Vec<nostr::Tag> {
    vec![
        nostr::Tag::public_key(nostr::Keys::generate().public_key),
        nostr::Tag::from_standardized_without_cell(TagStandard::Relays(vec![
            "wss://relay.example".parse().unwrap(),
        ])),
    ]
}

fn uppercase_p_tag(pubkey: nostr::PublicKey) -> nostr::Tag {
    nostr::Tag::from_standardized_without_cell(TagStandard::PublicKey {
        public_key: pubkey,
        relay_url: None,
        alias: None,
        uppercase: true,
    })
}

/// The key the request would be receipted with, as a sender reads it from
/// the LNURL-pay response.
fn receipt_signer() -> (nostr::Keys, XOnlyPublicKey) {
    let keys = nostr::Keys::generate();
    let xonly = keys.public_key.xonly().unwrap();
    (keys, xonly)
}

#[test]
fn zap_request_without_a_p_tag_is_accepted() {
    let (_, signer) = receipt_signer();
    let event = zap_request(base_tags(), &nostr::Keys::generate());
    assert!(validate_nostr_zap_request(1000, &event, signer).is_ok());
}

#[test]
fn zap_request_with_a_stale_created_at_is_accepted() {
    // NIP-57 sets no timestamp tolerance, and a sender's clock is not ours
    // to police; a request is held to one receipt instead.
    let (_, signer) = receipt_signer();
    let event = nostr::EventBuilder::new(nostr::Kind::ZapRequest, "")
        .tags(base_tags())
        .custom_created_at(nostr::Timestamp::from(1_600_000_000))
        .sign_with_keys(&nostr::Keys::generate())
        .unwrap();
    assert!(validate_nostr_zap_request(1000, &event, signer).is_ok());
}

/// Rule 8: a `P` tag pins the key the sender expects to sign the receipt,
/// so it has to be this user's, not the sender's own.
#[test]
fn zap_request_p_tag_must_be_the_receipt_signer() {
    let (signer_keys, signer) = receipt_signer();
    let sender = nostr::Keys::generate();

    let mut tags = base_tags();
    tags.push(uppercase_p_tag(signer_keys.public_key));
    assert!(validate_nostr_zap_request(1000, &zap_request(tags, &sender), signer).is_ok());

    let mut tags = base_tags();
    tags.push(uppercase_p_tag(sender.public_key));
    assert!(
        validate_nostr_zap_request(1000, &zap_request(tags, &sender), signer).is_err(),
        "a 'P' tag pinning any key but the receipt signer must be rejected"
    );
}

#[test]
fn zap_request_with_multiple_p_tags_is_rejected() {
    let (signer_keys, signer) = receipt_signer();
    let sender = nostr::Keys::generate();
    let mut tags = base_tags();
    tags.push(uppercase_p_tag(signer_keys.public_key));
    tags.push(uppercase_p_tag(signer_keys.public_key));
    assert!(validate_nostr_zap_request(1000, &zap_request(tags, &sender), signer).is_err());
}

// -- Advertised nostr pubkey ----------------------------------------------

/// The key an address advertises must be the one its receipts are signed
/// with, which is the whole of NIP-57 Appendix F. Signing here mirrors
/// `publish_zap_receipt`, so advertising the server key, or deriving from
/// the wrong field, fails this.
#[test]
fn an_address_advertises_the_key_its_receipts_are_signed_with() {
    let server = nostr::Keys::generate();
    let owner = "02a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
    let other_owner = "03f0e1d2c3b4a5968778695a4b3c2d1e0f9a8b7c6d5e4f30211203f4e5d6c7b8a9";

    let request = zap_request(base_tags(), &nostr::Keys::generate());
    let receipt = nostr::EventBuilder::zap_receipt("lnbc1", Some("preimage".to_string()), &request)
        .sign_with_keys(&crate::zap::derive_user_nostr_keys(&server, owner).unwrap())
        .unwrap();

    let advertised = user_nostr_pubkey(Some(&server), owner).unwrap();
    assert_eq!(
        advertised,
        Some(receipt.pubkey.xonly().unwrap()),
        "the advertised key does not verify this address's own receipts"
    );
    assert_ne!(
        user_nostr_pubkey(Some(&server), other_owner).unwrap(),
        advertised,
        "two owners advertising one key makes their receipts interchangeable"
    );
}

#[test]
fn no_nostr_key_advertises_no_zap_support() {
    assert_eq!(user_nostr_pubkey(None, "02ab").unwrap(), None);
}

// -- lnurl tag ------------------------------------------------------------

#[test]
fn a_logged_tag_is_bounded() {
    let real = "lnurl1dp68gurn8ghj7cmpddjjucmpwd5z7tnhv4kxctttdehhwm30d3h82unvwqhkyetyw35k6etkd93x2uch9e86k";
    assert_eq!(for_log(real), real, "a real lnurl must not be truncated");

    let huge = "a".repeat(32_000);
    let logged = for_log(&huge);
    assert!(
        logged.chars().count() < 300,
        "logged {} chars",
        logged.chars().count()
    );
    assert!(logged.ends_with("... (truncated)"));
}

#[test]
fn lnurl_tag_decodes_every_shape_senders_emit() {
    // bech32, the only form NIP-57 describes, in both cases.
    let bech32_lower = "lnurl1dp68gurn8ghj7cmpddjjucmpwd5z7tnhv4kxctttdehhwm30d3h82unvwqhkyetyw35k6etkd93x2uch9e86k";
    assert_eq!(
        decode_lnurl_tag(bech32_lower),
        decode_lnurl_tag(&bech32_lower.to_uppercase()),
        "bech32 is case insensitive, so both spellings must resolve alike"
    );
    assert!(
        decode_lnurl_tag(bech32_lower).is_some_and(|decoded| decoded.starts_with("https://")),
        "expected an http(s) url, got {:?}",
        decode_lnurl_tag(bech32_lower)
    );

    // A bare lightning address, which senders emit despite the spec.
    assert_eq!(
        decode_lnurl_tag("alice@example.com").as_deref(),
        Some("https://example.com/.well-known/lnurlp/alice")
    );

    // A plain url, likewise.
    assert_eq!(
        decode_lnurl_tag("https://example.com/.well-known/lnurlp/alice").as_deref(),
        Some("https://example.com/.well-known/lnurlp/alice")
    );

    assert_eq!(decode_lnurl_tag("not an lnurl"), None);
}

#[test]
fn lnurl_tag_matches_only_the_address_being_paid() {
    for lnurl in [
        "https://example.com/.well-known/lnurlp/alice",
        "https://example.com/lnurlp/alice",
        "https://example.com/lnurlp/alice/",
        "https://example.com/.well-known/lnurlp/alice+shop",
        "lnurlp://example.com/lnurlp/alice",
        "https://EXAMPLE.com/lnurlp/Alice",
    ] {
        assert!(
            lnurl_targets_address(lnurl, "example.com", "alice"),
            "{lnurl} should address alice@example.com"
        );
    }

    for lnurl in [
        "https://example.com/.well-known/lnurlp/bob",
        "https://other.com/.well-known/lnurlp/alice",
        "https://example.com/lnurlp/alice/extra",
    ] {
        assert!(
            !lnurl_targets_address(lnurl, "example.com", "alice"),
            "{lnurl} should not address alice@example.com"
        );
    }
}

// -- Address lookup --------------------------------------------------------

#[tokio::test]
async fn a_payer_resolves_a_tagged_address_to_its_user() {
    let server = server_with_user("alice").await;
    let untagged = get(&server, "tips.example", "/.well-known/lnurlp/alice", &[]).await;

    for path in [
        "/.well-known/lnurlp/alice+shop",
        "/.well-known/lnurlp/alice%2Bshop",
        "/lnurlp/alice+shop",
    ] {
        let tagged = get(&server, "tips.example", path, &[]).await;
        assert_eq!(tagged, untagged, "{path}");
    }
}

#[tokio::test]
async fn a_payer_resolves_a_stored_name_without_a_letter_or_digit() {
    let server = server_with_user("-_-").await;
    let response = get(&server, "tips.example", "/.well-known/lnurlp/-_-", &[]).await;
    assert_eq!(
        response["callback"],
        "https://tips.example/lnurlp/-_-/invoice"
    );
}

// -- Ownership -------------------------------------------------------------

const OWNERSHIP_MESSAGE: &str = "example-service-1234";

/// A server for `tips.example`, where the user `name` is registered to the
/// key of `transfer_key(1)`, and `cash.example` is an alias of it.
async fn server_with_user(name: &str) -> crate::test_support::TestServer {
    use crate::domain_aliases::Alias;
    use crate::test_support::{TestServer, test_db, test_state};

    let db = test_db().await;
    let user = User {
        domain: "tips.example".to_string(),
        pubkey: transfer_key(1).1.to_string(),
        name: name.to_string(),
        description: None,
    };
    db.upsert_user(&user, None).await.unwrap();
    let state = test_state(db).await;
    state.domains.write().await.insert(
        "tips.example".to_string(),
        crate::domains::DomainSettings::default(),
    );
    state.aliases.write().await.insert(
        "cash.example".to_string(),
        Alias {
            target: "tips.example".to_string(),
            refusal: None,
        },
    );
    TestServer::start(crate::router(state)).await
}

async fn get(
    server: &crate::test_support::TestServer,
    domain: &str,
    path: &str,
    query: &[(&str, &str)],
) -> Value {
    server
        .request(axum::http::Method::GET, domain, path)
        .query(query)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// The path of the ownership check the LNURL-pay response of `name` on
/// `domain` points to, after checking it is a URL on that domain.
async fn ownership_path(
    server: &crate::test_support::TestServer,
    domain: &str,
    name: &str,
) -> String {
    let pay = get(server, domain, &format!("/.well-known/lnurlp/{name}"), &[]).await;
    let url = pay["ownershipVerify"].as_str().unwrap();
    let origin = format!("https://{domain}");
    assert_eq!(url, format!("{origin}/lnurlp/{name}/ownership"));
    url.strip_prefix(&origin).unwrap().to_string()
}

async fn check_ownership(
    server: &crate::test_support::TestServer,
    domain: &str,
    path: &str,
    message: &str,
    signature: &str,
) -> Value {
    get(
        server,
        domain,
        path,
        &[("message", message), ("signature", signature)],
    )
    .await
}

#[tokio::test]
async fn the_owner_of_an_address_proves_it_with_a_signed_message() {
    let server = server_with_user("alice").await;
    let path = ownership_path(&server, "tips.example", "alice").await;
    let check = |signature: String| {
        let (server, path) = (&server, path.clone());
        async move {
            check_ownership(server, "tips.example", &path, OWNERSHIP_MESSAGE, &signature).await
        }
    };
    let (owner_secret, owner) = transfer_key(1);
    let (other_secret, _) = transfer_key(2);
    let signature = sign(&owner_secret, OWNERSHIP_MESSAGE);

    let proven = json!({ "valid": true, "pubkey": owner.to_string() });
    assert_eq!(check(hex::encode(signature.serialize_der())).await, proven);
    assert_eq!(
        check(hex::encode(signature.serialize_compact())).await,
        proven
    );

    let not_proven = json!({ "valid": false });
    let by_another_key = sign(&other_secret, OWNERSHIP_MESSAGE).serialize_der();
    assert_eq!(check(hex::encode(by_another_key)).await, not_proven);
    let of_another_message = sign(&owner_secret, "example-service-5678").serialize_der();
    assert_eq!(check(hex::encode(of_another_message)).await, not_proven);
    assert_eq!(check("not hex".to_string()).await, not_proven);
    assert_eq!(check(hex::encode([1u8; 10])).await, not_proven);

    let unknown_user = check_ownership(
        &server,
        "tips.example",
        "/lnurlp/bob/ownership",
        OWNERSHIP_MESSAGE,
        &hex::encode(signature.serialize_der()),
    )
    .await;
    assert_eq!(unknown_user, not_proven);
}

/// A service that resolved an address on an alias checks ownership on the
/// alias, the origin it resolved the address on.
#[tokio::test]
async fn an_address_on_an_alias_is_proven_on_the_alias() {
    let server = server_with_user("alice").await;
    let path = ownership_path(&server, "cash.example", "alice").await;
    let (owner_secret, owner) = transfer_key(1);
    let signature = hex::encode(sign(&owner_secret, OWNERSHIP_MESSAGE).serialize_der());

    let proven = check_ownership(
        &server,
        "cash.example",
        &path,
        OWNERSHIP_MESSAGE,
        &signature,
    )
    .await;
    assert_eq!(
        proven,
        json!({ "valid": true, "pubkey": owner.to_string() })
    );
}

/// The ownership check of the user named `verify` shares its first segments
/// with the LUD-21 verify route.
#[tokio::test]
async fn the_user_named_verify_proves_ownership() {
    let server = server_with_user("verify").await;
    let path = ownership_path(&server, "tips.example", "verify").await;
    let (owner_secret, owner) = transfer_key(1);
    let signature = hex::encode(sign(&owner_secret, OWNERSHIP_MESSAGE).serialize_der());

    let proven = check_ownership(
        &server,
        "tips.example",
        &path,
        OWNERSHIP_MESSAGE,
        &signature,
    )
    .await;
    assert_eq!(
        proven,
        json!({ "valid": true, "pubkey": owner.to_string() })
    );
}

/// An answer follows the address's current owner, so no cache may keep it.
#[tokio::test]
async fn ownership_answers_are_not_cached() {
    let server = server_with_user("alice").await;
    let (owner_secret, _) = transfer_key(1);
    let signature = hex::encode(sign(&owner_secret, OWNERSHIP_MESSAGE).serialize_der());

    // The owner, and a name nobody owns.
    for path in ["/lnurlp/alice/ownership", "/lnurlp/bob/ownership"] {
        let response = server
            .request(axum::http::Method::GET, "tips.example", path)
            .query(&[("message", OWNERSHIP_MESSAGE), ("signature", &signature)])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}
