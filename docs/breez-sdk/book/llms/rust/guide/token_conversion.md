# Converting tokens

Token conversion enables payments to be made without holding the required asset by converting on-the-fly between Bitcoin and tokens through Flashnet Orchestra.

Token conversion is available on mainnet only: on other networks, preparing a payment that converts fails with `SdkError::InvalidInput`.

On mainnet, the token that can be converted is <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>. Preparing a payment that converts any other token fails with `SdkError::InvalidInput`, naming the tokens that can be converted.

Each conversion has a minimum of about USD 0.80 (see [fetching conversion limits](#fetching-conversion-limits) for the current values), and its fee has a fixed minimum, so small conversions cost proportionally more. Token amounts are delivered in whole cents. Conversions also carry your [partner fee](./cross_chain_partner_fees.md) when you have set one.

## Fetching conversion limits

Before performing a conversion, you can fetch the minimum amounts required for the conversion. The limits depend on the conversion direction:

- **Bitcoin to token**: Minimum Bitcoin amount (in satoshis) and minimum token amount to receive (in token base units)
- **Token to Bitcoin**: Minimum token amount (in token base units) and minimum Bitcoin amount to receive (in satoshis)

```rust
// Fetch limits for converting Bitcoin to a token
let response = sdk
    .fetch_conversion_limits(FetchConversionLimitsRequest {
        conversion_type: ConversionType::FromBitcoin,
        token_identifier: Some("<token identifier>".to_string()),
    })
    .await?;

if let Some(min_from) = response.min_from_amount {
    info!("Minimum BTC to convert: {} sats", min_from);
}
if let Some(min_to) = response.min_to_amount {
    info!("Minimum tokens to receive: {} base units", min_to);
}

// Fetch limits for converting a token to Bitcoin
let response = sdk
    .fetch_conversion_limits(FetchConversionLimitsRequest {
        conversion_type: ConversionType::ToBitcoin {
            from_token_identifier: "<token identifier>".to_string(),
        },
        token_identifier: None,
    })
    .await?;

if let Some(min_from) = response.min_from_amount {
    info!("Minimum tokens to convert: {} base units", min_from);
}
if let Some(min_to) = response.min_to_amount {
    info!("Minimum BTC to receive: {} sats", min_to);
}
```



**Developer note**

Amounts are denominated in satoshis for Bitcoin (1 BTC = 100,000,000 sats) and in token base units for tokens. Token base units depend on the token's decimal specification.

## Converting Bitcoin to tokens

Token conversion enables payments of tokens like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a> to be made without holding the token, but instead using Bitcoin.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the Bitcoin amount needed to be converted into the token, convert Bitcoin into that token amount, and then finally complete the payment.

```rust
let payment_request = "<spark address or invoice>".to_string();
// Token identifier must match the invoice in case it specifies one.
let token_identifier = Some("<token identifier>".to_string());
// Set the amount of tokens you wish to send (in token base units).
let amount = Some(1_000);
// Set to use Bitcoin funds to pay via conversion
let optional_max_slippage_bps = Some(50);
let optional_completion_timeout_secs = Some(30);
let conversion_options = Some(ConversionOptions {
    conversion_type: ConversionType::FromBitcoin,
    max_slippage_bps: optional_max_slippage_bps,
    completion_timeout_secs: optional_completion_timeout_secs,
});

let prepare_response = sdk
    .prepare_send_payment(PrepareSendPaymentRequest {
        payment_request: PaymentRequest::Input {
            input: payment_request,
        },
        amount,
        token_identifier,
        conversion_options,
        fee_policy: None,
    })
    .await?;

// If the fees are acceptable, continue to send the token payment
if let Some(conversion_estimate) = &prepare_response.conversion_estimate {
    info!(
        "Estimated conversion: {} token units → {} sats",
        conversion_estimate.amount_in, conversion_estimate.amount_out
    );
    info!(
        "Estimated conversion fee: {} token units",
        conversion_estimate.fee
    );
}
```



**Developer note**

When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, the send fails before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.

**Developer note**

The conversion may result in some token balance remaining in the wallet after the payment is sent. This remaining balance is to account for slippage in the conversion.

## Converting tokens to Bitcoin

Token conversion also enables Bitcoin payments to be made without holding the required Bitcoin, but instead using a supported token asset like <a href="https://sparkscan.io/token/3206c93b24a4d18ea19d0a9a213204af2c7e74a6d16c7535cc5d33eca4ad1eca?network=mainnet" target="_blank">USDB</a>.

To do so, when preparing to send a payment, set the conversion options. The conversion will first calculate the amount needed to be converted into Bitcoin, convert the token into that Bitcoin amount, and then finally complete the payment.

```rust
let payment_request = "<payment request>".to_string();
// Set to use token funds to pay via conversion
let optional_max_slippage_bps = Some(50);
let optional_completion_timeout_secs = Some(30);
let conversion_options = Some(ConversionOptions {
    conversion_type: ConversionType::ToBitcoin {
        from_token_identifier: "<token identifier>".to_string(),
    },
    max_slippage_bps: optional_max_slippage_bps,
    completion_timeout_secs: optional_completion_timeout_secs,
});

let prepare_response = sdk
    .prepare_send_payment(PrepareSendPaymentRequest {
        payment_request: PaymentRequest::Input {
            input: payment_request,
        },
        amount: None,
        token_identifier: None,
        conversion_options,
        fee_policy: None,
    })
    .await?;

// If the fees are acceptable, continue to create the Send Payment
if let Some(conversion_estimate) = &prepare_response.conversion_estimate {
    info!(
        "Estimated conversion: {} token units → {} sats",
        conversion_estimate.amount_in, conversion_estimate.amount_out
    );
    info!(
        "Estimated conversion fee: {} token units",
        conversion_estimate.fee
    );
}
```



**Developer note**

When the price moves past the maximum slippage during the conversion, Flashnet refunds the conversion automatically. If it moves past it between preparing and sending, a send of an amount in sats, or a USDC/USDT send with fees on top, can fail before anything is spent: prepare the payment again. The maximum slippage must be at least 10 bps (0.1%), the default.

**Developer note**

The conversion may result in some Bitcoin remaining in the wallet after the payment is sent. This remaining Bitcoin is to account for slippage in the conversion.

## Converting your own balance

To convert between Bitcoin and a token without paying anyone, send the payment to your own Spark address, from `receive_payment` with `ReceivePaymentMethod::SparkAddress`. Prepare it as shown above, setting the `conversion_options`:

- **Bitcoin to a token**: set the `token_identifier` and the token `amount` to receive, with `ConversionType::FromBitcoin`.
- **A token to Bitcoin**: set the `amount` in sats to receive, with `ConversionType::ToBitcoin` naming the token to convert from.

The SDK runs the conversion and makes no further payment. The payment list shows one receive for the converted amount, and `send_payment` returns the same receive. Its `conversion_details` describe the conversion, with the amount spent on the `from` side. See [conversion details](./stable_balance.md#conversion-details) for the fields. The payment that funded the conversion is nested under the receive and is not listed on its own.

The receive raises the usual payment events. Its first events can lack `conversion_info` and `conversion_details`, which then follow in a `SdkEvent::PaymentMetadataUpdated` for the same payment. Its `conversion_info` is an `ConversionInfo::Amm` with the `purpose` `ConversionPurpose::SelfTransfer`, which tells it apart from a payment someone sent you.

With [Stable Balance](./stable_balance.md) active, sats received this way are converted back to the stablecoin once your sats balance exceeds the configured threshold, as with any other payment you receive.
