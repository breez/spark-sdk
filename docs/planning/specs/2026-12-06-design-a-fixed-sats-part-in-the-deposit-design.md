# Design: a fixed sats part in the deposit claim fee ceiling

Issue: #1397, "Allow a fee rate plus fixed sats as an automatic claim fee ceiling".
Size: a small change in logic, spread over the public API surface (core, WASM, the Rust CLI,
the guide and the snippets in every language).

## Intent

A deposit claim fee ceiling (`MaxFee`) today is one on-chain part (a fixed amount, a rate, or
the recommended rate plus a leeway) plus an optional share of the deposit (`proportional_ppm`).
It cannot say "1 sat/vB plus 500 sats". The issue asks to allow a fee rate combined with a fixed
amount of sats.

The why, read from the code and the guide (the issue does not state it): the provider's claim
fee is not purely a function of the on-chain fee rate. A rate-only ceiling at 1 sat/vB resolves to
99 sats (`CLAIM_TX_SIZE_VBYTES` is 99), so any fixed component of the provider's fee pushes the
claim over the ceiling even when the network is quiet. A fixed amount alone does not follow the
fee market. A rate plus a fixed cushion does both: it tracks on-chain fees and leaves room for a
flat provider fee. `proportional_ppm` was added for the same reason for the part of the fee that
grows with the deposit; this adds the flat part.

## Goals

- `MaxFee` can express an on-chain part plus a fixed number of sats, for example
  1 sat/vB + 500 sats, and the same with `NetworkRecommended` (recommended rate + leeway + 500
  sats).
- The ceiling in sats is `onchain.to_sats(99) + fixed_sats + deposit * ppm / 1_000_000`, with
  saturating arithmetic, wherever a ceiling is resolved: the configured
  `max_deposit_claim_fee`, `ClaimDepositRequest.max_fee`, the per-deposit stored ceiling, the
  instant and the mature claim paths, and the `max_fee_sats` shown in claim quotes.
- Ceilings stored before this change load unchanged, in every storage, with no migration.

## Non-goals

- Changing the default `max_deposit_claim_fee` (stays 1 sat/vB + 1000 ppm).
- Changing how the larger of the stored and configured ceilings is chosen at maturity
  (`larger_ceiling` already compares resolved sats, so it needs no change).
- Editing the language CLIs under `crates/breez-sdk/bindings/examples/cli/langs/`: the
  Sync CLI Languages workflow propagates Rust CLI changes.

## Anti-goals

- Stored ceilings failing to load, or loading with a different value, after the upgrade.
- A ceiling that is silently lower than what the caller asked for on the current SDK.
- A breaking change to `MaxOnchainFee` that forces every binding user to handle a new variant.

## Constraints

- `MaxFee` is a public UniFFI record and a WASM type. The new field follows `proportional_ppm`:
  `Option`, `#[uniffi(default = None)]`, so Kotlin, Swift, Python, C# and Dart callers that omit
  it keep compiling. Rust struct literals do not have defaults (see Open questions).
- `MaxFee` persists through `StoredMaxFee` (serde `from`/`into`). Each `StoredMaxFee` variant
  gains `#[serde(default, skip_serializing_if = "Option::is_none")] fixed_sats: Option<u64>`.
  A ceiling with no fixed part serializes byte for byte as today, so storage written by this SDK
  stays readable by older SDKs whenever the new field is unused. `StoredMaxFee` has no
  `deny_unknown_fields`, so an older SDK reading a ceiling that has a fixed part loads it without
  that part: a lower ceiling, which admits less and never pays more than asked. Accepted.
- WASM: JS storages keep the object they were given. The current nested shape
  (`{ onchain, proportionalPpm }`) deserializes through `serde_wasm_bindgen`, where a missing
  `Option` field is `None`. The legacy flat shape (`{ type, ...fields, proportionalPpm }`) in
  `deserialize_stored_max_fee` never carries a fixed part, so it maps to `fixed_sats: None`.
- Money: saturating adds only, no overflow panics. `fixed_sats` is `u64` sats.
- No em-dashes or en-dashes in code, comments, docs or the PR.

