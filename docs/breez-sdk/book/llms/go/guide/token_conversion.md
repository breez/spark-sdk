# Converting tokens

Token conversion enables payments to be made without holding the required asset by converting on-the-fly between Bitcoin and tokens through Flashnet Orchestra.

Token conversion is available on mainnet only: on other networks, preparing a payment that converts fails with `SdkErrorInvalidInput`.

On mainnet, the token that can be converted is <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>. Preparing a payment that converts any other token fails with `SdkErrorInvalidInput`, naming the tokens that can be converted.

Each conversion has a minimum of about USD 0.80 (see [fetching conversion limits](#fetching-conversion-limits) for the current values), and its fee has a fixed minimum, so small conversions cost proportionally more. Token amounts are delivered in whole cents. Conversions also carry your [partner fee](./cross_chain_partner_fees.md) when you have set one.

## Fetching conversion limits

Before performing a conversion, you can fetch the minimum amounts required for the conversion. The limits depend on the conversion direction:

- **Bitcoin to token**: Minimum Bitcoin amount (in satoshis) and minimum token amount to receive (in token base units)
- **Token to Bitcoin**: Minimum token amount (in token base units) and minimum Bitcoin amount to receive (in satoshis)

```go
// Fetch limits for converting Bitcoin to a token
tokenIdentifier := "<token identifier>"
fromBitcoinResponse, err := sdk.FetchConversionLimits(breez_sdk_spark.FetchConversionLimitsRequest{
	ConversionType:  breez_sdk_spark.ConversionTypeFromBitcoin{},
	TokenIdentifier: &tokenIdentifier,
})

if err != nil {
	var sdkErr *breez_sdk_spark.SdkError
	if errors.As(err, &sdkErr) {
		// Handle SdkError - can inspect specific variants if needed
		// e.g., switch on sdkErr variant for InsufficientFunds, NetworkError, etc.
	}
	return err
}

if fromBitcoinResponse.MinFromAmount != nil {
	log.Printf("Minimum BTC to convert: %v sats", *fromBitcoinResponse.MinFromAmount)
}
if fromBitcoinResponse.MinToAmount != nil {
	log.Printf("Minimum tokens to receive: %v base units", *fromBitcoinResponse.MinToAmount)
}

// Fetch limits for converting a token to Bitcoin
fromTokenIdentifier := "<token identifier>"
toBitcoinResponse, err := sdk.FetchConversionLimits(breez_sdk_spark.FetchConversionLimitsRequest{
	ConversionType: breez_sdk_spark.ConversionTypeToBitcoin{
		FromTokenIdentifier: fromTokenIdentifier,
	},
	TokenIdentifier: nil,
})

if err != nil {
	var sdkErr *breez_sdk_spark.SdkError
	if errors.As(err, &sdkErr) {
		// Handle SdkError - can inspect specific variants if needed
		// e.g., switch on sdkErr variant for InsufficientFunds, NetworkError, etc.
	}
	return err
}

if toBitcoinResponse.MinFromAmount != nil {
	log.Printf("Minimum tokens to convert: %v base units", *toBitcoinResponse.MinFromAmount)
}
if toBitcoinResponse.MinToAmount != nil {
	log.Printf("Minimum BTC to receive: %v sats", *toBitcoinResponse.MinToAmount)
}
```



**Developer note**

Amounts are denominated in satoshis for Bitcoin (1 BTC = 100,000,000 sats) and in token base units for tokens. Token base units depend on the token's decimal specification.

## Converting Bitcoin to tokens

Token conversion enables payments of tokens like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a> to be made without holding the token, but instead using Bitcoin.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the Bitcoin amount needed to be converted into the token, convert Bitcoin into that token amount, and then finally complete the payment.

```go
paymentRequest := "<spark address or invoice>"
// Token identifier must match the invoice in case it specifies one.
tokenIdentifier := "<token identifier>"
// Set the amount of tokens you wish to send.
amount := new(big.Int).SetInt64(1_000)

// Set to use Bitcoin funds to pay via conversion
optionalMaxSlippageBps := uint32(50)
optionalCompletionTimeoutSecs := uint32(30)
conversionOptions := &breez_sdk_spark.ConversionOptions{
	ConversionType:        breez_sdk_spark.ConversionTypeToBitcoin{},
	MaxSlippageBps:        &optionalMaxSlippageBps,
	CompletionTimeoutSecs: &optionalCompletionTimeoutSecs,
}

prepareResponse, err := sdk.PrepareSendPayment(breez_sdk_spark.PrepareSendPaymentRequest{
	PaymentRequest:    breez_sdk_spark.PaymentRequestInput{Input: paymentRequest},
	Amount:            &amount,
	TokenIdentifier:   &tokenIdentifier,
	ConversionOptions: conversionOptions,
	FeePolicy:         nil,
})

if err != nil {
	var sdkErr *breez_sdk_spark.SdkError
	if errors.As(err, &sdkErr) {
		// Handle SdkError - can inspect specific variants if needed
		// e.g., switch on sdkErr variant for InsufficientFunds, NetworkError, etc.
	}
	return err
}

// If the fees are acceptable, continue to send the token payment
if prepareResponse.ConversionEstimate != nil {
	log.Printf(
		"Estimated conversion: %v token units → %v sats",
		prepareResponse.ConversionEstimate.AmountIn,
		prepareResponse.ConversionEstimate.AmountOut,
	)
	log.Printf("Estimated conversion fee: %v token units", prepareResponse.ConversionEstimate.Fee)
}
```



**Developer note**

When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, the send fails before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.

**Developer note**

The conversion may result in some token balance remaining in the wallet after the payment is sent. This remaining balance is to account for slippage in the conversion.

## Converting tokens to Bitcoin

Token conversion also enables Bitcoin payments to be made without holding the required Bitcoin, but instead using a supported token asset like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the amount needed to be converted into Bitcoin, convert the token into that Bitcoin amount, and then finally complete the payment.

```go
paymentRequest := "<payment request>"
// Set to use token funds to pay via conversion
optionalMaxSlippageBps := uint32(50)
optionalCompletionTimeoutSecs := uint32(30)
conversionOptions := breez_sdk_spark.ConversionOptions{
	ConversionType: breez_sdk_spark.ConversionTypeToBitcoin{
		FromTokenIdentifier: "<token identifier>",
	},
	MaxSlippageBps:        &optionalMaxSlippageBps,
	CompletionTimeoutSecs: &optionalCompletionTimeoutSecs,
}

request := breez_sdk_spark.PrepareSendPaymentRequest{
	PaymentRequest:    breez_sdk_spark.PaymentRequestInput{Input: paymentRequest},
	Amount:            nil,
	TokenIdentifier:   nil,
	ConversionOptions: &conversionOptions,
	FeePolicy:         nil,
}
response, err := sdk.PrepareSendPayment(request)

if err != nil {
	var sdkErr *breez_sdk_spark.SdkError
	if errors.As(err, &sdkErr) {
		// Handle SdkError - can inspect specific variants if needed
		// e.g., switch on sdkErr variant for InsufficientFunds, NetworkError, etc.
	}
	return nil, err
}

// If the fees are acceptable, continue to create the Send Payment
if response.ConversionEstimate != nil {
	log.Printf(
		"Estimated conversion: %v token units → %v sats",
		response.ConversionEstimate.AmountIn,
		response.ConversionEstimate.AmountOut,
	)
	log.Printf("Estimated conversion fee: %v token units", response.ConversionEstimate.Fee)
}
```



**Developer note**

When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, a send of an amount in sats, or a USDC/USDT send with fees on top, can fail before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.

**Developer note**

The conversion may result in some Bitcoin remaining in the wallet after the payment is sent. This remaining Bitcoin is to account for slippage in the conversion.

## Converting your own balance

To convert between Bitcoin and a token without paying anyone, send the payment to your own Spark address, from `ReceivePayment` with `ReceivePaymentMethodSparkAddress`. Prepare it as shown above, setting the `ConversionOptions`:

- **Bitcoin to a token**: set the `TokenIdentifier` and the token `Amount` to receive, with `ConversionTypeFromBitcoin`.
- **A token to Bitcoin**: set the `Amount` in sats to receive, with `ConversionTypeToBitcoin` naming the token to convert from.

The SDK runs the conversion and makes no further payment. The payment list shows one receive for the converted amount, and `SendPayment` returns the same receive. Its `ConversionDetails` describe the conversion, with the amount spent on the `From` side. See [conversion details](./stable_balance.md#conversion-details) for the fields. The payment that funded the conversion is nested under the receive and is not listed on its own.

The receive raises the usual payment events. Its first events can lack `ConversionInfo` and `ConversionDetails`, which then follow in a `SdkEventPaymentMetadataUpdated` for the same payment. Its `ConversionInfo` is an `ConversionInfoAmm` with the `Purpose` `ConversionPurposeSelfTransfer`, which tells it apart from a payment someone sent you.

With [Stable Balance](./stable_balance.md) active, sats received this way are converted back to the stablecoin once your sats balance exceeds the configured threshold, as with any other payment you receive.
