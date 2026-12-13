# Description hash for BOLT11 receive invoices Implementation Plan

## Summary

- Changes `description` in `ReceivePaymentMethod::Bolt11Invoice` from a `String` to a `Bolt11InvoiceDescription` enum, `Memo { memo }` or `Hash { hash }`, and wires it into the receive path, the WASM mirror, the Rust CLI (`--description-hash`), an itest, and the guide with a snippet in every language.
- Why: integrators who serve their own LNURL-pay endpoint (LUD-06, LUD-19 `payLink`) must return an invoice with `h = sha256(metadata)`; today the SDK always writes a `d` memo, so payers refuse it.
- Main risk: a breaking change in every language. Each caller that builds the bolt11 receive method wraps its text in `Memo`. An optional `description_hash` next to `description: String` would break most bindings too, since the UniFFI fork has no default for an enum variant field, and it would need `description` to be empty whenever the hash is set.
- The reviewer decides whether the itest in Task 3 is worth its regtest cost. The PR carries the "Breaking change" label.

> **For agentic workers:** REQUIRED: run `/breez-implement <pr>` in a new session to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let `receive_payment` create a BOLT11 invoice that commits to a caller-supplied description hash instead of a memo.

**Architecture:** A pure function in `receive.rs` turns a `Bolt11InvoiceDescription` into a `spark_wallet::InvoiceDescription`: `Memo` maps straight across, and `Hash` is parsed with `sha256::Hash::from_str`, any failure being `SdkError::InvalidInput`. `receive_bolt11_invoice_inner` calls it before creating the invoice. The enum is added to the core model (UniFFI) and the hand-written WASM mirror; Flutter and React Native pick it up from UniFFI codegen.

**Tech Stack:** Rust, UniFFI (breez fork of 0.29.5), wasm-bindgen mirror, clap (Rust CLI), mdbook guide with snippets in 9 languages.

**Spec:** `docs/planning/specs/2026-12-07-description-hash-for-bolt11-receive-invo-design.md`

## Global Constraints

- Follow the comment style: write no comment unless the why is non-obvious (`docs/dev/comment-style.md`).
- Write no em-dash or en-dash anywhere: code, comments, docs, commit messages, PR text (`docs/dev/comment-style.md`, rule 0).
- Add no attribution line to commits or PRs: no `Co-Authored-By`, no "Generated with".
- Describe operator behavior only as a client sees it. Never copy private operator code, paths, identifiers or comments (`docs/dev/regtest.md`).
- List every file a task changes in its `**Files:**` block, including every snippet language.
- Every `Run:` line names one package. No `make` target and no unfiltered `cargo xtask wasm-test`.
- Never edit the plan or the spec once implement starts, not even to tick a checkbox.
- Binding mirrors: update core `models/mod.rs` and the wasm `models/mod.rs`. `wasm/src/sdk.rs` takes `ReceivePaymentRequest` as a whole and needs no change. Flutter and React Native bindings are generated and not committed (`docs/dev/sdk-interface.md`, `docs/dev/generated-code-and-clis.md`). Under `packages/`, only the hand-written WASM examples and smoke test change.
- Docs under `docs/breez-sdk/src/`: write identifiers with `{{#name}}` and `{{#enum}}` macros (`docs/dev/guide-docs.md`).
- Snippets: keep lines inside anchors to about 100 columns (`docs/dev/guide-docs.md`).
- Language CLIs under `crates/breez-sdk/bindings/examples/cli/langs/`: do not change them, not even to keep them compiling. Change the Rust CLI; the CLI sync workflow ports it to every language in its own PR (`docs/dev/generated-code-and-clis.md`).
- No new `SdkError` variant. The one new error is `SdkError::InvalidInput`, with the text `"Invalid description hash: expected 32 hex-encoded bytes"`, verbatim.
- The enum is `Bolt11InvoiceDescription { Memo { memo: String }, Hash { hash: String } }`. Use struct variants, not tuple variants: the WASM mirror is tagged by `type`, and every binding then names the field. `hash` is the hex of exactly 32 bytes, either case.

## Review Focus

