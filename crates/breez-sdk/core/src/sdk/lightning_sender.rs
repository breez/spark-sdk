//! Lightning-send helper behind `BreezSdk::send_bolt11_invoice`.
//!
//! Encapsulates the "pay the invoice, build the Payment row, persist it,
//! and poll the SSP until the status settles" sequence so callers don't
//! have to duplicate it — and so every LN-send path consistently benefits
//! from SSP-side polling and event emission.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};

use platform_utils::time::Duration;
use platform_utils::tokio;
use spark_wallet::{
    IssuedQuote, LightningSendAmounts, LightningSendRoute, PayLightningInvoiceResult,
    QuotedLightningSend, SendQuoteAmount, SparkWallet, TransferId,
};
use tokio::select;
use tokio::sync::{oneshot, watch};
use tracing::{error, info, warn};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    LightningFeeQuote, Payment, PaymentDetails, PaymentStatus, Storage,
    error::SdkError,
    events::EventEmitter,
    persist::ObjectCacheRepository,
    utils::payments::{record_payment_update, store_sent_payment},
};

/// A Lightning send that has been recorded but not yet handed to the SSP.
///
/// After the operators commit the leaves under a preimage condition, neither
/// they nor the SSP can say what the send was supposed to pay, so an
/// interrupted send could not otherwise be finished.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PendingLightningSend {
    pub transfer_id: String,
    pub invoice: String,
    pub amount_sats: Option<u64>,
    pub displayed_amount: u128,
    /// The fee quote a quoted send committed its leaves under. The SSP must be
    /// asked to pay it under the same quote.
    #[serde(default)]
    pub fee_quote: Option<LightningFeeQuote>,
}

/// The validity a prepared send quote must have left to be committed as is:
/// selecting and swapping leaves takes time, and the quote is refused if it
/// lapses before the operators commit them.
const QUOTE_COMMIT_MARGIN_SECS: u64 = 60;

/// Whether a quote expiring at `expires_at` still has the margin to be
/// committed at `now`, both in seconds since the epoch.
fn commits_in_time(expires_at: u64, now: u64) -> bool {
    expires_at > now.saturating_add(QUOTE_COMMIT_MARGIN_SECS)
}

/// What a send quote spends, and how much of it reaches the payee.
#[derive(Clone, Copy)]
struct QuotedSats {
    amount: u64,
    total: u64,
}

impl QuotedSats {
    /// Whether this quote may stand in for the `prepared` one the user
    /// approved: it spends no more, and pays the payee no less.
    fn honors(self, prepared: Self) -> bool {
        self.total <= prepared.total && self.amount >= prepared.amount
    }
}

impl From<&QuotedLightningSend> for QuotedSats {
    fn from(quote: &QuotedLightningSend) -> Self {
        Self {
            amount: quote.amount_sats,
            total: quote.total_sats,
        }
    }
}

/// The wait after a failed resume, doubled on each further failure.
const RESUME_BACKOFF_SECS: u64 = 30;
const RESUME_BACKOFF_MAX_SECS: u64 = 15 * 60;

/// The wait before resuming a send that failed `failures` times in a row.
fn resume_backoff_secs(failures: u32) -> u64 {
    RESUME_BACKOFF_SECS
        .checked_shl(failures)
        .unwrap_or(RESUME_BACKOFF_MAX_SECS)
        .min(RESUME_BACKOFF_MAX_SECS)
}

