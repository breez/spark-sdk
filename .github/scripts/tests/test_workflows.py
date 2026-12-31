import json, os, re, shutil, subprocess, tempfile, unittest
from support import ROOT, SCRIPTS, load, step, run_step

try:
    import yaml  # noqa: F401
except ImportError:
    raise unittest.SkipTest("PyYAML is not installed")

REVIEW = "claude-code-review.yml"


def script(workflow, job, name):
    s = step(workflow, job, name)
    assert "${{" not in s["run"], f"{name}: pass values through env"
    return s["run"]


class ReviewPickTheMode(unittest.TestCase):
    def pick(self, body="", input_mode="", follow_up="", labels=""):
        env = {"BODY": body, "INPUT_MODE": input_mode, "FOLLOW_UP": follow_up, "PR": "7",
               "GITHUB_REPOSITORY": "o/r"}
        code, out = run_step(script(REVIEW, "claude-review", "Pick the mode"), env, gh_out=labels)
        self.assertEqual(code, 0)
        return out["asked"], out["mode"]

    def test_typed(self):
        self.assertEqual(self.pick(body="@claude review"), ("quick", "quick"))
        self.assertEqual(self.pick(body="@claude review full"), ("full", "full"))
        self.assertEqual(self.pick(body="@claude review", labels="bug\ndeep-review"), ("quick", "full"))

    def test_called_from_a_manual_run_of_the_loop(self):
        self.assertEqual(self.pick(input_mode="quick"), ("quick", "quick"))
        self.assertEqual(self.pick(input_mode="full"), ("full", "full"))
        self.assertEqual(self.pick(body="@claude loop full", input_mode="full"), ("full", "full"))

    def test_a_follow_up_is_quick_whatever_the_label_says(self):
        self.assertEqual(self.pick(input_mode="quick", follow_up="true", labels="deep-review"),
                         ("quick", "quick"))


class ReviewFindTheLastReview(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        git = lambda *a: subprocess.run(["git", "-C", self.dir.name, *a], check=True,
                                        capture_output=True, text=True).stdout.strip()
        git("init", "-q")
        for name in ("one", "two"):
            git("-c", "user.name=t", "-c", "user.email=t@example.test", "commit", "-q",
                "--allow-empty", "-m", name)
        self.first, self.head = git("rev-parse", "HEAD~1"), git("rev-parse", "HEAD")

    def find(self, last, mode):
        body = f"text <!-- breez-review head={last} version=abc -->" if last else "no marker"
        env = {"PR": "7", "GITHUB_REPOSITORY": "o/r", "MODE": mode}
        code, out = run_step(script(REVIEW, "claude-review", "Find the last review"), env,
                             cwd=self.dir.name, gh_out=body)
        self.assertEqual(code, 0)
        return out

    def test_quick(self):
        self.assertEqual(self.find(self.first, "quick"), {"sha": self.first})
        self.assertEqual(self.find(self.head, "quick"), {"same": "true"})
        self.assertEqual(self.find("", "quick"), {})
        self.assertEqual(self.find("0" * 40, "quick"), {})

    def test_full_by_label_skips_a_head_that_has_a_review_and_reviews_the_whole_pr_otherwise(self):
        self.assertEqual(self.find(self.head, "full"), {"same": "true"})
        self.assertEqual(self.find(self.first, "full"), {})


class ReviewOutcome(unittest.TestCase):
    def test_outcomes(self):
        run = script(REVIEW, "publish", "Report the outcome")
        for same, published, want in [("true", "skipped", "same"), ("", "success", "reviewed"),
                                      ("", "failure", "failed"), ("", "skipped", "failed"),
                                      ("", "", "failed")]:
            self.assertEqual(run_step(run, {"SAME": same, "PUBLISHED": published}),
                             (0, {"outcome": want}))


class ReviewAsAStage(unittest.TestCase):
    def setUp(self):
        import yaml
        with open(os.path.join(ROOT, ".github/workflows", REVIEW)) as f:
            self.text = f.read()
        self.wf = yaml.safe_load(self.text)
        self.on = self.wf.get("on") or self.wf[True]

    def test_call_contract(self):
        call = self.on["workflow_call"]
        self.assertEqual(set(call["inputs"]), {"pr", "mode", "follow_up", "tag", "loop"})
        self.assertIs(call["inputs"]["loop"]["default"], True)
        self.assertEqual(set(call["outputs"]), {"outcome", "cost"})
        self.assertEqual(set(call["secrets"]), {"CLAUDE_CODE_OAUTH_TOKEN"})

    def test_typed_triggers_are_unchanged(self):
        self.assertEqual(self.on["issue_comment"], {"types": ["created"]})
        self.assertEqual(set(self.on["workflow_dispatch"]["inputs"]), {"pr", "post", "mode"})

    def test_artifacts_carry_the_tag(self):
        self.assertEqual(self.text.count("name: claude-review${{ inputs.tag }}"), 2)
        self.assertEqual(self.text.count("name: claude-review-transcript${{ inputs.tag }}"), 1)

    def test_the_model_job_keeps_its_token(self):
        self.assertEqual(self.wf["jobs"]["claude-review"]["permissions"],
                         {"actions": "read", "contents": "read", "pull-requests": "read",
                          "issues": "read"})

    def test_the_publish_job_writes_only_to_the_pr(self):
        self.assertEqual(self.wf["jobs"]["publish"]["permissions"],
                         {"contents": "read", "pull-requests": "write"})

    def test_a_called_review_is_posted(self):
        s = step(REVIEW, "publish", "Publish the review")
        self.assertEqual(s["env"]["POST"],
                         "${{ github.event_name != 'workflow_dispatch' || inputs.post || inputs.loop }}")
        self.assertIn('if [ "$POST" = "true" ]; then', s["run"])
        self.assertNotIn("${{", s["run"])

    def test_a_called_review_cancels_no_typed_review(self):
        self.assertEqual(self.wf["jobs"]["claude-review"]["concurrency"]["cancel-in-progress"],
                         "${{ !inputs.loop }}")

    def test_typed_reports_stay_out_of_a_called_run(self):
        for name in ("Report that there is nothing new", "Tell the commenter it failed"):
            self.assertIn("!inputs.loop", step(REVIEW, "publish", name)["if"], name)


class ReviewGetsTheMissedMutants(unittest.TestCase):
    HEAD = "a" * 40

    def test_main_s_script_runs_before_the_review_and_never_stops_it(self):
        s = step(REVIEW, "claude-review", "Get the missed mutants")
        self.assertIs(s["continue-on-error"], True)
        self.assertEqual(s["if"], "steps.since.outputs.same != 'true'")
        self.assertEqual(s["env"]["HEAD"], "${{ steps.base.outputs.head }}")
        self.assertEqual(s["env"]["WAIT"], "${{ inputs.follow_up && '0' || '30' }}")
        self.assertIn('"$RUNNER_TEMP/rules/mutants_report.py" --for-review mutants.json', s["run"])
        rules = step(REVIEW, "claude-review", "Load the review rules from main")["run"]
        self.assertIn("for f in review_threads.py mutants_report.py; do", rules)
        self.assertIn("rm -rf review.md findings.json existing-comments.json mutants.json", rules)
        import yaml
        with open(os.path.join(ROOT, ".github/workflows", REVIEW)) as f:
            names = [x.get("name") for x in yaml.safe_load(f)["jobs"]["claude-review"]["steps"]]
        self.assertLess(names.index("Get the missed mutants"), names.index("Run the review"))

    def get(self, runs):
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "rules"))
            shutil.copy(os.path.join(SCRIPTS, "mutants_report.py"), os.path.join(d, "rules"))
            gh = {"mutants.yml/runs": json.dumps({"workflow_runs": runs}),
                  "runs/5/jobs": json.dumps({"jobs": [{"name": "Changed functions", "conclusion": "success"}]}),
                  "runs/5/artifacts": json.dumps({"artifacts": []})}
            env = {"RUNNER_TEMP": d, "GITHUB_REPOSITORY": "o/r", "HEAD": self.HEAD, "WAIT": "0"}
            code, _ = run_step(script(REVIEW, "claude-review", "Get the missed mutants"), env,
                               cwd=d, gh_out=gh)
            path = os.path.join(d, "mutants.json")
            if not os.path.exists(path):
                return code, None
            with open(path, encoding="utf-8") as f:
                return code, json.load(f)

    def test_a_pr_with_no_run_gets_no_file(self):
        self.assertEqual(self.get([]), (0, None))

    def test_a_finished_run_is_written_for_the_review(self):
        run = {"id": 5, "status": "completed", "conclusion": "success", "html_url": "u"}
        self.assertEqual(self.get([run]), (0, {"head": self.HEAD, "run": "u", "state": "done",
                                               "tested": 0, "missed": []}))


