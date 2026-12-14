use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bitcoin::hashes::Hash;
use bitcoin::{FeeRate, Network};
use spark::services::TransferId;
use tokio::sync::broadcast;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status};
use tracing::{info, warn};

use crate::chain::{ChainRepository, ChainSync, ChainTip, Synced};
use crate::coop_exit::repository::{CoopExitRecord, CoopExitStore};
use crate::lightning::repository::{
    HoldInvoiceStatus, LightningReceiveRecord, LightningSendRecord, LightningStore,
    SendPaymentStatus,
};
use crate::pool::refund_outputs::RefundOutputs;
use crate::pool::restock::{PoolEvent, RestockService};
use crate::postgresql::PostgresLeafStore;
use crate::postgresql::Reported;
use crate::static_deposit::repository::{StaticDepositClaimRecord, StaticDepositClaimStore};
use crate::swap::SwapStore;
use crate::swap::repository::SwapDetail;
use crate::wallet::SspWallet;

pub mod ssp_internal_api {
    #![allow(clippy::all, clippy::pedantic)]
    tonic::include_proto!("ssp_internal");
}

use ssp_internal_api::{
    BalanceRequest, BalanceResponse, CoopExit, FundingBroadcast, GetInfoRequest, GetInfoResponse,
    GetLightningRequestRequest, GetLightningRequestResponse, GetStaticDepositClaimRequest,
    GetStaticDepositClaimResponse, LeafCount, LeafCounts, LeavesAvailable, LightningReceive,
    LightningSend, ListCoopExitsRequest, ListCoopExitsResponse, ListPendingLightningRequest,
    ListPendingLightningResponse, ListRefundOutputsRequest, ListRefundOutputsResponse,
    ListSwapsRequest, ListSwapsResponse, NewAddressRequest, NewAddressResponse,
    PoolEvent as ApiPoolEvent, PoolStatusRequest, PoolStatusResponse, RefundOutput,
    RequestRestockRequest, RequestRestockResponse, RestockDenomination, StaticDepositClaim,
    StopRequest, StopResponse, SubscribePoolEventsRequest, Swap, SwapLeaf,
    SweepRefundOutputsRequest, SweepRefundOutputsResponse, Utxo, UtxosRequest, UtxosResponse,
    onchain_wallet_server::OnchainWallet, pool_event, pool_server::Pool,
    ssp_manager_server::SspManager,
};
use ssp_internal_api::{Dispute, ListDisputesRequest, ListDisputesResponse};
use ssp_internal_api::{ListReservationsRequest, ListReservationsResponse, Reservation};

const DEFAULT_COOP_EXIT_LIMIT: u32 = 100;
const DEFAULT_SWAP_LIMIT: u32 = 100;

fn send_status_str(status: SendPaymentStatus) -> &'static str {
    match status {
        SendPaymentStatus::Pending => "pending",
        SendPaymentStatus::Succeeded => "succeeded",
        SendPaymentStatus::Failed => "failed",
    }
}

fn invoice_status_str(status: HoldInvoiceStatus) -> &'static str {
    match status {
        HoldInvoiceStatus::Pending => "pending",
        HoldInvoiceStatus::Settled => "settled",
        HoldInvoiceStatus::Cancelled => "cancelled",
        HoldInvoiceStatus::Failed => "failed",
    }
}

fn send_to_proto(record: &LightningSendRecord) -> LightningSend {
    LightningSend {
        id: record.id.clone(),
        user_identity_public_key: hex::encode(record.user_identity_public_key.serialize()),
        payment_hash: hex::encode(record.payment_hash.as_byte_array()),
        amount_sats: record.amount_sats,
        encoded_invoice: record.encoded_invoice.clone(),
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
        fee_sats: record.fee_sats,
        user_transfer_id: record.user_transfer_id.to_string(),
        ln_payment_id: record.ln_payment_id.as_ref().map(|p| p.0.clone()),
        has_preimage: record.preimage.is_some(),
        payment_status: send_status_str(record.payment_status).to_string(),
        leaves_claimed: record.leaves_claimed,
        is_complete: record.is_complete(),
    }
}

fn swap_leaf_to_proto(leaf: &crate::swap::repository::SwapLeaf) -> SwapLeaf {
    SwapLeaf {
        leaf_id: leaf.leaf_id.clone(),
        value_sats: leaf.value_sats.unsigned_abs(),
    }
}

