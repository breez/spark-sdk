#![cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    allow(clippy::arc_with_non_send_sync)
)]
use std::{sync::Arc, time::Duration};

use breez_sdk_common::breez_server::BreezServer;
use breez_sdk_common::buy::moonpay::MoonpayProvider;

use spark_wallet::{
    InMemorySessionStore, PublicKey, SessionStore, SparkSigner, SparkWallet, SparkWalletConfig,
};
use tokio::sync::watch;
use tracing::{Instrument, debug, info, warn};

use flashnet::rewards::{REWARDS_MAINNET_BASE_URL, RewardsClient};

use crate::{
    Credentials, EventEmitter, FiatService, FiatServiceWrapper, Network, Seed,
    chain::{
        BitcoinChainService, FallbackChainService, ValidatingChainService,
        rest_client::{BasicAuth, ChainApiType, RestClientChainService},
    },
    error::SdkError,
    lnurl::{DefaultLnurlServerClient, LnurlServerClient},
    models::Config,
    payment_observer::{PaymentObserver, SparkTransferObserver},
    persist::backend::{ResolvedStores, StorageBackend},
    realtime_sync::{RealTimeSyncParams, init_and_start_real_time_sync},
    rewards::RewardsDelegator,
    sdk::{BreezSdk, BreezSdkParams, SdkRuntime, SyncCoordinator, runtime_from_config},
    sdk_context::{SdkContext, SdkContextConfig, new_shared_sdk_context},
    signer::{breez::BreezSignerImpl, lnurl_auth::LnurlAuthSignerAdapter, rtsync::RTSyncSigner},
    stable_balance::StableBalance,
    token_conversion::TokenConversionMiddleware,
    token_conversion::{OrchestraTokenConverter, TokenConverter, UnavailableTokenConverter},
};

/// One backend added by [`SdkBuilder::with_rest_chain_service`].
///
/// Stored on the builder and resolved during `build()` so the resulting
/// `RestClientChainService` reuses the shared HTTP client from the
/// [`SdkContext`](crate::SdkContext).
#[derive(Clone)]
struct RestChainServiceConfig {
    url: String,
    api_type: ChainApiType,
    credentials: Option<Credentials>,
}

/// Source for the signer - either a seed or an external signer implementation
/// External SDK-layer signer, in one of its two capability profiles. The profile
/// is chosen by the type the integrator supplies at connect, not a runtime flag:
/// a [`SigningOnly`](ExternalBreez::SigningOnly) signer can't perform the SDK's
/// local ECIES/HMAC operations.
#[derive(Clone)]
enum ExternalBreez {
    Full(Arc<dyn crate::signer::ExternalBreezSigner>),
    SigningOnly(Arc<dyn crate::signer::ExternalSigningSigner>),
}

#[derive(Clone)]
enum SignerSource {
    Seed {
        seed: Seed,
        account_number: Option<u32>,
    },
    External {
        breez: ExternalBreez,
        spark: Arc<dyn crate::signer::ExternalSparkSigner>,
    },
}

/// The signers derived from a single signer source. `ecies` is absent for a
/// signing-only signer; the features that depend on it (`rtsync`, session-token
/// encryption, cross-chain) and on HMAC (`lnurl_auth`) are then absent too.
struct Signers {
    ecies: Option<Arc<dyn crate::signer::EciesSigner>>,
    spark: Arc<dyn SparkSigner>,
    rtsync: Option<Arc<RTSyncSigner>>,
    lnurl_auth: Option<Arc<LnurlAuthSignerAdapter>>,
}

/// Inputs to [`build_spark_wallet`] — bundled to avoid an >8-argument helper.
struct BuildSparkWalletParams {
    config: SparkWalletConfig,
    spark_signer: Arc<dyn SparkSigner>,
    session_store: Arc<dyn SessionStore>,
    /// `Some` only in client mode. Wiring it in server mode would leave the
    /// wallet holding a stored `cancellation_token` receiver that's never
    /// consumed (server mode never calls `start_background_processing`), which
    /// would stall `disconnect`'s `Sender::closed()` await forever.
    shutdown_receiver: Option<watch::Receiver<()>>,
    tree_store: Option<Arc<dyn spark_wallet::TreeStore>>,
    token_output_store: Option<Arc<dyn spark_wallet::TokenOutputStore>>,
    payment_observer: Option<Arc<dyn PaymentObserver>>,
    /// Attaches the partner token that attributes fees to SSP and operator
    /// requests.
    partner_header_provider: Option<Arc<dyn spark_wallet::HeaderProvider>>,
    context: Arc<SdkContext>,
}

/// Builder for creating `BreezSdk` instances with customizable components.
#[derive(Clone)]
pub struct SdkBuilder {
    config: Config,
    signer_source: SignerSource,

    storage: Option<Arc<dyn StorageBackend>>,
    session_store: Option<Arc<dyn crate::session_store::SessionStore>>,
    chain_service: Option<Arc<dyn BitcoinChainService>>,
    rest_chain_service_configs: Vec<RestChainServiceConfig>,
    fiat_service: Option<Arc<dyn FiatService>>,
    lnurl_client: Option<Arc<dyn platform_utils::HttpClient>>,
    lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
    payment_observer: Option<Arc<dyn PaymentObserver>>,
    context: Option<Arc<SdkContext>>,
    partner_jwt: Option<String>,
}

