# Recall Pipeline

`memory.recall` combines FTS5 and model-specific vector retrieval, fuses and hydrates candidates, applies memory scoring, and returns namespace-safe results. This reference follows the request from handler entry through response assembly.

## Request parsing and namespace scope

`RecallParams` rejects unknown fields. The required `query` is accompanied by optional limits, memory type, score and salience floors, configuration, fusion strategy, embedding model, score breakdowns, tags, entity names, full-content selection, serving profile, exact namespace override, and row `fields`. The field list is validated immediately after deserialization, before retrieval.

`created_after` and `created_before` bound results to a half-open creation-time window (`created_at >= after`, `created_at < before`), the `brain.event_counts` since/until convention. Each bound must be a full RFC 3339 timestamp with offset; date-only and offset-less forms are rejected rather than anchored, and a window where `created_after` is not earlier than `created_before` is rejected as empty.

An absent namespace uses the dispatch token's visible namespace set and remains byte-identical to the legacy path. An explicit namespace is parsed with `Namespace::parse` and restricts FTS, vector loading, ANN post-filtering, and over-fetch to that exact namespace. Dispatch normally pre-applies this escape to the token; handler-side parsing is defense in depth for direct callers. Invalid namespaces are per-operation errors and are never coerced.

Tag matching reads `properties.tags`; `any` is OR and `all` is AND. A missing or non-array tag property does not match.

## End-to-end deadline

`MemoryPack::handle_recall_with_deadline` wraps the entire pipeline: profile resolution, FTS and vector gathering, ANN widening, hydration, fusion, scoring, MMR, and supersedes suppression. The default is 30 seconds through `KHIVE_MEMORY_RECALL_DEADLINE_MS`.

`params.config.recall_deadline_ms` overrides the process value. A present override must be a positive integer; zero, negative, and malformed request values return `InvalidInput`. An absent or null value falls through. Invalid operator environment values instead log a warning and fall back to 30 seconds so one bad deployment variable cannot break every recall.

This deadline differs from `ann_ready_timeout_ms`: the former returns a typed `DeadlineExceeded` for the whole operation, while the latter degrades one vector leg to FTS-only. Timing out the outer future bounds the caller's wait but does not claim to cancel storage work already owned by the runtime.

## Query validation and routing

Noise-only queries are rejected before expensive embedding work. `is_meaningful_recall_query` requires alphabetic or CJK content, rejects empty/symbol-only input, rejects a lone non-CJK meaningful character, and filters repeated-character gibberish. The deprecated `is_meaningful_query` function delegates to this unchanged recall policy for one release; it is distinct from the text crate's `is_meaningful_text_query` policy.

