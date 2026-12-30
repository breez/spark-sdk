#!/usr/bin/env python3
"""Turn the reader's answers into a verdict (ready, needs-info or needs-person) and a risk level.

verdict.py <issue.json> <triage.json> [--repo <root>] [--out <verdict.json>]
verdict.py <issue.json> --early

Prints the report and writes verdict.json next to triage.json. Every piece of evidence is
checked: a quote must be in the issue, a path:line must be in the repo. Evidence that does
not check out counts as missing. Exits 2 when triage.json does not have the expected shape.

An issue that is taken (an open pull request names it) or parked (a label of PARKED_LABELS)
gets the verdict skip. --early decides that from the issue file alone, before the reader
runs: it prints the verdict line and writes verdict.json, or prints nothing.

Readiness asks whether an agent can do the work. Risk asks how closely a person checks it:
a risk flag that is true or unknown makes the risk high. It does not block ready. Neither does
a decision the reader can recommend an answer to: the plan carries the recommendation and a
person approves the plan.
"""
import argparse
import json
import os
import re
import sys

# tooling blocks: a change to .claude/ or .github/ changes the agents' own guardrails.
BLOCKING_FLAGS = ("tooling",)
RISK_FLAGS = ("public_api", "storage", "migration", "money", "recovery", "concurrency", "security")
FLAGS = BLOCKING_FLAGS + RISK_FLAGS + ("sdk_error",)
DONE_RUNS = ("unit", "itest-local")
PARKED_LABELS = ("awaiting spark changes", "awaiting dependency changes", "duplicate")
READY_SIZES = ("small", "medium")

KINDS = ("bug", "feature", "perf", "chore", "docs", "question")
RUNS = ("unit", "itest-local", "itest-faucet", "manual", "none")
SIZES = ("small", "medium", "large")
WHO = ("author", "team", "plan")
OUTSIDE = ("spark_operator", "partner_api", "credentials", "other_repo")
ROOT_CAUSE = ("known", "unknown", "n/a")

QUOTE = re.compile(r'^issue:\s*"(.+)"$', re.S)
LINE = re.compile(r"^([\w./@+-]+):(\d+)(?:-(\d+))?$")
SAYS = {"ready": "ready for an agent", "needs-info": "needs info from the author", "needs-person": "needs a person",
        "skip": "not triaged"}
CONFIRM = "needs a member to confirm it, then ready for an agent"
WHY_NOT = {"done": "no check an agent can run", "outside": "it depends on something outside the repo",
           "flag:tooling": "it changes the agents' own tooling", "size": "it is too large",
           "root_cause": "the cause is not known", "member": "the author is outside the team"}
GATES = {"high": "a person approves the plan and reviews the PR before merge",
         "low": "the review loop's usual gates"}
PLAN_GATE = "a person approves the plan, then "
MAX_LINES = 25


def check_shape(t):
    """What is wrong with the shape of triage.json, as short messages. Empty when it is fine."""
    errors = []

    def want(cond, msg):
        if not cond:
            errors.append(msg)

    def obj(key):
        v = t.get(key) if isinstance(t, dict) else None
        want(isinstance(v, dict), f"{key}: missing or not an object")
        return v if isinstance(v, dict) else {}

    def strings(v, where):
        want(isinstance(v, list) and all(isinstance(x, str) for x in v), f"{where}: not a list of strings")

    if not isinstance(t, dict):
        return ["triage is not an object"]
    kind = obj("kind")
    want(kind.get("value") in KINDS, f"kind.value: not one of {', '.join(KINDS)}")
    strings(kind.get("evidence", []), "kind.evidence")
    done = obj("done")
    want(isinstance(done.get("check"), str), "done.check: not a string")
    want(isinstance(done.get("test_file"), str), "done.test_file: not a string")
    want(done.get("runs") in RUNS, f"done.runs: not one of {', '.join(RUNS)}")
    strings(done.get("evidence", []), "done.evidence")
    qs = t.get("questions")
    want(isinstance(qs, list), "questions: missing or not a list")
    for i, q in enumerate(qs if isinstance(qs, list) else []):
        if not isinstance(q, dict):
            errors.append(f"questions[{i}]: not an object")
            continue
        want(isinstance(q.get("question"), str) and q["question"].strip(), f"questions[{i}].question: empty")
        want(q.get("who") in WHO, f"questions[{i}].who: not one of {', '.join(WHO)}")
        if q.get("who") == "plan":
            want(isinstance(q.get("default"), str) and q["default"].strip(),
                 f"questions[{i}].default: empty on a plan question")
        strings(q.get("blocks"), f"questions[{i}].blocks")
        strings(q.get("evidence", []), f"questions[{i}].evidence")
    strings(t.get("assumptions", []), "assumptions")
    lands = t.get("lands")
    want(isinstance(lands, list) and all(isinstance(x, dict) and isinstance(x.get("path"), str) for x in lands),
         "lands: not a list of objects with a path")
    flags = obj("flags")
    for f in FLAGS:
        v = flags.get(f)
        want(isinstance(v, dict) and v.get("value") in (True, False, None), f"flags.{f}: missing or value not true, false or null")
        if isinstance(v, dict):
            strings(v.get("evidence", []), f"flags.{f}.evidence")
    out = t.get("outside")
    want(isinstance(out, list) and all(isinstance(x, dict) and x.get("kind") in OUTSIDE for x in out),
         f"outside: not a list of objects with a kind in {', '.join(OUTSIDE)}")
    size = obj("size")
    want(size.get("value") in SIZES, f"size.value: not one of {', '.join(SIZES)}")
    rc = obj("root_cause")
    want(rc.get("value") in ROOT_CAUSE, f"root_cause.value: not one of {', '.join(ROOT_CAUSE)}")
    strings(rc.get("evidence", []), "root_cause.evidence")
    return errors


