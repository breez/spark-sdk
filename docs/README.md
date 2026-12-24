# Docs index

The repository's knowledge lives here. `CLAUDE.md` at the root is the short map
that points into these pages.

## Developing the SDK (`dev/`)

| Page | What it covers |
|---|---|
| [architecture.md](dev/architecture.md) | Crates, key traits, data flow, workspace and MSRV settings |
| [build-and-test.md](dev/build-and-test.md) | System dependencies, build, test and code quality commands |
| [storage.md](dev/storage.md) | The `Storage` implementations, the shared test suite, `brz_` naming |
| [sdk-interface.md](dev/sdk-interface.md) | Changing the public interface, adding `SdkError` variants, `derive_from` types, secrets in `Debug` |
| [guide-docs.md](dev/guide-docs.md) | Identifier macros in the guide, snippet line length |
| [generated-code-and-clis.md](dev/generated-code-and-clis.md) | Generated files, the language CLIs |
| [regtest.md](dev/regtest.md) | The private itest operator, the local regtest environment |
| [comment-style.md](dev/comment-style.md) | Comments, doc-comments, commit messages and PR text |
| [integrator-quickstart.md](dev/integrator-quickstart.md) | Using the SDK from an app |
| [agentic-workflow.md](dev/agentic-workflow.md) | Running issues and pull requests through Claude threads: the issue runner, the PR shepherd and their rule pages |

[`DEVELOPMENT.md`](../DEVELOPMENT.md), [`CONTRIBUTING.md`](../CONTRIBUTING.md) and
[`REVIEW.md`](../REVIEW.md) at the root are the human-facing guides.

## Planning (`planning/`)

`planning/` holds specs and plans from before `breez-plan` kept them local.
`breez-plan` now writes them to the git-ignored `.breez-plan/specs/` and
`.breez-plan/plans/`, named `YYYY-MM-DD-<topic>`, and `breez-implement` runs
the plan from there. Neither is committed or pushed.

## The public guide (`breez-sdk/`)

The mdbook published for integrators, with compiled snippets in every binding
language under `breez-sdk/snippets/`.
