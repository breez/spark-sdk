import logging
import typing
from breez_sdk_spark import (
    Bolt11InvoiceDescription,
    BreezSdk,
    Config,
    default_config,
    default_server_config,
    default_postgres_storage_config,
    default_mysql_storage_config,
    default_session_store,
    default_storage,
    postgres_storage,
    mysql_storage,
    new_shared_sdk_context,
    Network,
    PaymentIdUpdate,
    ProvisionalPayment,
    ReceivePaymentMethod,
    ReceivePaymentRequest,
    SdkBuilder,
    SdkContextConfig,
    Seed,
    Session,
    SessionStore,
    PaymentObserver,
    ChainApiType,
    Credentials,
    UpdateUserSettingsRequest,
)


async def init_sdk_advanced():
    # ANCHOR: init-sdk-advanced
    # Construct the seed using a mnemonic, entropy or passkey
    mnemonic = "<mnemonic words>"
    seed = Seed.MNEMONIC(mnemonic=mnemonic, passphrase=None)
    # Create the default config
    config = default_config(network=Network.MAINNET)
    config.api_key = "<breez api key>"
    try:
        # Build the SDK using the config, seed and default storage
        builder = SdkBuilder(config=config, seed=seed)
        await builder.with_default_storage(storage_dir="./.data")
        # You can also pass your custom implementations:
        # await builder.with_storage(<your storage implementation>)
        # await builder.with_chain_service(<your chain service implementation>)
        # await builder.with_rest_client(<your rest client implementation>)
        # await builder.with_account_number(<account number>)
        # await builder.with_payment_observer(<your payment observer implementation>)
        sdk = await builder.build()
        return sdk
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: init-sdk-advanced


async def with_rest_chain_service(builder: SdkBuilder):
    # ANCHOR: with-rest-chain-service
    url = "<your REST chain service URL>"
    chain_api_type = ChainApiType.MEMPOOL_SPACE
    optional_credentials = Credentials(
        username="<username>",
        password="<password>",
    )
    await builder.with_rest_chain_service(
        url=url,
        api_type=chain_api_type,
        credentials=optional_credentials,
    )
    # ANCHOR_END: with-rest-chain-service


async def with_account_number(builder: SdkBuilder):
    # ANCHOR: with-account-number
    account_number = 21
    await builder.with_account_number(account_number=account_number)
    # ANCHOR_END: with-account-number


# ANCHOR: with-payment-observer
class ExamplePaymentObserver(PaymentObserver):
    async def before_send(self, payments: typing.List[ProvisionalPayment]):
        for payment in payments:
            logging.debug(f"About to send payment {payment.payment_id} of amount {payment.amount}")

    async def after_send(self, updates: typing.List[PaymentIdUpdate]):
        for update in updates:
            logging.debug(
                f"Token tx broadcast: {update.provisional_payment_id} -> {update.final_payment_id}"
            )


async def with_payment_observer(builder: SdkBuilder):
    payment_observer = ExamplePaymentObserver()
    await builder.with_payment_observer(payment_observer=payment_observer)
# ANCHOR_END: with-payment-observer


# ANCHOR: with-session-store
class EncryptingSessionStore(SessionStore):
    def __init__(self, inner: SessionStore):
        self.inner = inner

    async def get_session(self, service_identity_key: str) -> Session:
        session = await self.inner.get_session(service_identity_key)
        # Decrypt session.token and session.refresh_token here before returning it.
        return session

    async def set_session(self, service_identity_key: str, session: Session) -> None:
        # Encrypt session.token and session.refresh_token here before persisting it.
        await self.inner.set_session(service_identity_key, session)


# `identity` is the wallet identity public key bytes, used to scope the store.
async def with_session_store(config: Config, seed: Seed, identity: bytes) -> SdkBuilder:
    # Reuse one storage backend for both the SDK storage and the session store.
    backend = default_storage(storage_dir="./.data")

    # Get the session store the backend provides, then wrap it to add encryption.
    inner = await default_session_store(
        backend=backend,
        network=config.network,
        identity=identity,
    )
    session_store = EncryptingSessionStore(inner)

    builder = SdkBuilder(config=config, seed=seed)
    await builder.with_storage_backend(storage=backend)
    await builder.with_session_store(session_store=session_store)
    return builder
