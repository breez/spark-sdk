//! Bridge models from Orchestra's route listings and orders.

use flashnet::orchestra::{Order, OrderStatus, RouteAsset, RouteLimits, RouteWithLimits};

use super::{
    BridgeRoutePair, BridgeRoutePairSide, BridgeStatus, GetBridgeStatusResponse, amount_side,
};
use crate::{
    CrossChainProvider, CrossChainRouteLimits, DeliveryMethod,
    cross_chain::{
        LIGHTNING_RECHECK_SECS, delivery_method_from_wire, parse_rfc3339_to_unix_seconds,
        to_route_limits,
    },
};

/// Orchestra's constraint on the least an on-chain Bitcoin delivery must
/// reach the recipient with.
const BITCOIN_DELIVERY_MIN: &str = "bitcoin_l1_delivery_min";
/// The error code of a Lightning order whose invoice expired unpaid.
const LIGHTNING_DEPOSIT_TIMEOUT: &str = "lightning_deposit_timeout";

pub(super) fn to_bridge_route_pair(route: &RouteWithLimits) -> BridgeRoutePair {
    let destination = to_bridge_route_pair_side(&route.route.destination);
    let limits = if delivery_method_from_wire(&destination.chain) == Some(DeliveryMethod::Bitcoin) {
        bitcoin_delivery_limits(&route.limits)
    } else {
        to_route_limits(&route.limits)
    };
    BridgeRoutePair {
        provider: CrossChainProvider::Orchestra,
        source: to_bridge_route_pair_side(&route.route.source),
        amount_side: amount_side(&destination.asset),
        destination,
        limits,
        requested_amount: None,
    }
}

/// The bounds of a route paying Bitcoin on-chain. Its minimum is the sats
/// that must reach the recipient, which follows the exit fee, in place of
/// the route's USD minimum, which sits far below it.
fn bitcoin_delivery_limits(limits: &RouteLimits) -> Option<CrossChainRouteLimits> {
    let floor = limits
        .constraints
        .iter()
        .find(|c| c.id == BITCOIN_DELIVERY_MIN && c.leg.as_deref() == Some("destination"))
        .and_then(|c| c.min_amount_smallest.as_deref()?.parse().ok());
    let listed = to_route_limits(limits);
    let bounds = CrossChainRouteLimits {
        min_amount: floor,
        max_amount: listed.as_ref().and_then(|l| l.max_amount),
        min_usd_cents: None,
        max_usd_cents: listed.and_then(|l| l.max_usd_cents),
    };
    (bounds.min_amount.is_some() || bounds.max_amount.is_some() || bounds.max_usd_cents.is_some())
        .then_some(bounds)
}

fn to_bridge_route_pair_side(side: &RouteAsset) -> BridgeRoutePairSide {
    BridgeRoutePairSide {
        chain: side.chain.clone(),
        chain_id: side.chain_id.clone(),
        asset: side.asset.clone(),
        contract_address: side.contract_address.clone(),
        decimals: side.decimals,
    }
}

/// The status at `now_secs` of a bridge funded over Lightning whose order is
/// `order`. The order can exist before payment, and is `processing` with no
/// error code or Spark transfer until paid, then `unfulfilled` or `expired`
/// once its invoice expires. A paid order the provider holds can stay
/// `processing` with either set. A late payment can still complete it, so it
/// reads as `Created` until `LIGHTNING_RECHECK_SECS` after it timed out, then
/// as `Expired`.
pub(super) fn lightning_order_status_response(
    order: Option<&Order>,
    now_secs: u64,
) -> GetBridgeStatusResponse {
    match order {
        Some(order)
            if order.status == OrderStatus::Processing
                && order.error_code.is_none()
                && order.spark_tx_hash.is_none() =>
        {
            unpaid_response(BridgeStatus::Created)
        }
        Some(order) if timed_out_unpaid(order) => {
            if lightning_order_lapsed(order, now_secs) {
                unpaid_response(BridgeStatus::Expired)
            } else {
                unpaid_response(BridgeStatus::Created)
            }
        }
        order => bridge_status_response(order),
    }
}

/// The status at `now_secs` of a bridge whose `bridge_id` is a quote id and
/// whose order is `order`. A failed submit can create the order of a quote
/// funded over Lightning before payment, so that order reads as one.
pub(super) fn quote_status_response(
    order: Option<&Order>,
    now_secs: u64,
) -> GetBridgeStatusResponse {
    match order {
        Some(order) if is_lightning_funded(order) => {
            lightning_order_status_response(Some(order), now_secs)
        }
        order => bridge_status_response(order),
    }
}

