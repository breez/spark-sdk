use std::sync::Arc;

use breez_sdk_common::sync::{BreezSyncerClient, SigningClient, SyncProcessor, SyncService};
use tracing::debug;
use uuid::Uuid;

use crate::{
    EventEmitter,
    error::SdkError,
    lnurl::LnurlServerClient,
    persist::{Storage, StorageError},
    realtime_sync::{SyncedRecordHandler, SyncedStorage},
    sdk::BREEZ_SYNC_SERVICE_URL,
    sync_storage::SyncStorageWrapper,
};

const SYNC_SERVER_URL_CACHE_KEY: &str = "sync_server_url";

pub struct RealTimeSyncParams {
    pub server_url: String,
    pub api_key: Option<String>,
    pub user_agent: String,
    pub proxy: Option<platform_utils::ProxyConfig>,
    pub signer: Arc<dyn breez_sdk_common::sync::SyncSigner>,
    pub storage: Arc<dyn Storage>,
    pub shutdown_receiver: tokio::sync::watch::Receiver<()>,
    pub event_emitter: Arc<EventEmitter>,
    pub lnurl_server_client: Option<Arc<dyn LnurlServerClient>>,
}

/// Whether `server_url` differs from the one last synced with. Nothing stored
/// counts as the Breez server.
async fn sync_server_changed(
    storage: &Arc<dyn Storage>,
    server_url: &str,
) -> Result<bool, StorageError> {
    let last_url = storage
        .get_cached_item(SYNC_SERVER_URL_CACHE_KEY.to_string())
        .await?;
    Ok(last_url.as_deref().unwrap_or(BREEZ_SYNC_SERVICE_URL) != server_url)
}

async fn remember_sync_server(
    storage: &Arc<dyn Storage>,
    server_url: String,
) -> Result<(), StorageError> {
    let last_url = storage
        .get_cached_item(SYNC_SERVER_URL_CACHE_KEY.to_string())
        .await?;
    if last_url.as_ref() != Some(&server_url) {
        storage
            .set_cached_item(SYNC_SERVER_URL_CACHE_KEY.to_string(), server_url)
            .await?;
    }
    Ok(())
}

pub async fn init_and_start_real_time_sync(
    params: RealTimeSyncParams,
) -> Result<Arc<dyn Storage>, SdkError> {
    debug!("Real-time sync is enabled.");
    let sync_storage: Arc<dyn breez_sdk_common::sync::storage::SyncStorage> =
        Arc::new(SyncStorageWrapper::new(Arc::clone(&params.storage)));
    let sync_service = Arc::new(SyncService::new(Arc::clone(&sync_storage)));
    let synced_storage = Arc::new(SyncedStorage::new(
        Arc::clone(&params.storage),
        Arc::clone(&sync_service),
    ));

    synced_storage.initial_setup();
    let storage: Arc<dyn Storage> = synced_storage;

    // The handler writes to the raw inner storage so applied records are not
    // echoed back into the outgoing sync queue.
    let record_handler = Arc::new(SyncedRecordHandler::new(
        Arc::clone(&params.storage),
        params.event_emitter,
        params.lnurl_server_client,
    ));
    let sync_client: Arc<dyn breez_sdk_common::sync::SyncerClient> = Arc::new(
        BreezSyncerClient::new(
            &params.server_url,
            params.api_key.as_deref(),
            &params.user_agent,
            params.proxy.as_ref(),
        )
        .map_err(|e| SdkError::Generic(e.to_string()))?,
    );

    let signing_client = SigningClient::new(
        Arc::clone(&sync_client),
        Arc::clone(&params.signer),
        Uuid::now_v7().to_string(),
    );

    let sync_processor = Arc::new(SyncProcessor::new(
        signing_client.clone(),
        sync_service.get_sync_trigger(),
        record_handler,
        Arc::clone(&sync_storage),
    ));

    let server_changed = sync_server_changed(&params.storage, &params.server_url).await?;
    sync_processor.prepare(server_changed).await.map_err(|e| {
        SdkError::Generic(format!("Failed to prepare real-time sync processor: {e}"))
    })?;
    // Written only once the reset is done, so that a crash before repeats it.
    remember_sync_server(&params.storage, params.server_url).await?;
    sync_processor.start(params.shutdown_receiver);
    Ok(storage)
}

#[cfg(test)]
#[cfg(feature = "sqlite")]
mod tests;
