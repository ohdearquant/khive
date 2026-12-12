# Memory Lifecycle Verbs

The memory lifecycle begins with `memory.remember`, continues through recall feedback, and ends with curation by prune and vacuum. This reference describes validation, namespace routing, mutation side effects, and failure behavior.

## `memory.remember`

`memory.remember` requires content and accepts memory type, salience, decay factor, source, tags, embedding model, and namespace. The only valid memory types are `episodic` and `semantic`; the stored `memory_type` property is always present.

Defaults differ by type:

| Type     | Salience | Decay factor | Default namespace        |
| -------- | -------: | -----------: | ------------------------ |
| episodic |    `0.3` |       `0.02` | caller/actor namespace   |
| semantic |    `0.5` |      `0.005` | caller/actor namespace   |

Both types write to the caller's actor namespace by default. An explicit namespace overrides that, and `local` may be named explicitly. A caller with no actor (anonymous) writes to its own namespace, `local`, and every memory it writes, with or without an explicit namespace, is flagged with `attribution: "unresolved"` in its properties and in the response; attributed writes carry no `attribution` key. Salience must be finite and inside `[0, 1]`. Decay factor must be finite and non-negative; there is no arbitrary upper clamp. Explicit caller values always replace defaults.

The handler creates a `kind = "memory"` note and stores tags in properties. When `source_id` is supplied, it resolves the record and creates an `annotates` edge from the new memory to that source. Invalid source references fail the operation instead of creating a dangling edge.

After persistence, every affected embedding model's generation is bumped before a background warm is requested. The order ensures a rebuild cannot install as current against the pre-write floor. Since issue #791, remember does not clear the existing graph or snapshot; stale serving and atomic replacement are described in `crates/khive-pack-memory/docs/api/ann-lifecycle.md`.

When an embedding is written, recall can include the new vector immediately through its fresh-tail exact scan; a process able to build indexes can update the index in the background. Immediate vector visibility is not guaranteed: the scan may be disabled or unavailable, and when no serving index is available it covers only a bounded recent tail. Search ranking and result limits still determine whether a visible candidate is returned.

## `memory.feedback`

Feedback validates its signal before routing. Accepted legacy signals are `useful`, `not_useful`, and `wrong`; semantic signals include explicit/implicit positive and negative plus correction.

`target_id` is a full UUID because feedback must identify one exact recalled record; short-prefix resolution can miss or be ambiguous and is rejected with that consequence. Accepted complete spellings are normalized once, forwarded to the brain tier canonically, and acknowledged as a lowercase dashed `target_id` that can be submitted again unchanged.

Serving profile resolution has three tiers:

1. explicit configured profile;
2. actor-plus-namespace binding for consumer `recall`;
3. the memory pack's global in-process prior state.

Tier one wins over tier two. Namespace is included when dispatching to the brain pack so the registry mints the correct token. When a profile is resolved, feedback routes through `brain.feedback`; otherwise the global state updates directly. Invalid signals are rejected before either route and never poison posterior state.

## Posterior update functions

`on_recall_hit` increments total events and relevance success. Latency at or below 50,000 microseconds is a temporal success; slower hits are temporal failures. Per-entity posteriors are not changed: a recall hit is exposure, not a judgment, so only feedback that judges a result updates an entity posterior.

`on_recall_miss` increments total events and records relevance and temporal failures without creating an entity posterior.

`on_explicit_feedback` applies semantic event weights when recognized, falling back to legacy signal decoding. Positive signals update salience and entity success; negative signals update failures. Correction also penalizes global relevance with its weighted strength. Unknown strings are a no-op in this low-level helper, while the public verb validates them before calling it.

The 50 ms threshold reflects normal local SQLite FTS5 latency of roughly 1–20 ms, leaves contention headroom, and stays below the 250 ms rerank budget.

## `memory.prune`

Prune selects live memory notes in the requested namespace. `min_salience` compares raw stored salience; `min_effective_salience` compares salience after applying the active recall configuration's decay model to the note's age and decay factor. Each salience filter selects values strictly below its threshold. A note is selected when either salience filter matches or its expiry is at or before `before`. `before` defaults to the current Unix microsecond timestamp; zero disables the expiry predicate. `dry_run` returns the count without mutation.

Selected notes are soft-deleted through `KhiveRuntime::delete_note`. After the row change, the runtime attempts FTS5 cleanup, vector cleanup for every registered embedding model, and deletion-event append, then fires installed note-mutation hooks. Index or event failures surface as non-retryable post-commit errors; the note may already be soft-deleted. After the deletion loop succeeds with at least one deletion, prune also bumps ANN generations and requests background maintenance for registered models. A candidate disappearing after selection is tolerated as ordinary concurrent mutation.

## `memory.vacuum`

Vacuum reclaims database pages after soft deletion. It accepts only an omitted or empty parameter object; any unknown field is rejected with an invalid-input error.

SQLite `VACUUM` must run outside an open transaction. The handler selects `TopLevelMaintenance::Vacuum` through the writer's typed top-level maintenance path (`execute_script_top_level`), which skips the usual transaction wrapper while still serializing on the single writer. Failures are returned as runtime storage errors; success reports completion without claiming how many bytes SQLite reclaimed.
