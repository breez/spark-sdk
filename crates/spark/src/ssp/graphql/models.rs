use crate::ssp::graphql::queries::claim_static_deposit::ClaimStaticDepositClaimStaticDeposit;
use crate::ssp::graphql::queries::complete_coop_exit::{
    CoopExitRequestFragment as CompleteCoopExitCoopExitRequestFragment,
    CurrencyAmountFragment as CompleteCoopExitCurrencyAmountFragment,
    TransferFragment as CompleteCoopExitTransferFragment,
    TransferFragmentUserRequest as CompleteCoopExitUserRequestFragment,
    TransferFragmentUserRequestOn as CompleteCoopExitUserRequestFragmentOn,
};
use crate::ssp::graphql::queries::coop_exit_fee_quote::{
    CoopExitFeeQuoteCoopExitFeeQuoteQuote,
    CurrencyAmountFragment as CoopExitFeeQuoteCurrencyAmountFragment,
};
use crate::ssp::graphql::queries::create_claim_instant_static_deposit::CreateClaimInstantStaticDepositCreateClaimInstantStaticDeposit;
use crate::ssp::graphql::queries::create_instant_static_deposit_quote::{
    CreateInstantStaticDepositQuoteCreateInstantStaticDepositQuote,
    CreateInstantStaticDepositQuoteCreateInstantStaticDepositQuoteFulfillmentPlans,
    CreateInstantStaticDepositQuoteCreateInstantStaticDepositQuoteQuote,
    CurrencyAmountFragment as CreateInstantStaticDepositQuoteCurrencyAmountFragment,
};
use crate::ssp::graphql::queries::leaves_swap_fee_estimate::CurrencyAmountFragment as LeavesSwapFeeEstimateCurrencyAmountFragment;
use crate::ssp::graphql::queries::lightning_send_fee_estimate::CurrencyAmountFragment as LightningSendFeeEstimateCurrencyAmountFragment;
use crate::ssp::graphql::queries::request_coop_exit::{
    CoopExitRequestFragment as RequestCoopExitCoopExitRequestFragment,
    CurrencyAmountFragment as RequestCoopExitCurrencyAmountFragment,
    TransferFragment as RequestCoopExitTransferFragment,
    TransferFragmentUserRequest as RequestCoopExitUserRequestFragment,
    TransferFragmentUserRequestOn as RequestCoopExitUserRequestFragmentOn,
};
use crate::ssp::graphql::queries::request_coop_exit_with_silent_payment_proof::{
    CoopExitRequestFragment as RequestCoopExitWithProofCoopExitRequestFragment,
    CurrencyAmountFragment as RequestCoopExitWithProofCurrencyAmountFragment,
    RequestCoopExitWithSilentPaymentProofRequestCoopExitRequestSilentPaymentProof,
    TransferFragment as RequestCoopExitWithProofTransferFragment,
    TransferFragmentUserRequest as RequestCoopExitWithProofUserRequestFragment,
    TransferFragmentUserRequestOn as RequestCoopExitWithProofUserRequestFragmentOn,
};
use crate::ssp::graphql::queries::request_lightning_receive::{
    CurrencyAmountFragment as RequestLightningReceiveCurrencyAmountFragment,
    InvoiceFragment as RequestLightningReceiveInvoiceFragment,
    LightningReceiveRequestFragment as RequestLightningReceiveLightningReceiveRequestFragment,
    TransferFragment as RequestLightningReceiveTransferFragment,
    TransferFragmentUserRequest as RequestLightningReceiveUserRequestFragment,
    TransferFragmentUserRequestOn as RequestLightningReceiveUserRequestFragmentOn,
};
use crate::ssp::graphql::queries::request_lightning_send::{
    CurrencyAmountFragment as RequestLightningSendCurrencyAmountFragment,
    LightningSendRequestFragment as RequestLightningSendLightningSendRequestFragment,
    TransferFragment as RequestLightningSendTransferFragment,
    TransferFragmentUserRequest as RequestLightningSendUserRequestFragment,
    TransferFragmentUserRequestOn as RequestLightningSendUserRequestFragmentOn,
};
use crate::ssp::graphql::queries::request_swap::{
    CurrencyAmountFragment as RequestSwapCurrencyAmountFragment,
    LeavesSwapRequestFragment as RequestSwapLeavesSwapRequestFragment,
    SwapLeafFragment as RequestSwapSwapLeafFragment,
    TransferFragment as RequestSwapTransferFragment,
    TransferFragmentUserRequest as RequestSwapUserRequestFragment,
    TransferFragmentUserRequestOn as RequestSwapUserRequestFragmentOn,
};
use crate::ssp::graphql::queries::static_deposit_quote::StaticDepositQuoteStaticDepositQuote;
use crate::ssp::graphql::queries::transfers::{
    ClaimStaticDepositFragment as TransfersClaimStaticDepositFragment,
    ClaimStaticDepositStatus as TransfersClaimStaticDepositStatus,
    CoopExitRequestFragment as TransfersCoopExitRequestFragment,
    CurrencyAmountFragment as TransferCurrencyAmountFragment, FullTransferFragment,
    InvoiceFragment as TransfersInvoiceFragment,
    LeavesSwapRequestFragment as TransfersLeavesSwapRequestFragment,
    LightningReceiveRequestFragment as TransfersLightningReceiveRequestFragment,
    LightningSendRequestFragment as TransfersLightningSendRequestFragment,
    SwapLeafFragment as TransfersSwapLeafFragment, TransferFragment as TransfersTransferFragment,
    TransferFragmentUserRequest as TransfersTransferFragmentUserRequest,
    TransferFragmentUserRequestOn as TransfersTransferFragmentUserRequestOn,
    UserRequestFragment as TransferUserRequestFragment,
};
use crate::ssp::graphql::queries::user_request::{
    CoopExitRequestFragment as UserRequestCoopExitRequestFragment,
    CurrencyAmountFragment as UserRequestCurrencyAmountFragment,
    InvoiceFragment as UserRequestInvoiceFragment,
    LeavesSwapRequestFragment as UserRequestLeavesSwapRequestFragment,
    LightningReceiveRequestFragment as UserRequestLightningReceiveRequestFragment,
    LightningSendRequestFragment as UserRequestLightningSendRequestFragment,
    SwapLeafFragment as UserRequestSwapLeafFragment,
    TransferFragment as UserRequestTransferFragment,
    TransferFragmentUserRequest as UserRequestTransferFragmentUserRequest,
    TransferFragmentUserRequestOn as UserRequestTransferFragmentUserRequestOn,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use crate::ssp::graphql::queries::claim_static_deposit::ClaimStaticDepositInput;
pub use crate::ssp::graphql::queries::create_claim_instant_static_deposit::CreateClaimInstantStaticDepositInput;
pub use crate::ssp::graphql::queries::request_coop_exit::RequestCoopExitInput;
pub use crate::ssp::graphql::queries::request_lightning_receive::RequestLightningReceiveInput;
pub use crate::ssp::graphql::queries::request_lightning_send::RequestLightningSendInput;
pub use crate::ssp::graphql::queries::request_swap::RequestSwapInput;
pub use crate::ssp::graphql::queries::request_swap::UserLeafInput;

/// Config for creating a `GraphQLClient`
#[derive(Debug, Clone)]
pub(crate) struct GraphQLClientConfig {
    /// Base URL for the GraphQL API
    pub base_url: String,
    /// Schema endpoint path (defaults to "graphql/spark/2025-03-19")
    pub schema_endpoint: Option<String>,
    pub retry_config: crate::ssp::RetryConfig,
}

/// Bitcoin network enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BitcoinNetwork {
    Mainnet,
    Testnet,
    Signet,
    Regtest,
}

