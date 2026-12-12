//! Vocabulary, schema plan and handler table for the tool pack.

use khive_types::pack::TOOL_REGISTRY_ENTITY_KIND;
use khive_types::{
    EntityKind, EntityTypeDef, HandlerDef, IdResolutionMode, PackColumnAddition,
    PackColumnAffinity, ParamDef, VerbCategory, Visibility,
};

/// Canonical pack name; every verb is `tool.<name>`.
pub const PACK_NAME: &str = "tool";

/// Tag carried by every registry object so listing and search can select
/// the registry without a schema change. Defined in the shared type crate
/// because the generic entity verbs refuse to write a row that carries it,
/// and one definition is what keeps the two sides from drifting apart.
pub const REGISTRY_TAG: &str = khive_types::pack::TOOL_REGISTRY_TAG;

/// Tag carried by every capability concept.
pub const CAPABILITY_TAG: &str = "tool-capability";

/// Base entity kind of a registry object.
pub const REGISTRY_ENTITY_KIND: &str = TOOL_REGISTRY_ENTITY_KIND.name();

/// Registry object subtypes (`entity_type` on the `project` kind).
pub const KINDS: &[&str] = &["tool", "skill", "plugin", "verb"];

/// Side-effect classes, from harmless to unrecoverable. The default policy
/// allows `read` and asks for everything else.
pub const SIDE_EFFECTS: &[&str] = &["read", "write", "egress", "irreversible"];

/// Trust origins.
pub const TRUST_ORIGINS: &[&str] = &["first_party", "marketplace", "external"];

/// Policy decisions.
pub const DECISIONS: &[&str] = &["allow", "deny", "ask"];

/// Grant statuses.
pub const GRANT_STATUSES: &[&str] = &["requested", "granted", "denied", "revoked"];

/// Entity subtypes this pack adds on top of the builtin registry. `tool`
/// already exists on the `project` kind; the other three registry kinds and
/// the capability concept subtype are new.
pub static ENTITY_TYPES: [EntityTypeDef; 4] = [
    EntityTypeDef {
        kind: TOOL_REGISTRY_ENTITY_KIND,
        type_name: "skill",
        aliases: &[],
    },
    EntityTypeDef {
        kind: TOOL_REGISTRY_ENTITY_KIND,
        type_name: "plugin",
        aliases: &[],
    },
    EntityTypeDef {
        kind: TOOL_REGISTRY_ENTITY_KIND,
        type_name: "verb",
        aliases: &[],
    },
    EntityTypeDef {
        kind: EntityKind::Concept,
        type_name: "capability",
        aliases: &[],
    },
];

/// Pack-owned tables, applied idempotently at boot.
pub static TOOL_SCHEMA_PLAN_STMTS: [&str; 11] = [
    include_str!("../sql/000-policy.sql"),
    include_str!("../sql/001-policy-index.sql"),
    include_str!("../sql/002-grants.sql"),
    include_str!("../sql/003-grants-index.sql"),
    include_str!("../sql/grant-invalidation.sql"),
    include_str!("../sql/004-policy-history-init.sql"),
    include_str!("../sql/005-policy-history-consolidate.sql"),
    include_str!("../sql/006-policy-retire-duplicates.sql"),
    include_str!("../sql/007-policy-live-index.sql"),
    include_str!("../sql/008-malformed-history-index.sql"),
    include_str!("../sql/009-grants-registry-decided-index.sql"),
];

