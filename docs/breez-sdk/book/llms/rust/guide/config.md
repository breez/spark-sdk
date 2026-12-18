# Custom configuration

The SDK supports various configuration options to customize its behavior. During [initialization](./initializing.md#basic-initialization), you must provide a configuration object, which we recommend creating by modifying the default configuration. This page describes the available configuration options.

## Max deposit claim fee

Receiving Bitcoin payments through on-chain deposits may involve fees. This option controls automatic claiming of incoming funds: the SDK claims a deposit when the required fees fit the configured threshold. Its on-chain part, `onchain`, is one of:

- Absolute fee amount in sats
- Feerate in sats/vbyte
- Fastest network recommended fee at the time of claim, with a leeway in sats/vbyte

On top of it, `proportional_ppm` can allow a share of the deposit amount, in parts per million (1000 ppm is 0.1%). This covers a provider fee that grows with the deposit, which the on-chain part alone cannot: without it, a large deposit can exceed the ceiling even when on-chain fees are low. `fixed_sats` adds a fixed number of sats on top of the on-chain part, to allow for a flat provider fee, for example a ceiling of 1 sat/vbyte plus 500 sats. It counts toward every claim, early ones included.

You can also disable automatic claiming entirely. Deposits that are not automatically claimed require manual intervention.

By default, automatic claiming is enabled with a maximum feerate of 1 sat/vbyte plus 0.1% of the deposit amount.

This ceiling also caps what the Spark Service Provider may charge to credit a deposit before its third confirmation, through an [instant or expedited claim](./onchain_claims.md#how-deposits-are-claimed). Raising it both tolerates higher on-chain fees and lets deposits reach the balance sooner. The default is sized for the standard claim, so deposits usually wait for the standard claim at 3 confirmations until it is raised.

This ceiling applies to every deposit. A single deposit can be given [a ceiling of its own](./onchain_manual_claims.md#giving-one-deposit-its-own-max-fee), which then governs it instead.

More information can be found in the [Claiming on-chain deposits](./onchain_claims.md) page.

```rust
// Create the default config
let mut config = default_config(Network::Mainnet);
config.api_key = Some("<breez api key>".to_string());

// Disable automatic claiming
config.max_deposit_claim_fee = None;

// Set a maximum feerate of 10 sat/vB plus 500 sats, plus 0.1% of the deposit amount
config.max_deposit_claim_fee = Some(MaxFee {
    onchain: MaxOnchainFee::Rate { sat_per_vbyte: 10 },
    proportional_ppm: Some(1_000),
    fixed_sats: Some(500),
});

// Set a maximum fee of 1000 sat
config.max_deposit_claim_fee = Some(MaxFee {
    onchain: MaxOnchainFee::Fixed { amount: 1000 },
    proportional_ppm: None,
    fixed_sats: None,
});

// Set the maximum fee to the fastest network recommended fee at the time of claim
// with a leeway of 1 sats/vbyte
config.max_deposit_claim_fee = Some(MaxFee {
    onchain: MaxOnchainFee::NetworkRecommended {
        leeway_sat_per_vbyte: 1,
    },
    proportional_ppm: None,
    fixed_sats: None,
});
```



## Synchronization interval

The SDK performs regular background synchronization to check for payment status updates. You can configure how often this synchronization occurs.

The synchronization process is used to detect some payment status updates that are not detected in real-time through event streams.

A shorter synchronization interval provides more responsive detection of payment updates but increases resource usage and may trigger API rate limits. The default interval balances responsiveness with resource efficiency for most use cases.

## Background tasks enabled

Master switch for all per-instance background tasks. Defaults to `true`, which is the right choice for mobile and single-instance deployments: the SDK runs its periodic sync, real-time sync client, lightning-address recovery, spark private-mode init, leaf and token-output optimizers, the spark-wallet background processor, the [unilateral exit data](#unilateral-exit-data) collector, and the flashnet conversion refunder.

Set to `false` for multi-tenant server deployments where the SDK is built per request and the host orchestrates sync, claiming, and event delivery (typically via webhooks) explicitly. No background work is started; explicit operations such as `sync_wallet`, `claim_deposit`, `list_unclaimed_deposits`, `refund_deposit`, and `refund_pending_conversions` continue to work and are the intended entry points in this mode.

The recommended way to opt in is `default_server_config`, which returns the same `Config` as `default_config` with this flag flipped off. See [Multi-user configuration](./server_mode.md) for the lifecycle pattern and shared-infrastructure wiring. A single long-lived wallet on a server does **not** want this flag: see [Treasury configuration](./treasury.md). Configuring this field directly is supported if you build your `Config` another way:

```rust
// Server-mode profile: equivalent to default_server_config(Network::Mainnet).
// Recommended when you build the SDK per request in a multi-tenant server
// deployment. See the "Server mode" page for the full profile.
let mut config = default_config(Network::Mainnet);
config.background_tasks_enabled = false;
```



**Developer note**

When this flag is `false`, related per-field options whose backing service is gated off must be in their inactive shape:

- [`real_time_sync_server_url`](#real-time-sync-server-url) must be `None`.
- [`leaf_optimization_config.auto_enabled`](#optimization-configuration) must be `false`.
- [`token_optimization_config.auto_enabled`](#optimization-configuration) must be `false`.

The SDK rejects builds that leave any of them in their active shape with an invalid-input error. `default_server_config` sets these compatible values automatically.

## LNURL Domain

The LNURL domain to be used for receiving LNURL and Lightning address payments. By default, the [Breez LNURL server](https://github.com/breez/spark-sdk/tree/main/crates/breez-sdk/lnurl) instance will be used. You may configure a different domain, or set no domain to disable receiving payments using LNURL. For more information, see [Receiving payments using LNURL-Pay](./receive_lnurl_pay.md).

## Prefer Spark over Lightning

When enabled, the SDK will settle Lightning invoice payments using the Spark protocol instead of Lightning where possible. It's not recommended to enable it because of the following trade-offs:

- **Sending:** No proof of payment (no Lightning preimage). Invoice metadata (the invoice itself, its description) is not persisted with the payment.
- **Receiving:** The SDK [embeds a Spark address](https://docs.spark.money/api-reference/wallet/create-lightning-invoice) in the invoice's fallback field. If the payer uses this Spark address, the received payment cannot be linked back to the invoice.

## External input parsing

The SDK's parsing module can be extended by providing external parsers that are used when input is not recognized. Some [default external parsers](./parse.md#default-external-parsers) are provided but can be disabled. You can add new external parsers as described in [Configuring external parsers](./parse.md#configuring-external-parsers).

## Real-time sync server URL

The SDK synchronizes user data across different SDK instances using a [real-time synchronization server](https://github.com/breez/data-sync). By default, a Breez instance will be used, but you may configure a different instance by providing its URL, or disable it entirely by providing no URL.

## Private mode enabled by default

Configures whether the Spark private mode should be enabled by default. By default, it is enabled. When enabled, the Spark private mode will be enabled on the first initialization of the SDK. If disabled, no changes will be made to the Spark private mode.

```rust
// Disable Spark private mode by default
let mut config = default_config(Network::Mainnet);
config.private_enabled_default = false;
```



**Developer note**

This configuration option is only relevant when the SDK is initialized for the first time. To update the user settings after that, or to explicitly disable the Spark private mode, see the [User settings](./user_settings.md) page.

## Unilateral exit data

Whether the SDK collects the data a [unilateral exit](./recover_funds.md) needs automatically, as funds arrive. Defaults to `true`.

An exit is built from each leaf's chain of pre-signed transactions. Holding that chain locally is what lets an exit be prepared and built when the Spark operators are unreachable, so a leaf is only exitable that way once its chain has been collected. Collection runs after an operation finishes rather than during it, which keeps it off the critical path of a payment. Freshly received funds are therefore briefly not yet exitable, for roughly one round trip to the operators.

Set it to `false` when a collection behind every operation costs more than it is worth, on a busy wallet holding many leaves, or where bandwidth matters more than being able to recover funds without the operators. See [Treasury configuration](./treasury.md) for when that trade is worth making.

The flag governs only the automatic collection. `sync_wallet` collects the missing data regardless of it and returns once that is done, so **with the automatic collection off, an explicit sync is what keeps the data current**. A leaf whose chain the operators will not complete stays un-exitable until a later attempt succeeds, so a successful sync means the collection ran, not that every leaf is now exitable.

## Watchtower fee ladder

Whether the SDK pre-signs the transactions that protect your funds on-chain at a range of fees.

While you are offline, the Spark operators watch the chain for anyone trying to exit an outdated state of your balance, and broadcast your own pre-signed transactions to defend it. With a fee ladder they can pick the fee the network needs at that moment, so the defense holds when on-chain fees are high. Without one, it pays a fixed fee and can fall behind in a fee spike.

The ladder is on unless you set `watchtower_fee_ladder_enabled` to false. It is not supported with a remote signer, one whose `is_remote` returns true, such as [Turnkey](./turnkey.md). There it stays off, and setting it to true fails to connect. A [custom signer](./external_signer.md#implementing-a-custom-signer) that returns false signs the ladder: up to 24 extra signatures for each leaf it receives, and for each renewal of a leaf's refund timelock.

## Optimization configuration

The SDK can automatically optimize both the Spark leaf set and a token's
output set. Leaf optimization and token-output optimization are configured
independently.

### Leaf optimization

Leaf optimization maximizes unilateral exit efficiency or increases payment speed. Fewer, larger leaves allow more funds to be exited unilaterally, while having more leaves enables payments without requiring swaps, improving payment speed.

- **Automatic optimization enabled**: whether leaf optimization runs automatically when a payment is sent or received. Enabled by default.
- **Multiplicity**: the desired multiplicity for the leaf set. Default value is 1. Setting it to 0 fully optimizes for unilateral exit efficiency. Setting it to a value greater than 0 also optimizes for payment speed, with higher values prioritizing payment speed more aggressively at the cost of higher unilateral exit fees. Values above 5 are intended for high-throughput server environments that require maximum TPS and are not recommended for end-user wallets.

See [Custom leaf optimization](./optimize.md) for more information and recommendations on how to configure leaf optimization.

### Token-output optimization

Token-output optimization automatically consolidates a token's available outputs to keep the output set small while preserving enough distinct outputs for concurrent sends.

- **Automatic optimization enabled**: whether token-output consolidation runs automatically. Enabled by default.
- **Target output count**: the number of token outputs to produce when consolidation fires. Instead of collapsing a token's outputs into a single output (which would serialize subsequent sends), the SDK splits the consolidated balance across this many outputs of roughly equal value. Higher values preserve concurrency for parallel sends at the cost of a slightly larger output set. Must be at least 1 and strictly less than the minimum outputs threshold. Default value is 5.
- **Minimum outputs threshold**: the output count that triggers per-token auto-consolidation. Consolidation runs for a token once its available output count exceeds this value. Must be greater than 1. Default value is 50.

```rust
let mut config = default_config(Network::Mainnet);
config.leaf_optimization_config = LeafOptimizationConfig {
    auto_enabled: true,
    multiplicity: 1,
};
config.token_optimization_config = TokenOptimizationConfig {
    auto_enabled: true,
    target_output_count: 5,
    min_outputs_threshold: 50,
};
```



## Spark environment configuration

The SDK comes pre-configured for the default Spark operator network. For advanced use cases such as connecting to alternative Spark deployments (e.g. dev or staging environments), you can override the operator pool, service provider, threshold, and token withdrawal settings by providing a custom Spark configuration.

The configuration requires:

- **Signing operators**: The set of Spark operators with their identifiers, gRPC addresses, and identity public keys.
- **Coordinator identifier**: Which operator acts as the coordinator.
- **Threshold**: The FROST signing threshold (e.g. 2-of-3).
- **SSP configuration**: The Service Provider's base URL, identity public key, and optionally a custom GraphQL schema endpoint path.
- **Token withdrawal settings**: Expected bond amount and relative block locktime for token withdrawals.

```rust
let mut config = default_config(Network::Mainnet);

// Connect to a custom Spark environment
config.spark_config = Some(SparkConfig {
    coordinator_identifier: "0000000000000000000000000000000000000000000000000000000000000001"
        .to_string(),
    threshold: 2,
    signing_operators: vec![
        SparkSigningOperator {
            id: 0,
            identifier: "0000000000000000000000000000000000000000000000000000000000000001"
                .to_string(),
            address: "https://0.spark.example.com".to_string(),
            identity_public_key:
                "03acd9a5a88db102730ff83dee69d69088cc4c9d93bbee893e90fd5051b7da9651".to_string(),
            ca_cert_pem: None,
        },
        SparkSigningOperator {
            id: 1,
            identifier: "0000000000000000000000000000000000000000000000000000000000000002"
                .to_string(),
            address: "https://1.spark.example.com".to_string(),
            identity_public_key:
                "02d2d103cacb1d6355efeab27637c74484e2a7459e49110c3fe885210369782e23".to_string(),
            ca_cert_pem: None,
        },
        SparkSigningOperator {
            id: 2,
            identifier: "0000000000000000000000000000000000000000000000000000000000000003"
                .to_string(),
            address: "https://2.spark.example.com".to_string(),
            identity_public_key:
                "0350f07ffc21bfd59d31e0a7a600e2995273938444447cb9bc4c75b8a895dbb853".to_string(),
            ca_cert_pem: None,
        },
    ],
    ssp_config: SparkSspConfig {
        base_url: "https://api.example.com".to_string(),
        identity_public_key:
            "02e0b8d42c5d3b5fe4c5beb6ea796ab3bc8aaf28a3d3195407482c67e0b58228a5".to_string(),
        schema_endpoint: Some("graphql/spark/rc".to_string()),
    },
    expected_withdraw_bond_sats: 10_000,
    expected_withdraw_relative_block_locktime: 1_000,
    max_token_transaction_inputs: None,
});
```



**Developer note**

This is an advanced configuration option intended for Spark operators and developers working with custom Spark deployments. Most integrators should use the default configuration.

## Maximum concurrent claims

Controls how many pending Spark transfers can be claimed in parallel. The default value of 4 provides a good balance between throughput and resource usage for most applications.

For server environments or applications that receive a high volume of incoming payments, increasing this value can further improve throughput by processing more claims concurrently.

**Default**: 4

**Recommendation**: The default value works well for most applications. Server applications handling many simultaneous incoming payments may benefit from higher values (e.g., 8-16), depending on their infrastructure capacity. End-user wallets with limited resources may reduce this to 1-2.

## Stable balance configuration

The SDK can convert Bitcoin to a stable token on receive and vice versa on send, protecting against price volatility. Configure the available tokens, default behavior, conversion threshold, and slippage tolerance. See the [Stable balance](./stable_balance.md) guide for full details.

```rust
let mut config = default_config(Network::Mainnet);

// Enable stable balance with USDB conversion
config.stable_balance_config = Some(StableBalanceConfig {
    tokens: vec![StableBalanceToken {
        label: "USDB".to_string(),
        token_identifier: "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87"
            .to_string(),
    }],
    default_active_label: Some("USDB".to_string()),
    threshold_sats: None,
    max_slippage_bps: None,
});
```



## SOCKS5 proxy

Routes the connections the SDK opens through a SOCKS5 proxy, such as a local Tor daemon. Hostnames are resolved by the proxy rather than locally, and a connection that cannot be established through it fails rather than falling back to a direct one. Unset (the default) connects directly. Not supported on WASM. See the [SOCKS5 proxy](./proxy.md) page for what is covered and which combinations are rejected.

```rust
let mut config = default_config(Network::Mainnet);
config.api_key = Some("<breez api key>".to_string());

// Route the SDK's connections through a SOCKS5 proxy, such as a local Tor
// daemon. Set username and password together for proxies that require
// RFC 1929 authentication.
config.proxy = Some(ProxyConfig {
    host: "127.0.0.1".to_string(),
    port: 9050,
    username: None,
    password: None,
});
```



## USDC/USDT

USDC/USDT (send and receive) requires explicit opt-in: `default_config` leaves `cross_chain_config` unset. Set it to a default `CrossChainConfig` to enable the feature, or to your own to override the slippage default. While it is unset, the cross-chain calls fail with `SdkError::CrossChainDisabled`. The SDK only returns routes whose destination is USDC or USDT on a supported chain.

Constraints:

- **Mainnet only**: `validate` rejects a set `cross_chain_config` on any network other than mainnet.
- **Background tasks required**: both providers run background monitors that reconcile delivery status onto the local payment row, so `cross_chain_config` is incompatible with `background_tasks_enabled` disabled. `default_server_config` leaves the field unset for this reason.

```rust
let mut config = default_config(Network::Mainnet);
config.api_key = Some("<breez api key>".to_string());

// Set to enable cross-chain payments. Slippage override is optional (10 to 500 bps).
config.cross_chain_config = Some(CrossChainConfig {
    default_slippage_bps: Some(50),
    default_target_overpay_bps: None,
});
```



The `default_slippage_bps` field sets the per-instance slippage default applied when the per-request `max_slippage_bps` is unset. It must be in the 10 to 500 basis-point range; when `default_slippage_bps` itself is unset, the SDK falls back to a built-in default of 100 bps (1%).

The `default_target_overpay_bps` field sets the overpay added to a payment when fees are excluded, so a price move doesn't leave the recipient short. The recipient receives it. It must be in the 0 to 500 bps range, and 0 turns it off. When it is unset, the SDK falls back to 15 bps. A request's own `target_overpay_bps` takes precedence where the request has one.

See [USDC/USDT](./cross_chain.md) for the provider lineup, status lifecycle, retry-safety semantics, and limitations.
