#!/usr/bin/env python3
"""Concurrency load-harness driver — the acceptance-gate measurement substrate.

Drives many concurrent agent connections across many tenant namespaces against
ONE warm daemon, mixed read/write, and observes the nine gate dimensions
across four channels:

  1. worker-stderr scrape       — fallback events logged by each front-end
  2. client-measured latency    — per-op round-trip timing
  3. client op-results/readback — write outcomes + attribution readback
  4. daemon-frame snapshot      — the one frame-dependent, probe-gated channel

Two embedder modes:
  --mode real   uses the installed/production `kkernel` binary (real
                embedder, Metal-backed on macOS). Acquires the machine-wide
                Metal-GPU serialization lock before touching the daemon.
  --mode bench  uses a `kkernel-bench` binary built with the bench-embedder
                cargo feature (FNV-1a hash, no GPU, no lock needed). Must be
                built separately; see the runbook.

Oracle channel (daemon-frame snapshot): the driver speaks the daemon's Unix
socket protocol directly to read gauges that are not yet exposed by any
merged wire field. It PROBES for support first (send a request carrying a
`metrics_only` field the current server doesn't know about yet, see if the
response grows a `metrics` key) and degrades cleanly to "PENDING" when the
field is not yet honored, rather than erroring or hanging. It never asserts a
dimension's threshold — it *observes* and reports.

This script never claims a dimension "passed". The smoke result (exit code)
only reflects whether the concurrency plumbing itself ran without crashing.

Safety:
  - A fresh temp DB is created per run; the live ~/.khive/khive.db is never
    touched (guarded the same way as bench_pipeline_daemon.py).
  - All daemon/front-end processes are terminated on exit; the scratch
    directory is removed unless --keep is passed.

Pack posture:
  - The hermetic reduced smoke runs the 7-pack default; the `session` pack is
    omitted because its lazily-applied mirror schema fails bootstrap recall on
    a single-file scratch DB and its background writes would confound the
    reduced-scale gauges. Pass the full production set via `--packs` for the
    acceptance run against a real multi-pack config.
"""

from __future__ import annotations

import argparse
import contextlib
import fcntl
import functools
import inspect
import json
import math
import os
import pathlib
import random
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from collections import Counter, deque
from concurrent.futures import ThreadPoolExecutor
from concurrent.futures import TimeoutError as FutureTimeoutError

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import bench_pipeline_daemon as bpd  # noqa: E402  (reuse framing/lifecycle helpers)
import bench_readback as br  # noqa: E402
import mcp_bench_client as mbc  # noqa: E402  (shared MCP/daemon client plumbing, PR2)

REPO_ROOT = pathlib.Path(__file__).parent.parent.parent

# ── Wire protocol constants (mirrors crates/khive-runtime/src/daemon.rs) ──────
PROTOCOL_VERSION = mbc.PROTOCOL_VERSION
# Pack posture for the spawned scratch daemon (feeds KHIVE_PACKS). Pinned explicitly here rather
# than reused from bpd._DEFAULT_PACKS so the config_id/registry surface is stated, not inherited.
#
# The hermetic reduced smoke excludes `session` (the 8th production-default pack). Its mirror
# applies schema lazily and runs periodic warm ticks against a background backend; on a single-file
# scratch DB that path fails bootstrap recall (`fts_notes` vtable construction), and its background
# writes would also confound the reduced-scale WAL / write-queue gauges this harness reads. The full
# acceptance run against a real multi-pack config opts session back in via `--packs` (see below).
DEFAULT_PACKS = "kg,gtd,memory,brain,comm,schedule,knowledge"
PRODUCTION_PACKS = "kg,gtd,memory,brain,comm,schedule,knowledge,session,git,code"

# ── Metal GPU serialization (machine-wide convention; real-embedder mode only)
METAL_GPU_LOCK_PATH = os.environ.get("METAL_GPU_LOCK_PATH", "/tmp/lion-metal-gpu-test.lock")
METAL_GPU_LOCK_TIMEOUT_S = float(os.environ.get("METAL_GPU_LOCK_TIMEOUT_S", "1800"))  # 30 min

_assert_not_live_db = bpd._assert_not_live_db
_read_pid_file = bpd._read_pid_file
_pid_alive = bpd._pid_alive
_argv_is_khive_daemon = bpd._argv_is_khive_daemon
_pct = bpd._pct


# ── Metal GPU advisory-lock helper ────────────────────────────────────────────


def _lsof_lock_holder(path: pathlib.Path) -> str | None:
    try:
        out = subprocess.check_output(
            ["lsof", "-t", str(path)], stderr=subprocess.DEVNULL
        ).decode().strip()
        return out.replace("\n", ",") or None
    except Exception:
        return None


def acquire_metal_gpu_lock(timeout_s: float = METAL_GPU_LOCK_TIMEOUT_S):
    """Acquire the exclusive advisory flock serializing Metal-GPU-driving
    processes on this machine. Bounded wait; fails LOUD (raises SystemExit)
    rather than hanging or silently proceeding under contention — concurrent
    GPU work corrupts both timing and numerics for every party involved.

    Only called in --mode real. Bench-embedder mode never touches the GPU and
    must not take this lock.
    """
    path = pathlib.Path(METAL_GPU_LOCK_PATH)
    path.parent.mkdir(parents=True, exist_ok=True)
    fh = open(path, "w")  # noqa: SIM115 — handle must outlive this function (flock lifetime)
    deadline = time.monotonic() + timeout_s
    waited = False
    while True:
        try:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            if waited:
                print(f"[gpu-lock] acquired {path} after waiting", flush=True)
            return fh
        except BlockingIOError:
            waited = True
            if time.monotonic() >= deadline:
                holder = _lsof_lock_holder(path)
                fh.close()
                raise SystemExit(
                    f"FATAL: could not acquire exclusive Metal-GPU lock {path} "
                    f"within {timeout_s:.0f}s. Another GPU-driving process appears "
                    f"to hold it{f' (pid(s): {holder})' if holder else ''}. "
                    "Refusing to proceed — never bypass this lock."
                ) from None
            time.sleep(2.0)


def release_metal_gpu_lock(fh) -> None:
    if fh is None:
        return
    try:
        fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
    except Exception:
        pass
    fh.close()


# ── Raw daemon-socket framing (oracle probe channel only) ─────────────────────
#
# Every other channel goes through the existing front-end binary (stdio MCP).
# This is the one place we speak the daemon's Unix-socket wire protocol
# directly in Python, because the oracle channel needs a `metrics_only` frame
# field the stdio/MCP surface has no verb for. Implementation now lives in
# mcp_bench_client.py (PR2 shared client module); these names stay so the rest
# of this file (and any external caller) is unaffected by the move.

_recv_exact = mbc.recv_exact
_raw_daemon_roundtrip = mbc.raw_daemon_roundtrip
_base_daemon_frame = mbc.base_daemon_frame
probe_oracle_channel = mbc.probe_metrics_snapshot


# ── generic nested-value lookup (attribution readback, dim 8) ────────────────


def _find_value_anywhere(obj, key: str):
    """DFS for the first occurrence of `key` in a nested dict/list, returning
    its value. Used for the attribution readback check so the harness does
    not hardcode one exact response shape.
    """
    if isinstance(obj, dict):
        if key in obj:
            return obj[key]
        for v in obj.values():
            found = _find_value_anywhere(v, key)
            if found is not None:
                return found
    elif isinstance(obj, list):
        for item in obj:
            found = _find_value_anywhere(item, key)
            if found is not None:
                return found
    return None


# ── worker op menu ─────────────────────────────────────────────────────────────

_RECALL_PHRASES = [
    "concurrency load harness daemon socket frame perf driver",
    "namespace attribution actor write stamp tenant readback",
    "write queue backpressure watchdog timeout typed error",
    "WAL checkpoint pages floor pin oldest transaction age",
    "brain slot resolve profile compose knowledge domain",
]

_COMPOSE_PHRASES = [
    # auto-compose requires >= 10 words per query (khive-pack-knowledge validation)
    "concurrency load harness tenant alternation namespace attribution write backpressure gauge",
    "warm daemon socket frame protocol version config identity coherence check",
    "write ahead log checkpoint floor pin threshold oldest transaction age gauge",
]


_WRITER_REFUSAL_CODES = {
    "writer_pool_checkout_timeout", "writer_queue_saturated", "writer_task_begin_busy",
}


class OpOutcome:
    __slots__ = ("op", "ok", "latency_us", "error", "error_code", "failure_class", "timeout_ms", "ack")

    def __init__(self, op, ok, latency_us, error=None, *, wire_error=None):
        self.op = op
        self.ok = ok
        self.latency_us = latency_us
        self.error = error
        self.error_code = None
        self.failure_class = None if ok else "other_failed"
        self.timeout_ms = None
        self.ack = None
        if not ok and isinstance(wire_error, dict):
            code = wire_error.get("code")
            self.error_code = code if isinstance(code, str) else None
            timeout_ms = wire_error.get("timeout_ms")
            self.timeout_ms = timeout_ms if type(timeout_ms) is int else None
            if (self.error_code == "write_outcome_unknown"
                    or wire_error.get("request_state") == "side_effects_unknown"):
                self.failure_class = "outcome_unknown"
            elif self.error_code in _WRITER_REFUSAL_CODES and wire_error.get("retryable") is True:
                self.failure_class = "store_refused"


