import unittest
from support import load

pr = load("post_review")

VALID = {"crates/core/src/models.rs": {10, 11, 12}}
REPO, HEAD = "breez/spark-sdk", "a" * 40


def finding(**kw):
    return {"severity": "Should-fix", "title": "t", "body": "**Fix:** f", **kw}


class Place(unittest.TestCase):
    def test_a_finding_on_a_changed_line_goes_inline(self):
        inline, outside = pr.place([finding(path="crates/core/src/models.rs", line=11)], VALID, REPO, HEAD)
        self.assertEqual([(c["path"], c["line"]) for c in inline], [("crates/core/src/models.rs", 11)])
        self.assertEqual(outside, [])

    def test_a_finding_in_an_unchanged_file_goes_on_its_anchor(self):
        f = finding(path="regtest/local/README.md", line=47,
                    anchor_path="crates/core/src/models.rs", anchor_line=12)
        inline, outside = pr.place([f], VALID, REPO, HEAD)
        self.assertEqual(outside, [])
        self.assertEqual((inline[0]["path"], inline[0]["line"]), ("crates/core/src/models.rs", 12))
        body = inline[0]["body"]
        self.assertTrue(body.startswith("**Should-fix: t**\n\nAt [`regtest/local/README.md:47`]"))
        self.assertIn(f"/blob/{HEAD}/regtest/local/README.md#L47", body)
        self.assertIn("**Fix:** f", body)

    def test_an_anchor_off_the_diff_leaves_the_finding_in_the_summary(self):
        f = finding(path="regtest/local/README.md", line=47,
                    anchor_path="crates/core/src/models.rs", anchor_line=99)
        self.assertEqual(pr.place([f], VALID, REPO, HEAD), ([], [f]))

    def test_without_an_anchor_the_finding_stays_in_the_summary(self):
        f = finding(path="regtest/local/README.md", line=47)
        self.assertEqual(pr.place([f], VALID, REPO, HEAD), ([], [f]))

    def test_an_anchor_does_not_move_a_finding_off_a_changed_file(self):
        f = finding(path="crates/core/src/models.rs", line=40,
                    anchor_path="crates/core/src/models.rs", anchor_line=10)
        self.assertEqual(pr.place([f], VALID, REPO, HEAD), ([], [f]))



class FileIssues(unittest.TestCase):
    F = finding(path="crates/core/src/helpers.rs", line=110, title="Payment reported failed")

    def test_files_a_new_finding_once(self):
        made, filed = [], set()
        create = lambda p: made.append(p) or "https://example.test/issues/9"
        done, failed = pr.file_issues([self.F, dict(self.F, line=120)], REPO, 1408, HEAD, filed, create)
        self.assertEqual(len(made), 1)
        self.assertEqual(made[0]["title"], "Review finding: Payment reported failed")
        self.assertIn(f"<!-- breez-review issue={pr.issue_key(self.F)} -->", made[0]["body"])
        self.assertIn("#1408", made[0]["body"])
        self.assertEqual([u for _, u in done], ["https://example.test/issues/9", None])
        self.assertEqual(failed, [])

    def test_a_finding_filed_before_is_not_filed_again(self):
        def create(p):
            raise AssertionError("filed again")
        done, _ = pr.file_issues([self.F], REPO, 1408, HEAD, {pr.issue_key(self.F)}, create)
        self.assertEqual(done, [(self.F, None)])

    def test_a_failed_filing_is_returned(self):
        def create(p):
            raise pr.urllib.error.URLError("down")
        self.assertEqual(pr.file_issues([self.F], REPO, 1408, HEAD, set(), create), ([], [self.F]))

    def test_the_key_ignores_the_line_and_case(self):
        self.assertEqual(pr.issue_key(self.F), pr.issue_key(dict(self.F, line=1, title="payment REPORTED failed")))
        self.assertNotEqual(pr.issue_key(self.F), pr.issue_key(dict(self.F, path="other.rs")))


if __name__ == "__main__":
    unittest.main()