fn now_secs() -> u64 {
    platform_utils::time::SystemTime::now()
        .duration_since(platform_utils::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Marks a send as running in this process for as long as it is held.
///
/// A guard rather than a paired call because the mark has to come off on every
/// exit: an early `?` between recording and sending, and a caller that drops the
/// send future part-way through. A mark left behind makes
/// [`LightningSender::resume_pending_sends`] skip the very send it exists to
/// finish, for the life of the process.
#[must_use = "dropping this immediately unmarks the send"]
pub(crate) struct InFlightSend {
    in_flight: InFlight,
    transfer_id: String,
}

/// How many guards hold each transfer id in flight: a send claims its id before
/// it records the send, which marks it again.
type InFlight = Arc<StdMutex<HashMap<String, usize>>>;

impl InFlightSend {
    /// Marking and unmarking both belong to the guard, so a send cannot be
    /// marked without something responsible for unmarking it.
    fn mark(in_flight: &InFlight, transfer_id: &str) -> Self {
        let mut marks = lock_in_flight(in_flight);
        let count = marks.entry(transfer_id.to_string()).or_default();
        *count = count.saturating_add(1);
        drop(marks);
        Self {
            in_flight: in_flight.clone(),
            transfer_id: transfer_id.to_string(),
        }
    }

    /// Marks `transfer_id` unless a send already holds it.
    fn claim(in_flight: &InFlight, transfer_id: &str) -> Option<Self> {
        let mut marks = lock_in_flight(in_flight);
        if marks.contains_key(transfer_id) {
            return None;
        }
        marks.insert(transfer_id.to_string(), 1);
        Some(Self {
            in_flight: in_flight.clone(),
            transfer_id: transfer_id.to_string(),
        })
    }
}

impl Drop for InFlightSend {
    fn drop(&mut self) {
        let mut marks = lock_in_flight(&self.in_flight);
        if let Some(count) = marks.get_mut(&self.transfer_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                marks.remove(&self.transfer_id);
            }
        }
    }
}

/// What a send retried under its idempotency key goes on with.
pub(crate) enum Resumption {
    /// The send pending under the key, now finished.
    Resumed(Box<Payment>),
    /// Nothing was pending: send anew while holding the key.
    Send(InFlightSend),
}

pub(crate) fn issued_quote(fee_quote: &LightningFeeQuote) -> Result<IssuedQuote, SdkError> {
    let decode = |field: &str, value: &str| {
        hex::decode(value)
            .map_err(|e| SdkError::InvalidInput(format!("Invalid fee quote {field}: {e}")))
    };
    Ok(IssuedQuote {
        serialized_manifest: decode("manifest", &fee_quote.serialized_manifest)?,
        issuer_signature: decode("signature", &fee_quote.issuer_signature)?,
    })
}

/// The set is only ever inserted into, removed from and queried, never held
/// across an await, so a poisoned lock carries no half-written state.
fn lock_in_flight(
    in_flight: &StdMutex<HashMap<String, usize>>,
) -> MutexGuard<'_, HashMap<String, usize>> {
    in_flight.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reusable helper that owns the dependencies needed to pay a BOLT11
/// invoice, persist the resulting [`Payment`] row, and reconcile its status
/// with the SSP via background polling.
pub(crate) struct LightningSender {
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn Storage>,
    event_emitter: Arc<EventEmitter>,
    shutdown_sender: watch::Sender<()>,
    /// Serializes the read-modify-write of the pending-send list, which is one
    /// cache entry shared by every concurrent send.
    pending_lock: Mutex<()>,
    /// Transfer ids this process is currently sending. A resume skips these: the
    /// send that recorded them is still running and will finish or fail on its
    /// own, and resuming underneath it would persist the payment and start a
    /// second completion poll for the same send. Empty after a restart, which is
    /// exactly when the recorded sends do need resuming.
    in_flight: InFlight,
    /// Per transfer id, how many resumes failed in a row and the time before
    /// which the next one waits.
    resume_backoff: StdMutex<HashMap<String, (u32, u64)>>,
}

impl LightningSender {
    pub(crate) fn new(
        spark_wallet: Arc<SparkWallet>,
        storage: Arc<dyn Storage>,
        event_emitter: Arc<EventEmitter>,
        shutdown_sender: watch::Sender<()>,
    ) -> Self {
        Self {
            spark_wallet,
            storage,
            event_emitter,
            shutdown_sender,
            pending_lock: Mutex::new(()),
            in_flight: InFlight::default(),
            resume_backoff: StdMutex::new(HashMap::new()),
        }
    }

    /// Pay a BOLT11 invoice, build the [`Payment`] row, persist it, and
    /// kick off SSP-side polling so the stored status is reconciled with
    /// the service provider's view as soon as the invoice settles.
    ///
    /// When `completion_timeout_secs` is non-zero, waits up to that long for
    /// the background poll to report a terminal status before returning; the
    /// poll keeps running (and still emits `PaymentSucceeded`) regardless, so
    /// a timeout simply returns the pre-confirmation payment. Pass `0` for
    /// fire-and-forget (return the pending payment immediately).
    ///
    /// Callers attach any provider-specific metadata via
    /// `insert_payment_metadata` afterwards.
    #[expect(clippy::too_many_arguments)]
    pub(crate) async fn pay_and_persist_lightning_invoice(
        &self,
        invoice: &str,
        amount_sats: Option<u64>,
        fee_sats: u64,
        prefer_spark: bool,
        displayed_amount: u128,
        transfer_id: Option<TransferId>,
        completion_timeout_secs: u64,
    ) -> Result<Payment, SdkError> {
        // Choose the transfer id here rather than letting the wallet generate one,
        // so the send can be recorded under the same id the operators will know it
        // by. Recorded before the call because the operator commit inside it is the
        // first step that moves funds.
        let transfer_id = transfer_id.unwrap_or_else(TransferId::generate);
        let _in_flight = self
            .record_pending_send(&PendingLightningSend {
                transfer_id: transfer_id.to_string(),
                invoice: invoice.to_string(),
                amount_sats,
                displayed_amount,
                fee_quote: None,
            })
            .await;

        let payment_response = Box::pin(self.spark_wallet.pay_lightning_invoice(
            invoice,
            LightningSendAmounts {
                amount_sat: amount_sats,
                max_fee_sat: Some(fee_sats),
            },
            prefer_spark,
            Some(transfer_id.clone()),
        ))
        .await?;
        self.payment_from_pay_result(
            payment_response,
            invoice,
            displayed_amount,
            completion_timeout_secs,
        )
        .await
    }

    /// The quote to commit a send under: the prepared `fee_quote` while it has
    /// the time left to be committed, otherwise a new one on the same terms.
    /// A `transfer_id` other than the prepared quote's, the caller's idempotency
    /// key, always takes a new one: the prepared quote commits a transfer id the
    /// SSP chose. Otherwise a new quote keeps the prepared transfer id, so a
    /// second send of the same prepare response still finds the first. A new
    /// quote may not spend more than the prepare response the user approved, nor
    /// pay the payee less.
    pub(crate) async fn committable_send_quote(
        &self,
        invoice: &str,
        fee_quote: &LightningFeeQuote,
        amount: SendQuoteAmount,
        transfer_id: Option<&TransferId>,
    ) -> Result<QuotedLightningSend, SdkError> {
        let prepared = self
            .spark_wallet
            .verify_lightning_send_quote(
                invoice,
                &issued_quote(fee_quote)?,
                fee_quote.payment_msats,
                amount,
            )
            .await?;
        let reusable = commits_in_time(prepared.expires_at, now_secs())
            && transfer_id.is_none_or(|id| *id == prepared.transfer_id);
        if reusable {
            return Ok(prepared);
        }
        let quote = self
            .spark_wallet
            .fetch_lightning_send_quote(
                invoice,
                amount,
                Some(transfer_id.unwrap_or(&prepared.transfer_id)),
            )
            .await?;
        if !QuotedSats::from(&quote).honors(QuotedSats::from(&prepared)) {
            return Err(SdkError::fees_changed());
        }
        Ok(quote)
    }

    /// [`pay_and_persist_lightning_invoice`](Self::pay_and_persist_lightning_invoice)
    /// under a committable fee quote, which also fixes the send's transfer id.
    /// The payment shows what the quote pays the invoice, which is what reaches
    /// the receiver.
    pub(crate) async fn pay_and_persist_quoted_lightning_invoice(
        &self,
        invoice: &str,
        quote: QuotedLightningSend,
        completion_timeout_secs: u64,
    ) -> Result<Payment, SdkError> {
        let displayed_amount = u128::from(quote.amount_sats);
        let _in_flight = self
            .record_pending_send(&PendingLightningSend {
                transfer_id: quote.transfer_id.to_string(),
                invoice: invoice.to_string(),
                amount_sats: quote.amount_to_send,
                displayed_amount,
                fee_quote: Some(LightningFeeQuote::from(&quote)),
            })
            .await;

        let payment_response = Box::pin(
            self.spark_wallet
                .pay_quoted_lightning_invoice(invoice, &quote),
        )
        .await?;
        self.payment_from_pay_result(
            payment_response,
            invoice,
            displayed_amount,
            completion_timeout_secs,
        )
        .await
    }

    /// Finishes any send that committed leaves with the operators while the SSP
    /// has no request to pay it: the send was interrupted first, or the request
    /// failed.
    ///
    /// Each attempt is idempotent: the SSP keys the send request on the transfer
    /// id, so a resume that raced a successful send returns the same request
    /// rather than opening a second one.
    pub(crate) async fn resume_pending_sends(&self) {
        let pending = self.pending_sends().await;
        if !pending.is_empty() {
            info!(
                "Found {} pending lightning send(s) to resume",
                pending.len()
            );
        }
        for entry in pending {
            let backing_off = self
                .resume_backoff
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&entry.transfer_id)
                .is_some_and(|(_, retry_at)| now_secs() < *retry_at);
            if backing_off {
                continue;
            }
            self.resume_pending_send(&entry).await;
        }
    }

    /// The stored payment of a send repeated under its id, if there is one. One
    /// still pending whose record shows the SSP has no request for it is resumed
    /// first: with background tasks off, no sync would ask the SSP again.
    pub(crate) async fn replayed_payment(&self, payment_id: &str) -> Option<Payment> {
        let stored = self.storage.get_payment_by_id(payment_id.to_string());
        let payment = stored.await.ok()?;
        if payment.status != PaymentStatus::Pending {
            return Some(payment);
        }
        let pending = self.pending_sends().await;
        let Some(entry) = pending.iter().find(|p| p.transfer_id == payment_id) else {
            return Some(payment);
        };
        self.resume_pending_send(entry).await;
        let resumed = self.storage.get_payment_by_id(payment_id.to_string());
        Some(resumed.await.unwrap_or(payment))
    }

    async fn pending_sends(&self) -> Vec<PendingLightningSend> {
        let cache = ObjectCacheRepository::new(self.storage.clone());
        match cache.fetch_pending_lightning_sends().await {
            Ok(pending) => pending,
            Err(e) => {
                warn!("Failed to load pending lightning sends: {e:?}");
                Vec::new()
            }
        }
    }

    async fn resume_pending_send(&self, entry: &PendingLightningSend) {
        // A send still running under this id, or a retry resuming it, finishes it.
        let Some(_claim) = InFlightSend::claim(&self.in_flight, &entry.transfer_id) else {
            return;
        };
        let Ok(transfer_id) = TransferId::from_str(&entry.transfer_id) else {
            error!("Discarding pending lightning send with unparsable transfer id");
            self.forget_pending_send(&entry.transfer_id).await;
            return;
        };
        let quote = match entry.fee_quote.as_ref().map(issued_quote).transpose() {
            Ok(quote) => quote,
            Err(e) => {
                error!("Discarding pending lightning send with an unreadable quote: {e:?}");
                self.forget_pending_send(&entry.transfer_id).await;
                return;
            }
        };
        match self
            .spark_wallet
            .resume_lightning_send(
                &transfer_id,
                &entry.invoice,
                entry.amount_sats,
                quote.as_ref(),
            )
            .await
        {
            Ok(Some(payment_response)) => {
                info!("Resumed lightning send {}", entry.transfer_id);
                self.forget_resume_backoff(&entry.transfer_id);
                if let Err(e) = self
                    .payment_from_pay_result(
                        payment_response,
                        &entry.invoice,
                        entry.displayed_amount,
                        0,
                    )
                    .await
                {
                    error!("Failed to persist resumed lightning send: {e:?}");
                }
            }
            // Nothing left to pay: the transfer settled, was released, or was
            // never a Lightning send in the first place.
            Ok(None) => {
                info!(
                    "Dropping pending lightning send {}: nothing left to pay",
                    entry.transfer_id
                );
                self.forget_resume_backoff(&entry.transfer_id);
                self.forget_pending_send(&entry.transfer_id).await;
            }
            // Keep the entry so a later sync tries again, once its backoff has
            // passed.
            Err(e) => {
                let wait = self.back_off_resume(&entry.transfer_id);
                warn!(
                    "Failed to resume lightning send {}, retrying in {wait}s: {e:?}",
                    entry.transfer_id
                );
            }
        }
    }

    /// Whether a send under `transfer_id` is pending, for a retry to resume.
    pub(crate) async fn is_pending(&self, transfer_id: &TransferId) -> Result<bool, SdkError> {
        let id = transfer_id.to_string();
        let _lock = self.pending_lock.lock().await;
        Ok(ObjectCacheRepository::new(self.storage.clone())
            .fetch_pending_lightning_sends()
            .await?
            .iter()
            .any(|p| p.transfer_id == id))
    }

    /// Finishes the send recorded under `transfer_id` when one is pending, as a
    /// retry of a send whose leaves may already be committed must. Otherwise
    /// claims `transfer_id` for the caller to send anew under, until the
    /// returned guard is dropped. Fails while another send holds it.
    pub(crate) async fn resume_if_pending(
        &self,
        transfer_id: &TransferId,
        completion_timeout_secs: u64,
    ) -> Result<Resumption, SdkError> {
        let id = transfer_id.to_string();
        let claim = InFlightSend::claim(&self.in_flight, &id).ok_or_else(|| {
            SdkError::InvalidInput("This payment is already being sent".to_string())
        })?;
        let entry = {
            let _lock = self.pending_lock.lock().await;
            ObjectCacheRepository::new(self.storage.clone())
                .fetch_pending_lightning_sends()
                .await?
                .into_iter()
                .find(|p| p.transfer_id == id)
        };
        let Some(entry) = entry else {
            return Ok(Resumption::Send(claim));
        };
        let quote = entry.fee_quote.as_ref().map(issued_quote).transpose()?;
        let resumed = self
            .spark_wallet
            .resume_lightning_send(
                transfer_id,
                &entry.invoice,
                entry.amount_sats,
                quote.as_ref(),
            )
            .await;
        let resumed = match resumed {
            Ok(resumed) => resumed,
            // A stored payment means the leaves are committed: an error would say
            // that nothing was sent.
            Err(e) => {
                return match self.storage.get_payment_by_id(id).await {
                    Ok(payment) => Ok(Resumption::Resumed(Box::new(payment))),
                    Err(_) => Err(e.into()),
                };
            }
        };
        self.forget_resume_backoff(&id);
        let Some(payment_response) = resumed else {
            self.forget_pending_send(&id).await;
            return Ok(Resumption::Send(claim));
        };
        info!("Resumed lightning send {id} on retry");
        self.payment_from_pay_result(
            payment_response,
            &entry.invoice,
            entry.displayed_amount,
            completion_timeout_secs,
        )
        .await
        .map(|payment| Resumption::Resumed(Box::new(payment)))
    }

    /// Delays the next resume of `transfer_id`, doubling the wait on each
    /// failure in a row. Returns the wait in seconds.
    fn back_off_resume(&self, transfer_id: &str) -> u64 {
        let mut backoff = self
            .resume_backoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (failures, retry_at) = backoff.entry(transfer_id.to_string()).or_insert((0, 0));
        let wait = resume_backoff_secs(*failures);
        *failures = failures.saturating_add(1);
        *retry_at = now_secs().saturating_add(wait);
        wait
    }

    fn forget_resume_backoff(&self, transfer_id: &str) {
        self.resume_backoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(transfer_id);
    }

    /// Records the send durably and marks it in flight until the returned guard
    /// is dropped. The record outlives the guard: that is what lets a send that
    /// failed before reaching the SSP be resumed later.
    pub(crate) async fn record_pending_send(&self, entry: &PendingLightningSend) -> InFlightSend {
        let guard = InFlightSend::mark(&self.in_flight, &entry.transfer_id);
        let _lock = self.pending_lock.lock().await;
        record_pending(&ObjectCacheRepository::new(self.storage.clone()), entry).await;
        guard
    }

    pub(crate) async fn forget_pending_send(&self, transfer_id: &str) {
        let _guard = self.pending_lock.lock().await;
        forget_pending(
            &ObjectCacheRepository::new(self.storage.clone()),
            transfer_id,
        )
        .await;
    }

    /// Builds and stores the payment of a send, and forgets the send's record
    /// unless the request for the SSP to pay failed: that record is what makes
    /// the next sync ask again.
    pub(crate) async fn payment_from_pay_result(
        &self,
        payment_response: PayLightningInvoiceResult,
        invoice: &str,
        displayed_amount: u128,
        completion_timeout_secs: u64,
    ) -> Result<Payment, SdkError> {
        if !matches!(payment_response.route, LightningSendRoute::SspRequestFailed) {
            self.forget_pending_send(&payment_response.transfer.id.to_string())
                .await;
        }
        let payment = match payment_response.route {
            LightningSendRoute::Ssp(lightning_payment) => {
                let ssp_id = lightning_payment.id.clone();
                let htlc_details = payment_response
                    .transfer
                    .htlc_preimage_request
                    .ok_or_else(|| {
                        SdkError::Generic(
                            "Missing HTLC details for Lightning send payment".to_string(),
                        )
                    })?
                    .try_into()?;
                let payment = Payment::from_lightning(
                    lightning_payment,
                    displayed_amount,
                    payment_response.transfer.total_value_sat.into(),
                    payment_response.transfer.id.to_string(),
                    htlc_details,
                )?;
                let completion_rx = self.spawn_poll(&payment, ssp_id);
                // Save the send before waiting, so that get_payment and
                // list_payments return it while it is in flight.
                store_sent_payment(&self.storage, &payment).await;
                if completion_timeout_secs == 0 {
                    payment
                } else {
                    // Wait up to the caller's timeout for the background
                    // poll to signal completion. The poll keeps running in
                    // either branch — it still emits `PaymentSucceeded`
                    // when terminal — so dropping the receiver on timeout
                    // is harmless. We fall back to the pre-confirmation
                    // payment if the wait times out or the channel closes
                    // (e.g. missing HTLC details).
                    tokio::time::timeout(
                        Duration::from_secs(completion_timeout_secs),
                        completion_rx,
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(payment)
                }
            }
            // Nothing to poll until the SSP has the request, so
            // `completion_timeout_secs` is ignored and the send is returned
            // in flight.
            LightningSendRoute::SspRequestFailed => Payment::from_committed_lightning_send(
                payment_response.transfer,
                invoice,
                displayed_amount,
            )?,
            // Spark-routed Lightning sends complete synchronously inside
            // `pay_lightning_invoice` — there is no SSP-side state to poll,
            // so `completion_timeout_secs` is ignored for this branch and
            // the payment is returned with whatever status the transfer
            // already has.
            LightningSendRoute::Spark => payment_response.transfer.try_into()?,
        };
        store_sent_payment(&self.storage, &payment).await;
        Ok(payment)
    }

    /// Spawns the background poll that watches an outgoing Lightning send to
    /// completion. Returns a receiver that resolves to the terminal `Payment`
    /// when the SSP reports a non-`Pending` status, so callers can `await`
    /// completion synchronously with their own timeout.
    fn spawn_poll(&self, payment: &Payment, ssp_id: String) -> oneshot::Receiver<Payment> {
        const MAX_POLL_ATTEMPTS: u32 = 20;
        let payment_id = payment.id.clone();
        let (tx, rx) = oneshot::channel();
        info!("Polling lightning send payment {}", payment_id);

        let Some(htlc_details) = payment.details.as_ref().and_then(|d| match d {
            PaymentDetails::Lightning { htlc_details, .. } => Some(htlc_details.clone()),
            _ => None,
        }) else {
            error!(
                "Missing HTLC details for lightning send payment {payment_id}, skipping polling"
            );
            return rx;
        };
        let spark_wallet = self.spark_wallet.clone();
        let storage = self.storage.clone();
        let event_emitter = self.event_emitter.clone();
        let payment = payment.clone();
        let payment_id = payment_id.clone();
        let mut shutdown = self.shutdown_sender.subscribe();

        platform_utils::spawn(async move {
            // Drive the poll loop until we either reach a terminal status,
            // hit the attempt cap, or get a shutdown signal.
            let terminal_payment: Option<Payment> = 'poll: {
                for i in 0..MAX_POLL_ATTEMPTS {
                    info!(
                        "Polling lightning send payment {} attempt {}",
                        payment_id, i
                    );
                    select! {
                        _ = shutdown.changed() => {
                            info!("Shutdown signal received");
                            break 'poll None;
                        },
                        p = spark_wallet.fetch_lightning_send_payment(&ssp_id) => {
                            if let Ok(Some(p)) = p && let Ok(payment) = Payment::from_lightning(p.clone(), payment.amount, payment.amount.saturating_add(payment.fees), payment.id.clone(), htlc_details.clone()) {
                                info!("Polling payment status = {} {:?}", payment.status, p.status);
                                if payment.status != PaymentStatus::Pending {
                                    info!("Polling payment completed status = {}", payment.status);
                                    break 'poll Some(payment);
                                }
                            }

                            let sleep_time = if i < 5 {
                                Duration::from_secs(1)
                            } else {
                                Duration::from_secs(i.into())
                            };
                            tokio::time::sleep(sleep_time).await;
                        }
                    }
                }
                None
            };

            let Some(payment) = terminal_payment else {
                return;
            };

            let _ = tx.send(payment.clone());
            record_payment_update(&storage, &event_emitter, payment, true).await;
        });

        rx
    }
}

