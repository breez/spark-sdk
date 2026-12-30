use std::{
    collections::HashMap,
    fmt::{Display, Formatter},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use breez_sdk_common::sync::{
    IncomingChange as CommonIncomingChange, NewRecordHandler,
    OutgoingChange as CommonOutgoingChange, Record as CommonRecord, RecordChangeRequest, RecordId,
    RecordOutcome, SchemaVersion, SyncService,
};
use serde_json::Value;
use tracing::{debug, error, warn};

use crate::{
    Contact, DepositInfo, EventEmitter, ListContactsRequest, Payment, PaymentDetails,
    PaymentMetadata, Storage, StorageError, UpdateDepositPayload,
    events::{InternalSyncedEvent, SdkEvent},
    lnurl::LnurlServerClient,
    persist::{
        LIGHTNING_ADDRESS_KEY, ObjectCacheRepository, StorageListPaymentsRequest,
        StoredCrossChainSwap, parse_cached_lightning_address,
    },
    sync_storage::{IncomingChange, OutgoingChange, Record, UnversionedRecordChange},
    utils::{
        payments::{emit_payment_metadata_updated, get_payment_with_conversion_details},
        time::now_secs,
    },
};
use serde::{Deserialize, Serialize};

use super::merge;

const INITIAL_SYNC_CACHE_KEY: &str = "sync_initial_complete";

pub(super) enum RecordType {
    PaymentMetadata,
    Contact,
    LightningAddress,
    CrossChainSwap,
}

impl RecordType {
    #[allow(clippy::match_same_arms)] // Arms will diverge as types evolve independently.
    pub(super) const fn schema_version(&self) -> SchemaVersion {
        match self {
            Self::PaymentMetadata => SchemaVersion::new(1, 0, 0),
            Self::Contact => SchemaVersion::new(1, 0, 0),
            Self::LightningAddress => SchemaVersion::new(1, 0, 0),
            Self::CrossChainSwap => SchemaVersion::new(1, 0, 0),
        }
    }
}

impl Display for RecordType {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        let s = match self {
            RecordType::PaymentMetadata => "PaymentMetadata",
            RecordType::Contact => "Contact",
            RecordType::LightningAddress => "LightningAddress",
            RecordType::CrossChainSwap => "CrossChainSwap",
        };
        write!(f, "{s}")
    }
}

impl FromStr for RecordType {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "PaymentMetadata" => Ok(RecordType::PaymentMetadata),
            "Contact" => Ok(RecordType::Contact),
            "LightningAddress" => Ok(RecordType::LightningAddress),
            "CrossChainSwap" => Ok(RecordType::CrossChainSwap),
            _ => Err(format!("Unknown record type: {s}")),
        }
    }
}

const LIGHTNING_ADDRESS_DATA_ID: &str = "current";
pub(super) const DELETED_AT_FIELD: &str = "deleted_at";

/// Internal sync model for contacts
#[derive(Serialize, Deserialize)]
struct ContactSyncData {
    pub id: String,
    pub name: String,
    pub payment_identifier: String,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default)]
    pub deleted_at: Option<u64>,
}

/// Storage wrapper that mirrors local writes into the real-time sync queue.
///
/// This is `sdk.storage`, which is reachable from the `EventEmitter` (handlers
/// and listeners registered on the emitter hold it), so it must not reference
/// the emitter or the SDK graph could never be dropped. Event emission for
/// sync outcomes lives in [`SyncedRecordHandler`] instead.
pub struct SyncedStorage {
    inner: Arc<dyn Storage>,
    sync_service: Arc<SyncService>,
}

/// Applies incoming and replayed sync records to local storage and reports
/// sync outcomes on the event emitter.
///
/// Owned by the `SyncProcessor`, whose tasks stop on the shutdown signal, so
/// the strong emitter reference is released on `disconnect()` and cannot form
/// a cycle (the emitter never owns the processor).
pub struct SyncedRecordHandler {
    storage: Arc<dyn Storage>,
    event_emitter: Arc<EventEmitter>,
    lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
    /// Set once the first pull finished. Metadata applied before that is the
    /// catch-up of everything missed while offline, and is not announced.
    initial_pull_done: AtomicBool,
}

#[macros::async_trait]
impl NewRecordHandler for SyncedRecordHandler {
    async fn on_incoming_change(
        &self,
        change: CommonIncomingChange,
    ) -> anyhow::Result<RecordOutcome> {
        self.handle_incoming_change(change).await
    }

