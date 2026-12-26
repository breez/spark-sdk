//! Flashnet Orchestra cross-chain provider.
//!
//! Implements [`CrossChainProvider`] for the Orchestra bridge/swap API.
//! Handles quoting, sending (deposit + submit), and background monitoring
//! of in-flight orders.

mod attribution;
pub(super) mod storage_adapter;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use breez_sdk_common::breez_server::BreezServer;
use breez_sdk_common::fiat::FiatService;
use breez_sdk_common::input::CrossChainAddressFamily;
use chrono::DateTime;
use flashnet::orchestra::{
    AffiliateErrorMode, AmountMode, EstimateRequest, EstimateResponse, OnrampOutcome,
    OnrampRequest, OnrampResponse, Order, OrderStatus, QuoteRequest, QuoteResponse, Route,
    RouteAsset, RouteLimits, RouteWithLimits, StatusResponse, SubmitResponse,
};
use flashnet::{FlashnetError, OrchestraClient, OrchestraConfig, OrchestraConfigResolver};
use platform_utils::time::Duration;
use platform_utils::tokio;
use spark_wallet::SparkWallet;
use tokio::{
    select,
    sync::{broadcast, watch},
};
use tracing::{debug, error, info, warn};

use crate::error::SdkError;
use crate::events::{EventEmitter, EventListener, SdkEvent};
use crate::persist::{
    ConversionFilter, ObjectCacheRepository, StorageListPaymentsRequest,
    StoragePaymentDetailsFilter,
};
use crate::{
    ConversionInfo, ConversionStatus, Payment, PaymentDetails, PaymentMethod, PaymentStatus,
    PaymentTokenMetadata, PaymentType, Storage, TokenTransactionType,
};

use super::{
    CrossChainAcceptedAsset, CrossChainFeeMode, CrossChainProvider, CrossChainProviderContext,
    CrossChainReceiveInfo, CrossChainReceivePrepared, CrossChainRouteFilter, CrossChainRouteLimits,
    CrossChainRoutePair, CrossChainSendPrepared, CrossChainService, DeliveryMethod, SparkAsset,
    derive_btc_leg_transfer_id, payment_with_conversion_info,
};
pub(crate) use attribution::AffiliatePlan;
use attribution::Attribution;
use storage_adapter::{OrchestraStorageAdapter, OrchestraSwapData, ReceiveFailure};

use crate::utils::{
    payments::{
        emit_payment_metadata_updated, fetch_and_process_payment, get_payment_and_emit_event,
        insert_payment_metadata_and_emit, resolve_payment_id,
    },
    polling::{PollSchedule, poll_until},
    time::{now_secs, try_now_secs},
    token::get_tokens_metadata_cached_or_query,
};

// Orchestra wire values for the local rails, used as `source_chain` on send
// and `destination_chain` on receive.
const SOURCE_CHAIN_SPARK: &str = "spark";
const SOURCE_CHAIN_LIGHTNING: &str = "lightning";
const SOURCE_CHAIN_BITCOIN: &str = "bitcoin";

/// How many replaced deposits a status lookup follows to the order that
/// recovered them.
const MAX_RECOVERY_HOPS: usize = 3;

/// Orchestra's wire symbol for Bitcoin, and its decimals (sats).
const BTC_ASSET: &str = "BTC";
const BTC_DECIMALS: u32 = 8;

/// The Orchestra chain wire value for a [`DeliveryMethod`].
pub(crate) fn delivery_method_to_wire(delivery_method: DeliveryMethod) -> &'static str {
    match delivery_method {
        DeliveryMethod::Spark => SOURCE_CHAIN_SPARK,
        DeliveryMethod::Lightning => SOURCE_CHAIN_LIGHTNING,
        DeliveryMethod::Bitcoin => SOURCE_CHAIN_BITCOIN,
    }
}

/// Parses an Orchestra chain wire value into a [`DeliveryMethod`], or `None`
/// for one that isn't a local delivery rail.
pub(crate) fn delivery_method_from_wire(chain: &str) -> Option<DeliveryMethod> {
    if chain.eq_ignore_ascii_case(SOURCE_CHAIN_SPARK) {
        Some(DeliveryMethod::Spark)
    } else if chain.eq_ignore_ascii_case(SOURCE_CHAIN_LIGHTNING) {
        Some(DeliveryMethod::Lightning)
    } else if chain.eq_ignore_ascii_case(SOURCE_CHAIN_BITCOIN) {
        Some(DeliveryMethod::Bitcoin)
    } else {
        None
    }
}

// Polling cadence for the outbound Spark transfer leg.
const SEND_POLL_INITIAL_DELAY_MS: u64 = 500;
const SEND_POLL_MAX_DELAY_MS: u64 = 2000;
const SEND_POLL_TIMEOUT_SECS: u64 = 30;
/// Grace period to keep probing a receive quote before giving up.
const RECEIVE_GRACE_SECS: u64 = 24 * 60 * 60;
/// How long past expiry an unpaid Lightning-funded row or bridge stays open. A
/// payment made before expiry can settle up to six hours after it
/// (docs.flashnet.xyz/orchestra/onramp), and the extra ten minutes cover the
/// order's status catching up and clock skew.
pub(crate) const LIGHTNING_RECHECK_SECS: u64 = (6 * 60 + 10) * 60;
/// How often a receive row is checked once it is off the every-tick cadence:
/// an expired quote looking for a late deposit (Orchestra reprices those), a
/// funded row re-acquiring a rejected read token through `/submit`, and an
/// unpaid Lightning order.
const RECEIVE_EXPIRED_PROBE_SECS: u64 = 10 * 60;
/// The wait before each retry of a failed quote submit.
const SUBMIT_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(1)];

/// One-cent margin (in 6-decimal USDB base units) covering Orchestra's
/// post-quote rounding drift on USDB deliveries: `estimated_out` rounds up
/// to the next cent, actual delivery rounds down, so `1_000_000` can arrive
/// as `990_000`. Applied at both ends of the pipeline: on sizing, so the
/// deposit is inflated enough for delivery to land at or above `FeesExcluded`
/// target; on reporting, so `expected_received_amount` doesn't over-promise
/// the receiver. The pad is meaningful at the $1 boundary (1% of value) and
/// negligible above roughly $10.
const USDB_RECEIVE_ROUNDING_MARGIN: u128 = 10_000;

/// Basis points of slack allowed between the source amount we requested
/// (`ExactIn`) and the `amount_in` Orchestra echoes back on the quote.
/// Legitimate rounding at provider-side precision boundaries is bounded.
/// Anything larger is provider misbehavior we refuse to persist.
const QUOTE_AMOUNT_IN_TOLERANCE_BPS: u32 = 10;

/// How long the monitor waits between passes while no send or receive is in
/// flight. Work started on this device wakes it at once, so the wait only
/// delays work that arrives from another device.
const IDLE_MONITOR_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// How many more onramp orders a Lightning receive may create when the last
/// one delivers less than requested. The first resize normally lands, since
/// it is sized from the fee the first order charged.
const MAX_LIGHTNING_RECEIVE_RESIZES: u32 = 2;

/// How many times a send to a USD stablecoin doubles an `/estimate` probe the
/// route rejects as too small, looking for one it accepts.
const MAX_STABLE_PROBE_DOUBLINGS: u32 = 3;

/// Share of a deposit adjustment kept toward the larger deposit, as margin
/// against a gap between the SDK's BTC price and the provider's.
const PRICE_GAP_MARGIN_BPS: u128 = 100;

/// Resolves the Orchestra config from Breez server.
///
/// Fetched lazily on first cross-chain use (not at connect) so a slow or down
/// server never delays startup for what is an optional provider. A missing or
/// failed config returns an error that is not cached, so the next cross-chain
/// action retries: there is no bundled fallback key.
pub(crate) struct BreezServerOrchestraConfigResolver {
    breez_server: Arc<BreezServer>,
}

impl BreezServerOrchestraConfigResolver {
    pub(crate) fn new(breez_server: Arc<BreezServer>) -> Self {
        Self { breez_server }
    }
}

#[macros::async_trait]
impl OrchestraConfigResolver for BreezServerOrchestraConfigResolver {
    async fn resolve(&self) -> Result<OrchestraConfig, FlashnetError> {
        match self.breez_server.fetch_orchestra_config().await {
            Ok(Some(cfg)) => Ok(OrchestraConfig {
                base_url: cfg.base_url,
                api_key: cfg.api_key,
            }),
            Ok(None) => Err(FlashnetError::Generic(
                "Breez server has no Orchestra config".to_string(),
            )),
            Err(e) => Err(FlashnetError::Generic(format!(
                "Failed to fetch Orchestra config from Breez server: {e}"
            ))),
        }
    }
}

/// Source-side identity of an Orchestra route after `(dest, source)` matching.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedSparkAsset {
    /// Wire symbol (e.g. `"BTC"`, `"USDB"`).
    asset: String,
    /// Source-asset decimals.
    decimals: u8,
}

/// Wakes the monitor when a payment comes in while a cross-chain receive is
/// open, so its conversion info is attached right away instead of on the
/// next timed pass. The wake carries the Spark invoice the payment
/// fulfilled, if any.
struct InboundPaymentListener {
    monitor_trigger: broadcast::Sender<Option<String>>,
    has_active_receives: Arc<AtomicBool>,
}

#[macros::async_trait]
impl EventListener for InboundPaymentListener {
    async fn on_event(&self, event: SdkEvent) {
        let (SdkEvent::PaymentSucceeded { payment } | SdkEvent::PaymentPending { payment }) =
            &event
        else {
            return;
        };
        if payment.payment_type != PaymentType::Receive
            || !self.has_active_receives.load(Ordering::Relaxed)
        {
            return;
        }
        debug!(
            "Orchestra: inbound payment {} while a receive is open, waking the monitor",
            payment.id
        );
        let _ = self.monitor_trigger.send(fulfilled_invoice(payment));
    }
}

/// The Spark invoice an inbound payment fulfilled, if any.
fn fulfilled_invoice(payment: &Payment) -> Option<String> {
    match &payment.details {
        Some(
            PaymentDetails::Spark {
                invoice_details: Some(details),
                ..
            }
            | PaymentDetails::Token {
                invoice_details: Some(details),
                ..
            },
        ) => Some(details.invoice.clone()),
        _ => None,
    }
}

/// A Lightning receive order, not yet tracked.
pub(crate) struct LightningReceiveOrder {
    data: OrchestraSwapData,
    pub(crate) info: CrossChainReceiveInfo,
    /// The order's proportional fee rate, which a minimum fee can exceed.
    fee_bps: u32,
}

/// Orchestra quoting: routes, estimates, quotes and order status, with no
/// wallet or storage.
pub(crate) struct OrchestraQuoter {
    client: Arc<OrchestraClient>,
    attribution: Attribution,
    fiat_service: Arc<dyn FiatService>,
}

impl OrchestraQuoter {
    pub(crate) fn new(
        config_resolver: Arc<dyn OrchestraConfigResolver>,
        partner_id: Option<String>,
        fiat_service: Arc<dyn FiatService>,
        http_client: Arc<dyn platform_utils::HttpClient>,
    ) -> Self {
        Self {
            client: Arc::new(OrchestraClient::new(config_resolver, http_client)),
            attribution: Attribution::new(partner_id),
            fiat_service,
        }
    }
}

/// Flashnet Orchestra cross-chain provider.
pub(crate) struct OrchestraService {
    quoter: Arc<OrchestraQuoter>,
    client: Arc<OrchestraClient>,
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn Storage>,
    fiat_service: Arc<dyn FiatService>,
    event_emitter: Arc<EventEmitter>,
    /// Wakes the monitor, carrying the Spark invoice of the inbound payment
    /// that woke it, if any.
    monitor_trigger: broadcast::Sender<Option<String>>,
    /// Whether any receive row is still open. Refreshed by every monitor
    /// pass, set when a receive is prepared.
    has_active_receives: Arc<AtomicBool>,
    /// Whether the monitor polls send orders. Sends only exist when the
    /// service is a cross-chain payment provider.
    polls_sends: bool,
}

impl OrchestraService {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn new(
        quoter: Arc<OrchestraQuoter>,
        spark_wallet: Arc<SparkWallet>,
        storage: Arc<dyn Storage>,
        event_emitter: Arc<EventEmitter>,
        shutdown_receiver: watch::Receiver<()>,
        polls_sends: bool,
    ) -> Self {
        let client = Arc::clone(&quoter.client);
        let fiat_service = Arc::clone(&quoter.fiat_service);
        let (monitor_trigger, _) = broadcast::channel(10);
        let has_active_receives = Arc::new(AtomicBool::new(false));

        event_emitter
            .add_internal_listener(Box::new(InboundPaymentListener {
                monitor_trigger: monitor_trigger.clone(),
                has_active_receives: Arc::clone(&has_active_receives),
            }))
            .await;

        let service = Self {
            quoter,
            client,
            spark_wallet,
            storage,
            fiat_service,
            event_emitter,
            monitor_trigger: monitor_trigger.clone(),
            has_active_receives,
            polls_sends,
        };
        info!("Orchestra service initialized");
        service.spawn_monitor(shutdown_receiver, &monitor_trigger);
        service
    }

    fn trigger_monitor(&self) {
        let _ = self.monitor_trigger.send(None);
    }

    fn spawn_monitor(
        &self,
        mut shutdown_receiver: watch::Receiver<()>,
        monitor_trigger: &broadcast::Sender<Option<String>>,
    ) {
        let storage = Arc::clone(&self.storage);
        let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let client = Arc::clone(&self.client);
        let spark_wallet = Arc::clone(&self.spark_wallet);
        let fiat_service = Arc::clone(&self.fiat_service);
        let event_emitter = Arc::clone(&self.event_emitter);
        let has_active_receives = Arc::clone(&self.has_active_receives);
        let quoter = Arc::clone(&self.quoter);
        let polls_sends = self.polls_sends;
        let mut trigger_receiver = monitor_trigger.subscribe();

        platform_utils::spawn(async move {
            // Probe clock for expired receive quotes and unpaid Lightning
            // orders, keyed by quote id. In-memory on purpose: a persisted
            // one writes through `SyncedStorage` and replicates a bump to
            // every device. A restart costs one extra probe per such row.
            let mut probe_clock: HashMap<String, u64> = HashMap::new();
            // Last order status seen per send payment, so a status is logged
            // once when it changes rather than on every pass.
            let mut order_statuses: HashMap<String, OrderStatus> = HashMap::new();
            // Spark invoice of the inbound payment that woke this pass.
            let mut paid_invoice: Option<String> = None;
            loop {
                let pending_sends = if polls_sends {
                    Self::poll_in_flight_sends(
                        &storage,
                        &client,
                        &spark_wallet,
                        &event_emitter,
                        &mut order_statuses,
                    )
                    .await
                    .inspect_err(|e| error!("Orchestra send-monitor poll failed: {e:?}"))
                    .ok()
                } else {
                    Some(0)
                };
                let receives = Self::poll_in_flight_receives(
                    &storage,
                    &swap_storage,
                    &client,
                    &quoter,
                    &spark_wallet,
                    fiat_service.as_ref(),
                    &event_emitter,
                    &has_active_receives,
                    &mut probe_clock,
                    paid_invoice.take().as_deref(),
                )
                .await
                .inspect_err(|e| error!("Orchestra receive-monitor poll failed: {e:?}"));
                let interval = monitor_interval(
                    pending_sends,
                    receives.is_ok() && !has_active_receives.load(Ordering::Relaxed),
                );

                select! {
                    _ = shutdown_receiver.changed() => {
                        info!("Orchestra monitor shutdown signal received");
                        return;
                    }
                    wake = trigger_receiver.recv() => {
                        debug!("Orchestra monitor triggered");
                        paid_invoice = wake.ok().flatten();
                    }
                    () = tokio::time::sleep(interval) => {}
                }
            }
        });
    }

    /// Submits a deposit that was transferred but never acknowledged, and
    /// returns the order id and read token it yields.
    ///
    /// Idempotent on the quote id, so a repeat cannot open a second order.
    async fn submit_pending_deposit(
        client: &Arc<OrchestraClient>,
        spark_wallet: &Arc<SparkWallet>,
        payment: &Payment,
        quote_id: &str,
    ) -> Option<(String, Option<String>)> {
        let (spark_tx_hash, needs_source_address) = deposit_submit_identity(payment)?;
        let source_spark_address = if needs_source_address {
            let address = spark_wallet
                .get_spark_address()
                .and_then(|a| a.to_address_string().map_err(Into::into));
            match address {
                Ok(address) => Some(address),
                Err(e) => {
                    warn!(
                        "Orchestra: no source address to resubmit {}: {e}",
                        payment.id
                    );
                    return None;
                }
            }
        } else {
            None
        };

        let idempotency_key = flashnet::orchestra::derive_idempotency_key("submit", quote_id);
        match client
            .submit(
                flashnet::orchestra::SubmitRequest {
                    quote_id: quote_id.to_string(),
                    spark_tx_hash: Some(spark_tx_hash),
                    source_spark_address,
                },
                idempotency_key,
            )
            .await
        {
            Ok(response) => {
                info!(
                    "Orchestra: recovered order {} for payment {}",
                    response.order_id, payment.id
                );
                Some((response.order_id, response.read_token.map(|t| t.0)))
            }
            Err(e) => {
                warn!(
                    "Orchestra: resubmit for payment {} (quote {quote_id}) still failing: {e}",
                    payment.id
                );
                None
            }
        }
    }

