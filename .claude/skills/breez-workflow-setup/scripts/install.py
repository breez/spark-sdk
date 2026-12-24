#!/usr/bin/env python3
"""Write a developer's own copy of the workflow's rule pages, or print one template filled in.

  install.py pages  --login L --name N --task-id T [--dest DIR] [--replace]
  install.py render <template> --login L --name N [--task-id T]

`pages` writes the two rule pages under DIR (default /mnt/project-files) and makes the
folders the rules use. A page that is already there and differs from its template is kept,
because it holds the developer's own corrections; `--replace` overwrites it.
"""
import argparse
import os
import re
import sys

TEMPLATES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "templates")
PAGES = {"pr-shepherd": "pr-shepherd/instructions.md", "issue-runner": "issue-runner/instructions.md"}
FOLDERS = ["pr-shepherd/queue", "issue-runner/claimed"]
PLACEHOLDER = re.compile(r"\{\{([A-Z_]+)\}\}")
# Each placeholder: the flag that fills it, what a value looks like, and how to say so.
# The values end up in pages that later threads follow, so nothing but a plain name gets in.
FIELDS = {
    "LOGIN": ("login", re.compile(r"[A-Za-z0-9][A-Za-z0-9-]{0,38}"), "a GitHub login"),
    "NAME": ("name", re.compile(r"[^\W\d_](?:[^\W\d_]|[ '.-]){0,39}"), "a first name (letters, spaces, . ' -)"),
    "SHEPHERD_TASK_ID": ("task-id", re.compile(r"trig_[A-Za-z0-9]+"), "a scheduled task id that starts with trig_"),
}


def template_names():
    return sorted(f[:-3] for f in os.listdir(TEMPLATES) if f.endswith(".md"))


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def placeholders(template):
    return sorted(set(PLACEHOLDER.findall(read(os.path.join(TEMPLATES, template + ".md")))))


def check(values):
    for key, (flag, pattern, what) in FIELDS.items():
        if values.get(key) is not None and not pattern.fullmatch(values[key]):
            raise SystemExit(f"--{flag}: {values[key]!r} is not {what}")


def render(template, values):
    def fill(match):
        key = match.group(1)
        if key not in FIELDS:
            raise SystemExit(f"{template}.md: unknown placeholder {match.group(0)}")
        if values.get(key) is None:
            raise SystemExit(f"{template}.md needs --{FIELDS[key][0]}")
        return values[key]

    return PLACEHOLDER.sub(fill, read(os.path.join(TEMPLATES, template + ".md")))


def write_pages(dest, values, replace):
    if not os.path.isdir(dest):
        raise SystemExit(f"{dest} is not a folder. Run this in a thread of a project: its shared folder is "
                         "/mnt/project-files.")
    # Every page is rendered before anything is written, so a bad value leaves no half setup.
    rendered = {template: render(template, values) for template in PAGES}
    for folder in FOLDERS:
        os.makedirs(os.path.join(dest, folder), exist_ok=True)
    for template, text in rendered.items():
        path = os.path.join(dest, PAGES[template])
        old = read(path) if os.path.exists(path) else None
        if old == text:
            print(f"unchanged  {path}")
        elif old is not None and not replace:
            missing = [values[key] for key in placeholders(template) if values[key] not in old]
            warning = f" WARNING: it does not name {', '.join(missing)}" if missing else ""
            print(f"kept       {path} differs from the template.{warning}")
        else:
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
            print(f"{'wrote' if old is None else 'replaced':<10} {path}")


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    pages = sub.add_parser("pages", help="write the rule pages")
    pages.add_argument("--dest", default="/mnt/project-files")
    pages.add_argument("--replace", action="store_true")
    one = sub.add_parser("render", help="print one template filled in")
    one.add_argument("template", choices=template_names())
    for p in (pages, one):
        p.add_argument("--login", required=True)
        p.add_argument("--name", required=True)
        p.add_argument("--task-id", required=p is pages)
    args = ap.parse_args(argv)
    values = {"LOGIN": args.login, "NAME": args.name, "SHEPHERD_TASK_ID": args.task_id}
    check(values)
    if args.cmd == "pages":
        write_pages(args.dest, values, args.replace)
    else:
        sys.stdout.write(render(args.template, values))


if __name__ == "__main__":
    main()
