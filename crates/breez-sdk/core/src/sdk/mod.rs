mod api;
mod bridging;
mod buy;
mod chain_queries;
mod contacts;
mod deposits;
pub(crate) mod exit_chain_downloader;
mod helpers;
mod init;
mod lightning_address;
mod lightning_sender;
mod lnurl;
mod payments;
mod recover_funds;
mod runtime;
mod sync;
mod sync_coordinator;
#[cfg(all(test, feature = "sqlite", not(target_family = "wasm")))]
pub(crate) mod test_sdk;
mod token_allowances;
mod unilateral_exit;
mod unilateral_exit_backup;
mod watchtower_exit;

pub use bridging::{
    BridgeAmountSide, BridgeRoutePair, BridgeRoutePairSide, BridgeStatus, BridgingClient,
    BridgingConfig, CreateBridgeRequest, CreateBridgeResponse, GetBridgeRoutesRequest,
    GetBridgeRoutesResponse, GetBridgeStatusRequest, GetBridgeStatusResponse,
    default_bridging_config, new_bridging_client,
};
pub(crate) use helpers::{fill_lnurl_success_action, partner_id};
pub(crate) use lightning_sender::{
    InFlightSend, LightningSender, PendingLightningSend, Resumption, issued_quote,
};
pub(crate) use runtime::{RuntimeEvent, SdkRuntime, runtime_from_config};
pub(crate) use sync_coordinator::SyncCoordinator;

use bitflags::bitflags;
use breez_sdk_common::{buy::moonpay::MoonpayProvider, fiat::FiatService};
use platform_utils::tokio;
use platform_utils::{HttpClient, HttpResponse};
use spark_wallet::SparkWallet;
use std::sync::Arc;
use tokio::sync::{Mutex, OnceCell, oneshot, watch};

use crate::{
    BitcoinChainService, LeafOptimizationConfig, Logger, Network, SyncError,
    TokenOptimizationConfig, error::SdkError, events::EventEmitter, lnurl::LnurlServerClient,
    logger, models::Config, models::SparkConfig, persist::Storage, rewards::RewardsDelegator,
    signer::lnurl_auth::LnurlAuthSignerAdapter, stable_balance::StableBalance,
    token_conversion::TokenConverter,
};

#[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
const BREEZ_SYNC_SERVICE_URL: &str = "https://datasync.breez.technology";

#[cfg(all(target_family = "wasm", target_os = "unknown"))]
const BREEZ_SYNC_SERVICE_URL: &str = "https://datasync.breez.technology:442";

const SPARK_STATUS_URL: &str = "https://status.spark.money/api/v1/status";

pub(crate) const CLAIM_TX_SIZE_VBYTES: u64 = 99;
pub(crate) const SYNC_PAGING_LIMIT: u32 = 100;

