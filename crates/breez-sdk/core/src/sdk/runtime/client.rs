use std::sync::Arc;

use platform_utils::time::{Duration, SystemTime};
use platform_utils::tokio;
use spark_wallet::{SparkWallet, WalletEvent, WalletTransfer};
use tokio::{
    select,
    sync::{broadcast, watch},
};
use tracing::{debug, error, info, trace, warn};

use crate::utils::token::{token_transaction_to_payments, token_tx_inputs_are_ours};
use crate::{
    EventEmitter, GetInfoRequest, GetInfoResponse, InstantClaimStatus, Payment,
    error::SdkError,
    events::{EventListener, SdkEvent},
    persist::{ObjectCacheRepository, UpdateDepositPayload},
    token_conversion::{RefundRequest, STRANDED_INPUT_SETTLE_SECS, TokenConverter},
    utils::{
        payments::{get_payment_and_emit_event, update_balances},
        run_with_shutdown,
    },
};
use crate::{PaymentType, StorageListPaymentsRequest, StoragePaymentDetailsFilter};

use super::{RuntimeEvent, RuntimeProfile};
use crate::sdk::exit_chain_downloader::{ExitChainSource, run_downloader};
use crate::sdk::{BreezSdk, SyncCoordinator, SyncRequest, SyncType, helpers::BalanceWatcher};

pub(super) struct ClientRuntime;

/// Collects the data a unilateral exit needs, whenever an operation has changed
/// the leaf set or a caller asks. Started by the client runtime only: server mode
/// runs no background work, and there the collection happens on the calling task.
///
/// Started whatever the config says, so that an explicit `sync_wallet` is served
/// the same way however collection is configured. What the config decides is what
/// wakes it: with automatic collection off, only a sync does, and it does not
/// sweep at startup.
fn spawn_exit_chain_downloader(sdk: &BreezSdk) {
    platform_utils::spawn(run_downloader(
        sdk.exit_chain_trigger.clone(),
        Arc::clone(&sdk.spark_wallet) as Arc<dyn ExitChainSource>,
        sdk.shutdown_sender.subscribe(),
        sdk.config.exit_chain_auto_fetch_enabled,
    ));
}

#[macros::async_trait]
impl RuntimeProfile for ClientRuntime {
    fn starts_background_services(&self) -> bool {
        true
    }

    async fn start_sdk_services(&self, sdk: &BreezSdk, initial_synced_sender: watch::Sender<bool>) {
        register_client_sync_listener(sdk).await;
        register_client_runtime_event_handler(sdk).await;
        sdk.spawn_spark_private_mode_initialization();
        spawn_client_runtime_loop(sdk, initial_synced_sender);

        // Subscribers are now attached: start the wallet's BackgroundProcessor so
        // its first `WalletEvent::Synced` (emitted after the operator stream
        // connects) lands in the runtime loop and drives the initial Full sync.
        sdk.spark_wallet.start_background_processing().await;

        sdk.try_recover_lightning_address();
        spawn_conversion_refunder(
            Arc::clone(&sdk.token_converter),
            Arc::clone(&sdk.event_emitter),
            sdk.shutdown_sender.subscribe(),
        );
        if let Some(stable_balance) = &sdk.stable_balance {
            stable_balance.spawn_conversion_worker(sdk.shutdown_sender.subscribe());
        }
        spawn_exit_chain_downloader(sdk);
    }

    async fn run_user_sync(
        &self,
        sdk: &BreezSdk,
        sync_type: SyncType,
        force: bool,
    ) -> Result<(), SdkError> {
        sdk.sync_coordinator
            .trigger_sync_and_wait(sync_type, force)
            .await
    }

    async fn collect_exit_chains(&self, sdk: &BreezSdk) -> Result<(), SdkError> {
        // Waits on the downloader rather than collecting here, so a sync that
        // lands while it is already working joins that work instead of racing it.
        sdk.exit_chain_trigger.collect().await
    }

