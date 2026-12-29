use platform_utils::time::SystemTime;
use platform_utils::tokio;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, broadcast, mpsc, watch};
use tracing::{debug, error, warn};

use crate::sync::{
    model::{IncomingChange, OutgoingChange, RecordId},
    signing_client::SigningClient,
    storage::SyncStorage,
};

#[allow(clippy::ref_option)]
#[cfg_attr(test, mockall::automock)]
#[macros::async_trait]
pub trait NewRecordHandler: Send + Sync {
    async fn on_incoming_change(&self, change: IncomingChange) -> anyhow::Result<RecordOutcome>;
    async fn on_replay_outgoing_change(&self, change: OutgoingChange) -> anyhow::Result<()>;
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
        }
    }

    pub async fn start(
        self: &Arc<Self>,
        shutdown_receiver: watch::Receiver<()>,
    ) -> anyhow::Result<()> {
        debug!("Starting sync processor");

        // Apply the LATEST outgoing record to the relational data store before starting the sync loops.
        // It's possible this outgoing record was inserted, while the database update after that was not completed yet.
        // This goes first to ensure consistency.
        self.ensure_outgoing_record_committed().await?;

        // Handle pending incoming records that were already fetched and stored locally.
        // Errors are non-fatal: pull_sync_once_local will be retried on the next iteration
        // of the sync loop, so transient failures self-heal.
        if let Err(e) = self.pull_sync_once_local().await {
            error!("Failed to process pending incoming records during real-time sync startup: {e}");
        }

        // Now the storage is consistent. Background services can start.
        let (pull_trigger_tx, pull_trigger) = watch::channel(());
        self.start_subscribe_updates_task(shutdown_receiver.clone(), pull_trigger_tx);
        self.start_sync_loop_task(shutdown_receiver, pull_trigger);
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
        loop {
            self.subscribe_updates(shutdown_receiver.clone(), pull_trigger_tx.clone())
                .await;
            tokio::select! {
                () = tokio::time::sleep(std::time::Duration::from_secs(1)) => {
                    debug!("Re-establishing update subscription after disconnection");
                }

                _ = shutdown_receiver.changed() => {
                    return;
                }
            }
        }
    }

    async fn subscribe_updates(
        &self,
        mut shutdown_receiver: watch::Receiver<()>,
        tx: watch::Sender<()>,
    ) {
        debug!("Subscribing to real-time sync update subscription");
        let mut stream = match self.client.listen_changes().await {
            Ok(stream) => stream,
            Err(e) => {
                warn!("Failed to establish real-time sync update subscription: {e}");
                return;
            }
        };

        loop {
            tokio::select! {
                _ = shutdown_receiver.changed() => {
                    debug!("Shutdown signal received, stopping update subscription");
                    break;
                }

                maybe_notification = stream.message() => {
                    match maybe_notification {
                        Ok(Some(notification)) => {
                            debug!("Received notification for client id: {:?}", notification.client_id);
                            if let Some(client_id) = notification.client_id && client_id == self.client.client_id {
                                debug!("Ignoring notification for ourselves");
                                continue;
                            }

                            if let Err(e) = tx.send(()) {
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
        mut pull_trigger: watch::Receiver<()>,
    ) {
        // Initial remote pull to fetch the latest state from the sync server.
        // This ensures we do an initial pull, regardless of whether the subscription
        // delivers a notification.
        match self.pull_sync_once().await {
            Ok(count) => {
                if let Err(e) = self.new_record_handler.on_sync_completed(count, None).await {
                    error!("Failed to notify of initial real-time sync completion: {e:?}");
                }
            }
            Err(e) => {
                error!("Failed initial remote pull: {e}");
                self.new_record_handler.on_sync_failed().await;
            }
        }

        let mut push_trigger = self.push_sync_trigger.resubscribe();
        let (backoff_trigger_tx, mut backoff_trigger_rx) = mpsc::channel::<Duration>(10);

        // Mutex to ensure there is only one backoff running at a time.
        let backoff_handle: Mutex<Option<BackoffHandle>> = Mutex::new(None);

        loop {
            let (incoming_count, outgoing_count) = tokio::select! {
                _ = shutdown_receiver.changed() => {
                    debug!("Shutdown signal received, stopping push sync loop");
                    break;
                }
                _ = pull_trigger.changed() => {
                    debug!("Received incoming sync notification");
                    match self.pull_sync_once().await {
                        Ok(count) => (count, None),
                        Err(e) => {
                            error!("Failed to sync once: {}", e);
                            self.new_record_handler.on_sync_failed().await;
                            (None, None)
                        }
                    }
                }
                Some(last_backoff) = backoff_trigger_rx.recv() => {
                    self.handle_backoff(
                        &backoff_handle,
                        &mut backoff_trigger_rx,
                        &backoff_trigger_tx,
                        last_backoff
                    ).await
                }
                result = push_trigger.recv() => {
                    self.handle_push(
                        result,
                        &pull_trigger,
                        &backoff_handle,
                        &backoff_trigger_tx
                    ).await
                }
            };

            if (incoming_count.is_some() || outgoing_count.is_some())
                && let Err(e) = self
                    .new_record_handler
                    .on_sync_completed(incoming_count, outgoing_count)
                    .await
            {
                error!("Failed to notify of real-time sync completion: {e:?}");
            }
        }
    }

    async fn handle_backoff(
        &self,
        backoff_handle: &Mutex<Option<BackoffHandle>>,
        backoff_trigger_rx: &mut mpsc::Receiver<Duration>,
        backoff_trigger_tx: &mpsc::Sender<Duration>,
        mut last_backoff: Duration,
    ) -> (Option<u32>, Option<u32>) {
        // Clear the backoff queue to avoid piling up requests.
        while let Ok(new_last_backoff) = backoff_trigger_rx.try_recv() {
            last_backoff = last_backoff.min(new_last_backoff);
        }
        debug!("Backoff trigger received, waiting before next sync attempt");
        let incoming_count = match self.pull_sync_once().await {
            Ok(count) => count,
            Err(e) => {
                error!("Failed to pull sync once in backoff mode: {}", e);
                self.new_record_handler.on_sync_failed().await;
                self.schedule_backoff(
                    backoff_handle,
                    backoff_trigger_tx,
                    last_backoff.mul_f32(1.5),
                )
                .await;
                return (None, None);
            }
        };
        let outgoing_count = match self.push_sync_once().await {
            Ok(count) => count,
            Err(e) => {
                error!("Failed to push sync once in backoff mode: {}", e);
                self.new_record_handler.on_sync_failed().await;
                self.schedule_backoff(
                    backoff_handle,
                    backoff_trigger_tx,
                    last_backoff.mul_f32(1.5),
                )
                .await;
                return (None, None);
            }
        };
        debug!("Backoff sync attempt succeeded, resuming normal operation");
        (incoming_count, outgoing_count)
    }

    async fn handle_push(
        &self,
        result: Result<RecordId, broadcast::error::RecvError>,
        pull_trigger: &watch::Receiver<()>,
        backoff_handle: &Mutex<Option<BackoffHandle>>,
        backoff_trigger_tx: &mpsc::Sender<Duration>,
    ) -> (Option<u32>, Option<u32>) {
        match result {
            Ok(record_id) => {
                debug!("Received sync trigger for record id {:?}", record_id);
                let incoming_count = if pull_trigger.has_changed().unwrap_or(false) {
                    match self.pull_sync_once().await {
                        Ok(count) => count,
                        Err(e) => {
                            error!("Failed to sync once: {}", e);
                            self.new_record_handler.on_sync_failed().await;
                            self.schedule_backoff(
                                backoff_handle,
                                backoff_trigger_tx,
                                Duration::from_secs(1),
                            )
                            .await;
                            return (None, None);
                        }
                    }
                } else {
                    None
                };
                let outgoing_count = match self.push_sync_once().await {
                    Ok(count) => count,
                    Err(e) => {
                        error!("Failed to sync once: {}", e);
                        self.new_record_handler.on_sync_failed().await;
                        self.schedule_backoff(
                            backoff_handle,
                            backoff_trigger_tx,
                            Duration::from_secs(1),
                        )
                        .await;
                        return (None, None);
                    }
                };
                debug!("Push sync attempt succeeded");
                (incoming_count, outgoing_count)
            }
            Err(broadcast::error::RecvError::Closed) => {
                debug!("Push sync trigger channel closed, stopping push sync loop");
                (None, None)
            }
            Err(broadcast::error::RecvError::Lagged(count)) => {
                warn!("Lagged {} messages in push sync trigger channel", count);
                (None, None)
            }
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
            existing.handle.abort();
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

    async fn push_sync_once(&self) -> anyhow::Result<Option<u32>> {
        debug!("Push syncing once");

        let changes = self.storage.get_pending_outgoing_changes(u32::MAX).await?;
        if changes.is_empty() {
            return Ok(None);
        }
        let count = self.push_sync_batch(changes).await?;

        Ok(match count {
            0 => None,
            other => Some(other),
        })
    }

    async fn push_sync_batch(
        &self,
        changes: Vec<crate::sync::storage::OutgoingChange>,
    ) -> anyhow::Result<u32> {
        debug!(
            "Processing sync batch of {} outgoing changes",
            changes.len()
        );

        let incoming = self.storage.get_incoming_records(u32::MAX).await?;
        let pending_ids: HashSet<RecordId> = incoming.into_iter().map(|r| r.new_state.id).collect();

        let mut pushed_count: u32 = 0;
        for storage_change in changes {
            if pending_ids.contains(&storage_change.change.id) {
                debug!(
                    "Deferring outgoing push for record {:?} — pending incoming change exists",
                    storage_change.change.id
                );
                continue;
            }
            let change: OutgoingChange = storage_change.try_into()?;
            self.push_sync_record(change).await?;
            pushed_count = pushed_count.saturating_add(1);
        }

        Ok(pushed_count)
    }

    async fn push_sync_record(&self, change: OutgoingChange) -> anyhow::Result<()> {
        let local_revision = change.change.local_revision;
        let mut record = change.merge();
        debug!(
            "Pushing outgoing record {:?} to remote with parent revision {} (local queue id {})",
            record.id, record.revision, local_revision
        );
        // Pushes the record to the remote server.
        // TODO: If the remote server already has this exact revision, check what happens. We should continue then for idempotency.
        let reply = self.client.set_record(&record).await?;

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

    async fn pull_sync_once(&self) -> anyhow::Result<Option<u32>> {
        debug!("Pull syncing once");

        let since_revision = self.storage.get_last_revision().await?;

        let mut records = self.client.list_changes(since_revision).await?;

        debug!(
            "real-time sync list_changes since {} yielded {} results.",
            since_revision,
            records.len()
        );
        records.sort_by_key(|a| a.revision);
        let db_records = records
            .iter()
            .map(crate::sync::storage::Record::try_from)
            .collect::<Result<Vec<_>, _>>()?;

        if !records.is_empty() {
            self.storage.insert_incoming_records(db_records).await?;
        }

        let count = self.pull_sync_once_local().await?;

        // NOTE: Might return Some(0) if pull was successful without pulling records.
        Ok(Some(count))
    }

    async fn pull_sync_once_local(&self) -> anyhow::Result<u32> {
        // Fetch all pending incoming records at once. Records are small, so batching is likely
        // unnecessary. Batching would require cursor-based pagination (offset-based
        // breaks due to mid-iteration deletes).
        let incoming_records = self.storage.get_incoming_records(u32::MAX).await?;
        let total_count = u32::try_from(incoming_records.len())?;
        let mut incoming_applied: u32 = 0;
        let mut incoming_deferred: u32 = 0;
        let mut incoming_errored: u32 = 0;

        if total_count > 0 {
            debug!("Processing {} incoming records", total_count);
        }

        // Build a map of pending outgoing changes grouped by RecordId. When an incoming
        // record has pending outgoing changes for the same RecordId, we overlay the
        // outgoing fields onto the incoming data so the handler sees the merged state.
        let outgoing_by_record = if total_count > 0 {
            let pending_outgoing = self.storage.get_pending_outgoing_changes(u32::MAX).await?;
            let mut map: HashMap<RecordId, Vec<crate::sync::storage::RecordChange>> =
                HashMap::new();
            for outgoing in pending_outgoing {
                map.entry(outgoing.change.id.clone())
                    .or_default()
                    .push(outgoing.change);
            }
            for changes in map.values_mut() {
                changes.sort_by_key(|c| c.local_revision);
            }
            map
        } else {
            HashMap::new()
        };

        for incoming_record in incoming_records {
            // TODO: Ensure the incoming change revision number is correct according to our assumptions. But also... allow replays.
            let incoming_revision = incoming_record.new_state.revision;
            let existing_revision = incoming_record
                .old_state
                .as_ref()
                .map(|state| state.revision);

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
                    .update_record_from_incoming(incoming_record.new_state.clone())
                    .await?;
            }

            // Build merged IncomingChange for the handler. Start from the raw incoming
            // state, then overlay any pending outgoing fields so the handler sees the
            // true combined state.
            let mut merged_incoming: crate::sync::model::IncomingChange =
                (&incoming_record).try_into()?;
            if let Some(outgoing_changes) = outgoing_by_record.get(&incoming_record.new_state.id) {
                for outgoing_change in outgoing_changes {
                    for (k, v) in &outgoing_change.updated_fields {
                        if let Ok(value) = serde_json::from_str(v) {
                            merged_incoming.new_state.data.insert(k.clone(), value);
                        }
                    }
                }
            }

            debug!(
                "Invoking relational database callback for incoming record {:?}, revision {}",
                incoming_record.new_state.id, incoming_revision
            );
            match self
                .new_record_handler
                .on_incoming_change(merged_incoming)
                .await
            {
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
        Ok(incoming_applied)
    }
}

/// Used for sync backoff timer management
struct BackoffHandle {
    started_at: SystemTime,
    duration: Duration,
    handle: tokio::task::JoinHandle<()>,
}

#[cfg(test)]
mod tests;