/// Currency unit enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CurrencyUnit {
    Bitcoin,
    Satoshi,
    Millisatoshi,
    Usd,
    Mxn,
    Php,
    Eur,
    Gbp,
    Inr,
    Brl,
    Cad,
    Dkk,
    Hkd,
    Idr,
    Myr,
    Sgd,
    Thb,
    Vnd,
    Ngn,
    Zar,
    Kes,
    Tzs,
    Ugx,
    Bwp,
    Xof,
    Xaf,
    Mwk,
    Rwf,
    Zmw,
    Aed,
    Gtq,
    Usdt,
    Usdc,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Coop exit request status enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SparkCoopExitRequestStatus {
    Initiated,
    CompleteRequestReceived,
    InboundTransferChecked,
    TxBroadcasted,
    OnChainTxConfirmed,
    InboundTransferClaimingFailed,
    Succeeded,
    ExpiringScheduled,
    ExpiringFailed,
    Expired,
    FailingScheduled,
    FailingFailed,
    Failed,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Where a cooperative exit sits relative to the SSP taking responsibility for
/// the on-chain payout.
///
/// The exit's funds leave the wallet when the transfer commits, but the payout
/// is broadcast only by the SSP, and only once it has been asked to. Until then
/// the withdrawal is neither done nor safely abandonable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoopExitAcceptance {
    /// The SSP has not taken the payout on. Nothing will be broadcast until the
    /// completion request reaches it.
    AwaitingCompletion,
    /// The SSP owns the payout from here, whether or not it is on chain yet.
    Accepted,
    /// The exit will not pay out.
    Failed,
}

impl SparkCoopExitRequestStatus {
    /// Whether the SSP has taken responsibility for broadcasting the payout.
    ///
    /// An unrecognised status reads as `AwaitingCompletion`: treating an exit as
    /// unfinished costs a redundant completion request, treating an unfinished
    /// one as accepted strands the funds.
    pub fn acceptance(self) -> CoopExitAcceptance {
        match self {
            Self::CompleteRequestReceived
            | Self::InboundTransferChecked
            | Self::TxBroadcasted
            | Self::OnChainTxConfirmed
            | Self::Succeeded => CoopExitAcceptance::Accepted,
            Self::InboundTransferClaimingFailed
            | Self::ExpiringFailed
            | Self::Expired
            | Self::FailingFailed
            | Self::Failed => CoopExitAcceptance::Failed,
            // Scheduled, not settled: the provider has queued the exit to be
            // given up on, and still completes one that is asked for before
            // that runs.
            Self::Initiated | Self::ExpiringScheduled | Self::FailingScheduled | Self::Unknown => {
                CoopExitAcceptance::AwaitingCompletion
            }
        }
    }
}

