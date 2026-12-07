#!/usr/bin/env python3
"""Post a breez-review result as one GitHub PR review with inline comments.

Reads review.md (the summary) and findings.json (line-anchored findings). A
finding is posted inline only when its lines are in the PR diff, because GitHub
rejects comments elsewhere. One in a file the PR does not change goes on the changed
line its anchor names, the line that causes it. One on other lines of a changed file
becomes a comment on the file. One on code that was already there and that the PR
does not cause is filed as an issue, once. The rest are listed in the summary: they
have no thread, so no fix run can pick one of them.
"""
import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request


def diff_lines(base):
    """Map each changed file to the right-side line numbers GitHub can comment on."""
    out = subprocess.run(
        ["git", "diff", "--unified=3", f"{base}...HEAD"],
        check=True, capture_output=True, text=True,
    ).stdout
    lines, path, new_line = {}, None, 0
    for row in out.splitlines():
        if row.startswith("+++ "):
            path = None if row == "+++ /dev/null" else row[6:]
            lines.setdefault(path, set())
        elif row.startswith("@@"):
            new_line = int(re.match(r"@@ -\S+ \+(\d+)", row).group(1))
        elif path is None or row.startswith(("--- ", "diff ", "index ")):
            continue
        elif row.startswith("+") or row.startswith(" "):
            lines[path].add(new_line)
            new_line += 1
    return lines


def read_result(path):
    """The final result message of a Claude Code run: a JSON array or one JSON object per line."""
    text = open(path).read().strip()
    try:
        msgs = json.loads(text)
    except json.JSONDecodeError:
        msgs = [json.loads(l) for l in text.splitlines() if l.strip()]
    if isinstance(msgs, dict):
        msgs = [msgs]
    results = [m for m in msgs if isinstance(m, dict) and m.get("type") == "result"]
    return results[-1] if results else None


def tokens(n):
    return f"{n / 1e6:.2f}M" if n >= 1e6 else f"{n / 1e3:.0f}K"


def usage_line(path):
    """One line of token use per model, including subagents, for the review summary."""
    if not path or not os.path.exists(path):
        return ""
    r = read_result(path)
    if not r:
        return ""
    parts = []
    for model, u in sorted((r.get("modelUsage") or {}).items()):
        cached = u.get("cacheReadInputTokens", 0) + u.get("cacheCreationInputTokens", 0)
        total_in = u.get("inputTokens", 0) + cached
        if total_in or u.get("outputTokens"):
            parts.append(f"{model.removeprefix('claude-')}: {tokens(total_in)} in "
                         f"({tokens(cached)} cached), {tokens(u.get('outputTokens', 0))} out")
    if not parts:
        u = r.get("usage") or {}
        cached = u.get("cache_read_input_tokens", 0) + u.get("cache_creation_input_tokens", 0)
        parts.append(f"{tokens(u.get('input_tokens', 0) + cached)} in ({tokens(cached)} cached), "
                     f"{tokens(u.get('output_tokens', 0))} out")
    line = "Usage: " + "; ".join(parts)
    if r.get("total_cost_usd") is not None:
        line += f". About ${r['total_cost_usd']:.2f} at API prices"
    if r.get("duration_ms"):
        line += f", {r['duration_ms'] / 60000:.0f} min"
    return f"<sub>{line}.</sub>"


def split_duplicates(findings, existing):
    """Leave out a finding only when the comment it repeats really exists on the same
    file. A Blocking finding is left out only while that comment is still open."""
    known = {c["id"]: c for c in existing}
    new, repeated = [], []
    for f in findings:
        c = known.get(f.get("duplicate_of"))
        if c and c["path"] == f.get("path") and not (f["severity"] == "Blocking" and c["resolved"]):
            repeated.append((f, c))
        else:
            new.append(f)
    return new, repeated


def comment_body(f):
    body = f"**{f['severity']}: {f['title']}**\n\n{f['body'].strip()}"
    return body


def outside_body(f, repo, head):
    """The finding, led by a link to where it is, for a comment placed elsewhere."""
    url = f"https://github.com/{repo}/blob/{head}/{f['path']}#L{f['line']}"
    return (f"**{f['severity']}: {f['title']}**\n\nAt [`{f['path']}:{f['line']}`]({url}), outside the diff."
            f"\n\n{f['body'].strip()}")


def file_comment_body(f, repo, head):
    """GitHub gives a file comment no line, so the text and a marker for
    review_threads.py carry it."""
    if not f.get("line"):
        return comment_body(f)
    return f"{outside_body(f, repo, head)}\n\n<!-- breez-review line={f['line']} -->"


