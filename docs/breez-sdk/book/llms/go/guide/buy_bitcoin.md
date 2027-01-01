# Buying Bitcoin

The Breez SDK allows users to purchase Bitcoin through external providers. Three providers are currently supported: **MoonPay**, **CashApp** and **Mt Pelerin**. The user is directed to a provider URL in their browser (or the CashApp app) to complete the purchase, and the funds are deposited directly into their wallet. Buying Bitcoin is only available on mainnet.

## MoonPay

MoonPay supports fiat purchases via credit card, Apple Pay, Google Pay, and other payment methods. The request's `Delivery` chooses how the purchase is delivered: as Bitcoin to an on-chain deposit address, or as USDC on Solana. Left unset, it is delivered as Bitcoin. Either way, the SDK returns a URL to open in a browser, where the user completes the purchase.

### Bitcoin delivery

MoonPay sends Bitcoin to an **on-chain deposit address**. The amount is optional. When set, it prefills the purchase.

```go
// Optionally, prefill the purchase amount
optionalAmountSat := uint64(100_000)
// Optionally, set a redirect URL for after the purchase is completed
optionalRedirectUrl := "https://example.com/purchase-complete"

var delivery breez_sdk_spark.MoonpayDelivery = breez_sdk_spark.MoonpayDeliveryBitcoin{
	AmountSat: &optionalAmountSat,
}
request := breez_sdk_spark.BuyBitcoinRequestMoonpay{
	Delivery:    &delivery,
	RedirectUrl: &optionalRedirectUrl,
}

response, err := sdk.BuyBitcoin(request)
if err != nil {
	return err
}

log.Printf("Open this URL in a browser to complete the purchase:")
log.Printf("%v", response.Url)
```



### USDC on Solana delivery

