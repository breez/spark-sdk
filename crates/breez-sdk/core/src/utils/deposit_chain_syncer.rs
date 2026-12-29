use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use futures::StreamExt;
use spark_wallet::SparkWallet;
use tracing::{error, info, warn};

use crate::{
    BitcoinChainService, DepositInfo, InstantClaimStatus, RefundState, SdkError,
    chain::{ChainServiceError, Outspend, TxStatus, Utxo},
    persist::{Storage, UpdateDepositPayload, UpdateWatchedAddressPayload},
    utils::deposit_address_watch::{
        AddressObservation, now_secs, observed_actions, plan_watch, unreported_utxos,
    },
    utils::utxo_fetcher::{CachedUtxoFetcher, DetailedUtxo},
};

const UTXO_PAGE_SIZE: u32 = 100;

/// How many watched addresses a pass looks up at the same time. Kept low because
/// public chain services limit the requests per IP address, and the fund
/// recovery scan can send its own beside these.
const CONCURRENT_ADDRESS_LOOKUPS: usize = 5;

pub struct DepositChainSyncer {
    storage: Arc<dyn Storage>,
    spark_wallet: Arc<SparkWallet>,
    utxo_fetcher: CachedUtxoFetcher,
    chain_service: Arc<dyn BitcoinChainService>,
}

#[derive(Eq, Hash, PartialEq, Clone)]
pub(crate) struct TxOutput {
    pub txid: String,
    pub vout: u32,
}

/// A deposit a sync pass found. Its transaction is not part of it: claiming
/// fetches that separately, so a deposit is known even while the chain service
/// cannot be reached.
#[derive(Debug, Clone)]
pub(crate) struct SyncedDeposit {
    pub txid: String,
    pub vout: u32,
    pub amount_sats: u64,
    pub is_mature: bool,
}

impl SyncedDeposit {
    pub fn key(&self) -> TxOutput {
        TxOutput {
            txid: self.txid.clone(),
            vout: self.vout,
        }
    }

    pub fn into_deposit_info(self) -> DepositInfo {
        DepositInfo {
            txid: self.txid,
            vout: self.vout,
            amount_sats: self.amount_sats,
            is_mature: self.is_mature,
            refund_tx: None,
            refund_tx_id: None,
            refund_state: None,
            claim_error: None,
            instant_claim_status: None,
            max_claim_fee: None,
        }
    }
}

impl From<(DetailedUtxo, bool)> for SyncedDeposit {
    fn from((utxo, is_mature): (DetailedUtxo, bool)) -> Self {
        Self {
            txid: utxo.txid.to_string(),
            vout: utxo.vout,
            amount_sats: utxo.value,
            is_mature,
        }
    }
}

impl DepositChainSyncer {
    pub fn new(
        chain_service: Arc<dyn BitcoinChainService>,
        storage: Arc<dyn Storage>,
        spark_wallet: Arc<SparkWallet>,
    ) -> Self {
        Self {
            storage: storage.clone(),
            spark_wallet,
            utxo_fetcher: CachedUtxoFetcher::new(chain_service.clone(), storage),
            chain_service,
        }
    }