/// Whether `order` is funded over Lightning. `/status` may leave out its
/// `sourceChain`, so a Lightning deposit timeout counts too.
fn is_lightning_funded(order: &Order) -> bool {
    order
        .source_chain
        .as_deref()
        .and_then(delivery_method_from_wire)
        == Some(DeliveryMethod::Lightning)
        || order.error_code.as_deref() == Some(LIGHTNING_DEPOSIT_TIMEOUT)
}

/// Whether the Lightning `order` timed out unpaid: `expired`, or
/// `unfulfilled` by a deposit timeout, with no Spark transfer or refund. An
/// order unfulfilled for another reason may have taken the payment.
fn timed_out_unpaid(order: &Order) -> bool {
    if order.spark_tx_hash.is_some() || order.refund_tx_hash.is_some() {
        return false;
    }
    match order.status {
        OrderStatus::Expired => true,
        OrderStatus::Unfulfilled => order
            .error_code
            .as_deref()
            .is_none_or(|code| code == LIGHTNING_DEPOSIT_TIMEOUT),
        _ => false,
    }
}

/// Whether `order` timed out long enough before `now_secs` that a late
/// payment can no longer complete it.
fn lightning_order_lapsed(order: &Order, now_secs: u64) -> bool {
    parse_rfc3339_to_unix_seconds(&order.updated_at)
        .is_ok_and(|updated| now_secs >= updated.saturating_add(LIGHTNING_RECHECK_SECS))
}

/// The status of a bridge whose order is `order`, or `Created` before it has
/// one.
pub(super) fn bridge_status_response(order: Option<&Order>) -> GetBridgeStatusResponse {
    let Some(order) = order else {
        return unpaid_response(BridgeStatus::Created);
    };
    let status = bridge_status(order.status);
    let completed = status == BridgeStatus::Completed;
    let amount = |value: &Option<String>| value.as_deref().and_then(|v| v.parse::<u128>().ok());
    // Before completion the delivery fields can describe an internal leg of
    // the order, e.g. the Spark transfer of a Lightning-funded deposit. The
    // Spark transfer is the delivery only to a Spark recipient, and the
    // Lightning payment hash only to a Lightning recipient.
    let delivery_method = order
        .destination_chain
        .as_deref()
        .and_then(delivery_method_from_wire);
    let to_spark = delivery_method == Some(DeliveryMethod::Spark);
    let delivery_tx_hash = completed
        .then(|| {
            order
                .destination_tx_hash
                .clone()
                .or_else(|| order.spark_tx_hash.clone().filter(|_| to_spark))
        })
        .flatten();
    let delivery_payment_hash = order
        .lightning_payment_hash
        .clone()
        .filter(|_| completed && delivery_method == Some(DeliveryMethod::Lightning));
    GetBridgeStatusResponse {
        status,
        provider_status: provider_status(order.status),
        order_id: Some(order.id.clone()),
        amount_in: amount(&order.amount_in),
        amount_out: completed.then(|| amount(&order.amount_out)).flatten(),
        deposit_tx_hash: order.source_tx_hash.clone(),
        delivery_tx_hash,
        delivery_payment_hash,
        refund_tx_hash: order.refund_tx_hash.clone(),
        error_code: order.error_code.clone(),
    }
}

/// The status of a bridge nobody paid, which has no payment details.
fn unpaid_response(status: BridgeStatus) -> GetBridgeStatusResponse {
    GetBridgeStatusResponse {
        status,
        provider_status: None,
        order_id: None,
        amount_in: None,
        amount_out: None,
        deposit_tx_hash: None,
        delivery_tx_hash: None,
        delivery_payment_hash: None,
        refund_tx_hash: None,
        error_code: None,
    }
}

fn bridge_status(status: OrderStatus) -> BridgeStatus {
    match status {
        OrderStatus::Refunding => BridgeStatus::Refunding,
        // `FallbackDelivered` only follows a quote into an unlisted token,
        // which bridges never request.
        OrderStatus::Completed | OrderStatus::FallbackDelivered => BridgeStatus::Completed,
        OrderStatus::Refunded => BridgeStatus::Refunded,
        OrderStatus::Failed => BridgeStatus::Failed,
        OrderStatus::Expired => BridgeStatus::Expired,
        OrderStatus::Processing
        | OrderStatus::Confirming
        | OrderStatus::Bridging
        | OrderStatus::Swapping
        | OrderStatus::AwaitingApproval
        | OrderStatus::Delivering
        | OrderStatus::Unfulfilled
        | OrderStatus::Unknown => BridgeStatus::Pending,
    }
}

/// The provider's own name for `status`, e.g. `"bridging"`.
fn provider_status(status: OrderStatus) -> Option<String> {
    serde_json::to_value(status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
}

#[cfg(test)]
mod tests;