MoonPay sends **USDC on Solana**, which settles much faster than on-chain Bitcoin. The USDC is converted on arrival and received as a Spark payment: as the token when a [stable balance](./stable_balance.md) is active, otherwise as Bitcoin. This requires [USDC/USDT receives](./config.md#usdc-usdt) to be enabled with `CrossChainConfig`.

The `Amount` is in USD at 6 decimals, so `1_000_000` is $1. By default this is the amount received, and the conversion fee is added on top of what MoonPay buys. With `FeeMode` set to `CrossChainFeeModeFeesIncluded` the amount is what MoonPay buys and the fee is deducted from it.

```go
// USD amount to receive, in 6-decimal base units ($50)
amount := new(big.Int).SetInt64(50_000_000)

var delivery breez_sdk_spark.MoonpayDelivery = breez_sdk_spark.MoonpayDeliveryCrossChain{
	Amount:  amount,
	FeeMode: nil,
}
request := breez_sdk_spark.BuyBitcoinRequestMoonpay{
	Delivery:    &delivery,
	RedirectUrl: nil,
}

response, err := sdk.BuyBitcoin(request)
if err != nil {
	return err
}

log.Printf("Open this URL in a browser to complete the purchase:")
log.Printf("%v", response.Url)

if info := response.CrossChainInfo; info != nil {
	log.Printf("USDC to buy: %v", info.DepositAmount)
	log.Printf(
		"Expected to receive: %v %s",
		info.ExpectedReceivedAmount, info.DestinationAsset,
	)
	log.Printf("Conversion fee: %v", info.ServiceFeeAmount)
}
```



The response's `CrossChainInfo` describes the quote. Use it to show the user how much USDC MoonPay buys (`DepositAmount`), what they can expect to receive (`ExpectedReceivedAmount` in `DestinationAsset`), and the conversion fee (`ServiceFeeAmount`). MoonPay's own fees are shown in its checkout. The incoming payment's `ConversionInfo` carries the same `QuoteId`, so it can be matched to the purchase.

These figures are estimates. The amount is a prefill the user can change in MoonPay, and a purchase completed after the quote expires is converted at the live rate. See [Quote expiry](./cross_chain.md#quote-expiry-1). MoonPay also enforces its own minimum order, which the user sees in the checkout.

**Developer note**

MoonPay supports Apple Pay and Google Pay, but these payment methods will not work inside an iframe or standard web view. To ensure compatibility:

- **iOS**: Open the URL using <code>SFSafariViewController</code>.
- **Android**: Open the URL using <a href="https://developer.chrome.com/docs/android/custom-tabs" target="_blank">Chrome Custom Tabs</a>.
- **Desktop**: Apple Pay requires Safari; Google Pay requires Chrome.

## CashApp

CashApp pays a **Lightning (bolt11) invoice** for the purchase. The caller specifies the amount in satoshis the wallet receives; the SDK gets a bolt11 invoice from a conversion provider and returns a CashApp deep link (`cash.app/launch/lightning/...`) that opens CashApp so the user can complete payment. The invoice asks for that amount plus the provider's fee. Once paid, the provider delivers the funds to the wallet over Spark. If it can't, it refunds the payment to the wallet's [Lightning address](./receive_lnurl_pay.md) when one is registered. The response's `CrossChainInfo` holds the invoice amount (`DepositAmount`), the amount the wallet receives (`ExpectedReceivedAmount`) and the fee (`ServiceFeeAmount`).

**Approval required**

Buying Bitcoin through CashApp is available to approved partners only. To request approval, email <a href="mailto:contact@breez.technology">contact@breez.technology</a> with your API key's email address and a description of your product.

**CashApp link paused**

CashApp has temporarily paused its `cash.app/launch/lightning` link. Until it is back, don't open the returned `Url` or render it as a QR code. Show the Lightning invoice instead, as a QR code to scan in CashApp or as text to paste there. The invoice is the `DepositAddress` of the response's `CrossChainInfo`.

**Developer note**

The amount is <strong>required</strong>. With an amountless invoice, Cash App only lets the payer fund from their existing Cash App BTC balance. When the invoice carries an amount, Cash App opens up funding via fiat balance and debit card.

CashApp needs [background tasks](./config.md#background-tasks-enabled), which track the order until its funds arrive. With `BackgroundTasksEnabled` set to `false`, as in the [multi-user server configuration](./server_mode.md), `BuyBitcoin` returns an error for CashApp.

To initiate a Bitcoin purchase via CashApp:

```go
// Cash App requires the amount to be specified up front.
amountSats := uint64(50_000)

request := breez_sdk_spark.BuyBitcoinRequestCashApp{
	AmountSats: amountSats,
}

response, err := sdk.BuyBitcoin(request)
if err != nil {
	return err
}

log.Printf("Open this URL in Cash App to complete the purchase:")
log.Printf("%v", response.Url)
```



The returned URL is a CashApp universal link (`https://cash.app/launch/lightning/<bolt11>`). On devices with CashApp installed it opens the app directly; otherwise it falls back to the CashApp website.

### Recommended UX

1. Collect a non-zero amount before calling `BuyBitcoin`.
2. On mobile, redirect to the returned URL. On desktop, render it as a QR code and dismiss it once the purchase arrives.

### Detecting the payment

The purchase arrives as an incoming Spark payment, not as a payment of the returned invoice. Its `ConversionInfo` is an `ConversionInfoOrchestra` whose `QuoteId` is the `QuoteId` of the response's `CrossChainInfo`. The `SdkEventPaymentSucceeded` event carrying that payment means the purchase was received. A later `SdkEventPaymentMetadataUpdated` adds the delivered amount once the provider confirms the order. See [Status lifecycle](./cross_chain.md#status-lifecycle).

If the provider can't deliver, a `SdkEventPaymentFailed` event reports a failed payment whose `ConversionInfo` carries the same `QuoteId`. A refund to the Lightning address arrives separately, as its own incoming payment. See [Refunds and failures](./cross_chain.md#refunds-and-failures).

### Popup blockers on the web

On web, `window.open()` called after `await sdk.buyBitcoin(...)` is typically blocked by mobile browsers and PWAs because it falls outside the original user gesture. Pre-open a blank tab synchronously inside the click handler, then navigate it once the URL is ready:

```javascript
// Open a placeholder tab during the user gesture so the browser
// allows it; we navigate it once the SDK returns.
const newTab = window.open('', '_blank');

// Generate the Cash App invoice for the chosen amount.
const response = await sdk.buyBitcoin({ type: 'cashApp', amountSats: 50_000 });

// Send the user to Cash App. If the placeholder was blocked, redirect
// the current tab. The OS opens Cash App via the universal link.
if (newTab) {
  newTab.location.href = response.url;
} else {
  window.location.href = response.url;
}
```

### Platform-specific guidance

| Platform | Behavior | Recommendation |
|----------|----------|----------------|
| **Desktop browsers** | Pre-opened tab works reliably; most desktops won't have CashApp installed | Render the CashApp URL as a QR for the user to scan on their phone |
| **Mobile browsers** | `window.open` may be blocked after async | Pre-open a tab (see above); falls back to `location.href` automatically |
| **PWA (standalone)** | `window.open` is almost always blocked | Same-tab redirect via `location.href`; opens system browser, which hands off to CashApp |
| **iOS (native)** | Universal link triggers CashApp if installed | Open via `UIApplication.open()` or `SFSafariViewController` |
| **Android (native)** | Universal link triggers CashApp if installed | Open via `Intent` or <a href="https://developer.chrome.com/docs/android/custom-tabs" target="_blank">Chrome Custom Tabs</a> |

**CashApp availability:** US and UK only (excluding New York State for Bitcoin/Lightning features). CashApp handles region restrictions on their end, so no client-side gating is needed.

## Mt Pelerin

Mt Pelerin sells Bitcoin for fiat and delivers it over Lightning to the wallet's [Lightning address](./receive_lnurl_pay.md), so the wallet needs a registered address: without one, `BuyBitcoin` returns an error. The SDK returns a URL to open in a browser, where the user completes the purchase. The purchase arrives as an incoming Lightning payment.

The amount is required, and the app sets it on one side of the trade. With `MtPelerinAmountDestination`, the app sets the sats Mt Pelerin sends to the wallet. With `MtPelerinAmountSource`, the app sets the fiat the user pays, in whole units of one of the currencies Mt Pelerin sells bitcoin for: AUD, CAD, CHF, CZK, DKK, EUR, GBP, HKD, HUF, JPY, MXN, NOK, NZD, PLN, SEK, SGD, USD or ZAR. For a zero amount or any other currency, `BuyBitcoin` returns an error. Mt Pelerin works out the other side of the trade, and the user can still change the amount in Mt Pelerin's widget. Card, Apple Pay and Google Pay payments only take CHF, EUR, GBP and USD.

```go
// Prefill the sats to buy, or the fiat to spend with a source amount
var amount breez_sdk_spark.MtPelerinAmount = breez_sdk_spark.MtPelerinAmountDestination{
	AmountSats: 100_000,
}

request := breez_sdk_spark.BuyBitcoinRequestMtPelerin{
	Amount: amount,
}

response, err := sdk.BuyBitcoin(request)
if err != nil {
	return err
}

log.Printf("Open this URL in a browser to complete the purchase:")
log.Printf("%v", response.Url)
```



Mt Pelerin only delivers to an address whose owner has proven they control it. The URL carries that proof: a signature by the wallet's identity key, which the Lightning address server confirms to Mt Pelerin. The user therefore doesn't have to prove ownership inside Mt Pelerin. Mt Pelerin learns the wallet's identity public key from the proof.

**Domain approval required**

Mt Pelerin accepts the proof only for Lightning addresses on domains it has approved. To request approval for your domain, email <a href="mailto:contact@breez.technology">contact@breez.technology</a>.
