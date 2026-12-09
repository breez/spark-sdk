# Design: the PR that changes the Rust CLI or the API updates the language CLIs

No issue: Roei asked for it in a planning conversation.
Size: a small change, in CI, the rule checker, the docs and the agent skills.

## Intent

Feature PRs may not touch the language CLIs under
`crates/breez-sdk/bindings/examples/cli/langs/`: the CLI sync workflow
(`sync-cli.yml`) ports Rust CLI changes there after the merge, and check-rules
fails any other PR that edits them. So a PR that changes the Rust CLI or the
public API fails the CLI jobs with nothing it is allowed to fix. PR #1408 is the
current example: its API change stops the Go, Kotlin, Swift, C# and Flutter
CLIs compiling. Main then stays red until the sync PR merges, and the sync PR
counts failures already on main as pre-existing, so nothing makes sure they get
fixed.

Roei wants each PR to own its whole change, the language CLIs included, with CI
checking them on that PR. In practice the author's agent, through
`/breez-implement`, does the porting. CI also stops spending runners on the CLI
jobs for PRs that cannot affect them.

## Goals

- A PR that changes the Rust CLI or the public SDK API ports the change to every
  language CLI in the same PR, and the CLI jobs pass on it.
- The CLI jobs run only on PRs that can affect them, and on every push to main.
- The implement, plan and review skills follow the new rule, so an agent ports
  the language CLIs as part of the task that needs it.

## Non-goals

- Removing the sync workflow. It stays for now: after a merge it ports any drift
  the PR missed and opens a PR only when it finds some.
- Path-filtering other CI jobs (Flutter, WASM binding tests, Rust CLI binding
  tests).
- Porting features that are missing from a language CLI today.

## Anti-goals

- CI never pushes commits to a PR's branch.
- No skip, warning or label that lets a PR merge with a language CLI that does
  not build or fails its scenarios.

## Approaches

How the CLI jobs run only when needed:

1. **Their own workflow with a path filter (picked).** `cli-ci.yml` becomes a
   top-level workflow with a `paths` filter on `pull_request`. A PR outside the
   filter starts no CLI job and uses no runner.
2. **A gate job inside CI.** A small job reads the PR's files and the CLI job
   needs it. Same filter, but all ten CLI jobs wait for the gate to finish
   first, which costs minutes when runners are queued.
3. **Each job checks and exits early.** The simplest change, but every skipped
   job still waits for a runner, three of them on macOS.

Roei picked 1.

Who ports a Rust CLI or API change: the PR's author (in practice their agent).
The alternatives, a CI agent that pushes ports to the PR on every such push or
when someone adds a label, were dropped: Roei does not want CI changing his
branch.

## Design

**CI.** `cli-ci.yml` turns from a `workflow_call` into a top-level workflow
named `CLI`, run on `pull_request` with a `paths` filter, on `push` to main
without one, and on `workflow_dispatch`. It gets its own concurrency group
(cancel in progress per PR or ref), and `ci.yaml` drops its `cli` job. The
filter holds what the language CLIs build from or run with:

- `crates/breez-sdk/**`: the public API (core, common, bindings), the Rust CLI,
  the scenarios and the language CLIs. No other workspace crate exposes a type
  to the bindings.
- `packages/**`
- `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `Makefile`
- `.github/workflows/cli-ci.yml` and the actions it uses
  (`.github/actions/setup-build/**`, `.github/actions/lnurl-image-cache/**`)

Of the 71 PRs merged in the month before this design, 27 touch that set. The
matrix itself stays as it is, scenario runs on Swift and Kotlin included.

**check-rules.** The language CLI rule goes: `LANGUAGE_CLIS`,
`language_cli_changes` and their tests in `crates/xtask/src/rules.rs`, the
`--allow-language-clis` flag in `crates/xtask/src/main.rs`, and the lint job
logic in `ci.yaml` that reads the `cli-langs` label and the sync branch name.
The `cli-langs` label is deleted from the repository after the merge.

**Docs.** The CLI policy in `docs/dev/generated-code-and-clis.md` says: the
Rust CLI is the source of truth; a PR that changes it or the public API ports
the change to every language CLI and keeps the CLI and Flutter jobs green; each
language's conventions are in `sync-prompts/langs/<lang>.toml`; the sync
workflow still runs after a merge and opens a PR only for drift.
`crates/breez-sdk/bindings/examples/cli/README.md` and the sync contract in
`crates/breez-sdk/cli/tests/scenarios/README.md` say the same.

**Skills.**

- `breez-implement/breez/start.md`, rule 7: a task that changes the Rust CLI or
  the public API ports the change to every language CLI in the same task,
  following `sync-prompts/`. It runs `make check-<lang>` for each language whose
  toolchain it has, and leaves the rest (Swift needs macOS) to CI.
- `breez-plan/breez/global-constraints.md`: the task that changes the Rust CLI
  or the public API lists the language CLI files it ports to.
- `breez-review/references/plan.md`: a language CLI the change leaves behind, or
  one that no longer builds, is a finding.

## Left to the builder

- The wording of the docs and the skill text.
- Confirming that the sync workflow's merge gate still waits for the CLI checks
  once they come from their own workflow.
