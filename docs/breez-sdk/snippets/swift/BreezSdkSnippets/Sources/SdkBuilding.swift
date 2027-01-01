import Foundation
import BreezSdkSpark

func initSdkAdvanced() async throws -> BreezSdk {
    // ANCHOR: init-sdk-advanced
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>"
    let seed = Seed.mnemonic(mnemonic: mnemonic, passphrase: nil)

    // Create the default config
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Build the SDK using the config, seed and default storage
    let builder = SdkBuilder(config: config, seed: seed)
    await builder.withDefaultStorage(storageDir: "./.data")
    // You can also pass your custom implementations:
    // await builder.withStorage(<your storage implementation>)
    // await builder.withChainService(<your chain service implementation>)
    // await builder.withRestClient(<your rest client implementation>)
    // await builder.withAccountNumber(accountNumber: <account number>)
    // await builder.withPaymentObserver(<your payment observer implementation>)
    let sdk = try await builder.build()
    // ANCHOR_END: init-sdk-advanced

    return sdk
}

func withRestChainService(builder: SdkBuilder) async {
    // ANCHOR: with-rest-chain-service
    let url = "<your REST chain service URL>"
    let chainApiType = ChainApiType.mempoolSpace
    let optionalCredentials = Credentials(
        username: "<username>",
        password: "<password>"
    )
    await builder.withRestChainService(
        url: url,
        apiType: chainApiType,
        credentials: optionalCredentials
    )
    // ANCHOR_END: with-rest-chain-service
}

func withAccountNumber(builder: SdkBuilder) async {
    // ANCHOR: with-account-number
    let accountNumber = UInt32(21)
    await builder.withAccountNumber(accountNumber: accountNumber)
    // ANCHOR_END: with-account-number
}

// ANCHOR: with-payment-observer
class ExamplePaymentObserver: PaymentObserver {
    func beforeSend(payments: [ProvisionalPayment]) async {
        for payment in payments {
            print("About to send payment: \(payment.paymentId) of amount \(payment.amount)")
        }
    }

    func afterSend(updates: [PaymentIdUpdate]) async {
        for update in updates {
            print("Token tx broadcast: \(update.provisionalPaymentId) -> \(update.finalPaymentId)")
        }
    }
}

func withPaymentObserver(builder: SdkBuilder) async {
    let paymentObserver = ExamplePaymentObserver()
    await builder.withPaymentObserver(paymentObserver: paymentObserver)
}
// ANCHOR_END: with-payment-observer

// ANCHOR: with-session-store
class EncryptingSessionStore: SessionStore {
    let inner: SessionStore

    init(inner: SessionStore) {
        self.inner = inner
    }

    func getSession(serviceIdentityKey: String) async throws -> Session {
        let session = try await inner.getSession(serviceIdentityKey: serviceIdentityKey)
        // Decrypt session.token and session.refreshToken here before returning it.
        return session
    }

    func setSession(serviceIdentityKey: String, session: Session) async throws {
        // Encrypt session.token and session.refreshToken here before persisting it.
        try await inner.setSession(serviceIdentityKey: serviceIdentityKey, session: session)
    }
}

// `identity` is the wallet identity public key bytes, used to scope the store.
func withSessionStore(config: Config, seed: Seed, identity: Data) async throws -> SdkBuilder {
    // Reuse one storage backend for both the SDK storage and the session store.
    let backend = defaultStorage(storageDir: "./.data")

    // Get the session store the backend provides, then wrap it to add encryption.
    let inner = try await defaultSessionStore(
        backend: backend,
        network: config.network,
        identity: identity
    )
    let sessionStore = EncryptingSessionStore(inner: inner)

    let builder = SdkBuilder(config: config, seed: seed)
    await builder.withStorageBackend(storage: backend)
    await builder.withSessionStore(sessionStore: sessionStore)
    return builder
}
// ANCHOR_END: with-session-store

func initSdkPostgres() async throws -> BreezSdk {
    // ANCHOR: init-sdk-postgres
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>"
    let seed = Seed.mnemonic(mnemonic: mnemonic, passphrase: nil)

    // Create the default config
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Configure PostgreSQL backend
    // Connection string format: "host=localhost user=postgres password=secret dbname=spark"
    // Or URI format: "postgres://user:password@host:port/dbname?sslmode=require"
    // TLS: "sslmode=require" encrypts and verifies the server certificate
    var postgresConfig = defaultPostgresStorageConfig(
        connectionString: "host=localhost user=postgres dbname=spark"
    )
    // Optionally pool settings can be adjusted. Some examples:
    postgresConfig.maxPoolSize = UInt32(8) // Max connections in pool
    postgresConfig.waitTimeoutSecs = UInt64(30) // Timeout waiting for connection
    // If your service owns SDK-compatible schema migrations:
    postgresConfig.runMigration = false

    // Build the SDK with the PostgreSQL storage backend (storage, tree store,
    // and token store). Per-tenant scoping (rows isolated by seed identity)
    // is applied automatically.
    let builder = SdkBuilder(config: config, seed: seed)
    await builder.withStorageBackend(
        storage: try postgresStorage(config: postgresConfig))
    let sdk = try await builder.build()
    // ANCHOR_END: init-sdk-postgres

    return sdk
}

