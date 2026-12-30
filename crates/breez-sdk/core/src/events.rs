use core::fmt;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use platform_utils::time::Instant;
use serde::Serialize;
use tokio::sync::{Mutex, RwLock};
use tracing::info;
use uuid::Uuid;

use crate::{DepositInfo, LightningAddressInfo, Payment, sdk::RuntimeEvent};

/// Events emitted by the SDK
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SdkEvent {
    /// Emitted when the wallet has been synchronized with the network
    Synced,
    /// Emitted when the SDK was unable to claim deposits. Each deposit carries a
    /// `claim_error` with the reason.
    UnclaimedDeposits {
        unclaimed_deposits: Vec<DepositInfo>,
    },
    /// Emitted when deposits were claimed into the wallet. The resulting payment
    /// is emitted separately as `PaymentSucceeded`.
    ClaimedDeposits { claimed_deposits: Vec<DepositInfo> },
    /// Emitted when a payment completed. The cached balance is refreshed before
    /// this event, so `get_info` returns the new value.
    PaymentSucceeded { payment: Payment },
    /// Emitted when a payment is in flight. The same payment is emitted again as
    /// succeeded or failed once it settles.
    PaymentPending { payment: Payment },
    /// Emitted when a payment failed.
    PaymentFailed { payment: Payment },
    /// Emitted when details of an already stored payment changed, such as the
    /// conversion info of a cross-chain receive arriving after the payment
    /// settled. Carries the updated payment.
    PaymentMetadataUpdated { payment: Payment },
    /// Emitted while the background auto-optimizer is running.
    ///
    /// Only fired from the auto path (enabled via
    /// `LeafOptimizationConfig::auto_enabled`). Manually-triggered runs
    /// via `BreezSdk::optimize_leaves` do not emit events: they return an
    /// `OptimizationOutcome` instead.
    AutoOptimization {
        // Named with `optimization` prefix to avoid collision with `event` keyword in C#
        optimization_event: AutoOptimizationEvent,
    },
    /// Emitted when the Lightning address changed on another device. The address
    /// is unset when it was deleted.
    LightningAddressChanged {
        lightning_address: Option<LightningAddressInfo>,
    },
    /// Emitted when on-chain deposits are detected. Only deposits whose
    /// `is_mature` is set have enough confirmations to be claimed.
    NewDeposits { new_deposits: Vec<DepositInfo> },
    /// Emitted when the data a unilateral exit is built from has changed, so an
    /// exit state exported earlier is out of date and should be exported again.
    UnilateralExitStateChanged,
    /// Emitted when a Stable Balance conversion failed: sweeping received
    /// bitcoin into the stable token, or converting the token back to bitcoin
    /// on deactivation. The SDK tries again after a growing delay, and
    /// `retry_in_secs` is the soonest it will. It is unset for a received
    /// payment's own conversion, which is not retried: its sats go to the next
    /// batch conversion, which reports its own failures.
    StableBalanceConversionFailed {
        conversion: StableBalanceConversionKind,
        error: String,
        retry_in_secs: Option<u64>,
    },
    /// Emitted when sync finds new recoverable funds. Carries the total
    /// `get_info` reports.
    RecoverableFunds { recoverable_funds_sats: u64 },
}

/// Which Stable Balance conversion an [`SdkEvent::StableBalanceConversionFailed`]
/// refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum StableBalanceConversionKind {
    /// A single received payment being converted to the stable token.
    PerReceive,
    /// Bitcoin above the threshold being swept into the stable token.
    AutoConvert,
    /// The stable token being converted back to bitcoin after deactivation.
    Deactivation,
}

impl SdkEvent {
    pub(crate) fn from_payment(payment: Payment) -> Self {
        match payment.status {
            crate::PaymentStatus::Completed => SdkEvent::PaymentSucceeded { payment },
            crate::PaymentStatus::Pending => SdkEvent::PaymentPending { payment },
            crate::PaymentStatus::Failed => SdkEvent::PaymentFailed { payment },
        }
    }
}

