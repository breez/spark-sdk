# Report

## Human review needed

Score the change from 0 to 5 and map it to a level. Start at 0.

| Add | When |
|---|---|
| +1 | It moves money or touches keys, signing, deposits, claims, fees, or calls to operators or the SSP |
| +1 | It changes the public SDK API, bindings, a storage schema or a migration |
| +1 | It is large (over 1,000 changed lines outside lockfiles and generated code), or some changed files were not read |
| +1 | A Blocking finding remains, or a Should-fix finding sits on a money path |
| -1 | Only docs, tests, CI, comments, or a mechanical change (rename, dependency bump with no API change) |

Clamp to 0 to 5. The score is advisory: it guides how much review a change gets, and it does not replace the repo's approval rules.

| Score | Level | Means |
|---|---|---|
| 4 to 5 | Required | A careful review by someone who knows the area |
| 2 to 3 | Recommended | A normal review, focused on the listed areas |
| 0 to 1 | Optional | A quick skim |

Always name what a human should check: the design and API choices in the change.
Tools rarely judge those well.

## Format

Write the report in this order. Keep it short: the overview is 120 words at most,
each finding block 90 words at most, each one-line item 25 words at most.

```
## Review: <PR title>

**Human review (advisory): <Level> (<score>/5).** <One sentence on why.> Check: <the design or API choices and risk areas a human should look at>.

**Is it needed?** <Only when the plan found the change is for a case nothing can produce: one sentence that asks, names the case and says where you looked.>

**In plain words:** <1 to 2 sentences.>
**How it works:** <3 to 5 one-line bullets.>
**Risk areas:** <2 to 5 one-line bullets.>

<sequence diagram, medium and large changes only>

**Missed mutants:** <Only when `mutants.json` exists: one line.>

**Blocking: N · Should-fix: N**

| # | Severity | Finding | Where |
|---|---|---|---|
| 1 | Blocking | <title> | `file:line` |

### 1. <Severity>: <title>
- **Where:** `file:line`
- **Issue:** <...>
- **Why:** <...>
- **Fix:** <...>

**More Should-fix:** one line each: the title, `file:line`, the fix.
```

- Give a full block to every Blocking finding and to the top 5 Should-fix findings.
  The remaining Should-fix findings go under "More Should-fix", one line each. They
  are still in the table.
- With no findings, say so in one line after the counts.
- The missed mutants line counts what the run missed and what became of each, such as
  "4 in the changed functions: 1 raised below, 2 harmless, 1 missed before this PR."
  Say so when the run stopped early. When there was nothing to read, say why and link
  the run. Leave the line out when the run missed none.

## How to write a finding

The reader is a teammate who knows the SDK and has not opened this file. Write it the way
you would explain it to them in person. The passes return short technical findings: the
merge, which reads the code behind them, puts them in this form. A finding is 90 words at
most, wherever it is written, and has four parts:

1. **Title**, 12 words at most: what goes wrong, in everyday words.
2. **Issue**, one sentence of 25 words at most: what the code does wrong, by its real names.
3. **Why**, 1 to 3 short sentences, 50 words at most: what goes wrong for the app or the
   user, and an example of when. Start with what goes wrong, not with what the code
   should do.
4. **Fix**, 1 or 2 sentences or a short code block, exact enough for the fix stage to
   apply without a person. When the edit is in another file, name the file and line. With no fix to propose, say why in
   one sentence, such as the choice the author has to make.

Names of functions, types, fields and files appear only in the issue and the fix. Every
term is one that is in the code, the docs or the PR description. Describe anything else
in words: "a payment the server has not confirmed yet", not "an orphan payment".

> **Should-fix: A payment can look pending for days after it was paid**
>
> **Issue:** `sync_payments` asks only for payments newer than the last sync.
>
> **Why:** a payment that completes while the app is closed keeps showing as pending, so
> the user may pay again. For example: they pay an invoice, close the app a second later,
> and the payment completes after that.
>
> **Fix:** also ask for payments stored as `Pending`, and add a test that completes one
> between two syncs.

## CI output

In CI, write two files at the repo root instead of the format above.

`findings.json`: every finding tied to specific lines, as a JSON array:

```json
[{"severity": "Should-fix", "title": "<one line>", "path": "crates/x/src/y.rs",
  "line": 120, "start_line": 112, "body": "**Issue:** <...>\n\n**Why:** <...>\n\n**Fix:** <...>"},
 {"severity": "Should-fix", "title": "<one line>", "path": "regtest/local/README.md",
  "line": 47, "anchor_path": "crates/x/src/models.rs", "anchor_line": 88, "body": "<...>"}]
```

- `path` is repo-relative. `line` is a line in the PR head version of the file, the
  last line of the range. `start_line` is optional, for a range of up to 15 lines.
- Point at the line that has the problem, in the changed code when there is one. Read
  the file to confirm the number; do not copy a number you have not checked.
- A finding in a file the PR does not change (a doc, example or caller the change
  broke) also names its anchor: `"anchor_path"` and `"anchor_line"`, the changed line
  that causes it, such as the new field the example lacks. The finding is posted there,
  so the fix stage sees it. Without an anchor it has no thread, and only a person can
  act on it. Read the diff to confirm the anchor line is one the PR adds or changes.
- A problem the PR did not introduce or make worse is not a finding: the merge step
  drops it when the base fails the same way, unless the PR says it fixes that case.
  Leave it out of `findings.json` and `review.md`.
- `"duplicate_of": <id>` marks a finding that repeats the comment with that `id` in
  `existing-comments.json`. Keep the finding in the list: the script checks the mark and
  lists it as already raised. Leave it out of the counts and the table in `review.md`.
- Only a finding about the change as a whole, with no line or group of lines to point
  at, stays out of this file.

`review.md`: the human review line, the "Is it needed?" line when it applies, the overview, risk areas and diagram, the missed
mutants line when it applies, the counts line, a table of every finding (severity, title, `file:line`), and under
`### General findings` the findings that are not tied to lines, in full.