    async fn get_info(
        &self,
        sdk: &BreezSdk,
        request: GetInfoRequest,
    ) -> Result<GetInfoResponse, SdkError> {
        if request.ensure_synced.unwrap_or_default() {
            sdk.initial_synced_watcher
                .clone()
                .changed()
                .await
                .map_err(|_| {
                    SdkError::Generic("Failed to receive initial synced signal".to_string())
                })?;
        }

        let cache = ObjectCacheRepository::new(sdk.storage.clone());
        let account_info = cache.fetch_account_info().await?.unwrap_or_default();

        Ok(GetInfoResponse {
            identity_pubkey: sdk.spark_wallet.get_identity_public_key().to_string(),
            balance_sats: account_info.balance_sats,
            token_balances: account_info.token_balances,
            recoverable_funds_sats: sdk.recoverable_funds_sats().await?,
            last_sync_error: sdk.last_sync_error.lock().await.clone(),
            last_synced_at: cache.get_last_synced_at().await?,
        })
    }

    async fn maybe_ensure_spark_private_mode_initialized(
        &self,
        sdk: &BreezSdk,
    ) -> Result<(), SdkError> {
        sdk.ensure_spark_private_mode_initialized_inner().await
    }
}

fn spawn_client_runtime_loop(sdk: &BreezSdk, initial_synced_sender: watch::Sender<bool>) {
    let sdk = sdk.background_clone();
    let mut shutdown_receiver = sdk.shutdown_sender.subscribe();
    let mut wallet_events = sdk.spark_wallet.subscribe_events();
    let mut sync_requests = sdk.sync_coordinator.subscribe();
    let mut last_sync_time = SystemTime::now();
    // At least a second, so a zero interval cannot spin the loop.
    let sync_interval = Duration::from_secs(u64::from(sdk.config.sync_interval_secs).max(1));

    platform_utils::spawn(async move {
        let balance_watcher = BalanceWatcher::new(sdk.spark_wallet.clone(), sdk.storage.clone());
        let balance_watcher_id = sdk.add_event_listener(Box::new(balance_watcher)).await;

        loop {
            select! {
                _ = shutdown_receiver.changed() => {
                    if !sdk.remove_event_listener(&balance_watcher_id).await {
                        error!("Failed to remove balance watcher listener");
                    }
                    info!("Client runtime loop shutdown signal received");
                    return;
                }

                event = wallet_events.recv() => {
                    Box::pin(on_wallet_event(&sdk, event)).await;
                }

                sync_request = sync_requests.recv() => {
                    if on_sync_request(
                        &sdk,
                        sync_request,
                        &shutdown_receiver,
                        &initial_synced_sender,
                    )
                    .await
                    {
                        last_sync_time = SystemTime::now();
                    }
                }

                () = tokio::time::sleep(
                    last_sync_time
                        .checked_add(sync_interval)
                        .and_then(|next| next.duration_since(SystemTime::now()).ok())
                        .unwrap_or_default(),
                ) => {
                    last_sync_time = SystemTime::now();
                    sdk.sync_coordinator.trigger_sync_no_wait(SyncType::Full, false).await;
                }
            }
        }
    });
}

async fn on_wallet_event(sdk: &BreezSdk, event: Result<WalletEvent, broadcast::error::RecvError>) {
    match event {
        Ok(event) => {
            info!("Received event: {event}");
            trace!("Received event: {:?}", event);
            let wallet_synced = matches!(&event, WalletEvent::Synced);
            let transfer_claim_event = matches!(
                &event,
                WalletEvent::TransferClaimed(_) | WalletEvent::TransferClaimStarting(_)
            );
            let payment_event_emitted = Box::pin(handle_wallet_event(sdk, event)).await;

            if wallet_synced {
                sdk.sync_coordinator
                    .trigger_sync_no_wait(SyncType::Full, true)
                    .await;
            } else if transfer_claim_event && !payment_event_emitted {
                sdk.sync_coordinator
                    .trigger_sync_no_wait(SyncType::WalletState, true)
                    .await;
            }
        }
        Err(e) => {
            error!("Failed to receive event: {e:?}");
        }
    }
}

