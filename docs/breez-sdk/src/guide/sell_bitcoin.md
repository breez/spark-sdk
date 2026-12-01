# Selling Bitcoin

The Breez SDK lets users sell their balance for fiat through **MoonPay**. The wallet pays MoonPay in USDC on Solana, and MoonPay pays the user in fiat, for example to their bank account. Selling is only available on mainnet. It requires [USDC/USDT payments](./config.md#usdc-usdt) to be enabled with {{#name cross_chain_config}}.

To let users sell USDC held in another wallet, see [Selling USDC for fiat](./bridging.md#selling-usdc-for-fiat).

## How it works

1. Call {{#name sell_bitcoin}} with the amount to sell and a redirect URL, then open the returned URL in a browser.
2. In MoonPay, the user verifies their identity, enters their payout details and confirms the sale.
3. MoonPay opens the redirect URL with the details of the deposit that completes the sale.
4. The wallet [sends the deposit](#sending-the-deposit): the requested USDC, on Solana, to MoonPay's deposit address.
5. MoonPay pays the user once the deposit arrives.

## Creating the sale

The {{#name amount}} is in USD at 6 decimals, so `1_000_000` is $1. It prefills the sale, and the user can change it in MoonPay. MoonPay also enforces its own minimum and maximum, which the user sees in the checkout.

The {{#name redirect_url}} must be an HTTPS URL, which can be a universal link or an app link. MoonPay doesn't open custom schemes such as `myapp://`.

{{#tabs buying_bitcoin:sell-bitcoin}}

If MoonPay can't complete the sale after the deposit, for example because the payout fails, it returns the USDC to a refund address the SDK set up. The refund arrives in the wallet as an incoming payment: as the token when a [stable balance](./stable_balance.md) is active, otherwise as Bitcoin.

## Sending the deposit

When the user confirms the sale, MoonPay opens the redirect URL with these query parameters added:

| Parameter | Meaning |
| --------- | ------- |
| `transactionId` | MoonPay's id for the sale |
| `baseCurrencyCode` | `usdc_sol`, for USDC on Solana |
| `baseCurrencyAmount` | The USDC amount to send, as a decimal such as `50.00` |
| `depositWalletAddress` | The Solana address to send it to |

Send the deposit as a [USDC/USDT payment](./send_payment.md#usdc-usdt):

1. [Parse](./parse.md) the deposit address, then call {{#name get_cross_chain_routes}} with {{#enum CrossChainRouteFilter::Send}} and the parsed address details. Pick the route whose {{#name asset}} is `USDC` and whose {{#name chain}} is `solana`.
2. Size the payment so that MoonPay receives `baseCurrencyAmount`. When a USDB [stable balance](./stable_balance.md) is active, set {{#name token_identifier}} to USDB and pass the amount in USDB base units. Otherwise pass its value in sats at the current [exchange rate](./fiat_currencies.md).
3. Leave {{#name fee_policy}} at its default, {{#enum FeePolicy::FeesExcluded}}. The fees are then added on top, and MoonPay receives at least the amount it asked for.
4. Show the user the fees, then call {{#name send_payment}}.

<div class="warning">
<h4>Developer note</h4>

- The deposit must reach MoonPay within 48 hours, or MoonPay cancels the sale.
- MoonPay sends a deposit it can't accept, for example one with the wrong amount, back to the address it came from. That address belongs to the cross-chain provider that delivered the USDC, not to the wallet. Send the deposit once, for the amount MoonPay asked for.
</div>
