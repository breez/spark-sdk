using Breez.Sdk.Spark;

namespace BreezSdkSnippets
{
    class SdkBuilding
    {
        async Task InitSdkAdvanced()
        {
            // ANCHOR: init-sdk-advanced
            // Construct the seed using a mnemonic, entropy or passkey
            var mnemonic = "<mnemonic words>";
            var seed = new Seed.Mnemonic(mnemonic: mnemonic, passphrase: null);
            // Create the default config
            var config = BreezSdkSparkMethods.DefaultConfig(Network.Mainnet) with
            {
                apiKey = "<breez api key>"
            };
            // Build the SDK using the config, seed and default storage
            var builder = new SdkBuilder(config: config, seed: seed);
            await builder.WithDefaultStorage(storageDir: "./.data");
            // You can also pass your custom implementations:
            // await builder.WithStorage(<your storage implementation>)
            // await builder.WithChainService(<your chain service implementation>)
            // await builder.WithRestClient(<your rest client implementation>)
            // await builder.WithAccountNumber(<account number>)
            // await builder.WithPaymentObserver(<your payment observer implementation>);
            var sdk = await builder.Build();
            // ANCHOR_END: init-sdk-advanced
        }

        async Task WithRestChainService(SdkBuilder builder)
        {
            // ANCHOR: with-rest-chain-service
            var url = "<your REST chain service URL>";
            var chainApiType = ChainApiType.MempoolSpace;
            var optionalCredentials = new Credentials(
                username: "<username>",
                password: "<password>"
            );
            await builder.WithRestChainService(
                url: url,
                apiType: chainApiType,
                credentials: optionalCredentials
            );
            // ANCHOR_END: with-rest-chain-service
        }

        async Task WithAccountNumber(SdkBuilder builder)
        {
            // ANCHOR: with-account-number
            var accountNumber = 21u;
            await builder.WithAccountNumber(accountNumber);
            // ANCHOR_END: with-account-number
        }

        // ANCHOR: with-payment-observer
        class ExamplePaymentObserver : PaymentObserver
        {
            public async Task BeforeSend(ProvisionalPayment[] payments)
            {
                foreach (var payment in payments)
                {
                    Console.WriteLine($"About to send payment {payment.paymentId} " +
                                      $"of amount {payment.amount}");
                }
            }

            public async Task AfterSend(PaymentIdUpdate[] updates)
            {
                foreach (var update in updates)
                {
                    Console.WriteLine($"Token tx broadcast: {update.provisionalPaymentId} -> " +
                                      $"{update.finalPaymentId}");
                }
            }
        }

        async Task WithPaymentObserver(SdkBuilder builder)
        {
            var paymentObserver = new ExamplePaymentObserver();
            await builder.WithPaymentObserver(paymentObserver);
        }
        // ANCHOR_END: with-payment-observer

        // ANCHOR: with-session-store
        class EncryptingSessionStore : SessionStore
        {
            private readonly SessionStore inner;

            public EncryptingSessionStore(SessionStore inner)
            {
                this.inner = inner;
            }

            public async Task<Session> GetSession(string serviceIdentityKey)
            {
                var session = await inner.GetSession(serviceIdentityKey);
                // Decrypt session.token and session.refreshToken here before returning it.
                return session;
            }

            public async Task SetSession(string serviceIdentityKey, Session session)
            {
                // Encrypt session.token and session.refreshToken here before persisting it.
                await inner.SetSession(serviceIdentityKey, session);
            }
        }

        // `identity` is the wallet identity public key bytes, used to scope the store.
        async Task<SdkBuilder> WithSessionStore(Config config, Seed seed, byte[] identity)
        {
            // Reuse one storage backend for both the SDK storage and the session store.
            var backend = BreezSdkSparkMethods.DefaultStorage(storageDir: "./.data");

            // Get the session store the backend provides, then wrap it to add encryption.
            var inner = await BreezSdkSparkMethods.DefaultSessionStore(
                backend: backend,
                network: config.network,
                identity: identity
            );
            var sessionStore = new EncryptingSessionStore(inner);

            var builder = new SdkBuilder(config: config, seed: seed);
            await builder.WithStorageBackend(storage: backend);
            await builder.WithSessionStore(sessionStore: sessionStore);
            return builder;
        }
        // ANCHOR_END: with-session-store

