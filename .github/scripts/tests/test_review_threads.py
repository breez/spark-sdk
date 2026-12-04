import io, json, os, tempfile, unittest
from contextlib import redirect_stdout
from unittest import mock
from support import load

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