impl fmt::Display for SdkEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SdkEvent::Synced => write!(f, "Synced"),
            SdkEvent::UnclaimedDeposits { unclaimed_deposits } => {
                write!(f, "UnclaimedDeposits[{}]", unclaimed_deposits.len())
            }
            SdkEvent::ClaimedDeposits { claimed_deposits } => {
                write!(f, "ClaimedDeposits[{}]", claimed_deposits.len())
            }
            SdkEvent::PaymentSucceeded { payment } => {
                write!(f, "PaymentSucceeded({})", payment.id)
            }
            SdkEvent::PaymentPending { payment } => {
                write!(f, "PaymentPending({})", payment.id)
            }
            SdkEvent::PaymentFailed { payment } => {
                write!(f, "PaymentFailed({})", payment.id)
            }
            SdkEvent::PaymentMetadataUpdated { payment } => {
                write!(f, "PaymentMetadataUpdated({})", payment.id)
            }
            SdkEvent::AutoOptimization {
                optimization_event: event,
            } => {
                write!(f, "AutoOptimization: {event:?}")
            }
            SdkEvent::LightningAddressChanged { .. } => {
                write!(f, "LightningAddressChanged")
            }
            SdkEvent::NewDeposits { new_deposits } => {
                write!(f, "NewDeposits[{}]", new_deposits.len())
            }
            SdkEvent::UnilateralExitStateChanged => write!(f, "UnilateralExitStateChanged"),
            SdkEvent::StableBalanceConversionFailed {
                conversion,
                retry_in_secs: Some(retry_in_secs),
                ..
            } => write!(
                f,
                "StableBalanceConversionFailed({conversion:?}, retry in {retry_in_secs}s)"
            ),
            SdkEvent::StableBalanceConversionFailed { conversion, .. } => {
                write!(f, "StableBalanceConversionFailed({conversion:?})")
            }
            SdkEvent::RecoverableFunds {
                recoverable_funds_sats,
            } => write!(f, "RecoverableFunds[{recoverable_funds_sats}]"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AutoOptimizationEvent {
    /// Optimization has started with the given number of rounds.
    Started { total_rounds: u32 },
    /// A round has completed.
    RoundCompleted {
        current_round: u32,
        total_rounds: u32,
    },
    /// Optimization completed successfully.
    Completed,
    /// Optimization was cancelled.
    Cancelled,
    /// Optimization failed with an error.
    Failed { error: String },
    /// Optimization was skipped because leaves are already optimal.
    Skipped,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default)]
pub struct InternalSyncedEvent {
    pub wallet: bool,
    pub wallet_state: bool,
    pub deposits: bool,
    pub lnurl_metadata: bool,
    pub storage_incoming: Option<u32>,
}

impl InternalSyncedEvent {
    pub fn any(&self) -> bool {
        self.wallet
            || self.wallet_state
            || self.deposits
            || self.lnurl_metadata
            || self.storage_incoming.is_some()
    }

    pub fn any_non_zero(&self) -> bool {
        self.wallet
            || self.wallet_state
            || self.deposits
            || self.lnurl_metadata
            || self.storage_incoming.is_some_and(|v| v > 0)
    }

    pub fn merge(&self, other: &InternalSyncedEvent) -> Self {
        Self {
            wallet: self.wallet || other.wallet,
            wallet_state: self.wallet_state || other.wallet_state,
            deposits: self.deposits || other.deposits,
            lnurl_metadata: self.lnurl_metadata || other.lnurl_metadata,
            storage_incoming: self
                .storage_incoming
                .zip(other.storage_incoming)
                .map(|(a, b)| a.saturating_add(b))
                .or(self.storage_incoming)
                .or(other.storage_incoming),
        }
    }
}

/// Trait for event listeners
#[cfg_attr(feature = "uniffi", uniffi::export(callback_interface))]
#[macros::async_trait]
pub trait EventListener: Send + Sync {
    /// Called when an event occurs
    async fn on_event(&self, event: SdkEvent);
}

/// Middleware that can intercept and transform events before they reach external listeners.
///
/// Middleware processes events in a chain. Each middleware receives the event from the
/// previous one and can:
/// - Pass it through unchanged: `Some(event)`
/// - Transform it: `Some(modified_event)`
/// - Suppress it: `None`
#[macros::async_trait]
pub trait EventMiddleware: Send + Sync {
    /// Process an event. Return `Some` to forward (possibly modified), `None` to suppress.
    async fn process(&self, event: SdkEvent) -> Option<SdkEvent>;
}