/// Leaves swap request status enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SparkLeavesSwapRequestStatus {
    Created,
    InboundTransferVerified,
    InboundTransferVerifyingFailed,
    OutboundTransferSent,
    OutboundTransferSendingFailed,
    TransfersCompletingScheduled,
    OutboundTransferCompleted,
    OutboundTransferCompletingFailed,
    InboundTransferClaimingFailed,
    RequestFailingFromVerifyingScheduled,
    RequestFailingFromSendingScheduled,
    RequestFailingFromVerifyingFailed,
    RequestFailingFromSendingFailed,
    Succeeded,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Lightning receive request status enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LightningReceiveRequestStatus {
    InvoiceCreated,
    HtlcReceived,
    TransferCreated,
    TransferCreationFailed,
    PaymentPreimagePending,
    PaymentPreimageRecovered,
    PaymentPreimageQueryingFailed,
    PaymentPreimageRecoveringFailed,
    TransferCanceled,
    HtlcFailed,
    LightningPaymentReceived,
    TransferFailed,
    TransferCompleted,
    RefundSigningCommitmentsQueryingFailed,
    RefundSigningFailed,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Lightning send request status enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LightningSendRequestStatus {
    Created,
    UserTransferValidationFailed,
    LightningPaymentInitiated,
    LightningPaymentFailed,
    LightningPaymentSucceeded,
    PreimageProvided,
    PreimageProvidingFailed,
    TransferCompleted,
    TransferFailed,
    PendingUserSwapReturn,
    UserSwapReturned,
    UserSwapReturnFailed,
    RequestValidated,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Whether a partner token resolved to a fee attribution, and if not, why.
/// Advisory: the markup actually applied is in the signed manifest's fees.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SparkFeeAttributionStatus {
    NotProvided,
    Attributed,
    TokenInvalid,
    UnknownPartner,
    UnknownAffiliate,
    AffiliateDisabled,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Exit speed enum for cooperative exits
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExitSpeed {
    Fast,
    Medium,
    Slow,
}

/// Claim static deposit request type enum
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClaimStaticDepositRequestType {
    FixedAmount,
    MaxFee,
}

/// Webhook event type for SSP wallet webhooks
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SparkWalletWebhookEventType {
    SparkLightningReceiveFinished,
    SparkLightningSendFinished,
    SparkCoopExitFinished,
    SparkStaticDepositFinished,
    #[serde(skip_serializing)]
    Unknown(String),
}

impl<'de> serde::Deserialize<'de> for SparkWalletWebhookEventType {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        match s.as_str() {
            "SPARK_LIGHTNING_RECEIVE_FINISHED" => Ok(Self::SparkLightningReceiveFinished),
            "SPARK_LIGHTNING_SEND_FINISHED" => Ok(Self::SparkLightningSendFinished),
            "SPARK_COOP_EXIT_FINISHED" => Ok(Self::SparkCoopExitFinished),
            "SPARK_STATIC_DEPOSIT_FINISHED" => Ok(Self::SparkStaticDepositFinished),
            other => Ok(Self::Unknown(other.to_string())),
        }
    }
}

/// Webhook entry from the SSP
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookEntry {
    pub webhook_id: String,
    pub url: String,
    pub event_types: Vec<SparkWalletWebhookEventType>,
}

/// `GetChallengeOutput` response
#[derive(Debug, Clone, Deserialize)]
pub struct GetChallengeOutput {
    pub protected_challenge: String,
}

/// `VerifyChallengeOutput` response
#[derive(macros::RedactedDebug, Clone, Deserialize)]
pub struct VerifyChallengeOutput {
    #[redact]
    pub session_token: String,
    pub valid_until: DateTime<Utc>,
}

/// Lightning invoice structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(RequestLightningReceiveInvoiceFragment)]
#[macros::derive_from(UserRequestInvoiceFragment)]
#[macros::derive_from(TransfersInvoiceFragment)]
pub struct LightningInvoice {
    pub encoded_invoice: String,
    pub bitcoin_network: BitcoinNetwork,
    pub payment_hash: String,
    pub amount: CurrencyAmount,
    pub created_at: DateTime<Utc>,
    pub invoice_expired_at: DateTime<Utc>,
    pub memo: Option<String>,
}

/// Currency amount structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(CompleteCoopExitCurrencyAmountFragment)]
#[macros::derive_from(CoopExitFeeQuoteCurrencyAmountFragment)]
#[macros::derive_from(CreateInstantStaticDepositQuoteCurrencyAmountFragment)]
#[macros::derive_from(LeavesSwapFeeEstimateCurrencyAmountFragment)]
#[macros::derive_from(LightningSendFeeEstimateCurrencyAmountFragment)]
#[macros::derive_from(RequestCoopExitCurrencyAmountFragment)]
#[macros::derive_from(RequestCoopExitWithProofCurrencyAmountFragment)]
#[macros::derive_from(RequestSwapCurrencyAmountFragment)]
#[macros::derive_from(RequestLightningReceiveCurrencyAmountFragment)]
#[macros::derive_from(RequestLightningSendCurrencyAmountFragment)]
#[macros::derive_from(TransferCurrencyAmountFragment)]
#[macros::derive_from(UserRequestCurrencyAmountFragment)]
pub struct CurrencyAmount {
    pub original_value: u64,
    pub original_unit: CurrencyUnit,
    pub preferred_currency_unit: CurrencyUnit,
    pub preferred_currency_value_rounded: u64,
}

impl Default for CurrencyAmount {
    fn default() -> Self {
        Self {
            original_value: 0,
            original_unit: CurrencyUnit::Satoshi,
            preferred_currency_unit: CurrencyUnit::Satoshi,
            preferred_currency_value_rounded: 0,
        }
    }
}

/// Transfer structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(CompleteCoopExitTransferFragment)]
#[macros::derive_from(RequestCoopExitTransferFragment)]
#[macros::derive_from(RequestCoopExitWithProofTransferFragment)]
#[macros::derive_from(RequestSwapTransferFragment)]
#[macros::derive_from(RequestLightningReceiveTransferFragment)]
#[macros::derive_from(RequestLightningSendTransferFragment)]
#[macros::derive_from(UserRequestTransferFragment)]
#[macros::derive_from(TransfersTransferFragment)]
pub struct Transfer {
    pub total_amount: CurrencyAmount,
    pub spark_id: Option<String>,
    pub user_request: Option<UserRequest>,
}

/// `UserRequest` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(CompleteCoopExitUserRequestFragment)]
#[macros::derive_from(RequestCoopExitUserRequestFragment)]
#[macros::derive_from(RequestCoopExitWithProofUserRequestFragment)]
#[macros::derive_from(RequestSwapUserRequestFragment)]
#[macros::derive_from(RequestLightningReceiveUserRequestFragment)]
#[macros::derive_from(RequestLightningSendUserRequestFragment)]
#[macros::derive_from(UserRequestTransferFragmentUserRequest)]
#[macros::derive_from(TransfersTransferFragmentUserRequest)]
pub struct UserRequest {
    pub id: String,
    pub on: TransferFragmentUserRequestOn,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq)]
