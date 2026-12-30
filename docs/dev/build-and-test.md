# Build and test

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
make cargo-test NEXTEST=1  # Same, test binaries in parallel through cargo-nextest, as CI runs them
cargo xtask test --no-docker  # Unit tests without Docker: tests that need a container are counted as left out
make wasm-test          # Run WASM tests (browser + Node.js)
make itest              # Integration tests (requires Docker)
make itest SHARD=exit   # One of the parts CI runs on its own runner (see the suite lists below)
make deployed-itest     # The spark-itest suites that reach the deployed regtest (requires faucet credentials)
make breez-itest        # Breez integration tests (requires faucet credentials)
make cli-itest          # Shared CLI scenarios via the Rust CLI (faucet credentials; Docker for lnurl)
make wasm-itest         # Same scenarios via the wasm CLI port + npm-API smoke suite (Node >= 22)
make swift-itest        # Same scenarios via the swift CLI port (macOS)
make kotlin-itest       # Same scenarios via the kotlin-multiplatform CLI port (JVM)
make flutter-itest      # Same scenarios via the Dart CLI port (after `just codegen` in packages/flutter)
```

The suites, and the shard each runs in, are listed in
`crates/spark-itest/suites.txt` and `crates/breez-sdk/breez-itest/local-suites.txt`.
A new spark-itest suite goes in its list, which an xtask unit test checks. A
breez-itest suite goes in its list only when it passes on a local stack. `make
itest` builds the suites with the workspace's `itest` profile, under which cargo
optimizes their hot dependencies. It runs two tests at a time, since every test
starts a cluster of its own. Once `make itest` has prepared the images and the
snapshot, `cargo test --profile itest -p spark-itest -p breez-sdk-itest --features
breez-sdk-itest/local-itest --test <suite> -- --test-threads=2` runs one suite the
same way.

Shared behavioral scenarios (JSON, shared verbatim across language CLI runners,
never ported) live in `crates/breez-sdk/cli/tests/scenarios/`; see its README
for the schema and the sync contract. A plain `cargo test` ignores them, and the
itest targets above include them.

Run a single test:
```bash
cargo test <test_name> -p <package>
```

Through cargo test, `cargo xtask test` ends with one summary line, and fails when
no test ran. Core's tests build with the features its dev-dependency on itself
lists, so a test module behind any other feature does not run.

**Node.js version**: the WASM targets (`make wasm-test`, `make wasm-itest` and the
wasm snippet checks) need Node.js 22 or later, the npm package's minimum. CI runs
them on Node 24. `better-sqlite3` stays on 12.x: with 13.x, Node 22.0 to 22.13
crashes at the first open, Linux needs glibc 2.34, and npm drops the library on
lockfile installs without a C++ toolchain (npm/cli#9837).

### Where unit tests live

Unit tests, and the helpers only they use, go in a file of their own, so a diff shows
what changed in the code apart from what changed in its tests:

| Code | Tests |
|---|---|
| `src/foo.rs` | `src/foo/tests.rs` |
| `src/foo/mod.rs` | `src/foo/tests.rs` |
| `src/lib.rs`, `src/main.rs` | `src/tests.rs` |

The code file ends with `#[cfg(test)] mod tests;`. The tests are still a child module, so
`use super::*` reaches private items. When one file needs several test modules, name each
after what it covers and end the name in `_tests`, as in `error/docs_url_tests.rs`. Shared
helpers go in `test_helpers.rs` or a file whose name ends in `_fixtures`. The checks that
hold only shipped code tell test files by these names. A test-only item that the code
itself uses, such as a stubbed field, stays in the code file.

`cargo xtask check-rules` fails on a test module written inside the file it tests.

## CI

A PR runs the CI workflow (`ci.yaml`) unless it changes only files that cannot fail a job there, such as skills or these pages: the `paths-ignore` list in that workflow has them. Add a path only after checking that no job reads it, or that Lint makes the same check. The Lint workflow (`lint.yml`) runs on every PR and every push to main.

On main, CI and the CLI workflow (`cli-ci.yml`) run every 6 hours, not on every push. Those runs save the caches PRs restore, and always include the Postgres and MySQL itests, which a PR runs only when it changes the stores or has the `itest-sql` label.

To run them sooner, such as after a change to `Cargo.lock`:

```bash
for w in ci.yaml cli-ci.yml; do gh workflow run "$w" --ref main; done
```

Leave Lint out there: it has run on the push, and one started by hand on main has no new code to compare, and cancels a run of the push that is still going. On a branch that has no PR, start it too, since CI does not lint and Lint on main applies the rules for new code only to the newest commit:

```bash
for w in ci.yaml cli-ci.yml lint.yml; do gh workflow run "$w" --ref <branch>; done
```

## Mutation testing

`make mutants` plants small mistakes in the functions changed since `origin/main`,
such as `>` turned into `>=` or a body replaced with `Default::default()`, and runs
the unit tests against each one. It lists the mistakes no test catches. It mutates
only the pure logic that `.cargo/mutants.toml` lists, and only in files git tracks,
so `git add` a new file first. Each run builds a copy of the tree from scratch.

The Mutants workflow does the same on a PR that changes one of those files, and on
every function each Saturday. On a PR, each missed mutant is a warning on its line,
and the job summary lists them all. A missed mutant does not fail the job. A test
that fails on it closes the gap. Some mutants change nothing that matters: leave
those rather than skip them in the code.

New or changed logic should leave no missed mutant that matters. `@claude review`
reads the PR's run and raises each such mutant as a Should-fix finding that names the
test to write, so `@claude fix` can write it. It leaves out the harmless ones and the
old gaps the PR only touched, which the weekly run lists.

A file joins `.cargo/mutants.toml` once its unit tests can reach its logic. Its glob
goes into the workflow's `paths` too.

## Code Quality

```bash
make check              # Run all checks (rules, deps, docs, fmt, clippy, JS lint, tests) - use before committing
make check-rules        # Check the docs/dev rules a machine can verify, on lines added since origin/main and in new files
make deps-check         # Lock file in step, no unused dependencies, sources allowed by deny.toml
make docs-lint          # Spelling, markdownlint on docs/, and links to files and anchors
make fmt-check          # Check formatting
make check-static       # The four above, plus the workflow script tests and the passkey and RN copy checks: every check that runs no tests
make fmt-fix            # Fix formatting
make clippy-check       # Run clippy lints (cargo + WASM)
make clippy-fix         # Fix clippy issues
make wasm-js-lint       # Run ESLint on the JS files under crates/breez-sdk/wasm/js
make wasm-js-test       # JS store tests that need no database, such as leaf selection
make wasm-typecheck     # Type-check the packed npm package on TypeScript 5, 6 and 7, skipLibCheck off (after wasm::all)
```

`deps-check` and `docs-lint` install the tools they run with cargo on first use,
at the versions CI runs (pinned in the `Makefile`). `docs-lint` also needs Node.