    /// Polls Orchestra for status updates on in-flight cross-chain send orders.
    ///
    /// Queries storage for payments with `ConversionFilter::OrchestraPending`,
    /// calls the Orchestra `/status` endpoint for each, and updates the
    /// `ConversionInfo::Orchestra` metadata when the order reaches a terminal
    /// state (replacing the estimated output with the real `amount_out`).
    /// Returns how many send orders were pending.
    #[allow(clippy::too_many_lines)]
    async fn poll_in_flight_sends(
        storage: &Arc<dyn Storage>,
        client: &Arc<OrchestraClient>,
        spark_wallet: &Arc<SparkWallet>,
        event_emitter: &EventEmitter,
        order_statuses: &mut HashMap<String, OrderStatus>,
    ) -> Result<usize, SdkError> {
        // Receives carry a Pending conversion too, from the moment their
        // invoice is matched, and are the receive monitor's to finish.
        let pending = storage
            .list_payments(StorageListPaymentsRequest {
                type_filter: Some(vec![PaymentType::Send]),
                payment_details_filter: Some(vec![
                    StoragePaymentDetailsFilter::Spark {
                        htlc_status: None,
                        conversion_filter: Some(ConversionFilter::OrchestraPending),
                    },
                    StoragePaymentDetailsFilter::Token {
                        conversion_filter: Some(ConversionFilter::OrchestraPending),
                        tx_hash: None,
                        tx_type: None,
                    },
                ]),
                ..Default::default()
            })
            .await?;

        debug!(
            "Orchestra monitor: found {} pending send orders",
            pending.len()
        );
        for payment in &pending {
            let Some(
                PaymentDetails::Spark {
                    conversion_info: Some(conversion_info),
                    ..
                }
                | PaymentDetails::Token {
                    conversion_info: Some(conversion_info),
                    ..
                },
            ) = &payment.details
            else {
                debug!(
                    "Orchestra monitor: payment {} has no conversion_info, skipping",
                    payment.id
                );
                continue;
            };

            let ConversionInfo::Orchestra {
                order_id,
                quote_id,
                read_token,
                chain,
                asset,
                ..
            } = conversion_info
            else {
                debug!(
                    "Orchestra monitor: payment {} conversion_info is not Orchestra variant, skipping",
                    payment.id
                );
                continue;
            };

            debug!(
                "Orchestra monitor: checking payment {} (order={order_id}, quote={quote_id}, dest={chain}/{asset})",
                payment.id
            );

            // A failed transfer never reached the deposit address, so there is
            // no order to find. The pending filter reads the conversion's
            // status, not the payment's, so nothing else clears this row.
            if payment.status == PaymentStatus::Failed {
                if let Some(metadata) = with_status(conversion_info, ConversionStatus::Failed)
                    && let Err(e) = insert_payment_metadata_and_emit(
                        storage,
                        event_emitter,
                        payment.id.clone(),
                        crate::PaymentMetadata {
                            conversion_info: Some(metadata),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    warn!("Failed to mark {} conversion failed: {e}", payment.id);
                }
                continue;
            }

            // Only the read token from submit can read the status, and it
            // expires. Submit is idempotent, including after expiry.
            let recovered = if order_id.is_empty() || read_token.is_none() {
                let Some((id, token)) =
                    Self::submit_pending_deposit(client, spark_wallet, payment, quote_id).await
                else {
                    continue;
                };
                let Some(updated) = with_submitted_order(conversion_info, id.clone(), token) else {
                    continue;
                };
                let metadata = crate::PaymentMetadata {
                    conversion_info: Some(updated.clone()),
                    ..Default::default()
                };
                if let Err(e) = insert_payment_metadata_and_emit(
                    storage,
                    event_emitter,
                    payment.id.clone(),
                    metadata,
                )
                .await
                {
                    warn!(
                        "Failed to record Orchestra order {id} for payment {}: {e}",
                        payment.id
                    );
                }
                Some(updated)
            } else {
                None
            };

            // Everything below reads the conversion as it now stands, not the
            // pre-submit one it was loaded as.
            let conversion_info = recovered.as_ref().unwrap_or(conversion_info);
            let ConversionInfo::Orchestra {
                order_id,
                read_token,
                ..
            } = conversion_info
            else {
                continue;
            };
            if order_id.is_empty() {
                continue;
            }
            let status_response = client.status_by_id(order_id, read_token.as_deref()).await;

            let status_response = match status_response {
                Ok(r) => r,
                Err(e) => {
                    let invalid_read_token = is_invalid_read_token(&e);
                    if invalid_read_token {
                        debug!("Orchestra monitor: read token rejected for {order_id}: {e}");
                    } else {
                        warn!(
                            "Orchestra monitor: status query failed for payment {} (order {order_id}): {e}",
                            payment.id
                        );
                    }
                    // Dropped so the next pass reacquires one. The order id
                    // outlives the token, so it stays.
                    if invalid_read_token && let Some(stale) = without_read_token(conversion_info) {
                        let metadata = crate::PaymentMetadata {
                            conversion_info: Some(stale),
                            ..Default::default()
                        };
                        if let Err(e) = storage
                            .insert_payment_metadata(payment.id.clone(), metadata)
                            .await
                        {
                            warn!(
                                "Failed to drop the stale read token for {}: {e}",
                                payment.id
                            );
                        }
                    }
                    continue;
                }
            };

            log_order_status_change(order_statuses, &payment.id, &status_response.order);

            let Some(updated_metadata) = apply_terminal_status(conversion_info, &status_response)
            else {
                debug!(
                    "Orchestra monitor: payment {} still in progress",
                    payment.id
                );
                continue;
            };

            debug!(
                "Orchestra monitor: payment {} terminal update built",
                payment.id
            );

            if let Err(e) = insert_payment_metadata_and_emit(
                storage,
                event_emitter,
                payment.id.clone(),
                updated_metadata,
            )
            .await
            {
                error!(
                    "Failed to update Orchestra status for payment {}: {e}",
                    payment.id
                );
            } else {
                info!(
                    "Orchestra order for payment {} reached terminal state",
                    payment.id
                );
            }
        }

        retain_pending_orders(order_statuses, pending.iter().map(|p| p.id.as_str()));
        Ok(pending.len())
    }

    /// Polls Orchestra for status updates on active cross-chain receive orders.
    /// Each row is resolved to an order handle by
    /// [`Self::ensure_receive_order_handle`], then polled by
    /// [`Self::poll_receive_order_status`].
    ///
    /// `paid_invoice` is the Spark invoice of the inbound payment that woke
    /// the pass. When it belongs to an open row, the pass checks only that
    /// row, whatever its probe clock says.
    #[allow(clippy::too_many_arguments)]
    async fn poll_in_flight_receives(
        storage: &Arc<dyn Storage>,
        swap_storage: &OrchestraStorageAdapter,
        client: &Arc<OrchestraClient>,
        quoter: &OrchestraQuoter,
        spark_wallet: &Arc<SparkWallet>,
        fiat_service: &dyn FiatService,
        event_emitter: &EventEmitter,
        has_active_receives: &AtomicBool,
        probe_clock: &mut HashMap<String, u64>,
        paid_invoice: Option<&str>,
    ) -> Result<(), SdkError> {
        let active = swap_storage.list_active().await?;
        debug!(
            "Orchestra monitor: found {} active receive rows",
            active.len()
        );
        has_active_receives.store(!active.is_empty(), Ordering::Relaxed);
        prune_probe_clock(probe_clock, &active);
        let (mut active, invoice_paid) = select_receive_rows(active, paid_invoice);
        let now = now_secs();
        active.sort_by_key(|(_, data)| receive_poll_priority(data, probe_clock, now));

        let mut submits_throttled = false;
        for (row, data) in active {
            let quote_id = data.quote_id.clone();
            let lightning_check_due = is_awaiting_lightning_payment(&data, invoice_paid)
                && is_probe_due(probe_clock, &quote_id);
            let (row, data, order_id, status) = if is_unfunded(&data)
                && (lightning_check_due || is_unfunded_recheck_due(&data, now))
            {
                if lightning_check_due {
                    record_probe(probe_clock, &quote_id);
                }
                match Self::recheck_unfunded_row(quoter, swap_storage, data, now).await {
                    UnfundedRow::Paid(paid) => {
                        let (data, status) = *paid;
                        let order_id = status.order.id.clone();
                        (row, data, order_id, Some(status))
                    }
                    UnfundedRow::Keep => continue,
                    UnfundedRow::Close => {
                        info!(
                            "Orchestra receive {quote_id}: still unfunded past expiry, closing \
                             row"
                        );
                        if let Err(e) = swap_storage.mark_terminal(row).await {
                            error!(
                                "Orchestra receive {quote_id}: failed to mark unfunded row \
                                 terminal: {e:?}"
                            );
                        }
                        continue;
                    }
                }
            } else {
                let Some(((row, data, order_id), status)) = Self::ensure_receive_order_handle(
                    swap_storage,
                    client,
                    row,
                    data,
                    probe_clock,
                    invoice_paid,
                    &mut submits_throttled,
                )
                .await
                else {
                    continue;
                };
                (row, data, order_id, status)
            };
            if let Err(e) = Self::poll_receive_order_status(
                storage,
                swap_storage,
                client,
                quoter,
                spark_wallet,
                fiat_service,
                event_emitter,
                row,
                data,
                &order_id,
                status,
                probe_clock,
                &mut submits_throttled,
            )
            .await
            {
                error!("Orchestra receive {quote_id}: status poll failed: {e:?}");
            }
        }

        Ok(())
    }

    /// What to do with an unfunded row due a check. A Lightning order is only
    /// linked to its row on delivery, so one that took the payment and then
    /// failed or was refunded, or whose delivery has not synced yet, still
    /// looks unpaid. It is looked up in the explorer, which needs no read
    /// token. An order that took the payment is recorded paid, and one that
    /// hasn't is kept until a late payment can no longer settle.
    async fn recheck_unfunded_row(
        quoter: &OrchestraQuoter,
        swap_storage: &OrchestraStorageAdapter,
        mut data: OrchestraSwapData,
        now: u64,
    ) -> UnfundedRow {
        let quote_id = data.quote_id.clone();
        if !is_lightning_funded(&data) {
            return UnfundedRow::Close;
        }
        let order = match quoter.find_order(&quote_id, None).await {
            Ok(Some(order)) if took_lightning_payment(order.status) => order,
            Ok(_) if is_unfunded_recheck_due(&data, now) => return UnfundedRow::Close,
            Ok(_) => return UnfundedRow::Keep,
            Err(e) => {
                warn!("Orchestra receive {quote_id}: order lookup failed, keeping the row: {e:?}");
                return UnfundedRow::Keep;
            }
        };
        info!(
            "Orchestra receive {quote_id}: Lightning order {:?} took the payment, recording it \
             paid",
            order.status
        );
        data.paid = true;
        if let Err(e) = swap_storage.upsert(&data).await {
            error!("Orchestra receive {quote_id}: failed to record payment: {e:?}");
            return UnfundedRow::Keep;
        }
        UnfundedRow::Paid(Box::new((
            data,
            StatusResponse {
                order,
                stages: Vec::new(),
            },
        )))
    }

    /// Resolves a row to the `(row, data, order_id)` triple `/status` needs,
    /// with the status the lookup fetched when it found the order. A row
    /// without an order handle is looked up by quote id when it holds the
    /// quote's read token, and probed through `/submit` otherwise. `None`
    /// means there is nothing to poll this tick.
    ///
    /// `invoice_paid` marks a row whose invoice an inbound payment just
    /// fulfilled. It is checked even when the probe clock would hold it off,
    /// or before a Lightning-funded row is recorded as paid.
    /// `submits_throttled` is set once `/submit` answers 429, and holds off
    /// further submits for the rest of the pass.
    async fn ensure_receive_order_handle(
        swap_storage: &OrchestraStorageAdapter,
        client: &Arc<OrchestraClient>,
        row: crate::StoredCrossChainSwap,
        data: OrchestraSwapData,
        probe_clock: &mut HashMap<String, u64>,
        invoice_paid: bool,
        submits_throttled: &mut bool,
    ) -> Option<(ReceiveOrderHandle, Option<StatusResponse>)> {
        let quote_id = data.quote_id.clone();
        if let Some(order_id) = data.order_id.clone() {
            if is_awaiting_lightning_payment(&data, invoice_paid) {
                return None;
            }
            return Some(((row, data, order_id), None));
        }
        // A live quote is checked every tick. Past expiry it drops to the
        // slower clock.
        if is_past_quote_expiry(&data) && !is_probe_due(probe_clock, &quote_id) && !invoice_paid {
            return None;
        }
        let (row, data) = match data.quote_read_token.clone() {
            Some(quote_token) => {
                match Self::quote_status_probe(swap_storage, client, row, data, &quote_token).await
                {
                    Ok(QuoteStatusProbe::Ordered(handle, status)) => {
                        record_probe(probe_clock, &quote_id);
                        return Some((handle, Some(*status)));
                    }
                    Ok(QuoteStatusProbe::NotYet) => {
                        record_probe(probe_clock, &quote_id);
                        return None;
                    }
                    // With submits throttled the fallback cannot run, so the
                    // check counts as made rather than repeating every tick.
                    Ok(QuoteStatusProbe::TokenRejected(..)) if *submits_throttled => {
                        record_probe(probe_clock, &quote_id);
                        return None;
                    }
                    Ok(QuoteStatusProbe::TokenRejected(row, data)) => (row, data),
                    Err(e) => {
                        record_probe(probe_clock, &quote_id);
                        error!("Orchestra receive {quote_id}: deposit check failed: {e:?}");
                        return None;
                    }
                }
            }
            None => (row, data),
        };
        Self::submit_probe_unless_throttled(
            swap_storage,
            client,
            row,
            data,
            probe_clock,
            submits_throttled,
        )
        .await
        .map(|handle| (handle, None))
    }

    /// Looks the quote up on `/status?quoteId=` with the read token `/quote`
    /// issued. An order in the response means Orchestra has the deposit: the
    /// adapter persists its id, and the handle is returned with the status.
    async fn quote_status_probe(
        swap_storage: &OrchestraStorageAdapter,
        client: &Arc<OrchestraClient>,
        row: crate::StoredCrossChainSwap,
        data: OrchestraSwapData,
        read_token: &str,
    ) -> Result<QuoteStatusProbe, SdkError> {
        let quote_id = data.quote_id.clone();
        match client.status_by_quote_id(&quote_id, read_token).await {
            Ok(resp) => {
                info!(
                    "Orchestra receive {quote_id}: detected deposit, orderId={}",
                    resp.order.id
                );
                let order_id = resp.order.id.clone();
                let (row, data) = swap_storage
                    .attach_order_handle(row, data, order_id.clone(), None)
                    .await?;
                Ok(QuoteStatusProbe::Ordered(
                    (row, data, order_id),
                    Box::new(resp),
                ))
            }
            Err(e) if is_invalid_read_token(&e) => {
                info!("Orchestra receive {quote_id}: quote read token rejected");
                Ok(QuoteStatusProbe::TokenRejected(row, data))
            }
            Err(e) => {
                if is_quote_not_ordered_error(&e) {
                    debug!("Orchestra receive {quote_id}: no deposit yet: {e}");
                } else {
                    warn!("Orchestra receive {quote_id}: quote status error: {e}");
                }
                Ok(QuoteStatusProbe::NotYet)
            }
        }
    }

    /// Probes `/submit` for a row unless an earlier probe this pass was
    /// throttled. A throttled probe is not recorded on the probe clock, so the
    /// row stays due.
    async fn submit_probe_unless_throttled(
        swap_storage: &OrchestraStorageAdapter,
        client: &Arc<OrchestraClient>,
        row: crate::StoredCrossChainSwap,
        data: OrchestraSwapData,
        probe_clock: &mut HashMap<String, u64>,
        submits_throttled: &mut bool,
    ) -> Option<ReceiveOrderHandle> {
        if *submits_throttled {
            return None;
        }
        let quote_id = data.quote_id.clone();
        match Self::submit_receive_probe(swap_storage, client, row, data).await {
            Ok(SubmitProbe::Funded(handle)) => {
                record_probe(probe_clock, &quote_id);
                Some(*handle)
            }
            Ok(SubmitProbe::NotYet) => {
                record_probe(probe_clock, &quote_id);
                None
            }
            Ok(SubmitProbe::Throttled) => {
                *submits_throttled = true;
                None
            }
            Err(e) => {
                record_probe(probe_clock, &quote_id);
                error!("Orchestra receive {quote_id}: submit probe failed: {e:?}");
                None
            }
        }
    }

    /// Probes `/submit` with a fresh idempotency key. A 200 means Orchestra
    /// has the deposit and issues an order handle: the adapter persists it
    /// and this returns [`SubmitProbe::Funded`] with the updated row. A 429
    /// is [`SubmitProbe::Throttled`]. Any other error (including the
    /// `invalid_request` 400 Orchestra returns before the deposit arrives) is
    /// [`SubmitProbe::NotYet`], leaving the row non-terminal for the next
    /// tick.
    ///
    /// `/submit` is idempotent, so this also serves as the recovery path for
    /// a read token `/status` has rejected: the same order id comes back with
    /// a fresh token.
    async fn submit_receive_probe(
        swap_storage: &OrchestraStorageAdapter,
        client: &Arc<OrchestraClient>,
        row: crate::StoredCrossChainSwap,
        data: OrchestraSwapData,
    ) -> Result<SubmitProbe, SdkError> {
        let quote_id = data.quote_id.clone();
        let request = flashnet::orchestra::SubmitRequest {
            quote_id: quote_id.clone(),
            spark_tx_hash: None,
            source_spark_address: None,
        };
        let idempotency_key = uuid::Uuid::new_v4().to_string();
        match client.submit(request, idempotency_key).await {
            Ok(resp) => {
                info!(
                    "Orchestra receive {quote_id}: detected deposit, orderId={}",
                    resp.order_id
                );
                let order_id = resp.order_id.clone();
                let (row, data) = swap_storage
                    .attach_order_handle(row, data, resp.order_id, resp.read_token.map(|t| t.0))
                    .await?;
                Ok(SubmitProbe::Funded(Box::new((row, data, order_id))))
            }
            Err(e) => {
                // Everything else (rejected credentials, throttling, 5xx,
                // transport failure) is surfaced so a persistent outage or a
                // bad key doesn't read as a quote waiting on its deposit.
                if is_expected_no_deposit_error(&e) {
                    debug!("Orchestra receive {quote_id}: no deposit yet: {e:?}");
                } else {
                    warn!("Orchestra receive {quote_id}: submit error: {e:?}");
                }
                if is_rate_limited(&e) {
                    Ok(SubmitProbe::Throttled)
                } else {
                    Ok(SubmitProbe::NotYet)
                }
            }
        }
    }

    /// Polls `/status` for an in-flight order, or reads `prefetched` when the
    /// lookup that found the order already fetched it. On `Completed`
    /// attaches metadata to the inbound Spark Payment (caching it if the row
    /// is not visible yet). On `Failed` / `Refunded` records a failed payment
    /// and closes the row with the outcome.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn poll_receive_order_status(
        storage: &Arc<dyn Storage>,
        swap_storage: &OrchestraStorageAdapter,
        client: &Arc<OrchestraClient>,
        quoter: &OrchestraQuoter,
        spark_wallet: &Arc<SparkWallet>,
        fiat_service: &dyn FiatService,
        event_emitter: &EventEmitter,
        row: crate::StoredCrossChainSwap,
        data: OrchestraSwapData,
        order_id: &str,
        prefetched: Option<StatusResponse>,
        probe_clock: &mut HashMap<String, u64>,
        submits_throttled: &mut bool,
    ) -> Result<(), SdkError> {
        let quote_id = data.quote_id.clone();
        let status = match prefetched {
            Some(resp) => Ok(resp),
            None => fetch_receive_status(client, &data, order_id).await,
        };
        let resp = match status {
            Ok(resp) => resp,
            Err(e) => {
                debug!(
                    "Orchestra receive {quote_id}: status request failed for orderId={order_id}: {e}"
                );
                // Read tokens expire. `/submit` is idempotent and reissues
                // one against the same order, so the next tick can poll again.
                // On the probe clock, so a token the provider keeps rejecting
                // costs one submit per window rather than one per tick.
                if !is_invalid_read_token(&e) || !is_probe_due(probe_clock, &quote_id) {
                    return Ok(());
                }
                info!("Orchestra receive {quote_id}: read token rejected, re-acquiring via submit");
                let renewed = Self::submit_probe_unless_throttled(
                    swap_storage,
                    client,
                    row.clone(),
                    data.clone(),
                    probe_clock,
                    submits_throttled,
                )
                .await;
                // A Lightning order can outlive its quote's `/submit`. The
                // explorer reads it with no token.
                if renewed.is_some() || *submits_throttled || !is_lightning_funded(&data) {
                    return Ok(());
                }
                match quoter.find_order(&quote_id, None).await {
                    Ok(Some(order)) => StatusResponse {
                        order,
                        stages: Vec::new(),
                    },
                    Ok(None) => return Ok(()),
                    Err(e) => {
                        warn!("Orchestra receive {quote_id}: explorer lookup failed: {e:?}");
                        return Ok(());
                    }
                }
            }
        };
        let order = resp.order;
        debug!("Orchestra receive {quote_id}: order response: {order:?}");
        match order.status {
            OrderStatus::Completed => {
                match attach_receive_metadata(
                    storage,
                    spark_wallet,
                    fiat_service,
                    swap_storage,
                    &row,
                    &data,
                    &order,
                )
                .await
                {
                    Ok(ReceiveMetadataOutcome::Attached(payment_id)) => {
                        info!("Orchestra receive {quote_id} → Completed, metadata attached");
                        emit_payment_metadata_updated(storage, event_emitter, &payment_id).await;
                    }
                    Ok(ReceiveMetadataOutcome::Pending) => {
                        debug!(
                            "Orchestra receive {quote_id} Completed, metadata not on the \
                             payment row yet; will retry"
                        );
                        if is_past_receive_grace(&data) {
                            // Out of retries. The metadata stays in the cache.
                            warn!(
                                "Orchestra receive {quote_id} Completed but metadata never \
                                 reached the payment row within the grace window, closing row"
                            );
                            swap_storage.mark_terminal(row).await?;
                        }
                    }
                    Err(e) => {
                        error!("Orchestra receive {quote_id} metadata attach failed: {e:?}");
                    }
                }
            }
            OrderStatus::Failed | OrderStatus::Refunded => {
                Box::pin(Self::close_failed_receive(
                    storage,
                    swap_storage,
                    spark_wallet,
                    event_emitter,
                    row,
                    data,
                    &order,
                ))
                .await?;
            }
            status if is_abandoned_lightning_order(&data, status, now_secs()) => {
                info!(
                    "Orchestra receive {quote_id}: Lightning order {:?} {RECEIVE_GRACE_SECS}s \
                     past expiry, closing row",
                    order.status
                );
                close_unpaid_lightning_row(swap_storage, row, data).await?;
            }
            // Non-terminal status.
            _ => {}
        }
        Ok(())
    }

    /// Records a receive whose order failed or was refunded as a failed
    /// payment, and closes its row with the outcome so synced devices record
    /// it too. A receive into a token whose metadata can't be read stays open
    /// for the next tick, until a token still unknown past the grace window
    /// closes it without a payment.
    async fn close_failed_receive(
        storage: &Arc<dyn Storage>,
        swap_storage: &OrchestraStorageAdapter,
        spark_wallet: &SparkWallet,
        event_emitter: &EventEmitter,
        row: crate::StoredCrossChainSwap,
        data: OrchestraSwapData,
        order: &Order,
    ) -> Result<(), SdkError> {
        let quote_id = data.quote_id.clone();
        info!(
            "Orchestra receive {quote_id} → {:?}{}, recording a failed payment",
            order.status,
            order_error(order)
        );
        let token_metadata = match data.token_identifier.as_deref() {
            None => None,
            Some(token_identifier) => {
                let metadata = get_tokens_metadata_cached_or_query(
                    spark_wallet,
                    &ObjectCacheRepository::new(Arc::clone(storage)),
                    &[token_identifier],
                )
                .await
                .map(|metadata| metadata.into_iter().next());
                match metadata {
                    Ok(Some(metadata)) => Some(metadata.into()),
                    Ok(None) => {
                        return close_receive_into_unknown_token(
                            swap_storage,
                            row,
                            &data,
                            token_identifier,
                        )
                        .await;
                    }
                    Err(e) => {
                        warn!("Orchestra receive {quote_id}: token metadata lookup failed: {e}");
                        return Ok(());
                    }
                }
            }
        };
        let failure = receive_failure(order, token_metadata);
        let data = OrchestraSwapData {
            order_id: Some(order.id.clone()),
            ..data
        };
        record_and_close_failed_receive(storage, swap_storage, event_emitter, row, data, failure)
            .await
    }

    /// Creates an onramp order for a Lightning payment of `amount_sats` that
    /// Orchestra delivers to this wallet as Bitcoin over Spark. The order's
    /// `deposit_address` is the BOLT11 invoice the payer pays. If the order
    /// fails before delivery, Orchestra refunds the payment to
    /// `refund_address`, a Lightning address. Nothing is tracked until the
    /// order is passed to [`Self::track_lightning_receive`].
    pub(crate) async fn create_lightning_receive(
        &self,
        amount_sats: u64,
        refund_address: Option<&str>,
    ) -> Result<LightningReceiveOrder, SdkError> {
        let recipient_address = self
            .spark_wallet
            .get_spark_address()?
            .to_address_string()
            .map_err(|e| {
                SdkError::Generic(format!("Failed to convert Spark address to string: {e}"))
            })?;
        // Same tie as a Spark-delivered `prepare_receive`: Orchestra fulfils
        // this invoice on delivery, which links the inbound payment to the row.
        let spark_invoice = self
            .spark_wallet
            .create_spark_invoice(None, None, None, None, None)
            .await?;
        let request = lightning_receive_request(
            amount_sats,
            spark_invoice.clone(),
            refund_address,
            self.quoter.attribution.tag(),
        );
        debug!(
            "Orchestra: creating onramp order: amount={}",
            request.amount
        );
        let order = match self
            .client
            .onramp(request, uuid::Uuid::new_v4().to_string())
            .await?
        {
            OnrampOutcome::Created(order) => order,
            OnrampOutcome::HeldForReview { order_id, status } => {
                info!("Orchestra: onramp order {order_id} held for review ({status})");
                return Err(SdkError::Generic(
                    "The provider is reviewing this purchase and has no invoice to pay yet"
                        .to_string(),
                ));
            }
        };
        debug!("Orchestra: onramp order response: {order:?}");
        if !order.ignored_fields.is_empty() {
            warn!(
                "Orchestra: onramp order {} ignored fields {:?}",
                order.order_id, order.ignored_fields
            );
        }
        let fee_bps = order.quote.fee_bps;
        let (data, info) =
            lightning_receive_from_order(*order, amount_sats, recipient_address, spark_invoice)?;
        Ok(LightningReceiveOrder {
            data,
            info,
            fee_bps,
        })
    }

