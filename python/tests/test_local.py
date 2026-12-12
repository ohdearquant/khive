"""Local daemon startup and process ownership."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import textwrap
import time
from pathlib import Path

import pytest

from khive.local import LocalDaemonError, LocalDaemonUnsupported, ensure_daemon
import khive.local as local
from khive.transport import Session, SocketTransport


@pytest.fixture(autouse=True)
def temporary_home(monkeypatch, tmp_path):
    monkeypatch.setenv("HOME", str(tmp_path))


def _binary(
    directory: Path,
    *,
    answer: bool,
    claim_pid: bool = True,
    stderr_text: str = "",
    exit_status: int | None = None,
) -> Path:
    path = directory / "kkernel"
    script = '''\
import json, os, socket, struct, sys, time
from pathlib import Path

path = os.environ["KHIVE_SOCKET"]
Path(path + ".args").write_text(json.dumps({
    "args": sys.argv[1:], "pid_path": os.environ["KHIVE_PID"], "pid": os.getpid()
}))
sys.stderr.write(STDERR_TEXT)
sys.stderr.flush()
if EXIT_STATUS is not None:
    sys.exit(EXIT_STATUS)
if CLAIM_PID:
    Path(os.environ["KHIVE_PID"]).write_text(str(os.getpid()))
if not ANSWER:
    time.sleep(60)
    sys.exit(0)

listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
listener.bind(path)
listener.listen()
while True:
    conn, _ = listener.accept()
    with conn:
        def read(n):
            data = b""
            while len(data) < n:
                chunk = conn.recv(n - len(data))
                if not chunk:
                    return data
                data += chunk
            return data
        header = read(4)
        if len(header) != 4:
            continue
        length = struct.unpack(">I", header)[0]
        read(length)
        response = json.dumps({"ok": True, "served_config_id": "test"}).encode()
        conn.sendall(struct.pack(">I", len(response)) + response)
'''
    path.write_text(
        f"#!{sys.executable}\nANSWER = {answer!r}\nCLAIM_PID = {claim_pid!r}\n"
        f"STDERR_TEXT = {stderr_text!r}\nEXIT_STATUS = {exit_status!r}\n"
        + textwrap.dedent(script)
    )
    path.chmod(0o755)
    return path


def test_start_reuse_and_stop_only_owned_process(monkeypatch):
    if os.name != "posix":
        with pytest.raises(LocalDaemonUnsupported):
            ensure_daemon()
        return
    with tempfile.TemporaryDirectory(prefix="khive-local-", dir="/tmp") as tmp:
        root = Path(tmp)
        path = root / "s"
        monkeypatch.setenv("KKERNEL", str(_binary(root, answer=True, stderr_text="daemon started")))
        monkeypatch.setenv("KHIVE_SOCKET", str(path))
        monkeypatch.delenv("KHIVE_PID", raising=False)
        first = ensure_daemon(packs=["kg", "gtd"], timeout=5)
        try:
            assert first.started
            assert first.socket_path == path
            started = json.loads(Path(str(path) + ".args").read_text())
            assert started["args"] == ["mcp", "--daemon", "--pack", "kg", "--pack", "gtd"]
            assert started["pid_path"] == str(path) + ".pid"
            log = Path(os.environ["HOME"]) / ".khive" / "logs" / "khived.log"
            assert log.read_text() == "daemon started"
            second = ensure_daemon(timeout=2)
            assert not second.started
            second.stop()
            assert Session(SocketTransport(path), timeout=1).handshake() == "test"
        finally:
            first.stop()
        assert first._process.poll() is not None
        first.stop()


def test_timeout_stops_child(monkeypatch):
    if os.name != "posix":
        with pytest.raises(LocalDaemonUnsupported):
            ensure_daemon()
        return
    with tempfile.TemporaryDirectory(prefix="khive-local-", dir="/tmp") as tmp:
        root = Path(tmp)
        path = root / "s"
        stderr_text = "discarded prefix" + "a" * 2000 + " end"
        monkeypatch.setenv("KKERNEL", str(_binary(root, answer=False, stderr_text=stderr_text)))
        monkeypatch.setenv("KHIVE_SOCKET", str(path))
        monkeypatch.setenv("KHIVE_PID", str(root / "custom.pid"))
        with pytest.raises(LocalDaemonError, match="did not answer") as exc:
            ensure_daemon(timeout=0.5)
        assert str(exc.value).split("\n", 1)[1] == stderr_text[-2000:]
        log = Path(os.environ["HOME"]) / ".khive" / "logs" / "khived.log"
        assert log.read_text() == stderr_text
        started = json.loads(Path(str(path) + ".args").read_text())
        assert started["args"] == ["mcp", "--daemon"]
        assert started["pid_path"] == str(root / "custom.pid")
        with pytest.raises(ProcessLookupError):
            os.kill(started["pid"], 0)


def test_early_exit_reports_status_and_stderr(monkeypatch):
    if os.name != "posix":
        return
    with tempfile.TemporaryDirectory(prefix="khive-local-", dir="/tmp") as tmp:
        root = Path(tmp)
        log = Path(os.environ["HOME"]) / ".khive" / "logs" / "khived.log"
        log.parent.mkdir(parents=True)
        log.write_text("previous output\n")
        monkeypatch.setenv(
            "KKERNEL", str(_binary(root, answer=False, stderr_text="daemon refused", exit_status=23))
        )
        monkeypatch.setenv("KHIVE_SOCKET", str(root / "s"))
        monkeypatch.delenv("KHIVE_PID", raising=False)
        start = time.monotonic()
        with pytest.raises(LocalDaemonError, match="exited with status 23") as exc:
            ensure_daemon(timeout=10)
        assert time.monotonic() - start < 5
        assert str(exc.value).split("\n", 1)[1] == "daemon refused"
        assert log.read_text() == "previous output\ndaemon refused"


def test_log_rotates_at_size_limit(monkeypatch):
    if os.name != "posix":
        return
    with tempfile.TemporaryDirectory(prefix="khive-local-", dir="/tmp") as tmp:
        root = Path(tmp)
        log = Path(os.environ["HOME"]) / ".khive" / "logs" / "khived.log"
        log.parent.mkdir(parents=True)
        with log.open("wb") as existing:
            existing.seek(16 * 1024 * 1024 - 4)
            existing.write(b"old!")
        backup = log.with_name("khived.log.1")
        backup.write_text("older output")
        monkeypatch.setenv(
            "KKERNEL", str(_binary(root, answer=False, stderr_text="new output", exit_status=23))
        )
        monkeypatch.setenv("KHIVE_SOCKET", str(root / "s"))
        monkeypatch.delenv("KHIVE_PID", raising=False)
        with pytest.raises(LocalDaemonError, match="exited with status 23") as exc:
            ensure_daemon(timeout=5)
        assert str(exc.value).split("\n", 1)[1] == "new output"
        assert log.read_text() == "new output"
        assert backup.stat().st_size == 16 * 1024 * 1024
        with backup.open("rb") as rotated:
            rotated.seek(-4, os.SEEK_END)
            assert rotated.read() == b"old!"


def test_blank_home_opens_no_log(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    assert local._daemon_log("") is None
    assert local._daemon_log("  ") is None
    assert list(tmp_path.iterdir()) == []


def test_windows_reports_unsupported(monkeypatch):
    monkeypatch.setattr(sys, "platform", "win32")
    with pytest.raises(LocalDaemonUnsupported, match="Windows"):
        ensure_daemon()


@pytest.mark.parametrize("exit_status", [None, 23])
def test_other_daemon_wins_startup_race(monkeypatch, exit_status):
    if os.name != "posix":
        return
    with tempfile.TemporaryDirectory(prefix="khive-local-", dir="/tmp") as tmp:
        root = Path(tmp)
        path = root / "s"
        pid_path = root / "daemon.pid"
        first_dir = root / "first"
        first_dir.mkdir()
        incumbent_binary = _binary(first_dir, answer=True)
        child_binary = _binary(
            root, answer=False, claim_pid=False, stderr_text="already running", exit_status=exit_status
        )
        monkeypatch.setenv("KHIVE_SOCKET", str(path))
        monkeypatch.setenv("KHIVE_PID", str(pid_path))
        popen = subprocess.Popen
        incumbents = []
        children = []

        def find_after_incumbent_started():
            incumbent = popen([str(incumbent_binary)], start_new_session=True)
            incumbents.append(incumbent)
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                if local._answers(path, 0.1):
                    return child_binary
                time.sleep(0.01)
            raise AssertionError("daemon did not answer")

        def start_child(*args, **kwargs):
            child = popen(*args, **kwargs)
            children.append(child)
            if exit_status is not None:
                assert child.wait(timeout=5) == exit_status
            return child

        monkeypatch.setattr(local, "find_kkernel", find_after_incumbent_started)
        monkeypatch.setattr(local.subprocess, "Popen", start_child)
        try:
            handle = ensure_daemon(timeout=5)
            assert not handle.started
            handle.stop()
            assert children[0].poll() is not None
            assert incumbents[0].poll() is None
            assert Session(SocketTransport(path), timeout=1).handshake() == "test"
        finally:
            for process in children + incumbents:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=5)


@pytest.mark.parametrize("timeout", [0, -1, float("inf"), float("nan")])
def test_timeout_must_be_finite_and_positive(timeout):
    if os.name != "posix":
        return
    with pytest.raises(ValueError, match="finite and positive"):
        ensure_daemon(timeout=timeout)