FIX = "claude-fix.yml"


class FixPickTheMode(unittest.TestCase):
    def pick(self, **env):
        base = {"BODY": "", "LOOP": "", "INPUT_MODE": ""}
        return run_step(script(FIX, "agent", "Pick the mode"), {**base, **env})

    def test_typed(self):
        self.assertEqual(self.pick(BODY="@claude fix"), (0, {"mode": "fix"}))
        self.assertEqual(self.pick(BODY="@claude fix all"), (0, {"mode": "fix", "all": "--all"}))
        self.assertEqual(self.pick(BODY="@claude verify"), (0, {"mode": "verify"}))

    def test_called_with_no_comment_in_the_event(self):
        self.assertEqual(self.pick(LOOP="true", INPUT_MODE="fix"), (0, {"mode": "fix", "all": "--all"}))
        self.assertEqual(self.pick(LOOP="true", INPUT_MODE="verify"), (0, {"mode": "verify"}))

    def test_called_the_comment_does_not_decide(self):
        self.assertEqual(self.pick(LOOP="true", INPUT_MODE="verify", BODY="@claude loop full"),
                         (0, {"mode": "verify"}))

    def test_called_with_an_unknown_mode(self):
        self.assertNotEqual(self.pick(LOOP="true", INPUT_MODE="")[0], 0)


class FixOutcome(unittest.TestCase):
    def test_outcomes(self):
        run = script(FIX, "publish", "Report the outcome")
        ok = {"STATUS": "success", "RUN": "true", "MODE": "fix", "PUSHED": "", "MOVED": ""}
        cases = [
            ({"PUSHED": "yes"}, "pushed"),
            ({"PUSHED": "no"}, "held"),
            ({"PUSHED": "none"}, "skipped"),
            ({"RUN": "false"}, "nothing"),
            ({"RUN": ""}, "nothing"),
            ({"MODE": "verify"}, "done"),
            ({"MODE": "verify", "RUN": "false"}, "nothing"),
            ({"STATUS": "failure", "MOVED": "true"}, "moved"),
            ({"STATUS": "failure"}, "failed"),
            ({"STATUS": "failure", "PUSHED": "yes"}, "failed"),
            ({"STATUS": "cancelled", "MODE": "verify"}, "failed"),
            ({"PUSHED": ""}, "failed"),
        ]
        for change, want in cases:
            self.assertEqual(run_step(run, {**ok, **change}), (0, {"outcome": want}), change)


