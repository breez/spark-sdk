# Description hash for BOLT11 receive invoices Implementation Plan

## Summary

- Adds `description_hash: Option<String>` to `ReceivePaymentMethod::Bolt11Invoice`, wires it into the receive path, the WASM mirror, the Rust CLI (`--description-hash`), an itest, and the guide with a snippet in every language.
- Why: integrators who serve their own LNURL-pay endpoint (LUD-06, LUD-19 `payLink`) must return an invoice with `h = sha256(metadata)`; today the SDK always writes a `d` memo, so payers refuse it.
- Main risk: the new field breaks Rust struct literals, and Swift, Kotlin and Dart constructors too unless the UniFFI fork accepts `uniffi(default = None)` on an enum variant field. Task 1 checks that by generating Swift bindings.
- The reviewer decides: whether the PR needs the "Breaking change" label (Task 1 records the outcome of the default check), and whether the itest in Task 3 is worth its regtest cost.

> **For agentic workers:** REQUIRED: run `/breez-implement <pr>` in a new session to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let `receive_payment` create a BOLT11 invoice that commits to a caller-supplied description hash instead of a memo.

**Architecture:** A pure function in `receive.rs` turns `(description, description_hash)` into a `spark_wallet::InvoiceDescription` or an `SdkError::InvalidInput`; `receive_bolt11_invoice_inner` calls it before creating the invoice. The field is added to the core model (UniFFI) and the hand-written WASM mirror; Flutter and React Native pick it up from UniFFI codegen.

**Tech Stack:** Rust, UniFFI (breez fork of 0.29.5), wasm-bindgen mirror, clap (Rust CLI), mdbook guide with snippets in 9 languages.

**Spec:** `docs/planning/specs/2026-12-06-bolt11-description-hash-design.md`

## Global Constraints

- Follow the comment style: write no comment unless the why is non-obvious (`docs/dev/comment-style.md`).
- Write no em-dash or en-dash anywhere: code, comments, docs, commit messages, PR text (`docs/dev/comment-style.md`, rule 0).
- Add no attribution line to commits or PRs: no `Co-Authored-By`, no "Generated with".
- Describe operator behavior only as a client sees it. Never copy private operator code, paths, identifiers or comments (`docs/dev/regtest.md`).
- List every file a task changes in its `**Files:**` block, including every snippet language.
- Every `Run:` line names one package. No `make` target and no unfiltered `cargo xtask wasm-test`.
- Never edit the plan or the spec once implement starts, not even to tick a checkbox.
- Binding mirrors: update core `models/mod.rs` and the wasm `models/mod.rs`. `wasm/src/sdk.rs` takes `ReceivePaymentRequest` as a whole and needs no change. Flutter and React Native bindings are generated and not committed: no file under `packages/` changes (`docs/dev/sdk-interface.md`, `docs/dev/generated-code-and-clis.md`).
- Docs under `docs/breez-sdk/src/`: write identifiers with `{{#name}}` and `{{#enum}}` macros (`docs/dev/guide-docs.md`).
- Snippets: keep lines inside anchors to about 100 columns (`docs/dev/guide-docs.md`).
- Language CLIs under `crates/breez-sdk/bindings/examples/cli/langs/`: do not change them unless a CLI matrix or Flutter CI job fails, and then only the minimal fix (`docs/dev/generated-code-and-clis.md`).
- No new `SdkError` variant. Every new error is `SdkError::InvalidInput`.
- The field is `description_hash: Option<String>`, hex of exactly 32 bytes, either case. "Empty description" means exactly `""`.
- Error texts, verbatim: `"Set either a description or a description hash, not both"` and `"Invalid description hash: expected 32 hex-encoded bytes"`.

## Review Focus

