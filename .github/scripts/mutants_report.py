#!/usr/bin/env python3
"""Write the outcome of cargo-mutants runs as Markdown, for a job summary.

Reads outcomes.json in each `mutants.out` directory given, one per shard. A directory
without one is a run that tested no mutant.
"""
import argparse
import json
import os
from collections import Counter

KINDS = {"CaughtMutant": "caught", "MissedMutant": "missed", "Timeout": "timeout",
         "Unviable": "unviable"}
COLUMNS = (("missed", "Missed"), ("caught", "Caught"), ("timeout", "Timed out"),
           ("unviable", "Unviable"))
# Past this many, the list of missed mutants starts folded.
FOLD = 20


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


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("dirs", nargs="+", help="mutants.out directories")
    p.add_argument("--link", help="URL that a file path is appended to, such as a blob URL")
    p.add_argument("--stopped", action="store_true",
                   help="a run failed or timed out, so the outcomes may be incomplete")
    args = p.parse_args()
    print(report(mutants(args.dirs), args.link, args.stopped), end="")


if __name__ == "__main__":
    main()
