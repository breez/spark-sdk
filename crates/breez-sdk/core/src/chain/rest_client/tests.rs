use super::*;
use crate::Network;
use std::sync::Mutex;

use macros::async_test_all;

#[cfg(feature = "browser-tests")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

#[cfg(test)]
use breez_sdk_common::test_utils::mock_rest_client::{MockResponse, MockRestClient};

#[async_test_all]
async fn test_get_address_utxos() {
    // Mock JSON response from the actual API call
    let mock_response = r#"[
            {
                "txid": "277bbdc3557f163810feea810bf390ed90724ec75de779ab181b865292bb1dc1",
                "vout": 3,
                "status": {
                    "confirmed": true,
                    "block_height": 725850,
                    "block_hash": "00000000000000000002d5aace1354d3f5420fcabf4e931f1c4c7ae9c0b405f8",
                    "block_time": 1646382740
                },
                "value": 24201
            },
            {
                "txid": "3a3774433c15d8c1791806d25043335c2a53e5c0ed19517defa4dba9d0b2019f",
                "vout": 0,
                "status": {
                    "confirmed": true,
                    "block_height": 840719,
                    "block_hash": "0000000000000000000170deaa4ccf2de2f1c94346dfef40318d0a7c5178ffd3",
                    "block_time": 1713994081
                },
                "value": 30236
            },
            {
                "txid": "5f2712d4ab1c9aa09c82c28e881724dc3c8c85cbbe71692e593f3911296d40fd",
                "vout": 74,
                "status": {
                    "confirmed": true,
                    "block_height": 726892,
                    "block_hash": "0000000000000000000841798eb13e9230c11f508121e6e1ba25fff3ad3bc448",
                    "block_time": 1647033214
                },
                "value": 5155
            },
            {
                "txid": "7cb4410874b99055fda468dbca45b20ed910909641b46d9fb86869d560c462de",
                "vout": 0,
                "status": {
                    "confirmed": true,
                    "block_height": 857808,
                    "block_hash": "0000000000000000000286598ae217ea4e5b3c63359f3fe105106556182cb926",
                    "block_time": 1724272387
                },
                "value": 6127
            },
            {
                "txid": "4654a83d953c68ba2c50473a80921bb4e1f01d428b18c65ff0128920865cc314",
                "vout": 126,
                "status": {
                    "confirmed": true,
                    "block_height": 748177,
                    "block_hash": "00000000000000000004a65956b7e99b3fcdfb1c01a9dfe5d6d43618427116be",
                    "block_time": 1659763398
                },
                "value": 22190
            }
        ]"#;

    let mock = MockRestClient::new();
    mock.add_response(MockResponse::new(200, mock_response.to_string()));

    // Create the service with the mock server URL
    let service = RestClientChainService::new(
        "http://localhost:8080".to_string(),
        Network::Mainnet,
        3,
        Arc::new(mock),
        None,
        ChainApiType::Esplora,
    );

    // Call the method under test
    let mut result = service
        .get_address_utxos("1wiz18xYmhRX6xStj2b9t1rwWX4GKUgpv".to_string())
        .await
        .unwrap();

    // Sort results by value for consistent testing
    result.sort_by_key(|a| a.value);

    // Verify we got the expected number of UTXOs
    assert_eq!(result.len(), 5);

    // Verify the UTXOs are correctly parsed and sorted by value
    assert_eq!(result[0].value, 5155); // Smallest value
    assert_eq!(
        result[0].txid,
        "5f2712d4ab1c9aa09c82c28e881724dc3c8c85cbbe71692e593f3911296d40fd"
    );
    assert_eq!(result[0].vout, 74);
    assert!(result[0].status.confirmed);
    assert_eq!(result[0].status.block_height, Some(726_892));

    assert_eq!(result[1].value, 6127);
    assert_eq!(
        result[1].txid,
        "7cb4410874b99055fda468dbca45b20ed910909641b46d9fb86869d560c462de"
    );

    assert_eq!(result[2].value, 22190);
    assert_eq!(result[3].value, 24201);
    assert_eq!(result[4].value, 30236); // Largest value

    // Verify all UTXOs are confirmed
    for utxo in &result {
        assert!(utxo.status.confirmed);
        assert!(utxo.status.block_height.is_some());
        assert!(utxo.status.block_time.is_some());
    }
}

