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

    /// The JSON body of every request posted, in order.
    fn bodies(&self) -> Vec<serde_json::Value> {
        self.0
            .post_bodies
            .lock()
            .unwrap()
            .iter()
            .map(|body| serde_json::from_str(body).unwrap())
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

// ─── quoted lightning requests ──────────────────────────────────────────

const RECEIVE_REQUEST_RESPONSE: &str = r#"{"data":{"request_lightning_receive":{"request":{
    "__typename":"LightningReceiveRequest","id":"LightningReceiveRequest:1",
    "created_at":"2026-10-13T00:00:00Z","updated_at":"2026-10-13T00:00:00Z",
    "network":"REGTEST","lightning_request_status":"INVOICE_CREATED",
    "invoice":{"__typename":"Invoice","encoded_invoice":"lnbcrt1",
        "bitcoin_network":"REGTEST","payment_hash":"0101010101010101010101010101010101010101010101010101010101010101",
        "amount":{"__typename":"CurrencyAmount","original_value":102000,
            "original_unit":"SATOSHI","preferred_currency_unit":"USD",
            "preferred_currency_value_rounded":100},
        "created_at":"2026-10-13T00:00:00Z","invoice_expired_at":"2026-10-14T00:00:00Z",
        "memo":null},
    "transfer":null,"lightning_receive_payment_preimage":null,
    "receiver_identity_public_key":null}}}}"#;

const SEND_REQUEST_RESPONSE: &str = r#"{"data":{"request_lightning_send":{"request":{
    "__typename":"LightningSendRequest","id":"LightningSendRequest:1",
    "created_at":"2026-10-13T00:00:00Z","updated_at":"2026-10-13T00:00:00Z",
    "network":"REGTEST","status":"CREATED","encoded_invoice":"lnbcrt1",
    "fee":{"__typename":"CurrencyAmount","original_value":5,"original_unit":"SATOSHI",
        "preferred_currency_unit":"USD","preferred_currency_value_rounded":0},
    "idempotency_key":"key","transfer":null,"lightning_send_payment_preimage":null}}}}"#;

fn receive_input() -> RequestLightningReceiveInput {
    RequestLightningReceiveInput {
        receiver_identity_pubkey: None,
        amount_sats: 102_000,
        network: BitcoinNetwork::Regtest,
        payment_hash: "01".repeat(32),
        description_hash: None,
        expiry_secs: Some(3600),
        memo: None,
        include_spark_address: false,
        spark_invoice: None,
    }
}

fn send_input() -> RequestLightningSendInput {
    RequestLightningSendInput {
        encoded_invoice: "lnbcrt1".to_string(),
        idempotency_key: None,
        amount_sats: None,
        user_outbound_transfer_external_id: Some(
            "0197f9a0-0000-7000-8000-000000000001".to_string(),
        ),
    }
}

fn issued_quote() -> IssuedQuote {
    IssuedQuote {
        serialized_manifest: vec![0x08, 0x01],
        issuer_signature: vec![0x30, 0x44],
    }
}

fn client_answering(response: &str) -> (GraphQLClient, MockHttpClient) {
    let http = MockHttpClient::with_responses(vec![(200, response)]);
    let client = build_test_client(http.clone(), fast_retry(0));
    (client, http)
}

// An unquoted request must not name a committed quote at all: the SSP reads
// an explicit null there as a malformed quote.
#[async_test_all]
async fn an_unquoted_receive_names_no_committed_quote() {
    let (client, http) = client_answering(RECEIVE_REQUEST_RESPONSE);

    client
        .request_lightning_receive(receive_input())
        .await
        .unwrap();

    let body = &http.bodies()[0];
    assert!(!body.to_string().contains("committed_quote"), "{body}");
    assert_eq!(body["operationName"], "RequestLightningReceive");
    // The quote mutations live in their own document, so a server on a
    // schema without them still validates every unquoted request.
    let query = body["query"].as_str().unwrap();
    assert!(!query.contains("lightning_receive_quote"), "{query}");
    assert!(!query.contains("lightning_send_quote"), "{query}");
}

#[async_test_all]
async fn a_quoted_receive_adds_only_the_committed_quote() {
    let (client, http) = client_answering(RECEIVE_REQUEST_RESPONSE);
    client
        .request_lightning_receive(receive_input())
        .await
        .unwrap();
    let unquoted = http.bodies().remove(0);

    let (client, http) = client_answering(RECEIVE_REQUEST_RESPONSE);
    let request = client
        .request_quoted_lightning_receive(
            receive_input(),
            &CommittedReceiveQuote {
                issued_quote: issued_quote(),
                attestor_signature: vec![0x30, 0x45],
            },
        )
        .await
        .unwrap();
    assert_eq!(request.id, "LightningReceiveRequest:1");

    let mut quoted = http.bodies().remove(0);
    assert_eq!(
        quoted["variables"]["input"]["committed_quote"],
        serde_json::json!({
            "serialized_manifest": "0801",
            "issuer_signature": "3044",
            "attestor_signature": "3045",
        })
    );
    quoted["variables"]["input"]
        .as_object_mut()
        .unwrap()
        .remove("committed_quote");
    assert_eq!(quoted, unquoted, "the rest of the request is unchanged");
}

#[async_test_all]
async fn an_unquoted_send_names_no_committed_quote() {
    let (client, http) = client_answering(SEND_REQUEST_RESPONSE);

    client.request_lightning_send(send_input()).await.unwrap();

    let body = &http.bodies()[0];
    assert!(!body.to_string().contains("committed_quote"), "{body}");
}

