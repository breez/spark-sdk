mod external_signing;
#[cfg(feature = "tokens")]
mod tokens;
#[cfg(not(feature = "tokens"))]
mod tokens {
    use super::{
        BackgroundProcessor, Duration, FulfillSparkInvoiceResult, SparkWallet, SparkWalletError,
        watch,
    };

    impl SparkWallet {
        #[expect(clippy::unused_async)] // the same signature as with `tokens`
        pub(crate) async fn pay_token_invoice(
            &self,
            _invoice_str: &str,
            _amount: Option<u128>,
        ) -> Result<FulfillSparkInvoiceResult, SparkWalletError> {
            Err(SparkWalletError::Generic(
                "Token payments require the `tokens` feature".to_string(),
            ))
        }
    }

    impl BackgroundProcessor {
        #[expect(clippy::unused_async)] // the same signature as with `tokens`
        pub(crate) async fn run_token_output_optimization(
            &self,
            _interval: Duration,
            _cancellation_token: watch::Receiver<()>,
        ) {
        }
    }
}

use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use bitcoin::{
    Address, Amount, Transaction, TxIn, TxOut, Witness,
    absolute::LockTime,
    address::NetworkUnchecked,
    hashes::{Hash as _, sha256::Hash},
    key::Secp256k1,
    secp256k1::{PublicKey, ecdsa::Signature},
    transaction::Version,
};

use futures::{
    future,
    stream::{self, StreamExt},
};
use platform_utils::time::{SystemTime, UNIX_EPOCH};
use platform_utils::tokio;
use spark::bitcoin::sighash_from_multi_input_tx;
#[cfg(feature = "test-utils")]
use spark::operator::rpc::spark::{
    QueryNodesRequest, TreeNodeStatus as ProtoTreeNodeStatus,
    query_nodes_request::Source as QueryNodesSource,
};
use spark::quote::ReceiveAmountBasis;
use spark::services::SendQuoteAmount;
use spark::{
    address::{
        SatsPayment, SparkAddress, SparkAddressPaymentType, SparkInvoiceFields, TokensPayment,
    },
    bitcoin::BitcoinService,
    events::{SparkEvent, subscribe_server_events},
    header_provider::HeaderProvider,
    operator::{
        OperatorPool,
        rpc::{
            ConnectionManager, DefaultConnectionManager, OperatorRpcError,
            spark::{
                PreimageRequestRole, QuerySparkInvoicesRequest, UpdateWalletSettingRequest,
                update_wallet_setting_request::MasterIdentityPublicKey as ProtoMasterIdentityPublicKey,
            },
        },
    },
    services::{
        CoopExitFeeQuote, CoopExitParams, CoopExitService, CpfpFundingStrategy, CpfpInput,
        DepositService, ExitChainState, ExitSpeed, Fee, HtlcService, InvoiceDescription,
        InvoicePreimage, LeafKeyTweak, LightningReceivePayment, LightningSendAmounts,
        LightningSendPayment, LightningService, PayLightningResult, Preimage,
        PreimageRequestStatus, PreimageRequestWithTransfer, QueryHtlcFilter,
        QueryTokenTransactionsFilter, QuotedLightningSend, ServiceError, StaticDepositQuote, Swap,
        TimelockManager, TokenTransaction, Transfer, TransferId, TransferObserver, TransferService,
        TransferType, UnilateralExitLeafFilter, Utxo, WatchtowerRecoveryService, WithdrawalAddress,
        WithdrawalAddressError,
    },
    session_store::{InMemorySessionStore, SessionStore},
    signer::{PrepareTransferRequest, PreparedTransfer, SparkSigner},
    silent_payment::SilentPaymentAddress,
    ssp::{
        InstantStaticDepositPlan, InstantStaticDepositQuote, InstantStaticDepositQuoteResult,
        IssuedQuote, ServiceProvider, SspTransfer, SspUserRequest,
    },
    token::{
        InMemoryTokenOutputStore, SynchronousTokenOutputService, TokenMetadata, TokenOutputService,
        TokenOutputStore, TokenService,
    },
    tree::{
        AutoOptimizationEvent, AutoOptimizationEventHandler, ExitChainResolver, InMemoryTreeStore,
        LeafOptimizer, LeafPedigree, LeafSelection, OptimizationError, OptimizationOutcome,
        ReservationPurpose, SelectLeavesOptions, SynchronousTreeService, TargetAmounts, TreeNode,
        TreeNodeId, TreeNodeStatus, TreeService, TreeStore, chain_reaches_root,
        partition_by_exact_amounts, select_leaves_by_target_amounts, with_reserved_leaves,
    },
    utils::{
        leaf_key_tweak::with_node_id_keys,
        paging::{PagingFilter, PagingResult},
    },
};
use tokio::sync::{broadcast, watch};
use tonic_types::StatusExt;
use tracing::{debug, error, info, trace, warn};

use crate::watchtower_exit::WatchtowerExitOutput;
use crate::{
    FulfillSparkInvoiceResult, ListTokenTransactionsRequest, ListTransfersRequest,
    MasterIdentityPublicKeyUpdate, PreimageRequest, QuerySparkInvoiceResult, TokenBalance,
    WalletEvent, WalletLeaves, WalletSettings, WithdrawInnerParams,
    event::EventManager,
    model::{
        LightningSendRoute, PayLightningInvoiceResult, WalletInfo, WalletLeaf, WalletTransfer,
    },
    unilateral_exit::{
        CpfpChangeInput, EXITING_STATUSES, ExitLeafSelection, ExitStateExport, ExitStateImport,
        RefundOutput, UnilateralExitBuild,
    },
};

const SELECT_LEAVES_MAX_RETRIES: usize = 3;
const MAX_LEAF_SPENT_RETRIES: usize = 3;

pub enum SendPackagePreparation {
    Ready(PrepareTransferRequest),
    SwapRequired {
        prepare_transfer: PrepareTransferRequest,
        target_amounts: Vec<u64>,
    },
}

/// Backoff for transient operator errors that clear on their own: rate limiting
/// (`ResourceExhausted`) and leaves the operators have not finished finalizing yet
/// (`LEAF_UNAVAILABLE`).
const MAX_BACKOFF_RETRIES: u32 = 5;
const BACKOFF_BASE_DELAY_MS: u64 = 100;
const BACKOFF_MAX_DELAY_MS: u64 = 3000;
/// Grace period before claiming orphaned counter-swap transfers.
/// Generous to absorb clock skew between the server (`created_time`) and the local clock.
const COUNTER_SWAP_CLAIM_GRACE_PERIOD_SECS: u64 = 300;
/// How often, and how many times, startup resumes the leftover swaps after its first look.
const RESUME_SWAPS_INTERVAL: Duration = Duration::from_secs(3);
const RESUME_SWAPS_ATTEMPTS: u32 = 10;

use super::{SparkWalletConfig, SparkWalletError, TokenOutputsOptimizationOptions};

/// Checks if an error indicates a transfer lock conflict that should trigger a retry.
// TODO: We want to move to an error code but it isn't available yet.
fn is_transfer_locked_error<E: std::fmt::Display>(error: &E) -> bool {
    error.to_string().contains("TRANSFER_LOCKED")
}

/// Checks if an error is a gRPC `PermissionDenied` status, which can occur
/// when we are trying to spend leaves that have already been spent.
fn is_permission_denied_error(error: &OperatorRpcError) -> bool {
    matches!(error, OperatorRpcError::Connection(status) if status.code() == tonic::Code::PermissionDenied)
}

/// Checks if an error should trigger a retry of the operation.
fn is_leafs_spent_error(error: &OperatorRpcError) -> bool {
    is_transfer_locked_error(error) || is_permission_denied_error(error)
}

/// Checks if an error is a gRPC `ResourceExhausted` status, which occurs
/// when the operator rate limits or concurrency limits requests.
fn is_resource_exhausted_error(error: &OperatorRpcError) -> bool {
    matches!(error, OperatorRpcError::Connection(status) if status.code() == tonic::Code::ResourceExhausted)
}

/// `ErrorInfo` reason the operators set when a leaf is not yet available to
/// transfer.
const LEAF_UNAVAILABLE_REASON: &str = "LEAF_UNAVAILABLE";

/// Extracts the machine-readable `google.rpc.ErrorInfo` reason the operators
/// attach to a gRPC status (e.g. `LEAF_UNAVAILABLE`, `INVALID_STATE`). Returns
/// `None` for non-gRPC errors or statuses without a structured detail.
fn operator_error_reason(error: &OperatorRpcError) -> Option<String> {
    match error {
        OperatorRpcError::Connection(status) => {
            status.get_details_error_info().map(|info| info.reason)
        }
        _ => None,
    }
}

/// Checks if the operators report a leaf is not yet available to transfer. This
/// happens right after a deposit claim: the local store already counts the leaf
/// as available (its deposit event flipped the status), but the operators'
/// transfer-prepare validation still sees `CREATING`. Transient, clears once the
/// operators converge, so the caller backs off and retries.
fn is_leaf_unavailable_error(error: &OperatorRpcError) -> bool {
    operator_error_reason(error).as_deref() == Some(LEAF_UNAVAILABLE_REASON)
}

/// `ErrorInfo` reason the operators set when the on-chain UTXO backing a static
/// deposit refund is not indexed yet: their chain watcher lags the coordinator,
/// which already reveals the UTXO. Transient, clears once the operators catch up.
const MISSING_ENTITY_REASON: &str = "MISSING_ENTITY";

/// Checks if the operators report the refund UTXO is not indexed yet. Surfaces
/// right after a deposit becomes visible, so the caller backs off and retries.
fn is_missing_entity_error(error: &OperatorRpcError) -> bool {
    operator_error_reason(error).as_deref() == Some(MISSING_ENTITY_REASON)
}

/// Retry window for a static deposit refund rejected with `MISSING_ENTITY`: about
/// 15 seconds over 8 attempts, as the operators' chain watcher can trail the
/// coordinator by several seconds.
const REFUND_MISSING_ENTITY_MAX_ATTEMPTS: u32 = 8;
const REFUND_MISSING_ENTITY_BASE_DELAY_MS: u64 = 500;
const REFUND_MISSING_ENTITY_MAX_DELAY_MS: u64 = 3000;

/// Checks if an error is a transient operator condition that clears on its own
/// and should be retried after a backoff delay.
fn is_backoff_retryable_error(error: &OperatorRpcError) -> bool {
    is_resource_exhausted_error(error) || is_leaf_unavailable_error(error)
}

/// Whether `ancestors` links `leaf` to a root, which is what makes the leaf
/// exitable without the operators: each node is the parent of the one below it
/// and spends its transaction, and the topmost has no parent of its own. A leaf
/// that is itself a root needs no ancestors. A chain that only ends in a
/// parentless node does not qualify: it may belong to another leaf entirely.
/// Neither does one that revisits an id, which is a cycle padding an otherwise
/// short chain rather than a path to a root.
///
/// Stricter than [`chain_reaches_root`], which trusts the contiguity the store
/// guarantees for its own chains. This walks every link, so it also holds for a
/// chain of unknown provenance.
fn links_leaf_to_root(leaf: &TreeNode, ancestors: &[TreeNode]) -> bool {
    let mut seen: HashSet<&TreeNodeId> = HashSet::from([&leaf.id]);
    let mut child = leaf;
    for parent in ancestors {
        if !seen.insert(&parent.id)
            || child.parent_node_id.as_ref() != Some(&parent.id)
            || !spends_node_tx(child, parent)
        {
            return false;
        }
        child = parent;
    }
    child.parent_node_id.is_none()
}

/// Whether `child`'s `node_tx` spends `parent`'s, which is what lets an exit
/// broadcast the pair back to back.
///
/// The output index is left out: the renewal paths rebuild a `node_tx` over
/// output 0 whatever `TreeNode::vout` says, and picking the wrong output of the
/// right transaction is not what a tampered chain would be after.
fn spends_node_tx(child: &TreeNode, parent: &TreeNode) -> bool {
    child
        .node_tx
        .input
        .first()
        .is_some_and(|input| input.previous_output.txid == parent.node_tx.compute_txid())
}

/// What of an incoming pedigree may be written to the store.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportableParts {
    /// Nothing: some node in it contradicts the wallet's own copy of that node.
    Nothing,
    /// The leaf alone: its chain does not link it to a root.
    LeafOnly,
    /// Both, the chain being one an exit can be built from.
    LeafAndChain,
}

/// What of `pedigree` may be written, judged against `stored`, every node the
/// wallet already holds keyed by id.
///
/// `value` and `verifying_public_key` are fixed for the lifetime of a node, so
/// an incoming copy that disagrees with the stored one is not a later state of
/// it. The rest of the pedigree is no more trustworthy than that node, so none
/// of it is written.
fn importable_parts(
    pedigree: &LeafPedigree,
    stored: &HashMap<TreeNodeId, TreeNode>,
) -> ImportableParts {
    for node in std::iter::once(&pedigree.leaf).chain(&pedigree.ancestors) {
        if let Some(known) = stored.get(&node.id)
            && (known.value != node.value
                || known.verifying_public_key != node.verifying_public_key)
        {
            return ImportableParts::Nothing;
        }
    }
    if links_leaf_to_root(&pedigree.leaf, &pedigree.ancestors) {
        ImportableParts::LeafAndChain
    } else {
        ImportableParts::LeafOnly
    }
}

/// Pairs the reserved leaves with the quote receiver each one funds, filling
/// the quote's buckets in order.
fn bucket_leaves(
    leaves: &[TreeNode],
    quote: &QuotedLightningSend,
) -> Result<Vec<(LeafKeyTweak, PublicKey)>, SparkWalletError> {
    let amounts: Vec<u64> = quote.buckets.iter().map(|b| b.amount_sats).collect();
    let groups = partition_by_exact_amounts(leaves, &amounts).ok_or_else(|| {
        SparkWalletError::Generic("the reserved leaves do not fund the quote's receivers".into())
    })?;
    Ok(groups
        .into_iter()
        .zip(&quote.buckets)
        .flat_map(|(group, bucket)| {
            with_node_id_keys(group)
                .into_iter()
                .map(move |leaf| (leaf, bucket.receiver_identity_public_key))
        })
        .collect())
}

