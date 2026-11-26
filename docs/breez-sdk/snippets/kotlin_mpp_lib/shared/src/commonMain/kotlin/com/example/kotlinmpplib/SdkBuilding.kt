package com.example.kotlinmpplib

import breez_sdk_spark.*
class SdkBuilding {
    suspend fun initSdkAdvanced() {
        // ANCHOR: init-sdk-advanced
        // Construct the seed using a mnemonic, entropy or passkey
        val mnemonic = "<mnemonic words>"
        val seed = Seed.Mnemonic(mnemonic, null)

        // Create the default config
        val config = defaultConfig(Network.MAINNET)
        config.apiKey = "<breez api key>"

        try {
            // Build the SDK using the config, seed and default storage
            val builder = SdkBuilder(config, seed)
            builder.withDefaultStorage("./.data")
            // You can also pass your custom implementations:
            // builder.withStorage(<your storage implementation>)
            // builder.withChainService(<your chain service implementation>)
            // builder.withRestClient(<your rest client implementation>)
            // builder.withAccountNumber(<account number>)
            // builder.withPaymentObserver(<your payment observer implementation>)
            val sdk = builder.build()
        } catch (e: Exception) {
            // handle error
        }
        // ANCHOR_END: init-sdk-advanced
    }

    suspend fun withRestChainService(builder: SdkBuilder) { 
        // ANCHOR: with-rest-chain-service
        val url = "<your REST chain service URL>"
        val chainApiType = ChainApiType.MEMPOOL_SPACE
        val optionalCredentials = Credentials(
            username = "<username>",
            password = "<password>"
        )
        builder.withRestChainService(
            url = url,
            apiType = chainApiType,
            credentials = optionalCredentials
        )
        // ANCHOR_END: with-rest-chain-service
    }

    suspend fun withAccountNumber(builder: SdkBuilder) {
        // ANCHOR: with-account-number
        val accountNumber = 21u
        builder.withAccountNumber(accountNumber)
        // ANCHOR_END: with-account-number
    }

    // ANCHOR: with-payment-observer
    class ExamplePaymentObserver : PaymentObserver {
        override suspend fun beforeSend(payments: List<ProvisionalPayment>) {
            for (payment in payments) {
                // Log.v("PaymentObserver", "About to send payment:
                // ${payment.paymentId} of amount ${payment.amount}")
            }
        }

        override suspend fun afterSend(updates: List<PaymentIdUpdate>) {
            for (update in updates) {
                // Log.v("PaymentObserver", "Token tx broadcast:
                // ${update.provisionalPaymentId} -> ${update.finalPaymentId}")
            }
        }
    }

    suspend fun withPaymentObserver(builder: SdkBuilder) {
        val paymentObserver = ExamplePaymentObserver()
        builder.withPaymentObserver(paymentObserver)
    }
    // ANCHOR_END: with-payment-observer

    // ANCHOR: with-session-store
    class EncryptingSessionStore(
        private val inner: SessionStore,
    ) : SessionStore {
        override suspend fun getSession(serviceIdentityKey: String): Session {
            val session = inner.getSession(serviceIdentityKey)
            // Decrypt session.token and session.refreshToken here before returning it.
            return session
        }

        override suspend fun setSession(serviceIdentityKey: String, session: Session) {
            // Encrypt session.token and session.refreshToken here before persisting it.
            inner.setSession(serviceIdentityKey, session)
        }
    }

    // `identity` is the wallet identity public key bytes, used to scope the store.
    suspend fun withSessionStore(
        config: breez_sdk_spark.Config,
        seed: Seed,
        identity: ByteArray,
    ): SdkBuilder {
        // Reuse one storage backend for both the SDK storage and the session store.
        val backend = defaultStorage("./.data")

        // Get the session store the backend provides, then wrap it to add encryption.
        val inner = defaultSessionStore(backend, config.network, identity)
        val sessionStore = EncryptingSessionStore(inner)

        val builder = SdkBuilder(config, seed)
        builder.withStorageBackend(backend)
        builder.withSessionStore(sessionStore)
        return builder
    }
    // ANCHOR_END: with-session-store

