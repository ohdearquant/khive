//! GTD pack vocabulary: handler definitions, edge rules, note kind specs, and schema plan.

use khive_runtime::{NoteKindSpec, NoteLifecycleSpec, PackPostgresMigration};
use khive_types::{
    EdgeEndpointRule, EdgeRelation, EndpointKind, HandlerDef, IdResolutionMode, ParamDef,
    VerbCategory, Visibility,
};

const DUPLICATE_OF_PARAM: ParamDef = ParamDef {
    name: "duplicate_of",
    param_type: "uuid",
    required: false,
    description: "Full UUID or unique 8+ hex prefix of the kept task. Only valid with status=cancelled; any live task status is accepted. Stores properties.duplicate_of; no cycle check.",
    resolution_mode: IdResolutionMode::UnscopedById,
};

const IGNORE_DEPENDENCIES_PARAM: ParamDef = ParamDef {
    name: "ignore_dependencies",
    param_type: "boolean",
    required: false,
    description: "Default false. Explicit true permits completion to done despite \
                  blocked or broken dependencies, including cancelled, deleted, missing \
                  or invalid blockers. Other lifecycle validation still applies. \
                  Cancellation and nonterminal moves do not require this argument.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const PAGED_PARAM: ParamDef = ParamDef {
    name: "paged",
    param_type: "boolean",
    required: false,
    description: "Return items, has_more and next_offset on every page, including an empty terminal page. next_offset is null at the end. Advance with the same filters and order. Tasks can move between calls.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const INCLUDE_TOTAL_PARAM: ParamDef = ParamDef {
    name: "include_total",
    param_type: "boolean",
    required: false,
    description: "With paged=true, add the number of eligible tasks before offset and limit from the same selection. Counting can require visiting all matches.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

/// GTD opts task notes into `depends_on` between tasks. The base contract keeps
/// `depends_on` as entity→entity for KG semantics; this rule additively extends
/// it to task→task so blockers are graph-traversable.
pub(crate) static GTD_EDGE_RULES: [EdgeEndpointRule; 1] = [EdgeEndpointRule {
    relation: EdgeRelation::DependsOn,
    source: EndpointKind::NoteOfKind("task"),
    target: EndpointKind::NoteOfKind("task"),
}];

/// Lifecycle declaration for the `task` note kind.
///
/// The lifecycle field is named `kind_status` (not `properties["status"]`) to
/// avoid the semantic collision with `Note.status` (NoteStatus visibility).
///
/// Phase 1: this spec is declared and collected by the runtime for introspection
/// and documentation. The `task` note kind currently stores lifecycle state in
/// `properties["status"]` (status quo); Phase 2 will migrate to a first-class
/// `kind_status` column once the runtime enforcement layer is in place (c11/c12).
pub(crate) static GTD_NOTE_KIND_SPECS: [NoteKindSpec; 1] = [NoteKindSpec {
    kind: "task",
    aliases: &["todo", "issue"],
    lifecycle: NoteLifecycleSpec {
        // Lifecycle field name must NOT be "status" to avoid collision
        // with NoteStatus. The canonical name is "kind_status".
        field: "kind_status",
        initial: "inbox",
        terminal: &["done", "cancelled"],
        transitions: &[
            ("inbox", "next"),
            ("inbox", "waiting"),
            ("inbox", "someday"),
            ("inbox", "active"),
            ("inbox", "done"),
            ("inbox", "cancelled"),
            ("next", "active"),
            ("next", "waiting"),
            ("next", "someday"),
            ("next", "done"),
            ("next", "cancelled"),
            ("active", "next"),
            ("active", "waiting"),
            ("active", "someday"),
            ("active", "done"),
            ("active", "cancelled"),
            ("waiting", "next"),
            ("waiting", "active"),
            ("waiting", "someday"),
            ("waiting", "done"),
            ("waiting", "cancelled"),
            ("someday", "next"),
            ("someday", "active"),
            ("someday", "done"),
            ("someday", "cancelled"),
            // done and cancelled are terminal — no outgoing transitions.
        ],
    },
}];

/// Pack-auxiliary schema for GTD lifecycle audit.
///
/// `gtd_lifecycle_audit` receives best-effort rows for transitions, completions
/// and canonical same-status annotations, and mandatory entries for applied repairs.
/// Bare assertions write nothing. The table is idempotent (`CREATE TABLE IF NOT EXISTS`) and is NOT part of the
/// core versioned migration chain.
///
/// Every statement must be idempotent so the generic boot applier can call them
/// on any database (fresh or pre-existing) without error. The fresh-table DDL
/// includes `namespace`. Older databases that already have
/// `gtd_lifecycle_audit` without that column are upgraded by the guarded
/// `ensure_audit_schema` path in `handlers.rs` (`PRAGMA table_info` check
/// followed by `ALTER TABLE ... ADD COLUMN namespace` only when missing).
pub(crate) static GTD_SCHEMA_PLAN_STMTS: [&str; 2] = [
    khive_runtime::sql!("task-lifecycle-audit-ddl"),
    khive_runtime::sql!("task-lifecycle-audit-note-index"),
];

/// Forward-only Postgres migrations creating the GTD pack's current end state.
pub(crate) static GTD_POSTGRES_MIGRATIONS: [PackPostgresMigration; 1] = [PackPostgresMigration {
    version: 1,
    name: "lifecycle_audit",
    text: include_str!("../sql/postgres/001-lifecycle-audit.pgsql"),
}];

/// Illocutionary classification (Searle 1976):
///   Directive  — attempts to get hearer to do something
///   Assertive  — retrieves/presents state of affairs
///   Declaration — changes institutional status by fiat
pub(crate) static GTD_HANDLERS: [HandlerDef; 9] = [
    HandlerDef {
        name: "gtd.census",
        description: "Count live task created_at and archived_at values by numeric magnitude in the visible namespaces. Reports null, nonnumeric, zero, 10/13/16-digit magnitude, and other buckets. Magnitude does not establish timestamp units; the raw greater-than count is NOT temporal ordering. Optional candidates expose bounded structural anomalies as exact JSON source text evidence. Read-only: no repair or conversion; candidate output is bounded but may scan the scoped population.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "include_candidates",
                param_type: "boolean",
                required: false,
                description: "Default false preserves the aggregate-only response. True adds live tasks whose created_at or updated_at is outside the magnitude_16_digits bucket used by current task writers. archived_at is evidence only and cannot qualify a candidate by itself. Evidence fields contain JSON source text, with null for an absent status or archived_at member; no timestamp units are inferred.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Candidate page size, default 100, range 1..=200. Requires include_candidates=true; null is rejected. Bounds returned candidates, not rows examined.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "cursor",
                param_type: "object",
                required: false,
                description: "Resume after {namespace, id} in namespace then UUID order. Use next_cursor from the preceding page with the same scope. The namespace must be visible and id a canonical lowercase dashed full UUID. Requires include_candidates=true; null and unknown fields are rejected.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "gtd.counts",
        description: "Count one assignee's live tasks by status without returning task bodies. Always returns assignee, by_status with an entry for every task status (zero included), open (sum over non-terminal statuses) and total (sum over all statuses). A task whose stored status is absent or non-text counts as inbox, exactly as gtd.tasks reads it. Same visible namespaces as gtd.tasks; deleted tasks are not counted. Optional tag adds {name, open, rows, truncated}: open counts the assignee's open tasks carrying exactly that tag, rows lists them with only id, title, status, priority and updated_at (priority p0..p3 then other priorities, oldest updated_at first, at most limit), and truncated is true exactly when open exceeds the rows returned. No descriptions or properties are returned. Read-only; counts are aggregate queries and never load task rows.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef {
                name: "assignee",
                param_type: "string",
                required: true,
                description: "Actor whose tasks are counted; exact match on the stored assignee, as in gtd.tasks.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tag",
                param_type: "string",
                required: false,
                description: "Exact tag such as session:oss-reviews; empty string is rejected. Adds the tag block with the assignee's open tasks carrying exactly this tag, matched as gtd.tasks(tags=[...]) matches a tag.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Maximum tag rows, default 50, range 1..=200; values outside the range are rejected, not clamped. Only used when tag is given.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_revisit",
                param_type: "boolean",
                required: false,
                description: "Add revisit counts with and without a valid date for waiting and someday, using the same snapshot and scope as the status counts.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    HandlerDef {
        name: "gtd.repair",
        description: "Explicitly repair task timestamps or a noncanonical text status by full UUID and exact observed JSON source. Dry-run by default; apply=true commits each accepted row with its audit independently. Preserves first originals and never infers timestamp units. Status may become only done or cancelled; ordinary statuses use gtd.transition or gtd.complete. By-ID repair is namespace-agnostic.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "items",
                param_type: "array of object",
                required: true,
                description: "1..=100 distinct rows: {id: canonical full UUID, changes: {field: {observed, value}}}. Fields: created_at/updated_at require i64 values and exact census raw source strings; status requires done/cancelled and its exact stored_status source. Only noncanonical text status is eligible. Missing status source is JSON null; explicit JSON null is the string null. First originals/time/actor remain in properties.gtd_repair.originals; gtd_repair.last describes the latest repair. Unknown fields and stale observations refuse the row without writes.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "apply",
                param_type: "boolean",
                required: false,
                description: "Default false returns per-row stored/proposed values and acceptance/refusal without writes. True applies accepted rows in independent transactions with mandatory gtd_lifecycle_audit records. Storage errors stop the call; earlier row commits can remain. Unrequested timestamps and archived_at are preserved.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Directive: directs an actor to perform work
    HandlerDef {
        name: "gtd.assign",
        description: "Create a GTD task (note with kind=task)",
        visibility: Visibility::Verb,
        category: VerbCategory::Directive,
        params: &[
            ParamDef {
                name: "title",
                param_type: "string",
                required: true,
                description: "Task title.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "idempotency_key",
                param_type: "string",
                required: false,
                description: "Optional key scoped to the caller's namespace. An identical replay returns the original task with `replayed=true`; different content under the same key is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "description",
                param_type: "string",
                required: false,
                description: "Task body. Stored as properties.description and mirrored into the task's content; read back on the task record and by gtd.tasks/gtd.next. `content` is accepted as an alias for `description`; supplying both is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "status",
                param_type: "string",
                required: false,
                description: "Initial status: inbox | next | waiting | someday | active (default inbox). \
                               Canonical values also accepted as aliases: todo=inbox, in_progress=active, \
                               blocked=waiting, later=someday, finished=done.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "priority",
                param_type: "string",
                required: false,
                description: "Priority: p0 | p1 | p2 | p3 (default p2).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "assignee",
                param_type: "string",
                required: false,
                description: "Assignee identifier. `to` is accepted as an alias for `assignee`. Supplying both is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "due",
                param_type: "string",
                required: false,
                description: "Due date (ISO-8601). A date-only value is anchored to the earliest \
                              instant of that local date in `timezone`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "timezone",
                param_type: "string",
                required: false,
                description: "IANA zone name (e.g. \"America/New_York\") the date-only `due` is \
                              anchored in. Defaults to the server's configured display timezone. \
                              The zone actually used is echoed back as `due_timezone`.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "revisit_at",
                param_type: "string",
                required: false,
                description: "A timezone-bearing RFC 3339 revisit instant for a task assigned to waiting or someday. It is stored separately from due.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "depends_on",
                param_type: "array of uuid",
                required: false,
                description: "Complete UUIDs or unique 8+ hex prefixes of blocking task notes. \
                              Prefix resolution searches the caller's primary namespace, and \
                              each resolved record must be a task in that namespace.",
                resolution_mode: IdResolutionMode::FullAndPrefixScopedToPrimary,
            },
            ParamDef {
                name: "context_entity_id",
                param_type: "uuid",
                required: false,
                description: "Full UUID of the KG entity this task concerns. A short prefix would require primary-namespace resolution and is rejected because this field stores an explicit stable reference.",
                resolution_mode: IdResolutionMode::FullUuidOnlyScopedToPrimary,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Tag list.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "properties",
                param_type: "object",
                required: false,
                description: "Further task properties, written with the task in one transaction. A field this verb takes as a parameter (description, assignee, priority, status, due, revisit_at, timezone, depends_on, context_entity_id, tags) is refused here, and so is a reserved key. With idempotency_key, a replay must carry the same values for these properties.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Assertive: retrieves actionable tasks
    HandlerDef {
        name: "gtd.next",
        description: "List actionable tasks (status=next or active) by priority",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            PAGED_PARAM,
            INCLUDE_TOTAL_PARAM,
            ParamDef {
                name: "fields",
                param_type: "array of string",
                required: false,
                description: "Optional nonempty, case-sensitive field list: id, full_id, kind, title, status, priority, assignee, due, due_timezone, context_entity_id, namespace, created_at, updated_at, properties, dependency_state, actionable, blocked_by, tags, depends_on, completed_at, result, duplicate_of. Omitted or null keeps default fields. Duplicate names collapse; unknown names refuse before retrieval. Projection changes canonical rows and chain values only; page metadata stays unchanged. Missing optional values are null. tags, depends_on, completed_at, result and duplicate_of may read stored properties; a top-level value including null takes precedence.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                // khive #744 raised this cap as silent; khive #2679 added the signal.
                description: "Maximum tasks to return (default 10). A `limit` above 200 is \
                              capped to 200; when that happens the response becomes an \
                              object carrying `requested_limit`, `effective_limit`, and \
                              `limit_clamped: true`. With paged=true the same clamp report is included alongside the page fields.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "assignee",
                param_type: "string",
                required: false,
                description: "Filter to this assignee.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "include_blocked",
                param_type: "boolean",
                required: false,
                description: "Include status=next/active tasks that are blocked. Returned tasks carry actionable, dependency_state, and blocked_by diagnostics (default false).",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "offset",
                param_type: "integer",
                required: false,
                description: "Starting position (default 0) in the priority-ordered eligible tasks. Requires paged=true. Pass the preceding page's next_offset.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Declaration: declares a task done or cancelled
    HandlerDef {
        name: "gtd.complete",
        description: "Mark a task done (or cancelled) with an optional result note. Done requires \
                      ready dependencies unless ignore_dependencies=true is explicit; cancellation \
                      remains available while dependencies are unresolved.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            DUPLICATE_OF_PARAM,
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                // MAINTENANCE, deliberately kept out of the description: ADR-007.
                description: "Full UUID or unique 8+ hex prefix of the task to complete. \
                              By-ID resolution is namespace-agnostic.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "result",
                param_type: "string",
                required: false,
                description: "Optional result or completion note. `note` is accepted as an alias for `result`; supplying both is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "status",
                param_type: "string",
                required: false,
                description: "Terminal status: \"done\" (default) or \"cancelled\".",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            IGNORE_DEPENDENCIES_PARAM,
        ],
    },
    // Assertive: retrieves filtered task listing
    // MAINTENANCE, deliberately kept out of the description: the `filter_excluded`
    // signal and the default-filter rule are khive #96.
    HandlerDef {
        name: "gtd.tasks",
        description: "List tasks filtered by status, assignee, priority, tags, context and duplicate reference. DEFAULT (no `duplicate_of` or `status` \
                       given): includes canonical open states and the legacy missing/non-text \
                       inbox fallback; excludes terminal and unrecognized stored statuses so the default \
                       listing shows only active work. Pass status=\"done\" or \
                       status=\"cancelled\" explicitly to see completed/cancelled tasks — an \
                       empty result under the default filter does NOT mean the task doesn't \
                       exist; the response carries `filter_excluded` when the default filter \
                       is the reason the result is empty. Inspect legacy records \
                       through list(kind=\"task\"); they are not silently rewritten. \
                       Without paged=true, if more matching tasks exist, returns {tasks: [...], has_more: true}; \
                       exhausted pages retain their existing array or metadata-object shape. \
                       Continuation includes blocked and broken tasks, not only actionable work.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            PAGED_PARAM,
            INCLUDE_TOTAL_PARAM,
            ParamDef {
                name: "fields",
                param_type: "array of string",
                required: false,
                description: "Optional nonempty, case-sensitive field list: id, full_id, kind, title, status, priority, assignee, due, due_timezone, context_entity_id, namespace, created_at, updated_at, properties, dependency_state, actionable, blocked_by, tags, depends_on, completed_at, result, duplicate_of. Omitted or null keeps default fields. Duplicate names collapse; unknown names refuse before retrieval. Projection changes canonical rows and chain values only; page metadata stays unchanged. Missing optional values are null. tags, depends_on, completed_at, result and duplicate_of may read stored properties; a top-level value including null takes precedence.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "duplicate_of",
                param_type: "uuid",
                required: false,
                description: "Filter stored duplicate judgments by kept task UUID or unique 8+ hex prefix. Defaults this filter to status=cancelled when status is omitted; explicit status, visibility and pagination still apply.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "status",
                param_type: "string",
                required: false,
                description: "Filter by status: inbox | next | waiting | someday | active | done | cancelled. \
                               Aliases also accepted: todo=inbox, in_progress=active, blocked=waiting, \
                               later=someday, finished=done. Omitted (default): excludes done \
                               and cancelled (terminal statuses) from the result.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "assignee",
                param_type: "string",
                required: false,
                description: "Filter by assignee.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "priority",
                param_type: "string",
                required: false,
                description: "Filter by priority: p0 | p1 | p2 | p3.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tags",
                param_type: "array of string",
                required: false,
                description: "Filter by tag membership using SQLite NOCASE (ASCII case-insensitive). Omitted, null or empty tags add no restriction; duplicate tags do not duplicate rows.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "tag_mode",
                param_type: "string",
                required: false,
                description: "Tag combination: any (default, including null) or all. With no tags either mode adds no restriction. Combines with other filters before pagination.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "context_entity_id",
                param_type: "uuid",
                required: false,
                description: "Compare the canonical lowercase dashed UUID with the stored task context reference. Omitted or null adds no restriction. No entity lookup is required; retained references still match after the context entity is deleted.",
                resolution_mode: IdResolutionMode::UnscopedFullUuidOnly,
            },
            ParamDef {
                name: "limit",
                param_type: "integer",
                required: false,
                description: "Maximum results (default 50). A `limit` above 200 is capped to \
                              200; when that happens the response becomes an object \
                              carrying `requested_limit`, `effective_limit`, and \
                              `limit_clamped: true` (including a `filter_excluded`/`hint` object). \
                              Without paged=true, a page with more matching rows returns an object \
                              with `tasks` and `has_more: true`, even at or below 200. \
                              No `has_more` field means no further match in that page's query snapshot.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "offset",
                param_type: "integer",
                required: false,
                description: "Pagination offset (default 0). When `has_more` is true, add the number of returned tasks to this offset and keep the same filters. Separate pages use separate snapshots; concurrent changes can shift later pages.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "compact",
                param_type: "boolean",
                required: false,
                description: "Return only id, title, status, priority, assignee, tags, updated_at, and description_length in UTF-8 bytes. Defaults to false. Filters, ordering, and pagination are unchanged.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "revisit_due",
                param_type: "boolean",
                required: false,
                description: "Select only waiting and someday tasks with a valid revisit date at or before the request's UTC instant. Combines with other filters before pagination.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
    // Declaration: changes task lifecycle status
    HandlerDef {
        name: "gtd.transition",
        description: "Explicit GTD status transition with lifecycle validation. Moving to done \
                      requires ready dependencies unless ignore_dependencies=true is explicit; \
                      cancellation remains available while dependencies are unresolved.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            DUPLICATE_OF_PARAM,
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                // MAINTENANCE, deliberately kept out of the description: ADR-007.
                description: "Full UUID or unique 8+ hex prefix of the task to transition. \
                              By-ID resolution is namespace-agnostic.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "status",
                param_type: "string",
                required: true,
                description: "Target status: inbox | next | waiting | someday | active | done | cancelled. \
                               Aliases also accepted: todo=inbox, in_progress=active, blocked=waiting, \
                               later=someday, finished=done. The parameter name `to` is accepted as an \
                               alias for `status`; supplying both is refused.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "note",
                param_type: "string",
                required: false,
                description: "Optional note to attach to the transition. At the current status, a nonblank note updates transition_note and the note version, with transitioned=false and note_recorded=true. Atomic v1 refuses that annotation.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "expected_version",
                param_type: "integer",
                required: false,
                description: "The task version the caller read. A task now at another version is \
                              refused with reason=version_conflict and expected_version/current_version \
                              details, and nothing is written. Omit to transition unconditionally. The \
                              reply carries the task's version after the call.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "revisit_at",
                param_type: "JSON value",
                required: false,
                description: "Set a timezone-bearing RFC 3339 date on a real transition into waiting or someday, or pass null to clear it. Omission preserves the date between parked statuses. Leaving them clears it. Use gtd.revisit to edit without a status change.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            IGNORE_DEPENDENCIES_PARAM,
        ],
    },
    HandlerDef {
        name: "gtd.revisit",
        description: "Set or clear the revisit date of a waiting or someday task in its current status. The writer checks the expected status and resolved revision. An equal date succeeds without a mutation.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef {
                name: "id",
                param_type: "uuid",
                required: true,
                description: "Full UUID or unique 8+ hex prefix of a task. By-ID resolution is namespace-agnostic.",
                resolution_mode: IdResolutionMode::UnscopedById,
            },
            ParamDef {
                name: "revisit_at",
                param_type: "JSON value",
                required: true,
                description: "A timezone-bearing RFC 3339 instant, or null to clear the date.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
            ParamDef {
                name: "expected_status",
                param_type: "string",
                required: true,
                description: "The task's existing parked status, waiting or someday.",
                resolution_mode: IdResolutionMode::NotApplicable,
            },
        ],
    },
];
