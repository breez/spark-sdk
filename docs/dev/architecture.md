# Architecture

## Crate layers

Each workspace crate sits on a layer, and its dependencies (other than
dev-dependencies) sit on lower layers. The crates on a numbered layer ship with
the SDK; a `tool` crate is a tool or a test, may depend on anything, and no
shipped crate depends on it. `breez-sdk-spark` also does not depend on `spark`
directly: it uses the protocol through `spark-wallet`.

`cargo xtask check-rules` reads this table and checks every manifest against it,
so a new crate needs a row.

| Crate | Layer | Directory | Role |
|---|---|---|---|
| `lnurl-models` | 0 | `crates/breez-sdk/lnurl-models` | Types the LNURL server and the SDK share |
| `macros` | 0 | `crates/macros` | Proc macros: test attributes, model derives, tracing spans, async trait and wasm helpers |
| `utils` | 0 | `crates/utils` | ECIES encryption, sat and msat conversion |
| `platform-utils` | 1 | `crates/platform-utils` | HTTP client, spawning and time, for native and wasm |
| `spark` | 2 | `crates/spark` | The Spark protocol: addresses, signing, operators, tokens, the store traits |
| `spark-wallet` | 3 | `crates/spark-wallet` | Wallet operations on top of the protocol |
| `breez-sdk-common` | 4 | `crates/breez-sdk/common` | Input parsing, LNURL, networking, the sync protocol |
| `flashnet` | 4 | `crates/flashnet` | Flashnet client: Orchestra for token conversion and cross-chain payments, and the rewards API |
| `spark-mysql` | 4 | `crates/spark-mysql` | MySQL tree, token and session stores |
| `spark-postgres` | 4 | `crates/spark-postgres` | PostgreSQL tree, token and session stores |
| `spark-sqlite` | 4 | `crates/spark-sqlite` | SQLite tree store |
| `breez-sdk-spark` | 5 | `crates/breez-sdk/core` | The SDK and its public API (`BreezSdk`) |
| `breez-sdk-spark-bindings` | 6 | `crates/breez-sdk/bindings` | UniFFI bindings for Go, Kotlin, Python, React Native, Swift |
| `breez-sdk-spark-wasm` | 6 | `crates/breez-sdk/wasm` | WebAssembly bindings for JavaScript and TypeScript |
| `breez-sdk-bench` | tool | `crates/breez-sdk/breez-bench` | Payment benchmarks |
| `breez-sdk-itest` | tool | `crates/breez-sdk/breez-itest` | Integration tests of the SDK |
| `cli` | tool | `crates/breez-sdk/cli` | The Rust CLI, which the language CLIs follow |
| `lnurl` | tool | `crates/breez-sdk/lnurl` | The LNURL server |
| `macro_test` | tool | `crates/macro_test` | Tests of `macros` |
| `nip65-publisher` | tool | `crates/nip65-publisher` | Publishes the Breez NIP-65 relay list |
| `spark-cli` | tool | `crates/internal` | A CLI for Spark wallets, including unilateral exits |
| `spark-itest` | tool | `crates/spark-itest` | Integration tests of the protocol and the wallet |
| `spark-itest-images` | tool | `crates/spark-itest-images` | The itest images' tags and the state snapshot, for xtask and `spark-itest` |
| `ssp-cli` | tool | `crates/spark-service-provider/ssp-cli` | A command line for the gRPC services of `sspd` |
| `sspd` | tool | `crates/spark-service-provider/sspd` | A Spark service provider for the itests and the local regtest |
| `test-databases` | tool | `crates/test-databases` | The MySQL and Postgres servers that the unit tests of a binary share |
| `uniffi-bindgen` | tool | `crates/breez-sdk/uniffi-bindgen` | Generates the UniFFI language bindings |
| `xtask` | tool | `crates/xtask` | The build automation behind every `make` target |

## Key Abstractions

