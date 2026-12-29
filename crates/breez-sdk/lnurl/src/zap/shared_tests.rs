use crate::repository::{LnurlRepository, PendingZapReceipt};
use crate::time::now_millis;

pub async fn take_pending_zap_receipts_claims_items<DB>(db: &DB)
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let now = now_millis();

    let item = PendingZapReceipt {
        payment_hash: "claim_test_hash".to_string(),
        created_at: now,
        retry_count: 0,
        next_retry_at: now,
    };
    db.insert_pending_zap_receipt(&item).await.unwrap();

    // First call claims the item
    let claimed = db.take_pending_zap_receipts(100).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].payment_hash, "claim_test_hash");

    // Second call cannot claim the same item (it was just claimed)
    let claimed_again = db.take_pending_zap_receipts(100).await.unwrap();
    assert!(
        claimed_again.is_empty(),
        "recently claimed items should not be claimable again"
    );
}

pub async fn take_pending_zap_receipts_respects_next_retry_at<DB>(db: &DB)
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let future_item = PendingZapReceipt {
        payment_hash: "future_hash".to_string(),
        created_at: now_millis(),
        retry_count: 1,
        next_retry_at: now_millis().saturating_add(999_999_999),
    };
    db.insert_pending_zap_receipt(&future_item).await.unwrap();

    let claimed = db.take_pending_zap_receipts(100).await.unwrap();
    assert!(
        claimed.is_empty(),
        "items with future next_retry_at should not be claimed"
    );
}

pub async fn take_pending_zap_receipts_respects_limit<DB>(db: &DB)
where
    DB: LnurlRepository + Clone + Send + Sync + 'static,
{
    let now = now_millis();

    for i in 0..5 {
        let item = PendingZapReceipt {
            payment_hash: format!("limit_test_{i}"),
            created_at: now,
            retry_count: 0,
            next_retry_at: now,
        };
        db.insert_pending_zap_receipt(&item).await.unwrap();
    }

    // Request at most 2
    let claimed = db.take_pending_zap_receipts(2).await.unwrap();
    assert_eq!(claimed.len(), 2, "should only return up to the limit");

    // Remaining 3 are still unclaimed
    let claimed2 = db.take_pending_zap_receipts(10).await.unwrap();
    assert_eq!(
        claimed2.len(),
        3,
        "should claim the remaining unclaimed items"
    );
}
