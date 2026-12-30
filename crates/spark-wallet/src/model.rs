use std::fmt::Display;

use bitcoin::{Transaction, hashes::sha256, secp256k1::PublicKey};
use platform_utils::time::{Duration, SystemTime, UNIX_EPOCH};
use serde::{Deserialize, Serialize};
use spark::{
    Network,
    address::SparkAddress,
    operator::rpc::spark::{
        InvoiceResponse, InvoiceStatus, WalletSetting,
        invoice_response::TransferType as InvoiceTransferType,
    },
    services::{
        ExitSpeed, LightningSendPayment, Preimage, PreimageRequestStatus,
        PreimageRequestWithTransfer, TokenTransaction, Transfer, TransferId, TransferLeaf,
        TransferStatus, TransferType, WithdrawalAddress,
    },
    ssp::{SspTransfer, SspUserRequest},
    token::TokenMetadata,
    tree::{
        AutoOptimizationEvent, Leaves, LeavesReservation, SigningKeyshare, TargetAmounts, TreeNode,
        TreeNodeId,
    },
    utils::paging::PagingFilter,
};

use crate::SparkWalletError;

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum WalletEvent {
    DepositConfirmed(TreeNodeId),
    StreamConnected,
    StreamDisconnected,
    Synced,
    TransferClaimed(WalletTransfer),
    TransferClaimStarting(WalletTransfer),
    TokenTransaction(TokenTransaction),
    /// Auto-optimization lifecycle event.
    AutoOptimization(AutoOptimizationEvent),
    /// The leaf pool gained leaves, which may need exit chains collected.
    ///
    /// A hint rather than a guarantee: the channel drops events when a listener
    /// lags, and collection reads which leaves lack a chain rather than which
    /// ones arrived, so a dropped event costs latency and nothing else. Carries
    /// no ids for the same reason.
    LeavesAdded,
    /// The data a unilateral exit is built from changed, leaving an exit state
    /// exported earlier out of date.
    ExitStateChanged,
}

