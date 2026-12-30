#![warn(unreachable_pub)]
#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        reason = "an overflow in a test is a failed assertion"
    )
)]

mod config;
mod deployment;
mod error;
mod event;
mod model;
mod unilateral_exit;
mod wallet;
mod wallet_builder;
mod watchtower_exit;

pub use bitcoin::secp256k1::PublicKey;
pub use config::*;
pub use deployment::*;
pub use error::*;
pub use model::*;
pub use spark::operator::{OperatorConfig, OperatorError, OperatorPoolConfig};
pub use spark::{
    GIT_VERSION, Identifier, Network,
    address::{SparkAddress, SparkAddressPaymentType},
    header_provider::*,
    operator::rpc::{BalancedConnectionManager, ConnectionManager, DefaultConnectionManager},
    quote::{QuoteError, ReceiveAmountBasis, ReceiveQuoteFee},
    services::{
        ConfirmedExitNode, CoopExitFeeQuote, CoopExitSpeedFeeQuote, CpfpChild, CpfpFundingStrategy,
        CpfpInput, ExitChainState, ExitNodeConfirmation, ExitRefund, ExitRefundState, ExitSpeed,
        Fee, FreezeIssuerTokenResponse, InvoiceDescription, InvoicePreimage,
        LightningReceivePayment, LightningSendAmounts, LightningSendPayment, LightningSendStatus,
        MIN_RELAY_FEE_SAT_PER_VBYTE, Preimage, PreimageRequestStatus, QuotedLightningSend,
        ReceiverTokenOutput, SendQuoteAmount, ServiceError, SingleUseDepositAddress,
        StaticDepositAddress, TokenInputs, TokenMintInput, TokenOutputToSpend, TokenTransaction,
        TokenTransactionStatus, TokenTransferInput, TransferId, TransferObserver,
        TransferObserverError, TransferReceiver, TransferStatus, TransferTokenOutput, TransferType,
        UnilateralExitPlan, UnilateralExitSelectedLeaf, UnilateralExitSkipReason,
        UnilateralExitSkippedLeaf, Utxo, WithdrawalAddress, build_cpfp_child, compute_sweep_fee,
        csv_timelock, p2tr_key_path_input_weight, p2wpkh_input_weight, send_quote_transfer_id,
        walk_unilateral_exit_chain,
    },
    session_store::*,
    signer::{
        AggregateFrostRequest, ClaimLeafInput, CommitAndSignFrostRequest, CommittedFrostShare,
        DefaultSigner, DefaultSignerError, EncryptedSecret, FrostAdaptor, FrostDerivation,
        FrostJob, FrostShareResult, LeafSigningKey, NewLeafKey, NonceStore, OperatorPackage,
        OperatorRecipient, PrepareClaimRequest, PrepareLightningReceiveRequest,
        PrepareStaticDepositClaimRequest, PrepareStaticDepositRequest,
        PrepareTokenTransactionRequest, PrepareTransferRequest, PreparedClaim,
        PreparedLightningReceive, PreparedStaticDeposit, PreparedStaticDepositClaim,
        PreparedTokenTransaction, PreparedTransfer, SecretShare, SecretSource, SignFrostRequest,
        SignQuoteRequest, SignSparkInvoiceRequest, SignStaticDepositRefundRequest,
        SignWatchtowerExitRecoveryRequest, SignedQuote, SignedSparkInvoice, Signer, SignerError,
        SparkInvoiceKind, SparkSigner, SparkSignerAdapter, StartStaticDepositRefundRequest,
        StartWatchtowerExitRecoveryRequest, StartedStaticDepositRefund,
        StartedWatchtowerExitRecovery, TokenTransactionKind, TransferLeafInput,
        VerifiableSecretShare, account_master_key, default_account_number, identity_master_key,
        identity_public_key,
    },
    silent_payment::{SilentPaymentAddress, SilentPaymentAddressError},
    ssp::*,
    token::{
        BURN_PUBLIC_KEY, GetTokenOutputsFilter, InMemoryTokenOutputStore,
        MAX_TOKEN_EXTRA_METADATA_BYTES, MAX_TOKEN_TX_OUTPUTS, NewTokenAllowance,
        PreparedTokenPackage, PreparedTokenPull, PreparedTokenReceiverOutput,
        PreparedTokenTransfer, PullReceiver, ReservationPurpose as TokenReservationPurpose,
        ReservationTarget, SelectionStrategy, TokenAllowance, TokenAllowanceFailure,
        TokenAllowanceQuery, TokenAllowanceRole, TokenAllowanceStatus, TokenMetadata,
        TokenOutpoint, TokenOutput, TokenOutputServiceError, TokenOutputStore,
        TokenOutputWithPrevOut, TokenOutputs, TokenOutputsPerStatus, TokenOutputsReservation,
        TokenOutputsReservationId, TokensConfig, bech32m_decode_token_id,
        select_token_outputs_from,
    },
    tree::{
        AutoOptimizationEvent, DEFAULT_MAX_CONCURRENT_RESERVATIONS, DEFAULT_RESERVATION_TIMEOUT,
        InMemoryTreeStore, LeafLike, LeafOptimizationOptions, LeafPedigree, LeafSelection, Leaves,
        LeavesReservation, LeavesReservationId, OptimizationError, OptimizationOutcome,
        ReservationPurpose, ReserveResult, SelectLeavesOptions, SigningKeyshare, TargetAmounts,
        TreeNode, TreeNodeId, TreeNodeStatus, TreeServiceError, TreeStore, VerifiedLeafKeys,
        WATCHTOWER_EXITED_STATUSES, assemble_exit_chains, select_leaves_by_minimum_amount,
        select_leaves_by_target_amounts, verified_leaf_keys_from_leaves,
    },
    utils::frost::aggregate_frost,
    utils::{
        paging::{Order, PagingFilter, PagingResult},
        store_clock::StoreInstant,
        transactions::is_ephemeral_anchor_output,
    },
};
pub use unilateral_exit::*;
pub use wallet::{ExitContext, SendPackagePreparation, SparkWallet};
pub use wallet_builder::WalletBuilder;
pub use watchtower_exit::{
    UnsignedWatchtowerExitRecovery, WatchtowerExitLookup, WatchtowerExitOutput, WatchtowerExitScan,
    assumed_watchtower_exit_output, build_watchtower_exit_recovery, scan_watchtower_exits,
    watchtower_exit_recovery_payout,
};

#[cfg(feature = "test-utils")]
pub use spark::session_store::tests as session_store_tests;
#[cfg(feature = "test-utils")]
pub use spark::tree::tests as tree_store_tests;

#[cfg(feature = "test-utils")]
pub use spark::token::tests as token_store_tests;

#[cfg(feature = "test-utils")]
pub use spark::services::Transfer;

#[cfg(feature = "test-utils")]
pub use spark::ssp::ServiceProviderError;
