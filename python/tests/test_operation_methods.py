"""Operation methods forward the declared arguments to the daemon."""

import json

import pytest

from khive import Khive


@pytest.mark.parametrize(
    "method,args,kwargs,expected",
    [
        ("define", [{"operation_types": []}], {}, {"document": {"operation_types": []}}),
        (
            "open", [], {"type": "permit", "version": 2, "goals": []},
            {"type": "permit", "version": 2, "goals": []},
        ),
        (
            "bind", ["op", "applicant", {"kind": "person", "key": "a"}], {"key": "k"},
            {
                "operation": "op", "slot": "applicant",
                "identity": {"kind": "person", "key": "a"}, "key": "k",
            },
        ),
        (
            "record", ["op", [{"kind": "fact", "value": None}]], {},
            {"operation": "op", "items": [{"kind": "fact", "value": None}]},
        ),
        ("frontier", ["op"], {"group_by": "via"}, {"operation": "op", "group_by": "via"}),
        ("check", ["op"], {"basis": "recorded"}, {"operation": "op", "basis": "recorded"}),
        ("resolve", ["form"], {"operation": "op"}, {"form": "form", "operation": "op"}),
        (
            "decide", ["t", "f", ["s"], "reason"], {"not_this_type": False},
            {
                "type": "t", "form": "f", "subjects": ["s"], "reason": "reason",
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
            "propose", ["goal", "trace", "type"], {"approvers": {}},
            {"goal": "goal", "trace": "trace", "type": "type", "approvers": {}},
        ),
    ],
)
def test_operation_methods_forward(method, args, kwargs, expected):
    db = Khive()
    calls = []

    def request(payload):
        calls.extend(json.loads(payload))
        return [{"ok": True, "tool": f"operation.{method}", "result": {"value": 1}}]

    db.session.request = request
    assert getattr(db.operation, method)(*args, **kwargs) == {"value": 1}
    assert calls == [{"tool": f"operation.{method}", "args": expected}]
