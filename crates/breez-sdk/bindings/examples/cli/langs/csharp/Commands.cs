using System.Numerics;
using System.Security.Cryptography;
using Breez.Sdk.Spark;

namespace BreezCli;

/// <summary>
/// Represents a single CLI command.
/// </summary>
public class CliCommand
{
    public required string Name { get; init; }
    public required string Description { get; init; }
    public required Func<BreezSdk, Func<string, string?> , string[], Task> Run { get; init; }
}

/// <summary>
/// All top-level command names (used for REPL completion).
/// </summary>
public static class CommandNames
{
    public static readonly string[] All =
    {
        "get-info",
        "get-payment",
        "fetch-lightning-send-status",
        "sync",
        "list-payments",
        "receive",
        "pay",
        "pay-batch",
        "lnurl-pay",
        "lnurl-withdraw",
        "lnurl-auth",
        "claim-htlc-payment",
        "fetch-htlc-payments",
        "claim-deposit",
        "fetch-claim-deposit-quote",
        "parse",
        "refund-deposit",
        "list-unclaimed-deposits",
        "buy-bitcoin",
        "check-lightning-address-available",
        "get-lightning-address",
        "register-lightning-address",
        "authorize-lightning-address-transfer",
        "claim-lightning-address-transfer",
        "delete-lightning-address",
        "list-fiat-currencies",
        "list-fiat-rates",
        "recommended-fees",
        "get-tokens-metadata",
        "fetch-conversion-limits",
        "get-user-settings",
        "set-user-settings",
        "pull-payment",
        "get-spark-status",
    };
}

/// <summary>
/// Builds and dispatches all CLI commands.
/// </summary>
public static class Commands
{
    /// <summary>
    /// Builds the command registry mapping command names to handlers.
    /// </summary>
    public static Dictionary<string, CliCommand> BuildRegistry()
    {
        return new Dictionary<string, CliCommand>
        {
            ["get-info"] = new()
            {
                Name = "get-info",
                Description = "Get balance information",
                Run = HandleGetInfo
            },
            ["get-payment"] = new()
            {
                Name = "get-payment",
                Description = "Get the payment with the given ID",
                Run = HandleGetPayment
            },
            ["fetch-lightning-send-status"] = new()
            {
                Name = "fetch-lightning-send-status",
                Description = "Fetch the status of this wallet's Lightning payment of a Bolt11 invoice from the operators",
                Run = HandleFetchLightningSendStatus
            },
            ["sync"] = new()
            {
                Name = "sync",
                Description = "Sync wallet state",
                Run = HandleSync
            },
            ["list-payments"] = new()
            {
                Name = "list-payments",
                Description = "List payments",
                Run = HandleListPayments
            },
            ["receive"] = new()
            {
                Name = "receive",
                Description = "Receive a payment",
                Run = HandleReceive
            },
            ["pay"] = new()
            {
                Name = "pay",
                Description = "Pay the given payment request",
                Run = HandlePay
            },
            ["pay-batch"] = new()
            {
                Name = "pay-batch",
                Description = "Pay several recipients with one token transaction",
                Run = HandlePayBatch
            },
            ["pull-payment"] = new()
            {
                Name = "pull-payment",
                Description = "Pull a payment from a wallet that granted this wallet an allowance",
                Run = HandlePullPayment
            },
            ["lnurl-pay"] = new()
            {
                Name = "lnurl-pay",
                Description = "Pay using LNURL",
                Run = HandleLnurlPay
            },
            ["lnurl-withdraw"] = new()
            {
                Name = "lnurl-withdraw",
                Description = "Withdraw using LNURL",
                Run = HandleLnurlWithdraw
            },
            ["lnurl-auth"] = new()
            {
                Name = "lnurl-auth",
                Description = "Authenticate using LNURL",
                Run = HandleLnurlAuth
            },
            ["claim-htlc-payment"] = new()
            {
                Name = "claim-htlc-payment",
                Description = "Claim an HTLC payment",
                Run = HandleClaimHtlcPayment
            },
            ["fetch-htlc-payments"] = new()
            {
                Name = "fetch-htlc-payments",
                Description = "Fetch the HTLC payments locked to a payment hash from the operators",
                Run = HandleFetchHtlcPayments
            },
            ["claim-deposit"] = new()
            {
                Name = "claim-deposit",
                Description = "Claim an on-chain deposit",
                Run = HandleClaimDeposit
            },
            ["fetch-claim-deposit-quote"] = new()
            {
                Name = "fetch-claim-deposit-quote",
                Description = "Quote both ways of claiming a deposit",
                Run = HandleFetchClaimDepositQuote
            },
            ["parse"] = new()
            {
                Name = "parse",
                Description = "Parse an input (invoice, address, LNURL)",
                Run = HandleParse
            },
            ["refund-deposit"] = new()
            {
                Name = "refund-deposit",
                Description = "Refund an on-chain deposit",
                Run = HandleRefundDeposit
            },
            ["list-unclaimed-deposits"] = new()
            {
                Name = "list-unclaimed-deposits",
                Description = "List unclaimed on-chain deposits",
                Run = HandleListUnclaimedDeposits
            },
            ["buy-bitcoin"] = new()
            {
                Name = "buy-bitcoin",
                Description = "Buy Bitcoin using an external provider",
                Run = HandleBuyBitcoin
            },
            ["check-lightning-address-available"] = new()
            {
                Name = "check-lightning-address-available",
                Description = "Check if a lightning address username is available",
                Run = HandleCheckLightningAddress
            },
            ["get-lightning-address"] = new()
            {
                Name = "get-lightning-address",
                Description = "Get registered lightning address",
                Run = HandleGetLightningAddress
            },
            ["register-lightning-address"] = new()
            {
                Name = "register-lightning-address",
                Description = "Register a lightning address",
                Run = HandleRegisterLightningAddress
            },
            ["authorize-lightning-address-transfer"] = new()
            {
                Name = "authorize-lightning-address-transfer",
                Description = "Authorize transferring your lightning address to another user",
                Run = HandleAuthorizeLightningAddressTransfer
            },
            ["claim-lightning-address-transfer"] = new()
            {
                Name = "claim-lightning-address-transfer",
                Description = "Claim a lightning address transfer authorized by the current owner",
                Run = HandleClaimLightningAddressTransfer
            },
            ["delete-lightning-address"] = new()
            {
                Name = "delete-lightning-address",
                Description = "Delete lightning address",
                Run = HandleDeleteLightningAddress
            },
            ["list-fiat-currencies"] = new()
            {
                Name = "list-fiat-currencies",
                Description = "List fiat currencies",
                Run = HandleListFiatCurrencies
            },
            ["list-fiat-rates"] = new()
            {
                Name = "list-fiat-rates",
                Description = "List available fiat rates",
                Run = HandleListFiatRates
            },
            ["recommended-fees"] = new()
            {
                Name = "recommended-fees",
                Description = "Get recommended BTC fees",
                Run = HandleRecommendedFees
            },
            ["get-tokens-metadata"] = new()
            {
                Name = "get-tokens-metadata",
                Description = "Get metadata for token(s)",
                Run = HandleGetTokensMetadata
            },
            ["fetch-conversion-limits"] = new()
            {
                Name = "fetch-conversion-limits",
                Description = "Fetch conversion limits for a token",
                Run = HandleFetchConversionLimits
            },
            ["get-user-settings"] = new()
            {
                Name = "get-user-settings",
                Description = "Get user settings",
                Run = HandleGetUserSettings
            },
            ["set-user-settings"] = new()
            {
                Name = "set-user-settings",
                Description = "Update user settings",
                Run = HandleSetUserSettings
            },
            ["get-spark-status"] = new()
            {
                Name = "get-spark-status",
                Description = "Get Spark network service status",
                Run = HandleGetSparkStatus
            },
        };
    }