    /// Like [`Self::create_lightning_receive`], but sized so the order
    /// delivers at least `receive_sats`, the payer paying the fee on top.
    ///
    /// Orchestra has no exact-out onramp to Spark, and `/estimate` does not
    /// price onramps, so an order for `receive_sats` itself prices the fee
    /// and the next order is sized from it. Orders that come up short are
    /// left unpaid to expire.
    pub(crate) async fn create_lightning_receive_delivering(
        &self,
        receive_sats: u64,
        refund_address: Option<&str>,
    ) -> Result<LightningReceiveOrder, SdkError> {
        resize_lightning_receive(receive_sats, |amount_sats| {
            self.create_lightning_receive(amount_sats, refund_address)
        })
        .await
    }

    /// Persists an order from [`Self::create_lightning_receive`] so the
    /// monitor ties the delivery to its payment, and returns its details.
    pub(crate) async fn track_lightning_receive(
        &self,
        order: LightningReceiveOrder,
    ) -> Result<CrossChainReceiveInfo, SdkError> {
        OrchestraStorageAdapter::new(Arc::clone(&self.storage))
            .upsert(&order.data)
            .await?;
        self.has_active_receives.store(true, Ordering::Relaxed);
        self.trigger_monitor();
        Ok(order.info)
    }
}

impl OrchestraQuoter {
    /// `/quote` with the plan's affiliate ids and the order tag in place of
    /// `request`'s. A route that takes no fee plan gets no affiliate ids.
    pub(crate) async fn quote(
        &self,
        request: &QuoteRequest,
        plan: AffiliatePlan,
    ) -> Result<QuoteResponse, FlashnetError> {
        if !takes_fee_plan(&request.source_asset, &request.destination_asset) {
            return self
                .client
                .quote(QuoteRequest {
                    affiliate_ids: Vec::new(),
                    affiliate_error_mode: None,
                    tag: self.attribution.tag(),
                    ..request.clone()
                })
                .await;
        }
        self.attribution
            .run(plan, |affiliate_ids| {
                self.client.quote(QuoteRequest {
                    affiliate_ids,
                    affiliate_error_mode: Some(AffiliateErrorMode::Specific),
                    tag: self.attribution.tag(),
                    ..request.clone()
                })
            })
            .await
    }

    /// `/estimate` with the plan's affiliate ids in place of `request`'s. A
    /// route that takes no fee plan gets no affiliate ids.
    pub(crate) async fn estimate(
        &self,
        request: &EstimateRequest,
        plan: AffiliatePlan,
    ) -> Result<EstimateResponse, FlashnetError> {
        if !takes_fee_plan(&request.source_asset, &request.destination_asset) {
            return self
                .client
                .estimate(EstimateRequest {
                    affiliate_ids: Vec::new(),
                    affiliate_error_mode: None,
                    ..request.clone()
                })
                .await;
        }
        self.attribution
            .run(plan, |affiliate_ids| {
                self.client.estimate(EstimateRequest {
                    affiliate_ids,
                    affiliate_error_mode: Some(AffiliateErrorMode::Specific),
                    ..request.clone()
                })
            })
            .await
    }

    /// Resolves the Orchestra-side `source_asset` wire symbol (e.g. `"BTC"`,
    /// `"USDB"`) for the given destination route + source chain.
    ///
    /// Orchestra's `/quote` API identifies the source asset by
    /// `(sourceChain, sourceAsset)` symbols rather than contract addresses,
    /// so we filter the routes to `source_chain` and read the matching route's
    /// `source.asset` (BTC for a `lightning`/`bitcoin` source; BTC or the token
    /// for `spark`). This doubles as validation that Orchestra actually offers a
    /// route for the requested source-to-destination combination.
    async fn resolve_source_asset(
        &self,
        dest: &CrossChainRoutePair,
        source_chain: &str,
        token_identifier: Option<&str>,
    ) -> Result<ResolvedSparkAsset, SdkError> {
        let raw_routes = self.client.filter_routes(source_chain, true).await?;
        find_source_asset(spark_routes(&raw_routes), dest, token_identifier).ok_or_else(|| {
            SdkError::InvalidInput(format!(
                "Orchestra does not offer a {source_chain} route for source {} → {}/{}",
                token_identifier.unwrap_or("BTC"),
                dest.chain,
                dest.asset
            ))
        })
    }

    /// Source-units `amount` → destination-units target. BTC source uses the
    /// fiat rate; USD-stable token source rescales between decimals.
    async fn compute_target_destination_amount(
        &self,
        source_asset: &ResolvedSparkAsset,
        route: &CrossChainRoutePair,
        amount: u128,
    ) -> Result<u128, SdkError> {
        if source_asset.asset.eq_ignore_ascii_case("BTC") {
            let btc_usd = super::fetch_btc_usd_rate(self.fiat_service.as_ref()).await?;
            super::convert_sats_to_destination_amount(amount, btc_usd, route.decimals.into())
        } else if super::is_usd_stable_asset(&source_asset.asset) {
            super::rescale_decimals(amount, source_asset.decimals.into(), route.decimals.into())
        } else {
            Err(SdkError::InvalidInput(format!(
                "Cross-chain source asset not supported for inflation: {}",
                source_asset.asset
            )))
        }
    }

    /// Destination-units `target` → source-units rough deposit, used as the
    /// probe seed for Orchestra's `/estimate` on `FeesExcluded` receives.
    /// Symmetric inverse of [`Self::compute_target_destination_amount`]:
    /// BTC destination fetches the fiat rate. USD-stable destination rescales
    /// decimals at par.
    async fn compute_target_source_amount(
        &self,
        destination: &DepositDestination,
        route: &CrossChainRoutePair,
        target: u128,
    ) -> Result<u128, SdkError> {
        if destination.asset.eq_ignore_ascii_case("BTC") {
            let btc_usd = super::fetch_btc_usd_rate(self.fiat_service.as_ref()).await?;
            super::convert_sats_to_destination_amount(target, btc_usd, route.decimals.into())
        } else {
            super::rescale_decimals(target, destination.decimals, route.decimals.into())
        }
    }

    /// Sizes the source-asset deposit with defensive headroom on top to
    /// absorb price and fee variance between the probe and the eventual
    /// quote. `apply_rounding_margin` widens that headroom for destinations
    /// that floor delivery at a coarser unit (USDB cents).
    /// `base_fee_pad_source_decimals` adds `estimate.fee_amount` on top,
    /// rescaled to those source decimals, when Orchestra reports it in the
    /// source asset. The check gates the pad so a fee reported in some other
    /// denomination (e.g. destination units on a BTC-source send) is never
    /// added to a source-unit quantity.
    #[allow(clippy::too_many_arguments)]
    async fn estimate_required_source_amount(
        &self,
        source_chain: &str,
        source_asset: &str,
        destination_chain: &str,
        destination_asset: &str,
        source_amount: u128,
        destination_amount: u128,
        apply_rounding_margin: bool,
        base_fee_pad_source_decimals: Option<u32>,
    ) -> Result<SizedDeposit, SdkError> {
        let request = EstimateRequest {
            source_chain: source_chain.to_string(),
            source_asset: source_asset.to_string(),
            destination_chain: destination_chain.to_string(),
            destination_asset: destination_asset.to_string(),
            amount: source_amount.to_string(),
            amount_mode: Some(AmountMode::ExactIn),
            affiliate_ids: Vec::new(),
            affiliate_error_mode: None,
        };
        debug!(
            "Orchestra: estimating delivery ratio: {}/{} -> {}/{} source={}",
            request.source_chain,
            request.source_asset,
            request.destination_chain,
            request.destination_asset,
            request.amount
        );
        let estimate: EstimateResponse = self.estimate(&request, AffiliatePlan::Sdk).await?;
        debug!("Orchestra: estimate response: {:?}", estimate);
        let delivered = parse_amount(&estimate.estimated_out, "estimatedOut")?;
        let effective_delivered = if apply_rounding_margin {
            delivered.saturating_sub(USDB_RECEIVE_ROUNDING_MARGIN)
        } else {
            delivered
        };
        let scaled =
            proportional_inflation(source_amount, destination_amount, effective_delivered)?;
        let reported_pad = match base_fee_pad_source_decimals {
            Some(source_decimals) => base_fee_pad(&estimate, source_asset, source_decimals)?,
            None => 0,
        };
        let (required_in, base_fee_pad) = pad_required_in(scaled, reported_pad);
        if base_fee_pad < reported_pad {
            warn!(
                "Orchestra: capping base_fee_pad {reported_pad} to scaled {scaled} \
                 (source_probe={source_amount} target={destination_amount})"
            );
        }
        debug!(
            "Orchestra: estimate scaling: source_probe={source_amount} \
             estimated_delivered={delivered} effective_delivered={effective_delivered} \
             target={destination_amount} scaled={scaled} base_fee_pad={base_fee_pad} \
             → required_in={required_in}",
        );
        Ok(SizedDeposit {
            required_in,
            target: destination_amount,
            probe_in: source_amount,
            probe_out: effective_delivered,
            fee_bps: estimate.fee_bps,
        })
    }

    /// The deposit that delivers `target` of a USD stablecoin, where `amount`
    /// is `target`'s value in source units.
    ///
    /// Moves from a probe of `amount` to the target at the rate of `amount` to
    /// `target` less the probe's fee, or scales the probe by what it delivers
    /// when that costs less. A route with a fixed delivery cost and a minimum
    /// delivery (USDT on Tron) can reject that probe though a larger deposit
    /// delivers `target`. The deposit is then moved from a larger probe the
    /// route accepts.
    async fn estimate_stable_send(
        &self,
        source_chain: &str,
        source_asset: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        target: u128,
    ) -> Result<SizedDeposit, SdkError> {
        let probe = |source_amount| {
            self.estimate_required_source_amount(
                source_chain,
                source_asset,
                &route.chain,
                &route.asset,
                source_amount,
                target,
                false,
                None,
            )
        };
        // Aimed a cent over the target: delivery is rounded down to the cent.
        let aim = target.saturating_add(one_cent(route.decimals));
        let target_less_fee = |sized: &SizedDeposit| {
            mul_div(
                target,
                u128::from(10_000u32.saturating_sub(sized.fee_bps)),
                10_000,
                false,
            )
            .ok_or_else(|| SdkError::Generic("Cross-chain: fee scaling overflow".to_string()))
        };
        let rejection = match probe(amount).await {
            Ok(sized) => {
                // Scaling by the delivery scales a fixed delivery cost up too.
                let moved = deposit_at_rate(aim, &sized, amount, target_less_fee(&sized)?)?;
                let required_in = sized.required_in.min(moved).max(amount);
                return Ok(SizedDeposit {
                    required_in,
                    ..sized
                });
            }
            Err(
                e @ SdkError::CrossChainAmountOutOfRange {
                    too_small: true, ..
                },
            ) => e,
            Err(e) => return Err(e),
        };

        let mut probe_in = amount;
        let mut accepted = None;
        for _ in 0..MAX_STABLE_PROBE_DOUBLINGS {
            probe_in = probe_in.saturating_mul(2);
            match probe(probe_in).await {
                Ok(sized) => {
                    accepted = Some(sized);
                    break;
                }
                Err(SdkError::CrossChainAmountOutOfRange {
                    too_small: true, ..
                }) => {}
                // A doubling past the route's maximum: `amount` is still too small.
                Err(SdkError::CrossChainAmountOutOfRange { .. }) => return Err(rejection),
                Err(e) => return Err(e),
            }
        }
        let Some(accepted) = accepted else {
            return Err(rejection);
        };

        let deposit = deposit_at_rate(aim, &accepted, amount, target_less_fee(&accepted)?)?;
        debug!(
            "Orchestra: probe of {amount} rejected as too small, sized {deposit} to deliver \
             {target} from a probe of {} delivering {}",
            accepted.probe_in, accepted.probe_out
        );
        probe(deposit).await
    }

    /// Sizes a payment of `amount` source units with the provider's fees
    /// added on top, for a destination the SDK has no price for. An exact-in
    /// estimate gives what it delivers and the fee. The `target` is what
    /// `amount` buys before fees.
    async fn estimate_fees_on_top(
        &self,
        source_chain: &str,
        source_asset: &ResolvedSparkAsset,
        route: &CrossChainRoutePair,
        amount: u128,
    ) -> Result<SizedDeposit, SdkError> {
        let moves_one_asset = source_asset.asset.eq_ignore_ascii_case(&route.asset);
        let mut request = EstimateRequest {
            source_chain: source_chain.to_string(),
            source_asset: source_asset.asset.clone(),
            destination_chain: route.chain.clone(),
            destination_asset: route.asset.clone(),
            amount: amount.to_string(),
            amount_mode: Some(AmountMode::ExactIn),
            affiliate_ids: Vec::new(),
            affiliate_error_mode: None,
        };
        let mut probe_in = amount;
        let estimate = match self.estimate(&request, AffiliatePlan::Sdk).await {
            // An on-chain Bitcoin exit has a minimum that must arrive after
            // its fee, which `amount` alone can miss. Twice the amount clears
            // it whenever `amount` does, and the fee there sizes the payment,
            // which is then estimated for its own fee.
            Err(FlashnetError::AmountOutOfRange {
                too_small: true, ..
            }) if moves_one_asset => {
                let doubled = amount.saturating_mul(2);
                request.amount = doubled.to_string();
                let estimate = self.estimate(&request, AffiliatePlan::Sdk).await?;
                let delivered = parse_amount(&estimate.estimated_out, "estimatedOut")?;
                probe_in = amount.saturating_add(doubled.saturating_sub(delivered));
                request.amount = probe_in.to_string();
                self.estimate(&request, AffiliatePlan::Sdk).await?
            }
            result => result?,
        };
        debug!("Orchestra: estimate response: {:?}", estimate);
        let delivered = parse_amount(&estimate.estimated_out, "estimatedOut")?;
        let provider_fee = self.fee_in_source_units(&estimate, source_asset).await?;
        let fee = if moves_one_asset {
            // What goes missing beyond the provider's fee, such as the reserve
            // for an on-chain Bitcoin exit, is fixed, so the payment must get
            // `amount` plus it past the provider's fee.
            let fixed = probe_in
                .saturating_sub(delivered)
                .saturating_sub(provider_fee);
            deposit_covering_fee(
                amount.saturating_add(fixed),
                probe_in,
                probe_in.saturating_sub(provider_fee),
                estimate.fee_bps,
            )
            .saturating_sub(amount)
        } else {
            provider_fee
        };
        if delivered == 0 || fee >= amount {
            return Err(SdkError::cross_chain_amount_out_of_range(
                "The amount doesn't cover the provider's fees".to_string(),
                true,
                None,
                None,
            ));
        }
        let target = if moves_one_asset {
            amount
        } else {
            mul_div(delivered, amount, amount.saturating_sub(fee), false)
                .ok_or_else(|| SdkError::Generic("Cross-chain: fee scaling overflow".to_string()))?
        };
        debug!(
            "Orchestra: fees on top: amount={amount} probe_in={probe_in} delivered={delivered} \
             fee={fee} → required_in={} target={target}",
            amount.saturating_add(fee)
        );
        Ok(SizedDeposit {
            required_in: amount.saturating_add(fee),
            target,
            probe_in,
            probe_out: delivered,
            fee_bps: estimate.fee_bps,
        })
    }

    /// The estimate's `totalFeeAmount` in `source_asset` base units. A fee in
    /// a USD stablecoin on a BTC source is converted at the BTC/USD rate,
    /// rounded up.
    async fn fee_in_source_units(
        &self,
        estimate: &EstimateResponse,
        source_asset: &ResolvedSparkAsset,
    ) -> Result<u128, SdkError> {
        let total = parse_amount(&estimate.total_fee_amount, "totalFeeAmount")?;
        let fee_decimals = estimate.fee_asset_details.as_ref().map(|d| d.decimals);
        if estimate.fee_asset.eq_ignore_ascii_case(&source_asset.asset) {
            return match fee_decimals {
                Some(decimals) => {
                    super::rescale_decimals(total, decimals, source_asset.decimals.into())
                }
                None => Ok(total),
            };
        }
        if source_asset.asset.eq_ignore_ascii_case("BTC")
            && super::is_usd_stable_asset(&estimate.fee_asset)
        {
            let decimals = fee_decimals.ok_or_else(|| {
                SdkError::Generic(format!(
                    "Orchestra reported a {} fee without its decimals",
                    estimate.fee_asset
                ))
            })?;
            let btc_usd = super::fetch_btc_usd_rate(self.fiat_service.as_ref()).await?;
            let sats = super::convert_destination_amount_to_sats(total, btc_usd, decimals)?;
            return Ok(sats.saturating_add(1));
        }
        Err(SdkError::Generic(format!(
            "Cross-chain: can't add a {} fee to a {} payment",
            estimate.fee_asset, source_asset.asset
        )))
    }

    /// Quotes once more, for [`requote_amount`], when `quote`, asked for
    /// `requested_in`, delivers too little to pass its drift check. Returns the
    /// quote to use, and the amount it was asked for when it is a new one.
    async fn requote_if_short(
        &self,
        request: QuoteRequest,
        quote: QuoteResponse,
        requested_in: u128,
        sized: &SizedDeposit,
        drift_target: u128,
        max_slippage_bps: u32,
    ) -> Result<(QuoteResponse, Option<u128>), SdkError> {
        let Some(retry_in) =
            requote_amount(&quote, requested_in, sized, drift_target, max_slippage_bps)?
        else {
            return Ok((quote, None));
        };
        let retry = self
            .quote(
                &QuoteRequest {
                    amount: retry_in.to_string(),
                    ..request
                },
                AffiliatePlan::Sdk,
            )
            .await?;
        debug!("Orchestra: re-quote response: {:?}", retry);
        verify_quote_amount_in(retry_in, parse_amount(&retry.amount_in, "amountIn")?)?;
        Ok((retry, Some(retry_in)))
    }
}

/// The deposit to quote again with when `quote`, asked for `requested_in`,
/// delivers less than its drift check allows: `requested_in` grown by the
/// shortfall at the probe's rate. `None` when `quote` passes.
///
/// `/estimate` leaves out costs a firm quote takes from its output, such as
/// the source network's gas on a receive from Ethereum or a new Tron
/// account's activation, and those are close to fixed per quote.
fn requote_amount(
    quote: &QuoteResponse,
    requested_in: u128,
    sized: &SizedDeposit,
    drift_target: u128,
    max_slippage_bps: u32,
) -> Result<Option<u128>, SdkError> {
    let delivered = parse_amount(&quote.estimated_out, "estimatedOut")?;
    if delivered >= min_acceptable_out(drift_target, max_slippage_bps) {
        return Ok(None);
    }
    // Grows `requested_in`, not the quote's unverified `amountIn` echo.
    let top_up = top_up_for_shortfall(
        sized.target.saturating_sub(delivered),
        sized.probe_in,
        sized.probe_out,
    )?;
    let retry_in = requested_in.saturating_add(top_up);
    debug!(
        "Orchestra: quote delivers {delivered} of {}, quoting again with {top_up} more in \
         (amount={retry_in})",
        sized.target
    );
    Ok(Some(retry_in))
}

/// A deposit sized from an `/estimate` probe, with the probe's delivery rate
/// kept for topping up a firm quote that comes back short.
struct SizedDeposit {
    required_in: u128,
    /// What the deposit was sized to deliver, in destination units.
    target: u128,
    probe_in: u128,
    probe_out: u128,
    /// The probe's fee, in bps of the amount it moves.
    fee_bps: u32,
}

/// Source chains Orchestra only accepts a receive from with a refund address
/// on that chain.
const RECEIVE_NEEDS_REFUND_ADDRESS: &[&str] = &["ton"];

fn needs_refund_address_to_receive(chain: &str) -> bool {
    RECEIVE_NEEDS_REFUND_ADDRESS
        .iter()
        .any(|c| c.eq_ignore_ascii_case(chain))
}

fn parse_amount(value: &str, field: &str) -> Result<u128, SdkError> {
    value
        .parse::<u128>()
        .map_err(|e| SdkError::Generic(format!("Orchestra returned invalid {field}: {e}")))
}

/// Whether Orchestra takes an affiliate fee plan on a route from
/// `source_asset` to `destination_asset`. It rejects one on a route that only
/// moves BTC (`unsupported_fee_plan`).
fn takes_fee_plan(source_asset: &str, destination_asset: &str) -> bool {
    !(source_asset.eq_ignore_ascii_case("BTC") && destination_asset.eq_ignore_ascii_case("BTC"))
}

/// Ticker and decimals of the asset a quote's fees are denominated in.
/// `(None, None)` means sats.
fn fee_denomination(quote: &QuoteResponse) -> (Option<String>, Option<u32>) {
    if quote.fee_asset.eq_ignore_ascii_case("BTC") {
        return (None, None);
    }
    (
        Some(quote.fee_asset.clone()),
        quote.fee_asset_details.as_ref().map(|d| d.decimals),
    )
}

