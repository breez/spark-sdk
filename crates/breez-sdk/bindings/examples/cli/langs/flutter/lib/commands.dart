import 'dart:math';
import 'dart:typed_data';

import 'package:args/args.dart';
import 'package:breez_sdk_spark_flutter/breez_sdk_spark_dart.dart';
import 'package:crypto/crypto.dart';

import 'cli.dart';
import 'serialization.dart';
import 'token_allowances.dart';
import 'u128.dart';

/// All top-level command names (used for help text).
const commandNames = [
  'get-info',
  'get-payment',
  'fetch-lightning-send-status',
  'sync',
  'list-payments',
  'receive',
  'pay',
  'pay-batch',
  'pull-payment',
  'lnurl-pay',
  'lnurl-withdraw',
  'lnurl-auth',
  'claim-htlc-payment',
  'fetch-htlc-payments',
  'claim-deposit',
  'fetch-claim-deposit-quote',
  'parse',
  'refund-deposit',
  'list-unclaimed-deposits',
  'buy-bitcoin',
  'check-lightning-address-available',
  'get-lightning-address',
  'register-lightning-address',
  'authorize-lightning-address-transfer',
  'claim-lightning-address-transfer',
  'delete-lightning-address',
  'list-fiat-currencies',
  'list-fiat-rates',
  'recommended-fees',
  'get-tokens-metadata',
  'fetch-conversion-limits',
  'get-user-settings',
  'set-user-settings',
  'get-spark-status',
];

typedef CommandHandler = Future<void> Function(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args);

class CommandEntry {
  final String description;
  final CommandHandler handler;
  const CommandEntry(this.description, this.handler);
}

/// Build the command registry.
Map<String, CommandEntry> buildCommandRegistry() {
  return {
    'get-info': CommandEntry('Get balance information', _handleGetInfo),
    'get-payment': CommandEntry('Get the payment with the given ID', _handleGetPayment),
    'fetch-lightning-send-status': CommandEntry(
      'Fetch the status of a Lightning payment of a Bolt11 invoice from the operators',
      _handleFetchLightningSendStatus,
    ),
    'sync': CommandEntry('Sync wallet state', _handleSync),
    'list-payments': CommandEntry('List payments', _handleListPayments),
    'receive': CommandEntry('Receive a payment', _handleReceive),
    'pay': CommandEntry('Pay the given payment request', _handlePay),
    'pay-batch': CommandEntry('Pay several recipients with one token transaction', _handlePayBatch),
    'pull-payment': CommandEntry(
      'Pull a payment from a wallet that granted an allowance',
      _handlePullPayment,
    ),
    'lnurl-pay': CommandEntry('Pay using LNURL', _handleLnurlPay),
    'lnurl-withdraw': CommandEntry('Withdraw using LNURL', _handleLnurlWithdraw),
    'lnurl-auth': CommandEntry('Authenticate using LNURL', _handleLnurlAuth),
    'claim-htlc-payment': CommandEntry('Claim an HTLC payment', _handleClaimHtlcPayment),
    'fetch-htlc-payments': CommandEntry(
      'Fetch the HTLC payments locked to a payment hash from the operators',
      _handleFetchHtlcPayments,
    ),
    'claim-deposit': CommandEntry('Claim an on-chain deposit', _handleClaimDeposit),
    'fetch-claim-deposit-quote': CommandEntry(
      'Quote both ways of claiming a deposit',
      _handleFetchClaimDepositQuote,
    ),
    'parse': CommandEntry('Parse an input (invoice, address, LNURL)', _handleParse),
    'refund-deposit': CommandEntry('Refund an on-chain deposit', _handleRefundDeposit),
    'list-unclaimed-deposits': CommandEntry('List unclaimed on-chain deposits', _handleListUnclaimedDeposits),
    'buy-bitcoin': CommandEntry('Buy Bitcoin using an external provider', _handleBuyBitcoin),
    'check-lightning-address-available': CommandEntry(
      'Check if a lightning address username is available',
      _handleCheckLightningAddressAvailable,
    ),
    'get-lightning-address': CommandEntry('Get registered lightning address', _handleGetLightningAddress),
    'register-lightning-address': CommandEntry(
      'Register a lightning address',
      _handleRegisterLightningAddress,
    ),
    'authorize-lightning-address-transfer': CommandEntry(
      'Authorize transferring your lightning address to another pubkey',
      _handleAuthorizeLightningAddressTransfer,
    ),
    'claim-lightning-address-transfer': CommandEntry(
      'Claim a lightning address transfer authorized by the current owner',
      _handleClaimLightningAddressTransfer,
    ),
    'delete-lightning-address': CommandEntry('Delete lightning address', _handleDeleteLightningAddress),
    'list-fiat-currencies': CommandEntry('List fiat currencies', _handleListFiatCurrencies),
    'list-fiat-rates': CommandEntry('List available fiat rates', _handleListFiatRates),
    'recommended-fees': CommandEntry('Get recommended BTC fees', _handleRecommendedFees),
    'get-tokens-metadata': CommandEntry('Get metadata for token(s)', _handleGetTokensMetadata),
    'fetch-conversion-limits': CommandEntry(
      'Fetch conversion limits for a token',
      _handleFetchConversionLimits,
    ),
    'get-user-settings': CommandEntry('Get user settings', _handleGetUserSettings),
    'set-user-settings': CommandEntry('Update user settings', _handleSetUserSettings),
    'get-spark-status': CommandEntry('Get Spark network service status', _handleGetSparkStatus),
  };
}

// ---------------------------------------------------------------------------
// Argument parser helpers
// ---------------------------------------------------------------------------

ArgParser _parser(String name) => ArgParser(usageLineLength: 80);

/// Parse [args] with [parser], returning `null` if the user asked for help
/// or if parsing fails (prints usage + error in that case).
ArgResults? _parseArgs(ArgParser parser, List<String> args, String usage) {
  if (args.contains('help') || args.contains('--help') || args.contains('-h')) {
    print('Usage: $usage');
    print(parser.usage);
    return null;
  }
  try {
    return parser.parse(args);
  } on ArgParserException catch (e) {
    print('Usage: $usage');
    print(parser.usage);
    print('\nError: ${e.message}');
    return null;
  }
}

bool? _parseBool(String? value) {
  if (value == null) return null;
  return ['true', '1', 'yes'].contains(value.toLowerCase());
}

// ---------------------------------------------------------------------------
// Command handlers
// ---------------------------------------------------------------------------

// --- get-info ---

Future<void> _handleGetInfo(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('get-info')..addOption('ensure-synced', abbr: 'e');
  final results = _parseArgs(parser, args, 'get-info [options]');
  if (results == null) return;
  final ensureSynced = _parseBool(results.option('ensure-synced'));
  final result = await sdk.getInfo(request: GetInfoRequest(ensureSynced: ensureSynced));
  printValue(result);
}

// --- get-payment ---

Future<void> _handleGetPayment(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('get-payment');
  if (args.isEmpty || args.contains('help') || args.contains('--help')) {
    print('Usage: get-payment <payment_id>');
    return;
  }
  parser.parse(args);
  final paymentId = args.last;
  final result = await sdk.getPayment(request: GetPaymentRequest(paymentId: paymentId));
  printValue(result);
}

