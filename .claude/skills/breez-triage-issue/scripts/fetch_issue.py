#!/usr/bin/env python3
"""Write an issue to <out>/issue.json for the triage reader, and print only the file's path.

fetch_issue.py <n> --out <dir> [--repo breez/spark-sdk] [--as-of <iso time>]

With --as-of the issue is as it was at that time: the body of the last edit before it, and
only the comments written before it. Comments are taken as they read now.
"""
import argparse
import json
import os
import subprocess
import sys

MEMBERS = {"OWNER", "MEMBER", "COLLABORATOR"}
QUERY = """query($owner:String!,$name:String!,$n:Int!){repository(owner:$owner,name:$name){issue(number:$n){
 number title body createdAt author{login} authorAssociation labels(first:50){nodes{name}}
 comments(first:100){nodes{author{login} authorAssociation createdAt body}}
 userContentEdits(first:100){nodes{editedAt diff}}}}}"""


def login(a):
    return (a or {}).get("login")


def body_at(raw, as_of):
    edits = sorted((e for e in raw["userContentEdits"]["nodes"] if e.get("diff") is not None), key=lambda e: e["editedAt"])
    if as_of is None or not edits:
        return raw["body"]
    before = [e for e in edits if e["editedAt"] <= as_of]
    return (before[-1] if before else edits[0])["diff"]


def shape(raw, as_of):
    return {
        "number": raw["number"],
        "title": raw["title"],
        "body": body_at(raw, as_of),
        "author": login(raw["author"]),
        "author_association": raw["authorAssociation"],
        "member": raw["authorAssociation"] in MEMBERS,
        "labels": [x["name"] for x in raw["labels"]["nodes"]],
        "created_at": raw["createdAt"],
        "as_of": as_of,
        "comments": [{"author": login(c["author"]), "author_association": c["authorAssociation"],
                      "created_at": c["createdAt"], "body": c["body"]}
                     for c in raw["comments"]["nodes"] if as_of is None or c["createdAt"] <= as_of],
    }


def fetch(repo, n):
    owner, name = repo.split("/")
    out = subprocess.run(["gh", "api", "graphql", "-f", f"query={QUERY}", "-f", f"owner={owner}", "-f", f"name={name}",
                          "-F", f"n={n}"], check=True, capture_output=True, text=True).stdout
    return json.loads(out)["data"]["repository"]["issue"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("number", type=int)
    ap.add_argument("--out", required=True)
    ap.add_argument("--repo", default="breez/spark-sdk")
    ap.add_argument("--as-of")
    a = ap.parse_args()
    raw = fetch(a.repo, a.number)
    if raw is None:
        print(f"no issue {a.number} in {a.repo}", file=sys.stderr)
        return 1
    os.makedirs(a.out, exist_ok=True)
    path = os.path.join(os.path.abspath(a.out), "issue.json")
    with open(path, "w") as f:
        json.dump(shape(raw, a.as_of), f, indent=1, ensure_ascii=False)
    print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
