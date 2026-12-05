# Received leaf leaves its old reservation: Implementation Plan

> **For agentic workers:** REQUIRED: run `/breez-implement <pr>` in a new session to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A leaf that arrives in a claim or deposit is never held by a reservation made before it arrived, in all 8 tree stores.

**Architecture:** A new `TreeStore::add_received_leaves` behaves as `add_leaves`, except that a reserved row whose stored copy has a different `node_tx` or `refund_tx` from the incoming copy is written with no reservation. `SynchronousTreeService::insert_leaves` (claims and deposits) calls it. Renewal and restore keep `add_leaves`. The method starts with a default body that delegates to `add_leaves`, each store overrides it in its own task, and the last task removes the default.

**Tech Stack:** Rust (spark, spark-sqlite, spark-postgres, spark-mysql, wasm binding), JavaScript (IndexedDB, better-sqlite3, pg, mysql2 stores).

**Spec:** `docs/planning/specs/2026-12-02-returning-leaf-reservation-design.md`

## Global Constraints

- The discriminator is `node_tx` or `refund_tx` only, never the whole leaf.
- The rule runs inside the store's write transaction (or the in-memory store's command loop), reading only rows with the incoming ids.
- `add_leaves` keeps its current behavior. `renew_reservation_timelocks` and `restore_leaves` keep calling it.
- No public API change.
- Follow the comment style: write no comment unless the why is non-obvious (`CLAUDE.md`, "Comment Style").
- Write no em-dash or en-dash anywhere: code, comments, docs, commit messages, PR text (`CLAUDE.md`, "Comment Style", rule 0).
- Add no attribution line to commits or PRs: no `Co-Authored-By`, no "Generated with".
- Describe operator behavior only as a client sees it. Never copy private operator code, paths, identifiers or comments (`CLAUDE.md`, "Itest Operator").
- List every file a task changes in its `**Files:**` block.
- Never edit the plan or the spec once implement starts, not even to tick a checkbox.
- Storage: update every tree store and its test harness, and add the tests to the shared suite (`CLAUDE.md`, "Storage Implementations").

## Review Focus

1. A Postgres `JSONB` or MySQL `JSON` column reorders object keys, so comparing a stored copy with the incoming one as serialized text reports every copy as changed. An identical copy must keep its reservation in those stores. `test_add_received_leaves_keeps_reservation_of_identical_copy` pins it in Tasks 3, 4 and 5.
2. A leaf that was spent (reserved, then finalized) and comes back must be re-added with its spent marker cleared, as `add_leaves` does. `test_add_received_leaves_clears_spent_marker` pins it in every store.
3. One batch can mix a returned copy, an identical copy and a new leaf. Each must get its own treatment. `test_add_received_leaves_handles_a_mixed_batch` pins it in every store.
4. A reservation that loses a row to a detach must still finalize and cancel cleanly, even when it is left with no rows. `test_add_received_leaves_counts_returned_copy_under_payment_reservation` finalizes a reservation left empty, and `test_add_received_leaves_handles_a_mixed_batch` cancels one that lost a row (Task 1 tests, run by every store).
5. The in-memory store keeps reserved leaves inside the reservation entry, not in its leaf map. A detached copy has to move out of the entry and into the map, or `get_leaves` reports it twice. The shared tests assert exact `available` and `reserved_for_swap` lists, so a duplicate fails them.

---

### Task 1: Trait method, in-memory store, tree service and the shared tests

**Files:**
- Modify: `crates/spark/src/tree/mod.rs` (`TreeStore` trait, after `add_leaves` near line 741; new helper `copies_differ`)
- Modify: `crates/spark/src/tree/store.rs` (new `StoreCommand::AddReceivedLeaves`, `process_add_received_leaves`, the trait impl near line 1063, harness in `mod tests`)
- Modify: `crates/spark/src/tree/service.rs` (`insert_leaves` near line 225; new test in `mod tests`)
- Test: `crates/spark/src/tree/tests.rs` (shared suite)

**Interfaces:**
- Produces:
  - `TreeStore::add_received_leaves(&self, leaves: &[TreeNode]) -> Result<(), TreeServiceError>`, for now with a default body that calls `self.add_leaves(leaves)`.
  - `pub fn copies_differ(stored: &TreeNode, incoming: &TreeNode) -> bool` in `crates/spark/src/tree/mod.rs`: `stored.node_tx != incoming.node_tx || stored.refund_tx != incoming.refund_tx`. The Rust stores use it.
  - Shared test helper `pub fn returned_copy(leaf: &TreeNode) -> TreeNode` in `tests.rs`: the same leaf with a `refund_tx` that differs from `leaf.refund_tx` (for example a copy of `node_tx` with input sequence `1_900`).
  - Shared tests, each `pub async fn name(store: &dyn TreeStore)`:
    - `test_add_received_leaves_detaches_returned_copy_from_swap_reservation`
    - `test_add_received_leaves_counts_returned_copy_under_payment_reservation`
    - `test_add_received_leaves_keeps_reservation_of_identical_copy`
    - `test_add_received_leaves_clears_spent_marker`
    - `test_add_received_leaves_handles_a_mixed_batch`
    - `test_add_leaves_keeps_reservation_of_changed_copy`

