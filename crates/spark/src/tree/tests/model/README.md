# Tree store model traces

`traces.json` holds sequences of `TreeStore` calls with what the reference model in
`../model.rs` says each call returns and what the store holds after it. Every tree
store, Rust and JS, replays them in the shared `test_model_traces` (in
`crates/spark/src/tree/tests.rs`), which runs `replay_model_traces` from `replay.rs`.
The file is generated: after a change to the model or the generator, rewrite it with

```bash
UPDATE_TREE_MODEL_TRACES=1 cargo test -p spark --lib tree::tests::model
```

and check that every store still replays it.

## Shape

```json
{"traces": [{"name": "...", "steps": [{"command": {}, "result": {}, "state": {}}]}]}
```

Each trace starts on an empty store and ends with one: it closes its reservations
and applies an empty refresh. Leaf ids carry a prefix per trace, so one store runs
all traces in turn.

### command

Tagged by `type`. Field names are camelCase.

| type | fields | store call |
|---|---|---|
| `addLeaves` | `leaves` | `add_leaves` |
| `readClock` | | `now`, kept as a refresh start |
| `setLeaves` | `leaves`, `missingFromOperators`, `refreshStartedAt` | `set_leaves` |
| `reserve` | `target`, `exactOnly`, `purpose` | `try_reserve_leaves` |
| `reserveByIds` | `ids`, `purpose` | `try_reserve_leaves_by_ids` |
| `cancel` | `reservation`, `leavesToKeep` | `cancel_reservation` |
| `finalize` | `reservation`, `newLeaves` (`null` or a list) | `finalize_reservation` |
| `updateReservation` | `reservation`, `reservedLeaves`, `changeLeaves` | `update_reservation` |

- A leaf is `{"id", "value", "status"}`. No `status` means `Available`; otherwise it is
  the `TreeNodeStatus` variant name. A trace keeps one value per id.
- `reservation` counts the successful `reserve` and `reserveByIds` steps of the trace
  from 0. A failed one gets no index.
- `refreshStartedAt` counts the `readClock` steps from 0. A reading is the store's
  clock plus 1 ms, and the replay waits until the store's clock has passed it, so
  every earlier write is before it and every later one at or after it, also in a
  store that keeps milliseconds.
- `target` is `null`, `{"type": "amountAndFee", "amountSats", "feeSats"}` or
  `{"type": "exactDenominations", "denominations"}`. A `reserve` is only written when
  the leaves it takes do not depend on the order a store reads its pool in.
- `purpose` is `payment` or `swap`.

### result

Tagged by `type`: `ok`, `reserved` with `leaves` (the reservation's ids, sorted),
`insufficientFunds`, `waitForPending` with `needed`, `available` and `pending`, or
`error` with `kind` `nonReservableLeaves` or `other`.

### state

The buckets of `get_leaves` as sorted ids: `available`, `missingFromOperators`,
`notAvailable`, `reservedForPayment`, `reservedForSwap`, each left out when empty, and
`balance` from `get_available_balance`, which must equal what the buckets sum to.

## Time

Nothing in a trace depends on the stores' 5 minute limits: reservations do not
expire, and a spent marker outlives every refresh in the trace. A marker keeps out a
leaf that a refresh started before the spend reports, even when that refresh lands
after a later one.
