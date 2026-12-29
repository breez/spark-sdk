//! Endorses the unallocated share of a wallet's Flashnet USDB rewards to the
//! wallet itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use flashnet::rewards::{MAX_RATIO_BPS, RewardsClient, USDB_MAINNET_TOKEN_IDENTIFIER};
use platform_utils::time::Duration;
use platform_utils::tokio;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::TokenBalance;
use crate::error::SdkError;
use crate::persist::{CachedRewardsDelegation, ObjectCacheRepository, Storage};
use crate::utils::time::now_secs;

/// Time limit for one delegation attempt.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a failed attempt holds off the next one.
const RETRY_INTERVAL_SECS: u64 = 60 * 60;

pub(crate) struct RewardsDelegator {
    client: RewardsClient,
    storage: Arc<dyn Storage>,
    holds_usdb: AtomicBool,
    /// The last known delegation state, read from storage or set by the last
    /// attempt. Unset until the first attempt finishes. Locked while an
    /// attempt runs.
    state: Mutex<Option<CachedRewardsDelegation>>,
}

impl RewardsDelegator {
    pub(crate) fn new(client: RewardsClient, storage: Arc<dyn Storage>) -> Self {
        Self {
            client,
            storage,
            holds_usdb: AtomicBool::new(false),
            state: Mutex::new(None),
        }
    }

    /// Records whether the wallet holds a positive USDB balance.
    pub(crate) fn set_token_balances(&self, token_balances: &HashMap<String, TokenBalance>) {
        let holds_usdb = token_balances
            .get(USDB_MAINNET_TOKEN_IDENTIFIER)
            .is_some_and(|b| b.balance > 0);
        self.holds_usdb.store(holds_usdb, Ordering::Relaxed);
    }

    /// Whether the wallet holds USDB, no attempt is running, and the known
    /// state allows one: not done, and any retry time has passed.
    pub(crate) fn should_delegate(&self) -> bool {
        self.holds_usdb.load(Ordering::Relaxed)
            && self.state.try_lock().is_ok_and(|state| match *state {
                Some(CachedRewardsDelegation::Done) => false,
                Some(CachedRewardsDelegation::RetryAfter(at)) => now_secs() >= at,
                None => true,
            })
    }

    /// Delegates the unallocated share within the time limit, one attempt at
    /// a time. An attempt that fails or times out holds off the next one for
    /// `RETRY_INTERVAL_SECS`.
    pub(crate) async fn delegate(&self) {
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        let lease =
            CachedRewardsDelegation::RetryAfter(now_secs().saturating_add(RETRY_INTERVAL_SECS));
        let outcome =
            match tokio::time::timeout(ATTEMPT_TIMEOUT, self.delegate_unallocated_rewards(lease))
                .await
            {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(e)) => {
                    warn!("Failed to delegate unallocated Flashnet rewards: {e:?}");
                    lease
                }
                Err(_) => {
                    warn!("Flashnet rewards delegation timed out");
                    lease
                }
            };
        *state = Some(outcome);
    }

    fn cache(&self) -> ObjectCacheRepository {
        ObjectCacheRepository::new(Arc::clone(&self.storage))
    }

    /// Endorses the share other endorsements leave unallocated to the wallet
    /// itself and records `Done`. Saves `lease` before any request, and returns
    /// the stored state when it is `Done` or a retry is pending.
    async fn delegate_unallocated_rewards(
        &self,
        lease: CachedRewardsDelegation,
    ) -> Result<CachedRewardsDelegation, SdkError> {
        let cache = self.cache();
        match cache.fetch_rewards_delegation().await? {
            Some(CachedRewardsDelegation::Done) => {
                debug!("Flashnet rewards delegation already recorded");
                return Ok(CachedRewardsDelegation::Done);
            }
            Some(CachedRewardsDelegation::RetryAfter(at)) if now_secs() < at => {
                debug!("Flashnet rewards delegation retries after {at}");
                return Ok(CachedRewardsDelegation::RetryAfter(at));
            }
            _ => {}
        }
        cache.save_rewards_delegation(&lease).await?;

        let own_pubkey = self.client.identity_public_key();
        let own_hex = own_pubkey.to_string();
        let endorsements = self.client.get_endorsements().await?.endorsements;
        let is_own = |to: &str| to.eq_ignore_ascii_case(&own_hex);
        let allocated_to_others = endorsements
            .iter()
            .filter(|e| !is_own(&e.to))
            .fold(0u16, |sum, e| sum.saturating_add(e.ratio_bps));
        let own_share = MAX_RATIO_BPS.saturating_sub(allocated_to_others);
        let current_own_share = endorsements
            .iter()
            .find(|e| is_own(&e.to))
            .map_or(0, |e| e.ratio_bps);

        if own_share > 0 && own_share != current_own_share {
            self.client
                .upsert_endorsement(&own_pubkey, own_share)
                .await?;
            info!(
                "Delegated {own_share} bps of Flashnet rewards to the wallet \
                 ({allocated_to_others} bps to others, {current_own_share} bps to the wallet before)"
            );
        } else {
            info!(
                "Flashnet rewards need no delegation: {allocated_to_others} bps to others, \
                 {current_own_share} bps to the wallet"
            );
        }

        cache
            .save_rewards_delegation(&CachedRewardsDelegation::Done)
            .await?;
        Ok(CachedRewardsDelegation::Done)
    }
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests;