// --- fetch-lightning-send-status ---

Future<void> _handleFetchLightningSendStatus(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: fetch-lightning-send-status <invoice>');
    return;
  }
  final invoice = args.first;
  final result = await sdk.fetchLightningSendStatus(
    request: FetchLightningSendStatusRequest(invoice: invoice),
  );
  printValue(result);
}

// --- sync ---

Future<void> _handleSync(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.syncWallet(request: SyncWalletRequest());
  printValue(result);
}

// --- list-payments ---

PaymentType? _parsePaymentType(String s) {
  switch (s.toLowerCase()) {
    case 'send':
      return PaymentType.send;
    case 'receive':
      return PaymentType.receive;
    default:
      return null;
  }
}

PaymentStatus? _parsePaymentStatus(String s) {
  switch (s.toLowerCase()) {
    case 'completed':
      return PaymentStatus.completed;
    case 'pending':
      return PaymentStatus.pending;
    case 'failed':
      return PaymentStatus.failed;
    default:
      return null;
  }
}

SparkHtlcStatus? _parseHtlcStatus(String s) {
  switch (s) {
    case 'WaitingForPreimage':
      return SparkHtlcStatus.waitingForPreimage;
    case 'PreimageShared':
      return SparkHtlcStatus.preimageShared;
    case 'Returned':
      return SparkHtlcStatus.returned;
    default:
      return null;
  }
}

TokenTransactionType? _parseTxType(String s) {
  switch (s.toLowerCase()) {
    case 'mint':
      return TokenTransactionType.mint;
    case 'burn':
      return TokenTransactionType.burn;
    case 'transfer':
      return TokenTransactionType.transfer;
    default:
      return null;
  }
}

Future<void> _handleListPayments(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('list-payments')
    ..addMultiOption('type-filter', abbr: 't')
    ..addMultiOption('status-filter', abbr: 's')
    ..addOption('asset-filter', abbr: 'a')
    ..addMultiOption('spark-htlc-status-filter')
    ..addOption('tx-hash')
    ..addOption('tx-type')
    ..addOption('from-timestamp')
    ..addOption('to-timestamp')
    ..addOption('limit', abbr: 'l', defaultsTo: '10')
    ..addOption('offset', abbr: 'o', defaultsTo: '0')
    ..addOption('sort-ascending');
  final results = _parseArgs(parser, args, 'list-payments [options]');
  if (results == null) return;

  List<PaymentType>? typeFilter;
  final typeFilterValues = results.multiOption('type-filter');
  if (typeFilterValues.isNotEmpty) {
    typeFilter = typeFilterValues.map(_parsePaymentType).whereType<PaymentType>().toList();
  }

  List<PaymentStatus>? statusFilter;
  final statusFilterValues = results.multiOption('status-filter');
  if (statusFilterValues.isNotEmpty) {
    statusFilter = statusFilterValues.map(_parsePaymentStatus).whereType<PaymentStatus>().toList();
  }

  AssetFilter? assetFilter;
  final assetFilterStr = results.option('asset-filter');
  if (assetFilterStr != null) {
    if (assetFilterStr.toLowerCase() == 'bitcoin') {
      assetFilter = BitcoinAssetFilter();
    } else {
      assetFilter = TokenAssetFilter(assetFilterStr);
    }
  }

  final paymentDetailsFilter = <PaymentDetailsFilter>[];
  final htlcStatusValues = results.multiOption('spark-htlc-status-filter');
  if (htlcStatusValues.isNotEmpty) {
    final statuses = htlcStatusValues.map(_parseHtlcStatus).whereType<SparkHtlcStatus>().toList();
    if (statuses.isNotEmpty) {
      paymentDetailsFilter.add(SparkPaymentDetailsFilter(htlcStatus: statuses, conversionRefundNeeded: null));
    }
  }
  final txHash = results.option('tx-hash');
  if (txHash != null) {
    paymentDetailsFilter.add(
      TokenPaymentDetailsFilter(conversionRefundNeeded: null, txHash: txHash, txType: null),
    );
  }
  final txTypeStr = results.option('tx-type');
  if (txTypeStr != null) {
    final txType = _parseTxType(txTypeStr);
    if (txType != null) {
      paymentDetailsFilter.add(
        TokenPaymentDetailsFilter(conversionRefundNeeded: null, txHash: null, txType: txType),
      );
    }
  }

  final fromTimestampStr = results.option('from-timestamp');
  final toTimestampStr = results.option('to-timestamp');

  final result = await sdk.listPayments(
    request: ListPaymentsRequest(
      limit: int.parse(results.option('limit')!),
      offset: int.parse(results.option('offset')!),
      typeFilter: typeFilter,
      statusFilter: statusFilter,
      assetFilter: assetFilter,
      paymentDetailsFilter: paymentDetailsFilter.isNotEmpty ? paymentDetailsFilter : null,
      fromTimestamp: fromTimestampStr != null ? BigInt.parse(fromTimestampStr) : null,
      toTimestamp: toTimestampStr != null ? BigInt.parse(toTimestampStr) : null,
      sortAscending: _parseBool(results.option('sort-ascending')),
    ),
  );
  printValue(result);
}

// --- receive ---

