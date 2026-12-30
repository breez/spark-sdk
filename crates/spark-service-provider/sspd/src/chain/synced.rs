use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::{BlockHeader, ChainTip, SyncState};

/// How long sspd still counts as synced after the chain monitor stopped
/// waiting for bitcoind's next block. The monitor does not wait while it stores
/// new blocks or while bitcoind returns errors. So sspd stays synced through a
/// few blocks in a row and through a short outage of bitcoind, but not through
/// a long outage.
const GRACE: Duration = Duration::from_mins(1);

#[derive(Clone, Copy, Default)]
enum Waiting {
    #[default]
    Never,
    Now,
    Stopped(Instant),
}

/// sspd is synced while the chain monitor waits for bitcoind's next block,
/// with the record at bitcoind's tip and bitcoind reporting that it is synced.
/// sspd stays synced for [`GRACE`] after the monitor stops waiting.
#[derive(Clone, Default)]
pub struct Synced(Arc<Mutex<Waiting>>);

impl Synced {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn at_tip() -> Self {
        let synced = Self::default();
        synced.waiting();
        synced
    }

    fn set(&self, waiting: Waiting) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = waiting;
    }

    pub(super) fn waiting(&self) {
        self.set(Waiting::Now);
    }

    pub(super) fn stopped(&self) {
        let mut waiting = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*waiting, Waiting::Now) {
            *waiting = Waiting::Stopped(Instant::now());
        }
    }

    pub fn is_synced(&self) -> bool {
        match *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Waiting::Never => false,
            Waiting::Now => true,
            Waiting::Stopped(at) => at.elapsed() < GRACE,
        }
    }

    pub fn chain_sync(&self, chain_tip: &ChainTip) -> ChainSync {
        match chain_tip.record() {
            Some(tip) if self.is_synced() => ChainSync::Synced { tip },
            record => ChainSync::NotSynced {
                record,
                bitcoind: chain_tip.bitcoind_sync_state(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChainSync {
    Synced {
        tip: BlockHeader,
    },
    NotSynced {
        /// The chain record's tip. `None` while the record has no block.
        record: Option<BlockHeader>,
        /// bitcoind's sync state at the start of the chain monitor's last sync.
        /// `None` until the monitor has fetched it since sspd started.
        bitcoind: Option<SyncState>,
    },
}

#[cfg(test)]
mod tests;