#[async_test_all]
async fn test_get_address_txos_returns_spent_outputs() {
    let address = "1wiz18xYmhRX6xStj2b9t1rwWX4GKUgpv";
    // The refund tx pays the address (vout 0); a later sweep spends it and pays
    // elsewhere. get_address_txos must still surface the refund output.
    let mock_response = format!(
        r#"[
                {{
                    "txid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "status": {{ "confirmed": false }},
                    "vout": [
                        {{ "scriptpubkey_address": "1DestinationaaaaaaaaaaaaaaaaaaaaZ", "value": 49000 }}
                    ]
                }},
                {{
                    "txid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "status": {{ "confirmed": true, "block_height": 800000, "block_time": 1700000000 }},
                    "vout": [
                        {{ "scriptpubkey_address": "{address}", "value": 50000 }},
                        {{ "scriptpubkey_address": "1OtheraaaaaaaaaaaaaaaaaaaaaaaaaaZ", "value": 10000 }}
                    ]
                }}
            ]"#
    );

    let mock = MockRestClient::new();
    mock.add_response(MockResponse::new(200, mock_response));
    let service = RestClientChainService::new(
        "http://localhost:8080".to_string(),
        Network::Mainnet,
        3,
        Arc::new(mock),
        None,
        ChainApiType::Esplora,
    );

    let result = service.get_address_txos(address.to_string()).await.unwrap();

    assert_eq!(
        result.len(),
        1,
        "only the output paying the address is kept"
    );
    assert_eq!(
        result[0].txid,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert_eq!(result[0].vout, 0);
    assert_eq!(result[0].value, 50000);
    assert!(result[0].status.confirmed);
}

/// Answers with `failures` transport errors before serving `response`.
struct FlakyTransport {
    remaining_failures: Mutex<usize>,
    attempts: Mutex<usize>,
    error: HttpError,
    response: String,
}

impl FlakyTransport {
    fn new(failures: usize, error: HttpError, response: &str) -> Self {
        Self {
            remaining_failures: Mutex::new(failures),
            attempts: Mutex::new(0),
            error,
            response: response.to_string(),
        }
    }

    fn answer(&self) -> Result<HttpResponse, HttpError> {
        {
            let mut attempts = self.attempts.lock().unwrap();
            *attempts = attempts.saturating_add(1);
        }
        let mut remaining = self.remaining_failures.lock().unwrap();
        if *remaining > 0 {
            *remaining = remaining.saturating_sub(1);
            return Err(self.error.clone());
        }
        Ok(HttpResponse {
            status: 200,
            body: self.response.clone(),
            headers: HashMap::new(),
        })
    }
}

fn broken_pipe() -> HttpError {
    HttpError::Request(
        "client error (SendRequest) : connection error : stream closed because of a \
         broken pipe"
            .to_string(),
    )
}

#[macros::async_trait]
impl HttpClient for FlakyTransport {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<HttpResponse, HttpError> {
        self.answer()
    }

    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        self.answer()
    }

    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        self.answer()
    }
}

fn flaky_service(
    failures: usize,
    error: HttpError,
    response: &str,
) -> (RestClientChainService, Arc<FlakyTransport>) {
    let transport = Arc::new(FlakyTransport::new(failures, error, response));
    let service = RestClientChainService::new(
        "http://localhost:8080".to_string(),
        Network::Mainnet,
        3,
        transport.clone(),
        None,
        ChainApiType::Esplora,
    );
    (service, transport)
}

const TX_STATUS_RESPONSE: &str = r#"{
        "txid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "status": { "confirmed": true, "block_height": 100 }
    }"#;

#[async_test_all]
async fn test_get_retries_transport_errors() {
    let (service, _) = flaky_service(3, broken_pipe(), TX_STATUS_RESPONSE);

    let status = service
        .get_transaction_status("aaaa".to_string())
        .await
        .unwrap();

    assert!(status.confirmed);
}