def _timed_call(proc, verb, args, request_id=None, accept=None, capture=None, refusal_details=None) -> OpOutcome:
    t0 = time.perf_counter_ns()
    try:
        result = bpd._call_verb(proc, verb, args, request_id=request_id,
                                **({"presentation": "verbose"} if capture is not None else {}))
        elapsed_us = (time.perf_counter_ns() - t0) // 1000
        if accept is not None and not accept(result):
            wire_error = refusal_details(result) if refusal_details is not None else None
            return OpOutcome(verb, False, elapsed_us, f"unexpected result: {json.dumps(result)[:300]}",
                             wire_error=wire_error)
    except Exception as exc:
        elapsed_us = (time.perf_counter_ns() - t0) // 1000
        wire_error = exc.error if isinstance(exc, mbc.VerbFailure) else None
        return OpOutcome(verb, False, elapsed_us, str(exc), wire_error=wire_error)
    outcome = OpOutcome(verb, True, elapsed_us)
    if capture is not None:
        outcome.ack = capture(verb, args, result)
    return outcome


def _op_recall(proc, tenant, i, request_id=None):
    return _timed_call(proc, "memory.recall", {"query": random.choice(_RECALL_PHRASES), "limit": 5},
                       request_id)


def _op_knowledge_search(proc, tenant, i, request_id=None):
    return _timed_call(proc, "knowledge.search", {"query": random.choice(_RECALL_PHRASES), "limit": 5},
                       request_id)


def _op_knowledge_compose(proc, tenant, i, request_id=None):
    return _timed_call(
        proc, "knowledge.compose", {"query": random.choice(_COMPOSE_PHRASES), "max_tokens": 1500},
        request_id,
    )


def _op_remember(proc, tenant, i, request_id=None):
    return _timed_call(
        proc,
        "memory.remember",
        {
            "content": f"loadharness probe note tenant={tenant} i={i} id={uuid.uuid4().hex[:8]}",
            "memory_type": "episodic",
            "salience": 0.3,
            "decay_factor": 0.02,
        },
        request_id,
    )


def _op_create_entity(proc, tenant, i, request_id=None):
    return _timed_call(
        proc,
        "create",
        {
            "kind": "entity",
            "entity_kind": "concept",
            "name": f"loadharness-concept-tenant{tenant}-{i}-{uuid.uuid4().hex[:8]}",
            "description": "load-harness synthetic concept for concurrency probing",
        },
        request_id,
    )


# The writer sink reports drops only in its heartbeat (default every 5 minutes). A kept sink directory shortens it and
# the run waits two heartbeats after the last arrival, so the drop counter covers every row the run enqueued. The
# extra second covers the daemon's shutdown after the last heartbeat, which the heartbeat period does not bound.
SINK_HEARTBEAT_MS = 1000
SINK_SETTLE_S = 2 * SINK_HEARTBEAT_MS / 1000 + 1.0

# The daemon reads these names in crates/khive-db/src/timeout_sink.rs; a test compares them with that file.
ATTEMPT_LOG_ENV = "KHIVE_WRITER_ATTEMPT_LOG"
CAPTURE_MIN_ENV = "KHIVE_WRITER_CAPTURE_REQUEST_ID_MIN"
CAPTURE_MAX_ENV = "KHIVE_WRITER_CAPTURE_REQUEST_ID_MAX_EXCLUSIVE"
SINK_DIR_ENV = "KHIVE_WRITER_TIMEOUT_SINK_DIR"
SINK_HEARTBEAT_ENV = "KHIVE_WRITER_TIMEOUT_SINK_HEARTBEAT_MS"

# A drain timeout is a load reading only if both the worker and the original scratch daemon are still running.
# f7_sweep.py reads a failed run as a reading only when every error is this one.
DRAIN_TIMEOUT_CRASH = "open-loop drain exceeded --worker-timeout"
DEFAULT_WORKER_TIMEOUT_S = 120.0
FIXTURE_WRITE_ATTEMPTS = 5
# Bound startup and fixture writers independently of measured worker concurrency.
FIXTURE_SETUP_CONCURRENCY = 4

# The F7 transaction shapes (ADR-135 F7, #6743), one verb each. Every one is a write.
BULK_INGEST_MEMBERS = 100
UPDATE_FIXTURE_DESCRIPTION = "load-harness one-row mutation fixture"


def _op_audit_append(proc, tenant, i, request_id=None, capture=None):
    # One immutable row appended to a per-tenant log; no embedding.
    return _timed_call(
        proc, "stream.append",
        {"stream": f"f7-audit-t{tenant}", "record": {"tenant": tenant, "i": i, "event": "load-harness audit"},
         "embed": False},
        request_id, capture=capture,
    )


def _op_read_receipt(proc, tenant, i, request_id=None, fixtures=None, capture=None):
    # Marks one unread inbound message of the tenant's actor, each message once.
    try:
        message_id = fixtures["receipts"].popleft()
    except (TypeError, KeyError, IndexError):
        return OpOutcome("comm.mark_read", False, 0, "read-receipt fixture pool exhausted")
    return _timed_call(proc, "comm.mark_read", {"ids": [message_id]}, request_id,
                       accept=lambda result: isinstance(result, dict) and result.get("marked_count") == 1,
                       capture=capture, refusal_details=_mark_read_refusal_details)


def _mark_read_refusal_details(result):
    members = result.get("results") if isinstance(result, dict) else None
    if not isinstance(members, list) or len(members) != 1 or not isinstance(members[0], dict):
        return None
    details = members[0].get("mark_error_details")
    if not isinstance(details, dict):
        return None
    if details.get("domain_disposition") == "unknown":
        return {**details, "request_state": "side_effects_unknown"}
    return details


def _op_one_row_mutation(proc, tenant, i, request_id=None, fixtures=None, capture=None):
    # The read-back arm assigns each update a one-shot fixture so a later update cannot hide its effect.
    entity_id = fixtures["update_ids"].popleft() if capture is not None else fixtures["entity_id"]
    return _timed_call(
        proc, "update",
        {"id": entity_id, "description": f"load-harness mutation i={i} {uuid.uuid4().hex[:8]}"},
        request_id, capture=capture,
    )


def _op_comm_send(proc, tenant, i, request_id=None, capture=None):
    return _timed_call(
        proc, "comm.send",
        {"to": f"tenant_{tenant}_peer", "content": f"load-harness message tenant={tenant} i={i}"},
        request_id, capture=capture,
    )


def _op_bulk_ingest(proc, tenant, i, request_id=None, capture=None):
    members = [{"op": "append", "stream": f"f7-ingest-t{tenant}", "record": {"i": i, "member": member}}
               for member in range(BULK_INGEST_MEMBERS)]
    return _timed_call(proc, "stream.batch", {"ops": members, "atomic": True}, request_id,
                       accept=lambda result: isinstance(result, dict) and result.get("committed") is True,
                       capture=capture)


# weighted read-heavy op menu (recall-dominant), steady write fraction
_OP_MENU = [
    (_op_recall, 0.40),
    (_op_knowledge_search, 0.15),
    (_op_knowledge_compose, 0.10),
    (_op_remember, 0.15),
    (_op_create_entity, 0.10),
]
_OP_NAMES = {
    _op_recall: "memory.recall",
    _op_knowledge_search: "knowledge.search",
    _op_knowledge_compose: "knowledge.compose",
    _op_remember: "memory.remember",
    _op_create_entity: "create",
    _op_audit_append: "stream.append",
    _op_read_receipt: "comm.mark_read",
    _op_one_row_mutation: "update",
    _op_comm_send: "comm.send",
    _op_bulk_ingest: "stream.batch",
}
_F7_SHAPES = [_op_audit_append, _op_read_receipt, _op_one_row_mutation, _op_comm_send, _op_bulk_ingest]
# --mix names: the default read-heavy menu, each F7 shape alone, and the five shapes in equal parts.
MIXES = {
    "read-heavy": _OP_MENU,
    "audit-append": [(_op_audit_append, 1.0)],
    "read-receipt": [(_op_read_receipt, 1.0)],
    "one-row-mutation": [(_op_one_row_mutation, 1.0)],
    "comm-send": [(_op_comm_send, 1.0)],
    "bulk-ingest": [(_op_bulk_ingest, 1.0)],
    "f7": [(fn, 1.0) for fn in _F7_SHAPES],
}
_WRITE_OPS = {"memory.remember", "create", "stream.append", "comm.mark_read", "update", "comm.send", "stream.batch"}


