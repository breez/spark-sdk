use bitcoin::secp256k1::PublicKey;
use serde::{Deserialize, Serialize};
use spark::services::TransferId;

/// A taproot signature commits to every input's prevout value and script, which
/// the raw tx does not carry. The address gives the script and the signing key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoopExitPrevout {
    pub txid: String,
    pub vout: u32,
    pub value: u64,
    pub address: String,
}

#[derive(Debug, Clone)]
pub struct CoopExitRecord {
    pub id: String,
    pub user_identity_public_key: PublicKey,
    pub user_transfer_id: TransferId,
    pub withdrawal_address: String,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub raw_coop_exit_tx: Vec<u8>,
    pub raw_connector_tx: Vec<u8>,
    pub coop_exit_txid: String,
    pub prevouts: Vec<CoopExitPrevout>,
    /// Whether the user's transfer for this request has been verified.
    pub completed: bool,
    pub broadcast_txid: Option<String>,
    pub leaves_claimed: bool,
    /// Whether the leaves are claimed and the exit is deep enough to stop
    /// rebroadcasting it.
    pub settled: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl CoopExitRecord {
    pub fn expires_at(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Duration::from_std(super::INCOMPLETE_REQUEST_TTL)
            .ok()
            .and_then(|ttl| self.created_at.checked_add_signed(ttl))
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
    }
}

#[async_trait::async_trait]
pub trait CoopExitStore: Send + Sync {
    /// Stores the request with the wallet coins its transactions spend, which no other
    /// transaction may then take. The leaves backing it are held until it completes.
    async fn insert(&self, record: &CoopExitRecord, leaf_ids: &[String]) -> Result<(), String>;
    async fn any_leaf_in_open_request(&self, leaf_ids: &[String]) -> Result<bool, String>;
    /// Removes the request unless it is completed, releasing its coins.
    async fn abandon(&self, id: &str) -> Result<(), String>;
    async fn set_completed(&self, id: &str) -> Result<(), String>;
    async fn set_broadcast_txid(&self, id: &str, txid: &str) -> Result<(), String>;
    async fn set_leaves_claimed(&self, id: &str) -> Result<(), String>;
    async fn set_settled(&self, id: &str) -> Result<(), String>;
    async fn get(&self, id: &str) -> Result<Option<CoopExitRecord>, String>;
    async fn get_by_transfer_id(
        &self,
        transfer_id: &TransferId,
    ) -> Result<Option<CoopExitRecord>, String>;
    async fn get_by_transfer_ids(
        &self,
        transfer_ids: &[TransferId],
    ) -> Result<Vec<CoopExitRecord>, String>;
    /// Completed requests not yet settled.
    async fn pending(&self) -> Result<Vec<CoopExitRecord>, String>;
    async fn incomplete_before(
        &self,
        cutoff: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<CoopExitRecord>, String>;
    /// The most recent `limit` requests, newest first.
    async fn list(&self, limit: u32) -> Result<Vec<CoopExitRecord>, String>;
}

#[cfg(test)]
pub(crate) mod scenarios;