class FixReportAFailedRun(unittest.TestCase):
    ENV = {"PR": "7", "GITHUB_REPOSITORY": "o/r", "GITHUB_SERVER_URL": "https://github.test",
           "GITHUB_RUN_ID": "99"}

    def report(self, loop):
        calls = []
        code, _ = run_step(script(FIX, "publish", "Report a failed run"), {**self.ENV, "LOOP": loop},
                           calls=calls)
        return code, calls

    def test_typed_posts_the_failure(self):
        self.assertEqual(self.report(""), (1, [["pr", "comment", "7", "--repo", "o/r", "--body",
                                                "Claude Fix failed: https://github.test/o/r/actions/runs/99"]]))

    def test_called_only_fails(self):
        self.assertEqual(self.report("true"), (1, []))


class FixCheckTheProtectedFiles(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo, self.temp = os.path.join(tmp.name, "repo"), os.path.join(tmp.name, "temp")
        os.makedirs(self.repo)
        os.makedirs(os.path.join(self.temp, "rules"))
        self.git("init", "-q")
        self.main = self.commit(None, {".github/scripts/check_fixes.py": read(os.path.join(SCRIPTS, "check_fixes.py")),
                                       "a.rs": "1", "CLAUDE.md": "rules", ".claude/x": "x"})
        self.git("update-ref", "refs/remotes/origin/main", self.main)

    def git(self, *args):
        return subprocess.run(["git", "-C", self.repo, "-c", "user.name=t", "-c", "user.email=t@t",
                               "-c", "commit.gpgsign=false", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, parent, files):
        """A commit on `parent` that writes `files`, or deletes the ones set to None."""
        if parent:
            self.git("checkout", "-q", "--detach", parent)
        for path, text in files.items():
            full = os.path.join(self.repo, path)
            if text is None:
                os.remove(full)
                continue
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "w", encoding="utf-8") as f:
                f.write(text)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "change")
        return self.git("rev-parse", "HEAD")

    def check(self):
        summary = os.path.join(self.temp, "summary.md")
        if os.path.exists(summary):
            os.remove(summary)
        env = {"RUNNER_TEMP": self.temp, "GITHUB_STEP_SUMMARY": summary}
        code, _ = run_step(script(FIX, "agent", "Check the protected files"), env, cwd=self.repo)
        return code, read(summary) if os.path.exists(summary) else ""

    def test_runs_only_in_the_loop_and_before_the_model(self):
        import yaml
        steps = yaml.safe_load(read(os.path.join(ROOT, ".github/workflows", FIX)))["jobs"]["agent"]["steps"]
        names = [s.get("name") for s in steps]
        at = names.index("Check the protected files")
        self.assertEqual(names[at - 1], "Prepare the checkout")
        self.assertLess(at, names.index("Run Claude"))
        self.assertEqual(steps[at]["if"], "inputs.loop")

    def test_a_branch_that_changes_only_code_passes(self):
        self.commit(self.main, {"a.rs": "2", "b.rs": "new"})
        self.assertEqual(self.check(), (0, ""))

    def test_a_branch_that_changes_protected_files_fails(self):
        for files, name in [({"CLAUDE.md": "other"}, "CLAUDE.md"),
                            ({".github/workflows/x.yml": "on: push"}, ".github/workflows/x.yml"),
                            ({".claude/x": None, "docs/x": "x"}, ".claude/x")]:
            self.commit(self.main, files)
            code, summary = self.check()
            self.assertNotEqual(code, 0, files)
            self.assertTrue(summary.startswith("The loop does not fix a PR that changes review, CI or "
                                               "build files compared with main: ["), summary)
            self.assertIn(json.dumps(name), summary)

    def test_a_stacked_pr_is_checked_against_main(self):
        base = self.commit(self.main, {"CLAUDE.md": "other"})
        self.commit(base, {"a.rs": "2"})
        code, summary = self.check()
        self.assertNotEqual(code, 0)
        self.assertIn('["CLAUDE.md"]', summary)

    def test_what_main_changed_since_the_branch_left_it_does_not_count(self):
        self.git("update-ref", "refs/remotes/origin/main", self.commit(self.main, {"CLAUDE.md": "other"}))
        self.commit(self.main, {"a.rs": "2"})
        self.assertEqual(self.check(), (0, ""))

    def test_a_branch_with_no_change_passes(self):
        self.git("checkout", "-q", "--detach", self.main)
        self.assertEqual(self.check(), (0, ""))

    def test_no_main_fails(self):
        self.commit(self.main, {"a.rs": "2"})
        self.git("update-ref", "-d", "refs/remotes/origin/main")
        self.assertNotEqual(self.check()[0], 0)


