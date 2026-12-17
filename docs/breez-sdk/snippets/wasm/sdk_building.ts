import {
  SdkBuilder,
  defaultConfig,
  defaultServerConfig,
  defaultPostgresStorageConfig,
  postgresStorage,
  defaultMysqlStorageConfig,
  mysqlStorage,
  defaultStorage,
  defaultSessionStore,
  newSharedSdkContext
} from '@breeztech/breez-sdk-spark'
import type {
  BreezSdk,
  PaymentIdUpdate,
  ProvisionalPayment,
  Seed,
  TxStatus,
  Utxo,
  RestResponse,
  FiatCurrency,
  Rate,
  Payment,
  PaymentMetadata,
  ListPaymentsRequest,
  DepositInfo,
  UpdateDepositPayload,
  Record,
  UnversionedRecordChange,
  OutgoingChange,
  IncomingChange,
  Credentials,
  SessionStore,
  DefaultSessionStore,
  Session
} from '@breeztech/breez-sdk-spark'

// Init stub
const init = async () => { }

const exampleGettingStartedAdvanced = async () => {
  // ANCHOR: init-sdk-advanced
  // Call init when using the SDK in a web environment before calling any other SDK
  // methods. This is not needed when using the SDK in a Node.js/Deno environment.
  await init()

  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // Create the default config
  const config = defaultConfig('mainnet')
  config.apiKey = '<breez api key>'

  // Build the SDK using the config, seed and default storage
  let builder = SdkBuilder.new(config, seed)
  builder = await builder.withDefaultStorage('./.data')
  // You can also pass your custom implementations:
  // builder = builder.withStorage(<your storage implementation>)
  // builder = builder.withChainService(<your chain service implementation>)
  // builder = builder.withRestClient(<your rest client implementation>)
  // builder = builder.withAccountNumber(<account number>)
  // builder = builder.withPaymentObserver(<your payment observer implementation>)
  const sdk = await builder.build()
  // ANCHOR_END: init-sdk-advanced
}

const exampleWithPostgresStorage = async () => {
  // ANCHOR: init-sdk-postgres
  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // Create the default config
  const config = defaultConfig('mainnet')
  config.apiKey = '<breez api key>'

  // Configure PostgreSQL backend
  // Connection string format: "host=localhost user=postgres password=secret dbname=spark"
  // Or URI format: "postgres://user:password@host:port/dbname?sslmode=require"
  // TLS: "sslmode=require" encrypts and verifies the server certificate
  const pgConfig = defaultPostgresStorageConfig('host=localhost user=postgres dbname=spark')
  // Optionally pool settings can be adjusted. Some examples:
  pgConfig.maxPoolSize = 8 // Max connections in pool
  pgConfig.createTimeoutSecs = 30 // Timeout for establishing a new connection
  pgConfig.recycleTimeoutSecs = 30 // Timeout for recycling an idle connection
  // If your service owns SDK-compatible schema migrations:
  pgConfig.runMigration = false

  // Build the SDK with the PostgreSQL storage backend (storage, tree store,
  // and token store). Per-tenant scoping (rows isolated by seed identity) is
  // applied automatically.
  let builder = SdkBuilder.new(config, seed)
  builder = builder.withStorageBackend(postgresStorage(pgConfig))
  const sdk = await builder.build()
  // ANCHOR_END: init-sdk-postgres
}