def _pick_op(menu=_OP_MENU):
    r = random.uniform(0, sum(w for _, w in menu))
    upto = 0.0
    for fn, w in menu:
        upto += w
        if r <= upto:
            return fn
    return menu[-1][0]


def plan_arrivals(menu, operations, pick=_pick_op):
    """Draw every arrival's op before the run, so fixtures can be sized to the plan."""
    return [pick(menu) for _ in range(operations)]


def _page_inbox_ids(proc):
    ids, offset = [], 0
    while True:
        page = bpd._call_verb(proc, "comm.inbox", {"limit": 200, "offset": offset, "fields": ["full_id"]})
        ids.extend(message["full_id"] for message in page.get("messages", []))
        if not page.get("has_more"):
            return ids
        offset = page["next_offset"]


def _call_fixture_write(proc, verb, args, deadline):
    """Retry only a typed pre-admission refusal before measurement starts."""
    for attempt in range(1, FIXTURE_WRITE_ATTEMPTS + 1):
        if time.monotonic() >= deadline:
            raise RuntimeError(f"fixture {verb} exceeded the setup deadline")
        try:
            return bpd._call_verb(proc, verb, args)
        except mbc.VerbFailure as error:
            wire = error.error
            if not isinstance(wire, dict):
                raise
            delay_ms = wire.get("retry_after_ms")
            if (wire.get("code") != "writer_queue_saturated" or wire.get("retryable") is not True
                    or wire.get("request_state") == "side_effects_unknown"
                    or wire.get("domain_disposition") == "unknown"
                    or type(delay_ms) is not int or delay_ms <= 0):
                raise
            if attempt == FIXTURE_WRITE_ATTEMPTS:
                raise RuntimeError(f"fixture {verb} exhausted {attempt} attempts after writer saturation") from error
            if delay_ms >= 1000 * (deadline - time.monotonic()):
                raise RuntimeError(f"fixture {verb} retry delay exceeds the remaining setup budget") from error
            time.sleep(delay_ms / 1000)


def _prepare_fixtures(proc, tenant, idx, planned, receipt_pool, update_pool=None, update_count=0,
                      *, capture_acks=False, setup_deadline=None):
    """Create the rows the planned arrivals act on, before arrival zero.

    `planned` counts arrivals per op over the whole run. Any worker of a tenant may serve any of them, so the
    tenant's first worker fills the tenant's shared receipt pool with one unread message per planned receipt.
    """
    if setup_deadline is None:
        setup_deadline = time.monotonic() + DEFAULT_WORKER_TIMEOUT_S
    fixtures = {}
    actor = None
    if idx == 0 and (capture_acks or planned.get("comm.mark_read")):
        actor = bpd._call_verb(proc, "whoami", {})["actor_id"]
        if not isinstance(actor, str) or not actor:
            raise RuntimeError(f"read-back fixtures: tenant {tenant} has no resolved actor")
        if capture_acks:
            fixtures["readback_actor"] = actor
    if update_pool is not None:
        fixtures["update_ids"] = update_pool
        if idx == 0:
            for start in range(0, update_count, 100):
                count = min(100, update_count - start)
                batch = _call_fixture_write(proc, "create", {"items": [
                    {"kind": "concept", "name": f"f7-readback-t{tenant}-{i}",
                     "description": UPDATE_FIXTURE_DESCRIPTION}
                    for i in range(start, start + count)
                ]}, setup_deadline)
                ids = [row["result"]["full_id"] for row in batch["results"] if row["ok"]]
                if len(ids) != count or len(set(ids)) != count:
                    raise RuntimeError(f"readback fixtures: expected {count} new update IDs for tenant {tenant}")
                update_pool.extend(ids)
    elif planned.get("update"):
        created = _call_fixture_write(proc, "create", {
            "kind": "concept", "name": f"f7-fixture-t{tenant}-w{idx}-{uuid.uuid4().hex[:8]}",
            "description": UPDATE_FIXTURE_DESCRIPTION,
        }, setup_deadline)
        fixtures["entity_id"] = created["id"]
    if planned.get("comm.mark_read"):
        fixtures["receipts"] = receipt_pool
        if idx == 0:
            wanted = planned["comm.mark_read"]
            for n in range(wanted):
                _call_fixture_write(proc, "comm.send", {"to": actor, "content": f"receipt fixture {n}",
                                                        "self_send": True}, setup_deadline)
            ids = _page_inbox_ids(proc)
            if len(ids) != wanted or len(set(ids)) != wanted:
                raise RuntimeError(f"read-receipt fixtures: sent {wanted} messages to tenant {tenant}, "
                                   f"its inbox lists {len(set(ids))} distinct unread")
            receipt_pool.extend(ids)
            if capture_acks:
                fixtures["readback_receipt_ids"] = frozenset(ids)
    return fixtures


def _attribution_probe(proc, tenant) -> dict:
    """dim-8 attribution readback: send a message as this tenant's connection,
    read it back, and check the DURABLY STORED record attributes it consistently.

    This does NOT assert a specific expected actor STRING. Empirically (this
    worktree, ADR-096's `serve.rs` explicit-namespace fill rule,
    `resolved.actor_id = Some(ns)` whenever an explicit non-local `--namespace`
    is passed): a front-end's own `actor_id` collapses to its `--namespace`
    value, and a per-session `KHIVE_ACTOR` env var (the mechanism this
    harness's spec recommends for actor pinning) is NOT consulted in that case
    — tier 1 (CLI namespace) short-circuits before tier 3 (`KHIVE_ACTOR`) is
    ever reached. So `tenant_N_actor` (what a naive reading of the spec would
    expect) never appears; `tenant_N` does. That is a real, worth-flagging
    finding about the current attribution-pinning mechanism, not a harness
    bug — see the runbook / PR notes.

    What IS meaningfully checkable without depending on that mechanism's exact
    string convention: (a) the value echoed at send time durably persists
    unchanged in the stored record (write-then-read consistency), and (b)
    distinct tenants get distinct attributed identities (no cross-tenant
    collapse/bleed). The caller aggregates (b) across all tenants.
    """
    probe_id = uuid.uuid4().hex[:12]
    try:
        send_result = bpd._call_verb(
            proc,
            "comm.send",
            {
                "to": f"loadharness-sink-{tenant}",
                "content": f"loadharness attribution probe {probe_id}",
                "subject": "loadharness-probe",
            },
        )
    except Exception as exc:
        return {"tenant": tenant, "status": "send-error", "detail": str(exc)}

    full_id = send_result.get("full_id") if isinstance(send_result, dict) else None
    if not full_id:
        return {"tenant": tenant, "status": "send-error", "detail": f"no full_id in send result: {send_result}"}
    sent_from = send_result.get("from")

    try:
        readback = bpd._call_verb(proc, "get", {"id": full_id})
    except Exception as exc:
        return {"tenant": tenant, "status": "readback-error", "detail": str(exc)}

    stored_from_actor = _find_value_anywhere(readback, "from_actor")

    if stored_from_actor is None:
        return {"tenant": tenant, "status": "no-from_actor-in-readback", "sent_from": sent_from}
    if stored_from_actor != sent_from:
        return {
            "tenant": tenant,
            "status": "readback-inconsistent",
            "sent_from": sent_from,
            "stored_from_actor": stored_from_actor,
        }
    return {"tenant": tenant, "status": "consistent", "attributed_actor": stored_from_actor}


# ── worker lifecycle ──────────────────────────────────────────────────────────


class WorkerResult:
    def __init__(self, tenant, idx):
        self.tenant = tenant
        self.idx = idx
        self.outcomes: list[OpOutcome] = []
        self.attribution: dict | None = None
        self.crashed: str | None = None
        self.stderr_path: str | None = None
        self.fixtures: dict | None = None
        self.capture_acks = False


STARTUP_STDERR_TAIL_BYTES = 4096


def _record_startup_exit(result, proc, error):
    """Keep diagnostics only for a front-end observed to exit before worker readiness."""
    if proc is None:
        return False
    code = proc.poll()
    if code is None:
        # A closed stdout pipe can be observable just before the child is reaped.
        try:
            code = proc.wait(timeout=0.1)
        except subprocess.TimeoutExpired:
            return False
    try:
        with open(result.stderr_path, "rb") as stream:
            stream.seek(0, os.SEEK_END)
            stream.seek(max(0, stream.tell() - STARTUP_STDERR_TAIL_BYTES))
            tail = stream.read(STARTUP_STDERR_TAIL_BYTES).decode("utf-8", errors="replace")
    except OSError as exc:
        tail = f"[stderr unavailable: {exc}]"
    result.crashed = (
        f"{error!r}; worker exited before ready (exit={code}); "
        f"stderr tail (last {STARTUP_STDERR_TAIL_BYTES} bytes):\n{tail}"
    )
    print(format_worker_error(result.tenant, result.idx, result.crashed), file=sys.stderr)
    return True


