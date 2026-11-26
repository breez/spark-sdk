import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';

Future<ReceivePaymentResponse> receivePaymentLightning(
    BreezSdk sdk) async {
  // ANCHOR: receive-payment-lightning-bolt11
  String description = "<invoice description>";
  // Optionally set the invoice amount you wish the payer to send
  BigInt optionalAmountSats = BigInt.from(5000);
  // Optionally set the expiry duration in seconds
  int optionalExpirySecs = 3600;
  // Set this to create an invoice for another Spark identity
  String? optionalReceiverIdentityPublicKey;
  // Set to FeePolicy.feesIncluded to deduct a partner fee from the amount
  // instead of adding it on top for the payer
  FeePolicy? optionalFeePolicy;

  // Create an invoice and set the amount you wish the payer to send
  ReceivePaymentRequest request = ReceivePaymentRequest(
      paymentMethod: ReceivePaymentMethod.bolt11Invoice(
          description: Bolt11InvoiceDescription.memo(description),
          amountSats: optionalAmountSats,
          expirySecs: optionalExpirySecs,
          paymentHash: null,
          receiverIdentityPublicKey: optionalReceiverIdentityPublicKey,
          preimage: null,
          feePolicy: optionalFeePolicy));
  ReceivePaymentResponse response = await sdk.receivePayment(
    request: request,
  );

  String paymentRequest = response.paymentRequest;
  print("Payment request: $paymentRequest");
  switch (response.fee) {
    case FixedReceiveFee(:final amount):
      print("Fees: $amount sats");
    // Only on an amountless invoice: a share of what the payer sends
    case RateReceiveFee(:final bps, :final fixedSats):
      print("Fees: $bps bps of the amount sent plus $fixedSats sats");
  }
  // ANCHOR_END: receive-payment-lightning-bolt11
  return response;
}

Future<ReceivePaymentResponse> receivePaymentLightningDescriptionHash(
    BreezSdk sdk) async {
  // ANCHOR: receive-payment-lightning-bolt11-description-hash
  // The hex SHA-256 of the exact metadata your LNURL-pay endpoint sent
  String descriptionHash = "<hex sha256 of the lnurl-pay metadata>";

  ReceivePaymentRequest request = ReceivePaymentRequest(
      paymentMethod: ReceivePaymentMethod.bolt11Invoice(
          description: Bolt11InvoiceDescription.hash(descriptionHash),
          amountSats: BigInt.from(5000),
          expirySecs: null,
          paymentHash: null,
          receiverIdentityPublicKey: null,
          preimage: null,
          feePolicy: null));
  ReceivePaymentResponse response = await sdk.receivePayment(
    request: request,
  );

  String paymentRequest = response.paymentRequest;
  print("Payment request: $paymentRequest");
  // ANCHOR_END: receive-payment-lightning-bolt11-description-hash
  return response;
}

Future<ReceivePaymentResponse> receivePaymentOnchain(
    BreezSdk sdk) async {
  // ANCHOR: receive-payment-onchain
  bool? newAddress; // Set to true to get a new address
  ReceivePaymentRequest request = ReceivePaymentRequest(
      paymentMethod: ReceivePaymentMethod.bitcoinAddress(newAddress));
  ReceivePaymentResponse response = await sdk.receivePayment(
    request: request,
  );

  String paymentRequest = response.paymentRequest;
  print("Payment request: $paymentRequest");
  final receiveFee = response.fee;
  if (receiveFee is FixedReceiveFee) {
    print("Fees: ${receiveFee.amount} sats");
  }
  // ANCHOR_END: receive-payment-onchain
  return response;
}

Future<ReceivePaymentResponse> receivePaymentSparkAddress(BreezSdk sdk) async {
  // ANCHOR: receive-payment-spark-address
  ReceivePaymentRequest request =
      ReceivePaymentRequest(paymentMethod: ReceivePaymentMethod.sparkAddress());
  ReceivePaymentResponse response = await sdk.receivePayment(
    request: request,
  );

  String paymentRequest = response.paymentRequest;
  print("Payment request: $paymentRequest");
  final receiveFee = response.fee;
  if (receiveFee is FixedReceiveFee) {
    print("Fees: ${receiveFee.amount} sats");
  }
  // ANCHOR_END: receive-payment-spark-address
  return response;
}

Future<ReceivePaymentResponse> receivePaymentSparkInvoice(BreezSdk sdk) async {
  // ANCHOR: receive-payment-spark-invoice
  String optionalDescription = "<invoice description>";
  BigInt optionalAmountSats = BigInt.from(5000);
  // Optionally set the expiry UNIX timestamp in seconds
  BigInt optionalExpiryTimeSeconds = BigInt.from(1716691200);
  String optionalSenderPublicKey = "<sender public key>";

  ReceivePaymentRequest request =
      ReceivePaymentRequest(paymentMethod: ReceivePaymentMethod.sparkInvoice(
        description: optionalDescription,
        amount: optionalAmountSats,
        tokenIdentifier: null,
        expiryTime: optionalExpiryTimeSeconds,
        senderPublicKey: optionalSenderPublicKey,
      ));
  ReceivePaymentResponse response = await sdk.receivePayment(
    request: request,
  );

  String paymentRequest = response.paymentRequest;
  print("Payment request: $paymentRequest");
  final receiveFee = response.fee;
  if (receiveFee is FixedReceiveFee) {
    print("Fees: ${receiveFee.amount} sats");
  }
  // ANCHOR_END: receive-payment-spark-invoice
  return response;
}
