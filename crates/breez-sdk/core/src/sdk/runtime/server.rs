use std::sync::Arc;

use tokio::sync::watch;
use tracing::error;

use crate::{
    EventEmitter, GetInfoRequest, GetInfoResponse, Storage, error::SdkError,
    persist::ObjectCacheRepository,
};

use super::{RuntimeEvent, RuntimeProfile};
use crate::sdk::{BreezSdk, SyncType};
use crate::utils::payments::get_payment_and_emit_event;

pub(super) struct ServerRuntime;

#[macros::async_trait]
impl RuntimeProfile for ServerRuntime {
    fn starts_background_services(&self) -> bool {
        false
    }

    async fn start_sdk_services(&self, sdk: &BreezSdk, initial_synced_sender: watch::Sender<bool>) {
        if let Err(e) = initial_synced_sender.send(true) {
            error!("Failed to set initial synced signal in server mode: {e:?}");
        }

        sdk.event_emitter
            .add_runtime_event_handler(Box::new(ServerRuntimeEventHandler {
                storage: sdk.storage.clone(),
            }))
            .await;
    }

    async fn run_user_sync(
        &self,
        sdk: &BreezSdk,
        sync_type: SyncType,
        force: bool,
    ) -> Result<(), SdkError> {
        sdk.sync_wallet_internal(sync_type, force).await?;
        if let Some(rewards_delegator) = &sdk.rewards_delegator
            && rewards_delegator.should_delegate()
        {
            rewards_delegator.delegate().await;
        }
        Ok(())
    }

    async fn collect_exit_chains(&self, sdk: &BreezSdk) -> Result<(), SdkError> {
        // No collector runs here, so the sync is the one that does the work.
        sdk.spark_wallet.fetch_missing_exit_chains().await?;
        Ok(())
    }

    async fn get_info(
        &self,
        sdk: &BreezSdk,
        request: GetInfoRequest,
    ) -> Result<GetInfoResponse, SdkError> {
        if request.ensure_synced.unwrap_or_default() {
            return Err(SdkError::InvalidInput(
                "ensure_synced is not supported when background_tasks_enabled is false; call sync_wallet explicitly instead".to_string(),
            ));
        }

        // Before the balance, so that zero means the balance holds every claim.
        let pending_claims = sdk.spark_wallet.pending_claims();
        let (balance_sats, token_balances) = tokio::try_join!(
            sdk.spark_wallet.get_balance(),
            sdk.spark_wallet.get_token_balances(),
        )?;
        let recoverable_funds_sats = sdk.recoverable_funds_sats().await?;

        let token_balances = token_balances
            .into_iter()
            .map(|(k, v)| (k, v.into()))
            .collect();

        Ok(GetInfoResponse {
            identity_pubkey: sdk.spark_wallet.get_identity_public_key().to_string(),
            balance_sats,
            token_balances,
            recoverable_funds_sats,
            last_sync_error: sdk.last_sync_error.lock().await.clone(),
            last_synced_at: ObjectCacheRepository::new(sdk.storage.clone())
                .get_last_synced_at()
                .await?,
            pending_claims,
        })
    }

    async fn maybe_ensure_spark_private_mode_initialized(
        &self,
        _sdk: &BreezSdk,
    ) -> Result<(), SdkError> {
        Ok(())
    }
}

struct ServerRuntimeEventHandler {
    storage: Arc<dyn Storage>,
}

#[macros::async_trait]
impl crate::events::RuntimeEventHandler for ServerRuntimeEventHandler {
    async fn handle(&self, emitter: &EventEmitter, event: RuntimeEvent) {
        match event {
            RuntimeEvent::DepositClaimed {
                payment,
                should_emit_event,
            } => {
                if should_emit_event {
                    get_payment_and_emit_event(&self.storage, emitter, *payment).await;
                }
            }
            RuntimeEvent::StableBalanceConversionCompleted => {}
        }
    }
}
