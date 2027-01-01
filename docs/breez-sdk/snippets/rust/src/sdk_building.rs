use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use breez_sdk_spark::*;
use log::info;

pub(crate) async fn init_sdk_advanced() -> Result<BreezSdk> {
    // ANCHOR: init-sdk-advanced
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>".to_string();
    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };

    // Create the default config
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // Build the SDK using the config, seed and default storage
    let builder = SdkBuilder::new(config, seed).with_default_storage("./.data".to_string());
    // You can also pass your custom implementations:
    // let builder = builder.with_storage_backend(custom_storage(<your storage implementation>))
    // let builder = builder.with_chain_service(<your chain service implementation>)
    // let builder = builder.with_rest_client(<your rest client implementation>)
    // let builder = builder.with_account_number(<account number>)
    // let builder = builder.with_payment_observer(<your payment observer implementation>);
    let sdk = builder.build().await?;

    // ANCHOR_END: init-sdk-advanced
    Ok(sdk)
}

pub(crate) fn with_rest_chain_service(builder: SdkBuilder) -> SdkBuilder {
    // ANCHOR: with-rest-chain-service
    let url = "<your REST chain service URL>".to_string();
    let chain_api_type = ChainApiType::MempoolSpace;
    let optional_credentials = Credentials {
        username: "<username>".to_string(),
        password: "<password>".to_string(),
    };
    builder.with_rest_chain_service(url, chain_api_type, Some(optional_credentials))
    // ANCHOR_END: with-rest-chain-service
}

pub(crate) fn with_account_number(builder: SdkBuilder) -> SdkBuilder {
    // ANCHOR: with-account-number
    let account_number = 21;
    builder.with_account_number(account_number)
    // ANCHOR_END: with-account-number
}

// ANCHOR: with-payment-observer
pub(crate) struct ExamplePaymentObserver {}

#[async_trait]
impl PaymentObserver for ExamplePaymentObserver {
    async fn before_send(
        &self,
        payments: Vec<ProvisionalPayment>,
    ) -> Result<(), PaymentObserverError> {
        for payment in payments {
            info!(
                "About to send payment: {:?} of amount {:?}",
                payment.payment_id, payment.amount
            );
        }
        Ok(())
    }

    async fn after_send(&self, updates: Vec<PaymentIdUpdate>) -> Result<(), PaymentObserverError> {
        for update in updates {
            info!(
                "Token tx broadcast: {} -> {}",
                update.provisional_payment_id, update.final_payment_id
            );
        }
        Ok(())
    }
}

pub(crate) fn with_payment_observer(builder: SdkBuilder) -> SdkBuilder {
    let observer = ExamplePaymentObserver {};
    builder.with_payment_observer(Arc::new(observer))
}
// ANCHOR_END: with-payment-observer

// ANCHOR: with-session-store
pub(crate) struct EncryptingSessionStore {
    inner: Arc<dyn SessionStore>,
}

#[async_trait]
impl SessionStore for EncryptingSessionStore {
    async fn get_session(
        &self,
        service_identity_key: PublicKey,
    ) -> Result<Session, SessionStoreError> {
        let session = self.inner.get_session(service_identity_key).await?;
        // Decrypt session.token and session.refresh_token here before returning it.
        Ok(session)
    }

    async fn set_session(
        &self,
        service_identity_key: PublicKey,
        session: Session,
    ) -> Result<(), SessionStoreError> {
        // Encrypt session.token and session.refresh_token here before persisting it.
        self.inner.set_session(service_identity_key, session).await
    }
}

// `identity` is the wallet identity public key bytes, used to scope the store.
pub(crate) async fn with_session_store(
    config: Config,
    seed: Seed,
    identity: Vec<u8>,
) -> Result<SdkBuilder> {
    // Reuse one storage backend for both the SDK storage and the session store.
    let backend = default_storage("./.data".to_string());

    // Get the session store the backend provides, then wrap it to add encryption.
    let inner = default_session_store(backend.clone(), config.network, identity).await?;
    let session_store = Arc::new(EncryptingSessionStore { inner });

    Ok(SdkBuilder::new(config, seed)
        .with_storage_backend(backend)
        .with_session_store(session_store))
}
// ANCHOR_END: with-session-store

pub(crate) async fn init_sdk_postgres() -> Result<BreezSdk> {
    // ANCHOR: init-sdk-postgres
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>".to_string();
    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };

    // Create the default config
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // Configure PostgreSQL backend
    // Connection string format: "host=localhost user=postgres password=secret dbname=spark"
    // Or URI format: "postgres://user:password@host:port/dbname?sslmode=require"
    // TLS: "sslmode=require" encrypts and verifies the server certificate
    let mut postgres_config =
        default_postgres_storage_config("host=localhost user=postgres dbname=spark".to_string());
    // Optionally pool settings can be adjusted. Some examples:
    postgres_config.max_pool_size = 8; // Max connections in pool
    postgres_config.wait_timeout_secs = Some(30); // Timeout waiting for connection

    // If your service owns SDK-compatible schema migrations:
    postgres_config.run_migration = false;

    // Build the SDK with the PostgreSQL storage backend (storage, tree store,
    // and token store). Per-tenant scoping (rows isolated by seed identity) is
    // applied automatically.
    let sdk = SdkBuilder::new(config, seed)
        .with_storage_backend(postgres_storage(postgres_config)?)
        .build()
        .await?;
    // ANCHOR_END: init-sdk-postgres

    Ok(sdk)
}