`contains_cjk` (more than 15% CJK characters) sets the FTS CJK bypass, which skips document-frequency term selection in FTS gather mode and sends the first `term_k` query terms, in query order, to the ranked FTS search. The flag is read only when FTS gather is enabled, which it is not by default, and it never removes the FTS leg. The dense/vector leg has no separate query-language routing: it always searches every configured embedding engine (issue #1115), whether or not the query contains CJK. The query's script matters at fusion; see "Script-aware model weighting" below.

`embed_query_model` checks the pack-local LRU by `(model, query)` and awaits query embedding on a miss. Dropping the request cancels a built-in model's query embedding only while its job is still queued for the embedding worker; once the worker has started it, inference runs to completion and its result is discarded. A pack-registered provider's embedding runs inline and is dropped with the request. Shared cold model initialization and its initialization event continue independently. It uses the runtime's query-side instruction prefix, which preserves the trained retrieval space for instruction-tuned models such as multilingual-e5. Cache hits clone the stored vector result.

## FTS candidate collection

`recall_text_terms` returns sanitized query terms with a fanout cap of ten. `collect_recall_text_hits` delegates detailed term selection and gather mode to the helpers described in `crates/khive-pack-memory/docs/api/text-retrieval.md`.

All query terms pass through the storage FTS5 sanitizer. This is a correctness boundary, not cosmetic escaping: reserved operators, punctuation, `NOT`, `OR`, `@`, and quote fragments must not reach FTS5 as raw syntax. If sanitization leaves no usable term, the text leg contributes no candidates instead of issuing invalid SQL.

FTS uses the unified `fts_notes` table and filters `kind = "memory"` plus visible namespaces in the same search request. A diagnostic path may request a bounded snippet; normal recall can omit snippet generation to avoid paying for content that will be hydrated later.

## Vector candidate collection

Every selected model is embedded concurrently. The vector leg prefers the global ANN graph and uses sqlite-vec as an exact fallback when ANN cannot serve.

Per-model vector collection also runs concurrently. Each model independently checks its durable epoch, searches a warm cache, may wait for detached readiness work, and may fall back to an exact scan. Running these independent I/O paths concurrently avoids paying their latency serially, using the same single-model versus multiple-model dispatch pattern as query embedding. A retrieval failure degrades the affected model rather than aborting recall across every engine (ADR-031 engine-failure isolation).

On a current warm graph, search begins with an over-fetch window. ANN results cover all namespaces, so IDs are hydrated and post-filtered to the token's visible set before returning. The initial window is `max(candidate_limit * 4, candidate_limit + 32)` and is capped by corpus size.

When too few visible candidates survive, the loop doubles the fetch window per retry for a configured number of rounds, bounded by corpus exhaustion rather than a candidate cap. Widening only runs when the installed graph contains namespaces outside the caller's visible set; otherwise a larger search cannot recover namespace-filtered candidates. The loop also stops at corpus exhaustion. `ann_overfetch_max_rounds = 1` disables widening.

A writable cold or stale miss registers a tracked detached Warm attempt through `submit_recall_miss`. Its `ann_ready_timeout_ms` receiver budget (default 8 seconds) includes queued admission. Expiry drops only the receiver: the attempt still owns admission and supervisor joining and can finish for later requests. Expiry, a lost result sender, or received `Cancelled`, `Refused` or `FinalizationTimedOut` selects the existing degraded FTS/bounded fresh-tail path and sets `ann_degraded`; each received not-ready variant emits one WARN with its distinct reason. A completed attempt error retains the existing typed error path.

When no installed graph is available on a path without a degradation reason, the existing sqlite-vec exact query uses namespace predicates in SQL. Readiness expiry, sender loss and received not-ready outcomes instead use the degraded path above and avoid that O(corpus) fallback. ANN post-filtering is repeated after hydration as defense in depth.

## Executed raw collection plan

Candidate collection uses the shared query interpreter's raw `Collect` boundary.
The keyword slot is declared before its work starts. Model discovery remains in
the concurrent vector branch; that branch declares its model slots before
embedding or model retrieval starts. The returned tree orders the keyword slot
first, then models in their existing registry/request order. Its `Keyword` text
and `Vector` embeddings are the actual interpreted provider inputs. A disabled
keyword arm or withheld model embedding contributes `Empty`; a completed model
that degraded to zero hits still contributes `Vector` and its original evidence.

The tree is not a standalone authorization or model-routing document. Namespace
tokens, visible namespaces, physical model/engine bindings, session proofs,
lexical mode, snippet policy, and ANN readiness/widening policy remain explicit
adapter inputs. Ordinary vector nodes retain the logical candidate limit;
provider-internal ANN overfetch and fresh-tail merging can return more raw rows.
Raw collection preserves those rows and records the actual returned count. A
session exact-read node carries its actual wider `max(k * 4, k + 32)` bound.
Neither path truncates or deduplicates a provider stream at `Collect`.

The memory scheduler retains its zero-, one-, two-, and more-than-two-model
branches. One model runs inline; two model searches both settle before their
results are checked in model order; larger groups spawn all jobs and await them
in that same order. Request-stop and task-panic sibling cleanup retain their
existing behavior. The interpreter neither discovers models earlier nor replaces
these branches with its generic scheduler.

`memory.recall_candidates` adds this executed `plan` beside its existing raw
arrays. Existing hydration and namespace filters still govern those diagnostic
arrays, retaining each surviving hit's score, rank, title, and snippet. This
diagnostic continues to use no session fence. Ordinary serving uses the same
collector and discards only the plan; fusion, hydration, scoring, projection,
and telemetry remain downstream. The raw plan contains no invented `Fuse` or
`Rerank` step.

## Fusion

Retrieval sources are labeled `text`, `vector`, or `both`. How per-model vector lists reach fusion depends on the configured strategy:

- `rrf` and `union` keep each embedding model's vector hits as a separate source, in `vector_hits_per_model` order, followed by the text source. A note ranking in more than one model's results gets one rank contribution per model instead of being collapsed to its best raw score.
- `weighted` first unions all per-model vector hits into one combined vector source by UUID (retaining the best score per duplicate), then fuses `[combined_vector, text]` under the configured vector/keyword weights.
- `vector_only` and `keyword_only` union per-model vector hits the same way as `weighted` and route only the relevant arm; the unused arm is passed as an explicit empty source so the two-arm `[vector, keyword]` positions stay stable rather than being rebound.

A strategy that discards an arm never runs it. `keyword_only` does not embed the query and does not enter ANN, the fresh-tail leg, or sqlite-vec, so it never degrades; `vector_only` does not run FTS. Under a session fence (`consistency` or a `visibility_token`), a `keyword_only` recall still waits for the fence's ANN watermark before it searches. The handler-level widening loop re-runs only the kept arm and judges corpus exhaustion on that arm alone, so a `keyword_only` query whose text arm comes back short stops after one round however many vector rows the corpus holds. `rrf`, `weighted`, and `union` run both arms as before. The diagnostic subhandlers always run both arms.

Supported strategies are:

| Request value  | Behavior                                                            |
| -------------- | ------------------------------------------------------------------- |
| `rrf`          | Reciprocal-rank fusion with the configured `k`, or `60` if none.    |
| `weighted`     | Weighted text/vector fusion; configured pack weights govern values. |
| `union`        | Union candidate sets.                                               |
| `vector_only`  | Ignore text candidates.                                             |
| `keyword_only` | Ignore vector candidates.                                           |

Unknown strategy names return `InvalidInput`. Candidate count defaults to `max(limit * candidate_multiplier, 40)` unless `candidate_limit` is explicit.

### Script-aware model weighting

A query is CJK-dominant when its CJK characters (`is_cjk_char`) outnumber its other letters. Digits, whitespace, and punctuation count for neither side, and a tie is not dominant, so `世界 hi` is not dominant while `世界你好 hi` is.

For a CJK-dominant query, recall fuses no candidates from an English-only embedding model (`ENGLISH_ONLY_EMBEDDING_MODELS` in `config.rs`, currently `all-minilm-l6-v2`). The model is searched as usual, but its list enters fusion empty, so its weight is zero under `rrf`, `weighted`, `union`, `vector_only`, and weighted-RRF configurations. The empty list keeps its source slot, so the per-source weights of a weighted strategy stay aligned. An English WordPiece vocabulary maps most CJK characters to the unknown token and scores unrelated CJK texts as near-duplicates, so its candidates otherwise outrank correct hits from a model that can read the query.

Three conditions keep the list:

- No other embedding model contributed a candidate. A store whose only model is English-only keeps its vector leg.
- The request names `embedding_model`. An explicit model choice is never overridden.
- The query is not CJK-dominant. English and mixed queries fuse exactly as before.

The rule changes fusion only. A result's reported raw `score` still takes the best similarity over every model searched, and the per-model candidate diagnostics still list each model's own hits.

## Serving-profile projection

Profile resolution happens before candidate scoring. An explicit `profile_id` wins; otherwise recall resolves an actor-plus-namespace binding for consumer kind `recall`. An explicit unknown ID is an error. An absent or malformed optional profile snapshot degrades to configured defaults rather than failing recall.

Every canonical result before row projection carries `serve_attribution`: `profile` with `served_by_profile_id` when a readable profile actually served it, `unattributed` when a selected profile record could not be read, or `unspecified` when no profile resolved. The latter two omit the profile id; only `unspecified` permits later binding/default fallback. A served profile scores with the configured default weights. The resolved `BalancedRecallState` supplies the per-entity posterior term; the shared-pool factor comes from the profile record's `local_factor`. The weights the profile's posterior means project to are computed only for the `profile_component` breakdown field and never enter `rank_score`. The configured pack state is not mutated by serving another profile.

When a profile with a `local_factor` serves the request, each candidate whose namespace is `local` has its rank score multiplied by that factor at the point where the entity term is applied, before the first `min_score` admission; every other candidate is multiplied by 1. The returned `score` is taken before the factor. The duplicate-prefix penalty, supersedes suppression, the second `min_score` admission, the sort, the `limit` and the character budget then run on the adjusted rank scores.

Per-entity posterior lookup is bounded to a 10,000-entry reconstructed LRU. The entity term is neutral for candidates without a learned posterior and is clamped to a ±15% multiplier; details are in `crates/khive-pack-memory/docs/api/scoring.md`.

## Entity-anchored candidates

When callers supply `entity_names`, those explicit values drive the entity match adjustment. Otherwise recall derives lookup candidates from the query, performs one case-insensitive batched entity-name lookup, and retains only strings naming real KG entities. This gives lowercase and unsegmented CJK queries a precision-preserving entity path without turning ordinary lexical overlap into a second relevance score.

Entity-anchored notes are loaded in one batch and merged with retrieval candidates. Candidate extraction and quota rules are documented in `crates/khive-pack-memory/docs/api/scoring.md`.

## Hydration, scoring, and response

Candidate UUIDs are hydrated in batches. Deleted notes, non-memory notes, disallowed namespaces, memory-type mismatches, tag mismatches, creation instants outside the requested `created_after`/`created_before` window, and values below raw-salience or final-score floors are removed. The handler-level re-gather loop counts only window-eligible candidates when deciding whether to widen, so strong out-of-window rows cannot satisfy the stop condition and starve eligible rows deeper in the corpus.

Recall resolves legacy missing properties at read time: memory type defaults to episodic, and salience and decay factor use the same type-specific defaults as `memory.remember`. Age never goes below zero. Fusion relevance, decayed salience, independent temporal recency, the per-entity posterior term and the serving profile's shared-pool factor feed the final score.

Results sort deterministically by descending score with stable tie behavior. Optional score breakdowns expose component contributions and profile effects. `full_content = false` truncates returned content to 200 characters; ranking always uses full stored content.

Superseded candidates are suppressed by inbound `supersedes` graph edges, with the archive-compatible property shortcut as a secondary route. The inbound-edge lookup walks stable storage pages to exhaustion, so multiple superseders of one candidate cannot hide an edge targeting another candidate. MMR reduces near-duplicate prefixes, and the token budget bounds aggregate response text. Both token-budget factors must be positive and their effective character-budget product must be representable; invalid configurations fail before retrieval. Default responses are arrays; when the budget removes candidates, surviving results carry `truncated: true`. When the budget removes every ranked candidate, the default response becomes `{ "results": [], "truncated": true, "limit_truncated": bool }` so the cutoff stays distinguishable from a genuine no-match, which remains an unadorned empty array.

Successful object responses also carry `limit_truncated`, which indicates whether the effective result count
(`top_k` when supplied, otherwise `limit`, capped at 200) cut the eligible ranked set examined. The count cut
precedes the response budget and both signals can be true. False reports that the bounded ranking found no
additional eligible ID. Pass `include_result_status=true` to receive `{results, limit_truncated}` for calls that
would otherwise return a bare list.

`exclude_ids` accepts up to 100 canonical UUIDs before deduplication. Recall filters both text and vector hits
before fusion, then widens a saturated candidate window within the configured round and candidate limits.
If exclusions exhaust those limits, the page can be short or empty. In a response with result status,
`limit_truncated` is false when all eligible ranked hits examined fit on the page.

## Row projection and presentation

`fields` selects top-level values from each returned memory. Omitted or null
means no projection. A supplied list must be a nonempty array of exact,
case-sensitive names from this closed list:

```text
id, full_id, name, score, rank_score, raw_score, matched_queries, content,
salience, decay_factor, memory_type, created_at, namespace, tags, properties,
hidden_incoming_edges, source_id, breakdown, served_by_profile_id,
serve_attribution, degraded, degraded_reason, truncated
```

Unknown names, non-string entries, wildcards and dotted paths are refused
before retrieval. Duplicate names produce one output key. There are no
property aliases: selecting `properties` returns its complete object, while a
requested optional value absent from the canonical row becomes null, except
for the actual-status diagnostics below. Selecting `source_id` or `breakdown`
does not enable their computation; use `include_source_id` or
`include_breakdown` as appropriate. `full_content` and timing options retain
their existing meanings.

Projection runs after selection, serving-evidence ID capture and hit/miss
bookkeeping. It does not change retrieval, scoring, order, visibility,
content budgets or existing write effects. It changes the canonical row, so
`fields=["content"]` also removes identifier paths from `$prev`. Ordinary
display compaction happens later and does not remove fields from canonical
chain values.

With no projection, Agent JSON displays `id`, `full_id`, `content`, `name` and
`score`, plus actual serving-status markers and requested optional `source_id`
or `breakdown` evidence. An unnamed memory has `name: null`. The complete
`full_id` remains usable by strict `memory.feedback`. Human JSON and
`presentation=verbose` retain full canonical rows, including scoring internals
and attribution; Verbose does not itself enable optional breakdown, source
lookup or full-content computation.

Explicit `fields` bypasses automatic metadata and redundancy reductions in
all presentation modes and formats. Requested UUIDs, timestamps, numeric
precision, nulls and empty values remain available. The requested format
still controls rendering; without explicit fields, `auto` and `table` retain
their ordinary view reductions, including omission of `full_id` unless Verbose.

### Actual recall diagnostics

A hit's actual `degraded`, `degraded_reason` and `truncated` values survive
both explicit projection and the compact Agent default, even when unselected.
For example, a nonempty degraded `fields=["content"]` hit retains its content,
`degraded: "ann_unavailable"` and the failure-site `degraded_reason`; a
budget-capped hit retains `truncated: true`. A healthy complete hit returns
content alone. Absent diagnostic markers remain absent, even when named in
`fields`; no false or null status is manufactured.

A recall is also degraded when every query term is shorter than three
characters and the text store's short-term scan stopped at its row bound
(`fts_gather.short_term_scan_rows`) with older rows unread, so an older match
may be missing. Each returned row then carries `degraded:
"short_term_scan_bound"` and a `degraded_reason` that starts with
`short_term_scan_bound`; an empty response is `{results: [], degraded: true,
degraded_reason}`. When a vector leg degraded in the same recall, rows keep
`ann_unavailable` and the ANN reason. The `recall_executed` event records
either as `degraded: true` with its reason.

These exceptions apply only to recall's three actual row diagnostics. Outer
fields such as `budget_capped`, `truncated_for_budget`, degradation evidence,
candidate diagnostics and `timings` remain unchanged when present. Projection
adds no wrapper: nonempty root arrays, existing result envelopes and empty
response branches keep their existing shapes.

## Slow-request stage telemetry

Every completed recall taking at least ten seconds emits the unconditional
`memory.recall exceeded slow-request threshold` warning. Alongside total and
result-shape metadata it always names `embed_ms`, `fts_ms`, `ann_ms`,
`fresh_tail_ms`, and `hydrate_ms`, each paired with a boolean `*_attempted`;
no profiling environment flag is required. A false flag means the stage was not
entered, and its milliseconds field remains zero for compatibility. A true flag
with zero milliseconds means the stage ran in under one millisecond (including
an immediate return); it does not imply that the stage found candidates or
succeeded without degradation. No-model recall skips embedding and ANN; the exact
sqlite-vec route is included in ANN time and skips fresh-tail. If any concurrent
model or sequential widening round enters a stage, its attempted flag is true.
The fields are wall-time attribution, not an additive critical path: FTS and
the vector arm run concurrently, and concurrent embedding models contribute
the maximum ANN and fresh-tail duration. Sequential handler-level widening
rounds and their hydration passes are accumulated. The opt-in
`KHIVE_RECALL_PROFILE` stream remains available for higher-volume local
profiling and is not required for this production warning.

The ten-second threshold follows the `knowledge.compose` precedent (#887 / PR #915). The selection rationale placed it above the expected subsecond common recall path and inside the default thirty-second recall deadline, so slow but completing requests would become visible in the daemon log before a deadline or client timeout.

## Per-call stage timings

`include_timings = true` returns the same stage attribution for one call, in
microseconds, without any environment variable. The response gains a `timings`
object. An array response becomes `{results, timings, limit_truncated}`. An
object response (truncated, degraded, or verbose multi-model) keeps its fields,
including `limit_truncated`, and gains `timings`. The object carries `total_us` (handler time up to the response),
`embed_us`, `fts_us`, `ann_us`, `fresh_tail_us`, and `hydrate_us` accumulated
over all rounds with the same concurrency rules as the slow-request warning,
`retrieval_rounds`, and `rounds[]`. Each round reports its `candidate_limit`,
`text_hits`, `vector_hits` (summed over models, as gathered before hydration),
`hydrated` (visible memory rows after hydration), `eligible` (rows the strategy
and creation window can keep, the widening stop count), and its own stage
times. A stage that did not run is `null`, never zero. Under a session fence
the round reports the attempt that produced the candidates.

## Subhandlers

The dotted subhandlers expose individual pipeline stages for composition and diagnostics:

- `memory.recall_embed`: embedding model and dimensions, with vectors omitted unless requested.
- `memory.recall_candidates`: raw source candidates.
- `memory.recall_fuse`: fused candidates before final scoring.
- `memory.recall_rerank`: configured feature reranking.
- `memory.recall_score`: score and component breakdown for one candidate.

They are `Visibility::Subhandler`, so they do not appear in the public verb catalog.
