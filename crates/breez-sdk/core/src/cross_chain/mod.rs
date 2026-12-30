//! Cross-chain payment providers.
//!
//! The [`CrossChainService`] trait abstracts route discovery, quoting, and
//! sending. Each provider module (e.g. `orchestra`) implements it.

mod cached_fiat;
mod orchestra;

pub(crate) use cached_fiat::{CachedFiatService, DEFAULT_FIAT_CACHE_TTL};
pub(crate) use orchestra::{
    AffiliatePlan, BreezServerOrchestraConfigResolver, DepositDestination, LIGHTNING_RECHECK_SECS,
    OrchestraQuoter, OrchestraService, delivery_method_from_wire, delivery_method_to_wire,
    parse_rfc3339_to_unix_seconds, to_route_limits,
};

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use breez_sdk_common::fiat::FiatService;
use serde::{Deserialize, Serialize};
use spark_wallet::TransferId;

use crate::{
    ConversionInfo, CrossChainAddressDetails, CrossChainAmount, PaymentDetails, error::SdkError,
    utils::conversions::extract_conversion_info,
};

/// SDK-level bounds for cross-chain slippage.
pub(crate) const MIN_CROSS_CHAIN_SLIPPAGE_BPS: u32 = 10;
pub(crate) const MAX_CROSS_CHAIN_SLIPPAGE_BPS: u32 = 500;
/// Used when neither the request nor [`crate::Config::default_slippage_bps`]
/// supplies a value.
pub(crate) const DEFAULT_CROSS_CHAIN_SLIPPAGE_BPS: u32 = 100;

/// Bounds for the target-overpay pad applied to the user's destination amount
/// on `FeesExcluded` conversion sends. `0` opts out. `500` caps at 5% (matches
/// the slippage upper bound).
pub(crate) const MIN_TARGET_OVERPAY_BPS: u32 = 0;
pub(crate) const MAX_TARGET_OVERPAY_BPS: u32 = 500;
/// Default pad applied when neither the request nor
/// [`crate::CrossChainConfig::default_target_overpay_bps`] specifies one.
/// Calibrated to the observed Orchestra delivery drift. Tune per provider
/// as real-world data accrues.
pub(crate) const DEFAULT_TARGET_OVERPAY_BPS: u32 = 15;
/// Tickers treated as $1-pegged for par-value rescaling. Adding a non-USD
/// ticker would silently misreport `fee_amount` for routes using it.
const USD_STABLE_ASSETS: &[&str] = &["USDB", "USDC", "USDT", "USDT0"];

/// Each provider's background monitor interval.
pub(crate) const MONITOR_INTERVAL: Duration = Duration::from_secs(30);

/// Serializes the conversion writes onto an inbound cross-chain receive. The
/// invoice match writes a Pending conversion when the payment is seen. The
/// provider monitor closes the receive row in the same critical section as
/// its own write: the Completed conversion, or the failed payment of an order
/// that failed or was refunded. A match racing the monitor would otherwise
/// put Pending back for good, or reopen the closed row.
static RECEIVE_CONVERSION_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Links an inbound payment to the cross-chain receive whose Spark invoice it
/// fulfilled, writing a Pending conversion onto it. Returns whether it did.
/// Runs before the payment's status event so the event already carries the
/// conversion. A payment that already carries one is left alone.
pub(crate) async fn attach_receive_metadata_for_payment(
    storage: &Arc<dyn crate::Storage>,
    payment: &crate::Payment,
) -> Result<bool, SdkError> {
    if payment.payment_type != crate::PaymentType::Receive {
        return Ok(false);
    }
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

    let _serialized = RECEIVE_CONVERSION_WRITES.lock().await;
    let already_attached = storage
        .get_payment_by_id(payment.id.clone())
        .await
        .is_ok_and(|stored| extract_conversion_info(stored.details).is_some());
    if already_attached {
        return Ok(false);
    }
    let Some(conversion_info) = orchestra::link_receive_for_invoice(storage, invoice).await? else {
        return Ok(false);
    };
    storage
        .insert_payment_metadata(
            payment.id.clone(),
            crate::PaymentMetadata {
                conversion_info: Some(conversion_info),
                ..Default::default()
            },
        )
        .await?;
    Ok(true)
}

/// Records what a synced cross-chain swap row implies locally: a receive that
/// closed failed or refunded becomes a failed payment, which `emit`
/// announces.
pub(crate) async fn apply_synced_swap(
    storage: &Arc<dyn crate::Storage>,
    event_emitter: &crate::EventEmitter,
    swap: &crate::persist::StoredCrossChainSwap,
    emit: bool,
) -> Result<(), SdkError> {
    if swap.provider == orchestra::storage_adapter::PROVIDER_TAG_ORCHESTRA {
        orchestra::record_synced_failed_receive(storage, event_emitter, swap, emit).await?;
    }
    Ok(())
}

