import io, json, os, tempfile, unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock
from support import load

mr = load("mutants_report")


def mutant(file, line, text, summary):
    return {"scenario": {"Mutant": {"name": f"{file}:{line}:5: {text}", "file": file,
                                    "span": {"start": {"line": line, "column": 5}}}},
            "summary": summary}


class Report(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name

    def shard(self, name, *outcomes):
        d = os.path.join(self.root, name)
        os.makedirs(d)
        baseline = {"scenario": "Baseline", "summary": "Success"}
        with open(os.path.join(d, "outcomes.json"), "w", encoding="utf-8") as f:
            json.dump({"outcomes": [baseline, *outcomes]}, f)
        return d

    def test_shards_add_up_and_the_file_with_most_missed_comes_first(self):
        one = self.shard("0", mutant("a.rs", 3, "replace f -> u64 with 0", "CaughtMutant"),
                         mutant("b.rs", 9, "replace > with >= in g", "MissedMutant"))
        two = self.shard("1", mutant("b.rs", 2, "delete ! in g", "MissedMutant"),
                         mutant("a.rs", 4, "replace h -> u64 with 1", "Unviable"),
                         mutant("a.rs", 5, "replace k -> u64 with 1", "Timeout"))
        out = mr.report(mr.mutants([one, two]))
        self.assertTrue(out.startswith(
            "5 mutants in 2 files: 2 missed, 1 caught, 1 timed out, 1 unviable.\n"), out)
        self.assertIn("| `b.rs` | 2 | 0 | 0 | 0 |\n| `a.rs` | 0 | 1 | 1 | 1 |", out)
        self.assertIn("- `b.rs:2` `delete ! in g`\n- `b.rs:9` `replace > with >= in g`", out)
        self.assertIn("<details open>", out)

    def test_names_stay_code_and_link_to_the_line(self):
        d = self.shard("0", mutant("src/x.rs", 7, "replace f -> Vec<u64> with vec![`a`]",
                                   "MissedMutant"))
        out = mr.report(mr.mutants([d]), link="https://example.test/blob/abc")
        self.assertIn("- [`src/x.rs:7`](https://example.test/blob/abc/src/x.rs#L7) "
                      "`replace f -> Vec<u64> with vec!['a']`", out)
        self.assertTrue(out.startswith("1 mutant in 1 file: 1 missed.\n"), out)

    def test_a_long_list_starts_folded(self):
        d = self.shard("0", *[mutant("a.rs", i, "delete ! in f", "MissedMutant")
                              for i in range(mr.FOLD + 1)])
        self.assertIn("<details>\n<summary>Missed: no test fails with these changes (21)</summary>",
                      mr.report(mr.mutants([d])))

    def test_nothing_missed_lists_nothing(self):
        d = self.shard("0", mutant("a.rs", 3, "replace f -> u64 with 0", "CaughtMutant"))
        self.assertNotIn("<details", mr.report(mr.mutants([d])))

    def test_a_run_that_found_no_mutant(self):
        empty = os.path.join(self.root, "empty")
        os.makedirs(empty)
        self.assertEqual(mr.mutants([empty, os.path.join(self.root, "missing")]), [])
        self.assertTrue(mr.report([]).startswith("No mutant to test"))

    def failed_baseline(self, name):
        d = os.path.join(self.root, name)
        os.makedirs(d)
        with open(os.path.join(d, "outcomes.json"), "w", encoding="utf-8") as f:
            json.dump({"outcomes": [{"scenario": "Baseline", "summary": "Failure"}]}, f)
        return d

    def test_a_failed_baseline_is_not_an_empty_diff(self):
        d = self.failed_baseline("0")
        out = mr.report(mr.mutants([d]), stopped=True)
        self.assertTrue(out.startswith("The tests fail without any mutant"), out)

    def test_one_failed_baseline_keeps_the_other_shards(self):
        bad = self.failed_baseline("0")
        good = self.shard("1", mutant("a.rs", 3, "replace f -> u64 with 0", "MissedMutant"))
        out = mr.report(mr.mutants([bad, good]))
        self.assertTrue(out.startswith("The tests fail without any mutant in 1 shard, "), out)
        self.assertIn("1 mutant in 1 file: 1 missed.", out)

    def test_a_stopped_run_is_not_an_empty_diff(self):
        missing = os.path.join(self.root, "missing")
        self.assertTrue(mr.report(mr.mutants([missing]), stopped=True)
                        .startswith("cargo-mutants stopped before it tested any mutant"))

    def test_a_stopped_run_says_its_counts_are_partial(self):
        d = self.shard("0", mutant("a.rs", 3, "replace f -> u64 with 0", "CaughtMutant"))
        out = mr.report(mr.mutants([d]), stopped=True)
        self.assertTrue(out.startswith("A run stopped before testing every mutant"), out)
        self.assertIn("1 mutant in 1 file: 1 caught.", out)


HEAD = "a" * 40
RUNS = f"repos/o/r/actions/workflows/mutants.yml/runs?head_sha={HEAD}&event=pull_request&per_page=1"


def run(status="completed", conclusion="success"):
    return {"id": 5, "status": status, "conclusion": conclusion,
            "html_url": "https://example.test/runs/5"}


class ForReview(unittest.TestCase):
    """`for_review` against a fake gh: `runs` are the answers to each run lookup in turn."""

    def fetch(self, runs, job="success", artifacts=None, outcomes=(), wait=30):
        calls, slept, now = [], [], [0]

        def gh(*args):
            calls.append(args)
            if args[1] == RUNS:
                answer = runs.pop(0)
                return json.dumps({"workflow_runs": [answer] if answer else []})
            if args[1] == "repos/o/r/actions/runs/5/jobs":
                jobs = [] if job is None else [{"name": "Changed functions", "conclusion": job}]
                return json.dumps({"jobs": jobs})
            if args[1] == "repos/o/r/actions/runs/5/artifacts":
                return json.dumps({"artifacts": artifacts or []})
            if args[:2] == ("run", "download"):
                self.assertEqual(args[2:7], ("5", "--repo", "o/r", "--name", "mutants-changed"))
                with open(os.path.join(args[8], "outcomes.json"), "w", encoding="utf-8") as f:
                    json.dump({"outcomes": list(outcomes)}, f)
                return ""
            raise AssertionError(args)

        def sleep(seconds):
            slept.append(seconds)
            now[0] += seconds

        with mock.patch.object(mr, "gh", gh):
            found = mr.for_review("o/r", HEAD, wait, sleep=sleep, clock=lambda: now[0])
        return found, slept

    LOGS = [{"name": "mutants-changed", "expired": False}]
    BASELINE = {"scenario": "Baseline", "summary": "Success"}

    def test_no_run_means_the_pr_changes_no_mutated_file(self):
        self.assertEqual(self.fetch([None]), (None, []))

    def test_it_waits_for_the_run_and_lists_what_it_missed(self):
        found, slept = self.fetch(
            [run("queued", None), run("in_progress", None), run()], artifacts=self.LOGS,
            outcomes=[self.BASELINE, mutant("src/a.rs", 9, "replace > with >= in f", "MissedMutant"),
                      mutant("src/a.rs", 3, "replace f -> u64 with 0", "CaughtMutant")])
        self.assertEqual(slept, [60, 60])
        self.assertEqual(found, {"head": HEAD, "run": "https://example.test/runs/5", "state": "done",
                                 "tested": 2, "missed": [{"file": "src/a.rs", "line": 9,
                                                          "mutant": "replace > with >= in f"}]})

    def test_a_run_still_going_after_the_wait_is_unavailable(self):
        found, slept = self.fetch([run("in_progress", None)] * 4, wait=2)
        self.assertEqual(slept, [60, 60])
        self.assertEqual((found["state"], found["reason"]), ("unavailable", "still in_progress after waiting"))
        self.assertNotIn("missed", found)

    def test_no_wait_takes_the_run_as_it_is(self):
        found, slept = self.fetch([run("queued", None)], wait=0)
        self.assertEqual((slept, found["state"]), ([], "unavailable"))

    def test_a_job_that_did_not_run_is_unavailable(self):
        for job, conclusion, why in [("skipped", "success", "skipped"), ("cancelled", "cancelled", "cancelled"),
                                     (None, "action_required", "action_required")]:
            found, _ = self.fetch([run(conclusion=conclusion)], job=job)
            self.assertEqual(found["state"], "unavailable", job)
            self.assertEqual(found["reason"], f"the Changed functions job did not run ({why})")

    def test_no_logs_means_no_mutant_in_the_changed_lines(self):
        found, _ = self.fetch([run()])
        self.assertEqual((found["state"], found["tested"], found["missed"]), ("done", 0, []))

    def test_expired_logs_are_unavailable(self):
        found, _ = self.fetch([run()], artifacts=[{"name": "mutants-changed", "expired": True}])
        self.assertEqual((found["state"], found["reason"]), ("unavailable", "its logs have expired"))

    def test_a_job_that_stopped_early_keeps_what_it_found(self):
        missed = mutant("src/a.rs", 9, "delete ! in f", "MissedMutant")
        found, _ = self.fetch([run(conclusion="failure")], job="failure", artifacts=self.LOGS,
                              outcomes=[self.BASELINE, missed])
        self.assertEqual((found["state"], found["tested"], len(found["missed"])), ("stopped", 1, 1))

    def test_tests_that_fail_without_a_mutant_stop_the_run(self):
        found, _ = self.fetch([run(conclusion="failure")], job="failure", artifacts=self.LOGS,
                              outcomes=[{"scenario": "Baseline", "summary": "Failure"}])
        self.assertEqual((found["state"], found["tested"], found["missed"]), ("stopped", 0, []))


class ForReviewCommand(unittest.TestCase):
    def main(self, *argv):
        with mock.patch("sys.argv", ["mutants_report.py", *argv]), redirect_stdout(io.StringIO()):
            mr.main()

    def test_no_run_leaves_no_file_and_removes_an_old_one(self):
        with tempfile.TemporaryDirectory() as d:
            out = os.path.join(d, "mutants.json")
            with open(out, "w") as f:
                f.write("{}")
            with mock.patch.object(mr, "for_review", return_value=None) as fetch:
                self.main("--for-review", out, "--repo", "o/r", "--head", HEAD, "--wait", "30")
            fetch.assert_called_once_with("o/r", HEAD, 30.0)
            self.assertFalse(os.path.exists(out))

    def test_a_run_is_written(self):
        with tempfile.TemporaryDirectory() as d:
            out = os.path.join(d, "mutants.json")
            found = {"head": HEAD, "run": "u", "state": "done", "tested": 0, "missed": []}
            with mock.patch.object(mr, "for_review", return_value=found):
                self.main("--for-review", out, "--repo", "o/r", "--head", HEAD)
            with open(out) as f:
                self.assertEqual(json.load(f), found)

    def test_it_takes_only_a_full_head_and_no_directories(self):
        for argv in (["--head", "abc"], ["--head", HEAD, "somedir"], ["--head", HEAD.upper()]):
            with self.assertRaises(SystemExit), redirect_stderr(io.StringIO()):
                self.main("--for-review", "x.json", "--repo", "o/r", *argv)

    def test_the_summary_still_needs_a_directory(self):
        with self.assertRaises(SystemExit), redirect_stderr(io.StringIO()):
            self.main()