/// The quote's `totalFeeAmount`, in `feeAsset` units.
///
/// Temporary workaround: Orchestra reports `roundingFeeAmount` in destination
/// units when a USD-stable destination has more decimals than the fee asset
/// (`bsc` at 18dp, `hypercore` at 8dp) and sums it into the total as-is. The
/// rounding fee is the sub-cent remainder of flooring `estimatedOut` to cents,
/// so a value of a cent or more that drops under a cent once rescaled is
/// treated as destination units. The total is corrected only while it is the
/// exact sum of its components with that raw value, so an upstream fix to
/// either field turns this off. Anything unexpected keeps the reported total.
fn service_fee_from_quote(
    quote: &QuoteResponse,
    destination_asset: &str,
    destination_decimals: u32,
) -> Result<u128, SdkError> {
    let total = parse_amount(&quote.total_fee_amount, "totalFeeAmount")?;
    Ok(
        rescaled_rounding_total(quote, total, destination_asset, destination_decimals)
            .unwrap_or(total),
    )
}

fn rescaled_rounding_total(
    quote: &QuoteResponse,
    total: u128,
    destination_asset: &str,
    destination_decimals: u32,
) -> Option<u128> {
    let (Some(fee_asset), Some(fee_decimals)) = fee_denomination(quote) else {
        return None;
    };
    if destination_decimals <= fee_decimals
        || !super::is_usd_stable_asset(&fee_asset)
        || !super::is_usd_stable_asset(destination_asset)
    {
        return None;
    }
    let one_cent = 10u128.checked_pow(fee_decimals.saturating_sub(2))?;
    let rounding = quote.rounding_fee_amount.as_deref()?.parse::<u128>().ok()?;
    let rescaled = super::rescale_decimals(rounding, destination_decimals, fee_decimals).ok()?;
    if rounding < one_cent || rescaled >= one_cent {
        return None;
    }
    if total_fee_components(quote, rounding)? != total {
        return None;
    }
    warn!(
        "Orchestra quote {}: roundingFeeAmount {rounding} is in destination units \
         ({destination_decimals}dp), rescaling to {rescaled} {fee_asset} ({fee_decimals}dp) \
         in totalFeeAmount {total}",
        quote.quote_id
    );
    Some(total.saturating_sub(rounding).saturating_add(rescaled))
}

/// Sum of the fee components Orchestra documents as making up
/// `totalFeeAmount`, with `rounding` in place of `roundingFeeAmount`. `None`
/// on an unparseable component or overflow.
fn total_fee_components(quote: &QuoteResponse, rounding: u128) -> Option<u128> {
    let optional = |value: &Option<String>| value.as_deref().map_or(Some(0), |v| v.parse().ok());
    [
        quote.fee_amount.parse().ok()?,
        rounding,
        optional(&quote.app_fee_amount)?,
        optional(&quote.sweep_fee_amount)?,
        optional(&quote.network_cost_amount)?,
    ]
    .into_iter()
    .try_fold(0u128, u128::checked_add)
}

/// Returns `source_amount * destination_amount / estimated_delivered`, floored
/// at `source_amount`. Errors on zero `estimated_delivered` or overflow.
fn proportional_inflation(
    source_amount: u128,
    destination_amount: u128,
    estimated_delivered: u128,
) -> Result<u128, SdkError> {
    if estimated_delivered == 0 {
        return Err(SdkError::Generic(
            "Cross-chain: ExactIn estimate returned zero delivered amount".to_string(),
        ));
    }
    let inflated = mul_div(
        source_amount,
        destination_amount,
        estimated_delivered,
        false,
    )
    .ok_or_else(|| SdkError::Generic("Cross-chain: inflation scaling overflow".to_string()))?;
    Ok(inflated.max(source_amount))
}

/// The wait before the monitor's next pass: the idle interval when the last
/// pass found no pending send and no open receive, the regular one otherwise.
/// `pending_sends` is unset when the send poll failed.
fn monitor_interval(pending_sends: Option<usize>, no_open_receives: bool) -> Duration {
    if pending_sends == Some(0) && no_open_receives {
        IDLE_MONITOR_INTERVAL
    } else {
        super::MONITOR_INTERVAL
    }
}

/// Creates orders through `create` until one delivers at least
/// `receive_sats`. The first resize is sized from the first order's fee, any
/// later one from the rate of the last order. Gives up after
/// [`MAX_LIGHTNING_RECEIVE_RESIZES`] resizes.
async fn resize_lightning_receive<F, Fut>(
    receive_sats: u64,
    mut create: F,
) -> Result<LightningReceiveOrder, SdkError>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = Result<LightningReceiveOrder, SdkError>>,
{
    let target = u128::from(receive_sats);
    let mut order = create(receive_sats).await?;
    for resize in 0..MAX_LIGHTNING_RECEIVE_RESIZES {
        if order.info.expected_received_amount >= target {
            return Ok(order);
        }
        let amount_in = if resize == 0 {
            deposit_covering_fee(
                target,
                order.info.deposit_amount,
                order.info.expected_received_amount,
                order.fee_bps,
            )
        } else {
            deposit_delivering(
                target,
                order.info.deposit_amount,
                order.info.expected_received_amount,
            )?
        };
        debug!(
            "Orchestra: onramp order for {} sats delivers {}, resizing to {amount_in} sats \
             to deliver {receive_sats}",
            order.info.deposit_amount, order.info.expected_received_amount
        );
        let amount_in = u64::try_from(amount_in).map_err(|_| {
            SdkError::InvalidInput(format!("Amount of {amount_in} sats is too large"))
        })?;
        order = create(amount_in).await?;
    }
    if order.info.expected_received_amount < target {
        return Err(SdkError::Generic(format!(
            "The provider's order for {} sats delivers {} of the requested {receive_sats} sats",
            order.info.deposit_amount, order.info.expected_received_amount
        )));
    }
    Ok(order)
}

/// The deposit that delivers `target` when the fee is the larger of a minimum
/// and `fee_bps` of the deposit, from an order for `target` that turned
/// `probe_in` into `probe_out`. Below the minimum's threshold the fee stays
/// the probe's, above it the deposit is `target` grossed up by `fee_bps`.
fn deposit_covering_fee(target: u128, probe_in: u128, probe_out: u128, fee_bps: u32) -> u128 {
    let flat = target.saturating_add(probe_in.saturating_sub(probe_out));
    let proportional = 10_000u32
        .checked_sub(fee_bps)
        .filter(|&net_bps| net_bps > 0)
        .map_or(0, |net_bps| {
            target.saturating_mul(10_000).div_ceil(u128::from(net_bps))
        });
    flat.max(proportional)
}

/// The deposit that delivers `target` at the rate of an order that turned
/// `probe_in` into `probe_out`, rounded up. Errors on a zero `probe_out` or
/// overflow.
fn deposit_delivering(target: u128, probe_in: u128, probe_out: u128) -> Result<u128, SdkError> {
    if probe_out == 0 {
        return Err(SdkError::Generic(
            "Cross-chain: the provider's order delivers nothing".to_string(),
        ));
    }
    target
        .checked_mul(probe_in)
        .map(|scaled| scaled.div_ceil(probe_out))
        .ok_or_else(|| SdkError::Generic("Cross-chain: deposit scaling overflow".to_string()))
}

/// Source units that add `shortfall` to delivery at the probe's rate, rounded
/// up. Errors on a zero `probe_out` or overflow.
fn top_up_for_shortfall(
    shortfall: u128,
    probe_in: u128,
    probe_out: u128,
) -> Result<u128, SdkError> {
    if probe_out == 0 {
        return Err(SdkError::Generic(
            "Cross-chain: ExactIn estimate returned zero delivered amount".to_string(),
        ));
    }
    mul_div(shortfall, probe_in, probe_out, true)
        .ok_or_else(|| SdkError::Generic("Cross-chain: top-up scaling overflow".to_string()))
}

/// The deposit that delivers `target`, moved from `probe`'s at `rate_in`
/// source units per `rate_out` destination units, with
/// [`PRICE_GAP_MARGIN_BPS`] of the move toward the larger deposit. Rounded
/// up. Errors on a zero `rate_out` or overflow.
fn deposit_at_rate(
    target: u128,
    probe: &SizedDeposit,
    rate_in: u128,
    rate_out: u128,
) -> Result<u128, SdkError> {
    let overflow = || SdkError::Generic("Cross-chain: deposit scaling overflow".to_string());
    let margin = |moved: u128| moved.saturating_mul(PRICE_GAP_MARGIN_BPS).div_ceil(10_000);
    if probe.probe_out >= target {
        let excess = probe.probe_out.saturating_sub(target);
        let excess_in = mul_div(excess, rate_in, rate_out, false).ok_or_else(overflow)?;
        let removed = excess_in.saturating_sub(margin(excess_in));
        Ok(probe.probe_in.saturating_sub(removed))
    } else {
        let shortfall = target.saturating_sub(probe.probe_out);
        let shortfall_in = mul_div(shortfall, rate_in, rate_out, true).ok_or_else(overflow)?;
        probe
            .probe_in
            .checked_add(shortfall_in)
            .and_then(|deposit| deposit.checked_add(margin(shortfall_in)))
            .ok_or_else(overflow)
    }
}

/// One US cent in the base units of a USD stablecoin with `decimals`.
fn one_cent(decimals: u8) -> u128 {
    10u128.saturating_pow(u32::from(decimals.saturating_sub(2)))
}

/// `a * b / c`, rounded up when `round_up`. Where `a * b` overflows, as two
/// 18-decimal amounts can, `b` and `c` drop low digits together, which keeps
/// their ratio to about one part in 10^9.
fn mul_div(a: u128, mut b: u128, mut c: u128, round_up: bool) -> Option<u128> {
    if c == 0 {
        return None;
    }
    loop {
        if let Some(product) = a.checked_mul(b) {
            return if round_up {
                Some(product.div_ceil(c))
            } else {
                product.checked_div(c)
            };
        }
        if b < 10_000_000_000 || c < 10_000_000_000 {
            return None;
        }
        b /= 10;
        c /= 10;
    }
}

/// `estimate.fee_amount` in `source_decimals` units, or 0 when the fee is not
/// in the source asset. A matching ticker can still differ in chain and
/// precision (USDC on Solana at 6dp against a BSC USDC source at 18dp).
fn base_fee_pad(
    estimate: &EstimateResponse,
    source_asset: &str,
    source_decimals: u32,
) -> Result<u128, SdkError> {
    if !estimate.fee_asset.eq_ignore_ascii_case(source_asset) {
        return Ok(0);
    }
    let fee_amount = parse_amount(&estimate.fee_amount, "feeAmount")?;
    match &estimate.fee_asset_details {
        Some(details) => super::rescale_decimals(fee_amount, details.decimals, source_decimals),
        None => Ok(fee_amount),
    }
}

/// Adds `reported_pad` to `scaled`, capping the pad at `scaled` so a bogus
/// estimate response can grow the deposit by at most 2x. Returns the padded
/// result and the actually applied pad (less than `reported_pad` when the
/// cap fired).
fn pad_required_in(scaled: u128, reported_pad: u128) -> (u128, u128) {
    let applied = reported_pad.min(scaled);
    (scaled.saturating_add(applied), applied)
}

/// Whether an Orchestra error on the receive-side `/submit` probe is the
/// expected "no deposit yet" shape: a 4xx that isn't about credentials or
/// rate limiting. Anything else (401, 403, 429, 5xx, transport failure) is a
/// provider or configuration issue worth logging louder, not a quote still
/// waiting on its deposit.
fn is_expected_no_deposit_error(err: &FlashnetError) -> bool {
    let code = match err {
        FlashnetError::Network { code: Some(c), .. }
        | FlashnetError::InvalidRequest { code: c, .. } => *c,
        _ => return false,
    };
    code < 500 && !matches!(code, 401 | 403 | 429)
}

/// Reads `/status` for a funded receive row: by order id with the token
/// `/submit` issued, otherwise by quote id with the token `/quote` issued.
async fn fetch_receive_status(
    client: &OrchestraClient,
    data: &OrchestraSwapData,
    order_id: &str,
) -> Result<StatusResponse, FlashnetError> {
    match (&data.read_token, &data.quote_read_token) {
        (None, Some(quote_token)) => client.status_by_quote_id(&data.quote_id, quote_token).await,
        (order_token, _) => client.status_by_id(order_id, order_token.as_deref()).await,
    }
}

/// Whether a failed quote submit is transient: a transport failure, an
/// aborted request (408), a server error, a submit Orchestra is still running
/// under the same key, or a route the provider expects back shortly.
fn is_retryable_submit_error(err: &FlashnetError) -> bool {
    match err {
        FlashnetError::Network { code: None, .. } | FlashnetError::RequestInProgress { .. } => true,
        FlashnetError::Network {
            code: Some(code), ..
        } => *code == 408 || *code >= 500,
        FlashnetError::RouteUnavailable { temporary, .. } => *temporary,
        _ => false,
    }
}

/// Whether Orchestra refused a request for exceeding the client's rate limit.
fn is_rate_limited(err: &FlashnetError) -> bool {
    matches!(
        err,
        FlashnetError::Network {
            code: Some(429),
            ..
        }
    )
}

/// Whether a `/status?quoteId=` error is the 404 "Order not found" Orchestra
/// answers for a quote whose deposit it has not picked up. Any other 404 is a
/// misrouted request, not a quote waiting on its deposit.
fn is_quote_not_ordered_error(err: &FlashnetError) -> bool {
    let (FlashnetError::Network {
        code: Some(404),
        reason,
    }
    | FlashnetError::InvalidRequest { code: 404, reason }) = err
    else {
        return false;
    };
    reason.to_ascii_lowercase().contains("order not found")
}

/// The `(row, data, order_id)` a funded receive row is polled with.
type ReceiveOrderHandle = (crate::StoredCrossChainSwap, OrchestraSwapData, String);

/// Outcome of looking a receive quote up on `/status?quoteId=`.
enum QuoteStatusProbe {
    /// Orchestra has the deposit. The order handle is persisted, and the
    /// status that found it is kept.
    Ordered(ReceiveOrderHandle, Box<StatusResponse>),
    /// No order behind the quote yet, or a transient failure.
    NotYet,
    /// The quote's read token was refused. The row is returned unchanged.
    TokenRejected(crate::StoredCrossChainSwap, OrchestraSwapData),
}

/// Outcome of a receive-side `/submit` probe.
enum SubmitProbe {
    /// Orchestra has the deposit. The order handle is persisted.
    Funded(Box<ReceiveOrderHandle>),
    /// No deposit yet, or a failure other than throttling.
    NotYet,
    /// Orchestra answered 429.
    Throttled,
}

/// The receive rows a pass polls, and whether they are there because an
/// inbound payment fulfilled their invoice. A `paid_invoice` that belongs to
/// an open row narrows the pass to that row. Otherwise every row is polled.
fn select_receive_rows(
    active: Vec<(crate::StoredCrossChainSwap, OrchestraSwapData)>,
    paid_invoice: Option<&str>,
) -> (Vec<(crate::StoredCrossChainSwap, OrchestraSwapData)>, bool) {
    let Some(invoice) = paid_invoice else {
        return (active, false);
    };
    let (paid, unpaid): (Vec<_>, Vec<_>) = active
        .into_iter()
        .partition(|(_, data)| data.spark_invoice.as_deref() == Some(invoice));
    if paid.is_empty() {
        (unpaid, false)
    } else {
        (paid, true)
    }
}

/// Order in which a pass visits receive rows, lowest first: live quotes,
/// then rows never checked by this process, then the longest since their last
/// check, with ties going to the newest quote. Under a `/submit` limit the
/// rows a pass could not reach move to the front of the next one.
fn receive_poll_priority(
    data: &OrchestraSwapData,
    probe_clock: &HashMap<String, u64>,
    now: u64,
) -> (bool, Option<u64>, std::cmp::Reverse<u64>) {
    (
        now >= data.expires_at,
        probe_clock.get(&data.quote_id).copied(),
        std::cmp::Reverse(data.expires_at),
    )
}

/// The `/onramp` request for a Lightning payment of `amount_sats` delivered to
/// `spark_invoice`, refunded to `refund_address` if the order fails before
/// delivery. Carries the partner tag but no affiliate ids, which Orchestra
/// refuses on this route since it cannot settle fees on it.
fn lightning_receive_request(
    amount_sats: u64,
    spark_invoice: String,
    refund_address: Option<&str>,
    tag: Option<String>,
) -> OnrampRequest {
    OnrampRequest {
        destination_chain: SOURCE_CHAIN_SPARK.to_string(),
        destination_asset: BTC_ASSET.to_string(),
        recipient_address: spark_invoice,
        amount: amount_sats.to_string(),
        amount_mode: Some(AmountMode::ExactIn),
        refund_address: refund_address.map(str::to_string),
        tag,
        affiliate_ids: Vec::new(),
    }
}

/// The receive row to persist and the details to report for an onramp order.
/// The row holds the order id and read token from the start. Rejects an order
/// whose `amountIn` is not the requested `amount_sats`, a provider fault.
fn lightning_receive_from_order(
    order: OnrampResponse,
    amount_sats: u64,
    recipient_address: String,
    spark_invoice: String,
) -> Result<(OrchestraSwapData, CrossChainReceiveInfo), SdkError> {
    let OnrampResponse {
        order_id, quote, ..
    } = order;
    let deposit_amount = parse_amount(&quote.amount_in, "amountIn")?;
    verify_quote_amount_in(u128::from(amount_sats), deposit_amount).map_err(|_| {
        SdkError::Generic(format!(
            "The provider's order is for {deposit_amount} sats, not the requested {amount_sats}"
        ))
    })?;
    let expected_received_amount = parse_amount(&quote.estimated_out, "estimatedOut")?;
    let service_fee_amount = parse_amount(&quote.total_fee_amount, "totalFeeAmount")?;
    let (service_fee_asset, service_fee_asset_decimals) = fee_denomination(&quote);
    let expires_at = parse_rfc3339_to_unix_seconds(&quote.expires_at)?;
    let data = OrchestraSwapData {
        quote_id: quote.quote_id,
        order_id: Some(order_id),
        read_token: quote.read_token.map(|t| t.0),
        quote_read_token: None,
        recipient_address,
        spark_invoice: Some(spark_invoice),
        paid: false,
        source_chain: SOURCE_CHAIN_LIGHTNING.to_string(),
        source_asset: BTC_ASSET.to_string(),
        source_chain_id: None,
        source_contract_address: None,
        source_decimals: BTC_DECIMALS,
        destination_chain: SOURCE_CHAIN_SPARK.to_string(),
        destination_asset: BTC_ASSET.to_string(),
        destination_decimals: BTC_DECIMALS,
        token_identifier: None,
        amount_in: quote.amount_in,
        expected_amount_out: expected_received_amount.to_string(),
        fee_amount: Some(service_fee_amount.to_string()),
        fee_asset: Some(quote.fee_asset),
        fee_asset_decimals: service_fee_asset_decimals,
        expires_at,
        failure: None,
    };
    let info = CrossChainReceiveInfo {
        quote_id: data.quote_id.clone(),
        deposit_address: quote.deposit_address,
        deposit_amount,
        expected_received_amount,
        destination_asset: BTC_ASSET.to_string(),
        token_identifier: None,
        service_fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        expires_at,
    };
    Ok((data, info))
}

/// Whether a receive row is funded over Lightning. Such a row carries its
/// order from creation, whether or not the invoice is ever paid.
fn is_lightning_funded(data: &OrchestraSwapData) -> bool {
    data.source_chain
        .eq_ignore_ascii_case(SOURCE_CHAIN_LIGHTNING)
}

/// Whether a row is a Lightning-funded order nobody has paid. Until the
/// payment comes in, which links it to the row and marks it paid, the order
/// is only looked up on the probe clock. `invoice_paid` says the payment just
/// came in.
fn is_awaiting_lightning_payment(data: &OrchestraSwapData, invoice_paid: bool) -> bool {
    is_lightning_funded(data) && !data.paid && !invoice_paid
}

/// Whether nothing has been paid into a receive row yet: a quote with no
/// order, or a Lightning-funded order nobody has paid.
fn is_unfunded(data: &OrchestraSwapData) -> bool {
    data.order_id.is_none() || (is_lightning_funded(data) && !data.paid)
}

/// Whether an unfunded row is due its last check. A quote with no order waits
/// a grace window past expiry for a late deposit. A Lightning order can't be
/// paid after its expiry, so it waits only as long as a payment made before
/// then can take to settle.
fn is_unfunded_recheck_due(data: &OrchestraSwapData, now: u64) -> bool {
    let wait = if is_lightning_funded(data) {
        LIGHTNING_RECHECK_SECS
    } else {
        RECEIVE_GRACE_SECS
    };
    now >= data.expires_at.saturating_add(wait)
}

/// What the monitor does with a row still unfunded once its recheck is due.
enum UnfundedRow {
    Close,
    /// Keep it open, and look again on a later pass.
    Keep,
    /// A Lightning order that took the payment, recorded paid, and its status.
    Paid(Box<(OrchestraSwapData, StatusResponse)>),
}

/// Whether a Lightning-funded order's status shows it took the payment.
/// Before that it is processing, and an order never paid expires or closes
/// unfulfilled.
fn took_lightning_payment(status: OrderStatus) -> bool {
    !matches!(
        status,
        OrderStatus::Processing | OrderStatus::Expired | OrderStatus::Unfulfilled
    )
}

