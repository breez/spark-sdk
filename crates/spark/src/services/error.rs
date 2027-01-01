use thiserror::Error;
use tonic::Status;

use crate::operator::rpc::OperatorRpcError;

#[derive(Debug, Error, Clone)]
pub enum ServiceError {
    // Deposit related errors
    #[error("deposit address already used")]
    DepositAddressUsed,
    #[error("invalid deposit address")]
    InvalidDepositAddress,
    #[error("invalid deposit address network")]
    InvalidDepositAddressNetwork,
    #[error("invalid identifier")]
    InvalidIdentifier,
    #[error("missing deposit address")]
    MissingDepositAddress,
    #[error("missing utxo")]
    MissingUtxo,
    #[error("missing deposit address proof")]
    MissingDepositAddressProof,
    #[error("missing tree signatures")]
    MissingTreeSignatures,
    #[error("missing leaf id")]
    MissingLeafId,
    #[error("invalid deposit address proof")]
    InvalidDepositAddressProof,
    #[error("deposit address does not pay to its verifying key")]
    DepositAddressKeyMismatch,
    #[error("deposit address is not derived from the wallet's signing key")]
    DepositAddressUserKeyMismatch,
    #[error("invalid node id: '{0}'")]
    InvalidNodeId(String),
    #[error("invalid output index")]
    InvalidOutputIndex,
    #[error("invalid public key")]
    InvalidPublicKey,
    #[error("invalid signature share")]
    InvalidSignatureShare,
    #[error("invalid transaction")]
    InvalidTransaction,
    #[error("invalid network: {0}")]
    InvalidNetwork(i32),
    #[error("invalid verifying key")]
    InvalidVerifyingKey,
    #[error("not a deposit output")]
    NotADepositOutput,
    #[error("static deposit quote does not match the requested deposit: {0}")]
    StaticDepositQuoteMismatch(String),

    // Lightning related errors
    #[error("invoice decoding error: {0}")]
    InvoiceDecodingError(String),
    #[error("SSP swap error: {0}")]
    SSPswapError(String),
    #[error("preimage share store failed: {0}")]
    PreimageShareStoreFailed(String),
    /// The fee of a Lightning send rose above the most the caller accepts.
    #[error("the fee is {fee_sat} sats, above the {max_fee_sat} sats accepted")]
    FeesChanged { fee_sat: u64, max_fee_sat: u64 },

    // Transfer related errors
    #[error("Max retries exceeded")]
    MaxRetriesExceeded,
    #[error("No leaves to claim")]
    NoLeavesToClaim,
    #[error("Signature verification failed: {0}")]
    SignatureVerificationFailed(String),

    // Swap related errors
    #[error("invalid amount")]
    InvalidAmount,
    #[error("insufficient funds")]
    InsufficientFunds,

    // Input validation errors
    #[error("Invalid input: {0}")]
    InvalidInput(String),

    // HTLC related errors
    #[error("invalid payment hash: {0}")]
    InvalidPaymentHash(String),
    #[error("invalid preimage: {0}")]
    InvalidPreimage(String),

    // Token related errors
    #[error("needed too many outputs to transfer tokens")]
    NeededTooManyOutputs,
    /// A token shortfall. `InsufficientFunds` is the sats one.
    #[error("insufficient funds")]
    InsufficientTokenFunds {
        /// The token that cannot cover its requested amount, when a single one
        /// can be named.
        token_identifier: Option<String>,
    },

    // Common errors
    #[error("bitcoin error: {0}")]
    BitcoinError(#[from] crate::bitcoin::BitcoinError),
    #[error("frost error: {0}")]
    FrostError(#[from] frost_secp256k1_tr::Error),
    #[error("bitcoin io error: {0}")]
    BitcoinIOError(String),
    #[error("request error: {0}")]
    RequestError(Box<Status>),
    #[error("service provider error: {0}")]
    ServiceProviderError(#[from] crate::ssp::ServiceProviderError),
    #[error("validation error: {0}")]
    ValidationError(String),
    #[error("insufficient CPFP funding: need at least {required_sat} sats")]
    InsufficientCpfpBudget { required_sat: u64 },
    #[error("signer error: {0}")]
    SignerError(#[from] crate::signer::SignerError),
    #[error("quote error: {0}")]
    Quote(#[from] crate::quote::QuoteError),
    #[error("service connection error: {0}")]
    ServiceConnectionError(Box<OperatorRpcError>),
    #[error("transfer observer error: {0}")]
    TransferObserverError(#[from] crate::services::TransferObserverError),
    #[error("token allowance refused: {message}")]
    TokenAllowance {
        failure: crate::token::TokenAllowanceFailure,
        message: String,
    },
    #[error("generic error: {0}")]
    Generic(String),
}

impl From<bitcoin::io::Error> for ServiceError {
    fn from(error: bitcoin::io::Error) -> Self {
        ServiceError::BitcoinIOError(error.to_string())
    }
}

impl From<Status> for ServiceError {
    fn from(status: Status) -> Self {
        ServiceError::RequestError(Box::new(status))
    }
}

impl From<OperatorRpcError> for ServiceError {
    fn from(error: OperatorRpcError) -> Self {
        ServiceError::ServiceConnectionError(Box::new(error))
    }
}
