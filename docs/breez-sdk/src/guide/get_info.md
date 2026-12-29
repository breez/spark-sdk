# Getting the SDK info

Once connected, you can retrieve the current state of the SDK at any time using {{#name get_info}}. This returns:

- **Spark identity public key** - The wallet's unique identity on the Spark network as a hex string
- **Bitcoin balance** - The balance in satoshis
- **Token balances** - Balances of any tokens held in the wallet
- **Recoverable funds** - Funds that left the balance and wait to be recovered on-chain, see [Recovering funds](recover_funds.md)
- **Last sync error** - Why the latest sync couldn't refresh the balances, if it failed
- **Last synced at** - When a sync last refreshed the balances
- **Pending claims** - How many incoming transfers are not in the balance yet

{{#tabs getting_started:fetch-balance}}

## Fetching the balance

The SDK keeps a **cached balance** in local storage and {{#name get_info}} reads from this cache for a low-latency response. The cache is refreshed automatically by the SDK's background sync.

The recommended pattern is:

1. Call {{#name get_info}} with {{#name ensure_synced}} = **false** whenever you need to render the balance.
2. Subscribe to events and call {{#name get_info}} again on each {{#enum SdkEvent::Synced}} event to fetch the latest balance. See [Listening to events](/guide/events.md).

| Event | Description | UX Suggestion |
| ----- | ----------- | ------------- |
| {{#enum SdkEvent::Synced}} | The SDK has synced with the network in the background. | Call {{#name get_info}} to refresh the displayed balance, and refresh the payments list. See [listing payments](/guide/list_payments.md). |

When the latest sync fails, the cached balance may be out of date and {{#name last_sync_error}} is set. {{#enum SyncError::Network}} means the network couldn't be reached, so you can ask the user to check their connection. {{#enum SyncError::Generic}} covers any other failure. Both carry a message meant for logs, not for display. While either is set, show the balance as unconfirmed. {{#name last_synced_at}} tells you how old it is, for example to show when it was last updated.

{{#name pending_claims}} is the number of incoming transfers the SDK has found but not claimed yet. The SDK claims them in the background, and each one counts toward the balance once it's claimed.

- While it's above zero, show the user that more is coming, for example "Claiming 6,600 payments", and read it and the balance again on each {{#enum SdkEvent::Synced}} event. At zero, the balance holds all of them. A payment that arrives while the SDK is connected may be in neither the count nor the balance until the next sync.
- Don't wait for zero without a time limit: a transfer that can't be claimed stays in the count and is tried again at each sync.
- While many transfers are waiting, each sync refreshes only the newest payments, and the whole list every 5 minutes. Until then, an older payment that was claimed can show as pending.
- Transfers that arrived before {{#name connect}} are counted once the SDK has looked for them.

<div class="warning">
<h4>Developer note</h4>

{{#name ensure_synced}} = **true** blocks until the SDK's **initial** sync after {{#name connect}} completes. This is useful for short-lived scripts that connect, read the balance once, and disconnect. If that sync fails, the call still returns, with {{#name last_sync_error}} set. Check that {{#name pending_claims}} is zero before you rely on that balance, because {{#name disconnect}} stops the claims. It is **not** a "force a fresh sync now" call. In long-running applications, prefer {{#name ensure_synced}} = **false** combined with the {{#enum SdkEvent::Synced}} event listener pattern above.

</div>

<h2 id="server-mode">
    <a class="header" href="#server-mode">Without background tasks</a>
</h2>

When the SDK is built with the [multi-user configuration](server_mode.md), {{#name get_info}} reads the balance live from the spark wallet's local tree store rather than from the background-maintained cache. As a result:

- {{#name ensure_synced}} = **true** is rejected with an invalid-input error. The SDK has no initial-sync watcher to await; call {{#name sync_wallet}} explicitly if you need to refresh state first.
- The returned balance reflects whatever is currently in the local tree store. If you need the freshest possible balance after an external state change (an incoming Spark transfer claimed elsewhere, an on-chain deposit confirmed, etc.), call {{#name sync_wallet}} first.
- {{#name sync_wallet}} returns {{#name last_sync_error}} for its own sync, and {{#name last_synced_at}} for the last sync that succeeded.
- {{#name sync_wallet}} waits for every claim before it returns, so it takes longer when many transfers are waiting. {{#name pending_claims}} is zero until this SDK instance has run {{#name sync_wallet}}, so read it from that response.