    async fn on_replay_outgoing_change(&self, change: CommonOutgoingChange) -> anyhow::Result<()> {
        self.handle_outgoing_change(change).await
    }

    fn merge_unsynced(&self, local: &CommonRecord, remote: &CommonRecord) -> Option<CommonRecord> {
        merge::merge_unsynced(local, remote)
    }

    async fn on_sync_completed(
        &self,
        incoming_count: Option<u32>,
        outgoing_count: Option<u32>,
    ) -> anyhow::Result<()> {
        debug!(
            "real-time sync completed for {:?} incoming, {:?} outgoing records",
            incoming_count, outgoing_count
        );

        self.initial_pull_done.store(true, Ordering::Relaxed);

        // No need to emit an event if no pull was done.
        if incoming_count.is_none() {
            return Ok(());
        }

        self.event_emitter
            .emit_synced(&InternalSyncedEvent {
                storage_incoming: incoming_count,
                ..Default::default()
            })
            .await;
        Ok(())
    }

    async fn on_sync_failed(&self) {
        self.event_emitter.notify_rtsync_failed().await;
    }
}

impl SyncedStorage {
    pub fn new(inner: Arc<dyn Storage>, sync_service: Arc<SyncService>) -> Self {
        SyncedStorage {
            inner,
            sync_service,
        }
    }

    pub fn initial_setup(self: &Arc<Self>) {
        let clone = Arc::clone(self);
        platform_utils::spawn(async move {
            if let Err(e) = clone.feed_existing_payment_metadata().await {
                error!("Failed to feed existing payment metadata for sync: {}", e);
            }
        });
    }

    /// Feed existing payment metadata into sync storage. This is really only needed the first time sync is set up,
    /// but there doesn't seem to be a good way to detect that, so we just do it every time.
    async fn feed_existing_payment_metadata(&self) -> anyhow::Result<()> {
        if self
            .get_cached_item(INITIAL_SYNC_CACHE_KEY.to_string())
            .await?
            .is_some()
        {
            return Ok(());
        }

        let payments = self
            .inner
            .list_payments(StorageListPaymentsRequest::default())
            .await?;
        for payment in payments {
            let Some(details) = payment.details else {
                continue;
            };
            let (description, lnurl_pay_info, lnurl_withdraw_info, conversion_info) = match details
            {
                PaymentDetails::Lightning {
                    description,
                    lnurl_pay_info,
                    lnurl_withdraw_info,
                    conversion_info,
                    ..
                } => (
                    description,
                    lnurl_pay_info,
                    lnurl_withdraw_info,
                    conversion_info,
                ),
                PaymentDetails::Spark {
                    conversion_info, ..
                }
                | PaymentDetails::Token {
                    conversion_info, ..
                } => (None, None, None, conversion_info),
                _ => continue,
            };

            if lnurl_pay_info.is_none()
                && lnurl_withdraw_info.is_none()
                && conversion_info.is_none()
            {
                continue;
            }

            let metadata = PaymentMetadata {
                lnurl_description: description,
                lnurl_pay_info,
                lnurl_withdraw_info,
                conversion_info,
                ..Default::default()
            };
            let record_id = RecordId::new(RecordType::PaymentMetadata.to_string(), &payment.id);
            let record_change_request = RecordChangeRequest {
                id: record_id,
                schema_version: RecordType::PaymentMetadata.schema_version(),
                updated_fields: serde_json::from_value(
                    serde_json::to_value(&metadata)
                        .map_err(|e| StorageError::Serialization(e.to_string()))?,
                )
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
            };
            self.sync_service
                .set_outgoing_record(&record_change_request)
                .await?;
        }

        self.set_cached_item(INITIAL_SYNC_CACHE_KEY.to_string(), "true".to_string())
            .await?;
        Ok(())
    }

    async fn push_lightning_address_sync(&self) {
        if let Err(e) = self
            .sync_service
            .set_outgoing_record(&RecordChangeRequest {
                id: RecordId::new(
                    RecordType::LightningAddress.to_string(),
                    LIGHTNING_ADDRESS_DATA_ID,
                ),
                schema_version: RecordType::LightningAddress.schema_version(),
                updated_fields: HashMap::new(),
            })
            .await
        {
            error!("Failed to push lightning address sync signal: {e:?}");
        }
    }
}