def _spawn_worker_proc(binary, tenant, base_env, log_level, stderr_path):
    env = {**base_env, "KHIVE_ACTOR": f"tenant_{tenant}_actor"}
    with open(stderr_path, "wb") as stderr_fh:
        proc = subprocess.Popen(
            [binary, "mcp", "--namespace", f"tenant_{tenant}", "--log", log_level],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=stderr_fh,
            env=env,
        )
    # child keeps its own dup'd fd; we scrape the file after this handle closes
    return proc


def _run_worker(binary, tenant, idx, base_env, log_level, tmpdir, ops_per_worker, is_leader, proc_registry):
    result = WorkerResult(tenant, idx)
    stderr_path = os.path.join(tmpdir, f"worker-t{tenant}-w{idx}.stderr.log")
    result.stderr_path = stderr_path
    proc = None
    ready = False
    try:
        proc = _spawn_worker_proc(binary, tenant, base_env, log_level, stderr_path)
        proc_registry[(tenant, idx)] = proc  # so a future-timeout can kill a wedged read
        bpd._handshake(proc)

        if is_leader:
            result.attribution = _attribution_probe(proc, tenant)

        ready = True
        for i in range(ops_per_worker):
            fn = _pick_op()
            result.outcomes.append(fn(proc, tenant, i))
    except Exception as exc:
        result.crashed = repr(exc)
        if not ready:
            _record_startup_exit(result, proc, exc)
    finally:
        if proc is not None:
            with contextlib.suppress(Exception):
                proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
    return result


# An arrival's request id is (run prefix << REQUEST_ID_SEQUENCE_BITS) | sequence, so ids are unique within a run
# and two runs with different random prefixes never share one. The server's per-attempt writer rows carry the id.
REQUEST_ID_SEQUENCE_BITS = 20


def new_request_id_prefix(rng=random):
    return rng.randrange(1, 1 << 32)


def arrival_request_id(prefix, sequence):
    if prefix is None:
        return None
    if not 0 <= sequence < (1 << REQUEST_ID_SEQUENCE_BITS):
        raise ValueError(f"arrival sequence {sequence} does not fit {REQUEST_ID_SEQUENCE_BITS} bits")
    return (prefix << REQUEST_ID_SEQUENCE_BITS) | sequence


def arrival_schedule(operations, rate, burst_size=0, burst_every_s=0.0):
    """Offsets from arrival zero for every arrival, each with the burst it belongs to (None for a steady arrival).

    Steady arrivals keep `rate`; every `burst_every_s` seconds `burst_size` more arrive at the same instant, ahead of
    the steady arrival due then. The schedule ends at `operations` arrivals, so bursts shorten the run.
    """
    if burst_size < 0 or (burst_size and not (math.isfinite(burst_every_s) and burst_every_s > 0)):
        raise ValueError("a burst needs a positive size and a positive interval")
    out, steady, burst = [], 0, 1
    while len(out) < operations:
        due = steady / rate
        if burst_size and burst * burst_every_s <= due:
            out.extend([(burst * burst_every_s, burst)] * min(burst_size, operations - len(out)))
            burst += 1
            continue
        out.append((due, None))
        steady += 1
    return out


@functools.lru_cache(maxsize=None)
def _takes_fixtures(fn):
    params = inspect.signature(fn).parameters
    return "fixtures" in params or any(p.kind is inspect.Parameter.VAR_KEYWORD for p in params.values())


def _execute_arrival(worker, fn, sequence, clock, request_id=None):
    proc, result = worker
    started = clock()
    kwargs = {"request_id": request_id}
    # A worker holds fixtures for the whole mix; only the ops that declare the parameter are handed them.
    if result.fixtures is not None and _takes_fixtures(fn):
        kwargs["fixtures"] = result.fixtures
    if result.capture_acks:
        kwargs["capture"] = functools.partial(br.capture_ack, request_id, result.tenant)
    try:
        outcome = fn(proc, result.tenant, sequence, **kwargs)
    except Exception as exc:
        outcome = OpOutcome(_OP_NAMES[fn], False, (clock() - started) * 1_000_000, repr(exc))
    return outcome, started, clock()


def _utc_text(seconds):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(seconds)) + f".{int(seconds % 1 * 1000):03d}Z"


def _drive_open_loop(workers, pool, rate, operations, drain_timeout, *,
                     pick_op=_pick_op, clock=time.monotonic, sleep=time.sleep, request_id_prefix=None,
                     menu=_OP_MENU, wall_clock=time.time, schedule=None, tenant_routes=None):
    if (not math.isfinite(rate) or rate <= 0 or operations < 0
            or not math.isfinite(drain_timeout) or drain_timeout < 0):
        raise ValueError("arrival rate must be finite and positive; operation count and drain timeout nonnegative")
    if request_id_prefix is not None and operations > (1 << REQUEST_ID_SEQUENCE_BITS):
        raise ValueError(f"at most {1 << REQUEST_ID_SEQUENCE_BITS} arrivals carry request ids in one run")
    started = clock()
    started_wall = wall_clock()
    if schedule is None:
        offered_duration = operations / rate
    else:
        if len(schedule) != operations:
            raise ValueError("the arrival schedule must hold one entry per operation")
        offered_duration = schedule[-1][0] + 1 / rate if schedule else 0.0
    records = []
    pending = {}
    idle = list(range(len(workers)))

    def reap():
        for future, (slot, record) in list(pending.items()):
            if not future.done():
                continue
            try:
                outcome, began, ended = future.result()
                workers[slot][1].outcomes.append(outcome)
                record.update(state="completed" if outcome.ok else "failed",
                              started_s=began - started, finished_s=ended - started,
                              latency_us=outcome.latency_us, error=outcome.error,
                              failure_class=outcome.failure_class, error_code=outcome.error_code,
                              timeout_ms=outcome.timeout_ms)
            except Exception as exc:
                record.update(state="failed", finished_s=clock() - started, error=repr(exc),
                              failure_class="other_failed")
            idle.append(slot)
            del pending[future]

    for sequence in range(operations):
        offset, burst = (sequence / rate, None) if schedule is None else schedule[sequence]
        scheduled = started + offset
        sleep(max(0.0, scheduled - clock()))
        reap()
        fn = pick_op()
        request_id = arrival_request_id(request_id_prefix, sequence)
        record = dict(sequence=sequence, request_id=request_id, op=_OP_NAMES[fn], burst=burst,
                      scheduled_s=scheduled - started,
                      offered_s=clock() - started, started_s=None, finished_s=None,
                      tenant=None, worker=None, latency_us=None, state="outstanding", error=None)
        records.append(record)
        tenant = None if tenant_routes is None else tenant_routes.get(sequence)
        idle_index = (0 if idle else None) if tenant is None else next(
            (index for index, slot in enumerate(idle) if workers[slot][1].tenant == tenant), None
        )
        if idle_index is None:
            record.update(state="refused", finished_s=clock() - started,
                          error="client concurrency capacity exhausted")
            continue
        slot = idle.pop(idle_index)
        record.update(tenant=workers[slot][1].tenant, worker=workers[slot][1].idx)
        try:
            future = pool.submit(_execute_arrival, workers[slot], fn, sequence, clock, request_id)
            pending[future] = (slot, record)
        except Exception as exc:
            idle.append(slot)
            record.update(state="failed", finished_s=clock() - started, error=repr(exc),
                          failure_class="other_failed")

    sleep(max(0.0, started + offered_duration - clock()))
    drain_deadline = clock() + drain_timeout
    while pending:
        reap()
        if not pending or clock() >= drain_deadline:
            break
        sleep(min(0.01, drain_deadline - clock()))
    finished = clock()
    finished_wall = wall_clock()
    observed_duration = max(offered_duration, finished - started)
    counts = {state: sum(row["state"] == state for row in records)
              for state in ("completed", "failed", "refused", "outstanding")}
    counts["submitted"] = len(records)
    by_class = {}
    weights_sum = sum(w for _, w in menu)
    for fn, weight in menu:
        op = _OP_NAMES[fn]
        rows = [row for row in records if row["op"] == op]
        saturations = [row for row in rows if row.get("error_code") == "writer_queue_saturated"
                       and row.get("failure_class") == "store_refused"]
        by_class[op] = {
            "submitted": len(rows),
            **{state: sum(row["state"] == state for row in rows)
               for state in ("completed", "failed", "refused", "outstanding")},
            **{kind: sum(row.get("failure_class") == kind for row in rows)
               for kind in ("store_refused", "outcome_unknown", "other_failed")},
            "queue_saturated": len(saturations),
            "saturation_reply_roundtrip_micros": max(
                (row["latency_us"] for row in saturations), default=None
            ),
            "configured_offered_rate_per_s": rate * weight / weights_sum,
            "offered_rate_per_s": len(rows) / offered_duration if offered_duration else 0.0,
            "achieved_rate_per_s": sum(row["state"] == "completed" for row in rows) / observed_duration
            if observed_duration else 0.0,
        }
    return {
        "mode": "open-loop", "configured_rate_per_s": rate,
        "request_id_prefix": request_id_prefix, "request_id_sequence_bits": REQUEST_ID_SEQUENCE_BITS,
        "status": "drain_timeout" if counts["outstanding"] else "drained",
        "max_in_flight": len(workers), "overflow_policy": "refuse immediately; no client queue",
        "counts": counts, "classes": by_class, "records": records,
        "offered_duration_s": offered_duration, "observed_duration_s": observed_duration,
        "window_utc": {"start": _utc_text(started_wall), "end": _utc_text(max(finished_wall, started_wall + observed_duration))},
        "measurement_stop_monotonic_s": finished,
        "drain_timeout_s": drain_timeout,
        "warmup_boundary": {
            "monotonic_s": started, "discarded_arrivals": 0,
            "condition": "bootstrap remember/recall and daemon engagement; every worker handshake and leader attribution probe complete",
        },
        "cache_state": {
            "process": "warm daemon; front-ends handshaken before arrival zero",
            "sqlite": "daemon pooled connections; SQLite page cache uncontrolled",
            "os_page_cache": "uncontrolled",
        },
        "write_workload": {
            "classes": [_OP_NAMES[fn] for fn, _ in menu if _OP_NAMES[fn] in _WRITE_OPS],
            "bulk_ingest_members": BULK_INGEST_MEMBERS if any(fn is _op_bulk_ingest for fn, _ in menu) else None,
            "backpressure": "client capacity refusal; daemon errors remain failed outcomes",
            "residency_mode": "one shared warmed daemon",
            "embedding_status": "mode-selected daemon embedder; no text-only write override",
            "vector_dimensionality": "UNMEASURED", "tail_cap_parameters": "UNMEASURED",
            "evidence_status": "exploratory until dimensionality and all tail caps are recorded with the run plan",
        },
    }