- [ ] **Step 1: Write the failing tree service test**

In `service.rs` `mod tests`, next to `finalizing_a_reservation_leaves_out_a_malformed_leaf`, add `a_leaf_received_back_survives_the_reservation_that_sent_it`:

```rust
let service = service_over(Arc::new(InMemoryTreeStore::new()), None).await;
let l = leaf_with_refund_sequence("l", 2_000);
let x = leaf_with_refund_sequence("x", 2_000);
service.state.add_leaves(&[l.clone(), x.clone()]).await.unwrap();
let reservation = service
    .reserve_leaves_by_ids(&[l.id.clone(), x.id.clone()], ReservationPurpose::Swap)
    .await
    .unwrap();
let returned = leaf_with_refund_sequence("l", 1_900);
let one = leaf_with_refund_sequence("one", 2_000);
service.insert_leaves(vec![returned.clone(), one.clone()]).await.unwrap();
let m = leaf_with_refund_sequence("m", 2_000);
service.finalize_reservation(reservation.id, Some(&[m.clone()])).await.unwrap();

let mut available = service.list_leaves().await.unwrap().available;
available.sort_by(|a, b| a.id.to_string().cmp(&b.id.to_string()));
assert_eq!(available, vec![returned, m, one]);
```

- [ ] **Step 2: Run it and see it fail**

Run: `cargo test -p spark --lib a_leaf_received_back_survives_the_reservation_that_sent_it`
Expected: FAIL. `available` lacks `l`, because finalize deleted the returned copy.

- [ ] **Step 3: Write the shared tests and the helper**

In `tests.rs`, add `returned_copy` and the six tests. Use `create_test_tree_node`, `reserve_leaves`, `get_all` and `store.get_available_balance()`. Compare id lists sorted.
- **`..._detaches_returned_copy_from_swap_reservation`:**
  - Add `l` (4) and `x` (4), and reserve exact `[4, 4]` as Swap.
  - `add_received_leaves([returned_copy(l), one(1)])`.
  - Expect `available` = {l, one}, `reserved_for_swap` = {x} and balance 9.
  - Then `finalize_reservation(id, Some([m(8)]))`. Expect `available` = {l, m, one}, `reserved_for_swap` empty and balance 13.
- **`..._counts_returned_copy_under_payment_reservation`:**
  - Add `l` (4), reserve exact `[4]` as Payment, and expect balance 0.
  - `add_received_leaves([returned_copy(l)])`. Expect balance 4 and `available` = {l}.
  - Then `finalize_reservation(id, None)`. Expect balance 4.
- **`..._keeps_reservation_of_identical_copy`:**
  - Add `l` (4), reserve as Swap, then `add_received_leaves([l.clone()])`.
  - Expect `available` empty and `reserved_for_swap` = [l].
  - Then `finalize_reservation(id, None)`. Expect `available` empty and balance 0.
- **`..._clears_spent_marker`:**
  - Add `l` (4), reserve as Payment, and `finalize_reservation(id, None)`.
  - `add_received_leaves([returned_copy(l)])`. Expect `available` = {l} and balance 4.
- **`..._handles_a_mixed_batch`:**
  - Add `a` (4) and `b` (4), and reserve exact `[4, 4]` as Swap.
  - `add_received_leaves([returned_copy(a), b.clone(), c(2)])`.
  - Expect `available` = {a, c} and `reserved_for_swap` = {b}.
  - Then `cancel_reservation(id, [b])`. Expect `available` = {a, b, c} and no reserved leaves.
- **`test_add_leaves_keeps_reservation_of_changed_copy`:**
  - Add `l` (4), reserve as Payment, then `add_leaves([returned_copy(l)])`.
  - Expect `available` empty and `reserved_for_payment` = [returned_copy(l)].

Wire all six into the in-memory harness in `store.rs` `mod tests`, in the style of `test_add_leaves_clears_spent_status`.

- [ ] **Step 4: Add the trait method, the helper and the in-memory implementation**

