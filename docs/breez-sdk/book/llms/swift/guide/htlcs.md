# Conditional Payments

Conditional payments use Hash Time-Locked Contracts (HTLCs) to lock funds with a cryptographic hash of a secret preimage and an expiration time. The payment can only be claimed by revealing the preimage before expiration. If not claimed in time, the funds are automatically returned to the sender. This enables use cases like atomic cross-chain swaps.

The SDK supports both sending conditional payments via Spark HTLCs and receiving them via HODL invoices.

**Developer note**

Preimages are required to be unique and are not managed by the SDK. It is your responsibility as a developer to manage them, including how to generate them, store them, and provide them when claiming payments.

## Sending Spark HTLC payments

HTLC payments use the standard payment API described in [Sending payments](send_payment.md). To create an HTLC payment, prepare the payment normally, then provide the Spark HTLC options when [sending](send_payment.md#spark). These options include the payment hash (SHA-256 hash of the preimage) and the expiry duration. The preimage must be 32 bytes, as on Lightning: the receiver cannot claim an HTLC locked to the hash of a preimage of another length, and the Spark operators return it to the sender when it expires.

```swift
let paymentRequest = "<spark address>"
// Set the amount you wish to pay the receiver
let amountSats = BInt(50_000)
let prepareRequest = PrepareSendPaymentRequest(
    paymentRequest: .input(input: paymentRequest),
    amount: amountSats,
    tokenIdentifier: nil,
    conversionOptions: nil,
    feePolicy: nil
)
let prepareResponse = try await sdk.prepareSendPayment(request: prepareRequest)

// If the fees are acceptable, continue to create the HTLC Payment
if case let .sparkAddress(_, fee, _) = prepareResponse.paymentMethod {
    print("Fees: \(fee) sats")
}

let preimage = "<32-byte unique preimage hex>"
let preimageData = Data(hexString: preimage)!
let paymentHashDigest = SHA256.hash(data: preimageData)
let paymentHash = Data(paymentHashDigest).hexEncodedString()

// Set the HTLC options
let htlcOptions = SparkHtlcOptions(
    paymentHash: paymentHash,
    expiryDurationSecs: 1000
)
let options = SendPaymentOptions.sparkAddress(htlcOptions: htlcOptions)

let request = SendPaymentRequest(
    prepareResponse: prepareResponse,
    options: options
)
let sendResponse = try await sdk.sendPayment(request: request)
let payment = sendResponse.payment
```



## Receiving using HODL invoices

You can receive using HODL invoices — Lightning invoices where the payment is held until you claim it by revealing the preimage. To create one, provide a `paymentHash` when calling `receivePayment` with the `ReceivePaymentMethod.bolt11Invoice` payment method.

```swift
let preimage = "<32-byte unique preimage hex>"
let preimageData = Data(hexString: preimage)!
let paymentHashDigest = SHA256.hash(data: preimageData)
let paymentHash = Data(paymentHashDigest).hexEncodedString()

let response = try await sdk.receivePayment(
    request: ReceivePaymentRequest(
        paymentMethod: ReceivePaymentMethod.bolt11Invoice(
            description: Bolt11InvoiceDescription.memo(memo: "HODL invoice"),
            amountSats: 50_000,
            expirySecs: nil,
            paymentHash: paymentHash,
            receiverIdentityPublicKey: nil,
            preimage: nil
        )
    )
)

let invoice = response.paymentRequest
print("HODL invoice: \(invoice)")
```



## Listing claimable conditional payments

Once detected, claimable HTLC payments are immediately listed as pending in the [list of payments](/llms/swift/guide/list_payments.md). Additionally, a `SdkEvent.paymentPending` event is emitted to notify your application. See [Listening to events](/llms/swift/guide/events.md) for more details.

To list only claimable HTLC payments, you can filter by HTLC status. This works for both Spark HTLC payments and HODL invoices.

```swift
let request = ListPaymentsRequest(
    typeFilter: [PaymentType.receive],
    statusFilter: [PaymentStatus.pending],
    paymentDetailsFilter: [
        PaymentDetailsFilter.spark(
            htlcStatus: [SparkHtlcStatus.waitingForPreimage],
            conversionRefundNeeded: nil
        ),
        PaymentDetailsFilter.lightning(
            htlcStatus: [SparkHtlcStatus.waitingForPreimage]
        ),
    ]
)

let response = try await sdk.listPayments(request: request)
let payments = response.payments

for payment in payments {
    if case let .spark(_, htlcDetails, _) = payment.details, let htlc = htlcDetails {
        print("Spark HTLC expiry time: \(htlc.expiryTime)")
    } else if case let .lightning(_, _, _, htlcDetails, _, _, _, _) = payment.details {
        print("Lightning HTLC expiry time: \(htlcDetails.expiryTime)")
    }
}
```



## Looking up conditional payments by payment hash

To see every HTLC payment locked to a payment hash, call `fetchHtlcPayments`. It queries the Spark operators directly, so the result does not depend on the local payment history. Payments that were already claimed or returned are included, newest first. Each one carries its payment ID, whether it was sent or received, the amount and the HTLC details. This works for both Spark HTLC payments and HODL invoices.

```swift
let paymentHash = "<payment hash hex>"
let response = try await sdk.fetchHtlcPayments(
    request: FetchHtlcPaymentsRequest(paymentHash: paymentHash)
)
let payments = response.payments

for payment in payments {
    print("HTLC payment ID: \(payment.id)")
}
```



## Claiming conditional payments

To claim an HTLC payment, provide the preimage that matches the payment hash. This works for both Spark HTLC payments and HODL invoices.

A payment hash can be locked again by a new HTLC after an earlier one was returned to the sender. To claim one specific payment, set `transferId` to its payment ID. The claim then fails if the claimable HTLC is a different payment.

Set `minAmountSats` to the least you expect to receive. If the HTLC pays your wallet less, the claim fails and the preimage is not revealed. When you don't set it, the SDK uses the amount of the HODL invoice your wallet created for that payment hash. If you created several, the highest amount counts, even after the invoice with that amount has expired.

**Developer note**

The SDK only knows the amount of a HODL invoice that has one, and that your wallet created for itself with the storage it uses now. In every other case, such as a Spark HTLC or an invoice created on another device or by another wallet, an HTLC of any amount is claimed unless you set `minAmountSats`.

If you deliver anything before you claim, such as your side of a swap, first compare the amount of the pending payment with the one you expect: the check on claim comes too late to protect you.

```swift
let preimage = "<preimage hex>"
// Optionally, set the ID of the payment to claim
let optionalTransferId: String? = "<payment id>"
// Optionally, set the least you expect to receive
let optionalMinAmountSats: UInt64? = 50_000
let response = try await sdk.claimHtlcPayment(
    request: ClaimHtlcPaymentRequest(
        preimage: preimage,
        transferId: optionalTransferId,
        minAmountSats: optionalMinAmountSats
    )
)
let payment = response.payment
```
