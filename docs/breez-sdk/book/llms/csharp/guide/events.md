# Listening to events

The SDK emits several events to provide the application with an up-to-date state of the SDK or ongoing payments.

## Event reference

| Event | Payload | What it means and what to do |
| --- | --- | --- |
| `SdkEvent.Synced` | none | The wallet finished syncing with the network. Refresh the balance and the payment list. See [getting the SDK info](get_info.md). |
| `SdkEvent.PaymentSucceeded` | `Payment` | A payment completed. The SDK refreshes its cached balance before emitting this, so `GetInfo` returns the new value. |
| `SdkEvent.PaymentPending` | `Payment` | A payment is in flight. The same payment is emitted again as succeeded or failed once it settles. |
| `SdkEvent.PaymentFailed` | `Payment` | A payment failed. Its `Details` carry the method-specific context to show the user. |
| `SdkEvent.PaymentMetadataUpdated` | `Payment` | Details of a payment already reported changed, for example the conversion info of a cross-chain receive that arrived after the payment settled. |
| `SdkEvent.NewDeposits` | `DepositInfo` list | On-chain deposits were detected, possibly while still unconfirmed. Show them as pending until claimed: some may be credited early through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `SdkEvent.ClaimedDeposits` | `DepositInfo` list | Deposits were claimed into the wallet. The matching payment is emitted separately as `SdkEvent.PaymentSucceeded`. |
| `SdkEvent.UnclaimedDeposits` | `DepositInfo` list | The SDK could not claim these. Read `ClaimError` for the reason, then claim manually or refund. See [claiming on-chain deposits](onchain_claims.md). |
| `SdkEvent.AutoOptimization` | `AutoOptimizationEvent` | Progress of the background leaf optimizer. Manual `OptimizeLeaves` calls do not emit this. See [custom leaf optimization](optimize.md). |
| `SdkEvent.LightningAddressChanged` | `LightningAddressInfo`, unset when the address was deleted | The Lightning address changed on another device. See [receiving payments using LNURL-Pay](receive_lnurl_pay.md). |
| `SdkEvent.RecoverableFunds` | `RecoverableFundsSats` | A sync found new funds that left the balance and wait to be recovered on-chain. Carries the new total `GetInfo` reports. See [recovering funds](recover_funds.md). |
| `SdkEvent.UnilateralExitStateChanged` | none | An exit state exported earlier is now out of date. Export it again. See [backing up the exit data](recover_funds.md#back-up-the-exit-data). |
| `SdkEvent.StableBalanceConversionFailed` | `StableBalanceConversionKind`, `Error`, `RetryInSecs` | A Stable Balance conversion failed. When `RetryInSecs` is set, the SDK retries after it. See [stable balance](stable_balance.md). |

A payment event can repeat with the same status. When the SDK cannot store a payment it
just sent, it still emits the event, and the sync that later stores the payment emits it
again. Match payment events by the payment's `Id` and treat a repeat as an update,
so the user is not notified twice.

The fields of `Payment` are described in [listing payments](list_payments.md). For
the order in which these events arrive during a receive, see
[receiving payments](receive_payment.md).

### Deposit fields

The three deposit events each carry a list of `DepositInfo`, whose fields determine
what to do next.

| Field | Meaning |
| --- | --- |
| `Txid`, `Vout` | The on-chain output the deposit came from. |
| `AmountSats` | Deposit value in satoshis. |
| `IsMature` | Whether the deposit has reached the standard claim depth (3 confirmations). Deposits below it can still be credited through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `ClaimError` | Why the last claim attempt failed. Set on `SdkEvent.UnclaimedDeposits`. |
| `RefundTx`, `RefundTxId` | The refund transaction, once one has been created. |
| `RefundState` | How far the refund has got towards the network. Read it through `ListUnclaimedDeposits`: a refunded deposit no longer appears in these events. See [tracking a refund](onchain_refunds.md#tracking-a-refund). |
| `InstantClaimStatus` | State of an instant (0-conf) claim attempt. Unset when none was attempted. |

## Add event listener

```csharp
class SdkListener : EventListener
{
    public async Task OnEvent(SdkEvent sdkEvent)
    {
        switch (sdkEvent)
        {
            case SdkEvent.Synced syncedEvent:
                // Data has been synchronized with the network. When this event is received,
                // it is recommended to refresh the payment list and wallet balance.
                break;

            case SdkEvent.NewDeposits newDepositsEvent:
                // Detected deposits, as DepositInfo. Only those with IsMature set
                // have enough confirmations to be claimed. Show the rest as pending.
                var newDeposits = newDepositsEvent.newDeposits;
                break;

            case SdkEvent.UnclaimedDeposits unclaimedDepositsEvent:
                // Deposits the SDK could not claim. Each ClaimError says why,
                // most often the fee exceeded the configured maximum.
                var unclaimedDeposits = unclaimedDepositsEvent.unclaimedDeposits;
                break;

            case SdkEvent.ClaimedDeposits claimedDepositsEvent:
                // Deposits claimed into the wallet. An instant (0-conf) claim is
                // reported here on submission and settles shortly after.
                var claimedDeposits = claimedDepositsEvent.claimedDeposits;
                break;

            case SdkEvent.PaymentSucceeded paymentSucceededEvent:
                // A payment completed. The cached balance is already refreshed,
                // so GetInfo returns the new value.
                var payment = paymentSucceededEvent.payment;
                break;

            case SdkEvent.PaymentPending paymentPendingEvent:
                // A payment is awaiting confirmation. It arrives again as
                // succeeded or failed once it settles.
                var pendingPayment = paymentPendingEvent.payment;
                break;

            case SdkEvent.PaymentFailed paymentFailedEvent:
                // A payment failed. payment.Details carries the method-specific
                // context to show the user.
                var failedPayment = paymentFailedEvent.payment;
                break;

            case SdkEvent.PaymentMetadataUpdated paymentMetadataUpdatedEvent:
                // Details of a payment already reported changed, such as the
                // conversion info of a cross-chain receive.
                var updatedPayment = paymentMetadataUpdatedEvent.payment;
                break;

            case SdkEvent.AutoOptimization optimizationEvent:
                // Background optimizer progress: started, round completed, or a
                // terminal outcome. Manual OptimizeLeaves calls do not emit these.
                var optimization = optimizationEvent.optimizationEvent;
                break;

            case SdkEvent.LightningAddressChanged lightningAddressChangedEvent:
                // The lightning address changed on another device. Unset when the
                // address was deleted.
                var lightningAddress = lightningAddressChangedEvent.lightningAddress;
                break;

            case SdkEvent.UnilateralExitStateChanged unilateralExitStateChangedEvent:
                // The unilateral exit state changed, so a previously exported
                // one is now out of date. Export it again.
                break;

            case SdkEvent.StableBalanceConversionFailed stableBalanceConversionFailedEvent:
                // A stable balance conversion failed. When retryInSecs is set,
                // the SDK retries after it.
                var conversion = stableBalanceConversionFailedEvent.conversion;
                var retryInSecs = stableBalanceConversionFailedEvent.retryInSecs;
                break;

            case SdkEvent.RecoverableFunds recoverableFundsEvent:
                // Funds left the balance and wait to be recovered on-chain.
                // Quote their recovery with PrepareRecoverFunds.
                var recoverableFundsSats = recoverableFundsEvent.recoverableFundsSats;
                break;

            default:
                // Handle any future event types
                break;
        }
    }
}

async Task<string> AddEventListener(BreezSdk sdk, SdkListener listener)
{
    var listenerId = await sdk.AddEventListener(listener: listener);
    return listenerId;
}
```



**Developer note**

If your listener can throw, catch errors inside it. The SDK can't recover from an exception that escapes `OnEvent`, which can stop the app or leave the SDK broken.

## Remove event listener

When you no longer need to listen to events, you can remove the listener.

```csharp
async Task RemoveEventListener(BreezSdk sdk, string listenerId)
{
    await sdk.RemoveEventListener(id: listenerId);
}
```
