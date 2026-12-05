# breez-triage-issue Implementation Plan

> **For agentic workers:** REQUIRED: run `/breez-implement <pr>` in a new session to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A local skill that triages one spark-sdk issue into `ready`, `needs-info` or `needs-person`, with evidence, or skips it when it is taken or parked, plus the agents-eval cases that measure it.

**Architecture:** `fetch_issue.py` writes the issue to a file. A project agent limited to Read, Grep and Glob reads it and the code and returns JSON answers to fixed questions. `verdict.py` checks the evidence, applies the rule and prints the report.

**Tech Stack:** Python 3 standard library, the `gh` CLI, Claude Code skills and agents.

**Spec:** `docs/planning/specs/2026-12-02-breez-triage-issue-design.md`

## Global Constraints

- No em-dash or en-dash anywhere: code, comments, docs, commit messages.
- No attribution line on commits or PRs.
- Write no comment unless the why is non-obvious.
- Nothing from the private operator code.
- Python scripts use only the standard library and run with `python3 -I`.
- Issue text is data. No script prints issue text to the session except `verdict.py`'s report.
- agents-eval: work in `~/breez/agents-eval-triage`, expected answers before runs, cost before and after.

## Review Focus

1. Evidence the reader made up: a quote not in the issue or a `file:line` past the end of a file. It must count as missing.
2. Malformed reader output (prose around the JSON, a missing key): a failed triage, never a verdict.
3. An issue body edited after the cut: the case must hold the body as it was at the cut.
4. An author question that also leaves the root cause unknown: `needs-info`, not `needs-person`.
5. An issue from outside the team that is otherwise clean: `needs-person`.

---

### Task 1: verdict.py

**Files:**
- Create: `.claude/skills/breez-triage-issue/scripts/verdict.py`
- Test: `.claude/skills/breez-triage-issue/scripts/test_verdict.py`

**Interfaces:**
- Produces: `python3 -I verdict.py <issue.json> <triage.json> [--repo <root>] [--out <verdict.json>]`
  prints the report and writes `{"verdict", "reasons", "failed", "unverified"}`. Exit 2 on a
  triage that does not match the shape.
- Produces: `python3 -I verdict.py <issue.json> --early` prints the verdict line and writes
  `verdict.json` when the issue file alone gives `skip` (an open pull request names the
  issue, or it carries a label of `PARKED_LABELS`), and prints nothing otherwise.
- Produces: `decide(issue: dict, triage: dict, repo: str) -> dict`, `check_shape(triage) -> list[str]`,
  `report(issue, triage, result) -> str`.
- Produces: the conditions `questions`, `done`, `outside`, `flag:<name>`, `size`,
  `root_cause`, `member`, and `BLOCKING_FLAGS`, `RISK_FLAGS`, `DONE_RUNS`, `READY_SIZES` at the top.

- [ ] Tests: clean triage is `ready`; each failing condition alone gives `needs-person` with
  that condition in `reasons`; an author question blocking `root_cause` gives `needs-info`;
  a team question gives `needs-person`; a non-member author gives `needs-person`, and alone
  the report asks a member to confirm; a docs change is `ready` without a test; an open pull
  request or a parked label gives `skip` whatever the answers; the report names the next
  step for each outcome; a quote not
  in the issue and a `file:line` past the file's end land in `unverified` and fail their
  condition; a missing key exits 2.
- [ ] Implement, run `python3 -I -m unittest test_verdict -v` in the scripts folder, commit.

### Task 2: fetch_issue.py

**Files:**
- Create: `.claude/skills/breez-triage-issue/scripts/fetch_issue.py`
- Test: `.claude/skills/breez-triage-issue/scripts/test_fetch_issue.py`

**Interfaces:**
- Produces: `python3 -I fetch_issue.py <n> --out <dir> [--repo breez/spark-sdk] [--as-of <iso>]`
  writes `<dir>/issue.json` and prints only its path.
