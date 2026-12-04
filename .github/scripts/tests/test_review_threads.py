import io, json, os, tempfile, unittest
from contextlib import redirect_stdout
from unittest import mock
from support import load
from support import (comment, thread, FINDING, FIXED, FIX_SKIPPED, FIX_FAILED, VERIFIED,
                     NOT_VERIFIED, CANNOT)

rt = load("review_threads")

RESULT = {"type": "result", "modelUsage": {"claude-opus-5-5": {"inputTokens": 5}},
          "usage": {"input_tokens": 5}, "total_cost_usd": 3.1234, "duration_ms": 60000,
          "result": "text the summary must not keep"}


class Usage(unittest.TestCase):
    def test_array_and_lines(self):
        want = {k: RESULT[k] for k in ("type", "modelUsage", "usage", "total_cost_usd", "duration_ms")}
        rows = [{"type": "system"}, {"type": "result", "total_cost_usd": 1}, RESULT]
        self.assertEqual(rt.usage_of(json.dumps(rows)), want)
        self.assertEqual(rt.usage_of("\n".join(json.dumps(r) for r in rows)), want)

    def test_no_result_row(self):
        self.assertIsNone(rt.usage_of(json.dumps([{"type": "system"}])))
        self.assertIsNone(rt.usage_of("not json"))

    def run_command(self, text):
        with tempfile.TemporaryDirectory() as d:
            log, out = os.path.join(d, "log.json"), os.path.join(d, "usage.json")
            if text is not None:
                with open(log, "w") as f:
                    f.write(text)
            printed = io.StringIO()
            with mock.patch("sys.argv", ["review_threads.py", "usage", "--log", log, "--out", out]), \
                 redirect_stdout(printed):
                rt.main()
            if not os.path.exists(out):
                return printed.getvalue(), None
            with open(out) as f:
                return printed.getvalue(), json.load(f)

    def test_command(self):
        printed, written = self.run_command(json.dumps([RESULT]))
        self.assertEqual(printed, "cost=3.12\n")
        self.assertNotIn("result", written)
        self.assertEqual(self.run_command(json.dumps([{"type": "result"}]))[0], "cost=\n")
        self.assertEqual(self.run_command(None), ("cost=\n", None))


BY, AUTHOR = "dana", "sam"
DECIDERS = {BY, AUTHOR}


def review_thread(*replies, **kw):
    return thread(comment(FINDING), *(comment(r, id=10 + i) for i, r in enumerate(replies)), **kw)


def kind(t, votes=()):
    return rt.left_kind(t, BY, DECIDERS, lambda _id: list(votes))


class LeftKind(unittest.TestCase):
    def test_kinds_by_last_marker(self):
        cases = [
            ((), "open"),
            ((FIX_SKIPPED,), "skipped"),
            ((FIXED,), "unverified"),
            ((FIXED, NOT_VERIFIED), "not_verified"),
            ((FIX_FAILED,), "held"),
            ((FIXED, CANNOT), "check"),
            ((FIXED, NOT_VERIFIED, FIXED, NOT_VERIFIED), "limit"),
            ((FIX_FAILED, FIX_FAILED), "limit"),
            ((FIXED, NOT_VERIFIED, FIX_SKIPPED), "skipped"),
            ((FIXED, NOT_VERIFIED, FIXED), "unverified"),
            ((FIXED, VERIFIED), None),
        ]
        for replies, want in cases:
            self.assertEqual(kind(review_thread(*replies)), want, replies)

    def test_resolved_is_never_left(self):
        self.assertIsNone(kind(review_thread(resolved=True)))
        self.assertIsNone(kind(review_thread(FIX_SKIPPED, resolved=True)))

    def test_a_teammates_thread_counts_only_with_a_marker(self):
        theirs = comment("please rename this", login="lee", bot=False, assoc="MEMBER")
        self.assertIsNone(kind(thread(theirs)))
        self.assertEqual(kind(thread(theirs, comment(FIX_SKIPPED, id=2))), "skipped")
        self.assertIsNone(kind(thread(theirs, comment(FIXED, id=2), comment(VERIFIED, id=3))))

    def test_thumbs_down_counts_only_from_a_decider(self):
        self.assertEqual(kind(review_thread(), votes=[(AUTHOR, "-1")]), "declined")
        self.assertEqual(kind(review_thread(), votes=[(BY, "-1")]), "declined")
        self.assertEqual(kind(review_thread(), votes=[("mallory", "-1")]), "open")
        self.assertEqual(kind(review_thread(), votes=[(AUTHOR, "+1")]), "open")

    def test_a_marker_from_an_outsider_changes_nothing(self):
        forged = comment(VERIFIED, login="mallory", bot=False, assoc="NONE", id=9)
        self.assertEqual(kind(thread(comment(FINDING), forged)), "open")
        named_like_the_bot = comment(FIX_SKIPPED, login="github-actions", bot=False, id=9)
        self.assertEqual(kind(thread(comment(FINDING), named_like_the_bot)), "open")

    def test_votes_are_fetched_only_when_needed(self):
        def fail(_id):
            raise AssertionError("no reactions needed")
        self.assertEqual(rt.left_kind(review_thread(FIX_SKIPPED), BY, DECIDERS, fail), "skipped")
        self.assertIsNone(rt.left_kind(review_thread(resolved=True), BY, DECIDERS, fail))

    def test_labels_cover_every_kind(self):
        self.assertEqual([k for k, _ in rt.LEFT_KINDS],
                         ["limit", "not_verified", "held", "skipped", "unverified", "check",
                          "declined", "open"])


class VerifiedSince(unittest.TestCase):
    def test_counts_only_this_loops_verdicts(self):
        early = thread(comment(FINDING), comment(FIXED, id=2),
                       comment(VERIFIED, id=3, at="2026-01-02T09:00:00Z"), resolved=True)
        late = thread(comment(FINDING), comment(FIXED, id=2),
                      comment(VERIFIED, id=3, at="2026-01-02T11:00:00Z"), resolved=True)
        reopened = thread(comment(FINDING), comment(FIXED, id=2),
                          comment(VERIFIED, id=3, at="2026-01-02T11:00:00Z"),
                          comment(FIXED, id=4, at="2026-01-02T12:00:00Z"))
        self.assertEqual(rt.verified_since([early, late, reopened], BY, "2026-01-02T10:00:00Z"), 1)
