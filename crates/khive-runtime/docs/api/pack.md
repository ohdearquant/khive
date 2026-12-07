# Pack Runtime Integration Points

`pack.rs` defines the `PackRuntime` trait — the hooks a pack implements to integrate with a
`KhiveRuntime` (embedders, entity-type validators, note-mutation notifications) — and the
`VerbRegistry` dispatch surface that routes a verb call through gate, audit, and namespace
resolution before reaching a pack handler. Each section below is the extended technical contract
for one hook or dispatch-path function; the in-source doc-comment on each item carries only the
concise standalone summary plus a pointer here.

## KindHook::validate_proposal_entity

Approved `AddEntity` changesets resolve the entity owner's hook from the applying
worker's actual `VerbRegistry`, then call this validation-only method before
preparing domain SQL. Its immutable `EntityDraft` has a canonical kind. The method
is synchronous, receives no runtime handle, and defaults to accepting the draft.
Implementations must not write storage or change the approved content.

Workspace overrides it with the same pure integer `properties.schema_version`
predicate used by shared create and entity update. Neither `prepare_create` nor
`after_create` runs on this proposal path. Other kinds retain their default
admission. A validation error follows the existing pre-commit failed-apply audit
and projection handling; an accepted review is not itself evidence of a
successful domain apply. Multi-step Compound proposals remain refused.

Approved `AddNote` proposals are validated by the sibling hook below, not by this one:
`validate_proposal_entity` "does not apply to AddNote" (per its own doc comment) because notes
have their own analogous seam. ADR-021's prior memory exception on the `AddNote` route is
withdrawn as of ADR-017's 2026-09-22 amendment; see `validate_proposal_note` immediately below.

## KindHook::validate_proposal_note

Analogous to `validate_proposal_entity` but for the `AddNote` route (ADR-017's 2026-09-22
amendment). The kg pack's proposal route resolves the note kind's owning hook through the
registry and calls this validation-only method at two points against the same immutable
changeset: once when `propose` accepts a new `AddNote` changeset, before any proposal row
exists, and again when an approved proposal is applied, using the canonical kind resolved by
`canonical_note_kind`. The method is synchronous,
receives no runtime handle, and defaults to accepting the draft. Implementations must not write
storage or normalize the draft.

