"""Session default and per-call namespace behavior across every Khive helper group."""

from __future__ import annotations

import base64
import copy
import json

import pytest

from khive import Entity, Incidence, Khive, Note, Transport

ID_A = "00000000-0000-4000-8000-000000000001"
ID_B = "00000000-0000-4000-8000-000000000002"
BLOB_REF = "a" * 64
BLOB_B64 = base64.b64encode(b"hello").decode()


def _canned_result(tool: str, args: dict) -> dict | list:
    if tool == "create":
        if "content" in args:
            return {"id": ID_A, "kind": args["kind"], "content": args["content"]}
        return {"id": ID_A, "kind": args["kind"], "name": args["name"]}
    if tool == "get":
        return {
            "id": args["id"],
            "kind": "concept",
            "name": "n",
            "content": "c",
            "properties": {"attachments": {"attachment": {"content_ref": BLOB_REF}}},
        }
    if tool == "update":
        return {"id": args["id"], "kind": "concept", "name": "n"}
    if tool == "list":
        kind = args.get("kind")
        if kind == "edge":
            return {
                "items": [
                    {
                        "id": ID_A,
                        "relation": "extends",
                        "source_id": ID_A,
                        "target_id": ID_B,
                        "weight": 1.0,
                    }
                ]
            }
        if kind == "note":
            return {"items": [{"id": ID_A, "kind": "observation", "content": "c"}]}
        return {"items": [{"id": ID_A, "kind": "concept", "name": "n"}]}
    if tool == "link":
        return {
            "id": ID_A,
            "relation": args["relation"],
            "source_id": args["source_id"],
            "target_id": args["target_id"],
            "weight": args["weight"],
            "metadata": args["metadata"],
        }
    if tool == "blob.put":
        return {"content_ref": BLOB_REF}
    if tool == "blob.get":
        return {"bytes": BLOB_B64}
    if tool == "whoami":
        return {"namespace": "local", "visible_namespaces": ["local"]}
    if tool == "search":
        return {"items": []}
    return {"ok": True}


class _GroupTransport(Transport):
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
                        {
                            "ok": True,
                            "tool": entry["tool"],
                            "result": _canned_result(entry["tool"], entry["args"]),
                        }
                        for entry in ops
                    ]
                }
            )
        return response


def _dispatched_ops(transport: _GroupTransport) -> list[dict]:
    out: list[dict] = []
    for frame in transport.dispatches:
        out.extend(json.loads(frame["ops"]))
    return out


HELPER_CALLS = [
    # Top-level Khive helpers
    ("stats", lambda db, **kw: db.stats(**kw), ["stats"]),
    ("diagnostics", lambda db, **kw: db.diagnostics(**kw), ["db_diagnostics"]),
    ("get", lambda db, **kw: db.get(ID_A, **kw), ["get"]),
    ("query", lambda db, **kw: db.query("MATCH (n) RETURN n", **kw), ["query"]),
    ("search", lambda db, **kw: db.search("lora", **kw), ["search"]),
    # _Entities
    (
        "entities.create",
        lambda db, **kw: db.entities.create(kind="concept", name="LoRA", **kw),
        ["create"],
    ),
    ("entities.get", lambda db, **kw: db.entities.get(ID_A, **kw), ["get"]),
    ("entities.list", lambda db, **kw: db.entities.list(limit=10, **kw), ["list"]),
    ("entities.update", lambda db, **kw: db.entities.update(ID_A, name="LoRA2", **kw), ["update"]),
    ("entities.delete", lambda db, **kw: db.entities.delete(ID_A, **kw), ["delete"]),
    ("entities.merge", lambda db, **kw: db.entities.merge(ID_A, ID_B, **kw), ["merge"]),
    # _Notes
    (
        "notes.create",
        lambda db, **kw: db.notes.create(subject="s", content="hello", **kw),
        ["create"],
    ),
    ("notes.get", lambda db, **kw: db.notes.get(ID_A, **kw), ["get"]),
    ("notes.list", lambda db, **kw: db.notes.list(limit=10, **kw), ["list"]),
    # _Graph
    ("graph.link", lambda db, **kw: db.graph.link(ID_A, ID_B, "extends", **kw), ["link"]),
    (
        "graph.hyperlink",
        lambda db, **kw: db.graph.hyperlink(
            "extends", members=[Incidence(node_id=ID_A), Incidence(node_id=ID_B)], **kw
        ),
        ["link"],
    ),
    ("graph.neighbors", lambda db, **kw: db.graph.neighbors(ID_A, **kw), ["neighbors"]),
    ("graph.traverse", lambda db, **kw: db.graph.traverse([ID_A], **kw), ["traverse"]),
    ("graph.edges", lambda db, **kw: db.graph.edges(limit=10, **kw), ["list"]),
    ("graph.incident", lambda db, **kw: db.graph.incident(ID_A, **kw), ["list"]),
    ("graph.co_members", lambda db, **kw: db.graph.co_members(ID_A, **kw), ["list"]),
    # _Blobs
    ("blobs.put", lambda db, **kw: db.blobs.put(b"hello", **kw), ["blob.put"]),
    ("blobs.get", lambda db, **kw: db.blobs.get(BLOB_REF, **kw), ["blob.get"]),
    ("blobs.stat", lambda db, **kw: db.blobs.stat(BLOB_REF, **kw), ["blob.stat"]),
    (
        "blobs.attach",
        lambda db, **kw: db.blobs.attach(ID_A, b"hello", **kw),
        ["blob.put", "get", "update"],
    ),
    (
        "blobs.attachment",
        lambda db, **kw: db.blobs.attachment(ID_A, **kw),
        ["get", "blob.get"],
    ),
]


