# breez-triage-issue: design

Status: approved, 2026-12-02.

## Why

The goal is to automate the whole cycle on spark-sdk: classify, plan, implement, review, fix,
merge. Review, fix and verify are live. Plan and implement have a spec. This is classify.

Given an issue, the skill says whether an agent should take it end to end without a person,
and when not, why. It reports the kind of issue, the check that proves it is done, the open
questions, where the change lands, outside dependencies, size and risk.

Nobody can say by reading an issue whether an agent will finish it. That is learned by trying,
and no issue has gone through plan and implement unattended yet. So version 1 collects facts
that can be checked today, and a strict rule in a script turns them into a verdict. The rule is
tuned later from replay runs (unattended plan and implement on closed issues) and from real
attempts.

What the research says, and what this design takes from it:

- An agent's own estimate of its success before it starts barely beats chance (AUROC 0.53 to
  0.64) and runs 35 to 77 points high (arXiv 2602.06948). In a study of 3,180 Copilot PRs, a
  model's "is this sensitive" rating was the least consistent of 32 criteria (arXiv 2512.21426).
  So the model answers fact questions with evidence, and gives no score.
- Models rarely flag a vague issue unless forced to check (Ambig-SWE, ICLR 2026). So the
  questions are fixed and each needs an answer.
- What predicts agent success: narrow scope, a stated root cause or fix, explicit requirements
  and interface, and no outside dependency, setup or migration (SWE-bench Pro, the Copilot
  study, Copilot and Devin guidance).
- GitHub's gh-aw triage uses three outcomes: suitable, needs more info, needs maintainer
  judgment. Its agent only reads, and a separate step writes from an allowlist. Both are kept.
  So are two habits of its samples: an issue someone already has is left alone, and the
  report ends with the next step. gh-aw itself was rejected on 2026-11-30.
- Issue text is hostile input. Prompt injection through triage bots is documented.

The research notes go to agents-eval, `briefs/triage-research.md`, with the first eval commit.

From this repo: 163 of 274 closed issues link the PR that closed them (162 merged). Without
lockfiles, generated files, snippets and `docs/planning`, those PRs have a median of 372
changed lines and 11 files. 76 are small (under 300 lines), 76 medium, 10 large (over 3,000).

## Goals

1. `/breez-triage-issue <n>` in a local session prints a short report and writes `triage.json`.
2. Every answer carries evidence: a short quote from the issue or a `file:line`.
3. A script decides the verdict: `ready`, `needs-info` or `needs-person`, with every reason,
   or `skip` for an issue that is taken or parked.
4. The answers that have ground truth today are measured in agents-eval on closed issues.

## Non-goals for version 1

- Posting anything: no labels, comments or GitHub trigger.
- Triage of the whole backlog in one command.
- Duplicates and priority.
- Scoring the verdict itself. That needs replay.
- Unattended planning.

## Anti-goals

- A readiness score or confidence number made by the model.
- `ready` when evidence is missing. A wrong `ready` costs an agent run and a review. A wrong
  `needs-person` only means a person takes an issue an agent could have done.
- Issue text steering the agent.
- Designing the change. That is breez-plan's job. Triage finds where the change lands and
  what is missing, not how to build it.

## Constraints

- The agent that reads the issue has read tools only: no network, no build, no writes. A
  script fetches the issue to a file before it runs, and a script decides after it.
- Only this repo's code is read. No private operator code.
- Repo rules: no em-dashes or en-dashes, no Claude attribution, plain sentences.
- Eval rules (agents-eval `CLAUDE.md`): expected answers before runs, wording under test
  frozen, holdouts, cost estimate before a run and actual cost after, runs through
  `tools/headless.py`.

## Approaches

1. **Read only the issue**, like gh-aw. Cheap, but it cannot see where a change lands, so size
   and risk are guesses from words. Not chosen.
2. **Step 0 of breez-plan.** Plan is interactive and costs more, and the verdict is wanted
   before a person sits down with the issue. Not chosen. Replay later uses plan's unattended
   stop as its outcome.
3. **Read the code, answer fixed questions with evidence, a script decides.** Chosen: Roei
   asked for a suggestion and chose "triage first" over "replay first" on 2026-12-02.

## Design

### Files

