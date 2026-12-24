# Agentic workflow

How to let Claude threads carry an issue to a merged pull request while you make the
decisions. It is opt-in and personal: each developer runs it in their own Claude project,
with rule pages of their own.

## What you get

| Helper | What it does | Its rule page |
|---|---|---|
| Issue runner | One thread per issue. Plans with `breez-plan`, waits for your go, builds with `breez-implement`, opens the PR. | `/mnt/project-files/issue-runner/instructions.md` |
| PR shepherd | One thread per pull request. Starts `@claude review`, `@claude fix` and `@claude verify`, reads CI and fixes what the PR broke, merges main in on a conflict, drafts replies to reviewers. | `/mnt/project-files/pr-shepherd/instructions.md` |

The engineering is done by what the repo already has: the `breez-*` skills in
`.claude/skills/` and the review, fix and verify workflows. The threads do the typing and
the waiting between those steps, at any hour.

## Set up

It needs a Claude plan with projects and scheduled tasks, and your GitHub account
connected with write access to this repo.

1. In Claude Code on the web, create a project and attach `breez/spark-sdk`.
2. In a thread of that project, run `/breez-workflow-setup`. It writes the two rule pages
   into the project's shared folder, creates the "PR shepherd" scheduled task and tries it
   once.
3. Paste the lines it prints into the project's instructions.

Nothing is changed in the repo or on GitHub, and nothing is shared with other developers.

## Use

- **An issue.** Say "start issue 1234" in the project chat. A thread asks what only you
  can decide, shows you the plan, and builds it after your go.
- **A pull request.** A PR that a thread opens gets its shepherd by itself. For one you
  opened by hand, say "shepherd PR 1234".
- **Your part.** A thread that needs you says so and waits. Everything else is on its
  checklist, so there is nothing to follow in between.

Start with one pull request you would otherwise babysit, and read what the shepherd does
before you hand it more.

## Five habits

The helpers are the small part. These habits are what makes them pay, and each one is a
few lines in a rule page.

1. **One thread per piece of work.** An issue gets a thread, and every pull request gets a
   shepherd thread of its own. The state lives on GitHub and in the thread, not in your
   head, so a thread can be picked up days later.
2. **Say it once, as a rule.** The rule pages are plain text and they are yours. When a
   thread does something you would not have done, tell it, and ask it to put the rule
   into its page. Every later thread starts with it. The scope rule in both pages is such
   a rule. It is what you say the first time a review finding widens a pull request
   beyond its issue: "Never widen a PR beyond its issue on your own, even when a reviewer
   raises it."
3. **Be asked only what you alone can decide.** Design, the public API, scope, the go on a
   plan and the word to merge are yours, and so is anything said to a teammate: a thread
   drafts it, you approve it. A review finding with a clear fix, a red CI job and a
   conflict with main are not. The shepherd fixes or skips those on its own and tells you
   in one line.
4. **One list of what needs you.** A thread shows as waiting only when its last message
   asks you something. A thread that is not waiting is moving or done, so that list is
   the only thing to check.
5. **Trust comes from checks, not from watching.** Every pull request gets a separate
   review, every fix gets a verify pass by a reader that did not write it, and CI has to
   be green with a cause named for every failure ("flaky" is not one). Nothing merges
   without your word.

The pages start strict. Rules worth adding once you trust what you see, one at a time:

- Issue runner, "When to ask": "When you are confident in the design and the plan, build
  it and open the PR without waiting for my go."
- PR shepherd, "Merging": "A PR that only adds tests, or is a pure refactor with no
  behavior change, may be merged without me once review, fix and verify have passed and
  CI is green."

## Limits

- The review, fix and verify workflows share one Claude account for the whole repo. When
  its usage limit is spent they fail within seconds, and the shepherd tells you instead of
  retrying. Several shepherds starting reviews at once spend it faster.
- A cloud thread cannot run the itests that need the private operator image
  ([regtest.md](regtest.md)). The shepherd works from the CI log and asks you to run a
  test locally when the log does not settle it.
- A thread starts when you name an issue or a pull request, or when another thread hands
  one off. A GitHub event (an assignment, a new PR) starts nothing.
- The private operator's code stays out of plans, commits and comments, as everywhere
  else in this repo.
- Each thread spends your own Claude plan's usage.
