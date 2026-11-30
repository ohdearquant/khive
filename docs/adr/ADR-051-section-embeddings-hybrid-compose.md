# ADR-051: Section-level embeddings and hybrid compose scoring

## Status

Accepted (2026-06-07). **Fully implemented** (2026-06-08) — Phases 1 and 2 shipped.

## Context

The knowledge corpus stores atoms (`knowledge_atoms`) and their parsed sections
(`knowledge_sections`). Today only **atoms** are embedded: `knowledge.index`
writes one vector per atom into the default embedder's vector store, and search
ranks atoms by TF-IDF with an atom-level embedding rerank.

`knowledge_sections` has carried an unused `embedding BLOB` column since its
introduction. An earlier engine (`engine_v1`) had a real section-level vector
path — `EmbeddedEngine::search_sections` (per-section cosine with fusion-strategy
dispatch) consumed by compose for token-budget section selection. That path was
**not ported** to the current pack: the column is never populated and never read, and
compose scores sections by static weights only (`section_type + edge + quality`).
The `retrieval` objective weight that was meant to carry section similarity is
defined but unapplied. This is a regression, not merely an un-run backfill.

An earlier implementation spec defines the intended design — breadcrumb-enriched
section embedding text, hash-incremental backfill, and a hybrid compose score —
tracked for the read side in issue #6.

## Decision

Restore section-level embeddings and hybrid compose, adapted to the current schema.

### Amendment 1 (2026-08-01): searchable-model-only atom indexing

Knowledge atom vectors are also single-model. `knowledge.index` embeds and writes only the
default model because `knowledge.search`, ANN warming, fresh-tail fusion, and compose all embed
and probe only that model. Writing secondary-model atom vectors without a model selector or fused
knowledge retrieval pays embedding and storage cost for rows no knowledge read path can consume.
Multi-model atom indexing must therefore land together with a model-aware or fused knowledge read
path; configuring additional models continues to fan out entity, note, and memory retrieval work.
This records the default-only disposition selected in issue #1513.

### Storage — reuse the existing column, single-model

The spec proposed a **separate** `section_embeddings` table (its engine_v1 target
lacked a per-section table and wanted multi-model rows). The current schema already
makes that choice differently: `knowledge_sections` **is** the per-section table,
with a built-in `embedding BLOB` column, `content_hash`, `sort_order` (the section
index), `heading`, `section_type`, and `tokens`. We therefore populate the
**existing `knowledge_sections.embedding` column** rather than add a redundant
table.

Section embeddings are **single-model** (the default embedder), consistent with
knowledge search, which retrieves via the default embedder's ANN. (Entity/note
vectors fan out across all registered engines; knowledge does not — see
[ADR-021] and the reindex contract.) The blob is little-endian `f32`,
**unit-normalised** so dot product equals cosine.

### Write — section embedding pass in `kkernel reindex`

Section embedding is folded into `kkernel reindex` alongside atoms:

- default: embed entities + notes + knowledge **atoms + sections**
- `--no-sections`: embed atoms but not sections
- `--sections-only`: embed only sections (skip graph + atoms)
- `--no-knowledge` / `--knowledge-only`: gate the whole knowledge pass (existing)

Embed text is **breadcrumb-enriched** so a section carries its context:
`atom_name \n heading \n\n content`, truncated to the model budget while
preserving the breadcrumb prefix. (The spec's `domain_title` breadcrumb is
omitted in v1 — domain membership is an edge lookup the pass does not yet join;
it can be added when section retrieval is wired to domain scoping.)

