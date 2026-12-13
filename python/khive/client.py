"""The store-shaped client facade.

khive is treated here as a database: entities, notes, and edges are the
substrate; search, graph traversal, and GQL/SPARQL are the read planes;
`diagnostics()`/`metrics()` are the observability plane. Forms and operation
methods provide access to the forms and operation packs.

Write semantics, stated once because every experiment depends on them:

- Every write goes through the daemon's single writer. This client never
  opens the database file; a second writer is how contention starts.
- A `batch()` is one request frame but NOT a transaction: ops execute
  individually and a failure does not roll back its siblings. The per-op
  results say exactly which ops landed. Order within one batch is not
  guaranteed — chain dependent writes as separate calls instead.
- Ids are minted server-side and returned; this client never invents ids.
"""

from __future__ import annotations

import base64
import json
from collections.abc import Sequence
from pathlib import Path
from typing import TYPE_CHECKING, Any, Self

from .errors import BatchError, OperationError
from .models import Attachment, Edge, EdgeRelation, Entity, Incidence, Note, OpResult, Page
from .ops import encode, op
from .transport import Session, SocketTransport, Transport

if TYPE_CHECKING:
    from .local import DaemonHandle


def _one(results: list[dict[str, Any]]) -> Any:
    r = OpResult.model_validate(results[0])
    if not r.ok:
        raise OperationError(r.tool, r.error or "unknown error")
    return r.result


# -- wire translation (TEMPORARY) ------------------------------------------
# The models are the target interface; today's daemon still speaks the old
# field names. These two adapters bridge until the Rust side follows
# (graph_edges relation->kind, weight column -> properties; notes +subject).
# Delete them when the daemon serializes the new shape.


def _edge_from_wire(row: dict[str, Any]) -> Edge:
    row = dict(row)
    if "kind" not in row and "relation" in row:
        row["kind"] = row.pop("relation")
    if "members" not in row:
        # Reconstruct incidences. Per-node weights round-trip through
        # metadata["incidences"]; absent that, the legacy edge-level weight
        # is all we have and both endpoints inherit it.
        stored = (row.get("metadata") or {}).get("incidences")
        if stored:
            row["members"] = stored
        else:
            w = row.pop("weight", 1.0)
            row["members"] = [
                {"node_id": row.pop("source_id"), "role": "source", "weight": w},
                {"node_id": row.pop("target_id"), "role": "target", "weight": w},
            ]
    return Edge.model_validate(row)


def _note_from_wire(row: dict[str, Any]) -> Note:
    row = dict(row)
    if "subject" not in row:
        row["subject"] = (row.get("properties") or {}).get("subject", "")
    return Note.model_validate(row)


def _page(raw: Any, parse: Any, *, cursor_key: str) -> Page:
    if isinstance(raw, dict):
        items = raw.get("items", raw.get(cursor_key, raw.get("results", [])))
        return Page(
            items=[parse(x) for x in items],
            total=raw.get("total"),
            next_offset=raw.get("next_offset"),
            next_after=raw.get("next_after"),
            scan_incomplete=raw.get("scan_incomplete"),
            requested_limit=raw.get("requested_limit"),
            effective_limit=raw.get("effective_limit"),
            limit_clamped=raw.get("limit_clamped"),
            has_more=raw.get("has_more"),
        )
    return Page(items=[parse(x) for x in raw or []])


