use platform_utils::time::SystemTime;
use platform_utils::tokio;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, broadcast, mpsc, watch};
use tonic::{Code, Status};
use tracing::{debug, error, warn};

use crate::sync::{
    model::{IncomingChange, OutgoingChange, Record, RecordId},
    signing_client::SigningClient,
    storage::SyncStorage,
};

/// Revision of a synced record that is not known to be on the server. Server
/// revisions start at 1.
const UNSYNCED_REVISION: u64 = 0;

/// Local queue id for a push that has no queued change to complete.
const NO_QUEUED_CHANGE: u64 = 0;

/// The most records a server returns for one `ListChanges` request.
const LIST_CHANGES_PAGE_SIZE: usize = 1_000;

/// Wait before the first retry of a failed sync. Each further one waits 1.5 times longer.
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// The outgoing queue as it was at one moment.
#[derive(Default)]
struct QueuedChanges {
    /// In queue order.
    by_record: HashMap<RecordId, Vec<crate::sync::storage::RecordChange>>,
    last_queue_id: Option<u64>,
}

impl QueuedChanges {
    fn last_queue_id_of(&self, id: &RecordId) -> Option<u64> {
        let last_change = self.by_record.get(id)?.last()?;
        Some(last_change.local_revision)
    }
}

#[allow(clippy::ref_option)]
#[cfg_attr(test, mockall::automock)]
#[macros::async_trait]
pub trait NewRecordHandler: Send + Sync {
    async fn on_incoming_change(&self, change: IncomingChange) -> anyhow::Result<RecordOutcome>;
    async fn on_replay_outgoing_change(&self, change: OutgoingChange) -> anyhow::Result<()>;
    /// Merges a record not known to be on the server with the server's copy.
    /// `None` means this version cannot read one of the two.
    fn merge_unsynced(&self, local: &Record, remote: &Record) -> Option<Record>;
    async fn on_sync_completed(
        &self,
        incoming_count: Option<u32>,
        outgoing_count: Option<u32>,
    ) -> anyhow::Result<()>;
    async fn on_sync_failed(&self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum RecordOutcome {
    Completed,
    Deferred,
}

/// Handles background synchronization with the data-sync service.
///
/// # Shared Storage Incompatibility
///
/// **WARNING**: Real-time sync is incompatible with shared storage deployments.
/// This implementation assumes each `SyncProcessor` has exclusive access to its
/// underlying storage. When multiple SDK instances share the same storage backend
/// (e.g., replicas of the same wallet connecting to a shared database), concurrent
/// processing of incoming records causes race conditions that can corrupt revision
/// tracking. These races span multiple storage operations,
/// so they cannot be fixed with simple database transactions.
///
/// Example: one instance may advance the sync cursor and update `sync_state` for an
/// incoming record while another instance is reading pending state for push decisions.
/// Because those steps span multiple storage operations, interleavings can leave each
/// instance with a different view of what is safe to push.
///
/// For server deployments with shared storage, disable rtsync and rely on
/// direct storage coordination instead.
pub struct SyncProcessor {
    push_sync_trigger: broadcast::Receiver<RecordId>,
    new_record_handler: Arc<dyn NewRecordHandler>,
    client: SigningClient,
    storage: Arc<dyn SyncStorage>,
    /// Unsynced records whose merge with the server's copy was applied, each with the
    /// revision of that copy, which its push goes on top of. An unsynced record that
    /// has an incoming copy and is not in here must not be pushed.
    merged_revisions: Mutex<HashMap<RecordId, u64>>,
    /// Set once no unsynced record is left. Only a reset creates new ones.
    all_records_synced: AtomicBool,
    /// Set once a pull completed, which includes the check that the server still has
    /// the content this device synced with. Nothing is pushed before that.
    server_checked: AtomicBool,
    /// Pushes the server refused because of the record itself, each with its local
    /// queue id. Not sent again in this run, since the answer would be the same.
    refused_pushes: Mutex<HashSet<(RecordId, u64)>>,
    /// Set once the sync loop has to end.
    stopping: watch::Sender<bool>,
}

impl SyncProcessor {
    pub fn new(
        client: SigningClient,
        push_sync_trigger: broadcast::Receiver<RecordId>,
        new_record_handler: Arc<dyn NewRecordHandler>,
        storage: Arc<dyn SyncStorage>,
    ) -> Self {
        SyncProcessor {
            push_sync_trigger,
            new_record_handler,
            client,
            storage,
            merged_revisions: Mutex::new(HashMap::new()),
            all_records_synced: AtomicBool::new(false),
            server_checked: AtomicBool::new(false),
            refused_pushes: Mutex::new(HashSet::new()),
            stopping: watch::channel(false).0,
        }
    }

    /// Brings the local data into a consistent state before [`Self::start`]. Never
    /// uses the network. `server_changed` marks every synced record as not known
    /// to be on the server, so that all of them are merged and pushed again.
    pub async fn prepare(&self, server_changed: bool) -> anyhow::Result<()> {
        debug!("Preparing sync processor");

        // Apply the LATEST outgoing record to the relational data store before starting the sync loops.
        // It's possible this outgoing record was inserted, while the database update after that was not completed yet.
        // This goes first to ensure consistency.
        self.ensure_outgoing_record_committed().await?;

        if server_changed {
            return self.reset_sync_state().await;
        }

        // Handle pending incoming records that were already fetched and stored locally.
        // Errors are non-fatal: pull_sync_once_local will be retried on the next iteration
        // of the sync loop, so transient failures self-heal.
        if let Err(e) = self.pull_sync_once_local().await {
            error!("Failed to process pending incoming records during real-time sync startup: {e}");
        }
        Ok(())
    }

    /// Starts the background tasks. Call [`Self::prepare`] first.
    pub fn start(self: &Arc<Self>, shutdown_receiver: watch::Receiver<()>) {
        debug!("Starting sync processor");
        let (pull_trigger_tx, pull_trigger) = watch::channel(());
        self.start_subscribe_updates_task(shutdown_receiver.clone(), pull_trigger_tx);
        self.start_sync_loop_task(shutdown_receiver, pull_trigger);
    }

    /// Pulls once, then pushes everything the server does not have yet.
    pub async fn sync_once(&self) -> anyhow::Result<()> {
        self.sync_step(true).await
    }

    /// Pulls if `pull` is set or the server was not checked yet, then pushes. Reports
    /// each of the two to the handler as soon as it is done, and any failure.
    async fn sync_step(&self, pull: bool) -> anyhow::Result<()> {
        let result = self.pull_and_push(pull).await;
        if let Err(e) = &result
            && !self.is_stopping()
        {
            error!("Failed to sync once: {e}");
            self.new_record_handler.on_sync_failed().await;
        }
        result
    }

    async fn pull_and_push(&self, pull: bool) -> anyhow::Result<()> {
        let pull = pull || !self.server_checked.load(Ordering::Relaxed);
        if pull {
            let incoming_count = self.pull_sync_once().await?;
            self.report_completed(incoming_count, None).await;
        }
        let outgoing_count = self.push_sync_once(pull).await?;
        if outgoing_count.is_some() {
            self.report_completed(None, outgoing_count).await;
        }
        Ok(())
    }

    async fn report_completed(&self, incoming_count: Option<u32>, outgoing_count: Option<u32>) {
        if let Err(e) = self
            .new_record_handler
            .on_sync_completed(incoming_count, outgoing_count)
            .await
        {
            error!("Failed to notify of real-time sync completion: {e:?}");
        }
    }

    /// Marks every synced record as not known to be on the server. Applies the stored
    /// incoming records first, because the reset deletes those that were not applied.
    async fn reset_sync_state(&self) -> anyhow::Result<()> {
        self.pull_sync_once_local().await?;
        self.storage.reset_sync_state().await?;
        self.merged_revisions.lock().await.clear();
        self.refused_pushes.lock().await.clear();
        self.all_records_synced.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Task that subscribes to remote updates and notifies the sync loop when remote changes are detected.
    fn start_subscribe_updates_task(
        self: &Arc<Self>,
        shutdown_receiver: watch::Receiver<()>,
        pull_trigger_tx: watch::Sender<()>,
    ) {
        let clone = Arc::clone(self);
        platform_utils::spawn(async move {
            clone
                .subscribe_updates_forever(shutdown_receiver, pull_trigger_tx)
                .await;
        });
    }

    /// Apply the LATEST outgoing record to the relational data store before starting the sync loops.
    /// It's possible this outgoing record was inserted, while the database update after that was not completed yet.
    async fn ensure_outgoing_record_committed(&self) -> anyhow::Result<()> {
        let Some(record) = self.storage.get_latest_outgoing_change().await? else {
            debug!("There is no pending outgoing change to commit");
            return Ok(());
        };

        debug!(
            "Committing latest pending outgoing change for record {:?}, local queue id {}",
            record.change.id, record.change.local_revision
        );
        self.new_record_handler
            .on_replay_outgoing_change(record.try_into()?)
            .await?;
        Ok(())
    }

    async fn subscribe_updates_forever(
        &self,
        mut shutdown_receiver: watch::Receiver<()>,
        pull_trigger_tx: watch::Sender<()>,
    ) {
        tokio::select! {
            biased;
            _ = shutdown_receiver.changed() => {
                debug!("Shutdown signal received, stopping update subscription");
            }
            () = async {
                loop {
                    self.subscribe_updates(&pull_trigger_tx).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    debug!("Re-establishing update subscription after disconnection");
                }
            } => {}
        }
    }

    async fn subscribe_updates(&self, pull_trigger_tx: &watch::Sender<()>) {
        debug!("Subscribing to real-time sync update subscription");
        let mut stream = match self.client.listen_changes().await {
            Ok(stream) => stream,
            Err(e) => {
                warn!("Failed to establish real-time sync update subscription: {e}");
                return;
            }
        };

        loop {
            match stream.message().await {
                Ok(Some(notification)) => {
                    debug!(
                        "Received notification for client id: {:?}",
                        notification.client_id
                    );
                    if let Some(client_id) = notification.client_id
                        && client_id == self.client.client_id
                    {
                        debug!("Ignoring notification for ourselves");
                        continue;
                    }

                    if let Err(e) = pull_trigger_tx.send(()) {
                        error!("Failed to send update notification: {}", e);
                        break;
                    }
                }
                Ok(None) => {
                    debug!("Notification stream closed by server");
                    break;
                }
                Err(e) => {
                    // An idle stream is torn down by the HTTP client's
                    // own read timeout, so a drop here is routine.
                    warn!("Update subscription dropped, reconnecting: {e}");
                    break;
                }
            }
        }
    }

    /// The main sync loop. Runs in an event loop to ensure no updates happen in parallel.
    fn start_sync_loop_task(
        self: &Arc<Self>,
        shutdown_receiver: watch::Receiver<()>,
        pull_trigger: watch::Receiver<()>,
    ) {
        let clone = Arc::clone(self);
        platform_utils::spawn(
            async move { clone.sync_loop(shutdown_receiver, pull_trigger).await },
        );
    }

    async fn sync_loop(
        &self,
        mut shutdown_receiver: watch::Receiver<()>,
        pull_trigger: watch::Receiver<()>,
    ) {
        // The running step is not dropped: a JavaScript storage would go on with a write
        // it already started, and could finish it after the wallet connected again.
        let stop_on_shutdown = async {
            // A dropped sender counts as a shutdown too.
            let signal = shutdown_receiver.changed().await;
            debug!("Stopping sync loop, shutdown signal: {signal:?}");
            self.stopping.send_replace(true);
        };
        tokio::join!(stop_on_shutdown, self.sync_on_triggers(pull_trigger));
    }

    fn is_stopping(&self) -> bool {
        *self.stopping.borrow()
    }

    /// Runs a call to the server, and drops it with an error when the loop has to end.
    async fn unless_stopping<T>(
        &self,
        call: impl Future<Output = anyhow::Result<T>>,
    ) -> anyhow::Result<T> {
        let mut stopping = self.stopping.subscribe();
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => Err(anyhow::anyhow!("Sync is stopping")),
            result = call => result,
        }
    }

    /// Syncs at startup, then on every trigger, until the loop has to end.
    async fn sync_on_triggers(&self, mut pull_trigger: watch::Receiver<()>) {
        // Goes before the startup step, so that a change queued during it is not missed.
        let mut push_trigger = self.push_sync_trigger.resubscribe();
        let (backoff_trigger_tx, mut backoff_trigger_rx) = mpsc::channel::<Duration>(10);

        // Mutex to ensure there is only one backoff running at a time.
        let backoff_handle: Mutex<Option<BackoffHandle>> = Mutex::new(None);

        // The startup step pulls whether or not the subscription delivers a notification.
        let mut pull = true;
        let mut retry_delay = INITIAL_BACKOFF;
        let mut stopping = self.stopping.subscribe();
        loop {
            if self.sync_step(pull).await.is_err() {
                self.schedule_backoff(&backoff_handle, &backoff_trigger_tx, retry_delay)
                    .await;
            }
            (pull, retry_delay) = tokio::select! {
                biased;
                _ = stopping.wait_for(|stopping| *stopping) => return,
                trigger = next_trigger(
                    &mut pull_trigger,
                    &mut push_trigger,
                    &mut backoff_trigger_rx,
                ) => trigger,
            };
        }
    }

    async fn schedule_backoff(
        &self,
        backoff_handle: &Mutex<Option<BackoffHandle>>,
        backoff_trigger_tx: &mpsc::Sender<Duration>,
        duration: Duration,
    ) {
        let now = SystemTime::now();
        let mut backoff_handle = backoff_handle.lock().await;
        if let Some(existing) = &*backoff_handle {
            let elapsed = now.duration_since(existing.started_at).unwrap_or_default();
            let remaining = existing.duration.saturating_sub(elapsed);
            if remaining != Duration::ZERO && remaining < duration {
                debug!(
                    "Existing backoff of {:?} still in effect (remaining {:?}), not scheduling new backoff of {:?}",
                    existing.duration, remaining, duration
                );
                return;
            }
            debug!(
                "New backoff of {:?} is better than existing backoff of {:?} (remaining {:?}), replacing it",
                duration, existing.duration, remaining
            );
        }

        debug!("Scheduling backoff trigger in {:?}", duration);
        let new_handle = platform_utils::spawn({
            let backoff_trigger_tx = backoff_trigger_tx.clone();
            async move {
                tokio::time::sleep(duration).await;
                if let Err(e) = backoff_trigger_tx.send(duration).await {
                    error!("Failed to send backoff trigger: {}", e);
                }
            }
        });
        *backoff_handle = Some(BackoffHandle {
            started_at: now,
            duration,
            handle: new_handle,
        });
    }

    /// `just_pulled` tells whether a pull succeeded right before. Without one, a refused
    /// push fails, and its retry pulls first.
    async fn push_sync_once(&self, just_pulled: bool) -> anyhow::Result<Option<u32>> {
        if !self.server_checked.load(Ordering::Relaxed) {
            debug!("Not pushing: the sync server was not checked yet");
            return Ok(None);
        }
        debug!("Push syncing once");

        let unsynced_count = self.push_unsynced_records(just_pulled).await?;

        // Read after the unsynced records went out: a queued change goes on top of
        // the revision its record has by then.
        let changes = self.storage.get_pending_outgoing_changes(u32::MAX).await?;
        let queued_count = if changes.is_empty() {
            0
        } else {
            self.push_sync_batch(changes, just_pulled).await?
        };

        Ok(match unsynced_count.saturating_add(queued_count) {
            0 => None,
            count => Some(count),
        })
    }

    async fn push_unsynced_records(&self, just_pulled: bool) -> anyhow::Result<u32> {
        if self.all_records_synced.load(Ordering::Relaxed) {
            return Ok(0);
        }
        let records = self.storage.get_sync_records(UNSYNCED_REVISION).await?;
        if records.is_empty() {
            self.all_records_synced.store(true, Ordering::Relaxed);
            return Ok(0);
        }
        debug!("Processing {} unsynced records", records.len());

        let mut incoming = self.storage.get_incoming_records(u32::MAX).await?;
        incoming.sort_by_key(|change| change.new_state.revision);
        let mut newest_incoming: HashMap<RecordId, crate::sync::storage::Record> = incoming
            .into_iter()
            .map(|change| (change.new_state.id.clone(), change.new_state))
            .collect();

        let mut pushed_count: u32 = 0;
        for record in records {
            let server_copy = newest_incoming.remove(&record.id);
            let mut record = Record::try_from(&record)?;
            if let Some(server_copy) = &server_copy {
                if !self.is_merged(server_copy).await {
                    debug!(
                        "Deferring push of unsynced record {:?}: not merged with revision {}",
                        record.id, server_copy.revision
                    );
                    continue;
                }
                record.revision = server_copy.revision;
            }

            let record_id = record.id.clone();
            if !self
                .push_unless_refused(record, NO_QUEUED_CHANGE, just_pulled)
                .await?
            {
                continue;
            }
            if let Some(server_copy) = server_copy {
                self.storage.delete_incoming_record(server_copy).await?;
                self.merged_revisions.lock().await.remove(&record_id);
            }
            pushed_count = pushed_count.saturating_add(1);
        }
        Ok(pushed_count)
    }

    /// Whether the local record was merged with exactly this server copy.
    async fn is_merged(&self, server_copy: &crate::sync::storage::Record) -> bool {
        let merged_revisions = self.merged_revisions.lock().await;
        merged_revisions.get(&server_copy.id) == Some(&server_copy.revision)
    }

    async fn push_sync_batch(
        &self,
        changes: Vec<crate::sync::storage::OutgoingChange>,
        just_pulled: bool,
    ) -> anyhow::Result<u32> {
        debug!(
            "Processing sync batch of {} outgoing changes",
            changes.len()
        );

        let incoming = self.storage.get_incoming_records(u32::MAX).await?;
        let pending_ids: HashSet<RecordId> = incoming.into_iter().map(|r| r.new_state.id).collect();

        let mut refused_ids: HashSet<RecordId> = HashSet::new();
        let mut pushed_count: u32 = 0;
        for storage_change in changes {
            // A later change must not overtake a refused one, which a server with other
            // limits may still take.
            if refused_ids.contains(&storage_change.change.id) {
                continue;
            }
            if pending_ids.contains(&storage_change.change.id) {
                debug!(
                    "Deferring outgoing push for record {:?} — pending incoming change exists",
                    storage_change.change.id
                );
                continue;
            }
            let change: OutgoingChange = storage_change.try_into()?;
            let local_revision = change.change.local_revision;
            let record = change.merge();
            let record_id = record.id.clone();
            if self
                .push_unless_refused(record, local_revision, just_pulled)
                .await?
            {
                pushed_count = pushed_count.saturating_add(1);
            } else {
                refused_ids.insert(record_id);
            }
        }

        Ok(pushed_count)
    }

    /// Pushes a record like [`Self::push_record`]. Returns `false` if the server refuses
    /// it, now or earlier in this run, so that one bad record does not hold up the rest.
    async fn push_unless_refused(
        &self,
        record: Record,
        local_revision: u64,
        just_pulled: bool,
    ) -> anyhow::Result<bool> {
        let push = (record.id.clone(), local_revision);
        if self.refused_pushes.lock().await.contains(&push) {
            return Ok(false);
        }
        match self.push_record(record, local_revision).await {
            Ok(()) => Ok(true),
            // The same code means that the device's clock is off, but then the pull
            // would have failed too.
            Err(e) if just_pulled && is_invalid_argument(&e) => {
                error!(
                    "The sync server refused record {:?}, skipping it: {e}",
                    push.0
                );
                self.refused_pushes.lock().await.insert(push);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Pushes a full record, with its revision as the parent revision, and stores
    /// it at the revision the server gave it.
    async fn push_record(&self, mut record: Record, local_revision: u64) -> anyhow::Result<()> {
        debug!(
            "Pushing outgoing record {:?} to remote with parent revision {} (local queue id {})",
            record.id, record.revision, local_revision
        );
        // Pushes the record to the remote server.
        // TODO: If the remote server already has this exact revision, check what happens. We should continue then for idempotency.
        let reply = self
            .unless_stopping(self.client.set_record(&record))
            .await?;

        // Decoded explicitly: the prost getter reads an unrecognized status as `Success`,
        // which would drop the change from the outgoing queue.
        let status = crate::sync::proto::SetRecordStatus::try_from(reply.status).map_err(|_| {
            anyhow::anyhow!(
                "Unrecognized status {} when pushing outgoing change with id {} for type {}",
                reply.status,
                &record.id.data_id,
                &record.id.r#type
            )
        })?;
        match status {
            crate::sync::proto::SetRecordStatus::Success => {
                debug!(
                    "Successfully pushed outgoing change with id {} for type {} (local queue id {}). Server returned revision {}.",
                    &record.id.data_id, &record.id.r#type, local_revision, reply.new_revision,
                );
            }
            crate::sync::proto::SetRecordStatus::Conflict => {
                warn!(
                    "Got conflict when trying to push outgoing change with id {} for type {}",
                    &record.id.data_id, &record.id.r#type
                );
                anyhow::bail!("Conflict when trying to push outgoing change");
            }
        }

        record.revision = reply.new_revision;

        // Removes the pending outgoing record and updates the existing record with the new one.
        self.storage
            .complete_outgoing_sync((&record).try_into()?, local_revision)
            .await?;
        Ok(())
    }

    /// Pulls until the end of the server's data. The first pull also checks the server.
    async fn pull_sync_once(&self) -> anyhow::Result<Option<u32>> {
        debug!("Pull syncing once");

        let cursor = self.storage.get_last_revision().await?;
        let mut page = if cursor == 0 || self.server_checked.load(Ordering::Relaxed) {
            self.list_changes_page(cursor).await?
        } else {
            self.list_changes_checking_server(cursor).await?
        };

        let mut count: u32 = 0;
        loop {
            if !page.records.is_empty() {
                let db_records = page
                    .records
                    .iter()
                    .map(crate::sync::storage::Record::try_from)
                    .collect::<Result<Vec<_>, _>>()?;
                self.storage.insert_incoming_records(db_records).await?;
            }
            count = count.saturating_add(self.pull_sync_once_local().await?);

            let Some(next_since_revision) = page.next_since_revision else {
                break;
            };
            page = self.list_changes_page(next_since_revision).await?;
        }
        self.server_checked.store(true, Ordering::Relaxed);

        // NOTE: Might return Some(0) if pull was successful without pulling records.
        Ok(Some(count))
    }

    async fn list_changes_page(&self, since_revision: u64) -> anyhow::Result<ChangesPage> {
        let mut records = self
            .unless_stopping(self.client.list_changes(since_revision))
            .await?;
        debug!(
            "real-time sync list_changes since {} yielded {} results.",
            since_revision,
            records.len()
        );
        records.sort_by_key(|a| a.revision);

        let next_since_revision = records
            .last()
            .map(|record| record.revision)
            .filter(|last| records.len() >= LIST_CHANGES_PAGE_SIZE && *last > since_revision);
        Ok(ChangesPage {
            records,
            next_since_revision,
        })
    }

    /// The changes since `cursor`, or since 0 after a reset if the server turns out to
    /// have different content than the one this device synced with. Stores no record:
    /// those of a different server must not replace local ones without a merge.
    async fn list_changes_checking_server(&self, cursor: u64) -> anyhow::Result<ChangesPage> {
        // From one revision earlier, so that the last synced record is in the reply.
        let mut page = self.list_changes_page(cursor.saturating_sub(1)).await?;
        let last_synced = match self.storage.get_sync_records(cursor).await?.first() {
            Some(record) => Some(Record::try_from(record)?),
            None => None,
        };

        let mut received = Vec::new();
        loop {
            received.append(&mut page.records);
            let reached_end = page.next_since_revision.is_none();
            let is_same = is_same_server(last_synced.as_ref(), cursor, &received, reached_end);
            match (is_same, page.next_since_revision) {
                (Some(true), next_since_revision) => {
                    received.retain(|record| record.revision > cursor);
                    return Ok(ChangesPage {
                        records: received,
                        next_since_revision,
                    });
                }
                (None, Some(next_since_revision)) => {
                    page = self.list_changes_page(next_since_revision).await?;
                }
                (Some(false), _) | (None, None) => {
                    warn!("The sync server has different content, merging all records with it");
                    self.reset_sync_state().await?;
                    return self.list_changes_page(0).await;
                }
            }
        }
    }

    async fn pull_sync_once_local(&self) -> anyhow::Result<u32> {
        // Fetch all pending incoming records at once. Records are small, so batching is likely
        // unnecessary. Batching would require cursor-based pagination (offset-based
        // breaks due to mid-iteration deletes).
        let (incoming_records, mut kept_records) = self.incoming_records_to_apply().await?;
        let total_count = u32::try_from(incoming_records.len())?;
        let mut incoming_applied: u32 = 0;
        let mut incoming_deferred: u32 = 0;
        let mut incoming_errored: u32 = 0;

        if total_count > 0 {
            debug!("Processing {} incoming records", total_count);
        }

        let mut queued = if total_count > 0 {
            self.queued_changes().await?
        } else {
            QueuedChanges::default()
        };

        for incoming_record in incoming_records {
            if self.is_stopping() {
                break;
            }
            // TODO: Ensure the incoming change revision number is correct according to our assumptions. But also... allow replays.
            let incoming_revision = incoming_record.new_state.revision;
            let existing_revision = incoming_record
                .old_state
                .as_ref()
                .map(|state| state.revision);

            let mut merged_incoming: IncomingChange = (&incoming_record).try_into()?;
            let Some(resolved) = self.resolve_incoming(&merged_incoming) else {
                incoming_deferred = incoming_deferred.saturating_add(1);
                continue;
            };
            let needs_push = resolved.revision < incoming_revision;

            // Goes first: left behind, a later reset would bring its outdated data back.
            if let Some(kept_record) = kept_records.remove(&incoming_record.new_state.id) {
                self.storage.delete_incoming_record(kept_record).await?;
            }

            // Update sync state if we haven't already. We don't remove the incoming record yet,
            // to ensure we'll update the relational database state if we turn off now.
            // We should do this even if we later fail to apply the change (e.g. due to a schema change)
            // to avoid refetching the same record later.
            let first_time_seen = existing_revision.is_none_or(|old| old < incoming_revision);
            if first_time_seen {
                debug!(
                    "Updating sync state from incoming record {:?}, revision {}",
                    incoming_record.new_state.id, incoming_revision
                );
                self.storage
                    .update_record_from_incoming((&resolved).try_into()?)
                    .await?;
            }

            merged_incoming.new_state = resolved;
            debug!(
                "Invoking relational database callback for incoming record {:?}, revision {}",
                incoming_record.new_state.id, incoming_revision
            );
            match self.apply_incoming(merged_incoming, &mut queued).await? {
                Ok(RecordOutcome::Completed) if needs_push => {
                    // The incoming record stays: the push of the merged record goes on
                    // top of its revision.
                    self.merged_revisions
                        .lock()
                        .await
                        .insert(incoming_record.new_state.id, incoming_revision);
                    incoming_applied = incoming_applied.saturating_add(1);
                }
                Ok(RecordOutcome::Completed) => {
                    debug!(
                        "Removing incoming record after processing completion {:?}, revision {}",
                        incoming_record.new_state.id, incoming_revision
                    );
                    self.storage
                        .delete_incoming_record(incoming_record.new_state)
                        .await?;
                    incoming_applied = incoming_applied.saturating_add(1);
                }
                Ok(RecordOutcome::Deferred) => {
                    incoming_deferred = incoming_deferred.saturating_add(1);
                }
                Err(err) => {
                    incoming_errored = incoming_errored.saturating_add(1);
                    error!(
                        "Failed to apply incoming record {:?}, revision {}. Keeping record for retry: {}",
                        incoming_record.new_state.id, incoming_revision, err
                    );
                }
            }
        }

        debug!(
            incoming_total = total_count,
            incoming_applied,
            incoming_deferred,
            incoming_errored,
            "Incoming real-time sync processing summary"
        );
        if self.is_stopping() {
            anyhow::bail!("Sync is stopping");
        }
        Ok(incoming_applied)
    }

    /// Hands an incoming record to the handler, with the fields of its queued changes
    /// overlaid, so that the handler sees the true combined state. Does so again when the
    /// user changed the record meanwhile: applying it may have overwritten that change in
    /// the wallet's tables. Updates `queued` when the queue grew. The inner result is the
    /// handler's for the first time. A later failure fails the sync, which retries it soon.
    async fn apply_incoming(
        &self,
        incoming: IncomingChange,
        queued: &mut QueuedChanges,
    ) -> anyhow::Result<anyhow::Result<RecordOutcome>> {
        let id = incoming.new_state.id.clone();
        let mut is_applied = false;
        loop {
            let mut combined = incoming.clone();
            for change in queued.by_record.get(&id).into_iter().flatten() {
                let fields = change.updated_fields.iter();
                combined.new_state.data.extend(
                    fields.filter_map(|(k, v)| Some((k.clone(), serde_json::from_str(v).ok()?))),
                );
            }
            let outcome = self.new_record_handler.on_incoming_change(combined).await;
            if outcome.is_err() {
                return if is_applied {
                    outcome.map(Ok)
                } else {
                    Ok(outcome)
                };
            }
            is_applied = true;

            let newest_change = self.storage.get_latest_outgoing_change().await?;
            if newest_change.map(|newest| newest.change.local_revision) == queued.last_queue_id {
                return Ok(outcome);
            }
            let applied_queue_id = queued.last_queue_id_of(&id);
            *queued = self.queued_changes().await?;
            if queued.last_queue_id_of(&id) == applied_queue_id {
                return Ok(outcome);
            }
            debug!("Applying {id:?} again: it was changed meanwhile");
        }
    }

    /// The newest incoming record of each id, without those that already are merged
    /// and wait for their push. Deletes the outdated ones, except for rows a reset
    /// kept for an app upgrade. The second value has those: the newer copy may be
    /// unreadable too, and another reset would delete it.
    async fn incoming_records_to_apply(
        &self,
    ) -> anyhow::Result<(
        Vec<crate::sync::storage::IncomingChange>,
        HashMap<RecordId, crate::sync::storage::Record>,
    )> {
        let incoming_records = self.storage.get_incoming_records(u32::MAX).await?;
        let mut newest_revisions: HashMap<RecordId, u64> = HashMap::new();
        for incoming in &incoming_records {
            let newest = newest_revisions
                .entry(incoming.new_state.id.clone())
                .or_default();
            *newest = incoming.new_state.revision.max(*newest);
        }

        let mut to_apply = Vec::new();
        let mut kept_records = HashMap::new();
        for incoming in incoming_records {
            let revision = incoming.new_state.revision;
            let local_revision = incoming.old_state.as_ref().map(|state| state.revision);
            let has_newer_copy = newest_revisions.get(&incoming.new_state.id) > Some(&revision);
            if has_newer_copy
                && revision == UNSYNCED_REVISION
                && local_revision == Some(UNSYNCED_REVISION)
            {
                kept_records.insert(incoming.new_state.id.clone(), incoming.new_state);
            } else if has_newer_copy || local_revision > Some(revision) {
                debug!(
                    "Dropping outdated incoming record {:?}, revision {}",
                    incoming.new_state.id, revision
                );
                self.storage
                    .delete_incoming_record(incoming.new_state)
                    .await?;
            } else if !self.is_merged(&incoming.new_state).await {
                to_apply.push(incoming);
            }
        }
        Ok((to_apply, kept_records))
    }

    /// The record to store and apply for an incoming one: the server's copy, or its
    /// merge with an unsynced local record when that differs from it. Such a merge
    /// stays unsynced. `None` if this version cannot merge the two.
    fn resolve_incoming(&self, incoming: &IncomingChange) -> Option<Record> {
        let server_copy = &incoming.new_state;
        if let Some(local) = &incoming.old_state
            && local.revision == UNSYNCED_REVISION
            && server_copy.revision > UNSYNCED_REVISION
        {
            let merged = self.new_record_handler.merge_unsynced(local, server_copy)?;
            if merged.data != server_copy.data {
                return Some(Record {
                    revision: UNSYNCED_REVISION,
                    ..merged
                });
            }
        }
        Some(server_copy.clone())
    }

    async fn queued_changes(&self) -> anyhow::Result<QueuedChanges> {
        let mut pending = self.storage.get_pending_outgoing_changes(u32::MAX).await?;
        pending.sort_by_key(|outgoing| outgoing.change.local_revision);

        let mut queued = QueuedChanges::default();
        for outgoing in pending {
            queued.last_queue_id = Some(outgoing.change.local_revision);
            queued
                .by_record
                .entry(outgoing.change.id.clone())
                .or_default()
                .push(outgoing.change);
        }
        Ok(queued)
    }
}

fn is_invalid_argument(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<Status>()
        .is_some_and(|status| status.code() == Code::InvalidArgument)
}

/// One reply to a `ListChanges` request, in ascending revision order.
struct ChangesPage {
    records: Vec<Record>,
    /// Where the next page starts. `None` on the last page.
    next_since_revision: Option<u64>,
}

/// Whether the server still has the content this device synced with, judged by the
/// last record synced. `received` is what the server has since the revision before
/// `cursor`, up to its end if `reached_end`. `None` means more pages are needed.
fn is_same_server(
    last_synced: Option<&Record>,
    cursor: u64,
    received: &[Record],
    reached_end: bool,
) -> Option<bool> {
    if received.is_empty() {
        return Some(false);
    }
    let Some(last_synced) = last_synced else {
        return Some(true);
    };
    match received.iter().find(|record| record.id == last_synced.id) {
        Some(record) if record.revision == cursor => Some(record.data == last_synced.data),
        Some(_) => Some(true),
        None if reached_end => Some(false),
        None => None,
    }
}

/// Waits for a reason to sync. Returns whether to pull, and how long to wait
/// before a retry if that sync fails.
async fn next_trigger(
    pull_trigger: &mut watch::Receiver<()>,
    push_trigger: &mut broadcast::Receiver<RecordId>,
    backoff_trigger_rx: &mut mpsc::Receiver<Duration>,
) -> (bool, Duration) {
    // A closed channel is always ready. Polling it again and again would block a WASM
    // build, where nothing makes the task yield.
    let mut push_closed = false;
    loop {
        tokio::select! {
            _ = pull_trigger.changed() => {
                debug!("Received incoming sync notification");
                return (true, INITIAL_BACKOFF);
            }
            Some(mut last_backoff) = backoff_trigger_rx.recv() => {
                debug!("Received backoff trigger");
                // Clear the backoff queue to avoid piling up requests.
                while let Ok(new_last_backoff) = backoff_trigger_rx.try_recv() {
                    last_backoff = last_backoff.min(new_last_backoff);
                }
                return (true, last_backoff.mul_f32(1.5));
            }
            result = push_trigger.recv(), if !push_closed => match result {
                Ok(record_id) => {
                    debug!("Received sync trigger for record id {:?}", record_id);
                    let pull = pull_trigger.has_changed().unwrap_or(false);
                    return (pull, INITIAL_BACKOFF);
                }
                Err(broadcast::error::RecvError::Closed) => {
                    debug!("Push sync trigger channel closed");
                    push_closed = true;
                }
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    warn!("Lagged {} messages in push sync trigger channel", count);
                }
            }
        }
    }
}

/// A running backoff timer, which ends when this is dropped.
struct BackoffHandle {
    started_at: SystemTime,
    duration: Duration,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for BackoffHandle {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[cfg(test)]
mod tests;
