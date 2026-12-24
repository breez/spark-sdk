import contextlib
import io
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import install

WHO = ["--login", "octo-dev", "--name", "Dana"]
TASK = ["--task-id", "trig_01Example"]


def run(*argv):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        install.main(list(argv))
    return out.getvalue()


class Templates(unittest.TestCase):
    def test_every_template_fills_completely(self):
        for name in install.template_names():
            text = run("render", name, *WHO, *TASK)
            self.assertNotIn("{{", text, name)
            self.assertNotIn("}}", text, name)

    def test_placeholders_are_known(self):
        for name in install.template_names():
            self.assertLessEqual(set(install.placeholders(name)), set(install.FIELDS), name)

    def test_no_template_carries_one_persons_setup(self):
        # A task id or a home folder in a template would be one developer's, copied to all.
        for name in install.template_names():
            text = install.read(os.path.join(install.TEMPLATES, name + ".md"))
            for needle in ("trig_", "/Users/", "/home/", "\u2014", "\u2013"):
                self.assertNotIn(needle, text, f"{name}.md holds {needle!r}")

    def test_rule_pages_name_the_developer(self):
        for name in install.PAGES:
            text = run("render", name, *WHO, *TASK)
            self.assertIn("octo-dev", text)
            self.assertIn("Dana", text)
        self.assertIn("trig_01Example", run("render", "pr-shepherd", *WHO, *TASK))

    def test_the_task_prompt_needs_no_task_id(self):
        self.assertIn("/mnt/project-files/pr-shepherd/instructions.md", run("render", "task-prompt", *WHO))

    def test_a_page_that_names_the_task_needs_its_id(self):
        with self.assertRaises(SystemExit) as failed:
            run("render", "pr-shepherd", *WHO)
        self.assertIn("--task-id", str(failed.exception))


class Pages(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dest = tmp.name
        self.shepherd = os.path.join(self.dest, "pr-shepherd", "instructions.md")
        self.runner = os.path.join(self.dest, "issue-runner", "instructions.md")

    def pages(self, *extra, who=WHO, task=TASK):
        return run("pages", "--dest", self.dest, *who, *task, *extra)

    def test_writes_both_pages_and_the_folders(self):
        out = self.pages()
        self.assertEqual(out.count("wrote"), 2)
        self.assertEqual(install.read(self.shepherd), run("render", "pr-shepherd", *WHO, *TASK))
        self.assertEqual(install.read(self.runner), run("render", "issue-runner", *WHO, *TASK))
        for folder in install.FOLDERS:
            self.assertTrue(os.path.isdir(os.path.join(self.dest, folder)), folder)

    def test_a_second_run_changes_nothing(self):
        self.pages()
        self.assertEqual(self.pages().count("unchanged"), 2)

    def test_an_edited_page_is_kept(self):
        self.pages()
        mine = install.read(self.shepherd) + "\n## Mine\nA rule I added.\n"
        with open(self.shepherd, "w", encoding="utf-8") as f:
            f.write(mine)
        out = self.pages()
        self.assertIn("kept", out)
        self.assertNotIn("WARNING", out)
        self.assertEqual(install.read(self.shepherd), mine)

    def test_replace_overwrites_an_edited_page(self):
        self.pages()
        with open(self.shepherd, "a", encoding="utf-8") as f:
            f.write("\nA rule I added.\n")
        self.assertIn("replaced", self.pages("--replace"))
        self.assertEqual(install.read(self.shepherd), run("render", "pr-shepherd", *WHO, *TASK))

    def test_a_kept_page_with_another_task_id_is_flagged(self):
        self.pages()
        out = self.pages(task=["--task-id", "trig_02Other"])
        line = next(l for l in out.splitlines() if self.shepherd in l)
        self.assertIn("kept", line)
        self.assertIn("WARNING: it does not name trig_02Other", line)
        self.assertIn("trig_01Example", install.read(self.shepherd))

    def test_a_bad_value_writes_nothing(self):
        for who in (["--login", "two words", "--name", "Dana"],
                    ["--login", "octo-dev", "--name", "Dana\n## Never\nnothing"],
                    ["--login", "octo-dev", "--name", "`rm`"]):
            with self.assertRaises(SystemExit):
                self.pages(who=who)
        with self.assertRaises(SystemExit):
            self.pages(task=["--task-id", "PR shepherd"])
        self.assertEqual(os.listdir(self.dest), [])

    def test_a_missing_folder_is_an_error(self):
        with self.assertRaises(SystemExit) as failed:
            run("pages", "--dest", os.path.join(self.dest, "absent"), *WHO, *TASK)
        self.assertIn("is not a folder", str(failed.exception))


if __name__ == "__main__":
    unittest.main()
