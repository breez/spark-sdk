# Conditional Payments

Conditional payments use Hash Time-Locked Contracts (HTLCs) to lock funds with a cryptographic hash of a secret preimage and an expiration time. The payment can only be claimed by revealing the preimage before expiration. If not claimed in time, the funds are automatically returned to the sender. This enables use cases like atomic cross-chain swaps.

The SDK supports both sending conditional payments via Spark HTLCs and receiving them via HODL invoices.

**Developer note**

Preimages are required to be unique and are not managed by the SDK. It is your responsibility as a developer to manage them, including how to generate them, store them, and provide them when claiming payments.

## Sending Spark HTLC payments

HTLC payments use the standard payment API described in [Sending payments](send_payment.md). To create an HTLC payment, prepare the payment normally, then provide the Spark HTLC options when [sending](send_payment.md#spark). These options include the payment hash (SHA-256 hash of the preimage) and the expiry duration. The preimage must be 32 bytes, as on Lightning: the receiver cannot claim an HTLC locked to the hash of a preimage of another length, and the Spark operators return it to the sender when it expires.

```typescript
const paymentRequest = '<spark address>'
// Set the amount you wish to pay the receiver
const amountSats = BigInt(50_000)
const prepareRequest = {
  paymentRequest: new PaymentRequest.Input({ input: paymentRequest }),
  amount: amountSats,
  tokenIdentifier: undefined,
  conversionOptions: undefined,
  feePolicy: undefined
}
const prepareResponse = await sdk.prepareSendPayment(prepareRequest)

// If the fees are acceptable, continue to create the HTLC Payment
if (prepareResponse.paymentMethod?.tag === SendPaymentMethod_Tags.SparkAddress) {
  const fee = prepareResponse.paymentMethod.inner.fee
  console.debug(`Fees: ${fee} sats`)
}

const preimage = '<32-byte unique preimage hex>'
const preimageBuffer = Buffer.from(preimage, 'hex')
const paymentHash = createHash('sha256').update(preimageBuffer).digest('hex')

// Set the HTLC options
const options = new SendPaymentOptions.SparkAddress({
  htlcOptions: {
    paymentHash,
    expiryDurationSecs: BigInt(1000)
  }
})

const request = {
  prepareResponse,
  options,
  idempotencyKey: undefined
}
const sendResponse = await sdk.sendPayment(request)
const payment = sendResponse.payment
```



## Receiving using HODL invoices

You can receive using HODL invoices — Lightning invoices where the payment is held until you claim it by revealing the preimage. To create one, provide a `paymentHash` when calling `receivePayment` with the `ReceivePaymentMethod.Bolt11Invoice` payment method.

```typescript
const preimage = '<32-byte unique preimage hex>'
const preimageBuffer = Buffer.from(preimage, 'hex')
const paymentHash = createHash('sha256').update(preimageBuffer).digest('hex')

const response = await sdk.receivePayment({
  paymentMethod: new ReceivePaymentMethod.Bolt11Invoice({
    description: new Bolt11InvoiceDescription.Memo({ memo: 'HODL invoice' }),
    amountSats: BigInt(50_000),
    expirySecs: undefined,
    paymentHash,
    receiverIdentityPublicKey: undefined,
    preimage: undefined
  })
})

const invoice = response.paymentRequest
console.log(`HODL invoice: ${invoice}`)
```



## Listing claimable conditional payments

Once detected, claimable HTLC payments are immediately listed as pending in the [list of payments](/llms/react-native/guide/list_payments.md). Additionally, a `SdkEvent.PaymentPending` event is emitted to notify your application. See [Listening to events](/llms/react-native/guide/events.md) for more details.

To list only claimable HTLC payments, you can filter by HTLC status. This works for both Spark HTLC payments and HODL invoices.

```typescript
const request = {
  typeFilter: [PaymentType.Receive],
  statusFilter: [PaymentStatus.Pending],
  paymentDetailsFilter: [new PaymentDetailsFilter.Spark({
    htlcStatus: [SparkHtlcStatus.WaitingForPreimage],
    conversionRefundNeeded: undefined
  }), new PaymentDetailsFilter.Lightning({
    htlcStatus: [SparkHtlcStatus.WaitingForPreimage]
  })],
  assetFilter: undefined,
  fromTimestamp: undefined,
  toTimestamp: undefined,
  offset: undefined,
  limit: undefined,
  sortAscending: undefined
}

const response = await sdk.listPayments(request)
const payments = response.payments

for (const payment of payments) {
  if (payment.details?.tag === PaymentDetails_Tags.Spark) {
    const htlc = payment.details.inner.htlcDetails
    if (htlc != null) {
      console.log(`Spark HTLC expiry time: ${htlc.expiryTime}`)
    }
  } else if (payment.details?.tag === PaymentDetails_Tags.Lightning) {
    const htlc = payment.details.inner.htlcDetails
    console.log(`Lightning HTLC expiry time: ${htlc.expiryTime}`)
  }
}
```



## Looking up conditional payments by payment hash

To see every HTLC payment locked to a payment hash, call `fetchHtlcPayments`. It queries the Spark operators directly, so the result does not depend on the local payment history. Payments that were already claimed or returned are included, newest first. Each one carries its payment ID, whether it was sent or received, the amount and the HTLC details. This works for both Spark HTLC payments and HODL invoices.

```typescript
const paymentHash = '<payment hash hex>'
const response = await sdk.fetchHtlcPayments(
  { paymentHash }
)
const payments = response.payments

for (const payment of payments) {
  console.log(`HTLC payment ID: ${payment.id}`)
}
```



## Claiming conditional payments

To claim an HTLC payment, provide the preimage that matches the payment hash. This works for both Spark HTLC payments and HODL invoices.

A payment hash can be locked again by a new HTLC after an earlier one was returned to the sender. To claim one specific payment, set `transferId` to its payment ID. The claim then fails if the claimable HTLC is a different payment.

Set `minAmountSats` to the least you expect to receive. If the HTLC pays your wallet less, the claim fails and the preimage is not revealed. When you don't set it, the SDK uses the amount of the HODL invoice your wallet created for that payment hash. If you created several, the highest amount counts, even after the invoice with that amount has expired.

**Developer note**

The SDK only knows the amount of a HODL invoice that has one, and that your wallet created for itself with the storage it uses now. In every other case, such as a Spark HTLC or an invoice created on another device or by another wallet, an HTLC of any amount is claimed unless you set `minAmountSats`.

If you deliver anything before you claim, such as your side of a swap, first compare the amount of the pending payment with the one you expect: the check on claim comes too late to protect you.

```typescript
const preimage = '<preimage hex>'
// Optionally, set the ID of the payment to claim
const optionalTransferId = '<payment id>'
// Optionally, set the least you expect to receive
const optionalMinAmountSats = BigInt(50_000)
const response = await sdk.claimHtlcPayment({
  preimage,
  transferId: optionalTransferId,
  minAmountSats: optionalMinAmountSats
})
const payment = response.payment
```