/// Nullable additions preserve existing policy and grant records during upgrade.
pub static TOOL_SCHEMA_COLUMN_ADDITIONS: [PackColumnAddition; 14] = [
    PackColumnAddition {
        table: "tool_grants",
        column: "registry_id",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "definition_digest",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "invalidated_by_registry_id",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "invalidated_at",
        affinity: PackColumnAffinity::Integer,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "uses_left",
        affinity: PackColumnAffinity::Integer,
    },
    // ADR-180 Amendment 14 item 6: a request's stored call and its consumption.
    PackColumnAddition {
        table: "tool_grants",
        column: "args_digest",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "call_args",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "call_consumed_at",
        affinity: PackColumnAffinity::Integer,
    },
    PackColumnAddition {
        table: "tool_grants",
        column: "call_receipt_id",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_policy",
        column: "updated_at",
        affinity: PackColumnAffinity::Integer,
    },
    PackColumnAddition {
        table: "tool_policy",
        column: "updated_by",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_policy",
        column: "history",
        affinity: PackColumnAffinity::Text,
    },
    PackColumnAddition {
        table: "tool_policy",
        column: "deleted_at",
        affinity: PackColumnAffinity::Integer,
    },
    PackColumnAddition {
        table: "tool_policy",
        column: "deleted_by",
        affinity: PackColumnAffinity::Text,
    },
];