class FixAsAStage(unittest.TestCase):
    def setUp(self):
        import yaml
        with open(os.path.join(ROOT, ".github/workflows", FIX)) as f:
            self.text = f.read()
        self.wf = yaml.safe_load(self.text)
        self.on = self.wf.get("on") or self.wf[True]

    def test_call_contract(self):
        call = self.on["workflow_call"]
        self.assertEqual(set(call["inputs"]), {"pr", "mode", "by", "tag", "loop"})
        self.assertIs(call["inputs"]["loop"]["default"], True)
        self.assertEqual(set(call["outputs"]), {"outcome", "pushed", "cost"})
        self.assertEqual(call["secrets"]["FIX_APP_PRIVATE_KEY"].get("required", False), False)
        self.assertIs(call["secrets"]["CLAUDE_CODE_OAUTH_TOKEN"]["required"], True)

    def test_typed_trigger_is_unchanged(self):
        self.assertEqual(self.on["issue_comment"], {"types": ["created"]})

    def test_the_pr_number_never_comes_from_the_event_alone(self):
        self.assertEqual(self.text.count("github.event.issue.number"),
                         self.text.count("inputs.pr || github.event.issue.number"))
        self.assertNotIn('"${{ github.event.comment.user.login }}"', self.text)

    def test_artifacts_carry_the_tag(self):
        self.assertEqual(self.text.count("name: claude-fix${{ inputs.tag }}"), 3)
        self.assertEqual(self.text.count("name: claude-fix-check-${{ matrix.job }}${{ inputs.tag }}"), 1)
        self.assertEqual(self.text.count("pattern: claude-fix-check-*${{ inputs.tag }}"), 1)

    def test_tokens_are_unchanged(self):
        jobs = self.wf["jobs"]
        self.assertEqual(jobs["agent"]["permissions"],
                         {"contents": "read", "pull-requests": "read", "issues": "read"})
        self.assertEqual(jobs["check"]["permissions"], {"contents": "read"})
        self.assertEqual(jobs["publish"]["permissions"],
                         {"contents": "write", "pull-requests": "write", "issues": "write"})

    def test_the_nothing_to_do_note_stays_out_of_a_called_run(self):
        cond = step(FIX, "publish", "Report that there was nothing to do")["if"]
        self.assertTrue(cond.endswith("&& !inputs.loop"), cond)

    def test_the_numbers_are_kept_whenever_the_commits_are_bundled(self):
        self.assertEqual(step(FIX, "agent", "Keep the numbers of the run")["if"],
                         step(FIX, "agent", "Bundle the commits")["if"])


LOOP = "claude-loop.yml"


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


class LoopShape(unittest.TestCase):
    def setUp(self):
        import yaml
        self.wf = yaml.safe_load(read(os.path.join(ROOT, ".github/workflows", LOOP)))
        self.jobs = self.wf["jobs"]

    def test_job_ids_are_the_ones_the_summary_reads(self):
        stages = load("review_threads").LOOP_STAGES
        self.assertEqual(list(self.jobs), ["start", *stages, "ci", "summary"])
        self.assertEqual(set(self.jobs["summary"]["needs"]), set(self.jobs) - {"summary"})

    def test_stages_call_the_two_workflows_with_their_own_tags(self):
        calls = {j: self.jobs[j] for j in self.jobs if "uses" in self.jobs[j]}
        self.assertEqual({j: (c["uses"].rsplit("/", 1)[1], c["with"]["tag"]) for j, c in calls.items()}, {
            "review-1": ("claude-code-review.yml", "-r1"), "fix-1": ("claude-fix.yml", "-f1"),
            "verify-1": ("claude-fix.yml", "-v1"), "review-2": ("claude-code-review.yml", "-r2"),
            "fix-2": ("claude-fix.yml", "-f2"), "verify-2": ("claude-fix.yml", "-v2"),
            "review-3": ("claude-code-review.yml", "-r3")})
        for job, call in calls.items():
            self.assertTrue(call["uses"].startswith("./.github/workflows/"), job)
            self.assertEqual(call["with"]["pr"], "${{ needs.start.outputs.pr }}", job)
            self.assertNotIn("loop", call["with"], job)
        self.assertEqual({j: c["with"].get("mode") for j, c in calls.items()}, {
            "review-1": "${{ needs.start.outputs.mode }}", "fix-1": "fix", "verify-1": "verify",
            "review-2": "quick", "fix-2": "fix", "verify-2": "verify", "review-3": "quick"})
        self.assertEqual([j for j, c in calls.items() if c["with"].get("follow_up")],
                         ["review-2", "review-3"])
        self.assertEqual({c["with"].get("by") for j, c in calls.items() if "fix.yml" in c["uses"]},
                         {"${{ needs.start.outputs.by }}"})

    def test_every_later_job_waits_for_start_and_stops_on_cancel(self):
        for job in ("fix-1", "verify-1", "review-2", "fix-2", "verify-2", "review-3", "ci"):
            cond = " ".join(self.jobs[job]["if"].split())
            self.assertIn("!cancelled() && needs.start.result == 'success'", cond, job)
        self.assertEqual(self.jobs["review-1"]["needs"], "start")
        self.assertNotIn("if", self.jobs["review-1"])
        self.assertIn("always() && needs.start.result == 'success'",
                      " ".join(self.jobs["summary"]["if"].split()))

    def test_conditions_follow_the_spec(self):
        cond = {j: " ".join(self.jobs[j]["if"].split()) for j in self.jobs if "if" in self.jobs[j]}
        self.assertIn("needs.start.outputs.protected == '[]'", cond["fix-1"])
        self.assertIn("(needs.review-1.outputs.outcome == 'reviewed' || "
                      "needs.review-1.outputs.outcome == 'same')", cond["fix-1"])
        self.assertIn("needs.fix-1.outputs.outcome == 'pushed'", cond["verify-1"])
        self.assertIn("(needs.verify-1.outputs.outcome == 'done' || "
                      "needs.verify-1.outputs.outcome == 'nothing')", cond["review-2"])
        self.assertIn("(needs.review-2.outputs.outcome == 'reviewed' || "
                      "needs.review-2.outputs.outcome == 'same' || "
                      "needs.fix-1.outputs.outcome == 'held')", cond["fix-2"])
        self.assertIn("needs.fix-2.outputs.outcome == 'pushed'", cond["verify-2"])
        self.assertIn("(needs.verify-2.outputs.outcome == 'done' || "
                      "needs.verify-2.outputs.outcome == 'nothing')", cond["review-3"])
        self.assertIn("vars.FIX_APP_ID == ''", cond["ci"])
        self.assertIn("(needs.fix-1.outputs.pushed == 'true' || needs.fix-2.outputs.pushed == 'true')",
                      cond["ci"])

    def test_tokens(self):
        review = {"actions": "read", "contents": "read", "pull-requests": "write", "issues": "write"}
        fix = {"contents": "write", "pull-requests": "write", "issues": "write"}
        want = {"start": {"contents": "read", "pull-requests": "write"},
                "review-1": review, "review-2": review, "review-3": review,
                "fix-1": fix, "fix-2": fix, "verify-1": fix, "verify-2": fix,
                "ci": {"actions": "write"},
                "summary": {"contents": "read", "pull-requests": "write"}}
        self.assertEqual({j: self.jobs[j]["permissions"] for j in self.jobs}, want)
        self.assertNotIn("permissions", self.wf)

    def test_no_event_text_reaches_a_shell(self):
        for job in ("start", "ci", "summary"):
            for s in self.jobs[job]["steps"]:
                self.assertNotIn("${{", s.get("run", ""), s.get("name"))
                self.assertNotIn("uses", s, s.get("name"))

    def test_only_an_accepted_run_joins_the_prs_group(self):
        group = " ".join(self.wf["concurrency"]["group"].split())
        self.assertIn("author_association", group)
        self.assertIn("format('claude-loop-{0}', inputs.pr || github.event.issue.number)", group)
        self.assertIn("format('claude-loop-other-{0}', github.run_id)", group)
        self.assertIs(self.wf["concurrency"]["cancel-in-progress"], False)
        start = " ".join(self.jobs["start"]["if"].split())
        for part in ("github.event_name == 'workflow_dispatch'", "github.event.issue.pull_request",
                     "startsWith(github.event.comment.body, '@claude loop')", "author_association"):
            self.assertIn(part, start)

    def test_the_assistant_ignores_the_loop_command(self):
        text = read(os.path.join(ROOT, ".github/workflows/claude.yml"))
        self.assertIn("startsWith(github.event.comment.body, '@claude loop')", text)


