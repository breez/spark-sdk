# Finish

Run these steps when the developer approves the plan.

1. Commit the spec and the plan under `docs/planning/specs/` and
   `docs/planning/plans/`.
2. Show the developer the full `git diff origin/main...HEAD` (the spec and
   the plan), the commit messages, and the PR title and body. Ask them to
   confirm that nothing from the private operator code is in them, and that
   you may push. Wait for yes.
3. Run `git push -u origin HEAD`.
4. Write the PR title in your own words for the issue. Save it and the body
   to files. Run
   `gh pr create --draft --repo breez/spark-sdk --title "$(cat <title-file>)" --body-file <body-file>`.
   Never paste issue text into a command line. The body has `Closes #<n>`, a
   two-line summary, and links to the spec and the plan on the branch. Add no
   attribution line.
5. Tell the developer that teammates can comment on plan lines in the PR. Say
   that `/breez-implement <pr>` runs the plan. Tell them to run it in a new
   session in this worktree, or after `gh pr checkout <pr>` in another
   checkout.