/// Whether a paid Lightning-funded order is still processing, has expired or
/// closed unfulfilled, a grace window after its expiry. A payment made before
/// expiry settles well within the window, so such an order will not complete.
fn is_abandoned_lightning_order(data: &OrchestraSwapData, status: OrderStatus, now: u64) -> bool {
    is_lightning_funded(data)
        && !took_lightning_payment(status)
        && now >= data.expires_at.saturating_add(RECEIVE_GRACE_SECS)
}

/// Closes an abandoned Lightning row. Its order never took the payment, so a
/// row recorded paid in error is put back to unpaid. The closed row stays in
/// storage and syncs, so it must not record a payment that never happened.
async fn close_unpaid_lightning_row(
    swap_storage: &OrchestraStorageAdapter,
    row: crate::StoredCrossChainSwap,
    data: OrchestraSwapData,
) -> Result<(), SdkError> {
    let data = OrchestraSwapData {
        paid: false,
        ..data
    };
    swap_storage.close_with(row, &data).await
}

/// Errors if `quoted_amount_in` differs from `requested_source_amount` by
/// more than [`QUOTE_AMOUNT_IN_TOLERANCE_BPS`].
fn verify_quote_amount_in(
    requested_source_amount: u128,
    quoted_amount_in: u128,
) -> Result<(), SdkError> {
    let tolerance = requested_source_amount
        .saturating_mul(u128::from(QUOTE_AMOUNT_IN_TOLERANCE_BPS))
        / 10_000u128;
    let low = requested_source_amount.saturating_sub(tolerance);
    let high = requested_source_amount.saturating_add(tolerance);
    if quoted_amount_in < low || quoted_amount_in > high {
        return Err(SdkError::InvalidInput(format!(
            "Cross-chain quote amountIn out of range: requested {requested_source_amount}, \
             got {quoted_amount_in} (tolerance {QUOTE_AMOUNT_IN_TOLERANCE_BPS} bps). \
             Please re-prepare."
        )));
    }
    Ok(())
}

/// `destination_amount * (1 − max_slippage_bps / 10000)`: the least delivery
/// [`verify_quote_not_drifted`] accepts.
fn min_acceptable_out(destination_amount: u128, max_slippage_bps: u32) -> u128 {
    destination_amount.saturating_mul(u128::from(10_000u32.saturating_sub(max_slippage_bps)))
        / 10_000u128
}

/// Errors if `quoted_estimated_out` falls below [`min_acceptable_out`].
fn verify_quote_not_drifted(
    destination_amount: u128,
    quoted_estimated_out: u128,
    max_slippage_bps: u32,
) -> Result<(), SdkError> {
    let min_acceptable = min_acceptable_out(destination_amount, max_slippage_bps);
    if quoted_estimated_out < min_acceptable {
        let drift_bps = destination_amount
            .saturating_sub(quoted_estimated_out)
            .saturating_mul(10_000)
            .checked_div(destination_amount)
            .unwrap_or(0);
        warn!(
            "Cross-chain quote drift: target={destination_amount} \
             delivered={quoted_estimated_out} min_acceptable={min_acceptable} \
             drift_bps={drift_bps} slippage_budget_bps={max_slippage_bps}"
        );
        return Err(SdkError::InvalidInput(format!(
            "Cross-chain quote rate drift: expected destination amount {destination_amount}, \
             got {quoted_estimated_out} (drift {drift_bps} bps > slippage budget \
             {max_slippage_bps} bps). Retry with a larger `target_overpay_bps` or send a \
             bigger amount."
        )));
    }
    Ok(())
}

/// Fill in the bounds on an amount rejection from what the route publishes for
/// the asset the payment moves. Leaves every other error untouched.
fn attach_route_limits(
    error: SdkError,
    route: &CrossChainRoutePair,
    asset: &SparkAsset,
) -> SdkError {
    attach_limits(error, route.limits_for(asset))
}

/// Fill in the bounds on an amount rejection from `limits`. Leaves every other
/// error untouched.
fn attach_limits(error: SdkError, limits: Option<&CrossChainRouteLimits>) -> SdkError {
    let SdkError::CrossChainAmountOutOfRange {
        reason, too_small, ..
    } = error
    else {
        return error;
    };
    let (bound_amount, bound_usd_cents) = match (limits, too_small) {
        (Some(l), true) => (l.min_amount, l.min_usd_cents),
        (Some(l), false) => (l.max_amount, l.max_usd_cents),
        (None, _) => (None, None),
    };
    SdkError::cross_chain_amount_out_of_range(reason, too_small, bound_amount, bound_usd_cents)
}

/// Narrow an Orchestra [`RouteLimits`] to the bounds the SDK surfaces.
///
/// Orchestra denominates a bound either in the request leg's base units or in
/// USD cents, and publishes whichever it can compute; an unparseable value is
/// dropped rather than failing route discovery. Returns `None` when nothing
/// usable survives.
pub(crate) fn to_route_limits(limits: &RouteLimits) -> Option<CrossChainRouteLimits> {
    let request_amount = limits
        .exact_in
        .as_ref()
        .filter(|mode| mode.supported)
        .and_then(|mode| mode.request_amount.as_ref());

    let min_amount = request_amount.and_then(|r| r.min_amount_smallest.as_ref()?.parse().ok());
    let max_amount = request_amount.and_then(|r| r.max_amount_smallest.as_ref()?.parse().ok());
    // The per-mode USD band is the route-level notional band restated against
    // the request leg; fall back to the route level when the mode omits it.
    let min_usd_cents = request_amount
        .and_then(|r| r.min_usd_cents.as_ref()?.parse().ok())
        .or_else(|| {
            limits
                .order_notional_usd
                .as_ref()?
                .min_cents
                .as_ref()?
                .parse()
                .ok()
        });
    let max_usd_cents = request_amount
        .and_then(|r| r.max_usd_cents.as_ref()?.parse().ok())
        .or_else(|| {
            limits
                .order_notional_usd
                .as_ref()?
                .max_cents
                .as_ref()?
                .parse()
                .ok()
        });

    if min_amount.is_none()
        && max_amount.is_none()
        && min_usd_cents.is_none()
        && max_usd_cents.is_none()
    {
        return None;
    }
    Some(CrossChainRouteLimits {
        min_amount,
        max_amount,
        min_usd_cents,
        max_usd_cents,
    })
}

/// Borrows just the route shape out of a limits-bearing route list, for the
/// helpers that match on shape alone.
fn spark_routes(routes: &[RouteWithLimits]) -> impl Iterator<Item = &Route> {
    routes.iter().map(|r| &r.route)
}

/// Finds the Spark-side wire symbol and decimals for a route matching
/// `(external_pair, spark_asset)`. `is_send` picks direction: Spark is the
/// source on send, the destination on receive. Returns `None` if no route
/// matches.
fn find_spark_side<'a>(
    routes: impl IntoIterator<Item = &'a Route>,
    external_pair: &CrossChainRoutePair,
    spark_asset: &SparkAsset,
    is_send: bool,
) -> Option<ResolvedSparkAsset> {
    routes
        .into_iter()
        .find(|r| {
            let (external, spark) = if is_send {
                (&r.destination, &r.source)
            } else {
                (&r.source, &r.destination)
            };
            external.chain == external_pair.chain
                && external.asset == external_pair.asset
                && external.contract_address == external_pair.contract_address
                && match spark_asset {
                    SparkAsset::Bitcoin => spark.asset.eq_ignore_ascii_case("BTC"),
                    SparkAsset::Token { token_identifier } => {
                        spark.contract_address.as_deref() == Some(token_identifier.as_str())
                    }
                }
        })
        .map(|r| {
            let spark = if is_send { &r.source } else { &r.destination };
            ResolvedSparkAsset {
                asset: spark.asset.clone(),
                decimals: spark.decimals,
            }
        })
}

/// Finds the Orchestra source asset for an outbound (Spark → external)
/// route. Thin wrapper over [`find_spark_side`] in the send direction.
/// `token_identifier == None` means BTC source. Otherwise the Spark token
/// id (bech32m).
fn find_source_asset<'a>(
    routes: impl IntoIterator<Item = &'a Route>,
    dest: &CrossChainRoutePair,
    token_identifier: Option<&str>,
) -> Option<ResolvedSparkAsset> {
    let spark = match token_identifier {
        None => SparkAsset::Bitcoin,
        Some(tid) => SparkAsset::Token {
            token_identifier: tid.to_string(),
        },
    };
    find_spark_side(routes, dest, &spark, true)
}

/// Test-only projection of [`find_spark_side`] to just the destination
/// asset symbol.
#[cfg(test)]
fn find_destination_asset_symbol<'a>(
    routes: impl IntoIterator<Item = &'a Route>,
    pair: &CrossChainRoutePair,
    destination: &SparkAsset,
) -> Option<String> {
    find_spark_side(routes, pair, destination, false).map(|r| r.asset)
}

#[macros::async_trait]
#[allow(clippy::too_many_lines)]
impl CrossChainService for OrchestraQuoter {
    async fn get_routes(
        &self,
        filter: &CrossChainRouteFilter,
    ) -> Result<Vec<CrossChainRoutePair>, SdkError> {
        let (delivery_method, is_send, contract_filter, family_filter): (
            Option<DeliveryMethod>,
            bool,
            Option<&str>,
            Option<CrossChainAddressFamily>,
        ) = match filter {
            CrossChainRouteFilter::Send {
                address_details,
                delivery_method,
            } => (
                *delivery_method,
                true,
                address_details.contract_address.as_deref(),
                Some(address_details.address_family.into()),
            ),
            CrossChainRouteFilter::PaymentLink { address_details } => (
                Some(DeliveryMethod::Lightning),
                true,
                address_details.contract_address.as_deref(),
                Some(address_details.address_family.into()),
            ),
            CrossChainRouteFilter::Receive {
                contract_address,
                delivery_method,
            } => (*delivery_method, false, contract_address.as_deref(), None),
        };
        // The local rail is the source on send and the destination on receive.
        let local_chain = match delivery_method {
            None | Some(DeliveryMethod::Spark) => SOURCE_CHAIN_SPARK,
            Some(DeliveryMethod::Lightning) => SOURCE_CHAIN_LIGHTNING,
            Some(DeliveryMethod::Bitcoin) => return Ok(Vec::new()),
        };

        let routes = self.client.filter_routes(local_chain, is_send).await?;
        let mut pairs = dedupe_routes(&routes, is_send, family_filter, contract_filter);
        if !is_send {
            pairs.retain(|pair| !needs_refund_address_to_receive(&pair.chain));
        }
        Ok(pairs)
    }

    async fn prepare_send(
        &self,
        recipient_address: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        delivery_method: Option<DeliveryMethod>,
        source_token_identifier: Option<String>,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        self.quote_send(
            recipient_address,
            route,
            amount,
            delivery_method.unwrap_or(DeliveryMethod::Spark),
            source_token_identifier,
            max_slippage_bps,
            fee_mode,
            None,
        )
        .await
    }

    async fn prepare_receive(
        &self,
        route: &CrossChainRoutePair,
        recipient_address: &str,
        amount: u128,
        max_slippage_bps: u32,
        destination: &SparkAsset,
        fee_mode: CrossChainFeeMode,
        target_overpay_bps: u32,
        delivery_method: DeliveryMethod,
        refund_address: Option<&str>,
    ) -> Result<CrossChainReceivePrepared, SdkError> {
        self.quote_receive(
            route,
            recipient_address,
            amount,
            max_slippage_bps,
            destination,
            fee_mode,
            target_overpay_bps,
            delivery_method,
            refund_address,
        )
        .await
        .map(|quote| quote.prepared)
    }

    async fn send(
        &self,
        _prepared: &CrossChainSendPrepared,
        _idempotency_key: Option<String>,
    ) -> Result<crate::Payment, SdkError> {
        Err(SdkError::Generic(
            "Sending a cross-chain payment requires a connected wallet".to_string(),
        ))
    }
}

/// What a send moves: its source, and the amount the payer pays for it.
struct SendAmounts {
    source_chain: &'static str,
    source_asset: ResolvedSparkAsset,
    /// The asset whose published bounds enrich an amount rejection.
    moved_asset: SparkAsset,
    source_amount: u128,
    /// The estimate `source_amount` is sized from, when fees are excluded.
    /// Its `target` is the delivery `source_amount` pays for.
    sized: Option<SizedDeposit>,
}

impl SendAmounts {
    /// Fills in the route's bounds on an amount rejection, which Orchestra
    /// leaves out.
    fn with_limits(&self, error: SdkError, route: &CrossChainRoutePair) -> SdkError {
        attach_route_limits(error, route, &self.moved_asset)
    }
}

/// An `/onramp` order prepared as a send. Its `quote_read_token` is the
/// order's read token, which reads the order by `order_id`.
pub(crate) struct OnrampSendPrepared {
    pub(crate) order_id: String,
    pub(crate) prepared: CrossChainSendPrepared,
}

impl OrchestraQuoter {
    /// Quotes a send to `recipient_address` funded over `delivery_method`. A
    /// payer funding over Lightning or on-chain is refunded to
    /// `refund_address` if the order fails before the swap.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn quote_send(
        &self,
        recipient_address: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        delivery_method: DeliveryMethod,
        source_token_identifier: Option<String>,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
        refund_address: Option<&str>,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        let mut amounts = self
            .send_amounts(
                route,
                amount,
                delivery_method,
                source_token_identifier.as_deref(),
                fee_mode,
            )
            .await?;

        let request = QuoteRequest {
            source_chain: amounts.source_chain.to_string(),
            source_asset: amounts.source_asset.asset.clone(),
            destination_chain: route.chain.clone(),
            destination_asset: route.asset.clone(),
            amount: amounts.source_amount.to_string(),
            recipient_address: recipient_address.to_string(),
            amount_mode: Some(AmountMode::ExactIn),
            refund_address: refund_address.map(str::to_string),
            slippage_bps: Some(max_slippage_bps),
            zeroconf_enabled: None,
            app_fees: Vec::new(),
            affiliate_ids: Vec::new(),
            affiliate_error_mode: None,
            tag: None,
        };

        debug!(
            "Orchestra: requesting quote: {}/{} -> {}/{} amount={}",
            request.source_chain,
            request.source_asset,
            request.destination_chain,
            request.destination_asset,
            request.amount
        );
        let quote: QuoteResponse = self
            .quote(&request, AffiliatePlan::Sdk)
            .await
            .map_err(|e| amounts.with_limits(SdkError::from(e), route))?;
        debug!("Orchestra: quote response: {:?}", quote);
        let quote = match &amounts.sized {
            Some(sized) => {
                let (quote, requoted_in) = self
                    .requote_if_short(
                        request,
                        quote,
                        amounts.source_amount,
                        sized,
                        sized.target,
                        max_slippage_bps,
                    )
                    .await
                    .map_err(|e| amounts.with_limits(e, route))?;
                if let Some(requoted_in) = requoted_in {
                    amounts.source_amount = requoted_in;
                }
                quote
            }
            None => quote,
        };

        self.send_prepared(
            quote,
            route,
            &amounts,
            max_slippage_bps,
            fee_mode,
            recipient_address,
            source_token_identifier,
        )
        .await
    }

    /// Works out what the payer pays to send `amount` over `route` from
    /// `delivery_method`, checking that Orchestra offers the route. Fees
    /// included, the payer pays `amount`. Fees excluded, `amount` is converted
    /// to the destination asset and the payer pays what delivers it.
    async fn send_amounts(
        &self,
        route: &CrossChainRoutePair,
        amount: u128,
        delivery_method: DeliveryMethod,
        source_token_identifier: Option<&str>,
        fee_mode: CrossChainFeeMode,
    ) -> Result<SendAmounts, SdkError> {
        // `spark` matches BTC or the token; `lightning`/`bitcoin` match the
        // externally funded BTC route.
        super::ensure_route_delivers_over(route, delivery_method)?;
        let source_chain = delivery_method_to_wire(delivery_method);
        let source_asset = self
            .resolve_source_asset(route, source_chain, source_token_identifier)
            .await?;
        let moved_asset = match source_token_identifier {
            Some(token_identifier) => SparkAsset::Token {
                token_identifier: token_identifier.to_string(),
            },
            None => SparkAsset::Bitcoin,
        };
        let mut amounts = SendAmounts {
            source_chain,
            source_asset,
            moved_asset,
            source_amount: amount,
            sized: None,
        };
        if fee_mode == CrossChainFeeMode::FeesExcluded {
            let sized = if super::is_usd_stable_asset(&route.asset) {
                let destination_amount = self
                    .compute_target_destination_amount(&amounts.source_asset, route, amount)
                    .await?;
                self.estimate_stable_send(
                    source_chain,
                    &amounts.source_asset.asset,
                    route,
                    amount,
                    destination_amount,
                )
                .await
            } else {
                self.estimate_fees_on_top(source_chain, &amounts.source_asset, route, amount)
                    .await
            }
            .map_err(|e| amounts.with_limits(e, route))?;
            amounts.source_amount = sized.required_in;
            amounts.sized = Some(sized);
        }
        Ok(amounts)
    }

    /// The send `quote` prices for `amounts`. Errors if the quote charges a
    /// different amount, or delivers less than `max_slippage_bps` allows.
    #[allow(clippy::too_many_arguments)]
    async fn send_prepared(
        &self,
        quote: QuoteResponse,
        route: &CrossChainRoutePair,
        amounts: &SendAmounts,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
        recipient_address: &str,
        source_token_identifier: Option<String>,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        let amount_in = parse_amount(&quote.amount_in, "amountIn")?;
        let estimated_out = parse_amount(&quote.estimated_out, "estimatedOut")?;
        let mut service_fee_amount =
            service_fee_from_quote(&quote, &route.asset, u32::from(route.decimals))?;
        let (service_fee_asset, service_fee_asset_decimals) = fee_denomination(&quote);
        if service_fee_asset.is_none()
            && amounts
                .source_asset
                .asset
                .eq_ignore_ascii_case(&route.asset)
        {
            // A fee in sats on a route that only moves BTC. `totalFeeAmount`
            // leaves out costs taken from the delivery, such as the reserve
            // for an on-chain Bitcoin exit.
            service_fee_amount = service_fee_amount.max(amount_in.saturating_sub(estimated_out));
        }

        verify_quote_amount_in(amounts.source_amount, amount_in)?;
        if let Some(sized) = &amounts.sized {
            verify_quote_not_drifted(sized.target, estimated_out, max_slippage_bps)?;
        }

        // `amount_in` expressed in destination-asset units, via the same
        // path as `target_dest`. `fee_amount` is the gap to `estimated_out`.
        // The SDK has no price for any other destination, so there
        // `asset_amount_in` is the delivery and `fee_amount` is 0.
        let (asset_amount_in, fee_amount) = if super::is_usd_stable_asset(&route.asset) {
            let asset_amount_in = self
                .compute_target_destination_amount(&amounts.source_asset, route, amount_in)
                .await?;
            (
                asset_amount_in,
                asset_amount_in.saturating_sub(estimated_out),
            )
        } else {
            (estimated_out, 0)
        };

        let quote_read_token = quote.read_token.map(|t| t.0);
        let provider_context = CrossChainProviderContext::Orchestra {
            quote_id: quote.quote_id,
            deposit_address: quote.deposit_address,
            deposit_amount: amount_in,
        };

        Ok(CrossChainSendPrepared {
            amount_in,
            asset_amount_in,
            estimated_out,
            fee_amount,
            service_fee_amount,
            service_fee_asset,
            service_fee_asset_decimals,
            // Source-side Spark transfer fee is 0 today.
            source_transfer_fee_sats: 0,
            fee_mode,
            expires_at: quote.expires_at,
            pair: route.clone(),
            recipient_address: recipient_address.to_string(),
            token_identifier: source_token_identifier,
            provider_context,
            quote_read_token,
        })
    }

    /// Prepares a payment to `recipient_address` that the payer funds over
    /// Lightning, as an `/onramp` order.
    ///
    /// Orchestra applies 1000 bps of slippage to onramp orders whatever is
    /// asked, so `max_slippage_bps` only bounds how far the order's estimate
    /// may fall short of the target, which only fees excluded sets. A failure
    /// before the swap is refunded to `refund_address`, a Lightning address.
    pub(crate) async fn prepare_onramp_send(
        &self,
        recipient_address: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
        refund_address: Option<&str>,
    ) -> Result<OnrampSendPrepared, SdkError> {
        let mut amounts = self
            .send_amounts(route, amount, DeliveryMethod::Lightning, None, fee_mode)
            .await?;
        // No `slippageBps`: Orchestra applies 1000 bps to onramp orders
        // whatever is asked.
        let request = OnrampRequest {
            destination_chain: route.chain.clone(),
            destination_asset: route.asset.clone(),
            recipient_address: recipient_address.to_string(),
            amount: amounts.source_amount.to_string(),
            amount_mode: Some(AmountMode::ExactIn),
            refund_address: refund_address.map(str::to_string),
            tag: self.attribution.tag(),
            affiliate_ids: Vec::new(),
        };
        let mut order = self.create_onramp_order(&request, route, &amounts).await?;
        if let Some(sized) = &amounts.sized
            && let Some(retry_in) = requote_amount(
                &order.quote,
                amounts.source_amount,
                sized,
                sized.target,
                max_slippage_bps,
            )?
        {
            // The short order expires unpaid.
            info!(
                "Orchestra: replacing onramp order {} short of its target",
                order.order_id
            );
            let retry = OnrampRequest {
                amount: retry_in.to_string(),
                ..request
            };
            order = self.create_onramp_order(&retry, route, &amounts).await?;
            amounts.source_amount = retry_in;
        }
        let prepared = self
            .send_prepared(
                order.quote,
                route,
                &amounts,
                max_slippage_bps,
                fee_mode,
                recipient_address,
                None,
            )
            .await?;
        Ok(OnrampSendPrepared {
            order_id: order.order_id,
            prepared,
        })
    }

    /// Creates the onramp order `request` asks for. Errors if Orchestra holds
    /// it for review or drops its refund address.
    async fn create_onramp_order(
        &self,
        request: &OnrampRequest,
        route: &CrossChainRoutePair,
        amounts: &SendAmounts,
    ) -> Result<OnrampResponse, SdkError> {
        debug!(
            "Orchestra: creating onramp order: lightning/BTC -> {}/{} amount={}",
            request.destination_chain, request.destination_asset, request.amount
        );
        // A retry changes the body, so it needs its own idempotency key.
        let outcome = if takes_fee_plan("BTC", &route.asset) {
            self.attribution
                .run(AffiliatePlan::Sdk, |affiliate_ids| {
                    self.client.onramp(
                        OnrampRequest {
                            affiliate_ids,
                            ..request.clone()
                        },
                        uuid::Uuid::new_v4().to_string(),
                    )
                })
                .await
        } else {
            self.client
                .onramp(request.clone(), uuid::Uuid::new_v4().to_string())
                .await
        }
        .map_err(|e| amounts.with_limits(SdkError::from(e), route))?;
        let order = match outcome {
            OnrampOutcome::Created(order) => *order,
            OnrampOutcome::HeldForReview { order_id, status } => {
                info!("Orchestra: onramp order {order_id} held for review ({status})");
                return Err(SdkError::Generic(
                    "The provider is reviewing this payment and has no invoice to pay yet"
                        .to_string(),
                ));
            }
        };
        debug!("Orchestra: onramp order response: {order:?}");
        if !order.ignored_fields.is_empty() {
            warn!(
                "Orchestra: onramp order {} ignored fields {:?}",
                order.order_id, order.ignored_fields
            );
        }
        // The order exists and expires unpaid.
        if order.ignored_fields.iter().any(|f| f == "refundAddress") {
            return Err(SdkError::InvalidInput(
                "The provider can't refund to this refund address".to_string(),
            ));
        }
        Ok(order)
    }
}