/// Callers hold `LightningSender::pending_lock` across this: the pending list is
/// one cache entry shared by every concurrent send.
async fn record_pending(cache: &ObjectCacheRepository, entry: &PendingLightningSend) {
    let mut pending = cache
        .fetch_pending_lightning_sends()
        .await
        .unwrap_or_default();
    // A retry reusing the caller's idempotency key sends under the same transfer
    // id, so replace rather than append.
    pending.retain(|p| p.transfer_id != entry.transfer_id);
    pending.push(entry.clone());
    if let Err(e) = cache.save_pending_lightning_sends(&pending).await {
        // The send still goes ahead: losing the record costs recoverability for
        // this one send, while refusing to send would be worse.
        warn!("Failed to record pending lightning send: {e:?}");
    }
}

async fn forget_pending(cache: &ObjectCacheRepository, transfer_id: &str) {
    let Ok(mut pending) = cache.fetch_pending_lightning_sends().await else {
        return;
    };
    pending.retain(|p| p.transfer_id != transfer_id);
    if let Err(e) = cache.save_pending_lightning_sends(&pending).await {
        warn!("Failed to clear pending lightning send {transfer_id}: {e:?}");
    }
}

#[cfg(test)]
mod tests;

/// Replays on an SDK whose operators and SSP are unreachable. The one resume
/// outcome that shows offline is the drop of a record whose transfer id cannot
/// be parsed, so that stands in for the SSP being asked.
#[cfg(test)]
#[cfg(all(feature = "sqlite", not(target_family = "wasm")))]
mod replay_tests;

/// The cache-backed half needs a real `Storage`, and the only one compiled into
/// this crate is behind `sqlite`, which is off for wasm.
#[cfg(test)]
#[cfg(feature = "sqlite")]
mod storage_tests;