1. A hash in uppercase hex (as many hashing tools print it): accepted, and the invoice commits to the same 32 bytes as the lowercase form. Test: `resolve_description_accepts_uppercase_hash` (Task 1).
2. A hash pasted with a `0x` prefix or a trailing newline: rejected with the 32-bytes message, never silently trimmed into a different commitment. Tests: `resolve_description_rejects_prefixed_hash`, `resolve_description_rejects_hash_with_whitespace` (Task 1).
3. A hash of the wrong length (31 or 33 bytes, or an odd number of hex digits): rejected with the 32-bytes message. Tests: `resolve_description_rejects_short_hash`, `resolve_description_rejects_long_hash`, `resolve_description_rejects_odd_length_hash` (Task 1).
4. A caller that wraps its old text in `Memo` gets the same invoice as before, Spark address rule included. `lnurl_withdraw` passes `Memo { memo: default_description }`. Test: `resolve_description_uses_memo` (Task 1).
5. A payment received on a description-hash invoice by a wallet with no LNURL server: it syncs and completes like any Lightning receive, with `lnurl_receive_metadata` unset. Asserted in `test_01_description_hash_invoice_is_paid` (Task 3).

---

### Task 1: Core enum, description resolution, WASM mirror

**Files:**
- Modify: `crates/breez-sdk/core/src/models/mod.rs` (new enum before `ReceivePaymentMethod`, variant at about line 2124, manual `Debug` at about 2206, test at about 4029)
- Modify: `crates/breez-sdk/core/src/sdk/payments/receive.rs`
- Modify: `crates/breez-sdk/core/src/sdk/payments/mod.rs` (`BreezSdk::receive_bolt11_invoice_inner`, about line 327)
- Modify: `crates/breez-sdk/core/src/sdk/lnurl/mod.rs` (call at about line 102)
- Modify: `crates/breez-sdk/wasm/src/models/mod.rs` (mirror enum before the `ReceivePaymentMethod` mirror at about line 1298)
- Modify: `crates/breez-sdk/cli/src/command/mod.rs` (struct literal at about line 913 only; the flag is Task 2)
- Modify: `crates/breez-sdk/breez-bench/src/bin/parallel_perf.rs`
- Modify (wrap `description` in `Bolt11InvoiceDescription::Memo { memo: .. }` in every `ReceivePaymentMethod::Bolt11Invoice { .. }` literal): `crates/breez-sdk/breez-itest/tests/{breez_sdk_tests,client_signing_send,idempotency_tests,lightning_hodl,lightning_send_resume,lightning_send_server_mode,lightning_send_status,mainnet_server_mode_conversion,mainnet_stable_balance,mainnet_token_conversion,proxy,recovery,signer_backends}.rs`
- Test: `crates/breez-sdk/core/src/sdk/payments/receive.rs` (new `#[cfg(test)] mod tests`), `crates/breez-sdk/core/src/models/mod.rs` (existing `tests` module)

**Interfaces:**
- Produces: `pub enum Bolt11InvoiceDescription { Memo { memo: String }, Hash { hash: String } }` in `models/mod.rs`, deriving `Debug, Clone, Serialize, Deserialize, PartialEq` and, under the `uniffi` feature, `uniffi::Enum`.
- Produces: `ReceivePaymentMethod::Bolt11Invoice { description: Bolt11InvoiceDescription, amount_sats: Option<u64>, expiry_secs: Option<u32>, payment_hash: Option<String>, receiver_identity_public_key: Option<String>, preimage: Option<String> }` (field order unchanged).
- Produces: `fn resolve_invoice_description(description: Bolt11InvoiceDescription) -> Result<InvoiceDescription, SdkError>` in `receive.rs` (private to the module).
- Produces: `receive_bolt11_invoice`, `receive::receive_bolt11_invoice_inner` and `BreezSdk::receive_bolt11_invoice_inner` each take `description: Bolt11InvoiceDescription` in place of `description: String`.

- [ ] **Step 1: Write the failing tests for the resolution function**

In a new `#[cfg(test)] mod tests` at the end of `receive.rs`, using `macros::test_all` like `validation.rs`. `InvoiceDescription` has no `PartialEq`, so match on it. Two helpers keep the hash tests to one line each:

```rust
const HASH_ERROR: &str = "Invalid description hash: expected 32 hex-encoded bytes";

fn hash(hash: String) -> Bolt11InvoiceDescription {
    Bolt11InvoiceDescription::Hash { hash }
}

fn assert_invalid_hash(hex: String) {
    let result = resolve_invoice_description(hash(hex));
    assert!(matches!(result, Err(SdkError::InvalidInput(msg)) if msg == HASH_ERROR));
}

#[test_all]
fn resolve_description_uses_memo() {
    let memo = Bolt11InvoiceDescription::Memo {
        memo: "coffee".to_string(),
    };
    let d = resolve_invoice_description(memo).unwrap();
    assert!(matches!(d, InvoiceDescription::Memo(m) if m == "coffee"));
}

#[test_all]
fn resolve_description_uses_hash() {
    let d = resolve_invoice_description(hash("ab".repeat(32))).unwrap();
    assert!(matches!(d, InvoiceDescription::DescriptionHash(b) if b == [0xab; 32]));
}
```

