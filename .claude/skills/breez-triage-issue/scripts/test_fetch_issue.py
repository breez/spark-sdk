import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fetch_issue

RAW = {
    "number": 9,
    "title": "Balance jumps",
    "body": "third version",
    "createdAt": "2026-11-01T10:00:00Z",
    "author": {"login": "someone"},
    "authorAssociation": "NONE",
    "labels": {"nodes": [{"name": "High priority"}]},
    "comments": {"nodes": [
        {"author": {"login": "dev"}, "authorAssociation": "MEMBER", "createdAt": "2026-11-02T10:00:00Z", "body": "early"},
        {"author": None, "authorAssociation": "NONE", "createdAt": "2026-11-05T10:00:00Z", "body": "late"},
    ]},
    "userContentEdits": {"nodes": [
        {"editedAt": "2026-11-04T10:00:00Z", "diff": "third version"},
        {"editedAt": "2026-11-03T10:00:00Z", "diff": "second version"},
        {"editedAt": "2026-11-01T10:00:00Z", "diff": "first version"},
    ]},
}


class Shape(unittest.TestCase):
    def test_now(self):
        s = fetch_issue.shape(RAW, None)
        self.assertEqual(s["body"], "third version")
        self.assertEqual([c["body"] for c in s["comments"]], ["early", "late"])
        self.assertEqual(s["labels"], ["High priority"])
        self.assertEqual(s["author"], "someone")
        self.assertFalse(s["member"])
        self.assertIsNone(s["comments"][1]["author"])

    def test_body_at_a_cut_between_edits(self):
        s = fetch_issue.shape(RAW, "2026-11-03T12:00:00Z")
        self.assertEqual(s["body"], "second version")
        self.assertEqual([c["body"] for c in s["comments"]], ["early"])
        self.assertEqual(s["as_of"], "2026-11-03T12:00:00Z")

    def test_body_before_any_edit_is_the_oldest(self):
        self.assertEqual(fetch_issue.shape(RAW, "2026-11-01T10:00:00Z")["body"], "first version")

    def test_no_edits_keeps_the_body(self):
        raw = dict(RAW, userContentEdits={"nodes": []})
        self.assertEqual(fetch_issue.shape(raw, "2026-11-01T11:00:00Z")["body"], "third version")

    def test_member_associations(self):
        for a, want in (("OWNER", True), ("MEMBER", True), ("COLLABORATOR", True), ("CONTRIBUTOR", False), ("NONE", False)):
            self.assertEqual(fetch_issue.shape(dict(RAW, authorAssociation=a), None)["member"], want, a)


if __name__ == "__main__":
    unittest.main()