impl SdkBuilder {
    /// Creates a new `SdkBuilder` with the provided configuration and seed.
    ///
    /// For external signer support, use `new_with_signer` instead.
    ///
    /// # Arguments
    /// - `config`: The configuration to be used.
    /// - `seed`: The seed for wallet generation.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new(config: Config, seed: Seed) -> Self {
        SdkBuilder {
            config,
            signer_source: SignerSource::Seed {
                seed,
                account_number: None,
            },
            storage: None,
            session_store: None,
            chain_service: None,
            rest_chain_service_configs: Vec::new(),
            fiat_service: None,
            lnurl_client: None,
            lnurl_server_client: None,
            payment_observer: None,
            context: None,
            partner_jwt: None,
        }
    }

    /// Creates a new `SdkBuilder` with the provided configuration and external signers.
    ///
    /// # Arguments
    /// - `config`: The configuration to be used.
    /// - `breez_signer`: External signer for non-Spark SDK signing (LNURL-auth,
    ///   real-time sync, message signing, ECIES).
    /// - `spark_signer`: External high-level Spark signer for the Spark wallet.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new_with_signer(
        config: Config,
        breez_signer: Arc<dyn crate::signer::ExternalBreezSigner>,
        spark_signer: Arc<dyn crate::signer::ExternalSparkSigner>,
    ) -> Self {
        Self::with_external_signer(config, ExternalBreez::Full(breez_signer), spark_signer)
    }

    /// Creates a new `SdkBuilder` with a signing-only external signer.
    ///
    /// Use this for a signer that can't perform the SDK's local ECIES/HMAC
    /// operations (for example a policy-restricted enclave). The SDK keeps
    /// session tokens in plaintext and disables the features that rely on
    /// ECIES/HMAC.
    ///
    /// # Arguments
    /// - `config`: The configuration to be used.
    /// - `breez_signer`: Signing-only external signer for non-Spark SDK signing.
    /// - `spark_signer`: External high-level Spark signer for the Spark wallet.
    #[allow(clippy::needless_pass_by_value)]
    pub fn new_with_signing_only_signer(
        config: Config,
        breez_signer: Arc<dyn crate::signer::ExternalSigningSigner>,
        spark_signer: Arc<dyn crate::signer::ExternalSparkSigner>,
    ) -> Self {
        Self::with_external_signer(
            config,
            ExternalBreez::SigningOnly(breez_signer),
            spark_signer,
        )
    }

    fn with_external_signer(
        config: Config,
        breez: ExternalBreez,
        spark_signer: Arc<dyn crate::signer::ExternalSparkSigner>,
    ) -> Self {
        SdkBuilder {
            config,
            signer_source: SignerSource::External {
                breez,
                spark: spark_signer,
            },
            storage: None,
            session_store: None,
            chain_service: None,
            rest_chain_service_configs: Vec::new(),
            fiat_service: None,
            lnurl_client: None,
            lnurl_server_client: None,
            payment_observer: None,
            context: None,
            partner_jwt: None,
        }
    }

    /// Sets the account number for key derivation. All wallet keys derive from
    /// the seed at `m/8797555'/<account number>'`, so each account number
    /// yields an independent wallet from the same seed.
    ///
    /// When unset, the account number defaults to 0 on Regtest and Signet,
    /// and 1 on Mainnet.
    ///
    /// Note: This only applies when using a seed-based signer. It has no effect
    /// when using an external signer (created with `new_with_signer`).
    ///
    /// # Arguments
    /// - `account_number`: The account number in the derivation path.
    #[must_use]
    pub fn with_account_number(mut self, account_number: u32) -> Self {
        if let SignerSource::Seed {
            account_number: ref mut an,
            ..
        } = self.signer_source
        {
            *an = Some(account_number);
        }
        self
    }

    #[cfg(feature = "sqlite")]
    #[must_use]
    /// Sets the root storage directory to initialize the default storage with.
    /// This initializes both storage and real-time sync storage with the
    /// default implementations.
    /// Arguments:
    /// - `storage_dir`: The data directory for storage.
    pub fn with_default_storage(self, storage_dir: String) -> Self {
        self.with_storage_backend(crate::default_storage(storage_dir))
    }

    #[must_use]
    /// Sets the storage backend to be used by the SDK.
    ///
    /// Build the [`StorageBackend`](crate::StorageBackend) with
    /// [`default_storage`](crate::default_storage),
    /// [`postgres_storage`](crate::postgres_storage),
    /// [`mysql_storage`](crate::mysql_storage) or
    /// [`custom_storage`](crate::custom_storage).
    /// Arguments:
    /// - `storage`: The storage backend to be used.
    pub fn with_storage_backend(mut self, storage: Arc<dyn StorageBackend>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Overrides the session store used to cache Spark operator and SSP auth
    /// tokens, replacing the one the [`StorageBackend`] provides.
    ///
    /// Supply any [`SessionStore`]: a different persistence layer, or a decorator
    /// that wraps the backend's own store (from
    /// [`default_session_store`](crate::default_session_store)) to transform
    /// tokens on read/write while keeping its persistence. One such transform is
    /// at-rest encryption, which the SDK does not apply itself: wrap the store in
    /// a [`SessionStore`] that encrypts in `set_session` and decrypts in
    /// `get_session`.
    ///
    /// Arguments:
    /// - `session_store`: The session store to use in place of the backend's.
    #[must_use]
    pub fn with_session_store(
        mut self,
        session_store: Arc<dyn crate::session_store::SessionStore>,
    ) -> Self {
        self.session_store = Some(session_store);
        self
    }

    #[must_use]
    /// **Deprecated.** Use
    /// [`with_storage_backend`](Self::with_storage_backend) with
    /// [`custom_storage`](crate::custom_storage).
    /// Arguments:
    /// - `storage`: The storage implementation to be used.
    #[deprecated(note = "use `with_storage_backend(custom_storage(storage))`")]
    pub fn with_storage(self, storage: Arc<dyn crate::Storage>) -> Self {
        self.with_storage_backend(crate::custom_storage(storage))
    }

    /// **Deprecated.** Use
    /// [`with_storage_backend`](Self::with_storage_backend) with
    /// [`postgres_storage`](crate::postgres_storage).
    #[cfg(any(feature = "postgres", feature = "db-storage-api"))]
    #[deprecated(note = "use `with_storage_backend(postgres_storage(config)?)`")]
    pub fn with_postgres_backend(
        self,
        config: crate::persist::postgres::PostgresStorageConfig,
    ) -> Result<Self, SdkError> {
        Ok(self.with_storage_backend(crate::postgres_storage(config)?))
    }

    /// **Deprecated.** Use
    /// [`with_storage_backend`](Self::with_storage_backend) with
    /// [`mysql_storage`](crate::mysql_storage).
    #[cfg(any(feature = "mysql", feature = "db-storage-api"))]
    #[deprecated(note = "use `with_storage_backend(mysql_storage(config)?)`")]
    pub fn with_mysql_backend(
        self,
        config: crate::persist::mysql::MysqlStorageConfig,
    ) -> Result<Self, SdkError> {
        Ok(self.with_storage_backend(crate::mysql_storage(config)?))
    }

    /// Threads a shared [`SdkContext`] into this builder.
    ///
    /// Construct the context once via [`new_shared_sdk_context`] and pass the
    /// same `Arc` to every `SdkBuilder` whose SDKs should share its underlying
    /// resources (operator gRPC channels, SSP HTTP client, database pool).
    ///
    /// If not set, `build()` constructs a context internally from the SDK's
    /// own network and api key — fine for a single-SDK process with no DB
    /// backend.
    #[must_use]
    pub fn with_shared_context(mut self, context: Arc<SdkContext>) -> Self {
        self.context = Some(context);
        self
    }

    /// Sets the chain service to be used by the SDK.
    /// Arguments:
    /// - `chain_service`: The chain service to be used.
    #[must_use]
    pub fn with_chain_service(mut self, chain_service: Arc<dyn BitcoinChainService>) -> Self {
        self.chain_service = Some(chain_service);
        self.rest_chain_service_configs.clear();
        self
    }

    /// Adds a REST chain service backend to be used by the SDK.
    ///
    /// Call it more than once to add fallbacks: backends are tried in the
    /// order they were added, moving on to the next when one is unreachable.
    /// Replaces any service set with [`with_chain_service`](Self::with_chain_service).
    ///
    /// Arguments:
    /// - `url`: The base URL of the REST API.
    /// - `api_type`: The API type to be used.
    /// - `credentials`: Optional credentials for basic authentication.
    #[must_use]
    pub fn with_rest_chain_service(
        mut self,
        url: String,
        api_type: ChainApiType,
        credentials: Option<Credentials>,
    ) -> Self {
        self.chain_service = None;
        self.rest_chain_service_configs
            .push(RestChainServiceConfig {
                url,
                api_type,
                credentials,
            });
        self
    }

    /// Sets the fiat service to be used by the SDK.
    /// Arguments:
    /// - `fiat_service`: The fiat service to be used.
    #[must_use]
    pub fn with_fiat_service(mut self, fiat_service: Arc<dyn FiatService>) -> Self {
        self.fiat_service = Some(fiat_service);
        self
    }

    #[must_use]
    pub fn with_lnurl_client(mut self, lnurl_client: Arc<dyn crate::RestClient>) -> Self {
        self.lnurl_client = Some(Arc::new(crate::common::rest::RestClientWrapper::new(
            lnurl_client,
        )));
        self
    }

    #[must_use]
    #[allow(unused)]
    pub fn with_lnurl_server_client(
        mut self,
        lnurl_serverclient: Arc<dyn LnurlServerClient>,
    ) -> Self {
        self.lnurl_server_client = Some(lnurl_serverclient);
        self
    }

    /// Sets the payment observer to be used by the SDK.
    /// This observer will receive callbacks before outgoing payments for Lightning, Spark and onchain Bitcoin.
    /// Arguments:
    /// - `payment_observer`: The payment observer to be used.
    #[must_use]
    #[allow(unused)]
    pub fn with_payment_observer(mut self, payment_observer: Arc<dyn PaymentObserver>) -> Self {
        self.payment_observer = Some(payment_observer);
        self
    }

    /// Builds a [`SparkWalletConfig`](spark_wallet::SparkWalletConfig) from a
    /// [`SparkConfig`](crate::models::SparkConfig).
    fn build_spark_wallet_config(
        network: spark_wallet::Network,
        env_config: &crate::models::SparkConfig,
    ) -> Result<SparkWalletConfig, SdkError> {
        spark_wallet::SparkDeployment::from(env_config)
            .wallet_config(network)
            .map_err(|e| SdkError::InvalidInput(e.to_string()))
    }

    /// Warns when a proxy is configured alongside a caller-supplied service.
    ///
    /// Those arrive as trait objects that already own their transport, which
    /// the SDK cannot inspect or re-route: honouring the proxy is the caller's
    /// responsibility. `with_rest_chain_service` is not listed, since it builds
    /// on the context's proxied client.
    fn warn_about_unproxied_overrides(&self) {
        if self.config.proxy.is_none() {
            return;
        }
        let overrides = [
            ("chain service", self.chain_service.is_some()),
            ("fiat service", self.fiat_service.is_some()),
            ("LNURL HTTP client", self.lnurl_client.is_some()),
            ("LNURL server client", self.lnurl_server_client.is_some()),
        ];
        for (name, supplied) in overrides {
            if supplied {
                warn!(
                    "A proxy is configured but a custom {name} was supplied. \
                     The SDK cannot route it: make sure it connects through the proxy itself."
                );
            }
        }
    }

    /// Builds the `BreezSdk` instance from the configured components.
    pub async fn build(self) -> Result<BreezSdk, SdkError> {
        self.config.validate()?;
        let runtime = runtime_from_config(&self.config);
        validate_server_mode(&self.config, runtime.starts_background_services())?;

        let signers = build_signers(&self.config, &self.signer_source)?;
        validate_signer_capabilities(&self.config, signers.ecies.is_some())?;
        let identity_public_key = signers
            .spark
            .get_identity_public_key()
            .await
            .map_err(|e| SdkError::Generic(e.to_string()))?;

        // Everything the instance logs, here and in the tasks it spawns, is
        // attributed to it.
        let span = crate::logger::instance_span(&identity_public_key.to_string());
        self.build_instance(runtime, signers, identity_public_key)
            .instrument(span)
            .await
    }

    /// Assembles the instance, reading top-to-bottom as a sequence of named
    /// assembly steps.
    #[allow(clippy::too_many_lines)]
    async fn build_instance(
        self,
        runtime: SdkRuntime,
        signers: Signers,
        identity_public_key: PublicKey,
    ) -> Result<BreezSdk, SdkError> {
        let background_services_enabled = runtime.starts_background_services();
        self.warn_about_unproxied_overrides();

        let creates_context = self.context.is_none();
        let context = resolve_context(self.context, &self.config).await?;
        let chain_service = resolve_chain_service(
            self.chain_service,
            self.rest_chain_service_configs,
            &context,
            self.config.network,
        )?;
        let stores =
            resolve_storage(self.storage, &context, &identity_public_key, &self.config).await?;
        // Start the partner-JWT provider now that storage is resolved. When the builder
        // creates its own context (no shared context supplied), bind the resolved
        // storage so the token warm-starts and survives restarts; a shared context
        // starts in-memory only.
        if let Some(provider) = &context.jwt_header_provider {
            provider.start(creates_context.then(|| Arc::clone(&stores.storage)));
        }
        let partner_header_provider: Option<Arc<dyn spark_wallet::HeaderProvider>> =
            match &self.partner_jwt {
                Some(token) => Some(Arc::new(StaticPartnerJwt(token.clone()))),
                None => context
                    .jwt_header_provider
                    .clone()
                    .map(|provider| -> Arc<dyn spark_wallet::HeaderProvider> { provider }),
            };
        let quote_lightning_payments = partner_header_provider.is_some();
        // A quoted send splits its leaves across receivers in one transfer.
        let quote_lightning_sends =
            quote_lightning_payments && signers.spark.supports_split_transfers();

        let user_agent = crate::default_user_agent();
        info!("Building sdk with user agent: {}", user_agent);

        let transport_proxy = self
            .config
            .proxy
            .as_ref()
            .map(platform_utils::ProxyConfig::from);
        // LNURL and lightning-address hosts are chosen by remote parties, so
        // their traffic gets a client that revalidates every redirect hop:
        // an unvalidated redirect would bypass the checks done on the
        // original URL. It shares the shared client's user agent and proxy,
        // and reqwest pools per host, so nothing is lost by keeping it
        // separate.
        let lnurl_http_client: Arc<dyn platform_utils::HttpClient> =
            platform_utils::create_http_client_with_redirect_filter(
                Some(&user_agent),
                transport_proxy.as_ref(),
                breez_sdk_common::lnurl::security::lnurl_redirect_filter(),
            )
            .map_err(|e| SdkError::Generic(format!("Failed to build LNURL HTTP client: {e}")))?;

        let input_parser = Arc::new(crate::sdk::SdkInputParser::new(
            breez_sdk_common::dns::Resolver::with_proxy(transport_proxy.as_ref())
                .map_err(|e| SdkError::Generic(format!("Failed to build DNS resolver: {e}")))?,
            Arc::clone(&lnurl_http_client),
            Some(
                self.config
                    .get_all_external_input_parsers()
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            ),
        ));

        let fiat_service: Arc<dyn breez_sdk_common::fiat::FiatService> = match self.fiat_service {
            Some(service) => Arc::new(FiatServiceWrapper::new(service)),
            None => context.breez_server.clone(),
        };
        let lnurl_client: Arc<dyn platform_utils::HttpClient> = self
            .lnurl_client
            .unwrap_or_else(|| Arc::clone(&lnurl_http_client));

        let spark_wallet_config = finalize_spark_wallet_config(
            &self.config,
            &user_agent,
            background_services_enabled,
            signers.spark.is_remote(),
        )?;
        let shutdown_sender = watch::channel::<()>(()).0;
        // An explicit `with_session_store` override (adapted to the wallet's
        // session-store trait) wins; otherwise use the store the backend
        // resolved (or an in-memory default).
        let override_store = self.session_store.map(|s| {
            Arc::new(crate::session_store::SessionStoreAdapter::new(s)) as Arc<dyn SessionStore>
        });
        let session_store =
            wrap_session_store(override_store.or_else(|| stores.session_store.clone()));

        let spark_wallet = build_spark_wallet(BuildSparkWalletParams {
            config: spark_wallet_config,
            spark_signer: Arc::clone(&signers.spark),
            session_store,
            shutdown_receiver: background_services_enabled.then(|| shutdown_sender.subscribe()),
            tree_store: stores.tree_store.clone(),
            token_output_store: stores.token_output_store.clone(),
            payment_observer: self.payment_observer,
            partner_header_provider,
            context: Arc::clone(&context),
        })
        .await?;

        let lnurl_server_client = resolve_lnurl_server_client(
            self.lnurl_server_client,
            &self.config,
            &context,
            &spark_wallet,
        );

        let real_time_sync_active =
            background_services_enabled && self.config.real_time_sync_server_url.is_some();
        let event_emitter = Arc::new(EventEmitter::new(real_time_sync_active));

        let storage = maybe_wrap_storage_with_real_time_sync(
            Arc::clone(&stores.storage),
            &self.config,
            background_services_enabled,
            user_agent,
            signers.rtsync,
            shutdown_sender.subscribe(),
            Arc::clone(&event_emitter),
            lnurl_server_client.clone(),
        )
        .await?;

        let buy_bitcoin_provider = Arc::new(MoonpayProvider::new(
            context.breez_server.clone(),
            context.http_client.clone(),
            spark_wallet.get_identity_public_key().to_string(),
        ));
        let rewards_delegator =
            build_rewards_delegator(&self.config, &storage, &spark_wallet, &context);

        let sync_coordinator = SyncCoordinator::new();

        // Shared lightning-send helper used by `send_bolt11_invoice`.
        let lightning_sender = Arc::new(crate::sdk::LightningSender::new(
            Arc::clone(&spark_wallet),
            Arc::clone(&storage),
            Arc::clone(&event_emitter),
            shutdown_sender.clone(),
        ));

        let (cross_chain_context, orchestra) = build_cross_chain_context(
            &self.config,
            background_services_enabled,
            &context.breez_server,
            &context.http_client,
            &spark_wallet,
            &storage,
            Arc::clone(&fiat_service),
            &event_emitter,
            shutdown_sender.subscribe(),
        )
        .await;
        let token_converter = build_token_converter(
            &self.config,
            &storage,
            &spark_wallet,
            cross_chain_context.orchestra_quoter(),
        );

        let stable_balance = build_stable_balance(
            &self.config,
            &token_converter,
            &spark_wallet,
            &storage,
            &event_emitter,
        )
        .await;

        // Register TokenConversionMiddleware to suppress conversion child events
        // before they reach external listeners (after StableBalance middleware).
        event_emitter
            .add_middleware(Box::new(TokenConversionMiddleware))
            .await;

        let sdk = BreezSdk::init_and_start(BreezSdkParams {
            instance_id: identity_public_key.to_string(),
            input_parser,
            config: self.config,
            storage,
            chain_service,
            fiat_service,
            lnurl_client,
            lnurl_server_client,
            lnurl_auth_signer: signers.lnurl_auth,
            shutdown_sender,
            runtime,
            spark_wallet,
            event_emitter,
            buy_bitcoin_provider,
            token_converter,
            rewards_delegator,
            stable_balance,
            sync_coordinator,
            cross_chain_context,
            orchestra,
            lightning_sender,
            quote_lightning_payments,
            quote_lightning_sends,
        })
        .await?;
        debug!("Initialized and started breez sdk.");

        Ok(sdk)
    }
}

