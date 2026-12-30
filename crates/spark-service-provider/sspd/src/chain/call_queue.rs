//! The call queue makes the calls to bitcoind that sspd needs to serve users'
//! requests. It makes only a few of these calls at once, however many requests
//! users send, because sspd's own loops need bitcoind too.

use std::sync::Arc;
use std::time::Duration;

use bitcoin::OutPoint;
use tokio::sync::{Semaphore, SemaphorePermit};

use super::{ChainError, OutputSpend, UnspentOutput};

const SLOTS: usize = 2;

/// How long sspd waits for the calls a user's request needs before it fails
/// the request.
pub const TIMEOUT: Duration = Duration::from_secs(10);

#[async_trait::async_trait]
pub trait RequestChainClient: Send + Sync {
    /// Returns the output at `outpoint` while it is unspent, counting the
    /// mempool.
    async fn unspent_output(
        &self,
        outpoint: &OutPoint,
    ) -> Result<Option<UnspentOutput>, ChainError>;

    /// Returns the spend of each of `outpoints` that is an input of a
    /// transaction in the chain or in the mempool.
    async fn get_spends(&self, outpoints: &[OutPoint]) -> Result<Vec<OutputSpend>, ChainError>;

    /// Pays `amount_sats` to `address` from bitcoind's own wallet. Returns the
    /// id of the payment transaction.
    async fn send_to_address(&self, address: &str, amount_sats: u64) -> Result<String, ChainError>;
}

/// The call queue makes each call once one of its slots is free, in the order
/// it got the calls. A caller that stops waiting leaves the queue.
pub struct CallQueue {
    bitcoind: Arc<dyn RequestChainClient>,
    slots: Semaphore,
}

impl CallQueue {
    pub fn new(bitcoind: Arc<dyn RequestChainClient>) -> Self {
        Self {
            bitcoind,
            slots: Semaphore::new(SLOTS),
        }
    }

    async fn slot(&self) -> Result<SemaphorePermit<'_>, ChainError> {
        self.slots
            .acquire()
            .await
            .map_err(|e| ChainError::General(Box::new(e)))
    }

    pub async fn unspent_output(
        &self,
        outpoint: &OutPoint,
    ) -> Result<Option<UnspentOutput>, ChainError> {
        let _slot = self.slot().await?;
        self.bitcoind.unspent_output(outpoint).await
    }

    pub async fn get_spends(&self, outpoints: &[OutPoint]) -> Result<Vec<OutputSpend>, ChainError> {
        let _slot = self.slot().await?;
        self.bitcoind.get_spends(outpoints).await
    }

    pub async fn send_to_address(
        &self,
        address: &str,
        amount_sats: u64,
    ) -> Result<String, ChainError> {
        let _slot = self.slot().await?;
        self.bitcoind.send_to_address(address, amount_sats).await
    }
}

#[cfg(test)]
mod tests;