/// Attaches a cross-chain [`ConversionInfo`] to a freshly-converted
/// [`Payment`]. The payment's top-level `status` is left as-is: it reflects
/// the local Spark/Token/Lightning leg's settlement, while the cross-chain
/// pending state lives inside `conversion_info.status`.
pub(crate) fn payment_with_conversion_info(
    mut payment: crate::Payment,
    conversion_info: Option<ConversionInfo>,
) -> crate::Payment {
    payment.details = match payment.details {
        Some(PaymentDetails::Spark {
            invoice_details,
            htlc_details,
            ..
        }) => Some(PaymentDetails::Spark {
            invoice_details,
            htlc_details,
            conversion_info,
        }),
        Some(PaymentDetails::Token {
            metadata,
            tx_hash,
            tx_type,
            invoice_details,
            ..
        }) => Some(PaymentDetails::Token {
            metadata,
            tx_hash,
            tx_type,
            invoice_details,
            conversion_info,
        }),
        Some(PaymentDetails::Lightning {
            description,
            invoice,
            destination_pubkey,
            htlc_details,
            lnurl_pay_info,
            lnurl_withdraw_info,
            lnurl_receive_metadata,
            ..
        }) => Some(PaymentDetails::Lightning {
            description,
            invoice,
            destination_pubkey,
            htlc_details,
            lnurl_pay_info,
            lnurl_withdraw_info,
            lnurl_receive_metadata,
            conversion_info,
        }),
        other => other,
    };
    payment
}

/// Resolves the BTC-leg [`TransferId`] for a cross-chain send. A
/// caller-supplied `idempotency_key` from [`crate::SendPaymentRequest`]
/// wins so the top-level `get_payment_by_id(idempotency_key)` lookup in
/// `orchestrate_send` can short-circuit retries; otherwise we derive a
/// `UUIDv5` from `fallback_seed` (the provider's quote/swap id) so that
/// re-sending the same prepared shape still hits Spark's protocol-level
/// dedup. Mirrors the stable-balance per-receive convention. Token-source
/// sends ignore the return value: [`spark_wallet::transfer_tokens`] has
/// no idempotency hook.
pub(crate) fn derive_btc_leg_transfer_id(
    idempotency_key: Option<&str>,
    fallback_seed: &str,
) -> Result<TransferId, SdkError> {
    match idempotency_key {
        Some(key) => TransferId::from_str(key).map_err(SdkError::Generic),
        None => Ok(TransferId::from_name(fallback_seed)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CrossChainProvider {
    Orchestra,
    /// Not operational: no routes are currently offered under this provider.
    Boltz,
}

impl std::fmt::Display for CrossChainProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Orchestra => f.write_str("Orchestra"),
            Self::Boltz => f.write_str("Boltz"),
        }
    }
}

/// The asset a cross-chain route accepts on the Spark side.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SparkAsset {
    /// Native BTC (sats).
    Bitcoin,
    /// A Spark token, identified by its bech32m `token_identifier` (e.g. `btkn1...`).
    Token { token_identifier: String },
}

/// Amount bounds a provider publishes for moving a route with one Spark-side
/// asset.
///
/// A route can enforce a tighter bound than it publishes, so an amount inside
/// these can still be rejected when the payment is prepared.
///
/// The two groups are independent, and either can be absent: a route may
/// publish a base-unit floor (a dust minimum on a sats-funded route), a USD
/// notional band, both, or neither.
///
/// `min_amount` / `max_amount` bound the asset that is paid in, so which asset
/// they are denominated in follows the direction: the Spark-side asset on a
/// send, the external asset on a receive. The USD band bounds the order's
/// value. On a send of BTC to a USD stablecoin, it bounds the amount
/// delivered, so the smallest payment also covers the route's fees.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CrossChainRouteLimits {
    /// Smallest amount accepted, in the base units of the asset paid in.
    pub min_amount: Option<u128>,
    /// Largest amount accepted, in the base units of the asset paid in.
    pub max_amount: Option<u128>,
    /// Smallest order value accepted, in USD cents.
    pub min_usd_cents: Option<u64>,
    /// Largest order value accepted, in USD cents.
    pub max_usd_cents: Option<u64>,
}

/// A Spark-side asset a route accepts, with the amount bounds that apply to it.
///
/// Bounds are per asset rather than per route: the same external endpoint can
/// carry a dust floor when moved as sats and none when moved as a token.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CrossChainAcceptedAsset {
    pub asset: SparkAsset,
    /// Unset when the provider publishes no bounds for this pairing.
    pub limits: Option<CrossChainRouteLimits>,
}

/// The rail a cross-chain payment is delivered over.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum DeliveryMethod {
    /// Delivered over the Spark network.
    Spark,
    /// Delivered over Lightning.
    Lightning,
    /// Delivered on-chain over Bitcoin.
    Bitcoin,
}

impl std::fmt::Display for DeliveryMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spark => f.write_str("Spark"),
            Self::Lightning => f.write_str("Lightning"),
            Self::Bitcoin => f.write_str("Bitcoin"),
        }
    }
}