Future<void> _handleReceive(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('receive')
    ..addOption(
      'method',
      abbr: 'm',
      mandatory: true,
      help: 'sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain',
    )
    ..addOption('description', abbr: 'd')
    ..addOption('amount', abbr: 'a')
    ..addOption('token-identifier', abbr: 't')
    ..addOption('expiry-secs', abbr: 'e')
    ..addOption('sender-public-key', abbr: 's')
    ..addFlag('hodl', defaultsTo: false)
    ..addOption('preimage', help: 'Preimage (hex) for the bolt11 invoice (conflicts with --hodl)')
    ..addOption(
      'description-hash',
      help: 'Description hash (hex SHA-256) for the bolt11 invoice (conflicts with -d)',
    )
    ..addFlag('new-address', defaultsTo: false, help: 'Get a new bitcoin deposit address')
    ..addFlag(
      'fees-included',
      defaultsTo: false,
      help: 'Deduct a partner fee on a bolt11 invoice from the amount instead of adding it on top',
    )
    ..addOption(
      'cross-chain-max-slippage-bps',
      help: 'Max slippage in bps for cross-chain receives (10..500)',
    )
    ..addFlag('cross-chain-fees-included', defaultsTo: false, help: 'Deduct fees from the amount')
    ..addOption('cross-chain-target-overpay-bps', help: 'Overpay buffer in bps (0..500)')
    ..addFlag('cross-chain-to-bitcoin', defaultsTo: false, help: 'Deliver cross-chain receive as Bitcoin')
    ..addOption('cross-chain-refund-address', help: "Payer's address on the route's chain for refunds");
  final results = _parseArgs(parser, args, 'receive -m <method> [options]');
  if (results == null) return;

  final method = results.option('method')!.toLowerCase();
  final description = results.option('description');
  final amountStr = results.option('amount');
  final amount = amountStr != null ? BigInt.parse(amountStr) : null;
  final tokenIdentifier = results.option('token-identifier');
  final expirySecsStr = results.option('expiry-secs');
  final expirySecs = expirySecsStr != null ? int.parse(expirySecsStr) : null;
  final senderPublicKey = results.option('sender-public-key');
  final hodl = results.flag('hodl');
  final callerPreimage = results.option('preimage');
  if (hodl && callerPreimage != null) {
    print('--hodl and --preimage conflict: use one or the other');
    return;
  }
  final descriptionHash = results.option('description-hash');
  if (description != null && descriptionHash != null) {
    print('--description and --description-hash conflict: use one or the other');
    return;
  }
  final newAddress = results.flag('new-address');

  ReceivePaymentMethod paymentMethod;
  switch (method) {
    case 'sparkaddress':
      paymentMethod = SparkAddressReceivePaymentMethod();
    case 'sparkinvoice':
      BigInt? expiryTime;
      if (expirySecs != null) {
        expiryTime = BigInt.from(DateTime.now().millisecondsSinceEpoch ~/ 1000 + expirySecs);
      }
      paymentMethod = SparkInvoiceReceivePaymentMethod(
        amount: amountStr != null ? parseU128(amountStr) : null,
        tokenIdentifier: tokenIdentifier,
        expiryTime: expiryTime,
        description: description,
        senderPublicKey: senderPublicKey,
      );
    case 'bitcoin':
      paymentMethod = BitcoinAddressReceivePaymentMethod(newAddress);
    case 'bolt11':
      String? paymentHash;
      if (hodl) {
        final random = Random.secure();
        final preimageBytes = Uint8List(32);
        for (var i = 0; i < 32; i++) {
          preimageBytes[i] = random.nextInt(256);
        }
        final preimage = _bytesToHex(preimageBytes);
        paymentHash = _bytesToHex(sha256.convert(preimageBytes).bytes);
        print('HODL invoice preimage: $preimage');
        print('Payment hash: $paymentHash');
        print('Save the preimage! Use `claim-htlc-payment` with it to settle.');
      }
      final Bolt11InvoiceDescription invoiceDescription = descriptionHash != null
          ? HashBolt11InvoiceDescription(descriptionHash)
          : MemoBolt11InvoiceDescription(description ?? '');
      paymentMethod = Bolt11InvoiceReceivePaymentMethod(
        description: invoiceDescription,
        amountSats: amount,
        expirySecs: expirySecs,
        paymentHash: paymentHash,
        receiverIdentityPublicKey: null,
        preimage: callerPreimage,
        feePolicy: results.flag('fees-included') ? FeePolicy.feesIncluded : null,
      );
    case 'crosschain':
      if (amount == null) {
        print('--amount is required for cross-chain receive');
        return;
      }
      final crossChainToBitcoin = results.flag('cross-chain-to-bitcoin');
      if (crossChainToBitcoin && tokenIdentifier != null) {
        print('--cross-chain-to-bitcoin conflicts with --token-identifier');
        return;
      }
      final route = await _selectCrossChainRoute(
        sdk,
        ReceiveCrossChainRouteFilter(contractAddress: null, deliveryMethod: null),
      );
      if (route == null) return;
      final crossChainFeesIncluded = results.flag('cross-chain-fees-included');
      final feeMode = crossChainFeesIncluded ? CrossChainFeeMode.feesIncluded : null;
      final maxSlippageBpsStr = results.option('cross-chain-max-slippage-bps');
      final maxSlippageBps = maxSlippageBpsStr != null ? int.parse(maxSlippageBpsStr) : null;
      final targetOverpayBpsStr = results.option('cross-chain-target-overpay-bps');
      final targetOverpayBps = targetOverpayBpsStr != null ? int.parse(targetOverpayBpsStr) : null;
      final crossChainRefundAddress = results.option('cross-chain-refund-address');
      SparkAsset? destination;
      if (crossChainToBitcoin) {
        destination = BitcoinSparkAsset();
      } else if (tokenIdentifier != null) {
        destination = TokenSparkAsset(tokenIdentifier);
      }
      paymentMethod = CrossChainReceivePaymentMethod(
        route: route,
        amount: parseU128(amountStr!),
        destination: destination,
        feeMode: feeMode,
        maxSlippageBps: maxSlippageBps,
        targetOverpayBps: targetOverpayBps,
        refundAddress: crossChainRefundAddress,
      );
    default:
      print('Invalid payment method: $method');
      return;
  }

  final result = await sdk.receivePayment(request: ReceivePaymentRequest(paymentMethod: paymentMethod));

  final fee = result.fee;
  if (fee is FixedReceiveFee && fee.amount > BigInt.zero) {
    print('Prepared payment requires fee of ${fee.amount} sats/token base units\n');
  } else if (fee is RateReceiveFee) {
    print('Prepared payment requires fee of ${fee.bps} bps of the amount sent plus ${fee.fixedSats} sats\n');
  }

  printValue(result);
}

// --- pay ---

