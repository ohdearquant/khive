"""Offline worker startup diagnostics; no child, socket or daemon is started."""

import contextlib
import io
import json
import pathlib
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

from scripts.perf import bench_load_harness as harness


class WorkerStartupStderrTests(unittest.TestCase):
    def prepare(self, directory, payload, code=17):
        path = pathlib.Path(directory) / "worker-t2-w3.stderr.log"
        path.write_bytes(payload)
        proc = Mock()
        proc.poll.return_value = code
        if code is None:
            proc.wait.side_effect = subprocess.TimeoutExpired("fake", 0.1)
        return proc, path

    def test_closed_startup_keeps_last_4096_bytes_with_replacement_in_failure_and_stderr(self):
        # The tail starts midway through a UTF-8 character, so byte-based truncation
        # must use replacement rather than failing or reading the whole file.
        payload = b"old diagnostic must disappear\n" * 400 + b"\xc3\xa9" + b"z" * 4095
        expected = payload[-4096:].decode("utf-8", errors="replace")
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, payload)
            stderr = io.StringIO()
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake", side_effect=EOFError("before ready")), \
                    contextlib.redirect_stderr(stderr):
                result = harness._run_worker("fake", 2, 3, {}, "warn", directory, 1, False, {})
        self.assertIn("exit=17", result.crashed)
        self.assertTrue(result.crashed.endswith(expected))
        self.assertNotIn("old diagnostic", result.crashed)
        self.assertTrue(expected.startswith("\ufffd"))
        detail = harness.format_worker_error(2, 3, result.crashed)
        self.assertEqual(stderr.getvalue(), detail + "\n")
        report = json.loads(json.dumps({"smoke_errors": [detail]}))
        self.assertEqual(report["smoke_errors"], [detail])
        proc.stdin.close.assert_called_once()
        proc.wait.assert_called_once_with(timeout=5)

    def test_open_setup_failure_carries_tail_to_driver_exception_and_stderr(self):
        error = EOFError("startup EOF")
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, b"pack refusal\ninvalid UTF-8: \xff\n", code=1)
            stderr = io.StringIO()
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake", side_effect=error), \
                    contextlib.redirect_stderr(stderr):
                with self.assertRaisesRegex(RuntimeError, "pack refusal") as caught:
                    harness._prepare_open_worker(
                        "fake", 2, 3, {}, "warn", directory, {}, threading.Event(),
                    )
        self.assertIs(caught.exception.__cause__, error)
        self.assertEqual(stderr.getvalue(), str(caught.exception) + "\n")
        self.assertIn("\ufffd", str(caught.exception))
        # main's existing driver-level failure reporter retains this exception.
        self.assertIn("pack refusal", f"driver-level exception: {caught.exception!r}")
        proc.kill.assert_called_once()
        proc.wait.assert_called_once_with(timeout=5)

    def test_exited_frontend_during_attribution_is_still_a_startup_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, b"attribution startup refusal\n")
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake"), \
                    patch.object(harness, "_attribution_probe", side_effect=EOFError("attribution")), \
                    contextlib.redirect_stderr(io.StringIO()):
                result = harness._run_worker("fake", 2, 3, {}, "warn", directory, 0, True, {})
        self.assertIn("attribution startup refusal", result.crashed)

    def test_post_ready_runtime_failure_keeps_existing_error_without_startup_tail(self):
        error = RuntimeError("runtime request failed")
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, b"must not be called a startup failure\n")
            stderr = io.StringIO()
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake"), \
                    patch.object(harness, "_pick_op", return_value=Mock(side_effect=error)), \
                    patch.object(harness, "_record_startup_exit") as record, \
                    contextlib.redirect_stderr(stderr):
                result = harness._run_worker("fake", 2, 3, {}, "warn", directory, 1, False, {})
        self.assertEqual(result.crashed, repr(error))
        record.assert_not_called()
        self.assertEqual(stderr.getvalue(), "")

    def test_stdout_closure_can_precede_a_reapable_exit(self):
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, b"strict startup refusal")
            proc.poll.return_value = None
            proc.wait.return_value = 17
            stderr = io.StringIO()
            with (
                patch.object(harness, "_spawn_worker_proc", return_value=proc),
                patch.object(harness.bpd, "_handshake",
                             side_effect=RuntimeError("MCP binary closed stdout unexpectedly")),
                contextlib.redirect_stderr(stderr),
            ):
                result = harness._run_worker("fake", 2, 3, {}, "warn", directory, 0, False, {})
        self.assertIn("strict startup refusal", result.crashed)
        self.assertIn("strict startup refusal", stderr.getvalue())
        self.assertEqual(proc.wait.call_args_list[0].kwargs, {"timeout": 0.1})

    def test_live_startup_error_is_not_reclassified_as_an_exited_frontend(self):
        error = RuntimeError("handshake refused while alive")
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, b"unrelated live diagnostic", code=None)
            stderr = io.StringIO()
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake", side_effect=error), \
                    contextlib.redirect_stderr(stderr):
                with self.assertRaises(RuntimeError) as caught:
                    harness._prepare_open_worker(
                        "fake", 2, 3, {}, "warn", directory, {}, threading.Event(),
                    )
        self.assertIs(caught.exception, error)
        self.assertEqual(stderr.getvalue(), "")

    def test_unavailable_stderr_keeps_original_failure_and_reports_the_gap(self):
        with tempfile.TemporaryDirectory() as directory:
            proc, path = self.prepare(directory, b"")
            path.unlink()
            stderr = io.StringIO()
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake", side_effect=EOFError("original EOF")), \
                    contextlib.redirect_stderr(stderr):
                result = harness._run_worker("fake", 2, 3, {}, "warn", directory, 1, False, {})
        self.assertIn("original EOF", result.crashed)
        self.assertIn("stderr unavailable", result.crashed)
        self.assertIn(result.crashed, stderr.getvalue())

    def test_successful_open_setup_does_not_read_or_emit_stderr(self):
        with tempfile.TemporaryDirectory() as directory:
            proc, _ = self.prepare(directory, b"ordinary startup log", code=None)
            stderr = io.StringIO()
            with patch.object(harness, "_spawn_worker_proc", return_value=proc), \
                    patch.object(harness.bpd, "_handshake"), \
                    patch.object(harness, "_record_startup_exit") as record, \
                    contextlib.redirect_stderr(stderr):
                actual, result = harness._prepare_open_worker(
                    "fake", 2, 3, {}, "warn", directory, {}, threading.Event(),
                )
        self.assertIs(actual, proc)
        self.assertIsNone(result.crashed)
        record.assert_not_called()
        self.assertEqual(stderr.getvalue(), "")
        proc.kill.assert_not_called()


if __name__ == "__main__":
    unittest.main()