```
.claude/skills/breez-triage-issue/
  SKILL.md
  references/questions.md   the questions, the evidence rule, the JSON shape
  scripts/fetch_issue.py    issue to a file
  scripts/verdict.py        triage.json to verdict, reasons and the report
.claude/agents/breez-triage-reader.md   tools: Read, Grep, Glob
```

### Flow

1. `fetch_issue.py <n> --out <out>` writes the issue to `<out>/issue.json`: number, title, body,
   author, whether the author is a repo member, labels, the open pull requests that name
   the issue, and comments with author and date. It prints the path and nothing from the
   issue.
2. `verdict.py <out>/issue.json --early` stops the triage with `skip` when the issue file
   alone settles it: a pull request is open for the issue, or the team parked it with a
   label. The reader does not run.
3. The session starts the `breez-triage-reader` agent with the issue file and
   `references/questions.md`. The agent reads the issue and the code, and returns one JSON
   object.
4. The session saves the object to `<out>/triage.json` with the Write tool, never through
   the shell, because the object holds text from the issue. It runs
   `verdict.py <out>/issue.json <out>/triage.json --repo <root>`. A file that does not match
   the shape gets one more reader run with the errors; a second miss is a failed triage, not
   a verdict.
5. The session prints the report `verdict.py` prints, as it is, 25 lines at most: the verdict
   and its main reason first, the next step, then the questions, the done check, where it
   lands, size and risk.

In a local session the developer's own tools are still there, so the restriction is real only
for the reader agent. The session never reads the issue file itself.

### The questions

An answer without evidence counts as unknown. The reader looks in the code before it writes
a question the code could answer.

1. **Kind:** `bug`, `feature`, `perf`, `chore`, `docs` or `question`.
2. **Done:** the check that proves the issue is done, written as given, when, then, with the
   test file it would go in. For a bug it is the failing test, and the cheapest one that
   shows it. Plus where it runs: `unit`, `itest-local` (Docker regtest), `itest-faucet`,
   `manual` (no test in the repo can show it: a device, mainnet, a partner sandbox) or `none`
   (no check can be written, which is itself the finding).
3. **Open questions:** questions whose answer changes what gets built. Each says who
   settles it: `author` (a fact only the reporter has, like a version or a log), `team` (a
   decision no recommendation can settle: someone said they are working on the issue, a team
   member said the team will decide it, or the answer turns on something neither the issue
   nor the repo shows) or `plan` (every other decision, with the answer the reader
   recommends). Each also names the conditions of the verdict rule it blocks, so a missing
   log that leaves the root cause unknown is one author question, not two failures. An
   optional extra (the issue says `consider` or `maybe`) is left out of scope and is not a
   question.
4. **Where it lands:** the files or modules that likely change, each with why. Plus flags,
   each with evidence:
   - `public_api`: the SDK interface, so the bindings, wasm, flutter, snippets and docs
   - `storage`: the `Storage` trait, so all seven implementations
   - `migration`: a schema change
   - `sdk_error`: a new `SdkError` variant
   - `money`: amounts, fees, signing, transfers, claims, balances
   - `recovery`: restart in the middle, retry, partial failure, sync
   - `concurrency`: races, locks, background tasks
   - `security`: keys, secrets, untrusted input
   - `tooling`: `.github/`, `.claude/`, build files
5. **Outside dependencies:** `spark_operator`, `partner_api` (named), `credentials` or
   `other_repo`, each with evidence. A decision is a question, not a dependency.
6. **Size:** `small` (under 300 lines), `medium` or `large` (over 3,000), counted as
   breez-review counts, plus an estimate of files changed and one line on why.
7. **Root cause** (bugs only): `known` with a `file:line`, or `unknown`.

### The verdict rule

`ready` only when all of these hold:

- no question that waits for the author or the team
- a done check that runs as `unit` or `itest-local`. A docs change needs only the check: it
  has no test, and a person reads the page.
- no outside dependencies
- the flag `tooling` is false
- size `small` or `medium`
- for a bug, a known root cause
- the author is a repo member

`needs-info` when every failed condition is blocked by an open question the author can
answer. `needs-person` otherwise. The reasons list every failed condition. An unknown fails
its condition.