class LoopSteps(unittest.TestCase):
    ENV = {"PR": "7", "GITHUB_REPOSITORY": "o/r", "GITHUB_SERVER_URL": "https://github.test",
           "GITHUB_RUN_ID": "99"}

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.env = {**self.ENV, "RUNNER_TEMP": self.tmp.name,
                    "GITHUB_STEP_SUMMARY": os.path.join(self.tmp.name, "step-summary.md")}

    def test_start_picks_the_mode_and_the_login(self):
        run = script(LOOP, "start", "Pick the mode")
        for body, input_mode, want in [("@claude loop", "", "quick"), ("@claude loop full", "", "full"),
                                       ("", "full", "full"), ("", "quick", "quick")]:
            env = {"BODY": body, "INPUT_MODE": input_mode, "BY": "dana"}
            self.assertEqual(run_step(run, env), (0, {"mode": want, "by": "dana"}))

    def test_start_takes_only_a_pr_number(self):
        run = script(LOOP, "start", "Resolve the PR")
        for pr in ("7?", "", "07", "0", "-7", "7 8"):
            calls = []
            code, _ = run_step(run, {**self.env, "PR": pr}, gh_out="branch=b\n", calls=calls)
            self.assertNotEqual(code, 0, pr)
            self.assertEqual(calls, [], pr)
        calls = []
        self.assertEqual(run_step(run, self.env, gh_out="branch=b\nhead=c\n", calls=calls),
                         (0, {"branch": "b", "head": "c"}))
        self.assertEqual([c[:2] for c in calls], [["api", "repos/o/r/pulls/7"]])

    def protected(self, rows, total):
        gh_out = {"contents/.github/scripts/check_fixes.py": read(os.path.join(SCRIPTS, "check_fixes.py")),
                  "/files": "".join(json.dumps(r) + "\n" for r in rows)}
        return run_step(script(LOOP, "start", "Find the protected files"),
                        {**self.env, "TOTAL": str(total)}, gh_out=gh_out)

    def test_start_finds_the_protected_files(self):
        self.assertEqual(self.protected([["a.rs", None]], 1), (0, {"list": "[]"}))
        self.assertEqual(self.protected([["a.rs", None], ["b.rs", ".github/workflows/x.yml"]], 2),
                         (0, {"list": '[".github/workflows/x.yml"]'}))
        self.assertEqual(self.protected([["a.rs", None]], 3001),
                         (0, {"list": '["more files than GitHub lists"]'}))

    def test_start_comment(self):
        run = script(LOOP, "start", "Say that the loop started")
        text = ("**breez-loop:** started by `dana`. It runs review, fix and verify, at most 2 rounds: "
                "[run](https://github.test/o/r/actions/runs/99). Cancel that run to stop it.")
        for protected, want in [("[]", text), ('[".github/x.yml"]', text + " This PR changes review, "
                                 "CI or build files, so the loop only reviews it.")]:
            calls = []
            env = {**self.env, "BY": "dana", "PROTECTED": protected}
            self.assertEqual(run_step(run, env, gh_out="55", calls=calls), (0, {"id": "55"}))
            self.assertEqual(calls, [["api", "repos/o/r/issues/7/comments", "-f", f"body={want}",
                                      "--jq", ".id"]])

    def test_ci_gets_the_branch_as_data(self):
        branch = "x\";id;$(id)`id`'y"
        calls = []
        code, _ = run_step(script(LOOP, "ci", "Start CI on the branch"),
                           {**self.env, "BRANCH": branch}, calls=calls)
        self.assertEqual(code, 0)
        self.assertEqual(calls, [["api", "-X", "POST", f"repos/o/r/actions/workflows/{wf}/dispatches",
                                  "-f", f"ref={branch}", "-f", "inputs[triggered_by]=claude-loop on PR 7"]
                                 for wf in ("ci.yaml", "cli-ci.yml")])

    def test_summary_posts_what_the_script_writes(self):
        page = {"data": {"repository": {"pullRequest": {"reviewThreads": {
            "pageInfo": {"hasNextPage": False}, "nodes": []}}}}}
        needs = {"start": {"result": "success", "outputs": {
            "pr": "7", "by": "dana", "head": "b" * 40, "comment": "55", "protected": "[]"}}}
        gh_out = {"contents/.github/scripts/review_threads.py": read(os.path.join(SCRIPTS, "review_threads.py")),
                  "graphql": json.dumps(page), "pulls/7/reviews": "",
                  "issues/comments/55": "2026-01-02T10:00:00Z",
                  "repos/o/r/pulls/7": json.dumps({"user": {"login": "sam"}})}
        calls = []
        code, _ = run_step(script(LOOP, "summary", "Write and post the summary"),
                           {**self.env, "NEEDS": json.dumps(needs)}, gh_out=gh_out, calls=calls)
        self.assertEqual(code, 0)
        summary = os.path.join(self.tmp.name, "summary.md")
        self.assertEqual(calls[-1], ["api", "repos/o/r/issues/7/comments", "-F", f"body=@{summary}"])
        text = read(summary)
        self.assertEqual(text.splitlines()[0], "**breez-loop:** done. Nothing is left for a person.")
        self.assertEqual(read(self.env["GITHUB_STEP_SUMMARY"]).strip(), text.strip())


