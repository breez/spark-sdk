//! Spark BTC to token conversion through Flashnet Orchestra.
//!
//! Orchestra brokers the same Flashnet AMM swaps as a Spark-to-Spark route, so
//! the legs are recorded as [`ConversionInfo::Amm`] with a pool id of
//! `orchestra:<quote id>`. Each conversion deposits to the quote's address and
//! receives the output on a Spark invoice of our own, which tags the delivery
//! as a conversion leg the moment sync sees it.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use std::sync::{Arc, LazyLock, PoisonError, Weak};
use std::time::Duration;

use platform_utils::time::Instant;
use serde::{Deserialize, Serialize};

use flashnet::orchestra::{
    AmountMode, EstimateRequest, Order, OrderStatus, QuoteRequest, QuoteResponse, RouteLimits,
};
use flashnet::{AssetTransfer, FlashnetError};
use spark_wallet::{PublicKey, SparkAddress, SparkWallet, TransferId, bech32m_decode_token_id};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::{
    AmountAdjustmentReason, EventEmitter, Network, Payment, PaymentDetails, PaymentMetadata,
    PaymentType, RefundPendingConversionsResponse, SdkError, Storage,
    cross_chain::{AffiliatePlan, OrchestraQuoter},
    persist::{
        ConversionFilter, ObjectCacheRepository, StorageListPaymentsRequest,
        StoragePaymentDetailsFilter,
    },
    utils::{
        payments::{
            insert_payment_with_metadata, resolve_and_insert_payment_metadata, resolve_payment_id,
        },
        polling::{PollSchedule, poll_until},
        time::now_secs,
        token::get_tokens_metadata_cached_or_query,
    },
};

use super::legs::{
    adjust_to_min_limit, fetch_received_conversion_payment, link_legs, link_self_transfer,
    process_conversion_payments, resolve_max_slippage_bps, stamp_inbound_leg,
    stamp_resolved_inbound_leg,
};
use super::{
    ConversionAmount, ConversionError, ConversionEstimate, ConversionInfo, ConversionOptions,
    ConversionPurpose, ConversionStatus, ConversionType, DEFAULT_CONVERSION_TIMEOUT_SECS,
    FetchConversionLimitsRequest, FetchConversionLimitsResponse, RefundRequest,
    TokenConversionResponse, TokenConverter,
};

/// Prefix of the `pool_id` recorded on the legs of a conversion placed
/// through Orchestra. The rest is the quote id.
pub(crate) const ORCHESTRA_POOL_PREFIX: &str = "orchestra:";

const SPARK_CHAIN: &str = "spark";
const BTC_ASSET: &str = "BTC";
const SUBMIT_IDEMPOTENCY_SCOPE: &str = "conversion-submit";

/// Headroom on a USD-denominated minimum, so a price move between reading the
/// limit and converting does not take the amount below Orchestra's floor.
const LIMIT_MARGIN_BPS: u128 = 200;
/// Re-estimates an exact-out conversion may take to cover its target.
const MAX_SIZING_STEPS: usize = 4;
/// The tightest slippage Orchestra accepts: the pool cannot fill less.
pub(crate) const MIN_SLIPPAGE_BPS: u32 = 10;
const BTC_PROBE_SATS: u128 = 100_000;
const TOKEN_PROBE_USD: u128 = 50;

/// How long a route's rate probe stays fresh.
const PROBE_TTL: Duration = Duration::from_secs(30);

const ORDER_POLL_INITIAL_DELAY_MS: u64 = 1_000;
const ORDER_POLL_MAX_DELAY_MS: u64 = 2_000;

/// Serialises writes of a delivery's conversion record between the converter
/// and sync, so the pending record cached under the recipient invoice cannot
/// land on a delivery after the converter has completed it. One lock per
/// invoice, so no other delivery, of this wallet or another, waits on it.
static DELIVERY_WRITES: LazyLock<std::sync::Mutex<DeliveryLocks>> = LazyLock::new(Default::default);

type DeliveryLocks = HashMap<String, Weak<tokio::sync::Mutex<()>>>;

async fn lock_delivery(invoice: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut locks = DELIVERY_WRITES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(invoice).and_then(Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(invoice.to_string(), Arc::downgrade(&lock));
            lock
        }
    };
    lock.lock_owned().await
}

/// Serialises read-modify-writes of the in-flight conversion list.
static IN_FLIGHT_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long a conversion stays tracked. A quote still without an order counts
/// as never funded, and an order that failed or never settled is given up.
const IN_FLIGHT_ABANDONED_SECS: u64 = 24 * 60 * 60;

/// How long a stored conversion leg is left to the device that placed it,
/// whose call may still be waiting on its order.
const STORED_LEG_GRACE_SECS: u64 = 10 * 60;

/// A Spark-to-Spark Orchestra route between BTC and one token.
#[derive(Debug)]
struct SparkRoute {
    from_bitcoin: bool,
    token_identifier: String,
    source_asset: String,
    destination_asset: String,
    token_decimals: u32,
    limits: RouteLimits,
}

impl SparkRoute {
    fn token_units_per_cent(&self) -> u128 {
        10u128.pow(self.token_decimals.saturating_sub(2))
    }

    /// The step Orchestra rounds the output down to: a cent of the token, or
    /// one sat.
    fn output_quantum(&self) -> u128 {
        if self.from_bitcoin {
            self.token_units_per_cent()
        } else {
            1
        }
    }

    /// An input to read the route's rate with: large enough to clear every
    /// minimum, small enough to stay clear of price impact.
    fn probe_amount(&self) -> u128 {
        if self.from_bitcoin {
            BTC_PROBE_SATS
        } else {
            TOKEN_PROBE_USD
                .saturating_mul(100)
                .saturating_mul(self.token_units_per_cent())
        }
    }
}

/// An exact-input estimate.
#[derive(Clone)]
struct Estimated {
    /// The output, net of fees and before slippage.
    estimated_out: u128,
    /// The output before Orchestra rounds it down to its quantum, which moves
    /// with the price where `estimated_out` moves in steps.
    unrounded_out: u128,
    /// The output before fees, which prices the route.
    gross_out: u128,
    /// The total fee, in the input asset's units.
    fee_in_input_units: u128,
}

/// A conversion sized against an Orchestra estimate.
struct Priced {
    amount_in: u128,
    /// The estimated output, net of fees and before slippage.
    estimated_out: u128,
    /// The estimate's total fee, in the input asset's units.
    fee_in_input_units: u128,
    amount_adjustment: Option<AmountAdjustmentReason>,
}

/// How a settled order left a conversion.
enum Settlement {
    Delivered {
        received_payment_id: String,
        /// Whether `received_payment_id` names a stored payment, rather than
        /// the bare delivery identifier.
        resolved: bool,
    },
    Refunded,
    /// The order failed and Orchestra returned nothing.
    Failed,
    /// The order has not ended.
    Unsettled,
}

/// A conversion whose deposit was made, with its order if it has settled.
struct PendingConversion {
    quote_id: String,
    sent_payment_id: String,
    sent_info: ConversionInfo,
    /// The deposit transfer id, or the token transaction hash.
    deposit_id: String,
    from_bitcoin: bool,
    order: Option<Order>,
}

pub(crate) struct OrchestraTokenConverter {
    quoter: Arc<OrchestraQuoter>,
    storage: Arc<dyn Storage>,
    spark_wallet: Arc<SparkWallet>,
    network: Network,
    refund_trigger: broadcast::Sender<RefundRequest>,
    /// Each route's latest rate probe, keyed by direction and token.
    probes: std::sync::Mutex<HashMap<(bool, String), (Instant, Estimated)>>,
    /// Quotes a live `convert` call is still finishing. The refunder leaves
    /// them to it, so the two never record the same order.
    held: std::sync::Mutex<HashSet<String>>,
}

/// Holds a quote for a live `convert` call until dropped.
struct HeldQuote<'a> {
    held: &'a std::sync::Mutex<HashSet<String>>,
    quote_id: String,
}

impl Drop for HeldQuote<'_> {
    fn drop(&mut self) {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.quote_id);
    }
}

impl OrchestraTokenConverter {
    pub(crate) fn new(
        quoter: Arc<OrchestraQuoter>,
        storage: Arc<dyn Storage>,
        spark_wallet: Arc<SparkWallet>,
        network: Network,
    ) -> Self {
        let (refund_trigger, _) = broadcast::channel(10);
        Self {
            quoter,
            storage,
            spark_wallet,
            network,
            refund_trigger,
            probes: std::sync::Mutex::new(HashMap::new()),
            held: std::sync::Mutex::new(HashSet::new()),
        }
    }

