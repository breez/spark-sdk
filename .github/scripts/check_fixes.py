#!/usr/bin/env python3
"""Run the repo's Rust checks on the fixer's commits and write the outcome as JSON.

Run from a checkout that has both commits. A check that fails on the fixes is run
again on the PR head: when it fails there too, the fixes are not to blame.

protected: names the protected files among a PR's files, read from stdin. It needs
no checkout.
"""
import argparse
import json
import re
import subprocess
import sys

# One CI job each: both need a full build, and together they are slow and large.
JOBS = ("lint", "test")
# Tests that start a database container take almost all the time of the test suite, and
# the feature passes almost all of clippy's. Each runs only for the code it covers.
STORES = r"^crates/spark/src/(tree/(store|tests)|token/(store|tests)|session_store)"
DATABASE_TESTS = {
    "spark-mysql": rf"^crates/spark-mysql/|{STORES}",
    "spark-postgres": rf"^crates/spark-postgres/|{STORES}",
    "breez-sdk-spark": r"^crates/breez-sdk/core/src/persist/|^crates/spark-(mysql|postgres)/",
    "sspd": r"^crates/spark-service-provider/.*(postgres|store|migration)",
    "lnurl": r"^crates/breez-sdk/lnurl/|^crates/spark-postgres/",
}
# A change here can break anything, so it gets every check.
EVERYTHING = re.compile(r"(^|/)(Cargo\.(toml|lock)|build\.rs)$|\.(proto|sql)$"
                        r"|^crates/(macros|utils|platform-utils|test-databases)/")
# `browser-tests` is for wasm, which is not built here, and the workspace builds `uniffi`.
FEATURE = re.compile(r'feature\s*=\s*"(?!browser-tests"|uniffi")')
WORKSPACE = "--workspace --exclude breez-sdk-spark-wasm"
SKIP = "--skip postgres --skip mysql --skip domain_aliases --skip webhooks::background"
RUST = re.compile(r"(\.rs|\.proto|\.sql|(^|/)Cargo\.(toml|lock)|(^|/)build\.rs)$")
# The fixer may not change how PRs are reviewed, built or checked.
PROTECTED = re.compile(r"^(\.claude/|\.github/|\.cargo/|crates/xtask/|Makefile$|rust-toolchain|CLAUDE\.md$|REVIEW\.md$|docs/dev/)")
INCOMPLETE = "more files than GitHub lists"


# Cargo prints these between the errors, and they push the errors out of a short log.
NOISE = re.compile(r"^\s*(Compiling|Checking|Downloading|Downloaded|Building|Fresh|Finished|Running|Updating)\b"
                   r"|^test .* \.\.\. (ok|ignored)")


def excerpt(log, limit=1500):
    lines = [l for l in log.splitlines() if l.strip() and not NOISE.match(l)]
    return "\n".join(lines)[-limit:]


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def plan(job, files, source, base):
    """The commands for a job, and what they leave out. Clippy counts new code from
    `base`, so the stricter lints judge only the fixer's lines."""
    everything = any(EVERYTHING.search(f) for f in files)
    if job == "lint":
        clippy = f"cargo xtask clippy --base {base}"
        if everything or FEATURE.search(source):
            return ["make fmt-check", clippy], []
        return (["make fmt-check", f"{clippy} --no-feature-passes"],
                ["clippy on feature combinations"])
    if everything:
        return ["make cargo-test"], []
    cmds = [f"cargo test --no-fail-fast {WORKSPACE} --exclude spark-itest --exclude breez-sdk-itest"
            f" --exclude spark-mysql --exclude spark-postgres -- {SKIP}"]
    wanted = [p for p, r in DATABASE_TESTS.items() if any(re.search(r, f) for f in files)]
    cmds += [f"cargo test --no-fail-fast -p {p}" for p in wanted]
    if any(f.startswith("crates/spark/") for f in files):
        cmds.append("cargo test --no-fail-fast -p spark --features test-arbitrary-precision")
    left = [p for p in DATABASE_TESTS if p not in wanted]
    return cmds, ["database tests of " + ", ".join(left)] if left else []