class CliRunsOnItsOwn(unittest.TestCase):
    PATHS = [
        "crates/breez-sdk/**", "packages/**", "crates/spark/**", "crates/spark-itest-images/**",
        "crates/spark-wallet/**", "crates/spark-sqlite/**", "crates/spark-postgres/**",
        "crates/spark-mysql/**", "crates/flashnet/**", "crates/macros/**",
        "crates/platform-utils/**", "crates/utils/**", "crates/xtask/**", "Cargo.toml", "Cargo.lock",
        "rust-toolchain.toml", ".cargo/config.toml", "Makefile", ".github/workflows/cli-ci.yml",
        ".github/actions/setup-build/**", ".github/actions/gradle-retries/**",
        ".github/actions/lnurl-image-cache/**",
    ]

    def setUp(self):
        import yaml
        workflows = os.path.join(ROOT, ".github/workflows")
        with open(os.path.join(workflows, "cli-ci.yml")) as f:
            self.cli = yaml.safe_load(f)
        with open(os.path.join(workflows, "ci.yaml")) as f:
            self.ci = yaml.safe_load(f)
        self.on = self.cli.get("on") or self.cli[True]

    def test_pull_requests_run_it_only_when_a_cli_input_changes(self):
        self.assertEqual(self.on["pull_request"], {"paths": self.PATHS})
        self.assertNotIn("workflow_call", self.on)

    def test_the_paths_cover_every_crate_the_cli_jobs_build(self):
        # The jobs build the bindings, the wasm package and the Rust CLI, and the
        # scenarios run through xtask.
        if not shutil.which("cargo"):
            self.skipTest("cargo is not installed")
        meta = json.loads(subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
            cwd=ROOT, capture_output=True, check=True, text=True).stdout)
        by_name = {p["name"]: p for p in meta["packages"]}
        roots = ["breez-sdk-spark-bindings", "breez-sdk-spark-wasm", "cli", "xtask"]
        seen, todo = set(roots), list(roots)
        while todo:
            name = todo.pop()
            for dep in by_name[name]["dependencies"]:
                if dep.get("path") and dep["name"] not in seen and (dep["kind"] != "dev" or name in roots):
                    seen.add(dep["name"])
                    todo.append(dep["name"])
        dirs = {os.path.relpath(os.path.dirname(by_name[n]["manifest_path"]), ROOT) + "/" for n in seen}
        prefixes = [p[:-2] for p in self.on["pull_request"]["paths"] if p.endswith("/**")]
        self.assertEqual(sorted(d for d in dirs if not any(d.startswith(p) for p in prefixes)), [])

    def test_every_push_to_main_runs_it(self):
        self.assertEqual(self.on["push"], {"branches": ["main"]})

    def test_it_runs_by_hand(self):
        self.assertIn("workflow_dispatch", self.on)

    def test_a_dispatch_takes_the_same_input_and_run_name_as_ci(self):
        self.assertEqual(self.on["workflow_dispatch"], (self.ci.get("on") or self.ci[True])["workflow_dispatch"])
        self.assertEqual(self.cli["run-name"], self.ci["run-name"])

    def test_ci_no_longer_calls_it(self):
        self.assertNotIn("cli", self.ci["jobs"])
        self.assertFalse([j for j in self.ci["jobs"].values() if "cli-ci.yml" in j.get("uses", "")])

    def test_the_sync_gate_still_waits_for_it(self):
        ignored = step("sync-cli.yml", "create-pr", "Auto-merge when CI passes")["env"]["IGNORED_CHECKS"]
        names = [e["lang"] for e in self.cli["jobs"]["check"]["strategy"]["matrix"]["include"]]
        names += [e["name"] for e in self.ci["jobs"]["flutter"]["strategy"]["matrix"]["include"]]
        names += [self.ci["jobs"][job]["name"] for job in ("bindings-linux", "bindings-macos")]
        for name in names:
            self.assertIsNone(re.match(ignored, name))

    def test_the_sync_gate_does_not_take_a_sync_job_for_a_cli_check(self):
        # The gate compares a PR's checks with the base commit's by name, and the sync
        # jobs run on that commit.
        import yaml
        with open(os.path.join(ROOT, ".github/workflows/sync-cli.yml")) as f:
            sync = yaml.safe_load(f)["jobs"]["sync"]["name"]
        self.assertNotEqual(sync, self.cli["jobs"]["check"]["name"])


