use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use macros::async_test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

struct TestListener {
    received: Arc<AtomicBool>,
}

#[macros::async_trait]
impl EventListener for TestListener {
    async fn on_event(&self, _event: SdkEvent) {
        self.received.store(true, Ordering::Relaxed);
    }
}

#[async_test_all]
async fn test_event_emission() {
    let emitter = EventEmitter::new(false);
    let received = Arc::new(AtomicBool::new(false));

    // Create the listener with a shared reference to the atomic boolean
    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    let _ = emitter.add_external_listener(listener).await;

    let event = SdkEvent::Synced {};

    emitter.emit(&event).await;

    // Check if event was received using the shared reference
    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_remove_listener() {
    let emitter = EventEmitter::new(false);

    // Create shared atomic booleans to track event reception
    let received1 = Arc::new(AtomicBool::new(false));
    let received2 = Arc::new(AtomicBool::new(false));

    // Create listeners with their own shared references
    let listener1 = Box::new(TestListener {
        received: received1.clone(),
    });

    let listener2 = Box::new(TestListener {
        received: received2.clone(),
    });

    let id1 = emitter.add_external_listener(listener1).await;
    let id2 = emitter.add_external_listener(listener2).await;

    // Remove the first listener
    assert!(emitter.remove_external_listener(&id1).await);

    // Emit an event
    let event = SdkEvent::Synced {};
    emitter.emit(&event).await;

    // The first listener should not receive the event
    assert!(!received1.load(Ordering::Relaxed));

    // The second listener should receive the event
    assert!(received2.load(Ordering::Relaxed));

    // Remove the second listener
    assert!(emitter.remove_external_listener(&id2).await);

    // Try to remove a non-existent listener
    assert!(!emitter.remove_external_listener("non-existent-id").await);
}

#[async_test_all]
async fn test_clear_external_listeners() {
    let emitter = EventEmitter::new(false);

    let received1 = Arc::new(AtomicBool::new(false));
    let received2 = Arc::new(AtomicBool::new(false));

    let id1 = emitter
        .add_external_listener(Box::new(TestListener {
            received: received1.clone(),
        }))
        .await;
    let id2 = emitter
        .add_external_listener(Box::new(TestListener {
            received: received2.clone(),
        }))
        .await;

    emitter.clear_external_listeners().await;

    emitter.emit(&SdkEvent::Synced).await;

    assert!(!received1.load(Ordering::Relaxed));
    assert!(!received2.load(Ordering::Relaxed));

    // Already cleared, so individual removal finds nothing
    assert!(!emitter.remove_external_listener(&id1).await);
    assert!(!emitter.remove_external_listener(&id2).await);
}

#[async_test_all]
async fn test_synced_event_only_emitted_with_wallet_sync() {
    let emitter = EventEmitter::new(false);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Emit synced event without wallet sync - should NOT emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: true,
            deposits: true,
            lnurl_metadata: true,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    // Emit synced event with wallet sync - should emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: Some(1),
        })
        .await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_has_real_time_sync_synced_event_only_emitted_with_wallet_and_storage_sync() {
    let emitter = EventEmitter::new(true);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Emit synced event with storage
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: Some(0),
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    // Emit synced event with wallet sync - should emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_has_real_time_sync_synced_event_only_emitted_with_wallet_and_storage_sync_reverse() {
    let emitter = EventEmitter::new(true);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Emit synced event with wallet sync
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    // Emit synced event with storage - should emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: Some(0),
        })
        .await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_rtsync_failed_emits_synced_on_wallet_alone() {
    let emitter = EventEmitter::new(true);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Wallet synced but rtsync hasn't failed yet: should NOT emit
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    // rtsync fails: should immediately release the buffered event
    emitter.notify_rtsync_failed().await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_rtsync_failed_before_wallet_sync_emits_on_wallet() {
    let emitter = EventEmitter::new(true);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // rtsync fails before wallet syncs: nothing to release yet
    emitter.notify_rtsync_failed().await;

    assert!(!received.load(Ordering::Relaxed));

    // Wallet syncs: should emit immediately (rtsync already marked failed)
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_synced_event_buffers_until_wallet_sync() {
    let emitter = EventEmitter::new(false);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Emit multiple partial syncs without wallet sync
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: true,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: true,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: true,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));

    // Finally emit wallet sync - should emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_synced_event_all_true() {
    let emitter = EventEmitter::new(false);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Emit synced event with wallet and other components - should emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: true,
            deposits: true,
            lnurl_metadata: true,
            storage_incoming: Some(1),
        })
        .await;

    assert!(received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_synced_event_empty_does_not_emit() {
    let emitter = EventEmitter::new(false);
    let received = Arc::new(AtomicBool::new(false));

    let listener = Box::new(TestListener {
        received: received.clone(),
    });

    emitter.add_external_listener(listener).await;

    // Emit empty synced event - should NOT emit Synced
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert!(!received.load(Ordering::Relaxed));
}

#[async_test_all]
async fn test_subsequent_syncs_after_wallet_emit_immediately() {
    use std::sync::atomic::AtomicUsize;

    struct CountingListener {
        count: Arc<AtomicUsize>,
    }

    #[macros::async_trait]
    impl EventListener for CountingListener {
        async fn on_event(&self, event: SdkEvent) {
            if matches!(event, SdkEvent::Synced) {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let emitter = EventEmitter::new(true);
    let count = Arc::new(AtomicUsize::new(0));

    let listener = Box::new(CountingListener {
        count: count.clone(),
    });

    emitter.add_external_listener(listener).await;

    // First sync with wallet - should emit
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: Some(0),
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 1);

    // Subsequent partial sync without wallet - should emit (buffer cleared after first wallet sync)
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: true,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 2);

    // Another partial sync - should emit
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: true,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 3);

    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: true,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 4);

    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: Some(1),
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 5);

    // storage_incoming with Some(0) - should NOT emit after first sync
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: Some(0),
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 5);

    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 6);
}