- **Trait.** Add `add_received_leaves` after `add_leaves`, with the default body above. Its doc says what it is: leaves that just arrived in a transfer or deposit, which take a reserved row out of its reservation when the copy changed.
- **Helper.** Add `copies_differ`.
- **In-memory store.** Add `StoreCommand::AddReceivedLeaves` and `process_add_received_leaves`:
  - For a leaf found in a reservation entry with `copies_differ(stored, leaf)`: remove it from the entry, clear its spent marker, and insert it into `state.leaves` as `StoredLeaf::from_node(leaf, now)`.
  - Every other leaf goes through `process_add_leaves`.

- [ ] **Step 5: Switch `insert_leaves`**

In `SynchronousTreeService::insert_leaves`, call `self.state.add_received_leaves(&leaves)` in place of `self.state.add_leaves(&leaves)`. `restore_leaves` and `renew_reservation_timelocks` are unchanged.

- [ ] **Step 6: Run the tests**

Run: `cargo test -p spark --lib received` and `cargo test -p spark --lib add_leaves_keeps_reservation_of_changed_copy`
Expected: all PASS (the first filter matches the tree service test and the five `add_received_leaves` tests).

Run: `cargo test -p spark --lib tree::`
Expected: PASS, nothing else broken.

- [ ] **Step 7: Commit**

```bash
git add crates/spark/src/tree/mod.rs crates/spark/src/tree/store.rs crates/spark/src/tree/service.rs crates/spark/src/tree/tests.rs
git commit -m "Take a received leaf out of the reservation that sent it away"
```

### Task 2: SQLite tree store

**Files:**
- Modify: `crates/spark-sqlite/src/lib.rs` (trait impl near line 752, `upsert_leaves` near line 331, `shared_tests!` list in `mod tests`)

**Interfaces:**
- Consumes: `TreeStore::add_received_leaves`, `copies_differ`, and the six shared tests from Task 1.

- [ ] **Step 1: Wire the shared tests**

Add the six Task 1 test names to the `shared_tests!` list in `mod tests`.

- [ ] **Step 2: Run them and see the returned-copy tests fail**

Run: `cargo test -p spark-sqlite --lib add_received_leaves`
Expected:
- `..._detaches_returned_copy_from_swap_reservation`, `..._counts_returned_copy_under_payment_reservation` and `..._handles_a_mixed_batch` FAIL, because the default body keeps the reservation.
- The others PASS.

- [ ] **Step 3: Implement `add_received_leaves` for `SqliteTreeStore`**

In one transaction:
1. Read `id, data` of the rows with the incoming ids that have a `reservation_id`.
2. Deserialize each stored copy and compute `copies_differ`.
3. Upsert as `add_leaves` does, clearing spent markers.
4. Set `reservation_id = NULL` on the rows whose copies differ.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p spark-sqlite --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/spark-sqlite/src/lib.rs
git commit -m "SQLite tree store: add_received_leaves"
```

### Task 3: Postgres tree store

**Files:**
- Modify: `crates/spark-postgres/src/tree_store.rs` (trait impl near line 264, `batch_upsert_leaves` near line 1418, tests near line 2416)

**Interfaces:**
- Consumes: `TreeStore::add_received_leaves`, `copies_differ`, and the six shared tests from Task 1.

- [ ] **Step 1: Wire the shared tests**

Add one `#[tokio::test]` per Task 1 test, using `PostgresTreeStoreTestFixture` as `test_add_leaves_clears_spent_status` does.

- [ ] **Step 2: Run them and see the returned-copy tests fail**

Run: `cargo test -p spark-postgres --lib add_received_leaves` (needs Docker)
Expected: the three returned-copy tests FAIL. The others PASS.

- [ ] **Step 3: Implement `add_received_leaves` for `PostgresTreeStore`**

In one transaction:
1. `SELECT id, data ... FOR UPDATE` the user's rows with the incoming ids and a non-null `reservation_id`.
2. Deserialize the `JSONB` into `TreeNode` and compute `copies_differ`. Compare values, never serialized text.
3. Run the existing upsert and spent-marker clearing.
4. Null `reservation_id` on the differing ids.

Notify the balance change as `add_leaves` does.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p spark-postgres --lib tree_store`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/spark-postgres/src/tree_store.rs
git commit -m "Postgres tree store: add_received_leaves"
```

### Task 4: MySQL tree store

**Files:**
- Modify: `crates/spark-mysql/src/tree_store.rs` (trait impl near line 374, `add_leaves_inner` near line 1140, `batch_upsert_leaves` near line 1832, tests near line 2655)

**Interfaces:**
- Consumes: `TreeStore::add_received_leaves`, `copies_differ`, and the six shared tests from Task 1.

- [ ] **Step 1: Wire the shared tests**

Add one `#[tokio::test]` per Task 1 test, using `MysqlTreeStoreTestFixture`.

- [ ] **Step 2: Run them and see the returned-copy tests fail**

