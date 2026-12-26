use serde::{Deserialize, Serialize};

use crate::{
    CrossChainConfig, CrossChainProvider, CrossChainReceiveInfo, CrossChainRouteLimits, FeePolicy,
    ProxyConfig,
};

/// Settings for a [`BridgingClient`](super::BridgingClient) built with
/// [`new_bridging_client`](super::new_bridging_client).
#[derive(macros::RedactedDebug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BridgingConfig {
    /// Breez API key.
    #[redact]
    pub api_key: String,
    /// Routes the client's connections through a SOCKS5 proxy.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub proxy: Option<ProxyConfig>,
    /// Default slippage and overpay. Unset uses the built-in defaults.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub cross_chain_config: Option<CrossChainConfig>,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GetBridgeRoutesRequest {
    /// Who to pay: a Spark address, a Lightning address (a Cash App
    /// `$cashtag` included), a Bitcoin address or BIP21 URI, an
    /// EVM/Solana/Tron address or URI, or an XRP or Zcash transparent address.
    pub recipient: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GetBridgeRoutesResponse {
    /// The routes that can pay the recipient. Empty when none can.
    pub routes: Vec<BridgeRoutePair>,
}

/// A way to pay a recipient: what the payer pays, and what the recipient
/// receives.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BridgeRoutePair {
    pub provider: CrossChainProvider,
    /// What the payer pays.
    pub source: BridgeRoutePairSide,
    /// What the recipient receives.
    pub destination: BridgeRoutePairSide,
    /// Bounds on what the payer pays, in `source` base units. On a route
    /// paying Bitcoin on-chain, the minimum is what must reach the recipient.
    /// Unset when the provider publishes none.
    pub limits: Option<CrossChainRouteLimits>,
    /// The side whose base units [`CreateBridgeRequest::amount`] is in, per
    /// its `decimals`.
    pub amount_side: BridgeAmountSide,
    /// The amount the recipient's URI requests, in `destination` base units,
    /// rounded up to its `decimals`. Set on a route paying the stablecoin the
    /// URI names. Leave [`CreateBridgeRequest::amount`] unset to pay it.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub requested_amount: Option<u128>,
}

/// The side of a [`BridgeRoutePair`] whose base units an amount is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BridgeAmountSide {
    /// What the payer pays.
    Source,
    /// What the recipient receives.
    Destination,
}

/// One side of a [`BridgeRoutePair`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct BridgeRoutePairSide {
    /// `"spark"`, `"lightning"`, `"bitcoin"`, or another chain, e.g. `"base"`
    /// or `"tron"`.
    pub chain: String,
    /// The provider's id for the chain: the EVM `chainId` as a decimal string,
    /// or an id such as `"xrp:mainnet"` elsewhere. Unset when it gives none.
    pub chain_id: Option<String>,
    /// Asset symbol, e.g. `"USDC"`, `"USDT"`, `"BTC"`, `"USDB"` or `"ETH"`.
    pub asset: String,
    /// Token contract or mint address, or the token identifier on Spark.
    /// Unset for Bitcoin and for a chain's native coin.
    pub contract_address: Option<String>,
    pub decimals: u8,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CreateBridgeRequest {
    /// Who to pay, as given to [`BridgingClient::get_routes`](super::BridgingClient::get_routes).
    pub recipient: String,
    /// A route from [`BridgingClient::get_routes`](super::BridgingClient::get_routes)
    /// for this recipient.
    pub route: BridgeRoutePair,
    /// Amount in the base units of the route's `amount_side`, per its
    /// `decimals`: the recipient's stablecoin when they are paid in one,
    /// otherwise what the payer pays (sats when they pay in Bitcoin, or their
    /// stablecoin). A stablecoin amount at parity is the USD value:
    /// `1_000_000` is 1 USDC at 6 decimals. Unset pays the amount the
    /// recipient's URI requests, which the route's `requested_amount` shows.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub amount: Option<u128>,
    /// The payer's address on the source chain, where the deposit is refunded
    /// if the recipient can't be paid. Required to pay a Lightning address.
    /// What it must be depends on how the payer pays:
    ///
    /// - From another chain: an address on that chain. Required when the payer
    ///   sends from an exchange, and advised for BSC and Tron: unset, the
    ///   provider refunds the sending address only when that is safe.
    /// - Bitcoin on-chain: a mainnet Bitcoin address. Required when the payer
    ///   sends from an exchange: unset, the provider refunds the sending
    ///   address only when that is safe.
    /// - Over Lightning: a Lightning address, a Cash App `$cashtag` or an
    ///   amountless BOLT11 invoice that doesn't expire before the bridge. It is
    ///   refunded only if the payment fails before the swap.
    ///
    /// Anything else is rejected.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub refund_address: Option<String>,
    /// Whether fees are added on top of `amount` (`FeesExcluded`, the default)
    /// or deducted from it (`FeesIncluded`).
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub fee_policy: Option<FeePolicy>,
    /// Maximum slippage tolerance in basis points. Unset uses the configured
    /// default.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub max_slippage_bps: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct CreateBridgeResponse {
    /// Identifies the bridge for [`BridgingClient::get_bridge_status`](super::BridgingClient::get_bridge_status).
    /// Store it to look up the status later.
    pub bridge_id: String,
    /// Pass it to
    /// [`BridgingClient::get_bridge_status`](super::BridgingClient::get_bridge_status).
    pub status_token: Option<String>,
    /// What the payer pays, depending on how they pay:
    ///
    /// - From an EVM chain: an EIP-681 URI.
    /// - From another chain: the bare deposit address.
    /// - Bitcoin on-chain: a BIP21 URI.
    /// - Over Lightning: a BOLT11 invoice, or a Cash App link.
    pub payment_request: String,
    /// The deposit and the expected delivery.
    pub info: CrossChainReceiveInfo,
}

