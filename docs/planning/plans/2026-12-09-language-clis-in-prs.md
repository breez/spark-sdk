# Language CLIs in the PR That Changes Them Implementation Plan

> **For agentic workers:** REQUIRED: run `/breez-implement <pr>` in a new session to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A PR that changes the Rust CLI or the public API ports the change to every language CLI itself, CI checks the language CLIs on that PR, and the CLI jobs run only on PRs that can affect them.

**Architecture:** `cli-ci.yml` becomes a top-level workflow with a `paths` filter on `pull_request`, and `ci.yaml` stops calling it. check-rules loses its language CLI rule and flag, and the lint job stops reading the `cli-langs` label. The CLI policy doc, the CLI and scenario READMEs and the implement, plan and review skills state the new rule. The sync workflow is unchanged.

**Tech Stack:** GitHub Actions YAML, Python `unittest` workflow tests, Rust (xtask), Markdown.

**Spec:** `docs/planning/specs/2026-12-09-language-clis-in-prs-design.md`

## Global Constraints

- Write no em-dash or en-dash anywhere: code, comments, docs, commit messages, PR text (`docs/dev/comment-style.md`, rule 0).
- Follow the comment style: write no comment unless the why is non-obvious (`docs/dev/comment-style.md`).
- Add no attribution line to commits or PRs: no `Co-Authored-By`, no "Generated with".
- List every file a task changes in its `**Files:**` block.
- Every `Run:` line names one package or one test module. No `make` target.
- Never edit the plan or the spec once implement starts, not even to tick a checkbox.
- No task changes a language CLI under `crates/breez-sdk/bindings/examples/cli/langs/` or `sync-cli.yml`.
- CI never pushes to a PR's branch, and nothing lets a PR merge with a language CLI that does not build (spec anti-goals).

## Review Focus

1. The CLI sync PR changes only files under `langs/`: it must still start the CLI jobs. Pinned by `test_pull_requests_run_it_only_when_a_cli_input_changes` in Task 1 (`crates/breez-sdk/**` covers `langs/`).
2. The check names change from `CLI / <lang>` to `<lang>` once the jobs leave `ci.yaml`: the sync workflow's merge gate must still wait for them, so its `IGNORED_CHECKS` must not match a language name. Pinned by `test_the_sync_gate_still_waits_for_it` in Task 1.
3. A push to main must run every CLI job whatever it changed, so main keeps the full signal. Pinned by `test_every_push_to_main_runs_it` in Task 1.
4. A PR that edits a language CLI must pass check-rules with no label and no flag. Checked by the verification step in Task 2.
5. No doc or skill may still tell an agent to leave the language CLIs alone or to use `cli-langs`. Checked by the grep in Task 3.

---

### Task 1: The CLI jobs run in their own workflow, only when needed

**Files:**
- Modify: `.github/workflows/cli-ci.yml` (top of file: `name`, `on`, a new `concurrency`)
- Modify: `.github/workflows/ci.yaml` (delete the `cli` job)
- Test: `.github/scripts/tests/test_workflows.py` (new class `CliRunsOnItsOwn`)

**Interfaces:**
- Produces: the workflow `CLI`, job id `check`, job `name: ${{ matrix.lang }}`, so checks show as `CLI / <lang>` in the PR list and as `<lang>` to `gh pr checks`.

- [ ] **Step 1: Write the failing tests**

`CliRunsOnItsOwn` loads `cli-ci.yml` and `ci.yaml` with `yaml.safe_load` into `self.cli` and `self.ci` (read `on` as `wf.get("on") or wf[True]`, as `ReviewAsAStage` does), adds `re` to the file's imports, and asserts:

```python
PATHS = [
    "crates/breez-sdk/**", "packages/**", "Cargo.toml", "Cargo.lock",
    "rust-toolchain.toml", "Makefile", ".github/workflows/cli-ci.yml",
    ".github/actions/setup-build/**", ".github/actions/lnurl-image-cache/**",
]

def test_pull_requests_run_it_only_when_a_cli_input_changes(self):
    self.assertEqual(self.on["pull_request"], {"paths": PATHS})
    self.assertNotIn("workflow_call", self.on)

def test_every_push_to_main_runs_it(self):
    self.assertEqual(self.on["push"], {"branches": ["main"]})

def test_it_runs_by_hand(self):
    self.assertIn("workflow_dispatch", self.on)

def test_ci_no_longer_calls_it(self):
    self.assertNotIn("cli", self.ci["jobs"])
    self.assertFalse([j for j in self.ci["jobs"].values() if "cli-ci.yml" in j.get("uses", "")])

def test_the_sync_gate_still_waits_for_it(self):
    ignored = step("sync-cli.yml", "create-pr", "Auto-merge when CI passes")["env"]["IGNORED_CHECKS"]
    for lang in (e["lang"] for e in self.cli["jobs"]["check"]["strategy"]["matrix"]["include"]):
        self.assertIsNone(re.match(ignored, lang))
```

- [ ] **Step 2: Run them to verify they fail**

Run: `python3 -m unittest discover -s .github/scripts/tests -k CliRunsOnItsOwn -v`
Expected: FAIL on the `pull_request`, `push`, `workflow_dispatch` and `ci` assertions; `test_the_sync_gate_still_waits_for_it` passes already.

- [ ] **Step 3: Make `cli-ci.yml` a top-level workflow**