bitflags! {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct SyncType: u32 {
        const Wallet = 1 << 0;
        const WalletState = 1 << 1;
        const Deposits = 1 << 2;
        const LnurlMetadata = 1 << 3;
        const ExitChainState = 1 << 4;
        const Full = Self::Wallet.0.0
            | Self::WalletState.0.0
            | Self::Deposits.0.0
            | Self::LnurlMetadata.0.0
            | Self::ExitChainState.0.0;
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SyncRequest {
    pub(crate) sync_type: SyncType,
    #[allow(clippy::type_complexity)]
    pub(crate) reply: Arc<Mutex<Option<oneshot::Sender<Result<(), SdkError>>>>>,
    /// If true, bypass the "recently synced" check and sync immediately.
    /// Use for event-driven syncs (after payments, transfers, etc.) that should happen immediately.
    pub(crate) force: bool,
}

impl SyncRequest {
    pub(crate) async fn reply(&self, error: Option<SdkError>) {
        if let Some(reply) = self.reply.lock().await.take() {
            let _ = match error {
                Some(e) => reply.send(Err(e)),
                None => reply.send(Ok(())),
            };
        }
    }
}

/// `BreezSDK` is a wrapper around `SparkSDK` that provides a more structured API
/// with request/response objects and comprehensive error handling.
#[derive(Clone)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Object))]
pub struct BreezSdk {
    /// The wallet's identity public key, which tags the instance's log lines.
    pub(crate) instance_id: String,
    pub(crate) config: Config,
    pub(crate) spark_wallet: Arc<SparkWallet>,
    pub(crate) storage: Arc<dyn Storage>,
    pub(crate) chain_service: Arc<dyn BitcoinChainService>,
    pub(crate) fiat_service: Arc<dyn FiatService>,
    pub(crate) lnurl_client: Arc<dyn HttpClient>,
    pub(crate) lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
    pub(crate) lnurl_auth_signer: Option<Arc<LnurlAuthSignerAdapter>>,
    pub(crate) event_emitter: Arc<EventEmitter>,
    pub(crate) shutdown_sender: watch::Sender<()>,
    /// Wakes the exit chain downloader once an operation has changed the leaf
    /// set. Held even when collection is off, so nothing has to branch on it.
    pub(crate) exit_chain_trigger: exit_chain_downloader::ExitChainTrigger,
    pub(crate) runtime: SdkRuntime,
    /// Coordinator for coalescing duplicate sync requests
    pub(crate) sync_coordinator: SyncCoordinator,
    /// Serialises claim attempts on the same deposit across the sync cascade
    /// and explicit `claim_deposit` calls.
    pub(crate) claim_guards: deposits::ClaimGuards,
    pub(crate) initial_synced_watcher: watch::Receiver<bool>,
    /// The latest wallet sync's failure, cleared when one succeeds.
    pub(crate) last_sync_error: Arc<Mutex<Option<SyncError>>>,
    /// Parses payment inputs over the SDK's own transports, so lightning-address
    /// and LNURL lookups honour the proxy and ride the redirect-validating
    /// LNURL client (their hosts are chosen by remote parties).
    pub(crate) input_parser: Arc<SdkInputParser>,
    pub(crate) spark_private_mode_initialized: Arc<OnceCell<()>>,
    pub(crate) token_converter: Arc<dyn TokenConverter>,
    /// Set on mainnet only.
    pub(crate) rewards_delegator: Option<Arc<RewardsDelegator>>,
    pub(crate) stable_balance: Option<Arc<StableBalance>>,
    pub(crate) buy_bitcoin_provider: Arc<MoonpayProvider>,
    pub(crate) cross_chain_context: crate::cross_chain::CrossChainContext,
    /// The wallet-backed Orchestra service, built whether or not cross-chain
    /// payments are enabled. Set on mainnet with background tasks on.
    pub(crate) orchestra: Option<Arc<crate::cross_chain::OrchestraService>>,
    /// Pays LN invoices and persists the resulting payment rows.
    pub(crate) lightning_sender: Arc<LightningSender>,
    /// Whether Lightning receives and sends are priced by SSP fee quotes. Set
    /// when a partner token is attached to SSP requests: without one every
    /// quote is feeless, so it would only cost a round trip.
    pub(crate) quote_lightning_payments: bool,
    /// Whether Lightning sends are priced by SSP fee quotes: as for receives,
    /// and only with a signer that can split one transfer across receivers.
    pub(crate) quote_lightning_sends: bool,
    /// Shared by the copies the app holds and absent from the copies background
    /// tasks hold (see [`BreezSdk::background_clone`]), so the SDK stops when
    /// the app releases its last copy.
    pub(crate) _shutdown_handle: Option<Arc<ShutdownHandle>>,
}

/// Signals shutdown, as `disconnect` does, when the app releases its last copy
/// of the SDK. It may be dropped on any thread, long after the app let go, so
/// it only sends the signal and never waits for the tasks to stop.
pub(crate) struct ShutdownHandle {
    shutdown_sender: watch::Sender<()>,
}

impl ShutdownHandle {
    pub(crate) fn new(shutdown_sender: watch::Sender<()>) -> Self {
        Self { shutdown_sender }
    }
}

impl Drop for ShutdownHandle {
    fn drop(&mut self) {
        // An error means no background task is listening, so there is nothing
        // to stop.
        let _ = self.shutdown_sender.send(());
    }
}

impl BreezSdk {
    /// A copy for a background task. It doesn't keep the SDK running once the
    /// app has released it.
    pub(crate) fn background_clone(&self) -> Self {
        Self {
            _shutdown_handle: None,
            ..self.clone()
        }
    }
}

/// The parser bound to the SDK's shared HTTP client and its DNS resolver.
pub(crate) type SdkInputParser =
    breez_sdk_common::input::InputParser<Arc<dyn HttpClient>, breez_sdk_common::dns::Resolver>;

pub(crate) struct BreezSdkParams {
    pub instance_id: String,
    pub config: Config,
    pub input_parser: Arc<SdkInputParser>,
    pub storage: Arc<dyn Storage>,
    pub chain_service: Arc<dyn BitcoinChainService>,
    pub fiat_service: Arc<dyn FiatService>,
    pub lnurl_client: Arc<dyn HttpClient>,
    pub lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
    pub lnurl_auth_signer: Option<Arc<LnurlAuthSignerAdapter>>,
    pub shutdown_sender: watch::Sender<()>,
    pub runtime: SdkRuntime,
    pub spark_wallet: Arc<SparkWallet>,
    pub event_emitter: Arc<EventEmitter>,
    pub buy_bitcoin_provider: Arc<MoonpayProvider>,
    pub token_converter: Arc<dyn TokenConverter>,
    pub rewards_delegator: Option<Arc<RewardsDelegator>>,
    pub stable_balance: Option<Arc<StableBalance>>,
    pub sync_coordinator: SyncCoordinator,
    pub cross_chain_context: crate::cross_chain::CrossChainContext,
    pub orchestra: Option<Arc<crate::cross_chain::OrchestraService>>,
    pub lightning_sender: Arc<LightningSender>,
    pub quote_lightning_payments: bool,
    pub quote_lightning_sends: bool,
}

/// Sets up the SDK's logging: a log file in `log_dir`, an `app_logger` that
/// receives each entry, and `log_filter` in `RUST_LOG` syntax. Calling it again
/// replaces all three.
#[allow(clippy::needless_pass_by_value)]
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn init_logging(
    log_dir: Option<String>,
    app_logger: Option<Box<dyn Logger>>,
    log_filter: Option<String>,
) -> Result<(), SdkError> {
    logger::init_logging(log_dir.as_deref(), app_logger, log_filter.as_deref())
}

/// Connects to the Spark network using the provided configuration and mnemonic.
///
/// # Arguments
///
/// * `request` - The connection request object
///
/// # Returns
///
/// Result containing either the initialized `BreezSdk` or an `SdkError`
#[cfg(feature = "sqlite")]
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
pub async fn connect(request: crate::ConnectRequest) -> Result<BreezSdk, SdkError> {
    let builder = super::sdk_builder::SdkBuilder::new(request.config, request.seed)
        .with_default_storage(request.storage_dir);
    let sdk = builder.build().await?;
    Ok(sdk)
}

/// Connects to the Spark network using an external signer.
///
/// This method allows using a custom signer implementation instead of providing
/// a seed directly.
///
/// # Arguments
///
/// * `request` - The connection request object with external signer
///
/// # Returns
///
/// Result containing either the initialized `BreezSdk` or an `SdkError`
#[cfg(feature = "sqlite")]
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
pub async fn connect_with_signer(
    request: crate::ConnectWithSignerRequest,
) -> Result<BreezSdk, SdkError> {
    let builder = super::sdk_builder::SdkBuilder::new_with_signer(
        request.config,
        request.breez_signer,
        request.spark_signer,
    )
    .with_default_storage(request.storage_dir);
    let sdk = builder.build().await?;
    Ok(sdk)
}

/// Connects to the Spark network using a signing-only external signer.
///
/// Use this instead of [`connect_with_signer`] for a signer that can't perform
/// the SDK's local ECIES/HMAC operations (for example a policy-restricted
/// enclave). The SDK keeps session tokens in plaintext and disables the features
/// that rely on ECIES/HMAC.
///
/// # Arguments
///
/// * `request` - The connection request object with a signing-only external signer
///
/// # Returns
///
/// Result containing either the initialized `BreezSdk` or an `SdkError`
#[cfg(feature = "sqlite")]
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
pub async fn connect_with_signing_only_signer(
    request: crate::ConnectWithSigningOnlySignerRequest,
) -> Result<BreezSdk, SdkError> {
    let builder = super::sdk_builder::SdkBuilder::new_with_signing_only_signer(
        request.config,
        request.breez_signer,
        request.spark_signer,
    )
    .with_default_storage(request.storage_dir);
    let sdk = builder.build().await?;
    Ok(sdk)
}

/// Reads a [`SparkConfig`] from JSON, for a deployment that publishes its
/// operators, service provider and certificates as a file. Set it on
/// [`Config::spark_config`] to connect a wallet to that deployment.
#[cfg_attr(feature = "uniffi", uniffi::export)]
// The bindings pass an owned string.
#[allow(clippy::needless_pass_by_value)]
pub fn parse_spark_config(json: String) -> Result<SparkConfig, SdkError> {
    serde_json::from_str(&json).map_err(|e| SdkError::InvalidInput(e.to_string()))
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn default_config(network: Network) -> Config {
    let lnurl_domain = match network {
        Network::Mainnet => Some("breez.tips".to_string()),
        Network::Signet | Network::Regtest => None,
    };
    Config {
        api_key: None,
        network,
        sync_interval_secs: 60, // every 1 minute
        max_deposit_claim_fee: Some(crate::MaxFee {
            onchain: crate::MaxOnchainFee::Rate { sat_per_vbyte: 1 },
            proportional_ppm: Some(1_000),
            fixed_sats: None,
        }),
        lnurl_domain,
        prefer_spark_over_lightning: false,
        exit_chain_auto_fetch_enabled: true,
        watchtower_fee_ladder_enabled: None,
        external_input_parsers: None,
        use_default_external_input_parsers: true,
        real_time_sync_server_url: Some(BREEZ_SYNC_SERVICE_URL.to_string()),
        private_enabled_default: true,
        leaf_optimization_config: LeafOptimizationConfig {
            auto_enabled: true,
            multiplicity: 1,
        },
        token_optimization_config: TokenOptimizationConfig {
            auto_enabled: true,
            target_output_count: 5,
            min_outputs_threshold: 50,
        },
        stable_balance_config: None,
        max_concurrent_claims: 4,
        spark_config: match network {
            Network::Mainnet | Network::Regtest => Some(default_spark_config(network)),
            Network::Signet => None,
        },
        background_tasks_enabled: true,
        proxy: None,
        cross_chain_config: None,
    }
}

/// Builds a [`Config`] suitable for multi-tenant server-mode deployments.
///
/// This preset returns the same configuration as [`default_config`] with
/// [`background_tasks_enabled`](Config::background_tasks_enabled) set to
/// `false`. In server mode, the SDK is treated as a library: the host
/// orchestrates sync, claiming, and event delivery (typically via webhooks)
/// explicitly, so an ephemeral SDK instance stays cheap and predictable.
///
/// Config fields whose background services are gated off are reset to their
/// inactive shape: `real_time_sync_server_url` and `cross_chain_config` are
/// set to `None`, and both `leaf_optimization_config.auto_enabled` and
/// `token_optimization_config.auto_enabled` are set to `false`. The SDK
/// rejects builds where `background_tasks_enabled` is `false` and any of
/// those fields is left in its active shape, so flip the flag via this
/// helper rather than by hand.
///
/// Explicit operations (`sync_wallet`, `claim_deposit`,
/// `list_unclaimed_deposits`, `refund_deposit`,
/// `refund_pending_conversions`, etc.) continue to work and are the intended
/// entry points in this mode.
///
/// Stable Balance is not supported in this mode because its conversion worker
/// is a background service.
///
/// One-time setup that the SDK normally applies automatically — notably
/// `private_enabled_default` — is NOT applied in this mode. Drive setup
/// explicitly via `update_user_settings` (and any other relevant APIs) so
/// ephemeral per-request SDK instances incur no implicit setup overhead.
///
/// `get_info` reads balance directly from the spark wallet in this mode
/// rather than from the background-maintained storage cache, so balance
/// reflects the latest local sync and `ensure_synced=true` is rejected with
/// an invalid-input error
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn default_server_config(network: Network) -> Config {
    let mut config = default_config(network);
    config.background_tasks_enabled = false;
    config.real_time_sync_server_url = None;
    config.leaf_optimization_config.auto_enabled = false;
    config.token_optimization_config.auto_enabled = false;
    config.cross_chain_config = None;
    config
}

/// Builds the default [`SparkConfig`](crate::models::SparkConfig) for the given network.
///
/// Surfaced through [`default_config`] as `Config::spark_config` so callers can read the
/// baked-in operator and SSP endpoints and selectively override individual fields (e.g. to
/// point at a staging environment) before passing the [`Config`] to [`connect`].
#[expect(
    clippy::expect_used,
    reason = "built-in operator ids are small indexes, so they fit in u32"
)]
fn default_spark_config(network: Network) -> crate::models::SparkConfig {
    use crate::models::{SparkSigningOperator, SparkSspConfig};

    let wallet_config = spark_wallet::SparkWalletConfig::default_config(network.into());

    let coordinator_identifier = hex::encode(
        wallet_config
            .operator_pool
            .get_coordinator()
            .identifier
            .serialize(),
    );

    let signing_operators = wallet_config
        .operator_pool
        .get_all_operators()
        .map(|op| SparkSigningOperator {
            id: u32::try_from(op.id).expect("operator id fits in u32"),
            identifier: hex::encode(op.identifier.serialize()),
            address: op.address.clone(),
            identity_public_key: hex::encode(op.identity_public_key.serialize()),
            ca_cert_pem: op
                .ca_cert
                .as_ref()
                .and_then(|b| String::from_utf8(b.clone()).ok()),
        })
        .collect();

    let ssp = &wallet_config.service_provider_config;

    crate::models::SparkConfig {
        coordinator_identifier,
        threshold: wallet_config.split_secret_threshold,
        signing_operators,
        ssp_config: SparkSspConfig {
            base_url: ssp.base_url.clone(),
            identity_public_key: hex::encode(ssp.identity_public_key.serialize()),
            schema_endpoint: ssp.schema_endpoint.clone(),
        },
        expected_withdraw_bond_sats: wallet_config.tokens_config.expected_withdraw_bond_sats,
        expected_withdraw_relative_block_locktime: wallet_config
            .tokens_config
            .expected_withdraw_relative_block_locktime,
        max_token_transaction_inputs: None,
    }
}

/// The two default external signers created from one mnemonic by
/// [`default_external_signers`].
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ExternalSigners {
    /// External signer for non-Spark SDK signing (LNURL-auth, sync, message
    /// signing, ECIES).
    pub breez_signer: Arc<dyn crate::signer::ExternalBreezSigner>,
    /// External high-level Spark signer for the Spark wallet flows.
    pub spark_signer: Arc<dyn crate::signer::ExternalSparkSigner>,
}

/// A signing-only external signer paired with the Spark signer, for wallets that
/// connect via [`connect_with_signing_only_signer`]. The Breez half performs
/// signing only, without the SDK's local ECIES/HMAC operations.
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct SigningOnlyExternalSigners {
    /// Signing-only external signer for non-Spark SDK signing.
    pub breez_signer: Arc<dyn crate::signer::ExternalSigningSigner>,
    /// External high-level Spark signer for the Spark wallet flows.
    pub spark_signer: Arc<dyn crate::signer::ExternalSparkSigner>,
}

/// Creates the default external signers from a mnemonic.
///
/// This is a convenience factory method for creating the two signer halves
/// that can be passed to `connect_with_signer` or `SdkBuilder::new_with_signer`.
/// Key derivation matches the seed-based connect path: an SDK built either way
/// from the same mnemonic is the same wallet.
///
/// # Arguments
///
/// * `mnemonic` - BIP39 mnemonic phrase (12 or 24 words)
/// * `passphrase` - Optional passphrase for the mnemonic
/// * `network` - Network to use (Mainnet, Signet, or Regtest)
/// * `account_number` - Account number in the derivation path. Unset uses the
///   network default: 0 on Regtest and Signet, 1 on Mainnet.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn default_external_signers(
    mnemonic: String,
    passphrase: Option<String>,
    network: Network,
    account_number: Option<u32>,
) -> Result<ExternalSigners, SdkError> {
    use crate::signer::{DefaultExternalSigner, DefaultExternalSparkSigner};

    let breez_signer = DefaultExternalSigner::new(
        mnemonic.clone(),
        passphrase.clone(),
        network,
        account_number,
    )?;
    let spark_signer =
        DefaultExternalSparkSigner::new(mnemonic, passphrase, network, account_number)?;

    Ok(ExternalSigners {
        breez_signer: Arc::new(breez_signer),
        spark_signer: Arc::new(spark_signer),
    })
}

