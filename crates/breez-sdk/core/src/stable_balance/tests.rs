use super::*;
use crate::persist::sqlite::SqliteStorage;
use crate::token_conversion::{
    ConversionAmount, ConversionOptions, ConversionPurpose, FetchConversionLimitsRequest,
    FetchConversionLimitsResponse, TokenConversionResponse, TokenConverter,
};
use spark_wallet::TransferId;

/// Never converts. Reports the legs in `completed_legs` as a swap that
/// already ran, when set, and fails every lookup when `lookup_fails`.
/// Routes no token when `unsupported`, and cannot tell when
/// `support_unknown`.
#[derive(Default)]
struct StubConverter {
    completed_legs: Option<(&'static str, &'static str)>,
    lookup_fails: bool,
    unsupported: bool,
    support_unknown: bool,
}

#[macros::async_trait]
impl TokenConverter for StubConverter {
    async fn convert(
        &self,
        _: Arc<EventEmitter>,
        _: &ConversionOptions,
        _: &ConversionPurpose,
        _: Option<&String>,
        _: ConversionAmount,
        _: Option<u128>,
        _: Option<TransferId>,
    ) -> Result<TokenConversionResponse, ConversionError> {
        unreachable!("the rejected path must not convert")
    }

    async fn find_completed_conversion(
        &self,
        _: &TransferId,
        _: &ConversionPurpose,
    ) -> Result<Option<TokenConversionResponse>, ConversionError> {
        if self.lookup_fails {
            return Err(ConversionError::ConversionFailed(
                "swaps could not be listed".to_string(),
            ));
        }
        Ok(self
            .completed_legs
            .map(|(sent, received)| TokenConversionResponse {
                sent_payment_id: sent.to_string(),
                received_payment_id: received.to_string(),
                delivery_invoice: None,
            }))
    }

    async fn validate(
        &self,
        _: Option<&ConversionOptions>,
        _: &ConversionPurpose,
        _: Option<&String>,
        _: ConversionAmount,
    ) -> Result<Option<crate::token_conversion::ConversionEstimate>, ConversionError> {
        Ok(None)
    }

    async fn fetch_limits(
        &self,
        _: &FetchConversionLimitsRequest,
    ) -> Result<FetchConversionLimitsResponse, ConversionError> {
        Ok(FetchConversionLimitsResponse {
            min_from_amount: None,
            min_to_amount: None,
        })
    }

    async fn refund_pending(
        &self,
        _: &EventEmitter,
    ) -> Result<crate::RefundPendingConversionsResponse, ConversionError> {
        Ok(crate::RefundPendingConversionsResponse::default())
    }

    async fn refund_local_pending(
        &self,
        _: &EventEmitter,
    ) -> Result<crate::RefundPendingConversionsResponse, ConversionError> {
        Ok(crate::RefundPendingConversionsResponse::default())
    }

    async fn supports_token(&self, _: &str) -> Result<bool, ConversionError> {
        if self.support_unknown {
            return Err(ConversionError::ConversionFailed(
                "routes could not be listed".to_string(),
            ));
        }
        Ok(!self.unsupported)
    }
}

/// Activating a token the converter cannot route is refused before
/// anything changes, so conversions do not start failing.
#[tokio::test]
async fn activating_a_token_the_converter_cannot_route_is_refused() {
    let storage = label_storage("unroutable");
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            unsupported: true,
            ..Default::default()
        },
    )
    .await;
    *core.active_token.write().await = None;
    core.queue.push_per_receive("payment-1".to_string()).await;

    let result = core
        .set_active_token(Some("USD".to_string()), &EventEmitter::new(false))
        .await;

    assert!(
        matches!(result, Err(SdkError::InvalidInput(_))),
        "{result:?}"
    );
    assert!(core.active_token.read().await.is_none());
    assert!(
        core.queue.next_task().await.is_some(),
        "a refused change must not drain the queue"
    );
}

/// A support check that cannot be made does not block activation.
#[tokio::test]
async fn activation_proceeds_when_support_cannot_be_checked() {
    let storage = label_storage("support-unknown");
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            support_unknown: true,
            ..Default::default()
        },
    )
    .await;
    *core.active_token.write().await = None;

    core.set_active_token(Some("USD".to_string()), &EventEmitter::new(false))
        .await
        .unwrap();

    assert_eq!(
        core.active_token
            .read()
            .await
            .as_ref()
            .map(|t| t.label.clone()),
        Some("USD".to_string())
    );
}