class Khive:
    """Client for one khived daemon.

    >>> db = Khive()                          # ~/.khive/khived.sock
    >>> db = Khive(socket_path="/tmp/x.sock") # a scratch daemon

    ``namespace``, when given, is this client's default namespace for scoped
    helper ops; a per-call ``namespace=`` overrides it. ``None`` sends no op
    namespace unless a call passes one. ``visible_namespaces`` sets the
    session's visibility list for the local daemon connection.
    """

    def __init__(
        self,
        *,
        socket_path: str | None = None,
        transport: Transport | None = None,
        namespace: str | None = None,
        actor_id: str | None = None,
        visible_namespaces: list[str] | None = None,
        timeout: float = 30.0,
    ) -> None:
        if transport is None:
            transport = SocketTransport(socket_path)
        self.session = Session(
            transport,
            namespace=namespace,
            actor_id=actor_id,
            visible_namespaces=visible_namespaces,
            timeout=timeout,
        )
        self.daemon: DaemonHandle | None = None
        self.entities = _Entities(self)
        self.notes = _Notes(self)
        self.graph = _Graph(self)
        self.blobs = _Blobs(self)
        self.forms = _Forms(self)
        self.operation = _Operations(self)

    @classmethod
    def local(
        cls,
        *,
        socket_path: str | Path | None = None,
        packs: Sequence[str] | None = None,
        timeout: float = 30.0,
        namespace: str | None = None,
        actor_id: str | None = None,
        visible_namespaces: list[str] | None = None,
    ) -> Self:
        """Connect to a local daemon, starting one if needed.

        The returned client's ``daemon`` handle can stop a daemon started by
        this call. It does not stop a daemon that was already running.
        """
        from .local import ensure_daemon

        daemon = ensure_daemon(socket_path=socket_path, packs=packs, timeout=timeout)
        try:
            client = cls(
                socket_path=str(daemon.socket_path),
                namespace=namespace,
                actor_id=actor_id,
                visible_namespaces=visible_namespaces,
                timeout=timeout,
            )
        except BaseException:
            daemon.stop()
            raise
        client.daemon = daemon
        return client

    # -- raw planes --------------------------------------------------------

    def raw(self, ops: list[dict[str, Any]]) -> list[OpResult]:
        """Send pre-built ops; per-op outcomes in request order, unraised."""
        return [OpResult.model_validate(r) for r in self.session.request(encode(ops))]

    def batch(self, ops: list[dict[str, Any]]) -> list[OpResult]:
        """Like `raw`, but raises `BatchError` if any op failed."""
        results = self.session.request(encode(ops))
        parsed = [OpResult.model_validate(r) for r in results]
        failures = [(i, r.tool, r.error) for i, r in enumerate(parsed) if not r.ok]
        if failures:
            raise BatchError(results, failures)
        return parsed

    def _call(self, verb: str, /, *, namespace: str | None = None, **args: Any) -> Any:
        return _one(
            self.session.request(
                encode([op(verb, namespace=self.session._op_namespace(namespace), **args)])
            )
        )

    # -- database-wide reads ----------------------------------------------

    def stats(self, *, namespace: str | None = None) -> dict[str, Any]:
        return self._call("stats", namespace=namespace)

    def diagnostics(self, *, namespace: str | None = None) -> dict[str, Any]:
        """Writer/WAL/checkpoint/contention diagnostics (db_diagnostics)."""
        return self._call("db_diagnostics", namespace=namespace)

    def metrics(self) -> dict[str, Any]:
        """Server-side gauge snapshot straight off the frame (no dispatch)."""
        return self.session.metrics()

    def whoami(self, *, namespace: str | None = None) -> dict[str, Any]:
        """Report the server's resolved default identity for this connection.

        Without an explicit ``namespace=``, this does not attach the session's
        client-side default namespace: the daemon resolves an unscoped call's
        write namespace to ``"local"`` (its connection default) alongside the
        caller's full ``visible_namespaces`` set, whereas
        ``Khive(namespace=...)`` is a client-side default applied to scoped
        helper ops. Pass ``namespace=`` explicitly to inspect how the server
        resolves that single-namespace scope.
        """
        return _one(self.session.request(encode([op("whoami", namespace=namespace)])))

    def get(self, id: str, *, namespace: str | None = None) -> dict[str, Any]:
        """Fetch any record by id — entity, note, or edge, auto-detected."""
        return self._call("get", id=id, namespace=namespace)

    def query(
        self, text: str, *, page_size: int | None = None, namespace: str | None = None
    ) -> Any:
        """GQL or SPARQL. Deterministically paged; continue with SKIP."""
        return self._call("query", query=text, page_size=page_size, namespace=namespace)

    def search(
        self,
        query: str,
        *,
        kind: str = "entity",
        limit: int | None = None,
        min_rank_score: float | None = None,
        min_score: float | None = None,
        namespace: str | None = None,
    ) -> list[dict[str, Any]]:
        """KG search with a strategy-local, inclusive rank floor in [0, 1].

        ``min_score`` is a deprecated exact alias of ``min_rank_score``;
        supplying both is invalid, even when equal. Hit dictionaries retain
        ``rank_score``, ``rank_score_kind``, and available ``signals`` unchanged.
        ``score`` is the deprecated rank alias, not calibrated relevance.
        """
        if min_rank_score is not None and min_score is not None:
            raise ValueError("supply only one of min_rank_score and min_score")
        raw = self._call(
            "search",
            kind=kind,
            query=query,
            limit=limit,
            min_rank_score=min_rank_score,
            min_score=min_score,
            namespace=namespace,
        )
        if isinstance(raw, dict):
            return raw.get("items", raw.get("results", []))
        return raw or []