        async Task InitSdkPostgres()
        {
            // ANCHOR: init-sdk-postgres
            // Construct the seed using a mnemonic, entropy or passkey
            var mnemonic = "<mnemonic words>";
            var seed = new Seed.Mnemonic(mnemonic: mnemonic, passphrase: null);

            // Create the default config
            var config = BreezSdkSparkMethods.DefaultConfig(Network.Mainnet) with
            {
                apiKey = "<breez api key>"
            };

            // Configure PostgreSQL backend
            // Connection string format: "host=localhost user=postgres password=secret dbname=spark"
            // Or URI format: "postgres://user:password@host:port/dbname?sslmode=require"
            // TLS: "sslmode=require" encrypts and verifies the server certificate
            var postgresConfig = BreezSdkSparkMethods.DefaultPostgresStorageConfig(
                connectionString: "host=localhost user=postgres dbname=spark"
            );
            // Optionally pool settings can be adjusted. Some examples:
            postgresConfig = postgresConfig with
            {
                maxPoolSize = 8u,        // Max connections in pool
                waitTimeoutSecs = 30ul,  // Timeout waiting for connection
                // If your service owns SDK-compatible schema migrations:
                runMigration = false
            };

            // Build the SDK with the PostgreSQL storage backend (storage, tree
            // store, and token store). Per-tenant scoping (rows isolated by
            // seed identity) is applied automatically.
            var builder = new SdkBuilder(config: config, seed: seed);
            await builder.WithStorageBackend(
                storage: BreezSdkSparkMethods.PostgresStorage(postgresConfig)
            );
            var sdk = await builder.Build();
            // ANCHOR_END: init-sdk-postgres
        }

        async Task InitSdkMysql()
        {
            // ANCHOR: init-sdk-mysql
            // Construct the seed using a mnemonic, entropy or passkey
            var mnemonic = "<mnemonic words>";
            var seed = new Seed.Mnemonic(mnemonic: mnemonic, passphrase: null);

            // Create the default config
            var config = BreezSdkSparkMethods.DefaultConfig(Network.Mainnet) with
            {
                apiKey = "<breez api key>"
            };

            // Configure MySQL backend (MySQL 8.0+).
            // Connection string format (URL only):
            //   "mysql://user:password@host:3306/dbname?ssl-mode=required"
            // TLS: "ssl-mode=required" encrypts and verifies the server certificate
            var mysqlConfig = BreezSdkSparkMethods.DefaultMysqlStorageConfig(
                connectionString: "mysql://user:password@localhost:3306/spark"
            );
            // Optionally pool settings can be adjusted. Some examples:
            mysqlConfig = mysqlConfig with
            {
                maxPoolSize = 8u,             // Max connections in pool
                recycleTimeoutSecs = 60ul     // Recycle idle connections after this many seconds
            };

            // Provide a custom CA certificate when the server uses a private CA:
            // mysqlConfig = mysqlConfig with { rootCaPem = "-----BEGIN CERTIFICATE-----\n..." };

            // Build the SDK with the MySQL storage backend (storage, tree
            // store, and token store). Per-tenant scoping (rows isolated by
            // seed identity) is applied automatically.
            var builder = new SdkBuilder(config: config, seed: seed);
            await builder.WithStorageBackend(
                storage: BreezSdkSparkMethods.MysqlStorage(mysqlConfig)
            );
            var sdk = await builder.Build();
            // ANCHOR_END: init-sdk-mysql
        }

