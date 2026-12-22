# Listening to events

The SDK emits several events to provide the application with an up-to-date state of the SDK or ongoing payments.

## Event reference

| Event | Payload | What it means and what to do |
| --- | --- | --- |
| {{#enum SdkEvent::Synced}} | none | The wallet finished syncing with the network. Refresh the balance and the payment list. The balance holds what has been claimed so far, and {{#name pending_claims}} in {{#name get_info}} says whether more is coming. See [getting the SDK info](get_info.md). |
| {{#enum SdkEvent::PaymentSucceeded}} | {{#name Payment}} | A payment completed. The SDK refreshes its cached balance before emitting this, so {{#name get_info}} returns the new value. |
| {{#enum SdkEvent::PaymentPending}} | {{#name Payment}} | A payment is in flight. The same payment is emitted again as succeeded or failed once it settles. |
| {{#enum SdkEvent::PaymentFailed}} | {{#name Payment}} | A payment failed. Its {{#name details}} carry the method-specific context to show the user. |
| {{#enum SdkEvent::PaymentMetadataUpdated}} | {{#name Payment}} | Details of a payment already reported changed, for example the conversion info of a cross-chain receive that arrived after the payment settled. |
| {{#enum SdkEvent::NewDeposits}} | {{#name DepositInfo}} list | On-chain deposits were detected, possibly while still unconfirmed. Show them as pending until claimed: some may be credited early through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| {{#enum SdkEvent::ClaimedDeposits}} | {{#name DepositInfo}} list | Deposits were claimed into the wallet. The matching payment is emitted separately as {{#enum SdkEvent::PaymentSucceeded}}. |
| {{#enum SdkEvent::UnclaimedDeposits}} | {{#name DepositInfo}} list | The SDK could not claim these. Read {{#name claim_error}} for the reason, then claim manually or refund. See [claiming on-chain deposits](onchain_claims.md). |
| {{#enum SdkEvent::AutoOptimization}} | {{#name AutoOptimizationEvent}} | Progress of the background leaf optimizer. Manual {{#name optimize_leaves}} calls do not emit this. See [custom leaf optimization](optimize.md). |
| {{#enum SdkEvent::LightningAddressChanged}} | {{#name LightningAddressInfo}}, unset when the address was deleted | The Lightning address changed on another device. See [receiving payments using LNURL-Pay](receive_lnurl_pay.md). |
| {{#enum SdkEvent::RecoverableFunds}} | {{#name recoverable_funds_sats}} | A sync found new funds that left the balance and wait to be recovered on-chain. Carries the new total {{#name get_info}} reports. See [recovering funds](recover_funds.md). |
| {{#enum SdkEvent::UnilateralExitStateChanged}} | none | An exit state exported earlier is now out of date. Export it again. See [backing up the exit data](recover_funds.md#back-up-the-exit-data). |
| {{#enum SdkEvent::StableBalanceConversionFailed}} | {{#name StableBalanceConversionKind}}, {{#name error}}, {{#name retry_in_secs}} | A Stable Balance conversion failed. When {{#name retry_in_secs}} is set, the SDK retries after it. See [stable balance](stable_balance.md). |

A payment event can repeat with the same status. When the SDK cannot store a payment it
just sent, it still emits the event, and the sync that later stores the payment emits it
again. Match payment events by the payment's {{#name id}} and treat a repeat as an update,
so the user is not notified twice.

Many transfers can wait to be claimed at once, for example after restoring a wallet. Most of
them send a {{#enum SdkEvent::PaymentPending}} event and later a
{{#enum SdkEvent::PaymentSucceeded}} event, and hundreds can arrive together. Group events
that arrive close together in your UI instead of announcing each one.

The fields of {{#name Payment}} are described in [listing payments](list_payments.md). For
the order in which these events arrive during a receive, see
[receiving payments](receive_payment.md).

### Deposit fields

The three deposit events each carry a list of {{#name DepositInfo}}, whose fields determine
what to do next.

| Field | Meaning |
| --- | --- |
| {{#name txid}}, {{#name vout}} | The on-chain output the deposit came from. |
| {{#name amount_sats}} | Deposit value in satoshis. |
| {{#name is_mature}} | Whether the deposit has reached the standard claim depth (3 confirmations). Deposits below it can still be credited through an [instant or expedited claim](onchain_claims.md#how-deposits-are-claimed). |
| {{#name claim_error}} | Why the last claim attempt failed. Set on {{#enum SdkEvent::UnclaimedDeposits}}. |
| {{#name refund_tx}}, {{#name refund_tx_id}} | The refund transaction, once one has been created. |
| {{#name refund_state}} | How far the refund has got towards the network. Read it through {{#name list_unclaimed_deposits}}: a refunded deposit no longer appears in these events. See [tracking a refund](onchain_refunds.md#tracking-a-refund). |
| {{#name instant_claim_status}} | State of an instant (0-conf) claim attempt. Unset when none was attempted. |

## Add event listener

{{#tabs getting_started:add-event-listener}}

<div class="warning">
<h4>Developer note</h4>

If your listener can throw, catch errors inside it. The SDK can't recover from an exception that escapes {{#name on_event}}, which can stop the app or leave the SDK broken.
</div>

## Remove event listener

When you no longer need to listen to events, you can remove the listener.

{{#tabs getting_started:remove-event-listener}}