    fn hold(&self, quote_id: &str) -> HeldQuote<'_> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(quote_id.to_string());
        HeldQuote {
            held: &self.held,
            quote_id: quote_id.to_string(),
        }
    }

    fn is_held(&self, quote_id: &str) -> bool {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(quote_id)
    }

    /// An estimate of the route's probe amount, which prices sizing and
    /// limits. Reused for [`PROBE_TTL`], so one conversion reads it once.
    async fn probe(&self, route: &SparkRoute) -> Result<(u128, Estimated), ConversionError> {
        let probe_in = route.probe_amount();
        let key = (route.from_bitcoin, route.token_identifier.clone());
        let cached = self
            .probes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .filter(|(at, _)| at.elapsed() < PROBE_TTL)
            .map(|(_, estimated)| estimated.clone());
        if let Some(estimated) = cached {
            return Ok((probe_in, estimated));
        }
        let estimated = self
            .estimate_exact_in(route, probe_in, AffiliatePlan::Sdk)
            .await?;
        self.probes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, (Instant::now(), estimated.clone()));
        Ok((probe_in, estimated))
    }

    fn decode_token_identifier(&self, token_identifier: &str) -> Result<Vec<u8>, ConversionError> {
        bech32m_decode_token_id(token_identifier, Some(self.network.into())).map_err(|e| {
            ConversionError::Sdk(SdkError::InvalidInput(format!(
                "Invalid token identifier {token_identifier}: {e}"
            )))
        })
    }

    /// The route converting between BTC and the token. The token is matched by
    /// its decoded identifier against the route's contract address, never by
    /// a symbol or label.
    async fn resolve_route(
        &self,
        conversion_type: &ConversionType,
        token_identifier: Option<&String>,
    ) -> Result<SparkRoute, ConversionError> {
        let (from_bitcoin, token_identifier) = match conversion_type {
            ConversionType::FromBitcoin => (
                true,
                token_identifier.ok_or_else(|| {
                    ConversionError::Sdk(SdkError::InvalidInput(
                        "Token identifier is required for from Bitcoin conversion".to_string(),
                    ))
                })?,
            ),
            ConversionType::ToBitcoin {
                from_token_identifier,
            } => (false, from_token_identifier),
        };
        let wanted = self.decode_token_identifier(token_identifier)?;

        let routes = self
            .quoter
            .route_listing(SPARK_CHAIN, true)
            .await
            .map_err(|e| {
                ConversionError::Sdk(SdkError::NetworkError(format!(
                    "Could not list conversion routes: {e}"
                )))
            })?;
        let mut convertible = Vec::new();
        let mut found = None;
        for entry in &routes {
            let route = &entry.route;
            if !route.source_chain.eq_ignore_ascii_case(SPARK_CHAIN)
                || !route.destination_chain.eq_ignore_ascii_case(SPARK_CHAIN)
            {
                continue;
            }
            let (btc_side, token_side) = if from_bitcoin {
                (&route.source, &route.destination)
            } else {
                (&route.destination, &route.source)
            };
            if !btc_side.asset.eq_ignore_ascii_case(BTC_ASSET) {
                continue;
            }
            let Some(contract) = token_side.contract_address.as_deref() else {
                continue;
            };
            convertible.push(token_side.asset.clone());
            if bech32m_decode_token_id(contract, Some(self.network.into())).ok()
                == Some(wanted.clone())
            {
                found = Some((entry, token_side));
            }
        }
        let Some((entry, token_side)) = found else {
            convertible.sort();
            convertible.dedup();
            return Err(ConversionError::Sdk(SdkError::InvalidInput(format!(
                "No conversion route for token {token_identifier}. Convertible tokens: {}",
                if convertible.is_empty() {
                    "none".to_string()
                } else {
                    convertible.join(", ")
                }
            ))));
        };

        let metadata = get_tokens_metadata_cached_or_query(
            &self.spark_wallet,
            &ObjectCacheRepository::new(Arc::clone(&self.storage)),
            &[token_identifier.as_str()],
        )
        .await
        .map_err(ConversionError::Sdk)?;
        let decimals = metadata.first().map(|m| m.decimals).ok_or_else(|| {
            ConversionError::ConversionFailed(format!("No metadata for token {token_identifier}"))
        })?;
        if decimals != u32::from(token_side.decimals) {
            return Err(ConversionError::Sdk(SdkError::InvalidInput(format!(
                "No conversion route for token {token_identifier}: Orchestra lists it with {} decimals, the token has {decimals}",
                token_side.decimals
            ))));
        }

        let route = &entry.route;
        Ok(SparkRoute {
            from_bitcoin,
            token_identifier: token_identifier.clone(),
            source_asset: route.source_asset.clone(),
            destination_asset: route.destination_asset.clone(),
            token_decimals: decimals,
            limits: entry.limits.clone(),
        })
    }

    async fn estimate_exact_in(
        &self,
        route: &SparkRoute,
        amount_in: u128,
        plan: AffiliatePlan,
    ) -> Result<Estimated, ConversionError> {
        let request = EstimateRequest {
            source_chain: SPARK_CHAIN.to_string(),
            source_asset: route.source_asset.clone(),
            destination_chain: SPARK_CHAIN.to_string(),
            destination_asset: route.destination_asset.clone(),
            amount: amount_in.to_string(),
            amount_mode: Some(AmountMode::ExactIn),
            affiliate_ids: Vec::new(),
            affiliate_error_mode: None,
        };
        let response = self
            .quoter
            .estimate(&request, plan)
            .await
            .map_err(orchestra_error)?;
        debug!("Orchestra conversion estimate for {amount_in}: {response:?}");
        estimated_from(
            route,
            amount_in,
            &response.estimated_out,
            &response.total_fee_amount,
            response.rounding_fee_amount.as_deref(),
            &response.fee_asset,
        )
    }

    /// Sizes the conversion. An exact input is estimated as is. A required
    /// output is met by scaling the input from the estimated rate until the
    /// output less slippage covers it, since Orchestra quotes exact input only.
    async fn price(
        &self,
        route: &SparkRoute,
        options: &ConversionOptions,
        amount: &ConversionAmount,
        plan: AffiliatePlan,
    ) -> Result<Priced, ConversionError> {
        let max_slippage_bps = u128::from(orchestra_slippage_bps(options)?);
        match amount {
            ConversionAmount::AmountIn(amount_in)
            | ConversionAmount::AmountInWithMinOut { amount_in, .. } => {
                let estimated = self.estimate_exact_in(route, *amount_in, plan).await?;
                Ok(Priced {
                    amount_in: *amount_in,
                    estimated_out: estimated.estimated_out,
                    fee_in_input_units: estimated.fee_in_input_units,
                    amount_adjustment: None,
                })
            }
            ConversionAmount::MinAmountOut(amount_out) => {
                let keep_bps = 10_000u128.saturating_sub(max_slippage_bps);
                if keep_bps == 0 {
                    return Err(ConversionError::ValidationFailed(
                        "max slippage of 10000 bps leaves no output to target".to_string(),
                    ));
                }
                let quantum = route.output_quantum();
                let target = min_out_target(*amount_out, quantum, keep_bps);

                let (probe_in, probe) = self.probe(route).await?;
                let mut amount_in = scale_up(probe_in, target, probe.unrounded_out)?;
                for _ in 0..MAX_SIZING_STEPS {
                    let adjustment;
                    (amount_in, adjustment) =
                        self.adjust_token_input(route, options, amount_in).await?;
                    let estimated = self.estimate_exact_in(route, amount_in, plan).await?;
                    if worst_case_out(estimated.unrounded_out, keep_bps, quantum) >= *amount_out {
                        return Ok(Priced {
                            amount_in,
                            estimated_out: estimated.estimated_out,
                            fee_in_input_units: estimated.fee_in_input_units,
                            amount_adjustment: adjustment,
                        });
                    }
                    amount_in =
                        scale_up(amount_in, target, estimated.unrounded_out)?.saturating_add(1);
                }
                Err(ConversionError::ConversionFailed(format!(
                    "Could not size a conversion delivering {amount_out}"
                )))
            }
        }
    }

    /// For a token input, raises the amount to the minimum and to the whole
    /// balance where the remainder could never be converted. Fails when the
    /// balance can't cover the minimum.
    async fn adjust_token_input(
        &self,
        route: &SparkRoute,
        options: &ConversionOptions,
        amount_in: u128,
    ) -> Result<(u128, Option<AmountAdjustmentReason>), ConversionError> {
        if route.from_bitcoin {
            return Ok((amount_in, None));
        }
        let limits = self
            .fetch_limits(&FetchConversionLimitsRequest {
                conversion_type: options.conversion_type.clone(),
                token_identifier: None,
            })
            .await?;
        let Some(min_from_amount) = limits.min_from_amount else {
            return Ok((amount_in, None));
        };
        let token_balance = self
            .spark_wallet
            .get_token_balances()
            .await?
            .get(&route.token_identifier)
            .map_or(0, |b| b.balance);
        let adjustment = adjust_to_min_limit(amount_in, min_from_amount, token_balance);
        if adjustment.1 == Some(AmountAdjustmentReason::FlooredToMinLimit)
            && adjustment.0 > token_balance
        {
            return Err(ConversionError::Sdk(
                SdkError::conversion_amount_out_of_range(
                    format!("balance {token_balance} is under {min_from_amount}"),
                    true,
                    Some(min_from_amount),
                ),
            ));
        }
        if let (adjusted, Some(reason)) = &adjustment {
            info!("Adjusted conversion input from {amount_in} to {adjusted}: {reason:?}");
        }
        Ok(adjustment)
    }

    async fn request_quote(
        &self,
        route: &SparkRoute,
        amount_in: u128,
        invoice: &str,
        max_slippage_bps: u32,
        plan: AffiliatePlan,
    ) -> Result<QuoteResponse, ConversionError> {
        let quote = self
            .quoter
            .quote(
                &QuoteRequest {
                    source_chain: SPARK_CHAIN.to_string(),
                    source_asset: route.source_asset.clone(),
                    destination_chain: SPARK_CHAIN.to_string(),
                    destination_asset: route.destination_asset.clone(),
                    amount: amount_in.to_string(),
                    recipient_address: invoice.to_string(),
                    amount_mode: Some(AmountMode::ExactIn),
                    refund_address: None,
                    slippage_bps: Some(max_slippage_bps),
                    zeroconf_enabled: None,
                    app_fees: Vec::new(),
                    affiliate_ids: Vec::new(),
                    affiliate_error_mode: None,
                    tag: None,
                },
                plan,
            )
            .await
            .map_err(orchestra_error)?;
        debug!("Orchestra conversion quote: {quote:?}");

        let quoted_in = parse_amount(&quote.amount_in, "amountIn")?;
        if quoted_in != amount_in {
            return Err(ConversionError::ConversionFailed(format!(
                "Orchestra quoted an input of {quoted_in}, not {amount_in}"
            )));
        }
        Ok(quote)
    }

    /// Quotes the priced input. A quote can come in a little under the
    /// estimate it was sized from, so a required output it falls short of is
    /// re-sized from the quote's own rate and quoted once more, as long as the
    /// larger input stays within the slippage tolerance, of the priced input and
    /// of the approved one. An exact input with a floor is refused instead when
    /// the quote's expected output is under it.
    #[expect(
        clippy::too_many_arguments,
        reason = "a conversion's terms, its price and the input approved for it"
    )]
    async fn quote_conversion(
        &self,
        route: &SparkRoute,
        options: &ConversionOptions,
        amount: &ConversionAmount,
        priced: Priced,
        approved_amount_in: Option<u128>,
        invoice: &str,
        plan: AffiliatePlan,
    ) -> Result<(QuoteResponse, Priced), ConversionError> {
        let max_slippage_bps = orchestra_slippage_bps(options)?;
        let quote = self
            .request_quote(route, priced.amount_in, invoice, max_slippage_bps, plan)
            .await?;
        let keep_bps = 10_000u128.saturating_sub(u128::from(max_slippage_bps));
        let quantum = route.output_quantum();
        let amount_out = match *amount {
            ConversionAmount::MinAmountOut(amount_out) => amount_out,
            ConversionAmount::AmountInWithMinOut { min_amount_out, .. } => {
                let quoted = estimated_from_quote(route, priced.amount_in, &quote)?;
                if quoted.estimated_out < min_amount_out {
                    return Err(price_moved_below_expected(
                        quoted.estimated_out,
                        min_amount_out,
                    ));
                }
                return Ok((quote, priced));
            }
            ConversionAmount::AmountIn(_) => return Ok((quote, priced)),
        };
        let quoted = estimated_from_quote(route, priced.amount_in, &quote)?;
        let floor = worst_case_out(quoted.unrounded_out, keep_bps, quantum);
        if floor >= amount_out {
            return Ok((quote, priced));
        }

        let target = min_out_target(amount_out, quantum, keep_bps);
        let Some(resized) =
            requote_input(priced.amount_in, quoted.unrounded_out, target, keep_bps)?
        else {
            return Err(price_moved(floor, amount_out));
        };
        info!(
            "Orchestra quote {} delivers at least {floor}, under the {amount_out} required: quoting {} again as {resized}",
            quote.quote_id, priced.amount_in
        );
        let (amount_in, amount_adjustment) =
            self.adjust_token_input(route, options, resized).await?;
        // The adjustment can raise the input to Orchestra's own minimum, or to
        // the whole balance.
        if let Some(approved_amount_in) = approved_amount_in {
            check_amount_in_within_approved(amount_in, approved_amount_in, max_slippage_bps)?;
        }
        self.ensure_balance(route, amount_in).await?;
        let requoted = self
            .request_quote(route, amount_in, invoice, max_slippage_bps, plan)
            .await?;
        let quoted = estimated_from_quote(route, amount_in, &requoted)?;
        let floor = worst_case_out(quoted.unrounded_out, keep_bps, quantum);
        if floor < amount_out {
            return Err(price_moved(floor, amount_out));
        }
        Ok((
            requoted,
            Priced {
                amount_in,
                estimated_out: quoted.estimated_out,
                fee_in_input_units: quoted.fee_in_input_units,
                amount_adjustment,
            },
        ))
    }

    /// Creates the invoice Orchestra delivers to, and caches the pending
    /// record of the delivery under it.
    async fn delivery_invoice(&self, route: &SparkRoute) -> Result<String, ConversionError> {
        let token_identifier = (route.from_bitcoin).then(|| route.token_identifier.clone());
        Ok(self
            .spark_wallet
            .create_spark_invoice(None, token_identifier, None, None, None)
            .await?)
    }

    async fn cache_pending_delivery(
        &self,
        quote_id: &str,
        invoice: &str,
        info: ConversionInfo,
    ) -> Result<(), ConversionError> {
        let cache = ObjectCacheRepository::new(Arc::clone(&self.storage));
        let cached = async {
            cache
                .save_conversion_delivery_invoice(quote_id, invoice)
                .await?;
            cache
                .save_conversion_delivery_metadata(
                    invoice,
                    &PaymentMetadata {
                        conversion_info: Some(info),
                        ..Default::default()
                    },
                )
                .await
        };
        cached.await.map_err(|e| {
            ConversionError::Sdk(SdkError::Generic(format!(
                "Failed to cache the conversion delivery record: {e}"
            )))
        })
    }

    /// Drops the pending record cached for a quote's delivery, so it cannot
    /// replace the final one. Returns the delivery's lock, for the caller to
    /// hold while it writes the final record, or `None` when none is cached.
    /// A record that could not be dropped is harmless: applying it skips a
    /// delivery whose conversion has settled.
    async fn drop_pending_delivery(
        &self,
        quote_id: &str,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        let cache = ObjectCacheRepository::new(Arc::clone(&self.storage));
        let invoice = match cache.fetch_conversion_delivery_invoice(quote_id).await {
            Ok(invoice) => invoice?,
            Err(e) => {
                warn!("Could not read the delivery invoice of quote {quote_id}: {e}");
                return None;
            }
        };
        let writes = lock_delivery(&invoice).await;
        if let Err(e) = cache.delete_conversion_delivery_metadata(&invoice).await {
            warn!("Could not drop the pending delivery record of quote {quote_id}: {e}");
            return Some(writes);
        }
        if let Err(e) = cache.delete_conversion_delivery_invoice(quote_id).await {
            warn!("Could not drop the delivery invoice of quote {quote_id}: {e}");
        }
        Some(writes)
    }

    /// Polls the order until it ends or `timeout` passes.
    async fn await_order(
        &self,
        quote_id: &str,
        quote_read_token: Option<&str>,
        order_handle: Option<(&str, Option<&str>)>,
        timeout: Duration,
    ) -> Option<Order> {
        let schedule = PollSchedule {
            initial_delay: Duration::from_millis(ORDER_POLL_INITIAL_DELAY_MS),
            max_delay: Duration::from_millis(ORDER_POLL_MAX_DELAY_MS),
            timeout,
        };
        poll_until(schedule, None, || async {
            let order = match order_handle {
                Some((order_id, read_token)) => {
                    self.quoter.find_order_by_id(order_id, read_token).await?
                }
                None => self.quoter.find_order(quote_id, quote_read_token).await?,
            };
            if let Some(order) = &order {
                debug!(
                    "Orchestra conversion order {} for quote {quote_id}: {:?}",
                    order.id, order.status
                );
            }
            Ok(order.filter(|o| is_settled(o.status)))
        })
        .await
        .inspect_err(|e| debug!("Orchestra conversion quote {quote_id} not settled: {e}"))
        .ok()
    }

    /// Records how a settled order left the conversion whose sent leg is
    /// `sent_payment_id`.
    async fn settle(
        &self,
        event_emitter: &EventEmitter,
        sent_payment_id: &str,
        sent_info: &ConversionInfo,
        from_bitcoin: bool,
        order: &Order,
    ) -> Result<Settlement, ConversionError> {
        let record = ConversionRecord::from_sent_leg(sent_payment_id, sent_info)?;
        let settlement = match order.status {
            OrderStatus::Completed | OrderStatus::FallbackDelivered => {
                self.settle_delivered(&record, from_bitcoin, order).await?
            }
            OrderStatus::Refunded => self.settle_refunded(&record, order).await?,
            OrderStatus::Failed | OrderStatus::Expired => {
                // Nothing came back, so the funds need attention. A failed
                // order is settled again until a refund or the cutoff, so the
                // leg is written once.
                if self.conversion_status(sent_payment_id).await
                    != Some(ConversionStatus::RefundNeeded)
                {
                    warn!(
                        "Orchestra order {} for {sent_payment_id} ended {:?} without a refund: {:?} {:?}",
                        order.id, order.status, order.error_code, order.error_message
                    );
                    self.storage
                        .insert_payment_metadata(
                            sent_payment_id.to_string(),
                            record.metadata(
                                ConversionStatus::RefundNeeded,
                                None,
                                record.amount_adjustment.clone(),
                            ),
                        )
                        .await?;
                }
                return Ok(Settlement::Failed);
            }
            OrderStatus::Processing
            | OrderStatus::Confirming
            | OrderStatus::Bridging
            | OrderStatus::Swapping
            | OrderStatus::AwaitingApproval
            | OrderStatus::Refunding
            | OrderStatus::Delivering
            | OrderStatus::Unfulfilled
            | OrderStatus::Unknown => return Ok(Settlement::Unsettled),
        };
        if matches!(
            settlement,
            Settlement::Delivered { .. } | Settlement::Refunded
        ) {
            crate::utils::payments::emit_payment_metadata_updated(
                &self.storage,
                event_emitter,
                sent_payment_id,
            )
            .await;
        }
        Ok(settlement)
    }

    async fn settle_delivered(
        &self,
        record: &ConversionRecord<'_>,
        from_bitcoin: bool,
        order: &Order,
    ) -> Result<Settlement, ConversionError> {
        let Some(delivery) = order
            .spark_tx_hash
            .as_deref()
            .or(order.destination_tx_hash.as_deref())
            .filter(|id| !id.is_empty())
        else {
            warn!(
                "Orchestra order {} completed without naming its delivery",
                order.id
            );
            return Ok(Settlement::Unsettled);
        };
        // Orchestra charges in the token, so the fee belongs to the token leg
        // unless the order says it charged in BTC.
        let fee = order
            .total_fee_amount
            .as_deref()
            .or(order.fee_amount.as_deref())
            .and_then(|f| f.parse::<u128>().ok());
        let fee_in_btc = order
            .fee_asset
            .as_deref()
            .is_some_and(|asset| asset.eq_ignore_ascii_case(BTC_ASSET));
        let (sent_fee, received_fee) = if from_bitcoin == fee_in_btc {
            (fee, None)
        } else {
            (None, fee)
        };
        // Resolved before locking, as it can ask the operators.
        let resolved = resolve_payment_id(delivery, &self.spark_wallet, &self.storage, false).await;
        let received_payment_id = {
            let _writes = self.drop_pending_delivery(record.quote_id).await;
            stamp_resolved_inbound_leg(
                &self.storage,
                resolved,
                delivery,
                record.metadata(ConversionStatus::Completed, received_fee, None),
            )
            .await?
        };
        self.storage
            .insert_payment_metadata(
                record.sent_payment_id.to_string(),
                record.metadata(
                    ConversionStatus::Completed,
                    sent_fee,
                    record.amount_adjustment.clone(),
                ),
            )
            .await?;
        if let Some(received_payment_id) = &received_payment_id
            && *record.purpose == Some(ConversionPurpose::SelfTransfer)
        {
            link_self_transfer(&self.storage, record.sent_payment_id, received_payment_id).await;
        }
        Ok(Settlement::Delivered {
            resolved: received_payment_id.is_some(),
            received_payment_id: received_payment_id.unwrap_or_else(|| delivery.to_string()),
        })
    }

    async fn settle_refunded(
        &self,
        record: &ConversionRecord<'_>,
        order: &Order,
    ) -> Result<Settlement, ConversionError> {
        drop(self.drop_pending_delivery(record.quote_id).await);
        // Tagged so the returned funds are not converted again.
        let refund_payment_id = match order.refund_tx_hash.as_deref() {
            Some(refund) if !refund.is_empty() => {
                stamp_inbound_leg(
                    &self.storage,
                    &self.spark_wallet,
                    refund,
                    record.metadata(ConversionStatus::Refunded, None, None),
                )
                .await?
            }
            _ => None,
        };
        self.storage
            .insert_payment_metadata(
                record.sent_payment_id.to_string(),
                record.metadata(
                    ConversionStatus::Refunded,
                    None,
                    record.amount_adjustment.clone(),
                ),
            )
            .await?;
        if let Some(refund_payment_id) = &refund_payment_id {
            link_legs(
                &self.storage,
                record.sent_payment_id,
                refund_payment_id,
                ConversionStatus::Refunded,
            )
            .await;
        }
        Ok(Settlement::Refunded)
    }
}

impl OrchestraTokenConverter {
    /// Fails a conversion the balance cannot fund before anything is quoted.
    async fn ensure_balance(
        &self,
        route: &SparkRoute,
        amount_in: u128,
    ) -> Result<(), ConversionError> {
        let available = if route.from_bitcoin {
            u128::from(self.spark_wallet.get_balance().await?)
        } else {
            self.spark_wallet
                .get_token_balances()
                .await?
                .get(&route.token_identifier)
                .map_or(0, |b| b.balance)
        };
        if available < amount_in {
            return Err(ConversionError::Sdk(SdkError::InsufficientFunds {
                token_identifier: (!route.from_bitcoin).then(|| route.token_identifier.clone()),
            }));
        }
        Ok(())
    }

    fn source_spark_address(&self, from_bitcoin: bool) -> Result<Option<String>, ConversionError> {
        if !from_bitcoin {
            return Ok(None);
        }
        let address = self
            .spark_wallet
            .get_spark_address()?
            .to_address_string()
            .map_err(|e| {
                ConversionError::ConversionFailed(format!(
                    "Failed to encode our Spark address: {e}"
                ))
            })?;
        Ok(Some(address))
    }

    /// Submits the deposit, once. A repeat replays the first answer, which
    /// carries the order's read token. Orchestra detects deposits without a
    /// submit, so a failure is logged, not returned.
    async fn submit_deposit(
        &self,
        quote_id: &str,
        deposit_id: &str,
        from_bitcoin: bool,
    ) -> Option<flashnet::orchestra::SubmitResponse> {
        let source_spark_address = match self.source_spark_address(from_bitcoin) {
            Ok(address) => address,
            Err(e) => {
                warn!("Orchestra conversion quote {quote_id}: no source address to submit: {e}");
                None
            }
        };
        self.quoter
            .submit_spark_deposit(quote_id, deposit_id, source_spark_address, SUBMIT_IDEMPOTENCY_SCOPE)
            .await
            .inspect_err(|e| {
                warn!(
                    "Orchestra conversion quote {quote_id}: submit failed, relying on deposit detection: {e}"
                );
            })
            .ok()
    }

    /// The order behind a deposit: read with the token a replayed submit
    /// returns, which carries the fees, or from the public explorer.
    async fn lookup_order(
        &self,
        quote_id: &str,
        deposit_id: &str,
        from_bitcoin: bool,
    ) -> Result<Option<Order>, ConversionError> {
        if let Some(submitted) = self
            .submit_deposit(quote_id, deposit_id, from_bitcoin)
            .await
        {
            let read_token = submitted.read_token.as_ref().map(|t| t.0.as_str());
            if let Some(order) = self
                .quoter
                .find_order_by_id(&submitted.order_id, read_token)
                .await
                .map_err(ConversionError::Sdk)?
            {
                return Ok(Some(order));
            }
        }
        self.quoter
            .find_order(quote_id, None)
            .await
            .map_err(ConversionError::Sdk)
    }

    /// The conversion whose deposit was `deposit_id`: from its sent leg's
    /// record, or from the order the explorer lists for the deposit when the
    /// record was never written. `None` when there is neither.
    async fn find_conversion(
        &self,
        deposit_id: &str,
        purpose: &ConversionPurpose,
    ) -> Result<Option<PendingConversion>, ConversionError> {
        let stored = self
            .storage
            .get_payment_by_id(deposit_id.to_string())
            .await
            .ok();
        if let Some(payment) = stored
            && let Some(pending) = self.pending_from_payment(&payment).await?
        {
            return Ok(Some(pending));
        }

        let Some(order) = self
            .quoter
            .find_order_by_deposit(deposit_id)
            .await
            .map_err(ConversionError::Sdk)?
        else {
            return Ok(None);
        };
        let Some(quote_id) = order.quote_id.clone() else {
            return Ok(None);
        };
        let from_bitcoin = order
            .source_asset
            .as_deref()
            .is_some_and(|asset| asset.eq_ignore_ascii_case(BTC_ASSET));
        let sent_info = ConversionInfo::Amm {
            pool_id: format!("{ORCHESTRA_POOL_PREFIX}{quote_id}"),
            conversion_id: uuid::Uuid::now_v7().to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: Some(purpose.clone()),
            amount_adjustment: None,
            degradation: None,
        };
        let sent_payment_id = resolve_and_insert_payment_metadata(
            deposit_id,
            PaymentMetadata {
                conversion_info: Some(sent_info.clone()),
                ..Default::default()
            },
            &self.spark_wallet,
            &self.storage,
            true,
        )
        .await
        .map_err(ConversionError::Sdk)?;
        let order = Some(order).filter(|o| is_settled(o.status));
        if order.is_none()
            && let Err(e) = self
                .track(InFlightConversion {
                    quote_id: quote_id.clone(),
                    from_bitcoin,
                    info: sent_info.clone(),
                    deposit_id: Some(deposit_id.to_string()),
                    sent_payment_id: Some(sent_payment_id.clone()),
                    created_at: now_secs(),
                })
                .await
        {
            warn!("Could not track Orchestra conversion quote {quote_id}: {e}");
        }
        Ok(Some(PendingConversion {
            quote_id,
            sent_payment_id,
            sent_info,
            deposit_id: deposit_id.to_string(),
            from_bitcoin,
            order,
        }))
    }

