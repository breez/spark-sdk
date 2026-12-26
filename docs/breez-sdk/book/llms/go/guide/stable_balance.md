# Stable Balance

The stable balance feature enables users to switch between bitcoin and a stablecoin, like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>, protecting against bitcoin price volatility. On receive, sats are automatically converted to the stablecoin. On send, the stablecoin is converted to Bitcoin.

## How it works

When Stable Balance is configured and activated, for example with <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>, the SDK manages conversions in both directions using [token conversions](./token_conversion.md):

- **On receive** — When you receive a payment (Lightning, Spark, or on-chain), the SDK converts the incoming sats to USDB once your sats balance exceeds the configured threshold.
- **On send** — When you send a bitcoin payment and your sats balance is insufficient, the SDK converts USDB back to bitcoin to cover the payment. See [Sending payments with stable balance](#sending-payments-with-stable-balance) for more details.

Your balance remains stable in value, denominated in USD.

## Configuration

To enable stable balance, configure the [stable balance config](./config.md#stable-balance-configuration) when initializing the SDK:

- **Tokens**: The stablecoin to use. Specify its bech32m token identifier for the network (`btkn1…` on mainnet) and a display label. Any other form is rejected when the SDK starts. The label is only for display: the token identifier selects the token. On mainnet the token must be one the SDK can [convert](./token_conversion.md), which is USDB. Activating any other at runtime fails with `SdkErrorInvalidInput`. A token already active when the SDK starts, from the default label or an earlier choice, is not checked, and its conversions fail.
- **Default Active Label**: Optional label to activate by default. If unset, Stable Balance starts deactivated and can be activated at runtime via [user settings](./user_settings.md). A choice made through user settings, including turning Stable Balance off, is remembered and takes precedence over this default.
- **Threshold Sats**: Optional minimum sats balance to trigger automatic conversion. We recommend omitting this to use the conversion limit minimum.
- **Maximum Slippage**: Optional maximum slippage in basis points. We recommend omitting this to use the default of 10 bps (0.1%). On mainnet it must be at least 10 bps, and a lower value is rejected when the SDK starts.

```go
config := breez_sdk_spark.DefaultConfig(breez_sdk_spark.NetworkMainnet)

// Enable stable balance with USDB conversion
defaultActiveLabel := "USDB"
stableBalanceConfig := breez_sdk_spark.StableBalanceConfig{
	Tokens: []breez_sdk_spark.StableBalanceToken{
		{
			Label:           "USDB",
			TokenIdentifier: "btkn1xgrvjwey5ngcagvap2dzzvsy4uk8ua9x69k82dwvt5e7ef9drm9qztux87",
		},
	},
	DefaultActiveLabel: &defaultActiveLabel,
}
config.StableBalanceConfig = &stableBalanceConfig
```



**Developer note**

If the configured `threshold sats` is lower than the minimum amount required by the conversion protocol, the protocol minimum will be used instead. This ensures conversions always meet the minimum requirements.

## Switching Stable Balance mode

You can activate, switch, or deactivate Stable Balance at runtime using the [user settings](./user_settings.md) API. This allows users to choose when to enable Stable Balance and which stablecoin to use.

### Activating Stable Balance

To activate Stable Balance, set the active label to one of the labels defined in your #{{name StableBalanceConfig.tokens}} list:

```go
activeLabel := breez_sdk_spark.StableBalanceActiveLabel(
	breez_sdk_spark.StableBalanceActiveLabelSet{Label: "USDB"},
)
err := sdk.UpdateUserSettings(breez_sdk_spark.UpdateUserSettingsRequest{
	StableBalanceActiveLabel: &activeLabel,
})

if err != nil {
	return err
}
```



When activated, the SDK immediately converts any excess sats balance to the specified token.

### Deactivating Stable Balance

To deactivate Stable Balance, unset the active label:

```go
activeLabel := breez_sdk_spark.StableBalanceActiveLabel(
	breez_sdk_spark.StableBalanceActiveLabelUnset{},
)
err := sdk.UpdateUserSettings(breez_sdk_spark.UpdateUserSettingsRequest{
	StableBalanceActiveLabel: &activeLabel,
})

if err != nil {
	return err
}
```



When deactivated, the SDK converts any remaining token balance back to Bitcoin. If the app closes before this finishes, it resumes the next time the SDK starts.

### Checking the current mode

You can check which token is currently active using `GetUserSettings`:

```go
userSettings, err := sdk.GetUserSettings()

if err != nil {
	var sdkErr *breez_sdk_spark.SdkError
	if errors.As(err, &sdkErr) {
		// Handle SdkError - can inspect specific variants if needed
		// e.g., switch on sdkErr variant for InsufficientFunds, NetworkError, etc.
	}
	return err
}

log.Printf("User settings: %v", userSettings)
```



The `StableBalanceActiveLabel` field will be unset if Stable Balance is deactivated, or the label of the currently active token.

## Sending payments with stable balance

When your balance is held in a stablecoin, you can still send bitcoin payments. The SDK detects when there's not enough bitcoin balance to cover a payment and sets up the token-to-bitcoin conversion for you.

When you [prepare to send a payment](./send_payment.md#preparing-payments) without specifying conversion options:
1. If you have enough bitcoin balance, no conversion is needed
2. If your bitcoin balance is insufficient, the SDK configures conversion options using your Stable Balance settings (token identifier and slippage)

If the price moves past the maximum slippage before you send, the send can fail before anything is spent. Prepare the payment again to get the new amounts.

For [bitcoin address](./send_payment.md#bitcoin) destinations the prepare response marks its fee quote `IsEstimate` when your bitcoin balance is zero. Any balance at all still gets a real quote. An estimate is always replaced with a real one before the payment goes out.

The same flow extends to [USDC/USDT](./send_payment.md#usdc-usdt): when paying a recipient on USDC or USDT, the SDK spends the user's USDB balance directly when the route accepts USDB as its source, even when the amount is given in sats, priced at the current BTC/USD rate. It converts USDB to bitcoin first only when the route accepts sats alone.

**Developer note**

You can still explicitly specify `conversion options` in your request if you need custom slippage settings or want to override the default behavior.

## Sending entire balance

When Stable Balance is active, you can send your entire balance, both the token balance and any remaining bitcoin, in a single payment.

To send all, provide the full token balance as the amount along with `FeePolicyFeesIncluded` and `ConversionTypeToBitcoin` conversion options. The SDK converts all specified tokens to bitcoin, combines the result with any existing bitcoin balance, and deducts payment fees from the total.

The prepare response returns the estimated total Bitcoin available after conversion, and includes a `ConversionEstimate` with the conversion details.

The same approach works with `PrepareLnurlPay` for [LNURL payments](./lnurl_pay.md).

```go
paymentRequest := "<payment request>"
tokenIdentifier := "<token identifier>"

ensureSynced := false
info, err := sdk.GetInfo(breez_sdk_spark.GetInfoRequest{
	EnsureSynced: &ensureSynced,
})
if err != nil {
	return nil, err
}

tokenBalance, ok := info.TokenBalances[tokenIdentifier]
if !ok {
	return nil, errors.New("token balance not found")
}

conversionOptions := breez_sdk_spark.ConversionOptions{
	ConversionType: breez_sdk_spark.ConversionTypeToBitcoin{
		FromTokenIdentifier: tokenIdentifier,
	},
}
feePolicy := breez_sdk_spark.FeePolicyFeesIncluded

request := breez_sdk_spark.PrepareSendPaymentRequest{
	PaymentRequest:    breez_sdk_spark.PaymentRequestInput{Input: paymentRequest},
	Amount:            &tokenBalance.Balance,
	TokenIdentifier:   &tokenIdentifier,
	ConversionOptions: &conversionOptions,
	FeePolicy:         &feePolicy,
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

// The response amount is the estimated total sats available
// (converted sats + existing sat balance)
log.Printf("Total sats available: %v", response.Amount)

if response.ConversionEstimate != nil {
	log.Printf(
		"Converting %v token units → ~%v sats",
		response.ConversionEstimate.AmountIn,
		response.ConversionEstimate.AmountOut,
	)
	log.Printf("Conversion fee: %v token units", response.ConversionEstimate.Fee)
}
```



**Developer note**

The actual sats received from conversion may differ slightly from the estimate due to price movement. The SDK sends what the conversion delivered plus the bitcoin balance counted at prepare. LNURL payments and USDC/USDT sends use at most the prepared amount, and the rest stays in your balance. If the bitcoin counted at prepare was spent or converted since, the send fails with `SdkErrorInsufficientFunds` before any tokens are converted: prepare the payment again.

## When a conversion fails

If a conversion fails, the SDK emits `SdkEventStableBalanceConversionFailed` and tries again after a growing delay, starting at 30 seconds and doubling up to an hour, rather than on every sync. The delay carries over a restart. A conversion that succeeds, or switching the active token, resets it.

Sats received while a delay is running are not converted on their own. They are converted together with the rest of your sats balance after the delay, once the balance reaches the configured `ThresholdSats`.

If the funds were already sent when the conversion failed, the SDK returns them automatically. The refund appears in the payment list as a receive whose `ConversionDetails` status is `ConversionStatusRefunded`, with the original send nested under it.

## Conversion details

Payments involving token conversions include a `ConversionDetails` field that describes the conversion that took place. This is useful for displaying conversion context in your UI.

### Status

The `Status` field tracks the lifecycle of the conversion:

| Status | Description |
|--------|-------------|
| `ConversionStatusPending` | Conversion is queued or in progress |
| `ConversionStatusCompleted` | Conversion finished successfully |
| `ConversionStatusFailed` | Conversion could not be completed |
| `ConversionStatusRefundNeeded` | Conversion failed and requires a refund |
| `ConversionStatusRefunded` | Failed conversion has been refunded |

### Conversion steps

The `Conversions` field lists the steps of the conversion in the order they ran. On a send, a conversion on Spark comes before a cross-chain step. On a receive, the cross-chain step comes first. A payment lists only the steps it took, and the list can be empty while a conversion is still pending, so use the overall `Status` for its state.

Each step has these fields:

| Field | Description |
|-------|-------------|
| `Provider` | What performed the step: `ConversionProviderAmm` converts between bitcoin and a token on Spark, while `ConversionProviderOrchestra` and `ConversionProviderBoltz` convert across chains |
| `Status` | The status of this step, with the same values as the overall status |
| `From` | The side the funds were converted from |
| `To` | The side the funds were converted to |
| `AmountAdjustment` | Present if the amount was modified before conversion (see [amount adjustments](#amount-adjustments)). Only `ConversionProviderAmm` steps set it |

The `From` and `To` sides each have:

| Field | Description |
|-------|-------------|
| `Chain` | Where the funds are: `ConversionChainSpark`, `ConversionChainLightning`, or `ConversionChainExternal` for another chain, with its `Name` (for example `base`) and, when the provider supplies one, its `ChainId` |
| `Asset` | The asset on this side, described below |
| `Amount` | The amount in base units: sats, or the token's smallest unit |
| `Fee` | The fee charged on this side, in the same units as `Amount` |

Each side's `Asset` has:

| Field | Description |
|-------|-------------|
| `Ticker` | The ticker, such as `BTC`, `USDB` or `USDC`. A ticker can name different assets on different chains, so compare `Identifier` to tell them apart |
| `Identifier` | The Spark token identifier, or the contract or mint address of an asset on another chain. Unset for bitcoin |
| `Decimals` | The decimal places to apply to `Amount` for display: `0` for bitcoin, whose amount is already in sats, and for example `6` for USDC |

### Amount adjustments

The `AmountAdjustment` field is present when the conversion amount was modified before execution:

| Reason | Description |
|--------|-------------|
| `AmountAdjustmentReasonFlooredToMinLimit` | Amount was increased to meet the minimum conversion limit. With a balance under that limit, preparing the payment fails instead |
| `AmountAdjustmentReasonIncreasedToAvoidDust` | Amount was increased to convert the entire remaining balance, avoiding a leftover too small to convert back |

## Related pages

- [Token conversion](./token_conversion.md) - Learn about converting between Bitcoin and tokens
- [Custom configuration](./config.md#stable-balance-configuration) - All configuration options
- [User settings](./user_settings.md) - Getting and updating user settings
- [Handling tokens](./tokens.md) - Working with tokens in the SDK
