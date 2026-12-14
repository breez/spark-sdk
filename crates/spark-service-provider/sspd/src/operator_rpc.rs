use std::collections::HashMap;

use spark::operator::rpc::spark::{
    AdaptorPublicKeyPackage, FinalizeNodeSignaturesResponse, GetUtxosForAddressRequest,
    GetUtxosForAddressResponse, PrepareTreeAddressRequest, PrepareTreeAddressResponse,
    QueryNodesRequest, QueryNodesResponse, QueryStaticDepositAddressesRequest,
    QueryStaticDepositAddressesResponse, TreeNodeIds, query_nodes_request::Source,
};
use spark::operator::rpc::{HeaderInterceptor, SparkRpcClient};
use spark::tree::{TreeNode, TreeNodeId};
use tonic::service::interceptor::InterceptedService;

pub mod proto {
    #![allow(clippy::all, clippy::pedantic, dead_code)]
    pub mod spark_ssp_internal {
        tonic::include_proto!("spark_ssp_internal");
    }
}

use proto::spark_ssp_internal::spark_ssp_internal_service_client::SparkSspInternalServiceClient;
pub use proto::spark_ssp_internal::{
    ClaimInstantStaticDepositUtxoSwapRequest, ClaimInstantStaticDepositUtxoSwapResponse,
    CounterTransferRequest, CreateTreeRequest, CreationNode, InitiateStaticDepositUtxoSwapRequest,
    InitiateStaticDepositUtxoSwapResponse, ReserveInstantStaticDepositUtxoSwapRequest,
    ReserveInstantStaticDepositUtxoSwapResponse, ReturnStuckTransferRequest,
    ReturnStuckTransferResponse, SignStaticDepositSweepTxRequest, SignStaticDepositSweepTxResponse,
    SweepInput, create_tree_request, sign_static_deposit_sweep_tx_response,
};

use spark::operator::rpc::OperatorRpcError;

type Result<T> = std::result::Result<T, OperatorRpcError>;

async fn with_auth_retry<T, F, Fut>(client: &SparkRpcClient, call: F) -> Result<T>
where
    F: Fn(HeaderInterceptor) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<tonic::Response<T>, tonic::Status>>,
{
    let mut refreshed = false;
    loop {
        let interceptor = client
            .build_interceptor(refreshed)
            .await
            .map_err(|e| OperatorRpcError::Authentication(e.to_string()))?;
        match call(interceptor).await {
            Ok(response) => return Ok(response.into_inner()),
            Err(status) if !refreshed && status.code() == tonic::Code::Unauthenticated => {
                refreshed = true;
            }
            Err(status) => return Err(OperatorRpcError::Connection(Box::new(status))),
        }
    }
}

fn ssp_client(
    client: &SparkRpcClient,
    interceptor: HeaderInterceptor,
) -> SparkSspInternalServiceClient<
    InterceptedService<spark::operator::rpc::Transport, HeaderInterceptor>,
> {
    SparkSspInternalServiceClient::with_interceptor(client.transport().clone(), interceptor)
}

pub async fn prepare_tree_address(
    client: &SparkRpcClient,
    req: PrepareTreeAddressRequest,
) -> Result<PrepareTreeAddressResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.prepare_tree_address(req).await }
    })
    .await
}

/// The operators create the tree and finalize it in this one call.
pub async fn create_tree(
    client: &SparkRpcClient,
    req: CreateTreeRequest,
) -> Result<FinalizeNodeSignaturesResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.create_tree(req).await }
    })
    .await
}

pub async fn initiate_counter_transfer(
    client: &SparkRpcClient,
    req: CounterTransferRequest,
) -> Result<spark::operator::rpc::spark::StartTransferResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.initiate_counter_transfer(req).await }
    })
    .await
}

pub async fn return_stuck_transfer(
    client: &SparkRpcClient,
    req: ReturnStuckTransferRequest,
) -> Result<ReturnStuckTransferResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.return_stuck_transfer(req).await }
    })
    .await
}

pub async fn initiate_static_deposit_utxo_swap(
    client: &SparkRpcClient,
    req: InitiateStaticDepositUtxoSwapRequest,
) -> Result<InitiateStaticDepositUtxoSwapResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.initiate_static_deposit_utxo_swap(req).await }
    })
    .await
}

pub async fn reserve_instant_static_deposit_utxo_swap(
    client: &SparkRpcClient,
    req: ReserveInstantStaticDepositUtxoSwapRequest,
) -> Result<ReserveInstantStaticDepositUtxoSwapResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.reserve_instant_static_deposit_utxo_swap(req).await }
    })
    .await
}

pub async fn claim_instant_static_deposit_utxo_swap(
    client: &SparkRpcClient,
    req: ClaimInstantStaticDepositUtxoSwapRequest,
) -> Result<ClaimInstantStaticDepositUtxoSwapResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.claim_instant_static_deposit_utxo_swap(req).await }
    })
    .await
}

pub async fn sign_static_deposit_sweep_tx(
    client: &SparkRpcClient,
    req: SignStaticDepositSweepTxRequest,
) -> Result<SignStaticDepositSweepTxResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.sign_static_deposit_sweep_tx(req).await }
    })
    .await
}