    suspend fun initSdkPostgres() {
        // ANCHOR: init-sdk-postgres
        // Construct the seed using a mnemonic, entropy or passkey
        val mnemonic = "<mnemonic words>"
        val seed = Seed.Mnemonic(mnemonic, null)

        // Create the default config
        val config = defaultConfig(Network.MAINNET)
        config.apiKey = "<breez api key>"

        // Configure PostgreSQL backend
        // Connection string format: "host=localhost user=postgres password=secret dbname=spark"
        // Or URI format: "postgres://user:password@host:port/dbname?sslmode=require"
        // TLS: "sslmode=require" encrypts and verifies the server certificate
        val postgresConfig = defaultPostgresStorageConfig("host=localhost user=postgres dbname=spark")
        // Optionally pool settings can be adjusted. Some examples:
        postgresConfig.maxPoolSize = 8u // Max connections in pool
        postgresConfig.waitTimeoutSecs = 30u // Timeout waiting for connection
        // If your service owns SDK-compatible schema migrations:
        postgresConfig.runMigration = false

        try {
            // Build the SDK with the PostgreSQL storage backend (storage, tree
            // store, and token store). Per-tenant scoping (rows isolated by
            // seed identity) is applied automatically.
            val builder = SdkBuilder(config, seed)
            builder.withStorageBackend(postgresStorage(postgresConfig))
            val sdk = builder.build()
        } catch (e: Exception) {
            // handle error
        }
        // ANCHOR_END: init-sdk-postgres
    }

    suspend fun initSdkMysql() {
        // ANCHOR: init-sdk-mysql
        // Construct the seed using a mnemonic, entropy or passkey
        val mnemonic = "<mnemonic words>"
        val seed = Seed.Mnemonic(mnemonic, null)

        // Create the default config
        val config = defaultConfig(Network.MAINNET)
        config.apiKey = "<breez api key>"

        // Configure MySQL backend (MySQL 8.0+).
        // Connection string format (URL only):
        //   "mysql://user:password@host:3306/dbname?ssl-mode=required"
        // TLS: "ssl-mode=required" encrypts and verifies the server certificate
        val mysqlConfig = defaultMysqlStorageConfig("mysql://user:password@localhost:3306/spark")
        // Optionally pool settings can be adjusted. Some examples:
        mysqlConfig.maxPoolSize = 8u // Max connections in pool
        mysqlConfig.recycleTimeoutSecs = 60u // Recycle idle connections after this many seconds

        // Provide a custom CA certificate when the server uses a private CA:
        // mysqlConfig.rootCaPem = "-----BEGIN CERTIFICATE-----\n..."

        try {
            // Build the SDK with the MySQL storage backend (storage, tree
            // store, and token store). Per-tenant scoping (rows isolated by
            // seed identity) is applied automatically.
            val builder = SdkBuilder(config, seed)
            builder.withStorageBackend(mysqlStorage(mysqlConfig))
            val sdk = builder.build()
        } catch (e: Exception) {
            // handle error
        }
        // ANCHOR_END: init-sdk-mysql
    }

