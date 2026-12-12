# khive-pack-memory

The memory verb pack for khive. Provides `memory.remember` and `memory.recall`
with decay-aware hybrid ranking over a dedicated `memory` note kind, plus
feedback and curation verbs.

## Verbs

| Verb                      | What it does                                                         |
| ------------------------- | -------------------------------------------------------------------- |
| `memory.remember`         | Create a memory note with salience and decay                         |
| `memory.recall`           | Recall memories via decay-aware hybrid (FTS + vector) ranking        |
| `memory.feedback`         | Emit feedback on a recalled record identified by its full UUID       |
| `memory.prune`            | Soft-delete memories below a salience floor and/or past `expires_at` |
| `memory.vacuum`           | Run SQLite `VACUUM` to reclaim space freed by soft-deleted rows      |
| `memory.apply_batch`      | Atomically apply memory writes with guarded supersede rules          |
| `memory.supersede_census` | Page stored supersede findings without changing records              |

These seven are `Visibility::Verb` (MCP-callable). `MemoryPack` also declares
five `Visibility::Subhandler` entries (`memory.recall_embed`,
`recall_candidates`, `recall_fuse`, `recall_rerank`, `recall_score`) that
expose the recall pipeline's intermediate stages for introspection — they are
not dispatched over the MCP wire.

See [stored supersede census](docs/api/supersede-census.md) for the fixed work budget, scoped continuation, and local versus remote findings.

## Decay-aware ranking

Every memory carries a `salience` (0.0-1.0) and a `decay_factor` (>= 0, higher
decays faster). Defaults are type-differentiated
(`memory.remember`'s `memory_type` parameter, `src/pack.rs`):

| `memory_type`        | default `salience` | default `decay_factor` | approx. half-life |
| -------------------- | ------------------ | ---------------------- | ----------------- |
| `episodic` (default) | 0.3                | 0.02                   | ~35 days          |
| `semantic`           | 0.5                | 0.005                  | ~139 days         |

Explicit caller-supplied values always override these defaults. `memory.recall`
fuses lexical and vector retrieval (`khive-fusion`, `khive-retrieval`,
`khive-vamana`) and combines relevance, salience, and age for ranking. The
response `score` stays within `[0, 1]`. The composite `rank_score` drives
ordering and may exceed `1.0` after profile posterior adjustments. See
[scoring and reranking](docs/api/scoring.md) for threshold and diversity rules.
Recall results also route feedback signals into per-namespace Beta-posterior
state (`khive-brain-core`'s `BalancedRecallState`) that tunes future ranking.

## Usage

`MemoryPack` requires the `kg` pack (`REQUIRES = ["kg"]`) and a registered
embedding provider for vector recall (`KhiveRuntime::register_embedder`):

```rust
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{KhiveRuntime, RuntimeConfig, VerbRegistryBuilder};
use serde_json::json;

let runtime = KhiveRuntime::new(RuntimeConfig::default())?;

let mut builder = VerbRegistryBuilder::new();
builder.register(KgPack::new(runtime.clone()));
builder.register(MemoryPack::new(runtime));
let registry = builder.build()?;

registry
    .dispatch(
        "memory.remember",
        json!({"content": "Vamana is sublinear at low intrinsic dimension", "memory_type": "semantic"}),
    )
    .await?;

let hits = registry
    .dispatch("memory.recall", json!({"query": "Vamana intrinsic dimension", "limit": 10}))
    .await?;
```

Over MCP: `request(ops="memory.recall(query=\"Vamana intrinsic dimension\", limit=10)")`.

## Storing a memory

`memory.remember` takes the fact as `content`. Anything else about the memory belongs in structured fields rather than in the text: `memory_type`, `tags`, `source_id`, and an optional `properties` object that records who wrote the memory, when, where, what kind it is, and any source ids.

```rust
registry
    .dispatch(
        "memory.remember",
        json!({
            "content": "Backups run nightly at 02:00",
            "memory_type": "semantic",
            "properties": {"author": "ops", "system": "backups", "reviewed": true}
        }),
    )
    .await?;
```

Rules for `properties`:

- It is a JSON object with at most 32 keys.
- Each key is 1-64 characters: a lowercase ASCII letter first, then lowercase letters, digits or `_`.
- The keys `memory_type`, `tags`, `attribution` and `supersedes` are reserved. Use the top-level `memory_type` and `tags` parameters, omit `attribution` (the runtime sets it for anonymous callers), and record a replacement with a `memory.apply_batch` row with `action="supersede"`, or `link(relation="supersedes")` from the new memory to the old memory.
- Each value is a string, a finite number, a boolean or an array of strings. `null`, nested objects and arrays with non-string items are refused.
- The serialized object is at most 8192 bytes. A larger object is refused with its measured size and the limit in the message; it is never truncated.

A refused call returns an invalid-input error that names the offending key and the rule.

Without `namespace`, both memory types are written to the caller's actor namespace. An explicit `namespace` always wins, `local` included. A caller with no actor (anonymous) writes to its own namespace, `local`, and every memory it writes, with or without `namespace`, is flagged with `attribution: "unresolved"` in its properties and in the response. Attributed writes carry no `attribution` key.

Every `memory.recall` hit carries `namespace` (where the memory is stored), `tags` (`[]` when none) and `properties` (the stored object, including `memory_type` and `tags`; `{}` when none) beside the content.

## Recalling the next memories

Pass `exclude_ids` to `memory.recall` with full UUIDs from earlier results. Excluded
memories do not consume fusion ranks or result slots. Retrieval widens within its
existing bounds to find other candidates. See [recall exclusions](docs/api/recall-exclusions.md)
for UUID validation and bounded refill behavior.

## Where this sits

`khive-pack-memory` sits alongside `khive-pack-gtd`, `khive-pack-comm`, and
`khive-pack-schedule` in the pack layer, depending on `khive-pack-kg` for the
note substrate and on `khive-fusion` / `khive-retrieval` / `khive-vamana` /
`khive-brain-core` for hybrid scoring, ANN recall, and decay-posterior state.
It registers into `khive-runtime`'s `VerbRegistry`, consumed by `khive-mcp`.
Governing ADR:
[ADR-021](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-021-memory-pack.md) (memory pack),
built on [ADR-017](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-017-pack-standard.md) (pack standard)
and [ADR-014](https://github.com/ohdearquant/khive/blob/main/docs/adr/ADR-014-curation-operations.md) (curation operations, for `prune`/`vacuum`).

## License

Apache-2.0.
