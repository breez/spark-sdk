import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';

Future<BreezSdk> connectWithTurnkey() async {
  // ANCHOR: turnkey-connect
  final turnkeyConfig = TurnkeyConfig(
    baseUrl: null,
    organizationId: "<turnkey sub-organization id>",
    apiPublicKey: "<api public key hex>",
    apiPrivateKey: "<api private key hex>",
    walletId: "<turnkey wallet id>",
    network: Network.mainnet,
    accountNumber: null,
    // Set after the first connect to make later signer setup network-free
    identityPublicKey: null,
    retry: null,
    maxRps: null,
  );

  final signers = await createTurnkeySigner(config: turnkeyConfig);

  final config = defaultConfig(network: Network.mainnet)
      .copyWith(apiKey: "<breez api key>");

  final sdk = await connectWithSigner(
    request: ConnectWithSignerRequest(
      config: config,
      breezSigner: signers.breezSigner,
      sparkSigner: signers.sparkSigner,
      storageDir: "./.data",
    ),
  );
  // ANCHOR_END: turnkey-connect
  return sdk;
}
