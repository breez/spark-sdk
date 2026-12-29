use std::sync::{Arc, Mutex, PoisonError};

use super::SyncState;
use super::{BlockHeader, ChainRepository, ChainRepositoryError};

#[derive(Default)]
struct Tips {
    next: Option<BlockHeader>,
    stored: Option<BlockHeader>,
    bitcoind: Option<SyncState>,
}

/// The chain monitor keeps the chain record's tip and bitcoind's sync state in
/// memory, so the rest of sspd reads them without a database query or a call
/// to bitcoind.
///
/// The monitor cannot change the database and memory in one instant, so it
/// keeps two copies of the record's tip. Before each write to the record, it
/// sets the next tip to the tip the record is about to have. Once the database
/// has the change, it copies the next tip to the stored tip. While the two tips
/// differ, the monitor is writing or has failed to write, and the record's tip
/// in the database is either of them.
#[derive(Clone, Default)]
pub struct ChainTip(Arc<Mutex<Tips>>);

impl ChainTip {
    pub async fn load<R: ChainRepository + Sync>(
        chain_repository: &R,
    ) -> Result<Self, ChainRepositoryError> {
        let chain_tip = Self::default();
        chain_tip.stored_is(chain_repository.get_tip().await?);
        Ok(chain_tip)
    }

    #[cfg(test)]
    pub fn at(tip: BlockHeader) -> Self {
        let chain_tip = Self::default();
        chain_tip.stored_is(Some(tip));
        chain_tip
    }

    fn tips(&self) -> std::sync::MutexGuard<'_, Tips> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lower of the two tips: a block that the record has even while the
    /// monitor is writing. What sspd reads from the record is complete up to
    /// this block, so a count of confirmations against it is never too high.
    /// `None` while the record has no block.
    pub fn record(&self) -> Option<BlockHeader> {
        let tips = self.tips();
        let (next, stored) = (tips.next.as_ref()?, tips.stored.as_ref()?);
        let lower = if next.height < stored.height {
            next
        } else {
            stored
        };
        Some(lower.clone())
    }

    /// The chain record's tip, while the two tips are the same block. `None`
    /// while the chain monitor writes, from a failed write until the monitor's
    /// next sync, and while the record has no block.
    pub fn stored(&self) -> Option<BlockHeader> {
        let tips = self.tips();
        if tips.next == tips.stored {
            tips.stored.clone()
        } else {
            None
        }
    }

    /// bitcoind's sync state at the start of the chain monitor's last sync.
    /// `None` until the monitor has fetched it.
    pub fn bitcoind_sync_state(&self) -> Option<SyncState> {
        self.tips().bitcoind
    }

    pub(super) fn stored_is(&self, tip: Option<BlockHeader>) {
        let mut tips = self.tips();
        tips.next.clone_from(&tip);
        tips.stored = tip;
    }

    pub(super) fn writing(&self, next: Option<BlockHeader>) {
        self.tips().next = next;
    }

    pub(super) fn written(&self) {
        let tips = &mut *self.tips();
        tips.stored.clone_from(&tips.next);
    }

    pub(super) fn set_bitcoind_sync_state(&self, bitcoind: SyncState) {
        self.tips().bitcoind = Some(bitcoind);
    }
}

#[cfg(test)]
mod tests;
