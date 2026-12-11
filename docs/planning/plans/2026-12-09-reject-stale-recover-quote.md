# Refuse a stale recovery quote Implementation Plan

> **For agentic workers:** REQUIRED: run `/breez-implement <pr>` in a new session to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `recover_funds` refuses with `SdkError::StaleRecoveryQuote` when the chain shows a step of the exit done that the quote's `exit_chain_state` does not.

**Architecture:** `build_unilateral_exit` reads the exit's chain state again with `resolve_exit_chain_state`, before resolving the funding, and compares it one way with the quote's state through a pure helper. A new `SdkError` variant with a `docs_url` carries the refusal.

**Tech Stack:** Rust, `breez-sdk-spark` (core), `breez-sdk-itest` (regtest), mdbook guide.

**Spec:** `docs/planning/specs/2026-12-09-reject-stale-recover-quote-design.md`

## Global Constraints

- Follow the comment style: no comment unless the why is non-obvious, 3 to 5 lines, no history (`docs/dev/comment-style.md`).
- No em-dash or en-dash anywhere: code, comments, docs, commit messages, PR text.
- No attribution line on commits or PRs.
- Describe operator behavior only as a client sees it.
- Every `Run:` line names one package.
- `SdkError` variant: add the variant, its `docs_url` constant, a `pub(crate)` constructor, its arm in `SdkError::docs_url()`, its entry in `linked_errors()`, and its section in `docs/breez-sdk/src/guide/errors.md` (`docs/dev/sdk-interface.md`). Flutter's bindings are generated, so no hand-written mirror.
- Guide docs under `docs/breez-sdk/src/` write identifiers with `{{#name}}` and `{{#enum}}`.
- Never change the language CLIs under `crates/breez-sdk/bindings/examples/cli/langs/`.
- Never edit this plan or the spec once implement starts.

## Review Focus

- A chain read that fails at build time drops nodes from the fresh state: the quote must still build. Pinned in Task 1 (`stale_quote_not_when_the_read_shows_no_more`).
- A quote lists a leaf with a stored sweep as `Swept` without reading it: the fresh read lacks it, and the quote must still build. Pinned in Task 1, same test.
- A node the quote took as confirmed on the operators' word, read as confirmed at build time: not a move. Pinned in Task 1, same test.
- A fan-out that confirmed between quote and build is not part of the exit chain state: the build goes on and follows the funding. Pinned in Task 2 (`test_build_after_only_the_fan_out_confirmed`).
- A build from a quote the chain has not moved past builds as before. Covered by the existing itests, which all build from a fresh quote; Task 2 runs `test_prepare_is_idempotent` again.

---

### Task 1: Refuse a stale quote in the build

**Files:**
- Modify: `crates/breez-sdk/core/src/sdk/unilateral_exit.rs` (helper, its use in `build_unilateral_exit`, the doc comment of `build_unilateral_exit`, tests)
- Modify: `crates/breez-sdk/core/src/error.rs` (variant, `docs_url` constant, constructor, `docs_url()`, `linked_errors()`)
- Modify: `docs/breez-sdk/src/guide/errors.md` (section `stale-recovery-quote`, after `insufficient-cpfp-funds`)

**Interfaces:**
- Produces: `fn chain_moved_past(quoted: &WalletExitChainState, now: &WalletExitChainState) -> bool` (private to `unilateral_exit.rs`).
- Produces: `async fn chain_moved_since_quote(queries: &mut ChainQueries, tree_nodes: &HashMap<TreeNodeId, TreeNode>, leaf_ids: &[TreeNodeId], network: bitcoin::Network, quoted: &WalletExitChainState) -> bool` (private): the refund addresses, `resolve_exit_chain_state`, then `chain_moved_past`. Sweeps it finds are dropped.
- Produces: `SdkError::StaleRecoveryQuote { docs_url: String }`, message `"The chain has moved since this recovery was prepared"`, built only through `pub(crate) fn stale_recovery_quote() -> SdkError`, link `errors_page!("stale-recovery-quote")`.