async fn register_client_runtime_event_handler(sdk: &BreezSdk) {
    sdk.event_emitter
        .add_runtime_event_handler(Box::new(ClientRuntimeEventHandler {
            sync_coordinator: sdk.sync_coordinator.clone(),
            spark_wallet: sdk.spark_wallet.clone(),
            storage: sdk.storage.clone(),
        }))
        .await;
}

struct ClientRuntimeEventHandler {
    sync_coordinator: SyncCoordinator,
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn crate::Storage>,
}

#[macros::async_trait]
impl crate::events::RuntimeEventHandler for ClientRuntimeEventHandler {
    async fn handle(&self, _emitter: &crate::EventEmitter, event: RuntimeEvent) {
        match event {
            RuntimeEvent::StableBalanceConversionCompleted => {
                self.sync_coordinator
                    .trigger_sync_no_wait(SyncType::Full, true)
                    .await;
            }
            RuntimeEvent::DepositClaimed { .. } => {
                if let Err(e) =
                    update_balances(self.spark_wallet.clone(), self.storage.clone()).await
                {
                    error!("Failed to refresh balances after claim_deposit: {e:?}");
                }
            }
        }
    }
}

async fn on_sync_request(
    sdk: &BreezSdk,
    sync_request: Result<SyncRequest, broadcast::error::RecvError>,
    shutdown_receiver: &watch::Receiver<()>,
    initial_synced_sender: &watch::Sender<bool>,
) -> bool {
    let Ok(sync_request) = sync_request else {
        return false;
    };
    info!("Sync trigger changed: {:?}", &sync_request);
    let cloned_sdk = sdk.background_clone();
    let initial_synced_sender = initial_synced_sender.clone();
    let delegation_shutdown = shutdown_receiver.clone();
    matches!(
        Box::pin(run_with_shutdown(
            shutdown_receiver.clone(),
            "Sync trigger changed",
            async move {
                if let Err(e) = cloned_sdk
                    .sync_wallet_internal(sync_request.sync_type.clone(), sync_request.force)
                    .await
                {
                    error!("Failed to sync wallet: {e:?}");
                    let () = sync_request.reply(Some(e)).await;
                    return false;
                }
                let () = sync_request.reply(None).await;
                if sync_request.sync_type.contains(SyncType::Full) {
                    if let Err(e) = initial_synced_sender.send(true) {
                        error!("Failed to send initial synced signal: {e:?}");
                    }
                    if let Some(rewards_delegator) = cloned_sdk.rewards_delegator.clone()
                        && rewards_delegator.should_delegate()
                    {
                        platform_utils::spawn(run_with_shutdown(
                            delegation_shutdown,
                            "Rewards delegation",
                            async move { rewards_delegator.delegate().await },
                        ));
                    }
                    return true;
                }
                false
            }
        ))
        .await,
        Some(true)
    )
}

