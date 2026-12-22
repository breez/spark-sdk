#!/usr/bin/env python3
"""Write the outcome of cargo-mutants runs as Markdown, for a job summary.

Reads outcomes.json in each `mutants.out` directory given, one per shard. A directory
without one is a run that tested no mutant.

--for-review instead writes what breez-review reads: the mutants that the Mutants
workflow's run on a PR head missed, as JSON. It finds the run with the gh CLI, so it
works the same locally and in GitHub Actions.
"""
import argparse
import json
import os
import re
import subprocess
import tempfile
import time
from collections import Counter

KINDS = {"CaughtMutant": "caught", "MissedMutant": "missed", "Timeout": "timeout",
         "Unviable": "unviable"}
COLUMNS = (("missed", "Missed"), ("caught", "Caught"), ("timeout", "Timed out"),
           ("unviable", "Unviable"))
# Past this many, the list of missed mutants starts folded.
FOLD = 20
# The Mutants workflow's PR job and the logs it uploads.
WORKFLOW, JOB, ARTIFACT = "mutants.yml", "Changed functions", "mutants-changed"
# Run statuses that end on their own.
RUNNING = {"queued", "in_progress", "requested", "pending"}
POLL_SECONDS = 60


def mutants(dirs):
    """(kind, file, line, description) of every mutant tested in `dirs`. The kind is
    "baseline" for an unmutated tree whose tests failed, which tests no mutant."""
    found = []
    for d in dirs:
        path = os.path.join(d, "outcomes.json")
        if not os.path.exists(path):
            continue
        with open(path, encoding="utf-8") as f:
            outcomes = json.load(f)["outcomes"]
        for o in outcomes:
            if o["scenario"] == "Baseline":
                if o["summary"] != "Success":
                    found.append(("baseline", "", 0, ""))
                continue
            m = o["scenario"]["Mutant"]
            # The name starts with `file:line:column: `.
            description = m["name"].split(": ", 1)[1]
            found.append((KINDS.get(o["summary"], "other"), m["file"],
                          m["span"]["start"]["line"], description))
    return sorted(found, key=lambda x: (x[1], x[2], x[3]))


def plural(n, word):
    return f"{n} {word}" + ("" if n == 1 else "s")


def code(text):
    """`text` as inline code. Mutant names hold `<` and `>`, which Markdown reads as HTML."""
    return "`" + text.replace("`", "'") + "`"


def report(found, link=None, stopped=False):
    """`stopped`: a run ended before testing every mutant, so `found` may hold only some."""
    failed = sum(1 for kind, *_ in found if kind == "baseline")
    found = [m for m in found if m[0] != "baseline"]
    if not found:
        if failed:
            return "The tests fail without any mutant, so no mutant was tested. The job log says why.\n"
        if stopped:
            return "cargo-mutants stopped before it tested any mutant. The job log says why.\n"
        return "No mutant to test: no function in the files `.cargo/mutants.toml` lists has changed.\n"
    out = []
    if failed:
        out += [f"The tests fail without any mutant in {plural(failed, 'shard')}, "
                "so their mutants are left out. The job log says why.", ""]
    if stopped:
        out += ["A run stopped before testing every mutant, so these counts leave some out. "
                "The job log says why.", ""]
    total = Counter(kind for kind, *_ in found)
    files = {}
    for kind, file, *_ in found:
        files.setdefault(file, Counter())[kind] += 1
    counts = ", ".join(f"{total[k]} {name.lower()}" for k, name in COLUMNS if total[k])
    out += [f"{plural(len(found), 'mutant')} in {plural(len(files), 'file')}: {counts}.", ""]
    out.append("| File | " + " | ".join(name for _, name in COLUMNS) + " |")
    out.append("|---|" + "---:|" * len(COLUMNS))
    for file, c in sorted(files.items(), key=lambda x: (-x[1]["missed"], x[0])):
        out.append(f"| {code(file)} | " + " | ".join(str(c[k]) for k, _ in COLUMNS) + " |")
    missed = [(file, line, d) for kind, file, line, d in found if kind == "missed"]
    if missed:
        out += ["", "<details open>" if len(missed) <= FOLD else "<details>",
                f"<summary>Missed: no test fails with these changes ({len(missed)})</summary>", ""]
        for file, line, d in missed:
            where = f"{file}:{line}"
            where = f"[{code(where)}]({link}/{file}#L{line})" if link else code(where)
            out.append(f"- {where} {code(d)}")
        out += ["", "</details>"]
    return "\n".join(out) + "\n"