/// Macro to handle retry logic for operations that may fail due to concurrent leaf spending.
/// This retries the operation up to `MAX_LEAF_SPENT_RETRIES` times.
macro_rules! with_leafs_spent_retry {
    (
        $self:expr,
        $target_amounts:expr,
        $operation_name:literal,
        |$leaves_reservation:ident| $operation:expr
    ) => {{
        let mut attempt = 0;
        let mut backoff_attempt: u32 = 0;
        loop {
            if attempt > 0 {
                if attempt >= MAX_LEAF_SPENT_RETRIES {
                    break Err(SparkWalletError::Generic(format!(
                        "{} failed after {} retries due to leaf spending errors",
                        $operation_name, MAX_LEAF_SPENT_RETRIES
                    )));
                }
                info!(
                    "{} failed with leaf spending error (attempt {}/{}), refreshing leaves and retrying",
                    $operation_name,
                    attempt,
                    MAX_LEAF_SPENT_RETRIES
                );
                $self.tree_service.refresh_leaves().await?;
            }
            let $leaves_reservation = $self
                .reserve_leaves_with_retry(LeafTarget::from($target_amounts))
                .await?;

            let result = with_reserved_leaves(
                $self.tree_service.as_ref(),
                $operation,
                &$leaves_reservation,
            )
            .await;

            match result {
                Ok(v) => break Ok(v),
                Err(ServiceError::ServiceConnectionError(e))
                    if is_backoff_retryable_error(&e) =>
                {
                    backoff_attempt = backoff_attempt.saturating_add(1);
                    if backoff_attempt > MAX_BACKOFF_RETRIES {
                        break Err(ServiceError::ServiceConnectionError(e).into());
                    }
                    let delay_ms = spark::utils::backoff_delay_ms(
                        BACKOFF_BASE_DELAY_MS,
                        backoff_attempt,
                        BACKOFF_MAX_DELAY_MS,
                    );
                    info!(
                        "{} hit a transient operator error (attempt {}/{}), backing off {}ms: {:?}",
                        $operation_name, backoff_attempt, MAX_BACKOFF_RETRIES, delay_ms, e,
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    continue;
                }
                Err(ServiceError::ServiceConnectionError(e)) if is_leafs_spent_error(&e) => {
                    warn!(
                        "{} got leaf spending error: {:?}",
                        $operation_name, e
                    );
                    attempt = attempt.saturating_add(1);
                    continue;
                }
                Err(e) => break Err(e.into()),
            }
        }
    }};
}

/// The leaves an exit would move and the tree behind them, before any funding or
/// chain state is considered.
pub struct ExitContext {
    pub leaf_ids: Vec<TreeNodeId>,
    pub filter: UnilateralExitLeafFilter,
    pub tree_nodes: HashMap<TreeNodeId, TreeNode>,
}

impl ExitContext {
    /// Leaves out every leaf whose exit already finished. Under `ProfitableOnly` it
    /// also leaves out one the operators report exited whose chain could not be
    /// read: it may already be swept, so it waits for a quote that can read it.
    pub fn drop_finished_leaves(&mut self, on_chain: &ExitChainState) {
        let tree_nodes = &self.tree_nodes;
        let profitable_only = self.filter == UnilateralExitLeafFilter::ProfitableOnly;
        self.leaf_ids.retain(|leaf_id| {
            if on_chain.is_finished(leaf_id) {
                return false;
            }
            let maybe_swept = on_chain.unverified_nodes.contains(leaf_id)
                && tree_nodes
                    .get(leaf_id)
                    .is_some_and(|leaf| leaf.status != TreeNodeStatus::Available);
            !(profitable_only && maybe_swept)
        });
    }
}

pub struct SparkWallet {
    /// Sender held for lifetime management when no external cancellation token
    /// was provided to the builder. Dropping it cancels the receiver clones in
    /// background tasks, so they exit when the wallet is dropped.
    #[allow(dead_code)]
    cancel: Option<watch::Sender<()>>,
    /// Receiver moved into the background tasks on the first call to
    /// [`Self::start_background_processing`]. Wrapped in `Mutex<Option<_>>` so
    /// that first call can `take()` it: keeping a permanent receiver on `self`
    /// would prevent [`watch::Sender::closed`] (used by the SDK's `disconnect`)
    /// from ever firing while the wallet is alive. Tied to either the external
    /// token passed via [`WalletBuilder::with_cancellation_token`] or the
    /// internal sender in [`Self::cancel`].
    cancellation_token: tokio::sync::Mutex<Option<watch::Receiver<()>>>,
    /// Single-flight guard for [`Self::start_background_processing`] so callers
    /// can invoke it repeatedly without spawning duplicate operator
    /// subscriptions, refresh tasks, or auto-optimizer loops.
    background_started: tokio::sync::OnceCell<()>,
    config: SparkWalletConfig,
    deposit_service: Arc<DepositService>,
    event_manager: Arc<EventManager>,
    identity_public_key: PublicKey,
    spark_signer: Arc<dyn SparkSigner>,
    tree_service: Arc<dyn TreeService>,
    token_output_service: Arc<dyn TokenOutputService>,
    coop_exit_service: Arc<CoopExitService>,
    transfer_service: Arc<TransferService>,
    watchtower_recovery_service: Arc<WatchtowerRecoveryService>,
    swap_service: Arc<Swap>,
    lightning_service: Arc<LightningService>,
    ssp_client: Arc<ServiceProvider>,
    token_service: Arc<TokenService>,
    operator_pool: Arc<OperatorPool>,
    htlc_service: Arc<HtlcService>,
    leaf_optimizer: Arc<LeafOptimizer>,
    /// Resolves exit chains on demand. When that happens is the caller's to
    /// decide: this holds no schedule of its own.
    exit_chain_resolver: Arc<ExitChainResolver>,
    /// Held from construction rather than subscribed when background processing
    /// starts, so a change published before then is still delivered: a clone of
    /// this receiver inherits its unseen changes.
    exit_state_changed_rx: watch::Receiver<()>,
    /// One-shot, single-flight guard for `select_leaves_with_retry`'s call to
    /// `refresh_leaves`. The cell's `get_or_init` blocks concurrent callers
    /// during the in-flight refresh and short-circuits with a single atomic
    /// load afterwards, so a startup payment burst triggers at most one
    /// refresh and steady-state callers pay no synchronization cost. The
    /// closure swallows refresh errors after logging, since "once per
    /// lifetime" is what we want here regardless of outcome — subsequent
    /// staleness is handled by the periodic + post-payment sync.
    select_leaves_refresh: tokio::sync::OnceCell<()>,
}

impl SparkWallet {
    pub async fn connect(
        config: SparkWalletConfig,
        spark_signer: Arc<dyn SparkSigner>,
    ) -> Result<Self, SparkWalletError> {
        Self::new(
            config,
            spark_signer,
            Arc::new(InMemorySessionStore::default()),
            Arc::new(InMemoryTreeStore::default()),
            Arc::new(InMemoryTokenOutputStore::default()),
            Arc::new(DefaultConnectionManager::new()),
            None,
            None,
            None,
            None,
            None,
        )
        .await
    }

    #[expect(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn new(
        config: SparkWalletConfig,
        spark_signer: Arc<dyn SparkSigner>,
        session_store: Arc<dyn SessionStore>,
        tree_store: Arc<dyn TreeStore>,
        token_output_store: Arc<dyn TokenOutputStore>,
        connection_manager: Arc<dyn ConnectionManager>,
        ssp_http_client: Option<Arc<dyn platform_utils::HttpClient>>,
        transfer_observer: Option<Arc<dyn TransferObserver>>,
        ssp_extra_header_provider: Option<Arc<dyn HeaderProvider>>,
        so_extra_header_provider: Option<Arc<dyn HeaderProvider>>,
        cancellation_token: Option<watch::Receiver<()>>,
    ) -> Result<Self, SparkWalletError> {
        config.validate()?;
        let identity_public_key = spark_signer.get_identity_public_key().await?;

        let bitcoin_service = BitcoinService::new(config.network);
        let service_provider = Arc::new(match ssp_http_client {
            Some(client) => ServiceProvider::new_with_client(
                config.service_provider_config.clone(),
                Arc::clone(&spark_signer),
                Arc::clone(&session_store),
                ssp_extra_header_provider,
                client,
            ),
            None => ServiceProvider::new(
                config.service_provider_config.clone(),
                Arc::clone(&spark_signer),
                Arc::clone(&session_store),
                ssp_extra_header_provider,
            )?,
        });

        let operator_pool = Arc::new(
            OperatorPool::connect(
                &config.operator_pool,
                connection_manager,
                Arc::clone(&session_store),
                Arc::clone(&spark_signer),
                so_extra_header_provider,
            )
            .await?,
        );

        let transfer_service = Arc::new(TransferService::new(
            Arc::clone(&spark_signer),
            config.network,
            config.split_secret_threshold,
            operator_pool.clone(),
            transfer_observer.clone(),
            config.fee_ladder_enabled,
        ));

        let watchtower_recovery_service = Arc::new(WatchtowerRecoveryService::new(
            Arc::clone(&spark_signer),
            config.network,
            operator_pool.clone(),
        ));

        let lightning_service = Arc::new(LightningService::new(
            operator_pool.clone(),
            service_provider.clone(),
            config.network,
            Arc::clone(&spark_signer),
            transfer_service.clone(),
            config.split_secret_threshold,
            transfer_observer.clone(),
        ));

        let timelock_manager = Arc::new(TimelockManager::new(
            Arc::clone(&spark_signer),
            config.network,
            operator_pool.clone(),
            config.fee_ladder_enabled,
        ));

        let deposit_service = Arc::new(DepositService::new(
            bitcoin_service,
            identity_public_key,
            config.network,
            operator_pool.clone(),
            service_provider.clone(),
            Arc::clone(&spark_signer),
        ));

        let coop_exit_service = Arc::new(CoopExitService::new(
            operator_pool.clone(),
            service_provider.clone(),
            Arc::clone(&transfer_service),
            config.network,
            Arc::clone(&spark_signer),
            transfer_observer.clone(),
        ));
        let swap_service = Arc::new(Swap::new(
            config.network,
            operator_pool.clone(),
            Arc::clone(&spark_signer),
            Arc::clone(&service_provider),
            Arc::clone(&transfer_service),
        ));

        let (exit_state_changed_tx, exit_state_changed_rx) = watch::channel(());
        let tree_service: Arc<dyn TreeService> = Arc::new(SynchronousTreeService::new(
            identity_public_key,
            config.network,
            operator_pool.clone(),
            tree_store.clone(),
            Arc::clone(&timelock_manager),
            Arc::clone(&spark_signer),
            Some(Arc::clone(&swap_service)),
            Some(exit_state_changed_tx),
        ));

        let token_output_service: Arc<dyn TokenOutputService> =
            Arc::new(SynchronousTokenOutputService::new(
                config.network,
                operator_pool.clone(),
                token_output_store,
                Arc::clone(&spark_signer),
            ));

        let token_service = Arc::new(TokenService::new(
            token_output_service.clone(),
            Arc::clone(&spark_signer),
            operator_pool.clone(),
            config.network,
            config.tokens_config.clone(),
            transfer_observer.clone(),
        ));

        let htlc_service = Arc::new(HtlcService::new(
            operator_pool.clone(),
            config.network,
            Arc::clone(&spark_signer),
            Arc::clone(&transfer_service),
            transfer_observer,
        ));

        let event_manager = Arc::new(EventManager::new());

        // Create auto-optimization event handler that bridges to WalletEvent
        let auto_optimization_event_handler = Arc::new(WalletAutoOptimizationEventHandler {
            event_manager: Arc::clone(&event_manager),
        });

        let exit_chain_resolver = Arc::new(ExitChainResolver::new(Arc::clone(&tree_service)));

        let leaf_optimizer = Arc::new(LeafOptimizer::new(
            config.leaf_optimization_options.clone(),
            Arc::clone(&swap_service),
            Arc::clone(&tree_service),
            Some(auto_optimization_event_handler),
        ));

        // Use the external cancellation token if provided, otherwise create an
        // internal sender we hold for the wallet's lifetime.
        let (cancel, cancellation_token) = if let Some(token) = cancellation_token {
            (None, token)
        } else {
            let (sender, receiver) = watch::channel(());
            (Some(sender), receiver)
        };

        Ok(Self {
            cancel,
            cancellation_token: tokio::sync::Mutex::new(Some(cancellation_token)),
            background_started: tokio::sync::OnceCell::new(),
            config,
            deposit_service,
            event_manager,
            identity_public_key,
            spark_signer,
            tree_service,
            token_output_service,
            coop_exit_service,
            transfer_service,
            watchtower_recovery_service,
            swap_service,
            lightning_service,
            ssp_client: service_provider.clone(),
            token_service,
            operator_pool,
            htlc_service,
            leaf_optimizer,
            exit_chain_resolver,
            exit_state_changed_rx,
            select_leaves_refresh: tokio::sync::OnceCell::new(),
        })
    }
}

impl SparkWallet {
    pub fn get_identity_public_key(&self) -> PublicKey {
        self.identity_public_key
    }

    pub async fn list_leaves(&self) -> Result<WalletLeaves, SparkWalletError> {
        let leaves = self.tree_service.list_leaves().await?;
        Ok(leaves.into())
    }

    /// Best-effort follow-up for an operation that changed the leaf set. Does not
    /// block the caller.
    fn on_leaves_changed(&self) {
        if self.config.leaf_auto_optimize_enabled {
            self.leaf_optimizer.start();
        }
    }

    /// Resolves the exit chains of any leaves still missing one. Leaves the
    /// operators recently failed to complete stay backed off, so calling this
    /// repeatedly does not turn into a retry storm. Errors are the caller's.
    pub async fn fetch_missing_exit_chains(&self) -> Result<(), SparkWalletError> {
        self.exit_chain_resolver.resolve_missing_chains().await?;
        Ok(())
    }

    pub async fn pay_lightning_invoice(
        &self,
        invoice: &str,
        amounts: LightningSendAmounts,
        prefer_spark: bool,
        transfer_id: Option<TransferId>,
    ) -> Result<PayLightningInvoiceResult, SparkWalletError> {
        let (total_amount_sat, receiver_spark_address) = self
            .lightning_service
            .validate_payment(invoice, amounts, prefer_spark)
            .await?;

        // In case the invoice is for a spark address, we can just transfer the amount to the receiver.
        if let Some(receiver_spark_address) = receiver_spark_address {
            if !self.config.self_payment_allowed
                && receiver_spark_address.identity_public_key == self.identity_public_key
            {
                return Err(SparkWalletError::SelfPaymentNotAllowed);
            }

            return Ok(PayLightningInvoiceResult {
                transfer: self
                    .transfer(total_amount_sat, &receiver_spark_address, transfer_id)
                    .await?,
                route: LightningSendRoute::Spark,
            });
        }

        let target_amounts = TargetAmounts::new_amount_and_fee(total_amount_sat, None);

        // Start the lightning swap with the operator, with retry logic for concurrent leaf spending
        let lightning_payment = with_leafs_spent_retry!(
            self,
            Some(&target_amounts),
            "Lightning payment",
            |leaves_reservation| self.lightning_service.pay_lightning_invoice(
                invoice,
                amounts.amount_sat,
                &with_node_id_keys(leaves_reservation.leaves.clone()),
                transfer_id.clone(),
            )
        )?;

        self.finalize_pay_lightning(lightning_payment)
    }

    /// Asks the SSP for a fee quote on paying `invoice` for `amount`, committing
    /// `transfer_id` when set, and checks it.
    pub async fn fetch_lightning_send_quote(
        &self,
        invoice: &str,
        amount: SendQuoteAmount,
        transfer_id: Option<&TransferId>,
    ) -> Result<QuotedLightningSend, SparkWalletError> {
        Ok(self
            .lightning_service
            .fetch_lightning_send_quote(invoice, amount, transfer_id)
            .await?)
    }

    /// Checks a send quote obtained earlier, for example one carried through a
    /// prepare response, before paying under it.
    pub async fn verify_lightning_send_quote(
        &self,
        invoice: &str,
        issued_quote: &IssuedQuote,
        payment_msats: u64,
        amount: SendQuoteAmount,
    ) -> Result<QuotedLightningSend, SparkWalletError> {
        Ok(self
            .lightning_service
            .verify_lightning_send_quote(invoice, issued_quote, payment_msats, amount)
            .await?)
    }