The rest, each one assertion:
- `resolve_description_accepts_uppercase_hash`: `hash("AB".repeat(32))` gives `DescriptionHash([0xab; 32])`.
- `assert_invalid_hash` for each of these:
  - `resolve_description_rejects_short_hash`: `"ab".repeat(31)`
  - `resolve_description_rejects_long_hash`: `"ab".repeat(33)`
  - `resolve_description_rejects_odd_length_hash`: `format!("{}a", "ab".repeat(32))`
  - `resolve_description_rejects_non_hex_hash`: `"zz".repeat(32)`
  - `resolve_description_rejects_prefixed_hash`: `format!("0x{}", "ab".repeat(32))`
  - `resolve_description_rejects_hash_with_whitespace`: `format!("{}\n", "ab".repeat(32))`

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p breez-sdk-spark --lib resolve_description`
Expected: compile error, `Bolt11InvoiceDescription` and `resolve_invoice_description` not found.

- [ ] **Step 3: Add the enum and implement `resolve_invoice_description`**

In `models/mod.rs`, before `ReceivePaymentMethod`:
```rust
/// What a BOLT11 invoice carries as its description.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Bolt11InvoiceDescription {
    /// A text description, shown to the payer.
    Memo { memo: String },
    /// The hex-encoded SHA-256 (32 bytes) of a description the payer gets
    /// elsewhere. For an LNURL-pay (LUD-06) invoice, the SHA-256 of the
    /// metadata sent to the payer.
    Hash { hash: String },
}
```

In `receive.rs`, `Memo { memo }` returns `InvoiceDescription::Memo(memo)`. `Hash { hash }` parses with `sha256::Hash::from_str`, maps any error to `SdkError::InvalidInput` with the 32-bytes text, and returns `InvoiceDescription::DescriptionHash(hash.to_byte_array())`. `from_str` already rejects a prefix, whitespace and any length other than 64 hex digits, and accepts either case.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p breez-sdk-spark --lib resolve_description`
Expected: 9 passed.

- [ ] **Step 5: Change the field type and wire it through**

- In `models/mod.rs`, change `Bolt11Invoice.description` to `Bolt11InvoiceDescription` and drop its doc line; the enum's docs cover it. The manual `Debug` impl prints it as before.
- In `receive.rs`, pass `description` through `receive_bolt11_invoice` to `receive_bolt11_invoice_inner`, and replace `Some(InvoiceDescription::Memo(description))` with `Some(resolve_invoice_description(description)?)`. Call it after the receiver key and the `payment_hash`/`preimage` checks, so their errors keep precedence. The Spark address rule is unchanged.
- In `payments/mod.rs`, change the parameter type of `BreezSdk::receive_bolt11_invoice_inner`. In `lnurl/mod.rs`, `lnurl_withdraw` passes `Bolt11InvoiceDescription::Memo { memo: withdraw_request.default_description.clone() }`.
- In the wasm mirror, add the enum as `#[macros::extern_wasm_bindgen(breez_sdk_spark::Bolt11InvoiceDescription)] pub enum Bolt11InvoiceDescription { Memo { memo: String }, Hash { hash: String } }` and change the variant field to it.
- In the Rust CLI handler, wrap the existing text: `Bolt11InvoiceDescription::Memo { memo: description.unwrap_or_default() }`.
- Wrap `description` in `Memo` in every literal listed under **Files**, including the existing `debug_fmt_redacts_the_preimage_of_a_bolt11_receive` test.

- [ ] **Step 6: Run the core tests**

Run: `cargo test -p breez-sdk-spark --lib -- resolve_description debug_fmt_`
Expected: all pass.

- [ ] **Step 7: Check the dependent packages build**

Run each, expected no errors:
- `cargo check -p cli`
- `cargo check -p breez-sdk-bench`
- `cargo check -p breez-sdk-itest --tests`
- `cargo check -p breez-sdk-spark-wasm --target wasm32-unknown-unknown`
- `cargo check -p breez-sdk-spark-bindings`

- [ ] **Step 8: Commit**

