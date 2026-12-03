# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Dependencies

The following system dependencies are required:

```bash
# Debian/Ubuntu
apt-get install -y protobuf-compiler

# macOS
brew install protobuf

# Arch Linux
pacman -S protobuf
```

On Linux, `make clippy-check` also needs libudev: the CLI's `fido2` feature pulls
in hidapi, whose build script looks for it via pkg-config.

```bash
apt-get install -y libudev-dev   # Debian/Ubuntu
pacman -S systemd-libs           # Arch Linux
```

## Build Commands

```bash
make build              # Build workspace (excludes WASM)
make build-release      # Release build with LTO
make build-wasm         # Build for WASM target
```

## Testing

```bash
make cargo-test         # Run Rust unit tests
make wasm-test          # Run WASM tests (browser + Node.js)
make itest              # Integration tests (requires Docker)
make breez-itest        # Breez integration tests (requires faucet credentials)
make cli-itest          # Shared CLI scenarios via the Rust CLI (faucet credentials; Docker for lnurl)
make wasm-itest         # Same scenarios via the wasm CLI port + npm-API smoke suite (Node >= 22)
make swift-itest        # Same scenarios via the swift CLI port (macOS)
make kotlin-itest       # Same scenarios via the kotlin-multiplatform CLI port (JVM)
```

Shared behavioral scenarios (JSON, shared verbatim across language CLI runners,
never ported) live in `crates/breez-sdk/cli/tests/scenarios/`; see its README
for the schema and the sync contract.

Run a single test:
```bash
cargo test <test_name> -p <package>
```