Re-embed is keyed on `content_hash`: with `--keep-existing`, sections whose
`embedding` is already present are skipped; otherwise all in-scope sections are
re-embedded. Hash-incremental **dirty tracking** (the spec's `atom_section_state`)
is an optimisation deferred to a follow-up; a full re-embed is correct, just less
incremental.

### Read — hybrid compose scoring (implemented)

Compose scores each candidate section with the hybrid formula:

```
0.55 · cosine(query, section)
0.20 · bm25(query, heading + content)
0.10 · cosine(query, atom)
0.10 · domain_score
0.05 · type_prior
```

- Section and atom cosines use the default embedder; the query is embedded once.
- BM25 is normalised over the compose candidate set (Okapi k1=1.5, b=0.75).
- `type_prior` uses brain-core `SectionPosteriorState::deterministic_weights()`
  (softmax over posterior means). The brain primitives were extracted to
  `khive-brain-core` (issue #5 / PR #17) to avoid pack-to-pack dependency.
- `domain_score` is binary membership (1.0 if atom belongs to the requested
  domain, 0.0 otherwise). Engine_v1 used `CONSISTS` edge weights; upgrading
  to weighted membership is a follow-up.
- **Partial coverage:** sections without stored embeddings score with
  `section_cosine=0.0`; BM25, atom cosine, domain, and type signals remain
  active. Compose works with zero, partial, or full section embeddings.
- Section vectors are **lazily batch-loaded for the shortlisted atoms**; no
  section ANN index until the query-time access pattern is proven (spec Q4).

### Token budget

Compose accepts a `max_tokens` parameter (default 8000, range 500–100,000).
Sections are greedily packed by descending score until the character budget
is exhausted (~4 chars/token). The budget applies to both section-mode and
atom-only fallback. This prevents unbounded output (observed 191K–673K chars
in production without budget).

### Auto-compose

When `domain_ids` and `atom_ids` are both absent, compose runs
`knowledge.suggest` internally to select the top N domains (controlled by
`auto_limit`, default 5). The internal suggest call uses the same query;
failures are caught gracefully and return an empty briefing with a
`suggest_error` diagnostic. The 10-word query minimum applies only in
auto-compose mode — explicit IDs accept any non-empty query.

### Query length gates

Empirical evaluation (8-domain sweep, 2026-06-08) showed:

- **Suggest**: short queries (1-3 words) cause disambiguation. Minimum 5 words.
- **Compose** (auto): longer queries (10+ words) produce better section ranking.
  Score spread widens from 0.29 (1-word) to 0.50 (30-word).

These are enforced at the handler boundary with descriptive error messages.

### Embed text enrichment

`atom_embed_text` includes tags: `"{name}\n\n{content}\n\nTags: tag1, tag2"`.
This gives the embedder richer semantic signal, particularly for domain mirror
atoms whose content is a short description.

### Domain mirror atoms

Domains stored in `knowledge_domains` are mirrored into `knowledge_atoms` with
a `type:domain` tag by the `upsert_domains` dual-write. A V3 migration
backfills existing domains (`INSERT OR IGNORE` — skips slug collisions with
real atoms). Suggest finds domains via the normal FTS + ANN + embedding rerank
pipeline with no code changes.

### Short ID prefix resolution

`load_domain_by_id_or_slug` and `load_atom_by_id_or_slug` resolve 8+ character
hex prefixes via `LIKE`. Ambiguous prefixes (>1 match) return an error rather
than silently selecting one.

### FTS trigger optimisation (V2 migration)

The `fts_sections_au` trigger is narrowed to `AFTER UPDATE OF heading, content,
section_type, namespace, atom_id`. Embedding-only UPDATEs during section reindex
no longer churn the FTS5 index (was the root cause of WAL bloat and FTS
corruption at scale).

V2 changed future trigger behavior but did not repair an index that had already
diverged, nor the external-content pitfall where rows predate their triggers.
V26 closes that historical repair gap by rebuilding `fts_sections` during
migration and through the `kkernel reindex --rebuild-fts` operator path, which
also runs the rank-1 FTS5 integrity check.

### ANN warm-start

ANN warm-start is owned by the **daemon** process (`kkernel mcp --daemon`), not by
the stdio server. After the daemon socket is bound, `warm_all()` runs in a
background task, loading persisted Vamana snapshots into memory. The stdio MCP
server forwards requests to the warm daemon via Unix socket (`forward_or_spawn`);
it does not call `warm_all()` itself. This was changed in PR #20 (commit 9d9ec12):
blocking stdio startup on `warm_all` delayed MCP connection without benefit.

The net effect: steady-state traffic uses warmed Vamana indexes and benefits
from full ANN recall. A first suggest/search call that races the background
warm task may return results from lexical/atom signals only (BM25/FTS), without
Vamana fusion, until `warm_all()` completes. The zero-result cold-start bug is
resolved for steady-state traffic; there is no hard guarantee that the very
first request will see ANN results.

### Cross-encoder rerank (deferred, optional)

The spec's Phase 3 cross-encoder rerank (`ms-marco-MiniLM-L6-v2`, top-20, off the
critical path) is **out of scope** for this ADR and gated behind a future
feature flag.

## Consequences

- `knowledge_sections.embedding` is now load-bearing. Section coverage is visible
  via compose output (sections with embeddings show `section_cosine > 0`; without,
  `section_cosine = 0.0`).
- Compose has a semantic signal (synonym/paraphrase recall) beyond keyword-only.
- V2 migration (FTS trigger narrowing) and V3 migration (domain mirror backfill)
  are additive — safe for existing databases.
- Reindex cost: sections outnumber atoms ~5× (358K vs 94K including domain mirrors),
  all embedded with the default model at ~30/s. The `--no-sections` flag bounds this.
- Knowledge stays single-model; section-level multi-model fusion is a separate ADR.
- Auto-compose enables single-call query→briefing without knowing domain IDs upfront.
- Token budget (`max_tokens`) prevents unbounded output in production.

## References

- PR #17 — brain-core extraction (ADR-017 compliance)
- PR #18 — hybrid section scoring in compose
- PR #19 — progress bars, domain backfill, auto-compose, token budget, review fixes
- [ADR-021](ADR-021-memory-pack.md), [ADR-048](ADR-048-knowledge-section-profiles.md)

## Amendment 1: Blend KG entities into the compose candidate pool

Status: proposed.

### Problem

`knowledge.compose` reaches lore atoms only. On sharply technical queries, the
measured, expert-curated content often lives as knowledge-graph `concept` and
`document` entities (algorithms, papers, ADRs) rather than as a lore atom —
those entities rank top under `kg.search(kind="entity")` for the same query but
were invisible to compose callers. For example, a query naming a specific
technical technique can return only generic, low-relevance atoms from compose,
while the concept and document entities describing that technique — including
matching ADRs — rank at the top via `kg.search`.

### Decision

`knowledge.compose` blends `concept` and `document` KG entities into the
candidate pool for AUTO and explicit-`domain_ids` calls. `atom_ids`-only calls
never blend — the caller pinned exact atoms and gets exactly those back.

**Candidate discovery** reuses `KhiveRuntime::hybrid_search` — the identical
FTS+ANN RRF-fused retrieval path `kg.search(kind="entity")` dispatches to
(`khive-pack-kg`'s `handle_search` calls the same method) — run once per
blended kind (`concept`, `document`) and deduplicated by entity id. This does
not stand up a parallel retrieval stack; only the final relevance score used
to rank and cap the blended set is recomputed (see Scoring below).

**Scoring / fusion rule.** `hybrid_search`'s RRF-fused score (`k=10`, roughly
0.01–0.09 in practice) is not on a comparable scale to compose's atom/section
scores (embedding-cosine-based, weighted-additive, roughly 0–1). Rather than
rank-fusing two incomparable scales, blended entity candidates are **reranked**
with the exact same signal `rerank_text_items` already applies to atom bodies:
cosine similarity between the query embedding and an embedding of
`name + description`, computed via one shared `embed_batch` call. Because both
pools are scored with the identical metric against the identical query
embedding, the resulting scores land on the same 0–1 scale as atom/section
scores by construction — no separate rank-fusion step is needed to make them
comparable. (`hybrid_search`'s own RRF score is used only for candidate
discovery/ranking within the entity pool before rerank, never surfaced.)

**Inclusion floor.** A blended entity is included only if its reranked score
is `>=` the minimum reranked score among the atoms that made the final compose
body. The floor is self-calibrating (derived from the current request's own
atom scores) rather than a fixed constant, so it tracks whatever relevance bar
the query's atom pool actually cleared instead of an arbitrary threshold that
would need separate tuning per corpus. Applied after rerank, before the
5-entity cap. **Zero-atom edge case (Decision):** if the final compose body
contains zero atoms (e.g. every atom/section was trimmed by `max_tokens`),
the floor is undefined, so the compose blends **no** entities at all — an
entity is never blended into a briefing that has no atoms to calibrate
against, even when `blend_kg` is true and matching entities exist.

**Failure handling (Decision).** KG entity discovery/hydration failures
(`hybrid_search` or entity hydration erroring) degrade to the atom-only
response instead of aborting the whole `knowledge.compose` call — the
already-finalized atom/section body is a valid, useful briefing on its own.
The failure is logged (`tracing::warn!`) and `entities` is simply omitted,
identically to the "nothing blended" case.

**Budget.** Blended entities consume the same `max_tokens` budget as the rest
of the briefing, but are trimmed _after_ the atom/section body is finalized,
against whatever budget is left over (`char_budget - body_used`). A tight
budget never evicts an atom or section to make room for an entity — entities
are purely additive, capped at 5 (`KG_BLEND_CAP`), and are the first (only)
thing dropped when the budget is tight.

**Rendering.** Blended entities render as a distinct `## Knowledge graph`
markdown section (not interleaved into the atom section list), and are listed
in a new `entities` array in the JSON response (`{id, kind, name, score}`) —
additive; `atoms`/`domains`/`sections` are unchanged. `entities` is omitted
entirely when nothing blends (no field, not an empty array), preserving
byte-identical output for callers unaffected by this change.

**Opt-out.** A `blend_kg` boolean param (default `true`) lets callers disable
blending outright; `blend_kg=false` reproduces pre-Amendment-1 behavior exactly.

### Consequences

- Compose briefings on technical queries surface KG-curated concepts/ADRs
  alongside lore atoms without a second manual `kg.search` call.
- One extra `hybrid_search` round-trip per blended kind (2 total) plus one
  `embed_batch` call per compose request when `blend_kg` is enabled and the
  query resolves at least one atom — bounded by the existing per-request
  `ComposeTiming` slow-request WARN.
- Entity search is namespace-scoped identically to `kg.search` (primary
  namespace only for the vector leg per `hybrid_search`'s documented
  cross-namespace deferral) — no new namespace-visibility surface.
- `atom_ids`-only compose is unaffected — an explicit, minimal-surface escape
  hatch for callers who already know exactly which atoms they want.

## Amendment 2 (2026-09-25): the compose budget covers the whole briefing

Status: Accepted (2026-09-25). It is intended to land together with #3349, which implements it. (Numbered 2
because this file carries two sections headed Amendment 1: the 2026-08-01 searchable-model atom
indexing decision and the KG entity blend.)

