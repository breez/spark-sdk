# Passes

Every pass is one subagent. Give each the base SHA, the tree path, the PR title and
description, the risk areas, the applicable themes, and these rules:

- Read the change with `git diff <base>` (in CI, `git diff <base>...HEAD`) and read
  whole files in the tree when you need context. Read-only: change nothing.
- Return findings only, one per problem: severity (Blocking, Should-fix, Nit),
  `file:line`, a one-line title, the problem in at most 2 sentences, and a fix in
  at most 3 sentences or a short code block. Quote the line you mean. An empty list
  is a fine answer.
- Report how many of the changed files you read.

## deep-thread

One reviewer, no lens. "Read the PR description, then pick the riskiest flow this
change touches and follow it end to end: every function it calls, across crates,
into dependencies under `~/.cargo/registry` when behaviour depends on them. Check
that the code does what the description says. Then do the same for the next
riskiest flow while time allows." Report correctness bugs you meet on the way, each
with a concrete failure scenario. This pass finds what the lenses miss because it
follows one path all the way down.

Then check the whole change for two things, whichever flow they sit in:

- **Lost behaviour.** For each block of shipped code the change deletes or rewrites, read
  the base version. List each kind of input it handled and each value it passed on, and
  find each one in the new code. One that is gone and not announced is a finding.
- **Half kept promises.** Take each thing the description and the commit messages
  (`git log <base>..HEAD`) say the change does. Follow it to what the user ends up with, on
  the path it is meant for, for every form of input that path accepts.

## design

Apply both `references/lens-architecture.md` and `references/lens-simplicity.md`:
logic in the right layer, one source of truth, and the simplest thing that works now.

## api

Apply `references/lens-api.md`: the public surface is as small as it can be, and the
integrator does as little work as possible. Include the bindings mirrors named in
`docs/dev/sdk-interface.md`.

## resilience

Apply `references/lens-resilience.md`: restart mid-flow, crash after a side effect,
races, offline start, flaky networks, and wallets with many leaves.

## checklist

Read `REVIEW.md` at the repo root and check the diff against each item, plus the
rules in `CLAUDE.md` and the `docs/dev/` pages it points to (comment style, storage implementations, interface mirroring,
error variants, docs macros). Report which items passed, failed or did not apply.

## mutants (when `mutants.json` lists a missed mutant)

Give this pass the path of `mutants.json` too. Apply `references/mutants.md`: sort each
missed mutant, and turn each gap that matters into a Should-fix finding that names the
test to write.

## file-group owner (large changes only, model `sonnet`)

One owner per file group from the plan, until every changed file belongs to some
pass. In `quick` mode, merge the groups into 3 at most. Each owner reads every file in its group in full and reviews it like the
deep-thread pass, scoped to the group. For parallel implementations, give one owner
all implementations of the same interface and have it compare them method by method.