/// Unlike the public query, returns nodes regardless of their wallet's privacy
/// setting.
pub async fn query_nodes_internal(
    client: &SparkRpcClient,
    req: QueryNodesRequest,
) -> Result<QueryNodesResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.query_nodes(req).await }
    })
    .await
}

/// Unlike the public query, returns a user's static deposit addresses to a caller
/// without read access to the user's wallet.
pub async fn query_static_deposit_addresses_internal(
    client: &SparkRpcClient,
    req: QueryStaticDepositAddressesRequest,
) -> Result<QueryStaticDepositAddressesResponse> {
    with_auth_retry(client, |interceptor| {
        let mut c = ssp_client(client, interceptor);
        let req = req.clone();
        async move { c.query_static_deposit_addresses(req).await }
    })
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn counter_transfer(
    transfer_service: &spark::services::TransferService,
    client: &SparkRpcClient,
    transfer_id: &spark::services::TransferId,
    leaf_key_tweaks: &[spark::services::LeafKeyTweak],
    receiver_public_key: &bitcoin::secp256k1::PublicKey,
    primary_transfer_id: &spark::services::TransferId,
    cpfp_adaptor: spark::signer::FrostAdaptor,
    expiry_time: Option<std::time::SystemTime>,
) -> std::result::Result<spark::services::Transfer, spark::services::ServiceError> {
    let mut prepared = transfer_service
        .prepare_transfer_request(
            transfer_id,
            leaf_key_tweaks,
            receiver_public_key,
            None,
            expiry_time,
            Some(cpfp_adaptor),
        )
        .await?;

    // The operators reject a Swap V3 transfer that carries direct transactions.
    if let Some(transfer_package) = prepared.transfer_request.transfer_package.as_mut() {
        transfer_package.direct_leaves_to_send.clear();
        transfer_package.direct_from_cpfp_leaves_to_send.clear();
    }

    let transfer = initiate_counter_transfer(
        client,
        CounterTransferRequest {
            transfer: Some(prepared.transfer_request),
            adaptor_public_keys: Some(AdaptorPublicKeyPackage {
                adaptor_public_key: cpfp_adaptor.public_key.serialize().to_vec(),
                adaptor_v2: cpfp_adaptor.v2,
                ..Default::default()
            }),
            primary_transfer_id: primary_transfer_id.to_string(),
        },
    )
    .await
    .map_err(|e| spark::services::ServiceError::ServiceConnectionError(Box::new(e)))?
    .transfer
    .ok_or_else(|| {
        spark::services::ServiceError::Generic(
            "No transfer from operator for counter swap".to_string(),
        )
    })?;

    transfer.try_into()
}

pub async fn get_utxos_for_address(
    client: &SparkRpcClient,
    req: GetUtxosForAddressRequest,
) -> Result<GetUtxosForAddressResponse> {
    use spark::operator::rpc::spark::spark_service_client::SparkServiceClient;
    with_auth_retry(client, |interceptor| {
        let mut c = SparkServiceClient::with_interceptor(client.transport().clone(), interceptor);
        let req = req.clone();
        async move { c.get_utxos_for_address(req).await }
    })
    .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeQuery {
    /// The coordinator returns the nodes the SSP's wallet may see.
    Public,
    /// The coordinator returns nodes whatever their wallet's privacy setting.
    Internal,
}

/// The operators refuse a node query by more ids than this.
pub const MAX_NODE_IDS_PER_QUERY: usize = 1000;

/// Leaves out a node that the coordinator does not report.
pub async fn nodes(
    client: &SparkRpcClient,
    network: spark::Network,
    node_ids: &[TreeNodeId],
    include_parents: bool,
    query: NodeQuery,
) -> Result<Vec<TreeNode>> {
    let network: spark::operator::rpc::spark::Network = network.into();
    let mut nodes: HashMap<String, TreeNode> = HashMap::new();
    for chunk in node_ids.chunks(MAX_NODE_IDS_PER_QUERY) {
        let limit = i64::try_from(chunk.len()).unwrap_or(i64::MAX);
        let mut offset = 0;
        loop {
            let request = QueryNodesRequest {
                source: Some(Source::NodeIds(TreeNodeIds {
                    node_ids: chunk.iter().map(ToString::to_string).collect(),
                })),
                include_parents,
                limit,
                offset,
                network: network as i32,
                statuses: vec![],
            };
            let response = match query {
                NodeQuery::Public => client.query_nodes(request).await?,
                NodeQuery::Internal => query_nodes_internal(client, request).await?,
            };
            for (id, node) in response.nodes {
                let node = TreeNode::try_from(node)
                    .map_err(|e| OperatorRpcError::Unexpected(format!("node {id}: {e}")))?;
                nodes.insert(id, node);
            }
            // The coordinator returns a positive offset while it has more nodes.
            if response.offset <= 0 {
                break;
            }
            offset = offset.saturating_add(limit);
        }
    }
    Ok(nodes.into_values().collect())
}
