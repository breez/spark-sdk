# Converting tokens

Token conversion enables payments to be made without holding the required asset by converting on-the-fly between Bitcoin and tokens through Flashnet Orchestra.

Token conversion is available on mainnet only: on other networks, preparing a payment that converts fails with {{#enum SdkError::InvalidInput}}.

On mainnet, the token that can be converted is <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>. Preparing a payment that converts any other token fails with {{#enum SdkError::InvalidInput}}, naming the tokens that can be converted.

Each conversion has a minimum of about USD 0.80 (see [fetching conversion limits](#fetching-conversion-limits) for the current values), and its fee has a fixed minimum, so small conversions cost proportionally more. Token amounts are delivered in whole cents. Conversions also carry your [partner fee](./cross_chain_partner_fees.md) when you have set one.

## Fetching conversion limits

Before performing a conversion, you can fetch the minimum amounts required for the conversion. The limits depend on the conversion direction:

- **Bitcoin to token**: Minimum Bitcoin amount (in satoshis) and minimum token amount to receive (in token base units)
- **Token to Bitcoin**: Minimum token amount (in token base units) and minimum Bitcoin amount to receive (in satoshis)

{{#tabs tokens:fetch-conversion-limits}}

<div class="warning">
<h4>Developer note</h4>
Amounts are denominated in satoshis for Bitcoin (1 BTC = 100,000,000 sats) and in token base units for tokens. Token base units depend on the token's decimal specification.
</div>

<h2 id="bitcoin-to-token">
    <a class="header" href="#bitcoin-to-token">Converting Bitcoin to tokens</a>
</h2>

Token conversion enables payments of tokens like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a> to be made without holding the token, but instead using Bitcoin.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the Bitcoin amount needed to be converted into the token, convert Bitcoin into that token amount, and then finally complete the payment.

{{#tabs tokens:prepare-send-payment-with-conversion}}

<div class="warning">
<h4>Developer note</h4>
When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, the send fails before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.
</div>

<div class="warning">
<h4>Developer note</h4>
The conversion may result in some token balance remaining in the wallet after the payment is sent. This remaining balance is to account for slippage in the conversion.
</div>

<h2 id="token-to-bitcoin">
    <a class="header" href="#token-to-bitcoin">Converting tokens to Bitcoin</a>
</h2>

Token conversion also enables Bitcoin payments to be made without holding the required Bitcoin, but instead using a supported token asset like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the amount needed to be converted into Bitcoin, convert the token into that Bitcoin amount, and then finally complete the payment.

{{#tabs send_payment:prepare-send-payment-with-conversion}}

<div class="warning">
<h4>Developer note</h4>
When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, a send of an amount in sats, or a USDC/USDT send with fees on top, can fail before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.
</div>

<div class="warning">
<h4>Developer note</h4>
The conversion may result in some Bitcoin remaining in the wallet after the payment is sent. This remaining Bitcoin is to account for slippage in the conversion.
</div>

<h2 id="converting-your-own-balance">
    <a class="header" href="#converting-your-own-balance">Converting your own balance</a>
</h2>

To convert between Bitcoin and a token without paying anyone, send the payment to your own Spark address, from {{#name receive_payment}} with {{#enum ReceivePaymentMethod::SparkAddress}}. Prepare it as shown above, setting the {{#name conversion_options}}:

- **Bitcoin to a token**: set the {{#name token_identifier}} and the token {{#name amount}} to receive, with {{#enum ConversionType::FromBitcoin}}.
- **A token to Bitcoin**: set the {{#name amount}} in sats to receive, with {{#enum ConversionType::ToBitcoin}} naming the token to convert from.

The SDK runs the conversion and makes no further payment. The payment list shows one receive for the converted amount, and {{#name send_payment}} returns the same receive. Its {{#name conversion_details}} describe the conversion, with the amount spent on the {{#name from}} side. See [conversion details](./stable_balance.md#conversion-details) for the fields. The payment that funded the conversion is nested under the receive and is not listed on its own.

The receive raises the usual payment events. Its first events can lack {{#name conversion_info}} and {{#name conversion_details}}, which then follow in a {{#enum SdkEvent::PaymentMetadataUpdated}} for the same payment. Its {{#name conversion_info}} is an {{#enum ConversionInfo::Amm}} with the {{#name purpose}} {{#enum ConversionPurpose::SelfTransfer}}, which tells it apart from a payment someone sent you.

With [Stable Balance](./stable_balance.md) active, sats received this way are converted back to the stablecoin once your sats balance exceeds the configured threshold, as with any other payment you receive.
