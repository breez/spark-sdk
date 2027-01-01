# Client signing

Client signing lets a server drive payments while the key that approves them stays with the user. The server prepares the payment and builds a small package that describes it, the user reviews and signs the package on their side, and the server publishes it to complete the payment.

Use it when the SDK runs on your server, for example hosting wallets for many users, and the server must not be able to send payments on its own. It works for Spark addresses and invoices, Lightning invoices, token payments, Bitcoin addresses and LNURL payments.

Client signing is fully opt-in. Without it, {{#name send_payment}} works as described in [Sending payments](send_payment.md).

## How it works

1. **Prepare** on the server with {{#name prepare_send_payment}}, exactly as in [Sending payments](send_payment.md). This validates the input and returns the fees.
2. **Build** on the server with {{#name build_unsigned_transfer_package}}. This returns the one item the user needs to sign. It carries the amount, fee and destination of the payment.
3. **Sign** on the user's side. The user reviews the package and signs it with their signer.
4. **Publish** on the server with {{#name publish_signed_transfer_package}} to complete the payment.

Sometimes the wallet first needs to re-shape its funds so it can send the exact amount (a denomination swap). That swap also needs the user's signature, so it arrives as its own package: publishing it returns {{#enum PublishSignedTransferPackageResponse::SwapCompleted}}, and you build again from the same prepare response. Repeat until publishing returns {{#enum PublishSignedTransferPackageResponse::PaymentSent}}.

The server keeps no state between these steps. Everything needed to complete the payment travels inside the requests and responses, so building and publishing can happen in different processes or on different instances. This fits the [multi-user configuration](server_mode.md), where an SDK instance is built per request.

## Signing on the user's side

The user's side does not need a connected SDK, only a signer that holds the user's key: any {{#name ExternalSparkSigner}} implementation (see [Using an External Signer](external_signer.md)), whether it runs on the user's device or fronts a remote signing service.

The package tells the user exactly what they are approving: the amount, the fee and the destination. Show these to the user before signing. Sign Transfer and Swap packages with {{#name prepare_transfer}}, and Token packages with {{#name prepare_token_transaction}}. A Transfer package for a Lightning payment priced by a partner fee quote also carries a {{#name sign_quote}} request: sign it with {{#name sign_quote}} too, which approves how the payment is split between its recipients:

{{#tabs client_signing:client-signing-sign-package}}

<h2 id="driving-the-send">
    <a class="header" href="#driving-the-send">Driving the send from the server</a>
</h2>

Prepare once, then repeat build, sign and publish until the payment is sent:

{{#tabs client_signing:client-signing-send}}

### Bitcoin

For Bitcoin addresses, choose the confirmation speed when building the package. The fee, and therefore what the user signs, depends on it:

{{#tabs client_signing:client-signing-build-onchain-options}}

### Lightning

For BOLT11 invoices the build options work like the send options in [Sending payments](send_payment.md#lightning-1): {{#name prefer_spark}} sends via a direct Spark transfer when the invoice also contains a Spark address, and {{#name completion_timeout_secs}} controls how long publishing waits for the payment to complete before returning it while still pending:

{{#tabs client_signing:client-signing-build-bolt11-options}}

### Tokens

Token payments follow the same loop. Prepare with a token identifier as in [Token payments](token_payments.md). The package amounts are in the token's base units, and the user signs with {{#name prepare_token_transaction}}. A Token package with {{#name is_swap}} set means the wallet first needs to combine token outputs: publishing it returns {{#enum PublishSignedTransferPackageResponse::SwapCompleted}}, just like the Bitcoin case.

## LNURL-Pay

LNURL payments have their own pair of methods, because completing them includes the LNURL exchange with the recipient's service. Prepare with {{#name prepare_lnurl_pay}} as in [LNURL-Pay](lnurl_pay.md), then run the same loop with {{#name build_unsigned_lnurl_pay_package}} and {{#name publish_signed_lnurl_pay_package}}. The result carries the LNURL response, including any success action:

{{#tabs client_signing:client-signing-lnurl-pay}}

## Pulls

Pulls from a token allowance have their own pair of methods. Prepare with {{#name prepare_pull_payment}} as in [Token allowances](token_allowances.md), then build with {{#name build_unsigned_pull_package}}, sign the package's {{#name prepare_token_transaction}} on the spender's side, and publish with {{#name publish_signed_pull_package}}. Publishing the same signed package again is the retry, and refreshes a {{#enum PaymentStatus::Pending}} pull. Retry under the same rule as {{#name pull_payment}}: see [Retrying](token_allowances.md#retrying).

The pull must be published before the package's {{#name expiry_time}}, at most 5 minutes after preparing it, so the spender has to approve it within that window.

{{#tabs client_signing:client-signing-pull}}

## Failures and retries

- Publishing the same signed package twice returns the same result, so it is safe to retry after a lost response or a network error.
- If publishing fails because the wallet's funds moved or fees changed since the package was built, prepare again and restart the loop with a fresh package.
- A Lightning package priced by a partner fee quote must be published before the quote's {{#name expires_at}}, which leaves the user at least a minute to approve it. Past that, publishing fails with [QuoteExpired](./errors.md#quote-expired): build the package again from the same prepare response and have the user sign it.
- If a Lightning payment priced by a partner fee quote fails, prepare it again before building another package.
- Never reuse a signature for a changed payment. Any change to the amount, fee or destination needs a new package, reviewed and signed by the user.

## Remote signers

The signature does not have to come from a device holding the mnemonic. Any {{#name ExternalSparkSigner}} implementation can sign the package, including one backed by a remote signing service. With Turnkey, a policy can require the end user to approve the transfer signing while the server runs the rest; see [Using Turnkey](turnkey.md#user-approved-payments).

## Limitations

- Payments with a conversion step (see [Converting tokens](token_conversion.md)) are not supported.
- USDC/USDT cross-chain sends are not supported.
