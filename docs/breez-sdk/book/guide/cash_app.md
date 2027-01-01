# Cash App and USDC/USDT

The SDK can bridge between Cash App and USDC/USDT on external chains (Ethereum-family, Solana, or Tron), in either direction:

- [Cash App to USDC/USDT](./cash_app_to_usdc_usdt.md): a Cash App user pays over Lightning, and the recipient gets the stablecoin on an external chain.
- [USDC/USDT to Cash App](./usdc_usdt_to_cash_app.md): a payer deposits the stablecoin on an external chain, and a Cash App user gets Bitcoin.

In both, the SDK only sets the bridge up. No wallet funds move, and nothing is written to the payment history: the payer funds the order outside the wallet and the cross-chain provider delivers it autonomously. There is no `Payment` row and no event, but you can [track the bridge](./bridging.md#tracking-a-bridge) by its `bridge_id`. Show the quote returned to the user so they know what to expect before they pay.

Both are [bridges](./bridging.md) with a Cash App user on one side. To pay a Spark address, or a USDC/USDT address from another chain, see [Bridging USDC/USDT](./bridging.md).

**Approval required**

Cash App to USDC/USDT is available to approved partners only. To request approval, email <a href="mailto:contact@breez.technology">contact@breez.technology</a> with your API key's email address and a description of your product.

**Cash App link paused**

Cash App has temporarily paused its `cash.app/launch/lightning` link. Until it is back, don't open the `payment_request` or render it as a QR code. Show the Lightning invoice instead, as a QR code to scan in Cash App or as text to paste there. The invoice is the response's `info.deposit_address`. This applies to Cash App to USDC/USDT only. USDC/USDT to Cash App and paying a `$cashtag` are not affected.

## Selecting a route

Both bridges run on a [bridging client](./bridging.md#getting-a-bridging-client). List the recipient's routes with `get_routes`:

- For a stablecoin address, Cash App can fund the routes whose `source` is on `lightning`. Their `destination` is what the recipient receives: the stablecoins first, then any [native coin](./bridging.md#native-coins-and-bitcoin) the address can also be paid in.
- For a Cash App user, the routes' `source` is the stablecoin the payer pays in.

Pick the `BridgeRoutePair` whose side matches the stablecoin you want. A route Cash App can't use fails fast, before any funds move.

## Amounts and fees

On a stablecoin route, the `amount` is in the stablecoin's base units, per its side's `BridgeRoutePairSide.decimals`. At parity it is the USD value: `1_000_000` is 1 USDC (6 decimals), about $1. On a route to a native coin it is in sats. The route's `amount_side` says which [applies](./bridging.md#amount-and-fees).

`fee_policy` controls who absorbs the provider fee, reusing the same `FeePolicy` as the send flow:

- `FeePolicy::FeesExcluded` (default) delivers about the amount to the recipient and adds the fee on top of what the payer pays.
- `FeePolicy::FeesIncluded` takes the fee out of the amount, so the payer pays exactly the amount and the recipient receives less.

The fee includes your [partner fee](./cross_chain_partner_fees.md) if you set one. `max_slippage_bps` bounds the price movement tolerated between quote and delivery, in basis points (1 bps = 0.01%). Left unset, the SDK default applies.

## Paying Cash App from the wallet

To pay a Cash App user from the wallet's own balance, no bridge is needed. A Cash App username prefixed with `$` (e.g. `$alice`) [parses](./parse.md) to the user's Lightning address, `alice@cash.app`, which you pay with [LNURL-Pay](./lnurl_pay.md). A wallet holding a [stable balance](./stable_balance.md) converts it to Bitcoin for the payment automatically.

## Limitations

- **Mainnet only.** Cash App and the cross-chain providers operate against live networks. There is no testnet equivalent.
- **Polling only.** The bridge is funded outside the wallet, so it produces no `Payment` row and no event. Look its status up with `get_bridge_status` when you need delivery confirmation.

---

Identifier casing: `get_info` here is `getInfo` in Swift, Kotlin, JavaScript, React Native and Flutter, and `GetInfo` in Go and C#. Enum variants: `SdkEvent::Synced` is `SdkEvent.SYNCED` in Python, `SdkEvent.synced` in Swift and Flutter, `SdkEventSynced` in Go, and `SdkEvent.Synced` elsewhere.
