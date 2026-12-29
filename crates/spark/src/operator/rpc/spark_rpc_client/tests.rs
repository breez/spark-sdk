use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use macros::async_test_all;

use super::*;
use crate::header_provider::HeaderProviderError;
use crate::operator::rpc::transport::grpc_client::GrpcClient;

/// Fails its first `fail_first` header requests (counting `headers` and
/// `headers_refresh` together), then serves empty headers. Counts refresh
/// calls separately so tests can assert the force-refresh path ran.
#[derive(Default)]
struct FlakyProvider {
    fail_first: usize,
    attempts: AtomicUsize,
    refresh_calls: AtomicUsize,
}

impl FlakyProvider {
    fn new(fail_first: usize) -> Self {
        Self {
            fail_first,
            ..Default::default()
        }
    }

    fn respond(&self) -> std::result::Result<HashMap<String, String>, HeaderProviderError> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) < self.fail_first {
            Err(HeaderProviderError::Generic("handshake failed".to_string()))
        } else {
            Ok(HashMap::new())
        }
    }
}

#[macros::async_trait]
impl HeaderProvider for FlakyProvider {
    async fn headers(&self) -> std::result::Result<HashMap<String, String>, HeaderProviderError> {
        self.respond()
    }

    async fn headers_refresh(
        &self,
    ) -> std::result::Result<HashMap<String, String>, HeaderProviderError> {
        self.refresh_calls.fetch_add(1, Ordering::SeqCst);
        self.respond()
    }
}

/// The transport is lazy and the test closures never touch the network,
/// so the URL only has to parse.
fn test_client(provider: Arc<FlakyProvider>) -> SparkRpcClient {
    let transport = GrpcClient::new("http://127.0.0.1:1".to_string(), None, None, None)
        .expect("transport")
        .into_inner();
    SparkRpcClient::new(transport, provider, 0)
}

struct UnreachableProvider;

#[macros::async_trait]
impl HeaderProvider for UnreachableProvider {
    async fn headers(&self) -> std::result::Result<HashMap<String, String>, HeaderProviderError> {
        Err(HeaderProviderError::Unavailable(
            "connection refused".to_string(),
        ))
    }
}

#[async_test_all]
async fn an_operator_unreachable_while_authenticating_is_a_transport_error() {
    let transport = GrpcClient::new("http://127.0.0.1:1".to_string(), None, None, None)
        .expect("transport")
        .into_inner();
    let client = SparkRpcClient::new(transport, Arc::new(UnreachableProvider), 0);

    let result = client
        .call_with_auth_retry(|_| async { Ok(tonic::Response::new(())) })
        .await;

    assert!(matches!(result, Err(OperatorRpcError::Transport(_))));
}

fn unauthenticated() -> OperatorRpcError {
    OperatorRpcError::Connection(Box::new(Status::unauthenticated("token rejected")))
}

#[async_test_all]
async fn handshake_failure_is_retried_with_forced_refresh() {
    let provider = Arc::new(FlakyProvider::new(1));
    let client = test_client(provider.clone());
    let calls = AtomicUsize::new(0);

    let result = client
        .call_with_auth_retry(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(tonic::Response::new(7u32)) }
        })
        .await;

    assert_eq!(result.unwrap(), 7);
    assert_eq!(provider.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[async_test_all]
async fn handshake_failure_on_retry_returns_error() {
    let provider = Arc::new(FlakyProvider::new(2));
    let client = test_client(provider.clone());
    let calls = AtomicUsize::new(0);

    let result = client
        .call_with_auth_retry(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(tonic::Response::new(())) }
        })
        .await;

    assert!(matches!(result, Err(OperatorRpcError::Authentication(_))));
    assert_eq!(provider.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[async_test_all]
async fn unauthenticated_call_is_retried_with_forced_refresh() {
    let provider = Arc::new(FlakyProvider::new(0));
    let client = test_client(provider.clone());
    let calls = AtomicUsize::new(0);

    let result = client
        .call_with_auth_retry(|_| {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if attempt == 0 {
                    Err(unauthenticated())
                } else {
                    Ok(tonic::Response::new(7u32))
                }
            }
        })
        .await;

    assert_eq!(result.unwrap(), 7);
    assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[async_test_all]
async fn unauthenticated_call_is_retried_only_once() {
    let provider = Arc::new(FlakyProvider::new(0));
    let client = test_client(provider.clone());
    let calls = AtomicUsize::new(0);

    let result: Result<()> = client
        .call_with_auth_retry(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(unauthenticated()) }
        })
        .await;

    assert!(matches!(result, Err(OperatorRpcError::Connection(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 1);
}

#[async_test_all]
async fn non_auth_call_error_is_not_retried() {
    let provider = Arc::new(FlakyProvider::new(0));
    let client = test_client(provider.clone());
    let calls = AtomicUsize::new(0);

    let result: Result<()> = client
        .call_with_auth_retry(|_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async {
                Err(OperatorRpcError::Connection(Box::new(
                    Status::failed_precondition("transfer expired"),
                )))
            }
        })
        .await;

    assert!(matches!(result, Err(OperatorRpcError::Connection(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 0);
}

async fn run_pager(source: Source, response_offset: i64) -> (usize, Vec<i64>) {
    let offsets = std::sync::Mutex::new(Vec::new());
    let req = QueryNodesPaginatedRequest {
        include_parents: true,
        source: Some(source.clone()),
        ..Default::default()
    };

    let result = crate::utils::paging::pager(
        |pf| {
            query_nodes_page(
                |request| {
                    assert_eq!(request.source, Some(source.clone()));
                    assert!(request.include_parents);
                    let mut offsets = offsets.lock().unwrap();
                    offsets.push(request.offset);
                    assert!(offsets.len() < 5, "pager keeps re-querying");
                    let nodes = (0..2)
                        .map(|i| (format!("node{i}"), TreeNode::default()))
                        .collect();
                    async move {
                        Ok(QueryNodesResponse {
                            nodes,
                            offset: response_offset,
                        })
                    }
                },
                &req,
                pf,
            )
        },
        PagingFilter::new(None, Some(2), None),
    )
    .await
    .unwrap();

    (result.items.len(), offsets.into_inner().unwrap())
}

fn node_ids_source() -> Source {
    Source::NodeIds(TreeNodeIds {
        node_ids: vec!["node0".to_string(), "node1".to_string()],
    })
}

#[async_test_all]
async fn full_page_with_terminal_offset_is_not_queried_again() {
    assert_eq!(run_pager(node_ids_source(), -1).await, (2, vec![0]));
}

#[async_test_all]
async fn full_page_with_zero_offset_is_not_queried_again() {
    assert_eq!(run_pager(node_ids_source(), 0).await, (2, vec![0]));
}

#[async_test_all]
async fn positive_response_offset_is_the_next_cursor() {
    let source = Source::OwnerIdentityPubkey(vec![2; 33]);
    assert_eq!(run_pager(source, 7).await, (4, vec![0, 7]));
}