/// The 32-byte digest an [`ExternalSparkSigner`](crate::signer::ExternalSparkSigner)
/// signs for `request`, with the identity key, as is. Computed from the quote
/// itself, so a signer never signs bytes the requester chose.
#[cfg_attr(feature = "uniffi", uniffi::export)]
#[allow(
    clippy::needless_pass_by_value,
    reason = "bindings pass records by value"
)]
pub fn quote_signing_digest(
    request: crate::signer::ExternalSignQuoteRequest,
) -> Result<Vec<u8>, SdkError> {
    Ok(request
        .to_sign_quote_request()?
        .digest()
        .map_err(|e| SdkError::InvalidInput(e.to_string()))?
        .to_vec())
}

/// Options for [`get_spark_status`].
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct GetSparkStatusRequest {
    /// Routes the status request through a SOCKS5 proxy. Pass the same value as
    /// [`Config::proxy`]: this call runs without an SDK instance, so it cannot
    /// pick the setting up on its own.
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub proxy: Option<crate::ProxyConfig>,
}

/// Fetches the current status of Spark network services relevant to the SDK.
///
/// This function queries the Spark status API and returns the worst status
/// across the Spark Operators and SSP services.
///
/// Returns an error when the status service cannot be reached or answers with
/// an error. This means the status is unknown, not that Spark is down.
#[cfg_attr(feature = "uniffi", uniffi::export(async_runtime = "tokio"))]
pub async fn get_spark_status(
    request: GetSparkStatusRequest,
) -> Result<crate::SparkStatus, SdkError> {
    let http_client = crate::ProxyConfig::http_client(request.proxy.as_ref(), None)?;

    let response = http_client
        .get(SPARK_STATUS_URL.to_string(), None)
        .await
        .map_err(|e| SdkError::NetworkError(e.to_string()))?;

    parse_spark_status(&response)
}