    /// Returns every non-refunded deposit, recording each one in storage.
    pub async fn sync(&self) -> Result<Vec<SyncedDeposit>, SdkError> {
        info!("Syncing deposit UTXOs via identity");

        let mut deposits: HashMap<TxOutput, SyncedDeposit> = HashMap::new();
        let mut cursor = None;
        let mut hit_error = false;

        // The operators report each deposit's value, so recording one needs no
        // chain lookup unless that value is missing. On a page error we stop
        // paging but still reconcile what was read.
        loop {
            let (utxos, next_cursor) = match self
                .spark_wallet
                .get_utxos_for_identity(UTXO_PAGE_SIZE, cursor)
                .await
            {
                Ok(result) => result,
                Err(e) => {
                    if deposits.is_empty() {
                        // Rebroadcast pending refunds before surfacing the error:
                        // a refund retry must not depend on the operator feed.
                        if let Err(e) = self
                            .reconcile_deposits(&HashMap::new(), &HashSet::new(), true)
                            .await
                        {
                            warn!("Failed to reconcile deposits: {e}");
                        }
                        return Err(e.into());
                    }
                    warn!(
                        "Failed to fetch UTXOs page, processing {} fetched so far: {e}",
                        deposits.len()
                    );
                    hit_error = true;
                    break;
                }
            };

            for utxo in &utxos {
                let txid = utxo.txid.to_string();
                let Some(amount_sats) =
                    deposit_amount(&self.utxo_fetcher, &txid, utxo.vout, utxo.amount_sats).await
                else {
                    // Not recorded this pass, so no row may be deleted for lack of it.
                    hit_error = true;
                    continue;
                };
                let deposit = SyncedDeposit {
                    txid,
                    vout: utxo.vout,
                    amount_sats,
                    is_mature: utxo.is_mature,
                };
                if let Err(e) = self
                    .storage
                    .add_deposit(
                        deposit.txid.clone(),
                        deposit.vout,
                        deposit.amount_sats,
                        deposit.is_mature,
                    )
                    .await
                {
                    warn!(
                        "Failed to record deposit {}:{}: {e}",
                        deposit.txid, deposit.vout
                    );
                    hit_error = true;
                    continue;
                }
                deposits.insert(deposit.key(), deposit);
            }

            if next_cursor.is_none() {
                break;
            }
            cursor = next_cursor;
        }

        // The chain sees a deposit as soon as it is broadcast, which is what makes
        // a 0-conf claim possible; the operators only report it once it confirms.
        let mut confirmed_onchain: HashSet<TxOutput> = HashSet::new();
        if let Some(now) = now_secs() {
            let already_seen: HashSet<TxOutput> = deposits.keys().cloned().collect();
            let watch = sync_chain_watch(
                self.chain_service.as_ref(),
                &self.utxo_fetcher,
                &self.storage,
                &already_seen,
                now,
            )
            .await;
            deposits.extend(
                watch
                    .unconfirmed
                    .into_iter()
                    .map(|(key, found)| (key, SyncedDeposit::from(found))),
            );
            confirmed_onchain = watch.confirmed;
            if !watch.complete {
                hit_error = true;
            }
        } else {
            warn!("Skipping the deposit address watch: unusable system clock");
        }

        let refunded = self
            .reconcile_deposits(&deposits, &confirmed_onchain, hit_error)
            .await?;

        Ok(deposits
            .into_values()
            .filter(|deposit| !refunded.contains(&deposit.key()))
            .collect())
    }

    /// Removes stale deposits and checks refund confirmations.
    /// Returns the set of refunded outputs.
    /// `confirmed_onchain` holds outpoints the address watch saw confirmed. The two
    /// sources are read one after the other, so a block landing between them
    /// hides a deposit from both; this is the evidence that it is still there.
    async fn reconcile_deposits(
        &self,
        all_utxos: &HashMap<TxOutput, SyncedDeposit>,
        confirmed_onchain: &HashSet<TxOutput>,
        incomplete: bool,
    ) -> Result<HashSet<TxOutput>, SdkError> {
        let deposits = self.storage.list_deposits().await?;
        let mut refunded = HashSet::new();
        let mut refunded_deposits = Vec::new();
        for deposit in deposits {
            let key = TxOutput {
                txid: deposit.txid.clone(),
                vout: deposit.vout,
            };
            match deposit.refund_tx_id.clone() {
                Some(txid) => {
                    info!(
                        "Found refund transaction {}:{} deposit tx: {}",
                        txid, deposit.vout, deposit.txid
                    );
                    refunded.insert(key);
                    refunded_deposits.push(deposit);
                }
                None => {
                    if !incomplete
                        && deposit_unobserved(&key, all_utxos, confirmed_onchain)
                        && can_drop_unobserved_deposit(self.chain_service.as_ref(), &deposit).await
                    {
                        self.storage
                            .delete_deposit(deposit.txid, deposit.vout)
                            .await?;
                    }
                }
            }
        }

        for deposit in &refunded_deposits {
            self.resolve_refunded_deposit(deposit).await;
        }

        Ok(refunded)
    }

