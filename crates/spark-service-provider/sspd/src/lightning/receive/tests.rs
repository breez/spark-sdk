use super::*;
use crate::lightning::node::mock::MockLightningNode;
use crate::postgresql::PostgresLightningStore;
use crate::postgresql::testing::TestDatabase;

fn pubkey(byte: u8) -> PublicKey {
    use bitcoin::secp256k1::{Secp256k1, SecretKey};
    let secp = Secp256k1::new();
    PublicKey::from_secret_key(&secp, &SecretKey::from_slice(&[byte; 32]).expect("secret"))
}

#[test]
fn poisson_quantile_matches_known_cdfs() {
    assert_eq!(poisson_quantile(0.0, 0.99), 0);
    // Poisson(3): CDF(7) = 0.988 < 0.99 <= CDF(8) = 0.996.
    assert_eq!(poisson_quantile(3.0, 0.99), 8);
    // Poisson(1): CDF(3) = 0.981 < 0.99 <= CDF(4) = 0.996.
    assert_eq!(poisson_quantile(1.0, 0.99), 4);
    assert!(poisson_quantile(6.0, 0.50) <= poisson_quantile(6.0, 0.99));
}

#[test]
fn min_blocks_until_deadline_covers_window_and_headroom() {
    let window = Duration::from_mins(30);
    let expected_mean = (window.as_secs_f64() + SETTLE_HEADROOM.as_secs_f64())
        / ASSUMED_BLOCK_INTERVAL.as_secs_f64();
    assert!(f64::from(min_blocks_until_deadline(window)) > expected_mean);
    assert!(min_blocks_until_deadline(Duration::from_hours(1)) > min_blocks_until_deadline(window));
}

#[test]
fn hold_invoices_demand_the_cltv_the_configured_expiry_needs() {
    let delta = |secs| hold_invoice_cltv_delta(Duration::from_secs(secs));
    assert!(delta(0).is_err());
    assert_eq!(
        u32::from(delta(1800).unwrap()),
        min_blocks_until_deadline(Duration::from_mins(30)) + LDK_HTLC_FAIL_BACK_BUFFER_BLOCKS
    );
    assert!(delta(24 * 60 * 60).unwrap() > delta(1800).unwrap());
    assert!(delta(7 * 24 * 60 * 60).is_err());
}

#[tokio::test]
async fn request_creates_invoice_and_is_idempotent() {
    let database = TestDatabase::new().await;
    let node: Arc<dyn LightningNode> = Arc::new(MockLightningNode);
    let store: Arc<dyn LightningStore> =
        Arc::new(PostgresLightningStore::new(Arc::clone(&database.pool)));
    let service = LightningReceiveService::new(
        Arc::clone(&node),
        Arc::clone(&store),
        None,
        hold_invoice_cltv_delta(Duration::from_mins(30)).unwrap(),
    );

    let payment_hash = [7u8; 32];
    let user = pubkey(3);
    let first = service
        .request_lightning_receive(
            payment_hash,
            2_000,
            &user,
            &user,
            &InvoiceDescription::Memo("test".into()),
            3600,
            false,
        )
        .await
        .expect("request");
    assert!(!first.encoded_invoice.is_empty());
    assert_eq!(first.amount_sats, 2_000);
    assert_eq!(store.pending_receives().await.unwrap().len(), 1);

    let second = service
        .request_lightning_receive(
            payment_hash,
            2_000,
            &user,
            &user,
            &InvoiceDescription::Memo("test".into()),
            3600,
            false,
        )
        .await
        .expect("request");
    assert_eq!(first.id, second.id);
    assert_eq!(store.pending_receives().await.unwrap().len(), 1);
}

#[tokio::test]
async fn request_rejects_payment_hash_taken_by_another_request() {
    let database = TestDatabase::new().await;
    let node: Arc<dyn LightningNode> = Arc::new(MockLightningNode);
    let store: Arc<dyn LightningStore> =
        Arc::new(PostgresLightningStore::new(Arc::clone(&database.pool)));
    let service = LightningReceiveService::new(
        Arc::clone(&node),
        Arc::clone(&store),
        None,
        hold_invoice_cltv_delta(Duration::from_mins(30)).unwrap(),
    );

    let payment_hash = [8u8; 32];
    let alice = pubkey(1);
    service
        .request_lightning_receive(
            payment_hash,
            2_000,
            &alice,
            &alice,
            &InvoiceDescription::Memo("test".into()),
            3600,
            false,
        )
        .await
        .expect("alice's request");

    let bob = pubkey(2);
    let other_user = service
        .request_lightning_receive(
            payment_hash,
            2_000,
            &bob,
            &bob,
            &InvoiceDescription::Memo("test".into()),
            3600,
            false,
        )
        .await;
    assert!(matches!(
        other_user,
        Err(LightningReceiveError::PaymentHashConflict)
    ));

    let other_amount = service
        .request_lightning_receive(
            payment_hash,
            3_000,
            &alice,
            &alice,
            &InvoiceDescription::Memo("test".into()),
            3600,
            false,
        )
        .await;
    assert!(matches!(
        other_amount,
        Err(LightningReceiveError::PaymentHashConflict)
    ));

    assert_eq!(store.pending_receives().await.unwrap().len(), 1);
}
