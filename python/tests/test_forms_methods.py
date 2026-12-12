"""Forms methods forward declared arguments and apply session/per-call namespaces."""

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


FORMS_CASES = [
    (
        "load",
        [{"form_id": "F-1", "revision": "1"}],
        {},
        {"document": {"form_id": "F-1", "revision": "1"}},
    ),
    (
        "add_item",
        ["F-1@1", {"label": "Name", "page": 1, "order": 1, "item_kind": "text", "filled_by": "a"}],
        {"field": {"name": "name", "definition": "Full name", "value_type": "text"}},
        {
            "form": "F-1@1",
            "item": {"label": "Name", "page": 1, "order": 1, "item_kind": "text", "filled_by": "a"},
            "field": {"name": "name", "definition": "Full name", "value_type": "text"},
        },
    ),
    (
        "add_item",
        ["F-1@1", {"label": "Yes", "page": 1, "order": 2, "item_kind": "choice", "filled_by": "a"}],
        {"value": {"field": "agree", "value": "yes"}},
        {
            "form": "F-1@1",
            "item": {
                "label": "Yes",
                "page": 1,
                "order": 2,
                "item_kind": "choice",
                "filled_by": "a",
            },
            "value": {"field": "agree", "value": "yes"},
        },
    ),
    (
        "add_item",
        [
            "F-1@1",
            {"label": "Full Name", "page": 1, "order": 3, "item_kind": "text", "filled_by": "a"},
        ],
        {"same_as": "name"},
        {
            "form": "F-1@1",
            "item": {
                "label": "Full Name",
                "page": 1,
                "order": 3,
                "item_kind": "text",
                "filled_by": "a",
            },
            "same_as": "name",
        },
    ),
    (
        "same",
        ["item-1"],
        {"field": "name", "aliases": ["Full Name"]},
        {"item": "item-1", "field": "name", "aliases": ["Full Name"]},
    ),
    (
        "same",
        ["item-2"],
        {"new_field": {"name": "dob", "definition": "Date of birth", "value_type": "date"}},
        {
            "item": "item-2",
            "new_field": {"name": "dob", "definition": "Date of birth", "value_type": "date"},
        },
    ),
    (
        "split",
        ["name", "item-3", "applicant name", "spouse name", "Name of spouse"],
        {"existing_definition": "Name of applicant", "general_definition": "Any name"},
        {
            "field": "name",
            "item": "item-3",
            "existing_name": "applicant name",
            "new_name": "spouse name",
            "new_definition": "Name of spouse",
            "existing_definition": "Name of applicant",
            "general_definition": "Any name",
        },
    ),
    (
        "fields",
        ["Full Name"],
        {"form": "F-1@1", "without_form": False},
        {"text": "Full Name", "form": "F-1@1", "without_form": False},
    ),
    (
        "resolve",
        ["Full Name"],
        {
            "form": "F-1@1",
            "types": ["field", "form"],
            "limit": 5,
            "min_rung": "semantic",
            "min_similarity": 0.7,
        },
        {
            "text": "Full Name",
            "form": "F-1@1",
            "types": ["field", "form"],
            "limit": 5,
            "min_rung": "semantic",
            "min_similarity": 0.7,
        },
    ),
    ("neighbourhood", [], {"node": "F-1@1", "depth": 2}, {"node": "F-1@1", "depth": 2}),
    (
        "neighbourhood",
        [],
        {"nodes": ["F-1@1", "role:applicant"], "depth": 1},
        {"nodes": ["F-1@1", "role:applicant"], "depth": 1},
    ),
    ("terms", [], {}, {}),
    ("subjects", ["F-1"], {"revision": "2"}, {"form": "F-1", "revision": "2"}),
    (
        "check",
        [["F-1@1"]],
        {"answers": {"name": "Ada"}, "channel": "portal"},
        {"forms": ["F-1@1"], "answers": {"name": "Ada"}, "channel": "portal"},
    ),
    (
        "check",
        [["F-1@1"]],
        {"answers": [{"subject": "a", "field": "name", "value": "Ada"}]},
        {"forms": ["F-1@1"], "answers": [{"subject": "a", "field": "name", "value": "Ada"}]},
    ),
    ("lint", [], {}, {}),
    ("export", [], {}, {}),
    (
        "replay",
        [{"format": "khive.forms/6"}],
        {"abandon": False},
        {"document": {"format": "khive.forms/6"}, "abandon": False},
    ),
]


@pytest.mark.parametrize("method,args,kwargs,expected", FORMS_CASES)
def test_forms_methods_forward_without_session_namespace(method, args, kwargs, expected):
    transport = _RecordingTransport()
    db = Khive(transport=transport)
    assert getattr(db.forms, method)(*args, **kwargs) == {"value": 1}
    assert transport.dispatches[-1]["namespace"] == "local"
    assert json.loads(transport.dispatches[-1]["ops"]) == [
        {"tool": f"forms.{method}", "args": expected}
    ]


@pytest.mark.parametrize("method,args,kwargs,expected", FORMS_CASES)
def test_forms_methods_apply_session_namespace(method, args, kwargs, expected):
    transport = _RecordingTransport()
    db = Khive(transport=transport, namespace="work")
    assert getattr(db.forms, method)(*args, **kwargs) == {"value": 1}
    assert transport.dispatches[-1]["namespace"] == "work"
    assert json.loads(transport.dispatches[-1]["ops"]) == [
        {"tool": f"forms.{method}", "args": {**expected, "namespace": "work"}}
    ]


@pytest.mark.parametrize("method,args,kwargs,expected", FORMS_CASES)
def test_forms_methods_per_call_namespace_wins(method, args, kwargs, expected):
    transport = _RecordingTransport()
    db = Khive(transport=transport, namespace="work")
    assert getattr(db.forms, method)(*args, namespace="override", **kwargs) == {"value": 1}
    assert transport.dispatches[-1]["namespace"] == "work"
    assert json.loads(transport.dispatches[-1]["ops"]) == [
        {"tool": f"forms.{method}", "args": {**expected, "namespace": "override"}}
    ]