/// Rejects server-mode configs that depend on background services.
fn validate_server_mode(
    config: &Config,
    background_services_enabled: bool,
) -> Result<(), SdkError> {
    if background_services_enabled {
        return Ok(());
    }
    if config.stable_balance_config.is_some() {
        return Err(SdkError::InvalidInput(
            "stable_balance_config is not supported when background_tasks_enabled is false"
                .to_string(),
        ));
    }
    if config.real_time_sync_server_url.is_some() {
        return Err(SdkError::InvalidInput(
            "real_time_sync_server_url must be None when background_tasks_enabled is false"
                .to_string(),
        ));
    }
    if config.leaf_optimization_config.auto_enabled {
        return Err(SdkError::InvalidInput(
            "leaf_optimization_config.auto_enabled must be false when background_tasks_enabled is false"
                .to_string(),
        ));
    }
    if config.token_optimization_config.auto_enabled {
        return Err(SdkError::InvalidInput(
            "token_optimization_config.auto_enabled must be false when background_tasks_enabled is false"
                .to_string(),
        ));
    }
    if config.cross_chain_config.is_some() {
        return Err(SdkError::InvalidInput(
            "Cross-chain config must be unset when background tasks are disabled".to_string(),
        ));
    }
    Ok(())
}

/// Rejects configs whose features need local encryption when the signer can't
/// perform ECIES.
fn validate_signer_capabilities(config: &Config, has_ecies: bool) -> Result<(), SdkError> {
    if has_ecies {
        return Ok(());
    }
    if config.real_time_sync_server_url.is_some() {
        return Err(SdkError::InvalidInput(
            "Real-time sync requires a signer that supports ECIES".to_string(),
        ));
    }
    if config.cross_chain_config.is_some() {
        return Err(SdkError::InvalidInput(
            "Cross-chain payments require a signer that supports ECIES".to_string(),
        ));
    }
    Ok(())
}