/// The price of a bridge: what the payer would pay and what the recipient
/// would receive. The fields are those of [`CrossChainReceiveInfo`].
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct QuoteBridgeResponse {
    /// What the payer would pay, in the source asset's base units (sats in
    /// Bitcoin).
    pub deposit_amount: u128,
    /// What the recipient would receive, net of fees, in
    /// `destination_asset` base units.
    pub expected_received_amount: u128,
    /// The asset the recipient would receive, as the provider reports it.
    pub destination_asset: String,
    /// The Spark token identifier, when the recipient would receive one.
    pub token_identifier: Option<String>,
    /// The provider's total fee, in `service_fee_asset` base units.
    pub service_fee_amount: u128,
    /// Ticker for `service_fee_amount`. Unset when the fee is in sats.
    pub service_fee_asset: Option<String>,
    /// Decimals of `service_fee_asset`. Unset when the fee is in sats or the
    /// provider didn't report them.
    pub service_fee_asset_decimals: Option<u32>,
}

impl QuoteBridgeResponse {
    pub(super) fn from_info(info: CrossChainReceiveInfo) -> Self {
        Self {
            deposit_amount: info.deposit_amount,
            expected_received_amount: info.expected_received_amount,
            destination_asset: info.destination_asset,
            token_identifier: info.token_identifier,
            service_fee_amount: info.service_fee_amount,
            service_fee_asset: info.service_fee_asset,
            service_fee_asset_decimals: info.service_fee_asset_decimals,
        }
    }
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GetBridgeStatusRequest {
    pub bridge_id: String,
    /// The bridge's status token, if any.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub status_token: Option<String>,
}

/// Where a bridge is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum BridgeStatus {
    /// The bridge was created, and the provider hasn't registered a payment
    /// yet. It stays `Created` after its `expires_at`, because a late payment
    /// may still be accepted at a new price. An unpaid Lightning bridge
    /// usually reads `Expired` about six and a half hours after its invoice
    /// expires, but it can stay `Created`: stop polling by then, taking the
    /// invoice's expiry from the BOLT11 in `info.deposit_address`.
    Created,
    /// The provider is processing the payment, from confirming the deposit to
    /// paying the recipient. `provider_status` gives the stage.
    Pending,
    /// The recipient can't be paid, and the payment is being refunded.
    Refunding,
    /// The recipient was paid.
    Completed,
    /// The payment was refunded to the payer's refund address, or without one
    /// to the address it came from.
    Refunded,
    /// The bridge failed. `error_code` gives the reason.
    Failed,
    /// The bridge can no longer be paid, and nobody paid it. An unpaid
    /// Lightning bridge usually reads `Expired` about six and a half hours
    /// after its invoice expires, but it can stay `Created`: stop polling by
    /// then, taking the invoice's expiry from the BOLT11 in
    /// `info.deposit_address`. Other unpaid bridges can stay `Created`.
    Expired,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GetBridgeStatusResponse {
    pub status: BridgeStatus,
    /// The provider's own status, e.g. `"bridging"` or `"awaiting_approval"`,
    /// for display and support. Unset before the payment arrives.
    pub provider_status: Option<String>,
    /// The provider's order id, once the payment arrived.
    pub order_id: Option<String>,
    /// The amount the payer paid, in the source asset's base units.
    pub amount_in: Option<u128>,
    /// The amount the recipient received, in the destination asset's base
    /// units. Set once completed.
    pub amount_out: Option<u128>,
    /// The payer's transaction on the source chain.
    pub deposit_tx_hash: Option<String>,
    /// The transaction that paid the recipient, or the provider's Spark
    /// transfer when the recipient is on Spark. Over Lightning it is the Spark
    /// transfer that paid the invoice, and `delivery_payment_hash` holds its
    /// payment hash. Set once completed.
    pub delivery_tx_hash: Option<String>,
    /// The payment hash of the invoice that paid the recipient over
    /// Lightning, as the recipient's node records it. Set once completed, if
    /// the provider reports it.
    pub delivery_payment_hash: Option<String>,
    /// The transaction that refunded the payer.
    pub refund_tx_hash: Option<String>,
    /// The provider's error code when the bridge failed.
    pub error_code: Option<String>,
}
