# Bridging USDC/USDT

A bridge is an order that pays a recipient from another chain or over Lightning, with no funds moving through the SDK. The payer pays the cross-chain provider, and the provider delivers to the recipient: a Spark address, a Lightning address, or a USDC/USDT address on another chain. A bridge paid over Lightning can also deliver a chain's [native coin, or Bitcoin on-chain](#native-coins-and-bitcoin).

Bridging suits a server that facilitates payments: it needs only your API key, no seed and no storage.

## Getting a bridging client

Build a `BridgingClient` from your API key with `new_bridging_client`. Keep it for the life of your process: it caches the provider's routes and prices between calls.

### Rust

```rust
let config = default_bridging_config("<your api key>".to_string());
let client = new_bridging_client(config).await?;
```

### Swift

```swift
let config = defaultBridgingConfig(apiKey: "<your api key>")
let client = try await newBridgingClient(config: config)
```

### Kotlin

```kotlin
val config = defaultBridgingConfig("<your api key>")
val client = newBridgingClient(config)
```

### C#

```csharp
var config = BreezSdkSparkMethods.DefaultBridgingConfig(apiKey: "<your api key>");
var client = await BreezSdkSparkMethods.NewBridgingClient(config: config);
```

### Javascript (Wasm)

```typescript
const config = defaultBridgingConfig('<your api key>')
const client = await newBridgingClient(config)
```

### React Native

```typescript
const config = defaultBridgingConfig('<your api key>')
const client = await newBridgingClient(config)
```

### Flutter

```dart
BridgingConfig config = defaultBridgingConfig(apiKey: "<your api key>");
BridgingClient client = await newBridgingClient(config: config);
```

### Python

```python
config = default_bridging_config(api_key="<your api key>")
try:
    client = await new_bridging_client(config=config)
except Exception as error:
    logging.error(error)
    raise
```

### Go

```go
config := breez_sdk_spark.DefaultBridgingConfig("<your api key>")
client, err := breez_sdk_spark.NewBridgingClient(config)
if err != nil {
	return nil, err
}
```



An app that already runs the SDK, including in [server mode](./server_mode.md), can get a client from it instead. The client shares the SDK's API key, and its [cross-chain settings](./config.md#usdc-usdt) when they are set. Bridging doesn't need cross-chain payments enabled.

### Rust

```rust
let client = sdk.get_bridging_client()?;
```

### Swift

```swift
let client = try sdk.getBridgingClient()
```

### Kotlin

```kotlin
val client = sdk.getBridgingClient()
```

### C#

```csharp
var client = sdk.GetBridgingClient();
```

### Javascript (Wasm)

```typescript
const client = sdk.getBridgingClient()
```

### React Native

```typescript
const client = sdk.getBridgingClient()
```

### Flutter

```dart
BridgingClient client = sdk.getBridgingClient();
```

### Python

```python
try:
    client = sdk.get_bridging_client()
except Exception as error:
    logging.error(error)
    raise
```

### Go

```go
client, err := sdk.GetBridgingClient()
if err != nil {
	return nil, err
}
```



## Creating a bridge