impl SyncedRecordHandler {
    pub fn new(
        storage: Arc<dyn Storage>,
        event_emitter: Arc<EventEmitter>,
        lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
    ) -> Self {
        SyncedRecordHandler {
            storage,
            event_emitter,
            lnurl_server_client,
            initial_pull_done: AtomicBool::new(false),
        }
    }

    async fn handle_incoming_change(
        &self,
        change: CommonIncomingChange,
    ) -> anyhow::Result<RecordOutcome> {
        let Ok(record_type) = RecordType::from_str(&change.new_state.id.r#type) else {
            warn!(
                "Deferring incoming record with unknown type '{}' at schema version {}",
                change.new_state.id.r#type, change.new_state.schema_version,
            );
            return Ok(RecordOutcome::Deferred);
        };

        // Domain-level applyability check: keep unsupported rows deferred for retry after upgrade.
        let type_version = record_type.schema_version();
        if !change
            .new_state
            .schema_version
            .is_supported_by(&type_version)
        {
            warn!(
                "Deferring incoming record type '{}' with unsupported schema version {} (supported up to major version {})",
                change.new_state.id.r#type, change.new_state.schema_version, type_version.major,
            );
            return Ok(RecordOutcome::Deferred);
        }

        match record_type {
            RecordType::PaymentMetadata => self.handle_incoming_payment_metadata(change).await,
            RecordType::Contact => {
                self.handle_contact_change(change.new_state.data, change.new_state.id.data_id)
                    .await
            }
            RecordType::LightningAddress => {
                return Ok(self.handle_lightning_address_change());
            }
            RecordType::CrossChainSwap => {
                self.handle_cross_chain_swap_change(change.new_state.data)
                    .await
            }
        }?;
        Ok(RecordOutcome::Completed)
    }

    /// Hook when an outgoing change is replayed, to ensure data consistency.
    async fn handle_outgoing_change(&self, change: CommonOutgoingChange) -> anyhow::Result<()> {
        let Ok(record_type) = RecordType::from_str(&change.change.id.r#type) else {
            error!(
                "Unknown record type '{}' with schema version {}",
                change.change.id.r#type, change.change.schema_version
            );
            return Ok(());
        };

        if change.change.schema_version.major > record_type.schema_version().major {
            warn!(
                "Skipping outgoing record '{}:{}': newer schema version {}",
                change.change.id.r#type, change.change.id.data_id, change.change.schema_version
            );
            return Ok(());
        }

        match record_type {
            RecordType::PaymentMetadata => {
                self.store_payment_metadata(change.change.updated_fields, change.change.id.data_id)
                    .await
            }
            RecordType::Contact => {
                self.handle_contact_change(change.change.updated_fields, change.change.id.data_id)
                    .await
            }
            RecordType::LightningAddress => Ok(()),
            RecordType::CrossChainSwap => {
                self.handle_cross_chain_swap_change(change.change.updated_fields)
                    .await
            }
        }
    }

    /// Stores the metadata, and announces the payment unless nothing changed: a move
    /// brings back every record this device already has.
    async fn handle_incoming_payment_metadata(
        &self,
        change: CommonIncomingChange,
    ) -> anyhow::Result<()> {
        let payment_id = change.new_state.id.data_id;
        let is_announced = self.initial_pull_done.load(Ordering::Relaxed);
        let is_known_data = change
            .old_state
            .is_some_and(|old_state| old_state.data == change.new_state.data);

        // Known data may still be new to the payment, when storing it failed before.
        let payment_before = if is_announced && is_known_data {
            self.payment_as_json(&payment_id).await
        } else {
            None
        };
        self.store_payment_metadata(change.new_state.data, payment_id.clone())
            .await?;
        if !is_announced
            || (is_known_data && payment_before == self.payment_as_json(&payment_id).await)
        {
            return Ok(());
        }
        emit_payment_metadata_updated(&self.storage, &self.event_emitter, &payment_id).await;
        Ok(())
    }

    /// As text, because a JSON value cannot hold the 128-bit amounts of some tokens.
    async fn payment_as_json(&self, payment_id: &str) -> Option<String> {
        let storage = Arc::clone(&self.storage);
        let payment = get_payment_with_conversion_details(payment_id.to_string(), storage)
            .await
            .ok()?;
        serde_json::to_string(&payment).ok()
    }

