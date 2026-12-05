#!/usr/bin/env python3
"""Write an issue to <out>/issue.json for the triage reader, and print only the file's path.

fetch_issue.py <n> --out <dir> [--repo breez/spark-sdk] [--as-of <iso time>]

With --as-of the issue is as it was at that time: the body of the last edit before it, and
only the comments written before it. Comments are taken as they read now.

The issue and its comments come from the REST API. Only --as-of needs GraphQL, for the
body's edit history. Claude Code cloud sessions cannot reach GraphQL, so --as-of fails there
and writes nothing: a body from after the cut would pass for the body at the cut.
"""
import argparse
import json
import os
import subprocess
import sys

MEMBERS = {"OWNER", "MEMBER", "COLLABORATOR"}
EDITS = """query($owner:String!,$name:String!,$n:Int!){repository(owner:$owner,name:$name){issue(number:$n){
 userContentEdits(first:100){nodes{editedAt diff}}}}}"""
PAGE = 100


def gh(*args):
    return json.loads(subprocess.run(["gh", "api", *args], check=True, capture_output=True, text=True).stdout)


def login(user):
    return (user or {}).get("login")


def body_at(body, edits, as_of):
    edits = sorted((e for e in edits if e.get("diff") is not None), key=lambda e: e["editedAt"])
    if as_of is None or not edits:
        return body
    before = [e for e in edits if e["editedAt"] <= as_of]
    return (before[-1] if before else edits[0])["diff"]


def shape(issue, comments, edits, as_of):
    return {
        "number": issue["number"],
        "title": issue["title"],
        "body": body_at(issue.get("body") or "", edits, as_of),
        "author": login(issue.get("user")),
        "author_association": issue["author_association"],
        "member": issue["author_association"] in MEMBERS,
        "labels": [x["name"] for x in issue.get("labels", [])],
        "created_at": issue["created_at"],
        "as_of": as_of,
        "comments": [{"author": login(c.get("user")), "author_association": c["author_association"],
                      "created_at": c["created_at"], "body": c.get("body") or ""}
                     for c in comments if as_of is None or c["created_at"] <= as_of],
    }


def fetch(repo, n):
    """The issue and its comments, or None when the number is not an issue of the repo."""
    try:
        issue = gh(f"repos/{repo}/issues/{n}")
    except subprocess.CalledProcessError as e:
        if "HTTP 404" in e.stderr:
            return None
        raise
    if "pull_request" in issue:
        return None
    comments, page = [], 1
    while True:
        batch = gh(f"repos/{repo}/issues/{n}/comments?per_page={PAGE}&page={page}")
        comments += batch
        if len(batch) < PAGE:
            return issue, comments
        page += 1


def fetch_edits(repo, n):
    owner, name = repo.split("/")
    data = gh("graphql", "-f", f"query={EDITS}", "-f", f"owner={owner}", "-f", f"name={name}", "-F", f"n={n}")
    return data["data"]["repository"]["issue"]["userContentEdits"]["nodes"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("number", type=int)
    ap.add_argument("--out", required=True)
    ap.add_argument("--repo", default="breez/spark-sdk")
    ap.add_argument("--as-of")
    a = ap.parse_args()
    try:
        found = fetch(a.repo, a.number)
        edits = fetch_edits(a.repo, a.number) if a.as_of and found else []
    except subprocess.CalledProcessError as e:
        print(f"could not fetch issue {a.number} of {a.repo}: {e.stderr.strip()[:300]}", file=sys.stderr)
        return 1
    if found is None:
        print(f"no issue {a.number} in {a.repo}", file=sys.stderr)
        return 1
    os.makedirs(a.out, exist_ok=True)
    path = os.path.join(os.path.abspath(a.out), "issue.json")
    with open(path, "w") as f:
        json.dump(shape(*found, edits, a.as_of), f, indent=1, ensure_ascii=False)
    print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
