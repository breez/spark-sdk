# Send and receive USDC/USDT

The SDK can send and receive USDC and USDT between a Spark wallet and several supported external chains: Ethereum-family chains (Arbitrum, Base, and similar EVM networks), Solana, and Tron. The Spark side is either BTC sats or [USDB](./stable_balance.md), the 6-decimal USD-pegged token on Spark. Each payment runs as two legs (a Spark-side transfer and the provider-driven external delivery) reconciled onto a single {{#name Payment}} row.

The send flow is documented on the [Sending payments](./send_payment.md#usdc-usdt) page; the receive flow on the [Receiving payments](./receive_payment.md#usdc-usdt) page. This page covers shared concepts: providers, lifecycle, retry safety, and limitations.

{{#name get_cross_chain_routes}} lists the routes this wallet sends from or receives into, with its {{#name delivery_method}} left unset.

To have a payer on another chain or on Lightning pay a recipient directly, with no funds moving through the SDK, use a [bridging client](./bridging.md). It lists its own routes with {{#name get_routes}}, and also runs the [Cash App bridges](./cash_app.md).

## Supported address formats

{{#name parse}} recognizes cross-chain destinations in the following forms, returning {{#enum InputType::CrossChainAddress}} with the parsed {{#name CrossChainAddressDetails}} — address family, bare address, and optional token contract address, chain id, and amount.

Parsing is for send only. Receives don't take a counterparty address: the receiver chooses a route and the SDK returns a provider-controlled deposit address for the sender to pay.

### Bare addresses

The SDK detects three address families from format alone. A bare address parses with no `contract_address`, `chain_id`, or `amount` — the caller selects the destination chain and asset via {{#name get_cross_chain_routes}}.

- **EVM** — `0x` + 40 hex characters (lowercase or checksummed):
  ```
  0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913
  ```
- **Solana** — base58 encoding of a 32-byte public key:
  ```
  EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v
  ```
- **Tron** — base58check with a `T` prefix (34 characters total):
  ```
  TR7NHqjeKQxGTCi8q8ZY4pL8otSzgjLj6t
  ```

### Canonical URIs

URIs let the recipient encode chain, token contract, and amount alongside the address. Unknown query parameters are ignored.

- **EVM**: [EIP-681](https://eips.ethereum.org/EIPS/eip-681). Native send or ERC-20 transfer; the optional `@<chain_id>` suffix is the EIP-681 chain identifier (e.g. `8453` for Base), and the optional `pay-` prefix after `ethereum:` is accepted. `value=` and `uint256=` are in base units (wei for a native send) and may use scientific notation, so `value=2.014e18` is 2,014,000,000,000,000,000 wei (2.014 ETH). Without them, `amount=`, which EIP-681 doesn't define but wallets such as Edge and Ledger Live write, is read as a decimal number of the asset, as on Solana, so `amount=0.5` is 0.5 ETH:
  ```
  ethereum:<addr>[@<chain_id>]?value=<wei>
  ethereum:<contract>[@<chain_id>]/transfer?address=<to>&uint256=<amount>
  ethereum:<addr>[@<chain_id>]?amount=<amount>
  ```
- **Solana**: a [Solana Pay](https://github.com/solana-foundation/pay/blob/main/typescript/packages/solana-pay/spec/SPEC.md) transfer request. `spl-token=` carries the SPL mint when the destination is an SPL token rather than native SOL. `amount=` is a decimal number of the asset, so `amount=0.01` with the USDC mint asks for 0.01 USDC:
  ```
  solana:<addr>?amount=<amount>&spl-token=<mint>
  ```
- **Tron**: TRC-20 destinations carry the contract on `token=`. `amount=` is a decimal number of the asset, as on Solana:
  ```
  tron:<addr>?amount=<amount>&token=<contract>
  ```

The parsed {{#name amount}} says which unit the URI used: {{#enum CrossChainAmount::BaseUnits}} for an EIP-681 `value=` or `uint256=`, and {{#enum CrossChainAmount::Decimal}} for an `amount=`, kept as the URI writes it (`"5.50"`) so you can show it. Don't convert it to send it. Pass the details to {{#name get_cross_chain_routes}} instead: each route for the token the URI names carries the amount in its own base units in {{#name CrossChainRoutePair.requested_amount}}, rounded up to the route's {{#name CrossChainRoutePair.decimals}}. Leave the amount unset when preparing the payment to deliver it (see [Sending USDC/USDT](./send_payment.md#usdc-usdt)). A native-coin amount, such as SOL or ETH, sets no {{#name CrossChainRoutePair.requested_amount}}, since routes deliver USD stablecoins. {{#name parse}} rejects a URI whose amount is malformed, including an EIP-681 amount that isn't a whole number of base units. It also rejects a Solana Pay request with `reference=` or `memo=`, which Solana Pay requires the payment to carry: a payment made through a provider can't carry them, so the shop that made the link would never detect it.

URIs whose recipient address doesn't match the scheme's address family (e.g. a `solana:` URI carrying an EVM address) are not recognized as cross-chain. Unknown schemes are not recognized as cross-chain either — they may still be classified by another input type if the format matches.

## Providers

{{#name get_cross_chain_routes}} returns the routes offered by each provider, tagged with {{#name CrossChainRoutePair.provider}}.

| Provider     | Direction        | Spark side       | External side                                                | Mechanism                            |
| ------------ | ---------------- | ---------------- | ------------------------------------------------------------ | ------------------------------------ |
| **Orchestra** (Flashnet) | Send + Receive  | BTC sats + USDB | USDC / USDT on Ethereum chains (Arbitrum, Base), Solana, Tron | Spark transfer to a deposit address, then provider bridges to the destination chain |

The provider tag on each {{#name CrossChainRoutePair}} is the source of truth. When the same destination is offered by multiple providers, every route is returned; the caller picks one based on supported source/destination assets, fees, or other preferences.

## Amount limits

Each entry in {{#name CrossChainRoutePair.accepted_assets}} carries an optional {{#name limits}} block: the amount bounds the provider publishes for moving that route with that Spark-side asset.

| Field                          | Meaning                                                              |
| ------------------------------ | -------------------------------------------------------------------- |
| {{#name min_amount}} / {{#name max_amount}}     | Bounds in the base units of the asset paid in: the Spark-side asset on a send, the external asset on a receive |
| {{#name min_usd_cents}} / {{#name max_usd_cents}} | Bounds on the order's value, in USD cents                          |

Bounds are per asset rather than per route, because the same external endpoint can carry a dust floor when moved as sats and none when moved as a token. Either denomination can be absent, and a provider may publish none at all, so treat a missing bound as "no published limit" rather than as zero.

On a send of BTC to USDC or USDT, {{#name min_usd_cents}} and {{#name max_usd_cents}} bound the amount delivered. With {{#enum FeePolicy::FeesExcluded}}, the minimum is the smallest amount the recipient can receive. With {{#enum FeePolicy::FeesIncluded}}, the payment must also cover the route's fees, which on some routes are a dollar or more.

Validate the amount against the bounds before preparing the payment. A route can enforce a tighter bound than it publishes, so an amount inside the published band can still be rejected at prepare.

A rejected amount surfaces as {{#enum SdkError::CrossChainAmountOutOfRange}}, carrying {{#name too_small}} for the direction and the published bound in whichever denominations the provider publishes.

A route the provider won't serve surfaces as {{#enum SdkError::CrossChainRouteUnavailable}}. {{#name temporary}} indicates that a route is currently unavailable and the same request may succeed later, rather than requiring another route.

When {{#name cross_chain_config}} is unset, every cross-chain call, including {{#name get_cross_chain_routes}}, fails with {{#enum SdkError::CrossChainDisabled}}. Enable it as described in [USDC/USDT configuration](./config.md#usdc-usdt). A [bridging client](./bridging.md) doesn't need it.

## Slippage

Cross-chain slippage protects against price movement between quote and delivery. Values are expressed in basis points (1 bps = 0.01%).

Resolution at prepare/receive time:

1. The per-request {{#name max_slippage_bps}} on the request if set.
2. Otherwise, the SDK falls back to {{#name default_slippage_bps}} on {{#name CrossChainConfig}} from [the SDK configuration](./config.md#usdc-usdt).
3. Otherwise, the built-in default of 100 bps (1%) is used.

Values outside 10 to 500 are rejected at both config validation and per-request validation.

## Target overpay

On sends with {{#enum FeePolicy::FeesExcluded}} and receives with {{#enum CrossChainFeeMode::FeesExcluded}}, the SDK pads the user's target amount by {{#name target_overpay_bps}} so the realized delivery lands at or above target despite provider slippage.

Resolution at prepare/receive time:

1. The per-request {{#name target_overpay_bps}} on the request if set.
2. Otherwise, the SDK falls back to {{#name default_target_overpay_bps}} on {{#name CrossChainConfig}}.
3. Otherwise, the built-in default of 15 bps is used.

Values outside 0 to 500 are rejected at both config validation and per-request validation. Sends with {{#enum FeePolicy::FeesIncluded}} and receives with {{#enum CrossChainFeeMode::FeesIncluded}} ignore this field.

## Partner fees

You can add your own fee to these payments from the [partner portal](https://partners.breez.technology/). See [Earning fees on USDC/USDT payments](./cross_chain_partner_fees.md).

## Status lifecycle

The Spark-side transfer and the external cross-chain leg have distinct status fields. They are tracked separately on the persisted {{#name Payment}} row so each can settle independently.

| Field                                                 | Reflects                                                                    |
| ----------------------------------------------------- | --------------------------------------------------------------------------- |
| {{#name status}}                                      | The Spark-side transfer (outbound on send; inbound claim on receive)        |
| {{#name conversion_info.status}}                      | The provider-driven cross-chain leg                                         |
| {{#name conversion_info.delivered_amount}}            | Final amount delivered to the recipient, set when terminal                  |
| {{#name conversion_info.external_tx_hash}}            | Transaction on the non-Spark chain: the delivery, or the funding deposit    |
| {{#name conversion_info.refund_tx_hash}}              | Transaction that refunded the payer, set once refunded                      |

The cross-chain status walks one of:

- **{{#enum ConversionStatus::Pending}}**: deposit/transfer submitted, provider working on the cross-chain leg.
- **{{#enum ConversionStatus::Completed}}**: provider reports the order terminal-successful; {{#name delivered_amount}} is set, and {{#name external_tx_hash}} identifies the transaction on the non-Spark chain: the delivery on a send, the funding deposit on a receive. Boltz-provider conversions leave the hash unset.
- **{{#enum ConversionStatus::RefundNeeded}}**: the cross-chain leg was rejected after deposit (typically because the realized rate exceeded {{#name max_slippage_bps}}); the deposit is awaiting refund. *(send only)*
- **{{#enum ConversionStatus::Refunded}}**: the provider refunded the payer: the amount sent on a send, the sender's deposit on a receive. {{#name refund_tx_hash}} identifies the refund transaction when the provider reports one.
- **{{#enum ConversionStatus::Failed}}**: terminal failure with no refund pending.

A background monitor runs while the SDK is active and reconciles non-terminal payments by polling the provider. When it changes the conversion info of a payment that was already reported, the SDK emits {{#enum SdkEvent::PaymentMetadataUpdated}} with the updated payment. On a receive, the inbound payment carries its {{#name conversion_info}} from its first event, with the same {{#name quote_id}} as the {{#name cross_chain_info}} returned for the receive. The delivered amount and the deposit transaction follow in that event once the provider confirms the order.

If a payment's cross-chain leg stays {{#enum ConversionStatus::Pending}} or fails without a refund, see [USDC/USDT orders](./reporting_an_issue.md#usdc-usdt-orders).

## Send

### Quote expiry

Each cross-chain send prepare response carries an {{#name expires_at}} quote-expiry timestamp on {{#enum SendPaymentMethod::CrossChainAddress}}. If the quote has expired by the time you call {{#name send_payment}}, you must re-prepare to obtain a fresh quote (with a new {{#name expires_at}}) and try again.

<h3 id="retry-safety">Retry safety</h3>

Calling {{#name send_payment}} is safe to retry on transient errors **only when the send has no token-transfer leg.** Whether the source asset displayed on the route is BTC or USDB is not the determinant — what matters is the actual first leg the SDK executes.

#### Sends with no token leg

When the first leg is a Spark sats transfer (Orchestra with a BTC source), the SDK threads a deterministic transfer id through to the underlying Spark transfer. Retrying with the same {{#name PrepareSendPaymentResponse}} produces the same transfer id, and the Spark protocol returns the original transfer instead of firing a new one — no double-deposit.

Two ways to drive idempotency:

1. **Pass a caller-supplied {{#name idempotency_key}}** on {{#name SendPaymentRequest}}. The top-level dispatcher first looks for an existing payment with that id and short-circuits the retry if found; otherwise the key is used as the Spark transfer id.
2. **Omit {{#name idempotency_key}}** — the SDK derives a deterministic UUIDv5 from the provider's quote/swap id. Re-sending the same prepared shape produces the same id and dedupes at the Spark protocol layer even if the first attempt's persistence step never completed.

#### Sends with a token leg

When the first leg is a token transfer at the Spark protocol layer, there is no upstream idempotency hook. The dispatcher rejects a caller-supplied {{#name idempotency_key}} with {{#enum SdkError::InvalidInput}}, and a retry can fire a second token transfer and overpay.

This arises in two ways for a cross-chain send:

- **Direct token send** — USDB source on Orchestra. The first leg is a USDB transfer to the provider deposit address.
- **Token conversion** — USDB balance routed over a route whose Spark side takes only sats. The SDK auto-converts USDB → BTC via the [stable-balance](./stable_balance.md) flow before the provider leg; that conversion is itself a token transfer.

This matches the existing contract for direct token sends.

If you need at-most-once semantics in either of these cases, debounce retries at the application layer until the SDK either returns a payment or a terminal error.

## Receive

The receiver picks a route, sets an `amount` in the source asset's base units (`route.decimals`; USD-stable parity, so `1_000_000` is one USD on any 6-decimal route), and gets back a provider-controlled deposit address to share with the sender. See [Receive payment](./receive_payment.md#usdc-usdt) for the full request shape and fee-mode semantics.

### Destination selection

The {{#name destination}} on {{#enum ReceivePaymentMethod::CrossChain}} is a {{#name SparkAsset}} indicating which Spark-side asset the receiver wants to land. When unset, the SDK auto-picks: the wallet's active stable-balance token if the route supports landing it, otherwise BTC. An explicit choice must appear in the selected {{#name CrossChainRoutePair.accepted_assets}}.

To force a specific destination, build a {{#name SparkAsset}} variant: {{#enum SparkAsset::Bitcoin}} for BTC, or {{#enum SparkAsset::Token}} carrying the Spark {{#name token_identifier}} (the `btkn1...` bech32m id from {{#name CrossChainRoutePair.accepted_assets}}) for USDB or any other supported token.

### Quote expiry

The receive prepare response carries an {{#name expires_at}} timestamp. The SDK does not gate on it: Orchestra reprices late deposits at the live rate. The receive monitor keeps probing for the deposit for 24 hours past {{#name expires_at}} before locally closing the row as unfunded; late deposits inside that window still link correctly.

### Paying from Solana

On Solana, the deposit address is a wallet address, not a token account. Each quote has its own, so it holds no USDC or USDT token account yet.

Most wallet apps, such as Phantom, create the token account when sending, so a payer using one needs no extra step. A transaction built in code must create the deposit address's associated token account for the route's mint (e.g. with `createAssociatedTokenAccountIdempotentInstruction` from `@solana/spl-token`), then transfer to that account. A transfer to the deposit address itself fails, and no funds move. Creating the account costs the payer a small rent deposit (at most about 0.002 SOL).

EVM and Tron deposits need no extra step, since token balances live in the token contract.

### Refunds and failures

If the provider can't complete a receive, for example because the deposit is below the route's minimum, it fails the order or refunds the deposit. A refund goes to the {{#name refund_address}} on {{#enum ReceivePaymentMethod::CrossChain}}: the payer's address on the route's chain, which can't be a token contract. Without one, the provider refunds to the address the deposit came from, but only when that is safe.

<div class="warning">
<h4>Developer note</h4>
A refund address is required when the payer sends from an exchange. Exchanges send from shared addresses, which the provider never refunds to, so without one a deposit it can't deliver waits for manual recovery. It is also advised for deposits from BSC and Tron. Ask the payer for an address they control on the route's chain.
</div>

Either way nothing arrives over Spark, so the SDK records a receive {{#name Payment}} with status {{#enum PaymentStatus::Failed}} and emits {{#enum SdkEvent::PaymentFailed}}. Its amount is what the quote expected to deliver. A receive into a token is recorded as a token payment with an empty {{#name tx_hash}}, since no token transaction took place. The payment's {{#name conversion_info}} carries the receive's {{#name quote_id}}, the deposit in {{#name asset_amount_in}} and {{#name external_tx_hash}}, and the status {{#enum ConversionStatus::Refunded}} or {{#enum ConversionStatus::Failed}}. A refund also carries its {{#name refund_tx_hash}}.

## Limitations

- **Mainnet only.** Cross-chain providers operate against live external networks; there is no testnet equivalent in the SDK today.
- **Background tasks required.** Both providers depend on background monitors to reconcile delivery status. {{#name cross_chain_config}} is incompatible with {{#name background_tasks_enabled}} disabled.
- **Token-leg sends have no idempotency guarantee.** Applies to a direct USDB send and to any USDB-funded send that auto-converts through bitcoin. See [Retry safety](#retry-safety) above.

## Supported chains

| Chain family | Asset | Chains |
| ------------ | ----- | ------ |
| EVM    | USDC | Arbitrum One, Avalanche, Base, BSC, Codex, Ethereum, HyperCore (send only), HyperEVM, Ink, Linea, Monad, Optimism, Plume, Polygon PoS, Sei, Sonic, Tempo, Unichain, World Chain, XDC |
| EVM    | USDT | Arbitrum One, Berachain, BSC, Conflux eSpace, Corn, Ethereum, Flare, Hedera, HyperEVM, Ink, Mantle, MegaETH, Monad, Morph, Optimism, Plasma, Polygon PoS, Rootstock, Sei, Stable, Tempo, Unichain, XLayer |
| Solana | USDC | |
| Solana | USDT | |
| Tron   | USDT | |
