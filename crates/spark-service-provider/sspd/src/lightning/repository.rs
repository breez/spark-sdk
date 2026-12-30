use bitcoin::OutPoint;
use bitcoin::hashes::sha256;
use bitcoin::secp256k1::PublicKey;
use spark::services::{Preimage, TransferId};

use super::node::LightningPaymentId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendPaymentStatus {
    Pending,
    Succeeded,
    /// The payment failed, or was never made.
    Failed,
}

#[derive(Debug, Clone)]
pub struct LightningSendRecord {
    pub id: String,
    pub user_identity_public_key: PublicKey,
    pub encoded_invoice: String,
    pub payment_hash: sha256::Hash,
    pub amount_sats: u64,
    pub fee_sats: u64,
    pub user_transfer_id: TransferId,
    /// Where a refund the user signed before the send pays, should they take a leaf
    /// on chain.
    pub htlc_address: String,
    pub idempotency_key: Option<String>,
    pub ln_payment_id: Option<LightningPaymentId>,
    pub preimage: Option<Preimage>,
    pub payment_status: SendPaymentStatus,
    pub leaves_claimed: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl LightningSendRecord {
    pub fn is_complete(&self) -> bool {
        match self.payment_status {
            SendPaymentStatus::Failed => true,
            SendPaymentStatus::Succeeded => self.leaves_claimed,
            SendPaymentStatus::Pending => false,
        }
    }
}

/// A confirmed, unspent output paying the HTLC of a send whose preimage the SSP holds.
#[derive(Debug, Clone)]
pub struct HtlcOutput {
    pub send_id: String,
    pub user_identity_public_key: PublicKey,
    pub preimage: Preimage,
    pub sweep_address: Option<String>,
    pub outpoint: OutPoint,
    pub value_sats: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldInvoiceStatus {
    Pending,
    Settled,
    Cancelled,
    /// The node failed the held payment back after the leaves were handed over.
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiveState {
    AwaitingPayment,
    AwaitingClaimOrReturn,
    ReadyToSettle,
    Settled,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone)]
pub struct LightningReceiveRecord {
    pub id: String,
    /// The receiver.
    pub user_identity_public_key: PublicKey,
    /// The identity that asked for the invoice, which need not be the receiver.
    pub requester_identity_public_key: PublicKey,
    pub payment_hash: sha256::Hash,
    /// What the invoice asks for, `0` for an invoice that names no amount.
    pub amount_sats: u64,
    pub encoded_invoice: String,
    /// The SSP's transfer to the receiver. The SSP records the transfer's id
    /// before it makes the transfer.
    pub transfer_id: Option<TransferId>,
    /// What that transfer hands over: the held payment decides it for an invoice
    /// that names no amount.
    pub transfer_amount_sats: Option<u64>,
    pub preimage: Option<Preimage>,
    pub invoice_status: HoldInvoiceStatus,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// `None` for a description-hash invoice.
    pub memo: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl LightningReceiveRecord {
    pub fn state(&self) -> ReceiveState {
        match self.invoice_status {
            HoldInvoiceStatus::Settled => ReceiveState::Settled,
            HoldInvoiceStatus::Cancelled => ReceiveState::Cancelled,
            HoldInvoiceStatus::Failed => ReceiveState::Failed,
            HoldInvoiceStatus::Pending => {
                if self.preimage.is_some() {
                    ReceiveState::ReadyToSettle
                } else if self.transfer_id.is_some() {
                    ReceiveState::AwaitingClaimOrReturn
                } else {
                    ReceiveState::AwaitingPayment
                }
            }
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.invoice_status != HoldInvoiceStatus::Pending
    }
}

#[async_trait::async_trait]
pub trait LightningStore: Send + Sync {
    async fn insert_send(&self, record: &LightningSendRecord) -> Result<(), String>;
    async fn set_send_payment_id(
        &self,
        id: &str,
        ln_payment_id: &LightningPaymentId,
    ) -> Result<(), String>;
    async fn set_send_succeeded(&self, id: &str, preimage: &Preimage) -> Result<(), String>;
    async fn set_send_failed(&self, id: &str) -> Result<(), String>;
    async fn set_send_leaves_claimed(&self, id: &str) -> Result<(), String>;
    async fn get_send(&self, id: &str) -> Result<Option<LightningSendRecord>, String>;
    async fn get_send_by_idempotency_key(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<LightningSendRecord>, String>;
    async fn get_send_by_transfer_id(
        &self,
        transfer_id: &TransferId,
    ) -> Result<Option<LightningSendRecord>, String>;
    async fn get_sends_by_transfer_ids(
        &self,
        transfer_ids: &[TransferId],
    ) -> Result<Vec<LightningSendRecord>, String>;
    async fn get_unfailed_send_by_payment_hash(
        &self,
        payment_hash: &sha256::Hash,
    ) -> Result<Option<LightningSendRecord>, String>;
    /// The sends that are not [`LightningSendRecord::is_complete`].
    async fn pending_sends(&self) -> Result<Vec<LightningSendRecord>, String>;
    async fn unswept_htlc_outputs(&self) -> Result<Vec<HtlcOutput>, String>;
    async fn set_htlc_sweep_address(&self, send_id: &str, address: &str) -> Result<(), String>;

    async fn insert_receive(&self, record: &LightningReceiveRecord) -> Result<(), String>;
    async fn set_receive_handover(
        &self,
        id: &str,
        transfer_id: &TransferId,
        amount_sats: u64,
    ) -> Result<(), String>;
    async fn clear_receive_handover(&self, id: &str) -> Result<(), String>;
    async fn set_receive_preimage(&self, id: &str, preimage: &Preimage) -> Result<(), String>;
    async fn set_receive_invoice_status(
        &self,
        id: &str,
        status: HoldInvoiceStatus,
    ) -> Result<(), String>;
    async fn get_receive(&self, id: &str) -> Result<Option<LightningReceiveRecord>, String>;
    async fn get_receive_by_payment_hash(
        &self,
        payment_hash: &sha256::Hash,
    ) -> Result<Option<LightningReceiveRecord>, String>;
    async fn get_receives_by_transfer_ids(
        &self,
        transfer_ids: &[TransferId],
    ) -> Result<Vec<LightningReceiveRecord>, String>;
    async fn pending_receives(&self) -> Result<Vec<LightningReceiveRecord>, String>;
    /// Pending receives without a handover whose invoice has one of `payment_hashes`.
    async fn unhanded_receives(
        &self,
        payment_hashes: &[sha256::Hash],
    ) -> Result<Vec<LightningReceiveRecord>, String>;
    /// Pending receives with a handover.
    async fn handing_over_receives(&self) -> Result<Vec<LightningReceiveRecord>, String>;
    /// At most `limit` pending receives without a handover whose invoice expired
    /// before `time`.
    async fn unhanded_receives_expired_before(
        &self,
        time: chrono::DateTime<chrono::Utc>,
        limit: i64,
    ) -> Result<Vec<LightningReceiveRecord>, String>;
}

#[cfg(test)]
pub(crate) mod scenarios;
