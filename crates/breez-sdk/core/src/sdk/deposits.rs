use std::{
    collections::HashSet,
    str::FromStr,
    sync::{Arc, Mutex},
    time::Duration,
};

use bitcoin::{
    Transaction,
    consensus::{encode::deserialize_hex, serialize},
    hex::DisplayHex,
};
use platform_utils::tokio;
use spark_wallet::{
    InstantStaticDepositPlan, InstantStaticDepositQuoteResult, ListTransfersRequest,
    SparkWalletError, TransferId, WalletTransfer,
};
use tracing::{debug, error, info, trace, warn};

use crate::{
    ClaimDeferredReason, ClaimDepositOutcome, ClaimDepositQuote, ClaimDepositRequest,
    ClaimDepositResponse, DepositInfo, Fee, FetchClaimDepositQuoteRequest,
    FetchClaimDepositQuoteResponse, InstantClaimStatus, ListUnclaimedDepositsRequest,
    ListUnclaimedDepositsResponse, MaxFee, Network, RefundDepositRequest, RefundDepositResponse,
    RefundState,
    chain::{FeeMarket, Outspend},
    error::SdkError,
    models::Payment,
    persist::UpdateDepositPayload,
    sdk::RuntimeEvent,
    utils::deposit_chain_syncer::TxOutput,
    utils::replacement::{Replaced, fee_paid_sats},
    utils::utxo_fetcher::{CachedUtxoFetcher, DetailedUtxo},
};

use super::{BreezSdk, CLAIM_TX_SIZE_VBYTES};

/// Confirmations a deposit needs before the operators treat it as mature. Mirrors
/// operator policy the SDK cannot observe directly.
fn maturity_confirmations(network: Network) -> u32 {
    match network {
        Network::Regtest => 1,
        Network::Mainnet | Network::Signet => 3,
    }
}

// Retry parameters for looking up the transfer created by a static deposit
// claim while it propagates across Spark operators.
const CLAIM_TRANSFER_LOOKUP_MAX_ATTEMPTS: u32 = 3;
const CLAIM_TRANSFER_LOOKUP_BASE_DELAY_MS: u64 = 500;

#[macros::instance_span]
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
#[allow(clippy::needless_pass_by_value)]
impl BreezSdk {
    pub async fn claim_deposit(
        &self,
        request: ClaimDepositRequest,
    ) -> Result<ClaimDepositResponse, SdkError> {
        self.maybe_ensure_spark_private_mode_initialized().await?;
        let detailed_utxo =
            CachedUtxoFetcher::new(self.chain_service.clone(), self.storage.clone())
                .fetch_detailed_utxo(&request.txid, request.vout)
                .await?;

        let ceiling =
            resolve_claim_ceiling(request.max_fee, self.config.max_deposit_claim_fee.clone());

        // Held for the whole attempt, so a sync pass or a second call on the same
        // outpoint cannot run one alongside it. Keyed on the parsed txid rather
        // than the caller's spelling of it, which `Txid::from_str` accepts in any
        // case: an uppercase txid would otherwise take a key the sync loop never
        // looks up, and slip past the guard.
        let txid = detailed_utxo.txid.to_string();
        let Some(_claim_guard) = self.claim_guards.try_acquire(TxOutput {
            txid: txid.clone(),
            vout: detailed_utxo.vout,
        }) else {
            return Err(SdkError::deposit_claim_in_progress(
                txid,
                detailed_utxo.vout,
            ));
        };

        let max_fee = ceiling.effective;

        // An unreadable depth counts as mature.
        let confirmations = self
            .deposit_confirmations(&request.txid)
            .await
            .unwrap_or_else(|e| {
                warn!(
                    "Could not read the chain depth for {}:{}: {e}",
                    request.txid, request.vout
                );
                u32::MAX
            });
        let stored = self.stored_deposit(&txid, detailed_utxo.vout).await?;
        let is_mature = self.is_deposit_mature_at(&detailed_utxo, confirmations, stored.as_ref());
        // A claim already has this deposit and an early one cannot be made twice.
        // Decided before the ceiling is recorded, so this leaves the deposit as it
        // was, the same as losing the claim guard does.
        if !is_mature
            && claim_already_made(
                stored
                    .as_ref()
                    .and_then(|d| d.instant_claim_status.as_ref()),
            )
        {
            return Err(SdkError::deposit_claim_in_progress(
                txid,
                detailed_utxo.vout,
            ));
        }
        self.store_max_claim_fee(
            &detailed_utxo,
            ceiling.stored.clone(),
            is_mature,
            stored.is_some(),
        )
        .await?;
        // Immature deposits take the early path, bounded by the same ceiling.
        if !is_mature {
            return self
                .instant_claim_deposit(&detailed_utxo, max_fee, ceiling.stored, confirmations)
                .await;
        }

        self.claim_mature_deposit(&detailed_utxo, max_fee).await
    }

