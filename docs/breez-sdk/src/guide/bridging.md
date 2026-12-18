# Bridging USDC/USDT

A bridge is an order that pays a recipient from another chain, over Lightning or with Bitcoin on-chain, with no funds moving through the SDK. The payer pays the cross-chain provider, and the provider delivers to the recipient: a Spark address, a Lightning address, a Bitcoin address, or an address on another chain. [Recipients](#recipients) lists who can be paid from where.

Bridging suits a server that facilitates payments: it needs only your API key, no seed and no storage.

## Getting a bridging client

Build a {{#name BridgingClient}} from your API key with {{#name new_bridging_client}}. Keep it for the life of your process: it caches the provider's routes and prices between calls.

{{#tabs bridging:new-bridging-client}}

An app that already runs the SDK, including in [server mode](./server_mode.md), can get a client from it instead. The client shares the SDK's API key, and its [cross-chain settings](./config.md#usdc-usdt) when they are set. Bridging doesn't need cross-chain payments enabled.

{{#tabs bridging:get-bridging-client}}

## Creating a bridge

1. List the routes that can pay the {{#name recipient}} with {{#name get_routes}}. Each {{#name BridgeRoutePair}} has a {{#name source}}, what the payer pays, and a {{#name destination}}, what the recipient receives. Pick one by the {{#name asset}} and {{#name chain}} of its sides.
2. Call {{#name create_bridge}} with the same recipient, the route, the amount and, when needed, the payer's [refund address](#refund-address).
3. Show the payer the returned {{#name payment_request}}, and store the {{#name bridge_id}} and {{#name status_token}} to look up the status later. The [response](#response-fields) also carries the deposit and the expected delivery.

{{#tabs bridging:create-bridge}}

When a Cash App user pays, use [{{#name bridge_from_cash_app}}](#from-cash-app) instead. To show a price before the payer commits, see [Showing a price](#showing-a-price).

### Recipients

| Recipient | Payer pays from | Recipient receives |
| --------- | --------------- | ------------------ |
| Spark address | USDC/USDT on another chain | Bitcoin, or a stablecoin token such as USDB |
| Lightning address, including a Cash App `$cashtag` | USDC/USDT on another chain, or Bitcoin on-chain | Bitcoin over Lightning |
| USDC/USDT address on another chain | Lightning, Bitcoin on-chain, or USDC/USDT on any chain | USDC/USDT on that chain |
| Address on another chain | Lightning or Bitcoin on-chain | That chain's [native coin](#native-coins-and-bitcoin) |
| Bitcoin address | Lightning | [Bitcoin on-chain](#to-a-bitcoin-address) |

Pass the recipient as you have it: a Spark address, a Lightning address or `$cashtag`, a Bitcoin address or BIP21 URI, or an address or [payment URI](./cross_chain.md) (EIP-681, Solana Pay or Tron) on another chain. A recipient that can't be bridged fails with {{#enum SdkError::InvalidInput}}.

For a recipient on another chain, the address decides which routes apply: an EVM address is paid on any EVM chain, unless it names a chain or token (as an EIP-681 URI does). That can be hundreds of routes, so filter them by the sources you accept and by the {{#name destination}} {{#name asset}}. A route's {{#name source}} {{#name chain}} is `lightning` when the payer pays over Lightning, and `bitcoin` when they pay [Bitcoin on-chain](#paying-bitcoin-on-chain).

### Amount and fees

The {{#name amount}} is in the base units of the side the route's {{#name amount_side}} names, per that side's {{#name BridgeRoutePairSide.decimals}}:

- {{#enum BridgeAmountSide::Destination}}: the recipient receives a stablecoin, and the amount is what they receive.
- {{#enum BridgeAmountSide::Source}}: the recipient receives anything else, and the amount is what the payer pays. That's the stablecoin they deposit when the recipient receives Bitcoin on Spark or Lightning, and sats when they pay in Bitcoin for a native coin, for Bitcoin on-chain or to a Lightning address.

A stablecoin amount at parity is the USD value: `1_000_000` is 1 USDC (6 decimals), about $1. USDC and USDT on BNB Chain have 18 decimals.

When the recipient's URI requests an amount of a stablecoin, each route paying that stablecoin carries it in {{#name BridgeRoutePair.requested_amount}}, in the {{#name destination}} base units. Leave the {{#name amount}} unset to pay it, with fees on top. {{#enum FeePolicy::FeesIncluded}} is not compatible with a requested amount, and setting an amount pays that instead. A native-coin amount, such as SOL or ETH, sets none, since those routes take the amount in sats.

{{#name fee_policy}} decides who absorbs the provider fee. {{#enum FeePolicy::FeesExcluded}} (the default) adds it on top of what the payer pays, and {{#enum FeePolicy::FeesIncluded}} takes it out of the amount, so on a {{#enum BridgeAmountSide::Source}} route the payer pays exactly the amount. The fee includes your [partner fee](./cross_chain_partner_fees.md) if you set one.

With {{#enum FeePolicy::FeesExcluded}}, the payer also pays a small [overpay](./config.md#usdc-usdt), which the recipient receives. None is added when the payer pays Bitcoin for Bitcoin, over Lightning to a Bitcoin address or on-chain to a Lightning address, as there is no price to move.

### Refund address

If the recipient can't be paid, the provider refunds the payment to the {{#name refund_address}}. What it must be depends on how the payer pays:

| Payer pays from | Refund address |
| --------------- | -------------- |
| USDC/USDT on another chain | Their address on that chain. It must belong to the {{#name source}} chain's family, e.g. an EVM `0x...` address for USDC on Base. |
| Bitcoin on-chain | A mainnet Bitcoin address. |
| Lightning | A Lightning address, Cash App `$cashtag` or amountless BOLT11 invoice, refunded only if the payment fails before the swap. An invoice must not expire before the bridge's {{#name expires_at}}, and must still be valid when the refund is paid. |

Anything else is rejected with {{#enum SdkError::InvalidInput}}.

It's required to pay a Lightning address, and recommended otherwise. Without one, the provider refunds a deposit from another chain or Bitcoin on-chain to the address it came from, but only when that is safe, and a payment over Lightning can't be refunded automatically.

<div class="warning">
<h4>Developer note</h4>
A refund address is required when the payer sends from an exchange. Exchanges send from shared addresses, which the provider never refunds to, so without one a deposit it can't deliver waits for manual recovery. It is also advised for deposits from BSC and Tron.
</div>

### Response fields

{{#name CreateBridgeResponse}} carries what the payer pays, the quote, and what [tracks the bridge](#tracking-a-bridge):

| Field | Meaning |
| ----- | ------- |
| {{#name bridge_id}} | Identifies the bridge. Store it to look its status up. |
| {{#name status_token}} | Pass it to {{#name get_bridge_status}} with the {{#name bridge_id}}. |
| {{#name payment_request}} | What the payer pays: an EIP-681 URI on EVM chains, a BIP21 URI with the amount for Bitcoin on-chain, a BOLT11 invoice over Lightning ([a Cash App link](#from-cash-app) from {{#name bridge_from_cash_app}}), otherwise the bare deposit address. |
| {{#name info.deposit_address}} | The deposit address on the source chain, the provider's Bitcoin address for Bitcoin on-chain, or the BOLT11 invoice over Lightning. |
| {{#name info.deposit_amount}} | The amount the payer pays, in the source asset's base units (sats in Bitcoin). |
| {{#name info.expected_received_amount}} | The amount the recipient is expected to receive, in {{#name info.destination_asset}} base units (sats for Bitcoin, wei for ETH). |
| {{#name info.destination_asset}} | The asset the recipient receives, e.g. `USDC`, `USDB`, `BTC` or `ETH`. |
| {{#name info.token_identifier}} | The Spark token identifier when the recipient receives a Spark token such as USDB. |
| {{#name info.service_fee_amount}} | Provider fee, including your [partner fee](./cross_chain_partner_fees.md) if you set one, in {{#name info.service_fee_asset}} units. |
| {{#name info.service_fee_asset}} | Denomination of the fee. Absent means the fee is in sats. |
| {{#name info.service_fee_asset_decimals}} | Decimals of {{#name info.service_fee_asset}}, for formatting the fee. Absent when the fee is in sats or the provider did not report them. |
| {{#name info.expires_at}} | Quote expiry, in seconds since the Unix epoch. Create the bridge again for a fresh quote if it lapses before the payer pays. From Cash App, it is the invoice's own expiry. Over Lightning otherwise, it ends the quoted price, but the invoice stays payable until its own expiry, so keep [tracking the old bridge](#unpaid-bridges). |

A Solana transfer built in code must also create the deposit address's token account, which wallet apps do on their own. See [Paying from Solana](./cross_chain.md#paying-from-solana).

## Showing a price

To show what a bridge costs before the payer commits, for example while they change the amount, call {{#name quote_bridge}}. It takes the same {{#name CreateBridgeRequest}} as {{#name create_bridge}}, and returns the price {{#name create_bridge}} would quote at that moment: {{#name deposit_amount}}, {{#name expected_received_amount}} and the fee, with the meanings they have in the [response fields](#response-fields). It returns nothing the payer could pay, and the provider opens no order.

{{#tabs bridging:quote-bridge}}

The request is checked as {{#name create_bridge}} checks it, so a price fails where the bridge would, for example without a [refund address](#refund-address) to pay a Lightning address. Each call asks the provider for a quote, so wait for the payer to stop typing before you ask for one. When the payer is ready, call {{#name create_bridge}}: the price can move in between. A bridge from Cash App can be priced slightly differently.

## Paying Bitcoin on-chain

A payer can pay a Lightning address with Bitcoin on-chain, and a recipient on another chain wherever they could pay over Lightning: USDC/USDT, and [native coins](#native-coins-and-bitcoin). These routes have `bitcoin` as the {{#name source}} {{#name chain}}, and {{#name get_routes}} lists them last. The bridge is created like any other, with a mainnet Bitcoin [refund address](#refund-address), and differs in how it is paid and settled:

- {{#name payment_request}} is a BIP21 URI with the amount, which wallet apps open to pay it.
- The provider registers the deposit soon after it is broadcast, and the bridge reads {{#enum BridgeStatus::Pending}} from then. The provider pays the recipient once the deposit confirms, so the bridge stays {{#enum BridgeStatus::Pending}} until the deposit is in a block.
- The recipient can receive less than {{#name info.expected_received_amount}}. When the deposit confirms, the provider takes the cost of moving it on-chain from the deposit, and that cost follows network fees at the time.
- The price holds until {{#name info.expires_at}}. A deposit that arrives later may be priced again.
- The provider takes no [partner fee](./cross_chain_partner_fees.md) on a bridge from Bitcoin on-chain to a Lightning address.

## Native coins and Bitcoin

A bridge paid in Bitcoin, over Lightning or [on-chain](#paying-bitcoin-on-chain), can deliver a chain's native coin. One paid over Lightning can also deliver Bitcoin on-chain. The provider decides which coins and chains are available, and {{#name get_routes}} lists only those.

| Coin | Recipient |
| ---- | --------- |
| ETH, BNB, POL, MON, HYPE | EVM address, or an EIP-681 URI naming the chain |
| SOL | Solana address |
| TRX | Tron address |
| ZEC | Zcash transparent address (`t1...` or `t3...`). Shielded, unified and TEX addresses are rejected. |
| Bitcoin on-chain | Bitcoin address or BIP21 URI |

Their routes have a {{#name destination}} with no {{#name contract_address}}. They are created like any other bridge, with these differences:

- The {{#name amount}} is in sats: the route's {{#name amount_side}} is {{#enum BridgeAmountSide::Source}}.
- {{#name info.expected_received_amount}} is in the coin's base units: wei for ETH, lamports for SOL, sats for Bitcoin.
- An EVM recipient gets routes to the native coin of every EVM chain, listed after the stablecoin routes from the same source. Pick by the {{#name destination}} {{#name asset}} and {{#name chain}}.

### To a Bitcoin address

A bridge that delivers Bitcoin on-chain pays an on-chain exit fee, which sets its minimum and its cost:

- The minimum moves with the exit fee. The route's {{#name min_amount}} is the minimum that must reach the recipient when the routes were listed, so with {{#enum FeePolicy::FeesIncluded}} the amount must also cover the fees. Below the current minimum, {{#name create_bridge}} fails with {{#enum SdkError::CrossChainAmountOutOfRange}}, whose message names it.
- If the exit fee rises while a bridge with {{#enum FeePolicy::FeesExcluded}} is created, the recipient can receive up to {{#name max_slippage_bps}} less. A larger rise fails with {{#enum SdkError::InvalidInput}}: create it again.
- {{#name info.service_fee_amount}} includes the exit fee.
- The provider takes no [partner fee](./cross_chain_partner_fees.md) on these bridges.

## Cash App

Two functions create a bridge with a Cash App user on one side. They take the same {{#name CreateBridgeRequest}} as {{#name create_bridge}}, return a {{#name CreateBridgeResponse}}, and are [tracked](#tracking-a-bridge) the same way.

### From Cash App

When a Cash App user pays a USDC/USDT recipient, or a [native coin or Bitcoin on-chain](#native-coins-and-bitcoin), call {{#name bridge_from_cash_app}} with a route whose {{#name source}} is on `lightning`. {{#name create_bridge}} doesn't do this for you: on the same route it returns a plain BOLT11 invoice. {{#name bridge_from_cash_app}} differs in two ways:

- Its {{#name payment_request}} is a `cash.app` link that opens Cash App on the invoice.
- The provider allows up to 10% of price movement, whatever {{#name max_slippage_bps}} says. See [Slippage and refunds](./cash_app_to_usdc_usdt.md#slippage-and-refunds).

See [Cash App to USDC/USDT](./cash_app_to_usdc_usdt.md) for a walkthrough.

### To Cash App

To pay a Cash App user from USDC/USDT on another chain, call {{#name bridge_to_cash_app}}. It creates the same bridge as {{#name create_bridge}} with the user's `$cashtag`, and fails with {{#enum SdkError::InvalidInput}} for a recipient who isn't a Cash App user. As for any Lightning address, a [refund address](#refund-address) is required.

See [USDC/USDT to Cash App](./usdc_usdt_to_cash_app.md) for a walkthrough.

## Tracking a bridge

Read a bridge's status with {{#name get_bridge_status}}, passing the {{#name bridge_id}} and {{#name status_token}} that the bridge was created with.

{{#tabs bridging:get-bridge-status}}

| Status | Meaning |
| ------ | ------- |
| {{#enum BridgeStatus::Created}} | The bridge was created, and the provider hasn't registered a payment yet. An [unpaid bridge](#unpaid-bridges) can stay {{#enum BridgeStatus::Created}}. |
| {{#enum BridgeStatus::Pending}} | The provider is processing the payment, from confirming the deposit to paying the recipient. {{#name provider_status}} gives the stage. |
| {{#enum BridgeStatus::Refunding}} | The recipient can't be paid, and the payment is being refunded. |
| {{#enum BridgeStatus::Completed}} | The recipient was paid. {{#name amount_out}} and {{#name delivery_tx_hash}} record the delivery. When the recipient was paid over Lightning, {{#name delivery_payment_hash}} is the payment hash of the invoice the provider paid, which the recipient's node records. |
| {{#enum BridgeStatus::Refunded}} | The payment was refunded to the {{#name refund_address}}, or without one to the address it came from. |
| {{#enum BridgeStatus::Failed}} | The bridge failed. {{#name error_code}} gives the reason. |
| {{#enum BridgeStatus::Expired}} | The bridge can no longer be paid, and nobody paid it. |

Once the payment arrives, the response also carries {{#name order_id}}, the provider's id for the order. If a paid bridge stays {{#enum BridgeStatus::Pending}} or fails without a refund, see [USDC/USDT orders](./reporting_an_issue.md#usdc-usdt-orders).

Store the response once the bridge reaches a final status: {{#enum BridgeStatus::Completed}}, {{#enum BridgeStatus::Refunded}}, {{#enum BridgeStatus::Failed}} or {{#enum BridgeStatus::Expired}}. If a completed bridge paid over Lightning has {{#name delivery_payment_hash}} unset, look it up again later. If it's still unset after a few tries, the hash isn't available for that bridge.

### Unpaid bridges

A bridge stays {{#enum BridgeStatus::Created}} after its {{#name expires_at}}, because a late payment may still be accepted at a new price. When to stop polling depends on how it is paid:

- **Over Lightning:** the invoice can be paid until its own expiry, which can be well after {{#name expires_at}}. An unpaid bridge usually reads {{#enum BridgeStatus::Expired}} about six and a half hours after its invoice expires. It can stay {{#enum BridgeStatus::Created}} instead, for example when the provider couldn't open its order when it was created, as it then has no order until it is paid. Stop polling when it reads {{#enum BridgeStatus::Expired}} or by then, whichever comes first, taking the invoice's expiry from the BOLT11 in {{#name info.deposit_address}}. This also applies to a bridge you replaced with a fresh quote.
- **Any other bridge:** it can stay {{#enum BridgeStatus::Created}}. Stop polling when you no longer expect a payment.

## Limitations

- **Mainnet only.** The cross-chain provider operates against live networks.
- **Polling only.** Bridges send no events. Look the status up when you need it.
