pub mod pool;

#[cfg(test)]
mod tests;

use breez_sdk_spark::StorageError;
use macros::async_trait;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use wasm_bindgen_futures::js_sys::Promise;

use std::collections::HashMap;

use crate::models::{
    Contact, DepositInfo, IncomingChange, LeafRecovery, ListContactsRequest, OutgoingChange,
    Payment, PaymentMetadata, Record, SetLnurlMetadataItem, StorageListPaymentsRequest,
    StoredCrossChainSwap, UnversionedRecordChange, UpdateDepositPayload, UpdateLeafRecovery,
    UpdateWatchedAddressPayload, WatchedDepositAddress,
};

pub struct WasmStorage {
    pub storage: Storage,
}

/// Helper function to convert JS exceptions to `StorageError` with detailed error logging
fn js_error_to_storage_error(js_error: JsValue) -> StorageError {
    let error_message = get_detailed_js_error(&js_error);
    StorageError::Implementation(error_message)
}

/// Extract detailed error information from a JavaScript error value
fn get_detailed_js_error(js_error: &JsValue) -> String {
    // Check for DomException which is common for IndexedDB errors
    if js_error.is_instance_of::<web_sys::DomException>() {
        let dom_exception = web_sys::DomException::from(js_error.clone());
        let name = dom_exception.name();
        let message = dom_exception.message();
        let code = dom_exception.code();

        return format!("IndexedDB error: {name} - {message} (code: {code})");
    }

    // Try to extract error as a JavaScript Error object
    if js_error.is_instance_of::<js_sys::Error>() {
        let error = js_sys::Error::from(js_error.clone());
        let message = error.message();
        let name = error.name();

        // Attempt to get the stack trace via toString() which often includes it
        let error_str = js_error
            .clone()
            .dyn_into::<js_sys::Object>()
            .map(|obj| obj.to_string().as_string().unwrap_or_default())
            .unwrap_or_default();

        return format!("JavaScript error: {name} - {message} (Details: {error_str})");
    }

    // If it's a string, use that directly
    if let Some(error_str) = js_error.as_string() {
        return format!("JavaScript error: {error_str}");
    }

    // For any other type of error value, try to stringify it
    if let Ok(json_str) = js_sys::JSON::stringify(js_error)
        && let Some(json) = json_str.as_string()
    {
        return format!("JavaScript error object: {json}");
    }

    // Fallback for when nothing else works
    "JavaScript storage operation failed (Unknown error type)".to_string()
}

fn should_emit_from_js(value: &JsValue) -> Result<bool, StorageError> {
    value.as_bool().ok_or_else(|| {
        StorageError::Implementation(
            "applyPaymentUpdate must return a boolean indicating whether to emit an event"
                .to_string(),
        )
    })
}

// This assumes that we'll always be running in a single thread (true for Wasm environments)
unsafe impl Send for WasmStorage {}
unsafe impl Sync for WasmStorage {}

#[async_trait]
impl breez_sdk_spark::Storage for WasmStorage {
    async fn get_cached_item(&self, key: String) -> Result<Option<String>, StorageError> {
        let promise = self
            .storage
            .get_cached_item(key)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        if result.is_null() || result.is_undefined() {
            Ok(None)
        } else {
            Ok(result.as_string())
        }
    }

