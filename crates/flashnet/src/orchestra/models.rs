//! Request/response types for the Flashnet Orchestra API.
//!
//! Mirrors the machine-readable schema the API serves at
//! <https://orchestration.flashnet.xyz/openapi.json> (rendered at `/docs`),
//! which is authoritative where the narrative docs at
//! <https://docs.flashnet.xyz/products/orchestration/api/quotes-and-orders>
//! are incomplete.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub source_chain: String,
    pub source_asset: String,
    pub destination_chain: String,
    pub destination_asset: String,
    #[serde(default)]
    pub exact_out_eligible: bool,
    pub source: RouteAsset,
    pub destination: RouteAsset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteAsset {
    pub chain: String,
    pub asset: String,
    pub contract_address: Option<String>,
    pub decimals: u8,
    pub chain_id: Option<String>,
}

// ---------------------------------------------------------------------------
// GET /v1/orchestration/limits
// ---------------------------------------------------------------------------

/// `/limits` returns the same route set as `/routes` under the same filters,
/// with a `limits` block attached to each entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitsResponse {
    pub routes: Vec<RouteWithLimits>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteWithLimits {
    #[serde(flatten)]
    pub route: Route,
    pub limits: RouteLimits,
}

/// Only the bounds the SDK surfaces are modelled. The `fiatUsd` / `exactOut`
/// / `dynamicProviderLimits` groups are ignored on deserialization.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteLimits {
    #[serde(default)]
    pub order_notional_usd: Option<UsdBounds>,
    #[serde(default)]
    pub exact_in: Option<ModeLimits>,
    #[serde(default)]
    pub constraints: Vec<LimitConstraint>,
}

/// A named bound on one leg of a route, e.g. `bitcoin_l1_delivery_min`, the
/// least an on-chain Bitcoin delivery must reach the recipient with.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitConstraint {
    pub id: String,
    /// `"source"`, `"destination"` or `"route"`.
    #[serde(default)]
    pub leg: Option<String>,
    /// In the leg's base units.
    #[serde(default)]
    pub min_amount_smallest: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsdBounds {
    #[serde(default)]
    pub min_cents: Option<String>,
    #[serde(default)]
    pub max_cents: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeLimits {
    #[serde(default)]
    pub supported: bool,
    #[serde(default)]
    pub request_amount: Option<RequestAmountLimits>,
}

/// Bounds on the amount the caller passes to `/estimate` and `/quote`.
///
/// `*_amount_smallest` is denominated in the request leg's base units (the
/// source leg for `exact_in`); `*_usd_cents` in USD cents. Either group can be
/// absent, and the two are independent: a route can publish a base-unit dust
/// floor, a USD notional floor, both, or neither.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestAmountLimits {
    #[serde(default)]
    pub min_amount_smallest: Option<String>,
    #[serde(default)]
    pub max_amount_smallest: Option<String>,
    #[serde(default)]
    pub min_usd_cents: Option<String>,
    #[serde(default)]
    pub max_usd_cents: Option<String>,
}

// ---------------------------------------------------------------------------
// GET /v1/orchestration/estimate
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimateRequest {
    pub source_chain: String,
    pub source_asset: String,
    pub destination_chain: String,
    pub destination_asset: String,
    pub amount: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_mode: Option<AmountMode>,
    /// Sent as one comma-joined value. Orchestra keeps only the last of
    /// repeated keys and ignores `affiliateIds[]`, both without an error.
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "serialize_comma_joined"
    )]
    pub affiliate_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affiliate_error_mode: Option<AffiliateErrorMode>,
}

/// How Orchestra reports an affiliate it can't use. `Specific` returns the
/// `affiliate_not_found` and `affiliate_disabled` codes instead of a generic
/// `invalid_request`.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AffiliateErrorMode {
    Specific,
}

fn serialize_comma_joined<S: serde::Serializer>(
    values: &[String],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&values.join(","))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimateResponse {
    #[serde(default)]
    pub amount_mode: Option<AmountMode>,
    pub estimated_out: String,
    pub fee_amount: String,
    #[serde(default)]
    pub rounding_fee_amount: Option<String>,
    pub fee_bps: u32,
    pub total_fee_amount: String,
    #[serde(default)]
    pub app_fee_amount: Option<String>,
    #[serde(default)]
    pub app_fee_platform_cut_amount: Option<String>,
    #[serde(default)]
    pub app_fees: Vec<AppFeeResult>,
    pub fee_asset: String,
    #[serde(default)]
    pub fee_asset_details: Option<FeeAssetDetails>,
    #[serde(default)]
    pub route: Vec<String>,
}

/// Chain and precision of a response's `feeAsset`. Every fee amount is in
/// this asset's smallest units, which can differ from both route sides.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeeAssetDetails {
    #[serde(default)]
    pub chain: Option<String>,
    #[serde(default)]
    pub asset: Option<String>,
    pub decimals: u32,
    #[serde(default)]
    pub contract_address: Option<String>,
    #[serde(default)]
    pub chain_id: Option<String>,
}

