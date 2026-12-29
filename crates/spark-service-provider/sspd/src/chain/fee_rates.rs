use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bitcoin::FeeRate;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::fees::{FeeRateSource, MIN_FEE_RATE};

use super::{ChainClient, ChainError};

/// Fees quoted seconds apart should agree, and the fee market does not move fast
/// enough for a fresher rate to be worth a call to bitcoind.
const REFRESH_INTERVAL: Duration = Duration::from_mins(1);

/// Deep enough that the estimate is a market rate rather than the next-block
/// spike.
const DEFAULT_CONF_TARGET: u32 = 6;

/// How old the last rate can be while sspd still gives it out. An older rate
/// may no longer match the market.
const STALE_AFTER: Duration = Duration::from_mins(10);

/// sspd refreshes the fee rate from bitcoind's estimate on a timer, so a caller
/// gets the rate without a call to bitcoind.
pub struct CachedFeeRates {
    chain: Arc<dyn ChainClient + Send + Sync>,
    conf_target: u32,
    cached: Mutex<Option<(Instant, FeeRate)>>,
}

impl CachedFeeRates {
    pub fn new(chain: Arc<dyn ChainClient + Send + Sync>) -> Self {
        Self {
            chain,
            conf_target: DEFAULT_CONF_TARGET,
            cached: Mutex::new(None),
        }
    }

    pub async fn refresh(&self) -> Result<(), ChainError> {
        let rate = self.chain.estimate_fee_rate(self.conf_target).await?;
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), rate.max(MIN_FEE_RATE)));
        Ok(())
    }

    pub async fn run(self: Arc<Self>, token: CancellationToken) {
        loop {
            tokio::select! {
                () = token.cancelled() => return,
                () = tokio::time::sleep(REFRESH_INTERVAL) => {}
            }
            if let Err(e) = self.refresh().await {
                warn!("could not get a fee rate estimate, keeping the last rate: {e}");
            }
        }
    }
}

#[async_trait::async_trait]
impl FeeRateSource for CachedFeeRates {
    async fn fee_rate(&self) -> Result<FeeRate, Box<dyn std::error::Error + Send + Sync>> {
        match *self.cached.lock().unwrap_or_else(PoisonError::into_inner) {
            Some((fetched_at, rate)) if fetched_at.elapsed() < STALE_AFTER => Ok(rate),
            _ => Err("no fee rate available".into()),
        }
    }
}

#[cfg(test)]
mod tests;
