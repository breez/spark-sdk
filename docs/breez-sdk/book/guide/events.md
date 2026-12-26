# Listening to events

The SDK emits several events to provide the application with an up-to-date state of the SDK or ongoing payments.

## Event reference

| Event | Payload | What it means and what to do |
| --- | --- | --- |
| `SdkEvent::Synced` | none | The wallet finished syncing with the network. Refresh the balance and the payment list. See [getting the SDK info](get_info.md). |
| `SdkEvent::PaymentSucceeded` | `Payment` | A payment completed. The SDK refreshes its cached balance before emitting this, so `get_info` returns the new value. |
| `SdkEvent::PaymentPending` | `Payment` | A payment is in flight. The same payment is emitted again as succeeded or failed once it settles. |
| `SdkEvent::PaymentFailed` | `Payment` | A payment failed. Its `details` carry the method-specific context to show the user. |
| `SdkEvent::PaymentMetadataUpdated` | `Payment` | Details of a payment already reported changed, for example the conversion info of a cross-chain receive that arrived after the payment settled. |
| `SdkEvent::NewDeposits` | `DepositInfo` list | On-chain deposits were detected, possibly while still unconfirmed. Show them as pending until claimed: some may be credited early through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `SdkEvent::ClaimedDeposits` | `DepositInfo` list | Deposits were claimed into the wallet. The matching payment is emitted separately as `SdkEvent::PaymentSucceeded`. |
| `SdkEvent::UnclaimedDeposits` | `DepositInfo` list | The SDK could not claim these. Read `claim_error` for the reason, then claim manually or refund. See [claiming on-chain deposits](onchain_claims.md). |
| `SdkEvent::AutoOptimization` | `AutoOptimizationEvent` | Progress of the background leaf optimizer. Manual `optimize_leaves` calls do not emit this. See [custom leaf optimization](optimize.md). |
| `SdkEvent::LightningAddressChanged` | `LightningAddressInfo`, unset when the address was deleted | The Lightning address changed on another device. See [receiving payments using LNURL-Pay](receive_lnurl_pay.md). |
| `SdkEvent::RecoverableFunds` | `recoverable_funds_sats` | A sync found new funds that left the balance and wait to be recovered on-chain. Carries the new total `get_info` reports. See [recovering funds](recover_funds.md). |
| `SdkEvent::UnilateralExitStateChanged` | none | An exit state exported earlier is now out of date. Export it again. See [backing up the exit data](recover_funds.md#back-up-the-exit-data). |
| `SdkEvent::StableBalanceConversionFailed` | `StableBalanceConversionKind`, `error`, `retry_in_secs` | A Stable Balance conversion failed. When `retry_in_secs` is set, the SDK retries after it. See [stable balance](stable_balance.md). |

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
| `amount_sats` | Deposit value in satoshis. |
| `is_mature` | Whether the deposit has reached the standard claim depth (3 confirmations). Deposits below it can still be credited through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `claim_error` | Why the last claim attempt failed. Set on `SdkEvent::UnclaimedDeposits`. |
| `refund_tx`, `refund_tx_id` | The refund transaction, once one has been created. |
| `refund_state` | How far the refund has got towards the network. Read it through `list_unclaimed_deposits`: a refunded deposit no longer appears in these events. See [tracking a refund](onchain_refunds.md#tracking-a-refund). |
| `instant_claim_status` | State of an instant (0-conf) claim attempt. Unset when none was attempted. |

## Add event listener

### Rust

```rust
pub(crate) struct SdkEventListener {}

#[async_trait::async_trait]
impl EventListener for SdkEventListener {
    async fn on_event(&self, e: SdkEvent) {
        match e {
            SdkEvent::Synced => {
                // Data has been synchronized with the network. When this event is received,
                // it is recommended to refresh the payment list and wallet balance.
            }
            SdkEvent::NewDeposits { new_deposits } => {
                // Detected deposits, as DepositInfo. Only those with is_mature set
                // have enough confirmations to be claimed. Show the rest as pending.
            }
            SdkEvent::UnclaimedDeposits { unclaimed_deposits } => {
                // Deposits the SDK could not claim. Each claim_error says why,
                // most often the fee exceeded the configured maximum.
            }
            SdkEvent::ClaimedDeposits { claimed_deposits } => {
                // Deposits claimed into the wallet. An instant (0-conf) claim is
                // reported here on submission and settles shortly after.
            }
            SdkEvent::PaymentSucceeded { payment } => {
                // A payment completed. The cached balance is already refreshed,
                // so get_info returns the new value.
            }
            SdkEvent::PaymentPending { payment } => {
                // A payment is awaiting confirmation. It arrives again as
                // succeeded or failed once it settles.
            }
            SdkEvent::PaymentFailed { payment } => {
                // A payment failed. payment.details carries the method-specific
                // context to show the user.
            }
            SdkEvent::PaymentMetadataUpdated { payment } => {
                // Details of a payment already reported changed, such as the
                // conversion info of a cross-chain receive.
            }
            SdkEvent::AutoOptimization { optimization_event } => {
                // Background optimizer progress: started, round completed, or a
                // terminal outcome. Manual optimize_leaves calls do not emit these.
            }
            SdkEvent::LightningAddressChanged { lightning_address } => {
                // The lightning address changed on another device. Unset when the
                // address was deleted.
            }
            SdkEvent::UnilateralExitStateChanged => {
                // The unilateral exit state changed, so a previously exported
                // one is now out of date. Export it again.
            }
            SdkEvent::StableBalanceConversionFailed {
                conversion,
                error,
                retry_in_secs,
            } => {
                // A stable balance conversion failed. When retry_in_secs is set,
                // the SDK retries after it.
            }
            SdkEvent::RecoverableFunds {
                recoverable_funds_sats,
            } => {
                // Funds left the balance and wait to be recovered on-chain.
                // Quote their recovery with prepare_recover_funds.
            }
        }
    }
}

pub(crate) async fn add_event_listener(
    sdk: &BreezSdk,
    listener: Box<SdkEventListener>,
) -> Result<String> {
    let listener_id = sdk.add_event_listener(listener).await;
    Ok(listener_id)
}
```

### Swift

```swift
class SdkEventListener: EventListener {
    func onEvent(event: SdkEvent) async {
        switch event {
        case .synced:
            // Data has been synchronized with the network. When this event is received,
            // it is recommended to refresh the payment list and wallet balance.
            break
        case .newDeposits(let newDeposits):
            // Detected deposits, as DepositInfo. Only those with isMature set
            // have enough confirmations to be claimed. Show the rest as pending.
            let _ = newDeposits
        case .unclaimedDeposits(let unclaimedDeposits):
            // Deposits the SDK could not claim. Each claimError says why,
            // most often the fee exceeded the configured maximum.
            let _ = unclaimedDeposits
        case .claimedDeposits(let claimedDeposits):
            // Deposits claimed into the wallet. An instant (0-conf) claim is
            // reported here on submission and settles shortly after.
            let _ = claimedDeposits
        case .paymentSucceeded(let paymentSucceeded):
            // A payment completed. The cached balance is already refreshed,
            // so getInfo returns the new value.
            let _ = paymentSucceeded
        case .paymentPending(let paymentPending):
            // A payment is awaiting confirmation. It arrives again as
            // succeeded or failed once it settles.
            let _ = paymentPending
        case .paymentFailed(let paymentFailed):
            // A payment failed. payment.details carries the method-specific
            // context to show the user.
            let _ = paymentFailed
        case .paymentMetadataUpdated(let paymentMetadataUpdated):
            // Details of a payment already reported changed, such as the
            // conversion info of a cross-chain receive.
            let _ = paymentMetadataUpdated
        case .autoOptimization(let optimizationEvent):
            // Background optimizer progress: started, round completed, or a
            // terminal outcome. Manual optimizeLeaves calls do not emit these.
            let _ = optimizationEvent
        case .lightningAddressChanged(let lightningAddress):
            // The lightning address changed on another device. Unset when the
            // address was deleted.
            let _ = lightningAddress
        case .unilateralExitStateChanged:
            // The unilateral exit state changed, so a previously exported
            // one is now out of date. Export it again.
            break
        case .stableBalanceConversionFailed(let conversion, _, let retryInSecs):
            // A stable balance conversion failed. When retryInSecs is set,
            // the SDK retries after it.
            let _ = conversion
            let _ = retryInSecs
        case .recoverableFunds(let recoverableFundsSats):
            // Funds left the balance and wait to be recovered on-chain.
            // Quote their recovery with prepareRecoverFunds.
            let _ = recoverableFundsSats
        default:
            // Handle any future event types
            break
        }
    }
}

func addEventListener(sdk: BreezSdk, listener: SdkEventListener) async -> String {
    let listenerId = await sdk.addEventListener(listener: listener)
    return listenerId
}
```

### Kotlin

```kotlin
class SdkListener : EventListener {
    override suspend fun onEvent(e: SdkEvent) {
        when (e) {
            is SdkEvent.Synced -> {
                // Data has been synchronized with the network. When this event is received,
                // it is recommended to refresh the payment list and wallet balance.
            }
            is SdkEvent.NewDeposits -> {
                // Detected deposits, as DepositInfo. Only those with isMature set
                // have enough confirmations to be claimed. Show the rest as pending.
                val newDeposits = e.newDeposits
            }
            is SdkEvent.UnclaimedDeposits -> {
                // Deposits the SDK could not claim. Each claimError says why,
                // most often the fee exceeded the configured maximum.
                val unclaimedDeposits = e.unclaimedDeposits
            }
            is SdkEvent.ClaimedDeposits -> {
                // Deposits claimed into the wallet. An instant (0-conf) claim is
                // reported here on submission and settles shortly after.
                val claimedDeposits = e.claimedDeposits
            }
            is SdkEvent.PaymentSucceeded -> {
                // A payment completed. The cached balance is already refreshed,
                // so getInfo returns the new value.
                val payment = e.payment
            }
            is SdkEvent.PaymentPending -> {
                // A payment is awaiting confirmation. It arrives again as
                // succeeded or failed once it settles.
                val pendingPayment = e.payment
            }
            is SdkEvent.PaymentFailed -> {
                // A payment failed. payment.details carries the method-specific
                // context to show the user.
                val failedPayment = e.payment
            }
            is SdkEvent.PaymentMetadataUpdated -> {
                // Details of a payment already reported changed, such as the
                // conversion info of a cross-chain receive.
                val updatedPayment = e.payment
            }
            is SdkEvent.AutoOptimization -> {
                // Background optimizer progress: started, round completed, or a
                // terminal outcome. Manual optimizeLeaves calls do not emit these.
                val optimizationEvent = e.optimizationEvent
            }
            is SdkEvent.LightningAddressChanged -> {
                // The lightning address changed on another device. Unset when the
                // address was deleted.
                val lightningAddress = e.lightningAddress
            }
            is SdkEvent.UnilateralExitStateChanged -> {
                // The unilateral exit state changed, so a previously exported
                // one is now out of date. Export it again.
            }
            is SdkEvent.StableBalanceConversionFailed -> {
                // A stable balance conversion failed. When retryInSecs is set,
                // the SDK retries after it.
                val conversion = e.conversion
                val retryInSecs = e.retryInSecs
            }
            is SdkEvent.RecoverableFunds -> {
                // Funds left the balance and wait to be recovered on-chain.
                // Quote their recovery with prepareRecoverFunds.
                val recoverableFundsSats = e.recoverableFundsSats
            }
            else -> {
                // Handle any future event types
            }
        }
    }
}

suspend fun addEventListener(sdk: BreezSdk, listener: SdkListener): String? {
    try {
        val listenerId = sdk.addEventListener(listener)
        return listenerId
    } catch (e: Exception) {
        // handle error
        return null
    }
}
```

### C#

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

### Javascript (Wasm)

```typescript
class JsEventListener {
  onEvent = async (event: SdkEvent) => {
    switch (event.type) {
      case 'synced': {
        // Data has been synchronized with the network. When this event is received,
        // it is recommended to refresh the payment list and wallet balance.
        break
      }
      case 'newDeposits': {
        // Detected deposits, as DepositInfo. Only those with isMature set
        // have enough confirmations to be claimed. Show the rest as pending.
        const newDeposits = event.newDeposits
        break
      }
      case 'unclaimedDeposits': {
        // Deposits the SDK could not claim. Each claimError says why,
        // most often the fee exceeded the configured maximum.
        const unclaimedDeposits = event.unclaimedDeposits
        break
      }
      case 'claimedDeposits': {
        // Deposits claimed into the wallet. An instant (0-conf) claim is
        // reported here on submission and settles shortly after.
        const claimedDeposits = event.claimedDeposits
        break
      }
      case 'paymentSucceeded': {
        // A payment completed. The cached balance is already refreshed,
        // so getInfo returns the new value.
        const payment = event.payment
        break
      }
      case 'paymentPending': {
        // A payment is awaiting confirmation. It arrives again as
        // succeeded or failed once it settles.
        const pendingPayment = event.payment
        break
      }
      case 'paymentFailed': {
        // A payment failed. payment.details carries the method-specific
        // context to show the user.
        const failedPayment = event.payment
        break
      }
      case 'paymentMetadataUpdated': {
        // Details of a payment already reported changed, such as the
        // conversion info of a cross-chain receive.
        const updatedPayment = event.payment
        break
      }
      case 'autoOptimization': {
        // Background optimizer progress: started, round completed, or a
        // terminal outcome. Manual optimizeLeaves calls do not emit these.
        const optimizationEvent = event.optimizationEvent
        break
      }
      case 'lightningAddressChanged': {
        // The lightning address changed on another device. Unset when the
        // address was deleted.
        const lightningAddress = event.lightningAddress
        break
      }
      case 'unilateralExitStateChanged': {
        // The unilateral exit state changed, so a previously exported
        // one is now out of date. Export it again.
        break
      }
      case 'stableBalanceConversionFailed': {
        // A stable balance conversion failed. When retryInSecs is set,
        // the SDK retries after it.
        const conversion = event.conversion
        const retryInSecs = event.retryInSecs
        break
      }
      case 'recoverableFunds': {
        // Funds left the balance and wait to be recovered on-chain.
        // Quote their recovery with prepareRecoverFunds.
        const recoverableFundsSats = event.recoverableFundsSats
        break
      }
      default: {
        // Handle any future event types
        break
      }
    }
  }
}

const eventListener = new JsEventListener()

const listenerId = await sdk.addEventListener(eventListener)
```

### React Native

```typescript
class JsEventListener {
  onEvent = async (event: SdkEvent) => {
    if (event.tag === SdkEvent_Tags.Synced) {
      // Data has been synchronized with the network. When this event is received,
      // it is recommended to refresh the payment list and wallet balance.
    } else if (event.tag === SdkEvent_Tags.NewDeposits) {
      // Detected deposits, as DepositInfo. Only those with isMature set
      // have enough confirmations to be claimed. Show the rest as pending.
      const newDeposits = event.inner.newDeposits
    } else if (event.tag === SdkEvent_Tags.UnclaimedDeposits) {
      // Deposits the SDK could not claim. Each claimError says why,
      // most often the fee exceeded the configured maximum.
      const unclaimedDeposits = event.inner.unclaimedDeposits
    } else if (event.tag === SdkEvent_Tags.ClaimedDeposits) {
      // Deposits claimed into the wallet. An instant (0-conf) claim is
      // reported here on submission and settles shortly after.
      const claimedDeposits = event.inner.claimedDeposits
    } else if (event.tag === SdkEvent_Tags.PaymentSucceeded) {
      // A payment completed. The cached balance is already refreshed,
      // so getInfo returns the new value.
      const payment = event.inner.payment
    } else if (event.tag === SdkEvent_Tags.PaymentPending) {
      // A payment is awaiting confirmation. It arrives again as
      // succeeded or failed once it settles.
      const pendingPayment = event.inner.payment
    } else if (event.tag === SdkEvent_Tags.PaymentFailed) {
      // A payment failed. payment.details carries the method-specific
      // context to show the user.
      const failedPayment = event.inner.payment
    } else if (event.tag === SdkEvent_Tags.PaymentMetadataUpdated) {
      // Details of a payment already reported changed, such as the
      // conversion info of a cross-chain receive.
      const updatedPayment = event.inner.payment
    } else if (event.tag === SdkEvent_Tags.AutoOptimization) {
      // Background optimizer progress: started, round completed, or a
      // terminal outcome. Manual optimizeLeaves calls do not emit these.
      const optimizationEvent = event.inner.optimizationEvent
    } else if (event.tag === SdkEvent_Tags.LightningAddressChanged) {
      // The lightning address changed on another device. Unset when the
      // address was deleted.
      const lightningAddress = event.inner.lightningAddress
    } else if (event.tag === SdkEvent_Tags.UnilateralExitStateChanged) {
      // The unilateral exit state changed, so a previously exported
      // one is now out of date. Export it again.
    } else if (event.tag === SdkEvent_Tags.StableBalanceConversionFailed) {
      // A stable balance conversion failed. When retryInSecs is set,
      // the SDK retries after it.
      const conversion = event.inner.conversion
      const retryInSecs = event.inner.retryInSecs
    } else if (event.tag === SdkEvent_Tags.RecoverableFunds) {
      // Funds left the balance and wait to be recovered on-chain.
      // Quote their recovery with prepareRecoverFunds.
      const recoverableFundsSats = event.inner.recoverableFundsSats
    } else {
      // Handle any future event types
    }
  }
}

const eventListener = new JsEventListener()

const listenerId = await sdk.addEventListener(eventListener)
```

### Flutter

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

### Python

```python
class SdkListener(EventListener):
    async def on_event(self, event: SdkEvent):
        if isinstance(event, SdkEvent.SYNCED):
            # Data has been synchronized with the network. When this event is received,
            # it is recommended to refresh the payment list and wallet balance.
            pass
        elif isinstance(event, SdkEvent.NEW_DEPOSITS):
            # Detected deposits, as DepositInfo. Only those with is_mature set
            # have enough confirmations to be claimed. Show the rest as pending.
            new_deposits = event.new_deposits
        elif isinstance(event, SdkEvent.UNCLAIMED_DEPOSITS):
            # Deposits the SDK could not claim. Each claim_error says why,
            # most often the fee exceeded the configured maximum.
            unclaimed_deposits = event.unclaimed_deposits
        elif isinstance(event, SdkEvent.CLAIMED_DEPOSITS):
            # Deposits claimed into the wallet. An instant (0-conf) claim is
            # reported here on submission and settles shortly after.
            claimed_deposits = event.claimed_deposits
        elif isinstance(event, SdkEvent.PAYMENT_SUCCEEDED):
            # A payment completed. The cached balance is already refreshed,
            # so get_info returns the new value.
            payment = event.payment
        elif isinstance(event, SdkEvent.PAYMENT_PENDING):
            # A payment is awaiting confirmation. It arrives again as
            # succeeded or failed once it settles.
            pending_payment = event.payment
        elif isinstance(event, SdkEvent.PAYMENT_FAILED):
            # A payment failed. payment.details carries the method-specific
            # context to show the user.
            failed_payment = event.payment
        elif isinstance(event, SdkEvent.PAYMENT_METADATA_UPDATED):
            # Details of a payment already reported changed, such as the
            # conversion info of a cross-chain receive.
            updated_payment = event.payment
        elif isinstance(event, SdkEvent.AUTO_OPTIMIZATION):
            # Background optimizer progress: started, round completed, or a
            # terminal outcome. Manual optimize_leaves calls do not emit these.
            optimization_event = event.optimization_event
        elif isinstance(event, SdkEvent.LIGHTNING_ADDRESS_CHANGED):
            # The lightning address changed on another device. Unset when the
            # address was deleted.
            lightning_address = event.lightning_address
        elif isinstance(event, SdkEvent.UNILATERAL_EXIT_STATE_CHANGED):
            # The unilateral exit state changed, so a previously exported
            # one is now out of date. Export it again.
            pass
        elif isinstance(event, SdkEvent.STABLE_BALANCE_CONVERSION_FAILED):
            # A stable balance conversion failed. When retry_in_secs is set,
            # the SDK retries after it.
            conversion = event.conversion
            retry_in_secs = event.retry_in_secs
        elif isinstance(event, SdkEvent.RECOVERABLE_FUNDS):
            # Funds left the balance and wait to be recovered on-chain.
            # Quote their recovery with prepare_recover_funds.
            recoverable_funds_sats = event.recoverable_funds_sats
        else:
            # Handle any future event types
            pass


async def add_event_listener(sdk: BreezSdk, listener: SdkListener):
    try:
        listener_id = await sdk.add_event_listener(listener=listener)
        return listener_id
    except Exception as error:
        logging.error(error)
        raise
```

### Go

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

If your listener can throw, catch errors inside it. The SDK can't recover from an exception that escapes `on_event`, which can stop the app or leave the SDK broken.

## Remove event listener

When you no longer need to listen to events, you can remove the listener.

### Rust

```rust
pub(crate) async fn remove_event_listener(sdk: &BreezSdk, listener_id: &str) -> Result<()> {
    sdk.remove_event_listener(listener_id).await;
    Ok(())
}
```

### Swift

```swift
func removeEventListener(sdk: BreezSdk, listenerId: String) async {
    await sdk.removeEventListener(id: listenerId)
}
```

### Kotlin

```kotlin
suspend fun removeEventListener(sdk: BreezSdk, listenerId: String)  {
    try {
        sdk.removeEventListener(listenerId)
    } catch (e: Exception) {
        // handle error
    }
}
```

### C#

```csharp
async Task RemoveEventListener(BreezSdk sdk, string listenerId)
{
    await sdk.RemoveEventListener(id: listenerId);
}
```

### Javascript (Wasm)

```typescript
await sdk.removeEventListener(listenerId)
```

### React Native

```typescript
await sdk.removeEventListener(listenerId)
```

### Flutter

```dart
Future<void> removeEventListener(BreezSdk sdk, String listenerId) async {
  await sdk.removeEventListener(id: listenerId);
}
```

### Python

```python
async def remove_event_listener(sdk: BreezSdk, listener_id: str):
    try:
        await sdk.remove_event_listener(id=listener_id)
    except Exception as error:
        logging.error(error)
        raise
```

### Go

```go
func RemoveEventListener(sdk *breez_sdk_spark.BreezSdk, listenerId string) bool {
	return sdk.RemoveEventListener(listenerId)
}
```



---

Identifier casing: `get_info` here is `getInfo` in Swift, Kotlin, JavaScript, React Native and Flutter, and `GetInfo` in Go and C#. Enum variants: `SdkEvent::Synced` is `SdkEvent.SYNCED` in Python, `SdkEvent.synced` in Swift and Flutter, `SdkEventSynced` in Go, and `SdkEvent.Synced` elsewhere.
