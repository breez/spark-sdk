# Bridging USDC/USDT

A bridge is an order that pays a recipient from another chain or over Lightning, with no funds moving through the SDK. The payer pays the cross-chain provider, and the provider delivers to the recipient: a Spark address, a Lightning address, or a USDC/USDT address on another chain. A bridge paid over Lightning can also deliver a chain's [native coin, or Bitcoin on-chain](#native-coins-and-bitcoin).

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

When a Cash App user pays, use [{{#name bridge_from_cash_app}}](#from-cash-app) instead.

### Recipients

| Recipient | Payer pays from | Recipient receives |
| --------- | --------------- | ------------------ |
| Spark address | USDC/USDT on another chain | Bitcoin, or a stablecoin token such as USDB |
| Lightning address, including a Cash App `$cashtag` | USDC/USDT on another chain | Bitcoin over Lightning |
| USDC/USDT address on another chain | Lightning, or USDC/USDT on any chain | USDC/USDT on that chain |
| Address on another chain | Lightning | That chain's [native coin](#native-coins-and-bitcoin) |
| Bitcoin address | Lightning | Bitcoin on-chain |

Pass the recipient as you have it: a Spark address, a Lightning address or `$cashtag`, a Bitcoin address or BIP21 URI, or an address or [payment URI](./cross_chain.md) (EIP-681, Solana Pay or Tron) on another chain. A recipient that can't be bridged fails with {{#enum SdkError::InvalidInput}}.

Routes move USD stablecoins and Bitcoin. A payer on Lightning can also pay a [native coin](#native-coins-and-bitcoin). For a recipient on another chain, the address decides which routes apply: an EVM address is paid on any EVM chain, unless it names a chain or token (as an EIP-681 URI does). That can be hundreds of routes, so filter them by the sources you accept and by the {{#name destination}} {{#name asset}}.

### Amount and fees

The {{#name amount}} is in the base units of the side the route's {{#name amount_side}} names, per that side's {{#name BridgeRoutePairSide.decimals}}:

- {{#enum BridgeAmountSide::Destination}}: the stablecoin the recipient receives.
- {{#enum BridgeAmountSide::Source}}: what the payer pays. That's the stablecoin they deposit when the recipient receives Bitcoin on Spark or Lightning, and sats when they pay over Lightning for a native coin or Bitcoin on-chain.

A stablecoin amount at parity is the USD value: `1_000_000` is 1 USDC (6 decimals), about $1. USDC and USDT on BNB Chain have 18 decimals.

When the recipient's URI requests an amount of a stablecoin, each route paying that stablecoin carries it in {{#name BridgeRoutePair.requested_amount}}, in the {{#name destination}} base units. Leave the {{#name amount}} unset to pay it, with fees on top. {{#enum FeePolicy::FeesIncluded}} is not compatible with a requested amount, and setting an amount pays that instead. A native-coin amount, such as SOL or ETH, sets none, since those routes take the amount in sats.

{{#name fee_policy}} decides who absorbs the provider fee. {{#enum FeePolicy::FeesExcluded}} (the default) adds it on top of what the payer pays, and {{#enum FeePolicy::FeesIncluded}} takes it out of the amount. The fee includes your [partner fee](./cross_chain_partner_fees.md) if you set one.

With {{#enum FeePolicy::FeesExcluded}}, the payer also pays a small [overpay](./config.md#usdc-usdt), which the recipient receives.

### Refund address

When the payer pays from another chain, {{#name refund_address}} is their address on that chain. If the recipient can't be paid, the provider refunds the payment there. It must belong to the {{#name source}} chain's family, e.g. an EVM `0x...` address for USDC on Base.

When the payer pays over Lightning, it's a Lightning address, Cash App `$cashtag` or amountless BOLT11 invoice, refunded if the payment fails before the swap. An invoice must not expire before the bridge's {{#name expires_at}}, and must still be valid when the refund is paid. Anything else is rejected with {{#enum SdkError::InvalidInput}}.

It's required to pay a Lightning address, and recommended otherwise. Without one, the provider refunds a deposit from another chain to the address it came from, but only when that is safe, and a payment over Lightning can't be refunded automatically.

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
| {{#name payment_request}} | What the payer pays: an EIP-681 URI on EVM chains, a BOLT11 invoice over Lightning ([a Cash App link](#from-cash-app) from {{#name bridge_from_cash_app}}), otherwise the bare deposit address. |
| {{#name info.deposit_address}} | The deposit address on the source chain, or the BOLT11 invoice over Lightning. |
| {{#name info.deposit_amount}} | The amount the payer pays, in the source asset's base units (sats over Lightning). |
| {{#name info.expected_received_amount}} | The amount the recipient is expected to receive, in {{#name info.destination_asset}} base units (sats for Bitcoin, wei for ETH). |
| {{#name info.destination_asset}} | The asset the recipient receives, e.g. `USDC`, `USDB`, `BTC` or `ETH`. |
| {{#name info.token_identifier}} | The Spark token identifier when the recipient receives a Spark token such as USDB. |
| {{#name info.service_fee_amount}} | Provider fee, including your [partner fee](./cross_chain_partner_fees.md) if you set one, in {{#name info.service_fee_asset}} units. |
| {{#name info.service_fee_asset}} | Denomination of the fee. Absent means the fee is in sats. |
| {{#name info.service_fee_asset_decimals}} | Decimals of {{#name info.service_fee_asset}}, for formatting the fee. Absent when the fee is in sats or the provider did not report them. |
| {{#name info.expires_at}} | Quote expiry, in seconds since the Unix epoch. Create the bridge again for a fresh quote if it lapses before the payer pays. From Cash App, it is the invoice's own expiry. Over Lightning otherwise, it ends the quoted price, but the invoice stays payable until its own expiry. If you create such a bridge again, keep tracking the old one until it reads {{#enum BridgeStatus::Expired}}, or until about six and a half hours after its invoice expires, whichever comes first, taking the invoice's expiry from the BOLT11 in {{#name info.deposit_address}}. If the provider couldn't open the bridge's order when it was created, the bridge has no order until it is paid, so it can stay {{#enum BridgeStatus::Created}}. |

A Solana transfer built in code must also create the deposit address's token account, which wallet apps do on their own. See [Paying from Solana](./cross_chain.md#paying-from-solana).

## Native coins and Bitcoin

A bridge paid over Lightning can also deliver a chain's native coin, or Bitcoin on-chain. The provider decides which coins and chains are available, and {{#name get_routes}} lists only those.

Their routes have `lightning` as the {{#name source}} {{#name chain}}, and a {{#name destination}} with no {{#name contract_address}}. They are created like any other bridge, with these differences:

- The {{#name amount}} is in sats: the route's {{#name amount_side}} is {{#enum BridgeAmountSide::Source}}. With {{#enum FeePolicy::FeesExcluded}} the fee is added on top, and with {{#enum FeePolicy::FeesIncluded}} the payer pays exactly the amount.
- {{#name info.expected_received_amount}} is in the coin's base units: wei for ETH, lamports for SOL, sats for Bitcoin.
- An EVM recipient gets routes to the native coin of every EVM chain, listed after the stablecoin routes from the same source. Pick by the {{#name destination}} {{#name asset}} and {{#name chain}}.

| Coin | Recipient |
| ---- | --------- |
| ETH, BNB, POL, MON, HYPE | EVM address, or an EIP-681 URI naming the chain |
| SOL | Solana address |
| TRX | Tron address |
| ZEC | Zcash transparent address (`t1...` or `t3...`) |
| Bitcoin on-chain | Bitcoin address or BIP21 URI |

<div class="warning">
<h4>Developer note</h4>

- **Zcash:** only transparent addresses can be paid. Shielded, unified and TEX addresses are rejected.
- **Bitcoin on-chain:** the minimum moves with the on-chain exit fee. The route's {{#name min_amount}} is the minimum that must reach the recipient when the routes were listed, so with {{#enum FeePolicy::FeesIncluded}} the amount must also cover the fees. Below the current minimum, {{#name create_bridge}} fails with {{#enum SdkError::CrossChainAmountOutOfRange}}, whose message names it. If the exit fee rises while a bridge with {{#enum FeePolicy::FeesExcluded}} is created, the recipient can receive up to {{#name max_slippage_bps}} less, and a larger rise fails with {{#enum SdkError::InvalidInput}}: create it again. {{#name info.service_fee_amount}} includes the exit fee. No overpay is added, as the cost is known exactly. The provider takes no [partner fee](./cross_chain_partner_fees.md) on these bridges.
</div>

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
| {{#enum BridgeStatus::Created}} | The bridge was created, and the provider hasn't registered a payment yet. It stays {{#enum BridgeStatus::Created}} after its {{#name expires_at}}, because a late payment may still be accepted at a new price. A Lightning invoice can be paid until its own expiry, which can be well after {{#name expires_at}}. An unpaid Lightning bridge usually reads {{#enum BridgeStatus::Expired}} about six and a half hours after its invoice expires, but it can stay {{#enum BridgeStatus::Created}}. Stop polling by then, taking the invoice's expiry from the BOLT11 in {{#name info.deposit_address}}. Stop polling other bridges when you no longer expect a payment. |
| {{#enum BridgeStatus::Pending}} | The provider is processing the payment, from confirming the deposit to paying the recipient. {{#name provider_status}} gives the stage. |
| {{#enum BridgeStatus::Refunding}} | The recipient can't be paid, and the payment is being refunded. |
| {{#enum BridgeStatus::Completed}} | The recipient was paid. {{#name amount_out}} and {{#name delivery_tx_hash}} record the delivery. When the recipient was paid over Lightning, {{#name delivery_payment_hash}} is the payment hash of the invoice the provider paid, which the recipient's node records. |
| {{#enum BridgeStatus::Refunded}} | The payment was refunded to the {{#name refund_address}}, or without one to the address it came from. |
| {{#enum BridgeStatus::Failed}} | The bridge failed. {{#name error_code}} gives the reason. |
| {{#enum BridgeStatus::Expired}} | The bridge can no longer be paid, and nobody paid it. An unpaid Lightning bridge usually reads {{#enum BridgeStatus::Expired}} about six and a half hours after its invoice expires, but it can stay {{#enum BridgeStatus::Created}}. Stop polling by then, taking the invoice's expiry from the BOLT11 in {{#name info.deposit_address}}. Other unpaid bridges can stay {{#enum BridgeStatus::Created}}. |

Once the payment arrives, the response also carries {{#name order_id}}, the provider's id for the order. If a paid bridge stays {{#enum BridgeStatus::Pending}} or fails without a refund, see [USDC/USDT orders](./reporting_an_issue.md#usdc-usdt-orders).

Store the response once the bridge reaches a final status: {{#enum BridgeStatus::Completed}}, {{#enum BridgeStatus::Refunded}}, {{#enum BridgeStatus::Failed}} or {{#enum BridgeStatus::Expired}}. If a completed bridge paid over Lightning has {{#name delivery_payment_hash}} unset, look it up again later. If it's still unset after a few tries, the hash isn't available for that bridge.

## Selling USDC for fiat

{{#name sell_usdc}} lets a user sell USDC from their own wallet for fiat through **MoonPay**. It creates no bridge. It returns a MoonPay URL, and MoonPay pays the user, for example to their bank account.

1. Call {{#name sell_usdc}} with the {{#name chain}} the user's USDC is on and a {{#name redirect_url}}, then open the returned URL in a browser.
2. In MoonPay, the user verifies their identity, chooses how to be paid and confirms the sale.
3. MoonPay opens the redirect URL with `baseCurrencyAmount`, the USDC to send, and `depositWalletAddress`, where to send it, added as query parameters.
4. The user's wallet sends that USDC to the deposit address, on the same chain.

{{#tabs bridging:sell-usdc}}

| Field | Meaning |
| ----- | ------- |
| {{#name chain}} | The chain the USDC is on: `ethereum`, `arbitrum`, `base`, `polygon` or `solana`. |
| {{#name redirect_url}} | An HTTPS URL, universal link or app link. MoonPay doesn't open custom schemes such as `myapp://`. |
| {{#name amount}} | The USDC to sell, at 6 decimals, so `1_000_000` is 1 USDC. It prefills the sale, and the user can change it. Unset, the user enters it in MoonPay. |
| {{#name refund_address}} | The user's address on the chain, where MoonPay returns the USDC if it can't complete the sale. Unset, MoonPay asks the user for one. |
| {{#name fiat_currency}} | The currency to pay the user in, such as `eur`. Unset, it is `usd`. |
| {{#name client_ip}} | The user's public IP address. See the note below. |

MoonPay enforces its own minimum and maximum, which the user sees in the checkout.

<div class="warning">
<h4>Developer note</h4>

- The URL is tied to the user's IP address, and MoonPay doesn't open it from another one. On a server, set {{#name client_ip}} to the address your server sees for the user. Unset, the SDK uses the address of the device it runs on, which suits an app.
- Send the deposit from the user's own wallet, once, for the amount MoonPay asks for. MoonPay returns a deposit it can't accept, for example one with the wrong amount, to the address it came from.
- The deposit must reach MoonPay within 48 hours, or MoonPay cancels the sale.
</div>

## Limitations

- **Mainnet only.** The cross-chain provider operates against live networks.
- **Polling only.** Bridges send no events. Look the status up when you need it.
