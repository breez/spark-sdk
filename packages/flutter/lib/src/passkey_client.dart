import 'generated/breez_sdk_spark.dart' hide PasskeyClient;
import 'generated/breez_sdk_spark.dart' as generated show PasskeyClient;
import 'passkey_prf_provider.dart';

// An extension type adds this constructor to the generated client without
// wrapping it: at runtime the object is the generated client, and every
// generated method comes through `implements` as is.

/// Passkey client. Without a `prfProvider` it uses the built-in
/// [PasskeyProvider] on the config's `providerOptions`, which default to the
/// Breez shared RP (`keys.breez.technology`), so a Breez-registered app needs
/// only its Breez API key. A `prfProvider` you pass, such as a custom PRF
/// backend, supersedes `providerOptions`.
extension type PasskeyClient._(generated.PasskeyClient _client) implements generated.PasskeyClient {
  /// `breezApiKey` gives authenticated access to the Breez relay that stores
  /// labels. Without it the client uses public relays only. Throws when
  /// `config` carries a proxy the relay transport can't use.
  PasskeyClient({PrfProvider? prfProvider, String? breezApiKey, PasskeyConfig? config})
    : _client = generated.PasskeyClient(
        prfProvider: prfProvider ?? PasskeyProvider(config?.providerOptions),
        breezApiKey: breezApiKey,
        config: config,
      );
}

/// Builds a [PasskeyClient] on a [PrfProvider] you supply, such as a custom
/// PRF backend. Without one, [build] uses the built-in [PasskeyProvider] on
/// the config's `providerOptions`, as [PasskeyClient] does.
class PasskeyClientBuilder {
  PasskeyClientBuilder({this.breezApiKey, this.config});

  /// Gives authenticated access to the Breez relay that stores labels.
  /// Without it the client uses public relays only.
  final String? breezApiKey;

  final PasskeyConfig? config;

  PrfProvider? _provider;

  /// Sets the provider the client derives seeds through. It supersedes the
  /// config's `providerOptions`.
  PasskeyClientBuilder withPrfProvider(PrfProvider provider) {
    _provider = provider;
    return this;
  }

  /// Throws when `config` carries a proxy the relay transport can't use.
  PasskeyClient build() => PasskeyClient(prfProvider: _provider, breezApiKey: breezApiKey, config: config);
}
