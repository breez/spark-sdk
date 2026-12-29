use std::str::FromStr;
use std::sync::Arc;

use platform_utils::time::Instant;
use spark_wallet::{
    ListTransfersRequest, SparkWallet, TokenTransaction, TransferDirection, TransferId,
    TransferStatus, WalletTransfer,
};
use tracing::{debug, error, info, warn};

use crate::{
    ConversionInfo, ConversionStatus, EventEmitter, Payment, PaymentMetadata, PaymentStatus,
    PaymentType, Storage, StorageError,
    error::SdkError,
    events::SdkEvent,
    persist::{CachedAccountInfo, ObjectCacheRepository},
    sync::SparkSyncService,
    utils::conversions::{
        build_amm_conversion, build_crosschain_conversion, extract_conversion_info,
    },
    utils::token::token_transaction_to_payments,
};

/// Insert a payment through the storage status guard and emit when requested
/// and when the persisted status advances.
pub(crate) async fn record_payment_update(
    storage: &Arc<dyn Storage>,
    event_emitter: &EventEmitter,
    payment: Payment,
    emit_event: bool,
) -> bool {
    let should_emit = match storage.apply_payment_update(payment.clone()).await {
        Ok(should_emit) => should_emit,
        Err(err) => {
            error!("Failed to apply payment update {}: {err:?}", payment.id);
            return false;
        }
    };

    if should_emit {
        fill_success_action_if_completed(storage, &payment).await;
    }

    if emit_event && should_emit {
        get_payment_and_emit_event(storage, event_emitter, payment).await;
        true
    } else {
        false
    }
}

/// Fills in the success action of a Lightning send that just reached
/// completed in storage, wherever it got there from.
async fn fill_success_action_if_completed(storage: &Arc<dyn Storage>, payment: &Payment) {
    if is_completed_lightning_send(payment)
        && let Err(e) = crate::sdk::fill_lnurl_success_action(storage, &payment.id).await
    {
        warn!(
            "Failed to fill the success action of payment {}: {e:?}",
            payment.id
        );
    }
}

fn is_completed_lightning_send(payment: &Payment) -> bool {
    payment.payment_type == PaymentType::Send
        && payment.status == PaymentStatus::Completed
        && matches!(
            payment.details,
            Some(crate::PaymentDetails::Lightning { .. })
        )
}

/// Stores a payment the wallet has already sent. A storage failure is logged,
/// not returned: the funds have moved, and an error would show the caller a
/// paid send as failed, which a send without an idempotency key would pay
/// again on retry. The next sync stores the row.
pub(crate) async fn store_sent_payment(storage: &Arc<dyn Storage>, payment: &Payment) {
    match storage.apply_payment_update(payment.clone()).await {
        // A resumed send the provider already paid is stored as completed
        // here, so a later poll or sync sees no change and never fills it.
        Ok(true) => fill_success_action_if_completed(storage, payment).await,
        Ok(false) => {}
        Err(e) => warn!("Failed to store sent payment {}: {e:?}", payment.id),
    }
}

/// Gets the payment from storage to include already stored metadata and conversion details.
/// Emits the appropriate event based on its status. Falls back to the provided
/// payment if the storage lookup fails.
pub(crate) async fn get_payment_and_emit_event(
    storage: &Arc<dyn Storage>,
    event_emitter: &EventEmitter,
    payment: Payment,
) {
    let payment =
        match get_payment_with_conversion_details(payment.id.clone(), Arc::clone(storage)).await {
            Ok(payment) => payment,
            Err(e) => {
                warn!("Failed to fetch payment from storage: {e:?}");
                payment
            }
        };
    debug!("Emitting payment event: {payment:?}");
    event_emitter.emit(&SdkEvent::from_payment(payment)).await;
}

/// Writes `metadata` onto the payment row and announces the change with
/// `PaymentMetadataUpdated`.
///
/// Meant for writes that land after the payment's own status event, like a
/// provider monitor filling in conversion info. Writes done before that event
/// don't need it: the status event already carries the metadata.
pub(crate) async fn insert_payment_metadata_and_emit(
    storage: &Arc<dyn Storage>,
    event_emitter: &EventEmitter,
    payment_id: String,
    metadata: PaymentMetadata,
) -> Result<(), StorageError> {
    storage
        .insert_payment_metadata(payment_id.clone(), metadata)
        .await?;
    emit_payment_metadata_updated(storage, event_emitter, &payment_id).await;
    Ok(())
}

/// Emits `PaymentMetadataUpdated` for a payment whose metadata was just
/// written. Reads the payment back so the event carries the new details.
///
/// Silent when the payment row doesn't exist yet: the status event emitted
/// once it does will include the metadata.
pub(crate) async fn emit_payment_metadata_updated(
    storage: &Arc<dyn Storage>,
    event_emitter: &EventEmitter,
    payment_id: &str,
) {
    match get_payment_with_conversion_details(payment_id.to_string(), Arc::clone(storage)).await {
        Ok(payment) => {
            event_emitter
                .emit(&SdkEvent::PaymentMetadataUpdated { payment })
                .await;
        }
        Err(e) => debug!("Not emitting PaymentMetadataUpdated for {payment_id}: {e:?}"),
    }
}

/// Process an already-fetched Spark transfer, claiming it when the transfer is
/// incoming and awaiting our key tweak.
///
/// Returns `None` when the transfer is at a status we cannot yet finalise
/// from (e.g. still pending on the operator) — callers can then choose to
/// poll again, or to skip.
async fn process_spark_transfer_to_payment(
    spark_wallet: &SparkWallet,
    wallet_transfer: WalletTransfer,
) -> Result<Option<Payment>, SdkError> {
    let payment: Payment = match wallet_transfer.status {
        // Claimable — pull the leaves into the local tree-store and promote
        // the status before converting.
        TransferStatus::SenderKeyTweaked
            if wallet_transfer.direction == TransferDirection::Incoming =>
        {
            debug!(
                "process_spark_transfer_to_payment({}): claiming",
                wallet_transfer.id
            );
            spark_wallet
                .process_transfer(wallet_transfer)
                .await?
                .try_into()?
        }
        // Already terminal — convert as-is. `SenderKeyTweaked` is terminal
        // for the sender: its leaf keys belong to the receiver.
        TransferStatus::Completed | TransferStatus::SenderKeyTweaked => {
            wallet_transfer.try_into()?
        }
        // Terminal-failed — convert without claiming so callers see the
        // `Failed` payment.
        TransferStatus::Expired | TransferStatus::Returned => {
            debug!(
                "process_spark_transfer_to_payment({}): terminal-failed ({})",
                wallet_transfer.id, wallet_transfer.status
            );
            wallet_transfer.try_into()?
        }
        _ => return Ok(None),
    };
    Ok(Some(payment))
}