def run(sha, check):
    git("checkout", "-q", "--force", "--detach", sha)
    p = subprocess.run(check.split(), stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                       text=True, errors="replace")
    print(f"{check} on {sha[:7]}: exit {p.returncode}\n{p.stdout[-4000:]}", flush=True)
    return p.returncode == 0, p.stdout


def rules(base, tip):
    """The repository rules on what the fixer added, as a failed outcome. None when they
    hold, or when they fail at `base` too: the fixer did not break them."""
    c = f"cargo xtask check-rules --base {base}"
    ok, log = run(tip, c)
    if ok or not run(base, c)[0]:
        return None
    return {"status": "failed", "check": c, "log": excerpt(log)}


def check(base, tip, job):
    files = git("diff", "--name-only", "--no-renames", base, tip).split("\n")[:-1]
    bad = [f for f in files if PROTECTED.match(f)]
    if bad:
        return {"status": "protected", "files": bad}
    # The rules cover docs and scripts too, so they run before the Rust-only early return.
    if job == "lint" and (broken := rules(base, tip)):
        return broken
    unchecked = [f for f in files if not RUST.search(f)]
    if len(unchecked) == len(files):
        return {"status": "unchecked", "files": unchecked}
    # The changed functions in full, so a feature gate on one of them is seen.
    source = git("diff", "--no-renames", "--function-context", base, tip, "--", "*.rs")
    checks, skipped = plan(job, files, source, base)
    already = []
    for c in checks:
        ok, log = run(tip, c)
        if ok:
            continue
        if run(base, c)[0]:
            return {"status": "failed", "check": c, "log": excerpt(log)}
        already.append(c)
    return {"status": "passed", "already_failing": already, "files": unchecked,
            "ran": checks, "skipped": skipped}


def protected_files(rows, total=None, limit=20):
    """The protected names among `[name, previous name]` rows, at most `limit`. A list
    shorter than the PR's `total` counts as protected: a file it leaves out may be."""
    names = sorted({n for row in rows for n in row if n and PROTECTED.match(n)})
    if total is not None and total > len(rows):
        names.insert(0, INCOMPLETE)
    return names[:limit]


def combine(outs, tip):
    """One outcome from every job's. A job whose outcome is missing, or is about another
    commit, is an error: it must never read as a pass."""
    results = []
    for job in JOBS:
        r = json.load(open(f"{outs}/{job}.json"))
        if r["tip"] != tip:
            raise SystemExit(f"the {job} job checked {r['tip']}, not {tip}")
        results.append(r)
    for status in ("protected", "failed"):
        for r in results:
            if r["status"] == status:
                return r
    if all(r["status"] == "unchecked" for r in results):
        return results[0]
    if any(r["status"] != "passed" for r in results):
        raise SystemExit("unexpected check status")
    merged = {k: [x for r in results for x in r[k]] for k in ("already_failing", "ran", "skipped")}
    return {**results[0], **merged}


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run")
    r.add_argument("--job", choices=JOBS, required=True)
    r.add_argument("--base", required=True, help="PR head the fixer started from")
    c = sub.add_parser("combine")
    c.add_argument("--outs", required=True, help="directory with one <job>.json per job")
    for x in (r, c):
        x.add_argument("--tip", required=True, help="last commit of the fixer")
        x.add_argument("--out", required=True)
    p = sub.add_parser("protected", help="reads one JSON [name, previous name] per line")
    p.add_argument("--total", type=int, help="number of files the PR changes")
    a = ap.parse_args()
    if a.cmd == "protected":
        rows = [json.loads(line) for line in sys.stdin if line.strip()]
        print(json.dumps(protected_files(rows, a.total)))
        return
    tip = git("rev-parse", a.tip).strip()
    if a.cmd == "run":
        result = {"tip": tip, **check(a.base, tip, a.job)}
    else:
        result = combine(a.outs, tip)
    json.dump(result, open(a.out, "w"))
    print(result["status"])


if __name__ == "__main__":
    main()
