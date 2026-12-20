# Upstream

This skill is a copy of superpowers 7.0.2.

- Repository: `https://github.com/obra/superpowers.git`
- Commit: `22f0b463e7a5e579904dd6211a520321035526f7`
- License: MIT, in `LICENSE`.

## Mapping

These upstream files are copied to this folder. To move to a newer
superpowers, copy them again and re-apply the changes below.

- `skills/brainstorming/SKILL.md` to `SKILL.md`
- `skills/brainstorming/builder-check-prompt.md` and `visual-companion.md` to
  the same names here
- `skills/brainstorming/scripts/` (frame-template.html, helper.js, server.cjs,
  start-server.sh, stop-server.sh) to `scripts/`
- `skills/writing-plans/SKILL.md` to `writing-plans.md`
- `skills/systematic-debugging/` (SKILL.md, condition-based-waiting-example.ts,
  condition-based-waiting.md, defense-in-depth.md, find-polluter.sh,
  root-cause-tracing.md) to `systematic-debugging/`
- `skills/using-git-worktrees/SKILL.md` to `using-git-worktrees.md`
- `LICENSE` to `LICENSE`

`using-git-worktrees.md` is byte-identical to the copy in `breez-implement`.

## Changes to the copied text

Edits for the Breez workflow:

- `SKILL.md` front matter: `name` is `breez-plan`, and `description` is the
  Breez one.
- `SKILL.md`: a new paragraph after the first one, `Start with breez/start.md
  in this skill's folder.`
- `SKILL.md` step 4 of "First: What Do You Actually Know?": `Invoke the
  superpowers:writing-plans skill.` becomes `Read writing-plans.md in this
  skill's folder and follow it.`
- `SKILL.md` HARD-GATE: `invoke superpowers:writing-plans and no other skill.`
  becomes an instruction to read `writing-plans.md` and invoke no other skill,
  to read it again after any compaction, and to read `breez/finish.md` once
  the plan is approved.
- `writing-plans.md` Context: the `superpowers:using-git-worktrees` skill
  becomes `using-git-worktrees.md` in this skill's folder.
- `writing-plans.md` plan header: the line for agentic workers tells them to
  run `/breez-implement <plan path>` in a new session.
- `writing-plans.md` Global Constraints description in the header template: a
  last sentence points at `breez/global-constraints.md`.
- `writing-plans.md` "Execution Handoff": the whole section is replaced. The
  plan is reviewed, then `breez/finish.md` runs.
- `SKILL.md` "Where it goes" and `writing-plans.md` "Save plans to": specs
  go to `.breez-plan/specs/` and plans to `.breez-plan/plans/`, both
  git-ignored and never committed.

Replaced punctuation:

- Every em-dash and en-dash in the upstream text is replaced with a colon,
  a period, a comma or parentheses. No word is added, except a conjunction
  after a comma or `to` in a range. There are 61 replacements:
  `visual-companion.md` 38, `writing-plans.md` 9, `using-git-worktrees.md` 5,
  `scripts/server.cjs` 5, `scripts/start-server.sh` 2, `scripts/helper.js` 2.

## Breez additions

- `breez/start.md`
- `breez/finish.md`
- `breez/global-constraints.md`
- `UPSTREAM.md`

## Show the changes

- Full diff: `diff -ru <upstream checkout>/skills/brainstorming .claude/skills/breez-plan`
- Worktrees: `diff -u <upstream checkout>/skills/using-git-worktrees/SKILL.md .claude/skills/breez-plan/using-git-worktrees.md`
- Debugging: `diff -ru <upstream checkout>/skills/systematic-debugging .claude/skills/breez-plan/systematic-debugging`
- Plan diff: `diff -u <upstream checkout>/skills/writing-plans/SKILL.md .claude/skills/breez-plan/writing-plans.md`

The diff itself is not committed. Its removed lines would carry the upstream
dashes that `CLAUDE.md` forbids.