The memory pack registers this hook for `kind="memory"` (ADR-021's 2026-09-22 amendment),
refusing unconditionally with the canonical invalid-input shape (`details.reason =
"kind_admission_refused"`, `details.kind = "memory"`, `details.route = "proposal_add_note"`,
message naming `memory.remember`), the same refusal `prepare_create` already gives shared
`create`, `stream.batch`, and standalone `stream.append`. Running the check at both `propose`
and apply means a proposal approved before this hook existed still fails at apply, visibly,
through the existing failed-apply audit and projection handling, writing no note, edge, FTS
row, or provenance record and leaving the draft and its review history unchanged. Other note
kinds keep their default admission, and this seam never narrows what shared `create` already
accepts, only what the proposal route accepts.

## context_contributor

`PackRuntime::context_contributor` defaults to `None`. A pack may return an instance-owned
`Arc<dyn ContextContributor>`; `VerbRegistry::context_contributors` collects these capabilities
in the registry's topological pack order, omitting `None` without deduplicating or caching them.
Discovery calls the accessor only: it does not invoke `contribute` or dispatch a verb.

```ignore
fn context_contributor(&self) -> Option<Arc<dyn ContextContributor>> {
    Some(self.context_source.clone())
}
```

`ContextContributor::contribute` borrows a `ContextRequest` and the caller's authorized
`NamespaceToken`, returning owned `ContextSlice` records or the original `RuntimeError`.
Implementations must honor token visibility and release all read snapshots before returning.
The request owns its query, entity IDs, consumer kind and relation filters; its traversal
fields use the existing `Direction` vocabulary. The type supplies no defaults, parsing,
clamping or profile resolution. `budget_hint` is advisory for the total assembly, not a
per-contributor allocation.

A slice owns its kind, ID and JSON content and carries static pack attribution. Scores retain
source-partition semantics: `decay_weighted`, `rerank`, `graph_proximity`, `relevance` or `none`.
A score is optional and is neither normalized nor made comparable across packs. Slice and score
semantics support serialization; they do not introduce a request wire parser.

This is the capability foundation requested by #4735 under Proposed ADR-092. No composer,
contributor implementation, context verb, profile consumer, timeout, budget allocator or
serve-ledger integration is activated by this API.

## brain_consumer_kinds

Packs that request brain profile resolution declare their exact wire-level consumer values in
`Pack::BRAIN_CONSUMER_KINDS` and return the same slice from
`PackRuntime::brain_consumer_kinds`. `VerbRegistry::all_brain_consumer_kinds` composes the loaded
declarations, deduplicating shared uses such as `recall` while preserving first-seen order.

`brain.bind` validates specific values against that aggregate. The `"*"` wildcard is always legal
at the binding boundary but is registry-owned and must not appear in a pack declaration. An enum
variant or ADR mention alone does not make a kind bindable: a loaded pack must declare that it
actually consumes the kind.

## note_property_policies

Packs declare exact `(kind, key, policy)` entries in `Pack::NOTE_PROPERTY_POLICIES` and mirror
that slice from `PackRuntime::note_property_policies`. Both default to empty. Implement the
runtime method explicitly alongside `pack_runtime_metadata!`; the macro does not emit it.
`khive_types::NotePropertyPolicySpec` uses `PropertyPolicy::Derived` for values derived by the
substrate or owning pack from trusted runtime context, and `PropertyPolicy::OwnerOnly` for
values established by a specialized owning-pack writer.
There is no `Free` variant: an unlisted key carries no declared restriction.

Both serving and metadata-only registry builds read each pack's slice once, after existing
metadata validation and before configuration activation. A declaration must name a kind in
that same pack's `note_kinds()`. Duplicate `(kind, key)` pairs, even with equal policies, fail
with `InvalidInput` naming the pack, kind and key. Keys are exact strings, without normalization
or new grammar restrictions.

`VerbRegistry::all_note_property_policies` copies the immutable boot snapshot in topological
pack order and then declaration order. Registry clones share the snapshot; later accessor calls
do not query packs, dispatch handlers, access storage or install validators. Comm declares the
nine existing kind-specific protected keys for `message` and `channel_health` as `OwnerOnly`.

This is the declaration foundation of Proposed ADR-125 (#4940). Declarations do not grant
writer authority, alter existing generic create/update/merge enforcement, or prove that every
semantic property has been declared. Adoption by those write paths remains separate work.

## register_embedders

`PackRuntime::register_embedders` is called by the transport during pack initialisation, before
the first verb dispatch, so that `KhiveRuntime::embedder(name)` resolves provider names declared
here. Implement it to contribute non-lattice embedding backends:

```ignore
fn register_embedders(&self, runtime: &KhiveRuntime) {
    runtime.register_embedder(MyCustomProvider::new());
}
```

The default no-op preserves backwards compatibility — packs that only use built-in lattice models
do not need to override this method.

## register_entity_type_validator

`PackRuntime::register_entity_type_validator` is called by the transport during pack
initialisation, after the registry is built and before the first verb dispatch, so that
`create_many` and `create_entity` reject unregistered `entity_type` values at the runtime layer
in addition to the handler layer. Packs that own `EntityTypeRegistry` vocabularies (e.g.
`KgPack`) should override this to install their registry's `resolve` function. The default no-op
leaves the runtime validator absent (skip-when-None), which is the correct behaviour for bare
runtimes without packs.

This single-argument hook is intentionally left unchanged (not widened) so an out-of-tree pack
that already overrides it keeps compiling even if it declares no entity types. A pack that needs
the boot-time composed pack vocabulary should override `register_entity_type_validator_with_types`
instead — `call_register_entity_type_validators` calls that hook, not this one.

`register_entity_type_validator_with_types` receives the boot-time composed set of every loaded
pack's `ENTITY_TYPES` (`VerbRegistry::all_entity_types`) — the same aggregate every pack in the
loaded set receives, mirroring how `EDGE_RULES` are aggregated once and consulted by every pack.
It defaults to calling `register_entity_type_validator` with just the runtime, so a pack that
overrides only the older, simpler hook — or overrides neither — keeps compiling and behaving
exactly as before. `call_register_entity_type_validators` calls this hook, not the older one, so
a pack that wants the composed vocabulary must override this one. Packs that own
`EntityTypeRegistry` vocabularies should override this hook to compose
`EntityTypeRegistry::with_extra(pack_entity_types)` and install its `resolve` function.

## register_note_mutation_hook

Called by the transport during pack initialisation, after the registry is built and before the
first verb dispatch — same timing as `register_entity_type_validator`. Packs that cache derived
state keyed by note content (e.g. `khive-pack-memory`'s warm ANN index) should override this to
install a hook via `KhiveRuntime::install_note_mutation_hook`, so `update_note`/`delete_note`
notify them even when the mutation arrived through a different pack's verb that has no
dependency on the reacting pack (e.g. KG's `update`/`delete` on a `kind="memory"` note). The
default no-op leaves the runtime hook absent (skip-when-None), which is the correct behaviour for
packs that don't cache note-derived state and for bare runtimes without packs.

## register_note_search_ann_provider

Called at the same transport boot sites as `register_note_mutation_hook`. The runtime
owns `NoteSearchAnnProvider` and one optional installation slot; the memory pack
installs its graph-backed provider only when both the logical backend identity
and the actual opened backend instance match the runtime receiving the hook.
Two independently opened databases can both be named `main`; that alone does
not authorize sharing an ANN graph. A routed runtime on another backend leaves the
slot empty and uses the exact note-vector search. The provider is responsible
for its own durable `note_search` consumer registration, same-snapshot fresh-tail
merge, and namespace/liveness post-filtering before it returns candidates.
Its read-side runtime clone drops callback slots, so the installed provider
does not retain its own installation through an Arc cycle.

## registered_embedding_model_names

Used by ADR-103 Amendment 1's `model_count` computation at the dispatch audit-row emission seam
(`VerbRegistry::dispatch_with_identity`) for the two embedding-bearing verb families whose model
fan-out is not a per-dispatch constant: singleton `create` and `memory.remember` without an
explicit `embedding_model` override. Defaults to empty — only the packs that own those verbs (kg,
memory) need to override this by forwarding to their internal `KhiveRuntime`.

## dispatch_as

For embedding hosts (gateways, servers, or other processes that embed this runtime as a library)
that authenticate a principal through their own channel — not through the request DSL — and then
need that principal to be the effective actor for one dispatch. `verified_actor` is a typed
Rust-side argument: it can only be supplied by code holding a `VerbRegistry` handle. `dispatch_as`
never reads `params["actor"]` to derive the effective actor; individual verbs may still accept an
`actor` field for their own documented business semantics, unrelated to the acting principal.

`verified_actor` is a `VerifiedActor`, whose constructor rejects blank identifiers. This keeps an
authentication-integration failure (an empty subject from the host's own auth channel) from
silently downgrading to the anonymous/local actor — the failure surfaces at `VerifiedActor::new`
instead of being laundered into a valid dispatch.

Every pack handler that reads "who is calling" (for example, a proposal review's `reviewer`
field) resolves it from the `NamespaceToken` the dispatch boundary mints, so `verified_actor`
becomes exactly the principal those handlers observe.

`NamespaceToken::verified_actor()` carries this verification for direct `dispatch_as` calls.
A shared host sets `RuntimeConfig::quiet_operator` on each runtime serving Comm and invokes
`comm.quiet` through `dispatch_as` after authenticating that operator. The ordinary Gate also
applies to operator requests.

## dispatch_as_with_scope

For an embedding host that serves several projects from one registry and needs each request to
read only its own project's namespaces. It dispatches as `dispatch_as` does, with
`verified_actor` as the verified effective actor, and takes the call's namespaces from a
`RequestScope` instead of the registry's baked lists (ADR-007):

- The call reads exactly `scope.read()`. Dispatch adds neither `local` nor the actor's own
  namespace; a host that wants either read puts it in the set.
- A call that names no `namespace` writes `scope.write()`. A call that names a namespace outside
  `scope.read()` is refused as invalid input before the Gate is asked.
- `scope.owned()` replaces the registry's `owned_namespaces` for the call.
- A nested dispatch made with `RequestIdentity::from_token` keeps the scope, also from a token
  re-minted with `NamespaceToken::with_namespace` for a namespace in `scope.read()`. A token
  re-minted for a namespace outside the set keeps the scope too, so a nested dispatch from it is
  refused as naming a namespace outside the set.
- An operation of a canonical change set that names a namespace outside `scope.read()` refuses
  the whole change set, and none of its operations is applied.
- The Gate request carries `scope.read()` as its read set and the namespace the call writes as
  its write namespace.

`RequestScope::new(write, read, owned)` refuses an empty read set, a write namespace outside the
read set, an owned namespace outside it, `local` as an owned namespace, and an owned namespace
listed twice. `dispatch_as_with_scope` also refuses a scope whose owned list holds the verified
actor's id. Records named by id are reached as on any other path (ADR-007 Rule 9): a host that
treats a project as an access boundary checks the ids a request carries.

The scope is set only by this entry. No wire form carries it: a
daemon frame always dispatches with no scope.

**Host trust.** `dispatch_as`, `dispatch_with_identity` and `dispatch_as_with_scope` take the
acting principal and the read set as Rust-side arguments that only code holding a `VerbRegistry`
can pass, and the runtime compares neither with a baked list. The host is trusted for both. The
runtime-side bound is the Gate: with namespace bindings in `enforce` mode, a call whose read set
or write namespace breaks a binding is refused whole.

## dispatch_with_identity

`identity = None` behaves exactly like `VerbRegistry::dispatch`. `identity = Some(id)` uses
`id.namespace` / `id.actor_id` / `id.visible_namespaces` in place of `self.default_namespace` /
`self.actor_id` / `self.visible_namespaces` for this call's namespace resolution, gate request,
and token minting — the registry's own fields are never mutated, so concurrent calls with
different (or no) identity are independent. This is what lets one warm registry correctly serve
requests from many attribution identities over the same shared backend (same db, same warm ANN
indexes) instead of rejecting or silently dispatching under its own baked identity (ADR-096 Fork
1).

`RequestIdentity.process_ref` is a non-authoritative request-context rider. The dispatcher copies
it to `NamespaceToken::process_ref()` for pack handlers but never consults it for gate decisions,
namespace visibility, or actor resolution. An explicit `None` on a daemon-origin identity remains
absent; it never falls back to the warm daemon's own environment. Identity-less local dispatch
resolves `KHIVE_PROCESS_REF` in the current process at dispatch time.

## build_audit_storage_event

Shared by the immediate-append path (all verbs, denied calls, bulk `links`) and the deferred
singleton-`link` fallback so both audit shapes are produced by one code path.

`resource` is the ADR-103 `resource` payload object. ADR-103 Decision (a) stamps the closed
`work_class` enum on every event, so every call site passes `Some`:
`crate::cost_unit::resource_payload` (`{"work_class": ..., "cost_unit": ...}`) for a
successfully-resolved dispatch, or `crate::cost_unit::base_resource_payload` (`{"work_class":
...}`, no `cost_unit` key) for denied calls, errored dispatches, and the no-pack-owns-this-verb
case. `None` is reserved for a caller with no `work_class` to stamp at all (none exist today); it
must never be used to omit `cost_unit` alone.

### Client working directory

`stamp_client_cwd` adds the top-level `client_cwd` field to an anonymous caller's row when the
request scoped one (`khive_storage::scope_request_client_cwd`, set by the daemon from the frame).
`build_audit_storage_event`, both link success rows and the `git.digest` receipt call it; the
shape and who can read it are khive-gate `docs/api/audit-events.md` ("Client working directory").

### Record subjects

A pack may declare `PackRuntime::audit_subject_arg(verb)` for a handler it owns. The
default is `None`; an arbitrary argument or result named `id` does not declare a
record subject. KG declares `get`'s `id`. Dispatch audits copy a complete UUID from
that declared argument into the event's `target_id`, including failures and denials.
Existing `target_id` arguments and the `link` alias `target` retain their behavior.

On a successful declared read, the canonical result's `id` replaces the argument's
target and its `kind` is added as `payload.record_kind`. Both ordinary and
intercepted dispatch use the returned record, without another lookup. A key lookup,
short ID or entity name therefore records the resolved UUID; a merge redirect
records the final returned entity, rather than the tombstone originally requested.
The separate effective-target gate-check event remains a gate observation and does
not acquire resolved-read metadata. `record_kind` is the concrete returned kind
(for example `concept` or `observation`), or `edge`, `event` or `proposal` for those
records; the audit event's own kind/substrate remain unchanged.

Failed or denied reads never acquire `record_kind`. A non-UUID input remains
unresolved in their target field: the audit addition stores no key, prefix, name,
record content or error text. This is an additive audit-payload field and a defaulted
Rust trait method; it does not change the public `get` result or resolution policy.

### Retention class

Generic dispatch receipts whose kind is `Audit` and whose persisted canonical verb
is exactly one of `comm.inbox`, `comm.cleanup_expired_quarantine`, `whoami`,
`comm.probe`, `comm.cursor_get`, or `comm.heartbeat` carry this top-level payload
field:

```json
{
  "retention": {
    "class": "expendable",
    "policy": "poll-dispatch-v1",
    "horizon_seconds": 604800
  }
}
```

The runtime assigns it at event construction, before batch admission, for success,
denied, and error outcomes, including sampled and forced success rows. Caller
arguments never set or change it. Readers and deletion paths do not use this
marker yet.

### Successful search query shape

Successful `search` dispatch audit payloads additionally contain `match_mode`
(`all_terms` or `any_term`), `arms` (`text`, `vector`, `both`, or `none`), `effective_limit`
(the effective public limit: default 10, capped at 100), and `result_count`
(the final returned array length, including zero). These are top-level payload
fields beside `resource`; the executed-work counter vocabulary is unchanged.
No query text, hit content, identifiers, or embeddings are copied into them.

`arms` records retrieval arms entered by the dispatch, including a vector arm
that later degrades. It is independent of the `source` result filter and whether
an arm found any hits. A text-store call that short-circuits an empty lexical query
still entered the text arm; this is distinct from counting executed FTS statements.
`none` means no arm started, such as an empty coordinator backend set. The
coordinator unions facts from request-owned spawned children before publishing the
audit. Nested and concurrent dispatches are isolated; detached work is excluded.

The fields are absent from other verbs and unsuccessful search dispatches. Ordinary
and intercepted dispatches use the same enrichment; response shapes are unchanged.

### Failed dispatch error class

Non-success dispatch audit rows carry a top-level `error_class`. Its closed tokens
come from the typed error and the dispatch boundary that raised it, never from
message text. The class adds no error message, request contents, or new resource
units and does not change the error returned to the caller, retry policy, or
whether domain effects may have committed.

| Class                        | Meaning                                                                                                                                                                                                                                             |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gate_refusal`               | The registry gate denied the call before its handler ran.                                                                                                                                                                                           |
| `policy_refusal`             | A handler returned `PermissionDenied` (including outbound recipient policy), secret detection, a cross-namespace write refusal, a write-budget refusal, a receipt-bearing refusal, or another typed policy refusal.                                 |
| `invalid_params`             | Invalid or ambiguous caller arguments, an unknown verb/model/remote, query parsing/validation errors, or a caller buffer limit. This includes the existing self-send-without-flag and not-addressed message errors, which are typed `InvalidInput`. |
| `not_found_or_not_addressed` | A typed missing record/cache or namespace mismatch; this makes no claim that an inaccessible record exists.                                                                                                                                         |
| `deadline_exceeded`          | A typed operation, storage, audit-resolution, or read-transaction-age deadline elapsed.                                                                                                                                                             |
| `admission_exhausted`        | A typed storage slot, writer queue, writer begin, or audit admission could not admit the request.                                                                                                                                                   |
| `conflict`                   | A typed existing-record, precondition, guarded-write, or identity conflict.                                                                                                                                                                         |
| `unsupported`                | A typed unsupported operation or capability.                                                                                                                                                                                                        |
| `configuration`              | A missing or incompatible runtime/pack configuration or absent required writer runtime.                                                                                                                                                             |
| `storage`                    | A typed storage failure, integrity mismatch, terminal writer failure, audit-store failure, or exhausted audit retry.                                                                                                                                |
| `unavailable`                | Gate evaluation, remote fetch, embedding service, or another typed dependency-unavailable failure.                                                                                                                                                  |
| `internal`                   | An explicitly mapped internal/fusion/driver-control failure. This is never a default for an unknown variant.                                                                                                                                        |

Evidence wrappers retain their original typed cause. The runtime, storage, query,
structured error-kind, and audit-terminal matches are exhaustive, so a new variant
requires an explicit mapping at compile time. A gate-denied row is distinguished
from a handler's `PermissionDenied` by its existing dispatch location, not its
reason string.

Success rows have no `error_class`. Historical rows without it keep that absence;
readers must not invent `internal` or any other default. `brain.event_counts`
counts recognized classes only on non-success audit rows and separately reports
unclassified non-success rows. Unknown future tokens are unclassified too.
This enrichment does not create audit rows for paths that previously had none,
and cannot record a failure to persist the audit row into that same missing row.

## persist_git_digest_receipt

Successful `git.digest` is the one strict exception to best-effort audit
persistence. Both `dispatch_with_identity` and
`dispatch_intercepted_with_identity` allocate one schema-v2 audit event,
insert its UUID into the handler result as `receipt_id`, attach the complete
result at `payload.result`, set `target_id=project_id`, and append before
returning. The normal flattened `AuditEvent` fields and ADR-103 `resource`
object remain present, including `resource.request_id` when the transport
supplied one. That id correlates the containing request as a group: every
operation in one batch or chain shares it. `receipt_id` remains the unique
key for one successful digest result. The handler policy is `AlwaysVerbose`,
so the default MCP presentation returns the exact stored `payload.result`
without shortening UUIDs or dropping empty fields.

No configured event store, malformed `project_id`, or append failure replaces the handler success with
`RuntimeError::Internal("git_digest_receipt_persist_failed: ...")`. The
message tells the caller that writes may already have committed and reveals
no storage/source/command detail. When receipt construction rejects malformed
handler output while a store and gate audit are available, the borrowed audit
is still appended once through the generic schema-v1 Error path; it is not
silently consumed. A receipt append failure is not retried as a generic append
against the same failing store. Handler errors and every other verb retain the
ordinary best-effort audit path.

A gate infrastructure error takes precedence over the receipt path: it writes the ordinary
best-effort `gate_unavailable` Error audit and returns `RuntimeError::GateUnavailable` before the
handler or intercepted operation can run.

## LinkAuditSuccessV2

Schema v2 audit payload for a successful singleton `link` call. Additive over the v1 `AuditEvent`
shape: every v1 field is preserved via `#[serde(flatten)]`, and the edge identity/relation/weight
the caller created or resolved are added at the top level.

Audit schema v2 is a verb-discriminated additive family: the flattened `verb`
selects its enrichment. Singleton `link` carries the edge fields above;
successful `git.digest` carries `result` (the complete receipted report) plus
the ordinary `resource` object. Consumers must retain the common v1 envelope
and branch on `verb` before interpreting enrichment fields.

## link_audit_success_from_result

Extracts the edge fields needed to enrich a successful singleton `link` audit row from the
handler's returned JSON. Returns `None` (rather than a `Result`) on any missing/malformed field —
the caller treats that as "cannot enrich" and falls back to the v1 audit shape instead of failing
the already-succeeded `link` call.

## resolve_explicit_namespace

This is the single chokepoint both `VerbRegistry::dispatch` (single-backend and JSON-form
ingress) and the multi-backend coordinator intercept (`dispatch_via_coordinator_inner` in
`khive-mcp`) call into, so no ingress path can bypass the fail-closed rule by routing around
`dispatch`.
