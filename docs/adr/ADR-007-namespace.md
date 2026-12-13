# ADR-007 Rev 9: Namespace as Attribution-Only Open String — Dumb Storage, Single Gate, Operator-Configured Read Visibility

**Status**: Accepted/Ratified (2026-06-19)
**Date**: 2026-06-19
**Authors**: khive maintainers
**Amends**: ADR-007-namespace.md (Rev 9 replaces Rule 2 and amends Rule 9 points 2 and 6 through the
[qualification on by-ID resolution](#qualification-an-id-resolves-within-the-callers-read-set); Rev 8 adds Rule 9 and corrects three statements in Rule 4; Rev 7 added
Rule 8 on top of Rev 6; all prior rules Rev 0–7 retained, Rules 8 and 9 are additive)
**Amended by**: proposed [ADR-068](ADR-068-process-isolation-topology.md), which
replaces Rule 4's TenantGate clause if accepted.
**Supersedes (partial)**: None — additive amendment only
**Qualified**: 2026-09-18, [memory creation admission](#qualification-memory-creation-admission)
partially amends Rev 6's generic-memory-create equivalence; routing for
`memory.remember` and Rules 1–8 are unchanged (#2724 proposed it; accepted 2026-09-18).
**Qualified**: 2026-11-05, [ADR-021 Delta 3](ADR-021-memory-pack.md#delta-3-an-edge-between-memory-rows-lives-in-its-source-rows-namespace-2026-11-04)
places an edge between two memory rows in its source row's namespace; Rule 9's qualifications and
Rule 8 constraints 1 and 4 name it beside `restore`'s ownership comparison. No read gains a check.
**Qualified**: 2026-11-14, [ADR-021 Delta 4](ADR-021-memory-pack.md#delta-4-every-writer-of-a-supersede-applies-the-old-row-namespace-rule-2026-11-14) extends that placement
rule to the memory row a `supersedes` write names; Rule 9's qualifications and Rule 8 constraint 1 name it under the same
comparison. The id still resolves unscoped, and a target that is not a memory row keeps Rule 9 as written. No read
gains a check.
**Qualified**: 2026-12-04, [a verb that writes the named namespace and reads the caller's default read set](#qualification-a-verb-that-writes-the-named-namespace-and-reads-the-callers-default-read-set)
lets a verb declare that it reads the caller's default read set while it writes the named namespace; every verb
that does not declare keeps Rule 3 as written (proposed 2026-12-04; accepted 2026-12-04, #7567).
**Qualified**: 2026-12-06, [namespace bindings at the enrollment gate](#qualification-namespace-bindings-at-the-enrollment-gate)
lets an operator name, per namespace, the actors that may read it and the actors that may write it. A namespace
with no binding keeps every rule as written, and by-ID resolution keeps Rule 9 as written (proposed 2026-12-04;
accepted 2026-12-06, #7527).
**Qualified**: 2026-12-07, [a read set chosen per request by a verified host](#qualification-a-read-set-chosen-per-request-by-a-verified-host)
lets an embedding host that holds a `VerbRegistry` dispatch one call as a verified actor with a read set it names
for that call. A call made through any other entry keeps every rule as written (proposed 2026-12-07; accepted
2026-12-07, #7567).
**Qualified**: 2026-12-13, [a short id prefix resolves within the caller's read set](#qualification-a-short-id-prefix-resolves-within-the-callers-read-set)
resolves every short prefix within the caller's read set through one resolver; a full UUID keeps Rules 2 and 9
as written (proposed 2026-12-13; accepted 2026-12-13, #7920).
**Qualified**: 2026-12-13, [an id resolves within the caller's read set](#qualification-an-id-resolves-within-the-callers-read-set)
resolves every by-ID parameter, full UUID or prefix, within the caller's read set, for reads and writes, and
replaces Rule 2 (proposed 2026-12-13; accepted 2026-12-13, #7936).
**Superseded by**: [ADR-050](ADR-050-kg-token-namespace-contract.md) for the historical
KG-pack namespace-rebinding clause only; the remainder of this record stays authoritative.
**ADR chain**: ADR-018 (Gate trait, single dispatch site) | ADR-014 (curation, merge semantics)
| ADR-002 (edge cascade, no dangling refs) | ADR-057 (comm actor-addressed delivery) |
ADR-063 (comm pack principal model and remote backend isolation)

**Rev 9 summary (2026-12-13)**: Replaces Rule 2. A record named by id, full UUID or short prefix, resolves
within the caller's read set, and outside it the answer is not found. Writes by id resolve the same way and keep
their own namespace checks. Rule 9 points 2 and 6 are amended; the store stays the tenant boundary.

**Rev 8 summary (2026-09-17)**: Adds Rule 9, which states where tenant isolation lives for a
deployment that serves more than one tenant, and corrects three statements in Rule 4: one described
a policy input the gate's request type does not carry, one said the installed Gate is the only
difference between a permissive and an isolating deployment, and one said a TenantGate may key
per-tenant isolation on the namespace string. Rule 9 names the namespace field the gate receives as
the namespace the request is directed at rather than the caller's own, since an explicit `namespace`
argument replaces the identity default before the check runs, which decides how a policy has to be
written. Rev 8 adds no check anywhere and changes no
behaviour: it writes down a property the code already has, because the absence of the statement was
being read as an oversight to fix at the store, which Rules 1 and 2 forbid. Rules 0 through 8 are
unchanged.

**Rev 7 summary (2026-06-19)**: Introduces a carve-out for packs whose backend carries its own
principal-scoped isolation contract. Through Rev 6, ADR-007 stated that namespace is attribution
for "all packs". That phrasing is correct for the shared local KG substrate (entities, notes,
memory, tasks) but requires a clarification when a pack's backend is itself a message broker
rather than a shared data store. Rev 7 adds Rule 8 to state this carve-out without altering any
of Rules 0 through 7. Rev 6 (the per-actor episodic-memory carve-out) merged to main ahead of
this revision and is independent: Rev 6 amends the Rev 4 Rule 0 write-default for episodic memory,
while Rev 7 adds a new additive Rule 8 for principal-scoped pack backends. Both amend the Rev 4
substrate contract independently and do not conflict — Rev 6 narrows one write default within the
shared substrate, Rev 7 authorizes a separate backend whose trust model is principal-scoped
isolation. Rule 8 leaves the Rev 6 amendment to Rule 0, and every other rule, untouched.

---

## Context (Rev 7 addition)

_(Fact-refreshed 2026-07-04: this Context was authored 2026-06-19 against a codebase where
issue #75 had not yet landed. It has since shipped — see ADR-063 "Current State" for the
shipped behavior. The paragraph below is retained for the design rationale that motivated
Rule 8; it no longer describes the current runtime.)_

ADR-057 resolved the comm pack's party-line inbox problem by implementing actor-addressed
delivery within the shared "local" namespace: both copies of a message stay in the caller's
namespace, and `comm.inbox` filters by `to_actor` when the caller's actor label is not
"local". This is correct for the current single-machine, single-namespace OSS deployment.

At the time of drafting, ADR-057 had also identified issue #75 (actor identity on every
request) as the prerequisite for per-actor inbox filtering to work when multiple lambdas
share the "local" namespace: the code read the actor label from `token.namespace().as_str()`,
which was "local" for every undecorated MCP session, causing the `to_actor` filter to be
skipped. Issue #75 has since shipped (commit `f1061d27`): `RuntimeConfig` now carries an
`actor_id` field and the comm handlers read `token.actor().id` directly. PR #213 (commit
`091231cd`) additionally closed the anonymous-caller leak by making the `to_actor` filter
unconditional. Full detail in ADR-063 "Current State."

A second, larger issue is cross-machine delivery. Lambda-to-lambda coordination across
machines or sandboxes — a roadmap item — requires a transport that is
inherently multi-principal: each lambda authenticates independently, sends messages to peers
by principal, and reads only its own inbox. This is a different trust model from the shared
local substrate where all actors read the same pool. A remote message broker enforces
per-principal scope server-side; it is not served by the shared SQLite store with a
view-layer filter.

The question is whether this remote broker trust model is compatible with ADR-007's
"namespace = attribution, never a storage boundary, all packs" contract, or whether it
requires an ADR-007 amendment.

The answer is that it requires a clarification, not a contradiction. ADR-007 Rules 0-7
describe the shared local substrate. A remote broker is a different backend with a different
storage profile (ADR-028 permits per-pack backends) and a different trust model. The
statement "namespace is attribution, not isolation" is correct for the shared store. For a
remote broker, the correct statement is "principal identity is the storage boundary, enforced
server-side." These are not in conflict: they are statements about different backends.

Rule 8 below formalizes this relationship.

### Qualification: memory creation admission

**Status**: accepted 2026-09-18, dated 2026-09-14, dependent on the
[ADR-021 creation-admission amendment](ADR-021-memory-pack.md#amendment-new-memory-creation-admission).
Rev 6 Rule 0's phrase treating
`create(kind="memory", properties={"memory_type":"episodic"})` as equivalent to
`memory.remember` no longer applies: new shared memory creation refuses and directs
callers to `memory.remember`. New `stream.batch` memory writes also refuse through
the memory-owned creation hook, as specified in ADR-021.

This qualification changes admission, not namespace routing or storage isolation.
`memory.remember` by an attributed caller writes the actor's id, for episodic and
semantic memories alike, and keeps its explicit namespace override. Existing-memory operations and
internal note constructors keep their prior behavior. There is no new actor-based
authorization rule, by-ID namespace check, data migration or change to Rule 8.
The qualification requires acceptance before its dependent implementation merges.

### Qualification: mailbox-scoped generic message reads

**Status**: shipped behavior (#3763), documentation clarification (#3764).

The namespace-agnostic by-ID rule has a typed qualification for reads of `message` notes and
direct edge references to them. Generic `get`, `search`, `neighbors` and `context` reads apply the
calling actor's mailbox view, including when a broad note read encounters a message. Inbound
copies belong to `to_actor`; outbound copies belong to `from_actor`. A named caller does not
inherit legacy unattributed local messages. Generic reads have no cross-actor mailbox selector:
delegated views remain the explicitly authorized comm read surface. This qualification is a
message view rule, not a namespace partition or a change to other records' by-ID rules.

A message copy outside the view answers as not found to `get`; an edge directly referencing
such a message is withheld as well, and message annotations are filtered before exposure. Graph
expansion and search withhold unreadable message records. Knowing a full UUID does not bypass
the message view. A message-related short-prefix refusal directs the caller to a full UUID and
`comm.inbox` when uniqueness cannot safely be established. The resolver's bounded ambiguity
sample, after filtering, is not evidence of the complete candidate population and must not be
presented as such or used to infer that one remaining message is unique.

The library preconditions, backend-aware origin resolution, separate-read snapshot limits and
bounded graph continuation behavior are recorded in the
[generic message-read contract](../../crates/khive-pack-kg/docs/api/message-read-scope.md).

### Qualification: `neighbors` and `traverse` on an anchor outside the read scope

**Status**: accepted, dated 2026-09-25.

**Context.** Rule 9 says "several parameters declare prefix-scoped-to-primary resolution instead,
`neighbors(node_id)` among them, where the _prefix_ form resolves within the caller's primary
namespace while a full UUID is still unchecked", and "Rule 3b's visible set governs multi-record
reads; it does not narrow by-ID resolution". Rule 3b says "The scope applies to all multi-record
reads for all packs: list, search, recall, neighbors, traverse, query." The kg pack declares
`neighbors(node_id)` and `traverse(roots)` prefix-scoped to the primary namespace
(`crates/khive-pack-kg/src/handler_defs.rs`), a mode whose schema text says a full UUID "resolves as
given, with no namespace check performed by this resolver" (`crates/khive-runtime/src/pack.rs`).
After resolution, however, `crates/khive-runtime/src/operations.rs` checks the anchor against the
caller's visible set (`substrate_exists_in_ns`, called by `neighbors_with_query_page`,
`neighbors_with_query_directed` and the `traverse` root loop) and returns an empty result when the
anchor is outside it or does not exist. A caller cannot tell an anchor outside its read scope, an
absent id, and an anchor with no edges apart (#3204), while `get` on the same id returns the record
(Rule 2).

**Decision.** The anchor is a by-ID argument and the returned edges are a multi-record read, so each
follows its own rule:

1. A full-UUID anchor resolves with no namespace predicate, as `get` does (Rule 2). An id that
   resolves to no live record is refused as not found; `traverse` refuses such a root the same way,
   naming it. The runtime already has this check for `annotates` endpoints
   (`substrate_exists_by_id`).
2. The edges and neighbour records returned are those in the caller's read scope (Rule 3b),
   unchanged.
3. The prefix form keeps resolving in the caller's primary namespace (Rule 9), unchanged.

An anchor outside the read scope therefore answers with its in-scope edges, possibly none, and an
absent anchor answers not found.

**Alternatives considered.**

- Refuse an out-of-scope anchor as not found. This separates the cases #3204 names, but it reports
  as not found a record `get` returns for the same id, and it is a per-record namespace check on a
  by-ID argument, which Rule 9 point 6 declines to add ("present on the verbs someone remembered,
  absent on the next verb added"). It also withholds the in-scope edges of such an anchor, which is
  the navigation a deployment writing different record types into different namespaces needs.
- Keep the visible-set check and the empty answer (the implementation today). The ambiguity #3204
  reports stays, and an absent id still answers like an isolated record.
- Declare these anchors scoped to the primary namespace for full UUIDs too. That is narrower than
  the Rule 3b read scope the returned edges use, so an anchor visible through `visible_namespaces`
  would be refused.

**Consequences.** Two behaviour changes: an absent anchor returns an error instead of an empty list,
and an anchor outside the read scope returns its in-scope edges instead of nothing. Nothing new is
disclosed, since `get` already resolves the same id. Separation between tenants does not rest on
this rule: a hosted deployment keeps tenants apart in the service layer above the runtime, and inside
one runtime the governing rule for a full-UUID argument is Rule 2. Rule 9's "a full UUID is still unchecked" then
holds for the operation, not only for the resolver. Acceptance arms: an absent anchor is not found;
an out-of-scope anchor with one in-scope edge returns that edge; an out-of-scope anchor with no
in-scope edges returns an empty list; control, an in-scope anchor with no edges returns an empty
list.

**Refs.** #3204.

### Qualification: a verb that writes the named namespace and reads the caller's default read set

**Status**: accepted 2026-12-04 (#7567), proposed 2026-12-04. It amends Rule 3 and Rule 3b for the verbs it names and
changes nothing for any other verb. Points 2 and 3 and arm (iv) amended, accepted 2026-12-10 (#7653): a
read set chosen for a request is named by a verified host and seen by the gate, as the
qualification on a read set chosen per request by a verified host has it (points 7 and 8); no gate
chooses a read set. The declared list extended to the reads that load an operation with the type
it pins, accepted 2026-12-10 (#7661).

**Context.** Under Rule 3, a call that names `namespace=X` reads and writes exactly `[X]`. A verb
that writes one namespace and must read records published in another cannot be called that way.
The operation pack (ADR-222 section 10) is the first case: a type is published in one namespace,
and its operations are opened and recorded in another. Today that works only with no namespace
named, so the operations land in `local`.

**Decision.** A verb may declare, on its definition, that it reads the caller's default read set
while writing the named namespace. The declaration is static and is shown in the verb's help. It is
never a call parameter. It is written in the pack's verb definitions, as a static list checked at
registration. The pack's author sets it in the verb's definition, in the pull request that names the
verb (below), and the registry reads it when the pack registers; no configuration and no caller can set or change it, and no call can turn it on for a
verb that does not declare it.

For a declared verb called with `namespace=X`:

1. The write namespace is `X` alone. The verb writes no row into any other namespace.
2. The read set is the set the same caller would read with no namespace named: `['local'] ∪
   visible_namespaces` as Rule 3b assembles it, or, when a verified host names the read set for the
   request (the qualification on a read set chosen per request by a verified host), the set the host
   names, never the configured list. Under a host-named set, `X` must be a member of it (that
   qualification, point 4). A gate, a TenantGate included, does not choose the set: the request
   carries it as `read_set`, and the gate may refuse it (that qualification, points 7 and 8). The
   named namespace `X` is read as well, as Rule 3 already reads it for any call naming it, under a
   host-named set as under any other: when the Gate admits the write to `X`, `X` is read, and when
   it refuses `X` the call is refused and nothing is read. The read set of a declared verb is
   therefore that default set, or the host-named set, together with `X`, and it grants no read
   that the caller does not already have through either path.
3. The Gate is consulted for the write to `X` exactly as for any explicit-namespace write (Rule 4),
   and the request the Gate sees says that the verb is declared. A gate that refuses the request
   refuses the whole call: nothing is read and nothing is written, and the call never continues with
   a narrower read set or without the declaration. The request carries the read set of point 2
   (the default or host-named set, together with `X`) as its `read_set`, and a gate that refuses
   that set refuses the whole call. With no gate configured, the runtime's default applies, as for
   every call. The bound in point 2 does not rest on the Gate: the read set is minted by the path
   that mints the same caller's read set with no namespace named, so a gate that ignores the
   declaration still grants no read the caller lacks.

A token is what the runtime mints for one call: its write namespace and its read set. When a
declared verb, while it runs, dispatches another verb with no namespace of its own (as
`operation.record` reads the forms pack), the dispatched call is minted from the declared call's
token: it writes `X` alone and reads the same set. That is the declared call's own read, made
through another verb, and it gains nothing the outer call did not have. The dispatched call passes
the Gate as its own request, and the declared verb receives a refusal there as it receives any
refusal of a call it makes. That request says its read set is the declared one. The dispatched verb
need not declare anything, and a caller that calls it directly gets Rule 3. A declared verb's pull
request lists every verb it dispatches.

What a declared verb writes into `X` may carry what it read from the default set; that is what the
declaration is for, since an operation records the id, version and digest of the type it was opened
under. A declared verb's pull request names each field it copies into `X` from a record outside
`X`. A name found in more than one namespace of the read set is refused, never resolved by
precedence: `operation.open` refuses it as `ambiguous_type` and asks for `type_namespace`.

A declared verb called with no namespace named behaves exactly as an undeclared verb does. Every
verb that does not declare keeps Rule 3 unchanged when a caller calls it:
`list(namespace="ns-beta")` returns only `ns-beta`.

The declared verbs are `operation.open`, `operation.record`, `operation.import_records` (ADR-222
A10.5), which writes the named namespace and finds the types its operations pin in the default read
set, and `operation.propose` (ADR-222 A15.6, Amendment 23), which writes a proposal of a type in the
named namespace and reads the operations of the default read set, and `operation.approve` (ADR-222
A15.7), which writes an approval row in the named namespace and reads a type published in another
namespace of the default read set, and `operation.contract` (ADR-222 A25.5), which writes nothing
and lists the named namespace's approvals of a type it reads in the default read set, and `operation.conform` (ADR-222 A26.1), which writes
nothing and reads an operation of the named namespace against a type or proposal of the default
read set, and `operation.replay` (ADR-222 A38.4), which writes one scoreboard row in the named
namespace, finds the type it replays published there alone, and reads the operations it names in
the default read set together with the type each pins. The forms reads it dispatches are among
those `operation.frontier` dispatches.

The reads that load an operation together with the type it pins are declared as well:
`operation.frontier`, `operation.check`, `operation.bind`, `operation.trace`, `operation.traces`,
`operation.list` (with `trace` named it loads each operation it lists) and `operation.resolve`
(with `operation` named it loads that operation; with `type` named it finds the type in the read
set as `operation.open` does). For these seven, what is read in the read set of point 2 is the
type an operation pins and its step types (ADR-222 section 10); the named namespace keeps
its job of bounding which operations the call finds or lists. Each dispatches only reads of the
forms pack: `operation.frontier` dispatches `forms.terms`, `forms.subjects`, `forms.neighbourhood`
and `forms.check`, and `forms.resolve` as well for an operation opened with no type;
`operation.check` dispatches `forms.neighbourhood` for an operation opened with no type;
`operation.trace`, `operation.traces` and `operation.list` with `trace` dispatch `forms.subjects`
and `forms.neighbourhood`; `operation.resolve` dispatches `forms.subjects` and `forms.terms`; and
`operation.bind` dispatches none. An
operation held in another namespace of the read set is not found when a namespace is named, as
when the verb was undeclared, and nothing is written. `operation.bind` writes its binding only into
an operation of the named namespace. A typed operation whose type namespace is outside the read set
is refused, and the refusal names no record of that namespace. The bound on operations is for these
seven: `operation.propose` keeps reading the operations of a goal across the default read set
(ADR-222 A15.6).

Declaring any other verb is a change that names that verb in its own pull request, with the
arms below run for it.

Arms:

- (i) A caller whose default read set does not include `N` calls a declared verb with
  `namespace=X` and receives nothing from `N`: a type published only in `N` is refused as not
  found, and the refusal names no record of `N`.
- (ii) `list(namespace="X")` and every other undeclared multi-record read with `namespace=X`
  returns only `X`, as before.
- (iii) A declared verb called with `namespace=X` writes rows only into `X`, counted per namespace
  before and after the call.
- (iv) Arm (i) under a verified host that names the read set: the declared verb's read set is the
  set the host names for the request, never the configured list, and a namespace in the configured
  list but outside the host-named set gives nothing. For each declared verb: the gate request
  carries exactly that set as `read_set` and says the verb is declared; a namespace in the
  configured list but outside the set returns nothing; a gate that refuses that set refuses the
  call, with nothing read and nothing written. Control: the same call with no host-named set reads
  the configured list, and the second check fails.
- (v) Control: the same declared verb with no namespace named reads and writes as it does today.
- (vi) A declared verb reads the operation it appends to in `X` when `X` is outside the caller's
  default read set.
- (vii) A verb that a declared verb dispatches with no namespace of its own reads the default set
  and `X` and writes nothing outside `X`. Control: the same verb called by the caller with
  `namespace=X` reads only `X`.
- (viii) A gate that refuses declared requests refuses the declared call, with no row written and
  no record returned. Control: the same call with no namespace named passes that gate.
- (ix) Under a TenantGate that refuses writes to `X`, the declared call is refused and returns no
  record of `X`.
- (x) A type published under the same id in two namespaces of the read set is refused as
  ambiguous, and the refusal names both.

This also lifts the limit ADR-222 section 10 states for `operation.open` and `operation.record`,
and the one it stated for `operation.frontier`, `operation.check` and `operation.bind`.
`operation.propose` and `operation.replay` write the type namespace and read operation namespaces
under this declaration.

**Alternatives considered.**

- Every call that names a namespace reads the default set. Rejected: it ends Rule 3's precise read
  for every verb of every pack.
- A call parameter that widens the read. Rejected: a caller could turn it on for any verb.

**Consequences.** No behaviour change for an undeclared verb that a caller calls. A declared verb
called with a namespace named starts finding records it refused before. For the seven reads that
load an operation with its type, which operations a call finds does not change: an operation of
the named namespace whose type is published in another namespace of the read set is read with its
type, and a caller whose read set omits the type namespace is refused on reads of a typed operation,
where before the type was read whatever the read set held. Of these seven, `operation.resolve`
dispatches `forms.subjects` and `forms.terms` without a namespace, so they inherit its read set.
Their other Forms dispatches name a namespace and query only that namespace, which must be in the
call's read set.

**Refs.** #7238, #7239.

---

### Qualification: namespace bindings at the enrollment gate

**Status**: accepted 2026-12-06 (#7527), proposed 2026-12-04. It adds a policy to the static enrollment gate of
[ADR-129](ADR-129-fail-closed-gate-default.md) and three values to the gate request. A deployment
that configures no binding sees no change in behaviour or in its configuration fingerprint.

**What this is and what it is not.** A binding prevents accidental reads and writes. It is not a
boundary. The actor id a caller presents is asserted by the caller (a command-line flag, the
project configuration's `[actor] id`, or the `KHIVE_ACTOR` environment variable), and on a host
where every caller runs as one operating-system user the store file is readable without the
runtime. A binding stops an actor that names a bound namespace, or inherits it in its default read
set, without being bound to it. It does not stop a caller that presents another actor's id or reads
the file. Where the requirement is that a misbehaving caller cannot read a namespace, the boundary
is a separate store (Rule 9 point 4). Before a host with more than one user relies on bindings, the
actor id must be bound to the transport, so that a client cannot present an id the operator did not
assign to it; that is outside this qualification.

**Context.** The enrollment gate admits by actor and verb. Any enrolled actor reads a namespace by
naming it (Rule 3) or by listing it in `visible_namespaces` (Rule 3b), and the gate cannot refuse
either: the request it receives names the namespace the request is directed at (Rule 9 point 1),
not the namespace the call writes, and the read set is minted after the check and never shown to
it. A deployment that keeps one actor's private records in a namespace on a shared store has only
convention between those records and every other enrolled actor.

**Decision.**

1. **Bindings are gate configuration.** The `[gate]` table gains `namespace_bindings`, a list of
   rows, and `namespace_binding_mode`:

   ```toml
   [gate]
   granted_actors = ["actor-a", "actor-a:console", "actor-b"]
   namespace_binding_mode = "enforce" # or "observe"

   [[gate.namespace_bindings]]
   namespace = "private-a"
   read = ["actor-a", "actor-a:console"]
   write = ["actor-a", "actor-a:console"]
   ```

   Each row names one namespace exactly, with no pattern, and two lists of exact actor ids. Every
   actor in `write` is also in `read`, since a write of a namespace reads it (point 2): startup fails
   for a row whose `write` lists an actor its `read` leaves out, naming the namespace and the actor.
   The table stays closed: an unknown key fails startup. Startup also fails for a row naming
   `local`, for two rows naming one namespace, for bindings with no mode, and for a mode with no
   bindings. The unattributed caller never matches a binding, whatever `grant_unattributed` says,
   as an entry named `local` never enrolls it. The rows and the mode join the gate's configuration
   fingerprint; with no rows the fingerprint is the one the gate has today. These keys are live
   static configuration like the other `[gate]` keys, and join the import epoch of
   [ADR-143](ADR-143-store-held-caller-grants.md) section 5 when that ships. They are not records in
   the store, so no verb an enrolled actor can call writes them.

2. **The gate request says what the call reads and writes.** The gate request carries three values,
   each defaulted when absent so that a policy written against the current fields keeps parsing.
   `write_namespace` and `read_set` are new fields of `GateRequest`; `declared_default_read` is the
   key of the same name in the request's `context`, where dispatch already sets it, serialized only
   when true:

   - `write_namespace`: the namespace the call writes. It is the named namespace when the call names
     one, and otherwise the namespace the default path writes: `local` (Rule 0), or the actor's id
     for a `memory.remember` by an attributed caller, whatever its memory type. An unattributed
     caller's `memory.remember` writes `local`.
   - `read_set`: the namespaces the call's token will read, computed before the check by the same
     code that mints them: the named namespace alone (Rule 3); for a declared verb, the named
     namespace and the default read set (the qualification above); with no namespace named, `local`,
     the actor's own id and `visible_namespaces` (Rule 3b). A nested dispatch computes its own
     `read_set` the same way, from the identity it is dispatched with, and is checked against it
     (point 4).
   - `declared_default_read`: whether the verb is declared under the qualification above, read
     from `context.declared_default_read`.

   The `namespace` field keeps its meaning (Rule 9 point 1). Computing `read_set` reads no record.

   Some calls store rows somewhere other than a namespace this value names, or name a record of
   another namespace without writing it:

   - `comm.send` and `comm.reply` store the outbound and the inbound copy in the caller's token
     namespace, the named one or `local`; the recipient is a property of the stored row, not its
     namespace. The `write_namespace` of a send is therefore the sender's. Delivery to the actor
     whose id is `N` is not a write of `N`, and a binding on `N` never refuses mail to that actor.
     It follows that mail to that actor is stored in its senders' namespaces, outside `N`, and a
     binding on `N` does not keep that mail from other readers of those namespaces.
   - `brain.feedback` and `brain.auto_feedback` store their event in the caller's token namespace
     and name the judged record by id. Feedback on a record of `N` is not a write of `N`.
   - A scheduled action is checked when it is created, as a write of the namespace its event is
     stored in, and again each time it fires: the action is dispatched as its creator with that
     namespace injected as the named namespace, and a reminder is delivered on the default path
     with `local` as its namespace. Each firing is a dispatched call with its own three fields, so
     a binding added after the action was created refuses it when it fires.
   - `memory.apply_batch` by an attributed caller writes every row it creates, and the edges
     between them, in the actor's id, whether or not the call names a namespace. Its
     `write_namespace` is the actor's id.
   - A write by id, for example an update, delete or restore of a record, an edge update or delete,
     or an entity merge, resolves the record after the check and writes it in the record's stored
     namespace. Its `write_namespace` is the named or default namespace, never the record's; point
     5 says what follows.

   `memory.recall` with `include_source_id` resolves each hit's source among the caller's whole
   default read set even when the call names one namespace, and `knowledge.lint` reads that set
   too. Each reports so through `PackRuntime::reads_default_read_set`, and dispatch then puts the
   caller's whole default read set in the request's `read_set`, so a binding checks every
   namespace such a call can read.

   Every dispatched call carries a `write_namespace`, a verb that writes nothing included. A
   binding counts the request as a write of it only when the gate does not classify the verb as a
   read, so `list(namespace=N)` by an actor in `N`'s `read` list and outside its `write` list is
   admitted, and the control of arm (i) holds for such an actor.

3. **What a binding refuses.** For a bound namespace `N`, a request is a read of `N` when `N` is in
   its `read_set`, and a write of `N` when `N` is its `write_namespace`. A read by an actor not in
   `N`'s `read` list, or a write by an actor not in its `write` list, is refused as
   `namespace_not_bound`, naming the actor, `N` and the access (read or write). Nothing is read and
   nothing is written, and the refusal is recorded as any gate denial is. A refused read is never
   answered by dropping `N` from the read set: the call is refused whole.

4. **Where it is checked.** Every gate check carries the three fields, so the binding applies on
   every path that consults the gate: a dispatched call, each nested dispatch (which carries and
   is checked against the set it will read), and a token minted programmatically, where the primary
   namespace is checked as a write and a read and each extra visible namespace as a read. In addition,
   startup refuses a configuration whose `[actor] visible_namespaces`, or whose actor id, puts a
   bound namespace into the default read set of an actor not in that namespace's `read` list,
   naming the actor, the namespace and the access. A read set that arrives with a request (a
   daemon frame or an embedding host's identity) is checked per call.

5. **By-ID resolution is unchanged.** Rule 9 stands as written, points 1, 3 and 6 included: an
   id argument resolves with no namespace predicate and the request carries no resolved target. A
   binding therefore does not cover two things, and point 6 measures both:

   - Writes by id. An update, delete, restore or supersede of a record in `N`, named by its id with
     no namespace named, is admitted for any enrolled actor, whatever `N`'s `write` list says. The
     handler resolves the record and writes in its stored namespace after the check
     (`operations/edge_query.rs` `update_edge` and `delete_edge`, `operations/delete_restore.rs`),
     and the check sees only the call's `write_namespace`.
   - Reads by id. A read through an id argument, `get` among them, is likewise admitted for any
     enrolled actor, whatever `N`'s `read` list says.

   Records a call returns without the caller naming them are a multi-record read, not a by-ID
   one. `neighbors` and `traverse` return the edges and neighbour records in the caller's read
   scope, as point 2 of the accepted qualification on `neighbors` and `traverse` decides, so an
   actor outside `N`'s `read` list, whose read set cannot hold `N` (point 3), receives no record of
   `N` from them, in any projection (#7285). `get` on an edge also lists the notes that annotate it,
   and that list is a multi-record read as well: it holds only the notes in the caller's read scope
   (#7286).

6. **Observe mode.** With `namespace_binding_mode = "observe"` the gate admits every request a
   binding would refuse, and the dispatch audit row of that request carries `would_refuse` with the
   actor, the namespace and the access. At startup a configuration point 4 would refuse is reported
   in the boot disclosure and the daemon starts. In observe mode only, the dispatch audit row also
   carries one `would_refuse_by_id` entry for each record in a bound namespace that the call wrote
   by id while the actor is not in that namespace's `write` list (access write), and for each
   record in a bound namespace that the call returned while the actor is not in its `read` list
   (access read), whether the record was named by an id argument or reached by traversal. Each
   entry names the actor, the namespace, the access and the record id, and the parameter when the
   record was named by one. The namespaces are read from the handler's result after the call, and
   none of these calls is refused, in either mode (point 5). An id can reach a caller with no prior read of its record, since an
   edge is stamped `local` whatever its endpoints (Rule 3a), and these rows measure how often that
   happens. `enforce` refuses as points 3 and 4 say. Observe mode exists so an operator can read
   which actors reach a namespace before refusing any of them, and write the binding rows from
   those audit rows.

**Arms.** Each must-refuse arm has a control that passes on the same fixture.

- (i) Named read. An actor outside `N`'s `read` list calls `list(namespace=N)`: refused
  `namespace_not_bound`, naming the actor, `N` and read. Control: an actor in the list gets `N`'s rows.
- (ii) Configured default set. A configuration whose `[actor] id` is outside `N`'s `read` list and
  whose `visible_namespaces` lists `N` fails startup, naming the actor, `N` and read. Control: the
  same list under an actor in `N`'s `read` list starts.
- (iii) Default set from a request. A request identity outside the list that carries `N` in its
  visible set is refused per call. Controls: the same request under an actor in the list passes, and
  the same identity without `N` passes and reads `local`.
- (iv) Named write. An actor outside `N`'s `write` list calls `create(namespace=N)`: refused, and the
  count of rows in `N` is the same before and after. Control: an actor in the list writes one row.
- (v) Default write. With `N` equal to actor A's id and A outside `N`'s `write` list, A's
  `memory.remember` with no namespace named is refused naming `N` and write, for an episodic and a
  semantic memory alike. Control: the unattributed caller's `memory.remember`, admitted by
  `grant_unattributed`, writes `local` and passes.
- (vi) Write outside read. A row whose `write` lists an actor its `read` leaves out fails startup,
  naming the namespace and the actor. Control: the same row with that actor in both lists starts.
- (vii) Nested dispatch. A declared verb called with `namespace=X` by an actor outside `N`'s `read`
  list, with `N` in its default set, is refused and nests nothing. Under `observe` the same call
  runs and the dispatch it nests is a gate request of its own. Control: the same calls by an actor
  in the list pass under `enforce`, the outer call and the nested one each checked once.
- (viii) Programmatic mint. `authorize_with_visibility` with `N` as an extra visible namespace, for
  an actor outside the list, refuses naming `N`. Control: an actor in the list mints the token.
- (ix) By ID. An actor outside the list calls `get` with the id of a record in `N` and receives the
  record. This arm pins point 5; it is not a refusal.
- (x) No bindings. With no `namespace_bindings`, the fingerprint equals today's and every request of
  arms (i) to (v), (vii) and (viii) is admitted for every actor.
- (xi) Configuration. Startup fails for a row naming `local`, a duplicate row, an unknown key,
  bindings without a mode, and a mode without bindings. The unattributed caller is refused a read
  and a write of `N` when `grant_unattributed` admits it.
- (xii) Observe. Under `observe`, the requests of arms (i), (iii), (iv) and (v) are admitted, and
  each writes one audit row whose `would_refuse` names the actor, `N` and the access; the
  configuration of arm (ii) starts and is named in the boot disclosure. Control: the same requests
  by actors in the lists write no `would_refuse`, and under `enforce` the same requests are refused.
- (xiii) Observe by ID. Under `observe`, an actor outside `N`'s `read` list calls `get` with the id
  of a record in `N`, found through an edge in `local`: the record is returned and the audit row
  carries `would_refuse_by_id` naming the actor, `N` and the parameter. Controls: the same call by
  an actor in the list writes none, and under `enforce` the same call returns the record and writes
  none.
- (xiv) Mail to a bound actor. With `N` equal to actor B's id, an actor A outside `N`'s `write` and
  `read` lists sends to B under `enforce`: the send succeeds, both copies are stored in A's token
  namespace and none in `N`, and B's `comm.inbox` lists the message. Control: an actor in `N`'s
  `write` list sends the same message with the same outcome.
- (xv) Write by id. An actor outside `N`'s `write` list updates a record in `N` by its id with no
  namespace named: the update is applied under `enforce` and under `observe`, and under `observe`
  the audit row carries `would_refuse_by_id` naming the actor, `N`, write and the parameter.
  Controls: the same call by an actor in the list writes none, and under `enforce` writes none.
- (xvi) Returned by traversal. A note and an entity in `N` are each joined by an edge in `local` to
  a record in `local`. An actor outside `N`'s `read` list calls `neighbors` on the `local` record
  in each projection: neither record of `N` is among the hits, under `enforce` and under
  `observe`. Controls: a `local` neighbour of the same record is among the hits, and the same
  call by an actor in `N`'s `read` list returns both records of `N` (#7285).
- (xvii) Scheduled action. An actor outside `N`'s `write` list schedules an action with
  `namespace=N`: refused when it is created. An action scheduled in `N` by an actor in the list
  before a binding leaving that actor out is configured is refused when it fires. Control: an
  action scheduled and fired by an actor in the list runs.

**Alternatives considered.**

- Bindings as records in the store. Rejected: an enrolled actor could write itself a binding through
  the store it is bound out of, and the store-held grants of ADR-143 are where such records belong
  when they ship.
- Filter a bound namespace out of a read set instead of refusing. Rejected: the caller gets an
  answer shaped like an empty namespace and cannot tell it was refused.
- Resolve every id argument before the check and carry its namespace on the request. Rejected for
  this qualification: it amends Rule 9 points 1, 3 and 6 to close a reach that a binding which is
  not a boundary does not need to close.

**Consequences.** An operator can keep enrolled actors from naming or inheriting a namespace by
accident, and can measure who does before refusing anyone. The three request fields become part of
the gate's policy-input contract and are documented with it. `docs/configuration.md`'s statement
that no `[gate]` key names a namespace changes with the code that implements this.

**Refs.** ADR-018, ADR-129, ADR-143.

### Qualification: a read set chosen per request by a verified host

**Status**: accepted 2026-12-07 (#7567), proposed 2026-12-07. It adds one public dispatch entry and two types to `khive-runtime`,
carries the scope on `NamespaceToken` and `RequestIdentity`, and changes how dispatch treats a
visible namespace it cannot parse.

**Context.** A host that serves many projects of one tenant from one warm registry needs each
request to read only the namespaces of its own project. Such a host names one namespace on every
call, so its calls take the explicit-namespace path (Rule 3). That path reads the named namespace
alone, but it keeps the default read set beside it as the token's default-visible set, and some
reads screen against that set: `memory.recall` checks a hit's `source_id` against
`token.caller_read_set()` (`recall.rs` line 384), which is the named namespace followed by the
default-visible set. The default-visible set is built from Rule 3b, so it holds `local`, the
actor's own namespace and the registry's baked `visible_namespaces`, and it does not hold the
project's sibling namespace (its knowledge graph namespace beside its memory namespace). A recall
naming the project's memory namespace therefore screens out a source in the same project's
knowledge graph namespace, and admits one in the tenant's `local`. `dispatch_as` marks the actor as
verified but takes the baked lists; `dispatch_with_identity` takes a read set per request but does
not mark the actor as verified, and both add `local` and the actor's namespace. A registry per
project costs one warm registry per project.

**Decision.**

1. **A scoped entry.** `VerbRegistry::dispatch_as_with_scope(verb, params, verified_actor:
   VerifiedActor, scope: RequestScope)` dispatches one call as `dispatch_as` does, with the actor
   marked verified, and with the namespaces of `scope` in place of the registry's baked lists.
   Every entry of a `RequestScope` is a typed `Namespace`, so the dispatcher parses nothing from it
   and nothing in it can be dropped. `RequestScope::new(write, read, owned)` returns an error when
   `read` is empty, when `read` does not contain `write`, when an `owned` entry is not in `read`,
   when an `owned` entry is `local`, or when `owned` holds an entry twice; an entry listed twice in
   `read` is kept once, at its first position. `dispatch_as_with_scope` also refuses, before
   anything runs, a scope whose `owned` holds the verified actor's own id. These are the rules the
   configuration loader applies to `[actor] owned_namespaces`, plus one: owned outside read would
   be a write effect outside the set. Two configuration rules are met by construction: an entry
   always parses (it is typed), and the actor is always explicit (it is verified).

2. **The read set is exact.** A call under a scope reads the namespaces of `scope.read` and no
   other: the dispatcher adds neither `local` nor the actor's own namespace. A host that wants
   either read puts it in the set. This is the one place Rule 3b's additions do not apply.

3. **The default-visible set is `scope.read`, on every path.** On the explicit-namespace path the
   token's default-visible set is `scope.read`, not the Rule 3b set. So `caller_read_set()` of a
   scoped call naming P is P followed by the rest of `scope.read`, with no `local` and no actor
   namespace, and a `memory.recall` naming P admits a `source_id` in any namespace of `scope.read`
   and screens one outside it. Every other reader of the default-visible set sees the same set.

4. **A named namespace must be in the set.** A call under a scope that names `namespace` reads and
   writes that namespace (Rule 3) only when it is a member of `scope.read`. Otherwise it is refused
   before the gate check as invalid input naming the namespace, and nothing is read or written. An
   operation of a canonical change set names its namespace the same way and is held to the same
   rule: one outside `scope.read` refuses the whole change set, and none of its operations is applied. A
   declared verb (the qualification on a verb that writes the named namespace and reads the
   default read set) reads the named namespace and `scope.read`.

5. **Nested dispatch keeps the scope.** `RequestIdentity` and `NamespaceToken` carry the call's
   scope, and `RequestIdentity::from_token` copies it, so a nested dispatch made from a handler's
   token runs under the outer scope: it reads `scope.read`, is held to point 4 when it names a
   namespace, and when it names none writes its token's namespace, which is the outer call's named
   namespace or else `scope.write`, and is a member of `scope.read` either way. Without this copy a
   nested `dispatch_with_identity` would re-add `local` and the actor's namespace and write
   `local`. The scope is set only by `dispatch_as_with_scope` and copied by `from_token`;
   `NamespaceToken::with_namespace` keeps it whatever the new namespace. A nested dispatch from a
   token re-minted inside `scope.read` runs under the scope (`memory.recall` re-mints its token
   for a named namespace before its nested `brain.profile` and `brain.record_serve`); one from a
   token re-minted outside it, as a by-id act does for a record's own namespace, has that
   namespace as its own and is refused under point 4, so it never reads a wider set. It is
   never read from a daemon frame or from any other wire form: the daemon builds each call's
   identity from its frame with no scope (`daemon/connection.rs` lines 419-428), so a frame cannot
   produce a scoped call. The nested sites at the base, and what each does under a scope whose set
   lacks a namespace it names:
   - `dispatch_in_scope`, which `tool.call` uses to dispatch its target verb with the arguments
     the grant decided on: a `namespace` key in them is read as on any dispatch, and refused under
     point 4 when it is outside the set, as the direct call would be.
   - `dispatch_with_identity(RequestIdentity::from_token(token))` naming the token's own namespace
     or gate namespace: `brain.resolve`, `brain.profile` (from knowledge and from `memory.recall`),
     the knowledge feedback write, `brain.feedback` from memory, `brain.record_serve` from
     `memory.recall`, `comm.send` from the tool pack, and the git pack's nested `get`. Under a scope
     the token's namespace and gate namespace are members of `scope.read`, so none of these is
     refused.
   - `operation` forms pass a namespace the caller supplied, or none: refused under point 4 when
     the caller names one outside the set, as the direct call would be.
   - No non-test nested site names `local` itself. The scheduled replay builds its own identity
     with namespace `local` and no visible set; it runs from the drain, never inside a scoped call,
     so a scope cannot reach it.

6. **Default writes go to `scope.write`.** A call under a scope that names no namespace writes
   `scope.write` where Rule 0 would write `local`:
   - Every handler that writes `token.namespace()` (knowledge graph create, gtd, comm, knowledge,
     brain and the rest): `scope.write`.
   - `memory.remember` writes the named namespace, else the attributed actor's id, else `local`:
     under a scope, the named namespace, else `scope.write`. Memory is the only pack at the base
     that overrides `write_namespace`.
   - `memory.apply_batch` writes the actor's namespace: under a scope, `scope.write`.
   - `comm.send` stores the sender's copy and the recipient's inbound row both in
     `token.namespace()`: under a scope both rows land in `scope.write`. A recipient sees such a
     message only when its own read set holds `scope.write`.
   - The audit event row of a call is written in the gate request's `namespace`: under a scope,
     the call's write namespace (`scope.write`, or the named namespace).
   - An edge with no namespace of its own takes the stamping token's namespace (Rule 3a):
     `scope.write`.
   - The gtd task hook links a task's `depends_on` edges with a token for the namespace in the
     create arguments, and every caller writes the creating token's namespace into those arguments
     before the hook runs (knowledge graph create, its bulk writes and stream batches), so under a
     scope the edges land in `scope.write` beside the task, and an unscoped create writes them
     where it does today. `gtd.assign` links them with its own token. gtd's own audit events are
     written in the stored task's namespace, so they follow the task.

   `owned` replaces the registry's `owned_namespaces` for the call.

7. **The gate sees the scope.** The gate request of a scoped call carries `scope.read` as its
   `read_set`, the namespace the call writes (`scope.write`, or the named namespace) as its
   `write_namespace`, and that same namespace as its `namespace` (Rule 9 point 1).

8. **Who bounds the set.** The host is trusted for the read set as it is for the actor: both are
   Rust-side arguments that only code holding a `VerbRegistry` can pass, and the runtime compares
   neither with any baked list. `dispatch_with_identity` has carried a per-request read set on the
   same trust since ADR-096, and this qualification writes it down for both entries. The
   runtime-side bound is the gate. When namespace bindings run in `enforce` mode, a call whose
   `read_set` holds a bound namespace whose `read` list leaves the actor out is refused whole as
   `namespace_not_bound`, and so is a call whose `write_namespace` is bound with the actor outside
   its `write` list (the qualification on namespace bindings, point 3). A namespace with no binding
   is not bounded by the runtime at all, and bindings are static `[gate]` configuration, so a host
   that wants the runtime to bound every project namespace configures one binding per namespace or
   installs a policy gate that reads `read_set`.

9. **By-ID reach is unchanged, for reads and writes.** Rule 9 stands as written: an id argument
   resolves with no namespace predicate, so a scoped call that names the id of a record outside
   `scope.read` reads it, and `update`, `delete`, `restore` and `link` by such an id succeed as
   Rule 2 has it, as the bindings qualification point 5 says for bound namespaces. The scope bounds
   what a call lists, searches, recalls and traverses, and where it writes by default, not what it
   reaches by id. A host that treats a project as an access boundary checks the ids a request
   carries itself.

10. **A visible namespace that does not parse is refused.** Before this qualification an entry of
    `RequestIdentity.visible_namespaces` that failed `Namespace::parse` was dropped with a warning
    on the ordinary dispatch path, the intercepted read path and the registry search path, so the
    call read a smaller set and returned an answer shaped like a complete one. Such an entry now
    refuses the call as invalid input naming the entry, on all three paths. Where it is caught: a
    client whose identity comes from its own configuration never sends one, because configuration
    load refuses an unparseable `visible_namespaces` entry at start; a daemon builds the identity of
    each call from the frame's `visible_namespaces` as sent, so a frame holding one is refused for
    that call and the next well-formed frame is served. An `owned_namespaces` entry that does not
    parse is still dropped: an owned namespace lost that way surfaces as a refused write, not as a
    quietly smaller answer.

**Arms.** Each must-refuse arm has a control on the same fixture.

- (i) Exact set. Under scope `read = [P]`, `write = P`, `list` returns P's rows and none of
  `local`'s, the host actor's namespace or the registry actor's namespace. Control: with `local`
  added to `read`, the same call also returns `local`'s rows.
- (ii) Scope construction. `RequestScope::new` returns an error, and no call is dispatched, for
  each of: an empty `read`; `write` outside `read`; an `owned` entry outside `read`; an `owned`
  entry `local`; an `owned` entry listed twice. `dispatch_as_with_scope` refuses a scope whose
  `owned` holds the verified actor's id, and nothing runs. Control: the same scope with `owned` a
  distinct subset of `read` that leaves out `local` and the actor's id dispatches.
- (iii) Named namespace outside the set. `list(namespace=Q)` under scope `[P]` is refused naming Q
  before the gate is asked. Control: `list(namespace=P)` passes.
- (iv) Default writes. Under scope `write = P` with no namespace named, each of `create`,
  `memory.remember`, `memory.apply_batch` and `comm.send` adds its rows to P and none to `local`
  or the actor's namespace (for `comm.send`, the sender copy and the recipient's inbound row both
  in P); the call's audit row is in P; a task created with `depends_on`, through `gtd.assign` and
  through `create`, has its edge in P. Control: the same calls through `dispatch_as` with no scope
  write where they write today.
- (v) Verified actor. The handler's token reports the scoped call's actor as verified, and an
  `actor` key in `params` does not change it.
- (vi) Nested dispatch. Under a scope: a nested dispatch from `RequestIdentity::from_token` inside
  the call reads `scope.read` and not `local`, a nested call through `dispatch_in_scope` naming a
  namespace outside the set is refused naming it, and a nested call naming no namespace writes its
  token's namespace. Control: the same nested calls naming a member of the set pass.
- (vii) Gate input. A capturing gate receives `read_set` equal to `scope.read` and
  `write_namespace` equal to `scope.write`.
- (viii) By ID. Under scope `[P]`, `get` with the id of a record in Q returns it, and `update` by
  that id changes it. This arm pins point 9; it is not a refusal.
- (ix) Unparseable visible namespace. `dispatch_with_identity` with an unparseable entry in
  `visible_namespaces` is refused naming the entry, on the ordinary, intercepted-read and search
  paths; a daemon frame holding one is refused for that call and the next well-formed frame is
  served. A frame carrying a scope key is served unscoped. Control: the same identity with the
  entry removed passes.
- (x) Bound under enforce. A scoped call whose `read` holds a namespace bound with the actor
  outside its `read` list is refused `namespace_not_bound`, and so is one whose `write` is bound
  with the actor outside its `write` list. Control: actors in the lists pass.
- (xi) The cloud case. Under scope `read = [P_kg, P_mem]`, `write = P_mem`,
  `memory.recall(namespace=P_mem)` returns a memory whose `source_id` is a record in P_kg, and
  screens one whose `source_id` is a record in Q outside the set. Control on the same fixture: the
  same recall through `dispatch_with_identity` naming P_mem screens the P_kg source, which is the
  failure this qualification removes.

**Alternatives considered.**

- A ceiling baked into the registry, with the request set required to be a subset of it. Rejected:
  the ceiling is the per-project bake the scoped entry exists to avoid, and with one ceiling per
  tenant it bounds nothing between that tenant's projects.
- Keep Rule 3b's additions under a scope. Rejected: every project would read the tenant's `local`
  and the actor's own namespace.
- Leave the default write at `local`. Rejected: a project's records would land in a namespace its
  own reads exclude, beside every other project's.
- Leave `owned` independent of `read`. Rejected: a write effect would land outside the set the call
  is bounded to.

**Consequences.** One registry can serve many projects with per-request isolation of
multi-record reads and of default writes, bounded by the host and, for bound namespaces under
`enforce`, by the gate; reach by id is not isolated, and a host that needs that checks ids itself.
A host that already checks every id against the project before dispatch keeps that check: the
scoped entry replaces nothing a host does today. Following point 6, mail sent from a scoped call is
stored in `scope.write` and is read by a recipient whose read set holds it, and mail stored in
`local` is not visible to a scoped call unless the host puts `local` in the set.
`crates/khive-runtime/docs/api/pack.md` states the host trust for `dispatch_as`,
`dispatch_with_identity` and the scoped entry.

**Refs.** ADR-096, ADR-129, the qualification on namespace bindings.

### Qualification: a short id prefix resolves within the caller's read set

**Status**: accepted 2026-12-13 (#7920), proposed 2026-12-13. It changes how a short id prefix resolves on every parameter that
accepts one. A full UUID keeps Rules 2 and 9 as written.

**Context.** A short prefix names no record until a lookup picks one, so resolving it is a search.
Today three lookups coexist, and the same prefix can resolve differently from one verb to the next:

- **Unfiltered**, with no namespace predicate: the Rule 9 parameters (`get`, `update`, `delete`,
  `restore`, `merge`, `link`, the gtd `complete` and `transition` ids, and the brain `feedback` and
  `auto_feedback` targets), and beside them `attach(id)`, the edge and annotation references of
  `create`, the id stage of `resolve`, the ids of `apply_changeset`, gtd's `duplicate_of` on
  `transition` and `tasks`, the git pack's project anchor, and the knowledge pack's `get`, which
  resolves a prefix over atoms and domains through its own statement.
- **Primary namespace only**: `neighbors(node_id)`, `traverse(roots)`, message references in the
  generic reads, the task references of `gtd.assign`, `memory.remember(source_id)`, the comm ids of
  `read`, `reply`, `thread` and `withheld_body`, `schedule.cancel`, the session ids of `resume`
  and `export`, tool references by id and `tool.unregister`, and the knowledge pack's other id
  parameters.
- **Pack tables** resolved through `resolve_prefix_in`, with a scope each caller states.

An unfiltered prefix searches namespaces the caller cannot list, and its answer (one match, none,
or ambiguous) tells the caller whether a record with that prefix exists there. A primary-only
prefix refuses a record the caller reads through its visible set.

**Decision.**

1. **A full UUID is unchanged.** It is used as given, as Rules 2 and 9 state, and the message
   qualification still applies to reads.
2. **Every prefix resolves within the read set.** On every parameter that accepts a short prefix,
   the lookup covers the caller's read set: the primary namespace with the Rule 3b visible set, or
   the set a verified host names for the call. One runtime resolver serves every pack. The
   unfiltered and primary-only prefix helpers are removed, and the implementation names each
   removed helper and each call site it moves.
3. **Two or more matches refuse.** The refusal states how many records in the read set match and
   the namespaces that hold them, and asks for a longer prefix or the full id. It names no record.
4. **No match refuses with the same answer everywhere.** The refusal says that no record in the read
   set matches and asks for the full id. It does not say whether a record with that prefix exists
   outside the read set.
5. **Resolution is not a grant.** A prefix resolved inside the read set authorizes nothing. The Gate
   still decides the request, and each write keeps its own namespace checks (Rule 9's
   qualifications, the memory edge rules, `restore`'s comparison).
6. **The entity-name fallback is unchanged.** Where a verb resolves an entity name, it keeps the
   caller's primary namespace.

**Effect on Rule 9.** Its sentences that a prefix on an unscoped-by-ID parameter resolves through an
unfiltered lookup, and that some parameters resolve a prefix within the primary namespace, are
replaced by point 2. Its population of unscoped-by-ID parameters stands for full UUIDs.

**Tests.** The kg cross-namespace prefix cases and the knowledge prefix case change: a prefix of a
record in a visible namespace resolves, a prefix that matches only outside the read set refuses with
the point 4 answer, and the full UUID of that record still reads. Two records sharing a prefix in two
visible namespaces refuse with a count of two and both namespaces. A comm and a schedule prefix of a
record in a visible namespace resolve. A test fails when any handler resolves a prefix other than
through the read-set resolver.

**Alternatives considered.**

- Keep the unfiltered prefix. Rejected: a prefix is a search, and Rule 3b bounds searches.
- Move every prefix to the primary namespace. Rejected: it refuses records the caller already reads
  through its visible set, so a prefix would fail where a list of the same records succeeds.
- Scope full UUIDs too. Rejected: Rule 2 holds, and the boundary between tenants is the store
  (Rule 9 point 4).

**Refs.** Rules 2, 3b and 9, the qualification on a read set chosen per request by a verified host.

### Qualification: an id resolves within the caller's read set

**Status**: accepted 2026-12-13 (#7936), proposed 2026-12-13. It changes how an id resolves on every parameter that declares a by-ID
resolution contract, for reads and for writes, full UUID and short prefix alike. It replaces Rule 2.

**Decision.**

1. **An id resolves within the read set.** Every parameter whose schema declares a by-ID resolution
   contract resolves its id, full UUID or short prefix, within the caller's read set. A record outside
   that set resolves as not found: the same error, and the same absence of reads, writes and recorded
   events, as an id that names nothing. That answer is indistinguishable from an absent id in its fields
   and in what is recorded. A prefix that matches only records outside the set gets the same answer: it
   does not refuse as ambiguous and names no count. The read set is the one the request uses for
   multi-record reads (the primary namespace with the Rule 3b visible set, the single namespace an
   explicit `namespace` argument names, or the set a verified host names for the call). For a call
   that writes, and only for that call, the namespace the request writes is added. A call that only
   reads resolves ids within the multi-record read set alone; admission to write a namespace gives no
   read of it. Under today's rules no caller writes a namespace outside its multi-record read set
   (Rule 3b holds `local` and the actor's own namespace, an explicit `namespace` argument is the read
   set, and a host's `scope.read` contains `scope.write`), so the limit changes no current call and
   holds if a later rule lets the two differ. This holds on every storage backend.

   The namespace the request writes is fixed for the call before any id is looked up: it is the
   token's write namespace (`'local'` by default, Rule 0), or the explicit `namespace` argument once
   the rules that admit a write there have admitted it (Rule 3, the gate, and namespace bindings where
   an operator configured them). It is never taken from a record an id resolves to. A named namespace
   those rules refuse is refused as today and adds nothing to the set. The order is fixed: the write
   namespace is established and admitted, then the read set is formed, then the id is looked up. An
   explicit `namespace` argument already scopes the call's reads to that namespace under Rule 3, so
   resolving an id there is the only reach the write namespace adds. That reach follows the caller's
   admission to write there, which an update or delete in that namespace needs to resolve its id; it
   does not come from the visible set.
2. **The population is the contract, not a verb list.** The closed list of contracts is the
   `IdResolutionMode` enum in `khive-types` (`src/pack.rs`). Each declared mode reads as follows:
   - `NotApplicable`: not an id parameter; this qualification does not apply.
   - `UnscopedById`: a full UUID resolves within the read set by point 1, and a prefix by the
     short-prefix qualification.
   - `PrefixScopedToPrimary`: the full UUID resolves within the read set by point 1, and a prefix by
     the short-prefix qualification.
   - `FullAndPrefixScopedToPrimary` and `FullUuidOnlyScopedToPrimary`: these already resolve within
     the primary namespace only and keep that narrower scope.
   - `UnscopedFullUuidOnly`: a parameter that names a record to resolve resolves its full UUID within
     the read set by point 1. A parameter that is a filter operand follows the rule below instead.
   - `EdgeOrEventTarget`, which `list(target_id)` declares. On the edge arm a full UUID resolves within
     the read set by point 1, a prefix by the short-prefix qualification, and an entity name keeps
     point 6 of that qualification. The event arm is a filter operand: an exact full subject UUID over
     the event rows of the caller's own namespace, matching any subject including knowledge atoms,
     with no graph lookup and no graph record required.

   A parameter that resolves a record is in the population. A parameter that is an equality operand
   of a filter is not a resolution: it takes a full UUID only, looks nothing up, and matches the stored
   reference as given, and the read rules apply to the rows the filter returns, as they do on every
   list. `gtd.tasks(context_entity_id)`, which still matches a retained reference after its context
   entity is deleted, `list(kind=event)` with `session_id`, `observed` or `selected`, `comm.inbox(thread_id)`
   and the event arm of `list(target_id)` are filter operands. Each parameter's description says which
   of the two it is, and no lookup is added to a filter operand.

   Today the population covers `get`, `update`, `delete`, `restore`, `merge` (`into_id`, `from_id`),
   `link` (`source_id`, `target_id`), the annotation and edge-target ids of `create` and `count`, the
   `neighbors` and `traverse` anchors, the edge arm of `list(target_id)`, the gtd lifecycle ids, the
   brain `feedback` and `auto_feedback` targets, and the by-ID parameters of the memory, comm, git,
   knowledge and web packs. A parameter added later joins the population by declaring one of these
   contracts, and a mode added to the enum is added to this list in the same change. The declared mode
   names are unchanged; what they resolve is decided in one runtime resolver.
3. **A write resolves the same way.** A write by id resolves within the read set, then keeps its own
   namespace checks: `restore`'s ownership comparison, `merge`'s same-namespace guard (Rule 5), the
   placement rule for edges between memory rows and the `supersedes` rule of ADR-021 Delta 4. Resolving
   a record does not widen where a write may land.
4. **What is unchanged.** The visible set works as configured: a caller whose visible set holds a
   namespace reads that namespace's records by id. `annotates` still crosses substrates, so a note may
   annotate an entity, an edge or an event, with both ends inside the read set. The message
   qualification still applies and stays narrower. Attribution, query filtering and the gate's inputs
   are unchanged.
5. **Rule 9.** Point 1 stands: the gate's input stays request-side, and this rule is a predicate in id
   resolution, not a field on the gate request. Point 2 is replaced: two callers whose read sets do not
   overlap cannot reach each other's records by id over one store. Point 3 stands, and this
   qualification declares no shared-store tenant shape: the store stays the tenant boundary (point 4),
   and the namespace holds inside one store. Point 6 is replaced: the check is one predicate in id
   resolution, applied wherever a by-ID contract is declared, and a test that enumerates every
   registered parameter keeps a verb added later from skipping it.
6. **Tests**, on SQLite and on Postgres, for every parameter in the population, read from the verb
   registry:
   - (a) an id from a namespace outside the read set answers not found, and nothing is read, written
     or recorded; on a parameter that accepts a prefix, a prefix that matches only records outside
     the set answers the same;
   - (b) the same id from a caller whose visible set holds that namespace resolves;
   - (c) a write that resolves keeps its ownership refusal;
   - (d) a `link` or `merge` with one end inside the read set and one outside is refused as not found
     for the outside end, and nothing is written for the inside end;
   - (e) `list(target_id)` on both arms: on the edge arm, a full UUID or a prefix of a target outside
     the read set returns no edges and an entity name resolves in the primary namespace only; on the
     event arm, a subject UUID returns the caller's own event rows for that subject, a knowledge atom
     subject included, with no graph record, and no event row of another namespace;
   - (f) filter operands: a visible task whose context entity was deleted is still listed by
     `gtd.tasks(context_entity_id)`, and a task in a namespace outside the read set is not;
   - (g) a caller admitted to write a namespace outside its multi-record read set gets not found from
     `get` on an id there, and its update of that id resolves; no configuration admits such a caller
     today, so the test builds that token directly.

   Removing the predicate turns (a) red for every parameter that resolves a record.

**Effect on other text.** Rule 2 is replaced by point 1. In Rule 9, the opening paragraph, the
population paragraph and the paragraph on how an id resolves read with points 1 and 2 in place of
their statements that an id resolves without a namespace check, and points 2 and 6 are replaced as
point 5 says. Rule 3b's bullet on by-ID ops reads with point 1. Point 1 of the qualification on
`neighbors` and `traverse` is replaced: an anchor outside the read set is refused as not found, and
its in-scope edges are not returned. Point 5 of the qualification on namespace bindings and point 9 of
the qualification on a read set chosen by a verified host read with point 1: an id outside the read
set is not found for reads and writes. In the qualification on short id prefixes, point 1 and the
rejected alternative of scoping full UUIDs are replaced by point 1 here.

**Refs.** Rules 2, 3b, 5 and 9, the qualifications on `neighbors` and `traverse`, namespace bindings, a
read set chosen per request by a verified host, and short id prefixes; ADR-021 Deltas 3 and 4.

---

## Decision

### Rule 8 — Pack backends with principal-scoped isolation (additive carve-out)

A pack MAY declare a backend whose correct trust model is principal-scoped isolation rather
than shared attribution. In such a backend, every read and write is scoped server-side to the
authenticated principal; storage is partitioned by principal. This is a property of the pack's
backend, not a global namespace rule.

The following constraints apply:

1. **The shared local substrate is unaffected.** Rules 0 through 7 apply in full to the
   KG, memory, gtd, brain, schedule, and knowledge packs and to any pack that uses the
   shared SQLite backend. No post-fetch namespace check is added to by-ID ops beyond the two
   write-effect comparisons named in Rule 9's qualifications (`restore`'s ownership comparison and
   the memory-edge placement rule of ADR-021 Delta 3, which Delta 4 extends to the row a `supersedes`
   write names); neither decides access to a record. The Gate
   remains the single enforcement seam for the shared substrate.

2. **A pack with a principal-scoped backend carries its own isolation contract.** That
   contract is defined in the pack's dedicated ADR, not in ADR-007. ADR-007 authorizes the
   carve-out; the pack ADR specifies the mechanism, authentication model, migration path, and
   failure modes.

3. **The broker's server-side principal scope is the Gate for that backend.** ADR-007
   Rule 4 states that "authorization enforced at one seam: the Gate." A remote broker that
   enforces per-principal scope server-side is an instance of that Gate for its own backend.
   This is consistent with Rule 4, not a contradiction of it. The Gate is a replaceable
   trait; a broker backend is a Gate implementation with a specific authentication protocol.

4. **This does not reintroduce the prior v1 bug pattern.** The v1 bug was post-fetch
   `record.namespace == caller_namespace` checks on by-ID ops of the shared substrate —
   inline namespace equality checks scattered through handlers and stores. Rule 8 is about
   a backend whose isolation is enforced at connection time, not at per-record read time.
   No by-ID namespace check is added anywhere in the shared substrate layer, other than those two
   write-effect comparisons, which compare stored namespaces with each other or with the
   gate-checked write namespace and never gate a read. Under ADR-021 Delta 4 the placement rule also
   compares a superseded row's stored namespace with the shared `local` namespace and with the caller's declared
   `owned_namespaces`; that is still a write-effect comparison and still never gates a read.

5. **The local degenerate case of such a pack is a view-layer scope, not a security
   boundary.** When a principal-scoped pack runs against the shared local SQLite backend
   (the OSS single-machine deployment), per-principal scope is implemented as a view-layer
   filter on attribution columns (such as `to_actor` in the comm pack). This is correct for
   single-machine use where all actors are co-located and trusted. It is explicitly NOT the
   security model for a multi-machine deployment. A deployment that uses the shared substrate
   for such a pack must document this limitation.

6. **Actor identity plumbing is a shared prerequisite.** For both the local view-layer
   scope and the remote authenticated broker to work correctly, the runtime must carry a
   distinct actor identity per caller beyond the namespace string. This shipped as issue #75
   (commit `f1061d27`); `RuntimeConfig.actor_id` and the token-mint sites now carry a
   configured `ActorRef` per lambda, falling back to `ActorRef::anonymous()`'s `"local"` id
   for undecorated callers. The forthcoming ADR-053 implementation is the broader
   ActorStore/SessionStore extension of this same identity model, not the prerequisite for
   the local view-layer scope, which is already active (see ADR-063 "Current State").

**The comm pack is the first pack invoking this carve-out.** Its isolation contract is
specified in ADR-063.

### Rule 9 — Tenant isolation is a storage-layer property, not a property of this surface (Rev 8, additive)

_Points 2 and 6, and the statements below that an id resolves without a namespace check, are amended in Rev 9 by
the [qualification on by-ID resolution](#qualification-an-id-resolves-within-the-callers-read-set)._

Rules 1 and 2 make by-ID resolution namespace-agnostic: a globally unique id resolves without a
namespace check at the store, the runtime or the handler. Rule 9 states the deployment consequence,
so that the absence of a check is read as the design it is rather than as an omission to repair.

**The population is every parameter that declares the unscoped-by-ID contract, not a list of verbs.**
The schema declares it per parameter. Today twelve parameters across ten verbs carry it:
`get(id)`, `update(id)`, `delete(id)`, `restore(id)`, `merge(into_id)` and `merge(from_id)`,
`link(source_id)` and `link(target_id)`, the gtd pack's lifecycle ids on `complete(id)` and
`transition(id)`, and the brain pack's `feedback(target_id)` and the deprecated
`emit(target_id)`. Any parameter added later under the same contract joins the population by
carrying it, which is why the rule is written against the contract rather than against the names.

Qualifications apply because the declaration governs _resolution_ and not everything that follows
it. `restore` resolves by id unscoped and then compares the resolved record's namespace against
the caller's, refusing a mismatch, so unscoped resolution is not unscoped effect for that verb —
read the handler, not only the declaration. An edge whose source and target are both memory rows
is qualified the same way ([ADR-021 Delta 3](ADR-021-memory-pack.md#delta-3-an-edge-between-memory-rows-lives-in-its-source-rows-namespace-2026-11-04)):
`link` resolves both ids unscoped, then compares the source row's stored namespace with the request's
write namespace and refuses a mismatch, and `restore` of such an edge compares the edge's stored
namespace with its source row's. Under [ADR-021 Delta 4](ADR-021-memory-pack.md#delta-4-every-writer-of-a-supersede-applies-the-old-row-namespace-rule-2026-11-14), the same comparison also
covers the memory row a `supersedes` write names, for the writes Delta 4 rule 2 lists: each compares that row's stored
namespace with the write namespace under the batch old-row rule. The comparison applies only when the named row is a memory row and the relation is `supersedes`;
the id is still resolved without a namespace check, and every other `link(target_id)` keeps the unscoped contract. These comparisons decide where an edge may be written, never who
may reach a record; the gate still decides the request. And the contract has narrower siblings on other verbs:
several parameters declare prefix-scoped-to-primary resolution instead, `neighbors(node_id)` among
them, where the _prefix_ form resolves within the caller's primary namespace while a full UUID is
still unchecked. Those are smaller openings rather than exceptions to the rule.

For generic reads, the [message qualification](#qualification-mailbox-scoped-generic-message-reads)
additionally withholds message copies and direct references outside the caller's mailbox, even
when the id is a full UUID. This does not add a namespace predicate to by-ID resolution.

**How an id resolves, since Rule 3b's visible set makes the difference load-bearing.** A full UUID is
used as given. A short prefix on a parameter carrying this contract resolves through an unfiltered
lookup: no namespace predicate at all, not the caller's visible set. Visibility-bounded resolution
and unfiltered resolution are different reaches, and only the unscoped-by-ID parameters take the
second one. `context_entity_id` on the gtd task writes is the first parameter to take the first: it resolves a full UUID within the call's read set and refuses an id outside that set exactly as it refuses an id that names nothing ([ADR-019 Amendment 12](ADR-019-gtd-pack.md#amendment-12-2026-12-05-context-entity-resolves-within-the-read-set-7406)).

Rule 3b's visible set governs multi-record reads; it does not narrow by-ID resolution,
and a deployment must not read it as if it did. The prefix-scoped parameters noted above are the
narrower case. The entity-name fallback, where a verb has one, does scope to the caller's primary
namespace.

1. **The gate's input contract is request-side.** A gate check receives the acting actor, a
   namespace, the verb, the raw arguments, and a context value. It does not receive the namespace
   of the record an id argument resolves to, and nothing resolves that record before the check
   runs. A policy behind the Gate can therefore refuse a verb, or refuse a caller, or refuse an
   argument shape. It cannot refuse a target.

   The namespace field is the namespace the request is **directed at**, which is not the same as
   the authenticated caller's scope: it defaults to the identity's namespace and is then replaced
   by an explicit `namespace` argument when the call carries one, before the check runs. The
   authenticated principal is the actor field. A policy that authorizes by comparing the namespace
   field alone is therefore satisfiable by naming a different namespace in the arguments; a policy
   that means "this principal may act here" has to bind the actor to the namespace itself.

2. **So the bare surface over a shared store isolates nothing between namespaces for by-ID ops.**
   Two callers holding different namespace strings against one store can read, update, delete and
   link each other's records by id. This is Rule 2 working as specified, observed from the
   deployment side.

3. **A namespace-scoped credential over a shared store is not a supported deployment shape.** A
   deployment that hands two tenants two namespace values against one store has no tenant boundary,
   and no configuration of the Gate supplies one, because of point 1.

4. **The supported multi-tenant shape is one store per tenant.** Isolation is established below the
   surface, before a request reaches a verb: a tenant's requests reach a store that holds only that
   tenant's data, so a by-id op cannot name a record it should not see. The embedder owns this, and
   nothing in this repository can enforce it for them: there is no guard here that refuses a shared
   store, so an embedder who wants one must build the refusal at the layer that configures the
   backend. Stating the requirement is the most this surface can do.

5. **Namespace keeps its stated jobs.** Attribution, query filtering, a policy input describing the
   _request_ rather than the principal behind it, and the Rule 3b visible-set read scope. Rule 8's principal-scoped pack backends are
   unaffected: their isolation is a connection-time property of the backend, which is point 4 applied
   to one pack rather than to the store.

6. **No check is added by this rule.** Not in the store SQL, not in the runtime, not in a handler,
   not as a resolved-target field on the gate request. A per-record namespace equality check on a
   shared store is the v1 bug pattern Rule 2 removed; adding one back as "defence in depth" would
   restore its cost and its inconsistency (present on the verbs someone remembered, absent on the
   next verb added) while still not being the boundary. The boundary is the store.

---

## Supersession Map (Rev 7 additions)

| Document                       | Status           | Change from Rev 7                                                                                  |
| ------------------------------ | ---------------- | -------------------------------------------------------------------------------------------------- |
| ADR-007 Rev 6 (prior revision) | Retained in full | Rule 8 is additive; Rules 0-7, including the Rev 6 Rule 0 episodic-memory amendment, are unchanged |
| ADR-057                        | No conflict      | Rev 7 formalizes the isolation model that ADR-057's actor-addressed delivery implies               |
| ADR-063                        | New companion    | Specifies the comm pack isolation contract authorized by this Rule 8 carve-out                     |

---

## Alternatives Considered

| Alternative                                                            | Disposition                                                                                                                                                              |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Amend ADR-007 Rules 0-7 globally to allow per-pack namespace carry     | Rejected. This would re-open the Rev 3 debate and potentially undo the "all packs no-carry" decision. Rule 8 is a carve-out for a specific backend type, not a reversal. |
| Define the comm isolation contract in ADR-007 directly                 | Rejected. ADR-007 is a cross-cutting substrate contract. Per-pack backend contracts belong in their own ADRs (ADR-028 pattern).                                          |
| Treat the remote broker as a pure platform crate with no ADR           | Rejected. A transport that enforces per-principal scope is an architectural decision; it requires an ADR per the project standard.                                       |
| Apply Option A (local filter as security model) for both OSS and cloud | Rejected for cloud. See ADR-063 §Alternatives for the full argument; the short form is: a shared store filter is bypassable by any client with store access.             |

---

## Consequences

### Positive

- ADR-007's "namespace = attribution, never a storage boundary" holds for the shared
  substrate without exception.
- Packs that need a multi-principal backend (comm, future cloud-tier packs) have a
  principled home for their isolation contract.
- The architecture allows the OSS degenerate case (view-layer filter) and the cloud case
  (authenticated broker) to coexist behind the same pack verb surface.

### Negative

- Two isolation models now exist: attribution-only for the shared substrate; principal-scoped
  for declared broker backends. Contributors must read the pack's own ADR to know which
  model applies.
- The local degenerate case for the comm pack is not a security boundary. This must be
  documented clearly in ADR-063 and in operational documentation.

---

## References

- ADR-007 Rev 6 — all prior rules (Rules 0-7, including the Rev 6 Rule 0 episodic-memory
  amendment), fully retained.
- ADR-028 — Pack-Scoped Backends; the mechanism by which a pack declares a distinct backend.
- ADR-057 — Comm Actor-Addressed Delivery; the first implementation that exposed the need
  for this carve-out.
- ADR-063 — Comm Pack Principal Model and Remote Backend Isolation; the pack ADR that this
  rule authorizes.
- Issue #75 — Actor identity on every request; the prerequisite for the local view-layer
  scope to activate in the shared namespace. SHIPPED, commit `f1061d27`.
- PR #213 (issues #199/#200) — closed the anonymous-caller inbox leak by making the
  `to_actor` filter unconditional; commit `091231cd`.

---

# ADR-007 Rev 6: Namespace as Attribution-Only Open String — Dumb Storage, Single Gate, Operator-Configured Read Visibility, Per-Actor Episodic Memory

**Status**: Accepted/Ratified (2026-06-19)
**Date**: 2026-06-19
**Authors**: khive maintainers
**Amends**: ADR-007-namespace.md (replaces v1 base text, both 2026-05 amendments, Rev 2, Rev 3 read-scope clause; Rev 6 amends the Rev 4 Rule 0 write-default for episodic memory)
**Supersedes (partial)**: ADR-050 §"Decision"; ADR-059 §"Decision" and §"Visibility tiers"
**Superseded-by-none**: ADR-053 (ActorStore, SessionStore, actor threading) survives in full
**ADR chain**: ADR-018 (Gate trait, single dispatch site) | ADR-014 (curation, merge semantics)
| ADR-002 (edge cascade, no dangling refs) | ADR-021 (memory pack, episodic vs semantic routing)

**Rev 6 summary (2026-06-19)**: Carves one exception out of the Rule 0 write default. Through
Rev 4, every write pinned `namespace = 'local'` by default (the actor identity contributed only
to the read visible-set, never to the write namespace). Rev 6 amends that default for a single
write path: an episodic memory write (`memory.remember` with `memory_type = episodic`) stamps
`namespace = the caller's actor id` (`token.actor().id`) by default, rather than the shared
`'local'` pool. Semantic memory writes are unchanged: they continue to stamp `token.namespace()`
(the shared pool, `'local'` by default). An explicit `namespace=` request parameter continues to
override the write namespace for both memory types, exactly as in Rule 3. This carve-out is
attribution plus view-layer visibility, not a storage boundary: the store performs no
`record.namespace == caller_namespace` check (the prior-v1 pattern PR-A1 removed, which must not
return), by-ID ops stay namespace-agnostic (Rule 2), and the actor-stamped episodic memory
becomes visible purely through the existing Rev-4 read visible-set fanout
(`{local} ∪ {actor.id} ∪ {actor.visible_namespaces}`). It is backward-compatible: an anonymous
actor has id `'local'` (`ActorRef::anonymous`), so with no `[actor]` configured the episodic
write namespace resolves to `'local'`, byte-identical to pre-Rev-6 behavior. The carve-out takes
effect only once a real actor is configured and threaded into `token.actor()`. Recall needs no
change: the Rev-4 fanout already returns actor.id-stamped memories on both the FTS path and the
ANN post-filter path. The Gate (ADR-018) remains the single trust seam. All other Rev 4 / Rev 3
rules are retained verbatim. See the Rev 6 amendment to Rule 0 below and Rule 3 (memory routing).

**Rev 4 summary (2026-06-17)**: Generalizes the Rev 3 default read scope. Rev 3 fixed the
default multi-record read scope at exactly `['local']`, with an explicit `namespace=` request
parameter as the only escape. Rev 4 widens the default read scope to `['local'] ∪
visible_namespaces`, where `visible_namespaces` is assembled at config load from two sources:
the operator-configured `[actor] visible_namespaces` list in `khive.toml`, and the configured
`[actor] id` when it is non-`'local'` (folded in, deduplicated). `'local'` is always included.
With neither configured (the default), behavior is identical to Rev 3 — fully
backward-compatible. Writes are unchanged (still pin `'local'` by default, explicit
`namespace=` escape unchanged), by-ID ops are unchanged (namespace-agnostic, Rule 2), and the
Gate remains the single enforcement seam. Rev 4 deliberately AMENDS the Rev 3
"attribution-only" reading of `[actor] id` (Rule 0): a non-`'local'` actor identity now
contributes to the DEFAULT READ visible-set. It still never routes writes and never sets
`default_namespace`. This is read-augmentation, not the actor-as-namespace isolation Rev 3
rejected: it only ever ADDS namespaces to what a default read sees — it never hides records,
never silos, and never breaks by-ID resolution (the failure modes of the rejected model, which
hid data behind per-actor partitions for both reads and writes). Rev 4 obviates the
Rev-3-pending PR-A2/PR-F relabel backfill: legacy non-`'local'` rows become visible by
configuring `[actor] id` or `visible_namespaces`, without mutating stored attribution. See
Rule 3b.

**Rev 3 summary (2026-06-17)**: Promoted from Proposed to Accepted/Ratified. Closes the two
Rev-2-deferred per-pack carry questions as NO-CARRY: comm = no-carry (reverses the Rev-2 "leans
yes"); memory = no-carry (resolves the Rev-2 "undecided"). All seven production packs store in
the single shared "local" namespace by default. Per-actor distinction is a view-layer tag, never
a namespace partition. Edge namespace is attribution-only, stamped "local" by default, never an
isolation mechanism; the ADR-059 three-column filter is rejected. ADR-059 remains withdrawn.
(Rev 4 retains all Rev 3 rules; it generalizes only the Rule 3 default read scope.)

---

## Context

khive accumulated four namespace documents in the v1 series that disagree on what namespace is
for. ADR-007 v1 base text treated namespace as a type-level authorization proof
(NamespaceToken, NamespaceView, by-ID post-fetch checks). The 2026-05-25 amendment introduced
AllowAllGate as the default gate. The 2026-05-27 Namespace-by-Layer amendment split packs into
two routing groups. ADR-050 proposed removing the KG-pack token rebinding introduced by that
split. ADR-059 drafted a three-tier visibility model.

The accepted design resolves the divergence: namespace is attribution, not isolation. Storage is
dumb. The Gate is the one enforcement seam.

PR-A1 (commit 2607e263, merged 2026-06-16) shipped the by-ID half: all ensure_namespace /
ensure_namespace_visible post-fetch checks removed from get_entity, get_note, delete_entity,
delete_note, update_entity, update_note, update_edge, delete_edge. The multi-record half
(list, search, recall, neighbors, traverse, query) is also collapsed to the single shared
"local" set at dispatch: VerbRegistry::dispatch mints the storage token with an empty
extra-visible set and primary = "local" (pack.rs, verified). What remains is a one-time data
backfill (PR-A2/PR-F): relabeling the stranded non-"local" base rows to "local" and reindexing
FTS5/ANN, so the already-collapsed query scope actually returns them.

This ADR does not specify multi-actor isolation topology. That is behind the Gate trait and
addressed in ADR-068. This ADR specifies the namespace contract and the seam that operator
Gate implementations plug into.

---

## Decision

### Rule 0 — One shared brain, one namespace

khive's default deployment is a single shared brain: one SQLite file, one namespace
("local"), all lambdas and agents reading and writing together.

Actor identity (lambda:khive, lambda:leo, agent:*, user:operator) is attribution only: stamped on
write records and gate-request context, available for logging, filtering, and operator policy
input. It never silently becomes the storage namespace and never gates by-ID access.

Config-layer realization: the `[actor] id` config key is attribution only and does not set
`default_namespace`. `runtime_config_from_khive_config` preserves whatever the caller resolved
into the base config (an explicit `--namespace` / `KHIVE_NAMESPACE`, else `local`), regardless
of which actor is configured. That resolved value becomes the registry's `default_namespace`,
which reaches the gate as policy context only: a write that names no namespace still stores in
`local`, as the dispatch boundary paragraph under Rule 3 states, so a deployment configured with
another namespace writes there only through an explicit `namespace=` parameter. Threading actor
identity onto write records is deferred to
ADR-053; until that lands, `[actor] id` is inert at the storage layer. This is the
distinction Rule 0 turns on: a caller may target a named namespace per request, but the actor a
deployment is configured as must not route storage on its own.

An operator-supplied namespace on the invoking surface is caller input: `kkernel exec --namespace
<ns>` and the Python client's session `namespace` each forward it as the `namespace` argument of
every operation that names none, so those operations read and write `<ns>` as an explicit
`namespace=` does. An operation's own `namespace` wins. The flag's default, `local`, forwards
nothing, as a client session with no namespace forwards nothing. Actor identity and configuration
still never route storage.

Source: project guidance: the local system is a single shared brain, with one namespace
(`local`) and every lambda / agent / subagent reading and writing it.

**Rev 6 amendment to Rule 0 (episodic memory writes stamp the actor id by default).** Rule 0
continues to hold for every write path EXCEPT one: an episodic memory write
(`memory.remember` with `memory_type = episodic`, or the equivalent
`create(kind="memory", properties={"memory_type": "episodic"})`) stamps
`namespace = token.actor().id` by default, rather than the shared `'local'` pool. This is the
single carve-out from the prior "writes always pin `'local'`" default. It is bounded as follows:

The generic-create equivalence above is qualified by the
[memory-creation admission decision](#qualification-memory-creation-admission).
That decision leaves the `memory.remember` routing rules below unchanged.

- Scope is episodic memory only. Semantic memory writes (`memory_type = semantic`) are
  unchanged: they stamp `token.namespace()` (the shared pool, `'local'` by default). All
  non-memory writes (KG entities, edges, notes, tasks, comm, schedule, brain) are unchanged and
  continue to pin `'local'` by default per the unamended Rule 0.
- An explicit `namespace=` request parameter overrides the write namespace for both memory
  types, identical to the Rule 3 escape. `memory.remember(..., namespace="ns-x")` writes to
  exactly `ns-x` regardless of `memory_type`. The actor-id default applies only when no explicit
  `namespace=` is supplied.
- This is attribution plus view-layer visibility, not a storage boundary. The store performs no
  `record.namespace == caller_namespace` check at any layer (the prior-v1 pattern PR-A1 removed
  must not return). By-ID ops remain namespace-agnostic (Rule 2): an episodic memory written
  under `lambda:leo` is fetchable, updatable, and deletable by UUID with no namespace check. The
  actor-stamped episodic memory becomes _visible_ to a default recall purely through the existing
  Rev-4 read visible-set fanout (`{local} ∪ {actor.id} ∪ {actor.visible_namespaces}`, Rule 3b),
  not through any storage partition.
- Backward-compatible. An anonymous actor has id `'local'` (`ActorRef::anonymous` returns
  `kind = "anonymous"`, `id = "local"`). With no `[actor]` configured, the caller is the
  anonymous actor, so the episodic write namespace resolves to `'local'`, byte-identical to
  pre-Rev-6 behavior. The carve-out takes effect only once a real actor id is configured and
  threaded onto the request token via `token.actor()` (the actor-identity threading from
  ADR-053). Until a non-`'local'` actor is configured, this amendment is inert.

Rationale: an episodic memory is a specific actor's lived experience. Attributing it to that
actor, and keeping it private to that actor's default recall view, matches what episodic memory
is. A semantic memory is distilled, shareable knowledge and belongs in the common pool. Per-actor
episodic plus shared semantic is the intended model. The prior Rule 0 text ("writes always pin
`'local'`") predates this episodic/semantic distinction; it stamped both memory types into the
shared pool, which conflated one actor's experience with the common knowledge base. Rev 6 closes
that gap for the episodic path while leaving the semantic path, and every other write path,
unchanged.

This is not the actor-as-namespace isolation Rev 3 rejected. The rejected model derived the
storage namespace from actor identity for ALL writes and confined ALL reads to a per-actor
partition, coupling identity to storage, hiding records, and breaking the shared brain and by-ID
resolution. Rev 6 changes only the episodic-memory write default, leaves every other write path
on `'local'`, never confines a read to a partition, never hides records behind a namespace check,
and keeps by-ID ops global. Visibility is restored additively by the Rule 3b read fanout, which
only ever shows MORE, never less.

### Rule 1 — Storage is dumb

Stores (khive-db, khive-storage traits) are unscoped database connections. Namespace is a
column on every record, written as-is from the record struct. Stores execute what they are
told.

- Multi-record methods (list, search, FTS, vector search, neighbors, traverse, query) accept
  namespace as a caller-supplied parameter used in the SQL WHERE clause.
- By-ID methods (get, update, delete, upsert) use WHERE id = ? only. No namespace equality
  check in the store or in the runtime above it.

Source: v0 archive ADR-007-namespace-as-open-string.md (2026-05-15) rules 1-4 ("stores are
unscoped database connections"), re-affirmed for v1.

No inline namespace == checks in handlers or stores are permitted. No per-namespace storage
partitioning. These make the Gate redundant — the exact regression this seam exists to prevent.

### Rule 2 — By-ID ops are namespace-agnostic (SHIPPED, PR-A1)

_Replaced in Rev 9 by the [qualification on by-ID resolution](#qualification-an-id-resolves-within-the-callers-read-set):
an id resolves within the caller's read set._

get, update, delete by UUID resolve a globally-unique UUID with no namespace check at any
layer: not in the store SQL, not in the runtime post-fetch check, not in the pack handler.

For reads, `message` notes and direct edge references carry the
[mailbox-view qualification](#qualification-mailbox-scoped-generic-message-reads). Other record
kinds retain their declared by-ID behavior; the qualification concerns the message read view.

Status: SHIPPED in commit 2607e263. Covered by regression tests added in that PR.

Affected functions confirmed clean post-PR-A1 (operations.rs): get_entity,
get_entity_including_deleted, get_note_including_deleted, delete_entity, delete_note,
update_entity, update_note, update_edge, delete_edge.

### Rule 3 — Multi-record ops scope to the single shared "local" set (routing SHIPPED; data backfill pending)

CHANGE FROM ADR-007 v1: The 2026-05-27 Namespace-by-Layer amendment routed memory, gtd, comm,
brain, and schedule multi-record ops by actor namespace ("WHERE namespace = <actor_namespace>"),
while routing KG and knowledge to "local". This contradicted Rule 0: framing per-pack actor
routing as "explicit pack policy" re-introduced the exact actor-as-namespace isolation coupling
the accepted design removed. Memory is live-audited as bulk "local", and cross-lambda learning
via memory.recall over one pool depends on the shared store.

Accepted Rev 3 decision (2026-06-17): ALL packs are NO-CARRY. There is no per-pack namespace
carry, now or planned. This closes the two questions that Rev 2 left deferred to Rev 3:

- Comm is NO-CARRY (reverses the Rev-2 "leans yes"). Messages are inherently actor-addressed,
  but actor addressing is a view-layer tag filter on `from_actor`/`to_actor` in message
  properties (ADR-057), not a namespace partition. Both copies of a comm.send stay in the
  caller's namespace (`"local"` by default); the actor label is attribution only.
- Memory is NO-CARRY (resolves the Rev-2 "undecided"). The memory pool is shared, and
  cross-lambda recall via memory.recall over one pool is the intended behavior. Per-actor
  distinction on memory reads is a view-layer filter on `actor_id` attribution (deferred to
  ADR-053); it does not become a namespace partition.

Under this ADR: list, search, recall, neighbors, traverse, and query for ALL packs pass
WHERE namespace = 'local' by default. The single exception is an explicit `namespace=` request
parameter (a caller may deliberately read a named set, e.g. `list(namespace="lambda:khive")`
or `create(namespace="ns-beta")`), which routes that one operation to the named set. There is
no per-pack actor routing, and `default_namespace` (the actor/config identity) does NOT route
storage: it reaches the gate as policy context, but the storage token stays "local" unless the
caller named a namespace explicitly.

The dispatch boundary (VerbRegistry::dispatch, pack.rs) mints the storage token with primary =
the explicit `namespace=` parameter when present, else `Namespace::local()`. The "local" pin is
the default; the explicit parameter is the only escape.

Per-actor distinctions for operational packs are view-layer tag filters, not namespace
partitions:

- GTD: filter by the `assignee` column (tag or field), not by namespace.
- Comm: actor addressing uses `from_actor`/`to_actor` in message `properties` (ADR-057,
  implemented). Both copies of a comm.send stay in the caller's namespace ("local"). Actor
  label is attribution only; namespace carry is NO.
- Memory: recall reads operate over the caller's read visible-set
  (`{local} ∪ {actor.id} ∪ {actor.visible_namespaces}`, Rule 3b); cross-lambda recall over the
  shared pool is the intended behavior for the namespaces in that set. Per-actor read distinction
  is also available as a view-layer filter on the `actor_id` attribution column when an
  owner-scoped view is needed. The `actor_id` attribution column is deferred to ADR-053; interim
  attribution is via `properties`. Write routing is per-`memory_type` (Rev 6): a semantic write
  stamps `'local'` (namespace carry is NO, unchanged), while an episodic write stamps the
  caller's actor id by default (the single Rev 6 carve-out from the Rule 0 write default). An
  explicit `namespace=` overrides both. See the Rev 6 amendment to Rule 0 and ADR-021 §10.
- Brain: profile resolution is its own scoping mechanism (brain.resolve, profile bindings),
  independent of namespace. Namespace carry is NO.
- Schedule: attribution columns carry the scheduling actor; namespace is "local". Namespace
  carry is NO.
- KG / knowledge: shared "local" store. Namespace carry was NO (confirmed in Rev 2; unchanged).

This dissolves the Rule 0 vs Rule 3 contradiction present in the prior amendment and
resolves the memory-pack scoping incoherence. The Rev-2
deferred carry questions for comm and memory are now closed: both are NO-CARRY.

Status: implemented. VerbRegistry::dispatch mints the storage token with primary = the explicit
`namespace=` parameter when present, else `Namespace::local()`; `default_namespace` feeds only
the gate request, never the storage token. `runtime_config_from_khive_config` treats `[actor] id`
as attribution only. The earlier pin of `Namespace::local()` at the dispatch mint site (PR #159)
applied unconditionally — collapsing even an explicit parameter and so breaking namespace
isolation between caller-named sets — and is superseded by this explicit-parameter escape.

### Rule 3b — Default read scope MAY be widened by an operator-configured visible set (Rev 4)

CHANGE FROM Rev 3: Rev 3 fixed the default multi-record read scope at exactly `['local']`. Rev 4
generalizes it. The default read scope (the scope applied when no explicit `namespace=` request
parameter is supplied) is:

```
['local'] ∪ visible_namespaces
```

where `visible_namespaces` is assembled at config load from two sources: the
operator-configured `[actor] visible_namespaces` list in `khive.toml`, and the configured
`[actor] id` when it is non-`'local'` (folded in, deduplicated; an actor.id of `'local'` adds
nothing since `'local'` is always present). `'local'` is always a member, whether or not it
appears in either source. When neither source contributes a non-`'local'` namespace, the
default read scope is exactly `['local']`, identical to Rev 3. The widening is therefore
opt-in: a deployment that configures neither `[actor] id` nor `[actor] visible_namespaces`
keeps Rev 3 behavior verbatim.
Daemon request ingress applies the same fold once to forwarded visibility, adding the
unmodified actor id only when it parses as a non-`'local'` namespace and is not already
present, without changing explicit `namespace=` scope or replayed token identities.
Since 2026-09-09 that fold lives where the registry mints the request token, the one seam every
identity path shares (config load, a daemon frame, a scheduled replay, an embedding host); daemon
ingress forwards the frame's visibility list as sent, and the outcome is unchanged for it.

The scope applies to all multi-record reads for all packs: list, search, recall, neighbors,
traverse, query. The runtime supplies the set to the store as a `WHERE namespace IN (...)`
filter. Storage stays dumb (Rule 1): the set is caller/config-supplied, not actor-derived
routing, and the store executes the filter it is told.

What Rev 4 does NOT change:

- Writes. The write namespace is `'local'` by default, or the explicit `namespace=` parameter
  when present. `visible_namespaces` does NOT widen the write namespace. Rule 0 holds: actor
  identity never becomes the storage namespace, and a non-`'local'` `[actor] id` does not route
  writes. (A non-`'local'` `[actor] id` does, however, contribute to the default READ
  visible-set — see the Rev 4 amendment to Rule 0 above and Rule 3b.)
- The explicit `namespace=X` escape (Rule 3). An explicit request parameter scopes that one
  operation to exactly `[X]` for both read and write. It is the precise-targeting escape and is
  NOT widened by `visible_namespaces`: `list(namespace="ns-beta")` returns only `ns-beta`,
  never `ns-beta ∪ local ∪ visible_namespaces`. This preserves the ability to read a single
  named set precisely.
- By-ID ops (Rule 2). get, update, delete, merge by UUID remain namespace-agnostic in how they resolve an id;
  merge also keeps its same-namespace guard (Rule 5).
- The Gate (Rule 4). Authorization remains a single seam. `visible_namespaces` is a
  configuration convenience, not an authorization mechanism. A TenantGate continues to
  mint the read-visibility set from the authenticated identity, independent of this config
  field.

Why this is not the rejected actor-routing (Rev 3 Rule 0, ADR-059): the rejected model derived
the storage namespace from actor IDENTITY for BOTH writes and reads — writes followed `[actor]
id` into a per-actor partition and reads were confined to it, coupling identity to storage,
hiding records behind partitions, and breaking by-ID resolution and the shared brain. Rev 4
lets `[actor] id` contribute ONLY to the default READ visible-set, and only ever additively:
writes still pin `'local'` (never an actor partition), `'local'` is always included, by-ID ops
stay namespace-agnostic, and records keep their stored namespace (nothing is relabeled).
Read-augmentation cannot reproduce the rejected model's failures because it only ever shows
MORE, never hides, silos, or reroutes. The visible-set is a caller/config-supplied
generalization of the Rule 1 multi-record namespace parameter from a single value to a set,
applied to the default read path.

Relation to the Rev 3 data backfill: Rev 3 §Consequences flagged a pending PR-A2/PR-F relabel
of stranded non-`'local'` base rows to `'local'` (a live data mutation with no automatic
rollback) so the local-only scope would return them. Rev 4 makes that backfill unnecessary for
visibility: configuring `visible_namespaces` to include those namespaces makes the legacy rows
visible without rewriting their stored attribution. Per the "data vs view" principle, the
invisibility of legacy rows is a read-scope (view) problem; the correct fix is to widen the read
scope, not to mutate stored attribution. A deployment MAY still consolidate namespaces via
curation verbs as a deliberate data decision, but it is no longer required to restore
visibility.

Status: see implementation note in Rule 3 §Status. The visible-set machinery
(NamespaceToken.visible, operations.rs multi-namespace read fanout over
token.visible_namespaces(), VerbRegistryBuilder::with_visible_namespaces, server.rs config
plumbing) was already present from the shared-brain visible-set work; Rev 4 connects it by
minting the dispatch token with the configured visible set on the default (no-explicit-param)
read path instead of an empty extra-visible set.

### Rule 3a — Edge namespace is attribution-only, never isolation

Every edge record carries a `namespace` column. By default, that column is stamped "local".
Edge namespace is attribution only: it records who created the edge. It is not an
isolation mechanism and is not used for access control.

The ADR-059 "three-column edge-visibility filter" — filtering on edge.namespace AND
source_entity.namespace AND target_entity.namespace — is REJECTED and remains rejected. No
per-edge namespace-join appears in any query, in any deployment. The graph is
shared structure; no actor "owns" an edge via namespace.

Edge namespace is NOT derived from the endpoints. The B1 storage-schema fact from ADR-059
(edge carries its own namespace column, not derived from endpoints) is retained
as a storage-schema description, not as an isolation mechanism.

Source: ADR-059 §"Context" — confirms scheme B1 (edge carries its
own namespace column). That storage fact is accurate. What ADR-059's decision built on top of
it (the three-column visibility filter) is withdrawn.

### Rule 4 — Authorization enforced at one seam: the Gate

VerbRegistry::dispatch (crates/khive-runtime/src/pack.rs) calls self.gate.check(&gate_req)
before every verb invocation. This is the single enforcement point.

- Default gate: AllowAllGate — every request passes. Zero embedded cost.
- Deployed with multi-actor isolation: a TenantGate implementation (a custom crate behind the
  Gate trait) validates the authenticated identity and enforces per-actor namespace access.
- No policy DSL ships in khive. khive-gate-rego is a dev-dep only; operator policy lives
  behind the Gate trait, outside this repository.

The gate call is live code, not dead code. It is the seam that allows a permissive default
and an isolation-enforcing Gate implementation to share the same binary without structural
change.

**Namespace clarification.** Namespace is attribution and a gate policy-input — never a
storage boundary. The invariant is absolute regardless of Gate implementation:
storage is never partitioned by namespace, and by-ID ops resolve a globally-unique UUID with
no namespace check. _(Corrected in Rev 8: this passage previously continued "The only
difference between a permissive and an isolating deployment is which Gate is installed." For by-ID
ops that is false in the direction that matters — no Gate isolates them, because of the input
contract stated next. The difference a Gate makes is which callers and verbs are admitted; the
difference isolation makes is which store the caller reaches. See Rule 9.)_ The gate receives
the acting actor, the request namespace, the verb, the raw arguments and a context value, and
returns allow/deny. _(Corrected in Rev 8: this sentence previously read "and the target records'
attribution as policy input". The request type carries the namespace the request is directed at and
the unresolved arguments; no record is fetched before the check, so no target attribution is
available to a policy. Rule 9 states what follows from that, including why that namespace is not
the same thing as the authenticated caller's scope.)_

- AllowAllGate ignores all of it and returns allow.
- A TenantGate MAY key policy on the request namespace string (or any attribution field it
  receives). That is the gate reading namespace as policy input — not storage partitioning on it.
  _(Corrected in Rev 8: this bullet previously read "MAY key per-tenant isolation on the namespace
  string". It cannot, for two reasons. The target of a by-ID op is never presented to it, so what it
  keys is admission rather than isolation; and the value it keys on is the namespace the request is
  directed at, which an explicit `namespace` argument sets, so a policy resting on that value alone
  is satisfiable by naming another namespace. A policy that means "this principal may act here"
  binds the actor to the namespace. Per-tenant isolation is the storage-layer property of Rule 9
  point 4.)_

How an operator's gate maps authenticated identities to allow/deny is operator policy,
implemented behind the trait. This ADR specifies only the gate's input contract and the
storage invariants all deployments preserve. "Namespace never becomes the storage namespace"
is absolute. "Namespace may be a gate's policy key" is consistent with it: a policy input
is not a storage boundary.

Source: project guidance: the `Gate` is a replaceable trait, and the runtime consults it on
every verb dispatch as the single authorization boundary.

### Rule 5 — Merge semantics: same-namespace guard survives as substrate check, not isolation

CHANGE FROM ADR-007 v1: The v1 base text and Namespace-by-Layer amendment defended the
merge_entity same-namespace guard on the grounds that it prevents merging a "local KG entity
with an actor-scoped operational note." That scenario is structurally impossible: entities and
notes are different substrates merged by different verbs (merge_entity vs merge_note), regardless
of namespace values. In an
all-"local" world the guard is circular ("local" == "local") and is dead code with respect to
isolation.

This ADR retains the guard as merge semantics (ADR-014 curation), specifically as a
same-substrate deduplication quality gate, not as an isolation mechanism. It does not prevent
anything in the current deployment. It is dead-but-harmless and may be cleaned up in a future
PR. It must not be defended as isolation.

Source: curation.rs line 2908-2910 ("a merge-semantic constraint, not tenant isolation").

### Rule 6 — Namespace type: open string with validated factory

Namespace is a string-backed newtype. The validated factory Namespace::parse(s) is the
construction surface (non-empty, length <= 256, character set [a-zA-Z0-9\-_:.], no trailing
separator, no empty segments). Namespace::local() returns the "local" singleton.

Structural validation from ADR-007 v1 is retained. It is not isolation machinery; it prevents
accidental garbage in the namespace column.

Removed from scope vs ADR-007 v1:

- NamespaceToken as a proof-of-authorization for by-ID access (superseded by Rule 2).
- NamespaceView wrapper that gates coordinator access (superseded by Rule 2).
- Timing oracle mitigation (returning identical errors for "wrong namespace" vs "not found")
  because by-ID ops no longer do namespace checks.
- NamespaceGrants, AuthContext, PrincipalId types from the base text — authorization types
  behind the Gate trait, outside this repository.
- Read-by-ID namespace post-fetch verification. SHIPPED removed by PR-A1.

NamespaceToken may be retained as the attribution carrier passed into pack handlers (it carries
actor, namespace, visible-set metadata), but it is no longer a by-ID access guard.

### Rule 7 — Attribution stamping

Writes stamp namespace, actor_id, and actor_kind on records from the dispatch context.
Attribution is informational: queryable, filterable, loggable, and available to the gate as
policy input. It does not route storage.

---

## Supersession Map

| Document                                          | Status                      | Superseded clauses                                                                                                                                                                                                                            | Surviving clauses                                                                                                                                                                          |
| ------------------------------------------------- | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| ADR-007 v1 base text (this file, prior revision)  | Superseded (Rev 3 replaces) | NamespaceToken as by-ID guard; NamespaceView; Read-by-ID namespace check; Timing oracle mitigation; NamespaceGrants / AuthContext / PrincipalId                                                                                               | Namespace::parse structural validation; "No Default"; Namespace vs backend independent axes; Hierarchy helper naming utility                                                               |
| ADR-007 2026-05-25 amendment                      | Superseded (Rev 3 replaces) | Two-model framing (collapsed: the default is one model; operator-supplied Gate adds isolation)                                                                                                                                                | AllowAllGate as default gate; [actor] id as attribution config; 4-tier config search path; display_name advisory-only                                                                      |
| ADR-007 2026-05-27 amendment (Namespace-by-Layer) | Superseded (Rev 3 replaces) | KG-pack namespace override via token.with_namespace(); per-pack actor namespace routing for memory/gtd/comm — this ADR replaces routing with view-layer tag filters                                                                           | None; the routing intent is now stated correctly in Rule 3                                                                                                                                 |
| ADR-007 Rev 2 (2026-06-16)                        | Superseded (Rev 3 replaces) | Status: Proposed; Rev-3-deferred comm carry question ("leans yes"); Rev-3-deferred memory carry question ("undecided")                                                                                                                        | All substantive rules 0-7 (retained and sharpened); PR-A1 shipped status                                                                                                                   |
| ADR-050                                           | Partially superseded        | Decision: removal of KG-pack override (this ADR absorbs and confirms)                                                                                                                                                                         | Context: documents the override as a historical bug; Rationale "Why not token rebinding"                                                                                                   |
| ADR-053                                           | Survives in full            | No conflict                                                                                                                                                                                                                                   | All: ActorStore, SessionStore, DispatchRequest, actor threading. Attribution threading is orthogonal to namespace isolation.                                                               |
| ADR-059 (withdrawn)                               | Withdrawn before acceptance | Decision: visibility tiers (shared + private + proposal-only); three-column edge-visibility filter; subagents submit proposals; legacy "local" maps to private namespace. The three-column filter (Rule 3a) is rejected and remains rejected. | B1 storage-schema fact: edge carries its own namespace column, not derived from endpoints. Retained as a storage fact in Rule 3a; the isolation mechanism built on top of it is withdrawn. |

Note on ADR-058: PR #143 proposes a new ADR-058 for the brain posterior read-path. That
number is orthogonal to the namespace work. The supersession map above does not reference
ADR-058 because this ADR does not touch the brain read-path. PR #143 may proceed without
collision.

---

## Alternatives Considered

| Alternative                                                  | Pros                                                           | Cons                                                                                                                 | Disposition                                                                                                                                                                                 |
| ------------------------------------------------------------ | -------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Keep ADR-007 v1 NamespaceToken as by-ID guard                | Type-safe isolation proof                                      | Incompatible with dumb-storage contract; removed by PR-A1                                                            | Rejected, SHIPPED removal                                                                                                                                                                   |
| Per-pack actor namespace routing (Namespace-by-Layer Rule 3) | Preserves operational separation for gtd/comm                  | Contradicts Rule 0; breaks cross-lambda memory.recall; live audit shows memory is already "local"                    | Rejected in full. Blanket form rejected in Rev 2; narrow comm-only carry and memory carry both closed as NO-CARRY by the 2026-06-17 Rev 3 decision. No per-pack carry exists or is planned. |
| ADR-059 three-tier visibility model                          | Supports cooperative multi-lambda with fine-grained boundaries | Extra complexity; per-edge namespace-join query; "local" becomes ambiguous; conflicts with "one shared brain" ruling | Withdrawn before acceptance (ADR-007 Rev 2). Withdrawn status reaffirmed by Rev 3.                                                                                                          |
| ADR-059 three-column edge visibility filter                  | Prevents edge-induced namespace leaks                          | Complexity; joins across three namespace columns on every edge query; incompatible with "edges are shared structure" | Rejected (Rule 3a). Edge namespace is attribution-only, stamped "local" by default. No per-edge namespace-join at any tier.                                                                 |
| New ADR instead of amending ADR-007                          | Clean slate                                                    | Leaves conflicting ADR-007 as active on main                                                                         | Rejected; amend in place                                                                                                                                                                    |
| Namespace as pure write-stamp, no SQL filter anywhere        | Simplest storage                                               | Removes legitimate tag-based view filtering for gtd assignee, comm addressing                                        | Rejected; view-layer filtering is correct, namespace-routing is not                                                                                                                         |

---

## Consequences

### Positive

- By-ID ops are namespace-agnostic (SHIPPED). Agents can reach any record they know the UUID of.
- Storage is dumb: no authorization logic at the store or runtime-post-fetch layer.
- Gate is the single enforcement seam: tenant isolation is one Gate implementation swap.
- "local" as the universal namespace means cross-project KG edges and cross-lambda memory.recall
  work without gymnastics.
- Memory pool is shared: lambdas learn from each other's recalled experience.
- Removes the KG-pack token rebinding bug (ADR-050 context) that caused cross-tenant bleed.
- Removes the Rule 0/Rule 3 contradiction present in the prior amendment.

### Negative

- PR-A2/PR-F require a full reindex, not just a WHERE-clause change: FTS5 is physically
  per-namespace and ANN snapshots are per-namespace graph blobs, both regenerated from the
  relabeled base rows. Vector base data needs no movement (vec_* tables are per-model,
  namespace-agnostic — live-DB verified). Higher-cost than the prior amendment implied, but a
  single reindex pass is the mechanism.
- PR-F is a live-data mutation with no automatic rollback. Requires snapshot discipline.
- The dispatch routing shipped local-only (empty visible set). Rev 3 closed the resulting
  data-state gap (KG list/search/recall MISS stranded non-"local" base rows) by a pending
  PR-A2/PR-F relabel of those rows to "local". Rev 4 closes it differently: configuring
  `visible_namespaces` to include the stranded namespaces makes the rows visible without
  relabeling. The relabel backfill is therefore no longer required for visibility (Rule 3b).

### Rev 4 deltas

Positive:

- Legacy non-"local" rows (e.g. v1-era lambda:* writes) become visible by configuration, with
  no live data mutation and no FTS/ANN reindex. The Rev 3 PR-A2/PR-F relabel — a no-rollback
  live mutation — is no longer required to restore visibility.
- Stored attribution is preserved: a record written under lambda:leo keeps namespace=lambda:leo
  and is readable, rather than being flattened to "local". This honors the "data vs view"
  principle: read scope is a view decision, attribution is data.
- Cross-actor read sharing (a configured set of namespaces visible to one deployment) without
  granting write access to those namespaces — reads widen, writes stay pinned to "local".

Negative:

- A misconfigured `visible_namespaces` widens reads beyond intent. In single-actor deployments this is
  low-risk (one operator, one brain) but the field must be validated (non-empty entries,
  Namespace::parse) and is logged. It is not an authorization control; a TenantGate must
  not rely on it.
- Two read-scope mechanisms now coexist: the default widened set (Rule 3b) and the explicit
  `namespace=` precise escape (Rule 3). The distinction (set-union default vs single-namespace
  override) must be documented at the call site to avoid surprise.

### Rev 6 deltas

Positive:

- Episodic memory is attributed to the actor that lived it and is private to that actor's
  default recall view, while semantic memory stays in the shared pool. This realizes the
  per-actor-episodic plus shared-semantic model that the prior "all memory pins `'local'`"
  default prevented.
- The change is confined to one write default. By-ID ops, the read fanout, the Gate seam, and
  every non-episodic write path are untouched. No `record.namespace == caller_namespace` check is
  introduced; visibility is restored by the existing Rule 3b read fanout, not by a storage
  partition.
- Backward-compatible with zero behavior change for unconfigured deployments: the anonymous actor
  id is `'local'`, so episodic writes resolve to `'local'` until a real actor is configured.
- Recall requires no code change. The Rev-4 visible-set fanout already returns actor.id-stamped
  memories on both the FTS and ANN paths.

Negative:

- Episodic and semantic writes now resolve to different default namespaces. A caller that wants
  an episodic memory in the shared pool must pass `namespace="local"` explicitly. The
  `memory_type`-conditioned default must be documented at the `memory.remember` call site (done
  in ADR-021 §10) to avoid surprise.
- Once a real actor is configured, episodic memories written by one actor are not in another
  actor's default recall view unless that actor's `visible_namespaces` includes the writer's id
  (Rule 3b). This is the intended privacy boundary, but it is a behavior change for multi-actor
  deployments relative to the all-`'local'` default. It is a view-scope effect, not a storage
  partition: the records remain reachable by UUID and by an explicit `namespace=` read.

### Neutral

- Namespace::parse structural validation survives.
- merge_entity / merge_note same-namespace guard survives as dead-but-harmless merge semantics.
- ADR-053 (ActorStore, DispatchRequest) survives in full.
- Wire format unchanged: namespace is a string in JSON/MCP.

---

## References

- Project guidance on authorization — ratified design.
- Project guidance on namespace and authorization — coding standards.
- v0 archive: khive-old/docs/_archive/adr_v0/ADR-007-namespace-as-open-string.md — original
  dumb-storage rules 1-4.
- Commit 2607e263 — PR-A1 implementation, by-ID contract SHIPPED.
- ADR-014 — curation operations, merge semantics.
- ADR-018 — Gate trait, single dispatch site, AllowAllGate.
- ADR-002 — edge cascade, no dangling refs.
- ADR-053 — ActorStore, SessionStore, actor threading (survives).
- ADR-021 §10, memory pack `memory_type` to namespace routing and the `namespace=` override
  (the consumer-side statement of the Rev 6 carve-out).
- `ActorRef::anonymous`, the anonymous caller (`kind = "anonymous"`, `id = "local"`) that makes
  the Rev 6 carve-out a no-op for unconfigured deployments.