Future<void> _handlePay(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('pay')
    ..addOption('payment-request', abbr: 'r', mandatory: true, help: 'Invoice, address, or LNURL to pay')
    ..addOption('amount', abbr: 'a')
    ..addOption('token-identifier', abbr: 't')
    ..addOption('idempotency-key', abbr: 'i')
    ..addFlag('from-bitcoin', defaultsTo: false)
    ..addOption('from-token')
    ..addOption('convert-max-slippage-bps', abbr: 's')
    ..addOption('cross-chain-max-slippage-bps')
    ..addFlag('fees-included', defaultsTo: false);
  final results = _parseArgs(parser, args, 'pay -r <request> [options]');
  if (results == null) return;

  final paymentRequestInput = results.option('payment-request')!;
  final amountStr = results.option('amount');
  final amount = amountStr != null ? parseU128(amountStr) : null;
  final tokenIdentifier = results.option('token-identifier');
  final idempotencyKey = results.option('idempotency-key');
  final fromBitcoin = results.flag('from-bitcoin');
  final fromToken = results.option('from-token');
  final slippageStr = results.option('convert-max-slippage-bps');
  final slippage = slippageStr != null ? int.parse(slippageStr) : null;
  final crossChainSlippageStr = results.option('cross-chain-max-slippage-bps');
  final crossChainSlippage = crossChainSlippageStr != null ? int.parse(crossChainSlippageStr) : null;
  final feesIncluded = results.flag('fees-included');

  ConversionOptions? conversionOptions;
  if (fromBitcoin) {
    conversionOptions = ConversionOptions(
      conversionType: FromBitcoinConversionType(),
      maxSlippageBps: slippage,
      completionTimeoutSecs: null,
    );
  } else if (fromToken != null) {
    conversionOptions = ConversionOptions(
      conversionType: ToBitcoinConversionType(fromToken),
      maxSlippageBps: slippage,
      completionTimeoutSecs: null,
    );
  }

  final feePolicy = feesIncluded ? FeePolicy.feesIncluded : null;

  PaymentRequest paymentRequest;
  final parsed = await sdk.parse(input: paymentRequestInput);
  if (parsed is CrossChainAddressInputType) {
    final addressDetails = parsed.v0;
    final address = addressDetails.address;
    final route = await _selectCrossChainRoute(
      sdk,
      SendCrossChainRouteFilter(addressDetails: addressDetails, deliveryMethod: null),
    );
    if (route == null) return;
    paymentRequest = CrossChainPaymentRequest(
      address: address,
      route: route,
      maxSlippageBps: crossChainSlippage,
      targetOverpayBps: null,
    );
  } else {
    paymentRequest = InputPaymentRequest(paymentRequestInput);
  }

  final prepareResponse = await sdk.prepareSendPayment(
    request: PrepareSendPaymentRequest(
      paymentRequest: paymentRequest,
      amount: amount,
      tokenIdentifier: tokenIdentifier,
      conversionOptions: conversionOptions,
      feePolicy: feePolicy,
    ),
  );

  if (prepareResponse.conversionEstimate != null) {
    final est = prepareResponse.conversionEstimate!;
    final inUnits = est.options.conversionType is FromBitcoinConversionType ? 'sats' : 'token base units';
    final outUnits = est.options.conversionType is FromBitcoinConversionType ? 'token base units' : 'sats';
    print(
      'Estimated conversion from ${est.amountIn} $inUnits to ${est.amountOut} $outUnits '
      'with a ${est.fee} token base units fee',
    );
    final answer = await prompt('Do you want to continue (y/n): ', defaultValue: 'y');
    if (answer.toLowerCase() != 'y') {
      print('Payment cancelled');
      return;
    }
  }

  final paymentMethod = prepareResponse.paymentMethod;
  if (paymentMethod is CrossChainAddressSendPaymentMethod) {
    final cc = paymentMethod;
    final serviceFeeDenom = _serviceFeeDenomination(cc.serviceFeeAsset, cc.serviceFeeAssetDecimals);
    final denomination = tokenIdentifier != null || prepareResponse.tokenIdentifier != null
        ? 'token base units'
        : 'sats';
    print(
      'Cross-chain send: ${cc.amountIn} $denomination '
      '(~${cc.assetAmountIn} ${cc.route.asset}) '
      '-> ~${cc.estimatedOut} ${cc.route.asset} on ${cc.route.chain} '
      'to ${cc.recipientAddress}',
    );
    print('Fee (total, in ${cc.route.asset}): ${cc.feeAmount}');
    print('Service fee: ${cc.serviceFeeAmount} $serviceFeeDenom');
    print('Source transfer fee: ${cc.sourceTransferFeeSats} sats');
    final answer = await prompt('Do you want to continue (y/n): ', defaultValue: 'y');
    if (answer.toLowerCase() != 'y') {
      print('Payment cancelled');
      return;
    }
  }

  final paymentOptions = await _readPaymentOptions(paymentMethod);

  final sendResponse = await sdk.sendPayment(
    request: SendPaymentRequest(
      prepareResponse: prepareResponse,
      options: paymentOptions,
      idempotencyKey: idempotencyKey,
    ),
  );
  printValue(sendResponse);
}

// --- pay-batch ---

BatchRecipient? _parseBatchRecipient(String s) {
  final parts = s.split(':');
  final paymentRequest = parts[0];
  if (paymentRequest.isEmpty) {
    print("Missing payment request in '$s'");
    return null;
  }

  U128? amount;
  if (parts.length > 1 && parts[1].isNotEmpty) {
    final parsed = tryParseU128(parts[1]);
    if (parsed == null) {
      print("Invalid amount '${parts[1]}': must be a valid number");
      return null;
    }
    amount = parsed;
  }

  String? tokenIdentifier;
  if (parts.length > 2 && parts[2].isNotEmpty) {
    tokenIdentifier = parts[2];
  }

  if (parts.length > 3) {
    print("Invalid recipient '$s'. Expected 'payment_request[:amount[:token_identifier]]'");
    return null;
  }

  return BatchRecipient(paymentRequest: paymentRequest, amount: amount, tokenIdentifier: tokenIdentifier);
}

Future<void> _handlePayBatch(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('pay-batch')
    ..addMultiOption('recipient', abbr: 'r', help: 'payment_request[:amount[:token_identifier]]');
  final results = _parseArgs(parser, args, 'pay-batch -r <recipient> [-r <recipient> ...]');
  if (results == null) return;

  final recipientStrs = results.multiOption('recipient');
  if (recipientStrs.isEmpty) {
    print('At least one --recipient (-r) is required');
    return;
  }

  final recipients = <BatchRecipient>[];
  for (final s in recipientStrs) {
    final r = _parseBatchRecipient(s);
    if (r == null) return;
    recipients.add(r);
  }

  final prepareResponse = await sdk.prepareSendBatch(
    request: PrepareSendBatchRequest(recipients: recipients),
  );

  for (final total in prepareResponse.totals) {
    final asset = total.tokenIdentifier ?? 'sats';
    print('Sending ${total.amount} base units of $asset');
  }
  final answer = await prompt('Do you want to continue (y/n): ', defaultValue: 'y');
  if (answer.toLowerCase() != 'y') {
    print('Payment cancelled');
    return;
  }

  final response = await sdk.sendBatch(request: SendBatchRequest(prepareResponse: prepareResponse));
  printValue(response.payments);
}

// --- pull-payment ---

PullReceiver? _parsePullReceiver(String s) {
  final colonIdx = s.lastIndexOf(':');
  if (colonIdx < 0) {
    final amount = tryParseU128(s);
    if (amount == null) {
      print("Invalid receiver '$s': expected an amount or 'address:amount'");
      return null;
    }
    return PullReceiver(receiverAddress: null, amount: amount);
  }
  final address = s.substring(0, colonIdx);
  final amountStr = s.substring(colonIdx + 1);
  final amount = tryParseU128(amountStr);
  if (amount == null) {
    print("Invalid amount in receiver '$s'");
    return null;
  }
  return PullReceiver(receiverAddress: address.isNotEmpty ? address : null, amount: amount);
}

Future<void> _handlePullPayment(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('pull-payment')
    ..addMultiOption('receiver', abbr: 'r', help: 'amount or address:amount (repeatable)');
  final results = _parseArgs(
    parser,
    args,
    'pull-payment <payer_address> <token_identifier> -r <receiver> [-r <receiver>...]',
  );
  if (results == null) return;

  if (results.rest.length < 2) {
    print('Usage: pull-payment <payer_address> <token_identifier> -r <receiver> [-r <receiver>...]');
    return;
  }
  final payerAddress = results.rest[0];
  final tokenIdentifier = results.rest[1];

  final receiverStrs = results.multiOption('receiver');
  if (receiverStrs.isEmpty) {
    print('At least one --receiver (-r) is required');
    return;
  }

  final receivers = <PullReceiver>[];
  for (final s in receiverStrs) {
    final r = _parsePullReceiver(s);
    if (r == null) return;
    receivers.add(r);
  }

  final prepareResponse = await sdk.preparePullPayment(
    request: PreparePullPaymentRequest(
      payerAddress: payerAddress,
      tokenIdentifier: tokenIdentifier,
      receivers: receivers,
    ),
  );

  print(
    'Pulling ${prepareResponse.amount} base units of ${prepareResponse.tokenIdentifier} '
    'from ${prepareResponse.payerAddress}',
  );
  for (final receiver in prepareResponse.receivers) {
    print('  ${receiver.amount} to ${receiver.receiverAddress ?? ''}');
  }
  final answer = await prompt('Do you want to continue (y/n): ', defaultValue: 'y');
  if (answer.toLowerCase() != 'y') {
    print('Pull cancelled');
    return;
  }

  final response = await pullUntilSettled(sdk, prepareResponse);
  printValue(response);
}