    /// <summary>
    /// Prints all available commands.
    /// </summary>
    public static void PrintHelp(Dictionary<string, CliCommand> registry)
    {
        Console.WriteLine();
        Console.WriteLine("Available commands:");
        var names = registry.Keys.OrderBy(k => k).ToList();
        foreach (var name in names)
        {
            Console.WriteLine($"  {name,-40} {registry[name].Description}");
        }
        Console.WriteLine($"  {"advanced <subcommand>",-40} Expert-only commands (use 'advanced help' for details)");
        Console.WriteLine($"  {"bridging <subcommand>",-40} Bridging commands (use 'bridging help' for details)");
        Console.WriteLine($"  {"issuer <subcommand>",-40} Token issuer commands (use 'issuer help' for details)");
        Console.WriteLine($"  {"contacts <subcommand>",-40} Contact commands (use 'contacts help' for details)");
        Console.WriteLine($"  {"webhooks <subcommand>",-40} Webhook commands (use 'webhooks help' for details)");
        Console.WriteLine($"  {"stable-balance <subcommand>",-40} Stable balance commands (use 'stable-balance help' for details)");
        Console.WriteLine($"  {"token-allowances <subcommand>",-40} Token allowance commands (use 'token-allowances help' for details)");
        Console.WriteLine($"  {"exit / quit",-40} Exit the CLI");
        Console.WriteLine($"  {"help",-40} Show this help message");
        Console.WriteLine();
    }

    // -----------------------------------------------------------------------
    // Argument parsing helpers
    // -----------------------------------------------------------------------

    private static string? GetFlag(string[] args, params string[] names)
    {
        for (int i = 0; i < args.Length - 1; i++)
        {
            if (names.Contains(args[i]))
            {
                return args[i + 1];
            }
        }
        return null;
    }

    private static bool HasFlag(string[] args, params string[] names)
    {
        return args.Any(a => names.Contains(a));
    }

    private static string[] GetAllFlags(string[] args, params string[] names)
    {
        var values = new List<string>();
        for (int i = 0; i < args.Length - 1; i++)
        {
            if (names.Contains(args[i]))
            {
                values.Add(args[i + 1]);
            }
        }
        return values.ToArray();
    }

    /// <summary>
    /// Known boolean flags that do NOT take a value argument.
    /// </summary>
    private static readonly HashSet<string> BooleanFlags = new()
    {
        "--fees-included", "--from-bitcoin", "--hodl", "-f", "--freezable",
        "--new-address", "--clear-master-key", "--cross-chain-fees-included",
        "--cross-chain-to-bitcoin"
    };

    private static string[] GetPositionalArgs(string[] args)
    {
        var positional = new List<string>();
        for (int i = 0; i < args.Length; i++)
        {
            if (args[i].StartsWith('-'))
            {
                if (BooleanFlags.Contains(args[i]))
                {
                    continue; // boolean flag, no value to skip
                }
                // Value flag: skip the next argument
                if (i + 1 < args.Length)
                {
                    i++;
                }
                continue;
            }
            positional.Add(args[i]);
        }
        return positional.ToArray();
    }

    private static ulong? ParseOptionalUlong(string? value)
    {
        if (value == null) return null;
        return ulong.Parse(value);
    }

    private static uint? ParseOptionalUint(string? value)
    {
        if (value == null) return null;
        return uint.Parse(value);
    }

    private static BigInteger? ParseOptionalBigInt(string? value)
    {
        if (value == null) return null;
        return BigInteger.Parse(value);
    }

    // -----------------------------------------------------------------------
    // Command handlers
    // -----------------------------------------------------------------------

    // --- get-info ---

    private static async Task HandleGetInfo(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        bool? ensureSynced = null;
        var syncFlag = GetFlag(args, "-e", "--ensure-synced");
        if (syncFlag != null)
        {
            ensureSynced = syncFlag.ToLower() == "true";
        }

        var result = await sdk.GetInfo(request: new GetInfoRequest(ensureSynced: ensureSynced));
        Serialization.PrintValue(result);
    }

    // --- get-payment ---

    private static async Task HandleGetPayment(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: get-payment <payment_id>");
            return;
        }