    /// Drives one refunded deposit towards a settled refund: drops it once its
    /// output is spent for good, and rebroadcasts the stored refund while it is
    /// not. Failures are logged, never propagated, so one deposit cannot stop
    /// the rest of the sync.
    async fn resolve_refunded_deposit(&self, deposit: &DepositInfo) {
        info!(
            "Checking refund of deposit {}:{}",
            deposit.txid, deposit.vout
        );
        let Some(refund_txid) = deposit.refund_tx_id.clone() else {
            return;
        };
        let state = deposit.refund_state.as_ref();

        // The refund's own confirmation settles most cases.
        let status = self
            .chain_service
            .get_transaction_status(refund_txid.clone())
            .await;
        let mut outpoint_checked = true;
        let action = if let Some(action) = refund_action_from_status(status.as_ref().ok(), state) {
            action
        } else {
            // The refund is not on chain: it either never got out, or another
            // transaction took the deposit. Only the outpoint tells those apart.
            let outspend = self
                .chain_service
                .get_outspend(deposit.txid.clone(), deposit.vout)
                .await;
            if let Err(e) = &outspend {
                warn!(
                    "Outspend lookup failed for deposit {}:{}, assuming the refund never landed: {e}",
                    deposit.txid, deposit.vout
                );
                outpoint_checked = false;
            }
            refund_action_from_outspend(outspend.as_ref().ok())
        };

        match action {
            RefundAction::Delete => {
                if let Err(e) = self
                    .storage
                    .delete_deposit(deposit.txid.clone(), deposit.vout)
                    .await
                {
                    error!(
                        "Failed to delete refunded deposit {}:{}: {e}",
                        deposit.txid, deposit.vout
                    );
                }
            }
            RefundAction::MarkBroadcast => {
                self.set_refund_state(deposit, RefundState::Broadcast).await;
            }
            RefundAction::Rebroadcast => {
                let Some(refund_tx) = deposit.refund_tx.clone() else {
                    return;
                };
                match self.chain_service.broadcast_transaction(refund_tx).await {
                    Ok(()) => {
                        info!(
                            "Rebroadcast refund of deposit {}:{}",
                            deposit.txid, deposit.vout
                        );
                        self.set_refund_state(deposit, RefundState::Broadcast).await;
                    }
                    Err(e) if already_on_network(&e.to_string()) => {
                        info!(
                            "Refund of deposit {}:{} is already on the network",
                            deposit.txid, deposit.vout
                        );
                        self.set_refund_state(deposit, RefundState::Broadcast).await;
                    }
                    Err(e) => {
                        warn!(
                            "Failed to rebroadcast refund of deposit {}:{}: {e}",
                            deposit.txid, deposit.vout
                        );
                        // The outpoint was not read, so this failure says nothing
                        // about where the refund is. Recording it would overwrite a
                        // `Broadcast` refund with an unrelated reason.
                        if outpoint_checked {
                            self.set_refund_state(
                                deposit,
                                RefundState::BroadcastPending {
                                    last_error: Some(e.to_string()),
                                },
                            )
                            .await;
                        }
                    }
                }
            }
            RefundAction::None => {}
        }
    }