/// A receive quote plus the raw quote fields a tracked receive persists.
pub(crate) struct OrchestraReceiveQuote {
    pub(crate) prepared: CrossChainReceivePrepared,
    amount_in: String,
    fee_asset: String,
    destination_chain: String,
    destination_decimals: u32,
}

/// What a deposit quote delivers, in Orchestra's wire terms.
pub(crate) struct DepositDestination {
    pub(crate) chain: String,
    pub(crate) asset: String,
    pub(crate) decimals: u32,
    /// The Spark token delivered, when the destination is one.
    pub(crate) token_identifier: Option<String>,
}

impl OrchestraQuoter {
    /// Quotes a receive that delivers to `recipient_address` as given, with
    /// nothing created or persisted. See
    /// [`CrossChainService::prepare_receive`] for the arguments.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn quote_receive(
        &self,
        route: &CrossChainRoutePair,
        recipient_address: &str,
        amount: u128,
        max_slippage_bps: u32,
        destination: &SparkAsset,
        fee_mode: CrossChainFeeMode,
        target_overpay_bps: u32,
        delivery_method: DeliveryMethod,
        refund_address: Option<&str>,
    ) -> Result<OrchestraReceiveQuote, SdkError> {
        match delivery_method {
            DeliveryMethod::Spark => {}
            DeliveryMethod::Lightning if matches!(destination, SparkAsset::Bitcoin) => {}
            DeliveryMethod::Lightning => {
                return Err(SdkError::InvalidInput(
                    "A cross-chain receive over Lightning can only deliver Bitcoin".to_string(),
                ));
            }
            DeliveryMethod::Bitcoin => {
                return Err(SdkError::InvalidInput(
                    "Cross-chain receive does not support on-chain Bitcoin delivery".to_string(),
                ));
            }
        }
        let destination_chain = delivery_method_to_wire(delivery_method);

        // Resolve the destination's Spark-side wire symbol (e.g. "BTC",
        // "USDB") and decimals from the matching raw route. Route-level
        // validation of `destination` against `route.accepted_assets` is
        // the caller's responsibility.
        let raw_routes = self.client.filter_routes(destination_chain, false).await?;
        let resolved_destination =
            find_spark_side(spark_routes(&raw_routes), route, destination, false).ok_or_else(
                || {
                    SdkError::Generic(format!(
                        "Orchestra route {}/{} has no entry matching destination {:?}",
                        route.chain, route.asset, destination
                    ))
                },
            )?;
        let destination_asset_symbol = resolved_destination.asset;
        let destination_decimals = u32::from(resolved_destination.decimals);
        let destination_token_identifier = match destination {
            SparkAsset::Bitcoin => None,
            SparkAsset::Token { token_identifier } => Some(token_identifier.clone()),
        };
        // The dispatcher (`convert_receive_amount_to_provider_units`) hardcodes
        // the destination-token rescale target at 6dp. Assert here so a new
        // Spark-side token with different decimals fails loudly rather than
        // producing miscaled deposits.
        if destination_token_identifier.is_some() && destination_decimals != 6 {
            return Err(SdkError::Generic(format!(
                "Cross-chain receive: Spark-side token {destination_asset_symbol} has \
                 unexpected decimals {destination_decimals} (expected 6)"
            )));
        }
        // USDB is the only Spark-side token the SDK knows how to target-size
        // on FeesExcluded (USD-parity with a USD-stable source at 6dp). Reject
        // other tokens loudly rather than sizing them against an assumption
        // that doesn't hold.
        if matches!(fee_mode, CrossChainFeeMode::FeesExcluded)
            && destination_token_identifier.is_some()
            && !destination_asset_symbol.eq_ignore_ascii_case("USDB")
        {
            return Err(SdkError::InvalidInput(format!(
                "Cross-chain receive with FeesExcluded currently only supports USDB \
                 or Bitcoin destinations. Requested destination asset: {destination_asset_symbol}."
            )));
        }
        self.quote_deposit(
            route,
            &DepositDestination {
                chain: destination_chain.to_string(),
                asset: destination_asset_symbol,
                decimals: destination_decimals,
                token_identifier: destination_token_identifier,
            },
            route.limits_for(destination),
            recipient_address,
            amount,
            max_slippage_bps,
            fee_mode,
            target_overpay_bps,
            refund_address,
        )
        .await
    }

    /// Quotes a deposit on `route`'s chain that delivers `destination` to
    /// `recipient_address`. `amount` is the deposit on `FeesIncluded`, and the
    /// amount to deliver, in destination units, on `FeesExcluded`. `limits`
    /// fill in the bound an amount rejection leaves out.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(crate) async fn quote_deposit(
        &self,
        route: &CrossChainRoutePair,
        destination: &DepositDestination,
        limits: Option<&CrossChainRouteLimits>,
        recipient_address: &str,
        amount: u128,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
        target_overpay_bps: u32,
        refund_address: Option<&str>,
    ) -> Result<OrchestraReceiveQuote, SdkError> {
        // USDB delivery rounds below Orchestra's quoted `estimated_out` at
        // the cent boundary; apply the rounding margin so the receiver gets
        // at least the quoted amount.
        let apply_rounding_margin = destination.asset.eq_ignore_ascii_case("USDB");

        // FeesExcluded inflates the deposit so Orchestra delivers `amount`
        // at the destination. FeesIncluded passes `amount` through as the
        // deposit.
        let (source_amount, sized) = match fee_mode {
            CrossChainFeeMode::FeesIncluded => (amount, None),
            CrossChainFeeMode::FeesExcluded => {
                // `target_overpay_bps` applies to SIZING only: it pads the
                // deposit but the drift check (below) still uses `amount`.
                // Padding both would raise the accept threshold in lockstep
                // with the deposit and negate the overpay.
                //
                // `route.asset` is the cross-chain source on receive, and
                // `get_cross_chain_routes` restricts it to USD-stable tickers
                // (USDC / USDT / ...), so the par rescale / fiat anchor
                // inside the probe is well-defined.
                let inflated_target = super::inflate_target_amount(amount, target_overpay_bps);
                let probe_source = self
                    .compute_target_source_amount(destination, route, inflated_target)
                    .await?;
                debug!(
                    "Orchestra receive probe: destination_target={amount} \
                     inflated_target={inflated_target} → probe_source={probe_source} \
                     (destination_decimals={}, source_decimals={})",
                    destination.decimals, route.decimals,
                );
                let sized = self
                    .estimate_required_source_amount(
                        &route.chain,
                        &route.asset,
                        &destination.chain,
                        &destination.asset,
                        probe_source,
                        inflated_target,
                        apply_rounding_margin,
                        Some(u32::from(route.decimals)),
                    )
                    .await
                    .map_err(|e| attach_limits(e, limits))?;
                (sized.required_in, Some(sized))
            }
        };

        let request = QuoteRequest {
            // On receive the `route` describes the external side, so it maps
            // to SOURCE on the wire.
            source_chain: route.chain.clone(),
            source_asset: route.asset.clone(),
            destination_chain: destination.chain.clone(),
            destination_asset: destination.asset.clone(),
            amount: source_amount.to_string(),
            recipient_address: recipient_address.to_string(),
            // ExactIn: the deposit is fixed (caller-picked on FeesIncluded,
            // SDK-computed on FeesExcluded); Orchestra forward-computes what
            // the receiver gets net of fees.
            amount_mode: Some(AmountMode::ExactIn),
            refund_address: refund_address.map(str::to_string),
            slippage_bps: Some(max_slippage_bps),
            zeroconf_enabled: None,
            app_fees: Vec::new(),
            affiliate_ids: Vec::new(),
            affiliate_error_mode: None,
            tag: None,
        };

        debug!(
            "Orchestra: requesting receive quote: {}/{} -> {}/{} amount={}",
            request.source_chain,
            request.source_asset,
            request.destination_chain,
            request.destination_asset,
            request.amount
        );
        let quote: QuoteResponse = self
            .quote(&request, AffiliatePlan::Sdk)
            .await
            .map_err(|e| attach_limits(SdkError::from(e), limits))?;
        debug!("Orchestra: receive quote response: {:?}", quote);
        // Verify the quote's amountIn matches what we requested.
        verify_quote_amount_in(source_amount, parse_amount(&quote.amount_in, "amountIn")?)?;
        let quote = match &sized {
            Some(sized) => {
                self.requote_if_short(
                    request,
                    quote,
                    source_amount,
                    sized,
                    amount,
                    max_slippage_bps,
                )
                .await
                .map_err(|e| attach_limits(e, limits))?
                .0
            }
            None => quote,
        };

        let deposit_amount = parse_amount(&quote.amount_in, "amountIn")?;
        let quote_estimated_out = parse_amount(&quote.estimated_out, "estimatedOut")?;
        let service_fee_amount =
            service_fee_from_quote(&quote, &destination.asset, destination.decimals)?;
        let (service_fee_asset, service_fee_asset_decimals) = fee_denomination(&quote);
        let expires_at_secs = parse_rfc3339_to_unix_seconds(&quote.expires_at)?;

        // FeesExcluded only: reject the quote if Orchestra's delivery
        // estimate drifts outside the slippage tolerance.
        if sized.is_some() {
            verify_quote_not_drifted(amount, quote_estimated_out, max_slippage_bps)?;
        }
        // Reporting counterpart to the sizing pad: shave the reported
        // estimate by the same margin so we don't over-promise the receiver.
        // See [`USDB_RECEIVE_ROUNDING_MARGIN`].
        let expected_received_amount = if apply_rounding_margin {
            quote_estimated_out.saturating_sub(USDB_RECEIVE_ROUNDING_MARGIN)
        } else {
            quote_estimated_out
        };

        let payment_request = super::build_receive_payment_request(
            &quote.deposit_address,
            &route.chain,
            route.chain_id.as_deref(),
            route.contract_address.as_deref(),
            deposit_amount,
        )?;

        Ok(OrchestraReceiveQuote {
            prepared: CrossChainReceivePrepared {
                payment_request,
                info: CrossChainReceiveInfo {
                    quote_id: quote.quote_id,
                    deposit_address: quote.deposit_address,
                    deposit_amount,
                    expected_received_amount,
                    destination_asset: destination.asset.clone(),
                    token_identifier: destination.token_identifier.clone(),
                    service_fee_amount,
                    service_fee_asset,
                    service_fee_asset_decimals,
                    expires_at: expires_at_secs,
                },
                quote_read_token: quote.read_token.map(|t| t.0),
            },
            amount_in: quote.amount_in,
            fee_asset: quote.fee_asset,
            destination_chain: destination.chain.clone(),
            destination_decimals: destination.decimals,
        })
    }

    /// The routes Orchestra serves out of `chain` when `is_send`, into it
    /// otherwise.
    pub(crate) async fn route_listing(
        &self,
        chain: &str,
        is_send: bool,
    ) -> Result<Vec<RouteWithLimits>, SdkError> {
        Ok(self.client.filter_routes(chain, is_send).await?)
    }

    /// Submits `quote_id` with no funding reference. A Lightning quote's
    /// invoice is then watched for its payment. A transient failure is retried
    /// under the same idempotency key, so a submit that reached Orchestra
    /// replays its order. Fails as a network error once `timeout` passes,
    /// retries included.
    pub(crate) async fn submit_quote(
        &self,
        quote_id: &str,
        timeout: Duration,
    ) -> Result<SubmitResponse, FlashnetError> {
        let idempotency_key = flashnet::orchestra::derive_idempotency_key("submit-quote", quote_id);
        let attempts = async {
            let mut retry_delays = SUBMIT_RETRY_DELAYS.iter();
            loop {
                let request = flashnet::orchestra::SubmitRequest {
                    quote_id: quote_id.to_string(),
                    spark_tx_hash: None,
                    source_spark_address: None,
                };
                match self.client.submit(request, idempotency_key.clone()).await {
                    Err(e) if is_retryable_submit_error(&e) => {
                        let Some(delay) = retry_delays.next() else {
                            return Err(e);
                        };
                        debug!("Orchestra quote {quote_id}: retrying submit: {e}");
                        tokio::time::sleep(*delay).await;
                    }
                    result => return result,
                }
            }
        };
        tokio::time::timeout(timeout, attempts)
            .await
            .unwrap_or_else(|_| {
                Err(FlashnetError::Network {
                    reason: format!("Submitting quote {quote_id} timed out"),
                    code: None,
                })
            })
    }

    /// Submits the Spark deposit `spark_tx_hash` against `quote_id`, once:
    /// Orchestra detects deposits without it, so a failure only costs the
    /// read token. `source_spark_address` lets Orchestra verify a BTC
    /// deposit's sender.
    pub(crate) async fn submit_spark_deposit(
        &self,
        quote_id: &str,
        spark_tx_hash: &str,
        source_spark_address: Option<String>,
        idempotency_scope: &str,
    ) -> Result<SubmitResponse, FlashnetError> {
        let idempotency_key =
            flashnet::orchestra::derive_idempotency_key(idempotency_scope, quote_id);
        self.client
            .submit(
                flashnet::orchestra::SubmitRequest {
                    quote_id: quote_id.to_string(),
                    spark_tx_hash: Some(spark_tx_hash.to_string()),
                    source_spark_address,
                },
                idempotency_key,
            )
            .await
    }

    /// The order behind `quote_id`, or `None` before one exists. Reads with the
    /// `/quote` read token while it lasts, otherwise from the public explorer,
    /// which needs no key or token.
    pub(crate) async fn find_order(
        &self,
        quote_id: &str,
        read_token: Option<&str>,
    ) -> Result<Option<Order>, SdkError> {
        if let Some(token) = read_token {
            match self.client.status_by_quote_id(quote_id, token).await {
                Ok(resp) if resp.order.quote_id.as_deref().is_none_or(|q| q == quote_id) => {
                    return Ok(Some(self.follow_recovery(resp.order).await));
                }
                Ok(_) => debug!("Orchestra quote {quote_id}: read token names another order"),
                Err(e) if is_quote_not_ordered_error(&e) => return Ok(None),
                Err(e) if is_invalid_read_token(&e) || is_unauthorized(&e) => {
                    debug!(
                        "Orchestra quote {quote_id}: status read refused, reading the explorer: {e}"
                    );
                }
                Err(e) => return Err(e.into()),
            }
        }
        // A replaced deposit or a second payment leaves several orders under
        // the quote: take the oldest that nothing superseded.
        let order = self
            .explorer_orders(quote_id)
            .await?
            .into_iter()
            .filter(|order| order.quote_id.as_deref().is_none_or(|q| q == quote_id))
            .min_by_key(|order| {
                (
                    order.superseded_by_operation_id.is_some(),
                    parse_rfc3339_to_unix_seconds(&order.created_at).unwrap_or(u64::MAX),
                )
            });
        match order {
            Some(order) => Ok(Some(self.follow_recovery(order).await)),
            None => Ok(None),
        }
    }

    /// Re-reads a completed Lightning delivery that has no payment hash, as
    /// the explorer returns it, since only the token-gated status carries it.
    /// `/submit` is idempotent, and reissues a token for the quote's order. A
    /// failure, or a token for another order, keeps `order`.
    pub(crate) async fn reread_lightning_delivery(&self, quote_id: &str, order: Order) -> Order {
        let to_lightning = order
            .destination_chain
            .as_deref()
            .and_then(delivery_method_from_wire)
            == Some(DeliveryMethod::Lightning);
        if order.status != OrderStatus::Completed
            || !to_lightning
            || order.lightning_payment_hash.is_some()
        {
            return order;
        }
        let request = flashnet::orchestra::SubmitRequest {
            quote_id: quote_id.to_string(),
            spark_tx_hash: None,
            source_spark_address: None,
        };
        let token = match self
            .client
            .submit(request, uuid::Uuid::new_v4().to_string())
            .await
        {
            Ok(resp) if resp.order_id == order.id => resp.read_token,
            Ok(resp) => {
                debug!(
                    "Orchestra quote {quote_id}: submit names order {}, not {}",
                    resp.order_id, order.id
                );
                None
            }
            Err(e) => {
                warn!("Orchestra quote {quote_id}: submit to re-read the delivery failed: {e}");
                None
            }
        };
        let Some(token) = token else {
            return order;
        };
        match self.client.status_by_id(&order.id, Some(&token.0)).await {
            Ok(resp) if resp.order.id == order.id => resp.order,
            Ok(_) => order,
            Err(e) => {
                warn!(
                    "Orchestra order {}: re-reading the delivery failed: {e}",
                    order.id
                );
                order
            }
        }
    }

    /// The order `order_id`, or `None` if Orchestra has none. Reads with the
    /// order's read token while it lasts, otherwise from the public explorer.
    pub(crate) async fn find_order_by_id(
        &self,
        order_id: &str,
        read_token: Option<&str>,
    ) -> Result<Option<Order>, SdkError> {
        if let Some(token) = read_token {
            match self.client.status_by_id(order_id, Some(token)).await {
                Ok(resp) if resp.order.id == order_id => {
                    return Ok(Some(self.follow_recovery(resp.order).await));
                }
                Ok(_) => debug!("Orchestra order {order_id}: read token names another order"),
                Err(e) if is_invalid_read_token(&e) || is_unauthorized(&e) => {
                    debug!(
                        "Orchestra order {order_id}: status read refused, reading the explorer: {e}"
                    );
                }
                Err(e) => return Err(e.into()),
            }
        }
        let order = self
            .explorer_orders(order_id)
            .await?
            .into_iter()
            .find(|order| order.id == order_id);
        match order {
            Some(order) => Ok(Some(self.follow_recovery(order).await)),
            None => Ok(None),
        }
    }

    /// The order a deposit transaction funded, read from the public explorer.
    /// `None` when Orchestra has not seen the deposit.
    pub(crate) async fn find_order_by_deposit(
        &self,
        tx_id: &str,
    ) -> Result<Option<Order>, SdkError> {
        let order = self
            .explorer_orders(tx_id)
            .await?
            .into_iter()
            .filter(|order| order.source_tx_hash.as_deref().is_none_or(|h| h == tx_id))
            .min_by_key(|order| {
                (
                    order.superseded_by_operation_id.is_some(),
                    parse_rfc3339_to_unix_seconds(&order.created_at).unwrap_or(u64::MAX),
                )
            });
        match order {
            Some(order) => Ok(Some(self.follow_recovery(order).await)),
            None => Ok(None),
        }
    }

    /// The explorer's orders for an order, quote or transaction id. Empty when
    /// it has none.
    async fn explorer_orders(&self, id: &str) -> Result<Vec<Order>, SdkError> {
        match self.client.explorer_operations(id).await {
            Ok(resp) => Ok(resp.operations.into_iter().map(|op| op.operation).collect()),
            Err(e) if is_explorer_not_found(&e) => Ok(Vec::new()),
            Err(e) if is_explorer_invalid_query(&e) => {
                Err(SdkError::InvalidInput(format!("Not a valid id: {id}")))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Follows `order` to the order that recovered its replaced deposit, which
    /// carries the delivered result. A failed lookup keeps the last order read.
    async fn follow_recovery(&self, mut order: Order) -> Order {
        for _ in 0..MAX_RECOVERY_HOPS {
            let Some(successor_id) = order.superseded_by_operation_id.clone() else {
                break;
            };
            let successor = match self.explorer_orders(&successor_id).await {
                Ok(orders) => orders.into_iter().find(|o| o.id == successor_id),
                Err(e) => {
                    warn!(
                        "Orchestra order {}: reading its successor {successor_id} failed: {e}",
                        order.id
                    );
                    None
                }
            };
            match successor {
                Some(successor) => order = successor,
                None => break,
            }
        }
        order
    }
}

#[macros::async_trait]
#[allow(clippy::too_many_lines)]
impl CrossChainService for OrchestraService {
    async fn get_routes(
        &self,
        filter: &CrossChainRouteFilter,
    ) -> Result<Vec<CrossChainRoutePair>, SdkError> {
        self.quoter.get_routes(filter).await
    }

    async fn prepare_send(
        &self,
        recipient_address: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        delivery_method: Option<DeliveryMethod>,
        source_token_identifier: Option<String>,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        self.quoter
            .prepare_send(
                recipient_address,
                route,
                amount,
                delivery_method,
                source_token_identifier,
                max_slippage_bps,
                fee_mode,
            )
            .await
    }

    async fn prepare_receive(
        &self,
        route: &CrossChainRoutePair,
        recipient_address: &str,
        amount: u128,
        max_slippage_bps: u32,
        destination: &SparkAsset,
        fee_mode: CrossChainFeeMode,
        target_overpay_bps: u32,
        delivery_method: DeliveryMethod,
        refund_address: Option<&str>,
    ) -> Result<CrossChainReceivePrepared, SdkError> {
        // Orchestra fulfils a Spark invoice on delivery, so quoting against
        // one created here tags the inbound payment with it and ties it to
        // this row the moment it is seen. Amountless, since the delivered
        // amount is only known once the order settles, and without expiry,
        // since Orchestra accepts late deposits. Over Lightning, Orchestra
        // pays `recipient_address` itself and there is nothing to tie.
        let spark_invoice = if matches!(delivery_method, DeliveryMethod::Spark) {
            let token_identifier = match destination {
                SparkAsset::Bitcoin => None,
                SparkAsset::Token { token_identifier } => Some(token_identifier.clone()),
            };
            Some(
                self.spark_wallet
                    .create_spark_invoice(None, token_identifier, None, None, None)
                    .await?,
            )
        } else {
            None
        };

        let quote = self
            .quoter
            .quote_receive(
                route,
                spark_invoice.as_deref().unwrap_or(recipient_address),
                amount,
                max_slippage_bps,
                destination,
                fee_mode,
                target_overpay_bps,
                delivery_method,
                refund_address,
            )
            .await?;
        let prepared = quote.prepared;

        // Persisted only once the request the caller gets back is in hand: a
        // row written for a request that failed to build is polled for the
        // whole grace window against a quote nobody is paying. Over Lightning
        // no funds reach this wallet, so there is no order to track.
        if spark_invoice.is_some() {
            let data = OrchestraSwapData {
                quote_id: prepared.info.quote_id.clone(),
                order_id: None,
                read_token: None,
                quote_read_token: prepared.quote_read_token.clone(),
                recipient_address: recipient_address.to_string(),
                spark_invoice,
                paid: false,
                source_chain: route.chain.clone(),
                source_asset: route.asset.clone(),
                source_chain_id: route.chain_id.clone(),
                source_contract_address: route.contract_address.clone(),
                source_decimals: u32::from(route.decimals),
                destination_chain: quote.destination_chain,
                destination_asset: prepared.info.destination_asset.clone(),
                destination_decimals: quote.destination_decimals,
                token_identifier: prepared.info.token_identifier.clone(),
                amount_in: quote.amount_in,
                expected_amount_out: prepared.info.expected_received_amount.to_string(),
                fee_amount: Some(prepared.info.service_fee_amount.to_string()),
                fee_asset: Some(quote.fee_asset),
                fee_asset_decimals: prepared.info.service_fee_asset_decimals,
                expires_at: prepared.info.expires_at,
                failure: None,
            };
            let adapter = OrchestraStorageAdapter::new(Arc::clone(&self.storage));
            adapter.upsert(&data).await?;
            self.has_active_receives.store(true, Ordering::Relaxed);
            self.trigger_monitor();
        }

        Ok(prepared)
    }

    async fn send(
        &self,
        prepared: &CrossChainSendPrepared,
        idempotency_key: Option<String>,
    ) -> Result<crate::Payment, SdkError> {
        let CrossChainProviderContext::Orchestra {
            quote_id,
            deposit_address,
            deposit_amount,
        } = &prepared.provider_context
        else {
            return Err(SdkError::Generic(
                "Orchestra send called with non-Orchestra provider context".to_string(),
            ));
        };
        // Read from the context — `prepared.amount_in` may carry a user-facing
        // display value (token base units on the conversion path) instead.
        let deposit_amount = *deposit_amount;

        validate_quote_expiry(&prepared.expires_at)?;

        let transfer_id = Some(derive_btc_leg_transfer_id(
            idempotency_key.as_deref(),
            &format!("cross_chain:orchestra:{quote_id}"),
        )?);

        // Step 1: Spark transfer to the Orchestra deposit address.
        let asset_transfer = flashnet::orchestra::transfer_to_deposit(
            &self.spark_wallet,
            deposit_address,
            deposit_amount,
            prepared.token_identifier.as_deref(),
            transfer_id,
        )
        .await?;
        let spark_tx_hash = asset_transfer.id();
        debug!("Orchestra: deposit transfer {spark_tx_hash} sent for quote {quote_id}");

        // Step 2: Submit the deposit to Orchestra. Submit is an optimization,
        // not a requirement: Orchestra indexes every deposit and delivers even
        // without it (orders are submitless). Include the source spark address
        // for BTC transfers so Orchestra can verify the deposit sender.
        let source_spark_address = if prepared.token_identifier.is_none() {
            let addr = self
                .spark_wallet
                .get_spark_address()?
                .to_address_string()
                .map_err(|e| {
                    SdkError::Generic(format!("Failed to convert Spark address to string: {e}"))
                })?;
            Some(addr)
        } else {
            None
        };
        let idempotency_key = flashnet::orchestra::derive_idempotency_key("submit", quote_id);
        let submit_res: Result<SubmitResponse, _> = self
            .client
            .submit(
                flashnet::orchestra::SubmitRequest {
                    quote_id: quote_id.clone(),
                    spark_tx_hash: Some(spark_tx_hash.clone()),
                    source_spark_address,
                },
                idempotency_key,
            )
            .await;

        // Step 3: Persist ConversionInfo::Orchestra metadata.
        let (status, order_id, read_token) = match &submit_res {
            Ok(response) => (
                ConversionStatus::Pending,
                response.order_id.clone(),
                response.read_token.clone().map(|t| t.0),
            ),
            Err(_) => {
                // Orchestra detects the deposit on the address, so the order
                // proceeds without this call. What is lost is the read token
                // that authorises reading it, which the monitor reacquires.
                (ConversionStatus::Pending, String::new(), None)
            }
        };

        let conversion_info = ConversionInfo::Orchestra {
            order_id: order_id.clone(),
            quote_id: quote_id.clone(),
            chain: prepared.pair.chain.clone(),
            chain_id: prepared.pair.chain_id.clone(),
            asset: prepared.pair.asset.clone(),
            recipient_address: prepared.recipient_address.clone(),
            asset_amount_in: Some(prepared.asset_amount_in),
            estimated_out: prepared.estimated_out,
            delivered_amount: None,
            external_tx_hash: None,
            refund_tx_hash: None,
            status,
            fee_amount: Some(prepared.fee_amount),
            service_fee_amount: Some(prepared.service_fee_amount),
            service_fee_asset: prepared.service_fee_asset.clone(),
            service_fee_asset_decimals: prepared.service_fee_asset_decimals,
            read_token,
            asset_decimals: u32::from(prepared.pair.decimals),
            asset_contract: prepared.pair.contract_address.clone(),
        };
        let metadata = crate::PaymentMetadata {
            conversion_info: Some(conversion_info.clone()),
            ..Default::default()
        };

        let payment_id = crate::utils::conversions::resolve_and_insert_payment_metadata_for_transfer(
            &asset_transfer,
            metadata,
            &self.spark_wallet,
            &self.storage,
            true,
        )
        .await
        .unwrap_or_else(|e| {
            // Reached only when both the row insert and the cache fallback
            // inside the helper failed, so the ConversionInfo is unrecoverable.
            error!(
                "Failed to persist or cache Orchestra metadata for payment {spark_tx_hash}: {e:?}"
            );
            spark_tx_hash.clone()
        });

        match &submit_res {
            Ok(r) => debug!("Orchestra: submit accepted, response: {r:?}"),
            Err(e) => warn!(
                "Orchestra: submit failed for payment {payment_id} (deposit {spark_tx_hash}, quote {quote_id}), leaving the order to the monitor: {e}"
            ),
        }

        // Poll the outbound Spark transfer until it settles to terminal status.
        let schedule = PollSchedule {
            initial_delay: Duration::from_millis(SEND_POLL_INITIAL_DELAY_MS),
            max_delay: Duration::from_millis(SEND_POLL_MAX_DELAY_MS),
            timeout: Duration::from_secs(SEND_POLL_TIMEOUT_SECS),
        };
        let storage = Arc::clone(&self.storage);
        let spark_wallet = self.spark_wallet.clone();
        let payment_id_for_poll = payment_id.clone();
        let polled = poll_until(schedule, None, || {
            fetch_and_process_payment(
                spark_wallet.as_ref(),
                Arc::clone(&storage),
                &payment_id_for_poll,
                true,
            )
        })
        .await;

        let payment = match polled {
            // The poll builds the payment from the Spark transfer alone, which
            // carries no Orchestra metadata. The order id and read token are
            // what let a caller query the order's progress.
            Ok(payment) => payment_with_conversion_info(payment, Some(conversion_info)),
            Err(e) => {
                // Operators haven't surfaced the transfer yet. Build the
                // payment directly from the deposit transfer (with the
                // Orchestra `ConversionInfo` attached) so callers see the
                // send as submitted; the synchronous `apply_payment_update`
                // below persists it either way.
                debug!(
                    "Orchestra: payment row for {payment_id} not yet visible: {e}; returning fallback payment built from the deposit transfer"
                );
                let payment = crate::utils::conversions::payment_from_asset_transfer(
                    asset_transfer,
                    &self.spark_wallet,
                    &self.storage,
                    &payment_id,
                )
                .await?
                .ok_or_else(|| {
                    SdkError::Generic(format!(
                        "Orchestra transfer produced no outgoing payment for {payment_id}"
                    ))
                })?;
                payment_with_conversion_info(payment, Some(conversion_info))
            }
        };

        if let Err(e) = self.storage.apply_payment_update(payment.clone()).await {
            error!(
                "Failed to persist Orchestra payment row {}: {e:?}",
                payment.id
            );
        }
        // The monitor finds sends by their payment row, so it is woken once
        // the row is written.
        self.trigger_monitor();

        Ok(payment)
    }
}

/// Returns the route side opposite the Spark wallet — destination for sends,
/// source for receives.
fn non_spark_side(r: &Route, is_send: bool) -> &RouteAsset {
    if is_send { &r.destination } else { &r.source }
}

/// Whether a raw Orchestra route should appear in the deduplicated list,
/// given the caller's address-family and contract-address filters.
///
/// Same-chain routes (`source_chain == destination_chain`) are always
/// dropped: Orchestra advertises on-Spark AMM swaps in the same routes
/// response, and those belong to the token conversion API, not the
/// cross-chain surface. So are routes whose non-Spark side is itself a local
/// rail (e.g. `spark` USDB to `lightning`), which are not cross-chain either.
///
/// Both address-family and contract filters operate on the non-Spark side:
/// - `family_filter` restricts to routes on a chain of the address family
///   (e.g. EVM, Solana).
/// - `contract_filter` restricts to routes whose contract address equals
///   the supplied value.
///
/// `None` for either filter is a pass-through.
fn route_passes_filters(
    r: &Route,
    is_send: bool,
    family_filter: Option<CrossChainAddressFamily>,
    contract_filter: Option<&str>,
) -> bool {
    if r.source_chain.eq_ignore_ascii_case(&r.destination_chain) {
        return false;
    }
    let side = non_spark_side(r, is_send);
    if delivery_method_from_wire(&side.chain).is_some() {
        return false;
    }
    let contract = side.contract_address.as_deref();
    // A native coin is matched by its chain's name alone.
    let family_ok = family_filter.is_none_or(|f| match contract {
        Some(_) => {
            CrossChainAddressFamily::of_route(&side.chain, side.chain_id.as_deref(), contract)
                == Some(f)
        }
        None => f.matches_chain(&side.chain, None),
    });
    let contract_ok = contract_filter.is_none_or(|wanted| contract == Some(wanted));
    family_ok && contract_ok
}

/// The deposit a submit names, and whether Orchestra needs the sender address
/// to verify it.
///
/// A token deposit is named by its transaction hash, which is not the payment
/// id: that carries the output index too, and the server knows neither it nor
/// the sender, since a token transfer names its own. Returns `None` for a
/// payment that is neither.
fn deposit_submit_identity(payment: &Payment) -> Option<(String, bool)> {
    match &payment.details {
        Some(PaymentDetails::Spark { .. }) => Some((payment.id.clone(), true)),
        Some(PaymentDetails::Token { tx_hash, .. }) => Some((tx_hash.clone(), false)),
        _ => None,
    }
}

/// Whether a status read was refused because its read token is not usable.
///
/// `/status` answers 403 `invalid_read_token` when the token is malformed,
/// expired, or bound to another order or key.
fn is_invalid_read_token(err: &FlashnetError) -> bool {
    matches!(
        err,
        FlashnetError::Network {
            code: Some(403),
            ..
        }
    )
}

/// Whether the explorer answered its 404 "Operation not found": it has no
/// order for the id. Any other 404 is a misrouted request.
fn is_explorer_not_found(err: &FlashnetError) -> bool {
    matches!(
        err,
        FlashnetError::Network { code: Some(404), reason }
            if reason.to_ascii_lowercase().contains("operation not found")
    )
}

/// Whether the explorer refused the id as one it can't look up.
fn is_explorer_invalid_query(err: &FlashnetError) -> bool {
    matches!(
        err,
        FlashnetError::Network {
            code: Some(400),
            ..
        } | FlashnetError::InvalidRequest { code: 400, .. }
    )
}

fn is_unauthorized(err: &FlashnetError) -> bool {
    matches!(
        err,
        FlashnetError::Network {
            code: Some(401),
            ..
        }
    )
}

/// The same conversion with its read token dropped, leaving the order id.
///
/// Returns `None` for a conversion that is not an Orchestra one.
fn without_read_token(info: &ConversionInfo) -> Option<ConversionInfo> {
    let ConversionInfo::Orchestra { .. } = info else {
        return None;
    };
    let mut updated = info.clone();
    if let ConversionInfo::Orchestra { read_token, .. } = &mut updated {
        *read_token = None;
    }
    Some(updated)
}

/// The same conversion, carrying a different status.
///
/// Returns `None` for a conversion that is not an Orchestra one.
fn with_status(info: &ConversionInfo, status: ConversionStatus) -> Option<ConversionInfo> {
    let ConversionInfo::Orchestra { .. } = info else {
        return None;
    };
    let mut updated = info.clone();
    *updated.status_mut() = status;
    Some(updated)
}

/// The same conversion, now carrying the order it was submitted under, and no
/// longer marked refundable.
///
/// Returns `None` for a conversion that is not an Orchestra one.
fn with_submitted_order(
    info: &ConversionInfo,
    order_id: String,
    read_token: Option<String>,
) -> Option<ConversionInfo> {
    let ConversionInfo::Orchestra { .. } = info else {
        return None;
    };
    let mut updated = info.clone();
    if let ConversionInfo::Orchestra {
        order_id: id,
        read_token: token,
        status,
        ..
    } = &mut updated
    {
        *id = order_id;
        *token = read_token;
        // A row marked refundable before this path existed is in flight once
        // its order is recovered, and the deposit was never refundable anyway.
        if *status == ConversionStatus::RefundNeeded {
            *status = ConversionStatus::Pending;
        }
    }
    Some(updated)
}

/// Statuses where the order is held or off the expected path to delivery, or
/// that this SDK doesn't recognise.
fn is_blocking_order_status(status: OrderStatus) -> bool {
    matches!(
        status,
        OrderStatus::AwaitingApproval
            | OrderStatus::FallbackDelivered
            | OrderStatus::Expired
            | OrderStatus::Unfulfilled
            | OrderStatus::Unknown
    )
}

/// Records the order's status for the payment, returning whether it differs
/// from the one recorded on the previous pass.
fn record_order_status(
    seen: &mut HashMap<String, OrderStatus>,
    payment_id: &str,
    status: OrderStatus,
) -> bool {
    seen.insert(payment_id.to_string(), status) != Some(status)
}

/// Drops recorded statuses for payments no longer pending, however their
/// order finished. A terminal status whose update failed to persist stays
/// pending, so it is not logged again on the next pass.
fn retain_pending_orders<'a>(
    seen: &mut HashMap<String, OrderStatus>,
    pending_ids: impl IntoIterator<Item = &'a str>,
) {
    let pending: HashSet<&str> = pending_ids.into_iter().collect();
    seen.retain(|id, _| pending.contains(id.as_str()));
}

/// The order's error code and message as a log suffix, empty when it has
/// neither.
fn order_error(order: &Order) -> String {
    match (&order.error_code, &order.error_message) {
        (None, None) => String::new(),
        (code, message) => format!(
            ", error {}: {}",
            code.as_deref().unwrap_or("-"),
            message.as_deref().unwrap_or("-")
        ),
    }
}

/// Logs the order's status when it changed since the last pass: WARN for a
/// blocking status, INFO otherwise.
fn log_order_status_change(
    seen: &mut HashMap<String, OrderStatus>,
    payment_id: &str,
    order: &Order,
) {
    if !record_order_status(seen, payment_id, order.status) {
        return;
    }
    let error = order_error(order);
    if is_blocking_order_status(order.status) {
        warn!(
            "Orchestra: order {} for payment {payment_id} is {:?}{error}",
            order.id, order.status
        );
    } else {
        info!(
            "Orchestra: order {} for payment {payment_id} is {:?}{error}",
            order.id, order.status
        );
    }
}

/// Returns the updated [`PaymentMetadata`] for an Orchestra order that has
/// reached terminal state, or `None` if it hasn't. `Completed` → Completed,
/// `Refunded` → Refunded, anything else terminal → Failed. `delivered_amount`
/// comes from `status_response.order.amount_out` when present.
fn apply_terminal_status(
    info: &ConversionInfo,
    status_response: &StatusResponse,
) -> Option<crate::PaymentMetadata> {
    let ConversionInfo::Orchestra {
        order_id,
        quote_id,
        chain,
        chain_id,
        asset,
        recipient_address,
        asset_amount_in,
        estimated_out,
        fee_amount,
        service_fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        read_token,
        asset_decimals,
        asset_contract,
        ..
    } = info
    else {
        return None;
    };

    let order_status = status_response.order.status;
    // `FallbackDelivered` is final too, but only follows a quote into an
    // address-named token, which the SDK doesn't request.
    let new_status = match order_status {
        OrderStatus::Completed => ConversionStatus::Completed,
        OrderStatus::Refunded => ConversionStatus::Refunded,
        OrderStatus::Failed => ConversionStatus::Failed,
        OrderStatus::Processing
        | OrderStatus::Confirming
        | OrderStatus::Bridging
        | OrderStatus::Swapping
        | OrderStatus::AwaitingApproval
        | OrderStatus::Refunding
        | OrderStatus::Delivering
        | OrderStatus::FallbackDelivered
        | OrderStatus::Expired
        | OrderStatus::Unfulfilled
        | OrderStatus::Unknown => return None,
    };

    let delivered_amount = status_response
        .order
        .amount_out
        .as_deref()
        .and_then(|s| s.parse::<u128>().ok());

    let updated_fee_amount = super::compute_terminal_fee_amount(
        &new_status,
        *asset_amount_in,
        delivered_amount,
        *fee_amount,
    );

    Some(crate::PaymentMetadata {
        conversion_info: Some(ConversionInfo::Orchestra {
            order_id: order_id.clone(),
            quote_id: quote_id.clone(),
            chain: chain.clone(),
            chain_id: chain_id.clone(),
            asset: asset.clone(),
            recipient_address: recipient_address.clone(),
            asset_amount_in: *asset_amount_in,
            estimated_out: *estimated_out,
            delivered_amount,
            external_tx_hash: status_response.order.destination_tx_hash.clone(),
            refund_tx_hash: status_response.order.refund_tx_hash.clone(),
            status: new_status,
            fee_amount: updated_fee_amount,
            service_fee_amount: *service_fee_amount,
            service_fee_asset: service_fee_asset.clone(),
            service_fee_asset_decimals: *service_fee_asset_decimals,
            read_token: read_token.clone(),
            asset_decimals: *asset_decimals,
            asset_contract: asset_contract.clone(),
        }),
        ..Default::default()
    })
}

/// Where a receive order's `ConversionInfo` ended up.
enum ReceiveMetadataOutcome {
    /// Written against the inbound `Payment` row with this id, and the
    /// receive row closed.
    Attached(String),
    /// Not on the row yet, and cached under the order's `sparkTxHash`: the
    /// order carries no hash, the hash did not resolve to a payment id, or
    /// the row write failed.
    Pending,
}

/// Reads `order.sparkTxHash` (the receive-side linking key), resolves it to
/// the inbound Spark `Payment` id, and upserts `ConversionInfo::Orchestra`
/// onto it. `spark_tx_hash` may be a Spark transfer id (BTC receive) or a
/// token tx hash (USDB receive: token payment ids carry a `:vout` suffix
/// that the raw hash lacks), so token hashes resolve through a
/// `get_token_transactions_by_hashes` lookup.
///
/// Anything short of a row write caches the metadata under the hash and
/// reports [`ReceiveMetadataOutcome::Pending`], leaving the row to try again:
/// the cache is only reapplied for a payment the sync cursor still covers, so
/// a lookup or write that failed on a payment already synced would otherwise
/// strand the conversion there.
#[allow(clippy::too_many_arguments)]
async fn attach_receive_metadata(
    storage: &Arc<dyn Storage>,
    spark_wallet: &SparkWallet,
    fiat_service: &dyn FiatService,
    swap_storage: &OrchestraStorageAdapter,
    row: &crate::StoredCrossChainSwap,
    data: &OrchestraSwapData,
    order: &Order,
) -> Result<ReceiveMetadataOutcome, SdkError> {
    let Some(spark_tx_hash) = order.spark_tx_hash.as_deref() else {
        debug!(
            "Orchestra receive {}: order Completed but no sparkTxHash yet",
            data.quote_id
        );
        return Ok(ReceiveMetadataOutcome::Pending);
    };
    let conversion_info = build_orchestra_receive_conversion_info(data, order, fiat_service).await;
    let metadata = crate::PaymentMetadata {
        conversion_info: Some(conversion_info),
        ..Default::default()
    };
    // tx_inputs_are_ours = false: on receive, the inbound token tx is funded
    // by Orchestra's counterparty, not us.
    match resolve_payment_id(spark_tx_hash, spark_wallet, storage, false).await {
        Ok(payment_id) => {
            // The row closes under the same lock as the write: an invoice
            // match running after this finds no open row, and one that ran
            // before has just been overwritten.
            let closed = {
                let _serialized = super::RECEIVE_CONVERSION_WRITES.lock().await;
                match storage
                    .insert_payment_metadata(payment_id.clone(), metadata.clone())
                    .await
                {
                    Ok(()) => Some(swap_storage.mark_terminal(row.clone()).await),
                    Err(e) => {
                        warn!(
                            "Orchestra receive {}: failed to write metadata onto payment \
                             {payment_id} ({e}), caching it",
                            data.quote_id
                        );
                        None
                    }
                }
            };
            if let Some(closed) = closed {
                closed?;
                return Ok(ReceiveMetadataOutcome::Attached(payment_id));
            }
        }
        Err(e) => debug!(
            "Orchestra receive {}: {spark_tx_hash} did not resolve to a payment id ({e}), \
             caching metadata",
            data.quote_id
        ),
    }
    ObjectCacheRepository::new(Arc::clone(storage))
        .save_payment_metadata(spark_tx_hash, &metadata)
        .await
        .map_err(|e| SdkError::Generic(format!("Failed to cache payment metadata: {e}")))?;
    Ok(ReceiveMetadataOutcome::Pending)
}

/// Links an inbound payment to the open receive row whose invoice it
/// fulfilled, returning the row's conversion info, or `None` when no open
/// row carries that invoice. Pending, with quote-time amounts: the monitor
/// fills in the delivered amount and deposit hash once Orchestra confirms
/// the order. A Lightning-funded row is recorded as paid, which starts the
/// monitor polling its order.
pub(crate) async fn link_receive_for_invoice(
    storage: &Arc<dyn Storage>,
    invoice: &str,
) -> Result<Option<ConversionInfo>, SdkError> {
    let adapter = OrchestraStorageAdapter::new(Arc::clone(storage));
    let Some((_, mut data)) = adapter
        .list_active()
        .await?
        .into_iter()
        .find(|(_, data)| data.spark_invoice.as_deref() == Some(invoice))
    else {
        return Ok(None);
    };
    if is_lightning_funded(&data) && !data.paid {
        data.paid = true;
        adapter.upsert(&data).await?;
    }
    Ok(Some(quote_time_receive_conversion_info(&data)))
}

/// The service fee a receive row recorded at quote time, in the shape
/// `ConversionInfo` reports it.
struct QuoteFee {
    /// In fee-asset units.
    amount: Option<u128>,
    asset: Option<String>,
    asset_decimals: Option<u32>,
    /// `amount` rescaled to source-asset units. Only a USD-stable fee asset
    /// of known precision converts at par.
    in_source_units: Option<u128>,
}

fn quote_fee(data: &OrchestraSwapData) -> QuoteFee {
    let amount = data
        .fee_amount
        .as_deref()
        .and_then(|s| s.parse::<u128>().ok());
    // Rows without `fee_asset` label the fee with the source ticker.
    let asset = match data.fee_asset.as_deref() {
        None => Some(data.source_asset.clone()),
        Some(asset) if asset.eq_ignore_ascii_case("BTC") => None,
        Some(asset) => Some(asset.to_string()),
    };
    let asset_decimals = data.fee_asset_decimals;
    let in_source_units = match (amount, data.fee_asset.as_deref()) {
        (Some(fee), Some(asset))
            if asset.eq_ignore_ascii_case(BTC_ASSET)
                && data.source_asset.eq_ignore_ascii_case(BTC_ASSET) =>
        {
            Some(fee)
        }
        (Some(fee), Some(asset)) if super::is_usd_stable_asset(asset) => asset_decimals
            .and_then(|decimals| super::rescale_decimals(fee, decimals, data.source_decimals).ok()),
        _ => None,
    };
    QuoteFee {
        amount,
        asset,
        asset_decimals,
        in_source_units,
    }
}

fn quote_time_receive_conversion_info(data: &OrchestraSwapData) -> ConversionInfo {
    let fee = quote_fee(data);
    ConversionInfo::Orchestra {
        order_id: data.order_id.clone().unwrap_or_default(),
        quote_id: data.quote_id.clone(),
        read_token: None,
        chain: data.source_chain.clone(),
        chain_id: data.source_chain_id.clone(),
        asset: data.source_asset.clone(),
        recipient_address: data.recipient_address.clone(),
        asset_amount_in: data.amount_in.parse::<u128>().ok(),
        estimated_out: data.expected_amount_out.parse::<u128>().unwrap_or(0),
        delivered_amount: None,
        external_tx_hash: None,
        refund_tx_hash: None,
        status: ConversionStatus::Pending,
        fee_amount: fee.in_source_units,
        service_fee_amount: fee.amount,
        service_fee_asset: fee.asset,
        service_fee_asset_decimals: fee.asset_decimals,
        asset_decimals: data.source_decimals,
        asset_contract: data.source_contract_address.clone(),
    }
}

/// Receive-side counterpart to [`apply_terminal_status`]: pulls live bits
/// from the `Order` and quote-time bits from the stashed `OrchestraSwapData`.
/// `chain`/`asset` describe the non-Spark side (source on receive) so the UI
/// renders symmetric to send. `order.amount_in` (actual deposit) takes
/// precedence over quote-time `data.amount_in` when both are present. The
/// realized fee comes from [`compute_receive_fee`], falling back to the quote
/// fee rescaled to source units when its asset is a USD stable of known
/// decimals.
async fn build_orchestra_receive_conversion_info(
    data: &OrchestraSwapData,
    order: &Order,
    fiat_service: &dyn FiatService,
) -> ConversionInfo {
    let asset_amount_in = order
        .amount_in
        .as_deref()
        .and_then(|s| s.parse::<u128>().ok())
        .or_else(|| data.amount_in.parse::<u128>().ok());
    let estimated_out = data.expected_amount_out.parse::<u128>().unwrap_or(0);
    let delivered_amount = order
        .amount_out
        .as_deref()
        .and_then(|s| s.parse::<u128>().ok());
    let QuoteFee {
        amount: quote_fee_amount,
        asset: service_fee_asset,
        asset_decimals: service_fee_asset_decimals,
        in_source_units: quote_fee_in_source,
    } = quote_fee(data);

    let fee_amount = compute_receive_fee(data, asset_amount_in, delivered_amount, fiat_service)
        .await
        .or(quote_fee_in_source);

    ConversionInfo::Orchestra {
        order_id: order.id.clone(),
        quote_id: data.quote_id.clone(),
        read_token: None,
        chain: data.source_chain.clone(),
        chain_id: data.source_chain_id.clone(),
        asset: data.source_asset.clone(),
        recipient_address: data.recipient_address.clone(),
        asset_amount_in,
        estimated_out,
        delivered_amount,
        external_tx_hash: order.source_tx_hash.clone(),
        refund_tx_hash: None,
        status: ConversionStatus::Completed,
        // Realized total fee in source-asset units.
        fee_amount,
        service_fee_amount: quote_fee_amount,
        service_fee_asset,
        service_fee_asset_decimals,
        asset_decimals: data.source_decimals,
        asset_contract: data.source_contract_address.clone(),
    }
}

/// The outcome a `Failed` or `Refunded` receive order records on its row.
fn receive_failure(order: &Order, token_metadata: Option<PaymentTokenMetadata>) -> ReceiveFailure {
    let status = if order.status == OrderStatus::Refunded {
        ConversionStatus::Refunded
    } else {
        ConversionStatus::Failed
    };
    ReceiveFailure {
        status,
        deposit_amount: order.amount_in.clone(),
        deposit_tx_hash: order.source_tx_hash.clone(),
        refund_tx_hash: order.refund_tx_hash.clone(),
        created_at: parse_rfc3339_to_unix_seconds(&order.created_at).unwrap_or_else(|_| now_secs()),
        token_metadata,
    }
}

/// The conversion of a receive whose order failed or was refunded: the
/// quote-time view with the deposit and refund the order reported. The fee
/// stays the quote estimate, since the order converted nothing.
fn failed_receive_conversion_info(
    data: &OrchestraSwapData,
    failure: &ReceiveFailure,
) -> ConversionInfo {
    let mut info = quote_time_receive_conversion_info(data);
    if let ConversionInfo::Orchestra {
        status,
        asset_amount_in,
        external_tx_hash,
        refund_tx_hash,
        ..
    } = &mut info
    {
        status.clone_from(&failure.status);
        if let Some(deposit) = failure
            .deposit_amount
            .as_deref()
            .and_then(|s| s.parse::<u128>().ok())
        {
            *asset_amount_in = Some(deposit);
        }
        external_tx_hash.clone_from(&failure.deposit_tx_hash);
        refund_tx_hash.clone_from(&failure.refund_tx_hash);
    }
    info
}

/// The payment recording a receive whose order failed or was refunded. Its
/// id is the quote id: nothing arrived over Spark, so there is no transfer to
/// name it after. The amount is what the quote said would be received.
fn failed_receive_payment(
    data: &OrchestraSwapData,
    failure: &ReceiveFailure,
    conversion_info: ConversionInfo,
) -> Payment {
    let (method, details) = match &failure.token_metadata {
        Some(metadata) => (
            PaymentMethod::Token,
            PaymentDetails::Token {
                metadata: metadata.clone(),
                tx_hash: String::new(),
                tx_type: TokenTransactionType::Transfer,
                invoice_details: None,
                conversion_info: Some(conversion_info),
            },
        ),
        None => (
            PaymentMethod::Spark,
            PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: Some(conversion_info),
            },
        ),
    };
    Payment {
        id: data.quote_id.clone(),
        payment_type: PaymentType::Receive,
        status: PaymentStatus::Failed,
        amount: data.expected_amount_out.parse::<u128>().unwrap_or(0),
        fees: 0,
        timestamp: failure.created_at,
        method,
        details: Some(details),
        conversion_details: None,
    }
}