/// Process an already-fetched token transaction, updating the local token-output
/// store on terminal status.
///
/// Returns `None` when the matching payment isn't found in the transaction's
/// outputs or is still pending.
async fn process_token_transaction_to_payment(
    spark_wallet: &SparkWallet,
    storage: Arc<dyn Storage>,
    token_transaction: &TokenTransaction,
    tx_inputs_are_ours: bool,
    payment_id: &str,
) -> Result<Option<Payment>, SdkError> {
    let object_repository = ObjectCacheRepository::new(storage);
    let payments = token_transaction_to_payments(
        spark_wallet,
        &object_repository,
        token_transaction,
        tx_inputs_are_ours,
    )
    .await?;
    let Some(payment) = payments.into_iter().find(|p| p.id == payment_id) else {
        debug!(
            "process_token_transaction_to_payment({}): no output matches payment_id {payment_id}",
            token_transaction.hash
        );
        return Ok(None);
    };
    if payment.status == PaymentStatus::Pending {
        return Ok(None);
    }
    spark_wallet
        .process_token_transaction(token_transaction)
        .await?;
    Ok(Some(payment))
}

/// Fetch a payment by its id (Spark `transfer_id` or token `{hash}:{vout}`)
/// and process it.
///
/// Returns `Ok(None)` if the underlying transfer/token transaction isn't
/// yet visible on operators, or isn't at a status we can produce a terminal
/// `Payment` for.
pub(crate) async fn fetch_and_process_payment(
    spark_wallet: &SparkWallet,
    storage: Arc<dyn Storage>,
    payment_id: &str,
    tx_inputs_are_ours: bool,
) -> Result<Option<Payment>, SdkError> {
    if let Ok(transfer_id) = TransferId::from_str(payment_id) {
        let mut resp = spark_wallet
            .list_transfers(ListTransfersRequest {
                transfer_ids: vec![transfer_id],
                paging: None,
            })
            .await?;
        let Some(wallet_transfer) = resp.items.pop() else {
            debug!("fetch_and_process_payment({payment_id}): not yet visible on operators");
            return Ok(None);
        };
        debug!(
            "fetch_and_process_payment({payment_id}): spark transfer status={}",
            wallet_transfer.status
        );
        return process_spark_transfer_to_payment(spark_wallet, wallet_transfer).await;
    }

    let Some((tx_hash, _vout)) = payment_id.split_once(':') else {
        return Err(SdkError::Generic(format!(
            "Unrecognized payment_id format: {payment_id}"
        )));
    };
    let token_transactions = spark_wallet
        .get_token_transactions_by_hashes(vec![tx_hash.to_string()])
        .await?;
    let Some(token_transaction) = token_transactions.first() else {
        debug!("fetch_and_process_payment({payment_id}): not yet visible on operators");
        return Ok(None);
    };
    debug!(
        "fetch_and_process_payment({payment_id}): token tx status={:?}",
        token_transaction.status
    );
    process_token_transaction_to_payment(
        spark_wallet,
        storage,
        token_transaction,
        tx_inputs_are_ours,
        payment_id,
    )
    .await
}

/// Apply any cached metadata, refresh balances, then persist the payment
/// through the storage status guard (`record_payment_update`) and emit a
/// status event if storage reports the persisted status advanced. Balances
/// are refreshed before emitting so clients querying state in response to
/// the event observe the new balance. Returns whether an event was emitted.
pub(crate) async fn insert_payment_with_metadata(
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn Storage>,
    event_emitter: Arc<EventEmitter>,
    payment: Payment,
) -> bool {
    let sync_service =
        SparkSyncService::new(spark_wallet.clone(), storage.clone(), event_emitter.clone());
    if let Err(e) = sync_service.apply_payment_metadata(&payment).await {
        error!(
            "insert_payment_with_metadata({}): failed to apply payment metadata: {e:?}",
            payment.id
        );
    }

    if let Err(e) = update_balances(spark_wallet, storage.clone()).await {
        error!("insert_payment_with_metadata: failed to update balances: {e:?}");
    }

    record_payment_update(&storage, event_emitter.as_ref(), payment, true).await
}

/// Refresh the locally-cached balance snapshot (sats + token balances) from
/// the wallet and persist it to storage.
pub(crate) async fn update_balances(
    spark_wallet: Arc<SparkWallet>,
    storage: Arc<dyn Storage>,
) -> Result<CachedAccountInfo, SdkError> {
    let total_start = Instant::now();

    // Before the balance: a claim adds to the balance first and then lowers the
    // count, so this order never counts too few.
    let pending_claims = spark_wallet.pending_claims();
    let t = Instant::now();
    let balance_sats = spark_wallet.get_balance().await?;
    let get_balance_dt = t.elapsed();

    let t = Instant::now();
    let token_balances_raw = spark_wallet.get_token_balances().await?;
    let get_token_balances_dt = t.elapsed();
    let token_balances_count = token_balances_raw.len();
    let token_balances = token_balances_raw
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect();

    let object_repository = ObjectCacheRepository::new(storage.clone());

    let account_info = CachedAccountInfo {
        balance_sats,
        token_balances,
        pending_claims,
    };
    let t = Instant::now();
    object_repository.save_account_info(&account_info).await?;
    let save_dt = t.elapsed();

    debug!(
        "Balance updated for identity {}",
        spark_wallet.get_identity_public_key()
    );
    info!(
        "Balance updated successfully {} (total: {:?}, get_balance: {:?}, get_token_balances[{}]: {:?}, save_account_info: {:?})",
        balance_sats,
        total_start.elapsed(),
        get_balance_dt,
        token_balances_count,
        get_token_balances_dt,
        save_dt
    );
    Ok(account_info)
}

