## Issuing tokens

The Breez SDK provides a specialized Token Issuer interface for managing custom token issuance on the Spark network using the using the [BTKN protocol](https://docs.spark.money/learn/tokens/hello-btkn). This functionality enables token creators to issue, manage, and control their own tokens with advanced features.

```dart
TokenIssuer tokenIssuer = sdk.getTokenIssuer();
```



## Token creation

Create a custom token with configurable parameters. Define the decimal precision, max supply and if the token can be frozen.

```dart
CreateIssuerTokenRequest request = CreateIssuerTokenRequest(
  name: "My Token",
  ticker: "MTK",
  decimals: 6,
  isFreezable: false,
  maxSupply: BigInt.from(1000000),
);
TokenMetadata tokenMetadata =
    await tokenIssuer.createIssuerToken(request: request);
print("Token identifier: ${tokenMetadata.identifier}");
```



### Attaching extra metadata

You can attach up to 1024 bytes of your own data to the token with `extraMetadata`, such as an icon URL or a JSON description. It is part of the token identifier, so it cannot be changed after the token is created.

Wallets read it from the `extraMetadata` field of the token metadata returned by `getTokensMetadata` and `getIssuerTokenMetadata`, and of the token balances returned by `getInfo`. Payment details leave it out, so look it up with `getTokensMetadata` using the payment's token identifier.

### Creating multiple tokens

Token creation is limited to one token per issuer wallet. If you need to create and then manage more than one token using the same mnemonic, we recommend using different account numbers when initializing the SDK.

```dart
var accountNumber = 21;

String mnemonic = "<mnemonic words>";
final seed = Seed.mnemonic(mnemonic: mnemonic, passphrase: null);
final config = defaultConfig(network: Network.mainnet)
    .copyWith(apiKey: "<breez api key>");
final builder = SdkBuilder(config: config, seed: seed);
await builder.withDefaultStorage(storageDir: "./.data");

// Set the account number for the SDK
await builder.withAccountNumber(accountNumber: accountNumber);

var sdk = await builder.build();
```



## Supply Management

### Minting a token

Mint to increase the circulating supply of the token.

```dart
MintIssuerTokenRequest request = MintIssuerTokenRequest(
  amount: BigInt.from(1000),
);
Payment payment = await tokenIssuer.mintIssuerToken(request: request);
```



### Burning a token

Permanently remove tokens from the circulating supply by burning them.

```dart
BurnIssuerTokenRequest request = BurnIssuerTokenRequest(
  amount: BigInt.from(1000),
);
Payment payment = await tokenIssuer.burnIssuerToken(request: request);
```



### Listing mint or burn payments

Mint or burn payments are included in the regular payment history that is obtained when [Listing payments](./list_payments.md).

You can filter by token transaction type to only include mint, burn or transfer payments. Transfer payments are regular token payments that are not mint or burn payments.

```dart
// Provide one or multiple of the following filters to
// the `paymentDetailsFilter` field when listing payments
PaymentDetailsFilter paymentDetailsTransferFilter = PaymentDetailsFilter.token(
    conversionRefundNeeded: null,
    txHash: null,
    txType: TokenTransactionType.transfer);
PaymentDetailsFilter paymentDetailsMintFilter = PaymentDetailsFilter.token(
    conversionRefundNeeded: null,
    txHash: null,
    txType: TokenTransactionType.mint);
PaymentDetailsFilter paymentDetailsBurnFilter = PaymentDetailsFilter.token(
    conversionRefundNeeded: null,
    txHash: null,
    txType: TokenTransactionType.burn);
```



## Query balance & metadata

Retrieve the current issued token balance and fetch the token metadata.

```dart
TokenBalance tokenBalance = await tokenIssuer.getIssuerTokenBalance();
print("Token balance: ${tokenBalance.balance}");

TokenMetadata tokenMetadata = await tokenIssuer.getIssuerTokenMetadata();
print("Token ticker: ${tokenMetadata.ticker}");
```



## Freeze and unfreeze tokens

Freeze and unfreeze tokens at a specific Spark address if the token metadata allows it.

```dart
String sparkAddress = "<spark address>";
// Freeze the tokens held at the specified Spark address
FreezeIssuerTokenRequest freezeRequest =
    FreezeIssuerTokenRequest(address: sparkAddress);
FreezeIssuerTokenResponse freezeResponse =
    await tokenIssuer.freezeIssuerToken(request: freezeRequest);

// Unfreeze the tokens held at the specified Spark address
UnfreezeIssuerTokenRequest unfreezeRequest =
    UnfreezeIssuerTokenRequest(address: sparkAddress);
UnfreezeIssuerTokenResponse unfreezeResponse =
    await tokenIssuer.unfreezeIssuerToken(request: unfreezeRequest);
```