fn swap_to_proto(detail: &SwapDetail) -> Swap {
    Swap {
        id: detail.swap.id.clone(),
        user_transfer_id: detail.swap.user_transfer_id.to_string(),
        total_amount_sats: detail.swap.total_amount_sats.unsigned_abs(),
        target_amount_sats: detail.swap.target_amount_sats.unsigned_abs(),
        fee_sats: detail.swap.fee_sats.unsigned_abs(),
        outbound: detail.outbound.iter().map(swap_leaf_to_proto).collect(),
        inbound: detail.inbound.iter().map(swap_leaf_to_proto).collect(),
    }
}

fn coop_exit_to_proto(record: &CoopExitRecord) -> CoopExit {
    CoopExit {
        id: record.id.clone(),
        user_identity_public_key: hex::encode(record.user_identity_public_key.serialize()),
        withdrawal_address: record.withdrawal_address.clone(),
        amount_sats: record.amount_sats,
        fee_sats: record.fee_sats,
        coop_exit_txid: record.coop_exit_txid.clone(),
        user_transfer_id: record.user_transfer_id.to_string(),
        completed: record.completed,
        broadcast_txid: record.broadcast_txid.clone(),
        leaves_claimed: record.leaves_claimed,
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
    }
}

fn static_deposit_claim_to_proto(record: &StaticDepositClaimRecord) -> StaticDepositClaim {
    StaticDepositClaim {
        id: record.id.clone(),
        user_identity_public_key: hex::encode(record.user_identity_public_key.serialize()),
        txid: record.txid.clone(),
        vout: record.vout,
        credit_amount_sats: record.credit_amount_sats,
        is_instant: record.is_instant,
        transfer_id: record.transfer_id.clone(),
        spend_broadcast_txid: record.spend_broadcast_txid.clone(),
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
        spend_confirmed: record.spend_confirmed,
    }
}

fn receive_to_proto(record: &LightningReceiveRecord) -> LightningReceive {
    LightningReceive {
        id: record.id.clone(),
        user_identity_public_key: hex::encode(record.user_identity_public_key.serialize()),
        payment_hash: hex::encode(record.payment_hash.as_byte_array()),
        amount_sats: record.amount_sats,
        encoded_invoice: record.encoded_invoice.clone(),
        created_at: record.created_at.to_rfc3339(),
        updated_at: record.updated_at.to_rfc3339(),
        transfer_id: record.transfer_id.as_ref().map(ToString::to_string),
        transfer_amount_sats: record.transfer_amount_sats,
        has_preimage: record.preimage.is_some(),
        invoice_status: invoice_status_str(record.invoice_status).to_string(),
        expires_at: record.expires_at.to_rfc3339(),
        memo: record.memo.clone(),
    }
}

pub struct ServerParams<R>
where
    R: ChainRepository,
{
    pub chain_tip: ChainTip,
    pub synced: Synced,
    pub network: Network,
    pub token: CancellationToken,
    pub wallet: Arc<SspWallet<R>>,
    pub lightning_store: Arc<dyn LightningStore>,
    pub coop_exit_store: Arc<dyn CoopExitStore>,
    pub static_deposit_store: Arc<dyn StaticDepositClaimStore>,
    pub swap_store: Arc<dyn SwapStore>,
}

pub struct Server {
    chain_tip: ChainTip,
    synced: Synced,
    network: Network,
    token: CancellationToken,
    lightning_store: Arc<dyn LightningStore>,
    coop_exit_store: Arc<dyn CoopExitStore>,
    static_deposit_store: Arc<dyn StaticDepositClaimStore>,
    swap_store: Arc<dyn SwapStore>,
}

impl Server {
    pub fn new<R: ChainRepository>(params: &ServerParams<R>) -> Self {
        Self {
            chain_tip: params.chain_tip.clone(),
            synced: params.synced.clone(),
            network: params.network,
            token: params.token.clone(),
            lightning_store: Arc::clone(&params.lightning_store),
            coop_exit_store: Arc::clone(&params.coop_exit_store),
            static_deposit_store: Arc::clone(&params.static_deposit_store),
            swap_store: Arc::clone(&params.swap_store),
        }
    }
}