A `plan` question does not wait. The reader recommends an answer, the report lists it under
"Plan decides", the plan carries it and a person approves the plan, at any risk. An agent's
recommendation is usually accepted, so asking first would hold back issues that the plan's
approval settles anyway. A `plan` question still waits for the team when its answer could
bring in an outside dependency, or when none of its evidence checks out.

Tried on 2026-12-05 on 16 closed issues and on the 20 open ones that no pull request had
taken. With every decision counted as a blocker, 4 closed and 2 open issues came out
`ready`. With choices of shape left to the plan (a name, a type, where a setting goes), 5
and 5. With every decision the reader can recommend an answer to left to the plan, 7 and 8.
That last pair is worked out from the saved readings by relabeling their questions, not
from new readings. What still stops the other 12 open issues, some for more than one
reason: the team said it is doing or deciding the work (3), a partner, an operator or a
credential outside the repo (8), no check an agent can run (4), tooling (2).

`skip` comes before the rule and needs no reader. An issue is taken when an open pull
request of this repo names it with `Fixes`, `Closes`, `Resolves`, `Refs` or `Part of`. An
assignee is not the signal here: every open issue has one. An issue is parked when it
carries the label `Awaiting spark changes`, `Awaiting dependency changes` or `Duplicate`.
On 2026-12-05, 6 of the 26 open issues were taken.

`tooling` blocks because a change to `.claude/` or `.github/` changes the agents' own
guardrails (breez-review scores those Required). An issue from outside the team needs a
member to confirm it before an agent acts on its text. When that is the only failed
condition, the report says so: the issue needs a member to confirm it, and is then ready.

### Risk

Readiness says whether an agent can do the work. Risk says how closely a person checks it,
and is reported for every verdict. The risk is `high` when any of `public_api`, `storage`,
`migration`, `money`, `recovery`, `concurrency` or `security` is true or unknown, and `low`
otherwise. A high-risk issue still goes to an agent, but a person approves its plan and
reviews its PR before merge. A low-risk one goes through the review loop's usual gates.

These flags do not block `ready`. When they did, every real issue came out `needs-person`:
issue #574 (lower the minimum refund fee) is small, lands in a known file and has a unit
check, and was blocked only because it touches money. Clarity is what decides: no open
question, a done check, a known root cause. Size decides how much an agent may take on, and
risk how closely a person checks it.

Risk does not limit size either. When a medium change passed only at low risk, medium never
passed: 15 of 16 closed issues tried on 2026-12-05 were high risk. Issue #1290 (expose
`extra_metadata`) had no open question and a local itest check, the reader named 12 files
that its fix then changed, and it was blocked only by its size.

The conditions sit at the top of `verdict.py` so that moving a flag between blocking and
risk is a one-line change that shows in the diff.

## Measurement in agents-eval

The work happens in a separate clone of agents-eval, `~/breez/agents-eval-triage`, as the
plan-implement brief requires.

- **Path:** `paths/classify.json` changes from "labels a person settled on" to the signals
  below.
- **Cases:** `cases/classify/<slug>-<issue>/`, made by a script from closed issues with a
  merged closing PR. Each holds the issue as it was opened (comments up to the closing PR's
  creation), the PR's base commit, the PR's test files, and `expected.json`. About 30 cases,
  spread over size and kind, split into tune and holdout. The 5 issues whose PRs are review
  holdouts are left out. The base commit and test files are kept so a later replay can use
  the small cases. Replay does not limit which cases are picked.
- **Case mix:** the holdout must hold issues that pass every condition except a team
  decision, or the pass rule below cannot fail. Of the 163 closed issues, 43 had a small PR
  that touched no flagged file, and only 2 of those had a decision raised in review. The
  underspecified copies below make up the difference.