def flat(text):
    """The words alone, so a quote matches whatever markdown and punctuation surround it."""
    return " " + " ".join(re.findall(r"\w+", text.lower())) + " "


def issue_text(issue):
    return flat(" ".join([issue.get("title") or "", issue.get("body") or ""] +
                         [c.get("body") or "" for c in issue.get("comments", [])]))


def inside(repo, path):
    full = os.path.realpath(os.path.join(repo, path))
    root = os.path.realpath(repo)
    return full if full == root or full.startswith(root + os.sep) else None


def verify(e, text, repo):
    """True when a piece of evidence checks out."""
    m = QUOTE.match(e.strip())
    if m:
        quote = flat(m.group(1))
        return bool(quote.strip()) and quote in text
    m = LINE.match(e.strip())
    if m:
        full = inside(repo, m.group(1))
        if not full or not os.path.isfile(full):
            return False
        with open(full, errors="replace") as f:
            n = sum(1 for _ in f)
        return all(int(x) <= n for x in m.groups()[1:] if x) and int(m.group(2)) >= 1
    return False


def placeable(repo, path):
    """A file that exists, or a new one in a folder that exists or that a module `foo.rs` gets for its own files."""
    full = inside(repo, path)
    if not full:
        return False
    folder = os.path.dirname(full)
    return os.path.isfile(full) or os.path.isdir(folder) or os.path.isfile(folder + ".rs")


def docs_only(t):
    """A docs change has no test: its check is a person reading the page."""
    return t["kind"]["value"] == "docs" and bool(t["lands"]) and all(
        x["path"].startswith("docs/") or x["path"].endswith(".md") for x in t["lands"])


def left_to_plan(q, text, repo):
    """A plan question does not wait for an answer: the plan carries the reader's recommendation and a person
    approves the plan. One that could bring in an outside dependency, or rests on no evidence that checks out,
    waits for the team."""
    return (q["who"] == "plan" and "outside" not in q["blocks"]
            and any(verify(e, text, repo) for e in q.get("evidence", [])))


def waiting(t, r):
    """The questions that hold the issue back: all but the ones left to the plan."""
    return [q for i, q in enumerate(t["questions"]) if i not in r["plan_questions"]]


def evidence(t):
    out = list(t["kind"].get("evidence", [])) + list(t["done"].get("evidence", []))
    for q in t["questions"]:
        out += q.get("evidence", [])
    for f in FLAGS:
        out += t["flags"][f].get("evidence", [])
    for o in t["outside"]:
        out += o.get("evidence", [])
    return out + list(t["root_cause"].get("evidence", []))


