# Handling errors

When a `BreezSdk` method fails, it returns an `SdkError` (`SdkException` in Kotlin and C#). Each kind of failure is its own variant, so you can match the ones your app handles and fall back to the error's message for the rest. Some variants carry fields with the detail you need to recover, such as the fee a deposit claim requires. Some variants also carry a {{#name docs_url}} field linking to their section below.

## Catching errors

{{#tabs errors:handle-errors}}

How errors appear differs by language:

- **JavaScript (WASM)**: errors are thrown as standard JavaScript `Error` objects typed as `SdkError`. Use the `kind` property to identify the error variant (e.g. `"networkError"`). The `message` property provides a description, and `docsUrl` is available for errors linked to the guide. There are no per-variant error classes.
- **React Native**: each variant is a class under `SdkError`. Match it with `instanceOf` and read its fields from `inner`.
- **Other languages**: each variant is its own error type or case, with its fields available directly.

Deposits the SDK claims in the background don't throw. When one of those claims fails, the reason is recorded on the deposit's {{#name claim_error}} instead. It uses the same [MaxDepositClaimFeeExceeded](#max-deposit-claim-fee-exceeded), [MissingUtxo](#missing-utxo) and [DepositTooSmall](#deposit-too-small) cases described below, and any other failure is recorded as a generic message. See [Handling the outcome](./onchain_manual_claims.md#handling-the-outcome).

## Error reference

<h3 id="spark-error">
    <a class="header" href="#spark-error">SparkError</a>
</h3>

An operation on the Spark network failed, such as a transfer or a call to the Spark operators. The message carries the underlying cause.

In rare cases a Lightning send still completes after this error, because its funds were already locked for it. Before paying again, check for it as described under [NetworkError](#network-error).

<h3 id="insufficient-funds">
    <a class="header" href="#insufficient-funds">InsufficientFunds</a>
</h3>

The balance can't cover the payment and its fees. {{#name token_identifier}} is set when there are insufficient funds to make a token payment. You can check balances with [{{#name get_info}}](./get_info.md).

<h3 id="invalid-uuid">
    <a class="header" href="#invalid-uuid">InvalidUuid</a>
</h3>

An identifier passed to the SDK is not a valid UUID.

<h3 id="invalid-input">
    <a class="header" href="#invalid-input">InvalidInput</a>
</h3>

The request was rejected as invalid: a malformed address or invoice, a missing or out-of-range value, an option that doesn't apply to the request, or a lookup for something that doesn't exist. The message names the problem. Fix the request rather than retrying it unchanged.

<h3 id="conversion-amount-out-of-range">
    <a class="header" href="#conversion-amount-out-of-range">ConversionAmountOutOfRange</a>
</h3>

A token conversion's amount is outside what the conversion provider accepts, or the balance it would convert from is below the minimum. {{#name too_small}} tells you which way it fell, and {{#name bound_amount}} gives the limit in the base units of the asset converted from when the SDK knows it. Check the limits before converting. See [Fetching conversion limits](./token_conversion.md#fetching-conversion-limits).

<h3 id="cross-chain-amount-out-of-range">
    <a class="header" href="#cross-chain-amount-out-of-range">CrossChainAmountOutOfRange</a>
</h3>

The USDC/USDT provider rejected the amount for the route. {{#name too_small}} tells you whether it fell below the minimum or above the maximum, and the published bound is included when the provider publishes one. See [Amount limits](./cross_chain.md#amount-limits).

<h3 id="cross-chain-route-unavailable">
    <a class="header" href="#cross-chain-route-unavailable">CrossChainRouteUnavailable</a>
</h3>

The USDC/USDT provider won't serve the route. When {{#name temporary}} is set, the provider expects the route back shortly and the same request may succeed later. Otherwise pick another route. See [Amount limits](./cross_chain.md#amount-limits).

<h3 id="cross-chain-disabled">
    <a class="header" href="#cross-chain-disabled">CrossChainDisabled</a>
</h3>

USDC/USDT payments are not enabled on this SDK instance, so every cross-chain call fails, including {{#name get_cross_chain_routes}}. Enable them by setting {{#name cross_chain_config}}, as described in [USDC/USDT configuration](./config.md#usdc-usdt). A [bridging client](./bridging.md) doesn't need it.

<h3 id="fees-changed">
    <a class="header" href="#fees-changed">FeesChanged</a>
</h3>

The fees of a payment changed after it was prepared, so it was not sent. This happens when the fee went up since the prepare, when a fee quote expired and the new one costs more or pays the recipient less, or when a token conversion delivered an amount whose fee is higher than the one shown. Prepare the payment again and show the new fee. See [Lightning](./send_payment.md#bolt11-invoice) and [sending with a stable balance](./stable_balance.md#sending-payments-with-stable-balance).

<h3 id="quote-expired">
    <a class="header" href="#quote-expired">QuoteExpired</a>
</h3>

The fee quote pricing a Lightning payment expired before the payment was sent, so nothing was sent. With [client signing](./client_signing.md), this happens when the user takes longer to approve the package than the quote lasts: build the package again from the same prepare response and have the user sign it. Otherwise, send the payment again with the same prepare response. Either way the payment is quoted again on the same terms, and fails with [FeesChanged](#fees-changed) if its fees went up.

<h3 id="network-error">
    <a class="header" href="#network-error">NetworkError</a>
</h3>

A request to a remote service failed, for example the Spark operators, the Lightning service provider, an LNURL server, the Lightning address service, a fiat rate provider, or a USDC/USDT provider. The message contains the service's response or describes the connection failure.

The payment may still have gone through because the request can reach the service even if the response is lost. Before paying again, either:

- Call {{#name send_payment}} again with the same prepared request and **the same idempotency key**. With the same key, the payment will not be processed twice.
- Once the service is available again, call {{#name sync_wallet}} and look for the payment using {{#name list_payments}}. For Lightning payments, {{#name fetch_lightning_send_status}} can check the status without syncing.

Payments without an idempotency key, such as token payments, cannot be retried safely. Look up their status instead.

<h3 id="storage-error">
    <a class="header" href="#storage-error">StorageError</a>
</h3>

Reading or writing the SDK's local storage failed.

<h3 id="chain-service-error">
    <a class="header" href="#chain-service-error">ChainServiceError</a>
</h3>

The Bitcoin chain service failed, for example while fetching a deposit transaction or the recommended fees. Calls that read the chain, such as {{#name claim_deposit}}, {{#name refund_deposit}}, {{#name recommended_fees}} and unilateral exits, can return it.

<h3 id="max-deposit-claim-fee-exceeded">
    <a class="header" href="#max-deposit-claim-fee-exceeded">MaxDepositClaimFeeExceeded</a>
</h3>

Claiming a deposit costs more than the maximum fee allows, or no maximum fee is set. {{#name required_fee_sats}} gives the fee the claim needs, so you can ask the user to approve it and claim again with a higher maximum. See [Handling the outcome](./onchain_manual_claims.md#handling-the-outcome).

<h3 id="missing-utxo">
    <a class="header" href="#missing-utxo">MissingUtxo</a>
</h3>

The deposit transaction has no output at the given index, so the transaction id or output index doesn't match a real deposit.

<h3 id="deposit-too-small">
    <a class="header" href="#deposit-too-small">DepositTooSmall</a>
</h3>

After the claim fee, the deposit would credit less than the dust limit. No maximum fee makes it claimable, but a drop in on-chain fees can. See [Handling the outcome](./onchain_manual_claims.md#handling-the-outcome).

<h3 id="deposit-claim-in-progress">
    <a class="header" href="#deposit-claim-in-progress">DepositClaimInProgress</a>
</h3>

Another claim on this deposit is already running, or an early claim was already made. It is not a failure to show the user, and it needs nothing from you. See [Claiming a deposit manually](./onchain_manual_claims.md#claiming).

<h3 id="refund-replacement-fee-too-low">
    <a class="header" href="#refund-replacement-fee-too-low">RefundReplacementFeeTooLow</a>
</h3>

A refund for this deposit is already on the network, and the new one doesn't pay enough to replace it. Retry with a fee of at least {{#name required_fee_sats}}. See [Tracking a refund](./onchain_refunds.md#tracking-a-refund).

<h3 id="lnurl-error">
    <a class="header" href="#lnurl-error">LnurlError</a>
</h3>

The LNURL service returned an error while paying or withdrawing. The message carries the service's reason. See [LNURL-Pay](./lnurl_pay.md) and [LNURL-Withdraw](./lnurl_withdraw.md).

<h3 id="signer">
    <a class="header" href="#signer">Signer</a>
</h3>

The signer failed, for example while signing or deriving a key. With an external signer, the message carries the error your signer returned. See [Using an External Signer](./external_signer.md#implementing-a-custom-signer).

<h3 id="optimization-already-running">
    <a class="header" href="#optimization-already-running">OptimizationAlreadyRunning</a>
</h3>

{{#name optimize_leaves}} was called while another optimization, automatic or manual, was still running. See [Controlling optimization timing](./optimize.md#controlling-optimization-timing).

<h3 id="optimization-cancelled">
    <a class="header" href="#optimization-cancelled">OptimizationCancelled</a>
</h3>

The SDK stopped the optimization to free funds for a higher-priority operation, usually a payment. It is not a fault. See [Controlling optimization timing](./optimize.md#controlling-optimization-timing).

<h3 id="insufficient-cpfp-funds">
    <a class="header" href="#insufficient-cpfp-funds">InsufficientCpfpFunds</a>
</h3>

The funding provided for a unilateral exit can't cover its on-chain fees. {{#name required_sats}} is the minimum needed. See [Troubleshooting](./recover_funds.md#troubleshooting).

<h3 id="token-allowance">
    <a class="header" href="#token-allowance">TokenAllowance</a>
</h3>

A token allowance request was refused. {{#name reason}} says why, for example the amount is over a limit, the allowance was revoked or has expired, or a receiver isn't on its recipient list, and {{#name details}} explains it further. See [Token allowances](./token_allowances.md#errors).

<h3 id="generic">
    <a class="header" href="#generic">Generic</a>
</h3>

Any other failure. The message describes what went wrong.