1. List the routes that can pay the `recipient` with `get_routes`. Each `BridgeRoutePair` has a `source`, what the payer pays, and a `destination`, what the recipient receives. Pick one by the `asset` and `chain` of its sides.
2. Call `create_bridge` with the same recipient, the route, the amount and, when needed, the payer's [refund address](#refund-address).
3. Show the payer the returned `payment_request`, and store the `bridge_id` and `status_token` to look up the status later. The [response](#response-fields) also carries the deposit and the expected delivery.

### Rust

```rust
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
let recipient = "<recipient>".to_string();

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
let routes = client
    .get_routes(GetBridgeRoutesRequest {
        recipient: recipient.clone(),
    })
    .await?
    .routes;
let route = routes
    .into_iter()
    .find(|r| r.source.asset == "USDC" && r.source.chain == "base")
    .ok_or_else(|| anyhow::anyhow!("No route from USDC on Base"))?;

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
let response = client
    .create_bridge(CreateBridgeRequest {
        recipient,
        route,
        amount: Some(10_000_000),
        // Required to pay a Lightning address.
        refund_address: Some("<payer address on Base>".to_string()),
        fee_policy: None,
        max_slippage_bps: None,
    })
    .await?;

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
info!("Pay with: {}", response.payment_request);
info!("Bridge id: {}", response.bridge_id);
```

### Swift

```swift
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
let recipient = "<recipient>"

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
let routes = try await client.getRoutes(
    request: GetBridgeRoutesRequest(recipient: recipient)
).routes
guard
    let route = routes.first(where: {
        $0.source.asset == "USDC" && $0.source.chain == "base"
    })
else {
    throw NSError(domain: "Bridging", code: 1)
}

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
let response = try await client.createBridge(
    request: CreateBridgeRequest(
        recipient: recipient,
        route: route,
        amount: BInt(10_000_000),
        // Required to pay a Lightning address.
        refundAddress: "<payer address on Base>",
        feePolicy: nil,
        maxSlippageBps: nil
    ))

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
print("Pay with: \(response.paymentRequest)")
print("Bridge id: \(response.bridgeId)")
```

### Kotlin

```kotlin
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
val recipient = "<recipient>"

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
val routes = client.getRoutes(GetBridgeRoutesRequest(recipient = recipient)).routes
val route = routes.find { it.source.asset == "USDC" && it.source.chain == "base" }
    ?: throw IllegalArgumentException("No route from USDC on Base")

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
val response = client.createBridge(
    CreateBridgeRequest(
        recipient = recipient,
        route = route,
        amount = BigInteger.fromLong(10_000_000L),
        // Required to pay a Lightning address.
        refundAddress = "<payer address on Base>",
        feePolicy = null,
        maxSlippageBps = null,
    )
)

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
// Log.v("Breez", "Pay with: ${response.paymentRequest}")
// Log.v("Breez", "Bridge id: ${response.bridgeId}")
```

### C#

```csharp
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
var recipient = "<recipient>";

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
var routes = (await client.GetRoutes(
    request: new GetBridgeRoutesRequest(recipient: recipient)
)).routes;
var route = routes.First(
    r => r.source.asset == "USDC" && r.source.chain == "base"
);

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
var request = new CreateBridgeRequest(
    recipient: recipient,
    route: route,
    amount: new BigInteger(10_000_000),
    // Required to pay a Lightning address.
    refundAddress: "<payer address on Base>",
    feePolicy: null,
    maxSlippageBps: null
);
var response = await client.CreateBridge(request: request);

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
Console.WriteLine($"Pay with: {response.paymentRequest}");
Console.WriteLine($"Bridge id: {response.bridgeId}");
```

### Javascript (Wasm)

```typescript
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
const recipient = '<recipient>'

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
const { routes } = await client.getRoutes({ recipient })
const route = routes.find((r) => r.source.asset === 'USDC' && r.source.chain === 'base')
if (route === undefined) {
  throw new Error('No route from USDC on Base')
}

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
const response = await client.createBridge({
  recipient,
  route,
  amount: BigInt(10_000_000),
  // Required to pay a Lightning address.
  refundAddress: '<payer address on Base>',
  feePolicy: undefined,
  maxSlippageBps: undefined
})

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
console.log(`Pay with: ${response.paymentRequest}`)
console.log(`Bridge id: ${response.bridgeId}`)
```

### React Native

```typescript
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
const recipient = '<recipient>'

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
const { routes } = await client.getRoutes({ recipient })
const route = routes.find((r) => r.source.asset === 'USDC' && r.source.chain === 'base')
if (route === undefined) {
  throw new Error('No route from USDC on Base')
}

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
const response = await client.createBridge({
  recipient,
  route,
  amount: BigInt(10_000_000),
  // Required to pay a Lightning address.
  refundAddress: '<payer address on Base>',
  feePolicy: undefined,
  maxSlippageBps: undefined
})

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
console.log(`Pay with: ${response.paymentRequest}`)
console.log(`Bridge id: ${response.bridgeId}`)
```

### Flutter

```dart
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
String recipient = "<recipient>";

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
final routesResponse = await client.getRoutes(
  request: GetBridgeRoutesRequest(recipient: recipient),
);
BridgeRoutePair route = routesResponse.routes.firstWhere(
  (r) => r.source.asset == "USDC" && r.source.chain == "base",
);

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
final response = await client.createBridge(
  request: CreateBridgeRequest(
    recipient: recipient,
    route: route,
    amount: BigInt.from(10000000),
    // Required to pay a Lightning address.
    refundAddress: "<payer address on Base>",
    feePolicy: null,
    maxSlippageBps: null,
  ),
);

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
print("Pay with: ${response.paymentRequest}");
print("Bridge id: ${response.bridgeId}");
```

### Python

```python
try:
    # Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
    # address.
    recipient = "<recipient>"

    # List the routes that pay them and pick what the payer pays in, e.g.
    # USDC on Base.
    routes_response = await client.get_routes(
        request=GetBridgeRoutesRequest(recipient=recipient)
    )
    route = next(
        (
            r
            for r in routes_response.routes
            if r.source.asset == "USDC" and r.source.chain == "base"
        ),
        None,
    )
    if route is None:
        raise ValueError("No route from USDC on Base")

    # Ask for $10. The amount is in the recipient's stablecoin when they are
    # paid in one, the payer's otherwise (6 decimals for USDC). The deposit
    # is refunded to the payer's address if the recipient can't be paid.
    request = CreateBridgeRequest(
        recipient=recipient,
        route=route,
        amount=10_000_000,
        # Required to pay a Lightning address.
        refund_address="<payer address on Base>",
        fee_policy=None,
        max_slippage_bps=None,
    )
    response = await client.create_bridge(request=request)

    # Show the payer what to pay, and store the bridge id and status token to
    # look up the status later.
    logging.debug(f"Pay with: {response.payment_request}")
    logging.debug(f"Bridge id: {response.bridge_id}")
except Exception as error:
    logging.error(error)
    raise
```

### Go

```go
// Who to pay: a Spark address, a Lightning address or an EVM/Solana/Tron
// address.
recipient := "<recipient>"

// List the routes that pay them and pick what the payer pays in, e.g.
// USDC on Base.
routesResponse, err := client.GetRoutes(breez_sdk_spark.GetBridgeRoutesRequest{
	Recipient: recipient,
})
if err != nil {
	return err
}
routes := routesResponse.Routes
var route *breez_sdk_spark.BridgeRoutePair
for i := range routes {
	if routes[i].Source.Asset == "USDC" && routes[i].Source.Chain == "base" {
		route = &routes[i]
		break
	}
}
if route == nil {
	return errors.New("no route from USDC on Base")
}

// Ask for $10. The amount is in the recipient's stablecoin when they are
// paid in one, the payer's otherwise (6 decimals for USDC). The deposit is
// refunded to the payer's address if the recipient can't be paid.
refundAddress := "<payer address on Base>"
amount := new(big.Int).SetInt64(10_000_000)
response, err := client.CreateBridge(breez_sdk_spark.CreateBridgeRequest{
	Recipient: recipient,
	Route:     *route,
	Amount:    &amount,
	// Required to pay a Lightning address.
	RefundAddress:  &refundAddress,
	FeePolicy:      nil,
	MaxSlippageBps: nil,
})
if err != nil {
	return err
}

// Show the payer what to pay, and store the bridge id and status token to
// look up the status later.
log.Printf("Pay with: %s", response.PaymentRequest)
log.Printf("Bridge id: %s", response.BridgeId)
```



When a Cash App user pays, use [`bridge_from_cash_app`](#from-cash-app) instead.

### Recipients

| Recipient | Payer pays from | Recipient receives |
| --------- | --------------- | ------------------ |
| Spark address | USDC/USDT on another chain | Bitcoin, or a stablecoin token such as USDB |
| Lightning address, including a Cash App `$cashtag` | USDC/USDT on another chain | Bitcoin over Lightning |
| USDC/USDT address on another chain | Lightning, or USDC/USDT on any chain | USDC/USDT on that chain |
| Address on another chain | Lightning | That chain's [native coin](#native-coins-and-bitcoin) |
| Bitcoin address | Lightning | Bitcoin on-chain |

Pass the recipient as you have it: a Spark address, a Lightning address or `$cashtag`, a Bitcoin address or BIP21 URI, or an address or [payment URI](./cross_chain.md) (EIP-681, Solana Pay or Tron) on another chain. A recipient that can't be bridged fails with `SdkError::InvalidInput`.

Routes move USD stablecoins and Bitcoin. A payer on Lightning can also pay a [native coin](#native-coins-and-bitcoin). For a recipient on another chain, the address decides which routes apply: an EVM address is paid on any EVM chain, unless it names a chain or token (as an EIP-681 URI does). That can be hundreds of routes, so filter them by the sources you accept and by the `destination` `asset`.

### Amount and fees

The `amount` is in the base units of the side the route's `amount_side` names, per that side's `BridgeRoutePairSide.decimals`:

- `BridgeAmountSide::Destination`: the stablecoin the recipient receives.
- `BridgeAmountSide::Source`: what the payer pays. That's the stablecoin they deposit when the recipient receives Bitcoin on Spark or Lightning, and sats when they pay over Lightning for a native coin or Bitcoin on-chain.

A stablecoin amount at parity is the USD value: `1_000_000` is 1 USDC (6 decimals), about $1. USDC and USDT on BNB Chain have 18 decimals.

When the recipient's URI requests an amount of a stablecoin, each route paying that stablecoin carries it in `BridgeRoutePair.requested_amount`, in the `destination` base units. Leave the `amount` unset to pay it, with fees on top. `FeePolicy::FeesIncluded` is not compatible with a requested amount, and setting an amount pays that instead. A native-coin amount, such as SOL or ETH, sets none, since those routes take the amount in sats.

`fee_policy` decides who absorbs the provider fee. `FeePolicy::FeesExcluded` (the default) adds it on top of what the payer pays, and `FeePolicy::FeesIncluded` takes it out of the amount. The fee includes your [partner fee](./cross_chain_partner_fees.md) if you set one.

With `FeePolicy::FeesExcluded`, the payer also pays a small [overpay](./config.md#usdc-usdt), which the recipient receives.

### Refund address

When the payer pays from another chain, `refund_address` is their address on that chain. If the recipient can't be paid, the provider refunds the payment there. It must belong to the `source` chain's family, e.g. an EVM `0x...` address for USDC on Base.

When the payer pays over Lightning, it's a Lightning address, Cash App `$cashtag` or amountless BOLT11 invoice, refunded if the payment fails before the swap. An invoice must not expire before the bridge's `expires_at`, and must still be valid when the refund is paid. Anything else is rejected with `SdkError::InvalidInput`.

It's required to pay a Lightning address, and recommended otherwise. Without one, the provider refunds a deposit from another chain to the address it came from, but only when that is safe, and a payment over Lightning can't be refunded automatically.

**Developer note**

A refund address is required when the payer sends from an exchange. Exchanges send from shared addresses, which the provider never refunds to, so without one a deposit it can't deliver waits for manual recovery. It is also advised for deposits from BSC and Tron.

### Response fields

`CreateBridgeResponse` carries what the payer pays, the quote, and what [tracks the bridge](#tracking-a-bridge):

| Field | Meaning |
| ----- | ------- |
| `bridge_id` | Identifies the bridge. Store it to look its status up. |
| `status_token` | Pass it to `get_bridge_status` with the `bridge_id`. |
| `payment_request` | What the payer pays: an EIP-681 URI on EVM chains, a BOLT11 invoice over Lightning ([a Cash App link](#from-cash-app) from `bridge_from_cash_app`), otherwise the bare deposit address. |
| `info.deposit_address` | The deposit address on the source chain, or the BOLT11 invoice over Lightning. |
| `info.deposit_amount` | The amount the payer pays, in the source asset's base units (sats over Lightning). |
| `info.expected_received_amount` | The amount the recipient is expected to receive, in `info.destination_asset` base units (sats for Bitcoin, wei for ETH). |
| `info.destination_asset` | The asset the recipient receives, e.g. `USDC`, `USDB`, `BTC` or `ETH`. |
| `info.token_identifier` | The Spark token identifier when the recipient receives a Spark token such as USDB. |
| `info.service_fee_amount` | Provider fee, including your [partner fee](./cross_chain_partner_fees.md) if you set one, in `info.service_fee_asset` units. |
| `info.service_fee_asset` | Denomination of the fee. Absent means the fee is in sats. |
| `info.service_fee_asset_decimals` | Decimals of `info.service_fee_asset`, for formatting the fee. Absent when the fee is in sats or the provider did not report them. |
| `info.expires_at` | Quote expiry, in seconds since the Unix epoch. Create the bridge again for a fresh quote if it lapses before the payer pays. From Cash App, it is the invoice's own expiry. Over Lightning otherwise, it ends the quoted price, but the invoice stays payable until its own expiry. If you create such a bridge again, keep tracking the old one until it reads `BridgeStatus::Expired`, or until about six and a half hours after its invoice expires, whichever comes first, taking the invoice's expiry from the BOLT11 in `info.deposit_address`. If the provider couldn't open the bridge's order when it was created, the bridge has no order until it is paid, so it can stay `BridgeStatus::Created`. |

A Solana transfer built in code must also create the deposit address's token account, which wallet apps do on their own. See [Paying from Solana](./cross_chain.md#paying-from-solana).

## Native coins and Bitcoin

A bridge paid over Lightning can also deliver a chain's native coin, or Bitcoin on-chain. The provider decides which coins and chains are available, and `get_routes` lists only those.

Their routes have `lightning` as the `source` `chain`, and a `destination` with no `contract_address`. They are created like any other bridge, with these differences:

- The `amount` is in sats: the route's `amount_side` is `BridgeAmountSide::Source`. With `FeePolicy::FeesExcluded` the fee is added on top, and with `FeePolicy::FeesIncluded` the payer pays exactly the amount.
- `info.expected_received_amount` is in the coin's base units: wei for ETH, lamports for SOL, sats for Bitcoin.
- An EVM recipient gets routes to the native coin of every EVM chain, listed after the stablecoin routes from the same source. Pick by the `destination` `asset` and `chain`.

| Coin | Recipient |
| ---- | --------- |
| ETH, BNB, POL, MON, HYPE | EVM address, or an EIP-681 URI naming the chain |
| SOL | Solana address |
| TRX | Tron address |
| ZEC | Zcash transparent address (`t1...` or `t3...`) |
| Bitcoin on-chain | Bitcoin address or BIP21 URI |

**Developer note**

- **Zcash:** only transparent addresses can be paid. Shielded, unified and TEX addresses are rejected.
- **Bitcoin on-chain:** the minimum moves with the on-chain exit fee. The route's `min_amount` is the minimum that must reach the recipient when the routes were listed, so with `FeePolicy::FeesIncluded` the amount must also cover the fees. Below the current minimum, `create_bridge` fails with `SdkError::CrossChainAmountOutOfRange`, whose message names it. If the exit fee rises while a bridge with `FeePolicy::FeesExcluded` is created, the recipient can receive up to `max_slippage_bps` less, and a larger rise fails with `SdkError::InvalidInput`: create it again. `info.service_fee_amount` includes the exit fee. No overpay is added, as the cost is known exactly. The provider takes no [partner fee](./cross_chain_partner_fees.md) on these bridges.

## Cash App

Two functions create a bridge with a Cash App user on one side. They take the same `CreateBridgeRequest` as `create_bridge`, return a `CreateBridgeResponse`, and are [tracked](#tracking-a-bridge) the same way.

### From Cash App

When a Cash App user pays a USDC/USDT recipient, or a [native coin or Bitcoin on-chain](#native-coins-and-bitcoin), call `bridge_from_cash_app` with a route whose `source` is on `lightning`. `create_bridge` doesn't do this for you: on the same route it returns a plain BOLT11 invoice. `bridge_from_cash_app` differs in two ways:

- Its `payment_request` is a `cash.app` link that opens Cash App on the invoice.
- The provider allows up to 10% of price movement, whatever `max_slippage_bps` says. See [Slippage and refunds](./cash_app_to_usdc_usdt.md#slippage-and-refunds).

See [Cash App to USDC/USDT](./cash_app_to_usdc_usdt.md) for a walkthrough.

### To Cash App

To pay a Cash App user from USDC/USDT on another chain, call `bridge_to_cash_app`. It creates the same bridge as `create_bridge` with the user's `$cashtag`, and fails with `SdkError::InvalidInput` for a recipient who isn't a Cash App user. As for any Lightning address, a [refund address](#refund-address) is required.

See [USDC/USDT to Cash App](./usdc_usdt_to_cash_app.md) for a walkthrough.

## Tracking a bridge

Read a bridge's status with `get_bridge_status`, passing the `bridge_id` and `status_token` that the bridge was created with.

### Rust

```rust
let response = client
    .get_bridge_status(GetBridgeStatusRequest {
        bridge_id,
        status_token,
    })
    .await?;
match response.status {
    BridgeStatus::Completed => info!("Delivered {:?}", response.amount_out),
    BridgeStatus::Refunded | BridgeStatus::Failed | BridgeStatus::Expired => {
        info!("Not delivered: {:?}", response.status)
    }
    _ => info!("Not final yet: {:?}", response.status),
}
```

### Swift

```swift
let response = try await client.getBridgeStatus(
    request: GetBridgeStatusRequest(bridgeId: bridgeId, statusToken: statusToken))
switch response.status {
case .completed:
    print("Delivered \(response.amountOut.map { "\($0)" } ?? "unknown")")
case .refunded, .failed, .expired:
    print("Not delivered: \(response.status)")
default:
    print("Not final yet: \(response.status)")
}
```

### Kotlin

```kotlin
val response = client.getBridgeStatus(
    GetBridgeStatusRequest(bridgeId = bridgeId, statusToken = statusToken)
)
when (response.status) {
    BridgeStatus.COMPLETED -> {
        // Log.v("Breez", "Delivered ${response.amountOut}")
    }
    BridgeStatus.REFUNDED, BridgeStatus.FAILED, BridgeStatus.EXPIRED -> {
        // Log.v("Breez", "Not delivered: ${response.status}")
    }
    else -> {
        // Log.v("Breez", "Not final yet: ${response.status}")
    }
}
```

### C#

```csharp
var response = await client.GetBridgeStatus(
    request: new GetBridgeStatusRequest(bridgeId: bridgeId, statusToken: statusToken)
);
switch (response.status)
{
    case BridgeStatus.Completed:
        Console.WriteLine($"Delivered {response.amountOut}");
        break;
    case BridgeStatus.Refunded:
    case BridgeStatus.Failed:
    case BridgeStatus.Expired:
        Console.WriteLine($"Not delivered: {response.status}");
        break;
    default:
        Console.WriteLine($"Not final yet: {response.status}");
        break;
}
```

### Javascript (Wasm)

```typescript
const response = await client.getBridgeStatus({ bridgeId, statusToken })
switch (response.status) {
  case 'completed': {
    console.log(`Delivered ${response.amountOut ?? 'unknown'}`)
    break
  }
  case 'refunded':
  case 'failed':
  case 'expired': {
    console.log(`Not delivered: ${response.status}`)
    break
  }
  default: {
    console.log(`Not final yet: ${response.status}`)
  }
}
```

### React Native

```typescript
const response = await client.getBridgeStatus({ bridgeId, statusToken })
switch (response.status) {
  case BridgeStatus.Completed:
    console.log(`Delivered ${response.amountOut ?? 'unknown'}`)
    break
  case BridgeStatus.Refunded:
  case BridgeStatus.Failed:
  case BridgeStatus.Expired:
    console.log(`Not delivered: ${BridgeStatus[response.status]}`)
    break
  default:
    console.log(`Not final yet: ${BridgeStatus[response.status]}`)
}
```

### Flutter

```dart
final response = await client.getBridgeStatus(
  request: GetBridgeStatusRequest(
    bridgeId: bridgeId,
    statusToken: statusToken,
  ),
);
switch (response.status) {
  case BridgeStatus.completed:
    print("Delivered ${response.amountOut}");
    break;
  case BridgeStatus.refunded:
  case BridgeStatus.failed:
  case BridgeStatus.expired:
    print("Not delivered: ${response.status}");
    break;
  default:
    print("Not final yet: ${response.status}");
}
```

### Python

```python
try:
    response = await client.get_bridge_status(
        request=GetBridgeStatusRequest(
            bridge_id=bridge_id, status_token=status_token
        )
    )
except Exception as error:
    logging.error(error)
    raise
status = response.status
if status == BridgeStatus.COMPLETED:
    logging.debug(f"Delivered {response.amount_out}")
elif status in (BridgeStatus.REFUNDED, BridgeStatus.FAILED, BridgeStatus.EXPIRED):
    logging.debug(f"Not delivered: {status}")
else:
    logging.debug(f"Not final yet: {status}")
```

### Go

```go
response, err := client.GetBridgeStatus(breez_sdk_spark.GetBridgeStatusRequest{
	BridgeId:    bridgeId,
	StatusToken: statusToken,
})
if err != nil {
	return err
}
switch response.Status {
case breez_sdk_spark.BridgeStatusCompleted:
	if response.AmountOut != nil {
		log.Printf("Delivered %v", *response.AmountOut)
	}
case breez_sdk_spark.BridgeStatusRefunded,
	breez_sdk_spark.BridgeStatusFailed,
	breez_sdk_spark.BridgeStatusExpired:
	log.Printf("Not delivered: %v", response.Status)
default:
	log.Printf("Not final yet: %v", response.Status)
}
```



| Status | Meaning |
| ------ | ------- |
| `BridgeStatus::Created` | The bridge was created, and the provider hasn't registered a payment yet. It stays `BridgeStatus::Created` after its `expires_at`, because a late payment may still be accepted at a new price. A Lightning invoice can be paid until its own expiry, which can be well after `expires_at`. An unpaid Lightning bridge usually reads `BridgeStatus::Expired` about six and a half hours after its invoice expires, but it can stay `BridgeStatus::Created`. Stop polling by then, taking the invoice's expiry from the BOLT11 in `info.deposit_address`. Stop polling other bridges when you no longer expect a payment. |
| `BridgeStatus::Pending` | The provider is processing the payment, from confirming the deposit to paying the recipient. `provider_status` gives the stage. |
| `BridgeStatus::Refunding` | The recipient can't be paid, and the payment is being refunded. |
| `BridgeStatus::Completed` | The recipient was paid. `amount_out` and `delivery_tx_hash` record the delivery. When the recipient was paid over Lightning, `delivery_payment_hash` is the payment hash of the invoice the provider paid, which the recipient's node records. |
| `BridgeStatus::Refunded` | The payment was refunded to the `refund_address`, or without one to the address it came from. |
| `BridgeStatus::Failed` | The bridge failed. `error_code` gives the reason. |
| `BridgeStatus::Expired` | The bridge can no longer be paid, and nobody paid it. An unpaid Lightning bridge usually reads `BridgeStatus::Expired` about six and a half hours after its invoice expires, but it can stay `BridgeStatus::Created`. Stop polling by then, taking the invoice's expiry from the BOLT11 in `info.deposit_address`. Other unpaid bridges can stay `BridgeStatus::Created`. |

Once the payment arrives, the response also carries `order_id`, the provider's id for the order. If a paid bridge stays `BridgeStatus::Pending` or fails without a refund, see [USDC/USDT orders](./reporting_an_issue.md#usdc-usdt-orders).

Store the response once the bridge reaches a final status: `BridgeStatus::Completed`, `BridgeStatus::Refunded`, `BridgeStatus::Failed` or `BridgeStatus::Expired`. If a completed bridge paid over Lightning has `delivery_payment_hash` unset, look it up again later. If it's still unset after a few tries, the hash isn't available for that bridge.

## Limitations

- **Mainnet only.** The cross-chain provider operates against live networks.
- **Polling only.** Bridges send no events. Look the status up when you need it.

---

Identifier casing: `get_info` here is `getInfo` in Swift, Kotlin, JavaScript, React Native and Flutter, and `GetInfo` in Go and C#. Enum variants: `SdkEvent::Synced` is `SdkEvent.SYNCED` in Python, `SdkEvent.synced` in Swift and Flutter, `SdkEventSynced` in Go, and `SdkEvent.Synced` elsewhere.