pub struct WalletServer<R: ChainRepository> {
    wallet: Arc<SspWallet<R>>,
}

impl<R: ChainRepository> WalletServer<R> {
    pub fn new(params: &ServerParams<R>) -> Self {
        Self {
            wallet: Arc::clone(&params.wallet),
        }
    }
}

#[tonic::async_trait]
impl SspManager for Server {
    async fn get_info(
        &self,
        _request: tonic::Request<GetInfoRequest>,
    ) -> Result<tonic::Response<GetInfoResponse>, tonic::Status> {
        let (tip, synced, bitcoind) = match self.synced.chain_sync(&self.chain_tip) {
            ChainSync::Synced { tip } => (Some(tip), true, None),
            ChainSync::NotSynced { record, bitcoind } => (record, false, bitcoind),
        };
        Ok(tonic::Response::new(GetInfoResponse {
            network: self.network.to_string(),
            block_height: tip.as_ref().map(|tip| tip.height),
            block_hash: tip.map(|tip| tip.hash.to_string()),
            synced,
            bitcoind_block_height: bitcoind.map(|bitcoind| bitcoind.height),
            bitcoind_synced: bitcoind.map(|bitcoind| bitcoind.synced),
        }))
    }

    async fn stop(
        &self,
        _request: tonic::Request<StopRequest>,
    ) -> Result<tonic::Response<StopResponse>, tonic::Status> {
        info!("stop requested via internal API");
        self.token.cancel();
        Ok(tonic::Response::new(StopResponse {}))
    }

    async fn get_lightning_request(
        &self,
        request: tonic::Request<GetLightningRequestRequest>,
    ) -> Result<tonic::Response<GetLightningRequestResponse>, tonic::Status> {
        let id = request.into_inner().id;
        if let Some(send) = self
            .lightning_store
            .get_send(&id)
            .await
            .map_err(tonic::Status::internal)?
        {
            return Ok(tonic::Response::new(GetLightningRequestResponse {
                send: Some(send_to_proto(&send)),
                receive: None,
            }));
        }
        let receive = self
            .lightning_store
            .get_receive(&id)
            .await
            .map_err(tonic::Status::internal)?;
        Ok(tonic::Response::new(GetLightningRequestResponse {
            send: None,
            receive: receive.as_ref().map(receive_to_proto),
        }))
    }

    async fn list_pending_lightning(
        &self,
        _request: tonic::Request<ListPendingLightningRequest>,
    ) -> Result<tonic::Response<ListPendingLightningResponse>, tonic::Status> {
        let sends = self
            .lightning_store
            .pending_sends()
            .await
            .map_err(tonic::Status::internal)?;
        let receives = self
            .lightning_store
            .pending_receives()
            .await
            .map_err(tonic::Status::internal)?;
        Ok(tonic::Response::new(ListPendingLightningResponse {
            sends: sends.iter().map(send_to_proto).collect(),
            receives: receives.iter().map(receive_to_proto).collect(),
        }))
    }

    async fn list_coop_exits(
        &self,
        request: tonic::Request<ListCoopExitsRequest>,
    ) -> Result<tonic::Response<ListCoopExitsResponse>, tonic::Status> {
        let limit = match request.into_inner().limit {
            0 => DEFAULT_COOP_EXIT_LIMIT,
            limit => limit,
        };
        let records = self
            .coop_exit_store
            .list(limit)
            .await
            .map_err(tonic::Status::internal)?;
        Ok(tonic::Response::new(ListCoopExitsResponse {
            coop_exits: records.iter().map(coop_exit_to_proto).collect(),
        }))
    }

    async fn list_swaps(
        &self,
        request: tonic::Request<ListSwapsRequest>,
    ) -> Result<tonic::Response<ListSwapsResponse>, tonic::Status> {
        let limit = match request.into_inner().limit {
            0 => DEFAULT_SWAP_LIMIT,
            limit => limit,
        };
        let details = self
            .swap_store
            .list_swaps(limit)
            .await
            .map_err(tonic::Status::internal)?;
        Ok(tonic::Response::new(ListSwapsResponse {
            swaps: details.iter().map(swap_to_proto).collect(),
        }))
    }

