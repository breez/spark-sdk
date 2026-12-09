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
/// How long past expiry an unpaid Lightning-funded row stays open. A payment
/// made before expiry can settle up to six hours after it
/// (docs.flashnet.xyz/orchestra/onramp), and the extra ten minutes cover the
/// order's status catching up and clock skew.
const LIGHTNING_RECHECK_SECS: u64 = (6 * 60 + 10) * 60;
/// How often a receive row is checked once it is off the every-tick cadence:
/// an expired quote looking for a late deposit (Orchestra reprices those), a
/// funded row re-acquiring a rejected read token through `/submit`, and an
/// unpaid Lightning order.
const RECEIVE_EXPIRED_PROBE_SECS: u64 = 10 * 60;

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
    /// `/quote` with the current affiliate ids and the order tag in place of
    /// `request`'s. A route that takes no fee plan gets no affiliate ids.
    async fn quote(&self, request: &QuoteRequest) -> Result<QuoteResponse, FlashnetError> {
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
            .run(|affiliate_ids| {
                self.client.quote(QuoteRequest {
                    affiliate_ids,
                    affiliate_error_mode: Some(AffiliateErrorMode::Specific),
                    tag: self.attribution.tag(),
                    ..request.clone()
                })
            })
            .await
    }

    /// `/estimate` with the current affiliate ids in place of `request`'s. A
    /// route that takes no fee plan gets no affiliate ids.
    async fn estimate(&self, request: &EstimateRequest) -> Result<EstimateResponse, FlashnetError> {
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
            .run(|affiliate_ids| {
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
        let estimate: EstimateResponse = self.estimate(&request).await?;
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
        let estimate = match self.estimate(&request).await {
            // An on-chain Bitcoin exit has a minimum that must arrive after
            // its fee, which `amount` alone can miss. Twice the amount clears
            // it whenever `amount` does, and the fee there sizes the payment,
            // which is then estimated for its own fee.
            Err(FlashnetError::AmountOutOfRange {
                too_small: true, ..
            }) if moves_one_asset => {
                let doubled = amount.saturating_mul(2);
                request.amount = doubled.to_string();
                let estimate = self.estimate(&request).await?;
                let delivered = parse_amount(&estimate.estimated_out, "estimatedOut")?;
                probe_in = amount.saturating_add(doubled.saturating_sub(delivered));
                request.amount = probe_in.to_string();
                self.estimate(&request).await?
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
            .quote(&QuoteRequest {
                amount: retry_in.to_string(),
                ..request
            })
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
    /// payer funding over Lightning is refunded to `refund_address` if the
    /// order fails before the swap.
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
            .quote(&request)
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
                .run(|affiliate_ids| {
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
            .quote(&request)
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
mod tests {
    use breez_sdk_common::error::ServiceConnectivityError;
    use breez_sdk_common::fiat::{FiatCurrency, Rate};

    use flashnet::orchestra::{ModeLimits, RequestAmountLimits, UsdBounds};

    use super::*;
    use macros::{async_test_all, test_all};

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    #[test_all]
    fn delivery_method_wire_round_trips_case_insensitively() {
        for chain in [
            DeliveryMethod::Spark,
            DeliveryMethod::Lightning,
            DeliveryMethod::Bitcoin,
        ] {
            assert_eq!(
                delivery_method_from_wire(delivery_method_to_wire(chain)),
                Some(chain)
            );
        }
        assert_eq!(
            delivery_method_from_wire("Lightning"),
            Some(DeliveryMethod::Lightning)
        );
        // A receive route's external source chain is not a delivery method.
        assert_eq!(delivery_method_from_wire("base"), None);
    }

    /// A `FiatService` that fails every call. The receive-fee builder uses
    /// it to exercise the quote-time fallback path.
    struct FailingFiat;

    #[macros::async_trait]
    impl FiatService for FailingFiat {
        async fn fetch_fiat_currencies(
            &self,
        ) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
            Err(ServiceConnectivityError::Other("not used".to_string()))
        }
        async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
            Err(ServiceConnectivityError::Other("upstream down".to_string()))
        }
    }

    #[async_test_all]
    async fn build_receive_conversion_info_pulls_quote_time_and_live_fields() {
        let data = OrchestraSwapData {
            quote_id: "q_xyz".to_string(),
            order_id: Some("ord_xyz".to_string()),
            read_token: Some("rt_xyz".to_string()),
            quote_read_token: None,
            recipient_address: "sp1rcv".to_string(),
            spark_invoice: None,
            paid: false,
            source_chain: "ethereum".to_string(),
            source_asset: "USDC".to_string(),
            source_chain_id: Some("1".to_string()),
            source_contract_address: Some("0xUSDC".to_string()),
            source_decimals: 6,
            destination_chain: "spark".to_string(),
            destination_asset: "BTC".to_string(),
            destination_decimals: 8,
            token_identifier: None,
            amount_in: "100".to_string(),             // quote-time
            expected_amount_out: "50000".to_string(), // quote-time
            fee_amount: Some("250".to_string()),      // quote-time
            fee_asset: Some("USDC".to_string()),
            fee_asset_decimals: Some(6),
            expires_at: 1_700_000_120,
            failure: None,
        };
        let order = Order {
            id: "ord_xyz".to_string(),
            status: OrderStatus::Completed,
            kind: Some("order".to_string()),
            quote_id: Some("q_xyz".to_string()),
            source_chain: None,
            source_asset: None,
            source_address: None,
            source_tx_hash: Some("0xeth-tx".to_string()),
            source_tx_vout: None,
            sweep_tx_hash: None,
            destination_chain: None,
            destination_asset: None,
            destination_address: None,
            destination_tx_hash: None,
            deposit_address: None,
            recipient_address: None,
            amount_in: None,
            amount_out: Some("49500".to_string()), // live
            amount_fiat_usd: None,
            amount_fiat_currency: None,
            spot_usd_per_btc: None,
            fee_bps: None,
            fee_amount: None,
            fee_asset: None,
            rounding_fee_amount: None,
            slippage_bps: None,
            flashnet_request_id: None,
            spark_tx_hash: Some("spark-tx-hash".to_string()),
            refund_asset: None,
            refund_amount: None,
            refund_tx_hash: None,
            error_code: None,
            error_message: None,
            total_fee_bps: None,
            total_fee_amount: None,
            created_at: "now".to_string(),
            updated_at: "now".to_string(),
            completed_at: None,
            superseded_by_operation_id: None,
        };
        let ConversionInfo::Orchestra {
            order_id,
            quote_id,
            chain,
            asset,
            recipient_address,
            asset_amount_in,
            estimated_out,
            delivered_amount,
            external_tx_hash,
            status,
            fee_amount,
            service_fee_asset,
            service_fee_asset_decimals,
            ..
        } = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!(order_id, "ord_xyz");
        assert_eq!(quote_id, "q_xyz");
        // chain/asset describe the NON-Spark side (source on receive).
        assert_eq!(chain, "ethereum");
        assert_eq!(asset, "USDC");
        assert_eq!(recipient_address, "sp1rcv");
        assert_eq!(asset_amount_in, Some(100));
        assert_eq!(estimated_out, 50_000);
        assert_eq!(delivered_amount, Some(49_500));
        // Receive: the external side is the source.
        assert_eq!(external_tx_hash.as_deref(), Some("0xeth-tx"));
        assert_eq!(status, ConversionStatus::Completed);
        // The fiat lookup fails, so the fee falls back to the quote's,
        // rescaled from the fee asset (6dp) to the source (6dp).
        assert_eq!(fee_amount, Some(250));
        assert_eq!(service_fee_asset.as_deref(), Some("USDC"));
        assert_eq!(service_fee_asset_decimals, Some(6));
    }

    /// USDB destination: `compute_receive_fee` takes the rescale-and-subtract
    /// branch (no fiat lookup needed since source and destination are both
    /// USD-stable). Realized fee = `amount_in − rescale(amount_out, dst, src)`.
    #[async_test_all]
    async fn build_receive_conversion_info_token_destination_realizes_fee_via_rescale() {
        let data = OrchestraSwapData {
            quote_id: "q_usdb".to_string(),
            order_id: Some("ord_usdb".to_string()),
            read_token: Some("rt_usdb".to_string()),
            quote_read_token: None,
            recipient_address: "sp1rcv".to_string(),
            spark_invoice: None,
            paid: false,
            source_chain: "arbitrum".to_string(),
            source_asset: "USDC".to_string(),
            source_chain_id: Some("42161".to_string()),
            source_contract_address: Some("0xUSDC".to_string()),
            source_decimals: 6,
            destination_chain: "spark".to_string(),
            destination_asset: "USDB".to_string(),
            destination_decimals: 6,
            token_identifier: Some(
                "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87".to_string(),
            ),
            amount_in: "1050000".to_string(),
            expected_amount_out: "1000000".to_string(),
            fee_amount: Some("20000".to_string()), // quote-time estimate, superseded on Completed
            fee_asset: Some("USDC".to_string()),
            fee_asset_decimals: Some(6),
            expires_at: 1_700_000_120,
            failure: None,
        };
        let mut order = Order {
            id: "ord_usdb".to_string(),
            status: OrderStatus::Completed,
            kind: Some("order".to_string()),
            quote_id: Some("q_usdb".to_string()),
            source_chain: None,
            source_asset: None,
            source_address: None,
            source_tx_hash: None,
            source_tx_vout: None,
            sweep_tx_hash: None,
            destination_chain: None,
            destination_asset: None,
            destination_address: None,
            destination_tx_hash: None,
            deposit_address: None,
            recipient_address: None,
            amount_in: Some("1050000".to_string()),
            amount_out: Some("1000000".to_string()),
            amount_fiat_usd: None,
            amount_fiat_currency: None,
            spot_usd_per_btc: None,
            fee_bps: None,
            fee_amount: None,
            fee_asset: None,
            rounding_fee_amount: None,
            slippage_bps: None,
            flashnet_request_id: None,
            spark_tx_hash: Some("spark-tx-hash".to_string()),
            refund_asset: None,
            refund_amount: None,
            refund_tx_hash: None,
            error_code: None,
            error_message: None,
            total_fee_bps: None,
            total_fee_amount: None,
            created_at: "now".to_string(),
            updated_at: "now".to_string(),
            completed_at: None,
            superseded_by_operation_id: None,
        };
        let info = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await;
        match info {
            ConversionInfo::Orchestra {
                fee_amount,
                service_fee_amount,
                ..
            } => {
                // Realized fee = 1_050_000 - rescale(1_000_000, dst=6, src=6) = 50_000.
                assert_eq!(fee_amount, Some(50_000));
                // Quote-time service_fee is preserved separately.
                assert_eq!(service_fee_amount, Some(20_000));
            }
            _ => panic!("expected Orchestra variant"),
        }

        // If delivered > deposit (shouldn't happen, but guards against
        // silent negative fees), compute_receive_fee falls back to the
        // quote-time estimate rather than producing an underflow.
        order.amount_out = Some("2000000".to_string());
        let info = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await;
        match info {
            ConversionInfo::Orchestra { fee_amount, .. } => {
                assert_eq!(fee_amount, Some(20_000));
            }
            _ => panic!("expected Orchestra variant"),
        }
    }

    /// Fixed future timestamp pins the conversion so a TZ regression
    /// surfaces here, not as a UI bug downstream.
    #[test_all]
    fn parse_rfc3339_to_unix_seconds_accepts_future_timestamps() {
        let ts = parse_rfc3339_to_unix_seconds("2099-01-01T00:00:00Z").unwrap();
        assert_eq!(ts, 4_070_908_800);
    }

    /// Malformed input surfaces as a descriptive error, not a panic or a
    /// silent zero.
    #[test_all]
    fn parse_rfc3339_to_unix_seconds_rejects_malformed_input() {
        let err =
            parse_rfc3339_to_unix_seconds("not-a-date").expect_err("malformed input must fail");
        match err {
            SdkError::Generic(msg) => assert!(msg.contains("invalid expires_at"), "{msg}"),
            other => panic!("expected Generic, got {other:?}"),
        }
    }

    fn test_route_asset(chain: &str, chain_id: Option<&str>) -> RouteAsset {
        RouteAsset {
            chain: chain.to_string(),
            asset: "USDC".to_string(),
            contract_address: Some("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48".to_string()),
            decimals: 6,
            chain_id: chain_id.map(str::to_string),
        }
    }

    #[test_all]
    fn side_to_pair_passes_through_chain_id() {
        let side = test_route_asset("base", Some("8453"));
        let pair = side_to_route_pair(&side, true);

        assert_eq!(pair.provider, CrossChainProvider::Orchestra);
        assert_eq!(pair.chain, "base");
        assert_eq!(
            pair.chain_id,
            Some("8453".to_string()),
            "chain_id on the route asset should propagate to the pair"
        );
        assert_eq!(pair.asset, "USDC");
        assert_eq!(
            pair.contract_address.as_deref(),
            Some("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48")
        );
        assert_eq!(pair.decimals, 6);
        assert!(pair.exact_out_eligible);
    }

    #[test_all]
    fn side_to_pair_preserves_missing_chain_id() {
        let side = test_route_asset("solana", None);
        let pair = side_to_route_pair(&side, false);

        assert_eq!(
            pair.chain_id, None,
            "chain_id stays None when the route asset doesn't expose one"
        );
        assert!(!pair.exact_out_eligible);
    }

    // ---- dedupe_routes ----

    fn ra(chain: &str, asset: &str, contract: Option<&str>) -> RouteAsset {
        RouteAsset {
            chain: chain.to_string(),
            asset: asset.to_string(),
            contract_address: contract.map(str::to_string),
            decimals: 6,
            chain_id: None,
        }
    }

    fn route(source: RouteAsset, destination: RouteAsset) -> Route {
        Route {
            source_chain: source.chain.clone(),
            source_asset: source.asset.clone(),
            destination_chain: destination.chain.clone(),
            destination_asset: destination.asset.clone(),
            exact_out_eligible: false,
            source,
            destination,
        }
    }

    fn no_limits() -> RouteLimits {
        RouteLimits {
            order_notional_usd: None,
            exact_in: None,
            constraints: Vec::new(),
        }
    }

    /// Attach empty bounds to routes whose test is about route shape alone.
    fn unlimited(routes: Vec<Route>) -> Vec<RouteWithLimits> {
        routes
            .into_iter()
            .map(|route| RouteWithLimits {
                route,
                limits: no_limits(),
            })
            .collect()
    }

    // ---- to_route_limits / per-asset bounds ----

    /// Shaped after a live `/limits` entry: Orchestra publishes the USD band on
    /// both the route and the `exactIn` leg, and a base-unit floor only on the
    /// legs that have one.
    fn limits(min_amount: Option<&str>, min_usd: &str, max_usd: &str) -> RouteLimits {
        RouteLimits {
            order_notional_usd: Some(UsdBounds {
                min_cents: Some(min_usd.to_string()),
                max_cents: Some(max_usd.to_string()),
            }),
            exact_in: Some(ModeLimits {
                supported: true,
                request_amount: Some(RequestAmountLimits {
                    min_amount_smallest: min_amount.map(str::to_string),
                    max_amount_smallest: None,
                    min_usd_cents: Some(min_usd.to_string()),
                    max_usd_cents: Some(max_usd.to_string()),
                }),
            }),
            constraints: Vec::new(),
        }
    }

    #[test_all]
    fn to_route_limits_reads_both_denominations() {
        let parsed = to_route_limits(&limits(Some("1200"), "80", "8980000"))
            .expect("published bounds should survive");
        assert_eq!(parsed.min_amount, Some(1200));
        assert_eq!(parsed.max_amount, None);
        assert_eq!(parsed.min_usd_cents, Some(80));
        assert_eq!(parsed.max_usd_cents, Some(8_980_000));
    }

    #[test_all]
    fn to_route_limits_falls_back_to_the_route_level_usd_band() {
        // No `exactIn` leg: the route-level notional band still applies.
        let mut raw = limits(None, "500", "1200000000");
        raw.exact_in = None;
        let parsed = to_route_limits(&raw).expect("route-level band should survive");
        assert_eq!(parsed.min_usd_cents, Some(500));
        assert_eq!(parsed.max_usd_cents, Some(1_200_000_000));
        assert_eq!(parsed.min_amount, None);
    }

    #[test_all]
    fn to_route_limits_is_none_when_nothing_is_published() {
        assert!(to_route_limits(&no_limits()).is_none());
    }

    #[test_all]
    fn to_route_limits_drops_unparseable_values() {
        let mut raw = limits(Some("not-a-number"), "80", "8980000");
        raw.order_notional_usd = None;
        let parsed = to_route_limits(&raw).expect("the USD band should still survive");
        assert_eq!(parsed.min_amount, None, "garbage must not fail discovery");
        assert_eq!(parsed.min_usd_cents, Some(80));
    }

    #[test_all]
    fn dedupe_routes_keeps_bounds_per_spark_asset() {
        // Live shape: the same external endpoint carries a sats dust floor when
        // moved as BTC and none when moved as a token.
        let usdb = "btkn1usdb_contract";
        let routes = vec![
            RouteWithLimits {
                route: route(
                    ra("spark", "BTC", None),
                    ra("tron", "USDT", Some("TXYZtronUsdt")),
                ),
                limits: limits(Some("1200"), "80", "8980000"),
            },
            RouteWithLimits {
                route: route(
                    ra("spark", "USDB", Some(usdb)),
                    ra("tron", "USDT", Some("TXYZtronUsdt")),
                ),
                limits: limits(None, "80", "8980000"),
            },
        ];

        let pairs = dedupe_routes(&routes, true, None, None);

        assert_eq!(pairs.len(), 1);
        let pair = &pairs[0];
        let btc = pair
            .limits_for(&SparkAsset::Bitcoin)
            .expect("BTC publishes bounds");
        assert_eq!(btc.min_amount, Some(1200), "sats dust floor");
        let token = pair
            .limits_for(&SparkAsset::Token {
                token_identifier: usdb.to_string(),
            })
            .expect("token publishes bounds");
        assert_eq!(token.min_amount, None, "token has no dust floor");
        assert_eq!(token.min_usd_cents, Some(80));
    }

    #[test_all]
    fn attach_route_limits_fills_in_the_published_bound() {
        let pairs = dedupe_routes(
            &[RouteWithLimits {
                route: route(
                    ra("spark", "BTC", None),
                    ra("tron", "USDT", Some("TXYZtronUsdt")),
                ),
                limits: limits(Some("1200"), "80", "8980000"),
            }],
            true,
            None,
            None,
        );

        let enriched = attach_route_limits(
            SdkError::cross_chain_amount_out_of_range(
                "Amount too small".to_string(),
                true,
                None,
                None,
            ),
            &pairs[0],
            &SparkAsset::Bitcoin,
        );

        let SdkError::CrossChainAmountOutOfRange {
            bound_amount,
            bound_usd_cents,
            ..
        } = enriched
        else {
            panic!("variant must be preserved");
        };
        assert_eq!(bound_amount, Some(1200));
        assert_eq!(bound_usd_cents, Some(80));
    }

    #[test_all]
    fn attach_route_limits_leaves_other_errors_alone() {
        let pairs = dedupe_routes(
            &unlimited(vec![route(
                ra("spark", "BTC", None),
                ra("tron", "USDT", Some("TXYZtronUsdt")),
            )]),
            true,
            None,
            None,
        );
        let untouched = attach_route_limits(
            SdkError::NetworkError("boom".to_string()),
            &pairs[0],
            &SparkAsset::Bitcoin,
        );
        assert!(matches!(untouched, SdkError::NetworkError(_)));
    }

    #[test_all]
    fn dedupe_routes_keeps_bounds_on_the_receive_side_too() {
        // On receive the Spark side is the destination, so the bounds land on
        // the Spark-side asset even though Orchestra quotes them against the
        // external source leg.
        let routes = vec![RouteWithLimits {
            route: route(
                ra("arbitrum", "USDC", Some("0xUSDC")),
                ra("spark", "USDB", Some("btkn1usdb")),
            ),
            limits: limits(None, "80", "8980000"),
        }];

        let pairs = dedupe_routes(&routes, false, None, None);

        assert_eq!(pairs.len(), 1);
        assert_eq!(
            pairs[0].chain, "arbitrum",
            "the pair names the external side"
        );
        let bounds = pairs[0]
            .limits_for(&SparkAsset::Token {
                token_identifier: "btkn1usdb".to_string(),
            })
            .expect("bounds keyed by the Spark-side asset");
        assert_eq!(bounds.min_usd_cents, Some(80));
    }

    #[test_all]
    fn dedupe_routes_accumulates_source_variants() {
        // Same external endpoint (tron/USDT) fronted by two Spark sources
        // (BTC and a USDB token). Caller should see one pair with both
        // variants in `accepted_assets`.
        let usdb_contract = "btkn1usdb_contract";
        let routes = vec![
            route(
                ra("spark", "BTC", None),
                ra("tron", "USDT", Some("TXYZtronUsdt")),
            ),
            route(
                ra("spark", "USDB", Some(usdb_contract)),
                ra("tron", "USDT", Some("TXYZtronUsdt")),
            ),
        ];

        let pairs = dedupe_routes(&unlimited(routes), true, None, None);

        assert_eq!(
            pairs.len(),
            1,
            "same external endpoint must dedup to one pair"
        );
        let p = &pairs[0];
        assert_eq!(p.chain, "tron");
        assert_eq!(p.asset, "USDT");
        assert!(p.accepts_asset(&SparkAsset::Bitcoin));
        assert!(p.accepts_asset(&SparkAsset::Token {
            token_identifier: usdb_contract.to_string(),
        }));
        // A Spark-sourced send reports Spark as the delivery method.
        assert_eq!(p.delivery_methods, vec![DeliveryMethod::Spark]);
    }

    #[test_all]
    fn dedupe_routes_accumulates_buy_source_chains() {
        // One buy destination (base/USDC) reachable from both a Lightning and a
        // Bitcoin source dedups to a single pair listing both delivery methods.
        let routes = vec![
            route(
                ra("lightning", "BTC", None),
                ra("base", "USDC", Some("0xUSDC")),
            ),
            route(
                ra("bitcoin", "BTC", None),
                ra("base", "USDC", Some("0xUSDC")),
            ),
        ];

        let pairs = dedupe_routes(&unlimited(routes), true, None, None);

        assert_eq!(pairs.len(), 1);
        let p = &pairs[0];
        assert!(p.delivery_methods.contains(&DeliveryMethod::Lightning));
        assert!(p.delivery_methods.contains(&DeliveryMethod::Bitcoin));
        assert_eq!(p.delivery_methods.len(), 2);
    }

    #[test_all]
    fn dedupe_routes_receive_delivery_method_is_spark() {
        // Receiving into Spark reports Spark as the delivery method, not the
        // external source chain.
        let routes = vec![route(
            ra("base", "USDC", Some("0xUSDC")),
            ra("spark", "BTC", None),
        )];

        let pairs = dedupe_routes(&unlimited(routes), false, None, None);

        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].delivery_methods, vec![DeliveryMethod::Spark]);
    }

    #[test_all]
    fn dedupe_routes_receive_delivery_method_is_lightning() {
        let routes = vec![route(
            ra("solana", "USDT", Some("Es9vMFrz")),
            ra("lightning", "BTC", None),
        )];

        let pairs = dedupe_routes(&unlimited(routes), false, None, None);

        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].delivery_methods, vec![DeliveryMethod::Lightning]);
        assert!(pairs[0].accepts_asset(&SparkAsset::Bitcoin));
    }

    #[test_all]
    fn dedupe_routes_drops_local_rail_external_side() {
        let routes = vec![
            route(
                ra("spark", "USDB", Some("btkn1usdb")),
                ra("lightning", "BTC", None),
            ),
            route(ra("bitcoin", "BTC", None), ra("lightning", "BTC", None)),
            route(
                ra("base", "USDC", Some("0xUSDC")),
                ra("lightning", "BTC", None),
            ),
        ];

        let pairs = dedupe_routes(&unlimited(routes), false, None, None);

        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].chain, "base");
    }

    #[test_all]
    fn dedupe_routes_separates_different_endpoints() {
        let routes = vec![
            route(ra("spark", "BTC", None), ra("tron", "USDT", Some("TXYZ1"))),
            route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xABC"))),
        ];

        let pairs = dedupe_routes(&unlimited(routes), true, None, None);

        assert_eq!(pairs.len(), 2);
        // Insertion order preserved.
        assert_eq!(pairs[0].chain, "tron");
        assert_eq!(pairs[0].asset, "USDT");
        assert_eq!(pairs[1].chain, "base");
        assert_eq!(pairs[1].asset, "USDC");
    }

    #[test_all]
    fn dedupe_routes_applies_contract_filter() {
        let routes = vec![
            route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA"))),
            route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xBBB"))),
        ];

        let pairs = dedupe_routes(&unlimited(routes), true, None, Some("0xBBB"));

        assert_eq!(pairs.len(), 1, "contract filter narrows the result set");
        assert_eq!(pairs[0].contract_address.as_deref(), Some("0xBBB"));
    }

    #[test_all]
    fn dedupe_routes_receive_swaps_spark_side() {
        // For receives, the non-Spark side is the *source* and the Spark
        // side is the *destination*. The same dedup logic should group
        // by the source side.
        let routes = vec![
            route(ra("base", "USDC", Some("0xABC")), ra("spark", "BTC", None)),
            route(
                ra("base", "USDC", Some("0xABC")),
                ra("spark", "USDB", Some("btkn1usdb")),
            ),
        ];

        let pairs = dedupe_routes(&unlimited(routes), false, None, None);

        assert_eq!(pairs.len(), 1, "receive dedup groups by source side");
        assert_eq!(pairs[0].chain, "base");
        assert!(pairs[0].accepts_asset(&SparkAsset::Bitcoin));
        assert!(pairs[0].accepts_asset(&SparkAsset::Token {
            token_identifier: "btkn1usdb".to_string(),
        }));
    }

    // ---- route_passes_filters ----

    #[test_all]
    fn route_passes_filters_accepts_when_both_filters_none() {
        let r = route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA")));
        assert!(route_passes_filters(&r, true, None, None));
    }

    #[test_all]
    fn route_passes_filters_contract_filter_rejects_mismatch() {
        let r = route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA")));
        assert!(!route_passes_filters(&r, true, None, Some("0xBBB")));
        assert!(route_passes_filters(&r, true, None, Some("0xAAA")));
    }

    #[test_all]
    fn route_passes_filters_family_filter_evm_matches_via_contract_address() {
        // EVM family matches when the contract_address parses as EVM hex.
        let r = route(
            ra("spark", "BTC", None),
            ra(
                "arbitrum",
                "USDT",
                Some("0x1234567890123456789012345678901234567890"),
            ),
        );
        assert!(route_passes_filters(
            &r,
            true,
            Some(CrossChainAddressFamily::Evm),
            None
        ));
    }

    #[test_all]
    fn route_passes_filters_family_filter_evm_matches_a_token_by_its_chain_id() {
        // HyperCore names USDC by index, not by an EVM address.
        let hypercore_usdc = RouteAsset {
            chain_id: Some("1337".to_string()),
            ..ra(
                "hypercore",
                "USDC",
                Some("0x00000000000000000000000000000000"),
            )
        };
        let r = route(ra("spark", "BTC", None), hypercore_usdc);
        let evm = Some(CrossChainAddressFamily::Evm);
        assert!(route_passes_filters(&r, true, evm, None));
        assert!(!route_passes_filters(
            &r,
            true,
            Some(CrossChainAddressFamily::Solana),
            None
        ));

        // A native coin is matched by its chain's name alone.
        let base_eth = RouteAsset {
            chain_id: Some("8453".to_string()),
            ..ra("base", "ETH", None)
        };
        assert!(!route_passes_filters(
            &route(ra("lightning", "BTC", None), base_eth),
            true,
            evm,
            None
        ));
    }

    #[test_all]
    fn route_passes_filters_family_filter_rejects_wrong_family() {
        // Tron chain shouldn't match Solana family.
        let r = route(
            ra("spark", "BTC", None),
            ra("tron", "USDT", Some("TXYZtronUsdt")),
        );
        assert!(!route_passes_filters(
            &r,
            true,
            Some(CrossChainAddressFamily::Solana),
            None
        ));
    }

    #[test_all]
    fn route_passes_filters_rejects_same_chain_route() {
        // Orchestra advertises on-Spark AMM swaps (spark→spark) alongside
        // cross-chain bridges; those must not appear in the receive list.
        let r = route(
            ra(
                "spark",
                "USDB",
                Some("btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87"),
            ),
            ra("spark", "BTC", None),
        );
        assert!(!route_passes_filters(&r, false, None, None));
        assert!(!route_passes_filters(&r, true, None, None));
    }

    #[test_all]
    fn route_passes_filters_both_filters_must_match() {
        let r = route(
            ra("spark", "BTC", None),
            ra(
                "arbitrum",
                "USDT",
                Some("0x1234567890123456789012345678901234567890"),
            ),
        );
        // Family matches but contract doesn't → reject.
        assert!(!route_passes_filters(
            &r,
            true,
            Some(CrossChainAddressFamily::Evm),
            Some("0xdeadbeef")
        ));
        // Both match → accept.
        assert!(route_passes_filters(
            &r,
            true,
            Some(CrossChainAddressFamily::Evm),
            Some("0x1234567890123456789012345678901234567890")
        ));
    }

    // ---- with_orchestra_info ----

    fn dummy_payment(method: crate::PaymentMethod, details: PaymentDetails) -> crate::Payment {
        crate::Payment {
            id: "p1".to_string(),
            payment_type: crate::PaymentType::Send,
            status: crate::PaymentStatus::Completed,
            amount: 1_000,
            fees: 0,
            timestamp: 100,
            method,
            details: Some(details),
            conversion_details: None,
        }
    }

    #[test_all]
    fn with_orchestra_info_injects_into_spark_details_and_preserves_status() {
        let original_details = PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        };
        let payment = dummy_payment(crate::PaymentMethod::Spark, original_details);
        let info = orchestra_info("ord1", "q1");

        let out = payment_with_conversion_info(payment, Some(info));

        // Status reflects the local Spark transfer (already settled by the
        // time we reach the fallback); cross-chain pending lives in
        // conversion_info.status.
        assert_eq!(out.status, crate::PaymentStatus::Completed);
        assert!(matches!(
            out.details,
            Some(PaymentDetails::Spark {
                conversion_info: Some(ConversionInfo::Orchestra { .. }),
                ..
            })
        ));
    }

    #[test_all]
    fn with_orchestra_info_preserves_spark_invoice_and_htlc_details() {
        // Defensive: invoice_details / htlc_details on Spark payments must
        // not be wiped by the override.
        let original_details = PaymentDetails::Spark {
            invoice_details: Some(crate::SparkInvoicePaymentDetails {
                description: Some("preserved".to_string()),
                invoice: "inv".to_string(),
            }),
            htlc_details: None,
            conversion_info: None,
        };
        let payment = dummy_payment(crate::PaymentMethod::Spark, original_details);

        let out = payment_with_conversion_info(payment, None);

        if let Some(PaymentDetails::Spark {
            invoice_details, ..
        }) = out.details
        {
            assert_eq!(
                invoice_details.and_then(|d| d.description).as_deref(),
                Some("preserved")
            );
        } else {
            panic!("expected Spark details");
        }
    }

    #[test_all]
    fn with_orchestra_info_injects_into_token_details_and_preserves_metadata() {
        let original_details = PaymentDetails::Token {
            metadata: crate::PaymentTokenMetadata {
                identifier: "btkn1usdb".to_string(),
                issuer_public_key: "issuer".to_string(),
                name: "Bitcoin USD".to_string(),
                ticker: "USDB".to_string(),
                decimals: 6,
                max_supply: 0,
                is_freezable: true,
            },
            tx_hash: "hash".to_string(),
            tx_type: crate::TokenTransactionType::Transfer,
            invoice_details: None,
            conversion_info: None,
        };
        let payment = dummy_payment(crate::PaymentMethod::Token, original_details);
        let info = orchestra_info("ord1", "q1");

        let out = payment_with_conversion_info(payment, Some(info));

        // Top-level status reflects the local Token transfer.
        assert_eq!(out.status, crate::PaymentStatus::Completed);
        if let Some(PaymentDetails::Token {
            metadata,
            conversion_info,
            ..
        }) = out.details
        {
            // Real metadata fetched via the shared helper is preserved.
            assert_eq!(metadata.ticker, "USDB");
            assert_eq!(metadata.decimals, 6);
            assert!(matches!(
                conversion_info,
                Some(ConversionInfo::Orchestra { .. })
            ));
        } else {
            panic!("expected Token details");
        }
    }

    // ---- apply_terminal_status ----

    #[test_all]
    fn a_spark_deposit_is_named_by_the_payment_id() {
        let payment = dummy_payment(
            crate::PaymentMethod::Spark,
            PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: None,
            },
        );
        assert_eq!(
            deposit_submit_identity(&payment),
            Some(("p1".to_string(), true))
        );
    }

    #[test_all]
    fn a_token_deposit_is_named_by_its_transaction_hash() {
        // Not the payment id, which carries the output index: the server keyed
        // the deposit on the hash alone.
        let mut payment = dummy_payment(
            crate::PaymentMethod::Token,
            PaymentDetails::Token {
                metadata: crate::PaymentTokenMetadata {
                    identifier: "token123".to_string(),
                    issuer_public_key: "02abcdef".to_string(),
                    name: "Test Token".to_string(),
                    ticker: "TTK".to_string(),
                    decimals: 6,
                    max_supply: 0,
                    is_freezable: false,
                },
                tx_hash: "abc123".to_string(),
                tx_type: crate::TokenTransactionType::Transfer,
                invoice_details: None,
                conversion_info: None,
            },
        );
        payment.id = "abc123:0".to_string();
        assert_eq!(
            deposit_submit_identity(&payment),
            Some(("abc123".to_string(), false))
        );
    }

    #[test_all]
    fn a_recovered_order_replaces_the_empty_one() {
        let info = orchestra_info("", "q1");
        let updated =
            with_submitted_order(&info, "ord9".to_string(), Some("rt_new".to_string())).unwrap();
        let ConversionInfo::Orchestra {
            order_id,
            read_token,
            quote_id,
            estimated_out,
            status,
            ..
        } = updated
        else {
            panic!("not an Orchestra conversion");
        };
        assert_eq!(order_id, "ord9");
        assert_eq!(read_token.as_deref(), Some("rt_new"));
        // Everything else is carried, not rebuilt.
        assert_eq!(quote_id, "q1");
        assert_eq!(estimated_out, 1_000_000);
        assert_eq!(status, ConversionStatus::Pending);
    }

    #[test_all]
    fn a_recovered_order_survives_the_terminal_update() {
        // The terminal update rebuilds the conversion from what it is handed,
        // so handing it the pre-submit one writes the empty order id back over
        // the recovered one.
        let info = orchestra_info("", "q1");
        let recovered =
            with_submitted_order(&info, "ord9".to_string(), Some("rt".to_string())).unwrap();
        let resp = status_response(OrderStatus::Completed, Some("969311"));

        let metadata = apply_terminal_status(&recovered, &resp).expect("terminal");
        let Some(ConversionInfo::Orchestra {
            order_id,
            read_token,
            delivered_amount,
            status,
            ..
        }) = metadata.conversion_info
        else {
            panic!("not an Orchestra conversion");
        };
        assert_eq!(order_id, "ord9");
        assert_eq!(read_token.as_deref(), Some("rt"));
        assert_eq!(delivered_amount, Some(969_311));
        assert_eq!(status, ConversionStatus::Completed);
    }

    #[test_all]
    fn a_stale_credential_is_dropped_but_the_order_kept() {
        // Only the token lapses across an expiry, and a fresh one is minted
        // against the same order.
        let mut info = orchestra_info("ord9", "q1");
        if let ConversionInfo::Orchestra { read_token, .. } = &mut info {
            *read_token = Some("expired".to_string());
        }

        let updated = without_read_token(&info).unwrap();
        let ConversionInfo::Orchestra {
            order_id,
            read_token,
            ..
        } = updated
        else {
            panic!("not an Orchestra conversion");
        };
        assert_eq!(order_id, "ord9");
        assert!(read_token.is_none());
    }

    #[test_all]
    fn only_a_rejected_token_drops_the_token() {
        // A transport failure or a 5xx says nothing about the token, and
        // discarding it there would resubmit on every unrelated blip.
        assert!(is_invalid_read_token(&FlashnetError::Network {
            reason: "Read-token is malformed, expired, or not bound to this order and key."
                .to_string(),
            code: Some(403),
        }));
        for code in [400, 401, 404, 429, 500, 503] {
            assert!(
                !is_invalid_read_token(&FlashnetError::Network {
                    reason: "no".to_string(),
                    code: Some(code),
                }),
                "{code} should not drop the token"
            );
        }
        assert!(!is_invalid_read_token(&FlashnetError::Generic(
            "boom".to_string()
        )));
    }

    /// `/v1/orchestration/quote` for a $50 spark/USDB send to external USDC,
    /// with the fee fields the SDK reads.
    fn usdb_send_quote(
        rounding: &str,
        total: &str,
        fee_asset_details: Option<serde_json::Value>,
    ) -> QuoteResponse {
        let mut json = serde_json::json!({
            "quoteId": "q_1", "depositAddress": "spark1dep", "amountIn": "50000000",
            "estimatedOut": "49850000", "feeAmount": "50000", "appFeeAmount": "49950",
            "roundingFeeAmount": rounding, "totalFeeAmount": total, "feeAsset": "USDC",
            "feeBps": 10, "route": ["USDB", "USDC"], "expiresAt": "2026-09-23T07:08:28.560Z",
        });
        if let Some(details) = fee_asset_details {
            json["feeAssetDetails"] = details;
        }
        serde_json::from_value(json).unwrap()
    }

    fn solana_usdc_details() -> serde_json::Value {
        serde_json::json!({
            "chain": "solana", "asset": "USDC", "decimals": 6,
            "contractAddress": "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
            "chainId": "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp",
        })
    }

    #[test_all]
    fn fee_denomination_maps_btc_to_sats() {
        let mut quote = usdb_send_quote("0", "57", None);
        quote.fee_asset = "BTC".to_string();
        assert_eq!(fee_denomination(&quote), (None, None));
    }

    #[test_all]
    fn fee_denomination_reads_decimals_from_fee_asset_details() {
        let quote = usdb_send_quote("5930", "105880", Some(solana_usdc_details()));
        assert_eq!(
            fee_denomination(&quote),
            (Some("USDC".to_string()), Some(6))
        );
        let quote = usdb_send_quote("5930", "105880", None);
        assert_eq!(fee_denomination(&quote), (Some("USDC".to_string()), None));
    }

    #[test_all]
    fn service_fee_rescales_rounding_reported_in_bsc_units() {
        // Live BSC quote: 50000 + 5119000000000000 + 49950. The rounding fee is
        // 0.005119 USDC at the destination's 18dp.
        let quote = usdb_send_quote(
            "5119000000000000",
            "5119000000099950",
            Some(solana_usdc_details()),
        );
        assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 105_069);
    }

    #[test_all]
    fn service_fee_rescales_rounding_reported_in_hypercore_units() {
        // Live HyperCore quote: 50000 + 882300 + 49950, rounding at 8dp.
        let quote = usdb_send_quote("882300", "982250", Some(solana_usdc_details()));
        assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 108_773);
    }

    #[test_all]
    fn service_fee_keeps_total_when_rounding_is_already_in_fee_units() {
        // A 6dp destination, and a BSC quote once the rounding fee is in
        // `feeAsset` units: both already sum correctly.
        let details = Some(solana_usdc_details());
        let quote = usdb_send_quote("5930", "316577", details.clone());
        assert_eq!(service_fee_from_quote(&quote, "USDC", 6).unwrap(), 316_577);
        let quote = usdb_send_quote("5034", "104984", details);
        assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 104_984);
    }

    #[test_all]
    fn service_fee_keeps_a_corrected_total_with_raw_rounding() {
        // Upstream fixes `totalFeeAmount` but keeps `roundingFeeAmount` in
        // destination units: the total no longer contains the raw value.
        let details = Some(solana_usdc_details());
        let quote = usdb_send_quote("882300", "108773", details.clone());
        assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 108_773);
        let quote = usdb_send_quote("5119000000000000", "105069", details);
        assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 105_069);
    }

    #[test_all]
    fn service_fee_rescales_rounding_alongside_other_components() {
        let mut quote = usdb_send_quote(
            "5119000000000000",
            "5119000000360597",
            Some(solana_usdc_details()),
        );
        quote.network_cost_amount = Some("260647".to_string());
        assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 365_716);
    }

    #[test_all]
    fn service_fee_keeps_total_with_an_unknown_component() {
        // The components don't add up to the total, so the raw rounding may
        // not be in it.
        let quote = usdb_send_quote(
            "5119000000000000",
            "5119000000360597",
            Some(solana_usdc_details()),
        );
        assert_eq!(
            service_fee_from_quote(&quote, "USDC", 18).unwrap(),
            5_119_000_000_360_597
        );
    }

    #[test_all]
    fn service_fee_keeps_total_for_a_btc_destination() {
        // Sats are not cents, so a BTC destination's rounding isn't rescaled
        // at par even when it looks like the bug.
        let quote = usdb_send_quote("882300", "982250", Some(solana_usdc_details()));
        assert_eq!(service_fee_from_quote(&quote, "BTC", 8).unwrap(), 982_250);
    }

    #[test_all]
    fn service_fee_keeps_total_on_an_unparseable_component() {
        let details = Some(solana_usdc_details());
        let quote = usdb_send_quote("0.0", "982250", details.clone());
        assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 982_250);
        let mut quote = usdb_send_quote("882300", "982250", details);
        quote.network_cost_amount = Some(String::new());
        assert_eq!(service_fee_from_quote(&quote, "USDC", 8).unwrap(), 982_250);
    }

    #[test_all]
    fn service_fee_keeps_total_without_fee_decimals_or_for_sats() {
        let quote = usdb_send_quote("5119000000000000", "5119000000099950", None);
        assert_eq!(
            service_fee_from_quote(&quote, "USDC", 18).unwrap(),
            5_119_000_000_099_950
        );

        let mut quote = usdb_send_quote("0", "57", Some(solana_usdc_details()));
        quote.fee_asset = "BTC".to_string();
        assert_eq!(service_fee_from_quote(&quote, "USDC", 18).unwrap(), 57);
    }

    fn receive_estimate(fee_asset_details: Option<serde_json::Value>) -> EstimateResponse {
        let mut json = serde_json::json!({
            "estimatedOut": "57525", "feeAmount": "49855", "feeBps": 10,
            "totalFeeAmount": "49855", "feeAsset": "USDC", "route": ["USDC", "USDB", "BTC"],
        });
        if let Some(details) = fee_asset_details {
            json["feeAssetDetails"] = details;
        }
        serde_json::from_value(json).unwrap()
    }

    #[test_all]
    fn base_fee_pad_rescales_to_source_decimals() {
        // bsc/USDC deposits are 18dp, the fee is USDC on Solana at 6dp.
        let estimate = receive_estimate(Some(solana_usdc_details()));
        assert_eq!(
            base_fee_pad(&estimate, "USDC", 18).unwrap(),
            49_855_000_000_000_000
        );
        assert_eq!(base_fee_pad(&estimate, "USDC", 6).unwrap(), 49_855);
    }

    #[test_all]
    fn base_fee_pad_without_details_or_in_another_asset() {
        let estimate = receive_estimate(None);
        assert_eq!(base_fee_pad(&estimate, "USDC", 18).unwrap(), 49_855);
        assert_eq!(base_fee_pad(&estimate, "USDT", 18).unwrap(), 0);
    }

    fn completed_receive_order() -> Order {
        serde_json::from_value(serde_json::json!({
            "id": "ord_bsc", "status": "completed", "sparkTxHash": "spark-tx-hash",
            "createdAt": "now", "updatedAt": "now",
        }))
        .unwrap()
    }

    fn bsc_receive_data() -> OrchestraSwapData {
        OrchestraSwapData {
            source_chain: "bsc".to_string(),
            source_asset: "USDT".to_string(),
            source_chain_id: Some("56".to_string()),
            source_contract_address: Some("0x55d398326f99059ff775485246999027b3197955".to_string()),
            source_decimals: 18,
            amount_in: "50000000000000000000".to_string(),
            fee_amount: Some("49855".to_string()),
            ..receive_swap_data()
        }
    }

    #[async_test_all]
    async fn receive_conversion_info_labels_fee_with_the_fee_asset() {
        // The order has no `amountOut`, so the realized fee cannot be computed
        // and the quote fee (USDC at 6dp) is rescaled to the 18dp source.
        let info = build_orchestra_receive_conversion_info(
            &bsc_receive_data(),
            &completed_receive_order(),
            &FailingFiat,
        )
        .await;
        let ConversionInfo::Orchestra {
            asset,
            asset_decimals,
            fee_amount,
            service_fee_amount,
            service_fee_asset,
            service_fee_asset_decimals,
            ..
        } = info
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!(asset, "USDT");
        assert_eq!(asset_decimals, 18);
        assert_eq!(fee_amount, Some(49_855_000_000_000_000));
        assert_eq!(service_fee_amount, Some(49_855));
        assert_eq!(service_fee_asset.as_deref(), Some("USDC"));
        assert_eq!(service_fee_asset_decimals, Some(6));
    }

    #[async_test_all]
    async fn receive_conversion_info_for_a_row_without_the_fee_asset() {
        let data = OrchestraSwapData {
            fee_asset: None,
            fee_asset_decimals: None,
            ..bsc_receive_data()
        };
        let info = build_orchestra_receive_conversion_info(
            &data,
            &completed_receive_order(),
            &FailingFiat,
        )
        .await;
        let ConversionInfo::Orchestra {
            fee_amount,
            service_fee_asset,
            service_fee_asset_decimals,
            ..
        } = info
        else {
            panic!("expected Orchestra variant");
        };
        // The fee's units are unknown, so it isn't reported in source units.
        assert_eq!(fee_amount, None);
        assert_eq!(service_fee_asset.as_deref(), Some("USDT"));
        assert_eq!(service_fee_asset_decimals, None);
    }

    fn receive_swap_data() -> OrchestraSwapData {
        OrchestraSwapData {
            quote_id: "q_xyz".to_string(),
            order_id: None,
            read_token: None,
            quote_read_token: None,
            recipient_address: "sp1rcv".to_string(),
            spark_invoice: None,
            paid: false,
            source_chain: "ethereum".to_string(),
            source_asset: "USDC".to_string(),
            source_chain_id: Some("1".to_string()),
            source_contract_address: Some("0xUSDC".to_string()),
            source_decimals: 6,
            destination_chain: "spark".to_string(),
            destination_asset: "BTC".to_string(),
            destination_decimals: 8,
            token_identifier: None,
            amount_in: "100".to_string(),
            expected_amount_out: "50000".to_string(),
            fee_amount: Some("250".to_string()),
            fee_asset: Some("USDC".to_string()),
            fee_asset_decimals: Some(6),
            expires_at: 1_700_000_120,
            failure: None,
        }
    }

    fn stored_receive_row(data: &OrchestraSwapData) -> crate::StoredCrossChainSwap {
        crate::StoredCrossChainSwap {
            provider: super::storage_adapter::PROVIDER_TAG_ORCHESTRA.to_string(),
            id: data.quote_id.clone(),
            is_terminal: false,
            updated_at: 0,
            data: serde_json::to_string(data).unwrap(),
            secrets: String::new(),
        }
    }

    #[test_all]
    fn a_rate_limit_is_not_read_as_a_missing_deposit() {
        // The probe treats 4xx as "the deposit isn't there yet", but a 429 is
        // the provider throttling us and deserves a louder log.
        for code in [400, 404] {
            assert!(
                is_expected_no_deposit_error(&FlashnetError::Network {
                    reason: "invalid_tx_hash".to_string(),
                    code: Some(code),
                }),
                "{code} should read as no deposit yet"
            );
        }
        assert!(is_expected_no_deposit_error(
            &FlashnetError::InvalidRequest {
                reason: "No deposit found".to_string(),
                code: 400,
            }
        ));
        // A rejected key or read token is not a quote waiting on its deposit,
        // and must not log at debug as one.
        for code in [401, 403, 429, 500, 503] {
            assert!(
                !is_expected_no_deposit_error(&FlashnetError::Network {
                    reason: "throttled".to_string(),
                    code: Some(code),
                }),
                "{code} should surface as a provider issue"
            );
        }
    }

    #[test_all]
    fn an_expired_quote_is_probed_on_the_slower_clock() {
        // A live quote never reaches the backoff: it is probed every tick.
        let mut data = receive_swap_data();
        data.expires_at = u64::MAX;
        assert!(!is_past_quote_expiry(&data));

        data.expires_at = 1_000;
        assert!(is_past_quote_expiry(&data));

        // A quote the clock has never seen is due at once: a restart drops the
        // clock, and one probe per row is the price of not persisting it.
        assert!(is_probe_due_at(None, 1_000));

        // Otherwise, only once the window since the last probe has elapsed.
        assert!(!is_probe_due_at(
            Some(1_000),
            1_000 + RECEIVE_EXPIRED_PROBE_SECS - 1
        ));
        assert!(is_probe_due_at(
            Some(1_000),
            1_000 + RECEIVE_EXPIRED_PROBE_SECS
        ));
    }

    #[test_all]
    fn a_pass_visits_live_then_least_recently_checked_rows() {
        let now = 10_000;
        let row = |quote_id: &str, expires_at: u64| {
            let mut data = receive_swap_data();
            data.quote_id = quote_id.to_string();
            data.expires_at = expires_at;
            data
        };
        let rows = [
            row("q_checked_long_ago", 1_000),
            row("q_checked_recently", 2_000),
            row("q_live", now + 60),
            row("q_unchecked_old", 3_000),
            row("q_unchecked_new", 4_000),
        ];
        let mut probe_clock = HashMap::new();
        probe_clock.insert("q_checked_long_ago".to_string(), 5_000);
        probe_clock.insert("q_checked_recently".to_string(), 9_000);
        probe_clock.insert("q_live".to_string(), 9_990);

        let mut ordered: Vec<_> = rows.iter().collect();
        ordered.sort_by_key(|data| receive_poll_priority(data, &probe_clock, now));
        let ids: Vec<_> = ordered.iter().map(|d| d.quote_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "q_live",
                "q_unchecked_new",
                "q_unchecked_old",
                "q_checked_long_ago",
                "q_checked_recently",
            ]
        );
    }

    #[test_all]
    fn only_order_not_found_reads_as_a_quote_without_a_deposit() {
        let err = |reason: &str, code| FlashnetError::Network {
            reason: reason.to_string(),
            code: Some(code),
        };
        assert!(is_quote_not_ordered_error(&err("Order not found", 404)));
        assert!(is_quote_not_ordered_error(&FlashnetError::InvalidRequest {
            reason: "Order not found".to_string(),
            code: 404,
        }));
        // A 404 for anything else is a misrouted request, not a missing deposit.
        assert!(!is_quote_not_ordered_error(&err("Not Found", 404)));
        assert!(!is_quote_not_ordered_error(&err("Order not found", 400)));
    }

    #[test_all]
    fn only_a_429_reads_as_throttling() {
        assert!(is_rate_limited(&FlashnetError::Network {
            reason: "Too many requests from this client".to_string(),
            code: Some(429),
        }));
        for code in [400, 403, 500] {
            assert!(!is_rate_limited(&FlashnetError::Network {
                reason: "other".to_string(),
                code: Some(code),
            }));
        }
    }

    #[test_all]
    fn a_probe_clock_entry_dies_with_its_row() {
        let mut probe_clock = HashMap::new();
        record_probe(&mut probe_clock, "q_live");
        record_probe(&mut probe_clock, "q_gone");

        let mut live = receive_swap_data();
        live.quote_id = "q_live".to_string();
        let active = vec![(stored_receive_row(&live), live)];
        prune_probe_clock(&mut probe_clock, &active);

        assert!(!is_probe_due(&probe_clock, "q_live"));
        // The row is gone, so its entry no longer holds off a probe.
        assert!(is_probe_due(&probe_clock, "q_gone"));
    }

    #[test_all]
    fn a_failed_payment_leaves_the_pending_set() {
        // The pending filter reads the conversion's status, not the payment's,
        // so only a terminal conversion takes the row out of the set.
        let info = orchestra_info("", "q1");
        let updated = with_status(&info, ConversionStatus::Failed).unwrap();
        assert_eq!(*updated.status(), ConversionStatus::Failed);

        let amm = ConversionInfo::Amm {
            degradation: None,
            pool_id: "pool".to_string(),
            conversion_id: "conv".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: None,
            amount_adjustment: None,
        };
        assert!(with_status(&amm, ConversionStatus::Failed).is_none());
    }

    #[test_all]
    fn a_row_marked_refundable_stops_being_so_once_recovered() {
        // Rows stranded before this path existed are the ones it is for, and
        // they carry RefundNeeded. Once the order is recovered they are in
        // flight, and the deposit was never refundable by the client anyway.
        let mut info = orchestra_info("", "q1");
        if let ConversionInfo::Orchestra { status, .. } = &mut info {
            *status = ConversionStatus::RefundNeeded;
        }

        let updated =
            with_submitted_order(&info, "ord9".to_string(), Some("rt".to_string())).unwrap();
        let ConversionInfo::Orchestra {
            status, order_id, ..
        } = updated
        else {
            panic!("not an Orchestra conversion");
        };
        assert_eq!(status, ConversionStatus::Pending);
        assert_eq!(order_id, "ord9");
    }

    #[test_all]
    fn a_submit_without_a_read_token_clears_the_stale_one() {
        // The field is the credential for reading the order, so carrying an old
        // value forward would authorise nothing and hide that.
        let info = orchestra_info("", "q1");
        let updated = with_submitted_order(&info, "ord9".to_string(), None).unwrap();
        let ConversionInfo::Orchestra { read_token, .. } = updated else {
            panic!("not an Orchestra conversion");
        };
        assert!(read_token.is_none());
    }

    #[test_all]
    fn a_non_orchestra_conversion_is_not_given_an_order() {
        let info = ConversionInfo::Amm {
            degradation: None,
            pool_id: "pool".to_string(),
            conversion_id: "conv".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: None,
            amount_adjustment: None,
        };
        assert!(with_submitted_order(&info, "ord9".to_string(), None).is_none());
    }

    fn orchestra_info(order_id: &str, quote_id: &str) -> ConversionInfo {
        ConversionInfo::Orchestra {
            order_id: order_id.to_string(),
            quote_id: quote_id.to_string(),
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            recipient_address: "0xabc".to_string(),
            asset_amount_in: Some(1_010_000),
            estimated_out: 1_000_000,
            delivered_amount: None,
            external_tx_hash: None,
            refund_tx_hash: None,
            status: ConversionStatus::Pending,
            fee_amount: Some(10_000),
            service_fee_amount: Some(50),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            read_token: Some("rt_token".to_string()),
            asset_decimals: 6,
            asset_contract: Some("0xUSDC".to_string()),
        }
    }

    const EXTERNAL_TX_HASH: &str = "0xdeadbeef";

    fn status_response(status: OrderStatus, amount_out: Option<&str>) -> StatusResponse {
        status_response_with_destination(status, amount_out, Some(EXTERNAL_TX_HASH))
    }

    fn status_response_with_destination(
        status: OrderStatus,
        amount_out: Option<&str>,
        external_tx_hash: Option<&str>,
    ) -> StatusResponse {
        StatusResponse {
            order: flashnet::orchestra::Order {
                id: "ord1".to_string(),
                status,
                kind: Some("order".to_string()),
                quote_id: Some("q1".to_string()),
                source_chain: Some("spark".to_string()),
                source_asset: Some("BTC".to_string()),
                source_address: None,
                source_tx_hash: Some("txh".to_string()),
                source_tx_vout: None,
                sweep_tx_hash: None,
                deposit_address: Some("dep".to_string()),
                destination_chain: Some("base".to_string()),
                destination_asset: Some("USDC".to_string()),
                destination_address: None,
                destination_tx_hash: external_tx_hash.map(str::to_string),
                recipient_address: Some("0xabc".to_string()),
                amount_in: Some("1000".to_string()),
                amount_out: amount_out.map(str::to_string),
                amount_fiat_usd: None,
                amount_fiat_currency: None,
                spot_usd_per_btc: None,
                fee_bps: Some(50),
                fee_amount: Some("50".to_string()),
                fee_asset: None,
                rounding_fee_amount: None,
                slippage_bps: Some(100),
                flashnet_request_id: None,
                spark_tx_hash: None,
                refund_asset: None,
                refund_amount: None,
                refund_tx_hash: None,
                error_code: None,
                error_message: None,
                total_fee_bps: None,
                total_fee_amount: None,
                created_at: "0".to_string(),
                updated_at: "0".to_string(),
                completed_at: None,
                superseded_by_operation_id: None,
            },
            stages: Vec::new(),
        }
    }

    fn assert_orchestra_status(metadata: &crate::PaymentMetadata, expected: &ConversionStatus) {
        let info = metadata
            .conversion_info
            .as_ref()
            .expect("metadata should have conversion_info");
        match info {
            ConversionInfo::Orchestra { status, .. } => assert_eq!(status, expected),
            other => panic!("expected Orchestra variant, got {other:?}"),
        }
    }

    #[test_all]
    fn record_order_status_reports_only_changes() {
        let mut seen = HashMap::new();
        assert!(record_order_status(
            &mut seen,
            "p1",
            OrderStatus::Processing
        ));
        assert!(!record_order_status(
            &mut seen,
            "p1",
            OrderStatus::Processing
        ));
        assert!(record_order_status(
            &mut seen,
            "p1",
            OrderStatus::AwaitingApproval
        ));
        assert!(!record_order_status(
            &mut seen,
            "p1",
            OrderStatus::AwaitingApproval
        ));
        assert_eq!(seen.len(), 1);
    }

    #[test_all]
    fn record_order_status_logs_a_repeated_terminal_status_once() {
        let mut seen = HashMap::new();
        record_order_status(&mut seen, "p1", OrderStatus::Delivering);
        assert!(record_order_status(&mut seen, "p1", OrderStatus::Completed));
        assert!(!record_order_status(
            &mut seen,
            "p1",
            OrderStatus::Completed
        ));
    }

    #[test_all]
    fn retain_pending_orders_drops_finished_payments() {
        let mut seen = HashMap::new();
        record_order_status(&mut seen, "p1", OrderStatus::Completed);
        record_order_status(&mut seen, "p2", OrderStatus::Processing);
        record_order_status(&mut seen, "p3", OrderStatus::AwaitingApproval);
        retain_pending_orders(&mut seen, ["p2", "p3"]);
        assert!(!seen.contains_key("p1"));
        assert!(seen.contains_key("p2"));
        assert!(seen.contains_key("p3"));
    }

    #[test_all]
    fn blocking_order_statuses() {
        assert!(is_blocking_order_status(OrderStatus::AwaitingApproval));
        assert!(is_blocking_order_status(OrderStatus::FallbackDelivered));
        assert!(is_blocking_order_status(OrderStatus::Expired));
        assert!(is_blocking_order_status(OrderStatus::Unfulfilled));
        assert!(is_blocking_order_status(OrderStatus::Unknown));
        assert!(!is_blocking_order_status(OrderStatus::Processing));
        assert!(!is_blocking_order_status(OrderStatus::Refunding));
    }

    #[test_all]
    fn apply_terminal_status_skips_pending() {
        let info = orchestra_info("ord1", "q1");
        let resp = status_response(OrderStatus::Processing, Some("999000"));
        assert!(apply_terminal_status(&info, &resp).is_none());
    }

    #[test_all]
    fn apply_terminal_status_skips_non_orchestra_variant() {
        let amm_info = ConversionInfo::Amm {
            pool_id: "pool".to_string(),
            conversion_id: "cid".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        };
        let resp = status_response(OrderStatus::Completed, Some("999000"));
        assert!(apply_terminal_status(&amm_info, &resp).is_none());
    }

    #[test_all]
    fn apply_terminal_status_maps_completed() {
        let info = orchestra_info("ord1", "q1");
        let resp = status_response(OrderStatus::Completed, Some("999000"));
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        assert_orchestra_status(&updated, &ConversionStatus::Completed);
        if let Some(ConversionInfo::Orchestra {
            delivered_amount,
            estimated_out,
            fee_amount,
            external_tx_hash,
            ..
        }) = &updated.conversion_info
        {
            assert_eq!(*delivered_amount, Some(999_000));
            assert_eq!(*estimated_out, 1_000_000, "estimated_out stays frozen");
            // Realized fee = asset_amount_in (1_010_000) − delivered_amount (999_000)
            // = 11_000, overriding the prepare-time estimate of 10_000.
            assert_eq!(*fee_amount, Some(11_000));
            assert_eq!(
                external_tx_hash.as_deref(),
                Some(EXTERNAL_TX_HASH),
                "settlement tx hash is carried over from the order"
            );
        }
    }

    #[test_all]
    fn apply_terminal_status_without_an_external_tx_hash() {
        let info = orchestra_info("ord1", "q1");
        let resp = status_response_with_destination(OrderStatus::Completed, Some("999000"), None);
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        let Some(ConversionInfo::Orchestra {
            external_tx_hash, ..
        }) = &updated.conversion_info
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!(*external_tx_hash, None);
    }

    #[test_all]
    fn apply_terminal_status_maps_refunded() {
        let info = orchestra_info("ord1", "q1");
        let resp = status_response(OrderStatus::Refunded, None);
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        assert_orchestra_status(&updated, &ConversionStatus::Refunded);
        if let Some(ConversionInfo::Orchestra {
            delivered_amount,
            fee_amount,
            ..
        }) = &updated.conversion_info
        {
            assert_eq!(*delivered_amount, None, "no amount_out → None");
            // Refunds keep the prepare-time estimate; the realized fee
            // formula (`asset_amount_in − 0`) would be misleading.
            assert_eq!(
                *fee_amount,
                Some(10_000),
                "refund retains the prepare-time estimate"
            );
        }
    }

    #[test_all]
    fn apply_terminal_status_completed_without_asset_amount_in_keeps_estimate() {
        // Pre-upgrade row: `asset_amount_in` is None so the realized fee
        // cannot be computed. Stored estimate stays as-is.
        let info = match orchestra_info("ord1", "q1") {
            ConversionInfo::Orchestra {
                order_id,
                quote_id,
                chain,
                chain_id,
                asset,
                recipient_address,
                estimated_out,
                delivered_amount,
                external_tx_hash,
                status,
                service_fee_amount,
                service_fee_asset,
                service_fee_asset_decimals,
                read_token,
                asset_decimals,
                asset_contract,
                ..
            } => ConversionInfo::Orchestra {
                order_id,
                quote_id,
                chain,
                chain_id,
                asset,
                recipient_address,
                asset_amount_in: None,
                estimated_out,
                delivered_amount,
                external_tx_hash,
                refund_tx_hash: None,
                status,
                fee_amount: Some(10_000),
                service_fee_amount,
                service_fee_asset,
                service_fee_asset_decimals,
                read_token,
                asset_decimals,
                asset_contract,
            },
            _ => unreachable!(),
        };
        let resp = status_response(OrderStatus::Completed, Some("999000"));
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        if let Some(ConversionInfo::Orchestra { fee_amount, .. }) = &updated.conversion_info {
            assert_eq!(
                *fee_amount,
                Some(10_000),
                "missing `asset_amount_in` falls back to the stored estimate"
            );
        }
    }

    #[test_all]
    fn apply_terminal_status_maps_failed() {
        let info = orchestra_info("ord1", "q1");
        let resp = status_response(OrderStatus::Failed, None);
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        assert_orchestra_status(&updated, &ConversionStatus::Failed);
    }

    #[test_all]
    fn apply_terminal_status_ignores_unparseable_amount_out() {
        let info = orchestra_info("ord1", "q1");
        let resp = status_response(OrderStatus::Completed, Some("not-a-number"));
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        if let Some(ConversionInfo::Orchestra {
            delivered_amount, ..
        }) = &updated.conversion_info
        {
            assert_eq!(*delivered_amount, None, "unparseable amount_out → None");
        }
    }

    // ---- find_source_asset ----

    fn dest_pair(chain: &str, asset: &str, contract: Option<&str>) -> CrossChainRoutePair {
        CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: chain.to_string(),
            chain_id: None,
            asset: asset.to_string(),
            contract_address: contract.map(str::to_string),
            decimals: 6,
            exact_out_eligible: false,
            accepted_assets: Vec::new(),
            delivery_methods: Vec::new(),
            requested_amount: None,
        }
    }

    #[test_all]
    fn find_source_asset_matches_btc_source_case_insensitively() {
        // Source side asset is "btc" lowercase; lookup should still match.
        let routes = vec![route(
            ra("spark", "btc", None),
            ra("base", "USDC", Some("0xUSDC")),
        )];
        let dest = dest_pair("base", "USDC", Some("0xUSDC"));
        let found = find_source_asset(&routes, &dest, None).expect("route should match");
        assert_eq!(found.asset, "btc");
    }

    #[test_all]
    fn find_source_asset_matches_token_source_by_contract_address() {
        let routes = vec![
            route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xUSDC"))),
            route(
                ra("spark", "USDB", Some("btkn1usdb_contract")),
                ra("base", "USDC", Some("0xUSDC")),
            ),
        ];
        let dest = dest_pair("base", "USDC", Some("0xUSDC"));
        let found = find_source_asset(&routes, &dest, Some("btkn1usdb_contract"))
            .expect("route should match");
        assert_eq!(found.asset, "USDB");
    }

    #[test_all]
    fn find_source_asset_returns_none_when_destination_mismatch() {
        let routes = vec![route(
            ra("spark", "BTC", None),
            ra("base", "USDC", Some("0xUSDC")),
        )];
        // Different destination chain.
        let dest = dest_pair("tron", "USDC", Some("0xUSDC"));
        assert!(find_source_asset(&routes, &dest, None).is_none());
    }

    #[test_all]
    fn find_source_asset_returns_none_when_token_identifier_mismatch() {
        let routes = vec![route(
            ra("spark", "USDB", Some("btkn1usdb")),
            ra("base", "USDC", Some("0xUSDC")),
        )];
        let dest = dest_pair("base", "USDC", Some("0xUSDC"));
        assert!(find_source_asset(&routes, &dest, Some("btkn1other")).is_none());
    }

    #[test_all]
    fn find_source_asset_distinguishes_contract_address_when_chain_repeats() {
        // Two routes to the same chain/asset but different destination contracts.
        let routes = vec![
            route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xAAA"))),
            route(ra("spark", "BTC", None), ra("base", "USDC", Some("0xBBB"))),
        ];
        let dest = dest_pair("base", "USDC", Some("0xBBB"));
        // The match logic uses contract_address as part of the destination
        // identity, so this picks the second route.
        let found = find_source_asset(&routes, &dest, None).expect("route should match");
        assert_eq!(found.asset, "BTC");
    }

    // ---- find_destination_asset_symbol ----

    /// Build a [`CrossChainRoutePair`] describing the external (source)
    /// side of a receive-direction route. Mirrors `dest_pair` in shape but
    /// reads naturally from receive call sites.
    fn external_pair(chain: &str, asset: &str, contract: Option<&str>) -> CrossChainRoutePair {
        CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: chain.to_string(),
            chain_id: None,
            asset: asset.to_string(),
            contract_address: contract.map(str::to_string),
            decimals: 6,
            exact_out_eligible: false,
            accepted_assets: Vec::new(),
            delivery_methods: Vec::new(),
            requested_amount: None,
        }
    }

    /// Bitcoin destination resolves to the wire symbol "BTC" from the
    /// matching raw route's Spark side.
    #[test_all]
    fn find_destination_asset_symbol_resolves_bitcoin() {
        let routes = vec![
            // On receive routes, source = external, destination = Spark.
            route(ra("base", "USDC", Some("0xUSDC")), ra("spark", "BTC", None)),
            route(
                ra("base", "USDC", Some("0xUSDC")),
                ra("spark", "USDB", Some("btkn1usdb")),
            ),
        ];
        let pair = external_pair("base", "USDC", Some("0xUSDC"));
        let sym = find_destination_asset_symbol(&routes, &pair, &SparkAsset::Bitcoin);
        assert_eq!(sym.as_deref(), Some("BTC"));
    }

    /// Token destination picks the raw route whose Spark-side
    /// `contract_address` matches the requested token id, and surfaces
    /// that route's asset symbol.
    #[test_all]
    fn find_destination_asset_symbol_resolves_token_by_identifier() {
        let routes = vec![
            route(ra("base", "USDC", Some("0xUSDC")), ra("spark", "BTC", None)),
            route(
                ra("base", "USDC", Some("0xUSDC")),
                ra("spark", "USDB", Some("btkn1usdb")),
            ),
        ];
        let pair = external_pair("base", "USDC", Some("0xUSDC"));
        let sym = find_destination_asset_symbol(
            &routes,
            &pair,
            &SparkAsset::Token {
                token_identifier: "btkn1usdb".to_string(),
            },
        );
        assert_eq!(sym.as_deref(), Some("USDB"));
    }

    /// A token id that no raw route exposes returns `None`.
    #[test_all]
    fn find_destination_asset_symbol_returns_none_for_unknown_token() {
        let routes = vec![route(
            ra("base", "USDC", Some("0xUSDC")),
            ra("spark", "BTC", None),
        )];
        let pair = external_pair("base", "USDC", Some("0xUSDC"));
        let sym = find_destination_asset_symbol(
            &routes,
            &pair,
            &SparkAsset::Token {
                token_identifier: "btkn1nothing".to_string(),
            },
        );
        assert!(sym.is_none());
    }

    /// An external pair the route catalogue doesn't carry returns `None`.
    #[test_all]
    fn find_destination_asset_symbol_returns_none_when_external_pair_unknown() {
        let routes = vec![route(
            ra("base", "USDC", Some("0xUSDC")),
            ra("spark", "BTC", None),
        )];
        let pair = external_pair("solana", "USDC", Some("USDCsol"));
        let sym = find_destination_asset_symbol(&routes, &pair, &SparkAsset::Bitcoin);
        assert!(sym.is_none());
    }

    // `rescale_decimals` and `is_usd_stable_asset` live in cross_chain/mod.rs;
    // tests for them are colocated there.

    #[test_all]
    fn proportional_inflation_scales_source_to_hit_target() {
        // 10_000 sats delivered 5_980_000 → to deliver 6_000_000 we need
        // 10_000 * 6_000_000 / 5_980_000 = 10_033 sats.
        let inflated = proportional_inflation(10_000, 6_000_000, 5_980_000).unwrap();
        assert_eq!(inflated, 10_033);
    }

    #[test_all]
    fn proportional_inflation_floors_at_source_amount() {
        // Estimate over-delivers (probe rate temporarily favourable). The
        // formula would suggest a smaller source, but we never inflate to less
        // than `source_amount` — fees-on-top means sender pays at least amount.
        let inflated = proportional_inflation(10_000, 6_000_000, 6_010_000).unwrap();
        assert_eq!(inflated, 10_000);
    }

    #[test_all]
    fn proportional_inflation_exact_target_returns_source() {
        // Estimate delivers exactly the target → no inflation, just pass through.
        let inflated = proportional_inflation(10_000, 6_000_000, 6_000_000).unwrap();
        assert_eq!(inflated, 10_000);
    }

    #[test_all]
    fn proportional_inflation_rejects_zero_delivered() {
        let err = proportional_inflation(10_000, 6_000_000, 0).unwrap_err();
        assert!(matches!(err, SdkError::Generic(ref m) if m.contains("zero delivered")));
    }

    #[test_all]
    fn pad_required_in_passes_pad_through_when_within_scaled() {
        // Real-world case: on a $1 receive, scaled=1_000_244 USDC, pad=10_000
        // (Orchestra's per-order settlement fee). Pad is a small fraction of
        // scaled, so it passes through untouched.
        let (required_in, applied) = pad_required_in(1_000_244, 10_000);
        assert_eq!(required_in, 1_010_244);
        assert_eq!(applied, 10_000);
    }

    #[test_all]
    fn pad_required_in_caps_pad_at_scaled() {
        // Malformed or adversarial estimate returning fee_amount > scaled.
        // Cap fires so required_in is at most 2x scaled.
        let (required_in, applied) = pad_required_in(1000, 10_000_000);
        assert_eq!(required_in, 2000);
        assert_eq!(applied, 1000);
    }

    #[test_all]
    fn pad_required_in_zero_pad_returns_scaled_unchanged() {
        // No base fee pad (the send path) resolves to pad = 0 upstream.
        let (required_in, applied) = pad_required_in(1_000_244, 0);
        assert_eq!(required_in, 1_000_244);
        assert_eq!(applied, 0);
    }

    #[test_all]
    fn pad_required_in_exact_scaled_pad_still_within_cap() {
        // pad == scaled sits exactly at the cap boundary; both flow through.
        let (required_in, applied) = pad_required_in(500, 500);
        assert_eq!(required_in, 1000);
        assert_eq!(applied, 500);
    }

    #[test_all]
    fn verify_quote_not_drifted_accepts_exact_target() {
        assert!(verify_quote_not_drifted(1_000_000, 1_000_000, 100).is_ok());
    }

    #[test_all]
    fn verify_quote_not_drifted_accepts_within_slippage() {
        // 1% slippage on 1_000_000 = 10_000 → minimum acceptable 990_000.
        assert!(verify_quote_not_drifted(1_000_000, 990_000, 100).is_ok());
        assert!(verify_quote_not_drifted(1_000_000, 995_000, 100).is_ok());
    }

    #[test_all]
    fn verify_quote_not_drifted_rejects_below_buffer() {
        // 1% slippage tolerates down to 990_000; 989_999 must fail.
        let err = verify_quote_not_drifted(1_000_000, 989_999, 100).unwrap_err();
        match err {
            SdkError::InvalidInput(ref msg) => {
                assert!(
                    msg.contains("rate drift") && msg.contains("1000000") && msg.contains("989999"),
                    "unexpected message: {msg}"
                );
                // Error must name the slippage budget and the observed drift,
                // and point the caller at `target_overpay_bps`.
                assert!(
                    msg.contains("100 bps") && msg.contains("target_overpay_bps"),
                    "expected drift/slippage bps and overpay hint in message: {msg}"
                );
            }
            other => panic!("expected InvalidInput rate-drift error, got {other:?}"),
        }
    }

    #[test_all]
    fn verify_quote_not_drifted_extreme_slippage_accepts_anything() {
        // 100% slippage = no floor.
        assert!(verify_quote_not_drifted(1_000_000, 0, 10_000).is_ok());
    }

    #[test_all]
    fn min_acceptable_out_is_the_drift_floor() {
        assert_eq!(min_acceptable_out(1_000_000, 100), 990_000);
        assert!(
            verify_quote_not_drifted(1_000_000, min_acceptable_out(1_000_000, 100), 100).is_ok()
        );
    }

    // ---- top_up_for_shortfall ----

    #[test_all]
    fn top_up_for_shortfall_restores_a_fixed_cost_at_the_probe_rate() {
        // A $5 USDC receive from Ethereum: the probe priced 5_007_150 units at
        // 6_141 sats, and the firm quote came back 2_051 sats short.
        let (probe_in, probe_out): (u128, u128) = (5_007_150, 6_141);
        let delivered_for = |units: u128| {
            units
                .checked_mul(probe_out)
                .and_then(|v| v.checked_div(probe_in))
                .unwrap()
        };
        let top_up = top_up_for_shortfall(2_051, probe_in, probe_out).unwrap();
        assert!(delivered_for(top_up) >= 2_051);
        assert!(delivered_for(top_up.checked_sub(1).unwrap()) < 2_051);
    }

    #[test_all]
    fn top_up_for_shortfall_rounds_up() {
        assert_eq!(top_up_for_shortfall(1, 3, 2).unwrap(), 2);
        assert_eq!(top_up_for_shortfall(0, 3, 2).unwrap(), 0);
    }

    #[test_all]
    fn top_up_for_shortfall_rejects_a_zero_probe_delivery() {
        assert!(top_up_for_shortfall(1, 3, 0).is_err());
    }

    #[test_all]
    fn top_up_for_shortfall_rejects_overflow() {
        assert!(top_up_for_shortfall(u128::MAX, 2, 1).is_err());
    }

    #[test_all]
    fn requote_amount_tops_up_the_requested_deposit_not_the_quotes_echo() {
        // 1 sat delivers 1,000 units. The quote echoes 50,000 sats for the
        // 1,000 asked and delivers 100,000 units short.
        let sized = SizedDeposit {
            required_in: 1_000,
            target: 1_000_000,
            probe_in: 1_000,
            probe_out: 1_000_000,
            fee_bps: 0,
        };
        let mut quote = native_quote("900000", "0", "USDC");
        quote["amountIn"] = "50000".into();
        let quote: QuoteResponse = serde_json::from_value(quote).unwrap();
        assert_eq!(
            requote_amount(&quote, 1_000, &sized, sized.target, 100).unwrap(),
            Some(1_100)
        );

        let mut quote = native_quote("990000", "0", "USDC");
        quote["amountIn"] = "50000".into();
        let quote: QuoteResponse = serde_json::from_value(quote).unwrap();
        assert_eq!(
            requote_amount(&quote, 1_000, &sized, sized.target, 100).unwrap(),
            None
        );
    }

    #[test_all]
    fn proportional_inflation_scales_two_18_decimal_amounts() {
        // 100.15 USDT on both sides of an 18-decimal pair: the product
        // overflows u128.
        let target = 100_150_000_000_000_000_000_u128;
        let delivered = 99_850_000_000_000_000_000_u128;
        let inflated = proportional_inflation(target, target, delivered).unwrap();
        assert_eq!(inflated, 100_450_901_352_028_042_063);
    }

    #[test_all]
    fn mul_div_rounds_as_asked() {
        assert_eq!(mul_div(7, 3, 2, false), Some(10));
        assert_eq!(mul_div(7, 3, 2, true), Some(11));
        assert_eq!(mul_div(1, 1, 0, false), None);
    }

    #[test_all]
    fn mul_div_rejects_an_overflow_it_cannot_scale_away() {
        // Dropping digits would wipe out `b` long before the product fits.
        assert_eq!(mul_div(u128::MAX, 1_000, 10u128.pow(20), false), None);
    }

    // ---- verify_quote_amount_in ----

    #[test_all]
    fn verify_quote_amount_in_accepts_exact_match() {
        assert!(verify_quote_amount_in(1_000_000, 1_000_000).is_ok());
    }

    #[test_all]
    fn verify_quote_amount_in_accepts_within_tolerance() {
        // 10 bps of 1_000_000 = 1000, so 999_000..=1_001_000 is fine.
        assert!(verify_quote_amount_in(1_000_000, 999_000).is_ok());
        assert!(verify_quote_amount_in(1_000_000, 1_001_000).is_ok());
    }

    #[test_all]
    fn verify_quote_amount_in_rejects_inflated_echo() {
        // Provider returns 10x the requested deposit: refuse rather than
        // ask the sender to deposit an inflated amount.
        let err = verify_quote_amount_in(1_000_000, 10_000_000).unwrap_err();
        match err {
            SdkError::InvalidInput(msg) => {
                assert!(
                    msg.contains("amountIn out of range")
                        && msg.contains("1000000")
                        && msg.contains("10000000"),
                    "unexpected message: {msg}"
                );
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
    }

    #[test_all]
    fn verify_quote_amount_in_rejects_deflated_echo() {
        // Below tolerance floor: quote does not honor our ExactIn contract.
        assert!(verify_quote_amount_in(1_000_000, 500_000).is_err());
    }

    // ---- validate_quote_expiry ----

    #[test_all]
    fn validate_quote_expiry_accepts_future_rfc3339() {
        use platform_utils::time::{SystemTime, UNIX_EPOCH};
        let future_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_add(600);
        let dt =
            chrono::DateTime::<chrono::Utc>::from_timestamp(future_secs.cast_signed(), 0).unwrap();
        let s = dt.to_rfc3339();
        assert!(validate_quote_expiry(&s).is_ok());
    }

    #[test_all]
    fn validate_quote_expiry_rejects_past_rfc3339() {
        // 2001-09-09 — well in the past.
        let err = validate_quote_expiry("2001-09-09T01:46:40Z").unwrap_err();
        assert!(matches!(err, SdkError::InvalidInput(ref m) if m.contains("expired")));
    }

    #[test_all]
    fn validate_quote_expiry_rejects_malformed() {
        let err = validate_quote_expiry("not-a-timestamp").unwrap_err();
        assert!(matches!(err, SdkError::Generic(ref m) if m.contains("invalid expires_at")));
    }

    #[test_all]
    fn dedupe_routes_skips_non_btc_spark_source_without_contract() {
        // Defensive: a non-BTC Spark side missing `contract_address` would
        // be silently dropped as a source variant. This shouldn't happen
        // in practice but the path is exercised here.
        let routes = vec![route(
            ra("spark", "MYSTERY", None),
            ra("base", "USDC", Some("0xABC")),
        )];

        let pairs = dedupe_routes(&unlimited(routes), true, None, None);

        // The route still produces a pair (the destination still matters),
        // but `accepted_assets` is empty.
        assert_eq!(pairs.len(), 1);
        assert!(pairs[0].accepted_assets.is_empty());
    }

    #[test_all]
    fn a_receive_from_ton_needs_a_refund_address() {
        assert!(needs_refund_address_to_receive("ton"));
        assert!(needs_refund_address_to_receive("TON"));
        assert!(!needs_refund_address_to_receive("base"));
    }

    fn inbound_listener(
        active: bool,
    ) -> (InboundPaymentListener, broadcast::Receiver<Option<String>>) {
        let (trigger, receiver) = broadcast::channel(4);
        let listener = InboundPaymentListener {
            monitor_trigger: trigger,
            has_active_receives: Arc::new(AtomicBool::new(active)),
        };
        (listener, receiver)
    }

    fn inbound_spark_payment() -> crate::Payment {
        let mut payment = dummy_payment(
            crate::PaymentMethod::Spark,
            PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: None,
            },
        );
        payment.payment_type = PaymentType::Receive;
        payment
    }

    #[async_test_all]
    async fn inbound_payment_wakes_the_monitor_while_a_receive_is_open() {
        let (listener, mut receiver) = inbound_listener(true);

        listener
            .on_event(SdkEvent::PaymentSucceeded {
                payment: inbound_spark_payment(),
            })
            .await;

        assert!(receiver.try_recv().is_ok());
    }

    #[async_test_all]
    async fn inbound_payment_wakes_the_monitor_for_the_invoice_it_fulfilled() {
        let (listener, mut receiver) = inbound_listener(true);
        let mut payment = inbound_spark_payment();
        payment.details = Some(PaymentDetails::Spark {
            invoice_details: Some(crate::SparkInvoicePaymentDetails {
                description: None,
                invoice: "spark1paid".to_string(),
            }),
            htlc_details: None,
            conversion_info: None,
        });

        listener
            .on_event(SdkEvent::PaymentPending { payment })
            .await;

        assert_eq!(receiver.try_recv().unwrap().as_deref(), Some("spark1paid"));
    }

    #[test_all]
    fn a_paid_invoice_narrows_the_pass_to_its_row() {
        let row = |quote_id: &str, invoice: Option<&str>| {
            let mut data = receive_swap_data();
            data.quote_id = quote_id.to_string();
            data.spark_invoice = invoice.map(str::to_string);
            (stored_receive_row(&data), data)
        };
        let active = || {
            vec![
                row("q_paid", Some("spark1paid")),
                row("q_other", Some("spark1other")),
                row("q_legacy", None),
            ]
        };
        let ids = |rows: &[(crate::StoredCrossChainSwap, OrchestraSwapData)]| {
            rows.iter()
                .map(|(_, d)| d.quote_id.clone())
                .collect::<Vec<_>>()
        };

        let (rows, invoice_paid) = select_receive_rows(active(), Some("spark1paid"));
        assert_eq!(ids(&rows), ["q_paid"]);
        assert!(invoice_paid);

        // An invoice no open row carries, or no invoice at all, polls every row.
        for paid_invoice in [Some("spark1unknown"), None] {
            let (rows, invoice_paid) = select_receive_rows(active(), paid_invoice);
            assert_eq!(ids(&rows), ["q_paid", "q_other", "q_legacy"]);
            assert!(!invoice_paid);
        }
    }

    #[async_test_all]
    async fn inbound_payment_is_ignored_without_an_open_receive() {
        let (listener, mut receiver) = inbound_listener(false);

        listener
            .on_event(SdkEvent::PaymentSucceeded {
                payment: inbound_spark_payment(),
            })
            .await;

        assert!(receiver.try_recv().is_err());
    }

    #[async_test_all]
    async fn outbound_payment_does_not_wake_the_monitor() {
        let (listener, mut receiver) = inbound_listener(true);
        let mut payment = inbound_spark_payment();
        payment.payment_type = PaymentType::Send;

        listener
            .on_event(SdkEvent::PaymentSucceeded { payment })
            .await;

        assert!(receiver.try_recv().is_err());
    }

    #[test_all]
    fn quote_time_receive_conversion_info_is_pending_with_quote_amounts() {
        let mut data = receive_swap_data();
        data.spark_invoice = Some("spark1inv".to_string());

        let info = quote_time_receive_conversion_info(&data);

        let ConversionInfo::Orchestra {
            order_id,
            quote_id,
            recipient_address,
            asset_amount_in,
            estimated_out,
            delivered_amount,
            external_tx_hash,
            status,
            fee_amount,
            ..
        } = info
        else {
            panic!("expected Orchestra conversion info");
        };
        assert_eq!(order_id, "");
        assert_eq!(quote_id, "q_xyz");
        assert_eq!(recipient_address, "sp1rcv");
        assert_eq!(asset_amount_in, Some(100));
        assert_eq!(estimated_out, 50_000);
        assert_eq!(delivered_amount, None);
        assert_eq!(external_tx_hash, None);
        assert_eq!(status, ConversionStatus::Pending);
        assert_eq!(fee_amount, Some(250));
    }

    #[cfg(feature = "sqlite")]
    fn sqlite_storage() -> Arc<dyn Storage> {
        let mut dir = std::env::temp_dir();
        dir.push(format!("breez-orchestra-invoice-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Arc::new(crate::SqliteStorage::new(&dir).unwrap())
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn invoice_of_an_open_receive_row_resolves_to_its_conversion_info() {
        let storage = sqlite_storage();
        let adapter = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let mut data = receive_swap_data();
        data.spark_invoice = Some("spark1inv".to_string());
        adapter.upsert(&data).await.unwrap();

        let matched = link_receive_for_invoice(&storage, "spark1inv")
            .await
            .unwrap();
        assert!(matches!(
            matched,
            Some(ConversionInfo::Orchestra { quote_id, status: ConversionStatus::Pending, .. })
                if quote_id == "q_xyz"
        ));

        let other = link_receive_for_invoice(&storage, "spark1other")
            .await
            .unwrap();
        assert!(other.is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn invoice_of_a_closed_receive_row_does_not_match() {
        let storage = sqlite_storage();
        let adapter = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let mut data = receive_swap_data();
        data.spark_invoice = Some("spark1inv".to_string());
        adapter.upsert(&data).await.unwrap();
        let (row, _) = adapter.list_active().await.unwrap().remove(0);
        adapter.mark_terminal(row).await.unwrap();

        let matched = link_receive_for_invoice(&storage, "spark1inv")
            .await
            .unwrap();
        assert!(matched.is_none());
    }

    // ---- failed and refunded receives ----

    fn refunded_receive_order() -> Order {
        let mut order = status_response_with_destination(OrderStatus::Refunded, None, None).order;
        order.amount_in = Some("98".to_string());
        order.source_tx_hash = Some("0xdeposit".to_string());
        order.refund_tx_hash = Some("0xrefund".to_string());
        order.created_at = "2023-11-14T22:13:20Z".to_string();
        order
    }

    fn ordered_receive_swap_data() -> OrchestraSwapData {
        OrchestraSwapData {
            order_id: Some("ord1".to_string()),
            ..receive_swap_data()
        }
    }

    fn usdb_metadata() -> PaymentTokenMetadata {
        PaymentTokenMetadata {
            identifier: "btkn1usdb".to_string(),
            issuer_public_key: "02issuer".to_string(),
            name: "USDB".to_string(),
            ticker: "USDB".to_string(),
            decimals: 6,
            max_supply: u128::MAX,
            is_freezable: false,
        }
    }

    #[test_all]
    fn a_refunded_receive_order_records_its_refund() {
        let failure = receive_failure(&refunded_receive_order(), None);
        assert_eq!(failure.status, ConversionStatus::Refunded);
        assert_eq!(failure.deposit_amount.as_deref(), Some("98"));
        assert_eq!(failure.deposit_tx_hash.as_deref(), Some("0xdeposit"));
        assert_eq!(failure.refund_tx_hash.as_deref(), Some("0xrefund"));
        assert_eq!(failure.created_at, 1_700_000_000);

        let mut order = refunded_receive_order();
        order.status = OrderStatus::Failed;
        assert_eq!(
            receive_failure(&order, None).status,
            ConversionStatus::Failed
        );
    }

    #[test_all]
    fn a_failed_receive_conversion_reports_the_deposit_and_refund() {
        let data = ordered_receive_swap_data();
        let failure = receive_failure(&refunded_receive_order(), None);
        let ConversionInfo::Orchestra {
            order_id,
            quote_id,
            asset_amount_in,
            delivered_amount,
            external_tx_hash,
            refund_tx_hash,
            status,
            fee_amount,
            ..
        } = failed_receive_conversion_info(&data, &failure)
        else {
            panic!("expected Orchestra conversion info");
        };
        assert_eq!(order_id, "ord1");
        assert_eq!(quote_id, "q_xyz");
        assert_eq!(status, ConversionStatus::Refunded);
        assert_eq!(asset_amount_in, Some(98));
        assert_eq!(delivered_amount, None);
        assert_eq!(external_tx_hash.as_deref(), Some("0xdeposit"));
        assert_eq!(refund_tx_hash.as_deref(), Some("0xrefund"));
        let ConversionInfo::Orchestra {
            fee_amount: quote_fee,
            ..
        } = quote_time_receive_conversion_info(&data)
        else {
            unreachable!();
        };
        assert_eq!(fee_amount, quote_fee, "the fee stays the quote estimate");
    }

    #[test_all]
    fn a_failed_receive_is_a_failed_spark_receive_named_after_its_quote() {
        let data = ordered_receive_swap_data();
        let failure = receive_failure(&refunded_receive_order(), None);
        let info = failed_receive_conversion_info(&data, &failure);
        let payment = failed_receive_payment(&data, &failure, info);
        assert_eq!(payment.id, "q_xyz");
        assert_eq!(payment.payment_type, PaymentType::Receive);
        assert_eq!(payment.status, PaymentStatus::Failed);
        assert_eq!(payment.amount, 50_000, "the quoted amount");
        assert_eq!(payment.fees, 0);
        assert_eq!(payment.timestamp, 1_700_000_000);
        assert_eq!(payment.method, PaymentMethod::Spark);
        assert!(matches!(
            payment.details,
            Some(PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: Some(ConversionInfo::Orchestra { .. }),
            })
        ));
    }

    #[test_all]
    fn a_failed_receive_to_a_token_is_a_token_receive() {
        let data = ordered_receive_swap_data();
        let failure = receive_failure(&refunded_receive_order(), Some(usdb_metadata()));
        let info = failed_receive_conversion_info(&data, &failure);
        let payment = failed_receive_payment(&data, &failure, info);
        assert_eq!(payment.method, PaymentMethod::Token);
        let Some(PaymentDetails::Token {
            metadata,
            tx_type,
            conversion_info,
            ..
        }) = payment.details
        else {
            panic!("expected Token details");
        };
        assert_eq!(metadata, usdb_metadata());
        assert_eq!(tx_type, TokenTransactionType::Transfer);
        assert!(conversion_info.is_some());
    }

    #[test_all]
    fn a_refunded_send_carries_its_refund_transaction() {
        let info = orchestra_info("ord1", "q1");
        let mut resp = status_response(OrderStatus::Refunded, None);
        resp.order.refund_tx_hash = Some("refund_tx".to_string());
        let updated = apply_terminal_status(&info, &resp).expect("terminal");
        let Some(ConversionInfo::Orchestra { refund_tx_hash, .. }) = updated.conversion_info else {
            panic!("expected Orchestra conversion info");
        };
        assert_eq!(refund_tx_hash.as_deref(), Some("refund_tx"));
    }

    #[cfg(feature = "sqlite")]
    struct RecordingListener(Arc<std::sync::Mutex<Vec<SdkEvent>>>);

    #[cfg(feature = "sqlite")]
    #[macros::async_trait]
    impl EventListener for RecordingListener {
        async fn on_event(&self, event: SdkEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    #[cfg(feature = "sqlite")]
    async fn recording_emitter() -> (EventEmitter, Arc<std::sync::Mutex<Vec<SdkEvent>>>) {
        let emitter = EventEmitter::new(false);
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        emitter
            .add_external_listener(Box::new(RecordingListener(Arc::clone(&events))))
            .await;
        (emitter, events)
    }

    #[cfg(feature = "sqlite")]
    fn closed_receive_row(failure: Option<ReceiveFailure>) -> crate::StoredCrossChainSwap {
        let data = OrchestraSwapData {
            failure,
            ..ordered_receive_swap_data()
        };
        crate::StoredCrossChainSwap {
            is_terminal: true,
            ..stored_receive_row(&data)
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn recording_a_refunded_receive_stores_a_failed_payment_once() {
        let storage = sqlite_storage();
        let data = ordered_receive_swap_data();
        let failure = receive_failure(&refunded_receive_order(), None);

        let recorded = record_failed_receive(&storage, &data, &failure)
            .await
            .unwrap();
        assert!(recorded.is_some());

        let payment = crate::utils::payments::get_payment_with_conversion_details(
            "q_xyz".to_string(),
            Arc::clone(&storage),
        )
        .await
        .unwrap();
        assert_eq!(payment.status, PaymentStatus::Failed);
        assert_eq!(
            payment.conversion_details.map(|details| details.status),
            Some(ConversionStatus::Refunded)
        );
        assert!(matches!(
            payment.details,
            Some(PaymentDetails::Spark {
                conversion_info: Some(ConversionInfo::Orchestra { refund_tx_hash: Some(hash), .. }),
                ..
            }) if hash == "0xrefund"
        ));

        let again = record_failed_receive(&storage, &data, &failure)
            .await
            .unwrap();
        assert!(
            again.is_none(),
            "an unchanged payment is not announced twice"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_refunded_receive_is_recorded_closed_and_announced() {
        let storage = sqlite_storage();
        let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let (emitter, events) = recording_emitter().await;
        swap_storage
            .upsert(&ordered_receive_swap_data())
            .await
            .unwrap();
        let (row, data) = swap_storage.list_active().await.unwrap().remove(0);
        let failure = receive_failure(&refunded_receive_order(), None);

        record_and_close_failed_receive(
            &storage,
            &swap_storage,
            &emitter,
            row,
            data,
            failure.clone(),
        )
        .await
        .unwrap();

        assert!(swap_storage.list_active().await.unwrap().is_empty());
        let closed = storage
            .get_cross_chain_swap(
                super::storage_adapter::PROVIDER_TAG_ORCHESTRA.to_string(),
                "q_xyz".to_string(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(closed.is_terminal);
        let closed: OrchestraSwapData = serde_json::from_str(&closed.data).unwrap();
        assert_eq!(closed.failure, Some(failure));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            SdkEvent::PaymentFailed { payment } if payment.id == "q_xyz"
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_failed_receive_into_an_unknown_token_closes_after_the_grace_window() {
        let live = now_secs().saturating_add(60);
        let past_grace = 1_700_000_120;
        for (expires_at, closed) in [(live, false), (past_grace, true)] {
            let storage = sqlite_storage();
            let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
            swap_storage
                .upsert(&OrchestraSwapData {
                    expires_at,
                    token_identifier: Some("btkn1usdb".to_string()),
                    ..ordered_receive_swap_data()
                })
                .await
                .unwrap();
            let (row, data) = swap_storage.list_active().await.unwrap().remove(0);

            close_receive_into_unknown_token(&swap_storage, row, &data, "btkn1usdb")
                .await
                .unwrap();

            assert_eq!(
                swap_storage.list_active().await.unwrap().is_empty(),
                closed,
                "expires_at {expires_at}"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_refunded_token_receive_is_stored_as_a_token_payment() {
        let storage = sqlite_storage();
        let data = ordered_receive_swap_data();
        let failure = receive_failure(&refunded_receive_order(), Some(usdb_metadata()));

        record_failed_receive(&storage, &data, &failure)
            .await
            .unwrap();

        let payment = crate::utils::payments::get_payment_with_conversion_details(
            "q_xyz".to_string(),
            Arc::clone(&storage),
        )
        .await
        .unwrap();
        assert_eq!(payment.method, PaymentMethod::Token);
        assert!(matches!(
            payment.details,
            Some(PaymentDetails::Token { metadata, conversion_info: Some(_), .. })
                if metadata == usdb_metadata()
        ));
        assert_eq!(
            payment.conversion_details.map(|details| details.status),
            Some(ConversionStatus::Refunded)
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_synced_closed_receive_records_and_announces_the_failed_payment() {
        let storage = sqlite_storage();
        let (emitter, events) = recording_emitter().await;
        let failure = receive_failure(&refunded_receive_order(), None);
        let row = closed_receive_row(Some(failure));

        crate::cross_chain::apply_synced_swap(&storage, &emitter, &row, true)
            .await
            .unwrap();
        crate::cross_chain::apply_synced_swap(&storage, &emitter, &row, true)
            .await
            .unwrap();

        let payment = storage
            .get_payment_by_id("q_xyz".to_string())
            .await
            .unwrap();
        assert_eq!(payment.status, PaymentStatus::Failed);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1, "announced once");
        assert!(matches!(
            &events[0],
            SdkEvent::PaymentFailed { payment } if payment.id == "q_xyz"
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_replayed_closed_receive_records_the_failed_payment_silently() {
        let storage = sqlite_storage();
        let (emitter, events) = recording_emitter().await;
        let failure = receive_failure(&refunded_receive_order(), None);

        crate::cross_chain::apply_synced_swap(
            &storage,
            &emitter,
            &closed_receive_row(Some(failure)),
            false,
        )
        .await
        .unwrap();

        assert!(storage.get_payment_by_id("q_xyz".to_string()).await.is_ok());
        assert!(events.lock().unwrap().is_empty());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_synced_receive_without_a_failure_records_nothing() {
        let storage = sqlite_storage();
        let (emitter, events) = recording_emitter().await;
        let failure = receive_failure(&refunded_receive_order(), None);
        let open = crate::StoredCrossChainSwap {
            is_terminal: false,
            ..closed_receive_row(Some(failure))
        };

        for row in [closed_receive_row(None), open] {
            crate::cross_chain::apply_synced_swap(&storage, &emitter, &row, true)
                .await
                .unwrap();
        }

        assert!(
            storage
                .get_payment_by_id("q_xyz".to_string())
                .await
                .is_err()
        );
        assert!(events.lock().unwrap().is_empty());
    }

    // ---- order lookup ----

    fn order(status: &str) -> Order {
        serde_json::from_value(serde_json::json!({
            "id": "ord_1",
            "status": status,
            "quoteId": "q_1",
            "sourceTxHash": "0xdeposit",
            "destinationTxHash": "0xdelivery",
            "amountIn": "10000000",
            "amountOut": "9950000",
            "refundTxHash": null,
            "errorCode": null,
            "createdAt": "2026-10-29T10:00:00Z",
            "updatedAt": "2026-10-29T10:05:00Z",
        }))
        .unwrap()
    }

    /// Answers Orchestra's `/status` and its public explorer the way an order
    /// lookup sees them, recording each request.
    struct FakeOrchestra {
        quote_status: (u16, serde_json::Value),
        /// Explorer answers by the looked-up id. Any other id is not found.
        explorer: HashMap<String, (u16, serde_json::Value)>,
        requests: std::sync::Mutex<Vec<String>>,
    }

    impl FakeOrchestra {
        fn new(
            quote_status: (u16, serde_json::Value),
            explorer: &[(&str, (u16, serde_json::Value))],
        ) -> Arc<Self> {
            Arc::new(Self {
                quote_status,
                explorer: explorer
                    .iter()
                    .map(|(id, response)| ((*id).to_string(), response.clone()))
                    .collect(),
                requests: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn respond((status, body): &(u16, serde_json::Value)) -> platform_utils::HttpResponse {
            platform_utils::HttpResponse {
                status: *status,
                body: body.to_string(),
                headers: HashMap::new(),
            }
        }
    }

    fn status_body(status: &str) -> serde_json::Value {
        let order = order(status);
        serde_json::json!({
            "order": {
                "id": order.id,
                "status": status,
                "sourceTxHash": order.source_tx_hash,
                "destinationTxHash": order.destination_tx_hash,
                "amountIn": order.amount_in,
                "amountOut": order.amount_out,
                "createdAt": order.created_at,
                "updatedAt": order.updated_at,
            },
            "stages": [],
        })
    }

    /// An explorer answer listing `(order id, status, superseded by)` orders
    /// under quote `q_1`.
    fn explorer_body(orders: &[(&str, &str, Option<&str>)]) -> serde_json::Value {
        let operations: Vec<serde_json::Value> = orders
            .iter()
            .map(|(id, status, successor)| {
                let mut operation = status_body(status)["order"].clone();
                operation["id"] = (*id).into();
                operation["quoteId"] = "q_1".into();
                operation["supersededByOperationId"] =
                    successor.map_or(serde_json::Value::Null, Into::into);
                serde_json::json!({ "operation": operation, "partner": null, "refs": [] })
            })
            .collect();
        serde_json::json!({ "operations": operations, "nextOffset": null })
    }

    fn error_body(code: &str, message: &str) -> serde_json::Value {
        serde_json::json!({ "error": { "code": code, "message": message } })
    }

    fn unused() -> (u16, serde_json::Value) {
        (500, error_body("internal", "unused"))
    }

    #[macros::async_trait]
    impl platform_utils::HttpClient for FakeOrchestra {
        async fn get(
            &self,
            url: String,
            headers: Option<HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            let headers = headers.unwrap_or_default();
            let token = headers.get("X-Read-Token").cloned().unwrap_or_default();
            let key = if headers.contains_key("Authorization") {
                ""
            } else {
                " (no key)"
            };
            let request = format!("GET {url} {token}").trim_end().to_string() + key;
            self.requests.lock().unwrap().push(request);
            match url.split_once("/explorer/operations?q=") {
                Some((_, id)) => Ok(Self::respond(
                    self.explorer
                        .get(id)
                        .unwrap_or(&(404, error_body("not_found", "Operation not found"))),
                )),
                None => Ok(Self::respond(&self.quote_status)),
            }
        }

        async fn post(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            unreachable!("unexpected POST {url}")
        }

        async fn delete(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            unreachable!("unexpected DELETE {url}")
        }
    }

    struct FixedOrchestraConfig;

    #[macros::async_trait]
    impl OrchestraConfigResolver for FixedOrchestraConfig {
        async fn resolve(&self) -> Result<OrchestraConfig, FlashnetError> {
            Ok(OrchestraConfig {
                base_url: "https://orchestra.test".to_string(),
                api_key: "key".to_string(),
            })
        }
    }

    fn quoter(http: Arc<FakeOrchestra>) -> OrchestraQuoter {
        OrchestraQuoter::new(
            Arc::new(FixedOrchestraConfig),
            None,
            Arc::new(FailingFiat),
            http,
        )
    }

    const QUOTE_STATUS: &str =
        "GET https://orchestra.test/v1/orchestration/status?quoteId=q_1 rt_quote";

    fn explorer_request(id: &str) -> String {
        format!("GET https://orchestra.test/v1/explorer/operations?q={id} (no key)")
    }

    #[async_test_all]
    async fn find_order_reads_by_quote_with_a_token() {
        let http = FakeOrchestra::new((200, status_body("completed")), &[]);
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", Some("rt_quote"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.status, OrderStatus::Completed);
        assert_eq!(http.requests(), vec![QUOTE_STATUS]);
    }

    #[async_test_all]
    async fn find_order_finds_none_before_a_deposit() {
        let http = FakeOrchestra::new((404, error_body("not_found", "Order not found")), &[]);
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", Some("rt_quote"))
            .await
            .unwrap();
        assert!(order.is_none());
        assert_eq!(http.requests(), vec![QUOTE_STATUS]);
    }

    #[async_test_all]
    async fn find_order_reads_the_explorer_once_the_token_is_refused() {
        for refused in [
            (
                403,
                error_body("invalid_read_token", "readToken is invalid or expired"),
            ),
            (401, error_body("unauthorized", "Invalid API key")),
        ] {
            let http = FakeOrchestra::new(
                refused,
                &[("q_1", (200, explorer_body(&[("ord_1", "completed", None)])))],
            );
            let order = quoter(Arc::clone(&http))
                .find_order("q_1", Some("rt_quote"))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(order.status, OrderStatus::Completed);
            assert_eq!(
                http.requests(),
                vec![QUOTE_STATUS.to_string(), explorer_request("q_1")]
            );
        }
    }

    #[async_test_all]
    async fn find_order_reads_the_explorer_without_a_token() {
        let http = FakeOrchestra::new(
            unused(),
            &[("q_1", (200, explorer_body(&[("ord_1", "swapping", None)])))],
        );
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.status, OrderStatus::Swapping);
        assert_eq!(http.requests(), vec![explorer_request("q_1")]);
    }

    #[async_test_all]
    async fn find_order_finds_none_when_the_explorer_has_no_order() {
        let http = FakeOrchestra::new(unused(), &[]);
        assert!(
            quoter(http)
                .find_order("q_1", None)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[async_test_all]
    async fn find_order_skips_an_explorer_order_for_another_quote() {
        let http = FakeOrchestra::new(
            unused(),
            &[("q_2", (200, explorer_body(&[("ord_1", "completed", None)])))],
        );
        assert!(
            quoter(http)
                .find_order("q_2", None)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[async_test_all]
    async fn find_order_surfaces_a_misrouted_explorer_404() {
        let http = FakeOrchestra::new(
            unused(),
            &[("q_1", (404, serde_json::json!("404 Not Found")))],
        );
        assert!(quoter(http).find_order("q_1", None).await.is_err());
    }

    #[async_test_all]
    async fn find_order_rejects_an_id_the_explorer_cannot_look_up() {
        let http = FakeOrchestra::new(
            unused(),
            &[(
                "q_typo",
                (
                    400,
                    error_body(
                        "invalid_query",
                        "q must be an order id, quote id, transaction id, or address",
                    ),
                ),
            )],
        );
        assert!(matches!(
            quoter(http).find_order("q_typo", None).await,
            Err(SdkError::InvalidInput(_))
        ));
    }

    #[async_test_all]
    async fn find_order_surfaces_a_provider_outage() {
        let http = FakeOrchestra::new(
            unused(),
            &[("q_1", (503, error_body("internal", "Down for maintenance")))],
        );
        assert!(quoter(http).find_order("q_1", None).await.is_err());
    }

    const ORDER_STATUS: &str =
        "GET https://orchestra.test/v1/orchestration/status?id=ord_1 rt_order";

    #[async_test_all]
    async fn find_order_by_id_reads_with_the_token() {
        let http = FakeOrchestra::new((200, status_body("processing")), &[]);
        let order = quoter(Arc::clone(&http))
            .find_order_by_id("ord_1", Some("rt_order"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.status, OrderStatus::Processing);
        assert_eq!(http.requests(), vec![ORDER_STATUS]);
    }

    #[async_test_all]
    async fn find_order_by_id_reads_the_explorer_once_the_token_is_refused() {
        let http = FakeOrchestra::new(
            (
                403,
                error_body("invalid_read_token", "readToken is invalid or expired"),
            ),
            &[(
                "ord_1",
                (
                    200,
                    explorer_body(&[("ord_2", "completed", None), ("ord_1", "expired", None)]),
                ),
            )],
        );
        let order = quoter(Arc::clone(&http))
            .find_order_by_id("ord_1", Some("rt_order"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.id, "ord_1");
        assert_eq!(order.status, OrderStatus::Expired);
        assert_eq!(
            http.requests(),
            vec![ORDER_STATUS.to_string(), explorer_request("ord_1")]
        );
    }

    #[async_test_all]
    async fn find_order_by_id_finds_none_when_the_explorer_has_no_order() {
        let http = FakeOrchestra::new(unused(), &[]);
        assert!(
            quoter(Arc::clone(&http))
                .find_order_by_id("ord_1", None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(http.requests(), vec![explorer_request("ord_1")]);
    }

    #[async_test_all]
    async fn find_order_prefers_the_order_that_recovered_a_replaced_deposit() {
        let http = FakeOrchestra::new(
            unused(),
            &[(
                "q_1",
                (
                    200,
                    explorer_body(&[
                        ("ord_1", "unfulfilled", Some("ord_2")),
                        ("ord_2", "completed", None),
                    ]),
                ),
            )],
        );
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.id, "ord_2");
        assert_eq!(http.requests(), vec![explorer_request("q_1")]);
    }

    #[async_test_all]
    async fn find_order_follows_a_replaced_deposit_to_its_recovery() {
        let mut replaced = status_body("unfulfilled");
        replaced["order"]["supersededByOperationId"] = "ord_2".into();
        let http = FakeOrchestra::new(
            (200, replaced),
            &[(
                "ord_2",
                (200, explorer_body(&[("ord_2", "completed", None)])),
            )],
        );
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", Some("rt_quote"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.id, "ord_2");
        assert_eq!(order.status, OrderStatus::Completed);
        assert_eq!(
            http.requests(),
            vec![QUOTE_STATUS.to_string(), explorer_request("ord_2")]
        );
    }

    #[async_test_all]
    async fn find_order_keeps_the_order_read_when_its_successor_cannot_be_read() {
        let mut replaced = status_body("unfulfilled");
        replaced["order"]["supersededByOperationId"] = "ord_2".into();
        let http = FakeOrchestra::new(
            (200, replaced),
            &[(
                "ord_2",
                (429, error_body("rate_limited", "Too many requests")),
            )],
        );
        let order = quoter(http)
            .find_order("q_1", Some("rt_quote"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.id, "ord_1");
        assert_eq!(order.status, OrderStatus::Unfulfilled);
    }

    #[async_test_all]
    async fn find_order_takes_the_oldest_of_several_live_orders() {
        let mut body = explorer_body(&[("ord_2", "refunded", None), ("ord_1", "completed", None)]);
        body["operations"][0]["operation"]["createdAt"] = "2026-10-29T11:00:00Z".into();
        let http = FakeOrchestra::new(unused(), &[("q_1", (200, body))]);
        let order = quoter(http).find_order("q_1", None).await.unwrap().unwrap();
        assert_eq!(order.id, "ord_1");
    }

    #[async_test_all]
    async fn find_order_stops_following_a_recovery_loop() {
        let http = FakeOrchestra::new(
            unused(),
            &[
                (
                    "q_1",
                    (
                        200,
                        explorer_body(&[("ord_1", "unfulfilled", Some("ord_2"))]),
                    ),
                ),
                (
                    "ord_1",
                    (
                        200,
                        explorer_body(&[("ord_1", "unfulfilled", Some("ord_2"))]),
                    ),
                ),
                (
                    "ord_2",
                    (
                        200,
                        explorer_body(&[("ord_2", "unfulfilled", Some("ord_1"))]),
                    ),
                ),
            ],
        );
        let order = quoter(Arc::clone(&http))
            .find_order("q_1", None)
            .await
            .unwrap();
        assert!(order.is_some());
        assert_eq!(http.requests().len(), 1 + MAX_RECOVERY_HOPS);
    }

    /// Answers Orchestra's `/estimate` and `/quote`, quoting whatever amount
    /// is asked for, and records each request.
    struct FakeQuoting {
        estimated_out: &'static str,
        quoted_out: &'static str,
        requests: std::sync::Mutex<Vec<String>>,
    }

    #[macros::async_trait]
    impl platform_utils::HttpClient for FakeQuoting {
        async fn get(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            self.requests.lock().unwrap().push(format!("GET {url}"));
            let body = serde_json::json!({
                "estimatedOut": self.estimated_out, "feeAmount": "0", "feeBps": 0,
                "totalFeeAmount": "0", "feeAsset": "USDC",
            });
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: body.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn post(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            body: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            let body = body.unwrap_or_default();
            self.requests
                .lock()
                .unwrap()
                .push(format!("POST {url} {body}"));
            let request: serde_json::Value = serde_json::from_str(&body).unwrap();
            let quote = serde_json::json!({
                "quoteId": "q_c2c", "depositAddress": "0x00000000000000000000000000000000000000d0",
                "amountIn": request["amount"], "estimatedOut": self.quoted_out,
                "feeAmount": "0", "totalFeeAmount": "0", "feeAsset": "USDC", "feeBps": 0,
                "expiresAt": "2026-09-23T07:08:28.560Z", "readToken": "rt_c2c",
            });
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: quote.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn delete(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            unreachable!("unexpected DELETE {url}")
        }
    }

    /// A `FiatService` quoting BTC at $75,000.
    struct FixedFiat;

    #[macros::async_trait]
    impl FiatService for FixedFiat {
        async fn fetch_fiat_currencies(
            &self,
        ) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
            Ok(Vec::new())
        }
        async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
            Ok(vec![Rate {
                coin: "USD".to_string(),
                value: 75_000.0,
            }])
        }
    }

    /// Lists a Lightning to Base USDC route, estimates a 1% fee on it, and
    /// answers `/onramp` with `responses` in turn, recording each order
    /// request's body. Each order charges the amount it was asked for.
    struct FakeOnramp {
        responses: std::sync::Mutex<Vec<(u16, serde_json::Value)>>,
        orders: std::sync::Mutex<Vec<serde_json::Value>>,
    }

    impl FakeOnramp {
        fn new(responses: Vec<(u16, serde_json::Value)>) -> Arc<Self> {
            Arc::new(Self {
                responses: std::sync::Mutex::new(responses),
                orders: std::sync::Mutex::new(Vec::new()),
            })
        }
    }

    #[macros::async_trait]
    impl platform_utils::HttpClient for FakeOnramp {
        async fn get(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            if url.contains("/v1/orchestration/estimate") {
                let estimate = serde_json::json!({
                    "estimatedOut": "8910000", "feeAmount": "90000", "feeBps": 100,
                    "totalFeeAmount": "90000", "feeAsset": "USDC",
                });
                return Ok(platform_utils::HttpResponse {
                    status: 200,
                    body: estimate.to_string(),
                    headers: HashMap::new(),
                });
            }
            assert!(
                url.contains("/v1/orchestration/limits"),
                "unexpected GET {url}"
            );
            let routes = serde_json::json!({ "routes": [{
                "sourceChain": "lightning", "sourceAsset": "BTC",
                "destinationChain": "base", "destinationAsset": "USDC",
                "source": {
                    "chain": "lightning", "asset": "BTC", "contractAddress": null,
                    "decimals": 8, "chainId": null,
                },
                "destination": {
                    "chain": "base", "asset": "USDC", "contractAddress": BASE_USDC,
                    "decimals": 6, "chainId": "8453",
                },
                "limits": {},
            }]});
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: routes.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn post(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            body: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            assert!(
                url.ends_with("/v1/orchestration/onramp")
                    || url.ends_with("/v1/orchestration/quote"),
                "unexpected POST {url}"
            );
            let order: serde_json::Value = serde_json::from_str(&body.unwrap_or_default()).unwrap();
            let (status, mut body) = self.responses.lock().unwrap().remove(0);
            if body.get("amountIn").is_some() {
                body["amountIn"] = order["amount"].clone();
            }
            self.orders.lock().unwrap().push(order);
            Ok(platform_utils::HttpResponse {
                status,
                body: body.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn delete(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            unreachable!("unexpected DELETE {url}")
        }
    }

    const BASE_USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";

    fn base_usdc_route() -> CrossChainRoutePair {
        CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: "base".to_string(),
            chain_id: Some("8453".to_string()),
            asset: "USDC".to_string(),
            contract_address: Some(BASE_USDC.to_string()),
            decimals: 6,
            exact_out_eligible: false,
            accepted_assets: Vec::new(),
            delivery_methods: vec![DeliveryMethod::Lightning],
            requested_amount: None,
        }
    }

    /// An onramp order for 12,320 sats delivering 9.17 USDC, as Orchestra
    /// answered one with the `breez_sdk` affiliate.
    fn base_usdc_onramp_order() -> serde_json::Value {
        serde_json::json!({
            "orderId": "ord_1", "quoteId": "q_1",
            "depositAddress": "lnbc123200n1pinvoice",
            "amountIn": "12320", "estimatedOut": "9170000",
            "feeAmount": "59241", "roundingFeeAmount": "1624", "feeBps": 64,
            "totalFeeAmount": "70062", "feeAsset": "USDC",
            "feeAssetDetails": {
                "chain": "solana", "asset": "USDC", "contractAddress": "EPjF", "decimals": 6,
            },
            "appFees": [{
                "affiliateId": "breez_sdk", "recipient": "spark1fees", "feeBps": 10,
                "amount": "9197",
            }],
            "expiresAt": "2026-11-10T22:47:46.800Z",
            "amountMode": "exact_in", "effectiveSlippageBps": 1000,
            "readToken": "rt_order",
        })
    }

    fn onramp_quoter(http: &Arc<FakeOnramp>, partner_id: Option<&str>) -> OrchestraQuoter {
        OrchestraQuoter::new(
            Arc::new(FixedOrchestraConfig),
            partner_id.map(str::to_string),
            Arc::new(FixedFiat),
            Arc::clone(http) as Arc<dyn platform_utils::HttpClient>,
        )
    }

    #[async_test_all]
    async fn onramp_send_orders_exact_in_with_the_affiliates_and_refund_address() {
        let http = FakeOnramp::new(vec![(200, base_usdc_onramp_order())]);
        let order = onramp_quoter(&http, Some("p1"))
            .prepare_onramp_send(
                "0xrecipient",
                &base_usdc_route(),
                12_320,
                100,
                CrossChainFeeMode::FeesIncluded,
                Some("alice@cash.app"),
            )
            .await
            .unwrap();

        assert_eq!(
            *http.orders.lock().unwrap(),
            vec![serde_json::json!({
                "destinationChain": "base", "destinationAsset": "USDC",
                "recipientAddress": "0xrecipient", "amount": "12320",
                "amountMode": "exact_in", "refundAddress": "alice@cash.app",
                "tag": "p1", "affiliateIds": ["breez_sdk", "breez_p1"],
            })]
        );
        assert_eq!(order.order_id, "ord_1");
        let prepared = order.prepared;
        assert_eq!(prepared.quote_read_token.as_deref(), Some("rt_order"));
        let CrossChainProviderContext::Orchestra {
            quote_id,
            deposit_address,
            deposit_amount,
        } = prepared.provider_context
        else {
            panic!("not an Orchestra order");
        };
        assert_eq!(quote_id, "q_1");
        assert_eq!(deposit_address, "lnbc123200n1pinvoice");
        assert_eq!(deposit_amount, 12_320);
        assert_eq!(prepared.estimated_out, 9_170_000);
        assert_eq!(prepared.service_fee_amount, 70_062);
        assert_eq!(prepared.service_fee_asset.as_deref(), Some("USDC"));
        // 12,320 sats at $75,000 is $9.24.
        assert_eq!(prepared.asset_amount_in, 9_240_000);
        assert_eq!(prepared.expires_at, "2026-11-10T22:47:46.800Z");
    }

    /// A delivery that `reserve` plus `bps` of the amount come off, rejected
    /// below `floor` and above `ceiling`. A Bitcoin on-chain exit in sats, or
    /// with `usd_per_btc` set, a 6-decimal USD stablecoin rounded down to the
    /// cent.
    #[derive(Clone, Copy)]
    struct FakeExit {
        reserve: u128,
        bps: u32,
        floor: u128,
        ceiling: Option<u128>,
        usd_per_btc: Option<u128>,
    }

    /// Lists one Lightning route to `destination`, answers `/estimate` with
    /// `estimate` and `/quote` with `quote`, charging the amount each quote
    /// asks for. Records the estimate URLs and the quote request bodies.
    struct FakeNativeQuoting {
        destination: serde_json::Value,
        estimate: serde_json::Value,
        /// When set, `/estimate` prices a Bitcoin on-chain exit.
        exit: Option<FakeExit>,
        quote: serde_json::Value,
        /// Answers to `/quote` ahead of `quote`, in order.
        queued_quotes: std::sync::Mutex<Vec<serde_json::Value>>,
        estimates: std::sync::Mutex<Vec<String>>,
        quotes: std::sync::Mutex<Vec<serde_json::Value>>,
    }

    impl FakeNativeQuoting {
        fn new(
            destination: serde_json::Value,
            estimate: serde_json::Value,
            quote: serde_json::Value,
        ) -> Arc<Self> {
            Arc::new(Self {
                destination,
                estimate,
                exit: None,
                quote,
                queued_quotes: std::sync::Mutex::new(Vec::new()),
                estimates: std::sync::Mutex::new(Vec::new()),
                quotes: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn bitcoin_exit(exit: FakeExit, quote: serde_json::Value) -> Arc<Self> {
            Self::exit_to(&native_route("bitcoin", None, "BTC", 8), exit, quote)
        }

        fn exit_to(
            route: &CrossChainRoutePair,
            exit: FakeExit,
            quote: serde_json::Value,
        ) -> Arc<Self> {
            Arc::new(Self {
                destination: native_destination(route),
                estimate: serde_json::json!({}),
                exit: Some(exit),
                quote,
                queued_quotes: std::sync::Mutex::new(Vec::new()),
                estimates: std::sync::Mutex::new(Vec::new()),
                quotes: std::sync::Mutex::new(Vec::new()),
            })
        }

        fn exit_estimate(&self, url: &str) -> (u16, serde_json::Value) {
            let Some(exit) = self.exit else {
                return (200, self.estimate.clone());
            };
            let amount: u128 = url
                .split(['?', '&'])
                .find_map(|param| param.strip_prefix("amount="))
                .unwrap()
                .parse()
                .unwrap();
            let value = exit
                .usd_per_btc
                .map_or(amount, |rate| amount.saturating_mul(rate) / 100);
            // Orchestra reports its own fee, but not the reserve.
            let provider_fee = value.saturating_mul(exit.bps.into()) / 10_000;
            let mut delivered = value
                .saturating_sub(exit.reserve)
                .saturating_sub(provider_fee);
            if exit.usd_per_btc.is_some() {
                delivered = delivered.saturating_sub(delivered % 10_000);
            }
            if delivered < exit.floor {
                let message = format!("Estimated output ({delivered}) is too small");
                return (
                    400,
                    serde_json::json!({ "error": {
                        "code": "amount_too_small", "message": message,
                    }}),
                );
            }
            if exit.ceiling.is_some_and(|ceiling| delivered > ceiling) {
                let message = format!("Estimated output ({delivered}) is too large");
                return (
                    400,
                    serde_json::json!({ "error": {
                        "code": "amount_too_large", "message": message,
                    }}),
                );
            }
            let fee_asset = if exit.usd_per_btc.is_some() {
                "USDC"
            } else {
                "BTC"
            };
            let mut estimate =
                native_quote(&delivered.to_string(), &provider_fee.to_string(), fee_asset);
            estimate["feeBps"] = exit.bps.into();
            (200, estimate)
        }

        fn quoter(self: &Arc<Self>, fiat: Arc<dyn FiatService>) -> OrchestraQuoter {
            OrchestraQuoter::new(
                Arc::new(FixedOrchestraConfig),
                None,
                fiat,
                Arc::clone(self) as Arc<dyn platform_utils::HttpClient>,
            )
        }
    }

    #[macros::async_trait]
    impl platform_utils::HttpClient for FakeNativeQuoting {
        async fn get(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            let (status, body) = if url.contains("/v1/orchestration/estimate") {
                let answer = self.exit_estimate(&url);
                self.estimates.lock().unwrap().push(url);
                answer
            } else {
                assert!(
                    url.contains("/v1/orchestration/limits"),
                    "unexpected GET {url}"
                );
                let routes = serde_json::json!({ "routes": [{
                    "sourceChain": "lightning", "sourceAsset": "BTC",
                    "destinationChain": self.destination["chain"],
                    "destinationAsset": self.destination["asset"],
                    "source": {
                        "chain": "lightning", "asset": "BTC", "contractAddress": null,
                        "decimals": 8, "chainId": null,
                    },
                    "destination": self.destination,
                    "limits": {},
                }]});
                (200, routes)
            };
            Ok(platform_utils::HttpResponse {
                status,
                body: body.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn post(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            body: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            assert!(
                url.ends_with("/v1/orchestration/quote")
                    || url.ends_with("/v1/orchestration/onramp"),
                "unexpected POST {url}"
            );
            let request: serde_json::Value =
                serde_json::from_str(&body.unwrap_or_default()).unwrap();
            let mut queued = self.queued_quotes.lock().unwrap();
            let mut quote = if queued.is_empty() {
                self.quote.clone()
            } else {
                queued.remove(0)
            };
            drop(queued);
            quote["amountIn"] = request["amount"].clone();
            self.quotes.lock().unwrap().push(request);
            Ok(platform_utils::HttpResponse {
                status: 200,
                body: quote.to_string(),
                headers: HashMap::new(),
            })
        }

        async fn delete(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            unreachable!("unexpected DELETE {url}")
        }
    }

    fn native_route(
        chain: &str,
        chain_id: Option<&str>,
        asset: &str,
        decimals: u8,
    ) -> CrossChainRoutePair {
        CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: chain.to_string(),
            chain_id: chain_id.map(str::to_string),
            asset: asset.to_string(),
            contract_address: None,
            decimals,
            exact_out_eligible: false,
            accepted_assets: Vec::new(),
            delivery_methods: vec![DeliveryMethod::Lightning],
            requested_amount: None,
        }
    }

    fn native_destination(route: &CrossChainRoutePair) -> serde_json::Value {
        serde_json::json!({
            "chain": route.chain, "asset": route.asset, "contractAddress": null,
            "decimals": route.decimals, "chainId": route.chain_id,
        })
    }

    fn native_quote(estimated_out: &str, total_fee: &str, fee_asset: &str) -> serde_json::Value {
        serde_json::json!({
            "quoteId": "q_1", "depositAddress": "lnbc1pinvoice",
            "amountIn": "0", "estimatedOut": estimated_out,
            "feeAmount": total_fee, "totalFeeAmount": total_fee, "feeAsset": fee_asset,
            "feeAssetDetails": { "decimals": if fee_asset == "BTC" { 8 } else { 6 } },
            "feeBps": 65, "expiresAt": "2026-11-23T12:02:00.000Z",
        })
    }

    #[async_test_all]
    async fn lightning_send_to_a_native_coin_adds_the_fees_on_top_in_sats() {
        let route = native_route("base", Some("8453"), "ETH", 18);
        // 100,000 sats buy 0.0395 ETH after a 0.377 USDC fee.
        let http = FakeNativeQuoting::new(
            native_destination(&route),
            native_quote("39500000000000000", "377000", "USDC"),
            native_quote("39600000000000000", "377000", "USDC"),
        );
        let prepared = http
            .quoter(Arc::new(FixedFiat))
            .quote_send(
                "0xrecipient",
                &route,
                100_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
            .unwrap();

        let estimates = http.estimates.lock().unwrap().clone();
        let [estimate] = estimates.as_slice() else {
            panic!("expected one estimate, got {estimates:?}");
        };
        // The amount is probed as given, not converted at USD parity.
        assert!(estimate.contains("amount=100000"), "{estimate}");
        assert!(estimate.contains("affiliateIds=breez_sdk"), "{estimate}");
        let quote = http.quotes.lock().unwrap()[0].clone();
        // 0.377 USDC at $75,000 is 502.67 sats, rounded up.
        assert_eq!(quote["amount"], "100503");
        assert_eq!(quote["affiliateIds"], serde_json::json!(["breez_sdk"]));
        assert_eq!(prepared.amount_in, 100_503);
        assert_eq!(prepared.estimated_out, 39_600_000_000_000_000);
        assert_eq!(prepared.asset_amount_in, prepared.estimated_out);
        assert_eq!(prepared.fee_amount, 0);
        assert_eq!(prepared.service_fee_amount, 377_000);
        assert_eq!(prepared.service_fee_asset.as_deref(), Some("USDC"));
    }

    #[async_test_all]
    async fn lightning_send_to_a_native_coin_rejects_a_quote_short_of_the_estimate() {
        let route = native_route("base", Some("8453"), "ETH", 18);
        let http = FakeNativeQuoting::new(
            native_destination(&route),
            native_quote("39500000000000000", "377000", "USDC"),
            // 2% short of what the payment buys before fees.
            native_quote("38900000000000000", "377000", "USDC"),
        );
        let result = http
            .quoter(Arc::new(FixedFiat))
            .quote_send(
                "0xrecipient",
                &route,
                100_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await;
        assert!(
            matches!(&result, Err(SdkError::InvalidInput(message)) if message.contains("drift")),
            "{result:?}"
        );
        // Quoted again with the 0.0008 ETH shortfall at the estimate's rate.
        let amounts: Vec<_> = http
            .quotes
            .lock()
            .unwrap()
            .iter()
            .map(|quote| quote["amount"].clone())
            .collect();
        assert_eq!(amounts, ["100503", "102528"]);
    }

    #[async_test_all]
    async fn lightning_send_to_a_native_coin_quotes_again_past_a_cost_the_estimate_leaves_out() {
        let route = native_route("tron", Some("728126428"), "TRX", 6);
        // 2,000 sats buy 4.4 TRX after a 0.01 USDC fee. The quote takes 1 TRX
        // more, as Tron does to activate a new account.
        let http = FakeNativeQuoting::new(
            native_destination(&route),
            native_quote("4400000", "10000", "USDC"),
            native_quote("4432000", "10000", "USDC"),
        );
        http.queued_quotes
            .lock()
            .unwrap()
            .push(native_quote("3431000", "10000", "USDC"));
        let prepared = http
            .quoter(Arc::new(FixedFiat))
            .quote_send(
                "Trecipient",
                &route,
                2_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
            .unwrap();

        // The 1 TRX shortfall of 4.431017 TRX is 455 sats at the estimate's
        // rate.
        let amounts: Vec<_> = http
            .quotes
            .lock()
            .unwrap()
            .iter()
            .map(|quote| quote["amount"].clone())
            .collect();
        assert_eq!(amounts, ["2014", "2469"]);
        assert_eq!(prepared.amount_in, 2_469);
        assert_eq!(prepared.estimated_out, 4_432_000);
    }

    #[async_test_all]
    async fn lightning_send_to_bitcoin_on_chain_counts_the_exit_reserve_as_fee() {
        let route = native_route("bitcoin", None, "BTC", 8);
        // Orchestra reports a 100-sat fee at 10 bp, but 2,290 sats never
        // arrive.
        let mut estimate = native_quote("97710", "100", "BTC");
        estimate["feeBps"] = 10.into();
        let http = FakeNativeQuoting::new(
            native_destination(&route),
            estimate,
            native_quote("99990", "100", "BTC"),
        );
        let prepared = http
            .quoter(Arc::new(FailingFiat))
            .quote_send(
                "bc1qrecipient",
                &route,
                100_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
            .unwrap();

        // 102,293 sats pay the 2,190-sat reserve and 10 bp, and deliver 100,000.
        assert_eq!(prepared.amount_in, 102_293);
        assert_eq!(prepared.estimated_out, 99_990);
        assert_eq!(prepared.service_fee_amount, 2_303);
        assert_eq!(prepared.service_fee_asset, None);
        // Orchestra rejects a fee plan on a route that only moves BTC.
        let estimate = http.estimates.lock().unwrap()[0].clone();
        assert!(!estimate.contains("affiliateIds"), "{estimate}");
        let quote = http.quotes.lock().unwrap()[0].clone();
        assert!(quote.get("affiliateIds").is_none(), "{quote}");
        assert!(quote.get("affiliateErrorMode").is_none(), "{quote}");
    }

    const EXIT: FakeExit = FakeExit {
        reserve: 1_470,
        bps: 25,
        floor: 8_530,
        ceiling: None,
        usd_per_btc: None,
    };

    #[async_test_all]
    async fn lightning_send_to_bitcoin_on_chain_sizes_the_fee_above_the_exit_minimum() {
        // 9,000 sats clear the 8,530-sat minimum, but less the 1,492-sat fee
        // they don't.
        let http = FakeNativeQuoting::bitcoin_exit(EXIT, native_quote("9000", "25", "BTC"));
        let prepared = http
            .quoter(Arc::new(FailingFiat))
            .quote_send(
                "bc1qrecipient",
                &native_route("bitcoin", None, "BTC", 8),
                9_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
            .unwrap();

        let estimates = http.estimates.lock().unwrap().clone();
        let [first, doubled, sized] = estimates.as_slice() else {
            panic!("expected three estimates, got {estimates:?}");
        };
        assert!(first.contains("amount=9000"), "{first}");
        // 18,000 sats pay a 1,515-sat fee. 10,497 sats pay the 1,470-sat
        // reserve and 25 bp, and deliver at least 9,000.
        assert!(doubled.contains("amount=18000"), "{doubled}");
        assert!(sized.contains("amount=10515"), "{sized}");
        assert_eq!(prepared.amount_in, 10_497);
        assert_eq!(prepared.estimated_out, 9_000);
        assert_eq!(prepared.service_fee_amount, 1_497);
    }

    #[async_test_all]
    async fn lightning_send_to_bitcoin_on_chain_below_the_exit_minimum_fails() {
        let http = FakeNativeQuoting::bitcoin_exit(EXIT, native_quote("8000", "25", "BTC"));
        let result = http
            .quoter(Arc::new(FailingFiat))
            .quote_send(
                "bc1qrecipient",
                &native_route("bitcoin", None, "BTC", 8),
                8_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await;

        assert!(
            matches!(
                result,
                Err(SdkError::CrossChainAmountOutOfRange {
                    too_small: true,
                    ..
                })
            ),
            "{result:?}"
        );
        assert!(http.quotes.lock().unwrap().is_empty());
    }

    /// USDT on Tron: a $1.15 delivery cost and 10 bp come off, at $74,250 a
    /// bitcoin, and less than $5 delivered is rejected.
    const TRON_USDT_EXIT: FakeExit = FakeExit {
        reserve: 1_150_000,
        bps: 10,
        floor: 5_000_000,
        ceiling: None,
        usd_per_btc: Some(74_250),
    };

    fn tron_usdt_route() -> CrossChainRoutePair {
        let mut route = native_route("tron", Some("728126428"), "USDT", 6);
        route.accepted_assets = vec![CrossChainAcceptedAsset {
            asset: SparkAsset::Bitcoin,
            limits: Some(CrossChainRouteLimits {
                min_amount: Some(1_200),
                max_amount: None,
                min_usd_cents: Some(500),
                max_usd_cents: None,
            }),
        }];
        route
    }

    async fn send_to_tron_usdt(
        http: &Arc<FakeNativeQuoting>,
        amount: u128,
    ) -> Result<CrossChainSendPrepared, SdkError> {
        http.quoter(Arc::new(FixedFiat))
            .quote_send(
                "Trecipient",
                &tron_usdt_route(),
                amount,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
    }

    fn estimated_amounts(http: &FakeNativeQuoting) -> Vec<u128> {
        http.estimates
            .lock()
            .unwrap()
            .iter()
            .map(|url| {
                url.split(['?', '&'])
                    .find_map(|param| param.strip_prefix("amount="))
                    .unwrap()
                    .parse()
                    .unwrap()
            })
            .collect()
    }

    #[async_test_all]
    async fn send_to_a_stablecoin_sizes_past_a_fixed_cost_the_first_probe_misses() {
        let http = FakeNativeQuoting::exit_to(
            &tron_usdt_route(),
            TRON_USDT_EXIT,
            native_quote("5100000", "6260", "USDC"),
        );
        // 6,680 sats is $5.01 at $75,000.
        let prepared = send_to_tron_usdt(&http, 6_680).await.unwrap();

        // 6,680 sats deliver $3.80 and 13,360 deliver $8.75. $3.73 less at
        // $75,000 less the 10 bp fee, with 1% of that kept in, is 8,432 sats,
        // which deliver $5.10 at Orchestra's price.
        assert_eq!(estimated_amounts(&http), vec![6_680, 13_360, 8_432]);
        assert_eq!(http.quotes.lock().unwrap()[0]["amount"], "8432");
        assert_eq!(prepared.amount_in, 8_432);
        assert_eq!(prepared.estimated_out, 5_100_000);
    }

    #[async_test_all]
    async fn send_to_a_stablecoin_below_its_delivery_minimum_fails() {
        let http = FakeNativeQuoting::exit_to(
            &tron_usdt_route(),
            TRON_USDT_EXIT,
            native_quote("3760000", "4950", "USDC"),
        );
        // 5,000 sats is $3.75 at $75,000.
        let result = send_to_tron_usdt(&http, 5_000).await;

        assert_eq!(estimated_amounts(&http), vec![5_000, 10_000, 6_698]);
        assert!(
            matches!(
                result,
                Err(SdkError::CrossChainAmountOutOfRange {
                    too_small: true,
                    bound_usd_cents: Some(500),
                    ..
                })
            ),
            "{result:?}"
        );
        assert!(http.quotes.lock().unwrap().is_empty());
    }

    #[async_test_all]
    async fn send_to_a_stablecoin_stops_doubling_a_rejected_probe() {
        let http = FakeNativeQuoting::exit_to(
            &tron_usdt_route(),
            TRON_USDT_EXIT,
            native_quote("0", "0", "USDC"),
        );
        let result = send_to_tron_usdt(&http, 500).await;

        assert_eq!(estimated_amounts(&http), vec![500, 1_000, 2_000, 4_000]);
        assert!(
            matches!(
                result,
                Err(SdkError::CrossChainAmountOutOfRange {
                    too_small: true,
                    ..
                })
            ),
            "{result:?}"
        );
    }

    #[async_test_all]
    async fn send_to_a_stablecoin_adds_a_fixed_cost_rather_than_scaling_it() {
        let http = FakeNativeQuoting::exit_to(
            &tron_usdt_route(),
            TRON_USDT_EXIT,
            native_quote("7010000", "8171", "USDC"),
        );
        // 9,333 sats is $7.00 at $75,000.
        let prepared = send_to_tron_usdt(&http, 9_333).await.unwrap();

        // 9,333 sats deliver $5.77. Scaling by that asks 11,322 sats. The $1.24
        // short at $75,000 less the 10 bp fee, plus 1%, asks 11,005, which
        // deliver $7.01 at Orchestra's price.
        assert_eq!(estimated_amounts(&http), vec![9_333]);
        assert_eq!(http.quotes.lock().unwrap()[0]["amount"], "11005");
        assert_eq!(prepared.amount_in, 11_005);
    }

    #[async_test_all]
    async fn send_to_a_stablecoin_at_its_minimum_clears_a_higher_provider_price() {
        // Orchestra prices bitcoin 0.5% above the SDK's $75,000.
        let exit = FakeExit {
            usd_per_btc: Some(75_375),
            ..TRON_USDT_EXIT
        };
        let http = FakeNativeQuoting::exit_to(
            &tron_usdt_route(),
            exit,
            native_quote("5030000", "6186", "USDC"),
        );
        // 6,667 sats is $5.00 at $75,000.
        let prepared = send_to_tron_usdt(&http, 6_667).await.unwrap();

        // 13,334 sats deliver $8.89. Moving $3.88 back at the SDK's price
        // without the 1% kept in leaves under $5.
        assert_eq!(estimated_amounts(&http), vec![6_667, 13_334, 8_208]);
        assert_eq!(prepared.amount_in, 8_208);
    }

    #[async_test_all]
    async fn send_to_a_stablecoin_keeps_the_rejection_when_doubling_overshoots() {
        let exit = FakeExit {
            ceiling: Some(6_000_000),
            ..TRON_USDT_EXIT
        };
        let http =
            FakeNativeQuoting::exit_to(&tron_usdt_route(), exit, native_quote("0", "0", "USDC"));
        // 6,680 sats deliver $3.80 and 13,360 deliver $8.75, over the $6 ceiling.
        let result = send_to_tron_usdt(&http, 6_680).await;

        assert_eq!(estimated_amounts(&http), vec![6_680, 13_360]);
        assert!(
            matches!(
                result,
                Err(SdkError::CrossChainAmountOutOfRange {
                    too_small: true,
                    bound_usd_cents: Some(500),
                    ..
                })
            ),
            "{result:?}"
        );
    }

    fn probe(probe_in: u128, probe_out: u128) -> SizedDeposit {
        SizedDeposit {
            required_in: probe_in,
            target: probe_out,
            probe_in,
            probe_out,
            fee_bps: 0,
        }
    }

    #[test_all]
    fn deposit_at_rate_moves_from_the_probe_at_the_rate_with_a_margin() {
        // A probe of 100,000 delivering 30,000, at 2 in per 1 out. 1% of each
        // move goes toward the larger deposit.
        let accepted = probe(100_000, 30_000);
        assert_eq!(deposit_at_rate(30_000, &accepted, 2, 1).unwrap(), 100_000);
        assert_eq!(deposit_at_rate(10_000, &accepted, 2, 1).unwrap(), 60_400);
        assert_eq!(deposit_at_rate(55_000, &accepted, 2, 1).unwrap(), 150_500);
    }

    #[test_all]
    fn deposit_at_rate_rounds_toward_the_larger_deposit() {
        let accepted = probe(100_000, 30_000);
        // 3,333.3 less in, of which 34 stays, and 3,333.3 more in, plus 34.
        assert_eq!(deposit_at_rate(29_000, &accepted, 10, 3).unwrap(), 96_701);
        assert_eq!(deposit_at_rate(31_000, &accepted, 10, 3).unwrap(), 103_368);
    }

    #[test_all]
    fn deposit_at_rate_rejects_a_zero_rate() {
        assert!(deposit_at_rate(30, &probe(100, 20), 2, 0).is_err());
    }

    #[test_all]
    fn one_cent_follows_the_decimals() {
        assert_eq!(one_cent(6), 10_000);
        assert_eq!(one_cent(8), 1_000_000);
        assert_eq!(one_cent(18), 10_000_000_000_000_000);
        assert_eq!(one_cent(0), 1);
    }

    #[test_all]
    fn only_a_route_that_moves_btc_alone_takes_no_fee_plan() {
        assert!(!takes_fee_plan("BTC", "BTC"));
        assert!(!takes_fee_plan("btc", "BTC"));
        assert!(takes_fee_plan("BTC", "ETH"));
        assert!(takes_fee_plan("BTC", "USDC"));
        assert!(takes_fee_plan("USDC", "BTC"));
    }

    #[async_test_all]
    async fn onramp_send_to_bitcoin_on_chain_names_no_affiliates() {
        let route = native_route("bitcoin", None, "BTC", 8);
        let http = FakeNativeQuoting::new(
            native_destination(&route),
            serde_json::json!({}),
            base_usdc_onramp_order(),
        );
        http.quoter(Arc::new(FailingFiat))
            .prepare_onramp_send(
                "bc1qrecipient",
                &route,
                20_000,
                100,
                CrossChainFeeMode::FeesIncluded,
                Some("alice@cash.app"),
            )
            .await
            .unwrap();

        let order = http.quotes.lock().unwrap()[0].clone();
        assert_eq!(order["destinationChain"], "bitcoin");
        assert_eq!(order["refundAddress"], "alice@cash.app");
        assert!(order.get("affiliateIds").is_none(), "{order}");
    }

    #[async_test_all]
    async fn lightning_send_to_a_native_coin_with_fees_included_charges_the_amount() {
        let route = native_route("solana", Some("solana:5eykt"), "SOL", 9);
        let http = FakeNativeQuoting::new(
            native_destination(&route),
            serde_json::json!({}),
            native_quote("423086746", "200000", "USDC"),
        );
        let prepared = http
            .quoter(Arc::new(FailingFiat))
            .quote_send(
                "So1recipient",
                &route,
                50_000,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesIncluded,
                None,
            )
            .await
            .unwrap();

        assert!(http.estimates.lock().unwrap().is_empty());
        assert_eq!(prepared.amount_in, 50_000);
        assert_eq!(prepared.asset_amount_in, 423_086_746);
    }

    #[async_test_all]
    async fn lightning_quote_send_carries_the_refund_address() {
        let http = FakeOnramp::new(vec![(200, base_usdc_onramp_order())]);
        let prepared = onramp_quoter(&http, None)
            .quote_send(
                "0xrecipient",
                &base_usdc_route(),
                12_320,
                DeliveryMethod::Lightning,
                None,
                100,
                CrossChainFeeMode::FeesIncluded,
                Some("alice@cash.app"),
            )
            .await
            .unwrap();

        let requests = http.orders.lock().unwrap().clone();
        let [request] = requests.as_slice() else {
            panic!("expected one quote, got {requests:?}");
        };
        assert_eq!(request["sourceChain"], "lightning");
        assert_eq!(request["refundAddress"], "alice@cash.app");
        assert_eq!(prepared.amount_in, 12_320);
    }

    #[async_test_all]
    async fn onramp_send_fails_when_the_refund_address_is_ignored() {
        let mut order = base_usdc_onramp_order();
        order["ignoredFields"] = serde_json::json!(["refundAddress"]);
        let http = FakeOnramp::new(vec![(200, order)]);
        let result = onramp_quoter(&http, None)
            .prepare_onramp_send(
                "0xrecipient",
                &base_usdc_route(),
                12_320,
                100,
                CrossChainFeeMode::FeesIncluded,
                Some("alice@cash.app"),
            )
            .await;
        assert!(
            matches!(&result, Err(SdkError::InvalidInput(m)) if m.contains("refund")),
            "{:?}",
            result.err()
        );
    }

    #[async_test_all]
    async fn onramp_send_retries_without_a_rejected_partner_affiliate() {
        let rejected = serde_json::json!({ "error": {
            "code": "invalid_request", "message": "Unknown affiliateId: breez_p1",
        }});
        let http = FakeOnramp::new(vec![(400, rejected), (200, base_usdc_onramp_order())]);
        let order = onramp_quoter(&http, Some("p1"))
            .prepare_onramp_send(
                "0xrecipient",
                &base_usdc_route(),
                12_320,
                100,
                CrossChainFeeMode::FeesIncluded,
                None,
            )
            .await
            .unwrap();

        assert_eq!(order.order_id, "ord_1");
        let affiliates: Vec<_> = http
            .orders
            .lock()
            .unwrap()
            .iter()
            .map(|order| order["affiliateIds"].clone())
            .collect();
        assert_eq!(
            affiliates,
            vec![
                serde_json::json!(["breez_sdk", "breez_p1"]),
                serde_json::json!(["breez_sdk"]),
            ]
        );
    }

    #[async_test_all]
    async fn onramp_send_with_fees_excluded_rejects_an_order_short_of_the_target() {
        let order_out = |estimated_out: &str| {
            let mut order = base_usdc_onramp_order();
            order["estimatedOut"] = estimated_out.into();
            order
        };
        let send = |http: Arc<FakeOnramp>| async move {
            // 12,000 sats at $75,000 is a 9 USDC target.
            onramp_quoter(&http, None)
                .prepare_onramp_send(
                    "0xrecipient",
                    &base_usdc_route(),
                    12_000,
                    100,
                    CrossChainFeeMode::FeesExcluded,
                    None,
                )
                .await
        };

        // The source is sized up to cover the estimated 1% fee.
        let http = FakeOnramp::new(vec![(200, order_out("8910000"))]);
        let order = send(Arc::clone(&http)).await.unwrap();
        let amount = http.orders.lock().unwrap()[0]["amount"].clone();
        assert_eq!(amount, "12121");
        assert_eq!(order.prepared.amount_in, 12_121);

        // 1% short of 9 USDC is the most 100 bps allows. The order is
        // replaced once, sized up by the shortfall.
        let http = FakeOnramp::new(vec![
            (200, order_out("8909999")),
            (200, order_out("8909999")),
        ]);
        let result = send(Arc::clone(&http)).await;
        assert!(
            matches!(&result, Err(SdkError::InvalidInput(msg)) if msg.contains("slippage")),
            "{:?}",
            result.err()
        );
        let amounts: Vec<_> = http
            .orders
            .lock()
            .unwrap()
            .iter()
            .map(|order| order["amount"].clone())
            .collect();
        assert_eq!(amounts, ["12121", "12243"]);
    }

    #[async_test_all]
    async fn onramp_send_with_fees_excluded_replaces_an_order_short_by_a_fixed_cost() {
        let order_out = |estimated_out: &str| {
            let mut order = base_usdc_onramp_order();
            order["estimatedOut"] = estimated_out.into();
            order
        };
        // The first order delivers 1 USDC less than the estimate.
        let http = FakeOnramp::new(vec![
            (200, order_out("7910000")),
            (200, order_out("9010000")),
        ]);
        let order = onramp_quoter(&http, None)
            .prepare_onramp_send(
                "0xrecipient",
                &base_usdc_route(),
                12_000,
                100,
                CrossChainFeeMode::FeesExcluded,
                None,
            )
            .await
            .unwrap();

        // The 1.09 USDC shortfall of 9 USDC is 1,469 sats at the estimate's rate.
        let amounts: Vec<_> = http
            .orders
            .lock()
            .unwrap()
            .iter()
            .map(|order| order["amount"].clone())
            .collect();
        assert_eq!(amounts, ["12121", "13590"]);
        assert_eq!(order.prepared.amount_in, 13_590);
        assert_eq!(order.prepared.estimated_out, 9_010_000);
    }

    #[async_test_all]
    async fn onramp_send_rejects_an_order_held_for_review() {
        let held = serde_json::json!({ "orderId": "ord_1", "status": "awaiting_approval" });
        let http = FakeOnramp::new(vec![(202, held)]);
        let result = onramp_quoter(&http, None)
            .prepare_onramp_send(
                "0xrecipient",
                &base_usdc_route(),
                12_320,
                100,
                CrossChainFeeMode::FeesIncluded,
                None,
            )
            .await;
        assert!(
            matches!(&result, Err(SdkError::Generic(msg)) if msg.contains("reviewing")),
            "{:?}",
            result.err()
        );
    }

    #[async_test_all]
    async fn quote_deposit_sizes_a_deposit_between_two_18_decimal_stablecoins() {
        // 100 USDT is 10^20 base units on both sides of BSC USDC to BSC USDT.
        let http = Arc::new(FakeQuoting {
            estimated_out: "99850000000000000000",
            quoted_out: "100000000000000000000",
            requests: std::sync::Mutex::new(Vec::new()),
        });
        let quoter = OrchestraQuoter::new(
            Arc::new(FixedOrchestraConfig),
            None,
            Arc::new(FailingFiat),
            Arc::clone(&http) as Arc<dyn platform_utils::HttpClient>,
        );
        let source = CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: "bsc".to_string(),
            chain_id: Some("56".to_string()),
            asset: "USDC".to_string(),
            contract_address: Some("0x8AC76a51cc950d9822D68b83fE1Ad97B32Cd580d".to_string()),
            decimals: 18,
            exact_out_eligible: false,
            accepted_assets: Vec::new(),
            delivery_methods: Vec::new(),
            requested_amount: None,
        };
        let destination = DepositDestination {
            chain: "bsc".to_string(),
            asset: "USDT".to_string(),
            decimals: 18,
            token_identifier: None,
        };

        let quote = quoter
            .quote_deposit(
                &source,
                &destination,
                None,
                "0x0000000000000000000000000000000000000001",
                100_000_000_000_000_000_000,
                100,
                CrossChainFeeMode::FeesExcluded,
                0,
                None,
            )
            .await
            .unwrap();

        let deposit = quote.prepared.info.deposit_amount;
        assert!(
            (100_150_000_000_000_000_000..100_160_000_000_000_000_000).contains(&deposit),
            "the deposit covers the 0.15% the estimate falls short: {deposit}"
        );
    }

    #[async_test_all]
    async fn quote_deposit_sizes_a_deposit_between_two_chains() {
        let http = Arc::new(FakeQuoting {
            estimated_out: "10000000",
            quoted_out: "10000000",
            requests: std::sync::Mutex::new(Vec::new()),
        });
        let quoter = OrchestraQuoter::new(
            Arc::new(FixedOrchestraConfig),
            None,
            Arc::new(FailingFiat),
            Arc::clone(&http) as Arc<dyn platform_utils::HttpClient>,
        );
        // USDT on BSC has 18 decimals, USDC on Base 6.
        let source = CrossChainRoutePair {
            provider: CrossChainProvider::Orchestra,
            chain: "bsc".to_string(),
            chain_id: Some("56".to_string()),
            asset: "USDT".to_string(),
            contract_address: Some("0x55d398326f99059fF775485246999027B3197955".to_string()),
            decimals: 18,
            exact_out_eligible: false,
            accepted_assets: Vec::new(),
            delivery_methods: Vec::new(),
            requested_amount: None,
        };
        let destination = DepositDestination {
            chain: "base".to_string(),
            asset: "USDC".to_string(),
            decimals: 6,
            token_identifier: None,
        };

        let quote = quoter
            .quote_deposit(
                &source,
                &destination,
                None,
                "0x0000000000000000000000000000000000000001",
                10_000_000,
                100,
                CrossChainFeeMode::FeesExcluded,
                0,
                Some("0x0000000000000000000000000000000000000002"),
            )
            .await
            .unwrap();

        let requests = http.requests.lock().unwrap().clone();
        let [estimate, quote_request] = requests.as_slice() else {
            panic!("expected an estimate and a quote, got {requests:?}");
        };
        assert!(estimate.contains("sourceChain=bsc"), "{estimate}");
        assert!(estimate.contains("destinationChain=base"), "{estimate}");
        assert!(
            estimate.contains("amount=10000000000000000000"),
            "the probe is 10 USDC rescaled to 18 decimals: {estimate}"
        );
        assert!(quote_request.contains("\"destinationAsset\":\"USDC\""));
        assert!(
            quote_request
                .contains("\"refundAddress\":\"0x0000000000000000000000000000000000000002\"")
        );

        let prepared = quote.prepared;
        assert_eq!(prepared.info.quote_id, "q_c2c");
        assert_eq!(prepared.quote_read_token.as_deref(), Some("rt_c2c"));
        assert!(prepared.info.deposit_amount >= 10_000_000_000_000_000_000);
        assert_eq!(prepared.info.expected_received_amount, 10_000_000);
        assert_eq!(prepared.info.destination_asset, "USDC");
        assert_eq!(prepared.info.token_identifier, None);
        // The deposit, in the payer's token's base units, on its contract and chain.
        assert_eq!(
            prepared.payment_request,
            format!(
                "ethereum:0x55d398326f99059fF775485246999027B3197955@56/transfer\
                 ?address=0x00000000000000000000000000000000000000d0&uint256={}",
                prepared.info.deposit_amount
            )
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn linking_a_payment_marks_a_lightning_row_paid() {
        let storage = sqlite_storage();
        let adapter = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let lightning = lightning_receive_row("6500");
        let other = OrchestraSwapData {
            quote_id: "q_other".to_string(),
            spark_invoice: Some("spark1other".to_string()),
            ..receive_swap_data()
        };
        adapter.upsert(&lightning).await.unwrap();
        adapter.upsert(&other).await.unwrap();

        for invoice in ["spark1inv", "spark1other"] {
            assert!(
                link_receive_for_invoice(&storage, invoice)
                    .await
                    .unwrap()
                    .is_some()
            );
        }

        let rows = adapter.list_active().await.unwrap();
        let paid = |quote_id: &str| {
            rows.iter()
                .find(|(_, data)| data.quote_id == quote_id)
                .map(|(_, data)| data.paid)
                .unwrap()
        };
        assert!(paid("q_ln"));
        // Only a Lightning-funded row records it.
        assert!(!paid("q_other"));
    }

    /// An onramp order Orchestra created for 6,500 sats.
    fn onramp_order(amount_in: &str) -> OnrampResponse {
        serde_json::from_value(serde_json::json!({
            "orderId": "ord_ln", "quoteId": "q_ln", "depositAddress": "lnbc65u1pinvoice",
            "amountIn": amount_in, "estimatedOut": "6450", "feeAmount": "50",
            "totalFeeAmount": "50", "feeAsset": "BTC", "feeBps": 30,
            "expiresAt": "2026-11-05T12:00:00Z", "readToken": "rt_order",
        }))
        .unwrap()
    }

    fn lightning_receive_row(amount_in: &str) -> OrchestraSwapData {
        lightning_receive_from_order(
            onramp_order(amount_in),
            6_500,
            "spark1wallet".to_string(),
            "spark1inv".to_string(),
        )
        .unwrap()
        .0
    }

    #[test_all]
    fn lightning_receive_request_has_no_fee_fields() {
        let request = lightning_receive_request(
            6_500,
            "spark1inv".to_string(),
            Some("alice@breez.tips"),
            Some("partner".to_string()),
        );
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "destinationChain": "spark", "destinationAsset": "BTC",
                "recipientAddress": "spark1inv", "amount": "6500", "amountMode": "exact_in",
                "refundAddress": "alice@breez.tips", "tag": "partner",
            })
        );
        // Without a refund address the field is left out.
        let request = lightning_receive_request(6_500, "spark1inv".to_string(), None, None);
        assert!(
            serde_json::to_value(&request)
                .unwrap()
                .get("refundAddress")
                .is_none()
        );
    }

    #[test_all]
    fn lightning_receive_order_is_tracked_by_its_order_id() {
        let (data, info) = lightning_receive_from_order(
            onramp_order("6500"),
            6_500,
            "spark1wallet".to_string(),
            "spark1inv".to_string(),
        )
        .unwrap();

        assert_eq!(info.quote_id, "q_ln");
        assert_eq!(info.deposit_address, "lnbc65u1pinvoice");
        assert_eq!(info.deposit_amount, 6_500);
        assert_eq!(info.expected_received_amount, 6_450);
        assert_eq!(info.destination_asset, "BTC");
        assert_eq!(info.token_identifier, None);
        assert_eq!(info.service_fee_amount, 50);
        assert_eq!(info.service_fee_asset, None);

        assert_eq!(data.quote_id, "q_ln");
        assert_eq!(data.order_id.as_deref(), Some("ord_ln"));
        assert_eq!(data.read_token.as_deref(), Some("rt_order"));
        assert_eq!(data.quote_read_token, None);
        assert_eq!(data.recipient_address, "spark1wallet");
        assert_eq!(data.spark_invoice.as_deref(), Some("spark1inv"));
        assert!(is_lightning_funded(&data));
        assert_eq!(
            (data.source_chain.as_str(), data.source_asset.as_str()),
            ("lightning", "BTC")
        );
        assert_eq!(
            (
                data.destination_chain.as_str(),
                data.destination_asset.as_str()
            ),
            ("spark", "BTC")
        );
        assert_eq!((data.source_decimals, data.destination_decimals), (8, 8));
        assert_eq!(data.amount_in, "6500");
        assert_eq!(data.expected_amount_out, "6450");
        assert_eq!(data.fee_amount.as_deref(), Some("50"));
        assert_eq!(data.expires_at, info.expires_at);
    }

    #[test_all]
    fn lightning_receive_order_for_another_amount_is_rejected() {
        let result = lightning_receive_from_order(
            onramp_order("7000"),
            6_500,
            "spark1wallet".to_string(),
            "spark1inv".to_string(),
        );
        assert!(matches!(result, Err(SdkError::Generic(_))));
    }

    #[async_test_all]
    async fn a_late_lightning_order_counts_as_paid_once_it_took_the_payment() {
        for (status, paid) in [
            ("processing", false),
            ("expired", false),
            ("unfulfilled", false),
            ("delivering", true),
            ("completed", true),
            ("refunded", true),
        ] {
            let http = FakeOrchestra::new(
                unused(),
                &[("q_1", (200, explorer_body(&[("ord_1", status, None)])))],
            );
            let order = quoter(Arc::clone(&http))
                .find_order("q_1", None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(took_lightning_payment(order.status), paid, "{status}");
            assert_eq!(http.requests(), vec![explorer_request("q_1")]);
        }
    }

    #[test_all]
    fn the_monitor_idles_only_with_nothing_in_flight() {
        assert_eq!(monitor_interval(Some(0), true), IDLE_MONITOR_INTERVAL);
        for (pending_sends, no_open_receives) in [(Some(1), true), (Some(0), false), (None, true)] {
            assert_eq!(
                monitor_interval(pending_sends, no_open_receives),
                super::super::MONITOR_INTERVAL
            );
        }
    }

    #[test_all]
    fn only_lightning_funded_rows_are_lightning_funded() {
        assert!(!is_lightning_funded(&receive_swap_data()));
        assert!(!is_lightning_funded(&bsc_receive_data()));
    }

    #[test_all]
    fn an_unpaid_lightning_order_awaits_its_payment_until_it_comes_in() {
        let data = lightning_receive_row("6500");
        assert!(is_awaiting_lightning_payment(&data, false));
        assert!(is_unfunded(&data));
        // Its payment just woke the monitor.
        assert!(!is_awaiting_lightning_payment(&data, true));
        // Its payment was linked to it.
        let paid = OrchestraSwapData { paid: true, ..data };
        assert!(!is_awaiting_lightning_payment(&paid, false));
        assert!(!is_unfunded(&paid));
        // Other receives poll their order as soon as they have one.
        let ordered = OrchestraSwapData {
            order_id: Some("ord".to_string()),
            ..receive_swap_data()
        };
        assert!(!is_awaiting_lightning_payment(&ordered, false));
        assert!(!is_unfunded(&ordered));
        assert!(is_unfunded(&receive_swap_data()));
    }

    #[test_all]
    fn an_unpaid_lightning_order_is_rechecked_once_a_late_payment_could_have_settled() {
        let lightning = lightning_receive_row("6500");
        let due = lightning.expires_at.saturating_add(LIGHTNING_RECHECK_SECS);
        assert!(!is_unfunded_recheck_due(&lightning, due.saturating_sub(1)));
        assert!(is_unfunded_recheck_due(&lightning, due));
        // A quote with no order waits the grace window for a late deposit.
        let quote = receive_swap_data();
        assert!(!is_unfunded_recheck_due(
            &quote,
            quote.expires_at.saturating_add(LIGHTNING_RECHECK_SECS)
        ));
        assert!(is_unfunded_recheck_due(
            &quote,
            quote.expires_at.saturating_add(RECEIVE_GRACE_SECS)
        ));
    }

    #[test_all]
    fn a_lightning_order_still_waiting_after_the_grace_window_is_abandoned() {
        let data = lightning_receive_row("6500");
        let closed_at = data.expires_at.saturating_add(RECEIVE_GRACE_SECS);
        for status in [
            OrderStatus::Processing,
            OrderStatus::Expired,
            OrderStatus::Unfulfilled,
        ] {
            assert!(!is_abandoned_lightning_order(
                &data,
                status,
                closed_at.saturating_sub(1)
            ));
            assert!(is_abandoned_lightning_order(&data, status, closed_at));
        }
        // An order that took the payment is not abandoned.
        for status in [OrderStatus::Delivering, OrderStatus::Completed] {
            assert!(!is_abandoned_lightning_order(&data, status, closed_at));
        }
        // Nor is a waiting order of another receive.
        let other = receive_swap_data();
        assert!(!is_abandoned_lightning_order(
            &other,
            OrderStatus::Processing,
            other.expires_at.saturating_add(RECEIVE_GRACE_SECS)
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_late_lightning_order_closed_unfulfilled_is_not_recorded_paid() {
        for (status, paid) in [("unfulfilled", false), ("delivering", true)] {
            let storage = sqlite_storage();
            let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
            // `explorer_body` lists its orders under quote `q_1`, and the
            // lookup drops orders of other quotes.
            let data = OrchestraSwapData {
                quote_id: "q_1".to_string(),
                ..lightning_receive_row("6500")
            };
            swap_storage.upsert(&data).await.unwrap();
            let http = FakeOrchestra::new(
                unused(),
                &[("q_1", (200, explorer_body(&[("ord_1", status, None)])))],
            );

            let cutoff = data.expires_at.saturating_add(LIGHTNING_RECHECK_SECS);

            let outcome =
                OrchestraService::recheck_unfunded_row(&quoter(http), &swap_storage, data, cutoff)
                    .await;

            if paid {
                assert!(matches!(outcome, UnfundedRow::Paid(_)), "{status}");
            } else {
                assert!(matches!(outcome, UnfundedRow::Close), "{status}");
            }
            let (_, stored) = swap_storage.list_active().await.unwrap().remove(0);
            assert_eq!(stored.paid, paid, "{status}");
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_unpaid_lightning_order_is_kept_open_until_a_late_payment_can_no_longer_settle() {
        let storage = sqlite_storage();
        let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let data = OrchestraSwapData {
            quote_id: "q_1".to_string(),
            ..lightning_receive_row("6500")
        };
        swap_storage.upsert(&data).await.unwrap();
        let cutoff = data.expires_at.saturating_add(LIGHTNING_RECHECK_SECS);
        let recheck = |status: &str, now: u64| {
            let http = FakeOrchestra::new(
                unused(),
                &[("q_1", (200, explorer_body(&[("ord_1", status, None)])))],
            );
            let (swap_storage, data) = (&swap_storage, data.clone());
            async move {
                OrchestraService::recheck_unfunded_row(&quoter(http), swap_storage, data, now).await
            }
        };

        // A payment made before expiry can still settle.
        for now in [data.expires_at, cutoff.saturating_sub(1)] {
            for status in ["processing", "unfulfilled", "expired"] {
                let outcome = recheck(status, now).await;
                assert!(matches!(outcome, UnfundedRow::Keep), "{status} at {now}");
            }
        }
        assert!(matches!(
            recheck("unfulfilled", cutoff).await,
            UnfundedRow::Close
        ));
        // A refund is seen before expiry, without waiting for the cutoff.
        let outcome = recheck("refunded", data.expires_at.saturating_sub(1)).await;
        assert!(matches!(outcome, UnfundedRow::Paid(_)));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn closing_an_abandoned_lightning_row_puts_it_back_to_unpaid() {
        let storage = sqlite_storage();
        let swap_storage = OrchestraStorageAdapter::new(Arc::clone(&storage));
        let data = OrchestraSwapData {
            paid: true,
            ..lightning_receive_row("6500")
        };
        swap_storage.upsert(&data).await.unwrap();
        let (row, data) = swap_storage.list_active().await.unwrap().remove(0);

        close_unpaid_lightning_row(&swap_storage, row, data.clone())
            .await
            .unwrap();

        assert!(swap_storage.list_active().await.unwrap().is_empty());
        let closed = storage
            .get_cross_chain_swap(
                super::storage_adapter::PROVIDER_TAG_ORCHESTRA.to_string(),
                data.quote_id,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(closed.is_terminal);
        let closed: OrchestraSwapData = serde_json::from_str(&closed.data).unwrap();
        assert!(!closed.paid);
    }

    #[async_test_all]
    async fn lightning_receive_conversion_info_reports_the_fee_in_sats() {
        let data = lightning_receive_row("6500");

        // Quote time: the fee is already in sats.
        let ConversionInfo::Orchestra { fee_amount, .. } =
            quote_time_receive_conversion_info(&data)
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!(fee_amount, Some(50));

        // Delivered: sats in minus sats out, with no fiat rate needed.
        let order: Order = serde_json::from_value(serde_json::json!({
            "id": "ord_ln", "status": "completed", "sparkTxHash": "spark-tx-hash",
            "amountIn": "6500", "amountOut": "6448", "createdAt": "now", "updatedAt": "now",
        }))
        .unwrap();
        let ConversionInfo::Orchestra {
            chain,
            asset,
            asset_amount_in,
            delivered_amount,
            fee_amount,
            service_fee_amount,
            service_fee_asset,
            ..
        } = build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!((chain.as_str(), asset.as_str()), ("lightning", "BTC"));
        assert_eq!(asset_amount_in, Some(6_500));
        assert_eq!(delivered_amount, Some(6_448));
        assert_eq!(fee_amount, Some(52));
        assert_eq!(service_fee_amount, Some(50));
        assert_eq!(service_fee_asset, None);
    }

    /// An onramp order for `amount_in` sats charging Orchestra's observed
    /// mainnet fee on this route: 30 bps with a 50 sat minimum.
    fn priced_lightning_order(amount_in: u64) -> LightningReceiveOrder {
        let fee = (amount_in.saturating_mul(30) / 10_000).max(50);
        let order: OnrampResponse = serde_json::from_value(serde_json::json!({
            "orderId": "ord_ln", "quoteId": "q_ln", "depositAddress": "lnbc1pinvoice",
            "amountIn": amount_in.to_string(),
            "estimatedOut": amount_in.saturating_sub(fee).to_string(),
            "feeAmount": fee.to_string(), "totalFeeAmount": fee.to_string(),
            "feeAsset": "BTC", "feeBps": 30,
            "expiresAt": "2026-11-05T12:00:00Z", "readToken": "rt_order",
        }))
        .unwrap();
        let (data, info) = lightning_receive_from_order(
            order,
            amount_in,
            "spark1wallet".to_string(),
            "spark1inv".to_string(),
        )
        .unwrap();
        LightningReceiveOrder {
            data,
            info,
            fee_bps: 30,
        }
    }

    /// Runs [`resize_lightning_receive`] against `price`, returning the
    /// amounts it ordered and its result.
    async fn resize_with(
        receive_sats: u64,
        price: impl Fn(u64) -> LightningReceiveOrder,
    ) -> (Vec<u64>, Result<LightningReceiveOrder, SdkError>) {
        let ordered = std::cell::RefCell::new(Vec::new());
        let result = resize_lightning_receive(receive_sats, |amount| {
            ordered.borrow_mut().push(amount);
            let order = price(amount);
            async move { Ok(order) }
        })
        .await;
        (ordered.into_inner(), result)
    }

    #[test_all]
    fn deposit_delivering_matches_mainnet_orders() {
        // Orders Orchestra created on mainnet, and the deposit each one's
        // rate gives for delivering its own amount in.
        assert_eq!(deposit_delivering(5_000, 5_000, 4_950).unwrap(), 5_051);
        assert_eq!(deposit_delivering(20_000, 20_000, 19_940).unwrap(), 20_061);
        assert_eq!(
            deposit_delivering(1_000_000, 1_000_000, 997_000).unwrap(),
            1_003_010
        );
        assert!(deposit_delivering(5_000, 5_000, 0).is_err());
    }

    #[test_all]
    fn deposit_covering_fee_adds_a_minimum_fee_and_grosses_up_a_proportional_one() {
        // Under the 50 sat minimum the fee is the probe's.
        assert_eq!(deposit_covering_fee(100, 100, 50, 30), 150);
        assert_eq!(deposit_covering_fee(5_000, 5_000, 4_950, 30), 5_050);
        // Above it the deposit is grossed up by the rate.
        assert_eq!(deposit_covering_fee(20_000, 20_000, 19_940, 30), 20_061);
        assert_eq!(
            deposit_covering_fee(1_000_000, 1_000_000, 997_000, 30),
            1_003_010
        );
        // A rate of 100% or more leaves only the flat fee.
        assert_eq!(deposit_covering_fee(100, 100, 50, 10_000), 150);
    }

    #[async_test_all]
    async fn lightning_receive_puts_the_fee_on_top() {
        for receive_sats in [100u64, 1_000, 5_000, 16_650, 16_700, 20_000, 1_000_000] {
            let (ordered, result) = resize_with(receive_sats, priced_lightning_order).await;
            let order = result.unwrap();
            assert_eq!(ordered.len(), 2, "{receive_sats}: {ordered:?}");
            // Delivers what was asked, overpaying by at most a sat of rounding.
            let over = order
                .info
                .expected_received_amount
                .checked_sub(u128::from(receive_sats))
                .unwrap();
            assert!(over <= 1, "{receive_sats}: delivers {over} sats more");
        }
    }

    #[async_test_all]
    async fn lightning_receive_without_a_fee_creates_one_order() {
        let (ordered, result) = resize_with(5_000, |amount| {
            let mut order = priced_lightning_order(amount);
            order.info.expected_received_amount = u128::from(amount);
            order
        })
        .await;
        assert_eq!(ordered, vec![5_000]);
        assert_eq!(result.unwrap().info.expected_received_amount, 5_000);
    }

    #[async_test_all]
    async fn lightning_receive_gives_up_on_a_provider_that_stays_short() {
        let (ordered, result) = resize_with(5_000, |amount| {
            let mut order = priced_lightning_order(amount);
            order.info.expected_received_amount = 4_999;
            order
        })
        .await;
        assert_eq!(
            u32::try_from(ordered.len()).unwrap(),
            MAX_LIGHTNING_RECEIVE_RESIZES.saturating_add(1)
        );
        assert!(matches!(result, Err(SdkError::Generic(_))));
    }

    #[async_test_all]
    async fn lightning_receive_payment_carries_the_quote_id_of_its_receive() {
        let (data, info) = lightning_receive_from_order(
            onramp_order("6500"),
            6_500,
            "spark1wallet".to_string(),
            "spark1inv".to_string(),
        )
        .unwrap();

        // On the payment's first event, and once the order completes.
        let ConversionInfo::Orchestra { quote_id, .. } = quote_time_receive_conversion_info(&data)
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!(quote_id, info.quote_id);
        let order: Order = serde_json::from_value(serde_json::json!({
            "id": "ord_ln", "status": "completed", "sparkTxHash": "spark-tx-hash",
            "amountIn": "6500", "amountOut": "6450", "createdAt": "now", "updatedAt": "now",
        }))
        .unwrap();
        let ConversionInfo::Orchestra { quote_id, .. } =
            build_orchestra_receive_conversion_info(&data, &order, &FailingFiat).await
        else {
            panic!("expected Orchestra variant");
        };
        assert_eq!(quote_id, info.quote_id);
    }
}
