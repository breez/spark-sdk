# Bridging USDC/USDT

A bridge is an order that pays a recipient from another chain or over Lightning, with no funds moving through the SDK. The payer pays the cross-chain provider, and the provider delivers to the recipient: a Spark address, a Lightning address, or a USDC/USDT address on another chain. A bridge paid over Lightning can also deliver a chain's [native coin, or Bitcoin on-chain](#native-coins-and-bitcoin).

Bridging suits a server that facilitates payments: it needs only your API key, no seed and no storage.

## Getting a bridging client

Build a `BridgingClient` from your API key with `NewBridgingClient`. Keep it for the life of your process: it caches the provider's routes and prices between calls.

```csharp
var config = BreezSdkSparkMethods.DefaultBridgingConfig(apiKey: "<your api key>");
var client = await BreezSdkSparkMethods.NewBridgingClient(config: config);
```



An app that already runs the SDK, including in [server mode](./server_mode.md), can get a client from it instead. The client shares the SDK's API key, and its [cross-chain settings](./config.md#usdc-usdt) when they are set. Bridging doesn't need cross-chain payments enabled.

```csharp
var client = sdk.GetBridgingClient();
```



## Creating a bridge

1. List the routes that can pay the `Recipient` with `GetRoutes`. Each `BridgeRoutePair` has a `Source`, what the payer pays, and a `Destination`, what the recipient receives. Pick one by the `Asset` and `Chain` of its sides.
2. Call `CreateBridge` with the same recipient, the route, the amount and, when needed, the payer's [refund address](#refund-address).
3. Show the payer the returned `PaymentRequest`, and store the `BridgeId` and `StatusToken` to look up the status later. The [response](#response-fields) also carries the deposit and the expected delivery.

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



When a Cash App user pays, use [`BridgeFromCashApp`](#from-cash-app) instead.

### Recipients

| Recipient | Payer pays from | Recipient receives |
| --------- | --------------- | ------------------ |
| Spark address | USDC/USDT on another chain | Bitcoin, or a stablecoin token such as USDB |
| Lightning address, including a Cash App `$cashtag` | USDC/USDT on another chain | Bitcoin over Lightning |
| USDC/USDT address on another chain | Lightning, or USDC/USDT on any chain | USDC/USDT on that chain |
| Address on another chain | Lightning | That chain's [native coin](#native-coins-and-bitcoin) |
| Bitcoin address | Lightning | Bitcoin on-chain |

Pass the recipient as you have it: a Spark address, a Lightning address or `$cashtag`, a Bitcoin address or BIP21 URI, or an address or [payment URI](./cross_chain.md) (EIP-681, Solana Pay or Tron) on another chain. A recipient that can't be bridged fails with `SdkError.InvalidInput`.

Routes move USD stablecoins and Bitcoin. A payer on Lightning can also pay a [native coin](#native-coins-and-bitcoin). For a recipient on another chain, the address decides which routes apply: an EVM address is paid on any EVM chain, unless it names a chain or token (as an EIP-681 URI does). That can be hundreds of routes, so filter them by the sources you accept and by the `Destination` `Asset`.

### Amount and fees

The `Amount` is in the base units of the side the route's `AmountSide` names, per that side's `BridgeRoutePairSide.Decimals`:

- `BridgeAmountSide.Destination`: the stablecoin the recipient receives.
- `BridgeAmountSide.Source`: what the payer pays. That's the stablecoin they deposit when the recipient receives Bitcoin on Spark or Lightning, and sats when they pay over Lightning for a native coin or Bitcoin on-chain.

A stablecoin amount at parity is the USD value: `1_000_000` is 1 USDC (6 decimals), about $1. USDC and USDT on BNB Chain have 18 decimals.

When the recipient's URI requests an amount of a stablecoin, each route paying that stablecoin carries it in `BridgeRoutePair.RequestedAmount`, in the `Destination` base units. Leave the `Amount` unset to pay it, with fees on top. `FeePolicy.FeesIncluded` is not compatible with a requested amount, and setting an amount pays that instead. A native-coin amount, such as SOL or ETH, sets none, since those routes take the amount in sats.

`FeePolicy` decides who absorbs the provider fee. `FeePolicy.FeesExcluded` (the default) adds it on top of what the payer pays, and `FeePolicy.FeesIncluded` takes it out of the amount. The fee includes your [partner fee](./cross_chain_partner_fees.md) if you set one.

With `FeePolicy.FeesExcluded`, the payer also pays a small [overpay](./config.md#usdc-usdt), which the recipient receives.

### Refund address

When the payer pays from another chain, `RefundAddress` is their address on that chain. If the recipient can't be paid, the provider refunds the payment there. It must belong to the `Source` chain's family, e.g. an EVM `0x...` address for USDC on Base.

When the payer pays over Lightning, it's a Lightning address, Cash App `$cashtag` or amountless BOLT11 invoice, refunded if the payment fails before the swap. An invoice must not expire before the bridge's `ExpiresAt`, and must still be valid when the refund is paid. Anything else is rejected with `SdkError.InvalidInput`.

It's required to pay a Lightning address, and recommended otherwise. Without one, the provider refunds a deposit from another chain to the address it came from, but only when that is safe, and a payment over Lightning can't be refunded automatically.

**Developer note**

A refund address is required when the payer sends from an exchange. Exchanges send from shared addresses, which the provider never refunds to, so without one a deposit it can't deliver waits for manual recovery. It is also advised for deposits from BSC and Tron.

### Response fields

`CreateBridgeResponse` carries what the payer pays, the quote, and what [tracks the bridge](#tracking-a-bridge):

| Field | Meaning |
| ----- | ------- |
| `BridgeId` | Identifies the bridge. Store it to look its status up. |
| `StatusToken` | Pass it to `GetBridgeStatus` with the `BridgeId`. |
| `PaymentRequest` | What the payer pays: an EIP-681 URI on EVM chains, a BOLT11 invoice over Lightning ([a Cash App link](#from-cash-app) from `BridgeFromCashApp`), otherwise the bare deposit address. |
| `Info.DepositAddress` | The deposit address on the source chain, or the BOLT11 invoice over Lightning. |
| `Info.DepositAmount` | The amount the payer pays, in the source asset's base units (sats over Lightning). |
| `Info.ExpectedReceivedAmount` | The amount the recipient is expected to receive, in `Info.DestinationAsset` base units (sats for Bitcoin, wei for ETH). |
| `Info.DestinationAsset` | The asset the recipient receives, e.g. `USDC`, `USDB`, `BTC` or `ETH`. |
| `Info.TokenIdentifier` | The Spark token identifier when the recipient receives a Spark token such as USDB. |
| `Info.ServiceFeeAmount` | Provider fee, including your [partner fee](./cross_chain_partner_fees.md) if you set one, in `Info.ServiceFeeAsset` units. |
| `Info.ServiceFeeAsset` | Denomination of the fee. Absent means the fee is in sats. |
| `Info.ServiceFeeAssetDecimals` | Decimals of `Info.ServiceFeeAsset`, for formatting the fee. Absent when the fee is in sats or the provider did not report them. |
| `Info.ExpiresAt` | Quote expiry, in seconds since the Unix epoch. Create the bridge again for a fresh quote if it lapses before the payer pays. From Cash App, it is the invoice's own expiry. Over Lightning otherwise, it ends the quoted price, but the invoice stays payable until its own expiry. If you create such a bridge again, keep tracking the old one until it reads `BridgeStatus.Expired`, or until about six and a half hours after its invoice expires, whichever comes first, taking the invoice's expiry from the BOLT11 in `Info.DepositAddress`. If the provider couldn't open the bridge's order when it was created, the bridge has no order until it is paid, so it can stay `BridgeStatus.Created`. |

A Solana transfer built in code must also create the deposit address's token account, which wallet apps do on their own. See [Paying from Solana](./cross_chain.md#paying-from-solana).

## Native coins and Bitcoin

A bridge paid over Lightning can also deliver a chain's native coin, or Bitcoin on-chain. The provider decides which coins and chains are available, and `GetRoutes` lists only those.

Their routes have `lightning` as the `Source` `Chain`, and a `Destination` with no `ContractAddress`. They are created like any other bridge, with these differences:

- The `Amount` is in sats: the route's `AmountSide` is `BridgeAmountSide.Source`. With `FeePolicy.FeesExcluded` the fee is added on top, and with `FeePolicy.FeesIncluded` the payer pays exactly the amount.
- `Info.ExpectedReceivedAmount` is in the coin's base units: wei for ETH, lamports for SOL, sats for Bitcoin.
- An EVM recipient gets routes to the native coin of every EVM chain, listed after the stablecoin routes from the same source. Pick by the `Destination` `Asset` and `Chain`.

| Coin | Recipient |
| ---- | --------- |
| ETH, BNB, POL, MON, HYPE | EVM address, or an EIP-681 URI naming the chain |
| SOL | Solana address |
| TRX | Tron address |
| ZEC | Zcash transparent address (`t1...` or `t3...`) |
| Bitcoin on-chain | Bitcoin address or BIP21 URI |

**Developer note**

- **Zcash:** only transparent addresses can be paid. Shielded, unified and TEX addresses are rejected.
- **Bitcoin on-chain:** the minimum moves with the on-chain exit fee. The route's `MinAmount` is the minimum that must reach the recipient when the routes were listed, so with `FeePolicy.FeesIncluded` the amount must also cover the fees. Below the current minimum, `CreateBridge` fails with `SdkError.CrossChainAmountOutOfRange`, whose message names it. If the exit fee rises while a bridge with `FeePolicy.FeesExcluded` is created, the recipient can receive up to `MaxSlippageBps` less, and a larger rise fails with `SdkError.InvalidInput`: create it again. `Info.ServiceFeeAmount` includes the exit fee. No overpay is added, as the cost is known exactly. The provider takes no [partner fee](./cross_chain_partner_fees.md) on these bridges.

## Cash App

Two functions create a bridge with a Cash App user on one side. They take the same `CreateBridgeRequest` as `CreateBridge`, return a `CreateBridgeResponse`, and are [tracked](#tracking-a-bridge) the same way.

### From Cash App

When a Cash App user pays a USDC/USDT recipient, or a [native coin or Bitcoin on-chain](#native-coins-and-bitcoin), call `BridgeFromCashApp` with a route whose `Source` is on `lightning`. `CreateBridge` doesn't do this for you: on the same route it returns a plain BOLT11 invoice. `BridgeFromCashApp` differs in two ways:

- Its `PaymentRequest` is a `cash.app` link that opens Cash App on the invoice.
- The provider allows up to 10% of price movement, whatever `MaxSlippageBps` says. See [Slippage and refunds](./cash_app_to_usdc_usdt.md#slippage-and-refunds).

See [Cash App to USDC/USDT](./cash_app_to_usdc_usdt.md) for a walkthrough.

### To Cash App

To pay a Cash App user from USDC/USDT on another chain, call `BridgeToCashApp`. It creates the same bridge as `CreateBridge` with the user's `$cashtag`, and fails with `SdkError.InvalidInput` for a recipient who isn't a Cash App user. As for any Lightning address, a [refund address](#refund-address) is required.

See [USDC/USDT to Cash App](./usdc_usdt_to_cash_app.md) for a walkthrough.

## Tracking a bridge

Read a bridge's status with `GetBridgeStatus`, passing the `BridgeId` and `StatusToken` that the bridge was created with.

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



| Status | Meaning |
| ------ | ------- |
| `BridgeStatus.Created` | The bridge was created, and the provider hasn't registered a payment yet. It stays `BridgeStatus.Created` after its `ExpiresAt`, because a late payment may still be accepted at a new price. A Lightning invoice can be paid until its own expiry, which can be well after `ExpiresAt`. An unpaid Lightning bridge usually reads `BridgeStatus.Expired` about six and a half hours after its invoice expires, but it can stay `BridgeStatus.Created`. Stop polling by then, taking the invoice's expiry from the BOLT11 in `Info.DepositAddress`. Stop polling other bridges when you no longer expect a payment. |
| `BridgeStatus.Pending` | The provider is processing the payment, from confirming the deposit to paying the recipient. `ProviderStatus` gives the stage. |
| `BridgeStatus.Refunding` | The recipient can't be paid, and the payment is being refunded. |
| `BridgeStatus.Completed` | The recipient was paid. `AmountOut` and `DeliveryTxHash` record the delivery. When the recipient was paid over Lightning, `DeliveryPaymentHash` is the payment hash of the invoice the provider paid, which the recipient's node records. |
| `BridgeStatus.Refunded` | The payment was refunded to the `RefundAddress`, or without one to the address it came from. |
| `BridgeStatus.Failed` | The bridge failed. `ErrorCode` gives the reason. |
| `BridgeStatus.Expired` | The bridge can no longer be paid, and nobody paid it. An unpaid Lightning bridge usually reads `BridgeStatus.Expired` about six and a half hours after its invoice expires, but it can stay `BridgeStatus.Created`. Stop polling by then, taking the invoice's expiry from the BOLT11 in `Info.DepositAddress`. Other unpaid bridges can stay `BridgeStatus.Created`. |

Once the payment arrives, the response also carries `OrderId`, the provider's id for the order. If a paid bridge stays `BridgeStatus.Pending` or fails without a refund, see [USDC/USDT orders](./reporting_an_issue.md#usdc-usdt-orders).

Store the response once the bridge reaches a final status: `BridgeStatus.Completed`, `BridgeStatus.Refunded`, `BridgeStatus.Failed` or `BridgeStatus.Expired`. If a completed bridge paid over Lightning has `DeliveryPaymentHash` unset, look it up again later. If it's still unset after a few tries, the hash isn't available for that bridge.

## Limitations

- **Mainnet only.** The cross-chain provider operates against live networks.
- **Polling only.** Bridges send no events. Look the status up when you need it.
