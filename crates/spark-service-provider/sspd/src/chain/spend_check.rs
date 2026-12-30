//! The chain monitor records the spend of a watched output only from the
//! blocks it reads after sspd started to watch the output. The spend check
//! queries bitcoind for a spend in an earlier block. It skips an output of an
//! unconfirmed transaction, because no block contains such an output.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info};

use crate::chain::{ChainClient, ChainTip};
use crate::postgresql::ChainRepository;
use crate::wakeup::Wakeup;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// The most outputs sspd checks with bitcoind in one call.
pub(crate) const MAX_OUTPUTS_PER_QUERY: u32 = 1000;

pub struct SpendCheckDeps {
    pub chain_repository: Arc<ChainRepository>,
    pub chain_tip: ChainTip,
    pub chain_client: Arc<dyn ChainClient + Send + Sync>,
    pub blocks: Wakeup,
}

pub async fn run_spend_check_loop(deps: SpendCheckDeps, token: CancellationToken) {
    let watched = deps.chain_repository.watched();
    loop {
        if let Err(e) = check_queued(&deps).await {
            error!("could not check newly watched outputs: {e}");
        }
        tokio::select! {
            () = token.cancelled() => return,
            () = deps.blocks.waited() => {}
            () = watched.waited() => {}
            () = tokio::time::sleep(CHECK_INTERVAL) => {}
        }
    }
}

/// The spend check queries bitcoind only while bitcoind's tip is the chain
/// record's tip. bitcoind reports the spends in the blocks up to its own tip,
/// and the chain monitor records the spends in the blocks after the record's
/// tip. With the two tips at the same block, bitcoind and the chain monitor
/// together cover every block.
async fn check_queued(deps: &SpendCheckDeps) -> Result<(), BoxError> {
    loop {
        deps.chain_repository.drop_unconfirmed_outputs().await?;
        let queued = deps
            .chain_repository
            .next_unchecked_outputs(MAX_OUTPUTS_PER_QUERY)
            .await?;
        if queued.is_empty() {
            return Ok(());
        }
        // The spend check needs the exact stored tip. bitcoind reports no spend
        // in a stored block that it has dropped from its chain, and the chain
        // monitor does not read that block again when bitcoind's chain later
        // contains it.
        let Some(tip) = deps.chain_tip.stored() else {
            return Ok(());
        };
        if deps.chain_client.get_best_block_hash().await? != tip.hash {
            debug!("bitcoind and the chain record are at different blocks, checking later");
            return Ok(());
        }
        let spends = deps.chain_client.get_spends(&queued).await?;
        if deps.chain_client.get_best_block_hash().await? != tip.hash {
            debug!("bitcoind changed its tip during the query, checking again later");
            return Ok(());
        }
        let recorded = deps
            .chain_repository
            .record_checked_outputs(&queued, &spends)
            .await?;
        debug!(
            checked = queued.len(),
            recorded, "checked queued outputs with bitcoind"
        );
        if recorded > 0 {
            info!("{recorded} outputs were spent before the SSP watched them");
        }
    }
}

#[cfg(test)]
mod tests;
