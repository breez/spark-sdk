# Finish

Run these steps in order when the final review is clean. `<base>` is
`git merge-base origin/main HEAD`.

1. For every crate the branch changed since `<base>`, run three commands. The
   crate is the package of the nearest `Cargo.toml` above each changed file.
   - `cargo fmt --check -p <crate>`
   - `cargo clippy -p <crate> --all-targets -- -D warnings`
   - `cargo test -p <crate> -- --skip postgres --skip mysql`
   Then run `cargo xtask check-rules --base <base>` and `make deps-check docs-lint`
   once for the branch.
2. Show the developer these results, the "Rulings I made" list,
   `git diff --stat <base>`, and the commit messages since `<base>`.
3. Ask the developer to confirm two things. Nothing from the private operator
   code is in the diff, the commits or the rulings. You may push. Wait for yes.
4. Run `git push origin HEAD:<headRefName>`. If the push is rejected, stop
   and tell the developer. Never force-push and never rebase.
5. Add the rulings to the PR description under
   `## Decisions made while implementing`. Keep the rest of the body.
   Use `gh pr edit <pr> --body-file <file>`.
6. Delete the workspace with `rm -rf <workspace>`, only after the push and the
   PR edit both succeeded.
7. Leave the PR in draft. Never mark it ready and never merge. Tell the
   developer the next step is `@claude review` on the PR.
