# khive

Python client for the khive knowledge-graph database.

Install the package with `pip install khive` or `uv add khive`.
On Linux and macOS, `Khive.local()` connects to a running local daemon or
starts one if needed. It searches for `kkernel` in `KKERNEL`, the Python
environment's scripts directories, and `PATH`, in that order.
Linux and macOS platform wheels include `kkernel` with the knowledge graph,
forms, and operation packs. The daemon chooses which available packs to load
when it starts.

```python
from khive import Khive

db = Khive.local()
try:
    record = db.entities.create(kind="concept", name="LoRA")
    saved = db.entities.get(record.id)
    print(saved.name)
finally:
    db.daemon.stop()
```

`stop()` only stops a daemon started by that call. `Khive()` still connects
to an existing daemon without starting one.

| Platform | Local daemon | Remote HTTP transport |
| --- | --- | --- |
| Linux | Supported | Supported with the `cloud` extra |
| macOS | Supported | Supported with the `cloud` extra |
| Windows (pure wheel) | Not supported | Remote HTTP transport only, with the `cloud` extra |

The local client uses the daemon's Unix socket and never opens the database
file itself. On Windows, use `HttpTransport` or `khive.cloud` to connect to a
remote service; local daemon startup and the local Unix-socket transport are
not supported.

- Interface types are pydantic models (`Entity`, `Note`, `Edge`, `Page`).
  Every record shares one core — `id · kind · namespace · properties ·
  metadata · tags · created_at/updated_at/deleted_at` — and `kind` is the
  universal discriminator: an edge's kind IS its relation. This is the
  target contract; where the daemon still speaks older field names
  (`relation`, top-level `weight`) the client translates at the wire
  boundary until the server follows.
- The transport is swappable (`Transport` ABC): a Unix socket to a local
  daemon, or `HttpTransport` to a khive-cloud deployment (below). Client
  code does not change.
- A `batch()` is one request, not a transaction: ops succeed or fail
  individually and the per-op results say which.

## Helpers and namespaces

`Khive` groups its verb helpers by plane:

- Top-level reads: `stats`, `diagnostics`, `metrics`, `whoami`, `get`, `query`,
  `search` (plus `raw` and `batch` for pre-built ops)
- `db.entities`: `create`, `get`, `list`, `update`, `delete`, `merge`
- `db.notes`: `create`, `get`, `list`
- `db.graph`: `link`, `hyperlink`, `neighbors`, `traverse`, `edges`, `incident`,
  `co_members`
- `db.blobs`: `put`, `get`, `stat`, `attach`, `attachment`
- `db.forms`: `load`, `add_item`, `same`, `split`, `fields`, `resolve`,
  `neighbourhood`, `terms`, `subjects`, `check`, `lint`, `export`, `replay`
- `db.operation`: `define`, `open`, `bind`, `record`, `frontier`, `check`,
  `resolve`, `decide`, `export_records`, `import_records`, `trace`, `traces`,
  `list`, `get`, `propose`, `facts`, `contract`, `conform`

Use `db.operation.facts("op", basis="recorded")` to read facts in stored order.
Use `db.operation.list(type="permit", parent="op")` to filter headers, or
`db.operation.traces(identity={"kind": "party", "key": "a"})` to filter trace
groups. To inspect a published version, pass both `type` and `version` to
`db.operation.contract`. A proposal can be read by its `proposal` ID.

Passing `namespace="work"` to `Khive(...)` or `Khive.local(...)` sets a
client-side default namespace attached to every scoped helper op. Every helper
also accepts an optional `namespace=` keyword argument that overrides the
session default for that call; when neither is given, no `namespace` argument
is sent on the op. `whoami()` reports the server's resolved default identity
for the connection (`"local"` on the local daemon) unless given an explicit
`namespace=`.

Both constructors accept `visible_namespaces=["shared", "archive"]` for the
local daemon connection. This list defaults to empty. It travels on the
request frame and leaves each operation's `namespace` argument unchanged.
`HttpTransport` omits the list and uses the API key for identity.

## KG search ranking

`Khive.search` returns the server's hit dictionaries, including `rank_score`,
`rank_score_kind`, and `signals`:

```python
hits = db.search("low rank adaptation", min_rank_score=0.01)
for hit in hits:
    print(hit["id"], hit["rank_score"], hit["rank_score_kind"], hit["signals"])
```

`rank_score` orders results within the selected strategy and query; it is not a
probability, percent match, or calibrated relevance value. `rank_score_kind` is
one of `rrf`, `vector`, `keyword`, `weighted`, or `union`. The value includes the
strategy's post-fusion modifiers. `signals` contains available component
evidence, such as `keyword_score` or `vector_similarity`; unavailable components
are absent, and an empty object means no retained component evidence. The client
preserves the supplied evidence without filling missing keys with zero.

In v0.8, `score` remains a deprecated exact alias of `rank_score`.
`min_rank_score` accepts a floor in `[0, 1]` and retains hits whose rank is at
least that floor, after fusion and boosts and before truncation. The deprecated
`min_score` keyword is an exact alias; supplying both names raises `ValueError`
before transport, even when equal. These thresholds are strategy-local and do
not apply to component signals. Memory recall and knowledge search retain their
own score contracts.

