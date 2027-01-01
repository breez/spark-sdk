# Conditional Payments

Conditional payments use Hash Time-Locked Contracts (HTLCs) to lock funds with a cryptographic hash of a secret preimage and an expiration time. The payment can only be claimed by revealing the preimage before expiration. If not claimed in time, the funds are automatically returned to the sender. This enables use cases like atomic cross-chain swaps.

The SDK supports both sending conditional payments via Spark HTLCs and receiving them via HODL invoices.

**Developer note**

Preimages are required to be unique and are not managed by the SDK. It is your responsibility as a developer to manage them, including how to generate them, store them, and provide them when claiming payments.

## Sending Spark HTLC payments

HTLC payments use the standard payment API described in [Sending payments](send_payment.md). To create an HTLC payment, prepare the payment normally, then provide the Spark HTLC options when [sending](send_payment.md#spark). These options include the payment hash (SHA-256 hash of the preimage) and the expiry duration. The preimage must be 32 bytes, as on Lightning: the receiver cannot claim an HTLC locked to the hash of a preimage of another length, and the Spark operators return it to the sender when it expires.

```dart
String paymentRequest = "<spark address>";
// Set the amount you wish the pay the receiver
BigInt? amountSats = BigInt.from(50000);
final prepareRequest = PrepareSendPaymentRequest(
    paymentRequest: PaymentRequest.input(paymentRequest),
    amount: amountSats,
    tokenIdentifier: null,
    conversionOptions: null,
    feePolicy: null);
final prepareResponse = await sdk.prepareSendPayment(request: prepareRequest);

// If the fees are acceptable, continue to create the HTLC Payment
final paymentMethod = prepareResponse.paymentMethod;
if (paymentMethod is SparkAddressSendPaymentMethod) {
  final fee = paymentMethod.fee;
  print("Fees: $fee sats");
}

String preimage = "<32-byte unique preimage hex>";
List<int> preimageBytes = hex.decode(preimage);
Digest paymentHashDigest = sha256.convert(preimageBytes);
String paymentHash = hex.encode(paymentHashDigest.bytes);

// Set the HTLC options
final htlcOptions = SparkHtlcOptions(
    paymentHash: paymentHash, expiryDurationSecs: BigInt.from(1000));
final options = SendPaymentOptions.sparkAddress(htlcOptions);

final request =
    SendPaymentRequest(prepareResponse: prepareResponse, options: options);
final sendResponse = await sdk.sendPayment(request: request);
final payment = sendResponse.payment;
```



## Receiving using HODL invoices

You can receive using HODL invoices — Lightning invoices where the payment is held until you claim it by revealing the preimage. To create one, provide a `paymentHash` when calling `receivePayment` with the `ReceivePaymentMethod.bolt11Invoice` payment method.

```dart
String preimage = "<32-byte unique preimage hex>";
List<int> preimageBytes = hex.decode(preimage);
Digest paymentHashDigest = sha256.convert(preimageBytes);
String paymentHash = hex.encode(paymentHashDigest.bytes);

final response = await sdk.receivePayment(
    request: ReceivePaymentRequest(
        paymentMethod: ReceivePaymentMethod.bolt11Invoice(
            description: Bolt11InvoiceDescription.memo("HODL invoice"),
            amountSats: BigInt.from(50000),
            expirySecs: null,
            paymentHash: paymentHash,
            receiverIdentityPublicKey: null,
            preimage: null)));

final invoice = response.paymentRequest;
print("HODL invoice: $invoice");
```



## Listing claimable conditional payments

Once detected, claimable HTLC payments are immediately listed as pending in the [list of payments](/llms/flutter/guide/list_payments.md). Additionally, a `SdkEvent.paymentPending` event is emitted to notify your application. See [Listening to events](/llms/flutter/guide/events.md) for more details.

To list only claimable HTLC payments, you can filter by HTLC status. This works for both Spark HTLC payments and HODL invoices.

```dart
final request = ListPaymentsRequest(
  typeFilter: [PaymentType.receive],
  statusFilter: [PaymentStatus.pending],
  paymentDetailsFilter: [
    PaymentDetailsFilter.spark(
      htlcStatus: [SparkHtlcStatus.waitingForPreimage],
      conversionRefundNeeded: null,
    ),
    PaymentDetailsFilter.lightning([SparkHtlcStatus.waitingForPreimage]),
  ],
);

final response = await sdk.listPayments(request: request);
final payments = response.payments;

for (final payment in payments) {
  final details = payment.details;
  if (details is SparkPaymentDetails && details.htlcDetails != null) {
    print("Spark HTLC expiry time: ${details.htlcDetails!.expiryTime}");
  } else if (details is LightningPaymentDetails) {
    print("Lightning HTLC expiry time: ${details.htlcDetails.expiryTime}");
  }
}
```



## Looking up conditional payments by payment hash

To see every HTLC payment locked to a payment hash, call `fetchHtlcPayments`. It queries the Spark operators directly, so the result does not depend on the local payment history. Payments that were already claimed or returned are included, newest first. Each one carries its payment ID, whether it was sent or received, the amount and the HTLC details. This works for both Spark HTLC payments and HODL invoices.

```dart
String paymentHash = "<payment hash hex>";
final response = await sdk.fetchHtlcPayments(
    request: FetchHtlcPaymentsRequest(paymentHash: paymentHash));
final payments = response.payments;

for (final payment in payments) {
  print("HTLC payment ID: ${payment.id}");
}
```



## Claiming conditional payments

To claim an HTLC payment, provide the preimage that matches the payment hash. This works for both Spark HTLC payments and HODL invoices.

A payment hash can be locked again by a new HTLC after an earlier one was returned to the sender. To claim one specific payment, set `transferId` to its payment ID. The claim then fails if the claimable HTLC is a different payment.

Set `minAmountSats` to the least you expect to receive. If the HTLC pays your wallet less, the claim fails and the preimage is not revealed. When you don't set it, the SDK uses the amount of the HODL invoice your wallet created for that payment hash. If you created several, the highest amount counts, even after the invoice with that amount has expired.

**Developer note**

The SDK only knows the amount of a HODL invoice that has one, and that your wallet created for itself with the storage it uses now. In every other case, such as a Spark HTLC or an invoice created on another device or by another wallet, an HTLC of any amount is claimed unless you set `minAmountSats`.

If you deliver anything before you claim, such as your side of a swap, first compare the amount of the pending payment with the one you expect: the check on claim comes too late to protect you.

```dart
String preimage = "<preimage hex>";
// Optionally, set the ID of the payment to claim
String? optionalTransferId = "<payment id>";
// Optionally, set the least you expect to receive
BigInt? optionalMinAmountSats = BigInt.from(50000);
final response = await sdk.claimHtlcPayment(
    request: ClaimHtlcPaymentRequest(
        preimage: preimage,
        transferId: optionalTransferId,
        minAmountSats: optionalMinAmountSats));
final payment = response.payment;
```