def place(findings, valid, repo, head):
    """Split findings into inline comments and the rest. A finding in a file the PR does
    not change goes on its anchor, a changed line, so that it gets a thread."""
    inline, outside = [], []
    for f in findings:
        path, line = f.get("path"), f.get("line")
        start = f.get("start_line")
        anchor, anchor_line = f.get("anchor_path"), f.get("anchor_line")
        if path in valid and line in valid[path] and (start is None or start in valid[path]):
            c = {"path": path, "line": line, "side": "RIGHT", "body": comment_body(f)}
            if start is not None and start < line:
                c.update(start_line=start, start_side="RIGHT")
            inline.append(c)
        elif path and line and path not in valid and anchor in valid and anchor_line in valid[anchor]:
            inline.append({"path": anchor, "line": anchor_line, "side": "RIGHT",
                           "body": outside_body(f, repo, head)})
        else:
            outside.append(f)
    return inline, outside


def api(path, payload=None):
    req = urllib.request.Request(
        f"https://api.github.com/{path}",
        data=None if payload is None else json.dumps(payload).encode(),
        method="GET" if payload is None else "POST",
        headers={"Authorization": f"Bearer {os.environ['GH_TOKEN']}",
                 "Accept": "application/vnd.github+json"},
    )
    with urllib.request.urlopen(req) as r:
        return json.load(r)


def post(repo, pr, what, payload):
    api(f"repos/{repo}/pulls/{pr}/{what}", payload)


ISSUE_MARK = re.compile(r"<!-- breez-review issue=([0-9a-f]{12}) -->")


def issue_key(f):
    """Names a finding across runs: the same file and title. Lines move, so they are left out."""
    return hashlib.sha256(f"{f['path']}\n{f['title'].strip().lower()}".encode()).hexdigest()[:12]


def issue_payload(f, repo, pr, head):
    where = f"[`{f['path']}:{f['line']}`](https://github.com/{repo}/blob/{head}/{f['path']}#L{f['line']})"
    body = (f"**{f['severity']}**, found by breez-review on #{pr} in code the PR does not change: {where}."
            f"\n\n{f['body'].strip()}\n\n<!-- breez-review issue={issue_key(f)} -->")
    return {"title": f"Review finding: {f['title'].strip()}", "body": body}


def filed_keys(repo):
    """The finding keys of every issue breez-review filed, open or closed, so a finding
    someone closed is not filed again."""
    keys, page = set(), 1
    while True:
        rows = api(f"repos/{repo}/issues?creator=github-actions%5Bbot%5D&state=all&per_page=100&page={page}")
        keys.update(m.group(1) for r in rows for m in [ISSUE_MARK.search(r.get("body") or "")] if m)
        if len(rows) < 100:
            return keys
        page += 1


def issue_link(url):
    """`url` is None for a finding filed before, and empty in a dry run."""
    if url is None:
        return "already filed as an issue"
    return f"[issue]({url})" if url else "to be filed as an issue"