/// Which side of the transfer the request `amount` sizes: what leaves the
/// payer, or what reaches the receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CrossChainFeeMode {
    /// `amount` sizes the receiving end, and fees are paid on top.
    ///
    /// Sending: `amount` is the provider invoice/deposit target, and the
    /// wallet pays `amount + source_transfer_fee_sats` in total.
    /// Receiving: `amount` is what the wallet ends up with, and the deposit
    /// the sender is asked for is sized above it to cover fees.
    FeesExcluded,
    /// `amount` sizes the paying end, and fees come out of it.
    ///
    /// Sending: `amount` is the wallet's total sats budget, and the provider
    /// leg is sized so `amount_in + source_transfer_fee_sats <= amount`.
    /// Receiving: `amount` is the deposit the sender makes, and the wallet
    /// ends up with that minus fees.
    FeesIncluded,
}

impl From<crate::FeePolicy> for CrossChainFeeMode {
    fn from(policy: crate::FeePolicy) -> Self {
        match policy {
            crate::FeePolicy::FeesExcluded => Self::FeesExcluded,
            crate::FeePolicy::FeesIncluded => Self::FeesIncluded,
        }
    }
}

/// Filter for [`CrossChainService::get_routes`] and the public
/// `get_cross_chain_routes()` API.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CrossChainRouteFilter {
    /// Routes for sending to another chain, filtered by the parsed recipient
    /// address details.
    Send {
        address_details: CrossChainAddressDetails,
        /// Unset or `Spark` lists the routes paid from the Spark balance.
        /// `Lightning` lists the routes an external payer funds over
        /// Lightning. `Bitcoin` lists nothing.
        delivery_method: Option<DeliveryMethod>,
    },
    /// Routes for receiving from another chain, optionally filtered by the
    /// source token contract address.
    Receive {
        contract_address: Option<String>,
        /// Unset or `Spark` lists the routes that deliver to the Spark balance.
        /// `Lightning` lists the routes that pay out to a Lightning address.
        /// `Bitcoin` lists nothing.
        delivery_method: Option<DeliveryMethod>,
    },
    /// **Deprecated.** Use `Send` with the `Lightning` delivery method.
    ///
    /// Routes for a payment link that sends a stablecoin funded by Cash App
    /// over Lightning rather than the Spark wallet.
    PaymentLink {
        address_details: CrossChainAddressDetails,
    },
}

impl CrossChainRouteFilter {
    /// The equivalent filter without the deprecated `PaymentLink` variant.
    pub(crate) fn normalized(&self) -> Self {
        match self {
            Self::PaymentLink { address_details } => Self::Send {
                address_details: address_details.clone(),
                delivery_method: Some(DeliveryMethod::Lightning),
            },
            other => other.clone(),
        }
    }
}

/// A single route available for cross-chain transfers, tagged with the provider
/// that offers it. Returned by `get_cross_chain_routes()`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CrossChainRoutePair {
    /// Which provider offers this route.
    pub provider: CrossChainProvider,
    /// External blockchain (e.g. `"base"`, `"solana"`, `"tron"`).
    pub chain: String,
    /// External chain identifier (e.g. EVM `chainId` as a decimal string).
    /// `None` for non-EVM chains that don't expose one, or when the
    /// provider doesn't surface it.
    pub chain_id: Option<String>,
    /// External asset symbol (e.g. `"USDC"`, `"USDT"`).
    pub asset: String,
    /// Token contract / mint address on the destination chain.
    pub contract_address: Option<String>,
    /// Decimal places for the destination asset.
    pub decimals: u8,
    /// Whether the route supports exact-out mode.
    pub exact_out_eligible: bool,
    /// Spark-side assets this route accepts, each with its own amount bounds.
    pub accepted_assets: Vec<CrossChainAcceptedAsset>,
    /// Rails this route can be delivered over, orthogonal to
    /// `accepted_assets` (the asset moved vs the rail moved on).
    pub delivery_methods: Vec<DeliveryMethod>,
    /// The amount the recipient's URI requests, in this route's base units
    /// (`decimals`), rounded up to them. Set on a `Send` listing for the
    /// token the URI names, so a route with it holds only for that recipient.
    /// Leave the prepare request's `amount` unset to deliver it.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub requested_amount: Option<u128>,
}

impl CrossChainRoutePair {
    /// The bounds published for moving this route with `asset`, if the route
    /// accepts it at all.
    pub fn limits_for(&self, asset: &SparkAsset) -> Option<&CrossChainRouteLimits> {
        self.accepted_assets
            .iter()
            .find(|a| &a.asset == asset)
            .and_then(|a| a.limits.as_ref())
    }

    /// Whether `asset` is one of the Spark-side assets this route accepts.
    pub fn accepts_asset(&self, asset: &SparkAsset) -> bool {
        self.accepted_assets.iter().any(|a| &a.asset == asset)
    }

    /// The address family of a token route's chain. Returns `None` for
    /// native-asset routes (no contract address) or a chain it can't place;
    /// callers should treat that as "skip the address-family validation".
    pub(crate) fn destination_address_family(
        &self,
    ) -> Option<breez_sdk_common::input::CrossChainAddressFamily> {
        let contract = self.contract_address.as_deref()?;
        breez_sdk_common::input::CrossChainAddressFamily::of_route(
            &self.chain,
            self.chain_id.as_deref(),
            Some(contract),
        )
    }
}