// --- lnurl-pay ---

Future<void> _handleLnurlPay(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('lnurl-pay')
    ..addOption('comment', abbr: 'c')
    ..addOption('validate', abbr: 'v')
    ..addOption('idempotency-key', abbr: 'i')
    ..addOption('token-identifier', abbr: 't')
    ..addOption('from-token')
    ..addOption('convert-max-slippage-bps', abbr: 's')
    ..addFlag('fees-included', defaultsTo: false);
  final results = _parseArgs(parser, args, 'lnurl-pay <lnurl-or-address> [options]');
  if (results == null) return;

  // The LNURL is the first positional argument (remaining args)
  if (results.rest.isEmpty) {
    print('Usage: lnurl-pay <lnurl-or-lightning-address> [options]');
    return;
  }
  final lnurl = results.rest.first;

  final tokenIdentifier = results.option('token-identifier');
  final fromToken = results.option('from-token');
  final slippageStr = results.option('convert-max-slippage-bps');
  final slippage = slippageStr != null ? int.parse(slippageStr) : null;
  final feesIncluded = results.flag('fees-included');

  ConversionOptions? conversionOptions;
  if (fromToken != null) {
    conversionOptions = ConversionOptions(
      conversionType: ToBitcoinConversionType(fromToken),
      maxSlippageBps: slippage,
      completionTimeoutSecs: null,
    );
  }

  final feePolicy = feesIncluded ? FeePolicy.feesIncluded : null;

  final parsed = await sdk.parse(input: lnurl);

  LnurlPayRequestDetails payRequest;
  if (parsed is LightningAddressInputType) {
    payRequest = parsed.v0.payRequest;
  } else if (parsed is LnurlPayInputType) {
    payRequest = parsed.v0;
  } else {
    print('Invalid input: expected LNURL-pay or Lightning address');
    return;
  }

  final k = BigInt.from(1000);
  final minSendable = (payRequest.minSendable + k - BigInt.one) ~/ k;
  final maxSendable = payRequest.maxSendable ~/ k;
  final promptText = tokenIdentifier == null
      ? 'Amount to pay (min $minSendable sat, max $maxSendable sat): '
      : 'Amount to pay (min $minSendable sat, max $maxSendable sat) in token base units: ';
  final amountStr = await prompt(promptText);
  final prepareResponse = await sdk.prepareLnurlPay(
    request: PrepareLnurlPayRequest(
      amount: parseU128(amountStr),
      comment: results.option('comment'),
      payRequest: payRequest,
      validateSuccessActionUrl: _parseBool(results.option('validate')),
      tokenIdentifier: tokenIdentifier,
      conversionOptions: conversionOptions,
      feePolicy: feePolicy,
    ),
  );

  if (prepareResponse.conversionEstimate != null) {
    final est = prepareResponse.conversionEstimate!;
    print(
      'Estimated conversion of ${est.amountIn} token base units → ${est.amountOut} sats with a ${est.fee} token base units fee',
    );
    final answer = await prompt('Do you want to continue (y/n): ', defaultValue: 'y');
    if (answer.toLowerCase() != 'y') {
      print('Payment cancelled');
      return;
    }
  }

  printValue(prepareResponse);
  final answer = await prompt('Do you want to continue? (y/n): ', defaultValue: 'y');
  if (answer.toLowerCase() != 'y') return;

  final result = await sdk.lnurlPay(
    request: LnurlPayRequest(
      prepareResponse: prepareResponse,
      idempotencyKey: results.option('idempotency-key'),
    ),
  );
  printValue(result);
}

// --- lnurl-withdraw ---

Future<void> _handleLnurlWithdraw(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('lnurl-withdraw')..addOption('timeout', abbr: 't');
  final results = _parseArgs(parser, args, 'lnurl-withdraw <lnurl> [options]');
  if (results == null) return;

  if (results.rest.isEmpty) {
    print('Usage: lnurl-withdraw <lnurl> [options]');
    return;
  }
  final lnurl = results.rest.first;
  final timeoutStr = results.option('timeout');
  final timeout = timeoutStr != null ? int.parse(timeoutStr) : null;

  final parsed = await sdk.parse(input: lnurl);

  if (parsed is! LnurlWithdrawInputType) {
    print('Invalid input: expected LNURL-withdraw');
    return;
  }

  final withdrawRequest = parsed.v0;
  final k = BigInt.from(1000);
  final minWithdrawable = (withdrawRequest.minWithdrawable + k - BigInt.one) ~/ k;
  final maxWithdrawable = withdrawRequest.maxWithdrawable ~/ k;
  final amountStr = await prompt('Amount to withdraw (min $minWithdrawable sat, max $maxWithdrawable sat): ');
  final amountSats = BigInt.parse(amountStr);

  final result = await sdk.lnurlWithdraw(
    request: LnurlWithdrawRequest(
      amountSats: amountSats,
      withdrawRequest: withdrawRequest,
      completionTimeoutSecs: timeout,
    ),
  );
  printValue(result);
}

// --- lnurl-auth ---

Future<void> _handleLnurlAuth(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: lnurl-auth <lnurl>');
    return;
  }
  final lnurl = args.first;

  final parsed = await sdk.parse(input: lnurl);

  if (parsed is! LnurlAuthInputType) {
    print('Invalid input: expected LNURL-auth');
    return;
  }

  final authRequest = parsed.v0;
  final action = authRequest.action ?? 'auth';
  final answer = await prompt(
    'Authenticate with ${authRequest.domain} (action: $action)? (y/n): ',
    defaultValue: 'y',
  );
  if (answer.toLowerCase() != 'y') return;

  final result = await sdk.lnurlAuth(requestData: authRequest);
  printValue(result);
}

// --- claim-htlc-payment ---

Future<void> _handleClaimHtlcPayment(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('claim-htlc-payment')
    ..addOption('transfer-id', help: 'The ID of the payment to claim')
    ..addOption(
      'min-amount-sats',
      help: 'The least this wallet has to get from the HTLC, in sats. The claim fails if it gets less',
    );
  final results = _parseArgs(
    parser,
    args,
    'claim-htlc-payment <preimage> [--transfer-id <id>] [--min-amount-sats <sats>]',
  );
  if (results == null) return;

  if (results.rest.isEmpty) {
    print('Usage: claim-htlc-payment <preimage> [--transfer-id <id>] [--min-amount-sats <sats>]');
    return;
  }
  final preimage = results.rest.first;
  final transferId = results.option('transfer-id');
  final minAmountStr = results.option('min-amount-sats');
  final minAmountSats = minAmountStr != null ? BigInt.parse(minAmountStr) : null;
  final result = await sdk.claimHtlcPayment(
    request: ClaimHtlcPaymentRequest(
      preimage: preimage,
      transferId: transferId,
      minAmountSats: minAmountSats,
    ),
  );
  printValue(result.payment);
}