    /// The conversion a stored sent leg records, with its order looked up.
    /// `None` for a leg that was not converted through Orchestra.
    async fn pending_from_payment(
        &self,
        payment: &Payment,
    ) -> Result<Option<PendingConversion>, ConversionError> {
        let (deposit_id, from_bitcoin, info) = match &payment.details {
            Some(PaymentDetails::Spark {
                conversion_info: Some(info),
                ..
            }) => (payment.id.clone(), true, info),
            Some(PaymentDetails::Token {
                tx_hash,
                conversion_info: Some(info),
                ..
            }) => (tx_hash.clone(), false, info),
            _ => return Ok(None),
        };
        let ConversionInfo::Amm { pool_id, .. } = info else {
            return Ok(None);
        };
        let Some(quote_id) = pool_id.strip_prefix(ORCHESTRA_POOL_PREFIX) else {
            return Ok(None);
        };
        let order = self
            .lookup_order(quote_id, &deposit_id, from_bitcoin)
            .await?
            .filter(|o| is_settled(o.status));
        Ok(Some(PendingConversion {
            quote_id: quote_id.to_string(),
            sent_payment_id: payment.id.clone(),
            sent_info: info.clone(),
            deposit_id,
            from_bitcoin,
            order,
        }))
    }

    /// Settles a stored sent leg that has not settled, placed by this device
    /// or another. `None` for one this SDK leaves alone: an AMM conversion
    /// from before Orchestra, or a refund needed for over
    /// [`IN_FLIGHT_ABANDONED_SECS`]. A pending leg is left to the device that
    /// placed it for [`STORED_LEG_GRACE_SECS`], then given up after
    /// [`IN_FLIGHT_ABANDONED_SECS`] like a tracked one.
    async fn settle_pending_payment(
        &self,
        event_emitter: &EventEmitter,
        payment: &Payment,
    ) -> Result<Option<Settlement>, ConversionError> {
        let age = now_secs().saturating_sub(payment.timestamp);
        let pending_leg =
            crate::utils::conversions::extract_conversion_info(payment.details.clone())
                .is_some_and(|info| *info.status() == ConversionStatus::Pending);
        if pending_leg && age < STORED_LEG_GRACE_SECS {
            return Ok(Some(Settlement::Unsettled));
        }
        if !pending_leg && age > IN_FLIGHT_ABANDONED_SECS {
            return Ok(None);
        }
        let Some(pending) = self.pending_from_payment(payment).await? else {
            debug!(
                "Skipping {}: an AMM conversion from before Orchestra",
                payment.id
            );
            return Ok(None);
        };
        let Some(order) = &pending.order else {
            if pending_leg && age > IN_FLIGHT_ABANDONED_SECS {
                warn!(
                    "Orchestra conversion quote {} for {} has not settled after {IN_FLIGHT_ABANDONED_SECS} s, so its deposit needs a refund",
                    pending.quote_id, payment.id
                );
                let record = ConversionRecord::from_sent_leg(&payment.id, &pending.sent_info)?;
                self.storage
                    .insert_payment_metadata(
                        payment.id.clone(),
                        record.metadata(
                            ConversionStatus::RefundNeeded,
                            None,
                            record.amount_adjustment.clone(),
                        ),
                    )
                    .await?;
                return Ok(Some(Settlement::Failed));
            }
            debug!(
                "Orchestra conversion quote {} for {} has not settled",
                pending.quote_id, payment.id
            );
            return Ok(Some(Settlement::Unsettled));
        };
        let settlement = self
            .settle_unclaimed(
                event_emitter,
                &pending.sent_payment_id,
                &pending.sent_info,
                pending.from_bitcoin,
                order,
            )
            .await?;
        if matches!(settlement, Settlement::Unsettled) && age > IN_FLIGHT_ABANDONED_SECS {
            self.complete_undelivered(&pending.sent_payment_id, &pending.sent_info)
                .await?;
        }
        Ok(Some(settlement))
    }

    /// Settles a conversion no call is waiting on. Its caller would have
    /// nested the sent leg under the payment it funded, so a delivered
    /// conversion nests it under the delivery instead, and lists as one
    /// receive. A self-transfer is already nested that way. The delivery is
    /// announced, since no caller is left to.
    async fn settle_unclaimed(
        &self,
        event_emitter: &EventEmitter,
        sent_payment_id: &str,
        sent_info: &ConversionInfo,
        from_bitcoin: bool,
        order: &Order,
    ) -> Result<Settlement, ConversionError> {
        let settlement = self
            .settle(
                event_emitter,
                sent_payment_id,
                sent_info,
                from_bitcoin,
                order,
            )
            .await?;
        let self_transfer = matches!(
            sent_info,
            ConversionInfo::Amm {
                purpose: Some(ConversionPurpose::SelfTransfer),
                ..
            }
        );
        if let Settlement::Delivered {
            received_payment_id,
            resolved: true,
        } = &settlement
        {
            if !self_transfer {
                link_legs(
                    &self.storage,
                    sent_payment_id,
                    received_payment_id,
                    ConversionStatus::Completed,
                )
                .await;
            }
            crate::utils::payments::emit_payment_metadata_updated(
                &self.storage,
                event_emitter,
                received_payment_id,
            )
            .await;
        }
        Ok(settlement)
    }

    /// Waits for a deposited conversion's order to settle, if it has not, and
    /// returns its legs once delivered. `transfer` is the deposit made in this
    /// call, which lets the sent leg be stored at once.
    async fn finish_conversion(
        &self,
        event_emitter: &Arc<EventEmitter>,
        mut pending: PendingConversion,
        purpose: &ConversionPurpose,
        timeout: Duration,
        transfer: Option<AssetTransfer>,
    ) -> Result<TokenConversionResponse, ConversionError> {
        if pending.order.is_none() && transfer.is_none() {
            let schedule = PollSchedule {
                initial_delay: Duration::from_millis(ORDER_POLL_INITIAL_DELAY_MS),
                max_delay: Duration::from_millis(ORDER_POLL_MAX_DELAY_MS),
                timeout,
            };
            pending.order = poll_until(schedule, None, || async {
                self.lookup_order(&pending.quote_id, &pending.deposit_id, pending.from_bitcoin)
                    .await
                    .map(|order| order.filter(|o| is_settled(o.status)))
                    .map_err(SdkError::from)
            })
            .await
            .ok();
        }
        let settlement = match &pending.order {
            Some(order) => {
                self.settle(
                    event_emitter,
                    &pending.sent_payment_id,
                    &pending.sent_info,
                    pending.from_bitcoin,
                    order,
                )
                .await?
            }
            None => Settlement::Unsettled,
        };
        // A failed order stays tracked: Orchestra may still refund it.
        if let Settlement::Delivered { .. } | Settlement::Refunded = settlement {
            self.untrack(&pending.quote_id).await;
        }
        match settlement {
            Settlement::Delivered {
                received_payment_id,
                ..
            } => {
                match transfer {
                    Some(transfer) => {
                        process_conversion_payments(
                            &self.storage,
                            &self.spark_wallet,
                            Arc::clone(event_emitter),
                            transfer,
                            &pending.sent_payment_id,
                            &received_payment_id,
                            purpose,
                        )
                        .await;
                    }
                    None => {
                        if let Some(payment) = fetch_received_conversion_payment(
                            &self.storage,
                            &self.spark_wallet,
                            &received_payment_id,
                        )
                        .await
                        {
                            insert_payment_with_metadata(
                                Arc::clone(&self.spark_wallet),
                                Arc::clone(&self.storage),
                                Arc::clone(event_emitter),
                                payment,
                            )
                            .await;
                        }
                    }
                }
                Ok(TokenConversionResponse {
                    sent_payment_id: pending.sent_payment_id,
                    received_payment_id,
                    delivery_invoice: None,
                })
            }
            Settlement::Refunded | Settlement::Failed => {
                Err(ConversionError::ConversionFailed(format!(
                    "Conversion {}: {}",
                    if matches!(settlement, Settlement::Refunded) {
                        "refunded"
                    } else {
                        "failed"
                    },
                    pending
                        .order
                        .as_ref()
                        .and_then(|o| o.error_message.clone())
                        .unwrap_or_else(|| "the order did not complete".to_string())
                )))
            }
            Settlement::Unsettled => {
                if self.refund_trigger.send(RefundRequest::Pass).is_err() {
                    debug!("No refunder is listening for the pending conversion");
                }
                Err(ConversionError::Pending(format!(
                    "Orchestra quote {} has not settled",
                    pending.quote_id
                )))
            }
        }
    }
}

/// A conversion this device placed whose order has not settled, or failed
/// and may still be refunded, kept so the refunder can finish it. Local: another device sees its legs as Pending
/// until this one records the outcome.
#[derive(Clone, Serialize, Deserialize)]
struct InFlightConversion {
    quote_id: String,
    from_bitcoin: bool,
    /// The record the sent leg carries.
    info: ConversionInfo,
    /// The deposit transfer id or token transaction hash, once known.
    deposit_id: Option<String>,
    sent_payment_id: Option<String>,
    created_at: u64,
}

impl OrchestraTokenConverter {
    /// The tracked conversions. A list that no longer parses is discarded,
    /// since nothing could finish its entries, but a failed read is an error
    /// so the list is never rewritten without them.
    async fn in_flight(&self) -> Result<Vec<InFlightConversion>, ConversionError> {
        let json = ObjectCacheRepository::new(Arc::clone(&self.storage))
            .fetch_conversions_in_flight()
            .await
            .map_err(|e| {
                ConversionError::Sdk(SdkError::Generic(format!(
                    "Could not read the in-flight conversions: {e}"
                )))
            })?;
        let Some(json) = json else {
            return Ok(Vec::new());
        };
        Ok(serde_json::from_str(&json).unwrap_or_else(|e| {
            warn!("Discarding an unreadable in-flight conversion list: {e}");
            Vec::new()
        }))
    }

    async fn save_in_flight(&self, entries: &[InFlightConversion]) -> Result<(), ConversionError> {
        let saved = match serde_json::to_string(entries) {
            Ok(json) => ObjectCacheRepository::new(Arc::clone(&self.storage))
                .save_conversions_in_flight(&json)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        saved.map_err(|e| {
            ConversionError::Sdk(SdkError::Generic(format!(
                "Could not save the in-flight conversions: {e}"
            )))
        })
    }

    /// Adds the conversion, or replaces the entry for its quote.
    async fn track(&self, entry: InFlightConversion) -> Result<(), ConversionError> {
        let _writes = IN_FLIGHT_WRITES.lock().await;
        let mut entries = self.in_flight().await?;
        entries.retain(|e| e.quote_id != entry.quote_id);
        entries.push(entry);
        self.save_in_flight(&entries).await
    }

    /// Stops tracking the quote. A failure leaves it to be settled again.
    async fn untrack(&self, quote_id: &str) {
        let _writes = IN_FLIGHT_WRITES.lock().await;
        let untracked = async {
            let mut entries = self.in_flight().await?;
            let before = entries.len();
            entries.retain(|e| e.quote_id != quote_id);
            if entries.len() == before {
                return Ok(());
            }
            self.save_in_flight(&entries).await
        };
        if let Err(e) = untracked.await {
            warn!("Could not untrack Orchestra conversion quote {quote_id}: {e}");
        }
    }

    /// Records the outcome of a tracked conversion once its order settles,
    /// and stops tracking it. A failed order is kept, as Orchestra may still
    /// refund it. Every entry is dropped after [`IN_FLIGHT_ABANDONED_SECS`],
    /// its deposit marked as needing a refund if its order never settled, or
    /// completed if the order completed without naming its delivery.
    async fn settle_in_flight(
        &self,
        event_emitter: &EventEmitter,
        entry: &InFlightConversion,
    ) -> Result<Settlement, ConversionError> {
        let order = match &entry.deposit_id {
            Some(deposit_id) => {
                self.lookup_order(&entry.quote_id, deposit_id, entry.from_bitcoin)
                    .await?
            }
            None => self
                .quoter
                .find_order(&entry.quote_id, None)
                .await
                .map_err(ConversionError::Sdk)?,
        };
        let expired = now_secs().saturating_sub(entry.created_at) > IN_FLIGHT_ABANDONED_SECS;
        let Some(order) = order.as_ref().filter(|o| is_settled(o.status)) else {
            if expired {
                return self.abandon(entry, order.as_ref()).await;
            }
            return Ok(Settlement::Unsettled);
        };
        let sent_payment_id = if let Some(id) = &entry.sent_payment_id {
            id.clone()
        } else {
            let Some(deposit_id) = order
                .source_tx_hash
                .clone()
                .or_else(|| entry.deposit_id.clone())
            else {
                if expired {
                    return self.abandon(entry, None).await;
                }
                return Ok(Settlement::Unsettled);
            };
            let sent_payment_id = resolve_and_insert_payment_metadata(
                &deposit_id,
                PaymentMetadata {
                    conversion_info: Some(entry.info.clone()),
                    ..Default::default()
                },
                &self.spark_wallet,
                &self.storage,
                true,
            )
            .await
            .map_err(ConversionError::Sdk)?;
            // Tracked with its leg once the leg is stored, so a later pass
            // settles it without first writing it back to pending.
            if self
                .storage
                .get_payment_by_id(sent_payment_id.clone())
                .await
                .is_ok()
                && let Err(e) = self
                    .track(InFlightConversion {
                        deposit_id: Some(deposit_id),
                        sent_payment_id: Some(sent_payment_id.clone()),
                        ..entry.clone()
                    })
                    .await
            {
                warn!(
                    "Could not record the sent leg of Orchestra conversion quote {}: {e}",
                    entry.quote_id
                );
            }
            sent_payment_id
        };
        let settlement = self
            .settle_unclaimed(
                event_emitter,
                &sent_payment_id,
                &entry.info,
                entry.from_bitcoin,
                order,
            )
            .await?;
        let finished = match settlement {
            Settlement::Delivered { .. } | Settlement::Refunded => true,
            Settlement::Failed => expired,
            Settlement::Unsettled => {
                if expired {
                    self.complete_undelivered(&sent_payment_id, &entry.info)
                        .await?;
                }
                expired
            }
        };
        if finished {
            self.untrack(&entry.quote_id).await;
        }
        Ok(settlement)
    }
}

impl OrchestraTokenConverter {
    /// Stops tracking a conversion whose order did not settle in time. A
    /// deposit that went out, recorded or named by its order, is marked as
    /// needing a refund. Without one the quote was never funded.
    async fn abandon(
        &self,
        entry: &InFlightConversion,
        order: Option<&Order>,
    ) -> Result<Settlement, ConversionError> {
        drop(self.drop_pending_delivery(&entry.quote_id).await);
        let deposit = entry.sent_payment_id.clone().or_else(|| {
            order.and_then(|o| {
                o.source_tx_hash
                    .clone()
                    .or_else(|| entry.deposit_id.clone())
            })
        });
        let Some(deposit) = deposit else {
            info!(
                "Dropping Orchestra conversion quote {}: never funded after {IN_FLIGHT_ABANDONED_SECS} s",
                entry.quote_id
            );
            self.untrack(&entry.quote_id).await;
            return Ok(Settlement::Unsettled);
        };
        warn!(
            "Orchestra conversion quote {} has not settled after {IN_FLIGHT_ABANDONED_SECS} s, so its deposit needs a refund",
            entry.quote_id
        );
        let record = ConversionRecord::from_sent_leg(&deposit, &entry.info)?;
        let metadata = record.metadata(
            ConversionStatus::RefundNeeded,
            None,
            record.amount_adjustment.clone(),
        );
        let marked = match &entry.sent_payment_id {
            Some(sent_payment_id) => self
                .storage
                .insert_payment_metadata(sent_payment_id.clone(), metadata)
                .await
                .map_err(ConversionError::from),
            None => resolve_and_insert_payment_metadata(
                &deposit,
                metadata,
                &self.spark_wallet,
                &self.storage,
                true,
            )
            .await
            .map(|_| ())
            .map_err(ConversionError::Sdk),
        };
        if let Err(e) = marked {
            warn!("Could not mark the deposit {deposit} as needing a refund: {e}");
        }
        self.untrack(&entry.quote_id).await;
        Ok(Settlement::Failed)
    }

    /// Marks the sent leg of a conversion whose order completed without
    /// naming its delivery as completed, so it is no longer polled. The
    /// delivery's cached record is kept, to tag the delivery if it arrives.
    async fn complete_undelivered(
        &self,
        sent_payment_id: &str,
        sent_info: &ConversionInfo,
    ) -> Result<(), ConversionError> {
        warn!(
            "Orchestra conversion for {sent_payment_id} completed without naming its delivery after {IN_FLIGHT_ABANDONED_SECS} s, so it is recorded as completed"
        );
        let mut info = sent_info.clone();
        *info.status_mut() = ConversionStatus::Completed;
        self.storage
            .insert_payment_metadata(
                sent_payment_id.to_string(),
                PaymentMetadata {
                    conversion_info: Some(info),
                    ..Default::default()
                },
            )
            .await?;
        Ok(())
    }

    /// The conversion status recorded on a payment, if any.
    async fn conversion_status(&self, payment_id: &str) -> Option<ConversionStatus> {
        let payment = self
            .storage
            .get_payment_by_id(payment_id.to_string())
            .await
            .ok()?;
        crate::utils::conversions::extract_conversion_info(payment.details)
            .map(|info| info.status().clone())
    }
}

/// The fields of a conversion shared by its legs, read from its sent leg.
struct ConversionRecord<'a> {
    sent_payment_id: &'a str,
    quote_id: &'a str,
    pool_id: &'a str,
    conversion_id: &'a str,
    purpose: &'a Option<ConversionPurpose>,
    amount_adjustment: &'a Option<AmountAdjustmentReason>,
}

impl<'a> ConversionRecord<'a> {
    fn from_sent_leg(
        sent_payment_id: &'a str,
        sent_info: &'a ConversionInfo,
    ) -> Result<Self, ConversionError> {
        let ConversionInfo::Amm {
            pool_id,
            conversion_id,
            purpose,
            amount_adjustment,
            ..
        } = sent_info
        else {
            return Err(ConversionError::ConversionFailed(format!(
                "Payment {sent_payment_id} carries no AMM conversion"
            )));
        };
        let quote_id = pool_id.strip_prefix(ORCHESTRA_POOL_PREFIX).ok_or_else(|| {
            ConversionError::ConversionFailed(format!(
                "Payment {sent_payment_id} was not converted through Orchestra"
            ))
        })?;
        Ok(Self {
            sent_payment_id,
            quote_id,
            pool_id,
            conversion_id,
            purpose,
            amount_adjustment,
        })
    }