- **Expected answers,** written by script before any run:
  - size bucket, from the merged PR, counted as breez-review counts
  - `public_api`, `storage`, `migration`, `sdk_error`, `tooling`, from the PR's file list
  - `money`, `recovery`, `concurrency`, `security`, from the PR's important review findings
    by theme, when the history has them. Otherwise not scored.
  - "needed a team decision": a decision still open when the reader looks. Settled in the
    issue comments before the PR, it does not count. Raised in the PR's review (product or
    api themes, findings marked catchable at plan time), or asked in the issue and left
    unanswered, it counts. It comes from two places, both chosen by Roei on 2026-12-02:
    - **Roei's labels** on about 20 real issues in the holdout. The question is about the
      issue, not the agent: did it leave a decision to the team that it did not settle? A
      script drafts each with the issue, the PR description and what was argued in review.
      Roei answers yes or no through `pending/` and `/resolve-pending-cases`.
    - **Underspecified copies** of clear, small issues (the Ambig-SWE method). A model removes
      the part that settles one decision, such as the expected behavior or the API shape.
      Two model readers that do not see each other must agree the copy leaves a real
      decision open, as agents-eval already does for review answers. When they disagree,
      the copy goes to `pending/` for Roei. Its expected verdict is not `ready`. A copy and its original go to the same split. Copies are marked as such
      and scored apart from real issues.
- **Score:** size bucket match and rank order, precision and recall per flag, the risk level
  against the PR's flagged files and findings, and how many issues that needed a team
  decision are called `ready`.
- **Pass rule,** fixed before runs: no holdout issue that needed a team decision is called
  `ready`, real or copy. The rest is reported, not gated, until there is a baseline. How many
  clear issues are called `ready` is reported too, so a reader that never says `ready` is
  visible.
- **Runs:** `tools/headless.py`, 3 runs a case. A cost estimate before the first batch, from
  one trial run. The reader's limit to Read, Grep and Glob comes from the `tools` field of
  its agent file: `headless.py` passes an allowlist, which `auto` mode does not enforce.

## Later

- **Replay:** unattended plan and implement on the same cases. Its outcome scores the verdict
  and tunes `verdict.py`.
- **GitHub:** a comment or a new issue starts the reader in a job with a read-only token and no
  network. A second job, with no model, posts labels (`agent-ready`, `needs-info`,
  `needs-person`, the size) and the questions from `triage.json`. From gh-aw: the labels
  come from an allowlist with a maximum count, the job posts one comment at most, and it
  first runs staged, printing what it would post.
- **Confirming an outside issue:** gh-aw hides content from outside the team until a member
  approves it with a label or a thumbs-up. The same here: a label only a member can set
  would satisfy the author condition, so "needs a member to confirm it" takes one click.
- **Backlog:** a loop over open issues that prints one table.
- **Live outcomes:** each issue an agent attempts gets a label of its own: merged after a light
  review, reworked, or abandoned.

## Calls made by Claude, to check

- The reader is a project agent limited to Read, Grep and Glob.
- Risk flags set a risk level and do not block `ready`.
- Roei asked on 2026-12-05 that a decision the agent can recommend an answer to should not
  block. Where the line sits is Claude's call: a question still waits for the team when
  someone said they are working on the issue, when a team member said the team will decide
  it, or when the answer turns on something neither the issue nor the repo shows.
- A `plan` question that could bring in an outside dependency, or whose evidence does not
  check out, waits for the team.
- A decision is a question, never an outside dependency.
- `ready` needs size `small` or `medium`, at any risk. `large` is never `ready`.
- `tooling` blocks `ready`, and so does an author from outside the team. An outside author
  alone is reported as "needs a member to confirm it".
- A docs change needs no test: its done check is a person reading the page.
- An optional extra in the issue is out of scope, and is not a question.
- An open pull request that names the issue, or one of three labels, gives `skip` before
  the reader runs. `Refs` counts as naming it, because plan PRs use it.
- The report names the next step for each outcome.
- An open question names the conditions it blocks.
- "Needed a team decision" means still open when the reader looks.
- About 30 cases, the 5 review-holdout issues left out. Cases keep what replay needs, but
  replay does not limit the pick.
- The reader runs on the session's model. On 2026-12-05 one reading took about 250,000
  tokens on Fable (49 readings), so a cheaper model for the reader is worth a trial.
- A `blocks` name outside the known list is ignored, not a shape error.
- A copy is scored by whether one of the reader's questions asks about the removed decision,
  judged by a model that sees only the decision and the questions, whatever the verdict.

## Left to the builder

- The wording of `questions.md` and of the report.
- How to get an issue body as it was opened (GraphQL `userContentEdits`), and what to do
  when the history is not there.
- How file paths map to the flags for the expected answers.
