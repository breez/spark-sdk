# Token allowances

A token allowance lets another wallet pull tokens from your wallet, within limits you set. The wallet that grants the allowance is the owner. The wallet that pulls is the spender.

An allowance names the spender by its Spark address, and sets:

- the token
- a limit on each payment and a limit on all payments together
- an expiry
- an optional list of recipients the spender may pay

The owner can revoke an allowance at any time. An allowance doesn't reserve funds: a pull fails if the owner's balance is too low. In the owner's history, a pull shows up as an ordinary outgoing payment.

The owner's wallet must have Spark private mode off, because private mode hides its tokens from the spender and pulls fail with `TokenAllowanceErrorReason.PayerInsufficientFunds`. The SDK turns private mode on for new wallets by default: to turn it off, call `UpdateUserSettings` with `SparkPrivateModeEnabled` set to `false` (see [User settings](user_settings.md#updating-the-user-settings)).

Granting and revoking need the device clock to be within about a minute of the network's time.

## Granting an allowance

```csharp
var response = await sdk.CreateTokenAllowance(
    request: new CreateTokenAllowanceRequest(
        spenderAddress: "<spender spark address>",
        tokenIdentifier: "<token identifier>",
        maxPerPayment: new TokenAllowanceLimit.Amount(new BigInteger(5_000_000)),
        maxTotal: new TokenAllowanceLimit.Amount(new BigInteger(100_000_000)),
        expiryTime: 1_798_761_600UL,
        allowedRecipients: new string[] { }
    )
);
Console.WriteLine($"Allowance id: {response.allowance.id}");
```



Both limits must be given: to leave one open, set it to `TokenAllowanceLimit.Unlimited`.

Only one allowance can be active for the same spender and token. Granting another returns `TokenAllowanceErrorReason.AlreadyActive`: list your allowances to find the active one. To change the limits, revoke the allowance and grant a new one.

## Listing allowances

Use `TokenAllowanceRole.Owner` for allowances your wallet granted and `TokenAllowanceRole.Spender` for allowances granted to it.

```csharp
var response = await sdk.ListTokenAllowances(
    request: new ListTokenAllowancesRequest(
        role: TokenAllowanceRole.Owner,
        counterpartyAddress: null,
        tokenIdentifier: null,
        includeInactive: false,
        offset: null,
        limit: null
    )
);
foreach (var allowance in response.allowances)
{
    Console.WriteLine($"{allowance.id}: spent {allowance.spentAmount}");
}
```



The spent amount counts a pull as soon as it is sent, including pulls that later fail, so it can be higher than what was actually pulled.

## Revoking an allowance

```csharp
await sdk.RevokeTokenAllowance(
    request: new RevokeTokenAllowanceRequest(allowanceId: "<allowance id>")
);
```



A revocation takes effect within seconds. A pull that hasn't completed can still fail after a revocation, so treat a pull as paid only once it completes.

If `RevokeTokenAllowance` fails with `SdkError.SparkError` or `SdkError.NetworkError`, call it again. Revoking an allowance that is already revoked succeeds.

## Pulling a payment

A spender pulls in two steps. `PreparePullPayment` finds the allowance, checks its limits and builds the transfer from the payer's tokens. `PullPayment` signs it and sends it.

```csharp
var prepareResponse = await sdk.PreparePullPayment(
    request: new PreparePullPaymentRequest(
        payerAddress: "<payer spark address>",
        tokenIdentifier: "<token identifier>",
        receivers: new PullReceiver[] {
            new PullReceiver(
                amount: new BigInteger(5_000_000),
                receiverAddress: null
            )
        }
    )
);
Console.WriteLine($"Pulling {prepareResponse.amount}");

var response = await sdk.PullPayment(
    request: new PullPaymentRequest(prepareResponse: prepareResponse)
);
Console.WriteLine($"Pull transaction: {response.txHash}");
```



Leave a receiver's address unset to pull into your own wallet. One pull can pay several receivers. When the allowance has a recipient list, every receiver must be on it, your own wallet included. The per-payment limit applies to the total.

### Retrying

A pull counts as paid once `PullPayment` returns it with the `Status` `PaymentStatus.Completed`. A `PaymentStatus.Pending` pull is accepted but can still fail: call `PullPayment` again with the same prepare response to refresh it.

If `PullPayment` fails with `SdkError.SparkError` or `SdkError.NetworkError`, call it again with the same prepare response; the operators recognize a pull they've already seen, so this never charges the payer twice. Keep calling until the pull completes, fails with `SdkError.TokenAllowance`, or 10 minutes have passed since its `ExpiryTime`, because a pull the operators accepted can still complete for a few minutes after that time. Prepare a new pull only after that.

`TokenAllowanceErrorReason.PreparedPullStale` means the operators never accepted the pull and never will: the tokens it was prepared with were spent by another payment, or it wasn't sent before its window closed. Prepare a new pull right away. Don't call `PullPayment` twice at the same time with the same prepare response, because the second call can report a pull the first one is still sending as stale.

## Errors

Token allowance errors return `SdkError.TokenAllowance` with a `Reason` that says why the request was refused, for example `TokenAllowanceErrorReason.OverPerPaymentLimit`, `TokenAllowanceErrorReason.OverTotalLimit`, `TokenAllowanceErrorReason.RecipientNotAllowed`, `TokenAllowanceErrorReason.Revoked` or `TokenAllowanceErrorReason.PayerInsufficientFunds`. `TokenAllowanceErrorReason.PreparedPullStale` means the pull can't go through anymore (see [Retrying](#retrying)). `TokenAllowanceErrorReason.NotEnabled` means token allowances aren't available on this network.

In JavaScript, match the error's `kind`, which is `"tokenAllowance"`. The reason's name is part of the error message.

## Signing pulls on the client

To have the spender's key approve each pull on a separate device or signing service, see [Client signing](client_signing.md#pulls).
