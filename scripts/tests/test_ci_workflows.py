#!/usr/bin/env python3
"""Contract tests for CI workflow triggers, permissions, and command wiring."""

from __future__ import annotations

import functools
import json
import os
import pathlib
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from unittest import mock

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
WORKFLOWS = REPO_ROOT / ".github" / "workflows"
REPLAY_NAME_PREFIX = "${{ github.event_name == 'workflow_dispatch' && inputs.main_sha != '' && 'Replay ' || '' }}"
# `git commit` and `git fetch` start a detached `git maintenance run --auto` that can still be writing
# under `.git` when a fixture's temporary directory is removed, which fails the cleanup. Every fixture
# repository in this file turns automatic maintenance off.
NO_AUTO_MAINTENANCE = {
    "GIT_CONFIG_COUNT": "1",
    "GIT_CONFIG_KEY_0": "maintenance.auto",
    "GIT_CONFIG_VALUE_0": "false",
}


def commit_maintenance_runs(repo: pathlib.Path, env: dict[str, str], name: str) -> list[str]:
    """Commit one new file in `repo` under `env`; return the trace2 events naming a `git maintenance run`."""
    trace = repo.parent / f"{name}.trace2.json"
    (repo / f"{name}.txt").write_text(f"{name}\n")
    for args in (["add", "--", f"{name}.txt"], ["commit", "-q", "-m", name]):
        subprocess.run(
            ["git", "-c", "core.hooksPath=" + os.devnull, *args], cwd=repo,
            env={**env, "GIT_TRACE2_EVENT": str(trace)}, text=True, capture_output=True,
            timeout=10, check=True,
        )
    return [line for line in trace.read_text().splitlines() if '"maintenance","run"' in line]


def workflow_text(name: str) -> str:
    return (WORKFLOWS / name).read_text()


def indented_block(text: str, key: str, indent: int) -> str:
    lines = text.splitlines()
    marker = f"{' ' * indent}{key}:"
    start = lines.index(marker) + 1
    end = len(lines)
    for index in range(start, len(lines)):
        line = lines[index]
        if line.strip() and len(line) - len(line.lstrip()) <= indent:
            end = index
            break
    return "\n".join(lines[start:end])


def mapping_entries(block: str) -> set[str]:
    return {
        line.strip()
        for line in block.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    }


class UnlockedDependencyWorkflowTests(unittest.TestCase):
    def test_weekly_workflow_uses_throwaway_lockfile_and_reports_all_outcomes(self):
        workflow = workflow_text("unlocked-dependencies.yml")
        triggers = indented_block(workflow, "on", 0)
        self.assertIn("schedule:", triggers)
        self.assertIn("workflow_dispatch:", triggers)
        self.assertNotIn("pull_request:", triggers)
        self.assertNotIn("push:", triggers)
        self.assertEqual(
            mapping_entries(indented_block(workflow, "permissions", 0)),
            {"contents: read"},
        )

        self.assertIn("$RUNNER_TEMP", workflow)
        self.assertIn("cargo update", workflow)
        self.assertIn("cargo check --workspace", workflow)
        self.assertIn("cargo test --workspace", workflow)
        self.assertIn("GITHUB_STEP_SUMMARY", workflow)


def step_block(job, step_name):
    """The text of one `- name: <step_name>` step, up to the next step."""
    return job.split(f"- name: {step_name}", 1)[1].split("\n      - name: ", 1)[0]


class MinioStorageChangeWorkflowTests(unittest.TestCase):
    """Execute the shipped path gate with real, private shallow repositories."""

    def setUp(self):
        self.git = shutil.which("git")
        self.bash = shutil.which("bash")
        self.assertIsNotNone(self.git, "GIT_FIXTURE_TOOL_REQUIRED")
        self.assertIsNotNone(self.bash, "BASH_FIXTURE_TOOL_REQUIRED")

    def _gate_script(self):
        job = indented_block(workflow_text("ci.yml"), "minio-blob-compat", 2)
        step = step_block(job, "Determine whether storage crates changed")
        lines = step.splitlines()
        start = lines.index("        run: |") + 1
        script_lines = []
        for line in lines[start:]:
            if line.strip() and not line.startswith("          "):
                break
            script_lines.append(line)
        script = textwrap.dedent("\n".join(script_lines))
        self.assertTrue(script.strip(), "WORKFLOW_BASH_EXTRACTED")
        return script

    def _git(self, cwd, env, *args, check=True):
        result = subprocess.run(
            [self.git, *args],
            cwd=cwd,
            env=env,
            text=True,
            capture_output=True,
            timeout=30,
            check=False,
        )
        if check:
            self.assertEqual(
                result.returncode,
                0,
                f"GIT_FIXTURE_SETUP: {args!r}\n{result.stdout}\n{result.stderr}",
            )
        return result

    def _shallow_fixture(self, changed_path="README.md"):
        temporary = tempfile.TemporaryDirectory(prefix="minio-workflow-")
        self.addCleanup(temporary.cleanup)
        root = pathlib.Path(temporary.name)
        home = root / "home"
        hooks = root / "empty-hooks"
        home.mkdir()
        hooks.mkdir()
        # No inherited Git config, signing, hooks, credentials, or shell startup
        # files may affect this fixture. Only its private file:// remote is used.
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("GIT_", "BASH_FUNC_")) and key not in {"BASH_ENV", "ENV"}
        }
        env.update(
            HOME=str(home),
            XDG_CONFIG_HOME=str(home / "config"),
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_SYSTEM=os.devnull,
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_TERMINAL_PROMPT="0",
            GIT_ALLOW_PROTOCOL="file",
        )
        config = {
            "user.name": "MinIO workflow fixture",
            "user.email": "minio-workflow@example.invalid",
            "commit.gpgsign": "false",
            "tag.gpgsign": "false",
            "core.hooksPath": str(hooks),
            "core.autocrlf": "false",
            "core.quotePath": "true",
            "maintenance.auto": "false",
        }
        env["GIT_CONFIG_COUNT"] = str(len(config))
        for index, (key, value) in enumerate(config.items()):
            env[f"GIT_CONFIG_KEY_{index}"] = key
            env[f"GIT_CONFIG_VALUE_{index}"] = value

        source = root / "source"
        remote = root / "remote.git"
        checkout = root / "checkout"
        self._git(root, env, "init", "--bare", str(remote))
        self._git(root, env, "init", "--initial-branch=main", str(source))
        (source / "crates").mkdir()
        (source / "crates" / ".keep").write_text("fixture working directory\n")
        (source / "README.md").write_text("base revision\n")
        self._git(source, env, "add", "--all")
        self._git(source, env, "commit", "-m", "base fixture")
        base = self._git(source, env, "rev-parse", "HEAD").stdout.strip()
        changed = source / changed_path
        changed.parent.mkdir(parents=True, exist_ok=True)
        changed.write_text("changed revision\n")
        self._git(source, env, "add", "--all")
        self._git(source, env, "commit", "-m", "change fixture")
        head = self._git(source, env, "rev-parse", "HEAD").stdout.strip()
        remote_url = remote.as_uri()
        self._git(source, env, "push", remote_url, "HEAD:refs/heads/main")
        self._git(
            root, env, "clone", "--depth=1", "--no-local", "--branch", "main",
            remote_url, str(checkout),
        )
        self.assertEqual(
            self._git(checkout, env, "rev-parse", "HEAD").stdout.strip(),
            head,
            "SHALLOW_CHECKOUT_IS_CHANGED_REVISION",
        )
        self.assertEqual(
            self._git(checkout, env, "rev-parse", "--is-shallow-repository").stdout.strip(),
            "true",
            "FIXTURE_IS_DEPTH_ONE_CLONE",
        )
        self.assertNotEqual(
            self._git(checkout, env, "cat-file", "-e", f"{base}^{{commit}}", check=False).returncode,
            0,
            "SHALLOW_PARENT_INITIALLY_ABSENT",
        )
        return checkout, base, env

    def _run_gate(self, checkout, env, *, event="pull_request", pr_base="", push_before=""):
        output = checkout.parent / "github-output"
        gate_env = {
            **env,
            "EVENT_NAME": event,
            "PR_BASE_SHA": pr_base,
            "PUSH_BEFORE_SHA": push_before,
            "GITHUB_OUTPUT": str(output),
        }
        result = subprocess.run(
            [self.bash, "--noprofile", "--norc", "-c", self._gate_script()],
            cwd=checkout / "crates",
            env=gate_env,
            text=True,
            capture_output=True,
            timeout=30,
            check=False,
        )
        self.assertEqual(
            result.returncode,
            0,
            f"WORKFLOW_BASH_SUCCEEDED\n{result.stdout}\n{result.stderr}",
        )
        self.assertTrue(output.is_file(), "WORKFLOW_OUTPUT_WAS_WRITTEN")
        return output.read_text()

    def _assert_base_fetched(self, checkout, base, env):
        self.assertEqual(
            self._git(checkout, env, "cat-file", "-e", f"{base}^{{commit}}", check=False).returncode,
            0,
            "COMPARISON_BASE_WAS_FETCHED",
        )

    def test_fixture_git_turns_off_auto_maintenance(self):
        checkout, _base, env = self._shallow_fixture()
        result = self._git(checkout, env, "config", "--get", "maintenance.auto")
        self.assertEqual(result.stdout.strip(), "false")

    def test_pull_request_nonstorage_change_fetches_missing_base(self):
        checkout, base, env = self._shallow_fixture()
        self.assertEqual(
            self._run_gate(checkout, env, pr_base=base),
            "run=false\n",
            "PR_BASE_FETCH_SKIPS_NONSTORAGE",
        )
        self._assert_base_fetched(checkout, base, env)

    def test_push_nonstorage_change_fetches_missing_base(self):
        checkout, base, env = self._shallow_fixture()
        self.assertEqual(
            self._run_gate(checkout, env, event="push", push_before=base),
            "run=false\n",
            "PUSH_BASE_FETCH_SKIPS_NONSTORAGE",
        )
        self._assert_base_fetched(checkout, base, env)

    def _assert_protected_path(self, path, marker):
        checkout, base, env = self._shallow_fixture(path)
        self.assertEqual(
            self._run_gate(checkout, env, pr_base=base), "run=true\n", marker,
        )
        self._assert_base_fetched(checkout, base, env)

    def test_database_path_runs_minio_after_fetching_base(self):
        self._assert_protected_path("crates/khive-db/src/fixture.rs", "DATABASE_PATH_RUNS_MINIO")

    def _assert_quoted_database_path(self, path, marker):
        checkout, base, env = self._shallow_fixture(path)
        self.assertEqual(self._run_gate(checkout, env, pr_base=base), "run=true\n", marker)
        self._assert_base_fetched(checkout, base, env)
        listed = self._git(checkout, env, "diff", "--name-only", base, "HEAD").stdout
        self.assertTrue(
            listed.startswith('"'),
            f"{marker}: fixture must expose Git's C-quoted name: {listed!r}",
        )

    def test_nonascii_database_path_runs_minio_after_fetching_base(self):
        self._assert_quoted_database_path(
            "crates/khive-db/tests/é.rs", "NONASCII_DATABASE_PATH_RUNS_MINIO",
        )

    def test_tab_in_database_path_runs_minio_after_fetching_base(self):
        self._assert_quoted_database_path(
            "crates/khive-db/tests/a\tb.rs", "TAB_DATABASE_PATH_RUNS_MINIO",
        )

    def test_storage_path_runs_minio_after_fetching_base(self):
        self._assert_protected_path("crates/khive-storage/src/fixture.rs", "STORAGE_PATH_RUNS_MINIO")

    def test_blob_contract_path_runs_minio_after_fetching_base(self):
        self._assert_protected_path("docs/adr/ADR-111-fixture.md", "BLOB_CONTRACT_PATH_RUNS_MINIO")

    def test_ci_workflow_path_runs_minio_after_fetching_base(self):
        self._assert_protected_path(".github/workflows/ci.yml", "CI_WORKFLOW_PATH_RUNS_MINIO")

    def test_workspace_manifest_path_runs_minio_after_fetching_base(self):
        self._assert_protected_path("crates/Cargo.toml", "WORKSPACE_MANIFEST_PATH_RUNS_MINIO")

    def test_workspace_lockfile_path_runs_minio_after_fetching_base(self):
        self._assert_protected_path("crates/Cargo.lock", "WORKSPACE_LOCKFILE_PATH_RUNS_MINIO")

    def test_renaming_database_conformance_to_unprotected_crate_runs_minio(self):
        protected = "crates/khive-db/tests/blob_conformance.rs"
        unprotected = "crates/khive-types/tests/blob_conformance.rs"
        checkout, _, env = self._shallow_fixture(protected)
        base = self._git(checkout, env, "rev-parse", "HEAD").stdout.strip()
        (checkout / unprotected).parent.mkdir(parents=True)
        self._git(checkout, env, "mv", protected, unprotected)
        self._git(checkout, env, "commit", "-m", "move conformance out of database crate")
        # Pin the fixture to the behavior that hid the protected old path.
        # The shipped script must override this with --no-renames.
        self._git(checkout, env, "config", "diff.renames", "true")
        self.assertEqual(
            self._git(checkout, env, "diff", "--name-status", base, "HEAD").stdout,
            f"R100\t{protected}\t{unprotected}\n",
            "FIXTURE_IS_PROTECTED_TO_UNPROTECTED_RENAME",
        )
        self.assertEqual(
            self._git(checkout, env, "diff", "--name-only", base, "HEAD").stdout,
            f"{unprotected}\n",
            "DEFAULT_RENAME_DIFF_HIDES_PROTECTED_SOURCE",
        )
        self.assertEqual(
            self._run_gate(checkout, env, pr_base=base),
            "run=true\n",
            "RENAMED_DATABASE_SOURCE_RUNS_MINIO",
        )

    def test_missing_base_runs_minio(self):
        checkout, _, env = self._shallow_fixture()
        self.assertEqual(
            self._run_gate(checkout, env), "run=true\n", "MISSING_BASE_RUNS_MINIO",
        )

    def test_new_branch_zero_push_base_runs_minio(self):
        checkout, _, env = self._shallow_fixture()
        self.assertEqual(
            self._run_gate(checkout, env, event="push", push_before="0" * 40),
            "run=true\n",
            "ZERO_PUSH_BASE_RUNS_MINIO",
        )

    def test_unresolvable_base_runs_minio(self):
        checkout, _, env = self._shallow_fixture()
        self.assertEqual(
            self._run_gate(checkout, env, pr_base="f" * 40),
            "run=true\n",
            "UNRESOLVABLE_BASE_RUNS_MINIO",
        )

    def test_non_sha_local_ref_runs_minio(self):
        checkout, _, env = self._shallow_fixture()
        self.assertEqual(
            self._run_gate(checkout, env, pr_base="HEAD"),
            "run=true\n",
            "NON_SHA_BASE_RUNS_MINIO",
        )

    def test_manual_event_runs_minio_even_with_comparable_payload_bases(self):
        checkout, base, env = self._shallow_fixture()
        self._git(checkout, env, "fetch", "--no-tags", "--depth=1", "origin", base)
        self.assertEqual(
            self._run_gate(
                checkout, env, event="workflow_dispatch", pr_base=base, push_before=base,
            ),
            "run=true\n",
            "MANUAL_EVENT_RUNS_MINIO",
        )

    def test_scheduled_event_runs_minio_even_with_comparable_payload_bases(self):
        checkout, base, env = self._shallow_fixture()
        self._git(checkout, env, "fetch", "--no-tags", "--depth=1", "origin", base)
        self.assertEqual(
            self._run_gate(
                checkout, env, event="schedule", pr_base=base, push_before=base,
            ),
            "run=true\n",
            "SCHEDULED_EVENT_RUNS_MINIO",
        )

    def test_locally_present_base_skips_nonstorage_without_remote(self):
        checkout, base, env = self._shallow_fixture()
        self._git(checkout, env, "fetch", "--no-tags", "--depth=1", "origin", base)
        self._git(checkout, env, "remote", "remove", "origin")
        self.assertEqual(
            self._run_gate(checkout, env, pr_base=base),
            "run=false\n",
            "LOCAL_BASE_NEEDS_NO_REMOTE",
        )

    def test_diff_failure_runs_minio(self):
        checkout, base, env = self._shallow_fixture()
        wrappers = checkout.parent / "wrappers"
        wrappers.mkdir()
        trace = checkout.parent / "diff-failure-trace"
        wrapper = wrappers / "git"
        wrapper.write_text(
            "#!/bin/sh\n"
            'if [ "$1" = "diff" ]; then\n'
            '  printf "%s\\n" "forced diff failure" >> "$CI_DIFF_FAILURE_TRACE"\n'
            "  exit 73\n"
            "fi\n"
            f"exec {shlex.quote(self.git)} \"$@\"\n"
        )
        wrapper.chmod(0o700)
        gate_env = {
            **env,
            "PATH": f"{wrappers}{os.pathsep}{env.get('PATH', os.defpath)}",
            "CI_DIFF_FAILURE_TRACE": str(trace),
        }
        self.assertEqual(
            self._run_gate(checkout, gate_env, pr_base=base),
            "run=true\n",
            "DIFF_FAILURE_RUNS_MINIO",
        )
        self.assertTrue(trace.is_file(), "DIFF_FAILURE_WAS_EXERCISED")
        self.assertEqual(trace.read_text(), "forced diff failure\n", "ONLY_DIFF_WAS_FORCED_TO_FAIL")
        self._assert_base_fetched(checkout, base, env)


class MinioCacheWorkflowTests(unittest.TestCase):
    def test_only_main_pushes_save_the_pinned_go_cache(self):
        job = indented_block(workflow_text("ci.yml"), "minio-blob-compat", 2)
        setup = job.split("uses: actions/setup-go@", 1)[1].split("\n      - ", 1)[0]
        paths = step_block(job, "Locate MinIO Go caches")
        restore = step_block(job, "Restore MinIO Go caches")
        save = step_block(job, "Save MinIO Go caches")
        changed = "steps.changed.outputs.run == 'true'"
        for step in (setup, paths, restore):
            self.assertEqual(re.findall(r"(?m)^        if: (.+)$", step), [changed])
        self.assertIn('go-version: "1.24.8"', setup)
        self.assertIn("cache: false", mapping_entries(setup))
        self.assertIn("hashFiles('.minio-src/go.sum')", paths)
        script = textwrap.dedent(paths.split("        run: |\n", 1)[1])
        fake_go = """go() {
          case "$*" in
            "env GOVERSION") echo go1.24.8 ;;
            "env GOMODCACHE GOCACHE") printf '/go/pkg/mod\\n/build cache\\n' ;;
            *) exit 1 ;;
          esac
        }
        """
        with tempfile.TemporaryDirectory() as temp:
            output = pathlib.Path(temp) / "output"
            result = subprocess.run(
                ["bash", "-e", "-c", fake_go + script], cwd=temp, capture_output=True, text=True, timeout=5,
                env={"GITHUB_OUTPUT": str(output), "RUNNER_OS": "Linux", "RUNNER_ARCH": "X64", "GO_SUM": "checksum"},
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output.read_text().splitlines(), [
                "key=minio-Linux-X64-go1.24.8-checksum", "paths<<EOF", "/go/pkg/mod", "/build cache", "EOF",
            ])
        self.assertIn("key: ${{ steps.minio-go.outputs.key }}", restore)
        self.assertIn("key: ${{ steps.minio-cache.outputs.cache-primary-key }}", save)
        for step, action in ((restore, "restore"), (save, "save")):
            self.assertIn(f"uses: actions/cache/{action}@v4", step)
            self.assertIn("path: ${{ steps.minio-go.outputs.paths }}", step)
        self.assertEqual(job.count("uses: actions/cache"), 2)
        self.assertLess(job.index("Restore MinIO Go caches"), job.index("go mod verify"))
        self.assertLess(job.index("Stop MinIO"), job.index("Save MinIO Go caches"))
        self.assertEqual(re.findall(r"(?m)^        if: (.+)$", save), [
            f"{changed} && github.event_name == 'push' && github.ref == 'refs/heads/main'"
            " && steps.minio-cache.outputs.cache-hit != 'true' && steps.minio-cache.outputs.cache-primary-key != ''"
        ])


class MinioReadinessTests(unittest.TestCase):
    def test_waits_for_writes_on_the_started_server(self):
        job = indented_block(workflow_text("ci.yml"), "minio-blob-compat", 2)
        step = step_block(job, "Build and start MinIO")
        loop = step[step.index("          for _ in "):].split("\n      #", 1)[0]
        commands = r"""
attempt=1
sleep() { [[ "$1" == 1 ]] || exit 92; attempt=$((attempt + 1)); }
curl() {
    echo "$*" >> "$RUNNER_TEMP/probes"
    case "$mode:$attempt" in
        offline:1) echo 200; return 7 ;;
        starting:1|unavailable:*) echo 503 ;;
        redirect:*) echo 302 ;;
        *) echo 200 ;;
    esac
}
kill() { [[ "$*" == "-0 123" && "$mode" != dead ]]; }
ss() {
    if [[ "$mode" == other ]]; then echo pid=1234,; else echo pid=123,; fi
}
"""
        for mode, count, code in (
            ("ready", 1, 0), ("offline", 2, 0), ("starting", 2, 0),
            ("unavailable", 30, 1), ("redirect", 30, 1), ("dead", 1, 1), ("other", 1, 1),
        ):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                root = pathlib.Path(tmp)
                (root / "minio.pid").write_text("123\n")
                (root / "minio.log").touch()
                result = subprocess.run(
                    ["bash", "-ec", commands + textwrap.dedent(loop)], cwd=tmp,
                    env={"RUNNER_TEMP": tmp, "mode": mode, "PATH": os.environ["PATH"]},
                    text=True, capture_output=True, timeout=10,
                )
                self.assertEqual(result.returncode, code, result.stdout + result.stderr)
                probes = (root / "probes").read_text().splitlines()
                self.assertEqual(len(probes), count)
                for probe in probes:
                    self.assertIn("http://127.0.0.1:9000/minio/health/cluster", probe.split())
                    self.assertIn("%{http_code}", probe.split())
                    self.assertIn("--connect-timeout 5 --max-time 10", probe)
                if mode == "unavailable":
                    self.assertEqual(result.stderr.splitlines()[-1], "MinIO did not become healthy in time")


