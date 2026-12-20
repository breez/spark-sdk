# Start

Run these steps before `SKILL.md`. Stop at the first one that fails.

1. The argument is a plan path, as `breez-plan` leaves it, or a PR number or
   URL.
   - A plan path: the file is under `.breez-plan/plans/`, which git ignores.
     That file is the plan. There is no PR. `headRefName` is the current
     branch.
   - A PR: read it with
     `gh pr view <pr> --json number,headRefName,headRefOid,files`. The current
     branch is `headRefName`, and `headRefOid` is an ancestor of `HEAD` (local
     commits may be ahead after a resume). The PR adds exactly one file under
     `docs/planning/plans/`. That file is the plan. This is an older plan,
     from before `.breez-plan/`.
2. Check two things. The plan's `**Spec:**` line names the spec.
   `git status --porcelain` is empty, unless step 4 finds a `progress.md`.
   If one fails, stop and say which.
3. Never switch branches. The current branch is where the work goes.
4. Run `scripts/sdd-workspace <plan>` to get the workspace.
   - If it has `progress.md` and the tree is dirty, a crash left partial
     edits. Show `git status --short`. Ask the developer whether to keep or
     discard them. Then resume as `references/resuming.md` says.
   - If it has no `progress.md` and the tree is dirty, stop.
   - If it has no `progress.md` and `HEAD` has commits after the newest commit
     that changed the plan or spec (for a plan path: commits not on
     `origin/main`), stop. Ask the developer how to go on.
5. This checkout is the isolated workspace. `using-git-worktrees.md` creates no
   other branch. Its baseline test run covers only the crates in the plan's
   file map, with `-- --skip postgres --skip mysql`.
6. Commit messages carry no `Co-Authored-By` or other attribution line.
7. A task that changes the Rust CLI (`crates/breez-sdk/cli/`) or the public API
   ports the change to every language CLI under
   `crates/breez-sdk/bindings/examples/cli/langs/` in the same task.
   `python3 crates/breez-sdk/bindings/examples/cli/sync-prompts/generate.py <lang> --prompt-only`
   prints the sync job's prompt for a language: port only this change with its
   Steps 1 to 4b, and skip the rest (the findings file, the no-commit rule, other
   drift).
   Run `make -C crates/breez-sdk/bindings/examples/cli check-<lang>` for each
   language whose toolchain is installed and leave the others to CI. Swift needs
   macOS. For Flutter run only `dart format` as its guide's Step 8 says: the
   analyzer needs bindings that only `just codegen` in `packages/flutter`
   generates. Put this rule in every implementer, reviewer and fixer dispatch
   as a global constraint.
8. Then continue with `SKILL.md`.
