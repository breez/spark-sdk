# Converting tokens

Token conversion enables payments to be made without holding the required asset by converting on-the-fly between Bitcoin and tokens through Flashnet Orchestra.

Token conversion is available on mainnet only: on other networks, preparing a payment that converts fails with `SdkError.InvalidInput`.

On mainnet, the token that can be converted is <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>. Preparing a payment that converts any other token fails with `SdkError.InvalidInput`, naming the tokens that can be converted.

Each conversion has a minimum of about USD 0.80 (see [fetching conversion limits](#fetching-conversion-limits) for the current values), and its fee has a fixed minimum, so small conversions cost proportionally more. Token amounts are delivered in whole cents. Conversions also carry your [partner fee](./cross_chain_partner_fees.md) when you have set one.

## Fetching conversion limits

Before performing a conversion, you can fetch the minimum amounts required for the conversion. The limits depend on the conversion direction:

- **Bitcoin to token**: Minimum Bitcoin amount (in satoshis) and minimum token amount to receive (in token base units)
- **Token to Bitcoin**: Minimum token amount (in token base units) and minimum Bitcoin amount to receive (in satoshis)

```kotlin
try {
    // Fetch limits for converting Bitcoin to a token
    val fromBitcoinResponse = sdk.fetchConversionLimits(
        FetchConversionLimitsRequest(
            conversionType = ConversionType.FromBitcoin,
            tokenIdentifier = "<token identifier>"
        )
    )

    if (fromBitcoinResponse.minFromAmount != null) {
        println("Minimum BTC to convert: ${fromBitcoinResponse.minFromAmount} sats")
    }
    if (fromBitcoinResponse.minToAmount != null) {
        println("Minimum tokens to receive: ${fromBitcoinResponse.minToAmount} base units")
    }

    // Fetch limits for converting a token to Bitcoin
    val toBitcoinResponse = sdk.fetchConversionLimits(
        FetchConversionLimitsRequest(
            conversionType = ConversionType.ToBitcoin(
                fromTokenIdentifier = "<token identifier>"
            ),
            tokenIdentifier = null
        )
    )

    if (toBitcoinResponse.minFromAmount != null) {
        println("Minimum tokens to convert: ${toBitcoinResponse.minFromAmount} base units")
    }
    if (toBitcoinResponse.minToAmount != null) {
        println("Minimum BTC to receive: ${toBitcoinResponse.minToAmount} sats")
    }
} catch (e: Exception) {
    // handle error
}
```



**Developer note**

Amounts are denominated in satoshis for Bitcoin (1 BTC = 100,000,000 sats) and in token base units for tokens. Token base units depend on the token's decimal specification.

## Converting Bitcoin to tokens

Token conversion enables payments of tokens like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a> to be made without holding the token, but instead using Bitcoin.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the Bitcoin amount needed to be converted into the token, convert Bitcoin into that token amount, and then finally complete the payment.

```kotlin
try {
    val paymentRequest = "<spark address or invoice>"
    // Token identifier must match the invoice in case it specifies one.
    val tokenIdentifier = "<token identifier>"
    // Set the amount of tokens you wish to send (in token base units).
    // Kotlin MPP (BigInteger from com.ionspin.kotlin.bignum.integer)
    val amount = BigInteger.fromLong(1_000L)
    // Android (BigInteger from java.math)
    // val amount = BigInteger.valueOf(1_000L)
    // Set to use Bitcoin funds to pay via conversion
    val optionalMaxSlippageBps = 50u
    val optionalCompletionTimeoutSecs = 30u
    val conversionOptions = ConversionOptions(
        conversionType = ConversionType.FromBitcoin,
        maxSlippageBps = optionalMaxSlippageBps,
        completionTimeoutSecs = optionalCompletionTimeoutSecs
    )

    val prepareResponse =
        sdk.prepareSendPayment(
            PrepareSendPaymentRequest(
                paymentRequest = PaymentRequest.Input(input = paymentRequest),
                amount = amount,
                tokenIdentifier = tokenIdentifier,
                conversionOptions = conversionOptions,
                feePolicy = null,
            )
        )

    // If the fees are acceptable, continue to send the token payment
    prepareResponse.conversionEstimate?.let { conversionEstimate ->
        println(
            "Estimated conversion: ${conversionEstimate.amountIn} token units " +
                "→ ${conversionEstimate.amountOut} sats"
        )
        println("Estimated conversion fee: ${conversionEstimate.fee} token units")
    }
} catch (e: Exception) {
    // handle error
}
```



**Developer note**

When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, the send fails before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.

**Developer note**

The conversion may result in some token balance remaining in the wallet after the payment is sent. This remaining balance is to account for slippage in the conversion.

## Converting tokens to Bitcoin

Token conversion also enables Bitcoin payments to be made without holding the required Bitcoin, but instead using a supported token asset like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the amount needed to be converted into Bitcoin, convert the token into that Bitcoin amount, and then finally complete the payment.

```kotlin
val paymentRequest = "<payment request>"
// Set to use token funds to pay via conversion
val optionalMaxSlippageBps = 50u
val optionalCompletionTimeoutSecs = 30u
val conversionOptions = ConversionOptions(
    conversionType = ConversionType.ToBitcoin(
        "<token identifier>"
    ),
    maxSlippageBps = optionalMaxSlippageBps,
    completionTimeoutSecs = optionalCompletionTimeoutSecs
)

try {
    val req = PrepareSendPaymentRequest(
        paymentRequest = PaymentRequest.Input(input = paymentRequest),
        amount = null,
        tokenIdentifier = null,
        conversionOptions = conversionOptions,
        feePolicy = null,
    )
    val prepareResponse = sdk.prepareSendPayment(req)

    // If the fees are acceptable, continue to create the Send Payment
    prepareResponse.conversionEstimate?.let { conversionEstimate ->
        // Log.v("Breez", "Estimated conversion: ${conversionEstimate.amountIn}
        // token units → ${conversionEstimate.amountOut} sats")
        // Log.v("Breez", "Estimated conversion fee: ${conversionEstimate.fee} token units")
    }
} catch (e: Exception) {
    // handle error
}
```



**Developer note**

When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, a send of an amount in sats, or a USDC/USDT send with fees on top, can fail before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.

**Developer note**

The conversion may result in some Bitcoin remaining in the wallet after the payment is sent. This remaining Bitcoin is to account for slippage in the conversion.

## Converting your own balance

To convert between Bitcoin and a token without paying anyone, send the payment to your own Spark address, from `receivePayment` with `ReceivePaymentMethod.SparkAddress`. Prepare it as shown above, setting the `conversionOptions`:

- **Bitcoin to a token**: set the `tokenIdentifier` and the token `amount` to receive, with `ConversionType.FromBitcoin`.
- **A token to Bitcoin**: set the `amount` in sats to receive, with `ConversionType.ToBitcoin` naming the token to convert from.

The SDK runs the conversion and makes no further payment. The payment list shows one receive for the converted amount, and `sendPayment` returns the same receive. Its `conversionDetails` describe the conversion, with the amount spent on the `from` side. See [conversion details](./stable_balance.md#conversion-details) for the fields. The payment that funded the conversion is nested under the receive and is not listed on its own.

The receive raises the usual payment events. Its first events can lack `conversionInfo` and `conversionDetails`, which then follow in a `SdkEvent.PaymentMetadataUpdated` for the same payment. Its `conversionInfo` is an `ConversionInfo.Amm` with the `purpose` `ConversionPurpose.SelfTransfer`, which tells it apart from a payment someone sent you.

With [Stable Balance](./stable_balance.md) active, sats received this way are converted back to the stablecoin once your sats balance exceeds the configured threshold, as with any other payment you receive.