pub enum TransferFragmentUserRequestOn {
    ClaimStaticDeposit,
    CoopExitRequest,
    LeavesSwapRequest,
    LightningReceiveRequest,
    LightningSendRequest,
}

macro_rules! impl_from_user_request_on {
    ($source:ty) => {
        impl From<$source> for TransferFragmentUserRequestOn {
            fn from(src: $source) -> Self {
                match src {
                    <$source>::ClaimStaticDeposit => Self::ClaimStaticDeposit,
                    <$source>::CoopExitRequest => Self::CoopExitRequest,
                    <$source>::LeavesSwapRequest => Self::LeavesSwapRequest,
                    <$source>::LightningReceiveRequest => Self::LightningReceiveRequest,
                    <$source>::LightningSendRequest => Self::LightningSendRequest,
                }
            }
        }
    };
}

impl_from_user_request_on!(RequestCoopExitUserRequestFragmentOn);
impl_from_user_request_on!(RequestCoopExitWithProofUserRequestFragmentOn);
impl_from_user_request_on!(RequestSwapUserRequestFragmentOn);
impl_from_user_request_on!(RequestLightningReceiveUserRequestFragmentOn);
impl_from_user_request_on!(RequestLightningSendUserRequestFragmentOn);
impl_from_user_request_on!(UserRequestTransferFragmentUserRequestOn);
impl_from_user_request_on!(CompleteCoopExitUserRequestFragmentOn);
impl_from_user_request_on!(TransfersTransferFragmentUserRequestOn);