async fn handle_wallet_event(sdk: &BreezSdk, event: WalletEvent) -> bool {
    match event {
        WalletEvent::LeavesAdded => {
            // The single automatic wake-up for exit chain collection: the wallet
            // raises this wherever leaves enter the pool, so no operation here
            // has to remember to. Turning automatic collection off leaves the
            // downloader to an explicit `sync_wallet` alone.
            if sdk.config.exit_chain_auto_fetch_enabled {
                sdk.exit_chain_trigger.trigger();
            }
            false
        }
        WalletEvent::DepositConfirmed(_) => {
            info!("Deposit confirmed");
            false
        }
        WalletEvent::StreamConnected => {
            info!("Stream connected");
            false
        }
        WalletEvent::StreamDisconnected => {
            info!("Stream disconnected");
            false
        }
        WalletEvent::Synced => {
            info!("Synced");
            false
        }
        WalletEvent::TransferClaimed(transfer) => {
            info!("Transfer claimed");
            // Mark rather than delete: the chain and the operators go on
            // reporting the UTXO until the provider spends it, so a deleted
            // record is re-announced and claimed again on the next sync.
            if let Some((tx_id, vout)) = claim_static_deposit_outpoint(&transfer) {
                mark_deposit_claimed(sdk, &tx_id, vout).await;
            }
            if let Ok(payment) = Payment::try_from(transfer) {
                sdk.finalize_payment(payment).await
            } else {
                false
            }
        }
        WalletEvent::TransferClaimStarting(transfer) => {
            info!("Transfer claim starting");
            let mut payment_emitted = false;
            if let Ok(mut payment) = Payment::try_from(transfer) {
                // Persist before syncing metadata so the Pending payment is not
                // delayed by the metadata fetch.
                let should_emit = match sdk.storage.apply_payment_update(payment.clone()).await {
                    Ok(should_emit) => should_emit,
                    Err(e) => {
                        error!("Failed to apply pending payment update: {e:?}");
                        return false;
                    }
                };

                sdk.sync_single_lnurl_metadata(&mut payment).await;
                attach_cross_chain_receive_metadata(sdk, &payment).await;

                // Drop this Pending event if sync already saw the transfer Completed.
                if should_emit {
                    get_payment_and_emit_event(&sdk.storage, &sdk.event_emitter, payment).await;
                    payment_emitted = true;
                }
            }
            payment_emitted
        }
        WalletEvent::TokenTransaction(transaction) => {
            info!("Token transaction event: {}", transaction.hash);
            process_token_transaction_event(sdk, transaction)
                .await
                .unwrap_or_else(|e| {
                    error!("Failed to process token transaction event: {e:?}");
                    false
                })
        }
        WalletEvent::AutoOptimization(event) => {
            info!("AutoOptimization event: {:?}", event);
            sdk.event_emitter
                .emit(&SdkEvent::AutoOptimization {
                    optimization_event: event.into(),
                })
                .await;
            false
        }
        WalletEvent::ExitStateChanged => {
            info!("Exit state changed");
            sdk.event_emitter
                .emit(&SdkEvent::UnilateralExitStateChanged)
                .await;
            false
        }
    }
}

/// Links a Pending inbound transfer to the cross-chain receive it fulfils, so
/// the Pending event already carries the conversion. The sync path does the
/// same for the Completed one.
async fn attach_cross_chain_receive_metadata(sdk: &BreezSdk, payment: &Payment) {
    if let Err(e) =
        crate::cross_chain::attach_receive_metadata_for_payment(&sdk.storage, payment).await
    {
        warn!(
            "Failed to attach cross-chain receive metadata to {}: {e:?}",
            payment.id
        );
    }
}

async fn process_token_transaction_event(
    sdk: &BreezSdk,
    transaction: spark_wallet::TokenTransaction,
) -> Result<bool, SdkError> {
    let tx_inputs_are_ours = token_tx_inputs_are_ours_cached_or_query(sdk, &transaction).await?;
    let object_repository = ObjectCacheRepository::new(sdk.storage.clone());
    let payments = token_transaction_to_payments(
        &sdk.spark_wallet,
        &object_repository,
        &transaction,
        tx_inputs_are_ours,
    )
    .await?;

    if payments.is_empty() {
        return Ok(false);
    }

    let mut payment_emitted = false;
    for payment in payments {
        if sdk.finalize_payment(payment).await {
            payment_emitted = true;
        }
    }

    Ok(payment_emitted)
}