/// Derives the SDK-layer signers from one signer source: the Spark signer, and
/// (when the signer can perform ECIES/HMAC) the `ecies` signer plus the
/// real-time-sync and lnurl-auth signers. A signing-only external signer can do
/// neither, so `ecies`, `rtsync`, and `lnurl_auth` are all left `None`.
fn build_signers(config: &Config, signer_source: &SignerSource) -> Result<Signers, SdkError> {
    use crate::signer::{
        BreezSigner, EciesSigner, ExternalBreezSignerAdapter, ExternalSigningSignerAdapter,
        ExternalSparkSignerAdapter, HmacSigner,
    };

    // The SDK-layer `BreezSigner` (`base`) roots at the identity master
    // (`base/0'`); the high-level Spark signer (the in-process `DefaultSigner`
    // wrapped in a `SparkSignerAdapter`) roots at the account master (`base`).
    #[allow(clippy::type_complexity)]
    let (base, ecies, hmac, spark): (
        Arc<dyn BreezSigner>,
        Option<Arc<dyn EciesSigner>>,
        Option<Arc<dyn HmacSigner>>,
        Arc<dyn SparkSigner>,
    ) = match signer_source {
        SignerSource::Seed {
            seed,
            account_number,
        } => {
            let seed_bytes = seed.to_bytes()?;
            let network = config.network.into();
            let account_number = *account_number;
            // One `BreezSignerImpl` implements all three capability traits.
            let signer = Arc::new(BreezSignerImpl::new(
                spark_wallet::identity_master_key(&seed_bytes, network, account_number)
                    .map_err(|e| SdkError::Generic(e.to_string()))?,
            ));
            let spark: Arc<dyn SparkSigner> = Arc::new(spark_wallet::SparkSignerAdapter::new(
                Arc::new(spark_wallet::DefaultSigner::from_master(
                    spark_wallet::account_master_key(&seed_bytes, network, account_number)
                        .map_err(|e| SdkError::Generic(e.to_string()))?,
                )),
            ));
            (signer.clone(), Some(signer.clone()), Some(signer), spark)
        }
        SignerSource::External { breez, spark } => {
            let spark: Arc<dyn SparkSigner> =
                Arc::new(ExternalSparkSignerAdapter::new(Arc::clone(spark)));
            match breez {
                ExternalBreez::Full(breez) => {
                    // The full adapter implements all three capability traits.
                    let signer = Arc::new(ExternalBreezSignerAdapter::new(Arc::clone(breez)));
                    (signer.clone(), Some(signer.clone()), Some(signer), spark)
                }
                ExternalBreez::SigningOnly(breez) => {
                    let base: Arc<dyn BreezSigner> =
                        Arc::new(ExternalSigningSignerAdapter::new(Arc::clone(breez)));
                    (base, None, None, spark)
                }
            }
        }
    };

    let rtsync = ecies
        .as_ref()
        .map(|ecies| {
            RTSyncSigner::new(base.clone(), ecies.clone(), config.network)
                .map(Arc::new)
                .map_err(|e| SdkError::Generic(e.to_string()))
        })
        .transpose()?;
    let lnurl_auth = hmac
        .as_ref()
        .map(|hmac| Arc::new(LnurlAuthSignerAdapter::new(base.clone(), hmac.clone())));

    Ok(Signers {
        ecies,
        spark,
        rtsync,
        lnurl_auth,
    })
}

