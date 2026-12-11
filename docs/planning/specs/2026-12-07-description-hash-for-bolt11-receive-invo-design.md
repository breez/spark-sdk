# Description hash for BOLT11 receive invoices

## Summary

- Add an optional hex `description_hash` to `ReceivePaymentMethod::Bolt11Invoice`. When set, the invoice carries the BOLT11 `h` tag instead of a `d` memo, and `description` must be empty.
- Why: an app that serves its own LNURL-pay endpoint (LUD-06, LUD-19 `payLink`) must return an invoice whose description hash is `sha256(metadata)`. Payer wallets refuse one with a plain memo, so Spark wallets cannot answer such callbacks today.
- Main risk: a new field on a public enum variant breaks Rust struct literals and possibly the Swift, Kotlin and Dart constructors, like the earlier `preimage` field did.
- The reviewer decides whether that break is acceptable as-is (the "Breaking change" label) and confirms the empty-description rule the team already chose.

## Intent

Integrators who run their own LNURL-pay server, rather than the SDK's LNURL server, need `receive_payment` to mint an invoice that commits to a description hash. The issue author's case is a point of sale paying back to the same wallet through a LUD-19 `payLink`; a commenter sees the same gap in a BTCPay Server plugin, which today puts the raw metadata JSON in the `d` tag, so payers see the JSON as the payment note. Success: an integrator passes `sha256(metadata)` as hex and gets an invoice LUD-06 payers accept.

## How it works today

- `spark_wallet::InvoiceDescription` already has `Memo(String)` and `DescriptionHash([u8; 32])` (`crates/spark/src/services/lightning.rs`). The SDK's LNURL server uses `DescriptionHash` (`crates/breez-sdk/lnurl/src/routes.rs`).
- `receive_bolt11_invoice_inner` (`crates/breez-sdk/core/src/sdk/payments/receive.rs`) always passes `Some(InvoiceDescription::Memo(description))`. It already validates `payment_hash` and `preimage` (mutually exclusive, hex parsing, `SdkError::InvalidInput`).
- `lnurl_withdraw` calls the same inner function through `BreezSdk::receive_bolt11_invoice_inner` (`crates/breez-sdk/core/src/sdk/payments/mod.rs`, `crates/breez-sdk/core/src/sdk/lnurl/mod.rs`).
- On sync, a received invoice with a description hash is assumed to be an LNURL payment and triggers `sync_lnurl_metadata` (`crates/breez-sdk/core/src/sdk/sync.rs`). Without an LNURL server client that returns at once; with one, it finds no metadata for this invoice and the payment keeps `lnurl_receive_metadata: None`.

## Goals