        var result = await sdk.GetPayment(request: new GetPaymentRequest(paymentId: args[0]));
        Serialization.PrintValue(result);
    }

    // --- fetch-lightning-send-status ---

    private static async Task HandleFetchLightningSendStatus(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: fetch-lightning-send-status <invoice>");
            return;
        }

        var result = await sdk.FetchLightningSendStatus(
            request: new FetchLightningSendStatusRequest(invoice: args[0])
        );
        Serialization.PrintValue(result);
    }

    // --- sync ---

    private static async Task HandleSync(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.SyncWallet(request: new SyncWalletRequest());
        Serialization.PrintValue(result);
    }

    // --- list-payments ---

    private static async Task HandleListPayments(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var limitStr = GetFlag(args, "-l", "--limit") ?? "10";
        var offsetStr = GetFlag(args, "-o", "--offset") ?? "0";
        var typeFilterStr = GetFlag(args, "-t", "--type-filter");
        var statusFilterStr = GetFlag(args, "-s", "--status-filter");
        var assetFilterStr = GetFlag(args, "-a", "--asset-filter");
        var htlcStatusStr = GetFlag(args, "--spark-htlc-status-filter");
        var txHash = GetFlag(args, "--tx-hash");
        var txTypeStr = GetFlag(args, "--tx-type");
        var fromTimestampStr = GetFlag(args, "--from-timestamp");
        var toTimestampStr = GetFlag(args, "--to-timestamp");
        var sortAscStr = GetFlag(args, "--sort-ascending");

        var limit = uint.Parse(limitStr);
        var offset = uint.Parse(offsetStr);

        // Parse type filter
        PaymentType[]? typeFilter = null;
        if (typeFilterStr != null)
        {
            typeFilter = typeFilterStr.Split(',')
                .Select(s => Enum.Parse<PaymentType>(s.Trim(), ignoreCase: true))
                .ToArray();
        }

        // Parse status filter
        PaymentStatus[]? statusFilter = null;
        if (statusFilterStr != null)
        {
            statusFilter = statusFilterStr.Split(',')
                .Select(s => Enum.Parse<PaymentStatus>(s.Trim(), ignoreCase: true))
                .ToArray();
        }

        // Parse asset filter
        AssetFilter? assetFilter = null;
        if (assetFilterStr != null)
        {
            if (assetFilterStr.ToLower() == "bitcoin")
            {
                assetFilter = new AssetFilter.Bitcoin();
            }
            else
            {
                assetFilter = new AssetFilter.Token(tokenIdentifier: assetFilterStr);
            }
        }

        // Payment details filters
        var paymentDetailsFilterList = new List<PaymentDetailsFilter>();
        if (htlcStatusStr != null || txHash != null || txTypeStr != null)
        {

            if (htlcStatusStr != null)
            {
                var statuses = htlcStatusStr.Split(',')
                    .Select(s => Enum.Parse<SparkHtlcStatus>(s.Trim(), ignoreCase: true))
                    .ToArray();
                paymentDetailsFilterList.Add(new PaymentDetailsFilter.Spark(
                    htlcStatus: statuses,
                    conversionRefundNeeded: null
                ));
            }

            if (txHash != null)
            {
                paymentDetailsFilterList.Add(new PaymentDetailsFilter.Token(
                    conversionRefundNeeded: null,
                    txType: null,
                    txHash: txHash
                ));
            }

            if (txTypeStr != null)
            {
                var txType = Enum.Parse<TokenTransactionType>(txTypeStr, ignoreCase: true);
                paymentDetailsFilterList.Add(new PaymentDetailsFilter.Token(
                    conversionRefundNeeded: null,
                    txType: txType,
                    txHash: null
                ));
            }
        }

        bool? sortAscending = sortAscStr != null ? sortAscStr.ToLower() == "true" : null;

        var result = await sdk.ListPayments(request: new ListPaymentsRequest(
            limit: limit,
            offset: offset,
            typeFilter: typeFilter,
            statusFilter: statusFilter,
            assetFilter: assetFilter,
            paymentDetailsFilter: paymentDetailsFilterList.Count > 0 ? paymentDetailsFilterList.ToArray() : null,
            fromTimestamp: ParseOptionalUlong(fromTimestampStr),
            toTimestamp: ParseOptionalUlong(toTimestampStr),
            sortAscending: sortAscending
        ));
        Serialization.PrintValue(result);
    }

    // --- receive ---

    private static async Task HandleReceive(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var method = GetFlag(args, "-m", "--method");
        var description = GetFlag(args, "-d", "--description");
        var amountStr = GetFlag(args, "-a", "--amount");
        var tokenIdentifier = GetFlag(args, "-t", "--token-identifier");
        var expirySecsStr = GetFlag(args, "-e", "--expiry-secs");
        var senderPubKey = GetFlag(args, "-s", "--sender-public-key");
        var hodl = HasFlag(args, "--hodl");
        var preimage = GetFlag(args, "--preimage");
        var descriptionHash = GetFlag(args, "--description-hash");
        var newAddress = HasFlag(args, "--new-address");
        var feesIncluded = HasFlag(args, "--fees-included");
        var crossChainMaxSlippageStr = GetFlag(args, "--cross-chain-max-slippage-bps");
        var crossChainFeesIncluded = HasFlag(args, "--cross-chain-fees-included");
        var crossChainTargetOverpayStr = GetFlag(args, "--cross-chain-target-overpay-bps");
        var crossChainToBitcoin = HasFlag(args, "--cross-chain-to-bitcoin");
        var crossChainRefundAddress = GetFlag(args, "--cross-chain-refund-address");

        if (method == null)
        {
            Console.WriteLine("Usage: receive -m <method> [options]");
            Console.WriteLine("Methods: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain");
            return;
        }

        ReceivePaymentMethod paymentMethod;

        switch (method.ToLower())
        {
            case "sparkaddress":
                paymentMethod = new ReceivePaymentMethod.SparkAddress();
                break;

            case "sparkinvoice":
                BigInteger? amount = ParseOptionalBigInt(amountStr);
                ulong? expiryTime = null;
                if (expirySecsStr != null)
                {
                    var secs = uint.Parse(expirySecsStr);
                    expiryTime = (ulong)DateTimeOffset.UtcNow.ToUnixTimeSeconds() + secs;
                }
                paymentMethod = new ReceivePaymentMethod.SparkInvoice(
                    amount: amount,
                    tokenIdentifier: tokenIdentifier,
                    expiryTime: expiryTime,
                    description: description,
                    senderPublicKey: senderPubKey
                );
                break;

            case "bitcoin":
                paymentMethod = new ReceivePaymentMethod.BitcoinAddress(newAddress: newAddress);
                break;

            case "bolt11":
                if (hodl && preimage != null)
                {
                    Console.Error.WriteLine("--hodl and --preimage cannot be used together");
                    return;
                }
                if (description != null && descriptionHash != null)
                {
                    Console.Error.WriteLine("--description and --description-hash cannot be used together");
                    return;
                }

                ulong? amountSats = null;
                if (amountStr != null)
                {
                    amountSats = ulong.Parse(amountStr);
                }

                string? paymentHash = null;
                if (hodl)
                {
                    var preimageBytes = new byte[32];
                    RandomNumberGenerator.Fill(preimageBytes);
                    var hodlPreimage = Convert.ToHexString(preimageBytes).ToLowerInvariant();
                    paymentHash = ComputeSha256Hex(preimageBytes);

                    Console.WriteLine($"HODL invoice preimage: {hodlPreimage}");
                    Console.WriteLine($"Payment hash: {paymentHash}");
                    Console.WriteLine("Save the preimage! Use `claim-htlc-payment` with it to settle.");
                }

                Bolt11InvoiceDescription invoiceDescription = descriptionHash != null
                    ? new Bolt11InvoiceDescription.Hash(hash: descriptionHash)
                    : new Bolt11InvoiceDescription.Memo(memo: description ?? "");

                paymentMethod = new ReceivePaymentMethod.Bolt11Invoice(
                    description: invoiceDescription,
                    amountSats: amountSats,
                    expirySecs: ParseOptionalUint(expirySecsStr),
                    paymentHash: paymentHash,
                    receiverIdentityPublicKey: null,
                    preimage: preimage,
                    feePolicy: feesIncluded ? FeePolicy.FeesIncluded : null
                );
                break;

            case "crosschain":
                if (amountStr == null)
                {
                    Console.Error.WriteLine("--amount is required for cross-chain receive");
                    return;
                }
                var crossChainAmount = BigInteger.Parse(amountStr);
                var filter = new CrossChainRouteFilter.Receive(contractAddress: null, deliveryMethod: null);
                var route = await SelectCrossChainRoute(sdk, readline, filter);
                if (route == null) return;
                CrossChainFeeMode? feeMode = crossChainFeesIncluded
                    ? CrossChainFeeMode.FeesIncluded
                    : null;
                SparkAsset? destination = crossChainToBitcoin
                    ? new SparkAsset.Bitcoin()
                    : tokenIdentifier != null
                        ? new SparkAsset.Token(tokenIdentifier: tokenIdentifier)
                        : null;
                paymentMethod = new ReceivePaymentMethod.CrossChain(
                    route: route,
                    amount: crossChainAmount,
                    destination: destination,
                    feeMode: feeMode,
                    maxSlippageBps: ParseOptionalUint(crossChainMaxSlippageStr),
                    targetOverpayBps: ParseOptionalUint(crossChainTargetOverpayStr),
                    refundAddress: crossChainRefundAddress
                );
                break;

            default:
                Console.WriteLine($"Invalid payment method: {method}");
                Console.WriteLine("Available methods: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain");
                return;
        }

        var result = await sdk.ReceivePayment(request: new ReceivePaymentRequest(paymentMethod: paymentMethod));

        if (result.fee is ReceiveFee.Fixed fixedFee && fixedFee.amount > 0)
        {
            Console.WriteLine($"Prepared payment requires fee of {fixedFee.amount} sats/token base units");
        }
        else if (result.fee is ReceiveFee.Rate rateFee)
        {
            Console.WriteLine($"Prepared payment requires fee of {rateFee.bps} bps of the amount sent plus {rateFee.fixedSats} sats");
        }

        Serialization.PrintValue(result);
    }

    // --- pay ---

    private static async Task HandlePay(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var paymentRequestStr = GetFlag(args, "-r", "--payment-request");
        var amountStr = GetFlag(args, "-a", "--amount");
        var tokenIdentifier = GetFlag(args, "-t", "--token-identifier");
        var idempotencyKey = GetFlag(args, "-i", "--idempotency-key");
        var fromBitcoin = HasFlag(args, "--from-bitcoin");
        var fromTokenId = GetFlag(args, "--from-token");
        var maxSlippageStr = GetFlag(args, "-s", "--convert-max-slippage-bps");
        var crossChainMaxSlippageStr = GetFlag(args, "--cross-chain-max-slippage-bps");
        var feesIncluded = HasFlag(args, "--fees-included");

        if (paymentRequestStr == null)
        {
            Console.WriteLine("Usage: pay -r <payment_request> [-a <amount>] [-t <token_identifier>]");
            return;
        }

        // Build conversion options
        ConversionOptions? conversionOptions = null;
        if (fromBitcoin)
        {
            conversionOptions = new ConversionOptions(
                conversionType: new ConversionType.FromBitcoin(),
                maxSlippageBps: ParseOptionalUint(maxSlippageStr),
                completionTimeoutSecs: null
            );
        }
        else if (fromTokenId != null)
        {
            conversionOptions = new ConversionOptions(
                conversionType: new ConversionType.ToBitcoin(fromTokenIdentifier: fromTokenId),
                maxSlippageBps: ParseOptionalUint(maxSlippageStr),
                completionTimeoutSecs: null
            );
        }

        FeePolicy? feePolicy = feesIncluded ? FeePolicy.FeesIncluded : null;

        PaymentRequest paymentRequest;
        var parsed = await sdk.Parse(paymentRequestStr);
        if (parsed is InputType.CrossChainAddress crossChainAddr)
        {
            var address = crossChainAddr.v1.address;
            var route = await SelectCrossChainRoute(sdk, readline, new CrossChainRouteFilter.Send(addressDetails: crossChainAddr.v1, deliveryMethod: null));
            if (route == null) return;
            paymentRequest = new PaymentRequest.CrossChain(
                address: address,
                route: route,
                maxSlippageBps: ParseOptionalUint(crossChainMaxSlippageStr),
                targetOverpayBps: null
            );
        }
        else
        {
            paymentRequest = new PaymentRequest.Input(input: paymentRequestStr);
        }

        var prepareResponse = await sdk.PrepareSendPayment(request: new PrepareSendPaymentRequest(
            paymentRequest: paymentRequest,
            amount: ParseOptionalUlong(amountStr),
            tokenIdentifier: tokenIdentifier,
            conversionOptions: conversionOptions,
            feePolicy: feePolicy
        ));

        // Show conversion estimate if present
        if (prepareResponse.conversionEstimate != null)
        {
            var est = prepareResponse.conversionEstimate;
            Console.WriteLine($"Estimated conversion of {est.amountIn} → {est.amountOut} with a {est.fee} fee");
            var line = readline("Do you want to continue (y/n) [y]: ");
            if (line != null && line.Trim().ToLower() != "" && line.Trim().ToLower() != "y")
            {
                Console.WriteLine("Payment cancelled");
                return;
            }
        }

        // Show cross-chain quote details before confirming
        if (prepareResponse.paymentMethod is SendPaymentMethod.CrossChainAddress ccMethod)
        {
            var serviceFeeDenom = ServiceFeeDenomination(ccMethod.serviceFeeAsset, ccMethod.serviceFeeAssetDecimals);
            var denomination = tokenIdentifier != null || prepareResponse.tokenIdentifier != null ? "token base units" : "sats";
            Console.WriteLine(
                $"Cross-chain send: {ccMethod.amountIn} {denomination} " +
                $"(~{ccMethod.assetAmountIn} {ccMethod.route.asset}) " +
                $"→ ~{ccMethod.estimatedOut} {ccMethod.route.asset} " +
                $"on {ccMethod.route.chain} to {ccMethod.recipientAddress}");
            Console.WriteLine($"Fee (total, in {ccMethod.route.asset}): {ccMethod.feeAmount}");
            Console.WriteLine($"Service fee: {ccMethod.serviceFeeAmount} {serviceFeeDenom}");
            Console.WriteLine($"Source transfer fee: {ccMethod.sourceTransferFeeSats} sats");
            var line = readline("Do you want to continue (y/n) [y]: ");
            if (line != null && line.Trim().ToLower() != "" && line.Trim().ToLower() != "y")
            {
                Console.WriteLine("Payment cancelled");
                return;
            }
        }

        // Read payment options
        var paymentOptions = ReadPaymentOptions(prepareResponse.paymentMethod, readline);

        var result = await sdk.SendPayment(request: new SendPaymentRequest(
            prepareResponse: prepareResponse,
            options: paymentOptions,
            idempotencyKey: idempotencyKey
        ));

        Serialization.PrintValue(result);
    }

    // --- pay-batch ---

    private static async Task HandlePayBatch(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var recipientStrs = GetAllFlags(args, "-r", "--recipient");
        if (recipientStrs.Length == 0)
        {
            Console.WriteLine("Usage: pay-batch -r <recipient> [-r <recipient> ...]");
            Console.WriteLine("  recipient format: payment_request[:amount[:token_identifier]]");
            return;
        }

        var recipients = new List<BatchRecipient>();
        foreach (var s in recipientStrs)
        {
            var parts = s.Split(':', 4);
            var paymentRequest = parts[0];
            if (string.IsNullOrEmpty(paymentRequest))
            {
                Console.Error.WriteLine($"Missing payment request in '{s}'");
                return;
            }

            BigInteger? amount = null;
            if (parts.Length > 1 && !string.IsNullOrEmpty(parts[1]))
            {
                if (!BigInteger.TryParse(parts[1], out var parsed))
                {
                    Console.Error.WriteLine($"Invalid amount '{parts[1]}': must be a valid number");
                    return;
                }
                amount = parsed;
            }

            string? tokenIdentifier = null;
            if (parts.Length > 2 && !string.IsNullOrEmpty(parts[2]))
            {
                tokenIdentifier = parts[2];
            }

            if (parts.Length > 3)
            {
                Console.Error.WriteLine($"Invalid recipient '{s}'. Expected 'payment_request[:amount[:token_identifier]]'");
                return;
            }

            recipients.Add(new BatchRecipient(
                paymentRequest: paymentRequest,
                amount: amount,
                tokenIdentifier: tokenIdentifier
            ));
        }

        var prepareResponse = await sdk.PrepareSendBatch(
            request: new PrepareSendBatchRequest(recipients: recipients.ToArray())
        );

        foreach (var total in prepareResponse.totals)
        {
            var asset = total.tokenIdentifier ?? "sats";
            Console.WriteLine($"Sending {total.amount} base units of {asset}");
        }

        var line = readline("Do you want to continue (y/n) [y]: ");
        if (line != null && line.Trim().ToLower() != "" && line.Trim().ToLower() != "y")
        {
            Console.WriteLine("Payment cancelled");
            return;
        }

        var response = await sdk.SendBatch(
            request: new SendBatchRequest(prepareResponse: prepareResponse)
        );

        Serialization.PrintValue(response.payments);
    }

    // --- pull-payment ---

    private static async Task HandlePullPayment(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var receiverStrs = GetAllFlags(args, "-r", "--receiver");
        var positional = GetPositionalArgs(args);

        if (positional.Length < 2 || receiverStrs.Length == 0)
        {
            Console.WriteLine("Usage: pull-payment <payer_address> <token_identifier> -r <receiver> [-r <receiver> ...]");
            Console.WriteLine("  receiver format: amount (this wallet) or address:amount");
            return;
        }

        var payerAddress = positional[0];
        var tokenIdentifier = positional[1];

        var receivers = new List<PullReceiver>();
        foreach (var s in receiverStrs)
        {
            var colonIdx = s.LastIndexOf(':');
            string? receiverAddress = null;
            string amountStr;
            if (colonIdx >= 0)
            {
                receiverAddress = s[..colonIdx];
                amountStr = s[(colonIdx + 1)..];
            }
            else
            {
                amountStr = s;
            }

            if (!BigInteger.TryParse(amountStr, out var amount))
            {
                Console.Error.WriteLine($"Invalid amount in receiver '{s}'");
                return;
            }

            receivers.Add(new PullReceiver(
                amount: amount,
                receiverAddress: receiverAddress
            ));
        }

        var prepareResponse = await sdk.PreparePullPayment(
            request: new PreparePullPaymentRequest(
                payerAddress: payerAddress,
                tokenIdentifier: tokenIdentifier,
                receivers: receivers.ToArray()
            )
        );

        Console.WriteLine($"Pulling {prepareResponse.amount} base units of {prepareResponse.tokenIdentifier} from {prepareResponse.payerAddress}");
        foreach (var receiver in prepareResponse.receivers)
        {
            Console.WriteLine($"  {receiver.amount} to {receiver.receiverAddress ?? ""}");
        }

        var line = readline("Do you want to continue (y/n) [y]: ");
        if (line != null && line.Trim().ToLower() != "" && line.Trim().ToLower() != "y")
        {
            Console.WriteLine("Pull cancelled");
            return;
        }

        var retryInterval = TimeSpan.FromSeconds(5);
        var retryWindow = TimeSpan.FromMinutes(10);
        var deadline = DateTimeOffset.FromUnixTimeSeconds((long)prepareResponse.expiryTime).Add(retryWindow);

        while (true)
        {
            try
            {
                var response = await sdk.PullPayment(
                    request: new PullPaymentRequest(prepareResponse: prepareResponse)
                );

                if (response.status == PaymentStatus.Pending && DateTimeOffset.UtcNow < deadline)
                {
                    Console.WriteLine($"The pull {response.txHash} is pending, checking again in {(int)retryInterval.TotalSeconds}s");
                    await Task.Delay(retryInterval);
                    continue;
                }

                Serialization.PrintValue(response);
                return;
            }
            catch (SdkException ex) when (
                (ex is SdkException.NetworkException || ex is SdkException.SparkException)
                && DateTimeOffset.UtcNow < deadline)
            {
                Console.WriteLine($"Sending the pull failed ({ex.Message}), trying again in {(int)retryInterval.TotalSeconds}s");
                await Task.Delay(retryInterval);
            }
        }
    }

    // --- lnurl-pay ---

    private static async Task HandleLnurlPay(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var comment = GetFlag(args, "-c", "--comment");
        var validateStr = GetFlag(args, "-v", "--validate");
        var idempotencyKey = GetFlag(args, "-i", "--idempotency-key");
        var tokenIdentifier = GetFlag(args, "-t", "--token-identifier");
        var fromTokenId = GetFlag(args, "--from-token");
        var maxSlippageStr = GetFlag(args, "-s", "--convert-max-slippage-bps");
        var feesIncluded = HasFlag(args, "--fees-included");

        var positional = GetPositionalArgs(args);
        if (positional.Length < 1)
        {
            Console.WriteLine("Usage: lnurl-pay <lnurl> [options]");
            return;
        }
        var lnurl = positional[0];

        // Build conversion options
        ConversionOptions? conversionOptions = null;
        if (fromTokenId != null)
        {
            conversionOptions = new ConversionOptions(
                conversionType: new ConversionType.ToBitcoin(fromTokenIdentifier: fromTokenId),
                maxSlippageBps: ParseOptionalUint(maxSlippageStr),
                completionTimeoutSecs: null
            );
        }

        FeePolicy? feePolicy = feesIncluded ? FeePolicy.FeesIncluded : null;

        var input = await sdk.Parse(lnurl);

        LnurlPayRequestDetails payRequest;
        if (input is InputType.LightningAddress la)
        {
            payRequest = la.v1.payRequest;
        }
        else if (input is InputType.LnurlPay lp)
        {
            payRequest = lp.v1;
        }
        else
        {
            Console.WriteLine("Error: input is not an LNURL-pay or lightning address");
            return;
        }

        var minSendable = (payRequest.minSendable + 999) / 1000; // div_ceil(1000)
        var maxSendable = payRequest.maxSendable / 1000;
        var prompt = tokenIdentifier == null
            ? $"Amount to pay (min {minSendable} sat, max {maxSendable} sat): "
            : $"Amount to pay (min {minSendable} sat, max {maxSendable} sat) in token base units: ";
        var amountLine = readline(prompt);
        if (amountLine == null) return;
        var amountSats = ulong.Parse(amountLine.Trim());

        bool? validateSuccessUrl = validateStr != null ? validateStr.ToLower() == "true" : null;

        var prepareResponse = await sdk.PrepareLnurlPay(request: new PrepareLnurlPayRequest(
            amount: amountSats,
            payRequest: payRequest,
            comment: comment,
            validateSuccessActionUrl: validateSuccessUrl,
            tokenIdentifier: tokenIdentifier,
            conversionOptions: conversionOptions,
            feePolicy: feePolicy
        ));

        // Show conversion estimate if present
        if (prepareResponse.conversionEstimate != null)
        {
            var est = prepareResponse.conversionEstimate;
            Console.WriteLine($"Estimated conversion of {est.amountIn} token base units → {est.amountOut} sats with a {est.fee} token base units fee");
            var line = readline("Do you want to continue (y/n) [y]: ");
            if (line != null && line.Trim().ToLower() != "" && line.Trim().ToLower() != "y")
            {
                Console.WriteLine("Payment cancelled");
                return;
            }
        }

        Console.WriteLine($"Prepared payment: fees = {prepareResponse.feeSats} sats");
        var confirmLine = readline("Do you want to continue (y/n) [y]: ");
        if (confirmLine != null && confirmLine.Trim().ToLower() != "" && confirmLine.Trim().ToLower() != "y")
        {
            return;
        }

        var result = await sdk.LnurlPay(new LnurlPayRequest(
            prepareResponse: prepareResponse,
            idempotencyKey: idempotencyKey
        ));

        Serialization.PrintValue(result);
    }

    // --- lnurl-withdraw ---

    private static async Task HandleLnurlWithdraw(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var timeoutStr = GetFlag(args, "-t", "--timeout");
        var positional = GetPositionalArgs(args);

        if (positional.Length < 1)
        {
            Console.WriteLine("Usage: lnurl-withdraw <lnurl> [--timeout N]");
            return;
        }

        var input = await sdk.Parse(positional[0]);

        if (input is not InputType.LnurlWithdraw lnurlWithdraw)
        {
            Console.WriteLine("Error: input is not an LNURL-withdraw");
            return;
        }

        var withdrawRequest = lnurlWithdraw.v1;
        var minWithdrawable = (withdrawRequest.minWithdrawable + 999) / 1000;
        var maxWithdrawable = withdrawRequest.maxWithdrawable / 1000;
        var prompt = $"Amount to withdraw (min {minWithdrawable} sat, max {maxWithdrawable} sat): ";
        var amountLine = readline(prompt);
        if (amountLine == null) return;
        var amountSats = ulong.Parse(amountLine.Trim());

        var result = await sdk.LnurlWithdraw(request: new LnurlWithdrawRequest(
            amountSats: amountSats,
            withdrawRequest: withdrawRequest,
            completionTimeoutSecs: ParseOptionalUint(timeoutStr)
        ));

        Serialization.PrintValue(result);
    }

    // --- lnurl-auth ---

    private static async Task HandleLnurlAuth(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: lnurl-auth <lnurl>");
            return;
        }

        var input = await sdk.Parse(args[0]);

        if (input is not InputType.LnurlAuth lnurlAuth)
        {
            Console.WriteLine("Error: input is not an LNURL-auth");
            return;
        }

        var authRequest = lnurlAuth.v1;
        var action = authRequest.action ?? "auth";
        var prompt = $"Authenticate with {authRequest.domain} (action: {action})? (y/n) [y]: ";
        var line = readline(prompt);
        if (line != null && line.Trim().ToLower() != "" && line.Trim().ToLower() != "y")
        {
            return;
        }

        var result = await sdk.LnurlAuth(authRequest);
        Serialization.PrintValue(result);
    }

    // --- claim-htlc-payment ---

    private static async Task HandleClaimHtlcPayment(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var positional = GetPositionalArgs(args);
        var transferId = GetFlag(args, "--transfer-id");
        var minAmountSats = ParseOptionalUlong(GetFlag(args, "--min-amount-sats"));
        if (minAmountSats == null && args.Any(arg => arg.StartsWith("--min-amount-sats")))
        {
            Console.WriteLine("Invalid minimum amount");
            return;
        }

        if (positional.Length < 1)
        {
            Console.WriteLine("Usage: claim-htlc-payment <preimage> [--transfer-id <id>] [--min-amount-sats <sats>]");
            return;
        }

        var result = await sdk.ClaimHtlcPayment(new ClaimHtlcPaymentRequest(
            preimage: positional[0],
            transferId: transferId,
            minAmountSats: minAmountSats
        ));
        Serialization.PrintValue(result.payment);
    }

    // --- fetch-htlc-payments ---

    private static async Task HandleFetchHtlcPayments(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: fetch-htlc-payments <payment_hash>");
            return;
        }

        var result = await sdk.FetchHtlcPayments(
            request: new FetchHtlcPaymentsRequest(paymentHash: args[0])
        );
        Serialization.PrintValue(result);
    }

    // --- claim-deposit ---

    private static async Task HandleClaimDeposit(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var feeSatStr = GetFlag(args, "--fee-sat");
        var satPerVbyteStr = GetFlag(args, "--sat-per-vbyte");
        var recFeeLeewayStr = GetFlag(args, "--recommended-fee-leeway");
        var proportionalPpmStr = GetFlag(args, "--proportional-ppm");
        var positional = GetPositionalArgs(args);

        if (positional.Length < 2)
        {
            Console.WriteLine("Usage: claim-deposit <txid> <vout> [--fee-sat N | --sat-per-vbyte N | --recommended-fee-leeway N] [--proportional-ppm N]");
            return;
        }

        var txid = positional[0];
        var vout = uint.Parse(positional[1]);
        var proportionalPpm = ParseOptionalUint(proportionalPpmStr);
        var feeSat = ParseOptionalUlong(feeSatStr);
        var satPerVbyte = ParseOptionalUlong(satPerVbyteStr);
        var recFeeLeeway = ParseOptionalUlong(recFeeLeewayStr);

        var maxFee = ClaimMaxFee(feeSat, satPerVbyte, recFeeLeeway, proportionalPpm);
        if (maxFee == CLAIM_MAX_FEE_ERROR) return;

        var result = await sdk.ClaimDeposit(new ClaimDepositRequest(
            txid: txid,
            vout: vout,
            maxFee: maxFee
        ));
        Serialization.PrintValue(result);
    }

    // --- fetch-claim-deposit-quote ---

    private static async Task HandleFetchClaimDepositQuote(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var positional = GetPositionalArgs(args);

        if (positional.Length < 2)
        {
            Console.WriteLine("Usage: fetch-claim-deposit-quote <txid> <vout>");
            return;
        }

        var txid = positional[0];
        var vout = uint.Parse(positional[1]);

        var result = await sdk.FetchClaimDepositQuote(request: new FetchClaimDepositQuoteRequest(
            txid: txid,
            vout: vout
        ));
        Serialization.PrintValue(result);
    }

    // --- parse ---

    private static async Task HandleParse(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: parse <input>");
            return;
        }

        var result = await sdk.Parse(args[0]);
        Serialization.PrintValue(result);
    }

    // --- refund-deposit ---

    private static async Task HandleRefundDeposit(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var feeSatStr = GetFlag(args, "--fee-sat");
        var satPerVbyteStr = GetFlag(args, "--sat-per-vbyte");
        var positional = GetPositionalArgs(args);

        if (positional.Length < 3)
        {
            Console.WriteLine("Usage: refund-deposit <txid> <vout> <destination_address> [--fee-sat N | --sat-per-vbyte N]");
            return;
        }

        var txid = positional[0];
        var vout = uint.Parse(positional[1]);
        var destAddr = positional[2];

        Fee fee;
        if (feeSatStr != null && satPerVbyteStr != null)
        {
            Console.WriteLine("Cannot specify both --fee-sat and --sat-per-vbyte");
            return;
        }
        else if (feeSatStr != null)
        {
            fee = new Fee.Fixed(amount: ulong.Parse(feeSatStr));
        }
        else if (satPerVbyteStr != null)
        {
            fee = new Fee.Rate(satPerVbyte: ulong.Parse(satPerVbyteStr));
        }
        else
        {
            Console.WriteLine("Must specify either --fee-sat or --sat-per-vbyte");
            return;
        }

        var result = await sdk.RefundDeposit(new RefundDepositRequest(
            txid: txid,
            vout: vout,
            destinationAddress: destAddr,
            fee: fee
        ));
        Serialization.PrintValue(result);
    }

    // --- list-unclaimed-deposits ---

    private static async Task HandleListUnclaimedDeposits(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.ListUnclaimedDeposits(new ListUnclaimedDepositsRequest());
        Serialization.PrintValue(result);
    }

    // --- buy-bitcoin ---

    private static async Task HandleBuyBitcoin(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var provider = GetFlag(args, "--provider") ?? "moonpay";
        var amountSatStr = GetFlag(args, "--amount-sat");
        var amountStr = GetFlag(args, "--amount");
        var feesIncluded = HasFlag(args, "--fees-included");
        var sourceAmountStr = GetFlag(args, "--source-amount");
        var sourceCurrency = GetFlag(args, "--source-currency");
        var redirectUrl = GetFlag(args, "--redirect-url");

        BuyBitcoinRequest request;
        switch (provider.ToLower())
        {
            case "cashapp":
            case "cash_app":
            case "cash-app":
                var cashAppAmount = ParseOptionalUlong(amountSatStr);
                if (cashAppAmount is null)
                {
                    Console.WriteLine("--amount-sat is required when --provider is cashapp");
                    return;
                }
                request = new BuyBitcoinRequest.CashApp(
                    amountSats: cashAppAmount.Value
                );
                break;
            case "mtpelerin":
            case "mt_pelerin":
            case "mt-pelerin":
                MtPelerinAmount mtPelerinAmount;
                if (amountSatStr != null)
                {
                    mtPelerinAmount = new MtPelerinAmount.Destination(amountSats: ulong.Parse(amountSatStr));
                }
                else if (sourceAmountStr != null && sourceCurrency != null)
                {
                    mtPelerinAmount = new MtPelerinAmount.Source(amount: ulong.Parse(sourceAmountStr), currency: sourceCurrency);
                }
                else
                {
                    Console.Error.WriteLine("--amount-sat or --source-amount is required when --provider is mtpelerin");
                    return;
                }
                request = new BuyBitcoinRequest.MtPelerin(amount: mtPelerinAmount);
                break;
            default:
                MoonpayDelivery? delivery = null;
                if (amountStr != null)
                {
                    var amount = BigInteger.Parse(amountStr);
                    CrossChainFeeMode? feeMode = feesIncluded
                        ? CrossChainFeeMode.FeesIncluded
                        : null;
                    delivery = new MoonpayDelivery.CrossChain(
                        amount: amount,
                        feeMode: feeMode
                    );
                }
                else if (amountSatStr != null)
                {
                    delivery = new MoonpayDelivery.Bitcoin(
                        amountSat: ParseOptionalUlong(amountSatStr)
                    );
                }
                request = new BuyBitcoinRequest.Moonpay(
                    delivery: delivery,
                    redirectUrl: redirectUrl
                );
                break;
        }

        var result = await sdk.BuyBitcoin(request);
        Console.WriteLine("Open this URL in a browser to complete the purchase:");
        Console.WriteLine(result.url);
        if (result.crossChainInfo is { } info)
        {
            Console.WriteLine("Conversion quote:");
            Serialization.PrintValue(info);
        }
    }

    // --- check-lightning-address-available ---

    private static async Task HandleCheckLightningAddress(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: check-lightning-address-available <username>");
            return;
        }

        var result = await sdk.CheckLightningAddressAvailable(
            new CheckLightningAddressRequest(username: args[0])
        );
        Serialization.PrintValue(result);
    }

    // --- get-lightning-address ---

    private static async Task HandleGetLightningAddress(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.GetLightningAddress();
        if (result == null)
        {
            Console.WriteLine("No lightning address registered");
        }
        else
        {
            Serialization.PrintValue(result);
        }
    }

    // --- register-lightning-address ---

    private static async Task HandleRegisterLightningAddress(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var positional = GetPositionalArgs(args);

        if (positional.Length < 1)
        {
            Console.WriteLine("Usage: register-lightning-address <username> [<description>]");
            return;
        }

        var description = positional.Length > 1 ? positional[1] : null;

        var result = await sdk.RegisterLightningAddress(new RegisterLightningAddressRequest(
            username: positional[0],
            description: description
        ));
        Serialization.PrintValue(result);
    }

    // --- authorize-lightning-address-transfer ---

    private static async Task HandleAuthorizeLightningAddressTransfer(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var positional = GetPositionalArgs(args);
        if (positional.Length < 1)
        {
            Console.WriteLine("Usage: authorize-lightning-address-transfer <transferee_pubkey>");
            return;
        }

        var result = await sdk.AuthorizeLightningAddressTransfer(new AuthorizeTransferRequest(
            transfereePubkey: positional[0]
        ));
        Serialization.PrintValue(result);
    }

    // --- claim-lightning-address-transfer ---

    private static async Task HandleClaimLightningAddressTransfer(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var fromPubkey = GetFlag(args, "--from-pubkey");
        var fromSignature = GetFlag(args, "--from-signature");
        var fromDomain = GetFlag(args, "--from-domain");
        var fromTimestampFlag = GetFlag(args, "--from-timestamp");
        var positional = GetPositionalArgs(args);

        if (positional.Length < 1 || fromPubkey == null || fromSignature == null
            || fromDomain == null || !ulong.TryParse(fromTimestampFlag, out var fromTimestamp))
        {
            Console.WriteLine("Usage: claim-lightning-address-transfer <username> [<description>] --from-pubkey <pk> --from-signature <sig> --from-domain <domain> --from-timestamp <secs>");
            return;
        }

        var result = await sdk.ClaimLightningAddressTransfer(new ClaimTransferRequest(
            authorization: new TransferAuthorization(
                username: positional[0],
                pubkey: fromPubkey,
                signature: fromSignature,
                domain: fromDomain,
                timestamp: fromTimestamp
            ),
            description: positional.Length > 1 ? positional[1] : null
        ));
        Serialization.PrintValue(result);
    }

    // --- delete-lightning-address ---

    private static async Task HandleDeleteLightningAddress(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        await sdk.DeleteLightningAddress();
        Console.WriteLine("Lightning address deleted");
    }

    // --- list-fiat-currencies ---

    private static async Task HandleListFiatCurrencies(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.ListFiatCurrencies();
        Serialization.PrintValue(result);
    }

    // --- list-fiat-rates ---

    private static async Task HandleListFiatRates(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.ListFiatRates();
        Serialization.PrintValue(result);
    }

    // --- recommended-fees ---

    private static async Task HandleRecommendedFees(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.RecommendedFees();
        Serialization.PrintValue(result);
    }

    // --- get-tokens-metadata ---

    private static async Task HandleGetTokensMetadata(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        if (args.Length < 1)
        {
            Console.WriteLine("Usage: get-tokens-metadata <token_id> [<token_id2> ...]");
            return;
        }

        var result = await sdk.GetTokensMetadata(new GetTokensMetadataRequest(
            tokenIdentifiers: args
        ));
        Serialization.PrintValue(result);
    }

    // --- fetch-conversion-limits ---

    private static async Task HandleFetchConversionLimits(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var fromBitcoin = HasFlag(args, "-f", "--from-bitcoin");
        var tokenId = GetFlag(args, "--token");

        // Also accept positional token identifier
        var positional = GetPositionalArgs(args);
        if (tokenId == null && positional.Length > 0)
        {
            tokenId = positional[0];
        }

        if (tokenId == null)
        {
            Console.WriteLine("Usage: fetch-conversion-limits <token_id> [--from-bitcoin]");
            return;
        }

        ConversionType convType;
        string? reqTokenId = null;
        if (fromBitcoin)
        {
            convType = new ConversionType.FromBitcoin();
            reqTokenId = tokenId;
        }
        else
        {
            convType = new ConversionType.ToBitcoin(fromTokenIdentifier: tokenId);
        }

        var result = await sdk.FetchConversionLimits(new FetchConversionLimitsRequest(
            conversionType: convType,
            tokenIdentifier: reqTokenId
        ));
        Serialization.PrintValue(result);
    }

    // --- get-user-settings ---

    private static async Task HandleGetUserSettings(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await sdk.GetUserSettings();
        Serialization.PrintValue(result);
    }

    // --- set-user-settings ---

    private static async Task HandleSetUserSettings(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var privateModeStr = GetFlag(args, "-p", "--private");
        bool? sparkPrivateMode = privateModeStr != null ? privateModeStr.ToLower() == "true" : null;
        var masterKey = GetFlag(args, "-m", "--master-key");
        var clearMasterKey = HasFlag(args, "--clear-master-key");

        if (masterKey != null && clearMasterKey)
        {
            Console.Error.WriteLine("Cannot specify both --master-key and --clear-master-key");
            return;
        }

        SparkMasterIdentityPublicKey? sparkMasterIdentityPublicKey = null;
        if (masterKey != null)
        {
            sparkMasterIdentityPublicKey = new SparkMasterIdentityPublicKey.Set(publicKey: masterKey);
        }
        else if (clearMasterKey)
        {
            sparkMasterIdentityPublicKey = new SparkMasterIdentityPublicKey.Unset();
        }

        await sdk.UpdateUserSettings(new UpdateUserSettingsRequest(
            sparkPrivateModeEnabled: sparkPrivateMode,
            stableBalanceActiveLabel: null,
            sparkMasterIdentityPublicKey: sparkMasterIdentityPublicKey
        ));
        Console.WriteLine("User settings updated");
    }

    // --- get-spark-status ---

    private static async Task HandleGetSparkStatus(BreezSdk sdk, Func<string, string?> readline, string[] args)
    {
        var result = await BreezSdkSparkMethods.GetSparkStatus(new GetSparkStatusRequest());
        Serialization.PrintValue(result);
    }

    // -----------------------------------------------------------------------
    // ReadPaymentOptions -- interactive fee/option selection
    // -----------------------------------------------------------------------

    public static SendPaymentOptions? ReadPaymentOptions(
        SendPaymentMethod paymentMethod,
        Func<string, string?> readline)
    {
        if (paymentMethod is SendPaymentMethod.BitcoinAddress btcMethod)
        {
            var feeQuote = btcMethod.feeQuote;
            var fastFee = feeQuote.speedFast.userFeeSat + feeQuote.speedFast.l1BroadcastFeeSat;
            var mediumFee = feeQuote.speedMedium.userFeeSat + feeQuote.speedMedium.l1BroadcastFeeSat;
            var slowFee = feeQuote.speedSlow.userFeeSat + feeQuote.speedSlow.l1BroadcastFeeSat;
            Console.WriteLine("Please choose payment fee:");
            Console.WriteLine($"1. Fast: {fastFee} sats");
            Console.WriteLine($"2. Medium: {mediumFee} sats");
            Console.WriteLine($"3. Slow: {slowFee} sats");

            var line = readline("Choose (1/2/3) [1]: ")?.Trim();
            if (string.IsNullOrEmpty(line)) line = "1";

            OnchainConfirmationSpeed speed = line switch
            {
                "1" => OnchainConfirmationSpeed.Fast,
                "2" => OnchainConfirmationSpeed.Medium,
                "3" => OnchainConfirmationSpeed.Slow,
                _ => throw new ArgumentException("Invalid confirmation speed")
            };

            return new SendPaymentOptions.BitcoinAddress(confirmationSpeed: speed);
        }

        if (paymentMethod is SendPaymentMethod.Bolt11Invoice bolt11Method)
        {
            if (bolt11Method.sparkTransferFeeSats != null)
            {
                Console.WriteLine("Choose payment option:");
                Console.WriteLine($"1. Spark transfer fee: {bolt11Method.sparkTransferFeeSats} sats");
                Console.WriteLine($"2. Lightning fee: {bolt11Method.lightningFeeSats} sats");

                var line = readline("Choose (1/2) [1]: ")?.Trim();
                if (string.IsNullOrEmpty(line)) line = "1";

                if (line == "1")
                {
                    return new SendPaymentOptions.Bolt11Invoice(
                        preferSpark: true,
                        completionTimeoutSecs: 0
                    );
                }
            }

            return new SendPaymentOptions.Bolt11Invoice(
                preferSpark: false,
                completionTimeoutSecs: 0
            );
        }

        if (paymentMethod is SendPaymentMethod.SparkAddress sparkMethod)
        {
            // HTLC options are only valid for Bitcoin payments, not token payments
            if (sparkMethod.tokenIdentifier != null)
            {
                return null;
            }

            var htlcLine = readline("Do you want to create an HTLC transfer? (y/n) [n]: ")?.Trim()?.ToLower();
            if (htlcLine != "y")
            {
                return null;
            }

            var hashLine = readline("Please enter the HTLC payment hash (hex string) or leave empty to generate: ")?.Trim();
            string paymentHash;
            if (string.IsNullOrEmpty(hashLine))
            {
                var preimageBytes = new byte[32];
                RandomNumberGenerator.Fill(preimageBytes);
                var preimage = Convert.ToHexString(preimageBytes).ToLowerInvariant();
                paymentHash = ComputeSha256Hex(preimageBytes);

                Console.WriteLine($"Generated preimage: {preimage}");
                Console.WriteLine($"Associated payment hash: {paymentHash}");
            }
            else
            {
                paymentHash = hashLine;
            }

            var expiryLine = readline("Please enter the HTLC expiry duration in seconds: ")?.Trim();
            if (expiryLine == null) return null;
            var expiryDurationSecs = ulong.Parse(expiryLine);

            return new SendPaymentOptions.SparkAddress(
                htlcOptions: new SparkHtlcOptions(
                    paymentHash: paymentHash,
                    expiryDurationSecs: expiryDurationSecs
                )
            );
        }

        // SparkInvoice / CrossChainAddress -> no options
        return null;
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    private static async Task<CrossChainRoutePair?> SelectCrossChainRoute(
        BreezSdk sdk,
        Func<string, string?> readline,
        CrossChainRouteFilter filter)
    {
        var routes = await sdk.GetCrossChainRoutes(filter: filter);
        if (routes.Length == 0)
        {
            Console.WriteLine("No cross-chain routes available");
            return null;
        }

        if (routes.Length == 1)
        {
            var route = routes[0];
            Console.WriteLine(
                $"Auto-selected route: {route.asset} on {route.chain}" +
                $"{MaybeTruncateAddress(route.contractAddress)} [{route.provider}]" +
                $"{RequestedAmountLabel(route)}");
            return route;
        }

        Console.WriteLine("Available cross-chain routes:");
        for (int i = 0; i < routes.Length; i++)
        {
            var r = routes[i];
            Console.WriteLine(
                $"  {i + 1}. {r.asset} on {r.chain}" +
                $"{MaybeTruncateAddress(r.contractAddress)} [{r.provider}]" +
                $"{RequestedAmountLabel(r)}");
        }

        var line = readline("Select route: ");
        if (line == null || !int.TryParse(line.Trim(), out int choice) || choice < 1 || choice > routes.Length)
        {
            Console.WriteLine("Invalid selection");
            return null;
        }

        return routes[choice - 1];
    }

    private static string RequestedAmountLabel(CrossChainRoutePair route)
    {
        return route.requestedAmount is { } amount
            ? $", requests {amount} base units"
            : "";
    }

    private static string MaybeTruncateAddress(string? addr)
    {
        if (addr == null) return "";
        if (addr.Length > 12)
        {
            return $" ({addr[..6]}...{addr[^6..]})";
        }
        return $" ({addr})";
    }

    private static string ComputeSha256Hex(byte[] data)
    {
        var hash = System.Security.Cryptography.SHA256.HashData(data);
        return Convert.ToHexString(hash).ToLowerInvariant();
    }

    private static string ServiceFeeDenomination(string? asset, uint? decimals)
    {
        if (asset == null) return "sats";
        if (decimals != null) return $"{asset} ({decimals} decimals)";
        return asset;
    }

    private static readonly MaxFee CLAIM_MAX_FEE_ERROR = new MaxFee(
        onchain: new MaxOnchainFee.Fixed(amount: 0), proportionalPpm: null, fixedSats: null);

    private static MaxFee? ClaimMaxFee(ulong? feeSat, ulong? satPerVbyte, ulong? recommendedFeeLeeway, uint? proportionalPpm)
    {
        if (satPerVbyte != null && recommendedFeeLeeway != null)
        {
            Console.Error.WriteLine("Cannot specify both sat_per_vbyte and recommended_fee_leeway");
            return CLAIM_MAX_FEE_ERROR;
        }

        if (satPerVbyte != null)
        {
            return new MaxFee(
                onchain: new MaxOnchainFee.Rate(satPerVbyte: satPerVbyte.Value),
                proportionalPpm: proportionalPpm,
                fixedSats: feeSat);
        }

        if (recommendedFeeLeeway != null)
        {
            return new MaxFee(
                onchain: new MaxOnchainFee.NetworkRecommended(leewaySatPerVbyte: recommendedFeeLeeway.Value),
                proportionalPpm: proportionalPpm,
                fixedSats: feeSat);
        }

        if (feeSat != null)
        {
            return new MaxFee(
                onchain: new MaxOnchainFee.Fixed(amount: feeSat.Value),
                proportionalPpm: proportionalPpm,
                fixedSats: null);
        }

        if (proportionalPpm != null)
        {
            Console.Error.WriteLine("proportional_ppm requires fee_sat, sat_per_vbyte or recommended_fee_leeway");
            return CLAIM_MAX_FEE_ERROR;
        }

        return null;
    }
}
