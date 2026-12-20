# Finish

Run these steps when the developer approves the plan.

1. Check that `git status --porcelain` lists neither the spec nor the plan.
   `.breez-plan/` is git-ignored, so neither is ever committed or pushed.
2. Show the developer the paths of the spec and the plan and the branch name.
3. Never commit, push or open a PR in this skill.
4. Say that `/breez-implement <plan path>` runs the plan. Tell them to run it
   in a new session in this worktree, since the plan exists only here.