// --- fetch-htlc-payments ---

Future<void> _handleFetchHtlcPayments(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: fetch-htlc-payments <payment_hash>');
    return;
  }
  final paymentHash = args.first;
  final result = await sdk.fetchHtlcPayments(request: FetchHtlcPaymentsRequest(paymentHash: paymentHash));
  printValue(result);
}

// --- claim-deposit ---

Future<void> _handleClaimDeposit(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('claim-deposit')
    ..addOption('fee-sat')
    ..addOption('sat-per-vbyte')
    ..addOption('recommended-fee-leeway')
    ..addOption('proportional-ppm');
  final results = _parseArgs(parser, args, 'claim-deposit <txid> <vout> [options]');
  if (results == null) return;

  if (results.rest.length < 2) {
    print('Usage: claim-deposit <txid> <vout> [options]');
    return;
  }
  final txid = results.rest[0];
  final vout = int.parse(results.rest[1]);

  final feeSatStr = results.option('fee-sat');
  final satPerVbyteStr = results.option('sat-per-vbyte');
  final leewayStr = results.option('recommended-fee-leeway');
  final proportionalPpmStr = results.option('proportional-ppm');
  final proportionalPpm = proportionalPpmStr != null ? int.parse(proportionalPpmStr) : null;

  MaxOnchainFee? onchain;
  BigInt? fixedSats;
  if (satPerVbyteStr != null && leewayStr != null) {
    print('Cannot specify both sat_per_vbyte and recommended_fee_leeway');
    return;
  } else if (satPerVbyteStr != null) {
    onchain = RateMaxOnchainFee(BigInt.parse(satPerVbyteStr));
    fixedSats = feeSatStr != null ? BigInt.parse(feeSatStr) : null;
  } else if (leewayStr != null) {
    onchain = NetworkRecommendedMaxOnchainFee(BigInt.parse(leewayStr));
    fixedSats = feeSatStr != null ? BigInt.parse(feeSatStr) : null;
  } else if (feeSatStr != null) {
    onchain = FixedMaxOnchainFee(BigInt.parse(feeSatStr));
  }

  if (onchain == null && proportionalPpm != null) {
    print('proportional_ppm requires fee_sat, sat_per_vbyte or recommended_fee_leeway');
    return;
  }

  MaxFee? maxFee;
  if (onchain != null) {
    maxFee = MaxFee(onchain: onchain, proportionalPpm: proportionalPpm, fixedSats: fixedSats);
  }

  final result = await sdk.claimDeposit(
    request: ClaimDepositRequest(txid: txid, vout: vout, maxFee: maxFee),
  );
  printValue(result);
}

// --- fetch-claim-deposit-quote ---

Future<void> _handleFetchClaimDepositQuote(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: fetch-claim-deposit-quote <txid> <vout>');
    return;
  }
  if (args.length < 2) {
    print('Usage: fetch-claim-deposit-quote <txid> <vout>');
    return;
  }
  final txid = args[0];
  final vout = int.parse(args[1]);

  final result = await sdk.fetchClaimDepositQuote(
    request: FetchClaimDepositQuoteRequest(txid: txid, vout: vout),
  );
  printValue(result);
}

// --- parse ---

Future<void> _handleParse(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: parse <input>');
    return;
  }
  final input = args.first;
  final result = await sdk.parse(input: input);
  printValue(result);
}

// --- refund-deposit ---

Future<void> _handleRefundDeposit(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('refund-deposit')
    ..addOption('fee-sat')
    ..addOption('sat-per-vbyte');
  final results = _parseArgs(parser, args, 'refund-deposit <txid> <vout> <address> [options]');
  if (results == null) return;

  if (results.rest.length < 3) {
    print('Usage: refund-deposit <txid> <vout> <destination_address> [options]');
    return;
  }
  final txid = results.rest[0];
  final vout = int.parse(results.rest[1]);
  final destinationAddress = results.rest[2];

  final feeSatStr = results.option('fee-sat');
  final satPerVbyteStr = results.option('sat-per-vbyte');

  if (feeSatStr != null && satPerVbyteStr != null) {
    print('Cannot specify both fee_sat and sat_per_vbyte');
    return;
  }

  Fee fee;
  if (feeSatStr != null) {
    fee = FixedFee(BigInt.parse(feeSatStr));
  } else if (satPerVbyteStr != null) {
    fee = RateFee(BigInt.parse(satPerVbyteStr));
  } else {
    print('Must specify either --fee-sat or --sat-per-vbyte');
    return;
  }

  final result = await sdk.refundDeposit(
    request: RefundDepositRequest(txid: txid, vout: vout, destinationAddress: destinationAddress, fee: fee),
  );
  printValue(result);
}

// --- list-unclaimed-deposits ---

Future<void> _handleListUnclaimedDeposits(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.listUnclaimedDeposits(request: ListUnclaimedDepositsRequest());
  printValue(result);
}

// --- buy-bitcoin ---

Future<void> _handleBuyBitcoin(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('buy-bitcoin')
    ..addOption('provider', defaultsTo: 'moonpay', help: 'Provider: moonpay (default), cashapp or mtpelerin')
    ..addOption('amount-sat', help: 'Amount in satoshis')
    ..addOption('amount', help: 'USDC amount in 6-decimal base units (MoonPay cross-chain)')
    ..addFlag('fees-included', defaultsTo: false, help: 'Deduct fee from --amount instead of adding on top')
    ..addOption('source-amount', help: 'Fiat to spend, in whole units of --source-currency (Mt Pelerin only)')
    ..addOption('source-currency', help: 'Currency of --source-amount, such as EUR (Mt Pelerin only)')
    ..addOption('redirect-url', help: 'Redirect URL after purchase (MoonPay only)');
  final results = _parseArgs(parser, args, 'buy-bitcoin [options]');
  if (results == null) return;

  final provider = results.option('provider')!.toLowerCase();
  final amountSatStr = results.option('amount-sat');
  final amountSat = amountSatStr != null ? BigInt.parse(amountSatStr) : null;
  final amountStr = results.option('amount');
  final amount = amountStr != null ? parseU128(amountStr) : null;
  final feesIncluded = results.flag('fees-included');
  final sourceAmountStr = results.option('source-amount');
  final sourceAmount = sourceAmountStr != null ? BigInt.parse(sourceAmountStr) : null;
  final sourceCurrency = results.option('source-currency');
  final redirectUrl = results.option('redirect-url');

  if (amount != null && amountSat != null) {
    print('--amount and --amount-sat are mutually exclusive');
    return;
  }
  if (feesIncluded && amount == null) {
    print('--fees-included requires --amount');
    return;
  }
  if ((sourceAmount != null) != (sourceCurrency != null)) {
    print('--source-amount and --source-currency must be specified together');
    return;
  }
  if (sourceAmount != null && (amountSat != null || amount != null)) {
    print('--source-amount conflicts with --amount-sat and --amount');
    return;
  }

  BuyBitcoinRequest request;
  switch (provider) {
    case 'cashapp' || 'cash_app' || 'cash-app':
      if (amountSat == null) {
        print('--amount-sat is required when --provider is cashapp');
        return;
      }
      request = CashAppBuyBitcoinRequest(amountSat);
    case 'mtpelerin' || 'mt_pelerin' || 'mt-pelerin':
      MtPelerinAmount mtPelerinAmount;
      if (amountSat != null) {
        mtPelerinAmount = DestinationMtPelerinAmount(amountSat);
      } else if (sourceAmount != null && sourceCurrency != null) {
        mtPelerinAmount = SourceMtPelerinAmount(amount: sourceAmount, currency: sourceCurrency);
      } else {
        print('--amount-sat or --source-amount is required when --provider is mtpelerin');
        return;
      }
      request = MtPelerinBuyBitcoinRequest(mtPelerinAmount);
    default:
      MoonpayDelivery? delivery;
      if (amount != null) {
        delivery = CrossChainMoonpayDelivery(
          amount: amount,
          feeMode: feesIncluded ? CrossChainFeeMode.feesIncluded : null,
        );
      } else if (amountSat != null) {
        delivery = BitcoinMoonpayDelivery(amountSat);
      }
      request = MoonpayBuyBitcoinRequest(delivery: delivery, redirectUrl: redirectUrl);
  }

  final result = await sdk.buyBitcoin(request: request);
  print('Open this URL in a browser to complete the purchase:');
  print(result.url);
  final info = result.crossChainInfo;
  if (info != null) {
    print('Conversion quote:');
    printValue(info);
  }
}

