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
4. For a plan path, check that `git diff --stat <base>` lists nothing under
   `.breez-plan/`. The spec and the plan never leave this machine. If either
   is in the diff, stop and tell the developer.
5. Run `git push -u origin HEAD:<headRefName>`. If the push is rejected, stop
   and tell the developer. Never force-push and never rebase.
6. With a PR, add the rulings to its description under
   `## Decisions made while implementing`. Keep the rest of the body.
   Use `gh pr edit <pr> --body-file <file>`.
   Without one, open a PR only if the developer asked for one. Then write the
   title in your own words and save it and the body to files. The body has
   `Closes #<n>` when the branch name starts with the issue number, a
   two-line summary, and the rulings under
   `## Decisions made while implementing`. It never links to the spec or the
   plan. Add no attribution line. Run
   `gh pr create --draft --repo breez/spark-sdk --title "$(cat <title-file>)" --body-file <body-file>`.
   Otherwise give the developer the branch name and the rulings.
7. Delete the workspace with `rm -rf <workspace>`, only after the push and any
   PR step both succeeded.
8. Never mark a PR ready and never merge. If there is a PR, leave it in draft
   and tell the developer the next step is `@claude review` on it.
