# Listening to events

The SDK emits several events to provide the application with an up-to-date state of the SDK or ongoing payments.

## Event reference

| Event | Payload | What it means and what to do |
| --- | --- | --- |
| `SdkEventSynced` | none | The wallet finished syncing with the network. Refresh the balance and the payment list. See [getting the SDK info](get_info.md). |
| `SdkEventPaymentSucceeded` | `Payment` | A payment completed. The SDK refreshes its cached balance before emitting this, so `GetInfo` returns the new value. |
| `SdkEventPaymentPending` | `Payment` | A payment is in flight. The same payment is emitted again as succeeded or failed once it settles. |
| `SdkEventPaymentFailed` | `Payment` | A payment failed. Its `Details` carry the method-specific context to show the user. |
| `SdkEventPaymentMetadataUpdated` | `Payment` | Details of a payment already reported changed, for example the conversion info of a cross-chain receive that arrived after the payment settled. |
| `SdkEventNewDeposits` | `DepositInfo` list | On-chain deposits were detected, possibly while still unconfirmed. Show them as pending until claimed: some may be credited early through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `SdkEventClaimedDeposits` | `DepositInfo` list | Deposits were claimed into the wallet. The matching payment is emitted separately as `SdkEventPaymentSucceeded`. |
| `SdkEventUnclaimedDeposits` | `DepositInfo` list | The SDK could not claim these. Read `ClaimError` for the reason, then claim manually or refund. See [claiming on-chain deposits](onchain_claims.md). |
| `SdkEventAutoOptimization` | `AutoOptimizationEvent` | Progress of the background leaf optimizer. Manual `OptimizeLeaves` calls do not emit this. See [custom leaf optimization](optimize.md). |
| `SdkEventLightningAddressChanged` | `LightningAddressInfo`, unset when the address was deleted | The Lightning address changed on another device. See [receiving payments using LNURL-Pay](receive_lnurl_pay.md). |
| `SdkEventRecoverableFunds` | `RecoverableFundsSats` | A sync found new funds that left the balance and wait to be recovered on-chain. Carries the new total `GetInfo` reports. See [recovering funds](recover_funds.md). |
| `SdkEventUnilateralExitStateChanged` | none | An exit state exported earlier is now out of date. Export it again. See [backing up the exit data](recover_funds.md#back-up-the-exit-data). |
| `SdkEventStableBalanceConversionFailed` | `StableBalanceConversionKind`, `Error`, `RetryInSecs` | A Stable Balance conversion failed. When `RetryInSecs` is set, the SDK retries after it. See [stable balance](stable_balance.md). |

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
| `ClaimError` | Why the last claim attempt failed. Set on `SdkEventUnclaimedDeposits`. |
| `RefundTx`, `RefundTxId` | The refund transaction, once one has been created. |
| `RefundState` | How far the refund has got towards the network. Read it through `ListUnclaimedDeposits`: a refunded deposit no longer appears in these events. See [tracking a refund](onchain_refunds.md#tracking-a-refund). |
| `InstantClaimStatus` | State of an instant (0-conf) claim attempt. Unset when none was attempted. |

## Add event listener

```go
type SdkListener struct{}

func (SdkListener) OnEvent(e breez_sdk_spark.SdkEvent) {
	switch event := e.(type) {
	case breez_sdk_spark.SdkEventSynced:
		// Data has been synchronized with the network. When this event is received,
		// it is recommended to refresh the payment list and wallet balance.
	case breez_sdk_spark.SdkEventNewDeposits:
		// Detected deposits, as DepositInfo. Only those with IsMature set
		// have enough confirmations to be claimed. Show the rest as pending.
		newDeposits := event.NewDeposits
		_ = newDeposits
	case breez_sdk_spark.SdkEventUnclaimedDeposits:
		// Deposits the SDK could not claim. Each ClaimError says why,
		// most often the fee exceeded the configured maximum.
		unclaimedDeposits := event.UnclaimedDeposits
		_ = unclaimedDeposits
	case breez_sdk_spark.SdkEventClaimedDeposits:
		// Deposits claimed into the wallet. An instant (0-conf) claim is
		// reported here on submission and settles shortly after.
		claimedDeposits := event.ClaimedDeposits
		_ = claimedDeposits
	case breez_sdk_spark.SdkEventPaymentSucceeded:
		// A payment completed. The cached balance is already refreshed,
		// so GetInfo returns the new value.
		payment := event.Payment
		_ = payment
	case breez_sdk_spark.SdkEventPaymentPending:
		// A payment is awaiting confirmation. It arrives again as
		// succeeded or failed once it settles.
		pendingPayment := event.Payment
		_ = pendingPayment
	case breez_sdk_spark.SdkEventPaymentFailed:
		// A payment failed. payment.Details carries the method-specific
		// context to show the user.
		failedPayment := event.Payment
		_ = failedPayment
	case breez_sdk_spark.SdkEventPaymentMetadataUpdated:
		// Details of a payment already reported changed, such as the
		// conversion info of a cross-chain receive.
		updatedPayment := event.Payment
		_ = updatedPayment
	case breez_sdk_spark.SdkEventAutoOptimization:
		// Background optimizer progress: started, round completed, or a
		// terminal outcome. Manual OptimizeLeaves calls do not emit these.
		optimizationEvent := event.OptimizationEvent
		_ = optimizationEvent
	case breez_sdk_spark.SdkEventLightningAddressChanged:
		// The lightning address changed on another device. Unset when the
		// address was deleted.
		lightningAddress := event.LightningAddress
		_ = lightningAddress
	case breez_sdk_spark.SdkEventUnilateralExitStateChanged:
		// The unilateral exit state changed, so a previously exported
		// one is now out of date. Export it again.
	case breez_sdk_spark.SdkEventStableBalanceConversionFailed:
		// A stable balance conversion failed. When retryInSecs is set,
		// the SDK retries after it.
		conversion := event.Conversion
		retryInSecs := event.RetryInSecs
		_ = conversion
		_ = retryInSecs
	case breez_sdk_spark.SdkEventRecoverableFunds:
		// Funds left the balance and wait to be recovered on-chain.
		// Quote their recovery with PrepareRecoverFunds.
		recoverableFundsSats := event.RecoverableFundsSats
		_ = recoverableFundsSats
	default:
		// Handle any future event types
	}
}

func AddEventListener(sdk *breez_sdk_spark.BreezSdk, listener SdkListener) string {
	return sdk.AddEventListener(listener)
}
```



**Developer note**

If your listener can throw, catch errors inside it. The SDK can't recover from an exception that escapes `OnEvent`, which can stop the app or leave the SDK broken.

## Remove event listener

When you no longer need to listen to events, you can remove the listener.

```go
func RemoveEventListener(sdk *breez_sdk_spark.BreezSdk, listenerId string) bool {
	return sdk.RemoveEventListener(listenerId)
}
```
