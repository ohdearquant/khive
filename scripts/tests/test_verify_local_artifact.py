#!/usr/bin/env python3
"""Regression tests for the pre-install local build verification gate."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
import tomllib
import unittest


REPO_ROOT = Path(__file__).resolve().parents[2]
BUILD_SCRIPT = REPO_ROOT / "scripts" / "build_local_artifact.py"
VERIFY_SCRIPT = REPO_ROOT / "scripts" / "verify_local_artifact.py"
MAKEFILE = REPO_ROOT / "Makefile"
CI_SCRIPT = REPO_ROOT / "scripts" / "ci.sh"
TEST_PACKS = "kg,workspace,formal"


def canonical_json(payload: object) -> str:
    return json.dumps(payload, sort_keys=True, separators=(",", ":")) + "\n"


def write_build_receipt(
    path: Path, artifact: Path, *, build_id: str = "a" * 32
) -> None:
    path.write_text(
        canonical_json(
            {
                "artifact": str(artifact.resolve()),
                "build_id": build_id,
                "schema": 1,
                "sha256": hashlib.sha256(artifact.read_bytes()).hexdigest(),
            }
        ),
        encoding="utf-8",
    )


def daemon_stand_in(directory: Path, seconds: int) -> list[str]:
    """Make `directory` holding a `kkernel` stand-in; return argv running it `seconds`.

    Runs the stand-in once as a probe and may re-point it, since the recipe stops
    only a process named like the installed binary. Raises naming the probe if not.
    """
    # A symlink to `sleep` keeps the name wherever `sleep` runs under another
    # name (BSD, GNU). A multicall `sleep` (uutils) refuses, and there the
    # symlink points at this interpreter. That fallback cannot serve macOS: a
    # framework Python re-executes itself, so `ps -o comm=` reports `Python`.
    directory.mkdir()
    stand_in = directory / "kkernel"
    sleep_bin = shutil.which("sleep")
    if sleep_bin is None:
        raise AssertionError("no sleep binary on PATH")
    stand_in.symlink_to(sleep_bin)
    try:
        probe = subprocess.run(
            [str(stand_in), "0"], capture_output=True, text=True, timeout=10
        )
    except subprocess.TimeoutExpired as exc:
        raise AssertionError(
            f"the probe `kkernel 0` (a symlink to `sleep`) ran past {exc.timeout}s"
        ) from exc
    if probe.returncode == 0:
        return [str(stand_in), str(seconds)]
    reason = (
        f"`sleep` refused to run as kkernel (rc {probe.returncode}): "
        f"{probe.stderr.strip()}"
    )
    if sys.platform == "darwin":
        raise AssertionError(reason)
    print(f"{reason}; the stand-in runs this interpreter", file=sys.stderr)
    stand_in.unlink()
    stand_in.symlink_to(sys.executable)
    return [str(stand_in), "-c", f"import time; time.sleep({seconds})"]


FAKE_ARTIFACT = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import select
import sys
import time

def read_message():
    raw = bytearray()
    while True:
        chunk = os.read(sys.stdin.fileno(), 1)
        if not chunk:
            return None
        if chunk == b"\n":
            break
        raw.extend(chunk)
    return json.loads(raw.decode("utf-8"))

mode = os.environ.get("FAKE_MODE", "ok")
record = os.environ.get("FAKE_RECORD")
config_path = Path(sys.argv[5]) if len(sys.argv) > 5 else Path("missing")
if record:
    Path(record).write_text(json.dumps({
        "args": sys.argv[1:],
        "cwd": os.getcwd(),
        "home": os.environ.get("HOME"),
        "config": os.environ.get("KHIVE_CONFIG"),
        "config_was_file": config_path.is_file(),
        "config_text": config_path.read_text() if config_path.is_file() else None,
        "db": os.environ.get("KHIVE_DB"),
        "log": os.environ.get("KHIVE_LOG"),
        "no_daemon": os.environ.get("KHIVE_NO_DAEMON"),
        "no_embed": os.environ.get("KHIVE_NO_EMBED"),
        "packs": os.environ.get("KHIVE_PACKS"),
        "leak": os.environ.get("KHIVE_LEAK_SENTINEL"),
    }))

expected_shape = (
    len(sys.argv) == 9
    and sys.argv[1:5] == ["mcp", "--db", ":memory:", "--config"]
    and sys.argv[6:] == ["--no-embed", "--log", "error"]
    and config_path.is_file()
    and Path(os.environ["HOME"]).resolve() == Path.cwd().resolve()
    and os.environ.get("KHIVE_CONFIG") == str(config_path)
    and os.environ.get("KHIVE_DB") == ":memory:"
    and os.environ.get("KHIVE_NO_DAEMON") == "1"
    and os.environ.get("KHIVE_NO_EMBED") == "1"
    and os.environ.get("KHIVE_LEAK_SENTINEL") is None
)
if not expected_shape:
    print("probe was not isolated or did not use the expected CLI shape", file=sys.stderr)
    raise SystemExit(19)
if mode == "error":
    print("synthetic probe failure", file=sys.stderr)
    raise SystemExit(7)
if mode == "timeout":
    time.sleep(2)
if mode == "mutate":
    with Path(__file__).open("a", encoding="utf-8") as handle:
        handle.write("\n# mutation during probe\n")

initialize = read_message()
expected_initialize = (
    isinstance(initialize, dict)
    and initialize.get("jsonrpc") == "2.0"
    and initialize.get("id") == 1
    and initialize.get("method") == "initialize"
    and initialize.get("params", {}).get("protocolVersion") == "2024-11-05"
)
if not expected_initialize:
    print("probe did not send a valid initialize request", file=sys.stderr)
    raise SystemExit(20)

init_failure_modes = {
    "init-error",
    "init-missing",
    "init-malformed-json",
    "init-malformed-shape",
}
if mode not in init_failure_modes and select.select(
    [sys.stdin.fileno()], [], [], 0
)[0]:
    print("probe sent messages before initialize completed", file=sys.stderr)
    raise SystemExit(21)

if mode == "split-timeout":
    time.sleep(0.3)
if mode == "init-error":
    print(json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "error": {"code": -32000, "message": "synthetic initialize failure"},
    }), flush=True)
elif mode == "init-missing":
    pass
elif mode == "init-malformed-json":
    print("not-json", flush=True)
elif mode == "init-malformed-shape":
    print(json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"serverInfo": {"name": "khive-mcp", "version": "fixture"}},
    }), flush=True)
else:
    print(json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "khive-mcp", "version": "fixture"},
        },
    }), flush=True)

initialized = read_message()
tools_call = read_message()
expected_requests = (
    isinstance(initialized, dict)
    and initialized.get("method") == "notifications/initialized"
    and isinstance(tools_call, dict)
    and tools_call.get("id") == 2
    and tools_call.get("method") == "tools/call"
    and tools_call.get("params", {}).get("name") == "request"
    and tools_call.get("params", {}).get("arguments")
    == {"ops": "verbs()", "format": "json"}
)
if not expected_requests:
    print("probe did not use the expected MCP request sequence", file=sys.stderr)
    raise SystemExit(22)
if mode == "malformed":
    print("not-json", flush=True)
    raise SystemExit(0)
if mode == "split-timeout":
    time.sleep(0.3)

packs = os.environ["KHIVE_PACKS"].split(",")
total = 2 if mode == "low" else 3
pack_counts = {pack: 0 for pack in packs}
pack_counts[packs[0]] = total
if mode == "missing-pack":
    del pack_counts[packs[-1]]
if mode == "count-mismatch":
    pack_counts[packs[0]] += 1
verbs = [
    {"verb": f"{packs[0]}.verb-{index}", "pack": packs[0]}
    for index in range(total)
]
if mode == "missing-verb":
    del verbs[0]["verb"]
if mode == "blank-verb":
    verbs[0]["verb"] = "   "
if mode == "duplicate-verb":
    verbs[1]["verb"] = verbs[0]["verb"]
    verbs[1]["pack"] = packs[1]
    pack_counts[packs[0]] -= 1
    pack_counts[packs[1]] = 1
if mode == "whitespace-pack":
    pack_counts[packs[0]] = 0
    pack_counts["   "] = total
    for verb in verbs:
        verb["pack"] = "   "
if mode == "padded-verb":
    verbs[0]["verb"] = f" {verbs[0]['verb']} "
probe_payload = {
    "results": [{
        "ok": mode != "unsuccessful",
        "tool": "verbs",
        "result": {"verbs": verbs, "total": total, "pack_counts": pack_counts},
    }]
}
if mode == "mixed-result-error":
    probe_payload["results"][0]["error"] = "synthetic error alongside result"
content = [{"type": "text", "text": json.dumps(probe_payload)}]
if mode == "extra-content":
    content.append({"type": "image", "data": "AA==", "mimeType": "image/png"})
if mode == "malformed-extra-content":
    content.append({"unexpected": True})
print(json.dumps({
    "jsonrpc": "2.0",
    "id": 2,
    "result": {
        "content": content,
        "isError": False,
    },
}), flush=True)
"""


FAKE_CARGO = r"""#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys

mode = os.environ.get("FAKE_CARGO_MODE", "ok")
artifact = os.environ.get("FAKE_CARGO_ARTIFACT")
record = os.environ.get("FAKE_CARGO_RECORD")
if record:
    Path(record).write_text(json.dumps(sys.argv[1:]))
if mode == "error":
    raise SystemExit(7)
if mode == "malformed":
    print("not-json")
    raise SystemExit(0)
if mode != "missing":
    print(json.dumps({
        "reason": "compiler-artifact",
        "target": {"name": "kkernel", "kind": ["lib"]},
        "executable": None,
    }))
    print(json.dumps({
        "reason": "compiler-artifact",
        "target": {"name": "kkernel", "kind": ["bin"]},
        "executable": artifact,
    }))
if mode == "duplicate-event":
    print(json.dumps({
        "reason": "compiler-artifact",
        "target": {"name": "kkernel", "kind": ["bin"]},
        "executable": artifact,
    }))
if mode == "multiple":
    print(json.dumps({
        "reason": "compiler-artifact",
        "target": {"name": "kkernel", "kind": ["bin"]},
        "executable": artifact + ".other",
    }))
print(json.dumps({"reason": "build-finished", "success": True}))
"""


class VerifyLocalArtifactTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.artifact = self.root / "kkernel"
        self.artifact.write_text(textwrap.dedent(FAKE_ARTIFACT), encoding="utf-8")
        self.artifact.chmod(0o755)
        self.stamp = self.root / "kkernel.verified"
        self.record = self.root / "record.json"

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def run_probe(
        self,
        mode: str = "ok",
        *,
        minimum: int = 3,
        timeout: float = 5.0,
    ) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment.update(
            {
                "FAKE_MODE": mode,
                "FAKE_RECORD": str(self.record),
                "KHIVE_LEAK_SENTINEL": "must-be-cleared",
            }
        )
        return subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--artifact",
                str(self.artifact),
                "--packs",
                TEST_PACKS,
                "--min-verbs",
                str(minimum),
                "--stamp",
                str(self.stamp),
                "--timeout-seconds",
                str(timeout),
            ],
            cwd=REPO_ROOT,
            env=environment,
            capture_output=True,
            text=True,
            check=False,
        )

    def run_receipt_probe(
        self, receipt: Path, stamp: Path
    ) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment.update(
            {
                "FAKE_MODE": "ok",
                "FAKE_RECORD": str(self.record),
            }
        )
        return subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--build-receipt",
                str(receipt),
                "--packs",
                TEST_PACKS,
                "--min-verbs",
                "3",
                "--stamp",
                str(stamp),
                "--timeout-seconds",
                "5",
            ],
            cwd=REPO_ROOT,
            env=environment,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_success_records_exact_artifact_hash_and_isolated_probe(self) -> None:
        completed = self.run_probe()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        stamp = json.loads(self.stamp.read_text(encoding="utf-8"))
        self.assertEqual(
            stamp["sha256"],
            hashlib.sha256(self.artifact.read_bytes()).hexdigest(),
        )
        self.assertEqual(stamp["artifact"], str(self.artifact.resolve()))
        self.assertEqual(stamp["verb_count"], 3)
        self.assertIsNone(stamp["build_id"])
        self.assertEqual(
            self.stamp.read_text(encoding="utf-8"), canonical_json(stamp)
        )

        record = json.loads(self.record.read_text(encoding="utf-8"))
        self.assertEqual(record["packs"], TEST_PACKS)
        self.assertEqual(record["db"], ":memory:")
        self.assertEqual(record["no_daemon"], "1")
        self.assertEqual(record["no_embed"], "1")
        self.assertTrue(record["config_was_file"])
        self.assertEqual(Path(record["home"]).resolve(), Path(record["cwd"]).resolve())
        self.assertIsNone(record["leak"])

    def test_isolated_config_declares_the_telemetry_default_carrier(self) -> None:
        # The telemetry pack refuses to register without a declared default
        # carrier, so an empty probe config fails every build that links it.
        completed = self.run_probe()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        record = json.loads(self.record.read_text(encoding="utf-8"))
        self.assertEqual(
            tomllib.loads(record["config_text"]),
            {"telemetry": {"default_carrier": "ephemeral"}},
        )

    def test_startup_refusal_reports_the_artifact_stderr(self) -> None:
        # The fake exits before answering initialize, as a binary that refuses
        # its configuration does; the reason it printed must reach the caller.
        completed = self.run_probe("error")
        self.assertNotEqual(completed.returncode, 0, completed.stdout)
        self.assertIn("artifact stderr: synthetic probe failure", completed.stderr)
        self.assertFalse(self.stamp.exists())

    def test_every_probe_or_contract_failure_removes_stale_stamp(self) -> None:
        for mode in (
            "low",
            "missing-pack",
            "count-mismatch",
            "malformed",
            "unsuccessful",
            "error",
        ):
            with self.subTest(mode=mode):
                self.stamp.write_text("stale 999\n", encoding="utf-8")
                completed = self.run_probe(mode)
                self.assertNotEqual(completed.returncode, 0, completed.stdout)
                self.assertFalse(self.stamp.exists())

    def test_initialize_failure_missing_and_malformed_responses_fail_closed(self) -> None:
        cases = (
            ("init-error", "initialize returned an MCP error", 5.0),
            ("init-missing", "timed out", 0.2),
            ("init-malformed-json", "invalid JSON for initialize", 5.0),
            ("init-malformed-shape", "invalid protocolVersion", 5.0),
        )
        for mode, expected, timeout in cases:
            with self.subTest(mode=mode):
                self.stamp.write_text("stale 999\n", encoding="utf-8")
                completed = self.run_probe(mode, timeout=timeout)
                self.assertNotEqual(completed.returncode, 0, completed.stdout)
                self.assertIn(expected, completed.stderr)
                self.assertFalse(self.stamp.exists())

    def test_catalog_requires_nonblank_globally_unique_verb_names(self) -> None:
        cases = (
            ("missing-verb", "does not name an exact nonblank verb"),
            ("blank-verb", "does not name an exact nonblank verb"),
            ("duplicate-verb", "contains duplicate verb"),
        )
        for mode, expected in cases:
            with self.subTest(mode=mode):
                self.stamp.write_text("stale 999\n", encoding="utf-8")
                completed = self.run_probe(mode)
                self.assertNotEqual(completed.returncode, 0, completed.stdout)
                self.assertIn(expected, completed.stderr)
                self.assertFalse(self.stamp.exists())

    def test_mixed_success_error_operation_shape_fails_closed(self) -> None:
        self.stamp.write_text("stale 999\n", encoding="utf-8")
        completed = self.run_probe("mixed-result-error")
        self.assertNotEqual(completed.returncode, 0, completed.stdout)
        self.assertIn("invalid result/error shape", completed.stderr)
        self.assertFalse(self.stamp.exists())

    def test_extra_or_malformed_mcp_content_blocks_fail_closed(self) -> None:
        for mode in ("extra-content", "malformed-extra-content"):
            with self.subTest(mode=mode):
                self.stamp.write_text("stale 999\n", encoding="utf-8")
                completed = self.run_probe(mode)
                self.assertNotEqual(completed.returncode, 0, completed.stdout)
                self.assertIn("exactly one text content block", completed.stderr)
                self.assertFalse(self.stamp.exists())

    def test_pack_and_verb_names_use_exact_nonblank_vocabulary(self) -> None:
        cases = (
            ("whitespace-pack", "invalid pack name"),
            ("padded-verb", "exact nonblank verb"),
        )
        for mode, expected in cases:
            with self.subTest(mode=mode):
                self.stamp.write_text("stale 999\n", encoding="utf-8")
                completed = self.run_probe(mode)
                self.assertNotEqual(completed.returncode, 0, completed.stdout)
                self.assertIn(expected, completed.stderr)
                self.assertFalse(self.stamp.exists())

    def test_timeout_is_a_failure_and_removes_stale_stamp(self) -> None:
        self.stamp.write_text("stale 999\n", encoding="utf-8")
        completed = self.run_probe("timeout", timeout=0.1)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("timed out", completed.stderr)
        self.assertFalse(self.stamp.exists())

    def test_timeout_is_one_absolute_handshake_deadline(self) -> None:
        completed = self.run_probe("split-timeout", timeout=0.45)
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("timed out", completed.stderr)
        self.assertFalse(self.stamp.exists())

    def test_artifact_mutation_during_probe_fails_closed(self) -> None:
        completed = self.run_probe("mutate")
        self.assertNotEqual(completed.returncode, 0)
        self.assertIn("changed while", completed.stderr)
        self.assertFalse(self.stamp.exists())

    def test_missing_or_non_executable_artifacts_fail_closed(self) -> None:
        self.artifact.unlink()
        missing = self.run_probe()
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("missing", missing.stderr)

        self.artifact.write_text("not executable", encoding="utf-8")
        self.artifact.chmod(0o644)
        non_executable = self.run_probe()
        self.assertNotEqual(non_executable.returncode, 0)
        self.assertIn("not executable", non_executable.stderr)

    def test_stamp_is_restricted_to_the_artifact_sidecar(self) -> None:
        protected = self.root / "unrelated"
        protected.write_text("keep", encoding="utf-8")
        completed = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--artifact",
                str(self.artifact),
                "--packs",
                TEST_PACKS,
                "--min-verbs",
                "3",
                "--stamp",
                str(protected),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(completed.returncode, 0)
        self.assertEqual(protected.read_text(encoding="utf-8"), "keep")

    def test_build_receipt_binds_probe_stamp_and_install_fields(self) -> None:
        artifact_with_spaces = self.root / "kkernel with ' quote"
        self.artifact.rename(artifact_with_spaces)
        self.artifact = artifact_with_spaces
        receipt = self.root / "build.json"
        stamp = self.root / "build.json.verified"
        write_build_receipt(receipt, self.artifact)

        completed = self.run_receipt_probe(receipt, stamp)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        stamp_payload = json.loads(stamp.read_text(encoding="utf-8"))
        self.assertEqual(stamp_payload["build_id"], "a" * 32)
        self.assertEqual(stamp_payload["artifact"], str(self.artifact.resolve()))

        inspected = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--build-receipt",
                str(receipt),
                "--inspect-stamp",
                str(stamp),
                "--min-verbs",
                "3",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(inspected.returncode, 0, inspected.stderr)
        round_trip = subprocess.run(
            [
                "/bin/sh",
                "-c",
                'eval "$1"; printf "%s\\n%s\\n%s\\n" "$SRC" "$VERIFIED_SHA256" "$VERIFIED_VERBS"',
                "sh",
                inspected.stdout,
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(round_trip.returncode, 0, round_trip.stderr)
        fields = round_trip.stdout.splitlines()
        self.assertEqual(fields[0], str(self.artifact.resolve()))
        self.assertEqual(
            fields[1], hashlib.sha256(self.artifact.read_bytes()).hexdigest()
        )
        self.assertEqual(fields[2], "3")

        write_build_receipt(receipt, self.artifact, build_id="b" * 32)
        stale = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--build-receipt",
                str(receipt),
                "--inspect-stamp",
                str(stamp),
                "--min-verbs",
                "3",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(stale.returncode, 0)
        self.assertIn("current Cargo build", stale.stderr)

    def test_stamp_count_is_canonical_bounded_and_never_shell_parsed(self) -> None:
        receipt = self.root / "build.json"
        stamp = self.root / "build.json.verified"
        write_build_receipt(receipt, self.artifact)
        completed = self.run_receipt_probe(receipt, stamp)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        valid_payload = json.loads(stamp.read_text(encoding="utf-8"))

        cases = (
            (10**100, "bounded verb count"),
            ("000003", "bounded verb count"),
            (True, "bounded verb count"),
        )
        for verb_count, expected in cases:
            with self.subTest(verb_count=verb_count):
                payload = {**valid_payload, "verb_count": verb_count}
                stamp.write_text(canonical_json(payload), encoding="utf-8")
                inspected = subprocess.run(
                    [
                        sys.executable,
                        str(VERIFY_SCRIPT),
                        "--build-receipt",
                        str(receipt),
                        "--inspect-stamp",
                        str(stamp),
                        "--min-verbs",
                        "3",
                    ],
                    cwd=REPO_ROOT,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertNotEqual(inspected.returncode, 0)
                self.assertIn(expected, inspected.stderr)

        stamp.write_text(json.dumps(valid_payload, indent=2), encoding="utf-8")
        noncanonical = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--build-receipt",
                str(receipt),
                "--inspect-stamp",
                str(stamp),
                "--min-verbs",
                "3",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(noncanonical.returncode, 0)
        self.assertIn("canonical JSON", noncanonical.stderr)

    def test_receipt_hash_closes_build_verify_and_verify_install_windows(self) -> None:
        receipt = self.root / "build.json"
        stamp = self.root / "build.json.verified"
        write_build_receipt(receipt, self.artifact)
        self.artifact.write_text("changed after Cargo", encoding="utf-8")
        stamp.write_text("stale", encoding="utf-8")
        before_probe = self.run_receipt_probe(receipt, stamp)
        self.assertNotEqual(before_probe.returncode, 0)
        self.assertIn("changed after Cargo", before_probe.stderr)
        self.assertFalse(stamp.exists())

        self.artifact.write_text(textwrap.dedent(FAKE_ARTIFACT), encoding="utf-8")
        self.artifact.chmod(0o755)
        write_build_receipt(receipt, self.artifact)
        verified = self.run_receipt_probe(receipt, stamp)
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.artifact.write_text("changed before install", encoding="utf-8")
        inspected = subprocess.run(
            [
                sys.executable,
                str(VERIFY_SCRIPT),
                "--build-receipt",
                str(receipt),
                "--inspect-stamp",
                str(stamp),
                "--min-verbs",
                "3",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(inspected.returncode, 0)
        self.assertIn("no longer matches", inspected.stderr)

    def test_timeout_must_be_finite(self) -> None:
        for timeout in ("nan", "inf", "-inf"):
            with self.subTest(timeout=timeout):
                completed = subprocess.run(
                    [
                        sys.executable,
                        str(VERIFY_SCRIPT),
                        "--artifact",
                        str(self.artifact),
                        "--packs",
                        TEST_PACKS,
                        "--min-verbs",
                        "3",
                        f"--timeout-seconds={timeout}",
                    ],
                    cwd=REPO_ROOT,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(completed.returncode, 2)
                self.assertIn("finite number greater than 0", completed.stderr)


class BuildLocalArtifactTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.fake_cargo = self.root / "fake cargo"
        self.fake_cargo.write_text(textwrap.dedent(FAKE_CARGO), encoding="utf-8")
        self.fake_cargo.chmod(0o755)
        self.receipt = self.root / "state" / "local-build.json"
        self.record = self.root / "cargo-args.json"

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def run_build(
        self, artifact: Path, *, mode: str = "ok"
    ) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment.update(
            {
                "CARGO_TARGET_DIR": str(self.root / "configured-but-not-guessed"),
                "FAKE_CARGO_ARTIFACT": str(artifact),
                "FAKE_CARGO_MODE": mode,
                "FAKE_CARGO_RECORD": str(self.record),
            }
        )
        return subprocess.run(
            [
                sys.executable,
                str(BUILD_SCRIPT),
                "--cargo",
                str(self.fake_cargo),
                "--manifest-path",
                str(REPO_ROOT / "crates" / "Cargo.toml"),
                "--package",
                "kkernel",
                "--features",
                "channel-email,channel-telegram",
                "--receipt",
                str(self.receipt),
            ],
            cwd=REPO_ROOT,
            env=environment,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_cargo_reported_target_dir_and_target_triple_are_authoritative(self) -> None:
        artifact = (
            self.root
            / "user configured target"
            / "aarch64-unknown-linux-gnu"
            / "release"
            / "kkernel"
        )
        artifact.parent.mkdir(parents=True)
        artifact.write_text("exact cross-target fixture", encoding="utf-8")
        artifact.chmod(0o755)

        completed = self.run_build(artifact)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        receipt = json.loads(self.receipt.read_text(encoding="utf-8"))
        self.assertEqual(receipt["artifact"], str(artifact.resolve()))
        self.assertEqual(
            receipt["sha256"], hashlib.sha256(artifact.read_bytes()).hexdigest()
        )
        self.assertEqual(
            self.receipt.read_text(encoding="utf-8"), canonical_json(receipt)
        )
        cargo_args = json.loads(self.record.read_text(encoding="utf-8"))
        self.assertIn("--message-format=json-render-diagnostics", cargo_args)

        printed = subprocess.run(
            [
                sys.executable,
                str(BUILD_SCRIPT),
                "--receipt",
                str(self.receipt),
                "--print-artifact",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(printed.returncode, 0, printed.stderr)
        self.assertEqual(printed.stdout.strip(), str(artifact.resolve()))

    def test_every_cargo_contract_failure_removes_stale_receipts(self) -> None:
        artifact = self.root / "kkernel"
        artifact.write_text("fixture", encoding="utf-8")
        artifact.chmod(0o755)
        for mode in ("error", "malformed", "missing", "multiple"):
            with self.subTest(mode=mode):
                self.receipt.parent.mkdir(parents=True, exist_ok=True)
                self.receipt.write_text("stale", encoding="utf-8")
                verified = self.receipt.with_name(f"{self.receipt.name}.verified")
                verified.write_text("stale", encoding="utf-8")
                completed = self.run_build(artifact, mode=mode)
                self.assertNotEqual(completed.returncode, 0, completed.stdout)
                self.assertFalse(self.receipt.exists())
                self.assertFalse(verified.exists())

    def test_duplicate_matching_cargo_artifact_events_fail_closed(self) -> None:
        artifact = self.root / "kkernel"
        artifact.write_text("fixture", encoding="utf-8")
        artifact.chmod(0o755)
        completed = self.run_build(artifact, mode="duplicate-event")
        self.assertNotEqual(completed.returncode, 0, completed.stdout)
        self.assertIn("exactly one executable compiler-artifact event", completed.stderr)
        self.assertFalse(self.receipt.exists())


class RecipeRun:
    """Outcome of executing the real `local:` recipe in a sandbox."""

    def __init__(
        self,
        *,
        rc: int,
        output: str,
        installed: bool,
        installed_bytes: bytes | None,
        signed_bytes: bytes | None,
        staging_file_left_behind: bool,
        codesign_invocations: int,
        signed_probe_invocations: int,
        replacement_started: bool = False,
        marker_after: bytes | None = None,
        default_marker_after: bytes | None = None,
        old_daemon_returncode: int | None = None,
    ) -> None:
        self.rc = rc
        self.output = output
        self.installed = installed
        self.installed_bytes = installed_bytes
        self.signed_bytes = signed_bytes
        self.staging_file_left_behind = staging_file_left_behind
        self.codesign_invocations = codesign_invocations
        self.signed_probe_invocations = signed_probe_invocations
        self.replacement_started = replacement_started
        self.marker_after = marker_after
        self.default_marker_after = default_marker_after
        self.old_daemon_returncode = old_daemon_returncode


PRE_EXISTING_INSTALL = b"#!/bin/sh\necho PRE-EXISTING\n"


class MakefileGateContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.makefile = MAKEFILE.read_text(encoding="utf-8")

    # -- behavioural harness -------------------------------------------------
    #
    # Runs the ACTUAL `local:` recipe text extracted from the Makefile, with
    # every irreversible edge redirected into a temp tree: HOME (and therefore
    # DEST) points at the sandbox, and the verifier is a stub whose exit code
    # the test controls. Nothing here touches the real installed daemon.

    @staticmethod
    def _extract_local_recipe(makefile_text: str) -> list[str]:
        """Return the shell commands make would run for `local:`, expanded."""
        variables = dict(
            re.findall(r"^([A-Z_][A-Z0-9_]*)\s*:=\s*(.*)$", makefile_text, re.MULTILINE)
        )
        # A `define` block holds recipe lines shared between targets. Its body
        # is spliced back in as the recipe lines it replaced: one leading tab
        # off each line, joined with newlines, exactly as the lines below are.
        for name, value in re.findall(
            r"^define ([A-Z_][A-Z0-9_]*)\n(.*?)\nendef$",
            makefile_text,
            re.MULTILINE | re.DOTALL,
        ):
            variables[name] = "\n".join(
                line.removeprefix("\t") for line in value.split("\n")
            )
        body = makefile_text[makefile_text.index("local: verify-local-artifact") :]
        body = body[body.index("\n") + 1 :]

        lines: list[str] = []
        for raw in body.split("\n"):
            if not raw.startswith("\t"):
                if raw.strip() == "":
                    continue
                break
            lines.append(raw[1:])

        # Re-join make lines: a trailing backslash continues the SAME shell.
        commands: list[str] = []
        current: list[str] = []
        for line in lines:
            current.append(line)
            if not line.rstrip().endswith("\\"):
                commands.append("\n".join(current))
                current = []
        if current:
            commands.append("\n".join(current))

        expanded: list[str] = []
        for cmd in commands:
            cmd = cmd.lstrip("@")
            # Variable values may themselves reference other plain `:=`
            # variables, so expand to a fixpoint. A single pass leaves a
            # stray `$(NAME)` that the shell then reads as command
            # substitution.
            for _ in range(10):
                before = cmd
                for name, value in variables.items():
                    cmd = cmd.replace(f"$({name})", value.strip())
                if cmd == before:
                    break
            else:  # pragma: no cover - only on a cyclic definition
                raise AssertionError(f"variable expansion did not converge: {cmd!r}")
            leftover = re.search(r"\$\([A-Z_][A-Z0-9_]*\)", cmd)
            self_check = leftover.group(0) if leftover else None
            assert self_check is None, f"unexpanded make variable {self_check} in recipe"
            # make collapses `$$` to a single `$` before handing to the shell.
            cmd = cmd.replace("$$", "$")
            expanded.append(cmd)
        return expanded

    def _run_local_recipe(
        self,
        *,
        signed_probe_exit: int = 0,
        codesign_exit: int = 0,
        makefile_text: str | None = None,
        fixture_shape: str = "bare",
        supervisor_marker: bytes | None = None,
        default_supervisor_marker: bytes | None = None,
        socket_relative: str | None = None,
        marker_relative: str | None = None,
        home_trailing_slash: bool = False,
        live_daemon: bool = False,
        observe_start: bool = False,
    ) -> RecipeRun:
        recipe_makefile = makefile_text or self.makefile
        commands = self._extract_local_recipe(recipe_makefile)
        self.assertTrue(commands, "no recipe extracted from the Makefile")

        with tempfile.TemporaryDirectory() as tmp:
            fixture = Path(tmp)
            root = fixture / "workspace"
            root.mkdir()
            (root / "Makefile").write_text(recipe_makefile, encoding="utf-8")
            if fixture_shape in ("git-dir", "real-make"):
                subprocess.run(
                    ["git", "init", "-q", str(root)],
                    check=True,
                    capture_output=True,
                    text=True,
                )
            elif fixture_shape == "git-file":
                subprocess.run(
                    [
                        "git",
                        "init",
                        "-q",
                        f"--separate-git-dir={fixture / 'git-dir'}",
                        str(root),
                    ],
                    check=True,
                    capture_output=True,
                    text=True,
                )
            elif fixture_shape != "bare":
                raise AssertionError(f"unknown recipe fixture shape: {fixture_shape}")

            home = root / "home"
            dest_dir = home / ".cargo" / "bin"
            dest_dir.mkdir(parents=True)
            dest = dest_dir / "kkernel"
            dest.write_bytes(PRE_EXISTING_INSTALL)
            dest.chmod(0o755)

            src = root / "build" / "kkernel"
            src.parent.mkdir(parents=True)
            src.write_bytes(b"#!/bin/sh\necho FRESH-BUILD 0.0.0-test\n")
            src.chmod(0o755)
            src_sha = hashlib.sha256(src.read_bytes()).hexdigest()
            signed_probe_record = root / "signed-probe-invocations"
            codesign_record = root / "codesign-invocations"

            # Stub verifier: serves the stamp inspection, and its --artifact
            # (post-signing) probe exits with the code this test chose.
            (root / "scripts").mkdir()
            (root / "scripts" / "verify_local_artifact.py").write_text(
                textwrap.dedent(
                    f"""\
                    import os
                    import sys
                    argv = sys.argv[1:]
                    if "--inspect-stamp" in argv:
                        print('SRC={src}')
                        print('VERIFIED_SHA256={src_sha}')
                        print('VERIFIED_VERBS=90')
                        sys.exit(0)
                    if "--artifact" in argv:
                        with open(
                            os.environ["SIGNED_PROBE_RECORD"], "a", encoding="utf-8"
                        ) as record:
                            record.write("called\\n")
                        sys.exit({signed_probe_exit})
                    sys.exit(0)
                    """
                ),
                encoding="utf-8",
            )

            # codesign genuinely REWRITES the file, which is the whole reason
            # the pre-sign verification does not cover the installed bytes.
            stub_bin = root / "stub-bin"
            stub_bin.mkdir()
            (stub_bin / "codesign").write_text(
                textwrap.dedent(
                    f"""\
                    #!/bin/sh
                    printf 'called\\n' >> "$CODESIGN_RECORD"
                    [ {codesign_exit} -ne 0 ] && exit {codesign_exit}
                    for a in "$@"; do target="$a"; done
                    printf '\\n# signed\\n' >> "$target"
                    exit 0
                    """
                ),
                encoding="utf-8",
            )
            (root / "scripts" / "build_local_artifact.py").write_text(
                "raise SystemExit(0)\n", encoding="utf-8"
            )
            for noop in ("pkill", "pgrep"):
                (stub_bin / noop).write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            for tool in ("codesign", "pkill", "pgrep"):
                (stub_bin / tool).chmod(0o755)

            env = dict(os.environ)
            env["HOME"] = str(home) + ("/" if home_trailing_slash else "")
            env["PATH"] = f"{stub_bin}:{env.get('PATH', '')}"
            env["PYTHONDONTWRITEBYTECODE"] = "1"
            env["CODESIGN_RECORD"] = str(codesign_record)
            env["SIGNED_PROBE_RECORD"] = str(signed_probe_record)
            env.pop("MAKEFLAGS", None)
            env.pop("MAKELEVEL", None)
            # The recipe resolves its PID file, socket and supervisor marker
            # from these when they are set. One inherited from the caller's
            # shell would aim the run at a real daemon instead of the sandbox.
            for inherited in (
                "KHIVE_PID",
                "KHIVE_SOCKET",
                "KHIVE_SUPERVISOR_MARKER",
                "KHIVE_LOCK",
                "KHIVE_LOCAL_NO_START",
                "KHIVE_LOCAL_START_CWD",
            ):
                env.pop(inherited, None)
            if observe_start:
                # The default start directory does not exist in the sandbox, so
                # the start would fail at its `cd` and read as no start at all.
                env["KHIVE_LOCAL_START_CWD"] = str(root)

            khive_dir = home / ".khive"
            khive_dir.mkdir()
            default_marker = khive_dir / "khived.supervisor"
            marker = default_marker
            if socket_relative is not None:
                env["KHIVE_SOCKET"] = str(home / socket_relative) if socket_relative else ""
                if socket_relative and socket_relative != ".khive/khived.sock":
                    env["KHIVE_PID"] = str(home / "private.pid")
                    marker = home / (socket_relative + ".supervisor-marker")
            if marker_relative is not None:
                env["KHIVE_SUPERVISOR_MARKER"] = str(home / marker_relative) if marker_relative else ""
                if marker_relative:
                    marker = home / marker_relative
            if default_supervisor_marker is not None:
                default_marker.write_bytes(default_supervisor_marker)
            if supervisor_marker is not None:
                marker.write_bytes(supervisor_marker)
            daemon: subprocess.Popen[bytes] | None = None
            reaper: threading.Thread | None = None
            if live_daemon:
                daemon = subprocess.Popen(daemon_stand_in(root / "outgoing", 300))
                self.addCleanup(daemon.kill)
                # Reap it the moment it exits: the recipe polls `ps -p`, which
                # still lists an unreaped child, and would escalate to SIGKILL.
                reaper = threading.Thread(target=daemon.wait, daemon=True)
                reaper.start()
                (khive_dir / "khived.pid").write_text(
                    f"{daemon.pid}\n", encoding="utf-8"
                )

            rc = 0
            chunks: list[str] = []
            signed_bytes: bytes | None = None
            if fixture_shape == "real-make":
                proc = subprocess.run(
                    ["make", "-f", "Makefile", "local"],
                    cwd=root,
                    env=env,
                    capture_output=True,
                    text=True,
                )
                chunks.append(
                    f"$ make -f Makefile local\n[rc={proc.returncode}]\n"
                    f"{proc.stdout}{proc.stderr}"
                )
                rc = 0 if proc.returncode == 0 else 1
            else:
                for cmd in commands:
                    proc = subprocess.run(
                        ["sh", "-c", cmd],
                        cwd=root,
                        env=env,
                        capture_output=True,
                        text=True,
                    )
                    chunks.append(
                        f"$ {cmd[:120]}...\n[rc={proc.returncode}]\n"
                        f"{proc.stdout}{proc.stderr}"
                    )
                    rc = proc.returncode
                    if rc != 0:
                        break

            replacement_started = False
            if observe_start:
                # The start is backgrounded, so give the installed stand-in time
                # to write the line it prints into that start's daemon log.
                logs = khive_dir / "logs"
                deadline = time.monotonic() + 3
                while not replacement_started and time.monotonic() < deadline:
                    replacement_started = any(
                        b"FRESH-BUILD" in log.read_bytes()
                        for log in logs.glob("kkernel-daemon-make-local-*.log")
                    )
                    if not replacement_started:
                        time.sleep(0.05)
            old_daemon_returncode: int | None = None
            if daemon is not None and reaper is not None:
                reaper.join(timeout=2)
                old_daemon_returncode = daemon.returncode
            marker_after = marker.read_bytes() if marker.exists() else None
            default_marker_after = (
                default_marker.read_bytes() if default_marker.exists() else None
            )

            staged = dest_dir / "kkernel.new"
            installed_bytes = dest.read_bytes() if dest.exists() else None
            # What SHOULD have landed: the source with the signature appended.
            if codesign_exit == 0:
                signed_bytes = src.read_bytes() + b"\n# signed\n"

            codesign_invocations = (
                len(codesign_record.read_text(encoding="utf-8").splitlines())
                if codesign_record.exists()
                else 0
            )
            signed_probe_invocations = (
                len(signed_probe_record.read_text(encoding="utf-8").splitlines())
                if signed_probe_record.exists()
                else 0
            )

            return RecipeRun(
                rc=rc,
                output="\n".join(chunks),
                installed=installed_bytes != PRE_EXISTING_INSTALL,
                installed_bytes=installed_bytes,
                signed_bytes=signed_bytes,
                staging_file_left_behind=staged.exists(),
                codesign_invocations=codesign_invocations,
                signed_probe_invocations=signed_probe_invocations,
                replacement_started=replacement_started,
                marker_after=marker_after,
                default_marker_after=default_marker_after,
                old_daemon_returncode=old_daemon_returncode,
            )

    @staticmethod
    def _verification_behavior(run: RecipeRun) -> tuple[object, ...]:
        return (
            run.rc,
            run.installed,
            run.installed_bytes,
            run.signed_bytes,
            run.staging_file_left_behind,
            run.codesign_invocations,
            run.signed_probe_invocations,
        )

    def _condition_signed_probe(self, condition: str) -> str:
        start = self.makefile.index(
            '\techo "==> Re-verifying the SIGNED artifact'
        )
        end = self.makefile.index("\tSIGNED_SHA256=", start)
        probe = self.makefile[start:end]
        nested_probe = "".join(
            f"\t  {line[1:]}" if line.startswith("\t") else line
            for line in probe.splitlines(keepends=True)
        )
        return (
            self.makefile[:start]
            + f"\tif {condition}; then \\\n"
            + nested_probe
            + "\tfi; \\\n"
            + self.makefile[end:]
        )

    def _run_local_recipe_variants(
        self,
        *,
        signed_probe_exit: int = 0,
        codesign_exit: int = 0,
        makefile_text: str | None = None,
    ) -> dict[str, RecipeRun]:
        runs = {
            shape: self._run_local_recipe(
                signed_probe_exit=signed_probe_exit,
                codesign_exit=codesign_exit,
                makefile_text=makefile_text,
                fixture_shape=shape,
            )
            for shape in ("bare", "git-dir", "git-file")
        }
        runs["real-make"] = self._run_local_recipe(
            signed_probe_exit=signed_probe_exit,
            codesign_exit=codesign_exit,
            makefile_text=makefile_text,
            fixture_shape="real-make",
        )
        bare_behavior = self._verification_behavior(runs["bare"])
        for shape in ("git-dir", "git-file", "real-make"):
            self.assertEqual(
                self._verification_behavior(runs[shape]),
                bare_behavior,
                "the local recipe's verification behavior changed with the "
                f"checkout environment ({shape})\n"
                f"bare run:\n{runs['bare'].output}\n"
                f"{shape} run:\n{runs[shape].output}",
            )
        return runs

    def test_parity_rejects_git_conditioned_signed_probe(self) -> None:
        forged = self._condition_signed_probe("[ ! -e .git ]")

        with self.assertRaisesRegex(
            AssertionError,
            r"verification behavior changed with the checkout environment \(git-dir\)",
        ):
            self._run_local_recipe_variants(
                signed_probe_exit=1, makefile_text=forged
            )

    def test_parity_rejects_makelevel_conditioned_signed_probe(self) -> None:
        forged = self._condition_signed_probe('[ -z "$$MAKELEVEL" ]')

        with self.assertRaisesRegex(
            AssertionError,
            r"verification behavior changed with the checkout environment \(real-make\)",
        ):
            self._run_local_recipe_variants(
                signed_probe_exit=1, makefile_text=forged
            )

    def test_extracted_recipe_ignores_harness_fingerprints(self) -> None:
        recipe = "\n".join(self._extract_local_recipe(self.makefile))

        self.assertNotIn("CODESIGN_RECORD", recipe)
        self.assertNotIn("SIGNED_PROBE_RECORD", recipe)

    def test_local_dependency_chain_is_build_then_verify_then_install(self) -> None:
        self.assertIn(
            "verify-local-artifact: validate-make-inputs build-local\n", self.makefile
        )
        self.assertIn("local: verify-local-artifact\n", self.makefile)
        self.assertIn("LOCAL_VERB_FLOOR := 98", self.makefile)

        local_recipe = self.makefile[self.makefile.index("local: verify-local-artifact") :]
        # The install half lives in a define shared with install-artifact; read
        # `local` with that body back in place, so every ordering below is the
        # order `local` actually runs.
        shared = re.search(
            r"^define INSTALL_VERIFIED_ARTIFACT\n(.*?)\nendef$",
            self.makefile,
            re.MULTILINE | re.DOTALL,
        )
        self.assertIsNotNone(shared, "INSTALL_VERIFIED_ARTIFACT define not found")
        self.assertIn("\t$(INSTALL_VERIFIED_ARTIFACT)\n", local_recipe)
        local_recipe = local_recipe.replace(
            "$(INSTALL_VERIFIED_ARTIFACT)", shared.group(1), 1
        )
        self.assertNotIn("cargo build", local_recipe)
        stamp_check = local_recipe.index(
            '--inspect-stamp "$${LOCAL_BUILD_RECEIPT_VALUE}.verified"'
        )
        assignments = local_recipe.index('eval "$$VERIFIED_ASSIGNMENTS"')
        hash_check = local_recipe.index(
            'if [ "$$VERIFIED_SHA256" != "$$SRC_SHA256" ]'
        )
        copy = local_recipe.index('cp "$$SRC" "$$DEST.new"')
        staged_check = local_recipe.index(
            'if [ "$$VERIFIED_SHA256" != "$$COPIED_SHA256" ]'
        )
        install = local_recipe.index('mv "$$DEST.new" "$$DEST"')
        # The outgoing daemon is stopped by the pid recorded before the install,
        # never by a command-line pattern. A pattern names a class rather than a
        # process, so it also reaches a daemon that started during the install
        # window -- including the replacement this target just launched. The pid
        # has to be read before the stop, and it is read before the install so the
        # process is still alive to answer for its own pack list.
        pid_read = local_recipe.index('OLD_PID=$$(cat "$$KHIVE_PID_FILE"')
        daemon_stop = local_recipe.index('kill "$$OLD_PID"')
        self.assertNotIn("pkill", local_recipe)
        self.assertNotIn("pgrep", local_recipe)
        self.assertNotIn('"$$VERIFIED_VERBS" -lt', local_recipe)
        self.assertLess(stamp_check, assignments)
        self.assertLess(assignments, hash_check)
        self.assertLess(hash_check, copy)
        self.assertLess(copy, staged_check)
        self.assertLess(staged_check, install)
        self.assertLess(pid_read, install)
        self.assertLess(install, daemon_stop)

    def test_full_packs_names_every_pack_build_local_links(self) -> None:
        """The verification gate must probe every pack the artifact ships.

        `build-local` selects optional pack features and `verify-local-artifact`
        probes only the packs `FULL_PACKS` names. A pack that is linked but not
        named is not merely unprobed: its verbs are in the artifact and absent
        from the count the floor is compared against, so losing all of them can
        still clear the floor. Deriving the expectation from the feature list
        keeps the two from drifting apart again.
        """
        packs_line = re.search(r"^FULL_PACKS := (.+)$", self.makefile, re.MULTILINE)
        self.assertIsNotNone(packs_line, "FULL_PACKS assignment not found in Makefile")
        named = set(packs_line.group(1).split(","))
        self.assertTrue(named, "FULL_PACKS parsed as empty")

        features = re.search(r"^\s*--features (\S+) \\$", self.makefile, re.MULTILINE)
        self.assertIsNotNone(features, "build-local --features line not found")
        linked = {
            feature.removeprefix("pack-")
            for feature in features.group(1).split(",")
            if feature.startswith("pack-")
        }
        self.assertTrue(
            linked, "no pack-* features parsed from build-local; the regex is stale"
        )

        self.assertEqual(
            set(),
            linked - named,
            "build-local links pack(s) that FULL_PACKS does not name, so the "
            "verification gate cannot see their verbs",
        )

    def test_ci_probes_a_build_with_the_build_local_features(self) -> None:
        """CI runs the install probe on a binary built like the operator's.

        The probe's isolated config is only proven against a binary that links
        every pack the install gate requests, so the CI build must use exactly
        the build-local feature list and the probe must be `make fleet-check`.
        """
        features = re.search(r"^\s*--features (\S+) \\$", self.makefile, re.MULTILINE)
        self.assertIsNotNone(features, "build-local --features line not found")
        workflow = (REPO_ROOT / ".github" / "workflows" / "ci.yml").read_text(
            encoding="utf-8"
        )
        step = re.search(
            r"- name: Probe a kkernel built with the operator feature set\n"
            r"        if: env\.CORE_FULL == 'true'\n"
            r"        run: \|\n"
            r"          (cargo build [^\n]+)\n"
            r"          (make [^\n]+)\n",
            workflow,
        )
        self.assertIsNotNone(step, "operator feature probe step not found in ci.yml")
        self.assertEqual(
            step.group(1),
            "cargo build -p kkernel --bin kkernel --locked --features "
            + features.group(1),
        )
        self.assertEqual(
            step.group(2),
            'make -C .. fleet-check FLEET_ARTIFACT="$PWD/target/debug/kkernel"',
        )

    def test_fleet_targets_split_build_verification_from_verification_only(self) -> None:
        self.assertIn("fleet-build: verify-local-artifact\n", self.makefile)
        self.assertIn("fleet-check: validate-make-inputs\n", self.makefile)
        self.assertIn('if [ -n "$$FLEET_ARTIFACT_VALUE" ]; then', self.makefile)
        self.assertIn('--artifact "$$FLEET_ARTIFACT_VALUE"', self.makefile)
        self.assertIn('--build-receipt "$$LOCAL_BUILD_RECEIPT_VALUE"', self.makefile)

        fleet_check = self.makefile[
            self.makefile.index("fleet-check: validate-make-inputs\n") : self.makefile.index(
                "clean:\n"
            )
        ]
        self.assertNotIn("$(FLEET_ARTIFACT)", fleet_check)
        self.assertNotIn("$(LOCAL_VERB_FLOOR)", fleet_check)
        self.assertNotIn("$(LOCAL_BUILD_RECEIPT)", fleet_check)
        self.assertNotIn("build_local_artifact.py", fleet_check)
        self.assertNotIn("~/.cargo/bin", fleet_check)
        self.assertNotIn("pkill", fleet_check)

    def test_recipes_never_splice_caller_controlled_vars_as_make_refs(self) -> None:
        """FULL_PACKS, LOCAL_VERB_FLOOR, LOCAL_BUILD_RECEIPT, and CARGO must
        reach recipe shell text only via the `$$<VAR>_VALUE` environment
        path, never as a raw `$(VAR)` splice — that splice is the
        shell-injection surface this contract guards against regressing.
        The verification stamp path must never be its own Make-level `:=`
        variable at all (that eager derivation is exactly the defect this
        test suite closed): it is computed in the shell from
        `$${LOCAL_BUILD_RECEIPT_VALUE}` at recipe-execution time."""
        forbidden = (
            "$(FULL_PACKS)",
            "$(LOCAL_VERB_FLOOR)",
            "$(LOCAL_BUILD_RECEIPT)",
            "$(CARGO)",
            "$(FLEET_ARTIFACT)",
            "$(EXPECTED_SHA256)",
            "$(EXPECTED_REVISION)",
            "$(PIN_DIR)",
            "$(SUPERVISOR_LABEL)",
        )
        recipe_lines = [
            line
            for line in self.makefile.splitlines()
            if line.startswith("\t") or line.startswith("    ")
        ]
        recipe_text = "\n".join(recipe_lines)
        for token in forbidden:
            self.assertNotIn(
                token,
                recipe_text,
                f"{token} was spliced directly into recipe shell text; it must "
                "be passed through the environment as $$<VAR>_VALUE instead",
            )

        self.assertNotRegex(
            self.makefile,
            r"(?m)^\s*LOCAL_VERIFY_STAMP\s*(:=|\?=)",
            "LOCAL_VERIFY_STAMP must not exist as a Make-level variable — its "
            "`:=` RHS is expanded at parse time, before the literal-capture "
            "block runs, so a receipt path containing a literal `$` gets "
            "macro-expanded and a `$(shell ...)` receipt value executes "
            "during parsing (even under `make -n`)",
        )

        # The exact sweep the fix must pass: no caller-controlled Makefile
        # variable is eagerly `:=`/`?=`-derived via a raw `$(VAR)` splice.
        # The only lines with this shape are the literal-capture
        # `override *_VALUE := $(value VAR)` lines, whose `$(value ...)`
        # form performs no expansion and is therefore excluded by the
        # pattern (it requires `$(` immediately followed by the bare
        # variable name, not `$(value `).
        sweep = re.findall(
            r"^.*(?::=|\?=).*\$\((?:LOCAL_BUILD_RECEIPT|LOCAL_VERB_FLOOR"
            r"|FULL_PACKS|FLEET_ARTIFACT|CARGO)\).*$",
            self.makefile,
            re.M,
        )
        self.assertEqual(
            sweep,
            [],
            "found eager Make-level expansion of a caller-controlled "
            f"variable: {sweep!r}",
        )

        fleet_build = subprocess.run(
            ["make", "--no-print-directory", "-n", "fleet-build"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(fleet_build.returncode, 0, fleet_build.stderr)
        self.assertIn("scripts/build_local_artifact.py", fleet_build.stdout)
        self.assertIn("scripts/verify_local_artifact.py", fleet_build.stdout)
        self.assertNotIn("codesign", fleet_build.stdout)
        self.assertNotIn("pkill", fleet_build.stdout)

    def test_fleet_check_preserves_literal_shell_metacharacters_in_artifact_path(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shim_dir = root / "shims"
            shim_dir.mkdir()
            injection_record = root / "command-substitution-ran"
            injection_command = shim_dir / "khive-fleet-injection"
            injection_command.write_text(
                "#!/bin/sh\nprintf invoked > \"$FLEET_INJECTION_RECORD\"\n"
                "printf substituted\n",
                encoding="utf-8",
            )
            injection_command.chmod(0o755)

            environment = os.environ.copy()
            environment.update(
                {
                    "FAKE_MODE": "ok",
                    "FLEET_DOLLAR_EXPANSION": "mangled",
                    "FLEET_INJECTION_RECORD": str(injection_record),
                    "PATH": f"{shim_dir}{os.pathsep}{environment['PATH']}",
                }
            )
            artifact_names = (
                "kkernel $FLEET_DOLLAR_EXPANSION",
                'kkernel "quoted"',
                "kkernel `khive-fleet-injection`",
            )

            for index, artifact_name in enumerate(artifact_names):
                with self.subTest(artifact_name=artifact_name):
                    artifact = root / artifact_name
                    artifact.write_text(
                        textwrap.dedent(FAKE_ARTIFACT), encoding="utf-8"
                    )
                    artifact.chmod(0o755)
                    probe_record = root / f"probe-{index}.json"
                    environment["FAKE_RECORD"] = str(probe_record)

                    completed = subprocess.run(
                        [
                            "make",
                            "--no-print-directory",
                            "fleet-check",
                            f"FLEET_ARTIFACT={artifact}",
                            f"FULL_PACKS={TEST_PACKS}",
                            "LOCAL_VERB_FLOOR=3",
                        ],
                        cwd=REPO_ROOT,
                        env=environment,
                        capture_output=True,
                        text=True,
                        check=False,
                    )

                    self.assertEqual(
                        completed.returncode,
                        0,
                        f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}",
                    )
                    self.assertTrue(probe_record.is_file())
                    self.assertFalse(
                        injection_record.exists(),
                        "FLEET_ARTIFACT was evaluated as shell source",
                    )

    def test_fleet_check_does_not_expand_make_functions_in_artifact_path(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            shim_dir = root / "shims"
            shim_dir.mkdir()
            injection_record = root / "make-function-ran"
            injection_command = shim_dir / "khive-fleet-injection"
            injection_command.write_text(
                "#!/bin/sh\nprintf invoked > \"$FLEET_INJECTION_RECORD\"\n"
                "printf substituted\n",
                encoding="utf-8",
            )
            injection_command.chmod(0o755)

            artifact = root / "kkernel $(shell khive-fleet-injection)"
            artifact.write_text(textwrap.dedent(FAKE_ARTIFACT), encoding="utf-8")
            artifact.chmod(0o755)
            probe_record = root / "probe.json"
            environment = os.environ.copy()
            environment.update(
                {
                    "FAKE_MODE": "ok",
                    "FAKE_RECORD": str(probe_record),
                    "FLEET_INJECTION_RECORD": str(injection_record),
                    "PATH": f"{shim_dir}{os.pathsep}{environment['PATH']}",
                }
            )

            completed = subprocess.run(
                [
                    "make",
                    "--no-print-directory",
                    "fleet-check",
                    f"FLEET_ARTIFACT={artifact}",
                    f"FULL_PACKS={TEST_PACKS}",
                    "LOCAL_VERB_FLOOR=3",
                ],
                cwd=REPO_ROOT,
                env=environment,
                capture_output=True,
                text=True,
                check=False,
            )

            self.assertEqual(
                completed.returncode,
                0,
                f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}",
            )
            self.assertTrue(probe_record.is_file())
            self.assertFalse(
                injection_record.exists(),
                "FLEET_ARTIFACT was expanded as a GNU Make function",
            )

    def test_verify_stamp_path_is_derived_from_the_literal_receipt_value(
        self,
    ) -> None:
        """The verification stamp path must equal `<receipt-as-given>.verified`
        even when the receipt path contains a literal `$` byte. Before the
        fix, `LOCAL_VERIFY_STAMP := $(LOCAL_BUILD_RECEIPT).verified` was a
        Make-level `:=` derivation, so a `$` in the receipt path was
        macro-expanded (e.g. as a one-letter Make variable reference) rather
        than treated as literal text, and the derived stamp no longer
        matched the receipt the build actually wrote. Deriving the stamp in
        the shell from the already-captured `LOCAL_BUILD_RECEIPT_VALUE` env
        value makes a literal `$` inert data on this path."""
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "scripts").mkdir()
            (root / "scripts" / "build_local_artifact.py").write_text(
                "raise SystemExit(0)\n", encoding="utf-8"
            )
            record = root / "verify-argv.json"
            (root / "scripts" / "verify_local_artifact.py").write_text(
                textwrap.dedent(
                    f"""\
                    import json
                    import sys
                    with open({str(record)!r}, "w", encoding="utf-8") as fh:
                        json.dump(sys.argv[1:], fh)
                    """
                ),
                encoding="utf-8",
            )

            # A receipt path containing a literal `$X` sequence — under the
            # pre-fix Make-level `:=` derivation, `$X` is a one-letter Make
            # variable reference (expanding to empty, since `X` is unset),
            # silently corrupting the derived stamp path.
            receipt = str(root / "state" / "bui$Xld.json")

            completed = subprocess.run(
                [
                    "make",
                    "--no-print-directory",
                    "-f",
                    str(MAKEFILE),
                    "verify-local-artifact",
                    f"LOCAL_BUILD_RECEIPT={receipt}",
                    f"FULL_PACKS={TEST_PACKS}",
                    "LOCAL_VERB_FLOOR=3",
                ],
                cwd=root,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertTrue(
                record.is_file(),
                f"verify_local_artifact.py stub never ran\n"
                f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}",
            )
            argv = json.loads(record.read_text(encoding="utf-8"))
            stamp_index = argv.index("--stamp")
            self.assertEqual(
                argv[stamp_index + 1],
                f"{receipt}.verified",
                "the derived stamp path must equal the literal receipt path "
                "plus '.verified', with no Make-level expansion of `$` bytes "
                f"in the receipt path; full argv: {argv!r}",
            )

    def test_receipt_path_shell_payload_never_executes_at_make_parse_time(
        self,
    ) -> None:
        """A hostile `LOCAL_BUILD_RECEIPT='$(shell ...)'` value must never
        execute, even under `make -n` (which runs no recipes at all). Before
        the fix, `LOCAL_VERIFY_STAMP := $(LOCAL_BUILD_RECEIPT).verified` was
        a Make-level `:=` assignment, whose RHS Make expands immediately at
        PARSE time — before any recipe (real or dry-run) is considered — so
        a `$(shell ...)` payload in the receipt path ran as soon as Make
        parsed the Makefile with that override on the command line."""
        pwned = Path(tempfile.gettempdir()) / "khive-make-parse-time-injection-probe"
        pwned.unlink(missing_ok=True)
        self.addCleanup(lambda: pwned.unlink(missing_ok=True))

        completed = subprocess.run(
            [
                "make",
                "--no-print-directory",
                "-n",
                "fleet-check",
                f"LOCAL_BUILD_RECEIPT=$(shell touch {pwned})",
                f"FULL_PACKS={TEST_PACKS}",
                "LOCAL_VERB_FLOOR=3",
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertFalse(
            pwned.exists(),
            "a $(shell ...) payload in LOCAL_BUILD_RECEIPT executed during "
            "Makefile parsing (even under `make -n`, which runs no "
            f"recipes)\nstdout:\n{completed.stdout}\nstderr:\n{completed.stderr}",
        )

    def test_broken_pack_registration_fails_fleet_build_before_install_or_daemon_stop(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            artifact = root / "built kkernel"
            artifact.write_text(textwrap.dedent(FAKE_ARTIFACT), encoding="utf-8")
            artifact.chmod(0o755)

            fake_cargo = root / "fake cargo"
            fake_cargo.write_text(textwrap.dedent(FAKE_CARGO), encoding="utf-8")
            fake_cargo.chmod(0o755)

            installed = root / ".cargo" / "bin" / "kkernel"
            installed.parent.mkdir(parents=True)
            installed.write_bytes(PRE_EXISTING_INSTALL)

            shim_dir = root / "shims"
            shim_dir.mkdir()
            pkill_record = root / "pkill-record"
            pkill = shim_dir / "pkill"
            pkill.write_text(
                f"#!/bin/sh\nprintf invoked > {pkill_record!s}\n",
                encoding="utf-8",
            )
            pkill.chmod(0o755)

            receipt = root / "state" / "build.json"
            environment = os.environ.copy()
            environment.update(
                {
                    "FAKE_CARGO_ARTIFACT": str(artifact),
                    "FAKE_CARGO_MODE": "ok",
                    "FAKE_CARGO_RECORD": str(root / "cargo-record.json"),
                    "FAKE_MODE": "missing-pack",
                    "HOME": str(root),
                    "PATH": f"{shim_dir}{os.pathsep}{environment['PATH']}",
                }
            )
            completed = subprocess.run(
                [
                    "make",
                    "--no-print-directory",
                    "fleet-build",
                    f"CARGO={fake_cargo}",
                    f"LOCAL_BUILD_RECEIPT={receipt}",
                    f"FULL_PACKS={TEST_PACKS}",
                    "LOCAL_VERB_FLOOR=3",
                ],
                cwd=REPO_ROOT,
                env=environment,
                capture_output=True,
                text=True,
                check=False,
            )

            self.assertNotEqual(completed.returncode, 0, completed.stdout)
            self.assertIn("omitted requested packs", completed.stderr)
            self.assertEqual(installed.read_bytes(), PRE_EXISTING_INSTALL)
            self.assertFalse(pkill_record.exists())

    def test_signing_cannot_slip_unverified_bytes_past_the_install_gate(self) -> None:
        """`codesign` rewrites the staged file, so every pre-sign check is void
        for the bytes that actually get installed. The gate must therefore fail
        closed on a signing error and re-probe the SIGNED artifact before the
        move, then bind the installed path to the post-sign digest.

        This is deliberately a BEHAVIOURAL test. An earlier version of this
        guard asserted only that certain substrings appeared in a certain
        order, which a recipe that merely echoed those substrings satisfied
        while probing nothing. Text cannot distinguish a probe from a mention
        of a probe, so the recipe is executed instead.
        """
        for shape, control in self._run_local_recipe_variants(
            signed_probe_exit=0
        ).items():
            with self.subTest(fixture_shape=shape, probe="passes"):
                self.assertTrue(
                    control.installed,
                    "positive control failed: the recipe must install when every probe "
                    f"passes, but the installed binary was unchanged. rc={control.rc}\n"
                    f"{control.output}",
                )
                self.assertEqual(control.rc, 0, control.output)
                self.assertEqual(
                    control.installed_bytes,
                    control.signed_bytes,
                    "control: the installed bytes must be exactly the signed, probed bytes",
                )
                self.assertEqual(control.codesign_invocations, 1, control.output)
                self.assertEqual(control.signed_probe_invocations, 1, control.output)

        for shape, mutant in self._run_local_recipe_variants(
            signed_probe_exit=1
        ).items():
            with self.subTest(fixture_shape=shape, probe="fails"):
                self.assertFalse(
                    mutant.installed,
                    "the post-signing probe FAILED and the binary was installed anyway: "
                    "unverified bytes reached the install path\n" + mutant.output,
                )
                self.assertNotEqual(
                    mutant.rc,
                    0,
                    "a failed signed-artifact probe must exit nonzero\n" + mutant.output,
                )
                self.assertFalse(
                    mutant.staging_file_left_behind,
                    "the failure path must remove the staged file, not leave it for a "
                    "later run to pick up\n" + mutant.output,
                )
                self.assertEqual(mutant.codesign_invocations, 1, mutant.output)
                self.assertEqual(mutant.signed_probe_invocations, 1, mutant.output)

    def test_a_signing_failure_cannot_reach_the_install_path(self) -> None:
        """`codesign` failure was previously swallowed by `|| true`. Signing is
        a mutating step inside the install gate, so its failure must abort."""
        for shape, control in self._run_local_recipe_variants(
            codesign_exit=0
        ).items():
            with self.subTest(fixture_shape=shape, codesign="passes"):
                self.assertTrue(
                    control.installed, "positive control failed\n" + control.output
                )
                self.assertEqual(control.codesign_invocations, 1, control.output)
                self.assertEqual(control.signed_probe_invocations, 1, control.output)

        for shape, mutant in self._run_local_recipe_variants(
            codesign_exit=1
        ).items():
            with self.subTest(fixture_shape=shape, codesign="fails"):
                self.assertFalse(
                    mutant.installed,
                    "codesign failed and the binary was installed anyway\n" + mutant.output,
                )
                self.assertNotEqual(mutant.rc, 0, mutant.output)
                self.assertEqual(mutant.codesign_invocations, 1, mutant.output)
                self.assertEqual(mutant.signed_probe_invocations, 0, mutant.output)

    def test_the_recipe_harness_can_detect_a_reverted_fix(self) -> None:
        """Mutation control for the harness itself. A finding-only instrument
        that never reddens proves nothing, so point it at the pre-fix recipe
        and require it to catch the defect that motivated this PR."""
        pre_fix = self.makefile.replace(
            'if ! codesign -s - -f "$$DEST.new"; then \\\n'
            '\t  echo "==> ERROR: codesign failed on $$DEST.new — refusing to install"; \\\n'
            '\t  rm -f "$$DEST.new"; \\\n'
            "\t  exit 1; \\\n"
            "\tfi; \\\n",
            'codesign -s - -f "$$DEST.new" 2>/dev/null || true; \\\n',
        )
        self.assertNotEqual(
            pre_fix, self.makefile, "the fix text was not found; update this control"
        )
        # Strip the post-signing re-probe as well, reproducing the old recipe.
        start = pre_fix.index('echo "==> Re-verifying the SIGNED artifact')
        end = pre_fix.index("SIGNED_SHA256=")
        pre_fix = pre_fix[:start] + pre_fix[end:]

        for shape, reverted in self._run_local_recipe_variants(
            signed_probe_exit=1, makefile_text=pre_fix
        ).items():
            with self.subTest(fixture_shape=shape):
                self.assertTrue(
                    reverted.installed,
                    "the harness did not reproduce the original defect, so a green "
                    "result from it is not evidence\n" + reverted.output,
                )

    FOREIGN_MARKER = b"launchd\n4242\n"

    def test_a_supervisor_marker_means_the_recipe_starts_no_daemon(self) -> None:
        """A marker this recipe did not write says a supervisor starts the
        daemon for this socket. A daemon started here as well is one the
        supervisor does not own, so the recipe installs, stops the outgoing
        daemon for the supervisor to restart on the new binary, and starts
        nothing itself."""
        control = self._run_local_recipe(observe_start=True)
        self.assertEqual(control.rc, 0, control.output)
        self.assertTrue(
            control.replacement_started,
            "positive control failed: with no marker the recipe must start a "
            "replacement, or a missing start below proves nothing\n" + control.output,
        )
        self.assertIsNone(control.marker_after, control.output)

        for live_daemon in (False, True):
            with self.subTest(live_daemon=live_daemon):
                run = self._run_local_recipe(
                    observe_start=True,
                    supervisor_marker=self.FOREIGN_MARKER,
                    live_daemon=live_daemon,
                )
                self.assertEqual(run.rc, 0, run.output)
                self.assertTrue(run.installed, run.output)
                self.assertFalse(
                    run.replacement_started,
                    "a supervisor marker was present and the recipe started a "
                    "daemon of its own anyway\n" + run.output,
                )
                self.assertEqual(
                    run.marker_after,
                    self.FOREIGN_MARKER,
                    "the recipe must leave a supervisor's marker exactly as it "
                    "found it\n" + run.output,
                )
                if live_daemon:
                    self.assertEqual(
                        run.old_daemon_returncode,
                        -signal.SIGTERM,
                        "the outgoing daemon must be stopped with SIGTERM so the "
                        "supervisor restarts it on the new binary\n" + run.output,
                    )

    def test_the_supervisor_marker_harness_can_detect_a_reverted_fix(self) -> None:
        """Mutation control: without the marker check the recipe starts its own
        daemon beside the supervisor's, and the harness must see that start."""
        pre_fix = self.makefile.replace(
            'if [ -z "$$KHIVE_LOCAL_NO_START" ] && [ -z "$$MARKER_FOREIGN" ]; then',
            'if [ -z "$$KHIVE_LOCAL_NO_START" ]; then',
        )
        self.assertNotEqual(
            pre_fix, self.makefile, "the fix text was not found; update this control"
        )
        reverted = self._run_local_recipe(
            observe_start=True,
            supervisor_marker=self.FOREIGN_MARKER,
            makefile_text=pre_fix,
        )
        self.assertTrue(
            reverted.replacement_started,
            "the harness did not reproduce the original defect, so a green "
            "result from it is not evidence\n" + reverted.output,
        )

    def test_private_socket_marker_does_not_share_default_supervision(self) -> None:
        for socket in ("x.sock", "x.other", ".khive/khived"):
            with self.subTest(socket=socket):
                run = self._run_local_recipe(
                    observe_start=True,
                    socket_relative=socket,
                    default_supervisor_marker=self.FOREIGN_MARKER,
                )
                self.assertEqual(run.rc, 0, run.output)
                self.assertTrue(run.replacement_started, run.output)
                self.assertIsNone(run.marker_after, run.output)
                self.assertEqual(run.default_marker_after, self.FOREIGN_MARKER, run.output)

    def test_private_supervisor_marker_suppresses_its_replacement(self) -> None:
        for socket in ("x.sock", "x.other", ".khive/khived"):
            with self.subTest(socket=socket):
                run = self._run_local_recipe(
                    observe_start=True,
                    socket_relative=socket,
                    supervisor_marker=self.FOREIGN_MARKER,
                )
                self.assertEqual(run.rc, 0, run.output)
                self.assertFalse(run.replacement_started, run.output)
                self.assertEqual(run.marker_after, self.FOREIGN_MARKER, run.output)
                self.assertIsNone(run.default_marker_after, run.output)

    def test_private_marker_override_precedence_and_empty_fallback(self) -> None:
        for override in ("", "explicit-marker"):
            with self.subTest(override=override):
                run = self._run_local_recipe(
                    observe_start=True,
                    socket_relative="x.sock",
                    marker_relative=override,
                    supervisor_marker=self.FOREIGN_MARKER,
                )
                self.assertEqual(run.rc, 0, run.output)
                self.assertFalse(run.replacement_started, run.output)
                self.assertEqual(run.marker_after, self.FOREIGN_MARKER, run.output)
                self.assertIsNone(run.default_marker_after, run.output)
        absent_override = self._run_local_recipe(
            observe_start=True,
            socket_relative="x.sock",
            marker_relative="absent-explicit-marker",
            default_supervisor_marker=self.FOREIGN_MARKER,
        )
        self.assertEqual(absent_override.rc, 0, absent_override.output)
        self.assertTrue(absent_override.replacement_started, absent_override.output)
        self.assertEqual(
            absent_override.default_marker_after, self.FOREIGN_MARKER, absent_override.output
        )

    def test_default_marker_parity_with_trailing_home(self) -> None:
        for trailing_slash in (False, True):
            for socket in (None, "", ".khive/khived.sock"):
                with self.subTest(trailing_slash=trailing_slash, socket=socket):
                    run = self._run_local_recipe(
                        observe_start=True,
                        socket_relative=socket,
                        home_trailing_slash=trailing_slash,
                        supervisor_marker=self.FOREIGN_MARKER,
                    )
                    self.assertEqual(run.rc, 0, run.output)
                    self.assertFalse(run.replacement_started, run.output)
                    self.assertEqual(run.marker_after, self.FOREIGN_MARKER, run.output)
                    self.assertEqual(run.default_marker_after, self.FOREIGN_MARKER, run.output)

    def test_socket_scoped_marker_control_detects_global_derivation(self) -> None:
        start = self.makefile.index('\tMARKER=$${KHIVE_SUPERVISOR_MARKER:-};')
        end = self.makefile.index('\tMARKER_LOCK=', start)
        global_marker = (
            self.makefile[:start]
            + '\tMARKER=$${KHIVE_SUPERVISOR_MARKER:-$$HOME/.khive/khived.supervisor}; \\\n'
            + self.makefile[end:]
        )
        reverted = self._run_local_recipe(
            observe_start=True,
            socket_relative="x.sock",
            default_supervisor_marker=self.FOREIGN_MARKER,
            makefile_text=global_marker,
        )
        self.assertEqual(reverted.rc, 0, reverted.output)
        self.assertFalse(
            reverted.replacement_started,
            "global-marker mutation must reproduce the private-socket refusal\n" + reverted.output,
        )
        self.assertEqual(reverted.default_marker_after, self.FOREIGN_MARKER, reverted.output)

    def test_cargo_receipt_drives_verifier_and_ci_runs_regression_suite(self) -> None:
        self.assertIn("scripts/build_local_artifact.py", self.makefile)
        self.assertIn("scripts/verify_local_artifact.py", self.makefile)
        self.assertIn('--build-receipt "$$LOCAL_BUILD_RECEIPT_VALUE"', self.makefile)
        self.assertIn('--min-verbs "$$LOCAL_VERB_FLOOR_VALUE"', self.makefile)
        self.assertIn(
            '--stamp "$${LOCAL_BUILD_RECEIPT_VALUE}.verified"', self.makefile
        )
        self.assertNotIn("LOCAL_ARTIFACT", self.makefile)
        self.assertNotIn("/release/kkernel", self.makefile)
        self.assertIn(
            'python3 "$SCRIPT_DIR/tests/test_verify_local_artifact.py"',
            CI_SCRIPT.read_text(encoding="utf-8"),
        )


class MakeLocalMarkerContractTests(unittest.TestCase):
    """Run the marker program embedded in the real local recipe on scratch paths."""

    @staticmethod
    def _program(makefile: str | None = None) -> str:
        source = makefile or MAKEFILE.read_text(encoding="utf-8")
        start = source.index("\tMARKER_PY=$$(printf '%s\\n' \\")
        end = source.index("\tMARKER_OWNED=", start)
        assignment = source[start:end].replace("$$", "$")
        proc = subprocess.run(
            ["sh", "-c", assignment + '\nprintf "%s" "$MARKER_PY"'],
            capture_output=True,
            text=True,
            check=True,
        )
        return proc.stdout

    @staticmethod
    def _run(
        program: str,
        action: str,
        marker: Path,
        pid: str,
        lock: Path,
        *,
        env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-c", program, action, str(marker), pid, str(lock)],
            env=env,
            capture_output=True,
            text=True,
            timeout=5,
        )

    @staticmethod
    def _wait_for(path: Path) -> None:
        deadline = time.monotonic() + 3
        while not path.exists() and time.monotonic() < deadline:
            time.sleep(0.005)
        if not path.exists():
            raise AssertionError(f"subprocess never reached {path}")

    @staticmethod
    def _hook(root: Path) -> Path:
        hook = root / "hook"
        hook.mkdir()
        (hook / "sitecustomize.py").write_text(
            textwrap.dedent(
                """\
                import builtins
                import os
                from pathlib import Path
                import time

                target = os.environ["MARKER_TEST_TARGET"]
                ready = Path(os.environ["MARKER_TEST_READY"])
                go = Path(os.environ["MARKER_TEST_GO"])
                lock_open = Path(os.environ["MARKER_TEST_LOCK_OPEN"])
                original_open = builtins.open
                original_replace = os.replace

                def pause():
                    ready.write_text("ready")
                    deadline = time.monotonic() + 3
                    while not go.exists() and time.monotonic() < deadline:
                        time.sleep(0.005)
                    if not go.exists():
                        raise TimeoutError("test did not release marker writer")

                def checked_open(path, mode="r", *args, **kwargs):
                    stream = original_open(path, mode, *args, **kwargs)
                    if mode == "a+b":
                        lock_open.write_text("opened")
                    return stream

                def checked_replace(src, dst):
                    if str(dst) == target:
                        pause()
                    return original_replace(src, dst)

                builtins.open = checked_open
                os.replace = checked_replace
                """
            ),
            encoding="utf-8",
        )
        return hook

    @staticmethod
    def _env(
        hook: Path, marker: Path, ready: Path, go: Path, lock_open: Path
    ) -> dict[str, str]:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(hook)
        env["MARKER_TEST_TARGET"] = str(marker)
        env["MARKER_TEST_READY"] = str(ready)
        env["MARKER_TEST_GO"] = str(go)
        env["MARKER_TEST_LOCK_OPEN"] = str(lock_open)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        return env

    @staticmethod
    def _start(
        program: str,
        marker: Path,
        pid: str,
        lock: Path,
        env: dict[str, str],
    ) -> subprocess.Popen[str]:
        return subprocess.Popen(
            [sys.executable, "-c", program, "claim", str(marker), pid, str(lock)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    def test_claim_is_atomic_to_a_polling_reader(self) -> None:
        # The control changes the rename to an in-place shell printf, pauses
        # after its first byte, then appends the rest of the marker.
        program = self._program()
        old = "                os.replace(temporary, marker)"
        variants = [("atomic", program, False)]
        if old in program:
            self.assertEqual(program.count(old), 1)
            variants.append(
                (
                    "in-place-control",
                    program.replace(
                        old,
                        '                __import__("subprocess").run('
                        '["sh", "-c", "printf m > \\"$1\\"", "sh", marker], check=True)\n'
                        '                __import__("sitecustomize").pause()\n'
                        '                with open(marker, "ab") as direct:\n'
                        '                    direct.write(open(temporary, "rb").read()[1:])',
                    ),
                    True,
                )
            )
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            marker = root / "marker"
            lock = root / "lock"
            hook = self._hook(root)
            for name, candidate, expect_partial in variants:
                ready = root / f"{name}.ready"
                go = root / f"{name}.go"
                env = self._env(hook, marker, ready, go, root / f"{name}.lock-open")
                proc = self._start(candidate, marker, "101", lock, env)
                try:
                    self._wait_for(ready)
                    observed = [marker.read_bytes() if marker.exists() else None for _ in range(30)]
                    partial = any(
                        value not in (None, b"make-local\n101\n10\n")
                        for value in observed
                    )
                    self.assertEqual(partial, expect_partial, (name, observed))
                finally:
                    go.write_text("go")
                    out, err = proc.communicate(timeout=5)
                    self.assertEqual(proc.returncode, 0, (name, out, err))
                self.assertEqual(marker.read_bytes(), b"make-local\n101\n10\n")
                marker.unlink()

    def test_concurrent_claimers_share_the_runtime_flock(self) -> None:
        # Removing the flock is the control: B reaches its rename while A is
        # paused, and B's later rename erases A's claim.
        program = self._program()
        old = "    fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)"
        variants = [("locked", program, False)]
        if old in program:
            self.assertEqual(program.count(old), 1)
            variants.append(("unlocked-control", program.replace(old, "    pass"), True))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            marker = root / "marker"
            lock = root / "lock"
            hook = self._hook(root)
            for name, candidate, expect_second_ready in variants:
                a_ready, a_go = root / f"{name}.a.ready", root / f"{name}.a.go"
                b_ready, b_go = root / f"{name}.b.ready", root / f"{name}.b.go"
                b_open = root / f"{name}.b.lock-open"
                a = self._start(
                    candidate,
                    marker,
                    "101",
                    lock,
                    self._env(hook, marker, a_ready, a_go, root / f"{name}.a.lock-open"),
                )
                b: subprocess.Popen[str] | None = None
                try:
                    self._wait_for(a_ready)
                    b = self._start(
                        candidate,
                        marker,
                        "202",
                        lock,
                        self._env(hook, marker, b_ready, b_go, b_open),
                    )
                    self._wait_for(b_open)
                    if expect_second_ready:
                        self._wait_for(b_ready)
                    else:
                        self.assertFalse(
                            b_ready.exists(),
                            "B entered the claim while A held the flock",
                        )
                    a_go.write_text("go")
                    a_out, a_err = a.communicate(timeout=5)
                    self.assertEqual((a.returncode, a_out.strip()), (0, "owned"), a_err)
                    b_go.write_text("go")
                    b_out, b_err = b.communicate(timeout=5)
                    self.assertEqual(b.returncode, 0, b_err)
                    self.assertEqual(b_out.strip(), "owned" if expect_second_ready else "foreign")
                    self.assertEqual(
                        marker.read_bytes(),
                        b"make-local\n202\n10\n"
                        if expect_second_ready
                        else b"make-local\n101\n10\n",
                    )
                finally:
                    a_go.write_text("go")
                    b_go.write_text("go")
                    if a.poll() is None:
                        a.kill()
                        a.wait()
                    if b is not None and b.poll() is None:
                        b.kill()
                        b.wait()
                marker.unlink()

    def test_release_keeps_a_marker_whose_claim_changed(self) -> None:
        # Replacing the owner comparison with True is the unconditional-rm
        # control; it must delete the newly claimed foreign marker.
        program = self._program()
        old = "            if lines[:2] == [label, pid]:"
        unconditional = None
        if old in program:
            self.assertEqual(program.count(old), 1)
            unconditional = program.replace(old, "            if True:")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            marker = root / "marker"
            lock = root / "lock"
            claim = self._run(program, "claim", marker, "101", lock)
            self.assertEqual((claim.returncode, claim.stdout.strip()), (0, "owned"), claim.stderr)
            self.assertEqual(marker.read_bytes(), b"make-local\n101\n10\n")
            own_release = self._run(program, "release", marker, "101", lock)
            self.assertEqual(
                (own_release.returncode, own_release.stdout.strip()),
                (0, "released"),
                own_release.stderr,
            )
            self.assertFalse(marker.exists())
            claim = self._run(program, "claim", marker, "101", lock)
            self.assertEqual((claim.returncode, claim.stdout.strip()), (0, "owned"), claim.stderr)
            foreign = b"launchd\n202\n10\n"
            marker.write_bytes(foreign)
            release = self._run(program, "release", marker, "101", lock)
            self.assertEqual(
                (release.returncode, release.stdout.strip()),
                (0, "kept"),
                release.stderr,
            )
            self.assertEqual(marker.read_bytes(), foreign)
            if unconditional is not None:
                reverted = self._run(unconditional, "release", marker, "101", lock)
                self.assertEqual(
                    (reverted.returncode, reverted.stdout.strip()),
                    (0, "released"),
                    reverted.stderr,
                )
                self.assertFalse(
                    marker.exists(),
                    "unconditional removal control did not remove the foreign marker",
                )


class InstallArtifactRefusalTests(unittest.TestCase):
    """`make install-artifact` refuses before its first write on every bad input.

    Each case runs the real Makefile under a sandbox HOME with a stand-in
    artifact (a script that prints a `--version` line) and checks that the
    installed binary is byte-identical afterwards and that no pin was written.
    The last case is the control: valid inputs pass both identity checks and
    reach the pack probe, which the stand-in fails, so the refusals above are
    the checks speaking rather than the harness failing early.
    """

    REVISION = "0123456789abcdef0123456789abcdef01234567"
    INSTALLED = b"installed binary\n"

    def _run(
        self,
        *,
        omit: tuple[str, ...] = (),
        expected_sha256: str | None = None,
        expected_revision: str | None = None,
        artifact_revision: str | None = None,
        existing_pin: bytes | None = None,
    ) -> tuple[int, str, bytes, bytes | None, bool]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            work = root / "workspace"
            (work / "scripts").mkdir(parents=True)
            shutil.copy(MAKEFILE, work / "Makefile")
            shutil.copy(VERIFY_SCRIPT, work / "scripts" / VERIFY_SCRIPT.name)
            home = root / "home"
            installed = home / ".cargo" / "bin" / "kkernel"
            installed.parent.mkdir(parents=True)
            installed.write_bytes(self.INSTALLED)
            artifact = root / "artifact" / "kkernel"
            artifact.parent.mkdir()
            artifact.write_text(
                "#!/bin/sh\n"
                f"echo 'kkernel 0.0.0 (revision {artifact_revision or self.REVISION}, "
                "built 2026-01-01T00:00:00Z)'\n",
                encoding="utf-8",
            )
            artifact.chmod(0o755)
            pin_dir = root / "pins"
            if existing_pin is not None:
                pin_dir.mkdir()
                (pin_dir / "kkernel").write_bytes(existing_pin)
            args = {
                "FLEET_ARTIFACT": str(artifact),
                "EXPECTED_SHA256": expected_sha256
                or hashlib.sha256(artifact.read_bytes()).hexdigest(),
                "EXPECTED_REVISION": expected_revision or self.REVISION,
                "PIN_DIR": str(pin_dir),
            }
            for name in omit:
                del args[name]
            env = {k: v for k, v in os.environ.items() if not k.startswith("KHIVE_")}
            env["HOME"] = str(home)
            proc = subprocess.run(
                ["make", "-f", "Makefile", "install-artifact"]
                + [f"{name}={value}" for name, value in args.items()],
                cwd=work,
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            pin = pin_dir / "kkernel"
            staged = (home / ".cargo" / "bin" / "kkernel.new").exists()
            return (
                proc.returncode,
                proc.stdout + proc.stderr,
                installed.read_bytes(),
                pin.read_bytes() if pin.exists() else None,
                staged,
            )

    def _assert_refused(self, result, message: str, *, pin: bytes | None = None) -> None:
        rc, output, installed, pin_bytes, staged = result
        self.assertNotEqual(rc, 0, output)
        self.assertIn(message, output)
        self.assertEqual(installed, self.INSTALLED, output)
        self.assertEqual(pin_bytes, pin, output)
        self.assertFalse(staged, output)

    def test_refuses_without_an_artifact(self) -> None:
        self._assert_refused(self._run(omit=("FLEET_ARTIFACT",)), "FLEET_ARTIFACT is required")

    def test_refuses_without_a_pin_directory(self) -> None:
        self._assert_refused(self._run(omit=("PIN_DIR",)), "PIN_DIR is required")

    def test_refuses_a_malformed_expected_sha256(self) -> None:
        self._assert_refused(
            self._run(expected_sha256="abc"), "EXPECTED_SHA256 must be the artifact's sha256"
        )

    def test_refuses_a_malformed_expected_revision(self) -> None:
        self._assert_refused(
            self._run(expected_revision="main"), "EXPECTED_REVISION must be a git revision"
        )

    def test_refuses_an_artifact_whose_sha256_differs(self) -> None:
        self._assert_refused(self._run(expected_sha256="0" * 64), "is not EXPECTED_SHA256")

    def test_refuses_an_artifact_reporting_another_revision(self) -> None:
        self._assert_refused(
            self._run(artifact_revision="f" * 40), "not EXPECTED_REVISION " + self.REVISION
        )

    def test_never_overwrites_an_existing_pin(self) -> None:
        self._assert_refused(
            self._run(existing_pin=b"earlier pin\n"),
            "a pin is never overwritten",
            pin=b"earlier pin\n",
        )

    def test_valid_inputs_reach_the_pack_probe_and_install_nothing_when_it_fails(self) -> None:
        result = self._run()
        self._assert_refused(result, "the artifact failed the pack probe; nothing was installed")
        output = result[1]
        self.assertIn("Artifact sha256 matches EXPECTED_SHA256", output)
        self.assertIn("Artifact revision matches EXPECTED_REVISION (" + self.REVISION + ")", output)


if __name__ == "__main__":
    unittest.main()
