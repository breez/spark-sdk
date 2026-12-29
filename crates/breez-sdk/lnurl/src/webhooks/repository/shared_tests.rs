use super::{NewWebhookDelivery, WebhookRepository};
use crate::time::now_millis;

pub async fn webhook_delivery_success_marks_succeeded<DB>(db: &DB)
where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let now = now_millis();
    let delivery = NewWebhookDelivery {
        identifier: "success_test".to_string(),
        domain: "success.example.com".to_string(),
        payload: r#"{"test":true}"#.to_string(),
    };
    db.insert_webhook_deliveries(&[delivery]).await.unwrap();

    let claimed = db.take_pending_webhook_deliveries().await.unwrap();
    assert_eq!(claimed.len(), 1);

    db.update_webhook_delivery_success(claimed[0].id, now, "https://success.example.com/hook")
        .await
        .unwrap();

    // Succeeded delivery should no longer be claimable
    let claimed_again = db.take_pending_webhook_deliveries().await.unwrap();
    assert!(
        claimed_again.is_empty(),
        "succeeded delivery should not be claimable"
    );
}

pub async fn webhook_delivery_failure_schedules_retry<DB>(db: &DB)
where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let now = now_millis();
    let delivery = NewWebhookDelivery {
        identifier: "failure_test".to_string(),
        domain: "failure.example.com".to_string(),
        payload: r#"{"test":true}"#.to_string(),
    };
    db.insert_webhook_deliveries(&[delivery]).await.unwrap();

    let claimed = db.take_pending_webhook_deliveries().await.unwrap();
    assert_eq!(claimed.len(), 1);

    let future = now.saturating_add(999_999_999);
    db.update_webhook_delivery_failure(
        claimed[0].id,
        1,
        future,
        Some(500),
        Some("error"),
        "https://failure.example.com/hook",
    )
    .await
    .unwrap();

    // Should not be claimable yet (next_retry_at is far in the future)
    let claimed_again = db.take_pending_webhook_deliveries().await.unwrap();
    assert!(
        claimed_again.is_empty(),
        "failed delivery with future retry should not be claimable"
    );
}

pub async fn delete_webhook_deliveries_older_than_removes_old<DB>(db: &DB)
where
    DB: WebhookRepository + Clone + Send + Sync + 'static,
{
    let delivery = NewWebhookDelivery {
        identifier: "cleanup_delivery".to_string(),
        domain: "cleanup.example.com".to_string(),
        payload: r#"{"test":true}"#.to_string(),
    };
    db.insert_webhook_deliveries(&[delivery]).await.unwrap();

    // Cutoff in the past: should not delete anything
    let deleted = db.delete_webhook_deliveries_older_than(0).await.unwrap();
    assert_eq!(deleted, 0);

    // Cutoff far in the future: should delete the delivery
    let far_future = now_millis().saturating_add(999_999_999);
    let deleted = db
        .delete_webhook_deliveries_older_than(far_future)
        .await
        .unwrap();
    assert_eq!(deleted, 1);

    // Nothing left
    let remaining = db.take_pending_webhook_deliveries().await.unwrap();
    assert!(remaining.is_empty());
}