/// Resolves the [`SdkContext`] — either the caller-supplied one or a fresh
/// default — and validates that its `network`/`api_key` match the SDK config.
async fn resolve_context(
    supplied: Option<Arc<SdkContext>>,
    config: &Config,
) -> Result<Arc<SdkContext>, SdkError> {
    let context = match supplied {
        Some(ctx) => ctx,
        None => {
            new_shared_sdk_context(SdkContextConfig {
                api_key: config.api_key.clone(),
                proxy: config.proxy.clone(),
                ..SdkContextConfig::new(config.network)
            })
            .await?
        }
    };
    if context.network != config.network || context.api_key != config.api_key {
        return Err(SdkError::Generic(
            "SdkContext network/api_key do not match SdkConfig".to_string(),
        ));
    }
    // The context owns the shared HTTP and gRPC clients, so a proxy that
    // disagrees with the config would leave part of the traffic unproxied.
    if context.proxy != config.proxy {
        return Err(SdkError::Generic(
            "SdkContext proxy does not match SdkConfig proxy".to_string(),
        ));
    }
    Ok(context)
}

/// Resolves the single [`StorageBackend`] — from the builder or the shared
/// context, never both — and asks it for the per-tenant store set.
async fn resolve_storage(
    supplied: Option<Arc<dyn StorageBackend>>,
    context: &SdkContext,
    identity_public_key: &PublicKey,
    config: &Config,
) -> Result<Arc<ResolvedStores>, SdkError> {
    let storage_backend: Arc<dyn StorageBackend> = match (supplied, context.storage_backend.clone())
    {
        (Some(storage), None) => storage,
        (None, Some(backend)) => backend,
        (Some(_), Some(_)) => {
            return Err(SdkError::Generic(
                "storage is configured on both the SdkBuilder and the shared SdkContext"
                    .to_string(),
            ));
        }
        (None, None) => return Err(SdkError::Generic("No storage configured".to_string())),
    };
    storage_backend
        .create_stores(config.network, identity_public_key.serialize().to_vec())
        .await
}

