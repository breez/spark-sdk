//! Partner attribution on Orchestra requests: affiliate ids on quotes and
//! estimates, and the order tag on quotes.

use std::sync::Mutex;

use flashnet::FlashnetError;
use tracing::{debug, info, warn};

use crate::utils::time::now_secs;

const DEFAULT_AFFILIATE_ID: &str = "breez_sdk";
/// Breez's affiliate on the conversions stable balance makes itself, which
/// carries a lower fee than `breez_sdk`.
const STABLE_BALANCE_AFFILIATE_ID: &str = "breez_sdk_stable";
/// The partner portal registers the partner's affiliate as `breez_<partner id>`.
const PARTNER_AFFILIATE_PREFIX: &str = "breez_";

/// How long a rejected affiliate id is left off requests before it is tried
/// again, so an affiliate registered mid-session starts earning.
const AFFILIATE_RETRY_SECS: u64 = 60 * 60;

/// Which affiliate ids a request carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AffiliatePlan {
    /// `breez_sdk`, followed by the partner's affiliate id when there is one.
    Sdk,
    /// `breez_sdk_stable` alone, for the conversions stable balance makes
    /// itself. No partner id.
    StableBalance,
}

/// Affiliate ids and order tag derived from the partner id.
///
/// Orchestra rejects a whole request that names an unregistered or disabled
/// affiliate. The id a plan can do without (the partner's, or
/// `breez_sdk_stable`) is then left off for [`AFFILIATE_RETRY_SECS`]
/// and the request carries `breez_sdk` alone. `breez_sdk` is always
/// registered, so an affiliate rejection is the other id's.
///
/// The tag is the bare partner id, sent whether or not the partner affiliate
/// id is left off.
pub(super) struct Attribution {
    partner_affiliate_id: Option<String>,
    partner_affiliate_rejected_at: Mutex<Option<u64>>,
    stable_balance_affiliate_rejected_at: Mutex<Option<u64>>,
    tag: Option<String>,
}

impl Attribution {
    pub(super) fn new(partner_id: Option<String>) -> Self {
        let partner_affiliate_id = partner_id
            .as_ref()
            .map(|id| format!("{PARTNER_AFFILIATE_PREFIX}{id}"));
        if let Some(id) = &partner_affiliate_id {
            debug!("Orchestra: partner affiliate id {id}");
        } else {
            debug!("Orchestra: no partner affiliate id, sending {DEFAULT_AFFILIATE_ID} only");
        }
        Self {
            partner_affiliate_id,
            partner_affiliate_rejected_at: Mutex::new(None),
            stable_balance_affiliate_rejected_at: Mutex::new(None),
            tag: partner_id,
        }
    }

    /// The tag for a quote's orders.
    pub(super) fn tag(&self) -> Option<String> {
        self.tag.clone()
    }

    /// Runs `request` with the plan's affiliate ids. If a request carrying the
    /// id the plan can do without is rejected, runs it once more with
    /// `breez_sdk` only. That id is left off for
    /// [`AFFILIATE_RETRY_SECS`] only when the rejection is an affiliate
    /// rejection or mentions it.
    pub(super) async fn run<T, F, Fut>(
        &self,
        plan: AffiliatePlan,
        request: F,
    ) -> Result<T, FlashnetError>
    where
        F: Fn(Vec<String>) -> Fut,
        Fut: Future<Output = Result<T, FlashnetError>>,
    {
        self.run_at(now_secs(), plan, request).await
    }

    async fn run_at<T, F, Fut>(
        &self,
        now: u64,
        plan: AffiliatePlan,
        request: F,
    ) -> Result<T, FlashnetError>
    where
        F: Fn(Vec<String>) -> Fut,
        Fut: Future<Output = Result<T, FlashnetError>>,
    {
        let fallback = vec![DEFAULT_AFFILIATE_ID.to_string()];
        let (optional, rejected_at, ids) = match plan {
            AffiliatePlan::Sdk => {
                let Some(partner) = self.partner_affiliate_id.as_deref() else {
                    debug!("Orchestra: affiliate ids {fallback:?}");
                    return request(fallback).await;
                };
                (
                    partner,
                    &self.partner_affiliate_rejected_at,
                    vec![DEFAULT_AFFILIATE_ID.to_string(), partner.to_string()],
                )
            }
            AffiliatePlan::StableBalance => (
                STABLE_BALANCE_AFFILIATE_ID,
                &self.stable_balance_affiliate_rejected_at,
                vec![STABLE_BALANCE_AFFILIATE_ID.to_string()],
            ),
        };
        if is_left_off(rejected_at, now) {
            debug!("Orchestra: affiliate ids {fallback:?} ({optional} left off after a rejection)");
            return request(fallback).await;
        }
        debug!("Orchestra: affiliate ids {ids:?}");
        let err = match request(ids).await {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        if !is_rejection(&err) {
            return Err(err);
        }
        if is_rejection_of(&err, optional) {
            info!(
                "Orchestra: affiliate {optional} was rejected ({err}), leaving it off for \
                 {AFFILIATE_RETRY_SECS}s"
            );
            leave_off(rejected_at, now);
            let retried = request(fallback).await;
            if let Err(e) = &retried {
                warn!("Orchestra: request without affiliate {optional} also failed: {e}");
            }
            return retried;
        }
        // The rejection doesn't mention the id, so retry this request without
        // it in case it was the cause, but keep it for the next one.
        let retried = request(fallback).await;
        match &retried {
            Ok(_) => warn!(
                "Orchestra: request with affiliate {optional} was rejected ({err}) but succeeded \
                 without it"
            ),
            Err(e) if mentions(&err, DEFAULT_AFFILIATE_ID) || mentions(e, DEFAULT_AFFILIATE_ID) => {
                warn!("Orchestra: affiliate {DEFAULT_AFFILIATE_ID} was rejected: {e}");
            }
            Err(e) => debug!(
                "Orchestra: request with affiliate {optional} was rejected ({err}), and failed \
                 without it too: {e}"
            ),
        }
        retried
    }
}

fn is_left_off(rejected_at: &Mutex<Option<u64>>, now: u64) -> bool {
    let rejected_at = *rejected_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rejected_at.is_some_and(|at| now.saturating_sub(at) < AFFILIATE_RETRY_SECS)
}

fn leave_off(rejected_at: &Mutex<Option<u64>>, now: u64) {
    *rejected_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(now);
}

/// Whether `err` is a rejection an affiliate id could have caused. Rate
/// limiting, rejected credentials, server errors and the typed amount and
/// route errors are not.
fn is_rejection(err: &FlashnetError) -> bool {
    match err {
        FlashnetError::InvalidRequest { .. } | FlashnetError::AffiliateRejected { .. } => true,
        FlashnetError::Network {
            code: Some(code), ..
        } => (400..500).contains(code) && !matches!(code, 401 | 403 | 429),
        _ => false,
    }
}

/// Whether `err` rejects `id`: an affiliate rejection, which can only be its
/// since `breez_sdk` is always registered, or one that mentions it.
fn is_rejection_of(err: &FlashnetError, id: &str) -> bool {
    matches!(err, FlashnetError::AffiliateRejected { .. }) || mentions(err, id)
}

/// Whether the rejection's message contains `id` as a whole affiliate id, not
/// as part of a longer one.
fn mentions(err: &FlashnetError, id: &str) -> bool {
    let (FlashnetError::InvalidRequest { reason, .. } | FlashnetError::Network { reason, .. }) =
        err
    else {
        return false;
    };
    reason
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
        .any(|token| token == id)
}

#[cfg(test)]
mod tests;