const exampleWithMysqlStorage = async () => {
  // ANCHOR: init-sdk-mysql
  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // Create the default config
  const config = defaultConfig('mainnet')
  config.apiKey = '<breez api key>'

  // Configure MySQL backend (MySQL 8.0+).
  // Connection string format (URL only):
  //   "mysql://user:password@host:3306/dbname?ssl-mode=required"
  // TLS: "ssl-mode=required" encrypts and verifies the server certificate
  const mysqlConfig = defaultMysqlStorageConfig('mysql://user:password@localhost:3306/spark')
  // Optionally pool settings can be adjusted. Some examples:
  mysqlConfig.maxPoolSize = 8 // Max connections in pool
  mysqlConfig.createTimeoutSecs = 30 // Timeout for establishing a new connection
  mysqlConfig.recycleTimeoutSecs = 60 // Recycle idle connections after this many seconds

  // To trust a private CA, add it to Node's trust store
  // (e.g. via the NODE_EXTRA_CA_CERTS environment variable)

  // Build the SDK with the MySQL storage backend (storage, tree store, and
  // token store). Per-tenant scoping (rows isolated by seed identity) is
  // applied automatically.
  let builder = SdkBuilder.new(config, seed)
  builder = builder.withStorageBackend(mysqlStorage(mysqlConfig))
  const sdk = await builder.build()
  // ANCHOR_END: init-sdk-mysql
}

const exampleWithRestChainService = async (builder: SdkBuilder) => {
  // ANCHOR: with-rest-chain-service
  const url = '<your REST chain service URL>'
  const chainApiType = 'mempoolSpace'
  const optionalCredentials: Credentials = {
    username: '<username>',
    password: '<password>'
  }
  builder = builder.withRestChainService(url, chainApiType, optionalCredentials)
  // ANCHOR_END: with-rest-chain-service
}

const exampleWithAccountNumber = async (builder: SdkBuilder) => {
  // ANCHOR: with-account-number
  builder = builder.withAccountNumber(21)
  // ANCHOR_END: with-account-number
}

const exampleInitSdkServer = async () => {
  // ANCHOR: init-sdk-server
  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // Build a server-mode config: same as defaultConfig(network) with
  // backgroundTasksEnabled = false. No periodic sync, no real-time sync
  // client, no leaf/token optimizer, no flashnet refunder, no lightning-
  // address recovery, no spark private-mode init.
  const config = defaultServerConfig('mainnet')
  config.apiKey = '<breez api key>'

  // At startup, create one shared SDK context. It holds the PostgreSQL (or
  // MySQL) pool that every wallet's SDK uses, the SSP HTTP client and the
  // gRPC channels to the Spark operators. See the "Customizing the SDK" page
  // for the other shared resources, such as a REST chain service.
  const sdkContext = await newSharedSdkContext({
    network: config.network,
    apiKey: config.apiKey,
    postgresConfig: defaultPostgresStorageConfig('host=localhost user=postgres dbname=spark')
  })

  // Per request, build the SDK from the shared context. The storage comes
  // from the context, so do not set one on the builder.
  let builder = SdkBuilder.new(config, seed)
  builder = builder.withSharedContext(sdkContext)
  const sdk = await builder.build()
  // ANCHOR_END: init-sdk-server
  return sdk
}

const exampleInitSdkTreasury = async () => {
  // ANCHOR: init-sdk-treasury
  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // A treasury wallet is an ordinary long-lived SDK instance, so start from
  // defaultConfig and keep background tasks on.
  const config = defaultConfig('mainnet')
  config.apiKey = '<breez api key>'

  // Keeps user data in step across devices that each hold their own
  // storage, which a server-side wallet has no use for.
  config.realTimeSyncServerUrl = undefined

  // Stays connected, and syncs cost more with more leaves, so it can
  // afford a longer interval.
  config.syncIntervalSecs = 300

  // Optional: on a treasury that pays often and holds many leaves, collecting
  // unilateral exit data behind every operation adds up. Turn it off and
  // sync on a cadence of your own instead: a sync collects regardless of
  // this flag.
  config.exitChainAutoFetchEnabled = false

  let builder = SdkBuilder.new(config, seed)
  builder = await builder.withDefaultStorage('./.data')
  const sdk = await builder.build()
  // ANCHOR_END: init-sdk-treasury
  return sdk
}

