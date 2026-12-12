#!/usr/bin/env python3
"""Behaviour tests for the CI infrastructure retry and nightly report jobs."""

from __future__ import annotations

import json
import os
import pathlib
import subprocess
import tempfile
import textwrap
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
WORKFLOW = REPO_ROOT / ".github" / "workflows" / "ci-infra-retry.yml"

# A stand-in for gh: GET calls answer from the fixture files, POST calls are
# recorded by their final path segment (the rerun endpoint) and succeed.
FAKE_GH = """#!/bin/bash
for arg in "$@"; do last="$arg"; done
if [[ " $* " == *" --method POST "* ]]; then
  echo "${last##*/}" >> "$FAKE_GH_DIR/posts"
  exit 0
fi
if [[ "$last" == */attempts/*/jobs* ]]; then
  cat "$FAKE_GH_DIR/jobs.json"
else
  cat "$FAKE_GH_DIR/run.json"
fi
"""


def ran(name, conclusion="success", steps=("Set up job", "Run"), runner=7):
    return {
        "name": name,
        "status": "completed",
        "conclusion": conclusion,
        "steps": [{"name": step, "conclusion": "success"} for step in steps],
        "runner_id": runner,
        "runner_name": f"GitHub Actions {runner}",
    }


def never_ran(name, conclusion="cancelled"):
    # The shape GitHub reports for a job that waited for a runner and was
    # cancelled before one was assigned.
    return {
        "name": name,
        "status": "completed",
        "conclusion": conclusion,
        "steps": [],
        "runner_id": 0,
        "runner_name": "",
    }


def failed_in_step(name):
    job = ran(name, conclusion="failure", steps=("Set up job",))
    job["steps"].append({"name": "Run tests", "conclusion": "failure"})
    return job