    async fn get_static_deposit_claim(
        &self,
        request: tonic::Request<GetStaticDepositClaimRequest>,
    ) -> Result<tonic::Response<GetStaticDepositClaimResponse>, tonic::Status> {
        let request = request.into_inner();
        let claim = self
            .static_deposit_store
            .get_by_utxo(&request.txid, request.vout)
            .await
            .map_err(tonic::Status::internal)?;
        Ok(tonic::Response::new(GetStaticDepositClaimResponse {
            claim: claim.as_ref().map(static_deposit_claim_to_proto),
        }))
    }
}

#[tonic::async_trait]
impl<R> OnchainWallet for WalletServer<R>
where
    R: ChainRepository + Send + Sync + 'static,
{
    async fn new_address(
        &self,
        _request: tonic::Request<NewAddressRequest>,
    ) -> Result<tonic::Response<NewAddressResponse>, tonic::Status> {
        let (address, index) = self
            .wallet
            .onchain
            .next_address()
            .await
            .map_err(|e| tonic::Status::internal(e.to_string()))?;
        Ok(tonic::Response::new(NewAddressResponse {
            address: address.to_string(),
            index,
        }))
    }

    async fn balance(
        &self,
        _request: tonic::Request<BalanceRequest>,
    ) -> Result<tonic::Response<BalanceResponse>, tonic::Status> {
        let utxos = self
            .wallet
            .onchain
            .list_utxos()
            .await
            .map_err(|e| tonic::Status::internal(e.to_string()))?;
        let confirmed_sats = utxos.iter().map(|u| u.value).sum();
        #[allow(clippy::cast_possible_truncation)]
        let utxo_count = utxos.len() as u32;
        Ok(tonic::Response::new(BalanceResponse {
            confirmed_sats,
            utxo_count,
        }))
    }

    async fn utxos(
        &self,
        _request: tonic::Request<UtxosRequest>,
    ) -> Result<tonic::Response<UtxosResponse>, tonic::Status> {
        let utxos = self
            .wallet
            .onchain
            .list_utxos()
            .await
            .map_err(|e| tonic::Status::internal(e.to_string()))?;
        Ok(tonic::Response::new(UtxosResponse {
            utxos: utxos
                .into_iter()
                .map(|u| Utxo {
                    txid: u.outpoint.txid.to_string(),
                    vout: u.outpoint.vout,
                    value: u.value,
                    block_height: u.block_height,
                    address: u.address.to_string(),
                })
                .collect(),
        }))
    }
}

/// The stores of the records the SSP reserves pool leaves for.
pub struct ReservingStores {
    pub swaps: Arc<dyn SwapStore>,
    pub lightning: Arc<dyn LightningStore>,
    pub static_deposits: Arc<dyn StaticDepositClaimStore>,
}

impl ReservingStores {
    async fn records_of(
        &self,
        transfer_ids: &[TransferId],
    ) -> Result<HashMap<TransferId, &'static str>, String> {
        let ids: Vec<String> = transfer_ids.iter().map(ToString::to_string).collect();
        let swaps = self.swaps.counter_transfers_among(&ids).await?;
        let paid_out: HashSet<TransferId> = self
            .lightning
            .get_receives_by_transfer_ids(transfer_ids)
            .await?
            .into_iter()
            .filter_map(|receive| receive.transfer_id)
            .collect();
        let claims = self.static_deposits.transfers_among(&ids).await?;
        let mut records = HashMap::new();
        for (transfer_id, id) in transfer_ids.iter().zip(&ids) {
            let record = if swaps.contains(id) {
                "swap"
            } else if paid_out.contains(transfer_id) {
                "lightning_receive"
            } else if claims.contains(id) {
                "static_deposit"
            } else {
                continue;
            };
            records.insert(transfer_id.clone(), record);
        }
        Ok(records)
    }
}

pub struct PoolServer {
    restock: Arc<RestockService>,
    leaf_store: Arc<PostgresLeafStore>,
    refund_outputs: RefundOutputs,
    reserving: ReservingStores,
    denominations: Vec<u64>,
    /// Ends the event streams at shutdown: the server does not stop while a
    /// stream is open.
    token: CancellationToken,
}

impl PoolServer {
    pub fn new(
        restock: Arc<RestockService>,
        leaf_store: Arc<PostgresLeafStore>,
        refund_outputs: RefundOutputs,
        reserving: ReservingStores,
        denominations: Vec<u64>,
        token: CancellationToken,
    ) -> Self {
        Self {
            restock,
            leaf_store,
            refund_outputs,
            reserving,
            denominations,
            token,
        }
    }
}

