import BreezSdkSpark

func configureSdk() async throws {
    // ANCHOR: max-deposit-claim-fee
    // Create the default config
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Disable automatic claiming
    config.maxDepositClaimFee = nil

    // Set a maximum feerate of 10 sat/vB plus 500 sats, plus 0.1% of the deposit amount
    config.maxDepositClaimFee = MaxFee(
        onchain: MaxOnchainFee.rate(satPerVbyte: 10),
        proportionalPpm: 1000,
        fixedSats: 500
    )

    // Set a maximum fee of 1000 sat
    config.maxDepositClaimFee = MaxFee(
        onchain: MaxOnchainFee.fixed(amount: 1000),
        proportionalPpm: nil
    )

    // Set the maximum fee to the fastest network recommended fee at the time of claim
    // with a leeway of 1 sats/vbyte
    config.maxDepositClaimFee = MaxFee(
        onchain: MaxOnchainFee.networkRecommended(leewaySatPerVbyte: 1),
        proportionalPpm: nil
    )
    // ANCHOR_END: max-deposit-claim-fee
    print("Config: \(config)")
}

func configurePrivateEnabledDefault() async throws {
    // ANCHOR: private-enabled-default
    // Disable Spark private mode by default
    var config = defaultConfig(network: Network.mainnet)
    config.privateEnabledDefault = false
    // ANCHOR_END: private-enabled-default
    print("Config: \(config)")
}

func configureOptimizationConfiguration() async throws {
    // ANCHOR: optimization-configuration
    var config = defaultConfig(network: Network.mainnet)
    config.leafOptimizationConfig = LeafOptimizationConfig(autoEnabled: true, multiplicity: 1)
    config.tokenOptimizationConfig = TokenOptimizationConfig(
        autoEnabled: true,
        targetOutputCount: 5,
        minOutputsThreshold: 50
    )
    // ANCHOR_END: optimization-configuration
    print("Config: \(config)")
}

func configureStableBalance() async throws {
    // ANCHOR: stable-balance-config
    var config = defaultConfig(network: Network.mainnet)

    // Enable stable balance with USDB conversion
    config.stableBalanceConfig = StableBalanceConfig(
        tokens: [StableBalanceToken(
            label: "USDB",
            tokenIdentifier: "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87"
        )],
        defaultActiveLabel: "USDB"
    )
    // ANCHOR_END: stable-balance-config
    print("Config: \(config)")
}

func configureSparkConfig() {
    // ANCHOR: spark-config
    var config = defaultConfig(network: Network.mainnet)

    // Connect to a custom Spark environment
    config.sparkConfig = SparkConfig(
        coordinatorIdentifier: "0000000000000000000000000000000000000000000000000000000000000001",
        threshold: 2,
        signingOperators: [
            SparkSigningOperator(
                id: 0,
                identifier: "0000000000000000000000000000000000000000000000000000000000000001",
                address: "https://0.spark.example.com",
                identityPublicKey: "03acd9a5a88db102730ff83dee69d69088cc4c9d93bbee893e90fd5051b7da9651",
                caCertPem: nil
            ),
            SparkSigningOperator(
                id: 1,
                identifier: "0000000000000000000000000000000000000000000000000000000000000002",
                address: "https://1.spark.example.com",
                identityPublicKey: "02d2d103cacb1d6355efeab27637c74484e2a7459e49110c3fe885210369782e23",
                caCertPem: nil
            ),
            SparkSigningOperator(
                id: 2,
                identifier: "0000000000000000000000000000000000000000000000000000000000000003",
                address: "https://2.spark.example.com",
                identityPublicKey: "0350f07ffc21bfd59d31e0a7a600e2995273938444447cb9bc4c75b8a895dbb853",
                caCertPem: nil
            ),
        ],
        sspConfig: SparkSspConfig(
            baseUrl: "https://api.example.com",
            identityPublicKey: "02e0b8d42c5d3b5fe4c5beb6ea796ab3bc8aaf28a3d3195407482c67e0b58228a5",
            schemaEndpoint: "graphql/spark/rc"
        ),
        expectedWithdrawBondSats: 10_000,
        expectedWithdrawRelativeBlockLocktime: 1_000,
        maxTokenTransactionInputs: nil
    )
    // ANCHOR_END: spark-config
    print("Config: \(config)")
}

func configureBackgroundTasks() {
    // ANCHOR: config-background-tasks
    // Server-mode profile: equivalent to defaultServerConfig(network: .mainnet).
    // Recommended when you build the SDK per request in a multi-tenant server
    // deployment. See the "Server mode" page for the full profile.
    var config = defaultConfig(network: Network.mainnet)
    config.backgroundTasksEnabled = false
    // ANCHOR_END: config-background-tasks
    print("Config: \(config)")
}

func configureCrossChain() {
    // ANCHOR: cross-chain-config
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Set to enable cross-chain payments. Slippage override is optional (10 to 500 bps).
    config.crossChainConfig = CrossChainConfig(
        defaultSlippageBps: 50,
        defaultTargetOverpayBps: nil
    )
    // ANCHOR_END: cross-chain-config
    print("Config: \(config)")
}

func configureProxy() async throws {
    // ANCHOR: config-proxy
    var config = defaultConfig(network: Network.mainnet)
    config.apiKey = "<breez api key>"

    // Route the SDK's connections through a SOCKS5 proxy, such as a local Tor
    // daemon. Set username and password together for proxies that require
    // RFC 1929 authentication.
    config.proxy = ProxyConfig(
        host: "127.0.0.1",
        port: 9050,
        username: nil,
        password: nil
    )
    // ANCHOR_END: config-proxy
    print("Config: \(config)")
}
