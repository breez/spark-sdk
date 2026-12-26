use std::{collections::HashSet, str::FromStr, sync::Arc};

use platform_utils::{
    time::{Duration, Instant},
    tokio::sync::Mutex,
};
use spark_wallet::{
    ListTokenTransactionsRequest, ListTransfersRequest, Order, PagingFilter, PublicKey,
    SparkWallet, TokenInputs, TokenTransaction, TransferId, WalletTransfer,
};
use tracing::{debug, error, info, warn};

use crate::{
    EventEmitter, Payment, PaymentDetails, PaymentStatus, SdkError, Storage,
    persist::{CachedSyncInfo, ObjectCacheRepository, StorageListPaymentsRequest},
    utils::{
        payments::record_payment_update,
        token::{
            TokenPaymentsError, get_token_transaction_metadata, payments_from_token_transaction,
            token_tx_inputs_are_ours,
        },
    },
};

const PAYMENT_SYNC_BATCH_SIZE: u64 = 50;

/// How many payments one reconcile request names. The operators get the whole
/// list of ids again with each page of the answer.
const RECONCILE_BATCH_SIZE: usize = 100;

/// How often the transfers are read while many of them are left to claim.
const BACKLOG_READ_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The longest the SDK leaves a pending payment to the offset-based sync before
/// it re-fetches the payment, unless that sync just read it.
const MAX_RECONCILE_AGE_SECS: u64 = 60;

/// Whether a sync reads the transfers, given how many are left to claim and the
/// time since the last read, unset if there was none. A read goes over every
/// unclaimed transfer again, so with more than a page of them left it is too
/// slow to repeat in every sync.
fn should_read_transfers(left_to_claim: u32, since_last_read: Option<Duration>) -> bool {
    u64::from(left_to_claim) <= PAYMENT_SYNC_BATCH_SIZE
        || since_last_read.is_none_or(|elapsed| elapsed >= BACKLOG_READ_INTERVAL)
}

/// When a sync last read the transfers into the payment list, which decides
/// whether the next one reads them again.
pub(crate) struct TransferReads {
    /// Whether transfers go on being claimed after a sync. Without that, a sync has
    /// tried to claim all of them, and only its own read stores what it claimed.
    claims_in_background: bool,
    /// When the last read ended. Unset until the first one since `connect`.
    last_read: Mutex<Option<Instant>>,
}

impl TransferReads {
    pub fn new(claims_in_background: bool) -> Self {
        Self {
            claims_in_background,
            last_read: Mutex::default(),
        }
    }

    /// Runs `read_all` if it is due, and `read_newest` if not. A failed `read_all`
    /// does not count, so the next sync tries it again.
    async fn read(
        &self,
        left_to_claim: u32,
        read_all: impl Future<Output = Result<(), SdkError>>,
        read_newest: impl Future<Output = Result<(), SdkError>>,
    ) -> Result<(), SdkError> {
        let since_last_read = self
            .last_read
            .lock()
            .await
            .map(|last_read| last_read.elapsed());
        if self.claims_in_background && !should_read_transfers(left_to_claim, since_last_read) {
            debug!("Reading only the newest transfers, {left_to_claim} are left to claim");
            return read_newest.await;
        }
        read_all.await?;
        *self.last_read.lock().await = Some(Instant::now());
        Ok(())
    }
}

pub(crate) struct SparkSyncService {
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn Storage>,
    event_emitter: Arc<EventEmitter>,
    reconcile_age_secs: u64,
}

impl SparkSyncService {
    pub fn new(
        spark_wallet: Arc<SparkWallet>,
        storage: Arc<dyn Storage>,
        event_emitter: Arc<EventEmitter>,
    ) -> Self {
        Self {
            spark_wallet,
            storage,
            event_emitter,
            reconcile_age_secs: MAX_RECONCILE_AGE_SECS,
        }
    }

    /// Re-fetches a pending payment once it is one sync interval old, at most a
    /// minute: until then the SDK picks it up in its next offset-based sync. A
    /// payment that sync just read is not fetched again.
    pub fn with_sync_interval_secs(mut self, sync_interval_secs: u32) -> Self {
        self.reconcile_age_secs = u64::from(sync_interval_secs).min(MAX_RECONCILE_AGE_SECS);
        self
    }

