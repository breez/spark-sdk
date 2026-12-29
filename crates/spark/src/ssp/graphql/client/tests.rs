use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use macros::async_test_all;
use platform_utils::HttpError;

use super::*;
use crate::header_provider::HeaderProviderError;

/// Empty-list response for the `WalletWebhooks` query: used as a stand-in
/// for "any successful GraphQL response" in the retry tests.
const VALID_WEBHOOKS_RESPONSE: &str = r#"{"data":{"wallet_webhooks":{"webhooks":[]}}}"#;

#[derive(Default)]
struct MockHttpInner {
    responses: Mutex<VecDeque<(u16, String)>>,
    post_bodies: Mutex<Vec<String>>,
}

#[derive(Clone, Default)]
struct MockHttpClient(Arc<MockHttpInner>);

impl MockHttpClient {
    fn with_responses(responses: Vec<(u16, &str)>) -> Self {
        Self(Arc::new(MockHttpInner {
            responses: Mutex::new(
                responses
                    .into_iter()
                    .map(|(s, b)| (s, b.to_string()))
                    .collect(),
            ),
            post_bodies: Mutex::default(),
        }))
    }

    fn post_calls(&self) -> usize {
        self.0.post_bodies.lock().unwrap().len()
    }

    /// The ids each `Transfers` request asked for, in the order sent.
    fn requested_transfer_ids(&self) -> Vec<Vec<String>> {
        let bodies = self.0.post_bodies.lock().unwrap();
        bodies
            .iter()
            .map(|body| {
                let body: serde_json::Value = serde_json::from_str(body).unwrap();
                let ids = body["variables"]["transfer_spark_ids"].clone();
                serde_json::from_value(ids).unwrap()
            })
            .collect()
    }
}

#[macros::async_trait]
#[allow(clippy::unimplemented, reason = "methods these tests never call")]
impl HttpClient for MockHttpClient {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<platform_utils::HttpResponse, HttpError> {
        unimplemented!("get not used in these tests")
    }

    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, HttpError> {
        self.0
            .post_bodies
            .lock()
            .unwrap()
            .push(body.unwrap_or_default());
        let (status, body) = self
            .0
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| HttpError::Other("mock: no more scripted responses".to_string()))?;
        Ok(platform_utils::HttpResponse {
            status,
            body,
            headers: std::collections::HashMap::new(),
        })
    }

    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<platform_utils::HttpResponse, HttpError> {
        unimplemented!("delete not used in these tests")
    }
}

/// Static header provider that returns a fixed Bearer header: stand-in
/// for the real challenge-response auth provider in retry tests.
struct StaticHeaderProvider;

#[macros::async_trait]
impl HeaderProvider for StaticHeaderProvider {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        Ok(HashMap::from([(
            "Authorization".to_string(),
            "Bearer test-token".to_string(),
        )]))
    }
}

/// Header provider that counts `headers` vs `headers_refresh` calls and
/// returns a distinct token from each, so a test can assert the 401 retry
/// path force-refreshes rather than re-reading the cached headers.
#[derive(Default)]
struct CountingHeaderProvider {
    headers_calls: AtomicUsize,
    refresh_calls: AtomicUsize,
}

#[macros::async_trait]
impl HeaderProvider for CountingHeaderProvider {
    async fn headers(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        self.headers_calls.fetch_add(1, Ordering::SeqCst);
        Ok(HashMap::from([(
            "Authorization".to_string(),
            "Bearer stale".to_string(),
        )]))
    }

    async fn headers_refresh(&self) -> Result<HashMap<String, String>, HeaderProviderError> {
        self.refresh_calls.fetch_add(1, Ordering::SeqCst);
        Ok(HashMap::from([(
            "Authorization".to_string(),
            "Bearer fresh".to_string(),
        )]))
    }
}

/// Build a `GraphQLClient` wired up with the mock HTTP client and a
/// static header provider so `post_query` never triggers an
/// authentication round-trip.
fn build_test_client(http: MockHttpClient, retry_config: RetryConfig) -> GraphQLClient {
    GraphQLClient {
        client: Arc::new(http),
        base_url: "http://test.invalid".to_string(),
        schema_endpoint: "graphql".to_string(),
        retry_config,
        header_provider: Arc::new(StaticHeaderProvider),
    }
}

/// Fast retry config that keeps tests snappy.
fn fast_retry(max_retries: u32) -> RetryConfig {
    RetryConfig {
        max_retries,
        base_delay_ms: 1,
        max_delay_ms: 5,
    }
}