pub(crate) async fn init_sdk_mysql() -> Result<BreezSdk> {
    // ANCHOR: init-sdk-mysql
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>".to_string();
    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };

    // Create the default config
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // Configure MySQL backend (MySQL 8.0+).
    // Connection string format (URL only):
    //   "mysql://user:password@host:3306/dbname?ssl-mode=required"
    // TLS: "ssl-mode=required" encrypts and verifies the server certificate
    let mut mysql_config =
        default_mysql_storage_config("mysql://user:password@localhost:3306/spark".to_string());
    // Optionally pool settings can be adjusted. Some examples:
    mysql_config.max_pool_size = 8; // Max connections in pool
    mysql_config.recycle_timeout_secs = Some(60); // Recycle idle connections after this many seconds

    // Provide a custom CA certificate when the server uses a private CA:
    // mysql_config.root_ca_pem = Some("-----BEGIN CERTIFICATE-----\n...".to_string());

    // Build the SDK with the MySQL storage backend (storage, tree store, and
    // token store). Per-tenant scoping (rows isolated by seed identity) is
    // applied automatically.
    let sdk = SdkBuilder::new(config, seed)
        .with_storage_backend(mysql_storage(mysql_config)?)
        .build()
        .await?;
    // ANCHOR_END: init-sdk-mysql

    Ok(sdk)
}

pub(crate) async fn init_sdk_server() -> Result<BreezSdk> {
    // ANCHOR: init-sdk-server
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>".to_string();
    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };

    // Build a server-mode config: same as default_config(network) with
    // background_tasks_enabled = false. No periodic sync, no real-time sync
    // client, no leaf/token optimizer, no flashnet refunder, no lightning-
    // address recovery, no spark private-mode init.
    let mut config = default_server_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // At startup, create one shared SDK context. It holds the PostgreSQL (or
    // MySQL) pool that every wallet's SDK uses, the SSP HTTP client and the
    // gRPC channels to the Spark operators. See the "Customizing the SDK" page
    // for the other shared resources, such as a REST chain service.
    let postgres_config =
        default_postgres_storage_config("host=localhost user=postgres dbname=spark".to_string());
    let sdk_context = new_shared_sdk_context(SdkContextConfig {
        api_key: config.api_key.clone(),
        storage: Some(postgres_storage(postgres_config)?),
        ..SdkContextConfig::new(config.network)
    })
    .await?;

    // Per request, build the SDK from the shared context. The storage comes
    // from the context, so do not set one on the builder.
    let sdk = SdkBuilder::new(config, seed)
        .with_shared_context(sdk_context)
        .build()
        .await?;
    // ANCHOR_END: init-sdk-server

    Ok(sdk)
}

pub(crate) async fn init_sdk_treasury() -> Result<BreezSdk> {
    // ANCHOR: init-sdk-treasury
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>".to_string();
    let seed = Seed::Mnemonic {
        mnemonic,
        passphrase: None,
    };

    // A treasury wallet is an ordinary long-lived SDK instance, so start from
    // default_config and keep background tasks on.
    let mut config = default_config(Network::Mainnet);
    config.api_key = Some("<breez api key>".to_string());

    // Keeps user data in step across devices that each hold their own
    // storage, which a server-side wallet has no use for.
    config.real_time_sync_server_url = None;

    // Stays connected, and syncs cost more with more leaves, so it can
    // afford a longer interval.
    config.sync_interval_secs = 300;

    // Optional: on a treasury that pays often and holds many leaves, collecting
    // unilateral exit data behind every operation adds up. Turn it off and
    // sync on a cadence of your own instead: a sync collects regardless of
    // this flag.
    config.exit_chain_auto_fetch_enabled = false;

    let sdk = SdkBuilder::new(config, seed)
        .with_default_storage("./.data".to_string())
        .build()
        .await?;
    // ANCHOR_END: init-sdk-treasury

    Ok(sdk)
}

pub(crate) async fn server_mode_request_handler(sdk: &BreezSdk) -> Result<String> {
    // ANCHOR: server-mode-request-handler
    // User-facing request handler: do not call sync_wallet here. Operations
    // that read from local storage (get_info, list_payments, etc.) do not
    // need a defensive sync. Call sync_wallet only from webhook handlers or
    // reconciliation jobs that need to observe an external state change.
    let response = sdk
        .receive_payment(ReceivePaymentRequest {
            payment_method: ReceivePaymentMethod::Bolt11Invoice {
                description: Bolt11InvoiceDescription::Memo {
                    memo: "<invoice description>".to_string(),
                },
                amount_sats: Some(5_000),
                expiry_secs: Some(3600),
                payment_hash: None,
                receiver_identity_public_key: None,
                preimage: None,
                fee_policy: None,
            },
        })
        .await?;

    // Always disconnect at the end of the request lifecycle to flush
    // outstanding storage writes. See [Disconnecting](initializing.md).
    sdk.disconnect().await?;
    // ANCHOR_END: server-mode-request-handler
    Ok(response.payment_request)
}

pub(crate) async fn server_mode_provisioning(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: server-mode-provisioning
    // One-time setup when a wallet is first registered. The client-mode SDK
    // would normally apply the private-mode preset itself on first startup;
    // server-mode SDKs do not, so opt in once here via update_user_settings.
    sdk.update_user_settings(UpdateUserSettingsRequest {
        spark_private_mode_enabled: Some(true),
        stable_balance_active_label: None,
        spark_master_identity_public_key: None,
    })
    .await?;

    sdk.disconnect().await?;
    // ANCHOR_END: server-mode-provisioning
    Ok(())
}

pub(crate) async fn refund_pending_conversions(sdk: &BreezSdk) -> Result<()> {
    // ANCHOR: refund-pending-conversions
    // The flashnet conversion refunder doesn't run in the background in server
    // mode. Call this from your own scheduler (e.g. once per minute) to issue
    // pending refunds for failed conversions.
    sdk.refund_pending_conversions().await?;
    // ANCHOR_END: refund-pending-conversions
    Ok(())
}