/// Gets a payment from storage by ID to include already stored payment metadata
/// and then enriches it with conversions by looking up related child payments
/// and the payment's own conversion info.
///
/// Builds conversions when either:
/// - the payment may have AMM legs linked to it (see [`may_have_amm_children`]), or
/// - the payment carries cross-chain `ConversionInfo` (Orchestra/Boltz sends)
pub async fn get_payment_with_conversion_details(
    id: String,
    storage: Arc<dyn Storage>,
) -> Result<Payment, SdkError> {
    let mut payment = storage.get_payment_by_id(id).await?;
    enrich_payment_conversions(&mut payment, &storage).await?;
    Ok(payment)
}

/// Whether AMM conversion legs may be linked to this payment as children: it
/// has a stored conversion status, or it is a receive that is itself the
/// delivered leg of a conversion (a self-transfer or a stable balance sweep).
/// The latter takes its status from its own `ConversionInfo::Amm`.
pub(crate) fn may_have_amm_children(payment: &Payment) -> bool {
    payment.conversion_details.is_some()
        || (payment.payment_type == PaymentType::Receive
            && matches!(
                extract_conversion_info(payment.details.clone()),
                Some(ConversionInfo::Amm { .. })
            ))
}

/// Enriches a single payment with its conversion details if applicable.
pub(crate) async fn enrich_payment_conversions(
    payment: &mut Payment,
    storage: &Arc<dyn Storage>,
) -> Result<(), SdkError> {
    let has_amm_children = may_have_amm_children(payment);
    let has_crosschain_info = extract_conversion_info(payment.details.clone())
        .is_some_and(|info| !matches!(info, ConversionInfo::Amm { .. }));

    if !has_amm_children && !has_crosschain_info {
        return Ok(());
    }

    let child_payments = if has_amm_children {
        let map = storage
            .get_payments_by_parent_ids(vec![payment.id.clone()])
            .await?;
        map.get(&payment.id).cloned()
    } else {
        None
    };

    apply_conversion_details(payment, child_payments.as_deref());
    Ok(())
}

/// Sets `payment.conversion_details` from the conversions built for it.
/// `child_payments` are the AMM legs linked to the payment.
///
/// A payment without a stored status takes it from its own conversion info.
/// A send whose stored status is `Completed` takes the status of a
/// cross-chain leg that has not completed, since the stored status only
/// covers the AMM leg that funded it.
pub(crate) fn apply_conversion_details(payment: &mut Payment, child_payments: Option<&[Payment]>) {
    let conversions = build_conversions(payment, child_payments);
    if conversions.is_empty() {
        return;
    }

    let crosschain_status = conversions
        .iter()
        .find(|c| c.provider != crate::models::ConversionProvider::Amm)
        .map(|c| c.status.clone());
    let is_send = payment.payment_type == PaymentType::Send;

    if let Some(ref mut cd) = payment.conversion_details {
        cd.conversions = conversions;
        if is_send
            && cd.status == ConversionStatus::Completed
            && let Some(status) = crosschain_status
        {
            cd.status = status;
        }
    } else {
        let status = extract_conversion_info(payment.details.clone())
            .map_or(ConversionStatus::Completed, |info| info.status().clone());
        payment.conversion_details = Some(crate::models::ConversionDetails {
            status,
            conversions,
        });
    }
}

/// Builds the ordered list of conversions for a payment from its child payments
/// and its own conversion info.
///
/// - AMM conversions are built from send/receive child payment pairs
/// - Cross-chain conversions are built from Orchestra/Boltz `ConversionInfo` on the parent
/// - Ordering is directional: Send = [AMM, cross-chain], Receive = [cross-chain, AMM]
pub(crate) fn build_conversions(
    payment: &Payment,
    child_payments: Option<&[Payment]>,
) -> Vec<crate::models::Conversion> {
    let mut amm_conversion = None;
    let mut crosschain_conversion = None;

    // Build AMM conversion from child payments.
    // For ongoing sends: both send+receive children exist.
    // For auto-conversions: only send child exists; the parent IS the receive side.
    if let Some(children) = child_payments {
        let send = children
            .iter()
            .find(|p| p.payment_type == PaymentType::Send);
        let recv = children
            .iter()
            .find(|p| p.payment_type == PaymentType::Receive);

        // A lone child still running is a sent leg nested before its
        // conversion delivered, so there is no other side to pair it with yet.
        let settled = |child: &Payment| {
            extract_conversion_info(child.details.clone())
                .is_none_or(|info| *info.status() != ConversionStatus::Pending)
        };
        // A receive nests the sent leg of its own conversion before it runs,
        // so only a parent carrying the swap is its other side.
        let parent_is_amm_leg = matches!(
            extract_conversion_info(payment.details.clone()),
            Some(crate::ConversionInfo::Amm { .. })
        );
        let pair = match (send, recv) {
            (Some(s), Some(r)) => Some((s, r)),
            // Only send child exists: parent is the receive side (auto-conversion, self-transfer)
            (Some(s), None) if settled(s) && parent_is_amm_leg => Some((s, payment)),
            // Only receive child exists: parent is the send side
            (None, Some(r)) if settled(r) => Some((payment, r)),
            _ => None,
        };

        if let Some((s, r)) = pair {
            match build_amm_conversion(s, r) {
                Ok(conv) => amm_conversion = Some(conv),
                Err(e) => warn!("Failed to build AMM conversion: {e}"),
            }
        }
    }

    // Build cross-chain conversion from parent's own ConversionInfo
    if let Some(info) = extract_conversion_info(payment.details.clone()) {
        crosschain_conversion = build_crosschain_conversion(&info, payment);
    }

    // Order directionally
    let mut conversions = Vec::new();
    match payment.payment_type {
        PaymentType::Send => {
            conversions.extend(amm_conversion);
            conversions.extend(crosschain_conversion);
        }
        PaymentType::Receive => {
            conversions.extend(crosschain_conversion);
            conversions.extend(amm_conversion);
        }
    }
    conversions
}

