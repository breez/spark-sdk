use std::{collections::HashSet, sync::Arc, time::Duration};

use bitcoin::{Address, Block, Network, OutPoint};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::chain::{AddressUtxo, BlockHeader, ChainClient, ChainRepository, SpentTxo, Txo};
use crate::wakeup::Wakeup;

use super::ChainTip;
use super::{ChainError, Synced};

/// How far below the node's tip a new chain record starts. The record's first block
/// is never undone, so this assumes no reorg is that deep.
const BIRTHDAY_DEPTH: u64 = 20;

const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);

struct StoredTip {
    height: u64,
    /// Whether bitcoind reported that it is synced, and the stored tip is at or
    /// above the height bitcoind reported.
    at_synced_tip: bool,
}

pub struct ChainMonitor<C, R>
where
    C: ChainClient,
    R: ChainRepository,
{
    network: Network,
    chain_client: Arc<C>,
    chain_repository: Arc<R>,
    poll_interval: Duration,
    chain_advanced: Vec<Wakeup>,
    chain_tip: ChainTip,
    synced: Synced,
}

impl<C, R> ChainMonitor<C, R>
where
    C: ChainClient + Sync + Send + 'static,
    R: ChainRepository + Sync + Send + 'static,
{
    pub fn new(
        network: Network,
        chain_client: Arc<C>,
        chain_repository: Arc<R>,
        poll_interval: Duration,
        chain_advanced: Vec<Wakeup>,
        chain_tip: ChainTip,
        synced: Synced,
    ) -> Self {
        Self {
            network,
            chain_client,
            chain_repository,
            poll_interval,
            chain_advanced,
            chain_tip,
            synced,
        }
    }

    /// Follows the chain until `token` is cancelled.
    pub async fn start(self: Arc<Self>, token: CancellationToken) {
        let mut retry = INITIAL_RETRY_DELAY;
        loop {
            let mut changed = false;
            let stored_tip = self.sync(&token, &mut changed).await;
            if changed {
                for wakeup in &self.chain_advanced {
                    wakeup.wake();
                }
            }
            let wait = async {
                match stored_tip {
                    Ok(stored_tip) => {
                        if let Err(e) = self.wait_for_block(&stored_tip).await {
                            warn!("waiting for a new block failed: {e}");
                            self.back_off(&mut retry).await;
                        } else {
                            retry = INITIAL_RETRY_DELAY;
                        }
                    }
                    Err(e) => {
                        error!("chain sync failed, retrying: {e}");
                        self.back_off(&mut retry).await;
                    }
                }
            };
            tokio::select! {
                () = token.cancelled() => return,
                () = wait => {}
            }
        }
    }

    async fn back_off(&self, retry: &mut Duration) {
        tokio::time::sleep((*retry).min(self.poll_interval)).await;
        *retry = retry.saturating_mul(2);
    }

    async fn wait_for_block(&self, stored_tip: &StoredTip) -> Result<(), ChainError> {
        if stored_tip.at_synced_tip {
            self.synced.waiting();
        }
        let waited = self
            .chain_client
            .wait_for_block_height(stored_tip.height.saturating_add(1), self.poll_interval)
            .await;
        self.synced.stopped();
        waited
    }

    /// Brings the stored chain in line with bitcoind's and returns the stored
    /// tip. Every stored block is its own change, so a sync that stops partway
    /// leaves a record the next one continues from.
    async fn sync(
        &self,
        token: &CancellationToken,
        changed: &mut bool,
    ) -> Result<StoredTip, ChainError> {
        let bitcoind = self.chain_client.sync_state().await?;
        let node_height = bitcoind.height;
        self.chain_tip.set_bitcoind_sync_state(bitcoind);
        let stored_tip = if let Some(tip) = self.chain_repository.get_tip().await? {
            tip
        } else {
            let height = node_height.saturating_sub(BIRTHDAY_DEPTH);
            let hash = self
                .chain_client
                .get_block_hash(height)
                .await?
                .ok_or_else(|| {
                    ChainError::General(format!("no block at height {height}").into())
                })?;
            let birthday = BlockHeader { hash, height };
            self.chain_repository.add_block(&birthday, &[], &[]).await?;
            info!(%hash, "chain record starts at block {height}");
            birthday
        };
        self.chain_tip.stored_is(Some(stored_tip.clone()));

        let Some(fork) = self.rewind(stored_tip, changed).await? else {
            return Ok(StoredTip {
                height: self.chain_tip.record().map_or(0, |tip| tip.height),
                at_synced_tip: false,
            });
        };

        let mut tip = fork;
        while tip.height < node_height && !token.is_cancelled() {
            let height = tip.height.saturating_add(1);
            let Some(hash) = self.chain_client.get_block_hash(height).await? else {
                break;
            };
            let block = self.chain_client.get_block(&hash).await?;
            // The node reorganised while this sync ran; the next one rewinds.
            if block.header.prev_blockhash != tip.hash {
                break;
            }
            let header = BlockHeader { hash, height };
            self.apply_block(&block, &header).await?;
            *changed = true;
            tip = header;
        }
        Ok(StoredTip {
            height: tip.height,
            at_synced_tip: bitcoind.synced && tip.height >= node_height,
        })
    }

    /// Undoes the stored blocks the node's chain does not have, from the top down,
    /// and returns the highest stored block it does have. `None` when the node does
    /// not have the lowest stored block, as while it reindexes: that block is never
    /// undone.
    async fn rewind(
        &self,
        stored_tip: BlockHeader,
        changed: &mut bool,
    ) -> Result<Option<BlockHeader>, ChainError> {
        let mut height = stored_tip.height;
        loop {
            let node_hash = self.chain_client.get_block_hash(height).await?;
            let stored = self.chain_repository.get_block_hashes(height).await?;
            let kept = node_hash.filter(|hash| stored.contains(hash));
            if kept.is_none() {
                let base = self.chain_repository.get_base().await?;
                if base.is_none_or(|base| height <= base.height) {
                    warn!(
                        height,
                        "the node's chain does not have the chain record's first block"
                    );
                    return Ok(None);
                }
            }
            if stored.iter().any(|hash| Some(*hash) != kept) {
                let tip = self.tip_without(height, kept).await?;
                self.chain_tip.writing(tip);
                for hash in stored.iter().filter(|hash| Some(**hash) != kept) {
                    info!(%hash, "block {height} left the chain, undoing it");
                    self.chain_repository.undo_block(*hash).await?;
                    *changed = true;
                }
                self.chain_tip.written();
            }
            if let Some(hash) = kept {
                return Ok(Some(BlockHeader { hash, height }));
            }
            height = height.saturating_sub(1);
        }
    }

    /// The stored tip once the monitor has undone every stored block at
    /// `height` except `kept`.
    async fn tip_without(
        &self,
        height: u64,
        kept: Option<bitcoin::BlockHash>,
    ) -> Result<Option<BlockHeader>, ChainError> {
        if let Some(hash) = kept {
            return Ok(Some(BlockHeader { hash, height }));
        }
        let height = height.saturating_sub(1);
        let below = self.chain_repository.get_block_hashes(height).await?;
        Ok(below.first().map(|hash| BlockHeader {
            hash: *hash,
            height,
        }))
    }

    #[allow(clippy::cast_possible_truncation)]
    async fn apply_block(&self, block: &Block, header: &BlockHeader) -> Result<(), ChainError> {
        let mut outputs = Vec::new();
        let mut spends = Vec::new();
        for tx in &block.txdata {
            let txid = tx.compute_txid();
            for (vout, output) in tx.output.iter().enumerate() {
                if let Ok(address) = Address::from_script(&output.script_pubkey, self.network) {
                    outputs.push(AddressUtxo {
                        address,
                        utxo: Txo {
                            block_height: header.height,
                            outpoint: OutPoint::new(txid, vout as u32),
                            tx_out: output.clone(),
                        },
                    });
                }
            }
            for (vin, input) in tx.input.iter().enumerate() {
                spends.push(SpentTxo {
                    spending_tx: txid,
                    spending_input_index: vin as u32,
                    outpoint: input.previous_output,
                });
            }
        }

        let addresses: Vec<Address> = outputs.iter().map(|o| o.address.clone()).collect();
        let watched: HashSet<Address> = self
            .chain_repository
            .filter_watch_addresses(&addresses)
            .await?
            .into_iter()
            .collect();
        outputs.retain(|output| watched.contains(&output.address));
        for output in &outputs {
            info!(
                "block {} ({}) contains output {} for address {}, amount {}",
                header.height,
                header.hash,
                output.utxo.outpoint,
                output.address,
                output.utxo.tx_out.value
            );
        }

        self.chain_tip.writing(Some(header.clone()));
        self.chain_repository
            .add_block(header, &outputs, &spends)
            .await?;
        self.chain_tip.written();
        Ok(())
    }
}

impl From<super::ChainRepositoryError> for ChainError {
    fn from(value: super::ChainRepositoryError) -> Self {
        ChainError::Database(value)
    }
}

#[cfg(test)]
mod tests;
