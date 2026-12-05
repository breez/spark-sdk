#!/usr/bin/env python3
"""Pick the PR review threads that breez-fix or breez-verify should handle, and post
their results.

collect: writes the threads to fix or verify to a JSON file.
existing: writes the comments a new review must not repeat.
to-verify: turns a local fix run into a file breez-verify can check before a push.
check-local: checks that such a file is about the current branch.
publish: replies on each thread it fixed or verified (never on one it skipped), resolves
verified breez-review threads, and posts one summary comment on the PR.
usage: writes the usage numbers of a Claude Code run to a file, and prints its cost.
loop-summary: writes the closing comment of a review loop, and prints its marker.

Reactions and replies count only from the PR author and the person who started
the run, and for existing only from the bot and people with write access. Uses the
gh CLI, so it works the same locally and in GitHub Actions.
"""
import argparse
import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone

BOT_LOGINS = {"github-actions", "github-actions[bot]"}
WRITERS = {"OWNER", "MEMBER", "COLLABORATOR"}
FINDING = re.compile(r"^\*\*(Blocking|Should-fix|Nit): ")
FIX_MARK = re.compile(r"<!-- breez-fix status=(fixed|skipped|failed)(?: sha=([0-9a-f]{40}))?(?: version=[0-9a-f]+)? -->")
VERIFY_MARK = re.compile(r"<!-- breez-verify verdict=(verified|not_verified|cannot_verify)(?: version=[0-9a-f]+)? -->")
VERDICTS = {"verified": "Verified", "not_verified": "Not verified",
            "cannot_verify": "Needs a person to check"}
# Where a finding on a file is: GitHub reports line 1 for every file comment.
FILE_LINE = re.compile(r"<!-- breez-review line=(\d+) -->")
# Findings post_review.py could give no thread.
SUMMARY_ONLY = re.compile(r"^### (Findings outside the diff|General findings)\s*\n(?!\s*(- )?_?None\b)", re.M | re.I)
SHA = re.compile(r"^[0-9a-f]{40}$")
# After this many fix attempts on one thread, a person has to look at it.
MAX_FIX_ROUNDS = 2
# How a verify run is split into agents; see group().
GROUP_SIZE, MAX_GROUPS, MAX_OWN_NITS = 12, 3, 10

THREADS = """query($owner:String!,$name:String!,$pr:Int!,$after:String){
 repository(owner:$owner,name:$name){pullRequest(number:$pr){
  reviewThreads(first:50,after:$after){pageInfo{hasNextPage endCursor}
   nodes{id isResolved isOutdated path line subjectType
    comments(first:100){nodes{databaseId body url authorAssociation createdAt author{login __typename}}}}}}}}"""


def gh(*args):
    return subprocess.run(["gh", *args], check=True, capture_output=True, text=True).stdout


def threads(repo, pr):
    owner, name = repo.split("/")
    after, out = None, []
    while True:
        args = ["api", "graphql", "-f", f"query={THREADS}", "-f", f"owner={owner}",
                "-f", f"name={name}", "-F", f"pr={pr}"]
        if after:
            args += ["-f", f"after={after}"]
        page = json.loads(gh(*args))["data"]["repository"]["pullRequest"]["reviewThreads"]
        out += page["nodes"]
        if not page["pageInfo"]["hasNextPage"]:
            return out
        after = page["pageInfo"]["endCursor"]


def reactions(repo, comment_id):
    rows = gh("api", "--paginate", f"repos/{repo}/pulls/comments/{comment_id}/reactions",
              "--jq", '.[] | [.user.login, .content] | @tsv')
    return [tuple(r.split("\t")) for r in rows.splitlines() if r]


def line_of(t):
    if t.get("subjectType") != "FILE":
        return t["line"]
    first = t["comments"]["nodes"][0]
    m = FILE_LINE.search(first["body"]) if is_bot(first) else None
    return int(m.group(1)) if m else None


def where(path, line):
    return f"{path}:{line}" if line else path


def summary_only(repo, pr):
    """Links to the reviews with findings that have no thread, so no run can handle them."""
    rows = gh("api", f"repos/{repo}/pulls/{pr}/reviews", "--paginate",
              "--jq", '.[] | select(.user.login == "github-actions[bot]") | [.html_url, .body] | @json')
    return [url for url, body in map(json.loads, filter(None, rows.splitlines())) if SUMMARY_ONLY.search(body)]


