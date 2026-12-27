use bitcoin::{Address, address::NetworkUnchecked};
use platform_utils::time::Instant;
use platform_utils::tokio;
use platform_utils::{
    ContentType, HttpClient, HttpError, HttpResponse, REQUEST_TIMEOUT, add_basic_auth_header,
    add_content_type_header,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::chain::RecommendedFees;
use crate::{
    Network,
    chain::{ChainServiceError, Outspend, Utxo},
};

use super::BitcoinChainService;

const TOO_MANY_REQUESTS: u16 = 429;

pub const RETRYABLE_ERROR_CODES: [u16; 3] = [
    429, // TOO_MANY_REQUESTS
    500, // INTERNAL_SERVER_ERROR
    503, // SERVICE_UNAVAILABLE
];

/// Base backoff in milliseconds.
const BASE_BACKOFF_MILLIS: Duration = Duration::from_millis(256);

/// Ceiling on a whole retrying call, so retries cost attempts rather than
/// multiplying how long a caller can be blocked for.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(REQUEST_TIMEOUT);

/// How long a 429 holds off requests when it carries no usable `Retry-After`.
const DEFAULT_RATE_LIMIT_DELAY: Duration = Duration::from_secs(10);

/// Ceiling on the hold-off a `Retry-After` can ask for, so a misconfigured
/// server cannot cut the SDK off from its chain service for hours.
#[allow(clippy::duration_suboptimal_units)]
const MAX_RATE_LIMIT_DELAY: Duration = Duration::from_secs(600);

/// What a request does while the chain service is rate limiting the SDK.
#[derive(Clone, Copy)]
enum OnRateLimit {
    /// Fail at once. For reads, which the SDK repeats on its next sync anyway.
    FailFast,
    /// Wait for the rate limit to clear and try again, if that fits in the
    /// call's time budget. For broadcasts, which nothing repeats for the caller.
    Wait,
}

#[derive(Serialize, Deserialize, Clone)]
struct TxInfo {
    txid: String,
    status: super::TxStatus,
}

/// Minimal esplora `/address/:address/txs` entry: the txid, its confirmation
/// status, and the outputs (scanned to find the ones paying the queried address).
#[derive(Deserialize)]
struct AddressTx {
    txid: String,
    status: super::TxStatus,
    vout: Vec<AddressTxVout>,
}

#[derive(Deserialize)]
struct AddressTxVout {
    #[serde(default)]
    scriptpubkey_address: Option<String>,
    value: u64,
}

pub struct BasicAuth {
    username: String,
    password: String,
}

impl BasicAuth {
    pub fn new(username: String, password: String) -> Self {
        Self { username, password }
    }
}

struct RestClientChainServiceInner {
    base_url: String,
    network: Network,
    client: Arc<dyn HttpClient>,
    max_retries: usize,
    basic_auth: Option<BasicAuth>,
    api_type: ChainApiType,
    total_timeout: Duration,
    /// When the service last answered 429, the time its rate limit clears.
    /// Shared by every request, so parallel callers hold off too.
    rate_limited_until: Mutex<Option<Instant>>,
}

/// REST-backed [`BitcoinChainService`].
///
/// The trait is exported through `UniFFI` with `with_foreign`, which makes
/// `UniFFI` re-wrap every `Arc<dyn BitcoinChainService>` that round-trips
/// across the FFI boundary in a foreign-callback proxy — even when both
/// sides are Rust in the same process. That proxy routes calls back into
/// Rust via `UniFFI`'s `RustFuture`, which is polled outside the surrounding
/// tokio runtime context, so `reqwest`'s `tokio::time::sleep` panics with
/// "no reactor running".
///
/// To stay correct under round-tripping (e.g. shared-chain-service in a
/// server-side harness that builds the service in Rust, hands it to a
/// foreign-language integration, and passes it back into multiple SDK
/// instances), we capture a [`tokio::runtime::Handle`] at construction
/// time and dispatch each trait-method body onto it via
/// [`tokio::runtime::Handle::spawn`]. The outer future we return to
/// `UniFFI` is just a `JoinHandle` await — a channel-wakeup poll that
/// needs no tokio context.
pub struct RestClientChainService {
    inner: Arc<RestClientChainServiceInner>,
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    runtime_handle: tokio::runtime::Handle,
}

#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
#[derive(Clone, Copy, Debug)]
pub enum ChainApiType {
    Esplora,
    MempoolSpace,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MempoolSpaceRecommendedFeesResponse {
    fastest_fee: f64,
    half_hour_fee: f64,
    hour_fee: f64,
    economy_fee: f64,
    minimum_fee: f64,
}

impl From<MempoolSpaceRecommendedFeesResponse> for RecommendedFees {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn from(response: MempoolSpaceRecommendedFeesResponse) -> Self {
        Self {
            fastest_fee: response.fastest_fee.ceil() as u64,
            half_hour_fee: response.half_hour_fee.ceil() as u64,
            hour_fee: response.hour_fee.ceil() as u64,
            economy_fee: response.economy_fee.ceil() as u64,
            minimum_fee: response.minimum_fee.ceil() as u64,
        }
    }
}

impl RestClientChainService {
    pub fn new(
        base_url: String,
        network: Network,
        max_retries: usize,
        http_client: Arc<dyn HttpClient>,
        basic_auth: Option<BasicAuth>,
        api_type: ChainApiType,
    ) -> Self {
        Self {
            inner: Arc::new(RestClientChainServiceInner {
                base_url,
                network,
                client: http_client,
                max_retries,
                basic_auth,
                api_type,
                total_timeout: TOTAL_TIMEOUT,
                rate_limited_until: Mutex::new(None),
            }),
            // Captured here so each trait-method body can re-enter the
            // surrounding runtime even when invoked from a `UniFFI`
            // foreign-callback proxy that polls outside any tokio context.
            // Callers reach this constructor from within an async path
            // (`new_rest_chain_service`, `SdkBuilder::build`, etc.), so
            // `Handle::current()` is guaranteed to find a runtime.
            #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
            runtime_handle: tokio::runtime::Handle::current(),
        }
    }

    /// Caps each whole retrying call at `total_timeout` instead of the default,
    /// so a caller with a fallback backend gives up on this one sooner.
    #[must_use]
    pub(crate) fn with_total_timeout(mut self, total_timeout: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.total_timeout = total_timeout;
        }
        self
    }

    /// Runs `work` on the captured tokio runtime (non-WASM) or inline
    /// (WASM, where there's no separate runtime to dispatch onto).
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    async fn run_on_runtime<F, Fut, T>(&self, work: F) -> Result<T, ChainServiceError>
    where
        F: FnOnce(Arc<RestClientChainServiceInner>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, ChainServiceError>> + Send,
        T: Send + 'static,
    {
        use tracing::Instrument;

        let inner = self.inner.clone();
        // The captured runtime may not be the caller's, which `platform_utils::spawn`
        // would use. `in_current_span` keeps the span as it does.
        #[expect(clippy::disallowed_methods)]
        self.runtime_handle
            .spawn(async move { work(inner).await }.in_current_span())
            .await
            .map_err(|e| ChainServiceError::Generic(format!("join error: {e}")))?
    }

    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    async fn run_on_runtime<F, Fut, T>(&self, work: F) -> Result<T, ChainServiceError>
    where
        F: FnOnce(Arc<RestClientChainServiceInner>) -> Fut,
        Fut: std::future::Future<Output = Result<T, ChainServiceError>>,
    {
        work(self.inner.clone()).await
    }
}

impl RestClientChainServiceInner {
    async fn get_response_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<T, ChainServiceError> {
        let url = format!("{}{}", self.base_url, path);
        debug!("Fetching response json from {}", url);
        let (response, _) = self.get_with_retry(&url, self.client.as_ref()).await?;

        let response: T = serde_json::from_str(&response)
            .map_err(|e| ChainServiceError::Generic(e.to_string()))?;

        Ok(response)
    }

    async fn get_response_text(&self, path: &str) -> Result<String, ChainServiceError> {
        let url = format!("{}{}", self.base_url, path);
        debug!("Fetching response text from {}", url);
        let (response, _) = self.get_with_retry(&url, self.client.as_ref()).await?;
        Ok(response)
    }

    /// Sleeps out the current backoff and charges an attempt, or reports that
    /// the retry budget is spent so the caller surfaces the error it is holding.
    async fn backoff(&self, attempts: &mut usize, delay: &mut Duration) -> bool {
        if *attempts >= self.max_retries {
            return false;
        }
        tokio::time::sleep(*delay).await;
        *attempts = attempts.saturating_add(1);
        *delay = delay.saturating_mul(2);
        true
    }

    /// How much of the service's rate limit is left, if it is rate limiting
    /// the SDK right now.
    fn rate_limit_remaining(&self) -> Option<Duration> {
        let until = (*self
            .rate_limited_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner))?;
        until
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
    }

    /// Holds off every request until the rate limit a 429 announced clears.
    /// A later 429 can extend the hold-off but never shortens it.
    fn record_rate_limit(&self, headers: &HashMap<String, String>) {
        let delay = retry_after(headers)
            .unwrap_or(DEFAULT_RATE_LIMIT_DELAY)
            .min(MAX_RATE_LIMIT_DELAY);
        warn!(
            "Chain service {} is rate limiting requests, holding off for {}s",
            self.base_url,
            delay.as_secs()
        );
        let Some(until) = Instant::now().checked_add(delay) else {
            return;
        };
        let mut rate_limited_until = self
            .rate_limited_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if rate_limited_until.is_none_or(|current| current < until) {
            *rate_limited_until = Some(until);
        }
    }

    /// Lets a request through once the service is not rate limiting the SDK.
    /// `FailFast` requests fail while it is, without a request; `Wait` ones
    /// sleep it out unless it lasts past `deadline`.
    async fn pass_rate_limit(
        &self,
        on_rate_limit: OnRateLimit,
        deadline: Option<Instant>,
    ) -> Result<(), ChainServiceError> {
        let Some(remaining) = self.rate_limit_remaining() else {
            return Ok(());
        };
        let fits_budget = deadline.is_some_and(|deadline| {
            Instant::now()
                .checked_add(remaining)
                .is_some_and(|ready| ready < deadline)
        });
        match on_rate_limit {
            OnRateLimit::Wait if fits_budget => {
                tokio::time::sleep(remaining).await;
                Ok(())
            }
            _ => Err(HttpError::Status {
                status: TOO_MANY_REQUESTS,
                body: format!(
                    "rate limited by the chain service for another {}s",
                    remaining.as_secs().saturating_add(1)
                ),
            }
            .into()),
        }
    }

    async fn get_with_retry(
        &self,
        url: &str,
        client: &dyn HttpClient,
    ) -> Result<(String, u16), ChainServiceError> {
        within_timeout(self.total_timeout, self.get_attempts(url, client)).await
    }

    async fn get_attempts(
        &self,
        url: &str,
        client: &dyn HttpClient,
    ) -> Result<(String, u16), ChainServiceError> {
        let mut delay = BASE_BACKOFF_MILLIS;
        let mut attempts = 0;

        loop {
            self.pass_rate_limit(OnRateLimit::FailFast, None).await?;
            let mut headers = HashMap::new();
            if let Some(basic_auth) = &self.basic_auth {
                add_basic_auth_header(&mut headers, &basic_auth.username, &basic_auth.password);
            }

            let response = match client.get(url.to_string(), Some(headers)).await {
                Ok(response) => response,
                Err(e) => {
                    if is_transport_retryable(&e) && self.backoff(&mut attempts, &mut delay).await {
                        continue;
                    }
                    return Err(e.into());
                }
            };

            let HttpResponse {
                body,
                status,
                headers,
            } = response;
            if status == TOO_MANY_REQUESTS {
                // Asking again before the limit clears only extends it, and the
                // read is repeated on the next sync.
                self.record_rate_limit(&headers);
                return Err(HttpError::Status { status, body }.into());
            }
            if is_status_retryable(status) && self.backoff(&mut attempts, &mut delay).await {
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(HttpError::Status { status, body }.into());
            }
            return Ok((body, status));
        }
    }

    async fn post(&self, url: &str, body: Option<String>) -> Result<String, ChainServiceError> {
        within_timeout(self.total_timeout, self.post_attempts(url, body)).await
    }

    async fn post_attempts(
        &self,
        url: &str,
        body: Option<String>,
    ) -> Result<String, ChainServiceError> {
        info!("Posting to {}", url);
        debug!(
            "Posting to {} with body {}",
            url,
            body.clone().unwrap_or_default()
        );

        let mut delay = BASE_BACKOFF_MILLIS;
        let mut attempts = 0;
        let deadline = Instant::now().checked_add(self.total_timeout);

        loop {
            self.pass_rate_limit(OnRateLimit::Wait, deadline).await?;
            let mut headers: HashMap<String, String> = HashMap::new();
            add_content_type_header(&mut headers, ContentType::TextPlain);
            if let Some(basic_auth) = &self.basic_auth {
                add_basic_auth_header(&mut headers, &basic_auth.username, &basic_auth.password);
            }

            let response = match self
                .client
                .post(url.to_string(), Some(headers), body.clone())
                .await
            {
                Ok(response) => response,
                Err(e) => {
                    if is_transport_retryable(&e) && self.backoff(&mut attempts, &mut delay).await {
                        continue;
                    }
                    return Err(e.into());
                }
            };

            let HttpResponse {
                body,
                status,
                headers,
            } = response;
            if status == TOO_MANY_REQUESTS {
                // The next pass through the loop waits the limit out, or fails
                // if it outlasts the time budget.
                self.record_rate_limit(&headers);
                if attempts < self.max_retries {
                    attempts = attempts.saturating_add(1);
                    continue;
                }
                return Err(HttpError::Status { status, body }.into());
            }
            if is_status_retryable(status) && self.backoff(&mut attempts, &mut delay).await {
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(HttpError::Status { status, body }.into());
            }
            return Ok(body);
        }
    }

    async fn recommended_fees_esplora(&self) -> Result<RecommendedFees, ChainServiceError> {
        let fee_map = self
            .get_response_json::<HashMap<u16, f64>>("/fee-estimates")
            .await?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let get_fees = |block: &u16| fee_map.get(block).map_or(0, |fee| fee.ceil() as u64);

        Ok(RecommendedFees {
            fastest_fee: get_fees(&1),
            half_hour_fee: get_fees(&3),
            hour_fee: get_fees(&6),
            economy_fee: get_fees(&25),
            minimum_fee: get_fees(&1008),
        })
    }

    async fn recommended_fees_mempool_space(&self) -> Result<RecommendedFees, ChainServiceError> {
        let response = self
            .get_response_json::<MempoolSpaceRecommendedFeesResponse>("/v1/fees/recommended")
            .await?;
        Ok(response.into())
    }

    // ---- BitcoinChainService method bodies (run on the captured runtime
    //      via the outer struct's `run_on_runtime` helper) ---------------

    async fn do_get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        let address = address
            .parse::<Address<NetworkUnchecked>>()?
            .require_network(self.network.into())?;

        let utxos = self
            .get_response_json::<Vec<Utxo>>(format!("/address/{address}/utxo").as_str())
            .await?;

        Ok(utxos)
    }

    async fn do_get_address_txos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        let address = address
            .parse::<Address<NetworkUnchecked>>()?
            .require_network(self.network.into())?;
        let address_str = address.to_string();

        // A refund address only ever holds its one refund, a child paying that
        // refund's fee and the sweep, so a single (un-paginated) page of history
        // covers it.
        let txs = self
            .get_response_json::<Vec<AddressTx>>(format!("/address/{address}/txs").as_str())
            .await?;
        let mut txos = Vec::new();
        for tx in txs {
            for (vout, out) in tx.vout.iter().enumerate() {
                if out.scriptpubkey_address.as_deref() != Some(address_str.as_str()) {
                    continue;
                }
                txos.push(Utxo {
                    txid: tx.txid.clone(),
                    vout: u32::try_from(vout)
                        .map_err(|_| ChainServiceError::Generic("vout overflow".to_string()))?,
                    value: out.value,
                    status: tx.status.clone(),
                });
            }
        }
        Ok(txos)
    }

    async fn do_get_transaction_status(
        &self,
        txid: String,
    ) -> Result<super::TxStatus, ChainServiceError> {
        let tx_info = self
            .get_response_json::<TxInfo>(format!("/tx/{txid}").as_str())
            .await?;
        Ok(tx_info.status)
    }

    async fn do_tip_height(&self) -> Result<u32, ChainServiceError> {
        // Plain-text height, served by both esplora and mempool.space.
        let height = self.get_response_text("/blocks/tip/height").await?;
        height
            .trim()
            .parse()
            .map_err(|_| ChainServiceError::Generic(format!("invalid tip height: {height}")))
    }

    async fn do_get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError> {
        let tx = self
            .get_response_text(format!("/tx/{txid}/hex").as_str())
            .await?;
        Ok(tx)
    }

    async fn do_get_outspend(
        &self,
        txid: String,
        vout: u32,
    ) -> Result<Outspend, ChainServiceError> {
        let outspend = self
            .get_response_json::<Outspend>(format!("/tx/{txid}/outspend/{vout}").as_str())
            .await?;
        Ok(outspend)
    }

    /// Safe to retry: a re-broadcast of a transaction the server did accept is
    /// answered "already known" rather than acted on twice.
    async fn do_broadcast_transaction(&self, tx: String) -> Result<(), ChainServiceError> {
        let url = format!("{}{}", self.base_url, "/tx");
        self.post(&url, Some(tx)).await?;
        Ok(())
    }

    async fn do_recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        match self.api_type {
            ChainApiType::Esplora => self.recommended_fees_esplora().await,
            ChainApiType::MempoolSpace => self.recommended_fees_mempool_space().await,
        }
    }
}