    /// Quotes both ways of claiming a deposit, so the caller can offer a choice
    /// between claiming ahead of maturity for a spread and waiting for the cheaper
    /// claim at maturity.
    ///
    /// The early quote is requested from the provider on each call rather than read
    /// from cache, so call this when a user is deciding, not on a timer.
    ///
    /// Fails with `DepositTooSmall` for a deposit worth too little to claim at the
    /// current fees.
    pub async fn fetch_claim_deposit_quote(
        &self,
        request: FetchClaimDepositQuoteRequest,
    ) -> Result<FetchClaimDepositQuoteResponse, SdkError> {
        let detailed_utxo =
            CachedUtxoFetcher::new(self.chain_service.clone(), self.storage.clone())
                .fetch_detailed_utxo(&request.txid, request.vout)
                .await?;

        let fee_market = FeeMarket::new(self.chain_service.as_ref());
        let (confirmations, instant, mature) = tokio::join!(
            self.deposit_confirmations(&request.txid),
            self.fetch_instant_claim_quote(&detailed_utxo),
            self.fetch_mature_claim_quote(&detailed_utxo, &fee_market),
        );
        let confirmations = confirmations?;
        let mature = mature?;
        let stored = self
            .stored_deposit(&detailed_utxo.txid.to_string(), detailed_utxo.vout)
            .await?;
        let is_mature = self.is_deposit_mature_at(&detailed_utxo, confirmations, stored.as_ref());

        // Each claim runs under its own ceiling: the early one under the deposit's
        // own max fee when it has one, the one at maturity under the larger of that
        // and the configured one.
        let deposit_sats = detailed_utxo.value;
        let stored_max_fee = stored.as_ref().and_then(|d| d.max_claim_fee.as_ref());
        let instant_max_fee = stored_max_fee
            .or(self.config.max_deposit_claim_fee.as_ref())
            .cloned();
        let mature_max_fee = self
            .mature_claim_ceiling(stored_max_fee, deposit_sats, &fee_market)
            .await;
        let instant_max_fee_sats = self
            .resolve_max_claim_fee(instant_max_fee, &fee_market)
            .await?
            .map(|max_fee| max_fee.ceiling_sats(deposit_sats));
        let mature = ClaimDepositQuote {
            max_fee_sats: self
                .resolve_max_claim_fee(mature_max_fee, &fee_market)
                .await?
                .map(|max_fee| max_fee.ceiling_sats(deposit_sats)),
            ..mature
        };
        let instant = instant.map(|quote| ClaimDepositQuote {
            max_fee_sats: instant_max_fee_sats,
            ..quote
        });

        // Withhold the early claim unless it credits sooner than maturity. The
        // depth it becomes claimable at is reported, not filtered on.
        let instant = instant.filter(|quote| {
            let earlier = quote.confirmations_required < mature.confirmations_required;
            if is_mature || !earlier {
                info!(
                    "Withholding the early claim for {}:{}: {}",
                    request.txid,
                    request.vout,
                    if is_mature {
                        "the deposit has already matured".to_string()
                    } else {
                        format!(
                            "it credits at {} confirmations, no sooner than maturity at {}",
                            quote.confirmations_required, mature.confirmations_required
                        )
                    }
                );
            }
            !is_mature && earlier
        });

        Ok(FetchClaimDepositQuoteResponse {
            amount_sats: detailed_utxo.value,
            confirmations,
            instant,
            mature,
        })
    }

    pub async fn refund_deposit(
        &self,
        request: RefundDepositRequest,
    ) -> Result<RefundDepositResponse, SdkError> {
        let detailed_utxo =
            CachedUtxoFetcher::new(self.chain_service.clone(), self.storage.clone())
                .fetch_detailed_utxo(&request.txid, request.vout)
                .await?;

        let existing = self
            .storage
            .list_deposits()
            .await?
            .into_iter()
            .find(|d| d.txid == detailed_utxo.txid.to_string() && d.vout == detailed_utxo.vout);
        // Nothing stored means no refund to outbid.
        let fee_to_outbid = match &existing {
            Some(deposit) => self.refund_fee_to_outbid(&detailed_utxo, deposit).await?,
            None => None,
        };

        let tx = self
            .spark_wallet
            .refund_static_deposit(
                detailed_utxo.clone().tx,
                Some(detailed_utxo.vout),
                &request.destination_address,
                request.fee.into(),
            )
            .await?;
        let tx_hex = serialize(&tx).as_hex().to_string();
        let tx_id = tx.compute_txid().as_raw_hash().to_string();

        check_replacement_fee(&tx, detailed_utxo.value, fee_to_outbid)?;

        // `store_refund` only ever updates, so the row has to exist: without one the
        // refund would be broadcast, persisted nowhere and never rebroadcast. A
        // refund can be asked for before the background sync has inserted the row.
        // Insert it only once the operators have signed, so a txid and vout they do
        // not recognise leaves nothing behind.
        if existing.is_none() {
            // Mature: the operators only sign a refund once the deposit has enough
            // confirmations.
            self.storage
                .add_deposit(
                    detailed_utxo.txid.to_string(),
                    detailed_utxo.vout,
                    detailed_utxo.value,
                    true,
                )
                .await?;
        }

        // Store before broadcasting: a signed refund that is only in flight is
        // lost if the process dies, and the rebroadcast on sync needs it.
        self.store_refund(
            &detailed_utxo,
            &tx_hex,
            &tx_id,
            RefundState::BroadcastPending { last_error: None },
        )
        .await?;

        let broadcast_error = self
            .chain_service
            .broadcast_transaction(tx_hex.clone())
            .await
            .err();
        // Record why the broadcast was refused before returning, so the deposit
        // carries the reason rather than waiting for the next sync to retry.
        let state = match &broadcast_error {
            None => RefundState::Broadcast,
            Some(e) => RefundState::BroadcastPending {
                last_error: Some(e.to_string()),
            },
        };

        if let Err(e) = self
            .store_refund(&detailed_utxo, &tx_hex, &tx_id, state)
            .await
        {
            error!("Failed to record refund state: {e:?}");
        }

        if let Some(e) = broadcast_error {
            return Err(e.into());
        }
        Ok(RefundDepositResponse { tx_id, tx_hex })
    }

    #[allow(unused_variables)]
    pub async fn list_unclaimed_deposits(
        &self,
        request: ListUnclaimedDepositsRequest,
    ) -> Result<ListUnclaimedDepositsResponse, SdkError> {
        let deposits = self.storage.list_deposits().await?;
        Ok(ListUnclaimedDepositsResponse { deposits })
    }
}