// ── Helpers for middleware / internal listener tests ──

/// Listener that records all received events
struct RecordingListener {
    events: Arc<Mutex<Vec<String>>>,
}

impl RecordingListener {
    fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                events: events.clone(),
            },
            events,
        )
    }
}

#[macros::async_trait]
impl EventListener for RecordingListener {
    async fn on_event(&self, event: SdkEvent) {
        self.events.lock().await.push(format!("{event}"));
    }
}

/// Middleware that suppresses all Synced events
struct SuppressSyncedMiddleware;

#[macros::async_trait]
impl EventMiddleware for SuppressSyncedMiddleware {
    async fn process(&self, event: SdkEvent) -> Option<SdkEvent> {
        match event {
            SdkEvent::Synced => None,
            other => Some(other),
        }
    }
}

/// Middleware that replaces `PaymentSucceeded` with `PaymentPending`
struct DowngradePaymentMiddleware;

#[macros::async_trait]
impl EventMiddleware for DowngradePaymentMiddleware {
    async fn process(&self, event: SdkEvent) -> Option<SdkEvent> {
        match event {
            SdkEvent::PaymentSucceeded { payment } => Some(SdkEvent::PaymentPending { payment }),
            other => Some(other),
        }
    }
}

/// Middleware that suppresses all events
struct SuppressAllMiddleware;

#[macros::async_trait]
impl EventMiddleware for SuppressAllMiddleware {
    async fn process(&self, _event: SdkEvent) -> Option<SdkEvent> {
        None
    }
}

fn test_payment() -> Payment {
    Payment {
        id: "test-id".to_string(),
        payment_type: crate::PaymentType::Receive,
        status: crate::PaymentStatus::Completed,
        amount: 1000,
        fees: 10,
        timestamp: 123_456,
        method: crate::PaymentMethod::Spark,
        details: None,
        conversion_details: None,
    }
}

// ── Internal listener tests ──

#[async_test_all]
async fn test_internal_listener_receives_events() {
    let emitter = EventEmitter::new(false);
    let (listener, events) = RecordingListener::new();

    emitter.add_internal_listener(Box::new(listener)).await;

    emitter.emit(&SdkEvent::Synced).await;

    let log = events.lock().await;
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("Synced"));
}

#[async_test_all]
async fn test_remove_internal_listener() {
    let emitter = EventEmitter::new(false);
    let (listener, events) = RecordingListener::new();

    let id = emitter.add_internal_listener(Box::new(listener)).await;

    assert!(emitter.remove_internal_listener(&id).await);
    assert!(!emitter.remove_internal_listener(&id).await);

    emitter.emit(&SdkEvent::Synced).await;

    assert!(events.lock().await.is_empty());
}

// ── Middleware tests ──

#[async_test_all]
async fn test_middleware_suppresses_event_for_external() {
    let emitter = EventEmitter::new(false);
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_external_listener(Box::new(ext)).await;
    emitter
        .add_middleware(Box::new(SuppressSyncedMiddleware))
        .await;

    emitter.emit(&SdkEvent::Synced).await;

    // External should NOT see the suppressed event
    assert!(ext_events.lock().await.is_empty());
}

#[async_test_all]
async fn test_middleware_transforms_event() {
    let emitter = EventEmitter::new(false);
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_external_listener(Box::new(ext)).await;
    emitter
        .add_middleware(Box::new(DowngradePaymentMiddleware))
        .await;

    let event = SdkEvent::PaymentSucceeded {
        payment: test_payment(),
    };
    emitter.emit(&event).await;

    let log = ext_events.lock().await;
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("PaymentPending"));
}