def _prepare_open_worker(binary, tenant, idx, base_env, log_level, tmpdir, proc_registry, stop,
                         planned=None, receipt_pool=None, update_pool=None, update_count=0, capture_acks=False,
                         setup_deadline=None):
    result = WorkerResult(tenant, idx)
    result.capture_acks = capture_acks
    result.stderr_path = os.path.join(tmpdir, f"worker-t{tenant}-w{idx}.stderr.log")
    proc = _spawn_worker_proc(binary, tenant, base_env, log_level, result.stderr_path)
    proc_registry[(tenant, idx)] = proc
    try:
        if stop.is_set():
            raise RuntimeError("open-loop setup stopped")
        bpd._handshake(proc)
        if idx == 0:
            result.attribution = _attribution_probe(proc, tenant)
        if capture_acks or (planned and (planned.get("update") or planned.get("comm.mark_read"))):
            result.fixtures = _prepare_fixtures(
                proc, tenant, idx, planned or {}, receipt_pool, update_pool, update_count,
                capture_acks=capture_acks, setup_deadline=setup_deadline,
            )
    except BaseException as exc:
        startup_exit = isinstance(exc, Exception) and _record_startup_exit(result, proc, exc)
        with contextlib.suppress(Exception):
            proc.kill()
            proc.wait(timeout=5)
        if startup_exit:
            raise RuntimeError(format_worker_error(tenant, idx, result.crashed)) from exc
        raise
    return proc, result


def _verify_open_loop_acks(workers, pool, arrival, timeout, control):
    acks = [outcome.ack for _, worker in workers for outcome in worker.outcomes if outcome.ack is not None]
    captured_ids = {ack["request_id"] for ack in acks}
    for row in arrival["records"]:
        if row["state"] == "completed" and row["request_id"] not in captured_ids:
            acks.append({"request_id": row["request_id"], "tenant": row["tenant"], "op": row["op"],
                         "effects": [], "capture_error": "successful arrival has no captured receipt"})
    acks.sort(key=lambda ack: ack["request_id"])
    leaders = {worker.tenant: (proc, worker.fixtures or {}) for proc, worker in workers if worker.idx == 0}
    fixture_context = {
        "actor_by_tenant": {tenant: fixtures.get("readback_actor") for tenant, (_, fixtures) in leaders.items()},
        "receipt_ids_by_tenant": {
            tenant: fixtures.get("readback_receipt_ids") for tenant, (_, fixtures) in leaders.items()
        },
    }
    target = next((ack for ack in acks if ack["op"] == "update" and not ack["capture_error"]), None) if control else None
    deadline = time.monotonic() + timeout

    def read(tenant, verb, args):
        try:
            return bpd._call_verb(leaders[tenant][0], verb, args, presentation="verbose")
        except mbc.VerbFailure as error:
            if isinstance(error.error, dict) and error.error.get("kind") == "not_found":
                raise br.ReadbackNotFound() from error
            raise

    def verify():
        if target is not None:
            before = br.verify_acknowledgements([target], read, deadline=deadline, **fixture_context)
            if before["found"] != 1:
                raise RuntimeError("negative-control update was not present before reversal")
            bpd._call_verb(leaders[target["tenant"]][0], "update", {
                "id": target["effects"][0]["id"], "description": UPDATE_FIXTURE_DESCRIPTION,
            }, presentation="verbose")
        return br.verify_acknowledgements(acks, read, deadline=deadline, **fixture_context)

    def incomplete(reason):
        unverified = [{**ack, "capture_error": reason} for ack in acks]
        report = br.verify_acknowledgements(unverified, read)
        report.update(status="incomplete", detail=reason)
        return report

    if arrival["counts"]["outstanding"]:
        report = incomplete("arrivals did not drain")
    elif control and target is None:
        report = incomplete("no acknowledged update is available for the negative control")
    else:
        try:
            report = pool.submit(verify).result(timeout=max(0.0, deadline - time.monotonic()))
        except FutureTimeoutError:
            report = incomplete("read-back exceeded the worker timeout")
        except Exception as error:
            report = incomplete(f"read-back or control failed ({type(error).__name__})")

    for op in arrival["classes"]:
        report["classes"].setdefault(op, dict(acknowledged=0, found=0, missing=0, unverified=0))
    control_id = target["request_id"] if target is not None else None
    report["control_request_id"] = control_id
    expected_missing = [] if control_id is None else [control_id]
    report["passed"] = (
        bool(acks) and report["status"] != "incomplete" and report["missing_request_ids"] == expected_missing
    )
    if control_id is not None and report["passed"]:
        report["passed"] = report["missing_requests"][0]["effects"] == [
            {"id": target["effects"][0]["id"], "reason": "record description differs"},
        ]
    arrival["readback"] = report


def _run_open_workers(binary, jobs, base_env, log_level, tmpdir, proc_registry,
                      operations, rate, worker_timeout, *, daemon_pid, menu=_OP_MENU, schedule=None,
                      readback=False, readback_control=False, request_id_prefix=None):
    plan = plan_arrivals(menu, operations)
    planned = Counter(_OP_NAMES[fn] for fn in plan)
    receipt_pools = {tenant: deque() for tenant, _ in jobs}
    tenant_routes = {}
    if readback:
        tenants = list(receipt_pools)
        update_sequences = (sequence for sequence, fn in enumerate(plan) if fn is _op_one_row_mutation)
        tenant_routes = {sequence: tenants[index % len(tenants)] for index, sequence in enumerate(update_sequences)}
    update_counts = Counter(tenant_routes.values())
    update_pools = {tenant: deque() for tenant in receipt_pools} if readback else {}
    pool = ThreadPoolExecutor(max_workers=len(jobs))
    stop = threading.Event()
    prepared = {}
    try:
        # Setup is not the measured workload: retain every connection for arrival
        # zero, but admit only one bounded wave of handshakes/fixture writers at a
        # time. Start tenant leaders together because they seed the shared fixtures.
        # Tenant-major setup would spend most waves waiting for just one leader.
        setup_jobs = sorted(jobs, key=lambda job: job[1])
        setup_waves = math.ceil(len(jobs) / FIXTURE_SETUP_CONCURRENCY)
        setup_deadline = time.monotonic() + worker_timeout * setup_waves
        for start in range(0, len(setup_jobs), FIXTURE_SETUP_CONCURRENCY):
            wave_deadline = min(setup_deadline, time.monotonic() + worker_timeout)
            wave = setup_jobs[start:start + FIXTURE_SETUP_CONCURRENCY]
            futures = {
                (tenant, idx): pool.submit(
                    _prepare_open_worker, binary, tenant, idx, base_env,
                    log_level, tmpdir, proc_registry, stop, planned, receipt_pools[tenant],
                    update_pools.get(tenant), update_counts[tenant], readback, wave_deadline,
                )
                for tenant, idx in wave
            }
            for job, future in futures.items():
                prepared[job] = future.result(timeout=max(0.0, wave_deadline - time.monotonic()))
        # Arrival routing still receives the original tenant-major worker list.
        workers = [prepared[job] for job in jobs]
        arrival = _drive_open_loop(workers, pool, rate, operations, worker_timeout,
                                   request_id_prefix=(new_request_id_prefix() if request_id_prefix is None
                                                      else request_id_prefix),
                                   pick_op=iter(plan).__next__, menu=menu, schedule=schedule,
                                   **({"tenant_routes": tenant_routes} if readback else {}))
        if arrival["counts"]["outstanding"]:
            # Check both processes before teardown closes the worker pipes.
            current_daemon_pid, _ = _read_pid_file(base_env["KHIVE_PID"])
            daemon_live = (
                current_daemon_pid == daemon_pid and _pid_alive(daemon_pid) and _argv_is_khive_daemon(daemon_pid)
            )
            outstanding = {(row["tenant"], row["worker"]) for row in arrival["records"]
                           if row["state"] == "outstanding"}
            for proc, result in workers:
                if (result.tenant, result.idx) not in outstanding:
                    continue
                code = proc.poll()
                if code is not None:
                    result.crashed = f"worker process exited ({code}) with arrivals outstanding"
                elif not daemon_live:
                    result.crashed = f"scratch daemon (pid {daemon_pid}) could not be verified alive at the drain timeout"
                else:
                    result.crashed = DRAIN_TIMEOUT_CRASH
        if readback:
            _verify_open_loop_acks(workers, pool, arrival, worker_timeout, readback_control)
        return [result for _, result in workers], arrival
    finally:
        stop.set()
        pool.shutdown(wait=False, cancel_futures=True)
        for tenant, idx in jobs:
            proc = proc_registry.get((tenant, idx))
            if proc is not None:
                with contextlib.suppress(Exception):
                    if proc.poll() is None:
                        proc.kill()
        pool.shutdown(wait=True, cancel_futures=True)
        for tenant, idx in jobs:
            proc = proc_registry.get((tenant, idx))
            if proc is not None:
                with contextlib.suppress(Exception):
                    proc.wait(timeout=5)