#[async_test_all]
async fn a_quoted_send_adds_only_the_committed_quote() {
    let (client, http) = client_answering(SEND_REQUEST_RESPONSE);
    client.request_lightning_send(send_input()).await.unwrap();
    let unquoted = http.bodies().remove(0);

    let (client, http) = client_answering(SEND_REQUEST_RESPONSE);
    let request = client
        .request_quoted_lightning_send(
            send_input(),
            &CommittedSendQuote {
                issued_quote: issued_quote(),
                total_sats: 12_834,
            },
        )
        .await
        .unwrap();
    assert_eq!(request.id, "LightningSendRequest:1");

    let mut quoted = http.bodies().remove(0);
    assert_eq!(
        quoted["variables"]["input"]["committed_quote"],
        serde_json::json!({
            "serialized_manifest": "0801",
            "issuer_signature": "3044",
            "total_sats": 12_834,
        })
    );
    quoted["variables"]["input"]
        .as_object_mut()
        .unwrap()
        .remove("committed_quote");
    assert_eq!(quoted, unquoted, "the rest of the request is unchanged");
}

const RECEIVE_QUOTE_RESPONSE: &str = r#"{"data":{"lightning_receive_quote":{
    "issued_quote":{"serialized_manifest":"0801","issuer_signature":"3044"},
    "attribution_status":"ATTRIBUTED"}}}"#;

#[async_test_all]
async fn a_receive_quote_is_requested_and_decoded() {
    let (client, http) = client_answering(RECEIVE_QUOTE_RESPONSE);
    let receiver = "02".repeat(33);

    let quote = client
        .lightning_receive_quote(
            BitcoinNetwork::Regtest,
            100_000,
            ReceiveAmountBasis::Gross,
            Some(receiver.clone()),
        )
        .await
        .unwrap();

    assert_eq!(
        quote,
        LightningQuote {
            issued_quote: issued_quote(),
            attribution_status: SparkFeeAttributionStatus::Attributed,
            payment_msats: None,
        }
    );
    let body = &http.bodies()[0];
    assert_eq!(body["operationName"], "LightningReceiveQuote");
    assert_eq!(
        body["variables"]["input"],
        serde_json::json!({
            "network": "REGTEST",
            "amount_sats": 100_000,
            "amount_basis": "GROSS",
            "receiver_identity_pubkey": receiver,
        })
    );
}

#[async_test_all]
async fn a_send_quote_is_requested_against_the_invoice_and_no_amount() {
    let (client, http) = client_answering(
        r#"{"data":{"lightning_send_quote":{
            "issued_quote":{"serialized_manifest":"0801","issuer_signature":"3044"},
            "attribution_status":"NOT_PROVIDED","payment_msats":1000000}}}"#,
    );

    let quote = client
        .lightning_send_quote("lnbcrt1", None, ReceiveAmountBasis::Net, None)
        .await
        .unwrap();

    assert_eq!(quote.issued_quote, issued_quote());
    assert_eq!(
        quote.attribution_status,
        SparkFeeAttributionStatus::NotProvided
    );
    assert_eq!(quote.payment_msats, Some(1_000_000));
    let body = &http.bodies()[0];
    assert_eq!(body["operationName"], "LightningSendQuote");
    assert_eq!(
        body["variables"]["input"],
        serde_json::json!({
            "encoded_invoice": "lnbcrt1",
            "amount_sats": null,
            "amount_basis": "NET",
            "transfer_id": null,
        })
    );
}

#[async_test_all]
async fn a_send_quote_for_a_total_names_it_and_the_transfer() {
    let (client, http) = client_answering(
        r#"{"data":{"lightning_send_quote":{
            "issued_quote":{"serialized_manifest":"0801","issuer_signature":"3044"},
            "attribution_status":"ATTRIBUTED","payment_msats":4912000}}}"#,
    );

    client
        .lightning_send_quote(
            "lnbcrt1",
            Some(5_000),
            ReceiveAmountBasis::Gross,
            Some("01a182d9-7e67-7ac1-a035-808c916b6dbe".to_string()),
        )
        .await
        .unwrap();

    assert_eq!(
        http.bodies()[0]["variables"]["input"],
        serde_json::json!({
            "encoded_invoice": "lnbcrt1",
            "amount_sats": 5_000,
            "amount_basis": "GROSS",
            "transfer_id": "01a182d9-7e67-7ac1-a035-808c916b6dbe",
        })
    );
}

// The status is advisory, so a value the SSP adds later must not fail the
// quote.
#[async_test_all]
async fn an_unknown_attribution_status_still_parses() {
    let (client, _) =
        client_answering(&RECEIVE_QUOTE_RESPONSE.replace("ATTRIBUTED", "SOMETHING_NEW"));

    let quote = client
        .lightning_receive_quote(BitcoinNetwork::Regtest, 1, ReceiveAmountBasis::Net, None)
        .await
        .unwrap();

    assert_eq!(quote.attribution_status, SparkFeeAttributionStatus::Unknown);
}

#[async_test_all]
async fn a_quote_that_is_not_hex_is_refused() {
    let (client, _) = client_answering(&RECEIVE_QUOTE_RESPONSE.replace("\"0801\"", "\"not hex\""));

    let err = client
        .lightning_receive_quote(BitcoinNetwork::Regtest, 1, ReceiveAmountBasis::Net, None)
        .await
        .unwrap_err();

    assert!(matches!(err, GraphQLError::Serialization(_)), "{err:?}");
}