fn leaf_counts(counts: HashMap<u64, u32>) -> LeafCounts {
    let total_sats = counts
        .iter()
        .map(|(value, count)| value.saturating_mul(u64::from(*count)))
        .fold(0u64, u64::saturating_add);
    let mut by_value: Vec<LeafCount> = counts
        .into_iter()
        .map(|(value_sats, count)| LeafCount { value_sats, count })
        .collect();
    by_value.sort_by_key(|count| count.value_sats);
    LeafCounts {
        by_value,
        total_sats,
    }
}

fn to_restock_denominations(pending: HashMap<u64, u32>) -> Vec<RestockDenomination> {
    let mut out: Vec<RestockDenomination> = pending
        .into_iter()
        .map(|(denomination_sats, count)| RestockDenomination {
            denomination_sats,
            count,
        })
        .collect();
    out.sort_by_key(|d| d.denomination_sats);
    out
}

#[tonic::async_trait]
impl Pool for PoolServer {
    async fn request_restock(
        &self,
        request: Request<RequestRestockRequest>,
    ) -> Result<Response<RequestRestockResponse>, Status> {
        let denominations = request.into_inner().denominations;
        if let Some(unstocked) = denominations
            .iter()
            .find(|d| !self.denominations.contains(&d.denomination_sats))
        {
            return Err(Status::invalid_argument(format!(
                "the pool does not stock {} sat leaves",
                unstocked.denomination_sats
            )));
        }
        for denomination in denominations {
            self.restock
                .request(denomination.denomination_sats, denomination.count);
        }
        Ok(Response::new(RequestRestockResponse {
            pending: to_restock_denominations(self.restock.pending()),
        }))
    }

    async fn pool_status(
        &self,
        _request: Request<PoolStatusRequest>,
    ) -> Result<Response<PoolStatusResponse>, Status> {
        let available = self
            .leaf_store
            .counts()
            .await
            .map_err(|e| Status::internal(format!("could not read the leaf pool: {e}")))?
            .available;
        let externally_created = self
            .leaf_store
            .externally_created_leaf_counts()
            .await
            .map_err(|e| {
                Status::internal(format!("could not read the externally created leaves: {e}"))
            })?;
        Ok(Response::new(PoolStatusResponse {
            available: Some(leaf_counts(available)),
            externally_created: Some(leaf_counts(externally_created)),
            pending_restock: to_restock_denominations(self.restock.pending()),
        }))
    }

    type SubscribePoolEventsStream = ReceiverStream<Result<ApiPoolEvent, Status>>;