## Approaches

1. **An optional `fixed_sats: Option<u64>` on `MaxFee`, added on top of any on-chain kind
   (picked).** Mirrors `proportional_ppm` exactly: one new record field, one more term in
   `ResolvedMaxFee::ceiling_sats`, a serde-default field in `StoredMaxFee`. Works with all three
   on-chain kinds, including `NetworkRecommended`, which is where a cushion matters most. Cost:
   with `MaxOnchainFee::Fixed` it is redundant (two fixed amounts add up), which is harmless and
   documented. Non-breaking for every binding with defaults.
2. **New `MaxOnchainFee` variants, such as `RateAndFixed { sat_per_vbyte, amount }`.** Reads
   naturally for the issue's example, but needs a second variant for the recommended rate plus a
   leeway plus a fixed amount, adds two `StoredMaxFee` variants that older SDKs cannot read at
   all (they would fail to deserialize, not just drop a field), and breaks every exhaustive match
   on `MaxOnchainFee` in Swift, Dart, Kotlin `when` and Rust. Rejected.
3. **Turn the on-chain part into a list of summed parts.** Most general, but a large API reshape
   and storage format change for one combination. Rejected.

## The design

### Core (`crates/breez-sdk/core`)

- `models/mod.rs`
  - `MaxFee` gains `fixed_sats: Option<u64>` with `#[cfg_attr(feature = "uniffi",
    uniffi(default = None))]`. Doc comment: a fixed number of sats added on top of the on-chain
    part, to allow for a flat provider fee; it applies to every claim, early ones included; unset
    adds nothing. Update the struct doc to "an on-chain part plus an optional fixed amount and an
    optional share of the deposit amount".
  - `StoredMaxFee`: each variant gains the serde-default, skip-if-none `fixed_sats` field; both
    `From` conversions carry it.
  - `impl MaxFee`: `pub(crate) fn fixed_sats(&self) -> u64` returning `unwrap_or(0)`, next to
    `proportional_ppm()`.
  - `Display for MaxFee`: after the on-chain part, append ` + {n} sats` when the fixed part is
    non-zero, then the existing ` + {ppm} ppm`. Example: `Rate: 1 + 500 sats + 1000 ppm`.
  - Serde tests next to the existing ones (around line 4217): a ceiling with a fixed part
    round-trips as `{"Rate":{"sat_per_vbyte":1,"fixed_sats":500}}`; a stored ceiling without it
    loads with `fixed_sats: None`; a ceiling without it serializes exactly as before.
- `sdk/deposits.rs`
  - `ResolvedMaxFee` gains `fixed_sats: u64`; `new(onchain, fixed_sats, proportional_ppm)`.
  - `ceiling_sats` adds it with `saturating_add`. Update its doc and the struct doc.
  - Unit tests: the issue's example, `Fee::Rate { sat_per_vbyte: 1 }` + 500 sats = 599 sats;
    rate + fixed + ppm together; a saturating case with `fixed_sats = u64::MAX`.
  - Update existing `ResolvedMaxFee::new` calls and `MaxFee` literals in tests.
- `sdk/sync.rs`: `resolve_max_claim_fee` passes `max_fee.fixed_sats()` into
  `ResolvedMaxFee::new`.
- `sdk/mod.rs` (`default_config`), `chain/mod.rs` tests, `persist/tests.rs`: `MaxFee` literals
  gain `fixed_sats: None`. `persist/tests.rs` adds a ceiling with a fixed part to the stored
  ceilings it round-trips through every storage (around line 1940).
- `needs_own_ceiling_resolution` compares whole `MaxFee`s with `!=`, so a stored ceiling that
  differs only in its fixed part resolves on its own. No change needed.

### WASM (`crates/breez-sdk/wasm`)

- `models/mod.rs`: the `MaxFee` mirror gains `pub fixed_sats: Option<u64>`.
  `deserialize_stored_max_fee`'s flat path sets `fixed_sats: None`.
- `models/tests.rs`: a nested stored ceiling with `fixedSats` loads with it; one without loads
  with `None`; the flat legacy shape still loads.