- `ReceivePaymentMethod::Bolt11Invoice` gets `description_hash: Option<String>`, hex of exactly 32 bytes.
- When set: the invoice is created with `InvoiceDescription::DescriptionHash`, no memo.
- `description` must be `""` when the hash is set. A non-empty description with a hash, or a hash that is not 32 hex-encoded bytes, returns `SdkError::InvalidInput`.
- The field reaches every binding: UniFFI (Swift, Kotlin, Python, Go, C#), Flutter and React Native (both generated from UniFFI), and WASM (hand-written mirror, `descriptionHash` in JS).
- The Rust CLI `receive` command gets a `--description-hash <hex>` option, bolt11 only.
- The guide's BOLT11 section documents the field and the empty-description rule, with a snippet in every language.

## Non-goals

- No helper that builds or hashes LNURL metadata. The caller computes `sha256(metadata)` over the exact bytes it sent to the payer.
- No change to the SDK's own LNURL server or to how LNURL-withdraw creates its invoice (it passes no hash).
- No change to the LNURL metadata sync check (see Decisions).
- No new `SdkError` variant.

## Anti-goals

- General users who only want a memo must not have to think about description hashes: the field is optional and absent by default.
- The SDK must never silently drop a description the caller set. Hence an error, not "hash wins".

## Constraints

- Public API rules in `docs/dev/sdk-interface.md`: core model with UniFFI attributes, the WASM mirror in `crates/breez-sdk/wasm/src/models/mod.rs`, no hand edits to generated Flutter or React Native code (regenerate).
- Snippets in all languages must compile (`update-snippets`).
- No em-dashes or en-dashes anywhere.

## Approaches

1. **Optional hex `description_hash` next to `description: String`, description must be empty when set (picked).** Non-breaking in spirit, keeps the common path unchanged, matches the existing `payment_hash` and `preimage` pattern. Cost: the empty-string rule is a little ugly and needs docs.
2. **Make `description` optional.** Cleaner for the hash case, but `description` should be set in the normal case, and every existing caller changes.
3. **An enum for the description (`Memo` or `DescriptionHash`).** Most type-safe, but a clear breaking change and puts the hash concept in every general user's code path.

The team leaned toward 1, and that answer was accepted on the issue. Approaches 2 and 3 move complexity onto callers who never need a hash.

## Design

- **Model** (`crates/breez-sdk/core/src/models/mod.rs`): add `description_hash: Option<String>` to the variant, after `preimage`, with a doc comment: hex of a 32-byte SHA-256, used for LNURL-pay (LUD-06) invoices; when set the invoice commits to this hash instead of a memo and `description` must be empty. Add it to the manual `Debug` impl (not secret, print as-is). Also document on `description` that it must be empty when `description_hash` is set.
- **Receive path** (`receive.rs`): `receive_payment` destructures the field and passes it to `receive_bolt11_invoice` and `receive_bolt11_invoice_inner`, which gain a `description_hash: Option<String>` parameter. Resolve the description before creating the invoice:
  - `Some(hash)` with non-empty `description`: `InvalidInput("Set either a description or a description hash, not both")`.
  - `Some(hash)` that does not decode to exactly 32 bytes: `InvalidInput("Invalid description hash: expected 32 hex-encoded bytes")`.
  - `Some(hash)` valid: `InvoiceDescription::DescriptionHash(bytes)`.
  - `None`: `InvoiceDescription::Memo(description)`, as today.
  Extract the resolution into a small pure function so it can be unit tested without a wallet.
- **Independence:** `description_hash` combines freely with `payment_hash`, `preimage`, `amount_sats`, `expiry_secs` and `receiver_identity_public_key`. The existing `payment_hash` and `preimage` check is unchanged. The Spark address inclusion rule is unchanged.
- **Internal callers:** `BreezSdk::receive_bolt11_invoice_inner` gains the parameter; `lnurl_withdraw` passes `None`.
- **WASM:** add `description_hash: Option<String>` to the mirror variant.
- **CLI:** `--description-hash <hex>` on `receive`, `conflicts_with = "description"`, passed through for bolt11.
- **Existing constructions:** every Rust construction of the receive variant (itests, bench, CLI, the `models/mod.rs` tests, snippets, examples) adds `description_hash: None`. If the UniFFI default is not available, the non-Rust snippets that construct the variant (Kotlin, Swift, C#, Go, Python, Flutter, React Native, WASM) also pass it explicitly.
- **Docs:** one paragraph in `docs/breez-sdk/src/guide/receive_payment.md` under "BOLT11 invoice": when serving your own LNURL-pay endpoint, set `description_hash` to the hex SHA-256 of the exact metadata string sent to the payer and leave `description` empty; link LUD-06. A snippet tab in every language.

## Decisions

- Which shape does the team pick for the API (empty description plus optional `description_hash`, an optional description, or an enum)?: An optional hex `description_hash` field next to the existing `description: String`, with description required to be empty when the hash is set, and docs explaining it. (answered by roeierez)
- Should the LNURL metadata sync check change for description-hash invoices the integrator creates?: Leave it. `sync_lnurl_metadata` returns early without an LNURL server client and otherwise finds no metadata, so these payments just have no `lnurl_receive_metadata`. (suggested)
- Invalid hex or a wrong length returns `SdkError::InvalidInput`, as for `preimage`. (suggested)
- "Empty" means exactly `""`. A description of only whitespace together with a hash is rejected, so nothing the caller set is dropped. (suggested)
- Accept hex in either case; the field is not normalized when stored, since it is only an input. (suggested)
- `description_hash` does not change whether the invoice includes a Spark address. A Spark transfer fallback carries no description, which is fine for LNURL-pay. (suggested)
- The CLI takes the hash as hex, not the metadata to hash, to mirror the API. (suggested)
- UniFFI default: mark the field `uniffi(default = None)` if the UniFFI fork accepts defaults on enum variant fields, so Swift and Kotlin callers that use named arguments keep compiling. If it does not, ship without and label the PR "Breaking change". Rust struct literals break either way, as they did when `preimage` was added. (suggested)
- Unit tests live next to the resolution function in `receive.rs`: hash with empty description, hash with non-empty description, short hash, non-hex hash, no hash. An itest that creates such an invoice, decodes it and checks the `h` tag and absence of `d` is the builder's call depending on itest cost. (suggested)

## Left to the builder

- Exact error message wording, parameter order, and the name of the resolution function.
- Whether the guide gets a short LNURL-pay example of computing the hash or only prose.

## Open questions

None that block the design. The reviewer should confirm the breaking-change handling above (UniFFI default versus the "Breaking change" label).
