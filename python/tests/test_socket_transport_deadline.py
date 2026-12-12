"""`SocketTransport`'s timeout bounds the whole round trip, not each read."""

from __future__ import annotations

import json
import socket
import struct
import tempfile
import threading
import time
from pathlib import Path

import pytest

from khive.errors import TransportError
from khive.transport import SocketTransport

TIMEOUT = 0.4
# One byte every half timeout: every single read finishes inside the timeout,
# so only a deadline over the whole exchange can end the request early.
TRICKLE_INTERVAL = TIMEOUT / 2


def test_round_trip_timeout_bounds_a_trickled_response():
    payload = json.dumps({"ok": True, "padding": "x" * 40}).encode()
    frame = struct.pack(">I", len(payload)) + payload
    stop = threading.Event()
    with tempfile.TemporaryDirectory(prefix="khive-deadline-", dir="/tmp") as directory:
        path = Path(directory) / "daemon.sock"
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.bind(str(path))
        listener.listen()
        listener.settimeout(2)

        def serve():
            try:
                with listener.accept()[0] as connection:
                    connection.settimeout(2)
                    length = struct.unpack(">I", SocketTransport._read_exact(connection, 4))[0]
                    SocketTransport._read_exact(connection, length)
                    for byte in frame:
                        if stop.wait(TRICKLE_INTERVAL):
                            return
                        connection.sendall(bytes([byte]))
            except OSError:
                # The client hanging up mid-reply is the expected end.
                pass
            finally:
                listener.close()

        worker = threading.Thread(target=serve, daemon=True)
        worker.start()
        started = time.monotonic()
        try:
            with pytest.raises(TransportError, match="timed out"):
                SocketTransport(path).round_trip({"op": "ping"}, TIMEOUT)
            elapsed = time.monotonic() - started
        finally:
            stop.set()
            worker.join(timeout=3)
            listener.close()
    # The whole reply takes len(frame) * TRICKLE_INTERVAL, about 12 s.
    assert elapsed < TIMEOUT + 1.0, elapsed
    assert not worker.is_alive()