    /// Pays `invoice` under a checked send quote, funding each of the quote's
    /// receivers exactly and signing the manifest as the sole sender.
    pub async fn pay_quoted_lightning_invoice(
        &self,
        invoice: &str,
        quote: &QuotedLightningSend,
    ) -> Result<PayLightningInvoiceResult, SparkWalletError> {
        let amounts: Vec<u64> = quote.buckets.iter().map(|b| b.amount_sats).collect();
        let lightning_payment = with_leafs_spent_retry!(
            self,
            LeafTarget::Split(&amounts),
            "Quoted lightning payment",
            |leaves_reservation| async {
                let leaves = bucket_leaves(&leaves_reservation.leaves, quote)
                    .map_err(|e| ServiceError::Generic(e.to_string()))?;
                self.lightning_service
                    .pay_quoted_lightning_invoice(invoice, quote, &leaves)
                    .await
            }
        )?;
        self.finalize_pay_lightning(lightning_payment)
    }

    /// Asks the SSP to pay a send whose preimage swap is already committed with
    /// the operators, for a send whose SSP request was never made or failed. A
    /// quoted send resumes with the quote it committed its leaves under.
    ///
    /// Returns `None` when there is nothing left to pay. Safe to call more than
    /// once for the same transfer: the SSP keys the request on the transfer id.
    pub async fn resume_lightning_send(
        &self,
        transfer_id: &TransferId,
        invoice: &str,
        amount_to_send: Option<u64>,
        quote: Option<&IssuedQuote>,
    ) -> Result<Option<PayLightningInvoiceResult>, SparkWalletError> {
        let Some(lightning_payment) = self
            .lightning_service
            .resume_lightning_send(transfer_id, invoice, amount_to_send, quote)
            .await?
        else {
            return Ok(None);
        };
        self.finalize_pay_lightning(lightning_payment).map(Some)
    }

    fn finalize_pay_lightning(
        &self,
        lightning_payment: PayLightningResult,
    ) -> Result<PayLightningInvoiceResult, SparkWalletError> {
        let payment_hash = lightning_payment.payment_hash;
        let lightning_send_payment = lightning_payment.lightning_send_payment;
        let preimage = lightning_send_payment
            .as_ref()
            .and_then(|payment| payment.payment_preimage.as_deref())
            .map(Preimage::from_hex)
            .transpose()
            .map_err(SparkWalletError::ServiceError)?;
        let preimage_request = PreimageRequest {
            payment_hash,
            status: if preimage.is_some() {
                PreimageRequestStatus::PreimageShared
            } else {
                PreimageRequestStatus::WaitingForPreimage
            },
            created_time: UNIX_EPOCH
                .checked_add(Duration::from_secs(
                    lightning_payment.transfer.created_time.unwrap_or_default(),
                ))
                .unwrap_or(UNIX_EPOCH),
            expiry_time: UNIX_EPOCH
                .checked_add(Duration::from_secs(
                    lightning_payment.transfer.expiry_time.unwrap_or_default(),
                ))
                .unwrap_or(UNIX_EPOCH),
            preimage,
        };
        let wallet_transfer = WalletTransfer::from_transfer(
            lightning_payment.transfer,
            None,
            Some(preimage_request),
            self.identity_public_key,
            self.config.service_provider_config.identity_public_key,
        );

        self.on_leaves_changed();

        Ok(PayLightningInvoiceResult {
            transfer: wallet_transfer,
            route: lightning_send_payment.map_or(
                LightningSendRoute::SspRequestFailed,
                LightningSendRoute::Ssp,
            ),
        })
    }

