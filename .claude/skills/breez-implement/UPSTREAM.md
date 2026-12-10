# Upstream

This skill is a copy of superpowers 7.0.2.

- Repository: `https://github.com/obra/superpowers.git`
- Commit: `22f0b463e7a5e579904dd6211a520321035526f7`
- License: MIT, in `LICENSE`.

## Mapping

These upstream files are copied to this folder. To move to a newer
superpowers, copy them again and re-apply the changes below.

- `skills/subagent-driven-development/SKILL.md` to `SKILL.md`
- `skills/subagent-driven-development/implementer-prompt.md`,
  `task-reviewer-prompt.md` and `re-review-prompt.md` to the same names here
- `skills/subagent-driven-development/references/` (batching, cannot-verify,
  final-review, fix-loop, handling-reports, preflight, resuming) to
  `references/`
- `skills/subagent-driven-development/scripts/` (review-package, sdd-repo,
  sdd-workspace, task-brief) to `scripts/`
- `skills/requesting-code-review/code-reviewer.md` to `code-reviewer.md`
- `skills/using-git-worktrees/SKILL.md` to `using-git-worktrees.md`
- `LICENSE` to `LICENSE`

## Changes to the copied text

Edits for the Breez workflow:

- `SKILL.md` front matter: `name` is `breez-implement`, and `description` is
  the Breez one.
- `SKILL.md`: a new paragraph after the first one, `Start with breez/start.md
  in this skill's folder.`
- `SKILL.md` process graph: every `Use superpowers:finishing-a-development-branch`
  becomes `Read breez/finish.md`.
- `SKILL.md` process graph: every `Final review clean: delete this plan's
  workspace` becomes `Final review clean`.
- `SKILL.md` Setup: `superpowers:using-git-worktrees` becomes
  `` `using-git-worktrees.md` ``.
- `references/*.md`: `Part of superpowers:subagent-driven-development.` becomes
  `Part of breez-implement.`
- `references/final-review.md`: the link to `code-reviewer.md` points to
  `../code-reviewer.md`.
- `references/final-review.md`: the closing paragraph and the line
  `Use superpowers:finishing-a-development-branch.` become one paragraph that
  reads `breez/finish.md` after the final review.
- `references/final-review.md`: `finishing-a-development-branch presents the
  options` becomes `` `breez/finish.md` shows the results ``.
- `references/final-review.md`: after `not one fixer per finding.`, a new
  sentence says the fix brief names the plan's test commands, and no `make`
  target or unfiltered `cargo xtask wasm-test`.
- `implementer-prompt.md`: `run the full suite once before committing`
  becomes `run the test commands your task names once before committing`,
  followed by a sentence that rules out `make` targets and unfiltered
  `cargo xtask wasm-test` runs, except the language CLI check that
  `breez/start.md` rule 7 names.
- `references/final-review.md`: the same exception for the `make` target
  ban in the fix brief.

Replaced punctuation and formats:

- Every em-dash and en-dash in the upstream text is replaced with a colon,
  a period, a comma or parentheses. No word is added.
- `SKILL.md` ruling format is
  `Ruling: <what you decided>. Why: <why>. Cost if wrong: <what it costs if wrong>.`
- `SKILL.md` ledger identity line is `# SDD ledger (plan: <plan file path>)`.
- `references/fix-loop.md` parked line is
  `Task <N>: parked: <finding>. Ruling: <what you decided>. Why: <why the code stands>. Cost if wrong: <what it costs if wrong>.`
- `references/fix-loop.md` load-bearing ruling line is
  `Task <N>: <finding>. Ruling: <what you decided>. Why: <why>. Cost if wrong: <what it costs if wrong>.`
  The finding moved before `Ruling:`, and "and" is dropped.
- `references/fix-loop.md` fix round line is `<Y> open: <finding one-liners>`.
- The prompt templates read `[MODEL (REQUIRED):` and `(REQUIRED):`, where
  upstream had a dash before `REQUIRED`.

## Breez additions

- `breez/start.md`
- `breez/finish.md`
- `UPSTREAM.md`

## Show the changes

- Full diff: `diff -ru <upstream checkout>/skills/subagent-driven-development .claude/skills/breez-implement`
- Code reviewer: `diff -u <upstream checkout>/skills/requesting-code-review/code-reviewer.md .claude/skills/breez-implement/code-reviewer.md`
- Worktrees: `diff -u <upstream checkout>/skills/using-git-worktrees/SKILL.md .claude/skills/breez-implement/using-git-worktrees.md`

The diff itself is not committed. Its removed lines would carry the upstream
dashes that `CLAUDE.md` forbids.