// --- check-lightning-address-available ---

Future<void> _handleCheckLightningAddressAvailable(
  BreezSdk sdk,
  TokenIssuer tokenIssuer,
  List<String> args,
) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: check-lightning-address-available <username>');
    return;
  }
  final username = args.first;
  final result = await sdk.checkLightningAddressAvailable(
    request: CheckLightningAddressRequest(username: username),
  );
  printValue(result);
}

// --- get-lightning-address ---

Future<void> _handleGetLightningAddress(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.getLightningAddress();
  printValue(result);
}

// --- register-lightning-address ---

Future<void> _handleRegisterLightningAddress(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: register-lightning-address <username> [description]');
    return;
  }
  final username = args[0];
  final description = args.length > 1 ? args[1] : null;
  final result = await sdk.registerLightningAddress(
    request: RegisterLightningAddressRequest(username: username, description: description),
  );
  printValue(result);
}

// --- authorize-lightning-address-transfer ---

Future<void> _handleAuthorizeLightningAddressTransfer(
  BreezSdk sdk,
  TokenIssuer tokenIssuer,
  List<String> args,
) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: authorize-lightning-address-transfer <transferee_pubkey>');
    return;
  }
  final transfereePubkey = args.first;
  final result = await sdk.authorizeLightningAddressTransfer(
    request: AuthorizeTransferRequest(transfereePubkey: transfereePubkey),
  );
  printValue(result);
}

// --- claim-lightning-address-transfer ---

Future<void> _handleClaimLightningAddressTransfer(
  BreezSdk sdk,
  TokenIssuer tokenIssuer,
  List<String> args,
) async {
  final parser = _parser('claim-lightning-address-transfer')
    ..addOption('from-pubkey', mandatory: true, help: 'Current owner identity pubkey (hex)')
    ..addOption('from-signature', mandatory: true, help: 'Current owner authorization signature (hex)')
    ..addOption('from-domain', mandatory: true, help: 'Lightning address domain the authorization is for')
    ..addOption(
      'from-timestamp',
      mandatory: true,
      help: 'When the authorization was produced (seconds since the Unix epoch)',
    );
  final results = _parseArgs(
    parser,
    args,
    'claim-lightning-address-transfer <username> [description] --from-pubkey <pubkey> '
    '--from-signature <sig> --from-domain <domain> --from-timestamp <secs>',
  );
  if (results == null) return;

  if (results.rest.isEmpty) {
    print(
      'Usage: claim-lightning-address-transfer <username> [description] --from-pubkey <pubkey> '
      '--from-signature <sig> --from-domain <domain> --from-timestamp <secs>',
    );
    return;
  }
  final username = results.rest[0];
  final description = results.rest.length > 1 ? results.rest[1] : null;
  final fromPubkey = results.option('from-pubkey')!;
  final fromSignature = results.option('from-signature')!;
  final fromDomain = results.option('from-domain')!;
  final fromTimestamp = BigInt.parse(results.option('from-timestamp')!);

  final result = await sdk.claimLightningAddressTransfer(
    request: ClaimTransferRequest(
      authorization: TransferAuthorization(
        username: username,
        pubkey: fromPubkey,
        signature: fromSignature,
        domain: fromDomain,
        timestamp: fromTimestamp,
      ),
      description: description,
    ),
  );
  printValue(result);
}

// --- delete-lightning-address ---

Future<void> _handleDeleteLightningAddress(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  await sdk.deleteLightningAddress();
  print('Lightning address deleted');
}

// --- list-fiat-currencies ---

Future<void> _handleListFiatCurrencies(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.listFiatCurrencies();
  printValue(result);
}

// --- list-fiat-rates ---

Future<void> _handleListFiatRates(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.listFiatRates();
  printValue(result);
}

// --- recommended-fees ---

Future<void> _handleRecommendedFees(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.recommendedFees();
  printValue(result);
}

// --- get-tokens-metadata ---

Future<void> _handleGetTokensMetadata(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  if (args.isEmpty || args.first == 'help' || args.first == '--help') {
    print('Usage: get-tokens-metadata <token_identifier> [token_identifier...]');
    return;
  }
  final result = await sdk.getTokensMetadata(request: GetTokensMetadataRequest(tokenIdentifiers: args));
  printValue(result);
}

// --- fetch-conversion-limits ---

Future<void> _handleFetchConversionLimits(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('fetch-conversion-limits')..addFlag('from-bitcoin', abbr: 'f', defaultsTo: false);
  final results = _parseArgs(parser, args, 'fetch-conversion-limits [-f] <token_identifier>');
  if (results == null) return;

  if (results.rest.isEmpty) {
    print('Usage: fetch-conversion-limits [-f] <token_identifier>');
    return;
  }
  final tokenIdentifier = results.rest.first;
  final fromBitcoin = results.flag('from-bitcoin');

  FetchConversionLimitsRequest request;
  if (fromBitcoin) {
    request = FetchConversionLimitsRequest(
      conversionType: FromBitcoinConversionType(),
      tokenIdentifier: tokenIdentifier,
    );
  } else {
    request = FetchConversionLimitsRequest(
      conversionType: ToBitcoinConversionType(tokenIdentifier),
      tokenIdentifier: null,
    );
  }

  final result = await sdk.fetchConversionLimits(request: request);
  printValue(result);
}

// --- get-user-settings ---