def login(c):
    return (c.get("author") or {}).get("login", "")


def skill_version(mode):
    """Which text of the skill did the work, so that its result can be traced to it."""
    p = subprocess.run(["git", "hash-object", f".claude/skills/breez-{mode}/SKILL.md"], capture_output=True, text=True)
    return p.stdout.strip()[:9]


def is_bot(c):
    a = c.get("author") or {}
    return a.get("__typename") == "Bot" and a.get("login") in BOT_LOGINS


def is_mark(c, by):
    """A result marker from the workflow, from someone with write access, or from the
    person running this. Anyone can comment on a public PR, so others' are ignored."""
    trusted = is_bot(c) or login(c) == by or c.get("authorAssociation") in WRITERS
    return trusted and bool(FIX_MARK.search(c["body"]) or VERIFY_MARK.search(c["body"]))


def marks(cs, by):
    """Every trusted marker in a thread's comments, in order, as (tool, value, comment)."""
    out = []
    for c in cs:
        if is_mark(c, by):
            for tool, pattern in (("fix", FIX_MARK), ("verify", VERIFY_MARK)):
                m = pattern.search(c["body"])
                if m:
                    out.append((tool, m.group(1), c))
    return out


# What can be left on a thread for a person, in the order it is shown.
LEFT_KINDS = (("limit", f"Past the limit of {MAX_FIX_ROUNDS} fix attempts"),
              ("not_verified", "Fix did not hold"), ("held", "Held back by the checks"),
              ("skipped", "Skipped"), ("unverified", "Fixed, not verified yet"),
              ("check", "Needs a person to check"), ("declined", "Declined with a thumbs-down"),
              ("open", "Not handled"))


def left_kind(t, by, deciders, votes_of):
    """The key in LEFT_KINDS of what is left on an open thread, or None. A thread counts
    when breez-review opened it or once it carries a marker."""
    cs = t["comments"]["nodes"]
    if t["isResolved"] or not cs:
        return None
    ms = marks(cs, by)
    if not ms:
        first = cs[0]
        if not (is_bot(first) and FINDING.match(first["body"])):
            return None
        votes = votes_of(first["databaseId"])
        return "declined" if any(u in deciders and r == "-1" for u, r in votes) else "open"
    tool, value, _ = ms[-1]
    if (tool, value) in (("verify", "not_verified"), ("fix", "failed")):
        if sum(1 for m in ms if m[0] == "fix") >= MAX_FIX_ROUNDS:
            return "limit"
        return "not_verified" if tool == "verify" else "held"
    return {("fix", "skipped"): "skipped", ("fix", "fixed"): "unverified",
            ("verify", "cannot_verify"): "check"}.get((tool, value))


def verified_since(threads, by, since):
    """How many threads end on a verified verdict posted at or after since. Times are
    GitHub's ISO 8601 UTC strings, which sort as text."""
    lasts = [ms[-1] for ms in (marks(t["comments"]["nodes"], by) for t in threads) if ms]
    return sum(1 for tool, value, c in lasts
               if (tool, value) == ("verify", "verified") and c["createdAt"] >= since)


def is_nit(target):
    return bool(re.match(r"\W*nit\b", target["comment"], re.I))


