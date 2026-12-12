//! Static `KG_HANDLERS` table (32 `HandlerDef` entries).

// Illocutionary classification (Searle 1976):
//   Assertive  -- retrieves/presents state of affairs
//   Commissive -- commits caller to a persistent change
//   Declaration -- changes institutional status by fiat
//
// propose, review, and withdraw implement the event-sourced proposal
// lifecycle. verbs serves verb discovery. stats provides namespace
// statistics.

use khive_types::{HandlerDef, IdResolutionMode, ParamDef, VerbCategory, Visibility};

pub(crate) static SEARCH_PARAMS: &[ParamDef] = &[
    ParamDef {
        name: "created_after",
        param_type: "string",
        required: false,
        description: "Inclusive RFC 3339 lower bound on entity/note created_at (at most 9 fractional-second digits). Metadata filter before the final limit over returned candidates: limit × 50, capped at 500 per backend. Can underfill; does not scan the full time range or use the larger property/tag pushdown window.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "created_before",
        param_type: "string",
        required: false,
        description: "Inclusive RFC 3339 upper bound on entity/note created_at (at most 9 fractional-second digits). Must not precede created_after. Omitted/null bounds are unrestricted; compared as instants before ordering and the final limit within the returned candidate window.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "kind",
        param_type: "string",
        required: true,
        description: "Substrate or granular kind to search.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "query",
        param_type: "string",
        required: true,
        description: "Free-text search query.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "rerank",
        param_type: "boolean",
        required: false,
        description: "Opt in to cosine reranking of entity candidates in the configured default embedding engine before the rank floor and limit (default false). Requires a nonempty query and an available engine; note search refuses true. Missing vectors retain incoming scores. Explicit time ordering still takes precedence. The candidate window is bounded at min(limit × 50, 500).",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "text_mode",
        param_type: "string",
        required: false,
        description: "Lexical matching: all_terms (default, every normalized term group must match) | any_term (one or more term groups may match). Changes only the text arm of entity and note search.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "limit",
        param_type: "integer",
        required: false,
        description: "Maximum results to return (default 10).",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "entity_kind",
        param_type: "string",
        required: false,
        description: "Filter search results to a specific entity kind (kind=\"entity\" only).",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "entity_type",
        param_type: "string",
        required: false,
        description: "Filter search results by entity type field (kind=\"entity\" only, e.g. \"paper\", \"algorithm\").",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "note_kind",
        param_type: "string",
        required: false,
        description: "Filter search results to a specific note kind (kind=\"note\" only).",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "note_status",
        param_type: "string",
        required: false,
        description: "Notes only: active (default for omitted/null), archived, or any, selecting the note lifecycle status at hydration. The bounded gather may return a short page. Separate from workflow properties.status. Entity searches reject this parameter.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "include_superseded",
        param_type: "boolean",
        required: false,
        description: "When true, include notes that are targeted by a supersedes edge (kind=\"note\" only). Default false — superseded notes are excluded from results.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "properties",
        param_type: "object",
        required: false,
        description: "Filter to records whose properties contain all listed key=value pairs (kind=\"entity\" or kind=\"note\"). Predicates are applied BEFORE result truncation inside a bounded candidate window (entity tags: SQL-level; entity/note properties: Rust-level in the alive-set loop). For notes, properties are stored in the note's `properties` JSON object. E.g. {\"type\": \"paper\", \"domain\": \"attention\"}. Matches ranked beyond the runtime candidate budget (limit × 4 × handler_overfetch) may still be missed — use specific queries to bring matches into the top candidates.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "tags",
        param_type: "array",
        required: false,
        description: "Filter to records with any listed tag (kind=\"entity\" or kind=\"note\", OR semantics, case-insensitive). Predicates are applied BEFORE result truncation inside a bounded candidate window (entity tags: SQL-level via EntityFilter; note tags: Rust-level in the alive-set loop). For notes, tags are read from `properties[\"tags\"]` (there is no separate tag column on notes). E.g. [\"rust\", \"ml\"]. Matches ranked beyond the runtime candidate budget (limit × 4 × handler_overfetch) may still be missed — use specific queries to bring matches into the top candidates.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "source",
        param_type: "string",
        required: false,
        description: "Filter by exact retrieval source: text | vector | both. Applied before the caller limit inside a bounded candidate window; both means the final hit received both text and vector contributions.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "min_rank_score",
        param_type: "number",
        required: false,
        description: "Inclusive strategy-local rank floor (0.0–1.0, default 0), applied after fusion, exact-title boosts and note salience weighting, before the final limit for every order. Not a similarity or probability threshold. Cannot be supplied together with min_score, even if either value is null.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "min_score",
        param_type: "number",
        required: false,
        description: "Deprecated exact alias of min_rank_score (0.0–1.0). Uses the same deterministic ordering score, never a component signal. Supplying both spellings is invalid, even with equal or null values.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "order_by",
        param_type: "string",
        required: false,
        description: "Result order: score (default, by relevance) | updated_at | created_at. Both time orders are descending — most recent first — and records sharing a timestamp keep their relevance order. An unrecognised value is refused. A time order ranks a bounded candidate window rather than the whole corpus, so a match whose relevance falls outside that window may still be missed — use a specific query to bring it into the candidates.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
    ParamDef {
        name: "follow",
        param_type: "string",
        required: false,
        description: "Relation to follow outward from each hit, one of the edge relations (for example instance_of). Each hit then carries followed, the targets its outgoing edges of that relation reach as summary neighbor rows (id, edge_id, relation, weight, name, kind), read with the same visibility as neighbors, and followed_truncated, true when a hit has more than 100 such targets. A symmetric relation is followed both ways, as neighbors does. Single-backend search only; a multi-backend search refuses it.",
        resolution_mode: IdResolutionMode::NotApplicable,
    },
];
pub(crate) static KG_HANDLERS: [HandlerDef; 32] = [
    HandlerDef {
        name: "attach",
        description: "Add or replace one role-keyed blob rendition on an existing live main-backend entity or note. Bytes are base64. Returns id, role, content_ref, size, media_type and replaced. Authenticated pack-owned roles require their owning pack's publication verbs; local file paths are not accepted.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "id", param_type: "uuid", required: true, description: "Existing entity or note UUID, unique hexadecimal prefix or entity name under normal KG resolution.", resolution_mode: IdResolutionMode::UnscopedById },
            ParamDef { name: "role", param_type: "string", required: true, description: "Nonempty rendition role without control characters, for example markdown, pdf or content. One attachment per role per record.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "bytes", param_type: "string", required: true, description: "Standard base64-encoded bytes to publish before the attachment row commits.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "media_type", param_type: "string", required: false, description: "Optional caller-declared MIME type, for example text/markdown.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "kg.proposal_cleanup",
        description: "Archive applied or rejected proposals whose last projection activity is strictly older than the required duration, in the resolved write namespace. Returns {archived: count}; preserves proposal identity and all events. Operator-only, unavailable through MCP or --atomic.",
        visibility: Visibility::Subhandler,
        category: VerbCategory::Declaration,
        params: &[ParamDef {
            name: "older_than",
            param_type: "string",
            required: true,
            description: "Positive ASCII integer immediately followed by s, m, h, or d (fixed seconds, minutes, hours, or days). No default; for example 30d.",
            resolution_mode: IdResolutionMode::NotApplicable,
        }],
    },
    HandlerDef {
        name: "apply_changeset",
        description: "Apply one bounded canonical NDJSON change-set atomically, preserving staged identifiers and checking each captured preimage immediately before its operation in the writer transaction. A refused operation rolls back the whole unit and names its index and field. Merge is KnownUnimplemented and refused before preparation. A committed post-commit failure requires reconciliation and must not be replayed. An entity patch's aliases are the whole alias set, written with the origins it gives; an alias it writes with an origin other than caller is out of reach of update's remove_aliases; such an alias is removed only when an entity is renamed to that alias, or by another change set.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "delta", param_type: "string", required: true, description: "Complete original NDJSON-delta text, at most 2000 operations in source order, one JSON object per line and no blank line. Line 1 is the envelope, for example {\"schema_version\":2,\"producer\":\"agent:x\",\"producer_model_family\":\"family:x\",\"staged_at\":1700000000000000} (staged_at in microseconds since the Unix epoch, an optional batch_id, no other key). Each later line is one operation, for example {\"op\":\"create\",\"id\":\"11111111-1111-4111-8111-111111111111\",\"namespace\":\"local\",\"target\":{\"kind\":\"entity\",\"entity_kind\":\"concept\",\"name\":\"X\"}}.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "schema",
        description: "Report the full unfiltered loaded vocabulary and declared endpoint matrix. \
                      Base * means any entity kind, not any substrate. Rows retain base or pack \
                      origin, source/target substrate and optional entity-type columns. Returns \
                      counts and a content hash; accepts no filters. Declarations do not replace \
                      link validation or authorization.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "count",
        description: "Count stored records without listing them. kind=event counts matching events grouped by verb, kind or actor. kind=note counts live notes in any status grouped by note kind (group_by=note_kind), optionally only notes with a live annotates edge to one anchor; message notes are never counted. Only caller-visible namespaces contribute; an empty result is an empty object.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "kind", param_type: "string", required: true, description: "Required substrate: event or note.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "group_by", param_type: "string", required: true, description: "Events: verb, kind or actor. Notes: note_kind. Returns a key-to-count object over caller-visible namespaces.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "annotates", param_type: "uuid", required: false, description: "Notes only: count only notes that annotate this record. Any reference get resolves; an anchor that is absent or not readable is refused, never counted as empty.", resolution_mode: IdResolutionMode::UnscopedById },
            ParamDef { name: "verb", param_type: "string", required: false, description: "Events only: exact event verb; merged with verbs.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "verbs", param_type: "array of string", required: false, description: "Events only: allowed event verbs, ORed together.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "event_kind", param_type: "string", required: false, description: "Events only: typed event kind; merged with event_kinds.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "event_kinds", param_type: "array of string", required: false, description: "Events only: allowed typed event kinds, ORed together.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "actor", param_type: "string", required: false, description: "Events only: exact stored actor attribution.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "substrate", param_type: "string", required: false, description: "Events only: exact event substrate: entity, note or event.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "outcome", param_type: "string", required: false, description: "Events only: exact outcome: success, denied or error.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "since", param_type: "integer", required: false, description: "Events only: exclusive lower created_at bound in UTC microseconds.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "until", param_type: "integer", required: false, description: "Events only: exclusive upper created_at bound in UTC microseconds.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "stream.append",
        description: "Append one immutable JSON record with a dense per-stream sequence; expected_seq is checked in the same transaction as note and ledger insertion.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "stream", param_type: "string", required: true, description: "Namespace-scoped stream name, at most 512 UTF-8 bytes and no U+0000.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "record", param_type: "JSON value", required: true, description: "Required JSON value, including scalar or null; stored as note content.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "expected_seq", param_type: "integer", required: false, description: "Append only if this entry would receive this sequence; conflict details include next_seq.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "fence", param_type: "object or array of object", required: false, description: "A fence object {key, kind, expected_version, live_until?, id?} or a non-empty list of at most 100 distinct (kind, key) objects, checked in order in the same writer transaction. Each expected_version is required: an integer >=1 asserts the live note's version in the write namespace; null asserts no live holder of (kind, key), so missing or soft-deleted notes satisfy it. Input alias version is accepted instead; serialization (including null) and refusal details use expected_version. Both names together or unknown fields are invalid, as is outer fence:null. Oversized lists return invalid_input naming the cap and count sent before entry interpretation or writer admission. A mismatch returns fence_conflict; absence conflicts carry expected_version='absent' and the live current_version. List refusals also carry string index (zero-based). Optional live_until is a dotted document path (for example lease.expires_at) whose RFC 3339 value must be strictly later than one writer-transaction clock reading shared by every entry in that write; it requires a positive expected_version, because an absence assertion has no document to read a deadline from, and live_until beside expected_version null is invalid. An expired or unreadable deadline refuses with reason expired or live_until_unreadable; an expired refusal names the deadline it read and the clock it compared, an unreadable one names value_type (absent, string, number, boolean, array, object, null) and never the value itself. Optional id pins the note UUID that must hold (kind, key) and requires a positive expected_version, because an absence assertion has no note for an identity to name; id beside expected_version null is invalid. Identity is compared before the version and before the deadline, matching the batch observation route: a replacement refuses with reason identity_conflict naming the pinned id and the current_id holding the key. An absent holder is not an identity refusal; it falls through to the version comparison.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note_kind", param_type: "string", required: false, description: "Registered note kind; defaults to observation.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "embed", param_type: "boolean", required: false, description: "Defaults false: no embedding rows or vector-index work, while lexical indexing and stream reads remain available. True embeds under every registered model unless embedding_model selects one.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "embedding_model", param_type: "string", required: false, description: "Select one registered embedding model. Requires embed=true; otherwise invalid_input before any write.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tags", param_type: "array of string", required: false, description: "Immutable entry tags stored in properties.tags.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "namespace", param_type: "string", required: false, description: "Visible namespace; defaults to the authorized writer namespace.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "stream.read",
        description: "Read retained entries after an exclusive sequence in ascending order, with floor_seq, head_seq and next_after from the same snapshot. A cursor below the persisted floor resumes at the retained prefix. Unknown streams return an empty page with floor_seq 1.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "stream", param_type: "string", required: true, description: "Namespace-scoped stream name, at most 512 UTF-8 bytes and no U+0000.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "after", param_type: "integer", required: false, description: "Exclusive nonnegative sequence; defaults to 0.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "limit", param_type: "integer", required: false, description: "Positive page size; defaults to 1000.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "namespace", param_type: "string", required: false, description: "Visible namespace; defaults to the authorized writer namespace.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "stream.stat",
        description: "Read retained count, persisted floor_seq and head_seq in one snapshot. Head survives whole-prefix truncation; retained density is count = head_seq - floor_seq + 1.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "stream", param_type: "string", required: true, description: "Namespace-scoped stream name, at most 512 UTF-8 bytes and no U+0000.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "namespace", param_type: "string", required: false, description: "Visible namespace; defaults to the authorized writer namespace.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "stream.truncate",
        description: "Hard-delete a stream prefix below before_seq in one writer transaction, removing each ledger row and note together. Returns {removed, floor_seq, head_seq}; head and future numbering do not move. Values at or below the floor are no-ops, values above head_seq + 1 are clipped, and unknown streams return {removed:0, floor_seq:1, head_seq:0}. Requires namespace write authority. Retention policy is caller-owned.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "stream", param_type: "string", required: true, description: "Namespace-scoped stream name, at most 512 UTF-8 bytes and no U+0000.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "before_seq", param_type: "integer", required: true, description: "Exclusive prefix boundary as a signed 64-bit integer. Values at or below floor_seq remove nothing; values above head_seq + 1 are clipped.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "namespace", param_type: "string", required: false, description: "Write namespace; defaults to the authorized writer namespace.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    HandlerDef {
        name: "stream.batch",
        description: "Run append and keyed write members in one request. Atomic mode (the default whenever fence is present) runs the list in one writer transaction: appends to one stream take consecutive numbers, each expected_seq is checked immediately before its own append inside that transaction, and any member refusal refuses the whole batch with details.member set and nothing written. Per-member mode runs each member in its own transaction in list order: a refusal is returned as that member's value with domain_disposition not_committed and its siblings stand; numbers on one stream increase with list position but another writer's append may fall between them. Reads are not members. A call sending more than 1000 members, or more than 100 observed entries, is refused with invalid_input naming the cap and the count sent, before any member is parsed or any writer is requested; both caps apply in both modes. A separate limit of 100 total fence entries counts the optional batch-wide fence plus every append-member fence object or list entry, including repeated keys across members, in both modes. After existing input validation, an over-limit total refuses invalid_input naming the cap and count before preparation or writer admission, because each fence adds a read while holding the writer. The observed-entry limit is independent. Result {results: [...], committed: true} in list order.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "ops", param_type: "array of object", required: true, description: "Members in order. {op: \"append\", stream, record, expected_seq?, fence?, embed?, embedding_model?}: record is any JSON value, including null. Append embed defaults false; true embeds under all registered models or the one embedding_model selects. embedding_model requires embed=true or the entire list is invalid_input before any write; atomic errors name details.member. Each append fence is an object or non-empty ordered list of at most 100 {key, kind, expected_version} entries; oversized lists return invalid_input naming the cap and count sent before fence entry interpretation or any writer admission, in both modes. Each fence entry requires expected_version: an integer >=1 asserts the live note's version in the write namespace; null asserts no live (kind, key) holder, including when the old holder is soft-deleted. Input alias version is accepted instead; serialization (including null) and refusal details use expected_version. Both names together or unknown fields are invalid. All append-member fences are checked in order before any member writes in their transaction. A mismatch returns fence_conflict; absence conflicts carry expected_version='absent' and the live current_version. List refusals report a string index; atomic refusal also names the string member position. Outer fence:null, empty lists and duplicate (kind,key) entries are invalid before any member writes. {op: \"write\", key, kind, doc, tags?, embed?, expected_version?}: doc is any JSON value; omitted/null expected_version creates only if absent, while a positive version updates only an existing key at that version. An accepted write member always advances the version by exactly one, an identical document included; a batch write is never a no-op. Duplicate write (kind, key) pairs refuse the whole batch. An unknown op is that member's unknown_op refusal, placed by the mode.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "fence", param_type: "object", required: false, description: "{key, kind, expected_version, live_until?, id?}, checked once inside the atomic transaction before the first write. expected_version is required: an integer >=1 asserts the live note's version in the write namespace; null asserts no live (kind, key) holder, so missing or soft-deleted notes satisfy it. Input alias version is accepted instead; serialization (including null) and refusal details use expected_version. Both names together or unknown fields are invalid. A mismatch refuses the whole batch with fence_conflict; absence conflicts carry expected_version='absent' and the live current_version. An object selects atomic mode; atomic=false beside it is refused. List-valued fences are not supported. Top-level fence:null is treated as omitted and does not select atomic mode. Optional live_until is a dotted document path (for example lease.expires_at) whose RFC 3339 value must be strictly later than one writer-transaction clock reading shared by every entry in that write; it requires a positive expected_version, because an absence assertion has no document to read a deadline from, and live_until beside expected_version null is invalid. An expired or unreadable deadline refuses with reason expired or live_until_unreadable; an expired refusal names the deadline it read and the clock it compared, an unreadable one names value_type (absent, string, number, boolean, array, object, null) and never the value itself. Optional id pins the note UUID that must hold (kind, key) and requires a positive expected_version, because an absence assertion has no note for an identity to name; id beside expected_version null is invalid. Identity is compared before the version and before the deadline, matching the batch observation route: a replacement refuses with reason identity_conflict naming the pinned id and the current_id holding the key. An absent holder is not an identity refusal; it falls through to the version comparison.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "observed", param_type: "array of object", required: false, description: "Requires atomic mode; supplying observed alone does not select it. Set atomic=true or supply fence. [{key, kind, version, id?, live_until?}], checked inside the transaction before the first write. A positive version asserts the live key's exact version; explicit null asserts no live holder. A mismatch refuses the batch with version_conflict naming the key and the entry index. The version field is required. Optional live_until is a dotted document path (for example lease.expires_at), requires a positive version, and must hold an RFC 3339 timestamp strictly later than one writer-transaction clock reading. Expired or unreadable fields refuse with expired or live_until_unreadable; an expired refusal names the deadline it read and the clock it compared, an unreadable one names value_type (absent, string, number, boolean, array, object, null) and never the value itself. Optional id pins the note UUID and requires a positive version; a replacement refuses with identity_conflict before the version check. The refusal includes current_id only when the caller may learn the holder, under the same disclosure rule as key_conflict. Without id, the entry asserts version equality on the note holding the key at commit time. Refused with invalid_input in per-member mode.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "atomic", param_type: "boolean", required: false, description: "true: one transaction, all or nothing. false: one transaction per member, refusals as member values. Defaults to whether fence is present. observed alone does not select atomic mode; observed without fence requires atomic=true, otherwise invalid_input.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "namespace", param_type: "string", required: false, description: "Visible namespace; defaults to the authorized writer namespace.", resolution_mode: IdResolutionMode::NotApplicable },
        ],
    },
    // Commissive: commits an entity or note to the namespace
    HandlerDef {
        name: "create",
        description: "Create an entity or note (singleton) or a batch of entities (bulk via \
                      `items`). Every singleton `kind=entity` create carries `similar_existing`, \
                      an array of up to 3 existing entities of the same kind whose hybrid-search \
                      score against the new name is at least 0.1, each with `id`, `name` and \
                      `score`, ordered by score. Read it before creating another: in most cases \
                      the right next step is to link to what is already there rather than add a \
                      near-duplicate. An empty array means the comparison ran and nothing \
                      qualified. It is never used to report a comparison that could not run: \
                      `similar_existing_unavailable_reason` is null when the array is an answer \
                      and names the failure when it is not, so the two are never confused. Both \
                      fields are absent for notes, for the bulk `items` path, and when \
                      `skip_dedup_check` is true.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "key", param_type: "string", required: false, description: "Singleton notes and entities, and each entity item of a bulk create as the item's own field: immutable live namespace/kind identity, at most 512 UTF-8 bytes without U+0000. A held key with the same payload returns the holder's id with created:false and writes nothing; a different payload fails with key_conflict; existing_id is disclosed only when list is allowed. A fresh keyed create returns created:true. An entity key is scoped to the base entity kind and is released when the entity is deleted.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "on_key", param_type: "string", required: false, description: "Keyed entity creates, singleton or as a bulk entity item's own field; the one value is \"update\". When the key is held with a different payload, the holder is updated to the request's payload instead of answering key_conflict, and the answer carries created:false, updated:true. The request replaces the holder's name, description, entity_type, tags, properties and caller aliases (rename and merge aliases stay): an optional field the request leaves out is cleared on the holder. The write is the ordinary update, so a holder carrying a runtime-owned property key is refused as update refuses it. An identical payload still answers created:false and writes nothing. The update needs the caller to be allowed to update the holder; otherwise the answer is key_conflict. Cannot be combined with edges, embed or fence. A top-level on_key beside items is refused; set it on each item.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "aliases", param_type: "array of string", required: false, description: "Entities only, singleton or as a bulk entity item's own field: other exact names the entity answers to in resolve and text search, taken as a set (order and repeats do not matter). Each alias is non-empty, at most 512 UTF-8 bytes, without U+0000, and is checked by the secret gate before any key lookup. An alias equal to the entity's name is not stored and is listed in aliases_not_stored. An absent aliases means none: a keyed replay compares the caller aliases as a set, so a replay that differs from the holder only in aliases is key_conflict without on_key. Entity reads return aliases, each with its origin (caller, rename or merge), and omit the field when there are none.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "embed", param_type: "boolean", required: false, description: "Singleton notes only: defaults false for head and true otherwise. False skips inference and vector insertion while retaining lexical indexing.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "fence", param_type: "object or array of object", required: false, description: "Singleton notes only. A fence object {key, kind, expected_version, live_until?, id?} or a non-empty list of at most 100 distinct (kind, key) objects, checked in order in the same writer transaction. Each expected_version is required: an integer >=1 asserts the live note's version in the write namespace; null asserts no live holder of (kind, key), so missing or soft-deleted notes satisfy it. Input alias version is accepted instead; serialization (including null) and refusal details use expected_version. Both names together or unknown fields are invalid, as is outer fence:null. Oversized lists return invalid_input naming the cap and count sent before entry interpretation or writer admission. A mismatch returns fence_conflict; absence conflicts carry expected_version='absent' and the live current_version. List refusals also carry string index (zero-based). Optional live_until is a dotted document path (for example lease.expires_at) whose RFC 3339 value must be strictly later than one writer-transaction clock reading shared by every entry in that write; it requires a positive expected_version, because an absence assertion has no document to read a deadline from, and live_until beside expected_version null is invalid. An expired or unreadable deadline refuses with reason expired or live_until_unreadable; an expired refusal names the deadline it read and the clock it compared, an unreadable one names value_type (absent, string, number, boolean, array, object, null) and never the value itself. Optional id pins the note UUID that must hold (kind, key) and requires a positive expected_version, because an absence assertion has no note for an identity to name; id beside expected_version null is invalid. Identity is compared before the version and before the deadline, matching the batch observation route: a replacement refuses with reason identity_conflict naming the pinned id and the current_id holding the key. An absent holder is not an identity refusal; it falls through to the version comparison.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef {
                name: "kind",
                param_type: "string",
                // `kind` is required for the singleton path but NOT for the bulk path:
                // each item in `items` carries its own `kind`. Required=false here to
                // reflect that `create(items=[...])` is valid without a top-level `kind`.
                required: false,
                description: "Substrate or granular kind for the singleton path: \
                              \"entity\" | \"note\" | \"concept\" | \"document\" | \
                              \"observation\" | … Required when `items` is absent.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "name",
                param_type: "string",
                required: false,
                description: "Human-readable name (entities, singleton path).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_kind",
                param_type: "string",
                required: false,
                description: "Fine-grained entity kind when kind=\"entity\" (concept | document | dataset | project | person | org | artifact | service | resource).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "note_kind",
                param_type: "string",
                required: false,
                description: "Registered note kind when kind=\"note\", including head for nameless JSON documents. Head document kinds use properties.tags entries kind:<value> (at most 64 UTF-8 bytes without U+0000).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content",
                param_type: "string",
                required: false,
                description: "Body text (notes, singleton path).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "description",
                param_type: "string",
                required: false,
                description: "Free-text description (entities).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "embedding_content",
                param_type: "string",
                required: false,
                description: "Singleton kind=note only. A non-empty proper prefix of \
                              `content` to send to the vector embedder instead of the \
                              full text — use when `content` exceeds an embedder's \
                              input cap. Stored and FTS-indexed content are always the \
                              full `content`; this only replaces the vector input.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Tag list.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_type",
                param_type: "string",
                required: false,
                description: "First-class entity type tag (e.g. \"paper\", \"algorithm\", \"tool\"). Stored in the entity's type field; also available in properties.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "properties",
                param_type: "object",
                required: false,
                description: "Arbitrary JSON properties.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "items",
                param_type: "array of object",
                required: false,
                description: "Bulk entity creation. Each element is an object with \
                              `kind` (required), `name` (required), and optional \
                              `entity_kind`, `entity_type`, `description`, `properties`, \
                              `tags`. When present, the top-level `kind` is NOT required. \
                              Capped at 1000 entries per request. Each successful \
                              `results[i].result` carries `id` and `full_id`; agent \
                              presentation shortens `id`, while `full_id` stays the whole \
                              UUID to pass to traverse or context. Bulk-created entities \
                              skip vector embedding and are not vector-searchable until \
                              a subsequent `reindex` call; the response's `vectors_pending` \
                              counts the created rows the configured engines would embed \
                              and names that remedy, and is absent when there are none. \
                              An entity item may carry `key` and \
                              `on_key` (see those parameters); items are judged in order, and \
                              a key an earlier item of the same request used is judged \
                              against that item's payload, as if it were stored. Under \
                              atomic, a unit that rolls back because a key's holder moved \
                              is judged again, at most three times. An item that writes \
                              nothing answers created:false and counts in neither `created` \
                              nor `updated`; an item that updates a holder answers \
                              created:false, updated:true and counts in `updated`, which \
                              appears only when nonzero. A failed reindex after such an \
                              update is named in that item's `reindex_error`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "atomic",
                param_type: "boolean",
                required: false,
                description: "Bulk path only. When true (default), all items succeed or \
                              none are written. When false, items are attempted individually \
                              and per-item errors are collected in the response.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "verbose",
                param_type: "boolean",
                required: false,
                description: "Bulk path only. When true, the response includes the full \
                              entity objects in an `entities` array.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves and presents a record
    HandlerDef {
        name: "get",
        description: "Fetch any record by UUID. Returns the bare record, no envelope: `kind` is \
                      the granular kind (concept, task, observation, ...), `entity_type` is the \
                      governed subtype when one is set, and an entity's vocabulary type lives \
                      at `properties.type`. A merged entity id returns the live kept entity with \
                      `redirected_from` listing the traversed ids; include_deleted=true returns \
                      the requested tombstone instead. Redirect cycles and excessive chains fail \
                      with distinct errors, and the Gate checks the effective kept id.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "fields",
                param_type: "array of string",
                required: false,
                description: "Nonempty unique top-level fields of an entity, note or edge. Always includes id and kind. Missing optional values become null. Incompatible with parse_content=true or nonempty hydrate.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef { name: "hydrate", param_type: "array of string", required: false, description: "Entity/note attachment roles whose bytes should be included as base64 in the role-keyed attachments map. Default get includes metadata only; an unknown requested role is an error. Records without attachments omit the map.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef {
                name: "parse_content",
                param_type: "boolean",
                required: false,
                description: "Default false. For returned notes only, parse content as JSON (object, array, number, boolean, string, or null). Invalid JSON refuses and names the note id and content field. Omitted/false preserve existing bytes. Storage, metadata and pagination are unchanged. JSON/auto preserve parsed values; table stringifies objects and arrays for display.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef { name: "key", param_type: "string", required: false, description: "Live note or entity key in the caller's primary namespace; excludes id and include_deleted=true. An entity key needs kind set to its base entity kind. For notes with no note_kind, multiple holders fail with key_ambiguous, never a guessed match.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "kind", param_type: "string", required: false, description: "For key lookup only: the note substrate or a registered note kind, or the base entity kind an entity key is scoped to.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note_kind", param_type: "string", required: false, description: "Optional registered note kind for key lookup, disambiguating the same key across note kinds.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: false,
                description: "Complete UUID or globally unique 8+ hex prefix of the entity, \
                              note, edge, event, or proposal to fetch. Entity-name fallback \
                              uses the primary namespace. Required when key is absent; id and key are mutually exclusive.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "include_deleted",
                param_type: "boolean",
                required: false,
                description:
                    "If true, return a caller-owned soft-deleted entity, note, or edge (with deleted_at populated), without following a merge redirect. Default false. \
                     Accepts a full UUID or a unique short hex prefix — prefix resolution falls back \
                     to soft-deleted records when no live record matches.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves and presents filtered records
    HandlerDef {
        name: "list",
        description: "List live records with optional filtering; note lists default to active notes, with note_status=archived or any for explicit access. This verb does not accept `include_deleted` and always excludes soft-deleted rows. Offset-mode results always use \
                      {\"items\": [...], \"requested_limit\": N, \"effective_limit\": M, \
                      \"limit_clamped\": bool, \"has_more\": bool}; clients advance offset by \
                      items.length, while M discloses the server cap and is not a guaranteed row \
                      count. `limit_clamped` reports only that the cap reduced the request; \
                      `has_more` reports that the population continued past this page, which is \
                      the question a caller enumerating a set needs and the one the other three \
                      fields cannot answer at limit == cap. Absence is therefore not establishable \
                      from a single call unless has_more is false. \
                      Entity, note, and edge cursor modes return \
                      {\"entities|notes|edges\": [...], \"next_after\": ...} with the same \
                      limit metadata. Caps are entity 500, note 200, edge 1000, event 1000, \
                      and proposal 500. Every row carries `full_id`, the whole UUID \
                      that agent presentation never shortens. Unknown parameters are rejected. Filters that do not \
                      apply to the requested kind are rejected even when null or empty.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "parse_content",
                param_type: "boolean",
                required: false,
                description: "Default false. For returned notes only, parse content as JSON (object, array, number, boolean, string, or null). Invalid JSON refuses and names the note id and content field. Omitted/false preserve existing bytes. Storage, metadata and pagination are unchanged. JSON/auto preserve parsed values; table stringifies objects and arrays for display.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef { name: "key_prefix", param_type: "string", required: false, description: "Notes only, primary namespace: literal prefix over non-null keys; empty selects all keyed notes. Order is updated_at DESC, key DESC, id ASC. Cursor pages return notes and an opaque next_after; explicit offset retains the items envelope.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "after_key", param_type: "string", required: false, description: "Keyed notes only: resume after this live key's current position even when its row fails other filters. Excludes after and offset. Missing fails with after_key_missing; ambiguous kind fails with key_ambiguous.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "created_after", param_type: "string", required: false, description: "Notes only: inclusive RFC 3339 created_at lower bound; does not require keys or change ordinary insertion-order cursor semantics.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "updated_after", param_type: "string", required: false, description: "Notes only: inclusive RFC 3339 updated_at lower bound; without key_prefix it includes keyed and unkeyed notes.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tag_mode", param_type: "string", required: false, description: "Notes only: any (default) or all requested tags, ASCII case-insensitive, applied before pagination. Empty tags impose no constraint.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note_status", param_type: "string", required: false, description: "Notes only: active (default), archived, or any, selecting the note status before pagination. Omitted/null selects active. Any includes every stored note status while soft-deleted rows stay excluded. Separate from scheduled-event workflow status.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "exclude_superseded", param_type: "boolean", required: false, description: "Memory notes only (kind=memory or kind=note with note_kind=memory). Default false; null and non-booleans are invalid. True excludes targets of live incoming supersedes edges in the request's visible namespaces before offset and page selection, even if the superseding note is soft-deleted or outside the requested filters. Does not interpret legacy properties.supersedes or alter stored status. Scans at most 10,000 rows in batches of at most 200; a capped scan reports scan_incomplete and has_more=true, not exhaustion. Cursor pages can resume from next_after; capped offset pages may not advance, so use cursors to continue beyond the scan ceiling.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "status", param_type: "string", required: false, description: "For scheduled_event notes only (kind=scheduled_event or kind=note with note_kind=scheduled_event): exact property status, applied before pagination. Valid: provisioning, pending, firing, fired, cancelled, missed, failed. Omitted/null imposes no constraint. Proposal lists retain their separate proposal-status filter; other kinds reject this parameter.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "created_by_actor", param_type: "string", required: false, description: "Scheduled_event notes only: exact, case-sensitive, non-blank creator display metadata, applied before pagination. May name any creator; never an authorization check or verified attribution. No implicit self-filter or wildcard. Omitted/null imposes no constraint; other kinds reject this parameter.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: true,
                description: "Substrate or granular kind to list: \"entity\" | \"note\" | \"edge\" | \"event\" | \"proposal\" | granular kinds.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Maximum records to return (default varies by kind). Values above \
                              the kind's server-side cap are clamped and return explicit \
                              requested_limit, effective_limit, and limit_clamped metadata; \
                              has_more reports separately whether rows remain beyond the page.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "offset",
                param_type: "integer",
                required: false,
                description: "Pagination offset (default 0). For complete entity, note, or edge \
                              walks prefer \"after\", whose indexed seek cost does not grow with \
                              depth and whose boundaries are not shifted by concurrent inserts. \
                              Explicit offset and after values are mutually exclusive.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "after",
                param_type: "string",
                required: false,
                description: "With key_prefix, round-trip the opaque keyed-note next_after cursor (updated_at, key, id), or use an empty string to begin. Otherwise insertion-sequence cursor for entity, note, and edge lists: the full UUID from \
                              the prior page's next_after, or \"\" to start cursor mode. A new id is \
                              assigned a durable database sequence, so later inserts cannot fall behind \
                              an issued boundary even when timestamps tie. This is a live walk, not an \
                              MVCC snapshot: inserts may extend it, and rows committed after a terminal \
                              page require a new walk. Responses are {\"entities\": [...]}, \
                              {\"notes\": [...]}, or {\"edges\": [...]}, plus next_after. Reuse the \
                              same filters throughout a walk. A missing, hard-deleted, or out-of-scope \
                              cursor fails explicitly. Short prefixes are rejected because they can miss \
                              or be ambiguous while keyset pagination needs the exact stable insertion \
                              boundary. Mutually exclusive with offset.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_kind",
                param_type: "string",
                required: false,
                description: "Fine-grained entity kind filter when kind=\"entity\" (concept | document | dataset | project | person | org | artifact | service | resource).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_type",
                param_type: "string",
                required: false,
                description: "Filter entities by entity_type (e.g. \"paper\", \"algorithm\", \"tool\"); only when that column is null, match a string properties.type instead. A non-null column takes precedence. Filtering happens before pagination and does not change returned fields or stored rows.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "note_kind",
                param_type: "string",
                required: false,
                description: "Fine-grained note kind filter when kind=\"note\" (observation | insight | question | decision | reference | head).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Case-insensitive OR-filter over entity tags or note properties.tags. For notes, tag_mode=all requires every requested tag.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "source_id",
                param_type: "uuid",
                required: false,
                description: "Filter edges by source node complete UUID, unique 8+ hex prefix, \
                              or entity name (kind=\"edge\" only). Prefix and name resolution \
                              search the caller's primary namespace.",
                resolution_mode: IdResolutionMode::PrefixScopedToPrimary,
            },
            ParamDef {
                name: "target_id",
                param_type: "uuid",
                required: false,
                description: "For kind=event, filter the exact event subject UUID (including \
                              knowledge atoms); a full UUID is required and no graph lookup \
                              occurs. For kind=edge, filter by target node complete UUID, \
                              unique 8+ hex prefix, or entity name; prefix/name resolution \
                              searches the caller's primary namespace.",
                resolution_mode: IdResolutionMode::EdgeOrEventTarget,
            },
            ParamDef {
                name: "relations",
                param_type: "array of string",
                required: false,
                description: "Filter edges to these relation types (kind=\"edge\" only).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "min_weight",
                param_type: "number",
                required: false,
                description: "Minimum edge weight inclusive (kind=\"edge\" only).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "max_weight",
                param_type: "number",
                required: false,
                description: "Maximum edge weight inclusive (kind=\"edge\" only).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "event_kind",
                param_type: "string",
                required: false,
                description: "Filter events to a single EventKind (kind=\"event\" only). E.g. \"ProposalCreated\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "verb",
                param_type: "string",
                required: false,
                description: "Events only: exact operation verb filter. Additive with verbs.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "verbs",
                param_type: "array of string",
                required: false,
                description: "Events only: match any listed operation verb, including verb when supplied.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "outcome",
                param_type: "string",
                required: false,
                description: "Events only: success, denied, or error. A bounded scan applies this filter before result pagination; scan_incomplete discloses an exhausted scan budget.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "actor",
                param_type: "string",
                required: false,
                description: "Events only: exact stored actor filter. For proposals, filter by proposer actor (defaults to the caller; * selects all); explicit proposer takes precedence. Other kinds reject actor, including observation notes.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "proposer",
                param_type: "string",
                required: false,
                description: "Proposals only: exact proposer filter, overriding actor when both are supplied.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "substrate",
                param_type: "string",
                required: false,
                description: "Events only: filter by the stored substrate kind (note, entity, or event).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "since",
                param_type: "integer",
                required: false,
                description: "Events only: exclusive created_at lower bound, in UTC epoch microseconds.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "until",
                param_type: "integer",
                required: false,
                description: "Events only: exclusive created_at upper bound, in UTC epoch microseconds.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "event_kinds",
                param_type: "array of string",
                required: false,
                description: "Filter events to multiple EventKinds (kind=\"event\" only). Additive with event_kind.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "session_id",
                param_type: "uuid",
                required: false,
                description: "Filter events by an exact full session UUID (kind=\"event\" only). A short-prefix resolution can miss or be ambiguous, so it is rejected for this stable record filter.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "observed",
                param_type: "array of uuid",
                required: false,
                description: "Filter events that observed every listed exact full UUID (kind=\"event\" only). Short-prefix resolution can miss or be ambiguous, so prefixes are rejected for these stable record filters.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "selected",
                param_type: "array of uuid",
                required: false,
                description: "Filter events that selected every listed exact full UUID (kind=\"event\" only). Short-prefix resolution can miss or be ambiguous, so prefixes are rejected for these stable record filters.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "thread_id",
                param_type: "string",
                required: false,
                description: "Filter messages by thread ID (kind=\"message\" only). Accepts a \
                              complete UUID or a unique 8+ hex prefix resolved across stored \
                              thread roots in the caller's primary namespace; missing or \
                              ambiguous prefixes fail explicitly. Legacy exceptions: input that \
                              is not hex, or is shorter than 8 chars, is never treated as a \
                              prefix — it is matched exactly against stored thread labels \
                              (e.g. pre-v1 non-UUID labels), and no match yields an empty list \
                              rather than an error. For all-hex >=8-char input, a stored label \
                              byte-equal to the input takes precedence over any UUID-prefix \
                              match; a label differing only in ASCII case is a fallback, \
                              consulted only when no UUID-prefix candidate resolves.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "direction",
                param_type: "string",
                required: false,
                description: "Filter messages by direction (kind=\"message\" only): \"inbound\" | \"outbound\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "from",
                param_type: "string",
                required: false,
                description: "Filter messages by sender identifier (kind=\"message\" only).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "to",
                param_type: "string",
                required: false,
                description: "Filter messages by recipient identifier (kind=\"message\" only).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "read",
                param_type: "boolean",
                required: false,
                description: "Filter messages by read status (kind=\"message\" only): true = read, false = unread.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "delivered",
                param_type: "boolean",
                required: false,
                description: "Filter messages by delivery status (kind=\"message\" only): true = delivered, false = undelivered (missing or null delivered_at).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: returns aggregate substrate counts
    HandlerDef {
        name: "stats",
        description: "Return aggregate KG substrate counts (entities, edges, notes). This verb does not accept `include_deleted`; counts cover \
                      live rows across caller-visible namespaces; count_scope repeats this scope \
                      in the response. When grouped entity reporting is available, entities_by_type is an optional \
                      array of nullable entity_type/count pairs, with null first and counts summing to entities; \
                      unavailable reporting omits it. Includes an \
                      edges_by_relation breakdown (relation name -> count) so full-graph audits \
                      know the true per-relation population before sampling, and an \
                      edges_by_endpoint_base breakdown (entity_entity, entity_note, note_entity, \
                      note_note, unresolved) whose buckets sum to edges. edges is every live edge \
                      and is not a density denominator: on a populated store most edges are \
                      provenance, so edges/entities overstates connectedness. edges_structural \
                      (entity-to-entity) is the denominator that answers that question and \
                      edges_annotates names the largest thing excluded from it. Deriving \
                      structure as edges minus annotates is wrong: supports and refutes are \
                      same-substrate, so a note-to-note edge is neither annotates nor structure.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    // Declaration: changes entity or edge state by fiat
    HandlerDef {
        name: "update",
        description: "Patch entity, note, or edge fields. Accepted fields depend on substrate: \
                       entities accept name/description/properties/tags/entity_type/add_aliases/remove_aliases/keep_old_name; notes accept \
                       name/content/salience/decay_factor/properties/tags; edges accept relation/weight/properties.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef { name: "expected_version", param_type: "integer", required: false, description: "Entities and notes: positive persisted version required inside the writer transaction. A stale version fails without mutation, with reason=version_conflict and expected_version/current_version details. Omission preserves unconditional caller semantics. A fenced update that changes nothing is still a write and advances the version by one; only an unfenced identical note patch is answered as a no-op with unchanged=true. Entity updates preserve their existing write behavior even for identical fields.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "fence", param_type: "object or array of object", required: false, description: "Singleton notes only. A fence object {key, kind, expected_version, live_until?, id?} or a non-empty list of at most 100 distinct (kind, key) objects, checked in order in the same writer transaction. Each expected_version is required: an integer >=1 asserts the live note's version in the write namespace; null asserts no live holder of (kind, key), so missing or soft-deleted notes satisfy it. Input alias version is accepted instead; serialization (including null) and refusal details use expected_version. Both names together or unknown fields are invalid, as is outer fence:null. Oversized lists return invalid_input naming the cap and count sent before entry interpretation or writer admission. A mismatch returns fence_conflict; absence conflicts carry expected_version='absent' and the live current_version. List refusals also carry string index (zero-based). Optional live_until is a dotted document path (for example lease.expires_at) whose RFC 3339 value must be strictly later than one writer-transaction clock reading shared by every entry in that write; it requires a positive expected_version, because an absence assertion has no document to read a deadline from, and live_until beside expected_version null is invalid. An expired or unreadable deadline refuses with reason expired or live_until_unreadable; an expired refusal names the deadline it read and the clock it compared, an unreadable one names value_type (absent, string, number, boolean, array, object, null) and never the value itself. Optional id pins the note UUID that must hold (kind, key) and requires a positive expected_version, because an absence assertion has no note for an identity to name; id beside expected_version null is invalid. Identity is compared before the version and before the deadline, matching the batch observation route: a replacement refuses with reason identity_conflict naming the pinned id and the current_id holding the key. An absent holder is not an identity refusal; it falls through to the version comparison.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "embed", param_type: "boolean", required: false, description: "Notes only: omission retains embedding state. True enables reindexing; false performs no inference, removes existing vector rows transactionally and retains lexical indexing. Delayed reindex work cannot restore a stale revision.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "key", param_type: "string", required: false, description: "Entities only: patch the live entity holding this key in the caller's primary namespace, in place of id. Needs kind set to the base entity kind the key is scoped to; id and key are mutually exclusive. A deleted entity holds no key.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "add_aliases", param_type: "array of string", required: false, description: "Entities only: aliases to add, taken as a set, under the rules of create's aliases. An alias the entity already holds, of any origin, is left as it is. An alias equal to the entity's name after the update is not stored and is listed in aliases_not_stored. A change to the aliases reindexes the entity.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "remove_aliases", param_type: "array of string", required: false, description: "Entities only: caller aliases to remove. An alias the entity does not hold as a caller alias, a rename or merge alias included, is not an error and is listed in aliases_not_removed. One alias in both add_aliases and remove_aliases is invalid.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "keep_old_name", param_type: "boolean", required: false, description: "Entities only, default true: an update that changes the name keeps the old name as an alias of origin rename, so resolve still finds the entity by it; the entity_updated event names previous_name and name either way. False keeps no alias, as a split that hands the old name to another entity needs. An alias the entity holds equal to the new name is removed whatever its origin.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: false,
                description: "Complete UUID or globally unique 8+ hex prefix of the entity, note, \
                              or edge to patch. Entity-name fallback uses the primary namespace. \
                              Required when key is absent.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Substrate hint (entity | note | edge). Omit to resolve substrate from UUID.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "name",
                param_type: "string",
                required: false,
                description: "New name (entities and notes).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "description",
                param_type: "string",
                required: false,
                description: "New description (entities only; notes use 'content' for body text).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content",
                param_type: "string",
                required: false,
                description: "New body text (notes only).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "salience",
                param_type: "number",
                required: false,
                description: "Importance score 0.0–1.0 (notes only; affects recall ranking).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "decay_factor",
                param_type: "number",
                required: false,
                description: "Decay rate >= 0 (notes only; higher = faster decay).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "relation",
                param_type: "string",
                required: false,
                description: "New edge relation (edges only; any of the 20 canonical relations).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "weight",
                param_type: "number",
                required: false,
                description: "New edge weight 0.0–1.0 (edges only; 1.0=definitional, 0.7-0.9=strong, 0.4-0.6=plausible).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "properties",
                param_type: "object",
                required: false,
                description: "Properties to merge in at the top level: each patch key replaces the stored value, omitted keys are kept, and a null value is stored as null. No key is removed through update.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Replace the tag list on entities or notes; omission preserves it and [] clears it. Note tags are stored in properties.tags, and this parameter takes precedence over properties.tags in the same request, including when empty.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_type",
                param_type: "string",
                required: false,
                description: "Registered entity type to set (entities only). The value is validated against the entity kind's closed vocabulary and reindexed.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Declaration: declares a record removed
    HandlerDef {
        name: "delete",
        description: "Soft or hard delete a record",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: false,
                description: "Complete UUID or globally unique 8+ hex prefix of the record to \
                              delete. Entity-name fallback uses the primary namespace. Required \
                              when key is absent.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef { name: "key", param_type: "string", required: false, description: "Entities only: delete the live entity holding this key in the caller's primary namespace, in place of id. Needs kind set to the base entity kind the key is scoped to; id and key are mutually exclusive. A deleted entity holds no key, so a tombstone is reached by id.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Substrate hint (entity | note | edge). Omit to resolve substrate from UUID. With key, the base entity kind the key is scoped to.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "hard",
                param_type: "boolean",
                required: false,
                description: "If true, permanently remove with edge cascade (default false = soft delete).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Declaration: declares a caller-owned tombstone live again
    HandlerDef {
        name: "restore",
        description: "Restore a caller-owned soft-deleted entity, note, or edge; live records are returned unchanged and key conflicts refuse without modifying either record.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Complete UUID or globally unique 8+ hex prefix of the tombstone to restore. Entity-name fallback uses the primary namespace.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Substrate hint (entity | note | edge). Omit to resolve substrate from UUID.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Declaration: declares two records identical
    HandlerDef {
        name: "merge",
        description: "Deduplicate two entities or notes. Entity merges that fail the cheap entity_kind, name_similarity, or project_compatibility guard return a structured conflict error naming the guard in details.guard and what it compared in details.compared; under dry_run=true the same refusal comes back as a prediction instead, {would_merge: false, refused_by, compared, into_value, from_value, detail}, so a dry run never fails on the floor it exists to predict. Every dry_run response carries would_merge. Successful non-dry-run merges emit an entity_merged or note_merged audit event. Natural-key edge collisions return and audit complete edge_conflict_preimages, including annotations cascaded with the dropped edge. An edge between the two merge operands becomes a self-loop once merged and is dropped rather than kept pointing at itself; return and audit complete self_loop_edge_preimages, counted in edges_self_loop_dropped, under dry_run identically to a committed merge. Returns {kept_id, removed_id, edges_rewired, edges_self_loop_dropped, self_loop_edge_preimages, edges_contract_skipped, edge_conflict_preimages, properties_merged, tags_unioned, content_appended, dry_run}; \
                       chain with $prev.kept_id (not $prev.id — merge does not return a top-level id field).",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "into_id",
                param_type: "uuid",
                required: true,
                description: "Complete UUID or globally unique 8+ hex prefix of the entity or \
                              note that survives. Entity-name fallback uses the primary namespace.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "from_id",
                param_type: "uuid",
                required: true,
                description: "Complete UUID or globally unique 8+ hex prefix of the entity or \
                              note to merge from. Entity-name fallback uses the primary namespace.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Optional substrate or granular kind hint. Omit to resolve the substrate from into_id.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "strategy",
                param_type: "string",
                required: false,
                description: "Field merge policy: prefer_into (default) | prefer_from | union.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "content_strategy",
                param_type: "string",
                required: false,
                description: "Description/content policy: append (default) | prefer_into | prefer_from.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "dry_run",
                param_type: "boolean",
                required: false,
                description: "If true, return the plan without mutating records or emitting an event: the planned summary with would_merge true, or the safety floor's refusal with would_merge false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "force",
                param_type: "boolean",
                required: false,
                description: "If true, bypass entity merge safety guards; the caller accepts responsibility for the merge.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "reason",
                param_type: "string",
                required: false,
                description: "Optional caller-supplied reason preserved verbatim in the merge audit event.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves and presents search results
    HandlerDef {
        name: "search",
        description: "Hybrid FTS + vector search over live knowledge-graph entities and notes. Each hit carries strategy-local rank_score, rank_score_kind and available component signals; score is a deprecated exact alias of rank_score. Rank scores are ordering values, not probabilities or comparable across queries. Entity exact-title boosts and note salience weighting remain inside the rrf rank score. Note searches default to active lifecycle status; note_status=archived or any provides explicit access, separately from workflow properties.status. Successful MCP note searches report note_status and note_status_dropped beside result, including zero; the count describes distinct gathered notes excluded by status after the other hydration predicates, not a corpus total or a promise of extra Any hits. Raw registry results remain hit arrays. This verb does not accept `include_deleted`; corpora owned by other packs (for example teaching or document corpora with their own search verbs) are disjoint and are not searched here.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: SEARCH_PARAMS,
    },
    // Commissive: commits a typed edge to the graph
    HandlerDef {
        name: "link",
        description: "Create or replace one typed directed edge, or a bounded bulk of edges. Supply the \
                      singleton source_id/target_id/relation fields or links; unknown top-level \
                      fields and unknown fields inside links entries are rejected. A live natural-key \
                      match replaces weight and metadata and returns mutation=updated; a tombstone is \
                      refused unless resurrect=true.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "source_id",
                param_type: "uuid",
                required: false,
                description: "`source` is accepted as an alias for `source_id`; supply only one spelling, even when the values agree. Required in singleton mode. Source node complete UUID or globally \
                              unique 8+ hex prefix. UUID \
                              and prefix lookup apply no namespace filter at all, which is a \
                              wider reach than the caller's visible set; entity-name fallback \
                              uses the primary namespace. Ignored when \
                              links is supplied.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "target_id",
                param_type: "uuid",
                required: false,
                description: "`target` is accepted as an alias for `target_id`; supply only one spelling, even when the values agree. Required in singleton mode. Target node complete UUID or globally \
                              unique 8+ hex prefix. UUID \
                              and prefix lookup apply no namespace filter at all, which is a \
                              wider reach than the caller's visible set; entity-name fallback \
                              uses the primary namespace. Ignored when \
                              links is supplied.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "relation",
                param_type: "string",
                required: false,
                // MAINTENANCE, deliberately kept out of the description: the
                // entity->entity table below is a hand-maintained mirror of
                // `base_entity_endpoint_rules()` in khive-runtime, guarded by a
                // regression test on key rows. Enforcement reads the shared rule data
                // through `base_entity_rule_allows()`, never this text, so the two can
                // drift and only that test will say so. Pack extensions come from
                // `KG_EDGE_RULES` in this crate's `pack.rs`. A crate path and an issue
                // number cannot be acted on by the caller this text is published to.
                description: "`kind` is accepted as an alias for `relation`; supply only one spelling, even when the values agree. Required in singleton mode; ignored when links is supplied. Edge relation (contains | part_of | instance_of | links_to | located_in | extends | variant_of | introduced_by | supersedes | derived_from | precedes | depends_on | enables | implements | competes_with | composed_with | annotates | supports | refutes | owns). \
                    Each relation only accepts specific (source_kind -> target_kind) endpoint pairs; an out-of-allowlist pair between two otherwise-valid endpoints is rejected with InvalidInput, and a missing endpoint returns NotFound — never silently accepted. \
                    Base entity->entity allowlist: \
                    contains: concept->concept, project->project, project->artifact, org->project, org->service. \
                    part_of: concept->concept, project->project, project->org. \
                    instance_of: *->concept (any source kind), service->project. \
                    links_to: document->document. \
                    owns: person->org, org->org. \
                    located_in: concept->concept, org->concept. \
                    extends: concept->concept. variant_of: concept->concept, artifact->artifact. \
                    introduced_by: concept->document, concept->person, concept->org, artifact->document, project->document, service->document, document->person, document->org. \
                    derived_from: artifact->dataset, artifact->document, artifact->project, artifact->artifact, document->document. \
                    precedes: document->document, dataset->dataset, artifact->artifact, service->service, project->project. \
                    depends_on: project->project, service->project, service->service, service->artifact, service->dataset, artifact->project, artifact->service, document->document. \
                    enables: concept->concept, service->concept, dataset->concept. \
                    implements: project->concept, service->concept, artifact->concept. \
                    competes_with (symmetric): concept<->concept, project<->project, service<->service, org<->org. \
                    composed_with (symmetric): concept<->concept, project<->project. \
                    supersedes: concept->concept, document->document, artifact->artifact, service->service, dataset->dataset, note->note (same-substrate only). \
                    supports / refutes: concept->concept, document->concept, dataset->concept, artifact->concept (evidence -> claim), note->note (same-substrate only). \
                    annotates: note -> {entity, note, edge, event} — the only relation permitting a note source paired with ANY target substrate (supersedes/supports/refutes also permit a note source, but only same-substrate: a note source there requires a note target too). \
                    The `kg` pack additionally allows (pack rules are additive only): part_of/instance_of person->org, part_of/instance_of person->project, depends_on/enables/contains/part_of/precedes org->org, precedes decision-note->decision-note. \
                    Other loaded packs may add further pairs (e.g. `gtd` allows depends_on task-note->task-note; `formal` allows typed depends_on between theorem/definition/axiom/structure/instance/goal entity_types) — pack rules only ever add allowed pairs, never remove one listed here.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "weight",
                param_type: "number",
                required: false,
                description: "Singleton edge weight 0.0–1.0 (default 1.0). 1.0=definitional, \
                              0.7-0.9=strong, 0.4-0.6=plausible. Ignored when links is supplied.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "metadata",
                param_type: "object",
                required: false,
                description: "Singleton edge metadata. Metadata is returned by get(id=<edge UUID>); \
                              neighbors does not currently project edge metadata. Ignored when \
                              links is supplied; use each bulk entry's metadata instead.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "dependency_kind",
                param_type: "string",
                required: false,
                description: "Singleton convenience field for metadata.dependency_kind on \
                              depends_on edges: build | runtime | data | artifact | tooling | \
                              normative. An existing metadata.dependency_kind wins. Ignored when \
                              links is supplied; each bulk entry accepts the same field.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "resurrect",
                param_type: "boolean",
                required: false,
                description: "Allow this singleton link to restore an existing soft-deleted \
                              natural-key edge (default false). Explicit restoration returns \
                              mutation=resurrected. Each bulk entry accepts the same field.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "verbose",
                param_type: "boolean",
                required: false,
                description: "Bulk mode only. When true, include successfully written edges and \
                              each row's mutation (created | updated | resurrected) in an edges \
                              array; default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "links",
                param_type: "array of object",
                required: false,
                description: "Bulk edge creation, capped at 1000 entries. Each entry requires \
                              source_id, target_id, and relation, and accepts optional weight, \
                              metadata, dependency_kind, and resurrect. Unknown entry fields are rejected. \
                              When supplied, singleton edge fields are ignored.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "atomic",
                param_type: "boolean",
                required: false,
                description: "Bulk mode only. When true (default), all entries succeed or none \
                              are written. When false, entries are attempted individually and \
                              per-entry errors are collected in the response.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves immediate graph neighbors
    HandlerDef {
        name: "neighbors",
        description: "Immediate graph neighbors. For an anchor that is not a memory row, a call \
                      with no explicit `limit` returns a bare array of hits. An explicit limit \
                      returns a `neighbors` page with `requested_limit`, `effective_limit`, \
                      `limit_clamped`, and `next_after`. A call anchored on a memory row always \
                      returns the object shape, with `next_after` null when no limit is given, \
                      and carries `hidden_incoming_edges` once at the top: `{total, by_relation}` \
                      counting the incoming memory edges stored in namespaces the caller cannot \
                      read, with no endpoint id, namespace or content; `by_relation` lists each \
                      relation of the filter, or with no filter each relation above zero, and \
                      the count is 0 for direction `outgoing`. \
                      Each record hit carries origin_id for the queried node, edge_id, relation, \
                      weight, and the neighbor's id, kind and name; include_entity_type=true adds \
                      entity_type when the neighbor has one. This verb does not accept \
                      `include_deleted`.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Complete UUID, unique 8+ hex prefix, entity name, or an alias one \
                              entity holds, of the node whose neighbors to return. An alias \
                              matches case-sensitively, as `resolve` does; one held by two or \
                              more entities is refused, naming them. Prefix, name and alias \
                              resolution search the caller's primary namespace.",
                resolution_mode: IdResolutionMode::PrefixScopedToPrimary,
            },
            ParamDef {
                name: "direction",
                param_type: "string",
                required: false,
                description: "Edge direction: \"outgoing\" | \"incoming\" | \"both\" (default \"both\").",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "relations",
                param_type: "array of string",
                required: false,
                description: "Filter to these relation types only.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "min_weight",
                param_type: "number",
                required: false,
                description: "Minimum edge weight for returned neighbors (0.0–1.0). Edges below this threshold are excluded.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Maximum neighbors to return (default: all for compatibility). Explicit values are capped at 1000 and report requested_limit, effective_limit, and limit_clamped.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "after",
                param_type: "string",
                required: false,
                description: "Opaque cursor from a prior limited response. Pass an empty string to start a cursor walk; requires an explicit limit. Results continue in weight-descending, neighbor-id-ascending, edge-id-ascending order. A capped scan can return an encrypted continuation even with no visible neighbors. Reuse the same query, limit, projection and caller/read scope. Encrypted cursors last only for the issuing process and runtime binding; neighbor_cursor_unavailable after a restart or deploy means list again from the start without after. Visible JSON cursors remain accepted.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "neighbor_kinds",
                param_type: "array of string",
                required: false,
                description: "Filter neighbors to these entity or note kinds before the limit is applied.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "projection",
                param_type: "string",
                required: false,
                description: "Neighbor response shape: edge (origin_id, source_id, target_id, edge_id, relation, weight), summary (origin_id, id, edge_id, relation, weight, name, kind, entity_type), record (default: the summary fields plus the stored source_id and target_id of the edge), or full (the record fields plus the neighbor's properties, description and content and the edge's metadata as edge_metadata, each null when absent; a note neighbor's content is its stored content as get returns it, and its source is the one in its properties; an entity has no content and a note no description; a note neighbor in another visible namespace has null properties and content, since notes are read in the caller's own namespace).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_entity_type",
                param_type: "boolean",
                required: false,
                description: "If true, each hit carries entity_type when the neighbor has one. Default false.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves multi-hop traversal results
    HandlerDef {
        name: "traverse",
        description: "Bounded multi-hop BFS traversal over live nodes and edges, returning one path per distinct root. \
                      At most 100 roots, depth 10, 1,000 non-root results per root, 100,000 \
                      adjacency rows, and five seconds of storage expansion per request; \
                      over-budget calls fail without partial paths. Entity and note nodes \
                      both include name/kind; note names use the same fallback as \
                      `neighbors` when no explicit name is stored. This verb does not accept \
                      `include_deleted`.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "ids",
                param_type: "array of uuid",
                required: true,
                description: "Starting node complete UUIDs, unique 8+ hex prefixes, or entity \
                              names (maximum 100; aliases resolving to the same UUID are \
                              de-duplicated). Prefix and name resolution search the caller's \
                              primary namespace. `roots` and `start_ids` remain accepted aliases for `ids`.",
                resolution_mode: IdResolutionMode::PrefixScopedToPrimary,
            },
            ParamDef {
                name: "max_depth",
                param_type: "integer",
                required: false,
                description: "Maximum traversal depth (default 3, maximum 10).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "relations",
                param_type: "array of string",
                required: false,
                description: "Restrict traversal to these relation types.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "direction",
                param_type: "string",
                required: false,
                description: "out|outgoing|in|incoming|both (default both).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "min_weight",
                param_type: "number",
                required: false,
                description: "Minimum edge weight (finite, 0.0–1.0).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Maximum non-root first-visit nodes per root (default 100, maximum 1000).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_roots",
                param_type: "boolean",
                required: false,
                description: "Include each root as a depth-0 path node (default true; roots do not consume limit).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_properties",
                param_type: "boolean",
                required: false,
                description: "Include entity properties on enriched path nodes (default false).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: entity-anchored graph context in one call (ADR-089)
    HandlerDef {
        name: "context",
        description: "Entity-anchored live graph context: resolve anchors from `query` and/or \
                      `entity_ids`, expand 1-2 hops with neighbors_with_query, and assemble \
                      a budgeted, deterministically-ordered response. A neighbor that several \
                      anchors reach is listed under each of them. `direction` defaults to \
                      \"both\" here (unlike `neighbors`, which defaults to \"outgoing\"). At \
                      least one of `query`/`entity_ids` is required. One embedding inference \
                      when `query` is used; zero for a pure `entity_ids` call. This verb does not \
                      accept `include_deleted`.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "query",
                param_type: "string",
                required: false,
                description: "Semantic anchor selection via hybrid search over entities; also \
                              contributes anchors alongside entity_ids (duplicates collapse). \
                              At least one of query/entity_ids is required.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "entity_ids",
                param_type: "array of string",
                required: false,
                description: "Explicit anchor UUIDs, short prefixes, or slugs. Honored in \
                              full — never clamped by `limit`. At least one of \
                              query/entity_ids is required.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "hops",
                param_type: "integer",
                required: false,
                description: "Expansion depth, clamped 0..=2 (default 1). 0 = anchors only, \
                              no neighbor expansion.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "budget",
                param_type: "integer",
                required: false,
                description: "Output budget in Unicode scalar values of compact JSON per \
                              record, clamped 256..=65536 (default 4096). Governs response \
                              size, not expansion work.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "relations",
                param_type: "array of string",
                required: false,
                description: "Edge-relation filter applied during expansion (default: all).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "direction",
                param_type: "string",
                required: false,
                description: "Edge direction during expansion: \"outgoing\" | \"incoming\" | \
                              \"both\" (default \"both\", which differs from `neighbors`, \
                              whose default is \"outgoing\").",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Max anchors taken from the `query` search leg, clamped 1..=20 \
                              (default 5). Does not clamp explicit entity_ids. An explicit \
                              value reports requested_limit, effective_limit, and limit_clamped.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "fanout",
                param_type: "integer",
                required: false,
                description: "Max neighbors returned per expanded node per hop, clamped \
                              1..=50 (default 10). Work bound: anchors × (fanout + fanout²).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves pattern-matched results
    HandlerDef {
        name: "query",
        description: "GQL or SPARQL pattern matching (read-only). GQL pages are deterministically ordered; when `has_more` is true, repeat the query with SKIP set to `next_offset`. Write-shaped input (SPARQL INSERT/DELETE/LOAD/WITH…DELETE, GQL/Cypher CREATE/DELETE/DETACH DELETE/SET/MERGE) is rejected; use create, update, link, merge, delete to mutate the graph. When a traversal mixes fixed-length and variable-length chains, split it into separate query() calls.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "query",
                param_type: "string",
                required: true,
                description: "GQL or SPARQL pattern query string over the live graph (read-only); this verb does not accept `include_deleted`. GQL supports terminal `SKIP n [LIMIT m]` paging; use the returned `next_offset` as the next SKIP while `has_more` is true. SPARQL OFFSET is not supported. Write-shaped forms are rejected with an actionable error naming the mutation verbs to use instead. Mixed fixed-length plus variable-length traversals are not compiled in one call; split them into separate query() calls.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "page_size",
                param_type: "integer",
                required: false,
                description: "Maximum rows in this result page (minimum 1, default 500, \
                              clamped to the hard cap 10 000). Mutually exclusive with \
                              deprecated `limit`. Query-text LIMIT composes as the smaller bound.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Deprecated alias for `page_size`; mutually exclusive with \
                              `page_size`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Commissive: commits a proposal to the namespace event log
    HandlerDef {
        name: "propose",
        description: "Create an event-sourced change proposal. Returns {id, full_id, parent_id, status, proposer, title}; \
                       chain review/withdraw with $prev.id (not $prev.proposal_id), and reuse \
                       $prev.full_id as parent_id in a subsequent proposal request. \
                       Note: the changeset field contains nested objects and cannot be expressed in \
                       function-call DSL form — use JSON form instead: \
                       request(ops=\"[{\\\"tool\\\":\\\"propose\\\",\\\"args\\\":{...}}]\").",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "title",
                param_type: "string",
                required: true,
                description: "Short title for the proposal (must be non-empty).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "description",
                param_type: "string",
                required: true,
                description: "Full description explaining the proposed change (must be non-empty).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "changeset",
                param_type: "object",
                required: true,
                description: "Proposed changes. Discriminated by 'kind' field. \
                    Every identifier below must be a full UUID; short prefixes are rejected because resolution could miss, be ambiguous, or change the proposal's stable intent. \
                    Variants (all fields are structured objects, not JSON strings): \
                    add_entity — {kind: \"add_entity\", entity: {kind: <entity-kind>, name: <string>, description?: <string>, properties?: <object>, tags?: [<string>]}}; \
                    update_entity — {kind: \"update_entity\", id: <full UUID>, patch: {name?: <string>, description?: <string|null>, properties?: <object>, tags?: [<string>]}}; \
                    add_edge — {kind: \"add_edge\", source: <full UUID>, target: <full UUID>, relation: <EdgeRelation>, weight?: <float>, metadata?: <object>}: metadata is checked and stored as link checks and stores it; \
                    retire_edge — {kind: \"retire_edge\", source: <full UUID>, target: <full UUID>, relation: <EdgeRelation>}: soft-deletes the live edge with that key, which restore brings back; \
                    supersede_edge — {kind: \"supersede_edge\", old: {source, target, relation}, new: {source, target, relation, weight?, metadata?}}: retires old and adds new in one unit, both or neither; \
                    add_note — {kind: \"add_note\", note: {kind: <note-kind>, content: <string>, name?: <string>, properties?: <object>}}; \
                    merge_entities — {kind: \"merge_entities\", into: <full UUID>, from: <full UUID>}; \
                    supersede_entity — {kind: \"supersede_entity\", old: <full UUID>, new: <full UUID>}; \
                    compound — {kind: \"compound\", steps: [<changeset>]}: one step only for now; a compound with more than one step, at any depth, is refused until multi-step compounds apply atomically.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "reviewers",
                param_type: "array of string",
                required: false,
                description: "Actor IDs requested as reviewers. Default: empty list.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "expiry",
                param_type: "integer",
                required: false,
                description: "Expiry timestamp in microseconds since epoch. Omit for no expiry.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "parent_id",
                param_type: "uuid",
                required: false,
                description: "Full UUID of a parent proposal this supersedes or extends. A short prefix would require proposal-namespace resolution and is rejected because ancestry is an explicit stable reference.",
                resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
            },
        ],
    },
    // Declaration: approves/rejects/comments on a proposal
    HandlerDef {
        name: "review",
        description: "Approve, reject, comment, or request changes on a proposal",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Complete UUID or unique 8+ hex prefix of the proposal to review. \
                              Prefix resolution searches open proposals in the caller's primary \
                              namespace.",
                resolution_mode: IdResolutionMode::FullAndPrefixScopedToPrimary,
            },
            ParamDef {
                name: "decision",
                param_type: "string",
                required: true,
                description: "Review outcome: \"approve\" | \"reject\" | \"comment\" | \"request_changes\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "comment",
                param_type: "string",
                required: false,
                description: "Optional reviewer comment attached to the review event.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Commissive: rescinds an open proposal
    HandlerDef {
        name: "withdraw",
        description: "Withdraw an open proposal (proposer-only)",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Complete UUID or unique 8+ hex prefix of the open proposal to \
                              withdraw. Prefix resolution searches open proposals in the caller's \
                              primary namespace.",
                resolution_mode: IdResolutionMode::FullAndPrefixScopedToPrimary,
            },
            ParamDef {
                name: "rationale",
                param_type: "string",
                required: false,
                description: "Optional reason for withdrawing the proposal.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: deterministic natural-language reference resolution
    // (unified-verb draft ADR, Slice 1). Read-only — never mutates, never
    // executes a plan; `ask` (a later slice) is the write-planning entrance.
    HandlerDef {
        name: "resolve",
        description: "Resolve natural-language references to live ids. This verb does not accept `include_deleted`. Each ref in \
                       `refs` is resolved through, in order: (1) id-string \
                       passthrough (UUID / 8+ hex prefix) via the by-ID path; \
                       Entity ids only: note, edge, and event ids return \
                       NotFound here; use `get` for auto-detection. (2) this \
                       actor's recently-referenced ring; (3) an exact, \
                       case-sensitive match on an entity's name or on an alias it \
                       holds, which resolves deterministically regardless of search \
                       rank (one matching entity -> Resolved, carrying `matched_alias` \
                       when the match was through an alias; several matching entities \
                       -> Ambiguous over exactly that set; an entity matching by name \
                       and alias counts once); (4) hybrid search over \
                       the namespace, discarding vector hits with raw cosine similarity \
                       below 0.3 before RRF fusion. A merged entity id resolves to the live kept \
                       id with an ordered `redirected_from` chain after an effective-id Gate check; \
                       cycles and excessive chains fail with distinct errors. Returns one of Resolved{id,confidence} | \
                       Ambiguous{candidates} | NotFound per ref — never a silent \
                       pick among close candidates. For a non-exact ref that \
                       stays ambiguous, `candidates` is a bounded sample capped \
                       at `limit` (raise `limit` to surface deeper-ranked \
                       matches); an exact-name match is an identity and is \
                       exempt from that bound. Read-only: performs no mutation.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "refs",
                param_type: "array of string",
                required: true,
                description: "Natural-language references to resolve (e.g. \
                              \"the old record\", a UUID, a short hex prefix, \
                              or an exact entity name or alias).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "kind",
                param_type: "string",
                required: false,
                description: "Restrict the exact-name (stage 3) and \
                              hybrid-search (stage 4) stages to an entity kind \
                              (e.g. \"concept\", \"project\"). Has no effect on \
                              the id-string or ring stages.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Max candidates in a non-exact ref's Ambiguous \
                              payload from the hybrid-search fallback; raise it \
                              to surface deeper-ranked matches. An exact-name \
                              match resolves to a single id and ignores this \
                              bound. Default 5, max 20.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: reports the caller's own resolved identity
    HandlerDef {
        name: "whoami",
        description: "Report the caller's identity as the runtime already resolved it for \
                      this request: actor_id, actor_kind, whether the actor is the \
                      unattributed/anonymous fallback, the write namespace, and the \
                      read-visible namespace set. Also returns build.version and \
                      build.revision from the serving process's compile-time metadata, \
                      without database diagnostics or a checkpoint probe. Never returns \
                      tokens or credentials.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    // Assertive: the secret gate's verdict for a note body, without a write
    HandlerDef {
        name: "scan",
        description: "Report whether the secret gate would refuse a note body, without writing \
                      anything: would_refuse, the detector that fired, its trigger word, the \
                      masked candidate (first6...N), the field it sat in (note.content, \
                      note.name, note.properties), the exact refusal message a write would \
                      return, and a masked preview of content and name. Runs the same checks \
                      in the same order as a note write. Stores nothing and emits no event.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "content",
                param_type: "string",
                required: true,
                description: "Note body to scan, exactly as it would be written.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "name",
                param_type: "string",
                required: false,
                description: "Note name to scan alongside the body.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "properties",
                param_type: "object",
                required: false,
                description: "Properties object to scan; every string leaf is checked.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: reader/writer contention, edge-integrity, and WAL diagnostics.
    HandlerDef {
        name: "db_diagnostics",
        description: "Report reader- and writer-contention, graph-edge integrity, and WAL/checkpoint \
                      diagnostics for every already-open database, or for the one serving \
                      backend=<name>. Root fields describe the first inspected file (main unless \
                      backend selects another); `databases` has one canonical-file entry with \
                      backend_names, path, diagnostics, and error for each inspected backend. \
                      All backends share the request's read deadline, which the daemon sets \
                      from its own configuration: when it arrives, the backends already \
                      inspected are returned, each remaining backend's error starts with \
                      `not inspected: request deadline`, and `complete` is false; `complete` is \
                      true when every selected backend was reached. Per backend: reader admission \
                      capacity/availability, pooled reader checkouts, \
                      separately attributed request/infrastructure standalone reader opens, \
                      reader checkout timeouts, active/peak/completed pooled checkouts and maximum \
                      completed hold time; aggregate and class-specific pooled/standalone/writer-task \
                      writer acquisitions, finite-wait pool timeouts, writer-task request failures and \
                      their unknown-side-effects subset, pool-scoped search_mechanism counters \
                      (coordinator dispatches by backend and requested kind, plus post-fusion \
                      note candidate hydration rows), swallowed best-effort audit \
                      append failures, additive audit-batch flush-failure/degraded-row/degraded \
                      counters (present once a runtime audit-batch control is wired; \
                      unavailable with a reason otherwise), build identity, duplicate edge-ID \
                      and list-ledger counts, \
                      graph_edges_rows across all namespaces including soft-deleted rows, and \
                      graph_edges_seq_rows across the insertion ledger, whose rows survive hard deletion. \
                      graph_edges_seq_minus_graph_edges and graph_edges_seq_relationship make the \
                      expected non-negative ledger delta explicit; a negative delta is unexpected \
                      unless the report also flags the pre-V14 duplicate-edge state, which is \
                      classified as ledger_behind_pre_v14_duplicate_edge_state. \
                      live_entities_carrying_merged_into counts live entity rows that still carry \
                      merge provenance, the state an earlier restore left behind; restore names \
                      such a row as live_merged_entity. \
                      A bounded dbstat size composition reports per-table/per-index pages and \
                      row, index, FTS, vector, mixed row-and-embedding, and internal byte totals; \
                      it runs only when the same read snapshot has at most 8192 pages AND \
                      32 MiB. Larger snapshots have no composition and size_composition_error \
                      names the observed footprint and limits. These are footprint limits, \
                      not a latency guarantee. size_composition=false skips the walk regardless \
                      of size. page_accounting (page_size_bytes, \
                      page_count, freelist_pages) is three pragma reads and is always reported. \
                      WAL checkpoint counters, a PASSIVE \
                      checkpoint probe, the -wal sidecar file size, and an explicitly qualified \
                      WAL-pin holder census reconciled with a bounded read-only sidecar pass. The \
                      checkpoint probe issues a real PRAGMA wal_checkpoint(PASSIVE), which \
                      backfills WAL frames into the main database on the happy path — that \
                      is ordinary checkpoint I/O, never a TRUNCATE escalation, and it never \
                      creates a missing database file or perturbs the reported counters. \
                      code_map_vfs reports process-wide quarantine_occupancy, quarantine_cap, \
                      registrations, and registration_cap, sampled independently under each \
                      ledger mutex. This observe-only diagnostics block has no stability \
                      contract and may change.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "backend",
                param_type: "string",
                required: false,
                description: "Inspect only the opened database serving this backend name. An \
                              unknown or not-yet-opened name is invalid_input listing the opened \
                              backends.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "size_composition",
                param_type: "boolean",
                required: false,
                description: "Defaults true. Composition is collected only for snapshots of at \
                              most 8192 pages AND 32 MiB; larger snapshots carry an explicit \
                              size_composition_error. false skips the dbstat walk regardless of \
                              size. page_accounting is still reported.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: verb discovery (ue-help-introspection H5)
    HandlerDef {
        name: "verbs",
        description: "List all MCP-callable verbs registered on this server. \
                       Internal subhandlers are excluded. \
                       Pass category=<name> to filter by illocutionary category \
                       (Assertive | Commissive | Declaration | Directive). \
                       Pass pack=<name> to filter by pack.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "category",
                param_type: "string",
                required: false,
                description: "Filter by illocutionary category: Assertive | Commissive | Declaration | Directive.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "pack",
                param_type: "string",
                required: false,
                description: "Filter by pack name (e.g. \"kg\", \"gtd\", \"memory\", \"brain\", \"comm\", \"schedule\").",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
];

#[cfg(test)]
#[path = "handler_defs_tests.rs"]
mod tests;
