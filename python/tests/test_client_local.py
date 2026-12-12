from pathlib import Path

from khive import Khive
from khive.transport import SocketTransport


def test_local_connects_to_the_started_daemon(monkeypatch):
    from khive import local

    class Handle:
        socket_path = Path("/tmp/local.sock")
        started = True

        def stop(self):
            pass

    handle = Handle()
    seen = {}

    def ensure(**kwargs):
        seen.update(kwargs)
        return handle

    monkeypatch.setattr(local, "ensure_daemon", ensure)
    db = Khive.local(socket_path="/tmp/local.sock", packs=["kg"], timeout=4)
    assert seen == {"socket_path": "/tmp/local.sock", "packs": ["kg"], "timeout": 4}
    assert db.daemon is handle
    assert isinstance(db.session.transport, SocketTransport)
    assert db.session.transport.path == handle.socket_path


def test_constructor_does_not_start_a_daemon(monkeypatch):
    from khive import local

    def fail(**kwargs):
        raise AssertionError("ordinary client construction must not start a daemon")

    monkeypatch.setattr(local, "ensure_daemon", fail)
    assert Khive().daemon is None