```bash
git add crates/breez-sdk/core/src crates/breez-sdk/wasm/src/models/mod.rs crates/breez-sdk/cli/src/command/mod.rs crates/breez-sdk/breez-bench/src/bin/parallel_perf.rs crates/breez-sdk/breez-itest/tests
git commit -m "feat: add a Bolt11InvoiceDescription enum for bolt11 receive"
```

### Task 2: Rust CLI `--description-hash`

**Files:**
- Modify: `crates/breez-sdk/cli/src/command/mod.rs` (`Command::Receive` at about line 217, handler at about 861 and 913)

**Interfaces:**
- Consumes: `Bolt11InvoiceDescription` from Task 1.

- [ ] **Step 1: Add the flag**

After `preimage` in `Command::Receive`:
```rust
/// Description hash (hex SHA-256) for the bolt11 invoice, instead of a description.
#[arg(long, conflicts_with = "description")]
description_hash: Option<String>,
```
Destructure it in the handler. In the `Bolt11` arm:
```rust
let description = match description_hash {
    Some(hash) => Bolt11InvoiceDescription::Hash { hash },
    None => Bolt11InvoiceDescription::Memo {
        memo: description.unwrap_or_default(),
    },
};
```
Other methods ignore it, as they ignore `--hodl`.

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
- Modify: `crates/breez-sdk/breez-itest/local-suites.txt` (add `lightning_description_hash` to shard `breez-2`)

**Interfaces:**
- Consumes: the Task 1 enum; itest helpers `Environment`, `env` fixture, `ensure_funded`, `wait_for_payment_succeeded_event(event_rx, PaymentType, timeout_secs) -> Result<Payment>` as used in `lightning_hodl.rs`.

- [ ] **Step 1: Write `test_01_description_hash_invoice_is_paid`**

Structured like `lightning_hodl.rs` (`#[rstest]`, `#[test_log::test(tokio::test)]`, `#[future] env`). Alice is funded with 60_000 sats. Bob calls `receive_payment` with `description: Bolt11InvoiceDescription::Hash { hash: hash.clone() }` and `amount_sats: Some(5_000)`, all else `None`, where `hash` is the hex `sha256` of the string `[["text/plain","itest"]]`. Assertions:
- `bob.sdk.parse(&invoice)` is `InputType::Bolt11Invoice(details)` with `details.description_hash == Some(hash.clone())` and `details.description == None`.
- Alice prepares and sends it with `SendPaymentOptions::Bolt11Invoice { prefer_spark: false, completion_timeout_secs: Some(10) }`.
- Bob's `wait_for_payment_succeeded_event(.., PaymentType::Receive, 60)` returns a payment of 5_000 sats whose `details` is `PaymentDetails::Lightning` with `lnurl_receive_metadata` `None`.

Add the suite to `local-suites.txt` in shard `breez-2`, in alphabetical order, as the file's header asks for a short suite.

- [ ] **Step 2: Run it against the local regtest (see `docs/dev/regtest.md`)**

Run: `cargo test -p breez-sdk-itest --test lightning_description_hash`
Expected: 1 passed. If no regtest environment is available, run `cargo check -p breez-sdk-itest --tests` (expected: no errors) and say in the task report that the itest was not run.

- [ ] **Step 3: Commit**

```bash
git add crates/breez-sdk/breez-itest/tests/lightning_description_hash.rs crates/breez-sdk/breez-itest/local-suites.txt
git commit -m "test: itest for a paid description hash invoice"
```

### Task 4: Guide, snippets and WASM examples

Use the `update-snippets` skill for the per-language syntax and its build checks.

**Files:**
- Modify: `docs/breez-sdk/src/guide/receive_payment.md` (section "BOLT11 invoice", after the `{{#tabs receive_payment:receive-payment-lightning-bolt11}}` line)
- Modify (new anchor `receive-payment-lightning-bolt11-description-hash`, and `Memo` in the existing BOLT11 anchor):
  - `docs/breez-sdk/snippets/rust/src/receive_payment.rs`
  - `docs/breez-sdk/snippets/go/receive_payment.go`
  - `docs/breez-sdk/snippets/kotlin_mpp_lib/shared/src/commonMain/kotlin/com/example/kotlinmpplib/ReceivePayment.kt`
  - `docs/breez-sdk/snippets/swift/BreezSdkSnippets/Sources/ReceivePayment.swift`
  - `docs/breez-sdk/snippets/python/src/receive_payment.py`
  - `docs/breez-sdk/snippets/csharp/ReceivePayment.cs`
  - `docs/breez-sdk/snippets/flutter/lib/receive_payment.dart`
  - `docs/breez-sdk/snippets/react-native/receive_payment.ts`
  - `docs/breez-sdk/snippets/wasm/receive_payment.ts`