/// Records `failure` as a failed payment, closes the row with it, and
/// announces the payment when it is newly stored.
async fn record_and_close_failed_receive(
    storage: &Arc<dyn Storage>,
    swap_storage: &OrchestraStorageAdapter,
    event_emitter: &EventEmitter,
    row: crate::StoredCrossChainSwap,
    mut data: OrchestraSwapData,
    failure: ReceiveFailure,
) -> Result<(), SdkError> {
    let (recorded, closed) = {
        let _serialized = super::RECEIVE_CONVERSION_WRITES.lock().await;
        let recorded = record_failed_receive(storage, &data, &failure).await?;
        data.failure = Some(failure);
        (recorded, swap_storage.close_with(row, &data).await)
    };
    // Announced even when the close failed: the retry finds the payment
    // already stored and has nothing to announce.
    if let Some(payment) = recorded {
        get_payment_and_emit_event(storage, event_emitter, payment).await;
    }
    closed
}

/// Stores the failed payment for a receive row carrying `failure`, returning
/// it when it was not stored yet. A failed or refunded order delivered
/// nothing over Spark, so no other payment represents the receive.
async fn record_failed_receive(
    storage: &Arc<dyn Storage>,
    data: &OrchestraSwapData,
    failure: &ReceiveFailure,
) -> Result<Option<Payment>, SdkError> {
    let conversion_info = failed_receive_conversion_info(data, failure);
    let payment = failed_receive_payment(data, failure, conversion_info.clone());
    // Storage keeps conversion info apart from the payment row.
    storage
        .insert_payment_metadata(
            payment.id.clone(),
            crate::PaymentMetadata {
                conversion_info: Some(conversion_info),
                ..Default::default()
            },
        )
        .await?;
    let stored = storage.apply_payment_update(payment.clone()).await?;
    Ok(stored.then_some(payment))
}

