# Listening to events

The SDK emits several events to provide the application with an up-to-date state of the SDK or ongoing payments.

## Event reference

| Event | Payload | What it means and what to do |
| --- | --- | --- |
| `SdkEvent.synced` | none | The wallet finished syncing with the network. Refresh the balance and the payment list. See [getting the SDK info](get_info.md). |
| `SdkEvent.paymentSucceeded` | `Payment` | A payment completed. The SDK refreshes its cached balance before emitting this, so `getInfo` returns the new value. |
| `SdkEvent.paymentPending` | `Payment` | A payment is in flight. The same payment is emitted again as succeeded or failed once it settles. |
| `SdkEvent.paymentFailed` | `Payment` | A payment failed. Its `details` carry the method-specific context to show the user. |
| `SdkEvent.paymentMetadataUpdated` | `Payment` | Details of a payment already reported changed, for example the conversion info of a cross-chain receive that arrived after the payment settled. |
| `SdkEvent.newDeposits` | `DepositInfo` list | On-chain deposits were detected, possibly while still unconfirmed. Show them as pending until claimed: some may be credited early through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `SdkEvent.claimedDeposits` | `DepositInfo` list | Deposits were claimed into the wallet. The matching payment is emitted separately as `SdkEvent.paymentSucceeded`. |
| `SdkEvent.unclaimedDeposits` | `DepositInfo` list | The SDK could not claim these. Read `claimError` for the reason, then claim manually or refund. See [claiming on-chain deposits](onchain_claims.md). |
| `SdkEvent.autoOptimization` | `AutoOptimizationEvent` | Progress of the background leaf optimizer. Manual `optimizeLeaves` calls do not emit this. See [custom leaf optimization](optimize.md). |
| `SdkEvent.lightningAddressChanged` | `LightningAddressInfo`, unset when the address was deleted | The Lightning address changed on another device. See [receiving payments using LNURL-Pay](receive_lnurl_pay.md). |
| `SdkEvent.recoverableFunds` | `recoverableFundsSats` | A sync found new funds that left the balance and wait to be recovered on-chain. Carries the new total `getInfo` reports. See [recovering funds](recover_funds.md). |
| `SdkEvent.unilateralExitStateChanged` | none | An exit state exported earlier is now out of date. Export it again. See [backing up the exit data](recover_funds.md#back-up-the-exit-data). |
| `SdkEvent.stableBalanceConversionFailed` | `StableBalanceConversionKind`, `error`, `retryInSecs` | A Stable Balance conversion failed. When `retryInSecs` is set, the SDK retries after it. See [stable balance](stable_balance.md). |

A payment event can repeat with the same status. When the SDK cannot store a payment it
just sent, it still emits the event, and the sync that later stores the payment emits it
again. Match payment events by the payment's `id` and treat a repeat as an update,
so the user is not notified twice.

The fields of `Payment` are described in [listing payments](list_payments.md). For
the order in which these events arrive during a receive, see
[receiving payments](receive_payment.md).

### Deposit fields

The three deposit events each carry a list of `DepositInfo`, whose fields determine
what to do next.

| Field | Meaning |
| --- | --- |
| `txid`, `vout` | The on-chain output the deposit came from. |
| `amountSats` | Deposit value in satoshis. |
| `isMature` | Whether the deposit has reached the standard claim depth (3 confirmations). Deposits below it can still be credited through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `claimError` | Why the last claim attempt failed. Set on `SdkEvent.unclaimedDeposits`. |
| `refundTx`, `refundTxId` | The refund transaction, once one has been created. |
| `refundState` | How far the refund has got towards the network. Read it through `listUnclaimedDeposits`: a refunded deposit no longer appears in these events. See [tracking a refund](onchain_refunds.md#tracking-a-refund). |
| `instantClaimStatus` | State of an instant (0-conf) claim attempt. Unset when none was attempted. |

## Add event listener

```dart
class SdkListener implements EventListener {
  final _eventStreamController = StreamController<SdkEvent>.broadcast();
  Stream<SdkEvent> get eventStream => _eventStreamController.stream;

  @override
  Future<void> onEvent(SdkEvent event) async {
    switch (event) {
      case SyncedSdkEvent():
        // Data has been synchronized with the network. When this event is received,
        // it is recommended to refresh the payment list and wallet balance.
        break;
      case NewDepositsSdkEvent(:final newDeposits):
        // Detected deposits, as DepositInfo. Only those with isMature set
        // have enough confirmations to be claimed. Show the rest as pending.
        final _ = newDeposits;
        break;
      case UnclaimedDepositsSdkEvent(:final unclaimedDeposits):
        // Deposits the SDK could not claim. Each claimError says why,
        // most often the fee exceeded the configured maximum.
        final _ = unclaimedDeposits;
        break;
      case ClaimedDepositsSdkEvent(:final claimedDeposits):
        // Deposits claimed into the wallet. An instant (0-conf) claim is
        // reported here on submission and settles shortly after.
        final _ = claimedDeposits;
        break;
      case PaymentSucceededSdkEvent(:final payment):
        // A payment completed. The cached balance is already refreshed,
        // so getInfo returns the new value.
        final _ = payment;
        break;
      case PaymentPendingSdkEvent(:final payment):
        // A payment is awaiting confirmation. It arrives again as
        // succeeded or failed once it settles.
        final _ = payment;
        break;
      case PaymentFailedSdkEvent(:final payment):
        // A payment failed. payment.details carries the method-specific
        // context to show the user.
        final _ = payment;
        break;
      case PaymentMetadataUpdatedSdkEvent(:final payment):
        // Details of a payment already reported changed, such as the
        // conversion info of a cross-chain receive.
        final _ = payment;
        break;
      case AutoOptimizationSdkEvent(:final optimizationEvent):
        // Background optimizer progress: started, round completed, or a
        // terminal outcome. Manual optimizeLeaves calls do not emit these.
        final _ = optimizationEvent;
        break;
      case LightningAddressChangedSdkEvent(:final lightningAddress):
        // The lightning address changed on another device. Unset when the
        // address was deleted.
        final _ = lightningAddress;
        break;
      case UnilateralExitStateChangedSdkEvent():
        // The unilateral exit state changed, so a previously exported
        // one is now out of date. Export it again.
        break;
      case StableBalanceConversionFailedSdkEvent(:final retryInSecs):
        // A stable balance conversion failed. When retryInSecs is set,
        // the SDK retries after it.
        final _ = retryInSecs;
        break;
      case RecoverableFundsSdkEvent(:final recoverableFundsSats):
        // Funds left the balance and wait to be recovered on-chain.
        // Quote their recovery with prepareRecoverFunds.
        final _ = recoverableFundsSats;
        break;
    }
    _eventStreamController.add(event);
  }
}

Future<String> addEventListener(BreezSdk sdk, SdkListener listener) async {
  String listenerId = await sdk.addEventListener(listener: listener);
  return listenerId;
}
```



**Developer note**

If your listener can throw, catch errors inside it. The SDK can't recover from an exception that escapes `onEvent`, which can stop the app or leave the SDK broken.

## Remove event listener

When you no longer need to listen to events, you can remove the listener.

```dart
Future<void> removeEventListener(BreezSdk sdk, String listenerId) async {
  await sdk.removeEventListener(id: listenerId);
}
```
