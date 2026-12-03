import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  // The RP ids the built-in provider asks the platform to check.
  final rpIds = <Object?>[];

  setUp(() {
    rpIds.clear();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
      const MethodChannel('breez_sdk_spark_passkey'),
      (call) async {
        switch (call.method) {
          case 'isSupported':
            return true;
          case 'checkDomainAssociation':
            rpIds.add((call.arguments as Map<Object?, Object?>)['rpId']);
            return {'kind': 'Associated'};
        }
        return null;
      },
    );
  });

  test('PasskeyClient builds the built-in provider from the config', () async {
    final client = PasskeyClient(
      config: PasskeyConfig(providerOptions: PasskeyProviderOptions(rpId: 'example.com')),
    );
    expect(await client.checkAvailability(), isA<AvailablePasskeyAvailability>());
    expect(rpIds, ['example.com']);
  });

  test('PasskeyClient defaults to the Breez RP', () async {
    await PasskeyClient().checkAvailability();
    expect(rpIds, [PasskeyProvider.breezRpId]);
  });

  test('a prfProvider supersedes providerOptions', () async {
    final client = PasskeyClient(
      prfProvider: PasskeyProvider(PasskeyProviderOptions(rpId: 'own.example')),
      config: PasskeyConfig(providerOptions: PasskeyProviderOptions(rpId: 'example.com')),
    );
    await client.checkAvailability();
    expect(rpIds, ['own.example']);
  });

  test('PasskeyClientBuilder uses providerOptions until given a provider', () async {
    final config = PasskeyConfig(providerOptions: PasskeyProviderOptions(rpId: 'example.com'));
    await PasskeyClientBuilder(config: config).build().checkAvailability();
    await PasskeyClientBuilder(config: config)
        .withPrfProvider(PasskeyProvider(PasskeyProviderOptions(rpId: 'own.example')))
        .build()
        .checkAvailability();
    expect(rpIds, ['example.com', 'own.example']);
  });
}