/// Deactivating never asks the converter, so it works for any token.
#[tokio::test]
async fn deactivating_is_never_blocked_by_token_support() {
    let storage = label_storage("deactivate-unroutable");
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            unsupported: true,
            ..Default::default()
        },
    )
    .await;

    core.set_active_token(None, &EventEmitter::new(false))
        .await
        .unwrap();

    assert!(core.active_token.read().await.is_none());
}

fn usd_config(default_active_label: Option<&str>) -> StableBalanceConfig {
    StableBalanceConfig {
        tokens: vec![StableBalanceToken {
            label: "USD".to_string(),
            token_identifier: "token-usd".to_string(),
        }],
        default_active_label: default_active_label.map(str::to_string),
        threshold_sats: None,
        max_slippage_bps: None,
    }
}

fn label_storage(name: &str) -> Arc<dyn Storage> {
    let mut path = std::env::temp_dir();
    path.push(format!("breez-test-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    Arc::new(SqliteStorage::new(&path).unwrap())
}

/// Turning stable balance off must survive a restart even when the config
/// names a default: the user's choice takes precedence.
#[tokio::test]
async fn turning_off_outlasts_the_configured_default() {
    let storage = label_storage("off-outlasts-default");
    ObjectCacheRepository::new(Arc::clone(&storage))
        .save_stable_balance_deactivated()
        .await
        .unwrap();

    let token = StableBalanceCore::resolve_initial_token(&usd_config(Some("USD")), &storage).await;
    assert!(token.is_none());
}

#[tokio::test]
async fn with_no_choice_made_the_configured_default_applies() {
    let storage = label_storage("default-applies");
    let token = StableBalanceCore::resolve_initial_token(&usd_config(Some("USD")), &storage).await;
    assert_eq!(token.map(|t| t.label), Some("USD".to_string()));
}

/// While conversions are delayed, a received payment is left to the batch
/// conversion instead of being queued and marked pending for the whole
/// delay.
#[tokio::test]
async fn a_payment_received_during_a_delay_is_not_taken_per_receive() {
    let usd = StableBalanceToken {
        label: "USD".to_string(),
        token_identifier: "token-usd".to_string(),
    };
    let storage = label_storage("per-receive-during-delay");
    let core = StableBalanceCore {
        config: usd_config(Some("USD")),
        active_token: RwLock::new(Some(usd)),
        token_converter: Arc::new(StubConverter::default()),
        storage: Arc::clone(&storage),
        effective_values: ExpiringCell::new(),
        queue: ConversionQueue::new(storage),
        synced_notify: Notify::new(),
        status_lock: Mutex::new(()),
        last_batch_at: AtomicU64::new(0),
        had_claim_backlog: AtomicBool::new(false),
    };
    let payment = Payment {
        id: "received".to_string(),
        payment_type: PaymentType::Receive,
        status: crate::PaymentStatus::Completed,
        amount: 5_000,
        fees: 0,
        timestamp: 1,
        method: PaymentMethod::Spark,
        details: None,
        conversion_details: None,
    };

    assert!(core.should_trigger_per_receive(&payment).await);

    core.queue.record_failure().await;
    assert!(!core.should_trigger_per_receive(&payment).await);
}

/// A label that is not configured is rejected without draining the queue
/// or marking its payments failed.
#[tokio::test]
async fn an_unknown_label_leaves_the_queue_alone() {
    let mut path = std::env::temp_dir();
    path.push(format!("breez-test-label-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    let storage: Arc<dyn Storage> = Arc::new(SqliteStorage::new(&path).unwrap());

    let core = StableBalanceCore {
        config: StableBalanceConfig {
            tokens: vec![StableBalanceToken {
                label: "USD".to_string(),
                token_identifier: "token-usd".to_string(),
            }],
            default_active_label: None,
            threshold_sats: None,
            max_slippage_bps: None,
        },
        active_token: RwLock::new(None),
        token_converter: Arc::new(StubConverter::default()),
        storage: Arc::clone(&storage),
        effective_values: ExpiringCell::new(),
        queue: ConversionQueue::new(storage),
        synced_notify: Notify::new(),
        status_lock: Mutex::new(()),
        last_batch_at: AtomicU64::new(0),
        had_claim_backlog: AtomicBool::new(false),
    };

    core.queue.push_per_receive("payment-1".to_string()).await;
    assert!(
        core.set_active_token(Some("nope".to_string()), &EventEmitter::new(false))
            .await
            .is_err()
    );

    assert!(
        core.queue.next_task().await.is_some(),
        "a rejected change must not drain the queue"
    );
}

/// A core with USD active, and the queue the storage holds.
async fn active_core(storage: Arc<dyn Storage>) -> Arc<StableBalanceCore> {
    core_with(storage, StubConverter::default()).await
}

async fn core_with(storage: Arc<dyn Storage>, converter: StubConverter) -> Arc<StableBalanceCore> {
    Arc::new(StableBalanceCore {
        config: usd_config(Some("USD")),
        active_token: RwLock::new(Some(StableBalanceToken {
            label: "USD".to_string(),
            token_identifier: "token-usd".to_string(),
        })),
        token_converter: Arc::new(converter),
        storage: Arc::clone(&storage),
        effective_values: ExpiringCell::new(),
        queue: ConversionQueue::load(storage).await,
        synced_notify: Notify::new(),
        status_lock: Mutex::new(()),
        last_batch_at: AtomicU64::new(0),
        had_claim_backlog: AtomicBool::new(false),
    })
}

fn payment(id: &str, payment_type: PaymentType) -> Payment {
    Payment {
        id: id.to_string(),
        payment_type,
        status: crate::PaymentStatus::Completed,
        amount: 5_000,
        fees: 0,
        timestamp: 1,
        method: PaymentMethod::Spark,
        details: None,
        conversion_details: None,
    }
}

async fn store(storages: &[&Arc<dyn Storage>], ids: &[&str]) {
    for storage in storages {
        for id in ids {
            storage
                .apply_payment_update(payment(id, PaymentType::Receive))
                .await
                .unwrap();
        }
    }
}

/// The sent leg of a deferred task hands it back to the worker, which is the
/// only side able to announce the status it settles on.
#[tokio::test]
async fn the_middleware_wakes_a_deferred_task_without_settling_it() {
    let storage = label_storage("middleware-wake");
    let core = active_core(Arc::clone(&storage)).await;
    let middleware = StableBalanceMiddleware::new(Arc::clone(&core));
    store(&[&storage], &["received"]).await;
    core.finalize_conversion_status("received", ConversionStatus::Pending)
        .await
        .unwrap();
    core.queue.push_per_receive("received".to_string()).await;
    let sent_leg = per_receive_transfer_id("received").to_string();

    for event in [
        SdkEvent::PaymentSucceeded {
            payment: payment(&sent_leg, PaymentType::Send),
        },
        SdkEvent::PaymentMetadataUpdated {
            payment: payment(&sent_leg, PaymentType::Send),
        },
    ] {
        core.queue.defer_task("received").await;
        assert!(middleware.process(event).await.is_some());
        assert_eq!(
            core.queue.next_task().await,
            Some(queue::ConversionTask::PerReceive("received".to_string()))
        );
        assert_eq!(
            stored_conversion_status(&storage, "received").await,
            Some(ConversionStatus::Pending)
        );
    }
}

/// An arrival is marked `Pending` and queued. One whose status is already
/// settled, for example by another device over sync, keeps that status and
/// is not queued again.
#[tokio::test]
async fn an_arrival_is_marked_pending_and_a_settled_one_is_left_alone() {
    let storage = label_storage("pending-arrival");
    let core = active_core(Arc::clone(&storage)).await;
    let middleware = StableBalanceMiddleware::new(Arc::clone(&core));
    store(&[&storage], &["fresh", "settled"]).await;
    core.finalize_conversion_status("settled", ConversionStatus::Completed)
        .await
        .unwrap();

    let Some(SdkEvent::PaymentSucceeded { payment: fresh }) = middleware
        .process(SdkEvent::PaymentSucceeded {
            payment: payment("fresh", PaymentType::Receive),
        })
        .await
    else {
        panic!("the event must pass through");
    };
    assert_eq!(
        fresh.conversion_details.map(|d| d.status),
        Some(ConversionStatus::Pending)
    );
    assert_eq!(
        stored_conversion_status(&storage, "fresh").await,
        Some(ConversionStatus::Pending)
    );

    let Some(SdkEvent::PaymentSucceeded { payment: settled }) = middleware
        .process(SdkEvent::PaymentSucceeded {
            payment: payment("settled", PaymentType::Receive),
        })
        .await
    else {
        panic!("the event must pass through");
    };
    assert!(settled.conversion_details.is_none());
    assert_eq!(
        stored_conversion_status(&storage, "settled").await,
        Some(ConversionStatus::Completed)
    );

    let fresh = queue::ConversionTask::PerReceive("fresh".to_string());
    assert_eq!(core.queue.next_task().await, Some(fresh.clone()));
    core.queue.complete_task(&fresh).await;
    assert!(
        !core.queue.has_runnable_per_receive().await,
        "the settled payment is not queued"
    );
}

/// `Completed` records that the swap ran, so it replaces a status written
/// without that knowledge and is never replaced. Other statuses replace
/// only `Pending`.
#[tokio::test]
async fn completed_outranks_every_other_status() {
    let storage = label_storage("finalize-guard");
    store(&[&storage], &["received"]).await;
    let core = active_core(Arc::clone(&storage)).await;
    let finalize = |status| core.finalize_conversion_status("received", status);

    assert!(finalize(ConversionStatus::Pending).await.unwrap());
    assert!(!finalize(ConversionStatus::Pending).await.unwrap());
    assert!(finalize(ConversionStatus::Failed).await.unwrap());
    assert!(!finalize(ConversionStatus::Pending).await.unwrap());
    assert!(finalize(ConversionStatus::Completed).await.unwrap());
    assert!(!finalize(ConversionStatus::Failed).await.unwrap());
    assert!(!finalize(ConversionStatus::Completed).await.unwrap());
    assert_eq!(
        stored_conversion_status(&storage, "received").await,
        Some(ConversionStatus::Completed)
    );
}

/// Writes how the swap ended onto the parent's sent leg, as the converter
/// or the refunder does.
async fn record_sent_leg(storage: &Arc<dyn Storage>, parent: &str, status: ConversionStatus) {
    storage
        .insert_payment_metadata(
            per_receive_transfer_id(parent).to_string(),
            PaymentMetadata {
                conversion_info: Some(crate::ConversionInfo::Amm {
                    pool_id: "pool".to_string(),
                    conversion_id: "conversion".to_string(),
                    status,
                    fee: None,
                    purpose: None,
                    amount_adjustment: None,
                    degradation: None,
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

/// Stores each parent with a pending conversion, its sent leg when a status
/// is given, and a deferred task for it queued `age_secs` ago.
async fn seed_timed_out(
    storage: &Arc<dyn Storage>,
    tasks: &[(&str, Option<ConversionStatus>)],
    age_secs: u64,
) {
    let expired_at = crate::utils::time::now_secs().saturating_sub(age_secs);
    let mut per_receive = Vec::new();
    for (parent, sent_leg_status) in tasks {
        store(&[storage], &[parent]).await;
        storage
            .insert_payment_metadata(
                parent.to_string(),
                PaymentMetadata {
                    conversion_status: Some(ConversionStatus::Pending),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        if let Some(status) = sent_leg_status {
            let sent_leg_id = per_receive_transfer_id(parent).to_string();
            storage
                .apply_payment_update(Payment {
                    details: Some(crate::PaymentDetails::Spark {
                        invoice_details: None,
                        htlc_details: None,
                        conversion_info: None,
                    }),
                    ..payment(&sent_leg_id, PaymentType::Send)
                })
                .await
                .unwrap();
            record_sent_leg(storage, parent, status.clone()).await;
        }
        per_receive.push(serde_json::json!({
            "payment_id": parent,
            "state": "Deferred",
            "created_at": expired_at,
        }));
    }
    let queue: PendingQueue = serde_json::from_value(serde_json::json!({
        "per_receive": per_receive,
        "deactivations": [],
    }))
    .unwrap();
    ObjectCacheRepository::new(Arc::clone(storage))
        .save_pending_conversions(&queue)
        .await
        .unwrap();
}

/// The per-receive tasks queued, taken off the queue.
async fn take_per_receive_tasks(core: &StableBalanceCore) -> Vec<String> {
    let mut ids = Vec::new();
    while let Some(task) = core.queue.next_task().await {
        let queue::ConversionTask::PerReceive(id) = &task else {
            break;
        };
        ids.push(id.clone());
        core.queue.complete_task(&task).await;
    }
    ids.sort();
    ids
}

/// A receive still marked as converting with no task, such as one synced
/// to a restored device, is queued by the first sync after a start, once.
#[tokio::test]
async fn the_first_sync_queues_receives_left_converting() {
    let storage = label_storage("left-converting");
    store(&[&storage], &["left", "queued", "settled"]).await;
    storage
        .apply_payment_update(payment("sent", PaymentType::Send))
        .await
        .unwrap();
    for (id, status) in [
        ("left", ConversionStatus::Pending),
        ("queued", ConversionStatus::Pending),
        ("settled", ConversionStatus::Completed),
        ("sent", ConversionStatus::Pending),
    ] {
        storage
            .insert_payment_metadata(
                id.to_string(),
                PaymentMetadata {
                    conversion_status: Some(status),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let core = core_with(Arc::clone(&storage), StubConverter::default()).await;
    core.queue.push_per_receive("queued".to_string()).await;
    let middleware = StableBalanceMiddleware::new(Arc::clone(&core));

    middleware.process(SdkEvent::Synced).await;
    assert_eq!(take_per_receive_tasks(&core).await, vec!["left", "queued"]);

    middleware.process(SdkEvent::Synced).await;
    assert!(
        take_per_receive_tasks(&core).await.is_empty(),
        "only the first sync queues them"
    );
}

/// A storage that ignores the status filter lists every receive. Only the
/// ones still marked as converting are queued.
#[test]
fn only_receives_still_converting_are_queued() {
    let listed = |status: Option<ConversionStatus>, method: PaymentMethod| Payment {
        method,
        conversion_details: status.map(|status| ConversionDetails {
            status,
            conversions: vec![],
        }),
        ..payment("received", PaymentType::Receive)
    };
    assert!(left_converting(&listed(
        Some(ConversionStatus::Pending),
        PaymentMethod::Spark
    )));
    for (status, method) in [
        (None, PaymentMethod::Spark),
        (Some(ConversionStatus::Completed), PaymentMethod::Lightning),
        (Some(ConversionStatus::Failed), PaymentMethod::Spark),
        (Some(ConversionStatus::Pending), PaymentMethod::Token),
    ] {
        assert!(
            !left_converting(&listed(status.clone(), method)),
            "{status:?} {method:?}"
        );
    }
}

/// The sweep only hands a task past the timeout back. The worker settles
/// it from its sent leg's record, and asks the pool when that record is
/// silent or no sent leg is stored.
#[tokio::test]
async fn a_timed_out_task_settles_from_what_is_known_of_its_swap() {
    let storage = label_storage("timed-out-settle");
    seed_timed_out(
        &storage,
        &[
            ("converted", Some(ConversionStatus::Completed)),
            ("refunding", Some(ConversionStatus::RefundNeeded)),
            ("unrecorded", None),
        ],
        1_000,
    )
    .await;
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            completed_legs: Some(("sent-leg", "received-leg")),
            ..Default::default()
        },
    )
    .await;
    let middleware = StableBalanceMiddleware::new(Arc::clone(&core));

    middleware.process(SdkEvent::Synced).await;
    for parent in ["converted", "refunding", "unrecorded"] {
        assert!(core.queue.is_timed_out(parent).await, "{parent}");
        assert_eq!(
            stored_conversion_status(&storage, parent).await,
            Some(ConversionStatus::Pending),
            "the sweep itself settles nothing"
        );
        assert!(
            core.settle_timed_out(&EventEmitter::new(false), parent)
                .await
        );
        assert_eq!(
            stored_conversion_status(&storage, parent).await,
            Some(ConversionStatus::Completed),
            "{parent}"
        );
    }
}

/// A swap recorded as run on its sent leg alone, as the refunder records
/// one, has its legs linked to the received payment when it settles.
#[tokio::test]
async fn a_swap_recorded_on_its_sent_leg_settles_with_its_legs() {
    let storage = label_storage("timed-out-link");
    seed_timed_out(
        &storage,
        &[("converted", Some(ConversionStatus::Completed))],
        1_000,
    )
    .await;
    store(&[&storage], &["received-leg"]).await;
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            completed_legs: Some(("sent-leg", "received-leg")),
            ..Default::default()
        },
    )
    .await;

    assert!(
        core.settle_timed_out(&EventEmitter::new(false), "converted")
            .await
    );
    let children = storage
        .get_payments_by_parent_ids(vec!["converted".to_string()])
        .await
        .unwrap();
    let linked: Vec<&str> = children["converted"]
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(linked, vec!["received-leg"]);
    assert_eq!(
        stored_conversion_status(&storage, "converted").await,
        Some(ConversionStatus::Completed)
    );
}

/// With no sent leg stored and no swap reported, the attempt never reached
/// the pool, so a task past the timeout settles Failed.
#[tokio::test]
async fn a_timed_out_task_that_never_sent_its_leg_settles_failed() {
    let storage = label_storage("timed-out-unsent");
    seed_timed_out(&storage, &[("unsent", None)], 1_000).await;
    let core = active_core(Arc::clone(&storage)).await;

    assert!(
        core.settle_timed_out(&EventEmitter::new(false), "unsent")
            .await
    );
    assert_eq!(
        stored_conversion_status(&storage, "unsent").await,
        Some(ConversionStatus::Failed)
    );
}

/// A sent leg the pool does not report is left to the refunder. The task
/// waits, and settles Failed once the refund is recorded and announced.
#[tokio::test]
async fn a_timed_out_task_waits_for_its_refund() {
    let storage = label_storage("timed-out-refund");
    seed_timed_out(
        &storage,
        &[("refunding", Some(ConversionStatus::RefundNeeded))],
        1_000,
    )
    .await;
    let core = active_core(Arc::clone(&storage)).await;
    let middleware = StableBalanceMiddleware::new(Arc::clone(&core));

    middleware.process(SdkEvent::Synced).await;
    assert!(
        !core
            .settle_timed_out(&EventEmitter::new(false), "refunding")
            .await
    );
    core.queue.defer_task("refunding").await;
    assert_eq!(
        stored_conversion_status(&storage, "refunding").await,
        Some(ConversionStatus::Pending)
    );

    record_sent_leg(&storage, "refunding", ConversionStatus::Refunded).await;
    let sent_leg_id = per_receive_transfer_id("refunding").to_string();
    let sent_leg = storage.get_payment_by_id(sent_leg_id).await.unwrap();
    middleware
        .process(SdkEvent::PaymentMetadataUpdated { payment: sent_leg })
        .await;
    assert_eq!(
        core.queue.next_task().await,
        Some(queue::ConversionTask::PerReceive("refunding".to_string())),
        "the refund wakes the task"
    );
    assert!(
        core.settle_timed_out(&EventEmitter::new(false), "refunding")
            .await
    );
    assert_eq!(
        stored_conversion_status(&storage, "refunding").await,
        Some(ConversionStatus::Failed)
    );
}

/// When the pool cannot be asked, a task past the timeout is left pending
/// to be tried again, rather than settled on a guess.
#[tokio::test]
async fn a_timed_out_task_waits_when_the_pool_cannot_be_asked() {
    let storage = label_storage("timed-out-lookup-fails");
    seed_timed_out(
        &storage,
        &[
            ("refunding", Some(ConversionStatus::RefundNeeded)),
            ("unsent", None),
        ],
        1_000,
    )
    .await;
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            lookup_fails: true,
            ..Default::default()
        },
    )
    .await;

    for parent in ["refunding", "unsent"] {
        assert!(
            !core
                .settle_timed_out(&EventEmitter::new(false), parent)
                .await
        );
        assert_eq!(
            stored_conversion_status(&storage, parent).await,
            Some(ConversionStatus::Pending),
            "{parent}"
        );
    }
}

/// However long the pool cannot be asked, the task keeps waiting rather
/// than settling on a guess.
#[tokio::test]
async fn a_timed_out_task_never_gives_up_on_an_unreachable_pool() {
    let storage = label_storage("timed-out-unreachable");
    seed_timed_out(
        &storage,
        &[("refunding", Some(ConversionStatus::RefundNeeded))],
        30 * 24 * 3_600,
    )
    .await;
    let core = core_with(
        Arc::clone(&storage),
        StubConverter {
            lookup_fails: true,
            ..Default::default()
        },
    )
    .await;

    for _ in 0..3 {
        assert!(
            !core
                .settle_timed_out(&EventEmitter::new(false), "refunding")
                .await
        );
        core.queue.defer_task("refunding").await;
    }
    assert_eq!(
        stored_conversion_status(&storage, "refunding").await,
        Some(ConversionStatus::Pending)
    );
}
