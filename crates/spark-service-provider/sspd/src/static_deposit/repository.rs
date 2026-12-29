use std::collections::HashSet;

use bitcoin::Transaction;
use bitcoin::secp256k1::PublicKey;
use spark::services::TransferId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCredit {
    pub transfer_id: TransferId,
}

#[derive(Debug, Clone)]
pub struct StaticDepositClaimRecord {
    pub id: String,
    pub user_identity_public_key: PublicKey,
    pub txid: String,
    pub vout: u32,
    pub network: spark::Network,
    pub deposit_address: String,
    pub credit_amount_sats: u64,
    pub is_instant: bool,
    pub deposit_amount_sats: u64,
    pub encrypted_deposit_secret_key: String,
    pub quote_signature: String,
    pub user_signature: String,
    pub transfer_id: Option<String>,
    /// Stored before the operators are asked for the credit, so the worker can
    /// settle it if their answer is lost.
    pub pending_credit: Option<PendingCredit>,
    pub utxo_swap_id: Option<String>,
    /// Built with the claim, at the fee rate its fee check used.
    pub spend_tx: Transaction,
    pub signed_spend_transaction: Option<Transaction>,
    pub spend_broadcast_txid: Option<String>,
    pub spend_confirmed: bool,
    /// Set once the SSP gives up on an INSTANT claim whose deposit vanished before it
    /// confirmed.
    pub deposit_lost: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticDepositAddress {
    pub address: String,
    pub user_identity_public_key: PublicKey,
    pub user_signing_public_key: PublicKey,
    pub verifying_public_key: PublicKey,
}

/// Static deposit addresses as the coordinator confirmed them. sspd records an
/// address's user and keys so that it does not query the coordinator for them
/// again.
#[async_trait::async_trait]
pub trait StaticDepositAddressStore: Send + Sync {
    async fn get(&self, address: &str) -> Result<Option<StaticDepositAddress>, String>;

    /// Leaves an address the store already has unchanged.
    async fn insert(&self, address: &StaticDepositAddress) -> Result<(), String>;
}

impl StaticDepositClaimRecord {
    pub fn is_pending(&self) -> bool {
        self.pending_credit.is_some()
            || (self.transfer_id.is_some() && !self.spend_confirmed && !self.deposit_lost)
    }
}

#[async_trait::async_trait]
pub trait StaticDepositClaimStore: Send + Sync {
    async fn insert(&self, record: &StaticDepositClaimRecord) -> Result<(), String>;
    async fn get(&self, id: &str) -> Result<Option<StaticDepositClaimRecord>, String>;
    async fn get_by_utxo(
        &self,
        txid: &str,
        vout: u32,
    ) -> Result<Option<StaticDepositClaimRecord>, String>;
    /// Finds claims by their made credit only, not by a pending credit.
    async fn get_by_transfer_ids(
        &self,
        transfer_ids: &[String],
    ) -> Result<Vec<StaticDepositClaimRecord>, String>;
    /// Returns the given transfers that are a claim's credit, pending or made.
    async fn transfers_among(&self, transfer_ids: &[String]) -> Result<HashSet<String>, String>;
    /// Also forgets the pending credit.
    async fn set_transfer_id(&self, id: &str, transfer_id: &str) -> Result<(), String>;
    async fn delete(&self, id: &str) -> Result<(), String>;
    /// Also forgets the pending credit.
    async fn set_reserved(
        &self,
        id: &str,
        transfer_id: &str,
        utxo_swap_id: &str,
    ) -> Result<(), String>;
    /// Also forgets the pending credit.
    async fn set_signed_spend_transaction(
        &self,
        id: &str,
        transfer_id: &str,
        transaction: &Transaction,
    ) -> Result<(), String>;
    async fn set_spend_broadcast_txid(&self, id: &str, txid: &str) -> Result<(), String>;
    async fn set_spend_confirmed(&self, id: &str) -> Result<(), String>;
    async fn set_deposit_lost(&self, id: &str) -> Result<(), String>;
    /// The claims for which [`StaticDepositClaimRecord::is_pending`] holds.
    async fn pending(&self) -> Result<Vec<StaticDepositClaimRecord>, String>;
}

#[derive(Debug, Clone)]
pub struct InstantStaticDepositQuoteRecord {
    pub id: String,
    pub txid: String,
    pub vout: u32,
    pub network: spark::Network,
    pub deposit_amount_sats: u64,
    pub credit_amount_sats: u64,
    pub destination_address: String,
    pub quote_signature: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[async_trait::async_trait]
pub trait InstantStaticDepositQuoteStore: Send + Sync {
    async fn insert(&self, record: &InstantStaticDepositQuoteRecord) -> Result<(), String>;
    async fn get(&self, id: &str) -> Result<Option<InstantStaticDepositQuoteRecord>, String>;
    async fn delete_created_before(
        &self,
        time: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String>;
}

#[cfg(test)]
pub(crate) mod scenarios;
