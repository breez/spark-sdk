use std::collections::{HashMap, HashSet};

use platform_utils::time::SystemTime;

use crate::{
    chain::Utxo,
    persist::{UpdateWatchedAddressPayload, WatchedDepositAddress},
    utils::deposit_chain_syncer::TxOutput,
};

/// How long an address stays watched after being handed out.
const WATCH_TTL_SECS: u64 = 24 * 60 * 60;

/// What one pass found on a watched address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddressObservation {
    /// Nothing unconfirmed on it. Anything sent has confirmed or been spent.
    NothingToClaim,
    /// At least one unconfirmed deposit, which the watch keeps visible until the
    /// operators report it at a confirmation.
    Claimable,
}

/// What to do with each watched address this pass, decided before any polling.
///
/// `poll` and `retire` are exact complements: every watched address lands in
/// one of them. That is what keeps the poll set and the retirement rules from
/// disagreeing about which addresses are still interesting.
pub(crate) struct WatchPlan {
    /// Addresses to poll, newest first.
    pub poll: Vec<String>,
    /// Addresses not worth polling: their window closed and nothing ever
    /// arrived. Paired with the `issued_at` the decision was taken against.
    pub retire: Vec<(String, u64)>,
}

/// Sorts the watched addresses into the ones worth polling and the ones to drop.
///
/// An address that has taken a deposit is polled past its window, because the
/// window bounds waiting for a payment rather than following one that arrived:
/// dropping it would take a still-unconfirmed deposit out of
/// `list_unclaimed_deposits` until the operators report it. Handing an address
/// out again restarts its window.
pub(crate) fn plan_watch(watched: &[WatchedDepositAddress], now: u64) -> WatchPlan {
    let mut sorted: Vec<&WatchedDepositAddress> = watched.iter().collect();
    sorted.sort_by_key(|entry| std::cmp::Reverse(entry.issued_at));

    let mut plan = WatchPlan {
        poll: Vec::new(),
        retire: Vec::new(),
    };
    for entry in sorted {
        if entry.seen || !expired(entry, now) {
            plan.poll.push(entry.address.clone());
        } else {
            plan.retire.push((entry.address.clone(), entry.issued_at));
        }
    }
    plan
}

/// What to write back for the addresses this pass actually read: `Seen` for one
/// a deposit has just turned up on, `Unwatch` for one there is no longer any
/// reason to poll.
///
/// Only addresses carrying an observation are considered. An address the pass
/// did not get to, because a read failed, says nothing about whether its
/// deposits are still pending, so it is left exactly as it was.
pub(crate) fn observed_actions(
    watched_addresses: &[WatchedDepositAddress],
    observations: &HashMap<String, AddressObservation>,
    now: u64,
) -> Vec<(String, UpdateWatchedAddressPayload)> {
    let newest = watched_addresses.iter().max_by_key(|entry| entry.issued_at);
    let mut actions = Vec::new();
    for watched_address in watched_addresses {
        let Some(observation) = observations.get(&watched_address.address) else {
            continue;
        };
        let is_newest = newest.is_some_and(|n| n.address == watched_address.address);
        let unwatch = || UpdateWatchedAddressPayload::Unwatch {
            issued_at: watched_address.issued_at,
        };
        let action = match observation {
            AddressObservation::Claimable => {
                (!watched_address.seen).then_some(UpdateWatchedAddressPayload::Seen)
            }
            AddressObservation::NothingToClaim if watched_address.seen && !is_newest => {
                Some(unwatch())
            }
            AddressObservation::NothingToClaim => expired(watched_address, now).then(unwatch),
        };
        if let Some(payload) = action {
            actions.push((watched_address.address.clone(), payload));
        }
    }
    actions
}

/// The outputs the operator feed did not already report this pass.
pub(crate) fn unreported_utxos(utxos: Vec<Utxo>, already_seen: &HashSet<TxOutput>) -> Vec<Utxo> {
    utxos
        .into_iter()
        .filter(|utxo| {
            !already_seen.contains(&TxOutput {
                txid: utxo.txid.clone(),
                vout: utxo.vout,
            })
        })
        .collect()
}

/// Seconds since the epoch, or `None` when the system clock is unusable.
pub(crate) fn now_secs() -> Option<u64> {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

fn expired(entry: &WatchedDepositAddress, now: u64) -> bool {
    now.saturating_sub(entry.issued_at) > WATCH_TTL_SECS
}

#[cfg(test)]
mod tests;