/// Per-provider service registry plus shared cross-chain dependencies (today:
/// the cached `FiatService`). Keeping the cache here scopes it to cross-chain
/// flows; `sdk.fiat_service` stays uncached for general fiat consumers.
#[derive(Clone)]
pub(crate) struct CrossChainContext {
    providers: HashMap<CrossChainProvider, Arc<dyn CrossChainService>>,
    fiat_service: Arc<dyn FiatService>,
    /// The Orchestra quoter, if one was set.
    orchestra_quoter: Option<Arc<OrchestraQuoter>>,
}

impl CrossChainContext {
    pub fn new(fiat_service: Arc<dyn FiatService>) -> Self {
        Self {
            providers: HashMap::new(),
            fiat_service,
            orchestra_quoter: None,
        }
    }

    pub fn insert(&mut self, key: CrossChainProvider, service: Arc<dyn CrossChainService>) {
        self.providers.insert(key, service);
    }

    pub fn set_orchestra_quoter(&mut self, quoter: Arc<OrchestraQuoter>) {
        self.orchestra_quoter = Some(quoter);
    }

    /// The Orchestra quoter, if one was set.
    pub fn orchestra_quoter(&self) -> Option<&Arc<OrchestraQuoter>> {
        self.orchestra_quoter.as_ref()
    }

    /// Fails with [`SdkError::CrossChainDisabled`] when no provider is
    /// registered, which happens only when `cross_chain_config` is unset.
    pub fn ensure_enabled(&self) -> Result<(), SdkError> {
        if self.providers.is_empty() {
            return Err(SdkError::cross_chain_disabled());
        }
        Ok(())
    }

    /// Look up a provider, returning a friendly error if missing.
    pub fn get(
        &self,
        provider: CrossChainProvider,
    ) -> Result<&Arc<dyn CrossChainService>, SdkError> {
        self.ensure_enabled()?;
        self.providers.get(&provider).ok_or_else(|| {
            SdkError::InvalidInput(format!("Cross-chain provider {provider} is not available."))
        })
    }

    pub fn values(&self) -> impl Iterator<Item = &Arc<dyn CrossChainService>> {
        self.providers.values()
    }

    /// Every provider's routes for `filter`, limited to USD-pegged assets and
    /// sorted. A provider whose listing fails is logged and left out.
    pub async fn list_routes(
        &self,
        filter: &CrossChainRouteFilter,
    ) -> Result<Vec<CrossChainRoutePair>, SdkError> {
        self.ensure_enabled()?;
        let filter = &filter.normalized();
        let mut all_routes = Vec::new();
        for svc in self.values() {
            match svc.get_routes(filter).await {
                Ok(routes) => all_routes.extend(routes),
                Err(e) => tracing::warn!("Cross-chain provider route fetch failed: {e}"),
            }
        }

        // Filter to USD-pegged destinations only.
        all_routes.retain(|r| is_usd_stable_asset(&r.asset));

        if let CrossChainRouteFilter::Send {
            address_details, ..
        } = filter
        {
            for route in &mut all_routes {
                route.requested_amount = requested_amount(route, address_details);
            }
        }

        all_routes.sort_by(|a, b| {
            a.asset
                .cmp(&b.asset)
                .then_with(|| a.chain.cmp(&b.chain))
                .then_with(|| a.provider.cmp(&b.provider))
        });
        Ok(all_routes)
    }

    /// Cached fiat service shared with every cross-chain provider. Read
    /// through this on the prepare path so the TTL window is shared.
    pub fn fiat_service(&self) -> &Arc<dyn FiatService> {
        &self.fiat_service
    }
}

/// Provider-internal state produced by `prepare` and consumed by `send`.
/// Typed per provider so the send stage can resume without re-quoting and
/// without a serde round-trip. Callers should round-trip this value as-is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CrossChainProviderContext {
    Orchestra {
        /// Orchestra quote id, passed back on `/submit`.
        quote_id: String,
        /// Spark address Orchestra expects the deposit transfer to land on.
        deposit_address: String,
        /// Spark-side deposit amount in the route's source-asset base units.
        #[serde(default)]
        deposit_amount: u128,
    },
    Boltz {
        /// Boltz swap id.
        swap_id: String,
        /// Hold invoice to pay.
        invoice: String,
        /// Hold invoice amount in sats.
        #[serde(default)]
        invoice_amount_sats: u64,
        /// Slippage tolerance in basis points.
        max_slippage_bps: u32,
    },
}

/// Prepared cross-chain receive: the payment request to hand to the sender
/// and the receive-quote details. For a receive into this wallet, the provider
/// row is already persisted by the time this returns.
#[derive(macros::RedactedDebug, Clone)]
pub(crate) struct CrossChainReceivePrepared {
    /// Canonical cross-chain URI the sender can paste or scan to pay.
    pub payment_request: String,
    pub info: CrossChainReceiveInfo,
    /// Provider token for reading the quote's status, when it issued one.
    #[redact]
    pub quote_read_token: Option<String>,
}

