"""Start or reuse a local daemon."""

from __future__ import annotations

import math
import os
import subprocess
import sys
import time
from collections.abc import Sequence
from contextlib import nullcontext
from pathlib import Path
from typing import BinaryIO

from .binary import find_kkernel
from .errors import KhiveError, TransportError
from .transport import Session, SocketTransport, default_socket_path


class LocalDaemonError(KhiveError):
    """A local daemon could not be started."""


class LocalDaemonUnsupported(LocalDaemonError):
    """Local daemon startup is unavailable on this platform."""


class DaemonHandle:
    """A connection target and, when started here, its child process."""

    def __init__(self, socket_path: Path, process: subprocess.Popen | None = None) -> None:
        self.socket_path = socket_path
        self._process = process

    @property
    def started(self) -> bool:
        """Whether this handle started a daemon."""
        return self._process is not None

    def stop(self) -> None:
        """Stop the child started by this handle; leave existing daemons alone."""
        process = self._process
        if process is None or process.poll() is not None:
            return
        try:
            process.terminate()
        except ProcessLookupError:
            process.wait()
            return
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            try:
                process.kill()
            except ProcessLookupError:
                pass
            process.wait()

    def __enter__(self) -> DaemonHandle:
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.stop()


def _answers(socket_path: Path, timeout: float) -> bool:
    try:
        Session(SocketTransport(socket_path), timeout=timeout).handshake()
    except TransportError:
        return False
    return True


def _daemon_log(home: str | None) -> BinaryIO | None:
    if home is None or not home.strip():
        return None
    path = Path(home) / ".khive" / "logs" / "khived.log"
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
    except OSError:
        return None
    try:
        if path.stat().st_size >= 16 * 1024 * 1024:
            path.replace(path.with_name("khived.log.1"))
    except OSError:
        pass
    try:
        return path.open("a+b")
    except OSError:
        try:
            return path.open("ab")
        except OSError:
            return None


def ensure_daemon(
    *,
    socket_path: str | Path | None = None,
    packs: Sequence[str] | None = None,
    timeout: float = 30.0,
) -> DaemonHandle:
    """Reuse a daemon at the socket or start one and wait for its handshake.

    Omit ``packs`` to use the daemon's normal configuration. A handle only
    stops the process it starts. The timeout bounds readiness checks.
    """
    if sys.platform == "win32" or os.name != "posix":
        raise LocalDaemonUnsupported(
            "The local daemon requires Unix (Linux or macOS); use an HTTP transport on Windows."
        )
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError("timeout must be finite and positive")
    path = Path(socket_path) if socket_path is not None else default_socket_path()
    deadline = time.monotonic() + timeout
    if _answers(path, min(0.25, timeout)):
        return DaemonHandle(path)
    if time.monotonic() >= deadline:
        raise LocalDaemonError(f"Local daemon did not answer at {path} within {timeout}s")

    env = os.environ.copy()
    configured_socket = env.get("KHIVE_SOCKET")
    if socket_path is not None:
        env["KHIVE_SOCKET"] = str(path)
        if str(path) != configured_socket:
            env["KHIVE_PID"] = str(path) + ".pid"
    if env.get("KHIVE_SOCKET") and not env.get("KHIVE_PID"):
        env["KHIVE_PID"] = str(path) + ".pid"
    if env.get("KHIVE_PID") and not env.get("KHIVE_SOCKET"):
        raise LocalDaemonError("KHIVE_PID requires KHIVE_SOCKET to identify the same daemon")
    if not env.get("KHIVE_SOCKET"):
        home = env.get("HOME", "")
        profile = env.get("USERPROFILE", "")
        daemon_home = home if home.strip() else profile if profile.strip() else "."
        if path != Path(daemon_home) / ".khive" / "khived.sock":
            env["KHIVE_SOCKET"] = str(path)
            env["KHIVE_PID"] = str(path.parent / "khived.pid")
    pid_path = Path(env["KHIVE_PID"]) if env.get("KHIVE_PID") else path.parent / "khived.pid"

    command = [str(find_kkernel()), "mcp", "--daemon"]
    if packs is not None:
        if not packs:
            raise ValueError("packs must contain at least one pack when specified")
        for pack in packs:
            command.extend(["--pack", pack])
    with _daemon_log(env.get("HOME")) or nullcontext() as stderr:
        if stderr is not None:
            stderr.seek(0, os.SEEK_END)
            start_offset = stderr.tell()
        else:
            start_offset = 0
        try:
            process = subprocess.Popen(
                command,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=stderr if stderr is not None else subprocess.DEVNULL,
                start_new_session=True,
            )
        except OSError as exc:
            raise LocalDaemonError(f"Could not start the local daemon: {exc}") from exc
        handle = DaemonHandle(path, process)

        def failure(message: str) -> LocalDaemonError:
            if stderr is None:
                return LocalDaemonError(message)
            try:
                stderr.seek(0, os.SEEK_END)
                stderr.seek(max(start_offset, stderr.tell() - 8000))
                tail = stderr.read().decode("utf-8", errors="replace")[-2000:]
            except OSError:
                return LocalDaemonError(message)
            return LocalDaemonError(f"{message}\n{tail}" if tail else message)

        try:
            while True:
                returncode = process.poll()
                if returncode is not None:
                    remaining = deadline - time.monotonic()
                    if _answers(path, max(0.001, min(0.25, remaining))):
                        return DaemonHandle(path)
                    raise failure(
                        f"Local daemon exited with status {returncode} "
                        f"before answering at {path}"
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    handle.stop()
                    raise failure(f"Local daemon did not answer at {path} within {timeout}s")
                if _answers(path, min(0.25, remaining)):
                    try:
                        pid = int(pid_path.read_text().strip())
                    except (OSError, ValueError):
                        pid = None
                    returncode = process.poll()
                    if returncode is not None:
                        return DaemonHandle(path)
                    if pid == process.pid:
                        return handle
                    if pid is not None:
                        handle.stop()
                        return DaemonHandle(path)
                time.sleep(min(0.05, max(0.0, deadline - time.monotonic())))
        except BaseException:
            handle.stop()
            raise
