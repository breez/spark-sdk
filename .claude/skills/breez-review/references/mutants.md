# Missed mutants

The Mutants workflow plants small mistakes in the functions a PR changes, such as `>`
turned into `>=` or a body replaced with a default value, and runs the unit tests
against each. A mistake no test catches is a missed mutant. The team's rule: new or
changed logic leaves no missed mutant that matters, and no skip attribute goes in the
code. This pass raises the ones that matter, so the fix stage writes the tests.

## The input

`mutants.json`, as the skill's Inputs say:

- `state`: `done` when every mutant was tested; `stopped` when the run ended early, so
  `missed` may leave some out; `unavailable` when there is nothing to read, and
  `reason` says why.
- `run`: the run's link. `missed`: the `file`, `line` and `mutant` (the mistake) of each.

The run tested the PR merged into its base. When the base changed the same file, a
line can be off: find the code by the function and operator the mutant names.

## Sort each missed mutant

Read the mutated code at HEAD, what the change did to it, and the tests that reach it.

1. **A gap that matters: raise it.** The change adds or changes the logic the mutant
   breaks, and a wrong result there matters: a boundary, a fee or amount, signing or
   keys, or what gets selected, accepted or rejected. A mutant that replaces a whole
   function counts when the change altered what the function returns.
2. **Harmless: leave it out.** No caller could tell the difference: `>` and `>=` where
   the two sides are never equal, a check that only decides whether to log, a `Debug`
   or `Display` used only in logs, error text, a capacity hint, a delay that only
   changes timing.
3. **An old gap: leave it out.** The change touched the line or the function without
   changing what the mutant breaks: it moved, renamed or reformatted it, or changed
   another line of the function. The weekly run lists these.

Raise a mutant only when you can name an input that shows the mistake and the result a
test would expect. Otherwise say in one line why it is harmless or old.

## Write the finding

One Should-fix finding per test to write: mutants one test catches together, such as
three replacements of the same `>`, are one finding. Never Blocking: the code may be
right, and the test is what is missing. Never propose a skip attribute such as
`#[mutants::skip]`. Tie it to the mutated line at HEAD, or for a mutant that replaces a
whole function, to the line the change altered in it.

Follow "How to write a finding" in `references/report.md`:

- **Title:** what a mistake there would let through, such as "No test checks an output
  that funds exactly the lowest fee".
- **Issue:** the mutant by its real names: "No test fails when `<` becomes `<=` in
  `ladder_fees` (a missed mutant)."
- **Why:** what would go wrong for the user if the code had that mistake, and when.
- **Fix:** the test to add: its file and module, the input, and what it asserts. It
  must fail with the mutant in place.

Also return one line per missed mutant: raised, harmless or old, and why in 15 words
at most. The report counts them.