@pytest.mark.parametrize(
    "name,invoke,expected_tools", HELPER_CALLS, ids=[c[0] for c in HELPER_CALLS]
)
def test_unset_client_omits_op_namespace_and_keeps_local_frame(name, invoke, expected_tools):
    transport = _GroupTransport()
    db = Khive(transport=transport)
    invoke(db)
    ops = _dispatched_ops(transport)
    assert [entry["tool"] for entry in ops] == expected_tools
    assert all("namespace" not in entry["args"] for entry in ops)
    assert all(frame["namespace"] == "local" for frame in transport.dispatches)
    assert all(frame["visible_namespaces"] == [] for frame in transport.dispatches)


@pytest.mark.parametrize(
    "name,invoke,expected_tools", HELPER_CALLS, ids=[c[0] for c in HELPER_CALLS]
)
def test_named_client_applies_session_namespace_to_every_helper(name, invoke, expected_tools):
    transport = _GroupTransport()
    db = Khive(transport=transport, namespace="work")
    invoke(db)
    ops = _dispatched_ops(transport)
    assert [entry["tool"] for entry in ops] == expected_tools
    assert all(entry["args"]["namespace"] == "work" for entry in ops)
    assert all(frame["namespace"] == "work" for frame in transport.dispatches)


@pytest.mark.parametrize(
    "name,invoke,expected_tools", HELPER_CALLS, ids=[c[0] for c in HELPER_CALLS]
)
def test_per_call_namespace_overrides_session_namespace(name, invoke, expected_tools):
    transport = _GroupTransport()
    db = Khive(transport=transport, namespace="work")
    invoke(db, namespace="override")
    ops = _dispatched_ops(transport)
    assert [entry["tool"] for entry in ops] == expected_tools
    assert all(entry["args"]["namespace"] == "override" for entry in ops)
    assert all(frame["namespace"] == "work" for frame in transport.dispatches)


def test_entity_and_note_models_forward_their_namespace_and_call_arg_wins():
    transport = _GroupTransport()
    db = Khive(transport=transport, namespace="work")

    db.entities.create(Entity(kind="concept", name="A", namespace="model-ns"))
    db.entities.create(Entity(kind="concept", name="B", namespace="model-ns"), namespace="call-ns")
    db.notes.create(Note(subject="s", content="x", namespace="model-ns"))
    db.notes.create(Note(subject="s", content="y", namespace="model-ns"), namespace="call-ns")

    ops = _dispatched_ops(transport)
    assert [entry["args"]["namespace"] for entry in ops] == [
        "model-ns",
        "call-ns",
        "model-ns",
        "call-ns",
    ]


def test_whoami_reports_server_connection_default_unless_namespace_explicit():
    transport = _GroupTransport()
    db = Khive(transport=transport, namespace="work", visible_namespaces=["shared", "archive"])

    res = db.whoami()
    assert res == {"namespace": "local", "visible_namespaces": ["local"]}
    assert json.loads(transport.dispatches[-1]["ops"]) == [{"tool": "whoami", "args": {}}]
    assert transport.dispatches[-1]["namespace"] == "work"

    db.whoami(namespace="work")
    assert json.loads(transport.dispatches[-1]["ops"]) == [
        {"tool": "whoami", "args": {"namespace": "work"}}
    ]
    assert [frame["visible_namespaces"] for frame in transport.dispatches] == [
        ["shared", "archive"],
        ["shared", "archive"],
    ]


def test_local_defaults_namespace_to_none_and_forwards_explicit_namespace(monkeypatch):
    from pathlib import Path

    from khive import local

    class Handle:
        socket_path = Path("/tmp/local.sock")
        started = False

        def stop(self):
            pass

    monkeypatch.setattr(local, "ensure_daemon", lambda **kwargs: Handle())
    default = Khive.local().session
    assert default.namespace is None
    assert default.visible_namespaces == []
    scoped = Khive.local(namespace="work", visible_namespaces=["shared"]).session
    assert scoped.namespace == "work"
    assert scoped.visible_namespaces == ["shared"]
