# Memory and Recall

This guide covers how the memory pack works in khive: how to store memories with
appropriate salience, how decay affects recall ranking, and patterns for
effective cross-session recall.

## Two memory types

khive supports two memory types:

| Type       | What it stores                                  | When to use                                        |
| ---------- | ----------------------------------------------- | -------------------------------------------------- |
| `episodic` | Session events, conversations, task completions | Default. Context that happened at a specific time. |
| `semantic` | Patterns, insights, reusable knowledge          | Facts and rules that are useful across sessions.   |

These are the only valid values. There is no `procedural` or `working` memory
type.

## Storing memories

### Basic remember

```
request(ops="memory.remember(content=\"khive uses RRF fusion for hybrid search scoring\", salience=0.8, memory_type=\"semantic\")")
```

A server with a [receipt signing key](../credentials.md) configured returns an
opaque string in `visibility_token`; retain it if a subsequent recall must prove
visibility of this write. A configured key that cannot be resolved refuses before
the write. If custody becomes unavailable after the write commits, the error
retains the memory ID; it does not claim that the write was rolled back.

A server with no `[visibility_receipts]` configuration still stores the memory
with its receipt header, model fences and provenance marker. It returns
`visibility_token: null` and `visibility_token_reason: "visibility_key_unavailable"`
instead of a token, and never a clear or invented one. Such a write can be
proven for session recall once a key is configured and the same `key` is replayed
(see [Keyed replay receipts](#keyed-replay-receipts)).

### Parameters

| Parameter      | Type   | Default                          | Description                                                               |
| -------------- | ------ | -------------------------------- | ------------------------------------------------------------------------- |
| `content`      | string | required                         | The memory content                                                        |
| `salience`     | float  | episodic: 0.3 / semantic: 0.5    | Importance weight for recall ranking (0.0-1.0)                            |
| `decay_factor` | float  | episodic: 0.02 / semantic: 0.005 | Higher = faster decay. 0.02 ≈ 35-day half-life; 0.005 ≈ 139-day half-life |
| `memory_type`  | string | "episodic"                       | `episodic` or `semantic`                                                  |
| `source_id`    | uuid   | none                             | Entity or note this memory annotates                                      |
| `key`          | string | none                             | Stable identity for an exact keyed replay                                 |

### Reserved properties

The `properties` object stores caller metadata. These names are reserved; use
the replacement below instead of placing them inside `properties`.

| Reserved name | Replacement                                                                                                                      |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `memory_type` | use the top-level `memory_type` parameter                                                                                        |
| `tags`        | use the top-level `tags` parameter                                                                                               |
| `attribution` | omit `attribution`; the runtime sets it for anonymous callers                                                                    |
| `supersedes`  | use a `memory.apply_batch` row with `action="supersede"`, or `link(relation="supersedes")` from the new memory to the old memory |

For two existing memory rows, link the new memory to the old memory using the
new memory's namespace, which the caller must be allowed to write:

```text
link(
    source_id="<new_memory_id>",
    target_id="<old_memory_id>",
    relation="supersedes",
    namespace="<new_memory_namespace>"
)
```

The old memory stays stored. `memory.apply_batch` can create the replacement and
its edge together using a `supersede` row; its default `dry_run=true` previews
the requested writes. See [batch memory rewrites](../adr/ADR-021-memory-pack.md#amendment-batch-apply-for-memory-rewrites-2026-11-02)
for the row fields and validation rules.

### Salience calibration

Salience determines how prominently a memory surfaces during recall. Use these
ranges:

| Salience | Use for                                      | Example                                     |
| -------- | -------------------------------------------- | ------------------------------------------- |
| 0.85-1.0 | Critical directives, safety constraints      | "Never delete the production database"      |
| 0.7-0.8  | Key insights, reusable patterns, corrections | "RRF scoring requires cosine normalization" |
| 0.5-0.7  | Session summaries, routine context           | "Completed attention benchmark run"         |
| < 0.5    | Low-value, ephemeral, auto-generated         | Routine status updates                      |

A common mistake is inflating salience: if everything is 0.9+, the scoring
signal is lost and recall becomes unranked.

### Linking memories to entities

```
request(ops="memory.remember(content=\"FlashAttention-3 uses asynchronous tiling on H100\", salience=0.7, source_id=\"<entity_id>\")")
```

The `source_id` creates an `annotates` edge from the memory note to the
specified entity. This makes the memory discoverable via `neighbors` on that
entity.

## Recalling memories

### Basic recall

```
request(ops="memory.recall(query=\"attention optimization\", limit=5)")
```

The default Agent JSON shows a compact scored list of matching memories:

```json
[
  {
    "id": "11111111",
    "full_id": "11111111-1111-4111-8111-111111111111",
    "content": "FlashAttention-3 uses async tiling...",
    "name": null,
    "score": 0.72
  },
  {
    "id": "22222222",
    "full_id": "22222222-2222-4222-8222-222222222222",
    "content": "PagedAttention reduces KV cache...",
    "name": null,
    "score": 0.58
  }
]
```

The five default fields are `id`, `full_id`, `content`, `name` and `score`.
An unnamed memory has `name: null`. Use `full_id` for strict
`memory.feedback(id=...)` across requests. Actual serving-status markers and
explicitly requested source/breakdown evidence also remain visible.
`presentation=verbose` returns full canonical rows, including salience,
properties, scoring internals and attribution. Human JSON also keeps full
rows. Verbose does not implicitly enable `include_breakdown`,
`include_source_id` or `full_content`.

### Recall with several queries

```text
request(ops='memory.recall(query=["attention optimization", "KV cache"], limit=5)')
```

An array returns one ranked list of unique memories. Each hit's `matched_queries` lists the
inputs that contributed to it in input order. The handler trims each string, skips exact
duplicates, and accepts up to eight distinct inputs totaling 4,096 UTF-8 bytes. A one-input
array has the same scores and order as the corresponding string. You can include
`matched_queries` in a `fields` projection. On a scalar query the projected field is null.
The final selection generates one recall event and one serve-ledger batch.

### Recall parameters

| Parameter      | Type                       | Default  | Description                                    |
| -------------- | -------------------------- | -------- | ---------------------------------------------- |
| `query`        | string or array of strings | required | Search query or queries                        |
| `fields`       | list                       | none     | Nonempty list of returned row fields           |
| `limit`        | int                        | 10       | Max results                                    |
| `min_score`    | float                      | none     | Minimum composite score threshold              |
| `min_salience` | float                      | none     | Minimum salience filter                        |
| `memory_type`  | string                     | none     | Filter by memory type                          |
| `tags`         | list                       | none     | Filter by tags                                 |
| `tag_mode`     | string                     | "any"    | `any` (OR) or `all` (AND) for tag matching     |
| `exclude_ids`  | list                       | none     | Up to 100 memory UUIDs omitted before ranking  |

### Select recall fields

```text
request(ops="memory.recall(query=\"attention optimization\", fields=[\"full_id\",\"content\",\"rank_score\"])")
```

`fields` accepts only the [closed recall field list](../../crates/khive-pack-memory/docs/api/recall-pipeline.md#row-projection-and-presentation).
Names are exact and case-sensitive; empty lists, unknown names, non-string
entries, wildcards and dotted paths are refused before retrieval. Duplicate
names produce one key. Omission or null keeps the ordinary canonical row and
default presentation. A requested absent optional value is null. There are no
property aliases; select `properties` to return that object.

Selecting `source_id` or `breakdown` does not turn on their optional work; use
`include_source_id` or `include_breakdown` too. Requested nulls, empty values,
full UUIDs and numeric precision survive presentation, including `auto` and
`table`; the chosen format still determines rendering. Without explicit fields,
those view formats keep their ordinary reductions and omit `full_id` unless
Verbose.

A nonempty degraded hit keeps its actual `degraded` and failure-site
`degraded_reason` under any selection, and a budget-capped hit keeps
`truncated`. Thus `fields=["content"]` returns content plus those markers when
present, and content alone for a healthy complete hit. No false or null marker
is added, even when its name is selected. Existing outer diagnostics and timing
reports remain intact, with no new wrapper.

A query whose every term is shorter than three characters (a one- or
two-character CJK word, `kv`) is answered by scanning the newest rows of the
text index, at most `fts_gather.short_term_scan_rows` of them (default 20,000;
0 turns the scan off). When the scan stops at that bound with older rows
unread, each hit carries `degraded: "short_term_scan_bound"` and a
`degraded_reason` saying so, and an empty result comes back as
`{results: [], degraded: true, degraded_reason}`. A vector failure in the same
recall keeps its own `ann_unavailable` marker.

Projection changes rows only, after serving evidence and hit/miss bookkeeping.
Matching, ranking, visibility, budgets and stored data are unchanged. `$prev`
sees the projected row: selecting only content removes `$prev[0].full_id`.
By contrast, compact default display leaves full canonical rows available to
chains. Keep `full_id` in a selection when the next operation needs a feedback
handle.

### Tag-filtered recall

```
request(ops="memory.recall(query=\"search optimization\", tags=[\"khive\", \"retrieval\"], tag_mode=\"any\")")
```

### Session consistency

Recall defaults to `consistency: "eventual"`. To require visibility of a completed
write, send its returned token unchanged with `consistency: "session"`:

```text
memory.recall(
    query="search optimization",
    consistency="session",
    visibility_token="<returned opaque string>"
)
```

| Parameter          | Type    | Default      | Description                                    |
| ------------------ | ------- | ------------ | ---------------------------------------------- |
| `consistency`      | string  | `"eventual"` | `eventual` or `session`                        |
| `visibility_token` | string  | none         | Returned receipt; required for session recall  |
| `timeout_ms`       | integer | 0            | Bounded wait for visibility, at most 10,000 ms |

The server authenticates the receipt and checks its namespace against the
caller's authorized read scope. The receipt cannot add a namespace to that scope.
Its model fences must belong to the recall's requested model set. A zero-model
receipt still requires authentication, namespace authorization and a valid age.
Eventual recall ignores an optional token.

Receipts expire after 24 hours. A timestamp more than five minutes in the future
is invalid. Session recall rejects the old clear v1 object with
`visibility_token_legacy`; it does not treat that object as an authenticated
receipt. Malformed or tampered receipts are invalid input. An expired receipt
returns `freshness_unmet` with reason `visibility_token_expired` and is not
retryable. An unknown or unavailable key, including a server with no receipt
configuration, returns reason `visibility_key_unavailable` and is retryable after
custody is restored.

Success proves coverage in the same snapshot that produced the recall candidates.
It does not guarantee that a particular memory survives ranking, filters or a zero
result limit. An unprovable fence returns `freshness_unmet`. A nonzero timeout
waits only within the requested bound and remaining request deadline, and honors
cancellation.

### Keyed replay receipts

An exact replay using the same `key` and content retains the original memory and
its durable visibility fences, then seals a fresh token with the current key and
issue time. It creates no new vector or ANN log entry. This includes a memory
first written without a receipt key: the replay seals the fences stored at that
write. Differing content under a held key remains a conflict.

Some historical identities cannot supply a receipt. These exact replay refusals
include `memory_id` and `domain_disposition: "not_committed"`:

| Reason                            | Meaning                                        | Retryable |
| --------------------------------- | ---------------------------------------------- | --------- |
| `legacy_receipt_absent`           | Proven legacy identity has no original receipt | No        |
| `receipt_epoch_unknown`           | Provenance is absent, unknown or contradictory | No        |
| `receipt_temporarily_unavailable` | Modern identity has an incomplete receipt      | Yes       |

An unreadable provenance store is an availability failure, not evidence of a
legacy identity. Refusals do not mint new fences or replace the held memory.
Eventual recall remains available. A failure after a new write committed has a
different disposition; do not interpret every receipt error as a failed write.

## Browsing current memories

Use an opt-in structural filter to browse memories that have no visible live
incoming `supersedes` edge:

```text
request(ops="list(kind=\"memory\", tags=[\"pinned\"], exclude_superseded=true, after=\"\", limit=20)")
```

`kind="note", note_kind="memory"` accepts the same option. Omission or false
keeps the existing list behavior. A stored `status="active"` does not mean that
a memory has no successor: this filter changes only the returned view, and
`get` still returns the stored older memory.

An incoming edge suppresses its target even if the successor is outside the
requested tags or page. Only edges in the request's visible namespaces count.
Soft-deleting the successor leaves its live edge in place and keeps the older
memory excluded; restoring the successor changes nothing. Removing the edge
lifts that edge's suppression. Other live incoming edges can still exclude it.
This option tests graph edges, not the legacy `properties.supersedes` values
that recall also considers, and it does not reproduce recall's ranking.

Pass each non-null `next_after` into the next request with the same filters.
A scan that reaches its 10,000-row ceiling returns `scan_incomplete: true` and
`has_more: true`; its cursor advances past scanned excluded rows even when the
page is empty. Offset mode may reach the same ceiling without making progress,
so use cursor mode to continue. See the [list reference](api-reference.md#list--assertive)
for keyed pagination, limits and live-walk semantics.

## Scoring formula

Recall ranking uses a composite score:

$$\text{composite} = 0.70 \cdot \text{retrieval} + 0.20 \cdot \text{salience} \cdot \text{decay} + 0.10 \cdot \text{temporal}$$

Where:

- **retrieval_score** (70% weight): RRF fusion of FTS5 keyword match and vector
  similarity
- **salience * decay_weight** (20% weight): the memory's importance, decayed
  over time
- **temporal_score** (10% weight): recency bonus

### Decay math

Decay follows an exponential curve:

$$w_{\text{decay}} = e^{-\lambda \cdot t}$$

where $\lambda$ is `decay_factor` and $t$ is age in days.

With the episodic default `decay_factor=0.02`:

- After 1 day: 98% of original salience
- After 7 days: 87%
- After 35 days: 50% (half-life)
- After 69 days: 25%
- After 180 days: 3%

With the semantic default `decay_factor=0.005`:

- After 1 day: 99.5% of original salience
- After 30 days: 86%
- After 139 days: 50% (half-life)
- After 365 days: 16%

Higher `decay_factor` means faster decay:

- `0.001`: very slow (693-day half-life), for permanent reference memories
- `0.005`: slow (139-day half-life), semantic default, good for durable facts
- `0.02`: moderate (35-day half-life), episodic default, good for session context
- `0.05`: fast (14-day half-life), for session-specific context
- `0.1`: very fast (7-day half-life), for truly ephemeral context

## Brain integration

The Brain pack provides Bayesian profile tuning based on feedback signals. After
recalling memories, you can feed back which results were useful:

### Auto-feedback (recommended)

```
request(ops="brain.auto_feedback(query=\"<recall query>\", results=[{\"id\": \"<mem1_uuid>\"}, {\"id\": \"<mem2_uuid>\"}], target_id=\"<mem1_uuid>\", signal=\"implicit_positive\")")
```

Call this after `memory.recall` with the exact result you judged and the signal
you intend. Omit `signal` to abstain without writing a feedback event.

### Manual feedback

```
request(ops="brain.feedback(id=\"<full_uuid>\", signal=\"useful\")")
```

Signals: `useful`, `not_useful`, `wrong`, `explicit_positive`,
`explicit_negative`, `correction`.

Note: `id` accepts a full UUID or a globally unique hex prefix of at least eight characters.

## Usage patterns

### Session summary

At the end of a work session, store key findings:

```
request(ops="memory.remember(content=\"SESSION: Completed FlashAttention-3 benchmark. Key finding: 2.3x speedup over FA2 on H100, but no improvement on A100 due to async tile dependency.\", salience=0.65, memory_type=\"episodic\")")
```

### Key insight

When you discover something reusable:

```
request(ops="memory.remember(content=\"INSIGHT: knowledge.search with rerank=true gives normalized 0-1 scores vs raw RRF ~0.016. Always use rerank for score comparison.\", salience=0.75, memory_type=\"semantic\")")
```

### Session start recall

At the beginning of a session, recall recent context:

```
request(ops="memory.recall(query=\"recent session work progress\", limit=5, memory_type=\"episodic\")")
```

Then make targeted recalls based on what you are about to work on:

```
request(ops="memory.recall(query=\"FlashAttention benchmark results\", limit=5)")
```

### Agent handoff

When handing off work to another agent:

```
request(ops="memory.remember(content=\"HANDOFF: Attention benchmark suite is ready at benchmarks/attention/. Next step: run on H100 cluster. Contact: agent:platform for GPU allocation.\", salience=0.8, memory_type=\"episodic\")")
```

## See also

- [Search and Retrieval](search.md): how hybrid search and RRF fusion work
- [Prompt Cookbook](prompt-cookbook.md): memory verb patterns
- [GTD Task Management](tasks.md): task lifecycle (often paired with memory
  for context)
- [Agent Sessions and Data Ingest](sessions-and-ingest.md): a separate,
  session-scoped persistence model for transcripts and provider mirrors