impl BreezSdk {
    /// Claims a deposit that has matured. The claim settles synchronously, so the
    /// payment is returned with the response.
    async fn claim_mature_deposit(
        &self,
        detailed_utxo: &DetailedUtxo,
        max_fee: Option<MaxFee>,
    ) -> Result<ClaimDepositResponse, SdkError> {
        let fee_market = FeeMarket::new(self.chain_service.as_ref());
        match self.claim_utxo(detailed_utxo, max_fee, &fee_market).await {
            Ok(transfer_id) => {
                let transfer = self.lookup_claim_transfer_with_retry(transfer_id).await?;
                let payment: Payment = transfer.try_into()?;
                // Insert the payment before returning so callers that
                // immediately list payments see the claim.
                let should_emit_event = self.storage.apply_payment_update(payment.clone()).await?;
                self.storage
                    .delete_deposit(detailed_utxo.txid.to_string(), detailed_utxo.vout)
                    .await?;
                self.event_emitter
                    .emit_runtime_event(RuntimeEvent::DepositClaimed {
                        payment: Box::new(payment.clone()),
                        should_emit_event,
                    })
                    .await;
                Ok(ClaimDepositResponse {
                    outcome: ClaimDepositOutcome::Settled { payment },
                })
            }
            // An earlier claim took it, so the deposit is settled rather than
            // failed and records no claim error. The caller still gets the error:
            // the claim they asked for did not happen here.
            Err(e) if is_already_claimed_error(&e.to_string()) => {
                info!(
                    "Deposit {}:{} was already claimed, marking it",
                    detailed_utxo.txid, detailed_utxo.vout
                );
                self.storage
                    .update_deposit(
                        detailed_utxo.txid.to_string(),
                        detailed_utxo.vout,
                        UpdateDepositPayload::InstantClaim {
                            status: InstantClaimStatus::Claimed,
                        },
                    )
                    .await?;
                Err(e)
            }
            Err(e) => {
                error!("Failed to claim deposit: {e:?}");
                self.storage
                    .update_deposit(
                        detailed_utxo.txid.to_string(),
                        detailed_utxo.vout,
                        UpdateDepositPayload::ClaimError {
                            error: e.clone().into(),
                        },
                    )
                    .await?;
                Err(e)
            }
        }
    }

    /// Records the ceiling standing for a deposit. It is written before the claim is
    /// attempted, so it stands whatever that attempt does, and it governs every
    /// later automatic attempt, the one at maturity included.
    ///
    /// `update_deposit` is a no-op on a deposit with no row, which a manual claim
    /// can reach before the syncer has inserted one, so a ceiling to store inserts
    /// the row first.
    async fn store_max_claim_fee(
        &self,
        detailed_utxo: &DetailedUtxo,
        max_fee: Option<MaxFee>,
        is_mature: bool,
        row_exists: bool,
    ) -> Result<(), SdkError> {
        let txid = detailed_utxo.txid.to_string();
        if let Some(max_fee) = &max_fee {
            info!(
                "Recording max claim fee {max_fee:?} on deposit {txid}:{}",
                detailed_utxo.vout
            );
        } else {
            // Every claim that names no ceiling clears, so this is the ordinary
            // path and says nothing on its own.
            debug!(
                "Clearing any max claim fee on deposit {txid}:{}, \
                 which returns it to the configured one",
                detailed_utxo.vout
            );
        }
        if max_fee.is_some() && !row_exists {
            self.storage
                .add_deposit(
                    txid.clone(),
                    detailed_utxo.vout,
                    detailed_utxo.value,
                    is_mature,
                )
                .await?;
        }
        self.storage
            .update_deposit(
                txid,
                detailed_utxo.vout,
                UpdateDepositPayload::MaxClaimFee { max_fee },
            )
            .await?;
        Ok(())
    }

    /// Looks up the transfer produced by a static deposit claim, retrying
    /// while the Spark operators have not yet indexed it. The SSP commits
    /// the claim synchronously, but there is a brief window before the
    /// transfer becomes queryable from the operators; transient query
    /// errors are also retried. Returns the last error if every attempt
    /// fails.
    async fn lookup_claim_transfer_with_retry(
        &self,
        transfer_id: String,
    ) -> Result<WalletTransfer, SdkError> {
        let parsed_id = TransferId::from_str(&transfer_id).map_err(SdkError::Generic)?;
        let mut last_error: Option<SdkError> = None;

        for attempt in 0..CLAIM_TRANSFER_LOOKUP_MAX_ATTEMPTS {
            if attempt > 0 {
                let delay_ms = CLAIM_TRANSFER_LOOKUP_BASE_DELAY_MS
                    .saturating_mul(2u64.saturating_pow(attempt.saturating_sub(1)));
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                trace!(
                    "Retrying claim transfer lookup (attempt {}/{}) for transfer {transfer_id}",
                    attempt.saturating_add(1),
                    CLAIM_TRANSFER_LOOKUP_MAX_ATTEMPTS
                );
            }

            match self
                .spark_wallet
                .list_transfers(ListTransfersRequest {
                    transfer_ids: vec![parsed_id.clone()],
                    paging: None,
                })
                .await
            {
                Ok(mut resp) => {
                    if let Some(transfer) = resp.items.pop() {
                        return Ok(transfer);
                    }
                    last_error = None;
                }
                Err(e) => last_error = Some(e.into()),
            }
        }

        Err(last_error
            .unwrap_or_else(|| SdkError::Generic("transfer not found after claim".to_string())))
    }