Run: `cargo test -p spark-mysql --lib add_received_leaves` (needs Docker)
Expected: the three returned-copy tests FAIL. The others PASS.

- [ ] **Step 3: Implement `add_received_leaves` for `MysqlTreeStore`**

The same as Task 3, in one transaction with `SELECT ... FOR UPDATE`. The `JSON` column is deserialized into `TreeNode` and compared with `copies_differ`.

- [ ] **Step 4: Run the tests**

Run: `cargo test -p spark-mysql --lib tree_store`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/spark-mysql/src/tree_store.rs
git commit -m "MySQL tree store: add_received_leaves"
```

### Task 5: Wasm binding, the four JS stores, and the required method

**Files:**
- Modify: `crates/breez-sdk/wasm/src/tree_store/mod.rs` (trait impl near line 202, `TreeStore` TS interface near line 606, extern block near line 629)
- Modify: `crates/breez-sdk/wasm/js/web-tree-store/index.js` (next to `addLeaves`, line 589)
- Modify: `crates/breez-sdk/wasm/js/node-tree-store/index.cjs` (next to `addLeaves`, line 189)
- Modify: `crates/breez-sdk/wasm/js/postgres-tree-store/index.cjs` (next to `addLeaves`, line 226)
- Modify: `crates/breez-sdk/wasm/js/mysql-tree-store/index.cjs` (next to `addLeaves`, line 277)
- Modify: `crates/spark/src/tree/mod.rs` (remove the default body)
- Test: `crates/breez-sdk/wasm/src/tree_store/tests/web.rs`, `node.rs`, `postgres.rs`, `mysql.rs`

**Interfaces:**
- Consumes: `TreeStore::add_received_leaves` and the six shared tests from Task 1.
- Produces: JS method `addReceivedLeaves(leaves: TreeNode[]) => Promise<void>` on every JS tree store, and the `TreeStoreJs::add_received_leaves(this, leaves: JsValue) -> Result<Promise, JsValue>` binding (`js_name = addReceivedLeaves`).

- [ ] **Step 1: Wire the shared tests in all four wasm harnesses**

Add one `#[wasm_bindgen_test]` per Task 1 test to each of `web.rs`, `node.rs`, `postgres.rs` and `mysql.rs`, in the style of `test_add_leaves_clears_spent_status` there. Use a unique store name per test where the harness takes one.

- [ ] **Step 2: Add the binding**

- Add `addReceivedLeaves: (leaves: TreeNode[]) => Promise<void>;` to the `TreeStore` TS interface.
- Add the extern method.
- Override `add_received_leaves` in `impl TreeStore for WasmTreeStore`, the same shape as `add_leaves`, including `notify_balance_change`.

- [ ] **Step 3: Run the web and node harnesses and see the returned-copy tests fail**

Run: `cargo xtask wasm-test` and `cargo xtask wasm-test --node`
Expected: the new tests fail with `addReceivedLeaves` not being a function.

- [ ] **Step 4: Implement `addReceivedLeaves` in the four JS stores**

Each store does `addLeaves`' work in the same transaction, then clears `reservation_id` on rows that were reserved and whose stored `node_tx` or `refund_tx` differs from the incoming leaf's:
- **Web (IndexedDB):** compare `row.data`.
- **Node SQLite:** compare `JSON.parse(data)`.
- **Postgres and MySQL:** compare the parsed `data` column, which reorders keys.

Compare with a key-order-independent deep equality shared within each file, never `JSON.stringify` equality.

- [ ] **Step 5: Make the method required**

Remove the default body of `add_received_leaves` in `crates/spark/src/tree/mod.rs`.

- [ ] **Step 6: Run the checks**

Run: `make wasm-test`
Expected: PASS (needs Docker for the Postgres and MySQL harnesses, and Node 22 or later).

Run: `make cargo-test`, `make clippy-check`, `make fmt-check`, `make wasm-js-lint`
Expected: all PASS.

- [ ] **Step 7: Commit**

```bash
git add crates/breez-sdk/wasm/src/tree_store/mod.rs crates/breez-sdk/wasm/src/tree_store/tests/web.rs crates/breez-sdk/wasm/src/tree_store/tests/node.rs crates/breez-sdk/wasm/src/tree_store/tests/postgres.rs crates/breez-sdk/wasm/src/tree_store/tests/mysql.rs crates/breez-sdk/wasm/js/web-tree-store/index.js crates/breez-sdk/wasm/js/node-tree-store/index.cjs crates/breez-sdk/wasm/js/postgres-tree-store/index.cjs crates/breez-sdk/wasm/js/mysql-tree-store/index.cjs crates/spark/src/tree/mod.rs
git commit -m "JS tree stores: addReceivedLeaves, and make add_received_leaves required"
```
