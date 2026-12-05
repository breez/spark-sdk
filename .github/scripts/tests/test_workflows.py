import os, subprocess, tempfile, unittest
from support import ROOT, step, run_step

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
                         {"contents": "read", "pull-requests": "read", "issues": "read"})

    def test_a_called_review_is_posted(self):
        s = step(REVIEW, "publish", "Publish the review")
        self.assertEqual(s["env"]["POST"],
                         "${{ github.event_name != 'workflow_dispatch' || inputs.post || inputs.loop }}")
        self.assertIn('if [ "$POST" = "true" ]; then', s["run"])
        self.assertNotIn("${{", s["run"])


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
