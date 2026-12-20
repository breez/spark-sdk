# Finish

Run these steps in order when the final review is clean. `<base>` is
`git merge-base origin/main HEAD`.

1. For every crate the branch changed since `<base>`, run two commands. The
   crate is the package of the nearest `Cargo.toml` above each changed file.
   - `cargo fmt --check -p <crate>`
   - `cargo test -p <crate> -- --skip postgres --skip mysql`
   Then run `cargo xtask clippy --base <base> --no-feature-passes`,
   `cargo xtask check-rules --base <base>` and `make deps-check docs-lint`
   once for the branch.
2. Show the developer these results, the "Rulings I made" list,
   `git diff --stat <base>`, and the commit messages since `<base>`.
3. Ask the developer to confirm two things. Nothing from the private operator
   code is in the diff, the commits or the rulings. You may push. Wait for yes.
4. Run `git push -u origin HEAD:<headRefName>`. If the push is rejected, stop
   and tell the developer. Never force-push and never rebase.
5. With a PR, add the rulings to its description under
   `## Decisions made while implementing`. Keep the rest of the body.
   Use `gh pr edit <pr> --body-file <file>`.
   Without one, write the title in your own words and save it and the body to
   files. The body has `Closes #<n>` when the branch name starts with the
   issue number, a two-line summary, links to the spec and the plan on the
   branch, and the rulings under `## Decisions made while implementing`. Add
   no attribution line. Run
   `gh pr create --draft --repo breez/spark-sdk --title "$(cat <title-file>)" --body-file <body-file>`.
6. Delete the workspace with `rm -rf <workspace>`, only after the push and the
   PR step both succeeded.
7. Leave the PR in draft. Never mark it ready and never merge. Tell the
   developer the next step is `@claude review` on the PR.