1. A hash in uppercase hex (as many hashing tools print it): accepted, and the invoice commits to the same 32 bytes as the lowercase form. Test: `resolve_description_accepts_uppercase_hash` (Task 1).
2. A hash pasted with a `0x` prefix or a trailing newline: rejected with the 32-bytes message, never silently trimmed into a different commitment. Tests: `resolve_description_rejects_prefixed_hash`, `resolve_description_rejects_hash_with_whitespace` (Task 1).
3. A description of only spaces together with a hash: rejected, since the caller set something and the SDK would otherwise drop it. Test: `resolve_description_rejects_whitespace_description_with_hash` (Task 1).
4. A hash of the wrong length (31 or 33 bytes, or an odd number of hex digits): rejected with the 32-bytes message. Tests: `resolve_description_rejects_short_hash`, `resolve_description_rejects_long_hash`, `resolve_description_rejects_odd_length_hash` (Task 1).
5. A payment received on a description-hash invoice by a wallet with no LNURL server: it syncs and completes like any Lightning receive, with `lnurl_receive_metadata` unset. Asserted in `test_01_description_hash_invoice_is_paid` (Task 3).

---

### Task 1: Core field, description resolution, WASM mirror

**Files:**
- Modify: `crates/breez-sdk/core/src/models/mod.rs` (variant at about line 2124, manual `Debug` at about 2206, test at about 4029)
- Modify: `crates/breez-sdk/core/src/sdk/payments/receive.rs`
- Modify: `crates/breez-sdk/core/src/sdk/payments/mod.rs` (`BreezSdk::receive_bolt11_invoice_inner`, about line 327)
- Modify: `crates/breez-sdk/core/src/sdk/lnurl/mod.rs` (call at about line 102)
- Modify: `crates/breez-sdk/wasm/src/models/mod.rs` (mirror variant at about line 1298)
- Modify: `crates/breez-sdk/cli/src/command/mod.rs` (struct literal at about line 913 only; the flag is Task 2)
- Modify: `crates/breez-sdk/breez-bench/src/bin/parallel_perf.rs`
- Modify (add `description_hash: None` to every `ReceivePaymentMethod::Bolt11Invoice { .. }` literal): `crates/breez-sdk/breez-itest/tests/{breez_sdk_tests,client_signing_send,idempotency_tests,lightning_hodl,lightning_send_resume,lightning_send_server_mode,lightning_send_status,mainnet_server_mode_conversion,mainnet_stable_balance,mainnet_token_conversion,proxy,recovery,signer_backends}.rs`
- Test: `crates/breez-sdk/core/src/sdk/payments/receive.rs` (new `#[cfg(test)] mod tests`), `crates/breez-sdk/core/src/models/mod.rs` (existing `tests` module)

**Interfaces:**
- Produces: `ReceivePaymentMethod::Bolt11Invoice { description: String, amount_sats: Option<u64>, expiry_secs: Option<u32>, payment_hash: Option<String>, receiver_identity_public_key: Option<String>, preimage: Option<String>, description_hash: Option<String> }` (new field last).
- Produces: `fn resolve_invoice_description(description: String, description_hash: Option<String>) -> Result<InvoiceDescription, SdkError>` in `receive.rs` (private to the module).
- Produces: `receive_bolt11_invoice`, `receive::receive_bolt11_invoice_inner` and `BreezSdk::receive_bolt11_invoice_inner` each gain a trailing `description_hash: Option<String>` parameter.

- [ ] **Step 1: Write the failing tests for the resolution function**

In a new `#[cfg(test)] mod tests` at the end of `receive.rs`, using `macros::test_all` like `validation.rs`. `InvoiceDescription` has no `PartialEq`, so match on it. `let hash = "ab".repeat(32);`

```rust
#[test_all]
fn resolve_description_uses_memo_without_hash() {
    let d = resolve_invoice_description("coffee".to_string(), None).unwrap();
    assert!(matches!(d, InvoiceDescription::Memo(m) if m == "coffee"));
}

#[test_all]
fn resolve_description_uses_hash_with_empty_description() {
    let d = resolve_invoice_description(String::new(), Some("ab".repeat(32))).unwrap();
    assert!(matches!(d, InvoiceDescription::DescriptionHash(b) if b == [0xab; 32]));
}
```