#[async_test_all]
async fn test_middleware_passthrough_unmatched_events() {
    let emitter = EventEmitter::new(false);
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_external_listener(Box::new(ext)).await;
    emitter
        .add_middleware(Box::new(SuppressSyncedMiddleware))
        .await;

    // Synced is suppressed, PaymentSucceeded passes through
    emitter.emit(&SdkEvent::Synced).await;
    let event = SdkEvent::PaymentSucceeded {
        payment: test_payment(),
    };
    emitter.emit(&event).await;

    let log = ext_events.lock().await;
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("PaymentSucceeded"));
}

#[async_test_all]
async fn test_middleware_chain_ordering() {
    let emitter = EventEmitter::new(false);
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_external_listener(Box::new(ext)).await;

    // First middleware transforms PaymentSucceeded → PaymentPending
    emitter
        .add_middleware(Box::new(DowngradePaymentMiddleware))
        .await;
    // Second middleware suppresses Synced (doesn't affect PaymentPending)
    emitter
        .add_middleware(Box::new(SuppressSyncedMiddleware))
        .await;

    let event = SdkEvent::PaymentSucceeded {
        payment: test_payment(),
    };
    emitter.emit(&event).await;

    let log = ext_events.lock().await;
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("PaymentPending"));
}

#[async_test_all]
async fn test_suppress_all_middleware_stops_chain() {
    let emitter = EventEmitter::new(false);
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_external_listener(Box::new(ext)).await;

    // SuppressAll first: nothing should reach the next middleware or external
    emitter
        .add_middleware(Box::new(SuppressAllMiddleware))
        .await;
    emitter
        .add_middleware(Box::new(DowngradePaymentMiddleware))
        .await;

    emitter.emit(&SdkEvent::Synced).await;
    let event = SdkEvent::PaymentSucceeded {
        payment: test_payment(),
    };
    emitter.emit(&event).await;

    assert!(ext_events.lock().await.is_empty());
}

// ── Three-phase flow tests ──

#[async_test_all]
async fn test_three_phase_emit_flow() {
    let emitter = EventEmitter::new(false);
    let (int, int_events) = RecordingListener::new();
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_internal_listener(Box::new(int)).await;
    emitter.add_external_listener(Box::new(ext)).await;
    emitter
        .add_middleware(Box::new(SuppressSyncedMiddleware))
        .await;

    // Synced: internal sees it, middleware suppresses it, external doesn't
    emitter.emit(&SdkEvent::Synced).await;

    assert_eq!(int_events.lock().await.len(), 1);
    assert!(ext_events.lock().await.is_empty());

    // PaymentSucceeded: both see it (middleware passes it through)
    let event = SdkEvent::PaymentSucceeded {
        payment: test_payment(),
    };
    emitter.emit(&event).await;

    assert_eq!(int_events.lock().await.len(), 2);
    assert_eq!(ext_events.lock().await.len(), 1);
}

#[async_test_all]
async fn test_internal_sees_raw_event_external_sees_transformed() {
    let emitter = EventEmitter::new(false);
    let (int, int_events) = RecordingListener::new();
    let (ext, ext_events) = RecordingListener::new();

    emitter.add_internal_listener(Box::new(int)).await;
    emitter.add_external_listener(Box::new(ext)).await;
    emitter
        .add_middleware(Box::new(DowngradePaymentMiddleware))
        .await;

    let event = SdkEvent::PaymentSucceeded {
        payment: test_payment(),
    };
    emitter.emit(&event).await;

    let int_log = int_events.lock().await;
    let ext_log = ext_events.lock().await;

    // Internal sees the original PaymentSucceeded
    assert_eq!(int_log.len(), 1);
    assert!(int_log[0].contains("PaymentSucceeded"));

    // External sees the transformed PaymentPending
    assert_eq!(ext_log.len(), 1);
    assert!(ext_log[0].contains("PaymentPending"));
}

#[async_test_all]
async fn test_no_listeners_no_middleware_does_not_panic() {
    let emitter = EventEmitter::new(false);
    emitter.emit(&SdkEvent::Synced).await;
    // Should not panic
}

#[async_test_all]
async fn test_empty_event_does_not_emit_after_wallet_sync() {
    use std::sync::atomic::AtomicUsize;

    struct CountingListener {
        count: Arc<AtomicUsize>,
    }

    #[macros::async_trait]
    impl EventListener for CountingListener {
        async fn on_event(&self, event: SdkEvent) {
            if matches!(event, SdkEvent::Synced) {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let emitter = EventEmitter::new(false);
    let count = Arc::new(AtomicUsize::new(0));

    let listener = Box::new(CountingListener {
        count: count.clone(),
    });

    emitter.add_external_listener(listener).await;

    // First sync with wallet - should emit
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: true,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 1);

    // Empty sync after wallet sync - should NOT emit (all fields false)
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: false,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 1); // Count should remain 1

    // Another non-empty sync - should emit
    emitter
        .emit_synced(&InternalSyncedEvent {
            wallet: false,
            wallet_state: true,
            deposits: false,
            lnurl_metadata: false,
            storage_incoming: None,
        })
        .await;

    assert_eq!(count.load(Ordering::Relaxed), 2); // Now count should be 2
}