/// Leaves a failed receive into a token with no known metadata for the next
/// tick, and closes its row without a payment once the grace window is over.
/// A token payment can't be recorded without the token's details.
async fn close_receive_into_unknown_token(
    swap_storage: &OrchestraStorageAdapter,
    row: crate::StoredCrossChainSwap,
    data: &OrchestraSwapData,
    token_identifier: &str,
) -> Result<(), SdkError> {
    let quote_id = &data.quote_id;
    if !is_past_receive_grace(data) {
        warn!("Orchestra receive {quote_id}: no metadata for {token_identifier}");
        return Ok(());
    }
    warn!(
        "Orchestra receive {quote_id}: no metadata for {token_identifier} within the grace \
         window, closing row without a payment"
    );
    swap_storage.mark_terminal(row).await
}

/// Records the failed payment a closed receive row carries in its `failure`.
/// `emit` announces it when it is newly stored.
pub(crate) async fn record_synced_failed_receive(
    storage: &Arc<dyn Storage>,
    event_emitter: &EventEmitter,
    row: &crate::StoredCrossChainSwap,
    emit: bool,
) -> Result<(), SdkError> {
    if !row.is_terminal {
        return Ok(());
    }
    let data = match serde_json::from_str::<OrchestraSwapData>(&row.data) {
        Ok(data) => data,
        Err(e) => {
            warn!(
                "Skipping synced Orchestra row '{}': failed to parse data: {e}",
                row.id
            );
            return Ok(());
        }
    };
    let Some(failure) = &data.failure else {
        return Ok(());
    };
    let recorded = record_failed_receive(storage, &data, failure).await?;
    if emit && let Some(payment) = recorded {
        get_payment_and_emit_event(storage, event_emitter, payment).await;
    }
    Ok(())
}

/// Whether a receive row is a grace window past `expires_at`.
fn is_past_receive_grace(data: &OrchestraSwapData) -> bool {
    now_secs() >= data.expires_at.saturating_add(RECEIVE_GRACE_SECS)
}

/// Whether the quote behind a receive row has expired. Probing stays on the
/// every-tick cadence while it is live, and drops to the slower clock after.
fn is_past_quote_expiry(data: &OrchestraSwapData) -> bool {
    now_secs() >= data.expires_at
}

/// Whether `quote_id` is due another deposit check, at most one per
/// [`RECEIVE_EXPIRED_PROBE_SECS`] window. A quote the clock has never seen
/// (a fresh row, or the first pass after a restart) is due immediately.
fn is_probe_due(probe_clock: &HashMap<String, u64>, quote_id: &str) -> bool {
    is_probe_due_at(probe_clock.get(quote_id).copied(), now_secs())
}

fn is_probe_due_at(last_probe_secs: Option<u64>, now_secs: u64) -> bool {
    last_probe_secs.is_none_or(|last| now_secs.saturating_sub(last) >= RECEIVE_EXPIRED_PROBE_SECS)
}

fn record_probe(probe_clock: &mut HashMap<String, u64>, quote_id: &str) {
    probe_clock.insert(quote_id.to_string(), now_secs());
}

/// Drops the entries of rows that are no longer active, so a quote that went
/// terminal cannot pin one for the life of the process.
fn prune_probe_clock(
    probe_clock: &mut HashMap<String, u64>,
    active: &[(crate::StoredCrossChainSwap, OrchestraSwapData)],
) {
    probe_clock.retain(|quote_id, _| active.iter().any(|(_, data)| &data.quote_id == quote_id));
}

/// Realized cross-chain receive fee in source-asset base units. Returns
/// `None` on any missing input, a failed fiat lookup, or a converted
/// delivered amount exceeding the deposit (numerical drift, stale rate,
/// repricing).
async fn compute_receive_fee(
    data: &OrchestraSwapData,
    asset_amount_in: Option<u128>,
    delivered_amount: Option<u128>,
    fiat_service: &dyn FiatService,
) -> Option<u128> {
    let amount_in = asset_amount_in?;
    let amount_out = delivered_amount?;
    let delivered_in_source = if data.source_asset.eq_ignore_ascii_case(BTC_ASSET)
        && data.token_identifier.is_none()
    {
        // Bitcoin in and out (a Lightning receive): both sides are sats.
        amount_out
    } else if data.token_identifier.is_some() {
        // Token destination (USDB): source and destination are both USD-stable.
        // Rescale destination units to source-asset decimals and subtract.
        super::rescale_decimals(amount_out, data.destination_decimals, data.source_decimals).ok()?
    } else {
        // BTC destination (sats): convert sats to source-asset units via the
        // BTC/USD rate, then subtract.
        let btc_usd = super::fetch_btc_usd_rate(fiat_service).await.ok()?;
        super::convert_sats_to_destination_amount(amount_out, btc_usd, data.source_decimals).ok()?
    };
    amount_in.checked_sub(delivered_in_source)
}

/// Parses Orchestra's RFC3339 `expires_at` into unix seconds.
pub(crate) fn parse_rfc3339_to_unix_seconds(expires_at: &str) -> Result<u64, SdkError> {
    let exp = DateTime::parse_from_rfc3339(expires_at).map_err(|e| {
        SdkError::Generic(format!("Orchestra: invalid expires_at {expires_at:?}: {e}"))
    })?;
    u64::try_from(exp.timestamp()).map_err(|e| {
        SdkError::Generic(format!(
            "Orchestra: invalid expires_at {expires_at:?}: negative or overflowing timestamp: {e}"
        ))
    })
}

/// Rejects an expired quote at send time so the caller can re-prepare
/// instead of getting a less helpful error from `/submit`.
fn validate_quote_expiry(expires_at: &str) -> Result<(), SdkError> {
    let exp_secs = parse_rfc3339_to_unix_seconds(expires_at)?;
    if try_now_secs()? >= exp_secs {
        return Err(SdkError::InvalidInput(
            "Cross-chain quote has expired. Please re-prepare.".to_string(),
        ));
    }
    Ok(())
}

/// Dedupes Orchestra's raw `Route` list into the SDK's [`CrossChainRoutePair`]
/// shape: one pair per `(chain, asset, contract_address)` endpoint, with the
/// supported Spark-side variants accumulated into `accepted_assets`.
///
/// Multiple raw routes can exist for the same external chain (e.g.
/// `BTC->USDT-on-tron` and `USDB->USDT-on-tron`), and the caller wants to see
/// one `USDT-on-tron` route advertising both.
fn dedupe_routes(
    routes: &[RouteWithLimits],
    is_send: bool,
    family_filter: Option<CrossChainAddressFamily>,
    contract_filter: Option<&str>,
) -> Vec<CrossChainRoutePair> {
    type Key = (String, String, Option<String>);
    let mut order: Vec<Key> = Vec::new();
    let mut grouped: HashMap<Key, CrossChainRoutePair> = HashMap::new();

    for with_limits in routes
        .iter()
        .filter(|r| route_passes_filters(&r.route, is_send, family_filter, contract_filter))
    {
        let r = &with_limits.route;
        let side = non_spark_side(r, is_send);
        let key: Key = (
            side.chain.clone(),
            side.asset.clone(),
            side.contract_address.clone(),
        );

        // On send, the Spark side is `source`; on receive, it's `destination`.
        // Orchestra's `contract_address` on the Spark side is the bech32m
        // token identifier (`btkn1...`).
        let spark_side = if is_send { &r.source } else { &r.destination };
        let spark_asset = if spark_side.asset.eq_ignore_ascii_case("BTC") {
            Some(SparkAsset::Bitcoin)
        } else {
            // Non-BTC Spark source without a token identifier: defensive skip.
            // Shouldn't happen per current Orchestra behavior.
            spark_side
                .contract_address
                .as_ref()
                .map(|tid| SparkAsset::Token {
                    token_identifier: tid.clone(),
                })
        };

        // The delivery method is the local rail the route moves over: the
        // `source_chain` on send, the `destination_chain` on receive.
        let delivery_method = delivery_method_from_wire(if is_send {
            &r.source_chain
        } else {
            &r.destination_chain
        });

        let entry = grouped.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            side_to_route_pair(side, r.exact_out_eligible)
        });

        if let Some(asset) = spark_asset
            && !entry.accepted_assets.iter().any(|a| a.asset == asset)
        {
            entry.accepted_assets.push(CrossChainAcceptedAsset {
                limits: to_route_limits(&with_limits.limits),
                asset,
            });
        }
        if let Some(method) = delivery_method
            && !entry.delivery_methods.contains(&method)
        {
            entry.delivery_methods.push(method);
        }
    }

    order
        .into_iter()
        .filter_map(|k| grouped.remove(&k))
        .collect()
}

/// Build a [`CrossChainRoutePair`] from one side of an Orchestra [`Route`].
///
/// Chain/asset/identifier/decimals pass through verbatim from the route's
/// non-Spark side — `chain_id` is surfaced so downstream consumers can
/// disambiguate same-name chains.
fn side_to_route_pair(side: &RouteAsset, exact_out_eligible: bool) -> CrossChainRoutePair {
    CrossChainRoutePair {
        provider: CrossChainProvider::Orchestra,
        chain: side.chain.clone(),
        chain_id: side.chain_id.clone(),
        asset: side.asset.clone(),
        contract_address: side.contract_address.clone(),
        decimals: side.decimals,
        exact_out_eligible,
        accepted_assets: Vec::new(),
        delivery_methods: Vec::new(),
        requested_amount: None,
    }
}

#[cfg(test)]
mod tests;