#[macros::async_trait]
impl BitcoinChainService for RestClientChainService {
    async fn get_address_utxos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_get_address_utxos(address).await })
            .await
    }

    async fn get_address_txos(&self, address: String) -> Result<Vec<Utxo>, ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_get_address_txos(address).await })
            .await
    }

    async fn get_transaction_status(
        &self,
        txid: String,
    ) -> Result<super::TxStatus, ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_get_transaction_status(txid).await })
            .await
    }

    async fn tip_height(&self) -> Result<u32, ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_tip_height().await })
            .await
    }

    async fn get_transaction_hex(&self, txid: String) -> Result<String, ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_get_transaction_hex(txid).await })
            .await
    }

    async fn get_outspend(&self, txid: String, vout: u32) -> Result<Outspend, ChainServiceError> {
        self.run_on_runtime(move |inner| async move { inner.do_get_outspend(txid, vout).await })
            .await
    }

    async fn broadcast_transaction(&self, tx: String) -> Result<(), ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_broadcast_transaction(tx).await })
            .await
    }

    async fn recommended_fees(&self) -> Result<RecommendedFees, ChainServiceError> {
        self.run_on_runtime(|inner| async move { inner.do_recommended_fees().await })
            .await
    }
}

fn is_status_retryable(status: u16) -> bool {
    RETRYABLE_ERROR_CODES.contains(&status)
}

fn is_transport_retryable(error: &HttpError) -> bool {
    matches!(error, HttpError::Request(_))
}

/// The delay a `Retry-After` header asks for, in its delta-seconds form. The
/// HTTP-date form is not parsed, so the caller falls back to its default.
fn retry_after(headers: &HashMap<String, String>) -> Option<Duration> {
    let secs: u64 = headers.get("retry-after")?.trim().parse().ok()?;
    Some(Duration::from_secs(secs))
}

/// Fails `work` once `timeout` has elapsed, whatever attempt it is on.
async fn within_timeout<T>(
    timeout: Duration,
    work: impl std::future::Future<Output = Result<T, ChainServiceError>>,
) -> Result<T, ChainServiceError> {
    match tokio::time::timeout(timeout, work).await {
        Ok(result) => result,
        Err(_) => Err(HttpError::Timeout(format!(
            "gave up after {}s of attempts",
            timeout.as_secs()
        ))
        .into()),
    }
}

#[cfg(test)]
mod tests;