/// Wraps `token_tx_inputs_are_ours` with a local-cache fast path: if any
/// payment for this tx hash already exists in storage, its `payment_type`
/// answers the question and we skip the parent-tx fetch.
async fn token_tx_inputs_are_ours_cached_or_query(
    sdk: &BreezSdk,
    transaction: &spark_wallet::TokenTransaction,
) -> Result<bool, SdkError> {
    let existing = sdk
        .storage
        .list_payments(StorageListPaymentsRequest {
            payment_details_filter: Some(vec![StoragePaymentDetailsFilter::Token {
                tx_hash: Some(transaction.hash.clone()),
                conversion_filter: None,
                tx_type: None,
            }]),
            limit: Some(1),
            ..Default::default()
        })
        .await?;
    if let Some(payment) = existing.first() {
        return Ok(payment.payment_type == PaymentType::Send);
    }

    let parent_transaction = match &transaction.inputs {
        spark_wallet::TokenInputs::Transfer(token_transfer_input) => {
            let first_input = token_transfer_input
                .outputs_to_spend
                .first()
                .ok_or_else(|| SdkError::Generic("No input in token transfer input".to_string()))?;
            sdk.spark_wallet
                .get_token_transactions_by_hashes(vec![first_input.prev_token_tx_hash.clone()])
                .await?
                .into_iter()
                .next()
        }
        spark_wallet::TokenInputs::Mint(_) | spark_wallet::TokenInputs::Create(_) => None,
    };

    token_tx_inputs_are_ours(
        transaction,
        parent_transaction.as_ref(),
        sdk.spark_wallet.get_identity_public_key(),
    )
}

async fn mark_deposit_claimed(sdk: &BreezSdk, tx_id: &str, vout: u32) {
    if let Err(e) = sdk
        .storage
        .update_deposit(
            tx_id.to_string(),
            vout,
            UpdateDepositPayload::InstantClaim {
                status: InstantClaimStatus::Claimed,
            },
        )
        .await
    {
        error!("Failed to mark deposit {tx_id}:{vout} claimed: {e:?}");
    }
}

fn claim_static_deposit_outpoint(transfer: &WalletTransfer) -> Option<(String, u32)> {
    match transfer.user_request.as_ref()? {
        spark_wallet::SspUserRequest::ClaimStaticDeposit(info) => {
            let vout = u32::try_from(info.output_index).ok()?;
            Some((info.transaction_id.clone(), vout))
        }
        _ => None,
    }
}

async fn register_client_sync_listener(sdk: &BreezSdk) {
    let listener = ClientSyncListener {
        sync_coordinator: sdk.sync_coordinator.clone(),
    };
    sdk.event_emitter
        .add_internal_listener(Box::new(listener))
        .await;
}

struct ClientSyncListener {
    sync_coordinator: SyncCoordinator,
}

#[macros::async_trait]
impl EventListener for ClientSyncListener {
    async fn on_event(&self, event: SdkEvent) {
        match event {
            SdkEvent::PaymentSucceeded { .. }
            | SdkEvent::PaymentPending { .. }
            | SdkEvent::PaymentFailed { .. }
            | SdkEvent::ClaimedDeposits { .. } => {
                self.sync_coordinator
                    .trigger_sync_no_wait(SyncType::WalletState, true)
                    .await;
            }
            _ => {}
        }
    }
}

fn spawn_conversion_refunder(
    token_converter: Arc<dyn TokenConverter>,
    event_emitter: Arc<EventEmitter>,
    shutdown_receiver: watch::Receiver<()>,
) {
    let refund_requests = token_converter.subscribe_refund_requests();

    platform_utils::spawn(run_conversion_refunder(
        token_converter,
        event_emitter,
        refund_requests,
        shutdown_receiver,
        Duration::from_secs(STRANDED_INPUT_SETTLE_SECS),
    ));
}

