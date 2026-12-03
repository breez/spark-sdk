import 'dart:convert';
import 'dart:io';

import 'package:breez_sdk_spark_flutter/breez_sdk_spark.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const channel = MethodChannel('breez_sdk_spark_passkey');
  final messenger = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final provider = PasskeyProvider(PasskeyProviderOptions(rpId: 'example.com', rpName: 'Example'));

  // The error codes the native plugins send, with the error each one becomes.
  final errors = <String, PrfProviderException>{
    'ERR_USER_CANCELLED': UserCancelledPrfProviderException(),
    'ERR_USER_TIMED_OUT': UserTimedOutPrfProviderException(),
    'ERR_PRF_NOT_SUPPORTED': PrfNotSupportedPrfProviderException(),
    'ERR_NO_CREDENTIAL': CredentialNotFoundPrfProviderException('detail'),
    'ERR_CONFIGURATION': ConfigurationPrfProviderException('detail'),
    'ERR_CREDENTIAL_ALREADY_EXISTS': CredentialAlreadyExistsPrfProviderException('detail'),
    'ERR_PASSKEY': GenericPrfProviderException('detail'),
  };

  void respond(Future<Object?> Function(MethodCall call) handler) =>
      messenger.setMockMethodCallHandler(channel, handler);

  tearDown(() => messenger.setMockMethodCallHandler(channel, null));

  test('every error code the native plugins send is mapped', () {
    final sent = <String>{};
    for (final dir in ['android/src', 'ios/Classes']) {
      for (final file in Directory(dir).listSync(recursive: true).whereType<File>()) {
        if (file.path.endsWith('.kt') || file.path.endsWith('.swift')) {
          sent.addAll(RegExp(r'"(ERR_[A-Z_]+)"').allMatches(file.readAsStringSync()).map((m) => m[1]!));
        }
      }
    }
    expect(sent, unorderedEquals(errors.keys));
  });

  test('platform errors become PrfProviderException variants', () async {
    for (final MapEntry(key: code, value: error) in {
      ...errors,
      'ERR_UNKNOWN_TO_DART': GenericPrfProviderException('detail'),
    }.entries) {
      respond((call) async => throw PlatformException(code: code, message: 'detail'));
      await expectLater(
        provider.deriveSeeds(DeriveSeedsRequest(salts: ['salt'])),
        throwsA(error),
        reason: code,
      );
      await expectLater(provider.createPasskey([], ['salt']), throwsA(error), reason: code);
    }
  });

  test('deriveSeeds sends the request and decodes the seeds', () async {
    final seed = Uint8List.fromList(List.filled(32, 7));
    final credentialId = Uint8List.fromList([1, 2, 3]);
    MethodCall? sent;
    respond((call) async {
      sent = call;
      return {
        'seeds': [base64Encode(seed)],
        'credentialId': base64Encode(credentialId),
      };
    });

    final output = await provider.deriveSeeds(
      DeriveSeedsRequest(
        salts: ['salt'],
        allowCredentials: [credentialId],
        preferImmediatelyAvailableCredentials: true,
      ),
    );

    expect(sent?.method, 'deriveSeeds');
    expect(sent?.arguments, {
      'salts': ['salt'],
      'rpId': 'example.com',
      'rpName': 'Example',
      'userName': 'Example',
      'userDisplayName': 'Example',
      'autoRegister': false,
      'allowCredentials': [base64Encode(credentialId)],
      'preferImmediatelyAvailableCredentials': true,
    });
    expect(output, DeriveSeedsOutput(seeds: [seed], credentialId: credentialId));
  });

  test('deriveSeeds decodes the user ID and reads an unusable one as absent', () async {
    final seed = Uint8List.fromList(List.filled(32, 7));
    final credentialId = Uint8List.fromList([1, 2, 3]);
    final userId = Uint8List.fromList([4, 5]);
    for (final (sent, expected) in <(Object?, Uint8List?)>[
      (base64Encode(userId), userId),
      (null, null),
      ('', null),
      ('not base64!', null),
      (16, null),
    ]) {
      respond(
        (call) async => {
          'seeds': [base64Encode(seed)],
          'credentialId': base64Encode(credentialId),
          'userId': sent,
        },
      );
      final output = await provider.deriveSeeds(DeriveSeedsRequest(salts: ['salt']));
      expect(
        output,
        DeriveSeedsOutput(seeds: [seed], credentialId: credentialId, userId: expected),
        reason: 'userId $sent',
      );
    }
  });

  test('createPasskey sends the request and decodes the credential', () async {
    final excluded = Uint8List.fromList([9, 9]);
    final credentialId = Uint8List.fromList([1, 2, 3]);
    final userId = Uint8List.fromList([4, 5]);
    final aaguid = Uint8List.fromList(List.filled(16, 6));
    final seed = Uint8List.fromList(List.filled(32, 7));
    MethodCall? sent;
    respond((call) async {
      sent = call;
      return {
        'credentialId': base64Encode(credentialId),
        'userId': base64Encode(userId),
        'aaguid': base64Encode(aaguid),
        'backupEligible': true,
        'seeds': [base64Encode(seed)],
      };
    });

    final output = await provider.createPasskey([excluded], ['salt']);

    expect(sent?.method, 'createPasskey');
    expect(sent?.arguments, {
      'rpId': 'example.com',
      'rpName': 'Example',
      'userName': 'Example',
      'userDisplayName': 'Example',
      'salts': ['salt'],
      'excludeCredentials': [base64Encode(excluded)],
    });
    expect(
      output,
      CreatePasskeyOutput(
        credential: PasskeyCredential(
          credentialId: credentialId,
          userId: userId,
          aaguid: aaguid,
          backupEligible: true,
        ),
        seeds: [seed],
      ),
    );
  });
}