    /// Brings the stored payments up to date. While many transfers are left to claim,
    /// all but the newest payments and the token payments can lag behind, see
    /// [`should_read_transfers`].
    pub async fn sync_payments(
        &self,
        transfer_reads: &TransferReads,
        initial_sync_complete: bool,
    ) -> Result<(), SdkError> {
        let object_repository = ObjectCacheRepository::new(self.storage.clone());
        let read_all = Box::pin(
            self.sync_bitcoin_payments_to_storage(&object_repository, initial_sync_complete),
        );
        let read_newest =
            Box::pin(self.sync_newest_bitcoin_payments_to_storage(initial_sync_complete));
        transfer_reads
            .read(self.spark_wallet.pending_claims(), read_all, read_newest)
            .await?;
        self.sync_token_payments_to_storage(&object_repository, initial_sync_complete)
            .await
    }

    async fn sync_bitcoin_payments_to_storage(
        &self,
        object_repository: &ObjectCacheRepository,
        initial_sync_complete: bool,
    ) -> Result<(), SdkError> {
        // Get the last offset we processed from storage
        let cached_sync_info = object_repository
            .fetch_sync_info()
            .await?
            .unwrap_or_default();
        let current_offset = cached_sync_info.offset;
        let last_synced_final_token_payment_id =
            cached_sync_info.last_synced_final_token_payment_id;

        // We'll keep querying in batches until we have all transfers
        let mut next_filter = Some(PagingFilter {
            offset: current_offset,
            limit: PAYMENT_SYNC_BATCH_SIZE,
            order: Order::Ascending,
        });
        info!("Syncing payments to storage, offset = {}", current_offset);
        let mut pending_payments: u64 = 0;
        let mut read_as_pending = HashSet::new();
        while let Some(filter) = next_filter {
            // Get batch of transfers starting from current offset
            let transfers_response = self
                .spark_wallet
                .list_transfers(ListTransfersRequest {
                    paging: Some(filter.clone()),
                    ..Default::default()
                })
                .await?;

            info!(
                "Syncing payments to storage, offset = {}, transfers = {}",
                filter.offset,
                transfers_response.len()
            );
            // Process transfers in this batch
            for transfer in &transfers_response.items {
                let status = self
                    .sync_transfer_to_storage(transfer, initial_sync_complete)
                    .await?;
                if status == PaymentStatus::Pending {
                    pending_payments = pending_payments.saturating_add(1);
                    read_as_pending.insert(transfer.id.clone());
                }
            }

            // Check if we have more transfers to fetch
            let cache_offset = filter
                .offset
                .saturating_add(u64::try_from(transfers_response.len())?);

            // Update our last processed offset in the storage. We should remove pending payments
            // from the offset as they might be removed from the list later.
            let save_res = object_repository
                .save_sync_info(&CachedSyncInfo {
                    offset: cache_offset.saturating_sub(pending_payments),
                    last_synced_final_token_payment_id: last_synced_final_token_payment_id.clone(),
                })
                .await;

            if let Err(err) = save_res {
                error!("Failed to update last sync offset: {err:?}");
            }

            next_filter = transfers_response.next;
        }

        // Re-check the other locally-stored pending payments to catch status transitions
        // that occurred before our current offset window (e.g. pending → failed).
        self.reconcile_pending_payments(&read_as_pending, initial_sync_complete)
            .await;

        Ok(())
    }

    /// Stores the newest page of payments and leaves the saved offset alone. A payment
    /// that was sent but whose response was lost is known only from the operators, and
    /// an app looks for it after a sync before it pays again.
    async fn sync_newest_bitcoin_payments_to_storage(
        &self,
        initial_sync_complete: bool,
    ) -> Result<(), SdkError> {
        let newest = self
            .spark_wallet
            .list_transfers(ListTransfersRequest {
                paging: Some(PagingFilter {
                    offset: 0,
                    limit: PAYMENT_SYNC_BATCH_SIZE,
                    order: Order::Descending,
                }),
                ..Default::default()
            })
            .await?;
        for transfer in newest.items.iter().rev() {
            self.sync_transfer_to_storage(transfer, initial_sync_complete)
                .await?;
        }
        Ok(())
    }