Future<void> _handleGetUserSettings(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await sdk.getUserSettings();
  printValue(result);
}

// --- set-user-settings ---

Future<void> _handleSetUserSettings(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final parser = _parser('set-user-settings')
    ..addOption('private', abbr: 'p')
    ..addOption('master-key', abbr: 'm', help: 'Hex encoded public key for master identity')
    ..addFlag('clear-master-key', defaultsTo: false, help: 'Remove the master identity');
  final results = _parseArgs(parser, args, 'set-user-settings [options]');
  if (results == null) return;

  final masterKey = results.option('master-key');
  final clearMasterKey = results.flag('clear-master-key');
  if (masterKey != null && clearMasterKey) {
    print('Cannot specify both --master-key and --clear-master-key');
    return;
  }

  final privateMode = _parseBool(results.option('private'));

  SparkMasterIdentityPublicKey? sparkMasterIdentityPublicKey;
  if (masterKey != null) {
    sparkMasterIdentityPublicKey = SetSparkMasterIdentityPublicKey(masterKey);
  } else if (clearMasterKey) {
    sparkMasterIdentityPublicKey = UnsetSparkMasterIdentityPublicKey();
  }

  await sdk.updateUserSettings(
    request: UpdateUserSettingsRequest(
      sparkPrivateModeEnabled: privateMode,
      sparkMasterIdentityPublicKey: sparkMasterIdentityPublicKey,
    ),
  );
  print('User settings updated');
}

// --- get-spark-status ---

Future<void> _handleGetSparkStatus(BreezSdk sdk, TokenIssuer tokenIssuer, List<String> args) async {
  final result = await getSparkStatus(request: GetSparkStatusRequest());
  printValue(result);
}

// ---------------------------------------------------------------------------
// read_payment_options — interactive fee/option selection
// ---------------------------------------------------------------------------

Future<SendPaymentOptions?> _readPaymentOptions(SendPaymentMethod paymentMethod) async {
  if (paymentMethod is BitcoinAddressSendPaymentMethod) {
    final feeQuote = paymentMethod.feeQuote;
    final fastFee = feeQuote.speedFast.userFeeSat + feeQuote.speedFast.l1BroadcastFeeSat;
    final mediumFee = feeQuote.speedMedium.userFeeSat + feeQuote.speedMedium.l1BroadcastFeeSat;
    final slowFee = feeQuote.speedSlow.userFeeSat + feeQuote.speedSlow.l1BroadcastFeeSat;
    print('Please choose payment fee:');
    print('1. Fast: $fastFee');
    print('2. Medium: $mediumFee');
    print('3. Slow: $slowFee');
    final line = await prompt('', defaultValue: '1');
    OnchainConfirmationSpeed speed;
    switch (line) {
      case '2':
        speed = OnchainConfirmationSpeed.medium;
      case '3':
        speed = OnchainConfirmationSpeed.slow;
      default:
        speed = OnchainConfirmationSpeed.fast;
    }
    return BitcoinAddressSendPaymentOptions(speed);
  }

  if (paymentMethod is Bolt11InvoiceSendPaymentMethod) {
    if (paymentMethod.sparkTransferFeeSats != null) {
      print('Choose payment option:');
      print('1. Spark transfer fee: ${paymentMethod.sparkTransferFeeSats} sats');
      print('2. Lightning fee: ${paymentMethod.lightningFeeSats} sats');
      final line = await prompt('', defaultValue: '1');
      if (line == '1') {
        return Bolt11InvoiceSendPaymentOptions(preferSpark: true, completionTimeoutSecs: 0);
      }
    }
    return Bolt11InvoiceSendPaymentOptions(preferSpark: false, completionTimeoutSecs: 0);
  }

  if (paymentMethod is SparkAddressSendPaymentMethod) {
    // HTLC options are only valid for Bitcoin payments, not token payments
    if (paymentMethod.tokenIdentifier != null) return null;

    final answer = await prompt('Do you want to create an HTLC transfer? (y/n)', defaultValue: 'n');
    if (answer.toLowerCase() != 'y') return null;

    var paymentHash = await prompt(
      'Please enter the HTLC payment hash (hex string) or leave empty to generate: ',
    );
    if (paymentHash.isEmpty) {
      final random = Random.secure();
      final preimageBytes = Uint8List(32);
      for (var i = 0; i < 32; i++) {
        preimageBytes[i] = random.nextInt(256);
      }
      final preimage = _bytesToHex(preimageBytes);
      paymentHash = _bytesToHex(sha256.convert(preimageBytes).bytes);
      print('Generated preimage: $preimage');
      print('Associated payment hash: $paymentHash');
    }

    final expiryStr = await prompt('Please enter the HTLC expiry duration in seconds: ');
    final expiryDurationSecs = BigInt.parse(expiryStr);

    return SparkAddressSendPaymentOptions(
      SparkHtlcOptions(paymentHash: paymentHash, expiryDurationSecs: expiryDurationSecs),
    );
  }

  // SparkInvoiceSendPaymentMethod, CrossChainAddressSendPaymentMethod
  return null;
}

// ---------------------------------------------------------------------------
// Cross-chain route selection
// ---------------------------------------------------------------------------

Future<CrossChainRoutePair?> _selectCrossChainRoute(BreezSdk sdk, CrossChainRouteFilter filter) async {
  final routes = await sdk.getCrossChainRoutes(filter: filter);
  if (routes.isEmpty) {
    print('No cross-chain routes available');
    return null;
  }

  if (routes.length == 1) {
    final route = routes.first;
    print(
      'Auto-selected route: ${route.asset} on ${route.chain}'
      '${_maybeTruncateAddress(route.contractAddress)} [${route.provider}]'
      '${_requestedAmountLabel(route)}',
    );
    return route;
  }

  print('Available cross-chain routes:');
  for (var i = 0; i < routes.length; i++) {
    final route = routes[i];
    print(
      '  ${i + 1}. ${route.asset} on ${route.chain}'
      '${_maybeTruncateAddress(route.contractAddress)} [${route.provider}]'
      '${_requestedAmountLabel(route)}',
    );
  }

  final line = await prompt('Select route: ');
  final choice = int.tryParse(line.trim());
  if (choice == null || choice < 1 || choice > routes.length) {
    print('Invalid selection');
    return null;
  }
  return routes[choice - 1];
}

String _requestedAmountLabel(CrossChainRoutePair route) {
  final requested = route.requestedAmount;
  if (requested == null) return '';
  return ', requests $requested base units';
}

String _maybeTruncateAddress(String? addr) {
  if (addr == null) return '';
  if (addr.length > 12) {
    return ' (${addr.substring(0, 6)}...${addr.substring(addr.length - 6)})';
  }
  return ' ($addr)';
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

String _serviceFeeDenomination(String? asset, int? decimals) {
  if (asset == null) return 'sats';
  if (decimals != null) return '$asset ($decimals decimals)';
  return asset;
}

String _bytesToHex(List<int> bytes) {
  final sb = StringBuffer();
  for (final b in bytes) {
    sb.write(b.toRadixString(16).padLeft(2, '0'));
  }
  return sb.toString();
}