**Node.js version**: the WASM targets (`make wasm-test`, `make wasm-itest` and the
wasm snippet checks) need Node.js 22 or later, the npm package's minimum. CI runs
them on Node 24. `better-sqlite3` stays on 12.x: with 13.x, Node 22.0 to 22.13
crashes at the first open, Linux needs glibc 2.34, and npm drops the library on
lockfile installs without a C++ toolchain (npm/cli#9837).

## Itest Operator

The itests and `regtest/local` run Lightspark's current operator, whose code is not public, from the private image `ghcr.io/breez/spark-operator`. It is built from Breez's private mirror, github.com/breez/spark-breez (see its `breez/README.md`), and `crates/spark-itest/docker/spark-so-private.dockerfile` and `migrations-private.dockerfile` pin it by mirror commit. Building from Lightspark's public code instead, for when they update their public repository again, is in git history.

Never put the private code or an image built from it anywhere public. That includes CI caches and artifacts, which forks can read: CI builds the operator images in every job instead of caching them, and encrypts the itest state snapshot, whose operator dumps hold the private migrations, with the `ITEST_SNAPSHOT_KEY` secret.

## Local Regtest Environment

`regtest/local/` runs the services the local itests use as a standing
environment, for development on this repository: `docker compose up` (also
`make local-env-up`) and, natively, `nix run .#local-env`. Both take the scripts
in `regtest/local/scripts/`, so a change there reaches both. It is documented in
`regtest/local/README.md`.

Keep both setups in step when changing:

- **A dockerfile pin** (`ARG VERSION` in `crates/spark-itest/docker/spark-so-private.dockerfile`
  or `ldk-server.dockerfile`). The flake reads the pin itself, but the
  `vendorHash` and `cargoHash` in `regtest/local/nix/packages.nix` move with it:
  build the package, then copy the hash the failure prints.
- **`DATA_SYNC_VERSION` in `regtest/local/.env`.** Docker builds the commit it
  names, and `packages.nix` reads it from the same line; its `vendorHash` moves
  with it.
- **A git dependency in `Cargo.lock`**. `outputHashes` in `packages.nix` names
  every git source the workspace resolves; a new or moved one needs its hash.
- **sspd's flags, the SSP's pool shape, or a service's configuration.** They are
  written twice, in `regtest/local/docker-compose.yml` and in
  `regtest/local/nix/local-env.nix`.
- **A knob in `crates/spark-itest/docker/so.config.yaml`.** Each setup edits its
  own copy: docker in `crates/spark-itest/docker/entrypoint.sh`, nix in
  `regtest/local/nix/operator.sh`.
- **A published port or another setting.** Every one is an environment variable
  with a default. Add new ones to both setups, and to the settings table in
  `regtest/local/README.md`.

Both still load:

```bash
docker compose -f regtest/local/docker-compose.yml config --quiet
nix build .#local-env
```

## Code Quality

```bash
make check              # Run all checks (fmt, clippy, JS lint, tests) - use before committing
make fmt-check          # Check formatting
make fmt-fix            # Fix formatting
make clippy-check       # Run clippy lints (cargo + WASM)
make clippy-fix         # Fix clippy issues
make wasm-js-lint       # Run ESLint on the JS files under crates/breez-sdk/wasm/js
make wasm-typecheck     # Type-check the packed npm package on TypeScript 5, 6 and 7, skipLibCheck off (after wasm::all)
```

## Architecture

### Crate Structure

- **crates/breez-sdk/core** - Main SDK library with public API (`BreezSdk`)
- **crates/breez-sdk/common** - Shared utilities, LNURL support, networking, sync protocol
- **crates/breez-sdk/bindings** - UniFFI bindings for Go, Kotlin, Python, React Native, Swift
- **crates/breez-sdk/wasm** - WebAssembly bindings for JavaScript/TypeScript
- **crates/breez-sdk/cli** - Command-line interface for testing
- **crates/spark** - Low-level Spark protocol (addresses, signing, operators, tokens)
- **crates/spark-wallet** - High-level wallet operations wrapping Spark protocol
- **crates/xtask** - Custom build tasks (powers `make` commands via `cargo xtask`)

### Key Abstractions

- `Storage` trait - Pluggable persistence layer (see Storage Implementations below)
- `Signer` trait - Cryptographic operations (FROST threshold signing)
- `BitcoinChainService` trait - Blockchain provider interface
- `EventEmitter` - Broadcasts `SdkEvent` (Synced, PaymentSucceeded, PaymentFailed, etc.)

### Storage Implementations

The `Storage` trait (`crates/breez-sdk/core/src/persist/mod.rs`) has multiple implementations. **When adding new Storage functionality, all implementations must be updated.**

| Implementation | Location | Platform | DB |
|---|---|---|---|
| SQLite (Rust) | `crates/breez-sdk/core/src/persist/sqlite/storage.rs` | Native (macOS, Linux, Windows) | SQLite |
| PostgreSQL (Rust) | `crates/breez-sdk/core/src/persist/postgres/storage.rs` | Server (feature-gated: `postgres`) | PostgreSQL |
| MySQL (Rust) | `crates/breez-sdk/core/src/persist/mysql/storage.rs` | Server (feature-gated: `mysql`) | MySQL |
| Web (JS) | `crates/breez-sdk/wasm/js/web-storage/index.js` | Browser (WASM) | IndexedDB |
| Node SQLite (JS) | `crates/breez-sdk/wasm/js/node-storage/index.cjs` | Node.js (WASM) | SQLite (`better-sqlite3`) |
| Node Postgres (JS) | `crates/breez-sdk/wasm/js/postgres-storage/index.cjs` | Node.js (WASM) | PostgreSQL (`pg`) |
| Node MySQL (JS) | `crates/breez-sdk/wasm/js/mysql-storage/index.cjs` | Node.js (WASM) | MySQL (`mysql2`) |

All implementations run the **same shared test suite** in `crates/breez-sdk/core/src/persist/tests.rs`. When modifying storage:

1. Update every implementation listed above
2. Add test coverage to the shared test suite (`tests.rs`)
3. Add calls to any new test functions in **each** implementation's test harness:
   - Rust SQLite: `crates/breez-sdk/core/src/persist/sqlite/storage.rs` (test module at bottom)
   - Rust Postgres: `crates/breez-sdk/core/src/persist/postgres/storage.rs` (test module at bottom)
   - Rust MySQL: `crates/breez-sdk/core/src/persist/mysql/storage.rs` (test module at bottom)
   - Web: `crates/breez-sdk/wasm/src/persist/tests/web.rs`
   - Node SQLite: `crates/breez-sdk/wasm/src/persist/tests/node.rs`
   - Node Postgres: `crates/breez-sdk/wasm/src/persist/tests/postgres.rs`
   - Node MySQL: `crates/breez-sdk/wasm/src/persist/tests/mysql.rs`

JS implementations also have migration files (`migrations.cjs`) alongside their `index.cjs`.

The x402 replay store (`X402ReplayStore`, `crates/breez-sdk/core/src/x402/store.rs`) is separate from `Storage` and has its own implementations: Rust `crates/breez-sdk/core/src/persist/{sqlite,postgres,mysql}/x402_store.rs` and Node `crates/breez-sdk/wasm/js/{node,postgres,mysql}-x402-store/`, with no IndexedDB one. They run the shared suite `x402_replay_store_tests::run_all` in each Rust store's test module and in the Node harnesses listed above. A Rust server and a Node server may share one database, so keep their schemas, migration tables and migration lock names identical.

### Postgres/MySQL `brz_` Naming Convention

All SDK-owned Postgres and MySQL schema identifiers — tables, indexes, and named constraints (PKs, FKs) — are prefixed with `brz_` (e.g. `brz_payments`, `brz_idx_payments_user_timestamp`, `brz_fk_token_outputs_metadata_user`). This isolates the SDK's schema from customer-managed tables sharing the same database.

**The SQLite tree store also uses the `brz_` prefix** (Rust `spark-sqlite` and the Node `better-sqlite3` store), for consistency with the other backends rather than out of necessity: its tables are already `tree`-named, which is what keeps them clear of the main storage's in the file they share. It does track its schema in a `brz_tree_schema_migrations` table rather than the file's `PRAGMA user_version`, which the main storage owns. The main SQLite storage's own tables and the browser **IndexedDB** stores are NOT prefixed — the main storage owns its file, and each IndexedDB database is per-origin isolated (the tree store there uses a separate `-tree` database).

When adding a new table, index, or named constraint to a Postgres/MySQL migration:
1. Use the `brz_` prefix in the `CREATE` statement and every query that references it.
2. Add the new identifier to the corresponding store's `SCHEMA_RENAMES` const so existing deployments upgrade cleanly. The const is consumed by `run_migrations(.., Some(&SCHEMA_RENAMES))` in `crates/spark-postgres/src/migrations.rs` / `crates/spark-mysql/src/migrations.rs`.
3. Mirror the same change in the WASM JS package's `migrations.cjs` (the `_applySchemaRenames` method).

### Data Flow

```
BreezSdk (API) → SparkWallet (wallet ops) → Spark (protocol) → Operators (gRPC)
     ↓
Storage → SyncedStorage → Breez Sync Service (multi-device)
```

## Updating SDK Interfaces

When changing the SDK's public interface, update these files:

1. **crates/breez-sdk/core/src/models.rs** - Add UniFFI macros to interface types
2. **crates/breez-sdk/wasm/src/models.rs** - Update exported structs/enums
3. **crates/breez-sdk/wasm/src/sdk.rs** - Update WASM interface
4. **packages/flutter/rust/src/models.rs** - Update mirrored structs/enums
5. **packages/flutter/rust/src/sdk.rs** - Update Flutter interface

## Adding SdkError Variants

Every `SdkError` variant (`crates/breez-sdk/core/src/error.rs`) has a section on the guide's errors page, `docs/breez-sdk/src/guide/errors.md`, whose id is the variant name in kebab-case (`<h3 id="deposit-too-small">`). A test fails when a variant has no section.

When adding a variant:

1. Add it to the enum and to the Flutter mirror in `packages/flutter/rust/src/errors.rs`.
2. Add its section to `errors.md`: what it means, when it happens and what to do, linking to the feature's guide page when there is one.
3. If the section tells developers how to resolve the error, give the variant a `docs_url: String` field that links to the section:
   - declare the link in the `docs_url` module with `errors_page!("<kebab-id>")`
   - add a `pub(crate)` constructor in `impl SdkError` that sets it, and build the error only through that constructor
   - add the variant to `SdkError::docs_url()` and to `linked_errors()` in `docs_url_tests`, which checks that each link points at the variant's own section
4. Keep the URL out of the `#[error(...)]` message. Apps show messages to end users. Bindings read the field, and JavaScript receives it as the `docsUrl` property of the thrown `Error`.

Section ids are permanent once released, because older SDKs keep linking to them. Adding a field to a released variant breaks callers that match every field (Swift, Dart, Rust patterns without `..`), so give the PR the "Breaking change" label. Don't add `docs_url` to unit variants (that turns Kotlin objects into classes) or to `DepositClaimError` (it is persisted with each deposit).

## Documentation Inline Syntax

In mdbook docs under `docs/breez-sdk/src/`, reference every Rust identifier — functions, methods, types, struct fields, parameters, enum variants — via the preprocessor macros below. They render the identifier in the case convention of the reader's selected language tab.

- `{{#name identifier}}` — functions, methods, types, struct fields, parameters
  - Rust/Python: `get_info` (snake_case)
  - Swift/Kotlin/JS/Flutter: `getInfo` (camelCase)
  - Go/C#: `GetInfo` (PascalCase)

- `{{#enum Type::Variant}}` — enum variants
  - Rust: `SdkEvent::Synced`
  - Python: `SdkEvent.SYNCED`
  - Swift: `SdkEvent.synced`
  - Go: `SdkEventSynced`
  - Others: `SdkEvent.Synced`

Example:

```markdown
Call {{#name get_info}} after each {{#enum SdkEvent::Synced}} event.
```

See [snippets-processor/src/main.rs](docs/breez-sdk/snippets-processor/src/main.rs) for transformation rules.

## Snippet Line Length

Anchored snippet regions (the code between `// ANCHOR:` and `// ANCHOR_END:`) render verbatim in the docs and clip on narrow viewports past ~100 columns. Keep those lines within ~100 cols. Helper code outside anchors is not rendered and may run long.

Native formatters only get you part of the way. `cargo fmt`, `dart format`, and `swift format` wrap code structure (call chains, argument and collection literals), so run them and let them handle that. But they will NOT split a string literal or reflow a comment, and `gofmt`, `dotnet format`, and eslint do not wrap at all. Since many long snippet lines are log/print message strings, wrap those by hand on a best-effort basis in every language: split a long string with the language's concatenation (`+` or adjacent string literals), break object/argument lists one element per line, move a trailing comment above its statement. Never break a single long token (an LNURL, invoice, or address literal): leave it as-is.

## Generated Files Policy

Files with a `Generated by <tool>` header get overwritten on the next codegen run. Never edit them in place. Check for the header with `grep -rln "Generated by" packages/` before touching anything under `packages/react-native/` or `packages/flutter/`.

Two ways to handle changes:

1. **Move the code out of the codegen tree.** If you're adding a whole hand-written file, place it in a source root the generator doesn't own. For React Native Android that means `src/main/kotlin/` instead of `src/main/java/` (the latter is wiped by `yarn ubrn:clean`). Example: `BreezSdkSparkPasskeyModule.kt` and `CredentialManagerPrfCore.kt`.

2. **Add a post-codegen patch script.** When the edit has to live inside a generated file (e.g. `build.gradle` dependencies, `TurboReactPackage.getModule()`, `src/index.tsx` exports), commit a script that re-applies the edit after every regen. Canonical example: `packages/react-native/scripts/post-ubrn.js`, wired into `ubrn:android` / `ubrn:ios` / `ubrn:checkout` in `package.json`. Every patch must be idempotent (runs as a no-op on the second pass) and anchor-guarded (fails loudly if the anchor text is missing, so upstream format changes surface as build errors instead of silent regressions).

The committed tree always has every edit applied, so fresh clones build without running the script. The script is a safety net for future regens.

## CLI Modification Policy

**Do not modify language-specific CLIs** (`crates/breez-sdk/bindings/examples/cli/langs/`) unless:
- Fixing failures in the **CLI matrix** or **Flutter** (which includes Flutter/Dart CLI static analysis) CI jobs. Always fix those CI failures, as this gives the Sync CLI Languages workflow (`sync-cli.yml`) better context when propagating future Rust CLI changes. Keep fixes minimal: only make changes needed to pass the build. Do not add new features, flags, or update descriptions; leave full feature propagation to the sync workflow.
- Explicitly requested by the user (e.g. porting a new feature for testing).

The **Sync CLI Languages** workflow (`sync-cli.yml`) automatically propagates Rust CLI changes to all language CLIs. Unnecessary modifications to language CLIs create PR noise.

The **Rust CLI** (`crates/breez-sdk/cli/`) can be modified freely as it is the source of truth that the sync workflow reads from.

## Planning and Implementing

To plan a change, use the `breez-plan` skill and ask for the issue if there is none. To
implement a plan, use `breez-implement` with the plan's PR.

## Workspace Configuration

- Rust edition 2024
- MSRV 1.88 for the crates the SDK ships: the bindings, the wasm package and the workspace crates they depend on. Each of their manifests contains `rust-version.workspace = true`, so clippy lints them against 1.88. A new crate the SDK ships, or one a shipped crate depends on, needs the same line.
- Binaries and test crates declare no `rust-version`, so clippy lints them against the pinned toolchain (`rust-toolchain.toml`).
- Resolver 3: when cargo resolves new versions (`cargo update`, `cargo add`), it prefers releases that support the lowest `rust-version` in the workspace, for every crate. When a binary needs a newer release, its version requirement names it (see `async-graphql`).
- Clippy: pedantic + suspicious + complexity + perf warnings enabled
- Release builds use LTO and `opt-level = "z"` for size optimization
- Uses `cargo xtask` for build automation (aliased in `.cargo/config.toml`)

## Comment Style

Comments are for the reader, not the writer. Apply these rules to any new or modified comment, including doc-comments and module headers.

### 0. No em-dashes or en-dashes

Do not use em-dashes (`—`) or en-dashes (`–`) anywhere in the codebase: code, comments, doc-comments, commit messages, PR descriptions, guide markdown, snippets. Use the punctuation that fits the relationship between clauses:

- Explanatory aside: colon. `X is not supported: Y is the reason.`
- Two independent clauses: period. `Do A. Do B.`
- Contrast: comma + conjunction. `A is true, but B is also true.`
- Parenthetical: parentheses. `A (which is the reason) ...`
- Numeric range: "to". `3 to 5 lines`, not `3–5 lines`.

This applies before every rule that follows.

### 1. Cut what the code already says

Default to writing no comment. Add one only when the WHY is non-obvious: a hidden constraint, a workaround for a specific bug, a subtle invariant, behavior that would surprise a reader. If removing the comment wouldn't confuse a future reader, delete it. A long comment block is a code smell: it usually means the underlying code wants to be split into smaller, better-named units instead.

**Audit attached docs when signatures change.** When you remove or rename a parameter, struct field, or enum variant, also grep nearby `@param`, `///`, `/**`, JSDoc, KDoc blocks for the old name. A stale `@param autoRegister` describing a parameter that no longer exists is worse than no doc: it lies about the current signature. Same for `excludeCredentialIds` that became per-call instead of per-instance: the constructor doc has to follow.

### 2. Compact what stays

Genuinely-necessary detail: target 3 to 5 lines. If you can't, the comment is doing the job of a separate doc: link out instead of inlining a whole essay. No multi-paragraph docstrings. One short sentence beats a tight paragraph beats a sprawling block.

### 3. Calibrate to the reader

Different surfaces have different audiences. Match the language:

| Surface | Audience | Pitch |
|---|---|---|
| Public API doc-comments (`///`, `/**`, Dart `///`, Swift `///`) | App developers integrating the SDK | What it does + why the caller cares. Skip platform-internal jargon. |
| Internal `//` comments | Engineers maintaining this file | Why the code is shaped this way (constraints, gotchas, references). Spec-level detail is fine. |
| Guide markdown (`docs/breez-sdk/src/guide/`) | Integrators reading the website | Conceptual, task-oriented. No implementation details unless they leak into the public API. |
| Snippets (`docs/breez-sdk/snippets/`) | Copy-paste starters | Minimal inline explanation; let the code speak. Long context belongs in the guide. |
| Commit messages / PR descriptions | Reviewers + future code-archaeologists | What changed and why. Not what the code looks like. |

When a comment is technically accurate but reads like a kernel-debug log to anyone outside the SDK team, rewrite it for the surface's audience. Pattern: "Simpler, non-tech version of: <original>" → answer *what* this does and *why* it's necessary, not *how* it works at the byte level.

### 4. Don't leak internal-looking specifics

Real production identifiers (Apple Team IDs, internal infra hostnames, employee names, customer IDs) don't belong in example comments. Use a placeholder (`<TEAM_ID>`, `your-app.com`, `<your api key>`). Same for stack-trace excerpts, error strings that contain user data, debugging breadcrumbs from one-off investigations: strip before committing.

**Don't leak language-specific type sugar in cross-language API docs either.** Public API docs cross language boundaries: UniFFI generates Swift / Kotlin, wasm-bindgen generates TypeScript, FRB generates Dart. A Rust doc that enumerates `Some(true)` / `Some(false)` / `None` on an `Option<bool>` field reads as gibberish to the Swift caller who sees `Bool?`, or the TS caller who sees `boolean | undefined`. Use plain values plus "unset" / "absent" / "missing": *"`true` restricts X. `false` allows Y. Unset uses the provider default."* Same for `Result<T, E>::Err(...)`, `Vec<u8>`, etc. The doc is read on every target, not just Rust.

### 5. Strip narrative; keep implementation facts

Comments describe the code that exists, not the history of how it got there. Implementation-focused only. Strip:

- **Development history**: "we used to do X, now we do Y because…", "originally returned Z but switched after…"
- **Step-by-step decision narrative**: "first we tried A, then B, finally C"
- **Credit-the-PR comments**: "added for #1234", "per design review", "recently fixed in PR #5678"
- **TODOs about the past**: "this used to be wrong, now corrected"
- **Chronicling intermediate choices**: alternatives considered, why they were rejected

The *only* acceptable narrative is a concise sketch (1 to 3 sentences) of a non-obvious **problem**, **why it couldn't be solved directly**, and the **workaround applied**. Frame this as a present-tense fact about the code, not a story:

> ✘ "We tried using `foo()` here but it deadlocks when called from the main thread, so we switched to `bar()`."
>
> ✓ "Uses `bar()` instead of `foo()`: `foo()` deadlocks on the main thread."

#### Pointers to active external context are fine

The "no PR/ticket context" rule is about crediting the PR that *added* the code, not about linking to the source of truth a workaround depends on. Link out when the comment would otherwise have to repeat detail that lives somewhere else:

- **An open upstream bug your workaround depends on**: `// Workaround for tokio-rs/tokio#1234 (open).`
- **A spec / RFC the implementation is reading**: `// CBOR major-type-2 byte string; see RFC 8949 §3.1.`
- **A design doc or PR description with the long-form analysis**: `// Rationale: github.com/our-org/our-repo/pull/5678.`

Rule of thumb: if the link disappeared, would a future reader lose information they need to maintain the code? If yes, keep it. If it's just a chronicle of who wrote it, drop it.

Durable reasoning (a constraint, invariant, or contract) belongs in the comment as a fact. Decision *history* belongs in the commit message.

### 6. Frame what something IS, not what happens or what isn't

A doc-comment answers "what is this thing and what is it for", not "what happens downstream when you use it" and not "what other things live elsewhere."

- **Lead with meaning, not consequence.** *"Restrict the assertion to credentials already on this device"* beats *"Suppresses the cross-device picker"*: the first describes what the field IS, the second only describes what HAPPENS when you set it. Consequences are useful, but they come after the meaning, not before it.
- **Don't document absence.** Sentences like *"Provider-scoped knobs (`rp_id`, `credentialRegistry`) live on the platform constructor"* on a struct that doesn't carry those knobs describe what *isn't* here. They're usually leftover artifacts of a refactor that moved fields out: they pollute the doc of the thing that *is* present, and the reader who needs `rp_id` will search for it anyway.
- **Don't restate the type.** `pub label: Option<String>` doesn't need *"An optional string label"* on top; the signature already says that. Document why the field is optional, what `None` means at the domain level, what the default is.
- **Don't document the callers.** A definition's doc (type, enum, variant, function, field) describes the thing and its contract, never who uses it or how specific callers use it. Naming callers inverts the dependency (the abstraction "knowing" its consumers) and the list goes stale the moment a caller is added, removed, or renamed. ✘ a variant doc'd as *"return the error; the X and Y paths recover from it themselves"*; ✓ *"return the error to the caller."* The "why this caller chose this option" belongs at the call site, where the caller documents its own decision. Test: if adding a new caller would force you to edit this comment, the comment is in the wrong place.

---

## SDK Usage Guide (For Integrators)

This section is for developers integrating the Breez SDK into their apps.

### API Key (Required)

A Breez API key is required for the SDK to work. Request one for free at:
**https://breez.technology/request-api-key/#contact-us-form-sdk**

### Installation

| Platform | Package |
|----------|---------|
| JavaScript/WASM | `npm install @breeztech/breez-sdk-spark` |
| React Native | `npm install @breeztech/breez-sdk-spark-react-native` |
| Python | `pip install breez-sdk-spark` |
| Go | `go get github.com/breez/breez-sdk-spark-go` |
| C# | `dotnet add package Breez.Sdk.Spark` |
| Swift | SPM: `https://github.com/breez/breez-sdk-spark-swift.git` |
| Kotlin | Maven: `https://mvn.breez.technology/releases` |
| Flutter | Git: `https://github.com/breez/breez-sdk-spark-flutter` |
| Rust | Git: `https://github.com/breez/spark-sdk` |

### Quick Start

See working examples in `docs/breez-sdk/snippets/` - these are compiled/tested and always up to date:

| Task | TypeScript | Rust |
|------|------------|------|
| Initialize | `wasm/getting_started.ts` | `rust/src/getting_started.rs` |
| Send payment | `wasm/send_payment.ts` | `rust/src/send_payment.rs` |
| Receive payment | `wasm/receive_payment.ts` | `rust/src/receive_payment.rs` |
| List payments | `wasm/list_payments.ts` | `rust/src/list_payments.rs` |
| Parse input | `wasm/parsing_inputs.ts` | `rust/src/parsing_inputs.rs` |
| LNURL-Pay | `wasm/lnurl_pay.ts` | `rust/src/lnurl_pay.rs` |
| Buy Bitcoin | `wasm/buying_bitcoin.ts` | `rust/src/buying_bitcoin.rs` |
| Events | `wasm/getting_started.ts` (search `addEventListener`) | `rust/src/getting_started.rs` (search `EventListener`) |

**Minimal TypeScript example:**

```typescript
import { connect, defaultConfig } from '@breeztech/breez-sdk-spark'

const config = defaultConfig('mainnet')
config.apiKey = '<your api key>'

const sdk = await connect({
  config,
  seed: { type: 'mnemonic', mnemonic: '<12/24 words>', passphrase: undefined },
  storageDir: './.data'
})

const info = await sdk.getInfo({ ensureSynced: true })
// info.balanceSats, info.tokenBalances

// To get addresses:
// const lnAddress = await sdk.getLightningAddress()
// const sparkAddr = await sdk.receivePayment({ paymentMethod: { type: 'sparkAddress' } })

await sdk.disconnect()
```

**Minimal Rust example:**

```rust
use breez_sdk_spark::*;

let mut config = default_config(Network::Mainnet);
config.api_key = Some("<your api key>".to_string());

let sdk = connect(ConnectRequest {
    config,
    seed: Seed::Mnemonic { mnemonic: "<words>".into(), passphrase: None },
    storage_dir: "./.data".to_string(),
}).await?;

let info = sdk.get_info(GetInfoRequest { ensure_synced: Some(true) }).await?;
// info.balance_sats, info.token_balances

sdk.disconnect().await?;
```

### Core API Methods

| Method | Description |
|--------|-------------|
| `connect(config, seed, storageDir)` | Initialize SDK |
| `disconnect()` | Clean shutdown |
| `getInfo()` | Get balance (sats) and token balances |
| `getLightningAddress()` | Get registered lightning address |
| `receivePayment(paymentMethod)` | Generate invoice, BTC address, or Spark address |
| `sendPayment(prepareResponse)` | Send payment (call prepareSendPayment first) |
| `prepareSendPayment(destination)` | Prepare a payment, get fees |
| `parse(input)` | Parse any input (invoice, address, LNURL) |
| `listPayments(filter)` | Get transaction history |
| `addEventListener(listener)` | Subscribe to events |
| `buyBitcoin(request)` | Get MoonPay URL to buy Bitcoin |

### SDK Events

- `synced` - Data synchronized, refresh UI
- `paymentSucceeded` - Payment completed
- `paymentFailed` - Payment failed
- `paymentPending` - Payment awaiting confirmation
- `claimedDeposits` - On-chain deposits claimed
- `unclaimedDeposits` - Deposits need manual claim

### Code Examples

Working code examples for all platforms are in `docs/breez-sdk/snippets/`:
- `rust/src/` - Rust examples
- `wasm/` - TypeScript/JavaScript examples
- `swift/` - Swift examples
- `kotlin_mpp_lib/` - Kotlin examples
- `flutter/lib/` - Dart examples
- `python/src/` - Python examples
- `go/` - Go examples
- `csharp/` - C# examples
- `react-native/` - React Native examples

### Common Gotchas

1. **WASM Web requires `init()`** - Call `await init()` before any SDK methods in browser environments (not needed for Node.js/Deno)

2. **Node.js version** - WASM and React Native require Node.js >= 22

3. **Storage paths** - On mobile (Android/iOS), use app-specific sandbox directories, not arbitrary paths

4. **One SDK instance per storage** - Each SDK instance needs its own unique `storageDir`

5. **Prepare before send** - Always call `prepareSendPayment()` first to get fees, then `sendPayment()` with the response

6. **Balance after sync** - Call `getInfo({ ensureSynced: true })` to get accurate balance, or listen for `synced` events

7. **Lightning address registration** - Call `registerLightningAddress()` to get a Lightning address; it's not automatic

### Networks

| Network | Config | Use Case |
|---------|--------|----------|
| `mainnet` | `defaultConfig('mainnet')` | Production |
| `testnet` | `defaultConfig('testnet')` | Testing with testnet Bitcoin |
| `regtest` | `defaultConfig('regtest')` | Development (no API key needed, use [Lightspark faucet](https://app.lightspark.com/regtest-faucet)) |

**Regtest** is recommended for development - free to use, no real value, supports Spark payments, deposits, withdrawals, and token issuance.

**Mainnet with small amounts** is recommended for Lightning testing (regtest has limited Lightning network).

### Error Handling

The SDK throws `SdkError` with these variants:

| Error | Meaning |
|-------|---------|
| `InsufficientFunds` | Not enough balance for payment |
| `InvalidInput` | Bad parameter (address, amount, etc.) |
| `NetworkError` | Connection/API issues |
| `StorageError` | Database/persistence issues |
| `MaxDepositClaimFeeExceeded` | On-chain fees too high for auto-claim |

```typescript
try {
  await sdk.sendPayment({ prepareResponse })
} catch (error) {
  if (error.message.includes('InsufficientFunds')) {
    // Handle insufficient balance
  }
}
```

### LNURL Operations

| Operation | Flow |
|-----------|------|
| **LNURL-Pay** | `parse(url)` → check `type === 'lnurlPay'` or `'lightningAddress'` → `prepareLnurlPay()` → `lnurlPay()` |
| **LNURL-Withdraw** | `parse(url)` → check `type === 'lnurlWithdraw'` → `lnurlWithdraw({ amountSats, withdrawRequest })` |
| **LNURL-Auth** | `parse(url)` → check `type === 'lnurlAuth'` → show domain to user → `lnurlAuth(requestData)` |

### Token Operations

**Receiving tokens:**
```typescript
// Get token balances
const info = await sdk.getInfo({ ensureSynced: true })
for (const [tokenId, balance] of Object.entries(info.tokenBalances)) {
  console.log(`${balance.tokenMetadata.ticker}: ${balance.balance}`)
}

// Receive via Spark invoice
const response = await sdk.receivePayment({
  paymentMethod: { type: 'sparkInvoice', tokenIdentifier: '<token id>', amount: '1000' }
})
```

**Sending tokens:**
```typescript
const prepareResponse = await sdk.prepareSendPayment({
  paymentRequest: '<spark address or invoice>',
  tokenIdentifier: '<token id>',
  amount: BigInt(1000)
})
await sdk.sendPayment({ prepareResponse })
```

**Issuing tokens (for token issuers):**
```typescript
const issuer = sdk.getTokenIssuer()
const metadata = await issuer.createIssuerToken({
  name: 'My Token', ticker: 'MTK', decimals: 6, isFreezable: false, maxSupply: BigInt(1_000_000)
})
await issuer.mintIssuerToken({ amount: BigInt(1000) })  // Mint to self
await issuer.burnIssuerToken({ amount: BigInt(500) })   // Burn from self
```

### Full Documentation

See `docs/breez-sdk/src/guide/` for complete documentation markdown files.