/// Information about the cross-chain receive quote: what the sender deposits
/// and what the receiver is expected to get.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CrossChainReceiveInfo {
    /// The provider's id for this receive. The incoming payment carries the
    /// same id in its conversion info, so it can be matched to this receive.
    pub quote_id: String,
    /// Bare deposit address the sender pays to on the source chain, or the
    /// BOLT11 invoice when the sender pays over Lightning.
    pub deposit_address: String,
    /// Amount the sender must deposit, in source-asset base units
    /// (`route.decimals`, or sats over Lightning). On `FeesExcluded` this may
    /// differ from the request's `amount` because the SDK inflates the deposit
    /// to absorb provider fees. Render this value to the sender.
    pub deposit_amount: u128,
    /// Amount the receiver will see, net of provider fees, in
    /// destination-asset base units. Sats when receiving BTC, token base
    /// units when receiving a Spark token (e.g. USDB), or the stablecoin's or
    /// native coin's base units (e.g. wei for ETH) when the receiver is on
    /// another chain. The final delivered amount may move within the slippage
    /// tolerance.
    pub expected_received_amount: u128,
    /// Symbol of the asset `expected_received_amount` is denominated in, as
    /// the provider reports it: `"BTC"` for sats, a Spark token symbol (e.g.
    /// `"USDB"`), or the stablecoin or native coin (e.g. `"ETH"`) when the
    /// receiver is on another chain.
    pub destination_asset: String,
    /// Spark token identifier when the destination is a Spark token. Absent
    /// otherwise.
    pub token_identifier: Option<String>,
    /// Provider-quoted total fee for this receive, including the partner fee
    /// when one is set, in `service_fee_asset` units.
    pub service_fee_amount: u128,
    /// Ticker for `service_fee_amount`. Absent when the fee is denominated
    /// in sats.
    pub service_fee_asset: Option<String>,
    /// Decimals of `service_fee_asset`, for formatting `service_fee_amount`.
    /// Unset when the fee is in sats or the provider did not report them.
    pub service_fee_asset_decimals: Option<u32>,
    /// Quote expiry as a unix timestamp in seconds.
    pub expires_at: u64,
}

/// Data stashed on the prepared send payment so the provider can resume
/// the send stage without re-quoting.
#[derive(macros::RedactedDebug, Clone)]
pub(crate) struct CrossChainSendPrepared {
    pub amount_in: u128,
    /// `amount_in` expressed in the cross-chain (destination) asset's base
    /// units, via the fiat rate or decimal rescale the SDK used at prepare
    /// time. `estimated_out` when that asset isn't a USD stablecoin.
    pub asset_amount_in: u128,
    /// Amount the recipient will receive, in cross-chain asset base units.
    pub estimated_out: u128,
    /// Total user-visible fee in cross-chain asset base units. Covers provider
    /// spread, bridge/gas, and DEX slippage. On the token-conversion path it
    /// also rolls in the LN routing budget; on the direct path that budget
    /// lives separately in `source_transfer_fee_sats`. The dispatcher
    /// overrides this on the conversion path to reflect the token-side debit.
    /// Zero when the cross-chain asset isn't a USD stablecoin.
    pub fee_amount: u128,
    /// Provider service fee, including the partner fee when one is set, in
    /// `service_fee_asset` base units.
    pub service_fee_amount: u128,
    /// Asset that the service fee is denominated in. Unset means BTC sats.
    pub service_fee_asset: Option<String>,
    /// Decimals of `service_fee_asset`. Unset for sats or when unreported.
    pub service_fee_asset_decimals: Option<u32>,
    /// Sats cost to the wallet of moving `amount_in` from the wallet to the
    /// provider. For Boltz: the Lightning routing fee budget for paying the
    /// hold invoice (a budget, not a central estimate — enforced as a hard
    /// cap at send time). For Orchestra: the Spark transfer fee (0 today;
    /// non-zero in the future).
    ///
    /// Semantically distinct from `fee_amount` (provider's service fee /
    /// spread) and from destination-chain costs (baked into `estimated_out`).
    /// Denominated in sats — the field assumes a sats-denominated source leg.
    pub source_transfer_fee_sats: u64,
    /// Fee mode the prepare was called with. Needed at send time so the
    /// provider knows whether to apply FeesIncluded-style overpayment.
    pub fee_mode: CrossChainFeeMode,
    pub expires_at: String,
    pub pair: CrossChainRoutePair,
    pub recipient_address: String,
    /// The `token_identifier` on the Spark source (e.g. USDB). `None` for BTC sats.
    pub token_identifier: Option<String>,
    /// Provider-internal state carried between `prepare` and `send`.
    pub provider_context: CrossChainProviderContext,
    /// Provider token for reading the quote's status, when it issued one.
    #[redact]
    pub quote_read_token: Option<String>,
}