## khive-cloud

See the [HTTP transport reference](docs/HTTP_TRANSPORT.md) for configuration,
the `khive-cloud` command, transport interfaces, and error handling.

The same `Khive` facade works against a remote khive-cloud deployment over
`HttpTransport` — install the `cloud` extra first (`pip install
'khive[cloud]'`, or `uv pip install -e '.[cloud]'` from a checkout):

```python
import khive

url = "https://khive-cloud.example"
db = khive.cloud(url, api_key)
# equivalent: khive.Khive(transport=khive.HttpTransport(url, api_key))

db.stats()
db.search("low rank adaptation", kind="entity")
```

`HttpTransport` speaks `POST /v1/request` (the same op-dispatch envelope the
socket daemon returns) and `GET /health`; a non-2xx response raises
`AuthError` (401/403), `RateLimited` (429), `BadRequest` (4xx), or
`ServerError` (5xx) — all subclasses of `HttpError`. An `AsyncHttpTransport`
twin is available for asyncio callers (used directly; `Session` itself stays
sync). Client-side identity (`namespace`, `actor_id`, `visible_namespaces`)
is not sent over this transport — khive-cloud resolves the principal from
the API key alone.

A plain `http://` base URL is refused unless its host is loopback
(`127.0.0.1`, `::1`, `localhost`); pass `allow_insecure=True` to
`khive.cloud(...)` or `HttpTransport(...)` to talk to a non-loopback host
over `http://` anyway.

MCP access — the same deployment's `request` tool over streamable HTTP — is
in `khive.mcp`:

```python
from khive.mcp import mcp_list_tools, mcp_request, mcp_session

mcp_list_tools(url, api_key)  # -> ["request"]
mcp_request(url, api_key, "stats()")  # sync convenience, asyncio.run under the hood

async with mcp_session(url, api_key) as session:
    await session.call_tool("request", {"ops": "stats()"})
```

## Check request syntax

`Session.plan(ops)` sends the original request text to the daemon's parser without
executing any operations:

```python
from khive import Session

session = Session()
plan = session.plan('create(kind="note", content="sample") | get(id=$prev.id)')
if plan["parsed"]:
    print(plan["mode"], plan["stage_count"], plan["stages"])
else:
    print(plan["error"])
```

The returned dictionary preserves the daemon's plan: each stage includes its
index, verb, pack, whether the verb is known, normalized arguments and unresolved
`prev_refs`. `limits` contains `max_ops`, `max_depth` and `max_input_len`. An unknown
verb has `known: false` and `pack: null`; it can still parse successfully.

A syntax error returns `parsed: false` and an error string, with no `stages`.
Transport failures and rejected frames still raise the usual client exceptions.
A plan is not permission to execute or a check that references will resolve.

Planning requires daemon protocol version 5. Older daemons raise
`ProtocolMismatch`; the client never falls back to sending the operations as an
ordinary request. Plan frames omit caller identity and rendering options; the
required namespace field is sent empty. `session.request(...)` retains its
ordinary dispatch behavior and returns per-operation results.

## Typed recall outcome

`Session.recall(query, ...)` runs one `memory.recall` and returns a `RecallOutcome`
instead of a raw row list, so the response class the daemon distinguishes survives
the client boundary:

```python
outcome = session.recall("what did we decide about retries", limit=5)
for hit in outcome.hits:          # RecallHit rows: id, score, content, ...
    print(hit.id, hit.score, hit.is_degraded, hit.is_truncated)
print(outcome.degraded, outcome.truncated, outcome.degraded_reason, outcome.envelope_class)
```

A non-empty recall is a bare row array with per-row `degraded` and `truncated`
stamps; an empty recall that needs a reason arrives as an object envelope
(`degraded`, `truncated`, or both). `RecallOutcome.from_result` reads either shape,
`enveloped` records which one arrived, and a clean empty recall has both flags false.
A failed op raises `OperationError` with the daemon's error object unchanged.

## Scratch database

Experiments should run against a scratch daemon, not a production store:

```bash
KHIVE_SOCKET=/tmp/khive-scratch.sock KHIVE_PID=/tmp/khive-scratch.pid \
  kkernel mcp --daemon --db /tmp/khive-scratch.db
```

```python
db = Khive(socket_path="/tmp/khive-scratch.sock")
```

## Tests

`pytest` boots its own scratch daemon (needs `kkernel` on PATH or
`KKERNEL=/path/to/kkernel`):

```bash
uv pip install -e '.[dev]'
pytest tests/
```

The cloud/MCP tests run against offline fake servers and need the
`cloud` extra (`uv pip install -e '.[dev,cloud]'`); without it they skip
cleanly rather than failing. `tests/test_cloud_live.py` is the exception —
it talks to a real khive-cloud deployment and is skipped unless
`KHIVE_CLOUD_URL` and `KHIVE_CLOUD_API_KEY` are both set.