/// Event publisher that manages event listeners and middleware.
///
/// Events flow through three phases:
/// 1. Internal listeners see raw events (SDK components like `ClientSyncListener`)
/// 2. Middleware chain can transform or suppress events
/// 3. External listeners see processed events (client event handlers)
pub struct EventEmitter {
    has_real_time_sync: bool,
    rtsync_failed: AtomicBool,
    listener_index: AtomicU64,
    runtime_event_handlers: RwLock<Vec<Box<dyn RuntimeEventHandler>>>,
    /// Internal listeners see ALL events before middleware processing
    internal_listeners: RwLock<BTreeMap<String, Box<dyn EventListener>>>,
    /// Middleware chain that can transform/suppress events
    middleware: RwLock<Vec<Box<dyn EventMiddleware>>>,
    /// External listeners see events after middleware processing
    external_listeners: RwLock<BTreeMap<String, Box<dyn EventListener>>>,
    synced_event_buffer: Mutex<Option<InternalSyncedEvent>>,
}

/// Handlers registered here are owned by the `EventEmitter` for its whole
/// lifetime, and the emitter is itself owned by the SDK object graph. To keep
/// that graph droppable, a handler must not hold a strong reference back to
/// the `EventEmitter` (directly or via a `BreezSdk` clone); the emitter is
/// passed into `handle` instead.
#[macros::async_trait]
pub(crate) trait RuntimeEventHandler: Send + Sync {
    async fn handle(&self, emitter: &EventEmitter, event: RuntimeEvent);
}

impl EventEmitter {
    /// Create a new event emitter
    pub fn new(has_real_time_sync: bool) -> Self {
        Self {
            has_real_time_sync,
            rtsync_failed: AtomicBool::new(false),
            listener_index: AtomicU64::new(0),
            runtime_event_handlers: RwLock::new(Vec::new()),
            internal_listeners: RwLock::new(BTreeMap::new()),
            middleware: RwLock::new(Vec::new()),
            external_listeners: RwLock::new(BTreeMap::new()),
            synced_event_buffer: Mutex::new(Some(InternalSyncedEvent::default())),
        }
    }

    /// Add an external listener to receive events
    ///
    /// # Arguments
    ///
    /// * `listener` - The listener to add
    ///
    /// # Returns
    ///
    /// A unique identifier for the listener, which can be used to remove it later
    pub async fn add_external_listener(&self, listener: Box<dyn EventListener>) -> String {
        let index = self.listener_index.fetch_add(1, Ordering::Relaxed);
        let id = format!("listener_{}-{}", index, Uuid::new_v4());
        let mut listeners = self.external_listeners.write().await;
        listeners.insert(id.clone(), listener);
        id
    }

    /// Remove an external listener by its ID
    ///
    /// # Arguments
    ///
    /// * `id` - The ID returned from `add_listener`
    ///
    /// # Returns
    ///
    /// `true` if the listener was found and removed, `false` otherwise
    pub async fn remove_external_listener(&self, id: &str) -> bool {
        let mut listeners = self.external_listeners.write().await;
        listeners.remove(id).is_some()
    }

    /// Remove all external listeners.
    ///
    /// Listeners are owned by the emitter, so a listener that references the
    /// SDK pins the whole instance; dropping them here on disconnect makes
    /// the instance releasable regardless of what listeners capture.
    pub async fn clear_external_listeners(&self) {
        let mut listeners = self.external_listeners.write().await;
        listeners.clear();
    }

    /// Add an internal listener that sees all raw events before middleware processing.
    ///
    /// Used by SDK components (e.g., `ClientSyncListener`) that need to observe events
    /// that middleware may suppress.
    pub async fn add_internal_listener(&self, listener: Box<dyn EventListener>) -> String {
        let index = self.listener_index.fetch_add(1, Ordering::Relaxed);
        let id = format!("internal_{}-{}", index, Uuid::new_v4());
        let mut listeners = self.internal_listeners.write().await;
        listeners.insert(id.clone(), listener);
        id
    }

    /// Remove an internal listener by its ID
    pub async fn remove_internal_listener(&self, id: &str) -> bool {
        let mut listeners = self.internal_listeners.write().await;
        listeners.remove(id).is_some()
    }

    /// Add middleware to the event processing chain.
    ///
    /// Middleware can transform or suppress events before they reach external listeners.
    ///
    /// Middleware is owned by the emitter for its whole lifetime, so it must
    /// not hold a reference back to the emitter (directly or transitively),
    /// or the SDK object graph can never be dropped. Code that needs to emit
    /// must receive the emitter from its caller instead (see
    /// `RuntimeEventHandler` and `TokenConverter::convert`).
    pub async fn add_middleware(&self, middleware: Box<dyn EventMiddleware>) {
        let mut mw = self.middleware.write().await;
        mw.push(middleware);
    }