    async fn store_refund(
        &self,
        detailed_utxo: &DetailedUtxo,
        tx_hex: &str,
        tx_id: &str,
        state: RefundState,
    ) -> Result<(), SdkError> {
        self.storage
            .update_deposit(
                detailed_utxo.txid.to_string(),
                detailed_utxo.vout,
                UpdateDepositPayload::Refund {
                    refund_tx: tx_hex.to_string(),
                    refund_txid: tx_id.to_string(),
                    state,
                },
            )
            .await?;
        Ok(())
    }

    /// Fee in sats that a new refund has to outbid, or `None` when there is
    /// nothing to outbid. `None` while the deposit output is unspent: a refund
    /// that never reached the network conflicts with nothing, so re-creating it
    /// at a lower fee has to stay possible.
    async fn refund_fee_to_outbid(
        &self,
        detailed_utxo: &DetailedUtxo,
        deposit: &DepositInfo,
    ) -> Result<Option<Replaced>, SdkError> {
        let Some(refund_tx) = deposit.refund_tx.as_ref() else {
            return Ok(None);
        };
        // A refund that cannot be decoded is no basis for holding a new one back.
        let Ok(tx) = deserialize_hex::<Transaction>(refund_tx) else {
            warn!(
                "Stored refund of deposit {}:{} does not decode, not requiring a fee bump",
                detailed_utxo.txid, detailed_utxo.vout
            );
            return Ok(None);
        };
        let stored = Replaced::spending(&tx, detailed_utxo.value);

        let outspend = self
            .chain_service
            .get_outspend(detailed_utxo.txid.to_string(), detailed_utxo.vout)
            .await;
        match outspend {
            Ok(Outspend::Unspent) => Ok(None),
            Ok(Outspend::Spent { txid, status, .. }) if status.confirmed => {
                Err(SdkError::InvalidInput(format!(
                    "Deposit {}:{} was already spent by {txid}",
                    detailed_utxo.txid, detailed_utxo.vout
                )))
            }
            // A conflicting transaction is on the network. The floor is the stored
            // refund's fee, which is the spender whenever this wallet made it. If
            // something else did, an underpriced replacement is refused by the
            // network rather than by this check.
            Ok(Outspend::Spent { .. }) => Ok(stored),
            // The outpoint cannot be read, so ask whether the stored refund itself
            // reached the network. That is authoritative, unlike the recorded state,
            // which a lost write can leave stale. Gating on a refund that never
            // landed would raise the bar on every retry, since each attempt stores
            // its own fee before broadcasting.
            Err(_) => {
                let Some(refund_txid) = deposit.refund_tx_id.clone() else {
                    return Ok(None);
                };
                match self.chain_service.get_transaction_status(refund_txid).await {
                    Ok(status) if status.confirmed => Err(SdkError::InvalidInput(format!(
                        "Deposit {}:{} was already refunded",
                        detailed_utxo.txid, detailed_utxo.vout
                    ))),
                    Ok(_) => Ok(stored),
                    Err(_) => Ok(None),
                }
            }
        }
    }

    /// Confirmations on the deposit transaction, 0 while it is unconfirmed. Needs
    /// two chain calls: a transaction reports the height it confirmed at, never its
    /// depth.
    pub(super) async fn deposit_confirmations(&self, txid: &str) -> Result<u32, SdkError> {
        self.deposit_confirmations_at_tip(txid, None).await
    }

    /// Confirmations on the deposit transaction against an already-known chain tip,
    /// which a caller resolving several deposits fetches once.
    pub(super) async fn deposit_confirmations_at_tip(
        &self,
        txid: &str,
        tip_height: Option<u32>,
    ) -> Result<u32, SdkError> {
        let status = self
            .chain_service
            .get_transaction_status(txid.to_string())
            .await?;
        // An unconfirmed transaction can still carry a height.
        if !status.confirmed {
            return Ok(0);
        }
        // Confirmed without a height: at least one deep.
        let Some(block_height) = status.block_height else {
            return Ok(1);
        };
        let tip_height = match tip_height {
            Some(tip) => tip,
            None => self.chain_service.tip_height().await?,
        };
        Ok(tip_height.saturating_sub(block_height).saturating_add(1))
    }

    /// Quotes claiming `detailed_utxo` ahead of maturity. `None` when the provider
    /// offers nothing for it, including when it cannot yet be quoted at all: this
    /// is one of two options being priced for display, so it reports absence
    /// rather than failing the call.
    async fn fetch_instant_claim_quote(
        &self,
        detailed_utxo: &DetailedUtxo,
    ) -> Option<ClaimDepositQuote> {
        let quote_result = self
            .spark_wallet
            .fetch_instant_static_deposit_quote(detailed_utxo.tx.clone(), Some(detailed_utxo.vout))
            .await
            .inspect_err(|e| {
                info!(
                    "No instant quote for {}:{}: {e}",
                    detailed_utxo.txid, detailed_utxo.vout
                );
            })
            .ok()?;
        let plan = quote_result
            .fulfillment_plans
            .iter()
            .min_by_key(|p| p.confirmations)?;
        // What the provider offered, before filtering.
        info!(
            "Early claim quoted for {}:{} ({} sats): credits {} at {} confirmations",
            detailed_utxo.txid,
            detailed_utxo.vout,
            detailed_utxo.value,
            quote_result.quote.credit_amount.original_value,
            plan.confirmations
        );
        Some(claim_deposit_quote(
            u32::try_from(plan.confirmations.unsigned_abs()).unwrap_or(u32::MAX),
            detailed_utxo.value,
            quote_result.quote.credit_amount.original_value,
            false,
        ))
    }

