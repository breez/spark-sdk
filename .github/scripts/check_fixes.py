#!/usr/bin/env python3
"""Run the repo's Rust checks on the fixer's commits and write the outcome as JSON.

Run from a checkout that has both commits. A check that fails on the fixes is run
again on the PR head: when it fails there too, the fixes are not to blame.
"""
import argparse
import json
import re
import subprocess

CHECKS = ["fmt-check", "cargo-clippy-check", "cargo-test"]
RUST = re.compile(r"(\.rs|\.proto|\.sql|(^|/)Cargo\.(toml|lock)|(^|/)build\.rs)$")
# The fixer may not change how PRs are reviewed, built or checked.
PROTECTED = re.compile(r"^(\.claude/|\.github/|\.cargo/|crates/xtask/|Makefile$|rust-toolchain|CLAUDE\.md$|REVIEW\.md$)")


# Cargo prints these between the errors, and they push the errors out of a short log.
NOISE = re.compile(r"^\s*(Compiling|Checking|Downloading|Downloaded|Building|Fresh|Finished|Running|Updating)\b"
                   r"|^test .* \.\.\. (ok|ignored)")


def excerpt(log, limit=1500):
    lines = [l for l in log.splitlines() if l.strip() and not NOISE.match(l)]
    return "\n".join(lines)[-limit:]


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def run(sha, check):
    git("checkout", "-q", "--force", "--detach", sha)
    p = subprocess.run(["make", check], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                       text=True, errors="replace")
    print(f"make {check} on {sha[:7]}: exit {p.returncode}\n{p.stdout[-4000:]}", flush=True)
    return p.returncode == 0, p.stdout


def check(base, tip):
    files = git("diff", "--name-only", "--no-renames", base, tip).split("\n")[:-1]
    bad = [f for f in files if PROTECTED.match(f)]
    if bad:
        return {"status": "protected", "files": bad}
    unchecked = [f for f in files if not RUST.search(f)]
    if len(unchecked) == len(files):
        return {"status": "unchecked", "files": unchecked}
    already = []
    for c in CHECKS:
        ok, log = run(tip, c)
        if ok:
            continue
        if run(base, c)[0]:
            return {"status": "failed", "check": c, "log": excerpt(log)}
        already.append(c)
    return {"status": "passed", "already_failing": already, "files": unchecked}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", required=True, help="PR head the fixer started from")
    ap.add_argument("--tip", required=True, help="last commit of the fixer")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    result = {"tip": git("rev-parse", a.tip).strip(), **check(a.base, a.tip)}
    json.dump(result, open(a.out, "w"))
    print(result["status"])


if __name__ == "__main__":
    main()