- [ ] **Step 1: Write the failing tests** in the `tests` module of `unilateral_exit.rs`. Build states with `WalletExitChainState`, `WalletConfirmedExitNode`, `WalletExitRefund` and `WalletExitRefundState`, and leaf ids as UUID `TreeNodeId`s as the module's other tests do.

```rust
#[test]
fn stale_quote_when_a_node_confirmed() {
    // quoted: nodes [n1]; now: nodes [n1, n2]
    assert!(chain_moved_past(&quoted, &now));
}

#[test]
fn stale_quote_when_a_refund_landed_or_was_swept() {
    // quoted: no refund for leaf; now: OnChain for leaf            -> true
    // quoted: OnChain for leaf; now: Swept for leaf                -> true
    // quoted: OnChain(tx A, vout 0); now: OnChain(tx B, vout 0)    -> true
}

#[test]
fn stale_quote_when_a_leaf_stopped() {
    // quoted: stopped []; now: stopped [leaf]
    assert!(chain_moved_past(&quoted, &now));
}

#[test]
fn stale_quote_not_when_the_read_shows_no_more() {
    // now == quoted with block heights filled in where quoted had None -> false
    // now is WalletExitChainState::default(), quoted has nodes and a Swept refund -> false
    // quoted has n1 in nodes and in unverifiable_confirmed_nodes; now has n1 in nodes only -> false
    // now adds a node to unverified_nodes only -> false
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p breez-sdk-spark --lib stale_quote`
Expected: FAIL to compile, `chain_moved_past` not found.

