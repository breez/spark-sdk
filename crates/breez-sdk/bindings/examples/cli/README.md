# Breez SDK - CLI Examples

Example CLI clients for the [Breez SDK](../../../../../README.md) in multiple languages.

## Source of Truth

The **[Rust CLI](../../../cli/)** (`crates/breez-sdk/cli/`) is the canonical implementation. All other language CLIs are ports that mirror its commands, arguments, and behavior.

A PR that changes the Rust CLI or the public SDK API ports the change to every language CLI in the same PR, and CI builds them there. After a merge to `main` that changes the Rust CLI, the [sync-cli](../../../../../.github/workflows/sync-cli.yml) workflow runs all language syncs in parallel and opens a single PR for any drift the PR missed. Individual languages can be targeted via `workflow_dispatch` with the `languages` input.

## Available Languages

| Language | Path | Status |
|----------|------|--------|
| [C#](langs/csharp/) | `langs/csharp/` | Active |
| [Flutter (Dart)](langs/flutter/) | `langs/flutter/` | Active |
| [Go](langs/golang/) | `langs/golang/` | Active |
| [Kotlin Multiplatform](langs/kotlin-multiplatform/) | `langs/kotlin-multiplatform/` | Active |
| [Python](langs/python/) | `langs/python/` | Active |
| [React Native](langs/react-native/) | `langs/react-native/` | Active |
| [Swift](langs/swift/) | `langs/swift/` | Active |
| [WASM (TypeScript)](langs/wasm/) | `langs/wasm/` | Active |

## Behavioral Tests

Shared end-to-end scenarios live in [`crates/breez-sdk/cli/tests/scenarios/`](../../../cli/tests/scenarios/): JSON files describing wallet flows as CLI commands plus expected output. They are shared verbatim across languages; each port gets a thin runner instead of ported tests. The Rust CLI runs them via `make cli-itest`; the WASM, Swift, and Kotlin ports run the same files via `make wasm-itest`, `make swift-itest`, and `make kotlin-itest`. See the [scenarios README](../../../cli/tests/scenarios/README.md) for the runner table, the schema, and the sync contract.

## Sync Prompts

The `sync-prompts/` directory contains per-language prompt configs (TOML) and a shared prompt template. Rendered for a language, Steps 1 to 4b are its porting guide: the conventions and file map to follow when porting a change in a PR. The steps after them are for the sync job. The [sync-cli](../../../../../.github/workflows/sync-cli.yml) workflow renders the same prompt after a merge.

```bash
python3 sync-prompts/generate.py --prompt-only flutter   # Print the porting guide
python3 sync-prompts/generate.py --list                   # List available languages
```

To add a new language, create `sync-prompts/langs/<lang>.toml` (use an existing one as reference) and add a matrix entry in `.github/workflows/sync-cli.yml`.