//#[macros::derive_from(TransferTransferFragment)]
#[macros::derive_from(FullTransferFragment)]
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SspTransfer {
    pub total_amount: CurrencyAmount,
    pub spark_id: Option<String>,
    pub user_request: Option<SspUserRequest>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub enum SspUserRequest {
    ClaimStaticDeposit(ClaimStaticDepositInfo),
    CoopExitRequest(CoopExitRequest),
    LeavesSwapRequest(LeavesSwapRequest),
    LightningReceiveRequest(LightningReceiveRequest),
    LightningSendRequest(LightningSendRequest),
}

impl From<TransferUserRequestFragment> for SspUserRequest {
    fn from(src: TransferUserRequestFragment) -> Self {
        match src {
            TransferUserRequestFragment::ClaimStaticDeposit(inner) => {
                Self::ClaimStaticDeposit(inner.into())
            }
            TransferUserRequestFragment::CoopExitRequest(inner) => {
                Self::CoopExitRequest(inner.into())
            }
            TransferUserRequestFragment::LeavesSwapRequest(inner) => {
                Self::LeavesSwapRequest(inner.into())
            }
            TransferUserRequestFragment::LightningReceiveRequest(inner) => {
                Self::LightningReceiveRequest(inner.into())
            }
            TransferUserRequestFragment::LightningSendRequest(inner) => {
                Self::LightningSendRequest(inner.into())
            }
        }
    }
}

impl SspUserRequest {
    pub fn get_lightning_invoice(&self) -> Option<String> {
        let invoice = match self {
            SspUserRequest::LightningReceiveRequest(request) => {
                Some(request.invoice.encoded_invoice.clone())
            }
            SspUserRequest::LightningSendRequest(request) => Some(request.encoded_invoice.clone()),
            _ => None,
        };
        invoice.map(|i| i.to_lowercase())
    }

    pub fn get_lightning_preimage(&self) -> Option<String> {
        match self {
            SspUserRequest::LightningReceiveRequest(request) => {
                request.lightning_receive_payment_preimage.clone()
            }
            SspUserRequest::LightningSendRequest(request) => {
                request.lightning_send_payment_preimage.clone()
            }
            _ => None,
        }
    }
}

#[macros::derive_from(TransfersClaimStaticDepositFragment)]
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ClaimStaticDepositInfo {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub network: BitcoinNetwork,
    pub deposit_amount: CurrencyAmount,
    pub deposit_status: ClaimStaticDepositStatus,
    pub credit_amount: CurrencyAmount,
    pub max_fee: CurrencyAmount,
    pub transaction_id: String,
    pub output_index: i64,
    pub bitcoin_network: BitcoinNetwork,
    pub transfer_spark_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClaimStaticDepositStatus {
    Created,
    TransferCreated,
    TransferCreationFailed,
    TransferCompleted,
    UtxoSwappingFailed,
    SpendTxCreated,
    SpendTxBroadcast,
    SpendTxConfirmed,
    #[serde(other, skip_serializing)]
    Unknown,
}

impl From<TransfersClaimStaticDepositStatus> for ClaimStaticDepositStatus {
    fn from(value: TransfersClaimStaticDepositStatus) -> Self {
        match value {
            TransfersClaimStaticDepositStatus::CREATED => ClaimStaticDepositStatus::Created,
            TransfersClaimStaticDepositStatus::TRANSFER_CREATED => {
                ClaimStaticDepositStatus::TransferCreated
            }
            TransfersClaimStaticDepositStatus::TRANSFER_CREATION_FAILED => {
                ClaimStaticDepositStatus::TransferCreationFailed
            }
            TransfersClaimStaticDepositStatus::UTXO_SWAPPING_FAILED => {
                ClaimStaticDepositStatus::UtxoSwappingFailed
            }
            TransfersClaimStaticDepositStatus::TRANSFER_COMPLETED => {
                ClaimStaticDepositStatus::TransferCompleted
            }
            TransfersClaimStaticDepositStatus::SPEND_TX_CREATED => {
                ClaimStaticDepositStatus::SpendTxCreated
            }
            TransfersClaimStaticDepositStatus::SPEND_TX_BROADCAST => {
                ClaimStaticDepositStatus::SpendTxBroadcast
            }
            TransfersClaimStaticDepositStatus::SPEND_TX_CONFIRMED => {
                ClaimStaticDepositStatus::SpendTxConfirmed
            }
            TransfersClaimStaticDepositStatus::Other(_) => ClaimStaticDepositStatus::Unknown,
        }
    }
}

/// `LightningReceiveRequest` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(RequestLightningReceiveLightningReceiveRequestFragment)]
#[macros::derive_from(UserRequestLightningReceiveRequestFragment)]
#[macros::derive_from(TransfersLightningReceiveRequestFragment)]
pub struct LightningReceiveRequest {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub network: BitcoinNetwork,
    pub lightning_request_status: LightningReceiveRequestStatus,
    pub invoice: LightningInvoice,
    pub transfer: Option<Transfer>,
    pub lightning_receive_payment_preimage: Option<String>,
}

/// `LightningSendRequest` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(RequestLightningSendLightningSendRequestFragment)]
#[macros::derive_from(UserRequestLightningSendRequestFragment)]
#[macros::derive_from(TransfersLightningSendRequestFragment)]
pub struct LightningSendRequest {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub network: BitcoinNetwork,
    pub encoded_invoice: String,
    pub fee: CurrencyAmount,
    pub idempotency_key: String,
    pub status: LightningSendRequestStatus,
    pub transfer: Option<Transfer>,
    pub lightning_send_payment_preimage: Option<String>,
}

/// A fee quote as the SSP issued it. The SSP keeps no state for it and
/// re-verifies its own signature over these exact bytes when the quote is
/// committed, so both are returned unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedQuote {
    /// The quoted `TransferManifest`, as serialized proto bytes.
    pub serialized_manifest: Vec<u8>,
    /// The SSP's DER signature over the quote envelope.
    pub issuer_signature: Vec<u8>,
}

/// The SSP's answer to a lightning receive or send quote request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LightningQuote {
    pub issued_quote: IssuedQuote,
    pub attribution_status: SparkFeeAttributionStatus,
    /// The payment a send quote prices, which its signature binds. `None` on
    /// a receive quote.
    pub payment_msats: Option<u64>,
}

