# Conditional Payments

Conditional payments use Hash Time-Locked Contracts (HTLCs) to lock funds with a cryptographic hash of a secret preimage and an expiration time. The payment can only be claimed by revealing the preimage before expiration. If not claimed in time, the funds are automatically returned to the sender. This enables use cases like atomic cross-chain swaps.

The SDK supports both sending conditional payments via Spark HTLCs and receiving them via HODL invoices.

**Developer note**

Preimages are required to be unique and are not managed by the SDK. It is your responsibility as a developer to manage them, including how to generate them, store them, and provide them when claiming payments.

## Sending Spark HTLC payments

HTLC payments use the standard payment API described in [Sending payments](send_payment.md). To create an HTLC payment, prepare the payment normally, then provide the Spark HTLC options when [sending](send_payment.md#spark). These options include the payment hash (SHA-256 hash of the preimage) and the expiry duration. The preimage must be 32 bytes, as on Lightning: the receiver cannot claim an HTLC locked to the hash of a preimage of another length, and the Spark operators return it to the sender when it expires.

```csharp
var paymentRequest = "<spark address>";
// Set the amount you wish the pay the receiver
ulong? amountSats = 50_000UL;
var prepareRequest = new PrepareSendPaymentRequest(
    paymentRequest: new PaymentRequest.Input(input: paymentRequest),
    amount: amountSats,
    tokenIdentifier: null,
    conversionOptions: null,
    feePolicy: null
);
var prepareResponse = await sdk.PrepareSendPayment(request: prepareRequest);

// If the fees are acceptable, continue to create the HTLC Payment
if (prepareResponse.paymentMethod is SendPaymentMethod.SparkAddress sparkMethod)
{
    var fee = sparkMethod.fee;
    Console.WriteLine($"Fees: {fee} sats");
}

var preimage = "<32-byte unique preimage hex>";
var preimageBytes = Convert.FromHexString(preimage);
var paymentHashBytes = System.Security.Cryptography.SHA256.HashData(preimageBytes);
var paymentHash = Convert.ToHexString(paymentHashBytes).ToLower();

// Set the HTLC options
var options = new SendPaymentOptions.SparkAddress(
    htlcOptions: new SparkHtlcOptions(
        paymentHash: paymentHash,
        expiryDurationSecs: 1000
    )
);

var request = new SendPaymentRequest(
    prepareResponse: prepareResponse,
    options: options
);
var sendResponse = await sdk.SendPayment(request: request);
var payment = sendResponse.payment;
```



## Receiving using HODL invoices

You can receive using HODL invoices — Lightning invoices where the payment is held until you claim it by revealing the preimage. To create one, provide a `PaymentHash` when calling `ReceivePayment` with the `ReceivePaymentMethod.Bolt11Invoice` payment method.

```csharp
var preimage = "<32-byte unique preimage hex>";
var preimageBytes = Convert.FromHexString(preimage);
var paymentHashBytes = System.Security.Cryptography.SHA256.HashData(preimageBytes);
var paymentHash = Convert.ToHexString(paymentHashBytes).ToLower();

var response = await sdk.ReceivePayment(
    request: new ReceivePaymentRequest(
        paymentMethod: new ReceivePaymentMethod.Bolt11Invoice(
            description: new Bolt11InvoiceDescription.Memo(memo: "HODL invoice"),
            amountSats: 50_000UL,
            expirySecs: null,
            paymentHash: paymentHash,
            receiverIdentityPublicKey: null,
            preimage: null
        )
    )
);

var invoice = response.paymentRequest;
Console.WriteLine($"HODL invoice: {invoice}");
```



## Listing claimable conditional payments

Once detected, claimable HTLC payments are immediately listed as pending in the [list of payments](/llms/csharp/guide/list_payments.md). Additionally, a `SdkEvent.PaymentPending` event is emitted to notify your application. See [Listening to events](/llms/csharp/guide/events.md) for more details.

To list only claimable HTLC payments, you can filter by HTLC status. This works for both Spark HTLC payments and HODL invoices.

```csharp
var request = new ListPaymentsRequest(
    typeFilter: new PaymentType[] { PaymentType.Receive },
    statusFilter: new PaymentStatus[] { PaymentStatus.Pending },
    paymentDetailsFilter: new PaymentDetailsFilter[] {
        new PaymentDetailsFilter.Spark(
            htlcStatus: new SparkHtlcStatus[] {
                SparkHtlcStatus.WaitingForPreimage
            },
            conversionRefundNeeded: null
        ),
        new PaymentDetailsFilter.Lightning(
            htlcStatus: new SparkHtlcStatus[] {
                SparkHtlcStatus.WaitingForPreimage
            }
        )
    }
);

var response = await sdk.ListPayments(request: request);
var payments = response.payments;

foreach (var payment in payments)
{
    if (payment.details is PaymentDetails.Spark sparkDetails && sparkDetails.htlcDetails != null)
    {
        Console.WriteLine($"Spark HTLC expiry time: {sparkDetails.htlcDetails.expiryTime}");
    }
    else if (payment.details is PaymentDetails.Lightning lightningDetails)
    {
        Console.WriteLine($"Lightning HTLC expiry time: {lightningDetails.htlcDetails.expiryTime}");
    }
}
```



## Looking up conditional payments by payment hash

To see every HTLC payment locked to a payment hash, call `FetchHtlcPayments`. It queries the Spark operators directly, so the result does not depend on the local payment history. Payments that were already claimed or returned are included, newest first. Each one carries its payment ID, whether it was sent or received, the amount and the HTLC details. This works for both Spark HTLC payments and HODL invoices.

```csharp
var paymentHash = "<payment hash hex>";
var response = await sdk.FetchHtlcPayments(
    request: new FetchHtlcPaymentsRequest(paymentHash: paymentHash)
);
var payments = response.payments;

foreach (var payment in payments)
{
    Console.WriteLine($"HTLC payment ID: {payment.id}");
}
```



## Claiming conditional payments

To claim an HTLC payment, provide the preimage that matches the payment hash. This works for both Spark HTLC payments and HODL invoices.

A payment hash can be locked again by a new HTLC after an earlier one was returned to the sender. To claim one specific payment, set `TransferId` to its payment ID. The claim then fails if the claimable HTLC is a different payment.

Set `MinAmountSats` to the least you expect to receive. If the HTLC pays your wallet less, the claim fails and the preimage is not revealed. When you don't set it, the SDK uses the amount of the HODL invoice your wallet created for that payment hash. If you created several, the highest amount counts, even after the invoice with that amount has expired.

**Developer note**

The SDK only knows the amount of a HODL invoice that has one, and that your wallet created for itself with the storage it uses now. In every other case, such as a Spark HTLC or an invoice created on another device or by another wallet, an HTLC of any amount is claimed unless you set `MinAmountSats`.

If you deliver anything before you claim, such as your side of a swap, first compare the amount of the pending payment with the one you expect: the check on claim comes too late to protect you.

```csharp
var preimage = "<preimage hex>";
// Optionally, set the ID of the payment to claim
var optionalTransferId = "<payment id>";
// Optionally, set the least you expect to receive
var optionalMinAmountSats = 50_000UL;
var response = await sdk.ClaimHtlcPayment(
    request: new ClaimHtlcPaymentRequest(
        preimage: preimage,
        transferId: optionalTransferId,
        minAmountSats: optionalMinAmountSats
    )
);
var payment = response.payment;
```
