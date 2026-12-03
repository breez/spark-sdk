import 'package:breez_sdk_spark_flutter/breez_sdk_spark_dart.dart';

/// Parses a u128 amount (token amounts and payment amounts), rejecting text
/// that is not a whole number.
U128 parseU128(String value) => tryParseU128(value) ?? (throw FormatException('Not a whole number', value));

/// Like [parseU128], but returns `null` for text that is not a whole number.
U128? tryParseU128(String value) => _digits.hasMatch(value) ? BigInt.parse(value) : null;

final _digits = RegExp(r'^[0-9]+$');