    async fn store_payment_metadata(
        &self,
        updated_fields: HashMap<String, Value>,
        data_id: String,
    ) -> anyhow::Result<()> {
        let metadata: PaymentMetadata = serde_json::from_value(
            serde_json::to_value(&updated_fields)
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
        )
        .map_err(|e| StorageError::Serialization(e.to_string()))?;

        self.storage
            .insert_payment_metadata(data_id, metadata)
            .await?;
        Ok(())
    }

    async fn handle_contact_change(
        &self,
        fields: HashMap<String, Value>,
        data_id: String,
    ) -> anyhow::Result<()> {
        if fields.contains_key(DELETED_AT_FIELD) {
            // Ignore not-found errors when deleting
            let _ = self.storage.delete_contact(data_id).await;
            return Ok(());
        }

        let sync_data: ContactSyncData = serde_json::from_value(
            serde_json::to_value(&fields)
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
        )
        .map_err(|e| StorageError::Serialization(e.to_string()))?;

        let contact = Contact {
            id: data_id,
            name: sync_data.name,
            payment_identifier: sync_data.payment_identifier,
            created_at: sync_data.created_at,
            updated_at: sync_data.updated_at,
        };
        self.storage.insert_contact(contact).await?;

        Ok(())
    }

    async fn handle_cross_chain_swap_change(
        &self,
        fields: HashMap<String, Value>,
    ) -> anyhow::Result<()> {
        let swap: StoredCrossChainSwap = serde_json::from_value(
            serde_json::to_value(&fields)
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
        )
        .map_err(|e| StorageError::Serialization(e.to_string()))?;
        self.storage.set_cross_chain_swap(swap.clone()).await?;
        crate::cross_chain::apply_synced_swap(
            &self.storage,
            &self.event_emitter,
            &swap,
            self.initial_pull_done.load(Ordering::Relaxed),
        )
        .await?;
        Ok(())
    }

    fn handle_lightning_address_change(&self) -> RecordOutcome {
        let Some(client) = &self.lnurl_server_client else {
            return RecordOutcome::Completed;
        };

        let client = Arc::clone(client);
        let storage = Arc::clone(&self.storage);
        let event_emitter = Arc::clone(&self.event_emitter);

        platform_utils::spawn(async move {
            let cache = ObjectCacheRepository::new(Arc::clone(&storage));
            let old = cache
                .fetch_lightning_address()
                .await
                .ok()
                .flatten()
                .flatten();

            let resp = match client.recover_lightning_address().await {
                Ok(resp) => resp,
                Err(e) => {
                    warn!("Failed to recover lightning address after sync trigger: {e:?}");
                    if let Err(e) = storage
                        .delete_cached_item(LIGHTNING_ADDRESS_KEY.to_string())
                        .await
                    {
                        error!("Failed to reset lightning address cache: {e:?}");
                    }
                    return;
                }
            };

            let new = if let Some(resp) = resp {
                let address_info = resp.into();
                if let Err(e) = cache.save_lightning_address(&address_info, true).await {
                    error!("Failed to save recovered lightning address: {e:?}");
                    if let Err(e) = storage
                        .delete_cached_item(LIGHTNING_ADDRESS_KEY.to_string())
                        .await
                    {
                        error!("Failed to reset lightning address cache: {e:?}");
                    }
                    return;
                }
                Some(address_info)
            } else {
                if let Err(e) = cache.delete_lightning_address(true).await {
                    error!("Failed to delete lightning address from cache: {e:?}");
                    if let Err(e) = storage
                        .delete_cached_item(LIGHTNING_ADDRESS_KEY.to_string())
                        .await
                    {
                        error!("Failed to reset lightning address cache: {e:?}");
                    }
                    return;
                }
                None
            };

            if old != new {
                event_emitter
                    .emit(&SdkEvent::LightningAddressChanged {
                        lightning_address: new,
                    })
                    .await;
            }
        });

        RecordOutcome::Completed
    }
}

#[macros::async_trait]
impl Storage for SyncedStorage {
    async fn delete_cached_item(&self, key: String) -> Result<(), StorageError> {
        self.inner.delete_cached_item(key).await
    }
    async fn get_cached_item(&self, key: String) -> Result<Option<String>, StorageError> {
        self.inner.get_cached_item(key).await
    }
    async fn set_cached_item(&self, key: String, value: String) -> Result<(), StorageError> {
        if key == LIGHTNING_ADDRESS_KEY
            && let Ok(cached) = parse_cached_lightning_address(&value)
            && !cached.recovered
        {
            self.push_lightning_address_sync().await;
        }
        self.inner.set_cached_item(key, value).await
    }
    async fn list_payments(
        &self,
        request: StorageListPaymentsRequest,
    ) -> Result<Vec<Payment>, StorageError> {
        self.inner.list_payments(request).await
    }

