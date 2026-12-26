# Listening to events

The SDK emits several events to provide the application with an up-to-date state of the SDK or ongoing payments.

## Event reference

| Event | Payload | What it means and what to do |
| --- | --- | --- |
| `SdkEvent.SYNCED` | none | The wallet finished syncing with the network. Refresh the balance and the payment list. See [getting the SDK info](get_info.md). |
| `SdkEvent.PAYMENT_SUCCEEDED` | `Payment` | A payment completed. The SDK refreshes its cached balance before emitting this, so `get_info` returns the new value. |
| `SdkEvent.PAYMENT_PENDING` | `Payment` | A payment is in flight. The same payment is emitted again as succeeded or failed once it settles. |
| `SdkEvent.PAYMENT_FAILED` | `Payment` | A payment failed. Its `details` carry the method-specific context to show the user. |
| `SdkEvent.PAYMENT_METADATA_UPDATED` | `Payment` | Details of a payment already reported changed, for example the conversion info of a cross-chain receive that arrived after the payment settled. |
| `SdkEvent.NEW_DEPOSITS` | `DepositInfo` list | On-chain deposits were detected, possibly while still unconfirmed. Show them as pending until claimed: some may be credited early through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| `SdkEvent.CLAIMED_DEPOSITS` | `DepositInfo` list | Deposits were claimed into the wallet. The matching payment is emitted separately as `SdkEvent.PAYMENT_SUCCEEDED`. |
| `SdkEvent.UNCLAIMED_DEPOSITS` | `DepositInfo` list | The SDK could not claim these. Read `claim_error` for the reason, then claim manually or refund. See [claiming on-chain deposits](onchain_claims.md). |
| `SdkEvent.AUTO_OPTIMIZATION` | `AutoOptimizationEvent` | Progress of the background leaf optimizer. Manual `optimize_leaves` calls do not emit this. See [custom leaf optimization](optimize.md). |
| `SdkEvent.LIGHTNING_ADDRESS_CHANGED` | `LightningAddressInfo`, unset when the address was deleted | The Lightning address changed on another device. See [receiving payments using LNURL-Pay](receive_lnurl_pay.md). |
| `SdkEvent.RECOVERABLE_FUNDS` | `recoverable_funds_sats` | A sync found new funds that left the balance and wait to be recovered on-chain. Carries the new total `get_info` reports. See [recovering funds](recover_funds.md). |
| `SdkEvent.UNILATERAL_EXIT_STATE_CHANGED` | none | An exit state exported earlier is now out of date. Export it again. See [backing up the exit data](recover_funds.md#back-up-the-exit-data). |
| `SdkEvent.STABLE_BALANCE_CONVERSION_FAILED` | `StableBalanceConversionKind`, `error`, `retry_in_secs` | A Stable Balance conversion failed. When `retry_in_secs` is set, the SDK retries after it. See [stable balance](stable_balance.md). |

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
| `claim_error` | Why the last claim attempt failed. Set on `SdkEvent.UNCLAIMED_DEPOSITS`. |
| `refund_tx`, `refund_tx_id` | The refund transaction, once one has been created. |
| `refund_state` | How far the refund has got towards the network. Read it through `list_unclaimed_deposits`: a refunded deposit no longer appears in these events. See [tracking a refund](onchain_refunds.md#tracking-a-refund). |
| `instant_claim_status` | State of an instant (0-conf) claim attempt. Unset when none was attempted. |

## Add event listener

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



**Developer note**

If your listener can throw, catch errors inside it. The SDK can't recover from an exception that escapes `on_event`, which can stop the app or leave the SDK broken.

## Remove event listener

When you no longer need to listen to events, you can remove the listener.

```python
async def remove_event_listener(sdk: BreezSdk, listener_id: str):
    try:
        await sdk.remove_event_listener(id=listener_id)
    except Exception as error:
        logging.error(error)
        raise
```