/// Per-backend cap on a retrying call when other backends can take over.
const FALLBACK_BACKEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Resolves the chain service: caller-supplied override → REST backends →
/// network default (mempool.space with blockstream.info as fallback on mainnet,
/// a hosted mempool instance on regtest). Signet requires an explicit override
/// or REST configuration. Every backend is wrapped in a [`ValidatingChainService`],
/// so every transaction it serves is rebound to the requested txid.
fn resolve_chain_service(
    supplied: Option<Arc<dyn BitcoinChainService>>,
    rest_configs: Vec<RestChainServiceConfig>,
    context: &SdkContext,
    network: Network,
) -> Result<Arc<dyn BitcoinChainService>, SdkError> {
    if let Some(service) = supplied {
        return Ok(Arc::new(ValidatingChainService::new(service)));
    }
    let rest_configs = if rest_configs.is_empty() {
        default_rest_chain_services(network)?
    } else {
        rest_configs
    };
    let has_fallback = rest_configs.len() > 1;
    let backends: Vec<Arc<dyn BitcoinChainService>> = rest_configs
        .into_iter()
        .map(|cfg| {
            let mut service = RestClientChainService::new(
                cfg.url,
                network,
                5,
                context.http_client.clone(),
                cfg.credentials
                    .map(|c| BasicAuth::new(c.username, c.password)),
                cfg.api_type,
            );
            if has_fallback {
                service = service.with_total_timeout(FALLBACK_BACKEND_TIMEOUT);
            }
            Arc::new(ValidatingChainService::new(Arc::new(service))) as Arc<dyn BitcoinChainService>
        })
        .collect();
    if let [backend] = backends.as_slice() {
        return Ok(backend.clone());
    }
    Ok(Arc::new(FallbackChainService::new(backends)))
}

fn default_rest_chain_services(network: Network) -> Result<Vec<RestChainServiceConfig>, SdkError> {
    match network {
        Network::Mainnet => Ok(vec![
            RestChainServiceConfig {
                url: "https://mempool.space/api".to_string(),
                api_type: ChainApiType::MempoolSpace,
                credentials: None,
            },
            RestChainServiceConfig {
                url: "https://blockstream.info/api".to_string(),
                api_type: ChainApiType::Esplora,
                credentials: None,
            },
        ]),
        Network::Signet => Err(SdkError::InvalidInput(
            "Signet requires an explicit chain service via with_chain_service or with_rest_chain_service".to_string(),
        )),
        Network::Regtest => {
            let (username, password) = match (
                std::env::var("CHAIN_SERVICE_USERNAME"),
                std::env::var("CHAIN_SERVICE_PASSWORD"),
            ) {
                (Ok(username), Ok(password)) => (username, password),
                _ => ("spark-sdk".to_string(), "mCMk1JqlBNtetUNy".to_string()),
            };
            Ok(vec![RestChainServiceConfig {
                url: "https://regtest-mempool.us-west-2.sparkinfra.net/api".to_string(),
                api_type: ChainApiType::MempoolSpace,
                credentials: Some(Credentials { username, password }),
            }])
        }
    }
}

