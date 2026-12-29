use platform_utils::tokio;
use std::sync::Arc;
use tokio::sync::{OnceCell, watch};
use tracing::{debug, error, info};

use crate::{
    Network, error::SdkError, persist::ObjectCacheRepository, sync::FullPaymentSyncThrottle,
};

use super::{BreezSdk, BreezSdkParams, helpers::validate_breez_api_key};

impl BreezSdk {
    /// Creates a new instance of the `BreezSdk`
    pub(crate) async fn init_and_start(params: BreezSdkParams) -> Result<Self, SdkError> {
        // Test networks allow running custom deployments without a Breez API key.
        if matches!(params.config.network, Network::Mainnet) {
            match &params.config.api_key {
                Some(api_key) => validate_breez_api_key(api_key)?,
                None => return Err(SdkError::Generic("Missing Breez API key".to_string())),
            }
        }
        let (initial_synced_sender, initial_synced_watcher) = watch::channel(false);

        let full_payment_sync_throttle = params
            .runtime
            .starts_background_services()
            .then(Arc::<FullPaymentSyncThrottle>::default);

        let sdk = Self {
            instance_id: params.instance_id,
            config: params.config,
            spark_wallet: params.spark_wallet,
            storage: params.storage,
            chain_service: params.chain_service,
            fiat_service: params.fiat_service,
            lnurl_client: params.lnurl_client,
            lnurl_server_client: params.lnurl_server_client,
            lnurl_auth_signer: params.lnurl_auth_signer,
            event_emitter: params.event_emitter,
            shutdown_sender: params.shutdown_sender.clone(),
            exit_chain_trigger: super::exit_chain_downloader::ExitChainTrigger::new(),
            runtime: params.runtime,
            sync_coordinator: params.sync_coordinator,
            claim_guards: super::deposits::ClaimGuards::default(),
            initial_synced_watcher,
            last_sync_error: Arc::default(),
            full_payment_sync_throttle,
            input_parser: params.input_parser,
            spark_private_mode_initialized: Arc::new(OnceCell::new()),
            token_converter: params.token_converter,
            rewards_delegator: params.rewards_delegator,
            stable_balance: params.stable_balance,
            buy_bitcoin_provider: params.buy_bitcoin_provider,
            cross_chain_context: params.cross_chain_context,
            orchestra: params.orchestra,
            lightning_sender: params.lightning_sender,
            _shutdown_handle: Some(Arc::new(super::ShutdownHandle::new(params.shutdown_sender))),
        };

        if let Err(e) = sdk.clear_lightning_address_on_other_domain().await {
            error!("Failed to check the domain of the cached lightning address: {e:?}");
        }
        sdk.start(initial_synced_sender).await;
        Ok(sdk)
    }

    /// Starts the SDK runtime services selected during construction.
    pub(super) async fn start(&self, initial_synced_sender: watch::Sender<bool>) {
        self.runtime
            .start_sdk_services(self, initial_synced_sender)
            .await;
    }

    pub(crate) fn spawn_spark_private_mode_initialization(&self) {
        let sdk = self.background_clone();
        platform_utils::spawn(async move {
            if let Err(e) = sdk.maybe_ensure_spark_private_mode_initialized().await {
                error!("Failed to initialize spark private mode: {e:?}");
            }
        });
    }

    /// Refreshes the user's lightning address on the server on startup.
    pub(crate) fn try_recover_lightning_address(&self) {
        let sdk = self.background_clone();
        platform_utils::spawn(async move {
            if sdk.config.lnurl_domain.is_none() {
                return;
            }

            match sdk.recover_lightning_address().await {
                Ok(None) => info!("no lightning address to recover on startup"),
                Ok(Some(value)) => {
                    info!("recovered lightning address on startup");
                    debug!(
                        "address: {}, lnurl url: {}, lnurl bech32: {}",
                        value.lightning_address, value.lnurl.url, value.lnurl.bech32
                    );
                }
                Err(e) => error!("Failed to recover lightning address on startup: {e:?}"),
            }
        });
    }

    pub(super) async fn maybe_ensure_spark_private_mode_initialized(&self) -> Result<(), SdkError> {
        self.runtime
            .maybe_ensure_spark_private_mode_initialized(self)
            .await
    }

    pub(super) async fn ensure_spark_private_mode_initialized_inner(&self) -> Result<(), SdkError> {
        self.spark_private_mode_initialized
            .get_or_try_init(|| async {
                // Check if already initialized in storage
                let object_repository = ObjectCacheRepository::new(self.storage.clone());
                let is_initialized = object_repository
                    .fetch_spark_private_mode_initialized()
                    .await?;

                if !is_initialized {
                    // Initialize if not already done
                    self.initialize_spark_private_mode().await?;
                }
                Ok::<_, SdkError>(())
            })
            .await?;
        Ok(())
    }

    async fn initialize_spark_private_mode(&self) -> Result<(), SdkError> {
        if !self.config.private_enabled_default {
            ObjectCacheRepository::new(self.storage.clone())
                .save_spark_private_mode_initialized()
                .await?;
            info!("Spark private mode initialized: no changes needed");
            return Ok(());
        }

        // Enable spark private mode
        self.update_user_settings(crate::UpdateUserSettingsRequest {
            spark_private_mode_enabled: Some(true),
            stable_balance_active_label: None,
            spark_master_identity_public_key: None,
        })
        .await?;
        ObjectCacheRepository::new(self.storage.clone())
            .save_spark_private_mode_initialized()
            .await?;
        info!("Spark private mode initialized: enabled");
        Ok(())
    }
}