# ANCHOR_END: with-session-store


# ANCHOR: init-sdk-postgres
async def init_sdk_postgres():
    # Construct the seed using a mnemonic, entropy or passkey
    mnemonic = "<mnemonic words>"
    seed = Seed.MNEMONIC(mnemonic=mnemonic, passphrase=None)

    # Create the default config
    config = default_config(network=Network.MAINNET)
    config.api_key = "<breez api key>"

    # Configure PostgreSQL storage
    # Connection string format: "host=localhost user=postgres password=secret dbname=spark"
    # Or URI format: "postgres://user:password@host:port/dbname?sslmode=require"
    # TLS: "sslmode=require" encrypts and verifies the server certificate
    postgres_config = default_postgres_storage_config(
        connection_string="host=localhost user=postgres dbname=spark"
    )
    # Optionally pool settings can be adjusted. Some examples:
    postgres_config.max_pool_size = 8  # Max connections in pool
    postgres_config.wait_timeout_secs = 30  # Timeout waiting for connection
    # If your service owns SDK-compatible schema migrations:
    postgres_config.run_migration = False

    try:
        # Build the SDK with the PostgreSQL storage backend (storage, tree
        # store, and token store). Per-tenant scoping (rows isolated by seed
        # identity) is applied automatically.
        builder = SdkBuilder(config=config, seed=seed)
        await builder.with_storage_backend(
            storage=postgres_storage(config=postgres_config)
        )
        sdk = await builder.build()
        return sdk
    except Exception as error:
        logging.error(error)
        raise
# ANCHOR_END: init-sdk-postgres


# ANCHOR: init-sdk-mysql
async def init_sdk_mysql():
    # Construct the seed using a mnemonic, entropy or passkey
    mnemonic = "<mnemonic words>"
    seed = Seed.MNEMONIC(mnemonic=mnemonic, passphrase=None)

    # Create the default config
    config = default_config(network=Network.MAINNET)
    config.api_key = "<breez api key>"

    # Configure MySQL backend (MySQL 8.0+).
    # Connection string format (URL only):
    #   "mysql://user:password@host:3306/dbname?ssl-mode=required"
    # TLS: "ssl-mode=required" encrypts and verifies the server certificate
    mysql_config = default_mysql_storage_config(
        connection_string="mysql://user:password@localhost:3306/spark"
    )
    # Optionally pool settings can be adjusted. Some examples:
    mysql_config.max_pool_size = 8  # Max connections in pool
    mysql_config.recycle_timeout_secs = 60  # Recycle idle connections after this many seconds
    # Provide a custom CA certificate when the server uses a private CA:
    # mysql_config.root_ca_pem = "-----BEGIN CERTIFICATE-----\n..."

    try:
        # Build the SDK with the MySQL storage backend (storage, tree store,
        # and token store). Per-tenant scoping (rows isolated by seed identity)
        # is applied automatically.
        builder = SdkBuilder(config=config, seed=seed)
        await builder.with_storage_backend(
            storage=mysql_storage(config=mysql_config)
        )
        sdk = await builder.build()
        return sdk
    except Exception as error:
        logging.error(error)
        raise
# ANCHOR_END: init-sdk-mysql


