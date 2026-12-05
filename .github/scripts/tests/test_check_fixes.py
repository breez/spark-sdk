import io, json, unittest
from contextlib import redirect_stdout
from unittest import mock
from support import load

cf = load("check_fixes")


class ProtectedFiles(unittest.TestCase):
    def test_names_the_protected_files(self):
        rows = [["crates/spark/src/lib.rs", None], [".github/workflows/ci.yaml", None],
                ["CLAUDE.md", None], ["docs/CLAUDE.md", None], [".claude/skills/x/SKILL.md", None],
                ["docs/dev/review.md", None], ["docs/developers.md", None]]
        self.assertEqual(cf.protected_files(rows),
                         [".claude/skills/x/SKILL.md", ".github/workflows/ci.yaml", "CLAUDE.md",
                          "docs/dev/review.md"])

    def test_a_rename_out_of_a_protected_path_counts(self):
        self.assertEqual(cf.protected_files([["notes/old.md", "REVIEW.md"]]), ["REVIEW.md"])

    def test_nothing_protected(self):
        self.assertEqual(cf.protected_files([["a.rs", None]], total=1), [])

    def test_an_incomplete_list_counts_as_protected(self):
        self.assertEqual(cf.protected_files([["a.rs", None]], total=3001), [cf.INCOMPLETE])

    def test_limit(self):
        rows = [[f".github/{i:02}.yml", None] for i in range(30)]
        self.assertEqual(len(cf.protected_files(rows)), 20)

    def test_command_prints_one_line_of_json(self):
        stdin = io.StringIO('[".cargo/config.toml", null]\n["a.rs", "Makefile"]\n')
        out = io.StringIO()
        with mock.patch("sys.argv", ["check_fixes.py", "protected", "--total", "2"]), \
             mock.patch("sys.stdin", stdin), redirect_stdout(out):
            cf.main()
        self.assertEqual(json.loads(out.getvalue()), [".cargo/config.toml", "Makefile"])
        self.assertEqual(out.getvalue().count("\n"), 1)