func initSdkMysql() async throws -> BreezSdk {
    // ANCHOR: init-sdk-mysql
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>"
    let seed = Seed.mnemonic(mnemonic: mnemonic, passphrase: nil)

    // Create the default config
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Configure MySQL backend (MySQL 8.0+).
    // Connection string format (URL only):
    //   "mysql://user:password@host:3306/dbname?ssl-mode=required"
    // TLS: "ssl-mode=required" encrypts and verifies the server certificate
    var mysqlConfig = defaultMysqlStorageConfig(
        connectionString: "mysql://user:password@localhost:3306/spark"
    )
    // Optionally pool settings can be adjusted. Some examples:
    mysqlConfig.maxPoolSize = UInt32(8) // Max connections in pool
    mysqlConfig.recycleTimeoutSecs = UInt64(60) // Recycle idle connections after this many seconds
    // Provide a custom CA certificate when the server uses a private CA:
    // mysqlConfig.rootCaPem = "-----BEGIN CERTIFICATE-----\n..."

    // Build the SDK with the MySQL storage backend (storage, tree store, and
    // token store). Per-tenant scoping (rows isolated by seed identity) is
    // applied automatically.
    let builder = SdkBuilder(config: config, seed: seed)
    await builder.withStorageBackend(
        storage: try mysqlStorage(config: mysqlConfig))
    let sdk = try await builder.build()
    // ANCHOR_END: init-sdk-mysql

    return sdk
}

func initSdkServer() async throws -> BreezSdk {
    // ANCHOR: init-sdk-server
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>"
    let seed = Seed.mnemonic(mnemonic: mnemonic, passphrase: nil)

    // Build a server-mode config: same as defaultConfig(network) with
    // backgroundTasksEnabled = false. No periodic sync, no real-time sync
    // client, no leaf/token optimizer, no flashnet refunder, no lightning-
    // address recovery, no spark private-mode init.
    var config = defaultServerConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // At startup, create one shared SDK context. It holds the PostgreSQL (or
    // MySQL) pool that every wallet's SDK uses, the SSP HTTP client and the
    // gRPC channels to the Spark operators. See the "Customizing the SDK" page
    // for the other shared resources, such as a REST chain service.
    let postgresConfig = defaultPostgresStorageConfig(
        connectionString: "host=localhost user=postgres dbname=spark"
    )
    let sdkContext = try await newSharedSdkContext(
        config: SdkContextConfig(
            network: config.network,
            apiKey: config.apiKey,
            storage: postgresStorage(config: postgresConfig)
        )
    )

    // Per request, build the SDK from the shared context. The storage comes
    // from the context, so do not set one on the builder.
    let builder = SdkBuilder(config: config, seed: seed)
    await builder.withSharedContext(context: sdkContext)
    let sdk = try await builder.build()
    // ANCHOR_END: init-sdk-server

    return sdk
}

func initSdkTreasury() async throws -> BreezSdk {
    // ANCHOR: init-sdk-treasury
    // Construct the seed using a mnemonic, entropy or passkey
    let mnemonic = "<mnemonic words>"
    let seed = Seed.mnemonic(mnemonic: mnemonic, passphrase: nil)

    // A treasury wallet is an ordinary long-lived SDK instance, so start from
    // defaultConfig and keep background tasks on.
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Keeps user data in step across devices that each hold their own
    // storage, which a server-side wallet has no use for.
    config.realTimeSyncServerUrl = nil

    // Stays connected, and syncs cost more with more leaves, so it can
    // afford a longer interval.
    config.syncIntervalSecs = UInt32(300)

    // Optional: on a treasury that pays often and holds many leaves, collecting
    // unilateral exit data behind every operation adds up. Turn it off and
    // sync on a cadence of your own instead: a sync collects regardless of
    // this flag.
    config.exitChainAutoFetchEnabled = false

    let builder = SdkBuilder(config: config, seed: seed)
    await builder.withDefaultStorage(storageDir: "./.data")
    let sdk = try await builder.build()
    // ANCHOR_END: init-sdk-treasury

    return sdk
}

func serverModeRequestHandler(sdk: BreezSdk) async throws -> String {
    // ANCHOR: server-mode-request-handler
    // User-facing request handler: do not call syncWallet here. Operations
    // that read from local storage (getInfo, listPayments, etc.) do not need
    // a defensive sync. Call syncWallet only from webhook handlers or
    // reconciliation jobs that need to observe an external state change.
    let response = try await sdk.receivePayment(
        request: ReceivePaymentRequest(
            paymentMethod: ReceivePaymentMethod.bolt11Invoice(
                description: Bolt11InvoiceDescription.memo(memo: "<invoice description>"),
                amountSats: 5_000,
                expirySecs: 3600,
                paymentHash: nil,
                receiverIdentityPublicKey: nil,
                preimage: nil,
                feePolicy: nil
            )
        ))

    // Always disconnect at the end of the request lifecycle to flush
    // outstanding storage writes.
    try await sdk.disconnect()
    // ANCHOR_END: server-mode-request-handler
    return response.paymentRequest
}

func serverModeProvisioning(sdk: BreezSdk) async throws {
    // ANCHOR: server-mode-provisioning
    // One-time setup when a wallet is first registered. The client-mode SDK
    // would normally apply the private-mode preset itself on first startup;
    // server-mode SDKs do not, so opt in once here via updateUserSettings.
    try await sdk.updateUserSettings(
        request: UpdateUserSettingsRequest(sparkPrivateModeEnabled: true))

    try await sdk.disconnect()
    // ANCHOR_END: server-mode-provisioning
}

func refundPendingConversions(sdk: BreezSdk) async throws {
    // ANCHOR: refund-pending-conversions
    // The flashnet conversion refunder doesn't run in the background in server
    // mode. Call this from your own scheduler (e.g. once per minute) to issue
    // pending refunds for failed conversions.
    try await sdk.refundPendingConversions()
    // ANCHOR_END: refund-pending-conversions
}