    /// Stores the payment of `transfer` and returns its status.
    async fn sync_transfer_to_storage(
        &self,
        transfer: &WalletTransfer,
        initial_sync_complete: bool,
    ) -> Result<PaymentStatus, SdkError> {
        // Create a payment record
        let payment: Payment = transfer.clone().try_into()?;
        // Apply any payment metadata for the payment
        if let Err(e) = self.apply_payment_metadata(&payment).await {
            error!(
                "Failed to apply payment metadata for payment {}: {e:?}",
                payment.id
            );
        }

        // Emit events for new payment statuses after initial sync, or even before initial sync if the payment is pending
        let should_emit = initial_sync_complete || payment.status == PaymentStatus::Pending;
        record_payment_update(
            &self.storage,
            &self.event_emitter,
            payment.clone(),
            should_emit,
        )
        .await;
        debug!("Synced payment: {payment:?}");
        Ok(payment.status)
    }

    /// Re-fetches locally-stored pending payments from the server and updates
    /// any whose status has changed. This catches cases where a payment transitioned to
    /// failed/completed before the current sync offset window began.
    /// Skips payments in `read_as_pending`, which this sync just read, and payments
    /// younger than the reconcile age, to avoid unnecessary server load.
    async fn reconcile_pending_payments(
        &self,
        read_as_pending: &HashSet<TransferId>,
        initial_sync_complete: bool,
    ) {
        let now = u64::from(breez_sdk_common::utils::now());
        let pending_payments = match self
            .storage
            .list_payments(StorageListPaymentsRequest {
                status_filter: Some(vec![PaymentStatus::Pending]),
                to_timestamp: Some(now.saturating_sub(self.reconcile_age_secs)),
                ..Default::default()
            })
            .await
        {
            Ok(p) => p,
            Err(e) => {
                error!("Failed to list pending payments for reconciliation: {e:?}");
                return;
            }
        };

        let transfer_ids = transfers_to_reconcile(&pending_payments, read_as_pending);
        if transfer_ids.is_empty() {
            return;
        }

        info!(
            "Reconciling {} locally-pending bitcoin payments against server",
            transfer_ids.len()
        );
        for batch in transfer_ids.chunks(RECONCILE_BATCH_SIZE) {
            let transfers_response = match self
                .spark_wallet
                .list_transfers(ListTransfersRequest {
                    transfer_ids: batch.to_vec(),
                    ..Default::default()
                })
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    error!("Failed to fetch pending payments for reconciliation: {e:?}");
                    return;
                }
            };