// ---------------------------------------------------------------------------
// POST /v1/orchestration/quote
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AmountMode {
    ExactIn,
    ExactOut,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppFeeRequest {
    pub recipient: String,
    /// Fee in basis points (1..10000).
    pub fee: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteRequest {
    pub source_chain: String,
    pub source_asset: String,
    pub destination_chain: String,
    pub destination_asset: String,
    pub amount: String,
    pub recipient_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_mode: Option<AmountMode>,
    /// Required for `exact_out` quotes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slippage_bps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zeroconf_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub app_fees: Vec<AppFeeRequest>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub affiliate_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affiliate_error_mode: Option<AffiliateErrorMode>,
    /// Label carried by every order from this quote. Up to 64 letters,
    /// digits and `.`, `_`, `:`, `-`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppFeeResult {
    #[serde(default)]
    pub affiliate_id: Option<String>,
    pub recipient: String,
    pub fee_bps: u32,
    pub amount: String,
    #[serde(default)]
    pub platform_cut_amount: Option<String>,
    #[serde(default)]
    pub recipient_amount: Option<String>,
}

/// A quote for a cross-chain send, and the address to deposit against it.
///
/// The `exact_out` and price-lock fields the API also returns are not modelled.
/// Quotes are requested as `exact_in`, which carries the integrator fee that
/// `exact_out` does not, and no price lock is asked for, so the server leaves
/// both groups unset. Unmodelled fields are ignored on deserialization.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteResponse {
    pub quote_id: String,
    pub deposit_address: String,
    pub amount_in: String,
    pub estimated_out: String,
    pub fee_amount: String,
    #[serde(default)]
    pub rounding_fee_amount: Option<String>,
    #[serde(default)]
    pub sweep_fee_amount: Option<String>,
    #[serde(default)]
    pub network_cost_amount: Option<String>,
    pub total_fee_amount: String,
    #[serde(default)]
    pub app_fee_amount: Option<String>,
    #[serde(default)]
    pub app_fee_platform_cut_amount: Option<String>,
    #[serde(default)]
    pub app_fees: Vec<AppFeeResult>,
    pub fee_asset: String,
    #[serde(default)]
    pub fee_asset_details: Option<FeeAssetDetails>,
    pub fee_bps: u32,
    #[serde(default)]
    pub route: Vec<String>,
    pub expires_at: String,
    #[serde(default)]
    pub zeroconf_enabled: Option<bool>,
    #[serde(default)]
    pub amount_mode: Option<AmountMode>,
    /// Token for `GET /status?quoteId=`, presented via `X-Read-Token`. Binds
    /// (partnerId, apiKeyId, quoteId).
    #[serde(default)]
    pub read_token: Option<ReadToken>,
}

/// Opaque `X-Read-Token` value. `Debug` redacts it so logged responses don't
/// carry a credential.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ReadToken(pub String);

impl std::fmt::Debug for ReadToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

// ---------------------------------------------------------------------------
// POST /v1/orchestration/onramp
// ---------------------------------------------------------------------------

/// An order funded over Lightning, paid from Cash App or another wallet.
///
/// `appFees` is not modelled: Orchestra refuses it from client keys.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnrampRequest {
    pub destination_chain: String,
    pub destination_asset: String,
    pub recipient_address: String,
    /// In the source leg's smallest units (sats).
    pub amount: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount_mode: Option<AmountMode>,
    /// Lightning address or amountless BOLT11 invoice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refund_address: Option<String>,
    /// Label carried by the order. Up to 64 letters, digits and `.`, `_`,
    /// `:`, `-`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Refused on routes without fee settlement, such as Lightning to Spark.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub affiliate_ids: Vec<String>,
}

/// Links that open a wallet on the order's invoice.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentLinks {
    pub cash_app: String,
    #[serde(default)]
    pub short_url: Option<String>,
}

/// A created onramp order and the invoice that funds it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnrampResponse {
    pub order_id: String,
    /// The order's quote. Its `deposit_address` is the BOLT11 invoice to pay,
    /// its `expires_at` is when the invoice and order expire (a payment made
    /// before then can still settle afterwards), and its `read_token` is bound
    /// to the order: read it with `GET /status?id=`.
    #[serde(flatten)]
    pub quote: QuoteResponse,
    #[serde(default)]
    pub payment_links: Option<PaymentLinks>,
    #[serde(default)]
    pub tag: Option<String>,
    /// Request fields the server dropped.
    #[serde(default)]
    pub ignored_fields: Vec<String>,
}

/// What `/onramp` answered.
#[derive(Debug, Clone)]
pub enum OnrampOutcome {
    /// The order was created and its invoice can be paid.
    Created(Box<OnrampResponse>),
    /// The order is held for screening review and has no invoice to pay yet.
    HeldForReview { order_id: String, status: String },
}

