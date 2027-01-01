# Multi-user configuration

This is the configuration for a service that holds **a wallet per user**: one process hosts many wallets and builds a short-lived SDK instance per request. The SDK is used as a library: the host drives sync, claiming and event delivery (typically via webhooks) explicitly, so each per-request SDK stays cheap and returns fresh state.

Use this configuration when:

- You run the SDK behind an HTTP/gRPC service that handles many wallets in the same process.
- Each request builds the SDK, performs one operation, and disconnects.
- Background work that makes sense for a long-lived mobile client (periodic sync, real-time sync, leaf optimization, lightning-address recovery) would be wasted on a per-request lifecycle.

If you're building a mobile or desktop wallet, stay on the [default configuration](initializing.md): this configuration disables features your app relies on. For a single wallet your own service owns, see [Treasury configuration](treasury.md), which is a standard deployment.

When the server must not be able to send payments on its own, this configuration pairs with [Client signing](client_signing.md): the user reviews and signs each payment on their side, and the build and publish steps are stateless, so they fit the per-request lifecycle.

## Storage

Use the [PostgreSQL](customizing.md#with-postgres-backend) or [MySQL](customizing.md#with-mysql-backend) backend in this configuration. Both keep every user's wallet in one database and separate them by the wallet's identity public key.

Each SDK built with its own PostgreSQL or MySQL storage opens its own pool. To build per request, set the storage once on a [Shared SDK Context](customizing.md#with-shared-context) instead of on each builder.

**Developer note**

Do not use the default file-based storage (`with_default_storage`) to hold more than one user's wallet. It is meant for apps with a single wallet, such as a mobile or desktop wallet.

## Selecting the configuration

**Note:** React Native and Flutter build apps rather than services, so the examples on this page do not cover them.

Build the config with `default_server_config` instead of `default_config`:

```rust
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
```



`default_server_config` returns the same `Config` as `default_config` with [`background_tasks_enabled`](./config.md#background-tasks-enabled) set to `false` and the fields whose background services are gated off ([`real_time_sync_server_url`](./config.md#real-time-sync-server-url), [`leaf_optimization_config.auto_enabled`](./config.md#optimization-configuration), and [`token_optimization_config.auto_enabled`](./config.md#optimization-configuration)) reset to their inactive shape. The SDK rejects builds that leave those fields in their active shape while `background_tasks_enabled` is `false`, so prefer this preset over flipping the flag by hand.

This configuration usually pairs with **shared infrastructure** across SDK instances. See [Customizing the SDK](customizing.md) and the [Shared infrastructure](#shared-infrastructure) section below for the exact wiring.

## What is turned off

None of the following per-instance background work is started when `background_tasks_enabled` is `false`:

- **Periodic sync loop**: the SDK does not auto-sync with the Spark network.
- **Real-time sync client**: no WebSocket subscription to the [real-time sync server](./config.md#real-time-sync-server-url).
- **Spark wallet background processor**: no operator-event subscription, leaf optimizer, or token-output optimizer.
- **Unilateral exit data collector** does not run, so the data a [unilateral exit](recover_funds.md) needs is not collected in the background. `sync_wallet` collects it instead; see below.
- **Lightning-address recovery**: the SDK does not refresh the registered lightning address on startup.
- **Spark private-mode init**: the [`private_enabled_default`](./config.md#private-mode-enabled-by-default) preset is **not** applied automatically on first startup; you must opt in once via `update_user_settings` (see [User settings](user_settings.md)).
- **Flashnet conversion refunder**: no periodic pass that settles token conversions still in progress.
- **Cash App purchases**: `buy_bitcoin` with `BuyBitcoinRequest::CashApp` returns an error, because a background monitor tracks the order until its funds arrive.
- **Stable Balance** is not supported in this configuration because its conversion worker is a background service. Do not rely on automatic Bitcoin-to-token conversion on receive, activation/deactivation conversion, or other Stable Balance background behavior in this configuration.

Explicit operations such as `sync_wallet`, `claim_deposit`, `list_unclaimed_deposits`, `refund_deposit`, and `refund_pending_conversions` continue to work and are the intended entry points in this configuration.

## Driving the SDK explicitly

Because nothing runs in the background, the host is responsible for calling the operations that the SDK would otherwise schedule itself. In practice there are only three things to drive, plus one one-time setup per wallet:

### Sync

Call `sync_wallet` **only when an external event tells you the wallet state has changed**. The two common cases:

1. **A webhook fires for an incoming payment**: a Lightning receive completes, an on-chain deposit confirms, an incoming Spark transfer lands. Run `sync_wallet()` from the webhook handler so the wallet picks up the new state before downstream consumers (balance reads, payment lists, etc.) need it.
2. **You explicitly need to reconcile state**: e.g. a periodic reconciliation job for a specific wallet, or a manual admin action. This is rare in practice; the webhook path covers the steady state.

**Do not** call `sync_wallet` from user-facing request handlers (e.g. a `GET /balance` endpoint) as a precaution: it's a network round-trip to operators and is not needed if your webhooks are wired up. `get_info` reads from the local tree store directly and is the right primitive for read paths.

A Lightning payment that `send_payment` returned as pending because the request to the Spark service provider failed is not retried in the background here. Repeat the send with the same idempotency key, or call `sync_wallet`: either makes the request again.

The `SdkEvent::Synced` event pattern documented in [Listening to events](events.md) is **not available** in this configuration: the SDK has no background subscriber to emit it. Treat `sync_wallet` as the synchronous primitive instead.

`sync_wallet` is also what keeps [unilateral exit](recover_funds.md) possible here. The data that makes a leaf exitable without the Spark operators is normally collected by a background task, which does not exist in this configuration, so the sync collects it instead: any leaf still missing a chain is attempted before the sync returns. Every sync pays a scan of the stored leaves for this, plus a round trip to the operators on the syncs that find leaves needing one.

If a process stops while `optimize_leaves` is running, the funds of the swap it was making cannot be spent. Call `sync_wallet` for that wallet once the process is running again: the first sync after a start finishes a swap that went through. If the funds are still blocked, call `sync_wallet` once more when 5 minutes have passed since the stop, which frees them.

### Claiming on-chain deposits

SDKs in this configuration do not run the periodic deposit detection and claim sweep that the default configuration runs. When your webhook or chain watcher observes a relevant on-chain deposit, handle it explicitly:

- Call `sync_wallet` to run the SDK's deposit sync and automatic claim logic using your configured [`max_deposit_claim_fee`](./config.md#max-deposit-claim-fee).
- If your backend already knows the deposit outpoint and wants to drive a specific claim, call `claim_deposit` for that `txid`/`vout`.

The standard claim flow documented in [Claiming on-chain deposits](onchain_claims.md) applies.

### Stable Balance

Stable Balance is not available in this configuration. The feature depends on the client runtime's background conversion worker, so these SDKs will not automatically convert received Bitcoin to the active stable token and will not process Stable Balance activation/deactivation conversions in the background.

If [`stable_balance_config`](./config.md#stable-balance-configuration) is set in this configuration, SDK initialization fails with an invalid input error. Explicit token conversion flows used by payment APIs can still be used, but do not configure Stable Balance in this configuration.

### Token conversion refunds

**Only relevant if your deployment uses [token conversions](token_conversion.md).** If you don't issue or convert tokens, skip this section.

The flashnet conversion refunder doesn't run in the background here. If you do use tokens, your host needs to drive `refund_pending_conversions` per affected wallet so conversions still in progress when a call returned get recorded as delivered or refunded. One whose order has not settled after a day is marked `ConversionStatus::RefundNeeded`. A practical pattern is to track which wallets have pending conversions (e.g. by recording them when a conversion fails) and to run the refund pass for just those wallets on a cadence you control, not to spin up an SDK per wallet every minute regardless.

### One-time setup: Spark private mode

The SDK in its default configuration applies [`private_enabled_default`](./config.md#private-mode-enabled-by-default) on first startup. SDKs in this configuration do not: each per-request SDK would otherwise pay a redundant storage read to check the flag. At provisioning time (when a new wallet is first registered), call `update_user_settings` with `spark_private_mode_enabled` set to `true`. See [User settings](user_settings.md).

## Event delivery via webhooks

Without the background processor, the SDK doesn't emit `PaymentSucceeded` / `PaymentPending` / `ClaimedDeposits` events from operator activity. Deliver those signals through webhooks at your own infrastructure instead:

- [Managing webhooks](webhooks.md) describes the supported event types and registration flow.
- [Lightning Address payment notifications](lnurl_webhooks.md) covers the LNURL server's webhook for incoming LNURL payments.

A typical pipeline: webhook arrives → webhook handler builds a per-request SDK, calls `sync_wallet` or the relevant explicit operation (e.g. `claim_deposit`), disconnects.

## Lifecycle pattern

There are three shapes of interaction, depending on what triggered it.

### User-facing request handlers

Generate an invoice, send a payment, list history, etc. **Do not call `sync_wallet` here**: operations that read from local storage (`get_info`, `list_payments`, etc.) do not need a defensive sync, and a network round-trip to operators on every request adds latency without changing the answer.

```text
request in
  ↓
build SDK (default_server_config + shared infra)
  ↓
do work (receive_payment / send_payment / list_payments / …)
  ↓
disconnect()
  ↓
response out
```

```rust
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
        },
    })
    .await?;

// Always disconnect at the end of the request lifecycle to flush
// outstanding storage writes. See [Disconnecting](initializing.md).
sdk.disconnect().await?;
```



### Webhook handlers and reconciliation jobs

Anything driven by an external signal that the wallet state changed. The exact operation depends on the trigger, and they're not chained together in the same handler.

- **Incoming Lightning / Spark transfer webhook**: call `sync_wallet` so downstream reads see the new payment:

```text
webhook in  →  build SDK  →  sync_wallet()  →  disconnect()
```

- **On-chain deposit webhook** (or chain watcher): call `sync_wallet` to run the deposit sync and automatic claim sweep, or call `claim_deposit` if you want to claim a known outpoint explicitly:

```text
webhook in  →  build SDK  →  sync_wallet() / claim_deposit()  →  disconnect()
```

### One-time provisioning

When a wallet is first registered, run a one-time setup pass to apply the settings the SDK in its default configuration would otherwise apply itself on first startup, currently the [private mode preset](./config.md#private-mode-enabled-by-default):

```text
new wallet registered
  ↓
build SDK (default_server_config + shared infra)
  ↓
apply one-time user settings
  ↓
disconnect()
```

```rust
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
```



### A few notes

- **Building is cheap when infrastructure is shared.** With the shared chain service, MySQL/Postgres pool, and SSP/Connection Managers configured ([see below](#shared-infrastructure)), each per-request SDK reuses HTTP/2 connections, DB pool slots, and gRPC channels, so there's no per-request handshake to operators.
- **Always disconnect.** Even though no background loops are running, calling `disconnect` flushes outstanding storage writes and is the documented lifecycle exit. See [Disconnecting](initializing.md#disconnecting).
- **One SDK per request, not one SDK pinned to a worker thread.** The per-request build is fast enough and avoids cross-tenant state leaks.

## Shared infrastructure

This configuration normally pairs with shared resources across every per-request SDK. Each of the following is documented in [Customizing the SDK](customizing.md):

- [PostgreSQL Backend](customizing.md#with-postgres-backend) or [MySQL Backend](customizing.md#with-mysql-backend): [required](#storage) here, and shares one DB pool for storage, tree, and token stores.
- [Shared REST Chain Service](customizing.md#with-shared-rest-chain-service): one pooled HTTP client instead of one per SDK.
- [Shared SDK Context](customizing.md#with-shared-context): share the PostgreSQL or MySQL pool, the SSP HTTP client and the gRPC channels to the Spark operators across SDKs.

Pair `default_server_config` with all of these shared resources: sharing the DB pool, chain service, SSP HTTP client, and gRPC channels across SDKs is the intended deployment shape.

## Driving the `background_tasks_enabled` field directly

`default_server_config` is the recommended entry point. If you need to flip the flag on an existing config built another way, see [Background tasks enabled](./config.md#background-tasks-enabled).