/// A receive quote committed into a lightning receive request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedReceiveQuote {
    pub issued_quote: IssuedQuote,
    /// The attestor's DER signature over the receive quote envelope. The
    /// attestor owns the invoice's preimage share and need not be the payee.
    pub attestor_signature: Vec<u8>,
}

/// A send quote committed into a lightning send request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedSendQuote {
    pub issued_quote: IssuedQuote,
    /// The total the quote prices: the sum of its edges. The SSP refuses any
    /// other.
    pub total_sats: u64,
}

/// `SwapLeaf` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(RequestSwapSwapLeafFragment)]
#[macros::derive_from(UserRequestSwapLeafFragment)]
#[macros::derive_from(TransfersSwapLeafFragment)]
pub struct SwapLeaf {
    pub leaf_id: String,
    pub raw_unsigned_refund_transaction: String,
    pub adaptor_signed_signature: String,
}

/// `LeavesSwapRequest` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(RequestSwapLeavesSwapRequestFragment)]
#[macros::derive_from(UserRequestLeavesSwapRequestFragment)]
#[macros::derive_from(TransfersLeavesSwapRequestFragment)]
pub struct LeavesSwapRequest {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub network: BitcoinNetwork,
    pub swap_status: SparkLeavesSwapRequestStatus,
    pub total_amount: CurrencyAmount,
    pub target_amount: CurrencyAmount,
    pub fee: CurrencyAmount,
    pub inbound_transfer: Option<Transfer>,
    pub swap_leaves: Option<Vec<SwapLeaf>>,
    pub outbound_transfer: Option<Transfer>,
    pub swap_expired_at: Option<DateTime<Utc>>,
}

/// `CoopExitRequest` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(CompleteCoopExitCoopExitRequestFragment)]
#[macros::derive_from(RequestCoopExitCoopExitRequestFragment)]
#[macros::derive_from(RequestCoopExitWithProofCoopExitRequestFragment)]
#[macros::derive_from(UserRequestCoopExitRequestFragment)]
#[macros::derive_from(TransfersCoopExitRequestFragment)]
pub struct CoopExitRequest {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub network: BitcoinNetwork,
    pub fee: CurrencyAmount,
    pub withdrawal_address: String,
    pub l1_broadcast_fee: CurrencyAmount,
    pub exit_status: SparkCoopExitRequestStatus,
    pub exit_expired_at: DateTime<Utc>,
    pub raw_connector_transaction: String,
    pub raw_coop_exit_transaction: String,
    pub coop_exit_txid: String,
    pub transfer: Option<Transfer>,
}

/// `SilentPaymentProof` structure
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[macros::derive_from(
    RequestCoopExitWithSilentPaymentProofRequestCoopExitRequestSilentPaymentProof
)]
pub struct SilentPaymentProof {
    pub output_index: i64,
    pub input_public_keys: Vec<String>,
    pub input_outpoints: Vec<String>,
    pub input_prevout_scripts: Vec<String>,
    pub input_prevout_transactions: Vec<String>,
    pub ecdh_share: String,
    pub dleq_proof: String,
}

/// `CoopExitFeeQuote` structure
#[derive(Debug, Clone, Deserialize)]
#[macros::derive_from(CoopExitFeeQuoteCoopExitFeeQuoteQuote)]
pub struct CoopExitFeeQuote {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub network: BitcoinNetwork,
    pub total_amount: CurrencyAmount,
    pub user_fee_fast: CurrencyAmount,
    pub user_fee_medium: CurrencyAmount,
    pub user_fee_slow: CurrencyAmount,
    pub l1_broadcast_fee_fast: CurrencyAmount,
    pub l1_broadcast_fee_medium: CurrencyAmount,
    pub l1_broadcast_fee_slow: CurrencyAmount,
}

/// Static deposit quote output
#[derive(Debug, Clone)]
#[macros::derive_from(StaticDepositQuoteStaticDepositQuote)]
pub struct StaticDepositQuote {
    pub transaction_id: String,
    pub output_index: i64,
    pub network: BitcoinNetwork,
    pub credit_amount_sats: u64,
    pub signature: String,
}

/// Claim static deposit output
#[derive(Debug, Clone, Deserialize)]
#[macros::derive_from(ClaimStaticDepositClaimStaticDeposit)]
pub struct ClaimStaticDeposit {
    pub transfer_id: String,
}