class CiInfraRetryTests(unittest.TestCase):
    def setUp(self):
        text = WORKFLOW.read_text()
        step = text.split("- name: Inspect failed jobs and retry setup-only failures once\n", 1)[1]
        body = []
        for line in step.split("        run: |\n", 1)[1].splitlines():
            # The block scalar ends at the first non-blank line indented less
            # than its content; anything after it is YAML, not shell.
            if line.strip() and not line.startswith(" " * 10):
                break
            body.append(line)
        self.script = textwrap.dedent("\n".join(body))

    def run_retry(self, jobs, attempt=1):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            (tmp_path / "jobs.json").write_text(json.dumps({"total_count": len(jobs), "jobs": jobs}))
            (tmp_path / "run.json").write_text(json.dumps({"run_attempt": attempt}))
            gh = tmp_path / "gh"
            gh.write_text(FAKE_GH)
            gh.chmod(0o755)
            result = subprocess.run(
                ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", self.script],
                env={
                    **os.environ,
                    "PATH": f"{tmp}:{os.environ['PATH']}",
                    "FAKE_GH_DIR": tmp,
                    "GH_TOKEN": "unused",
                    "REPOSITORY": "owner/repo",
                    "RUN_ID": "1",
                    "GITHUB_STEP_SUMMARY": str(tmp_path / "summary"),
                },
                capture_output=True, text=True, timeout=30, check=False,
            )
            posts_file = tmp_path / "posts"
            posts = posts_file.read_text().split() if posts_file.exists() else []
            return result, posts

    def assert_retried(self, jobs, endpoint):
        result, posts = self.run_retry(jobs)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(posts, [endpoint], result.stdout + result.stderr)

    def assert_declined(self, jobs):
        result, posts = self.run_retry(jobs)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(posts, [], result.stdout + result.stderr)
        self.assertIn("No automatic retry", result.stdout)

    def test_jobs_cancelled_before_a_runner_retry_the_whole_run_once(self):
        # A leaf and the gate both waited for a runner until cancelled.
        self.assert_retried(
            [ran("Tests"), never_ran("Coverage ratchet"), never_ran("CI gate")], "rerun"
        )

    def test_gate_alone_cancelled_before_a_runner_is_retried(self):
        self.assert_retried([ran("Tests"), ran("Coverage ratchet"), never_ran("CI gate")], "rerun")

    def test_gate_failing_because_a_leaf_never_ran_does_not_block_the_retry(self):
        # CI gate's only step aggregates its needs' results; with every other
        # job green, its failure is the result of the need that never ran.
        gate = ran("CI gate", conclusion="failure")
        self.assert_retried([ran("Tests"), never_ran("Coverage ratchet"), gate], "rerun")

    def test_job_cancelled_after_it_started_is_not_retried(self):
        # Cancelled while a step was running, by hand or by a timeout reported
        # as a cancellation: repository code ran, so the run stays red.
        stopped = ran("Coverage ratchet", conclusion="cancelled")
        self.assert_declined([ran("Tests"), stopped, never_ran("CI gate")])

    def test_timed_out_job_beside_a_runnerless_cancel_is_not_retried(self):
        timed_out = ran("Tests", conclusion="timed_out")
        self.assert_declined([timed_out, never_ran("Coverage ratchet"), never_ran("CI gate")])

    def test_timed_out_job_beside_a_setup_only_failure_is_not_retried(self):
        timed_out = ran("Tests", conclusion="timed_out")
        self.assert_declined([timed_out, never_ran("Docs lint", conclusion="failure")])

    def test_any_other_end_state_rules_out_a_retry(self):
        for conclusion in ("timed_out", "startup_failure", "neutral", "action_required", None):
            with self.subTest(conclusion=conclusion):
                other = ran("Docs lint", conclusion=conclusion)
                self.assert_declined([ran("Tests"), other, never_ran("CI gate")])

    def test_job_cancelled_after_a_runner_was_assigned_is_not_retried(self):
        assigned = ran("Coverage ratchet", conclusion="cancelled", steps=())
        self.assert_declined([ran("Tests"), assigned, never_ran("CI gate")])

    def test_test_failure_beside_a_runnerless_cancel_is_not_retried(self):
        self.assert_declined(
            [failed_in_step("Tests"), never_ran("Coverage ratchet"), never_ran("CI gate")]
        )

    def test_setup_only_leaf_failure_still_reruns_failed_jobs(self):
        gate = ran("CI gate", conclusion="failure")
        self.assert_retried(
            [ran("Tests"), never_ran("Docs lint", conclusion="failure"), gate],
            "rerun-failed-jobs",
        )

    def test_gate_failing_with_every_leaf_green_is_not_retried(self):
        gate = failed_in_step("CI gate")
        self.assert_declined([ran("Tests"), ran("Coverage ratchet"), gate])

    def test_second_attempt_is_never_retried(self):
        result, posts = self.run_retry(
            [ran("Tests"), never_ran("Coverage ratchet"), never_ran("CI gate")], attempt=2
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(posts, [])
        self.assertIn("retry budget is exhausted", result.stdout)


class NightlyReportTests(unittest.TestCase):
    REPO = "ohdearquant/khive"

    def setUp(self):
        self.workflow = WORKFLOW.read_text()
        self.job = self.workflow.split("\n  report-nightly:\n", 1)[1]
        self.script = textwrap.dedent(self.job.split("        run: |\n", 1)[1])

    def test_scheduled_main_only_with_scoped_issue_permission(self):
        self.assertIn("types: [completed]", self.workflow)
        self.assertIn("branches: [main]", self.workflow)
        self.assertEqual(self.workflow.count("issues: write"), 1)
        self.assertIn("\n    permissions:\n      issues: write\n    runs-on:", self.job)
        self.assertNotIn("uses:", self.job)
        self.assertNotIn("secrets.", self.job)
        self.assertNotIn("${{", self.script)
        self.assertIn("group: ci-infra-retry-${{ github.event.workflow_run.id }}"
                      "${{ github.event.workflow_run.event == 'schedule' && "
                      "format('-{0}', github.event.workflow_run.run_attempt) || '' }}", self.workflow)
        for name, field in (("RUN_ID", "id"), ("ATTEMPT", "run_attempt"), ("CREATED", "created_at")):
            self.assertIn(name + ": ${{ github.event.workflow_run." + field + " }}", self.job)
        predicate = " ".join(self.job.split("    if: >-\n")[1].split("\n    permissions:")[0].split())
        predicate = predicate.replace("&&", " and ").replace("||", " or ")
        run = {"event": "schedule", "head_branch": "main", "head_repository.full_name": self.REPO,
               "path": ".github/workflows/ci.yml", "conclusion": "failure"}

        def eligible(repo=self.REPO, **overrides):
            expression = predicate.replace("github.repository", repr(repo))
            for name, value in {**run, **overrides}.items():
                expression = expression.replace("github.event.workflow_run." + name, repr(value))
            return eval(expression, {"__builtins__": {}}, {})

        for outcome in ("failure", "cancelled", "timed_out"):
            self.assertTrue(eligible(conclusion=outcome))
        for change in ({"event": "push"}, {"event": "pull_request"}, {"event": "workflow_dispatch"},
                       {"head_branch": "other"}, {"head_repository.full_name": "fork/khive"},
                       {"repo": "fork/khive", "head_repository.full_name": "fork/khive"},
                       {"path": ".github/workflows/other.yml"}, {"conclusion": "success"},
                       {"conclusion": "skipped"}):
            self.assertFalse(eligible(**change), change)

    def report(self, pages="[]", *, error=False, **overrides):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            gh = root / "gh"
            gh.write_text("""#!/bin/bash
set -eu
if [[ "$2" == --method ]]; then
  [[ "$3" == POST && "$4" == repos/ohdearquant/khive/issues ]] || exit 2
  [[ "$5" == -f && "$7" == -f && "$9" == --silent ]] || exit 2
  [[ "$FAIL" != write ]] || exit 1
  printf '%s\\n' "$6" "$8" >> "$DIR/posts"
else
  [[ "$2" == --paginate && "$3" == 'repos/ohdearquant/khive/issues?state=all&since=2026-12-12T06:17:00Z&per_page=100' ]] || exit 2
  printf '%s\\n' "$PAGES"
  [[ "$FAIL" != read ]] || exit 1
fi
""")
            gh.chmod(0o700)
            env = {"PATH": f"{tmp}:{os.environ['PATH']}", "DIR": tmp, "PAGES": pages, "FAIL": "",
                   "RUN_ID": "47", "ATTEMPT": "1", "CREATED": "2026-12-12T06:17:00Z", **overrides}
            result = subprocess.run(["bash", "-c", self.script], env=env, capture_output=True,
                                    text=True, timeout=10)
            self.assertEqual(result.returncode != 0, error, result.stderr)
            post = root / "posts"
            return post.read_text() if post.exists() else ""

    def test_one_issue_per_attempt_including_closed_issues_on_later_pages(self):
        first = self.report()
        title, body = first.split("\n", 1)
        self.assertEqual(title, "title=Nightly CI did not pass (run 47, attempt 1)")
        self.assertIn("https://github.com/ohdearquant/khive/actions/runs/47/attempts/1", body)
        issue = {"title": title[6:], "body": body[5:], "user": {"login": "github-actions[bot]"}}
        for fields in ({"state": "open"}, {"state": "closed", "title": "edited"}, {"body": None}):
            self.assertFalse(self.report("[]\n" + json.dumps([{**issue, **fields}])))
        for fields in ({"pull_request": {}}, {"user": {"login": "other"}}):
            self.assertEqual(self.report(json.dumps([{**issue, **fields}])), first)
        second = self.report(json.dumps([issue]), ATTEMPT="2")
        self.assertIn("/runs/47/attempts/2", second)
        self.assertEqual(second.count("title="), 1)

    def test_refuse_bad_metadata_and_fail_on_api_errors(self):
        for change in ({"RUN_ID": "0"}, {"ATTEMPT": "-1"}, {"RUN_ID": "1/x"},
                       {"CREATED": "bad"}, {"FAIL": "read"}, {"FAIL": "write"},
                       {"pages": ""}, {"pages": "{}"}, {"pages": "invalid"}):
            with self.subTest(change=change):
                self.assertFalse(self.report(error=True, **change))


if __name__ == "__main__":
    unittest.main()