    fn metadata(
        &self,
        status: ConversionStatus,
        fee: Option<u128>,
        amount_adjustment: Option<AmountAdjustmentReason>,
    ) -> PaymentMetadata {
        PaymentMetadata {
            conversion_info: Some(ConversionInfo::Amm {
                pool_id: self.pool_id.to_string(),
                conversion_id: self.conversion_id.to_string(),
                status,
                fee,
                purpose: self.purpose.clone(),
                amount_adjustment,
                degradation: None,
            }),
            ..Default::default()
        }
    }
}

#[macros::async_trait]
impl TokenConverter for OrchestraTokenConverter {
    #[allow(
        clippy::too_many_lines,
        reason = "the steps of one conversion read best in order"
    )]
    async fn convert(
        &self,
        event_emitter: Arc<EventEmitter>,
        options: &ConversionOptions,
        purpose: &ConversionPurpose,
        token_identifier: Option<&String>,
        amount: ConversionAmount,
        approved_amount_in: Option<u128>,
        transfer_id: Option<TransferId>,
    ) -> Result<TokenConversionResponse, ConversionError> {
        let timeout = Duration::from_secs(u64::from(
            options
                .completion_timeout_secs
                .unwrap_or(DEFAULT_CONVERSION_TIMEOUT_SECS),
        ));
        // A caller-supplied transfer id names the deposit before it is made,
        // so an earlier attempt that got as far as depositing is resumed
        // rather than quoted again.
        if let Some(transfer_id) = &transfer_id
            && let Some(earlier) = self
                .find_conversion(&transfer_id.to_string(), purpose)
                .await?
        {
            info!("Resuming the conversion that deposited {transfer_id}");
            let _held = self.hold(&earlier.quote_id);
            return Box::pin(self.finish_conversion(
                &event_emitter,
                earlier,
                purpose,
                timeout,
                None,
            ))
            .await;
        }

        let route = self
            .resolve_route(&options.conversion_type, token_identifier)
            .await?;
        let max_slippage_bps = orchestra_slippage_bps(options)?;
        let plan = affiliate_plan(purpose);
        let priced = self.price(&route, options, &amount, plan).await?;
        // Strict on purpose: a price move beyond the slippage between prepare
        // and send fails here, before anything is spent, and the caller prepares
        // again.
        if let Some(approved_amount_in) = approved_amount_in {
            check_amount_in_within_approved(
                priced.amount_in,
                approved_amount_in,
                max_slippage_bps,
            )?;
        }
        self.ensure_balance(&route, priced.amount_in).await?;

        let invoice = self.delivery_invoice(&route).await?;
        let (quote, priced) = self
            .quote_conversion(
                &route,
                options,
                &amount,
                priced,
                approved_amount_in,
                &invoice,
                plan,
            )
            .await?;

        let pool_id = format!("{ORCHESTRA_POOL_PREFIX}{}", quote.quote_id);
        let conversion_id = uuid::Uuid::now_v7().to_string();
        let sent_fee = (!route.from_bitcoin).then_some(priced.fee_in_input_units);
        let sent_info = ConversionInfo::Amm {
            pool_id: pool_id.clone(),
            conversion_id: conversion_id.clone(),
            status: ConversionStatus::Pending,
            fee: sent_fee,
            purpose: Some(purpose.clone()),
            amount_adjustment: priced.amount_adjustment.clone(),
            degradation: None,
        };
        self.cache_pending_delivery(
            &quote.quote_id,
            &invoice,
            ConversionInfo::Amm {
                pool_id: pool_id.clone(),
                conversion_id: conversion_id.clone(),
                status: ConversionStatus::Pending,
                fee: None,
                purpose: Some(purpose.clone()),
                amount_adjustment: None,
                degradation: None,
            },
        )
        .await?;

        // Tracked before the deposit, so a crash right after it still leaves
        // the refunder a conversion to finish.
        let mut in_flight = InFlightConversion {
            quote_id: quote.quote_id.clone(),
            from_bitcoin: route.from_bitcoin,
            info: sent_info.clone(),
            deposit_id: transfer_id
                .as_ref()
                .filter(|_| route.from_bitcoin)
                .map(ToString::to_string),
            sent_payment_id: None,
            created_at: now_secs(),
        };
        let _held = self.hold(&quote.quote_id);
        if let Err(e) = self.track(in_flight.clone()).await {
            drop(self.drop_pending_delivery(&quote.quote_id).await);
            return Err(e);
        }

        let deposit_token = (!route.from_bitcoin).then_some(route.token_identifier.as_str());
        let transfer = flashnet::orchestra::transfer_to_deposit(
            &self.spark_wallet,
            &quote.deposit_address,
            priced.amount_in,
            deposit_token,
            transfer_id,
        )
        .await;
        // A failed call can still have sent the deposit, so the quote stays
        // tracked with its delivery record, for the refunder to settle or
        // drop once it is known.
        let transfer = match transfer {
            Ok(transfer) => transfer,
            Err(e) => {
                return Err(ConversionError::ConversionFailed(format!(
                    "Deposit failed: {e}"
                )));
            }
        };
        // A send under a transfer id this wallet already used returns that
        // transfer, so another instance's deposit to its own quote can come
        // back. That order is resumed by the transfer id on a later attempt.
        if let AssetTransfer::Spark(sent) = &transfer
            && !paid_to(&sent.receiver_id, &quote.deposit_address)
        {
            warn!(
                "Transfer {} went to another quote than {}: another instance of this wallet sent it",
                sent.id, quote.quote_id
            );
            drop(self.drop_pending_delivery(&quote.quote_id).await);
            self.untrack(&quote.quote_id).await;
            return Err(ConversionError::Pending(format!(
                "transfer {} was sent by another instance of this wallet",
                sent.id
            )));
        }
        info!(
            "Orchestra conversion deposit {} sent for quote {}",
            transfer.id(),
            quote.quote_id
        );

        // In flight until the order settles: the refunder finishes it if this
        // call does not.
        let sent_payment_id =
            crate::utils::conversions::resolve_and_insert_payment_metadata_for_transfer(
                &transfer,
                PaymentMetadata {
                    conversion_info: Some(sent_info.clone()),
                    ..Default::default()
                },
                &self.spark_wallet,
                &self.storage,
                true,
            )
            .await
            .map_err(|e| {
                ConversionError::Pending(format!(
                    "deposit {} for quote {} went out, but its record failed: {e}",
                    transfer.id(),
                    quote.quote_id
                ))
            })?;
        in_flight.deposit_id = Some(transfer.id());
        in_flight.sent_payment_id = Some(sent_payment_id.clone());
        if let Err(e) = self.track(in_flight).await {
            warn!(
                "Could not record the deposit of Orchestra conversion quote {}: {e}",
                quote.quote_id
            );
        }

        let submitted = self
            .submit_deposit(&quote.quote_id, &transfer.id(), route.from_bitcoin)
            .await;
        let read_token = submitted
            .as_ref()
            .and_then(|s| s.read_token.as_ref().map(|t| t.0.clone()));
        let order_handle = submitted
            .as_ref()
            .map(|s| (s.order_id.as_str(), read_token.as_deref()));

        let started = Instant::now();
        let order = self
            .await_order(
                &quote.quote_id,
                quote.read_token.as_ref().map(|t| t.0.as_str()),
                order_handle,
                timeout,
            )
            .await;
        info!(
            "Orchestra conversion quote {} settled as {:?} after {:?}",
            quote.quote_id,
            order.as_ref().map(|o| o.status),
            started.elapsed()
        );
        let pending = PendingConversion {
            quote_id: quote.quote_id.clone(),
            sent_payment_id,
            sent_info,
            deposit_id: transfer.id(),
            from_bitcoin: route.from_bitcoin,
            order,
        };
        let response = Box::pin(self.finish_conversion(
            &event_emitter,
            pending,
            purpose,
            timeout,
            Some(transfer),
        ))
        .await?;
        Ok(TokenConversionResponse {
            delivery_invoice: Some(invoice),
            ..response
        })
    }

    async fn find_completed_conversion(
        &self,
        transfer_id: &TransferId,
        purpose: &ConversionPurpose,
    ) -> Result<Option<TokenConversionResponse>, ConversionError> {
        let Some(found) = self
            .find_conversion(&transfer_id.to_string(), purpose)
            .await?
        else {
            return Ok(None);
        };
        let Some(order) = found
            .order
            .as_ref()
            .filter(|o| o.status == OrderStatus::Completed)
        else {
            return Ok(None);
        };
        // Records the legs without announcing them, as the caller links them.
        let silent = EventEmitter::new(false);
        let settlement = self
            .settle(
                &silent,
                &found.sent_payment_id,
                &found.sent_info,
                found.from_bitcoin,
                order,
            )
            .await?;
        if let Settlement::Delivered { .. } | Settlement::Refunded = settlement {
            self.untrack(&found.quote_id).await;
        }
        match settlement {
            Settlement::Delivered {
                received_payment_id,
                ..
            } => Ok(Some(TokenConversionResponse {
                sent_payment_id: found.sent_payment_id,
                received_payment_id,
                delivery_invoice: None,
            })),
            Settlement::Refunded | Settlement::Failed | Settlement::Unsettled => Ok(None),
        }
    }

    async fn validate(
        &self,
        options: Option<&ConversionOptions>,
        purpose: &ConversionPurpose,
        token_identifier: Option<&String>,
        amount: ConversionAmount,
    ) -> Result<Option<ConversionEstimate>, ConversionError> {
        let Some(options) = options else {
            return Ok(None);
        };
        let max_slippage_bps = u128::from(orchestra_slippage_bps(options)?);
        let route = self
            .resolve_route(&options.conversion_type, token_identifier)
            .await?;
        let priced = self
            .price(&route, options, &amount, affiliate_plan(purpose))
            .await?;
        let amount_out = match amount {
            ConversionAmount::AmountIn(_) | ConversionAmount::AmountInWithMinOut { .. } => {
                priced
                    .estimated_out
                    .saturating_mul(10_000u128.saturating_sub(max_slippage_bps))
                    / 10_000
            }
            ConversionAmount::MinAmountOut(_) => priced.estimated_out,
        };
        Ok(Some(ConversionEstimate {
            options: options.clone(),
            amount_in: priced.amount_in,
            amount_out,
            fee: priced.fee_in_input_units,
            amount_adjustment: priced.amount_adjustment,
        }))
    }

    async fn fetch_limits(
        &self,
        request: &FetchConversionLimitsRequest,
    ) -> Result<FetchConversionLimitsResponse, ConversionError> {
        let route = self
            .resolve_route(&request.conversion_type, request.token_identifier.as_ref())
            .await?;
        let request_amount = route
            .limits
            .exact_in
            .as_ref()
            .and_then(|m| m.request_amount.as_ref());
        let min_smallest = request_amount
            .and_then(|r| r.min_amount_smallest.as_deref())
            .and_then(|v| v.parse::<u128>().ok());
        let min_usd_cents = request_amount
            .and_then(|r| r.min_usd_cents.as_deref())
            .and_then(|v| v.parse::<u128>().ok())
            .or_else(|| {
                route
                    .limits
                    .order_notional_usd
                    .as_ref()
                    .and_then(|u| u.min_cents.as_deref())
                    .and_then(|v| v.parse::<u128>().ok())
            });

        let min_token = min_usd_cents
            .map(|cents| with_margin(cents.saturating_mul(route.token_units_per_cent())));
        // The BTC side of a USD floor, priced from the route's own rate.
        let (probe_in, probe) = self.probe(&route).await?;
        let (min_from_amount, min_to_amount) = if route.from_bitcoin {
            let min_sats = min_token.map(|t| scale_ceil(t, probe_in, probe.gross_out));
            (max_opt(min_smallest, min_sats), min_token)
        } else {
            let min_from = max_opt(min_smallest, min_token);
            let min_sats = min_from.map(|t| scale_floor(t, probe.estimated_out, probe_in));
            (min_from, min_sats)
        };
        Ok(FetchConversionLimitsResponse {
            min_from_amount,
            min_to_amount,
        })
    }

    async fn refund_pending(
        &self,
        event_emitter: &EventEmitter,
    ) -> Result<RefundPendingConversionsResponse, ConversionError> {
        self.refund_local_pending(event_emitter).await
    }

    async fn refund_local_pending(
        &self,
        event_emitter: &EventEmitter,
    ) -> Result<RefundPendingConversionsResponse, ConversionError> {
        // A delivery carries its conversion's record too. Settled as a sent
        // leg, it would be nested under itself.
        let payments = self
            .storage
            .list_payments(StorageListPaymentsRequest {
                type_filter: Some(vec![PaymentType::Send]),
                payment_details_filter: Some(vec![
                    StoragePaymentDetailsFilter::Spark {
                        htlc_status: None,
                        conversion_filter: Some(ConversionFilter::AmmUnsettled),
                    },
                    StoragePaymentDetailsFilter::Token {
                        conversion_filter: Some(ConversionFilter::AmmUnsettled),
                        tx_hash: None,
                        tx_type: None,
                    },
                ]),
                ..Default::default()
            })
            .await?;

        let mut report = RefundPendingConversionsResponse::default();
        let in_flight = self.in_flight().await?;
        let tracked: HashSet<&str> = in_flight
            .iter()
            .filter_map(|entry| entry.sent_payment_id.as_deref())
            .collect();
        for entry in &in_flight {
            if self.is_held(&entry.quote_id) {
                report.skipped = report.skipped.saturating_add(1);
                continue;
            }
            match self.settle_in_flight(event_emitter, entry).await {
                Ok(Settlement::Refunded) => report.refunded = report.refunded.saturating_add(1),
                Ok(Settlement::Delivered { .. } | Settlement::Unsettled) => {
                    report.skipped = report.skipped.saturating_add(1);
                }
                Ok(Settlement::Failed) => report.failed = report.failed.saturating_add(1),
                Err(e) => {
                    warn!(
                        "Could not settle the conversion of quote {}: {e}",
                        entry.quote_id
                    );
                    report.failed = report.failed.saturating_add(1);
                }
            }
        }
        // Every other leg not settled: orders that failed with nothing
        // returned, which Orchestra may still refund, and conversions this
        // device no longer tracks, such as another device's or a restored
        // wallet's. Those the pass above settled are passed over.
        for payment in payments {
            if tracked.contains(payment.id.as_str()) {
                continue;
            }
            match self.settle_pending_payment(event_emitter, &payment).await {
                Ok(Some(Settlement::Refunded)) => {
                    report.refunded = report.refunded.saturating_add(1);
                }
                Ok(Some(Settlement::Delivered { .. } | Settlement::Unsettled)) => {
                    report.skipped = report.skipped.saturating_add(1);
                }
                Ok(None) => {}
                Ok(Some(Settlement::Failed)) => report.failed = report.failed.saturating_add(1),
                Err(e) => {
                    warn!("Could not settle the conversion of {}: {e}", payment.id);
                    report.failed = report.failed.saturating_add(1);
                }
            }
        }
        if report.refunded > 0 || report.skipped > 0 || report.failed > 0 {
            info!(
                "Orchestra conversion pass: refunded={} skipped={} failed={}",
                report.refunded, report.skipped, report.failed
            );
        }
        Ok(report)
    }

    async fn supports_token(&self, token_identifier: &str) -> Result<bool, ConversionError> {
        let conversion_type = ConversionType::ToBitcoin {
            from_token_identifier: token_identifier.to_string(),
        };
        match self.resolve_route(&conversion_type, None).await {
            Ok(_) => Ok(true),
            Err(ConversionError::Sdk(SdkError::InvalidInput(reason))) => {
                debug!("Token {token_identifier} cannot be converted: {reason}");
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    fn subscribe_refund_requests(&self) -> Option<broadcast::Receiver<RefundRequest>> {
        Some(self.refund_trigger.subscribe())
    }
}

/// Applies the conversion record cached under the Spark invoice a delivery
/// paid, so the delivery is a conversion leg before its first event. Returns
/// whether it did.
pub(crate) async fn apply_cached_delivery_metadata(
    storage: &Arc<dyn Storage>,
    payment: &Payment,
) -> Result<bool, SdkError> {
    let invoice = match &payment.details {
        Some(
            PaymentDetails::Spark {
                invoice_details: Some(details),
                ..
            }
            | PaymentDetails::Token {
                invoice_details: Some(details),
                ..
            },
        ) => &details.invoice,
        _ => return Ok(false),
    };
    let cache = ObjectCacheRepository::new(Arc::clone(storage));
    // Read once before locking, so a payment with no cached record never waits.
    if cache
        .fetch_conversion_delivery_metadata(invoice)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let _writes = lock_delivery(invoice).await;
    let Some(metadata) = cache.fetch_conversion_delivery_metadata(invoice).await? else {
        return Ok(false);
    };
    // A record still cached once the conversion settled is one that could not
    // be dropped then, and must not replace the final record.
    let settled = storage
        .get_payment_by_id(payment.id.clone())
        .await
        .ok()
        .and_then(|stored| crate::utils::conversions::extract_conversion_info(stored.details))
        .is_some_and(|info| *info.status() != ConversionStatus::Pending);
    if !settled {
        storage
            .insert_payment_metadata(payment.id.clone(), metadata)
            .await?;
    }
    cache.delete_conversion_delivery_metadata(invoice).await?;
    Ok(!settled)
}

/// The conversions stable balance makes itself carry its own affiliate. A
/// send paid from the stable balance is an ordinary payment conversion.
fn affiliate_plan(purpose: &ConversionPurpose) -> AffiliatePlan {
    match purpose {
        ConversionPurpose::AutoConversion => AffiliatePlan::StableBalance,
        ConversionPurpose::OngoingPayment { .. } | ConversionPurpose::SelfTransfer => {
            AffiliatePlan::Sdk
        }
    }
}

/// The caller's slippage tolerance, refused below the least Orchestra fills.
fn orchestra_slippage_bps(options: &ConversionOptions) -> Result<u32, ConversionError> {
    let max_slippage_bps = resolve_max_slippage_bps(options)?;
    if max_slippage_bps < MIN_SLIPPAGE_BPS {
        return Err(ConversionError::Sdk(SdkError::InvalidInput(format!(
            "Conversion slippage must be at least {MIN_SLIPPAGE_BPS} bps, got {max_slippage_bps}"
        ))));
    }
    Ok(max_slippage_bps)
}

/// Whether a transfer to `receiver` reached `deposit_address`. An address
/// that does not parse is taken as reached, since the deposit already used it.
fn paid_to(receiver: &PublicKey, deposit_address: &str) -> bool {
    SparkAddress::from_str(deposit_address)
        .map_or(true, |address| address.identity_public_key == *receiver)
}

fn is_settled(status: OrderStatus) -> bool {
    matches!(
        status,
        OrderStatus::Completed
            | OrderStatus::FallbackDelivered
            | OrderStatus::Refunded
            | OrderStatus::Failed
            | OrderStatus::Expired
    )
}

fn orchestra_error(e: FlashnetError) -> ConversionError {
    match e {
        FlashnetError::AmountOutOfRange { reason, too_small } => ConversionError::Sdk(
            SdkError::conversion_amount_out_of_range(reason, too_small, None),
        ),
        FlashnetError::RouteUnavailable {
            reason,
            temporary: true,
        } => ConversionError::Sdk(SdkError::NetworkError(format!(
            "Conversion route temporarily unavailable: {reason}"
        ))),
        FlashnetError::RouteUnavailable {
            reason,
            temporary: false,
        } => ConversionError::Sdk(SdkError::InvalidInput(format!(
            "Conversion route unavailable: {reason}"
        ))),
        FlashnetError::InvalidRequest { reason, .. } => ConversionError::Sdk(
            SdkError::InvalidInput(format!("Orchestra refused the conversion: {reason}")),
        ),
        other @ (FlashnetError::Network { .. }
        | FlashnetError::AffiliateRejected { .. }
        | FlashnetError::RequestInProgress { .. }
        | FlashnetError::Wallet(_)
        | FlashnetError::Generic(_)) => ConversionError::Sdk(other.into()),
    }
}

fn parse_amount(value: &str, field: &str) -> Result<u128, ConversionError> {
    value.parse::<u128>().map_err(|e| {
        ConversionError::ConversionFailed(format!(
            "Orchestra returned an invalid {field} {value:?}: {e}"
        ))
    })
}

/// `value * num / den`, rounded up. Saturates rather than overflowing.
fn scale_ceil(value: u128, num: u128, den: u128) -> u128 {
    if den == 0 {
        return u128::MAX;
    }
    value.saturating_mul(num).div_ceil(den)
}

fn scale_floor(value: u128, num: u128, den: u128) -> u128 {
    value.saturating_mul(num).checked_div(den).unwrap_or(0)
}

/// Refuses an input above the one approved by more than the slippage tolerance.
///
/// The input is derived again at execution from Orchestra's current estimates
/// and limits, both served by Orchestra, so the approved figure is the only
/// bound on it from outside.
fn check_amount_in_within_approved(
    amount_in: u128,
    approved_amount_in: u128,
    max_slippage_bps: u32,
) -> Result<(), ConversionError> {
    // On overflow, the approved figure itself is the stricter bound.
    let ceiling = approved_amount_in
        .checked_mul(10_000u128.saturating_add(u128::from(max_slippage_bps)))
        .map_or(approved_amount_in, |scaled| scaled / 10_000);
    if amount_in > ceiling {
        return Err(ConversionError::Sdk(SdkError::InvalidInput(format!(
            "The conversion price moved: it needs an input of {amount_in}, above the {ceiling} allowed for this payment. Please re-prepare the payment."
        ))));
    }
    Ok(())
}

/// The least a conversion delivers when the price moves by the whole slippage
/// tolerance: the unrounded output less slippage, rounded down to the quantum.
fn worst_case_out(unrounded_out: u128, keep_bps: u128, quantum: u128) -> u128 {
    let after_slippage = scale_floor(unrounded_out, keep_bps, 10_000);
    let quantum = quantum.max(1);
    scale_floor(after_slippage.checked_div(quantum).unwrap_or(0), quantum, 1)
}

/// The unrounded output a required output is sized to. Orchestra rounds the
/// output down to its quantum, so it still rounds to the request after the
/// worst move the slippage allows.
fn min_out_target(amount_out: u128, quantum: u128, keep_bps: u128) -> u128 {
    let quantum = quantum.max(1);
    amount_out
        .div_ceil(quantum)
        .saturating_mul(quantum)
        .saturating_mul(10_000)
        .div_ceil(keep_bps.max(1))
}

/// The input to quote again after a quote of `amount_in` fell short: the one
/// that meets `target` at the quote's rate, or `None` when that is more than
/// the slippage tolerance above `amount_in`.
fn requote_input(
    amount_in: u128,
    quoted_unrounded_out: u128,
    target: u128,
    keep_bps: u128,
) -> Result<Option<u128>, ConversionError> {
    let resized = scale_up(amount_in, target, quoted_unrounded_out)?.saturating_add(1);
    let bound = scale_ceil(amount_in, 10_000, keep_bps);
    Ok((resized <= bound).then_some(resized))
}

fn price_moved(floor: u128, amount_out: u128) -> ConversionError {
    ConversionError::ConversionFailed(format!(
        "The price moved: the quote delivers at least {floor}, below the {amount_out} required"
    ))
}

fn price_moved_below_expected(estimated_out: u128, required: u128) -> ConversionError {
    ConversionError::ConversionFailed(format!(
        "The price moved: the quote is expected to deliver {estimated_out}, below the {required} required"
    ))
}

/// Reads an Orchestra estimate's or quote's output and fee.
fn estimated_from(
    route: &SparkRoute,
    amount_in: u128,
    estimated_out: &str,
    total_fee_amount: &str,
    rounding_fee_amount: Option<&str>,
    fee_asset: &str,
) -> Result<Estimated, ConversionError> {
    let estimated_out = parse_amount(estimated_out, "estimatedOut")?;
    let total_fee = parse_amount(total_fee_amount, "totalFeeAmount")?;
    // A sats output is already in whole sats. Counted toward one, a fee
    // Orchestra makes up would hide an estimate under the amount required, and
    // a send tells an amount in sats from one in tokens by that estimate.
    let rounding_fee = match rounding_fee_amount {
        Some(rounding) if route.from_bitcoin => parse_amount(rounding, "roundingFeeAmount")?,
        _ => 0,
    };
    let (gross_out, fee_in_input_units) = if fee_asset.eq_ignore_ascii_case(&route.source_asset) {
        (estimated_out, total_fee)
    } else if fee_asset.eq_ignore_ascii_case(&route.destination_asset) {
        let gross_out = estimated_out.saturating_add(total_fee);
        (gross_out, scale_ceil(total_fee, amount_in, gross_out))
    } else {
        return Err(ConversionError::ConversionFailed(format!(
            "Orchestra charged the conversion fee in {fee_asset}, neither side of the route"
        )));
    };
    Ok(Estimated {
        estimated_out,
        unrounded_out: estimated_out.saturating_add(rounding_fee),
        gross_out,
        fee_in_input_units,
    })
}

fn estimated_from_quote(
    route: &SparkRoute,
    amount_in: u128,
    quote: &QuoteResponse,
) -> Result<Estimated, ConversionError> {
    estimated_from(
        route,
        amount_in,
        &quote.estimated_out,
        &quote.total_fee_amount,
        quote.rounding_fee_amount.as_deref(),
        &quote.fee_asset,
    )
}

/// The input that would deliver `target` at the rate `amount_in` -> `out`.
fn scale_up(amount_in: u128, target: u128, out: u128) -> Result<u128, ConversionError> {
    if out == 0 {
        return Err(ConversionError::ConversionFailed(
            "Orchestra estimated no output for the conversion".to_string(),
        ));
    }
    Ok(scale_ceil(target, amount_in, out))
}

fn with_margin(amount: u128) -> u128 {
    scale_ceil(amount, 10_000 + LIMIT_MARGIN_BPS, 10_000)
}

fn max_opt(a: Option<u128>, b: Option<u128>) -> Option<u128> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests {
    #![allow(
        clippy::arithmetic_side_effects,
        reason = "test amounts are small fixed values"
    )]

    use std::collections::HashMap;

    use breez_sdk_common::error::ServiceConnectivityError;
    use breez_sdk_common::fiat::{FiatCurrency, FiatService, Rate};
    use flashnet::{OrchestraConfig, OrchestraConfigResolver};
    use serde_json::{Value, json};
    use spark_wallet::TokenOutputStore;

    use super::*;
    use crate::token_conversion::DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS;
    use crate::{PaymentMethod, PaymentStatus, SparkInvoicePaymentDetails};

    const USDB: &str = "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87";
    /// A well-formed mainnet token Orchestra has no route for.
    const OTHER: &str = "btkn1qurswpc8qurswpc8qurswpc8qurswpc8qurswpc8qurswpc8qursl0k3cf";
    /// USDB base units per sat: USD 44,500 per BTC.
    const RATE: u128 = 445;
    const SENT: &str = "01a27903-e124-7a51-a36a-4ae549475537";
    const DELIVERY: &str = "01a27903-f68e-710c-95d3-c1322256f6a3";
    const REFUND: &str = "01a27904-00d5-7332-acf0-e7fc27c2c2aa";

    /// Orchestra's API over a fixed price, with one order every status read
    /// returns. Fees follow the live routes: a cent minimum, 10 bps of app
    /// fee, and USDB output rounded down to the cent.
    struct FakeOrchestra {
        order: std::sync::Mutex<Option<Value>>,
        routes_down: bool,
        requests: std::sync::Mutex<Vec<String>>,
        /// How far under its estimate a quote's unrounded output comes in.
        quote_shortfall: std::sync::Mutex<u128>,
        /// How much of an estimated sats output is reported as a rounding fee.
        sats_rounding_fee: std::sync::Mutex<u128>,
    }

    impl FakeOrchestra {
        fn query(url: &str, key: &str) -> Option<String> {
            url.split_once('?')?.1.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                (k == key).then(|| v.to_string())
            })
        }

        fn estimate(&self, url: &str) -> Value {
            let amount: u128 = Self::query(url, "amount").unwrap().parse().unwrap();
            let from_bitcoin = Self::query(url, "sourceAsset").as_deref() == Some("BTC");
            let rounding = *self.sats_rounding_fee.lock().unwrap();
            if from_bitcoin || rounding == 0 {
                return Self::priced(amount, from_bitcoin, 0);
            }
            let mut estimate = Self::priced(amount, from_bitcoin, rounding);
            estimate["roundingFeeAmount"] = json!(rounding.to_string());
            estimate
        }

        fn quote(&self, body: &str) -> Value {
            let request: Value = serde_json::from_str(body).unwrap();
            let amount: u128 = request["amount"].as_str().unwrap().parse().unwrap();
            let from_bitcoin = request["sourceAsset"] == "BTC";
            let shortfall = *self.quote_shortfall.lock().unwrap();
            let mut quote = Self::priced(amount, from_bitcoin, shortfall);
            quote["quoteId"] = json!("q_1");
            quote["depositAddress"] = json!("spark1deposit");
            quote["amountIn"] = json!(amount.to_string());
            quote["expiresAt"] = json!("2026-12-15T09:28:48.215Z");
            quote
        }

        fn priced(amount: u128, from_bitcoin: bool, shortfall: u128) -> Value {
            let (estimated_out, total_fee, rounding) = if from_bitcoin {
                let gross = amount * RATE;
                let fees = (gross / 1000).max(10_000) + gross / 1000;
                let net = gross - fees - shortfall;
                let rounded = net / 10_000 * 10_000;
                (rounded, fees + (net - rounded), Some(net - rounded))
            } else {
                let fees = (amount / 1000).max(10_000) + amount / 1000;
                ((amount - fees) / RATE - shortfall, fees, None)
            };
            json!({
                "estimatedOut": estimated_out.to_string(),
                "feeAmount": "10000",
                "roundingFeeAmount": rounding.map(|r: u128| r.to_string()),
                "feeBps": 10,
                "totalFeeAmount": total_fee.to_string(),
                "feeAsset": "USDB",
                "feeAssetDetails": { "decimals": 6 },
            })
        }

        fn routes() -> Value {
            let btc =
                json!({ "chain": "spark", "asset": "BTC", "contractAddress": null, "decimals": 8 });
            let usdb = json!({ "chain": "spark", "asset": "USDB", "contractAddress": USDB, "decimals": 6 });
            let limits = |min_smallest: Option<&str>| {
                json!({
                    "orderNotionalUsd": { "minCents": "80", "maxCents": "6530000" },
                    "exactIn": { "supported": true, "requestAmount": {
                        "minAmountSmallest": min_smallest, "minUsdCents": "80"
                    } },
                    "constraints": [],
                })
            };
            let route = |source: &Value, destination: &Value, limits: Value| {
                json!({
                    "sourceChain": "spark",
                    "sourceAsset": source["asset"],
                    "destinationChain": "spark",
                    "destinationAsset": destination["asset"],
                    "source": source,
                    "destination": destination,
                    "limits": limits,
                })
            };
            json!({ "routes": [
                route(&btc, &usdb, limits(Some("1200"))),
                route(&usdb, &btc, limits(None)),
            ] })
        }

        fn respond(&self, url: &str, request: Option<&str>) -> platform_utils::HttpResponse {
            self.requests.lock().unwrap().push(url.to_string());
            let order = self.order.lock().unwrap().clone();
            let (status, body) = if url.contains("/v1/orchestration/limits") {
                if self.routes_down {
                    (
                        503,
                        json!({ "error": { "code": "service_unavailable", "message": "down" } }),
                    )
                } else {
                    (200, Self::routes())
                }
            } else if url.contains("/v1/orchestration/estimate") {
                (200, self.estimate(url))
            } else if url.contains("/v1/orchestration/quote") {
                (200, self.quote(request.unwrap()))
            } else if url.contains("/v1/orchestration/submit") {
                match order.as_ref() {
                    Some(order) => (
                        200,
                        json!({ "orderId": order["id"], "status": order["status"], "readToken": "token" }),
                    ),
                    None => (
                        404,
                        json!({ "error": { "code": "not_found", "message": "No deposit found" } }),
                    ),
                }
            } else if url.contains("/v1/orchestration/status") {
                match &order {
                    Some(order) => (200, json!({ "order": order })),
                    None => (
                        404,
                        json!({ "error": { "code": "not_found", "message": "none" } }),
                    ),
                }
            } else if url.contains("/v1/explorer/operations") {
                match &order {
                    Some(order) => (200, json!({ "operations": [{ "operation": order }] })),
                    None => (
                        404,
                        json!({ "error": { "code": "not_found", "message": "Operation not found" } }),
                    ),
                }
            } else {
                panic!("unexpected Orchestra request: {url}");
            };
            platform_utils::HttpResponse {
                status,
                body: body.to_string(),
                headers: HashMap::new(),
            }
        }

        fn requested(&self, path: &str) -> bool {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .any(|url| url.contains(path))
        }
    }

    #[macros::async_trait]
    impl platform_utils::HttpClient for FakeOrchestra {
        async fn get(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            Ok(self.respond(&url, None))
        }

        async fn post(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            body: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            Ok(self.respond(&url, body.as_deref()))
        }

        async fn delete(
            &self,
            url: String,
            _: Option<HashMap<String, String>>,
            _: Option<String>,
        ) -> Result<platform_utils::HttpResponse, platform_utils::HttpError> {
            Ok(self.respond(&url, None))
        }
    }

    struct FixedConfig;

    #[macros::async_trait]
    impl OrchestraConfigResolver for FixedConfig {
        async fn resolve(&self) -> Result<OrchestraConfig, FlashnetError> {
            Ok(OrchestraConfig {
                base_url: "https://orchestra.test".to_string(),
                api_key: "key".to_string(),
            })
        }
    }

    struct NoFiat;

    #[macros::async_trait]
    impl FiatService for NoFiat {
        async fn fetch_fiat_currencies(
            &self,
        ) -> Result<Vec<FiatCurrency>, ServiceConnectivityError> {
            Ok(Vec::new())
        }
        async fn fetch_fiat_rates(&self) -> Result<Vec<Rate>, ServiceConnectivityError> {
            Ok(Vec::new())
        }
    }

    struct Fixture {
        converter: OrchestraTokenConverter,
        storage: Arc<dyn Storage>,
        http: Arc<FakeOrchestra>,
        /// The storage's database directory.
        dir: std::path::PathBuf,
    }

    async fn fixture(order: Option<Value>, routes_down: bool, usdb_decimals: u32) -> Fixture {
        fixture_with_partner(order, routes_down, usdb_decimals, None).await
    }

    async fn fixture_with_partner(
        order: Option<Value>,
        routes_down: bool,
        usdb_decimals: u32,
        partner_id: Option<&str>,
    ) -> Fixture {
        fixture_with_balance(order, routes_down, usdb_decimals, partner_id, 0).await
    }

    async fn fixture_with_balance(
        order: Option<Value>,
        routes_down: bool,
        usdb_decimals: u32,
        partner_id: Option<&str>,
        usdb_balance: u128,
    ) -> Fixture {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "breez-test-orchestra-conversion-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let storage: Arc<dyn Storage> = Arc::new(crate::SqliteStorage::new(&dir).unwrap());
        let cache = ObjectCacheRepository::new(Arc::clone(&storage));
        for (identifier, decimals) in [(USDB, usdb_decimals), (OTHER, 6)] {
            cache
                .save_token_metadata(&crate::TokenMetadata {
                    identifier: identifier.to_string(),
                    issuer_public_key: "issuer".to_string(),
                    name: "Token".to_string(),
                    ticker: "TKN".to_string(),
                    decimals,
                    max_supply: 0,
                    is_freezable: false,
                    extra_metadata: None,
                })
                .await
                .unwrap();
        }

        let signer = Arc::new(spark_wallet::SparkSignerAdapter::new(Arc::new(
            spark_wallet::DefaultSigner::new(&[7u8; 32], spark_wallet::Network::Regtest).unwrap(),
        )));
        let token_store = spark_wallet::InMemoryTokenOutputStore::default();
        if usdb_balance > 0 {
            token_store
                .update_token_outputs(&[], &usdb_outputs(usdb_balance))
                .await
                .unwrap();
        }
        let spark_wallet = Arc::new(
            spark_wallet::WalletBuilder::new(
                spark_wallet::SparkWalletConfig::default_config(spark_wallet::Network::Regtest),
                signer,
            )
            .with_token_output_store(Arc::new(token_store))
            .build()
            .await
            .unwrap(),
        );
        let http = Arc::new(FakeOrchestra {
            order: std::sync::Mutex::new(order),
            routes_down,
            requests: std::sync::Mutex::new(Vec::new()),
            quote_shortfall: std::sync::Mutex::new(0),
            sats_rounding_fee: std::sync::Mutex::new(0),
        });
        let http_client: Arc<dyn platform_utils::HttpClient> = Arc::<FakeOrchestra>::clone(&http);
        let quoter = OrchestraQuoter::new(
            Arc::new(FixedConfig),
            partner_id.map(str::to_string),
            Arc::new(NoFiat),
            http_client,
        );
        Fixture {
            converter: OrchestraTokenConverter::new(
                Arc::new(quoter),
                Arc::clone(&storage),
                spark_wallet,
                Network::Mainnet,
            ),
            storage,
            http,
            dir,
        }
    }

    /// One spendable output holding `amount` of USDB.
    fn usdb_outputs(amount: u128) -> spark_wallet::TokenOutputs {
        let key = PublicKey::from_str(
            "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        )
        .unwrap();
        spark_wallet::TokenOutputs::single(
            spark_wallet::TokenMetadata {
                identifier: USDB.to_string(),
                issuer_public_key: key,
                name: "USDB".to_string(),
                ticker: "USDB".to_string(),
                decimals: 6,
                max_supply: 0,
                is_freezable: false,
                creation_entity_public_key: None,
                extra_metadata: None,
            },
            vec![spark_wallet::TokenOutputWithPrevOut {
                output: spark_wallet::TokenOutput {
                    owner_public_key: key,
                    revocation_commitment: "commitment".to_string(),
                    withdraw_bond_sats: 0,
                    withdraw_relative_block_locktime: 0,
                    token_public_key: None,
                    token_identifier: USDB.to_string(),
                    token_amount: amount,
                },
                prev_tx_hash: "tx".to_string(),
                prev_tx_vout: 0,
            }],
        )
    }

    /// An estimate is priced with the affiliates of the conversion it is for.
    #[tokio::test]
    async fn an_estimate_is_priced_with_the_affiliates_of_its_purpose() {
        for (purpose, ids) in [
            (ConversionPurpose::AutoConversion, "breez_sdk_stable"),
            (
                ConversionPurpose::OngoingPayment {
                    payment_request: "spark1recipient".to_string(),
                },
                "breez_sdk,breez_p1",
            ),
        ] {
            let Fixture {
                converter, http, ..
            } = fixture_with_partner(None, false, 6, Some("p1")).await;
            converter
                .validate(
                    Some(&options(ConversionType::FromBitcoin)),
                    &purpose,
                    Some(&USDB.to_string()),
                    ConversionAmount::AmountIn(3_000),
                )
                .await
                .unwrap();
            let estimates: Vec<String> = http
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|url| url.contains("/v1/orchestration/estimate"))
                .cloned()
                .collect();
            assert!(!estimates.is_empty(), "{purpose:?}");
            for url in estimates {
                assert_eq!(
                    FakeOrchestra::query(&url, "affiliateIds")
                        .map(|v| v.replace("%2C", ","))
                        .as_deref(),
                    Some(ids),
                    "{url}"
                );
            }
        }
    }

    /// Stable balance's own conversions are priced with its affiliate alone,
    /// and a payment conversion with `breez_sdk` and the partner's.
    #[tokio::test]
    async fn a_conversion_is_priced_with_the_affiliates_of_its_purpose() {
        for (purpose, ids) in [
            (ConversionPurpose::AutoConversion, "breez_sdk_stable"),
            (
                ConversionPurpose::OngoingPayment {
                    payment_request: "spark1recipient".to_string(),
                },
                "breez_sdk,breez_p1",
            ),
        ] {
            let Fixture {
                converter, http, ..
            } = fixture_with_partner(None, false, 6, Some("p1")).await;
            let err = converter
                .convert(
                    Arc::new(EventEmitter::new(false)),
                    &options(ConversionType::FromBitcoin),
                    &purpose,
                    Some(&USDB.to_string()),
                    ConversionAmount::AmountIn(3_000),
                    None,
                    None,
                )
                .await
                .err();
            // The test wallet holds nothing, so the conversion stops before
            // its quote.
            assert!(
                matches!(
                    err,
                    Some(ConversionError::Sdk(SdkError::InsufficientFunds { .. }))
                ),
                "{purpose:?}: {err:?}"
            );
            let estimates: Vec<String> = http
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|url| url.contains("/v1/orchestration/estimate"))
                .cloned()
                .collect();
            assert!(!estimates.is_empty(), "{purpose:?}");
            for url in estimates {
                assert_eq!(
                    FakeOrchestra::query(&url, "affiliateIds")
                        .map(|v| v.replace("%2C", ","))
                        .as_deref(),
                    Some(ids),
                    "{url}"
                );
            }
        }
    }

    fn order(status: &str, delivery: Option<&str>, refund: Option<&str>) -> Value {
        json!({
            "id": "ord_1",
            "status": status,
            "quoteId": "q_1",
            "sourceAsset": "BTC",
            "sparkTxHash": delivery,
            "refundTxHash": refund,
            "totalFeeAmount": "12848",
            "createdAt": "2026-12-15T09:23:48.215Z",
            "updatedAt": "2026-12-15T09:23:54.127Z",
        })
    }

    fn options(conversion_type: ConversionType) -> ConversionOptions {
        ConversionOptions {
            conversion_type,
            max_slippage_bps: None,
            completion_timeout_secs: None,
        }
    }

    fn to_bitcoin(token: &str) -> ConversionType {
        ConversionType::ToBitcoin {
            from_token_identifier: token.to_string(),
        }
    }

    fn payment(id: &str, payment_type: PaymentType, invoice: Option<&str>) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type,
            status: PaymentStatus::Completed,
            amount: 2269,
            fees: 0,
            timestamp: now_secs(),
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: invoice.map(|invoice| SparkInvoicePaymentDetails {
                    description: None,
                    invoice: invoice.to_string(),
                }),
                htlc_details: None,
                conversion_info: None,
            }),
            conversion_details: None,
        }
    }

    /// Stores an in-flight sent leg whose record names `pool_id`.
    async fn store_sent_leg(storage: &Arc<dyn Storage>, pool_id: &str) {
        storage
            .apply_payment_update(payment(SENT, PaymentType::Send, None))
            .await
            .unwrap();
        storage
            .insert_payment_metadata(
                SENT.to_string(),
                PaymentMetadata {
                    conversion_info: Some(ConversionInfo::Amm {
                        pool_id: pool_id.to_string(),
                        conversion_id: "conversion".to_string(),
                        status: ConversionStatus::RefundNeeded,
                        fee: None,
                        purpose: Some(ConversionPurpose::AutoConversion),
                        amount_adjustment: None,
                        degradation: None,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    /// A sent leg this device does not track, as another device's or a
    /// restored wallet's is, nested under a receive.
    async fn store_untracked_leg(storage: &Arc<dyn Storage>, status: ConversionStatus, age: u64) {
        storage
            .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
            .await
            .unwrap();
        storage
            .apply_payment_update(Payment {
                timestamp: now_secs() - age,
                ..payment(SENT, PaymentType::Send, None)
            })
            .await
            .unwrap();
        storage
            .insert_payment_metadata(
                SENT.to_string(),
                PaymentMetadata {
                    parent_payment_id: Some(DELIVERY.to_string()),
                    conversion_info: Some(ConversionInfo::Amm {
                        pool_id: "orchestra:q_1".to_string(),
                        conversion_id: "conversion".to_string(),
                        status,
                        fee: None,
                        purpose: Some(ConversionPurpose::AutoConversion),
                        amount_adjustment: None,
                        degradation: None,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    /// Another device's pending leg is settled once the device that placed
    /// it has had time to, though this device never tracked it.
    #[tokio::test]
    async fn an_untracked_pending_leg_is_settled_after_the_grace() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("refunded", None, Some(REFUND))), false, 6).await;
        store_untracked_leg(
            &storage,
            ConversionStatus::Pending,
            STORED_LEG_GRACE_SECS + 1,
        )
        .await;
        storage
            .apply_payment_update(payment(REFUND, PaymentType::Receive, None))
            .await
            .unwrap();

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (1, 0, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Refunded)
        );
    }

    #[tokio::test]
    async fn an_untracked_pending_leg_within_the_grace_is_left_to_its_device() {
        let Fixture {
            converter,
            storage,
            http,
            ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        store_untracked_leg(&storage, ConversionStatus::Pending, 0).await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
        assert!(http.requests.lock().unwrap().is_empty());
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Pending)
        );
    }

    /// An untracked leg whose order never settles is given up after a day,
    /// so it does not stay pending on every device for good.
    #[tokio::test]
    async fn an_untracked_pending_leg_unsettled_after_a_day_needs_a_refund() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("processing", None, None)), false, 6).await;
        store_untracked_leg(
            &storage,
            ConversionStatus::Pending,
            IN_FLIGHT_ABANDONED_SECS + 1,
        )
        .await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::RefundNeeded)
        );
    }

    /// A refund needed for over a day is no longer asked about.
    #[tokio::test]
    async fn a_refund_needed_for_over_a_day_is_left_alone() {
        let Fixture {
            converter,
            storage,
            http,
            ..
        } = fixture(Some(order("failed", None, None)), false, 6).await;
        store_untracked_leg(
            &storage,
            ConversionStatus::RefundNeeded,
            IN_FLIGHT_ABANDONED_SECS + 1,
        )
        .await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 0));
        assert!(http.requests.lock().unwrap().is_empty());
    }

    /// A delivery carries its conversion's pending record too, and is never
    /// settled as a sent leg of its own, which would hide it from the list.
    #[tokio::test]
    async fn a_pending_delivery_is_not_settled_as_its_own_sent_leg() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        store_untracked_leg(
            &storage,
            ConversionStatus::Pending,
            STORED_LEG_GRACE_SECS + 1,
        )
        .await;
        storage
            .apply_payment_update(Payment {
                timestamp: now_secs() - STORED_LEG_GRACE_SECS - 1,
                ..payment(DELIVERY, PaymentType::Receive, None)
            })
            .await
            .unwrap();
        storage
            .insert_payment_metadata(
                DELIVERY.to_string(),
                PaymentMetadata {
                    conversion_info: Some(ConversionInfo::Amm {
                        pool_id: "orchestra:q_1".to_string(),
                        conversion_id: "conversion".to_string(),
                        status: ConversionStatus::Pending,
                        fee: None,
                        purpose: Some(ConversionPurpose::AutoConversion),
                        amount_adjustment: None,
                        degradation: None,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        let listed: Vec<String> = storage
            .list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(
            listed,
            vec![DELIVERY.to_string()],
            "the send nests under its delivery, which stays listed"
        );
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Completed)
        );
    }

    /// A deposit whose call failed, and that no order ever named, is dropped
    /// after a day with its delivery record.
    #[tokio::test]
    async fn a_deposit_never_funded_is_dropped_after_a_day() {
        let Fixture {
            converter, storage, ..
        } = fixture(None, false, 6).await;
        converter
            .track(InFlightConversion {
                quote_id: "q_1".to_string(),
                from_bitcoin: true,
                info: ConversionInfo::Amm {
                    pool_id: "orchestra:q_1".to_string(),
                    conversion_id: "conversion".to_string(),
                    status: ConversionStatus::Pending,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                },
                deposit_id: Some(SENT.to_string()),
                sent_payment_id: None,
                created_at: now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
            })
            .await
            .unwrap();

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!(report.failed, 0, "nothing to mark");
        assert!(converter.in_flight().await.unwrap().is_empty());
        assert!(storage.get_payment_by_id(SENT.to_string()).await.is_err());
    }

    async fn status_of(storage: &Arc<dyn Storage>, id: &str) -> Option<ConversionStatus> {
        let payment = storage.get_payment_by_id(id.to_string()).await.unwrap();
        crate::utils::conversions::extract_conversion_info(payment.details)
            .map(|info| info.status().clone())
    }

    #[tokio::test]
    async fn a_token_is_matched_by_its_decoded_identifier() {
        let Fixture { converter, .. } = fixture(None, false, 6).await;

        let from = converter
            .resolve_route(&ConversionType::FromBitcoin, Some(&USDB.to_string()))
            .await
            .unwrap();
        let to = converter
            .resolve_route(&to_bitcoin(USDB), None)
            .await
            .unwrap();

        assert_eq!(
            (from.source_asset.as_str(), from.destination_asset.as_str()),
            ("BTC", "USDB")
        );
        assert_eq!(
            (to.source_asset.as_str(), to.destination_asset.as_str()),
            ("USDB", "BTC")
        );
        assert!(converter.supports_token(USDB).await.unwrap());
    }

    #[tokio::test]
    async fn a_token_without_a_route_is_invalid_input() {
        let Fixture { converter, .. } = fixture(None, false, 6).await;

        let unrouted = converter.resolve_route(&to_bitcoin(OTHER), None).await;
        let malformed = converter
            .resolve_route(&to_bitcoin("not-a-token"), None)
            .await;

        let Err(ConversionError::Sdk(SdkError::InvalidInput(reason))) = unrouted else {
            panic!("expected invalid input, got {unrouted:?}");
        };
        assert!(reason.contains("Convertible tokens: USDB"), "{reason}");
        assert!(matches!(
            malformed,
            Err(ConversionError::Sdk(SdkError::InvalidInput(_)))
        ));
        assert!(!converter.supports_token(OTHER).await.unwrap());
        assert!(!converter.supports_token("not-a-token").await.unwrap());
    }

    #[tokio::test]
    async fn a_token_whose_decimals_disagree_is_unsupported() {
        let Fixture { converter, .. } = fixture(None, false, 8).await;

        assert!(!converter.supports_token(USDB).await.unwrap());
    }

    #[tokio::test]
    async fn a_route_outage_is_a_network_error_not_an_unsupported_token() {
        let Fixture { converter, .. } = fixture(None, true, 6).await;

        let result = converter.resolve_route(&to_bitcoin(USDB), None).await;

        assert!(
            matches!(result, Err(ConversionError::Sdk(SdkError::NetworkError(_)))),
            "{result:?}"
        );
        assert!(converter.supports_token(USDB).await.is_err());
    }

    #[tokio::test]
    async fn slippage_below_what_orchestra_fills_is_refused_before_quoting() {
        let Fixture {
            converter, http, ..
        } = fixture(None, false, 6).await;

        let result = converter
            .validate(
                Some(&ConversionOptions {
                    max_slippage_bps: Some(1),
                    ..options(ConversionType::FromBitcoin)
                }),
                &ConversionPurpose::SelfTransfer,
                Some(&USDB.to_string()),
                ConversionAmount::MinAmountOut(1_000_000),
            )
            .await;

        assert!(
            matches!(result, Err(ConversionError::Sdk(SdkError::InvalidInput(_)))),
            "{result:?}"
        );
        assert!(!http.requested("/v1/orchestration/estimate"));
    }

    #[tokio::test]
    async fn a_set_input_conversion_is_refused_on_slippage_before_estimating() {
        let Fixture {
            converter, http, ..
        } = fixture(None, false, 6).await;

        let err = converter
            .convert(
                Arc::new(EventEmitter::new(false)),
                &ConversionOptions {
                    max_slippage_bps: Some(1),
                    ..options(ConversionType::FromBitcoin)
                },
                &ConversionPurpose::SelfTransfer,
                Some(&USDB.to_string()),
                ConversionAmount::AmountIn(3_000),
                None,
                None,
            )
            .await
            .err();

        assert!(
            matches!(err, Some(ConversionError::Sdk(SdkError::InvalidInput(_)))),
            "{err:?}"
        );
        assert!(!http.requested("/v1/orchestration/estimate"));
    }

    #[test]
    fn an_input_within_the_slippage_of_the_approved_one_is_allowed() {
        // 1% slippage on 10_000 approved allows up to 10_100.
        assert!(check_amount_in_within_approved(10_000, 10_000, 100).is_ok());
        assert!(check_amount_in_within_approved(10_100, 10_000, 100).is_ok());
        assert!(check_amount_in_within_approved(5_000, 10_000, 100).is_ok());
    }

    #[test]
    fn an_input_above_the_approved_one_and_its_slippage_is_refused() {
        assert!(check_amount_in_within_approved(10_101, 10_000, 100).is_err());
        // The whole balance a raised minimum sweeps in.
        assert!(check_amount_in_within_approved(1_000_000, 10_000, 100).is_err());
        assert!(check_amount_in_within_approved(10_001, 10_000, 0).is_err());
    }

    #[test]
    fn an_approved_input_too_large_to_scale_is_its_own_ceiling() {
        assert!(check_amount_in_within_approved(u128::MAX, u128::MAX, 100).is_ok());
        assert!(check_amount_in_within_approved(u128::MAX, u128::MAX - 1, 100).is_err());
    }

    /// A required output is sized again at send from Orchestra's current
    /// rate, so its input is held to the one approved at prepare.
    #[tokio::test]
    async fn an_input_sized_past_the_approved_one_is_refused_before_quoting() {
        let Fixture {
            converter, http, ..
        } = fixture(None, false, 6).await;
        let options = options(ConversionType::FromBitcoin);
        let purpose = ConversionPurpose::OngoingPayment {
            payment_request: "spark1recipient".to_string(),
        };
        let usdb = USDB.to_string();
        let approved = converter
            .validate(
                Some(&options),
                &purpose,
                Some(&usdb),
                ConversionAmount::MinAmountOut(1_000_000),
            )
            .await
            .unwrap()
            .unwrap()
            .amount_in;
        let convert = |approved_amount_in| {
            converter.convert(
                Arc::new(EventEmitter::new(false)),
                &options,
                &purpose,
                Some(&usdb),
                ConversionAmount::MinAmountOut(1_000_000),
                Some(approved_amount_in),
                None,
            )
        };

        // Within the approved input, the conversion goes on to the balance
        // check, which the empty test wallet fails.
        let within = convert(approved).await.err();
        assert!(
            matches!(
                within,
                Some(ConversionError::Sdk(SdkError::InsufficientFunds { .. }))
            ),
            "{within:?}"
        );

        // Against half that, the input sized now is twice what was approved.
        let past = convert(approved / 2).await.err();
        assert!(
            matches!(
                &past,
                Some(ConversionError::Sdk(SdkError::InvalidInput(message)))
                    if message.contains("re-prepare")
            ),
            "{past:?}"
        );
        assert!(!http.requested("/v1/orchestration/quote"));
    }

    /// A token input raised to the minimum is refused when the balance can't
    /// cover it, rather than estimated past what the wallet holds.
    #[tokio::test]
    async fn a_token_input_raised_past_the_balance_is_below_the_minimum() {
        let Fixture { converter, .. } = fixture(None, false, 6).await;

        let result = converter
            .validate(
                Some(&options(to_bitcoin(USDB))),
                &ConversionPurpose::SelfTransfer,
                None,
                ConversionAmount::MinAmountOut(100),
            )
            .await;

        let Err(ConversionError::Sdk(
            error @ SdkError::ConversionAmountOutOfRange {
                too_small: true,
                bound_amount: Some(_),
                ..
            },
        )) = &result
        else {
            panic!("{result:?}");
        };
        assert!(
            error
                .to_string()
                .starts_with("Conversion amount is below the minimum"),
            "{error}"
        );
    }

    /// Orchestra rounds USDB output down to the cent, so an exact-out
    /// conversion is sized to still round to the request after slippage.
    #[tokio::test]
    async fn an_exact_out_conversion_covers_the_request_after_rounding() {
        let Fixture { converter, .. } = fixture(None, false, 6).await;

        let estimate = converter
            .validate(
                Some(&options(ConversionType::FromBitcoin)),
                &ConversionPurpose::SelfTransfer,
                Some(&USDB.to_string()),
                ConversionAmount::MinAmountOut(1_000_000),
            )
            .await
            .unwrap()
            .unwrap();

        assert!(estimate.amount_out >= 1_000_000, "{estimate:?}");
        assert_eq!(estimate.amount_out % 10_000, 0, "delivered in whole cents");
        // The unrounded output clears the request by the slippage tolerance.
        let gross = estimate.amount_in * RATE;
        let fees = (gross / 1000).max(10_000) + gross / 1000;
        assert!((gross - fees) * 9990 / 10_000 >= 1_000_000, "{estimate:?}");
    }

    /// A send reads an estimate at or under its amount in sats as one for an
    /// amount in tokens, and pays the difference from the sats already held.
    #[tokio::test]
    async fn a_rounding_fee_does_not_hide_an_estimate_under_the_request() {
        let Fixture {
            converter, http, ..
        } = fixture_with_balance(None, false, 6, None, 1_000_000_000).await;
        *http.sats_rounding_fee.lock().unwrap() = 60_000;

        let estimate = converter
            .validate(
                Some(&options(to_bitcoin(USDB))),
                &ConversionPurpose::SelfTransfer,
                None,
                ConversionAmount::MinAmountOut(100_000),
            )
            .await
            .unwrap()
            .unwrap();

        assert!(estimate.amount_out > 100_000, "{estimate:?}");
    }

    /// A quote 2 sats under the 5,038 its input was sized to delivers at
    /// least 5,030 against a 5,032 request. The input re-sized from the
    /// quote's rate clears the request at that rate.
    #[test]
    fn a_short_quote_is_resized_from_its_own_rate() {
        let keep_bps = 9_990;
        let target = min_out_target(5_032, 1, keep_bps);
        assert_eq!(worst_case_out(5_036, keep_bps, 1), 5_030);

        let resized = requote_input(2_269_022, 5_036, target, keep_bps)
            .unwrap()
            .unwrap();

        let out = scale_floor(resized, 5_036, 2_269_022);
        assert!(worst_case_out(out, keep_bps, 1) >= 5_032, "{resized}");
    }

    /// A quote even slightly under the target can lose a whole cent of USDB to
    /// the rounding. The re-sized input rounds to the request again.
    #[test]
    fn a_quote_a_cent_short_is_resized_to_round_to_the_request() {
        let keep_bps = 9_990;
        let target = min_out_target(1_000_000, 10_000, keep_bps);
        assert_eq!(worst_case_out(1_001_000, keep_bps, 10_000), 990_000);

        let resized = requote_input(2_252, 1_001_000, target, keep_bps)
            .unwrap()
            .unwrap();

        let out = scale_floor(resized, 1_001_000, 2_252);
        assert_eq!(
            worst_case_out(out, keep_bps, 10_000),
            1_000_000,
            "{resized}"
        );
    }

    /// Meeting the request at the rate of a quote that far under would cost
    /// more than the slippage tolerance over the input.
    #[test]
    fn a_quote_short_past_the_slippage_is_not_resized() {
        let keep_bps = 9_990;
        let target = min_out_target(5_032, 1, keep_bps);

        assert_eq!(
            requote_input(2_269_022, 5_020, target, keep_bps).unwrap(),
            None
        );
    }

    /// Prices a 1 USDB conversion from bitcoin and quotes it, every quote
    /// `shortfall` under its estimate. Returns the priced input, the input
    /// quoted and how many quotes were asked for.
    async fn quote_short_by(shortfall: u128) -> (u128, Result<u128, ConversionError>, usize) {
        let Fixture {
            converter, http, ..
        } = fixture(None, false, 6).await;
        *http.quote_shortfall.lock().unwrap() = shortfall;
        let options = options(ConversionType::FromBitcoin);
        let amount = ConversionAmount::MinAmountOut(1_000_000);
        let route = converter
            .resolve_route(&options.conversion_type, Some(&USDB.to_string()))
            .await
            .unwrap();
        let priced = converter
            .price(&route, &options, &amount, AffiliatePlan::Sdk)
            .await
            .unwrap();
        let priced_in = priced.amount_in;

        let quoted_in = converter
            .quote_conversion(
                &route,
                &options,
                &amount,
                priced,
                None,
                "spark1delivery",
                AffiliatePlan::Sdk,
            )
            .await
            .map(|(_, priced)| priced.amount_in);

        let quotes = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains("/v1/orchestration/quote"))
            .count();
        (priced_in, quoted_in, quotes)
    }

    #[tokio::test]
    async fn a_quote_that_meets_the_request_is_kept() {
        let (priced_in, quoted_in, quotes) = quote_short_by(0).await;

        assert_eq!(quoted_in.unwrap(), priced_in);
        assert_eq!(quotes, 1);
    }

    /// The re-sized input is checked against the balance before it is quoted,
    /// and the test wallet holds nothing.
    #[tokio::test]
    async fn a_short_quote_is_quoted_again_with_a_larger_input() {
        let (_, quoted_in, quotes) = quote_short_by(1_000).await;

        assert!(
            matches!(
                quoted_in,
                Err(ConversionError::Sdk(SdkError::InsufficientFunds { .. }))
            ),
            "{quoted_in:?}"
        );
        assert_eq!(quotes, 1);
    }

    /// Converts USDB to 5,032 sats for a wallet holding `balance`, with every
    /// quote 2 sats short and the input `approve` returns for the estimated one
    /// approved. Returns the approved input, why the conversion failed and how
    /// many quotes were asked for. One that gets as far as the deposit fails
    /// there, as its address is made up.
    async fn convert_quoted_short(
        balance: u128,
        approve: impl Fn(u128) -> u128,
    ) -> (u128, ConversionError, usize) {
        let Fixture {
            converter, http, ..
        } = fixture_with_balance(None, false, 6, None, balance).await;
        *http.quote_shortfall.lock().unwrap() = 2;
        let options = options(to_bitcoin(USDB));
        let purpose = ConversionPurpose::OngoingPayment {
            payment_request: "spark1recipient".to_string(),
        };
        let estimate = converter
            .validate(
                Some(&options),
                &purpose,
                None,
                ConversionAmount::MinAmountOut(5_032),
            )
            .await
            .unwrap()
            .unwrap();
        let approved = approve(estimate.amount_in);

        let result = converter
            .convert(
                Arc::new(EventEmitter::new(false)),
                &options,
                &purpose,
                None,
                ConversionAmount::MinAmountOut(5_032),
                Some(approved),
                None,
            )
            .await;

        let quotes = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains("/v1/orchestration/quote"))
            .count();
        (approved, result.err().unwrap(), quotes)
    }

    /// The re-sized input alone is within the approved one. It leaves less than
    /// the minimum behind, which raises it to the whole balance.
    #[tokio::test]
    async fn a_larger_input_raised_to_the_whole_balance_is_not_quoted_again() {
        let ample = 100_000_000;
        let (approved, err, quotes) = convert_quoted_short(ample, |estimated| estimated).await;
        assert!(
            matches!(&err, ConversionError::ConversionFailed(message)
                if message.starts_with("Deposit failed")),
            "{err:?}"
        );
        assert_eq!(quotes, 2);
        let min_from_amount = fixture(None, false, 6)
            .await
            .converter
            .fetch_limits(&FetchConversionLimitsRequest {
                conversion_type: to_bitcoin(USDB),
                token_identifier: None,
            })
            .await
            .unwrap()
            .min_from_amount
            .unwrap();

        let (_, err, quotes) =
            convert_quoted_short(approved + min_from_amount, |estimated| estimated).await;

        assert!(
            matches!(err, ConversionError::Sdk(SdkError::InvalidInput(_))),
            "{err:?}"
        );
        assert_eq!(quotes, 1);
    }

    /// With the price already at the approved limit, the first quote is allowed
    /// and the slightly larger input that makes up for it is not.
    #[tokio::test]
    async fn a_larger_input_just_past_the_limit_is_not_quoted_again() {
        let slippage_bps = u128::from(DEFAULT_CONVERSION_MAX_SLIPPAGE_BPS);
        let at_the_limit = |estimated: u128| (estimated * 10_000).div_ceil(10_000 + slippage_bps);

        let (_, err, quotes) = convert_quoted_short(100_000_000, at_the_limit).await;

        assert!(
            matches!(err, ConversionError::Sdk(SdkError::InvalidInput(_))),
            "{err:?}"
        );
        assert_eq!(quotes, 1);
    }

    #[tokio::test]
    async fn a_quote_short_past_the_slippage_is_not_quoted_again() {
        let (_, quoted_in, quotes) = quote_short_by(5_000).await;

        assert!(
            matches!(
                &quoted_in,
                Err(ConversionError::ConversionFailed(message))
                    if message.starts_with("The price moved")
            ),
            "{quoted_in:?}"
        );
        assert_eq!(quotes, 1);
    }

    /// Quotes 10 USDB to bitcoin as `amount`, every quote `shortfall` sats
    /// under its estimate. Returns the input quoted and how many quotes were
    /// asked for.
    async fn quote_exact_in_short_by(
        amount: impl FnOnce(u128) -> ConversionAmount,
        shortfall: u128,
    ) -> (Result<u128, ConversionError>, usize) {
        let Fixture {
            converter, http, ..
        } = fixture(None, false, 6).await;
        *http.quote_shortfall.lock().unwrap() = shortfall;
        let options = options(to_bitcoin(USDB));
        let floor = converter
            .validate(
                Some(&options),
                &ConversionPurpose::SelfTransfer,
                None,
                ConversionAmount::AmountIn(10_000_000),
            )
            .await
            .unwrap()
            .unwrap()
            .amount_out;
        assert_eq!(floor, 22_403);
        let amount = amount(floor);
        let route = converter
            .resolve_route(&options.conversion_type, None)
            .await
            .unwrap();
        let priced = converter
            .price(&route, &options, &amount, AffiliatePlan::Sdk)
            .await
            .unwrap();

        let quoted_in = converter
            .quote_conversion(
                &route,
                &options,
                &amount,
                priced,
                None,
                "spark1delivery",
                AffiliatePlan::Sdk,
            )
            .await
            .map(|(_, priced)| priced.amount_in);

        let quotes = http
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains("/v1/orchestration/quote"))
            .count();
        (quoted_in, quotes)
    }

    /// 10 USDB estimates 22426 sats and the floor from `validate` is 22403
    /// (net of slippage), so a quote 23 under its estimate still expects the floor.
    #[tokio::test]
    async fn an_exact_in_quote_expected_to_meet_its_floor_is_kept() {
        let (quoted_in, quotes) = quote_exact_in_short_by(
            |floor| ConversionAmount::AmountInWithMinOut {
                amount_in: 10_000_000,
                min_amount_out: floor,
            },
            23,
        )
        .await;

        assert_eq!(quoted_in.unwrap(), 10_000_000);
        assert_eq!(quotes, 1);
    }

    #[tokio::test]
    async fn an_exact_in_quote_expected_under_its_floor_is_refused() {
        let (quoted_in, quotes) = quote_exact_in_short_by(
            |floor| ConversionAmount::AmountInWithMinOut {
                amount_in: 10_000_000,
                min_amount_out: floor,
            },
            24,
        )
        .await;

        assert!(
            matches!(
                &quoted_in,
                Err(ConversionError::ConversionFailed(message))
                    if message.starts_with("The price moved")
            ),
            "{quoted_in:?}"
        );
        assert_eq!(quotes, 1);
    }

    #[tokio::test]
    async fn an_exact_in_without_a_floor_takes_a_short_quote() {
        let (quoted_in, quotes) =
            quote_exact_in_short_by(|_| ConversionAmount::AmountIn(10_000_000), 1_000).await;

        assert_eq!(quoted_in.unwrap(), 10_000_000);
        assert_eq!(quotes, 1);
    }

    #[tokio::test]
    async fn an_exact_in_estimate_is_less_slippage_with_the_fee_in_input_units() {
        let Fixture { converter, .. } = fixture(None, false, 6).await;

        let estimate = converter
            .validate(
                Some(&options(to_bitcoin(USDB))),
                &ConversionPurpose::SelfTransfer,
                None,
                ConversionAmount::AmountIn(10_000_000),
            )
            .await
            .unwrap()
            .unwrap();

        let net_sats = (10_000_000 - 20_000) / RATE;
        assert_eq!(estimate.amount_in, 10_000_000);
        assert_eq!(estimate.amount_out, net_sats * 9990 / 10_000);
        assert_eq!(estimate.fee, 20_000, "a token input's fee is in the token");
    }

    #[tokio::test]
    async fn limits_come_from_the_route_with_a_margin() {
        let Fixture { converter, .. } = fixture(None, false, 6).await;

        let from_bitcoin = converter
            .fetch_limits(&FetchConversionLimitsRequest {
                conversion_type: ConversionType::FromBitcoin,
                token_identifier: Some(USDB.to_string()),
            })
            .await
            .unwrap();
        let to_bitcoin = converter
            .fetch_limits(&FetchConversionLimitsRequest {
                conversion_type: to_bitcoin(USDB),
                token_identifier: None,
            })
            .await
            .unwrap();

        // USD 0.80 plus 2%, in USDB and in sats at the probe's gross rate.
        assert_eq!(from_bitcoin.min_to_amount, Some(816_000));
        assert_eq!(
            from_bitcoin.min_from_amount,
            Some(816_000_u128.div_ceil(RATE))
        );
        assert_eq!(to_bitcoin.min_from_amount, Some(816_000));
        assert!(
            to_bitcoin
                .min_to_amount
                .is_some_and(|sats| sats < 816_000 / RATE)
        );
    }

    #[tokio::test]
    async fn a_completed_order_completes_both_legs() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        store_sent_leg(&storage, "orchestra:q_1").await;
        storage
            .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
            .await
            .unwrap();

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Completed)
        );
        assert_eq!(
            status_of(&storage, DELIVERY).await,
            Some(ConversionStatus::Completed)
        );
        let delivery = storage
            .get_payment_by_id(DELIVERY.to_string())
            .await
            .unwrap();
        let Some(ConversionInfo::Amm { fee, pool_id, .. }) =
            crate::utils::conversions::extract_conversion_info(delivery.details)
        else {
            panic!("the delivery carries the conversion");
        };
        assert_eq!(pool_id, "orchestra:q_1");
        assert_eq!(fee, Some(12_848), "a BTC input's fee sits on the token leg");
    }

    #[tokio::test]
    async fn a_refunded_order_nests_the_sent_leg_under_its_refund() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("refunded", None, Some(REFUND))), false, 6).await;
        store_sent_leg(&storage, "orchestra:q_1").await;
        storage
            .apply_payment_update(payment(REFUND, PaymentType::Receive, None))
            .await
            .unwrap();

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (1, 0, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Refunded)
        );
        assert_eq!(
            status_of(&storage, REFUND).await,
            Some(ConversionStatus::Refunded)
        );
        let listed: Vec<String> = storage
            .list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(
            listed,
            vec![REFUND.to_string()],
            "the send nests under its refund"
        );
    }

    #[tokio::test]
    async fn an_order_in_flight_or_failed_is_left_for_the_next_pass() {
        for (status, expected) in [("swapping", (0, 1, 0)), ("failed", (0, 0, 1))] {
            let Fixture {
                converter, storage, ..
            } = fixture(Some(order(status, None, None)), false, 6).await;
            store_sent_leg(&storage, "orchestra:q_1").await;

            let report = converter
                .refund_local_pending(&EventEmitter::new(false))
                .await
                .unwrap();

            assert_eq!(
                (report.refunded, report.skipped, report.failed),
                expected,
                "{status}"
            );
            assert_eq!(
                status_of(&storage, SENT).await,
                Some(ConversionStatus::RefundNeeded),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn an_amm_conversion_from_before_orchestra_is_skipped_without_a_request() {
        let Fixture {
            converter,
            storage,
            http,
            ..
        } = fixture(None, false, 6).await;
        store_sent_leg(
            &storage,
            "037579aee81891fc3a28cbe7b13e565031d46248b420fb39dcb308598f472b4513",
        )
        .await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 0));
        assert!(http.requests.lock().unwrap().is_empty());
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::RefundNeeded)
        );
    }

    /// Stores a sent leg as the converter leaves it while its order runs, and
    /// tracks it the way `convert` does.
    async fn store_in_flight_leg(
        converter: &OrchestraTokenConverter,
        storage: &Arc<dyn Storage>,
        created_at: u64,
        deposited: bool,
    ) {
        let info = ConversionInfo::Amm {
            pool_id: "orchestra:q_1".to_string(),
            conversion_id: "conversion".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: Some(ConversionPurpose::AutoConversion),
            amount_adjustment: None,
            degradation: None,
        };
        if deposited {
            storage
                .apply_payment_update(payment(SENT, PaymentType::Send, None))
                .await
                .unwrap();
            storage
                .insert_payment_metadata(
                    SENT.to_string(),
                    PaymentMetadata {
                        conversion_info: Some(info.clone()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        converter
            .track(InFlightConversion {
                quote_id: "q_1".to_string(),
                from_bitcoin: true,
                info,
                deposit_id: deposited.then(|| SENT.to_string()),
                sent_payment_id: deposited.then(|| SENT.to_string()),
                created_at,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_conversion_in_flight_is_pending_and_left_tracked() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("swapping", None, None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Pending)
        );
        assert_eq!(converter.in_flight().await.unwrap().len(), 1);
        let refund_needed = storage
            .list_payments(StorageListPaymentsRequest {
                payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Spark {
                    htlc_status: None,
                    conversion_filter: Some(ConversionFilter::AmmRefundNeeded),
                }]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            refund_needed.is_empty(),
            "an order in flight needs no refund"
        );
    }

    #[tokio::test]
    async fn a_tracked_conversion_is_settled_and_untracked() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;
        storage
            .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
            .await
            .unwrap();

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Completed)
        );
        assert_eq!(
            status_of(&storage, DELIVERY).await,
            Some(ConversionStatus::Completed)
        );
        assert!(converter.in_flight().await.unwrap().is_empty());
        let listed: Vec<String> = storage
            .list_payments(StorageListPaymentsRequest::default())
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(
            listed,
            vec![DELIVERY.to_string()],
            "the send nests under its delivery"
        );
    }

    #[tokio::test]
    async fn a_conversion_found_by_lookup_is_untracked() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;
        storage
            .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
            .await
            .unwrap();

        let found = converter
            .find_completed_conversion(&SENT.parse().unwrap(), &ConversionPurpose::AutoConversion)
            .await
            .unwrap();

        assert_eq!(
            found.map(|r| r.received_payment_id),
            Some(DELIVERY.to_string())
        );
        assert!(converter.in_flight().await.unwrap().is_empty());
    }

    #[test]
    fn a_deposit_is_matched_to_its_quote_by_receiver() {
        let key = |byte: u8| {
            let secp = bitcoin::secp256k1::Secp256k1::new();
            let secret = bitcoin::secp256k1::SecretKey::from_slice(&[byte; 32]).unwrap();
            PublicKey::from_secret_key(&secp, &secret)
        };
        let address = SparkAddress::new(key(1), spark_wallet::Network::Mainnet, None)
            .to_address_string()
            .unwrap();

        assert!(paid_to(&key(1), &address));
        assert!(!paid_to(&key(2), &address), "another quote's deposit");
    }

    #[tokio::test]
    async fn an_expired_order_with_a_deposit_needs_a_refund() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("expired", None, None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::RefundNeeded)
        );
        assert_eq!(
            converter.in_flight().await.unwrap().len(),
            1,
            "kept for a late refund"
        );
    }

    /// An order that never settles is given up after a day, its deposit
    /// marked as needing a refund, rather than asked about forever.
    #[tokio::test]
    async fn an_order_unsettled_after_a_day_is_given_up() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("unfulfilled", None, None)), false, 6).await;
        store_in_flight_leg(
            &converter,
            &storage,
            now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
            true,
        )
        .await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::RefundNeeded)
        );
        assert!(converter.in_flight().await.unwrap().is_empty());
    }

    /// An order that completed without naming its delivery is given up after
    /// a day, its sent leg completed, rather than asked about forever. The
    /// delivery's cached record stays, to tag a late delivery.
    #[tokio::test]
    async fn a_completed_order_naming_no_delivery_is_given_up_after_a_day() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", None, None)), false, 6).await;
        converter
            .cache_pending_delivery(
                "q_1",
                "invoice-1",
                ConversionInfo::Amm {
                    pool_id: "orchestra:q_1".to_string(),
                    conversion_id: "conversion".to_string(),
                    status: ConversionStatus::Pending,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                },
            )
            .await
            .unwrap();
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;

        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert_eq!(
            converter.in_flight().await.unwrap().len(),
            1,
            "kept within the day"
        );

        store_in_flight_leg(
            &converter,
            &storage,
            now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
            true,
        )
        .await;
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert!(converter.in_flight().await.unwrap().is_empty());
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Completed)
        );
        assert!(
            ObjectCacheRepository::new(Arc::clone(&storage))
                .fetch_conversion_delivery_metadata("invoice-1")
                .await
                .unwrap()
                .is_some()
        );
    }

    /// The same cutoff applies to a leg this device does not track.
    #[tokio::test]
    async fn an_untracked_leg_whose_order_names_no_delivery_is_completed_after_a_day() {
        let Fixture {
            converter,
            storage,
            http,
            ..
        } = fixture(Some(order("completed", None, None)), false, 6).await;
        store_untracked_leg(
            &storage,
            ConversionStatus::Pending,
            IN_FLIGHT_ABANDONED_SECS + 1,
        )
        .await;

        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Completed)
        );

        http.requests.lock().unwrap().clear();
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert!(
            http.requests.lock().unwrap().is_empty(),
            "no longer asked about"
        );
    }

    /// A failed order found by lookup stays tracked, like one found by a
    /// pass, so a refund Orchestra makes later is still recorded.
    #[tokio::test]
    async fn a_failed_order_found_by_lookup_stays_tracked() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("failed", None, None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;

        let found = converter
            .find_completed_conversion(&SENT.parse().unwrap(), &ConversionPurpose::AutoConversion)
            .await
            .unwrap();

        assert!(found.is_none());
        assert_eq!(converter.in_flight().await.unwrap().len(), 1);
    }

    /// A conversion a live call is still finishing is left to that call.
    #[tokio::test]
    async fn a_conversion_held_by_a_live_call_is_left_to_it() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;

        let held = converter.hold("q_1");
        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 1, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Pending)
        );
        assert_eq!(converter.in_flight().await.unwrap().len(), 1);

        drop(held);
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert!(
            converter.in_flight().await.unwrap().is_empty(),
            "released to the refunder"
        );
    }

    struct Recorder(Arc<std::sync::Mutex<Vec<crate::SdkEvent>>>);

    #[macros::async_trait]
    impl crate::EventListener for Recorder {
        async fn on_event(&self, event: crate::SdkEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    #[tokio::test]
    async fn a_self_transfer_finished_in_the_background_is_announced() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        let info = ConversionInfo::Amm {
            pool_id: "orchestra:q_1".to_string(),
            conversion_id: "conversion".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: Some(ConversionPurpose::SelfTransfer),
            amount_adjustment: None,
            degradation: None,
        };
        storage
            .apply_payment_update(payment(SENT, PaymentType::Send, None))
            .await
            .unwrap();
        storage
            .insert_payment_metadata(
                SENT.to_string(),
                PaymentMetadata {
                    conversion_info: Some(info.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        storage
            .apply_payment_update(payment(DELIVERY, PaymentType::Receive, None))
            .await
            .unwrap();
        converter
            .track(InFlightConversion {
                quote_id: "q_1".to_string(),
                from_bitcoin: true,
                info,
                deposit_id: Some(SENT.to_string()),
                sent_payment_id: Some(SENT.to_string()),
                created_at: now_secs(),
            })
            .await
            .unwrap();
        let emitter = EventEmitter::new(false);
        emitter
            .add_middleware(Box::new(super::super::TokenConversionMiddleware))
            .await;
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        emitter
            .add_external_listener(Box::new(Recorder(Arc::clone(&events))))
            .await;

        converter.refund_local_pending(&emitter).await.unwrap();

        let announced = events.lock().unwrap().iter().any(|event| {
            matches!(
                event,
                crate::SdkEvent::PaymentMetadataUpdated { payment } if payment.id == DELIVERY
            )
        });
        assert!(announced, "the received leg reaches listeners");
    }

    #[tokio::test]
    async fn a_failed_order_marks_its_sent_leg_refund_needed() {
        let Fixture {
            converter, storage, ..
        } = fixture(Some(order("failed", None, None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (0, 0, 1));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::RefundNeeded)
        );
        assert_eq!(
            converter.in_flight().await.unwrap().len(),
            1,
            "kept for a late refund"
        );

        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert_eq!(
            (report.refunded, report.skipped, report.failed),
            (0, 0, 1),
            "settled once a pass"
        );

        store_in_flight_leg(
            &converter,
            &storage,
            now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
            true,
        )
        .await;
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert!(converter.in_flight().await.unwrap().is_empty());
    }

    /// A tracked conversion whose sent leg was not recorded is tracked with
    /// it once a pass finds it stored, and not before.
    #[tokio::test]
    async fn a_sent_leg_found_by_a_pass_is_tracked_once_stored() {
        for stored in [true, false] {
            let Fixture {
                converter, storage, ..
            } = fixture(Some(order("failed", None, None)), false, 6).await;
            store_in_flight_leg(&converter, &storage, now_secs(), stored).await;
            converter
                .track(InFlightConversion {
                    deposit_id: Some(SENT.to_string()),
                    sent_payment_id: None,
                    ..converter.in_flight().await.unwrap().remove(0)
                })
                .await
                .unwrap();

            converter
                .refund_local_pending(&EventEmitter::new(false))
                .await
                .unwrap();

            let tracked = converter.in_flight().await.unwrap();
            assert_eq!(tracked.len(), 1, "kept for a late refund");
            assert_eq!(
                tracked[0].sent_payment_id.as_deref(),
                stored.then_some(SENT),
                "stored: {stored}"
            );
        }
    }

    /// A failed per-receive conversion nests its sent leg under the receive,
    /// where the scan of top-level payments can't see it, so a refund
    /// Orchestra makes later is found through the tracked list.
    #[tokio::test]
    async fn a_nested_failed_conversion_refunded_later_is_recorded() {
        let Fixture {
            converter,
            storage,
            http,
            ..
        } = fixture(Some(order("failed", None, None)), false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), true).await;
        storage
            .insert_payment_metadata(
                SENT.to_string(),
                PaymentMetadata {
                    parent_payment_id: Some(DELIVERY.to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        *http.order.lock().unwrap() = Some(order("refunded", None, Some(REFUND)));
        storage
            .apply_payment_update(payment(REFUND, PaymentType::Receive, None))
            .await
            .unwrap();
        let report = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();

        assert_eq!((report.refunded, report.skipped, report.failed), (1, 0, 0));
        assert_eq!(
            status_of(&storage, SENT).await,
            Some(ConversionStatus::Refunded)
        );
        assert!(converter.in_flight().await.unwrap().is_empty());
    }

    /// A pending delivery record that could not be read or dropped does not
    /// hold the conversion up, and never replaces the final record when the
    /// delivery is synced again.
    #[tokio::test]
    async fn a_delivery_record_not_dropped_never_replaces_the_final_one() {
        let breaks = [
            (
                "UPDATE settings SET value = CAST(value AS BLOB) WHERE key = 'conversion_delivery_invoice-q_1'",
                "UPDATE settings SET value = CAST(value AS TEXT) WHERE key = 'conversion_delivery_invoice-q_1'",
            ),
            (
                "CREATE TRIGGER keep_record BEFORE DELETE ON settings \
                 WHEN old.key LIKE 'conversion_delivery_metadata-%' \
                 BEGIN SELECT RAISE(ABORT, 'kept'); END",
                "DROP TRIGGER keep_record",
            ),
        ];
        for (break_sql, restore_sql) in breaks {
            let Fixture {
                converter,
                storage,
                dir,
                ..
            } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
            converter
                .cache_pending_delivery(
                    "q_1",
                    "invoice-1",
                    ConversionInfo::Amm {
                        pool_id: "orchestra:q_1".to_string(),
                        conversion_id: "conversion".to_string(),
                        status: ConversionStatus::Pending,
                        fee: None,
                        purpose: Some(ConversionPurpose::AutoConversion),
                        amount_adjustment: None,
                        degradation: None,
                    },
                )
                .await
                .unwrap();
            store_in_flight_leg(&converter, &storage, now_secs(), true).await;
            let delivery = payment(DELIVERY, PaymentType::Receive, Some("invoice-1"));
            storage
                .apply_payment_update(delivery.clone())
                .await
                .unwrap();
            let db = rusqlite::Connection::open(dir.join("storage.sql")).unwrap();
            db.execute(break_sql, []).unwrap();

            let resumed = converter
                .convert(
                    Arc::new(EventEmitter::new(false)),
                    &options(ConversionType::FromBitcoin),
                    &ConversionPurpose::AutoConversion,
                    Some(&USDB.to_string()),
                    ConversionAmount::AmountIn(2269),
                    None,
                    Some(SENT.parse().unwrap()),
                )
                .await
                .unwrap_or_else(|e| panic!("{break_sql}: {e}"));

            assert_eq!(resumed.received_payment_id, DELIVERY, "{break_sql}");
            assert!(converter.in_flight().await.unwrap().is_empty());
            assert_eq!(
                status_of(&storage, SENT).await,
                Some(ConversionStatus::Completed)
            );

            db.execute(restore_sql, []).unwrap();
            assert!(
                !apply_cached_delivery_metadata(&storage, &delivery)
                    .await
                    .unwrap(),
                "{break_sql}"
            );
            assert_eq!(
                status_of(&storage, DELIVERY).await,
                Some(ConversionStatus::Completed),
                "{break_sql}"
            );
            assert!(
                ObjectCacheRepository::new(Arc::clone(&storage))
                    .fetch_conversion_delivery_metadata("invoice-1")
                    .await
                    .unwrap()
                    .is_none(),
                "{break_sql}"
            );
        }
    }

    /// A failed read of the tracked list fails tracking, rather than saving
    /// a list holding only the new entry.
    #[tokio::test]
    async fn a_failed_read_of_the_in_flight_list_fails_tracking() {
        let Fixture {
            converter,
            storage,
            dir,
            ..
        } = fixture(None, false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), false).await;
        // A blob where text is expected fails the read, and only the read.
        let db = rusqlite::Connection::open(dir.join("storage.sql")).unwrap();
        let set_type = |sql_type: &str| {
            db.execute(
                &format!(
                    "UPDATE settings SET value = CAST(value AS {sql_type}) WHERE key = 'conversions_in_flight'"
                ),
                [],
            )
            .unwrap();
        };
        set_type("BLOB");

        let tracked = converter
            .track(InFlightConversion {
                quote_id: "q_2".to_string(),
                from_bitcoin: true,
                info: ConversionInfo::Amm {
                    pool_id: "orchestra:q_2".to_string(),
                    conversion_id: "conversion".to_string(),
                    status: ConversionStatus::Pending,
                    fee: None,
                    purpose: Some(ConversionPurpose::AutoConversion),
                    amount_adjustment: None,
                    degradation: None,
                },
                deposit_id: None,
                sent_payment_id: None,
                created_at: now_secs(),
            })
            .await;
        let pass = converter
            .refund_local_pending(&EventEmitter::new(false))
            .await;

        set_type("TEXT");
        assert!(tracked.is_err());
        assert!(pass.is_err());
        let kept: Vec<String> = converter
            .in_flight()
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.quote_id)
            .collect();
        assert_eq!(kept, vec!["q_1".to_string()]);
    }

    #[tokio::test]
    async fn a_quote_never_funded_is_dropped_after_a_day() {
        let Fixture {
            converter, storage, ..
        } = fixture(None, false, 6).await;
        store_in_flight_leg(&converter, &storage, now_secs(), false).await;

        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert_eq!(
            converter.in_flight().await.unwrap().len(),
            1,
            "kept within the day"
        );

        store_in_flight_leg(
            &converter,
            &storage,
            now_secs() - IN_FLIGHT_ABANDONED_SECS - 1,
            false,
        )
        .await;
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert!(converter.in_flight().await.unwrap().is_empty());
    }

    /// A delivery's lock holds back only that delivery: another one, or a
    /// payment with no cached record, is applied without waiting.
    #[tokio::test]
    async fn a_held_delivery_lock_holds_back_no_other_payment() {
        let Fixture {
            converter, storage, ..
        } = fixture(None, false, 6).await;
        let pending = ConversionInfo::Amm {
            pool_id: "orchestra:q_2".to_string(),
            conversion_id: "conversion".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: Some(ConversionPurpose::AutoConversion),
            amount_adjustment: None,
            degradation: None,
        };
        converter
            .cache_pending_delivery("q_2", "other-invoice", pending)
            .await
            .unwrap();
        let other = payment(DELIVERY, PaymentType::Receive, Some("other-invoice"));
        storage.apply_payment_update(other.clone()).await.unwrap();
        let uncached = payment(REFUND, PaymentType::Receive, Some("uncached-invoice"));

        let held = lock_delivery("held-invoice").await;
        let applied = tokio::time::timeout(Duration::from_secs(5), async {
            (
                apply_cached_delivery_metadata(&storage, &other)
                    .await
                    .unwrap(),
                apply_cached_delivery_metadata(&storage, &uncached)
                    .await
                    .unwrap(),
            )
        })
        .await
        .expect("waited on another delivery's lock");
        drop(held);

        assert_eq!(applied, (true, false));
    }

    /// The pending record cached under the recipient invoice tags a delivery
    /// that arrives first, and stops applying once the order has settled.
    #[tokio::test]
    async fn the_recipient_invoice_tags_the_delivery_until_the_order_settles() {
        let Fixture {
            converter,
            storage,
            http,
            ..
        } = fixture(Some(order("completed", Some(DELIVERY), None)), false, 6).await;
        let pending = ConversionInfo::Amm {
            pool_id: "orchestra:q_1".to_string(),
            conversion_id: "conversion".to_string(),
            status: ConversionStatus::Pending,
            fee: None,
            purpose: Some(ConversionPurpose::AutoConversion),
            amount_adjustment: None,
            degradation: None,
        };
        converter
            .cache_pending_delivery("q_1", "invoice-1", pending.clone())
            .await
            .unwrap();
        let delivery = payment(DELIVERY, PaymentType::Receive, Some("invoice-1"));
        storage
            .apply_payment_update(delivery.clone())
            .await
            .unwrap();

        assert!(
            apply_cached_delivery_metadata(&storage, &delivery)
                .await
                .unwrap()
        );
        let stored = storage
            .get_payment_by_id(DELIVERY.to_string())
            .await
            .unwrap();
        assert!(
            stored.is_conversion_child(),
            "tagged before its first event"
        );

        // A second delivery to the same invoice after the order settled.
        converter
            .cache_pending_delivery("q_1", "invoice-1", pending)
            .await
            .unwrap();
        store_sent_leg(&storage, "orchestra:q_1").await;
        converter
            .refund_local_pending(&EventEmitter::new(false))
            .await
            .unwrap();
        assert!(http.requested("/v1/orchestration/submit"));
        assert!(
            !apply_cached_delivery_metadata(&storage, &delivery)
                .await
                .unwrap()
        );
        assert_eq!(
            status_of(&storage, DELIVERY).await,
            Some(ConversionStatus::Completed)
        );
    }
}