            for transfer in &transfers_response.items {
                let payment = match Payment::try_from(transfer.clone()) {
                    Ok(p) => p,
                    Err(e) => {
                        error!(
                            "Failed to convert transfer to payment during reconciliation: {e:?}"
                        );
                        continue;
                    }
                };

                if payment.status == PaymentStatus::Pending {
                    continue;
                }

                info!(
                    "Reconciliation: payment {} status changed from Pending to {:?}",
                    payment.id, payment.status
                );

                record_payment_update(
                    &self.storage,
                    &self.event_emitter,
                    payment.clone(),
                    initial_sync_complete,
                )
                .await;
            }
        }
    }

    pub(crate) async fn apply_payment_metadata(&self, payment: &Payment) -> Result<(), SdkError> {
        let identifier = match &payment.details {
            Some(PaymentDetails::Lightning { invoice, .. }) => invoice,
            Some(PaymentDetails::Token { tx_hash, .. }) => tx_hash,
            _ => payment.id.as_str(),
        };

        // Get the payment metadata from storage for this payment
        let cache = ObjectCacheRepository::new(self.storage.clone());
        if let Some(metadata) = cache.fetch_payment_metadata(identifier).await? {
            self.storage
                .insert_payment_metadata(payment.id.clone(), metadata)
                .await?;

            // Delete the payment metadata since we have applied it
            cache.delete_payment_metadata(identifier).await?;
            return Ok(());
        }

        if crate::token_conversion::apply_cached_delivery_metadata(&self.storage, payment).await? {
            return Ok(());
        }
        crate::cross_chain::attach_receive_metadata_for_payment(&self.storage, payment).await?;

        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    async fn sync_token_payments_to_storage(
        &self,
        object_repository: &ObjectCacheRepository,
        initial_sync_complete: bool,
    ) -> Result<(), SdkError> {
        info!("Syncing token payments to storage");
        // Get the last synced token payment id we processed from storage
        let cached_sync_info = object_repository
            .fetch_sync_info()
            .await?
            .unwrap_or_default();
        let last_synced_final_token_payment_id =
            cached_sync_info.last_synced_final_token_payment_id;
        let our_public_key = self.spark_wallet.get_identity_public_key();

        // We'll keep querying in batches until we have all token transactions
        let mut payments_to_sync = Vec::new();
        let mut next_offset = 0;
        let mut has_more = true;
        // Set when a transaction is skipped for a reason that may clear, so that the
        // next pass walks back to the current checkpoint and retries it
        let mut hold_checkpoint = false;
        // We'll keep querying in pages until we already have a completed or failed payment stored
        // or we have fetched all transfers
        'page_loop: while has_more {
            info!("Fetching token transactions, offset = {next_offset}");
            // Get batch of token transactions starting from current offset
            let Ok(token_transactions) = self
                .spark_wallet
                .list_token_transactions(ListTokenTransactionsRequest {
                    paging: Some(PagingFilter::new(
                        Some(next_offset),
                        Some(PAYMENT_SYNC_BATCH_SIZE),
                        Some(Order::Descending),
                    )),
                    ..Default::default()
                })
                .await
            else {
                error!(
                    "Failed to fetch address transactions, stopping sync and processing {} payments",
                    payments_to_sync.len()
                );
                break 'page_loop;
            };
            // If no token transactions to sync
            if token_transactions.is_empty() {
                has_more = false;
                break 'page_loop;
            }
            // Optimization: if the first transaction corresponds to the last synced final token payment id,
            // we can stop syncing
            if let (Some(first_transaction), Some(last_synced_final_token_payment_id)) = (
                token_transactions.items.first(),
                &last_synced_final_token_payment_id,
            ) {
                // Payment ids have the format <transaction_hash>:<output_index>
                if last_synced_final_token_payment_id.starts_with(&first_transaction.hash) {
                    info!(
                        "Last synced token payment id found ({last_synced_final_token_payment_id:?}), stopping sync and processing {} payments",
                        payments_to_sync.len()
                    );
                    has_more = false;
                    break 'page_loop;
                }
            }

            // Get prev out hashes of first input of each token transaction
            // Assumes all inputs of a tx share the same owner public key
            let token_transactions_prevout_hashes = token_transactions
                .items
                .iter()
                .filter_map(|tx| match &tx.inputs {
                    spark_wallet::TokenInputs::Transfer(token_transfer_input) => {
                        token_transfer_input.outputs_to_spend.first().cloned()
                    }
                    spark_wallet::TokenInputs::Mint(..) | spark_wallet::TokenInputs::Create(..) => {
                        None
                    }
                })
                .map(|output| output.prev_token_tx_hash)
                .collect::<Vec<_>>();

            // Since we are trying to fetch at most 1 parent transaction per token transaction,
            // we can fetch all in one go (get_token_transactions_by_hashes is limited to 100 items)
            let Ok(parent_transactions) = self
                .spark_wallet
                .get_token_transactions_by_hashes(token_transactions_prevout_hashes)
                .await
            else {
                error!(
                    "Failed to fetch parent transactions, stopping sync and processing {} payments",
                    payments_to_sync.len()
                );
                break 'page_loop;
            };

            info!(
                "Syncing token payments to storage, offset = {next_offset}, transactions = {}",
                token_transactions.len()
            );
            // Process transfers in this page
            for transaction in &token_transactions.items {
                let payments = match self
                    .token_transaction_payments(
                        object_repository,
                        transaction,
                        &parent_transactions,
                        our_public_key,
                    )
                    .await
                {
                    Ok(payments) => payments,
                    Err(TokenTxSkip::Permanent(e)) => {
                        error!("Skipping token transaction {}: {e:?}", transaction.hash);
                        continue;
                    }
                    Err(TokenTxSkip::Temporary(e)) => {
                        warn!(
                            "Skipping token transaction {} until a later sync: {e:?}",
                            transaction.hash
                        );
                        hold_checkpoint = true;
                        continue;
                    }
                };

                for payment in payments {
                    // Apply any payment metadata for the payment
                    if let Err(e) = self.apply_payment_metadata(&payment).await {
                        error!(
                            "Failed to apply payment metadata for payment {}: {e:?}",
                            payment.id
                        );
                    }
                    if last_synced_final_token_payment_id
                        .as_ref()
                        .is_some_and(|id| payment.id == *id)
                    {
                        info!(
                            "Last synced token payment id found ({last_synced_final_token_payment_id:?}), stopping sync and processing {} payments",
                            payments_to_sync.len()
                        );
                        has_more = false;
                        break 'page_loop;
                    }
                    payments_to_sync.push(payment);
                }
            }

            // Page by the server's offset: the item count shrinks when malformed records are dropped
            match token_transactions.next {
                Some(next) => next_offset = next.offset,
                None => has_more = false,
            }
        }

        // Insert what synced payments we have into storage, oldest to newest
        payments_to_sync.sort_by_key(|p| p.timestamp);
        for payment in &payments_to_sync {
            // Emit events for new payment statuses after initial sync, or even before initial sync if the payment is pending
            let should_emit = initial_sync_complete || payment.status == PaymentStatus::Pending;

            debug!("Syncing token payment: {payment:?}");
            record_payment_update(
                &self.storage,
                &self.event_emitter,
                payment.clone(),
                should_emit,
            )
            .await;
        }

        // We have synced all token transactions or found the last synced payment id.
        // If there was a failure to fetch transactions, no transactions exist or a
        // transaction awaits a retry, we won't update the last synced token payment id
        if !has_more
            && !hold_checkpoint
            && let Some(last_synced_final_token_payment_id) = payments_to_sync
                .into_iter()
                .rfind(|p| p.status.is_final())
                .map(|p| p.id)
        {
            // Update last synced token payment id to the newest final payment we have processed
            info!("Updating last synced token payment id to {last_synced_final_token_payment_id}");
            object_repository
                .save_sync_info(&CachedSyncInfo {
                    offset: cached_sync_info.offset,
                    last_synced_final_token_payment_id: Some(last_synced_final_token_payment_id),
                })
                .await?;
        }

        Ok(())
    }

    /// Maps a token transaction to its payments, given the parents of the page it is in.
    async fn token_transaction_payments(
        &self,
        object_repository: &ObjectCacheRepository,
        transaction: &TokenTransaction,
        parent_transactions: &[TokenTransaction],
        our_public_key: PublicKey,
    ) -> Result<Vec<Payment>, TokenTxSkip> {
        let parent_transaction = match &transaction.inputs {
            TokenInputs::Transfer(token_transfer_input) => {
                let first_input =
                    token_transfer_input
                        .outputs_to_spend
                        .first()
                        .ok_or_else(|| {
                            TokenTxSkip::Permanent(SdkError::Generic(
                                "No input in token transfer input".to_string(),
                            ))
                        })?;
                Some(
                    parent_transactions
                        .iter()
                        .find(|tx| tx.hash == first_input.prev_token_tx_hash)
                        .ok_or_else(|| {
                            TokenTxSkip::Permanent(SdkError::Generic(
                                "Parent transaction not found".to_string(),
                            ))
                        })?,
                )
            }
            TokenInputs::Mint(_) | TokenInputs::Create(_) => None,
        };
        let tx_inputs_are_ours =
            token_tx_inputs_are_ours(transaction, parent_transaction, our_public_key)
                .map_err(TokenTxSkip::Permanent)?;

        let metadata_by_token =
            get_token_transaction_metadata(&self.spark_wallet, object_repository, transaction)
                .await
                .map_err(TokenTxSkip::Temporary)?;

        payments_from_token_transaction(
            transaction,
            &metadata_by_token,
            our_public_key,
            tx_inputs_are_ours,
        )
        .map_err(|e| match e {
            TokenPaymentsError::MissingMetadata(_) => TokenTxSkip::Temporary(e.into()),
            TokenPaymentsError::Invalid(_) => TokenTxSkip::Permanent(e.into()),
        })
    }
}

