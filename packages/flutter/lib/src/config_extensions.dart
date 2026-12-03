import 'generated/breez_sdk_spark.dart';

/// The default of the nullable [ConfigCopyWith.copyWith] arguments, which tells
/// an argument left out from one passed as `null`.
const Object _unset = Object();

T? _orCurrent<T>(Object? value, T? current) => identical(value, _unset) ? current : value as T?;

/// Copies a [Config], replacing the given fields, so callers can adjust a
/// default config without listing every field.
extension ConfigCopyWith on Config {
  /// Passing `null` clears a field that can be null. Those fields take
  /// `Object?`, so a value of the wrong type fails when the copy is made.
  Config copyWith({
    Object? apiKey = _unset,
    Network? network,
    int? syncIntervalSecs,
    Object? maxDepositClaimFee = _unset,
    Object? lnurlDomain = _unset,
    bool? preferSparkOverLightning,
    bool? exitChainAutoFetchEnabled,
    Object? watchtowerFeeLadderEnabled = _unset,
    Object? externalInputParsers = _unset,
    bool? useDefaultExternalInputParsers,
    Object? realTimeSyncServerUrl = _unset,
    bool? privateEnabledDefault,
    LeafOptimizationConfig? leafOptimizationConfig,
    TokenOptimizationConfig? tokenOptimizationConfig,
    Object? stableBalanceConfig = _unset,
    int? maxConcurrentClaims,
    Object? sparkConfig = _unset,
    bool? backgroundTasksEnabled,
    Object? proxy = _unset,
    Object? crossChainConfig = _unset,
  }) {
    return Config(
      apiKey: _orCurrent(apiKey, this.apiKey),
      network: network ?? this.network,
      syncIntervalSecs: syncIntervalSecs ?? this.syncIntervalSecs,
      maxDepositClaimFee: _orCurrent(maxDepositClaimFee, this.maxDepositClaimFee),
      lnurlDomain: _orCurrent(lnurlDomain, this.lnurlDomain),
      preferSparkOverLightning: preferSparkOverLightning ?? this.preferSparkOverLightning,
      exitChainAutoFetchEnabled: exitChainAutoFetchEnabled ?? this.exitChainAutoFetchEnabled,
      watchtowerFeeLadderEnabled: _orCurrent(watchtowerFeeLadderEnabled, this.watchtowerFeeLadderEnabled),
      externalInputParsers: _orCurrent(externalInputParsers, this.externalInputParsers),
      useDefaultExternalInputParsers: useDefaultExternalInputParsers ?? this.useDefaultExternalInputParsers,
      realTimeSyncServerUrl: _orCurrent(realTimeSyncServerUrl, this.realTimeSyncServerUrl),
      privateEnabledDefault: privateEnabledDefault ?? this.privateEnabledDefault,
      leafOptimizationConfig: leafOptimizationConfig ?? this.leafOptimizationConfig,
      tokenOptimizationConfig: tokenOptimizationConfig ?? this.tokenOptimizationConfig,
      stableBalanceConfig: _orCurrent(stableBalanceConfig, this.stableBalanceConfig),
      maxConcurrentClaims: maxConcurrentClaims ?? this.maxConcurrentClaims,
      sparkConfig: _orCurrent(sparkConfig, this.sparkConfig),
      backgroundTasksEnabled: backgroundTasksEnabled ?? this.backgroundTasksEnabled,
      proxy: _orCurrent(proxy, this.proxy),
      crossChainConfig: _orCurrent(crossChainConfig, this.crossChainConfig),
    );
  }
}