    suspend fun initSdkServer() {
        // ANCHOR: init-sdk-server
        // Construct the seed using a mnemonic, entropy or passkey
        val mnemonic = "<mnemonic words>"
        val seed = Seed.Mnemonic(mnemonic, null)

        // Build a server-mode config: same as defaultConfig(network) with
        // backgroundTasksEnabled = false. No periodic sync, no real-time sync
        // client, no leaf/token optimizer, no flashnet refunder, no lightning-
        // address recovery, no spark private-mode init.
        val config = defaultServerConfig(Network.MAINNET)
        config.apiKey = "<breez api key>"

        try {
            // At startup, create one shared SDK context. It holds the
            // PostgreSQL (or MySQL) pool that every wallet's SDK uses, the SSP
            // HTTP client and the gRPC channels to the Spark operators. See the
            // "Customizing the SDK" page for the other shared resources, such
            // as a REST chain service.
            val postgresConfig =
                defaultPostgresStorageConfig("host=localhost user=postgres dbname=spark")
            val sdkContext = newSharedSdkContext(
                SdkContextConfig(
                    network = config.network,
                    apiKey = config.apiKey,
                    storage = postgresStorage(postgresConfig),
                )
            )

            // Per request, build the SDK from the shared context. The storage
            // comes from the context, so do not set one on the builder.
            val builder = SdkBuilder(config, seed)
            builder.withSharedContext(sdkContext)
            val sdk = builder.build()
        } catch (e: Exception) {
            // handle error
        }
        // ANCHOR_END: init-sdk-server
    }

    suspend fun initSdkTreasury() {
        // ANCHOR: init-sdk-treasury
        // Construct the seed using a mnemonic, entropy or passkey
        val mnemonic = "<mnemonic words>"
        val seed = Seed.Mnemonic(mnemonic, null)

        // A treasury wallet is an ordinary long-lived SDK instance, so start
        // from defaultConfig and keep background tasks on.
        val config = defaultConfig(Network.MAINNET)
        config.apiKey = "<breez api key>"

        // Keeps user data in step across devices that each hold their own
        // storage, which a server-side wallet has no use for.
        config.realTimeSyncServerUrl = null

        // Stays connected, and syncs cost more with more leaves, so it can
        // afford a longer interval.
        config.syncIntervalSecs = 300u

        // Optional: on a treasury that pays often and holds many leaves,
        // collecting unilateral exit data behind every operation adds up. Turn
        // it off and sync on a cadence of your own instead: a sync collects
        // regardless of this flag.
        config.exitChainAutoFetchEnabled = false

        try {
            val builder = SdkBuilder(config, seed)
            builder.withDefaultStorage("./.data")
            val sdk = builder.build()
        } catch (e: Exception) {
            // handle error
        }
        // ANCHOR_END: init-sdk-treasury
    }

    suspend fun serverModeRequestHandler(sdk: BreezSdk) {
        // ANCHOR: server-mode-request-handler
        // User-facing request handler: do not call syncWallet here.
        // Operations that read from local storage (getInfo, listPayments,
        // etc.) do not need a defensive sync. Call syncWallet only from
        // webhook handlers or reconciliation jobs that need to observe an
        // external state change.
        val response = sdk.receivePayment(
            ReceivePaymentRequest(
                ReceivePaymentMethod.Bolt11Invoice(
                    Bolt11InvoiceDescription.Memo("<invoice description>"),
                    5_000.toULong(),
                    3600.toUInt(),
                    null,
                    null,
                    null,
                    null,
                )
            )
        )

        // Always disconnect at the end of the request lifecycle to flush
        // outstanding storage writes.
        sdk.disconnect()
        // ANCHOR_END: server-mode-request-handler
    }

    suspend fun serverModeProvisioning(sdk: BreezSdk) {
        // ANCHOR: server-mode-provisioning
        // One-time setup when a wallet is first registered. The client-mode
        // SDK would normally apply the private-mode preset itself on first
        // startup; server-mode SDKs do not, so opt in once here via
        // updateUserSettings.
        sdk.updateUserSettings(UpdateUserSettingsRequest(sparkPrivateModeEnabled = true))

        sdk.disconnect()
        // ANCHOR_END: server-mode-provisioning
    }

    suspend fun refundPendingConversions(sdk: BreezSdk) {
        // ANCHOR: refund-pending-conversions
        // The flashnet conversion refunder doesn't run in the background in
        // server mode. Call this from your own scheduler (e.g. once per
        // minute) to issue pending refunds for failed conversions.
        sdk.refundPendingConversions()
        // ANCHOR_END: refund-pending-conversions
    }
}