const P_NAMESPACE: ParamDef = ParamDef {
    name: "namespace",
    param_type: "string",
    required: false,
    description: "Namespace to operate in (defaults to the caller's).",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const P_ACTOR: ParamDef = ParamDef {
    name: "actor",
    param_type: "string",
    required: false,
    description: "Actor label the decision is evaluated for (defaults to the caller's actor).",
    resolution_mode: IdResolutionMode::NotApplicable,
};

const P_TOOL: ParamDef = ParamDef {
    name: "tool",
    param_type: "string",
    required: true,
    description: "Registry object name (for example `comm.send` or an MCP tool name) or its id.",
    resolution_mode: IdResolutionMode::NotApplicable,
};

pub static TOOL_HANDLERS: [HandlerDef; 19] = [
    HandlerDef {
        name: "tool.register",
        description: "Create a registry object or update supplied fields on its existing name. Returns created, updated and unchanged for the registry row; capability links are additive and may change when the row is unchanged.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "name", param_type: "string", required: true, description: "Unique registry name.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "kind", param_type: "string", required: false, description: "tool, skill, plugin or verb. Defaults to tool on creation; equal, omitted or null preserves an existing kind. A different kind requires registering a new name.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "description", param_type: "string", required: false, description: "What it does; indexed for discovery. Omitted or null preserves the stored description.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "body", param_type: "string", required: false, description: "UTF-8 body text, stored as a rendition. Omitted or null preserves the existing body; cannot be supplied with body_ref.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "body_ref", param_type: "string", required: false, description: "Content reference of an existing UTF-8 blob to store as the body; cannot be supplied with body.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "media_type", param_type: "string", required: false, description: "Media type of a supplied body or body_ref; defaults to text/plain.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "schema", param_type: "object", required: false, description: "Callable contract (for example an MCP inputSchema). Replaces the whole stored schema; {} clears its members. Omitted or null preserves it.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "source", param_type: "string", required: false, description: "Where it is installed, for example mcp:<server>, skills:<dir>, khive:<pack>. Equal, omitted or null preserves the stored source. A different source is refused here: correct it in place with tool.correct_source, or register it under a new name.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "side_effect", param_type: "string", required: false, description: "read, write, egress or irreversible. Defaults to write on creation; omitted or null preserves the stored class. Corrections cannot move earlier in the listed order; an absent or unknown stored class cannot become read.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "trust", param_type: "string", required: false, description: "first_party, marketplace or external. Defaults to external on creation; omitted or null preserves the stored origin. Corrections cannot move earlier in the listed order; an absent or unknown stored origin can become only external.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "network", param_type: "string", required: false, description: "\"outbound\" declares that runs of this exec: registration need outbound network; a host runs such a row only under its own setting and a grant. Requires executable_digest. On an existing name a passed value must equal the stored one, and a registration without network cannot gain it.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "executable_digest", param_type: "string", required: false, description: "BLAKE3 digest of the registered file's bytes as 64 lowercase hexadecimal characters. Accepted only with network; on an existing name a passed value must equal the stored one.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "capabilities", param_type: "array of string", required: false, description: "Capability concept names this object implements; created when absent.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tags", param_type: "array of string", required: false, description: "Extra tags to add, retaining existing tags.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.unregister",
        description: "Soft-delete one registry object in the selected write namespace and atomically retire its literal non-pattern exact-name policies and local pinned or exact-name unpinned grants. Shared rules and foreign grants stay stored; foreign pins become inactive. An already-retired row is unchanged. Returns retired, full_id, name_retired, policies_retired, grants_revoked and post_commit_degradations; this does not uninstall an executable or deny every future request for the name. Registering the name again in this namespace is refused, so a registration whose source needs correcting is corrected with tool.correct_source before retirement or registered under a new name; tool.restore, admitted by a grant on that verb, gives the retired row back its identity (name_retired is always true).",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[P_TOOL, P_NAMESPACE],
    },
    HandlerDef {
        name: "tool.correct_source",
        description: "Correct one live registry row's source in place, keeping its id, name and kind. Admitted only when the caller holds an active grant on tool.correct_source; a policy or default allow does not admit. The scheme (the text before the first colon) cannot change, and a row declaring network, executable_digest or program is refused. In the same transaction every live allow policy in the namespace whose tool label is the name, compared ASCII case-insensitively and with no *, is retired, so grants pinned to the old definition and those allows stop deciding the name. An equal source returns unchanged. Returns id, full_id, updated, unchanged, source_before, source_after, policies_retired, grants_inactive and post_commit_degradations.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            P_TOOL,
            ParamDef { name: "source", param_type: "string", required: true, description: "The corrected source, with the stored scheme, for example skills:<dir>.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.restore",
        description: "Give one retired registry row in the selected write namespace back its identity: the same id, name, properties, tags and creation time, with restored_at recorded. Admitted only when the caller holds an active grant on tool.restore; a policy or default allow does not admit. A live row returns restored false and changes nothing; a live row holding the same name refuses. Nothing is reinstated: grants pinned to the row and decided at or before the restore stay inactive in every namespace, unpinned grants on the name end as a first registration ends them, and retired policies and revoked grants stay as they are. Returns id, full_id, restored, policies_not_reinstated, grants_not_reinstated, grants_invalidated, policies_in_force and post_commit_degradations.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[P_TOOL, P_NAMESPACE],
    },
    HandlerDef {
        name: "tool.ingest",
        description: "Bulk-register from khive (every loaded verb), mcp (a tools/list payload), or skills:<dir> (skill files under the import root). Skill ingestion requires server file transfers enabled, reads SKILL.md in the named directory and its immediate subdirectories, and stores each file as the body. Existing skills from the same source receive the current body; other existing registrations are refused.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "source", param_type: "string", required: true, description: "khive, mcp, or skills:<dir> under the import root (at most 1000 entries, 1 MiB per skill file).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "server", param_type: "string", required: false, description: "MCP server name (source=mcp).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tools", param_type: "array of object", required: false, description: "MCP tools/list entries: name, description, inputSchema, optional capabilities and side_effect (source=mcp).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "trust", param_type: "string", required: false, description: "Trust origin applied to every ingested object.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.suggest",
        description: "Discover registry objects for a need: text and vector search over the registry plus capability concepts expanded along implements edges; every hit carries the caller's policy decision, body availability and size. Body text is not indexed.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "query", param_type: "string", required: true, description: "What the caller needs to do.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "limit", param_type: "integer", required: false, description: "Maximum hits (default 10).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "kind", param_type: "string", required: false, description: "Restrict to tool, skill, plugin or verb.", resolution_mode: IdResolutionMode::NotApplicable },
            P_ACTOR,
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.describe",
        description: "Full record of one registry object: contract, source, side-effect class, trust, capabilities, body availability and size, and the caller's decision.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[P_TOOL, P_ACTOR, P_NAMESPACE],
    },
    HandlerDef {
        name: "tool.read",
        description: "Read a registry object's UTF-8 body when its decision allows it. Returns the whole body or an inclusive range of lines with its content reference, media type and full size.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            P_TOOL,
            ParamDef { name: "start_line", param_type: "integer", required: false, description: "First line to return, numbered from one; defaults to one.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "end_line", param_type: "integer", required: false, description: "Last line to return, inclusive; defaults to the end of the body.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.list",
        description: "List registry objects, optionally by kind and by source. Supplying after starts or continues insertion-sequence cursor paging; otherwise offset pagination is used. With include_decision=true each row also carries the caller's policy decision, as tool.describe reports it.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "kind", param_type: "string", required: false, description: "tool, skill, plugin or verb.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "limit", param_type: "integer", required: false, description: "Page size (default 100).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "offset", param_type: "integer", required: false, description: "Page offset; used when after is omitted or null.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "after", param_type: "string", required: false, description: "Full UUID returned as next_after to continue cursor paging, or an empty string to start. When supplied, offset is ignored.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "source", param_type: "string", required: false, description: "Only rows whose source equals this value, for example mcp:example. Not together with source_prefix.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "source_prefix", param_type: "string", required: false, description: "Only rows whose source starts with this text, case-sensitive, for example mcp: for every MCP server. Not together with source.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "include_decision", param_type: "boolean", required: false, description: "When true, each row carries decision, the policy decision for actor (allow, deny or ask, with its source). Default false.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "actor", param_type: "string", required: false, description: "Actor label the decisions are evaluated for (defaults to the caller's actor). Only with include_decision=true.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.check",
        description: "Policy decision for an actor calling a tool: allow, deny or ask, with its source (grant, policy or the side-effect default). An allow from a counted grant also reports uses_left; checking consumes no use. With args the decision is for that call, and a grant approved for one call's arguments answers only a check whose args have the same digest; without args no such grant answers. Credential screening checks the actor and tool fields copied into the decision receipt; standard MCP plugin identifiers are screened by namespace and callable-name component.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            P_TOOL,
            P_ACTOR,
            ParamDef { name: "args", param_type: "object", required: false, description: "The call's arguments, as tool.call would pass them; {} describes a call with no arguments. Omitted, the check describes no call.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.call",
        description: "Run one registered tool for the caller after the same decision tool.check gives, recorded first. A deny or ask refuses with the decision object and the decision event's id. A khive: row runs the verb it names through the verb registry under the caller's identity, so the gate checks that verb as it checks a direct call. An mcp: row runs its tool through the mount of that server, and is refused when no mount has that name or the mount's pinned catalog does not list the tool; a mounted call that was sent and may have been applied before it failed reports outcome unknown. exec:, skills: and other sources are refused. A namespace inside args must be absent or name this call's namespace. A counted grant's use is spent before the dispatch and is not returned; under a counted grant a target that decides its own grant (a git verb, tool.correct_source or tool.restore) is refused before any use is spent. The decision is for the call's args (absent args are {}), so a grant approved for one call's arguments allows only a call whose args have the same digest. Each allowed call appends a tool_called event that carries the args digest, without the arguments or the result, and a refusal after the decision carries that event's id as receipt_id. The result is the target's result, unchanged. The second form, tool.call(request_id), runs the call a granted request holds, at most once: it takes no tool and no args, decides no policy, consumes the request and spends its use in one write before the dispatch, and refuses with no_stored_call, grant_not_live or call_already_run (naming the run's call_receipt_id); its tool_called event carries request_id and resumed: true.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "tool", param_type: "string", required: false, description: "Registry object name or id to run. Exactly one of tool and request_id is given.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "request_id", param_type: "string", required: false, description: "Id of a granted request whose stored call runs, once. Exactly one of tool and request_id is given, and args are not given with it.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "args", param_type: "object", required: false, description: "Arguments passed to the target verb unchanged; a namespace key must be absent or name this call's namespace. Defaults to {}. Not given with request_id.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.request",
        description: "Ask for approval to call a tool. Returns allow at once when policy already allows; otherwise records a grant request (and optionally notifies an approver) and returns ask or deny. With args the request holds that one call: a row is recorded even when policy already allows, its args_digest and args are listed by tool.requests, and a grant on it allows only a call with the same argument digest. args are refused for a tool tool.call does not run (a row whose source is not khive: or mcp:), above 65536 canonical bytes, or when the credential screen flags a value, and the refusal names the value's path, never the value.",
        visibility: Visibility::Verb,
        category: VerbCategory::Directive,
        params: &[
            P_TOOL,
            P_ACTOR,
            ParamDef { name: "args", param_type: "object", required: false, description: "The one call to approve: the arguments tool.call will pass. Stored with the request and never changed.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "scope", param_type: "string", required: false, description: "What the grant should cover (free text, stored with the request).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "reason", param_type: "string", required: false, description: "Why the caller needs it.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "notify", param_type: "string", required: false, description: "Approver actor label to mail through comm.send when the comm pack is loaded.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.grant",
        description: "Approve a grant request, optionally with an expiry and a number of uses.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef { name: "id", param_type: "string", required: true, description: "Grant request id.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "expires_in_s", param_type: "integer", required: false, description: "Seconds until the grant expires (default: never).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "uses", param_type: "integer", required: false, description: "Positive number of calls the grant allows, stored as uses_left (default: uncounted). Each exec.run it allows spends one use before the run starts, each tool.call it allows spends one before the dispatch, and each tool.correct_source it allows spends one in the transaction that changes the source; a spent use is not returned; at zero the grant stays granted but no longer allows. The grant decision sets the count: a grant without uses is uncounted, whatever count the request held before, except on a request that holds one call's args, where it allows one use.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note", param_type: "string", required: false, description: "Decision note.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.deny",
        description: "Deny a grant request.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef { name: "id", param_type: "string", required: true, description: "Grant request id.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note", param_type: "string", required: false, description: "Decision note.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.revoke",
        description: "Revoke a granted request.",
        visibility: Visibility::Verb,
        category: VerbCategory::Declaration,
        params: &[
            ParamDef { name: "id", param_type: "string", required: true, description: "Grant id.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note", param_type: "string", required: false, description: "Decision note.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.requests",
        description: "List grant requests and grants, newest first.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "status", param_type: "string", required: false, description: "requested, granted, denied or revoked.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "actor", param_type: "string", required: false, description: "Optional exact actor filter. Omit to apply no actor filter within the request namespace.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tool", param_type: "string", required: false, description: "Restrict to one tool name.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "limit", param_type: "integer", required: false, description: "Page size (default 50).", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.policy",
        description: "Correct one live policy for the exact actor/tool labels; changing a deny requires replaces to name its row. A no-op refuses. Patterns: actor pattern, tool pattern (exact, prefix with a trailing *, or *), decision allow, deny or ask. The most specific matching row wins; on ties deny beats ask beats allow.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "actor", param_type: "string", required: true, description: "Actor label or pattern.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tool", param_type: "string", required: true, description: "Tool name or pattern.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "decision", param_type: "string", required: true, description: "allow, deny or ask.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "note", param_type: "string", required: false, description: "Why.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "replaces", param_type: "string", required: false, description: "Exact live policy row ID, required to change a deny decision.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.policy_delete",
        description: "Retire the live rule matching the exact stored actor and tool labels; patterns are not expanded. Refuses when no live rule exists.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ParamDef { name: "actor", param_type: "string", required: true, description: "Exact stored actor label or pattern.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "tool", param_type: "string", required: true, description: "Exact stored tool label or pattern.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
    HandlerDef {
        name: "tool.policies",
        description: "List policy rows with correction history and retirement metadata; pass policy_id to retrieve an exact row beyond the listing limit. Pass after to walk every row in pages: an empty string starts, each page returns next_after, null on the last page, and the rows come newest first with the actor filter applied on every page. Retired rows never decide a check.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            ParamDef { name: "actor", param_type: "string", required: false, description: "Optional actor value to match against stored policy patterns. Omit to apply no actor filter within the request namespace.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "policy_id", param_type: "string", required: false, description: "Exact policy row ID, such as the policy_id returned by tool.check.", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "limit", param_type: "integer", required: false, description: "Page size (default 100).", resolution_mode: IdResolutionMode::NotApplicable },
            ParamDef { name: "after", param_type: "string", required: false, description: "The policy id returned as next_after to continue cursor paging, or an empty string to start. Pass the same actor on every page. Not with policy_id.", resolution_mode: IdResolutionMode::NotApplicable },
            P_NAMESPACE,
        ],
    },
];