def file_issues(preexisting, repo, pr, head, filed, create):
    """Files each finding not filed before. Returns (finding, url or None) for the ones
    filed or already filed, and the findings that could not be filed."""
    done, failed = [], []
    for f in preexisting:
        key = issue_key(f)
        if key in filed:
            done.append((f, None))
            continue
        try:
            url = create(issue_payload(f, repo, pr, head))
        except urllib.error.URLError as e:
            print(f"Filing an issue for {f['path']} failed: {e}", file=sys.stderr)
            failed.append(f)
            continue
        filed.add(key)
        done.append((f, url))
    return done, failed


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True)
    ap.add_argument("--pr", required=True)
    ap.add_argument("--repo", required=True)
    ap.add_argument("--head", required=True)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--existing", help="comments already on the PR, from review_threads.py existing")
    ap.add_argument("--version", default="", help="version of the review skill")
    ap.add_argument("--usage", help="Claude Code execution file, for the token line")
    a = ap.parse_args()

    summary = open("review.md").read().rstrip()
    findings = []
    if os.path.exists("findings.json") and os.path.getsize("findings.json"):
        findings = json.load(open("findings.json"))
    findings = [f for f in findings if f.get("severity") != "Nit"]
    existing = []
    if a.existing and os.path.exists(a.existing):
        existing = json.load(open(a.existing))
    findings, repeated = split_duplicates(findings, existing)
    valid = diff_lines(a.base)

    inline, outside = place(findings, valid, a.repo, a.head)

    # Code the PR does not change, and a problem the PR does not cause: it is not this
    # PR's to fix, so it goes to an issue instead of waiting on a person here.
    preexisting = [f for f in outside if f.get("preexisting") is True and f.get("path")
                   and f.get("line") and f.get("path") not in valid]
    outside = [f for f in outside if f not in preexisting]
    issues = []
    if preexisting:
        if a.dry_run:
            issues = [(f, "") for f in preexisting]
        else:
            try:
                filed = filed_keys(a.repo)
            except urllib.error.URLError as e:
                print(f"Listing the filed issues failed: {e}", file=sys.stderr)
                filed = None
            if filed is None:
                outside += preexisting
            else:
                create = lambda p: api(f"repos/{a.repo}/issues", p)["html_url"]
                issues, failed = file_issues(preexisting, a.repo, a.pr, a.head, filed, create)
                outside += failed

    general = [f for f in outside if not f.get("path")]
    outside = [f for f in outside if f.get("path")]

    # A review cannot contain comments on files, so each is posted on its own, and
    # before the summary, which lists the ones GitHub did not take.
    on_file = [f for f in outside if f["path"] in valid]
    file_comments = [{"commit_id": a.head, "path": f["path"], "subject_type": "file",
                      "body": file_comment_body(f, a.repo, a.head)} for f in on_file]
    posted = 0
    for f, c in zip(on_file, file_comments):
        try:
            if not a.dry_run:
                post(a.repo, a.pr, "comments", c)
        except urllib.error.URLError as e:
            print(f"Comment on {f['path']} failed: {e}", file=sys.stderr)
            continue
        outside.remove(f)
        posted += 1
    if general:
        summary += "\n\n### General findings\n\n" + "".join(
            f"- **{f['severity']}: {f['title']}** {f['body'].strip()}\n" for f in general)
    if outside:
        summary += "\n\n### Findings outside the diff\n\n"
        for f in outside:
            where = f.get("path") or "general"
            if f.get("path") and f.get("line"):
                url = f"https://github.com/{a.repo}/blob/{a.head}/{f['path']}#L{f['line']}"
                where = f"[`{f['path']}:{f['line']}`]({url})"
            summary += f"- **{f['severity']}: {f['title']}** ({where}). {f['body'].strip()}\n"
    if general or outside:
        summary += ("\nThe fixer cannot see the findings in this summary. To have one fixed, copy it into a "
                    "comment on a changed line or file, give that a thumbs-up and comment `@claude fix`.\n")

    if issues:
        summary += "\n\n### In code this PR does not change\n\n" + "".join(
            f"- **{f['severity']}: {f['title']}** "
            f"({issue_link(url)})\n" for f, url in issues)

    if repeated:
        summary += "\n\n### Already raised, not repeated\n\n" + "".join(
            f"- **{f['severity']}: {f['title']}** ([{'resolved' if c['resolved'] else 'open'} comment]({c['url']}))\n"
            for f, c in repeated)

    usage = usage_line(a.usage)
    if usage:
        summary += "\n\n" + usage

    # The next re-review reads this marker to review only the commits after it.
    version = f" version={a.version}" if a.version else ""
    summary += f"\n\n<!-- breez-review head={a.head}{version} -->"
    payload = {"commit_id": a.head, "event": "COMMENT", "body": summary, "comments": inline}
    print(f"{len(inline)} inline, {posted} on files, {len(outside)} outside the diff, {len(general)} general, "
          f"{len(issues)} in issues, {len(repeated)} already raised", file=sys.stderr)
    if a.dry_run:
        planned = [issue_payload(f, a.repo, a.pr, a.head) for f, _ in issues]
        print(json.dumps({**payload, "file_comments": file_comments, "issues": planned}, indent=1))
        return

    try:
        post(a.repo, a.pr, "reviews", payload)
    except urllib.error.HTTPError as e:
        # A rejected anchor fails the whole review; fall back to the summary alone so
        # the PR still gets the review, and list the inline findings in it.
        print(f"Review with inline comments failed ({e.code}): {e.read().decode()}", file=sys.stderr)
        extra = "\n\n### Findings\n\n" + "\n".join(
            f"- `{c['path']}:{c['line']}` {c['body'].splitlines()[0]}" for c in inline)
        subprocess.run(["gh", "pr", "comment", a.pr, "--repo", a.repo,
                        "--body", summary + extra], check=True)


if __name__ == "__main__":
    main()
