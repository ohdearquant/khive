"""Operation methods forward the declared arguments and apply namespaces."""

from __future__ import annotations

import copy
import json

import pytest

from khive import Khive, Transport


class _RecordingTransport(Transport):
    def __init__(self) -> None:
        self.dispatches: list[dict] = []

    def round_trip(self, frame, timeout):
        response = {"ok": True, "served_config_id": "test-config"}
        if not frame.get("metrics_only"):
            self.dispatches.append(copy.deepcopy(frame))
            ops = json.loads(frame["ops"])
            response["result"] = json.dumps(
                {
                    "results": [
                        {"ok": True, "tool": entry["tool"], "result": {"value": 1}} for entry in ops
                    ]
                }
            )
        return response


OPERATION_CASES = [
    ("define", [{"operation_types": []}], {}, {"document": {"operation_types": []}}),
    (
        "open",
        [],
        {"type": "permit", "version": 2, "goals": []},
        {"type": "permit", "version": 2, "goals": []},
    ),
    (
        "bind",
        ["op", "applicant", {"kind": "person", "key": "a"}],
        {"key": "k"},
        {
            "operation": "op",
            "slot": "applicant",
            "identity": {"kind": "person", "key": "a"},
            "key": "k",
        },
    ),
    (
        "record",
        ["op", [{"kind": "fact", "value": None}]],
        {},
        {"operation": "op", "items": [{"kind": "fact", "value": None}]},
    ),
    ("frontier", ["op"], {"group_by": "via"}, {"operation": "op", "group_by": "via"}),
    ("check", ["op"], {"basis": "recorded"}, {"operation": "op", "basis": "recorded"}),
    ("resolve", ["form"], {"operation": "op"}, {"form": "form", "operation": "op"}),
    (
        "decide",
        ["t", "f", ["s"], "reason"],
        {"not_this_type": False},
        {
            "type": "t",
            "form": "f",
            "subjects": ["s"],
            "reason": "reason",
            "not_this_type": False,
        },
    ),
    ("export_records", [], {"ids": ["op"]}, {"ids": ["op"]}),
    ("import_records", [{"operations": []}], {}, {"document": {"operations": []}}),
    ("trace", ["op"], {"voided": "drop"}, {"operation": "op", "voided": "drop"}),
    ("traces", [], {"typed": False}, {"typed": False}),
    ("list", [], {"page": {"size": 3}}, {"page": {"size": 3}}),
    ("get", ["op"], {}, {"id": "op"}),
    (
        "propose",
        ["goal", "trace", "type"],
        {"approvers": {}},
        {"goal": "goal", "trace": "trace", "type": "type", "approvers": {}},
    ),
    ("facts", ["op"], {}, {"operation": "op"}),
    ("conform", ["op"], {}, {"operation": "op"}),
    ("frontier", ["op"], {"forms": ["F"]}, {"operation": "op", "forms": ["F"]}),
    (
        "define",
        [{}],
        {"effective_from": "2026-01-01T00:00:00Z"},
        {"document": {}, "effective_from": "2026-01-01T00:00:00Z"},
    ),
]

# Exercise keyword-only filters with the same default and override checks.
for method, options in (
    ("open", {"type": "permit", "as_of": "2026-01-01T00:00:00Z"}),
    ("open", {"type": "permit", "version": 2, "unapproved": False}),
    ("facts", {"operation": "op", "as_of": "2026-01-01T00:00:00Z", "basis": "recorded"}),
    ("traces", {"identity": {"kind": "party", "key": "a"}, "typed": False}),
    ("list", {"type": "permit", "parent": "op", "page": {"size": 3}}),
    (
        "contract",
        {
            "type": "permit",
            "version": 2,
            "type_namespace": "office",
            "as_of": "2026-01-01T00:00:00Z",
        },
    ),
    ("contract", {"proposal": "proposal-id"}),
    (
        "conform",
        {"operations": ["a", "b"], "type": "permit", "version": 2, "type_namespace": "office"},
    ),
    ("conform", {"operation": "op", "proposal": "proposal-id"}),
):
    OPERATION_CASES.append((method, [], options, copy.deepcopy(options)))


@pytest.mark.parametrize("method,args,kwargs,expected", OPERATION_CASES)
def test_operation_methods_forward(method, args, kwargs, expected):
    db = Khive()
    calls = []

    def request(payload):
        calls.extend(json.loads(payload))
        return [{"ok": True, "tool": f"operation.{method}", "result": {"value": 1}}]

    db.session.request = request
    assert getattr(db.operation, method)(*args, **kwargs) == {"value": 1}
    assert calls == [{"tool": f"operation.{method}", "args": expected}]


def test_operation_open_sends_session_namespace():
    transport = _RecordingTransport()
    db = Khive(transport=transport, namespace="work")
    db.operation.open(type="permit", version=1)
    assert transport.dispatches
    ops = json.loads(transport.dispatches[-1]["ops"])
    assert len(ops) == 1 and ops[0]["tool"] == "operation.open"
    assert ops[0]["args"]["namespace"] == "work"


@pytest.mark.parametrize("method,args,kwargs,expected", OPERATION_CASES)
def test_operation_methods_apply_session_namespace(method, args, kwargs, expected):
    transport = _RecordingTransport()
    db = Khive(transport=transport, namespace="work")
    assert getattr(db.operation, method)(*args, **kwargs) == {"value": 1}
    assert transport.dispatches[-1]["namespace"] == "work"
    assert json.loads(transport.dispatches[-1]["ops"]) == [
        {"tool": f"operation.{method}", "args": {**expected, "namespace": "work"}}
    ]


@pytest.mark.parametrize("method,args,kwargs,expected", OPERATION_CASES)
def test_operation_methods_per_call_namespace_wins(method, args, kwargs, expected):
    transport = _RecordingTransport()
    db = Khive(transport=transport, namespace="work")
    assert getattr(db.operation, method)(*args, namespace="override", **kwargs) == {"value": 1}
    assert transport.dispatches[-1]["namespace"] == "work"
    assert json.loads(transport.dispatches[-1]["ops"]) == [
        {"tool": f"operation.{method}", "args": {**expected, "namespace": "override"}}
    ]
