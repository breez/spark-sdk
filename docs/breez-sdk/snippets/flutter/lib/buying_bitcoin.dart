import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';

Future<void> buyBitcoin(BreezSdk sdk) async {
  // ANCHOR: buy-bitcoin
  // Optionally, prefill the purchase amount
  BigInt? optionalAmountSat = BigInt.from(100000);
  // Optionally, set a redirect URL for after the purchase is completed
  String? optionalRedirectUrl = "https://example.com/purchase-complete";

  final request = BuyBitcoinRequest.moonpay(
    delivery: MoonpayDelivery.bitcoin(optionalAmountSat),
    redirectUrl: optionalRedirectUrl,
  );

  final response = await sdk.buyBitcoin(request: request);
  print("Open this URL in a browser to complete the purchase:");
  print(response.url);
  // ANCHOR_END: buy-bitcoin
}

Future<void> buyBitcoinViaCrossChain(BreezSdk sdk) async {
  // ANCHOR: buy-bitcoin-cross-chain
  // USD amount to receive, in 6-decimal base units ($50)
  final amount = BigInt.from(50000000);

  final request = BuyBitcoinRequest.moonpay(
    delivery: MoonpayDelivery.crossChain(amount: amount, feeMode: null),
    redirectUrl: null,
  );

  final response = await sdk.buyBitcoin(request: request);
  print("Open this URL in a browser to complete the purchase:");
  print(response.url);

  final info = response.crossChainInfo;
  if (info != null) {
    print("USDC to buy: ${info.depositAmount}");
    print(
      "Expected to receive: "
      "${info.expectedReceivedAmount} ${info.destinationAsset}",
    );
    print("Conversion fee: ${info.serviceFeeAmount}");
  }
  // ANCHOR_END: buy-bitcoin-cross-chain
}

Future<void> buyBitcoinViaCashapp(BreezSdk sdk) async {
  // ANCHOR: buy-bitcoin-cashapp
  // Cash App requires the amount to be specified up front.
  final amountSats = BigInt.from(50000);

  final request = BuyBitcoinRequest.cashApp(amountSats);

  final response = await sdk.buyBitcoin(request: request);
  print("Open this URL in Cash App to complete the purchase:");
  print(response.url);
  // ANCHOR_END: buy-bitcoin-cashapp
}

Future<void> buyBitcoinViaMtpelerin(BreezSdk sdk) async {
  // ANCHOR: buy-bitcoin-mtpelerin
  // Prefill the sats to buy, or the fiat to spend with a source amount
  final amount = MtPelerinAmount.destination(BigInt.from(100000));

  final request = BuyBitcoinRequest.mtPelerin(amount);

  final response = await sdk.buyBitcoin(request: request);
  print("Open this URL in a browser to complete the purchase:");
  print(response.url);
  // ANCHOR_END: buy-bitcoin-mtpelerin
}

Future<void> sellBitcoin(BreezSdk sdk) async {
  // ANCHOR: sell-bitcoin
  // USD amount to sell, in 6-decimal base units ($50)
  final amount = BigInt.from(50000000);
  // MoonPay opens this URL with the deposit details once the sale is created
  final redirectUrl = "https://example.com/sale-created";

  final request = SellBitcoinRequest.moonpay(
    amount: amount,
    redirectUrl: redirectUrl,
  );

  final response = await sdk.sellBitcoin(request: request);
  print("Open this URL in a browser to set up the sale:");
  print(response.url);
  // ANCHOR_END: sell-bitcoin
}
