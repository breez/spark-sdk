import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';

// ANCHOR: default-external-signer
ExternalSigners createSigners() {
  String mnemonic = "<mnemonic words>";
  final network = Network.mainnet;
  final accountNumber = 0;

  final signers = defaultExternalSigners(
    mnemonic: mnemonic,
    passphrase: null,
    network: network,
    accountNumber: accountNumber,
  );

  return signers;
}
// ANCHOR_END: default-external-signer

// ANCHOR: connect-with-signer
Future<BreezSdk> connectExample(ExternalSigners signers) async {
  // Create the config
  final config = defaultConfig(network: Network.mainnet)
      .copyWith(apiKey: "<breez api key>");

  // Connect using the external signers
  final sdk = await connectWithSigner(
    request: ConnectWithSignerRequest(
      config: config,
      breezSigner: signers.breezSigner,
      sparkSigner: signers.sparkSigner,
      storageDir: "./.data",
    ),
  );

  return sdk;
}
// ANCHOR_END: connect-with-signer

// ANCHOR: sdk-builder-with-signer
Future<BreezSdk> buildWithSigner(ExternalSigners signers) async {
  // Create the config
  final config = defaultConfig(network: Network.mainnet)
      .copyWith(apiKey: "<breez api key>");

  final builder = SdkBuilder.newWithSigner(
    config: config,
    breezSigner: signers.breezSigner,
    sparkSigner: signers.sparkSigner,
  );
  // await builder.withStorageBackend(storage: <your storage backend>);
  // await builder.withSharedContext(context: <your shared context>);
  final sdk = await builder.build();

  return sdk;
}
// ANCHOR_END: sdk-builder-with-signer

// ANCHOR: sdk-builder-with-signing-only-signer
Future<BreezSdk> buildWithSigningOnlySigner(
  Config config,
  SigningOnlyExternalSigners signers,
) async {
  final builder = SdkBuilder.newWithSigningOnlySigner(
    config: config,
    breezSigner: signers.breezSigner,
    sparkSigner: signers.sparkSigner,
  );
  final sdk = await builder.build();

  return sdk;
}
// ANCHOR_END: sdk-builder-with-signing-only-signer