    pub(crate) async fn add_runtime_event_handler(&self, handler: Box<dyn RuntimeEventHandler>) {
        let mut handlers = self.runtime_event_handlers.write().await;
        handlers.push(handler);
    }

    pub(crate) async fn emit_runtime_event(&self, event: RuntimeEvent) {
        let handlers = self.runtime_event_handlers.read().await;
        for handler in handlers.iter() {
            handler.handle(self, event.clone()).await;
        }
    }

    /// Emit an event through the three-phase pipeline:
    /// 1. Internal listeners see the raw event
    /// 2. Middleware chain can transform or suppress
    /// 3. External listeners see the processed event
    pub async fn emit(&self, event: &SdkEvent) {
        let start = Instant::now();
        let event_label = format!("{event}");
        let mut internal_total = std::time::Duration::ZERO;
        let mut middleware_total = std::time::Duration::ZERO;
        let mut external_total = std::time::Duration::ZERO;

        // Phase 1: Internal listeners see raw event
        let internal = self.internal_listeners.read().await;
        let internal_count = internal.len();
        for (id, listener) in internal.iter() {
            let t = Instant::now();
            listener.on_event(event.clone()).await;
            let dt = t.elapsed();
            internal_total = internal_total.saturating_add(dt);
            info!("emit({event_label}) internal listener {id}: {dt:?}");
        }
        drop(internal);

        // Phase 2: Middleware chain
        let mut event = Some(event.clone());
        let middleware = self.middleware.read().await;
        let middleware_count = middleware.len();
        for (i, mw) in middleware.iter().enumerate() {
            if let Some(e) = event {
                let t = Instant::now();
                event = mw.process(e).await;
                let dt = t.elapsed();
                middleware_total = middleware_total.saturating_add(dt);
                info!("emit({event_label}) middleware #{i}: {dt:?}");
            } else {
                break;
            }
        }
        drop(middleware);

        // Phase 3: External listeners see processed event
        let mut external_count = 0;
        if let Some(ref event) = event {
            let listeners = self.external_listeners.read().await;
            external_count = listeners.len();
            for (id, listener) in listeners.iter() {
                let t = Instant::now();
                listener.on_event(event.clone()).await;
                let dt = t.elapsed();
                external_total = external_total.saturating_add(dt);
                info!("emit({event_label}) external listener {id}: {dt:?}");
            }
        }

        info!(
            "emit({event_label}) completed in {:?} (internal[{}]={:?}, middleware[{}]={:?}, external[{}]={:?})",
            start.elapsed(),
            internal_count,
            internal_total,
            middleware_count,
            middleware_total,
            external_count,
            external_total
        );
    }

    pub async fn emit_synced(&self, synced: &InternalSyncedEvent) {
        if !synced.any() {
            // Nothing to emit
            return;
        }

        let mut mtx = self.synced_event_buffer.lock().await;

        let is_first_event = if let Some(buffered) = &*mtx {
            let merged = buffered.merge(synced);

            // The first synced event emitted should at least have the wallet synced.
            // Subsequent events might have only partial syncs.
            if merged.wallet
                && (!self.has_real_time_sync
                    || merged.storage_incoming.is_some()
                    || self.rtsync_failed.load(Ordering::Relaxed))
            {
                *mtx = None;
            } else {
                *mtx = Some(merged);
                return;
            }

            true
        } else {
            false
        };

        drop(mtx);

        // Only emit zero real-time syncs on the first event.
        if !is_first_event && !synced.any_non_zero() {
            return;
        }

        // Emit the merged event
        self.emit(&SdkEvent::Synced).await;
    }

    /// Notify that real-time sync has failed. If the first synced event is still
    /// buffered and the wallet has already synced, release it immediately instead
    /// of waiting for a remote pull that may never arrive.
    pub async fn notify_rtsync_failed(&self) {
        self.rtsync_failed.store(true, Ordering::Relaxed);

        let mut mtx = self.synced_event_buffer.lock().await;
        if let Some(buffered) = &*mtx
            && buffered.wallet
        {
            *mtx = None;
            drop(mtx);
            self.emit(&SdkEvent::Synced).await;
        }
    }
}

impl Default for EventEmitter {
    fn default() -> Self {
        Self::new(false)
    }
}

#[cfg(test)]
mod tests;