Name it `CLI`. Replace `on: workflow_call:` with `pull_request` (the `paths` above, in that order), `push` (`branches: [main]`) and `workflow_dispatch`. Add `concurrency: { group: ${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}, cancel-in-progress: true }`, as in `ci.yaml`. Leave the jobs as they are. Delete the `cli` job from `ci.yaml`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `python3 -m unittest discover -s .github/scripts/tests -v`
Expected: PASS, the whole workflow suite.

- [ ] **Step 5: Commit**

```bash
git add .github/workflows/cli-ci.yml .github/workflows/ci.yaml .github/scripts/tests/test_workflows.py
git commit -m "Run the CLI jobs in their own workflow, only on PRs that can affect them"
```

### Task 2: check-rules accepts language CLI edits

**Files:**
- Modify: `crates/xtask/src/rules.rs` (delete `LANGUAGE_CLIS`, `language_cli_changes`, the `allow_language_clis` parameter and its `if` block in `check_rules_cmd`, and the tests `language_cli_changes_fail` and `rust_cli_changes_pass`)
- Modify: `crates/xtask/src/main.rs` (delete the `allow_language_clis` arg of `CheckRules` and pass two arguments to `check_rules_cmd`)
- Modify: `.github/workflows/ci.yaml` (the "Repository rules" step: delete the `cli-langs` and sync-branch `jq` block, its comment and the `else` branch; `args` is `--base HEAD^1` plus `--pr-text` on a PR)

**Interfaces:**
- Produces: `pub fn check_rules_cmd(base: &str, pr_text: Option<&Path>) -> Result<()>`

- [ ] **Step 1: Remove the rule, the flag and the lint logic as listed above**

`listed` and `LISTED` stay: the dash rule uses them.

- [ ] **Step 2: Run the xtask tests**

Run: `cargo test -p xtask`
Expected: PASS, with no test named `language_cli_changes_fail` or `rust_cli_changes_pass`.

- [ ] **Step 3: Verify a language CLI edit passes**

Append a line to `crates/breez-sdk/bindings/examples/cli/langs/python/README.md`, run `cargo xtask check-rules`, then `git checkout` that file.
Expected: `check-rules: all rules hold`. `cargo xtask check-rules --allow-language-clis` fails as an unknown argument.

- [ ] **Step 4: Commit**

```bash
git add crates/xtask/src/rules.rs crates/xtask/src/main.rs .github/workflows/ci.yaml
git commit -m "Let check-rules accept language CLI edits"
```

### Task 3: The docs and skills say the PR ports its own CLI change

**Files:**
- Modify: `docs/dev/generated-code-and-clis.md` (the whole "CLI Modification Policy" section)
- Modify: `crates/breez-sdk/bindings/examples/cli/README.md` (the "Source of Truth" and "Sync Prompts" sections)
- Modify: `crates/breez-sdk/cli/tests/scenarios/README.md` (the first and third bullets of "The sync contract")
- Modify: `.claude/skills/breez-implement/breez/start.md` (rule 7)
- Modify: `.claude/skills/breez-plan/breez/global-constraints.md` (the Rust CLI bullet)
- Modify: `.claude/skills/breez-review/references/plan.md` (the language CLI sentence in the harness check)

- [ ] **Step 1: Rewrite the CLI policy**

The section says, in this order: the Rust CLI is the source of truth; a PR that changes it or the public API ports the change to every language CLI under `langs/` in the same PR and keeps the CLI and Flutter jobs green; `python3 crates/breez-sdk/bindings/examples/cli/sync-prompts/generate.py <lang> --prompt-only` prints a language's porting guide (its conventions and file map); the CLI jobs run on PRs that touch `crates/breez-sdk/`, `packages/`, the Cargo files or the `Makefile`, and on every push to main; the sync workflow still runs after a merge that changes the Rust CLI and opens a PR only for drift the PR missed. Nothing about `cli-langs` or `--allow-language-clis` remains.

- [ ] **Step 2: Match the READMEs**

CLI README: ports happen in the PR that changes the Rust CLI; the sync workflow is the safety net after the merge; the sync prompts double as the porting guide. Scenarios README: changing behavior means changing the Rust CLI, every language CLI and the scenario in the same PR; a port runner failure means the port regressed: fix the port, not the scenario.

- [ ] **Step 3: Flip the skills**

- implement rule 7: a task that changes the Rust CLI or the public API ports the change to every language CLI in the same task, following that language's guide from `generate.py <lang> --prompt-only`. It runs `make -C crates/breez-sdk/bindings/examples/cli check-<lang>` for each language whose toolchain is installed and leaves the others (Swift needs macOS) to CI. Put this rule in every implementer, reviewer and fixer dispatch as a global constraint.
- plan constraints: the task that changes the Rust CLI or the public API lists the language CLI files it ports to in its `**Files:**` block.
- review reference: a language CLI the change leaves behind, or one that no longer builds, is a finding.

- [ ] **Step 4: Verify nothing still points the old way**

Run: `git grep -n -E "cli-langs|allow-language-clis|no task changes a language CLI|Never change files under .crates/breez-sdk/bindings/examples/cli/langs" -- . ':!docs/planning'`
Expected: no output.
Run: `cargo xtask check-rules`
Expected: `check-rules: all rules hold`.

- [ ] **Step 5: Commit**

```bash
git add docs/dev/generated-code-and-clis.md crates/breez-sdk/bindings/examples/cli/README.md crates/breez-sdk/cli/tests/scenarios/README.md .claude/skills/breez-implement/breez/start.md .claude/skills/breez-plan/breez/global-constraints.md .claude/skills/breez-review/references/plan.md
git commit -m "Say the PR that changes the Rust CLI or the API ports it to the language CLIs"
```

## After the merge

A maintainer deletes the `cli-langs` label from the repository.
