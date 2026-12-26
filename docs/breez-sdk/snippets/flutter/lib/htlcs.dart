import 'package:convert/convert.dart';
import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';
import 'package:crypto/crypto.dart';

Future<Payment> sendHtlcPayment(BreezSdk sdk) async {
  // ANCHOR: send-htlc-payment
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
  // ANCHOR_END: send-htlc-payment
  return payment;
}

Future<void> receiveHodlInvoicePayment(BreezSdk sdk) async {
  // ANCHOR: receive-hodl-invoice-payment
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
              preimage: null,
              feePolicy: null)));

  final invoice = response.paymentRequest;
  print("HODL invoice: $invoice");
  // ANCHOR_END: receive-hodl-invoice-payment
}

Future<List<Payment>> listClaimableHtlcPayments(BreezSdk sdk) async {
  // ANCHOR: list-claimable-htlc-payments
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
  // ANCHOR_END: list-claimable-htlc-payments
  return payments;
}

Future<List<HtlcPayment>> fetchHtlcPayments(BreezSdk sdk) async {
  // ANCHOR: fetch-htlc-payments
  String paymentHash = "<payment hash hex>";
  final response = await sdk.fetchHtlcPayments(
      request: FetchHtlcPaymentsRequest(paymentHash: paymentHash));
  final payments = response.payments;

  for (final payment in payments) {
    print("HTLC payment ID: ${payment.id}");
  }
  // ANCHOR_END: fetch-htlc-payments
  return payments;
}

Future<Payment> claimHtlcPayment(BreezSdk sdk) async {
  // ANCHOR: claim-htlc-payment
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
  // ANCHOR_END: claim-htlc-payment
  return payment;
}