/// Resolves a Spark transfer ID or token transaction hash to a payment ID.
///
/// If `identifier` is a valid [`TransferId`] it is returned directly (Spark
/// transfers use the transfer ID as the payment ID). Otherwise we look up
/// the token transaction by hash and extract the payment ID from it.
///
/// Used by both `OrchestraTokenConverter` (conversions) and
/// `OrchestraService` (cross-chain sends) when attaching metadata to the
/// outgoing Spark payment.
pub(crate) async fn resolve_payment_id(
    identifier: &str,
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    tx_inputs_are_ours: bool,
) -> Result<String, SdkError> {
    use spark_wallet::TransferId;

    debug!("Resolving payment id for identifier: {identifier}");

    if let Ok(transfer_id) = TransferId::from_str(identifier) {
        return Ok(transfer_id.to_string());
    }

    // It's a token transaction hash — look up the transaction and derive the payment.
    let token_transactions = spark_wallet
        .get_token_transactions_by_hashes(vec![identifier.to_string()])
        .await
        .map_err(|e| SdkError::Generic(format!("Failed to get token transactions: {e}")))?;

    let token_transaction = token_transactions
        .first()
        .ok_or_else(|| SdkError::Generic("Token transaction not found".to_string()))?;

    let object_repository = ObjectCacheRepository::new(Arc::clone(storage));
    let payments = token_transaction_to_payments(
        spark_wallet,
        &object_repository,
        token_transaction,
        tx_inputs_are_ours,
    )
    .await?;

    payments
        .first()
        .map(|p| p.id.clone())
        .ok_or_else(|| SdkError::Generic("Payment id not found for token transaction".to_string()))
}

/// Inserts `metadata` against the payment row for `payment_id`, falling back to
/// caching it under `cache_key` on a storage write failure so the next sync's
/// [`SparkSyncService::apply_payment_metadata`] reapplies it into the row.
///
/// `cache_key` must be the sync-time lookup identifier (Lightning invoice, token
/// `tx_hash`, or Spark `payment.id`), not necessarily `payment_id` itself: token
/// payment ids carry a `:vout` suffix that `apply_payment_metadata` does not key
/// on. Errors only if both the insert and the cache write fail.
pub(crate) async fn insert_payment_metadata_with_cache_fallback(
    storage: &Arc<dyn Storage>,
    payment_id: String,
    cache_key: &str,
    metadata: PaymentMetadata,
) -> Result<(), SdkError> {
    if let Err(insert_err) = storage
        .insert_payment_metadata(payment_id.clone(), metadata.clone())
        .await
    {
        warn!(
            "Failed to insert payment metadata for {payment_id}: {insert_err}; caching under {cache_key} for reapplication on next sync"
        );
        ObjectCacheRepository::new(Arc::clone(storage))
            .save_payment_metadata(cache_key, &metadata)
            .await
            .map_err(|cache_err| {
                SdkError::Generic(format!(
                    "Failed to insert payment metadata ({insert_err}) and failed to cache it ({cache_err})"
                ))
            })?;
    }
    Ok(())
}

