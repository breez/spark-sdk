// The spawn and reqwest rules in the root clippy.toml guard shipped code, not tests.
#![cfg_attr(test, allow(clippy::disallowed_methods))]
// The lints clippy.toml cannot relax in tests: test doubles leave unused methods
// unimplemented and match arms unreachable.
#![cfg_attr(
    test,
    allow(
        clippy::string_slice,
        clippy::unimplemented,
        clippy::unreachable,
        reason = "a panic in a test is a failed assertion"
    )
)]

#[cfg(feature = "uniffi")]
pub mod bindings;
mod chain;
mod common;
mod cross_chain;
mod error;
mod events;
mod issuer;
mod jwt_header_provider;
mod lnurl;
mod logger;
mod models;
#[cfg(feature = "passkey")]
pub mod passkey;
mod persist;
mod realtime_sync;
mod rewards;
mod sdk;
mod sdk_builder;
mod sdk_context;
mod session_store;
pub mod signer;
mod stable_balance;
mod sync;
pub mod token_conversion;
#[cfg(feature = "turnkey")]
pub mod turnkey;
mod utils;

pub use chain::{
    BitcoinChainService, ChainServiceError, NewRestChainServiceRequest, Outspend, RecommendedFees,
    TxStatus, Utxo, new_rest_chain_service,
    rest_client::{ChainApiType, RestClientChainService},
};
pub use common::rest::{RestClient, RestResponse};
pub use common::{fiat::*, models::*, sync_storage};
pub use cross_chain::{
    CrossChainAcceptedAsset, CrossChainFeeMode, CrossChainProvider, CrossChainProviderContext,
    CrossChainReceiveInfo, CrossChainRouteFilter, CrossChainRouteLimits, CrossChainRoutePair,
    DeliveryMethod, SparkAsset,
};
pub use error::{
    CooperativeRecoveryError, DepositClaimError, SdkError, SignerError, TokenAllowanceErrorReason,
};
pub use events::{
    AutoOptimizationEvent, EventEmitter, EventListener, SdkEvent, StableBalanceConversionKind,
};
pub use issuer::*;
pub use logger::{DEFAULT_FILTER, event_instance_id, record_instance_id, sdk_log_filter};
pub use models::*;
pub use persist::{
    ChainTransaction, ConversionFilter, LeafRecovery, PaymentMetadata, SetLnurlMetadataItem,
    Storage, StorageError, StorageListPaymentsRequest, StoragePaymentDetailsFilter,
    StoredCrossChainSwap, StoredWatchtowerExitOutput, UpdateDepositPayload, UpdateLeafRecovery,
    UpdateWatchedAddressPayload, WatchedDepositAddress, WatchtowerExitRecovery,
    backend::{
        PrebuiltBackend, ResolvedStores, StorageBackend, custom_storage, default_session_store,
    },
    path::default_storage_path,
};
pub use sdk::{
    BreezSdk, BridgeAmountSide, BridgeRoutePair, BridgeRoutePairSide, BridgeStatus, BridgingClient,
    BridgingConfig, CreateBridgeRequest, CreateBridgeResponse, GetBridgeRoutesRequest,
    GetBridgeRoutesResponse, GetBridgeStatusRequest, GetBridgeStatusResponse,
    GetSparkStatusRequest, SellUsdcRequest, SellUsdcResponse, default_bridging_config,
    default_config, default_server_config, get_spark_status, init_logging, new_bridging_client,
    parse_spark_config,
};
pub use sdk_builder::SdkBuilder;
pub use sdk_context::{SdkContext, SdkContextConfig, new_shared_sdk_context};
pub use session_store::{Session, SessionStore, SessionStoreAdapter, SessionStoreError};
pub use spark_wallet::{
    CombinedHeaderProvider, HeaderProvider, HeaderProviderError, PublicKey, account_master_key,
    identity_master_key, identity_public_key,
};

#[cfg(any(feature = "postgres", feature = "db-storage-api"))]
pub use persist::{
    backend::postgres_storage,
    postgres::{PoolQueueMode, PostgresStorageConfig, default_postgres_storage_config},
};

#[cfg(any(feature = "mysql", feature = "db-storage-api"))]
pub use persist::{
    backend::mysql_storage,
    mysql::{MysqlForeignKeyMode, MysqlStorageConfig, default_mysql_storage_config},
};

#[cfg(feature = "sqlite")]
pub use {
    persist::{backend::default_storage, sqlite::SqliteStorage},
    sdk::{connect, connect_with_signer, connect_with_signing_only_signer},
};

pub use sdk::{ExternalSigners, SigningOnlyExternalSigners, default_external_signers};

#[cfg(feature = "test-utils")]
pub use persist::tests as storage_tests;

#[cfg(feature = "test-utils")]
pub use spark_wallet::tree_store_tests;

#[cfg(feature = "test-utils")]
pub use spark_wallet::token_store_tests;

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

pub(crate) fn default_user_agent() -> String {
    format!(
        "{}/{}",
        env!("CARGO_PKG_NAME"),
        spark_wallet::GIT_VERSION.unwrap_or(env!("CARGO_PKG_VERSION")),
    )
}
