import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fetch_issue

ISSUE = {
    "number": 9,
    "title": "Balance jumps",
    "body": "third version",
    "created_at": "2026-11-01T10:00:00Z",
    "user": {"login": "someone"},
    "author_association": "NONE",
    "labels": [{"name": "High priority"}],
}
COMMENTS = [
    {"user": {"login": "dev"}, "author_association": "MEMBER", "created_at": "2026-11-02T10:00:00Z", "body": "early"},
    {"user": None, "author_association": "NONE", "created_at": "2026-11-05T10:00:00Z", "body": "late"},
]
EDITS = [
    {"editedAt": "2026-11-04T10:00:00Z", "diff": "third version"},
    {"editedAt": "2026-11-03T10:00:00Z", "diff": "second version"},
    {"editedAt": "2026-11-01T10:00:00Z", "diff": "first version"},
]


class Shape(unittest.TestCase):
    def test_now(self):
        s = fetch_issue.shape(ISSUE, COMMENTS, [], None)
        self.assertEqual(s["body"], "third version")
        self.assertEqual([c["body"] for c in s["comments"]], ["early", "late"])
        self.assertEqual(s["labels"], ["High priority"])
        self.assertEqual(s["author"], "someone")
        self.assertFalse(s["member"])
        self.assertIsNone(s["comments"][1]["author"])

    def test_body_at_a_cut_between_edits(self):
        s = fetch_issue.shape(ISSUE, COMMENTS, EDITS, "2026-11-03T12:00:00Z")
        self.assertEqual(s["body"], "second version")
        self.assertEqual([c["body"] for c in s["comments"]], ["early"])
        self.assertEqual(s["as_of"], "2026-11-03T12:00:00Z")

    def test_body_before_any_edit_is_the_oldest(self):
        self.assertEqual(fetch_issue.shape(ISSUE, COMMENTS, EDITS, "2026-11-01T10:00:00Z")["body"], "first version")

    def test_no_edits_keeps_the_body(self):
        self.assertEqual(fetch_issue.shape(ISSUE, COMMENTS, [], "2026-11-01T11:00:00Z")["body"], "third version")

    def test_empty_body_is_an_empty_string(self):
        self.assertEqual(fetch_issue.shape(dict(ISSUE, body=None), [], [], None)["body"], "")

    def test_member_associations(self):
        for a, want in (("OWNER", True), ("MEMBER", True), ("COLLABORATOR", True), ("CONTRIBUTOR", False), ("NONE", False)):
            self.assertEqual(fetch_issue.shape(dict(ISSUE, author_association=a), [], [], None)["member"], want, a)


def ref(number, body, state="open", created="2026-11-02T10:00:00Z", closed=None, repo="o/r", pr=True, draft=False):
    src = {"number": number, "body": body, "state": state, "created_at": created, "closed_at": closed,
           "user": {"login": "dev"}, "draft": draft, "repository": {"full_name": repo}}
    if pr:
        src["pull_request"] = {}
    return {"event": "cross-referenced", "source": {"issue": src}}


class OpenPrs(unittest.TestCase):
    def test_an_open_pr_that_names_the_issue_counts(self):
        events = [ref(20, "Fixes #9"), ref(21, "Closes: #9\nmore", draft=True), ref(22, "Part of #9"), ref(23, "refs #9")]
        self.assertEqual(fetch_issue.open_prs("o/r", 9, events, None), [
            {"number": 20, "author": "dev", "draft": False}, {"number": 21, "author": "dev", "draft": True},
            {"number": 22, "author": "dev", "draft": False}, {"number": 23, "author": "dev", "draft": False}])

    def test_a_full_reference_counts(self):
        events = [ref(20, "Fixes o/r#9"), ref(21, "Resolves https://github.com/o/r/issues/9")]
        self.assertEqual([p["number"] for p in fetch_issue.open_prs("o/r", 9, events, None)], [20, 21])

    def test_what_does_not_count(self):
        events = [ref(20, "See #9 for background"), ref(21, "Fixes #90"), ref(22, "Fixes #9", state="closed"),
                  ref(23, "Fixes #9", pr=False), ref(24, "Fixes #9", repo="fork/r"), ref(25, None),
                  {"event": "labeled"}, {"event": "cross-referenced", "source": None}]
        self.assertEqual(fetch_issue.open_prs("o/r", 9, events, None), [])

    def test_at_a_cut_it_was_open_then(self):
        events = [ref(20, "Fixes #9", state="closed", closed="2026-11-06T10:00:00Z"),
                  ref(21, "Fixes #9", state="closed", closed="2026-11-03T10:00:00Z"),
                  ref(22, "Fixes #9", created="2026-11-04T10:00:00Z"),
                  ref(23, "Fixes #9", created="2026-11-05T10:00:00Z")]
        got = fetch_issue.open_prs("o/r", 9, events, "2026-11-04T10:00:00Z")
        self.assertEqual([p["number"] for p in got], [20])