- `Storage` trait - Pluggable persistence layer (see [storage.md](storage.md))
- `Signer` trait - Cryptographic operations (FROST threshold signing)
- `BitcoinChainService` trait - Blockchain provider interface
- `EventEmitter` - Broadcasts `SdkEvent` (Synced, PaymentSucceeded, PaymentFailed, etc.)

## Amounts

Sats and millisats convert through `utils::amount`, whose function names say
which way they round. Where two amounts cross a function boundary together, they
travel in a struct with named fields, such as `LightningSendAmounts`, so a swap
does not compile. `cargo xtask check-rules` fails an added line in a shipped crate
that divides or multiplies an amount by 1000, or reads a missing amount as zero
with `unwrap_or(0)` or `unwrap_or_default()`.

## Data Flow

```
BreezSdk (API) → SparkWallet (wallet ops) → Spark (protocol) → Operators (gRPC)
     ↓
Storage → SyncedStorage → Breez Sync Service (multi-device)
```

## Workspace Configuration

- Rust edition 2024
- MSRV 1.88 for the crates the SDK ships: the bindings, the wasm package and the workspace crates they depend on. Each of their manifests contains `rust-version.workspace = true`, so clippy lints them against 1.88. A new crate the SDK ships, or one a shipped crate depends on, needs the same line: `cargo xtask check-rules` fails without it.
- Binaries and test crates declare no `rust-version`, so clippy lints them against the pinned toolchain (`rust-toolchain.toml`).
- Resolver 3: when cargo resolves new versions (`cargo update`, `cargo add`), it prefers releases that support the lowest `rust-version` in the workspace, for every crate. When a binary needs a newer release, its version requirement names it (see `async-graphql`).
- Clippy: style, pedantic, suspicious, complexity and perf warnings, plus the lints the root `Cargo.toml` lists against debugging leftovers (`dbg_macro`, `print_stdout`) and against what a library must not do to the app that embeds it (`exit`, `mem_forget`). Every shipped crate inherits them with `[lints] workspace = true`, and `cargo xtask check-rules` fails without it. `clippy.toml` bans spawning straight on tokio, which loses the current span, and the blocking calls that stall the async runtime or have no thread in WASM. Each entry gives its reason and what to use instead.
- Six more clippy lints hold new code only: `wildcard_enum_match_arm`, `as_conversions`, `map_err_ignore`, `let_underscore_must_use`, `allow_attributes_without_reason` and `iter_over_hash_type`. Code written before them has hundreds of hits, so they are not in `Cargo.toml`. `cargo xtask clippy` and `wasm-clippy` turn them on and fail a hit only on a line added since `--base` (default `origin/main`) in shipped code outside its tests. Where one is right, put `#[expect(clippy::<lint>, reason = "...")]` on the narrowest statement that holds the line, and for `wildcard_enum_match_arm` on the `match`: on the `_` arm it does not apply.
- Shipped code does not tell errors apart by their message (`err.to_string().contains(..)`): the message changes without notice. Match the variant, the gRPC code or the operators' `ErrorInfo` reason. `cargo xtask check-rules` fails an added line that does, unless a `// error-text: <why>` comment says the text is all the other side gives.
- The crates the wasm package builds read the clock through `platform_utils::time`: `std::time::Instant` and `SystemTime` panic on wasm32-unknown-unknown. The wasm clippy pass (`make wasm-clippy-check`) bans them through a config xtask writes from `clippy.toml`.
- Code that can panic (`unwrap`, `expect`, indexing, string slicing, `panic!`, `todo!` and the like) warns in every crate on workspace lints: the reasons are next to the list in the root `Cargo.toml`. In tests, `clippy.toml` allows `unwrap`, `expect`, indexing and `panic!`. Code that clippy does not see as a test (test-utils modules, `tests/*.rs` helpers, dev binaries) allows only the lints it trips, with a reason.
- Release builds use LTO and `opt-level = "z"` for size optimization
- Uses `cargo xtask` for build automation (aliased in `.cargo/config.toml`)
