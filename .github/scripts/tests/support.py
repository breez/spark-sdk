import importlib
import json
import os
import subprocess
import sys
import tempfile

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
SCRIPTS = os.path.join(ROOT, ".github", "scripts")


def load(name):
    """Import one of the workflow scripts."""
    sys.path.insert(0, SCRIPTS)
    return importlib.import_module(name)


def step(workflow, job, name):
    """The step named `name` of `job` in .github/workflows/<workflow>."""
    import yaml
    with open(os.path.join(ROOT, ".github", "workflows", workflow), encoding="utf-8") as f:
        steps = yaml.safe_load(f)["jobs"][job]["steps"]
    found = [s for s in steps if s.get("name") == name]
    if len(found) != 1:
        raise KeyError(f"{workflow}: {len(found)} steps named {name!r} in {job}")
    return found[0]


# Calls go to a file, so that a script the step runs, which calls gh itself, records too.
FAKE_GH = """#!{python} -I
import json, subprocess, sys
args = sys.argv[1:]
out = {out!r}
if isinstance(out, dict):
    joined = " ".join(args)
    out = next((v for k, v in out.items() if k in joined), "")
if not isinstance(out, str):
    out = json.dumps(out)
    if "--jq" in args:
        out = subprocess.run(["jq", "-rc", args[args.index("--jq") + 1]], input=out,
                             stdout=subprocess.PIPE, check=True, text=True).stdout
with open({calls!r}, "a") as f:
    f.write(json.dumps(args) + "\\n")
sys.stdout.write(out)
"""


def run_step(script, env, cwd=None, gh_out="", calls=None):
    """Run a step's script as GitHub does, with `env` only and a fake `gh`.
    `gh_out` is what it prints, or a dict from a part of its arguments to that. A value
    there that is not a string is the API's JSON, which `--jq` filters with the real jq.
    Returns the exit code and what the script wrote to GITHUB_OUTPUT."""
    with tempfile.TemporaryDirectory() as d:
        bin_dir, output, log = os.path.join(d, "bin"), os.path.join(d, "output"), os.path.join(d, "calls")
        os.mkdir(bin_dir)
        gh = os.path.join(bin_dir, "gh")
        with open(gh, "w", encoding="utf-8") as f:
            f.write(FAKE_GH.format(python=sys.executable, out=gh_out, calls=log))
        os.chmod(gh, 0o755)
        path = os.path.join(d, "step.sh")
        with open(path, "w", encoding="utf-8") as f:
            f.write(script)
        open(output, "w").close()
        open(log, "w").close()
        full = {**env, "PATH": bin_dir + os.pathsep + os.environ["PATH"], "GITHUB_OUTPUT": output}
        code = subprocess.run(["bash", "-e", path], env=full, cwd=cwd, capture_output=True).returncode
        with open(output, encoding="utf-8") as f:
            lines = [line.rstrip("\n") for line in f if "=" in line]
        if calls is not None:
            with open(log, encoding="utf-8") as f:
                calls.extend(json.loads(line) for line in f)
    return code, dict(line.split("=", 1) for line in lines)


FINDING = "**Should-fix: A title**\n\nbody"
FIXED = "Fixed. <!-- breez-fix status=fixed sha=" + "a" * 40 + " -->"
FIX_SKIPPED = "Skipped: why. <!-- breez-fix status=skipped -->"
FIX_FAILED = "Not pushed. <!-- breez-fix status=failed -->"
VERIFIED = "Verified: ok. <!-- breez-verify verdict=verified -->"
NOT_VERIFIED = "Not verified: why. <!-- breez-verify verdict=not_verified -->"
CANNOT = "Needs a person to check: why. <!-- breez-verify verdict=cannot_verify -->"


def comment(body, login="github-actions", bot=True, assoc="NONE", at="2026-01-02T00:00:00Z", id=1):
    """A review comment in the shape of review_threads.THREADS."""
    return {"databaseId": id, "body": body, "url": f"https://example.test/c/{id}",
            "authorAssociation": assoc, "createdAt": at,
            "author": {"login": login, "__typename": "Bot" if bot else "User"}}


def thread(*comments, resolved=False, path="a.rs", line=7):
    """A review thread in the shape of review_threads.THREADS."""
    return {"id": "T1", "isResolved": resolved, "isOutdated": False, "path": path, "line": line,
            "subjectType": "LINE", "comments": {"nodes": list(comments)}}
