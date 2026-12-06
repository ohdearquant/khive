"""Opt-in, post-drain verification of acknowledged F7 effects (#7219).

This module never opens a store, connects to a daemon, or writes. The harness
captures only successfully acknowledged requests and supplies a read callback
using the same scratch tenant: read(tenant, verb, args). A typed not-found may be
translated to ReadbackNotFound; all other read failures remain unverified.
Updates need distinct one-shot fixtures: a later update must not legitimately
overwrite an earlier expected description before this verification runs.
"""

from __future__ import annotations

from collections import Counter, defaultdict
import json
import time
import uuid

CLASSES = ("comm.send", "comm.mark_read", "stream.append", "stream.batch", "update")
STREAM_PAGE_SIZE = 1000


class ReadbackNotFound(Exception):
    """The read transport returned its structured not-found refusal.

    Do not construct this from matching arbitrary error-message text.
    """


class _Unverified(Exception):
    pass


def _snapshot(value):
    return json.loads(json.dumps(value, allow_nan=False))


def _same(left, right):
    # JSON object order is immaterial; bool/number/string, presence and array
    # order remain distinct (Python's ordinary True == 1 comparison does not).
    options = {"sort_keys": True, "ensure_ascii": False, "allow_nan": False}
    return json.dumps(left, **options) == json.dumps(right, **options)


def _uuid(value):
    if not isinstance(value, str):
        raise ValueError("missing full UUID")
    return str(uuid.UUID(value))


def _record_id(value):
    if not isinstance(value, dict):
        raise ValueError("record is not an object")
    if "full_id" not in value:
        return _uuid(value.get("id"))
    full = _uuid(value["full_id"])
    # Agent presentation may shorten id, but two complete identifiers cannot
    # contradict one another. A short id is never the lookup identity.
    try:
        other = _uuid(value.get("id"))
    except ValueError:
        other = full
    if other != full:
        raise ValueError("conflicting full UUIDs")
    return full


def _positive_sequence(value):
    if type(value) is not int or not 0 < value < (1 << 63):
        raise ValueError("missing positive stream sequence")
    return value


def _append_effect(args, result, member=None):
    if not isinstance(args.get("stream"), str) or not args["stream"]:
        raise ValueError("missing stream name")
    if "record" not in args:
        raise ValueError("missing stream record")
    return {"kind": "stream", "stream": args["stream"], "seq": _positive_sequence(result.get("seq")),
            "id": _record_id(result), "record": args["record"], "member": member}


def _effects(verb, args, result):
    if not isinstance(args, dict) or not isinstance(result, dict):
        raise ValueError("request and successful result must be objects")
    if verb == "comm.send":
        if not isinstance(args.get("content"), str) or result.get("to") != args.get("to"):
            raise ValueError("message receipt does not identify its requested recipient/content")
        if not isinstance(result.get("from"), str) or not result["from"]:
            raise ValueError("message receipt has no sender")
        return [{"kind": "record", "id": _record_id(result), "fields": {"kind": "message", "content": args["content"]},
                 "properties": {"direction": "outbound", "to_actor": args["to"], "from_actor": result["from"]}}]
    if verb == "comm.mark_read":
        ids = [_uuid(raw) for raw in args.get("ids", [])]
        if not ids or len(set(ids)) != len(ids):
            raise ValueError("read-mark fixture IDs must be distinct full UUIDs")
        rows = result.get("results")
        if result.get("status") != "success" or result.get("marked_count") != len(ids) or not isinstance(rows, list):
            raise ValueError("read-mark receipt is not complete")
        if len(rows) != len(ids) or {_record_id(row) for row in rows} != set(ids):
            raise ValueError("read-mark receipt IDs differ from the request")
        if any(row.get("read") is not True or row.get("status") != "success" for row in rows):
            raise ValueError("read-mark receipt contains an unsuccessful member")
        return [{"kind": "record", "id": ident, "fields": {"kind": "message"},
                 "properties": {"read": True}} for ident in ids]
    if verb == "update":
        ident = _uuid(args.get("id"))
        if _record_id(result) != ident:
            raise ValueError("update receipt UUID differs from the fixture")
        if "description" not in args or not isinstance(args["description"], (str, type(None))):
            raise ValueError("update needs its one-shot description fixture")
        return [{"kind": "record", "id": ident, "fields": {"description": args["description"]}, "properties": {}}]
    if verb == "stream.append":
        return [_append_effect(args, result)]
    if verb == "stream.batch":
        ops, rows = args.get("ops"), result.get("results")
        if args.get("atomic") is not True or result.get("committed") is not True:
            raise ValueError("read-back supports the atomic F7 append batch")
        if not isinstance(ops, list) or not ops or not isinstance(rows, list) or len(ops) != len(rows):
            raise ValueError("batch receipt count differs from its members")
        if any(not isinstance(op, dict) or op.get("op") != "append" for op in ops):
            raise ValueError("read-back supports only F7 append members")
        effects = [_append_effect(op, row, i) for i, (op, row) in enumerate(zip(ops, rows))]
        if len({(e["stream"], e["seq"]) for e in effects}) != len(effects):
            raise ValueError("batch receipt repeats a stream sequence")
        return effects
    raise ValueError("unsupported acknowledged class")