    /// Creates a Lightning invoice paying `public_key` (this wallet when unset).
    ///
    /// With `quote_basis` set, the invoice is priced by an SSP fee quote that
    /// reads `amount_sat` on that basis; the returned payment carries its fee.
    /// The invoice is unquoted when the SSP prices no partner fee, and a quote
    /// that can't be had or committed fails the receive.
    #[expect(
        clippy::too_many_arguments,
        reason = "the receive's terms, quoted or not, come in as one call"
    )]
    pub async fn create_lightning_invoice(
        &self,
        amount_sat: u64,
        description: Option<InvoiceDescription>,
        preimage: InvoicePreimage,
        public_key: Option<PublicKey>,
        expiry_secs: Option<u32>,
        include_spark_address: bool,
        quote_basis: Option<ReceiveAmountBasis>,
    ) -> Result<LightningReceivePayment, SparkWalletError> {
        Ok(self
            .lightning_service
            .create_lightning_invoice(
                amount_sat,
                description,
                preimage,
                expiry_secs,
                include_spark_address,
                public_key,
                quote_basis,
            )
            .await?)
    }

    fn parse_withdrawal_address(
        &self,
        withdrawal_address: &str,
    ) -> Result<WithdrawalAddress, SparkWalletError> {
        WithdrawalAddress::parse(withdrawal_address, self.config.network).map_err(|e| match e {
            WithdrawalAddressError::Invalid(_) => SparkWalletError::InvalidAddress(format!(
                "Invalid withdrawal address: {withdrawal_address}"
            )),
            WithdrawalAddressError::WrongNetwork(_) => SparkWalletError::InvalidNetwork,
        })
    }

    /// `amount_sats` prices the quote against the leaves that would fund a
    /// withdrawal of that size. `None` prices it against every available leaf.
    /// Either way the provider requires at least one: it rejects an empty set
    /// with "No leaves are provided for this coop exit fee request."
    pub async fn fetch_coop_exit_fee_quote(
        &self,
        withdrawal_address: &str,
        amount_sats: Option<u64>,
    ) -> Result<CoopExitFeeQuote, SparkWalletError> {
        let withdrawal_address = self.parse_withdrawal_address(withdrawal_address)?;

        // Selects leaves totaling `amount_sats` if provided, otherwise retrieves all available leaves.
        let target_amounts =
            amount_sats.map(|amount| TargetAmounts::new_amount_and_fee(amount, None));
        let reservation = self
            .select_leaves_with_retry(target_amounts.as_ref())
            .await?;

        // Fetches fee quote for the coop exit then cancels the reservation.
        let fee_quote_res = self
            .coop_exit_service
            .fetch_coop_exit_fee_quote(reservation.leaves.clone(), &withdrawal_address)
            .await;
        self.tree_service.cancel_reservation(reservation).await?;

        Ok(fee_quote_res?)
    }

    pub async fn fetch_lightning_send_fee_estimate(
        &self,
        invoice: &str,
        amount_to_send: Option<u64>,
    ) -> Result<u64, SparkWalletError> {
        Ok(self
            .lightning_service
            .fetch_lightning_send_fee_estimate(invoice, amount_to_send)
            .await?)
    }

    pub async fn fetch_lightning_send_payment(
        &self,
        id: &str,
    ) -> Result<Option<LightningSendPayment>, SparkWalletError> {
        Ok(self
            .lightning_service
            .get_lightning_send_payment(id)
            .await?)
    }

    /// Queries the operators for the preimage requests this wallet sent for a payment hash.
    pub async fn query_sent_preimage_requests(
        &self,
        payment_hash: &str,
    ) -> Result<Vec<PreimageRequest>, SparkWalletError> {
        Ok(self
            .htlc_service
            .query_htlc(
                QueryHtlcFilter {
                    payment_hashes: vec![payment_hash.to_string()],
                    identity_public_key: self.identity_public_key,
                    status: None,
                    transfer_ids: Vec::new(),
                    match_role: PreimageRequestRole::Sender,
                },
                None,
            )
            .await?
            .items
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn extract_spark_address(
        &self,
        invoice: &str,
    ) -> Result<Option<SparkAddress>, SparkWalletError> {
        Ok(self
            .lightning_service
            .extract_spark_address_from_invoice(invoice)?)
    }

    pub async fn fetch_lightning_receive_payment(
        &self,
        id: &str,
    ) -> Result<Option<LightningReceivePayment>, SparkWalletError> {
        Ok(self
            .lightning_service
            .get_lightning_receive_payment(id)
            .await?)
    }

    pub async fn get_utxos_for_identity(
        &self,
        page_size: u32,
        cursor: Option<String>,
    ) -> Result<(Vec<Utxo>, Option<String>), SparkWalletError> {
        Ok(self
            .deposit_service
            .get_utxos_for_identity(page_size, cursor)
            .await?)
    }

    // TODO: In the js sdk this function calls an electrum server to fetch the transaction hex based on a txid.
    // Intuitively this function is being called when you've already learned about a transaction, so it could be passed in directly.
    /// Claims a deposit by finding the first unused deposit address in the transaction outputs.
    pub async fn claim_deposit(
        &self,
        tx: Transaction,
        vout: u32,
    ) -> Result<Vec<WalletLeaf>, SparkWalletError> {
        let deposit_nodes = self.deposit_service.claim_deposit(tx, vout).await?;
        self.tree_service
            .insert_leaves(deposit_nodes.clone())
            .await?;
        info!("Claimed deposit root node: {:?}", deposit_nodes);

        self.on_leaves_changed();

        Ok(deposit_nodes.into_iter().map(WalletLeaf::from).collect())
    }

    /// Submits a static deposit claim and returns the resulting transfer id.
    /// The transfer can then be fetched with [`Self::list_transfers`].
    ///
    /// `tx` is the funding transaction the quote was issued for; the claim is
    /// rejected unless the quote names one of its outputs.
    pub async fn claim_static_deposit(
        &self,
        tx: &Transaction,
        quote: StaticDepositQuote,
    ) -> Result<String, SparkWalletError> {
        let transfer_id = self.deposit_service.claim_static_deposit(tx, quote).await?;

        self.on_leaves_changed();

        Ok(transfer_id)
    }

    pub async fn refund_static_deposit(
        &self,
        tx: Transaction,
        output_index: Option<u32>,
        refund_address: &str,
        fee: Fee,
    ) -> Result<Transaction, SparkWalletError> {
        let refund_address = parse_refund_address(refund_address, self.config.network)?;

        // The operators reject the refund with MISSING_ENTITY until their chain
        // watcher indexes the deposit UTXO the coordinator already revealed. Back
        // off and retry that transient window; every attempt re-signs from scratch
        // with a fresh nonce, and a rejected attempt commits nothing on the server.
        let mut attempt: u32 = 0;
        let refund_tx = loop {
            match self
                .deposit_service
                .refund_static_deposit(tx.clone(), output_index, refund_address.clone(), fee)
                .await
            {
                Ok(refund_tx) => break refund_tx,
                Err(ServiceError::ServiceConnectionError(e))
                    if is_missing_entity_error(&e)
                        && attempt.saturating_add(1) < REFUND_MISSING_ENTITY_MAX_ATTEMPTS =>
                {
                    let delay_ms = spark::utils::backoff_delay_ms(
                        REFUND_MISSING_ENTITY_BASE_DELAY_MS,
                        attempt.saturating_add(1),
                        REFUND_MISSING_ENTITY_MAX_DELAY_MS,
                    );
                    info!(
                        "Static deposit refund UTXO not indexed yet (attempt {}/{}), backing off {delay_ms}ms",
                        attempt.saturating_add(1),
                        REFUND_MISSING_ENTITY_MAX_ATTEMPTS
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    attempt = attempt.saturating_add(1);
                }
                Err(e) => return Err(e.into()),
            }
        };

        Ok(refund_tx)
    }

    pub async fn list_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, SparkWalletError> {
        Ok(self.tree_service.list_leaves_with_status(statuses).await?)
    }

    /// The nodes of `leaf_ids` with their ancestors, as the operators hold them.
    /// The wallet stores the ancestors it fetched.
    pub async fn fetch_nodes_with_ancestors(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<HashMap<TreeNodeId, TreeNode>, SparkWalletError> {
        Ok(self
            .exit_chain_resolver
            .fetch_nodes_with_ancestors(leaf_ids)
            .await?)
    }

    /// The nodes of `leaf_ids` with their ancestors, as the wallet stored them.
    /// Their statuses are those of the last fetch.
    pub async fn stored_nodes_with_ancestors(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<HashMap<TreeNodeId, TreeNode>, SparkWalletError> {
        Ok(self
            .exit_chain_resolver
            .stored_nodes_with_ancestors(leaf_ids)
            .await?)
    }

    pub async fn cosign_watchtower_exit_recovery(
        &self,
        output: &WatchtowerExitOutput,
        recovery_tx: Transaction,
    ) -> Result<Transaction, SparkWalletError> {
        Ok(self
            .watchtower_recovery_service
            .cosign_recovery_tx(&output.leaf_id, recovery_tx, &output.tx_out)
            .await?)
    }

    pub async fn generate_deposit_address(
        &self,
    ) -> Result<spark::services::SingleUseDepositAddress, SparkWalletError> {
        let leaf_id = TreeNodeId::generate();
        let signing_public_key = self.spark_signer.get_public_key_for_leaf(&leaf_id).await?;
        let address = self
            .deposit_service
            .generate_deposit_address(signing_public_key, &leaf_id)
            .await?;
        Ok(address)
    }

    pub async fn generate_static_deposit_address(&self) -> Result<Address, SparkWalletError> {
        let address = self
            .deposit_service
            .generate_static_deposit_address()
            .await?;
        Ok(address.address)
    }

    pub async fn rotate_static_deposit_address(&self) -> Result<Address, SparkWalletError> {
        let new_address = self.deposit_service.rotate_static_deposit_address().await?;
        Ok(new_address.address)
    }

    pub async fn list_static_deposit_addresses(
        &self,
        paging: Option<PagingFilter>,
    ) -> Result<PagingResult<Address>, SparkWalletError> {
        let static_addresses = self
            .deposit_service
            .query_static_deposit_addresses(paging)
            .await?;
        Ok(static_addresses.map(|addr| addr.address))
    }

    pub async fn list_unused_deposit_addresses(
        &self,
        paging: Option<PagingFilter>,
    ) -> Result<PagingResult<Address>, SparkWalletError> {
        let deposit_addresses = self
            .deposit_service
            .query_unused_deposit_addresses(paging)
            .await?;
        Ok(deposit_addresses.map(|addr| addr.address))
    }

    /// Fetches a quote for the creditable amount when claiming a static deposit.
    pub async fn fetch_static_deposit_claim_quote(
        &self,
        tx: Transaction,
        output_index: Option<u32>,
    ) -> Result<StaticDepositQuote, SparkWalletError> {
        Ok(self
            .deposit_service
            .fetch_static_deposit_claim_quote(tx, output_index)
            .await?)
    }

    /// Fetches an instant static deposit quote and its fulfillment plans (one
    /// per confirmation depth the SSP will credit at, the shallowest being the
    /// fastest and priciest).
    pub async fn fetch_instant_static_deposit_quote(
        &self,
        tx: Transaction,
        output_index: Option<u32>,
    ) -> Result<InstantStaticDepositQuoteResult, SparkWalletError> {
        Ok(self
            .deposit_service
            .fetch_instant_static_deposit_quote(tx, output_index)
            .await?)
    }

    /// Claims an instant static deposit using a quote and a chosen fulfillment
    /// plan. Returns the SSP claim id; the resulting transfer settles async.
    pub async fn claim_instant_static_deposit(
        &self,
        tx: Transaction,
        quote: InstantStaticDepositQuote,
        plan: InstantStaticDepositPlan,
    ) -> Result<String, SparkWalletError> {
        Ok(self
            .deposit_service
            .claim_instant_static_deposit(tx, quote, plan)
            .await?)
    }

    /// Sends a transfer to another Spark user.
    pub async fn transfer(
        &self,
        amount_sat: u64,
        receiver_address: &SparkAddress,
        transfer_id: Option<TransferId>,
    ) -> Result<WalletTransfer, SparkWalletError> {
        if receiver_address.is_invoice() {
            return Err(SparkWalletError::Generic(
                "Receiver address is a Spark invoice. Use `fulfill_spark_invoice` instead."
                    .to_string(),
            ));
        }

        self.transfer_with_invoice(amount_sat, receiver_address, transfer_id, None)
            .await
    }

    async fn transfer_with_invoice(
        &self,
        amount_sat: u64,
        receiver_address: &SparkAddress,
        transfer_id: Option<TransferId>,
        spark_invoice: Option<String>,
    ) -> Result<WalletTransfer, SparkWalletError> {
        // validate receiver address and get its pubkey
        if self.config.network != receiver_address.network {
            return Err(SparkWalletError::InvalidNetwork);
        }

        if !self.config.self_payment_allowed
            && receiver_address.identity_public_key == self.identity_public_key
        {
            return Err(SparkWalletError::SelfPaymentNotAllowed);
        }

        // Transfer leaves with retry logic for concurrent leaf spending
        let target_amounts = TargetAmounts::new_amount_and_fee(amount_sat, None);
        let transfer = with_leafs_spent_retry!(
            self,
            Some(&target_amounts),
            "Transfer",
            |leaves_reservation| self.transfer_service.transfer_leaves_to(
                &with_node_id_keys(leaves_reservation.leaves.clone()),
                &receiver_address.identity_public_key,
                transfer_id.clone(),
                spark_invoice.clone(),
            )
        )?;

        self.on_leaves_changed();

        Ok(WalletTransfer::from_transfer(
            transfer,
            None,
            None,
            self.identity_public_key,
            self.config.service_provider_config.identity_public_key,
        ))
    }

    /// Claims all pending transfers.
    pub async fn claim_pending_transfers(&self) -> Result<Vec<WalletTransfer>, SparkWalletError> {
        let transfers = claim_pending_transfers(
            self.identity_public_key,
            &self.transfer_service,
            &self.tree_service,
            &self.htlc_service,
            &self.ssp_client,
            self.config.max_concurrent_claims,
        )
        .await?;

        if !transfers.is_empty() {
            self.on_leaves_changed();
        }

        for transfer in &transfers {
            self.event_manager
                .notify_listeners(WalletEvent::TransferClaimed(transfer.clone()));
        }

        Ok(transfers)
    }

    pub async fn create_htlc(
        &self,
        amount_sat: u64,
        receiver_address: &SparkAddress,
        payment_hash: &Hash,
        expiry_duration: Duration,
        transfer_id: Option<TransferId>,
    ) -> Result<WalletTransfer, SparkWalletError> {
        // validate receiver address and get its pubkey
        if self.config.network != receiver_address.network {
            return Err(SparkWalletError::InvalidNetwork);
        }

        if !self.config.self_payment_allowed
            && receiver_address.identity_public_key == self.identity_public_key
        {
            return Err(SparkWalletError::SelfPaymentNotAllowed);
        }

        // Create HTLC with retry logic for concurrent leaf spending
        let target_amounts = TargetAmounts::new_amount_and_fee(amount_sat, None);
        let expiry_time = SystemTime::now()
            .checked_add(expiry_duration)
            .ok_or_else(|| {
                SparkWalletError::ValidationError("Expiry is too far out".to_string())
            })?;
        let transfer = with_leafs_spent_retry!(
            self,
            Some(&target_amounts),
            "HTLC creation",
            |leaves_reservation| self.htlc_service.create_htlc(
                &with_node_id_keys(leaves_reservation.leaves.clone()),
                &receiver_address.identity_public_key,
                payment_hash,
                expiry_time,
                transfer_id.clone(),
            )
        )?;

        let htlc_preimage_request = PreimageRequest {
            payment_hash: *payment_hash,
            status: PreimageRequestStatus::WaitingForPreimage,
            created_time: transfer
                .created_time
                .and_then(|t| UNIX_EPOCH.checked_add(Duration::from_secs(t)))
                .unwrap_or(SystemTime::now()),
            expiry_time,
            preimage: None,
        };

        Ok(WalletTransfer::from_transfer(
            transfer,
            None,
            Some(htlc_preimage_request),
            self.identity_public_key,
            self.config.service_provider_config.identity_public_key,
        ))
    }

    pub async fn claim_htlc(
        &self,
        preimage: &Preimage,
        transfer_id: Option<&TransferId>,
    ) -> Result<WalletTransfer, SparkWalletError> {
        let transfer = self
            .htlc_service
            .provide_preimage(preimage, transfer_id)
            .await?;

        // Fetch HTLC preimage request data
        let preimage_request = self
            .htlc_service
            .query_htlc(
                QueryHtlcFilter {
                    payment_hashes: vec![preimage.compute_hash().to_string()],
                    identity_public_key: self.identity_public_key,
                    status: None,
                    transfer_ids: vec![transfer.id.to_string()],
                    match_role: PreimageRequestRole::Receiver,
                },
                None,
            )
            .await?
            .items
            .first()
            .cloned()
            .ok_or(SparkWalletError::Generic("HTLC not found".to_string()))?;

        // Also fetch SSP transfer data so Lightning payments get user_request
        let ssp_transfer = self
            .ssp_client
            .get_transfers(vec![transfer.id.to_string()])
            .await?
            .into_iter()
            .next();

        Ok(WalletTransfer::from_transfer(
            transfer,
            ssp_transfer,
            Some(preimage_request.into()),
            self.identity_public_key,
            self.config.service_provider_config.identity_public_key,
        ))
    }

    pub async fn list_claimable_htlc_transfers(
        &self,
        payment_hash: Option<&str>,
        paging: Option<PagingFilter>,
    ) -> Result<Vec<WalletTransfer>, SparkWalletError> {
        self.query_htlc_transfers(
            QueryHtlcFilter {
                identity_public_key: self.identity_public_key,
                status: Some(PreimageRequestStatus::WaitingForPreimage),
                transfer_ids: Vec::new(),
                payment_hashes: payment_hash.map(ToString::to_string).into_iter().collect(),
                match_role: PreimageRequestRole::Receiver,
            },
            paging,
        )
        .await
    }

    /// Queries the operators for the HTLC transfers this wallet sent or received for a payment hash.
    pub async fn list_htlc_transfers(
        &self,
        payment_hash: &str,
    ) -> Result<Vec<WalletTransfer>, SparkWalletError> {
        self.query_htlc_transfers(
            QueryHtlcFilter {
                identity_public_key: self.identity_public_key,
                status: None,
                transfer_ids: Vec::new(),
                payment_hashes: vec![payment_hash.to_string()],
                match_role: PreimageRequestRole::ReceiverAndSender,
            },
            None,
        )
        .await
    }

    /// Leaves out the HTLCs this wallet neither sends nor receives: the operators
    /// also list those of the quoted invoices it created for other wallets, and
    /// let it release them.
    async fn query_htlc_transfers(
        &self,
        filter: QueryHtlcFilter,
        paging: Option<PagingFilter>,
    ) -> Result<Vec<WalletTransfer>, SparkWalletError> {
        self.htlc_service
            .query_htlc(filter, paging)
            .await?
            .items
            .into_iter()
            .map(|h| {
                WalletTransfer::from_preimage_request_with_transfer(
                    h,
                    self.identity_public_key,
                    self.config.service_provider_config.identity_public_key,
                )
            })
            .filter(|transfer| {
                transfer
                    .as_ref()
                    .map_or(true, |t| t.involves(&self.identity_public_key))
            })
            .collect()
    }

    pub fn get_info(&self) -> WalletInfo {
        WalletInfo {
            identity_public_key: self.identity_public_key,
            network: self.config.network,
        }
    }

    pub fn get_spark_address(&self) -> Result<SparkAddress, SparkWalletError> {
        Ok(SparkAddress::new(
            self.identity_public_key,
            self.config.network,
            None,
        ))
    }

    pub async fn create_spark_invoice(
        &self,
        amount: Option<u128>,
        token_identifier: Option<String>,
        expiry_time: Option<SystemTime>,
        description: Option<String>,
        sender_public_key: Option<PublicKey>,
    ) -> Result<String, SparkWalletError> {
        let payment_type = if let Some(token_identifier) = token_identifier {
            SparkAddressPaymentType::TokensPayment(TokensPayment {
                token_identifier: Some(token_identifier),
                amount,
            })
        } else {
            SparkAddressPaymentType::SatsPayment(SatsPayment {
                amount: amount
                    .map(std::convert::TryInto::try_into)
                    .transpose()
                    .map_err(|_| SparkWalletError::Generic("Invalid sats amount".to_string()))?,
            })
        };

        let invoice_fields = SparkInvoiceFields {
            id: uuid::Uuid::now_v7(),
            version: 1,
            memo: description,
            sender_public_key,
            expiry_time,
            payment_type: Some(payment_type),
        };

        let invoice = SparkAddress::new(
            self.identity_public_key,
            self.config.network,
            Some(invoice_fields),
        );

        Ok(invoice.to_invoice_string(&*self.spark_signer).await?)
    }

    pub async fn get_balance(&self) -> Result<u64, SparkWalletError> {
        Ok(self.tree_service.get_available_balance().await?)
    }

    pub async fn list_transfers(
        &self,
        request: ListTransfersRequest,
    ) -> Result<PagingResult<WalletTransfer>, SparkWalletError> {
        let our_pubkey = self.identity_public_key;
        let transfers = self
            .transfer_service
            .query_transfers(&request.transfer_ids, request.paging)
            .await?;
        create_transfers(
            transfers,
            &self.ssp_client,
            &self.htlc_service,
            our_pubkey,
            self.ssp_client.identity_public_key(),
        )
        .await
    }

    pub async fn list_pending_transfers(
        &self,
        paging: Option<PagingFilter>,
    ) -> Result<PagingResult<WalletTransfer>, SparkWalletError> {
        let our_pubkey = self.identity_public_key;
        let transfers = self
            .transfer_service
            .query_pending_transfers(paging)
            .await?;
        create_transfers(
            transfers,
            &self.ssp_client,
            &self.htlc_service,
            our_pubkey,
            self.ssp_client.identity_public_key(),
        )
        .await
    }

    /// Claims a transfer, inserts its leaves into the tree store, and reports the
    /// claim to listeners. Returns the transfer at its post-claim status.
    pub async fn process_transfer(
        &self,
        transfer: WalletTransfer,
    ) -> Result<WalletTransfer, SparkWalletError> {
        let nodes =
            claim_transfer(transfer.raw(), &self.transfer_service, &self.tree_service).await?;
        let claimed = transfer.claimed();

        // An empty claim means no leaf in the transfer was ours, so no local
        // state changed and there is nothing to report.
        if !nodes.is_empty() {
            self.event_manager
                .notify_listeners(WalletEvent::TransferClaimed(claimed.clone()));
            self.on_leaves_changed();
        }

        Ok(claimed)
    }

    /// Queries the SSP for user requests by their associated transfer IDs
    /// and returns a map of transfer IDs to user requests
    pub async fn query_ssp_user_requests(
        &self,
        transfer_ids: Vec<String>,
    ) -> Result<HashMap<String, SspUserRequest>, SparkWalletError> {
        let transfers = self.ssp_client.get_transfers(transfer_ids).await?;
        Ok(transfers
            .into_iter()
            .filter_map(
                |transfer| match (transfer.spark_id, transfer.user_request) {
                    (Some(spark_id), Some(user_request)) => Some((spark_id, user_request)),
                    _ => None,
                },
            )
            .collect())
    }

    /// Register a wallet webhook with the SSP
    pub async fn register_wallet_webhook(
        &self,
        url: &str,
        secret: &str,
        event_types: Vec<spark::ssp::SparkWalletWebhookEventType>,
    ) -> Result<String, SparkWalletError> {
        Ok(self
            .ssp_client
            .register_wallet_webhook(url, secret, event_types)
            .await?)
    }

    /// Delete a wallet webhook from the SSP
    pub async fn delete_wallet_webhook(&self, webhook_id: &str) -> Result<bool, SparkWalletError> {
        Ok(self.ssp_client.delete_wallet_webhook(webhook_id).await?)
    }

    /// List all wallet webhooks registered with the SSP
    pub async fn list_wallet_webhooks(
        &self,
    ) -> Result<Vec<spark::ssp::WebhookEntry>, SparkWalletError> {
        Ok(self.ssp_client.list_wallet_webhooks().await?)
    }

    /// Signs `message` with the identity key, ECDSA over `SHA256(message)`.
    ///
    /// No domain separation is applied, so every message signed with this key
    /// shares one signature space. Keep your message space from colliding with
    /// anything else signed under it, and never sign a counterparty's message.
    pub async fn sign_message(&self, message: &str) -> Result<Signature, SparkWalletError> {
        Ok(self.spark_signer.sign_message(message.as_bytes()).await?)
    }

    /// Verifies a message was signed by the given public key and the signature is valid.
    #[expect(clippy::unused_async)]
    pub async fn verify_message(
        &self,
        message: &str,
        signature: &Signature,
        public_key: &PublicKey,
    ) -> Result<(), SparkWalletError> {
        spark::utils::verify_signature::verify_signature_ecdsa(
            &Secp256k1::new(),
            message,
            signature,
            public_key,
        )
        .map_err(|e| SparkWalletError::ValidationError(e.to_string()))
    }

    pub async fn sync(&self) -> Result<(), SparkWalletError> {
        let resumed = self.tree_service.resume_swaps().await;
        self.tree_service.refresh_leaves().await?;
        if resumed.output_stored {
            self.on_leaves_changed();
        }
        self.token_output_service.refresh_tokens_outputs().await?;
        // Claiming here any transfers that may have been missed in the event stream handling.
        // Note: recent counter swap transfers are skipped as they are claimed synchronously
        // by the Swap::swap_leaves() method. Older ones are claimed as fallback.
        self.claim_pending_transfers().await?;
        Ok(())
    }

    pub async fn withdraw(
        &self,
        withdrawal_address: &str,
        amount_sats: Option<u64>,
        exit_speed: ExitSpeed,
        fee_quote: CoopExitFeeQuote,
        transfer_id: Option<TransferId>,
    ) -> Result<WalletTransfer, SparkWalletError> {
        // Validate withdrawal address
        let withdrawal_address = self.parse_withdrawal_address(withdrawal_address)?;

        // Calculate the fee based on the exit speed
        let fee_sats = fee_quote.fee_sats(&exit_speed);
        trace!("Calculated fee for exit speed {exit_speed:?}: {fee_sats} sats",);

        // Withdraw leaves with retry logic for concurrent leaf spending
        let target_amounts = amount_sats
            .map(|amount_sats| TargetAmounts::new_amount_and_fee(amount_sats, Some(fee_sats)));
        let transfer = with_leafs_spent_retry!(
            self,
            target_amounts.as_ref(),
            "Withdrawal",
            |leaves_reservation| self.withdraw_inner(WithdrawInnerParams {
                address: withdrawal_address.clone(),
                exit_speed,
                leaves_reservation: &leaves_reservation,
                target_amounts: target_amounts.as_ref(),
                fee_sats,
                fee_quote_id: fee_quote.id.clone(),
                transfer_id: transfer_id.clone(),
            })
        )?;

        self.on_leaves_changed();

        create_transfer(
            transfer,
            &self.ssp_client,
            &self.htlc_service,
            self.identity_public_key,
            self.config.service_provider_config.identity_public_key,
        )
        .await
    }

    async fn withdraw_inner(
        &self,
        params: WithdrawInnerParams<'_>,
    ) -> Result<Transfer, ServiceError> {
        let WithdrawInnerParams {
            address,
            exit_speed,
            leaves_reservation,
            target_amounts,
            fee_sats,
            fee_quote_id,
            transfer_id,
        } = params;
        let withdraw_all = target_amounts.is_none();
        let (withdraw_leaves, fee_leaves, fee_quote_id) = if withdraw_all {
            (leaves_reservation.leaves.clone(), None, None)
        } else {
            let target_leaves =
                select_leaves_by_target_amounts(&leaves_reservation.leaves, target_amounts)?;
            (
                target_leaves.amount_leaves,
                target_leaves.fee_leaves,
                Some(fee_quote_id),
            )
        };

        // Check if the fee is greater than the amount when deducting the fee from it
        let withdraw_leaves_sum: u64 = withdraw_leaves.iter().map(|leaf| leaf.value).sum();
        if withdraw_all && fee_sats > withdraw_leaves_sum {
            trace!(
                "Insufficient funds for withdrawal: amount {} sats, fee {} sats",
                withdraw_leaves_sum, fee_sats
            );
            return Err(ServiceError::InsufficientFunds);
        }

        // Perform the cooperative exit with the SSP
        let transfer = self
            .coop_exit_service
            .coop_exit(CoopExitParams {
                leaves: with_node_id_keys(withdraw_leaves),
                withdrawal_address: &address,
                withdraw_all,
                exit_speed,
                fee_quote_id,
                fee_leaves: fee_leaves.map(with_node_id_keys),
                fee_sats,
                transfer_id,
            })
            .await?;

        Ok(transfer)
    }

    /// Loads the exit tree (each leaf plus its ancestor chain) from the durable
    /// tree store, so an exit builds with the operators offline: whatever chain was
    /// already stored is returned, and an incomplete one is left for the planner to
    /// skip.
    async fn load_exit_tree_nodes(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<HashMap<TreeNodeId, TreeNode>, SparkWalletError> {
        debug!(
            leaves = leaf_ids.len(),
            "load_exit_tree_nodes: loading exit tree from local storage"
        );
        let pedigrees = self.tree_service.load_exit_chains(leaf_ids).await?;
        let mut tree_nodes: HashMap<TreeNodeId, TreeNode> = HashMap::new();
        for pedigree in pedigrees {
            for node in pedigree.ancestors {
                tree_nodes.insert(node.id.clone(), node);
            }
            tree_nodes.insert(pedigree.leaf.id.clone(), pedigree.leaf);
        }
        for leaf_id in leaf_ids {
            if !tree_nodes.contains_key(leaf_id) {
                warn!("Leaf {leaf_id} is not in local storage; cannot exit it");
            }
        }
        debug!(
            requested = leaf_ids.len(),
            loaded = tree_nodes.len(),
            "load_exit_tree_nodes: exit tree loaded"
        );
        Ok(tree_nodes)
    }

    /// Resolves an [`ExitLeafSelection`] into concrete leaf IDs and the
    /// profitability filter. `Auto` and `Exiting` keep only profitable leaves;
    /// `Specific` exits exactly the requested leaves regardless of profitability.
    async fn resolve_leaf_selection(
        &self,
        selection: ExitLeafSelection,
    ) -> Result<(Vec<TreeNodeId>, UnilateralExitLeafFilter), SparkWalletError> {
        match selection {
            ExitLeafSelection::Auto => {
                // Every stored leaf is one of ours, so Auto sweeps all of them and
                // lets the planner drop the few that are unexitable (terminal status,
                // no refund) or unprofitable. That includes the non-available ones (a
                // mid-exit leaf the operators now report OnChain, so Auto resumes it)
                // and the missing-from-operators ones, which are the operator-dropped
                // case unilateral exit exists for: they count towards the balance, so
                // omitting them would strand exactly the funds most at risk.
                let leaves = self.tree_service.list_leaves().await?;
                let mut leaf_ids: Vec<TreeNodeId> = leaves
                    .available
                    .into_iter()
                    .chain(leaves.not_available)
                    .chain(leaves.available_missing_from_operators)
                    .map(|l| l.id)
                    .collect();
                leaf_ids.sort();
                leaf_ids.dedup();
                Ok((leaf_ids, UnilateralExitLeafFilter::ProfitableOnly))
            }
            ExitLeafSelection::Exiting => {
                let mut leaf_ids: Vec<TreeNodeId> = self
                    .list_leaves_with_status(&EXITING_STATUSES)
                    .await?
                    .into_iter()
                    .map(|l| l.id)
                    .collect();
                leaf_ids.sort();
                leaf_ids.dedup();
                Ok((leaf_ids, UnilateralExitLeafFilter::ProfitableOnly))
            }
            ExitLeafSelection::Specific(mut leaf_ids) => {
                // Dedup so a leaf listed twice is exited once, mirroring Auto. A
                // duplicate would otherwise be re-selected with its refund uncovered
                // and corrupt the plan (an empty-funded branch, or a sweep spending
                // one refund outpoint twice). Order is irrelevant: the cost pass
                // sorts leaves by value regardless.
                leaf_ids.sort();
                leaf_ids.dedup();
                Ok((leaf_ids, UnilateralExitLeafFilter::All))
            }
        }
    }

    /// Best-effort refresh so an exit plans against the latest tree state.
    /// Non-fatal: when the operators are unreachable the exit proceeds from
    /// whatever the durable store already holds.
    pub async fn refresh_before_exit(&self) {
        if let Err(e) = self.tree_service.refresh_leaves().await {
            warn!("unilateral exit: refresh failed, planning from local state: {e:?}");
        }
        // An exit is planned entirely from stored chains, so resolve the missing
        // ones here rather than relying on whatever the caller has scheduled.
        // Backoff is ignored: a leaf still inside its retry delay would otherwise
        // be left un-exitable with no later pass before the exit is planned.
        if let Err(e) = self.exit_chain_resolver.resolve_all_missing_chains().await {
            warn!(
                "unilateral exit: resolving exit chains failed, planning from local state: {e:?}"
            );
        }
    }

    /// Reads out the wallet's whole unilateral exit state: every stored leaf
    /// with its ancestor chain.
    pub async fn export_exit_state(&self) -> Result<ExitStateExport, SparkWalletError> {
        let leaf_ids = self.tree_service.list_leaves().await?.leaf_ids();
        let pedigrees = self.tree_service.load_exit_chains(&leaf_ids).await?;
        debug!(
            leaves = leaf_ids.len(),
            exported = pedigrees.len(),
            "export_exit_state: read exit state from local storage"
        );
        Ok(ExitStateExport { pedigrees })
    }

    /// Merges a previously exported exit state back into the tree store,
    /// without contacting the operators.
    ///
    /// A leaf this wallet is not the recorded owner of is dropped: the store
    /// holds this wallet's leaves only. Ancestors are taken as they come, since
    /// they are shared nodes that are not reliably owner-attributed and are
    /// validated by chaining from an owned leaf. A leaf named twice is
    /// considered once, on its first entry, so no leaf is written with another
    /// entry's chain.
    ///
    /// A leaf and its chain are weighed as one pair, since a leaf matches only
    /// the chain it was exported with. Nothing about a pair says how recent it
    /// is, so a leaf the store already holds keeps what it has as long as that
    /// backs an exit; only one whose stored chain does not is replaced, and only
    /// by an incoming pair that links its own leaf to a root. A leaf the store
    /// does not hold is inserted, with its chain when that chain links it and
    /// without one otherwise, leaving the chain resolver to complete it.
    ///
    /// A leaf spent since the export is one the store no longer holds, so it is
    /// inserted and spendable again until a refresh reconciles it against the
    /// operators. Inserting a leaf, or replacing the row of one already held,
    /// also drops the mark the store keeps for a leaf the operators no longer
    /// report; a leaf written as a chain alone, or not written at all, keeps it.
    pub async fn import_exit_state(
        &self,
        pedigrees: Vec<LeafPedigree>,
    ) -> Result<ExitStateImport, SparkWalletError> {
        let mut skipped_foreign_leaves: usize = 0;
        let mut skipped_conflicting_leaves: usize = 0;
        let mut skipped_chains: usize = 0;
        let mut imported_leaves: usize = 0;
        let mut seen_leaf_ids: HashSet<TreeNodeId> = HashSet::new();
        let mut owned: Vec<LeafPedigree> = Vec::new();
        for pedigree in pedigrees {
            // An absent owner key is not this wallet's: it is filled in from
            // what an operator reported, and nothing else vouches for the leaf.
            if pedigree.leaf.owner_identity_public_key != Some(self.identity_public_key) {
                skipped_foreign_leaves = skipped_foreign_leaves.saturating_add(1);
            } else if seen_leaf_ids.insert(pedigree.leaf.id.clone()) {
                owned.push(pedigree);
            } else {
                skipped_chains = skipped_chains.saturating_add(1);
            }
        }

        if !owned.is_empty() {
            // The whole stored state, not just the incoming leaves': an incoming
            // ancestor is checked against the wallet's copy of that node, which
            // may hang under a leaf this import does not name.
            let stored_leaf_ids = self.tree_service.list_leaves().await?.leaf_ids();
            let stored = self.tree_service.load_exit_chains(&stored_leaf_ids).await?;
            let stored_nodes: HashMap<TreeNodeId, TreeNode> = stored
                .iter()
                .flat_map(|pedigree| {
                    std::iter::once(&pedigree.leaf).chain(pedigree.ancestors.iter())
                })
                .map(|node| (node.id.clone(), node.clone()))
                .collect();
            let held: HashMap<&TreeNodeId, &LeafPedigree> = stored
                .iter()
                .map(|pedigree| (&pedigree.leaf.id, pedigree))
                .collect();

            // A leaf whose row the import does not change is written as a chain
            // alone, which leaves the row (and what the store tracks on it) as
            // it stands.
            let mut to_restore: Vec<LeafPedigree> = Vec::new();
            let mut chains_only: Vec<LeafPedigree> = Vec::new();
            for mut incoming in owned {
                let parts = importable_parts(&incoming, &stored_nodes);
                if let Some(held) = held.get(&incoming.leaf.id) {
                    if parts != ImportableParts::LeafAndChain
                        || chain_reaches_root(&held.leaf, &held.ancestors)
                    {
                        skipped_chains = skipped_chains.saturating_add(1);
                        continue;
                    }
                    imported_leaves = imported_leaves.saturating_add(1);
                    if incoming.leaf == held.leaf {
                        chains_only.push(incoming);
                    } else {
                        to_restore.push(incoming);
                    }
                } else {
                    if parts == ImportableParts::Nothing {
                        skipped_conflicting_leaves = skipped_conflicting_leaves.saturating_add(1);
                        continue;
                    }
                    if parts == ImportableParts::LeafOnly {
                        // Goes in with no chain rather than one that cannot
                        // back an exit. An empty chain reads as unknown and
                        // leaves any stored one alone, which for a leaf the
                        // store does not hold is nothing.
                        incoming.ancestors = Vec::new();
                        skipped_chains = skipped_chains.saturating_add(1);
                    }
                    imported_leaves = imported_leaves.saturating_add(1);
                    to_restore.push(incoming);
                }
            }

            if !to_restore.is_empty() {
                self.tree_service.restore_leaves(&to_restore).await?;
            }
            self.tree_service.restore_exit_chains(&chains_only).await?;
        }

        debug!(
            imported_leaves,
            skipped_foreign_leaves,
            skipped_conflicting_leaves,
            skipped_chains,
            "import_exit_state: merged exit state into local storage"
        );
        Ok(ExitStateImport {
            imported_leaves,
            skipped_foreign_leaves,
            skipped_conflicting_leaves,
            skipped_chains,
        })
    }

    /// The leaves an exit would move and the tree behind them. Held apart from
    /// quoting and planning so the chain can be asked what those leaves have
    /// already done first, which is what lets both be priced on the work left.
    pub async fn load_exit_context(
        &self,
        selection: ExitLeafSelection,
    ) -> Result<ExitContext, SparkWalletError> {
        self.refresh_before_exit().await;
        self.load_selected_exit_context(selection).await
    }

    /// The context of `selection` from the leaves and chains the tree store holds.
    pub async fn load_selected_exit_context(
        &self,
        selection: ExitLeafSelection,
    ) -> Result<ExitContext, SparkWalletError> {
        let (leaf_ids, filter) = self.resolve_leaf_selection(selection).await?;
        let tree_nodes = self.load_exit_tree_nodes(&leaf_ids).await?;
        Ok(ExitContext {
            leaf_ids,
            filter,
            tree_nodes,
        })
    }

    /// Quotes the funding needed for a unilateral exit of the context's leaves.
    #[allow(clippy::too_many_arguments)]
    pub fn quote_unilateral_exit(
        &self,
        context: &ExitContext,
        fee_rate_sat_per_kw: u64,
        funding_input_weight: u64,
        funding_output_script_len: usize,
        change_dust_limit: u64,
        funding_strategy: CpfpFundingStrategy,
        destination_script_len: usize,
        on_chain: &ExitChainState,
    ) -> Result<spark::services::UnilateralExitQuote, SparkWalletError> {
        Ok(spark::services::quote_unilateral_exit(
            &context.tree_nodes,
            &context.leaf_ids,
            context.filter,
            funding_input_weight,
            funding_output_script_len,
            change_dust_limit,
            funding_strategy,
            fee_rate_sat_per_kw,
            destination_script_len,
            on_chain,
        )?)
    }

    /// Plans a unilateral exit over an already-loaded context and derives each
    /// leaf's refund address. `Auto` keeps only profitable leaves; `Specific`
    /// exits every requested one.
    pub fn prepare_unilateral_exit_plan(
        &self,
        context: &ExitContext,
        fee_rate_sat_per_kw: u64,
        inputs: Vec<CpfpInput>,
        funding_strategy: CpfpFundingStrategy,
        destination_script_len: usize,
        on_chain: &ExitChainState,
    ) -> Result<spark::services::UnilateralExitPlan, SparkWalletError> {
        let plan = spark::services::plan_unilateral_exit(
            context.tree_nodes.clone(),
            &context.leaf_ids,
            context.filter,
            inputs,
            funding_strategy,
            fee_rate_sat_per_kw,
            destination_script_len,
            on_chain,
        )?;
        debug!(
            fee_rate_sat_per_kw,
            selected_leaves = plan.selected_leaves.len(),
            tree_nodes = plan.tree_nodes.len(),
            has_fan_out = plan.fan_out_psbt.is_some(),
            ?funding_strategy,
            "prepare_unilateral_exit_plan: planned"
        );

        let selected_ids: Vec<TreeNodeId> =
            plan.selected_leaves.iter().map(|l| l.id.clone()).collect();
        let refund_addresses = crate::leaf_refund_addresses(
            &plan.tree_nodes,
            &selected_ids,
            self.config.network.into(),
        );
        if let Some(leaf) = selected_ids
            .iter()
            .find(|id| !refund_addresses.contains_key(*id))
        {
            // Selection already drops a leaf with no refund_tx, so the only way
            // here is a refund paying a script no address describes.
            return Err(SparkWalletError::Generic(format!(
                "leaf {leaf} has no refund address to sweep from"
            )));
        }

        Ok(plan)
    }

    /// Builds a complete unilateral exit from `plan` and the `state` a scan
    /// resolved, and signs the CPFP children the wallet pays for: those of
    /// refunds without an anchor, which spend the refund's own output under the
    /// leaf's key. The caller signs the funding's children in `to_sign`.
    pub async fn build_unilateral_exit(
        &self,
        plan: &spark::services::UnilateralExitPlan,
        state: &ExitChainState,
        fee_rate_sat_per_kw: u64,
    ) -> Result<UnilateralExitBuild, SparkWalletError> {
        let mut build =
            crate::unilateral_exit::build_unilateral_exit(plan, state, fee_rate_sat_per_kw)?;
        for tx in build
            .branches
            .iter_mut()
            .flat_map(|branch| branch.txs.iter_mut())
        {
            if let Some(leaf_id) = tx.node_id.as_ref()
                && let Some(child) = tx.cpfp_tx.take()
            {
                tx.cpfp_tx = Some(
                    self.sign_refund_cpfp_tx(leaf_id, &tx.base_tx, child)
                        .await?,
                );
            }
        }
        Ok(build)
    }

    /// Signs the CPFP child of a refund without an anchor in a unilateral exit,
    /// with the key of the leaf the refund pays.
    async fn sign_refund_cpfp_tx(
        &self,
        leaf_id: &TreeNodeId,
        refund_tx: &Transaction,
        mut child: Transaction,
    ) -> Result<Transaction, SparkWalletError> {
        let prevout = refund_tx.output.first().ok_or_else(|| {
            SparkWalletError::Generic(format!("refund tx for leaf {leaf_id} has no outputs"))
        })?;
        let sighash = sighash_from_multi_input_tx(&child, 0, std::slice::from_ref(prevout))
            .map_err(|e| SparkWalletError::Generic(format!("Failed to compute sighash: {e}")))?;
        let sig = self
            .spark_signer
            .sign_leaf_refund_spend(leaf_id, &sighash.to_byte_array())
            .await?;
        let input = child.input.first_mut().ok_or_else(|| {
            SparkWalletError::Generic(format!("refund child for leaf {leaf_id} has no inputs"))
        })?;
        input.witness = Witness::from_slice(&[sig.serialize()]);
        Ok(child)
    }

    /// Builds a sweep PSBT that pulls every leaf's refund output and every
    /// leaf's terminal CPFP-change output into a single payment to
    /// `destination`. Refund inputs are signed internally; CPFP-change inputs
    /// are left unsigned for an external signer. Also builds a sweep whose
    /// output is below the dust limit of `destination`: nodes do not relay such
    /// a sweep.
    #[expect(clippy::too_many_lines)]
    pub async fn create_refund_sweep_transaction(
        &self,
        refund_outputs: Vec<RefundOutput>,
        cpfp_change_inputs: Vec<CpfpChangeInput>,
        destination: Address,
        fee_rate_sat_per_kw: u64,
    ) -> Result<bitcoin::Psbt, SparkWalletError> {
        use bitcoin::psbt::{Input as PsbtInput, Psbt};

        if refund_outputs.is_empty() {
            return Err(SparkWalletError::ValidationError(
                "At least one refund output is required".to_string(),
            ));
        }
        debug!(
            refund_outputs = refund_outputs.len(),
            cpfp_change_inputs = cpfp_change_inputs.len(),
            fee_rate_sat_per_kw,
            "create_refund_sweep_transaction"
        );

        let secp = Secp256k1::new();
        let network: bitcoin::Network = self.config.network.into();

        let input_count = refund_outputs
            .len()
            .saturating_add(cpfp_change_inputs.len());
        let mut tx_inputs = Vec::with_capacity(input_count);
        let mut prev_outputs = Vec::with_capacity(input_count);
        let mut total_value: u64 = 0;
        let mut total_input_weight: u64 = 0;

        // Signal opt-in RBF (BIP125) on every input so an unconfirmed low-fee
        // sweep can be replaced by a higher-fee rebuild. The sequence is set
        // before signing, so the refund-spend signatures commit to it.
        for refund_output in &refund_outputs {
            tx_inputs.push(TxIn {
                previous_output: refund_output.outpoint,
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                ..Default::default()
            });
            let pubkey = self
                .spark_signer
                .get_public_key_for_leaf(&refund_output.signing_key.derived_from)
                .await?;
            let addr = Address::p2tr(&secp, pubkey.x_only_public_key().0, None, network);
            prev_outputs.push(TxOut {
                value: Amount::from_sat(refund_output.value),
                script_pubkey: addr.script_pubkey(),
            });
            total_value = total_value
                .checked_add(refund_output.value)
                .ok_or_else(|| {
                    SparkWalletError::ValidationError("Total value overflow".to_string())
                })?;
            total_input_weight = total_input_weight
                .saturating_add(spark::services::p2tr_key_path_input_weight().to_wu());
        }

        for change_input in &cpfp_change_inputs {
            tx_inputs.push(TxIn {
                previous_output: change_input.outpoint,
                sequence: bitcoin::Sequence::ENABLE_RBF_NO_LOCKTIME,
                ..Default::default()
            });
            prev_outputs.push(change_input.witness_utxo.clone());
            total_value = total_value
                .checked_add(change_input.witness_utxo.value.to_sat())
                .ok_or_else(|| {
                    SparkWalletError::ValidationError("Total value overflow".to_string())
                })?;
            total_input_weight =
                total_input_weight.saturating_add(change_input.signed_input_weight);
        }

        let dest_script = destination.script_pubkey();
        let fee = spark::services::compute_sweep_fee(
            bitcoin::Weight::from_wu(total_input_weight),
            dest_script.len(),
            fee_rate_sat_per_kw,
        );
        if total_value <= fee {
            return Err(SparkWalletError::ValidationError(format!(
                "Total value {total_value} sats is not enough to cover fee {fee} sats"
            )));
        }
        let output_value = total_value.saturating_sub(fee);

        let unsigned_tx = Transaction {
            version: Version::TWO,
            lock_time: LockTime::ZERO,
            input: tx_inputs,
            output: vec![TxOut {
                value: Amount::from_sat(output_value),
                script_pubkey: dest_script,
            }],
        };

        let mut psbt = Psbt::from_unsigned_tx(unsigned_tx.clone())
            .map_err(|e| SparkWalletError::Generic(format!("Failed to build sweep PSBT: {e}")))?;

        let mut inputs = Vec::with_capacity(psbt.inputs.len());
        for (i, (refund_output, prev_output)) in
            refund_outputs.iter().zip(&prev_outputs).enumerate()
        {
            let sighash =
                sighash_from_multi_input_tx(&unsigned_tx, i, &prev_outputs).map_err(|e| {
                    SparkWalletError::Generic(format!("Failed to compute sighash: {e}"))
                })?;
            let sig = self
                .spark_signer
                .sign_leaf_refund_spend(
                    &refund_output.signing_key.derived_from,
                    &sighash.to_byte_array(),
                )
                .await?;
            inputs.push(PsbtInput {
                witness_utxo: Some(prev_output.clone()),
                final_script_witness: Some(Witness::from_slice(&[sig.serialize()])),
                ..Default::default()
            });
        }
        inputs.extend(cpfp_change_inputs.iter().map(|change_input| PsbtInput {
            witness_utxo: Some(change_input.witness_utxo.clone()),
            ..Default::default()
        }));
        psbt.inputs = inputs;
        Ok(psbt)
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<WalletEvent> {
        self.event_manager.listen()
    }

    /// Spawns the operator event stream, leaf/token refresh, and auto-optimizer.
    /// Callers must invoke this once their `subscribe_events()` listener is
    /// attached; the first `WalletEvent::Synced` is otherwise dropped because no
    /// receiver is connected to the broadcast channel yet. Background tasks run
    /// until the cancellation token configured via
    /// [`WalletBuilder::with_cancellation_token`] fires (or, when none was
    /// provided, until the wallet is dropped).
    ///
    /// Subsequent calls are no-ops, so it is safe to call this defensively
    /// (e.g. before every payment) without spawning duplicate subscriptions.
    pub async fn start_background_processing(&self) {
        self.background_started
            .get_or_init(|| async {
                // `take()` moves the receiver into the background processor.
                // Holding it on `self` instead would keep the `watch::Sender`
                // open and stall `Sender::closed()` (used by the SDK's
                // `disconnect`) until the wallet itself dropped.
                let Some(cancellation_token) = self.cancellation_token.lock().await.take() else {
                    return;
                };
                let reconnect_interval =
                    Duration::from_secs(self.config.reconnect_interval_seconds);
                let background_processor = Arc::new(BackgroundProcessor::new(
                    Arc::clone(&self.operator_pool),
                    Arc::clone(&self.event_manager),
                    self.identity_public_key,
                    reconnect_interval,
                    Arc::clone(&self.tree_service),
                    Arc::clone(&self.ssp_client),
                    Arc::clone(&self.transfer_service),
                    Arc::clone(&self.htlc_service),
                    Arc::clone(&self.leaf_optimizer),
                    self.config.leaf_auto_optimize_enabled,
                    self.exit_state_changed_rx.clone(),
                    Arc::clone(&self.token_service),
                    self.config.token_outputs_optimization_options.clone(),
                    self.config.max_concurrent_claims,
                ));
                background_processor.run_background_tasks(cancellation_token);
            })
            .await;
    }

    /// Returns the balances of all tokens in the wallet.
    ///
    /// Balances are returned in a map keyed by the token identifier.
    pub async fn get_token_balances(
        &self,
    ) -> Result<HashMap<String, TokenBalance>, SparkWalletError> {
        let token_balances = self.token_output_service.get_token_balances().await?;

        let balances = token_balances
            .into_iter()
            .map(|(token_metadata, balance)| {
                let identifier = token_metadata.identifier.clone();
                (
                    identifier,
                    TokenBalance {
                        balance,
                        token_metadata,
                    },
                )
            })
            .collect();

        Ok(balances)
    }

    pub async fn list_token_transactions(
        &self,
        request: ListTokenTransactionsRequest,
    ) -> Result<PagingResult<TokenTransaction>, SparkWalletError> {
        self.token_service
            .query_token_transactions(
                QueryTokenTransactionsFilter {
                    owner_public_keys: request.owner_public_keys,
                    issuer_public_keys: request.issuer_public_keys,
                    token_ids: request.token_ids,
                    output_ids: request.output_ids,
                },
                request.paging,
            )
            .await
            .map_err(Into::into)
    }

    /// Queries token transactions by their hashes.
    ///
    /// Limited to 100 hashes per request.
    pub async fn get_token_transactions_by_hashes(
        &self,
        hashes: Vec<String>,
    ) -> Result<Vec<TokenTransaction>, SparkWalletError> {
        self.token_service
            .query_token_transactions_by_hashes(hashes)
            .await
            .map_err(Into::into)
    }

    /// Reconciles the local token-output store for a single token tx.
    pub async fn process_token_transaction(
        &self,
        transaction: &TokenTransaction,
    ) -> Result<(), SparkWalletError> {
        self.token_service
            .update_token_outputs_for_transaction(transaction, &self.identity_public_key)
            .await?;
        Ok(())
    }

    pub fn get_token_l1_address(&self) -> Result<String, SparkWalletError> {
        let compressed_pubkey =
            bitcoin::key::CompressedPublicKey::from_slice(&self.identity_public_key.serialize())
                .map_err(|e| SparkWalletError::ValidationError(e.to_string()))?;
        Ok(Address::p2wpkh(
            &compressed_pubkey,
            bitcoin::Network::from(self.config.network),
        )
        .to_string())
    }

    /// Returns the metadata for the given tokens as the operators report it, without reading the
    /// token output store.
    pub async fn query_tokens_metadata(
        &self,
        token_identifiers: &[&str],
        issuer_public_keys: &[PublicKey],
    ) -> Result<Vec<TokenMetadata>, SparkWalletError> {
        self.token_service
            .query_tokens_metadata(token_identifiers, issuer_public_keys)
            .await
            .map_err(Into::into)
    }

    pub async fn get_issuer_token_balance(&self) -> Result<TokenBalance, SparkWalletError> {
        let token_identifier = self.get_issuer_token_metadata().await?.identifier;
        let token_balances = self.get_token_balances().await?;

        Ok(token_balances
            .get(&token_identifier)
            .ok_or(SparkWalletError::Generic(
                "No issuer token found".to_string(),
            ))?
            .clone())
    }

    pub async fn get_issuer_token_metadata(&self) -> Result<TokenMetadata, SparkWalletError> {
        Ok(self.token_service.get_issuer_token_metadata().await?)
    }

    /// Fulfills a Spark invoice by paying the requested asset (Bitcoin or token) and amount (optional).
    ///
    /// # Arguments
    /// * `invoice` - The Spark invoice to fulfill
    /// * `amount` - The amount to pay in base units. Must be provided if the invoice doesn't include an amount. If it does, amount is ignored.
    pub(crate) fn parse_and_validate_spark_invoice(
        &self,
        invoice_str: &str,
    ) -> Result<SparkAddress, SparkWalletError> {
        let invoice = SparkAddress::from_str(invoice_str)?;

        let Some(invoice_fields) = &invoice.spark_invoice_fields else {
            return Err(SparkWalletError::InvalidAddress(format!(
                "Invoice does not include Spark invoice fields: {invoice:?}"
            )));
        };

        if let Some(expiry_time) = invoice_fields.expiry_time
            && expiry_time < SystemTime::now()
        {
            return Err(SparkWalletError::InvalidAddress(format!(
                "Invoice has expired at {}",
                expiry_time
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
            )));
        }

        if let Some(sender_public_key) = invoice_fields.sender_public_key
            && sender_public_key != self.identity_public_key
        {
            return Err(SparkWalletError::InvalidAddress(format!(
                "Invoice sender public key does not match identity public key: {sender_public_key}"
            )));
        }

        Ok(invoice)
    }

    pub async fn fulfill_spark_invoice(
        &self,
        invoice_str: &str,
        amount: Option<u128>,
        transfer_id: Option<TransferId>,
    ) -> Result<FulfillSparkInvoiceResult, SparkWalletError> {
        let invoice = self.parse_and_validate_spark_invoice(invoice_str)?;
        let Some(invoice_fields) = &invoice.spark_invoice_fields else {
            return Err(SparkWalletError::InvalidAddress(format!(
                "Invoice does not include Spark invoice fields: {invoice:?}"
            )));
        };

        match &invoice_fields.payment_type {
            Some(SparkAddressPaymentType::SatsPayment(payment)) => {
                let amount = if let Some(invoice_amount) = payment.amount {
                    invoice_amount
                } else {
                    let amount = amount.ok_or(SparkWalletError::Generic(
                        "Amount is required when invoice does not include an amount".to_string(),
                    ))?;
                    u64::try_from(amount).map_err(|_| {
                        SparkWalletError::ValidationError(format!(
                            "Amount {amount} exceeds the maximum sats amount"
                        ))
                    })?
                };

                let transfer = self
                    .transfer_with_invoice(
                        amount,
                        &invoice,
                        transfer_id,
                        Some(invoice_str.to_string()),
                    )
                    .await?;

                Ok(FulfillSparkInvoiceResult::Transfer(Box::new(transfer)))
            }
            Some(SparkAddressPaymentType::TokensPayment(_)) => {
                self.pay_token_invoice(invoice_str, amount).await
            }
            None => Err(SparkWalletError::InvalidAddress(
                "Invoice does not include payment type".to_string(),
            )),
        }
    }

    pub async fn query_spark_invoices(
        &self,
        invoices: Vec<String>,
    ) -> Result<Vec<QuerySparkInvoiceResult>, SparkWalletError> {
        let response = self
            .operator_pool
            .get_coordinator()
            .client
            .query_spark_invoices(QuerySparkInvoicesRequest {
                invoice: invoices,
                limit: 0,
                offset: 0,
            })
            .await?;

        response
            .invoice_statuses
            .into_iter()
            .map(TryInto::try_into)
            .collect()
    }

    pub async fn query_wallet_settings(&self) -> Result<WalletSettings, SparkWalletError> {
        self.operator_pool
            .get_coordinator()
            .client
            .query_wallet_setting()
            .await?
            .wallet_setting
            .ok_or(SparkWalletError::Generic(
                "Response doesn't include wallet settings".to_string(),
            ))?
            .try_into()
    }

    /// Updates the wallet settings, leaving any setting passed as `None`
    /// untouched. Passing `None` for every setting performs no request.
    pub async fn update_wallet_settings(
        &self,
        private_enabled: Option<bool>,
        master_identity_public_key: Option<MasterIdentityPublicKeyUpdate>,
    ) -> Result<(), SparkWalletError> {
        // The operator rejects an update that carries no field.
        if private_enabled.is_none() && master_identity_public_key.is_none() {
            return Ok(());
        }

        self.operator_pool
            .get_coordinator()
            .client
            .update_wallet_setting(UpdateWalletSettingRequest {
                private_enabled,
                master_identity_public_key: master_identity_public_key.map(|update| match update {
                    MasterIdentityPublicKeyUpdate::Set(key) => {
                        ProtoMasterIdentityPublicKey::SetMasterIdentityPublicKey(
                            key.serialize().to_vec(),
                        )
                    }
                    MasterIdentityPublicKeyUpdate::Clear => {
                        ProtoMasterIdentityPublicKey::ClearMasterIdentityPublicKey(true)
                    }
                }),
            })
            .await?;
        Ok(())
    }

    /// Sums the available leaves of an arbitrary wallet, using this wallet's
    /// own session.
    ///
    /// Under Spark private mode the operators serve identity-keyed reads only
    /// to the target wallet's owner or its designated master identity, and
    /// return nothing otherwise.
    #[cfg(feature = "test-utils")]
    pub async fn query_available_balance_of(
        &self,
        identity_public_key: &PublicKey,
    ) -> Result<u64, SparkWalletError> {
        let response = self
            .operator_pool
            .get_coordinator()
            .client
            .query_nodes(QueryNodesRequest {
                source: Some(QueryNodesSource::OwnerIdentityPubkey(
                    identity_public_key.serialize().to_vec(),
                )),
                statuses: vec![ProtoTreeNodeStatus::Available as i32],
                network: self.config.network.to_proto_network() as i32,
                include_parents: false,
                offset: 0,
                limit: 100,
            })
            .await?;

        Ok(response.nodes.values().map(|node| node.value).sum())
    }

    /// Swaps the leaves `leaf_ids` with the SSP for leaves of `target_amounts`,
    /// or of the SSP's choice when unset.
    #[cfg(feature = "test-utils")]
    pub async fn swap_leaves(
        &self,
        leaf_ids: &[TreeNodeId],
        target_amounts: Option<Vec<u64>>,
    ) -> Result<Vec<WalletLeaf>, SparkWalletError> {
        let reservation = self
            .tree_service
            .reserve_leaves_by_ids(leaf_ids, ReservationPurpose::Swap)
            .await?;
        let claimed = match self
            .swap_service
            .swap_leaves(
                &with_node_id_keys(reservation.leaves.clone()),
                target_amounts,
                Swap::reservation_transfer_id(&reservation.id),
            )
            .await
        {
            Ok(claimed) => claimed,
            Err(e) => {
                let _ = self.tree_service.cancel_reservation(reservation).await;
                return Err(e.into());
            }
        };
        self.tree_service
            .finalize_reservation(reservation.id, Some(&claimed))
            .await?;
        self.on_leaves_changed();
        Ok(claimed.into_iter().map(WalletLeaf::from).collect())
    }

    /// Manually drives leaf optimization, blocking until the requested work
    /// is done.
    ///
    /// - `max_rounds = None`: run until no further optimization is productive.
    /// - `max_rounds = Some(n)`: execute up to `n` rounds and return.
    ///
    /// Manual runs do not emit `AutoOptimizationEvent`s — only the background
    /// auto-optimizer produces events. Use the return value to track outcome.
    ///
    /// Returns [`OptimizationError::AlreadyRunning`] if another run (auto or
    /// manual) is in flight, or [`OptimizationError::Cancelled`] if the run
    /// was cancelled while in progress.
    pub async fn optimize_leaves(
        &self,
        max_rounds: Option<u32>,
    ) -> Result<OptimizationOutcome, OptimizationError> {
        self.leaf_optimizer.run(max_rounds).await
    }

    /// Selects leaves with automatic retry logic.
    ///
    /// This method implements a multi-level retry strategy:
    /// 1. Outer retry loop (up to `SELECT_LEAVES_MAX_RETRIES` times) handles general failures like
    ///    attempting to pay before initial sync by refreshing leaves between retries.
    /// 2. Inner retry logic handles insufficient funds when optimization is in progress by
    ///    cancelling the optimization and retrying once.
    async fn select_leaves_with_retry(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<spark::tree::LeavesReservation, SparkWalletError> {
        self.reserve_leaves_with_retry(LeafTarget::Amounts(target_amounts))
            .await
    }

    /// [`select_leaves_with_retry`](Self::select_leaves_with_retry) for any
    /// [`LeafTarget`].
    async fn reserve_leaves_with_retry(
        &self,
        target: LeafTarget<'_>,
    ) -> Result<spark::tree::LeavesReservation, SparkWalletError> {
        use spark::tree::TreeServiceError;

        let mut reservation: Option<spark::tree::LeavesReservation> = None;

        for i in 0..SELECT_LEAVES_MAX_RETRIES {
            // Try to select leaves with inner optimization retry logic
            let reserve_result = self.try_select_leaves_with_optimization_retry(target).await;

            let selection_error = match reserve_result {
                Ok(r) => {
                    reservation = Some(r);
                    break;
                }
                Err(e) => {
                    error!("Failed to select leaves: {e:?}");
                    e
                }
            };

            // Refresh leaves at most once per wallet instance from this code
            // path. The first failure may be the startup race (payment fires
            // before initial sync populates the cache); subsequent failures
            // are almost always genuine in-process contention or true
            // insufficient funds, both of which a fresh refresh wouldn't
            // resolve. The periodic + post-payment sync keeps the cache
            // fresh in steady state, so re-refreshing on every retry just
            // hammers the operators.
            //
            // `OnceCell::get_or_init` provides single-flight: a startup
            // payment spike sees the first caller drive the refresh while
            // the rest suspend on the cell. Once it completes, all later
            // callers short-circuit with a single atomic load — no spurious
            // InsufficientFunds bouncing during the very first refresh.
            self.select_leaves_refresh
                .get_or_init(|| async {
                    info!("First select-leaves failure: refreshing leaves once");
                    if let Err(e) = self.tree_service.refresh_leaves().await {
                        warn!("Initial refresh_leaves failed (will rely on periodic sync): {e:?}");
                    }
                })
                .await;

            // Check if we have enough funds after refresh. A failed swap can
            // leave its leaves locked, so a low balance alone is no shortfall:
            // report what the selection failed with.
            if let Some(total_sats) = target.total_sats() {
                let available_balance = self.tree_service.get_available_balance().await?;
                if available_balance < total_sats {
                    info!("Not enough funds to select leaves after refresh");
                    return Err(selection_error);
                }
            }

            // Sleep between retries (except on the last one)
            if i < SELECT_LEAVES_MAX_RETRIES - 1 {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }

        reservation.ok_or_else(|| {
            TreeServiceError::Generic("Failed to select leaves after all retries".to_string())
                .into()
        })
    }

    /// Inner helper that tries to select leaves and handles optimization cancellation.
    ///
    /// If `select_leaves` fails with `InsufficientFunds` and the optimizer has reserved
    /// leaves, this method cancels the optimization and retries once.
    async fn try_select_leaves_with_optimization_retry(
        &self,
        target: LeafTarget<'_>,
    ) -> Result<spark::tree::LeavesReservation, SparkWalletError> {
        use spark::tree::TreeServiceError;

        match self.reserve_leaves_once(target).await {
            Ok(reservation) => Ok(reservation),
            Err(TreeServiceError::InsufficientFunds) => {
                // Check if optimization has reserved leaves
                if self.leaf_optimizer.is_running() {
                    debug!(
                        "Insufficient funds with optimization in progress, cancelling optimization and retrying"
                    );

                    // Cancel optimization and wait for it to release leaves
                    if let Err(e) = self.leaf_optimizer.cancel().await {
                        debug!("Failed to cancel optimization: {:?}", e);
                    }

                    Ok(self.reserve_leaves_once(target).await?)
                } else {
                    Err(TreeServiceError::InsufficientFunds.into())
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn reserve_leaves_once(
        &self,
        target: LeafTarget<'_>,
    ) -> Result<spark::tree::LeavesReservation, spark::tree::TreeServiceError> {
        use spark::tree::ReservationPurpose;

        let (purpose, options) = (ReservationPurpose::Payment, SelectLeavesOptions::default());
        match target {
            LeafTarget::Amounts(target_amounts) => {
                self.tree_service
                    .select_leaves(target_amounts, purpose, options)
                    .await
            }
            LeafTarget::Split(amounts) => {
                self.tree_service
                    .select_leaves_for_amounts(amounts, purpose, options)
                    .await
            }
        }
    }
}

/// What a payment reserves leaves for.
#[derive(Clone, Copy)]
enum LeafTarget<'a> {
    /// The amounts, all the available leaves when unset.
    Amounts(Option<&'a TargetAmounts>),
    /// A separate set of leaves funding each amount exactly.
    Split(&'a [u64]),
}

impl<'a> From<Option<&'a TargetAmounts>> for LeafTarget<'a> {
    fn from(target_amounts: Option<&'a TargetAmounts>) -> Self {
        Self::Amounts(target_amounts)
    }
}

impl LeafTarget<'_> {
    fn total_sats(self) -> Option<u64> {
        match self {
            Self::Amounts(target_amounts) => target_amounts.map(TargetAmounts::total_sats),
            Self::Split(amounts) => Some(amounts.iter().sum()),
        }
    }
}

async fn claim_pending_transfers(
    our_pubkey: PublicKey,
    transfer_service: &Arc<TransferService>,
    tree_service: &Arc<dyn TreeService>,
    htlc_service: &Arc<HtlcService>,
    ssp_client: &Arc<ServiceProvider>,
    max_concurrent_claims: u32,
) -> Result<Vec<WalletTransfer>, SparkWalletError> {
    debug!("Claiming all pending transfers");
    let transfers = transfer_service
        .query_claimable_receiver_transfers(None)
        .await?;

    if transfers.is_empty() {
        debug!("No pending transfers found");
        return Ok(vec![]);
    }

    debug!(
        "Retrieved {} pending transfers, claiming with max concurrency {}",
        transfers.len(),
        max_concurrent_claims
    );

    // Skip recent counter-swap transfers — they are claimed synchronously
    // by swap_leaves(). Only claim them after a grace period as a fallback
    // for orphaned transfers from failed swaps.
    let now_secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    // Concurrent claiming with best-effort error handling
    let transfers_to_claim: Vec<_> = transfers
        .items
        .iter()
        .filter(|t| {
            if t.transfer_type == TransferType::CounterSwap
                || t.transfer_type == TransferType::CounterSwapV3
            {
                let age_secs = t.created_time.map_or(0, |ct| now_secs.saturating_sub(ct));
                return age_secs > COUNTER_SWAP_CLAIM_GRACE_PERIOD_SECS;
            }
            true
        })
        .cloned()
        .collect();

    let claims = stream::iter(transfers_to_claim.clone())
        .enumerate()
        .map(|(i, transfer)| {
            let transfer_service = Arc::clone(transfer_service);
            let tree_service = Arc::clone(tree_service);
            async move {
                debug!("Claiming transfer {}: {}", i.saturating_add(1), transfer.id);
                match claim_transfer(&transfer, &transfer_service, &tree_service).await {
                    Ok(_) => {
                        debug!("Successfully claimed transfer: {}", transfer.id);
                        Some(transfer.id)
                    }
                    Err(e) => {
                        warn!("Failed to claim transfer {}: {:?}", transfer.id, e);
                        None
                    }
                }
            }
        })
        .buffer_unordered(max_concurrent_claims as usize)
        .filter_map(future::ready)
        .collect();

    claimed_transfers(transfers_to_claim, claims, |transfers| {
        create_transfers(
            PagingResult::complete(transfers),
            ssp_client,
            htlc_service,
            our_pubkey,
            ssp_client.identity_public_key(),
        )
    })
    .await
}

/// Runs `claims` while `look_up` reads the details of `transfers`, and returns
/// the ones that were claimed. The claims always run to the end: a failed
/// lookup is reported only after them.
async fn claimed_transfers<L>(
    mut transfers: Vec<Transfer>,
    claims: impl Future<Output = HashSet<TransferId>>,
    look_up: impl Fn(Vec<Transfer>) -> L,
) -> Result<Vec<WalletTransfer>, SparkWalletError>
where
    L: Future<Output = Result<PagingResult<WalletTransfer>, SparkWalletError>>,
{
    let (claimed_ids, looked_up) = tokio::join!(claims, look_up(transfers.clone()));
    debug!("Claimed {} transfers", claimed_ids.len());

    let wallet_transfers = match looked_up {
        // One transfer can fail the lookup of all of them, so a transfer that
        // was not claimed must not hide the ones that were.
        Err(e) if claimed_ids.len() < transfers.len() => {
            warn!("Failed to look up transfers, retrying with the claimed ones: {e:?}");
            transfers.retain(|transfer| claimed_ids.contains(&transfer.id));
            look_up(transfers).await?
        }
        looked_up => looked_up?,
    };

    Ok(wallet_transfers
        .items
        .into_iter()
        .filter(|transfer| claimed_ids.contains(&transfer.id))
        .map(WalletTransfer::claimed)
        .collect())
}

/// Whether a listed preimage request is this wallet's own: it sent the HTLC, or
/// the request names it as the receiver. The operators list a quoted receive to
/// everyone it pays but name only the wallet that requested the quote, so for a
/// wallet that just earns a fee from it the request is someone else's.
fn is_own_preimage_request(request: &PreimageRequestWithTransfer, ours: &PublicKey) -> bool {
    request.receiver_identity_pubkey == *ours
        || request
            .transfer
            .as_ref()
            .is_some_and(|transfer| transfer.sender_identity_public_key == *ours)
}

async fn create_transfers(
    transfers: PagingResult<Transfer>,
    ssp_client: &Arc<ServiceProvider>,
    htlc_service: &Arc<HtlcService>,
    our_public_key: PublicKey,
    ssp_public_key: PublicKey,
) -> Result<PagingResult<WalletTransfer>, SparkWalletError> {
    let mut preimage_swap_transfer_ids = Vec::new();
    let mut transfer_ids = Vec::new();

    for transfer in &transfers.items {
        let transfer_id = transfer.id.to_string();
        if transfer.transfer_type == TransferType::PreimageSwap {
            preimage_swap_transfer_ids.push(transfer_id.clone());
        }
        transfer_ids.push(transfer_id);
    }

    let ssp_transfers = ssp_client.get_transfers(transfer_ids.clone()).await?;
    let ssp_transfers_map: HashMap<String, SspTransfer> = ssp_transfers
        .into_iter()
        .filter_map(|t| t.spark_id.clone().map(|spark_id| (spark_id, t.clone())))
        .collect();

    let htlc_requests = if preimage_swap_transfer_ids.is_empty() {
        Vec::new()
    } else {
        htlc_service
            .query_htlc(
                QueryHtlcFilter {
                    transfer_ids: preimage_swap_transfer_ids,
                    match_role: PreimageRequestRole::ReceiverAndSender,
                    identity_public_key: our_public_key,
                    status: None,
                    payment_hashes: Vec::new(),
                },
                None,
            )
            .await?
            .items
    };

    let htlc_requests_map: HashMap<String, PreimageRequestWithTransfer> = htlc_requests
        .into_iter()
        .filter(|request| is_own_preimage_request(request, &our_public_key))
        .filter_map(|t| {
            t.transfer
                .clone()
                .map(|transfer| (transfer.id.to_string(), t))
        })
        .collect();

    Ok(transfers.map(|t| {
        WalletTransfer::from_transfer(
            t.clone(),
            ssp_transfers_map.get(&t.id.to_string()).cloned(),
            htlc_requests_map
                .get(&t.id.to_string())
                .cloned()
                .map(Into::into),
            our_public_key,
            ssp_public_key,
        )
    }))
}

async fn create_transfer(
    transfer: Transfer,
    ssp_client: &Arc<ServiceProvider>,
    htlc_service: &Arc<HtlcService>,
    our_public_key: PublicKey,
    ssp_public_key: PublicKey,
) -> Result<WalletTransfer, SparkWalletError> {
    let ssp_transfer = ssp_client
        .get_transfers(vec![transfer.id.to_string()])
        .await?
        .into_iter()
        .next();

    let preimage_request = if transfer.transfer_type == TransferType::PreimageSwap {
        htlc_service
            .query_htlc(
                QueryHtlcFilter {
                    transfer_ids: vec![transfer.id.to_string()],
                    match_role: PreimageRequestRole::ReceiverAndSender,
                    identity_public_key: our_public_key,
                    status: None,
                    payment_hashes: Vec::new(),
                },
                None,
            )
            .await?
            .items
            .into_iter()
            .find(|request| is_own_preimage_request(request, &our_public_key))
    } else {
        None
    };

    Ok(WalletTransfer::from_transfer(
        transfer,
        ssp_transfer,
        preimage_request.map(Into::into),
        our_public_key,
        ssp_public_key,
    ))
}

async fn claim_transfer(
    transfer: &Transfer,
    transfer_service: &Arc<TransferService>,
    tree_service: &Arc<dyn TreeService>,
) -> Result<Vec<TreeNode>, SparkWalletError> {
    let claimed_nodes = transfer_service.claim_transfer(transfer, None).await?;
    let result_nodes = tree_service.insert_leaves(claimed_nodes).await?;
    Ok(result_nodes)
}

/// Event handler that bridges `AutoOptimizationEvent` to `WalletEvent`.
struct WalletAutoOptimizationEventHandler {
    event_manager: Arc<EventManager>,
}

impl AutoOptimizationEventHandler for WalletAutoOptimizationEventHandler {
    fn on_auto_optimization_event(&self, event: AutoOptimizationEvent) {
        self.event_manager
            .notify_listeners(WalletEvent::AutoOptimization(event));
    }
}

struct BackgroundProcessor {
    operator_pool: Arc<OperatorPool>,
    event_manager: Arc<EventManager>,
    identity_public_key: PublicKey,
    reconnect_interval: Duration,
    tree_service: Arc<dyn TreeService>,
    ssp_client: Arc<ServiceProvider>,
    transfer_service: Arc<TransferService>,
    htlc_service: Arc<HtlcService>,
    leaf_optimizer: Arc<LeafOptimizer>,
    auto_optimize_enabled: bool,
    exit_state_changed_rx: watch::Receiver<()>,
    token_service: Arc<TokenService>,
    token_outputs_optimization_options: TokenOutputsOptimizationOptions,
    max_concurrent_claims: u32,
}

impl BackgroundProcessor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        operator_pool: Arc<OperatorPool>,
        event_manager: Arc<EventManager>,
        identity_public_key: PublicKey,
        reconnect_interval: Duration,
        tree_service: Arc<dyn TreeService>,
        ssp_client: Arc<ServiceProvider>,
        transfer_service: Arc<TransferService>,
        htlc_service: Arc<HtlcService>,
        leaf_optimizer: Arc<LeafOptimizer>,
        auto_optimize_enabled: bool,
        exit_state_changed_rx: watch::Receiver<()>,
        token_service: Arc<TokenService>,
        token_outputs_optimization_options: TokenOutputsOptimizationOptions,
        max_concurrent_claims: u32,
    ) -> Self {
        Self {
            operator_pool,
            event_manager,
            identity_public_key,
            reconnect_interval,
            tree_service,
            ssp_client,
            transfer_service,
            htlc_service,
            leaf_optimizer,
            auto_optimize_enabled,
            exit_state_changed_rx,
            token_service,
            token_outputs_optimization_options,
            max_concurrent_claims,
        }
    }

    fn on_leaves_changed(&self) {
        if self.auto_optimize_enabled {
            self.leaf_optimizer.start();
        }
    }

    pub(crate) fn run_background_tasks(self: &Arc<Self>, cancellation_token: watch::Receiver<()>) {
        let cloned_self = Arc::clone(self);
        platform_utils::spawn(async move {
            cloned_self
                .run_background_tasks_inner(cancellation_token)
                .await;
        });
    }

    async fn run_background_tasks_inner(self: &Arc<Self>, cancellation_token: watch::Receiver<()>) {
        let (event_tx, event_stream) = broadcast::channel(100);
        let operator_pool = Arc::clone(&self.operator_pool);
        let reconnect_interval = self.reconnect_interval;
        let identity_public_key = self.identity_public_key;
        let mut cancellation_token_for_events = cancellation_token.clone();
        platform_utils::spawn(async move {
            subscribe_server_events(
                identity_public_key,
                operator_pool,
                &event_tx,
                reconnect_interval,
                &mut cancellation_token_for_events,
            )
            .await;
        });

        let exit_state_rx = self.exit_state_changed_rx.clone();
        let cloned_self = Arc::clone(self);
        let cancellation_token_for_exit_state = cancellation_token.clone();
        platform_utils::spawn(async move {
            cloned_self
                .forward_exit_state_changes(exit_state_rx, cancellation_token_for_exit_state)
                .await;
        });

        let resumed = self.tree_service.resume_swaps().await;
        if let Err(e) = self.tree_service.refresh_leaves().await {
            error!("Error refreshing leaves on startup: {:?}", e);
        }
        if resumed.output_stored {
            self.on_leaves_changed();
        }
        if resumed.unresolved {
            let cloned_self = Arc::clone(self);
            let cancellation_token_clone = cancellation_token.clone();
            platform_utils::spawn(async move {
                cloned_self
                    .keep_resuming_swaps(cancellation_token_clone)
                    .await;
            });
        }

        if let Err(e) = self.token_service.refresh_tokens_outputs().await {
            error!("Error refreshing token outputs on startup: {:?}", e);
        }

        // Start token output optimization background task if configured
        if let Some(interval) = self
            .token_outputs_optimization_options
            .auto_optimize_interval
        {
            let cloned_self = Arc::clone(self);
            let cancellation_token_clone = cancellation_token.clone();
            platform_utils::spawn(async move {
                cloned_self
                    .run_token_output_optimization(interval, cancellation_token_clone)
                    .await;
            });
        }

        self.process_events(event_stream).await;
    }

    /// Resumes the leftover swaps every few seconds until none is left. A swap
    /// interrupted by a quick restart completes seconds later, which only the next
    /// sync would notice. One that takes longer than these attempts is left to it.
    async fn keep_resuming_swaps(&self, mut cancellation_token: watch::Receiver<()>) {
        for _ in 0..RESUME_SWAPS_ATTEMPTS {
            tokio::select! {
                _ = cancellation_token.changed() => return,
                () = tokio::time::sleep(RESUME_SWAPS_INTERVAL) => {}
            }
            let resumed = self.tree_service.resume_swaps().await;
            if resumed.output_stored {
                self.on_leaves_changed();
            }
            if !resumed.unresolved {
                return;
            }
        }
    }

    async fn process_events(&self, mut event_stream: broadcast::Receiver<SparkEvent>) {
        use broadcast::error::RecvError;

        // Multiplexed onto this loop rather than given a task of its own: both
        // are notifications this processor turns into wallet events, and this
        // loop already outlives the reconnects the server stream goes through.
        let mut leaves_added = self.tree_service.subscribe_leaves_added();

        loop {
            tokio::select! {
                received = leaves_added.recv() => match received {
                    // Lagging means notifications were missed, and one raised
                    // now covers them: each says only that the pool grew.
                    Ok(()) | Err(RecvError::Lagged(_)) => {
                        self.event_manager
                            .notify_listeners(WalletEvent::LeavesAdded);
                    }
                    Err(RecvError::Closed) => {
                        info!("Leaves-added stream closed, stopping event processing");
                        break;
                    }
                },
                received = event_stream.recv() => match received {
                Ok(event) => {
                    debug!("Received event: {event}");
                    trace!("Received event: {event:?}");
                    let result = match event.clone() {
                        SparkEvent::ReceiverTransfer(transfer) => {
                            self.process_transfer_event(*transfer).await
                        }
                        SparkEvent::SenderTransfer(_) => Ok(()),
                        SparkEvent::Deposit(deposit) => self.process_deposit_event(*deposit).await,
                        SparkEvent::Connected => self.process_connected_event().await,
                        SparkEvent::Disconnected => {
                            self.process_disconnected_event();
                            Ok(())
                        }
                        SparkEvent::TokenTransaction { hash } => {
                            self.process_token_transaction_event(hash).await
                        }
                    };
                    debug!("Processed event: {event}");

                    if let Err(e) = result {
                        error!("Error processing event: {e:?}");
                    }
                }

                Err(RecvError::Lagged(skipped)) => {
                    error!("Event stream lagged, skipped {} messages", skipped);
                }
                Err(RecvError::Closed) => {
                    info!("Event stream closed, stopping event processing");
                    break;
                }
                },
            }
        }
    }

    async fn process_deposit_event(&self, deposit: TreeNode) -> Result<(), SparkWalletError> {
        let id = deposit.id.clone();
        info!("Inserting deposit leaf: {:?}", deposit);
        self.tree_service.insert_leaves(vec![deposit]).await?;
        self.event_manager
            .notify_listeners(WalletEvent::DepositConfirmed(id));
        self.on_leaves_changed();
        Ok(())
    }

    async fn process_token_transaction_event(&self, hash: String) -> Result<(), SparkWalletError> {
        let transaction = self
            .token_service
            .query_token_transactions_by_hashes(vec![hash.clone()])
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| {
                SparkWalletError::Generic(format!("Token transaction {hash} not found"))
            })?;

        self.token_service
            .update_token_outputs_for_transaction(&transaction, &self.identity_public_key)
            .await?;

        self.event_manager
            .notify_listeners(WalletEvent::TokenTransaction(transaction));
        Ok(())
    }

    async fn process_transfer_event(&self, transfer: Transfer) -> Result<(), SparkWalletError> {
        info!("Processing transfer event: {:?}", transfer.transfer_type);
        // Skip claiming counter swap transfer as these are claimed synchronously by the Swap::swap_leaves() method.
        if transfer.transfer_type == spark::services::TransferType::CounterSwap
            || transfer.transfer_type == spark::services::TransferType::CounterSwapV3
        {
            debug!(
                "Received counter swap transfer, not claiming: {:?}",
                transfer
            );
            return Ok(());
        }

        // Internal transfers have no SSP entry. A failed lookup is not fatal: the
        // claim goes ahead, and the transfer is marked so its payment is not
        // read as having no SSP request.
        let (ssp_transfer, user_request_unknown) =
            if transfer.transfer_type == spark::services::TransferType::Transfer {
                (None, false)
            } else {
                match self
                    .ssp_client
                    .get_transfers(vec![transfer.id.to_string()])
                    .await
                {
                    Ok(transfers) => (transfers.into_iter().next(), false),
                    Err(e) => {
                        warn!(
                            "Failed to fetch the SSP transfer for {}: {e:?}",
                            transfer.id
                        );
                        (None, true)
                    }
                }
            };

        let htlc = if transfer.transfer_type == spark::services::TransferType::PreimageSwap {
            self.htlc_service
                .query_htlc(
                    QueryHtlcFilter {
                        transfer_ids: vec![transfer.id.to_string()],
                        match_role: PreimageRequestRole::Receiver,
                        identity_public_key: self.identity_public_key,
                        payment_hashes: vec![],
                        status: None,
                    },
                    None,
                )
                .await?
                .items
                .into_iter()
                .find(|request| is_own_preimage_request(request, &self.identity_public_key))
                .map(Into::into)
        } else {
            None
        };

        let wallet_transfer = |transfer| {
            let mut wallet_transfer = WalletTransfer::from_transfer(
                transfer,
                ssp_transfer.clone(),
                htlc.clone(),
                self.identity_public_key,
                self.ssp_client.identity_public_key(),
            );
            wallet_transfer.user_request_unknown = user_request_unknown;
            wallet_transfer
        };
        self.event_manager
            .notify_listeners(WalletEvent::TransferClaimStarting(wallet_transfer(
                transfer.clone(),
            )));

        trace!("Claiming transfer from event");
        claim_transfer(&transfer, &self.transfer_service, &self.tree_service).await?;
        trace!("Claimed transfer from event");

        self.event_manager
            .notify_listeners(WalletEvent::TransferClaimed(
                wallet_transfer(transfer).claimed(),
            ));
        self.on_leaves_changed();

        Ok(())
    }

    async fn process_connected_event(&self) -> Result<(), SparkWalletError> {
        self.event_manager
            .notify_listeners(WalletEvent::StreamConnected);

        match claim_pending_transfers(
            self.identity_public_key,
            &self.transfer_service,
            &self.tree_service,
            &self.htlc_service,
            &self.ssp_client,
            self.max_concurrent_claims,
        )
        .await
        {
            Ok(transfers) => {
                debug!(
                    "Claimed {} pending transfers on stream reconnection",
                    transfers.len()
                );
                if !transfers.is_empty() {
                    self.on_leaves_changed();
                }
                for transfer in &transfers {
                    self.event_manager
                        .notify_listeners(WalletEvent::TransferClaimed(transfer.clone()));
                }
            }
            Err(e) => {
                debug!(
                    "Error claiming pending transfers on stream reconnection: {:?}",
                    e
                );
            }
        }
        self.event_manager.notify_listeners(WalletEvent::Synced);

        Ok(())
    }

    fn process_disconnected_event(&self) {
        self.event_manager
            .notify_listeners(WalletEvent::StreamDisconnected);
    }

    async fn forward_exit_state_changes(
        &self,
        mut exit_state_rx: watch::Receiver<()>,
        mut cancellation_token: watch::Receiver<()>,
    ) {
        loop {
            tokio::select! {
                changed = exit_state_rx.changed() => {
                    if changed.is_err() {
                        info!("Exit state channel closed, stopping exit state forwarding");
                        break;
                    }
                    self.event_manager
                        .notify_listeners(WalletEvent::ExitStateChanged);
                }
                _ = cancellation_token.changed() => {
                    info!("Stopping exit state forwarding");
                    break;
                }
            }
        }
    }
}

fn parse_refund_address(
    refund_address: &str,
    network: spark::Network,
) -> Result<Address, SparkWalletError> {
    refund_address
        .parse::<Address<NetworkUnchecked>>()
        .map_err(|_| {
            if refund_address.parse::<SilentPaymentAddress>().is_ok() {
                SparkWalletError::SilentPaymentAddressNotSupported("deposit refunds")
            } else {
                SparkWalletError::InvalidAddress(format!(
                    "Invalid refund address: {refund_address}"
                ))
            }
        })?
        .require_network(network.into())
        .map_err(|_| SparkWalletError::InvalidNetwork)
}

#[cfg(test)]
mod tests;