    /// Quotes claiming `detailed_utxo` at maturity. The provider may decline to
    /// quote a deposit that has not matured, so this falls back to an estimate
    /// from current on-chain fees, unless it refused the deposit as too small.
    async fn fetch_mature_claim_quote(
        &self,
        detailed_utxo: &DetailedUtxo,
        fee_market: &FeeMarket<'_>,
    ) -> Result<ClaimDepositQuote, SdkError> {
        match self
            .spark_wallet
            .fetch_static_deposit_claim_quote(detailed_utxo.tx.clone(), Some(detailed_utxo.vout))
            .await
        {
            Ok(quote) => Ok(claim_deposit_quote(
                maturity_confirmations(self.config.network),
                detailed_utxo.value,
                quote.credit_amount_sats,
                false,
            )),
            Err(e) if e.is_deposit_below_dust_limit() => {
                info!(
                    "Deposit {}:{} is too small to claim: {e}",
                    detailed_utxo.txid, detailed_utxo.vout
                );
                Err(mature_quote_error(e, detailed_utxo))
            }
            Err(e) => {
                info!(
                    "No mature quote for {}:{}, estimating: {e}",
                    detailed_utxo.txid, detailed_utxo.vout
                );
                let fee_sats = fee_market
                    .recommended_fees()
                    .await?
                    .fastest_fee
                    .saturating_mul(CLAIM_TX_SIZE_VBYTES);
                Ok(claim_deposit_quote(
                    maturity_confirmations(self.config.network),
                    detailed_utxo.value,
                    detailed_utxo.value.saturating_sub(fee_sats),
                    true,
                ))
            }
        }
    }

    /// Whether the deposit can be claimed at maturity rather than early: true if the
    /// operators say so, or the chain alone is deep enough. Either suffices because
    /// the stored flag is only as fresh as the last deposit sync, which need never
    /// have run, and trusting it alone pays a spread on a deposit that was already
    /// claimable at maturity.
    fn is_deposit_mature_at(
        &self,
        detailed_utxo: &DetailedUtxo,
        confirmations: u32,
        stored: Option<&DepositInfo>,
    ) -> bool {
        let stored_mature = stored.is_some_and(|d| d.is_mature);
        let required = maturity_confirmations(self.config.network);
        let is_mature = stored_mature || confirmations >= required;
        info!(
            "Deposit {}:{} is {} (operators: {}, chain: {}/{} confirmations)",
            detailed_utxo.txid,
            detailed_utxo.vout,
            if is_mature {
                "mature"
            } else {
                "not yet mature"
            },
            if stored_mature {
                "mature"
            } else {
                "not mature"
            },
            confirmations,
            required
        );
        is_mature
    }

    /// The stored row for one deposit, or `None` when the syncer has not recorded
    /// it yet.
    pub(super) async fn stored_deposit(
        &self,
        txid: &str,
        vout: u32,
    ) -> Result<Option<DepositInfo>, SdkError> {
        Ok(self
            .storage
            .list_deposits()
            .await?
            .into_iter()
            .find(|d| d.txid == txid && d.vout == vout))
    }

    /// Claims a specific not-yet-mature deposit instantly, on demand.
    /// The transfer settles asynchronously, so no payment is returned.
    async fn instant_claim_deposit(
        &self,
        detailed_utxo: &DetailedUtxo,
        max_fee: Option<MaxFee>,
        standing_max_fee: Option<MaxFee>,
        confirmations: u32,
    ) -> Result<ClaimDepositResponse, SdkError> {
        let fee_market = FeeMarket::new(self.chain_service.as_ref());
        let resolved_max_fee = self.resolve_max_claim_fee(max_fee, &fee_market).await?;
        let outcome = match self
            .instant_claim_utxo(detailed_utxo, resolved_max_fee, confirmations)
            .await
        {
            Ok(outcome) => outcome,
            // Transient quote-fetch failure: leave unmarked so a retry works.
            Err(e) => {
                error!("Instant claim transient error: {e:?}");
                return Err(e);
            }
        };

        self.store_early_claim_status(
            detailed_utxo,
            standing_max_fee,
            outcome.status(confirmations),
        )
        .await?;

        match &outcome {
            InstantClaimOutcome::Submitted(claim_id) => info!(
                "Instant claimed utxo {}:{} with claim_id: {claim_id}",
                detailed_utxo.txid, detailed_utxo.vout
            ),
            InstantClaimOutcome::Declined { error, .. } => {
                info!("Instant claim declined: {error}");
            }
        }
        Ok(instant_claim_response(&outcome))
    }

    /// Records how an early claim ended. The status is what stops a sync pass from
    /// claiming the deposit again, and `update_deposit` is a no-op on a deposit
    /// with no row. A pass deletes the row of a deposit it does not see yet, even
    /// while the claim runs, so the row is looked up here and not before the claim.
    /// A row added back also gets `standing_max_fee`, the ceiling the deleted row
    /// held, which later automatic attempts are bound by.
    async fn store_early_claim_status(
        &self,
        detailed_utxo: &DetailedUtxo,
        standing_max_fee: Option<MaxFee>,
        status: InstantClaimStatus,
    ) -> Result<(), SdkError> {
        let txid = detailed_utxo.txid.to_string();
        if self
            .stored_deposit(&txid, detailed_utxo.vout)
            .await?
            .is_none()
        {
            self.storage
                .add_deposit(txid.clone(), detailed_utxo.vout, detailed_utxo.value, false)
                .await?;
            if standing_max_fee.is_some() {
                self.storage
                    .update_deposit(
                        txid.clone(),
                        detailed_utxo.vout,
                        UpdateDepositPayload::MaxClaimFee {
                            max_fee: standing_max_fee,
                        },
                    )
                    .await?;
            }
        }
        self.storage
            .update_deposit(
                txid,
                detailed_utxo.vout,
                UpdateDepositPayload::InstantClaim { status },
            )
            .await?;
        Ok(())
    }

