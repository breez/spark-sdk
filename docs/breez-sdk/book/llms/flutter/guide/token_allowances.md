# Token allowances

A token allowance lets another wallet pull tokens from your wallet, within limits you set. The wallet that grants the allowance is the owner. The wallet that pulls is the spender.

An allowance names the spender by its Spark address, and sets:

- the token
- a limit on each payment and a limit on all payments together
- an expiry
- an optional list of recipients the spender may pay

The owner can revoke an allowance at any time. An allowance doesn't reserve funds: a pull fails if the owner's balance is too low. In the owner's history, a pull shows up as an ordinary outgoing payment.

The owner's wallet must have Spark private mode off, because private mode hides its tokens from the spender and pulls fail with `TokenAllowanceErrorReason.payerInsufficientFunds`. The SDK turns private mode on for new wallets by default: to turn it off, call `updateUserSettings` with `sparkPrivateModeEnabled` set to `false` (see [User settings](user_settings.md#updating-the-user-settings)).

Granting and revoking need the device clock to be within about a minute of the network's time.

## Granting an allowance

```dart
final response = await sdk.createTokenAllowance(
    request: CreateTokenAllowanceRequest(
        spenderAddress: "<spender spark address>",
        tokenIdentifier: "<token identifier>",
        maxPerPayment: TokenAllowanceLimit.amount(BigInt.from(5000000)),
        maxTotal: TokenAllowanceLimit.amount(BigInt.from(100000000)),
        expiryTime: BigInt.from(1798761600),
        allowedRecipients: []));
print("Allowance id: ${response.allowance.id}");
```



Both limits must be given: to leave one open, set it to `TokenAllowanceLimit.unlimited`.

Only one allowance can be active for the same spender and token. Granting another returns `TokenAllowanceErrorReason.alreadyActive`: list your allowances to find the active one. To change the limits, revoke the allowance and grant a new one.

## Listing allowances

Use `TokenAllowanceRole.owner` for allowances your wallet granted and `TokenAllowanceRole.spender` for allowances granted to it.

```dart
final response = await sdk.listTokenAllowances(
    request: ListTokenAllowancesRequest(
        role: TokenAllowanceRole.owner,
        counterpartyAddress: null,
        tokenIdentifier: null,
        includeInactive: false,
        offset: null,
        limit: null));
for (final allowance in response.allowances) {
  print("${allowance.id}: spent ${allowance.spentAmount}");
}
```



The spent amount counts a pull as soon as it is sent, including pulls that later fail, so it can be higher than what was actually pulled.

## Revoking an allowance

```dart
await sdk.revokeTokenAllowance(
    request: RevokeTokenAllowanceRequest(allowanceId: "<allowance id>"));
```



A revocation takes effect within seconds. A pull that hasn't completed can still fail after a revocation, so treat a pull as paid only once it completes.

If `revokeTokenAllowance` fails with `SdkError.sparkError` or `SdkError.networkError`, call it again. Revoking an allowance that is already revoked succeeds.

## Pulling a payment

A spender pulls in two steps. `preparePullPayment` finds the allowance, checks its limits and builds the transfer from the payer's tokens. `pullPayment` signs it and sends it.

```dart
final prepareResponse = await sdk.preparePullPayment(
    request: PreparePullPaymentRequest(
        payerAddress: "<payer spark address>",
        tokenIdentifier: "<token identifier>",
        receivers: [
      PullReceiver(amount: BigInt.from(5000000), receiverAddress: null)
    ]));
print("Pulling ${prepareResponse.amount}");

final response = await sdk.pullPayment(
    request: PullPaymentRequest(prepareResponse: prepareResponse));
print("Pull transaction: ${response.txHash}");
```



Leave a receiver's address unset to pull into your own wallet. One pull can pay several receivers. When the allowance has a recipient list, every receiver must be on it, your own wallet included. The per-payment limit applies to the total.

### Retrying

A pull counts as paid once `pullPayment` returns it with the `status` `PaymentStatus.completed`. A `PaymentStatus.pending` pull is accepted but can still fail: call `pullPayment` again with the same prepare response to refresh it.

If `pullPayment` fails with `SdkError.sparkError` or `SdkError.networkError`, call it again with the same prepare response; the operators recognize a pull they've already seen, so this never charges the payer twice. Keep calling until the pull completes, fails with `SdkError.tokenAllowance`, or 10 minutes have passed since its `expiryTime`, because a pull the operators accepted can still complete for a few minutes after that time. Prepare a new pull only after that.

`TokenAllowanceErrorReason.preparedPullStale` means the operators never accepted the pull and never will: the tokens it was prepared with were spent by another payment, or it wasn't sent before its window closed. Prepare a new pull right away. Don't call `pullPayment` twice at the same time with the same prepare response, because the second call can report a pull the first one is still sending as stale.

## Errors

Token allowance errors return `SdkError.tokenAllowance` with a `reason` that says why the request was refused, for example `TokenAllowanceErrorReason.overPerPaymentLimit`, `TokenAllowanceErrorReason.overTotalLimit`, `TokenAllowanceErrorReason.recipientNotAllowed`, `TokenAllowanceErrorReason.revoked` or `TokenAllowanceErrorReason.payerInsufficientFunds`. `TokenAllowanceErrorReason.preparedPullStale` means the pull can't go through anymore (see [Retrying](#retrying)). `TokenAllowanceErrorReason.notEnabled` means token allowances aren't available on this network.

In JavaScript, match the error's `kind`, which is `"tokenAllowance"`. The reason's name is part of the error message.

## Signing pulls on the client

To have the spender's key approve each pull on a separate device or signing service, see [Client signing](client_signing.md#pulls).