def gh(*args):
    return subprocess.run(["gh", *args], check=True, capture_output=True, text=True).stdout


def latest_run(repo, head):
    """The newest Mutants run on the PR head `head`, or None."""
    runs = json.loads(gh("api", f"repos/{repo}/actions/workflows/{WORKFLOW}/runs"
                                f"?head_sha={head}&event=pull_request&per_page=1"))
    return (runs["workflow_runs"] or [None])[0]


def for_review(repo, head, wait_minutes, sleep=time.sleep, clock=time.monotonic):
    """The missed mutants of the Mutants run on `head`, waiting up to `wait_minutes` for
    it to finish. None when there is no run: the PR changes none of the files it mutates.
    `state` is done, stopped (the run ended before testing every mutant, so `missed` may
    leave some out) or unavailable (nothing to read, and `reason` says why)."""
    deadline = clock() + wait_minutes * 60
    run = latest_run(repo, head)
    while run and run["status"] in RUNNING and clock() < deadline:
        sleep(POLL_SECONDS)
        run = latest_run(repo, head)
    if not run:
        return None
    out = {"head": head, "run": run["html_url"]}
    if run["status"] in RUNNING:
        return {**out, "state": "unavailable", "reason": f"still {run['status']} after waiting"}
    jobs = json.loads(gh("api", f"repos/{repo}/actions/runs/{run['id']}/jobs"))["jobs"]
    job = next((j for j in jobs if j["name"] == JOB), None)
    if not job or job["conclusion"] in (None, "skipped", "cancelled"):
        ended = job["conclusion"] if job else run["conclusion"]
        return {**out, "state": "unavailable", "reason": f"the {JOB} job did not run ({ended})"}
    artifacts = json.loads(gh("api", f"repos/{repo}/actions/runs/{run['id']}/artifacts"))
    logs = next((a for a in artifacts["artifacts"] if a["name"] == ARTIFACT), None)
    if logs and logs["expired"]:
        return {**out, "state": "unavailable", "reason": "its logs have expired"}
    # A job that found no mutant in the changed lines uploads no logs.
    found = []
    if logs:
        with tempfile.TemporaryDirectory() as d:
            gh("run", "download", str(run["id"]), "--repo", repo, "--name", ARTIFACT, "--dir", d)
            found = mutants([d])
    tested = [m for m in found if m[0] != "baseline"]
    stopped = job["conclusion"] != "success" or len(tested) < len(found)
    return {**out, "state": "stopped" if stopped else "done", "tested": len(tested),
            "missed": [{"file": file, "line": line, "mutant": d}
                       for kind, file, line, d in tested if kind == "missed"]}


def main():
    p = argparse.ArgumentParser(description=__doc__,
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("dirs", nargs="*", help="mutants.out directories")
    p.add_argument("--link", help="URL that a file path is appended to, such as a blob URL")
    p.add_argument("--stopped", action="store_true",
                   help="a run failed or timed out, so the outcomes may be incomplete")
    p.add_argument("--for-review", metavar="FILE",
                   help="write the missed mutants of the run on --head to FILE, for breez-review")
    p.add_argument("--repo", help="owner/name, with --for-review")
    p.add_argument("--head", help="the PR head commit, with --for-review")
    p.add_argument("--wait", type=float, default=0, metavar="MINUTES",
                   help="how long --for-review waits for a run that has not finished")
    args = p.parse_args()
    if not args.for_review:
        if not args.dirs:
            p.error("give at least one mutants.out directory")
        print(report(mutants(args.dirs), args.link, args.stopped), end="")
        return
    if args.dirs or not args.repo or not re.fullmatch(r"[0-9a-f]{40}", args.head or ""):
        p.error("--for-review takes --repo and a full --head commit, and no directories")
    # A file left from an earlier run would be read as this head's.
    if os.path.exists(args.for_review):
        os.remove(args.for_review)
    found = for_review(args.repo, args.head, args.wait)
    if found is None:
        print("No Mutants run on this head.")
        return
    with open(args.for_review, "w", encoding="utf-8") as f:
        json.dump(found, f, indent=1)
    print(f"Mutants run {found['state']}: {len(found.get('missed', []))} missed.")


if __name__ == "__main__":
    main()
