import json, os, tempfile, unittest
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

    def test_a_failed_baseline_is_not_an_empty_diff(self):
        d = os.path.join(self.root, "0")
        os.makedirs(d)
        with open(os.path.join(d, "outcomes.json"), "w", encoding="utf-8") as f:
            json.dump({"outcomes": [{"scenario": "Baseline", "summary": "Failure"}]}, f)
        self.assertTrue(mr.report(mr.mutants([d])).startswith("The tests fail without any mutant"))
