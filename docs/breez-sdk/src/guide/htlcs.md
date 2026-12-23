# Conditional Payments

Conditional payments use Hash Time-Locked Contracts (HTLCs) to lock funds with a cryptographic hash of a secret preimage and an expiration time. The payment can only be claimed by revealing the preimage before expiration. If not claimed in time, the funds are automatically returned to the sender. This enables use cases like atomic cross-chain swaps.

The SDK supports both sending conditional payments via Spark HTLCs and receiving them via HODL invoices.

<div class="warning">
<h4>Developer note</h4>
Preimages are required to be unique and are not managed by the SDK. It is your responsibility as a developer to manage them, including how to generate them, store them, and provide them when claiming payments.
</div>

## Sending Spark HTLC payments

HTLC payments use the standard payment API described in [Sending payments](send_payment.md). To create an HTLC payment, prepare the payment normally, then provide the Spark HTLC options when [sending](send_payment.md#spark). These options include the payment hash (SHA-256 hash of the preimage) and the expiry duration. The preimage must be 32 bytes, as on Lightning: the receiver cannot claim an HTLC locked to the hash of a preimage of another length, and the Spark operators return it to the sender when it expires.

{{#tabs htlcs:send-htlc-payment}}

## Receiving using HODL invoices

You can receive using HODL invoices: Lightning invoices where the payment is held until you claim it by revealing the preimage. To create one, provide a {{#name payment_hash}} when calling {{#name receive_payment}} with the {{#enum ReceivePaymentMethod::Bolt11Invoice}} payment method. To create one for another Spark wallet, also set {{#name receiver_identity_public_key}}. That wallet then claims the payment, so it needs the preimage. The wallet that created the invoice cannot claim it.

{{#tabs htlcs:receive-hodl-invoice-payment}}

## Listing claimable conditional payments

Once detected, claimable HTLC payments are immediately listed as pending in the [list of payments](/guide/list_payments.md). Additionally, a {{#enum SdkEvent::PaymentPending}} event is emitted to notify your application. See [Listening to events](/guide/events.md) for more details.

To list only claimable HTLC payments, you can filter by HTLC status. This works for both Spark HTLC payments and HODL invoices.

{{#tabs htlcs:list-claimable-htlc-payments}}

## Looking up conditional payments by payment hash

To see every HTLC payment locked to a payment hash, call {{#name fetch_htlc_payments}}. It queries the Spark operators directly, so the result does not depend on the local payment history. Payments that were already claimed or returned are included, newest first. Each one carries its payment ID, whether it was sent or received, the amount and the HTLC details. The amount of a received payment is what your wallet gets. The amount of a sent one includes the fees.

This works for both Spark HTLC payments and HODL invoices. When a [partner fee](./lightning_partner_fees.md) applies, a payment to an invoice that another wallet created for yours is missing: a HODL invoice created on your behalf, or a payment to your Lightning address. That payment is still in the list of payments.

{{#tabs htlcs:fetch-htlc-payments}}

## Claiming conditional payments

To claim an HTLC payment, provide the preimage that matches the payment hash. This works for both Spark HTLC payments and HODL invoices.

A payment hash can be locked again by a new HTLC after an earlier one was returned to the sender. To claim one specific payment, set {{#name transfer_id}} to its payment ID. The claim then fails if the claimable HTLC is a different payment.

Set {{#name min_amount_sats}} to the least you expect to receive, after any [partner fee](./lightning_partner_fees.md). If the HTLC pays your wallet less, the claim fails and the preimage is not revealed. When you don't set it, the SDK uses what your wallet gets from the HODL invoice it created for that payment hash. If you created several, the highest amount counts, even after the invoice with that amount has expired.

<div class="warning">
<h4>Developer note</h4>

The SDK only knows the amount of a HODL invoice that has one, and that your wallet created for itself with the storage it uses now. In every other case, such as a Spark HTLC or an invoice created on another device or by another wallet, an HTLC of any amount is claimed unless you set {{#name min_amount_sats}}.

If you deliver anything before you claim, such as your side of a swap, first compare the amount of the pending payment with the one you expect: the check on claim comes too late to protect you.

</div>

{{#tabs htlcs:claim-htlc-payment}}