# ── main driver ────────────────────────────────────────────────────────────────


def format_worker_error(tenant, worker, detail):
    return f"tenant={tenant} worker={worker}: {detail}"


def _resolve_binary(mode: str) -> str:
    if mode == "bench":
        binary = os.environ.get(
            "KKERNEL_BENCH_BINARY", str(REPO_ROOT / "crates" / "target" / "release" / "kkernel-bench")
        )
        if not pathlib.Path(binary).exists():
            print(f"FATAL: bench binary not found at {binary!r}. Build with:", file=sys.stderr)
            print("  cd crates && cargo build --release -p kkernel --features bench-embedder", file=sys.stderr)
            print("  cp crates/target/release/kkernel crates/target/release/kkernel-bench", file=sys.stderr)
            sys.exit(2)
        return binary

    binary = os.environ.get("KKERNEL_BINARY")
    if binary:
        return binary
    cargo_bin = pathlib.Path.home() / ".cargo" / "bin" / "kkernel"
    if cargo_bin.exists():
        return str(cargo_bin)
    release_bin = REPO_ROOT / "crates" / "target" / "release" / "kkernel"
    if release_bin.exists():
        return str(release_bin)
    print(
        "FATAL: no real kkernel binary found. Set KKERNEL_BINARY, install to "
        "~/.cargo/bin/kkernel, or build with: cd crates && cargo build --release -p kkernel",
        file=sys.stderr,
    )
    sys.exit(2)


