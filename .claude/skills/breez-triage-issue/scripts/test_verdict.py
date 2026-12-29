import copy
import json
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import verdict

HERE = os.path.dirname(os.path.abspath(__file__))

ISSUE = {
    "number": 7,
    "title": "Parser drops amounts",
    "body": "The parser in `src/parse.rs` reads `1e6` as **None**.\nExpected 1000000.",
    "author": "dev",
    "author_association": "MEMBER",
    "member": True,
    "labels": [],
    "created_at": "2026-11-01T00:00:00Z",
    "as_of": None,
    "comments": [{"author": "other", "author_association": "NONE", "created_at": "2026-11-02T00:00:00Z",
                  "body": "Same on testnet."}],
}

CLEAN = {
    "kind": {"value": "bug", "evidence": ['issue: "reads 1e6 as None"']},
    "done": {"check": "given 1e6, when parsed, then 1000000", "test_file": "src/parse.rs", "runs": "unit",
             "evidence": []},
    "questions": [],
    "assumptions": [],
    "lands": [{"path": "src/parse.rs", "why": "the parser"}],
    "flags": {name: {"value": False, "evidence": []} for name in verdict.FLAGS},
    "outside": [],
    "size": {"value": "small", "files": 1, "why": "one function"},
    "root_cause": {"value": "known", "evidence": ["src/parse.rs:2"]},
}

PLAN = {"question": "New variant or optional field?", "who": "plan", "default": "An optional field, as the parser has",
        "blocks": ["done"], "evidence": ["src/parse.rs:1"]}


class Repo:
    def __enter__(self):
        self.dir = tempfile.TemporaryDirectory()
        os.makedirs(self.dir.name + "/src")
        os.makedirs(self.dir.name + "/docs")
        with open(self.dir.name + "/src/parse.rs", "w") as f:
            f.write("fn parse() {\n    s.parse::<u128>().ok()\n}\n")
        return self.dir.name

    def __exit__(self, *a):
        self.dir.cleanup()


def run(triage, issue=ISSUE):
    with Repo() as repo:
        return verdict.decide(issue, triage, repo)