### Rust CLI (`crates/breez-sdk/cli`)

- `claim-deposit`: `--fee-sat` may now be combined with `--sat-per-vbyte` or
  `--recommended-fee-leeway`. Alone it stays the on-chain `Fixed` amount, as today. Combined, the
  rate or leeway is the on-chain part and `--fee-sat` becomes `fixed_sats`. `--sat-per-vbyte`
  with `--recommended-fee-leeway` stays an error. Update the `fee_sat` help text to say so.
  The "proportional_ppm requires ..." check is unchanged.
- `grammar_tests.rs`: rate + fee-sat, leeway + fee-sat, fee-sat alone, rate + leeway rejected.

### Guide and snippets (`docs/breez-sdk`)

- `src/guide/config.md` and `src/guide/onchain_claims.md`: add a sentence after the
  `proportional_ppm` one: `{{#name fixed_sats}}` adds a fixed number of sats on top of the
  on-chain part, to allow for a flat provider fee, for example 1 sat/vbyte plus 500 sats. Like
  the share, it counts toward every claim.
- Snippets: every `MaxFee` construction must still compile in all nine languages (Rust needs the
  new field in each literal; others only where the binding has no default). Update the
  `config:max-deposit-claim-fee` rate example in each language to show a fixed part, for example
  `Rate { sat_per_vbyte: 1 }` with `fixed_sats: 500`, so the guide shows the combination. Follow
  `docs/dev/guide-docs.md` and the `update-snippets` skill.

### Done check

Given a `MaxFee { onchain: Rate { sat_per_vbyte: 1 }, fixed_sats: Some(500), proportional_ppm:
None }`, resolving it and calling `ceiling_sats` for any deposit gives 599 sats. A ceiling stored
before the change loads with `fixed_sats: None` in SQLite, Postgres, MySQL and WASM storages.
`make check` passes.

## Decisions

- How should the combined ceiling be modeled: a new optional field on `MaxFee`, or a new
  `MaxOnchainFee` variant? An optional `fixed_sats` field on `MaxFee`, uniffi default `None`,
  serde default, added in `ResolvedMaxFee::ceiling_sats`, following `proportional_ppm`.
  (suggested)
- Should the default config's `max_deposit_claim_fee` gain a fixed part? No, it stays at
  1 sat/vB + 1000 ppm; the issue asks to allow the combination and gives 500 sats only as an
  example. (suggested)
- Field name: `fixed_sats`. It names the unit, matching the `_sats` suffix used elsewhere, and
  the doc comment distinguishes it from `MaxOnchainFee::Fixed`. (suggested)
- CLI: reuse `--fee-sat` as the fixed part when combined with a rate or leeway, rather than a
  new flag. The issue's example reads directly as `--sat-per-vbyte 1 --fee-sat 500`, and
  `--fee-sat` alone keeps its meaning and its ceiling. (suggested)
- The fixed part is allowed with `MaxOnchainFee::Fixed` too: the two amounts add. Rejecting it
  would need a new validation error for no gain. (suggested)

## Left to the builder

- Exact doc comment wording, test names and the placement of new tests within existing modules.
- Whether the snippet example is the config one only or also the per-deposit `RefundingPayments`
  one (the config one is required).

## Open questions

1. **Is a source-breaking change to `MaxFee` for Rust integrators acceptable?** `MaxFee` is a
   public struct with all fields public, so adding `fixed_sats` breaks every Rust caller that
   builds a `MaxFee` literal or destructures it without `..`. Binding users are unaffected
   (uniffi default `None`). If it is acceptable, the plan adds the field as designed and the PR
   gets the "Breaking change" label, as `docs/dev/sdk-interface.md` asks. If it is not, the plan
   needs a different Rust shape (for example constructors on `MaxFee`), which also changes the
   Rust snippets and CLI. Recommendation: accept it, as was done for `proportional_ppm`. If
   `proportional_ppm` has not shipped in a release yet, this lands in the same release and costs
   Rust callers nothing extra; that could not be confirmed from the repo.