    /// Attempts an instant static deposit claim for `detailed_utxo`, ahead of
    /// maturity, bounded by the same fee ceiling the claim at maturity uses.
    /// `Ok(Submitted)` on a submitted claim, `Ok(Declined)` for a terminal outcome
    /// (no plan offered, spread over the ceiling, or a rejected claim), and `Err`
    /// for the transient cases that should be retried: a failed quote fetch (the
    /// SSP may not have indexed the tx yet) and a claim the SSP rejected for
    /// insufficient depth.
    pub(super) async fn instant_claim_utxo(
        &self,
        detailed_utxo: &DetailedUtxo,
        resolved_max_fee: Option<ResolvedMaxFee>,
        confirmations: u32,
    ) -> Result<InstantClaimOutcome, SdkError> {
        // An unresolved max fee is recorded as a zero ceiling: it admits nothing,
        // and unlike none it stays retryable once one is configured.
        let max_fee_sats = resolved_max_fee
            .as_ref()
            .map_or(0, |max_fee| max_fee.ceiling_sats(detailed_utxo.value));

        let quote_result = match self
            .spark_wallet
            .fetch_instant_static_deposit_quote(detailed_utxo.tx.clone(), Some(detailed_utxo.vout))
            .await
        {
            Ok(quote_result) => quote_result,
            // Too small to claim early says nothing about claiming at maturity,
            // which costs less.
            Err(e) if e.is_deposit_below_dust_limit() => {
                return Ok(InstantClaimOutcome::Declined {
                    error: e.into(),
                    max_fee_sats: None,
                    reason: ClaimDeferredReason::NoEarlyClaimAvailable,
                });
            }
            Err(e) => return Err(e.into()),
        };
        info!(
            "Instant quote for {}:{} ({} sats, ceiling {} sats)",
            detailed_utxo.txid, detailed_utxo.vout, detailed_utxo.value, max_fee_sats
        );
        debug!("Instant quote: {quote_result:?}");
        // Price the spread against the on-chain UTXO value we already hold, not the
        // SSP-reported deposit amount, so the fee gate does not depend on the quote.
        match select_instant_claim_plan(
            &quote_result,
            detailed_utxo.value,
            max_fee_sats,
            confirmations,
            maturity_confirmations(self.config.network),
        ) {
            InstantClaimPlan::Claimable(plan) => {
                match self
                    .spark_wallet
                    .claim_instant_static_deposit(
                        detailed_utxo.tx.clone(),
                        quote_result.quote,
                        plan,
                    )
                    .await
                {
                    Ok(claim_id) => Ok(InstantClaimOutcome::Submitted(claim_id)),
                    // A depth rejection: the deposit is below the plan's
                    // confirmations, or the operators disagree on how deep it is.
                    Err(e) if is_pending_confirmation_error(&e.to_string()) => Err(e.into()),
                    // The provider rejected the submission or could not be reached.
                    Err(e) => {
                        let error: SdkError = e.into();
                        Ok(InstantClaimOutcome::Declined {
                            reason: ClaimDeferredReason::ProviderDeclined {
                                message: error.to_string(),
                            },
                            error,
                            max_fee_sats: None,
                        })
                    }
                }
            }
            InstantClaimPlan::NoPlan => Ok(InstantClaimOutcome::Declined {
                error: SdkError::Generic("No instant claim plan available".to_string()),
                max_fee_sats: None,
                reason: ClaimDeferredReason::NoEarlyClaimAvailable,
            }),
            // A quote crediting more than the deposit is the provider's, not a
            // depth the deposit will reach.
            InstantClaimPlan::CreditAboveDeposit { credit_sats } => {
                let message = format!(
                    "Instant quote credits {credit_sats} sats for {}:{}, which is worth {} sats",
                    detailed_utxo.txid, detailed_utxo.vout, detailed_utxo.value
                );
                Ok(InstantClaimOutcome::Declined {
                    error: SdkError::Generic(message.clone()),
                    max_fee_sats: None,
                    reason: ClaimDeferredReason::ProviderDeclined { message },
                })
            }
            InstantClaimPlan::FeeExceeded { quoted_sats } => Ok(InstantClaimOutcome::Declined {
                error: SdkError::max_deposit_claim_fee_exceeded(
                    detailed_utxo.txid.to_string(),
                    detailed_utxo.vout,
                    resolved_max_fee.as_ref().map(|_| max_fee_sats),
                    quoted_sats,
                ),
                max_fee_sats: Some(max_fee_sats),
                reason: ClaimDeferredReason::MaxFeeExceeded {
                    required_fee_sats: quoted_sats,
                    max_fee_sats,
                },
            }),
        }
    }
}

/// Result of an instant claim attempt.
pub(super) enum InstantClaimOutcome {
    /// The claim was submitted and carries the claim id.
    Submitted(String),
    /// The claim was declined: no plan offered, the spread was over the ceiling,
    /// or the submission failed. `max_fee_sats` is the ceiling that declined it,
    /// unset when no ceiling was involved.
    Declined {
        error: SdkError,
        max_fee_sats: Option<u64>,
        reason: ClaimDeferredReason,
    },
}

impl InstantClaimOutcome {
    /// The status to persist on the deposit for this resolved outcome.
    pub(super) fn status(&self, confirmations: u32) -> InstantClaimStatus {
        match self {
            InstantClaimOutcome::Submitted(claim_id) => InstantClaimStatus::Submitted {
                claim_id: claim_id.clone(),
            },
            InstantClaimOutcome::Declined { max_fee_sats, .. } => InstantClaimStatus::Declined {
                max_fee_sats: *max_fee_sats,
                confirmations,
            },
        }
    }
}