class _Entities:
    def __init__(self, db: Khive) -> None:
        self._db = db

    def create(
        self,
        entity: Entity | None = None,
        /,
        *,
        namespace: str | None = None,
        **fields: Any,
    ) -> Entity:
        e = entity or Entity(**fields)
        raw = self._db._call(
            "create",
            kind=e.kind,
            name=e.name,
            description=e.description,
            properties=e.properties or None,
            tags=e.tags or None,
            namespace=namespace if namespace is not None else e.namespace,
        )
        return Entity.model_validate(raw)

    def get(self, id: str, *, namespace: str | None = None) -> Entity:
        return Entity.model_validate(self._db._call("get", id=id, namespace=namespace))

    def list(
        self,
        *,
        kind: str = "entity",
        limit: int | None = None,
        offset: int | None = None,
        namespace: str | None = None,
        **filters: Any,
    ) -> Page:
        raw = self._db._call(
            "list", kind=kind, limit=limit, offset=offset, namespace=namespace, **filters
        )
        return _page(raw, Entity.model_validate, cursor_key="entities")

    def update(self, id: str, *, namespace: str | None = None, **patch: Any) -> Entity:
        raw = self._db._call("update", id=id, namespace=namespace, **patch)
        return Entity.model_validate(raw)

    def delete(self, id: str, *, hard: bool = False, namespace: str | None = None) -> Any:
        return self._db._call("delete", id=id, hard=hard or None, namespace=namespace)

    def merge(self, into_id: str, from_id: str, *, namespace: str | None = None) -> Any:
        return self._db._call("merge", into_id=into_id, from_id=from_id, namespace=namespace)


class _Notes:
    def __init__(self, db: Khive) -> None:
        self._db = db

    def create(
        self,
        note: Note | None = None,
        /,
        *,
        fence: dict[str, Any] | list[dict[str, Any]] | None = None,
        embed: bool | None = None,
        namespace: str | None = None,
        **fields: Any,
    ) -> Note:
        n = note or Note(**fields)
        # subject rides in properties until the daemon grows the column.
        props = {**n.properties, "subject": n.subject} if n.subject else (n.properties or None)
        raw = self._db._call(
            "create",
            kind=n.kind,
            content=n.content,
            key=n.key,
            fence=fence,
            embed=embed,
            properties=props or None,
            tags=n.tags or None,
            namespace=namespace if namespace is not None else n.namespace,
        )
        return _note_from_wire(raw)

    def get(self, id: str, *, namespace: str | None = None) -> Note:
        return _note_from_wire(self._db._call("get", id=id, namespace=namespace))

    def list(
        self,
        *,
        kind: str = "note",
        limit: int | None = None,
        namespace: str | None = None,
        **filters: Any,
    ) -> Page:
        raw = self._db._call("list", kind=kind, limit=limit, namespace=namespace, **filters)
        return _page(raw, _note_from_wire, cursor_key="notes")