/// Inserts payment metadata by first resolving the identifier to a payment ID.
/// If the payment ID can't be resolved yet (async sync hasn't processed the
/// transfer), caches the metadata for later attachment. If the id resolves but
/// the row write fails, also falls back to caching (see
/// [`insert_payment_metadata_with_cache_fallback`]).
///
/// Returns the resolved payment ID, or the raw identifier if it was cached.
pub(crate) async fn resolve_and_insert_payment_metadata(
    identifier: &str,
    metadata: PaymentMetadata,
    spark_wallet: &SparkWallet,
    storage: &Arc<dyn Storage>,
    tx_inputs_are_ours: bool,
) -> Result<String, SdkError> {
    match resolve_payment_id(identifier, spark_wallet, storage, tx_inputs_are_ours).await {
        Ok(payment_id) => {
            debug!("Resolved payment id {payment_id} for identifier {identifier}");
            insert_payment_metadata_with_cache_fallback(
                storage,
                payment_id.clone(),
                identifier,
                metadata,
            )
            .await?;
            Ok(payment_id)
        }
        Err(e) => {
            debug!("Could not resolve payment id for {identifier}: {e}, caching metadata");
            let cache = ObjectCacheRepository::new(Arc::clone(storage));
            cache
                .save_payment_metadata(identifier, &metadata)
                .await
                .map_err(|e| SdkError::Generic(format!("Failed to cache payment metadata: {e}")))?;
            Ok(identifier.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ConversionInfo, ConversionStatus, SparkHtlcDetails, SparkHtlcStatus,
        models::{
            ConversionDetails, ConversionProvider, Payment, PaymentDetails, PaymentMethod,
            PaymentStatus, PaymentTokenMetadata, PaymentType, TokenTransactionType,
        },
    };

    #[test]
    fn a_transfer_claimed_after_the_balance_was_read_still_counts_as_missing() {
        let account_info = CachedAccountInfo {
            pending_claims: 60,
            ..Default::default()
        };

        assert_eq!(account_info.claims_missing(0), 60);
        assert_eq!(account_info.claims_missing(75), 75);
    }

    #[test]
    fn a_balance_saved_without_a_claim_count_can_be_read() {
        let saved = r#"{"balance_sats":21,"token_balances":{}}"#;

        let account_info: CachedAccountInfo = serde_json::from_str(saved).unwrap();

        assert_eq!(account_info.balance_sats, 21);
        assert_eq!(account_info.pending_claims, 0);
    }

    fn test_token_metadata() -> PaymentTokenMetadata {
        PaymentTokenMetadata {
            identifier: "token123".to_string(),
            issuer_public_key: "02abcdef".to_string(),
            name: "USD Balance".to_string(),
            ticker: "USDB".to_string(),
            decimals: 6,
            max_supply: 21_000_000,
            is_freezable: false,
        }
    }

    fn amm_info() -> ConversionInfo {
        ConversionInfo::Amm {
            pool_id: "pool_1".to_string(),
            conversion_id: "conv_1".to_string(),
            status: ConversionStatus::Completed,
            fee: Some(10),
            purpose: None,
            amount_adjustment: None,
            degradation: None,
        }
    }

    fn test_htlc_details() -> SparkHtlcDetails {
        SparkHtlcDetails {
            payment_hash: "hash123".to_string(),
            preimage: None,
            expiry_time: 0,
            status: SparkHtlcStatus::PreimageShared,
        }
    }

    fn token_child(id: &str, ptype: PaymentType) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type: ptype,
            status: PaymentStatus::Completed,
            amount: 1_500_000,
            fees: 0,
            timestamp: 1000,
            method: PaymentMethod::Token,
            details: Some(PaymentDetails::Token {
                metadata: test_token_metadata(),
                tx_hash: "tx_1".to_string(),
                tx_type: TokenTransactionType::Transfer,
                invoice_details: None,
                conversion_info: Some(amm_info()),
            }),
            conversion_details: None,
        }
    }

    fn spark_child(id: &str, ptype: PaymentType) -> Payment {
        Payment {
            id: id.to_string(),
            payment_type: ptype,
            status: PaymentStatus::Completed,
            amount: 1_500,
            fees: 0,
            timestamp: 1000,
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: Some(amm_info()),
            }),
            conversion_details: None,
        }
    }

    fn boltz_info() -> ConversionInfo {
        ConversionInfo::Boltz {
            swap_id: "swap_1".to_string(),
            chain: "solana".to_string(),
            chain_id: None,
            asset: "USDT".to_string(),
            asset_contract: None,
            recipient_address: "So1ana".to_string(),
            invoice: "lnbc1000n1p".to_string(),
            invoice_amount_sats: 100_000,
            asset_amount_in: Some(1_500_000),
            estimated_out: 1_450_000,
            delivered_amount: None,
            bridge_ref: None,
            status: ConversionStatus::Completed,
            fee_amount: Some(50_000),
            service_fee_amount: Some(1_500),
            service_fee_asset: None,
            max_slippage_bps: 100,
            quote_degraded: false,
            asset_decimals: 6,
        }
    }

    fn orchestra_info() -> ConversionInfo {
        ConversionInfo::Orchestra {
            order_id: "ord_1".to_string(),
            quote_id: "q_1".to_string(),
            chain: "base".to_string(),
            chain_id: None,
            asset: "USDC".to_string(),
            asset_contract: None,
            recipient_address: "0x1234".to_string(),
            asset_amount_in: Some(100_000_000),
            estimated_out: 99_500_000,
            delivered_amount: None,
            external_tx_hash: None,
            refund_tx_hash: None,
            status: ConversionStatus::Pending,
            fee_amount: Some(500_000),
            service_fee_amount: Some(500),
            service_fee_asset: Some("USDC".to_string()),
            service_fee_asset_decimals: Some(6),
            read_token: None,
            asset_decimals: 6,
        }
    }

    fn parent_send_lightning(info: ConversionInfo) -> Payment {
        Payment {
            id: "parent_1".to_string(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Completed,
            amount: 100_000,
            fees: 3,
            timestamp: 1000,
            method: PaymentMethod::Lightning,
            details: Some(PaymentDetails::Lightning {
                description: None,
                invoice: "lnbc1000n1p".to_string(),
                destination_pubkey: "02abc".to_string(),
                htlc_details: test_htlc_details(),
                lnurl_pay_info: None,
                lnurl_withdraw_info: None,
                lnurl_receive_metadata: None,
                conversion_info: Some(info),
            }),
            conversion_details: Some(ConversionDetails {
                status: ConversionStatus::Completed,
                conversions: vec![],
            }),
        }
    }

    fn parent_send_no_crosschain() -> Payment {
        Payment {
            id: "parent_1".to_string(),
            payment_type: PaymentType::Send,
            status: PaymentStatus::Completed,
            amount: 1_500,
            fees: 3,
            timestamp: 1000,
            method: PaymentMethod::Lightning,
            details: Some(PaymentDetails::Lightning {
                description: None,
                invoice: "lnbc1000n1p".to_string(),
                destination_pubkey: "02abc".to_string(),
                htlc_details: test_htlc_details(),
                lnurl_pay_info: None,
                lnurl_withdraw_info: None,
                lnurl_receive_metadata: None,
                conversion_info: None,
            }),
            conversion_details: Some(ConversionDetails {
                status: ConversionStatus::Completed,
                conversions: vec![],
            }),
        }
    }

    fn parent_receive_no_crosschain() -> Payment {
        Payment {
            id: "parent_1".to_string(),
            payment_type: PaymentType::Receive,
            status: PaymentStatus::Completed,
            amount: 1_500,
            fees: 0,
            timestamp: 1000,
            method: PaymentMethod::Spark,
            details: Some(PaymentDetails::Spark {
                invoice_details: None,
                htlc_details: None,
                conversion_info: None,
            }),
            conversion_details: Some(ConversionDetails {
                status: ConversionStatus::Completed,
                conversions: vec![],
            }),
        }
    }

    // --- build_conversions ordering tests ---

    #[test]
    fn send_amm_only() {
        let parent = parent_send_no_crosschain();
        let children = vec![
            token_child("c_send", PaymentType::Send),
            spark_child("c_recv", PaymentType::Receive),
        ];

        let conversions = build_conversions(&parent, Some(&children));
        assert_eq!(conversions.len(), 1);
        assert_eq!(conversions[0].provider, ConversionProvider::Amm);
    }

    #[test]
    fn send_crosschain_only() {
        let parent = parent_send_lightning(orchestra_info());
        let conversions = build_conversions(&parent, None);
        assert_eq!(conversions.len(), 1);
        assert_eq!(conversions[0].provider, ConversionProvider::Orchestra);
    }

    #[test]
    fn send_combined_amm_then_crosschain() {
        let parent = parent_send_lightning(boltz_info());
        let children = vec![
            token_child("c_send", PaymentType::Send),
            spark_child("c_recv", PaymentType::Receive),
        ];

        let conversions = build_conversions(&parent, Some(&children));
        assert_eq!(conversions.len(), 2);
        assert_eq!(
            conversions[0].provider,
            ConversionProvider::Amm,
            "AMM should be first for sends"
        );
        assert_eq!(
            conversions[1].provider,
            ConversionProvider::Boltz,
            "Cross-chain should be second for sends"
        );
    }

    #[test]
    fn receive_amm_only() {
        let parent = parent_receive_no_crosschain();
        let children = vec![
            spark_child("c_send", PaymentType::Send),
            token_child("c_recv", PaymentType::Receive),
        ];

        let conversions = build_conversions(&parent, Some(&children));
        assert_eq!(conversions.len(), 1);
        assert_eq!(conversions[0].provider, ConversionProvider::Amm);
    }

    #[test]
    fn receive_combined_crosschain_then_amm() {
        let mut parent = parent_receive_no_crosschain();
        // Add orchestra info to the receive parent
        parent.details = Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(orchestra_info()),
        });
        let children = vec![
            spark_child("c_send", PaymentType::Send),
            token_child("c_recv", PaymentType::Receive),
        ];

        let conversions = build_conversions(&parent, Some(&children));
        assert_eq!(conversions.len(), 2);
        assert_eq!(
            conversions[0].provider,
            ConversionProvider::Orchestra,
            "Cross-chain should be first for receives"
        );
        assert_eq!(
            conversions[1].provider,
            ConversionProvider::Amm,
            "AMM should be second for receives"
        );
    }

    #[test]
    fn pending_no_children() {
        let mut parent = parent_send_no_crosschain();
        parent.conversion_details = Some(ConversionDetails {
            status: ConversionStatus::Pending,
            conversions: vec![],
        });

        let conversions = build_conversions(&parent, None);
        assert!(conversions.is_empty());
    }

    /// A receive whose conversion is still running carries only its sent leg,
    /// which describes no conversion until the delivery arrives.
    #[test]
    fn a_lone_sent_leg_still_running_builds_no_conversion() {
        let parent = spark_child("received", PaymentType::Receive);
        let mut deposit = spark_child("deposit", PaymentType::Send);
        if let Some(PaymentDetails::Spark {
            conversion_info, ..
        }) = &mut deposit.details
        {
            *conversion_info = Some(with_status(amm_info(), ConversionStatus::Pending));
        }

        assert!(build_conversions(&parent, Some(&[deposit])).is_empty());
    }

    /// A receive whose own conversion failed carries only its sent leg, which
    /// is no conversion of the receive.
    #[test]
    fn a_lone_failed_sent_leg_under_a_plain_receive_builds_no_conversion() {
        let mut parent = spark_child("received", PaymentType::Receive);
        if let Some(PaymentDetails::Spark {
            conversion_info, ..
        }) = &mut parent.details
        {
            *conversion_info = None;
        }
        let mut deposit = spark_child("deposit", PaymentType::Send);
        if let Some(PaymentDetails::Spark {
            conversion_info, ..
        }) = &mut deposit.details
        {
            *conversion_info = Some(with_status(amm_info(), ConversionStatus::RefundNeeded));
        }

        assert!(build_conversions(&parent, Some(&[deposit])).is_empty());
    }

    /// An auto-conversion's received token pairs with its settled sent leg.
    #[test]
    fn a_lone_settled_sent_leg_pairs_with_its_parent() {
        let parent = token_child("received", PaymentType::Receive);
        let children = vec![spark_child("deposit", PaymentType::Send)];

        assert_eq!(build_conversions(&parent, Some(&children)).len(), 1);
    }

    // --- apply_conversion_details status roll-up tests ---

    fn with_status(mut info: ConversionInfo, status: ConversionStatus) -> ConversionInfo {
        *info.status_mut() = status;
        info
    }

    fn amm_children() -> Vec<Payment> {
        vec![
            token_child("c_send", PaymentType::Send),
            spark_child("c_recv", PaymentType::Receive),
        ]
    }

    /// Overall status of an AMM-funded send with a stored status of `stored`
    /// and a cross-chain leg at `crosschain`.
    fn rolled_up_status(
        stored: ConversionStatus,
        crosschain: ConversionStatus,
    ) -> ConversionStatus {
        let mut parent = parent_send_lightning(with_status(orchestra_info(), crosschain));
        parent.conversion_details = Some(ConversionDetails {
            status: stored,
            conversions: vec![],
        });
        apply_conversion_details(&mut parent, Some(&amm_children()));
        let details = parent.conversion_details.unwrap();
        assert_eq!(details.conversions.len(), 2);
        details.status
    }

    #[test]
    fn rollup_completed_send_takes_unfinished_crosschain_status() {
        for crosschain in [
            ConversionStatus::Pending,
            ConversionStatus::Failed,
            ConversionStatus::Refunded,
        ] {
            assert_eq!(
                rolled_up_status(ConversionStatus::Completed, crosschain.clone()),
                crosschain
            );
        }
    }

    #[test]
    fn rollup_completed_send_stays_completed_when_crosschain_completes() {
        assert_eq!(
            rolled_up_status(ConversionStatus::Completed, ConversionStatus::Completed),
            ConversionStatus::Completed
        );
    }

    #[test]
    fn rollup_keeps_unfinished_stored_status() {
        assert_eq!(
            rolled_up_status(ConversionStatus::Pending, ConversionStatus::Completed),
            ConversionStatus::Pending
        );
    }

    #[test]
    fn rollup_leaves_receives_unchanged() {
        let mut parent = parent_receive_no_crosschain();
        parent.details = Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(orchestra_info()),
        });
        let children = vec![
            spark_child("c_send", PaymentType::Send),
            token_child("c_recv", PaymentType::Receive),
        ];
        apply_conversion_details(&mut parent, Some(&children));
        assert_eq!(
            parent.conversion_details.unwrap().status,
            ConversionStatus::Completed
        );
    }

    #[test]
    fn rollup_derives_status_without_a_stored_one() {
        let mut payment = parent_send_lightning(orchestra_info());
        payment.conversion_details = None;
        apply_conversion_details(&mut payment, None);
        assert_eq!(
            payment.conversion_details.unwrap().status,
            ConversionStatus::Pending
        );
    }

    /// Storage is required by the signature but unreachable on this path: with
    /// `conversion_details` unset the child lookup is skipped, which is what
    /// makes the send and idempotent-replay call sites safe to run inline.
    #[cfg(feature = "sqlite")]
    fn test_storage() -> Arc<dyn Storage> {
        let mut dir = std::env::temp_dir();
        dir.push(format!("breez-enrich-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Arc::new(crate::SqliteStorage::new(&dir).unwrap())
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn enrich_derives_conversion_details_for_a_crosschain_send() {
        let mut payment = spark_child("p1", PaymentType::Send);
        payment.details = Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(orchestra_info()),
        });
        payment.conversion_details = None;

        enrich_payment_conversions(&mut payment, &test_storage())
            .await
            .unwrap();

        let details = payment
            .conversion_details
            .expect("cross-chain info should derive conversion details");
        assert_eq!(details.conversions.len(), 1);
        assert_eq!(
            details.conversions[0].provider,
            crate::models::ConversionProvider::Orchestra
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn enrich_is_a_noop_without_conversion_info() {
        let mut payment = spark_child("p1", PaymentType::Send);
        payment.conversion_details = None;

        enrich_payment_conversions(&mut payment, &test_storage())
            .await
            .unwrap();

        assert!(payment.conversion_details.is_none());
    }

    #[test]
    fn amm_children_are_looked_up_for_stored_status_or_an_amm_receive() {
        assert!(may_have_amm_children(&parent_send_no_crosschain()));
        assert!(may_have_amm_children(&spark_child(
            "r",
            PaymentType::Receive
        )));
        assert!(!may_have_amm_children(&token_child("s", PaymentType::Send)));

        let mut crosschain_receive = spark_child("x", PaymentType::Receive);
        crosschain_receive.details = Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: Some(orchestra_info()),
        });
        assert!(!may_have_amm_children(&crosschain_receive));
    }

    /// A self-transfer as `send_payment` stores it: both legs carry AMM info,
    /// the received leg has no stored status, and the sent leg is linked to it.
    #[cfg(feature = "sqlite")]
    async fn store_self_transfer(storage: &Arc<dyn Storage>, link_sent_leg: bool) {
        for payment in [
            spark_child("recv_1", PaymentType::Receive),
            token_child("sent_1", PaymentType::Send),
        ] {
            storage.apply_payment_update(payment).await.unwrap();
        }
        for (id, parent) in [
            ("recv_1", None),
            ("sent_1", link_sent_leg.then(|| "recv_1".to_string())),
        ] {
            storage
                .insert_payment_metadata(
                    id.to_string(),
                    PaymentMetadata {
                        parent_payment_id: parent,
                        conversion_info: Some(amm_info()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn self_transfer_receive_reports_its_amm_conversion() {
        let storage = test_storage();
        store_self_transfer(&storage, true).await;

        let payment = get_payment_with_conversion_details("recv_1".to_string(), storage)
            .await
            .unwrap();

        let details = payment
            .conversion_details
            .expect("the linked sent leg should give conversion details");
        assert_eq!(details.status, ConversionStatus::Completed);
        assert_eq!(details.conversions.len(), 1);
        let conversion = &details.conversions[0];
        assert_eq!(conversion.provider, ConversionProvider::Amm);
        assert_eq!(
            conversion.from.amount, 1_500_000,
            "from is the sent token leg"
        );
        assert_eq!(conversion.to.amount, 1_500, "to is the received sats leg");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn amm_receive_without_a_linked_leg_has_no_conversion_details() {
        let storage = test_storage();
        store_self_transfer(&storage, false).await;

        let payment = get_payment_with_conversion_details("recv_1".to_string(), storage)
            .await
            .unwrap();

        assert!(payment.conversion_details.is_none());
    }

    /// An AMM-funded cross-chain send as `complete_conversion_and_send` stores
    /// it: AMM children linked to the send, and a stored `Completed` status
    /// written once the AMM leg finishes, while the cross-chain leg is still
    /// in flight.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn stored_send_reports_the_crosschain_leg_status() {
        let storage = test_storage();
        let mut send = spark_child("send_1", PaymentType::Send);
        send.details = Some(PaymentDetails::Spark {
            invoice_details: None,
            htlc_details: None,
            conversion_info: None,
        });
        for payment in [
            send,
            token_child("c_send", PaymentType::Send),
            spark_child("c_recv", PaymentType::Receive),
        ] {
            storage.apply_payment_update(payment).await.unwrap();
        }
        for child in ["c_send", "c_recv"] {
            storage
                .insert_payment_metadata(
                    child.to_string(),
                    PaymentMetadata {
                        parent_payment_id: Some("send_1".to_string()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        let set_crosschain_status = |status| {
            let storage = Arc::clone(&storage);
            async move {
                storage
                    .insert_payment_metadata(
                        "send_1".to_string(),
                        PaymentMetadata {
                            conversion_info: Some(with_status(orchestra_info(), status)),
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
            }
        };
        set_crosschain_status(ConversionStatus::Pending).await;
        storage
            .insert_payment_metadata(
                "send_1".to_string(),
                PaymentMetadata {
                    conversion_status: Some(ConversionStatus::Completed),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        for status in [
            ConversionStatus::Pending,
            ConversionStatus::Failed,
            ConversionStatus::Completed,
        ] {
            set_crosschain_status(status.clone()).await;
            let payment =
                get_payment_with_conversion_details("send_1".to_string(), Arc::clone(&storage))
                    .await
                    .unwrap();
            let details = payment.conversion_details.unwrap();
            assert_eq!(details.conversions.len(), 2, "AMM and cross-chain legs");
            assert_eq!(details.status, status);
        }
    }

    #[cfg(feature = "sqlite")]
    struct CapturingListener {
        events: Arc<std::sync::Mutex<Vec<SdkEvent>>>,
    }

    #[cfg(feature = "sqlite")]
    #[macros::async_trait]
    impl crate::events::EventListener for CapturingListener {
        async fn on_event(&self, event: SdkEvent) {
            self.events.lock().unwrap().push(event);
        }
    }

    #[cfg(feature = "sqlite")]
    async fn emitter_with_capture() -> (EventEmitter, Arc<std::sync::Mutex<Vec<SdkEvent>>>) {
        let emitter = EventEmitter::new(false);
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        emitter
            .add_external_listener(Box::new(CapturingListener {
                events: Arc::clone(&events),
            }))
            .await;
        (emitter, events)
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn metadata_updated_carries_the_stored_payment() {
        let storage = test_storage();
        let payment = parent_send_no_crosschain();
        storage.apply_payment_update(payment.clone()).await.unwrap();
        let (emitter, events) = emitter_with_capture().await;

        emit_payment_metadata_updated(&storage, &emitter, &payment.id).await;

        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            SdkEvent::PaymentMetadataUpdated { payment: p } if p.id == payment.id
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn metadata_updated_is_silent_for_an_unknown_payment() {
        let storage = test_storage();
        let (emitter, events) = emitter_with_capture().await;

        emit_payment_metadata_updated(&storage, &emitter, "missing").await;

        assert!(events.lock().unwrap().is_empty());
    }

    /// Preimage the AES fixture is encrypted with, as the hex the payment
    /// stores it in.
    #[cfg(feature = "sqlite")]
    const AES_PREIMAGE: [u8; 32] = [7; 32];

    #[cfg(feature = "sqlite")]
    fn aes_success_action() -> crate::SuccessAction {
        let iv = [9u8; 16];
        let ciphertext = breez_sdk_common::lnurl::pay::AesSuccessActionData::encrypt(
            &AES_PREIMAGE,
            &iv,
            "your code is 1234",
        )
        .unwrap();
        crate::SuccessAction::Aes {
            data: crate::AesSuccessActionData {
                description: "Voucher".to_string(),
                ciphertext,
                iv: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, iv),
            },
        }
    }

    /// An LNURL send as a sync finds it after its own send call was lost:
    /// the LNURL info saved before sending, and the payment completed with
    /// its preimage.
    #[cfg(feature = "sqlite")]
    async fn store_recovered_lnurl_send(
        storage: &Arc<dyn Storage>,
        status: PaymentStatus,
        raw_success_action: crate::SuccessAction,
    ) -> Payment {
        storage
            .insert_payment_metadata(
                "recovered".to_string(),
                PaymentMetadata {
                    lnurl_pay_info: Some(crate::LnurlPayInfo {
                        ln_address: Some("shop@example.com".to_string()),
                        raw_success_action: Some(raw_success_action),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut payment = parent_send_no_crosschain();
        payment.id = "recovered".to_string();
        payment.status = status;
        if let Some(PaymentDetails::Lightning {
            htlc_details,
            conversion_info,
            ..
        }) = &mut payment.details
        {
            htlc_details.preimage =
                (status == PaymentStatus::Completed).then(|| hex::encode(AES_PREIMAGE));
            *conversion_info = None;
        }
        payment
    }

    #[cfg(feature = "sqlite")]
    fn stored_success_action(payment: &Payment) -> Option<crate::SuccessActionProcessed> {
        match &payment.details {
            Some(PaymentDetails::Lightning {
                lnurl_pay_info: Some(info),
                ..
            }) => info.processed_success_action.clone(),
            _ => None,
        }
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_synced_lnurl_send_gets_its_success_action_decrypted() {
        let storage = test_storage();
        let payment =
            store_recovered_lnurl_send(&storage, PaymentStatus::Completed, aes_success_action())
                .await;
        let (emitter, events) = emitter_with_capture().await;

        record_payment_update(&storage, &emitter, payment, true).await;

        let expected = Some(crate::SuccessActionProcessed::Aes {
            result: crate::AesSuccessActionDataResult::Decrypted {
                data: crate::AesSuccessActionDataDecrypted {
                    description: "Voucher".to_string(),
                    plaintext: "your code is 1234".to_string(),
                },
            },
        });
        let stored = storage
            .get_payment_by_id("recovered".to_string())
            .await
            .unwrap();
        assert_eq!(stored_success_action(&stored), expected);
        let events = events.lock().unwrap();
        assert!(matches!(
            &events[..],
            [SdkEvent::PaymentSucceeded { payment }] if stored_success_action(payment) == expected
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_paid_send_stored_directly_gets_its_success_action_decrypted() {
        let storage = test_storage();
        let payment =
            store_recovered_lnurl_send(&storage, PaymentStatus::Completed, aes_success_action())
                .await;

        store_sent_payment(&storage, &payment).await;

        let stored = storage
            .get_payment_by_id("recovered".to_string())
            .await
            .unwrap();
        assert!(matches!(
            stored_success_action(&stored),
            Some(crate::SuccessActionProcessed::Aes {
                result: crate::AesSuccessActionDataResult::Decrypted { .. }
            })
        ));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_pending_lnurl_send_keeps_its_success_action_raw() {
        let storage = test_storage();
        // A message needs no preimage, so only the payment status holds it back.
        let action = crate::SuccessAction::Message {
            data: crate::MessageSuccessActionData {
                message: "thanks".to_string(),
            },
        };
        let payment = store_recovered_lnurl_send(&storage, PaymentStatus::Pending, action).await;
        let (emitter, _events) = emitter_with_capture().await;

        record_payment_update(&storage, &emitter, payment, true).await;

        let stored = storage
            .get_payment_by_id("recovered".to_string())
            .await
            .unwrap();
        assert_eq!(stored_success_action(&stored), None);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn an_already_processed_success_action_is_left_alone() {
        let storage = test_storage();
        let payment =
            store_recovered_lnurl_send(&storage, PaymentStatus::Completed, aes_success_action())
                .await;
        let message = crate::SuccessActionProcessed::Message {
            data: crate::MessageSuccessActionData {
                message: "thanks".to_string(),
            },
        };
        storage
            .insert_payment_metadata(
                "recovered".to_string(),
                PaymentMetadata {
                    lnurl_pay_info: Some(crate::LnurlPayInfo {
                        raw_success_action: Some(aes_success_action()),
                        processed_success_action: Some(message.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let (emitter, _events) = emitter_with_capture().await;

        record_payment_update(&storage, &emitter, payment, true).await;

        let stored = storage
            .get_payment_by_id("recovered".to_string())
            .await
            .unwrap();
        assert_eq!(stored_success_action(&stored), Some(message));
    }
}
