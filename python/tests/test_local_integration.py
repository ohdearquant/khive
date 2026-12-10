"""Local startup and record access with the installed executable."""

import os
import tempfile
import time
from pathlib import Path

import pytest

from khive import Khive, op
from khive.local import LocalDaemonUnsupported


@pytest.mark.skipif(not os.environ.get("KKERNEL"), reason="set KKERNEL to a kkernel executable")
def test_local_daemon_record_round_trip(monkeypatch):
    if os.name == "nt":
        with pytest.raises(LocalDaemonUnsupported):
            Khive.local()
        return

    # Keep socket paths short enough for Unix socket limits on macOS.
    with tempfile.TemporaryDirectory(prefix="khive-local-", dir="/tmp") as directory:
        root = Path(directory)
        config = root / "config.toml"
        config.write_text('[storage.blob]\nbackend = "fs"\nfloor_bytes = 1000000\n')
        monkeypatch.setenv("KHIVE_SOCKET", str(root / "daemon.sock"))
        monkeypatch.setenv("KHIVE_PID", str(root / "daemon.pid"))
        monkeypatch.setenv("KHIVE_LOCK", str(root / "daemon.lock"))
        monkeypatch.setenv("KHIVE_RECOVERER_LOCK", str(root / "recoverer.lock"))
        monkeypatch.setenv("KHIVE_CONFIG", str(config))
        monkeypatch.setenv("KHIVE_DB", str(root / "records.db"))
        monkeypatch.delenv("KHIVE_PACKS", raising=False)

        db = Khive.local(timeout=30)
        assert db.daemon is not None and db.daemon.started
        try:
            # The socket handshake can precede readiness of the events service.
            deadline = time.monotonic() + 30
            while True:
                try:
                    db.stats()
                    break
                except Exception:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(0.1)

            result = db.raw([op("create", kind="concept", name="local startup record")])[0]
            assert result.ok, result.error
            record = db.get(result.result["id"])
            assert record["name"] == "local startup record"

            second = Khive.local(timeout=30)
            assert second.daemon is not None and not second.daemon.started
            second.daemon.stop()
            assert db.get(result.result["id"])["name"] == "local startup record"
        finally:
            db.daemon.stop()