class SyncGate(unittest.TestCase):
    """Whether the sync PR merges when a check fails both on it and on its base commit."""

    def merges(self, on_pr, on_base):
        url = "https://github.test/o/r/actions/runs/1/job/11"
        gh_out = {"pr checks": json.dumps([{"name": "Bindings (Linux)", "bucket": "fail", "link": url}]),
                  "check-runs": json.dumps({"id": 22, "name": "Bindings (Linux)", "status": "completed",
                                            "conclusion": "failure"}),
                  "actions/jobs/11": json.dumps(on_pr), "actions/jobs/22": json.dumps(on_base)}
        gate = step("sync-cli.yml", "create-pr", "Auto-merge when CI passes")
        env = {"PR_NUMBER": "7", "REPO": "o/r", "BASE_SHA": "b" * 40, "LANGS_DIR": "langs/",
               "MAX_FIX_ATTEMPTS": "0", "IGNORED_CHECKS": gate["env"]["IGNORED_CHECKS"], "FIX_PROMPT": ""}
        calls = []
        code, _ = run_step("sleep() { :; }\n" + gate["run"], env, gh_out=gh_out, calls=calls)
        self.assertEqual(code, 0)
        return ["pr", "merge", "7", "--squash"] in calls

    def test_a_failure_the_base_shares_does_not_block(self):
        self.assertTrue(self.merges(["Python doc snippets"], ["Python doc snippets"]))
        self.assertTrue(self.merges(["Python doc snippets"], ["Go CLI", "Python doc snippets"]))

    def test_a_new_failure_in_a_check_the_base_fails_too_blocks(self):
        self.assertFalse(self.merges(["Python doc snippets", "Go CLI"], ["Python doc snippets"]))
        self.assertFalse(self.merges(["Go CLI"], ["Python doc snippets"]))


class BindingsChecks(unittest.TestCase):
    """The doc snippet and CLI checks of each language, which share jobs."""

    def setUp(self):
        import yaml
        self.jobs = {}
        for name in ("ci.yaml", "cli-ci.yml", "docs-ci.yml"):
            with open(os.path.join(ROOT, ".github/workflows", name)) as f:
                self.jobs.update(yaml.safe_load(f)["jobs"])

    def commands(self):
        """Every `run` of the three workflows, once per matrix entry that fills it in."""
        for job in self.jobs.values():
            entries = job.get("strategy", {}).get("matrix", {}).get("include", [{}])
            for run in (s["run"] for s in job.get("steps", []) if "run" in s):
                for entry in entries:
                    yield re.sub(r"\$\{\{ matrix\.([\w-]+) \}\}", lambda m: str(entry.get(m[1], "")), run)

    def test_every_language_keeps_both_checks(self):
        ran = "\n".join(self.commands()) + "\n"
        packages = re.findall(r'"([\w-]+)" => Ok\(DocSnippetsPackage', read(os.path.join(ROOT, "crates/xtask/src/docs.rs")))
        clis = os.listdir(os.path.join(ROOT, "crates/breez-sdk/bindings/examples/cli/langs"))
        self.assertEqual((len(packages), len(clis)), (9, 8))
        missing = [f"snippets {p}" for p in packages if not re.search(rf"check-doc-snippets -p {p}\s", ran)]
        missing += [f"cli {c}" for c in clis if not re.search(rf"\bcheck-{c}\s", ran)]
        self.assertEqual(missing, [])

    def test_conditions_name_an_earlier_step(self):
        # GitHub skips a step whose condition names a step that does not exist.
        for job_id, job in self.jobs.items():
            seen = set()
            for s in job.get("steps", []):
                for used in re.findall(r"steps\.([\w-]+)\.", str(s.get("if", ""))):
                    self.assertIn(used, seen, (job_id, s.get("name")))
                seen.add(s.get("id"))

    def test_one_job_saves_each_rust_cache(self):
        # The first job to finish saves a key, and the others then find it taken.
        savers = {}
        for job_id, job in self.jobs.items():
            for setup in (s["with"] for s in job.get("steps", []) if s.get("uses", "").endswith("/setup-build")):
                key, save = setup.get("rust-cache-shared-key", job_id), setup.get("rust-cache-save", "true")
                for entry in job.get("strategy", {}).get("matrix", {}).get("include", [{}]):
                    unless = re.fullmatch(r"\$\{\{ !matrix\.([\w-]+) \}\}", save)
                    self.assertTrue(unless or save in ("true", "false"), save)
                    if save == "true" or (unless and not entry.get(unless[1])):
                        runner = entry.get("runner") or entry.get("os") or job["runs-on"]
                        name = entry.get("lang") or entry.get("platform") or entry.get("name") or job_id
                        savers.setdefault((key, runner), []).append(name)
        self.assertEqual(savers[("check-snippets", "ubuntu-latest")], ["bindings-linux"])
        self.assertEqual({k: v for k, v in savers.items() if len(v) > 1}, {})

    def test_a_failed_check_does_not_skip_the_next(self):
        for name in ("bindings-linux", "bindings-macos", "flutter"):
            steps = self.jobs[name]["steps"]
            if name == "flutter":
                steps = steps[[s.get("name") for s in steps].index("Flutter doc snippets"):]
            else:
                steps = steps[[s.get("id") for s in steps].index("library") + 1:]
            self.assertEqual([s["name"] for s in steps if "!cancelled()" not in s.get("if", "")], [])