/// The `202` body of an order held for review.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OnrampHeldResponse {
    pub order_id: String,
    pub status: String,
}

// ---------------------------------------------------------------------------
// POST /v1/orchestration/submit
// ---------------------------------------------------------------------------

/// Submit request body. Field shape varies by source chain; we currently only
/// implement the Spark variant since cross-chain sends from Breez always
/// originate on Spark.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitRequest {
    pub quote_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spark_tx_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_spark_address: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitResponse {
    pub order_id: String,
    pub status: OrderStatus,
    /// Opaque token that must be presented (via `X-Read-Token` header) when
    /// querying the order status. Binds (partnerId, apiKeyId, orderId).
    #[serde(default)]
    pub read_token: Option<ReadToken>,
}

// ---------------------------------------------------------------------------
// GET /v1/orchestration/status
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Processing,
    Confirming,
    Bridging,
    Swapping,
    AwaitingApproval,
    Refunding,
    Delivering,
    Completed,
    Failed,
    Refunded,
    /// Final outcome: a swap into an address-named token missed its minimum
    /// output, so the quote's fallback stablecoin was delivered instead.
    /// `amount_out` is unset.
    FallbackDelivered,
    /// The order expired without a deposit.
    Expired,
    /// The deposit was unconfirmed or replaced. The order can resume. A
    /// Lightning order whose invoice expired unpaid also ends here, with
    /// error `lightning_deposit_timeout`.
    Unfulfilled,
    /// Catch-all for any status variant Orchestra adds in the future.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StatusResponse {
    pub order: Order,
    #[serde(default)]
    pub stages: Vec<Stage>,
}

/// `GET /v1/explorer/operations`: the public explorer's lookup by order,
/// quote or transaction id.
#[derive(Debug, Clone, Deserialize)]
pub struct ExplorerOperationsResponse {
    pub operations: Vec<ExplorerOperation>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExplorerOperation {
    /// The order, with its addresses redacted.
    pub operation: Order,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Order {
    pub id: String,
    pub status: OrderStatus,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub quote_id: Option<String>,
    #[serde(default)]
    pub source_chain: Option<String>,
    #[serde(default)]
    pub source_asset: Option<String>,
    #[serde(default)]
    pub source_address: Option<String>,
    #[serde(default)]
    pub source_tx_hash: Option<String>,
    #[serde(default)]
    pub source_tx_vout: Option<u32>,
    #[serde(default)]
    pub sweep_tx_hash: Option<String>,
    #[serde(default)]
    pub destination_chain: Option<String>,
    #[serde(default)]
    pub destination_asset: Option<String>,
    #[serde(default)]
    pub destination_address: Option<String>,
    /// Settlement transaction on the destination chain, set once the order is
    /// delivered.
    #[serde(default)]
    pub destination_tx_hash: Option<String>,
    #[serde(default)]
    pub deposit_address: Option<String>,
    #[serde(default)]
    pub recipient_address: Option<String>,
    #[serde(default)]
    pub amount_in: Option<String>,
    #[serde(default)]
    pub amount_out: Option<String>,
    #[serde(default)]
    pub amount_fiat_usd: Option<String>,
    #[serde(default)]
    pub amount_fiat_currency: Option<String>,
    #[serde(default)]
    pub spot_usd_per_btc: Option<String>,
    #[serde(default)]
    pub fee_bps: Option<u32>,
    #[serde(default)]
    pub fee_amount: Option<String>,
    #[serde(default)]
    pub fee_asset: Option<String>,
    #[serde(default)]
    pub rounding_fee_amount: Option<String>,
    #[serde(default)]
    pub slippage_bps: Option<u32>,
    #[serde(default)]
    pub flashnet_request_id: Option<String>,
    /// Spark transfer id the receiver sees, on Spark-destination orders.
    #[serde(default)]
    pub spark_tx_hash: Option<String>,
    /// Payment hash of the invoice a Lightning-destination order paid.
    /// Orchestra's published API schema leaves it out.
    #[serde(default)]
    pub lightning_payment_hash: Option<String>,
    #[serde(default)]
    pub refund_asset: Option<String>,
    #[serde(default)]
    pub refund_amount: Option<String>,
    #[serde(default)]
    pub refund_tx_hash: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub total_fee_bps: Option<u32>,
    #[serde(default)]
    pub total_fee_amount: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
    /// The order that recovered this order's replaced deposit. It carries the
    /// delivered result.
    #[serde(default)]
    pub superseded_by_operation_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stage {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub completed_at: Option<String>,
}

#[cfg(test)]
mod limits_response_tests;

#[cfg(test)]
mod submit_response_tests;

#[cfg(test)]
mod quote_response_tests;

#[cfg(test)]
mod attribution_tests;