The rest, each one assertion:
- `resolve_description_accepts_uppercase_hash`: `Some("AB".repeat(32))` gives `DescriptionHash([0xab; 32])`.
- `resolve_description_rejects_hash_with_description`: `("coffee", Some("ab".repeat(32)))` gives `Err(SdkError::InvalidInput(msg))` with `msg == "Set either a description or a description hash, not both"`.
- `resolve_description_rejects_whitespace_description_with_hash`: `(" ", Some(valid))`, same error and message.
- For each of these, `Err(SdkError::InvalidInput(msg))` with `msg == "Invalid description hash: expected 32 hex-encoded bytes"`:
  - `resolve_description_rejects_short_hash`: `"ab".repeat(31)`
  - `resolve_description_rejects_long_hash`: `"ab".repeat(33)`
  - `resolve_description_rejects_odd_length_hash`: `format!("{}a", "ab".repeat(32))`
  - `resolve_description_rejects_non_hex_hash`: `"zz".repeat(32)`
  - `resolve_description_rejects_prefixed_hash`: `format!("0x{}", "ab".repeat(32))`
  - `resolve_description_rejects_hash_with_whitespace`: `format!("{}\n", "ab".repeat(32))`

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p breez-sdk-spark --lib resolve_description`
Expected: compile error, `resolve_invoice_description` not found.

- [ ] **Step 3: Implement `resolve_invoice_description(description: String, description_hash: Option<String>) -> Result<InvoiceDescription, SdkError>` in `receive.rs`**

Check the description first (non-empty with `Some` hash is the "not both" error), then `hex::decode` and `<[u8; 32]>::try_from`; any decode or length failure maps to the 32-bytes error. `None` returns `Memo(description)`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p breez-sdk-spark --lib resolve_description`
Expected: 11 passed.

- [ ] **Step 5: Add the field to the model and wire it through**

- In `models/mod.rs`, add `description_hash: Option<String>` as the last field of `Bolt11Invoice`, with `#[cfg_attr(feature = "uniffi", uniffi(default = None))]` and this doc comment:
  ```rust
  /// If set, the invoice commits to this hash (hex-encoded SHA-256, 32 bytes)
  /// instead of carrying `description`, which must then be empty. Use it to
  /// answer an LNURL-pay (LUD-06) callback, where the hash is the SHA-256 of
  /// the metadata sent to the payer.
  ```
  Give `description` the doc comment `/// The invoice description. Must be empty when \`description_hash\` is set.`
- In the manual `Debug` impl, destructure the field and add `.field("description_hash", description_hash)` after `preimage` (printed as-is, not redacted).
- In `receive.rs`, destructure the field in `receive_payment`, pass it through `receive_bolt11_invoice` to `receive_bolt11_invoice_inner`, and replace `Some(InvoiceDescription::Memo(description))` with `Some(resolve_invoice_description(description, description_hash)?)`. Call it after the receiver key and the `payment_hash`/`preimage` checks, so their errors keep precedence. The Spark address rule is unchanged.
- In `payments/mod.rs`, add the parameter to `BreezSdk::receive_bolt11_invoice_inner` and pass it on. In `lnurl/mod.rs`, `lnurl_withdraw` passes `None`.
- In the wasm mirror, add `description_hash: Option<String>` after `preimage`.
- Add `description_hash: None` to every literal listed under **Files**, including the existing `debug_fmt_redacts_the_preimage_of_a_bolt11_receive` test.

- [ ] **Step 6: Add a Debug test**

In `models/mod.rs` tests, `debug_fmt_shows_the_description_hash_of_a_bolt11_receive`: a variant with `description: String::new()`, `description_hash: Some("ab".repeat(32))`, other fields `None`; assert the `{:?}` output contains `format!(r#"description_hash: Some("{}")"#, "ab".repeat(32))`.

- [ ] **Step 7: Run the core tests**

Run: `cargo test -p breez-sdk-spark --lib -- resolve_description debug_fmt_`
Expected: all pass.

- [ ] **Step 8: Check the dependent packages build**

Run each, expected no errors:
- `cargo check -p cli`
- `cargo check -p breez-sdk-bench`
- `cargo check -p breez-sdk-itest --tests`
- `cargo check -p breez-sdk-spark-wasm --target wasm32-unknown-unknown`
- `cargo check -p breez-sdk-spark-bindings`

- [ ] **Step 9: Check that the UniFFI default reaches the foreign constructors**

Run: `cargo build -p breez-sdk-spark-bindings`, then `cargo run -p uniffi-bindgen -- generate --library target/debug/libbreez_sdk_spark_bindings.so --no-format --language swift -o /tmp/bindings-swift` (`.dylib` on macOS).
Expected: the generated `bolt11Invoice` case reads `descriptionHash: String? = nil`.
If the build rejects the attribute on an enum variant field, or the generated case has no `= nil`: remove the attribute, rerun Step 8, and write "UniFFI default not available: PR needs the Breaking change label" in the commit body so the PR step picks it up. Task 4 then passes the field explicitly in every snippet language.

