# Receiving payments

Once the SDK is initialized, you can directly begin receiving payments. The SDK supports receiving via Lightning, Bitcoin, Spark, and USDC/USDT into Spark from a supported external chain.

## Lightning

### BOLT11 invoice

When receiving via Lightning, we can generate a BOLT11 invoice to be paid. Setting the invoice amount fixes the amount the sender should pay.

To create an invoice for another Spark wallet, set {{#name receiver_identity_public_key}} to that wallet's identity public key. Creating the invoice requires only the receiver's public key, not their private keys.

**Note:** the payment may fallback to a direct Spark payment (if the payer's client supports this).

To create the invoice with your own preimage, set {{#name preimage}}. Each invoice needs a new random preimage. An invoice with a user-created preimage never includes a Spark address.

The response's {{#name fee}} is what receiving costs, so show it to the user. It is zero unless your [partner fee](./lightning_partner_fees.md) applies to the invoice. By default the payer covers it: the invoice is issued for the amount plus the fee, and you receive the amount. Set {{#name fee_policy}} to {{#enum FeePolicy::FeesIncluded}} to issue the invoice for exactly the amount and deduct the fee from what you receive. An invoice without an amount always deducts the fee, so its fee is a {{#enum ReceiveFee::Rate}} of what the payer sends. With {{#name prefer_spark_over_lightning}} enabled the invoice carries your Spark address, which a payer could use to skip the fee, so no partner fee applies to it.

{{#tabs receive_payment:receive-payment-lightning-bolt11}}

If you serve your own LNURL-pay endpoint ([LUD-06](https://github.com/lnurl/luds/blob/luds/06.md)), the invoice you return must commit to the metadata you sent the payer. Set {{#name description}} to {{#enum Bolt11InvoiceDescription::Hash}} with the hex-encoded SHA-256 of that exact metadata string. The invoice then carries the hash instead of a text description. The invoice must also be for exactly the amount the payer asked for, so set {{#name fee_policy}} to {{#enum FeePolicy::FeesIncluded}}.

{{#tabs receive_payment:receive-payment-lightning-bolt11-description-hash}}

### LNURL-Pay & Lightning address

To receive via LNURL-Pay and/or a Lightning address, follow [these instructions](/guide/receive_lnurl_pay.md).

> Note: Lightning payments work in Spark even if the receiver is offline. To understand how it works under the hood, read [this](https://docs.spark.money/learn/lightning).

## Bitcoin

For on-chain payments you can generate a Bitcoin deposit address to receive payments. By default the existing address is returned; you can optionally request a new address to rotate to a fresh one for improved privacy. All previously generated addresses remain monitored.

On-chain deposits go through the following lifecycle:

1. **Detected**: The SDK detects the deposit, often while it is still in the mempool, and emits a {{#enum SdkEvent::NewDeposits}} event.
2. **Claimed automatically**: After **3 on-chain confirmations** the SDK attempts a standard claim. With a high enough [max claim fee](/guide/config.md#max-deposit-claim-fee) it can credit the deposit sooner, even before it confirms, through an [instant or expedited claim](/guide/onchain_claims.md#how-deposits-are-claimed).
3. **Claimed or unclaimed**: If claiming succeeds, the funds are added to your balance. If it fails (e.g. fees too high), the deposit remains unclaimed and can be [manually claimed or refunded](/guide/onchain_claims.md).

{{#tabs receive_payment:receive-payment-onchain}}

To track deposits that have not reached the standard claim depth yet, use {{#name list_unclaimed_deposits}} and filter by the {{#name is_mature}} field:

{{#tabs refunding_payments:list-pending-deposits}}

## Spark

For payments between Spark users, you can use a Spark address or generate a Spark invoice to receive payments.

### Spark address

Spark addresses are static.

{{#tabs receive_payment:receive-payment-spark-address}}

### Spark invoice

Spark invoices are single-use and may impose restrictions on the payment, such as amount, expiry, and who is able to pay it.

{{#tabs receive_payment:receive-payment-spark-invoice}}

<h2 id="usdc-usdt">
    <a class="header" href="#usdc-usdt">USDC/USDT</a>
</h2>

Cross-chain receive is supported only via the Orchestra provider. Receive USDC or USDT from a sender on one of several supported chains: Ethereum-family chains (Arbitrum, Base, and similar EVM networks), Solana, and Tron. The receiver lands either BTC sats or [USDB](./stable_balance.md) (a 6-decimal USD-pegged token on Spark) on the Spark side. This feature must be enabled in [the SDK configuration](./config.md#usdc-usdt) before using. See [USDC/USDT](./cross_chain.md) for provider details and the status lifecycle.

Call {{#name get_cross_chain_routes}} with {{#enum CrossChainRouteFilter::Receive}} to discover supported source assets. Leave its {{#name delivery_method}} unset to list the routes that deliver to this wallet. Each {{#name CrossChainRoutePair}} names the provider, source chain and asset, decimals, optional token contract address, and the Spark-side destinations the route lands ({{#name CrossChainRoutePair.accepted_assets}}).

{{#tabs cross_chain:cross-chain-get-receive-routes}}

Build {{#enum ReceivePaymentMethod::CrossChain}} with the chosen route and an `amount`.

Set {{#name refund_address}} to the payer's address on the route's chain, where a deposit the provider can't deliver is returned. It is required when the payer sends from an exchange. See [Refunds and failures](./cross_chain.md#refunds-and-failures).

The {{#name amount}} on {{#enum ReceivePaymentMethod::CrossChain}} is in the source asset's base units, per the route's {{#name CrossChainRoutePair.decimals}}. USD-stable sources sit at USD parity, so `1_000_000` is 1 USDC (6 decimals), about $1.

{{#name fee_mode}} controls what the amount means:

- {{#enum CrossChainFeeMode::FeesExcluded}} (default): `amount` is the receiver's target on Spark. The SDK pads the sender's deposit to cover provider fees plus an overpay buffer.
- {{#enum CrossChainFeeMode::FeesIncluded}}: `amount` is the deposit the sender pays. The receiver lands `amount - fees`.

{{#name destination}} picks which Spark-side asset the receiver wants delivered. Left unset, the SDK auto-picks the wallet's active stable-balance token if the route supports it, otherwise BTC (converted from the USD amount via the live BTC/USD rate).

{{#name max_slippage_bps}} (10 to 500) bounds the price movement tolerated between quote and delivery. {{#name target_overpay_bps}} (0 to 500) sets the FeesExcluded overpay buffer. Left unset, the SDK defaults apply.

The {{#name payment_request}} field carries an EIP-681 URI for EVM routes and the bare deposit address for Solana and Tron. A Solana transfer built in code must also create the deposit address's token account, which wallet apps do on their own (see [Paying from Solana](./cross_chain.md#paying-from-solana)). The {{#name cross_chain_info}} block surfaces the bare deposit address, deposit amount, expected receive amount, destination denomination, and quote {{#name expires_at}}. Its {{#name quote_id}} is also in the {{#name conversion_info}} of the incoming payment, which matches the payment to this receive. The receiver pays no fee, since the sender's deposit covers it.

The provider's fee in {{#name service_fee_amount}} is in its own asset, {{#name service_fee_asset}}, which can differ from both the deposit and the destination asset. Format it with {{#name service_fee_asset_decimals}}, not the route's decimals. The fee includes your [partner fee](./cross_chain_partner_fees.md) if you set one.

{{#tabs cross_chain:cross-chain-receive}}

## Event Flows

Once a receive payment is initiated, you can follow and react to the different payment events using the guide below for each payment method. See [listening to events](/guide/events.md) for how to subscribe to events.

The {{#enum SdkEvent::Synced}} event is also emitted as the SDK syncs in the background. See [fetching the balance](/guide/get_info.md) for the recommended pattern for refreshing the balance and payments list.

### Lightning

| Event                | Description                                                       | UX Suggestion                                    |
| -------------------- | ----------------------------------------------------------------- | ------------------------------------------------ |
| **PaymentPending**   | The Spark transfer was detected and the claim process will start. | Show payment as pending.                         |
| **PaymentSucceeded** | The Spark transfer is claimed and the payment is complete.        | Show the payment as complete and call {{#name get_info}} to read the updated balance. The SDK refreshes the cached balance before emitting this event. See [fetching the balance](/guide/get_info.md). |

### Bitcoin

The following events are emitted in order during the deposit lifecycle. See [Listening to events](/guide/events.md) for how to subscribe.

| Event                 | Description                                                                                                                              | UX Suggestion                                                                                               |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| **NewDeposits**       | New deposits were detected. Each deposit includes a {{#name is_mature}} field indicating whether it has reached the standard claim depth. | Show the deposit to the user as pending until it is claimed.          |
| **ClaimedDeposits**   | The SDK successfully claimed confirmed deposits.                                                                                         |                                                                                                             |
| **UnclaimedDeposits** | Claiming failed (e.g. fee exceeded the configured maximum or the UTXO could not be found).                                               | Allow the user to manually claim or refund. See [Claiming on-chain deposits](/guide/onchain_claims.md). |
| **PaymentPending**    | The Spark transfer was detected and the claim process will start.                                                                        | Show payment as pending.                                                                                    |
| **PaymentSucceeded**  | The Spark transfer is claimed and the payment is complete.                                                                               | Show the payment as complete and call {{#name get_info}} to read the updated balance. The SDK refreshes the cached balance before emitting this event. See [fetching the balance](/guide/get_info.md).                                                            |

### Spark

| Event                | Description                                                                                                                                                                                          | UX Suggestion                                    |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------ |
| **PaymentPending**   | The Spark transfer was detected and the claim process will start. For Spark HTLC payments, the claim will only start once the HTLC is claimed. For more details see [Spark HTLC payments](htlcs.md). | Show payment as pending.                         |
| **PaymentSucceeded** | The Spark transfer is claimed and the payment is complete.                                                                                                                                           | Show the payment as complete and call {{#name get_info}} to read the updated balance. The SDK refreshes the cached balance before emitting this event. See [fetching the balance](/guide/get_info.md). |

<h4 id="usdc-usdt-1">
    <a class="header" href="#usdc-usdt-1">USDC/USDT</a>
</h4>

| Event                | Description                                                                                          | UX Suggestion                                    |
| -------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------ |
| **PaymentPending**   | The sender's deposit was detected and the inbound Spark transfer claim is in progress.               | Show payment as pending.                         |
| **PaymentSucceeded** | The inbound Spark transfer is claimed and the payment is complete.                                   | Show the payment as complete and call {{#name get_info}} to read the updated balance. The SDK refreshes the cached balance before emitting this event. See [fetching the balance](/guide/get_info.md). |
| **PaymentMetadataUpdated** | The provider confirmed the order: the payment's {{#name conversion_info}} now carries the delivered amount and the deposit transaction. The payment is reported with its {{#name conversion_info}} from its first event on, so this only completes it. | Refresh the payment in the UI with the details carried by the event. |
| **PaymentFailed** | The provider refunded the deposit to the sender or failed the order, so nothing was received. See [refunds and failures](./cross_chain.md#refunds-and-failures). | Show the payment as failed. When its {{#name conversion_info}} status is {{#enum ConversionStatus::Refunded}}, tell the user the deposit was sent back. |