        async Task InitSdkServer()
        {
            // ANCHOR: init-sdk-server
            // Construct the seed using a mnemonic, entropy or passkey
            var mnemonic = "<mnemonic words>";
            var seed = new Seed.Mnemonic(mnemonic: mnemonic, passphrase: null);

            // Build a server-mode config: same as DefaultConfig(network) with
            // backgroundTasksEnabled = false. No periodic sync, no real-time
            // sync client, no leaf/token optimizer, no flashnet refunder, no
            // lightning-address recovery, no spark private-mode init.
            var config = BreezSdkSparkMethods.DefaultServerConfig(Network.Mainnet) with
            {
                apiKey = "<breez api key>"
            };

            // At startup, create one shared SDK context. It holds the
            // PostgreSQL (or MySQL) pool that every wallet's SDK uses, the SSP
            // HTTP client and the gRPC channels to the Spark operators. See the
            // "Customizing the SDK" page for the other shared resources, such
            // as a REST chain service.
            var postgresConfig = BreezSdkSparkMethods.DefaultPostgresStorageConfig(
                connectionString: "host=localhost user=postgres dbname=spark"
            );
            var sdkContext = await BreezSdkSparkMethods.NewSharedSdkContext(
                config: new SdkContextConfig(
                    network: config.network,
                    apiKey: config.apiKey,
                    storage: BreezSdkSparkMethods.PostgresStorage(postgresConfig)
                )
            );

            // Per request, build the SDK from the shared context. The storage
            // comes from the context, so do not set one on the builder.
            var builder = new SdkBuilder(config: config, seed: seed);
            await builder.WithSharedContext(context: sdkContext);
            var sdk = await builder.Build();
            // ANCHOR_END: init-sdk-server
        }

        async Task InitSdkTreasury()
        {
            // ANCHOR: init-sdk-treasury
            // Construct the seed using a mnemonic, entropy or passkey
            var mnemonic = "<mnemonic words>";
            var seed = new Seed.Mnemonic(mnemonic: mnemonic, passphrase: null);

            // A treasury wallet is an ordinary long-lived SDK instance, so start
            // from DefaultConfig and keep background tasks on.
            var config = BreezSdkSparkMethods.DefaultConfig(Network.Mainnet) with
            {
                apiKey = "<breez api key>"
            };

            // Keeps user data in step across devices that each hold their own
            // storage, which a server-side wallet has no use for.
            config = config with { realTimeSyncServerUrl = null };

            // Stays connected, and syncs cost more with more leaves, so it can
            // afford a longer interval.
            config = config with { syncIntervalSecs = 300U };

            // Optional: on a treasury that pays often and holds many leaves,
            // collecting unilateral exit data behind every operation adds up.
            // Turn it off and sync on a cadence of your own instead: a sync
            // collects regardless of this flag.
            config = config with { exitChainAutoFetchEnabled = false };

            var builder = new SdkBuilder(config: config, seed: seed);
            await builder.WithDefaultStorage(storageDir: "./.data");
            var sdk = await builder.Build();
            // ANCHOR_END: init-sdk-treasury
        }

        async Task ServerModeRequestHandler(BreezSdk sdk)
        {
            // ANCHOR: server-mode-request-handler
            // User-facing request handler: do not call SyncWallet here.
            // Operations that read from local storage (GetInfo, ListPayments,
            // etc.) do not need a defensive sync. Call SyncWallet only from
            // webhook handlers or reconciliation jobs that need to observe
            // an external state change.
            var paymentMethod = new ReceivePaymentMethod.Bolt11Invoice(
                description: new Bolt11InvoiceDescription.Memo(memo: "<invoice description>"),
                amountSats: 5_000UL,
                expirySecs: 3600U,
                paymentHash: null,
                receiverIdentityPublicKey: null,
                preimage: null,
                feePolicy: null
            );
            var response = await sdk.ReceivePayment(
                request: new ReceivePaymentRequest(paymentMethod: paymentMethod)
            );

            // Always disconnect at the end of the request lifecycle to flush
            // outstanding storage writes.
            await sdk.Disconnect();
            // ANCHOR_END: server-mode-request-handler
        }

        async Task ServerModeProvisioning(BreezSdk sdk)
        {
            // ANCHOR: server-mode-provisioning
            // One-time setup when a wallet is first registered. The
            // client-mode SDK would normally apply the private-mode preset
            // itself on first startup; server-mode SDKs do not, so opt in
            // once here via UpdateUserSettings.
            await sdk.UpdateUserSettings(
                request: new UpdateUserSettingsRequest(sparkPrivateModeEnabled: true)
            );

            await sdk.Disconnect();
            // ANCHOR_END: server-mode-provisioning
        }

        async Task RefundPendingConversions(BreezSdk sdk)
        {
            // ANCHOR: refund-pending-conversions
            // The flashnet conversion refunder doesn't run in the background in
            // server mode. Call this from your own scheduler (e.g. once per
            // minute) to issue pending refunds for failed conversions.
            await sdk.RefundPendingConversions();
            // ANCHOR_END: refund-pending-conversions
        }
    }
}