    async fn subscribe_pool_events(
        &self,
        _request: Request<SubscribePoolEventsRequest>,
    ) -> Result<Response<Self::SubscribePoolEventsStream>, Status> {
        let mut events = self.restock.subscribe();
        let (tx, rx) = tokio::sync::mpsc::channel(EVENT_STREAM_CAPACITY);
        let token = self.token.clone();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = token.cancelled() => return,
                    event = events.recv() => event,
                };
                match event {
                    Ok(event) => {
                        if tx.send(Ok(api_event(event))).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        warn!("pool event subscriber lagged, missed {missed}");
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }

    async fn list_refund_outputs(
        &self,
        _request: Request<ListRefundOutputsRequest>,
    ) -> Result<Response<ListRefundOutputsResponse>, Status> {
        let unswept = self
            .refund_outputs
            .unswept()
            .await
            .map_err(|e| Status::internal(format!("could not list the refund outputs: {e}")))?;
        let outputs = unswept
            .into_iter()
            .map(|unswept| RefundOutput {
                leaf_id: unswept.output.node_id.to_string(),
                txid: unswept.output.outpoint.txid.to_string(),
                vout: unswept.output.outpoint.vout,
                value_sats: unswept.output.output.value.to_sat(),
                block_height: unswept.output.height,
                spending_txid: unswept.spender.map(|txid| txid.to_string()),
            })
            .collect();
        Ok(Response::new(ListRefundOutputsResponse { outputs }))
    }

    async fn sweep_refund_outputs(
        &self,
        request: Request<SweepRefundOutputsRequest>,
    ) -> Result<Response<SweepRefundOutputsResponse>, Status> {
        let request = request.into_inner();
        let rate = request
            .fee_rate_sat_per_vbyte
            .map(|sat_per_vbyte| FeeRate::from_sat_per_vb(sat_per_vbyte).unwrap_or(FeeRate::MAX));
        let sweep = self
            .refund_outputs
            .sweep(rate, request.replace_unconfirmed)
            .await
            .map_err(|e| Status::internal(format!("could not sweep the refund outputs: {e}")))?;
        Ok(Response::new(SweepRefundOutputsResponse {
            txids: sweep.transactions.iter().map(ToString::to_string).collect(),
            output_count: u32::try_from(sweep.outputs).unwrap_or(u32::MAX),
            value_sats: sweep.value_sats,
            fee_sats: sweep.fee_sats,
        }))
    }

    async fn list_disputes(
        &self,
        _request: Request<ListDisputesRequest>,
    ) -> Result<Response<ListDisputesResponse>, Status> {
        let disputes = self
            .leaf_store
            .all_disputes()
            .await
            .map_err(|e| Status::internal(format!("could not list the disputes: {e}")))?;
        let disputes = disputes.into_iter().map(dispute_to_proto).collect();
        Ok(Response::new(ListDisputesResponse { disputes }))
    }

    async fn list_reservations(
        &self,
        request: Request<ListReservationsRequest>,
    ) -> Result<Response<ListReservationsResponse>, Status> {
        let orphaned_only = request.into_inner().orphaned_only;
        let stored = self
            .leaf_store
            .reservations()
            .await
            .map_err(|e| Status::internal(format!("could not list the reservations: {e}")))?;
        let transfer_ids: Vec<TransferId> = stored
            .iter()
            .map(|reservation| reservation.transfer_id.clone())
            .collect();
        let records = self
            .reserving
            .records_of(&transfer_ids)
            .await
            .map_err(|e| Status::internal(format!("could not look the transfers up: {e}")))?;
        let mut reservations = Vec::with_capacity(stored.len());
        for reservation in stored {
            let record = records.get(&reservation.transfer_id).copied();
            if orphaned_only && record.is_some() {
                continue;
            }
            reservations.push(Reservation {
                transfer_id: reservation.transfer_id.to_string(),
                leaf_count: reservation.leaves,
                value_sats: reservation.value,
                reserved_at: reservation.reserved_at.to_rfc3339(),
                record: record.map(str::to_string),
            });
        }
        Ok(Response::new(ListReservationsResponse { reservations }))
    }
}

fn dispute_to_proto(details: crate::postgresql::DisputeDetails) -> Dispute {
    let (difference, operator_status) = match details.dispute.reported {
        Reported::Unreported => ("unreported", None),
        Reported::Status(status) => ("status", Some(status)),
        Reported::AnotherOwner => ("owner", None),
        Reported::AnotherRefund => ("refund", None),
        Reported::Available => ("exiting", None),
    };
    Dispute {
        leaf_id: details.dispute.node_id.to_string(),
        difference: difference.to_string(),
        value_sats: details.value,
        refund_txid: details.refund_txid.to_string(),
        refund_timelock: details.refund_timelock,
        operator_status,
        operator_refund_txid: details.operator_refund_txid,
        operator_reported_since: details.observed_at.map(|at| at.to_rfc3339()),
        spent_txid: details.exiting.map(|spend| spend.outpoint.txid.to_string()),
        spent_vout: details.exiting.map(|spend| spend.outpoint.vout),
        spending_txid: details.exiting.map(|spend| spend.txid.to_string()),
        spending_block_height: details.exiting.map(|spend| spend.block_height),
    }
}

const EVENT_STREAM_CAPACITY: usize = 64;

fn api_event(event: PoolEvent) -> ApiPoolEvent {
    match event {
        PoolEvent::FundingBroadcast {
            txid,
            total_sats,
            denominations,
        } => ApiPoolEvent {
            event: Some(pool_event::Event::FundingBroadcast(FundingBroadcast {
                txid,
                total_sats,
                denominations,
            })),
        },
        PoolEvent::LeavesAvailable {
            deposit_address,
            denominations,
        } => ApiPoolEvent {
            event: Some(pool_event::Event::LeavesAvailable(LeavesAvailable {
                deposit_address,
                denominations,
            })),
        },
    }
}