/// Whether the provider rejected a claim because the deposit is already claimed,
/// which is a settled deposit reported as a failure. Neither the SSP nor the
/// operators return an error code for it, so the message is all there is to go
/// on.
pub(super) fn is_already_claimed_error(message: &str) -> bool {
    message.to_lowercase().contains("already been claimed")
}

/// Message fragments of the depth rejections that clear on their own. Neither the
/// SSP nor the operators return an error code for these, so the message is all
/// there is to go on. `enough confirmations` covers the SSP and the operators
/// alike, which differ only by contraction; the second covers the SSP's separate
/// "deep enough on some operators but not all" rejection.
const PENDING_CONFIRMATION_MARKERS: [&str; 2] =
    ["enough confirmations", "operators have not seen it"];

/// Whether a rejected claim is the SSP or the operators waiting for the UTXO to
/// reach the required depth, which clears within seconds. A phrasing outside
/// [`PENDING_CONFIRMATION_MARKERS`] is terminal, so the deposit stops being
/// retried and falls through to the claim at maturity.
fn is_pending_confirmation_error(message: &str) -> bool {
    let message = message.to_lowercase();
    PENDING_CONFIRMATION_MARKERS
        .iter()
        .any(|marker| message.contains(marker))
}

/// What an explicit claim runs under, and what it leaves standing on the deposit.
pub(super) struct ClaimCeiling {
    /// The ceiling to record on the deposit. `None` clears any standing one.
    pub stored: Option<MaxFee>,
    /// The ceiling this claim is held to.
    pub effective: Option<MaxFee>,
}

/// Resolves an explicit claim's ceiling. A requested ceiling becomes the deposit's
/// standing one, so later automatic attempts are held to what the caller chose here.
/// Requesting none claims under the configured ceiling and clears any standing one.
pub(super) fn resolve_claim_ceiling(
    requested: Option<MaxFee>,
    config_default: Option<MaxFee>,
) -> ClaimCeiling {
    ClaimCeiling {
        stored: requested.clone(),
        effective: requested.or(config_default),
    }
}

/// The ceiling an automatic claim at maturity runs under: whichever of the
/// deposit's own and the configured one admits more.
///
/// A deposit's ceiling governs whether it is claimed early. Letting a lowered one
/// also cap the claim at maturity would leave a deposit set below the on-chain
/// claim cost unclaimable until someone intervened, and that claim costs only what
/// the wallet would have paid anyway.
///
/// Takes both already resolved to sats: a fixed amount and a fee rate are not
/// comparable until they are.
pub(super) fn larger_ceiling(
    stored: &MaxFee,
    stored_sats: u64,
    config_default: &MaxFee,
    config_sats: u64,
) -> MaxFee {
    if stored_sats >= config_sats {
        stored.clone()
    } else {
        config_default.clone()
    }
}

/// The response for a resolved early claim. Neither outcome carries a payment: a
/// submitted claim settles asynchronously, and a declined one moved nothing.
pub(super) fn instant_claim_response(outcome: &InstantClaimOutcome) -> ClaimDepositResponse {
    let outcome = match outcome {
        InstantClaimOutcome::Submitted(_) => ClaimDepositOutcome::Submitted,
        InstantClaimOutcome::Declined { reason, .. } => ClaimDepositOutcome::Deferred {
            reason: reason.clone(),
        },
    };
    ClaimDepositResponse { outcome }
}

/// The error for a failed quote to claim `detailed_utxo` at maturity.
pub(super) fn mature_quote_error(e: SparkWalletError, detailed_utxo: &DetailedUtxo) -> SdkError {
    if e.is_deposit_below_dust_limit() {
        return SdkError::deposit_too_small(detailed_utxo.txid.to_string(), detailed_utxo.vout);
    }
    e.into()
}

/// Whether a claim has already taken this deposit, still settling or credited.
/// The chain and the operators go on reporting the UTXO until the provider
/// spends it, so a deposit that is already spoken for still appears unclaimed.
pub(super) fn claim_already_made(status: Option<&InstantClaimStatus>) -> bool {
    matches!(
        status,
        Some(InstantClaimStatus::Submitted { .. } | InstantClaimStatus::Claimed)
    )
}

/// Whether a deposit's standing ceiling has to be resolved for that deposit alone.
/// Only one that differs from the configured ceiling does: an equal one resolves to
/// the same sats as the ceiling already resolved once for the pass.
pub(super) fn needs_own_ceiling_resolution(
    stored: Option<&MaxFee>,
    config_default: Option<&MaxFee>,
) -> bool {
    stored.is_some() && stored != config_default
}

/// A max claim fee with its on-chain part priced at the current fee market. The
/// ceiling it comes to in sats still depends on the deposit, through its
/// proportional part. The fixed part is added on top.
#[derive(Debug, Clone)]
pub(super) struct ResolvedMaxFee {
    onchain: Fee,
    fixed_sats: u64,
    proportional_ppm: u32,
}

impl ResolvedMaxFee {
    pub(super) fn new(onchain: Fee, fixed_sats: u64, proportional_ppm: u32) -> Self {
        Self {
            onchain,
            fixed_sats,
            proportional_ppm,
        }
    }

    /// The most claiming a deposit worth `deposit_sats` may cost: the on-chain part
    /// over the claim tx size, plus the fixed part, plus the proportional part.
    pub(super) fn ceiling_sats(&self, deposit_sats: u64) -> u64 {
        let proportional =
            u128::from(deposit_sats).saturating_mul(u128::from(self.proportional_ppm)) / 1_000_000;
        self.onchain
            .to_sats(CLAIM_TX_SIZE_VBYTES)
            .saturating_add(self.fixed_sats)
            .saturating_add(u64::try_from(proportional).unwrap_or(u64::MAX))
    }
}

