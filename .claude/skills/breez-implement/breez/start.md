# Start

Run these steps before `SKILL.md`. Stop at the first one that fails.

1. The argument is a PR number or URL. Read it with
   `gh pr view <pr> --json number,headRefName,headRefOid,files`.
2. Check three things. The current branch is `headRefName`. `headRefOid` is an
   ancestor of `HEAD` (local commits may be ahead after a resume).
   `git status --porcelain` is empty, unless step 4 finds a `progress.md`.
   If one fails, stop and say which.
3. The PR adds exactly one file under `docs/planning/plans/`. That file is
   the plan. Its `**Spec:**` line names the spec. Otherwise stop.
4. Run `scripts/sdd-workspace <plan>` to get the workspace.
   - If it has `progress.md` and the tree is dirty, a crash left partial
     edits. Show `git status --short`. Ask the developer whether to keep or
     discard them. Then resume as `references/resuming.md` says.
   - If it has no `progress.md` and the tree is dirty, stop.
   - If it has no `progress.md` and `HEAD` has commits after the newest commit
     that changed the plan or spec, stop. Ask the developer how to go on.
5. This checkout is the isolated workspace. `using-git-worktrees.md` creates no
   other branch. Its baseline test run covers only the crates in the plan's
   file map, with `-- --skip postgres --skip mysql`.
6. Commit messages carry no `Co-Authored-By` or other attribution line.
7. Never change files under `crates/breez-sdk/bindings/examples/cli/langs/`,
   the language CLIs, even when a task or the plan's Global Constraints ask
   for it, or when a public API change stops them compiling and the CLI matrix
   or Flutter CI jobs fail. The CLI sync workflow (`sync-cli.yml`) ports Rust
   CLI changes there and opens its own PR. Skip that part of the task and add
   it to "Rulings I made" as left to the CLI sync workflow. Put this rule in
   every implementer, reviewer and fixer dispatch as a global constraint.
   Reviewers do not ask for language CLI updates or count a skipped one, or a
   language CLI that no longer builds, as missing work. The Rust CLI under
   `crates/breez-sdk/cli/` may change as the plan says.
8. Then continue with `SKILL.md`.