def early(issue):
    """What the issue file alone settles: the conditions that make triage pointless, with their reasons."""
    failed, reasons = [], []
    prs = issue.get("open_prs") or []
    if prs:
        failed.append("taken")
        reasons.append("taken: " + ", ".join(f"PR #{p['number']} by {p.get('author')}" for p in prs) + " is open for it")
    parked = [x for x in issue.get("labels", []) if x.lower() in PARKED_LABELS]
    if parked:
        failed.append("parked")
        reasons.append("parked: labeled " + ", ".join(parked))
    return failed, reasons


def decide(issue, t, repo):
    """The verdict, every failed condition with its reason, the risk, and the evidence that did not check out."""
    text = issue_text(issue)
    unverified = [e for e in evidence(t) if not verify(e, text, repo)]
    failed, reasons = early(issue)
    skip = bool(failed)

    def fail(cond, why):
        failed.append(cond)
        reasons.append(f"{cond}: {why}")

    plan = [i for i, q in enumerate(t["questions"]) if left_to_plan(q, text, repo)]
    open_qs = waiting(t, {"plan_questions": plan})
    if open_qs:
        fail("questions", f"{len(open_qs)} open question(s)")
    done = t["done"]
    if not done["check"].strip():
        fail("done", "no check that proves it is done")
    elif not docs_only(t):
        if done["runs"] not in DONE_RUNS:
            fail("done", f"the check runs as {done['runs']}, not {' or '.join(DONE_RUNS)}")
        elif not done["test_file"].strip() or not placeable(repo, done["test_file"]):
            unverified.append(done["test_file"])
            fail("done", f"test file {done['test_file'] or '(none)'} is not in the repo")
    if t["outside"]:
        fail("outside", "depends on " + ", ".join(o.get("name") or o["kind"] for o in t["outside"]))
    for f in BLOCKING_FLAGS:
        v = t["flags"][f]["value"]
        if v is not False:
            fail("flag:" + f, "touches it" if v else "unknown")
    lost = [x["path"] for x in t["lands"] if not placeable(repo, x["path"])]
    unverified += lost
    risky = [f for f in RISK_FLAGS if t["flags"][f]["value"] is not False]
    if t["size"]["value"] not in READY_SIZES:
        fail("size", t["size"]["value"])
    elif not t["lands"]:
        fail("size", "no files listed")
    elif lost:
        fail("size", "files not in the repo: " + ", ".join(lost))
    if t["kind"]["value"] == "bug":
        rc = t["root_cause"]
        lines = [e for e in rc.get("evidence", []) if LINE.match(e.strip()) and e not in unverified]
        if rc["value"] != "known":
            fail("root_cause", "unknown")
        elif not lines:
            fail("root_cause", "no file:line that checks out")
    if not issue.get("member"):
        fail("member", f"author {issue.get('author')} is not on the team ({issue.get('author_association')})")

    if skip:
        result = "skip"
    elif not failed:
        result = "ready"
    else:
        authors = [q for q in open_qs if q["who"] == "author"]
        covered = {b for q in authors for b in q.get("blocks", [])} - {"member"}
        if open_qs and len(authors) == len(open_qs):
            covered.add("questions")
        result = "needs-info" if set(failed) <= covered else "needs-person"
    return {"verdict": result, "reasons": reasons, "failed": failed, "risk": "high" if risky else "low",
            "risk_flags": risky, "plan_questions": plan, "unverified": list(dict.fromkeys(unverified))}


def gate(r):
    """A decision left to the plan needs the plan approved, whatever the risk."""
    return (PLAN_GATE if r["plan_questions"] and r["risk"] == "low" else "") + GATES[r["risk"]]


def next_step(issue, t, r):
    """What happens now, in one line."""
    if r["verdict"] == "skip":
        return "nothing: it is already taken or parked"
    plan = f"/breez-plan {issue['number']}" + (", which settles the decisions below" if r["plan_questions"] else "")
    if r["verdict"] == "ready":
        return plan
    if r["failed"] == ["member"]:
        return f"a team member confirms the issue, then {plan}"
    if r["verdict"] == "needs-info":
        return "the author answers the questions, then triage again"
    qs = waiting(t, r)
    settled = set()
    if qs:
        settled = {b for q in qs for b in q.get("blocks", [])} - {"member"} | {"questions"}
    left = [c for c in r["failed"] if c not in settled]
    if not left:
        return "the team answers the questions on the issue, then triage again"
    if qs and left == ["member"]:
        return "the team answers the questions and confirms the issue, then triage again"
    return "a person takes it: " + ", ".join(WHY_NOT.get(c, c) for c in left)