MUTANTS = "mutants.yml"


class MutantsShape(unittest.TestCase):
    def setUp(self):
        import yaml
        try:
            import tomllib
        except ImportError:
            self.skipTest("tomllib needs Python 3.11 or later")
        with open(os.path.join(ROOT, ".github/workflows", MUTANTS)) as f:
            self.wf = yaml.safe_load(f)
        self.on = self.wf.get("on") or self.wf[True]
        with open(os.path.join(ROOT, ".cargo/mutants.toml"), "rb") as f:
            self.config = tomllib.load(f)

    def test_a_pr_runs_it_only_when_a_mutated_file_changes(self):
        self.assertEqual(self.on["pull_request"]["paths"], self.config["examine_globs"]
                         + [".cargo/mutants.toml", ".github/workflows/mutants.yml"])

    def test_every_glob_names_a_file(self):
        import glob
        for pattern in self.config["examine_globs"]:
            self.assertTrue(glob.glob(os.path.join(ROOT, pattern), recursive=True), pattern)

    def test_it_runs_weekly_and_by_hand(self):
        self.assertEqual(len(self.on["schedule"]), 1)
        self.assertIn("workflow_dispatch", self.on)

    def test_its_token_only_reads(self):
        self.assertEqual(self.wf["permissions"], {"contents": "read"})
        self.assertFalse([j for j in self.wf["jobs"].values() if "permissions" in j])

    def test_only_the_weekly_run_on_main_saves_the_cache(self):
        changed = step(MUTANTS, "changed", "Setup build environment")["with"]
        everything = step(MUTANTS, "all", "Setup build environment")["with"]
        self.assertEqual(changed["rust-cache-shared-key"], everything["rust-cache-shared-key"])
        self.assertEqual(changed["rust-cache-save"], "false")
        self.assertEqual(everything["rust-cache-save"],
                         "${{ github.ref == 'refs/heads/main' && matrix.shard == 0 }}")


class MutantsMutate(unittest.TestCase):
    """cargo-mutants exits 2 when it missed a mutant and 3 when one timed out."""

    def status(self, job, name, cargo_exit):
        with tempfile.TemporaryDirectory() as d:
            bin_dir = os.path.join(d, "bin")
            os.mkdir(bin_dir)
            for tool, code in (("cargo", cargo_exit), ("git", 0)):
                path = os.path.join(bin_dir, tool)
                with open(path, "w", encoding="utf-8") as f:
                    f.write(f"#!/bin/sh\nexit {code}\n")
                os.chmod(path, 0o755)
            env = {"PATH": bin_dir + os.pathsep + os.environ["PATH"], "RUNNER_TEMP": d, "SHARD": "0"}
            return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c",
                                   script(MUTANTS, job, name)], env=env).returncode

    def test_missed_and_timed_out_mutants_pass_and_errors_fail(self):
        for job, name in (("changed", "Mutate the changed functions"), ("all", "Mutate every function")):
            for cargo_exit, want in ((0, 0), (2, 0), (3, 0), (1, 1), (4, 4)):
                self.assertEqual(self.status(job, name, cargo_exit), want, (job, cargo_exit))


class CiPassed(unittest.TestCase):
    def jobs(self):
        with open(os.path.join(ROOT, ".github", "workflows", "ci.yaml"), encoding="utf-8") as f:
            return yaml.safe_load(f)["jobs"]

    def test_it_waits_for_every_job_and_runs_after_a_failed_one(self):
        jobs = self.jobs()
        self.assertEqual(sorted(jobs["ci-passed"]["needs"]), sorted(set(jobs) - {"ci-passed"}))
        self.assertEqual(jobs["ci-passed"]["if"], "${{ always() }}")

    def test_a_failed_or_cancelled_job_fails_it_and_a_skipped_one_does_not(self):
        run = script("ci.yaml", "ci-passed", "Fail when a job failed or was cancelled")
        for results, want in (("success skipped success", 0), ("skipped", 0), ("success failure", 1),
                              ("cancelled success", 1), ("success success cancelled", 1)):
            self.assertEqual(run_step(run, {"RESULTS": results})[0], want, results)