const exampleServerModeRequestHandler = async (sdk: BreezSdk): Promise<string> => {
  // ANCHOR: server-mode-request-handler
  // User-facing request handler: do not call syncWallet here. Operations
  // that read from local storage (getInfo, listPayments, etc.) do not need
  // a defensive sync. Call syncWallet only from webhook handlers or
  // reconciliation jobs that need to observe an external state change.
  const response = await sdk.receivePayment({
    paymentMethod: {
      type: 'bolt11Invoice',
      description: { type: 'memo', memo: '<invoice description>' },
      amountSats: 5_000,
      expirySecs: 3600,
      paymentHash: undefined,
      receiverIdentityPublicKey: undefined,
      preimage: undefined
    }
  })

  // Always disconnect at the end of the request lifecycle to flush
  // outstanding storage writes.
  await sdk.disconnect()
  // ANCHOR_END: server-mode-request-handler
  return response.paymentRequest
}

const exampleServerModeProvisioning = async (sdk: BreezSdk) => {
  // ANCHOR: server-mode-provisioning
  // One-time setup when a wallet is first registered. The client-mode SDK
  // would normally apply the private-mode preset itself on first startup;
  // server-mode SDKs do not, so opt in once here via updateUserSettings.
  await sdk.updateUserSettings({
    sparkPrivateModeEnabled: true,
    stableBalanceActiveLabel: undefined
  })

  await sdk.disconnect()
  // ANCHOR_END: server-mode-provisioning
}

const exampleRefundPendingConversions = async (sdk: BreezSdk) => {
  // ANCHOR: refund-pending-conversions
  // The flashnet conversion refunder doesn't run in the background in server
  // mode. Call this from your own scheduler (e.g. once per minute) to issue
  // pending refunds for failed conversions.
  await sdk.refundPendingConversions()
  // ANCHOR_END: refund-pending-conversions
}

// ANCHOR: with-payment-observer
class ExamplePaymentObserver {
  beforeSend = async (payments: ProvisionalPayment[]) => {
    for (const payment of payments) {
      console.log(`About to send payment: ${payment.paymentId} of amount ${payment.amount}`)
    }
  }

  afterSend = async (updates: PaymentIdUpdate[]) => {
    for (const update of updates) {
      console.log(`Token tx broadcast: ${update.provisionalPaymentId} -> ${update.finalPaymentId}`)
    }
  }
}

const exampleWithPaymentObserver = (builder: SdkBuilder): SdkBuilder => {
  const paymentObserver = new ExamplePaymentObserver()
  return builder.withPaymentObserver(paymentObserver)
}
// ANCHOR_END: with-payment-observer

// ANCHOR: with-session-store
class EncryptingSessionStore implements SessionStore {
  constructor (private readonly inner: DefaultSessionStore) {}

  getSession = async (serviceIdentityKey: string): Promise<Session> => {
    const session = await this.inner.getSession(serviceIdentityKey)
    // Decrypt session.token and session.refreshToken here before returning it.
    return session
  }

  setSession = async (serviceIdentityKey: string, session: Session): Promise<void> => {
    // Encrypt session.token and session.refreshToken here before persisting it.
    await this.inner.setSession(serviceIdentityKey, session)
  }
}

const exampleWithSessionStore = async (identity: string): Promise<SdkBuilder> => {
  // Construct the seed using a mnemonic, entropy or passkey
  const mnemonic = '<mnemonic words>'
  const seed: Seed = { type: 'mnemonic', mnemonic, passphrase: undefined }

  // Create the default config
  const config = defaultConfig('mainnet')
  config.apiKey = '<breez api key>'

  // Get the backend's own session store, then wrap it to encrypt at rest.
  // identity is the wallet identity public key, hex.
  const storageConfig = defaultStorage('./.data')
  const inner = await defaultSessionStore(storageConfig, 'mainnet', identity)
  const sessionStore = new EncryptingSessionStore(inner)

  let builder = SdkBuilder.new(config, seed)
  builder = builder.withStorageBackend(storageConfig)
  builder = builder.withSessionStore(sessionStore)
  return builder
}
// ANCHOR_END: with-session-store