def early_report(issue, reasons):
    return f"#{issue['number']} {issue['title']}: {SAYS['skip']}\nWhy: " + "; ".join(reasons)


def report(issue, t, r):
    """At most MAX_LINES lines, the verdict first."""
    risk = f"{r['risk']} risk" + (f" ({', '.join(r['risk_flags'])})" if r["risk_flags"] else "")
    confirm = r["failed"] == ["member"]
    head = [f"#{issue['number']} {issue['title']}: {CONFIRM if confirm else SAYS[r['verdict']]}, {risk}"]
    if r["verdict"] == "ready" or confirm:
        head.append(f"Gate: {gate(r)}")
    if r["reasons"]:
        head.append("Why: " + "; ".join(r["reasons"]))
    head.append("Next: " + next_step(issue, t, r))
    done = t["done"]
    tail = [f"Done: {done['check'] or '(none)'} ({done['runs']}, {done['test_file'] or 'no test file'})",
            f"Size: {t['size']['value']}, about {t['size'].get('files', '?')} files. {t['size'].get('why', '')}".rstrip()]
    flags = [f for f in FLAGS if t["flags"][f]["value"]]
    unknown = [f for f in FLAGS if t["flags"][f]["value"] is None]
    tail.append("Flags: " + (", ".join(flags) if flags else "none") + (f" (unknown: {', '.join(unknown)})" if unknown else ""))
    if t["outside"]:
        tail.append("Outside: " + ", ".join(f"{o['kind']} {o.get('name', '')}".strip() for o in t["outside"]))
    if t["kind"]["value"] == "bug":
        rc = t["root_cause"]
        tail.append(f"Root cause: {rc['value']}" + (f" at {', '.join(rc.get('evidence', [])[:2])}" if rc.get("evidence") else ""))
    if r["unverified"]:
        tail.append("Evidence that did not check out: " + "; ".join(r["unverified"])[:300])
    room = MAX_LINES - len(head) - len(tail)
    body = []
    qs = waiting(t, r)
    if qs:
        body.append("Questions:")
        body += [f"- ({'team' if q['who'] == 'plan' else q['who']}) {q['question']}" for q in qs]
    if r["plan_questions"]:
        body.append("Plan decides:")
        body += [f"- {q['question']} Default: {q['default']}" for q in (t["questions"][i] for i in r["plan_questions"])]
    if t["lands"]:
        body.append("Lands: " + "; ".join(f"{x['path']} ({x.get('why', '')})" for x in t["lands"][:6]) +
                    (f"; and {len(t['lands']) - 6} more" if len(t["lands"]) > 6 else ""))
    if t.get("assumptions"):
        body.append("Assumes: " + "; ".join(t["assumptions"][:3]))
    if len(body) > room:
        cut = len(body) - room + 1
        body = body[:-cut] if cut < len(body) else []
        body.append(f"(cut, {cut} more lines: see triage.json)")
    return "\n".join(head + body + tail)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("issue")
    ap.add_argument("triage", nargs="?")
    ap.add_argument("--repo", default=".")
    ap.add_argument("--out")
    ap.add_argument("--early", action="store_true")
    a = ap.parse_args()
    issue = json.load(open(a.issue))
    if a.early:
        failed, reasons = early(issue)
        if failed:
            out = a.out or os.path.join(os.path.dirname(os.path.abspath(a.issue)), "verdict.json")
            json.dump({"issue": issue["number"], "verdict": "skip", "reasons": reasons, "failed": failed},
                      open(out, "w"), indent=1)
            print(early_report(issue, reasons))
        return 0
    if not a.triage:
        ap.error("triage.json is needed without --early")
    try:
        t = json.load(open(a.triage))
    except json.JSONDecodeError as e:
        print(f"triage.json is not JSON: {e}", file=sys.stderr)
        return 2
    errors = check_shape(t)
    if errors:
        print("triage.json does not have the expected shape:\n" + "\n".join("- " + e for e in errors), file=sys.stderr)
        return 2
    r = decide(issue, t, a.repo)
    out = a.out or os.path.join(os.path.dirname(os.path.abspath(a.triage)), "verdict.json")
    json.dump({"issue": issue["number"], **r}, open(out, "w"), indent=1)
    print(report(issue, t, r))
    return 0


if __name__ == "__main__":
    sys.exit(main())