- [ ] **Step 10: Commit**

```bash
git add crates/breez-sdk/core/src crates/breez-sdk/wasm/src/models/mod.rs crates/breez-sdk/cli/src/command/mod.rs crates/breez-sdk/breez-bench/src/bin/parallel_perf.rs crates/breez-sdk/breez-itest/tests
git commit -m "feat: add description_hash to bolt11 receive"
```

### Task 2: Rust CLI `--description-hash`

**Files:**
- Modify: `crates/breez-sdk/cli/src/command/mod.rs` (`Command::Receive` at about line 217, handler at about 861 and 913)

**Interfaces:**
- Consumes: `ReceivePaymentMethod::Bolt11Invoice { .., description_hash: Option<String> }` from Task 1.

- [ ] **Step 1: Add the flag**

After `preimage` in `Command::Receive`:
```rust
/// Description hash (hex SHA-256) for the bolt11 invoice, instead of a description.
#[arg(long, conflicts_with = "description")]
description_hash: Option<String>,
```
Destructure it in the handler and pass it as `description_hash` in the `Bolt11` arm. Other methods ignore it, as they ignore `--hodl`.

- [ ] **Step 2: Verify clap accepts it and rejects the conflict**

Run: `cargo check -p cli`
Expected: no errors. Clap's debug assertions are exercised by the next run.
Run: `cargo run -p cli -- receive --help` (if the CLI needs a data dir to print subcommand help, use `cargo run -p cli -- help receive`)
Expected: the help lists `--description-hash <DESCRIPTION_HASH>`.

- [ ] **Step 3: Commit**

```bash
git add crates/breez-sdk/cli/src/command/mod.rs
git commit -m "feat(cli): add --description-hash to receive"
```

### Task 3: Itest for a paid description-hash invoice

**Files:**
- Create: `crates/breez-sdk/breez-itest/tests/lightning_description_hash.rs`

**Interfaces:**
- Consumes: the Task 1 field; itest helpers `Environment`, `env` fixture, `ensure_funded`, `wait_for_payment_succeeded_event(event_rx, PaymentType, timeout_secs) -> Result<Payment>` as used in `lightning_hodl.rs`.

- [ ] **Step 1: Write `test_01_description_hash_invoice_is_paid`**

Structured like `lightning_hodl.rs` (`#[rstest]`, `#[test_log::test(tokio::test)]`, `#[future] env`). Alice is funded with 60_000 sats. Bob calls `receive_payment` with `description: String::new()`, `amount_sats: Some(5_000)`, `description_hash: Some(hash)` where `hash` is the hex `sha256` of the string `[["text/plain","itest"]]`, all else `None`. Assertions:
- `bob.sdk.parse(&invoice)` is `InputType::Bolt11Invoice(details)` with `details.description_hash == Some(hash.clone())` and `details.description == None`.
- Alice prepares and sends it with `SendPaymentOptions::Bolt11Invoice { prefer_spark: false, completion_timeout_secs: Some(10) }`.
- Bob's `wait_for_payment_succeeded_event(.., PaymentType::Receive, 60)` returns a payment of 5_000 sats whose `details` is `PaymentDetails::Lightning` with `lnurl_receive_metadata` `None`.

- [ ] **Step 2: Run it against the local regtest (see `docs/dev/regtest.md`)**

Run: `cargo test -p breez-sdk-itest --test lightning_description_hash`
Expected: 1 passed. If no regtest environment is available, run `cargo check -p breez-sdk-itest --tests` (expected: no errors) and say in the task report that the itest was not run.

- [ ] **Step 3: Commit**

```bash
git add crates/breez-sdk/breez-itest/tests/lightning_description_hash.rs
git commit -m "test: itest for a paid description hash invoice"
```

### Task 4: Guide and snippets

Use the `update-snippets` skill for the per-language syntax and its build checks.