/// Abstraction over cross-chain bridge/swap providers.
///
/// Each implementation owns its own client, caching, and background monitoring.
/// The SDK dispatches to the provider via this trait.
#[allow(clippy::too_many_arguments)]
#[macros::async_trait]
pub(crate) trait CrossChainService: Send + Sync {
    /// Returns the available cross-chain route pairs.
    ///
    /// The returned [`CrossChainRoutePair`] always describes the non-Spark
    /// side of the route. The [`CrossChainRouteFilter`] controls direction
    /// and optional filtering.
    async fn get_routes(
        &self,
        filter: &CrossChainRouteFilter,
    ) -> Result<Vec<CrossChainRoutePair>, SdkError>;

    /// Fetch a quote for a cross-chain send or Lightning onramp. `amount` is
    /// always in the source-leg sats/token base units. The caller converts any
    /// USD intent to sats first. `delivery_method` selects the rail the wallet
    /// dispatches over. `None` uses the provider's default
    /// ([`DeliveryMethod::Spark`] for Orchestra). `source_token_identifier`
    /// is only meaningful for a Spark source (`None` = BTC sats, `Some` = a
    /// token).
    #[allow(clippy::too_many_arguments)]
    async fn prepare_send(
        &self,
        recipient_address: &str,
        route: &CrossChainRoutePair,
        amount: u128,
        delivery_method: Option<DeliveryMethod>,
        source_token_identifier: Option<String>,
        max_slippage_bps: u32,
        fee_mode: CrossChainFeeMode,
    ) -> Result<CrossChainSendPrepared, SdkError>;

    /// Fetch a quote for a cross-chain receive.
    ///
    /// `amount` is the caller's raw ask, always:
    /// - `FeesExcluded`: net amount the receiver wants to land on the Spark
    ///   side, in `destination`'s base units (sats for BTC, token base units
    ///   for tokens). The provider inflates by `target_overpay_bps` when
    ///   sizing the deposit but drift-checks against `amount` itself, so the
    ///   overpay gives Orchestra headroom without tightening the accept
    ///   threshold beyond what the user asked for.
    /// - `FeesIncluded`: the deposit the sender will pay, in the route's
    ///   source-asset base units. The receiver lands `amount - fees`.
    ///   `target_overpay_bps` is ignored.
    ///
    /// `delivery_method` is the rail the funds arrive on:
    /// [`DeliveryMethod::Spark`] pays `recipient_address` as a Spark address,
    /// [`DeliveryMethod::Lightning`] as a Lightning address. A wallet-bound
    /// implementation receives over Spark into its own wallet and tracks the
    /// receive. `refund_address` is where the provider returns the deposit if
    /// delivery fails.
    #[allow(clippy::too_many_arguments)]
    async fn prepare_receive(
        &self,
        route: &CrossChainRoutePair,
        recipient_address: &str,
        amount: u128,
        max_slippage_bps: u32,
        // Pre-validated Spark-side destination: the SDK dispatch has
        // checked this against `route.accepted_assets` and resolved any
        // wallet-level defaults (e.g. active stable balance).
        destination: &SparkAsset,
        fee_mode: CrossChainFeeMode,
        target_overpay_bps: u32,
        delivery_method: DeliveryMethod,
        refund_address: Option<&str>,
    ) -> Result<CrossChainReceivePrepared, SdkError>;

    /// Execute the send: transfer funds to the deposit address, submit to
    /// the provider, persist metadata, monitor to terminal, and return the
    /// resulting [`Payment`].
    ///
    /// `idempotency_key` is the caller-provided key from `SendPaymentRequest`.
    /// Providers should use it as the underlying Spark `TransferId` so the
    /// outbound transfer is protocol-level idempotent on retry; if `None`,
    /// the provider derives a deterministic key from its own quote/swap id
    /// (same shape as the stable-balance per-receive convention). Only the
    /// BTC-source branch benefits — token transfers have no upstream
    /// idempotency hook, and the top-level dispatcher already rejects
    /// idempotency keys for token-source sends.
    ///
    /// Each provider owns the polling-to-terminal step internally — the
    /// SDK dispatcher does not wrap this with an additional wait.
    async fn send(
        &self,
        prepared: &CrossChainSendPrepared,
        idempotency_key: Option<String>,
    ) -> Result<crate::Payment, SdkError>;
}

/// Fetches the BTC/USD rate from the Breez Server fiat feed. Errors if the
/// feed is unreachable, missing the USD entry, or returns a non-finite value.
pub(crate) async fn fetch_btc_usd_rate(fiat: &dyn FiatService) -> Result<f64, SdkError> {
    let rates = fiat
        .fetch_fiat_rates()
        .await
        .map_err(|e| SdkError::Generic(format!("Cross-chain: failed to fetch fiat rates: {e}")))?;
    let btc_usd = rates
        .iter()
        .find(|r| r.coin.eq_ignore_ascii_case("USD"))
        .map(|r| r.value)
        .ok_or_else(|| {
            SdkError::Generic("Cross-chain: BTC/USD rate not found in feed".to_string())
        })?;
    if !btc_usd.is_finite() || btc_usd <= 0.0 {
        return Err(SdkError::Generic(format!(
            "Cross-chain: invalid BTC/USD rate from feed: {btc_usd}"
        )));
    }
    Ok(btc_usd)
}