/// Builds the full [`SparkWalletConfig`] with user-agent and SDK-level
/// optimization overrides applied. `background_services_enabled` gates the
/// auto-optimization flags so server-mode SDKs don't run background loops.
fn finalize_spark_wallet_config(
    config: &Config,
    user_agent: &str,
    background_services_enabled: bool,
    remote_signer: bool,
) -> Result<SparkWalletConfig, SdkError> {
    let mut spark_wallet_config = if let Some(env_config) = &config.spark_config {
        SdkBuilder::build_spark_wallet_config(config.network.into(), env_config)?
    } else {
        SparkWalletConfig::default_config(config.network.into())
    };
    spark_wallet_config.operator_pool = spark_wallet_config
        .operator_pool
        .with_user_agent(Some(user_agent.to_string()));
    spark_wallet_config.service_provider_config.user_agent = Some(user_agent.to_string());
    spark_wallet_config.leaf_auto_optimize_enabled =
        background_services_enabled && config.leaf_optimization_config.auto_enabled;
    spark_wallet_config.leaf_optimization_options.multiplicity =
        config.leaf_optimization_config.multiplicity;

    let token_opt = &config.token_optimization_config;
    let token_options = &mut spark_wallet_config.token_outputs_optimization_options;
    token_options.target_output_count = token_opt.target_output_count;
    token_options.min_outputs_threshold = token_opt.min_outputs_threshold;
    // Only override when disabled; enabled keeps the network default interval.
    if !token_opt.auto_enabled || !background_services_enabled {
        token_options.auto_optimize_interval = None;
    }
    spark_wallet_config.max_concurrent_claims = config.max_concurrent_claims;
    // A remote signer may bill each of a ladder's signatures, up to 24 per leaf
    // claimed, and Turnkey cannot take part in the cooperative recovery a leaf
    // needs after the watchtower exits it through a direct node ladder rung.
    spark_wallet_config.fee_ladder_enabled =
        match (config.watchtower_fee_ladder_enabled, remote_signer) {
            (Some(true), true) => {
                return Err(SdkError::InvalidInput(
                    "watchtower_fee_ladder_enabled is not supported with a remote signer"
                        .to_string(),
                ));
            }
            (_, true) => false,
            (enabled, false) => enabled.unwrap_or(true),
        };
    Ok(spark_wallet_config)
}

/// Wraps the resolved session store (or an in-memory default) in the in-memory
/// caching layer. Tokens are stored as-is: the SDK applies no encryption (see
/// [`SdkBuilder::with_session_store`] to layer your own).
///
/// A token a server later rejects (a stale cached one, or one a prior SDK
/// version wrote in a format this version does not recognize) self-heals: the
/// request layer renews the session with its refresh token or re-authenticates.
fn wrap_session_store(session_store: Option<Arc<dyn SessionStore>>) -> Arc<dyn SessionStore> {
    let inner = session_store.unwrap_or_else(|| Arc::new(InMemorySessionStore::default()));
    Arc::new(crate::session_store::CachingSessionStore::new(inner))
}

impl SdkBuilder {
    /// Attaches `token` as the partner token on every SSP and operator
    /// request, in place of the one fetched with the API key on mainnet. For
    /// testing fee attribution against a partner configured on another
    /// network.
    #[must_use]
    pub fn with_partner_jwt(mut self, token: String) -> Self {
        self.partner_jwt = Some(token);
        self
    }
}

/// A fixed partner token, set with [`SdkBuilder::with_partner_jwt`].
struct StaticPartnerJwt(String);

#[macros::async_trait]
impl spark_wallet::HeaderProvider for StaticPartnerJwt {
    async fn headers(
        &self,
    ) -> Result<std::collections::HashMap<String, String>, spark_wallet::HeaderProviderError> {
        Ok(std::collections::HashMap::from([(
            "x-partner-jwt".to_string(),
            self.0.clone(),
        )]))
    }
}

/// Builds the [`SparkWallet`] from the assembled config, signers and stores.
async fn build_spark_wallet(params: BuildSparkWalletParams) -> Result<Arc<SparkWallet>, SdkError> {
    let mut wallet_builder = spark_wallet::WalletBuilder::new(params.config, params.spark_signer)
        .with_session_store(params.session_store);
    if let Some(receiver) = params.shutdown_receiver {
        wallet_builder = wallet_builder.with_cancellation_token(receiver);
    }
    if let Some(provider) = params.partner_header_provider {
        wallet_builder = wallet_builder
            .with_so_extra_header_provider(Arc::clone(&provider))
            .with_ssp_extra_header_provider(provider);
    }
    if let Some(observer) = params.payment_observer {
        let observer: Arc<dyn spark_wallet::TransferObserver> =
            Arc::new(SparkTransferObserver::new(observer));
        wallet_builder = wallet_builder.with_transfer_observer(observer);
    }
    if let Some(tree_store) = params.tree_store {
        wallet_builder = wallet_builder.with_tree_store(tree_store);
    }
    if let Some(token_output_store) = params.token_output_store {
        wallet_builder = wallet_builder.with_token_output_store(token_output_store);
    }
    wallet_builder = wallet_builder.with_ssp_http_client(params.context.http_client.clone());
    wallet_builder =
        wallet_builder.with_connection_manager(params.context.connection_manager.clone());
    Ok(Arc::new(wallet_builder.build().await?))
}

/// Resolves the LNURL server client: explicit override → built from
/// `config.lnurl_domain` → none.
fn resolve_lnurl_server_client(
    explicit: Option<Arc<dyn LnurlServerClient>>,
    config: &Config,
    context: &SdkContext,
    spark_wallet: &Arc<SparkWallet>,
) -> Option<Arc<dyn LnurlServerClient>> {
    if let Some(client) = explicit {
        return Some(client);
    }
    config.lnurl_domain.as_ref().map(|domain| {
        Arc::new(DefaultLnurlServerClient::new(
            context.http_client.clone(),
            domain.clone(),
            config.api_key.clone(),
            Arc::clone(spark_wallet),
        )) as Arc<dyn LnurlServerClient>
    })
}