**Files:**
- Modify: `docs/breez-sdk/src/guide/receive_payment.md` (section "BOLT11 invoice", after the `{{#tabs receive_payment:receive-payment-lightning-bolt11}}` line)
- Modify (new anchor `receive-payment-lightning-bolt11-description-hash`):
  - `docs/breez-sdk/snippets/rust/src/receive_payment.rs`
  - `docs/breez-sdk/snippets/go/receive_payment.go`
  - `docs/breez-sdk/snippets/kotlin_mpp_lib/shared/src/commonMain/kotlin/com/example/kotlinmpplib/ReceivePayment.kt`
  - `docs/breez-sdk/snippets/swift/BreezSdkSnippets/Sources/ReceivePayment.swift`
  - `docs/breez-sdk/snippets/python/src/receive_payment.py`
  - `docs/breez-sdk/snippets/csharp/ReceivePayment.cs`
  - `docs/breez-sdk/snippets/flutter/lib/receive_payment.dart`
  - `docs/breez-sdk/snippets/react-native/receive_payment.ts`
  - `docs/breez-sdk/snippets/wasm/receive_payment.ts`
- Modify (add the field to existing constructions):
  - Rust, always (struct literals): `docs/breez-sdk/snippets/rust/src/{htlcs,sdk_building}.rs` and the existing anchor in `receive_payment.rs`.
  - WASM, always (matching the explicit `preimage: undefined` convention): `docs/breez-sdk/snippets/wasm/{htlcs,sdk_building}.ts` and the existing anchor in `receive_payment.ts`.
  - Only if Task 1 Step 9 found no UniFFI default: the constructions in `kotlin_mpp_lib/.../{ReceivePayment,Htlcs,SdkBuilding}.kt`, `swift/.../{ReceivePayment,Htlcs,SdkBuilding}.swift`, `python/src/{receive_payment,htlcs,sdk_building}.py`, `csharp/{ReceivePayment,Htlcs,SdkBuilding}.cs`, `flutter/lib/{receive_payment,htlcs}.dart`, `react-native/{receive_payment,htlcs}.ts`. Go struct literals need no change.

**Interfaces:**
- Consumes: the Task 1 field (`descriptionHash` in JS, Kotlin, Swift, Dart; `DescriptionHash` in Go and C#).

- [ ] **Step 1: Write the guide paragraph**

Insert after the existing BOLT11 tabs line, verbatim:

```markdown
If you serve your own LNURL-pay endpoint ([LUD-06](https://github.com/lnurl/luds/blob/luds/06.md)), the invoice you return must commit to the metadata you sent the payer. Set {{#name description_hash}} to the hex-encoded SHA-256 of that exact metadata string and leave {{#name description}} empty. The invoice then carries the hash instead of a description. Setting both returns an error.

{{#tabs receive_payment:receive-payment-lightning-bolt11-description-hash}}
```

- [ ] **Step 2: Write the Rust snippet**

New `async fn receive_lightning_bolt11_description_hash(sdk: &BreezSdk) -> Result<()>` in `rust/src/receive_payment.rs`, anchored, that builds:
```rust
// The hex SHA-256 of the exact metadata your LNURL-pay endpoint sent
let description_hash = "<hex sha256 of the lnurl-pay metadata>".to_string();
```
and calls `receive_payment` with `description: String::new()`, `amount_sats: Some(5_000)`, `description_hash: Some(description_hash)`, all else `None`, then logs `response.payment_request` as the BOLT11 snippet does. Add `description_hash: None` to the other Rust constructions.

- [ ] **Step 3: Port the snippet to the other eight languages**

Same placeholder string, comment and values, following each language's existing BOLT11 snippet in the same file. Add the explicit field to the constructions listed under **Files** for WASM, and for the UniFFI languages only in the no-default case.

- [ ] **Step 4: Check the snippets build**

Run: `cargo check --manifest-path docs/breez-sdk/snippets/rust/Cargo.toml`
Expected: no errors.
Then run the `update-snippets` skill's check for each other language against a locally built binding. Expected: each compiles or type-checks clean. If a language toolchain is missing locally, say which in the task report; CI checks it.

- [ ] **Step 5: Commit**

```bash
git add docs/breez-sdk/src/guide/receive_payment.md docs/breez-sdk/snippets
git commit -m "docs: document description_hash for bolt11 receive"
```