def capture_ack(request_id, tenant, verb, args, result):
    """Snapshot one success without losing malformed receipts from accounting.

    Call only for completed/acknowledged outcomes, before reusing mutable args.
    Receipt-shape errors are retained for an explicit unverified result later;
    they must never change the already-observed request into a client refusal.
    """
    ack = {"request_id": request_id, "tenant": tenant, "op": verb, "effects": [], "capture_error": None}
    try:
        if type(request_id) is not int or request_id < 0:
            raise ValueError("acknowledged request needs its exact nonnegative request ID")
        if type(tenant) is not int or tenant < 0:
            raise ValueError("acknowledged request needs its exact tenant number")
        ack["effects"] = _effects(verb, _snapshot(args), _snapshot(result))
    except (ValueError, TypeError, KeyError, AttributeError) as error:
        ack["capture_error"] = str(error)
    return ack


def _read(read, tenant, verb, args, deadline, clock):
    if deadline is not None and clock() >= deadline:
        raise _Unverified("read-back deadline reached")
    try:
        return read(tenant, verb, args)
    except ReadbackNotFound:
        return None
    except Exception as error:
        # Preserve uncertainty without treating arbitrary denial text as proof
        # of absence, or copying transport details/credentials into the report.
        raise _Unverified(f"read failed ({type(error).__name__})") from error


def _record_failure(effect, value, expected_sender=None):
    if value is None:
        return "record not found"
    try:
        ident = _record_id(value)
    except (ValueError, TypeError, AttributeError) as error:
        raise _Unverified("record read has no consistent full UUID") from error
    if ident != effect["id"]:
        return "record UUID differs"
    if value.get("namespace") != "local":
        return "record namespace differs"
    if expected_sender is not None and effect["properties"].get("from_actor") != expected_sender:
        return "message receipt sender differs from the fixture actor"
    for field, expected in effect["fields"].items():
        if field not in value or not _same(value[field], expected):
            return f"record {field} differs"
    props = value.get("properties")
    for field, expected in effect["properties"].items():
        if not isinstance(props, dict) or field not in props or not _same(props[field], expected):
            return f"record property {field} differs"
    return None


def _stream_failures(effects, tenant, read, deadline, clock):
    pending = {effect["seq"]: effect for effect in effects}
    failures = []
    while pending:
        first, last = min(pending), max(pending)
        limit = min(STREAM_PAGE_SIZE, last - first + 1)
        page = _read(read, tenant, "stream.read", {"stream": effects[0]["stream"], "after": first - 1,
                                                  "limit": limit}, deadline, clock)
        if not isinstance(page, dict) or not isinstance(page.get("entries"), list):
            raise _Unverified("stream read has no entries array")
        entries = page["entries"]
        if len(entries) > limit:
            raise _Unverified("stream read exceeded its requested limit")
        found = {}
        previous = first - 1
        try:
            for entry in entries:
                seq = _positive_sequence(entry.get("seq"))
                if seq <= previous:
                    raise ValueError("stream page did not advance in sequence order")
                previous = seq
                found[seq] = entry
        except (ValueError, TypeError, AttributeError) as error:
            raise _Unverified("stream read has malformed sequence order") from error
        through = previous if entries else last
        # At least the first pending sequence is resolved on every valid page;
        # sparse/missing rows cannot create an unbounded continuation loop.
        for seq in sorted(s for s in pending if s <= through):
            effect = pending.pop(seq)
            entry = found.get(seq)
            reason = None
            if entry is None:
                reason = "stream entry not found"
            else:
                try:
                    ident = _record_id(entry)
                except (ValueError, TypeError, AttributeError) as error:
                    raise _Unverified("stream entry has no consistent full UUID") from error
                if ident != effect["id"]:
                    reason = "stream entry UUID differs"
                elif "record" not in entry or not _same(entry["record"], effect["record"]):
                    reason = "stream record differs"
            if reason:
                failures.append({"id": effect["id"], "stream": effect["stream"], "seq": seq,
                                 "member": effect["member"], "reason": reason})
    return failures