/// Wraps the base storage with the real-time-sync layer when configured and
/// background services are enabled. Otherwise returns the storage unchanged.
#[allow(clippy::too_many_arguments)]
async fn maybe_wrap_storage_with_real_time_sync(
    storage: Arc<dyn crate::persist::Storage>,
    config: &Config,
    background_services_enabled: bool,
    user_agent: String,
    rtsync_signer: Option<Arc<RTSyncSigner>>,
    shutdown_receiver: watch::Receiver<()>,
    event_emitter: Arc<EventEmitter>,
    lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
) -> Result<Arc<dyn crate::persist::Storage>, SdkError> {
    // `validate_signer_capabilities` rejects real-time sync without an
    // ECIES-capable signer, so `rtsync_signer` is present whenever the URL is
    // set; a missing signer can't be reached and falls through to the no-op arm.
    match (&config.real_time_sync_server_url, rtsync_signer) {
        (Some(server_url), Some(signer)) if background_services_enabled => {
            init_and_start_real_time_sync(RealTimeSyncParams {
                server_url: server_url.clone(),
                api_key: config.api_key.clone(),
                user_agent,
                proxy: config.proxy.as_ref().map(platform_utils::ProxyConfig::from),
                signer,
                storage,
                shutdown_receiver,
                event_emitter,
                lnurl_server_client,
            })
            .await
        }
        _ => Ok(storage),
    }
}

/// Builds the converter used for in-SDK token conversion: Orchestra where the
/// SDK has an Orchestra quoter (mainnet), and none elsewhere.
fn build_token_converter(
    config: &Config,
    storage: &Arc<dyn crate::persist::Storage>,
    spark_wallet: &Arc<SparkWallet>,
    orchestra_quoter: Option<&Arc<crate::cross_chain::OrchestraQuoter>>,
) -> Arc<dyn TokenConverter> {
    match orchestra_quoter {
        Some(quoter) => Arc::new(OrchestraTokenConverter::new(
            Arc::clone(quoter),
            Arc::clone(storage),
            Arc::clone(spark_wallet),
            config.network,
        )),
        None => Arc::new(UnavailableTokenConverter),
    }
}

/// Builds the rewards delegator on mainnet, the only network the Rewards API
/// serves.
fn build_rewards_delegator(
    config: &Config,
    storage: &Arc<dyn crate::persist::Storage>,
    spark_wallet: &Arc<SparkWallet>,
    context: &SdkContext,
) -> Option<Arc<RewardsDelegator>> {
    matches!(config.network, Network::Mainnet).then(|| {
        Arc::new(RewardsDelegator::new(
            RewardsClient::new(
                REWARDS_MAINNET_BASE_URL.to_string(),
                Arc::clone(spark_wallet),
                context.http_client.clone(),
            ),
            Arc::clone(storage),
        ))
    })
}

/// Builds the optional [`StableBalance`] middleware, which must be registered
/// before [`TokenConversionMiddleware`] so it can see conversion child events.
async fn build_stable_balance(
    config: &Config,
    token_converter: &Arc<dyn TokenConverter>,
    spark_wallet: &Arc<SparkWallet>,
    storage: &Arc<dyn crate::persist::Storage>,
    event_emitter: &Arc<EventEmitter>,
) -> Option<Arc<StableBalance>> {
    let stable_config = config.stable_balance_config.as_ref()?;
    Some(Arc::new(
        StableBalance::new(
            stable_config.clone(),
            Arc::clone(token_converter),
            Arc::clone(spark_wallet),
            Arc::clone(storage),
            Arc::clone(event_emitter),
        )
        .await,
    ))
}

/// Builds the cross-chain context (provider registry + shared cached fiat
/// service) and the wallet-backed Orchestra service. The registry is empty
/// when `config.cross_chain_config` is unset. The service is built on mainnet
/// with background services on, and registered as a provider only when
/// cross-chain is enabled.
#[allow(clippy::too_many_arguments)]
async fn build_cross_chain_context(
    config: &Config,
    background_services_enabled: bool,
    breez_server: &Arc<BreezServer>,
    http_client: &Arc<dyn platform_utils::HttpClient>,
    spark_wallet: &Arc<SparkWallet>,
    storage: &Arc<dyn crate::persist::Storage>,
    fiat_service: Arc<dyn breez_sdk_common::fiat::FiatService>,
    event_emitter: &Arc<EventEmitter>,
    shutdown_receiver: watch::Receiver<()>,
) -> (
    crate::cross_chain::CrossChainContext,
    Option<Arc<crate::cross_chain::OrchestraService>>,
) {
    // Cache scoped to cross-chain: providers + dispatcher share one TTL window.
    let cached_fiat: Arc<dyn breez_sdk_common::fiat::FiatService> =
        Arc::new(crate::cross_chain::CachedFiatService::new(
            fiat_service,
            crate::cross_chain::DEFAULT_FIAT_CACHE_TTL,
        ));
    let mut providers = crate::cross_chain::CrossChainContext::new(Arc::clone(&cached_fiat));

    // Orchestra is mainnet-only. Its base URL and API key are fetched from
    // Breez server (so the key can be rotated and revoked without an SDK
    // release) lazily on first use, not at connect: see
    // `BreezServerOrchestraConfigResolver`. There is no bundled fallback key.
    if !matches!(config.network, Network::Mainnet) {
        return (providers, None);
    }
    // The quoter makes no call until used, so every mainnet SDK gets one for
    // bridging, including in server mode.
    let config_resolver = Arc::new(crate::cross_chain::BreezServerOrchestraConfigResolver::new(
        Arc::clone(breez_server),
    ));
    let quoter = Arc::new(crate::cross_chain::OrchestraQuoter::new(
        config_resolver,
        config.api_key.as_deref().and_then(crate::sdk::partner_id),
        Arc::clone(&cached_fiat),
        Arc::clone(http_client),
    ));
    providers.set_orchestra_quoter(Arc::clone(&quoter));
    // The wallet-backed service needs background services for its monitor to
    // finish the receives it opens.
    if !background_services_enabled {
        return (providers, None);
    }
    let orchestra = Arc::new(
        crate::cross_chain::OrchestraService::new(
            quoter,
            Arc::clone(spark_wallet),
            Arc::clone(storage),
            Arc::clone(event_emitter),
            shutdown_receiver,
            config.cross_chain_config.is_some(),
        )
        .await,
    );
    if config.cross_chain_config.is_some() {
        providers.insert(
            crate::cross_chain::CrossChainProvider::Orchestra,
            Arc::clone(&orchestra) as Arc<dyn crate::cross_chain::CrossChainService>,
        );
    }

    (providers, Some(orchestra))
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests;