    /// Records a state against the refund it was decided for. The deposits were
    /// read before the chain lookups, so a `refund_deposit` call can have stored a
    /// different refund since; the write is scoped to the observed txid and does
    /// nothing when that happens.
    async fn set_refund_state(&self, deposit: &DepositInfo, state: RefundState) {
        let Some(refund_txid) = deposit.refund_tx_id.clone() else {
            return;
        };
        if let Err(e) = self
            .storage
            .update_deposit(
                deposit.txid.clone(),
                deposit.vout,
                UpdateDepositPayload::RefundBroadcastState { refund_txid, state },
            )
            .await
        {
            error!(
                "Failed to update refund state of deposit {}:{}: {e}",
                deposit.txid, deposit.vout
            );
        }
    }
}

/// The amount to record for a deposit the operators reported. Its transaction is
/// the authority once fetched, and the operators' figure stands in until then.
/// `None` when neither gives a usable amount this pass.
async fn deposit_amount(
    utxo_fetcher: &CachedUtxoFetcher,
    txid: &str,
    vout: u32,
    reported_sats: u64,
) -> Option<u64> {
    if let Some(value) = utxo_fetcher.cached_value(txid, vout).await {
        if value != reported_sats {
            warn!(
                "Operators report {reported_sats} sats for deposit {txid}:{vout}, \
                 its transaction holds {value}"
            );
        }
        return Some(value);
    }
    if reported_sats > 0 {
        return Some(reported_sats);
    }
    // No real deposit is worth 0 sats, so this one only gets an amount from its
    // transaction.
    match utxo_fetcher.fetch_detailed_utxo(txid, vout).await {
        Ok(detailed_utxo) => Some(detailed_utxo.value),
        Err(e) => {
            warn!(
                "Deposit {txid}:{vout} was reported without an amount and its \
                 transaction is unavailable: {e}"
            );
            None
        }
    }
}

async fn fetch_and_record_deposit(
    utxo_fetcher: &CachedUtxoFetcher,
    storage: &Arc<dyn Storage>,
    txid: &str,
    vout: u32,
    is_mature: bool,
) -> Result<DetailedUtxo, SdkError> {
    let detailed_utxo = utxo_fetcher.fetch_detailed_utxo(txid, vout).await?;
    storage
        .add_deposit(
            detailed_utxo.txid.to_string(),
            detailed_utxo.vout,
            detailed_utxo.value,
            is_mature,
        )
        .await?;
    Ok(detailed_utxo)
}

/// What one address-watch pass saw.
pub(crate) struct ChainWatchResult {
    /// Unconfirmed deposits, which the claim cascade takes from here.
    pub unconfirmed: HashMap<TxOutput, (DetailedUtxo, bool)>,
    /// Outpoints seen confirmed on a watched address. Deliberately apart from
    /// `unconfirmed`: the operators own anything confirmed, so these must not
    /// reach the cascade and go down the immature branch. They are proof the
    /// deposit still exists, which is what reconciliation needs.
    pub confirmed: HashSet<TxOutput>,
    /// Whether every watched address was read.
    pub complete: bool,
}

impl ChainWatchResult {
    fn empty(complete: bool) -> Self {
        Self {
            unconfirmed: HashMap::new(),
            confirmed: HashSet::new(),
            complete,
        }
    }
}