fn parse_spark_status(response: &HttpResponse) -> Result<crate::SparkStatus, SdkError> {
    use chrono::DateTime;

    #[derive(serde::Deserialize)]
    struct StatusApiResponse {
        services: Vec<StatusApiService>,
        #[serde(rename = "lastUpdated")]
        last_updated: String,
    }

    #[derive(serde::Deserialize)]
    struct StatusApiService {
        name: String,
        status: String,
    }

    fn parse_service_status(s: &str) -> crate::ServiceStatus {
        match s {
            "operational" => crate::ServiceStatus::Operational,
            "degraded" => crate::ServiceStatus::Degraded,
            "partial" => crate::ServiceStatus::Partial,
            "major" => crate::ServiceStatus::Major,
            _ => {
                tracing::warn!("Unknown service status: {s}");
                crate::ServiceStatus::Unknown
            }
        }
    }

    fn severity(status: crate::ServiceStatus) -> u8 {
        match status {
            crate::ServiceStatus::Operational => 0,
            crate::ServiceStatus::Unknown => 1,
            crate::ServiceStatus::Degraded => 2,
            crate::ServiceStatus::Partial => 3,
            crate::ServiceStatus::Major => 4,
        }
    }

    if !response.is_success() {
        return Err(SdkError::NetworkError(format!(
            "Spark status request failed with HTTP status {}",
            response.status
        )));
    }

    let api_response: StatusApiResponse = response
        .json()
        .map_err(|e| SdkError::Generic(format!("Failed to parse status response: {e}")))?;

    let status = api_response
        .services
        .iter()
        .filter(|s| s.name == "Spark Operators" || s.name == "SSP")
        .map(|s| parse_service_status(&s.status))
        .max_by_key(|status| severity(*status))
        .unwrap_or(crate::ServiceStatus::Unknown);

    let last_updated = DateTime::parse_from_rfc3339(&api_response.last_updated)
        .map(|dt| dt.timestamp().cast_unsigned())
        .map_err(|e| SdkError::Generic(format!("Failed to parse lastUpdated timestamp: {e}")))?;

    Ok(crate::SparkStatus {
        status,
        last_updated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_server_config_disables_background_tasks() {
        for network in [Network::Mainnet, Network::Regtest, Network::Signet] {
            let cfg = default_server_config(network);
            assert!(!cfg.background_tasks_enabled);
            assert!(cfg.real_time_sync_server_url.is_none());
            assert!(!cfg.leaf_optimization_config.auto_enabled);
            assert!(!cfg.token_optimization_config.auto_enabled);
        }
    }

    #[test]
    fn default_config_enables_background_tasks() {
        assert!(default_config(Network::Mainnet).background_tasks_enabled);
        assert!(default_config(Network::Regtest).background_tasks_enabled);
        assert!(default_config(Network::Signet).background_tasks_enabled);
    }

    /// The shape a local environment writes, which a wallet loads as it is.
    #[test]
    fn parse_spark_config_reads_an_environments_file() {
        let json = r#"{
          "coordinator_identifier": "01",
          "threshold": 2,
          "signing_operators": [
            {
              "id": 0,
              "identifier": "01",
              "address": "http://127.0.0.1:8535",
              "identity_public_key": "02aa"
            }
          ],
          "ssp_config": {
            "base_url": "http://127.0.0.1:59049",
            "identity_public_key": "03bb",
            "schema_endpoint": "graphql/spark/rc"
          },
          "expected_withdraw_bond_sats": 10000,
          "expected_withdraw_relative_block_locktime": 1000
        }"#;

        let config = parse_spark_config(json.to_string()).unwrap();

        assert_eq!(config.threshold, 2);
        assert_eq!(config.signing_operators.len(), 1);
        assert_eq!(config.signing_operators[0].address, "http://127.0.0.1:8535");
        assert_eq!(config.ssp_config.base_url, "http://127.0.0.1:59049");
        // Absent from the file, and not required of it.
        assert!(config.signing_operators[0].ca_cert_pem.is_none());
        assert!(config.max_token_transaction_inputs.is_none());
    }

    #[test]
    fn parse_spark_config_rejects_what_is_not_one() {
        assert!(parse_spark_config("{}".to_string()).is_err());
    }

    fn status_response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            body: body.to_string(),
            headers: std::collections::HashMap::new(),
        }
    }

    #[test]
    fn spark_status_error_response_is_a_network_error() {
        let response = status_response(500, r#"{"message":"Error reading status data"}"#);

        let err = parse_spark_status(&response).unwrap_err();

        assert!(
            matches!(&err, SdkError::NetworkError(m) if m.contains("500")),
            "{err:?}"
        );
    }

    #[test]
    fn spark_status_is_the_worst_of_the_operators_and_ssp() {
        let response = status_response(
            200,
            r#"{
              "services": [
                {"name": "Spark Operators", "status": "operational"},
                {"name": "SSP", "status": "degraded"},
                {"name": "Website", "status": "major"}
              ],
              "lastUpdated": "2026-06-18T00:35:17.229Z"
            }"#,
        );

        let status = parse_spark_status(&response).unwrap();

        assert_eq!(status.status, crate::ServiceStatus::Degraded);
        assert_eq!(status.last_updated, 1_781_742_917);
    }

    #[test]
    fn spark_status_is_unknown_only_when_no_service_reports_a_problem() {
        use crate::ServiceStatus;

        let overall = |operators: &str, ssp: &str| {
            let body = serde_json::json!({
                "services": [
                    {"name": "Spark Operators", "status": operators},
                    {"name": "SSP", "status": ssp},
                ],
                "lastUpdated": "2026-06-18T00:35:17.229Z",
            });
            parse_spark_status(&status_response(200, &body.to_string()))
                .unwrap()
                .status
        };

        for (other, expected) in [
            ("operational", ServiceStatus::Unknown),
            ("degraded", ServiceStatus::Degraded),
            ("partial", ServiceStatus::Partial),
            ("major", ServiceStatus::Major),
            ("maintenance", ServiceStatus::Unknown),
        ] {
            assert_eq!(overall(other, "maintenance"), expected, "{other} operators");
            assert_eq!(overall("maintenance", other), expected, "{other} SSP");
        }
    }

    #[test]
    fn spark_status_is_unknown_when_neither_service_is_listed() {
        let response = status_response(
            200,
            r#"{
              "services": [{"name": "Website", "status": "operational"}],
              "lastUpdated": "2026-06-18T00:35:17.229Z"
            }"#,
        );

        let status = parse_spark_status(&response).unwrap();

        assert_eq!(status.status, crate::ServiceStatus::Unknown);
    }

    /// Whether an impl block's body declares a public method taking `self`.
    fn has_public_method(body: &[&str]) -> bool {
        let next_lines = body.iter().skip(1).map(Some).chain(std::iter::once(None));
        body.iter().zip(next_lines).any(|(line, next)| {
            let Some(signature) = line.strip_prefix("    pub ") else {
                return false;
            };
            if !signature.starts_with("fn ") && !signature.starts_with("async fn ") {
                return false;
            }
            // The receiver is on the signature's first line or right after it.
            line.contains("self") || next.is_some_and(|next| next.contains("self"))
        })
    }

    fn rust_files(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }

    /// Public `BreezSdk` methods log in their instance's span only through
    /// `#[macros::instance_span]` on their impl block, which is easy to forget
    /// on a new one.
    #[test]
    fn impl_blocks_with_public_methods_have_an_instance_span() {
        let mut files = Vec::new();
        rust_files(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut missing = Vec::new();
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            let lines: Vec<&str> = source.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if !line.starts_with("impl BreezSdk") {
                    continue;
                }
                let body: Vec<&str> = lines[i..]
                    .iter()
                    .skip(1)
                    .copied()
                    .take_while(|l| *l != "}")
                    .collect();
                if !has_public_method(&body) {
                    continue;
                }
                let has_attribute = lines[..i]
                    .iter()
                    .rev()
                    .take_while(|l| l.starts_with("#[") || l.starts_with("///"))
                    .any(|l| *l == "#[macros::instance_span]");
                if !has_attribute {
                    missing.push(format!("{}:{}", path.display(), i.saturating_add(1)));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "impl blocks missing #[macros::instance_span]: {missing:?}"
        );
    }
}
