package main

import (
	cryptorand "crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"flag"
	"fmt"
	"math/big"
	"sort"
	"strconv"
	"strings"
	"time"

	breez_sdk_spark "github.com/breez/breez-sdk-spark-go/breez_sdk_spark"
	"github.com/chzyer/readline"
)

// Command represents a single CLI command.
type Command struct {
	Name        string
	Description string
	Run         func(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error
}

// CommandNames lists all top-level command names (used for REPL completion).
var CommandNames = []string{
	"get-info",
	"get-payment",
	"fetch-lightning-send-status",
	"sync",
	"list-payments",
	"receive",
	"pay",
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
	"get-spark-status",
	"pay-batch",
	"pull-payment",
}

// BuildCommandRegistry returns a map of command name → Command.
func BuildCommandRegistry() map[string]Command {
	return map[string]Command{
		"get-info":                             {Name: "get-info", Description: "Get balance information", Run: handleGetInfo},
		"get-payment":                          {Name: "get-payment", Description: "Get the payment with the given ID", Run: handleGetPayment},
		"fetch-lightning-send-status":           {Name: "fetch-lightning-send-status", Description: "Fetch the status of a Lightning payment of a Bolt11 invoice", Run: handleFetchLightningSendStatus},
		"sync":                                 {Name: "sync", Description: "Sync wallet state", Run: handleSync},
		"list-payments":                        {Name: "list-payments", Description: "List payments", Run: handleListPayments},
		"receive":                              {Name: "receive", Description: "Receive a payment", Run: handleReceive},
		"pay":                                  {Name: "pay", Description: "Pay the given payment request", Run: handlePay},
		"lnurl-pay":                            {Name: "lnurl-pay", Description: "Pay using LNURL", Run: handleLnurlPay},
		"lnurl-withdraw":                       {Name: "lnurl-withdraw", Description: "Withdraw using LNURL", Run: handleLnurlWithdraw},
		"lnurl-auth":                           {Name: "lnurl-auth", Description: "Authenticate using LNURL", Run: handleLnurlAuth},
		"claim-htlc-payment":                   {Name: "claim-htlc-payment", Description: "Claim an HTLC payment", Run: handleClaimHtlcPayment},
		"fetch-htlc-payments":                  {Name: "fetch-htlc-payments", Description: "Fetch HTLC payments locked to a payment hash", Run: handleFetchHtlcPayments},
		"claim-deposit":                        {Name: "claim-deposit", Description: "Claim an on-chain deposit", Run: handleClaimDeposit},
		"fetch-claim-deposit-quote":            {Name: "fetch-claim-deposit-quote", Description: "Quote both ways of claiming a deposit", Run: handleFetchClaimDepositQuote},
		"parse":                                {Name: "parse", Description: "Parse an input (invoice, address, LNURL)", Run: handleParse},
		"refund-deposit":                       {Name: "refund-deposit", Description: "Refund an on-chain deposit", Run: handleRefundDeposit},
		"list-unclaimed-deposits":              {Name: "list-unclaimed-deposits", Description: "List unclaimed on-chain deposits", Run: handleListUnclaimedDeposits},
		"buy-bitcoin":                          {Name: "buy-bitcoin", Description: "Buy Bitcoin using an external provider", Run: handleBuyBitcoin},
		"check-lightning-address-available":    {Name: "check-lightning-address-available", Description: "Check if a lightning address username is available", Run: handleCheckLightningAddress},
		"get-lightning-address":                {Name: "get-lightning-address", Description: "Get registered lightning address", Run: handleGetLightningAddress},
		"register-lightning-address":           {Name: "register-lightning-address", Description: "Register a lightning address", Run: handleRegisterLightningAddress},
		"authorize-lightning-address-transfer": {Name: "authorize-lightning-address-transfer", Description: "Authorize transferring lightning address to a new owner", Run: handleAuthorizeLightningAddressTransfer},
		"claim-lightning-address-transfer":     {Name: "claim-lightning-address-transfer", Description: "Claim a lightning address transfer", Run: handleClaimLightningAddressTransfer},
		"delete-lightning-address":             {Name: "delete-lightning-address", Description: "Delete lightning address", Run: handleDeleteLightningAddress},
		"list-fiat-currencies":                 {Name: "list-fiat-currencies", Description: "List fiat currencies", Run: handleListFiatCurrencies},
		"list-fiat-rates":                      {Name: "list-fiat-rates", Description: "List available fiat rates", Run: handleListFiatRates},
		"recommended-fees":                     {Name: "recommended-fees", Description: "Get recommended BTC fees", Run: handleRecommendedFees},
		"get-tokens-metadata":                  {Name: "get-tokens-metadata", Description: "Get metadata for token(s)", Run: handleGetTokensMetadata},
		"fetch-conversion-limits":              {Name: "fetch-conversion-limits", Description: "Fetch conversion limits for a token", Run: handleFetchConversionLimits},
		"get-user-settings":                    {Name: "get-user-settings", Description: "Get user settings", Run: handleGetUserSettings},
		"set-user-settings":                    {Name: "set-user-settings", Description: "Update user settings", Run: handleSetUserSettings},
		"get-spark-status":                     {Name: "get-spark-status", Description: "Get Spark network service status", Run: handleGetSparkStatus},
		"pay-batch":                            {Name: "pay-batch", Description: "Pay several recipients with one token transaction", Run: handlePayBatch},
		"pull-payment":                         {Name: "pull-payment", Description: "Pull a payment from a wallet that granted this wallet an allowance", Run: handlePullPayment},
	}
}

// PrintHelp prints available commands.
func PrintHelp(registry map[string]Command) {
	fmt.Println("\nAvailable commands:")
	names := make([]string, 0, len(registry))
	for name := range registry {
		names = append(names, name)
	}
	sort.Strings(names)
	for _, name := range names {
		cmd := registry[name]
		fmt.Printf("  %-40s %s\n", name, cmd.Description)
	}
	fmt.Printf("\n  %-40s %s\n", "advanced <subcommand>", "Expert-only commands (use 'advanced help' for details)")
	fmt.Printf("  %-40s %s\n", "bridging <subcommand>", "Bridging commands (use 'bridging help' for details)")
	fmt.Printf("  %-40s %s\n", "issuer <subcommand>", "Token issuer commands (use 'issuer help' for details)")
	fmt.Printf("  %-40s %s\n", "contacts <subcommand>", "Contacts commands (use 'contacts help' for details)")
	fmt.Printf("  %-40s %s\n", "webhooks <subcommand>", "Webhook commands (use 'webhooks help' for details)")
	fmt.Printf("  %-40s %s\n", "stable-balance <subcommand>", "Stable balance commands (use 'stable-balance help' for details)")
	fmt.Printf("  %-40s %s\n", "token-allowances <subcommand>", "Token allowance commands (use 'token-allowances help' for details)")
	fmt.Printf("  %-40s %s\n", "exit / quit", "Exit the CLI")
	fmt.Printf("  %-40s %s\n", "help", "Show this help message")
	fmt.Println()
}

// ---------------------------------------------------------------------------
// Command handlers
// ---------------------------------------------------------------------------

// --- get-info ---

func handleGetInfo(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("get-info", flag.ContinueOnError)
	ensureSynced := fs.String("e", "", "Force sync (true/false)")
	fs.StringVar(ensureSynced, "ensure-synced", "", "Force sync (true/false)")
	if err := fs.Parse(args); err != nil {
		return err
	}

	req := breez_sdk_spark.GetInfoRequest{}
	if *ensureSynced != "" {
		val := *ensureSynced == "true"
		req.EnsureSynced = &val
	}

	result, err := sdk.GetInfo(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- get-payment ---

func handleGetPayment(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: get-payment <payment_id>")
		return nil
	}

	result, err := sdk.GetPayment(breez_sdk_spark.GetPaymentRequest{PaymentId: args[0]})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- fetch-lightning-send-status ---

func handleFetchLightningSendStatus(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: fetch-lightning-send-status <invoice>")
		return nil
	}

	result, err := sdk.FetchLightningSendStatus(breez_sdk_spark.FetchLightningSendStatusRequest{Invoice: args[0]})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- sync ---

func handleSync(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.SyncWallet(breez_sdk_spark.SyncWalletRequest{})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- list-payments ---

func handleListPayments(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("list-payments", flag.ContinueOnError)
	limit := fs.Uint("l", 10, "Number of payments to show")
	fs.UintVar(limit, "limit", 10, "Number of payments to show")
	offset := fs.Uint("o", 0, "Number of payments to skip")
	fs.UintVar(offset, "offset", 0, "Number of payments to skip")
	var typeFilter stringSliceFlag
	fs.Var(&typeFilter, "t", "Filter by payment type (send, receive)")
	fs.Var(&typeFilter, "type-filter", "Filter by payment type")
	var statusFilter stringSliceFlag
	fs.Var(&statusFilter, "s", "Filter by payment status (pending, completed, failed)")
	fs.Var(&statusFilter, "status-filter", "Filter by payment status")
	assetFilterStr := fs.String("a", "", "Filter by asset (bitcoin, token:<id>)")
	fs.StringVar(assetFilterStr, "asset-filter", "", "Filter by asset")
	var sparkHtlcStatusFilter stringSliceFlag
	fs.Var(&sparkHtlcStatusFilter, "spark-htlc-status-filter", "Filter by Spark HTLC status")
	txHash := fs.String("tx-hash", "", "Filter by token transaction hash")
	txType := fs.String("tx-type", "", "Filter by token transaction type")
	fromTimestamp := fs.Uint64("from-timestamp", 0, "Only include payments created after this timestamp")
	toTimestamp := fs.Uint64("to-timestamp", 0, "Only include payments created before this timestamp")
	sortAscending := fs.String("sort-ascending", "", "Sort payments in ascending order (true/false)")
	if err := fs.Parse(args); err != nil {
		return err
	}

	limitU32 := uint32(*limit)
	offsetU32 := uint32(*offset)

	req := breez_sdk_spark.ListPaymentsRequest{
		Limit:  &limitU32,
		Offset: &offsetU32,
	}

	if len(typeFilter) > 0 {
		types := parsePaymentTypes(typeFilter)
		req.TypeFilter = &types
	}

	if len(statusFilter) > 0 {
		statuses := parsePaymentStatuses(statusFilter)
		req.StatusFilter = &statuses
	}

	if *assetFilterStr != "" {
		af := parseAssetFilter(*assetFilterStr)
		if af != nil {
			req.AssetFilter = &af
		}
	}

	var paymentDetailsFilter []breez_sdk_spark.PaymentDetailsFilter
	if len(sparkHtlcStatusFilter) > 0 {
		htlcStatuses := parseSparkHtlcStatuses(sparkHtlcStatusFilter)
		paymentDetailsFilter = append(paymentDetailsFilter, breez_sdk_spark.PaymentDetailsFilterSpark{
			HtlcStatus: &htlcStatuses,
		})
	}
	if *txHash != "" {
		paymentDetailsFilter = append(paymentDetailsFilter, breez_sdk_spark.PaymentDetailsFilterToken{
			TxHash: txHash,
		})
	}
	if *txType != "" {
		tt := parseTokenTransactionType(*txType)
		if tt != nil {
			paymentDetailsFilter = append(paymentDetailsFilter, breez_sdk_spark.PaymentDetailsFilterToken{
				TxType: tt,
			})
		}
	}
	if len(paymentDetailsFilter) > 0 {
		req.PaymentDetailsFilter = &paymentDetailsFilter
	}

	if *fromTimestamp > 0 {
		req.FromTimestamp = fromTimestamp
	}
	if *toTimestamp > 0 {
		req.ToTimestamp = toTimestamp
	}
	if *sortAscending != "" {
		val := *sortAscending == "true"
		req.SortAscending = &val
	}

	result, err := sdk.ListPayments(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- receive ---

func handleReceive(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("receive", flag.ContinueOnError)
	method := fs.String("m", "", "Payment method: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain")
	fs.StringVar(method, "method", "", "Payment method")
	description := fs.String("d", "", "Optional description")
	fs.StringVar(description, "description", "", "Optional description")
	amountStr := fs.String("a", "", "Amount in sats or token base units")
	fs.StringVar(amountStr, "amount", "", "Amount")
	tokenId := fs.String("t", "", "Optional token identifier (sparkinvoice only)")
	fs.StringVar(tokenId, "token-identifier", "", "Optional token identifier")
	expirySecs := fs.Uint("e", 0, "Optional expiry time in seconds from now")
	fs.UintVar(expirySecs, "expiry-secs", 0, "Optional expiry time in seconds")
	senderPublicKey := fs.String("s", "", "Optional sender public key (sparkinvoice only)")
	fs.StringVar(senderPublicKey, "sender-public-key", "", "Optional sender public key")
	hodl := fs.Bool("hodl", false, "Create a HODL invoice (bolt11 only)")
	callerPreimage := fs.String("preimage", "", "Preimage (hex) to create the bolt11 invoice for, instead of one the SDK generates")
	descriptionHash := fs.String("description-hash", "", "Description hash (hex SHA-256) for the bolt11 invoice, instead of a description")
	newAddress := fs.Bool("new-address", false, "Get a new bitcoin deposit address (bitcoin only)")
	feesIncluded := fs.Bool("fees-included", false, "Deduct a partner fee on a bolt11 invoice from the amount instead of adding it on top for the payer")
	crossChainMaxSlippageStr := fs.String("cross-chain-max-slippage-bps", "", "Max slippage in basis points for cross-chain receives (10..500)")
	crossChainFeesIncluded := fs.Bool("cross-chain-fees-included", false, "Deduct fees from amount instead of padding onto deposit")
	crossChainTargetOverpayStr := fs.String("cross-chain-target-overpay-bps", "", "Override for the overpay buffer in basis points (0..500)")
	crossChainToBitcoin := fs.Bool("cross-chain-to-bitcoin", false, "Deliver cross-chain receive as Bitcoin (sats)")
	crossChainRefundAddress := fs.String("cross-chain-refund-address", "", "Payer's address on the route's chain for refunds")
	if err := fs.Parse(args); err != nil {
		return err
	}

	if *method == "" {
		fmt.Println("Usage: receive -m <method> [options]")
		fmt.Println("Methods: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain")
		return nil
	}

	var paymentMethod breez_sdk_spark.ReceivePaymentMethod

	switch strings.ToLower(*method) {
	case "sparkaddress":
		paymentMethod = breez_sdk_spark.ReceivePaymentMethodSparkAddress{}

	case "sparkinvoice":
		pm := breez_sdk_spark.ReceivePaymentMethodSparkInvoice{}
		if *amountStr != "" {
			amount, ok := new(big.Int).SetString(*amountStr, 10)
			if !ok {
				return fmt.Errorf("invalid amount: %s", *amountStr)
			}
			pm.Amount = &amount
		}
		if *tokenId != "" {
			pm.TokenIdentifier = tokenId
		}
		if *expirySecs > 0 {
			now := uint64(time.Now().Unix())
			expiryTime := now + uint64(*expirySecs)
			pm.ExpiryTime = &expiryTime
		}
		if *description != "" {
			pm.Description = description
		}
		if *senderPublicKey != "" {
			pm.SenderPublicKey = senderPublicKey
		}
		paymentMethod = pm

	case "bitcoin":
		paymentMethod = breez_sdk_spark.ReceivePaymentMethodBitcoinAddress{
			NewAddress: newAddress,
		}

	case "bolt11":
		if *hodl && *callerPreimage != "" {
			return fmt.Errorf("--hodl and --preimage are mutually exclusive")
		}
		if *descriptionHash != "" && *description != "" {
			return fmt.Errorf("--description and --description-hash are mutually exclusive")
		}
		var invoiceDescription breez_sdk_spark.Bolt11InvoiceDescription = breez_sdk_spark.Bolt11InvoiceDescriptionMemo{
			Memo: stringOrDefault(description, ""),
		}
		if *descriptionHash != "" {
			invoiceDescription = breez_sdk_spark.Bolt11InvoiceDescriptionHash{Hash: *descriptionHash}
		}
		pm := breez_sdk_spark.ReceivePaymentMethodBolt11Invoice{
			Description: invoiceDescription,
		}
		if *amountStr != "" {
			amountVal, err := strconv.ParseUint(*amountStr, 10, 64)
			if err != nil {
				return fmt.Errorf("invalid amount: %s", *amountStr)
			}
			pm.AmountSats = &amountVal
		}
		if *expirySecs > 0 {
			e := uint32(*expirySecs)
			pm.ExpirySecs = &e
		}
		if *hodl {
			preimageBytes := make([]byte, 32)
			if _, err := cryptorand.Read(preimageBytes); err != nil {
				return fmt.Errorf("failed to generate preimage: %w", err)
			}
			preimage := hex.EncodeToString(preimageBytes)
			hashBytes := sha256.Sum256(preimageBytes)
			paymentHash := hex.EncodeToString(hashBytes[:])

			fmt.Printf("HODL invoice preimage: %s\n", preimage)
			fmt.Printf("Payment hash: %s\n", paymentHash)
			fmt.Println("Save the preimage! Use `claim-htlc-payment` with it to settle.")

			pm.PaymentHash = &paymentHash
		}
		if *callerPreimage != "" {
			pm.Preimage = callerPreimage
		}
		if *feesIncluded {
			fp := breez_sdk_spark.FeePolicyFeesIncluded
			pm.FeePolicy = &fp
		}
		paymentMethod = pm

	case "crosschain":
		if *crossChainToBitcoin && *tokenId != "" {
			return fmt.Errorf("--cross-chain-to-bitcoin and --token-identifier are mutually exclusive")
		}
		if *amountStr == "" {
			return fmt.Errorf("--amount is required for cross-chain receive")
		}
		amount, ok := new(big.Int).SetString(*amountStr, 10)
		if !ok {
			return fmt.Errorf("invalid amount: %s", *amountStr)
		}
		route, err := selectCrossChainRoute(sdk, rl, breez_sdk_spark.CrossChainRouteFilterReceive{ContractAddress: nil})
		if err != nil {
			return err
		}
		pm := breez_sdk_spark.ReceivePaymentMethodCrossChain{
			Route:  route,
			Amount: amount,
		}
		if *crossChainToBitcoin {
			var dest breez_sdk_spark.SparkAsset = breez_sdk_spark.SparkAssetBitcoin{}
			pm.Destination = &dest
		} else if *tokenId != "" {
			var dest breez_sdk_spark.SparkAsset = breez_sdk_spark.SparkAssetToken{TokenIdentifier: *tokenId}
			pm.Destination = &dest
		}
		if *crossChainFeesIncluded {
			fm := breez_sdk_spark.CrossChainFeeModeFeesIncluded
			pm.FeeMode = &fm
		}
		if *crossChainMaxSlippageStr != "" {
			val, err := strconv.ParseUint(*crossChainMaxSlippageStr, 10, 32)
			if err != nil {
				return fmt.Errorf("invalid cross-chain max slippage: %s", *crossChainMaxSlippageStr)
			}
			val32 := uint32(val)
			pm.MaxSlippageBps = &val32
		}
		if *crossChainTargetOverpayStr != "" {
			val, err := strconv.ParseUint(*crossChainTargetOverpayStr, 10, 32)
			if err != nil {
				return fmt.Errorf("invalid cross-chain target overpay: %s", *crossChainTargetOverpayStr)
			}
			val32 := uint32(val)
			pm.TargetOverpayBps = &val32
		}
		if *crossChainRefundAddress != "" {
			pm.RefundAddress = crossChainRefundAddress
		}
		paymentMethod = pm

	default:
		fmt.Printf("Invalid payment method: %s\n", *method)
		fmt.Println("Available methods: sparkaddress, sparkinvoice, bitcoin, bolt11, crosschain")
		return nil
	}

	result, err := sdk.ReceivePayment(breez_sdk_spark.ReceivePaymentRequest{
		PaymentMethod: paymentMethod,
	})
	if err = liftError(err); err != nil {
		return err
	}

	switch fee := result.Fee.(type) {
	case breez_sdk_spark.ReceiveFeeFixed:
		if fee.Amount != nil && fee.Amount.Sign() > 0 {
			fmt.Printf("Prepared payment requires fee of %s sats/token base units\n", fee.Amount.String())
		}
	case breez_sdk_spark.ReceiveFeeRate:
		fmt.Printf("Prepared payment requires fee of %d bps of the amount sent plus %d sats\n", fee.Bps, fee.FixedSats)
	}

	printValue(result)
	return nil
}

// --- pay ---

func handlePay(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("pay", flag.ContinueOnError)
	paymentRequest := fs.String("r", "", "The payment request to pay")
	fs.StringVar(paymentRequest, "payment-request", "", "The payment request")
	amountStr := fs.String("a", "", "Optional amount. Omit to pay the amount a cross-chain URI requests")
	fs.StringVar(amountStr, "amount", "", "Optional amount. Omit to pay the amount a cross-chain URI requests")
	tokenId := fs.String("t", "", "Optional token identifier")
	fs.StringVar(tokenId, "token-identifier", "", "Optional token identifier")
	idempotencyKey := fs.String("i", "", "Optional idempotency key")
	fs.StringVar(idempotencyKey, "idempotency-key", "", "Optional idempotency key")
	fromBitcoin := fs.Bool("from-bitcoin", false, "Convert from Bitcoin to token to fulfill payment")
	fromToken := fs.String("from-token", "", "Convert from token to Bitcoin to fulfill payment")
	maxSlippage := fs.String("s", "", "Max slippage in basis points for conversion")
	fs.StringVar(maxSlippage, "convert-max-slippage-bps", "", "Max slippage in basis points")
	crossChainMaxSlippageStr := fs.String("cross-chain-max-slippage-bps", "", "Max slippage in basis points for cross-chain sends (10..500)")
	feesIncluded := fs.Bool("fees-included", false, "Deduct fees from amount instead of adding on top")
	if err := fs.Parse(args); err != nil {
		return err
	}

	if *paymentRequest == "" {
		fmt.Println("Usage: pay -r <payment_request> [-a <amount>] [-t <token_identifier>] [--from-bitcoin | --from-token <id>] [-s <slippage_bps>] [--cross-chain-max-slippage-bps <bps>] [--fees-included] [-i <idempotency_key>]")
		return nil
	}

	// Check if the input is a cross-chain address; if so, we need
	// route selection before we can prepare.
	var payReq breez_sdk_spark.PaymentRequest
	parsed, parseErr := sdk.Parse(*paymentRequest)
	parseErr = liftError(parseErr)
	if parseErr == nil {
		if ccAddr, ok := parsed.(breez_sdk_spark.InputTypeCrossChainAddress); ok {
			address := ccAddr.Field0.Address
			route, err := selectCrossChainRoute(sdk, rl, breez_sdk_spark.CrossChainRouteFilterSend{AddressDetails: ccAddr.Field0})
			if err != nil {
				return err
			}
			ccReq := breez_sdk_spark.PaymentRequestCrossChain{
				Address: address,
				Route:   route,
			}
			if *crossChainMaxSlippageStr != "" {
				val, err := strconv.ParseUint(*crossChainMaxSlippageStr, 10, 32)
				if err != nil {
					return fmt.Errorf("invalid cross-chain max slippage: %s", *crossChainMaxSlippageStr)
				}
				val32 := uint32(val)
				ccReq.MaxSlippageBps = &val32
			}
			payReq = ccReq
		} else {
			payReq = breez_sdk_spark.PaymentRequestInput{Input: *paymentRequest}
		}
	} else {
		payReq = breez_sdk_spark.PaymentRequestInput{Input: *paymentRequest}
	}

	req := breez_sdk_spark.PrepareSendPaymentRequest{
		PaymentRequest: payReq,
	}

	if *amountStr != "" {
		amount, ok := new(big.Int).SetString(*amountStr, 10)
		if !ok {
			return fmt.Errorf("invalid amount: %s", *amountStr)
		}
		req.Amount = &amount
	}

	if *tokenId != "" {
		req.TokenIdentifier = tokenId
	}

	// Conversion options
	if *fromBitcoin || *fromToken != "" {
		var maxSlippageBps *uint32
		if *maxSlippage != "" {
			val, err := strconv.ParseUint(*maxSlippage, 10, 32)
			if err != nil {
				return fmt.Errorf("invalid max slippage: %s", *maxSlippage)
			}
			val32 := uint32(val)
			maxSlippageBps = &val32
		}

		var convType breez_sdk_spark.ConversionType
		if *fromBitcoin {
			convType = breez_sdk_spark.ConversionTypeFromBitcoin{}
		} else {
			convType = breez_sdk_spark.ConversionTypeToBitcoin{FromTokenIdentifier: *fromToken}
		}
		convOpts := breez_sdk_spark.ConversionOptions{
			ConversionType: convType,
			MaxSlippageBps: maxSlippageBps,
		}
		req.ConversionOptions = &convOpts
	}

	// Fee policy
	if *feesIncluded {
		fp := breez_sdk_spark.FeePolicyFeesIncluded
		req.FeePolicy = &fp
	}

	prepareResponse, err := sdk.PrepareSendPayment(req)
	if err = liftError(err); err != nil {
		return fmt.Errorf("failed to prepare payment: %w", err)
	}

	// Show conversion estimate and confirm
	if prepareResponse.ConversionEstimate != nil {
		est := prepareResponse.ConversionEstimate
		inUnits := "token base units"
		outUnits := "sats"
		if _, ok := est.Options.ConversionType.(breez_sdk_spark.ConversionTypeFromBitcoin); ok {
			inUnits = "sats"
			outUnits = "token base units"
		}
		fmt.Printf("Estimated conversion from %v %s to %v %s with a %v token base units fee\n", est.AmountIn, inUnits, est.AmountOut, outUnits, est.Fee)
		line, err := readlineWithDefault(rl, "Do you want to continue (y/n): ", "y")
		if err != nil {
			return err
		}
		if strings.ToLower(strings.TrimSpace(line)) != "y" {
			return fmt.Errorf("payment cancelled")
		}
	}

	// Show cross-chain quote details before confirming
	if ccMethod, ok := prepareResponse.PaymentMethod.(breez_sdk_spark.SendPaymentMethodCrossChainAddress); ok {
		serviceFeeDenom := serviceFeeDenomination(ccMethod.ServiceFeeAsset, ccMethod.ServiceFeeAssetDecimals)
		denomination := "sats"
		if *tokenId != "" || prepareResponse.TokenIdentifier != nil {
			denomination = "token base units"
		}
		fmt.Printf("Cross-chain send: %v %s (~%v %s) -> ~%v %s on %s to %s\n",
			ccMethod.AmountIn, denomination, ccMethod.AssetAmountIn, ccMethod.Route.Asset,
			ccMethod.EstimatedOut, ccMethod.Route.Asset, ccMethod.Route.Chain, ccMethod.RecipientAddress)
		fmt.Printf("Fee (total, in %s): %v\n", ccMethod.Route.Asset, ccMethod.FeeAmount)
		fmt.Printf("Service fee: %v %s\n", ccMethod.ServiceFeeAmount, serviceFeeDenom)
		fmt.Printf("Source transfer fee: %d sats\n", ccMethod.SourceTransferFeeSats)
		line, err := readlineWithDefault(rl, "Do you want to continue (y/n): ", "y")
		if err != nil {
			return err
		}
		if strings.ToLower(strings.TrimSpace(line)) != "y" {
			return fmt.Errorf("payment cancelled")
		}
	}

	// Payment options
	paymentOptions, err := readPaymentOptions(prepareResponse.PaymentMethod, rl)
	if err != nil {
		return err
	}

	sendReq := breez_sdk_spark.SendPaymentRequest{
		PrepareResponse: prepareResponse,
		Options:         paymentOptions,
	}
	if *idempotencyKey != "" {
		sendReq.IdempotencyKey = idempotencyKey
	}

	result, err := sdk.SendPayment(sendReq)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- pay-batch ---

func parseBatchRecipient(s string) (breez_sdk_spark.BatchRecipient, error) {
	parts := strings.Split(s, ":")
	if len(parts) > 3 {
		return breez_sdk_spark.BatchRecipient{}, fmt.Errorf("invalid recipient '%s'. Expected 'payment_request[:amount[:token_identifier]]'", s)
	}

	paymentRequest := parts[0]
	if paymentRequest == "" {
		return breez_sdk_spark.BatchRecipient{}, fmt.Errorf("missing payment request in '%s'", s)
	}

	recipient := breez_sdk_spark.BatchRecipient{
		PaymentRequest: paymentRequest,
	}

	if len(parts) > 1 && parts[1] != "" {
		amount, ok := new(big.Int).SetString(parts[1], 10)
		if !ok {
			return breez_sdk_spark.BatchRecipient{}, fmt.Errorf("invalid amount '%s': must be a valid number", parts[1])
		}
		recipient.Amount = &amount
	}

	if len(parts) > 2 && parts[2] != "" {
		tokenId := parts[2]
		recipient.TokenIdentifier = &tokenId
	}

	return recipient, nil
}

func handlePayBatch(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("pay-batch", flag.ContinueOnError)
	var recipientArgs stringSliceFlag
	fs.Var(&recipientArgs, "r", "Recipient: payment_request[:amount[:token_identifier]] (repeatable)")
	fs.Var(&recipientArgs, "recipient", "Recipient: payment_request[:amount[:token_identifier]]")
	if err := fs.Parse(args); err != nil {
		return err
	}

	if len(recipientArgs) == 0 {
		fmt.Println("Usage: pay-batch -r <recipient> [-r <recipient> ...]")
		fmt.Println("  Each recipient: payment_request[:amount[:token_identifier]]")
		return nil
	}

	var recipients []breez_sdk_spark.BatchRecipient
	for _, raw := range recipientArgs {
		r, err := parseBatchRecipient(raw)
		if err != nil {
			return err
		}
		recipients = append(recipients, r)
	}

	prepareResponse, err := sdk.PrepareSendBatch(breez_sdk_spark.PrepareSendBatchRequest{
		Recipients: recipients,
	})
	if err = liftError(err); err != nil {
		return err
	}

	for _, total := range prepareResponse.Totals {
		asset := "sats"
		if total.TokenIdentifier != nil {
			asset = *total.TokenIdentifier
		}
		fmt.Printf("Sending %v base units of %s\n", total.Amount, asset)
	}
	line, err := readlineWithDefault(rl, "Do you want to continue (y/n): ", "y")
	if err != nil {
		return err
	}
	if strings.ToLower(strings.TrimSpace(line)) != "y" {
		return fmt.Errorf("payment cancelled")
	}

	response, err := sdk.SendBatch(breez_sdk_spark.SendBatchRequest{
		PrepareResponse: prepareResponse,
	})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(response.Payments)
	return nil
}

// --- pull-payment ---

func parsePullReceiver(s string) (breez_sdk_spark.PullReceiver, error) {
	parts := strings.SplitN(s, ":", 2)
	if len(parts) == 2 {
		amount, ok := new(big.Int).SetString(parts[1], 10)
		if !ok {
			return breez_sdk_spark.PullReceiver{}, fmt.Errorf("invalid amount in receiver '%s'", s)
		}
		addr := parts[0]
		return breez_sdk_spark.PullReceiver{Amount: amount, ReceiverAddress: &addr}, nil
	}
	amount, ok := new(big.Int).SetString(s, 10)
	if !ok {
		return breez_sdk_spark.PullReceiver{}, fmt.Errorf("invalid amount in receiver '%s'", s)
	}
	return breez_sdk_spark.PullReceiver{Amount: amount}, nil
}

func handlePullPayment(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("pull-payment", flag.ContinueOnError)
	var receiverArgs stringSliceFlag
	fs.Var(&receiverArgs, "r", "Receiver: amount (this wallet) or address:amount (repeatable)")
	fs.Var(&receiverArgs, "receiver", "Receiver")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 2 || len(receiverArgs) == 0 {
		fmt.Println("Usage: pull-payment <payer_address> <token_identifier> -r <receiver> [-r <receiver> ...]")
		fmt.Println("  Each receiver: amount (this wallet) or address:amount")
		return nil
	}

	var receivers []breez_sdk_spark.PullReceiver
	for _, raw := range receiverArgs {
		r, err := parsePullReceiver(raw)
		if err != nil {
			return err
		}
		receivers = append(receivers, r)
	}

	prepareResponse, err := sdk.PreparePullPayment(breez_sdk_spark.PreparePullPaymentRequest{
		PayerAddress:    positional[0],
		TokenIdentifier: positional[1],
		Receivers:       receivers,
	})
	if err = liftError(err); err != nil {
		return err
	}

	fmt.Printf("Pulling %v base units of %s from %s\n",
		prepareResponse.Amount, prepareResponse.TokenIdentifier, prepareResponse.PayerAddress)
	for _, r := range prepareResponse.Receivers {
		addr := ""
		if r.ReceiverAddress != nil {
			addr = *r.ReceiverAddress
		}
		fmt.Printf("  %v to %s\n", r.Amount, addr)
	}

	line, err := readlineWithDefault(rl, "Do you want to continue (y/n): ", "y")
	if err != nil {
		return err
	}
	if strings.ToLower(strings.TrimSpace(line)) != "y" {
		return fmt.Errorf("pull cancelled")
	}

	response, pullErr := pullUntilSettled(sdk, prepareResponse)
	if pullErr != nil {
		return pullErr
	}
	printValue(response)
	return nil
}

// --- lnurl-pay ---

func handleLnurlPay(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("lnurl-pay", flag.ContinueOnError)
	comment := fs.String("c", "", "Comment for the invoice")
	fs.StringVar(comment, "comment", "", "Comment")
	validateStr := fs.String("v", "", "Validate success action URL (true/false)")
	fs.StringVar(validateStr, "validate", "", "Validate success URL")
	idempotencyKey := fs.String("i", "", "Optional idempotency key")
	fs.StringVar(idempotencyKey, "idempotency-key", "", "Optional idempotency key")
	tokenId := fs.String("t", "", "Optional token identifier (amount in token base units)")
	fs.StringVar(tokenId, "token-identifier", "", "Optional token identifier")
	fromToken := fs.String("from-token", "", "Convert from token to Bitcoin to fulfill payment")
	maxSlippage := fs.String("s", "", "Max slippage in basis points for conversion")
	fs.StringVar(maxSlippage, "convert-max-slippage-bps", "", "Max slippage in basis points")
	feesIncluded := fs.Bool("fees-included", false, "Deduct fees from amount instead of adding on top")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 1 {
		fmt.Println("Usage: lnurl-pay <lnurl> [options]")
		return nil
	}
	lnurl := positional[0]

	parsed, err := sdk.Parse(lnurl)
	if err = liftError(err); err != nil {
		return err
	}

	var payRequest breez_sdk_spark.LnurlPayRequestDetails
	switch v := parsed.(type) {
	case breez_sdk_spark.InputTypeLnurlPay:
		payRequest = v.Field0
	case breez_sdk_spark.InputTypeLightningAddress:
		payRequest = v.Field0.PayRequest
	default:
		return fmt.Errorf("input is not an LNURL-pay or lightning address")
	}

	minSendable := (payRequest.MinSendable + 999) / 1000
	maxSendable := payRequest.MaxSendable / 1000
	var prompt string
	if *tokenId == "" {
		prompt = fmt.Sprintf("Amount to pay (min %d sat, max %d sat): ", minSendable, maxSendable)
	} else {
		prompt = fmt.Sprintf("Amount to pay (min %d sat, max %d sat) in token base units: ", minSendable, maxSendable)
	}
	amountLine, err := readlinePrompt(rl, prompt)
	if err != nil {
		return err
	}
	amount, ok := new(big.Int).SetString(strings.TrimSpace(amountLine), 10)
	if !ok {
		return fmt.Errorf("invalid amount: %s", strings.TrimSpace(amountLine))
	}

	prepareReq := breez_sdk_spark.PrepareLnurlPayRequest{
		Amount:     amount,
		PayRequest: payRequest,
	}
	if *comment != "" {
		prepareReq.Comment = comment
	}
	if *validateStr != "" {
		val := *validateStr == "true"
		prepareReq.ValidateSuccessActionUrl = &val
	}
	if *tokenId != "" {
		prepareReq.TokenIdentifier = tokenId
	}

	// Conversion options
	if *fromToken != "" {
		var maxSlippageBps *uint32
		if *maxSlippage != "" {
			val, err := strconv.ParseUint(*maxSlippage, 10, 32)
			if err != nil {
				return fmt.Errorf("invalid max slippage: %s", *maxSlippage)
			}
			val32 := uint32(val)
			maxSlippageBps = &val32
		}
		convOpts := breez_sdk_spark.ConversionOptions{
			ConversionType: breez_sdk_spark.ConversionTypeToBitcoin{FromTokenIdentifier: *fromToken},
			MaxSlippageBps: maxSlippageBps,
		}
		prepareReq.ConversionOptions = &convOpts
	}

	// Fee policy
	if *feesIncluded {
		fp := breez_sdk_spark.FeePolicyFeesIncluded
		prepareReq.FeePolicy = &fp
	}

	prepareResponse, err := sdk.PrepareLnurlPay(prepareReq)
	if err = liftError(err); err != nil {
		return err
	}

	// Show conversion estimate and confirm
	if prepareResponse.ConversionEstimate != nil {
		est := prepareResponse.ConversionEstimate
		inUnits := "token base units"
		outUnits := "sats"
		if _, ok := est.Options.ConversionType.(breez_sdk_spark.ConversionTypeFromBitcoin); ok {
			inUnits = "sats"
			outUnits = "token base units"
		}
		fmt.Printf("Estimated conversion from %v %s to %v %s with a %v token base units fee\n", est.AmountIn, inUnits, est.AmountOut, outUnits, est.Fee)
		line, err := readlineWithDefault(rl, "Do you want to continue (y/n): ", "y")
		if err != nil {
			return err
		}
		if strings.ToLower(strings.TrimSpace(line)) != "y" {
			return fmt.Errorf("payment cancelled")
		}
	}

	printValue(prepareResponse)

	line, err := readlineWithDefault(rl, "Do you want to continue? (y/n): ", "y")
	if err != nil {
		return err
	}
	if strings.ToLower(strings.TrimSpace(line)) != "y" {
		return nil
	}

	lnurlPayReq := breez_sdk_spark.LnurlPayRequest{
		PrepareResponse: prepareResponse,
	}
	if *idempotencyKey != "" {
		lnurlPayReq.IdempotencyKey = idempotencyKey
	}

	result, err := sdk.LnurlPay(lnurlPayReq)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- lnurl-withdraw ---

func handleLnurlWithdraw(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("lnurl-withdraw", flag.ContinueOnError)
	timeoutSecs := fs.Uint("t", 0, "Completion timeout in seconds")
	fs.UintVar(timeoutSecs, "timeout", 0, "Completion timeout in seconds")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 1 {
		fmt.Println("Usage: lnurl-withdraw <lnurl> [--timeout N]")
		return nil
	}

	parsed, err := sdk.Parse(positional[0])
	if err = liftError(err); err != nil {
		return err
	}

	withdrawData, ok := parsed.(breez_sdk_spark.InputTypeLnurlWithdraw)
	if !ok {
		return fmt.Errorf("input is not an LNURL-withdraw")
	}

	minWithdrawable := (withdrawData.Field0.MinWithdrawable + 999) / 1000
	maxWithdrawable := withdrawData.Field0.MaxWithdrawable / 1000
	prompt := fmt.Sprintf("Amount to withdraw (min %d sat, max %d sat): ", minWithdrawable, maxWithdrawable)
	amountLine, err := readlinePrompt(rl, prompt)
	if err != nil {
		return err
	}
	amountSats, err := strconv.ParseUint(strings.TrimSpace(amountLine), 10, 64)
	if err != nil {
		return fmt.Errorf("invalid amount: %w", err)
	}

	req := breez_sdk_spark.LnurlWithdrawRequest{
		AmountSats:      amountSats,
		WithdrawRequest: withdrawData.Field0,
	}
	if *timeoutSecs > 0 {
		t := uint32(*timeoutSecs)
		req.CompletionTimeoutSecs = &t
	}

	result, err := sdk.LnurlWithdraw(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- lnurl-auth ---

func handleLnurlAuth(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: lnurl-auth <lnurl>")
		return nil
	}

	parsed, err := sdk.Parse(args[0])
	if err = liftError(err); err != nil {
		return err
	}

	authData, ok := parsed.(breez_sdk_spark.InputTypeLnurlAuth)
	if !ok {
		return fmt.Errorf("input is not an LNURL-auth")
	}

	action := "auth"
	if authData.Field0.Action != nil {
		action = *authData.Field0.Action
	}
	prompt := fmt.Sprintf("Authenticate with %s (action: %s)? (y/n): ", authData.Field0.Domain, action)
	line, err := readlineWithDefault(rl, prompt, "y")
	if err != nil {
		return err
	}
	if strings.ToLower(strings.TrimSpace(line)) != "y" {
		return nil
	}

	result, err := sdk.LnurlAuth(authData.Field0)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- claim-htlc-payment ---

func handleClaimHtlcPayment(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("claim-htlc-payment", flag.ContinueOnError)
	transferId := fs.String("transfer-id", "", "The ID of the payment to claim")
	var minAmountSats *uint64
	fs.Func("min-amount-sats", "The least this wallet has to get from the HTLC, in sats. The claim fails if it gets less", func(s string) error {
		value, err := strconv.ParseUint(s, 10, 64)
		minAmountSats = &value
		return err
	})
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 1 {
		fmt.Println("Usage: claim-htlc-payment <preimage> [--transfer-id <id>] [--min-amount-sats <sats>]")
		return nil
	}
	preimage := positional[0]
	// Parsing stops at the preimage, so the flags after it need another pass.
	if err := fs.Parse(positional[1:]); err != nil {
		return err
	}
	if fs.NArg() > 0 {
		return fmt.Errorf("unexpected argument: %s", fs.Arg(0))
	}

	req := breez_sdk_spark.ClaimHtlcPaymentRequest{
		Preimage:      preimage,
		MinAmountSats: minAmountSats,
	}
	if *transferId != "" {
		req.TransferId = transferId
	}

	result, err := sdk.ClaimHtlcPayment(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result.Payment)
	return nil
}

// --- fetch-htlc-payments ---

func handleFetchHtlcPayments(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: fetch-htlc-payments <payment_hash>")
		return nil
	}

	result, err := sdk.FetchHtlcPayments(breez_sdk_spark.FetchHtlcPaymentsRequest{
		PaymentHash: args[0],
	})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- claim-deposit ---

func handleClaimDeposit(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("claim-deposit", flag.ContinueOnError)
	feeSat := fs.Uint64("fee-sat", 0, "Max fee in sats. Combined with --sat-per-vbyte or --recommended-fee-leeway, it is a fixed amount added on top of that fee.")
	satPerVbyte := fs.Uint64("sat-per-vbyte", 0, "Max fee per vbyte (rate)")
	recommendedFeeLeeway := fs.Uint64("recommended-fee-leeway", 0, "Use fastest recommended fee plus this leeway (sat/vbyte)")
	proportionalPpmStr := fs.String("proportional-ppm", "", "A share of the deposit amount, in parts per million, allowed on top of the max fee")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 2 {
		fmt.Println("Usage: claim-deposit <txid> <vout> [--fee-sat N] [--sat-per-vbyte N | --recommended-fee-leeway N] [--proportional-ppm N]")
		return nil
	}

	txid := positional[0]
	vout, err := strconv.ParseUint(positional[1], 10, 32)
	if err != nil {
		return fmt.Errorf("invalid vout: %w", err)
	}

	var proportionalPpm *uint32
	if *proportionalPpmStr != "" {
		val, err := strconv.ParseUint(*proportionalPpmStr, 10, 32)
		if err != nil {
			return fmt.Errorf("invalid proportional-ppm: %s", *proportionalPpmStr)
		}
		val32 := uint32(val)
		proportionalPpm = &val32
	}

	maxFee, err := claimMaxFee(*feeSat, *satPerVbyte, *recommendedFeeLeeway, proportionalPpm)
	if err != nil {
		return err
	}

	req := breez_sdk_spark.ClaimDepositRequest{
		Txid:   txid,
		Vout:   uint32(vout),
		MaxFee: maxFee,
	}
	result, err := sdk.ClaimDeposit(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

func claimMaxFee(feeSat, satPerVbyte, recommendedFeeLeeway uint64, proportionalPpm *uint32) (*breez_sdk_spark.MaxFee, error) {
	hasSatPerVbyte := satPerVbyte > 0
	hasLeeway := recommendedFeeLeeway > 0
	hasFeeSat := feeSat > 0

	if hasSatPerVbyte && hasLeeway {
		return nil, fmt.Errorf("cannot specify both sat_per_vbyte and recommended_fee_leeway")
	}

	var onchain breez_sdk_spark.MaxOnchainFee
	var fixedSats *uint64

	switch {
	case hasSatPerVbyte:
		onchain = breez_sdk_spark.MaxOnchainFeeRate{SatPerVbyte: satPerVbyte}
		if hasFeeSat {
			fixedSats = &feeSat
		}
	case hasLeeway:
		onchain = breez_sdk_spark.MaxOnchainFeeNetworkRecommended{LeewaySatPerVbyte: recommendedFeeLeeway}
		if hasFeeSat {
			fixedSats = &feeSat
		}
	case hasFeeSat:
		onchain = breez_sdk_spark.MaxOnchainFeeFixed{Amount: feeSat}
	default:
		if proportionalPpm != nil {
			return nil, fmt.Errorf("proportional_ppm requires fee_sat, sat_per_vbyte or recommended_fee_leeway")
		}
		return nil, nil
	}

	return &breez_sdk_spark.MaxFee{
		Onchain:         onchain,
		ProportionalPpm: proportionalPpm,
		FixedSats:       fixedSats,
	}, nil
}

// --- fetch-claim-deposit-quote ---

func handleFetchClaimDepositQuote(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 2 {
		fmt.Println("Usage: fetch-claim-deposit-quote <txid> <vout>")
		return nil
	}

	txid := args[0]
	vout, err := strconv.ParseUint(args[1], 10, 32)
	if err != nil {
		return fmt.Errorf("invalid vout: %w", err)
	}

	result, err := sdk.FetchClaimDepositQuote(breez_sdk_spark.FetchClaimDepositQuoteRequest{
		Txid: txid,
		Vout: uint32(vout),
	})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- parse ---

func handleParse(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: parse <input>")
		return nil
	}

	result, err := sdk.Parse(args[0])
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- refund-deposit ---

func handleRefundDeposit(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("refund-deposit", flag.ContinueOnError)
	feeSat := fs.Uint64("fee-sat", 0, "Fee in sats (fixed)")
	satPerVbyte := fs.Uint64("sat-per-vbyte", 0, "Fee per vbyte (rate)")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 3 {
		fmt.Println("Usage: refund-deposit <txid> <vout> <destination_address> [--fee-sat N | --sat-per-vbyte N]")
		return nil
	}

	txid := positional[0]
	vout, err := strconv.ParseUint(positional[1], 10, 32)
	if err != nil {
		return fmt.Errorf("invalid vout: %w", err)
	}
	destAddr := positional[2]

	var fee breez_sdk_spark.Fee
	if *feeSat > 0 && *satPerVbyte > 0 {
		fmt.Println("Cannot specify both --fee-sat and --sat-per-vbyte")
		return nil
	} else if *feeSat > 0 {
		fee = breez_sdk_spark.FeeFixed{Amount: *feeSat}
	} else if *satPerVbyte > 0 {
		fee = breez_sdk_spark.FeeRate{SatPerVbyte: *satPerVbyte}
	} else {
		fmt.Println("Must specify either --fee-sat or --sat-per-vbyte")
		return nil
	}

	result, err := sdk.RefundDeposit(breez_sdk_spark.RefundDepositRequest{
		Txid:               txid,
		Vout:               uint32(vout),
		DestinationAddress: destAddr,
		Fee:                fee,
	})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- list-unclaimed-deposits ---

func handleListUnclaimedDeposits(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.ListUnclaimedDeposits(breez_sdk_spark.ListUnclaimedDepositsRequest{})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- buy-bitcoin ---

func handleBuyBitcoin(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("buy-bitcoin", flag.ContinueOnError)
	provider := fs.String("provider", "moonpay", "Provider: moonpay, cashapp, or mtpelerin")
	amountSat := fs.Uint64("amount-sat", 0, "Amount in satoshis")
	amountStr := fs.String("amount", "", "Deliver as USDC on Solana (MoonPay only): USD amount in 6-decimal base units")
	feesIncluded := fs.Bool("fees-included", false, "Deduct the conversion fee from --amount instead of adding it on top")
	sourceAmount := fs.Uint64("source-amount", 0, "Fiat to spend, in whole units of --source-currency (Mt Pelerin only)")
	sourceCurrency := fs.String("source-currency", "", "Currency of --source-amount, such as EUR (Mt Pelerin only)")
	redirectUrl := fs.String("redirect-url", "", "Redirect URL after purchase (MoonPay only)")
	if err := fs.Parse(args); err != nil {
		return err
	}

	if *amountStr != "" && *amountSat > 0 {
		return fmt.Errorf("--amount and --amount-sat are mutually exclusive")
	}
	if *feesIncluded && *amountStr == "" {
		return fmt.Errorf("--fees-included requires --amount")
	}
	if (*sourceAmount > 0) != (*sourceCurrency != "") {
		return fmt.Errorf("--source-amount and --source-currency must be used together")
	}
	if *sourceAmount > 0 && (*amountSat > 0 || *amountStr != "") {
		return fmt.Errorf("--source-amount conflicts with --amount-sat and --amount")
	}

	var req breez_sdk_spark.BuyBitcoinRequest
	switch strings.ToLower(*provider) {
	case "cashapp", "cash_app", "cash-app":
		if *amountSat == 0 {
			return fmt.Errorf("--amount-sat is required when --provider is cashapp")
		}
		req = breez_sdk_spark.BuyBitcoinRequestCashApp{AmountSats: *amountSat}
	case "mtpelerin", "mt_pelerin", "mt-pelerin":
		var mtPelerinAmount breez_sdk_spark.MtPelerinAmount
		switch {
		case *amountSat > 0:
			mtPelerinAmount = breez_sdk_spark.MtPelerinAmountDestination{AmountSats: *amountSat}
		case *sourceAmount > 0:
			mtPelerinAmount = breez_sdk_spark.MtPelerinAmountSource{Amount: *sourceAmount, Currency: *sourceCurrency}
		default:
			return fmt.Errorf("--amount-sat or --source-amount is required when --provider is mtpelerin")
		}
		req = breez_sdk_spark.BuyBitcoinRequestMtPelerin{Amount: mtPelerinAmount}
	default:
		moonpayReq := breez_sdk_spark.BuyBitcoinRequestMoonpay{}
		if *amountStr != "" {
			amount, ok := new(big.Int).SetString(*amountStr, 10)
			if !ok {
				return fmt.Errorf("invalid amount: %s", *amountStr)
			}
			var feeMode *breez_sdk_spark.CrossChainFeeMode
			if *feesIncluded {
				fm := breez_sdk_spark.CrossChainFeeModeFeesIncluded
				feeMode = &fm
			}
			var delivery breez_sdk_spark.MoonpayDelivery = breez_sdk_spark.MoonpayDeliveryCrossChain{
				Amount:  amount,
				FeeMode: feeMode,
			}
			moonpayReq.Delivery = &delivery
		} else if *amountSat > 0 {
			var delivery breez_sdk_spark.MoonpayDelivery = breez_sdk_spark.MoonpayDeliveryBitcoin{AmountSat: amountSat}
			moonpayReq.Delivery = &delivery
		}
		if *redirectUrl != "" {
			moonpayReq.RedirectUrl = redirectUrl
		}
		req = moonpayReq
	}

	result, err := sdk.BuyBitcoin(req)
	if err = liftError(err); err != nil {
		return err
	}
	fmt.Println("Open this URL in a browser to complete the purchase:")
	fmt.Println(result.Url)
	if result.CrossChainInfo != nil {
		fmt.Println("Conversion quote:")
		printValue(result.CrossChainInfo)
	}
	return nil
}

// --- check-lightning-address-available ---

func handleCheckLightningAddress(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: check-lightning-address-available <username>")
		return nil
	}

	available, err := sdk.CheckLightningAddressAvailable(breez_sdk_spark.CheckLightningAddressRequest{
		Username: args[0],
	})
	if err = liftError(err); err != nil {
		return err
	}
	if available {
		fmt.Printf("Username '%s' is available\n", args[0])
	} else {
		fmt.Printf("Username '%s' is NOT available\n", args[0])
	}
	return nil
}

// --- get-lightning-address ---

func handleGetLightningAddress(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.GetLightningAddress()
	if err = liftError(err); err != nil {
		return err
	}
	if result == nil {
		fmt.Println("No lightning address registered")
	} else {
		printValue(result)
	}
	return nil
}

// --- register-lightning-address ---

func handleRegisterLightningAddress(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("register-lightning-address", flag.ContinueOnError)
	description := fs.String("d", "", "Optional description")
	fs.StringVar(description, "description", "", "Optional description")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 1 {
		fmt.Println("Usage: register-lightning-address <username> [-d <description>]")
		return nil
	}

	req := breez_sdk_spark.RegisterLightningAddressRequest{
		Username: positional[0],
	}
	if *description != "" {
		req.Description = description
	}

	result, err := sdk.RegisterLightningAddress(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- authorize-lightning-address-transfer ---

func handleAuthorizeLightningAddressTransfer(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: authorize-lightning-address-transfer <transferee_pubkey>")
		return nil
	}

	result, err := sdk.AuthorizeLightningAddressTransfer(breez_sdk_spark.AuthorizeTransferRequest{
		TransfereePubkey: args[0],
	})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- claim-lightning-address-transfer ---

func handleClaimLightningAddressTransfer(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("claim-lightning-address-transfer", flag.ContinueOnError)
	fromPubkey := fs.String("from-pubkey", "", "Current owner's identity public key")
	fromSignature := fs.String("from-signature", "", "Current owner's authorization signature")
	fromDomain := fs.String("from-domain", "", "Lightning address domain the authorization is for")
	fromTimestamp := fs.Uint64("from-timestamp", 0, "When the authorization was produced (seconds since the Unix epoch)")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 1 || *fromPubkey == "" || *fromSignature == "" || *fromDomain == "" || *fromTimestamp == 0 {
		fmt.Println("Usage: claim-lightning-address-transfer <username> [<description>] --from-pubkey <pubkey> --from-signature <signature> --from-domain <domain> --from-timestamp <secs>")
		return nil
	}

	req := breez_sdk_spark.ClaimTransferRequest{
		Authorization: breez_sdk_spark.TransferAuthorization{
			Username:  positional[0],
			Pubkey:    *fromPubkey,
			Signature: *fromSignature,
			Domain:    *fromDomain,
			Timestamp: *fromTimestamp,
		},
	}
	if len(positional) > 1 {
		description := positional[1]
		req.Description = &description
	}

	result, err := sdk.ClaimLightningAddressTransfer(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- delete-lightning-address ---

func handleDeleteLightningAddress(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	if err := liftError(sdk.DeleteLightningAddress()); err != nil {
		return err
	}
	fmt.Println("Lightning address deleted")
	return nil
}

// --- list-fiat-currencies ---

func handleListFiatCurrencies(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.ListFiatCurrencies()
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- list-fiat-rates ---

func handleListFiatRates(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.ListFiatRates()
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- recommended-fees ---

func handleRecommendedFees(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.RecommendedFees()
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- get-tokens-metadata ---

func handleGetTokensMetadata(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	if len(args) < 1 {
		fmt.Println("Usage: get-tokens-metadata <token_id> [<token_id2> ...]")
		return nil
	}

	result, err := sdk.GetTokensMetadata(breez_sdk_spark.GetTokensMetadataRequest{
		TokenIdentifiers: args,
	})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- fetch-conversion-limits ---

func handleFetchConversionLimits(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("fetch-conversion-limits", flag.ContinueOnError)
	fromBitcoin := fs.Bool("f", false, "Convert from bitcoin to token")
	fs.BoolVar(fromBitcoin, "from-bitcoin", false, "Convert from bitcoin to token")
	if err := fs.Parse(args); err != nil {
		return err
	}

	positional := fs.Args()
	if len(positional) < 1 {
		fmt.Println("Usage: fetch-conversion-limits [-f/--from-bitcoin] <token_identifier>")
		return nil
	}
	tokenId := positional[0]

	var convType breez_sdk_spark.ConversionType
	if *fromBitcoin {
		convType = breez_sdk_spark.ConversionTypeFromBitcoin{}
	} else {
		convType = breez_sdk_spark.ConversionTypeToBitcoin{FromTokenIdentifier: tokenId}
	}

	req := breez_sdk_spark.FetchConversionLimitsRequest{
		ConversionType: convType,
	}
	if *fromBitcoin {
		req.TokenIdentifier = &tokenId
	}

	result, err := sdk.FetchConversionLimits(req)
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- get-user-settings ---

func handleGetUserSettings(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := sdk.GetUserSettings()
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// --- set-user-settings ---

func handleSetUserSettings(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, args []string) error {
	fs := flag.NewFlagSet("set-user-settings", flag.ContinueOnError)
	privateMode := fs.String("p", "", "Enable spark private mode (true/false)")
	fs.StringVar(privateMode, "private", "", "Enable spark private mode (true/false)")
	masterKey := fs.String("m", "", "Hex encoded public key for master identity")
	fs.StringVar(masterKey, "master-key", "", "Hex encoded public key for master identity")
	clearMasterKey := fs.Bool("clear-master-key", false, "Remove the wallet's designated master identity")
	if err := fs.Parse(args); err != nil {
		return err
	}

	if *masterKey != "" && *clearMasterKey {
		return fmt.Errorf("cannot specify both --master-key and --clear-master-key")
	}

	req := breez_sdk_spark.UpdateUserSettingsRequest{}
	if *privateMode != "" {
		val := *privateMode == "true"
		req.SparkPrivateModeEnabled = &val
	}

	if *masterKey != "" {
		var mk breez_sdk_spark.SparkMasterIdentityPublicKey = breez_sdk_spark.SparkMasterIdentityPublicKeySet{
			PublicKey: *masterKey,
		}
		req.SparkMasterIdentityPublicKey = &mk
	} else if *clearMasterKey {
		var mk breez_sdk_spark.SparkMasterIdentityPublicKey = breez_sdk_spark.SparkMasterIdentityPublicKeyUnset{}
		req.SparkMasterIdentityPublicKey = &mk
	}

	if err := liftError(sdk.UpdateUserSettings(req)); err != nil {
		return err
	}
	fmt.Println("User settings updated")
	return nil
}

// --- get-spark-status ---

func handleGetSparkStatus(sdk *breez_sdk_spark.BreezSdk, _ *readline.Instance, _ []string) error {
	result, err := breez_sdk_spark.GetSparkStatus(breez_sdk_spark.GetSparkStatusRequest{})
	if err = liftError(err); err != nil {
		return err
	}
	printValue(result)
	return nil
}

// ---------------------------------------------------------------------------
// selectCrossChainRoute — fetch routes and prompt the user to pick one
// ---------------------------------------------------------------------------

func selectCrossChainRoute(sdk *breez_sdk_spark.BreezSdk, rl *readline.Instance, filter breez_sdk_spark.CrossChainRouteFilter) (breez_sdk_spark.CrossChainRoutePair, error) {
	routes, err := sdk.GetCrossChainRoutes(filter)
	if err = liftError(err); err != nil {
		return breez_sdk_spark.CrossChainRoutePair{}, err
	}
	if len(routes) == 0 {
		return breez_sdk_spark.CrossChainRoutePair{}, fmt.Errorf("no cross-chain routes available")
	}

	if len(routes) == 1 {
		route := routes[0]
		fmt.Printf("Auto-selected route: %s on %s%s [%v]%s\n",
			route.Asset, route.Chain, maybeTruncateAddress(route.ContractAddress), route.Provider,
			requestedAmountLabel(route))
		return route, nil
	}

	fmt.Println("Available cross-chain routes:")
	for i, route := range routes {
		fmt.Printf("  %d. %s on %s%s [%v]%s\n",
			i+1, route.Asset, route.Chain, maybeTruncateAddress(route.ContractAddress), route.Provider,
			requestedAmountLabel(route))
	}

	line, err := readlinePrompt(rl, "Select route: ")
	if err != nil {
		return breez_sdk_spark.CrossChainRoutePair{}, err
	}
	choice, err := strconv.Atoi(strings.TrimSpace(line))
	if err != nil {
		return breez_sdk_spark.CrossChainRoutePair{}, fmt.Errorf("invalid selection")
	}
	idx := choice - 1
	if idx < 0 || idx >= len(routes) {
		return breez_sdk_spark.CrossChainRoutePair{}, fmt.Errorf("selection out of range")
	}
	return routes[idx], nil
}

func maybeTruncateAddress(addr *string) string {
	if addr == nil {
		return ""
	}
	c := *addr
	if len(c) > 12 {
		return fmt.Sprintf(" (%s...%s)", c[:6], c[len(c)-6:])
	}
	return fmt.Sprintf(" (%s)", c)
}

func requestedAmountLabel(route breez_sdk_spark.CrossChainRoutePair) string {
	if route.RequestedAmount != nil && *route.RequestedAmount != nil {
		return fmt.Sprintf(", requests %v base units", *route.RequestedAmount)
	}
	return ""
}

// ---------------------------------------------------------------------------
// readPaymentOptions — interactive fee/option selection
// ---------------------------------------------------------------------------

func readPaymentOptions(paymentMethod breez_sdk_spark.SendPaymentMethod, rl *readline.Instance) (*breez_sdk_spark.SendPaymentOptions, error) {
	switch pm := paymentMethod.(type) {
	case breez_sdk_spark.SendPaymentMethodBitcoinAddress:
		feeQuote := pm.FeeQuote
		fastFee := feeQuote.SpeedFast.UserFeeSat + feeQuote.SpeedFast.L1BroadcastFeeSat
		mediumFee := feeQuote.SpeedMedium.UserFeeSat + feeQuote.SpeedMedium.L1BroadcastFeeSat
		slowFee := feeQuote.SpeedSlow.UserFeeSat + feeQuote.SpeedSlow.L1BroadcastFeeSat
		fmt.Println("Please choose payment fee:")
		fmt.Printf("1. Fast: %d sats\n", fastFee)
		fmt.Printf("2. Medium: %d sats\n", mediumFee)
		fmt.Printf("3. Slow: %d sats\n", slowFee)
		line, err := readlineWithDefault(rl, "Choose (1/2/3): ", "1")
		if err != nil {
			return nil, err
		}
		var speed breez_sdk_spark.OnchainConfirmationSpeed
		switch strings.TrimSpace(line) {
		case "1":
			speed = breez_sdk_spark.OnchainConfirmationSpeedFast
		case "2":
			speed = breez_sdk_spark.OnchainConfirmationSpeedMedium
		case "3":
			speed = breez_sdk_spark.OnchainConfirmationSpeedSlow
		default:
			return nil, fmt.Errorf("invalid confirmation speed")
		}
		var opts breez_sdk_spark.SendPaymentOptions = breez_sdk_spark.SendPaymentOptionsBitcoinAddress{
			ConfirmationSpeed: speed,
		}
		return &opts, nil

	case breez_sdk_spark.SendPaymentMethodBolt11Invoice:
		completionTimeout := uint32(0)
		if pm.SparkTransferFeeSats != nil {
			fmt.Println("Choose payment option:")
			fmt.Printf("1. Spark transfer fee: %d sats\n", *pm.SparkTransferFeeSats)
			fmt.Printf("2. Lightning fee: %d sats\n", pm.LightningFeeSats)
			line, err := readlineWithDefault(rl, "Choose (1/2): ", "1")
			if err != nil {
				return nil, err
			}
			if strings.TrimSpace(line) == "1" {
				var opts breez_sdk_spark.SendPaymentOptions = breez_sdk_spark.SendPaymentOptionsBolt11Invoice{
					PreferSpark:           true,
					CompletionTimeoutSecs: &completionTimeout,
				}
				return &opts, nil
			}
		}
		var opts breez_sdk_spark.SendPaymentOptions = breez_sdk_spark.SendPaymentOptionsBolt11Invoice{
			PreferSpark:           false,
			CompletionTimeoutSecs: &completionTimeout,
		}
		return &opts, nil

	case breez_sdk_spark.SendPaymentMethodSparkAddress:
		// HTLC options are only valid for Bitcoin payments, not token payments
		if pm.TokenIdentifier != nil {
			return nil, nil
		}

		line, err := readlineWithDefault(rl, "Do you want to create an HTLC transfer? (y/n): ", "n")
		if err != nil {
			return nil, err
		}
		if strings.ToLower(strings.TrimSpace(line)) != "y" {
			return nil, nil
		}

		paymentHashLine, err := readlinePrompt(rl, "Please enter the HTLC payment hash (hex string) or leave empty to generate a new preimage and associated hash: ")
		if err != nil {
			return nil, err
		}
		paymentHash := strings.TrimSpace(paymentHashLine)
		if paymentHash == "" {
			preimageBytes := make([]byte, 32)
			if _, err := cryptorand.Read(preimageBytes); err != nil {
				return nil, fmt.Errorf("failed to generate preimage: %w", err)
			}
			preimage := hex.EncodeToString(preimageBytes)
			hashBytes := sha256.Sum256(preimageBytes)
			paymentHash = hex.EncodeToString(hashBytes[:])

			fmt.Printf("Generated preimage: %s\n", preimage)
			fmt.Printf("Associated payment hash: %s\n", paymentHash)
		}

		expiryLine, err := readlinePrompt(rl, "Please enter the HTLC expiry duration in seconds: ")
		if err != nil {
			return nil, err
		}
		expiryDurationSecs, err := strconv.ParseUint(strings.TrimSpace(expiryLine), 10, 64)
		if err != nil {
			return nil, fmt.Errorf("invalid expiry duration: %w", err)
		}

		htlcOptions := breez_sdk_spark.SparkHtlcOptions{
			PaymentHash:        paymentHash,
			ExpiryDurationSecs: expiryDurationSecs,
		}
		var opts breez_sdk_spark.SendPaymentOptions = breez_sdk_spark.SendPaymentOptionsSparkAddress{
			HtlcOptions: &htlcOptions,
		}
		return &opts, nil
	}

	return nil, nil
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// readlineWithDefault reads a line with a prompt, returning defaultVal if input is empty.
func readlineWithDefault(rl *readline.Instance, prompt, defaultVal string) (string, error) {
	rl.SetPrompt(prompt)
	line, err := rl.Readline()
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(line) == "" {
		return defaultVal, nil
	}
	return line, nil
}

// readlinePrompt reads a line with a custom prompt.
func readlinePrompt(rl *readline.Instance, prompt string) (string, error) {
	rl.SetPrompt(prompt)
	return rl.Readline()
}

func stringOrDefault(s *string, def string) string {
	if s != nil && *s != "" {
		return *s
	}
	return def
}

// stringSliceFlag implements flag.Value for a comma-separated list of strings.
type stringSliceFlag []string

func (s *stringSliceFlag) String() string {
	return strings.Join(*s, ",")
}

func (s *stringSliceFlag) Set(value string) error {
	for _, v := range strings.Split(value, ",") {
		v = strings.TrimSpace(v)
		if v != "" {
			*s = append(*s, v)
		}
	}
	return nil
}

func parsePaymentTypes(values []string) []breez_sdk_spark.PaymentType {
	var result []breez_sdk_spark.PaymentType
	for _, v := range values {
		switch strings.ToLower(v) {
		case "send":
			result = append(result, breez_sdk_spark.PaymentTypeSend)
		case "receive":
			result = append(result, breez_sdk_spark.PaymentTypeReceive)
		}
	}
	return result
}

func parsePaymentStatuses(values []string) []breez_sdk_spark.PaymentStatus {
	var result []breez_sdk_spark.PaymentStatus
	for _, v := range values {
		switch strings.ToLower(v) {
		case "pending":
			result = append(result, breez_sdk_spark.PaymentStatusPending)
		case "completed":
			result = append(result, breez_sdk_spark.PaymentStatusCompleted)
		case "failed":
			result = append(result, breez_sdk_spark.PaymentStatusFailed)
		}
	}
	return result
}

func parseAssetFilter(value string) breez_sdk_spark.AssetFilter {
	lower := strings.ToLower(value)
	if lower == "bitcoin" {
		return breez_sdk_spark.AssetFilterBitcoin{}
	}
	if strings.HasPrefix(lower, "token:") {
		tokenId := value[6:]
		return breez_sdk_spark.AssetFilterToken{TokenIdentifier: &tokenId}
	}
	if lower == "token" {
		return breez_sdk_spark.AssetFilterToken{}
	}
	return nil
}

func parseSparkHtlcStatuses(values []string) []breez_sdk_spark.SparkHtlcStatus {
	var result []breez_sdk_spark.SparkHtlcStatus
	for _, v := range values {
		switch strings.ToLower(v) {
		case "waitingforpreimage":
			result = append(result, breez_sdk_spark.SparkHtlcStatusWaitingForPreimage)
		case "preimageshared":
			result = append(result, breez_sdk_spark.SparkHtlcStatusPreimageShared)
		case "returned":
			result = append(result, breez_sdk_spark.SparkHtlcStatusReturned)
		}
	}
	return result
}

func parseTokenTransactionType(value string) *breez_sdk_spark.TokenTransactionType {
	switch strings.ToLower(value) {
	case "mint":
		t := breez_sdk_spark.TokenTransactionType(breez_sdk_spark.TokenTransactionTypeMint)
		return &t
	case "burn":
		t := breez_sdk_spark.TokenTransactionType(breez_sdk_spark.TokenTransactionTypeBurn)
		return &t
	case "transfer":
		t := breez_sdk_spark.TokenTransactionType(breez_sdk_spark.TokenTransactionTypeTransfer)
		return &t
	}
	return nil
}

func serviceFeeDenomination(asset *string, decimals *uint32) string {
	if asset == nil {
		return "sats"
	}
	if decimals != nil {
		return fmt.Sprintf("%s (%d decimals)", *asset, *decimals)
	}
	return *asset
}
