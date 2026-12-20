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




if __name__ == "__main__":
    unittest.main()