    async fn apply_payment_update(&self, payment: Payment) -> Result<bool, StorageError> {
        self.inner.apply_payment_update(payment).await
    }

    async fn insert_payment_metadata(
        &self,
        payment_id: String,
        metadata: PaymentMetadata,
    ) -> Result<(), StorageError> {
        // Set the outgoing record for sync before updating local storage.
        self.sync_service
            .set_outgoing_record(&RecordChangeRequest {
                id: RecordId::new(RecordType::PaymentMetadata.to_string(), &payment_id),
                schema_version: RecordType::PaymentMetadata.schema_version(),
                updated_fields: serde_json::from_value(
                    serde_json::to_value(&metadata)
                        .map_err(|e| StorageError::Serialization(e.to_string()))?,
                )
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
            })
            .await
            .map_err(|e| StorageError::Implementation(e.to_string()))?;
        self.inner
            .insert_payment_metadata(payment_id, metadata)
            .await
    }

    async fn get_payment_by_id(&self, id: String) -> Result<Payment, StorageError> {
        self.inner.get_payment_by_id(id).await
    }

    async fn get_payment_by_invoice(
        &self,
        invoice: String,
    ) -> Result<Option<Payment>, StorageError> {
        self.inner.get_payment_by_invoice(invoice).await
    }

    async fn get_payments_by_parent_ids(
        &self,
        parent_payment_ids: Vec<String>,
    ) -> Result<HashMap<String, Vec<Payment>>, StorageError> {
        self.inner
            .get_payments_by_parent_ids(parent_payment_ids)
            .await
    }

    async fn add_deposit(
        &self,
        txid: String,
        vout: u32,
        amount_sats: u64,
        is_mature: bool,
    ) -> Result<(), StorageError> {
        self.inner
            .add_deposit(txid, vout, amount_sats, is_mature)
            .await
    }

    async fn delete_deposit(&self, txid: String, vout: u32) -> Result<(), StorageError> {
        self.inner.delete_deposit(txid, vout).await
    }

    async fn list_deposits(&self) -> Result<Vec<DepositInfo>, StorageError> {
        self.inner.list_deposits().await
    }

    async fn update_deposit(
        &self,
        txid: String,
        vout: u32,
        payload: UpdateDepositPayload,
    ) -> Result<(), StorageError> {
        self.inner.update_deposit(txid, vout, payload).await
    }

    // Local-only: the watch list is a per-instance chain-polling optimization,
    // so it is not replicated the way the deposits themselves are.
    async fn list_watched_deposit_addresses(
        &self,
    ) -> Result<Vec<crate::persist::WatchedDepositAddress>, StorageError> {
        self.inner.list_watched_deposit_addresses().await
    }

    async fn update_watched_deposit_address(
        &self,
        address: String,
        payload: crate::persist::UpdateWatchedAddressPayload,
    ) -> Result<(), StorageError> {
        self.inner
            .update_watched_deposit_address(address, payload)
            .await
    }

    // Local-only: the SDK does not replicate leaf recoveries. Each device reads
    // a leaf's on-chain state from the chain service itself.
    async fn list_leaf_recoveries(
        &self,
    ) -> Result<Vec<crate::persist::LeafRecovery>, StorageError> {
        self.inner.list_leaf_recoveries().await
    }

    async fn update_leaf_recovery(
        &self,
        update: crate::persist::UpdateLeafRecovery,
    ) -> Result<(), StorageError> {
        self.inner.update_leaf_recovery(update).await
    }

    async fn set_lnurl_metadata(
        &self,
        metadata: Vec<crate::persist::SetLnurlMetadataItem>,
    ) -> Result<(), StorageError> {
        self.inner.set_lnurl_metadata(metadata).await
    }

    async fn list_contacts(
        &self,
        request: ListContactsRequest,
    ) -> Result<Vec<Contact>, StorageError> {
        self.inner.list_contacts(request).await
    }

    async fn get_contact(&self, id: String) -> Result<Contact, StorageError> {
        self.inner.get_contact(id).await
    }