/// `sats * fiat_rate * 10^dest_decimals / 10^8`. Sub-base-unit truncation
/// is absorbed by the route's slippage tolerance.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(crate) fn convert_sats_to_destination_amount(
    sats: u128,
    fiat_rate: f64,
    dest_decimals: u32,
) -> Result<u128, SdkError> {
    let dest_scale = 10f64.powi(i32::try_from(dest_decimals).unwrap_or(i32::MAX));
    let target = (sats as f64) * fiat_rate * dest_scale / 100_000_000f64;
    if !target.is_finite() || target < 0.0 {
        return Err(SdkError::Generic(format!(
            "Cross-chain: invalid sats→dest conversion result: {target}"
        )));
    }
    Ok(target as u128)
}

/// Converts a source-asset amount (base units at `src_decimals`) to sats
/// via `fiat_per_btc`. Assumes the source is denominated 1:1 in the same
/// fiat as the rate. Inverse of [`convert_sats_to_destination_amount`].
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(crate) fn convert_source_amount_to_sats(
    src_base_units: u128,
    src_decimals: u32,
    fiat_per_btc: f64,
) -> Result<u128, SdkError> {
    let src_scale = 10f64.powi(i32::try_from(src_decimals).unwrap_or(i32::MAX));
    let sats = (src_base_units as f64) * 100_000_000f64 / (src_scale * fiat_per_btc);
    if !sats.is_finite() || sats < 0.0 {
        return Err(SdkError::Generic(format!(
            "Cross-chain: invalid stable→sats conversion result: {sats}"
        )));
    }
    Ok(sats as u128)
}

/// Rejects a route that lists its delivery methods without `delivery_method`.
/// A hand-built route without delivery methods is accepted.
pub(crate) fn ensure_route_delivers_over(
    route: &CrossChainRoutePair,
    delivery_method: DeliveryMethod,
) -> Result<(), SdkError> {
    if !route.delivery_methods.is_empty() && !route.delivery_methods.contains(&delivery_method) {
        return Err(SdkError::InvalidInput(format!(
            "The selected route doesn't support {delivery_method}"
        )));
    }
    Ok(())
}

/// The amount `details` requests in `route`'s base units, when the route
/// delivers the token the URI names. Unset for a native-coin amount.
fn requested_amount(
    route: &CrossChainRoutePair,
    details: &CrossChainAddressDetails,
) -> Option<u128> {
    requested_token_amount(
        details,
        route.contract_address.as_deref(),
        route.chain_id.as_deref(),
        route.decimals,
    )
}

/// The amount `details` requests in the base units of the token at
/// `contract_address` (with `decimals`, on `chain_id`), rounded up to them.
/// Unset unless the URI names that token.
pub(crate) fn requested_token_amount(
    details: &CrossChainAddressDetails,
    contract_address: Option<&str>,
    chain_id: Option<&str>,
    decimals: u8,
) -> Option<u128> {
    let amount = details.amount.as_ref()?;
    let family: breez_sdk_common::input::CrossChainAddressFamily = details.address_family.into();
    if !family.addresses_equal(details.contract_address.as_deref()?, contract_address?) {
        return None;
    }
    if let (Some(uri_chain_id), Some(chain_id)) = (details.chain_id, chain_id)
        && chain_id.parse::<u64>().ok() != Some(uri_chain_id)
    {
        return None;
    }
    match amount {
        CrossChainAmount::BaseUnits { amount } => Some(*amount),
        CrossChainAmount::Decimal { amount } => {
            breez_sdk_common::input::decimal_to_base_units(amount, decimals.into())
        }
    }
}

pub(crate) fn is_usd_stable_asset(asset: &str) -> bool {
    USD_STABLE_ASSETS
        .iter()
        .any(|a| asset.eq_ignore_ascii_case(a))
}

/// Builds the payment-request URI a sender pays to for a cross-chain
/// receive. EVM destinations get an EIP-681 URI so wallets like `MetaMask`
/// auto-fill recipient/token/chain/amount. Solana and Tron destinations
/// fall back to the bare `deposit_address` because current wallets don't
/// honor those schemes' parameters reliably (see
/// [`breez_sdk_common::input::format_cross_chain_uri`]).
pub(crate) fn build_receive_payment_request(
    deposit_address: &str,
    chain: &str,
    chain_id: Option<&str>,
    contract_address: Option<&str>,
    amount: u128,
) -> Result<String, SdkError> {
    let family =
        breez_sdk_common::input::detect_address_family(deposit_address).ok_or_else(|| {
            SdkError::Generic(format!(
                "Cross-chain provider returned unrecognised deposit address: {deposit_address}",
            ))
        })?;
    // Guard against a provider returning an address that belongs to a
    // different chain family than the route we requested.
    if !family.matches_chain(chain, contract_address) {
        return Err(SdkError::Generic(format!(
            "Cross-chain provider returned {family:?} deposit address for {chain} route"
        )));
    }
    Ok(breez_sdk_common::input::format_cross_chain_uri(
        family,
        deposit_address,
        contract_address,
        chain_id,
        amount,
    ))
}

