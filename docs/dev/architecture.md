# Architecture

## Crate Structure

- **crates/breez-sdk/core** - Main SDK library with public API (`BreezSdk`)
- **crates/breez-sdk/common** - Shared utilities, LNURL support, networking, sync protocol
- **crates/breez-sdk/bindings** - UniFFI bindings for Go, Kotlin, Python, React Native, Swift
- **crates/breez-sdk/wasm** - WebAssembly bindings for JavaScript/TypeScript
- **crates/breez-sdk/cli** - Command-line interface for testing
- **crates/spark** - Low-level Spark protocol (addresses, signing, operators, tokens)
- **crates/spark-wallet** - High-level wallet operations wrapping Spark protocol
- **crates/xtask** - Custom build tasks (powers `make` commands via `cargo xtask`)

## Key Abstractions

- `Storage` trait - Pluggable persistence layer (see [storage.md](storage.md))
- `Signer` trait - Cryptographic operations (FROST threshold signing)
- `BitcoinChainService` trait - Blockchain provider interface
- `EventEmitter` - Broadcasts `SdkEvent` (Synced, PaymentSucceeded, PaymentFailed, etc.)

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
- Clippy: pedantic + suspicious + complexity + perf warnings enabled
- Release builds use LTO and `opt-level = "z"` for size optimization
- Uses `cargo xtask` for build automation (aliased in `.cargo/config.toml`)