/// Polls the watched addresses for deposits still in the mempool.
///
/// When an address could not be read, `complete` is false and the caller must
/// not delete deposit rows this pass: a row that was not re-observed has not
/// necessarily gone away.
pub(crate) async fn sync_chain_watch(
    chain_service: &dyn BitcoinChainService,
    utxo_fetcher: &CachedUtxoFetcher,
    storage: &Arc<dyn Storage>,
    already_seen: &HashSet<TxOutput>,
    now: u64,
) -> ChainWatchResult {
    let mut unconfirmed = HashMap::new();
    let mut confirmed = HashSet::new();
    let watched = match storage.list_watched_deposit_addresses().await {
        Ok(watched) => watched,
        Err(e) => {
            warn!("Failed to read the watched deposit addresses: {e}");
            return ChainWatchResult::empty(false);
        }
    };
    if watched.is_empty() {
        return ChainWatchResult::empty(true);
    }
    let plan = plan_watch(&watched, now);
    // Retiring these does not depend on the polling below, so it is safe even
    // when the pass turns out to be incomplete.
    for (address, issued_at) in plan.retire {
        apply_watch_write(
            storage,
            address,
            UpdateWatchedAddressPayload::Unwatch { issued_at },
        )
        .await;
    }

    // Collected before any deposit is recorded: the stream's open requests make
    // no progress while the loop below awaits, and could time out meanwhile.
    let reads: Vec<(String, Result<Vec<Utxo>, ChainServiceError>)> =
        futures::stream::iter(plan.poll.into_iter().map(|address| async move {
            let utxos = chain_service.get_address_utxos(address.clone()).await;
            (address, utxos)
        }))
        .buffer_unordered(CONCURRENT_ADDRESS_LOOKUPS)
        .collect()
        .await;

    let mut observations = HashMap::new();
    let mut complete = true;
    for (address, utxos) in reads {
        let utxos = match utxos {
            Ok(utxos) => utxos,
            Err(e) => {
                warn!("Failed to read the UTXOs of watched address {address}: {e}");
                complete = false;
                continue;
            }
        };
        let (confirmed_utxos, unconfirmed_utxos): (Vec<Utxo>, Vec<Utxo>) =
            utxos.into_iter().partition(|utxo| utxo.status.confirmed);
        confirmed.extend(confirmed_utxos.into_iter().map(|utxo| TxOutput {
            txid: utxo.txid,
            vout: utxo.vout,
        }));
        observations.insert(
            address.clone(),
            if unconfirmed_utxos.is_empty() {
                AddressObservation::NothingToClaim
            } else {
                AddressObservation::Claimable
            },
        );

        for new_utxo in unreported_utxos(unconfirmed_utxos, already_seen) {
            let is_mature = false;
            match fetch_and_record_deposit(
                utxo_fetcher,
                storage,
                &new_utxo.txid,
                new_utxo.vout,
                is_mature,
            )
            .await
            {
                Ok(detailed_utxo) => {
                    let key = TxOutput {
                        txid: detailed_utxo.txid.to_string(),
                        vout: detailed_utxo.vout,
                    };
                    unconfirmed.insert(key, (detailed_utxo, false));
                }
                Err(e) => {
                    warn!(
                        "Failed to fetch details of mempool deposit {}:{}: {e}",
                        new_utxo.txid, new_utxo.vout
                    );
                    complete = false;
                }
            }
        }
    }

    for (address, payload) in observed_actions(&watched, &observations, now) {
        apply_watch_write(storage, address, payload).await;
    }

    ChainWatchResult {
        unconfirmed,
        confirmed,
        complete,
    }
}

/// Whether a deposit neither the operators nor the chain watch reported this
/// pass can be deleted.
///
/// A deposit already claimed is held back, settling or credited. It leaves both
/// sources for as long as the provider takes to sweep the UTXO, and its status
/// is the only guard against claiming it twice, so it is kept until the outpoint
/// is spent.
///
/// Anything else is dropped. That is not a guarantee the deposit is settled:
/// the two sources are read one after the other, so a block landing between
/// them hides a deposit from both, and the row is deleted and re-announced
/// next pass. Transient and self-healing, at the cost of losing whatever
/// claim error or decline was recorded against it.
async fn can_drop_unobserved_deposit(
    chain_service: &dyn BitcoinChainService,
    deposit: &DepositInfo,
) -> bool {
    if !matches!(
        deposit.instant_claim_status,
        Some(InstantClaimStatus::Submitted { .. } | InstantClaimStatus::Claimed)
    ) {
        return true;
    }
    match chain_service
        .get_outspend(deposit.txid.clone(), deposit.vout)
        .await
    {
        Ok(Outspend::Spent { status, .. }) if status.confirmed => true,
        Ok(_) => false,
        // The backend does not know the outpoint, so the funding transaction
        // has left the mempool without confirming and there is nothing left
        // to protect. Only the built-in chain service reports this: a custom
        // one answers with a connectivity error and the row is kept.
        Err(ChainServiceError::NotFound(reason)) => {
            info!(
                "Funding transaction for claimed deposit {}:{} is gone, dropping it: {reason}",
                deposit.txid, deposit.vout
            );
            true
        }
        Err(e) => {
            warn!(
                "Outspend lookup failed for claimed deposit {}:{}, keeping it: {e}",
                deposit.txid, deposit.vout
            );
            false
        }
    }
}