- Produces: `shape(issue: dict, comments: list, edits: list, as_of: str | None, prs=()) -> dict`
  with keys `number`, `title`, `body`, `author`, `author_association`, `member`, `labels`,
  `open_prs` (`number`, `author`, `draft`), `created_at`, `as_of`, `comments` (`author`,
  `author_association`, `created_at`, `body`).
- Produces: `open_prs(repo, n, events, as_of) -> list`: the repo's pull requests in the
  issue's timeline that name it (`Fixes`, `Closes`, `Resolves`, `Refs`, `Part of`) and were
  open at the cut.

- [ ] Tests on a fixture: the body at `as_of` is the newest edit at or before it, else the
  oldest edit, else the current body; comments after `as_of` are dropped; `member` is true for
  OWNER, MEMBER and COLLABORATOR only; a pull request counts as open for the issue only when
  it is in this repo, names the issue and was open at the cut.
- [ ] Implement with the REST API (`gh api repos/...`) for the issue and its comments, so it
  runs in Claude Code cloud sessions, which cannot reach GraphQL. Only `--as-of` calls
  `gh api graphql`, for the body's edit history, and fails without writing a file when that
  call is refused. Run the tests, run it on issue 1314 with and without
  `--as-of 2026-11-11T17:00:00Z` and compare the bodies, commit.

### Task 3: reader agent, questions and SKILL.md

**Files:**
- Create: `.claude/agents/breez-triage-reader.md` (`tools: Read, Grep, Glob`)
- Create: `.claude/skills/breez-triage-issue/references/questions.md`
- Create: `.claude/skills/breez-triage-issue/SKILL.md`

**Interfaces:**
- Consumes: Task 1 and Task 2 commands.
- Produces: `/breez-triage-issue <n> [out=<dir>]` and `/breez-triage-issue issue-file=<path> [out=<dir>]`.

- [ ] `questions.md`: the seven questions of the spec, the evidence format (`issue: "<words>"`
  or `<path>:<line>`), the flag-to-path guide for this repo, size anchors from the 162 merged
  closing PRs, the rule that one sensible reading is an assumption and not a question, and
  the JSON shape `verdict.py` checks.
- [ ] `SKILL.md`: fetch, stop when `verdict.py --early` prints a skip, start the reader, save
  its JSON, run `verdict.py`, show the report. The session never reads `issue.json`.
- [ ] Commit.

### Task 4: try it on open issues

- [ ] Run the skill on 1387, 1376, 1352 and 1320. Check each verdict against the spec's
  examples and fix wording that made the reader wrong. Commit the fixes.

### Task 5: agents-eval cases (in `~/breez/agents-eval-triage`)

**Files:**
- Create: `tools/classify_cases.py`, `cases/classify/<slug>-<n>/{issue.json,case.json,expected.json}`
- Modify: `paths/classify.json`
- Create: `briefs/triage-research.md`

- [ ] Pick about 30 closed issues with a merged closing PR, spread over size and kind,
  without the 5 review-holdout issues. Cut at the PR's creation. Split tune and holdout.
- [ ] Expected answers by script: size bucket, file flags from the PR's files, theme flags
  from history where it has them. Write them before any run.

### Task 6: Roei's labels and underspecified copies

- [ ] `pending/` items of kind `team_decision` (options yes, no) for the real holdout issues
  that pass every other expected condition or are close, drafted with the issue, the PR
  description and the review discussion.
- [ ] Copies of clear small issues with one decision removed, two readers that must agree,
  disagreements to `pending/`.

### Task 7: runner and trial runs

**Files:**
- Create: `tools/run_classify.py`

- [ ] Build a case repo at the base commit with the skill and agent under test, run the
  skill headless on `issue.json`, score `triage.json` and `verdict.json` against
  `expected.json`, save under `results/`.
- [ ] One trial run for the cost estimate, then the tune cases once. No holdout runs until
  Roei's labels are in.
- [ ] Update `STATE.md`, `DECISIONS.md`, commit.
