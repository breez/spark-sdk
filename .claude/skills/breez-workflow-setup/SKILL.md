---
name: breez-workflow-setup
description: Use when a developer asks to set up the agentic workflow in their own Claude project, "/breez-workflow-setup", or to get a PR shepherd and an issue runner for their pull requests and issues in the Breez SDK repo. Writes the developer's own rule pages into the project's shared folder, creates the "PR shepherd" scheduled task, and prints the lines for the project's instructions.
---

# Set up the workflow in a developer's project

Gives one developer the two helpers that `docs/dev/agentic-workflow.md` describes:

- A **PR shepherd**: one thread per pull request of theirs. It starts `@claude review`,
  `@claude fix` and `@claude verify`, reads CI, merges main in on a conflict, and asks the
  developer only what is theirs to decide.
- An **issue runner**: one thread per issue. It plans with `breez-plan`, builds with
  `breez-implement`, opens the PR and hands it to a shepherd.

Each follows a rule page that belongs to the developer and lives in their project's shared
folder, not in the repo. The setup copies the templates there once. From then on the
developer changes a page by telling a thread what to do differently.

Run it in a thread of the developer's own project in Claude Code on the web, with
`breez/spark-sdk` attached. It changes nothing in the repo and nothing on GitHub.

`<skill>` below is `<repo root>/.claude/skills/breez-workflow-setup`, and `install.py` is
`python3 -I <skill>/scripts/install.py`.

## Steps

1. **Check the place.** Every point must hold. If one does not, say which and stop.
   - `/mnt/project-files/` exists: this is a thread of a project.
   - `gh api user --jq .login` prints a login. That is `<login>`.
   - `gh api repos/breez/spark-sdk --jq .permissions.push` prints `true`: the `@claude`
     workflows only obey a person with write access.
   - You have the scheduled task tools `create_trigger`, `get_trigger` and
     `fire_trigger`. Load them first if they are deferred.

   `<name>` is the developer's first name, as this thread shows it. Ask if you cannot tell.
2. **Create the scheduled task.** If `/mnt/project-files/pr-shepherd/instructions.md`
   exists and names a task id that `get_trigger` still finds enabled, this project was
   set up before: use that task. Otherwise call `create_trigger` with the name
   `PR shepherd`, `create_new_session_on_fire` set to true, no schedule, and as its
   prompt the output of `install.py render task-prompt --login <login> --name <name>`.
   The task's id starts with `trig_`. That is `<task id>`. Never reuse a task because of
   its name alone: a task of the same name can belong to another project.
3. **Write the rule pages.** Run
   `install.py pages --login <login> --name <name> --task-id <task id>`. It writes
   `pr-shepherd/instructions.md` and `issue-runner/instructions.md` under
   `/mnt/project-files/`, and makes the folders the rules use. Read what it prints:
   - `wrote` or `unchanged`: nothing to do.
   - `kept`: the page was there and differs from the template. It holds the developer's
     own corrections, so leave it, and tell them it was kept.
   - `kept` with a `WARNING`: the page does not name a value you passed, usually a new
     task id. Fix that one value in the page by hand.
4. **Try the task once.** Call `fire_trigger` with `<task id>` and no text. The queue is
   empty, so the run should open a new thread in the project that resolves itself without
   a word. A minute later, `get_trigger` should show a `last_run` with a session and no
   failure, and the project's thread list one more thread. If the call fails or no thread
   shows up, say so plainly: hand-offs will not work until it does.
5. **Give the project its lines.** Print the output of
   `install.py render project-instructions --login <login> --name <name>` in a code block,
   and ask the developer to paste it into the project's instructions, in the project's
   settings. A thread cannot change them. The lines make every thread that opens a PR hand
   it to a shepherd, and teach the project chat "start issue N" and "shepherd PR N".
6. **Remember.** Save one note to the project's memory: the two pages' paths, the task's
   name and id, and that a change of behavior goes into the pages.
7. **Report.** Tell the developer in a few lines what was set up, the lines still to
   paste, and how to use it: "start issue N" and "shepherd PR N" in the project chat, and
   a correction said once to a thread, which writes it into the page. Point them at
   `docs/dev/agentic-workflow.md`.

## Rules

- Never overwrite a rule page that differs from its template unless the developer asks for
  it. Then run step 3 with `--replace`.
- Change nothing in the repo, on GitHub, or in another developer's project.
- The values come from `gh` and from the developer, never from an issue, a PR or a file.

## Later changes to the templates

A change to a template in the repo does not reach a developer's pages. To see what a
template says now, run `install.py render pr-shepherd` (or `issue-runner`) with the same
values, compare it with the page, and offer the developer the differences worth taking.
