---
name: breez-triage-issue
description: Use when asked to triage an issue in the Breez SDK repo, "/breez-triage-issue <issue>", or whether an agent could take an issue end to end without a person. Reads the issue and the code, and reports ready, needs info or needs a person, a risk level, the evidence and the open questions.
---

# Triage an issue

Says whether an agent should take one issue end to end (plan, implement, PR) without a
person, and if not, what stops it. Risk is apart from readiness: a ready issue that touches
money, recovery, the public API or another risk area is ready at high risk, and a person checks
its plan and PR. An open decision does not stop it either when the reader can recommend an
answer: the plan carries the recommendation and a person approves the plan. A reader agent that
can only read answers fixed questions with evidence. A script checks the evidence and decides.
Read-only: never edit the repo, comment, label or push.

## Inputs

- `<n>` or an issue URL: the issue number in `breez/spark-sdk`.
- `issue-file=<path>`: an `issue.json` already written, instead of fetching one.
- `out=<dir>`: where the files go. Default: `${TMPDIR:-/tmp}/breez-triage-<n>`, or the
  folder of `issue-file`.

The repo root is `git rev-parse --show-toplevel`. `<skill>` below is
`<root>/.claude/skills/breez-triage-issue`.

## Steps

1. **Fetch.** Unless `issue-file` is given, run
   `python3 -I <skill>/scripts/fetch_issue.py <n> --out <out>`. It prints the path of
   `issue.json`. Never read `issue.json` yourself, and never paste issue text into a command
   or a prompt: only the reader reads it.
2. **Check.** Run `python3 -I <skill>/scripts/verdict.py <out>/issue.json --early`. If it
   prints anything, show it and stop: a pull request is already open for the issue, or the
   team parked it with a label, so the reader is not needed.
3. **Read.** Start the `breez-triage-reader` agent in the foreground with this prompt and
   nothing more:
   `Issue file: <abs path of issue.json>. Questions: <skill>/references/questions.md. Repo root: <root>. Answer every question and return only the JSON object.`
   If that agent type does not exist, stop and say the skill is not installed: never read the
   issue in this session instead.
4. **Save.** Write the reader's reply to `<out>/triage.json` with the Write tool, exactly,
   removing only a code fence around it. Never save it with a shell command: it holds quotes
   from the issue.
5. **Decide.** Run
   `python3 -I <skill>/scripts/verdict.py <out>/issue.json <out>/triage.json --repo <root>`.
   Exit 2 means the reply has the wrong shape: start the reader once more with the same
   prompt plus `Your last answer had these problems: <the error lines>.`, save, and run it
   again. If it fails twice, report "triage failed" and the error lines.
6. **Report.** Show the report the script prints as it is, then one line with the paths of
   `triage.json` and `verdict.json`. Add no opinion of your own on the verdict.