def refused(stderr):
    return subprocess.CalledProcessError(1, ["gh"], output="", stderr=stderr)


class Gh:
    """Stands in for fetch_issue.gh: answers REST paths from a table and refuses GraphQL."""

    def __init__(self, answers, edits=None):
        self.answers, self.edits, self.calls = answers, edits, []

    def __call__(self, *args):
        self.calls.append(args[0])
        if args[0] == "graphql":
            if self.edits is None:
                raise refused("gh: GitHub GraphQL is not available (HTTP 403)")
            return {"data": {"repository": {"issue": {"userContentEdits": {"nodes": self.edits}}}}}
        if args[0] not in self.answers:
            raise refused("gh: Not Found (HTTP 404)")
        return self.answers[args[0]]


def run(argv, gh):
    out, err = io.StringIO(), io.StringIO()
    with mock.patch.object(fetch_issue, "gh", gh), mock.patch.object(sys, "argv", ["fetch_issue.py"] + argv), \
            redirect_stdout(out), redirect_stderr(err):
        code = fetch_issue.main()
    return code, out.getvalue(), err.getvalue()


class Fetch(unittest.TestCase):
    REST = {"repos/o/r/issues/9": ISSUE, "repos/o/r/issues/9/comments?per_page=100&page=1": COMMENTS,
            "repos/o/r/issues/9/timeline?per_page=100&page=1": []}

    def test_reads_the_issue_without_graphql(self):
        gh = Gh(self.REST)
        with tempfile.TemporaryDirectory() as d:
            code, out, _ = run(["9", "--repo", "o/r", "--out", d], gh)
            self.assertEqual((code, out.strip()), (0, os.path.join(os.path.realpath(d), "issue.json")))
            with open(os.path.join(d, "issue.json")) as f:
                self.assertEqual(json.load(f), fetch_issue.shape(ISSUE, COMMENTS, [], None))
        self.assertNotIn("graphql", gh.calls)

    def test_reads_every_page_of_comments(self):
        full = [dict(COMMENTS[0], body=str(i)) for i in range(100)]
        gh = Gh(dict(self.REST, **{"repos/o/r/issues/9/comments?per_page=100&page=1": full,
                                   "repos/o/r/issues/9/comments?per_page=100&page=2": COMMENTS}))
        with mock.patch.object(fetch_issue, "gh", gh):
            self.assertEqual(len(fetch_issue.fetch("o/r", 9)[1]), 102)

    def test_writes_the_open_prs_from_the_timeline(self):
        gh = Gh(dict(self.REST, **{"repos/o/r/issues/9/timeline?per_page=100&page=1": [ref(20, "Fixes #9")]}))
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(run(["9", "--repo", "o/r", "--out", d], gh)[0], 0)
            with open(os.path.join(d, "issue.json")) as f:
                self.assertEqual(json.load(f)["open_prs"], [{"number": 20, "author": "dev", "draft": False}])

    def test_a_missing_number_and_a_pull_request_are_not_issues(self):
        pr = {"repos/o/r/issues/9": dict(ISSUE, pull_request={})}
        for gh in (Gh({}), Gh(pr)):
            with tempfile.TemporaryDirectory() as d:
                code, out, err = run(["9", "--repo", "o/r", "--out", d], gh)
                self.assertEqual((code, out), (1, ""))
                self.assertIn("no issue 9", err)
                self.assertEqual(os.listdir(d), [])

    def test_as_of_takes_the_body_from_the_edit_history(self):
        with tempfile.TemporaryDirectory() as d:
            code, _, _ = run(["9", "--repo", "o/r", "--out", d, "--as-of", "2026-11-03T12:00:00Z"], Gh(self.REST, EDITS))
            self.assertEqual(code, 0)
            with open(os.path.join(d, "issue.json")) as f:
                self.assertEqual(json.load(f)["body"], "second version")

    def test_as_of_without_graphql_fails_and_writes_nothing(self):
        with tempfile.TemporaryDirectory() as d:
            code, out, err = run(["9", "--repo", "o/r", "--out", d, "--as-of", "2026-11-03T12:00:00Z"], Gh(self.REST))
            self.assertEqual((code, out), (1, ""))
            self.assertIn("GraphQL", err)
            self.assertEqual(os.listdir(d), [])


if __name__ == "__main__":
    unittest.main()