/// Runs refund passes on a timer and on request, and settles the stranded
/// inputs conversions hand it. Shutdown stops it between steps, but a settle
/// already under way completes first, so `disconnect` waits for its clawback.
async fn run_conversion_refunder(
    token_converter: Arc<dyn TokenConverter>,
    event_emitter: Arc<EventEmitter>,
    mut refund_requests: Option<broadcast::Receiver<RefundRequest>>,
    mut shutdown_receiver: watch::Receiver<()>,
    settle_wait: Duration,
) {
    // Init pass includes the Flashnet listing reconcile; periodic ticks below
    // are local-only.
    select! {
        biased;
        _ = shutdown_receiver.changed() => {
            info!("Conversion refunder shutdown before init pass completed");
            return;
        }
        result = token_converter.refund_pending(&event_emitter) => {
            if let Err(e) = result {
                error!("Init conversion-refund pass failed: {e:?}");
            }
        }
    }

    loop {
        let request = match refund_requests.as_mut() {
            Some(requests) => {
                select! {
                    biased;
                    _ = shutdown_receiver.changed() => {
                        info!("Conversion refunder shutdown signal received");
                        return;
                    }
                    request = requests.recv() => {
                        debug!("Conversion refunder triggered");
                        // A lagged channel dropped requests, so a pass picks up
                        // whatever they named.
                        request.unwrap_or(RefundRequest::Pass)
                    }
                    () = tokio::time::sleep(Duration::from_secs(150)) => RefundRequest::Pass,
                }
            }
            None => {
                select! {
                    biased;
                    _ = shutdown_receiver.changed() => {
                        info!("Conversion refunder shutdown signal received");
                        return;
                    }
                    () = tokio::time::sleep(Duration::from_secs(150)) => RefundRequest::Pass,
                }
            }
        };

        match request {
            RefundRequest::Settle(input) => {
                // Shutdown here leaves the input marked `RefundNeeded`, for the
                // init pass on the next start.
                select! {
                    biased;
                    _ = shutdown_receiver.changed() => {
                        info!("Conversion refunder shutdown before settling {}", input.clawback_id);
                        return;
                    }
                    () = tokio::time::sleep(settle_wait) => {}
                }
                // Not raced against shutdown: a clawback that has started is
                // seen through, so it is never left half-recorded.
                token_converter
                    .settle_stranded_input(*input, &event_emitter)
                    .await;
            }
            RefundRequest::Pass => {
                select! {
                    biased;
                    _ = shutdown_receiver.changed() => {
                        info!("Conversion refunder shutdown during local pass");
                        return;
                    }
                    result = token_converter.refund_local_pending(&event_emitter) => {
                        if let Err(e) = result {
                            error!("Periodic local refund pass failed: {e:?}");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod tests {
    use std::str::FromStr;
    use std::sync::Mutex;

    use spark_wallet::{PublicKey, TransferId};
    use tokio::sync::Notify;

    use super::*;
    use crate::token_conversion::{
        ConversionAmount, ConversionError, ConversionEstimate, ConversionOptions,
        ConversionPurpose, FetchConversionLimitsRequest, FetchConversionLimitsResponse,
        StrandedInput, TokenConversionResponse,
    };
    use crate::{EventEmitter, RefundPendingConversionsResponse};

    /// Records the stranded inputs the refunder settles. With `hold_settle`, a
    /// settle waits for the test to release it.
    struct RecordingConverter {
        requests: broadcast::Sender<RefundRequest>,
        settled: Mutex<Vec<String>>,
        settle_started: Notify,
        settle_release: Notify,
        hold_settle: bool,
    }

    #[macros::async_trait]
    impl TokenConverter for RecordingConverter {
        async fn convert(
            &self,
            _: Arc<EventEmitter>,
            _: &ConversionOptions,
            _: &ConversionPurpose,
            _: Option<&String>,
            _: ConversionAmount,
            _: Option<TransferId>,
        ) -> Result<TokenConversionResponse, ConversionError> {
            unreachable!("the refunder does not convert")
        }

        async fn find_completed_conversion(
            &self,
            _: &TransferId,
            _: &ConversionPurpose,
        ) -> Result<Option<TokenConversionResponse>, ConversionError> {
            unreachable!("the refunder does not look up conversions")
        }

        async fn validate(
            &self,
            _: Option<&ConversionOptions>,
            _: Option<&String>,
            _: ConversionAmount,
        ) -> Result<Option<ConversionEstimate>, ConversionError> {
            Ok(None)
        }

        async fn fetch_limits(
            &self,
            _: &FetchConversionLimitsRequest,
        ) -> Result<FetchConversionLimitsResponse, ConversionError> {
            Ok(FetchConversionLimitsResponse {
                min_from_amount: None,
                min_to_amount: None,
            })
        }

        async fn refund_pending(
            &self,
            _: &EventEmitter,
        ) -> Result<RefundPendingConversionsResponse, ConversionError> {
            Ok(RefundPendingConversionsResponse::default())
        }

        async fn refund_local_pending(
            &self,
            _: &EventEmitter,
        ) -> Result<RefundPendingConversionsResponse, ConversionError> {
            Ok(RefundPendingConversionsResponse::default())
        }

        async fn settle_stranded_input(&self, input: StrandedInput, _: &EventEmitter) {
            self.settle_started.notify_one();
            if self.hold_settle {
                self.settle_release.notified().await;
            }
            self.settled.lock().unwrap().push(input.clawback_id);
        }

        fn subscribe_refund_requests(&self) -> Option<broadcast::Receiver<RefundRequest>> {
            Some(self.requests.subscribe())
        }
    }

    fn stranded(clawback_id: &str) -> RefundRequest {
        RefundRequest::Settle(Box::new(StrandedInput {
            clawback_id: clawback_id.to_string(),
            pool_id: PublicKey::from_str(
                "02894808873b896e21d29856a6d7bb346fb13c019739adb9bf0b6a8b7e28da53da",
            )
            .unwrap(),
            payment_id: None,
            prior_info: None,
        }))
    }

    /// Starts the refunder over a recording converter. Subscribes before
    /// spawning, as production does, so no request sent after this is lost.
    fn start(
        hold_settle: bool,
        settle_wait: Duration,
    ) -> (Arc<RecordingConverter>, watch::Sender<()>) {
        let converter = Arc::new(RecordingConverter {
            requests: broadcast::channel(10).0,
            settled: Mutex::new(Vec::new()),
            settle_started: Notify::new(),
            settle_release: Notify::new(),
            hold_settle,
        });
        let requests = converter.subscribe_refund_requests();
        let (shutdown, receiver) = watch::channel(());
        tokio::spawn(run_conversion_refunder(
            converter.clone(),
            Arc::new(EventEmitter::new(false)),
            requests,
            receiver,
            settle_wait,
        ));
        (converter, shutdown)
    }

    #[tokio::test]
    async fn a_stranded_input_is_settled_after_the_wait() {
        let (converter, _shutdown) = start(false, Duration::from_millis(10));
        converter.requests.send(stranded("input")).unwrap();

        tokio::time::timeout(Duration::from_secs(2), converter.settle_started.notified())
            .await
            .expect("the refunder settles the input");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            *converter.settled.lock().unwrap(),
            vec!["input".to_string()]
        );
    }

    /// Shutdown during the wait stops the refunder at once and leaves the input
    /// for the next start.
    #[tokio::test]
    async fn shutdown_during_the_wait_leaves_the_input_unsettled() {
        let (converter, shutdown) = start(false, Duration::from_secs(60));
        converter.requests.send(stranded("input")).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        shutdown.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), shutdown.closed())
            .await
            .expect("the refunder stops without waiting out the settle wait");
        assert!(converter.settled.lock().unwrap().is_empty());
    }

    /// Shutdown during a settle waits for it: `disconnect` returns only once
    /// the clawback it started has completed.
    #[tokio::test]
    async fn shutdown_waits_for_a_settle_under_way() {
        let (converter, shutdown) = start(true, Duration::from_millis(10));
        converter.requests.send(stranded("input")).unwrap();
        tokio::time::timeout(Duration::from_secs(2), converter.settle_started.notified())
            .await
            .expect("the settle starts");

        shutdown.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(200), shutdown.closed())
                .await
                .is_err(),
            "the refunder must not stop mid-settle"
        );

        converter.settle_release.notify_one();
        tokio::time::timeout(Duration::from_secs(1), shutdown.closed())
            .await
            .expect("the refunder stops once the settle completes");
        assert_eq!(
            *converter.settled.lock().unwrap(),
            vec!["input".to_string()]
        );
    }
}