- Modify (wrap the existing description in `Memo`):
  - `docs/breez-sdk/snippets/rust/src/{htlcs,sdk_building}.rs`
  - `docs/breez-sdk/snippets/go/{htlcs,sdk_building}.go`
  - `docs/breez-sdk/snippets/kotlin_mpp_lib/shared/src/commonMain/kotlin/com/example/kotlinmpplib/{Htlcs,SdkBuilding}.kt`
  - `docs/breez-sdk/snippets/swift/BreezSdkSnippets/Sources/{Htlcs,SdkBuilding}.swift`
  - `docs/breez-sdk/snippets/python/src/{htlcs,sdk_building}.py`
  - `docs/breez-sdk/snippets/csharp/{Htlcs,SdkBuilding}.cs`
  - `docs/breez-sdk/snippets/flutter/lib/htlcs.dart`
  - `docs/breez-sdk/snippets/react-native/htlcs.ts`
  - `docs/breez-sdk/snippets/wasm/{htlcs,sdk_building}.ts`
  - `packages/wasm/examples/node/src/action.js`, `packages/wasm/examples/web/src/main.js`, `packages/wasm/itest/smoke.test.js`

**Interfaces:**
- Consumes: the Task 1 enum. How each language builds it:
  - Rust: `Bolt11InvoiceDescription::Memo { memo: x }`
  - Go: `breez_sdk_spark.Bolt11InvoiceDescriptionMemo{Memo: x}`, `breez_sdk_spark.Bolt11InvoiceDescriptionHash{Hash: s}`
  - Kotlin: `Bolt11InvoiceDescription.Memo(x)`
  - Swift: `.memo(memo: x)`
  - Python: `Bolt11InvoiceDescription.MEMO(memo=x)`
  - C#: `new Bolt11InvoiceDescription.Memo(memo: x)`
  - Dart: `Bolt11InvoiceDescription.memo(x)` (positional for a single-field variant)
  - React Native: `new Bolt11InvoiceDescription.Memo({ memo: x })`
  - WASM and the JS examples: `{ type: 'memo', memo: x }`, `{ type: 'hash', hash: x }`

- [ ] **Step 1: Write the guide paragraph**

Insert after the existing BOLT11 tabs line, verbatim:

```markdown
If you serve your own LNURL-pay endpoint ([LUD-06](https://github.com/lnurl/luds/blob/luds/06.md)), the invoice you return must commit to the metadata you sent the payer. Set {{#name description}} to {{#enum Bolt11InvoiceDescription::Hash}} with the hex-encoded SHA-256 of that exact metadata string. The invoice then carries the hash instead of a text description.

{{#tabs receive_payment:receive-payment-lightning-bolt11-description-hash}}
```

- [ ] **Step 2: Write the Rust snippet**

New `async fn receive_lightning_bolt11_description_hash(sdk: &BreezSdk) -> Result<()>` in `rust/src/receive_payment.rs`, anchored, that builds:
```rust
// The hex SHA-256 of the exact metadata your LNURL-pay endpoint sent
let hash = "<hex sha256 of the lnurl-pay metadata>".to_string();
```
and calls `receive_payment` with `description: Bolt11InvoiceDescription::Hash { hash }` and `amount_sats: Some(5_000)`, all else `None`, then logs `response.payment_request` as the BOLT11 snippet does. Wrap the description of the other Rust constructions in `Memo`.

- [ ] **Step 3: Port the snippet to the other eight languages**

Same placeholder string, comment and values, following each language's existing BOLT11 snippet in the same file. Wrap the description in `Memo` in every construction listed under **Files**, including the JS under `packages/wasm/`.

- [ ] **Step 4: Check the snippets build**

Run: `cargo check --manifest-path docs/breez-sdk/snippets/rust/Cargo.toml`
Expected: no errors.
Then run the `update-snippets` skill's check for each other language without `--skip-build`, since the interface changed. Expected: each compiles or type-checks clean. If a language toolchain is missing locally, say which in the task report; CI checks it.

- [ ] **Step 5: Commit**

```bash
git add docs/breez-sdk/src/guide/receive_payment.md docs/breez-sdk/snippets packages/wasm/examples packages/wasm/itest/smoke.test.js
git commit -m "docs: document Bolt11InvoiceDescription::Hash for bolt11 receive"
```
