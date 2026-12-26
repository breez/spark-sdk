# Stable Balance

The stable balance feature enables users to switch between bitcoin and a stablecoin, like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>, protecting against bitcoin price volatility. On receive, sats are automatically converted to the stablecoin. On send, the stablecoin is converted to Bitcoin.

## How it works

When Stable Balance is configured and activated, for example with <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>, the SDK manages conversions in both directions using [token conversions](./token_conversion.md):

- **On receive** — When you receive a payment (Lightning, Spark, or on-chain), the SDK converts the incoming sats to USDB once your sats balance exceeds the configured threshold.
- **On send** — When you send a bitcoin payment and your sats balance is insufficient, the SDK converts USDB back to bitcoin to cover the payment. See [Sending payments with stable balance](#sending-payments-with-stable-balance) for more details.

Your balance remains stable in value, denominated in USD.

## Configuration

To enable stable balance, configure the [stable balance config](./config.md#stable-balance-configuration) when initializing the SDK:

- **Tokens**: The stablecoin to use. Specify its bech32m token identifier for the network (`btkn1…` on mainnet) and a display label. Any other form is rejected when the SDK starts. The label is only for display: the token identifier selects the token. On mainnet the token must be one the SDK can [convert](./token_conversion.md), which is USDB. Activating any other at runtime fails with {{#enum SdkError::InvalidInput}}. A token already active when the SDK starts, from the default label or an earlier choice, is not checked, and its conversions fail.
- **Default Active Label**: Optional label to activate by default. If unset, Stable Balance starts deactivated and can be activated at runtime via [user settings](./user_settings.md). A choice made through user settings, including turning Stable Balance off, is remembered and takes precedence over this default.
- **Threshold Sats**: Optional minimum sats balance to trigger automatic conversion. We recommend omitting this to use the conversion limit minimum.
- **Maximum Slippage**: Optional maximum slippage in basis points. We recommend omitting this to use the default of 10 bps (0.1%). On mainnet it must be at least 10 bps, and a lower value is rejected when the SDK starts.

{{#tabs config:stable-balance-config}}

<div class="warning">
<h4>Developer note</h4>

If the configured `threshold sats` is lower than the minimum amount required by the conversion protocol, the protocol minimum will be used instead. This ensures conversions always meet the minimum requirements.

</div>

## Switching Stable Balance mode

You can activate, switch, or deactivate Stable Balance at runtime using the [user settings](./user_settings.md) API. This allows users to choose when to enable Stable Balance and which stablecoin to use.

### Activating Stable Balance

To activate Stable Balance, set the active label to one of the labels defined in your #{{name StableBalanceConfig.tokens}} list:

{{#tabs user_settings:activate-stable-balance}}

When activated, the SDK immediately converts any excess sats balance to the specified token.

### Deactivating Stable Balance

To deactivate Stable Balance, unset the active label:

{{#tabs user_settings:deactivate-stable-balance}}

When deactivated, the SDK converts any remaining token balance back to Bitcoin. If the app closes before this finishes, it resumes the next time the SDK starts.

### Checking the current mode

You can check which token is currently active using {{#name get_user_settings}}:

{{#tabs user_settings:get-user-settings}}

The {{#name stable_balance_active_label}} field will be unset if Stable Balance is deactivated, or the label of the currently active token.

## Sending payments with stable balance

When your balance is held in a stablecoin, you can still send bitcoin payments. The SDK detects when there's not enough bitcoin balance to cover a payment and sets up the token-to-bitcoin conversion for you.

When you [prepare to send a payment](./send_payment.md#preparing-payments) without specifying conversion options:
1. If you have enough bitcoin balance, no conversion is needed
2. If your bitcoin balance is insufficient, the SDK configures conversion options using your Stable Balance settings (token identifier and slippage)

If the price moves past the maximum slippage before you send, the send can fail before anything is spent. Prepare the payment again to get the new amounts.

For [bitcoin address](./send_payment.md#bitcoin) destinations the prepare response marks its fee quote {{#name is_estimate}} when your bitcoin balance is zero. Any balance at all still gets a real quote. An estimate is always replaced with a real one before the payment goes out.

When your [partner fee](./lightning_partner_fees.md) applies to a [BOLT11 invoice](./send_payment.md#bolt11-invoice) without an amount, the sats are only known once the conversion completes, so the Lightning fee is an estimate. The send is quoted again on the converted amount, and fails with [FeesChanged](./errors.md#fees-changed) rather than charge more than the fee shown, scaled to that amount.

The same flow extends to [USDC/USDT](./send_payment.md#usdc-usdt): when paying a recipient on USDC or USDT, the SDK spends the user's USDB balance directly when the route accepts USDB as its source, even when the amount is given in sats, priced at the current BTC/USD rate. It converts USDB to bitcoin first only when the route accepts sats alone.

<div class="warning">
<h4>Developer note</h4>

You can still explicitly specify `conversion options` in your request if you need custom slippage settings or want to override the default behavior.

</div>

## Sending entire balance

When Stable Balance is active, you can send your entire balance, both the token balance and any remaining bitcoin, in a single payment.

To send all, provide the full token balance as the amount along with {{#enum FeePolicy::FeesIncluded}} and {{#enum ConversionType::ToBitcoin}} conversion options. The SDK converts all specified tokens to bitcoin, combines the result with any existing bitcoin balance, and deducts payment fees from the total.

The prepare response returns the estimated total Bitcoin available after conversion, and includes a {{#name conversion_estimate}} with the conversion details. When a partner fee applies to a payment to a Lightning address, the amount sent is sized below the conversion estimate by its slippage allowance, so a little bitcoin may remain in the wallet.

The same approach works with {{#name prepare_lnurl_pay}} for [LNURL payments](./lnurl_pay.md).

{{#tabs send_payment:prepare-send-payment-send-all}}

<div class="warning">
<h4>Developer note</h4>

The actual sats received from conversion may differ slightly from the estimate due to price movement. The SDK sends what the conversion delivered plus the bitcoin balance counted at prepare. LNURL payments and USDC/USDT sends use at most the prepared amount, and the rest stays in your balance. If the bitcoin counted at prepare was spent or converted since, the send fails with {{#enum SdkError::InsufficientFunds}} before any tokens are converted: prepare the payment again.

</div>

## When a conversion fails

If a conversion fails, the SDK emits {{#enum SdkEvent::StableBalanceConversionFailed}} and tries again after a growing delay, starting at 30 seconds and doubling up to an hour, rather than on every sync. The delay carries over a restart. A conversion that succeeds, or switching the active token, resets it.

Sats received while a delay is running are not converted on their own. They are converted together with the rest of your sats balance after the delay, once the balance reaches the configured {{#name threshold_sats}}.

If the funds were already sent when the conversion failed, the SDK returns them automatically. The refund appears in the payment list as a receive whose {{#name conversion_details}} status is {{#enum ConversionStatus::Refunded}}, with the original send nested under it.

## Conversion details

Payments involving token conversions include a {{#name conversion_details}} field that describes the conversion that took place. This is useful for displaying conversion context in your UI.

### Status

The {{#name status}} field tracks the lifecycle of the conversion:

| Status | Description |
|--------|-------------|
| {{#enum ConversionStatus::Pending}} | Conversion is queued or in progress |
| {{#enum ConversionStatus::Completed}} | Conversion finished successfully |
| {{#enum ConversionStatus::Failed}} | Conversion could not be completed |
| {{#enum ConversionStatus::RefundNeeded}} | Conversion failed and requires a refund |
| {{#enum ConversionStatus::Refunded}} | Failed conversion has been refunded |

### Conversion steps

The {{#name conversions}} field lists the steps of the conversion in the order they ran. On a send, a conversion on Spark comes before a cross-chain step. On a receive, the cross-chain step comes first. A payment lists only the steps it took, and the list can be empty while a conversion is still pending, so use the overall {{#name status}} for its state.

Each step has these fields:

| Field | Description |
|-------|-------------|
| {{#name provider}} | What performed the step: {{#enum ConversionProvider::Amm}} converts between bitcoin and a token on Spark, while {{#enum ConversionProvider::Orchestra}} and {{#enum ConversionProvider::Boltz}} convert across chains |
| {{#name status}} | The status of this step, with the same values as the overall status |
| {{#name from}} | The side the funds were converted from |
| {{#name to}} | The side the funds were converted to |
| {{#name amount_adjustment}} | Present if the amount was modified before conversion (see [amount adjustments](#amount-adjustments)). Only {{#enum ConversionProvider::Amm}} steps set it |

The {{#name from}} and {{#name to}} sides each have:

| Field | Description |
|-------|-------------|
| {{#name chain}} | Where the funds are: {{#enum ConversionChain::Spark}}, {{#enum ConversionChain::Lightning}}, or {{#enum ConversionChain::External}} for another chain, with its {{#name name}} (for example `base`) and, when the provider supplies one, its {{#name chain_id}} |
| {{#name asset}} | The asset on this side, described below |
| {{#name amount}} | The amount in base units: sats, or the token's smallest unit |
| {{#name fee}} | The fee charged on this side, in the same units as {{#name amount}} |

Each side's {{#name asset}} has:

| Field | Description |
|-------|-------------|
| {{#name ticker}} | The ticker, such as `BTC`, `USDB` or `USDC`. A ticker can name different assets on different chains, so compare {{#name identifier}} to tell them apart |
| {{#name identifier}} | The Spark token identifier, or the contract or mint address of an asset on another chain. Unset for bitcoin |
| {{#name decimals}} | The decimal places to apply to {{#name amount}} for display: `0` for bitcoin, whose amount is already in sats, and for example `6` for USDC |

### Amount adjustments

The {{#name amount_adjustment}} field is present when the conversion amount was modified before execution:

| Reason | Description |
|--------|-------------|
| {{#enum AmountAdjustmentReason::FlooredToMinLimit}} | Amount was increased to meet the minimum conversion limit. With a balance under that limit, preparing the payment fails instead |
| {{#enum AmountAdjustmentReason::IncreasedToAvoidDust}} | Amount was increased to convert the entire remaining balance, avoiding a leftover too small to convert back |

## Related pages

- [Token conversion](./token_conversion.md) - Learn about converting between Bitcoin and tokens
- [Custom configuration](./config.md#stable-balance-configuration) - All configuration options
- [User settings](./user_settings.md) - Getting and updating user settings
- [Handling tokens](./tokens.md) - Working with tokens in the SDK
