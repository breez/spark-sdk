# A received leaf must not join an old reservation: design

Status: approved, 2026-12-02. Issue: #1352.

## Why

After a Lightning receive, a wallet's balance sometimes goes up by less than the amount
received, then jumps later with no new payment (#1352: a 5-sat receive showed +1).

Leaf ids survive transfers, and the SSP pays wallets with leaves those wallets swapped to it
earlier. In the Dec 1 Glow log, leaf `019e4b6a-1482…` leaves the wallet in an optimization swap
at 03:51:42 and comes back in a Lightning receive at 03:59:31.

The tree stores write a received leaf with an upsert keyed by id, and the upsert keeps the
existing row's `reservation_id` (the web store's `_leafRow`, SQLite's `ON CONFLICT(id) DO
UPDATE`, and the same in every other store). If the wallet still holds a row for that id under
the reservation that sent it away, the received copy joins that reservation:

1. The optimizer reserves [L, X] for a `[4,4]→[8]` swap. The SSP takes L.
2. Before the wallet finalizes the swap, the SSP pays the wallet's next invoice with [L', 1],
   where L' is L with a new refund transaction.
3. `insert_leaves` upserts L' into L's row, which stays under the swap reservation. Only the
   1-sat leaf is new, so the balance shows +1.
4. `finalize_reservation` deletes every row under that reservation, L' included, and marks it
   spent.
5. The next `refresh_leaves` puts L' back. That is the jump.

Under a Payment reservation the received leaf is also left out of the balance until then,
because payment-reserved leaves are not counted. Steps 1 to 4 are reproduced against the
in-memory and SQLite stores: after finalize the balance is 9 where it should be 13.

## Goals

- A leaf that arrives in a transfer or deposit is never held by a reservation made before it
  arrived. It counts toward the balance at once and survives that reservation's finalize or
  cancel.
- The same behavior in all 8 tree stores.

## Non-goals

- Swap reservations left behind when a swap is cut off (reload mid-swap, or a failed
  `finalize_reservation`, which `execute_one_swap` logs and ignores). There, the received leaf
  replaces a row that is already counted, so this fix does not change what the balance shows.
  Roei judged it rare and mostly seen in testing.
- The 300 s grace before `claim_pending_transfers` claims a counter-swap transfer.
- Swap outputs written by `finalize_reservation` and `update_reservation`. They hit the same
  rule only when two swaps run at once.

## Anti-goals

- Detaching a leaf that is still the same copy the reservation took. A claim can be inserted
  twice: a `ClaimLocks` waiter gets the same leaves and `wallet::claim_transfer` inserts them
  again, possibly after the optimizer reserved them. Detaching then would leave a spent leaf in
  the pool after the swap finalizes.
- Changing `add_leaves`. `renew_reservation_timelocks` writes reserved leaves through it and
  needs them to stay reserved.

## Constraints

- Storage rules in `CLAUDE.md`: every tree store changes, with tests in the shared suite
  (`crates/spark/src/tree/tests.rs`) wired into each store's harness.
- No public API change. Integrators cannot supply a tree store: `ResolvedStores` keeps its
  stores `pub(crate)`, and the wasm package builds its stores internally.

## Approaches

1. **A separate store write for received leaves (picked).** `TreeService::insert_leaves`,
   which claims and deposits use, writes through a new `TreeStore` method. That method takes a
   leaf out of its reservation when the incoming copy is a different copy. Renewal and restore
   keep `add_leaves`.
2. **Decide in the tree service.** Read the reserved copies, compare in Rust, then write. It
   needs a read of the reserved leaves on every claim, and is not atomic with a concurrent
   finalize or cancel.
3. **Have finalize and cancel consume only the copies they reserved.** The received leaf would
   survive finalize, but stays under the old reservation until then. Under a Payment
   reservation it stays out of the balance.

Recovering leftover swap reservations was the other option, and is out of scope (see
Non-goals).

## Design

- New `TreeStore` method, `add_received_leaves(&self, leaves: &[TreeNode])` (`addReceivedLeaves`
  in the JS stores and the `TreeStoreJs` binding). It behaves as `add_leaves` (upsert, clear the
  leaf's spent marker, notify a balance change), plus one rule:
  - when a leaf's stored row has a reservation and the stored copy's `node_tx` or `refund_tx`
    differs from the incoming copy's, the row is written with no reservation;
  - otherwise the row keeps its reservation, as `add_leaves` does.
- The rule runs inside the store's write transaction, reading only the rows with the incoming
  ids, so it is atomic with a concurrent finalize, cancel or reserve.
- `SynchronousTreeService::insert_leaves` calls `add_received_leaves` in place of `add_leaves`.

Why `node_tx` or `refund_tx`: every transfer gives the receiver a new refund transaction, so a
returned leaf always differs there. Two copies of one claim (the `ClaimLocks` result and the
coordinator's finalized copy) share both. The wallet holds each leaf under the key derived from
its id, so the signing keyshare is the same on return and cannot tell the copies apart.

## Tests

- First, a tree service test that fails today: with an in-memory store, reserve [L, X] for a
  swap, `insert_leaves([L', one])`, finalize with [M], and expect L', one and M available.
- Shared store tests, run by all 8 harnesses:
  - a returned copy under a Swap reservation is detached and survives finalize;
  - a returned copy under a Payment reservation counts toward the balance at once;
  - an identical copy keeps its reservation;
  - `add_leaves` still keeps the reservation of a reserved leaf with a changed copy (the
    renewal path).

## Known edge, not handled

When the first insert of a claim renewed the leaf, a duplicate insert of the same claim carries
the unrenewed copy, which differs, so it detaches a reservation taken in between. It needs a
renewal-due received leaf, a concurrent duplicate claim, and a reservation in the milliseconds
between them. Today that duplicate already overwrites the renewed copy.

## Left to the builder

- How each store reads and compares the stored copy (SQL row data, IndexedDB row, in-memory
  map) inside its write.
- The names and placement of the shared tests and the leaf helpers they need.

## Calls made in writing this

- The discriminator is `node_tx` or `refund_tx`, not the whole leaf, so a coordinator copy that
  differs in another field does not count as a returned leaf.
- A new method instead of a parameter on `add_leaves`, to leave its callers and tests alone.
- The PR says `Refs #1352` and leaves the issue open, since the leftover-swap case is out of
  scope.
