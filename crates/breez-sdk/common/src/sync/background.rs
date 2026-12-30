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

type QueuedChanges = HashMap<RecordId, Vec<crate::sync::storage::RecordChange>>;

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

        // Handle pending incoming records that were already fetched and stored locally.
        // Errors are non-fatal: pull_sync_once_local will be retried on the next iteration
        // of the sync loop, so transient failures self-heal. Before a reset they are
        // fatal, because the reset deletes the records that were not applied.
        if let Err(e) = self.pull_sync_once_local().await {
            if server_changed {
                return Err(e);
            }
            error!("Failed to process pending incoming records during real-time sync startup: {e}");
        }

        if server_changed {
            self.reset_sync_state().await?;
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

    async fn reset_sync_state(&self) -> anyhow::Result<()> {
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
        tokio::join!(
            biased;
            stop_on_shutdown,
            self.sync_on_triggers(pull_trigger)
        );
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

        let outgoing_by_record = if total_count > 0 {
            self.pending_outgoing_by_record().await?
        } else {
            HashMap::new()
        };

        let mut applied = Vec::new();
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
            let outcome = self
                .apply_incoming(merged_incoming.clone(), &outgoing_by_record)
                .await;
            if matches!(outcome, Ok(RecordOutcome::Completed)) {
                applied.push(merged_incoming);
            }
            match outcome {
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
        self.reapply_changed_meanwhile(applied, outgoing_by_record)
            .await?;
        if self.is_stopping() {
            anyhow::bail!("Sync is stopping");
        }
        Ok(incoming_applied)
    }

    /// Hands an incoming record to the handler, with the fields of its queued changes
    /// overlaid, so that the handler sees the true combined state.
    async fn apply_incoming(
        &self,
        mut incoming: IncomingChange,
        queued: &QueuedChanges,
    ) -> anyhow::Result<RecordOutcome> {
        for change in queued.get(&incoming.new_state.id).into_iter().flatten() {
            let fields = change.updated_fields.iter();
            incoming.new_state.data.extend(
                fields.filter_map(|(k, v)| Some((k.clone(), serde_json::from_str(v).ok()?))),
            );
        }
        self.new_record_handler.on_incoming_change(incoming).await
    }

    /// Applies records again that the user changed since `queued` was read. Applying them
    /// may have overwritten the user's change in the wallet's tables.
    async fn reapply_changed_meanwhile(
        &self,
        applied: Vec<IncomingChange>,
        mut queued: QueuedChanges,
    ) -> anyhow::Result<()> {
        let mut is_settled = applied.is_empty();
        while !is_settled {
            is_settled = true;
            let queued_now = self.pending_outgoing_by_record().await?;
            for incoming in &applied {
                let id = &incoming.new_state.id;
                if last_queue_id(&queued_now, id) == last_queue_id(&queued, id) {
                    continue;
                }
                is_settled = false;
                debug!("Applying {id:?} again");
                if let Err(e) = self.apply_incoming(incoming.clone(), &queued_now).await {
                    error!("Failed to apply {id:?} again: {e}");
                }
            }
            queued = queued_now;
        }
        Ok(())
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

    /// Pending outgoing changes grouped by record, in queue order.
    async fn pending_outgoing_by_record(&self) -> anyhow::Result<QueuedChanges> {
        let mut pending = self.storage.get_pending_outgoing_changes(u32::MAX).await?;
        pending.sort_by_key(|outgoing| outgoing.change.local_revision);

        let mut map = QueuedChanges::new();
        for outgoing in pending {
            map.entry(outgoing.change.id.clone())
                .or_default()
                .push(outgoing.change);
        }
        Ok(map)
    }
}

fn last_queue_id(queued: &QueuedChanges, id: &RecordId) -> Option<u64> {
    let last_change = queued.get(id)?.last()?;
    Some(last_change.local_revision)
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
            result = push_trigger.recv() => match result {
                Ok(record_id) => {
                    debug!("Received sync trigger for record id {:?}", record_id);
                    let pull = pull_trigger.has_changed().unwrap_or(false);
                    return (pull, INITIAL_BACKOFF);
                }
                Err(broadcast::error::RecvError::Closed) => {
                    debug!("Push sync trigger channel closed");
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
mod tests {
    use super::{INITIAL_BACKOFF, is_same_server, next_trigger};
    use crate::sync::proto::{
        GetLockReply, GetLockRequest, ListChangesReply, ListChangesRequest, ListenChangesRequest,
        Notification, SetLockReply, SetLockRequest, SetRecordReply, SetRecordRequest,
        SetRecordStatus,
    };
    use crate::sync::storage::{self, MockSyncStorage};
    use crate::sync::{
        IncomingChange, MockNewRecordHandler, MockSyncSigner, MockSyncerClient, NewRecordHandler,
        OutgoingChange, Record, RecordId, RecordOutcome, SigningClient, SyncProcessor,
        SyncerClient,
    };

    use anyhow::anyhow;
    use mockall::{
        Sequence,
        predicate::{always, eq},
    };
    use platform_utils::{time::Instant, tokio};
    use std::collections::HashMap;
    use std::sync::{Arc, atomic::Ordering};
    use std::time::Duration;
    use tokio::sync::{Mutex, Semaphore, broadcast, mpsc, watch};
    use tonic::{Status, Streaming};

    // Helper function to create test records
    fn create_record(id_type: &str, id_data: &str, revision: u64) -> crate::sync::storage::Record {
        crate::sync::storage::Record {
            id: RecordId::new(id_type, id_data),
            revision,
            schema_version: "0.2.6".to_string(),
            data: HashMap::new(),
        }
    }

    fn create_record_with_schema(
        id_type: &str,
        id_data: &str,
        revision: u64,
        schema_version: &str,
    ) -> crate::sync::storage::Record {
        crate::sync::storage::Record {
            id: RecordId::new(id_type, id_data),
            revision,
            schema_version: schema_version.to_string(),
            data: HashMap::new(),
        }
    }

    // Helper function to create test outgoing changes
    fn create_outgoing_change(
        id_type: &str,
        id_data: &str,
        revision: u64,
    ) -> crate::sync::storage::OutgoingChange {
        let change = crate::sync::storage::RecordChange {
            id: RecordId::new(id_type, id_data),
            schema_version: "0.2.6".to_string(),
            updated_fields: HashMap::new(),
            local_revision: revision,
        };

        crate::sync::storage::OutgoingChange {
            change,
            parent: None,
        }
    }

    // Helper to create a SigningClient with mocks
    fn create_signing_client(
        client: impl SyncerClient + 'static,
        mut signer: MockSyncSigner,
    ) -> SigningClient {
        // Setup default expectations for the signer methods with .returning() to handle any number of calls

        // For sign_ecdsa_recoverable, which is used in sign_message for all client requests
        // The method needs to return a byte array that will be zbase32 encoded
        signer
            .expect_sign_ecdsa_recoverable()
            .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f])); // Return dummy signature

        // For encrypt_ecies, which is used when encrypting record data in set_record
        // This should take the input data and return an "encrypted" version
        signer.expect_encrypt_ecies().returning(|data| {
            // In a real implementation, this would encrypt the data
            // For testing, we'll just prepend a marker to simulate encryption
            let mut encrypted = vec![0xE5, 0xE5]; // "Encryption" marker
            encrypted.extend_from_slice(&data);
            Ok(encrypted)
        });

        // For decrypt_ecies, which is used when decrypting record data in map_record
        // This needs to return a valid SyncData JSON that can be deserialized
        signer.expect_decrypt_ecies().returning(|data| {
            // In tests with empty data or if it starts with our marker
            if data.is_empty() || (data.len() >= 2 && data[0] == 0xE5 && data[1] == 0xE5) {
                // Return a valid SyncData JSON that can be parsed
                let sync_data = r#"{"id":{"type":"test","data_id":"123"},"data":{}}"#;
                Ok(sync_data.as_bytes().to_vec())
            } else {
                // For other data, just pass through (assume it's already valid JSON)
                Ok(data)
            }
        });

        SigningClient::new(
            Arc::new(client),
            Arc::new(signer),
            "test-client-id".to_string(),
        )
    }

    fn create_processor(
        storage: MockSyncStorage,
        handler: MockNewRecordHandler,
        client: MockSyncerClient,
    ) -> SyncProcessor {
        SyncProcessor::new(
            create_signing_client(client, MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(handler),
            Arc::new(storage),
        )
    }

    /// Skips the check of the server, which the first pull does otherwise.
    fn checked(processor: SyncProcessor) -> SyncProcessor {
        processor.server_checked.store(true, Ordering::Relaxed);
        processor
    }

    #[macros::async_test_all]
    async fn test_prepare_without_outgoing_record() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_latest_outgoing_change()
            .times(1)
            .returning(|| Ok(None));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

        // Execute
        let result = sync_processor.prepare(false).await;

        // Verify
        assert!(result.is_ok());
    }

    #[macros::async_test_all]
    async fn test_prepare_replays_latest_outgoing_record() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_latest_outgoing_change()
            .times(1)
            .returning(move || Ok(Some(test_change.clone())));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_replay_outgoing_change()
            .times(1)
            .returning(|_| Ok(()));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel(10);
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor =
            SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

        // Execute
        let result = sync_processor.prepare(false).await;

        // Verify
        assert!(result.is_ok());
    }

    #[macros::async_test_all]
    async fn test_prepare_fails_when_replay_fails() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_latest_outgoing_change()
            .times(1)
            .returning(move || Ok(Some(test_change.clone())));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_replay_outgoing_change()
            .times(1)
            .returning(|_| Err(anyhow!("Handler error")));

        let (_tx, rx) = broadcast::channel(10);
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor =
            SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

        // Execute
        let result = sync_processor.prepare(false).await;

        // Verify
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().to_string(), "Handler error");
    }

    #[macros::async_test_all]
    async fn test_push_sync_once_no_pending_changes() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.push_sync_once(true).await;

        // Verify
        assert!(result.is_ok());
    }

    #[macros::async_test_all]
    async fn test_push_sync_once_with_pending_changes() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![test_change.clone()]));

        let mut mock_client = MockSyncerClient::new();
        mock_client.expect_set_record().times(1).returning(|_| {
            Ok(crate::sync::proto::SetRecordReply {
                status: crate::sync::proto::SetRecordStatus::Success as i32,
                new_revision: 1,
            })
        });

        mock_storage
            .expect_complete_outgoing_sync()
            .times(1)
            .returning(|_, _| Ok(()));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(mock_client, MockSyncSigner::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.push_sync_once(true).await;

        // Verify
        assert!(result.is_ok());
    }

    #[macros::async_test_all]
    async fn test_push_sync_once_client_failure() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![test_change.clone()]));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let mut mock_client = MockSyncerClient::new();
        mock_client
            .expect_set_record()
            .times(1)
            .returning(|_| Err(anyhow!("Network error")));

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(mock_client, MockSyncSigner::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.push_sync_once(true).await;

        // Verify
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().to_string(), "Network error");
    }

    #[macros::async_test_all]
    async fn test_push_sync_once_unknown_status_keeps_change_queued() {
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![test_change.clone()]));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        mock_storage.expect_complete_outgoing_sync().times(0);

        let mut mock_client = MockSyncerClient::new();
        mock_client.expect_set_record().times(1).returning(|_| {
            Ok(crate::sync::proto::SetRecordReply {
                status: 99,
                new_revision: 1,
            })
        });

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(mock_client, MockSyncSigner::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        let result = sync_processor.push_sync_once(true).await;

        assert!(result.is_err());
    }

    #[macros::async_test_all]
    async fn test_pull_sync_once_no_changes() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_last_revision()
            .times(1)
            .returning(|| Ok(5));

        let mut mock_client = MockSyncerClient::new();
        mock_client.expect_list_changes().times(1).returning(|_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: Vec::new(),
            })
        });

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(mock_client, MockSyncSigner::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.pull_sync_once().await;

        // Verify
        assert!(result.is_ok());
    }

    #[macros::async_test_all]
    async fn test_pull_sync_once_with_changes() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_last_revision()
            .times(1)
            .returning(|| Ok(5));

        // Create a dummy proto record
        let proto_record = crate::sync::proto::Record {
            id: "test:123".to_string(),
            revision: 6,
            schema_version: "0.2.6".to_string(),
            data: Vec::new(),
        };

        let mut mock_client = MockSyncerClient::new();
        mock_client
            .expect_list_changes()
            .times(1)
            .returning(move |_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: vec![proto_record.clone()],
                })
            });

        // Simulate successful decryption in the signer - explicitly setting expectation
        let mut mock_signer = MockSyncSigner::new();
        mock_signer
            .expect_sign_ecdsa_recoverable()
            .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

        mock_signer
            .expect_decrypt_ecies()
            .times(1) // Exactly one call expected for this test
            .returning(|_| {
                // Create a valid JSON for SyncData
                let sync_data = r#"{"id":{"type":"test","data_id":"123"},"data":{}}"#;
                Ok(sync_data.as_bytes().to_vec())
            });

        mock_storage
            .expect_insert_incoming_records()
            .times(1)
            .returning(|_| Ok(()));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());
        let client = create_signing_client(mock_client, mock_signer);

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.pull_sync_once().await;

        // Verify
        assert!(result.is_ok());
    }

    #[macros::async_test_all]
    async fn test_pull_sync_once_local_with_incoming_changes() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();

        // Create test records
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record("test", "123", 6),
            old_state: Some(create_record("test", "123", 5)),
        };

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_update_record_from_incoming()
            .times(1)
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .returning(|_| Ok(RecordOutcome::Completed));

        mock_storage
            .expect_delete_incoming_record()
            .times(1)
            .returning(|_| Ok(()));

        let (_tx, rx) = broadcast::channel(10);
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor =
            SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

        // Execute
        let result = sync_processor.pull_sync_once_local().await;

        // Verify
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn test_pull_sync_once_local_handler_error() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();

        // Create test records
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record("test", "123", 6),
            old_state: Some(create_record("test", "123", 5)),
        };

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_update_record_from_incoming()
            .times(1)
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .returning(|_| Err(anyhow!("Handler error")));

        // No delete call because the handler failed

        let (_tx, rx) = broadcast::channel(10);
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor =
            SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

        // Execute
        let result = sync_processor.pull_sync_once_local().await;

        // Verify
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 0);
    }

    #[macros::async_test_all]
    async fn test_pull_sync_once_local_deferred_record_kept_for_retry() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();

        // Existing revision equals incoming revision: record was already persisted in sync_state,
        // and should only be retried in the relational handler.
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record("test", "123", 6),
            old_state: Some(create_record("test", "123", 6)),
        };

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        // No state update should happen when the incoming revision is already reflected.
        mock_storage.expect_update_record_from_incoming().times(0);

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .returning(|_| Ok(RecordOutcome::Deferred));

        // Deferred records should remain in sync_incoming for future retries.
        mock_storage.expect_delete_incoming_record().times(0);

        let (_tx, rx) = broadcast::channel(10);
        let client = create_signing_client(MockSyncerClient::new(), MockSyncSigner::new());

        let sync_processor =
            SyncProcessor::new(client, rx, Arc::new(mock_handler), Arc::new(mock_storage));

        // Execute
        let result = sync_processor.pull_sync_once_local().await;

        // Verify
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), 0);
    }

    #[macros::async_test_all]
    async fn test_push_sync_once_defers_records_with_pending_incoming() {
        // Setup: two outgoing changes, one has a matching pending incoming record
        let deferred_change = create_outgoing_change("test", "123", 1);
        let pushable_change = create_outgoing_change("test", "456", 2);

        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![deferred_change.clone(), pushable_change.clone()]));

        // Return a pending incoming record for "test"/"123" — this should cause
        // the outgoing push for that record to be deferred.
        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| {
                Ok(vec![storage::IncomingChange {
                    new_state: storage::Record {
                        id: RecordId::new("test", "123"),
                        revision: 5,
                        schema_version: "0.2.6".to_string(),
                        data: HashMap::new(),
                    },
                    old_state: None,
                }])
            });

        mock_storage
            .expect_complete_outgoing_sync()
            .times(1)
            .withf(|record, local_revision| {
                record.id.r#type == "test" && record.id.data_id == "456" && *local_revision == 2
            })
            .returning(|_, _| Ok(()));

        let mut mock_client = MockSyncerClient::new();
        mock_client.expect_set_record().times(1).returning(|_| {
            Ok(crate::sync::proto::SetRecordReply {
                status: crate::sync::proto::SetRecordStatus::Success as i32,
                new_revision: 11,
            })
        });

        let sync_processor = checked(SyncProcessor::new(
            create_signing_client(mock_client, MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(MockNewRecordHandler::new()),
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.push_sync_once(true).await;

        // Verify: only the non-conflicting record was pushed
        assert_eq!(result.unwrap(), Some(1));
    }

    #[macros::async_test_all]
    async fn test_sync_step_skips_outgoing_when_pull_fails() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_last_revision()
            .times(1)
            .returning(|| Ok(5));
        mock_storage.expect_get_pending_outgoing_changes().times(0);

        let mut mock_client = MockSyncerClient::new();
        mock_client
            .expect_list_changes()
            .times(1)
            .returning(|_| Err(anyhow!("pull failed")));
        mock_client.expect_set_record().times(0);

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_sync_failed()
            .times(1)
            .returning(|| ());
        let sync_processor = checked(SyncProcessor::new(
            create_signing_client(mock_client, MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(mock_handler),
            Arc::new(mock_storage),
        ));

        // Execute
        let error = sync_processor.sync_step(true).await.unwrap_err();

        // Verify
        assert_eq!(error.to_string(), "pull failed");
    }

    #[macros::async_test_all]
    #[allow(clippy::too_many_lines)]
    async fn test_upgrade_recovery_flow_defers_then_advances_cursor_then_applies() {
        // Phase 1: old client defers incompatible record and keeps it in incoming storage.
        let mut old_storage = MockSyncStorage::new();
        let initial_incoming = crate::sync::storage::IncomingChange {
            new_state: create_record_with_schema("FutureType", "abc", 6, "2.0.0"),
            old_state: None,
        };
        let deferred_retry_incoming = crate::sync::storage::IncomingChange {
            new_state: create_record_with_schema("FutureType", "abc", 6, "2.0.0"),
            old_state: Some(create_record_with_schema("FutureType", "abc", 6, "2.0.0")),
        };

        let mut revision_seq = Sequence::new();
        old_storage
            .expect_get_last_revision()
            .times(1)
            .in_sequence(&mut revision_seq)
            .return_once(|| Ok(5));
        old_storage
            .expect_get_last_revision()
            .times(1)
            .in_sequence(&mut revision_seq)
            .return_once(|| Ok(6));

        old_storage
            .expect_insert_incoming_records()
            .times(1)
            .returning(|_| Ok(()));

        let mut incoming_seq = Sequence::new();
        old_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .in_sequence(&mut incoming_seq)
            .return_once(move |_| Ok(vec![initial_incoming]));
        old_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .in_sequence(&mut incoming_seq)
            .return_once(move |_| Ok(vec![deferred_retry_incoming]));
        old_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));
        old_storage
            .expect_update_record_from_incoming()
            .times(1)
            .returning(|_| Ok(()));
        old_storage.expect_delete_incoming_record().times(0);

        let mut old_handler = MockNewRecordHandler::new();
        old_handler
            .expect_on_incoming_change()
            .times(2)
            .returning(|_| Ok(RecordOutcome::Deferred));

        let mut old_client = MockSyncerClient::new();
        let mut list_changes_seq = Sequence::new();
        let proto_record = crate::sync::proto::Record {
            id: "future:abc".to_string(),
            revision: 6,
            schema_version: "2.0.0".to_string(),
            data: Vec::new(),
        };
        old_client
            .expect_list_changes()
            .times(1)
            .withf(|req| req.since_revision == 5)
            .in_sequence(&mut list_changes_seq)
            .return_once(move |_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: vec![proto_record],
                })
            });
        old_client
            .expect_list_changes()
            .times(1)
            .withf(|req| req.since_revision == 6)
            .in_sequence(&mut list_changes_seq)
            .return_once(|_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: Vec::new(),
                })
            });

        let old_processor = checked(SyncProcessor::new(
            create_signing_client(old_client, MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(old_handler),
            Arc::new(old_storage),
        ));

        let first_pull = old_processor.pull_sync_once().await.unwrap();
        let second_pull = old_processor.pull_sync_once().await.unwrap();
        assert_eq!(first_pull, Some(0));
        assert_eq!(second_pull, Some(0));

        // Phase 2: upgraded client can now apply and remove previously deferred row.
        let mut upgraded_storage = MockSyncStorage::new();
        let deferred_for_upgrade = crate::sync::storage::IncomingChange {
            new_state: create_record_with_schema("FutureType", "abc", 6, "2.0.0"),
            old_state: Some(create_record_with_schema("FutureType", "abc", 6, "2.0.0")),
        };
        upgraded_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .return_once(move |_| Ok(vec![deferred_for_upgrade]));
        upgraded_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));
        upgraded_storage
            .expect_update_record_from_incoming()
            .times(0);
        upgraded_storage
            .expect_delete_incoming_record()
            .times(1)
            .returning(|_| Ok(()));

        let mut upgraded_handler = MockNewRecordHandler::new();
        upgraded_handler
            .expect_on_incoming_change()
            .times(1)
            .returning(|_| Ok(RecordOutcome::Completed));

        let upgraded_processor = SyncProcessor::new(
            create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(upgraded_handler),
            Arc::new(upgraded_storage),
        );

        let applied_count = upgraded_processor.pull_sync_once_local().await.unwrap();
        assert_eq!(applied_count, 1);
    }

    #[macros::async_test_all]
    async fn test_prepare_resets_last_and_without_network() {
        let mut storage = MockSyncStorage::new();
        let mut sequence = Sequence::new();
        storage
            .expect_get_latest_outgoing_change()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|| Ok(None));
        storage
            .expect_get_incoming_records()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_reset_sync_state()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|| Ok(()));

        let processor = create_processor(
            storage,
            MockNewRecordHandler::new(),
            MockSyncerClient::new(),
        );

        processor.prepare(true).await.unwrap();
    }

    /// The reset would delete the stored records that were not applied.
    #[macros::async_test_all]
    async fn test_prepare_does_not_reset_when_stored_records_cannot_be_read() {
        let mut storage = MockSyncStorage::new();
        storage
            .expect_get_latest_outgoing_change()
            .returning(|| Ok(None));
        storage.expect_get_incoming_records().returning(|_| {
            Err(storage::SyncStorageError::Implementation(
                "disk error".to_string(),
            ))
        });
        storage.expect_reset_sync_state().never();
        let processor = create_processor(
            storage,
            MockNewRecordHandler::new(),
            MockSyncerClient::new(),
        );

        processor.prepare(true).await.unwrap_err();
        processor.prepare(false).await.unwrap();
    }

    #[macros::async_test_all]
    async fn test_prepare_does_not_fail_when_applying_stored_records_fails() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let pending_incoming = crate::sync::storage::IncomingChange {
            new_state: create_record("test", "123", 3),
            old_state: Some(create_record("test", "123", 2)),
        };

        // For ensure_outgoing_record_committed (succeeds)
        mock_storage
            .expect_get_latest_outgoing_change()
            .times(1)
            .returning(|| Ok(None));

        // For pull_sync_once_local (handler fails)
        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![pending_incoming.clone()]));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_update_record_from_incoming()
            .times(1)
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .returning(|_| Err(anyhow!("incoming failed")));

        let processor = create_processor(mock_storage, mock_handler, MockSyncerClient::new());

        processor.prepare(false).await.unwrap();
    }

    #[macros::async_test_all]
    async fn test_sync_loop_handles_push_trigger() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();

        // For initial pull_sync_once
        mock_storage
            .expect_get_last_revision()
            .times(1)
            .returning(|| Ok(0));

        // For initial pull + push_sync_batch after the trigger (checks for pending incoming)
        mock_storage
            .expect_get_incoming_records()
            .times(2)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        // For push_sync_once
        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        // Nothing is queued at startup
        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| {
                Ok(vec![storage::OutgoingChange {
                    parent: None,
                    change: storage::RecordChange {
                        id: RecordId {
                            r#type: "test".to_string(),
                            data_id: "123".to_string(),
                        },
                        schema_version: "1.0.0".to_string(),
                        updated_fields: [("field".to_string(), "\"value\"".to_string())].into(),
                        local_revision: 1,
                    },
                }])
            });

        mock_storage
            .expect_complete_outgoing_sync()
            .times(1)
            .returning(|_, _| Ok(()));

        let (tx, rx) = broadcast::channel::<RecordId>(10);
        let mut mock_handler = MockNewRecordHandler::new();
        // Initial pull + push sync
        mock_handler
            .expect_on_sync_completed()
            .times(2)
            .returning(|_, _| Ok(()));
        let mock_handler = Arc::new(mock_handler);
        let mut syncer_client = MockSyncerClient::new();
        // Initial pull
        syncer_client.expect_list_changes().times(1).returning(|_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: Vec::new(),
            })
        });
        syncer_client.expect_set_record().times(1).returning(|_| {
            Ok(SetRecordReply {
                ..Default::default()
            })
        });
        let client = create_signing_client(syncer_client, MockSyncSigner::new());

        let sync_processor = Arc::new(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        let (shutdown_tx, shutdown_rx) = watch::channel(());
        let (_pull_trigger_sender, pull_trigger) = watch::channel(());

        // Start the sync loop in a separate task
        let sync_processor_clone = sync_processor.clone();
        let task_handle = tokio::spawn(async move {
            sync_processor_clone
                .sync_loop(shutdown_rx, pull_trigger)
                .await;
        });

        // Wait a bit to ensure the loop is listening to changes
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Send a push trigger
        tx.send(RecordId::new("test", "123")).unwrap();

        // Allow time for processing
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Shutdown and cleanup
        let _ = shutdown_tx.send(());
        tokio::time::timeout(Duration::from_millis(500), task_handle)
            .await
            .unwrap()
            .unwrap();
    }

    #[macros::async_test_all]
    async fn test_sync_loop_handles_pull_trigger() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();

        // For initial pull_sync_once + triggered pull_sync_once
        mock_storage
            .expect_get_last_revision()
            .times(2)
            .returning(|| Ok(0));

        let mut mock_client = MockSyncerClient::new();
        // Initial pull + triggered pull
        mock_client.expect_list_changes().times(2).returning(|_| {
            Ok(crate::sync::proto::ListChangesReply {
                changes: Vec::new(),
            })
        });

        // Initial pull + triggered pull
        mock_storage
            .expect_get_incoming_records()
            .times(2)
            .returning(|_| Ok(Vec::new()));

        // For push_sync_once after each pull
        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));
        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(2)
            .returning(|_| Ok(Vec::new()));

        let (_tx, rx) = broadcast::channel::<RecordId>(10);
        let mut mock_handler = MockNewRecordHandler::new();
        // Initial pull + triggered pull
        mock_handler
            .expect_on_sync_completed()
            .times(2)
            .returning(|_, _| Ok(()));
        let mock_handler = Arc::new(mock_handler);
        let client = create_signing_client(mock_client, MockSyncSigner::new());

        let sync_processor = Arc::new(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        let (shutdown_tx, shutdown_rx) = watch::channel(());
        let (pull_tx, pull_trigger) = watch::channel(());

        // Start the sync loop in a separate task
        let sync_processor_clone = sync_processor.clone();
        let task_handle = tokio::spawn(async move {
            sync_processor_clone
                .sync_loop(shutdown_rx, pull_trigger)
                .await;
        });

        // Send a pull trigger
        let _ = pull_tx.send(());

        // Allow time for processing
        tokio::time::sleep(Duration::from_millis(100)).await;

        // Shutdown and cleanup
        let _ = shutdown_tx.send(());
        tokio::time::timeout(Duration::from_millis(500), task_handle)
            .await
            .unwrap()
            .unwrap();
    }

    #[macros::async_test_all]
    async fn test_sync_signer_encryption_failure() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![test_change.clone()]));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let mock_client = MockSyncerClient::new();

        // Create mock signer that fails on encryption
        let mut mock_signer = MockSyncSigner::new();
        mock_signer
            .expect_encrypt_ecies()
            .times(1)
            .returning(|_| Err(anyhow!("Encryption failure")));

        mock_signer
            .expect_sign_ecdsa_recoverable()
            .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

        let client = create_signing_client(mock_client, mock_signer);

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.push_sync_once(true).await;

        // Verify
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().to_string(), "Encryption failure");
    }

    #[macros::async_test_all]
    async fn test_sync_signer_decryption_failure() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_last_revision()
            .times(1)
            .returning(|| Ok(5));

        // Create a dummy proto record
        let proto_record = crate::sync::proto::Record {
            id: "test:123".to_string(),
            revision: 6,
            schema_version: "0.2.6".to_string(),
            data: vec![1, 2, 3, 4], // Some non-empty data
        };

        let mut mock_client = MockSyncerClient::new();
        mock_client
            .expect_list_changes()
            .times(1)
            .returning(move |_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: vec![proto_record.clone()],
                })
            });

        // Simulate decryption failure in the signer
        let mut mock_signer = MockSyncSigner::new();
        mock_signer
            .expect_sign_ecdsa_recoverable()
            .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

        mock_signer
            .expect_decrypt_ecies()
            .times(1)
            .returning(|_| Err(anyhow!("Decryption failure")));

        let client = create_signing_client(mock_client, mock_signer);

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());

        let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

        // Execute
        let result = sync_processor.pull_sync_once().await;

        // Verify
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().to_string(), "Decryption failure");
    }

    #[macros::async_test_all]
    async fn test_sync_signer_invalid_json_after_decryption() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        mock_storage
            .expect_get_last_revision()
            .times(1)
            .returning(|| Ok(5));

        // Create a dummy proto record
        let proto_record = crate::sync::proto::Record {
            id: "test:123".to_string(),
            revision: 6,
            schema_version: "0.2.6".to_string(),
            data: vec![1, 2, 3, 4], // Some non-empty data
        };

        let mut mock_client = MockSyncerClient::new();
        mock_client
            .expect_list_changes()
            .times(1)
            .returning(move |_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: vec![proto_record.clone()],
                })
            });

        // Simulate successful decryption but with invalid JSON
        let mut mock_signer = MockSyncSigner::new();
        mock_signer
            .expect_sign_ecdsa_recoverable()
            .returning(|_| Ok(vec![0x1a, 0x2b, 0x3c, 0x4d, 0x5e, 0x6f]));

        mock_signer.expect_decrypt_ecies().times(1).returning(|_| {
            // Return invalid JSON that will fail to parse as SyncData
            let invalid_json = r#"{"not_valid_sync_data": true}"#;
            Ok(invalid_json.as_bytes().to_vec())
        });

        let client = create_signing_client(mock_client, mock_signer);

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());

        let sync_processor = SyncProcessor::new(client, rx, mock_handler, Arc::new(mock_storage));

        // Execute
        let result = sync_processor.pull_sync_once().await;

        // Verify
        assert!(result.is_err());
        // The error should be related to JSON deserialization
        assert!(result.unwrap_err().to_string().contains("missing field"));
    }

    #[macros::async_test_all]
    async fn test_signing_failure() {
        // Setup
        let mut mock_storage = MockSyncStorage::new();
        let test_change = create_outgoing_change("test", "123", 1);

        mock_storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .times(1)
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![test_change.clone()]));

        mock_storage
            .expect_get_incoming_records()
            .times(1)
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        let mock_client = MockSyncerClient::new();

        // Create mock signer that fails on signing
        let mut mock_signer = MockSyncSigner::new();
        mock_signer.expect_encrypt_ecies().times(1).returning(Ok);

        mock_signer
            .expect_sign_ecdsa_recoverable()
            .times(1)
            .returning(|_| Err(anyhow!("Signing failure")));

        let client = create_signing_client(mock_client, mock_signer);

        let (_tx, rx) = broadcast::channel(10);
        let mock_handler = Arc::new(MockNewRecordHandler::new());

        let sync_processor = checked(SyncProcessor::new(
            client,
            rx,
            mock_handler,
            Arc::new(mock_storage),
        ));

        // Execute
        let result = sync_processor.push_sync_once(true).await;

        // Verify
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().to_string(), "Signing failure");
    }

    // Helper to create an outgoing change with specific fields
    fn create_outgoing_change_with_fields(
        id_type: &str,
        id_data: &str,
        local_revision: u64,
        fields: HashMap<String, String>,
    ) -> crate::sync::storage::OutgoingChange {
        let change = crate::sync::storage::RecordChange {
            id: RecordId::new(id_type, id_data),
            schema_version: "1.0.0".to_string(),
            updated_fields: fields,
            local_revision,
        };
        crate::sync::storage::OutgoingChange {
            change,
            parent: None,
        }
    }

    // Helper to create an incoming record with specific data fields
    fn create_record_with_data(
        id_type: &str,
        id_data: &str,
        revision: u64,
        data: HashMap<String, String>,
    ) -> crate::sync::storage::Record {
        crate::sync::storage::Record {
            id: RecordId::new(id_type, id_data),
            revision,
            schema_version: "1.0.0".to_string(),
            data,
        }
    }

    #[macros::async_test_all]
    async fn test_pull_merge_no_pending_outgoing_sees_raw_incoming() {
        let mut mock_storage = MockSyncStorage::new();

        let mut data = HashMap::new();
        data.insert("name".to_string(), "\"Alice\"".to_string());
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record_with_data("Contact", "c1", 5, data),
            old_state: None,
        };

        mock_storage
            .expect_get_incoming_records()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(|_| Ok(Vec::new()));

        mock_storage
            .expect_update_record_from_incoming()
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .withf(|change| {
                change.new_state.data.get("name") == Some(&serde_json::json!("Alice"))
                    && !change.new_state.data.contains_key("deleted_at")
            })
            .returning(|_| Ok(RecordOutcome::Completed));

        mock_storage
            .expect_delete_incoming_record()
            .returning(|_| Ok(()));

        let sync_processor = SyncProcessor::new(
            create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(mock_handler),
            Arc::new(mock_storage),
        );

        let result = sync_processor.pull_sync_once_local().await;
        assert_eq!(result.unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn test_pull_merge_one_pending_outgoing_overlays_fields() {
        let mut mock_storage = MockSyncStorage::new();

        let mut incoming_data = HashMap::new();
        incoming_data.insert("name".to_string(), "\"Alice\"".to_string());
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record_with_data("Contact", "c1", 5, incoming_data),
            old_state: None,
        };

        let mut outgoing_fields = HashMap::new();
        outgoing_fields.insert("deleted_at".to_string(), "1234567890".to_string());
        let outgoing = create_outgoing_change_with_fields("Contact", "c1", 1, outgoing_fields);

        mock_storage
            .expect_get_incoming_records()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        let outgoing_clone = outgoing.clone();
        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![outgoing_clone.clone()]));

        mock_storage
            .expect_update_record_from_incoming()
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .withf(|change| {
                // Handler should see both the original incoming field and the overlaid outgoing field
                change.new_state.data.get("name") == Some(&serde_json::json!("Alice"))
                    && change.new_state.data.get("deleted_at")
                        == Some(&serde_json::json!(1_234_567_890))
            })
            .returning(|_| Ok(RecordOutcome::Completed));

        mock_storage
            .expect_delete_incoming_record()
            .returning(|_| Ok(()));

        let sync_processor = SyncProcessor::new(
            create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(mock_handler),
            Arc::new(mock_storage),
        );

        let result = sync_processor.pull_sync_once_local().await;
        assert_eq!(result.unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn test_pull_merge_multiple_pending_outgoing_applied_in_order() {
        let mut mock_storage = MockSyncStorage::new();

        let mut incoming_data = HashMap::new();
        incoming_data.insert("name".to_string(), "\"Alice\"".to_string());
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record_with_data("Contact", "c1", 5, incoming_data),
            old_state: None,
        };

        // First outgoing change: sets name to Bob (local_revision=1)
        let mut fields1 = HashMap::new();
        fields1.insert("name".to_string(), "\"Bob\"".to_string());
        let outgoing1 = create_outgoing_change_with_fields("Contact", "c1", 1, fields1);

        // Second outgoing change: sets name to Charlie (local_revision=2) — should win
        let mut fields2 = HashMap::new();
        fields2.insert("name".to_string(), "\"Charlie\"".to_string());
        let outgoing2 = create_outgoing_change_with_fields("Contact", "c1", 2, fields2);

        mock_storage
            .expect_get_incoming_records()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        // Return outgoing changes in reverse order to verify sorting
        let out1 = outgoing1.clone();
        let out2 = outgoing2.clone();
        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![out2.clone(), out1.clone()]));

        mock_storage
            .expect_update_record_from_incoming()
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .withf(|change| {
                // After sorting by local_revision and applying in order,
                // the second change (Charlie) should overwrite the first (Bob)
                change.new_state.data.get("name") == Some(&serde_json::json!("Charlie"))
            })
            .returning(|_| Ok(RecordOutcome::Completed));

        mock_storage
            .expect_delete_incoming_record()
            .returning(|_| Ok(()));

        let sync_processor = SyncProcessor::new(
            create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(mock_handler),
            Arc::new(mock_storage),
        );

        let result = sync_processor.pull_sync_once_local().await;
        assert_eq!(result.unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn test_pull_merge_different_record_id_no_merge() {
        let mut mock_storage = MockSyncStorage::new();

        let mut incoming_data = HashMap::new();
        incoming_data.insert("name".to_string(), "\"Alice\"".to_string());
        let incoming_record = crate::sync::storage::IncomingChange {
            new_state: create_record_with_data("Contact", "c1", 5, incoming_data),
            old_state: None,
        };

        // Outgoing change for a DIFFERENT RecordId — should NOT be merged
        let mut fields = HashMap::new();
        fields.insert("deleted_at".to_string(), "999".to_string());
        let outgoing = create_outgoing_change_with_fields("Contact", "c2", 1, fields);

        mock_storage
            .expect_get_incoming_records()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![incoming_record.clone()]));

        let outgoing_clone = outgoing.clone();
        mock_storage
            .expect_get_pending_outgoing_changes()
            .with(eq(u32::MAX))
            .returning(move |_| Ok(vec![outgoing_clone.clone()]));

        mock_storage
            .expect_update_record_from_incoming()
            .returning(|_| Ok(()));

        let mut mock_handler = MockNewRecordHandler::new();
        mock_handler
            .expect_on_incoming_change()
            .times(1)
            .withf(|change| {
                // No merge: handler sees raw incoming without deleted_at
                change.new_state.data.get("name") == Some(&serde_json::json!("Alice"))
                    && !change.new_state.data.contains_key("deleted_at")
            })
            .returning(|_| Ok(RecordOutcome::Completed));

        mock_storage
            .expect_delete_incoming_record()
            .returning(|_| Ok(()));

        let sync_processor = SyncProcessor::new(
            create_signing_client(MockSyncerClient::new(), MockSyncSigner::new()),
            broadcast::channel(10).1,
            Arc::new(mock_handler),
            Arc::new(mock_storage),
        );

        let result = sync_processor.pull_sync_once_local().await;
        assert_eq!(result.unwrap(), 1);
    }

    fn create_contact(revision: u64, name: &str) -> storage::Record {
        let data = HashMap::from([("name".to_string(), format!("\"{name}\""))]);
        create_record_with_data("Contact", "c1", revision, data)
    }

    /// Storage that holds one record at revision 0, with the server's copy at
    /// revision 7 waiting to be merged with it, and no queued changes.
    fn storage_with_unmerged_record() -> MockSyncStorage {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_incoming_records().returning(|_| {
            Ok(vec![storage::IncomingChange {
                new_state: create_contact(7, "Server"),
                old_state: Some(create_contact(0, "Local")),
            }])
        });
        storage
            .expect_get_sync_records()
            .with(eq(0))
            .returning(|_| Ok(vec![create_contact(0, "Local")]));
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage
    }

    fn expect_local_win(handler: &mut MockNewRecordHandler) {
        handler.expect_merge_unsynced().returning(|local, remote| {
            Some(Record {
                revision: remote.revision,
                ..local.clone()
            })
        });
    }

    fn expect_push(client: &mut MockSyncerClient, parent_revision: u64, new_revision: u64) {
        client
            .expect_set_record()
            .times(1)
            .withf(move |req| req.record.as_ref().unwrap().revision == parent_revision)
            .returning(move |_| {
                Ok(SetRecordReply {
                    status: crate::sync::proto::SetRecordStatus::Success as i32,
                    new_revision,
                })
            });
    }

    #[macros::async_test_all]
    async fn failed_merge_is_not_pushed() {
        for outcome in [None, Some(RecordOutcome::Deferred)] {
            let mut storage = storage_with_unmerged_record();
            storage
                .expect_update_record_from_incoming()
                .returning(|_| Ok(()));
            let mut handler = MockNewRecordHandler::new();
            expect_local_win(&mut handler);
            handler
                .expect_on_incoming_change()
                .times(1)
                .returning(move |_| outcome.ok_or_else(|| anyhow!("Handler error")));
            let mut client = MockSyncerClient::new();
            client.expect_set_record().times(0);
            let processor = checked(create_processor(storage, handler, client));

            assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
            assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
        }
    }

    #[macros::async_test_all]
    async fn unreadable_server_copy_waits_for_an_upgrade() {
        let mut storage = storage_with_unmerged_record();
        storage.expect_update_record_from_incoming().times(0);
        storage.expect_delete_incoming_record().times(0);
        let mut handler = MockNewRecordHandler::new();
        handler
            .expect_merge_unsynced()
            .times(1)
            .returning(|_, _| None);
        handler.expect_on_incoming_change().times(0);
        let mut client = MockSyncerClient::new();
        client.expect_set_record().times(0);
        let processor = checked(create_processor(storage, handler, client));

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
        assert_eq!(processor.push_sync_once(true).await.unwrap(), None);

        let mut storage = storage_with_unmerged_record();
        storage
            .expect_update_record_from_incoming()
            .times(1)
            .withf(|record| record.revision == 0)
            .returning(|_| Ok(()));
        storage
            .expect_complete_outgoing_sync()
            .times(1)
            .withf(|record, local_revision| record.revision == 8 && *local_revision == 0)
            .returning(|_, _| Ok(()));
        storage
            .expect_delete_incoming_record()
            .times(1)
            .withf(|record| record.revision == 7)
            .returning(|_| Ok(()));
        let mut upgraded_handler = MockNewRecordHandler::new();
        expect_local_win(&mut upgraded_handler);
        upgraded_handler
            .expect_on_incoming_change()
            .times(1)
            .returning(|_| Ok(RecordOutcome::Completed));
        let mut client = MockSyncerClient::new();
        expect_push(&mut client, 7, 8);
        let processor = checked(create_processor(storage, upgraded_handler, client));

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
        assert_eq!(processor.push_sync_once(true).await.unwrap(), Some(1));
    }

    /// A reset puts a record this app could not apply at revision 0 on both sides.
    #[macros::async_test_all]
    async fn deferred_record_is_pushed_only_once_applied() {
        let mut storage = MockSyncStorage::new();
        let mut sequence = Sequence::new();
        for incoming_count in [1, 1, 1, 0] {
            storage
                .expect_get_incoming_records()
                .times(1)
                .in_sequence(&mut sequence)
                .returning(move |_| {
                    let change = storage::IncomingChange {
                        new_state: create_contact(0, "Local"),
                        old_state: Some(create_contact(0, "Local")),
                    };
                    Ok(vec![change; incoming_count])
                });
        }
        storage
            .expect_get_sync_records()
            .returning(|_| Ok(vec![create_contact(0, "Local")]));
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_delete_incoming_record()
            .times(1)
            .withf(|record| record.revision == 0)
            .returning(|_| Ok(()));
        storage
            .expect_complete_outgoing_sync()
            .times(1)
            .returning(|_, _| Ok(()));
        let mut handler = MockNewRecordHandler::new();
        let mut outcomes = vec![RecordOutcome::Completed, RecordOutcome::Deferred];
        handler
            .expect_on_incoming_change()
            .times(2)
            .returning(move |_| Ok(outcomes.pop().unwrap()));
        let mut client = MockSyncerClient::new();
        expect_push(&mut client, 0, 1);
        let processor = checked(create_processor(storage, handler, client));

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
        assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
        assert_eq!(processor.push_sync_once(true).await.unwrap(), Some(1));
    }

    /// Storage with queued changes 1 and 3 on record "a", and 2 on record "b".
    fn storage_with_changes_to_two_records(completed_ids: Vec<u64>) -> MockSyncStorage {
        let mut storage = MockSyncStorage::new();
        storage
            .expect_get_sync_records()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_get_incoming_records()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| {
                Ok(vec![
                    create_outgoing_change("test", "a", 1),
                    create_outgoing_change("test", "b", 2),
                    create_outgoing_change("test", "a", 3),
                ])
            });
        for id in completed_ids {
            storage
                .expect_complete_outgoing_sync()
                .times(1)
                .with(always(), eq(id))
                .returning(|_, _| Ok(()));
        }
        storage
    }

    fn refuse_record(client: &mut MockSyncerClient, data_id: &str, times: usize) {
        let id = RecordId::new("test", data_id).to_id_string();
        client
            .expect_set_record()
            .times(times)
            .withf(move |req| req.record.as_ref().is_some_and(|record| record.id == id))
            .returning(|_| Err(Status::invalid_argument("too large").into()));
    }

    #[macros::async_test_all]
    async fn refused_change_holds_back_only_its_record() {
        let mut client = MockSyncerClient::new();
        refuse_record(&mut client, "a", 1);
        expect_push(&mut client, 0, 1);
        let processor = checked(create_processor(
            storage_with_changes_to_two_records(vec![2]),
            MockNewRecordHandler::new(),
            client,
        ));

        assert_eq!(processor.push_sync_once(true).await.unwrap(), Some(1));
    }

    #[macros::async_test_all]
    async fn refused_change_is_sent_once() {
        let mut client = MockSyncerClient::new();
        refuse_record(&mut client, "a", 1);
        refuse_record(&mut client, "b", 1);
        let processor = checked(create_processor(
            storage_with_changes_to_two_records(vec![]),
            MockNewRecordHandler::new(),
            client,
        ));

        for _ in 0..2 {
            assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
        }
    }

    /// The server gives the same answer when the clock of the device is off.
    #[macros::async_test_all]
    async fn refused_change_is_not_skipped_without_a_pull() {
        let mut client = MockSyncerClient::new();
        refuse_record(&mut client, "a", 2);
        let processor = checked(create_processor(
            storage_with_changes_to_two_records(vec![]),
            MockNewRecordHandler::new(),
            client,
        ));

        for _ in 0..2 {
            processor.push_sync_once(false).await.unwrap_err();
        }
    }

    #[macros::async_test_all]
    async fn outdated_incoming_row_is_dropped() {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_incoming_records().returning(|_| {
            Ok(vec![storage::IncomingChange {
                new_state: create_contact(7, "Server"),
                old_state: Some(create_contact(9, "Local")),
            }])
        });
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_delete_incoming_record()
            .times(1)
            .withf(|record| record.revision == 7)
            .returning(|_| Ok(()));
        let processor = create_processor(
            storage,
            MockNewRecordHandler::new(),
            MockSyncerClient::new(),
        );

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
    }

    #[macros::async_test_all]
    async fn only_the_newest_incoming_revision_is_applied() {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_incoming_records().returning(|_| {
            Ok([6, 7]
                .map(|revision| storage::IncomingChange {
                    new_state: create_contact(revision, "Server"),
                    old_state: Some(create_contact(5, "Local")),
                })
                .to_vec())
        });
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_update_record_from_incoming()
            .times(1)
            .withf(|record| record.revision == 7)
            .returning(|_| Ok(()));
        storage
            .expect_delete_incoming_record()
            .times(2)
            .returning(|_| Ok(()));
        let mut handler = MockNewRecordHandler::new();
        handler
            .expect_on_incoming_change()
            .times(1)
            .withf(|change| change.new_state.revision == 7)
            .returning(|_| Ok(RecordOutcome::Completed));
        let processor = create_processor(storage, handler, MockSyncerClient::new());

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn local_win_is_stored_before_the_wallet_tables() {
        let mut storage = storage_with_unmerged_record();
        let mut handler = MockNewRecordHandler::new();
        expect_local_win(&mut handler);
        let mut sequence = Sequence::new();
        storage
            .expect_update_record_from_incoming()
            .times(1)
            .in_sequence(&mut sequence)
            .withf(|record| {
                record.revision == 0
                    && record.data.get("name").map(String::as_str) == Some("\"Local\"")
            })
            .returning(|_| Ok(()));
        handler
            .expect_on_incoming_change()
            .times(1)
            .in_sequence(&mut sequence)
            .withf(|change| change.new_state.data.get("name") == Some(&serde_json::json!("Local")))
            .returning(|_| Ok(RecordOutcome::Completed));
        let processor = create_processor(storage, handler, MockSyncerClient::new());

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
        // Waits for its push, and is not applied again.
        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
    }

    /// Storage with a record at revision 0, the incoming row a reset kept for it, and
    /// a newer server copy at revision 7.
    fn storage_with_kept_record() -> MockSyncStorage {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_incoming_records().returning(|_| {
            Ok([create_contact(0, "Local"), create_contact(7, "Server")]
                .map(|new_state| storage::IncomingChange {
                    new_state,
                    old_state: Some(create_contact(0, "Local")),
                })
                .to_vec())
        });
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage
    }

    #[macros::async_test_all]
    async fn kept_record_is_deleted_before_a_resolved_merge_is_stored() {
        let mut storage = storage_with_kept_record();
        let mut handler = MockNewRecordHandler::new();
        let mut sequence = Sequence::new();
        handler
            .expect_merge_unsynced()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|local, _| Some(local.clone()));
        storage
            .expect_delete_incoming_record()
            .times(1)
            .in_sequence(&mut sequence)
            .withf(|record| record.revision == 0)
            .returning(|_| Ok(()));
        storage
            .expect_update_record_from_incoming()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| Ok(()));
        handler
            .expect_on_incoming_change()
            .times(1)
            .in_sequence(&mut sequence)
            .returning(|_| Ok(RecordOutcome::Completed));
        let processor = create_processor(storage, handler, MockSyncerClient::new());

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 1);
    }

    #[macros::async_test_all]
    async fn kept_record_stays_while_the_newer_copy_is_unreadable() {
        let mut storage = storage_with_kept_record();
        storage.expect_delete_incoming_record().times(0);
        let mut handler = MockNewRecordHandler::new();
        handler
            .expect_merge_unsynced()
            .times(1)
            .returning(|_, _| None);
        let processor = create_processor(storage, handler, MockSyncerClient::new());

        assert_eq!(processor.pull_sync_once_local().await.unwrap(), 0);
    }

    #[macros::async_test_all]
    async fn unsynced_records_are_queried_until_none_is_left() {
        let mut storage = MockSyncStorage::new();
        storage
            .expect_get_sync_records()
            .times(2)
            .with(eq(0))
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_get_latest_outgoing_change()
            .returning(|| Ok(None));
        storage
            .expect_get_incoming_records()
            .returning(|_| Ok(Vec::new()));
        storage.expect_reset_sync_state().returning(|| Ok(()));
        let processor = checked(create_processor(
            storage,
            MockNewRecordHandler::new(),
            MockSyncerClient::new(),
        ));

        processor.push_sync_once(true).await.unwrap();
        processor.push_sync_once(true).await.unwrap();
        processor.prepare(true).await.unwrap();
        processor.push_sync_once(true).await.unwrap();
    }

    fn contact_model(revision: u64, name: &str) -> Record {
        Record::try_from(&create_contact(revision, name)).unwrap()
    }

    fn other_model(revision: u64) -> Record {
        Record::try_from(&create_record("Contact", "other", revision)).unwrap()
    }

    #[macros::test_all]
    fn server_without_records_is_different() {
        let last_synced = contact_model(5, "Local");
        for reached_end in [true, false] {
            assert_eq!(
                is_same_server(Some(&last_synced), 5, &[], reached_end),
                Some(false)
            );
            assert_eq!(is_same_server(None, 5, &[], reached_end), Some(false));
        }
    }

    #[macros::test_all]
    fn server_is_the_same_without_a_local_record_to_compare() {
        for reached_end in [true, false] {
            assert_eq!(
                is_same_server(None, 5, &[other_model(5)], reached_end),
                Some(true)
            );
        }
    }

    #[macros::test_all]
    fn last_synced_record_at_its_revision_decides_by_its_data() {
        let last_synced = contact_model(5, "Local");
        for reached_end in [true, false] {
            for (name, expected) in [("Local", true), ("Other", false)] {
                let received = [contact_model(5, name), other_model(6)];
                assert_eq!(
                    is_same_server(Some(&last_synced), 5, &received, reached_end),
                    Some(expected)
                );
            }
        }
    }

    #[macros::test_all]
    fn last_synced_record_edited_since_is_the_same_server() {
        let last_synced = contact_model(5, "Local");
        let received = [other_model(6), contact_model(7, "Edited")];
        for reached_end in [true, false] {
            assert_eq!(
                is_same_server(Some(&last_synced), 5, &received, reached_end),
                Some(true)
            );
        }
    }

    #[macros::test_all]
    fn missing_last_synced_record_decides_only_at_the_end() {
        let last_synced = contact_model(5, "Local");
        // Another record holds the revision of the last synced one.
        let received = [other_model(5)];
        assert_eq!(
            is_same_server(Some(&last_synced), 5, &received, true),
            Some(false)
        );
        assert_eq!(
            is_same_server(Some(&last_synced), 5, &received, false),
            None
        );
    }

    #[macros::async_test_all]
    async fn nothing_is_stored_before_the_check_decides() {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_last_revision().returning(|| Ok(5));
        storage
            .expect_get_sync_records()
            .with(eq(5))
            .returning(|_| Ok(vec![create_contact(5, "Local")]));
        storage.expect_insert_incoming_records().times(0);
        storage.expect_reset_sync_state().times(0);
        let mut client = MockSyncerClient::new();
        client
            .expect_list_changes()
            .times(1)
            .withf(|req| req.since_revision == 4)
            .returning(|_| {
                let changes = (6..1_006)
                    .map(|revision| crate::sync::proto::Record {
                        id: format!("test:{revision}"),
                        revision,
                        schema_version: "1.0.0".to_string(),
                        data: format!(
                            r#"{{"id":{{"type":"test","data_id":"{revision}"}},"data":{{}}}}"#
                        )
                        .into_bytes(),
                    })
                    .collect();
                Ok(crate::sync::proto::ListChangesReply { changes })
            });
        client
            .expect_list_changes()
            .times(1)
            .withf(|req| req.since_revision == 1_005)
            .returning(|_| Err(anyhow!("second page failed")));
        client.expect_set_record().times(0);
        let processor = create_processor(storage, MockNewRecordHandler::new(), client);

        let error = processor.pull_sync_once().await.unwrap_err();

        assert_eq!(error.to_string(), "second page failed");
        assert_eq!(processor.push_sync_once(true).await.unwrap(), None);
    }

    #[macros::async_test_all]
    async fn server_is_checked_once() {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_last_revision().returning(|| Ok(5));
        storage
            .expect_get_sync_records()
            .times(1)
            .with(eq(5))
            .returning(|_| Ok(vec![create_contact(5, "Local")]));
        storage
            .expect_get_incoming_records()
            .returning(|_| Ok(Vec::new()));
        storage.expect_insert_incoming_records().times(0);
        storage.expect_reset_sync_state().times(0);
        let mut client = MockSyncerClient::new();
        let mut sequence = Sequence::new();
        client
            .expect_list_changes()
            .times(1)
            .in_sequence(&mut sequence)
            .withf(|req| req.since_revision == 4)
            .returning(|_| {
                let data = r#"{"id":{"type":"Contact","data_id":"c1"},"data":{"name":"Local"}}"#;
                Ok(crate::sync::proto::ListChangesReply {
                    changes: vec![crate::sync::proto::Record {
                        id: "Contact:c1".to_string(),
                        revision: 5,
                        schema_version: "1.0.0".to_string(),
                        data: data.as_bytes().to_vec(),
                    }],
                })
            });
        client
            .expect_list_changes()
            .times(1)
            .in_sequence(&mut sequence)
            .withf(|req| req.since_revision == 5)
            .returning(|_| {
                Ok(crate::sync::proto::ListChangesReply {
                    changes: Vec::new(),
                })
            });
        let processor = create_processor(storage, MockNewRecordHandler::new(), client);

        assert_eq!(processor.pull_sync_once().await.unwrap(), Some(0));
        assert_eq!(processor.pull_sync_once().await.unwrap(), Some(0));
    }

    #[macros::async_test_all]
    async fn different_server_makes_earlier_merges_run_again() {
        let mut storage = storage_with_unmerged_record();
        storage
            .expect_get_latest_outgoing_change()
            .returning(|| Ok(None));
        storage.expect_get_last_revision().returning(|| Ok(7));
        storage
            .expect_get_sync_records()
            .with(eq(7))
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_reset_sync_state()
            .times(1)
            .returning(|| Ok(()));
        storage
            .expect_update_record_from_incoming()
            .returning(|_| Ok(()));
        let mut handler = MockNewRecordHandler::new();
        expect_local_win(&mut handler);
        handler
            .expect_on_incoming_change()
            .times(2)
            .returning(|_| Ok(RecordOutcome::Completed));
        let mut client = MockSyncerClient::new();
        let mut sequence = Sequence::new();
        for since_revision in [6, 0] {
            client
                .expect_list_changes()
                .times(1)
                .in_sequence(&mut sequence)
                .withf(move |req| req.since_revision == since_revision)
                .returning(|_| {
                    Ok(crate::sync::proto::ListChangesReply {
                        changes: Vec::new(),
                    })
                });
        }
        let processor = create_processor(storage, handler, client);

        processor.prepare(false).await.unwrap();

        assert_eq!(processor.pull_sync_once().await.unwrap(), Some(1));
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Call {
        ListenChanges,
        ListChanges,
        SetRecord,
        Apply,
        Completed(Option<u32>, Option<u32>),
        Failed,
    }

    /// The server and the wallet around a sync loop. Reports every call to the test
    /// before answering it. The server has no changes to pull.
    #[derive(Clone)]
    struct FakePeers {
        calls: mpsc::UnboundedSender<Call>,
        /// The first call of this kind fails.
        failing_call: Arc<std::sync::Mutex<Option<Call>>>,
        blocked_call: Option<Call>,
        /// `blocked_call` is answered once this is closed.
        gate: Arc<Semaphore>,
    }

    impl FakePeers {
        async fn report(&self, call: Call) -> anyhow::Result<()> {
            self.calls.send(call).unwrap();
            if self.blocked_call == Some(call) {
                let _ = self.gate.acquire().await;
            }
            let mut failing_call = self.failing_call.lock().unwrap();
            if failing_call.take_if(|failing| *failing == call).is_some() {
                return Err(anyhow!("{call:?} failed"));
            }
            Ok(())
        }
    }

    #[macros::async_trait]
    impl SyncerClient for FakePeers {
        async fn set_record(&self, _: SetRecordRequest) -> anyhow::Result<SetRecordReply> {
            let status = match self.report(Call::SetRecord).await {
                Ok(()) => SetRecordStatus::Success,
                Err(_) => SetRecordStatus::Conflict,
            };
            Ok(SetRecordReply {
                status: status.into(),
                new_revision: 1,
            })
        }

        async fn list_changes(&self, _: ListChangesRequest) -> anyhow::Result<ListChangesReply> {
            self.report(Call::ListChanges).await?;
            Ok(ListChangesReply {
                changes: Vec::new(),
            })
        }

        async fn listen_changes(
            &self,
            _: ListenChangesRequest,
        ) -> anyhow::Result<Streaming<Notification>> {
            self.report(Call::ListenChanges).await?;
            Err(anyhow!("not supported"))
        }

        async fn set_lock(&self, _: SetLockRequest) -> anyhow::Result<SetLockReply> {
            Err(anyhow!("not supported"))
        }

        async fn get_lock(&self, _: GetLockRequest) -> anyhow::Result<GetLockReply> {
            Err(anyhow!("not supported"))
        }
    }

    #[macros::async_trait]
    impl NewRecordHandler for FakePeers {
        async fn on_incoming_change(&self, _: IncomingChange) -> anyhow::Result<RecordOutcome> {
            self.report(Call::Apply).await?;
            Ok(RecordOutcome::Completed)
        }

        async fn on_replay_outgoing_change(&self, _: OutgoingChange) -> anyhow::Result<()> {
            Ok(())
        }

        fn merge_unsynced(&self, _: &Record, _: &Record) -> Option<Record> {
            None
        }

        async fn on_sync_completed(
            &self,
            incoming_count: Option<u32>,
            outgoing_count: Option<u32>,
        ) -> anyhow::Result<()> {
            self.report(Call::Completed(incoming_count, outgoing_count))
                .await
        }

        async fn on_sync_failed(&self) {
            let _ = self.report(Call::Failed).await;
        }
    }

    type Queue = Arc<std::sync::Mutex<Vec<storage::OutgoingChange>>>;

    fn storage_with_queue(queue: &Queue) -> MockSyncStorage {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_last_revision().returning(|| Ok(0));
        storage
            .expect_get_incoming_records()
            .returning(|_| Ok(Vec::new()));
        storage
            .expect_get_sync_records()
            .returning(|_| Ok(Vec::new()));
        let pending = Arc::clone(queue);
        storage
            .expect_get_pending_outgoing_changes()
            .returning(move |_| Ok(pending.lock().unwrap().clone()));
        let pending = Arc::clone(queue);
        storage
            .expect_complete_outgoing_sync()
            .returning(move |_, local_revision| {
                pending
                    .lock()
                    .unwrap()
                    .retain(|change| change.change.local_revision != local_revision);
                Ok(())
            });
        storage
    }

    /// A running sync loop that starts with one queued change.
    struct RunningLoop {
        queue: Queue,
        calls: mpsc::UnboundedReceiver<Call>,
        gate: Arc<Semaphore>,
        push_trigger: broadcast::Sender<RecordId>,
        pull_trigger: watch::Sender<()>,
        shutdown: watch::Sender<()>,
        task: tokio::task::JoinHandle<()>,
    }

    impl RunningLoop {
        fn start(failing_call: Option<Call>, blocked_call: Option<Call>) -> Self {
            let queue = Queue::default();
            queue
                .lock()
                .unwrap()
                .push(create_outgoing_change("test", "1", 1));
            let storage = storage_with_queue(&queue);
            Self {
                queue,
                ..Self::start_with(storage, failing_call, blocked_call)
            }
        }

        fn start_with(
            storage: MockSyncStorage,
            failing_call: Option<Call>,
            blocked_call: Option<Call>,
        ) -> Self {
            let (calls_tx, calls) = mpsc::unbounded_channel();
            let gate = Arc::new(Semaphore::new(0));
            let peers = FakePeers {
                calls: calls_tx,
                failing_call: Arc::new(std::sync::Mutex::new(failing_call)),
                blocked_call,
                gate: Arc::clone(&gate),
            };
            let (push_trigger, push_trigger_rx) = broadcast::channel(10);
            let processor = SyncProcessor::new(
                create_signing_client(peers.clone(), MockSyncSigner::new()),
                push_trigger_rx,
                Arc::new(peers),
                Arc::new(storage),
            );
            let (pull_trigger, pull_trigger_rx) = watch::channel(());
            let (shutdown, shutdown_rx) = watch::channel(());
            let task =
                tokio::spawn(
                    async move { processor.sync_loop(shutdown_rx, pull_trigger_rx).await },
                );
            Self {
                queue: Queue::default(),
                calls,
                gate,
                push_trigger,
                pull_trigger,
                shutdown,
                task,
            }
        }

        async fn expect_calls(&mut self, expected: &[Call]) {
            for expected in expected {
                let call = tokio::time::timeout(Duration::from_secs(3), self.calls.recv())
                    .await
                    .unwrap_or_else(|_| panic!("{expected:?} did not come within 3 seconds"));
                assert_eq!(call.as_ref(), Some(expected));
            }
        }

        /// Expects the loop to end soon, without further calls.
        async fn shut_down(self) {
            self.shutdown.send(()).unwrap();
            self.expect_end().await;
        }

        async fn expect_end(mut self) {
            tokio::time::timeout(Duration::from_secs(1), self.task)
                .await
                .expect("the sync loop is still running")
                .unwrap();
            assert_eq!(self.calls.recv().await, None);
        }
    }

    const PULLED: Call = Call::Completed(Some(0), None);
    const PUSHED: Call = Call::Completed(None, Some(1));

    #[macros::async_test_all]
    async fn queued_changes_are_pushed_at_startup() {
        let mut sync = RunningLoop::start(None, None);

        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
            .await;
        sync.shut_down().await;
    }

    #[macros::async_test_all]
    async fn change_queued_during_the_startup_push_is_pushed() {
        let mut sync = RunningLoop::start(None, Some(Call::SetRecord));
        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord])
            .await;

        sync.queue
            .lock()
            .unwrap()
            .push(create_outgoing_change("test", "2", 2));
        sync.push_trigger.send(RecordId::new("test", "2")).unwrap();
        sync.gate.close();

        sync.expect_calls(&[PUSHED, Call::SetRecord, PUSHED]).await;
        sync.shut_down().await;
    }

    #[macros::async_test_all]
    async fn queued_changes_are_pushed_after_a_notification() {
        let started_at = Instant::now();
        let mut sync = RunningLoop::start(Some(Call::ListChanges), None);
        sync.expect_calls(&[Call::ListChanges, Call::Failed]).await;

        sync.pull_trigger.send(()).unwrap();

        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
            .await;
        assert!(
            started_at.elapsed() < INITIAL_BACKOFF,
            "only the retry pulled"
        );
        sync.shut_down().await;
    }

    #[macros::async_test_all]
    async fn failed_startup_pull_is_retried() {
        let mut sync = RunningLoop::start(Some(Call::ListChanges), None);

        sync.expect_calls(&[Call::ListChanges, Call::Failed, Call::ListChanges])
            .await;
        sync.expect_calls(&[PULLED, Call::SetRecord, PUSHED]).await;
        sync.shut_down().await;
    }

    #[macros::async_test_all]
    async fn conflicting_push_is_retried_after_a_pull() {
        let mut sync = RunningLoop::start(Some(Call::SetRecord), None);

        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, Call::Failed])
            .await;
        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
            .await;
        sync.shut_down().await;
    }

    #[macros::async_test_all]
    async fn pending_notification_is_pulled_whichever_trigger_wins() {
        let (_backoff_trigger, mut backoff_trigger_rx) = mpsc::channel(1);
        // The winner is random, so each trigger wins some of the rounds.
        for _ in 0..64 {
            let (pull_trigger, mut pull_trigger_rx) = watch::channel(());
            let (push_trigger, mut push_trigger_rx) = broadcast::channel(1);
            pull_trigger.send(()).unwrap();
            push_trigger.send(RecordId::new("test", "1")).unwrap();

            let (pull, _) = next_trigger(
                &mut pull_trigger_rx,
                &mut push_trigger_rx,
                &mut backoff_trigger_rx,
            )
            .await;

            assert!(pull);
        }
    }

    #[macros::async_test_all]
    async fn backoff_timer_ends_with_its_handle() {
        let processor = create_processor(
            MockSyncStorage::new(),
            MockNewRecordHandler::new(),
            MockSyncerClient::new(),
        );
        let (backoff_trigger, mut backoff_trigger_rx) = mpsc::channel(1);
        let backoff_handle = Mutex::new(None);
        processor
            .schedule_backoff(&backoff_handle, &backoff_trigger, Duration::from_secs(60))
            .await;
        drop(backoff_trigger);

        drop(backoff_handle);

        let trigger = tokio::time::timeout(Duration::from_secs(1), backoff_trigger_rx.recv())
            .await
            .expect("the backoff timer is still running");
        assert_eq!(trigger, None);
    }

    #[macros::async_test_all]
    async fn synced_is_reported_before_the_push() {
        let mut sync = RunningLoop::start(None, Some(Call::SetRecord));

        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord])
            .await;
    }

    #[macros::async_test_all]
    async fn shutdown_interrupts_a_push() {
        let mut sync = RunningLoop::start(None, Some(Call::SetRecord));
        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord])
            .await;

        sync.shut_down().await;
    }

    #[macros::async_test_all]
    async fn shutdown_interrupts_a_pull() {
        let mut sync = RunningLoop::start(None, Some(Call::ListChanges));
        sync.expect_calls(&[Call::ListChanges]).await;

        sync.shut_down().await;
    }

    /// A write to a JavaScript storage goes on when the call that started it is dropped,
    /// so it could land after the wallet connected again.
    #[macros::async_test_all]
    async fn shutdown_waits_for_a_running_write() {
        let mut storage = MockSyncStorage::new();
        storage.expect_get_last_revision().returning(|| Ok(0));
        storage
            .expect_get_pending_outgoing_changes()
            .returning(|_| Ok(Vec::new()));
        storage.expect_get_incoming_records().returning(|_| {
            let incoming = |data_id| storage::IncomingChange {
                new_state: create_record("test", data_id, 1),
                old_state: None,
            };
            Ok(vec![incoming("1"), incoming("2")])
        });
        storage
            .expect_update_record_from_incoming()
            .times(1)
            .returning(|_| Ok(()));
        storage
            .expect_delete_incoming_record()
            .times(1)
            .returning(|_| Ok(()));
        let mut sync = RunningLoop::start_with(storage, None, Some(Call::Apply));
        sync.expect_calls(&[Call::ListChanges, Call::Apply]).await;

        sync.shutdown.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!sync.task.is_finished(), "the write is still running");

        sync.gate.close();
        sync.expect_end().await;
    }

    #[macros::async_test_all]
    async fn shutdown_interrupts_a_subscription() {
        let (calls_tx, mut calls) = mpsc::unbounded_channel();
        let peers = FakePeers {
            calls: calls_tx,
            failing_call: Arc::default(),
            blocked_call: Some(Call::ListenChanges),
            gate: Arc::new(Semaphore::new(0)),
        };
        let processor = SyncProcessor::new(
            create_signing_client(peers.clone(), MockSyncSigner::new()),
            broadcast::channel(1).1,
            Arc::new(peers),
            Arc::new(MockSyncStorage::new()),
        );
        let (shutdown, shutdown_rx) = watch::channel(());
        let (pull_trigger, _pull_trigger_rx) = watch::channel(());
        let task = tokio::spawn(async move {
            processor
                .subscribe_updates_forever(shutdown_rx, pull_trigger)
                .await;
        });
        assert_eq!(calls.recv().await, Some(Call::ListenChanges));

        shutdown.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("the subscription is still running")
            .unwrap();
    }

    #[macros::async_test_all]
    async fn nothing_is_pushed_before_the_check() {
        let started_at = Instant::now();
        let mut sync = RunningLoop::start(Some(Call::ListChanges), None);
        sync.expect_calls(&[Call::ListChanges, Call::Failed]).await;

        sync.push_trigger.send(RecordId::new("test", "1")).unwrap();

        sync.expect_calls(&[Call::ListChanges, PULLED, Call::SetRecord, PUSHED])
            .await;
        assert!(
            started_at.elapsed() < INITIAL_BACKOFF,
            "only the retry pulled"
        );
        sync.shut_down().await;
    }
}