    async fn insert_contact(&self, contact: Contact) -> Result<(), StorageError> {
        let sync_data = ContactSyncData {
            id: contact.id.clone(),
            name: contact.name.clone(),
            payment_identifier: contact.payment_identifier.clone(),
            created_at: contact.created_at,
            updated_at: contact.updated_at,
            deleted_at: None,
        };
        self.sync_service
            .set_outgoing_record(&RecordChangeRequest {
                id: RecordId::new(RecordType::Contact.to_string(), &contact.id),
                schema_version: RecordType::Contact.schema_version(),
                updated_fields: serde_json::from_value(
                    serde_json::to_value(&sync_data)
                        .map_err(|e| StorageError::Serialization(e.to_string()))?,
                )
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
            })
            .await
            .map_err(|e| StorageError::Implementation(e.to_string()))?;
        self.inner.insert_contact(contact).await
    }

    async fn delete_contact(&self, id: String) -> Result<(), StorageError> {
        let now = now_secs();
        let mut updated_fields = HashMap::new();
        updated_fields.insert(DELETED_AT_FIELD.to_string(), serde_json::json!(now));
        self.sync_service
            .set_outgoing_record(&RecordChangeRequest {
                id: RecordId::new(RecordType::Contact.to_string(), &id),
                schema_version: RecordType::Contact.schema_version(),
                updated_fields,
            })
            .await
            .map_err(|e| StorageError::Implementation(e.to_string()))?;
        self.inner.delete_contact(id).await
    }

    async fn set_cross_chain_swap(&self, swap: StoredCrossChainSwap) -> Result<(), StorageError> {
        let data_id = format!("{}:{}", swap.provider, swap.id);
        self.sync_service
            .set_outgoing_record(&RecordChangeRequest {
                id: RecordId::new(RecordType::CrossChainSwap.to_string(), &data_id),
                schema_version: RecordType::CrossChainSwap.schema_version(),
                updated_fields: serde_json::from_value(
                    serde_json::to_value(&swap)
                        .map_err(|e| StorageError::Serialization(e.to_string()))?,
                )
                .map_err(|e| StorageError::Serialization(e.to_string()))?,
            })
            .await
            .map_err(|e| StorageError::Implementation(e.to_string()))?;
        self.inner.set_cross_chain_swap(swap).await
    }

    async fn get_cross_chain_swap(
        &self,
        provider: String,
        id: String,
    ) -> Result<Option<StoredCrossChainSwap>, StorageError> {
        self.inner.get_cross_chain_swap(provider, id).await
    }

    async fn list_active_cross_chain_swaps(
        &self,
        provider: String,
    ) -> Result<Vec<StoredCrossChainSwap>, StorageError> {
        self.inner.list_active_cross_chain_swaps(provider).await
    }

    async fn add_outgoing_change(
        &self,
        record: UnversionedRecordChange,
    ) -> Result<u64, StorageError> {
        self.inner.add_outgoing_change(record).await
    }

    async fn complete_outgoing_sync(
        &self,
        record: Record,
        local_revision: u64,
    ) -> Result<(), StorageError> {
        self.inner
            .complete_outgoing_sync(record, local_revision)
            .await
    }

    async fn get_pending_outgoing_changes(
        &self,
        limit: u32,
    ) -> Result<Vec<OutgoingChange>, StorageError> {
        self.inner.get_pending_outgoing_changes(limit).await
    }

    async fn get_last_revision(&self) -> Result<u64, StorageError> {
        self.inner.get_last_revision().await
    }

    async fn insert_incoming_records(&self, records: Vec<Record>) -> Result<(), StorageError> {
        self.inner.insert_incoming_records(records).await
    }

    async fn delete_incoming_record(&self, record: Record) -> Result<(), StorageError> {
        self.inner.delete_incoming_record(record).await
    }

    async fn get_incoming_records(&self, limit: u32) -> Result<Vec<IncomingChange>, StorageError> {
        self.inner.get_incoming_records(limit).await
    }

    async fn get_latest_outgoing_change(&self) -> Result<Option<OutgoingChange>, StorageError> {
        self.inner.get_latest_outgoing_change().await
    }

    async fn update_record_from_incoming(&self, record: Record) -> Result<(), StorageError> {
        self.inner.update_record_from_incoming(record).await
    }

    async fn reset_sync_state(&self) -> Result<(), StorageError> {
        self.inner.reset_sync_state().await
    }

    async fn get_sync_records(&self, revision: u64) -> Result<Vec<Record>, StorageError> {
        self.inner.get_sync_records(revision).await
    }
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests;