- [ ] **Step 3: Implement `chain_moved_past`** with the spec's rule: true when `now` has a node id `quoted` lacks, a refund the spec lists as moved, or a stopped leaf `quoted` lacks. Compare an `OnChain` refund's outpoint as `(tx.compute_txid(), vout)`. Nothing else is compared.

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p breez-sdk-spark --lib stale_quote`
Expected: 4 passed.

- [ ] **Step 5: Add the error.** Add `linked_errors()`'s entry `SdkError::stale_recovery_quote()` first, then run:

Run: `cargo test -p breez-sdk-spark --lib docs_url_tests`
Expected: FAIL to compile, then, once the variant, constant, constructor and `docs_url()` arm exist, FAIL with `errors.md has no section`.

Then add the `errors.md` section. Its text, with the heading markup the other sections use:

> The chain shows a step of the exit done that the quote from {{#name prepare_recover_funds}} does not, so a build from it would fund a step that is already in a block. Prepare the recovery again and build from the new quote. See `[Troubleshooting](./recover_funds.md#troubleshooting)`.

Run: `cargo test -p breez-sdk-spark --lib docs_url_tests`
Expected: PASS.

- [ ] **Step 6: Write the failing read test** `stale_quote_read_again_once_its_node_confirmed`, an async test (`#[macros::async_test_all]`) over a `ChainStub`. Build the leaf as `exited_leaf` in this module does: its node tx is in a block. Call `chain_moved_since_quote` with `ChainQueries::new(Arc::new(chain))`, the leaf's tree nodes and id, `bitcoin::Network::Regtest`:

```rust
assert!(chain_moved_since_quote(&mut queries, &nodes, &[leaf_id.clone()], Regtest, &WalletExitChainState::default()).await);
// quoted = the state the same stub resolves to (read it once with resolve_exit_chain_state)
assert!(!chain_moved_since_quote(&mut fresh_queries, &nodes, &[leaf_id], Regtest, &quoted).await);
```

Run: `cargo test -p breez-sdk-spark --lib stale_quote_read_again`
Expected: FAIL to compile, `chain_moved_since_quote` not found. Implement it, then the same run passes.

- [ ] **Step 7: Wire the check into `build_unilateral_exit`.** Convert the quote's state with `exit_chain_state_from_model` and load the context with `load_exit_context` before `resolve_funding`. Return `Err(SdkError::stale_recovery_quote())` when `chain_moved_since_quote(queries, &context.tree_nodes, &context.leaf_ids, btc_network, &chain_state)` is true. Then go on as today with the same `context` and `chain_state`. Replace the doc comment's sentence "It reads on-chain state first: ..." with what the function does now: it plans over the quote's chain state and refuses a quote the chain has moved past.

- [ ] **Step 8: Check the crate**

Run: `cargo clippy -p breez-sdk-spark --all-targets -- -D warnings`
Expected: no warnings.

Run: `cargo test -p breez-sdk-spark --lib -- --skip postgres --skip mysql`
Expected: PASS.

- [ ] **Step 9: Commit**

```bash
git add crates/breez-sdk/core/src/sdk/unilateral_exit.rs crates/breez-sdk/core/src/error.rs docs/breez-sdk/src/guide/errors.md
git commit -m "Refuse to build a recovery quote the chain has moved past"
```

### Task 2: Prove it on regtest and document it

**Files:**
- Modify: `crates/breez-sdk/breez-itest/tests/unilateral_exit.rs` (two tests, after `test_first_package_confirmed_resumes`)
- Modify: `docs/breez-sdk/src/guide/recover_funds.md` (the "Build the recovery" paragraph on on-chain state, the troubleshooting table)
- Modify: `crates/breez-sdk/core/src/models/mod.rs` (doc comment of `ExitChainState`)

**Interfaces:**
- Consumes: `SdkError::StaleRecoveryQuote` from Task 1.

- [ ] **Step 1: Write `test_build_refuses_a_quote_the_chain_moved_past`**, shaped like `test_first_package_confirmed_resumes`: prepare with `ExitLeafSelection::All`, build from `quote.clone()`, `broadcast_and_mine` the first package, fund a fresh P2TR UTXO, then:

```rust
let err = sdk.sdk.recover_funds(RecoverFundsRequest { prepared: quote, funding_inputs: vec![cpfp_input(&cpfp)] }, Some(signer)).await.unwrap_err();
assert!(matches!(err, SdkError::StaleRecoveryQuote { .. }), "got {err:?}");
// prepare again with the same request, build with the same fresh UTXO
assert!(matches!(resumed.status, ExitTransactionStatus::Confirmed { .. })); // the mined package
```

- [ ] **Step 2: Write `test_build_after_only_the_fan_out_confirmed`**, shaped like `test_higher_rate_is_funded_from_the_fan_out_within_headroom`: two leaves funded by one UTXO of `CPFP_SATS * 4`, build from `quote.clone()`, `confirm_fan_out`, then build again from the same `quote` with the original funding input. Assert as that test does: it succeeds, has no `RecoveryTxKind::FanOut` entry, `funded_from(&second, &fan_out_txid)?` holds, and `second.leaves.len() == 2`.

- [ ] **Step 3: Run them**

Run: `cargo test -p breez-sdk-itest --test unilateral_exit -- test_build_refuses_a_quote_the_chain_moved_past test_build_after_only_the_fan_out_confirmed test_prepare_is_idempotent`
Expected: PASS. This needs the local regtest environment (`docs/dev/regtest.md`). Without it, say so in the task report and leave the run to CI.

- [ ] **Step 4: Update the guide.** In "Build the recovery", the paragraph that says the SDK reads confirmed on-chain state: say the build reads it again, and that a step confirmed after the quote makes it fail with {{#enum SdkError::StaleRecoveryQuote}}, so prepare again. In "Funding a second attempt", after the sentence on {{#enum SdkError::InsufficientCpfpFunds}}: a call again with the same quote fails with {{#enum SdkError::StaleRecoveryQuote}} once a step confirmed after you prepared it, and then you prepare again and fund the new quote. In "Starting over", add a case: {{#name recover_funds}} returned {{#enum SdkError::StaleRecoveryQuote}}. Add a troubleshooting row: {{#enum SdkError::StaleRecoveryQuote}} | A step of the exit confirmed after you prepared the quote | Prepare again, naming the same leaves, and build from the new quote. In `ExitChainState`'s doc comment, add that `recover_funds` refuses the quote when the chain shows more done than it does.

- [ ] **Step 5: Commit**

```bash
git add crates/breez-sdk/breez-itest/tests/unilateral_exit.rs docs/breez-sdk/src/guide/recover_funds.md crates/breez-sdk/core/src/models/mod.rs
git commit -m "Test and document the refusal of a stale recovery quote"
```