    async fn set_cached_item(&self, key: String, value: String) -> Result<(), StorageError> {
        let promise = self
            .storage
            .set_cached_item(key, value)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn delete_cached_item(&self, key: String) -> Result<(), StorageError> {
        let promise = self
            .storage
            .delete_cached_item(key)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn list_payments(
        &self,
        request: breez_sdk_spark::StorageListPaymentsRequest,
    ) -> Result<Vec<breez_sdk_spark::Payment>, StorageError> {
        let promise = self
            .storage
            .list_payments(request.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let payments: Vec<Payment> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(payments.into_iter().map(std::convert::Into::into).collect())
    }

    async fn apply_payment_update(
        &self,
        payment: breez_sdk_spark::Payment,
    ) -> Result<bool, StorageError> {
        let promise = self
            .storage
            .apply_payment_update(payment.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;
        should_emit_from_js(&result)
    }

    async fn insert_payment_metadata(
        &self,
        payment_id: String,
        metadata: breez_sdk_spark::PaymentMetadata,
    ) -> Result<(), StorageError> {
        let metadata: PaymentMetadata = metadata.clone().into();
        let promise = self
            .storage
            .insert_payment_metadata(payment_id, metadata)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn get_payment_by_id(
        &self,
        id: String,
    ) -> Result<breez_sdk_spark::Payment, StorageError> {
        let promise = self
            .storage
            .get_payment_by_id(id)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let payment: Payment = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(payment.into())
    }

    async fn get_payment_by_invoice(
        &self,
        invoice: String,
    ) -> Result<Option<breez_sdk_spark::Payment>, StorageError> {
        let promise = self
            .storage
            .get_payment_by_invoice(invoice)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let payment: Option<Payment> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(payment.map(std::convert::Into::into))
    }

    async fn add_deposit(
        &self,
        txid: String,
        vout: u32,
        amount_sats: u64,
        is_mature: bool,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .add_deposit(txid, vout, amount_sats, is_mature)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn delete_deposit(&self, txid: String, vout: u32) -> Result<(), StorageError> {
        let promise = self
            .storage
            .delete_deposit(txid, vout)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn list_deposits(&self) -> Result<Vec<breez_sdk_spark::DepositInfo>, StorageError> {
        let promise = self
            .storage
            .list_deposits()
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let deposits: Vec<DepositInfo> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(deposits.into_iter().map(std::convert::Into::into).collect())
    }

    async fn update_deposit(
        &self,
        txid: String,
        vout: u32,
        payload: breez_sdk_spark::UpdateDepositPayload,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .update_deposit(txid, vout, payload.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn list_watched_deposit_addresses(
        &self,
    ) -> Result<Vec<breez_sdk_spark::WatchedDepositAddress>, StorageError> {
        let promise = self
            .storage
            .list_watched_deposit_addresses()
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let watched: Vec<WatchedDepositAddress> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(watched.into_iter().map(Into::into).collect())
    }

    async fn update_watched_deposit_address(
        &self,
        address: String,
        payload: breez_sdk_spark::UpdateWatchedAddressPayload,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .update_watched_deposit_address(address, payload.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn list_leaf_recoveries(
        &self,
    ) -> Result<Vec<breez_sdk_spark::LeafRecovery>, StorageError> {
        let promise = self
            .storage
            .list_leaf_recoveries()
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let leaf_recoveries: Vec<LeafRecovery> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(leaf_recoveries.into_iter().map(Into::into).collect())
    }

    async fn update_leaf_recovery(
        &self,
        update: breez_sdk_spark::UpdateLeafRecovery,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .update_leaf_recovery(update.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn set_lnurl_metadata(
        &self,
        metadata: Vec<breez_sdk_spark::SetLnurlMetadataItem>,
    ) -> Result<(), StorageError> {
        let metadata: Vec<SetLnurlMetadataItem> =
            metadata.into_iter().map(std::convert::Into::into).collect();
        let promise = self
            .storage
            .set_lnurl_metadata(metadata)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn get_payments_by_parent_ids(
        &self,
        parent_payment_ids: Vec<String>,
    ) -> Result<HashMap<String, Vec<breez_sdk_spark::Payment>>, StorageError> {
        let promise = self
            .storage
            .get_payments_by_parent_ids(parent_payment_ids)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        // JS returns { parentId: Payment[] }
        let js_map: HashMap<String, Vec<Payment>> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;

        // Convert WASM Payment to core Payment
        let result_map: HashMap<String, Vec<breez_sdk_spark::Payment>> = js_map
            .into_iter()
            .map(|(parent_id, children)| {
                (
                    parent_id,
                    children.into_iter().map(std::convert::Into::into).collect(),
                )
            })
            .collect();

        Ok(result_map)
    }

    async fn list_contacts(
        &self,
        request: breez_sdk_spark::ListContactsRequest,
    ) -> Result<Vec<breez_sdk_spark::Contact>, StorageError> {
        let request: ListContactsRequest = request.into();
        let promise = self
            .storage
            .list_contacts(request)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let contacts: Vec<Contact> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(contacts.into_iter().map(std::convert::Into::into).collect())
    }

    async fn get_contact(&self, id: String) -> Result<breez_sdk_spark::Contact, StorageError> {
        let promise = self
            .storage
            .get_contact(id)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        if result.is_null() || result.is_undefined() {
            return Err(StorageError::NotFound);
        }

        let contact: Contact = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(contact.into())
    }

    async fn insert_contact(&self, contact: breez_sdk_spark::Contact) -> Result<(), StorageError> {
        let contact: Contact = contact.into();
        let promise = self
            .storage
            .insert_contact(contact)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn delete_contact(&self, id: String) -> Result<(), StorageError> {
        let promise = self
            .storage
            .delete_contact(id)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn set_cross_chain_swap(
        &self,
        swap: breez_sdk_spark::StoredCrossChainSwap,
    ) -> Result<(), StorageError> {
        let swap: StoredCrossChainSwap = swap.into();
        let promise = self
            .storage
            .set_cross_chain_swap(swap)
            .map_err(js_error_to_storage_error)?;
        JsFuture::from(promise)
            .await
            .map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn get_cross_chain_swap(
        &self,
        provider: String,
        id: String,
    ) -> Result<Option<breez_sdk_spark::StoredCrossChainSwap>, StorageError> {
        let promise = self
            .storage
            .get_cross_chain_swap(provider, id)
            .map_err(js_error_to_storage_error)?;
        let result = JsFuture::from(promise)
            .await
            .map_err(js_error_to_storage_error)?;
        if result.is_null() || result.is_undefined() {
            return Ok(None);
        }
        let swap: StoredCrossChainSwap = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(swap.into()))
    }

    async fn list_active_cross_chain_swaps(
        &self,
        provider: String,
    ) -> Result<Vec<breez_sdk_spark::StoredCrossChainSwap>, StorageError> {
        let promise = self
            .storage
            .list_active_cross_chain_swaps(provider)
            .map_err(js_error_to_storage_error)?;
        let result = JsFuture::from(promise)
            .await
            .map_err(js_error_to_storage_error)?;
        let swaps: Vec<StoredCrossChainSwap> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(swaps.into_iter().map(std::convert::Into::into).collect())
    }

    async fn add_outgoing_change(
        &self,
        record: breez_sdk_spark::sync_storage::UnversionedRecordChange,
    ) -> Result<u64, StorageError> {
        let promise = self
            .storage
            .sync_add_outgoing_change(record.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let local_revision: u64 = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(local_revision)
    }

    async fn complete_outgoing_sync(
        &self,
        record: breez_sdk_spark::sync_storage::Record,
        local_revision: u64,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .sync_complete_outgoing_sync(record.into(), local_revision)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn get_pending_outgoing_changes(
        &self,
        limit: u32,
    ) -> Result<Vec<breez_sdk_spark::sync_storage::OutgoingChange>, StorageError> {
        let promise = self
            .storage
            .sync_get_pending_outgoing_changes(limit)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let changes: Vec<OutgoingChange> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(changes.into_iter().map(std::convert::Into::into).collect())
    }

    async fn get_last_revision(&self) -> Result<u64, StorageError> {
        let promise = self
            .storage
            .sync_get_last_revision()
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let revision: u64 = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(revision)
    }

    async fn insert_incoming_records(
        &self,
        records: Vec<breez_sdk_spark::sync_storage::Record>,
    ) -> Result<(), StorageError> {
        let records: Vec<Record> = records.into_iter().map(std::convert::Into::into).collect();
        let promise = self
            .storage
            .sync_insert_incoming_records(records)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn delete_incoming_record(
        &self,
        record: breez_sdk_spark::sync_storage::Record,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .sync_delete_incoming_record(record.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn get_incoming_records(
        &self,
        limit: u32,
    ) -> Result<Vec<breez_sdk_spark::sync_storage::IncomingChange>, StorageError> {
        let promise = self
            .storage
            .sync_get_incoming_records(limit)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let records: Vec<IncomingChange> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(records.into_iter().map(std::convert::Into::into).collect())
    }

    async fn get_latest_outgoing_change(
        &self,
    ) -> Result<Option<breez_sdk_spark::sync_storage::OutgoingChange>, StorageError> {
        let promise = self
            .storage
            .sync_get_latest_outgoing_change()
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        if result.is_null() || result.is_undefined() {
            return Ok(None);
        }

        let change_set: OutgoingChange = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(change_set.into()))
    }

    async fn update_record_from_incoming(
        &self,
        record: breez_sdk_spark::sync_storage::Record,
    ) -> Result<(), StorageError> {
        let promise = self
            .storage
            .sync_update_record_from_incoming(record.into())
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn reset_sync_state(&self) -> Result<(), StorageError> {
        let promise = self
            .storage
            .sync_reset_state()
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        future.await.map_err(js_error_to_storage_error)?;
        Ok(())
    }

    async fn get_sync_records(
        &self,
        revision: u64,
    ) -> Result<Vec<breez_sdk_spark::sync_storage::Record>, StorageError> {
        let promise = self
            .storage
            .sync_get_records(revision)
            .map_err(js_error_to_storage_error)?;
        let future = JsFuture::from(promise);
        let result = future.await.map_err(js_error_to_storage_error)?;

        let records: Vec<Record> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(records.into_iter().map(std::convert::Into::into).collect())
    }
}

#[wasm_bindgen(typescript_custom_section)]
const STORAGE_INTERFACE: &'static str = r#"export interface Storage {
    getCachedItem: (key: string) => Promise<string | null>;
    setCachedItem: (key: string, value: string) => Promise<void>;
    deleteCachedItem: (key: string) => Promise<void>;
    /**
     * List payments with optional filters and pagination.
     *
     * Leaves out payments nested under another (with a `parentPaymentId`),
     * unless a `paymentDetailsFilter` entry has the `conversionFilter`
     * `"ammUnsettled"`: then nested payments are listed too.
     *
     * Payments are ordered by timestamp, then by id in the same direction, so a
     * page boundary never splits payments that share a timestamp differently.
     * `offset` and `limit` count only the payments this call lists, as SQL
     * applies `OFFSET` after `WHERE`.
     */
    listPayments: (request: StorageListPaymentsRequest) => Promise<Payment[]>;
    /**
     * Insert or update a payment, applying a terminal-status guard.
     *
     * Returns `true` when the caller should emit a payment event (the row was
     * newly inserted, or its status transitioned). Returns `false` for
     * redundant same-status updates and for rejected updates that would
     * replace an already-terminal status.
     */
    applyPaymentUpdate: (payment: Payment) => Promise<boolean>;
    insertPaymentMetadata: (paymentId: string, metadata: PaymentMetadata) => Promise<void>;
    getPaymentById: (id: string) => Promise<Payment>;
    getPaymentByInvoice: (invoice: string) => Promise<Payment>;
    addDeposit: (txid: string, vout: number, amountSats: bigint, isMature: boolean) => Promise<void>;
    deleteDeposit: (txid: string, vout: number) => Promise<void>;
    listDeposits: () => Promise<DepositInfo[]>;
    updateDeposit: (txid: string, vout: number, payload: UpdateDepositPayload) => Promise<void>;
    listWatchedDepositAddresses: () => Promise<WatchedDepositAddress[]>;
    updateWatchedDepositAddress: (address: string, payload: UpdateWatchedAddressPayload) => Promise<void>;
    listLeafRecoveries: () => Promise<LeafRecovery[]>;
    updateLeafRecovery: (update: UpdateLeafRecovery) => Promise<void>;
    setLnurlMetadata: (metadata: SetLnurlMetadataItem[]) => Promise<void>;
    getPaymentsByParentIds: (parentPaymentIds: string[]) => Promise<{ [parentId: string]: Payment[] }>;
    listContacts: (request: ListContactsRequest) => Promise<Contact[]>;
    getContact: (id: string) => Promise<Contact>;
    insertContact: (contact: Contact) => Promise<void>;
    deleteContact: (id: string) => Promise<void>;
    setCrossChainSwap: (swap: StoredCrossChainSwap) => Promise<void>;
    getCrossChainSwap: (provider: string, id: string) => Promise<StoredCrossChainSwap | null>;
    listActiveCrossChainSwaps: (provider: string) => Promise<StoredCrossChainSwap[]>;
    /**
     * Queue a local change, and return its queue id.
     *
     * Ids start at 1 and go up in queue order. 0 is never one, since it means
     * "no queued change" to `syncCompleteOutgoingSync`.
     */
    syncAddOutgoingChange: (record: UnversionedRecordChange) => Promise<number>;
    /**
     * Store a record the server accepted and drop its queued change.
     *
     * `localRevision` is the id of the queued change, or 0 when there is none.
     * The cursor moves to `record.revision` only when that is the next one, so
     * it never skips a revision another device wrote.
     */
    syncCompleteOutgoingSync: (record: Record, localRevision: bigint) => Promise<void>;
    syncGetPendingOutgoingChanges: (limit: number) => Promise<OutgoingChange[]>;
    syncGetLastRevision: () => Promise<number>;
    /**
     * Insert incoming records from remote sync, and raise the cursor to the
     * highest of their revisions in the same transaction.
     */
    syncInsertIncomingRecords: (records: Record[]) => Promise<void>;
    syncDeleteIncomingRecord: (record: Record) => Promise<void>;
    syncGetIncomingRecords: (limit: number) => Promise<IncomingChange[]>;
    syncGetLatestOutgoingChange: () => Promise<OutgoingChange | null>;
    syncUpdateRecordFromIncoming: (record: Record) => Promise<void>;
    /**
     * Mark every synced record as not yet known to the current sync server.
     *
     * The records keep their data. Their revisions and the cursor become 0.
     * Incoming records at the stored record's revision are kept, with revision 0.
     * All others are deleted.
     * Implementations must do this atomically.
     */
    syncResetState: () => Promise<void>;
    /** Get the synced records whose revision is exactly `revision`. */
    syncGetRecords: (revision: bigint) => Promise<Record[]>;
}"#;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "Storage")]
    pub type Storage;

    #[wasm_bindgen(structural, method, js_name = getCachedItem, catch)]
    pub fn get_cached_item(this: &Storage, key: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = setCachedItem, catch)]
    pub fn set_cached_item(this: &Storage, key: String, value: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = deleteCachedItem, catch)]
    pub fn delete_cached_item(this: &Storage, key: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = listPayments, catch)]
    pub fn list_payments(
        this: &Storage,
        request: StorageListPaymentsRequest,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = applyPaymentUpdate, catch)]
    pub fn apply_payment_update(this: &Storage, payment: Payment) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = insertPaymentMetadata, catch)]
    pub fn insert_payment_metadata(
        this: &Storage,
        payment_id: String,
        metadata: PaymentMetadata,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = getPaymentById, catch)]
    pub fn get_payment_by_id(this: &Storage, id: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = getPaymentByInvoice, catch)]
    pub fn get_payment_by_invoice(this: &Storage, invoice: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = addDeposit, catch)]
    pub fn add_deposit(
        this: &Storage,
        txid: String,
        vout: u32,
        amount_sats: u64,
        is_mature: bool,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = deleteDeposit, catch)]
    pub fn delete_deposit(this: &Storage, txid: String, vout: u32) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = listDeposits, catch)]
    pub fn list_deposits(this: &Storage) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = updateDeposit, catch)]
    pub fn update_deposit(
        this: &Storage,
        txid: String,
        vout: u32,
        payload: UpdateDepositPayload,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = listWatchedDepositAddresses, catch)]
    pub fn list_watched_deposit_addresses(this: &Storage) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = updateWatchedDepositAddress, catch)]
    pub fn update_watched_deposit_address(
        this: &Storage,
        address: String,
        payload: UpdateWatchedAddressPayload,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = listLeafRecoveries, catch)]
    pub fn list_leaf_recoveries(this: &Storage) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = updateLeafRecovery, catch)]
    pub fn update_leaf_recovery(
        this: &Storage,
        update: UpdateLeafRecovery,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = setLnurlMetadata, catch)]
    pub fn set_lnurl_metadata(
        this: &Storage,
        metadata: Vec<SetLnurlMetadataItem>,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = getPaymentsByParentIds, catch)]
    pub fn get_payments_by_parent_ids(
        this: &Storage,
        parent_payment_ids: Vec<String>,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = listContacts, catch)]
    pub fn list_contacts(this: &Storage, request: ListContactsRequest) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = getContact, catch)]
    pub fn get_contact(this: &Storage, id: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = insertContact, catch)]
    pub fn insert_contact(this: &Storage, contact: Contact) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = deleteContact, catch)]
    pub fn delete_contact(this: &Storage, id: String) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = setCrossChainSwap, catch)]
    pub fn set_cross_chain_swap(
        this: &Storage,
        swap: StoredCrossChainSwap,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = getCrossChainSwap, catch)]
    pub fn get_cross_chain_swap(
        this: &Storage,
        provider: String,
        id: String,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = listActiveCrossChainSwaps, catch)]
    pub fn list_active_cross_chain_swaps(
        this: &Storage,
        provider: String,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncAddOutgoingChange, catch)]
    pub fn sync_add_outgoing_change(
        this: &Storage,
        record: UnversionedRecordChange,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncCompleteOutgoingSync, catch)]
    pub fn sync_complete_outgoing_sync(
        this: &Storage,
        record: Record,
        local_revision: u64,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncGetPendingOutgoingChanges, catch)]
    pub fn sync_get_pending_outgoing_changes(
        this: &Storage,
        limit: u32,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncGetLastRevision, catch)]
    pub fn sync_get_last_revision(this: &Storage) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncInsertIncomingRecords, catch)]
    pub fn sync_insert_incoming_records(
        this: &Storage,
        records: Vec<Record>,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncDeleteIncomingRecord, catch)]
    pub fn sync_delete_incoming_record(this: &Storage, record: Record) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncGetIncomingRecords, catch)]
    pub fn sync_get_incoming_records(this: &Storage, limit: u32) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncGetLatestOutgoingChange, catch)]
    pub fn sync_get_latest_outgoing_change(this: &Storage) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncUpdateRecordFromIncoming, catch)]
    pub fn sync_update_record_from_incoming(
        this: &Storage,
        record: Record,
    ) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncResetState, catch)]
    pub fn sync_reset_state(this: &Storage) -> Result<Promise, JsValue>;

    #[wasm_bindgen(structural, method, js_name = syncGetRecords, catch)]
    pub fn sync_get_records(this: &Storage, revision: u64) -> Result<Promise, JsValue>;
}