/// Best-available fee: realized `asset_amount_in − delivered_amount` on
/// `Completed`, else the prepare-time estimate. Refunded/failed keep the
/// estimate (the realized formula would be misleading).
pub(crate) fn compute_terminal_fee_amount(
    new_status: &crate::ConversionStatus,
    asset_amount_in: Option<u128>,
    delivered_amount: Option<u128>,
    prepare_estimate: Option<u128>,
) -> Option<u128> {
    match (new_status, asset_amount_in, delivered_amount) {
        (crate::ConversionStatus::Completed, Some(a), Some(d)) => Some(a.saturating_sub(d)),
        _ => prepare_estimate,
    }
}

/// Rescales an amount between two base-unit precisions. Assumes
/// `1 source unit ≈ 1 dest unit` at face value — only valid for USD-stable
/// pairs. Errors on overflow.
pub(crate) fn rescale_decimals(
    amount: u128,
    src_decimals: u32,
    dest_decimals: u32,
) -> Result<u128, SdkError> {
    if dest_decimals >= src_decimals {
        let delta = dest_decimals.saturating_sub(src_decimals);
        let factor = 10u128
            .checked_pow(delta)
            .ok_or_else(|| SdkError::Generic("Cross-chain: decimal scale overflow".to_string()))?;
        amount
            .checked_mul(factor)
            .ok_or_else(|| SdkError::Generic("Cross-chain: decimal rescale overflow".to_string()))
    } else {
        let delta = src_decimals.saturating_sub(dest_decimals);
        let factor = 10u128
            .checked_pow(delta)
            .ok_or_else(|| SdkError::Generic("Cross-chain: decimal scale overflow".to_string()))?;
        amount.checked_div(factor).ok_or_else(|| {
            SdkError::Generic("Cross-chain: decimal rescale divisor zero".to_string())
        })
    }
}

/// Inverse of [`convert_sats_to_destination_amount`]: returns the sats whose
/// fiat-equivalent matches the given USD-stable `destination_amount`.
/// Errors on a non-positive `fiat_rate`.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(crate) fn convert_destination_amount_to_sats(
    destination_amount: u128,
    fiat_rate: f64,
    dest_decimals: u32,
) -> Result<u128, SdkError> {
    if !fiat_rate.is_finite() || fiat_rate <= 0.0 {
        return Err(SdkError::Generic(format!(
            "Cross-chain: invalid BTC/USD rate for inversion: {fiat_rate}"
        )));
    }
    let dest_scale = 10f64.powi(i32::try_from(dest_decimals).unwrap_or(i32::MAX));
    let sats = (destination_amount as f64) * 100_000_000f64 / (fiat_rate * dest_scale);
    if !sats.is_finite() || sats < 0.0 {
        return Err(SdkError::Generic(format!(
            "Cross-chain: invalid dest→sats conversion result: {sats}"
        )));
    }
    Ok(sats as u128)
}

/// [`convert_destination_amount_to_sats`] rounded up, so the sats are worth
/// at least `destination_amount` at `fiat_rate`.
pub(crate) fn convert_destination_amount_to_sats_rounded_up(
    destination_amount: u128,
    fiat_rate: f64,
    dest_decimals: u32,
) -> Result<u128, SdkError> {
    let sats = convert_destination_amount_to_sats(destination_amount, fiat_rate, dest_decimals)?;
    if convert_sats_to_destination_amount(sats, fiat_rate, dest_decimals)? < destination_amount {
        return sats
            .checked_add(1)
            .ok_or_else(|| SdkError::Generic("Cross-chain: sats conversion overflow".to_string()));
    }
    Ok(sats)
}

/// Resolves the target-overpay bps to apply on `FeesExcluded` cross-chain
/// preparations (send and receive). Same precedence as slippage:
/// caller-supplied value (bounds-checked here), then the config default, then
/// the built-in default. Config defaults are validated at SDK startup in
/// `Config::validate`.
pub(crate) fn resolve_target_overpay_bps(
    requested: Option<u32>,
    config_default: Option<u32>,
) -> Result<u32, SdkError> {
    if let Some(bps) = requested
        && !(MIN_TARGET_OVERPAY_BPS..=MAX_TARGET_OVERPAY_BPS).contains(&bps)
    {
        return Err(SdkError::InvalidInput(format!(
            "target_overpay_bps {bps} must be in \
             {MIN_TARGET_OVERPAY_BPS} to {MAX_TARGET_OVERPAY_BPS}",
        )));
    }
    Ok(requested
        .or(config_default)
        .unwrap_or(DEFAULT_TARGET_OVERPAY_BPS))
}

/// Inflates a target amount by `overpay_bps` so the realized delivery lands at
/// or above target despite provider slippage. `overpay_bps == 0` is identity.
/// Used on both directions: send pads the destination target, receive pads
/// the source-asset deposit.
pub(crate) fn inflate_target_amount(amount: u128, overpay_bps: u32) -> u128 {
    if overpay_bps == 0 {
        return amount;
    }
    amount.saturating_add(amount.saturating_mul(u128::from(overpay_bps)) / 10_000)
}

#[cfg(test)]
mod tests;