#[async_test_all]
async fn transfers_are_looked_up_in_batches() {
    let answer = |spark_id: &String| {
        let transfer = serde_json::json!({
            "spark_id": spark_id,
            "total_amount": CurrencyAmount::default(),
        });
        serde_json::json!({ "data": { "transfers": [transfer] } }).to_string()
    };

    for (count, requests) in [
        (0, 1),
        (TRANSFERS_PER_REQUEST, 1),
        (2 * TRANSFERS_PER_REQUEST + 1, 3),
    ] {
        let ids: Vec<String> = (0..count).map(|n| n.to_string()).collect();
        let answered: Vec<String> = (0..requests).map(|n| format!("answer {n}")).collect();
        let answers: Vec<String> = answered.iter().map(answer).collect();
        let responses = answers.iter().map(|body| (200, body.as_str())).collect();
        let http = MockHttpClient::with_responses(responses);
        let handle = http.clone();
        let client = build_test_client(http, fast_retry(0));

        let found = client.get_transfers(ids.clone()).await.unwrap();

        let batches = handle.requested_transfer_ids();
        assert_eq!(batches.len(), requests, "{count} ids");
        assert!(batches.iter().all(|ids| ids.len() <= TRANSFERS_PER_REQUEST));
        assert_eq!(batches.concat(), ids, "{count} ids");
        let found: Vec<String> = found.into_iter().filter_map(|t| t.spark_id).collect();
        assert_eq!(found, answered, "{count} ids");
    }
}

#[async_test_all]
async fn post_query_succeeds_after_5xx_retries() {
    let http = MockHttpClient::with_responses(vec![
        (503, "<html>Bad Gateway</html>"),
        (502, ""),
        (200, VALID_WEBHOOKS_RESPONSE),
    ]);
    let handle = http.clone();
    let client = build_test_client(http, fast_retry(2));

    let result = client.list_wallet_webhooks().await;
    assert!(result.is_ok(), "expected success, got {result:?}");
    assert_eq!(handle.post_calls(), 3);
}

#[async_test_all]
async fn post_query_exhausts_5xx_retries() {
    let max_retries = 2;
    let attempts = (max_retries as usize) + 1;
    let http = MockHttpClient::with_responses(
        std::iter::repeat_n((500, "internal error"), attempts).collect(),
    );
    let handle = http.clone();
    let client = build_test_client(http, fast_retry(max_retries));

    let err = client.list_wallet_webhooks().await.unwrap_err();
    assert!(
        matches!(
            err,
            GraphQLError::Network {
                code: Some(500),
                ..
            }
        ),
        "expected Network 500 after exhausting retries, got {err:?}"
    );
    assert_eq!(handle.post_calls(), attempts);
}

#[async_test_all]
async fn post_query_does_not_retry_on_4xx() {
    let http = MockHttpClient::with_responses(vec![(400, "bad request")]);
    let handle = http.clone();
    let client = build_test_client(http, fast_retry(2));

    let err = client.list_wallet_webhooks().await.unwrap_err();
    assert!(
        matches!(
            err,
            GraphQLError::Network {
                code: Some(400),
                ..
            }
        ),
        "expected Network 400, got {err:?}"
    );
    assert_eq!(handle.post_calls(), 1);
}

#[async_test_all]
async fn post_query_retries_once_on_401() {
    let http =
        MockHttpClient::with_responses(vec![(401, "unauthorized"), (200, VALID_WEBHOOKS_RESPONSE)]);
    let handle = http.clone();
    let client = build_test_client(http, fast_retry(2));

    let result = client.list_wallet_webhooks().await;
    assert!(result.is_ok(), "expected success, got {result:?}");
    assert_eq!(handle.post_calls(), 2);
}

#[async_test_all]
async fn post_query_force_refreshes_headers_on_401() {
    let http =
        MockHttpClient::with_responses(vec![(401, "unauthorized"), (200, VALID_WEBHOOKS_RESPONSE)]);
    let provider = Arc::new(CountingHeaderProvider::default());
    let client = GraphQLClient {
        client: Arc::new(http),
        base_url: "http://test.invalid".to_string(),
        schema_endpoint: "graphql".to_string(),
        retry_config: fast_retry(2),
        header_provider: provider.clone(),
    };

    let result = client.list_wallet_webhooks().await;
    assert!(result.is_ok(), "expected success, got {result:?}");
    // First attempt reads the (stale) cached headers; the 401 retry
    // force-refreshes exactly once to re-mint the token.
    assert_eq!(provider.headers_calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.refresh_calls.load(Ordering::SeqCst), 1);
}

#[async_test_all]
async fn post_query_does_not_retry_401_twice() {
    let http = MockHttpClient::with_responses(vec![(401, "unauthorized"), (401, "unauthorized")]);
    let handle = http.clone();
    let client = build_test_client(http, fast_retry(2));

    let err = client.list_wallet_webhooks().await.unwrap_err();
    assert!(
        matches!(
            err,
            GraphQLError::Network {
                code: Some(401),
                ..
            }
        ),
        "expected Network 401, got {err:?}"
    );
    assert_eq!(handle.post_calls(), 2);
}

#[async_test_all]
async fn post_query_respects_max_retries_zero() {
    let http = MockHttpClient::with_responses(vec![(500, "boom")]);
    let handle = http.clone();
    let client = build_test_client(http, fast_retry(0));

    let err = client.list_wallet_webhooks().await.unwrap_err();
    assert!(
        matches!(
            err,
            GraphQLError::Network {
                code: Some(500),
                ..
            }
        ),
        "expected Network 500 with no retries, got {err:?}"
    );
    assert_eq!(handle.post_calls(), 1);
}