def verify_acknowledgements(acks, read, *, actor_by_tenant=None, receipt_ids_by_tenant=None,
                           deadline=None, clock=time.monotonic):
    """Verify each captured success, retaining every missing/unverified request ID.

    The harness calls this only after arrivals stop and workers drain, before
    teardown, through same-tenant scratch connections. The callback must bound
    each call itself; deadline stops starting further calls but cannot interrupt
    a blocking callback. No request is retried or written by this module.

    Actor identities come from each tenant's preparatory whoami, never from a
    successful send receipt. Receipt pools contain the original IDs before any
    arrival consumes them. Tenant selects that evidence and the read transport;
    these implicit writes still have the storage namespace "local".
    """
    acks = list(acks)
    ids = Counter(ack["request_id"] for ack in acks)
    report = {"status": "verified", "classes": {}, "acknowledged": len(acks), "found": 0, "missing": 0,
              "unverified": 0, "missing_requests": [], "unverified_requests": [],
              "missing_request_ids": [], "unverified_request_ids": []}
    for ack in acks:
        counts = report["classes"].setdefault(ack["op"], {"acknowledged": 0, "found": 0, "missing": 0, "unverified": 0})
        counts["acknowledged"] += 1
        details = {key: ack[key] for key in ("request_id", "tenant", "op")}
        try:
            if ack["capture_error"]:
                raise _Unverified(ack["capture_error"])
            if ids[ack["request_id"]] != 1:
                raise _Unverified("duplicate acknowledged request ID")
            expected_sender = None
            if ack["op"] == "comm.send":
                expected_sender = (actor_by_tenant or {}).get(ack["tenant"])
                if not isinstance(expected_sender, str) or not expected_sender:
                    raise _Unverified("missing fixture actor for the sending tenant")
            if ack["op"] == "comm.mark_read":
                receipt_ids = (receipt_ids_by_tenant or {}).get(ack["tenant"])
                if receipt_ids is None:
                    raise _Unverified("missing original read-receipt pool for the tenant")
                if any(effect["id"] not in receipt_ids for effect in ack["effects"]):
                    raise _Unverified("read-mark UUID is outside the tenant's fixture pool")
            failures, streams = [], defaultdict(list)
            for effect in ack["effects"]:
                if effect["kind"] == "stream":
                    streams[effect["stream"]].append(effect)
                    continue
                value = _read(read, ack["tenant"], "get", {"id": effect["id"], "parse_content": False}, deadline, clock)
                reason = _record_failure(effect, value, expected_sender)
                if reason:
                    failures.append({"id": effect["id"], "reason": reason})
            for effects in streams.values():
                failures.extend(_stream_failures(effects, ack["tenant"], read, deadline, clock))
            status = "missing" if failures else "found"
            if failures:
                report["missing_requests"].append({**details, "effects": failures})
        except (_Unverified, ValueError, TypeError) as error:
            status = "unverified"
            report["unverified_requests"].append({**details, "reason": str(error)})
        counts[status] += 1
        report[status] += 1
    report["missing_request_ids"] = [row["request_id"] for row in report["missing_requests"]]
    report["unverified_request_ids"] = [row["request_id"] for row in report["unverified_requests"]]
    if report["unverified"]:
        report["status"] = "incomplete"
    elif report["missing"]:
        report["status"] = "missing"
    return report
