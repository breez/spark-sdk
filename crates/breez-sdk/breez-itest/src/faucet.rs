use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use platform_utils::{
    ContentType, DefaultHttpClient, HttpClient, add_basic_auth_header, add_content_type_header,
};
use serde::{Deserialize, Serialize};
use spark_itest::fixtures::setup::TestFixtures;
use tracing::{debug, info, warn};

/// A slot to make faucet requests in, held until dropped. The number of slots
/// per faucet comes from the FAUCET_CONCURRENCY env var (default: 2). Each slot
/// is a lock file, so the limit holds across test processes as well as within
/// one: cargo-nextest runs every test in a process of its own.
struct FaucetSlot {
    _lock: File,
}

impl FaucetSlot {
    async fn acquire(faucet_url: &str) -> Result<Self> {
        let slots: usize = std::env::var("FAUCET_CONCURRENCY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2);
        let mut hasher = DefaultHasher::new();
        faucet_url.hash(&mut hasher);
        let faucet = hasher.finish();
        loop {
            for slot in 0..slots.max(1) {
                let path =
                    std::env::temp_dir().join(format!("breez-itest-faucet-{faucet:x}-{slot}.lock"));
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)
                    .with_context(|| format!("opening {}", path.display()))?;
                match file.try_lock() {
                    Ok(()) => return Ok(Self { _lock: file }),
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(e)) => {
                        return Err(e).with_context(|| format!("locking {}", path.display()));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// Configuration for the regtest faucet
#[derive(Debug, Clone)]
pub struct FaucetConfig {
    /// GraphQL endpoint URL for the faucet
    /// Default: https://app.lightspark.com/graphql/spark/rc
    pub url: String,
    /// Optional username for basic authentication
    /// Can be set with FAUCET_USERNAME environment variable
    pub username: Option<String>,
    /// Optional password for basic authentication
    /// Can be set with FAUCET_PASSWORD environment variable
    pub password: Option<String>,
    /// The chain a local stack's faucet pays on, which a test can mine itself.
    pub miner: Option<LocalMiner>,
}

impl FaucetConfig {
    /// The faucet a local stack's sspd serves on regtest, which takes no
    /// credentials.
    pub fn for_local_stack(ssp_base_url: &str, fixtures: Arc<TestFixtures>) -> Self {
        Self {
            url: format!("{ssp_base_url}/graphql/spark/rc"),
            username: None,
            password: None,
            miner: Some(LocalMiner(fixtures)),
        }
    }
}

#[derive(Clone)]
pub struct LocalMiner(Arc<TestFixtures>);

impl LocalMiner {
    pub async fn mine_block(&self) -> Result<()> {
        self.0.bitcoind.generate_blocks(1).await?;
        Ok(())
    }
}

impl std::fmt::Debug for LocalMiner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LocalMiner({})", self.0.fixture_id)
    }
}

impl Default for FaucetConfig {
    fn default() -> Self {
        Self {
            url: std::env::var("FAUCET_URL")
                .unwrap_or_else(|_| "https://api.lightspark.com/graphql/spark/rc".to_string()),
            username: std::env::var("FAUCET_USERNAME").ok(),
            password: std::env::var("FAUCET_PASSWORD").ok(),
            miner: None,
        }
    }
}

/// Client for interacting with a regtest faucet
pub struct RegtestFaucet {
    config: FaucetConfig,
    http_client: DefaultHttpClient,
}

#[derive(Debug, Serialize)]
struct GraphQLRequest {
    #[serde(rename = "operationName")]
    operation_name: String,
    variables: FaucetVariables,
    query: String,
}

#[derive(Debug, Serialize)]
struct FaucetVariables {
    amount_sats: u64,
    address: String,
}

#[derive(Debug, Deserialize)]
struct GraphQLResponse {
    data: Option<ResponseData>,
    errors: Option<Vec<GraphQLError>>,
}

#[derive(Debug, Deserialize)]
struct ResponseData {
    request_regtest_funds: RequestRegtestFunds,
}

#[derive(Debug, Deserialize)]
struct RequestRegtestFunds {
    transaction_hash: String,
}

#[derive(Debug, Deserialize)]
struct GraphQLError {
    message: String,
}

impl RegtestFaucet {
    /// Create a new faucet client with default configuration
    pub fn new() -> Result<Self> {
        Self::with_config(FaucetConfig::default())
    }

    /// Create a new faucet client with custom configuration
    pub fn with_config(config: FaucetConfig) -> Result<Self> {
        info!("Initialized faucet client with URL: {}", config.url);
        Ok(Self {
            config,
            http_client: DefaultHttpClient::new(None).expect("http client"),
        })
    }

    /// Fund an address with the specified amount
    ///
    /// Waits for a free faucet slot first, so that tests running in parallel
    /// stay under the faucet's rate limit.
    ///
    /// # Arguments
    /// * `address` - Bitcoin regtest address to fund
    /// * `amount_sats` - Amount in satoshis to send
    ///
    /// # Returns
    /// The transaction hash of the funding transaction
    pub async fn fund_address(&self, address: &str, amount_sats: u64) -> Result<String> {
        const MAX_RETRIES: u32 = 5;

        info!(
            "Requesting funds from faucet: {} sats to address {}",
            amount_sats, address
        );

        let mut last_error = None;

        for attempt in 0..=MAX_RETRIES {
            if attempt > 0 {
                // The faucet rate-limits over a window of many seconds, so the
                // wait grows to a minute, and holds no slot.
                let backoff = Duration::from_secs((2u64 << attempt).min(60));
                warn!(
                    "Faucet request failed, retrying in {}s (attempt {}/{})",
                    backoff.as_secs(),
                    attempt + 1,
                    MAX_RETRIES + 1,
                );
                tokio::time::sleep(backoff).await;
            }

            let _slot = FaucetSlot::acquire(&self.config.url).await?;
            match self.try_fund_address(address, amount_sats).await {
                Ok(txid) => return Ok(txid),
                Err(e) => last_error = Some(e),
            }
        }

        Err(last_error.unwrap())
    }

    async fn try_fund_address(&self, address: &str, amount_sats: u64) -> Result<String> {
        let request_body = GraphQLRequest {
            operation_name: "RequestRegtestFunds".to_string(),
            variables: FaucetVariables {
                amount_sats,
                address: address.to_string(),
            },
            query: "mutation RequestRegtestFunds($address: String!, $amount_sats: Long!) { request_regtest_funds(input: {address: $address, amount_sats: $amount_sats}) { transaction_hash}}".to_string(),
        };

        debug!("Sending GraphQL request: {:?}", request_body);

        let body_json =
            serde_json::to_string(&request_body).context("Failed to serialize request body")?;

        let mut headers = HashMap::new();
        add_content_type_header(&mut headers, ContentType::Json);

        // Add basic authentication if username and password are configured
        if let (Some(username), Some(password)) = (&self.config.username, &self.config.password) {
            add_basic_auth_header(&mut headers, username, password);
        }

        let response = self
            .http_client
            .post(self.config.url.clone(), Some(headers), Some(body_json))
            .await
            .context("Failed to send faucet request")?;

        if !response.is_success() {
            bail!(
                "Faucet request failed with status {}: {}",
                response.status,
                response.body
            );
        }

        let graphql_response: GraphQLResponse =
            response.json().context(response.body.to_string())?;

        // Check for GraphQL errors
        if let Some(errors) = graphql_response.errors {
            let error_messages: Vec<String> = errors.iter().map(|e| e.message.clone()).collect();
            bail!("Faucet returned errors: {}", error_messages.join(", "));
        }

        // Extract transaction hash
        let txid = graphql_response
            .data
            .ok_or_else(|| anyhow::anyhow!("Faucet response missing data"))?
            .request_regtest_funds
            .transaction_hash;

        info!("Successfully funded address, transaction hash: {}", txid);
        Ok(txid)
    }
}

impl Default for RegtestFaucet {
    fn default() -> Self {
        Self::new().expect("Failed to create default faucet client")
    }
}