impl Display for WalletEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WalletEvent::TransferClaimed(transfer) => {
                write!(f, "TransferClaimed({})", transfer.id)
            }
            WalletEvent::TransferClaimStarting(transfer) => {
                write!(f, "TransferClaimStarting({})", transfer.id)
            }
            WalletEvent::TokenTransaction(transaction) => {
                write!(f, "TokenTransaction({})", transaction.hash)
            }
            WalletEvent::AutoOptimization(event) => {
                write!(f, "AutoOptimization({event:?})")
            }
            _ => write!(f, "{self:?}"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WalletInfo {
    pub identity_public_key: PublicKey,
    pub network: Network,
}

#[derive(Clone, Debug)]
pub struct WalletTransfer {
    pub id: TransferId,
    pub sender_id: PublicKey,
    pub receiver_id: PublicKey,
    pub status: TransferStatus,
    pub total_value_sat: u64,
    /// This wallet's part of a transfer with several receivers, such as a
    /// payment that also pays out fees. `None` when this wallet gets it all.
    pub own_share: Option<TransferShare>,
    pub expiry_time: Option<SystemTime>,
    pub leaves: Vec<WalletTransferLeaf>,
    pub created_at: Option<SystemTime>,
    pub updated_at: Option<SystemTime>,
    pub transfer_type: TransferType,
    pub direction: TransferDirection,
    pub user_request: Option<SspUserRequest>,
    /// Whether the SSP could not be asked about this transfer, so an unset
    /// `user_request` does not mean it has none.
    pub user_request_unknown: bool,
    pub spark_invoice: Option<String>,
    pub htlc_preimage_request: Option<PreimageRequest>,
    pub is_ssp_transfer: bool,
    /// The underlying `Transfer` this projection was built from. Held in-memory
    /// so callers can re-claim the transfer via `SparkWallet::process_transfer`
    /// without an extra operator round-trip. Boxed to keep `WalletTransfer`'s
    /// stack footprint small (it's carried inside `WalletEvent` variants on
    /// the broadcast channel hot-path).
    pub(crate) raw: Box<Transfer>,
}

impl WalletTransfer {
    pub fn from_transfer(
        value: Transfer,
        ssp_transfer: Option<SspTransfer>,
        htlc_preimage_request: Option<PreimageRequest>,
        our_public_key: PublicKey,
        ssp_public_key: PublicKey,
    ) -> Self {
        let raw = Box::new(value.clone());
        let direction = if value.sender_identity_public_key == our_public_key {
            TransferDirection::Outgoing
        } else {
            TransferDirection::Incoming
        };
        let is_ssp_transfer = value.receiver_identity_public_key == ssp_public_key
            || value.sender_identity_public_key == ssp_public_key;
        let own_share = value
            .receiver(&our_public_key)
            .filter(|r| r.amount_sats < value.total_value)
            .map(|r| TransferShare {
                amount_sat: r.amount_sats,
                claimed: r.completed,
            });
        WalletTransfer {
            id: value.id,
            sender_id: value.sender_identity_public_key,
            receiver_id: value.receiver_identity_public_key,
            status: value.status,
            total_value_sat: value.total_value,
            own_share,
            expiry_time: value
                .expiry_time
                .and_then(|t| UNIX_EPOCH.checked_add(Duration::from_secs(t))),
            leaves: value.leaves.into_iter().map(Into::into).collect(),
            created_at: value
                .created_time
                .and_then(|t| UNIX_EPOCH.checked_add(Duration::from_secs(t))),
            updated_at: value
                .updated_time
                .and_then(|t| UNIX_EPOCH.checked_add(Duration::from_secs(t))),
            transfer_type: value.transfer_type,
            direction,
            user_request: ssp_transfer.and_then(|t| t.user_request),
            user_request_unknown: false,
            spark_invoice: value.spark_invoice,
            htlc_preimage_request,
            is_ssp_transfer,
            raw,
        }
    }

    pub(crate) fn raw(&self) -> &Transfer {
        &self.raw
    }

    /// What `receiver` gets of this transfer, when the operators show it.
    pub fn received_by(&self, receiver: &PublicKey) -> Option<u64> {
        self.raw
            .receivers
            .iter()
            .find(|r| r.identity_public_key == *receiver)
            .map(|r| r.amount_sats)
    }

    /// Whether `wallet` sends or receives any of this transfer. A wallet that only
    /// created the HODL invoice it pays does neither.
    pub(crate) fn involves(&self, wallet: &PublicKey) -> bool {
        self.sender_id == *wallet
            || self.receiver_id == *wallet
            || self.raw.receiver(wallet).is_some()
    }

    pub(crate) fn with_preimage_request(
        mut self,
        payment_hash: sha256::Hash,
        status: PreimageRequestStatus,
        preimage: Option<Preimage>,
    ) -> Self {
        self.htlc_preimage_request = Some(PreimageRequest {
            payment_hash,
            status,
            created_time: self.created_at.unwrap_or(UNIX_EPOCH),
            expiry_time: self.expiry_time.unwrap_or(UNIX_EPOCH),
            preimage,
        });
        self
    }

    /// This transfer as an HTLC, when it is a Lightning receive the SSP reports
    /// under `payment_hash` that still waits for its preimage.
    pub(crate) fn into_held_receive(self, payment_hash: &str) -> Option<Self> {
        let Some(SspUserRequest::LightningReceiveRequest(request)) = &self.user_request else {
            return None;
        };
        let held = self.direction == TransferDirection::Incoming
            && matches!(
                self.status,
                TransferStatus::SenderKeyTweakPending | TransferStatus::SenderInitiatedCoordinator
            )
            && request
                .invoice
                .payment_hash
                .eq_ignore_ascii_case(payment_hash);
        if !held {
            return None;
        }
        let payment_hash = payment_hash.parse().ok()?;
        Some(self.with_preimage_request(
            payment_hash,
            PreimageRequestStatus::WaitingForPreimage,
            None,
        ))
    }

    /// The same transfer at the status a successful claim leaves it in. Promotes
    /// the underlying `Transfer` alongside the projection, since that is what a
    /// caller re-claims from.
    pub(crate) fn claimed(mut self) -> Self {
        self.status = TransferStatus::Completed;
        self.raw.status = TransferStatus::Completed;
        if let Some(share) = &mut self.own_share {
            share.claimed = true;
        }
        self
    }

    pub fn from_preimage_request_with_transfer(
        value: PreimageRequestWithTransfer,
        our_public_key: PublicKey,
        ssp_public_key: PublicKey,
    ) -> Result<Self, SparkWalletError> {
        let transfer = Self::from_transfer(
            value.transfer.clone().ok_or(SparkWalletError::Generic(
                "Missing transfer in PreimageRequestWithTransfer".to_string(),
            ))?,
            None,
            Some(value.into()),
            our_public_key,
            ssp_public_key,
        );

        Ok(transfer)
    }
}

/// A receiver's part of a transfer with several receivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferShare {
    pub amount_sat: u64,
    /// Whether this receiver has claimed its part, whatever the others did.
    pub claimed: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct PreimageRequest {
    pub payment_hash: sha256::Hash,
    pub status: PreimageRequestStatus,
    pub created_time: SystemTime,
    pub expiry_time: SystemTime,
    pub preimage: Option<Preimage>,
}

impl From<PreimageRequestWithTransfer> for PreimageRequest {
    fn from(value: PreimageRequestWithTransfer) -> Self {
        PreimageRequest {
            payment_hash: value.payment_hash,
            status: value.status,
            created_time: value.created_time,
            expiry_time: value.expiry_time,
            preimage: value.preimage,
        }
    }
}

#[derive(Debug)]
pub struct PayLightningInvoiceResult {
    // The transfer associated with this lightinng payment.
    pub transfer: WalletTransfer,
    pub route: LightningSendRoute,
}

/// How the invoice of a Lightning send is paid.
#[derive(Debug)]
pub enum LightningSendRoute {
    /// By the transfer itself, sent to the invoice's Spark address.
    Spark,
    /// By the SSP over Lightning.
    Ssp(LightningSendPayment),
    /// By the SSP over Lightning, once a request for it to pay goes through:
    /// this one failed after the operators locked the leaves for the send.
    /// `SparkWallet::resume_lightning_send` asks again.
    SspRequestFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WalletTransferLeaf {
    pub leaf: WalletLeaf,
    pub secret_cipher: String,
    pub signature: String,
    pub intermediate_refund_tx: String,
}

impl From<TransferLeaf> for WalletTransferLeaf {
    fn from(value: TransferLeaf) -> Self {
        WalletTransferLeaf {
            leaf: value.leaf.into(),
            secret_cipher: hex::encode(value.secret_cipher),
            signature: value
                .signature
                .map(|s| hex::encode(s.serialize_compact()))
                .unwrap_or_default(),
            intermediate_refund_tx: hex::encode(bitcoin::consensus::serialize(
                &value.intermediate_refund_tx,
            )),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub struct WalletLeaves {
    pub available: Vec<WalletLeaf>,
    pub available_missing_from_operators: Vec<WalletLeaf>,
}

impl From<Leaves> for WalletLeaves {
    fn from(value: Leaves) -> Self {
        WalletLeaves {
            available: value.available.into_iter().map(Into::into).collect(),
            available_missing_from_operators: value
                .available_missing_from_operators
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }
}

impl WalletLeaves {
    pub fn available_balance(&self) -> u64 {
        self.available.iter().map(|leaf| leaf.value).sum()
    }
    pub fn missing_operators_balance(&self) -> u64 {
        self.available_missing_from_operators
            .iter()
            .map(|leaf| leaf.value)
            .sum()
    }
    pub fn balance(&self) -> u64 {
        self.available_balance()
            .saturating_add(self.missing_operators_balance())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub struct WalletLeaf {
    pub id: TreeNodeId,
    pub tree_id: String,
    pub value: u64,
    pub parent_node_id: Option<TreeNodeId>,
    pub node_tx: Transaction,
    pub refund_tx: Option<Transaction>,
    pub direct_tx: Option<Transaction>,
    pub direct_refund_tx: Option<Transaction>,
    pub direct_from_cpfp_refund_tx: Option<Transaction>,
    pub vout: u32,
    pub verifying_public_key: PublicKey,
    pub owner_identity_public_key: Option<PublicKey>,
    pub signing_keyshare: Option<SigningKeyshare>,
    pub status: String,
}

impl From<TreeNode> for WalletLeaf {
    fn from(value: TreeNode) -> Self {
        WalletLeaf {
            id: value.id,
            tree_id: value.tree_id,
            value: value.value,
            parent_node_id: value.parent_node_id,
            node_tx: value.node_tx,
            refund_tx: value.refund_tx,
            direct_tx: value.direct_tx,
            direct_refund_tx: value.direct_refund_tx,
            direct_from_cpfp_refund_tx: value.direct_from_cpfp_refund_tx,
            vout: value.vout,
            verifying_public_key: value.verifying_public_key,
            owner_identity_public_key: value.owner_identity_public_key,
            signing_keyshare: Some(value.signing_keyshare),
            status: format!("{:?}", value.status),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub enum TransferDirection {
    Incoming,
    Outgoing,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TokenBalance {
    pub balance: u128,
    pub token_metadata: TokenMetadata,
}

#[derive(Default)]
pub struct ListTokenTransactionsRequest {
    pub paging: Option<PagingFilter>,
    /// If not provided, will use our own public key
    pub owner_public_keys: Option<Vec<PublicKey>>,
    pub issuer_public_keys: Vec<PublicKey>,
    pub token_ids: Vec<String>,
    pub output_ids: Vec<String>,
}

#[derive(Default)]
pub struct ListTransfersRequest {
    pub paging: Option<PagingFilter>,
    pub transfer_ids: Vec<TransferId>,
}

/// Who a token transfer pays: a Spark address directly, or a Spark invoice the
/// wallet resolves into the same.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum TokenRecipient {
    Address {
        token_id: String,
        /// Amount in the token's base units.
        amount: u128,
        receiver_address: SparkAddress,
    },
    Invoice {
        invoice: String,
        /// Amount in the token's base units. Required when the invoice encodes no
        /// amount, ignored when it does.
        amount: Option<u128>,
    },
}

#[derive(Clone, Debug)]
pub enum FulfillSparkInvoiceResult {
    Transfer(Box<WalletTransfer>),
    TokenTransaction(Box<TokenTransaction>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QuerySparkInvoiceResult {
    pub invoice: String,
    pub status: SparkInvoiceStatus,
    pub transfer_type: Option<SparkInvoiceTransferType>,
}

impl TryFrom<InvoiceResponse> for QuerySparkInvoiceResult {
    type Error = SparkWalletError;
    fn try_from(value: InvoiceResponse) -> Result<Self, Self::Error> {
        Ok(QuerySparkInvoiceResult {
            invoice: value.invoice,
            status: InvoiceStatus::try_from(value.status)
                .map_err(|_| {
                    SparkWalletError::ValidationError("Invalid invoice status".to_string())
                })?
                .into(),
            transfer_type: value.transfer_type.map(TryInto::try_into).transpose()?,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum SparkInvoiceStatus {
    NotFound,
    Pending,
    Finalized,
    Returned,
    /// A payment exists for this invoice id, but the invoice the operators hold
    /// may name a different receiver, amount, payment kind or token than the one
    /// asked about. Compare the returned invoice before acting on the payment.
    MismatchedInvoicePending,
    MismatchedInvoiceFinalized,
    MismatchedInvoiceReturned,
}

impl From<InvoiceStatus> for SparkInvoiceStatus {
    fn from(value: InvoiceStatus) -> Self {
        match value {
            InvoiceStatus::NotFound => SparkInvoiceStatus::NotFound,
            InvoiceStatus::Pending => SparkInvoiceStatus::Pending,
            InvoiceStatus::Finalized => SparkInvoiceStatus::Finalized,
            InvoiceStatus::Returned => SparkInvoiceStatus::Returned,
            InvoiceStatus::MismatchedInvoicePending => SparkInvoiceStatus::MismatchedInvoicePending,
            InvoiceStatus::MismatchedInvoiceFinalized => {
                SparkInvoiceStatus::MismatchedInvoiceFinalized
            }
            InvoiceStatus::MismatchedInvoiceReturned => {
                SparkInvoiceStatus::MismatchedInvoiceReturned
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum SparkInvoiceTransferType {
    Transfer { transfer_id: TransferId },
    TokenTransfer { final_token_tx_hash: String },
}

impl TryFrom<InvoiceTransferType> for SparkInvoiceTransferType {
    type Error = SparkWalletError;
    fn try_from(value: InvoiceTransferType) -> Result<Self, Self::Error> {
        match value {
            InvoiceTransferType::SatsTransfer(transfer) => Ok(SparkInvoiceTransferType::Transfer {
                transfer_id: TransferId::from_bytes(transfer.transfer_id.try_into().map_err(
                    |e| {
                        SparkWalletError::ValidationError(format!(
                            "Failed to convert id bytes to UUID: {e:?}"
                        ))
                    },
                )?),
            }),

            InvoiceTransferType::TokenTransfer(transfer) => {
                Ok(SparkInvoiceTransferType::TokenTransfer {
                    final_token_tx_hash: hex::encode(transfer.final_token_transaction_hash),
                })
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WalletSettings {
    pub private_enabled: bool,

    /// The identity public key that may read this wallet in addition to its
    /// owner, or `None` when no such key is designated.
    pub master_identity_public_key: Option<PublicKey>,
}

impl TryFrom<WalletSetting> for WalletSettings {
    type Error = SparkWalletError;
    fn try_from(value: WalletSetting) -> Result<Self, Self::Error> {
        Ok(WalletSettings {
            private_enabled: value.private_enabled,
            master_identity_public_key: value
                .master_identity_public_key
                .map(|key| {
                    PublicKey::from_slice(&key).map_err(|_| {
                        SparkWalletError::ValidationError(
                            "Invalid master identity public key".to_string(),
                        )
                    })
                })
                .transpose()?,
        })
    }
}

/// Specifies how to update the identity public key that may read the wallet in
/// addition to its owner.
#[derive(Clone, Debug)]
pub enum MasterIdentityPublicKeyUpdate {
    /// Designate `key` as the wallet's master identity public key, replacing
    /// any previously designated key.
    Set(PublicKey),
    /// Remove the designated master identity public key, if any.
    Clear,
}

pub(crate) struct WithdrawInnerParams<'a> {
    pub address: WithdrawalAddress,
    pub exit_speed: ExitSpeed,
    pub leaves_reservation: &'a LeavesReservation,
    pub target_amounts: Option<&'a TargetAmounts>,
    pub fee_sats: u64,
    pub fee_quote_id: String,
    pub transfer_id: Option<TransferId>,
}

#[cfg(test)]
mod tests;
