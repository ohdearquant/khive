"""Shared MCP stdio framing and response checks for the smoke scripts.

Each script owns its child process, request IDs and request options.
"""

import json
import os


def child_env(home, source=None) -> dict[str, str]:
    """Isolate the child's configuration and force the in-process server."""
    base = os.environ if source is None else source
    env = {k: v for k, v in base.items() if not k.startswith("KHIVE_")}
    env["HOME"] = home
    env["KHIVE_NO_DAEMON"] = "1"
    return env


def _write_frame(proc, msg):
    proc.stdin.write((json.dumps(msg) + "\n").encode())
    proc.stdin.flush()


def write_request(proc, request_id, method, params):
    msg = {"jsonrpc": "2.0", "id": request_id, "method": method}
    if params is not None:
        msg["params"] = params
    _write_frame(proc, msg)


def initialize_params(client_name):
    return {
        "protocolVersion": "2024-11-05",
        "capabilities": {},
        "clientInfo": {"name": client_name, "version": "0.1.0"},
    }


def notify_initialized(proc):
    _write_frame(proc, {"jsonrpc": "2.0", "method": "notifications/initialized"})


def read_response(proc, *, closed="MCP server closed stdout"):
    line = proc.stdout.readline()
    if not line:
        raise RuntimeError(closed)
    return json.loads(line)


def request_body(resp, *, error_prefix="MCP error calling request"):
    if "error" in resp:
        raise RuntimeError(f"{error_prefix}: {resp['error']}")
    result = resp.get("result", {})
    content = result.get("content", [])
    text = content[0]["text"] if content else ""
    try:
        body = json.loads(text) if text else None
    except json.JSONDecodeError as exc:
        raise RuntimeError(f"request returned invalid JSON: {text}") from exc
    # A refused operation can set isError and still carry a usable batch reply.
    if result.get("isError") and not (
        isinstance(body, dict)
        and isinstance(body.get("results"), list)
        and isinstance(body.get("summary"), dict)
    ):
        raise RuntimeError(f"request returned protocol error: {text or '(no text)'}")
    return body


def verb_result(name, body):
    if body is None:
        raise RuntimeError(f"request returned empty body for verb {name}")
    results = body.get("results") or []
    if not results:
        raise RuntimeError(f"request returned no results for verb {name}: {body}")
    first = results[0]
    if not first.get("ok", False):
        raise RuntimeError(f"verb {name} failed: {first.get('error', '<no error string>')}")
    return first.get("result")


def failure_message(first):
    """Read both the original string form and structured domain errors."""
    err = first.get("error", "")
    if isinstance(err, dict):
        return str(err.get("message") or err)
    return err