/// Prices one way of claiming a deposit, from the credit it would leave.
fn claim_deposit_quote(
    confirmations_required: u32,
    deposit_sats: u64,
    credit_amount_sats: u64,
    is_estimate: bool,
) -> ClaimDepositQuote {
    let fee_sats = deposit_sats.saturating_sub(credit_amount_sats);
    ClaimDepositQuote {
        confirmations_required,
        credit_amount_sats,
        fee_sats,
        max_fee_sats: None,
        is_estimate,
    }
}

/// Classification of an instant quote's shallowest plan against the fee ceiling.
enum InstantClaimPlan {
    /// The plan is within the ceiling and should be claimed.
    Claimable(InstantStaticDepositPlan),
    /// The quote carried no fulfillment plans at all.
    NoPlan,
    /// The SSP spread (`deposit - credit`) exceeds the ceiling. Carries the spread
    /// in sats for the decline message.
    FeeExceeded { quoted_sats: u64 },
    /// The quote credits more than the deposit is worth, so there is no spread to
    /// price. Carries the credit for the decline message.
    CreditAboveDeposit { credit_sats: u64 },
}

/// Selects the shallowest of the fulfillment plans the SSP returned with the
/// quote (the one crediting at the fewest confirmations) and checks the spread
/// (`deposit - credit`) against `max_fee_sats`, the same resolved ceiling the
/// claim at maturity is held to. An unset ceiling arrives here as zero, which
/// admits nothing.
fn select_instant_claim_plan(
    quote_result: &InstantStaticDepositQuoteResult,
    deposit_sats: u64,
    max_fee_sats: u64,
    confirmations: u32,
    maturity_confirmations: u32,
) -> InstantClaimPlan {
    let Some(plan) = quote_result
        .fulfillment_plans
        .iter()
        .min_by_key(|p| p.confirmations)
    else {
        return InstantClaimPlan::NoPlan;
    };
    // The deposit is deep enough to claim at maturity, so an early claim buys
    // nothing. The operator feed can still report it immature.
    if u64::from(confirmations) >= u64::from(maturity_confirmations) {
        return InstantClaimPlan::NoPlan;
    }
    // Skip plans that only credit once the deposit has matured anyway.
    let plan_confirmations = plan.confirmations.unsigned_abs();
    if plan_confirmations >= u64::from(maturity_confirmations) {
        return InstantClaimPlan::NoPlan;
    }
    // Skip plans the deposit is not deep enough for yet: submitting one is
    // rejected on depth.
    if plan_confirmations > u64::from(confirmations) {
        return InstantClaimPlan::NoPlan;
    }
    // Priced off the quote's credit, which is what the claim signs. A credit above
    // the deposit's own value is not a fee at all, and must not read as a free
    // claim: the claim rejects it at signing time, so reject it here where the
    // reason is still attributable.
    let credit_sats = quote_result.quote.credit_amount.original_value;
    let Some(quoted_sats) = deposit_sats.checked_sub(credit_sats) else {
        return InstantClaimPlan::CreditAboveDeposit { credit_sats };
    };
    if quoted_sats <= max_fee_sats {
        InstantClaimPlan::Claimable(plan.clone())
    } else {
        InstantClaimPlan::FeeExceeded { quoted_sats }
    }
}

/// Rejects a refund that cannot displace one already on the network. A
/// replacement only relays if it outbids the refund it conflicts with, and
/// overwriting the stored transaction with one that cannot relay would leave the
/// deposit with no way out.
fn check_replacement_fee(
    tx: &Transaction,
    deposit_value_sats: u64,
    pending: Option<Replaced>,
) -> Result<(), SdkError> {
    let Some(pending) = pending else {
        return Ok(());
    };
    let pending_fee_sats = pending.fee_sats;
    let required_fee_sats =
        pending.min_replacement_fee_sats(tx.vsize().try_into().unwrap_or(u64::MAX));
    let fee_sats = fee_paid_sats(tx, deposit_value_sats).ok_or_else(|| {
        SdkError::Generic("refund pays out more than the deposit holds".to_string())
    })?;
    if fee_sats < required_fee_sats {
        return Err(SdkError::refund_replacement_fee_too_low(
            pending_fee_sats,
            required_fee_sats,
        ));
    }
    Ok(())
}

/// Serialises claim attempts on the same deposit within this process.
///
/// A claim spends several seconds fetching a quote, transferring and signing
/// before anything reaches storage, so a second attempt starting in that window
/// finds no trace of the first. Holding the outpoint for the whole attempt closes
/// that, which persisted state cannot: it is only written once the claim returns.
#[derive(Clone, Default)]
pub(crate) struct ClaimGuards {
    in_flight: Arc<Mutex<HashSet<TxOutput>>>,
}

impl ClaimGuards {
    /// `None` when an attempt on this outpoint is already running.
    pub(crate) fn try_acquire(&self, outpoint: TxOutput) -> Option<ClaimGuard> {
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !in_flight.insert(outpoint.clone()) {
            return None;
        }
        Some(ClaimGuard {
            guards: self.clone(),
            outpoint,
        })
    }

    fn release(&self, outpoint: &TxOutput) {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(outpoint);
    }
}

/// Releases the outpoint when dropped, so a claim that fails or panics does not
/// leave it locked out.
pub(crate) struct ClaimGuard {
    guards: ClaimGuards,
    outpoint: TxOutput,
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        self.guards.release(&self.outpoint);
    }
}

#[cfg(test)]
mod tests;