#[async_test_all]
async fn test_get_gives_up_past_the_retry_budget() {
    let (service, _) = flaky_service(4, broken_pipe(), TX_STATUS_RESPONSE);

    let result = service.get_transaction_status("aaaa".to_string()).await;

    assert!(matches!(
        result,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
}

#[async_test_all]
async fn test_broadcast_retries_transport_errors() {
    let (service, _) = flaky_service(3, broken_pipe(), "aaaa");

    service
        .broadcast_transaction("00".to_string())
        .await
        .unwrap();
}

/// A timeout has already cost the full per-request wait, so it is surfaced
/// rather than spent again.
#[async_test_all]
async fn test_get_does_not_retry_timeouts() {
    let (service, transport) = flaky_service(
        1,
        HttpError::Timeout("operation timed out".to_string()),
        TX_STATUS_RESPONSE,
    );

    let result = service.get_transaction_status("aaaa".to_string()).await;

    assert!(matches!(
        result,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
    assert_eq!(*transport.attempts.lock().unwrap(), 1);
}

/// The timeout covers the whole call, so a transport that keeps failing
/// cannot stretch it by one more attempt.
#[async_test_all]
async fn test_timeout_bounds_the_whole_call() {
    let slow = async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        Ok::<_, ChainServiceError>(())
    };

    let result = within_timeout(Duration::from_millis(50), slow).await;

    assert!(matches!(
        result,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
}

/// A body over the size cap is refused identically every attempt, so it is
/// not worth another one.
#[async_test_all]
async fn test_get_does_not_retry_body_errors() {
    let (service, transport) = flaky_service(
        1,
        HttpError::Body("response exceeds the 10485760 byte limit".to_string()),
        TX_STATUS_RESPONSE,
    );

    let result = service.get_transaction_status("aaaa".to_string()).await;

    assert!(matches!(
        result,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
    assert_eq!(*transport.attempts.lock().unwrap(), 1);
}

/// Answers each request with the next scripted status (and its
/// `Retry-After`, if any), then with 200 once the script runs out.
struct ScriptedStatuses {
    script: Mutex<Vec<(u16, Option<&'static str>)>>,
    attempts: Mutex<usize>,
    response: String,
}

impl ScriptedStatuses {
    fn answer(&self) -> HttpResponse {
        {
            let mut attempts = self.attempts.lock().unwrap();
            *attempts = attempts.saturating_add(1);
        }
        let mut script = self.script.lock().unwrap();
        let (status, retry_after) = if script.is_empty() {
            (200, None)
        } else {
            script.remove(0)
        };
        let headers = retry_after
            .map(|value| ("retry-after".to_string(), value.to_string()))
            .into_iter()
            .collect();
        HttpResponse {
            status,
            body: self.response.clone(),
            headers,
        }
    }
}

#[macros::async_trait]
impl HttpClient for ScriptedStatuses {
    async fn get(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
    ) -> Result<HttpResponse, HttpError> {
        Ok(self.answer())
    }

    async fn post(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        Ok(self.answer())
    }

    async fn delete(
        &self,
        _url: String,
        _headers: Option<HashMap<String, String>>,
        _body: Option<String>,
    ) -> Result<HttpResponse, HttpError> {
        Ok(self.answer())
    }
}

fn scripted_service(
    script: Vec<(u16, Option<&'static str>)>,
    response: &str,
) -> (RestClientChainService, Arc<ScriptedStatuses>) {
    let transport = Arc::new(ScriptedStatuses {
        script: Mutex::new(script),
        attempts: Mutex::new(0),
        response: response.to_string(),
    });
    let service = RestClientChainService::new(
        "http://localhost:8080".to_string(),
        Network::Mainnet,
        3,
        transport.clone(),
        None,
        ChainApiType::Esplora,
    );
    (service, transport)
}

/// Asking again within the window only extends the rate limit, so a 429
/// fails the read at once.
#[async_test_all]
async fn test_get_does_not_retry_a_429() {
    let (service, transport) = scripted_service(vec![(429, Some("120"))], TX_STATUS_RESPONSE);

    let result = service.get_transaction_status("aaaa".to_string()).await;

    assert!(matches!(
        result,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
    assert_eq!(*transport.attempts.lock().unwrap(), 1);
}

/// The rate limit covers the service, not the one request: every other
/// read fails without a request until it clears.
#[async_test_all]
async fn test_a_429_holds_off_every_read_until_retry_after() {
    let (service, transport) = scripted_service(vec![(429, Some("120"))], TX_STATUS_RESPONSE);

    let _ = service.get_transaction_status("aaaa".to_string()).await;
    let tip = service.tip_height().await;
    let hex = service.get_transaction_hex("aaaa".to_string()).await;

    assert!(matches!(
        tip,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
    assert!(matches!(
        hex,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
    assert_eq!(*transport.attempts.lock().unwrap(), 1);
}

#[async_test_all]
async fn test_reads_resume_once_retry_after_has_passed() {
    let (service, transport) = scripted_service(vec![(429, Some("1"))], TX_STATUS_RESPONSE);

    let _ = service.get_transaction_status("aaaa".to_string()).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let status = service
        .get_transaction_status("aaaa".to_string())
        .await
        .unwrap();

    assert!(status.confirmed);
    assert_eq!(*transport.attempts.lock().unwrap(), 2);
}

/// A broadcast is not repeated by a later sync, so it waits out a rate
/// limit that ends within its time budget.
#[async_test_all]
async fn test_broadcast_waits_out_a_short_retry_after() {
    let (service, transport) = scripted_service(vec![(429, Some("1"))], "aaaa");
    let started = Instant::now();

    service
        .broadcast_transaction("00".to_string())
        .await
        .unwrap();

    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(*transport.attempts.lock().unwrap(), 2);
}

/// Waiting for a rate limit that outlasts the time budget would only end in
/// a timeout, so the broadcast fails at once.
#[async_test_all]
async fn test_broadcast_fails_fast_when_retry_after_outlasts_the_budget() {
    let (service, transport) = scripted_service(vec![(429, Some("3600"))], "aaaa");
    let started = Instant::now();

    let result = service.broadcast_transaction("00".to_string()).await;

    assert!(matches!(
        result,
        Err(ChainServiceError::ServiceConnectivity(_))
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(*transport.attempts.lock().unwrap(), 1);
}

/// Other retryable statuses keep their backoff retries.
#[async_test_all]
async fn test_get_still_retries_a_503() {
    let (service, transport) = scripted_service(vec![(503, None)], TX_STATUS_RESPONSE);

    let status = service
        .get_transaction_status("aaaa".to_string())
        .await
        .unwrap();

    assert!(status.confirmed);
    assert_eq!(*transport.attempts.lock().unwrap(), 2);
}

fn retry_after_header(value: &str) -> HashMap<String, String> {
    std::iter::once(("retry-after".to_string(), value.to_string())).collect()
}

#[test]
fn retry_after_reads_delta_seconds_only() {
    assert_eq!(
        retry_after(&retry_after_header(" 120 ")),
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        retry_after(&retry_after_header("Wed, 21 Oct 2026 07:28:00 GMT")),
        None
    );
    assert_eq!(retry_after(&HashMap::new()), None);
}

/// A huge `Retry-After` is capped, and a missing one falls back to the
/// default rather than disabling the hold-off.
#[async_test_all]
async fn test_rate_limit_hold_off_is_bounded() {
    let (service, _) = scripted_service(vec![], TX_STATUS_RESPONSE);

    service
        .inner
        .record_rate_limit(&retry_after_header("999999"));
    let capped = service.inner.rate_limit_remaining().unwrap();
    assert!(capped <= MAX_RATE_LIMIT_DELAY);
    assert!(capped > MAX_RATE_LIMIT_DELAY.saturating_sub(Duration::from_secs(5)));

    let (service, _) = scripted_service(vec![], TX_STATUS_RESPONSE);
    service.inner.record_rate_limit(&HashMap::new());
    let default = service.inner.rate_limit_remaining().unwrap();
    assert!(default <= DEFAULT_RATE_LIMIT_DELAY);
    assert!(default > DEFAULT_RATE_LIMIT_DELAY.saturating_sub(Duration::from_secs(5)));
}

/// A shorter `Retry-After` on a later 429 does not cut an earlier, longer
/// hold-off short.
#[async_test_all]
async fn test_a_later_429_never_shortens_the_hold_off() {
    let (service, _) = scripted_service(vec![], TX_STATUS_RESPONSE);

    service.inner.record_rate_limit(&retry_after_header("300"));
    service.inner.record_rate_limit(&retry_after_header("1"));

    assert!(service.inner.rate_limit_remaining().unwrap() > Duration::from_secs(250));
}