/// The transfers of the stored pending payments, without those just read as
/// pending. A token payment has no transfer.
fn transfers_to_reconcile(
    stored_pending: &[Payment],
    read_as_pending: &HashSet<TransferId>,
) -> Vec<TransferId> {
    stored_pending
        .iter()
        .filter_map(|p| TransferId::from_str(&p.id).ok())
        .filter(|id| !read_as_pending.contains(id))
        .collect()
}

/// Why a token transaction was left out of a sync pass.
enum TokenTxSkip {
    /// Mapping can never succeed, so sync may move past the transaction.
    Permanent(SdkError),
    /// Mapping may succeed later, so sync must not move past the transaction yet.
    Temporary(SdkError),
}

#[cfg(test)]
mod tests {
    use macros::{async_test_all, test_all};

    use super::*;
    use crate::{PaymentMethod, PaymentType};

    #[cfg(feature = "browser-tests")]
    wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

    const JUST_NOW: Option<Duration> = Some(Duration::ZERO);
    const FIVE_MINUTES_AGO: Option<Duration> = Some(Duration::from_secs(300));
    const ALMOST_FIVE_MINUTES_AGO: Option<Duration> = Some(Duration::from_secs(299));

    fn pending_payment(id: &str) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Pending,
            amount: 1_000,
            fees: 0,
            timestamp: 0,
            method: PaymentMethod::Spark,
            details: None,
            conversion_details: None,
        }
    }

    #[test_all]
    fn few_transfers_left_to_claim_are_read_by_every_sync() {
        assert!(should_read_transfers(0, JUST_NOW));
        assert!(should_read_transfers(50, JUST_NOW));
    }

    #[test_all]
    fn many_transfers_left_to_claim_are_read_every_five_minutes() {
        assert!(should_read_transfers(51, None));
        assert!(!should_read_transfers(51, JUST_NOW));
        assert!(!should_read_transfers(6_500, ALMOST_FIVE_MINUTES_AGO));
        assert!(should_read_transfers(6_500, FIVE_MINUTES_AGO));
    }

    /// Whether a sync with `left_to_claim` transfers left reads all of them.
    /// One that does not must read the newest.
    async fn reads_all(transfer_reads: &TransferReads, left_to_claim: u32) -> bool {
        let mut read_all = false;
        let mut read_newest = false;
        transfer_reads
            .read(
                left_to_claim,
                async {
                    read_all = true;
                    Ok(())
                },
                async {
                    read_newest = true;
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert_ne!(read_all, read_newest);
        read_all
    }

    #[async_test_all]
    async fn only_the_newest_are_read_again_while_many_transfers_are_left_to_claim() {
        let transfer_reads = TransferReads::new(true);

        assert!(reads_all(&transfer_reads, 6_600).await);
        assert!(!reads_all(&transfer_reads, 6_500).await);
        assert!(reads_all(&transfer_reads, 50).await);
    }

    #[async_test_all]
    async fn every_sync_reads_the_transfers_when_nothing_claims_in_the_background() {
        let transfer_reads = TransferReads::new(false);

        assert!(reads_all(&transfer_reads, 6_600).await);
        assert!(reads_all(&transfer_reads, 6_500).await);
    }

    #[async_test_all]
    async fn a_failed_read_is_tried_again_by_the_next_sync() {
        let transfer_reads = TransferReads::new(true);

        let failed = transfer_reads
            .read(
                6_600,
                async { Err(SdkError::Generic("operators unreachable".to_string())) },
                async { Ok(()) },
            )
            .await;

        assert!(failed.is_err());
        assert!(reads_all(&transfer_reads, 6_600).await);
    }

    #[test_all]
    fn a_payment_just_read_as_pending_is_not_reconciled() {
        let read = TransferId::generate();
        let not_read = TransferId::generate();
        let stored = [
            pending_payment(&read.to_string()),
            pending_payment(&not_read.to_string()),
            pending_payment("token_transaction_hash:0"),
        ];

        assert_eq!(
            transfers_to_reconcile(&stored, &HashSet::from([read])),
            vec![not_read]
        );
    }
}