/// Instant static deposit quote (shared across all fulfillment plans returned
/// alongside it).
#[derive(Debug, Clone)]
#[macros::derive_from(CreateInstantStaticDepositQuoteCreateInstantStaticDepositQuoteQuote)]
pub struct InstantStaticDepositQuote {
    pub id: String,
    pub transaction_id: String,
    pub output_index: i64,
    pub deposit_amount: CurrencyAmount,
    pub credit_amount: CurrencyAmount,
    pub quote_signature: String,
}

/// A fulfillment plan for an instant static deposit claim. `confirmations` is the
/// depth the SSP credits at. Measured behaviour, which the schema does not state:
/// it is the SSP's own floor, not this deposit's depth, so a deposit far past it is
/// still offered a shallow plan (depth 1 quoted at 4 confirmations).
#[derive(Debug, Clone)]
#[macros::derive_from(
    CreateInstantStaticDepositQuoteCreateInstantStaticDepositQuoteFulfillmentPlans
)]
pub struct InstantStaticDepositPlan {
    pub id: String,
    pub amount: CurrencyAmount,
    pub confirmations: i64,
}

/// Result of an instant static deposit quote request.
#[derive(Debug, Clone)]
#[macros::derive_from(CreateInstantStaticDepositQuoteCreateInstantStaticDepositQuote)]
pub struct InstantStaticDepositQuoteResult {
    pub quote: InstantStaticDepositQuote,
    pub fulfillment_plans: Vec<InstantStaticDepositPlan>,
}

/// Claim output for an instant static deposit.
#[derive(Debug, Clone)]
#[macros::derive_from(CreateClaimInstantStaticDepositCreateClaimInstantStaticDeposit)]
pub struct InstantStaticDepositClaim {
    pub claim_id: String,
}

#[cfg(test)]
#[cfg(feature = "test-arbitrary-precision")]
mod tests {
    use super::*;

    /// Tests that CurrencyAmount deserializes correctly from a JSON response.
    #[test]
    fn test_currency_amount_json_deserialization() {
        let json = r#"{
            "original_value": 50000,
            "original_unit": "MILLISATOSHI",
            "preferred_currency_unit": "SATOSHI",
            "preferred_currency_value_rounded": 50
        }"#;

        let amount: CurrencyAmount =
            serde_json::from_str(json).expect("CurrencyAmount should deserialize from JSON");