class _Graph:
    def __init__(self, db: Khive) -> None:
        self._db = db

    def link(
        self,
        source_id: str,
        target_id: str,
        kind: EdgeRelation | str,
        *,
        source_weight: float = 1.0,
        target_weight: float = 1.0,
        metadata: dict[str, Any] | None = None,
        namespace: str | None = None,
    ) -> Edge:
        """Binary directed edge — the two-incidence special case."""
        return self.hyperlink(
            kind,
            members=[
                Incidence(node_id=source_id, role="source", weight=source_weight),
                Incidence(node_id=target_id, role="target", weight=target_weight),
            ],
            metadata=metadata,
            namespace=namespace,
        )

    def hyperlink(
        self,
        kind: EdgeRelation | str,
        *,
        members: list[Incidence],
        metadata: dict[str, Any] | None = None,
        namespace: str | None = None,
    ) -> Edge:
        """One edge over N weighted incidences.

        TEMPORARY wire mapping: the daemon stores flat binary edges, so the
        full incidence list rides in metadata["incidences"] and the flat
        columns carry source/target (first two members) with the source's
        weight. Deletes when graph_incidences lands server-side."""
        if len(members) < 2:
            raise ValueError("an edge needs at least two members")
        src, tgt = members[0], members[1]
        meta = dict(metadata or {})
        meta["incidences"] = [m.model_dump() for m in members]
        raw = self._db._call(
            "link",
            source_id=src.node_id,
            target_id=tgt.node_id,
            relation=str(getattr(kind, "value", kind)),
            weight=src.weight,
            metadata=meta,
            namespace=namespace,
        )
        return _edge_from_wire(raw)

    def neighbors(
        self,
        node_id: str,
        *,
        direction: str | None = None,
        relations: list[str] | None = None,
        namespace: str | None = None,
    ) -> Any:
        return self._db._call(
            "neighbors",
            node_id=node_id,
            direction=direction,
            relations=relations,
            namespace=namespace,
        )

    def traverse(
        self,
        roots: list[str],
        *,
        max_depth: int | None = None,
        direction: str | None = None,
        relations: list[str] | None = None,
        limit: int | None = None,
        namespace: str | None = None,
    ) -> Any:
        return self._db._call(
            "traverse",
            roots=roots,
            max_depth=max_depth,
            direction=direction,
            relations=relations,
            limit=limit,
            namespace=namespace,
        )

    def edges(
        self, *, limit: int | None = None, namespace: str | None = None, **filters: Any
    ) -> Page:
        raw = self._db._call("list", kind="edge", limit=limit, namespace=namespace, **filters)
        return _page(raw, _edge_from_wire, cursor_key="edges")

    # -- incidence-aware reads (client-side PROTOTYPE) ---------------------
    # The target engine computes these as an incidence join server-side:
    #   neighbors(x) = incidences[node=x] JOIN incidences[same edge, node!=x]
    # Until that lands, these scan the edge list client-side. Correct on any
    # edge arity; O(edges) — fine for experiments, not for a big store.

    def incident(
        self, node_id: str, *, kind: str | None = None, namespace: str | None = None
    ) -> list[Edge]:
        """Every edge this node participates in, whatever its arity."""
        page = self.edges(limit=1000, namespace=namespace)
        return [
            e
            for e in page.items
            if node_id in e.node_ids and (kind is None or e.kind.value == kind)
        ]

    def co_members(
        self, node_id: str, *, namespace: str | None = None
    ) -> list[tuple[Edge, Incidence]]:
        """(edge, other-member) pairs — the hypergraph neighbor view,
        each neighbor carrying ITS OWN weight in the shared edge."""
        return [
            (e, m) for e in self.incident(node_id, namespace=namespace) for m in e.others(node_id)
        ]


class _Blobs:
    """Content-addressed blob store: bytes in, BLAKE3 ContentRef out.

    Storage backend (local file tree vs S3) is the daemon's config, not the
    client's concern — same put/get/stat either way. Idempotent: identical
    bytes return the identical ref without a re-write."""

    def __init__(self, db: Khive) -> None:
        self._db = db

    def put(self, data: bytes, *, namespace: str | None = None) -> str:
        raw = self._db._call("blob.put", bytes=base64.b64encode(data).decode(), namespace=namespace)
        return raw["content_ref"]

    def get(self, content_ref: str, *, namespace: str | None = None) -> bytes:
        raw = self._db._call("blob.get", content_ref=content_ref, namespace=namespace)
        return base64.b64decode(raw["bytes"])

    def stat(self, content_ref: str, *, namespace: str | None = None) -> dict[str, Any]:
        return self._db._call("blob.stat", content_ref=content_ref, namespace=namespace)

    # -- attachments (PROTOTYPE carrier) -----------------------------------
    # The db has a first-class attachments table keyed (record, role), but
    # no public verb writes it yet. Until that verb lands, the attachment
    # descriptor rides in the record's properties["attachments"][role] and
    # the bytes live in the blob store — same information, migratable.

    def attach(
        self,
        record_id: str,
        data: bytes,
        *,
        role: str = "attachment",
        media_type: str | None = None,
        namespace: str | None = None,
    ) -> Attachment:
        ref = self.put(data, namespace=namespace)
        att = Attachment(content_ref=ref, role=role, media_type=media_type, size=len(data))
        rec = self._db._call("get", id=record_id, namespace=namespace)
        atts = dict((rec.get("properties") or {}).get("attachments") or {})
        atts[role] = att.model_dump(exclude_none=True)
        props = dict(rec.get("properties") or {})
        props["attachments"] = atts
        self._db._call("update", id=record_id, properties=props, namespace=namespace)
        return att

    def attachment(
        self, record_id: str, role: str = "attachment", *, namespace: str | None = None
    ) -> bytes:
        rec = self._db._call("get", id=record_id, namespace=namespace)
        atts = (rec.get("properties") or {}).get("attachments") or {}
        if role not in atts:
            raise KeyError(f"record {record_id} has no attachment role {role!r}")
        return self.get(atts[role]["content_ref"], namespace=namespace)