class Decide(unittest.TestCase):
    def test_clean_is_ready(self):
        r = run(CLEAN)
        self.assertEqual(r["verdict"], "ready")
        self.assertEqual(r["failed"], [])
        self.assertEqual(r["unverified"], [])

    def failing(self, change, condition):
        t = copy.deepcopy(CLEAN)
        change(t)
        r = run(t)
        self.assertEqual(r["verdict"], "needs-person", r)
        self.assertIn(condition, r["failed"])
        self.assertTrue(any(condition in x for x in r["reasons"]), r["reasons"])

    def test_each_condition_fails_alone(self):
        self.failing(lambda t: t["done"].update(runs="itest-faucet"), "done")
        self.failing(lambda t: t["done"].update(check=""), "done")
        self.failing(lambda t: t["outside"].append({"kind": "partner_api", "name": "MoonPay", "evidence": []}),
                     "outside")
        self.failing(lambda t: t["size"].update(value="large"), "size")
        self.failing(lambda t: t["root_cause"].update(value="unknown", evidence=[]), "root_cause")
        for name in verdict.BLOCKING_FLAGS:
            self.failing(lambda t, n=name: t["flags"][n].update(value=True, evidence=["src/parse.rs:1"]),
                         "flag:" + name)

    def test_unknown_blocking_flag_fails(self):
        self.failing(lambda t: t["flags"]["tooling"].update(value=None), "flag:tooling")

    def test_clean_is_low_risk(self):
        r = run(CLEAN)
        self.assertEqual((r["risk"], r["risk_flags"]), ("low", []))

    def test_risk_flag_raises_risk_and_stays_ready(self):
        for name in verdict.RISK_FLAGS:
            t = copy.deepcopy(CLEAN)
            t["flags"][name] = {"value": True, "evidence": ["src/parse.rs:1"]}
            r = run(t)
            self.assertEqual((r["verdict"], r["risk"], r["risk_flags"]), ("ready", "high", [name]), name)

    def test_unknown_risk_flag_is_high_risk(self):
        t = copy.deepcopy(CLEAN)
        t["flags"]["money"]["value"] = None
        r = run(t)
        self.assertEqual((r["verdict"], r["risk"]), ("ready", "high"))

    def test_medium_is_ready_at_any_risk(self):
        t = copy.deepcopy(CLEAN)
        t["size"]["value"] = "medium"
        self.assertEqual(run(t)["verdict"], "ready")
        t["flags"]["money"] = {"value": True, "evidence": ["src/parse.rs:1"]}
        r = run(t)
        self.assertEqual((r["verdict"], r["risk"]), ("ready", "high"))

    def test_large_is_never_ready(self):
        t = copy.deepcopy(CLEAN)
        t["size"]["value"] = "large"
        self.assertIn("size", run(t)["failed"])

    def test_risk_is_set_when_not_ready(self):
        t = copy.deepcopy(CLEAN)
        t["flags"]["money"] = {"value": True, "evidence": ["src/parse.rs:1"]}
        t["size"]["value"] = "large"
        r = run(t)
        self.assertEqual((r["verdict"], r["risk"]), ("needs-person", "high"))

    def docs(self):
        t = copy.deepcopy(CLEAN)
        t["kind"]["value"] = "docs"
        t["root_cause"] = {"value": "n/a", "evidence": []}
        t["done"].update(check="the guide shows SUCCEEDED", runs="manual", test_file="")
        t["lands"] = [{"path": "docs/guide.md", "why": "the page"}]
        return t

    def test_docs_change_needs_no_test(self):
        self.assertEqual(run(self.docs())["verdict"], "ready")

    def test_docs_change_still_needs_a_check(self):
        t = self.docs()
        t["done"]["check"] = ""
        self.assertIn("done", run(t)["failed"])

    def test_docs_issue_that_changes_code_needs_a_test(self):
        t = self.docs()
        t["lands"].append({"path": "src/parse.rs", "why": "the parser"})
        self.assertIn("done", run(t)["failed"])

    def test_sdk_error_alone_does_not_block(self):
        t = copy.deepcopy(CLEAN)
        t["flags"]["sdk_error"] = {"value": True, "evidence": ["src/parse.rs:1"]}
        self.assertEqual(run(t)["verdict"], "ready")

    def test_root_cause_only_matters_for_bugs(self):
        t = copy.deepcopy(CLEAN)
        t["kind"]["value"] = "feature"
        t["root_cause"] = {"value": "n/a", "evidence": []}
        self.assertEqual(run(t)["verdict"], "ready")

    def test_author_question_covering_root_cause_is_needs_info(self):
        t = copy.deepcopy(CLEAN)
        t["root_cause"] = {"value": "unknown", "evidence": []}
        t["questions"] = [{"question": "Which version?", "who": "author", "blocks": ["root_cause"], "evidence": []}]
        r = run(t)
        self.assertEqual(r["verdict"], "needs-info", r)
        self.assertEqual(sorted(r["failed"]), ["questions", "root_cause"])

    def test_team_question_is_needs_person(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{"question": "Reject or round?", "who": "team", "blocks": ["done"], "evidence": []}]
        self.assertEqual(run(t)["verdict"], "needs-person")

    def test_author_question_not_covering_everything_is_needs_person(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{"question": "Which version?", "who": "author", "blocks": [], "evidence": []}]
        t["size"]["value"] = "large"
        self.assertEqual(run(t)["verdict"], "needs-person")

    def test_plan_question_does_not_block(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [dict(PLAN)]
        r = run(t)
        self.assertEqual((r["verdict"], r["failed"], r["plan_questions"]), ("ready", [], [0]))

    def test_plan_question_can_rest_on_the_words_of_the_issue(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [dict(PLAN, evidence=['issue: "reads 1e6 as None"'])]
        r = run(t)
        self.assertEqual((r["verdict"], r["failed"], r["plan_questions"]), ("ready", [], [0]))

    def test_plan_question_without_evidence_or_with_an_outside_dependency_waits_for_the_team(self):
        for change in ({"evidence": []}, {"evidence": ['issue: "rounds up to 2e6"']}, {"evidence": ["src/parse.rs:99"]},
                       {"blocks": ["outside"]}):
            t = copy.deepcopy(CLEAN)
            t["questions"] = [dict(PLAN, **change)]
            r = run(t)
            self.assertEqual((r["verdict"], r["failed"], r["plan_questions"]), ("needs-person", ["questions"], []),
                             change)

    def test_plan_question_next_to_an_author_question_is_needs_info(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [dict(PLAN), {"question": "Which version?", "who": "author", "blocks": [], "evidence": []}]
        r = run(t)
        self.assertEqual((r["verdict"], r["plan_questions"]), ("needs-info", [0]))
        self.assertIn("questions: 1 open question(s)", r["reasons"])

    def test_outside_author_is_needs_person(self):
        issue = dict(ISSUE, author_association="NONE", member=False)
        r = run(CLEAN, issue)
        self.assertEqual(r["verdict"], "needs-person")
        self.assertEqual(r["failed"], ["member"])

    def test_outside_author_is_not_covered_by_questions(self):
        issue = dict(ISSUE, member=False)
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{"question": "Which version?", "who": "author", "blocks": ["member"], "evidence": []}]
        self.assertEqual(run(t, issue)["verdict"], "needs-person")


class Skip(unittest.TestCase):
    TAKEN = dict(ISSUE, open_prs=[{"number": 12, "author": "dev", "draft": True}])
    PARKED = dict(ISSUE, labels=["High priority", "Awaiting spark changes"])

    def test_an_open_pr_skips_a_clean_issue(self):
        r = run(CLEAN, self.TAKEN)
        self.assertEqual((r["verdict"], r["failed"]), ("skip", ["taken"]))
        self.assertEqual(r["reasons"], ["taken: PR #12 by dev is open for it"])

    def test_a_parked_label_skips_a_clean_issue(self):
        r = run(CLEAN, self.PARKED)
        self.assertEqual((r["verdict"], r["failed"]), ("skip", ["parked"]))
        self.assertEqual(r["reasons"], ["parked: labeled Awaiting spark changes"])

    def test_other_labels_do_not_skip(self):
        self.assertEqual(run(CLEAN, dict(ISSUE, labels=["High priority", "Breaking change"]))["verdict"], "ready")

    def test_skip_wins_over_other_failures(self):
        t = copy.deepcopy(CLEAN)
        t["size"]["value"] = "large"
        r = run(t, self.TAKEN)
        self.assertEqual((r["verdict"], r["failed"]), ("skip", ["taken", "size"]))

    def early(self, issue):
        with tempfile.TemporaryDirectory() as d:
            with open(d + "/issue.json", "w") as f:
                json.dump(issue, f)
            p = subprocess.run([sys.executable, "-I", HERE + "/verdict.py", d + "/issue.json", "--early"],
                               capture_output=True, text=True)
            self.assertEqual(p.returncode, 0, p.stderr)
            written = json.load(open(d + "/verdict.json")) if os.path.exists(d + "/verdict.json") else None
            return p.stdout, written

    def test_early_says_nothing_for_an_issue_to_triage(self):
        self.assertEqual(self.early(ISSUE), ("", None))

    def test_early_reports_a_taken_issue_without_a_triage(self):
        out, written = self.early(self.TAKEN)
        self.assertEqual(out.splitlines(), ["#7 Parser drops amounts: not triaged",
                                            "Why: taken: PR #12 by dev is open for it"])
        self.assertEqual((written["verdict"], written["failed"]), ("skip", ["taken"]))


class Evidence(unittest.TestCase):
    def test_quote_matches_across_markdown_and_spacing(self):
        t = copy.deepcopy(CLEAN)
        t["kind"]["evidence"] = ['issue: "reads 1e6   as none. Expected 1000000"', 'issue: "Same on testnet"']
        self.assertEqual(run(t)["unverified"], [])

    def test_made_up_quote_is_unverified(self):
        t = copy.deepcopy(CLEAN)
        t["kind"]["evidence"] = ['issue: "crashes on startup"']
        r = run(t)
        self.assertEqual(r["unverified"], ['issue: "crashes on startup"'])
        self.assertEqual(r["verdict"], "ready")

    def test_line_past_the_end_fails_root_cause(self):
        t = copy.deepcopy(CLEAN)
        t["root_cause"]["evidence"] = ["src/parse.rs:40"]
        r = run(t)
        self.assertIn("src/parse.rs:40", r["unverified"])
        self.assertIn("root_cause", r["failed"])

    def test_line_range_and_missing_file(self):
        t = copy.deepcopy(CLEAN)
        t["root_cause"]["evidence"] = ["src/parse.rs:1-3", "src/nope.rs:1"]
        r = run(t)
        self.assertEqual(r["unverified"], ["src/nope.rs:1"])
        self.assertEqual(r["verdict"], "ready")

    def test_path_outside_the_repo_is_unverified(self):
        t = copy.deepcopy(CLEAN)
        t["root_cause"]["evidence"] = ["../../etc/hosts:1"]
        self.assertIn("root_cause", run(t)["failed"])

    def test_lands_path_must_exist_or_sit_in_an_existing_folder(self):
        t = copy.deepcopy(CLEAN)
        t["lands"].append({"path": "src/new_parse.rs", "why": "new"})
        self.assertEqual(run(t)["verdict"], "ready")
        t["lands"].append({"path": "made/up/thing.rs", "why": "?"})
        r = run(t)
        self.assertIn("size", r["failed"])
        self.assertIn("made/up/thing.rs", r["unverified"])

    def test_no_files_listed_fails_size(self):
        t = copy.deepcopy(CLEAN)
        t["lands"] = []
        self.assertIn("size", run(t)["failed"])

    def test_test_file_folder_must_exist(self):
        t = copy.deepcopy(CLEAN)
        t["done"]["test_file"] = "nowhere/tests.rs"
        self.assertIn("done", run(t)["failed"])

    def test_test_file_may_open_the_folder_of_an_existing_module(self):
        t = copy.deepcopy(CLEAN)
        t["done"]["test_file"] = "src/parse/tests.rs"
        self.assertEqual(run(t)["verdict"], "ready")


class Shape(unittest.TestCase):
    def test_clean_has_no_errors(self):
        self.assertEqual(verdict.check_shape(CLEAN), [])

    def test_missing_and_wrong_values(self):
        t = copy.deepcopy(CLEAN)
        del t["size"]
        t["kind"]["value"] = "epic"
        del t["flags"]["money"]
        t["questions"] = [{"question": "x", "who": "boss", "blocks": "done", "evidence": []}]
        errors = " ".join(verdict.check_shape(t))
        for word in ("size", "kind", "money", "who", "blocks"):
            self.assertIn(word, errors)

    def test_a_decision_is_not_an_outside_dependency(self):
        t = copy.deepcopy(CLEAN)
        t["outside"] = [{"kind": "product_decision", "name": "Reject or round", "evidence": []}]
        self.assertTrue(any(e.startswith("outside:") for e in verdict.check_shape(t)))

    def test_plan_question_needs_a_default(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{k: v for k, v in PLAN.items() if k != "default"}]
        self.assertIn("default", " ".join(verdict.check_shape(t)))
        t["questions"] = [dict(PLAN)]
        self.assertEqual(verdict.check_shape(t), [])

    def test_unknown_block_names_are_ignored(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{"question": "Which version?", "who": "author", "blocks": ["lands", "size"], "evidence": []}]
        t["size"]["value"] = "medium"
        self.assertEqual(verdict.check_shape(t), [])
        self.assertEqual(run(t)["verdict"], "needs-info")

    def test_cli_exits_2_on_bad_shape(self):
        with Repo() as repo, tempfile.TemporaryDirectory() as d:
            with open(d + "/issue.json", "w") as f:
                json.dump(ISSUE, f)
            with open(d + "/triage.json", "w") as f:
                json.dump({"kind": "bug"}, f)
            p = subprocess.run([sys.executable, "-I", HERE + "/verdict.py", d + "/issue.json", d + "/triage.json",
                                "--repo", repo], capture_output=True, text=True)
            self.assertEqual(p.returncode, 2, p.stdout + p.stderr)
            self.assertFalse(os.path.exists(d + "/verdict.json"))

    def test_cli_writes_verdict_and_prints_report(self):
        with Repo() as repo, tempfile.TemporaryDirectory() as d:
            with open(d + "/issue.json", "w") as f:
                json.dump(ISSUE, f)
            with open(d + "/triage.json", "w") as f:
                json.dump(CLEAN, f)
            p = subprocess.run([sys.executable, "-I", HERE + "/verdict.py", d + "/issue.json", d + "/triage.json",
                                "--repo", repo], capture_output=True, text=True)
            self.assertEqual(p.returncode, 0, p.stderr)
            with open(d + "/verdict.json") as f:
                self.assertEqual(json.load(f)["verdict"], "ready")
            self.assertIn("#7", p.stdout)
            self.assertLessEqual(len(p.stdout.splitlines()), 25)


class Report(unittest.TestCase):
    def test_report_leads_with_verdict_and_lists_questions(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{"question": "Reject or round?", "who": "team", "blocks": ["done"], "evidence": []}]
        with Repo() as repo:
            r = verdict.decide(ISSUE, t, repo)
        text = verdict.report(ISSUE, t, r)
        self.assertTrue(text.splitlines()[0].startswith("#7"))
        self.assertIn("needs a person", text.splitlines()[0])
        self.assertIn("Reject or round?", text)
        self.assertNotIn("\u2014", text)

    def test_ready_report_names_risk_and_gate(self):
        t = copy.deepcopy(CLEAN)
        t["flags"]["money"] = {"value": True, "evidence": ["src/parse.rs:1"]}
        with Repo() as repo:
            r = verdict.decide(ISSUE, t, repo)
        lines = verdict.report(ISSUE, t, r).splitlines()
        self.assertIn("ready for an agent, high risk (money)", lines[0])
        self.assertEqual(lines[1], "Gate: " + verdict.GATES["high"])

    def test_plan_decisions_are_listed_with_their_default_and_need_the_plan_approved(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [dict(PLAN)]
        with Repo() as repo:
            r = verdict.decide(ISSUE, t, repo)
        lines = verdict.report(ISSUE, t, r).splitlines()
        self.assertIn("ready for an agent, low risk", lines[0])
        self.assertEqual(lines[1], "Gate: a person approves the plan, then " + verdict.GATES["low"])
        self.assertEqual(lines[2], "Next: /breez-plan 7, which settles the decisions below")
        self.assertIn("Plan decides:", lines)
        self.assertIn("- New variant or optional field? Default: An optional field, as the parser has", lines)
        self.assertNotIn("Questions:", lines)
        t["flags"]["money"] = {"value": True, "evidence": ["src/parse.rs:1"]}
        with Repo() as repo:
            r = verdict.decide(ISSUE, t, repo)
        self.assertEqual(verdict.report(ISSUE, t, r).splitlines()[1], "Gate: " + verdict.GATES["high"])

    def test_plan_question_that_waits_for_the_team_is_listed_as_a_team_question(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [dict(PLAN, blocks=["outside"])]
        with Repo() as repo:
            r = verdict.decide(ISSUE, t, repo)
        lines = verdict.report(ISSUE, t, r).splitlines()
        self.assertIn("- (team) New variant or optional field?", lines)
        self.assertNotIn("Plan decides:", lines)

    def test_outside_author_alone_asks_for_a_confirmation(self):
        issue = dict(ISSUE, author_association="NONE", member=False)
        with Repo() as repo:
            r = verdict.decide(issue, CLEAN, repo)
        lines = verdict.report(issue, CLEAN, r).splitlines()
        self.assertIn(verdict.CONFIRM, lines[0])
        self.assertEqual(lines[1], "Gate: " + verdict.GATES["low"])

    def test_outside_author_with_another_failure_needs_a_person(self):
        issue = dict(ISSUE, author_association="NONE", member=False)
        t = copy.deepcopy(CLEAN)
        t["size"]["value"] = "large"
        with Repo() as repo:
            r = verdict.decide(issue, t, repo)
        lines = verdict.report(issue, t, r).splitlines()
        self.assertIn("needs a person", lines[0])
        self.assertFalse(lines[1].startswith("Gate:"))

    def next_line(self, change=lambda t: None, issue=ISSUE):
        t = copy.deepcopy(CLEAN)
        change(t)
        with Repo() as repo:
            r = verdict.decide(issue, t, repo)
        return [x for x in verdict.report(issue, t, r).splitlines() if x.startswith("Next: ")]

    def test_next_step_for_each_outcome(self):
        outside = dict(ISSUE, author_association="NONE", member=False)
        team = {"question": "Reject or round?", "who": "team", "blocks": ["done"], "evidence": []}
        author = {"question": "Which version?", "who": "author", "blocks": [], "evidence": []}
        partner = {"kind": "partner_api", "name": "MoonPay", "evidence": []}
        self.assertEqual(self.next_line(), ["Next: /breez-plan 7"])
        self.assertEqual(self.next_line(issue=outside), ["Next: a team member confirms the issue, then /breez-plan 7"])
        self.assertEqual(self.next_line(lambda t: t["questions"].append(dict(PLAN)), outside),
                         ["Next: a team member confirms the issue, then /breez-plan 7, "
                          "which settles the decisions below"])
        self.assertEqual(self.next_line(lambda t: t["questions"].append(author)),
                         ["Next: the author answers the questions, then triage again"])
        self.assertEqual(self.next_line(lambda t: (t["questions"].append(dict(team, blocks=["outside"])),
                                                   t["outside"].append(partner))),
                         ["Next: the team answers the questions on the issue, then triage again"])
        self.assertEqual(self.next_line(lambda t: t["questions"].append(team), outside),
                         ["Next: the team answers the questions and confirms the issue, then triage again"])
        self.assertEqual(self.next_line(lambda t: (t["questions"].append(team), t["outside"].append(partner),
                                                   t["size"].update(value="large"))),
                         ["Next: a person takes it: it depends on something outside the repo, it is too large"])
        self.assertEqual(self.next_line(lambda t: t["outside"].append(partner)),
                         ["Next: a person takes it: it depends on something outside the repo"])
        self.assertEqual(self.next_line(issue=dict(ISSUE, open_prs=[{"number": 12, "author": "dev", "draft": False}])),
                         ["Next: nothing: it is already taken or parked"])

    def test_report_stays_short_with_many_items(self):
        t = copy.deepcopy(CLEAN)
        t["questions"] = [{"question": f"q{i}", "who": "team", "blocks": [], "evidence": []} for i in range(30)]
        t["lands"] = [{"path": "src/parse.rs", "why": f"w{i}"} for i in range(30)]
        with Repo() as repo:
            r = verdict.decide(ISSUE, t, repo)
        self.assertLessEqual(len(verdict.report(ISSUE, t, r).splitlines()), 25)


if __name__ == "__main__":
    unittest.main()