        assert_eq!(amount.original_value, 50000);
        assert_eq!(amount.preferred_currency_value_rounded, 50);
    }

    /// Tests that internally tagged enums containing CurrencyAmount
    /// deserialize correctly.
    ///
    /// serde_json's `arbitrary_precision` feature (a global Cargo feature)
    /// breaks deserialization of `#[serde(tag = ...)]` enums with numeric
    /// fields (serde-rs/json#505). The `graphql_client` crate generates
    /// such enums for GraphQL union types (e.g., `UserRequestFragment`).
    ///
    /// CurrencyAmount previously contained an `f64` field
    /// (`preferred_currency_value_approx`) which triggered this bug: the
    /// SSP GraphQL response for transfers containing a
    /// LightningReceiveRequest failed to deserialize, causing the sync to
    /// silently skip HTLC status updates on the sender side.
    /// Tests that internally tagged enums containing CurrencyAmount
    /// deserialize correctly.
    ///
    /// serde_json's `arbitrary_precision` feature (a global Cargo feature)
    /// breaks deserialization of `#[serde(tag = ...)]` enums with numeric
    /// fields (serde-rs/json#505). The `graphql_client` crate generates
    /// such enums for GraphQL union types (e.g., `UserRequestFragment`).
    ///
    /// CurrencyAmount previously contained an `f64` field
    /// (`preferred_currency_value_approx`) which triggered this bug: the
    /// SSP GraphQL response for transfers containing a
    /// LightningReceiveRequest failed to deserialize, causing the sync to
    /// silently skip HTLC status updates on the sender side.
    /// Exhaustive check of numeric types inside `#[serde(tag = ...)]` enums
    /// with `arbitrary_precision` (enabled as a dev-dependency).
    ///
    /// serde-rs/json#505 documents that `arbitrary_precision` breaks numeric
    /// deserialization inside tagged enums. With our current serde_json
    /// version only `f64` is affected; integer types work. This test guards
    /// against regressions if future serde_json versions change behavior.
    #[test]
    fn test_tagged_enum_with_all_numeric_types() {
        #[derive(serde::Deserialize, Debug)]
        #[serde(tag = "t")]
        enum Numeric {
            U64 { v: u64 },
            I64 { v: i64 },
            U32 { v: u32 },
            I32 { v: i32 },
            Usize { v: usize },
        }

        let cases: &[(&str, &str)] = &[
            (r#"{"t":"U64","v":42}"#, "u64"),
            (r#"{"t":"I64","v":-5}"#, "i64"),
            (r#"{"t":"U32","v":42}"#, "u32"),
            (r#"{"t":"I32","v":-5}"#, "i32"),
            (r#"{"t":"Usize","v":42}"#, "usize"),
        ];

        for (json, label) in cases {
            let result: Result<Numeric, _> = serde_json::from_str(json);
            assert!(
                result.is_ok(),
                "{label} in tagged enum failed with arbitrary_precision: {:?}",
                result.err()
            );
        }

        // f64 is known broken with arbitrary_precision (serde-rs/json#505).
        // Verify it still fails so we know if a future serde_json version
        // fixes it (at which point we could safely re-add Float fields).
        #[derive(serde::Deserialize)]
        #[serde(tag = "t")]
        enum WithFloat {
            F { v: f64 },
        }
        let f64_result: Result<WithFloat, _> = serde_json::from_str(r#"{"t":"F","v":3.14}"#);
        assert!(
            f64_result.is_err(),
            "f64 in tagged enum now works with arbitrary_precision — \
             serde-rs/json#505 may be fixed; re-evaluate whether \
             preferred_currency_value_approx can be restored"
        );
    }

    #[test]
    fn test_tagged_enum_with_currency_amount_deserialization() {
        #[derive(serde::Deserialize, Debug)]
        #[serde(tag = "__typename")]
        enum MockUserRequest {
            LightningReceiveRequest { id: String, amount: CurrencyAmount },
            SparkTransfer { id: String },
        }

        let json = r#"{
            "__typename": "LightningReceiveRequest",
            "id": "req-123",
            "amount": {
                "original_value": 50000,
                "original_unit": "MILLISATOSHI",
                "preferred_currency_unit": "SATOSHI",
                "preferred_currency_value_rounded": 50
            }
        }"#;

        let result: Result<MockUserRequest, _> = serde_json::from_str(json);
        assert!(
            result.is_ok(),
            "Internally tagged enum with CurrencyAmount should deserialize. \
             Error: {:?}",
            result.err()
        );
    }
}

#[cfg(test)]
mod coop_exit_acceptance_tests {
    use super::{CoopExitAcceptance, SparkCoopExitRequestStatus as Status};

    /// Every status the SSP can report, so a new one added to the enum has to be
    /// classified here rather than inheriting a catch-all.
    const ALL: [Status; 14] = [
        Status::Initiated,
        Status::CompleteRequestReceived,
        Status::InboundTransferChecked,
        Status::TxBroadcasted,
        Status::OnChainTxConfirmed,
        Status::InboundTransferClaimingFailed,
        Status::Succeeded,
        Status::ExpiringScheduled,
        Status::ExpiringFailed,
        Status::Expired,
        Status::FailingScheduled,
        Status::FailingFailed,
        Status::Failed,
        Status::Unknown,
    ];

    #[test]
    fn an_initiated_exit_is_not_yet_the_provider_s_to_pay_out() {
        // The transfer has committed, but the provider was never asked to
        // broadcast, so nothing is owed on chain yet.
        assert_eq!(
            Status::Initiated.acceptance(),
            CoopExitAcceptance::AwaitingCompletion
        );
    }

    #[test]
    fn an_accepted_exit_pays_out_without_the_client() {
        for status in [
            Status::CompleteRequestReceived,
            Status::InboundTransferChecked,
            Status::TxBroadcasted,
            Status::OnChainTxConfirmed,
            Status::Succeeded,
        ] {
            assert_eq!(
                status.acceptance(),
                CoopExitAcceptance::Accepted,
                "{status:?} should be accepted"
            );
        }
    }

    #[test]
    fn an_exit_that_has_been_given_up_on_is_not_accepted() {
        for status in [
            Status::InboundTransferClaimingFailed,
            Status::ExpiringFailed,
            Status::Expired,
            Status::FailingFailed,
            Status::Failed,
        ] {
            assert_eq!(
                status.acceptance(),
                CoopExitAcceptance::Failed,
                "{status:?} should read as failed"
            );
        }
    }

    #[test]
    fn an_exit_queued_to_be_given_up_on_can_still_be_completed() {
        // The provider schedules expiry within seconds of a completion request
        // failing, but still honours one that arrives before the scheduled job
        // runs. Reading these as settled is what leaves a withdrawal stranded
        // with its funds committed.
        for status in [Status::ExpiringScheduled, Status::FailingScheduled] {
            assert_eq!(
                status.acceptance(),
                CoopExitAcceptance::AwaitingCompletion,
                "{status:?} should still be awaiting completion"
            );
        }
    }

    #[test]
    fn an_unrecognised_status_reads_as_unfinished() {
        // Erring towards unfinished keeps the funds visible as in-flight rather
        // than reporting a payout the provider may never have taken on.
        assert_eq!(
            Status::Unknown.acceptance(),
            CoopExitAcceptance::AwaitingCompletion
        );
    }

    #[test]
    fn every_status_is_classified() {
        let (accepted, awaiting, failed) =
            ALL.into_iter()
                .fold((0, 0, 0), |(a, w, f), status| match status.acceptance() {
                    CoopExitAcceptance::Accepted => (a + 1, w, f),
                    CoopExitAcceptance::AwaitingCompletion => (a, w + 1, f),
                    CoopExitAcceptance::Failed => (a, w, f + 1),
                });
        assert_eq!((accepted, awaiting, failed), (5, 4, 5));
    }
}