/// Whether a pass turned up no evidence that a deposit still exists.
///
/// Being absent from the operator feed is not enough on its own. The two sources
/// are read one after the other, so a block landing between them hides a deposit
/// from both: the operators read it too early to see it confirmed, and the watch
/// reads it too late to see it unconfirmed. An outpoint the watch saw confirmed
/// counts as observed even though it is not claimable here.
fn deposit_unobserved(
    key: &TxOutput,
    all_utxos: &HashMap<TxOutput, SyncedDeposit>,
    confirmed_onchain: &HashSet<TxOutput>,
) -> bool {
    !all_utxos.contains_key(key) && !confirmed_onchain.contains(key)
}

/// Applies one watch-table write, logging rather than propagating a failure:
/// the watch only makes a deposit claimable sooner, so it must not fail a sync.
async fn apply_watch_write(
    storage: &Arc<dyn Storage>,
    address: String,
    payload: UpdateWatchedAddressPayload,
) {
    if let Err(e) = storage
        .update_watched_deposit_address(address.clone(), payload)
        .await
    {
        warn!("Failed to update watched deposit address {address}: {e}");
    }
}

/// What a refunded deposit needs next, given its output on chain and how far
/// its stored refund has got.
#[derive(Debug, PartialEq, Eq)]
enum RefundAction {
    /// The output is spent for good, so the deposit is settled and the row can go.
    Delete,
    /// The stored refund is on the network but not recorded as such.
    MarkBroadcast,
    /// Nothing is spending the output, so put the stored refund back out.
    Rebroadcast,
    /// A conflicting transaction is unconfirmed, or the state already matches.
    None,
}

/// Decides from the refund's own confirmation. A `None` status means it is not
/// on chain, which only the deposit output can resolve, so this returns `None`
/// for [`refund_action_from_outspend`].
fn refund_action_from_status(
    status: Option<&TxStatus>,
    state: Option<&RefundState>,
) -> Option<RefundAction> {
    match status {
        Some(status) if status.confirmed => Some(RefundAction::Delete),
        // It is on chain, so it did reach the network.
        Some(_) if !matches!(state, Some(RefundState::Broadcast)) => {
            Some(RefundAction::MarkBroadcast)
        }
        Some(_) => Some(RefundAction::None),
        None => None,
    }
}

/// Whether the broadcast was refused because the network already has the
/// transaction, which makes the rebroadcast a success. Bitcoin Core answers a
/// resend this way rather than accepting it again.
fn already_on_network(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("already in mempool")
        || error.contains("already in block chain")
        || error.contains("already in utxo set")
        || error.contains("already known")
        || error.contains("txn-already")
}

/// Decides from the deposit output, for a refund that is not on chain. `None`
/// means the lookup was unavailable.
fn refund_action_from_outspend(outspend: Option<&Outspend>) -> RefundAction {
    match outspend {
        // Another transaction took the deposit for good, so the deposit is
        // settled whichever refund did it.
        Some(Outspend::Spent { status, .. }) if status.confirmed => RefundAction::Delete,
        // The stored refund is not on the network, and an unconfirmed spender is
        // some other transaction. The stored refund never got out, so putting it
        // back is the only way it lands, and a rejection records why.
        _ => RefundAction::Rebroadcast,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod reconcile_tests;

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod chain_watch_tests;