class PostgresStoreWorkflowTests(unittest.TestCase):
    def test_store_suites_on_the_server_and_transaction_pooler(self):
        job = indented_block(workflow_text("ci.yml"), "postgres-store", 2)
        store = "test --locked -p khive-db-postgres --features postgres"
        reads = "test --locked -p khive-pack-kg --features postgres --test postgres_bound_reads"
        packs = ("test --locked -p khive-pack-charter -p khive-pack-comm -p khive-pack-gtd "
                 "-p khive-pack-knowledge -p khive-pack-memory --features postgres --test postgres_statements")
        pooled = (store + " --test live --test pack_schema --test pool --test pools --test reads"
                  " --test sql_access --test trait_suite --test write_unit --test writer_claim")
        # Record only the destinations and arguments. No external command is on PATH.
        record = """cargo() {
            printf '%s %s %s\\n' "${KHIVE_TEST_POSTGRES_URL#*@}" "${KHIVE_TEST_POSTGRES_NO_VECTOR_URL#*@}" "$*"
        }
        """
        for label, port, commands in (
            ("on the server's port", 5432, [store + " --tests", reads, packs]),
            ("through the transaction pooler", 6432, [pooled, reads]),
        ):
            with self.subTest(port=port):
                step = step_block(job, "Store integration tests " + label)
                self.assertIn('KHIVE_TEST_POSTGRES_REQUIRED: "1"', step)
                self.assertEqual(re.findall(r"(?m)^        if: (.+)$", step), ["steps.changed.outputs.run == 'true'"])
                script = textwrap.dedent(step.split("        run: |\n", 1)[1])
                result = subprocess.run(
                    [shutil.which("bash"), "-eu", "-c", record + script], timeout=5, capture_output=True, text=True,
                    env={"PATH": os.devnull, "PG_USER": "u", "PG_PASSWORD": "p", "PG_DATABASE": "d"},
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                target = f"127.0.0.1:{port}/d?sslmode=disable"
                no_vector = "127.0.0.1:5432/d_novector?sslmode=disable"
                self.assertEqual(result.stdout.splitlines(), [f"{target} {no_vector} {cmd}" for cmd in commands])


class CoverageRatchetWorkflowTests(unittest.TestCase):
    def test_measurement_job_reports_compute_unavailability(self):
        workflow = workflow_text("ci.yml")
        self.assertIn("  coverage-measurement:", workflow)
        measurement = indented_block(workflow, "coverage-measurement", 2)

        # The job was named "(advisory)" while a missing measurement left the
        # gate green. It is not advisory now: the step below turns an absent
        # measurement into a failing job, so the name would misdescribe it.
        self.assertIn("name: " + REPLAY_NAME_PREFIX + "Coverage measurement\n", measurement)
        self.assertNotIn("advisory", measurement)
        self.assertIn("id: compute_coverage", measurement)
        self.assertIn("continue-on-error: true", measurement)
        self.assertIn(
            "available: ${{ steps.compute_coverage.outcome == 'success' }}",
            measurement,
        )
        self.assertIn("if: steps.compute_coverage.outcome != 'success'", measurement)
        self.assertIn("Coverage measurement unavailable", measurement)
        self.assertIn("GITHUB_STEP_SUMMARY", measurement)

    def test_ratchet_requires_available_measurement_and_gate_tracks_both_jobs(self):
        workflow = workflow_text("ci.yml")
        measurement = indented_block(workflow, "coverage-measurement", 2)
        ratchet = indented_block(workflow, "coverage-ratchet", 2)
        gate = indented_block(workflow, "ci-gate", 2)

        self.assertIn("needs: [resolve-revision, coverage-measurement, changed-paths]", ratchet)
        self.assertIn(
            "if: needs.resolve-revision.result == 'success' && "
            "needs.coverage-measurement.result == 'success' && "
            "needs.coverage-measurement.outputs.available == 'true'",
            step_block(ratchet, "Check coverage does not regress"),
        )
        self.assertNotIn("cargo llvm-cov", ratchet)
        self.assertIn("Check coverage does not regress", ratchet)
        self.assertIn("- coverage-measurement", gate)
        self.assertIn("- coverage-ratchet", gate)

        self.assertIn(
            "current: ${{ steps.compute_coverage.outputs.current }}", measurement
        )
        self.assertIn(
            "CURRENT_COVERAGE: ${{ needs.coverage-measurement.outputs.current }}",
            ratchet,
        )

    def test_measurement_reporting_step_is_best_effort(self):
        measurement = indented_block(workflow_text("ci.yml"), "coverage-measurement", 2)
        # Bounded to this step. Unbounded, the tail of the job satisfied the
        # continue-on-error assertion from whatever step came next, and a step
        # that must NOT be best-effort now follows this one.
        report_step = step_block(measurement, "Report unavailable coverage measurement")

        self.assertIn("continue-on-error: true", report_step)
        self.assertIn("Coverage measurement unavailable", report_step)

    def test_absent_measurement_fails_the_job(self):
        measurement = indented_block(workflow_text("ci.yml"), "coverage-measurement", 2)
        fail_step = step_block(measurement, "Fail when no measurement was produced")

        self.assertIn("if: steps.compute_coverage.outcome != 'success'", fail_step)
        self.assertNotIn("continue-on-error", fail_step)
        self.assertIn("exit 1", fail_step)

    def test_measuring_budget_stays_inside_the_job_budget(self):
        measurement = indented_block(workflow_text("ci.yml"), "coverage-measurement", 2)
        job = re.findall(r"(?m)^    timeout-minutes: (\d+)$", measurement)
        compute = step_block(measurement, "Compute coverage")
        step = re.findall(r"(?m)^        timeout-minutes: (\d+)$", compute)
        self.assertEqual((len(job), len(step)), (1, 1))
        # Preserve the 1.37x margin against the slowest completed instrumented
        # run, 54m04s (3244 s), rounding up to whole minutes.
        derived_floor = (3244 * 137 + 5999) // 6000
        self.assertGreaterEqual(int(step[0]), derived_floor)
        # A job-level timeout cancels the job, and a cancelled job is neither
        # success nor skipped, so the step budget has to expire first for the
        # reporting and failing steps above to run at all.
        self.assertLess(int(step[0]), int(job[0]))

    def test_measurement_limits_what_it_writes_and_logs_the_split(self):
        measurement = indented_block(workflow_text("ci.yml"), "coverage-measurement", 2)
        # The measurement took the runner's only volume to about 1 GiB free and
        # the store's free-space floor refused test writes under /tmp. The
        # space was the instrumented build tree, so it is built with no debug
        # info and no incremental caches.
        env = mapping_entries(indented_block(measurement, "env", 4))
        self.assertIn('CARGO_PROFILE_DEV_DEBUG: "0"', env)
        self.assertIn('CARGO_PROFILE_TEST_DEBUG: "0"', env)
        self.assertIn('CARGO_INCREMENTAL: "0"', env)
        self.assertNotIn("TMPDIR", measurement)
        self.assertNotIn("/mnt", measurement)
        compute = step_block(measurement, "Compute coverage")
        # The free space before and after the measurement is in every log,
        # including a run whose measurement failed, beside how the target,
        # the raw profiles and the temporary files split the space used.
        self.assertLess(compute.index("df -h /"), compute.index("cargo llvm-cov"))
        after = step_block(measurement, "Disk after coverage")
        self.assertIn("if: always()", after)
        self.assertIn("continue-on-error: true", after)
        self.assertIn("df -h /", after)
        self.assertIn('du -sh "$target"/debug/*', after)
        self.assertIn("-name '*.profraw'", after)
        self.assertIn("du -sxh /tmp", after)


class AutoMergeGuardWorkflowTests(unittest.TestCase):
    def test_push_guard_has_only_required_write_permissions(self):
        workflow = workflow_text("ci.yml")
        guard = indented_block(workflow, "automerge-push-guard", 2)
        permissions = mapping_entries(indented_block(guard, "permissions", 4))
        self.assertEqual(permissions, {"contents: write", "pull-requests: write"})


class AggregateGateWorkflowTests(unittest.TestCase):
    # The push guard has its own eligibility predicate. The lane jobs carry
    # DOCS_LANE_PREDICATE and skip on a change that touches only Markdown no
    # code names. The coverage jobs also carry SCOPE_PREDICATE and skip on a
    # pull request whose test scope is a crate list (ADR-205). always() admits
    # a job after failed dependencies; it is not such a predicate.
    CONDITIONAL_JOBS = {"automerge-push-guard"}
    FORGIVEN_SKIPS = {"automerge-push-guard"}
    DOCS_LANE_PREDICATE = "needs.changed-paths.outputs.docs_only != 'true'"
    PYTHON_PREDICATE = "needs.changed-paths.outputs.python_only != 'true'"
    SCOPE_PREDICATE = ("(needs.changed-paths.outputs.test_scope == 'full'"
                       " || needs.changed-paths.outputs.test_scope == '')")
    SCOPED_SKIP_JOBS = {"coverage-measurement", "coverage-ratchet"}
    # A draft pull request skips every lane job until it is marked ready; the gate refuses a draft by name.
    DRAFT_PREDICATE = "github.event.pull_request.draft != true"
    # Coverage runs on main pushes, the nightly run and manual dispatches only; the gate forgives its skip
    # on pull requests and integration pushes (COVERAGE_SKIPS).
    EVENT_PREDICATE = ("github.event_name != 'pull_request'"
                       " && !startsWith(github.ref, 'refs/heads/integration/')")
    EVENT_SKIP_JOBS = SCOPED_SKIP_JOBS
    DOCS_LANE_JOBS = {
        "ci", "check-windows", "khive-py", "kg-editor", "supply-chain", "doc-build",
        "dependency-review", "coverage-measurement", "coverage-ratchet",
        "wasm-parity", "vamana-portability", "minio-blob-compat", "postgres-store",
        "core-only", "release-checks", "channel-tests", "s3-blob-tests",
        "clippy-checks",
    }
    # Every job that skips on the documentation lane is a gate dependency, so none is ungated.
    UNGATED_DOCS_LANE_JOBS = set()
    PYTHON_SKIPS = DOCS_LANE_JOBS - SCOPED_SKIP_JOBS - {"khive-py", "dependency-review"}
    CORE_CONDITION = (f"(({DOCS_LANE_PREDICATE} && {PYTHON_PREDICATE}) || "
                      "(github.event_name == 'pull_request' && startsWith(github.head_ref, 'train/')))"
                      f" && {DRAFT_PREDICATE}")
    EXACT_CONDITIONS = {
        "core-only": CORE_CONDITION,
        "dependency-review": (
            f"always() && {DOCS_LANE_PREDICATE} && {DRAFT_PREDICATE}"
            " && (github.event_name != 'pull_request' || needs.resolve-revision.result != 'cancelled')"
        ),
    }

    def setUp(self):
        self.workflow = workflow_text("ci.yml")
        self.gate = indented_block(self.workflow, "ci-gate", 2)
        self.needs = {
            line.strip().removeprefix("- ")
            for line in indented_block(self.gate, "needs", 4).splitlines()
        }
        step = self.gate.split("- name: Check aggregated job results\n", 1)[1]
        self.script = textwrap.dedent(step.split("        run: |\n", 1)[1])

    def run_gate(self, results, docs_only="false", classifier=None, test_scope="full", coverage_skips=None,
                 python_only=None, event="pull_request", train=False):
        """test_scope=None leaves the output unset, as when the scope step did not run."""
        needs = {job: {"result": result} for job, result in results.items()}
        if "changed-paths" in needs:
            if classifier is not None:
                needs["changed-paths"]["result"] = classifier
            needs["changed-paths"]["outputs"] = {"docs_only": docs_only}
            if python_only is not None:
                needs["changed-paths"]["outputs"]["python_only"] = python_only
            if test_scope is not None:
                needs["changed-paths"]["outputs"]["test_scope"] = test_scope
        return subprocess.run(
            ["bash", "-e", "-c", self.script],
            env={**{k: v for k, v in os.environ.items() if k != "COVERAGE_SKIPS"}, "NEEDS": json.dumps(needs),
                 "GITHUB_EVENT_NAME": event, "CORE_TRAIN": str(train).lower(),
                 **({} if coverage_skips is None else {"COVERAGE_SKIPS": coverage_skips})},
            capture_output=True, text=True, timeout=5, check=False,
        )

    def job_conditions(self, job):
        return re.findall(r"(?m)^    if: (.+)$", indented_block(self.workflow, job, 2))

    def lane_conditions(self, job):
        if job in self.EXACT_CONDITIONS:
            return [[self.EXACT_CONDITIONS[job]]]
        predicate = self.DOCS_LANE_PREDICATE
        if job in self.PYTHON_SKIPS:
            predicate += " && " + self.PYTHON_PREDICATE
        if job in self.SCOPED_SKIP_JOBS:
            predicate = f"{predicate} && {self.SCOPE_PREDICATE} && {self.EVENT_PREDICATE}"
        else:
            predicate = f"{predicate} && {self.DRAFT_PREDICATE}"
        return [[predicate], [f"always() && {predicate}"]]

    def test_docs_lane_jobs_and_the_gate_list_are_one_set(self):
        # Every job in the workflow, not only the gate's dependencies: a job that takes the predicate and is
        # missing from the gate's needs would otherwise be invisible here.
        jobs = re.findall(r"(?m)^  ([a-z][a-z0-9-]*):$", self.workflow.split("jobs:\n", 1)[1])
        self.assertIn("ci-gate", jobs)
        carrying = {
            job for job in jobs
            if any(self.DOCS_LANE_PREDICATE in condition for condition in self.job_conditions(job))
        }
        self.assertEqual(carrying, self.DOCS_LANE_JOBS | self.UNGATED_DOCS_LANE_JOBS)
        self.assertEqual(carrying & self.needs, self.DOCS_LANE_JOBS)
        self.assertEqual(carrying - self.needs, self.UNGATED_DOCS_LANE_JOBS)
        lists = [set(re.findall(r'"([a-z0-9-]+)"', block.split("]", 1)[0]))
                 for block in self.script.split("then [")[1:]]
        self.assertEqual(lists, [self.DOCS_LANE_JOBS, self.PYTHON_SKIPS, self.SCOPED_SKIP_JOBS, self.EVENT_SKIP_JOBS])
        self.assertEqual({job for job in jobs if any(self.PYTHON_PREDICATE in condition
                                                     for condition in self.job_conditions(job))}, self.PYTHON_SKIPS)
        scoped = {
            job for job in jobs
            if any(self.SCOPE_PREDICATE in condition for condition in self.job_conditions(job))
        }
        self.assertEqual(scoped, self.SCOPED_SKIP_JOBS)
        for job in sorted(self.DOCS_LANE_JOBS | self.UNGATED_DOCS_LANE_JOBS):
            with self.subTest(job=job):
                self.assertIn(self.job_conditions(job), self.lane_conditions(job))
                needs_line = re.search(r"(?m)^    needs: (.+)$", indented_block(self.workflow, job, 2))
                self.assertIn("changed-paths", needs_line.group(1))
        for job in ["changed-paths", "docs", "secret-scan", "data-leak-guard", "marketplace",
                    "resolve-revision", "ci-gate"]:
            with self.subTest(kept=job):
                self.assertNotIn(self.DOCS_LANE_PREDICATE, indented_block(self.workflow, job, 2))
        self.assertIn("- changed-paths", indented_block(self.gate, "needs", 4))

    def test_core_eligibility_mode_and_required_train_result(self):
        job = indented_block(self.workflow, "core-only", 2)
        mode = re.search(r"(?m)^      CORE_FULL: \$\{\{ (.+) \}\}$", job)[1]
        gate = re.search(r"(?m)^          CORE_TRAIN: \$\{\{ (.+) \}\}$", self.gate)[1]
        # Run the same restricted expressions as the matrix test, including GitHub's case folding.
        def evaluate(expression):
            for key, value in context.items():
                expression = expression.replace(key, repr(value))
            expression = expression.replace("&&", " and ").replace("||", " or ")
            scope = {"true": True, "startsWith": lambda value, prefix: value.lower().startswith(prefix)}
            return eval(expression, {"__builtins__": {}}, scope)

        for event, head, train, full in (
            ("pull_request", "work/member", False, False),
            ("pull_request", "split/stacked", False, False),
            ("pull_request", "train-branch", False, False),
            ("pull_request", "other/train/member", False, False),
            ("pull_request", "train/1213", True, True),
            ("push", "", False, False),
            ("push", "train/push", False, False),
            ("schedule", "", False, True),
            ("workflow_dispatch", "", False, True),
        ):
            for draft, docs, python in ((False, False, False), (True, False, False),
                                        (False, True, False), (False, False, True)):
                if event != "pull_request" and (draft or python or (docs and event != "push")):
                    continue
                context = {
                    "github.event_name": event, "github.head_ref": head,
                    "github.event.pull_request.draft": draft,
                    "needs.changed-paths.outputs.docs_only": str(docs).lower(),
                    "needs.changed-paths.outputs.python_only": str(python).lower(),
                }
                with self.subTest(context=context):
                    self.assertEqual(evaluate(self.job_conditions("core-only")[0]),
                                     not draft and (train or not (docs or python)))
                    self.assertEqual(evaluate(mode), full)
                    self.assertEqual(evaluate(gate), train)
        for lane, args in ((self.DOCS_LANE_JOBS, {"docs_only": "true"}),
                           (self.PYTHON_SKIPS, {"python_only": "true"})):
            results = {job: "skipped" if job in lane else "success" for job in self.needs}
            for outcome in ("success", "skipped", "failure", "cancelled"):
                results["core-only"] = outcome
                result = self.run_gate(results, train=True, **args)
                self.assertEqual(result.returncode, 0 if outcome == "success" else 1, result.stdout)

    def test_docs_only_push_skips_core_only_after_successful_classification(self):
        results = {job: "skipped" if job in self.DOCS_LANE_JOBS else "success" for job in self.needs}
        self.assertEqual(results["core-only"], "skipped")
        for coverage_skips in ("false", "true"):  # main and integration pushes
            for docs, classifier, core in (
                ("true", "success", "skipped"), ("false", "success", "skipped"),
                ("true", "failure", "skipped"), ("true", "skipped", "skipped"),
                ("true", "success", "failure"), ("true", "success", "cancelled"),
            ):
                with self.subTest(coverage_skips=coverage_skips, docs=docs, classifier=classifier, core=core):
                    result = self.run_gate({**results, "core-only": core}, event="push", test_scope=None,
                                           docs_only=docs, classifier=classifier, coverage_skips=coverage_skips)
                    allowed = docs == "true" and classifier == "success" and core == "skipped"
                    self.assertEqual(result.returncode, 0 if allowed else 1, result.stdout + result.stderr)

    def test_python_skips_need_positive_classification_and_all_retained_checks(self):
        results = {job: "skipped" if job in self.PYTHON_SKIPS else "success" for job in self.needs}
        allowed = self.run_gate(results, python_only="true")
        self.assertEqual(allowed.returncode, 0, allowed.stdout + allowed.stderr)
        for args in ({}, {"python_only": "false"}, {"python_only": "TRUE"},
                     {"python_only": "true", "classifier": "failure"},
                     {"python_only": "true", "event": "push"}):
            with self.subTest(args=args):
                self.assertNotEqual(self.run_gate(results, **args).returncode, 0)
        for job in ("khive-py", "dependency-review", "docs", "marketplace", "secret-scan", "data-leak-guard"):
            with self.subTest(job=job):
                result = self.run_gate({**results, job: "skipped"}, python_only="true")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(job, result.stdout)
        for outcome in ("failure", "cancelled"):
            self.assertNotEqual(self.run_gate({**results, "ci": outcome}, python_only="true").returncode, 0)

    def test_coverage_skips_are_forgiven_only_on_pull_requests_and_integration_pushes(self):
        for coverage_skips in ("true", "false", None, "TRUE"):
            for job in sorted(self.needs):
                with self.subTest(coverage_skips=coverage_skips, job=job):
                    results = dict.fromkeys(self.needs, "success")
                    results[job] = "skipped"
                    result = self.run_gate(results, coverage_skips=coverage_skips)
                    accepted = job in self.FORGIVEN_SKIPS or (
                        coverage_skips == "true" and job in self.EVENT_SKIP_JOBS)
                    self.assertEqual(result.returncode, 0 if accepted else 1, result.stdout + result.stderr)
                    if job in self.EVENT_SKIP_JOBS:
                        failed = dict.fromkeys(self.needs, "success")
                        failed[job] = "failure"
                        refused = self.run_gate(failed, coverage_skips=coverage_skips)
                        self.assertEqual(refused.returncode, 1, refused.stdout + refused.stderr)

    def test_the_gate_refuses_a_draft_pull_request_by_name(self):
        steps = self.gate.split("- name: Check aggregated job results\n", 1)[0]
        self.assertIn("- name: Refuse a draft pull request\n", steps)
        self.assertIn("if: github.event_name == 'pull_request' && github.event.pull_request.draft == true\n", steps)
        self.assertIn("exit 1\n", steps)
        env = indented_block(self.gate.split("- name: Check aggregated job results\n", 1)[1], "env", 8)
        self.assertIn("COVERAGE_SKIPS: ${{ github.event_name == 'pull_request' || "
                      "startsWith(github.ref, 'refs/heads/integration/') }}", env)
        triggers = indented_block(self.workflow, "pull_request", 2)
        self.assertIn("types: [opened, synchronize, reopened, ready_for_review]", triggers)

    def test_failed_classifier_does_not_forgive_the_lane_skips(self):
        # A failed classifier already fails the gate by itself; the rejected list shows
        # that the lane skips are rejected too rather than hidden behind it.
        results = dict.fromkeys(self.needs, "success")
        results["ci"] = "skipped"
        result = self.run_gate(results, docs_only="true", classifier="failure")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        rejected = result.stdout.split("Gate failure — jobs not green: ", 1)[1].splitlines()
        self.assertEqual(sorted(rejected), ["changed-paths", "ci"])

    def test_gate_forgives_docs_lane_skips_only_after_a_successful_docs_only_classification(self):
        for job in sorted(self.needs):
            for outcome in ("success", "skipped", "failure", "cancelled"):
                for docs_only, test_scope, classifier in (
                        ("true", None, "success"), ("false", "full", "success"),
                        ("true", None, "failure"), ("true", None, "skipped"),
                        ("TRUE", "full", "success"), ("", "full", "success"),
                        ("false", "khive-hnsw kkernel", "success"), ("false", "khive-hnsw", "failure"),
                        ("false", "khive-hnsw", "skipped"), ("false", "FULL", "success"),
                        ("false", "", "success"), ("false", None, "success"), ("", "", "success")):
                    with self.subTest(job=job, outcome=outcome, docs_only=docs_only,
                                      test_scope=test_scope, classifier=classifier):
                        results = dict.fromkeys(self.needs, "success")
                        results[job] = outcome
                        classifier_result = outcome if job == "changed-paths" else classifier
                        result = self.run_gate(results, docs_only=docs_only, classifier=classifier_result,
                                               test_scope=test_scope)
                        lane = classifier_result == "success" and docs_only == "true"
                        scoped = classifier_result == "success" and test_scope not in (None, "", "full", "FULL")
                        accepted = classifier_result == "success" and (outcome == "success" or (
                            outcome == "skipped" and (
                                job in self.FORGIVEN_SKIPS or (lane and job in self.DOCS_LANE_JOBS)
                                or (scoped and job in self.SCOPED_SKIP_JOBS))
                        ))
                        self.assertEqual(
                            result.returncode, 0 if accepted else 1,
                            f"DOCS_LANE_SKIP_POLICY: {job}={outcome}\n" + result.stdout + result.stderr,
                        )

    def test_gate_forgives_skips_only_for_jobs_on_its_allow_list(self):
        conditional = {
            job for job in self.needs
            if re.search(r"(?m)^    if:", indented_block(self.workflow, job, 2))
            and "    if: always()" not in indented_block(self.workflow, job, 2)
            and self.job_conditions(job) not in self.lane_conditions(job)
        }
        self.assertEqual(conditional, self.CONDITIONAL_JOBS)
        self.assertTrue(self.needs - conditional)
        self.assertEqual(self.FORGIVEN_SKIPS, conditional)
        for job in sorted(self.needs):
            for outcome in ("success", "skipped", "failure", "cancelled"):
                with self.subTest(job=job, outcome=outcome):
                    results = dict.fromkeys(self.needs, "success")
                    results[job] = outcome
                    result = self.run_gate(results)
                    accepted = outcome == "success" or (
                        outcome == "skipped" and job in self.FORGIVEN_SKIPS
                    )
                    self.assertEqual(
                        result.returncode, 0 if accepted else 1,
                        f"AGGREGATE_SKIP_POLICY: {job}={outcome}\n"
                        + result.stdout + result.stderr,
                    )
                    if not accepted:
                        self.assertIn(f"Gate failure — jobs not green: {job}", result.stdout)

    def test_gate_new_dependency_does_not_inherit_skip_exemption(self):
        for outcome in ("success", "skipped", "failure", "cancelled"):
            with self.subTest(outcome=outcome):
                results = dict.fromkeys(self.needs, "success")
                results["new-required-check"] = outcome
                result = self.run_gate(results)
                self.assertEqual(result.returncode, 0 if outcome == "success" else 1,
                                 result.stdout + result.stderr)

    def test_skipping_review_on_a_cancelled_pr_never_forgives_revision_validation(self):
        for revision in ("success", "failure", "skipped", "cancelled"):
            with self.subTest(revision=revision):
                results = dict.fromkeys(self.needs, "success")
                results["resolve-revision"] = revision
                if revision == "cancelled":
                    results["dependency-review"] = "skipped"
                result = self.run_gate(results)
                self.assertEqual(result.returncode, 0 if revision == "success" else 1, result.stdout)
                if revision != "success":
                    failed = result.stdout.split("Gate failure — jobs not green: ", 1)[1].splitlines()
                    self.assertIn("resolve-revision", failed)
                    self.assertEqual("dependency-review" in failed, revision == "cancelled")

    def test_gate_mixed_results_report_only_rejected_jobs(self):
        # Only the push guard's skip is expected; the newly admitted jobs must
        # finish their no-work/failure path instead of silently skipping.
        results = {
            "ci": "skipped", "docs": "failure", "secret-scan": "cancelled",
            "automerge-push-guard": "skipped", "dependency-review": "skipped",
            "coverage-ratchet": "skipped",
        }
        result = self.run_gate(results)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertEqual(
            result.stdout.split("Gate failure — jobs not green: ", 1)[1].splitlines(),
            ["ci", "docs", "secret-scan", "dependency-review", "coverage-ratchet"],
        )


class CiConcurrencyWorkflowTests(unittest.TestCase):
    def test_main_runs_complete_and_pull_request_runs_cancel_superseded_runs(self):
        concurrency = indented_block(workflow_text("ci.yml"), "concurrency", 0)
        self.assertEqual(
            mapping_entries(concurrency),
            {
                "group: ci-${{ github.workflow }}-${{ "
                "github.event_name == 'pull_request' && github.ref || "
                "github.event_name == 'push' && github.ref == 'refs/heads/main' "
                "&& github.ref || github.run_id }}",
                "cancel-in-progress: ${{ github.event_name == 'pull_request' }}",
            },
            "Main pushes must share one group in which a running main run completes "
            "and the newest push replaces the waiting one; PRs retain ref-scoped "
            "cancellation, and other events retain independent run groups.",
        )


def steps_before_checkout_in_missing_directory(text: str) -> list[str]:
    """Name each `run` step that executes before `actions/checkout` in a job whose default
    working directory is a relative path, without setting its own working directory.

    Such a step runs in a directory the checkout has not created yet and fails with
    "No such file or directory" before its command starts.
    """
    offenders = []
    jobs = re.split(r"(?m)^  (?=[A-Za-z0-9_-]+:\n)", text.split("\njobs:\n", 1)[1])
    for job in jobs:
        name = job.split(":", 1)[0]
        workdir = re.search(r"(?m)^    defaults:\n      run:\n(?:        .*\n)*?        working-directory: (\S+)", job)
        if not workdir or workdir.group(1).startswith(("/", "${{")):
            continue
        steps = job.split("\n    steps:\n", 1)
        if len(steps) < 2:
            continue
        for step in re.split(r"(?m)^      - ", steps[1])[1:]:
            if re.search(r"uses: actions/checkout@", step):
                break
            if re.search(r"(?m)^(?:        )?run:", step) and "working-directory:" not in step:
                offenders.append(f"{name}: {step.splitlines()[0].strip()}")
    return offenders


class LinuxDiskWorkflowTests(unittest.TestCase):
    def test_only_builds_share_the_space_check_and_report(self):
        ci = workflow_text("ci.yml")
        for name in ("ci", "release-checks", "channel-tests", "clippy-checks"):
            job = indented_block(ci, name, 2)
            anchor = "&" if name == "ci" else "*"
            start = job.index(f"      - {anchor}linux-disk\n")
            end = job.index(f"      - {anchor}linux-disk-after\n")
            self.assertLess(job.index("actions/checkout"), start)
            self.assertLess(start, job.index("dtolnay/rust-toolchain"))
            self.assertLess(job.rindex("../scripts/ci.sh"), end)
        self.assertEqual(ci.count("- *linux-disk"), 6)
        job = indented_block(ci, "ci", 2)
        self.assertIn("if: always() && runner.os == 'Linux'\n        working-directory: /\n"
                      '        run: /usr/bin/df -k -- / "$GITHUB_WORKSPACE" "$RUNNER_TEMP"', job)
        coverage = indented_block(ci, "coverage-measurement", 2)
        self.assertNotIn("linux-disk", coverage)
        self.assertIn("sudo rm -rf /usr/local/lib/android", coverage)
        self.assertIn("sudo docker image prune --all --force", coverage)

    def test_space_guard_requires_three_complete_successful_readings(self):
        step = workflow_text("ci.yml").split("- &linux-disk\n", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("if: runner.os == 'Linux'", step)
        self.assertIn("REPLAY_SHA: ${{ inputs.main_sha }}", step)
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        # No external commands on PATH. Replace both cleanup commands and the probes with recorders.
        script = script.replace("/usr/bin/df", "probe").replace("sudo ", "record ")
        doubles = """
            probe() {
                [[ $# == 6 && $1 == -k && $2 == --output=avail && $3 == -- && $4 == / &&
                   $5 == "$GITHUB_WORKSPACE" && $6 == "$RUNNER_TEMP" ]] || return 2
                printf '%s\\n' "$READING"
                return "$STATUS"
            }
            df() { :; }
            record() { echo "cleanup:$1"; }
        """
        ok = "    Avail\n 83886081\n83886080\n90000000"
        cases = [(ok, 0, "", "/work dir", "/temp dir", False),
                 (ok, 1, "", "/work", "/temp", True),
                 (ok, 0, "a" * 40, "/work", "/temp", True),
                 (ok, 0, "", "", "/temp", True), (ok, 0, "", "/work", "", True)]
        for bad in ("", ok[:-9], ok + "\n90000000", ok.replace("Avail", "Used"),
                    ok + " 1", ok + "x", ok.replace("83886080", "9e8")):
            cases.append((bad, 0, "", "/work", "/temp", True))
        for value in ("83886081", "83886080", "90000000"):
            cases.append((ok.replace(value, "83886079"), 0, "", "/work", "/temp", True))
        with tempfile.TemporaryDirectory() as tmp:
            for reading, status, replay, work, temp, cleanup in cases:
                with self.subTest(reading=reading, status=status, replay=replay, work=work, temp=temp):
                    env = dict(PATH=tmp, READING=reading, STATUS=str(status), REPLAY_SHA=replay,
                               GITHUB_WORKSPACE=work, RUNNER_TEMP=temp)
                    result = subprocess.run(["/bin/bash", "-e", "-c", doubles + script], cwd=tmp, env=env,
                                            check=True, capture_output=True, text=True)
                    calls = re.findall(r"^cleanup:(.*)$", result.stdout, re.MULTILINE)
                    self.assertEqual(calls, ["rm", "docker"] if cleanup else [])


class StepOrderWorkflowTests(unittest.TestCase):
    def test_no_run_step_precedes_checkout_in_a_missing_working_directory(self):
        names = sorted(path.name for path in WORKFLOWS.glob("*.yml"))
        self.assertIn("ci.yml", names)
        self.assertIn("python-wheels.yml", names)
        offenders = {name: steps_before_checkout_in_missing_directory(workflow_text(name)) for name in names}
        self.assertEqual({name: found for name, found in offenders.items() if found}, {})

    def test_the_check_finds_a_run_step_before_checkout(self):
        text = textwrap.dedent(
            """\
            on: push
            jobs:
              build:
                runs-on: ubuntu-26.04
                defaults:
                  run:
                    working-directory: crates
                steps:
                  - name: Too early
                    run: echo early
                  - uses: actions/checkout@v7
                  - name: After
                    run: echo late
              other:
                runs-on: ubuntu-26.04
                steps:
                  - name: No default directory
                    run: echo fine
                  - uses: actions/checkout@v7
            """
        )
        self.assertEqual(steps_before_checkout_in_missing_directory(text), ["build: name: Too early"])


class CiMatrixWorkflowTests(unittest.TestCase):
    """Evaluates the test and Clippy matrices for each event shape.

    The expression uses only `&&`, `||`, `==`, `startsWith` and string literals,
    which map onto Python's short-circuit operators with the same operand-returning
    semantics, so the test runs the expression itself rather than matching its text.
    """

    UBUNTU = [{"os": "ubuntu-26.04", "shard": 1}, {"os": "ubuntu-26.04", "shard": 2}]
    LINUX_ONLY_PREFIXES = ("work/", "split/", "app/", "docs" + "/")

    def matrix_for(self, event_name, head_ref="", head_repo=None, repository="ohdearquant/khive",
                   ref="refs/heads/main", macos_required="false", job="ci"):
        matrix = indented_block(indented_block(workflow_text("ci.yml"), job, 2), "matrix", 6)
        field = "include" if job == "ci" else "os"
        match = re.search(field + r": \$\{\{ fromJSON\((.*?)\) \}\}", matrix, re.S)
        self.assertIsNotNone(match, f"missing {job} matrix {field} expression")
        expression = " ".join(match.group(1).split())
        names = {
            "needs.changed-paths.outputs.macos_required": "macos_required",
            "github.event.pull_request.head.repo.full_name": "head_repo",
            "github.event_name": "event_name",
            "github.head_ref": "head_ref",
            "github.repository": "repository",
            "github.ref": "ref",
        }
        for name, local in names.items():
            expression = expression.replace(name, local)
        expression = expression.replace("startsWith(", "starts_with(")
        expression = expression.replace("&&", " and ").replace("||", " or ")
        self.assertNotRegex(expression, r"github\.", "an unmapped context name is left in the expression")

        def starts_with(value, prefix):
            # GitHub's startsWith is case-insensitive and treats null as "".
            return (value or "").lower().startswith(prefix.lower())

        scope = {
            "starts_with": starts_with,
            "event_name": event_name,
            "head_ref": head_ref,
            "head_repo": head_repo,
            "repository": repository,
            "ref": ref,
            "macos_required": macos_required,
        }
        return json.loads(eval(expression, {"__builtins__": {}}, scope))

    def test_clippy_runs_once_per_full_suite_os(self):
        train = "refs/heads/integration/train-12"
        for event, ref in (("pull_request", "refs/pull/1/merge"), ("push", "refs/heads/main"),
                           ("push", train), ("push", "refs/heads/integration/batch-7"),
                           ("schedule", "refs/heads/main"), ("workflow_dispatch", train)):
            with self.subTest(event=event, ref=ref):
                # Both shards run on each full-suite OS. The focused macOS PR lane has only shard 1.
                shards = self.matrix_for(event, ref=ref, macos_required="true")
                full = [row["os"] for row in shards if row["shard"] == 2]
                self.assertCountEqual(self.matrix_for(event, ref=ref, job="clippy-checks"), full)

    def test_prefix_inventory_matches_the_matrix(self):
        matrix = indented_block(indented_block(workflow_text("ci.yml"), "ci", 2), "strategy", 4)
        prefixes = re.findall(r"startsWith\(github.head_ref, '([^']+)'\)", matrix)
        self.assertEqual(tuple(prefixes), self.LINUX_ONLY_PREFIXES)

    def test_own_prefix_pull_requests_skip_macos_only_after_a_negative_path_check(self):
        expected = self.UBUNTU + [{"os": "macos-26", "shard": 1}]
        for prefix in self.LINUX_ONLY_PREFIXES:
            for spelling in (prefix, prefix.upper(), prefix.title()):
                for required in ("false", "true", "", None):
                    with self.subTest(prefix=spelling, macos_required=required):
                        self.assertEqual(
                            self.matrix_for("pull_request", spelling + "change", "ohdearquant/khive",
                                            macos_required=required),
                            self.UBUNTU if required == "false" else expected,
                        )

    def test_fork_prefix_pull_requests_always_keep_the_macos_lane(self):
        expected = self.UBUNTU + [{"os": "macos-26", "shard": 1}]
        for prefix in self.LINUX_ONLY_PREFIXES:
            for head_repo in ("contributor/khive", None):
                for required in ("false", "true", ""):
                    with self.subTest(prefix=prefix, head_repo=head_repo, macos_required=required):
                        self.assertEqual(
                            self.matrix_for("pull_request", prefix.upper() + "change", head_repo,
                                            macos_required=required),
                            expected,
                        )

    def test_other_pull_requests_keep_the_macos_lane(self):
        expected = self.UBUNTU + [{"os": "macos-26", "shard": 1}]
        for head_ref, head_repo in [
            ("batch/125", "ohdearquant/khive"),
            ("train/combined", "ohdearquant/khive"),
            ("feature/work/x", "ohdearquant/khive"),
            ("feature/split/x", "ohdearquant/khive"),
            ("splitter/x", "ohdearquant/khive"),
            ("application/x", "ohdearquant/khive"),
            ("feature/app/x", "ohdearquant/khive"),
            ("documents/x", "ohdearquant/khive"),
        ]:
            with self.subTest(head_ref=head_ref, head_repo=head_repo):
                self.assertEqual(self.matrix_for("pull_request", head_ref, head_repo), expected)

    def test_push_schedule_and_dispatch_runs_keep_all_four_jobs(self):
        expected = self.UBUNTU + [
            {"os": "macos-26", "shard": 1},
            {"os": "macos-26", "shard": 2},
        ]
        for event_name in ["push", "schedule", "workflow_dispatch"]:
            with self.subTest(event_name=event_name):
                self.assertEqual(self.matrix_for(event_name, macos_required="true"), expected)
        # Integration pushes other than trains keep all four, and so does a train-named ref on another event.
        for event_name, ref in [("push", "refs/heads/integration/batch-7"), ("push", "refs/heads/main"),
                                ("workflow_dispatch", "refs/heads/integration/train-12"),
                                ("schedule", "refs/heads/integration/train-12")]:
            with self.subTest(event_name=event_name, ref=ref):
                self.assertEqual(self.matrix_for(event_name, ref=ref, macos_required="true"), expected)

    def test_integration_train_pushes_run_the_linux_shards_only(self):
        for ref in ["refs/heads/integration/train-12", "refs/heads/integration/train-213-a"]:
            with self.subTest(ref=ref):
                self.assertEqual(self.matrix_for("push", ref=ref, macos_required="true"), self.UBUNTU)


class WasmtimeParityWorkflowTests(unittest.TestCase):
    def test_pinned_runtime_is_cached_retried_and_verified(self):
        workflow = workflow_text("ci.yml")
        job = indented_block(workflow, "wasm-parity", 2)

        self.assertIn("WASMTIME_VERSION: v46.0.1", job)
        self.assertIn("uses: actions/cache@v4", job)
        self.assertIn("id: cache-wasmtime", job)
        self.assertIn("path: ~/.wasmtime", job)
        self.assertIn(
            "key: wasmtime-${{ runner.os }}-${{ runner.arch }}-"
            "${{ env.WASMTIME_VERSION }}",
            job,
        )
        self.assertIn("if: steps.cache-wasmtime.outputs.cache-hit != 'true'", job)
        self.assertIn("set -euo pipefail", job)
        self.assertIn("--retry 5", job)
        self.assertIn("--retry-all-errors", job)
        self.assertIn("releases/download/${WASMTIME_VERSION}", job)
        self.assertNotIn("wasmtime.dev/install.sh", job)
        self.assertIn('case "$RUNNER_ARCH" in', job)
        self.assertIn('X64) wasmtime_arch="x86_64" ;;', job)
        self.assertIn('ARM64) wasmtime_arch="aarch64" ;;', job)
        self.assertNotIn("x86_64-linux.tar.xz", job)

        verify_start = job.index("- name: Verify wasmtime version")
        verify_step = job[verify_start : job.index("- name:", verify_start + 1)]
        self.assertNotIn("if:", verify_step)
        self.assertIn('expected_version="${WASMTIME_VERSION#v}"', verify_step)
        self.assertIn('actual_version="${actual_version%% *}"', verify_step)
        self.assertIn(
            'if [[ "$actual_version" != "$expected_version" ]]; then', verify_step
        )
        self.assertNotIn('"wasmtime ${expected_version}"*', verify_step)
        self.assertIn('echo "$HOME/.wasmtime/bin" >> "$GITHUB_PATH"', verify_step)


class BenchTrackWorkflowTests(unittest.TestCase):
    def test_trend_points_are_nightly_and_per_release_not_per_merge(self):
        on = indented_block(workflow_text("bench-track.yml"), "on", 0)
        self.assertRegex(on, r'(?m)^  schedule:\n    - cron: "[^"]+"$')
        self.assertRegex(on, r"(?m)^  workflow_dispatch:$")
        push = indented_block(on, "push", 2)
        # The one branch push is a merge train's integration branch, which runs the train's dependents
        # closure and records no trend point (ADR-206 Amendment 1); a push to main never runs it.
        self.assertEqual(re.findall(r"(?m)^    branches: (.+)$", push), ['["integration/train-*"]'])
        self.assertIn('tags: ["v*"]', push)

    def test_publish_failure_is_advisory_and_records_incident(self):
        for workflow_name, publish_name in (
            ("bench-component.yml", "Publish ledger to perf-data branch"),
            ("bench-track.yml", "Publish ledgers to perf-data branch"),
        ):
            with self.subTest(workflow=workflow_name):
                workflow = workflow_text(workflow_name)

                def step(name):
                    return workflow.split(f"      - name: {name}\n", 1)[1].split("      - name:", 1)[0]

                publish = step(publish_name)
                warning = step("Warn if trend ledger publish failed (advisory, never fails)")
                self.assertIn("id: publish", publish)
                self.assertIn("continue-on-error: true", publish)
                self.assertIn("steps.publish.outputs.publish_status == 'failed'", warning)
                self.assertIn("steps.publish.outcome == 'failure'", warning)
                artifact = step(
                    "Upload raw Criterion output"
                    if workflow_name == "bench-component.yml"
                    else "Upload raw e2e output"
                )
                for ledger in (
                    ("bench-data/components.jsonl",)
                    if workflow_name == "bench-component.yml"
                    else ("bench-data/pipeline.jsonl", "bench-data/bench-1m.jsonl")
                ):
                    self.assertIn(ledger, artifact)

                with tempfile.TemporaryDirectory() as tmp:
                    root = pathlib.Path(tmp)
                    bin_dir = root / "bin"
                    bin_dir.mkdir()
                    gh = bin_dir / "gh"
                    gh.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$GH_LOG"\n')
                    gh.chmod(0o755)
                    env = {
                        **os.environ,
                        "PATH": f"{bin_dir}:{os.environ['PATH']}",
                        "GH_LOG": str(root / "gh.log"),
                        "GITHUB_STEP_SUMMARY": str(root / "summary"),
                        "GITHUB_SERVER_URL": "https://github.com",
                        "GITHUB_REPOSITORY": "ohdearquant/khive",
                        "GITHUB_RUN_ID": "12345",
                        "COMPONENT": "ann-query",
                    }
                    script = textwrap.dedent(warning.split("        run: |\n", 1)[1])
                    result = subprocess.run(
                        ["bash", "-c", script],
                        cwd=root,
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn("issue comment 863", (root / "gh.log").read_text())
                    self.assertIn("perf-data publish failed", (root / "summary").read_text())

    def test_component_phases_bound_children_and_report_raw_exit_codes(self):
        workflow = workflow_text("bench-component.yml")
        for phase, name, limit in [
            ("compile", "Compile-check this component's bench targets", "1500"),
            (
                "criterion",
                "Run Criterion benches (quick profile, bounded to 10 minutes)",
                "600",
            ),
        ]:
            step = workflow.split(f"      - name: {name}\n", 1)[1].split(
                "      - name:", 1
            )[0]
            script = textwrap.dedent(step.split("        run: |\n", 1)[1])
            for rc in (0, 7, 124, 137):
                with (
                    self.subTest(phase=phase, rc=rc),
                    tempfile.TemporaryDirectory() as tmp,
                ):
                    root = pathlib.Path(tmp)
                    work = root / "crates"
                    work.mkdir()
                    bins = root / "bin"
                    bins.mkdir()
                    timeout = bins / "timeout"
                    timeout.write_text(
                        '#!/bin/sh\nprintf "%s\\n" "$@" > "$ARGV_LOG"\nexit "$FAKE_RC"\n'
                    )
                    timeout.chmod(0o755)
                    output = root / "outputs"
                    args = root / "args"
                    env = {
                        **os.environ,
                        "PATH": f"{bins}:{os.environ['PATH']}",
                        "COMPONENT_CRATES": "khive-pack-gtd khive-pack-kg",
                        "COMPONENT_JOB_MINUTES": "40",
                        "GITHUB_OUTPUT": str(output),
                        "ARGV_LOG": str(args),
                        "FAKE_RC": str(rc),
                    }
                    result = subprocess.run(
                        ["bash", "-c", script],
                        cwd=work,
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=5,
                        check=False,
                    )
                    self.assertEqual(
                        result.returncode,
                        rc if phase == "compile" else 0,
                        result.stderr,
                    )
                    argv = args.read_text().splitlines()
                    self.assertEqual(
                        argv[:4], ["--kill-after=30s", limit, "cargo", "bench"]
                    )
                    self.assertIn("--benches", argv)
                    self.assertNotIn("--all-targets", argv)
                    log = (root / "component-phases.log").read_text()
                    self.assertIn(f"phase={phase} start=", log)
                    self.assertRegex(
                        log, rf"phase={phase} elapsed_seconds=\d+ exit_code={rc}"
                    )
                    if rc:
                        self.assertIn("::warning::", result.stdout)
                    self.assertEqual(output.read_text(), f"exit_code={rc}\n")

    def test_component_publishes_partial_or_error_evidence_before_failing(self):
        workflow = workflow_text("bench-component.yml")

        def step(name):
            return workflow.split(f"      - name: {name}\n", 1)[1].split(
                "      - name:", 1
            )[0]

        def script(name):
            block = step(name)
            if "        run: |\n" in block:
                return textwrap.dedent(block.split("        run: |\n", 1)[1])
            return block.split("        run: ", 1)[1].splitlines()[0]

        compile_name = "Compile-check this component's bench targets"
        criterion_name = "Run Criterion benches (quick profile, bounded to 10 minutes)"
        record_name = "Record component trend ledger entry"
        publish_name = "Publish ledger to perf-data branch"
        artifact_name = "Upload raw Criterion output"
        final_name = "Report benchmark failures after publication"
        names = [compile_name, criterion_name, record_name, publish_name, artifact_name, final_name]
        positions = [workflow.index(f"      - name: {name}\n") for name in names]
        self.assertEqual(positions, sorted(positions), "failure must follow both publication steps")
        self.assertIn("id: criterion", step(criterion_name))
        for name in (record_name, final_name):
            self.assertIn("if: ${{ !cancelled() && steps.select.outputs.empty != 'true' }}", step(name))
            self.assertIn("COMPILE_EXIT_CODE: ${{ steps.compile.outputs.exit_code }}", step(name))
            self.assertIn("CRITERION_EXIT_CODE: ${{ steps.criterion.outputs.exit_code }}", step(name))
        self.assertIn("if: always()", step(artifact_name))
        for evidence_path in (
            "component-phases.log", "crates/target/criterion", "bench-data/components.jsonl",
        ):
            self.assertIn(evidence_path, step(artifact_name))
        publish_if = step(publish_name)
        self.assertIn("github.event_name != 'pull_request'", publish_if)
        self.assertIn("github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/tags/v')", publish_if)

        # Execute the workflow's real shell and real recorder. Only the native
        # benchmark, remote publisher and upload service are fixture boundaries.
        for compile_rc, criterion_rc, estimates in [
            (0, 0, True), (0, 7, True), (0, 124, True), (0, 137, True),
            (0, 7, False), (124, None, False),
            (0, None, True), (0, None, False),
        ]:
            with self.subTest(compile=compile_rc, criterion=criterion_rc, estimates=estimates):
                with tempfile.TemporaryDirectory() as tmp:
                    root = pathlib.Path(tmp)
                    work = root / "crates"
                    work.mkdir()
                    bins = root / "bin"
                    bins.mkdir()
                    timeout = bins / "timeout"
                    timeout.write_text('#!/bin/sh\nexit "$FAKE_RC"\n')
                    timeout.chmod(0o755)
                    publisher = root / "scripts/perf/publish_ledger.sh"
                    publisher.parent.mkdir(parents=True)
                    publisher.write_text(
                        'set -eu\nmkdir published\ncp "$1" published/components.jsonl\n'
                        'echo publish >> "$ORDER_LOG"\n'
                    )
                    env = {
                        **os.environ,
                        "PATH": f"{bins}:{os.environ['PATH']}",
                        "COMPONENT_CRATES": "khive-pack-knowledge",
                        "COMPONENT_JOB_MINUTES": "40",
                        "GITHUB_OUTPUT": str(root / "output"),
                        "GITHUB_STEP_SUMMARY": str(root / "summary"),
                        "GITHUB_SHA": "a" * 40,
                        "GITHUB_REF_NAME": "main",
                        "GITHUB_RUN_ID": "fixture-run",
                        "GITHUB_RUN_ATTEMPT": "1",
                        "ORDER_LOG": str(root / "order"),
                        "FAKE_RC": str(compile_rc),
                    }

                    def run(name, cwd=root):
                        command = script(name).replace(
                            "python3 scripts/perf/bench_track.py",
                            shlex.join([sys.executable, str(REPO_ROOT / "scripts/perf/bench_track.py")]),
                        ).replace("/tmp/components-trend.md", str(root / "trend.md"))
                        return subprocess.run(
                            ["bash", "-c", command], cwd=cwd, env=env,
                            capture_output=True, text=True, timeout=10, check=False,
                        )

                    result = run(compile_name, work)
                    self.assertEqual(result.returncode, compile_rc, result.stderr)
                    env["COMPILE_EXIT_CODE"] = (root / "output").read_text().strip().split("=")[1]
                    env["CRITERION_EXIT_CODE"] = ""
                    if compile_rc == 0:
                        if estimates:
                            estimate = work / "target/criterion/fixture/before_failure/new/estimates.json"
                            estimate.parent.mkdir(parents=True)
                            estimate.write_text(json.dumps({"mean": {"point_estimate": 42.0}}))
                        if criterion_rc is not None:
                            env["FAKE_RC"] = str(criterion_rc)
                            (root / "output").unlink()
                            result = run(criterion_name, work)
                            self.assertEqual(result.returncode, 0, result.stderr)
                            env["CRITERION_EXIT_CODE"] = (root / "output").read_text().strip().split("=")[1]

                    result = run(record_name)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    result = run(publish_name)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    # upload-artifact is an external action: retain its configured
                    # local evidence here before executing the final workflow step.
                    artifact = root / "artifact"
                    artifact.mkdir()
                    shutil.copy(root / "component-phases.log", artifact)
                    shutil.copy(root / "bench-data/components.jsonl", artifact)
                    if estimates:
                        shutil.copytree(work / "target/criterion", artifact / "criterion")
                    with (root / "order").open("a") as order:
                        order.write("artifact\n")

                    result = run(final_name)
                    expected_rc = compile_rc or (criterion_rc if criterion_rc is not None else 1)
                    self.assertEqual(result.returncode, expected_rc, result.stderr)
                    self.assertEqual((root / "order").read_text(), "publish\nartifact\n")
                    self.assertEqual(
                        (root / "published/components.jsonl").read_bytes(),
                        (artifact / "components.jsonl").read_bytes(),
                    )
                    record = json.loads((artifact / "components.jsonl").read_text())
                    self.assertEqual(record["gate_exit_code"], expected_rc)
                    self.assertEqual(record["gate_status"], "fail" if expected_rc else "pass")
                    self.assertEqual(record["status"], "ok" if estimates else "error")
                    self.assertEqual(bool(record["metrics"]), estimates)

    def test_component_compile_failure_still_reaches_diagnostics(self):
        workflow = workflow_text("bench-component.yml")
        compile_step = workflow.split("      - name: Compile-check", 1)[1].split(
            "      - name:", 1
        )[0]
        self.assertIn("id: compile", compile_step)
        self.assertIn("continue-on-error: true", compile_step)
        self.assertIn("if: steps.compile.outcome == 'success'", workflow)
        self.assertIn("cat component-phases.log", workflow)
        self.assertIn("            component-phases.log", workflow)
        self.assertIn("default: 30", workflow)

    def test_component_runner_limits_quick_flag_to_bench_targets(self):
        workflow = workflow_text("bench-component.yml")
        bench_commands = [
            line.strip() for line in workflow.splitlines() if "cargo bench" in line
        ]
        quick_commands = [line for line in bench_commands if "--quick" in line]
        self.assertEqual(len(quick_commands), 1)
        self.assertIn("--benches", quick_commands[0])
        self.assertIn("--criterion-dir crates/target/criterion", workflow)

    def test_every_benchmarked_library_stays_out_of_cargo_bench(self):
        # `cargo bench --benches` also runs every target whose `bench` flag is on, and a library's defaults to on.
        # Its libtest harness rejects the Criterion flags the quick profile passes (`--quick`, `--noplot`), so a
        # benchmarked crate whose library is not `bench = false` fails the whole component run.
        _, benchmarked, offenders = BenchmarkInventoryTests.inventory(REPO_ROOT / "crates")
        self.assertIn("khive-channel", benchmarked, "the inventory missed a known benchmarked workspace crate")
        self.assertEqual(offenders, [], "set `[lib] bench = false` in these crates' Cargo.toml")

    SELECT_NAME = "Select the component's crates that have a bench target"

    def component_step(self, name):
        # Up to the next step of any shape: the select step is followed by a `uses:` step, not a named one.
        return workflow_text("bench-component.yml").split(f"      - name: {name}\n", 1)[1].split("\n      - ", 1)[0] + "\n"

    def test_component_runs_only_crates_that_have_a_bench_target(self):
        # A component may name a crate before its first benchmark lands. The select step reads cargo metadata and
        # passes compile and Criterion only the crates with a bench target; a name outside the workspace fails it.
        workflow = workflow_text("bench-component.yml")
        select = self.component_step(self.SELECT_NAME)
        self.assertIn("id: select", select)
        self.assertIn("COMPONENT_CRATES: ${{ inputs.crates }}", select)
        self.assertEqual(workflow.count("inputs.crates"), 1, "only the select step reads the declared crate list")
        for name in ("Compile-check this component's bench targets",
                     "Run Criterion benches (quick profile, bounded to 10 minutes)"):
            self.assertIn("COMPONENT_CRATES: ${{ steps.select.outputs.crates }}", self.component_step(name))
        order = [workflow.index(marker) for marker in (
            f"      - name: {self.SELECT_NAME}\n", "      - uses: Swatinem/rust-cache@v2\n",
            "      - name: Compile-check this component's bench targets\n")]
        self.assertEqual(order, sorted(order), "select runs before the cache restore and the compile")
        script = textwrap.dedent(select.split("        run: |\n", 1)[1])
        packages = {"khive-alpha": ["lib", "bench"], "khive-beta": ["lib", "test"], "khive-gamma": ["bench", "lib"],
                    "khive-delta": ["lib"]}
        metadata = {"packages": [{"name": name, "targets": [{"kind": [kind]} for kind in kinds]}
                                 for name, kinds in packages.items()]}

        def run(source, crates):
            with tempfile.TemporaryDirectory() as tmp:
                root = pathlib.Path(tmp)
                (root / "crates").mkdir()
                bins = root / "bin"
                bins.mkdir()
                (root / "metadata.json").write_text(json.dumps(metadata))
                for tool, text in {"cargo": '#!/bin/sh\ncat "$FAKE_METADATA"\n',
                                   "python3": f'#!/bin/sh\nexec "{sys.executable}" "$@"\n'}.items():
                    (bins / tool).write_text(text)
                    (bins / tool).chmod(0o755)
                output = root / "output"
                output.write_text("")
                result = subprocess.run(
                    ["bash", "-c", source], cwd=root / "crates", capture_output=True, text=True, timeout=10, check=False,
                    env={**os.environ, "PATH": f"{bins}:{os.environ['PATH']}", "GITHUB_OUTPUT": str(output),
                         "FAKE_METADATA": str(root / "metadata.json"), "COMPONENT": "fixture-component",
                         "COMPONENT_CRATES": crates})
                values = dict(line.split("=", 1) for line in output.read_text().splitlines())
                log = root / "component-phases.log"
                return result, values, log.read_text() if log.exists() else ""

        result, values, log = run(script, "khive-alpha khive-beta khive-gamma")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(values, {"crates": "khive-alpha khive-gamma", "empty": "false"})
        self.assertIn("phase=select selected=khive-alpha,khive-gamma left_out=khive-beta", log)
        self.assertNotIn("::notice::", result.stdout)

        result, values, log = run(script, "khive-beta khive-delta")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(values, {"crates": "", "empty": "true"})
        self.assertIn("::notice::component fixture-component has no crate with a bench target", result.stdout)
        self.assertIn("no ledger record", result.stdout)

        # A name outside the workspace, or no name at all, fails the step and writes no `empty` output, so the
        # record, report and page steps run as for a compile failure.
        for crates in ("khive-alpha khive-omega", ""):
            with self.subTest(crates=crates):
                result, values, _ = run(script, crates)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("empty", values)
                self.assertIn("::error::", result.stdout)
        self.assertIn("khive-omega", run(script, "khive-alpha khive-omega")[0].stdout)

        # Must-fail arm: a selector that keeps every named crate hands khive-beta, which has no bench target, to
        # compile and Criterion, and this fixture tells the two apart.
        keep_all = script.replace('if "bench" in kinds[c]', "if True")
        self.assertNotEqual(keep_all, script)
        self.assertNotEqual(run(keep_all, "khive-alpha khive-beta khive-gamma")[1]["crates"], "khive-alpha khive-gamma")

    def test_an_empty_component_records_and_pages_nothing(self):
        # Evaluates each step's `if:` as GitHub does: an expression with no status function is ANDed with success(),
        # and an output of a skipped or failed step reads as the empty string.
        workflow = workflow_text("bench-component.yml")

        def condition(block):
            found = re.findall(r"(?m)^        if: (.+)$", block)
            self.assertEqual(len(found), 1, block)
            return found[0]

        cache = workflow.split("      - uses: Swatinem/rust-cache@v2\n", 1)[1].split("      - ", 1)[0]
        conditions = {
            "cache": condition(cache),
            "compile": condition(self.component_step("Compile-check this component's bench targets")),
            "record": condition(self.component_step("Record component trend ledger entry")),
            "publish": condition(self.component_step("Publish ledger to perf-data branch")),
            "page": condition(self.component_step("Warn if trend ledger record errored (advisory, never fails)")),
            "report": condition(self.component_step("Report benchmark failures after publication")),
        }

        def evaluate(expression, select_ok, empty, record_exit):
            expression = expression.strip()
            if expression.startswith("${{"):
                expression = expression.removeprefix("${{").removesuffix("}}").strip()
            implicit = not re.search(r"\b(?:cancelled|always|success|failure)\(\)", expression)
            for name, local in {
                "!cancelled()": "True",
                "steps.select.outputs.empty": "empty",
                "steps.record.outputs.exit_code": "record_exit",
                "github.event_name": "event_name",
                "github.ref": "ref",
                "startsWith(": "starts_with(",
                "&&": " and ",
                "||": " or ",
            }.items():
                expression = expression.replace(name, local)
            self.assertNotRegex(expression, r"github\.|steps\.|!(?!=)", "an unmapped name or operator is left")
            scope = {"empty": empty, "record_exit": record_exit, "event_name": "push", "ref": "refs/heads/main",
                     "starts_with": lambda value, prefix: value.lower().startswith(prefix.lower())}
            value = eval(expression, {"__builtins__": {}}, scope)
            return bool(value) and (select_ok or not implicit)

        # (select step succeeded, its `empty` output, the record step's exit code output) -> steps that run.
        cases = {
            (True, "true", ""): set(),
            (True, "false", "0"): {"cache", "compile", "record", "publish", "report"},
            (True, "false", "1"): {"cache", "compile", "record", "publish", "page", "report"},
            (False, "", "1"): {"record", "publish", "page", "report"},
        }
        for (select_ok, empty, record_exit), expected in cases.items():
            with self.subTest(select_ok=select_ok, empty=empty, record_exit=record_exit):
                ran = {name for name, expression in conditions.items()
                       if evaluate(expression, select_ok, empty, record_exit)}
                self.assertEqual(ran, expected)

        # Must-fail arm: without the select guard the record step runs for an empty component and its error record
        # pages the tracking issue, which is what the guard exists to prevent.
        unguarded = {name: expression.replace(" && steps.select.outputs.empty != 'true'", "")
                     for name, expression in conditions.items() if name in ("record", "page")}
        self.assertNotEqual(unguarded, {name: conditions[name] for name in unguarded})
        self.assertTrue(evaluate(unguarded["record"], True, "true", ""))
        self.assertTrue(evaluate(unguarded["page"], True, "true", ""))


class FilteredCargoTestWorkflowTests(unittest.TestCase):
    ASSERT_SCRIPT = REPO_ROOT / "scripts" / "assert-tests-ran.sh"
    SUMMARY = "test result: ok. 2 passed; 0 failed; 3 ignored; 0 measured; 9 filtered out; finished in 0.01s\n"
    ZERO_SUMMARY = "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.00s\n"

    @staticmethod
    def name_filter(command: str) -> str | None:
        if "cargo" not in command:
            return None
        words = shlex.split(command, comments=True)
        if "cargo" not in words:
            return None
        words = words[words.index("cargo") + 1 :]
        if words and words[0].startswith("+"):
            words = words[1:]
        if not words or words.pop(0) != "test":
            return None
        value_options = {
            "-p",
            "--package",
            "--exclude",
            "--features",
            "-F",
            "--manifest-path",
            "--target",
            "--target-dir",
            "--profile",
            "--bin",
            "--example",
            "--test",
            "--bench",
            "--config",
            "--message-format",
            "--color",
            "-j",
            "--jobs",
            "-Z",
        }
        while words:
            word = words.pop(0)
            if word in {"--", "|", "||", "&&", ";", "2>&1", ">", ">>"}:
                break
            if word in value_options:
                if not words:
                    raise AssertionError(f"missing value for {word}: {command}")
                words.pop(0)
            elif not word.startswith("-"):
                return word
        return None

    @classmethod
    def filtered_steps(cls, workflow: str):
        # Match the repository's indented run scalars, then let shlex distinguish
        # Cargo option values from test-name filters. No YAML dependency is needed
        # by the stdlib-only lint entry point. Unsupported Cargo-bearing scalars
        # fail loudly instead of disappearing from the discovered population.
        lines = workflow.splitlines()
        for index, line in enumerate(lines):
            match = re.fullmatch(r"( *)(- )?run: (.*)", line)
            if not match:
                continue
            indent = len(match[1]) + len(match[2] or "")
            end = index + 1
            while end < len(lines):
                following = lines[end]
                if (
                    following.strip()
                    and len(following) - len(following.lstrip()) <= indent
                ):
                    break
                end += 1
            scalar = match[3]
            continuation = "\n".join(lines[index + 1 : end])
            marker = scalar.split("#", 1)[0].strip()
            if marker in {"|", "|-", "|+"}:
                body = continuation
            elif scalar.startswith(("'", '"', ">", "|")) or "cargo" in continuation:
                if "cargo" in scalar or "cargo" in continuation:
                    raise AssertionError(
                        f"unsupported Cargo run scalar at line {index + 1}"
                    )
                continue
            else:
                body = scalar
            commands = [
                value.strip()
                for value in body.replace("\\\n", " ").splitlines()
                if value.strip() and not value.lstrip().startswith("#")
            ]
            for command_index, command in enumerate(commands):
                name = cls.name_filter(command)
                if name is None:
                    continue
                start = index
                step_indent = indent - 2
                while start > 0 and not lines[start].startswith(
                    " " * step_indent + "- "
                ):
                    start -= 1
                step_end = end
                while step_end < len(lines):
                    following = lines[step_end]
                    if (
                        following.strip()
                        and len(following) - len(following.lstrip()) <= step_indent
                    ):
                        break
                    step_end += 1
                yield (
                    index + 1,
                    name,
                    commands[command_index:],
                    "\n".join(lines[start:step_end]),
                )

    def assert_guarded(self, site):
        line, name, commands, step = site
        label = f"line {line}, filter {name}"
        words = shlex.split(commands[0], comments=True)
        self.assertEqual(words[-4:-1], ["2>&1", "|", "tee"], label)
        log = words[-1]
        self.assertTrue(log.startswith("$RUNNER_TEMP/"), label)
        self.assertGreaterEqual(len(commands), 2, label)
        self.assertEqual(
            shlex.split(commands[1], comments=True),
            ["../scripts/assert-tests-ran.sh", log, "1"],
            label,
        )
        self.assertRegex(step, r"(?m)^\s+shell: bash$", label)
        self.assertNotRegex(step, r"continue-on-error:\s*(?:true|\$)", label)

    def test_every_filtered_cargo_step_has_a_captured_floor(self):
        sites = [
            (path.name, site)
            for path in sorted(WORKFLOWS.glob("*.y*ml"))
            for site in self.filtered_steps(path.read_text())
        ]
        self.assertTrue(sites, "no filtered Cargo tests discovered")
        print(
            f"FilteredCargoTestWorkflowTests: {len(sites)} filtered steps discovered",
            flush=True,
        )
        for path, site in sites:
            with self.subTest(workflow=path, filter=site[1]):
                self.assert_guarded(site)

    def test_discovery_detects_a_new_unguarded_site(self):
        workflow = (
            "jobs:\n  new-job:\n    steps:\n      - name: New filtered suite\n"
            "        run: cargo test -p example --features sample new_filter\n"
        )
        sites = list(self.filtered_steps(workflow))
        self.assertEqual(len(sites), 1)
        self.assertEqual(sites[0][1], "new_filter")
        with self.assertRaises(AssertionError):
            self.assert_guarded(sites[0])

    def test_discovery_distinguishes_filters_from_option_values(self):
        for command in (
            "cargo test --workspace --all-features",
            "cargo test -p sample --test integration -- --ignored",
            "cargo test --target wasm32-wasip1 2>&1 | tee /tmp/result.log",
            "cargo test --features 'one two' --bin example",
        ):
            with self.subTest(command=command):
                self.assertIsNone(self.name_filter(command))
        self.assertEqual(
            self.name_filter(
                "cargo +1.95.0 test --package=sample --lib 'module::test'"
            ),
            "module::test",
        )

    def test_discovery_cannot_skip_cargo_in_block_scalars(self):
        prefix = "jobs:\n  example:\n    steps:\n      - name: Filtered suite\n"
        for marker in ("|", "|-", "| # a comment"):
            with self.subTest(marker=marker):
                workflow = (
                    prefix + f"        run: {marker}\n          cargo test new_filter\n"
                )
                sites = list(self.filtered_steps(workflow))
                self.assertEqual(len(sites), 1)
                self.assertEqual(sites[0][1], "new_filter")
        for marker in (">", "|2", "&anchored |"):
            with self.subTest(marker=marker):
                workflow = (
                    prefix + f"        run: {marker}\n          cargo test new_filter\n"
                )
                with self.assertRaisesRegex(
                    AssertionError, "unsupported Cargo run scalar"
                ):
                    list(self.filtered_steps(workflow))

    def test_removing_each_discovered_assertion_is_detected(self):
        for path in sorted(WORKFLOWS.glob("*.y*ml")):
            for site in self.filtered_steps(path.read_text()):
                line, name, commands, step = site
                with self.subTest(workflow=path.name, filter=name):
                    self.assert_guarded(site)
                    with self.assertRaises(AssertionError):
                        self.assert_guarded((line, name, commands[:1], step))

    def run_assertion(self, content: str | None, floor="1", *, fake_awk=None):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            log = root / "selected_filter.log"
            if content is not None:
                log.write_text(content)
            env = os.environ.copy()
            if fake_awk is not None:
                awk = root / "awk"
                awk.write_text("#!/bin/sh\n" + fake_awk)
                awk.chmod(0o755)
                env["PATH"] = f"{root}:{env['PATH']}"
            return subprocess.run(
                ["bash", str(self.ASSERT_SCRIPT), str(log), floor],
                capture_output=True,
                text=True,
                check=False,
                env=env,
            )

    def test_nonzero_summary_passes_and_reports_count(self):
        for count in (2, 82, 717):
            with self.subTest(count=count):
                result = self.run_assertion(
                    self.SUMMARY.replace("2 passed", f"{count} passed")
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"counted={count} floor=1", result.stdout)
                self.assertIn("selected_filter", result.stdout)

    def test_sums_passed_and_failed_across_harnesses(self):
        result = self.run_assertion(
            self.SUMMARY
            + "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s\n",
            "3",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("counted=3 floor=3", result.stdout)
        self.assertNotEqual(self.run_assertion(self.SUMMARY, "3").returncode, 0)

    def test_colored_crlf_summaries_are_counted_and_validated(self):
        summary = self.SUMMARY.replace("ok.", "\x1b[32mok\x1b[0m.").replace(
            "\n", "\r\n"
        )
        result = self.run_assertion(summary)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("counted=2 floor=1", result.stdout)
        malformed = "\x1b[32mtest result: ok. 717junk passed; 0 failed;\x1b[0m\r\n"
        self.assertNotEqual(self.run_assertion(summary + malformed).returncode, 0)

    def test_truncated_and_trailing_text_summaries_are_malformed(self):
        # A summary cut off after the failed count, or followed by anything after
        # the cargo grammar, is not a summary; it must fail closed, not count.
        for content in (
            "test result: ok. 1 passed; 0 failed;\n",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;\n",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s extra\n",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s; more\n",
        ):
            with self.subTest(content=content):
                result = self.run_assertion(self.SUMMARY + content)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("malformed test summary", result.stderr)
        without_timing = self.SUMMARY.replace("; finished in 0.01s", "")
        self.assertEqual(self.run_assertion(without_timing).returncode, 0)

    def test_zero_selection_and_no_summary_fail(self):
        for content in (self.ZERO_SUMMARY, "", "running 1 test\n"):
            with self.subTest(content=content):
                result = self.run_assertion(content)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("counted=0 floor=1", result.stdout + result.stderr)

    def test_result_module_test_names_are_not_summaries(self):
        test_line = "test result::tests::default_is_zero_state_zero_count ... ok\n"
        result = self.run_assertion(test_line + self.SUMMARY)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("counted=2 floor=1", result.stdout)
        for malformed in (
            "test result:ok. 1 passed; 0 failed;\n",
            "test result:garbage\n",
        ):
            with self.subTest(malformed=malformed):
                result = self.run_assertion(self.SUMMARY + malformed)
                self.assertEqual(result.returncode, 2, result.stdout)
                self.assertIn("malformed test summary", result.stderr)

    def test_any_malformed_summary_fails_even_beside_a_valid_one(self):
        for passed, failed in (
            ("717junk", "0"),
            ("unreadable", "unknown"),
            ("1", "0junk"),
            ("-1", "0"),
            ("1.5", "0"),
            ("", "0"),
            ("1", ""),
        ):
            with self.subTest(passed=passed, failed=failed):
                malformed = f"test result: ok. {passed} passed; {failed} failed; 0 ignored; 0 measured; 0 filtered out\n"
                result = self.run_assertion(self.SUMMARY + malformed)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("floor=1", result.stdout + result.stderr)

    def test_missing_log_and_invalid_floor_fail(self):
        self.assertNotEqual(self.run_assertion(None).returncode, 0)
        for floor in ("0", "-1", "", "1junk", "1.5", "99999999999999999999"):
            with self.subTest(floor=floor):
                self.assertNotEqual(
                    self.run_assertion(self.SUMMARY, floor).returncode, 0
                )

    def test_parser_failure_cannot_pass_with_plausible_stdout(self):
        result = self.run_assertion(self.SUMMARY, fake_awk="printf '100\\n'\nexit 7\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("parser exited 7", result.stderr)

    def test_invalid_parser_output_and_count_overflow_fail(self):
        for output in ("junk", "08", "99999999999999999999", "1\\n2"):
            with self.subTest(output=output):
                result = self.run_assertion(
                    self.SUMMARY, fake_awk=f"printf '{output}\\n'\n"
                )
                self.assertNotEqual(result.returncode, 0, result.stdout)
        result = self.run_assertion(
            self.SUMMARY
            + "test result: ok. 2147483647 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
        )
        self.assertNotEqual(result.returncode, 0, result.stdout)

    def test_unreadable_log_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            log = pathlib.Path(directory) / "unreadable.log"
            log.write_text(self.SUMMARY)
            log.chmod(0)
            try:
                if os.access(log, os.R_OK):
                    self.skipTest("this account can read mode-000 files")
                result = subprocess.run(
                    ["bash", str(self.ASSERT_SCRIPT), str(log), "1"],
                    capture_output=True,
                    text=True,
                    check=False,
                )
            finally:
                log.chmod(0o600)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unreadable", result.stderr)

    def test_helper_keeps_lf_with_windows_checkout_conversion(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            repo = root / "repo"
            checkout = root / "checkout"
            repo.mkdir()
            checkout.mkdir()
            script = pathlib.Path("scripts/assert-tests-ran.sh")
            source = repo / script
            source.parent.mkdir()
            source.write_bytes(self.ASSERT_SCRIPT.read_bytes())
            source.chmod(self.ASSERT_SCRIPT.stat().st_mode & 0o777)
            attributes = REPO_ROOT / ".gitattributes"
            staged = [str(script)]
            if attributes.is_file():
                (repo / attributes.name).write_bytes(attributes.read_bytes())
                staged.append(attributes.name)
            env = os.environ.copy()
            env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            for args in (
                ["init", "--quiet"],
                ["config", "core.autocrlf", "true"],
                ["add", "--", *staged],
                ["checkout-index", f"--prefix={checkout}{os.sep}", "--all"],
            ):
                result = subprocess.run(
                    ["git", *args],
                    cwd=repo,
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            exported = checkout / script
            self.assertEqual(
                exported.read_bytes().count(b"\r\n"),
                0,
                f"{script} was converted to CRLF under core.autocrlf=true",
            )
            log = root / "selected_filter.log"
            log.write_text(self.SUMMARY)
            result = subprocess.run(
                [str(exported), str(log), "1"],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("counted=2 floor=1", result.stdout)

    def test_each_discovered_step_runs_the_gate_and_preserves_pipeline_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            cargo = root / "cargo"
            cargo.write_text(
                '#!/bin/sh\nprintf "%s\\n" "$TEST_SUMMARY"\nexit "$TEST_STATUS"\n'
            )
            cargo.chmod(0o755)
            env = os.environ.copy()
            env.update(PATH=f"{root}:{env['PATH']}", RUNNER_TEMP=str(root))
            sites = [
                site
                for path in sorted(WORKFLOWS.glob("*.y*ml"))
                for site in self.filtered_steps(path.read_text())
            ]
            self.assertTrue(sites)
            for _, name, commands, _ in sites:
                for summary, cargo_status, expected in (
                    (self.SUMMARY, "0", 0),
                    (self.ZERO_SUMMARY, "0", 1),
                    (self.SUMMARY, "7", 7),
                ):
                    with self.subTest(
                        filter=name, summary=summary, status=cargo_status
                    ):
                        env.update(TEST_SUMMARY=summary, TEST_STATUS=cargo_status)
                        result = subprocess.run(
                            [
                                "bash",
                                "--noprofile",
                                "--norc",
                                "-eo",
                                "pipefail",
                                "-c",
                                "\n".join(commands),
                            ],
                            cwd=REPO_ROOT / "crates",
                            env=env,
                            capture_output=True,
                            text=True,
                            check=False,
                        )
                        self.assertEqual(
                            result.returncode, expected, result.stdout + result.stderr
                        )
            tee = root / "tee"
            tee.write_text("#!/bin/sh\ncat >/dev/null\nexit 9\n")
            tee.chmod(0o755)
            env.update(TEST_SUMMARY=self.SUMMARY, TEST_STATUS="0")
            for _, name, commands, _ in sites:
                with self.subTest(filter=name, failure="tee"):
                    result = subprocess.run(
                        [
                            "bash",
                            "--noprofile",
                            "--norc",
                            "-eo",
                            "pipefail",
                            "-c",
                            "\n".join(commands),
                        ],
                        cwd=REPO_ROOT / "crates",
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertEqual(
                        result.returncode, 9, result.stdout + result.stderr
                    )

    def test_bare_success_check_cannot_distinguish_zero_selection(self):
        with tempfile.TemporaryDirectory() as directory:
            log = pathlib.Path(directory) / "selected_filter.log"
            log.write_text(self.ZERO_SUMMARY)
            bare = subprocess.run(
                ["bash", "-c", 'cat "$1"; exit 0', "cargo-style", str(log)],
                capture_output=True,
                text=True,
                check=False,
            )
            guarded = subprocess.run(
                ["bash", str(self.ASSERT_SCRIPT), str(log), "1"],
                capture_output=True,
                text=True,
                check=False,
            )
        self.assertEqual(bare.returncode, 0)
        self.assertNotEqual(guarded.returncode, 0)


class HarnessEnvironmentTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tests_dir = str(REPO_ROOT / "tests")
        sys.path.insert(0, tests_dir)
        try:
            import kkernel_binary
            import smoke_test
        finally:
            sys.path.remove(tests_dir)
        cls.kkernel_binary = kkernel_binary
        cls.smoke = smoke_test

    def test_contract_binary_honors_cargo_target_dir_and_explicit_override(self):
        resolve = self.kkernel_binary.resolve_binary_path
        absolute_target = REPO_ROOT / ".test-target"
        self.assertEqual(
            pathlib.Path(resolve({"CARGO_TARGET_DIR": str(absolute_target)})),
            absolute_target / "release" / "kkernel",
        )
        self.assertEqual(
            pathlib.Path(resolve({"CARGO_TARGET_DIR": "custom-target"})),
            REPO_ROOT / "crates" / "custom-target" / "release" / "kkernel",
        )
        self.assertEqual(
            resolve(
                {
                    "CARGO_TARGET_DIR": str(absolute_target),
                    "KKERNEL_BINARY": "/explicit/kkernel",
                }
            ),
            "/explicit/kkernel",
        )

    def test_ci_sh_binary_resolver_matches_python_module(self):
        # ci.sh runs each phase as its own process on CI (release, contract-tests,
        # smoke-tests, vector-smoke, and contract-suite are separate workflow
        # steps), so the shell resolver and the Python resolver each phase's
        # harness uses must agree without relying on an inherited export.
        ci_sh = REPO_ROOT / "scripts" / "ci.sh"
        absolute_target = REPO_ROOT / ".test-target-abs"
        cases = [
            {"CARGO_TARGET_DIR": str(absolute_target)},
            {"CARGO_TARGET_DIR": "custom-target-rel"},
            {},
        ]
        for extra_env in cases:
            env = os.environ.copy()
            env.pop("KKERNEL_BINARY", None)
            env.pop("CARGO_TARGET_DIR", None)
            env.update(extra_env)
            completed = subprocess.run(
                ["sh", str(ci_sh), "--print-binary-path"],
                cwd=REPO_ROOT,
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )
            shell_path = os.path.normpath(completed.stdout.strip())
            python_path = os.path.normpath(self.kkernel_binary.resolve_binary_path(env))
            self.assertEqual(shell_path, python_path, f"mismatch for env {extra_env}")

    def test_smoke_child_environment_removes_pack_override(self):
        child = self.smoke.smoke_child_env(
            {"KHIVE_PACKS": "kg,formal", "PRESERVED": "yes"}
        )
        self.assertNotIn("KHIVE_PACKS", child)
        self.assertEqual(child["PRESERVED"], "yes")
        self.assertEqual(child["KHIVE_NO_DAEMON"], "1")
        self.assertTrue(pathlib.Path(child["HOME"]).is_dir())
        output = json.dumps([{"name": "kg"}, {"name": "workspace"}, {"name": "telemetry"}])
        result = subprocess.CompletedProcess([], 0, stdout=output, stderr="")
        with mock.patch.object(self.smoke.subprocess, "run", return_value=result) as run:
            self.assertEqual(self.smoke.shipped_pack_set(), frozenset({"kg", "workspace"}))
        self.assertEqual(run.call_args.args[0][1:], ["pack", "list"])
        self.assertNotIn("KHIVE_PACKS", run.call_args.kwargs["env"])
        for malformed in ([], [{"name": "kg"}, {"name": "kg"}]):
            result.stdout = json.dumps(malformed)
            with mock.patch.object(self.smoke.subprocess, "run", return_value=result):
                with self.assertRaises(AssertionError):
                    self.smoke.shipped_pack_set()

    def test_no_new_hand_typed_copy_of_the_shipping_pack_set(self):
        """The shipping pack set had four copies. One was replaced by a read of
        the declaration, one reddened this suite two packs behind, one silently
        shrank a gate fixture's registry, and one is a revision-pinned census
        manifest. A fifth copy would be found by the next outage, so this fails
        the moment a file outside the allow-list starts naming the set.

        Allow-list entries are not exemptions from being correct: each one
        states why it is allowed to carry the names, and three of them assert
        against the declaration in their own suite.
        """
        allowed = {
            # The declaration itself.
            "crates/khive-runtime/src/config.rs",
            # Gate fixture; its own unit test asserts equality with the declaration.
            "crates/kkernel/src/code_ingest.rs",
            # Revision-pinned census manifests, regenerated by scripts/writer_census.py.
            "scripts/data/writer-census-v1.json",
            "crates/khive-runtime/tests/data/adr133-writer-census.json",
            # An accepted ADR is a historical record; it is amended, never rewritten.
            "docs/adr/ADR-027-dynamic-pack-loading.md",
            # Reference pages that enumerate the shipped packs for a reader.
            "docs/guide/api-reference.md",
            "crates/khive-pack-kg/README.md",
            # This file: the allow-list above names the packs by construction.
            "scripts/tests/test_ci_workflows.py",
            # An enumerated contract test whose FIRST assertion is equality with
            # the declaration, so the enumeration below it cannot drift silently.
            "crates/khive-runtime/src/runtime_tests.rs",
            # Same shape: the description scan pairs each pack name with the
            # handler table it publishes, and its first assertion is that the
            # names cover built_in_packs() with a declared, checked remainder.
            "crates/kkernel/tests/descriptions_are_written_for_callers.rs",
            # Feature-to-factory controls must enumerate the expected names independently.
            "crates/kkernel/tests/support/linked_packs.rs",
            "crates/khive-mcp/tests/linked_pack_features.rs",
            "crates/khive-mcp/tests/verb_surface_conformance.rs",
            # This is the fixed population of the ADR-133 historical census.
            "crates/khive-runtime/tests/adr133_writer_census.rs",
        }
        names = {
            "kg", "gtd", "memory", "brain", "comm", "schedule", "knowledge",
            "session", "git", "code", "workspace", "blob", "tool", "exec",
        }
        token = re.compile(r'["`]([a-z_]+)["`]')
        offenders = []
        for base in ("crates", "scripts", "tests", "python", "docs"):
            root = REPO_ROOT / base
            if not root.is_dir():
                continue
            for path in root.rglob("*"):
                if path.is_dir() or "target" in path.parts or "__pycache__" in path.parts:
                    continue
                if path.suffix not in {".rs", ".py", ".md", ".json", ".toml"}:
                    continue
                rel = path.relative_to(REPO_ROOT).as_posix()
                if rel in allowed:
                    continue
                try:
                    lines = path.read_text(errors="replace").splitlines()
                except OSError:
                    continue
                for i in range(len(lines)):
                    window = "\n".join(lines[i : i + 20])
                    if len(set(token.findall(window)) & names) >= 9:
                        offenders.append(f"{rel}:{i + 1}")
                        break
        self.assertEqual(
            [],
            offenders,
            "a new hand-typed copy of the shipping pack set appeared; read it from "
            "RuntimeConfig::built_in_packs() instead, or add the path to the allow-list "
            "above with the reason it is allowed to carry the names",
        )

    def test_full_ci_reports_failed_and_skipped_phases(self):
        # Run the real run_all loop with CI_SH_TEST_FAIL_PHASE forcing the first
        # phase to fail without executing it, and assert on the actual reported
        # output rather than on source text that could drift from behavior.
        ci_sh = REPO_ROOT / "scripts" / "ci.sh"
        env = os.environ.copy()
        env["CI_SH_TEST_FAIL_PHASE"] = "no-stubs-scan"
        completed = subprocess.run(
            ["sh", str(ci_sh)],
            cwd=REPO_ROOT,
            env=env,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("Failed phase: no-stubs-scan (exit 1)", completed.stderr)
        self.assertIn("Skipped phases:", completed.stderr)
        self.assertIn("lockfile", completed.stderr)
        self.assertIn("contract-suite", completed.stderr)


class DocsFormatPhaseTests(unittest.TestCase):
    def run_docs_fmt(self, path_value):
        env = os.environ.copy()
        env["PATH"] = path_value
        return subprocess.run(
            ["sh", str(REPO_ROOT / "scripts" / "ci.sh"), "docs-fmt"],
            cwd=REPO_ROOT,
            env=env,
            check=False,
            capture_output=True,
            text=True,
        )

    def test_docs_job_runs_the_committed_phase(self):
        # The hosted docs job and a local run have to execute one command, not
        # two copies of it: the workflow carried its own `deno fmt --check` for
        # long enough that a hand-padded markdown table passed every phase in
        # ci.sh and failed on the hosted side.
        docs_job = indented_block(workflow_text("ci.yml"), "docs", 2)
        self.assertIn("run: scripts/ci.sh docs-fmt", docs_job)
        self.assertNotIn("deno fmt", docs_job)
        self.assertIn("denoland/setup-deno@v2", docs_job)
        # The documentation lane skips every other job that reads Markdown by content, so the docs job runs
        # those readers: the ADR lints and the repository-wide identifier ban, with the ripgrep it needs.
        self.assertIn("run: scripts/ci.sh adr-lint", docs_job)
        self.assertIn("astral-sh/setup-uv@v5", docs_job)
        install = docs_job.index("run: scripts/ci-install-ripgrep.sh")
        self.assertLess(install, docs_job.index("run: scripts/ci.sh content-sweeps"))

    def test_docs_job_checks_generated_benchmark_reference_blocks(self):
        # The benchmark reference block is generated from a committed file. A
        # shallow checkout can hold the document without the baseline commit the
        # renderer must date, so the docs job fetches full history before running
        # the renderer's own tests and its fail-closed drift check.
        job = indented_block(workflow_text("ci.yml"), "docs", 2)
        self.assertIn("fetch-depth: 0", job)
        self.assertIn("actions/setup-python@v6", job)
        self.assertIn(
            "run: python3 -m unittest scripts.tests.test_render_bench_reference -v",
            job,
        )
        self.assertIn("run: python3 scripts/render-bench-reference.py --check", job)
        tests = job.index("test_render_bench_reference")
        check = job.index("render-bench-reference.py --check")
        self.assertLess(tests, check)

    def test_ripgrep_install_has_one_copy(self):
        workflow = workflow_text("ci.yml")
        self.assertNotIn("apt-get install", workflow)
        # khive-contract, the one phase that needs rg, runs in the release-checks job.
        release_job = indented_block(workflow, "release-checks", 2)
        self.assertIn("run: ../scripts/ci-install-ripgrep.sh", release_job)
        script = (REPO_ROOT / "scripts" / "ci-install-ripgrep.sh").read_text()
        self.assertIn("apt-get install --yes ripgrep", script)
        self.assertIn("set -euo pipefail", script)

    def test_content_sweeps_phase_runs_the_identifier_ban_by_node_id(self):
        # A node id, not a -k filter: a renamed test fails collection instead of selecting nothing.
        script = (REPO_ROOT / "scripts" / "ci.sh").read_text()
        body = script.split("phase_content_sweeps() {", 1)[1].split("\n}\n", 1)[0]
        # The ban reads this file too; a line that names its test file is on its allow-list.
        node = "tests/test_no_importance_in_manifest.py::test_no_importance_identifiers_in_repo"
        self.assertIn(node, body)
        contract_file, function = node.split("::")
        contract = REPO_ROOT / "tests" / "khive-contract" / contract_file
        self.assertIn(f"def {function}(", contract.read_text())

    def test_content_sweeps_phase_runs_the_pack_set_copy_check_by_name(self):
        # This check reads Markdown by content and otherwise runs only in phase_lint, which the
        # documentation lane skips.
        script = (REPO_ROOT / "scripts" / "ci.sh").read_text()
        body = script.split("phase_content_sweeps() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn('"$SCRIPT_DIR/tests/test_ci_workflows.py"', body)
        self.assertIn("HarnessEnvironmentTests.test_no_new_hand_typed_copy_of_the_shipping_pack_set", body)
        self.assertTrue(callable(getattr(HarnessEnvironmentTests,
                                         "test_no_new_hand_typed_copy_of_the_shipping_pack_set", None)))

    def test_content_sweeps_phase_runs_the_guide_table_checks(self):
        # The directory-map comparison needs only the tree, so it runs in the lane every change runs.
        script = (REPO_ROOT / "scripts" / "ci.sh").read_text()
        body = script.split("phase_content_sweeps() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn('python3 "$SCRIPT_DIR/../tests/test_documented_guide_tables.py"', body)
        tests = (REPO_ROOT / "tests" / "test_documented_guide_tables.py").read_text()
        self.assertIn("def test_repository_directory_map_matches_the_tree(", tests)

    def test_docs_fmt_refuses_when_deno_is_absent(self):
        # The absence arm decides whether this gate can be emptied in silence: a
        # skip would exit 0 and check nothing. The stub arm runs the identical
        # invocation with a deno on PATH, so the pair shows the refusal comes
        # from the missing binary rather than from the phase never running, and
        # it reads back the argv to prove the phase checks rather than formats.
        minimal_path = "/usr/bin:/bin"
        for directory in minimal_path.split(":"):
            if pathlib.Path(directory, "deno").exists():
                self.skipTest(f"deno is installed in {directory}, which the absence arm empties")

        with tempfile.TemporaryDirectory() as tmp:
            stub_dir = pathlib.Path(tmp, "bin")
            stub_dir.mkdir()
            argv_log = pathlib.Path(tmp, "argv")
            stub = stub_dir / "deno"
            stub.write_text(
                "#!/bin/sh\n"
                f'printf "%s\\n" "$@" > {shlex.quote(str(argv_log))}\n'
                "exit 0\n"
            )
            stub.chmod(0o755)

            absent = self.run_docs_fmt(minimal_path)
            self.assertEqual(absent.returncode, 1, absent.stdout + absent.stderr)
            self.assertIn("deno not found on PATH", absent.stderr)
            self.assertFalse(argv_log.exists())

            present = self.run_docs_fmt(f"{stub_dir}:{minimal_path}")
            self.assertEqual(present.returncode, 0, present.stdout + present.stderr)
            self.assertEqual(argv_log.read_text().split(), ["fmt", "--check"])


class CiPhaseListTests(unittest.TestCase):
    def test_unknown_phase_message_lists_every_dispatched_phase(self):
        script = (REPO_ROOT / "scripts" / "ci.sh").read_text()
        dispatched = re.findall(r"(?m)^        ([a-z-]+)\) phase_", script)
        self.assertIn("adr-lint", dispatched)
        completed = subprocess.run(
            ["sh", str(REPO_ROOT / "scripts" / "ci.sh"), "no-such-phase"],
            cwd=REPO_ROOT, capture_output=True, text=True, timeout=30, check=False,
        )
        self.assertEqual(completed.returncode, 2, completed.stderr)
        listed = re.search(r"(?m)^Valid phases: (.+)$", completed.stderr)
        self.assertIsNotNone(listed, completed.stderr)
        self.assertEqual(listed.group(1).split(), dispatched)


class LockfilePhaseTests(unittest.TestCase):
    """`ci.sh lockfile` holds every tracked Cargo.lock to its manifests, not only the workspace lock."""

    TRACKED = ["bench/blake3-feature-compare/Cargo.lock", "crates/Cargo.lock", "crates/khive-merge/Cargo.lock"]

    def run_lockfile(self, tracked, stale=None, git_exit=0):
        with tempfile.TemporaryDirectory(prefix="lockfile-phase-") as directory:
            root = pathlib.Path(directory)
            calls = root / "calls"
            calls.touch()
            listing = root / "tracked"
            listing.write_text("".join(f"{path}\n" for path in tracked))
            git = root / "git"
            git.write_text(
                "#!/bin/sh\n"
                'printf "git %s\\n" "$*" >> "$LOCKFILE_CALLS"\n'
                'cat "$LOCKFILE_TRACKED"\n'
                'exit "$LOCKFILE_GIT_EXIT"\n'
            )
            cargo = root / "cargo"
            cargo.write_text(
                "#!/bin/sh\n"
                'printf "cargo %s\\n" "$*" >> "$LOCKFILE_CALLS"\n'
                'case "$*" in *"/$LOCKFILE_STALE") echo "error: cannot update the lock file" >&2; exit 101;; esac\n'
            )
            for stub in (git, cargo):
                stub.chmod(0o700)
            env = {key: value for key, value in os.environ.items()
                   if key not in {"BASH_ENV", "ENV", "TEST_SCOPE"} and not key.startswith("BASH_FUNC_")}
            env.update(PATH=str(root) + os.pathsep + env.get("PATH", ""), LOCKFILE_CALLS=str(calls),
                       LOCKFILE_TRACKED=str(listing), LOCKFILE_STALE=stale or "no/such/Cargo.toml",
                       LOCKFILE_GIT_EXIT=str(git_exit))
            result = subprocess.run(
                ["sh", str(REPO_ROOT / "scripts" / "ci.sh"), "lockfile"],
                cwd=REPO_ROOT, env=env, text=True, capture_output=True, timeout=30, check=False,
            )
            return result, calls.read_text().splitlines()

    @staticmethod
    def metadata_manifests(calls):
        """The manifest each `cargo metadata` call named, relative to the repository root."""
        return [line.split()[-1].split("/scripts/../", 1)[1] for line in calls if line.startswith("cargo metadata ")]

    def test_every_tracked_lock_outside_the_workspace_is_checked_against_its_manifests(self):
        result, calls = self.run_lockfile(self.TRACKED)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("cargo check --workspace --locked", calls)
        self.assertTrue(any(line.startswith("git -C ") and " ls-files " in line for line in calls), calls)
        self.assertEqual(self.metadata_manifests(calls),
                         ["bench/blake3-feature-compare/Cargo.toml", "crates/khive-merge/Cargo.toml"])
        for line in calls:
            if line.startswith("cargo metadata "):
                self.assertIn("--locked", line.split())

    def test_a_stale_lock_outside_the_workspace_fails_the_phase_and_is_named(self):
        result, calls = self.run_lockfile(self.TRACKED, stale="crates/khive-merge/Cargo.toml")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("lockfile: crates/khive-merge/Cargo.lock does not match its manifests", result.stderr)
        self.assertIn("cargo update --workspace --manifest-path crates/khive-merge/Cargo.toml", result.stderr)
        # Control: the same list with nothing stale passes, so the failure is the stale lock.
        control, _ = self.run_lockfile(self.TRACKED)
        self.assertEqual(control.returncode, 0, control.stderr)

    def test_a_broken_list_fails_before_any_lock_is_read(self):
        for label, tracked, git_exit, message in (
                ("no workspace lock", ["crates/khive-merge/Cargo.lock"], 0, "does not name crates/Cargo.lock"),
                ("empty", [], 0, "does not name crates/Cargo.lock"),
                ("git failed", self.TRACKED, 128, "cannot list the tracked Cargo.lock files")):
            with self.subTest(label):
                result, calls = self.run_lockfile(tracked, git_exit=git_exit)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertEqual(self.metadata_manifests(calls), [])


class CoreOnlyFeatureWorkflowTests(unittest.TestCase):
    def test_full_only_steps_and_always_on_checks(self):
        job = indented_block(workflow_text("ci.yml"), "core-only", 2)
        checks = {
            "Pin the real toolchain bin on PATH", "Report Core-only mode",
            "Compile every target without the optional packs",
            "Keep Git's normal dependency graph independent of Exec and Tool",
        }
        named = job.split("      - name: ")[1:]
        self.assertEqual(len(named), 18)
        for step in named:
            name = step.splitlines()[0]
            required = "env.CORE_FULL == 'true'"
            if name == "Warm the embedding model cache":
                required += " && steps.model-cache.outputs.cache-hit != 'true'"
            elif name == "Check each optional pack independently":
                required = "${{ !cancelled() && env.CORE_FULL == 'true' }}"
            self.assertEqual(re.findall(r"(?m)^        if: (.*)$", step),
                             [] if name in checks else [required], name)

    def test_git_dependency_probe_requires_git_and_refuses_exec_or_tool(self):
        job = indented_block(workflow_text("ci.yml"), "core-only", 2)
        step = step_block(job, "Keep Git's normal dependency graph independent of Exec and Tool")
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as tmp:
            cargo = pathlib.Path(tmp) / "cargo"
            cargo.write_text('#!/bin/sh\necho "$@" > "$RUNNER_TEMP/args"\nprintf "%s\\n" "$PACKAGES"\n')
            cargo.chmod(0o700)
            for packages, ok in (("git", True), ("kg", False), ("git exec", False), ("git tool", False)):
                result = subprocess.run(
                    ["bash", "-c", script], capture_output=True, text=True, timeout=5,
                    env={"PATH": f"{tmp}:{os.environ['PATH']}", "RUNNER_TEMP": tmp,
                         "PACKAGES": "\n".join("khive-pack-" + p + " v1" for p in packages.split())})
                self.assertEqual(result.returncode, 0 if ok else 1, result.stderr)
                self.assertEqual((pathlib.Path(tmp) / "args").read_text().strip(),
                                 "tree --locked -p khive-pack-git --edges normal --target all --prefix none --format {p}")

    def run_feature_checks(self, failing_feature):
        job = indented_block(workflow_text("ci.yml"), "core-only", 2)
        step = step_block(job, "Check each optional pack independently")
        self.assertIn("if: ${{ !cancelled() && env.CORE_FULL == 'true' }}", step)
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory(prefix="core-features-") as directory:
            root = pathlib.Path(directory)
            calls = root / "calls"
            summary = root / "summary"
            cargo = root / "cargo"
            cargo.write_text(
                "#!/bin/sh\n"
                'printf "%s\\n" "$*" >> "$FEATURE_CALLS"\n'
                'case "$*" in *"--features $FAILING_FEATURE "*) exit 19;; esac\n'
            )
            cargo.chmod(0o700)
            env = {key: value for key, value in os.environ.items()
                   if key not in {"BASH_ENV", "ENV"} and not key.startswith("BASH_FUNC_")}
            env.update(PATH=str(root) + os.pathsep + env.get("PATH", ""),
                       FEATURE_CALLS=str(calls), FAILING_FEATURE=failing_feature,
                       GITHUB_STEP_SUMMARY=str(summary))
            result = subprocess.run(
                ["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script],
                cwd=root, env=env, text=True, capture_output=True, timeout=10,
                check=False,
            )
            invocations = [shlex.split(line) for line in calls.read_text().splitlines()]
            manifest = (REPO_ROOT / "crates/kkernel/Cargo.toml").read_text()
            feature_table = re.search(r"(?ms)^\[features\]\n(.*?)(?=^\[|\Z)", manifest)
            self.assertIsNotNone(feature_table, "manifest features table exists")
            features = set(re.findall(r"(?m)^(pack-[a-z0-9-]+)\s*=", feature_table.group(1)))
            self.assertTrue(features, "optional pack features are declared")
            self.assertEqual(len(invocations), len(features), "one check per optional pack")
            self.assertEqual(
                {tuple(args) for args in invocations},
                {("check", "-p", "kkernel", "--no-default-features", "--features", name, "--locked")
                 for name in features},
                "each feature compiles independently with defaults disabled",
            )
            return result, summary.read_text()

    def test_all_optional_features_pass_without_enabling_defaults(self):
        result, summary = self.run_feature_checks("not-a-feature")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn(": failed", summary)

    def test_middle_failure_does_not_skip_later_features_or_turn_green(self):
        result, summary = self.run_feature_checks("pack-web")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("pack-web: failed (", summary)
        self.assertIn("pack-moodboard: passed (", summary)

    def test_core_steps_build_and_test_with_defaults_disabled(self):
        job = indented_block(workflow_text("ci.yml"), "core-only", 2)
        expected = {
            "Compile every target without the optional packs": [
                "cargo", "check", "-p", "kkernel", "-p", "khive-mcp",
                "--no-default-features", "--all-targets", "--locked",
            ],
            "Run the library tests without the optional packs": [
                "cargo", "test", "-p", "kkernel", "-p", "khive-mcp",
                "--no-default-features", "--lib", "--locked",
            ],
            "Run all available kkernel tests without the optional packs": [
                "cargo", "test", "-p", "kkernel", "--no-default-features", "--locked",
            ],
        }
        for name, argv in expected.items():
            step = step_block(job, name)
            command = step.split("        run: ", 1)[1].splitlines()[0]
            self.assertEqual(shlex.split(command), argv, name)
        for test in ("optional_pack_features", "gate_operation_census",
                     "descriptions_are_written_for_callers"):
            self.assertTrue((REPO_ROOT / "crates/kkernel/tests" / f"{test}.rs").is_file(), test)

    @staticmethod
    def selected_target_feature_errors(job, manifest, inferred_targets):
        """Check kkernel targets explicitly selected by each core-only cargo test command."""
        features = manifest.get("features", {})
        targets = {target["name"]: set(target.get("required-features", []))
                   for target in manifest.get("test", [])}
        for name in inferred_targets:
            targets.setdefault(name, set())
        errors = []
        checked = 0
        job = re.sub(r"\\\n\s*", " ", job)
        for line in job.splitlines():
            match = re.search(r"\bcargo\s+test\b", line)
            if not match:
                continue
            args = shlex.split(line[match.start():])
            if any(arg in {";", "&&", "||", "|"} for arg in args):
                raise AssertionError(f"unsupported shell cargo test command: {line.strip()}")
            packages, requested, selected = set(), set(), set()
            all_features = False
            no_defaults = False
            i = 2
            while i < len(args) and args[i] != "--":
                arg = args[i]
                value = None
                if arg in {"-p", "--package", "-F", "--features", "--test"}:
                    i += 1
                    value = args[i]
                elif arg.startswith(("--package=", "--features=", "--test=")):
                    arg, value = arg.split("=", 1)
                elif arg.startswith("-p") and len(arg) > 2:
                    arg, value = "-p", arg[2:].removeprefix("=")
                elif arg.startswith("-F") and len(arg) > 2:
                    arg, value = "-F", arg[2:].removeprefix("=")
                if arg in {"-p", "--package"}:
                    packages.add(value.split("@", 1)[0])
                elif arg in {"-F", "--features"}:
                    requested.update(re.split(r"[,\s]+", value))
                elif arg == "--test":
                    selected.add(value)
                elif arg == "--no-default-features":
                    no_defaults = True
                elif arg == "--all-features":
                    all_features = True
                i += 1
            if not selected:
                continue
            if not packages and "--workspace" not in args:
                raise AssertionError(f"cargo test with --test has no explicit package: {line.strip()}")
            if "kkernel" not in packages and "--workspace" not in args:
                continue
            enabled = set(features) if all_features else set()
            if all_features:
                enabled.update(name for name, dep in manifest.get("dependencies", {}).items()
                               if isinstance(dep, dict) and dep.get("optional"))
            if not no_defaults:
                enabled.add("default")
            for feature in requested:
                if "/" not in feature:
                    enabled.add(feature)
                elif feature.startswith("kkernel/"):
                    enabled.add(feature.removeprefix("kkernel/"))
            pending = list(enabled)
            while pending:
                for dependency in features.get(pending.pop(), []):
                    if dependency.startswith("kkernel/"):
                        dependency = dependency.removeprefix("kkernel/")
                    if "/" not in dependency and not dependency.startswith("dep:") and dependency not in enabled:
                        enabled.add(dependency)
                        pending.append(dependency)
            for target in selected:
                if target not in targets:
                    if packages == {"kkernel"}:
                        errors.append(f"unknown kkernel test target {target}: {line.strip()}")
                    continue
                checked += 1
                missing = targets[target] - enabled
                if missing:
                    errors.append(f"{target} requires {sorted(missing)}: {line.strip()}")
        return errors, checked

    def test_core_only_kkernel_test_targets_have_required_features(self):
        import tomllib

        job = indented_block(workflow_text("ci.yml"), "core-only", 2)
        root = REPO_ROOT / "crates/kkernel"
        manifest = tomllib.loads((root / "Cargo.toml").read_text())
        tests_dir = root / "tests"
        inferred = {path.stem for path in tests_dir.glob("*.rs")}
        inferred.update(path.parent.name for path in tests_dir.glob("*/main.rs"))
        errors, checked = self.selected_target_feature_errors(job, manifest, inferred)
        self.assertGreater(checked, 0, "the workflow's kkernel test selections were read")
        self.assertEqual(errors, [])

    def test_core_only_target_contract_expands_features_for_multiple_packages(self):
        manifest = {"features": {"default": [], "full": ["inner"], "inner": ["pack-agent"],
                                 "pack-agent": []},
                    "test": [{"name": "mounts", "required-features": ["pack-agent"]}]}
        command = "run: cargo test -p other --package=kkernel --no-default-features --test=mounts"
        errors, checked = self.selected_target_feature_errors(command + " --features=kkernel/full", manifest, set())
        self.assertEqual((errors, checked), ([], 1))
        errors, checked = self.selected_target_feature_errors(command, manifest, set())
        self.assertEqual(checked, 1)
        self.assertTrue(any("mounts requires ['pack-agent']" in error for error in errors), errors)
        errors, checked = self.selected_target_feature_errors(command + " --all-features", manifest, set())
        self.assertEqual((errors, checked), ([], 1))

    def test_core_only_job_is_required_by_the_gate(self):
        workflow = workflow_text("ci.yml")
        gate_needs = indented_block(indented_block(workflow, "ci-gate", 2), "needs", 4)
        needs = {line.strip().removeprefix("- ") for line in gate_needs.splitlines() if line.strip()}
        self.assertIn("clippy-checks", needs, "the needs list was read")
        self.assertIn("core-only", needs)


class MsrvWorkflowTests(unittest.TestCase):
    STEP = "MSRV equals the CI toolchain"

    def run_step(self, manifest, rustc_version):
        job = indented_block(workflow_text("ci.yml"), "ci", 2)
        script = textwrap.dedent(step_block(job, self.STEP).split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            (root / "Cargo.toml").write_text(manifest)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            rustc = bin_dir / "rustc"
            rustc.write_text(f"#!/bin/sh\necho 'rustc {rustc_version} (0000000 2026-01-01)'\n")
            rustc.chmod(0o755)
            return subprocess.run(
                ["bash", "-e", "-c", script], cwd=root,
                env={**os.environ, "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', os.defpath)}"},
                capture_output=True, text=True, timeout=5, check=False,
            )

    def test_the_assertion_runs_before_the_locked_workspace_check_on_shard_one(self):
        workflow = workflow_text("ci.yml")
        job = indented_block(workflow, "ci", 2)
        self.assertIn("if: env.CI_SUITE == 'full' && matrix.shard == 1\n", step_block(job, self.STEP))
        self.assertLess(job.index(f"- name: {self.STEP}\n"), job.index("- name: Lockfile freshness\n"))
        self.assertIn("  ci-gate:", workflow, "the workflow was read")
        self.assertNotIn("  msrv-check:", workflow)

    def test_a_toolchain_other_than_rust_version_fails_the_assertion(self):
        manifest = (REPO_ROOT / "crates/Cargo.toml").read_text()
        msrv = re.search(r'(?m)^rust-version = "([^"]+)"$', manifest).group(1)
        matching = self.run_step(manifest, msrv)
        self.assertEqual(matching.returncode, 0, matching.stdout + matching.stderr)
        newer = self.run_step(manifest, "9.99.0")
        self.assertEqual(newer.returncode, 1, newer.stdout + newer.stderr)
        self.assertIn("restore a separate MSRV job", newer.stderr)
        unset = self.run_step('[workspace.package]\nversion = "0.1.0"\n', msrv)
        self.assertEqual(unset.returncode, 1, unset.stdout + unset.stderr)


class HistoricalReplayWorkflowTests(unittest.TestCase):
    CHECKOUT_NAMES = {
        "ci": "CI (${{ matrix.os }}, shard ${{ matrix.shard }}/2)",
        "khive-py": "Python client tests",
        "kg-editor": "KG Studio (Next.js)",
        "supply-chain": "Supply-chain (cargo-deny)",
        "data-leak-guard": "JSON/JSONL data-leak guard",
        "secret-scan": "Secret scan (gitleaks)",
        "docs": "Docs lint",
        "marketplace": "Marketplace example validator",
        "doc-build": "Doc build (-D warnings)",
        "dependency-review": "Dependency review",
        "wasm-parity": "wasm-parity (khive-changeset)",
        "vamana-portability": "vamana portability (ADR-110 Layer A)",
        "minio-blob-compat": "MinIO BlobStore compatibility (ADR-111 Amendment 2)",
        "postgres-store": "Postgres store (ADR-228)",
        "check-windows": "Windows compile check",
        "core-only": "Core-only feature set build and tests",
        "release-checks": "Release build and release checks (${{ matrix.os }})",
        "channel-tests": "Channel feature tests (${{ matrix.os }})",
        "s3-blob-tests": "S3 blob store library tests",
        "clippy-checks": "Clippy and forward-deployed checks (${{ matrix.os }})",
        "coverage-measurement": "Coverage measurement",
        "coverage-ratchet": "Coverage ratchet",
        "changed-paths": "Classify changed paths",
    }

    def setUp(self):
        self.workflow = workflow_text("ci.yml")
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        self.output = self.root / "output"
        self.summary = self.root / "summary"
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                        GITHUB_OUTPUT=str(self.output), GITHUB_STEP_SUMMARY=str(self.summary))
        self.env.update(NO_AUTO_MAINTENANCE)

    def script(self, job_name, step_name):
        job = indented_block(self.workflow, job_name, 2)
        step = job.split(f"- name: {step_name}\n", 1)[1]
        match = re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", step + "\n")
        self.assertIsNotNone(match, f"missing executable step {step_name}")
        return textwrap.dedent(match.group(1))

    def run_script(self, script, *, cwd=None, **env):
        self.output.write_text("")
        self.summary.write_text("")
        completed = subprocess.run(
            ["bash", "-e", "-c", script], cwd=cwd or self.root,
            env={**self.env, **env}, text=True, capture_output=True,
            timeout=10, check=False,
        )
        return completed, self.output.read_text()

    def git(self, cwd, *args):
        return subprocess.run(
            ["git", "-c", "core.hooksPath=" + os.devnull, *args], cwd=cwd,
            env=self.env, text=True, capture_output=True, timeout=10, check=True,
        ).stdout.strip()

    def repository(self):
        remote = self.root / "origin.git"
        work = self.root / "work"
        self.git(self.root, "init", "--bare", "--initial-branch=main", str(remote))
        self.git(self.root, "init", "--initial-branch=main", str(work))
        self.git(work, "config", "user.name", "CI replay fixture")
        self.git(work, "config", "user.email", "ci-replay@example.invalid")
        self.git(work, "remote", "add", "origin", str(remote))
        (work / "fixture").write_text("parent\n")
        self.git(work, "add", "fixture")
        self.git(work, "commit", "-m", "parent")
        parent = self.git(work, "rev-parse", "HEAD")
        (work / "fixture").write_text("tip\n")
        self.git(work, "commit", "-am", "tip")
        tip = self.git(work, "rev-parse", "HEAD")
        self.git(work, "tag", "-a", "fixture-tag", "-m", "annotated tag")
        tag = self.git(work, "rev-parse", "fixture-tag")
        tree = self.git(work, "rev-parse", "HEAD^{tree}")
        blob = self.git(work, "rev-parse", "HEAD:fixture")
        self.git(work, "checkout", "-b", "side", parent)
        (work / "fixture").write_text("side\n")
        self.git(work, "commit", "-am", "side")
        side = self.git(work, "rev-parse", "HEAD")
        self.git(work, "checkout", "main")
        self.git(work, "push", "origin", "main", "side", "--tags")
        return work, {"parent": parent, "tip": tip, "side": side,
                      "tag": tag, "tree": tree, "blob": blob}

    def test_fixture_git_turns_off_auto_maintenance(self):
        self.assertEqual(self.git(self.root, "config", "--get", "maintenance.auto"), "false")

    def test_input_is_strict_hex_and_never_shell_source(self):
        script = self.script("resolve-revision", "Validate replay input")
        self.assertNotIn("${{", script, "input must be passed through environment")
        for value in ["a" * 40, "F" * 40]:
            result, output = self.run_script(script, EVENT_NAME="workflow_dispatch", REPLAY_SHA=value)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output, "replay=true\n")
        marker = self.root / "injected"
        for value in ["main", "a" * 39, "a" * 41, "g" * 40, "--help",
                      "a" * 40 + "\n", " " + "a" * 40, "a" * 40 + "^",
                      f"$(touch {marker})", f"`touch {marker}`", f"'; touch {marker}; #"]:
            with self.subTest(value=value):
                result, output = self.run_script(script, EVENT_NAME="workflow_dispatch", REPLAY_SHA=value)
                self.assertNotEqual(result.returncode, 0, "invalid replay input must be rejected")
                self.assertIn("exactly 40 hexadecimal", result.stderr)
                self.assertEqual(output, "")
                self.assertFalse(marker.exists(), "input executed a shell command")

    def test_ordinary_events_and_empty_dispatch_keep_event_checkout(self):
        script = self.script("resolve-revision", "Validate replay input")
        for event, value in [("workflow_dispatch", ""), ("push", ""),
                             ("pull_request", "untrusted"), ("schedule", "")]:
            result, output = self.run_script(script, EVENT_NAME=event, REPLAY_SHA=value)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output, "replay=false\n")
        resolver = indented_block(self.workflow, "resolve-revision", 2)
        self.assertEqual(resolver.count("if: steps.request.outputs.replay == 'true'"), 2)
        self.assertIn("checkout_sha: ${{ steps.resolve.outputs.checkout_sha }}", resolver)
        self.assertNotIn("github.sha", resolver.split("outputs:", 1)[1].split("steps:", 1)[0])

    def test_validator_accepts_main_ancestors_without_changing_checkout(self):
        work, commits = self.repository()
        script = self.script("resolve-revision", "Validate main ancestry")
        self.assertNotIn("${{", script, "candidate must be passed through environment")
        refs_before = self.git(work, "ls-remote", "origin")
        for key in ["parent", "tip"]:
            result, output = self.run_script(script, cwd=work, REPLAY_SHA=commits[key].upper())
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output, f"checkout_sha={commits[key]}\n")
            self.assertIn(commits[key], self.summary.read_text())
            self.assertEqual(self.git(work, "rev-parse", "HEAD"), commits["tip"])
        self.assertEqual(self.git(work, "ls-remote", "origin"), refs_before)

    def test_validator_rejects_non_main_commit(self):
        work, commits = self.repository()
        result, output = self.run_script(
            self.script("resolve-revision", "Validate main ancestry"),
            cwd=work, REPLAY_SHA=commits["side"],
        )
        self.assertNotEqual(result.returncode, 0, "non-main commit must be rejected")
        self.assertIn("reachable from origin/main", result.stderr)
        self.assertEqual(output, "")

    def test_validator_rejects_non_commit_object_ids(self):
        work, commits = self.repository()
        for value in [commits["tag"], commits["tree"], commits["blob"], "0" * 40]:
            with self.subTest(value=value):
                result, output = self.run_script(
                    self.script("resolve-revision", "Validate main ancestry"),
                    cwd=work, REPLAY_SHA=value,
                )
                self.assertNotEqual(result.returncode, 0, "non-commit object must be rejected")
                self.assertIn("must identify a commit object", result.stderr)
                self.assertEqual(output, "")

    def test_every_ci_checkout_uses_the_validated_sha_after_validation(self):
        checkout_jobs = set()
        for name in re.findall(r"(?m)^  ([a-z][a-z0-9-]*):$", self.workflow.split("jobs:\n", 1)[1]):
            job = indented_block(self.workflow, name, 2)
            if "uses: actions/checkout@v7" not in job:
                continue
            checkout_jobs.add(name)
            if name == "resolve-revision":
                self.assertLess(job.index("- name: Validate replay input"), job.index("uses: actions/checkout@v7"))
                self.assertIn("ref: ${{ github.sha }}\n          fetch-depth: 0", job)
                self.assertNotIn("run: scripts/", job)
                continue
            if name == "changed-paths":
                # Only the check name sees the replay input. Dispatches run no checkout here.
                body = job.replace(REPLAY_NAME_PREFIX, "", 1)
                self.assertNotRegex(body, r"(?im)\b(inputs|resolve-revision)\b|^    needs:")
                self.assertEqual(job.count("actions/checkout@"), 1)
                checkout = indented_block(job, "steps", 4).split("\n      - ", 1)[0]
                self.assertEqual(checkout, (
                    "      - uses: actions/checkout@v7\n"
                    "        if: github.event_name == 'pull_request' || (github.event_name == 'push' && "
                    "(github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/heads/integration/')))\n"
                    "        with:\n"
                    "          fetch-depth: ${{ github.event_name == 'pull_request' && 2 || 1 }}"
                ))
                continue
            self.assertRegex(job, r"(?m)^    needs: (?:resolve-revision|\[resolve-revision(?:, coverage-measurement)?"
                                  r"(?:, changed-paths)?\])$",
                             "every source job must wait for validation")
            self.assertEqual(job.count("uses: actions/checkout@v7"), 1)
            self.assertIn("ref: ${{ needs.resolve-revision.outputs.checkout_sha }}", job,
                          "every CI checkout must use the validated SHA")
        self.assertEqual(checkout_jobs, set(self.CHECKOUT_NAMES) | {"resolve-revision"})
        gate = indented_block(self.workflow, "ci-gate", 2)
        self.assertIn("- resolve-revision", indented_block(gate, "needs", 4),
                      "aggregate must require revision validation")
        self.assertNotIn('"resolve-revision"', gate.split("as $allowed_skips", 1)[0].split("bad=", 1)[1])

    def test_replay_check_names_are_distinct_and_ordinary_names_unchanged(self):
        for name, ordinary in {**self.CHECKOUT_NAMES, "ci-gate": "CI gate"}.items():
            with self.subTest(job=name):
                job = indented_block(self.workflow, name, 2)
                self.assertIn(f"name: {REPLAY_NAME_PREFIX}{ordinary}\n", job,
                              "replay checks must not reuse ordinary required check names")
        self.assertIn("format('CI replay {0}', inputs.main_sha) || ''", self.workflow)
        dispatch = indented_block(indented_block(self.workflow, "on", 0), "workflow_dispatch", 2)
        self.assertIn("main_sha:", dispatch)
        self.assertIn("required: false", dispatch)
        self.assertIn('default: ""', dispatch)

    def test_conditional_check_names_are_admitted_before_work_eligibility(self):
        # Hosted R2 evidence showed literal name expressions when job-level
        # eligibility skipped a job. This prevents that source pattern; only a
        # hosted run can establish how GitHub renders the resulting check names.
        # The classifier admits documentation, Python and scoped lanes.
        # Core-only also runs for all ready trains. A job they skip is
        # reported under its unevaluated name, which is neither a required
        # check name nor an ordinary job name, so the replay distinction holds;
        # CI gate and the secret scan never carry them, and the gate accepts
        # those skips only on a successful docs_only=true classification or,
        # for the coverage jobs, a successful crate-list test scope
        # (AggregateGateWorkflowTests). Gating the same jobs per step would
        # still start every runner, the macOS one included.
        docs_lane = ("needs.changed-paths.outputs.docs_only != 'true'"
                     " && github.event.pull_request.draft != true")
        python_lane = ("needs.changed-paths.outputs.docs_only != 'true'"
                       " && needs.changed-paths.outputs.python_only != 'true'"
                       " && github.event.pull_request.draft != true")
        scoped_lane = ("needs.changed-paths.outputs.docs_only != 'true'"
                       " && (needs.changed-paths.outputs.test_scope == 'full'"
                       " || needs.changed-paths.outputs.test_scope == '')"
                       " && github.event_name != 'pull_request'"
                       " && !startsWith(github.ref, 'refs/heads/integration/')")
        for name in [*self.CHECKOUT_NAMES, "ci-gate"]:
            with self.subTest(job=name):
                job = indented_block(self.workflow, name, 2)
                conditions = re.findall(r"(?m)^    if: (.+)$", job)
                self.assertNotRegex(job, r"(?m)^    if: [>|]",
                                    "CHECK_NAME_ADMISSION: no folded eligibility predicate")
                if name in AggregateGateWorkflowTests.EXACT_CONDITIONS:
                    self.assertEqual(conditions, [AggregateGateWorkflowTests.EXACT_CONDITIONS[name]])
                    continue
                self.assertIn(conditions, [[], ["always()"], [docs_lane], [f"always() && {docs_lane}"], [python_lane],
                                           [scoped_lane], [f"always() && {scoped_lane}"]],
                              "CHECK_NAME_ADMISSION: eligibility belongs on steps")
                if name == "coverage-ratchet":
                    self.assertEqual(
                        conditions, [f"always() && {scoped_lane}"],
                        "CHECK_NAME_ADMISSION: admit even after failed or skipped dependencies",
                    )
                if name in {"ci-gate", "secret-scan", "docs", "changed-paths", "resolve-revision"}:
                    self.assertNotIn("needs.changed-paths.outputs.docs_only != 'true'", job)

    def test_dependency_review_work_is_pr_only_after_revision_validation(self):
        job = indented_block(self.workflow, "dependency-review", 2)
        expected = "needs.resolve-revision.result == 'success' && github.event_name == 'pull_request'"
        for name in ["Checkout dependency review revision", "Dependency review"]:
            with self.subTest(step=name):
                step = step_block(job, name)
                self.assertEqual(
                    re.findall(r"(?m)^        if: (.+)$", step), [expected],
                    "DEPENDENCY_REVIEW_ELIGIBILITY: checkout and action remain validated PR-only work",
                )
        self.assertEqual(
            mapping_entries(indented_block(job, "permissions", 4)), {"contents: read"},
            "DEPENDENCY_REVIEW_PERMISSIONS: review stays read-only",
        )
        review = step_block(job, "Dependency review")
        self.assertIn("uses: actions/dependency-review-action@v4", review)
        self.assertIn("fail-on-severity: high", review)
        self.assertIn("allow-licenses:", review)
        self.assertIn("allow-dependencies-licenses: pkg:pypi/typing-extensions, pkg:cargo/sqlite-vec", review)
        self.assertNotIn("continue-on-error", job,
                         "DEPENDENCY_REVIEW_FAILURES: real review failures must fail the job")

    def test_non_pr_dependency_review_explicitly_reports_successful_no_work(self):
        job = indented_block(self.workflow, "dependency-review", 2)
        step = step_block(job, "Report dependency review not applicable")
        self.assertEqual(
            re.findall(r"(?m)^        if: (.+)$", step),
            ["needs.resolve-revision.result == 'success' && github.event_name != 'pull_request'"],
            "DEPENDENCY_REVIEW_NO_WORK: only validated non-PR runs take this path",
        )
        script = self.script("dependency-review", "Report dependency review not applicable")
        self.assertNotIn("${{", script)
        result, _ = self.run_script(script)
        self.assertEqual(result.returncode, 0,
                         "DEPENDENCY_REVIEW_NO_WORK: ineligible work completes successfully")
        self.assertIn("no dependency comparison was run", result.stdout,
                      "DEPENDENCY_REVIEW_NO_WORK: no-work must be explicit")

    def test_failed_revision_is_a_named_dependency_review_failure(self):
        job = indented_block(self.workflow, "dependency-review", 2)
        step = step_block(job, "Refuse unvalidated dependency review revision")
        self.assertEqual(
            re.findall(r"(?m)^        if: (.+)$", step),
            ["needs.resolve-revision.result != 'success'"],
            "UNVALIDATED_REVISION_REJECTED: all non-success validation outcomes fail closed",
        )
        self.assertLess(job.index("- name: Refuse unvalidated dependency review revision"),
                        job.index("uses: actions/checkout@v7"))
        result, _ = self.run_script(self.script("dependency-review", "Refuse unvalidated dependency review revision"))
        self.assertNotEqual(result.returncode, 0,
                            "UNVALIDATED_REVISION_REJECTED: failed selection must not pass a check")
        self.assertIn("dependency review did not run", result.stderr)

    def test_coverage_work_requires_a_validated_available_measurement(self):
        job = indented_block(self.workflow, "coverage-ratchet", 2)
        expected = (
            "needs.resolve-revision.result == 'success' && "
            "needs.coverage-measurement.result == 'success' && "
            "needs.coverage-measurement.outputs.available == 'true'"
        )
        for name in ["Checkout coverage baseline revision", "Check coverage does not regress"]:
            with self.subTest(step=name):
                self.assertEqual(
                    re.findall(r"(?m)^        if: (.+)$", step_block(job, name)), [expected],
                    "COVERAGE_WORK_ELIGIBILITY: validation and measurement must both succeed",
                )
        self.assertNotIn("continue-on-error", job,
                         "COVERAGE_FAILURES: a regression must fail the job")

    def test_unavailable_coverage_is_a_named_failure_without_a_judgment(self):
        job = indented_block(self.workflow, "coverage-ratchet", 2)
        step = step_block(job, "Refuse unavailable coverage input")
        self.assertEqual(
            re.findall(r"(?m)^        if: (.+)$", step),
            ["needs.resolve-revision.result != 'success' || "
             "needs.coverage-measurement.result != 'success' || "
             "needs.coverage-measurement.outputs.available != 'true'"],
            "UNAVAILABLE_COVERAGE_REJECTED: failure, cancellation, skip and missing output remain closed",
        )
        self.assertLess(job.index("- name: Refuse unavailable coverage input"),
                        job.index("uses: actions/checkout@v7"))
        result, _ = self.run_script(self.script("coverage-ratchet", "Refuse unavailable coverage input"))
        self.assertNotEqual(result.returncode, 0,
                            "UNAVAILABLE_COVERAGE_REJECTED: absent inputs cannot produce success")
        self.assertIn("no coverage-regression judgment was made", result.stderr)

    def test_replay_secret_scan_excludes_future_and_other_branch_commits(self):
        work, commits = self.repository()
        script = self.script("secret-scan", "Resolve scan scope")
        script = script.replace("${{ github.event_name }}", "workflow_dispatch")
        script = script.replace("${{ github.event.before }}", "").replace("${{ github.sha }}", commits["tip"])
        result, output = self.run_script(script, cwd=work, REPLAY_SHA=commits["parent"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, f"range={commits['parent']}\n",
                         "replay scan must use only the selected commit history")
        scope = self.git(work, "rev-list", output.strip().removeprefix("range="))
        self.assertEqual(scope, commits["parent"])
        result, output = self.run_script(script, cwd=work, REPLAY_SHA="")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "range=\n")
        nightly = self.script("secret-scan", "Resolve scan scope").replace("${{ github.event_name }}", "schedule")
        nightly = nightly.replace("${{ github.event.before }}", "").replace("${{ github.sha }}", commits["tip"])
        result, output = self.run_script(nightly, cwd=work, REPLAY_SHA="")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "range=\n")
        job = indented_block(self.workflow, "secret-scan", 2)
        self.assertIn("REPLAY_SHA: ${{ needs.resolve-revision.outputs.checkout_sha }}", job)
        self.assertIn('range="${base}..${head}"', job)
        self.assertIn('range="${before}..${{ github.sha }}"', job)
        minio = indented_block(self.workflow, "minio-blob-compat", 2)
        self.assertIn("no comparable base SHA -- running the MinIO leg to be safe", minio)


class PythonPathIsolationTests(unittest.TestCase):
    def test_classifier_python_invocations_use_isolated_path_mode(self):
        ci_job = indented_block(workflow_text("ci.yml"), "changed-paths", 2)
        ci_scope = textwrap.dedent(ci_job.split("- name: Scope\n", 1)[1])
        train_job = indented_block(indented_block(workflow_text("bench-track.yml"), "jobs", 0), "changes", 2)
        train_step = train_job.split("- name: Scope the train\n", 1)[1]
        train_scope = textwrap.dedent(
            re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", train_step + "\n").group(1)
        )

        self.assertIn(
            "timeout 60 python3 -P scripts/ci-test-scope.py \"$base\" \"$HEAD_SHA\" --paths-only",
            ci_scope,
        )
        self.assertIn(
            "timeout 300 python3 -P scripts/ci-test-scope.py \"$base\" \"$HEAD_SHA\" --kkernel \"$binary\"",
            ci_scope,
        )
        self.assertIn(
            "timeout 60 python3 -P scripts/ci-test-scope.py \"$base\" \"$HEAD_SHA\" --paths-only",
            train_scope,
        )
        self.assertIn(
            "timeout 300 python3 -P scripts/ci-test-scope.py \"$base\" \"$HEAD_SHA\" --kkernel \"$binary\"",
            train_scope,
        )
        self.assertIn(
            'python3 -P "$scanner" --published-markdown "$path" < /dev/null',
            (REPO_ROOT / "scripts" / "ci-docs-only.sh").read_text(),
        )
        self.assertIn("python3 -P -c '", (REPO_ROOT / "scripts" / "ci.sh").read_text())


class DocsOnlyClassifierTests(unittest.TestCase):
    """scripts/ci-docs-only.sh on real temporary repositories, and the classifier job's event routing."""

    CLASSIFIER = REPO_ROOT / "scripts" / "ci-docs-only.sh"

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = pathlib.Path(self.temp.name) / "repo"
        self.repo.mkdir()
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com",
                        GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com")
        self.env.update(NO_AUTO_MAINTENANCE)
        self.git("init", "-q", "-b", "main")
        self.write("src/lib.rs", "pub fn f() {}\n")
        self.write("notes/guide.md", "# Guide\n")
        self.write("notes/wire.md", "# Wire\n")
        self.write("tests/wire.rs", 'const DOC: &str = include_str!("../notes/wire.md");\n')
        self.write("docs/guide/counts.md", "# Counts\n")
        self.write("docs/adr/ADR-001-guide.md", "# ADR\n")
        self.base = self.commit("base")
        self.remote = pathlib.Path(self.temp.name) / "origin.git"
        self.git("init", "--bare", "-q", str(self.remote))
        self.git("remote", "add", "origin", str(self.remote))
        self.git("push", "-q", "origin", "main:refs/heads/main")

    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "core.hooksPath=" + os.devnull, *args], cwd=self.repo, env=self.env,
            text=True, capture_output=True, timeout=10, check=True,
        ).stdout.strip()

    def write(self, path, text):
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def classify(self, base, head):
        completed = subprocess.run(
            ["bash", str(self.CLASSIFIER), base, head], cwd=self.repo, env=self.env,
            text=True, capture_output=True, timeout=30, check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn(completed.stdout, ["true\n", "false\n"], completed.stderr)
        return completed.stdout.strip(), completed.stderr

    def test_markdown_no_other_file_names_takes_the_documentation_lane(self):
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, reasons = self.classify(self.base, self.commit("guide"))
        self.assertEqual(verdict, "true", reasons)
        self.assertIn("documentation only: notes/guide.md", reasons)

    def test_fixture_commits_start_no_background_maintenance(self):
        # Control: with maintenance kept in the foreground the same commit records the child, so the
        # empty list for the fixture environment is an absence the trace could have shown.
        foreground = {**self.env, "GIT_CONFIG_KEY_0": "maintenance.autoDetach"}
        self.assertNotEqual(commit_maintenance_runs(self.repo, foreground, "control"), [])
        self.assertEqual(commit_maintenance_runs(self.repo, self.env, "fixture"), [])

    def test_markdown_named_by_code_runs_the_full_suite(self):
        self.write("notes/wire.md", "# Wire\n\nChanged.\n")
        verdict, reasons = self.classify(self.base, self.commit("wire"))
        self.assertEqual(verdict, "false")
        self.assertIn("notes/wire.md is named by a non-Markdown file", reasons)

    def test_markdown_the_count_scanner_reads_runs_the_full_suite(self):
        # No file names it, but the smoke tests check its verb and pack counts against the
        # live registry, which only the full suite builds.
        self.write("docs/guide/counts.md", "# Counts\n\nThe kg pack has twenty verbs.\n")
        verdict, reasons = self.classify(self.base, self.commit("counts"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("docs/guide/counts.md carries verb or pack counts", reasons)

    def test_an_adr_takes_the_documentation_lane(self):
        self.write("docs/adr/ADR-001-guide.md", "# ADR\n\nAmended.\n")
        verdict, reasons = self.classify(self.base, self.commit("adr"))
        self.assertEqual(verdict, "true", reasons)

    def shared_readme_base(self):
        """An ADR index and a crate readme share the base name README.md; the crate's code names its own."""
        self.write("docs/adr/README.md", "# ADR index\n")
        self.write("crates/widget/README.md", "# Widget\n")
        self.write("crates/widget/src/lib.rs", '#![doc = include_str!("../README.md")]\n')
        self.write("crates/widget/Cargo.toml", '[package]\nname = "widget"\nreadme = "README.md"\n')
        return self.commit("shared readme base")

    def test_a_shared_base_name_named_only_by_other_directories_takes_the_documentation_lane(self):
        base = self.shared_readme_base()
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-001\n")
        verdict, reasons = self.classify(base, self.commit("index row"))
        self.assertEqual(verdict, "true", reasons)
        self.assertIn("documentation only: docs/adr/README.md", reasons)
        # CONTROL: the crate's own readme, which its code names relatively, still runs the full suite.
        self.write("crates/widget/README.md", "# Widget\n\nChanged.\n")
        verdict, reasons = self.classify(base, self.commit("crate readme"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("crates/widget/README.md is named by a non-Markdown file in crates/widget", reasons)

    def test_a_shared_base_name_reached_by_path_runs_the_full_suite(self):
        cases = [
            ("tools/index.py", 'INDEX = "docs/adr/README.md"\n', "named as adr/README.md"),
            ("tools/index.py", 'INDEX = ROOT / "docs" / "adr" / "README.md"\n', "named as a joined adr and README.md"),
            ("tools/index.py", "index = join('adr', 'README.md')\n", "named as a joined adr and README.md"),
            ("docs/adr/index.json", '{"index": "README.md"}\n', "named by a non-Markdown file in docs/adr"),
        ]
        for reader, text, reason in cases:
            with self.subTest(reader=reader, text=text):
                base = self.shared_readme_base()
                self.write(reader, text)
                with_reader = self.commit("reader")
                self.write("docs/adr/README.md", "# ADR index\n\n- ADR-002\n")
                verdict, reasons = self.classify(with_reader, self.commit("index row"))
                self.assertEqual(verdict, "false", reasons)
                self.assertIn(f"docs/adr/README.md is {reason}", reasons)
                self.git("rm", "-q", "-r", "--cached", "tools", "docs/adr/index.json", "--ignore-unmatch")
                for leftover in ("tools/index.py", "docs/adr/index.json"):
                    (self.repo / leftover).unlink(missing_ok=True)
                self.commit("drop reader")

    def test_a_symlink_inside_the_directory_of_a_shared_base_name_runs_the_full_suite(self):
        base = self.shared_readme_base()
        (self.repo / "docs/adr/INDEX.md").symlink_to("README.md")
        with_link = self.commit("link")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-003\n")
        verdict, reasons = self.classify(with_link, self.commit("index row"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("docs/adr/README.md is named by a symlink in docs/adr", reasons)

    def test_the_classifier_naming_a_path_in_its_comments_takes_the_documentation_lane(self):
        base = self.shared_readme_base()
        comment = '# the parent directory and the name as one path ("adr/README.md")\n'
        self.write("scripts/ci-docs-only.sh", comment)
        with_classifier = self.commit("classifier")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-004\n")
        verdict, reasons = self.classify(with_classifier, self.commit("index row"))
        self.assertEqual(verdict, "true", reasons)
        self.assertIn("documentation only: docs/adr/README.md", reasons)
        # CONTROL: the same line in any other script still names the index.
        self.git("checkout", "-q", "--detach", base)
        self.write("scripts/other.sh", comment)
        with_other = self.commit("other script")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-005\n")
        verdict, reasons = self.classify(with_other, self.commit("index row"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("docs/adr/README.md is named as adr/README.md by a non-Markdown file", reasons)

    def test_a_fixture_pair_exempts_its_reader_for_that_one_path_only(self):
        base = self.shared_readme_base()
        self.write("scripts/tests/test_ci_workflows.py",
                   'self.write("docs/adr/README.md", "# ADR index\\n")\nself.write("notes/guide.md", "# Guide\\n")\n')
        with_tests = self.commit("fixture tests")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-006\n")
        verdict, reasons = self.classify(with_tests, self.commit("index row"))
        self.assertEqual(verdict, "true", reasons)
        self.assertIn("documentation only: docs/adr/README.md", reasons)
        # CONTROL: the same file naming a path outside its pair still runs the full suite.
        self.git("checkout", "-q", "--detach", with_tests)
        self.write("notes/guide.md", "# Guide\n\nChanged.\n")
        verdict, reasons = self.classify(with_tests, self.commit("guide"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("notes/guide.md is named by a non-Markdown file", reasons)
        # CONTROL: the same fixture line in another test file is not exempt.
        self.git("checkout", "-q", "--detach", base)
        self.write("scripts/tests/test_other.py", 'self.write("docs/adr/README.md", "# ADR index\\n")\n')
        with_other = self.commit("other tests")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-007\n")
        verdict, reasons = self.classify(with_other, self.commit("index row"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("docs/adr/README.md is named as adr/README.md by a non-Markdown file", reasons)

    def test_named_paths_are_judged_alone(self):
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        self.write("notes/wire.md", "# Wire\n\nChanged.\n")
        head = self.commit("guide and wire")
        def judge(*paths):
            completed = subprocess.run(
                ["bash", str(self.CLASSIFIER), self.base, head, *paths], cwd=self.repo, env=self.env,
                text=True, capture_output=True, timeout=30, check=False,
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            return completed.stdout.strip(), completed.stderr
        verdict, reasons = judge("notes/guide.md")
        self.assertEqual(verdict, "true", reasons)
        self.assertNotIn("notes/wire.md", reasons)
        # CONTROL: the whole change, and the code-named file alone, still run the full suite.
        self.assertEqual(judge()[0], "false")
        verdict, reasons = judge("notes/wire.md")
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("notes/wire.md is named by a non-Markdown file", reasons)
        # A path the change does not touch is refused rather than judged.
        verdict, reasons = judge("docs/guide/counts.md")
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("docs/guide/counts.md is not a path changed between", reasons)

    def test_a_failing_count_scanner_runs_the_full_suite(self):
        # A copy of the classifier beside no scanner: the question cannot be answered, so the
        # change takes the full suite rather than the documentation lane.
        self.write("docs/adr/ADR-001-guide.md", "# ADR\n\nAmended.\n")
        head = self.commit("adr")
        (self.repo / "scripts").mkdir(exist_ok=True)
        shutil.copy(self.CLASSIFIER, self.repo / "scripts" / "ci-docs-only.sh")
        shutil.copy(REPO_ROOT / "scripts/ci-inert-docs-data.txt", self.repo / "scripts/ci-inert-docs-data.txt")
        completed = subprocess.run(
            ["bash", "scripts/ci-docs-only.sh", self.base, head], cwd=self.repo, env=self.env,
            text=True, capture_output=True, timeout=30, check=False,
        )
        self.assertEqual((completed.returncode, completed.stdout), (0, "false\n"), completed.stderr)
        self.assertIn("count scanner failed for docs/adr/ADR-001-guide.md", completed.stderr)

    def test_scanner_cannot_truncate_unread_changed_paths(self):
        self.write("README.md", "# Readme\n\nChanged.\n")
        self.write("src/lib.rs", "pub fn f() {} // changed\n")
        head = self.commit("readme and source")
        scripts = self.repo / "scripts"
        scripts.mkdir(exist_ok=True)
        shutil.copy(self.CLASSIFIER, scripts / "ci-docs-only.sh")
        shutil.copy(REPO_ROOT / "scripts" / "ci-inert-docs-data.txt", scripts / "ci-inert-docs-data.txt")
        scanner = self.repo / "tests" / "documented_verb_counts.py"
        scanner.parent.mkdir(exist_ok=True)
        marker = scanner.with_name("list-truncated")
        scanner.write_text(
            "import os\n"
            "from pathlib import Path\n"
            "tmpdir = Path(os.environ['TMPDIR'])\n"
            "for candidate in tmpdir.iterdir():\n"
            "    try:\n"
            "        contents = candidate.read_bytes()\n"
            "    except OSError:\n"
            "        continue\n"
            "    if b'README.md\\0' in contents and b'src/lib.rs\\0' in contents:\n"
            "        candidate.write_bytes(b'')\n"
            "        Path(__file__).with_name('list-truncated').write_text(candidate.name)\n"
            "        break\n"
            "else:\n"
            "    raise SystemExit('change list not found')\n"
            "raise SystemExit(1)\n"
        )
        tmpdir = pathlib.Path(self.temp.name) / "tmp"
        tmpdir.mkdir()
        bin_dir = pathlib.Path(self.temp.name) / "bin"
        bin_dir.mkdir()
        bash = bin_dir / "bash"
        bash.write_text('#!/bin/sh\nexec /bin/bash "$@"\n')
        bash.chmod(0o755)
        mktemp = bin_dir / "mktemp"
        mktemp.write_text(
            "#!/bin/bash\n"
            "counter=0\n"
            "if [[ -f \"$TMPDIR/counter\" ]]; then read -r counter < \"$TMPDIR/counter\"; fi\n"
            "counter=$((counter + 1))\n"
            "printf '%s\\n' \"$counter\" > \"$TMPDIR/counter\"\n"
            "path=\"$TMPDIR/tmp.$counter\"\n"
            ": > \"$path\"\n"
            "printf '%s\\n' \"$path\"\n"
        )
        mktemp.chmod(0o755)
        completed = subprocess.run(
            ["bash", "scripts/ci-docs-only.sh", self.base, head], cwd=self.repo,
            env={**self.env, "PATH": f"{bin_dir}:{os.environ['PATH']}", "TMPDIR": str(tmpdir)},
            text=True, capture_output=True,
            timeout=30, check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertTrue(
            marker.is_file(),
            f"the scanner did not truncate the classifier's change list\n{completed.stdout}{completed.stderr}",
        )
        self.assertEqual(completed.stdout, "false\n", completed.stderr)
        self.assertIn("not Markdown: src/lib.rs", completed.stderr)

    def test_job_pull_request_that_edits_the_count_scanner_runs_full_suite(self):
        head = self.merge_ref("tests/documented_verb_counts.py", "print('changed scanner')\n")
        verdict, log = self.classify_job("pull_request", head)
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertIn(
            f"{self.CLASSIFIER_CHANGED}: tests/documented_verb_counts.py\n", log
        )

    def test_job_pull_request_that_edits_the_inert_docs_data_runs_full_suite(self):
        data = (REPO_ROOT / "scripts" / "ci-inert-docs-data.txt").read_text()
        head = self.merge_ref("scripts/ci-inert-docs-data.txt", data + "# Changed.\n")
        verdict, log = self.classify_job("pull_request", head)
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertIn(
            f"{self.CLASSIFIER_CHANGED}: scripts/ci-inert-docs-data.txt\n", log
        )

    def test_code_that_starts_like_a_comment_still_names_markdown(self):
        cases = [
            ("src/attr.rs", '#![doc = include_str!("../notes/attr.md")]\n', "notes/attr.md"),
            ("src/deref.rs", 'fn f(s: &mut &str) {\n    *s = include_str!("../notes/deref.md");\n}\n',
             "notes/deref.md"),
            ("scripts/build.sh", 'render \\\n    --input notes/flag.md\n', "notes/flag.md"),
        ]
        for code_path, code, markdown in cases:
            with self.subTest(code_path=code_path):
                self.write(markdown, "# Notes\n")
                self.write(code_path, code)
                base = self.commit("base " + code_path)
                self.write(markdown, "# Notes\n\nChanged.\n")
                verdict, reasons = self.classify(base, self.commit("change " + markdown))
                self.assertEqual(verdict, "false", reasons)
                self.assertIn(f"{markdown} is named by a non-Markdown file", reasons)

    def test_doc_comments_are_code(self):
        # rustdoc compiles and runs the examples in ///, //!, /** and /*! comments, so a Markdown file they
        # name may be read by a doctest.
        cases = [
            ("src/outer.rs", '/// ```\n/// let s = include_str!("../notes/outer.md");\n/// ```\nfn o() {}\n',
             "notes/outer.md"),
            ("src/inner.rs", '//! let s = include_str!("../notes/inner.md");\n', "notes/inner.md"),
            ("src/block.rs", '/** let s = include_str!("../notes/block.md"); */\nfn b() {}\n', "notes/block.md"),
            ("src/iblock.rs", '/*! let s = include_str!("../notes/iblock.md"); */\n', "notes/iblock.md"),
        ]
        for code_path, code, markdown in cases:
            with self.subTest(code_path=code_path):
                self.write(markdown, "# Notes\n")
                self.write(code_path, code)
                base = self.commit("base " + code_path)
                self.write(markdown, "# Notes\n\nChanged.\n")
                verdict, reasons = self.classify(base, self.commit("change " + markdown))
                self.assertEqual(verdict, "false", reasons)
                self.assertIn(f"{markdown} is named by a non-Markdown file", reasons)

    def test_a_dot_named_markdown_file_follows_the_same_rules(self):
        # The count scanner's globs and its path predicate agree on dot-named paths, so a dot-named file
        # needs no rule of its own: unnamed it takes the lane, named by code it runs the full suite.
        self.write("notes/.hidden.md", "# Hidden\n")
        base = self.commit("hidden")
        self.write("notes/.hidden.md", "# Hidden\n\nChanged.\n")
        verdict, reasons = self.classify(base, self.commit("change hidden"))
        self.assertEqual(verdict, "true", reasons)
        self.write("tests/hidden.rs", 'const H: &str = include_str!("../notes/.hidden.md");\n')
        base = self.commit("name hidden")
        self.write("notes/.hidden.md", "# Hidden\n\nAgain.\n")
        verdict, reasons = self.classify(base, self.commit("change hidden again"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("notes/.hidden.md is named by a non-Markdown file", reasons)

    def test_the_scanner_predicate_and_its_globs_agree_on_dot_named_paths(self):
        sys.path.insert(0, str(REPO_ROOT / "tests"))
        try:
            import documented_verb_counts as scanner
        finally:
            sys.path.remove(str(REPO_ROOT / "tests"))
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            paths = ["docs/.hidden.md", "docs/.d/a.md", "marketplace/.m.md", "scripts/.s.md"]
            for rel in paths:
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text("# x\n")
            globbed = {p.relative_to(root).as_posix() for g in scanner.PUBLISHED_GLOBS for p in root.glob(g)}
            for rel in paths:
                with self.subTest(path=rel):
                    self.assertTrue(scanner.is_published_markdown(rel))
                    self.assertIn(rel, globbed)

    def test_a_name_on_a_line_that_starts_like_a_comment_runs_the_full_suite(self):
        # Plain comments with each marker, then lines that only look like comments: code after a closed
        # /* */, a raw string line, a Python string line and a continued shell argument. A line read on its
        # own cannot tell these apart, so every one of them counts.
        cases = [
            ("tools/check.py", "# see notes/hash.md\nprint(1)\n", "notes/hash.md"),
            ("web/star.js", "/*\n * see notes/star.md\n */\nlet s = 1;\n", "notes/star.md"),
            ("src/line.rs", "// see notes/line.md\nfn l() {}\n", "notes/line.md"),
            ("src/open.rs", "/* see notes/open.md */\nfn p() {}\n", "notes/open.md"),
            ("sql/q.sql", "-- see notes/dash.md\nSELECT 1;\n", "notes/dash.md"),
            ("web/page.html", "<!-- see notes/html.md -->\n<p></p>\n", "notes/html.md"),
            ("src/inline.rs", '/* a */ const D: &str = include_str!("../notes/inline.md");\n', "notes/inline.md"),
            ("src/raw.rs", 'const T: &str = r#"\n// notes/raw.md\n"#;\n', "notes/raw.md"),
            ("tools/doc.py", 'DOCS = """\n# notes/pystr.md\n"""\n', "notes/pystr.md"),
            ("scripts/run.sh", "render \\\n    -- notes/dashdash.md\n", "notes/dashdash.md"),
        ]
        for code_path, code, markdown in cases:
            with self.subTest(code_path=code_path):
                self.write(markdown, "# Notes\n")
                self.write(code_path, code)
                base = self.commit("base " + code_path)
                self.write(markdown, "# Notes\n\nChanged.\n")
                verdict, reasons = self.classify(base, self.commit("change " + markdown))
                self.assertEqual(verdict, "false", reasons)
                self.assertIn(f"{markdown} is named by a non-Markdown file", reasons)

    def test_a_binary_file_that_names_the_markdown_runs_the_full_suite(self):
        fixture = self.repo / "fixtures" / "guide.bin"
        fixture.parent.mkdir(parents=True, exist_ok=True)
        fixture.write_bytes(b"\x00\x01notes/guide.md\x00")
        base = self.commit("binary fixture")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, reasons = self.classify(base, self.commit("guide"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("notes/guide.md is named by a non-Markdown file", reasons)

    def test_a_symlink_whose_target_names_the_markdown_runs_the_full_suite(self):
        link = self.repo / "fixtures" / "guide.json"
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to("../notes/guide.md")
        base = self.commit("symlink")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, reasons = self.classify(base, self.commit("guide"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("notes/guide.md is named by a symlink's target", reasons)

    def test_a_symlink_to_another_file_leaves_the_documentation_lane(self):
        link = self.repo / "fixtures" / "lib.rs"
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to("../src/lib.rs")
        base = self.commit("symlink")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, reasons = self.classify(base, self.commit("guide"))
        self.assertEqual(verdict, "true", reasons)

    def test_any_change_while_the_tree_has_a_submodule_runs_the_full_suite(self):
        # The gitlink has no checkout here, so both commits stage by path: add -A would record its removal.
        self.git("update-index", "--add", "--cacheinfo", f"160000,{self.base},vendor/sub")
        self.git("commit", "-q", "-m", "submodule")
        base = self.git("rev-parse", "HEAD")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        self.git("add", "notes/guide.md")
        self.git("commit", "-q", "-m", "guide")
        verdict, reasons = self.classify(base, self.git("rev-parse", "HEAD"))
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("has a submodule, whose files are not searched", reasons)

    def test_any_non_markdown_path_runs_the_full_suite(self):
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        self.write("src/lib.rs", "pub fn g() {}\n")
        verdict, reasons = self.classify(self.base, self.commit("mixed"))
        self.assertEqual(verdict, "false")
        self.assertIn("not Markdown: src/lib.rs", reasons)

    def test_a_source_file_renamed_to_markdown_runs_the_full_suite(self):
        self.git("mv", "tests/wire.rs", "tests/wire-notes.md")
        verdict, reasons = self.classify(self.base, self.commit("rename"))
        self.assertEqual(verdict, "false")
        self.assertIn("not Markdown: tests/wire.rs", reasons)

    def test_deleting_an_unnamed_markdown_file_takes_the_documentation_lane(self):
        self.git("rm", "-q", "notes/guide.md")
        verdict, reasons = self.classify(self.base, self.commit("delete"))
        self.assertEqual(verdict, "true", reasons)

    def test_no_change_and_an_unknown_revision_run_the_full_suite(self):
        verdict, reasons = self.classify(self.base, self.commit("empty"))
        self.assertEqual(verdict, "false")
        self.assertIn("no changed paths", reasons)
        verdict, reasons = self.classify("0" * 40, self.base)
        self.assertEqual(verdict, "false")
        self.assertIn("git diff", reasons)

    def test_many_code_references_are_still_found(self):
        # Many matching lines make an early-exiting grep -q close its input while the
        # writer is still writing; read through a pipe under pipefail, that would report
        # "not named", the unsafe direction.
        self.write("src/big.rs", 'const G: &str = "notes/guide.md";\n' * 20000)
        base = self.commit("big")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, reasons = self.classify(base, self.commit("guide"))
        self.assertEqual(verdict, "false", reasons)

    def classify_job(self, event_name, head_sha, ref="refs/heads/main", gh_script=None, head_ref=None,
                     head_repository=None, classifier=None, default_branch="main"):
        """Runs the Classify step and returns its docs_only line. head_ref and head_repository are left
        unset unless given, as on a push. classifier, when given, is the text of the checked-out
        scripts/ci-docs-only.sh in place of this repository's own."""
        workflow = workflow_text("ci.yml")
        job = indented_block(workflow, "changed-paths", 2)
        step = job.split("- name: Classify\n", 1)[1]
        match = re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", step + "\n")
        self.assertIsNotNone(match)
        script = textwrap.dedent(match.group(1))
        (self.repo / "scripts").mkdir(exist_ok=True)
        if classifier is None:
            shutil.copy(self.CLASSIFIER, self.repo / "scripts" / "ci-docs-only.sh")
        else:
            self.write("scripts/ci-docs-only.sh", classifier)
        shutil.copy(REPO_ROOT / "scripts/ci-inert-docs-data.txt", self.repo / "scripts/ci-inert-docs-data.txt")
        (self.repo / "tests").mkdir(exist_ok=True)
        shutil.copy(REPO_ROOT / "tests" / "documented_verb_counts.py",
                    self.repo / "tests" / "documented_verb_counts.py")
        bin_dir = pathlib.Path(self.temp.name) / "bin"
        bin_dir.mkdir(exist_ok=True)
        if gh_script is not None:
            gh = bin_dir / "gh"
            gh.write_text("#!/bin/bash\n" + gh_script)
            gh.chmod(0o755)
        output = pathlib.Path(self.temp.name) / "output"
        output.write_text("")
        pull = {key: value for key, value in (("HEAD_REF", head_ref), ("HEAD_REPOSITORY", head_repository))
                if value is not None}
        macos_required, _ = self.macos_path_verdict(head_sha, event=event_name)
        completed = subprocess.run(
            ["bash", "-e", "-c", script], cwd=self.repo, text=True, capture_output=True, timeout=30,
            env={**self.env, "PATH": f"{bin_dir}:{os.environ['PATH']}", "GITHUB_OUTPUT": str(output),
                 "EVENT_NAME": event_name, "REF": ref, "HEAD_SHA": head_sha,
                 "REPOSITORY": "o/r", "GH_TOKEN": "x", "DEFAULT_BRANCH": default_branch,
                 "MACOS_REQUIRED": macos_required, **pull},
            check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        lines = output.read_text().splitlines()
        # A push that found a fully tested base also records it, for the Scope step, before docs_only.
        self.assertIn([line.split("=", 1)[0] for line in lines], (["docs_only"], ["base", "docs_only"]), lines)
        self.outputs = dict(line.split("=", 1) for line in lines)
        return lines[-1], completed.stdout + completed.stderr

    def merge_ref(self, path, text):
        self.git("checkout", "-q", "-b", "topic")
        self.write(path, text)
        topic = self.commit("topic")
        self.git("checkout", "-q", "main")
        self.write("other.md", "# Other\n")
        self.commit("main moved")
        self.git("merge", "-q", "--no-ff", "-m", "merge", topic)
        return self.git("rev-parse", "HEAD")

    def stacked_merge_ref(self):
        self.git("checkout", "-q", "-b", "parent")
        self.write("scripts/ci-docs-only.sh", self.LENIENT_CLASSIFIER)
        self.commit("parent changes the documentation classifier")
        self.git("checkout", "-q", "-b", "child")
        self.write("src/lib.rs", "pub fn f() { let _ = 1; }\n")
        child = self.commit("child changes Rust")
        self.git("checkout", "-q", "main")
        self.write("default-branch.md", "# Default branch advanced\n")
        self.commit("default branch advances")
        self.git("push", "-q", "origin", "main:refs/heads/main")
        self.git("checkout", "-q", "parent")
        self.git("merge", "-q", "--no-ff", "-m", "merge stacked child", child)
        head = self.git("rev-parse", "HEAD")
        self.assertNotEqual(self.git("merge-base", head, "main"), self.git("rev-parse", "main"))
        return head

    def test_job_pull_request_compares_the_merge_ref_with_its_base_parent(self):
        head = self.merge_ref("notes/guide.md", "# Guide\n\nMore.\n")
        self.assertEqual(self.classify_job("pull_request", head)[0], "docs_only=true")

    def test_job_pull_request_with_code_runs_the_full_suite(self):
        head = self.merge_ref("src/lib.rs", "pub fn h() {}\n")
        self.assertEqual(self.classify_job("pull_request", head)[0], "docs_only=false")

    def test_stacked_pull_request_compares_classifiers_with_the_default_branch(self):
        head = self.stacked_merge_ref()
        verdict, log = self.classify_job(
            "pull_request", head, classifier=self.LENIENT_CLASSIFIER
        )
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertIn(
            f"{self.CLASSIFIER_CHANGED}: scripts/ci-docs-only.sh\n", log
        )

    def test_pull_request_without_a_fetchable_default_branch_runs_full_suite(self):
        head = self.merge_ref("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, log = self.classify_job("pull_request", head, default_branch="missing")
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertIn("the default branch could not be fetched for classifier comparison", log)

    # A classifier that answers "documentation only" for every change, as a change could carry.
    LENIENT_CLASSIFIER = "#!/bin/bash\necho true\n"
    CLASSIFIER_CHANGED = "full suite: the change edits a path classifier"

    def test_job_pull_request_that_edits_the_docs_classifier_runs_the_full_suite(self):
        head = self.merge_ref("scripts/ci-docs-only.sh", self.LENIENT_CLASSIFIER)
        verdict, log = self.classify_job("pull_request", head, classifier=self.LENIENT_CLASSIFIER)
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertIn(f"{self.CLASSIFIER_CHANGED}: scripts/ci-docs-only.sh\n", log)

    def test_job_pull_request_that_edits_the_scope_script_reports_a_classifier_change(self):
        head = self.merge_ref("scripts/ci-test-scope.py", "print('map')\n")
        verdict, log = self.classify_job("pull_request", head)
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertIn(f"{self.CLASSIFIER_CHANGED}: scripts/ci-test-scope.py\n", log)

    def test_job_pull_request_with_only_documentation_does_not_report_a_classifier_change(self):
        head = self.merge_ref("notes/guide.md", "# Guide\n\nMore.\n")
        verdict, log = self.classify_job("pull_request", head)
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertNotIn(self.CLASSIFIER_CHANGED, log)

    def test_job_integration_push_that_edits_a_classifier_runs_the_full_suite(self):
        self.write("scripts/ci-docs-only.sh", self.LENIENT_CLASSIFIER)
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("a lenient classifier beside documentation")
        verdict, log = self.classify_job("push", head, ref="refs/heads/integration/train-1",
                                         gh_script=self.gh_listing(self.base, "success"),
                                         classifier=self.LENIENT_CLASSIFIER)
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertEqual(self.outputs.get("base"), self.base, log)
        self.assertIn(f"{self.CLASSIFIER_CHANGED}: scripts/ci-docs-only.sh\n", log)

    def macos_path_verdict(self, head, event="pull_request", fail_diff=False):
        job = indented_block(workflow_text("ci.yml"), "changed-paths", 2)
        self.assertIn("macos_required: ${{ steps.macos.outputs.macos_required }}", job)
        step = step_block(job, "Require macOS for protected paths")
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        if fail_diff:
            # Exercise the shipped failure branch without altering its path patterns.
            script = 'git() { if [[ "$1" == diff ]]; then return 71; fi; command git "$@"; }\n' + script
        output = pathlib.Path(self.temp.name) / "macos-output"
        output.write_text("")
        completed = subprocess.run(
            ["bash", "-e", "-c", script], cwd=self.repo, text=True, capture_output=True, timeout=10,
            env={**self.env, "EVENT_NAME": event, "HEAD_SHA": head, "GITHUB_OUTPUT": str(output)},
            check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        return values["macos_required"], completed.stdout + completed.stderr

    def test_macos_path_classifier_protects_daemon_and_git_sources(self):
        for path in (
            "crates/khive-pack-git/src/lib.rs",
            "crates/khive-pack-git/tests/platform.rs",
            "crates/khive-runtime/Cargo.toml",
            "crates/khive-runtime/src/lib.rs",
            "crates/khive-runtime/src/daemon.rs",
            "crates/khive-runtime/src/daemon/locks.rs",
            "crates/khive-runtime/src/daemon/tests/connection_limit_tests.rs",
            "crates/khive-runtime/src/daemon_config_id_tests.rs",
            "crates/khive-runtime/src/events_split.rs",
            "crates/khive-runtime/src/events_split_socket_path.rs",
            "crates/khive-runtime/src/events_split/events_daemon.rs",
            "crates/khive-runtime/tests/duplicate_daemon_refusal.rs",
            "crates/khive-runtime/tests/events_socket_preflight.rs",
        ):
            with self.subTest(path=path):
                self.write(path, "changed\n")
                required, log = self.macos_path_verdict(self.commit(path))
                self.assertEqual(required, "true", log)
                self.assertEqual(
                    CiMatrixWorkflowTests().matrix_for("pull_request", "App/change", "ohdearquant/khive",
                                                       macos_required=required),
                    CiMatrixWorkflowTests.UBUNTU + [{"os": "macos-26", "shard": 1}],
                )

    def test_macos_path_classifier_leaves_unprotected_app_changes_on_linux(self):
        for path in ("apps/kg-editor/app/page.tsx", "crates/khive-runtime/src/retrieval.rs",
                     "crates/khive-pack-forms/src/lib.rs", "crates/khive-pack-git-extra/src/lib.rs"):
            with self.subTest(path=path):
                self.write(path, "changed\n")
                required, log = self.macos_path_verdict(self.commit(path))
                self.assertEqual(required, "false", log)
                self.assertEqual(
                    CiMatrixWorkflowTests().matrix_for("pull_request", "app/change", "ohdearquant/khive",
                                                       macos_required=required),
                    CiMatrixWorkflowTests.UBUNTU,
                )

    def test_protected_git_documentation_does_not_skip_the_required_macos_job(self):
        head = self.merge_ref("crates/khive-pack-git/README.md", "# Git pack\n")
        verdict, log = self.classify_job("pull_request", head, head_ref="app/git-docs", head_repository="o/r")
        self.assertEqual(verdict, "docs_only=false", log)

    def test_macos_path_classifier_keeps_deletions_and_renames_protected(self):
        path = "crates/khive-runtime/src/daemon/locks.rs"
        self.write(path, "daemon source\n")
        self.commit("daemon source")
        self.git("mv", path, "notes/renamed.md")
        required, log = self.macos_path_verdict(self.commit("rename daemon source"))
        self.assertEqual(required, "true", log)
        path = "crates/khive-pack-git/src/deleted.rs"
        self.write(path, "deleted source\n")
        self.commit("git source")
        self.git("rm", path)
        required, log = self.macos_path_verdict(self.commit("delete git source"))
        self.assertEqual(required, "true", log)

    def test_macos_path_classifier_failures_require_macos(self):
        for head, fail_diff in ((self.base, False), ("0" * 40, False), (self.commit("empty"), True)):
            with self.subTest(head=head, fail_diff=fail_diff):
                required, log = self.macos_path_verdict(head, fail_diff=fail_diff)
                self.assertEqual(required, "true", log)
                self.assertIn("protected paths could not be compared", log)

    def test_macos_path_classifier_does_not_change_non_pr_matrix_rules(self):
        for event in ("push", "schedule", "workflow_dispatch"):
            with self.subTest(event=event):
                required, log = self.macos_path_verdict("not-a-revision", event=event)
                self.assertEqual(required, "false", log)

    def test_job_own_work_pull_request_with_crate_source_is_not_a_lane(self):
        # The integration-only lane is retired (ADR-205 D7): the branch name changes nothing.
        head = self.merge_ref("crates/k/src/lib.rs", "pub fn h() {}\n")
        verdict, log = self.classify_job("pull_request", head, head_ref="work/change", head_repository="o/r")
        self.assertEqual(verdict, "docs_only=false", log)

    def gh_listing(self, run_sha, shard_conclusion, conclusion="success", record="test-scope-full"):
        return self.gh_runs((101, run_sha, conclusion, shard_conclusion, record))

    def gh_runs(self, *runs):
        """A fake gh answering the tested-base lookup: each run is (id, head sha, run conclusion, Linux shard 1
        conclusion, recorded scope artifact name or None), newest first, after the step's own jq."""
        listing = "\\n".join(f"{run_id} {sha} {conclusion}" for run_id, sha, conclusion, _, _ in runs)
        cases = [f'  */workflows/ci.yml/runs*) printf "{listing}\\n" ;;\n']
        for run_id, _, _, shard, record in runs:
            cases.append(f'  */runs/{run_id}/jobs*) echo {1 if shard == "success" else 0} ;;\n')
            cases.append(f'  */runs/{run_id}/artifacts*) echo {1 if record == "test-scope-full" else 0} ;;\n')
        return 'case "$2" in\n' + "".join(cases) + '  *) exit 1 ;;\nesac\n'

    def test_job_baseline_query_only_considers_successful_main_pushes_and_schedules(self):
        # A dispatch can record test-scope-full even if revision validation fails in parallel.
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        gh = '[[ -f "$GITHUB_OUTPUT.args" ]] || printf "%s\\n" "$@" > "$GITHUB_OUTPUT.args"\n'
        gh += self.gh_listing(self.base, "success")
        verdict, log = self.classify_job("push", head, gh_script=gh)
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertEqual(self.outputs.get("base"), self.base, log)
        args = (pathlib.Path(self.temp.name) / "output.args").read_text().splitlines()
        self.assertEqual(args, [
            "api", "repos/o/r/actions/workflows/ci.yml/runs?branch=main&status=success&per_page=30", "--jq",
            r'.workflow_runs[] | select(.event == "push" or .event == "schedule") | "\(.id) \(.head_sha) \(.conclusion)"',
        ])

    def test_job_main_push_compares_with_the_newest_fully_tested_main_commit(self):
        self.write("src/lib.rs", "pub fn untested() {}\n")
        untested = self.commit("code that replaced a waiting run")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        # Baseline before the untested code commit: the code is in the range, so the full suite runs.
        verdict, log = self.classify_job("push", head, gh_script=self.gh_listing(self.base, "success"))
        self.assertEqual(verdict, "docs_only=false", log)
        # Baseline at the untested commit itself: only Markdown since then.
        verdict, log = self.classify_job("push", head, gh_script=self.gh_listing(untested, "success"))
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertIn(f"Compared with {untested}", log)

    def test_job_main_push_fetches_main_history_into_a_one_commit_checkout(self):
        self.write("src/lib.rs", "pub fn untested() {}\n")
        untested = self.commit("code that replaced a waiting run")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        # The runner checks out the pushed commit alone from a remote that holds main's history.
        remote = pathlib.Path(self.temp.name) / "remote.git"
        self.git("clone", "-q", "--bare", str(self.repo), str(remote))
        self.git("-C", str(remote), "config", "uploadpack.allowFilter", "true")
        checkout = pathlib.Path(self.temp.name) / "checkout"
        self.git("clone", "-q", "--depth", "1", "--no-tags", remote.as_uri(), str(checkout))
        self.repo = checkout
        self.assertEqual(self.git("rev-parse", "--is-shallow-repository"), "true")
        self.assertEqual(self.git("rev-parse", "HEAD"), head)
        verdict, log = self.classify_job("push", head, gh_script=self.gh_listing(untested, "success"))
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertIn(f"Compared with {untested}", log)
        self.assertEqual(self.git("rev-parse", "--is-shallow-repository"), "false")

    def test_job_main_push_without_a_full_run_or_with_a_failing_api_runs_the_full_suite(self):
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        for gh_script in (self.gh_listing(self.base, "skipped"), "exit 1\n"):
            with self.subTest(gh_script=gh_script):
                verdict, log = self.classify_job("push", head, gh_script=gh_script)
                self.assertEqual(verdict, "docs_only=false", log)
                self.assertIn("no main commit with a completed full run", log)

    def test_job_other_events_run_the_full_suite(self):
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        for event_name, ref in (("schedule", "refs/heads/main"), ("workflow_dispatch", "refs/heads/main"),
                                ("push", "refs/heads/release/v1")):
            with self.subTest(event_name=event_name, ref=ref):
                # Even with an eligible baseline, these events cannot enter the docs lane.
                gh = self.gh_listing(self.base, "success")
                verdict, log = self.classify_job(event_name, head, ref=ref, gh_script=gh)
                self.assertEqual(verdict, "docs_only=false", log)
                self.assertNotIn("base", self.outputs)

    def test_job_integration_push_compares_with_the_newest_fully_tested_main_commit(self):
        train = "refs/heads/integration/train-1"
        self.write("src/lib.rs", "pub fn untested() {}\n")
        untested = self.commit("code that a train carries")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation in the same train")
        verdict, log = self.classify_job("push", head, ref=train, gh_script=self.gh_listing(self.base, "success"))
        self.assertEqual(verdict, "docs_only=false", log)
        self.assertEqual(self.outputs.get("base"), self.base, log)
        verdict, log = self.classify_job("push", head, ref=train, gh_script=self.gh_listing(untested, "success"))
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertEqual(self.outputs.get("base"), untested, log)
        self.assertIn(f"Compared with {untested}", log)

    def test_job_integration_push_fetches_main_and_its_own_branch_into_a_one_commit_checkout(self):
        self.write("src/lib.rs", "pub fn tested() {}\n")
        tested = self.commit("main's newest fully tested commit")
        self.git("checkout", "-q", "-b", "integration/train-1")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("a documentation-only train")
        self.git("checkout", "-q", "main")
        remote = pathlib.Path(self.temp.name) / "remote.git"
        self.git("clone", "-q", "--bare", str(self.repo), str(remote))
        self.git("-C", str(remote), "config", "uploadpack.allowFilter", "true")
        checkout = pathlib.Path(self.temp.name) / "checkout"
        self.git("clone", "-q", "--depth", "1", "--no-tags", "-b", "integration/train-1", remote.as_uri(),
                 str(checkout))
        self.repo = checkout
        self.assertEqual(self.git("rev-parse", "--is-shallow-repository"), "true")
        self.assertEqual(self.git("rev-parse", "HEAD"), head)
        verdict, log = self.classify_job("push", head, ref="refs/heads/integration/train-1",
                                         gh_script=self.gh_listing(tested, "success"))
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertEqual(self.outputs.get("base"), tested, log)
        self.assertEqual(self.git("rev-parse", "--is-shallow-repository"), "false")

    def test_job_checks_out_integration_pushes(self):
        job = indented_block(workflow_text("ci.yml"), "changed-paths", 2)
        checkout = job.split("- uses: actions/checkout@", 1)[1].split("\n      - ", 1)[0]
        condition = re.search(r"(?m)^        if: (.+)$", checkout).group(1)
        self.assertIn("startsWith(github.ref, 'refs/heads/integration/')", condition)
        self.assertIn("github.ref == 'refs/heads/main'", condition)

    def test_job_tested_base_skips_a_failed_run_an_unrecorded_run_and_a_scoped_run(self):
        # ADR-205 Amendment 1, verify-by 1: the newest candidate is unusable, an older one is the base. If the
        # newest were used, only Markdown would follow it and the push would take the documentation lane.
        self.write("src/lib.rs", "pub fn untested() {}\n")
        untested = self.commit("code that a train carries")
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        for label, newest in (("run concluded with a failure", (102, untested, "failure", "success", "test-scope-full")),
                              ("scope recorded as scoped", (102, untested, "success", "success", "test-scope-scoped")),
                              ("no scope record", (102, untested, "success", "success", None)),
                              ("shard 1 failed", (102, untested, "success", "failure", "test-scope-full"))):
            for ref in ("refs/heads/integration/train-1", "refs/heads/main"):
                with self.subTest(label=label, ref=ref):
                    gh = self.gh_runs(newest, (101, self.base, "success", "success", "test-scope-full"))
                    verdict, log = self.classify_job("push", head, ref=ref, gh_script=gh)
                    self.assertEqual(verdict, "docs_only=false", log)
                    self.assertEqual(self.outputs.get("base"), self.base, log)
        # control: the same newest candidate, usable, is the base
        gh = self.gh_runs((102, untested, "success", "success", "test-scope-full"),
                          (101, self.base, "success", "success", "test-scope-full"))
        verdict, log = self.classify_job("push", head, ref="refs/heads/integration/train-1", gh_script=gh)
        self.assertEqual(verdict, "docs_only=true", log)
        self.assertEqual(self.outputs.get("base"), untested, log)

    def record_step(self, event_name, docs_only, test_scope):
        """Runs the Record step and returns (recorded, the record file's text)."""
        job = indented_block(workflow_text("ci.yml"), "changed-paths", 2)
        step = job.split("- name: Record the test scope\n", 1)[1].split("\n      - name: ", 1)[0]
        self.assertIn("if: github.event_name != 'pull_request'", step)
        script = textwrap.dedent(re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", step + "\n").group(1))
        temp = pathlib.Path(self.temp.name) / f"record-{docs_only}-{test_scope}"
        temp.mkdir()
        output = temp / "output"
        output.write_text("")
        env = {**self.env, "RUNNER_TEMP": str(temp), "GITHUB_OUTPUT": str(output), "DOCS_ONLY": docs_only}
        # The CI job exports its own TEST_SCOPE, so the unset arm removes it rather than inheriting it.
        env.pop("TEST_SCOPE", None)
        if test_scope is not None:
            env["TEST_SCOPE"] = test_scope
        subprocess.run(["bash", "-c", script], env=env, check=True, capture_output=True, text=True, timeout=30)
        lines = output.read_text().splitlines()
        self.assertEqual(len(lines), 1, lines)
        return lines[0].split("=", 1)[1], (temp / "test-scope" / "test_scope").read_text()

    def test_record_step_names_the_scope_the_suites_ran(self):
        for docs_only, test_scope, recorded, text in (("false", "full", "full", "full\n"),
                                                      ("false", "", "full", "full\n"),
                                                      ("false", None, "full", "full\n"),
                                                      ("false", "j k", "scoped", "j k\n"),
                                                      ("true", None, "docs", "docs\n"),
                                                      ("true", "", "docs", "docs\n")):
            with self.subTest(docs_only=docs_only, test_scope=test_scope):
                self.assertEqual(self.record_step("push", docs_only, test_scope), (recorded, text))
        job = indented_block(workflow_text("ci.yml"), "changed-paths", 2)
        upload = job.split("- name: Upload the test scope record\n", 1)[1].split("\n      - name: ", 1)[0]
        self.assertIn("name: test-scope-${{ steps.record.outputs.recorded }}", upload)
        self.assertIn("if: github.event_name != 'pull_request'", upload)
        self.assertIn("continue-on-error: true", upload)
        # the lookup reads exactly the name a full run records
        classify = job.split("- name: Classify\n", 1)[1].split("\n      - name: ", 1)[0]
        self.assertIn('select(.name == "test-scope-full")', classify)

    def test_job_integration_push_without_a_full_run_runs_the_full_suite(self):
        self.write("notes/guide.md", "# Guide\n\nMore.\n")
        head = self.commit("documentation")
        for gh_script in (self.gh_listing(self.base, "skipped"), "exit 1\n"):
            with self.subTest(gh_script=gh_script):
                verdict, log = self.classify_job("push", head, ref="refs/heads/integration/train-1",
                                                 gh_script=gh_script)
                self.assertEqual(verdict, "docs_only=false", log)
                self.assertNotIn("base", self.outputs)
                self.assertIn("no main commit with a completed full run", log)


FAKE_KKERNEL = r'''#!{python}
"""A stand-in for `kkernel exec --strict <ops>` answering the three code-map verbs from graph.json."""
import json, pathlib, re, sys

here = pathlib.Path(__file__).resolve().parent
spec = json.loads((here / "graph.json").read_text())
ops = sys.argv[-1]
with open(here / "calls.log", "a") as log:
    log.write(ops + "\n")
ingested = re.search(r'code\.ingest\(path="([^"]*)"', ops)
if ingested:
    # what the binary was handed: every manifest under the ingested directory, as it read them
    root = pathlib.Path(ingested.group(1))
    (here / "ingested.json").write_text(json.dumps({"path": str(root), "manifests": {
        str(p.relative_to(root)): p.read_text() for p in sorted(root.rglob("Cargo.toml"))}}))
if spec.get("exit"):
    print(json.dumps({"results": [{"ok": False, "error": {"message": "refused"}}]}))
    sys.exit(spec["exit"])
results = []
deps_batch = False
for verb, args in re.findall(r"code\.(\w+)\(([^)]*)\)", ops):
    if verb == "ingest":
        report = spec.get("ingest", {"projects_created": len(spec["projects"]), "edges_created": len(spec["edges"])})
        results.append({"ok": True, "result": report})
    elif verb == "list":
        cursor = re.search(r'cursor="([^"]*)"', args)
        pages = spec.get("pages") or [sorted(spec["projects"])]
        index = int(cursor.group(1)) if cursor else 0
        items = [{"id": spec["projects"][name], "kind": spec.get("list_kind", "project"), "name": name,
                  "project_id": spec["projects"][name]} for name in pages[index]]
        following = str(index + 1) if index + 1 < len(pages) else None
        results.append({"ok": True, "result": {"items": items, "next_cursor": following}})
    elif verb == "deps":
        deps_batch = True
        ident = re.search(r'id="([^"]*)"', args).group(1)
        edges = [{"source": source, "target": target} for source, target in spec["edges"] if target == ident]
        kinds = spec.get("kinds", {})
        nodes = [{"id": node, "kind": kinds.get(node, "project")}
                 for node in sorted({ident} | {edge["source"] for edge in edges})]
        graph = {"map": "workspace", "root": ident, "nodes": nodes,
                 "edges": edges, "truncated": spec.get("truncated", False)}
        if spec.get("deps_missing_nodes"):
            del graph["nodes"]
        if spec.get("deps_missing_edges"):
            del graph["edges"]
        if spec.get("deps_nodes_not_list"):
            graph["nodes"] = {}
        if spec.get("deps_wrong_root"):
            graph["root"] = "p-unrequested"
        if spec.get("deps_wrong_map"):
            graph["map"] = "another-map"
        if spec.get("deps_node_missing_kind"):
            nodes[0].pop("kind")
        if spec.get("deps_edge_missing_target"):
            edges[0].pop("target")
        if spec.get("deps_duplicate_node"):
            nodes.append(dict(nodes[0]))
        # an edge kept while the node it names is dropped from the reply
        if spec.get("deps_omit_source_node") and edges:
            nodes[:] = [node for node in nodes if node["id"] != edges[0]["source"]]
        if spec.get("deps_omit_root_node"):
            nodes[:] = [node for node in nodes if node["id"] != ident]
        if spec.get("deps_unknown_kind"):
            nodes[0]["kind"] = "Project"
        results.append({"ok": True, "result": graph})
    else:
        results.append({"ok": False, "error": {"message": "unknown verb " + verb}})
if spec.get("short_batch") and deps_batch:
    results = results[:-1]
if spec.get("results_not_list") and deps_batch:
    results = {str(index): outcome for index, outcome in enumerate(results)}
print(json.dumps({"results": results}))
'''


class ScopeFixture(unittest.TestCase):
    """A temporary repository with three crates and a nested one, and a fake kkernel that serves its map."""

    TREE = {
        "crates/Cargo.toml": "[workspace]\nmembers = [\"k\", \"k/sub\", \"j\", \"m\"]\n",
        "crates/Cargo.lock": "version = 4\n",
        "crates/k/Cargo.toml": "[package]\nname = \"k\"\n",
        "crates/k/src/lib.rs": "pub fn f() {}\n",
        "crates/k/build.rs": "fn main() {}\n",
        "crates/k/tests/t.rs": "#[test]\nfn t() {}\n",
        "crates/k/README.md": "# k\n",
        "crates/k/Cargo.lock": "version = 4\n",
        "crates/k/clippy.toml": "msrv = \"1.85\"\n",
        "crates/k/sub/Cargo.toml": "[package]\nname = \"ksub\"\n",
        "crates/k/sub/src/lib.rs": "pub fn s() {}\n",
        "crates/j/Cargo.toml": "[package]\nname = \"j\"\n",
        "crates/j/src/lib.rs": "pub fn g() {}\n",
        "crates/m/Cargo.toml": "[package]\nname = \"m\"\n",
        "crates/m/src/lib.rs": "pub fn h() {}\n",
        # m compiles a file of k, and j reads a file of m, by naming the path; neither is a dependency edge.
        "crates/k/src/shared.rs": "pub fn shared() {}\n",
        "crates/m/tests/reader.rs": "#[path = \"../../k/src/shared.rs\"]\nmod shared;\n",
        "crates/m/src/table.txt": "rows\n",
        "crates/j/src/census.rs": "pub const S: &str = include_str!(\"../../m/src/table.txt\");\n",
        # an include inside its own crate is not a foreign reader
        "crates/k/tests/own.rs": "#[path = \"../src/lib.rs\"]\nmod own;\n",
        # j reads files of m through each argument form the scan resolves: a literal on the line after the opener,
        # a raw string, concat! led by the manifest directory, and a literal prefix with a computed tail (a partial
        # file name, so only the prefix rule can match it).
        "crates/m/src/multi.txt": "rows\n",
        "crates/j/src/multi.rs": "pub const M: &str = include_str!(\n    \"../../m/src/multi.txt\"\n);\n",
        "crates/m/src/raw.txt": "rows\n",
        "crates/j/src/raw.rs": "pub const R: &str = include_str!(r#\"../../m/src/raw.txt\"#);\n",
        "crates/m/src/env.txt": "rows\n",
        "crates/j/tests/env.rs": "const E: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../m/src/env.txt\"));\n",
        "crates/m/sql/q.sql": "select 1;\n",
        "crates/j/src/prefix.rs": "macro_rules! q {\n    ($n:literal) => {\n        include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../m/sql/q\", $n, \".sql\"))\n    };\n}\n",
        # the same names inside a string literal and comments are not include sites
        "crates/m/src/ghost.txt": "rows\n",
        "crates/k/src/fixture.rs": "pub const F: &str = \"include_str!(\\\"../../m/src/ghost.txt\\\")\";\n// include!(\"../../m/src/ghost.txt\")\n/* #[path = \"../../m/src/ghost.txt\"] */\n",
        "crates/.cargo/config.toml": "[build]\n",
        "crates/.config/nextest.toml": "[profile.default]\n",
        "crates/rust-toolchain.toml": "[toolchain]\n",
        "crates/deny.toml": "[bans]\n",
        "crates/rustfmt.toml": "edition = \"2021\"\n",
        "notes/k-notes.md": "# Notes\n",
        "docs/diagram.svg": "<svg/>\n",
        ".github/workflows/ci.yml": "name: CI\n",
        ".github/actions/a/action.yml": "name: a\n",
        "scripts/ci.sh": "echo ci\n",
        "python/pkg/__init__.py": "\n",
        "tests/contract.py": "\n",
        "benches/b.rs": "\n",
        "apps/a/index.ts": "\n",
        "Makefile": "ci:\n",
        "rust-toolchain.toml": "[toolchain]\n",
    }
    # Paths the path rules admit to the map; every other path in TREE runs the full suite by itself.
    CRATE_SOURCE = {"crates/k/src/lib.rs", "crates/k/build.rs", "crates/k/tests/t.rs",
                    "crates/k/sub/src/lib.rs", "crates/j/src/lib.rs", "crates/m/src/lib.rs",
                    "crates/m/tests/reader.rs", "crates/j/src/census.rs", "crates/k/tests/own.rs",
                    "crates/k/src/shared.rs", "crates/m/src/table.txt", "crates/j/src/multi.rs",
                    "crates/m/src/multi.txt", "crates/j/src/raw.rs", "crates/m/src/raw.txt", "crates/j/tests/env.rs",
                    "crates/m/src/env.txt", "crates/j/src/prefix.rs", "crates/m/sql/q.sql", "crates/m/src/ghost.txt",
                    "crates/k/src/fixture.rs"}
    # Crate source that a reader in another crate names: the path rules admit it, the include scan sends it to full.
    NAMED_ELSEWHERE = {"crates/k/src/shared.rs", "crates/m/src/table.txt", "crates/m/src/multi.txt",
                       "crates/m/src/raw.txt", "crates/m/src/env.txt", "crates/m/sql/q.sql"}
    # j depends on k, and k on ksub.
    GRAPH = {"projects": {"k": "p-k", "ksub": "p-ksub", "j": "p-j", "m": "p-m"},
             "edges": [["p-j", "p-k"], ["p-k", "p-ksub"]]}

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name).resolve()
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com",
                        GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com")
        self.env.update(NO_AUTO_MAINTENANCE)
        self.git("init", "-q", "-b", "main")
        for path, text in self.TREE.items():
            self.write(path, text)
        shutil.copy(REPO_ROOT / "scripts" / "ci-test-scope.py", self.repo / "scripts" / "ci-test-scope.py")
        # The scope classifier admits Markdown by running the documentation-lane classifier on it.
        for script in ("ci-docs-only.sh", "ci-inert-docs-data.txt"):
            shutil.copy(REPO_ROOT / "scripts" / script, self.repo / "scripts" / script)
        shutil.copy(REPO_ROOT / "tests" / "documented_verb_counts.py",
                    self.repo / "tests" / "documented_verb_counts.py")
        self.base = self.commit("base")
        self.fake = self.root / "fake"
        self.fake.mkdir()
        kernel = self.fake / "kkernel"
        kernel.write_text(FAKE_KKERNEL.replace("{python}", sys.executable, 1))
        kernel.chmod(0o755)
        self.set_graph(self.GRAPH)

    def set_graph(self, graph):
        (self.fake / "graph.json").write_text(json.dumps(graph))

    def calls(self, directory=None):
        log = (directory or self.fake) / "calls.log"
        return log.read_text().splitlines() if log.exists() else []

    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "core.hooksPath=" + os.devnull, *args], cwd=self.repo, env=self.env,
            text=True, capture_output=True, timeout=10, check=True,
        ).stdout.strip()

    def write(self, path, text):
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def change(self, *paths):
        # Each edit stays valid TOML where the file is TOML, so a manifest or lockfile reaches the rule a test names
        # instead of failing to parse: a crate manifest gains a [features] table, which the manifest rules refuse.
        self.git("checkout", "-q", "--detach", self.base)
        for path in paths:
            if path.endswith("/Cargo.toml") and path != "crates/Cargo.toml":
                edit = "\n[features]\nchanged = []\n"
            elif path.endswith((".toml", ".lock")):
                edit = "# changed\n"
            else:
                edit = "// changed\n"
            self.write(path, (self.TREE.get(path) or "") + edit)
        return self.commit("change " + " ".join(paths))


class TestScopeClassifierTests(ScopeFixture):
    """scripts/ci-test-scope.py on real temporary repositories, against a fake kkernel."""

    def scope(self, base, head, *mode):
        mode = mode or ("--kkernel", str(self.fake / "kkernel"))
        completed = subprocess.run(
            [sys.executable, str(self.repo / "scripts" / "ci-test-scope.py"), base, head, *mode],
            cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=60, check=False,
        )
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(completed.stdout.count("\n"), 1, completed.stdout)
        return completed.stdout.strip(), completed.stderr

    def test_fixture_git_turns_off_auto_maintenance(self):
        self.assertEqual(self.git("config", "--get", "maintenance.auto"), "false")

    def test_each_path_alone_under_the_path_rules(self):
        # A change to Python alone needs neither the map nor a Rust test shard.
        for path in sorted(self.TREE):
            with self.subTest(path=path):
                verdict, reasons = self.scope(self.base, self.change(path), "--paths-only")
                admitted = path in self.CRATE_SOURCE and path not in self.NAMED_ELSEWHERE
                expected = "python" if path == "python/pkg/__init__.py" else "map" if admitted else "full"
                self.assertEqual(verdict, expected, reasons)
                self.assertNotIn("does not parse", reasons)
        self.assertEqual(self.calls(), [], "--paths-only never runs the binary")

    def test_python_client_with_release_notes_and_readme_skips_only_unrelated_jobs(self):
        self.write("scripts/tests/test_ci_workflows.py", 'self.write("CHANGELOG.md", "fixture")\n')
        self.write("python/pyproject.toml", '[project]\nreadme = "README.md"\n')
        base = self.commit("fixture references and package metadata")
        for path in ("CHANGELOG.md", "python/README.md", "python/khive/client.py", "python/tests/test_client.py"):
            self.write(path, "edit\n")
        head = self.commit("Python client and docs")
        scope, reasons = self.scope(base, head, "--paths-only")
        self.assertEqual(scope, "python", reasons)
        self.assertEqual(self.scope(base, head)[0], "full", "python must never become a Cargo package argument")
        self.assertEqual(self.calls(), [])

    def test_python_and_non_client_inputs_fail_closed(self):
        for path in ("crates/k/src/lib.rs", "scripts/ci.sh", ".github/workflows/ci.yml", "python/Cargo.toml",
                     "python/adapter.rs", "tests/contract.py", "apps/a/index.ts", "Makefile"):
            with self.subTest(path=path):
                head = self.change("python/pkg/__init__.py", path)
                self.assertEqual(self.scope(self.base, head, "--paths-only")[0], "full")
        self.assertEqual(self.calls(), [])

    def test_python_inputs_named_by_rust_or_links_are_never_isolated(self):
        self.write("crates/k/src/lib.rs", 'const P: &str = include_str!("../../../python/pkg/__init__.py");\n')
        base = self.commit("Rust reads Python")
        self.write("python/pkg/__init__.py", "value = 1\n")
        self.assertEqual(self.scope(base, self.commit("edit an include"), "--paths-only")[0], "full")
        (self.repo / "python/link.py").symlink_to("pkg/__init__.py")
        before = self.commit("add symlink")
        self.write("python/other.py", "value = 2\n")
        after = self.commit("edit Python with link present")
        for left, right in ((before, after), (after, before)):
            self.assertEqual(self.scope(left, right, "--paths-only")[0], "full")

    def test_a_full_suite_path_never_reaches_the_binary(self):
        # ADR-205 D4 ordering arm: a manifest beside crate source prints its reason and no ingest line.
        verdict, reasons = self.scope(self.base, self.change("crates/k/src/lib.rs", "crates/k/Cargo.toml"))
        self.assertEqual(verdict, "full")
        self.assertIn("full suite: manifest: crates/k/Cargo.toml changes features", reasons)
        self.assertNotIn("ingest:", reasons)
        self.assertEqual(self.calls(), [])

    def test_crate_source_prints_the_ingest_line_and_the_closure(self):
        verdict, reasons = self.scope(self.base, self.change("crates/k/src/lib.rs"))
        self.assertEqual(verdict, "j k", reasons)
        self.assertIn("changed: crates/k/src/lib.rs -> k", reasons)
        self.assertIn("ingest: ", reasons)
        self.assertIn("closure (2 of 4 crates): j k", reasons)
        self.assertTrue(self.calls()[0].startswith("code.ingest("), self.calls())

    def test_a_nested_crate_takes_the_longest_manifest_prefix_and_its_transitive_dependents(self):
        verdict, reasons = self.scope(self.base, self.change("crates/k/sub/src/lib.rs"))
        self.assertEqual(verdict, "j k ksub", reasons)
        self.assertIn("changed: crates/k/sub/src/lib.rs -> ksub", reasons)

    def test_a_crate_nothing_depends_on_is_its_own_scope(self):
        self.assertEqual(self.scope(self.base, self.change("crates/m/src/lib.rs"))[0], "m")

    def test_markdown_beside_crate_source(self):
        verdict, reasons = self.scope(self.base, self.change("crates/m/src/lib.rs", "notes/k-notes.md"))
        self.assertEqual(verdict, "m", reasons)
        self.assertIn("documentation only: notes/k-notes.md", reasons)
        # A Markdown file that code names puts the run on the full suite.
        self.write("crates/m/src/lib.rs", 'pub const DOC: &str = include_str!("../../../notes/k-notes.md");\n')
        named = self.commit("name the notes")
        self.write("notes/k-notes.md", "# Notes\n\nMore.\n")
        self.write("crates/m/src/extra.rs", "\n")
        verdict, reasons = self.scope(named, self.commit("notes and source"))
        self.assertEqual(verdict, "full")
        self.assertIn("notes/k-notes.md is named by a non-Markdown file", reasons)

    def test_markdown_beside_crate_source_follows_the_documentation_lane_rule(self):
        # An ADR index shares its base name with a crate readme, and the copied documentation-lane classifier names
        # "adr/README.md" in its comments. The scope step applies that classifier's own rule, so the index is admitted
        # beside crate source, as it would be on its own.
        self.write("docs/adr/README.md", "# ADR index\n")
        with_index = self.commit("adr index")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-001\n")
        self.write("crates/m/src/extra.rs", "\n")
        verdict, reasons = self.scope(with_index, self.commit("index and source"))
        self.assertEqual(verdict, "m", reasons)
        self.assertIn("documentation only: docs/adr/README.md", reasons)
        # CONTROL: a script that names the index by path still puts the run on the full suite.
        self.git("checkout", "-q", "--detach", with_index)
        self.write("scripts/index.py", 'INDEX = "docs/adr/README.md"\n')
        named = self.commit("name the index")
        self.write("docs/adr/README.md", "# ADR index\n\n- ADR-002\n")
        self.write("crates/m/src/extra.rs", "\n")
        verdict, reasons = self.scope(named, self.commit("index and source"))
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("docs/adr/README.md is named as adr/README.md by a non-Markdown file", reasons)

    def test_markdown_beside_crate_source_runs_full_when_the_documentation_rule_cannot_run(self):
        (self.repo / "scripts" / "ci-docs-only.sh").unlink()
        without_rule = self.commit("drop the documentation-lane classifier")
        self.write("notes/k-notes.md", "# Notes\n\nMore.\n")
        self.write("crates/m/src/extra.rs", "\n")
        verdict, reasons = self.scope(without_rule, self.commit("notes and source"))
        self.assertEqual(verdict, "full", reasons)

    def test_the_map_is_read_across_pages(self):
        self.set_graph({**self.GRAPH, "pages": [["k"], ["j", "ksub"], ["m"]]})
        verdict, reasons = self.scope(self.base, self.change("crates/k/src/lib.rs"))
        self.assertEqual(verdict, "j k", reasons)
        self.assertEqual(sum(call.startswith("code.list(") for call in self.calls()), 3)

    def test_every_map_defect_runs_the_full_suite(self):
        head = self.change("crates/k/src/lib.rs")
        projects = self.GRAPH["projects"]
        for label, graph, reason in (
                ("refused", {**self.GRAPH, "exit": 1}, "kkernel exec exited 1"),
                ("warning", {**self.GRAPH, "ingest": {"warnings": ["skipped a file"]}}, "reported warnings"),
                ("blocked", {**self.GRAPH, "ingest": {"blocked_count": 1}}, "blocked writes"),
                ("refused manifest", {**self.GRAPH, "ingest": {"manifest_files_refused": 1}},
                 "manifest_files_refused=1"),
                ("truncated", {**self.GRAPH, "truncated": True}, "was truncated"),
                ("short batch", {**self.GRAPH, "short_batch": True}, "0 outcomes for 1 ops"),
                ("results not a list", {**self.GRAPH, "results_not_list": True}, "results that are not a list"),
                ("missing nodes", {**self.GRAPH, "deps_missing_nodes": True}, "nodes is not a list"),
                ("missing edges", {**self.GRAPH, "deps_missing_edges": True}, "edges is not a list"),
                ("non-list nodes", {**self.GRAPH, "deps_nodes_not_list": True}, "nodes is not a list"),
                ("wrong root", {**self.GRAPH, "deps_wrong_root": True}, "wrong root"),
                ("wrong map", {**self.GRAPH, "deps_wrong_map": True}, "wrong map"),
                ("node without kind", {**self.GRAPH, "deps_node_missing_kind": True},
                 "node without string id and kind"),
                ("edge without target", {**self.GRAPH, "deps_edge_missing_target": True},
                 "edge without string source and target"),
                ("duplicate node id", {**self.GRAPH, "deps_duplicate_node": True}, "duplicate node id"),
                ("edge source not a node", {**self.GRAPH, "deps_omit_source_node": True},
                 "edge source missing from nodes: p-j"),
                ("edge target not a node", {**self.GRAPH, "deps_omit_root_node": True},
                 "edge target missing from nodes: p-k"),
                ("node of unknown kind", {**self.GRAPH, "deps_unknown_kind": True},
                 "node of unknown kind: 'Project'"),
                ("not in the map", {**self.GRAPH, "projects": {"j": "p-j", "m": "p-m"}},
                 "changed crate k is not a project"),
                ("unlisted dependent", {**self.GRAPH, "edges": [["p-x", "p-k"]]},
                 "a project that code.list did not"),
                ("duplicate name", {**self.GRAPH, "pages": [["k", "j"], ["k"]]}, "two projects in the map"),
                ("non-project row", {**self.GRAPH, "list_kind": "module"}, "returned a 'module' row"),
                ("empty map", {"projects": {}, "edges": []}, "the map holds no projects")):
            with self.subTest(label=label):
                self.set_graph(graph)
                verdict, reasons = self.scope(self.base, head)
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(reason, reasons)
        # A dependent that is not a project (a module, say) is not a crate to test.
        self.set_graph({**self.GRAPH, "kinds": {"p-j": "module"}})
        self.assertEqual(self.scope(self.base, head)[0], "k")
        self.assertEqual(projects, self.GRAPH["projects"])

    def test_a_nonempty_partial_reply_to_a_two_root_batch_runs_the_full_suite(self):
        head = self.change("crates/k/src/lib.rs", "crates/m/src/lib.rs")
        self.set_graph({**self.GRAPH, "short_batch": True})
        verdict, reasons = self.scope(self.base, head)
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("1 outcomes for 2 ops", reasons)
        deps_calls = [call for call in self.calls() if call.startswith("[code.deps(")]
        self.assertEqual(len(deps_calls), 1)
        self.assertEqual(deps_calls[0].count("code.deps("), 2)

    def test_a_file_another_crate_includes_runs_the_full_suite(self):
        # The closure of k (or m) never reaches m (or j): only the include names the file.
        for path, reader in (("crates/k/src/shared.rs", "m (crates/m/tests/reader.rs:1)"),
                             ("crates/m/src/table.txt", "j (crates/j/src/census.rs:1)"),
                             ("crates/m/src/multi.txt", "j (crates/j/src/multi.rs:1)"),
                             ("crates/m/src/raw.txt", "j (crates/j/src/raw.rs:1)"),
                             ("crates/m/src/env.txt", "j (crates/j/tests/env.rs:1)"),
                             ("crates/m/sql/q.sql", "j (crates/j/src/prefix.rs:3)")):
            for mode in (("--paths-only",), ()):
                with self.subTest(path=path, mode=mode):
                    verdict, reasons = self.scope(self.base, self.change(path), *mode)
                    self.assertEqual(verdict, "full", reasons)
                    self.assertIn(f"{path} is compiled or read by another crate: {reader}", reasons)
                    self.assertNotIn("ingest:", reasons)
        self.assertEqual(self.calls(), [])

    def test_the_include_scan_prints_its_population_and_skips_same_crate_includes(self):
        verdict, reasons = self.scope(self.base, self.change("crates/k/src/lib.rs"))
        self.assertEqual(verdict, "j k", reasons)
        self.assertIn("include scan: 7 sites in 8 files, 0 unreadable, 6 naming a path outside the reader's crate", reasons)
        self.assertIn("named from another crate: crates/k/src/shared.rs <- m (crates/m/tests/reader.rs:1)", reasons)
        self.assertIn("named from another crate: crates/m/sql/q* <- j (crates/j/src/prefix.rs:3)", reasons)

    def test_includes_in_comments_and_string_literals_are_not_sites(self):
        verdict, reasons = self.scope(self.base, self.change("crates/m/src/ghost.txt"), "--paths-only")
        self.assertEqual(verdict, "map", reasons)
        self.assertNotIn("ghost.txt <-", reasons)

    def test_an_include_the_scan_cannot_resolve_runs_the_full_suite(self):
        self.write("crates/j/src/bad.rs", "pub const B: &str = include_str!(chosen_path());\n")
        unresolved = self.commit("computed include")
        self.write("crates/m/src/lib.rs", "pub fn h2() {}\n")
        verdict, reasons = self.scope(unresolved, self.commit("change m"), "--paths-only")
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("include scan: cannot resolve 1 include(s) in code: crates/j/src/bad.rs:1", reasons)

    def test_a_path_attribute_inside_an_inline_module_resolves_below_the_module_directory(self):
        # rustc resolves these below the inline module's directory: from the file's directory for a crate root
        # (tests/inline.rs), from a directory named after the file otherwise (src/deep.rs). Both name a file of m.
        self.write("crates/m/src/inl.rs", "pub fn i() {}\n")
        self.write("crates/m/src/deep.rs", "pub fn d() {}\n")
        self.write("crates/j/tests/inline.rs", "mod inner {\n    #[path = \"../../../m/src/inl.rs\"]\n    mod x;\n}\n")
        self.write("crates/j/src/deep.rs", "mod inner {\n    #[path = \"../../../../m/src/deep.rs\"]\n    mod x;\n}\n")
        # an inline module that carries its own path attribute contributes that path as its directory: only the
        # two-level "a/b" reaches m, the one-level module name does not
        self.write("crates/m/src/esc.rs", "pub fn e() {}\n")
        self.write("crates/j/tests/over.rs",
                   "#[path = \"a/b\"]\nmod thread {\n    #[path = \"../../../../m/src/esc.rs\"]\n    mod local;\n}\n")
        base = self.commit("inline module readers")
        for path, reader in (("crates/m/src/inl.rs", "j (crates/j/tests/inline.rs:2)"),
                             ("crates/m/src/deep.rs", "j (crates/j/src/deep.rs:2)"),
                             ("crates/m/src/esc.rs", "j (crates/j/tests/over.rs:3)")):
            with self.subTest(path=path):
                self.git("checkout", "-q", "--detach", base)
                self.write(path, "pub fn changed() {}\n")
                verdict, reasons = self.scope(base, self.commit("change " + path), "--paths-only")
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(f"{path} is compiled or read by another crate: {reader}", reasons)

    def test_a_path_attribute_nested_in_cfg_attr_at_any_depth_is_a_site(self):
        self.write("crates/m/src/nested.rs", "pub fn n() {}\n")
        self.write("crates/j/src/nested.rs",
                   "#[cfg_attr(all(), cfg_attr(not(any()), path = \"../../m/src/nested.rs\"))]\nmod y;\n")
        base = self.commit("nested cfg_attr reader")
        self.write("crates/m/src/nested.rs", "pub fn changed() {}\n")
        verdict, reasons = self.scope(base, self.commit("change nested"), "--paths-only")
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("crates/m/src/nested.rs is compiled or read by another crate: j (crates/j/src/nested.rs:1)", reasons)

    def test_an_include_path_with_a_line_break_runs_the_full_suite_and_is_never_printed(self):
        # a raw string can hold a newline; printed as is, the text after it would start a new job-log line
        self.write("crates/j/src/broken.rs", "pub const B: &str = include_str!(r\"../../m/src/x\n::error::injected\");\n")
        base = self.commit("include with a line break")
        self.write("crates/m/src/lib.rs", "pub fn h2() {}\n")
        verdict, reasons = self.scope(base, self.commit("change m"), "--paths-only")
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("crates/j/src/broken.rs:1 (a path with a line break)", reasons)
        self.assertFalse([line for line in reasons.splitlines() if line.startswith("::")], reasons)

    def test_an_include_scan_that_finds_nothing_runs_the_full_suite(self):
        for path in ("crates/m/tests/reader.rs", "crates/j/src/census.rs", "crates/k/tests/own.rs",
                     "crates/j/src/multi.rs", "crates/j/src/raw.rs", "crates/j/tests/env.rs", "crates/j/src/prefix.rs"):
            (self.repo / path).unlink()
        stripped = self.commit("no include sites")
        self.write("crates/m/src/lib.rs", "pub fn h2() {}\n")
        verdict, reasons = self.scope(stripped, self.commit("change m"), "--paths-only")
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("include scan: BROKEN", reasons)

    def test_a_missing_binary_runs_the_full_suite(self):
        head = self.change("crates/k/src/lib.rs")
        verdict, reasons = self.scope(self.base, head, "--kkernel", str(self.root / "absent"))
        self.assertEqual(verdict, "full")
        self.assertIn("no executable kkernel binary", reasons)

    def test_no_change_an_unknown_revision_and_a_submodule_run_the_full_suite(self):
        verdict, reasons = self.scope(self.base, self.commit("empty"))
        self.assertEqual(verdict, "full")
        self.assertIn("no changed paths", reasons)
        verdict, reasons = self.scope("0" * 40, self.base)
        self.assertEqual(verdict, "full")
        self.assertIn("git diff", reasons)
        self.write("crates/k/src/lib.rs", "pub fn g() {}\n")
        self.git("add", "-A")
        self.git("update-index", "--add", "--cacheinfo", f"160000,{self.base},crates/vendored")
        self.git("commit", "-q", "-m", "submodule")
        verdict, reasons = self.scope(self.base, self.git("rev-parse", "HEAD"))
        self.assertEqual(verdict, "full")
        self.assertIn("has a submodule", reasons)
        self.assertEqual(self.calls(), [])

    def test_a_move_out_of_crates_is_classified_by_its_new_name(self):
        self.git("checkout", "-q", "--detach", self.base)
        self.git("mv", "crates/k/src/lib.rs", "scripts/lib.rs")
        verdict, reasons = self.scope(self.base, self.commit("moved"), "--paths-only")
        self.assertEqual(verdict, "full")
        self.assertIn("CI or lint script: scripts/lib.rs", reasons)

    def test_usage(self):
        for args in ([], ["a", "b"], ["a", "b", "--kkernel"], ["a", "b", "--paths-only", "x"], ["a", "b", "--other"]):
            with self.subTest(args=args):
                completed = subprocess.run(
                    [sys.executable, str(self.repo / "scripts" / "ci-test-scope.py"), *args],
                    cwd=self.repo, env=self.env, text=True, capture_output=True, timeout=30, check=False,
                )
                self.assertEqual(completed.returncode, 2, completed.stderr)
                self.assertIn("usage:", completed.stderr)


REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"


def lockfile(*packages, version=4):
    """A Cargo.lock: each package is (name, version, source or None, checksum or None, [dependency strings])."""
    blocks = [f"version = {version}\n"]
    for name, number, source, checksum, dependencies in packages:
        lines = [f'[[package]]\nname = "{name}"\nversion = "{number}"\n']
        if source:
            lines.append(f'source = "{source}"\n')
        if checksum:
            lines.append(f'checksum = "{checksum}"\n')
        if dependencies:
            lines.append("dependencies = [\n" + "".join(f' "{d}",\n' for d in dependencies) + "]\n")
        blocks.append("".join(lines))
    return "\n".join(blocks)


class PythonBuildReuseTests(ScopeFixture):
    """Exercise the workflow helper with a real first-parent chain and no network."""

    SCRIPT = "scripts/ci/python-kkernel.py"

    def setUp(self):
        super().setUp()
        (self.repo / "scripts/ci").mkdir()
        shutil.copyfile(REPO_ROOT / self.SCRIPT, self.repo / self.SCRIPT)
        self.write("crates/Cargo.lock", "version = 4\n")
        self.write(".cargo/config.toml", "[env]\n")
        self.main = self.commit("integration build")
        self.git("init", "-q", "--bare", str(self.root / "origin.git"))
        self.git("remote", "add", "origin", str(self.root / "origin.git"))
        self.git("push", "-q", "origin", "main")
        self.output = self.root / "output"
        self.artifact = self.root / "python-kkernel"
        self.env.update(PATH=f"{self.fake}:{os.environ['PATH']}", RUNNER_TEMP=str(self.root),
                        GITHUB_OUTPUT=str(self.output), GITHUB_REPOSITORY="o/r", GITHUB_SHA=self.main,
                        RUNNER_OS="Linux", RUNNER_ARCH="X64", CARGO_PROFILE_DEV_DEBUG="line-tables-only",
                        KKERNEL=str(self.fake / "kkernel"))
        fingerprint = self.helper("publish").removeprefix("fingerprint=")
        self.assertRegex(fingerprint, "^[0-9a-f]{64}$")
        self.run_info = dict(id=7, head_sha=self.main, event="push", head_branch="main",
                        conclusion="success", head_repository={"full_name": "o/r"})
        self.env["ARTIFACT"] = json.dumps({"name": f"python-kkernel-{fingerprint}", "expired": False,
                                           "workflow_run": {"id": 7}})
        gh = self.fake / "gh"
        gh.write_text("""#!/bin/bash
case "$1 $2" in
  "api "*"/artifacts?"*) echo "{\\"artifacts\\":[$ARTIFACT]}" ;;
  "api "*"/ci.yml/runs?"*) echo "{\\"workflow_runs\\":[$RUN]}" ;;
  "run download")
    [[ "$3" == 7 ]] || exit 1
    cp -P "$RUNNER_TEMP/python-kkernel/"* "${@: -1}/" ;;
  *) exit 1 ;;
esac
""")
        gh.chmod(0o755)

    def helper(self, command="restore", **env):
        self.output.write_text("")
        result = subprocess.run(
            [sys.executable, "-I", self.SCRIPT, command], cwd=self.repo, text=True,
            env={**self.env, "RUN": json.dumps(getattr(self, "run_info", {})), **env},
            capture_output=True, timeout=20, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return self.output.read_text().strip()

    def test_hit_uses_a_private_copy_of_the_exact_program(self):
        self.write("python/client.py", "pass\n")
        self.commit("client only")
        result = self.helper()
        self.assertTrue(result.startswith("binary="), result)
        binary = pathlib.Path(result.split("=", 1)[1])
        self.assertTrue(binary.is_relative_to(self.root))
        self.assertFalse(binary.is_relative_to(self.repo))
        self.assertEqual(binary.read_bytes(), (self.fake / "kkernel").read_bytes())
        self.assertEqual(self.calls(), [], "admission must not execute the artifact")

    def test_build_inputs_must_match(self):
        for path in ("crates/Cargo.lock", "crates/k/src/lib.rs", ".cargo/config.toml",
                     ".github/workflows/ci.yml", "rust-toolchain.toml"):
            with self.subTest(path=path):
                self.git("checkout", "-q", "--detach", self.main)
                self.write(path, "changed\n")
                self.commit(path)
                self.assertEqual(self.helper(), "")
        self.git("checkout", "-q", "main")
        self.assertEqual(self.helper(RUNNER_ARCH="ARM64"), "")

    def test_miss_or_tampering_takes_the_source_build(self):
        for run in ({"event": "pull_request"}, {"head_branch": "other"}, {"conclusion": "failure"},
                    {"head_repository": {"full_name": "fork/r"}}, {"id": 9}):
            with self.subTest(run=run):
                self.assertEqual(self.helper(RUN=json.dumps({**self.run_info, **run})), "")
        self.assertEqual(self.helper(ARTIFACT=""), "")
        self.assertEqual(self.helper(ARTIFACT="broken"), "")
        expired = {**json.loads(self.env["ARTIFACT"]), "expired": True}
        self.assertEqual(self.helper(ARTIFACT=json.dumps(expired)), "")
        (self.artifact / "kkernel").write_bytes(b"changed")
        self.assertEqual(self.helper(), "")

    def test_artifact_receipt_and_regular_files_are_required(self):
        receipt = self.artifact / "receipt.json"
        original = receipt.read_text()
        for field in ("inputs", "source", "sha256"):
            with self.subTest(field=field):
                receipt.write_text(json.dumps({**json.loads(original), field: "0" * 64}))
                self.assertEqual(self.helper(), "")
        receipt.write_text(original)
        binary = self.artifact / "kkernel"
        binary.unlink()
        self.assertEqual(self.helper(), "")
        binary.symlink_to(self.fake / "kkernel")
        self.assertEqual(self.helper(), "")

    def test_even_a_merged_side_commit_is_ineligible(self):
        self.git("checkout", "-q", "-b", "other", self.main)
        self.write("python/other.py", "pass\n")
        side = self.commit("other")
        self.git("checkout", "-q", "main")
        self.git("merge", "-q", "--no-ff", "other", "-m", "merge side")
        self.git("push", "-q", "origin", "main")
        receipt = self.artifact / "receipt.json"
        receipt.write_text(json.dumps({**json.loads(receipt.read_text()), "source": side}))
        self.assertEqual(self.helper(RUN=json.dumps({**self.run_info, "head_sha": side})), "")

    def test_workflow_keeps_the_suite_and_source_fallback(self):
        job = indented_block(workflow_text("ci.yml"), "khive-py", 2)
        self.assertIn("github.event_name == 'pull_request' && needs.changed-paths.outputs.python_only == 'true'", job)
        # The job reads artifacts with actions: read and then runs the pull request's tests.
        self.assertIn("actions: read", job)
        self.assertIn("persist-credentials: false", job.split("- name:", 1)[0])
        self.assertEqual(job.count("github.event_name == 'push' && github.ref == 'refs/heads/main'"), 2)
        self.assertIn("if: steps.python-kernel.outputs.binary == ''\n        run: cargo build --manifest-path "
                      "crates/Cargo.toml --locked -p kkernel --bin kkernel --features full", job)
        suite = job.split("- name: Install dependencies and run Python tests", 1)[1].split("- name:", 1)[0]
        self.assertNotIn("if:", suite)
        self.assertIn("steps.python-kernel.outputs.binary || env.KKERNEL", suite)
        self.assertIn("pytest -rs python/tests", suite)
        self.assertIn("python3 scripts/ci/python-skip-guard.py", suite)


class ManifestAndLockfileScopeTests(ScopeFixture):
    """ADR-205 Amendment 1, D2 and D3: a crate's own manifest and crates/Cargo.lock are read as data."""

    # j depends on k and rand 0.8, k on ksub and serde (inherited from the workspace with a feature), m has a
    # development dependency on rand 0.7: two versions of one package, each reached by a different crate.
    PACKAGES = (("j", "0.1.0", None, None, ["k", "rand 0.8.0"]),
                ("k", "0.1.0", None, None, ["ksub", "serde"]),
                ("ksub", "0.1.0", None, None, []),
                ("m", "0.1.0", None, None, ["rand 0.7.0"]),
                ("rand", "0.7.0", REGISTRY, "a7", []),
                ("rand", "0.8.0", REGISTRY, "a8", []),
                ("serde", "1.0.0", REGISTRY, "c1", []))
    K = ('[package]\nname = "k"\nversion = "0.1.0"\n\n[dependencies]\nksub = { path = "sub" }\n'
         'serde = { workspace = true }\n\n[[test]]\nname = "t"\npath = "tests/t.rs"\n')
    J = '[package]\nname = "j"\nversion = "0.1.0"\n\n[dependencies]\nk = { path = "../k" }\nrand = "0.8"\n'
    M = '[package]\nname = "m"\nversion = "0.1.0"\n\n[dev-dependencies]\nrand = "0.7"\n'
    TREE = {**ScopeFixture.TREE,
            "crates/Cargo.toml": ('[workspace]\nmembers = ["k", "k/sub", "j", "m"]\n\n[workspace.dependencies]\n'
                                  'serde = { version = "1", features = ["derive"] }\n'),
            "crates/Cargo.lock": lockfile(*PACKAGES),
            "crates/k/Cargo.toml": K,
            "crates/k/sub/Cargo.toml": '[package]\nname = "ksub"\nversion = "0.1.0"\n',
            "crates/j/Cargo.toml": J,
            "crates/m/Cargo.toml": M}

    scope = TestScopeClassifierTests.scope

    def edit(self, files, base=None, links=()):
        """A commit on base (the fixture base by default) writing files and adding (link, target) symlinks."""
        self.git("checkout", "-q", "--detach", base or self.base)
        for path, text in files.items():
            if (self.repo / path).is_symlink():
                (self.repo / path).unlink()
            self.write(path, text)
        for path, target in links:
            (self.repo / path).parent.mkdir(parents=True, exist_ok=True)
            (self.repo / path).unlink(missing_ok=True)
            os.symlink(target, self.repo / path)
        return self.commit("edit " + " ".join(sorted(files)))

    def ingested(self):
        return json.loads((self.fake / "ingested.json").read_text())

    def lock_with(self, **changes):
        """The fixture lockfile with packages replaced by name@version: {"rand@0.8.0": (name, version, ...)}."""
        packages = [changes.pop(f"{p[0]}@{p[1]}", p) for p in self.PACKAGES]
        return lockfile(*[p for p in packages if p is not None], *changes.values())

    # --- crate manifests (Amendment 1 verify-by 2 and 5; Amendment 2 verify-by 1) ---

    def test_an_edit_to_an_existing_entry_runs_the_crate_and_every_member_reaching_the_package(self):
        # A version requirement added to a path dependency: the entry stays and the lockfile does not change.
        head = self.edit({"crates/j/Cargo.toml": self.J.replace('k = { path = "../k" }',
                                                                'k = { path = "../k", version = "0.1" }')})
        verdict, reasons = self.scope(self.base, head)
        self.assertEqual(verdict, "j k", reasons)
        self.assertIn("changed: crates/j/Cargo.toml -> j (manifest; changed dependency entries name: k)", reasons)
        self.assertIn("members reaching k in either lockfile: j k", reasons)
        self.assertIn("ingest: the base tree", reasons)
        # the binary was handed the base commit's manifests, never one the change wrote
        seen = self.ingested()
        self.assertNotEqual(seen["path"], str(self.repo / "crates"))
        self.assertEqual(seen["manifests"]["j/Cargo.toml"], self.J)
        self.assertEqual(seen["manifests"]["k/Cargo.toml"], self.K)
        self.assertEqual(self.scope(self.base, head, "--paths-only")[0], "map")

    def test_an_edited_entry_named_by_neither_lockfile_runs_the_full_suite(self):
        stale = self.edit({"crates/m/Cargo.toml": self.M + 'itoa = "1"\n'})
        head = self.edit({"crates/m/Cargo.toml": self.M + 'itoa = "1.0"\n'}, base=stale)
        verdict, reasons = self.scope(stale, head)
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("lockfile: neither side lists itoa", reasons)

    def test_a_dependency_entry_that_appears_or_disappears_runs_the_full_suite(self):
        twice = self.edit({"crates/j/Cargo.toml": self.J + 'rand2 = { package = "rand", version = "0.8" }\n'})
        with_serde = self.lock_with(**{"m@0.1.0": ("m", "0.1.0", None, None, ["rand 0.7.0", "serde"])})
        for label, base, files, reason in (
                ("a path package outside the workspace", None,
                 {"crates/m/Cargo.toml": self.M + '\n[dependencies]\nfoo = { path = "../../outside/foo" }\n'},
                 "adds the dependency entry dependencies.foo"),
                ("a development dependency on a package the lockfile lists", None,
                 {"crates/m/Cargo.toml": self.M + 'serde = "1"\n', "crates/Cargo.lock": with_serde},
                 "adds the dependency entry dev-dependencies.serde"),
                ("a removed entry", None, {"crates/j/Cargo.toml": self.J.replace('rand = "0.8"\n', "")},
                 "removes the dependency entry dependencies.rand"),
                ("another path", None,
                 {"crates/k/Cargo.toml": self.K.replace('ksub = { path = "sub" }', 'ksub = { path = "sub2" }')},
                 "adds the dependency entry dependencies.ksub"),
                ("another package under the same key", None,
                 {"crates/j/Cargo.toml": self.J.replace('rand = "0.8"', 'rand = { package = "fastrand", version = "0.8" }')},
                 "adds the dependency entry dependencies.rand"),
                ("another table", None, {"crates/m/Cargo.toml": self.M.replace("[dev-dependencies]", "[dependencies]")},
                 "adds the dependency entry dependencies.rand"),
                ("another target", None,
                 {"crates/m/Cargo.toml": self.M + "\n[target.'cfg(unix)'.dependencies]\nrand = \"0.7\"\n"},
                 "adds the dependency entry target.cfg(unix).dependencies.rand"),
                ("one of two entries naming one package", twice, {"crates/j/Cargo.toml": self.J},
                 "removes the dependency entry dependencies.rand2")):
            with self.subTest(label=label):
                (self.fake / "calls.log").unlink(missing_ok=True)  # each arm reads only its own binary calls
                start = base or self.base
                verdict, reasons = self.scope(start, self.edit(files, base=start))
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(f"full suite: manifest: crates/", reasons)
                self.assertIn(reason, reasons)
                self.assertNotIn("ingest:", reasons)
                self.assertEqual(self.calls(), [])

    def test_features_runs_the_full_suite(self):
        for label, path, text, reason in (
                ("[features]", "crates/m/Cargo.toml", self.M + "\n[features]\nx = []\n", "changes features"),
                ("dependency features", "crates/j/Cargo.toml",
                 self.J.replace('rand = "0.8"', 'rand = { version = "0.8", features = ["small_rng"] }'),
                 "changes features, default-features or optional of dependencies.rand"),
                ("default-features", "crates/j/Cargo.toml",
                 self.J.replace('rand = "0.8"', 'rand = { version = "0.8", default-features = false }'),
                 "of dependencies.rand"),
                ("optional", "crates/j/Cargo.toml",
                 self.J.replace('rand = "0.8"', 'rand = { version = "0.8", optional = true }'),
                 "of dependencies.rand"),
                ("inherited entry gains a local feature", "crates/k/Cargo.toml",
                 self.K.replace("serde = { workspace = true }", 'serde = { workspace = true, features = ["std"] }'),
                 "of dependencies.serde"),
                # a new entry inheriting the workspace's feature list gains features it did not have
                ("new inherited entry", "crates/m/Cargo.toml", self.M + "serde = { workspace = true }\n",
                 "of dev-dependencies.serde"),
                ("target-specific features", "crates/m/Cargo.toml",
                 self.M + '\n[target.\'cfg(unix)\'.dependencies]\nrand = { version = "0.7", features = ["x"] }\n',
                 "of target.cfg(unix).dependencies.rand")):
            with self.subTest(label=label):
                verdict, reasons = self.scope(self.base, self.edit({path: text}))
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(f"full suite: manifest: {path} ", reasons)
                self.assertIn(reason, reasons)
                self.assertNotIn("ingest:", reasons)
                self.assertEqual(self.calls(), [])

    def test_a_target_outside_the_crate_or_with_changed_required_features_runs_the_full_suite(self):
        test_table = '[[test]]\nname = "t"\npath = "tests/t.rs"\n'
        for label, text, reason in (
                ("outside path", self.K.replace(test_table, '[[test]]\nname = "t"\npath = "../j/src/lib.rs"\n'),
                 "gives [[test]] t the path ../j/src/lib.rs, which resolves to crates/j/src/lib.rs, outside the crate"),
                ("nested crate's file", self.K + '\n[[test]]\nname = "s"\npath = "sub/src/lib.rs"\n',
                 "gives [[test]] s the path sub/src/lib.rs, which resolves to crates/k/sub/src/lib.rs"),
                ("required features", self.K.replace(test_table, test_table + 'required-features = ["x"]\n'),
                 "changes the required features of [[test]] t"),
                ("absolute path", self.K + '\n[[bench]]\nname = "b"\npath = "/etc/b.rs"\n',
                 "gives [[bench]] b a path that is not relative")):
            with self.subTest(label=label):
                verdict, reasons = self.scope(self.base, self.edit({"crates/k/Cargo.toml": text}))
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(reason, reasons)

    def test_a_symbolic_link_under_crates_runs_the_full_suite(self):
        # Amendment 2, D3: a link in k naming a file of j. The path rules would admit each change below.
        linked = self.edit({}, links=[("crates/k/tests/link.rs", "../../j/src/lib.rs")])
        self.git("checkout", "-q", "--detach", linked)
        (self.repo / "crates/k/tests/link.rs").unlink()
        removed = self.commit("remove the link")
        for label, base, head in (
                ("a new link", self.base, linked),
                # the closure of j alone would omit k, whose test reads the changed file through the link
                ("an unchanged link whose target changed", linked,
                 self.edit({"crates/j/src/lib.rs": "pub fn g2() {}\n"}, base=linked)),
                ("a link removed at the head", linked, removed),
                ("a target path through a link inside the crate", linked,
                 self.edit({"crates/k/Cargo.toml": self.K + '\n[[test]]\nname = "l"\npath = "tests/link.rs"\n'},
                           base=linked))):
            with self.subTest(label=label):
                (self.fake / "calls.log").unlink(missing_ok=True)  # each arm reads only its own binary calls
                verdict, reasons = self.scope(base, head)
                self.assertEqual(verdict, "full", reasons)
                self.assertRegex(reasons, r"full suite: 1 symbolic link\(s\) under crates/ at [0-9a-f]{40}, "
                                          r"first crates/k/tests/link\.rs")
                self.assertEqual(self.calls(), [])
                self.assertEqual(self.scope(base, head, "--paths-only")[0], "full")
        # control: the same source change with no link in either tree runs its closure
        self.assertEqual(self.scope(self.base, self.edit({"crates/j/src/lib.rs": "pub fn g2() {}\n"}))[0], "j")

    def test_a_new_bench_inside_the_crate_runs_the_crate_closure(self):
        head = self.edit({"crates/k/Cargo.toml": self.K + '\n[[bench]]\nname = "kb"\npath = "benches/kb.rs"\n',
                          "crates/k/benches/kb.rs": "fn main() {}\n"})
        verdict, reasons = self.scope(self.base, head)
        self.assertEqual(verdict, "j k", reasons)
        self.assertIn("changed: crates/k/Cargo.toml -> k (manifest; changed dependency entries name: none)", reasons)
        self.assertEqual(self.ingested()["manifests"]["k/Cargo.toml"], self.K)

    def test_any_other_manifest_difference_runs_the_full_suite(self):
        for label, path, text, reason in (
                ("[package]", "crates/m/Cargo.toml", self.M.replace('version = "0.1.0"', 'version = "0.2.0"'),
                 "manifest: crates/m/Cargo.toml changes package.version, outside the dependency and target tables"),
                ("[package.metadata]", "crates/m/Cargo.toml", self.M + "\n[package.metadata.docs]\nall = true\n",
                 "changes package.metadata"),
                ("[lints]", "crates/m/Cargo.toml", self.M + "\n[lints.rust]\nunsafe_code = \"forbid\"\n",
                 "changes lints"),
                ("workspace manifest", "crates/Cargo.toml", self.TREE["crates/Cargo.toml"] + "resolver = \"2\"\n",
                 "manifest: crates/Cargo.toml"),
                ("a manifest that is not a crate's", "crates/k/tests/fixture/Cargo.toml", "[workspace]\n",
                 "manifest: crates/k/tests/fixture/Cargo.toml is not the manifest of a crate at"),
                ("a new crate", "crates/n/Cargo.toml", '[package]\nname = "n"\n',
                 "manifest: crates/n/Cargo.toml cannot be read at")):
            with self.subTest(label=label):
                verdict, reasons = self.scope(self.base, self.edit({path: text}))
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(reason, reasons)
                self.assertEqual(self.calls(), [])

    def test_a_manifest_another_crate_reads_runs_the_full_suite(self):
        reader = self.edit({"crates/j/tests/manifest.rs": 'const M: &str = include_str!("../../m/Cargo.toml");\n'})
        head = self.edit({"crates/m/Cargo.toml": self.M + '\n[[example]]\nname = "e"\n'}, base=reader)
        verdict, reasons = self.scope(reader, head)
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("crates/m/Cargo.toml is compiled or read by another crate: j (crates/j/tests/manifest.rs:1)",
                      reasons)

    # --- the lockfile (verify-by 3) ---

    def test_a_lockfile_change_to_member_entries_runs_the_members_that_reach_them(self):
        for label, changes, expected in (
                ("a member's dependency list", {"m@0.1.0": ("m", "0.1.0", None, None, ["rand 0.7.0", "serde"])}, "m"),
                ("a nested member's dependency list", {"ksub@0.1.0": ("ksub", "0.1.0", None, None, ["serde"])},
                 "j k ksub")):
            with self.subTest(label=label):
                head = self.edit({"crates/Cargo.lock": self.lock_with(**changes)})
                verdict, reasons = self.scope(self.base, head)
                self.assertEqual(verdict, expected, reasons)
                self.assertIn("lockfile: ", reasons)
                self.assertNotIn("ingest: the base tree", reasons)

    def test_a_lockfile_change_outside_the_workspace_runs_the_full_suite(self):
        for label, changes, reason in (
                # the lockfile records a version, never the features the new version requests of its dependencies
                ("bump one external package", {"rand@0.7.0": ("rand", "0.7.1", REGISTRY, "a71", []),
                                               "m@0.1.0": ("m", "0.1.0", None, None, ["rand 0.7.1"])},
                 "first rand 0.7.0"),
                ("checksum alone", {"serde@1.0.0": ("serde", "1.0.0", REGISTRY, "c2", [])}, "first serde 1.0.0"),
                ("dependency list alone", {"rand@0.8.0": ("rand", "0.8.0", REGISTRY, "a8", ["serde"])},
                 "first rand 0.8.0"),
                ("one of two versions", {"rand@0.7.0": ("rand", "0.7.0", REGISTRY, "a7x", [])}, "first rand 0.7.0"),
                ("a new external entry", {"itoa@1.0.0": ("itoa", "1.0.0", REGISTRY, "i1", []),
                                          "m@0.1.0": ("m", "0.1.0", None, None, ["itoa", "rand 0.7.0"])},
                 "first itoa 1.0.0"),
                ("a removed external entry", {"rand@0.7.0": None, "m@0.1.0": ("m", "0.1.0", None, None, [])},
                 "first rand 0.7.0")):
            with self.subTest(label=label):
                (self.fake / "calls.log").unlink(missing_ok=True)  # each arm reads only its own binary calls
                head = self.edit({"crates/Cargo.lock": self.lock_with(**changes)})
                verdict, reasons = self.scope(self.base, head)
                self.assertEqual(verdict, "full", reasons)
                self.assertIn("full suite: lockfile: crates/Cargo.lock changes ", reasons)
                self.assertIn(f"entries outside the workspace, {reason} ", reasons)
                self.assertEqual(self.calls(), [])

    def test_a_lockfile_header_change_a_parse_failure_or_a_change_reaching_every_member_runs_the_full_suite(self):
        everyone = self.lock_with(**{"ksub@0.1.0": ("ksub", "0.1.0", None, None, ["serde"]),
                                     "m@0.1.0": ("m", "0.1.0", None, None, ["rand 0.7.0", "serde"])})
        for label, text, reason in (
                ("header", lockfile(*self.PACKAGES, version=3), "lockfile: crates/Cargo.lock changes its version header"),
                ("unparseable", self.TREE["crates/Cargo.lock"] + "// changed\n",
                 "lockfile: crates/Cargo.lock does not parse at"),
                ("ambiguous dependency", self.lock_with(**{"m@0.1.0": ("m", "0.1.0", None, None, ["rand"])}),
                 "depends on 'rand', which matches 2 entries"),
                ("every member", everyone, "lockfile: the change reaches every workspace member (4)")):
            with self.subTest(label=label):
                verdict, reasons = self.scope(self.base, self.edit({"crates/Cargo.lock": text}))
                self.assertEqual(verdict, "full", reasons)
                self.assertIn(reason, reasons)
                self.assertEqual(self.calls(), [])

    def test_a_lockfile_a_crate_reads_runs_the_full_suite(self):
        reader = self.edit({"crates/j/tests/lock.rs": 'const L: &str = include_str!("../../Cargo.lock");\n'})
        head = self.edit({"crates/Cargo.lock": self.lock_with(**{"m@0.1.0": ("m", "0.1.0", None, None,
                                                                             ["rand 0.7.0", "serde"])})}, base=reader)
        verdict, reasons = self.scope(reader, head)
        self.assertEqual(verdict, "full", reasons)
        self.assertIn("crates/Cargo.lock is read by a crate: j (crates/j/tests/lock.rs:1)", reasons)

    # --- symbolic links: git stores a link's target text, cargo reads the file the link names ---
    # Each link's target text is itself an admissible change, so only the file mode separates these from "map".

    def test_a_manifest_that_becomes_a_symbolic_link_runs_the_full_suite(self):
        lock = self.lock_with(**{"m@0.1.0": ("m", "0.1.0", None, None, ["rand 0.7.0", "serde"])})
        head = self.edit({"crates/Cargo.lock": lock}, links=[("crates/m/Cargo.toml", self.M + 'serde = "1"\n')])
        self.assertEqual(self.git("ls-tree", head, "crates/m/Cargo.toml").split()[0], "120000")
        verdict, reasons = self.scope(self.base, head)
        self.assertEqual(verdict, "full", reasons)
        self.assertIn(f"full suite: crates/m/Cargo.toml is a symbolic link at {head}", reasons)
        self.assertEqual(self.calls(), [])
        self.assertEqual(self.scope(self.base, head, "--paths-only")[0], "full")

    def test_a_manifest_that_was_a_symbolic_link_runs_the_full_suite(self):
        linked = self.edit({}, links=[("crates/m/Cargo.toml", self.M)])
        lock = self.lock_with(**{"m@0.1.0": ("m", "0.1.0", None, None, ["rand 0.7.0", "serde"])})
        head = self.edit({"crates/m/Cargo.toml": self.M + 'serde = "1"\n', "crates/Cargo.lock": lock}, base=linked)
        self.assertEqual(self.git("ls-tree", head, "crates/m/Cargo.toml").split()[0], "100644")
        verdict, reasons = self.scope(linked, head, "--paths-only")
        self.assertEqual(verdict, "full", reasons)
        self.assertIn(f"full suite: crates/m/Cargo.toml is a symbolic link at {linked}", reasons)

    def test_a_lockfile_that_becomes_a_symbolic_link_runs_the_full_suite(self):
        lock = self.lock_with(**{"rand@0.7.0": ("rand", "0.7.0", REGISTRY, "a7x", [])})
        head = self.edit({}, links=[("crates/Cargo.lock", lock)])
        self.assertEqual(self.git("ls-tree", head, "crates/Cargo.lock").split()[0], "120000")
        verdict, reasons = self.scope(self.base, head)
        self.assertEqual(verdict, "full", reasons)
        self.assertIn(f"full suite: crates/Cargo.lock is a symbolic link at {head}", reasons)
        self.assertEqual(self.calls(), [])
        self.assertEqual(self.scope(self.base, head, "--paths-only")[0], "full")


class ScopeStepTests(ScopeFixture):
    """The Classify job's Scope step: the path rules first, then the binary from main, never a failure."""

    FAKE_GH = """#!/bin/bash
echo "$*" >> "$GH_LOG"
case "$1 $2" in
  "api "*) [ -n "$GH_RUNS" ] || exit 1; printf '%s\\n' $GH_RUNS ;;
  "run download")
    dir="${@: -1}"
    for run in $GH_ARTIFACT_RUNS; do
      if [ "$run" = "$3" ]; then mkdir -p "$dir"; cp "$FAKE_DIR/kkernel" "$FAKE_DIR/graph.json" "$dir/"; exit 0; fi
    done
    exit 1 ;;
  *) exit 1 ;;
esac
"""

    def setUp(self):
        super().setUp()
        self.remote = self.root / "origin.git"
        self.git("init", "--bare", "-q", str(self.remote))
        self.git("remote", "add", "origin", str(self.remote))
        self.git("push", "-q", "origin", "main:refs/heads/main")
        self.bin = self.root / "bin"
        self.bin.mkdir()
        tools = {"gh": self.FAKE_GH, "python3": f'#!/bin/bash\nexec "{sys.executable}" "$@"\n'}
        if shutil.which("timeout") is None:
            tools["timeout"] = '#!/bin/bash\nshift\nexec "$@"\n'
        for name, text in tools.items():
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        self.runner_temp = self.root / "runner-temp"
        self.runner_temp.mkdir()
        self.gh_log = self.root / "gh.log"

    def run_step(self, event_name, head, runs="201 202", artifact_runs="202", extra_env=None,
                 expect_python=False):
        step = indented_block(workflow_text("ci.yml"), "changed-paths", 2).split("- name: Scope\n", 1)[1]
        match = re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", step + "\n")
        self.assertIsNotNone(match)
        output = self.root / "output"
        output.write_text("")
        completed = subprocess.run(
            ["bash", "-c", textwrap.dedent(match.group(1))], cwd=self.repo, text=True, capture_output=True,
            timeout=60, check=False,
            env={**self.env, "PATH": f"{self.bin}:{os.environ['PATH']}", "GITHUB_OUTPUT": str(output),
                 "RUNNER_TEMP": str(self.runner_temp), "EVENT_NAME": event_name, "HEAD_SHA": head,
                 "REPOSITORY": "o/r", "GH_TOKEN": "x", "DEFAULT_BRANCH": "main",
                 "GH_LOG": str(self.gh_log), "GH_RUNS": runs,
                 "GH_ARTIFACT_RUNS": artifact_runs, "FAKE_DIR": str(self.fake), **(extra_env or {})},
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        lines = output.read_text().splitlines()
        if expect_python:
            self.assertEqual(lines.pop(0), "python_only=true")
        self.assertEqual(len(lines), 1, lines)
        self.assertTrue(lines[0].startswith("test_scope="), lines)
        return lines[0].split("=", 1)[1], completed.stdout + completed.stderr

    def gh_calls(self):
        return self.gh_log.read_text().splitlines() if self.gh_log.exists() else []

    def test_python_lane_is_explicit_only_for_pull_requests(self):
        head = self.change("python/pkg/__init__.py")
        self.assertEqual(self.run_step("pull_request", head, expect_python=True)[0], "full")
        for event, ref in (("push", "refs/heads/integration/rollup"), ("push", "refs/heads/main"),
                           ("schedule", "refs/heads/main"), ("workflow_dispatch", "refs/heads/main")):
            with self.subTest(event=event, ref=ref):
                # run_step requires test_scope to be the only output unless expect_python is set.
                base = self.base if event == "push" else ""
                scope, log = self.run_step(event, head, extra_env={"REF": ref, "TESTED_BASE": base})
                self.assertEqual(scope, "full", log)
        self.assertEqual(self.run_step("pull_request", head, extra_env={"DEFAULT_BRANCH": "missing"})[0], "full")
        self.assertEqual(self.gh_calls(), [])

    def test_a_crate_source_pull_request_is_scoped_with_the_binary_from_main(self):
        scope, log = self.run_step("pull_request", self.change("crates/k/src/lib.rs"))
        self.assertEqual(scope, "j k", log)
        self.assertIn("kkernel from main push run 202", log)
        downloads = [call for call in self.gh_calls() if call.startswith("run download")]
        self.assertEqual([call.split()[2] for call in downloads], ["201", "202"])
        self.assertTrue(self.calls(self.runner_temp / "kkernel-main-202"))

    def stacked_pull_request(self):
        self.git("checkout", "-q", "-b", "parent")
        self.write("scripts/ci-docs-only.sh", "#!/bin/bash\necho true\n")
        self.commit("parent changes the documentation classifier")
        self.git("checkout", "-q", "-b", "child")
        self.write("crates/k/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        child = self.commit("child changes Rust")
        self.git("checkout", "-q", "main")
        self.write("docs/default-branch.md", "# Default branch advanced\n")
        self.commit("default branch advances")
        self.git("push", "-q", "origin", "main:refs/heads/main")
        self.git("checkout", "-q", "parent")
        self.git("merge", "-q", "--no-ff", "-m", "merge stacked child", child)
        head = self.git("rev-parse", "HEAD")
        self.assertNotEqual(self.git("merge-base", head, "main"), self.git("rev-parse", "main"))
        return head

    def test_stacked_pull_request_classifier_change_forces_full_scope(self):
        head = self.stacked_pull_request()
        scope, log = self.run_step("pull_request", head)
        self.assertEqual(scope, "full", log)
        self.assertIn("full suite: the change edits a path classifier: scripts/ci-docs-only.sh", log)
        self.assertEqual(self.gh_calls(), [])

    def test_a_manifest_skips_the_binary_lookup(self):
        scope, log = self.run_step("pull_request", self.change("crates/k/src/lib.rs", "crates/k/Cargo.toml"))
        self.assertEqual(scope, "full", log)
        self.assertIn("full suite: manifest: crates/k/Cargo.toml changes features", log)
        self.assertEqual(self.gh_calls(), [])

    def test_pull_request_without_a_fetchable_default_branch_runs_full_scope(self):
        head = self.change("crates/k/src/lib.rs")
        scope, log = self.run_step("pull_request", head, extra_env={"DEFAULT_BRANCH": "missing"})
        self.assertEqual(scope, "full", log)
        self.assertIn("the default branch could not be fetched for classifier comparison", log)
        self.assertEqual(self.gh_calls(), [])

    def test_other_events_are_never_scoped(self):
        head = self.change("crates/k/src/lib.rs")
        for event_name in ("push", "schedule", "workflow_dispatch"):
            with self.subTest(event_name=event_name):
                scope, log = self.run_step(event_name, head)
                self.assertEqual(scope, "full", log)
        self.assertEqual(self.gh_calls(), [])

    def train(self):
        """Two commits after the tested base: k's source, then m's. The pushed head's parent holds only k's change."""
        self.change("crates/k/src/lib.rs")
        self.write("crates/m/src/lib.rs", self.TREE["crates/m/src/lib.rs"] + "// changed\n")
        return self.commit("change crates/m/src/lib.rs")

    def test_an_integration_push_is_scoped_from_the_tested_main_base(self):
        head = self.train()
        scope, log = self.run_step("push", head, extra_env={"REF": "refs/heads/integration/train-1",
                                                            "TESTED_BASE": self.base})
        self.assertEqual(scope, "j k m", log)
        self.assertIn("kkernel from main push run 202", log)

    def test_an_integration_push_without_a_tested_base_runs_the_full_suite(self):
        head = self.train()
        for tested_base in ("", None):
            with self.subTest(tested_base=tested_base):
                extra = {"REF": "refs/heads/integration/train-1"}
                if tested_base is not None:
                    extra["TESTED_BASE"] = tested_base
                scope, log = self.run_step("push", head, extra_env=extra)
                self.assertEqual(scope, "full", log)
                self.assertIn("no fully tested main commit is an ancestor of this push", log)
        self.assertEqual(self.gh_calls(), [])

    # A scope script that scopes every change to crate k and leaves a mark when it runs.
    LENIENT_SCOPE = ("import pathlib, sys\n"
                     "pathlib.Path(__file__).with_name('lenient-ran').write_text(' '.join(sys.argv[1:]))\n"
                     "print('map' if '--paths-only' in sys.argv else 'k')\n")

    def lenient_scope_change(self):
        """Crate k's source and m's, with a scope script that would scope both to k."""
        self.change("crates/k/src/lib.rs")
        self.write("crates/m/src/lib.rs", self.TREE["crates/m/src/lib.rs"] + "// changed\n")
        self.write("scripts/ci-test-scope.py", self.LENIENT_SCOPE)
        return self.commit("a lenient scope script beside crate source")

    def test_a_change_that_edits_a_classifier_runs_the_full_suite_without_running_it(self):
        head = self.lenient_scope_change()
        for event_name, extra in (("pull_request", None),
                                  ("push", {"REF": "refs/heads/integration/train-1", "TESTED_BASE": self.base})):
            with self.subTest(event_name=event_name):
                scope, log = self.run_step(event_name, head, extra_env=extra)
                self.assertEqual(scope, "full", log)
                self.assertIn("full suite: the change edits a path classifier: scripts/ci-test-scope.py\n", log)
                self.assertFalse((self.repo / "scripts" / "lenient-ran").exists(), log)
        self.assertEqual(self.gh_calls(), [])

    def test_a_range_that_cannot_be_compared_counts_as_a_classifier_change(self):
        head = self.train()
        missing = "0" * 40
        scope, log = self.run_step("push", head, extra_env={"REF": "refs/heads/integration/train-1",
                                                            "TESTED_BASE": missing})
        self.assertEqual(scope, "full", log)
        self.assertIn(f"full suite: the path classifiers could not be compared with {missing}\n", log)
        self.assertEqual(self.gh_calls(), [])

    def test_a_main_push_is_never_scoped_even_with_a_tested_base(self):
        head = self.train()
        scope, log = self.run_step("push", head, extra_env={"REF": "refs/heads/main", "TESTED_BASE": self.base})
        self.assertEqual(scope, "full", log)
        self.assertIn("full suite: push runs on refs/heads/main are never scoped", log)
        self.assertEqual(self.gh_calls(), [])

    def test_an_unavailable_binary_runs_the_full_suite(self):
        head = self.change("crates/k/src/lib.rs")
        for runs, artifact_runs in (("", "202"), ("201 202", ""), ("201", "202")):
            with self.subTest(runs=runs, artifact_runs=artifact_runs):
                scope, log = self.run_step("pull_request", head, runs=runs, artifact_runs=artifact_runs)
                self.assertEqual(scope, "full", log)
                self.assertIn("no successful main push run", log)

    def test_a_failing_classifier_runs_the_full_suite(self):
        self.set_graph({**self.GRAPH, "exit": 3})
        scope, log = self.run_step("pull_request", self.change("crates/k/src/lib.rs"))
        self.assertEqual(scope, "full", log)
        (self.repo / "scripts" / "ci-test-scope.py").write_text("import sys\nsys.exit(1)\n")
        scope, log = self.run_step("pull_request", self.commit("broken classifier"))
        self.assertEqual(scope, "full", log)


class BenchTrainScopeTests(ScopeFixture):
    """bench-track.yml on a merge train's push: the train's closure, mapped to the components."""

    COMPONENTS = ("scoring_retrieval", "ann_query", "storage_brain", "packs", "runtime_mcp", "gate_channel_code")

    def setUp(self):
        super().setUp()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        tools = {"gh": ScopeStepTests.FAKE_GH, "python3": f'#!/bin/bash\nexec "{sys.executable}" "$@"\n'}
        if shutil.which("timeout") is None:
            tools["timeout"] = '#!/bin/bash\nshift\nexec "$@"\n'
        for name, text in tools.items():
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        self.runner_temp = self.root / "runner-temp"
        self.runner_temp.mkdir()
        self.gh_log = self.root / "gh.log"

    def step(self, name):
        job = indented_block(indented_block(workflow_text("bench-track.yml"), "jobs", 0), "changes", 2)
        step = job.split(f"- name: {name}\n", 1)[1]
        match = re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", step + "\n")
        self.assertIsNotNone(match)
        return textwrap.dedent(match.group(1))

    def run_script(self, script, env, cwd):
        output = self.root / "output"
        output.write_text("")
        completed = subprocess.run(
            ["bash", "-c", script], cwd=cwd, text=True, capture_output=True, timeout=60, check=False,
            env={**self.env, "PATH": f"{self.bin}:{os.environ['PATH']}", "GITHUB_OUTPUT": str(output), **env},
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        values = dict(line.split("=", 1) for line in output.read_text().splitlines())
        return values, completed.stdout + completed.stderr

    def scope(self, head, main_ref="main", runs="201 202", artifact_runs="202"):
        values, log = self.run_script(self.step("Scope the train"), {
            "RUNNER_TEMP": str(self.runner_temp), "HEAD_SHA": head, "MAIN_REF": main_ref, "REPOSITORY": "o/r",
            "GH_TOKEN": "x", "GH_LOG": str(self.gh_log), "GH_RUNS": runs, "GH_ARTIFACT_RUNS": artifact_runs,
            "FAKE_DIR": str(self.fake)}, self.repo)
        self.assertEqual(list(values), ["test_scope"], log)
        return values["test_scope"], log

    def components(self, train_scope):
        values, log = self.run_script(self.step("Map changed paths to components"), {
            "EVENT_NAME": "push", "BASE_SHA": "", "HEAD_SHA": "", "TRAIN_SCOPE": train_scope}, self.root)
        self.assertEqual(values.pop("selective"), "true", log)
        return {name for name in self.COMPONENTS if values[name] == "true"}

    def gh_calls(self):
        return self.gh_log.read_text().splitlines() if self.gh_log.exists() else []

    def test_a_train_is_scoped_over_its_range_from_the_merge_base_with_main(self):
        scope, log = self.scope(self.change("crates/k/src/lib.rs"))
        self.assertEqual(scope, "j k", log)
        self.assertIn(f"train range: {self.base}..", log)
        self.assertIn("kkernel from main push run 202", log)

    def test_a_train_that_edits_the_scope_classifier_runs_full_scope(self):
        self.git("checkout", "-q", "--detach", self.base)
        self.write("scripts/ci-test-scope.py", ScopeStepTests.LENIENT_SCOPE)
        head = self.commit("edit the scope classifier")
        scope, log = self.scope(head)
        self.assertEqual(scope, "full", log)
        self.assertIn("full suite: the change edits a path classifier: scripts/ci-test-scope.py", log)
        self.assertFalse((self.repo / "scripts" / "lenient-ran").exists(), log)
        self.assertEqual(self.gh_calls(), [])

    def test_a_manifest_in_the_train_selects_every_component_before_any_fetch(self):
        scope, log = self.scope(self.change("crates/k/src/lib.rs", "crates/k/Cargo.toml"))
        self.assertEqual(scope, "full", log)
        self.assertIn("manifest: crates/k/Cargo.toml changes features", log)
        self.assertEqual(self.gh_calls(), [])
        self.assertEqual(self.components(scope), set(self.COMPONENTS))

    def test_every_failure_selects_every_component(self):
        head = self.change("crates/k/src/lib.rs")
        for main_ref, runs, artifact_runs in (("no-such-ref", "201 202", "202"), ("main", "", "202"),
                                              ("main", "201", "202")):
            with self.subTest(main_ref=main_ref, runs=runs):
                scope, log = self.scope(head, main_ref=main_ref, runs=runs, artifact_runs=artifact_runs)
                self.assertEqual(scope, "full", log)
        self.assertEqual(self.components(""), set(self.COMPONENTS))

    def test_the_closure_maps_to_the_components_that_hold_its_crates(self):
        self.assertEqual(self.components("khive-score khive-db khive-runtime"),
                         {"scoring_retrieval", "storage_brain", "runtime_mcp"})
        self.assertEqual(self.components("khive-pack-kg"), {"packs"})
        self.assertEqual(self.components("khive-runtime kkernel"), {"runtime_mcp"})
        self.assertEqual(self.components("khive-channel khive-pack-code"), {"gate_channel_code"})
        self.assertEqual(self.components("khive-changeset khive-wire-protocol"), {"gate_channel_code"})
        self.assertEqual(self.components("khive-types khive-storage"), set())

    def test_the_binary_lookup_is_the_ci_scope_steps_own(self):
        ci = indented_block(workflow_text("ci.yml"), "changed-paths", 2).split("- name: Scope\n", 1)[1]
        ci_run = textwrap.dedent(re.search(r"(?m)^        run: \|\n((?:          .*\n|\n)+)", ci + "\n").group(1))

        def classifier_guard(script):
            lines = script.splitlines()
            function_start = next(
                (i for i, line in enumerate(lines) if line.strip() == "classifiers_changed() {"), None
            )
            self.assertIsNotNone(function_start, "classifier guard function is missing")
            function_end = next(i for i in range(function_start + 1, len(lines)) if lines[i].strip() == "}")
            call_start = next(
                (i for i, line in enumerate(lines)
                 if line.strip() == 'if [[ -n "$base" ]] && classifiers_changed "$classifier_base"; then'),
                None,
            )
            self.assertIsNotNone(call_start, "classifier guard call is missing")
            indent = len(lines[call_start]) - len(lines[call_start].lstrip())
            call_end = next(
                i for i in range(call_start + 1, len(lines)) if lines[i] == " " * indent + "fi"
            )
            return (
                textwrap.dedent("\n".join(lines[function_start:function_end + 1])),
                textwrap.dedent("\n".join(lines[call_start:call_end + 1])),
            )

        self.assertEqual(classifier_guard(self.step("Scope the train")), classifier_guard(ci_run))

        def shared(script):
            lines = script.splitlines()
            start = next(
                i for i, line in enumerate(lines)
                if line.strip() == 'if [[ "$mode" == "map" ]]; then'
            )
            indent = len(lines[start]) - len(lines[start].lstrip())
            end = next(i for i in range(start + 1, len(lines)) if lines[i] == " " * indent + "fi")
            return textwrap.dedent("\n".join(lines[start:end + 1]))

        self.assertEqual(shared(self.step("Scope the train")), shared(ci_run))

    def test_every_benchmarked_crate_is_in_exactly_one_component(self):
        # A component may name a crate whose first benchmark has not landed yet (the component job leaves it out),
        # so the components cover the benchmarked crates rather than equal them. Every name is a workspace package.
        text = workflow_text("bench-track.yml")
        inputs = dict(re.findall(r"(?m)^      component: (\S+)\n      crates: (.+)$", text))
        inputs = {name.replace("-", "_"): sorted(crates.split()) for name, crates in inputs.items()}
        self.assertEqual(sorted(inputs), sorted(self.COMPONENTS))
        table = re.findall(r"(?m)^                ((?:crates/[a-z0-9-]+/\*\|?)+)\)\n                  (\w+)=true$",
                           text)
        table = {flag: sorted(path.split("/")[1] for path in paths.split("|")) for paths, flag in table}
        self.assertEqual(table, inputs, "the path table and the component jobs name different crates")
        packages, benchmarked, _ = BenchmarkInventoryTests.inventory(REPO_ROOT / "crates")
        for name in benchmarked:
            self.assertEqual(packages[name].parent.name, name, packages[name])
        members = [crate for crates in inputs.values() for crate in crates]
        self.assertEqual(len(members), len(set(members)), "a crate is in two components")
        self.assertIn("khive-channel", benchmarked, "the inventory missed a known benchmarked workspace crate")
        self.assertEqual(benchmarked - set(members), set(), "a benchmarked crate is in no component")
        # The train maps a crate to crates/<name>/Cargo.toml, so every member's directory is its package name.
        self.assertEqual({m for m in members if m not in packages or packages[m].parent.name != m}, set(),
                         "a component names a crate that is not a package of that directory name")


class InertDocumentationDataTests(unittest.TestCase):
    """An explicit inert-data exception cannot hide a source reader from CI."""

    DOCS = "docs" + "/"
    DATA = DOCS + "testing/fixture-exclusions.tsv"
    LIST = "scripts/ci-inert-docs-data.txt"

    @classmethod
    def entries(cls, root):
        paths = []
        for number, line in enumerate((root / cls.LIST).read_text().splitlines(), 1):
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            path, marker, reason = line.partition("#")
            path = path.strip()
            parts = pathlib.PurePosixPath(path).parts
            if (not marker or not reason.strip() or not path.startswith(cls.DOCS)
                    or any(part in (".", "..") for part in path.split("/"))
                    or "//" in path or not re.fullmatch(r"[A-Za-z0-9_./-]+", path)
                    or pathlib.PurePosixPath(path).suffix not in (".tsv", ".csv", ".txt")
                    or path in paths or len(parts) < 2):
                raise ValueError(f"invalid inert data entry at line {number}: {path}")
            if not (root / path).is_file() or (root / path).is_symlink():
                raise ValueError(f"inert data is not a regular file: {path}")
            paths.append(path)
        return paths

    @staticmethod
    def path_pieces(line):
        def expand(token):
            brace = re.search(r"\{([^{}]*)\}", token)
            if brace is None:
                return [token]
            return [expanded for arm in brace[1].split(",")
                    for expanded in expand(token[:brace.start()] + arm + token[brace.end():])]

        pieces = []
        for token in re.findall(r"[A-Za-z0-9_.*/?\[\]{},-]+", line):
            candidates = re.split(r"[{},]", token)
            candidates += [part for expanded in expand(token) for part in expanded.split(",")]
            for piece in candidates:
                while piece.startswith(("[", "./", "../", "/")):
                    if piece.startswith("../"):
                        piece = piece[3:]
                    elif piece.startswith("./"):
                        piece = piece[2:]
                    else:
                        piece = piece[1:]
                pieces.append(piece.rstrip("].,"))
        return pieces

    @classmethod
    def permitted_root_line(cls, source, line):
        allowed = {
            "Makefile": {"deno fmt " + cls.DOCS, "deno fmt --check " + cls.DOCS},
            "deno.json": {'"include": ["' + cls.DOCS + '", "README.md", "CLAUDE.md", "AGENTS.md"],'},
            ".github/workflows/ci.yml": {
                "# Pull requests from this repository's `split/` and `" + cls.DOCS + "` branches run",
                "|| startsWith(github.head_ref, '" + cls.DOCS + "'))",
            },
            "scripts/ci.sh": {
                "# Reads Markdown under " + cls.DOCS
                + ", crates/ and scripts/ by content, so the documentation lane must run it.",
            },
        }
        return line.strip() in allowed.get(source, set())

    @classmethod
    def naming_error(cls, source, line, listed):
        target = pathlib.PurePosixPath(listed)
        if target.name in line:
            return "file name"
        directories = {str(parent) for parent in target.parents if len(parent.parts) >= 2}
        for piece in cls.path_pieces(line):
            if piece in (cls.DOCS, cls.DOCS + "*", cls.DOCS + "**"):
                if not cls.permitted_root_line(source, line):
                    return "documentation root"
            if any(piece in (directory, directory + "/", directory + "/*", directory + "/**")
                   for directory in directories):
                return "containing directory"
            segment = piece.rsplit("/", 1)[-1]
            if any(char in segment for char in "*?[") and segment.endswith(target.suffix):
                return "extension pattern"
        return None

    @classmethod
    def inventory_errors(cls, root):
        listed = cls.entries(root)
        tracked = subprocess.run(["git", "ls-files", "-z"], cwd=root, capture_output=True, check=True,
                                 timeout=10).stdout.decode().split("\0")
        errors = []
        for source in tracked:
            # The inventory declares exceptions; it is not a consumer of the data it lists.
            if not source or source == cls.LIST or source.startswith(cls.DOCS) or source.endswith(".md"):
                continue
            for number, line in enumerate((root / source).read_bytes().decode("utf-8", errors="replace").splitlines(), 1):
                for path in listed:
                    reason = cls.naming_error(source, line, path)
                    if reason:
                        errors.append(f"{source}:{number}: {reason} names {path}")
        return errors

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = pathlib.Path(self.temp.name)
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com",
                        GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com")
        self.env.update(NO_AUTO_MAINTENANCE)
        self.git("init", "-q", "-b", "main")
        self.write(self.LIST, self.DATA + " # Historical exclusions, not read by source.\n")
        self.write(self.DATA, "CHANGELOG.md\thistorical exclusion\n")
        self.write("CHANGELOG.md", "# Changes\n")
        self.classifier = self.repo / "scripts/ci-docs-only.sh"
        shutil.copy(REPO_ROOT / "scripts/ci-docs-only.sh", self.classifier)
        (self.repo / "tests").mkdir()
        shutil.copy(REPO_ROOT / "tests/documented_verb_counts.py", self.repo / "tests/documented_verb_counts.py")
        self.base = self.commit("base")

    def git(self, *args):
        return subprocess.run(["git", "-c", "core.hooksPath=" + os.devnull, *args], cwd=self.repo,
                              env=self.env, text=True, capture_output=True, timeout=10, check=True).stdout.strip()

    def write(self, path, text):
        target = self.repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.git("rev-parse", "HEAD")

    def classify_change(self):
        self.write("CHANGELOG.md", "# Changes\n\nA documented change.\n")
        head = self.commit("changelog")
        result = subprocess.run(["bash", str(self.classifier), self.base, head], cwd=self.repo,
                                env=self.env, text=True, capture_output=True, timeout=30, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip(), result.stderr

    def test_listed_changelog_takes_documentation_lane(self):
        verdict, reasons = self.classify_change()
        self.assertEqual(verdict, "true", reasons)
        self.assertIn("documentation only: CHANGELOG.md", reasons)

    def test_inert_list_reader_does_not_execute_checkout_modules(self):
        """A Python stdin reader must not execute import-shadowing modules from the checkout."""
        marker = self.repo / "inert-reader-shadow-imported"
        self.write("re.py", 'with open("inert-reader-shadow-imported", "w") as marker:\n'
                            '    marker.write("checkout module executed\\n")\n')
        source = self.classifier.read_text()
        scanner_call = '    python3 -P "$scanner" --published-markdown "$path" < /dev/null'
        self.assertEqual(source.count(scanner_call), 1)
        # The existing scanner is a separate import site; only the new stdin reader is under test here.
        self.classifier.write_text(source.replace(scanner_call, "    false"))
        self.env.pop("PYTHONPATH", None)
        self.env.pop("PYTHONSAFEPATH", None)
        self.base = self.commit("checkout shadow module and isolated reader")
        verdict, reasons = self.classify_change()
        self.assertFalse(marker.exists(), "the inert-list reader imported the checkout's re.py")
        self.assertEqual(verdict, "true", reasons)
        self.assertIn("documentation only: CHANGELOG.md", reasons)

    def test_unlisted_changelog_takes_full_suite(self):
        self.write(self.LIST, "# No exceptions.\n")
        self.base = self.commit("unlisted")
        verdict, reasons = self.classify_change()
        self.assertEqual(verdict, "false", reasons)
        self.assertIn("named by a non-Markdown file", reasons)

    def test_unreadable_or_malformed_list_takes_full_suite(self):
        malformed = ["missing", self.DATA + "\n", self.DATA + " # \n",
                     "elsewhere/file.tsv # Outside documentation\n",
                     self.DOCS + "testing/../file.tsv # Traversal\n",
                     self.DOCS + "testing/file.json # Wrong extension\n"]
        for content in malformed:
            with self.subTest(content=content):
                if content == "missing":
                    (self.repo / self.LIST).unlink(missing_ok=True)
                else:
                    self.write(self.LIST, content)
                self.base = self.commit("invalid list")
                self.write("CHANGELOG.md", "# Before\n")
                self.base = self.commit("before markdown change")
                verdict, reasons = self.classify_change()
                self.assertEqual(verdict, "false", reasons)
                self.assertIn("cannot read or parse inert documentation data list", reasons)

    def test_inventory_rejects_non_documentation_and_other_extensions(self):
        for path in ("elsewhere/file.tsv", self.DOCS + "testing/file.json"):
            with self.subTest(path=path):
                self.write(path, "data\n")
                self.write(self.LIST, path + " # Invalid location or extension\n")
                with self.assertRaises(ValueError):
                    self.inventory_errors(self.repo)

    def assert_reader_rejected(self, text):
        self.write("scripts/consumer.txt", text + "\n")
        self.git("add", "scripts/consumer.txt")
        errors = self.inventory_errors(self.repo)
        self.assertTrue(any(error.startswith("scripts/consumer.txt:1:") for error in errors), errors)

    def test_inventory_rejects_file_directory_and_extension_readers(self):
        directory = self.DOCS + "testing"
        suffix = pathlib.PurePosixPath(self.DATA).suffix
        for text in (pathlib.PurePosixPath(self.DATA).name, self.DATA, directory, directory + "/",
                     directory + "/*", directory + "/**", "*" + suffix, "?" + suffix,
                     "row[ab]" + suffix, self.DOCS + "**/*" + suffix):
            with self.subTest(text=text):
                self.assert_reader_rejected(text)

    def test_inventory_rejects_root_readers_except_exact_documented_lines(self):
        for text in (self.DOCS, self.DOCS + "*", self.DOCS + "**"):
            with self.subTest(text=text):
                self.assert_reader_rejected(text)
        for source in ("Makefile", "deno.json", ".github/workflows/ci.yml", "scripts/ci.sh"):
            self.assertIsNotNone(self.naming_error(source, "cat " + self.DOCS, self.DATA))
        permitted = {
            "Makefile": ["deno fmt " + self.DOCS, "deno fmt --check " + self.DOCS],
            "deno.json": ['"include": ["' + self.DOCS + '", "README.md", "CLAUDE.md", "AGENTS.md"],'],
            ".github/workflows/ci.yml": [
                "# Pull requests from this repository's `split/` and `" + self.DOCS + "` branches run",
                "|| startsWith(github.head_ref, '" + self.DOCS + "'))"],
            "scripts/ci.sh": ["# Reads Markdown under " + self.DOCS
                              + ", crates/ and scripts/ by content, so the documentation lane must run it."],
        }
        for source, lines in permitted.items():
            for line in lines:
                with self.subTest(source=source, line=line):
                    self.assertIsNone(self.naming_error(source, line, self.DATA))
                    self.assertIsNotNone(self.naming_error("scripts/consumer.txt", line, self.DATA))
                    self.assertIsNotNone(self.naming_error(source, line + " extra", self.DATA))

    def test_inventory_rejects_list_and_variable_path_pieces(self):
        directory = self.DOCS + "testing"
        for text in ("{" + directory + ",elsewhere}", "[" + directory + ",elsewhere]",
                     "elsewhere," + directory, "${ROOT}/" + directory,
                     self.DOCS + "{testing,guide}", "*." + "{tsv,csv}", "[*" + ".tsv,*" + ".csv]",
                     "${ROOT}/*" + ".tsv", "elsewhere,*" + ".tsv"):
            with self.subTest(text=text):
                self.assert_reader_rejected(text)

    def test_inventory_normalizes_relative_and_punctuated_path_pieces(self):
        directory = self.DOCS + "testing"
        for text in ("./" + directory, "../../" + directory, "/" + directory,
                     "[../" + directory + "].", directory + ".", directory + ","):
            with self.subTest(text=text):
                self.assert_reader_rejected(text)

    def test_longer_paths_do_not_name_containing_directories(self):
        for text in ("docs/testing/sibling.csv", self.DOCS + "testing-extra", self.DOCS + "testing/other/file"):
            with self.subTest(text=text):
                self.assertIsNone(self.naming_error("scripts/consumer.txt", text, self.DATA))

    def test_repository_inventory_has_no_source_readers(self):
        self.assertNotEqual(self.entries(REPO_ROOT), [])
        self.assertEqual(self.inventory_errors(REPO_ROOT), [])



class OptionalWorkflowWorkSkipTests(unittest.TestCase):
    """Optional pull-request workflows skip own work/ pull requests and still run on the merged tree."""

    SKIP = ("${{ !(github.event_name == 'pull_request' && startsWith(github.head_ref, 'work/') "
            "&& github.event.pull_request.head.repo.full_name == github.repository) }}")
    JOBS = {
        "bench-pipeline.yml": "pipeline-gate",
        "tz-database-audit.yml": "tz-database-audit",
        "sqlite-capacity.yml": "sqlite-capacity",
        "bench-1m.yml": "ann-ci-gate",
        "bench-track.yml": "changes",
    }
    # Each of these has a pull_request trigger with paths and a push trigger on integration/** with the same paths.
    INTEGRATION_PUSH = ("bench-pipeline.yml", "tz-database-audit.yml", "sqlite-capacity.yml", "bench-1m.yml")

    def evaluate(self, event_name, head_ref, head_repo, repository="ohdearquant/khive"):
        expression = self.SKIP.removeprefix("${{ ").removesuffix(" }}")
        for name, local in {
            "github.event.pull_request.head.repo.full_name": "head_repo",
            "github.event_name": "event_name",
            "github.head_ref": "head_ref",
            "github.repository": "repository",
        }.items():
            expression = expression.replace(name, local)
        expression = expression.replace("!(", "not (").replace("startsWith(", "starts_with(")
        expression = expression.replace("&&", " and ")
        self.assertNotRegex(expression, r"github\.|!", "an unmapped name or operator is left in the expression")

        def starts_with(value, prefix):
            # GitHub's startsWith is case-insensitive and treats null as "".
            return (value or "").lower().startswith(prefix.lower())

        scope = {"starts_with": starts_with, "event_name": event_name, "head_ref": head_ref,
                 "head_repo": head_repo, "repository": repository}
        return eval(expression, {"__builtins__": {}}, scope)

    def trigger(self, text, event):
        return indented_block(indented_block(text, "on", 0), event, 2)

    def paths(self, block):
        return [line.strip() for line in indented_block(block, "paths", 4).splitlines()
                if line.strip().startswith("- ")]

    def test_each_optional_job_carries_the_work_skip(self):
        for workflow, job in self.JOBS.items():
            with self.subTest(workflow=workflow):
                block = indented_block(workflow_text(workflow), job, 2)
                self.assertEqual(re.findall(r"(?m)^    if: (.+)$", block), [self.SKIP])

    def test_the_skip_applies_to_own_work_pull_requests_only(self):
        self.assertFalse(self.evaluate("pull_request", "work/change", "ohdearquant/khive"))
        self.assertFalse(self.evaluate("pull_request", "Work/change", "ohdearquant/khive"))
        for event_name, head_ref, head_repo in (
                ("pull_request", "work/change", "contributor/khive"),
                ("pull_request", "work/change", None),
                ("pull_request", "feature/work/x", "ohdearquant/khive"),
                ("pull_request", "batch/1", "ohdearquant/khive"),
                ("pull_request", "train/combined", "ohdearquant/khive"),
                ("push", "", None), ("workflow_dispatch", "", None)):
            with self.subTest(event_name=event_name, head_ref=head_ref, head_repo=head_repo):
                self.assertTrue(self.evaluate(event_name, head_ref, head_repo))

    def test_skipped_workflows_run_on_integration_pushes_with_their_pull_request_paths(self):
        for workflow in self.INTEGRATION_PUSH:
            with self.subTest(workflow=workflow):
                text = workflow_text(workflow)
                push = self.trigger(text, "push")
                branches = re.search(r"(?m)^    branches: \[(.*)\]$", push)
                self.assertIsNotNone(branches)
                self.assertIn('"integration/**"', branches.group(1))
                self.assertTrue(self.paths(push))
                self.assertEqual(self.paths(push), self.paths(self.trigger(text, "pull_request")))

    def test_bench_track_publishes_from_main_only(self):
        # A merge train's push runs the components of its dependents closure (ADR-206 Amendment 1). The
        # performance ledger is written from main and release tags only, so every step that publishes
        # carries that ref guard, and the e2e job, which the train does not run, excludes integration pushes.
        text = workflow_text("bench-track.yml")
        push = self.trigger(text, "push")
        self.assertEqual(re.findall(r"(?m)^    branches: (.+)$", push), ['["integration/train-*"]'])
        guard = "(github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/tags/v'))"
        for workflow in ("bench-track.yml", "bench-component.yml"):
            steps = re.split(r"(?m)^      - ", workflow_text(workflow))[1:]
            publishing = [step for step in steps if "run: bash scripts/perf/publish_ledger.sh" in step]
            with self.subTest(workflow=workflow):
                self.assertEqual(len(publishing), 1)
                condition = re.search(r"(?m)^        if: (.+)$", publishing[0])
                self.assertIsNotNone(condition)
                self.assertIn(guard, condition.group(1))
        e2e = indented_block(indented_block(text, "jobs", 0), "e2e", 2)
        self.assertIn("!(github.event_name == 'push' && startsWith(github.ref, 'refs/heads/integration/'))", e2e)


class OptionalWorkflowDraftTests(unittest.TestCase):
    """Optional pull-request workflows run nothing on a draft and start when the draft is marked ready."""

    JOBS = {
        "bench-pipeline.yml": "pipeline-gate",
        "tz-database-audit.yml": "tz-database-audit",
        "sqlite-capacity.yml": "sqlite-capacity",
        "bench-1m.yml": "ann-ci-gate",
        "bench-track.yml": "changes",
    }
    TYPES = "types: [opened, synchronize, reopened, ready_for_review]"
    GATE = "github.event_name != 'pull_request' || github.event.pull_request.draft != true"

    def evaluate(self, event_name, draft):
        expression = self.GATE.replace("github.event.pull_request.draft", "draft")
        expression = expression.replace("github.event_name", "event_name").replace("||", " or ")
        expression = expression.replace("true", "True")
        self.assertNotRegex(expression, r"github\.|\||!=\s*true", "an unmapped name or operator is left in the expression")
        return eval(expression, {"__builtins__": {}}, {"event_name": event_name, "draft": draft})

    def test_a_draft_marked_ready_starts_each_optional_workflow(self):
        for workflow in self.JOBS:
            with self.subTest(workflow=workflow):
                pull_request = indented_block(indented_block(workflow_text(workflow), "on", 0), "pull_request", 2)
                self.assertEqual(re.findall(r"(?m)^    (types: .+)$", pull_request), [self.TYPES])

    def test_each_optional_job_needs_the_draft_check(self):
        for workflow, job in self.JOBS.items():
            with self.subTest(workflow=workflow):
                jobs = indented_block(workflow_text(workflow), "jobs", 0)
                check = indented_block(jobs, "draft", 2)
                self.assertEqual(re.findall(r"(?m)^    if: (.+)$", check), [self.GATE])
                self.assertEqual(re.findall(r"(?m)^    needs: (.+)$", indented_block(jobs, job, 2)), ["draft"])

    def test_the_draft_check_skips_drafts_only(self):
        self.assertFalse(self.evaluate("pull_request", True))
        for event_name, draft in (("pull_request", False), ("push", None), ("schedule", None),
                                  ("workflow_dispatch", None)):
            with self.subTest(event_name=event_name, draft=draft):
                self.assertTrue(self.evaluate(event_name, draft))


class PipelineGateCacheTests(unittest.TestCase):
    """A pull request run can restore only a cache saved by its own ref or by main, so the pipeline gate saves
    from main alone and main pushes run it; without that every run builds from cold against the time limit."""

    def test_main_pushes_run_the_gate_and_only_main_saves_its_cache(self):
        text = workflow_text("bench-pipeline.yml")
        push = indented_block(indented_block(text, "on", 0), "push", 2)
        branches = re.search(r"(?m)^    branches: \[(.*)\]$", push)
        self.assertIsNotNone(branches)
        self.assertIn('"main"', branches.group(1))
        job = indented_block(indented_block(text, "jobs", 0), "pipeline-gate", 2)
        caches = [step for step in re.split(r"(?m)^      - ", job)[1:] if step.startswith("uses: Swatinem/rust-cache@")]
        self.assertEqual(len(caches), 1)
        self.assertEqual(re.findall(r"(?m)^          save-if: (.+)$", caches[0]),
                         ["${{ github.ref == 'refs/heads/main' }}"])
        self.assertEqual(re.findall(r"(?m)^    timeout-minutes: (.+)$", job), ["25"])


class BenchmarkInventoryTests(unittest.TestCase):
    @staticmethod
    @functools.cache
    def inventory(workspace: pathlib.Path) -> tuple[dict[str, pathlib.Path], set[str], list[str]]:
        """Discover the workflow's Cargo targets once, without resolving or building dependencies."""
        import tomllib

        result = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
            cwd=workspace, capture_output=True, text=True, timeout=60, check=True,
        )
        packages, benchmarked, offenders = {}, set(), []
        library_kinds = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
        for package in json.loads(result.stdout)["packages"]:
            name = package["name"]
            manifest = pathlib.Path(package["manifest_path"])
            packages[name] = manifest
            kinds = {kind for target in package["targets"] for kind in target["kind"]}
            if "bench" not in kinds:
                continue
            benchmarked.add(name)
            # Metadata decides whether a library exists, including autolib=false and custom paths.
            # It does not expose the library's `bench` flag, so read only that setting from TOML.
            if kinds & library_kinds:
                data = tomllib.loads(manifest.read_text())
                if data.get("lib", {}).get("bench", True) is not False:
                    offenders.append(name)
        return packages, benchmarked, sorted(offenders)

    def test_benchmark_inventory_uses_cargo_target_discovery(self):
        # Real manifests exercise Cargo's discovery rather than hard-coding metadata-shaped answers.
        cases = {
            "nested-default": ("", "", ["src/lib.rs", "benches/nested/main.rs"]),
            "disabled-lib": ('autolib = false\n', "",
                             ["src/lib.rs", "src/main.rs", "benches/flat.rs"]),
            "explicit-lib": ('autolib = false\n', '[lib]\npath = "library/entry.rs"\nbench = false\n',
                             ["library/entry.rs", "benches/nested/main.rs"]),
            "plain-lib": ("", "", ["src/lib.rs"]),
            "disabled-benches": ('autobenches = false\n', "",
                                 ["src/lib.rs", "benches/decoy.rs", "benches/nested/main.rs"]),
            "explicit-bench": ('autobenches = false\n',
                               '[lib]\nbench = false\n[[bench]]\nname = "manual"\n'
                               'path = "perf/main.rs"\nharness = false\n',
                               ["src/lib.rs", "perf/main.rs"]),
            "rlib-default": ("", '[lib]\ncrate-type = ["rlib"]\n',
                             ["src/lib.rs", "benches/flat.rs"]),
            "library-example": ('autolib = false\n',
                                '[[example]]\nname = "demo"\ncrate-type = ["lib"]\n',
                                ["src/main.rs", "examples/demo.rs", "benches/flat.rs"]),
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "Cargo.toml").write_text(
                '[workspace]\nresolver = "2"\nmembers = ' + json.dumps(list(cases)) + '\n')
            for name, (settings, targets, files) in cases.items():
                package = root / name
                package.mkdir()
                (package / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
                    + settings + targets)
                for file in files:
                    path = package / file
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("fn main() {}\n")
            packages, benchmarked, offenders = self.inventory(root)
            self.assertEqual(set(packages), set(cases))
            self.assertEqual(benchmarked, {
                "nested-default", "disabled-lib", "explicit-lib", "explicit-bench",
                "rlib-default", "library-example",
            })
            self.assertEqual(offenders, ["nested-default", "rlib-default"])


class NoDefaultFeaturesPlacementTests(unittest.TestCase):
    """The no-default-features Clippy build runs beside the test shards, on every OS the full suite uses."""

    STEP = "No-default-features check"

    def setUp(self):
        self.workflow = workflow_text("ci.yml")
        self.ci = indented_block(self.workflow, "ci", 2)
        self.clippy = indented_block(self.workflow, "clippy-checks", 2)

    def test_no_test_shard_runs_the_check(self):
        self.assertIn("- name: Workspace tests (nextest shard", self.ci, "the ci job was read")
        self.assertNotIn("ci.sh no-default-features", self.ci)

    def test_lint_and_stub_guard_run_after_the_pristine_scan(self):
        gate = indented_block(self.workflow, "ci-gate", 2)
        scan = "run: ../scripts/ci.sh no-stubs-scan"
        for name, job in (("ci", self.ci), ("clippy-checks", self.clippy)):
            self.assertIn(f"- {name}", mapping_entries(indented_block(gate, "needs", 4)))
            self.assertIn("- name: No-stub placeholder scan (before any cargo)\n        " + scan, job)
        self.assertLess(self.ci.index(scan), self.ci.index("run: ../scripts/ci.sh lockfile"))
        self.assertIn("components: rustfmt, clippy", self.clippy)
        self.assertIn("deno-version: v2.x", self.clippy)
        steps = re.split(r"(?m)^      - ", indented_block(self.clippy, "steps", 4))
        commands = ("run: ../scripts/ci.sh lint", "run: ../scripts/ci.sh no-stubs")
        for command in commands:
            self.assertEqual(self.workflow.count(command + "\n"), 1, command)
        ordered = ("uses: dtolnay/rust-toolchain@1.95.0", scan, "uses: denoland/setup-deno@v2",
                   "uses: astral-sh/setup-uv@v5", *commands, "run: ../scripts/ci.sh forward-deployed")
        previous = -1
        for command in ordered:
            matches = [i for i, step in enumerate(steps) if command in mapping_entries(step)]
            self.assertEqual(len(matches), 1, command)
            index = matches[0]
            self.assertGreater(index, previous, command)
            self.assertNotRegex(steps[index], r"(?m)^\s*if:")
            previous = index

    def test_the_clippy_job_runs_the_check_on_each_of_its_systems(self):
        step = step_block(self.clippy, self.STEP)
        self.assertIn("run: ../scripts/ci.sh no-default-features", step)
        self.assertNotIn("if:", step)
        self.assertIn('\'["ubuntu-26.04","macos-26"]\'', self.clippy)
        self.assertEqual(self.workflow.count("ci.sh no-default-features"), 1)


if __name__ == "__main__":
    unittest.main()