### Context

§"Token budget" says: "Sections are greedily packed by descending score until the character
budget is exhausted (~4 chars/token). The budget applies to both section-mode and atom-only
fallback. This prevents unbounded output". Amendment 1 (KG entity blend) §"Budget" trims blended
entities "against whatever budget is left over (`char_budget - body_used`)".

At this revision `knowledge.compose` (`crates/khive-pack-knowledge/src/knowledge/search.rs`):

- sets the budget to `max_tokens × CHARS_PER_TOKEN` with `CHARS_PER_TOKEN = 4`, and charges each
  section or atom `compose_item_char_cost`, the title bytes plus the body bytes plus 40
  (`crates/khive-pack-knowledge/src/knowledge/util.rs`). The briefing title, the `Query:` line,
  each atom's heading and `Source:` line in section mode, the explain-mode score lines and the
  `Domains:` footer are rendered outside that charge, and the finished markdown is never measured,
  so it can exceed `max_tokens × 4` bytes (#3232);
- packs sections with `retain`, which skips a section that does not fit, but packs whole atoms and
  blended entities (`trim_kg_entities_to_budget`) with `take_while`, which stops at the first
  candidate that does not fit, so one large top-ranked atom can leave an empty briefing with the
  budget unused (#3233);
- picks section mode or whole-atom mode once per request, so when any section is packed, atoms
  without sections are not rendered even when budget remains (#3234);
- reports every reranked candidate in `data.atoms` and `data.count`, including atoms the briefing
  does not contain (#3235). The response fields are specified in the ADR-047 amendment of the same
  date.

### Decision

1. **What `max_tokens` prices.** `max_tokens` (default 8000, clamped to 500..=100000) bounds the
   complete `data.markdown` at `max_tokens × 4` UTF-8 bytes. Every emitted byte is charged: the
   title and `Query:` line, each atom heading and `Source:` line (once per atom), each section
   heading, explain-mode score lines, bodies, the `Domains:` footer, and the `## Knowledge graph`
   heading and entity lines. The unit is bytes. Costs are computed from the same fragments the
   renderer emits.
2. **Title, query and footer.** The title, the `Query:` line and the domain footer are reserved
   before the body is packed. A query that does not fit is clipped in the `Query:` line on a UTF-8
   character boundary, and a footer that cannot fit beside the title is omitted. Neither is
   clipped in the structured response: `data.query` keeps the full query and `data.domains` lists
   every resolved domain.
3. **Skip, do not stop.** Sections, whole atoms and blended entities are each considered in rank
   order. A candidate whose rendered fragment does not fit the remaining budget is skipped, and
   later candidates are still considered.
4. **Sections and sectionless atoms in one briefing.** Sections are packed first, in descending
   section score, and an atom's heading and `Source:` line are charged with its first packed
   section. Then atoms with no section candidates are packed as whole-atom entries, in atom rerank
   order, into the remaining body budget. When any section is packed, an atom that has section
   candidates appears only through its packed sections. When no section fits, the whole-atom
   fallback considers every atom. Section blocks render first, grouped under their atoms in the
   existing per-atom order; whole-atom entries follow in rerank order; the domain footer ends the
   body.
5. **Blended entities (refines Amendment 1 §"Budget").** Entities are priced after the body
   against the bytes that remain under the bound, which is `max_tokens × 4` minus the rendered
   briefing so far. The `## Knowledge graph` heading is charged once, and the block is appended
   only when it fits. Entities still never displace an atom or a section, and the inclusion floor
   is still computed from the atoms rendered in the body.

### Alternatives considered

- **Keep pricing bodies plus a fixed per-item overhead and document the exclusions.** The excluded
  bytes grow with query length, packed-atom count and domain count, so `max_tokens` could not be
  used as an output bound.
- **Render, measure, and drop the lowest-ranked item until the markdown fits.** This reaches the
  same bound but renders repeatedly and needs its own drop order. Pricing the rendered fragments
  while packing gives the bound in one pass.
- **Interleave sections and whole atoms in one ranked list.** Sections are ranked by the hybrid
  formula above and atoms by the atom rerank score, so one merged order would compare unlike
  scores.
- **Keep one mode per request.** Relevant sectionless atoms stay out of briefings that have room
  for them (#3234).

### Consequences

- Every response satisfies `len(data.markdown) <= max_tokens × 4` bytes. For non-ASCII text a
  token of budget covers fewer characters than the earlier "~4 chars/token" wording suggested.
- Under a tight budget the `Query:` line can be clipped and the domain footer omitted from the
  markdown; the structured fields stay complete.
- Some briefings now carry more content (smaller candidates after an oversized one, sectionless
  atoms beside sections), and some carry less body, because headings and metadata are now charged.
- An atom whose sections all fail to fit is not offered as a whole atom while other sections are
  packed.
- Amendment 1's zero-atom rule is unchanged: when no atom is rendered, no entity is blended.

### Refs

- #3232, #3233, #3234, #3235; implemented by #3349.

## Amendment 3 (2026-10-08): knowledge retrieval under ordered peer engines

**Status**: proposed. This is the knowledge companion that ADR-031 Amendment 5 requires under
its Migration item 1; it binds when both are accepted, and dependent implementation merges only
after both. Numbered 3 because this file carries two sections headed Amendment 1 and one headed
Amendment 2.

### Context

Amendment 1 (2026-08-01) made knowledge single-model: `knowledge.index` embeds and writes only the
default model because `knowledge.search`, ANN warming, fresh-tail fusion and compose embed and
probe only that model. That remains the implementation at this revision: the search path embeds
the query once through the runtime's default query embedder
(`crates/khive-pack-knowledge/src/knowledge/search.rs`), there is no `strategy` parameter, and the
response carries no account of which engine answered.

ADR-031 Amendment 5 replaces the default/additional model split with an ordered list of peer
engines and a per-query retrieval strategy that is always resolved and always disclosed. It names
`knowledge.search` as a direct entry point of that contract, knowledge composition and suggestion
as composite entry points, and requires this record to carry the same activation and cutover
contract for knowledge writes. Everything below is scoped to knowledge atoms and sections; entity,
note and memory retrieval are governed by ADR-031 directly.

### Decision

1. **Request contract.** `knowledge.search` accepts an optional `strategy` object as defined by
   ADR-031 Amendment 5 Decision C. A supplied strategy is validated as written before any
   embedding or ANN work. An omitted strategy resolves to `[retrieval].default_strategy`. Every
   successful response, including an empty one, carries a `retrieval` field with the resolved
   two-stage strategy, its source (`request` or `config`), the requested, selected and used
   engines in canonical order, effective weights, per-engine candidate counts, per-arm status and
   reason, text participation, and degraded status. No knowledge read path resolves a default of
   its own.
2. **Composite entry points.** `knowledge.compose` and `knowledge.suggest` propagate a supplied
   strategy to the searches they run and otherwise resolve the configured default once, at their
   own entry, and disclose it in their envelope. Section aggregation, the hybrid compose formula,
   rerank and the budget of Amendment 2 remain knowledge-owned scoring applied after fusion to the
   per-engine evidence the executor returns; they are not folded into the fusion stage.
3. **Before activation.** The applicable engine set for knowledge is exactly the engines whose
   atom vectors are indexed. Until the activation switch below is on, that set is one engine: the
   first configured peer, which the legacy conversion of ADR-031 Amendment 5 maps from the former
   default model. Writes and reindex use that engine only. A supplied strategy that selects an
   engine outside the applicable set is refused with the engine named; it is never narrowed to the
   indexed engine silently. The envelope discloses the one-engine applicable set, so clients see
   the same response shape before and after activation.
4. **Activation is paired and single.** Multi-engine knowledge writes are enabled by one switch,
   and that switch is accepted only when every read-side requirement is ready together:
   model-aware reads (the query embedded once per selected engine with that engine's query role),
   ANN warming per engine index, fresh-tail handling per engine, exact rerank where it is used,
   and per-engine index identity for atom and section vectors. There is no per-surface activation;
   a write path that fans out while any read path is still single-engine is the dead-embedding
   state Amendment 1 refused. Section vectors are the one place this record's accepted Storage
   section conflicts with per-engine identity: it stores one vector per section in the single
   `knowledge_sections.embedding` column and calls section embeddings single-model. At activation
   that single-column section store is superseded by per-engine section vector storage, designed
   in the activation change and covered by the Knowledge/lifecycle verification matrix of ADR-031
   Amendment 5. Until then sections stay single-engine on the first configured peer, compose's
   section cosine runs on that engine only, and the envelope discloses it as the one-engine
   applicable set of item 3.
5. **Backfill and coverage.** Existing default-model vectors remain valid for that engine and are
   never deleted because a later write policy excludes their engine. Other engines are backfilled,
   and an engine is reported ready only on coverage evidence (indexed rows against live atoms and
   sections), never because its index exists. A search over an engine with partial coverage runs
   it as a degraded arm and says so in the envelope; it does not report a healthy complete corpus.
6. **Reindex.** The section embedding pass of `kkernel reindex` follows the knowledge write policy
   and the provider identity recorded for each vector. Weight, strategy and declaration-order
   changes alone do not invalidate stored vectors; only an added or changed embedding space or an
   uncovered corpus triggers re-embedding.

### Alternatives considered

- **Enable multi-engine writes first and add the read path later.** Rejected for the reason
  Amendment 1 gave: vectors no read path can consume are embedding and storage cost with no
  retrieval benefit.
- **Keep knowledge single-engine permanently.** Rejected: ADR-031 Amendment 5 requires the
  resolved strategy on every multi-engine retrieval path, and knowledge is the corpus where exact
  keyword and multilingual slices differ most between engines.
- **Activate per surface (search, warming, compose) with separate flags.** Rejected: the flags
  drift, and a reader on one engine beside a writer on several is the state item 4 forbids.
- **Treat the first configured peer as "the" knowledge engine without disclosure.** Rejected: a
  client cannot tell a one-engine answer from a fused one unless the envelope says which engines
  ran.

### Consequences

- `knowledge.search` responses grow a `retrieval` field before activation; clients that ignore
  unknown fields are unaffected. The former implicit default is now a disclosed configured
  default.
- Activation becomes a configuration and backfill event with coverage evidence, not a code
  release. Operators can read readiness per engine from the same evidence the envelope reports.
- Total embedding and index work for knowledge scales with the number of activated engines, under
  the admission bounds ADR-031 Amendment 5 Decision E sets.
- The verification items ADR-031 Amendment 5 lists under Knowledge/lifecycle apply to this record:
  pre-cutover writes single-engine; post-cutover read, write, backfill, restart, warming and
  fresh-tail paths see each ready engine; existing vectors remain queryable after configuration
  conversion.

### Refs

- ADR-031 Amendment 5 (Decisions C, E and F, Migration item 1); Amendment 1 of this record.
- #4657 (search envelope), #4658 (multi-engine knowledge indexing and activation), #4659
  (composite strategy propagation).

## Amendment 4 (2026-11-28): long atom passages

**Status**: Proposed.

[Issue #6805][6805] records that the default-model atom vector represents only the opening
when the rendered input exceeds the model window. Authored section embeddings help compose
score sections after it loads member atoms. They cannot admit a parent to the search shortlist.

### Decision

1. **Cover the whole source.** Keep the ordinary one-vector representation for atoms whose
   rendered input fits. For a long atom, partition the stored atom content into deterministic
   contiguous UTF-8 byte ranges covering `[0, content length)`. Every range starts and ends on a
   UTF-8 character boundary. Prefer a verified section or paragraph boundary when it fits near the
   end of a window. Split overlong sections and fill gaps with the same windowing rule. Sectionless
   atoms and sections without reliable source offsets are windowed over the atom content directly.
   Verify adjacent ranges meet and the last range reaches the end. Repeated passage text at different offsets represents distinct ranges.
2. **Fit the actual model input.** Render each passage with the atom name and, where the source
   boundary is reliable, its section heading. Account for the document role, breadcrumb,
   separators and special tokens with the default model's tokenizer, and respect the runtime byte
   bound. The window is the default model's token input limit. Each passage's source budget is
   that limit less its own rendered overhead, and the limit's value is part of the Decision 5
   fingerprint. Trim the breadcrumb deterministically if it would prevent forward progress.
   A passage is complete only if its full source range reaches the embedder. If fit cannot be established or
   the embedder reports truncation, split and retry the affected range within bounded work or
   leave the generation unpublished. A provider without a verifiable fit keeps the ordinary
   vector path and carries no passage coverage claim.
3. **Keep derived passages private.** Extend the section-index embedding and reindex lifecycle
   in `sections_index.rs` with a separate derived companion, keyed by namespace, parent atom,
   model, generation and passage ordinal. Store the source byte range with each vector.
   `knowledge_sections.embedding` lives on the authored row, whose `UNIQUE (atom_id, content_hash)`
   would coalesce repeated ranges. Its external-content FTS indexes row inserts and text changes.
   A companion preserves authored section IDs, sort order, challenge and adjudication targets,
   section feedback and compose scoring. Passage rows contribute no authored sections or FTS
   documents. Use the existing bounded embedding batches. Index and probe passages only in
   the active default model's embedding space.
4. **Admit parents through the vector arm.** Probe passage vectors before the parent shortlist
   and use the best retrieved eligible passage similarity as that parent's vector-arm score.
   The probe searches only passages in the request's authorized namespace, through a
   per-namespace index or a predicate applied within the search, never by filtering a bounded
   result afterwards, so probe depth, refill and survivor counts never depend on another
   namespace's passages.
   Compare with ordinary vectors in the same embedding space under the existing vector metric.
   Equal passages choose the earlier source range. Hydrate the parent in the request's authorized
   namespace and apply the existing live, type and status checks and the active-generation check
   before counting a survivor. Exclude an active passage parent's ordinary vector before
   counting ordinary-vector survivors. Count each parent once. Widen the passage probe geometrically
   when duplicates or ineligible candidates leave too few parents. Use at most four probes
   (the initial depth and up to double, quadruple and eight times that depth), stopping earlier
   on source exhaustion, enough eligible parents or the existing request deadline. Merge the
   distinct parents into one vector shortlist under its existing limit, then apply the existing
   fusion, filtering and reranking. Public results use the existing parent IDs, score
   definitions and provenance. Passage IDs and raw passage similarities stay internal.
   Domain-only suggestion and compose's explicit member selection and authored section
   scoring keep their current inputs.
5. **Fence publication and invalidation.** Build staged vectors against a captured source
   revision and a fingerprint of the effective engine identity, including any configured output
   width, and the tokenizer, window and rendering recipe. An atom edit
   or rename fences old coverage at the canonical write. Section edits that affect selected
   headings or boundaries also fence coverage. Deletes leave no eligible parent, and deleting
   an atom removes its passage rows and vectors in the same path that purges its ordinary
   vector. Publish a generation only after verifying full range coverage and making all its vectors queryable.
   Atomically replace the active generation after confirming that the source, model and
   recipe still match a live parent. Staged, superseded and deleted generations
   are filtered even if the vector index still returns them. The last complete generation serves
   across a restart only while its fingerprint and source match. Resume or rebuild incomplete
   generations idempotently, and reclaim superseded vectors after withdrawal. Reuse the existing
   atom-rename invalidation in `crud.rs` for this fence. While work is pending, an ordinary
   vector for the same live revision may serve as the current fallback. Once coverage is active,
   the passages replace that parent's ordinary vector in the candidate arm. Reindex
   verification distinguishes complete coverage from failures and pending work.

### Alternatives considered

- **Keep the opening vector.** Its cost is one vector per atom. It cannot admit parents whose
  relevant text lies beyond the input window.
- **Index authored sections alone.** This reuses existing vectors, but some sections still exceed
  the window and gaps and sectionless atoms get uneven coverage.
- **Embed one summary per atom.** A summary offers a fixed-size index at the cost of another
  derived artifact and a lossy selection that can omit the passage a retrieval query needs.
- **Write synthetic authored sections.** They share the section lifecycle but change FTS,
  ordering and feedback surfaces, and the content-hash constraint collapses identical ranges.
- **Rerank shortlisted atoms by passage.** This may improve ordering within the shortlist.
  Relevant parents missed by both current admission arms remain absent.

The passage index grows with source length. A maximum also gives a parent with more passages
more chances to match by coincidence. Parent deduplication limits admission to one slot per
parent, and the fixed-corpus comparison tests rank as well as recall.

### Verification

Run the comparison on one fixed reference machine. Pin the opening-vector baseline at `cd899dbc`
and the implementation commit. Use the same fixed corpus, query set, default model and revision,
tokenizer, runner configuration and parent `k`. Exercise both vector arms in isolation from
lexical admission and reranking. Include no-cue paraphrase queries for gold parents with the
answer in the middle and final windows, beyond the verified baseline cutoff. Include a long
sectionless atom, an overlong section with gaps, repeated source text and a short-only control.

Report per-slice parent `Recall@k`, each gold parent's rank or miss, vector rows and index bytes,
and elapsed reindex time under the same cache conditions. Acceptance requires admitting the
middle and final targets through the vector arm at the fixed `k` and improving tail `Recall@k`
over baseline. The short-only control keeps its vector rankings and existing public result shape.
Report measured index growth and reindex time alongside the retrieval gain.

Verify declared byte-range coverage and zero truncated inputs on complete generations, including
the sectionless and repeated-text cases. Exercise selective filters and duplicate passage hits
to verify bounded refill, then test edit, rename, delete, restart between staging and publication,
and a source change during a reindex. Check authored IDs, ordering, FTS and feedback stay stable.

[6805]: https://github.com/ohdearquant/khive/issues/6805