def _json_pretty(value: Any) -> str:
    return json.dumps(value, indent=2, default=str)


class _Forms:
    """Load, inspect, and check forms using the forms pack."""

    def __init__(self, db: Khive) -> None:
        self._db = db

    def _call(self, verb: str, /, *, namespace: str | None = None, **args: Any) -> Any:
        return self._db._call(f"forms.{verb}", namespace=namespace, **args)

    def load(self, document: dict[str, Any], *, namespace: str | None = None) -> dict[str, Any]:
        return self._call("load", document=document, namespace=namespace)

    def add_item(
        self,
        form: str,
        item: dict[str, Any],
        *,
        field: dict[str, Any] | None = None,
        value: dict[str, Any] | None = None,
        same_as: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "add_item",
            form=form,
            item=item,
            field=field,
            value=value,
            same_as=same_as,
            namespace=namespace,
        )

    def same(
        self,
        item: str,
        *,
        field: str | None = None,
        new_field: dict[str, Any] | None = None,
        aliases: list[str] | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "same",
            item=item,
            field=field,
            new_field=new_field,
            aliases=aliases,
            namespace=namespace,
        )

    def split(
        self,
        field: str,
        item: str,
        existing_name: str,
        new_name: str,
        new_definition: str,
        *,
        existing_definition: str | None = None,
        general_definition: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "split",
            field=field,
            item=item,
            existing_name=existing_name,
            new_name=new_name,
            new_definition=new_definition,
            existing_definition=existing_definition,
            general_definition=general_definition,
            namespace=namespace,
        )

    def fields(
        self,
        text: str,
        *,
        form: str | None = None,
        without_form: bool | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "fields", text=text, form=form, without_form=without_form, namespace=namespace
        )

    def resolve(
        self,
        text: str,
        *,
        form: str | None = None,
        types: list[str] | None = None,
        limit: int | None = None,
        min_rung: str | None = None,
        min_similarity: float | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "resolve",
            text=text,
            form=form,
            types=types,
            limit=limit,
            min_rung=min_rung,
            min_similarity=min_similarity,
            namespace=namespace,
        )

    def neighbourhood(
        self,
        *,
        node: str | None = None,
        nodes: list[str] | None = None,
        depth: int | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call("neighbourhood", node=node, nodes=nodes, depth=depth, namespace=namespace)

    def terms(self, *, namespace: str | None = None) -> dict[str, Any]:
        return self._call("terms", namespace=namespace)

    def subjects(
        self,
        form: str,
        *,
        revision: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call("subjects", form=form, revision=revision, namespace=namespace)

    def check(
        self,
        forms: list[str],
        *,
        answers: dict[str, Any] | list[dict[str, Any]] | None = None,
        channel: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "check", forms=forms, answers=answers, channel=channel, namespace=namespace
        )

    def lint(self, *, namespace: str | None = None) -> dict[str, Any]:
        return self._call("lint", namespace=namespace)

    def export(self, *, namespace: str | None = None) -> dict[str, Any]:
        return self._call("export", namespace=namespace)

    def replay(
        self,
        document: dict[str, Any],
        *,
        abandon: bool | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call("replay", document=document, abandon=abandon, namespace=namespace)


class _Operations:
    """Read and record operations using the operation pack."""

    def __init__(self, db: Khive) -> None:
        self._db = db

    def _call(self, verb: str, /, *, namespace: str | None = None, **args: Any) -> Any:
        return self._db._call(f"operation.{verb}", namespace=namespace, **args)

    def define(
        self,
        document: dict[str, Any],
        *,
        effective_from: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "define", document=document, effective_from=effective_from, namespace=namespace
        )

    def open(
        self,
        *,
        type: str | None = None,
        version: int | None = None,
        as_of: str | None = None,
        unapproved: bool | None = None,
        type_namespace: str | None = None,
        bindings: dict[str, Any] | None = None,
        parent: str | None = None,
        observed_at: str | None = None,
        goals: list[str] | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "open",
            type=type,
            version=version,
            as_of=as_of,
            unapproved=unapproved,
            type_namespace=type_namespace,
            bindings=bindings,
            parent=parent,
            observed_at=observed_at,
            goals=goals,
            namespace=namespace,
        )

    def bind(
        self,
        operation: str,
        slot: str,
        identity: dict[str, Any],
        *,
        key: str | None = None,
        observed_at: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "bind",
            operation=operation,
            slot=slot,
            identity=identity,
            key=key,
            observed_at=observed_at,
            namespace=namespace,
        )

    def record(
        self,
        operation: str,
        items: list[dict[str, Any]],
        *,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call("record", operation=operation, items=items, namespace=namespace)

    def frontier(
        self,
        operation: str,
        *,
        as_of: str | None = None,
        basis: str | None = None,
        group_by: str | None = None,
        forms: list[str] | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "frontier",
            operation=operation,
            as_of=as_of,
            basis=basis,
            group_by=group_by,
            forms=forms,
            namespace=namespace,
        )

    def facts(
        self,
        operation: str,
        *,
        as_of: str | None = None,
        basis: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        """Read the facts in force, optionally at a cutoff or in recorded order."""
        return self._call(
            "facts", operation=operation, as_of=as_of, basis=basis, namespace=namespace
        )

    def check(
        self,
        operation: str,
        *,
        as_of: str | None = None,
        basis: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "check", operation=operation, as_of=as_of, basis=basis, namespace=namespace
        )

    def resolve(
        self,
        form: str,
        *,
        type: str | None = None,
        operation: str | None = None,
        version: int | None = None,
        type_namespace: str | None = None,
        revision: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "resolve",
            form=form,
            type=type,
            operation=operation,
            version=version,
            type_namespace=type_namespace,
            revision=revision,
            namespace=namespace,
        )

    def decide(
        self,
        type: str,
        form: str,
        subjects: list[str],
        reason: str,
        *,
        slot: str | None = None,
        not_this_type: bool | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "decide",
            type=type,
            form=form,
            subjects=subjects,
            reason=reason,
            slot=slot,
            not_this_type=not_this_type,
            namespace=namespace,
        )

    def export_records(
        self,
        *,
        ids: list[str] | None = None,
        type: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call("export_records", ids=ids, type=type, namespace=namespace)

    def import_records(
        self, document: dict[str, Any], *, namespace: str | None = None
    ) -> dict[str, Any]:
        return self._call("import_records", document=document, namespace=namespace)

    def trace(
        self,
        operation: str,
        *,
        voided: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call("trace", operation=operation, voided=voided, namespace=namespace)

    def traces(
        self,
        *,
        goal: str | None = None,
        document_type: str | None = None,
        act_type: str | None = None,
        typed: bool | None = None,
        identity: dict[str, Any] | None = None,
        voided: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "traces",
            goal=goal,
            document_type=document_type,
            act_type=act_type,
            typed=typed,
            identity=identity,
            voided=voided,
            namespace=namespace,
        )

    def list(
        self,
        *,
        goal: str | None = None,
        opened_from: str | None = None,
        opened_to: str | None = None,
        typed: bool | None = None,
        trace: str | None = None,
        voided: str | None = None,
        identity: dict[str, Any] | None = None,
        type: str | None = None,
        parent: str | None = None,
        page: dict[str, Any] | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "list",
            goal=goal,
            opened_from=opened_from,
            opened_to=opened_to,
            typed=typed,
            trace=trace,
            voided=voided,
            identity=identity,
            type=type,
            parent=parent,
            page=page,
            namespace=namespace,
        )

    def get(self, id: str, *, namespace: str | None = None) -> dict[str, Any]:
        return self._call("get", id=id, namespace=namespace)

    def contract(
        self,
        *,
        type: str | None = None,
        version: int | None = None,
        type_namespace: str | None = None,
        proposal: str | None = None,
        as_of: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        """Read a published type and version or a proposal with its approval parts."""
        return self._call(
            "contract",
            type=type,
            version=version,
            type_namespace=type_namespace,
            proposal=proposal,
            as_of=as_of,
            namespace=namespace,
        )

    def conform(
        self,
        operation: str | None = None,
        *,
        operations: list[str] | None = None,
        type: str | None = None,
        version: int | None = None,
        type_namespace: str | None = None,
        proposal: str | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        """Read departures for one operation, or counts for a population."""
        return self._call(
            "conform",
            operation=operation,
            operations=operations,
            type=type,
            version=version,
            type_namespace=type_namespace,
            proposal=proposal,
            namespace=namespace,
        )

    def propose(
        self,
        goal: str,
        trace: str,
        type: str,
        *,
        voided: str | None = None,
        approvers: dict[str, Any] | None = None,
        namespace: str | None = None,
    ) -> dict[str, Any]:
        return self._call(
            "propose",
            goal=goal,
            trace=trace,
            type=type,
            voided=voided,
            approvers=approvers,
            namespace=namespace,
        )