def group(targets):
    """The targets that get an agent of their own. Agents are the main cost, so their
    number is fixed here: one for the nits when there are many, and two or three for the
    rest when there are too many for one session. The main session does what is left."""
    nits = [t for t in targets if is_nit(t)]
    files = {}
    for t in targets:
        if not is_nit(t):
            files.setdefault(t["path"], []).append(t["comment_id"])
    total = sum(len(ids) for ids in files.values())
    n = min(MAX_GROUPS, len(files), -(-total // GROUP_SIZE))
    groups = []
    if n > 1:
        # Comments on one file stay together, and the biggest files are placed first.
        buckets = [[] for _ in range(n)]
        for ids in sorted(files.values(), key=len, reverse=True):
            min(buckets, key=len).extend(ids)
        groups = [{"comment_ids": b} for b in buckets]
    if len(nits) > MAX_OWN_NITS:
        groups.append({"comment_ids": [t["comment_id"] for t in nits], "model": "sonnet"})
    return groups


def collect(a):
    pr_author = json.loads(gh("api", f"repos/{a.repo}/pulls/{a.pr}"))["user"]["login"]
    deciders = {pr_author, a.by}
    targets, capped = [], []
    for t in threads(a.repo, a.pr):
        cs = t["comments"]["nodes"]
        if t["isResolved"] or not cs:
            continue
        first = cs[0]
        from_review = is_bot(first) and bool(FINDING.match(first["body"]))
        marks = [i for i, c in enumerate(cs) if is_mark(c, a.by)]
        last_mark = marks[-1] if marks else 0
        replies = [(i, c) for i, c in enumerate(cs[1:], 1)
                   if login(c) in deciders and not is_mark(c, a.by)]
        item = {
            "thread_id": t["id"], "comment_id": first["databaseId"], "url": first["url"],
            "path": t["path"], "line": line_of(t), "outdated": t["isOutdated"],
            "from": "breez-review" if from_review else login(first),
            "comment": first["body"],
            "replies": [c["body"] for _, c in replies],
        }
        if a.mode == "fix":
            votes = reactions(a.repo, first["databaseId"])
            if any(u in deciders and r == "-1" for u, r in votes):
                continue
            liked = any(u in deciders and r == "+1" for u, r in votes)
            if not (liked or (a.all and from_review)):
                continue
            if sum(1 for i in marks if FIX_MARK.search(cs[i]["body"])) >= MAX_FIX_ROUNDS:
                capped.append(first["url"])
                continue
            if marks:
                rejected = "verdict=not_verified" in cs[last_mark]["body"]
                failed = "breez-fix status=failed" in cs[last_mark]["body"]
                newer = any(i > last_mark for i, _ in replies)
                if not (rejected or failed or newer):
                    continue
                if failed:
                    item["check_failure"] = cs[last_mark]["body"]
                if rejected:
                    item["verifier_said"] = cs[last_mark]["body"]
            targets.append(item)
        else:
            if not marks:
                continue
            m = FIX_MARK.search(cs[last_mark]["body"])
            if not m or m.group(1) != "fixed":
                continue
            item["fix_commit"] = m.group(2)
            targets.append(item)
    out = {"repo": a.repo, "pr": a.pr, "mode": a.mode, "head": a.head,
           "version": a.version or skill_version(a.mode), "targets": targets,
           "capped": capped}
    if a.mode == "verify":
        out["groups"] = group(targets)
    else:
        out["summary_only"] = summary_only(a.repo, a.pr)
    json.dump(out, open(a.out, "w"), indent=1)
    print(f"{len(targets)} to {a.mode}, {len(capped)} past the fix limit")


def existing(a):
    """The comments a review must not repeat, with the answers to them. Only from the bot
    and people with write access: anyone else could post one to keep a real finding from
    being reported."""
    pr = json.loads(gh("api", f"repos/{a.repo}/pulls/{a.pr}"))
    author = pr["user"]["login"] if pr.get("author_association") in WRITERS else None
    out = []
    for t in threads(a.repo, a.pr):
        cs = t["comments"]["nodes"]
        if not cs or not (is_bot(cs[0]) or cs[0].get("authorAssociation") in WRITERS):
            continue
        item = {"id": cs[0]["databaseId"], "url": cs[0]["url"], "path": t["path"],
                "line": line_of(t), "resolved": t["isResolved"],
                "comment": cs[0]["body"][:1000],
                "replies": [{"by": login(c), "body": c["body"][:1000]} for c in cs[1:]
                            if is_bot(c) or c.get("authorAssociation") in WRITERS]}
        if author:
            item["author_votes"] = sorted({r for u, r in reactions(a.repo, cs[0]["databaseId"])
                                           if u == author and r in ("+1", "-1")})
        out.append(item)
    json.dump(out, open(a.out, "w"), indent=1)
    print(f"{len(out)} existing comments")


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True)


def check_local(targets):
    """Stop unless HEAD is what the targets are about: an old file, or uncommitted edits,
    would have the verifier judge other code than the commits."""
    if git("status", "--porcelain", "--untracked-files=no").stdout.strip():
        raise SystemExit("There are uncommitted changes. Commit or stash them first.")
    missing = [t["fix_commit"] for t in targets if not SHA.match(t.get("fix_commit") or "")
               or git("merge-base", "--is-ancestor", t["fix_commit"], "HEAD").returncode]
    if missing:
        raise SystemExit("Not on the current branch: " + ", ".join(str(m) for m in missing))


def to_verify(a):
    """A verify file for commits that may not be pushed. It leaves out everything the
    fixer said about its own work."""
    data = json.load(open(a.targets))
    commits = {r["comment_id"]: r.get("commit") for r in json.load(open(a.results))
               if r.get("status") == "fixed"}
    keep = ("thread_id", "comment_id", "url", "path", "line", "outdated", "from", "comment", "replies")
    targets = [{**{k: t[k] for k in keep if k in t}, "fix_commit": commits[t["comment_id"]]}
               for t in data["targets"] if t["comment_id"] in commits]
    check_local(targets)
    out = {"repo": data["repo"], "pr": data["pr"], "mode": "verify", "source": "local",
           "head": git("rev-parse", "HEAD").stdout.strip(), "targets": targets, "capped": [],
           "groups": group(targets)}
    json.dump(out, open(a.out, "w"), indent=1)
    print(f"{len(targets)} to verify, written to {a.out}")


def check_file(a):
    check_local(json.load(open(a.targets))["targets"])
    print("every commit is on the current branch")


def reply(repo, pr, comment_id, body):
    gh("api", "-X", "POST", f"repos/{repo}/pulls/{pr}/comments/{comment_id}/replies",
       "-f", f"body={body}")


def resolve(thread_id):
    gh("api", "graphql", "-f",
       "query=mutation($id:ID!){resolveReviewThread(input:{threadId:$id}){thread{isResolved}}}",
       "-f", f"id={thread_id}")


def check_failure(check):
    """Why the fixes were not pushed, or an empty string."""
    if check["status"] == "protected":
        return "Not pushed: the fixes change review, CI or build files."
    if check["status"] != "failed":
        return ""
    # The log is untrusted: it must not close the code block or forge a marker.
    log = check["log"].replace("`", "'").replace("<!--", "<! --")
    return (f"Not pushed: `{check['check']}` fails with the fixes and passes without them."
            f"\n\n<details><summary>Output</summary>\n\n```\n{log}\n```\n</details>")


def check_note(check):
    if check["status"] == "unchecked":
        return "No Rust files changed, so no checks ran on these fixes."
    if check["status"] != "passed":
        return ""
    already = check["already_failing"]
    passed = [c for c in check["ran"] if c not in already]
    note = "Passed before the push: " + ", ".join(f"`{c}`" for c in passed) + "." if passed else ""
    if already:
        names = ", ".join(f"`{c}`" for c in already)
        note += f" Already failed on the PR without these fixes, so not a reason to hold them: {names}."
    if check["skipped"]:
        note += " Not run, because the fixes do not touch that code: " + "; ".join(check["skipped"]) + "."
    if check["files"]:
        note += " Not covered by these checks: " + ", ".join(f"`{f}`" for f in check["files"][:20]) + "."
    return note


def summary_note(urls):
    links = ", ".join(f"[review]({u})" for u in urls)
    return (f"Not looked at: findings that are only in a review's summary ({links}). To have one fixed, copy it "
            "into a comment on a changed line or file, give that a thumbs-up and comment `@claude fix`.")


def publish(a):
    data = json.load(open(a.targets))
    if data.get("source") == "local":
        raise SystemExit("These targets are for a local check: nothing is posted from them.")
    check = json.load(open(a.check)) if a.check and os.path.exists(a.check) else None
    failure = check_failure(check) if check else ""
    results = {}
    if a.results and os.path.exists(a.results):
        results = {r["comment_id"]: r for r in json.load(open(a.results))}
    repo, pr = data["repo"], data["pr"]
    done, other, skipped = [], [], []
    for t in data["targets"]:
        r = results.get(t["comment_id"])
        link = f"[{where(t['path'], t['line'])}]({t['url']})"
        if data["mode"] == "fix":
            sha = (r or {}).get("commit") or ""
            if r and r.get("status") == "fixed" and failure:
                body = failure
                mark = "<!-- breez-fix status=failed -->"
                other.append(f"{link}: {failure.splitlines()[0]}")
            elif r and r.get("status") == "fixed" and SHA.match(sha):
                body = f"Fixed in [{sha[:7]}](https://github.com/{repo}/commit/{sha}). {r['reason']}"
                mark = f"<!-- breez-fix status=fixed sha={sha} -->"
                done.append(link)
            else:
                # No reply and no marker on the PR, so the next fix run tries the comment again.
                skipped.append(f"{link}: " + (r["reason"] if r else "the fixer did not get to this comment."))
                continue
        else:
            verified = bool(r) and r.get("verdict") == "verified"
            sha = t.get("fix_commit") or ""
            msg = r["message"] if r else "the verifier did not get to this comment."
            verdict = r.get("verdict") if r else None
            if verdict not in VERDICTS:
                verdict = "cannot_verify"
            body = f"{VERDICTS[verdict]}: {msg}"
            if sha:
                body += f" Fix: [{sha[:7]}](https://github.com/{repo}/commit/{sha})."
            mark = f"<!-- breez-verify verdict={verdict} -->"
            (done if verified else other).append(link if verified else f"{link}: {body}")
        if data.get("version"):
            mark = mark.replace(" -->", f" version={data['version']} -->")
        reply(repo, pr, t["comment_id"], f"{body}\n\n{mark}")
        if data["mode"] == "verify" and verified and t["from"] == "breez-review":
            resolve(t["thread_id"])

    word = ("Fixed", "Failed") if data["mode"] == "fix" else ("Verified", "Not verified")
    counts = f"{word[0].lower()} {len(done)}"
    if other or data["mode"] == "verify":
        counts += f", {word[1].lower()} {len(other)}"
    lines = [f"**breez-{data['mode']}:** {counts}."]
    if done:
        lines += ["", f"{word[0]}:"] + [f"- {x}" for x in done]
    if other:
        lines += ["", f"{word[1]}:"] + [f"- {x}" for x in other]
    if data.get("capped"):
        lines += ["", f"Past the limit of {MAX_FIX_ROUNDS} fix attempts, needs a person:"]
        lines += [f"- {u}" for u in data["capped"]]
    if data.get("summary_only"):
        lines += ["", summary_note(data["summary_only"])]
    if check and done:
        lines += ["", check_note(check)]
    if a.note:
        lines += ["", a.note]
    gh("pr", "comment", str(pr), "--repo", repo, "--body", "\n".join(lines))
    if skipped and os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write("Skipped, with no reply on the PR:\n\n" + "".join(f"- {x}\n" for x in skipped))


def rows_of(text):
    """The rows of a Claude Code execution file: a JSON array, or one JSON object per line."""
    try:
        rows = json.loads(text)
    except ValueError:
        rows = [json.loads(line) for line in text.splitlines() if line.strip()]
    return rows if isinstance(rows, list) else [rows]


def usage_of(text):
    """The numbers of the run's last result row, or None. Only those: the log holds
    everything the run read."""
    # Deep nesting raises RecursionError, not ValueError.
    try:
        rows = rows_of(text)
    except (ValueError, RecursionError):
        return None
    results = [r for r in rows if isinstance(r, dict) and r.get("type") == "result"]
    if not results:
        return None
    return {k: results[-1].get(k) for k in ("type", "modelUsage", "usage", "total_cost_usd", "duration_ms")}


def cost_of(numbers):
    """The run's cost in dollars, when the log gives a finite, non-negative number."""
    cost = (numbers or {}).get("total_cost_usd")
    if isinstance(cost, bool) or not isinstance(cost, (int, float)):
        return None
    # Also false for NaN, and for an int too large to format as a float.
    return cost if 0 <= cost <= sys.float_info.max else None


def usage(a):
    try:
        with open(a.log) as f:
            found = usage_of(f.read())
    except (OSError, UnicodeDecodeError):
        found = None
    if found:
        # dumps, not dump: dump streams through the pure-Python encoder, which hits the
        # recursion limit on nesting the decoder accepted and leaves the file half written.
        try:
            text = json.dumps(found)
        except (ValueError, RecursionError):
            text = None
        if text is not None:
            with open(a.out, "w") as f:
                f.write(text)
    cost = cost_of(found)
    print("cost=" if cost is None else f"cost={cost:.2f}")


# The jobs of a review loop that run a stage, in order.
LOOP_STAGES = ("review-1", "fix-1", "verify-1", "review-2", "fix-2", "verify-2", "review-3")
# The states that stop a loop, and how the summary says so.
STOPS = {"failed": "{} failed", "moved": "the branch moved while {} ran",
         "cancelled": "{} was cancelled"}
CI_NOTES = {"success": "CI was started on the branch.",
            "failure": "CI could not be started on the branch. Start it by hand."}
REVIEW_HEAD = re.compile(r"breez-review head=([0-9a-f]{40})")
MAX_LINKS, MAX_NAMES = 20, 5


def stage_states(needs):
    """What each stage reported, from GitHub's needs context. A stage that ran and reported
    nothing reads as failed, never as a stage that did not run."""
    states = {}
    for job in LOOP_STAGES:
        need = needs.get(job) or {}
        result = need.get("result", "skipped")
        outcome = (need.get("outputs") or {}).get("outcome")
        if result == "cancelled":
            states[job] = "cancelled"
        elif outcome:
            states[job] = outcome
        else:
            states[job] = "" if result == "skipped" else "failed"
    return states


def loop_end(states, left):
    """How the loop ended, and why when a stage stopped it."""
    for job in LOOP_STAGES:
        stop = STOPS.get(states.get(job))
        if stop:
            return "stopped", stop.format(job.replace("-", " "))
    return ("left" if left > 0 else "clean"), ""


def no_thread_reviews(reviews, since, start_head):
    """Links to the reviews with findings that have no thread, of those the loop posted or
    started from. Older ones are left out: they would keep a PR from ever ending clean."""
    return [r["html_url"] for r in reviews
            if SUMMARY_ONLY.search(r["body"] or "")
            and ((r["submitted_at"] or "") >= since or start_head in REVIEW_HEAD.findall(r["body"]))]


def stage_cost(text):
    """A stage's cost output in dollars, when it is a finite, non-negative number. The fix
    stage's comes from a job that runs the PR's code."""
    try:
        return cost_of({"total_cost_usd": float(text)})
    except (TypeError, ValueError):
        return None


def loop_cost(needs):
    """What the stages cost together, or None when none of them recorded a cost."""
    costs = [stage_cost(((needs.get(job) or {}).get("outputs") or {}).get("cost")) for job in LOOP_STAGES]
    costs = [c for c in costs if c is not None]
    # A sum of finite costs can still overflow.
    return cost_of({"total_cost_usd": sum(costs)}) if costs else None


def minutes_between(since, now):
    """Whole minutes between two GitHub timestamps, and 0 when now is the earlier one."""
    start, end = (datetime.fromisoformat(t.replace("Z", "+00:00")) for t in (since, now))
    return max(0, int((end - start).total_seconds() // 60))


def cut(items, limit):
    return ", ".join(items[:limit]) + (f" and {len(items) - limit} more" if len(items) > limit else "")


def left_list(kinds, loose):
    """One line for each kind of thread that is left, then one for the reviews with
    findings that have no thread."""
    lines = []
    for key, label in LEFT_KINDS:
        links = [f"[{where(link_text(t['path']), line_of(t))}]({t['comments']['nodes'][0]['url']})"
                 for t, k in kinds if k == key]
        if links:
            lines.append(f"- {label} ({len(links)}): {cut(links, MAX_LINKS)}")
    if loose:
        links = [f"[review]({u})" for u in loose]
        lines.append(f"- Findings with no thread ({len(loose)}): {cut(links, MAX_LINKS)}")
    return lines


def code_name(name):
    """An untrusted file name as inline code: it must not close its code span or forge a
    marker."""
    for c in "`\n\r":
        name = name.replace(c, "")
    # Replaced after the removal: removing a character can join a new `<!--`.
    return "`" + name.replace("<!--", "<! --") + "`"


def link_text(name):
    """An untrusted file name as link text: it must not end its link or forge a marker."""
    for c in "\n\r":
        name = name.replace(c, "")
    # After the removal, which can join a new `<!--`.
    name = name.replace("<!--", "<! --")
    # Not only brackets: `\`, a backtick and `<` can each take the link's `]` from it.
    return re.sub(r"([\\`\[\]<])", r"\\\1", name)


def protected_note(names):
    if not names:
        return ""
    listed = cut([code_name(n) for n in names], MAX_NAMES)
    return (f"Fix did not run: this PR changes review, CI or build files ({listed}). "
            "A thumbs-up and `@claude fix` still work.")


def loop_report(threads, reviews, needs, pr_author, votes_of, since, now, run_url):
    """The loop's summary comment and its numbers. What is left counts the PR as it stands,
    the rest only this loop, from since on."""
    start = needs["start"]["outputs"]
    by, states = start["by"], stage_states(needs)
    kinds = [(t, left_kind(t, by, {pr_author, by}, votes_of)) for t in threads]
    loose = no_thread_reviews(reviews, since, start["head"])
    left = sum(1 for _, k in kinds if k) + len(loose)
    end, reason = loop_end(states, left)
    rounds = sum(1 for job in LOOP_STAGES if job.startswith("fix-") and states[job])
    fixed = verified_since(threads, by, since)
    total, minutes = loop_cost(needs), minutes_between(since, now)
    cost = "na" if total is None else f"{total:.2f}"
    spent = "cost not recorded" if total is None else f"about ${cost} at API prices"
    headline = {"clean": "done. Nothing is left for a person.",
                "left": f"done. {left} left for a person.",
                "stopped": f"stopped: {reason}. Comment `@claude loop` to run it again."}[end]
    blocks = [f"**breez-loop:** {headline}",
              f"This loop: {rounds} fix round{'' if rounds == 1 else 's'}, "
              f"{fixed} fix{'' if fixed == 1 else 'es'} verified, {spent}, {minutes} min. [Run]({run_url})."]
    if left:
        blocks.append("\n".join(["Left for a person:", *left_list(kinds, loose)]))
    notes = [protected_note(json.loads(start.get("protected") or "[]")),
             CI_NOTES.get((needs.get("ci") or {}).get("result"))]
    blocks += [n for n in notes if n]
    blocks.append(f"<!-- breez-loop rounds={rounds} fixed={fixed} left={left} cost={cost} "
                  f"minutes={minutes} end={end} -->")
    return "\n\n".join(blocks), {"rounds": rounds, "fixed": fixed, "left": left, "cost": cost,
                                 "minutes": minutes, "end": end}


def bot_reviews(repo, pr):
    rows = gh("api", f"repos/{repo}/pulls/{pr}/reviews", "--paginate", "--jq",
              '.[] | select(.user.login == "github-actions[bot]") | [.html_url, .body, .submitted_at] | @json')
    return [dict(zip(("html_url", "body", "submitted_at"), json.loads(r))) for r in rows.splitlines() if r]


def loop_summary(a):
    with open(a.needs) as f:
        needs = json.load(f)
    start = needs["start"]["outputs"]
    pr = start["pr"]
    pr_author = json.loads(gh("api", f"repos/{a.repo}/pulls/{pr}"))["user"]["login"]
    since = gh("api", f"repos/{a.repo}/issues/comments/{start['comment']}", "--jq", ".created_at").strip()
    now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    text, _ = loop_report(threads(a.repo, pr), bot_reviews(a.repo, pr), needs, pr_author,
                          lambda comment_id: reactions(a.repo, comment_id), since, now, a.run_url)
    with open(a.out, "w") as f:
        f.write(text)
    print(text.splitlines()[-1])


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("collect")
    c.add_argument("--repo", required=True)
    c.add_argument("--pr", required=True, type=int)
    c.add_argument("--mode", choices=["fix", "verify"], required=True)
    c.add_argument("--by", required=True, help="login of the person who started the run")
    c.add_argument("--all", action="store_true", help="fix every breez-review comment without a thumbs-down")
    c.add_argument("--head", default="", help="PR head SHA the targets were collected at")
    c.add_argument("--version", default="", help="version of the skill, when it is not the one in this checkout")
    c.add_argument("--out", required=True)
    e = sub.add_parser("existing")
    e.add_argument("--repo", required=True)
    e.add_argument("--pr", required=True, type=int)
    e.add_argument("--out", required=True)
    v = sub.add_parser("to-verify")
    v.add_argument("--targets", required=True, help="fix-targets.json")
    v.add_argument("--results", required=True, help="fix-results.json")
    v.add_argument("--out", required=True)
    k = sub.add_parser("check-local")
    k.add_argument("--targets", required=True, help="a file written by to-verify")
    p = sub.add_parser("publish")
    p.add_argument("--targets", required=True)
    p.add_argument("--results")
    p.add_argument("--note", default="")
    p.add_argument("--check", help="outcome written by check_fixes.py")
    u = sub.add_parser("usage")
    u.add_argument("--log", required=True, help="execution file of a Claude Code run")
    u.add_argument("--out", required=True)
    s = sub.add_parser("loop-summary")
    s.add_argument("--repo", required=True)
    s.add_argument("--needs", required=True, help="the loop's needs context, as JSON")
    s.add_argument("--run-url", required=True)
    s.add_argument("--out", required=True)
    a = ap.parse_args()
    {"collect": collect, "existing": existing, "to-verify": to_verify, "check-local": check_file,
     "publish": publish, "usage": usage, "loop-summary": loop_summary}[a.cmd](a)


if __name__ == "__main__":
    main()