async def init_sdk_server():
    # ANCHOR: init-sdk-server
    # Construct the seed using a mnemonic, entropy or passkey
    mnemonic = "<mnemonic words>"
    seed = Seed.MNEMONIC(mnemonic=mnemonic, passphrase=None)

    # Build a server-mode config: same as default_config(network) with
    # background_tasks_enabled = False. No periodic sync, no real-time sync
    # client, no leaf/token optimizer, no flashnet refunder, no lightning-
    # address recovery, no spark private-mode init.
    config = default_server_config(network=Network.MAINNET)
    config.api_key = "<breez api key>"

    try:
        # At startup, create one shared SDK context. It holds the PostgreSQL
        # (or MySQL) pool that every wallet's SDK uses, the SSP HTTP client and
        # the gRPC channels to the Spark operators. See the "Customizing the
        # SDK" page for the other shared resources, such as a REST chain service.
        postgres_config = default_postgres_storage_config(
            connection_string="host=localhost user=postgres dbname=spark"
        )
        sdk_context = await new_shared_sdk_context(
            config=SdkContextConfig(
                network=config.network,
                api_key=config.api_key,
                storage=postgres_storage(config=postgres_config),
            )
        )

        # Per request, build the SDK from the shared context. The storage comes
        # from the context, so do not set one on the builder.
        builder = SdkBuilder(config=config, seed=seed)
        await builder.with_shared_context(context=sdk_context)
        sdk = await builder.build()
        return sdk
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: init-sdk-server


async def init_sdk_treasury():
    # ANCHOR: init-sdk-treasury
    # Construct the seed using a mnemonic, entropy or passkey
    mnemonic = "<mnemonic words>"
    seed = Seed.MNEMONIC(mnemonic=mnemonic, passphrase=None)

    # A treasury wallet is an ordinary long-lived SDK instance, so start from
    # default_config and keep background tasks on.
    config = default_config(network=Network.MAINNET)
    config.api_key = "<breez api key>"

    # Keeps user data in step across devices that each hold their own
    # storage, which a server-side wallet has no use for.
    config.real_time_sync_server_url = None

    # Stays connected, and syncs cost more with more leaves, so it can
    # afford a longer interval.
    config.sync_interval_secs = 300

    # Optional: on a treasury that pays often and holds many leaves, collecting
    # unilateral exit data behind every operation adds up. Turn it off and
    # sync on a cadence of your own instead: a sync collects regardless of
    # this flag.
    config.exit_chain_auto_fetch_enabled = False

    try:
        builder = SdkBuilder(config=config, seed=seed)
        await builder.with_default_storage(storage_dir="./.data")
        sdk = await builder.build()
        return sdk
    except Exception as error:
        logging.error(error)
        raise
    # ANCHOR_END: init-sdk-treasury


async def server_mode_request_handler(sdk: BreezSdk):
    # ANCHOR: server-mode-request-handler
    # User-facing request handler: do not call sync_wallet here. Operations
    # that read from local storage (get_info, list_payments, etc.) do not
    # need a defensive sync. Call sync_wallet only from webhook handlers or
    # reconciliation jobs that need to observe an external state change.
    payment_method = ReceivePaymentMethod.BOLT11_INVOICE(
        description=Bolt11InvoiceDescription.MEMO(memo="<invoice description>"),
        amount_sats=5_000,
        expiry_secs=3600,
        payment_hash=None,
        receiver_identity_public_key=None,
        preimage=None,
        fee_policy=None,
    )
    response = await sdk.receive_payment(
        request=ReceivePaymentRequest(payment_method=payment_method)
    )

    # Always disconnect at the end of the request lifecycle to flush
    # outstanding storage writes.
    await sdk.disconnect()
    # ANCHOR_END: server-mode-request-handler
    return response.payment_request


async def server_mode_provisioning(sdk: BreezSdk):
    # ANCHOR: server-mode-provisioning
    # One-time setup when a wallet is first registered. The client-mode SDK
    # would normally apply the private-mode preset itself on first startup;
    # server-mode SDKs do not, so opt in once here via update_user_settings.
    await sdk.update_user_settings(
        request=UpdateUserSettingsRequest(spark_private_mode_enabled=True)
    )

    await sdk.disconnect()
    # ANCHOR_END: server-mode-provisioning


async def refund_pending_conversions(sdk: BreezSdk):
    # ANCHOR: refund-pending-conversions
    # The flashnet conversion refunder doesn't run in the background in server
    # mode. Call this from your own scheduler (e.g. once per minute) to issue
    # pending refunds for failed conversions.
    await sdk.refund_pending_conversions()
    # ANCHOR_END: refund-pending-conversions