def _fallback_lines(stderr_path: str) -> list[str]:
    try:
        with open(stderr_path, errors="replace") as f:
            return [line for line in f if "daemon_fallback" in line]
    except Exception:
        return []


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--mode", choices=["real", "bench"], default="real")
    ap.add_argument("--workers", type=int, default=100)
    ap.add_argument("--tenants", type=int, default=20)
    ap.add_argument("--ops-per-worker", type=int, default=20)
    ap.add_argument("--worker-timeout", type=float, default=DEFAULT_WORKER_TIMEOUT_S)
    ap.add_argument("--arrival-rate", type=float, default=None,
                    help="open-loop total operations/second; refuses arrivals when all worker connections are busy")
    ap.add_argument("--mix", choices=sorted(MIXES), default="read-heavy",
                    help="named op mix; every mix but read-heavy needs --arrival-rate (fixtures are sized to the "
                         "open-loop plan)")
    ap.add_argument("--burst-size", type=int, default=0,
                    help="open loop: this many extra arrivals at the same instant every --burst-every seconds")
    ap.add_argument("--burst-every", type=float, default=0.0)
    ap.add_argument("--sink-dir", default=None,
                    help="directory for the daemon's writer sink files (KHIVE_WRITER_TIMEOUT_SINK_DIR); kept after the run")
    ap.add_argument("--writer-attempt-log", action="store_true",
                    help="set KHIVE_WRITER_ATTEMPT_LOG=1 on the daemon: one writer_attempt row per writer attempt; needs "
                         "--sink-dir. Without it the variable is removed from the spawned environment")
    ap.add_argument("--writer-capture-arrivals", action="store_true",
                    help="scope attempt/saturation telemetry to this open-loop arrival cohort, excluding setup "
                         "and read-back; needs --writer-attempt-log and 1..1048576 planned arrivals")
    ap.add_argument("--write-routing", choices=["strict"],
                    help="require every logical write to use the scratch daemon's writer queue")
    ap.add_argument("--write-queue-capacity", type=int)
    ap.add_argument("--write-admission-deadline-ms", type=int)
    ap.add_argument("--verify-acks", action="store_true",
                    help="read back each acknowledged F7 write on the same scratch tenant after drain")
    ap.add_argument("--readback-negative-control", action="store_true",
                    help="revert one acknowledged update fixture before read-back and require its exact missing ID")
    ap.add_argument("--log-level", default="warn")
    ap.add_argument(
        "--packs",
        default=DEFAULT_PACKS,
        help=(
            "comma-separated KHIVE_PACKS for the spawned daemon (default: the 7-pack hermetic "
            f"reduced-smoke set). Full production posture is '{PRODUCTION_PACKS}'; pass it "
            "explicitly for the acceptance run against a real multi-pack config (the hermetic "
            "single-file smoke omits `session` — see the module docstring)."
        ),
    )
    ap.add_argument("--keep", action="store_true", help="do not tear down the scratch daemon/dir on exit")
    ap.add_argument("--report", default=None, help="optional path to also write the JSON report")
    args = ap.parse_args()

    if args.arrival_rate is not None and (
        not math.isfinite(args.arrival_rate) or args.arrival_rate <= 0
        or args.workers <= 0 or args.tenants <= 0 or args.ops_per_worker < 0
        or not math.isfinite(args.worker_timeout) or args.worker_timeout <= 0
    ):
        ap.error("open-loop rate, workers, tenants and timeout must be finite/positive; ops-per-worker nonnegative")
    if args.burst_size and (args.arrival_rate is None or args.burst_size < 0
                            or not math.isfinite(args.burst_every) or args.burst_every <= 0):
        ap.error("--burst-size needs --arrival-rate and a positive --burst-every")
    if args.writer_attempt_log and not args.sink_dir:
        ap.error("--writer-attempt-log needs --sink-dir, so the attempt rows land where the report reads them")
    if args.writer_capture_arrivals and (
        not args.writer_attempt_log or args.arrival_rate is None
        or not 0 < args.workers * args.ops_per_worker <= (1 << REQUEST_ID_SEQUENCE_BITS)
    ):
        ap.error("--writer-capture-arrivals needs --writer-attempt-log, open-loop mode "
                 "and 1..1048576 planned arrivals")
    admission = (args.write_routing, args.write_queue_capacity, args.write_admission_deadline_ms)
    if any(value is not None for value in admission) and (
        None in admission or args.arrival_rate is None or args.write_queue_capacity <= 0
        or not 100 <= args.write_admission_deadline_ms <= 10_000
    ):
        ap.error("explicit writer admission needs open-loop strict routing, positive queue capacity "
                 "and a deadline from 100 to 10000 ms")
    if args.mix != "read-heavy" and args.arrival_rate is None:
        ap.error(f"--mix {args.mix} needs --arrival-rate: its fixtures are sized to the open-loop arrival plan")
    if args.verify_acks and (args.arrival_rate is None or args.mix == "read-heavy"):
        ap.error("--verify-acks needs an open-loop F7 mix")
    if args.readback_negative_control and (
        not args.verify_acks or not any(fn is _op_one_row_mutation for fn, _ in MIXES[args.mix])
    ):
        ap.error("--readback-negative-control needs --verify-acks and a mix with updates")

    if args.workers % args.tenants != 0:
        print(
            f"FATAL: --workers ({args.workers}) must be an exact multiple of --tenants ({args.tenants})",
            file=sys.stderr,
        )
        return 2
    workers_per_tenant = args.workers // args.tenants

    # Choose before the first process starts, without consuming the operation menu's RNG.
    capture_prefix = new_request_id_prefix(random.SystemRandom()) if args.writer_capture_arrivals else None
    capture_range = None if capture_prefix is None else {
        "request_id_min": capture_prefix << REQUEST_ID_SEQUENCE_BITS,
        "request_id_max_exclusive": (capture_prefix << REQUEST_ID_SEQUENCE_BITS) + args.workers * args.ops_per_worker,
    }

    binary = _resolve_binary(args.mode)
    print(f"Using {args.mode}-embedder binary: {binary}", flush=True)

    gpu_lock_fh = None
    if args.mode == "real":
        print(f"Acquiring Metal-GPU lock {METAL_GPU_LOCK_PATH} (bounded {METAL_GPU_LOCK_TIMEOUT_S:.0f}s)...", flush=True)
        gpu_lock_fh = acquire_metal_gpu_lock()
        print("[gpu-lock] acquired", flush=True)

    tmpdir = tempfile.mkdtemp(prefix="khive-loadharness-")
    db_path = os.path.join(tmpdir, "loadharness.db")
    sock_path = os.path.join(tmpdir, "khived.sock")
    pid_path_file = os.path.join(tmpdir, "khived.pid")
    lock_path = os.path.join(tmpdir, "khived.recovery.lock")
    _assert_not_live_db(db_path)

    # An empty, explicit --config file makes every spawned process hermetic:
    # it stops khive's project-anchored config discovery (walking up from cwd
    # looking for .khive/config.toml) from picking up an ambient project
    # config. That matters twice over: an ambient config declaring multiple
    # [[backends]] makes --db/KHIVE_DB ambiguous (hard error), and an ambient
    # [actor] id would outrank (and silently defeat) this harness's per-tenant
    # KHIVE_ACTOR pinning (config-file actor id is tier 2, KHIVE_ACTOR is only
    # the tier-3 fallback). Empty file means "define nothing" — normal env-var
    # driven defaults apply, no ambiguity.
    scratch_config_path = os.path.join(tmpdir, "loadharness-config.toml")
    pathlib.Path(scratch_config_path).write_text("")

    base_env = {**os.environ}
    base_env["KHIVE_DB"] = db_path
    base_env["KHIVE_SOCKET"] = sock_path
    base_env["KHIVE_PID"] = pid_path_file
    base_env["KHIVE_LOCK"] = lock_path
    base_env["KHIVE_PACKS"] = args.packs
    base_env["KHIVE_AUDIT_SUCCESS_ROWS"] = "all"
    base_env["KHIVE_DAEMON_STRICT"] = "1"
    base_env["KHIVE_WRITE_QUEUE"] = "1"
    base_env["KHIVE_CONFIG"] = scratch_config_path
    if args.write_routing is not None:
        base_env["KHIVE_WRITE_ROUTING"] = args.write_routing
        base_env["KHIVE_WRITE_QUEUE_CAPACITY"] = str(args.write_queue_capacity)
        base_env["KHIVE_WRITE_ADMISSION_DEADLINE_MS"] = str(args.write_admission_deadline_ms)
    base_env.pop("KHIVE_NO_DAEMON", None)
    base_env.pop(ATTEMPT_LOG_ENV, None)
    base_env.pop(CAPTURE_MIN_ENV, None)
    base_env.pop(CAPTURE_MAX_ENV, None)
    if args.sink_dir:
        pathlib.Path(args.sink_dir).mkdir(parents=True, exist_ok=True)
        base_env[SINK_DIR_ENV] = str(pathlib.Path(args.sink_dir).resolve())
        base_env[SINK_HEARTBEAT_ENV] = str(SINK_HEARTBEAT_MS)
    if args.writer_attempt_log:
        base_env[ATTEMPT_LOG_ENV] = "1"
    if capture_range is not None:
        base_env[CAPTURE_MIN_ENV] = str(capture_range["request_id_min"])
        base_env[CAPTURE_MAX_ENV] = str(capture_range["request_id_max_exclusive"])

    report: dict = {
        "meta": {
            "mode": args.mode,
            "workers": args.workers,
            "tenants": args.tenants,
            "workers_per_tenant": workers_per_tenant,
            "ops_per_worker": args.ops_per_worker,
            "git_sha": bpd._git_sha(),
            "started_at": bpd._iso_now(),
            "db_path": db_path,
            "run_posture": "KHIVE_DAEMON_STRICT=1 KHIVE_WRITE_QUEUE=1",
        },
        "smoke_result": "FAIL",
        "smoke_errors": [],
    }
    if args.arrival_rate is not None:
        report["arrival"] = {
            "mode": "open-loop", "status": "setup_incomplete", "warmup_boundary": None,
            "counts": {"submitted": 0, "completed": 0, "failed": 0, "refused": 0, "outstanding": 0},
        }
        if capture_range is not None:
            report["arrival"]["writer_capture"] = capture_range

    bootstrap_proc = None
    worker_procs: dict = {}
    try:
        # ── bootstrap: bring up the shared warm daemon once, verify engagement
        print("Spawning bootstrap front-end to warm the shared daemon...", flush=True)
        bootstrap_proc = subprocess.Popen(
            [binary, "mcp", "--log", args.log_level],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=base_env,
        )
        bpd._handshake(bootstrap_proc)
        bpd._call_verb(
            bootstrap_proc,
            "memory.remember",
            {"content": "loadharness bootstrap warmup note", "memory_type": "episodic", "salience": 0.3, "decay_factor": 0.02},
        )
        bpd._call_verb(bootstrap_proc, "memory.recall", {"query": "loadharness bootstrap warmup", "limit": 3})

        deadline = time.time() + 5.0
        while not pathlib.Path(sock_path).exists() and time.time() < deadline:
            time.sleep(0.1)
        bpd.assert_daemon_engaged(sock_path, pid_path_file, db_path, label="loadharness-bootstrap")
        mbc.require_all_audit_success_rows(bootstrap_proc)
        if args.arrival_rate is not None:
            daemon_pid, _ = _read_pid_file(pid_path_file)
            if daemon_pid is None or daemon_pid <= 0:
                raise RuntimeError("scratch daemon PID unavailable after bootstrap")
        print("[ok] bootstrap daemon engagement confirmed", flush=True)

        try:
            bootstrap_proc.stdin.close()
            bootstrap_proc.wait(timeout=5)
        except Exception:
            bootstrap_proc.kill()
            bootstrap_proc.wait()
        bootstrap_proc = None

        # ── oracle probe: t0 sample (before load) ──
        print("Probing oracle (daemon-frame) channel at t0...", flush=True)
        oracle_t0 = probe_oracle_channel(sock_path)
        report["oracle_probe_t0"] = oracle_t0
        print(f"[oracle] t0: {oracle_t0['oracle']} — {oracle_t0['detail']}", flush=True)

        # ── fan out workers ──
        print(
            f"Spawning {args.workers} workers across {args.tenants} tenants "
            f"({workers_per_tenant}/tenant), {args.ops_per_worker} ops/worker...",
            flush=True,
        )
        jobs = []
        for tenant in range(args.tenants):
            for idx in range(workers_per_tenant):
                jobs.append((tenant, idx))

        worker_results: list[WorkerResult] = []
        if args.arrival_rate is not None:
            worker_results, report["arrival"] = _run_open_workers(
                binary, jobs, base_env, args.log_level, tmpdir, worker_procs,
                args.workers * args.ops_per_worker, args.arrival_rate, args.worker_timeout,
                daemon_pid=daemon_pid,
                menu=MIXES[args.mix],
                schedule=arrival_schedule(args.workers * args.ops_per_worker, args.arrival_rate,
                                          args.burst_size, args.burst_every) if args.burst_size else None,
                **({"readback": True, "readback_control": args.readback_negative_control} if args.verify_acks else {}),
                **({"request_id_prefix": capture_prefix} if capture_prefix is not None else {}),
            )
            if capture_range is not None:
                report["arrival"]["writer_capture"] = capture_range
            if args.burst_size:
                report["arrival"]["burst"] = {"size": args.burst_size, "every_s": args.burst_every}
            report["arrival"]["mix"] = args.mix
            if args.write_routing is not None:
                refusals = [row for row in report["arrival"]["records"]
                            if row.get("error_code") == "writer_queue_saturated"
                            and row.get("failure_class") == "store_refused"]
                report["arrival"]["writer_admission"] = {
                    "routing": args.write_routing,
                    "queue_capacity": args.write_queue_capacity,
                    "deadline_ms": args.write_admission_deadline_ms,
                    "saturation_deadline_echo_mismatches": [
                        row["request_id"] for row in refusals
                        if row["timeout_ms"] != args.write_admission_deadline_ms
                    ],
                }
                for counts in report["arrival"]["classes"].values():
                    counts["late_admission"] = None
            report["arrival"]["writer_attempt_log"] = args.writer_attempt_log
            report["arrival"]["sink_dir"] = base_env.get(SINK_DIR_ENV)
            if args.sink_dir:
                time.sleep(SINK_SETTLE_S)
                report["arrival"]["sink_heartbeat_ms"] = SINK_HEARTBEAT_MS
                report["arrival"]["sink_settle_s"] = SINK_SETTLE_S
                report["arrival"]["sink_settled_at"] = _utc_text(time.time())
        else:
            with ThreadPoolExecutor(max_workers=args.workers) as pool:
                futures = {
                    pool.submit(
                        _run_worker,
                        binary,
                        tenant,
                        idx,
                        base_env,
                        args.log_level,
                        tmpdir,
                        args.ops_per_worker,
                        idx == 0,
                        worker_procs,
                    ): (tenant, idx)
                    for tenant, idx in jobs
                }
                for fut in futures:
                    tenant, idx = futures[fut]
                    try:
                        worker_results.append(fut.result(timeout=args.worker_timeout))
                    except FutureTimeoutError:
                        # Kill this worker's front-end so its wedged stdout read returns and the
                        # thread exits — otherwise ThreadPoolExecutor.__exit__ (shutdown(wait=True))
                        # blocks forever on the hung worker and never reaches teardown, leaking the
                        # scratch daemon + the Metal GPU lock.
                        wedged = worker_procs.get((tenant, idx))
                        if wedged is not None:
                            with contextlib.suppress(Exception):
                                wedged.kill()
                        hung = WorkerResult(tenant, idx)
                        hung.crashed = f"worker exceeded --worker-timeout={args.worker_timeout}s (possible silent hang)"
                        worker_results.append(hung)

        # ── oracle probe: post-load sample ──
        oracle_post = probe_oracle_channel(sock_path)
        report["oracle_probe_post_load"] = oracle_post
        print(f"[oracle] post-load: {oracle_post['oracle']} — {oracle_post['detail']}", flush=True)

        # ── aggregate ──
        crashed = [r for r in worker_results if r.crashed]
        report["smoke_errors"] = [format_worker_error(r.tenant, r.idx, r.crashed) for r in crashed]

        all_outcomes: list[OpOutcome] = []
        for r in worker_results:
            all_outcomes.extend(r.outcomes)

        latencies_by_op: dict[str, list[int]] = {}
        error_texts: list[str] = []
        for o in all_outcomes:
            latencies_by_op.setdefault(o.op, []).append(o.latency_us)
            if not o.ok and o.error:
                error_texts.append(o.error)

        def _percentiles(us_list):
            us_list = sorted(us_list)
            return {
                "n": len(us_list),
                "p50_us": _pct(us_list, 0.5),
                "p95_us": _pct(us_list, 0.95),
                "p99_us": _pct(us_list, 0.99),
            }

        recall_latencies = latencies_by_op.get("memory.recall", [])
        compose_latencies = latencies_by_op.get("knowledge.compose", [])
        knowledge_search_latencies = latencies_by_op.get("knowledge.search", [])

        # fallback scrape (dim 1) — across every worker's own front-end stderr
        fallback_lines: list[str] = []
        for r in worker_results:
            if r.stderr_path:
                fallback_lines.extend(_fallback_lines(r.stderr_path))
        reason_breakdown = {"config_mismatch": 0, "namespace_mismatch": 0, "other": 0}
        for line in fallback_lines:
            if 'reason="config_mismatch"' in line or "reason=config_mismatch" in line:
                reason_breakdown["config_mismatch"] += 1
            elif 'reason="namespace_mismatch"' in line or "reason=namespace_mismatch" in line:
                reason_breakdown["namespace_mismatch"] += 1
            else:
                reason_breakdown["other"] += 1

        # write-backpressure error categorization (dims 6, 7)
        write_queue_full_count = sum(1 for e in error_texts if "write queue full" in e)
        sqlite_busy_count = sum(1 for e in error_texts if "SQLITE_BUSY" in e or "database is locked" in e)

        # attribution (dim 8)
        attributions = [r.attribution for r in worker_results if r.attribution is not None]
        attr_consistent = sum(1 for a in attributions if a.get("status") == "consistent")
        attr_inconsistent = sum(1 for a in attributions if a.get("status") == "readback-inconsistent")
        attr_errored = sum(
            1 for a in attributions if a.get("status") in ("send-error", "readback-error", "no-from_actor-in-readback")
        )
        attributed_actors = [a["attributed_actor"] for a in attributions if a.get("status") == "consistent"]
        attr_distinct_count = len(set(attributed_actors))

        report["op_counts"] = {op: len(v) for op, v in latencies_by_op.items()}
        report["op_error_counts"] = {
            op: sum(1 for o in all_outcomes if o.op == op and not o.ok) for op in latencies_by_op
        }
        report["dimensions"] = {
            "1_fallback": {
                "channel": "worker-stderr-scrape",
                "daemon_fallback_lines": len(fallback_lines),
                "reason_breakdown": reason_breakdown,
                "note": "grep for literal 'daemon_fallback' event across every worker front-end's stderr; "
                "STRICT=1 elevates config/namespace-mismatch fallbacks to error-level but the substring "
                "is the same either way",
            },
            "2_recall_latency": {
                "channel": "client-measured",
                **_percentiles(recall_latencies),
                "note": "meaningful cold-spike read requires --mode real; bench-embedder has no cold init to spike",
            },
            "3_embed_cold_start": {
                "channel": "daemon-log-scrape",
                "status": "not-implemented-this-round",
                "note": "no confirmed embedder-init log-event text found in this worktree during recon; "
                "only indirect corroboration available via dim-2's latency shape (no direct probe here)",
            },
            "4_wal_floor": {"channel": "daemon-frame (oracle)", "status": oracle_post["oracle"], "t0": oracle_t0, "post_load": oracle_post},
            "5_wal_pin": {"channel": "daemon-frame (oracle)", "status": oracle_post["oracle"]},
            "6_write_backpressure": {
                "channel": "client-op-results",
                "sqlite_busy_or_locked_count": sqlite_busy_count,
                "note": "should be 0 under KHIVE_WRITE_QUEUE=1; a nonzero count means the write-queue is "
                "not absorbing write-write contention",
            },
            "7_backpressure_surfaced": {
                "channel": "client-op-results + daemon-frame (oracle)",
                "write_queue_full_typed_errors": write_queue_full_count,
                "oracle_status": oracle_post["oracle"],
            },
            "8_attribution": {
                "channel": "client-readback",
                "checked": len(attributions),
                "consistent_write_then_read": attr_consistent,
                "inconsistent_write_then_read": attr_inconsistent,
                "errored": attr_errored,
                "distinct_attributed_actors": attr_distinct_count,
                "expected_distinct_actors": args.tenants,
                "note": "does NOT assert a specific actor-string convention (see docstring on "
                "_attribution_probe for a real finding: the KHIVE_ACTOR-per-session pinning this "
                "harness's spec recommends is superseded by ADR-096's explicit-namespace "
                "fill rule in this worktree, so the attributed actor equals the namespace string, "
                "not '<namespace>_actor'). This checks write-then-read consistency and that "
                "distinct tenants get distinct attributed identities (no cross-tenant collapse).",
                "detail": attributions,
            },
            "9_knowledge_latency": {
                "channel": "client-measured",
                "compose": _percentiles(compose_latencies),
                "search": _percentiles(knowledge_search_latencies),
                "note": "renamed from 9_brain_slot_throughput, which mislabeled this block: it "
                "aggregated knowledge.compose and knowledge.search client latencies into one "
                "percentile set and measured nothing brain-slot-related",
            },
        }

        report["smoke_result"] = "PASS" if not crashed else "FAIL"
        report["meta"]["finished_at"] = bpd._iso_now()
        readback_passed = not args.verify_acks or report["arrival"]["readback"]["passed"]
        return 0 if report["smoke_result"] == "PASS" and readback_passed else 1

    except SystemExit:
        raise
    except Exception as exc:
        report["smoke_errors"].append(f"driver-level exception: {exc!r}")
        report["smoke_result"] = "FAIL"
        return 1
    finally:
        if bootstrap_proc is not None:
            try:
                bootstrap_proc.stdin.close()
                bootstrap_proc.wait(timeout=5)
            except Exception:
                bootstrap_proc.kill()
                bootstrap_proc.wait()

        for _wp in worker_procs.values():
            with contextlib.suppress(Exception):
                if _wp.poll() is None:
                    _wp.kill()

        print(json.dumps(report, indent=2, default=str))
        if args.report:
            try:
                pathlib.Path(args.report).write_text(json.dumps(report, indent=2, default=str))
            except Exception as exc:
                print(f"NOTE: failed to write --report copy: {exc!r}", file=sys.stderr)

        if args.keep:
            print(f"--keep set: leaving scratch dir + daemon running at {tmpdir}", flush=True)
        else:
            bpd._teardown_daemon(pid_path_file, tmpdir)

        if gpu_lock_fh is not None:
            release_metal_gpu_lock(gpu_lock_fh)


if __name__ == "__main__":
    sys.exit(main())
