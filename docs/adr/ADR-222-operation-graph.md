# ADR-222: Operation Graph

- **Status:** Accepted 2026-12-03
- **Date:** 2026-11-27
- **Grounding commit:** `fe344bd5789a84f5255100b494b6b8df103fa814`
- **Relates to:** [ADR-221](ADR-221-entity-keys-and-aliases.md) (entity keys carry the names of
  type-level nodes), [ADR-208](ADR-208-charter-workflows.md) (the charter pack, whose definition and
  evidence rows this pack follows without depending on it)

It does not change the status of any other record.

## Context and scope

Three issues ask for one new pack.

- [#6892](https://github.com/ohdearquant/khive/issues/6892) asks, in the table of its section 0, for
  "the operation graph: operation types, operation instances, one read verb `frontier`", in "a new
  pack", and sets it out in section 4. Its parts 1 and 2 (subjects, the keyed check, document types)
  belong to the forms pack and are not decided here.
- [#6893](https://github.com/ohdearquant/khive/issues/6893) asks that "the graph is the base; a
  contract is a view of it" and that "the graph is expected to learn": requirements, one predicate
  shape, repeating steps, `by` and `via`, recorded and inferred acts, a contract projection with a
  digest per part, approval by part, replay, proposals with a measure, conformance and untyped
  operations.
- [#6894](https://github.com/ohdearquant/khive/issues/6894) asks that "an existing body of step
  definitions can live in it": step types as their own versioned definitions, `requires` and
  `produces` with derived order, freshness, gap codes, variants, rule records, named conditions,
  names in several vocabularies, a `stated` source, observed sources with their base, views with
  replay against expected cases, and bundles that round-trip with fixtures shipped as data.

The three are read as one design. Where a later issue changes an earlier one, the later one
governs and the change is named below.

Facts at the grounding commit:

1. No pack owns operations. The workspace has 22 `khive-pack-*` crates and none of them is an
   operation pack.
2. The edge vocabulary is closed: "The closed [`EdgeRelation`] enum is not extensible"
   (`crates/khive-types/src/pack.rs` line 475). A pack adds endpoint rules, not relations.
3. A change set holds six kinds of operation: `Create` (of an entity or a note), `Link`, `Update`
   (of an entity, a note or an edge), `Delete`, `Restore` and `Merge`
   (`crates/khive-changeset/src/op.rs` lines 17-23 and 40-42). None of them writes a row of a
   pack-owned table, so `propose`, `review` and `withdraw` reach entities, notes and edges only.
4. A linked edge in a change set carries properties: `LinkOp` has
   `properties: BTreeMap<String, PropertyValue>` (`op.rs` lines 85-92). The forms pack's own
   `link` passes an empty map every time (`crates/khive-pack-forms/src/store.rs` lines 551-559).
   So an edge a pack writes can carry a role in its properties; whether GQL filters on edge
   properties was not checked.
5. Charter definitions are keyed `(policy_domain, charter_id, version)`, carry
   `definition_digest`, `definition_bytes` and `source_bytes`, and three triggers refuse a second
   insert, any update and any delete with "charter definitions are immutable"
   (`crates/khive-pack-charter/sql/001-charter-definitions.sql`). The same table requires
   `template_id`, `gate_registry_digest` and `action_contract_version`, which belong to the
   charter engine.
6. Charter evidence rows have a dense per-run `sequence`, `producer`, `source_identity`,
   `source_event_id`, an observation window, `completeness`, a payload digest and bytes, and
   `supersedes_sequence`, unique per producer, kind and source
   (`crates/khive-pack-charter/sql/005-charter-evidence.sql`).
7. `charter_subjects` carries `forge`, `repository_id` and `pull_request_id`
   (`crates/khive-pack-charter/sql/002-charter-subjects.sql` lines 7-9).
8. An entity key is unique per `(namespace, kind, key)` over held rows, and a caller that wants a
   key per type puts the type in the key. An alias may sit on several entities; aliases have no
   vocabulary (ADR-221 sections 1 and 2).
9. The forms pack stores every node as a `concept` entity told apart by `entity_type`.

Out of scope: rendering a projection into any contract language; inducing operation types from
traces; running external checks; a charter phrase that waits on a frontier; and the later items of
#6892 section 6 point 5 (computed lines, channel, form-to-form mapping).

## Decision

### 1. A new pack, `operation`

The pack is `khive-pack-operation`, verbs `operation.*`, `REQUIRES = ["kg", "forms"]`. It records
and derives; it performs nothing, opens no task and runs no check. It has four layers:

- the **working type graph**: entities and edges in a type namespace, which `define` writes and
  kg change sets can change;
- **published definitions**: immutable rows in a pack-owned table, one per version;
- **operation records**: append-only rows in pack-owned tables, in an operation namespace;
- **derived reads**: `frontier`, `check`, `contract`, `replay`, `conform`, `trace` and `enter`,
  computed on every call and never stored, except the scoreboard row of section 12.

This answers #6892 section 5:

> Question 4: A new pack, or grow charter? Lean: "A new pack. Charter is procedural and already carries one
> domain's columns; the operation graph is declarative. Share the evidence row design."

Decided as the lean. The domain columns are fact 7; the evidence row design is shared in section 9.

### 2. The type graph, versions and pins

Every type-level node is a `concept` entity in the type namespace with an `entity_type` from:
`operation_type`, `variant`, `slot`, `step_type`, `requirement`, `rule`, `named_condition`,
`gap_code`, `act_type`, `status_word`, `purpose`, `confidence`, `vocabulary` and
`frontier_kind` (`view` is withdrawn by Amendment 1, A1.7). Relations between them are existing
relations with endpoint rules this pack declares; where one pair of node types needs more than one
meaning (a step type requires a field, or produces it), the meaning is a `role` in the edge's
properties (fact 4). Each node holds the ADR-221 key `operation/<entity_type>/<canonical name>`,
so a reload finds the node it loaded before.

Publishing compiles one operation type or one step type, with everything it refers to, into
canonical definition bytes and writes one row of `operation_definitions`: namespace, definition id,
kind (`operation_type` or `step_type`), version, digest, definition bytes, source bytes, the part
digests of section 11 and the time. The key is `(namespace, definition_id, version)`. Three
triggers refuse a second insert, any update and any delete, as the charter triggers do (fact 5).

An operation type's definition bytes pin the id, version and digest of every step type it lists.
Publishing a new version of a step type changes no operation type until that operation type is
published again pinning it. Every derived read works from published bytes only, never from the
working graph, so an edit to the working graph changes nothing an operation sees until it is
published.

This answers #6893 section 6:

> Question 1: Approval and versioned definitions: in the operation pack, or by extending the charter pack?
> Lean: "Reuse the charter pack's definition identity (domain, id, version, digest) and its refusal
> rules. One place for 'a published version is immutable'."

Decided: the identity and the refusal rules are reused as a design, in this pack's own table, with
the namespace in the place of the policy domain. This departs from "one place": the charter table
requires three columns that only the charter engine can fill (fact 5), so writing operation types
there would make this pack depend on charter and fill those columns with placeholders. The rule
itself stays one rule, stated by the same three triggers in both tables.

### 3. Step types

A **step type** is its own node and its own published definition. It has a name, a version, an
effect (a term from a list the caller loads), the system or party it acts on, an act type, an
optional document type, the slot that owes the act (`by`), an optional slot whose system carries it
(`via`), its `requires`, its `produces`, its gap codes and its citations.

- `requires` is a list of (field, per which slot, value type, places it may be found). Places are
  document types and systems in order of preference, each with a citation.
- `produces` is a list of (field, per which slot, class), the class one of `read`, `computed` or
  `stated`.

Order is derived: a step that requires what another produces comes after it. Where producer and
consumer name the field differently, the operation type says `supplies: {from step, field, as
field}`. `after` (#6892's "another step is done") remains for steps between which nothing flows.
`define` refuses a cycle and names the steps on it. A step that a rule skips is not asked, and a
step that comes after it comes after that step's own predecessors instead: in the #6893 fixture,
with `submit` skipped online, `issue` comes after `sign`.

A step declared on a repeating slot is expanded per bound identity of that slot, and per pair when
it names two repeating slots. The quantifier is `all_of` or `at_least_one`. A frontier item carries
the identities it was expanded for.

Every frontier item names its supplier, the slot that owes the act (`by`) and, when the step
declares one, the slot whose system carries it (`via`). `frontier(group_by=...)` groups the items by
`supplier`, the default, by `by` or by `via` (#6892 section 4.5, #6893 section 1.4).

This answers #6894 section 6, which gives no lean:

> Question 1: Whether a step type is a new node type or the existing step grown; and whether part 1's in-type
> step stays as shorthand for a step type used once.

Decided: a new node type, and the in-type step stays as shorthand. No step exists in code yet
(fact 1), so nothing is grown. An in-type step compiles to a step type with the id
`<operation type>/<step name>`, published with that operation type and listed by it alone. Every
derived read sees step types only, so the shorthand adds no second code path.

### 4. Predicates, named conditions and rules

One predicate shape serves every condition: a rule's premise, a requirement, a variant's selector
and a named condition. A predicate is a conjunction of terms, each one of the six #6893 section 1.2
lists (a fact present or absent for a slot and field; a fact equal to a value or one of a set; two
facts compared under the field's comparison; a step done or not done; an observation with a status
word; a named external check with a recorded result), plus two more: "named condition C holds",
and "an operation of type U has completed for the same identities", written
`{operation: U, match: {<slot here>: <slot there>}}`, which reads the operations in the token's
visible namespaces. The last is the third precondition kind of #6892 section 4.2.

A **named condition** is a name and a predicate, defined once and referred to by name; `define`
refuses a cycle between named conditions. `frontier` and `replay` report, per operation, which
named conditions held.

A **rule** is a record `(step, action, owner, when, unless, citation, status)`. The action is
`activate`, `skip`, `hold` or `require`; the status is `proposed`, `active` or `retired`, and only
`active` rules are evaluated. `when` and `unless` are each a list of conjunctions, any one of which
holds. A step's `activated_by` and `unless` (#6893 section 1.2) compile to rules, so there is one shape.

This answers #6894 section 6, which gives no lean:

> Question 3: Whether top-level disjunction in a rule's premise is acceptable, against part 2's "no
> disjunction".

Decided: accepted, at the top of a rule's `when` and `unless` only; `define` refuses it anywhere
else. #6893 refused disjunction so that "every term can be traced to a record"; each alternative is
still a conjunction. A fired activation rule adds `activated: {rule, alternative, records}` to the
frontier step and its `act_owed` item. `rule` is the citation, or `null` when the rule has none.
`alternative` is the zero-based index of the first holding alternative of the first firing rule.
`records` lists the distinct supporting record sequences in ascending order. A term that holds by
absence contributes no sequence. For a repeating slot, each owed act has its own evidence and the
shared step row shows the first activated unit in binding order. One rule with several premises is
the same as several rules sharing one citation and one owner, so nothing becomes expressible that
was not before.

This answers #6893 section 6:

> Question 4: External checks: recorded results only, or a callable registry? Lean: "Recorded results only.
> Who runs the check and how is outside the pack; the charter vocabulary already has the idea of a
> registered producer."

Decided as the lean. A check result is an observation of a declared check name, with its producer.

### 5. Requirements and freshness

A **requirement** on an operation type has a name, a predicate, a level (`hard`, `soft` or
`advisory`), the slot that resolves it, and optionally a freshness limit on each fact it reads. The
frontier reports three distinct items for it:

- `requirement_unknown`: a fact it reads is absent, so somebody has to look;
- `requirement_unmet`: the predicate does not hold, citing the facts it read and the supplier;
- `fact_stale`: a fact it reads is older than its limit at the as-of time; the fact stays readable,
  and the item names the read step that produces it and the slot that performs that step.

This answers #6894 section 6, which gives no lean:

> Question 2: Whether freshness belongs on the requirement (asked here) or on the field.

Decided: on the requirement. A field is role-free and shared by every form and step that asks for
it (#6892 section 2.1). How old a value may be depends on what it is used for, and a limit on the
field would bind every use to the strictest one. A read step's produced facts carry when they were
observed and from which source, and nothing else.

### 6. Variants and gap codes

An operation type may have **variants**, each a list of step types and a selecting predicate.
Shared step types are named once. `frontier` resolves the variant first. While a deciding fact is
missing it returns one `variant_undecided` item, naming that fact and the places it may be found,
with the steps common to every variant. The resolved variant is a record of the operation; a change
of variant is a later record, never an edit.

A **gap code** on a step type has a stable name, a selector (one of the step's inputs or
requirements, and a state among `unknown`, `unmet`, `stale` and `conflict`) and the party class that
resolves it. A frontier item that matches a selector carries the code. An item that matches none
carries an empty code and is counted in the frontier's `uncoded` total.

A slot may name the operation type that produces what it binds (`opened_by: U`). While such a slot
is unbound and no completed operation of type U binds an identity for it, the frontier reports one
`needs_operation` naming U in place of `slot_unbound`; opening that operation is the caller's
decision.

An observation can undo a done act. The operation type declares, per status word, the steps that
word reopens (`reopens: {<status word>: [<step>, ...]}`). An observation carrying such a word marks
every done act of those steps observed before it `void`, citing the observation, and the steps are
owed again. The acts stay in the history (#6892 section 4.9 row 7).

### 7. One node, names in several vocabularies

Every type-level node has one canonical name and any number of `known_as: (vocabulary, name)`. Each
name is held as an ADR-221 key `operation/<vocabulary>/<entity_type>/<name>` on the node. A second
node taking the same name in the same vocabulary for the same node type is refused by the key's
uniqueness, which is the clash #6894 section 2.1 asks to refuse, and resolving a name is a key
lookup. ADR-221 aliases are not used for this: an alias may sit on several entities (fact 8), the
opposite of what is asked.

The clash is read per node type: one vocabulary may use the same word for a step type and a field,
because every name a read returns says which node type it names.

Published bytes hold canonical names only. Rendering a read in a vocabulary (`vocabulary=` on every
read verb) is withdrawn by Amendment 1 (A1.7); names in vocabularies are still taken at `define`.

Fields are forms-pack nodes. Their names in a vocabulary are written by the forms pack, which owns
field entities: `forms.load` takes `known_as` on a field and holds each name as the same key on the
field entity, and this pack only reads them. That forms change lands with the names pull request.

### 8. Sources

Every slot, requirement, step type, rule and precondition carries one or more sources of three
kinds:

- `declared`: a document type or form revision, a page, the quoted text and the source digest;
- `observed`: a count, the base it was counted over, a reference to that set, the window, the date
  and the digest of the replay that produced it, never the instances. A later observed source may
  name the one it supersedes, which stays readable;
- `stated`: who (an opaque reference), when, in answer to what, and a confidence.

`operation.check(type=..., mode="sources")` lists the lines whose kinds disagree: the necessity a
declared source prints, the share an observed source counts (against a threshold the call passes)
and the necessity a statement gives. That list is the question sheet #6894 section 2.2 asks for.

This answers #6894 section 6, which gives no lean:

> Question 5: Whether `stated` confidence is a list the caller loads or a fixed three.

Decided: a list the caller loads, ordered from strongest to weakest, with at least one term. Act
types, status words and gap codes are loaded the same way, and a fixed three would put one
domain's words in the pack.

### 9. Operations and their records

Two pack-owned tables hold the instance side.

- `operations`: namespace, operation id, the definition id, version and digest it was opened under
  (all null for an untyped operation), the parent operation, and when it was opened.
- `operation_records`: namespace, operation id, a dense `sequence` per operation, kind (`binding`,
  `document`, `fact`, `act`, `observation`, `variant` or `typing`), a caller key unique per
  operation, the payload digest and bytes, when it was observed, when it was recorded, and
  `supersedes_sequence`. Triggers refuse a replace, an update and a delete and enforce the dense
  sequence, as charter evidence does (fact 6).

An identity is an opaque reference (label, kind, external key), optionally with an entity id when
the deployment wants it searchable. A fact's value may be a digest and an external reference in
place of the value. State changes of an operation (`completed`, `cancelled`, `superseded`) are
observations like any other. Recording the same caller key twice writes one row.

Every record carries two times: `observed_at`, when it happened as the caller states it (its
recorded time when none is stated), and `recorded_at`, when the store took it. An as-of read applies
the records observed at or before the as-of time, in order of observed time and then sequence.
`basis="recorded"` applies instead what the store held at that time, in sequence order. Records
recovered after the fact carry their observed time, so for them sequence order is not time order.

Acts are derived as `recorded` or `inferred`: when a later step is recorded done, each step it comes
after that has no record is reported done, `inferred`, with the record it was inferred from.

An operation may be opened with no type. Nothing is derived for it except its trace:
`operation.trace` returns the multiset and partial order of (act type, document type, role of the
actor) with no identity and no value, and `operation.traces(filter)` returns traces with counts. A
`typing` record binds it to a type and version later; its earlier records are not rewritten.

This answers #6892 section 5:

> Question 3: Operation instances: entities and notes, or pack tables? Lean: "Pack tables, append-only with a
> dense sequence, as charter evidence. Identities may be ordinary entities (`person`, `org`,
> `artifact`) when the deployment wants them searchable, and opaque references when it does not."

Decided as the lean.

### 10. Isolation

Operation records go only to the caller's write namespace, and `open` and `record` refuse when that
namespace is the one holding the pinned definition. Instance rows live in pack tables, which no kg
verb reads, so a token that sees only the type namespace receives no instance row from any kg verb;
every `operation.*` read filters by the token's visible namespaces. The filter covers the type an
operation pins and its step types as it covers instance rows: a type is read only when its
namespace is in the call's read set. Nothing from an instance flows
into the type graph except the scoreboard row below.

`operation.replay` runs with a token whose write namespace is the type namespace and whose visible
set includes the operation namespaces it reads. It reads their records and writes one scoreboard
row: counts, the population digest, the definition digest and the date.

This answers #6893 section 6:

> Question 3: Does the pack run replay over operations in other namespaces? Lean: "It runs in the operation
> namespace and writes only the scoreboard row (counts, digests) to the type namespace. That is the
> one sanctioned flow from instances to types, and it carries no instance content."

Decided with a departure from the lean, which has replay run in the operation namespace. A token
writes to one namespace and the scoreboard row lands in the type namespace, so the replaying token
writes the type namespace and sees the operation namespaces. #6892 section 4.7 point 1 refuses
visibility from the type side into instances; that holds for every type-only token, and the
replaying token is a third kind, held by whoever a deployment trusts to measure.

A stated limit: what the runtime gives a token today. A call that names no namespace writes to
`local` and reads `local`, the namespaces configured as visible to the caller and the actor's own
namespace. A call that names a namespace gets a token for that one namespace, for reading and for
writing, with nothing visible beside it, unless ADR-007 declares the verb. `operation.open` and
`operation.record` are declared: called with a namespace named, each writes only that namespace and
reads the caller's default read set beside it. So the pack publishes types with the type namespace
named, and opens and records operations by a caller whose read set includes the type namespace,
with no namespace named or with the operation's own namespace named. A `record` that names one
namespace for an operation found in another namespace of the read set is refused as
`operation_not_in_write_namespace`, and nothing is written. `frontier`, `check`, `bind`, `trace`,
`traces`, `list` and `resolve` are declared (ADR-007): the type an operation pins and its step
types are read in the call's read set, the default read set for a caller with no host-named set
and the host-named set for a scoped one, and the gate request carries that set and says the verb
is declared. `resolve` dispatches `forms.subjects` and `forms.terms` without a namespace, so they
inherit that read set. The other Forms calls these seven dispatch name a namespace and query only
that namespace, which must be in the call's read set. The namespace a call names still bounds which
operations these seven find or list: an operation held in another namespace of the read set is
refused as not found, and nothing is written. So a caller that names the type namespace reads no
operation through them, which is how #6892 section 4.9 row 13 is tested. The replaying token above,
which writes the type namespace and reads operation namespaces, is the same shape, so
`operation.replay` is declared under ADR-007 in its own pull request.

### 11. Contract projection and approval by part

`operation.contract(type, version, vocabulary?)` returns the published type as an ordered
structure: slots, requirements, steps with who performs each and what each comes after, the
outcome, and the sources of every line. Steps are in topological order of the derived order, ties
broken by declaration order. The parts are the requirements, the steps performed by each slot, and
the outcome; the result carries a digest of the whole and one per part. It is computed from the
published bytes, so one version always yields the same bytes.

Approvals are rows of `operation_approvals`: namespace, definition id, the version approved, part,
part digest, actor, role and time. They are matched by part digest, not by version; the version
column records which version the approver read. A new version whose part keeps its
digest therefore keeps that part's approvals with nothing copied, and only changed parts are asked
again. The operation type declares which roles may approve each part. A version is approved when
every one of its parts has an approval by an allowed role for that part's digest. An operation's
frontier and check use the version it was opened under, and both report its digest.

This answers #6893 section 6:

> Question 2: Is a contract projection also a charter source, so the charter engine can run it? Lean:
> "Probably yes later: the projection's ordered steps and requirements are close to phases with
> `require` and `await`. Not needed for the first version; the structure and digests are."

Decided as the lean: not in this record.

### 12. Measurement and proposals

`operation.replay(type, version, operations, label)` walks each operation's records in observed
time order (section 9) and, at each label observation, compares the frontier as of that
observation's time with the label. It
returns counts only: moments, agreed, agreed exactly, per label value, and the misses grouped by
(label, frontier) pair. A second run over the same population returns the same counts. It refuses
a definition any of whose predicates reads the label kind, naming the term.

Expected cases and views (#6894 section 3.1, and its section 6 question 4) are withdrawn by
Amendment 1 (A1.7): the caller that asked for them designs its graph fresh and does not need a view
in its own shape. Replay over histories, its scoreboard rows and `conform` stay.

`operation.conform(operation)` lists how a history departs from its type: acts with no step, steps
done before a precondition held, required steps neither recorded nor inferred, and requirements
unmet when a later step was done. Over a population it returns the departures with counts, largest
first, and no instance content.

Conformance measures an act at its own time even when its unit was skipped, not activated or not
bound yet: it reports unmet preconditions and firing hold and require rules without the live
frontier's asked-unit suppression. An act whose unit was not asked then is not inference evidence
for earlier steps; inference still traverses a skipped intermediate step. Conformance reports
every firing hold separately, while the frontier keeps its first-declared blocker (A6.2). These
are historical departures, not the frontier's answer about the next act owed; an earlier effective
completion still prevents a later redundant act from being reported as done while held.

`operation.propose(type, change, population?)` builds a kg change set over the working type graph,
which is made of entities and edges and so is in reach of change sets (fact 3). It compiles the
changed type without publishing it, replays the current and the changed version over the same
population, and submits the change set through kg `propose` with both scoreboard rows attached.
Approval applies the change set and publishes the new version in one transaction; the approvals of
unchanged parts stand by section 11 and the changed parts await approval. A rejected proposal stays
as history with its measure, and `propose` refuses the same change against the same base again
unless its evidence differs.

### 13. Bundles and fixtures

`operation.define` loads a directory bundle: one JSON file per definition, read in byte order of
path. The canonical form of a file is sorted keys, two-space indentation, LF line ends and one final
newline. A published row keeps each file's source bytes, and `export` writes the bundle back. For a
bundle in canonical form, `define` then `export` returns the same bytes. For any other file,
`define` reports `canonical: false` with its path, and export writes the canonical form, so a
deployment commits the canonical files once.

The pack ships its acceptance fixtures as data under `crates/khive-pack-operation/fixtures/`: the
#6893 section 4 fixture, the three domains of #6892 section 4.8 and the permit example of #6894,
each as types, records, as-of times and expected frontiers. A test in the pack runs every fixture,
and a caller can run the same files against a stand-in of its own. The #6893 fixture lands with
the first pull request and the others land as data in the second, before the verbs that run them;
a test runs every fixture whose verbs exist and names each one still waiting.

Operations export apart from types (#6892 section 4.7 point 4). `operation.export_records(filter)`
writes operations and their records with sequences, caller keys and both times, and a value given by
reference as its digest and reference only. `operation.import_records(document)` loads such a
document into a store holding the same published definitions, and refuses, writing nothing, when
any operation in it is already present. Importing an export into an empty store and exporting again
gives an equal document and equal frontiers.

### 14. What the pack ships, and what it leaves to the caller

This answers the remaining questions of #6892 section 5:

> Question 1: New relations under a closed enum: new endpoint rules on existing relations, role in edge
> metadata, properties, or more relations? Lean: "Role in edge metadata on one existing relation
> per pair of node types, if pack-written edges can carry metadata (not verified). A property
> holding a subject id is the fallback and matches how `filled_by` is stored now."

Decided as the lean. A pack-written edge can carry properties (fact 4), so the working type graph
puts a role in edge properties (section 2). The forms pack's subjects keep the fallback, a
property holding a subject id, as they are being built.

> Question 2: Does `document_type` live in the forms pack or beneath it? Lean: "In the forms pack, as the
> parent of `form`. A separate pack for one node type costs more than it gives."

Decided as the lean. It lands as its own forms pull request. Until it lands a step type omits its
document type, and `define` refuses a document type it cannot resolve.

> Question 5: Does the pack ship any act types or status words? Lean: "`fill` and `sign` at most. Everything
> else is loaded."

Decided: it ships none, which is within the lean. The only names the pack owns are its frontier
kinds, because they are its output.

> Question 6: Is `frontier` allowed to open tasks? Lean: "No. It returns the grouped list; a caller or a thin
> verb turns groups into tasks."

Decided as the lean.

> Question 7: Induced operation types: in scope? Lean: "Storage and the `declared` / `observed` mark, yes. The
> induction itself, no."

Decided as the lean, with `stated` added as the third mark (section 8).

### 15. Entry by text

`operation.enter(text?, purpose?)` returns candidate operation types, ranked, each with why it
matched and the forms it touches. Text resolves to purposes through their canonical names and their
names in vocabularies (section 7), and to forms through `forms.resolve`; a purpose leads to the
operation types and the forms that declare it (#6892 section 2.2 point 14). It writes nothing, and
the query text is not stored (#6892 section 4.7 point 3).

## Migration

None. The pack is new and its tables are created by its own schema plan. Loading it changes no
existing table, and a store without it is unchanged.

## Build order

One pull request per row group, in this order. Each names the acceptance rows it passes.

1. The pack, `operation_definitions` with its triggers, `define` and publish for operation types
   with slots and in-type steps (`by`, `after`, rules over fact and step terms), repeat expansion,
   `open`, `bind`, `record` (bindings, facts, acts, both times), and `frontier` with `act_owed`,
   `act_blocked`, `slot_unbound`, as-of and grouping by supplier; the #6893 fixture as data. Step
   types already exist here: an in-type step compiles to a step type that the operation type pins,
   so every derived read sees step types from the start and nothing of this pull request is rebuilt
   later. `define` here writes the published row only, and `REQUIRES` is empty: nothing in this
   pull request reads kg or forms. Rows: #6893 1 and 2; #6892 section 4.9 rows 13 and 14.
2. The fixtures as data, before the verbs that run them: the three domains of #6892 section 4.8,
   the permit example of #6894 and the whole #6893 section 4 table, each with expected frontiers.
   The test runs those whose verbs exist and names the rest; each later pull request turns on the
   ones it passes.
3. Step types published on their own, `requires`, `produces`, `supplies`, derived order and
   `input_missing`; the working type graph of section 2, written by `define` with each node's key;
   names in vocabularies, with the forms change for field names. `REQUIRES` becomes `["kg",
   "forms"]` here. Keys are written through the runtime's entity key operations, as kg `create`
   writes them; a change set carries no key operation, so how `propose` changes a key is settled
   in item 9. Rows: #6894 1, 2, 3 and 9, row 3 as Amendment 1 (A1.4) derives the places and orders
   them, and row 9 for its alias clash only (the rendering in two vocabularies is withdrawn).
4. Requirements and their levels, observations and reopened steps, external check results,
   freshness, `via` and inferred acts. Rows: #6893 3 to 6; #6894 4; #6892 section 4.9 row 7.
5. Variants, rule records with any-of premises, named conditions and gap codes. Rows: #6894 5 to 8.
6. Sources of three kinds, the disagreement list, and `contract` with part digests. Rows: #6893 7;
   #6894 10 and 11.
7. `operation_approvals`, and versions pinned by operations. Rows: #6893 8 and 9.
8. `replay`, scoreboard rows and `conform`. Rows: #6893 10, 11 and 16. (#6894 row 12, expected
   cases through a view, is withdrawn by Amendment 1.)
9. `propose` with a measure, and approval that publishes. Rows: #6893 12 and 13.
10. Untyped operations, `trace`, `traces` and `typing`. Rows: #6893 14 and 15.
11. Preconditions across operations and `needs_operation`; documents, conflicts, outcomes and
    values by reference, once #6892 part 2 has landed. Rows: #6892 section 4.9 rows 1 to 6 and 8 to
    12.
12. Bundles and `export`, and `export_records` with `import_records`. Rows: #6894 13 and 14; #6892
    section 4.9 row 15.
13. `enter`. #6892 gives it no acceptance row; its pull request adds one.

## Acceptance

The acceptance tables of #6892 section 4.9, #6893 section 4 and #6894 section 4, row for row, each
in the pull request the build order above names, with these readings:

- #6893 row 13 "version 2 published": publication happens when the proposal is approved, in the
  same transaction (section 12).
- #6894 row 13 "byte for byte": for a bundle in canonical form (section 13).
- #6894 row 9 "an alias clash is refused at `define`": a clash within one node type (section 7).
- #6892 section 4.7 point 1 says "no instance row may be written into a namespace that a type-only
  token can read". Which tokens can read a namespace is set per token by configuration, which the
  pack does not see, so the pack enforces the part it can check: `open` and `record` refuse when the
  write namespace is the one holding the pinned definition, and `open` with no type refuses when the
  write namespace publishes any operation definition (A15.1).
- "As of" (#6892 section 4.5, row 12) and replay's "in time order" (#6893 section 3.1) read the
  observed time of each record (section 9).

## Not checked

- Whether GQL can filter on edge properties.
- Whether kg `review` can publish a pack definition inside the transaction that applies a change
  set, and whether `propose` carries extra payload such as scoreboard rows. If it cannot, PR 8
  decides between a pack hook on apply and an operation verb that applies the change set and
  publishes in one transaction, and says which.
- The charter engine's own evaluation code; the reuse in sections 2 and 9 is of its tables only.

## Amendment 1 (2026-11-27): #6904, bindings are computed, not written

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

#6904 withdraws the form-to-form mapping row (#6892 part 1, section 3 point 4): two forms' subjects
meet through the slot each resolves to. It changes how a slot meets a form's subjects (its section
2), where a required value may be found (its section 3) and how an outside history records an act
(its section 4), and it no longer asks for four requests of #6894 (its section 6). Its section 7
leaves four decisions to this pack, made in A1.6. Its section 5, facts about the operation itself,
asks nothing yet and stays undecided here.

### A1.1 One role list, in the forms pack

Roles, subject kinds and relations are the term lists a caller loads with `forms.load` (`terms`),
shared by every form of a namespace. Three things are added to them, all in the forms pack:

- A term may carry aliases. A name or an alias resolves to its term; an alias that would resolve to
  two terms of one list is refused at `forms.load`.
- `counting_qualifiers`: the qualifiers that only count ("first", "second", "additional"). Any other
  qualifier may change the meaning. Qualifiers are compared after folding case and spaces.
- `carrying_relations`: the relations by which one subject carries another ("belongs to"). Each is a
  relation term.

A slot names its kind, its role and the relation it is defined by from these lists, as a step names
a field (section 7). `define` refuses a slot whose kind, role or relation is not a term of the
namespace by name or alias (`unknown_term`). From the pull request that builds this, `REQUIRES`
holds `forms`.

### A1.2 A slot is given one of two ways

- By kind and role, with an optional qualifier:
  `{"name": "co_applicant", "kind": "person", "role": "applicant", "qualifier": "additional"}`.
- By a relation to another slot of the same type:
  `{"name": "parcel_owner", "defined_by": {"relation": "owns", "slot": "parcel"}}`.

`define` refuses as `slot_shape`: a kind without a role or a role without a kind, a qualifier
without them, a slot given both ways, a slot defined by a relation to itself, and two slots of one
type with the same kind, role and qualifier (a party that appears more than once is one slot that
repeats). A `defined_by` naming no slot of the type is `unknown_slot`, and a chain of `defined_by`
that comes back to where it started is `slot_cycle`. A slot given neither way is bound only by
`bind`. The new fields are left out of a slot's definition bytes when absent, so the digest of a
type that uses none of them does not change.

### A1.3 `resolve` and `decide`

`operation.resolve(type, version?, form, revision?)` is a read verb. It reads the published type
(the latest version unless one is given), the form revision (the latest unless one is given), the
namespace's terms and the decisions below, and writes nothing. For each subject of the form it
returns the first of these that yields a slot, with how it was found:

1. `decision`: the newest decision naming this type, this form and this subject that still applies
   (below). It gives a slot, or `not_this_type`.
2. `role`: the slots whose kind and role are the subject's, compared as terms. A subject with no
   qualifier takes the slot of its kind and role that has none. A qualifier equal to a slot's takes
   that slot. A counting qualifier that no slot carries takes the slot of its kind and role that
   has no qualifier. Any other qualifier blocks the match: the subject is `undecided`, with the
   slots of its kind and role as candidates.
3. `relation`: a slot defined by relation R to slot S, where the subject carries R to a subject that
   resolved to S.
4. `carried`: the subject carries a carrying relation to a subject that resolved to a slot. It needs
   no slot of its own and is returned with the slot of the subject that carries it.

Rungs 3 and 4 repeat until no subject changes, so a chain of relations resolves. Where a rung
yields more than one slot, or a slot that does not repeat is reached by two subjects, those subjects
are `undecided` with the candidates, and later rungs are not tried for them. A subject no rung
reaches is `no_slot`. Resolve never guesses. The answer names the type version and the form
revision it read.

`operation.decide(type, form, subjects, slot | not_this_type, reason)` records a decision. It
refuses, writing nothing, a subject the form's latest revision does not declare and a slot the
type's latest version does not have. Its rows are in `operation_slot_decisions`: namespace,
decision id, definition id, form id, the subject ids, the type version and form revision decided
against, the slot or `not_this_type`, the reason, the actor, the time, and the ids of the earlier
rows it supersedes (each one that named one of its subjects for this type and form). One decision
may cover several subjects. Resolve reads decisions per subject: for each subject the newest row
that names it decides, so a row that a later row supersedes for one of its subjects still decides
its other subjects. Three triggers refuse a second insert of a decision id, any update and any
delete, as on `operation_definitions` (section 2). Bundles export decisions beside the types
(section 13).

A decision is keyed by definition id, form id and subject id, not by version or revision. It keeps
applying to a later version of the type and a later revision of the form while the subject and the
slot it names both still exist there; where one of them is gone, resolve returns undecided or
no_slot and names the decision that lapsed. In detail: a subject still declared whose decided slot
the version no longer has is returned `undecided`, with the candidates rungs 2 and 3 would offer, or
`no_slot` where there are none, and its `lapsed` field names the decision. No rung binds it
automatically, because the decision was written for a reason the rungs do not see. A decision whose
subject the revision no longer declares is listed under the answer's `lapsed`. A `not_this_type`
decision lapses only with its subject. Nothing is rewritten: a new decision supersedes the lapsed
one.

Arms:

- A1.3-A, #6904 section 2, municipality A. The form's subjects are _applicant_, _additional
  applicant_, _parcel_, _parcel owner_ (owns: parcel), _applicant's mailing address_ (belongs to:
  applicant) and _permit being revoked_. The type's slots are `applicant`, `co_applicant`
  (qualifier additional), `parcel`, and `parcel_owner` defined by "owns `parcel`". Resolve returns
  role, role, role, relation, carried, and `no_slot` for the last; after a decision of
  `not_this_type` for it, the last is `decision`.
- A1.3-B, #6904 section 2, municipality B. A second form with other subject names and the same
  roles resolves the same with no decision written.
- A1.3-C, the lapse rule. The A decisions still apply after the type is published as version 2 and
  the form gets revision 2 with the same subjects. A revision that drops _permit being revoked_
  lists its decision under `lapsed`. With a decision binding a subject to `co_applicant`, a version
  that drops `co_applicant` returns that subject `undecided` or `no_slot`, naming the lapsed
  decision.

### A1.4 Where a required value may be found

This replaces the per-step "where it may be found" of #6894 section 1.2 in section 3's `requires`.

1. Places are derived from `states` (#6892 part 1, section 3 point 2). A (field, slot) a step
   requires may be found in every document type that states that field for a subject resolving to
   that slot by A1.3.
2. An outside system is declared the way a document type is: a record schema with subjects and
   lines naming fields, loaded once in the forms pack and marked as a system. Its subjects resolve
   as a form's do, so one declaration serves every form of every type.
3. `input_missing` still carries the places, now derived. The order between them is the
   deployment's, not a step's: a namespace publishes one `source_order` definition (a row of
   `operation_definitions` with that kind), a list of document types and systems. Places come in its
   order, then those it does not list, in name order. The frontier names the `source_order` version
   it read.
4. Stated in part. Where the field stated is the parent of the field required in the forms pack's
   field hierarchy, the input is reported `stated_in_part`, with both fields and the place, so the
   caller asks only for the difference.

Places are the one derived input not taken from the type's published bytes (section 2). They are a
reading of the forms pack at the time of the read, as resolve is, so a form loaded after a type is
published adds its places without the type being published again. The frontier names the form
revisions it read. Places and `stated_in_part` are fields of the `input_missing` item, never an
item of their own, so they do not change which items a frontier holds or their kinds. Replay
(section 12) compares item kinds and the steps and slots they name, not the places an item lists,
so a form loaded later cannot move replay's counts.

Arm A1.4, #6904 section 3, the portal's six lines. The portal's schema states _structure use_
(residential or commercial). Form A asks _structure use by occupancy class_, a child field.
`frontier` reports that input `stated_in_part` by the portal, and six portal lines written once
answer both municipalities' forms.

### A1.5 Recording an act without naming a step

`record` accepts an act as an act type and a party class or a slot, in place of a step. It looks
for the step among the steps of the operation's type and resolved variant that take that act type
from that party. Where several fit, it records the act on those with no activating condition
(section 4) and reports that it chose, and which. Where every step that fits has an activating
condition, or none fits, it refuses (`act_ambiguous`, `act_unplaced`) and writes nothing. An outside
system's declaration (A1.4 point 2) maps its own wording to an act type and a party class, or to a
status word (section 6), and to nothing else.

Arm A1.5: #6904 gives no case, so the pull request that builds this adds one. A history line
"signed, by the applicant side" on an operation whose type has two signing steps for that side, one
of them conditional, records the act on the other step and reports the choice.

### A1.6 The four decisions of #6904 section 7

1. Resolve is a read verb of its own, not part of `define`. A resolution depends on the form and on
   the decisions recorded so far, and both change after a type is published, while a published
   definition never changes (section 2). Inside `define`, a form loaded later or a decision
   recorded later would not be seen until the type was published again.
2. Decisions live in the store, in the append-only table of A1.3, written by `operation.decide` and
   exported in bundles. Resolve reads them on every call, and the forms pack keeps the decisions of
   `forms.same` and `forms.split` in the store the same way; a store that only indexed the caller's
   files would answer with whatever the files held when they were last loaded. The key is
   definition id, form id and subject, so a decision keeps applying to a later version of the type
   and a later revision of the form while the subject and the slot it names both still exist
   there; where one of them is gone, resolve returns undecided or no_slot and names the decision
   that lapsed.
3. The forms pack owns the role list, with the counting qualifiers and the carrying relations
   (A1.1). With one owner, the role a subject carries and the role a slot asks for are the same
   node, so the join is a node lookup. A third vocabulary that both packs read would have to be
   loaded before either and kept in step with both.
4. What undoes an act belongs to the operation type: the `reopens` of section 6. One outside system
   serves several operation types, and what a rejection voids may differ between them; kept in the
   system's declaration, it would be one table per type again, which #6904 removes.

### A1.7 Withdrawn, and kept

Withdrawn:

- The form-to-form mapping row (#6892 part 1, section 3 point 4).
- Rendering a read in a vocabulary (`vocabulary=` on every read verb, #6894 section 2.1). Names in
  vocabularies stay at `define` (section 7), and #6894 row 9's alias clash is still refused there.
- Views and replay against expected cases (#6894 section 3.1, and its section 6 question 4), with
  the `view` node type. #6894 row 12 is not built.

Kept, because the pack uses them by itself:

- Gap codes as names the caller loads (section 6). The loading from an older vocabulary that #6894
  section 1.4 asked for was never part of this record.
- The rule record of section 4. Section 12's proposals are rules in `proposed`, and the any-of
  premise was decided there on its own terms.
- Replay over histories, its scoreboard rows and `conform` (section 12), which measure proposals.

### A1.8 Where it lands in the build order

- A1.1 to A1.3 are one pull request after item 1 and the forms subjects (#6892 part 1): the slot
  shape, term aliases and the two lists in the forms pack, `resolve`, `decide` and
  `operation_slot_decisions`. Arms A1.3-A, A1.3-B and A1.3-C.
- A1.4 lands with item 3, once the forms pack has document types (#6892 part 2), with
  `source_order`. Arm A1.4.
- A1.5 lands with item 4, beside the status words it maps to. Arm A1.5.
- Decisions in bundles land with item 12.

Not checked:

- A1.4 point 4 reads the forms pack's field hierarchy as a general field containing the fields it
  generalizes (`contains` between two field nodes, read today by `children_of_field` in
  `crates/khive-pack-forms/src/store.rs`). Whether every form a deployment loads places its fields
  in that hierarchy was not checked.
- How much of a form resolves without a decision depends on how normalized the role list is; #6904
  section 8 reports six of eleven rows with one wording and ten with another. Nothing here measures
  the counting-qualifier list either.

## Amendment 2 (2026-11-27): item 3, step types, inputs and names

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #6894 rows 1, 2, 3 and 9 and A1.4 (#6904 section 3). Building item 3 left questions that
section 3, section 7 and A1.4 do not settle; this amendment settles them. It changes one sentence of
section 7 (A2.5) and where A1.4 point 3 stores a source order (A2.6), says what section 2's
canonical name is for a node that belongs to one operation type or step type and which edges the
working graph holds (A2.10), and changes none of section 3. It also specifies the two forms reads
that A1.3's `resolve` calls and two additions to `forms.neighbourhood` that A1.4's places read
(A2.8), which no record specified before.

### A2.1 A step type published alone, and pinned

`define` takes `step_types` beside `operation_types`. Either list may be empty, not both
(`invalid_document`). A step type given there is compiled and published as its own row of kind
`step_type` (section 2), in the same atomic unit as the document's operation types. It carries `id`,
`version`, `name` (default: the id), `act` (default: the name), `by`, an optional `quantifier`,
`requires` and `produces`. These are the fields item 3 builds. Section 3 gives a step type more: an
effect, the system or party acted on, a document type, `via`, gap codes and citations. Each of those
keeps the item that builds it, and this list is not a new definition of a step type. A step type's
`by`, and the slots its values are about, are slot names: an operation type that pins it must
declare those slots (`unknown_slot`).

An operation type's step either pins a step type, `{name, step_type: {id, version}}`, or is the
in-type shorthand of section 3. A pin resolves against the document's own step types and those
already published in the namespace. Where neither holds it, the pin is refused
(`unknown_step_type`). The digest pinned is read from that row; the caller never gives one.

A pinned step gives no `by`, `act`, `quantifier`, `requires` or `produces` of its own
(`pinned_step_shape`), so what the step is has one definition. `via` is part of what the step is as
well: once an item builds it, a pinned step that gives `via` is refused the same way. A pinned step
keeps `after`, `activated_by`, `unless`, `outcome` and `supplies`, which say how this operation type
uses it. A step type pinned on a repeating slot must carry a quantifier (`quantifier_missing`).

Publishing again an id and version already published with the same digest writes nothing. With
another digest it is refused (`version_conflict`). A document that gives one step type, or one
operation type, twice is refused (`duplicate_type`).

### A2.2 Requirements and products name loaded fields

`requires` and `produces` name a forms-pack field by its canonical name. `define` refuses a field
the forms pack has not loaded in the namespace (`unknown_field`), as it refuses an unknown slot term
(A1.1). A requirement's `value_type` must equal the field's (`value_type_mismatch`), because a
second value type for one field would be a second source of truth for what the field holds. The
check runs at `define`, and the published bytes keep the value type it passed with (section 2).
`define` reads a field's value type from the `field` part of `forms.neighbourhood`'s reply, one read
per distinct field the document names; a field the forms pack does not hold is `unknown_field`.

### A2.3 Order derived from values

As section 3 says, a step that requires (field, slot) which another step of the type produces comes
after that step, and a step with `supplies: {from, field, as}` comes after `from`. A supply's `from`
must be a step of the type (`unknown_step`). Its `as` must be a field the step requires, and `from`
must produce `field` (`unknown_supply`), about the slot the requirement is about
(`supply_slot_mismatch`). A step supplied from itself is a `derived_cycle` of one step.

An edge that `after` already states is not derived again. Cycles are checked in this order: through
`after` alone (`after_cycle`), then through rules (`rule_cycle`), then through derived edges
(`derived_cycle`, naming the steps). A document with cycles of more than one kind is refused with
the first. The published bytes carry each step's derived predecessors (`derived_after`) beside
`after`, so the frontier reads order from bytes only (section 2). Section 3's sentence on a skipped
step holds for derived edges as written.

### A2.4 `input_missing` and `act_owed`

A step whose predecessors are done or bypassed is checked input by input. For a requirement (field,
slot), the fact sought is that field about the identity bound to the slot, or about the operation
when it names no slot. For a supplied requirement, it is the supply's `field`.

A producer that is not yet done holds the step back as `act_blocked`, as today, because it is a
predecessor by A2.3. Where the producer is done and left no fact, or no step produces the field, the
frontier gives one `input_missing` item per missing input, and the step is not `act_owed` while any
input is missing. The item carries: the step; the field and its value type; `by` and the supplier;
the slot and the identity it is about; `produced_by` when a producer exists; and the places and
`stated_in_part` of A1.4. On a repeating slot it is expanded per identity, as section 3 expands
steps. It groups like the step's other items.

### A2.5 A field's names in a vocabulary: a change to section 7

Section 7's fourth paragraph said the forms pack holds a field's names "as the same key". That
sentence changes. The forms pack holds them under its own prefix, `forms/<vocabulary>/field/<name>`,
on the field entity. `forms.load` takes `known_as` on a field and writes them; this pack reads them
and writes none. `operation/<vocabulary>/<entity_type>/<name>` stays for this pack's own nodes.

When `forms.load` creates a form entity, and when `forms.replay` rebuilds one, the verb claims
`forms/form/<form_id>@<revision>` on that entity.

When `forms.load` creates a document type or an issuer, and when `forms.replay` rebuilds one, the
verb claims `forms/document_type/<document_type_id>` on the document type and
`forms/issuer/<folded name>` on the issuer. A load that loses either claim to a concurrent load
writes nothing, reads the namespace again and links its form to the one that holds it.

When `forms.load`, `forms.add_item`, `forms.same` or `forms.split` gives a field a wording, as its
name or an alias, the verb claims `forms/wording/<folded wording>` on that field, and
`forms.replay` claims the name and each alias of every field it rebuilds. A general field claims
none. A field keeps the claim on a wording it no longer answers to, and those four verbs do not
give that wording to another field. `forms.replay` writes fields only into a namespace that holds
none, and refuses, writing nothing, a document whose fields answer to one wording twice.
`forms.replay` claims the name and the aliases the document carries and no former name, so a
wording a field stopped answering to before the replay is free afterwards.

A key's prefix then names the pack that writes it, so a reader knows whose uniqueness refused a
clash, and neither pack writes under the other's prefix. A field name and an operation node name in
one vocabulary never clash, which is section 7's per-node-type reading already. #6894 row 9's clash
between two fields is refused by the same key uniqueness, inside forms.

A vocabulary may not be named after one of section 2's node types (`reserved_vocabulary`). The
shorthand step type `<operation type>/<step>` has the canonical key
`operation/step_type/<operation type>/<step>`, which a vocabulary named `step_type` could otherwise
collide with.

### A2.6 `source_order`

`define` takes `source_order: {version, places}`, one id per namespace, versioned as section 2
versions definitions. Each place names a document type or system loaded in the forms pack. `define`
refuses a name the forms pack has not loaded (`unknown_place`) and a name given twice
(`duplicate_place`).

A source order is stored in its own append-only table, `operation_source_orders`, keyed by
namespace and version, with the canonical bytes and their digest, and refusing an update, a delete
and an insert over an existing key. It is not a row of `operation_definitions`, as A1.4 point 3
said. A pack's tables are created with `CREATE TABLE IF NOT EXISTS` at every start, so a store
that already holds `operation_definitions` would keep its `kind` check unchanged, and a third kind
would be refused there.

So a source order loads after the document types and systems it names. A deployment that loads a
new document type publishes a new version that names it, and until then that type's places come
after the listed ones, in name order (A1.4 point 3). The frontier reads the newest published version
in the namespace and names it.

### A2.7 A key added to a live entity

Section 2's canonical key and section 7's names are keys on nodes that already exist. ADR-221
assigned a key only at keyed create. ADR-221 Amendment 1 adds one runtime method that adds a key to
a live entity under keyed create's rules. Section 2 and section 7 write through it. It is a runtime
method, not a verb. It answers a key another live entity holds with that entity's id, whatever the
caller may read; the pack that calls it reports `key_conflict` with `existing_id` only when the
caller may list the holder, as ADR-221 section 1 says of a keyed create.

### A2.8 Two forms reads

A1.3's `resolve` reads the namespace's terms and one form revision's subjects from the forms pack,
through two read verbs the forms pack gains with A1.1 to A1.3. Neither writes anything.

- `forms.terms` takes no argument. It returns the term lists `forms.load` takes (`kinds`, `roles`,
  `relations` and `counting_qualifiers`, A1.1), each term with its name, its definition, its aliases
  and `carries`, which is true for a relation by which one subject carries another.
- `forms.subjects(form, revision?)` returns the subjects one form revision declares, in name order,
  each with its id, kind and role and, where it has them, its qualifier, row count (`repeats`) and
  relations. `form` is a form id or `form_id@revision`. With no revision named, it reads the
  revision loaded last. The reply names the revision it read and lists every revision of the form
  in load order. A form or revision that is not loaded is refused, naming it, and so is a revision
  named both in `form` and in `revision`.

A1.4's places and A2.6's `unknown_place` check read two additions to `forms.neighbourhood`, a
read that exists today. Both add output and write nothing.

- On a field, the reply gains `stated_by`: one row per line of the field that states it, each
  `{document_type, system, form, revision, subject, role}`.
- It takes `document_type:<id>` as a node, as it takes `kind:<name>`. The reply's node has type
  `document_type`, with `system` and the forms the type contains. An id that names no loaded
  document type is refused, naming it.

Each changes a published read's output, so each carries a CHANGELOG line and an update to the
verb's description.

### A2.9 Admission rows, and where it lands

No operation verb is added by this amendment. Of Amendment 1's verbs, `operation.resolve` is a read
and joins `VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS` and ADR-103 Amendment 3's list;
`operation.decide` writes and does not. `forms.terms` and `forms.subjects` (A2.8) are reads and join
both lists. All three land with the A1.1 to A1.3 pull request.

Item 3 lands as four pull requests, after ADR-221 Amendment 1:

- 3a: forms, `known_as` on fields (A2.5), the system mark of ADR-223 and the two
  `forms.neighbourhood` additions (A2.8).
- 3b-1: operation at `define`, A2.1 to A2.3.
- 3b-2: operation at the frontier, A2.4 and A2.6, with A1.4's places and `stated_in_part`.
- 3c: operation, the working type graph with section 2's canonical keys and section 7's names.

Each refusal code this amendment adds has an arm, in the pull request that adds the code; the
refusal arms of one section may be rows of one table test.

- A2.1: a pinned step type shared by two operation types. Refused: a pin neither the document nor
  the namespace holds (`unknown_step_type`); a pinned step that gives `by` (`pinned_step_shape`); a
  step type with no quantifier pinned on a repeating slot (`quantifier_missing`); an id and version
  published again with another digest (`version_conflict`), beside the same digest writing nothing;
  one step type given twice in a document (`duplicate_type`); a pinned step type whose `by`, or a
  slot one of its values is about, the pinning operation type does not declare (`unknown_slot`).
- A2.2: a requirement naming a field the forms pack has not loaded (`unknown_field`), and one whose
  value type is not the field's (`value_type_mismatch`).
- A2.3: a cycle through derived edges, refused as `derived_cycle` naming its steps; a supply whose
  `from` is not a step of the type (`unknown_step`); a supply whose `as` the step does not require
  (`unknown_supply`); a supply whose `from` produces the field about
  another slot (`supply_slot_mismatch`); a document with an `after` cycle and a derived cycle,
  refused as `after_cycle`.
- A2.4: the #6893 fixture's `issue`, which waits on a value `sign` produces.
- A2.5: a field clash refused in one vocabulary and accepted across two; a vocabulary named
  `step_type` (`reserved_vocabulary`).
- A2.6: an unknown place (`unknown_place`) and a place given twice (`duplicate_place`).
- A2.8: `forms.terms` returns a term's alias and a carrying relation's `carries`; `forms.subjects`
  reads a named revision and, with none named, the revision loaded last. Refused by
  `forms.subjects`: a form that is not loaded, a revision that is not loaded, and a revision named
  both in `form` and in `revision`. `forms.neighbourhood` on a field lists each stating line in
  `stated_by`, and on `document_type:<id>` names the type, its system mark and its forms; an id
  naming no loaded document type is refused.
- A2.10: two operation types pin the same two published step types in opposite orders; each type's
  `pins` edges carry its own order, no edge joins the two step type nodes, and each frontier follows
  its own type's order. Two operation types that write no `after` and order the same two pinned
  steps by `supplies` in opposite directions: each `pins` edge carries its own `derived_after`, and
  neither shows the other's. Two operation types pin versions 1 and 2 of one step type that
  dropped a requirement in version 2: the node shows 2, each `pins` edge carries the version its
  type pins, and the dropped requirement's node is gone. Publishing a step type's version 3 and
  then its version 2 leaves the node at 3 with version 3's requirement nodes; publishing an
  operation type's version without a slot removes that slot's node; loading the same versions
  into an empty store in the other order gives the same nodes and edges. A step type that
  produces one field about two slots has one `produces` edge naming both, with `about_operation`
  false; one that produces a field about the operation and about `holder` has one edge with
  `about_operation` true and `slots` `[holder]`. A `produces` edge about neither is refused. A
  step type whose requirement is about `holder`, pinned by two types that each declare `holder`,
  has a requirement node naming the slot and no edge to either slot node. A slot of the same name
  in two types is two nodes, and a requirement whose field name holds a `/` gets a key no other
  requirement holds.
- A2.10, the write: a define whose graph write fails at every attempt still publishes, replies
  `failed` with a reason for that id and leaves the node at the version it showed; the next define
  naming the id writes the graph, which equals a fresh build's. Versions 2 and 3 of one id defined
  in either order leave the node at 3. A write that heals version 2's graph races the write for
  version 3, in both commit orders: the one that commits second finds the definition node moved,
  reads again, and leaves no edge of version 2. A node whose edge was lost is linked again under
  the same entity, and is removed when the next version drops it. A repeated define answers
  `unchanged` and leaves the node's properties, `graph_revision` included, its version and its
  update time as they were. A name a document gives two nodes and a name another node holds are
  refused (`key_conflict`); one name in two vocabularies is taken; a published version defined
  again with other names is refused (`version_conflict`).

### A2.10 The working type graph: keys and edges

Section 2 gives each type-level node the key `operation/<entity_type>/<canonical name>`. An
operation type's canonical name is its id, and so is a published step type's. A node that belongs
to one operation type or one step type is named within it, as A2.5 names a shorthand step type:

- a slot: `operation/slot/<operation type>/<slot>`;
- a shorthand step type: `operation/step_type/<operation type>/<step>` (A2.5);
- a requirement: `operation/requirement/<step type>/<slot>/<field>`, where `<step type>` is written
  as that step type's key writes it, `<slot>` is empty for a requirement about the operation, and
  the field name is escaped.

A name in a vocabulary (section 7) is qualified the same way:
`operation/<vocabulary>/slot/<operation type>/<name>` for a slot,
`operation/<vocabulary>/step_type/<operation type>/<name>` for a shorthand step type, and
`operation/<vocabulary>/<entity_type>/<name>` for an operation type or a published step type. The
name is escaped.

Escaping writes `%` as `%25` and `/` as `%2F`. Ids, slots, step names and vocabularies hold no `/`
(`invalid_name`), and a field name or a name in a vocabulary is escaped, so within one form the
number of segments is fixed. The segment count alone does not separate the forms: a slot key
`operation/slot/<operation type>/<slot>` and an operation type's name in a vocabulary,
`operation/<vocabulary>/operation_type/<name>`, both have four segments. What separates them is
the second segment, which is either one of section 2's node types or a vocabulary, and A2.5 refuses
a vocabulary named after a node type (`reserved_vocabulary`). So no two nodes share a key. A key
longer than ADR-221's 512 bytes is refused at `define` (`invalid_name`).

A node is one per key and its key carries no version. A node of a published definition (an
operation type or a published step type) shows the highest version published under its id, not
the one written last, as `version` and `digest` in its properties. A shorthand step type belongs to
its operation type and shows that type's version. The nodes and edges that belong to a definition
(an operation type's slots and `pins` edges, a step type's requirement nodes and `produces` edges)
are those of the shown version's published bytes. When the shown version changes, a node or edge
that version's bytes no longer hold (a dropped slot, requirement, product or pin) is removed. A
publish below the shown version changes no node and no edge. The graph for a key is therefore the
graph a fresh build from the published bytes gives, and a dropped store rebuilds the same graph
whatever order the versions are loaded in (#6894 3.2). The published bytes remain the record of
every version, including one a running operation pinned: every derived read works from published
bytes (section 2). One node property is not reproduced by a fresh build: `graph_revision` on an
operation type's or a published step type's node, which counts the graph writes that changed
something (A2.10, the write). It says nothing about the type, and a reader never compares it with
`version`.

The edges use existing relations. Where one pair of node types needs more than one meaning, the
meaning is `properties.role` (section 2):

- operation type `contains` slot;
- operation type `contains` step type, `role: pins`, for a pinned step and a shorthand one alike;
- step type `contains` requirement;
- requirement `links_to` its forms field, `role: requires`;
- step type `links_to` a forms field it produces, `role: produces`, with `about_operation`,
  whether it produces a value of the field about the operation, and `slots`, the slots it
  produces the field about. Every `produces` edge carries `about_operation`, true or false, and
  `slots` lists slot names only, so a reader takes the operation from `about_operation` and
  never from an empty `slots`. An edge with `about_operation` false and no slots is refused at
  `define`.

The store holds one edge per (source, target, relation) in a namespace, and a second write of the
same three refreshes the first. So where one source reaches one target by one relation for more
than one reason, the reasons are a list on the one edge. A step type that produces one field about
two slots has one `produces` edge with both slots in `slots`; one that produces it about the
operation and about `holder` has one edge with `about_operation` true and `slots` `[holder]`. An
operation type with two steps that
pin one step type has one `pins` edge, and its `steps` lists both.

A published step type may be pinned by several operation types. So no edge between two nodes that
two operation types can share states a fact of one of them. Three facts are of that kind. Two sit
on the operation type's own `pins` edge, the version pinned and the order; the third, the slot a
requirement is about, is held by name on the requirement node:

- The version pinned. The `pins` edge carries the `version` and `digest` of the step type this
  operation type pins. A step type node's requirement nodes and `produces` edges describe the
  node's own version. A reader compares the edge's version with the node's before reading them as
  true of the pinning type; where the two differ, the pinned version's published bytes are the
  answer.
- Order. The `pins` edge carries `steps: [{name, after, derived_after, supplies}]`, one entry for
  each step of this operation type that pins the step type. Each entry copies the step's `after`,
  the predecessors A2.3 derived for it and its `supplies` from the published bytes, so an order the
  document never wrote as `after` still shows. No `precedes` edge joins two step type nodes.
- The slot a requirement is about. The requirement node holds the slot name its step type gives.
  The slot node is the one each pinning operation type declares under that name, which A2.1 makes
  every pinning type declare. No edge runs from a requirement to a slot.

A reader of one operation type's versions, order or slots follows that operation type's `pins`
edges, so what one operation type says never reads as true of another.

### A2.10 The working type graph: the write

`define` publishes first, in a unit of its own. It then writes the graph of each id the document
names, each in a unit of its own: the step types it publishes, the published step types its steps
pin, and its operation types. The publish stands whatever the graph write does. A reply for a
committed publish is never an error because the graph write failed; it names, per id, `graph`:
`written`, `unchanged` or `failed` with the reason.

Every define re-derives the graph of every id it names, the `already_published` ones included.
That is how a graph whose write failed is repaired, and the only way: a graph stays as its last
write left it until a define that names its id runs again.

The graph write decides the shown version by reading `operation_definitions`, never from the
version the caller just published. It commits only while every node and edge it read is unchanged,
and reads again when one moved, up to three times. Two defines of versions 2 and 3 of one id that
finish in either order leave the node at 3.

Every graph write that changes anything asserts the definition node in the state it was read and
moves it, raising its `graph_revision` by one, so a write that read before another committed never
commits beside it. A write that changes nothing does not raise it, so a repeated define still
answers `unchanged` and leaves the node as it was. The rebuild and other-order equality arms
compare the graph without `graph_revision`.

The write reads the definition node before it reads the versions. A graph write that commits
after that read moves the node, so the assertion refuses this write; one that committed before it
followed its own publish, so the versions this write reads next already hold that version. A write
that read an older version therefore never shows it over a newer version's graph.

The write finds a definition's nodes by their keys, every key a graph of any of its published
versions holds, as well as by the edges that leave the definition node. A node no edge leads to
any more is updated, linked again or removed, and never created a second time under its key.

Names in vocabularies (A2.5) are not in the published bytes; each is in the source the version was
published from. A node holds every name the sources of the published versions give it, while the
shown version's graph holds the node, so a name an older version gave stays when a later version
no longer gives it. A published version keeps its names: defining it again with other names is
refused (`version_conflict`), and a new version is published to name it otherwise. A name stays
on the node that holds it while that node is shown, so a name never moves to another node. A
define that gives a held name to another node is refused before anything is published
(`key_conflict`, with the holder's `existing_id`), as is a document that gives one name to two
nodes. A name is released when its node is removed, and a later version may give it to another
node. Where the sources of two versions give one name to different nodes, the node the highest
such version names holds it, so a node a later version shows again does not take back a name
another node took after it was released.

Each entry of a `pins` edge's `steps` also carries the `version` and `digest` its step pins, so
two steps of one operation type that pin one step type at different versions each say which they
pin. The edge's own `version` and `digest` are the highest version its steps pin.

## Amendment 3 (2026-11-29): item 4, observations, requirements, `via` and inferred acts

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #6893 rows 3 to 6, #6894 row 4, #6892 section 4.9 row 7 and A1.5. It amends section 3
(A3.4), section 6 (A3.3) and A2.10 (A3.7), each where stated. It changes no other sentence of
sections 3 to 9 or of A1.5.

### A3.1 Observations and check results

`record` takes an `observation` item. Its fields are `key`, `observed_at`, `word` and `producer`,
with `identity`, `check` and `text` optional. `word` must be a status word that the operation type
declares in `status_words` (`unknown_status_word`). `producer` is an opaque reference to whoever
made the statement, and every observation must carry one. An observation with an `identity` is
about that identity; one without is about the operation. `text` is stored, and no derived read
reads it.

A check result is an observation that names `check`. The check must be one the operation type
declares in `checks`, each entry being `{name, results}`, where every result is a word declared in
`status_words`. The observation's word must be one of that check's results (`unknown_check`,
`unknown_check_result`). The pack runs no check (section 4).

Two terms read observations:

- `{observation: {word, slot?}}` holds when an observation with that word, about the subject,
  applies at the as-of time and no applied record supersedes it.
- `{check: {name, slot?, result | one_of}}` holds when the latest result of that check about the
  subject is the word given, or one of the words given. The latest result is the last applied one
  in section 9's order: observed time, then sequence, or sequence alone under `basis="recorded"`.
  A result that a later applied record supersedes (`supersedes_sequence`) does not count. In this
  item `record` sets `supersedes_sequence` on no observation, so a result is replaced only by a
  later result of the same check about the same subject.

The check term departs from #6893 section 1.2's wording, "a named external check has a recorded
result". A recorded result is somebody's dated statement, and a later run of the same check
replaces it, so the term reads the latest result, not any result.

Observations are never void. A3.3 voids acts only.

The subject is found as for a fact term. With no slot it is the operation. When the slot is the
one a step or requirement is asked per, it is the identity being asked. For any other slot, it is
the identity bound there. `define` refuses a term that names an undeclared word, check or result,
with the codes `record` uses for each: `unknown_status_word`, `unknown_check`,
`unknown_check_result`.

Section 9's state changes (`completed`, `cancelled`, `superseded`) are recorded in this item as
observations like any other, as section 9 says, but nothing reads their meaning yet. Item 11 gives
it to them, with outcomes: #6893 section 1.5's close by the opening party is an observation whose
producer is that party. Until then, a declared word with one of those names is an ordinary word.

### A3.2 Requirements

An operation type declares `requirements`. Each is `{name, level, resolved_by, per?, holds,
max_age?}`:

- `level` is `hard`, `soft` or `advisory`.
- `resolved_by` is the slot that resolves the requirement when it fails.
- `per`, if given, is a repeating slot. The requirement is then asked once for each identity bound
  there, and a term naming that slot reads that identity. Without `per` it is asked once.
- `holds` is one conjunction of terms (section 4). Top-level alternatives (a list of conjunctions,
  or `any_of`) belong to rules alone, and `define` refuses them here with `invalid_term`.
- `max_age` is optional and maps each fact field the requirement reads to an ISO 8601 duration in
  days, hours, minutes and seconds (`P30D`). Months and years are refused, because their length
  varies.

When the resolving slot does not repeat, the supplier is that slot and its bound identity. When it
repeats, the supplier is the slot, and the item lists every identity bound in it under
`candidates`. `group_by="supplier"` puts the item under the slot.

Each unit of a requirement is read at the as-of time, term by term. A term is in up to three
states, judged separately:

- missing: a fact term whose fact is absent, or a check term whose check has no result about the
  subject. Step terms and observation terms are never missing, and neither is a fact term that
  tests `present`, which judges presence itself; an `equals` or `one_of` term is missing when its
  fact is absent. So a requirement that must be able to say "go and look" reads a check or a
  fact, never an observation term, and #6893 row 3's validity is a check asked per item.
- failing: the value present does not satisfy the term.
- too old: the term's fact is older than its `max_age` at the as-of time. A stale fact stays
  readable, and its value is still judged.

`max_age` covers facts only. A check result carries no limit in this item: #6893 section 1.2
makes it somebody's dated statement, and it stands until a later result.

A unit gives every item that applies, each citing its own records:

- `requirement_unmet` if any term is failing, citing the sequence of every record those terms read;
- `requirement_unknown` if any term is missing, naming each field or check to look for and its
  subject;
- `fact_stale` for each too-old fact, naming the field, the fact's observed time and the limit,
  and under `refreshed_by` each step of the type whose step type produces that field about that
  subject with class `read`, each with its `by`.

A unit whose terms all hold, reading no stale fact, gives nothing. So a stale fact whose value
holds gives `fact_stale` alone, which is the distinction #6894 row 4 asks for. A stale fact whose
value fails gives `requirement_unmet` and `fact_stale`. A stale fact beside an absent second fact
gives `requirement_unknown` and `fact_stale`.

In this item a requirement holds no step back. What a requirement blocks is a rule with action
`require` (section 4), which item 5 builds. Its items carry the level, so a caller can sort them.
They are given whether or not the outcome is done: an unmet hard requirement on a closed
operation is something its caller must see.

`define` refuses:

- two requirements with one name (`duplicate_requirement`);
- a `resolved_by` or `per` that names no slot (`unknown_slot`);
- a `per` slot that does not repeat (`per_not_repeating`);
- a `max_age` key the requirement does not read as a fact, or a duration outside the form above
  (`bad_max_age`);
- a requirement name holding `/` (`invalid_name`).

### A3.3 Reopens (amends section 6)

`reopens: {<word>: [<step>, ...]}` sits on the operation type. Each key must be a declared word
(`unknown_status_word`) and each step a step of the type (`unknown_step`). An observation carrying
such a word voids every act of those steps that applies before it. This amends section 6's
"observed before it" in three ways:

- "Before" is section 9's order under the read's basis. Under `basis="observed"` that is observed
  time, then sequence. Under `basis="recorded"` it is sequence alone. So an act and a reopening
  observation with the same observed time are ordered by sequence: the act is void when it was
  recorded first, and stands when it was recorded after.
- If the observation names an identity, it voids only that identity's acts and the acts that name
  no identity. An identity-less act exists only on a step whose `by` does not repeat, because
  `record` refuses one on a repeating step (`act_identity_required`). So an observation naming one
  person never voids another person's unit, and never makes it owed.
- An act is voided once, by the first reopening observation after it in that order, and that
  observation is the one cited. A second reopening observation voids only the acts between the
  two.

A void act stays in the history. The frontier's step list names each void act and the observation
that voided it, and the unit is owed again until a later act. A void act never infers anything
(A3.5). An inferred act is void when the act it was inferred from is void. A unit of a step that
an observation reopened is inferred only from acts that apply after that observation, so a later
step done before the rejection does not make the rejected step done again (#6892 section 4.9 row
7).

### A3.4 `via` (amends section 3)

A step type may name `via`: a slot of the operation type whose system carries the act (section 3).
`via` is declared on the step type (A2.1). It is never recorded per act, and an act item has no
`via` field. #6893 row 6's fixture declares `via: office` on its `sign` step type. A pinned step
gives no `via` of its own (`pinned_step_shape`). `define` refuses a `via` naming an undeclared
slot (`unknown_slot`).

It also refuses a repeating `via` slot (`via_repeats`), which section 3 does not limit. The
reason: a unit's act is carried by one system, and a repeating slot holds several identities with
nothing in the type to say which one carries a given unit. A type that needs a carrier per unit
declares it with a slot of one identity per operation.

Every item of such a step (`act_owed`, `act_blocked`, `input_missing`) carries `via: {slot,
identity}`, the identity being present when the slot is bound. So does every unit of it in the
frontier's step list, recorded, inferred or void alike, since `via` comes from the step type and
not from the act. `frontier(group_by="via")` groups an item under its `via`, and an item with no
`via` under its supplier. `group_by="supplier"` is unchanged. An item therefore appears under its
supplier in one grouping and under its `via` in the other (#6893 row 6).

### A3.5 Inferred acts

Inference is by unit. A unit is a step asked once, or asked of one identity of its `by` slot when
that slot repeats (frontier, item 1). Before units are evaluated, the pack walks the effective step
graph of the operation's type under the read's time basis (and, from item 5, of its resolved
variant). It infers done each unit that has no act of its own and that a later unit has an
applying, non-void act for. A later unit is a unit of a step reached through `after` or
`derived_after`, followed through every step between, including a step a rule skips or does not
activate. Which earlier units an act infers depends on the unit it is an act of:

- An act of a unit asked once infers every earlier unit, for every identity bound at the as-of
  time. #6893 section 1.5 takes the steps it comes after as done.
- An act of identity X's unit of a repeating slot infers X's earlier units in that slot and the
  earlier units asked once. It infers no unit of another repeating slot, because nothing in the
  type says which of that slot's identities the act followed.

A unit that a rule skips or does not activate is passed through but stays not asked, and is never
inferred. With steps A, B and C in that order, B skipped and C recorded, A is inferred and B stays
not asked.

The frontier's step list gives each done unit a `basis`. It is `recorded` when the unit's own acts
make it done. It is `inferred` otherwise, and then `inferred_from` names the step, the identity if
any, and the sequence of the earliest applying, non-void act that infers it. The frontier counts
`acts: {recorded, inferred}`, the number of done units on each basis.

The shared unit view for A3.4 and A3.5 is `steps[].units`, beside the existing step summary.
It lists the step's `by` units: one per bound identity for a repeating slot, or one unit for a
slot that does not repeat, with its identity when bound. Identities appear in the order their
first binding applies in section 9's order under the read's basis (the read's time basis, never
a unit's `basis`): observed time then sequence under `basis="observed"`, sequence alone under
`basis="recorded"`, after the as-of cut. The same order places every act below, and "earliest"
in A3.5 means first in it. Repeated bindings of the same identity add no unit and do not move it.
This is the read's binding order, not unconditional recording order. Each unit gives:

- `identity`, when present, and `asked`, a boolean. A skipped or nonactivated unit has
  `asked: false` and no `basis`.
- `basis: "recorded"` and `sequence` when its own applying, non-void act makes it done. Its own
  act wins over inference, and `sequence` is that of its first applying, non-void act in that
  order.
- `basis: "inferred"` and `inferred_from: {step, identity?, sequence}` when inference makes it
  done. The source is the first applying, non-void act in that order that is eligible under
  A3.3 and A3.5, so a recorded unit and an inferred unit are placed by one order. `sequence` is
  given only inside `inferred_from`, not as the unit's own sequence.
- `via: {slot, identity?}` when the step type declares the A3.4 carrier, on every unit of the
  step as A3.4 says: recorded, inferred, not yet done, and `asked: false` alike. The carrier
  identity is omitted while its slot is unbound.

An omitted `basis` means no applying done act for that unit; `sequence` and `inferred_from`
are then absent. `inferred_from` is absent for a recorded basis and present only for an inferred
basis. The top-level `acts: {recorded, inferred}` counts asked done units on each basis, in
A3.5's scope; it does not count records or units a rule does not ask. Existing `not_asked` and
void-history rows keep their shape and meaning. A step's existing void rows also carry its
declared `via`, with the same bound-identity omission. When the act that makes a unit done
becomes void, whether its own act or an inferred unit's source act, the unit is read again by
the rules above over the remaining applying, non-void acts in the whole order, wherever the void
act stood in it: its first own act makes it `recorded`; else the first act eligible under A3.3
and A3.5 makes it `inferred`, even when that act comes before the void act; otherwise it has no
`basis` and is owed again (A3.3). No void-history row is synthesized for an inferred unit; a
void act of the unit's own keeps its own void-history row.

### A3.6 Recording an act by act type

In place of `step`, an `act` item may give `act_type` together with exactly one of `by` (a slot)
and `role` (a role from the forms list, A1.1). Giving both, or neither, or `step` beside
`act_type`, is refused as an invalid item, as every malformed item is, with nothing written. The
steps considered are those of the operation's type and resolved variant (A1.5), or, while the
variant is undecided, the steps common to every variant (section 6). A step fits when its step
type's act is `act_type` and its `by` is that slot, or is a slot carrying that role.

- Where several fit, the act is placed on every fitting step with no activating condition (no
  activate rule), and the reply says which (#6904 section 4, A1.5).
- Where every fitting step has an activating condition, `record` refuses with `act_ambiguous` and
  names the candidates.
- Where none fits, it refuses with `act_unplaced`.

One caller key writes one row (section 9): the act is one row, whose payload names every step it
was placed on and keeps the item as submitted under `placed: {act_type, by | role}`. The frontier
reads that row as an act of each step it names. The identity the item names is the identity of
the act on each of those steps. Each placed step must accept it as an act naming that step would
be accepted: on a step whose `by` repeats, the act must name an identity
(`act_identity_required`) bound in that slot (`act_identity_unbound`), and it lands on that
identity's unit. If any placed step refuses, the item is refused whole and nothing is written.

A retry is matched on the item as submitted. The same caller key with the same submitted item
returns the first reply, `replayed`, naming the steps placed the first time. Selection does not
run again, so a change to the step set since then (a rule, a variant, a binding, a new version)
does not move the act. The same key with a different submitted item is `caller_key_conflict`, as
for every other item.

### A3.7 Admission, digests, graph nodes and landing

No verb is added. `record` items gain `observation` and the act form of A3.6, and `frontier`'s
`group_by` gains `via`, so the lists of ADR-103 Amendment 3 do not change. The new stored fields
(`status_words`, `checks`, `requirements`, `reopens`, and a step type's `via`) are left out of the
bytes when empty, so a type published before this item keeps its digest.

The working graph (A2.10) gains section 2's `requirement` and `status_word` nodes in 4a, written
by `define` as A2.10 writes the others (#6893 section 1.1 asks for requirements as nodes of the
operation type). This amends A2.10 with two keys and five edges:

- an operation type's requirement: `operation/requirement/<operation type>/<requirement>`, four
  segments. A2.10's step-input requirement keys have five (published step type) or six
  (shorthand), so the forms do not collide.
- a status word: `operation/status_word/<operation type>/<word>`, the word escaped.
- operation type `contains` requirement. The node's properties hold `level`, `resolved_by`, `per`
  and `max_age`.
- operation type `contains` status word. The node's properties list the checks that take it as a
  result.
- requirement `links_to` a forms field it reads as a fact, `role: requires`, as A2.10's step-input
  requirements do.
- requirement `links_to` status word, `role: reads`. The store holds one edge per source, target
  and relation, so the edge's `checks` lists, sorted, every check whose term reads the word, and
  `observation` says whether an observation term reads it; `checks` is empty when only
  observation terms do.
- status word `links_to` step type, `role: reopens`.

Checks get no node: section 2 has no such type, so a check lives in its result words' properties
and in the `reads` edges. The removal rule of A2.10 covers these nodes and edges as it covers the
others.

It lands as two pull requests, after item 3.

4a: A3.1 to A3.3 and the graph nodes of A3.7. Arms:

- #6893 row 3. R1 asked per item, holding a check term on a declared `validity` check, resolved
  by `applicant`. With two applicants bound, an item with no result gives `requirement_unknown`
  with supplier `applicant` and both applicants under `candidates`.
- #6893 row 4. A result `invalid` gives `requirement_unmet` citing that observation's sequence.
- Latest result. `valid` observed on day 1 and `invalid` on day 2: as of day 3 the term fails, and
  as of day 1 it holds.
- #6894 row 4. The lien fact a read step produces, with `max_age` 30 days. Before any read it
  gives `requirement_unknown`. At 31 days after the read it gives `fact_stale` alone, naming the
  read step. As of the day after the read it is satisfied.
- A stale fact whose value holds gives `fact_stale` alone. A stale fact whose value fails gives
  `requirement_unmet` and `fact_stale`. A stale fact beside an absent second fact gives
  `requirement_unknown` and `fact_stale`.
- #6892 section 4.9 row 7.
- A reopening observation and an act at the same observed time, in both sequence orders. Two
  reopening observations after one act, with the first cited.
- The graph nodes and edges above, after a define and after a second version that drops a
  requirement.
- Digests. An operation type, a standalone step type and a shorthand step type published before
  item 4 and defined again after give the same bytes and the same digest.
- One arm per new refusal code, and one each for `invalid_term` on alternatives and for the three
  unknown codes in a term.

4b: A3.4 to A3.6. Arms:

- #6893 row 5. Its fixture records a `valid` result for every bound item, so its frontier is empty
  with nothing unmet.
- #6893 row 6.
- Arm A1.5: two fitting unconditional steps both get the act, in one row.
- Two applicants bound, `sign` recorded for the first only, `issue` recorded, `submit` never
  recorded, channel not online, and R1 asked per item with one item bound and no result. The
  second applicant's `sign` and `submit` are inferred from `issue`, the first applicant's `sign` is
  recorded, and the frontier holds R1's `requirement_unknown` for that item and nothing else.
- An act of one applicant's unit infers only that applicant's earlier units and the units asked
  once.
- A, B and C with B skipped and C recorded: A inferred, B not asked.
- A void act's inferred predecessors are void too. After a rejection, a later step done before it
  does not re-infer the rejected step.
- A retry of a placed act after a rule change returns the first reply.
- An act item with both `by` and `role`, and one with neither, are refused with nothing written.
- One arm per new refusal code.

## Amendment 4 (2026-11-29): declared fact fields, and the binding a term reads

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #6899 item 4. Until now `record` takes a fact about any field, so a misspelt field is stored
and no term ever reads it. This amendment lets an operation type declare the facts it takes
(A4.1 to A4.3), and states which binding a term reads on a slot other than the one it is asked
per, which sections 4 and A3.1 leave implicit (A4.4). It adds to A3.7's rule on stored fields
(A4.5) and changes no other sentence.

### A4.1 `facts`

An operation type may give `facts`, a list of entries `{field, slot?, json_type}`.

- `field` is a forms-pack field by its canonical name. `define` refuses a field the forms pack has
  not loaded (`unknown_field`), as A2.2 does.
- `slot`, when given, is a slot the type declares (`unknown_slot`), and the fact is about the
  identity bound there. Without `slot` the fact is about the operation.
- `json_type` is the JSON type of the recorded value: `string`, `number`, `boolean`, `object` or
  `array`. `number` covers integers and fractions alike. There is no schema language, and nothing
  checks it against the forms value type.

One field may be declared once per subject: once about the operation and once per slot. A second
entry for the same field and subject is refused (`duplicate_fact`). An empty list is refused
(`invalid_document`), so that an absent list, which A4.5 leaves out of the bytes, is never confused
with a list that takes no fact.

A type without `facts` behaves as before: `record` takes a fact about any field.

### A4.2 What `record` checks

For a type that gives `facts`, each fact item is checked before anything of the call is written:

- The field and subject must match an entry. A fact with no `identity` matches an entry without a
  slot. A fact with an `identity` matches an entry whose slot holds that identity in the history the
  call sees, with the bindings of earlier items of the same call counted. With no match the call is
  refused (`unknown_fact_field`), naming the field and the subjects the type declares for it.
- The value's JSON type must be the entry's `json_type` (`fact_json_type_mismatch`), naming the
  field, the declared type and the type given. A `null` value has no declared type and is refused
  the same way. When the identity is bound to more than one slot that declares the field, the
  value must match each of their `json_type`s.

A refused item refuses the call, and nothing of it is written.

The digest and external reference that section 9 allows in place of a value is not built yet.
When an item builds it, it is its own item field and never a shape of `value`, and it is taken
under any declared `json_type` with no type check, because the pack does not hold the value.

### A4.3 What `define` checks

For a type that gives `facts`, every fact the type itself reads or writes must be declared, so
the list is the whole set:

- each fact term of a rule, a named condition, a variant selector or a requirement (A3.2), both
  fields of a term that compares two facts included, with the slot the term names or none;
- each `requires` and `produces` entry of its steps (A2.2), including those of the step types it
  pins, with the slot the entry is about.

An undeclared one is refused (`unknown_fact_field`), naming where it is read. A field name matches
exactly as declared, after define writes canonical names, and a rule term spelled otherwise is
refused `unknown_fact_field`. A
declared entry that nothing reads stays valid, because a caller may record facts for its own
reads. An item that later adds a term reading a fact adds it to this check.

### A4.4 The binding a term reads on another slot

A fact term names a slot or none (section 4). When the slot is the one the step or requirement is
asked per, the term reads the identity being asked, as A3.1 says. For any other slot, the term
reads the identity bound there. A term on a repeating slot other than the one asked is refused at
`define` (`fact_term_outside_expansion`), so a term never chooses among several identities.

This states what the pack does today and changes no reply. Observation and check terms find their
subject the same way (A3.1), so the sentence holds for them as written.

### A4.5 Digests, admission and landing

`facts` is left out of the bytes when absent, as A3.7 says of the other stored fields, so a type
published before this item keeps its digest. No verb is added. `define` gains `duplicate_fact`,
and `define` and `record` gain `unknown_fact_field`; `record` gains `fact_json_type_mismatch`.
The working graph gains no node or edge in this item.

It lands as one pull request, after 4a. Arms:

- A type without `facts`: `record` takes a fact about an undeclared field, as before.
- A type with `facts`: a fact about an undeclared field is refused `unknown_fact_field` with
  nothing written, including the call's earlier items.
- A slot entry: a fact about an identity bound to that slot is taken; one bound earlier in the same
  call is taken; one bound only to another slot is refused; a fact with no identity is refused
  where the field is declared only about a slot.
- Each of the five JSON types is taken with a matching value and refused with another; an integer
  and a fraction are both taken as `number`; `null` is refused.
- `define` refuses a rule term, a requirement term and a pinned step type's `requires` entry on an
  undeclared field, an empty list, a duplicate entry, an unknown slot and an unloaded field.
- An operation type published before this item, defined again, gives the same bytes and digest.
- A4.4: a rule on a step by `clerk` with a term on a fact about the one-identity slot `office`
  holds when the identity bound to `office` has the fact, and not when only an applicant has it.
  A term on a repeating slot other than the one asked stays refused at `define`.

## Amendment 5 (2026-11-30): item 5, named conditions, variants and gap codes

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves build item 5 and #6894 rows 5, 6 and 8. Row 7, a rule whose premise has alternatives, is
built as section 4 states it and needs no text here. This amendment states the stored shape and the
reads of named conditions (A5.1), variants (A5.2) and gap codes (A5.3). It changes one sentence of
section 6 and adds one to it, names each where it is changed, and changes no other sentence.

### A5.1 Named conditions

An operation type may give `conditions`, a list of `{name, holds, note?}`. `holds` is one
conjunction of terms (section 4). Alternatives belong to rules alone, and `define` refuses them here
with `invalid_term`, as A3.2 does for a requirement. `note` is free text on where the condition is
measured. It is stored and returned with the condition, and nothing reads it.

A term `{condition: {name}}` holds when the condition does. It may stand in a rule's `when` or
`unless`, a requirement's `holds`, a variant's `when` (A5.2) and another condition's `holds`. A
condition is read where it is used, as though its terms were written there: a term on the repeating
slot that a step or requirement is asked per reads the identity being asked (A3.1), a term on any
other slot reads the identity bound there (A4.4), and the as-of time is the read's. One condition
used by a step asked per applicant is therefore read once per applicant.

In a requirement, a condition's terms are judged one by one, as A3.2 judges the requirement's own: a
missing fact inside the condition gives `requirement_unknown` naming that fact, and a too-old one
gives `fact_stale`. A condition term is itself never missing and never too old. A fired activation's
`records` (section 4) include the records the condition's terms read, as if they were written in
the rule.

The type stores the reference, never the condition's terms copied into each place that uses it. A
version that changes one condition therefore changes the reading of every rule, requirement and
variant that names it, and none of their stored bytes. That is #6894 row 8.

`define` refuses:

- a term naming a condition the type does not give (`unknown_condition`);
- two conditions with one name (`duplicate_condition`);
- a condition that names itself, directly or through others (`condition_cycle`), naming the
  conditions on the cycle in order;
- an empty `holds` (`invalid_term`);
- a condition name holding `/` (`invalid_name`);
- at each use, a term of the condition that A4.4 refuses at that place
  (`fact_term_outside_expansion`), naming the condition and the use;
- a condition whose terms, followed through the conditions they name, read more than one repeating
  slot (`fact_term_outside_expansion`), because no unit is asked per two slots.

A condition that nothing uses stays valid. A4.3 already counts a condition's fact terms among the
facts a type must declare.

`frontier` gains `conditions`, listing every condition of the type in declared order with its
`note` when given, because that list is how a case is described (#6894 section 1.7). A condition
that reads no repeating slot, its terms followed through the conditions they name, gives `held`,
which is false when a term is missing. A condition that reads a repeating slot is read once per
identity bound there and gives `slot`, `held_for` and `not_held_for`, each list in binding order, so
a condition about the applicant says which applicants it holds for. A type without conditions gets
no `conditions` field. `replay` reports the same list when item 8 builds it.

### A5.2 Variants

An operation type may give `variants`, a list of `{name, when, steps}`:

- `when` is one conjunction of terms, and alternatives are refused (`invalid_term`). A term on a
  repeating slot is refused (`fact_term_outside_expansion`), because a variant is chosen once for
  the operation.
- `steps` names steps of the type. A step may be named by several variants. A step that no variant
  names is common to all of them, and a variant may name no step of its own.

The variant is selected at the as-of time:

1. When the history holds a `variant` record (below) observed at or before the as-of time, the
   latest such record selects, and no `when` is read.
2. Otherwise the variants are read in declared order. A variant whose `when` holds is selected. One
   with a failing term is passed over. At the first one with a missing term (A3.2) and no failing
   term, selection stops undecided. A fact about a slot with nothing bound is missing, except
   under a `present` term, which reads it as absent (A3.2, A37.4).
3. When every variant is passed over, none is selected.

The frontier asks the common steps and the selected variant's steps. While selection is undecided
it gives one `variant_undecided` item, naming each missing field or check of the variant it stopped
at, the subject's slot, and for a field the places it may be found in the order A1.4 gives them, and
it asks the common steps only. With none selected it gives one `variant_none` item, naming each
variant and its first failing term, and asks the common steps only.

A step outside the selected variant is not asked: it gives no `act_owed`, `input_missing` or
`act_blocked`, no rule on it is evaluated, and an `after` naming it is satisfied for the steps that
follow. While the variant is undecided or none is selected, a common step ordered after a variant's
step is blocked, and its `act_blocked` item names the variant item it waits on.

Requirements are asked whatever the variant. A requirement that applies under one variant only is
not expressible in this item.

`record` gains a `variant` item, `{variant: <name>}`, refused with `unknown_variant` for a name the
type does not give. It pins the choice from its observed time, and a later one changes it. An act on
a step outside the selected variant is recorded and kept, and counts once a variant naming the step
is selected.

For a type with variants, the frontier's top level gains `variant: {name, by, since, records}`.
`name` is the selected variant, or null. `by` is `record` or `selector`, or null when none is
selected. `since` is the observed time from which the selection holds: that of the pinning record,
or of the latest record the selecting `when` read. It is null when no variant is selected or the
selecting `when` read no record. `records` cites the `variant` record, or the records the selecting
`when` read.

This amends section 6's sentence "The resolved variant is a record of the operation", and departs
in mechanism from #6894's "An operation records which variant it resolved to and when". The variant
is computed on every read from the selectors, and a record exists only where a caller pins one.
Writing a record on each resolution would make `frontier`, a read, write to the history, and a
choice recorded before a deciding fact changed would hide that change. Which variant, and from when,
are still answered at any as-of time: `frontier` at that as-of gives `variant.name` and
`variant.since`, read from the same records. Section 6's other sentence on the record, that a change
of variant is a later record and never an edit, holds for the pinned record.

`define` refuses two variants with one name (`duplicate_variant`), a step name the type does not
give (`unknown_step`) and a variant name holding `/` (`invalid_name`). An empty `variants` list is
the same as none.

### A5.3 Gap codes

A gap code names one kind of gap a frontier item can show, and the party that resolves it. It is
declared where the thing it codes is declared.

A step type may give `gap_codes`, a list of `{code, field, slot?, party}`, as section 3 and #6894
section 1.4 give it. `field` and `slot` name one of its `requires` entries (A2.2), and the code
matches that input's `input_missing` item. `party` is a slot name, as the step type's `by` is, so
an operation type that pins the step type must declare it (`unknown_slot`, A2.1). A pinned step
gives no `gap_codes` of its own (`pinned_step_shape`), and an in-type step gives them inline, as it gives
`requires`. A step input's code has no `state`, because the one gap an input shows before item 11 is
`input_missing`. A body of step definitions published once therefore keeps its codes with its steps
in every operation type that pins them.

An operation type may give `gap_codes`, a list of `{code, requirement, state, party}`, because the
requirement is the operation type's (A3.2). `state` is `unknown`, `unmet` or `stale`, matching the
requirement's `requirement_unknown`, `requirement_unmet` and `fact_stale` items. `party` is a slot
of the type, and it may differ from the requirement's `resolved_by`: an unknown lien is looked up by
the clerk, and an unmet one is cleared by the owner. `conflict` is refused (`unsupported_gap_state`)
until item 11 builds conflicts, because a selector that matches nothing would read as working.

An item of those four kinds that matches a code carries `gap: {code, party}`. One that matches none
carries `gap: null`, which is section 6's empty code, and the frontier's top-level `uncoded` counts
those. No other kind of item carries `gap` or is counted. An operation type that gives no gap code
and pins no step type that gives one gets neither field, so its reply is the one it gets today.

This adds one sentence to section 6, after the paragraph on gap codes: "A gap code on a
requirement is declared on the operation type, since the requirement is."

One code may be given more than once: on several inputs of a step type, on the inputs of several
step types an operation type pins, or on several states of one requirement, so that a code covering
more than one place loads without loss. Every giving of one code, across an operation type and the
step types it pins, must name the same `party`. `define` refuses one code with two different
parties, and two different codes on one selector, that is one `field` and `slot` of a step type or
one `requirement` and `state` of an operation type (`duplicate_gap_code`); a `field` and `slot` that
name no `requires` entry of the step type (`unknown_input`); a `requirement` the type does not give
(`unknown_requirement`); and a code holding `/` (`invalid_name`).

### A5.4 `hold` and `require`

Section 4 lists four actions, and A3.2 says that item 5 builds `require`. Rows 5 to 8 need neither,
and nothing yet states what a held step or a required step shows on the frontier. Both stay out of
5a to 5c below, and `define` keeps refusing them as it does today. Amendment 6 states them, and they
land as 5d, after 5c, so A3.2's "which item 5 builds" stands: `require` is the last pull request of
item 5.

### A5.5 Digests, admission and landing

No verb is added, and `record` gains the `variant` item. An operation type's `conditions`,
`variants` and `gap_codes`, and a step type's `gap_codes`, are left out of the bytes when empty, as
A3.7 says of the others, so an operation type or step type published before this item keeps its
digest. The new refusal codes are `unknown_condition`, `duplicate_condition`, `condition_cycle`,
`duplicate_variant`, `unknown_variant`, `duplicate_gap_code`, `unknown_requirement`, `unknown_input`
and `unsupported_gap_state`. The new frontier items are `variant_undecided` and `variant_none`. The
working graph gains no node or edge in this item: section 2's `named_condition`, `variant` and
`gap_code` nodes are written by a later amendment that gives their keys and edges, as A3.7 did for
requirements.

It lands as three pull requests after item 4, in this order.

5a: A5.1. Arms:

- #6894 row 8. Three rules on three steps each name one condition. Under version 1 the condition
  holds on a recorded fact and all three steps are activated. Version 2 changes the condition's one
  term; against the same history none of the three is activated, and the three rules' stored bytes
  are unchanged.
- A condition used by a rule on a step asked per applicant holds for the applicant who has the fact
  and not for the other.
- In a requirement, a condition with an absent fact gives `requirement_unknown` naming that fact,
  and one with a too-old fact gives `fact_stale`.
- A condition that names another reads it, and a cycle of two is refused naming both.
- `frontier.conditions` lists a condition that reads no repeating slot, once held and once not,
  and a condition about the applicant with two applicants bound and holding for one, under
  `held_for` and `not_held_for`. A `note` is returned as given.
- An activation's `records` include the records the condition read.
- One arm per new refusal code, and the digest arm of A4.5.

5b: A5.2. Arms:

- #6894 row 6. With `municipality` unbound, the frontier gives `variant_undecided`, naming the
  deciding fact about `municipality` and its places, and only the common steps. Bound, with the
  fact recorded, the selected variant's steps are asked beside the common ones.
- Two variants that both hold: the first declared is selected.
- None holds: `variant_none` and the common steps only.
- A `variant` record selects from its observed time, with `since` that time, and the selectors
  decide before it, with `since` the observed time of the deciding fact; a second record changes
  the choice.
- A common step after a variant's step is blocked while the variant is undecided. Once a variant is
  selected, a common step after the other variant's step is owed.
- An act on a step outside the selected variant is kept, and counts once a variant naming the step
  is selected.
- One arm per new refusal code, and `record` refusing `unknown_variant` with nothing written.

5c: A5.3. Arms:

- #6894 row 5. A requirement with a code on `unknown` gives `requirement_unknown` carrying the code
  and party; a second requirement with no code gives an item with `gap: null`, and `uncoded` is 1.
- Each of the four item kinds matched by a code: `input_missing` by a pinned step type's code and
  by an in-type step's, and the three requirement items by the operation type's.
- A step type whose code names a `party` slot the pinning operation type does not declare is
  refused `unknown_slot`, and a pinned step that gives `gap_codes` is refused `pinned_step_shape`.
- A type without gap codes gets the same reply as before, with no `gap` and no `uncoded`, and a
  step type published before this item keeps its digest.
- One code on two inputs of a step type: both `input_missing` items carry it. One code on the
  `unknown` and `stale` states of one requirement: both items carry it.
- `duplicate_gap_code` for one code with two parties, given once on a pinned step type and once on
  the operation type, and for two different codes on one selector.
- One arm per other new refusal code, `conflict` included.

## Amendment 6 (2026-11-30): item 5d, `hold` and `require`

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves build item 5d, which A5.4 deferred to this amendment. #6894 section 1.6 names the actions a
rule may take, "the action is one of activate, skip, hold for a person, require", and gives no
behaviour for the last two. Its section 4 has no acceptance row for either. This amendment states
what a held step and a required step show (A6.1 to A6.4), and adds two acceptance rows of its own
(A6.5). It changes no sentence of the sections above.

### A6.1 The two rule shapes

A `hold` rule is section 4's record with action `hold`: `{step, action: hold, owner, when,
unless?, citation?, status}`. Its `owner` is required, because #6894 asks for the step to be held
for a person, and the frontier must name that person. `define` refuses a `hold` rule without an
owner (`missing_owner`). The owner is an opaque reference, as for the other actions.

A `require` rule is `{step, action: require, requirement, when?, unless?, citation?, owner?,
status}`. `requirement` names a requirement of the operation type (A3.2). A `require` rule given
without `when` compiles to one empty conjunction, which always holds, so it fires whenever its
`unless` does not. `define` refuses:

- a `requirement` the type does not give (`unknown_requirement`);
- a `require` rule without `requirement`, and a `requirement` on a rule of any other action
  (`misplaced_requirement`).

### A6.2 Which rule decides a unit

Rules on a step are read per unit, as section 4 and A5.1 read them. When rules of several actions
fire for one unit, they are taken in this order: skip, hold, require, activate.

- A firing `skip` rule leaves the unit not asked, as today. No other rule on it is shown.
- Otherwise activation decides whether the unit is asked, as today. `hold` and `require` never ask
  a unit that is not asked.
- For an asked unit with no act, a firing `hold` rule holds it (A6.3). Without one, a firing
  `require` rule whose requirement does not hold for the unit holds it back (A6.4). Of several
  firing rules of one action, the first declared is the one reported.
- An `activated` record stays on the unit, whichever item it gives.

A unit whose slot is unbound gives `slot_unbound`, as today, and neither action is read for it.

### A6.3 Hold

A held unit gives `act_blocked` in place of `act_owed`. The item gains `held_by: {rule,
alternative, records, owner}`. `rule`, `alternative` and `records` are as section 4 gives them for
`activated`, and `owner` is the rule's owner. When the step's predecessors are not all done, the
item also carries `waits_on`, as today.

No status word is added. A step reads `blocked` when every asked unit without an act is held, held
back (A6.4) or waiting on a predecessor; otherwise it reads as today. A repeating step with one
applicant held and one not gives `act_blocked` for the first and `act_owed` for the second, and its
row reads `owed`. A held step is not done, so the steps after it wait on it, as on any step not
done. `group_by` puts a held item under `{owner: <owner>}`, beside any `waits_on` suppliers.

A hold is not a refusal. `record` keeps an act on a held unit, and the act counts: the unit is done,
as an act on a blocked step is today. Measurement reports it: `conform` (section 12) lists such an
act as the departure `done_while_held`, naming the rule. Until `conform` is built, the act is kept
and counted, and nothing else reports it.

### A6.4 Require

A firing `require` rule reads its requirement for the unit, matched as below. When the requirement
gives `requirement_unmet`, `requirement_unknown` or `fact_stale` for the matched unit, the step's
unit is held back. It gives `act_blocked` in place of `act_owed`, and the item gains `required_by:
{rule, alternative, records, requirement, level, items}`. `items` lists the requirement's items for
the matched unit, as A3.2 gives them, `refreshed_by` included.

- Every level holds a step back. `level` is returned so that a caller can sort, and `advisory` is
  not a pass.
- A stale fact alone holds a step back, though its value holds. The `fact_stale` item under `items`
  names the read step that releases it under `refreshed_by`.
- The requirement's own items are still given, as A3.2 says. `required_by` adds to them and
  replaces none.

A requirement unit is matched to a step unit as follows:

- A requirement without `per` has one unit, which applies to every unit of the step.
- A requirement whose `per` is the step's `by` slot is read for the same identity.
- A requirement whose `per` is another repeating slot holds for the step only when it holds for
  every identity bound there. One that does not holds back every unit of the step, and `items`
  names each identity.

### A6.5 Acceptance rows added here

15. A `hold` rule on "issue the permit", with owner `planning-officer`, fires on a recorded
    objection observation. The frontier gives `act_blocked` with `held_by` naming the rule,
    alternative 0, the observation's sequence and the owner. The step reads `blocked`, and grouped by
    supplier the item sits under the owner. After an observation that meets the rule's `unless`, the
    step is owed. An act recorded while the hold fires is kept and counts.
16. A `require` rule on "issue the permit" names the hard lien requirement, whose `max_age` is
    `P30D`. With no lien fact, it gives `act_blocked` whose `required_by.items` holds
    `requirement_unknown`. With a holding fact observed 31 days before the as-of time, `items` holds
    `fact_stale` alone, with `refreshed_by` naming the read step. With a holding fact observed the
    day before, the step is owed. With the requirement's level `advisory`, the first two reads are
    unchanged.

### A6.6 Digests, admission and landing

No verb is added. `action` gains `hold` and `require`, and a rule's `requirement` is left out of the
bytes when absent, so a type whose rules only activate or skip keeps its digest. The new refusal
codes are `missing_owner` and `misplaced_requirement`, and `unknown_requirement` gains a second use.
The new item fields are `held_by` and `required_by`. The working graph gains no node or edge.

It lands as 5d, one pull request after 5c. Arms:

- Rows 15 and 16 above.
- Precedence. Firing `skip` and `hold` rules on one unit: not asked, with no `held_by`. Firing
  `hold` and `require` rules: `held_by` alone. An `activate` rule that does not fire, beside a
  firing `hold`: not asked.
- Per unit. Two applicants, a `hold` rule premised on a fact about the applicant, recorded for one
  of them: `act_blocked` for that one and `act_owed` for the other, and the step reads `owed`.
- Matching. A `require` rule on a step asked per applicant, naming a requirement `per` the applicant
  that fails for one applicant: that applicant's unit alone is held back. The same requirement
  without `per`, failing: both units are held back.
- An act recorded on a held unit makes the step done.
- One arm per new refusal code, `unknown_requirement` on a rule included, and the digest arm of
  A4.5.

## Amendment 7 (2026-11-30): item 11, `operation.check` and the order of a fact after a step

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #6892 section 4.9 row 10:

> | 10 | C, eligibility fact dated before the consent act | a finding from `operation.check`; the
> frontier is unchanged |

and the sentence of its section 4.8 that row 10 rests on, for fixture C:

> a precondition that the consent is signed _before_ any eligibility fact is recorded (a
> precondition over time, checked from `observed_at`)

The issue calls this order a precondition. It is declared on the fact entry of A4.1 (A7.1) and not
as a precondition term, because a precondition term is read by the frontier and changes it, and
row 10 requires the frontier unchanged. This amendment adds the verb `operation.check` for one
operation (A7.2), the one finding row 10 asks for (A7.3), and states that the frontier does not
read it (A7.4). It changes no sentence of the sections above.

### A7.1 Declaring the order

An entry of `facts` (A4.1) may give `after`, a list of steps of the operation type. It states that
the fact is recorded only after an act of each named step. The measure is the act, as the issue's
"signed before" says, and not the step being done. `define` refuses a step the type does not
declare (`unknown_step`), and an empty list or one naming a step twice (`invalid_document`).
Because `after` sits on a `facts` entry, only a type that gives `facts` can declare it.

### A7.2 The verb

`operation.check(operation, as_of?, basis?)` reads one operation and returns `findings`, a list.
It writes nothing. As every `operation.*` read does, it filters by the token's visible namespaces
(section 10), and `as_of` and `basis` are read as section 9 reads them for `frontier`.

The findings list is open, and each finding's `kind` tells it apart from the others. This amendment
defines one kind (A7.3). It does not define the whole verb. Section 4.4 of #6892 names four more
kinds, and each is still owed:

- conflicts and must-match failures, which row 11 of section 4.9 tests, in item 11;
- values outside a domain and placeholder values on required lines, which no row of section 4.9
  tests, in item 11, whose pull request for them adds one acceptance row each.

Section 8's `operation.check(type=..., mode="sources")` is a second form of the same verb, read
over a type, and item 6 builds it. The two forms are told apart by `operation` and `type`. Until
item 6 lands, a call that gives `type` is refused (`invalid_params`), and a call that gives both is
refused the same way after it.

### A7.3 The finding `fact_before_step`

"Dated" in row 10 is read as the fact's observed time (section 9), never as a date inside the
fact's value: `json_type` has no date type, and A4.1 rules out a schema language.

For each applying fact record on a field whose entry gives `after`, and for each step that `after`
names, the fact is compared with the step's units in section 9's order under the read's basis:
observed time and then sequence under `basis="observed"`, sequence alone under
`basis="recorded"`.

- Which units. A fact about an identity bound to the slot the step is asked per is compared with
  that identity's unit. Any other fact, about the operation or about another slot, is compared with
  every asked unit of the step. A unit that a rule skips or does not activate is not compared.
- In order. The fact is in order for a unit when an applying, non-void act of that unit comes
  before it. An inferred unit (A3.5) is compared through the act it is inferred from, named by
  `inferred_from`. A void act (A3.3) is never compared, so a fact whose only earlier act was voided
  afterwards is not in order. A unit with an earlier applying, non-void act is in order even when
  it was held (A6.3) or a requirement it needs was unmet (A3.2, A6.4) when the act was recorded.
- Out of order. Otherwise the fact gives one finding for that unit: `{kind: "fact_before_step",
  field, fact: {key, sequence, observed_at}, step, identity?, act}`. `act` is the unit's earliest
  applying, non-void act, which comes after the fact, as `{sequence, observed_at, basis}`, or
  `null` when the unit has none. A fact recorded while the step has no act is the plainest breach
  of the order, and it gives the finding with `act: null`.

A finding stays once the step is done later: consent signed after the eligibility fact leaves the
fact before it, and the finding then names that act.

### A7.4 The frontier does not read findings

No item, status, count or group of `frontier` changes because a finding exists, and `frontier`
returns no field from this amendment.

### A7.5 Digests, admission and landing

`after` is left out of the bytes when absent, as A3.7 says of the other stored fields, so a type
published before this item keeps its digest. The pack gains the read verb `operation.check`, which
reads only the pack's tables, so `REQUIRES` is unchanged. `define` gains `unknown_step` on a fact
entry. The working graph gains no node or edge.

It lands as one pull request in item 11, after this amendment. Arms:

- #6892 section 4.9 row 10, as fixture C: an eligibility fact observed before the consent act gives
  one `fact_before_step` naming the act, and the frontier's items and steps equal those of the same
  history with the fact observed after the consent act, which gives no finding.
- A fact recorded with no consent act at all gives one finding with `act: null`. The consent act
  recorded afterwards, observed after the fact, leaves one finding, now naming that act.
- The fact and the act with the same observed time are ordered by sequence, once each way.
- Under `basis="recorded"`, a fact recorded after the act but observed before it is in order.
- A consent act voided by a reopening observation after the fact, then a new act: one finding.
- A consent act recorded while a `hold` rule on the consent step fires, then the fact: no finding.
  The same with a `require` rule on the consent step whose requirement is unmet: no finding.
- A consent unit inferred from a later act that comes before the fact: no finding.
- A step asked per a repeating slot: a fact about one identity is compared with that identity's
  unit alone; a fact about the operation gives one finding per unit out of order.
- A step that a rule does not activate gives no finding.
- `define` refuses `unknown_step`, an empty `after` and a step named twice; a call giving `type`
  is refused `invalid_params`; a type published before this item keeps its digest.

## Amendment 8 (2026-11-30): item 11, document records and `document_missing`

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #6892 section 4.9 row 9:

> | 9 | B, zoning certificate absent | submission is `act_blocked`; the certificate is
> `document_missing` under the municipality |

with the issue's fixture B (section 4.8): "municipality issues a zoning certificate (precondition
for submission)" and "`document_missing` whose supplier is a third party; `act_blocked` on
submission until the certificate exists"; its section 4.5 rows, "`document_missing` | A `requires`
line has no document instance of the type | the type's issuer class, bound through a slot" and
"`act_blocked` | A step whose precondition does not hold | names the precondition and _its_
supplier"; and its section 4.3: "Document instance: a document type, a reference to where the
bytes live (the store never needs the bytes), a digest, who issued it, its date."

The requiring line is ADR-223's (section 3), and its document type and issuer class are
ADR-223's (section 1). This amendment adds the slot that an issuer class is bound through (A8.1),
a step's document type (A8.1a), the `document` record (A8.2), the item (A8.3), the one place
where the item stands for an owed act (A8.4), and the fixture (A8.5). It changes no sentence of
the sections above. ADR-223 section 3's `forms.check`, which reports nothing for a requiring line,
is unchanged.

### A8.1 An issuer class bound through a slot

A slot of an operation type may give `issuer_classes`, a list of issuer classes (ADR-223 section
1). It states that a document of a type with that issuer class is issued by the identity bound to
the slot. `define` refuses one class on two slots of the type (`duplicate_issuer_class`) and an
empty list (`invalid_document`). A class that no loaded document type carries is taken, since a
type may be loaded later.

### A8.1a A step's document type

A step type, and a step given inside a type, may give `document_type`, the document type its act
is done on (#6892 section 4.2, where a step is the tuple of act type, document type, by slot,
necessity and preconditions). `define` refuses one that the forms pack has not loaded
(`unknown_document_type`), as #6892 section 4.4 asks. Section 4.2 reads the document type as
always present, but here it is optional: an absent `document_type` is left out of the bytes, so a
step type published before this item keeps its digest. A step without one names no document type,
and A8.3 reads no requiring line for it.

### A8.2 The `document` record

`record` takes an item of kind `document`: `{kind, key, observed_at?, document_type, reference,
digest, issued_by?, issued_on?}`. `reference` says where the bytes live and `digest` is theirs; the
pack never holds the bytes. `issued_by` is an identity and `issued_on` a date as the caller states
it. `record` refuses a document type the forms pack has not loaded (`unknown_document_type`). A
document record applies from its observed time, as every record does (section 9).

### A8.3 `document_missing`

The frontier reads the requiring lines of the document types its steps name. For each asked unit
without a done act whose step type names a document type, it reads that type's requiring lines,
from the revision of each of its forms loaded last, and lists the revisions it read in
`form_revisions`. A requiring line is met when a `document` record of the line's document type
applies. Each line not met gives one item for the operation, however many steps name the type:

`{kind: "document_missing", document_type, line: {form, revision, item, necessity}, steps,
supplier}`

- `steps` names every step whose unit led the frontier to the line.
- `supplier` is `{slot, identity}` for the slot whose `issuer_classes` holds the document type's
  issuer class, without `identity` while the slot is unbound. When no slot holds it, or the type
  has no issuer class, `supplier` is `{issuer_class}`, which may be null.
- `necessity` is the line's own, returned for the caller to sort. Every requiring line gives the
  item, as `input_missing` is given for every required input.
- `group_by="supplier"` groups the item under its supplier.

A document record does not make any step done, and an act does not meet a line.

Not asked is different from missing (#6892 section 4.5): a requiring line that the form's rules do
not activate, or whose subject sits on an optional slot that is unbound, is absent from the items
and counted where `value_missing`'s not-asked lines are counted, by the same evaluation. The
frontier does not evaluate a form line's activation yet, and it gives no `value_missing`: both are
owed by the pull request of item 11 that gives `value_missing`, which evaluates activation once for
both kinds and adds the arm for a requiring line. Until it lands, every requiring line of a revision
the frontier reads is taken as asked.

### A8.4 A missing document that a step of the operation issues

The issue gives both an issue step by the municipality and a requiring line for its certificate,
and row 9 lists two items, `act_blocked` and `document_missing`, with no `act_owed`. The issue is
silent on whether the issue step's `act_owed` is listed beside `document_missing`, and this
amendment chooses not to list it.

When the missing document's type is the document type of a step of the operation whose unit gives
`act_owed`, and that unit's identity is the supplier's, the frontier lists `document_missing` alone
and gives it `issued_by_step: {step, identity}`. The `act_owed` item is folded into it and not
listed a second time. Nothing else changes: the step's row in `steps` still reads `owed`, the unit
still counts wherever an owed unit counts, and the item is grouped under the same supplier the
`act_owed` would have been. A unit that gives `act_blocked` or `input_missing` is never folded.
Once a document record of the type applies, the line is met and the unit's `act_owed` is listed
again until its act.

On the ordinary path the municipality is never shown owing what it has supplied. An act is done
on a document instance (#6892 section 4.3), and `record` appends documents and acts in one
transaction (its section 4.4), so the issue act and the `document` record of the certificate it
issued normally arrive in one `record` call. Items of one call that give no `observed_at` take the
same observed time, so no as-of time reads one of the two without the other: before them the unit
gives `document_missing` with `issued_by_step`, and from them the step is done, the line is met and
the steps after it are released. The two arms below that record only one of the two are the
exceptions, not the normal path.

Submission is blocked by section 4's precondition `after`, unchanged: the submit step comes after
the issue step and gives `act_blocked` with `waits_on` naming the issue step and its supplier, the
municipality. The issue's "until the certificate exists" is read as that step being done. A
`document` record alone does not release it.

### A8.5 The fixture

Fixture B gains the step `submit-application`, by `applicant`, after `issue-zoning-certificate`.
`fill-application` and `submit-application` name the document type `building-permit-application`,
whose form carries one requiring line for `zoning-certificate`. `issue-zoning-certificate` names
`zoning-certificate`, whose issuer class is `municipality`. The `municipality` slot gives
`issuer_classes: ["municipality"]`.

### A8.6 Digests, admission and landing

`issuer_classes` and a step's `document_type` are left out of the bytes when absent, so a type or
step type published before this item keeps its digest. No verb is added. `record` gains the
`document` item. `define` gains `document_type` on steps and step types, and the refusals
`duplicate_issuer_class` and `unknown_document_type`; `record` gains `unknown_document_type`.
The new frontier item is `document_missing`, with `issued_by_step`. The forms pack gains one
output: `forms.neighbourhood` on a `document_type:<id>` node lists `requires`, one row per
requiring line of the revision loaded last of each form the type contains, `{form, revision, item,
document_type, necessity}`. That changes a published read, so it carries a CHANGELOG line and an
update to the verb's description. The working graph gains no node or edge.

It lands as one pull request in item 11, after this amendment. Arms:

- #6892 section 4.9 row 9 on fixture B, with the application filled and the drawings and the letter
  done: the items include `act_blocked` on `submit-application` waiting on
  `issue-zoning-certificate` with the municipality as supplier, and `document_missing` for
  `zoning-certificate` with the municipality as supplier and `issued_by_step` naming
  `issue-zoning-certificate`; no `act_owed` names `issue-zoning-certificate`, whose row in `steps`
  reads `owed`.
- The issue act and a `document` record of `zoning-certificate` in one `record` call:
  `document_missing` and the `act_blocked` on `submit-application` both go, `submit-application` is
  owed, and no as-of time lists an `act_owed` for `issue-zoning-certificate`.
- A `document` record of `zoning-certificate`: `document_missing` goes, and `act_owed` for the
  issue step is listed. The issue act then recorded: `submit-application` is owed.
- The issue act recorded with no document: the step is done, `document_missing` stays without
  `issued_by_step`, and `submit-application` is owed.
- A document of another type meets nothing; an `as_of` before the document's observed time gives
  `document_missing` again.
- The `municipality` slot unbound: the supplier names the slot without an identity, and the issue
  unit gives `slot_unbound` and is not folded. No slot holding the class: `supplier:
  {issuer_class: "municipality"}`.
- Two steps naming the application type give one item whose `steps` names both.
- `record` refuses `unknown_document_type` with nothing written; `define` refuses
  `duplicate_issuer_class` and an empty list; a type published before this item keeps its digest.
- `define` refuses a step type, and a step given inside a type, whose `document_type` the forms
  pack has not loaded (`unknown_document_type`), and writes nothing; a step type published before
  this item keeps its digest.

## Amendment 9 (2026-11-30): a missing document holds back its step, and six clarifications

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #7085, and states six points of Amendments 6 to 8 that were unsaid, ambiguous or, in one
case, not what the pack does.

#7085: on fixture B, the issue act recorded with no `document` record of `zoning-certificate` makes
the issue step done, and the frontier then owes `submit-application` while `document_missing` for
the certificate stays. The issue's fixture asks for `act_blocked` on submission "until the
certificate exists" (#6892 section 4.8), and A8.4 read that as the issue step being done. This
amendment reads it as the certificate's `document` record applying as well (A9.1 to A9.3), and
states which requiring lines give `document_missing` (A9.8).

Where this amendment changes a sentence of Amendments 6 to 8, it names the sentence, and that
sentence is read as this amendment gives it. It changes no sentence of sections 1 to 12.

### A9.1 A step whose act needs its documents

A step type, and a step given inside a type, that gives `document_type` (A8.1a) may also give
`documents_required: true`. It states that the step's act hands in the document together with the
documents its requiring lines name, as a submission hands in the application with its certificate.

It is declared on the step and not read from the document type, because two steps may name one
document type and need different things of it. In fixture B, `fill-application` and
`submit-application` both name `building-permit-application`, and the application is filled before
the certificate exists (A8.6, the row 9 arm). Holding back every step that names the type would hold
`fill-application` back for the certificate, and a type whose issue step comes after its filling
step would then wait on itself.

`define` refuses `documents_required` on a step without `document_type` (`invalid_document`), and
on a step that pins a step type, which takes it from the step type as it takes `document_type`
(`pinned_step_shape`). `false` is the default, and the field is left out of the bytes unless it is
`true`, so a step type published before this amendment keeps its digest.

### A9.2 Held back for a document

For an asked unit with no act, of a step that gives `documents_required`, each requiring line of the
step's document type that gives `document_missing` (A8.3, with the lines A9.8 states) holds the
unit back. The unit gives `act_blocked` in place of `act_owed`, and the item gains
`documents_unmet`, with one entry per such line: `{document_type, line, supplier}`, where `line`
and `supplier` are as that line's `document_missing` gives them.

- A line that gives no `document_missing` holds nothing back: an `optional` line, and a `one_of`
  line whose group is met (A9.8).
- The `document_missing` item for each line is still given, and its `steps` names the held-back
  step. `documents_unmet` adds to it and replaces nothing, as `required_by` adds to a requirement's
  items (A6.4).
- When the step's predecessors are not all done, the item also carries `waits_on`, as today. A unit
  that is both waiting and held back for a document gives one `act_blocked` carrying both.
- A unit that a firing `skip` rule leaves not asked, or that activation does not ask, is never held
  back for a document (A6.2). A unit held by a `hold` rule or held back by a `require` rule carries
  `documents_unmet` beside `held_by` or `required_by` when a line also holds it back.
- A6.3's sentence on the status word is read with this case added: a step reads `blocked` when
  every asked unit without an act is held, held back by a requirement, held back for a document or
  waiting on a predecessor.
- `group_by="supplier"` puts the item under the supplier of each entry of `documents_unmet`, beside
  any `waits_on` suppliers.

As for a hold (A6.3), this is not a refusal. `record` keeps an act on a unit held back for a
document, and the act counts: the unit is done. This amendment gives `conform` no departure for it.

### A9.3 What changes in Amendment 8

The last paragraph of A8.4 is replaced by this one. Submission is blocked by section 4's
precondition `after` and by A9.2. While the issue step is not done, the submit step gives
`act_blocked` with `waits_on` naming the issue step and its supplier, the municipality. While no
`document` record of `zoning-certificate` applies, it gives `act_blocked` with `documents_unmet`
naming the certificate's requiring line and the municipality. The issue's "until the certificate
exists" is read as both: the issue step done, and a record of the certificate applying. On the
ordinary path both arrive in one `record` call (A8.4), which releases the submit step.

A8.5 gains one sentence: `submit-application` gives `documents_required: true`, and
`fill-application` does not.

In A8.6, the arm "The issue act recorded with no document: the step is done, `document_missing`
stays without `issued_by_step`, and `submit-application` is owed" is replaced by row 17 (A9.9). In
the row 9 arm, the `act_blocked` on `submit-application` also carries `documents_unmet` naming the
certificate's line; nothing else in that arm changes, and the other arms of A8.6 are unchanged.

### A9.4 The two uses of `unknown_requirement`

A5.3 gives `unknown_requirement` for a gap code whose `requirement` the operation type does not
give. A6.6's "`unknown_requirement` gains a second use" is the same code given for a `require` rule
whose `requirement` the type does not give (A6.1's first refusal). Both uses refuse the whole
`define`, and nothing is written.

### A9.5 `missing_requirement`

A6.1's second refusal puts two mistakes under one code. They are split. A `require` rule without
`requirement` is refused `missing_requirement`, as a `hold` rule without an owner is refused
`missing_owner`. A `requirement` on a rule of any other action keeps `misplaced_requirement`. A6.6's
list of new refusal codes reads `missing_owner`, `missing_requirement` and `misplaced_requirement`,
and its arm "one arm per new refusal code" covers all three. None of the three is built yet (5d),
so no published reply changes.

### A9.6 Grouping an item held back by a `require` rule

A6.3 gives the group of a held item, and A6.4 gives none for an item held back by a `require` rule.
`group_by="supplier"` puts such an item under `{owner: <owner>}` when the firing rule gives an
owner, as A6.3 does for a hold. When the rule gives none, it puts the item under the supplier that
each entry of `required_by.items` carries (A3.2), so a unit held back for a missing lien fact sits
under the slot that supplies the fact. Either way, the item also sits under any `waits_on`
suppliers. `group_by="by"` and `group_by="via"` are unchanged.

### A9.7 `operation.check` calls that name neither form or both

A7.2 says that until item 6 a call that gives `type` is refused, and that "a call that gives both is
refused the same way after it". In full: until item 6 lands, `operation` is required and `type` is
not a parameter, so a call that gives neither, a call that gives `type` alone and a call that gives
both are each refused `invalid_params`. From item 6 on, a call gives exactly one of `operation` and
`type`, and a call that gives neither or both is refused `invalid_params`.

### A9.8 Which requiring lines give `document_missing`

A8.3 says that every requiring line gives the item. The pack reads a line's necessity as
`forms.check` reads it, and this section states what it does. A line whose necessity is `required`,
`at_least_one_row` or `one_of` owes a document, and an `optional` line owes none and gives no item.
A `one_of` line is met when a `document` record applies of its own type, or of the type of another
`one_of` line of the same group on the same form revision, so a group owes one document. While none
applies, each line of the group gives an item, and the item's `line` also carries `group`.

### A9.9 Acceptance row, digests, admission and landing

17. On fixture B, with `submit-application` giving `documents_required: true`, the application
    filled and the drawings and the letter done, the issue act is recorded with no document. The
    issue step is done, `document_missing` for `zoning-certificate` stays without `issued_by_step`,
    and `submit-application` gives `act_blocked` with `documents_unmet` naming the certificate's
    line and the municipality as supplier, and no `waits_on`. After a `document` record of
    `zoning-certificate`, `submit-application` is owed.

No verb is added. A step type and an in-type step gain `documents_required`, and a frontier item
gains `documents_unmet`. `invalid_document` gains a use in `define`, and 5d's new codes gain
`missing_requirement`. The working graph gains no node or edge. The frontier's reply changes for a
type that gives `documents_required`, so the pull request carries a CHANGELOG line.

A9.1 to A9.3 and A9.7's arm land as one pull request after this amendment, changing the item 11
code of Amendment 8. Arms:

- Row 17.
- The row 9 arm of A8.6, with `documents_unmet` on the `act_blocked` of `submit-application`.
- `fill-application`, which does not give `documents_required`, with no act while the certificate
  is missing: `act_owed`.
- An `optional` requiring line with no document: no `document_missing`, and the unit is not held
  back.
- A `one_of` group of two lines with no document: two entries in `documents_unmet`. A document for
  either line releases the unit.
- Two required lines not met, with different suppliers: two entries in `documents_unmet`, and with
  `group_by="supplier"` the item sits under both suppliers.
- An act recorded on a unit held back for a document is kept, and the step is done.
- `define` refuses `documents_required` on a step without `document_type` (`invalid_document`) and
  writes nothing; a step type published before this amendment keeps its digest.
- `operation.check` given neither `operation` nor `type`: `invalid_params`.

A9.4 to A9.6 are built by 5d. Its arms gain `missing_requirement` for a `require` rule without
`requirement`, `misplaced_requirement` for a `requirement` on a `hold` rule, and the supplier
grouping of an item held back by a `require` rule, once with an owner and once without.

## Amendment 10 (2026-11-30): item 12, bundles, `export`, shipped fixtures and the records document

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves build item 12: #6894 rows 13 and 14 and #6892 section 4.9 row 15. It amends section 13, the
reading of #6894 row 13 under Acceptance, and the build order. Amendments 6 to 9 come before it and
land before it.

Section 13 was written before `define` existed. As built by items 1 to 5, `define` takes one
`document` object, and a published row's `source_bytes` holds the definition's source as compact JSON
with sorted keys, after field names are written in their canonical spelling (A2.5). A caller's file
bytes never reach the pack, so "a published row keeps each file's source bytes" does not hold today.
This amendment makes it hold. It says what a bundle is, where a file's text is kept, what `export`
returns, what a shipped fixture is, and how the records document carries what later items add.

### A10.1 A bundle

`operation.define` takes `document`, as now, or `bundle`, and refuses a call that gives both or
neither. A bundle is a list of 1 to 1000 files, each `{path, text}`, where `text` is the file's whole
content. Each file holds one definition as a JSON object, and its path says which kind:

- `step_types/<id>/<version>.json`: a step type published on its own.
- `operation_types/<id>/<version>.json`: an operation type, with the step types given inside it.
- `source_order/<version>.json`: one version of the namespace's source order.
- `slot_decisions/<decision_id>.json`: one slot decision, kept beside the type it names (A10.2).

The fixture part `forms.json` of A10.6 sits beside `bundle/`, not inside it. Its
documents go to `forms.load` before `operation.define`; they are not operation definitions. These
four bundle path kinds remain the complete set. `forms.json` is not an additional bundle path and
is not part of `operation.export` or the bundle's atomic publication.

`<id>` is the definition's id with every byte outside `A-Z`, `a-z`, `0-9`, `.`, `_` and `-` written as
`%XX` in upper-case hexadecimal, and `<version>` is the version in decimal with no leading zero. A
path of any other form, a path given twice, and a file whose `id`, `version` or `decision_id`
differs from its path are refused with `bundle_path` naming the path. A text that is not one JSON
object is refused with `invalid_document` naming the path. A text over 4 MiB is refused with
`bundle_too_large` naming the path, so that every kept text can be exported on its own (A10.4). Each
refusal writes nothing.

The bundle publishes as one document, in one unit, as `define` publishes a document today: its step
types in byte order of path, then its operation types in byte order of path, then its source-order
versions in increasing version, then its slot decisions in order of `decided_at` and then id. A
type may therefore pin a step type the same bundle gives, wherever its file sorts. A document gives
at most one source order today; a bundle may give several versions, and each is checked as one is
now.

### A10.2 Kept file text

The files are the source of truth and the store is an index of them (#6894 section 3.2), so a
file's text is kept as given, beside the definition and outside its digest. It is kept in a table of
its own, `operation_definition_files`, one row per write: namespace, path, text, and the time
`define` wrote it. Rows are only added; the table refuses an update and a delete by trigger, as every
operation table does. A published definition's row in `operation_definitions` is not written again,
so its `no_update` trigger stands.

When `define` publishes a definition from a bundle file, it adds that file's text. When a bundle
gives a definition already published with the same digest, which `define` reports as
`already_published` as it does for a document today, `define` adds the file's text if it differs
from the newest text kept for that path or if none is kept. The newest text kept for a path is the
one `export` writes. So a file that is reindented and committed again in the repository replaces
what `export` writes, and the definition, its digest and every operation pinned to it are unchanged.
A file that gives a published id and version with another definition is refused with
`version_conflict`, as a document is today, and adds nothing. A `document` define adds no text and
leaves any kept text as it is.

Slot decisions are type-side rows: `decide` writes one in the namespace that publishes the type, and
`frontier` reads it there. A bundle therefore carries them, and the records document does not
(A10.5). A decision file holds every column of its row but the namespace. `define` checks it as
`decide` checks a decision, against the type it names in the same bundle or in the store, and
writes it with the `decision_id`, `decided_by`, `decided_at` and `supersedes` the file gives;
nothing is stamped again. A decision already present with the same row is reported
`already_published` and adds only its text, as a definition does. One present with a different row
is refused with `decision_conflict`, naming it, and the bundle writes nothing. Kept text is keyed by
path, so a decision file's text is kept as a definition file's is.

A decision defined from a bundle is attributed to the actor that defines it. The call leaves the
audit event every dispatch leaves (`khive_gate::AuditEvent`, whose `actor` is the defining actor),
and that event is the record of who wrote the row. `decided_by` is the file's and is not stamped
again.

### A10.3 Canonical text

The canonical text of a definition is its stored source written with object keys sorted at every
depth, every object member and array item on its own line, two-space indentation, `": "` between a
key and its value, `{}` and `[]` for an empty object and array, LF line ends and one final newline.

`define` with a bundle reports `canonical: true` for a file whose text equals the canonical text of
the definition it stored, and `canonical: false` with the path for any other. This is information
only. A file is not canonical when its layout differs, and also when `define` changed what it
stores: a field written in other than its canonical spelling is stored in that spelling (A2.5),
while the file's text is kept as given.

### A10.4 `operation.export`

`operation.export(ids?)`, assertive. Returns `files` (each `{path, text}`, in byte order of path) and
`count`. Without `ids` it writes every version of every definition published in the caller's
namespace, and every slot decision kept there. With `ids` it writes every version of each named
definition and every decision naming a named type; an id that names no definition is refused with
`not_found`. Each path is formed as A10.1 forms it. Each text is the newest text kept for that path,
or, when none is kept because the definition was published from a `document` or the decision was
written by `decide`, the canonical text of its stored source or of its row.

A step type whose id holds `/` was given inside an operation type (it is `<type>/<step>`) and is not
written as a file of its own: it is inside its type's file. An id published on its own cannot hold
`/` (`check_name`), so this rule takes nothing else.

So for any bundle, `define` then `export` returns the same paths and the same bytes. That is #6894
row 13, and it replaces the reading under Acceptance that limited row 13 to a bundle in canonical
form.

A file is never cut. When the files' text would total more than 4 MiB the call is refused with
`export_too_large`, naming the total and the number of definitions, and the caller names fewer
`ids`. With `ids`, a type that pins a step type published on its own is exported without that step
type, and a bundle built from that export defines only where the step type is already published.

### A10.5 The records document

This replaces section 13's last paragraph.

`operation.export_records(ids?, type?)`, assertive. `ids` names operations; `type` names an
operation type id, every version; with neither, every operation in the caller's namespace. `ids`
and `type` given together are refused as invalid parameters. An operation id that names nothing is
refused with `not_found`. It returns one document:

- `format`: `khive.operation.records.v1`.
- `operations`: one entry per operation, ordered by open time and then id, with `operation_id`,
  `definition` (`namespace`, `id`, `version` and `digest` of the pinned type, or null for an untyped
  operation), `parent_operation_id`, `opened_by`, `opened_at_us`, `recorded_at_us` (when the store
  wrote the operation, null for one written before that column existed), and its `records` by
  sequence. A record carries `sequence`, `kind`, `caller_key`, `payload`, `payload_digest`,
  `observed_at_us`, `recorded_at_us`, `supersedes_sequence` and `recorded_by` (A11.2). `payload` is
  the stored payload, written with the field names `record` takes for an item of that kind, so a
  record becomes an item again by adding its `kind` and its `caller_key` as `key`, and its observed
  time as `observed_at` only when the item stated one (below; A10.6). An act given by act type is
  stored with `placed`, its act type and who did it, and the `steps` it was placed on; as an item,
  the keys of `placed` go to the top and `steps` is left out. A value given by reference is stored
  as its reference and digest only, so that is what is exported. No verb writes
  `supersedes_sequence` today; it is carried so that a later item that writes it needs no change to
  the format.

Slot decisions are not in the document. They are kept beside the type and travel in the bundle
(A10.2).

The call is refused with `export_too_large`, naming the counts, when the document would hold more
than 10,000 operations, more than 10,000 records or more than 4 MiB of payload, and the caller
narrows `ids` or `type`. The totals stop at the first operation that takes them over a bound.

`operation.import_records(document)`, commissive. Writes the document into the caller's namespace
in one unit, returns the ids of the operations it wrote, and writes nothing when it refuses:

- an unknown `format`, or a key the format does not have (`invalid_document`), so a build that
  predates a key refuses a document carrying it instead of dropping its rows;
- an operation already present (`operation_present`, naming it), which is section 13's rule;
- a pinned type the store does not publish (`definition_missing`), or publishes under another
  digest (`definition_mismatch`);
- a parent that is neither earlier in the document nor an operation of the namespace the call writes
  (`unknown_parent`);
- a document of more than 10,000 operations, more than 10,000 records or more than 4 MiB of
  payload (`import_too_large`, naming the counts; operations and records are counted before any
  record is read, and payload as records are read, before the digest of each), or an operation
  given twice in it (`invalid_document`);
- a record whose `payload_digest` is neither digest `record` could have computed for it (below),
  a payload that is not an item of its `kind`, a `caller_key` given twice in one operation,
  sequences that are not 1, 2, 3 and so on, or a `supersedes_sequence` not lower than its own
  (`record_integrity`, naming the operation and sequence).

`record` digests an item over its payload and its stated observed time, or over its payload and
null when the item stated none, and the row keeps the stated time or, with none, the time of the
call. The document carries no flag for which. `record_integrity` therefore accepts either
envelope: the payload with the record's `observed_at_us`, or the payload with null. The envelope
that matches is the flag: a record becomes an item again with `observed_at` only when its digest
is the stated-time envelope. A record whose digest is the null envelope was stored with the time
of the call as both times, so its `observed_at_us` must equal its `recorded_at_us`, and one that
differs is refused with `record_integrity`. A payload carrying `placed` is an act given by act
type, and its digest is over the payload with `steps` removed, the item as submitted, because
placement adds the steps after the digest is taken; an act given by `step` is digested as stored.
The digest therefore does not cover the `steps` of an act given by act type, and a changed `steps`
there imports.

Import does not run `record`'s checks against the pinned type again. A record was admitted when it
was written, and the forms pack those checks read may have changed since. Times are written as
exported and nothing is stamped again, so a read as of any time gives the same answer before and
after.

A type-only token (#6892 section 4.7 point 1 and section 4.9 row 13) reaches no instance row
through either verb. The pack enforces the part it can see, as it does for `open` and `record`
(Acceptance, the reading of section 4.7 point 1). `import_records` is refused with
`instance_in_type_namespace`, writing nothing, when an operation in the document pins a definition
published in the caller's write namespace, or pins none while that namespace publishes any
definition. `export_records` is refused with
`instance_in_type_namespace` when `type` names a type published in the caller's write namespace, and
when neither `ids` nor `type` is given and the caller's write namespace publishes any definition; a
namespace that publishes types exports them with `export` and names its operations, if it holds any,
by `ids` or `type`. An operation named in `ids` that the caller's token does not read is refused with
`not_found` and named by nothing but the id given, as `frontier` refuses it (section 10).

An import is attributed to the actor that makes it. The call leaves the audit event every dispatch
leaves (`khive_gate::AuditEvent`, whose `actor` is the importing actor), and that event is the record
of who imported. `opened_by` and every time in the written rows are the document's and are not
stamped again.

Open question, not decided here: import checks each digest against its own record, not that the
document's `opened_by`, `recorded_by` and times are authentic, so a document whose digests were
computed again over changed actors or times imports, and its rows read as written by those actors
at those times.

Importing a document into a store that publishes the same definitions and decisions (a bundle that
`export` wrote, then `define`) and holds none of its operations, then exporting the same
operations, gives an equal document, and every operation's frontier as of any time is equal in both
stores. That is #6892 section 4.9 row 15.

### A10.6 Shipped fixtures

This serves #6894 row 14, "the shipped fixtures pass against the pack", and replaces section 13's
second paragraph.

A shipped fixture is a directory `crates/khive-pack-operation/fixtures/<name>/` holding four things:

- `forms.json`: an ordered JSON array of the ordinary Forms document objects that this fixture
  needs. Each entry is the `document` argument of one existing `forms.load` call. A fixture that
  needs no Forms data carries `[]`. Every fixture owns this file; there is no shared Forms file,
  implicit preload from another fixture, or preexisting-store dependency;
- `bundle/`: the fixture's definitions, one file each, at the paths A10.1 names;
- `records.json`: one records document (A10.5) holding the fixture's operations;
- `cases.json`: a list of cases, each an operation id from `records.json`, an as-of time, and the
  frontier expected as of that time, read on observed time, which is `frontier`'s default basis.

A caller runs a fixture against a stand-in of its own through the calls #6894 section 3.2 names,
after one Forms preload phase on that fresh store. In file order, call
`forms.load(document=entry)` once for each entry of that fixture's `forms.json`, before any
`define`. A refused preload fails the fixture; the runner does not continue to `define`. This is
one existing call per Forms document, not a new batch form of `forms.load`. The change that ships
the fixtures adds this order, the fixture-local ownership of `forms.json` and the need for Forms
support to the crate README.

Load is then `define` with the bundle. Record is `open` for each operation of `records.json`, in
document order, with its type, version and parent, using that operation's `opened_by` as the
calling actor, then `record` with that operation's records in sequence order, each as an item
(A10.5) carrying its observed time. The caller keeps `openmap`, from the document's operation ids
to the ids `open` returns, and maps a non-null parent through it when opening a child. Frontier is
`frontier` for each case, as of its time. A case gives the same frontier this way as after
`import_records`, under the comparison below: on the observed basis `frontier` reads each
record's observed time, which the item carries, and no recorded time.
`record` stamps `recorded_at` at the call, so a case read on the recorded basis could not be
reproduced this way, and no shipped case is read on it.

For comparison on the open/record path, map the actual frontier's top-level `operation_id` and
non-null `parent` back through the inverse of `openmap`, so they name the document's operations;
an unmapped id fails the case. On the import path these ids already name the document's
operations. Frontier items name no operation, so these two header ids are the only ones mapped.
On both paths, remove only the top-level `opened_at` and `recorded_at` from both the actual and
expected frontier: `open` stamps those times on the open/record path, and one comparison serves
both paths. Compare every other member and value of the response, including `namespace`, the
whole `type`, `opened_by`, `as_of`, `basis`, `records_applied`, `source_order`, `form_revisions`
and the frontier items. Do not remove the whole header, recursively strip timestamps or ignore
unknown members. This normalization applies only to case-frontier comparison, not to the exact
records-document round trip.

The fourth call, replay against expected cases, is withdrawn by Amendment 1 (A1.7), and #6894 row 12
is not built. `cases.json` is read by `frontier` alone. `replay` over histories is build item 8 and
waits on the token change of section 10; 12c does not depend on it. A stand-in therefore implements
`forms.load`, `define`, `open`, `record` and `frontier`. One that also implements `import_records`
and `export_records` can run the shorter path: the same fixture-local Forms preload on a separate
fresh store, `define`, `import_records`, `frontier` for each case, and `export_records` of the same
operations, which returns a document equal to `records.json`.

The pack ships five: the #6893
section 4 fixture, the three domains of #6892 section 4.8, and the permit example of #6894. A case
that checks a refusal, or a verb other than `frontier`, stays in the pack's own tests under
`tests/fixtures/` and is not shipped.

The directory sits in the crate, and the crate's published package carries every file under its
directory (it names no `include` or `exclude`), so the fixtures ship in the published crate and in
the source tree of every release tag. A test in the pack runs every directory under `fixtures/`
both ways, each on a fresh store after loading only that fixture's `forms.json`: through `define`,
`open`, `record` and `frontier`, and through `define`, `import_records`, `frontier` and
`export_records`. It fails on any Forms preload refusal, on any case whose frontier differs under
the stated comparison on either path, on a record that `record` refuses, on a records document
that does not come back equal, on a directory missing one of its four parts, and when `fixtures/`
holds fewer than the five fixtures named here. Because every record also passes through `record`, a
`records.json` cannot hold a record `record` would refuse, which `import_records` alone does not
check (A10.5).

### A10.7 What later items add

Item 12 lands before items 6 to 11. A record kind a later item adds is a row of `operation_records`,
so the document carries it with no change. A later item that adds a table the frontier reads
(sources in item 6, approvals in item 7, and so on) adds that table to the document under a key of
its own, in its own pull request, and its acceptance includes A10.5's round trip with a row of that
table. The format keeps its name while keys are only added; import refuses a key it does not know.

### A10.8 Admission, digests and landing

`operation.export` and `operation.export_records` are reads and join
`VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS` and ADR-103 Amendment 3's list.
`operation.import_records` writes and joins neither. `define` gains `bundle`, and the new table
`operation_definition_files` is outside every digest, so no digest moves. The published verb totals
count the default packs, and the operation pack is not one, so they do not move.

It lands as three pull requests, after item 5 and after the text of Amendments 6 to 9, and the build
order moves item 12 ahead of items 6 to 11:

- 12a: A10.1 to A10.4. Arms:
  - #6894 row 13. The permit example's definitions as a bundle that is not canonical, with one file
    reindented and one field written in another case: `define` reports those two files
    `canonical: false`, and `export` returns the same paths and the same bytes.
  - The same bundle again with the reindented file in canonical layout: `already_published`, and
    `export` now writes the new bytes for that path and the old bytes for every other. A
    `document` define of the same definitions changes nothing `export` writes. A definition
    published from a `document` exports its canonical text.
  - A file giving a published id and version with another definition is refused with
    `version_conflict`, adds no text, and `export` is unchanged.
  - An update and a delete on `operation_definition_files` are refused by its triggers.
  - A type that pins a step type the bundle gives in a file that sorts after it publishes.
  - Two source-order versions in one bundle publish both.
  - A bundle with a slot decision file publishes the decision beside its type with the
    `decided_by` and `decided_at` the file gives; `frontier` of an operation pinned to that type
    reads it; `export` writes the file back with the same bytes. The same file again is
    `already_published`; a file with the same `decision_id` and another row is refused with
    `decision_conflict` and the bundle writes nothing.
  - A bundle defined by an actor other than its decision file's `decided_by` leaves one audit event
    for `operation.define` naming the defining actor, and the row keeps the file's `decided_by`.
  - A type with two steps given inside it exports one file. An id holding a space and a `%`
    exports under its escaped path, and that path defines again.
  - Refused: a path of another form, a path given twice, a file whose `id` differs from its path
    (`bundle_path`); a file over 4 MiB (`bundle_too_large`); `document` and `bundle` together; an
    unknown id in `ids` (`not_found`); an export over the bound (`export_too_large`), with a control
    that raises the bound and passes.
- 12b: A10.5 and A10.7. Arms:
  - #6892 section 4.9 row 15. The #6893 fixture's operations, with a `document` record and a slot
    decision on their type, exported with `export` and `export_records`; a second store defines
    the exported bundle, imports the document, and exports again: equal documents, and equal
    frontiers as of three times.
  - Every record of that document, turned into an item as A10.5 says, is admitted by `record` in a
    third store holding only the bundle, and gives the same frontiers on the observed basis.
  - A second import of the same document is refused with `operation_present` and writes nothing.
  - Refused, each writing nothing: `definition_missing`, `definition_mismatch`, `unknown_parent`, a
    changed payload under its old digest and a sequence gap (`record_integrity`), and an unknown
    key, including a `decisions` key. A control that skips the digest check must let the changed
    payload import and fail its arm.
  - A token for the type namespace alone: `export_records` with neither argument and with `type`
    is refused with `instance_in_type_namespace`; with an operation's id it is refused with
    `not_found` and the refusal names nothing of the operation; `import_records` of a document
    pinning that namespace's type is refused with `instance_in_type_namespace` and writes nothing.
    The control: the office's token exports the same operations, and a second office namespace
    imports them.
  - An import by an actor other than the document's `opened_by` leaves one audit event for
    `operation.import_records` naming the importing actor, and the imported operation keeps the
    document's `opened_by`.
- 12c: A10.6. Arms:
  - #6894 row 14. Every shipped fixture passes both ways on separate fresh stores after its own
    `forms.json` preload: through `define`, `open`, `record` and `frontier`, and through `define`,
    `import_records`, `frontier` and `export_records`. No shared file or prior fixture supplies
    Forms vocabulary. A fixture whose definitions name Forms document types or fields reaches
    `define` with them already loaded, rather than refusing `unknown_field` and then
    reaching `open` with no published type.
  - A control on a copy of one fixture whose `records.json` holds a record `record` refuses fails
    on the record path while the import path passes it.
  - A control on a copy of one fixture with one expected frontier changed fails its case, and a
    copy missing any of `forms.json`, `bundle/`, `records.json` or `cases.json` fails as incomplete.
  - The open/record path opens as the document's actor and uses `openmap` for `operation_id` and
    parent comparison. A control changing expected `namespace`, `type`, `opened_by` or `as_of`
    fails its case. On both paths only the top-level `opened_at` and `recorded_at` are excluded;
    the records-document round trip still compares every field.

12b landed first, with step 2 of A15.12, ahead of 12a and 12c, and `export_records` joined both
lists then. With no bundle yet, its round trip defines the same type with `document` in the second
store in place of the exported bundle, and its operations are a permit type's rather than the #6893
fixture's; the slot decision arm and `export` wait for 12a. The round trip's records hold the five
shapes the digest treats differently: a record with a stated time, one without, an act given by act
type, an act given by `step`, and a record carrying `change`.

`import_records` is declared under ADR-007. Called with a namespace named, it writes that namespace
alone and reads the caller's default read set beside it, where it finds the types its operations
pin; it dispatches no verb and copies no field it reads into the namespace it writes. The control of
the type-namespace arm imports into the office namespace of a second store, and the import into a
second office namespace is the declared call's arms (iii) and (vii).

## Amendment 11 (2026-11-30): who recorded a record, and a document met through its issuer

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #7086 and #7087. It amends section 9 (what a record keeps), A6.3 (what reports an act on a
held unit), A8.3 (when a `document` record meets a requiring line) and A10.5 (the records
document). Amendments 6 to 10 come before it.

Section 9 lists what `operation_records` keeps, and the actor whose token wrote a row is not among
it. An operation keeps `opened_by` and a slot decision keeps `decided_by`, each the id of the
calling actor, but a record names nobody. So an act on a held unit (A6.3), the records that stop a
rule firing, and a `document` record name no one who stated them. A8.3 meets a requiring line with
any applying `document` record of its type, and `issued_by` is the caller's statement (A8.2), so a
writer of the namespace meets the municipality's line with a record that names itself, or names no
issuer.

### A11.1 `recorded_by`

Every row written to `operation_records`, by `open`, `bind` or `record`, keeps `recorded_by`: the
id of the actor whose token made the call, as `open` keeps `opened_by`. No item gives it.

It is kept in a table of its own, `operation_record_actors`: namespace, operation id, sequence and
`recorded_by`, one row per record, keyed by operation id and sequence and referencing the record.
The pack applies each table's statement with `CREATE ... IF NOT EXISTS` at every start and never
versions it, so a column added to `operation_records` would never reach a store that already holds
that table; A2.6 kept the source order beside the definitions for the same reason. The row is
written in the unit that writes the record. The table refuses an update, a delete and a second row
for one record by trigger, as every operation table does. A record written before this amendment
has no row, and every read gives its `recorded_by` as null.

`recorded_by` is outside the payload and its digest. Recording the same caller key with the same
item again, by any actor, writes nothing and keeps the first actor, so section 9's replay is
unchanged. The second call leaves the audit event every dispatch leaves (`khive_gate::AuditEvent`,
whose `actor` is the caller).

Who may record is unchanged: any actor whose token writes the operation's namespace, a held unit
included (A6.3). `recorded_by` makes such an act attributable; it does not refuse it. Whether an
act on a held unit should need the authority of the rule's owner is not decided here.

### A11.2 Where `recorded_by` is read

- `record` and `bind`: each entry of `recorded` in the reply of `record`, and the reply of `bind`,
  gains `recorded_by`. A new row gives the caller's actor. A replay gives the actor of the first
  write, or null when that row has none, so a caller replaying a key another actor wrote first
  sees who did.
- `operation.check`: `fact_before_step` gives `recorded_by` in `fact`, and in `act` when `act` is
  not null.
- `frontier`: the `unattested` entries of A11.3. No other item changes; the `records` lists that
  name evidence stay lists of sequences.
- The records document (A10.5): each record gains `recorded_by`, null for a row with none.
  `import_records` writes it as the document gives it and stamps nothing, as it writes
  `opened_by`; the importing actor is named by the call's audit event. The format keeps its name,
  since keys are only added (A10.7). Whichever of 12b and this amendment's first pull request lands
  second adds the key.
- `conform` (section 12), when built, names `recorded_by` on `done_while_held`. Until then, an act
  on a held unit is attributed through the reads above.

### A11.3 A document is met through its issuer

This replaces A8.3's sentence "A requiring line is met when a `document` record of the line's
document type applies."

When a slot of the type holds the issuer class of the line's document type (A8.1), a requiring line
is met by an applying `document` record of that type whose `issued_by` is an identity bound to that
slot as of the read, the same identity by section 9's rule (same kind and key). When the document
type has no issuer class, or no slot holds it, any applying record of the type meets the line, as
before.

- While the slot is unbound, no record meets the line, and `document_missing` names the slot
  without an identity, as A8.3 gives it. A record already held meets the line from the first read
  at which the slot is bound to the identity it names; nothing is recorded again.
- A repeating slot: any identity bound to it.
- A line of a `one_of` group is met through its group (A9.8) only by another line of the group
  that is met under this section.
- An applying record of the type that does not meet a line is listed on that line's
  `document_missing` item as `unattested`, one `{sequence, issued_by, recorded_by}` per record in
  sequence order, with `issued_by` null when the record gives none. The item and its kind are
  otherwise unchanged, so a unit held back for the line (A9.2) stays held back, and A8.4's fold is
  unchanged.

An unbound slot meets nothing because there is no identity to compare it with. Meeting the line
with any record until the slot is bound would let an early record naming anyone meet it for as long
as the slot stays unbound, and `document_missing` already names the slot to bind. `unattested` is a
field and not an item of its own because the line is still missing: a second item for one line
would be grouped and counted twice, by `group_by` and by A9.2.

What this does not do. `issued_by` is still the caller's statement. A writer of the namespace can
record a document that names the bound municipality, and the pack cannot tell it from the
municipality's own record, because the actor of a token and the identity bound to a slot are not
linked anywhere in the pack. `recorded_by` names who stated it. Checking a document's digest
against the issuer's own copy is left to the caller.

### A11.4 Digests, admission and landing

No definition's bytes change, so no digest moves, and the new table is outside every digest. No
verb is added, so no admission list changes. The replies of `record` and `bind` gain
`recorded_by`, `check`'s finding gains it, and `document_missing` gains `unattested`. Each changes
a published read, so each carries a CHANGELOG line and an update to the verb's description.

It lands as two pull requests, after this amendment and after the code of Amendment 9:

- 11a: A11.1 and A11.2. Arms:
  - A `record` call by actor X writes one actor row per new record naming X, and the reply names X
    for each.
  - Actor Y records X's key with the same item: one record row and one actor row, Y's reply names
    X, and Y's call leaves one audit event naming Y.
  - A record row with no actor row, as a store from before this amendment holds: a replay of it and
    `check` give `recorded_by` null.
  - An update and a delete on `operation_record_actors`, and a second row for one record, are
    refused by its triggers.
  - `fact_before_step` with the fact recorded by X and the act by Y names X in `fact` and Y in
    `act`.
  - An act on a held unit recorded by Y counts, as A6.3 says, and the reply names Y.
- 11b: A11.3. Arms, on fixture B with the municipality bound:
  - A `zoning-certificate` record naming the applicant as `issued_by`: `document_missing` stays,
    with one `unattested` entry naming the applicant, and `submit-application` stays
    `act_blocked` with `documents_unmet`. A record naming the municipality: both go.
  - A record with no `issued_by`: one `unattested` entry with `issued_by` null.
  - The municipality slot unbound: a record naming the municipality's identity does not meet the
    line; binding the slot to that identity then meets it with no further record.
  - A repeating issuer slot bound to two identities: a record naming the second meets the line.
  - A document type with no issuer class, and a class no slot holds: any applying record meets the
    line.
  - A `one_of` group whose other line has only an `unattested` record is not met through it.
  - Arms of earlier amendments that record a document of an issuer type give `issued_by` naming
    the bound issuer.
  - A control that compares no identity turns the first arm red.

## Amendment 12 (2026-11-30): item 11, `value_missing` and the lines a form does not ask

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #6892 section 4.5, which lists the item

> | `value_missing` | A required, activated line has no fact for its (identity, field) | whoever
> `known_to` or `filled_by` binds to |

and gives, among the three properties of the frontier:

> **Not asked is different from done.** A line whose subject is not activated, or whose slot is
> optional and unbound, is absent from the frontier and reported in a separate count.

It also serves #6892 section 4.9 rows 2, 4 and 8, and the second half of row 5:

> | 2 | open A with only the owner bound | `slot_unbound` for the required slots; no
> `value_missing` yet for their lines |
> | 4 | A, every value recorded, no signature act | frontier holds exactly the `act_owed` items,
> grouped under the owner |
> | 5 | A, two facts for the owner's legal name from two documents, differing | one
> `value_conflict` citing both; `value_missing` absent |
> | 8 | B, applicant is the owner | the letter of authority is not asked and not in the frontier |

A8.3 names `value_missing` and defines it nowhere, owes it to "the pull request of item 11 that
gives `value_missing`", and until then takes every requiring line as asked. A8.3 also cites the
property above as "not asked is different from missing"; the issue's words are "different from
done". This amendment reads both: a line that is not asked is neither met nor missing.

It evaluates a form line's activation once, for asking and requiring lines alike (A12.1, A12.2),
defines the item (A12.3), says which lines are left out of the items and where they are counted
(A12.4), and states what A8.4, A9.2, A9.8 and A11.3 do for a requiring line that is not asked
(A12.5). It replaces the last paragraph of A8.3 (A12.6). Amendments 1 to 11 come before it, and
no other sentence of them changes.

### A12.1 One evaluation, in the forms pack

The operation pack does not evaluate a form's rules itself. For each form revision that A8.3 reads
(the revision loaded last of each form of a document type that an asked unit without a done act
names), the frontier calls `forms.check` once, with that revision alone and the answers of A12.2,
and reads two parts of the reply:

- the `missing` findings, each of which gives one `value_missing` (A12.3);
- `requiring`, which this amendment adds to the reply of `forms.check`: one entry per requiring
  line of the checked forms, `{form, revision, line, item, document_type, necessity, about?,
  group?, asked}`. `asked` is decided by the rule gates and the walk (the item, each section
  holding it, its subject) that decide whether an asking line is asked. `line` is the item's id
  and `about` its subject: two requiring lines of one revision may share a label and a document type and differ
  by subject, so the frontier keys each requiring line on `line` and reads its subject from
  `about`, never by matching the label. The `requires` rows of a `document_type:<id>` node (A8.6)
  carry the same `line` and `about?`.

So one function decides both kinds of line, and `forms.check` called alone with the same answers
names the same lines as asked or not asked by the form's rules. It does not give the frontier's
answer for the slot cases of A12.4: there `forms.check` answers `missing`, and the frontier leaves
the line out. ADR-223 section 3 still holds for findings: `requiring` is a listing,
it gives no finding, and `consistent` does not read it. Whether an asked requiring line is met
stays the operation pack's, by A8.3 and A11.3. `lines_not_asked` in the reply of `forms.check`
keeps counting asking lines only.

A form's lines are read while a unit that leads to its form has no done act, as A8.3 reads
requiring lines. Once every step that names the document type is done, its lines give no item.

### A12.2 The answers, from the operation's facts

The answers are the operation's facts as of the read, the latest for each identity and field by
section 9's rule. For each subject that the revision declares:

- Resolve (A1.3) gives the subject's slot, its own or that of the subject carrying it. A fact
  about an identity bound to that slot as of the read gives one answer `{subject, form, field,
  row, value}`. `row` is the identity's place in the slot's binding order, and 1 for a slot that
  does not repeat. A fact about an identity bound past the last row the line prints is not sent
  as an answer. A line that repeats on a slot that does not repeat is answered for row 1 only,
  and its other rows give items that no fact answers (A12.3).
- A subject that resolves to no slot, or is undecided, gets no answer.

A fact with no identity, about the operation, gives one answer `{field, value}` that names no
subject, so it fills the lines about no subject. A value that is a value of a choice field chooses
it, as an answer's value does.

A fact answers a line in its current state only. A fact carries no state (A4.1), so a line printed
in a former state, or as a name also known by, is answered by no fact, and gives `value_missing`
when it is required.

### A12.3 `value_missing`

Each `missing` finding of A12.1 gives one item for the operation:

`{kind: "value_missing", field, line: {form, revision, items, necessity, row?, group?, state?},
subject, slot, identity?, steps, supplier}`

The item's necessity is the effective necessity reported by the finding, or is inferred from the
stored line necessities and group when the finding does not report one.

- `field`, `subject`, `row` and `state` are the finding's, and `items` its printed lines.
- The finding for a `one_of` group carries its form, `group` and printed lines only. The item
  gives `group`, and reads `field`, `subject` and `state` from the item of the group's first
  printed line.
- The finding for an `at_least_one_row` line gives one item with no `row` and no `identity`. A
  fact about any identity bound to the slot clears it.
- A finding for a row at which no identity is bound gives no item (A12.4, `row_unbound`).
- `slot` and `identity` are the subject's slot, and the identity bound there for that row when
  one is.
- `steps` names every step whose unit led the frontier to the revision, as in A8.3.
- `supplier` is `{slot, identity?}` for the slot that the line's `known_to` subject resolves to.
  With no `known_to`, it is the slot that the `filled_by` subject resolves to. When the subject
  so chosen resolves to no slot, it is `{subject}`, naming that subject; a line with neither
  gives null. A line about what the receiving party keeps, marked known to it, is therefore
  grouped under that party and never under the applicant side (#6892 section 4.5, the third
  property).
- `group_by="supplier"` groups the item under its supplier.

A fact gives a line its value. A `document` record meets a requiring line and fills no asking line,
and an act fills neither.

`input_missing` (A2.4) is unchanged, and is still given for a step's required input. Where a
form's line asks the same field of the same identity, both items are given, each citing its own
source: one is a step's input and the other a form's line, and replay counts each under its kind.

For a type that gives `facts` (A4.1), a line whose field the type does not declare for that slot
cannot be answered, because `record` refuses the fact. Its item is still given, with
`fact_declared: false`. `define` does not check form lines against `facts`, because a form loaded
after the type adds lines (A1.4).

Two kinds of item no fact can answer: a line printed in a state other than the current one
(A12.2), and a row past 1 of a line that repeats on a slot that does not repeat. The item's `line`
carries `state` when the line has one, as the finding does, so a caller can tell a value nobody
recorded from one no fact can carry. Such an item clears only when every step that names the
document type is done (A12.1).

### A12.4 Lines left out of the items

A line, asking or requiring, gives no item in five cases. It is counted once, under the first case
that applies, in this order.

Not asked, counted in the frontier's `lines_not_asked`, with one count per reason:

- `rule`: the form's rules do not ask it (A12.1);
- `optional_slot_unbound`: its subject resolves to a slot that the type marks optional, and the
  slot is unbound as of the read.

Asked, but not yet anyone's, counted in the frontier's `lines_waiting`:

- `slot_unbound`: its subject resolves to a required slot that is unbound. The slot gives
  `slot_unbound`, or `needs_operation`, which is row 2's "no `value_missing` yet for their lines".
- `subject_unresolved`: its subject resolves to no slot, or is undecided. Resolve already lists
  the subject, and `operation.decide` settles it.
- `line_without_field`: a required line bound to no field, for which `forms.check` gives the
  finding `line_without_field`, not `missing`. `forms.same` or `forms.split` clears it, and no
  fact does.

A line about no subject meets only the `rule` and `line_without_field` cases. A repeating line is
counted once, not once per row.

A required line that repeats gives one finding per printed row that no answer fills, and a row at
which its slot has no identity bound is one that no fact can fill. Such a row gives no item. The
line is counted once in `lines_waiting.row_unbound`, however many of its rows are unbound, and its
other rows still give items.

### A12.5 A requiring line that is not asked

A requiring line that A12.4 leaves out gives no `document_missing`, so:

- A8.4: there is no item to fold an `act_owed` into.
- A9.2: it holds no unit back and gives no entry of `documents_unmet`. A9.2's first bullet reads
  "an `optional` line, a `one_of` line whose group is met, and a line that A12.4 leaves out".
- A9.8: it is not a member of its `one_of` group, as `forms.check` builds groups from asked lines
  only. A record of its type meets none of the group's asked lines, and a group whose lines are
  all left out owes nothing.
- A11.3: no `unattested` is listed for it, since it has no item.

A line becomes asked at the first read at which a rule asking it holds. From then it is met or
missing as before, by the records already held; nothing is recorded again.

### A12.6 What changes in Amendment 8

The last paragraph of A8.3, from "Not asked is different from missing" to "is taken as asked.",
is replaced by A12.4 and A12.5. Its sentence "Until it lands, every requiring line of a revision
the frontier reads is taken as asked" is retired.

### A12.7 Fixtures and acceptance

Fixture B: the application gains a choice line about the applicant, `applicant is the property
owner`, with the values `yes` and `no`, and a section enabled by a rule whose premise is `no`. The
section holds the property owner's lines and a requiring line for `letter-of-authority`. The type
declares the fact about the applicant. Fixture A: the transfer form's lines about the owner and the
two accounts are required and filled by the owner.

Arms:

- Row 2, on fixture A with only the owner bound: `slot_unbound` for each required slot, no
  `value_missing` for a line about one of them, and `lines_waiting.slot_unbound` counts those
  lines; the owner's lines with no fact give `value_missing` under the owner.
- Row 4, on fixture A with a fact for every line and no sign act: no `value_missing`, and the
  items are exactly the `act_owed` items, under the owner.
- Row 5, second half: a line with two live facts that differ gives no `value_missing`.
- Row 8, on fixture B with the fact `yes`: no item for the letter's requiring line or the owner's
  lines, `lines_not_asked.rule` counts them, and no `documents_unmet` entry names the letter. With
  `no`: `document_missing` for `letter-of-authority`, and `value_missing` for the owner's lines
  with no fact. With no fact: not asked, as a rule whose premise is not given asks nothing.
- An optional slot unbound: its lines are counted in `optional_slot_unbound` and give no item;
  once bound, its required lines with no fact give `value_missing`.
- A line with `known_to` naming the receiving institution's subject: `group_by="supplier"` puts
  its item under that slot.
- A repeating slot bound to two identities, with a fact for the first only: one `value_missing`,
  for row 2.
- Three printed rows on a slot bound to two identities, with a fact for each: no
  `value_missing`, and `lines_waiting.row_unbound` counts the line once.
- An `at_least_one_row` line with a fact for one of two bound identities: no `value_missing`.
- A required line bound to no field: no `value_missing`, and `lines_waiting.line_without_field`
  counts it.
- A type whose `facts` does not declare a line's field: the item carries `fact_declared: false`.
- `forms.check` on fixture B's application alone: with `no`, `requiring` lists the letter's line
  with `asked: true`; with `yes`, `asked: false`; `consistent` is the same with the listing as
  without it.
- A control that reads every requiring line as asked turns the row 8 arm red.

### A12.8 Digests, admission and landing

No definition's bytes change, so no digest moves. No verb is added, so no admission list changes.
The reply of `forms.check` gains `requiring`, and the frontier gains the item `value_missing` and
the counts `lines_not_asked` and `lines_waiting`. Each changes a published read, so each carries a
CHANGELOG line and an update to the verb's description. Replay (section 12) counts item kinds, so
a type whose steps name document types with forms now gives `value_missing` rows, and replay
counts them.

It lands as one pull request in item 11, after the code of Amendment 11 and before 0.25.0.

## Amendment 13 (2026-12-01): an optional requiring line, and a `one_of` group reported once

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #7081 item 4. Two readings of Amendments 8, 9 and 12 leave a caller without an answer:

- A9.8 says an `optional` requiring line "owes none and gives no item", and A12.4 counts the lines
  it leaves out, but an `optional` line is in none of A12.4's cases. A requiring line that the
  form asks and nobody owes is therefore neither an item nor a count, and a caller cannot tell it
  from a line the frontier never read.
- A9.8 says that while no document of a `one_of` group applies, "each line of the group gives an
  item". A group owes one document, so a group of three lines gives three `document_missing`
  items and three entries of `documents_unmet` for one thing owed, and replay (section 12) counts
  three.

This amendment counts an `optional` requiring line, and one with no necessity, where A12.4 counts
lines left out, each under its own reason (A13.1), and reports a `one_of` group as one item (A13.2). It states what changes in
Amendments 9, 11 and 12 (A13.3). Amendments 1 to 12 come before it, and no other sentence of them
changes.

### A13.1 An `optional` requiring line

A requiring line owes a document only when its necessity is `required`, `at_least_one_row` or
`one_of` (A9.8, as `forms.check` reads necessity). Two other requiring lines owe none: a line whose
necessity is `optional`, and a line with no necessity. `forms.load` keeps a line with no necessity
only on a form that declares no subjects; on a form that declares subjects, a requiring line that
states none is loaded as `required`. Neither line gives `document_missing`, holds a unit back
(A9.2) or lists `unattested` (A11.3).

A12.4 gains two cases, read after its two not-asked cases and before its three waiting cases:

Asked, owed by nobody, counted in the frontier's `lines_not_owed`, with one count per reason:

- `optional`: a requiring line that the form asks, whose necessity is `optional`, and that no
  `document` record of its type meets as of the read;
- `no_necessity`: a requiring line that the form asks, that has no necessity, and that no
  `document` record of its type meets as of the read.

`no_necessity` also holds an explicit `not_stated`, under [ADR-223 A2.1](ADR-223-forms-document-types.md#a21-f6--explicit-unstated-necessity); its other precedence rules are unchanged.

The two are counted apart because they mean different things: an `optional` line is the form's own
choice, and a line with no necessity is most often a form whose author left the field out. The
count tells that author where to look; reloading the form with a necessity changes the line.
The `lines_not_owed.no_necessity` count is the only signal this amendment gives for such a line; a
warning from `forms.load` when it keeps one is outside this amendment.

So a line that the form's rules do not ask is counted under `rule` whatever its necessity, and an
asked line of either case whose subject sits on an unbound required slot is counted under
`optional` or `no_necessity`, not `slot_unbound`, because binding the slot would not make it owed. A line that a record meets is
neither an item nor a count, as a met required line is not. The case applies to requiring lines
only: an asking line that is not required gives no `missing` finding from `forms.check` (A12.1),
and this amendment does not count it.

### A13.2 A `one_of` group gives one item

The members of a `one_of` group are its asked lines on one form revision, as `forms.check` builds
the group (A12.5). The group is met when a `document` record of a member's type applies and meets
that member as A11.3 meets a line. While the group is not met, it gives one `document_missing`
item, and its members give none of their own:

`{kind: "document_missing", document_type, line: {form, revision, item, necessity: "one_of",
group, members}, steps, supplier}`

- `members` lists, in printed order, the asked members the item covers, which are those A12.4
  does not count in `lines_waiting`, each as `{item, document_type, supplier}`, with `supplier`
  read for the member's type as A8.3 reads it.
- `document_type`, `line.item` and `supplier` are those of the first entry of `members`.
- `unattested` (A11.3) lists the records of any member's type that meet no member because of who
  issued them, one entry per record.
- `group_by="supplier"` puts the item under the supplier of each member, once per distinct
  supplier.

A unit held back for the group (A9.2) gets one entry of `documents_unmet` for it, `{document_type,
line, supplier}` as the item gives them, with `line.members`. A record that meets any member
meets the group, so the item goes and the entry goes with it.

A group with one asked member is still a group of one, and gives the item above. A group with no
asked member owes nothing (A12.5).

A member that A12.4 counts in `lines_waiting` (`slot_unbound`, `subject_unresolved`,
`line_without_field` or `row_unbound`) gives no item of its own. When every asked member waits, the
group gives no item and no entry of `documents_unmet`, holds no unit back (A12.5), and is counted
once in `lines_waiting`, under the reason of its first printed member, because it owes one document
and not one per member. When at least one asked member does not wait, the group's item is the one
above, and each waiting member is counted once in `lines_waiting` under its own reason, so it is
never missing from both the item and the counts.

A `document` record whose type is that of a line the form's rules leave out meets no member
(A12.5). The group's item stays, and the record is not listed in `unattested`, which lists records
of a member's type only. From the first read at which that line is asked, it is a member and the
record meets the group.

`steps` on the group's item is the union of its members' `steps` (A8.3). A8.3 reaches a revision's
lines through the steps that name its form's document type, and every member is a line of one
revision, so the members' `steps` are one set and the union adds no step. A9.2 holds back for the
group each asked unit without an act of a step in that set that gives `documents_required`, with
the one entry of `documents_unmet` above.

`issued_by_step` (A8.4) is read per member. When a member's document type is that of a step whose
unit gives `act_owed` under the member's supplier, that member's entry in `members` carries
`issued_by_step`, and the unit's `act_owed` is folded into the group's item as A8.4 folds it.

The group's item is one item of the frontier. `group_by="supplier"` lists that one item under
each distinct member supplier, as A9.2 lists a held-back item under each `waits_on` supplier.
Wherever the frontier counts its items or its `document_missing` items, the group counts once, and
a caller counts owed documents from the items, never by adding up the groups.

### A13.3 What changes in Amendments 9, 11 and 12

- A9.8: the sentence "While none applies, each line of the group gives an item, and the item's
  `line` also carries `group`." is replaced by A13.2.
- A9.9: the arm "A `one_of` group of two lines with no document: two entries in
  `documents_unmet`." now reads "one entry in `documents_unmet`, whose `line.members` names both
  lines".
- A11.3: its bullet "A line of a `one_of` group is met through its group (A9.8) only by another
  line of the group that is met under this section" is read as "a `one_of` group is met only by a
  member that is met under this section", and its `unattested` bullet lists on the group's item
  the records that meet no member.
- A12.4: "A line, asking or requiring, gives no item in five cases" now reads "in seven cases",
  and `lines_not_owed` is a third count beside `lines_not_asked` and `lines_waiting`, with the
  reasons `optional` and `no_necessity`. A member of a `one_of` group is not counted by A12.4 for
  being covered by its group's item; a waiting member is counted as A13.2 states.

### A13.4 Fixtures and acceptance

Fixture B's application gains an `optional` requiring line for `site-photograph` and a `one_of`
group of two requiring lines, `title-deed` and `lease-agreement`. A second form of the application's
type, loaded without subjects, gives one requiring line for `site-plan` that states no necessity.
Arms:

- The `site-plan` line with no document: no item, and `lines_not_owed.no_necessity` counts it once;
  `lines_not_owed.optional` does not.

- The optional line with no document: no `document_missing` for `site-photograph`, no
  `documents_unmet` entry for it, and `lines_not_owed.optional` counts it once.
- The optional line with a `document` record of its type: no item and no count.
- The optional line on an unbound required slot: counted under `optional`, not `slot_unbound`.
- The group with no document: exactly one `document_missing` whose `line.group` is the group and
  whose `line.members` names both lines in printed order; a step giving `documents_required` gets
  one `documents_unmet` entry for it.
- A record of `lease-agreement`: the group's item and its `documents_unmet` entry go, and no item
  is given for `title-deed`.
- A record of `lease-agreement` naming an issuer that A11.3 does not accept: the group's item
  stays and lists the record in `unattested`.
- The group's members with different suppliers: with `group_by="supplier"` the item sits under
  both, once each, and the frontier's `document_missing` items number one for the group.
- One member left out by the form's rules (A12.4 `rule`): the other member alone gives the item,
  with `line.members` naming it alone.
- With that member left out, a record of its type: the item stays, `line.members` is unchanged,
  and `unattested` is empty.
- Both members on an unbound required slot: no item and no `documents_unmet` entry for the group,
  and `lines_waiting.slot_unbound` counts 1.
- One member on an unbound required slot and the other asked with its slot bound: one item whose
  `line.members` names the bound member alone, and `lines_waiting.slot_unbound` counts 1.
- `title-deed`, the first printed member, on an unbound required slot and `lease-agreement` asked
  with its slot bound, with no document: the item's `document_type` and `line.item` are those of
  `lease-agreement`.
- A step giving `documents_required`: the group's item names that step once in `steps`.
- A control that gives one item per member turns the group arm red; a control that reads
  `optional` as owed turns the first arm red; a control that counts a fully waiting group once per
  member makes `lines_waiting.slot_unbound` read 2; a control that counts a line with no necessity
  under `optional` turns the `site-plan` arm red; a control that takes the item's `document_type`
  and `line.item` from the group's first printed line whether or not it waits turns the
  `title-deed` waiting arm red.

As of 2026-12-01 the arms run on a lease application fixture in the operation pack's
`tests/documents.rs` that uses the type names above, and the shipped `domain-building-permit.json`
is unchanged.

### A13.5 Digests, admission and landing

No definition's bytes change, so no digest moves. No verb is added, so no admission list changes.
The frontier gains the count `lines_not_owed`, and a `one_of` group's `document_missing` gains
`line.members` and stops repeating per member. Each changes a published read, so each carries a
CHANGELOG line and an update to the frontier's description. Replay counts one `document_missing`
row per unmet group where it counted one per member.

It lands as one pull request in item 11, after the code of Amendment 12 and before 0.25.0.

## Amendment 14 (2026-12-01): an issuing step on every missing line of its type, and why a unit is not activated

**Status**: Accepted 2026-12-03. It does not change the status of the base ADR.

Serves #7081 item 3 and #7042. It changes the fold sentence of A8.4 (A14.1) and adds to the
frontier's `not_asked` entry for a unit that is not activated (A14.2). No other sentence of the
amendments before it changes.

### A14.1 A8.4: the fold is per item

In A8.4, the two sentences from "When the missing document's type" to "not listed a second time."
are replaced by:

When the missing document's type is the document type of a step of the operation whose unit gives
`act_owed`, every `document_missing` item of that type whose supplier is that unit's identity gives
`issued_by_step: {step, identity}`. An item of the same type whose supplier is another identity,
or names no identity, does not. The `act_owed` item is folded once: it is not listed while at least
one item carries it. When more than one owed unit issues the type for the same supplier, the first
in the frontier's item order is folded and named, and the others stay listed as `act_owed`.

The rest of A8.4 is unchanged. Under A8.3 a `document_missing` item's supplier is read from its
document type's issuer class, so every item of one type has the same supplier, and the condition
decides for all of them together. It is stated per item so that the fold follows the item if a
line ever gives its own supplier. Before this amendment the act was folded into the first item of
the type only, and a second line requiring the same type gave its item without `issued_by_step`.

Arms, on fixture B with the municipality bound and `issue-zoning-certificate` owed:

- The application and the site plan each give a requiring line for `zoning-certificate`: two
  `document_missing` items, each with `issued_by_step` naming `issue-zoning-certificate` and the
  municipality, and no `act_owed` for the issue step. A control that folds into the first item
  only turns this arm red.
- The same, with the site plan also requiring a `survey-plan` whose issuer class is held by the
  surveyor slot: that item names the surveyor as supplier and gives no `issued_by_step`, the two
  `zoning-certificate` items give it, and the issue step's `act_owed` is not listed.
- The issue step's `by` is a slot other than the one holding the issuer class: no item gives
  `issued_by_step`, and the issue step's `act_owed` is listed.
- After a `zoning-certificate` record issued by the municipality applies: neither line gives an
  item, and the issue step's `act_owed` is listed until its act.

### A14.2 Why a unit is not activated

The frontier lists each unit that is not asked in `not_asked`, one entry `{step, reason,
identity?}` per unit. The reason is `skipped`, with the skipping rule's `rule` (its index in the
type's rules) and `alternative`; `not_activated`; or `optional_slot_unbound`, with the slot. A unit
is `not_activated` only when its step has at least one active `activate` rule and none fires for
that unit. This amendment adds to that entry:

`rules: [{rule, alternatives: [{index, absent: [{field, slot?}]}]}]`

- One entry of `rules` per active `activate` rule of the step, in the type's rule order. `rule` is
  the rule's index in the type's rules, as a `skipped` entry gives it.
- One entry of `alternatives` per alternative of the rule's `when`, in its order. `index` is
  zero-based, as `activated.alternative` counts.
- `absent` lists the alternative's fact terms that do not hold because no fact is held for them as
  of the read, evaluated for the unit's identity. Each gives `field`, and `slot` for a term about a
  slot; a term about the operation gives no `slot`. A term that holds when its fact is absent is
  never listed.
- An alternative with `absent: []` is missing no fact: a held fact fails its test, a step term or
  a named condition term does not hold, or the alternative holds and the rule's `unless` holds. It
  stays in the list and is never dropped, so each rule gives one entry per alternative. An
  observation term or a check term that does not hold also leaves its alternative with `absent: []`.

Since a unit is `not_activated` only when its step has an `activate` rule, every such entry gives
`rules` with at least one element. The `skipped` and `optional_slot_unbound` entries are unchanged,
and an entry stays one per unit, with `identity` as before.

Worked example: step `representative-signs-consent`, one activate rule (index 3) with alternatives
`participant.age_band = minor` and `participant.cannot_consent = true`, and neither fact recorded
for participant `p1`:

`{step: "representative-signs-consent", reason: "not_activated", identity: "p1", rules: [{rule: 3,
alternatives: [{index: 0, absent: [{field: "age_band", slot: "participant"}]}, {index: 1, absent:
[{field: "cannot_consent", slot: "participant"}]}]}]}`

Arms:

- The example above. Recording `cannot_consent = true` for `p1` activates the step, and the entry
  is gone.
- Recording `age_band = adult` and `cannot_consent = false`: the entry stays, with both
  alternatives given and each `absent: []`. A control that drops an alternative with nothing absent
  turns this arm red.
- A step with two activate rules: `rules` has two entries, in the type's rule order.
- A repeating slot with two identities, one activated: one entry, for the other identity, whose
  `absent` names that identity's missing facts.

### A14.3 Digests, admission and landing

No definition's bytes change, so no digest moves. No verb is added. The frontier's
`document_missing` items and `not_asked` entries change a published read, so each carries a
CHANGELOG line and an update to the verb's description. Replay counts item kinds, and A14.1 removes
no kind and adds none. Each section lands as its own pull request before 0.25.0.

## Amendment 15 (2026-12-04): work recorded with no type, counted, proposed and read against a type

**Status**: Accepted 2026-12-04 (#7242). It does not change the status of the base ADR. A15.11 now
carries its amended text. The `check` clause of A15.3 stands as written here until its amended
text lands; that text then replaces it.

Serves #7239 and #7234 to #7237. Section 9 decides operations with no type, their traces and the
typing record, and the build order places them at item 10, after approvals, replay and proposals.
This amendment says what section 9 leaves open for that use, adds `list`, `get` and `approve`,
widens `conform`, lets a first version be proposed without replay, and changes the build order
(A15.12).

### A15.1 Opening with no type

`operation.open` takes `type` optionally. With no type the operation is untyped: its definition
columns are null (section 9), and `version` and `type_namespace` are refused beside an absent
`type`. `open` takes `observed_at`, the time the operation was opened as the caller states it, which
applies to the operation and to the goals given with it. Without it, the recorded time is used,
as for every record. The operation also keeps `recorded_at`, the time the store wrote it, which
`open` and `frontier` return; an operation an earlier build opened reads null there.

An untyped `open` takes no bindings. A binding on an untyped operation names its role (A15.3) and
`open`'s bindings name none, so `open` refuses them as `kind_not_available` and `record` binds.

An open with no type is refused with `instance_in_type_namespace`, writing nothing, when the
namespace it writes publishes any operation definition, as a typed open is refused in the namespace
holding its type (Acceptance, the reading of #6892 section 4.7 point 1).

`open` takes `goals`, a list of terms from the goal list of the namespace the operation is written
in (A15.2). A goal not in that list is refused with `unknown_goal`, naming the goal, and a namespace
with no goal list refuses every goal that way. A later `goal` item (A15.3) adds a goal; nothing
removes one.

### A15.2 Two namespace lists: goals and words

`define` takes, beside `source_order`, two more documents that are one per namespace and versioned
as a source order is:

- `goal_list: {version, goals: [{term, known_as?}]}`. A goal is what a piece of work is for. It
  names no form and is not a purpose (section 15): which forms a goal uses is what its operations
  show.
- `word_list: {version, words: [{word, means}]}`, the status words an untyped operation's
  observations use. `means` is one of `reached`, `abandoned`, `sent_back` or `none`.

A typed operation keeps its type's status words (section 6); the word list applies to untyped
operations only.

### A15.3 Records on an untyped operation

`record` takes on an untyped operation the items it takes on a typed one, read as follows. Anything
a typed operation checks against its type is checked here against the forms pack and the two lists.
The forms pack's terms and document types, the goal list and the word list are read in the
namespace the operation is written in, as `open` reads its goals; a namespace that publishes no
word list refuses every word (`unknown_word`).

- `binding`: `{slot, identity, role, qualifier?}`. The slot name is the caller's. `role` must be a
  role the forms pack has loaded (A1.1), and `identity.kind` a kind it has loaded, else
  `unknown_role` or `unknown_kind`. A binding on a typed operation does not take `role` or
  `qualifier`; its slot gives them.
- `act`: A3.6's form with `act_type` and one of `by` (a slot bound on the operation) or `role`, and
  optionally `document` (the caller key of a `document` record of the same operation) or
  `document_type` (a loaded type), not both. `step` is refused on an untyped operation. Nothing is
  placed on steps.
- `document`: as A8.2, with optional `form` and `revision`. When given, the document type must
  contain that form (`form_not_in_type`), and every read of the operation uses that form alone for
  that document. A `form` item is also taken on a typed operation.
- `fact`: on a field the forms pack has not loaded, the fact is accepted and `operation.check` names
  it as a `field_not_loaded` finding.
- `observation`: `word` from the word list, `unknown_word` otherwise. An observation whose word means
  `sent_back` may give `about`, a list of caller keys of act or document records of the same
  operation that it sends back. A key that names no such record is refused (`unknown_record`). One
  that names none voids nothing.
- `goal`: `{kind: "goal", key, observed_at?, goal}` adds a goal (A15.1). It is a new record kind, so
  the record kind list in `operation_records` gains `goal`, and one sequence carries it through
  export and import. That is a schema change of an append-only table with triggers, made by the
  pack's declared table rebuild at boot (ADR-028 Amendment A7), which runs only while the stored
  table lacks the new kind. Its test boots the 0.25.0 statements on a scratch store and records
  through them, then boots this version on the same store while the first boot stays open: every
  row, every trigger and index and the foreign key check are equal before and after, the tables
  stay append-only, and each boot reads what the other writes.

Every item of one `record` call may carry the same optional `change` key. It is kept on each
record's payload, left out of the bytes when absent (so no existing digest moves), and it says that
those records are one change: an act and what it produced.

`operation.resolve` runs on an untyped operation: the role, relation and carried rungs (A1.3)
against the operation's bindings in place of a type's slots. The call gives `operation` in place of
`type`; `type`, `version` or `type_namespace` beside it is invalid, and an operation opened with a
type is refused as `operation_typed`, naming its type and version. The bindings read are every
binding record the operation holds when the call is made, with no as-of time. Each distinct slot
name, identity kind, role and qualifier among them is a slot: a slot whose bindings differ offers
each of its entries, a subject matching entries of one slot name takes that slot, and a subject
whose kind, role and qualifier equal those of slots of different names is `undecided` between them.
Every such slot repeats, because an untyped slot holds any number of identities, so two subjects
may reach one slot. No binding defines its slot by a relation, so the relation rung places nothing;
the carried rung runs as A1.3 states. Decisions are not read: the reply gives `decisions_read` 0
and an empty `lapsed`, and names the operation in place of the type. A subject it cannot place is
`no_slot`, and its lines are counted under `lines_waiting.subject_unresolved` (A12.4). `decide`
stays keyed by type.

### A15.4 The trace

An element of a trace is `(act_type, document_type, role)`, each possibly null:

- An act gives its act type, the document type its `document` or `document_type` names (null if
  neither), and its role: the `role` it gives, or the role of the binding its `by` names.
- A `document` record that no act of the operation names gives `(null, its document type, the role
  of the binding its issued_by identity fills, or null)`.

The trace is the multiset of elements with a partial order. An element comes before another only
when it was observed earlier and the later element's document type needs what the earlier
element's document type issues: one of its requiring lines, read as A15.10 reads them, names the
earlier document type or a field that type states, directly or through further requiring lines,
with a visited guard. This uses A15.10's reading of requiring lines and not the frontier verb, so it
needs nothing of A15.10 built. Every other pair is unordered, the same observed time included, and
an element with no document type is unordered with every other. The order is transitive. Under
`voided=drop` the records an observation sent back (A15.3) are left out before the order is read.
Under `voided=keep`, the default of every verb that takes `voided`, they stay.

A stated time cannot order two elements the form graph leaves unordered: every ordered pair is one
whose later document type needs the earlier one. A time stated earlier or later can only leave such
a pair unordered or, where each of the two document types needs the other, choose which comes first.

The trace key is the digest of the canonical form of the `voided` mode and the sorted multiset of
pairs (element, sorted multiset of every element before it, directly or not). Field names,
qualifiers and binding kinds are not in the key, and a key taken under one mode selects nothing
under the other. Two traces that are the same order have the same key; the key does not separate
two orders in which every element has the same elements before it, and the help of `traces` says
so.

`operation.trace(operation, voided?)` returns the elements, the key, and beside each element the
elements directly before it and the names of the fields that had a value before it and after it,
never a value. Each element's act type and document type carry their keys in the working graph
(section 2), so a caller can draw a trace over the form graph.

`operation.traces(goal?, document_type?, act_type?, typed?, voided?)` groups the operations the
token reads by trace key. Per group: the key, its elements, n (operations in the group) of N
(operations matched by the filter), and per element the field names with their counts. Under
`voided=keep` each group also gives how many of its operations had a record sent back, and under
`voided=drop` how many records it left out. Each group gives `reordered`: how many of its operations
hold a record whose stated time is earlier than that of a record taken before it, which is where a
stated time, and not the order of recording, set the trace. It writes nothing and returns no
identity.

### A15.5 Finding operations

`operation.list(goal?, opened_from?, opened_to?, typed?, trace?, voided?, identity?, page?)` returns
headers, paged, of the operations the token reads: id, goals, opened_at, type and version or null,
parent, and the latest observation's word and its meaning. Filters apply in that order of precedence
for the index. `trace` is a trace key from `traces` and selects that group's operations, read under
the mode given as `voided`, which must be the mode the key was taken in. `identity` selects
operations where it is bound.

`operation.get(id)` returns one header. Records are read with `trace` or `export_records`.
Operations stay out of the graph (section 10).

### A15.6 A first version proposed from a trace group

`operation.propose` takes, for a type that has no published version, `goal`, `trace` (a key from
`traces` under that goal), `voided` (the mode the key was taken in), `type` (the new id) and
`approvers`, which says which roles may approve each part (section 11). There is no namespace
default for approvers. It builds version 1:

- one slot per role and qualifier among the bindings of the group's operations whose role an element
  of the group carries, with that role and qualifier and the kind those bindings share. Qualifier
  and kind are read from those bindings; neither is part of an element. When the bindings under one
  role and qualifier do not share a kind, the call is refused with `slot_kind_mixed`, and the reply
  names the group and the role for a person to split it.
- one step per element that has an act type, on its document type, by the slot of the binding its
  acts' `by` names, matched by role and qualifier. An act that gives `role` alone takes the slot of
  that role with no qualifier. When the acts of one element are performed under more than one
  qualifier across the group, or give a role under which the group binds nothing without a
  qualifier, the call is refused with `slot_unresolved`, and the reply names the group and the
  element. Its `after` names the steps of the elements with an act type that the trace places before
  its element and that have no such element between them and it. A step comes after another only
  where the trace orders their elements; steps whose elements the trace leaves unordered are
  unordered in version 1. A2.3's derived edges are read as for any type, and an edge `after` already
  states is not derived again.
- each step's `requires` and `produces` read from the facts and documents that share a `change` key
  with its act; when no change key is given, none are read, and the step has none;
- the outcome step. Each operation's records are read in order of observed time and then sequence,
  as an as-of read applies them (section 9). An operation's outcome element is the element of its
  last act before its first observation whose word means `reached`. The outcome step is the step of
  that element when every operation of the group gives the same one. A group with an operation that
  has no such observation is refused with `no_outcome`, and one whose operations give different
  outcome elements with `outcome_mixed`. Each reply names the group, and `outcome_mixed` names the
  elements with their counts, for a person to name one.

Every line carries an `observed` source (section 8) whose producer is a traces read: the trace key
and its mode, the goal, n of N, `reordered`, under `voided=drop` the records left out, the time of
the count, the digest of the set counted and the digest of the traces reply. This widens section 8: an observed source names its producer, a replay or a traces read. A
line the form graph also states (a requiring line of the step's document type, or a field that
document type states) carries a `declared` source as well. Version 1 has no fork: no variant and no
rule that skips or activates.

Its measure is the count above and `conform` of the compiled, unpublished version over all N
operations of the goal (A15.8), not over the group alone, whose members conform by construction.
This holds for version 1 only. Every later proposal replays the current and the changed version as
section 12 says. A replay-backed observed source supersedes a traces-backed one by naming it.

As section 12 says of every proposal, it submits a kg change set through kg `propose` and returns
that change set's id, which names the proposal. The proposal is not published until approved
(A15.7). The token limit of section 10 applies: a propose that writes the type namespace and reads
operation namespaces is a declared verb under ADR-007's qualification for such verbs, and is
declared in step 4's pull request (A15.12).

### A15.7 Approval

`operation.contract(type, version)` returns the parts and their digests, computed from the published
bytes, or from a proposal's compiled bytes when given a proposal. Its vocabulary rendering and
`check(mode="sources")` (build order item 6, which A15.12 places later) change nothing here.

`operation.approve(type, version, part, part_digest, proposal?)` writes one row of
`operation_approvals` with every column section 11 names. A version not yet published is approved
through its proposal: `proposal` names the kg change set `propose` returned, it is required for such
a version (`proposal_required`), and the part digest is checked against that proposal's compiled
bytes. It refuses a part digest that does not match, and an actor whose role the type, or for a
version 1 the proposal's `approvers`, does not allow for that part. For a proposed version 1, the
approval that completes every part publishes the version in the same transaction (section 12).
Approvals keep matching by part digest across versions, as section 11 says.

An approval row belongs to the namespace it is written in. A type read from another namespace
arrives unapproved in the reading namespace, and it is approved there only when that namespace's
own approvals cover every part, matched by part digest as section 11 matches them. An approval in
the publishing namespace approves nothing elsewhere. Approving a type read from another namespace
writes the reading namespace and reads the publishing one, so for that use `approve` is a declared
verb under ADR-007's qualification, declared in step 5's pull request (A15.12).

### A15.8 conform as a read against any type

`operation.conform(operation, type?, version?, proposal?)` reads an operation against its own type
when only `operation` is given (section 12). With `type` and `version`, or with `proposal`, it reads
the operation against that type or that proposal's compiled bytes, typed or not, and writes nothing.
`proposal` is a new parameter: the id of the kg change set `operation.propose` returned (A15.6,
section 12), for a version 1 as for a later version. A finished operation is only ever read this
way. Placement of acts given by act type uses A3.6's fit rule against the version read.

The type, version or proposal is looked up only in the namespaces the call reads, and one in a
namespace the call does not read is refused as `open` refuses it (#7238), so a per-element result
never shows the structure of a type the caller cannot read. `contract`, `approve` and `propose`
look types and proposals up the same way.

### A15.9 The typing record

A `typing` item binds an untyped operation to a published, approved version from then on. The pack
never types an operation by itself. Records before the typing record are not rewritten. Their acts
are placed on steps at each read by A3.6's fit rule against the bound version, computed and not
written, as a variant is (A5.2). An act that fits no step, or only steps with an activating
condition, is not refused: it is history, and `conform` lists it as a departure.

### A15.10 A frontier for an untyped operation

After the chain. `frontier` on an untyped operation reads the forms its document records name (by
`form`, or every form of the type when none is named) and the forms the call names. For each it
gives `value_missing` and `document_missing` as A8.3 and Amendment 12 give them, with the
operation's facts as answers, from the revision loaded last. A missing document's supplier is its
issuer class, with the identity bound under a role that carries it when there is one. Several
document types that state a missing field come in the namespace's `source_order`, then those it
does not list, in name order, as A1.4 point 3 orders places, and the frontier names the
`source_order` version it read. From each document type it adds, it follows that type's requiring
lines, read exactly as A8.3 reads a line under a step, to any depth, with a visited guard, and each
item gives the depth it was reached at. The typed frontier is unchanged: a type that wants the
second hop names an issue step on that document type (A8.3, A14.1).

### A15.11 Places and superseded revisions

`places` (A1.4) lists stating lines only from the current revision of each form. The current
revision of a form is the one with the greatest stored form creation time. Where two revisions of
the form share that time, the one whose stored revision string is greater in byte-wise comparison
is current, and a revision with no stored revision string ranks below one that has one. This is
the revision `forms.subjects(form)` returns when no revision is named. It is not the greatest
revision label or the newest revision among only the lines that state the field. An idempotent
reload of an existing revision leaves its stored creation time, and so the current revision,
unchanged. ADR-223 Amendment 11 replaces this rule: the current revision is the one with the
greatest stored load order, then the same revision-string tie rule, and a reload leaves the
revision's load order, and so the current revision, unchanged.

Apply the same filter to `stated_in_part`, at every broader-field depth. If the current revision
omits a field or broader-field stating line, no older line substitutes for it. Other forms'
current lines remain. Source-order ranking by document type, named-form restrictions, slot
resolution, subject matching, narrowing order and supplier attribution keep their existing
meaning. Record `as_of` and `basis` choose operation history; they do not select historical
Forms revisions for current places. A document record's explicit historical form/revision
remains stored and readable and does not pin the discovery of current places to that revision.

This holds for the typed frontier and, when implemented under its own accepted contract, the
untyped frontier. It does not make the untyped frontier available or change requiring-line
traversal. Forms graph navigation and explicit historical revision reads retain their current
history. No records, definitions, digests, source-order bytes or schema are rewritten.

The existing `form_revisions` reply member lists the current revision consulted to decide a
form's eligibility, including a current revision that contributes no place because it dropped
the line. It never reports the excluded old revision as one consulted for current slot
resolution. Existing Forms read failures propagate as errors; a failed or malformed current
revision lookup is not permission to fall back to a historical line.

This changes a published read. Update the operation help and CHANGELOG to say that places and
partial places use only current form revisions and that a removed line can remove a place.
No new parameter, output member or refusal code is introduced by this decision.

### A15.12 Build order

These six come next, in this order, each its own pull request, ahead of what remains of items 6 to
10 of the build order:

1. `open` with no type, `observed_at` and `goals`; the goal list and the word list (A15.1, A15.2).
2. `record` on an untyped operation, including A3.6's act form for typed operations, documents with
   their form, the `change` key, the `goal` record and resolve (A15.3); `import_records` (A10.5).
3. `trace` and `traces` (A15.4).
4. `propose` for a version 1 (A15.6).
5. `contract` parts and digests, `operation_approvals` and `approve` (A15.7).
6. `conform` (A15.8).

Step 4 builds the conformance read that its measure needs (A15.6), over a proposal's compiled
bytes, with no verb of its own; step 6 adds `operation.conform` as the verb over that read.

They take over these parts of items 6 to 10: `contract` with part digests from item 6, item 7
whole, `conform` from item 8, a version 1 from item 9, and untyped operations, `trace` and `traces`
from item 10. Then, in this order: `list` and `get` (A15.5), the typing record (A15.9), the untyped
frontier (A15.10), the rest of item 6 (sources of three kinds, the disagreement list and
`check(mode="sources")`), and the rest of items 8 and 9 as written, replay first, with forks in a
later proposal under item 9. Items 11 to 13 are unchanged.

The namespace refusal of #7238 and the ADR-007 declaration for `open` and `record` come before
step 1. `propose` is declared in step 4's pull request and `approve` in step 5's (A15.6, A15.7).
Neither step merges before ADR-007's qualification is accepted, so no verb that writes one
namespace and reads another reaches a release without it.

Step 2 landed as five changes, in this order: `record` on an untyped operation with the `change`
key, documents with their form, A3.6's act form for typed operations, `resolve` on an untyped
operation, and `export_records` with `import_records`, item 12's 12b (A10.8), ahead of 12a and
12c.

## Amendment 16 (2026-12-04): a variant's selector does not read a variant's step

**Status**: Proposed. It does not change the status of the base ADR.

A5.2 reads the selectors while no variant is selected, and an act on a step outside the selected
variant counts only once a variant naming that step is selected. A step that some variant names is
therefore never done while a selector reads it: a term "step S done" fails on every operation and
"step S not done" holds on every one. A variant whose `when` reads such a step can be selected only
by a `variant` record, and the person who defined it learns that at the frontier. A later `variant`
record replaces an earlier one and nothing returns selection to the selectors, so no history makes
such a term read a counted act.

`define` refuses a variant whose `when` reads, directly or through a named condition (A5.1),
whether a step that any variant of the type names is done, with `selector_reads_variant_step`,
naming the variant, the term and the step, and nothing of the document is published. A step that no
variant names is common and may be read. A type published before this amendment that holds such a
variant keeps its stored bytes, and its variant is still selected by record alone, as A5.2 reads it.

Acceptance arms: a `when` reading its own variant's step done, one reading another variant's step
done, one reading a variant step not done, and one reaching a variant step through a named
condition are each refused with `selector_reads_variant_step` naming the variant, the term and the
step, with nothing published; a `when` reading a common step done is accepted (control), and the
frontier selects that variant once the common step's act is recorded.

## Amendment 17 (2026-12-04): a recorded choice outside the form's values

**Status**: Accepted 2026-12-04 (#7304). It does not change the status of the base ADR.

`operation.check` reports when an effective fact answers a choice field with a value the field
does not list. This is a check of recorded data. It changes neither which facts `record` accepts
nor the frontier, and adds no check of the domains of non-choice fields.

### A17.1 The facts and forms checked

Read the operation's records under the requested `as_of` and `basis`, using section 9's cut and
order. For each identity and field, check its effective fact, the latest one under that read,
not every fact ever recorded. For this check, the checked population is every document type
named by a step of the pinned operation type, its current Forms revisions and the existing
broader places of the typed projection, regardless of whether a unit is currently asked or
done. Project the facts as A12.2 projects answers, preserving subject, identity, row and
current-state placement; existing broader-place relationships and traversal stay unchanged.
This choice-domain check applies only to typed operations; A15.3's checks of untyped
operations are unchanged.

Read the current revision of each checked form by A15.11's creation-time and revision tie rule.
The record cut does not select an old Forms revision. A checked form which no longer prints a
field supplies no historical line in its place. If none of the checked forms prints the field,
that fact gives no finding under this amendment.

Use the forms pack's choice-value matching, including its accepted answer shapes and name
normalization. A choice-domain finding is independent of whether the form currently asks a
line printing the field: a rule-disabled or optional line does not turn an invalid recorded
choice into a valid one. Its line citations say which checked lines print the field and whether
each is asked. The operation pack does not reimplement the form's rules or invent another
choice domain. Forms read or check failures propagate as errors, never as an empty finding list
or permission to use an older revision.

### A17.2 The finding

Each member rejected by the Forms choice-domain check gives one operation finding:

```text
{kind: "value_outside_domain", field, identity?,
 fact: {key, sequence, observed_at, recorded_by},
 value, position, allowed,
 lines: [{form, revision, line, item, asked}]}
```

`field` is the Forms field's canonical name. `identity`, when present, is the fact's identity.
`fact` is the existing operation fact citation (A7.3, A11.1), including a null `recorded_by`
for a record written before the store kept it. `value` is the rejected scalar or array member
as recorded. `position` is null for a scalar fact value, or the member's zero-based position
in the original array. Equal rejected members at different positions give different findings;
valid members give none. `allowed` lists the field's allowed value names as Forms returns them.

`lines` lists the checked-form lines printing that field, with their form and revision, the
line's id in `line`, its printed label in `item`, and the Forms decision in boolean `asked`.
It is a citation list, not a claim that each line is required. Reaching the same line through
several steps does not duplicate it, and several printed lines do not multiply a finding for
one rejected member. No finding is emitted with an empty citation list.

A later valid fact for the same identity and field removes the finding from reads whose cut
and order make it effective. A read before that correction still cites the earlier bad fact.
Recording the correction does not delete or rewrite that fact.

### A17.3 Independence and acceptance

These findings are part of `operation.check` even when the type declares no `facts.after`.
The absence of a `fact_before_step` check does not disable this check.
`fact_before_step` keeps its existing findings and citations; the frontier does not read either
kind of finding (A7.4). No instance record or graph node is written by the check.

#6894 row 16 covers these arms:

- A choice field printed by a checked form has a bad effective scalar fact: one finding with
  the canonical field, the exact fact citation, null position, allowed names and line citations.
  The same fact on a non-choice field gives none under this amendment.
- A choice array with valid and invalid members gives one finding per invalid member with its
  original position; two equal bad members remain two findings.
- The field is printed on both an asked and a rule-disabled line: both lines are cited with
  their own `asked` value, and the rejected member gives one finding. Disabling every such line
  does not hide that finding. No checked form printing the field is the negative control.
- A later valid fact clears the finding after its cut, while a read before it still returns the
  old finding. Out-of-recording-order times and an equal-time sequence tie follow the selected
  basis. Facts for two bound identities remain separate and cite the right identity.
- Loading a current revision without that line removes its citation without falling back to
  the old revision. An idempotent reload of the old revision does not resurrect it. A Forms
  read failure fails the call.
- Completing the step which names the form, or leaving its unit unasked, does not remove a
  choice finding from that form. A type with no `facts.after` still gives the finding. Adding
  a fact-before-step case preserves that finding as well, and frontier replies before and
  after this check are equal.

## Amendment 18 (2026-12-04): a fact recorded as a placeholder

**Status**: Accepted 2026-12-04 (#7304). It does not change the status of the base ADR.

A caller may record a fact's value as a placeholder. The flag states what the caller knows
about that value; it is not inferred from a spelling, an empty value, a sentinel, or a domain
finding. `operation.check` reports the required form lines which currently rely on such facts.

### A18.1 The fact and its bytes

The `fact` item of `operation.record` takes optional boolean `placeholder`. Absent or false
means the fact is not flagged. When `record` admits the fact, it omits that member from the
canonical payload it writes. True is stored as `"placeholder": true` and participates in the
payload digest. Explicit null
and every non-boolean value are refused before the call writes anything. No other record kind
takes the member.

For record admission, a fact with the flag absent and the same fact with false have the same
canonical bytes and digest. A true flag changes the bytes and digest; an exact retry remains
idempotent, and a
retry with the same caller key and a different flag is a key conflict under the existing record
contract. Existing facts retain their bytes and digests. No SQL column, table, record kind or
migration is added.

The flag does not change the fact's value, whether it applies, or which later fact replaces it.
It is still projected as an answer by A12.2 and satisfies the same frontier and Forms tests it
would satisfy without the flag. A bad choice does not become valid because it is a placeholder,
and a placeholder does not make an otherwise valid answer missing. No value is guessed to be a
placeholder by the operation pack or the forms pack.

### A18.2 The check

This placeholder check has A17.1's typed-operation scope; A15.3's checks of untyped operations
are unchanged. Use the effective facts under `operation.check`'s requested `as_of` and `basis`, the typed
answer projection of A12.2 and the current form revisions of A15.11, as A17.1 reads them.
The Forms evaluation decides which lines are asked and which answers satisfy them. A flagged
fact gives one finding per asked required line which relies on that fact:

```text
{kind: "placeholder_fact", field, identity?,
 fact: {key, sequence, observed_at, recorded_by},
 line: {form, revision, line, item, necessity, row?, group?, state?}}
```

The field and fact citation have A17.2's meaning. `line` cites the particular form revision and
printed item, with the item's id in its `line` member. An applicable row, group or state is
included when the line has one. Reaching the same line through several steps does not duplicate
the finding. The fact's identity, when present, remains the identity in the finding.

An optional line, a line with no necessity or explicit `not_stated`, a rule-disabled line, and
a line left out because its optional slot is unbound give no placeholder finding. The placement
rules of A12.2 and A12.4 still apply: a fact which does not answer a line cannot give a finding
for that line. A flagged fact which no asked required line relies on gives none.

For a `one_of` group, consider the effective facts which satisfy its asked members. For an
`at_least_one_row` line, consider those which satisfy any eligible bound row. The group or line
gives placeholder findings only when at least one fact satisfies it and every such satisfying
fact is flagged. One unflagged satisfying fact is enough to give no placeholder findings for
that group or line. When every satisfying fact is flagged, report each flagged fact against
each asked member line or row which it satisfies, using the same fact and line citations.
An empty satisfying set is a missing-value case, not a placeholder finding.

A later unflagged correction for the same identity and field removes its placeholder findings
from reads in which that correction is effective; reads before the correction retain them.
Facts for different identities do not replace one another. Forms read and check failures
propagate as errors.

This is a check only. It changes neither frontier items nor Forms answers or consistency, and
`fact_before_step` retains its existing meaning and citations. It runs even when the type has no
`facts.after`; the absence of that order check does not disable this one. Checks write no
records or graph data.

### A18.3 Carrying the flag between stores

The records document needs a reader which knows this flag. `operation.export_records` emits
`khive.operation.records.v2` when any record included in the document carries
`"placeholder": true`, even if a later record has replaced that fact at the current read time.
The flag and its digest are carried unchanged. With no flagged record, export keeps
`khive.operation.records.v1` and the same bytes it emitted before this amendment.

`operation.import_records` reads both versions. A version 1 document carrying a true flag is
refused as `invalid_document`, naming the operation and record, before any write. The flag in
either version must be a boolean when present; null or another type is refused, and the existing
digest, sequence and atomic import checks remain. Import retains the validated exact payload
bytes and digest. An imported boolean false has unflagged meaning and stays in the payload if
the document carries it: the record-admission omission rule is not permission to normalize or
reserialize imported history. Version 2 retains the true flag, so reads of the imported
operation at each cut retain the same placeholder findings.

The new format makes an older importer refuse the transfer instead of silently discarding the
flag. It does not protect direct reads by an older binary sharing the SQL store, because that
binary can ignore an unknown fact member. Every binary serving that store must be upgraded
before the first flagged fact is recorded or imported. This changes a payload and its transfer
format, not the SQL schema.

### A18.4 Acceptance

#6894 row 17 covers these arms:

- The same effective value on an asked required line, once unflagged and once explicitly
  flagged: only the flagged fact gives `placeholder_fact`, with its exact citation and line.
  Frontier and Forms answers are equal apart from the operation check findings.
- Optional, explicit `not_stated`, rule-disabled and unbound-optional-slot lines give none.
  The same flagged fact printed on two asked required lines gives two cited findings.
- A `one_of` group and an `at_least_one_row` line with only flagged satisfying facts give the
  findings above. Adding one unflagged satisfying alternative removes them for the whole group
  or line. A disabled alternative or an unbound row is not that control; an empty satisfying
  set gives no placeholder finding.
- A later unflagged correction clears the finding after its cut; a read before it keeps the
  old finding. A different identity's correction does not clear it. Both read bases and equal
  observed times retain section 9's ordering.
- Absent and explicit false preserve the old canonical fact bytes and digest; true is retained
  and changes the digest. Null and non-boolean flags, and a flag on another record kind, refuse
  the whole record call. Ordinary strings which look provisional are never flagged by inference.
- An unflagged export stays byte-identical version 1. An export containing a flagged historical
  fact uses version 2; importing it preserves the flag, digest and findings before and after a
  later correction. Downgrading its format to version 1 is atomically refused by the new reader,
  while an old importer refuses version 2. A validated imported false member retains its exact
  bytes and digest and has no placeholder finding. A changed true flag with the old digest is
  refused.
- A type with no `facts.after` still gives the placeholder finding. Existing fact-before-step
  findings remain, and running the check leaves instance and graph data unchanged.

## Amendment 19 (2026-12-05): a namespace that publishes types holds no operation

**Status**: Accepted 2026-12-05 (#7322). It does not change the status of the base ADR.

The Acceptance reading of #6892 section 4.7 point 1, A10.5 and A15.1 refuse an operation with no
type in a namespace that publishes any operation definition, and a typed operation only in the
namespace holding its own type. A namespace that publishes one type could therefore open or import
an operation of a type published elsewhere, and a type-only token for that namespace reads it. The
pack enforces one rule instead: a namespace that publishes any operation definition holds no
operation.

`open` and `import_records` are refused with `instance_in_type_namespace`, writing nothing, when
the namespace written publishes any operation definition, whatever type the operation pins and
whether it pins one. The refusals the base ADR, A10.5 and A15.1 name keep their messages; an
operation pinning a type published in another namespace is refused naming that type and its
namespace. `record` writes only into the namespace of the operation it names
(`operation_not_in_write_namespace` otherwise), so it adds no check of its own. `define` is not
refused in a namespace that already holds operations: those opened there before it published a
definition keep taking records, and this amendment neither moves nor refuses them.

This supersedes the narrower rule where the Acceptance reading of section 4.7 point 1, A10.5 and
A15.1 state it.

Acceptance arms: in a store where the office publishes a type of its own, a typed `open` of a type
published in another namespace, and an `import_records` of a document whose operations pin such a
type, are each refused with `instance_in_type_namespace` naming the type's namespace, and nothing
is written; in a store where the office publishes nothing, the same open and the same import are
accepted (controls).

## Amendment 20 (2026-12-05): what a trace element reads

**Status**: Accepted 2026-12-08 (#7589). It does not change the status of the base ADR.

A15.4 defines a trace element and the order between elements, and leaves five readings open: where
before and after an element fall for its field names, which role a binding lookup gives when
several fit, what the document type of an act on a typed operation is, what a requiring line that
names a field is, and which key an act type carries while no node holds it. This amendment decides
them. `trace` and `traces` (A15.12 step 3) take these readings, and neither verb is published
before this amendment is accepted. No schema, record kind, payload, digest or stored definition
changes.

### A20.1 Field names before and after an element

An element's change group is the records of one `record` call that carry the same `change` key
(A15.3), or the element's own record alone when it carries none. No call identity is stored, so the
group is read from what is: the run of records of the operation, consecutive in sequence, that carry
the element's `change` key and its `recorded_at_us`. One call writes its items as such a run, at one
time: `record` writes all of a call's items in one transaction, and the store admits one write
transaction at a time, so no record of another call, by the same caller or another, lies between
them; `import_records` writes its document in one transaction the same way (A10.5). A later call
that reuses the key starts a new group unless its first record follows the earlier call's last with
nothing between and carries the same `recorded_at_us`. Such calls are read as one group, since
nothing stored can tell them apart: an import can carry such times, and two live calls can take the
same microsecond, because a call takes its time before its transaction is admitted. The fields that
had a value before an element are the fields of every fact read before the first record of its
change group; the fields after it are those and the fields of the facts in the group. Records are
read in section 9's order under the read's basis, and facts of every identity count. An act or a
document changes no field, so an element whose group holds no fact has the same names before and
after it. A field keeps its name once any fact gave it a value. No value enters the reply or the
key.

### A20.2 The role of a binding lookup

In every comparison this amendment makes, null is a value of its own: a null role differs from a
role, and no document type differs from a document type.

On a typed operation a binding carries no role of its own; its slot gives it (A15.3), and a slot
given by a relation gives none, so the role is null. A typed act's role is read as A20.3 says, from
the slot of the step it is placed on: the `role` or `by` it gave only chose that step (A3.6). The
rest of this section reads the acts of an untyped operation and the documents of either.

An act that gives `role` has that role. Otherwise an act's role is the role of the bindings of the
slot its `by` names, and a document's is the role of the bindings its `issued_by` identity fills.
The bindings read are those recorded up to the end of the element's change group, in A20.1's order,
and equal roles among them count once. One role is the element's role. Where no binding is read the
role is null: a document whose `issued_by` identity fills no binding, and an act whose `by` slot
holds no binding up to the end of its change group. `record` refuses such an act
(`act_slot_unbound`, A15.3), but `import_records` runs none of `record`'s checks again (A10.5), so
an imported act can be one; it is read, not refused, since no binding gives a role to choose
between. Bindings that give more than one distinct role are not resolved by the order they were
recorded in: `trace` refuses with `trace_role_ambiguous`, naming the operation, the record and the
roles, and returns nothing else.

Under `voided=drop` (A15.4) a document's element follows the acts that are kept. A document named
only by an act that an observation sent back is an element of its own, read as a document no act
names: the document was issued and not sent back. A kept act that names a document an observation
sent back keeps that document's type: an act's document type is read from the document record it
names, and drop leaves that record out of the elements, not out of what an act names.

### A20.3 An act on a typed operation

An act on a typed operation names no `document` or `document_type`; its step gives the document
type (A15.3, A3.6). Its element is read from the step type that the operation's pinned version
gives the step it is placed on: the step type's act as the act type, the role its step's `by` slot
carries (null for a slot given by a relation, A1.2), and the step type's document type, null when
the step type names none. Every stored step type names an act, since `act` defaults to the step's
name (A2.1), so no element lacks an act type. An act whose record names a step the pinned version
does not give has no step type to read, and `trace` refuses with `trace_step_unknown`, naming the
operation, the record and the step. `record` refuses such an act (`unknown_step`), so only an
imported record can carry one (A10.5). An act on a typed operation whose record names neither
`step` nor `steps` is placed on no step, has no step type to read either, and `trace` refuses it
with `trace_step_unknown`, naming the operation and the record. `record` writes no such act: it
places an act on a typed operation on at least one step or refuses it (`act_unplaced`,
`act_ambiguous`, A3.6). `import_records` runs none of those checks again, so an imported record can
be one.

An act placed on several steps (A3.6) is one element when those steps give the same act type, role
and document type. `record` places an act given by `act_type` only on steps whose step type has that
act, but an imported record's steps are not checked again, and an act's digest does not cover the
steps it was placed on. Where the steps give different act types, `trace` refuses with
`trace_act_type_ambiguous`, naming the operation, the record and the act types; where they give
different document types, with `trace_document_type_ambiguous`, naming the document types; where
they give different roles, with `trace_role_ambiguous` as in A20.2. None of them chooses one of the
steps or counts the act once per step.

### A20.4 A requiring line that names a field

A15.4 orders an element after an earlier one when a requiring line of the later element's document
type names the earlier document type or a field that type states. A line of the later document
type's forms that asks a value for a field is a need of that field, and an earlier element whose
document type is a different type that states that field meets it. A document type's own lines never
order two elements of that same document type, and the walk never meets the type it starts from:
its visited guard holds that type from the start, so a type reached again through another type's
lines adds no need. Two elements of one type are ordered only through an element of another type
between them, by A15.4's transitivity. These needs add no cycle: A15.4 orders a pair only when the
earlier element was observed earlier, so where two document types each need the other the observed
times choose which comes first, and equal times leave the pair unordered. A line that takes an
attached document remains a need of that document type. Both kinds are read exactly as A15.10 reads
requiring lines (as A8.3 reads a line under a step), and the walk continues through the met document
type's own lines, with a visited guard. This reads lines the forms pack already stores; no Forms
record, reply or stored line changes.

### A20.5 The graph keys of an element

Each element's act type carries section 2's key for a node of that act type,
`operation/act_type/<canonical name>`, and its document type carries the key the forms pack gives a
document type node, `forms/document_type/<id>`. An element whose document type is null carries a
null document type key; no `forms/document_type/` key is formed for it. An element whose act type is
null, the element of a document record that no act names (A15.4), carries a null act type key; no
`operation/act_type/` key is formed for it. The act type key is the key
such a node holds when one is written. `trace` writes no node and does not say that the node
exists; the working graph (A2.10) writes no `act_type` node today, and writing them is a separate
change. `trace` and `traces` stay read-only.

### A20.6 Refusals and acceptance

`trace` on one operation refuses as A20.2 and A20.3 say; an operation the token reads gives it no
other reason to refuse. When several records of the operation would refuse, the refusal names the
first of them in section 9's order. When one record meets several refusals, it gives the first that
applies of `trace_step_unknown`, `trace_act_type_ambiguous`, `trace_document_type_ambiguous` and
`trace_role_ambiguous`, the order in which an element's step type, act type, document type and role
are read, and names that one alone. `traces` groups every operation it can read as `trace` reads
it, and returns beside the groups `refused`: one row per matched operation that `trace` would
refuse, giving the operation and the refusal code, ordered by operation id. `traces` matches only
operations the token reads (A15.4), so every matched operation is grouped or refused. N counts
every operation the filter matched, and the group counts and the refused rows add up to N. No
operation is left out or grouped under an element it does not resolve to. The four codes are new,
and a `traces` read with no refused operation gives `refused` empty.

`traces` reads the operations of the namespaces the token reads that `typed` and `goal` select,
both narrowed in the store's query, and refuses with `traces_too_large` when more than 10000 of them
remain, before it reads any record. `document_type` and `act_type` are applied after that, to each
operation's records: on a typed operation an act's act type and document type are those of the step
types of its pinned version, which the query does not read. A caller narrows a refused read by
`typed`, `goal` or the namespaces it reads. Under `voided=drop` the filter matches only the records
the trace keeps.

`trace` gives beside each element `directly_before`: the positions, in its elements, of the
elements directly before it. `traces` gives beside each element of a group `before`: every element
before it, directly or not, as elements. The two names are two readings of the order.

Acceptance arms:

- A fact recorded in the same change as an act is among the act's after names and not its before
  names; a fact recorded in a later call, with a change key of its own, is in neither; an element
  with no `change` key and no fact has equal names before and after. No fact value appears in the
  reply.
- A later call at a different time that reuses an act's `change` key for a fact starts its own
  group: the fact is not among the act's after names. Two imported records with the same key and
  the same `recorded_at_us`, consecutive in sequence, are one group.
- An untyped act by a slot whose bindings give one role resolves to that role, the role given twice
  included. A binding of that slot with a second role, recorded before the act's change group ends,
  makes `trace` refuse with `trace_role_ambiguous`; the same binding recorded after it does not
  (control). An act that gives `role` resolves to it beside such bindings. A document whose
  `issued_by` identity fills no binding has a null role, and so has an imported untyped act whose
  `by` slot holds no binding up to the end of its change group.
- A typed act on one step gives the step type's act, its slot's role and the step type's document
  type, and a step whose slot is given by a relation gives a null role. An act placed on two steps
  reads each step's act, role and document type from that step and its step type (A20.3). Steps
  that give different act types make `trace` refuse with `trace_act_type_ambiguous`, whatever else
  they give. Steps that give one act type and different document types, or one naming a document
  type and one naming none, refuse with `trace_document_type_ambiguous`, whatever their roles.
  Steps that give one act type and one document type give one element when they give one role, and
  refuse with `trace_role_ambiguous` when they do not, a relation slot's null role beside a role
  included. A typed act given by `role`
  reads its step's slot role, and a binding on a typed operation reads its slot's role. An imported
  act on two steps whose step types give different acts refuses with `trace_act_type_ambiguous`,
  and an imported act naming a step the pinned version does not give refuses with
  `trace_step_unknown`.
- An imported act on two steps that give different document types and different roles refuses with
  `trace_document_type_ambiguous` alone. With two refusing records, the refusal names the first in
  section 9's order, though it was written after the other. An imported act on a typed operation
  placed on no step refuses with `trace_step_unknown`.
- Under `voided=drop` a document named only by an act that was sent back is an element of its own,
  and a kept act naming a document that was sent back keeps that document's type. Over one
  population, `keep` and `drop` give their group counts side by side, and an operation whose only
  act of the filtered act type was sent back is matched under `keep` and not under `drop`. `goal`
  and `typed` select in the query: the operations of another goal, or of the other kind, are not
  matched.
- A document type whose form asks a field that an earlier element's document type states comes
  after that element; with the asking line removed from the current revision the pair is unordered
  (control). An attachment requiring line orders as before. Two documents of one type whose form
  asks and states the same field are unordered. With type T2 asking a field T1 states and T1 asking
  a field T2 states, an element of T2 is after an earlier T2 element only when a T1 element was
  observed between them; with no T1 element the two are unordered (control). Two elements whose
  types each need the other are ordered by observed time, and unordered at an equal time.
- Each element carries `operation/act_type/<canonical name>` and `forms/document_type/<id>`, and
  the working graph holds the same nodes before and after the read. An untyped act that names
  neither `document` nor `document_type` carries a null document type and a null document type key.
  A document record that no act names carries a null act type and a null act type key.
- A `traces` filter matching one refusing operation and two readable ones returns the two grouped,
  one `refused` row naming the operation and its code, and N = 3.

## Amendment 21 (2026-12-05): what a contract part covers

**Status**: Accepted 2026-12-08 (#7594). It does not change the status of the base ADR.

Section 11 makes the requirements, the steps each slot performs and the outcome the parts of a
contract, and matches approvals by part digest, so that a new version keeps the approvals of every
part it does not change. It does not say what a part's digest is computed from, and that decides
whether the promise holds: a digest that takes in the whole type, the parts before it, or the
type's version changes with every new version and keeps no approval. A15.7 approves by these
digests. This amendment says what each part is, what its digest covers, and how an approval is read
when the roles allowed to approve change. `contract` part digests and `approve` (A15.12 step 5) are
built to it.

A21 serves the instruction of #6893 section 2.3: "A change that leaves a part's digest unchanged
leaves its approvals standing; only the changed parts are asked again." Section 11 makes the same
promise: "A new version whose part keeps its digest therefore keeps that part's approvals with
nothing copied, and only changed parts are asked again." Both halves bind. A part's digest stays
when nothing it covers changes, and it moves when anything its approver relied on changes. A digest
that misses such a thing carries an approval over to a meaning nobody approved, and one that moves
on a change of no meaning asks again for an approval nothing required. A21.2 says what each part
covers and, for each thing it covers, which approval that protects.

### A21.1 The parts

A version has one part per requirement (A3.2), one part per slot that performs at least one step,
and one outcome part. This replaces section 11's single requirements part, so one approval covers
one requirement and a change to one requirement asks again for that requirement alone. A part is
named by its kind and then its own name: `requirement:<name>`, `slot:<name>` and `outcome`. The
text before the first colon is the kind, so a requirement and a slot that share a name are two
parts, and neither collides with the outcome part. `contract`, `approve`'s `part` and every approver
declaration use these names. `approve` writes one row for one part, so approving a version takes
one call per requirement, one per slot that performs a step, and one for the outcome.

The roles that may approve each part are declared in the type's `approvers` member and, for a
version 1, in the proposal's `approvers` (A15.6), under these names. On `define` the member is
optional. A `define` with no `approvers` member is accepted, and every part of that version has no
allowed role, so `contract` reads every part as unapprovable, `approve` refuses every actor for it,
and that version is never approved. A later version that declares approvers is approved by
approvals read against it (A21.3). A `define` with the member must name every part of the version
and no other. So must every `propose`, for any version, for the `approvers` of the version it would
publish, which a proposal must carry: for a version 1 because A15.6 gives it no default, and for a
later version so that the version it publishes can always be approved. `define` and `propose`
refuse, writing nothing, a declaration that names a
part the version does not have (`approver_part_unknown`, naming every such part), which includes a
declaration for a single requirements part, and one that leaves a part of the version with no
allowed role (`approver_part_missing`, naming every such part, since nobody could ever approve that
part). A part given an empty list of roles has no allowed role. A declaration that does both is
refused with `approver_part_unknown`. No published type and no existing call is broken: `define`
refuses members it does not know, so no type published before this amendment declares approvers,
every such type reads as a `define` with no `approvers` member, and every `define` call accepted
today is accepted unchanged. No proposal or approval is stored before this amendment either:
`propose` is built in A15.12 step 4, and `operation_approvals` and `approve` in step 5, all to
this amendment, so no proposal names section 11's single requirements part and no approval of it
exists to carry over. Nor is any operation typed to such a type: A15.9 types an operation only to
an approved version, and no approval could exist before `approve` (A15.12 step 5), so a type
published before this amendment was never typeable and nothing it did changes. Such a type is
approved only through a later version that carries approvers.

A proposal for a version after 1 is approved, for each part the type's latest published version
has, by the roles that version allows for it, which is what A15.7 means by the type. A part that
version does not have, such as an added requirement or a slot that performs a step for the first
time, has no role there, so it is approved by the roles the proposal's own `approvers` member
allows for it, as for a version 1. `propose` refuses, as above, a member that leaves any part of
that version with no allowed role, an added part or one the type already has
(`approver_part_missing`, naming every such part), so a published version can always be approved.
The `approve` call through a proposal after which every part counts an approval under these roles
publishes the version in the same transaction, for a later version as for a version 1 (A15.7,
section 12). A proposal whose parts all count approvals already, such as one that changes only who
may approve, still publishes only on such a call. Once published, the version is governed by its
own `approvers`, read as A21.3 says. So a proposal that changes who may approve a part the type
already has is approved by those who may approve it now, and cannot name the roles that approve
it; for a part it adds it names them, and its proposer still cannot approve that part (A21.3). A
proposal against a version with no `approvers` member is never approved, as that version is not.

### A21.2 What a part's digest covers

A part's digest is the digest of the canonical form (section 13) of one object with two members,
the part's name (A21.1) and that part's own content, so no other name and content give the same
bytes. The content is:

- a requirement part: the requirement as declared (`level`, `resolved_by`, `per`, `holds`,
  `max_age`), with the slots, steps, checks and fields its terms read named, the declarations of
  those fields (A4.1), the bodies of the named conditions they read (A5.1), and, for each slot it
  names, `resolved_by` included, that performs no step and so is no part (A21.1), that slot's own
  fields as a slot part gives them;
- a slot part: the slot (its role, qualifier, kind, whether it repeats, whether it is `required`,
  its `defined_by` and its `issuer_classes`), and each step it performs: the step's name, the
  compiled content of its step type with the step type's own id, version and pin digest left out,
  its `after`, its `supplies` and the edges A2.3 derives for it as the names of the steps they
  point to, the rules that skip, activate, hold or require it with the bodies of the named
  conditions they read, the variants that decide whether it is asked (below), and the declarations
  (A4.1) of the fields those rules and variants read;
- the outcome part: the outcome as the type states it, with the steps and status words it reads
  named.

The variants that decide whether a step is asked follow from A5.2: the variants are read in
declared order and the first whose `when` holds is selected, a missing term stops selection
undecided, a step outside the selected variant is not asked, and a common step ordered after a
variant's step is blocked while selection is undecided or none is selected. So for a step that a
variant names, the part carries every variant up to and including the last one that names it. For
a step no variant names whose `after` or derived edges name a step a variant names, the part
carries every variant of the type. Each variant carried gives its name, its place in the type's
variant order, its `when`, the names of the steps it names, and the bodies of the named conditions
its `when` reads. A step that no variant names, and that comes after no step a variant names,
carries no variant.

An `after` naming a step outside the selected variant is satisfied (A5.2), and whether a step is
outside depends on the steps of every variant, the later ones included. So each step also carries,
for each step its `after` or derived edges name that a variant names, that step's name with the
names of every variant that names it, and nothing for a step it waits on that no variant names.
Take variants [B, A], step W named by B with `after: [V]`, and V named by A only. With B selected,
V is outside and W does not wait on it. A new version in which A stops naming V makes V common, and
W waits on V under B; the variants W carries (B alone) are unchanged, and W's entry for V goes from
A to none, so its digest moves. The mirror moves it as well: with V common and W waiting on it, a
new version in which a later variant starts to name V puts V outside B, and W gains an entry
for V.

What each of these protects:

- An earlier variant's `when` decides whether a later variant is selected at all, and its steps
  decide whether a step it shares is asked, so carrying the earlier variants protects the approval
  of a step's slot part from a change that stops the step being asked. Carrying every variant
  protects the slot part of a common step that waits on a variant's step. The entry naming the
  variants that name a step W waits on protects W's slot part from a change that makes W wait, or
  stop waiting, on that step.
- The declarations of the fields a step's rules and variants read decide whether those terms can
  hold, as they do for a requirement's terms, so they protect the slot part's approval of when the
  step is asked.
- A slot a requirement names that performs no step, its resolving slot included, decides who
  resolves the requirement and which identity its terms read. Carrying it protects the requirement
  part's approval; without it, that slot's definition is covered by no approval.
- A slot's `required` decides whether an unbound slot is asked for (`slot_unbound`), and its
  `defined_by` decides which identity fills it (A1.2), so both protect the slot part's approval of
  who performs its steps. A step's `supplies` decides which earlier step's field it reads and under
  which name (A2.3), so it protects the approval of what the step reads.

An array a part carries keeps the order the type declares where that order changes what is read,
and is sorted before hashing where it does not, so that a reorder that changes nothing keeps every
digest and its approvals:

- Kept as declared: the variants (A5.2 reads them in order); the alternatives of a `when` or
  `unless` and the terms of a conjunction (section 4 reports the first holding alternative, and
  A5.2 the first failing term); and the rules on one step, in the type's rule order (section 4
  cites the first firing rule, and A14.2 lists the rules in that order). A rule's index in the
  type's rules is a reference and is not in the part, so a rule added on another step moves no
  digest.
- Sorted: the field declarations a part carries, by field and then slot, a declaration with no
  slot first (A4.1 allows one declaration per field and subject, so their order means nothing);
  the steps of a slot part, by name (`after` and A2.3 order them, and section 11's listing order is
  not part content); the names in `after`, in the derived edges and in a variant's steps; a step's
  `supplies`, by `from`, then field, then `as`; the slots a requirement part carries, by name; a
  step's entries for the steps it waits on that variants name, by step name, and the variant names
  in each, by name; and the named condition bodies, by name.

A part's digest never holds the content of another part (a step before it is in it by name only),
the type's id or version, the roles that may approve it (A21.3), sources (section 8), or anything
else of the type. A new version that changes nothing a part covers keeps that part's digest and its
approvals, so a version-only republish, one that changes the version and leaves everything else
unchanged, `approvers` included, keeps every approval, and a change elsewhere in the type asks
again for no part it does not touch. A requirement's approval covers its terms and the declarations
of the fields they read; a change to a step a term names asks again for that step's slot part, not
for the requirement. Because the name is in it, two parts with the same content, such as two
requirements with the same terms, have different digests, and an approval of one never counts for
the other. Renaming a part changes its digest, and renaming a step changes every part that names
it. Section 11's digest of the whole is still computed and given by `contract`: it is the digest
`frontier` and `check` report for an operation's version (section 11), and no approval is matched
by it.

### A21.3 Approving roles are read at the read

The roles allowed to approve a part are not in its digest. `approve` still refuses an actor whose
role the version does not allow for the part (A15.7). `approve` also refuses, writing nothing, the
version's author, whatever its role (`approver_is_author`): for a version approved through a
proposal, of any version, the actor the proposal's kg change set records as its proposer; for a
version published by `define`, the actor whose call published it, which `define` stores with the
version (`published_by`, added in A15.12 step 5). So no actor approves a version it wrote, and one
actor cannot propose and publish alone, since the approval that completes a version 1 proposal
publishes it (A15.7). Where the author is the only actor holding a role a part allows, that part
waits for another actor with the role. Author and approver are compared as the actor ids the calls'
tokens carry. Because an approval row counts for every later version whose part keeps its digest,
the read checks the author again: a stored approval counts for a version only when its actor is not
that version's author, so an actor that approved a part and then publishes a version keeping it
does not approve its own version by that row. A type published before this amendment stores no
author, and it declares no approvers (A21.1), so no actor may approve it. A version published
after this amendment and before `define` stored `published_by` declares approvers and stores no
author: the author rule refuses no actor for it, `contract` gives its `author` as null, and its
publisher, given an allowed role by the approver list (A25.1), may approve it. Publishing it again
as a new version records the author, and the part digests, so the approvals that count, carry over.
Whether a stored approval
counts is read against the version being read: an approval row matching a part's digest counts
only when that version allows the row's role for that part and the row's actor is not the version's
author. A new version that changes only who may approve keeps every part digest, and of the
approvals that match, those whose role it still allows count and the others do not. `contract`
gives, per part, its digest, `approvals` (the rows matching the digest that count) and
`approvals_not_allowed` (the rows matching the digest that do not, each with actor, role, the
version approved and `reason`: `role` when the version does not allow the row's role, `author` when
the row's actor is the version's author, and `author` when both hold). A version is approved when
every part's `approvals` is non-empty. For a proposed version 1 the allowed roles are the
proposal's `approvers`; for a proposed later version they are the latest published version's for
a part it has and the proposal's for a part it adds (A21.1). The author of a proposed version is
its proposer. Published and approved are two states. A proposed later version is published by the
approval that completes it under those roles, and is approved, as every published version is,
when its own `approvers` count an approval for every part. So a version whose `approvers` no
longer allows a role that approved one of its parts is published and reads unapproved until an
allowed role approves that part, and A15.9 types no operation to it until then. Its `approvers`
still give the roles for the next proposal from its publication on, as the latest published
version (A21.1): the roles before it approved its publication, and with it who approves next, so
the handover waits for no approval by the roles it names. Leaving a role out is not a revocation:
a later version that allows that role again counts its matching approvals again, and `contract`
gives each approval with the version it was made under. Withdrawing one approval is not part of
this amendment. The author check keeps one actor from
approving its own version; two actors that approve each other's versions both pass it, and so
does one principal holding two actor ids, one to write a version and one to approve it. Nothing
in this amendment detects either. A `define` of a later version is not gated by the previous
version's roles, so it may name the roles that approve it, reinstating a role an earlier version
left out included; this amendment leaves that open.

### A21.4 Acceptance

- A version has one part per requirement, one per slot that performs a step, and `outcome`; a slot
  that performs no step has no part. A requirement and a slot both named `review` give the parts
  `requirement:review` and `slot:review`, each approved by its own call.
- Two requirements with the same terms and different names have different digests, and an approval
  of one does not count for the other.
- `define`, and `propose` for any version, refuse a declaration that names a part the version
  lacks, a single requirements part included (`approver_part_unknown`), and one that gives a part
  no allowed role, an empty list of roles included (`approver_part_missing`, naming every such
  part); nothing is written. A declaration that does both is refused with `approver_part_unknown`.
  A `define` whose `approvers` names every part but one is refused with `approver_part_missing`
  naming that one, and a `propose` whose version would carry no `approvers` is refused with
  `approver_part_missing` naming every part.
- A `define` with no `approvers` member is accepted, and `contract` lists each part of the version
  with empty `approvals`; `approve` refuses every actor for it, and the version is never approved.
  A type published before this amendment reads the same way.
- A new version that changes one requirement's `holds` changes that part's digest alone; every other
  part keeps its digest and its approvals.
- A version-only republish keeps every part digest. A step type republished with the same content
  keeps the slot part's digest; one whose `produces` changes changes it, and where A2.3 then derives
  a new edge, the slot part of the step the edge is derived for.
- Changing the step type of a step changes its own slot part and not the part of a step after it,
  unless a derived edge of that later step changes.
- A named condition whose body changes changes every part that reads it.
- A new version that changes only the approving roles keeps every digest: an approval by a role no
  longer allowed is listed under `approvals_not_allowed` with `reason` `role`, the part reads
  unapproved when no other approval counts, and `approve` refuses that role for the new version.
- A later version that allows again a role an earlier version left out counts that role's approvals
  whose digest still matches, each given with the version it was made under.
- `approve` by the version's author is refused with `approver_is_author`, whatever its role: the
  proposer through its proposal, of any version, and the actor that published a version by
  `define`; another actor whose role is allowed is accepted.
- An actor that approved a part of version N and then publishes version N+1 by `define`, keeping
  that part's digest, has that row listed for N+1 under `approvals_not_allowed` with `reason`
  `author`; the row still counts for version N.
- A proposal for version N+1 whose `approvers` member drops role R and adds role S is approved
  through the proposal by R and not by S, as version N allows, and the `approve` call after which
  every part counts publishes N+1. N+1 then reads R's approvals under `approvals_not_allowed` with
  `reason` `role`, is unapproved, and has no operation typed to it until S approves those parts.
  A proposal for N+2 is then approved by S and not by R, whether or not N+1 reads approved.
- A proposal for version N+1 that adds requirement `r` is approved for `requirement:r` by the
  roles its own `approvers` allows for it, and for every other part by the roles version N allows;
  its proposer is refused for every part with `approver_is_author`. A `propose` for N+1 whose
  `approvers` gives any part no allowed role, an added part or one version N has, is refused with
  `approver_part_missing` naming every such part, writing nothing.
- A variant whose `when` changes changes the slot part of every step it names, and a change to the
  declaration of a field a requirement reads changes that requirement's part.
- Changing the `when` of a variant declared before variant V changes the slot part of each step V
  names; changing a variant declared after the last variant that names step S leaves S's slot part
  unchanged. A step no variant names whose `after` names a step a variant names has its slot part
  changed by a change to any variant's `when`.
- Variants [B, A], step W named by B with `after: [V]`, V named by A only: a new version in which A
  stops naming V changes W's slot part. So does the mirror: with V named by no variant, a new
  version in which a variant declared after B starts to name V changes W's slot part.
- Changing the `json_type` of a declared field that a rule or a variant on step S reads changes the
  slot part of S.
- Changing the role, qualifier, kind, `repeats`, `required`, `defined_by` or `issuer_classes` of a
  slot that resolves requirement `r` and performs no step changes `requirement:r` and no slot part.
- Changing a slot's `required` or `defined_by`, or a step's `supplies`, changes that slot part.
- Reordering the type's `facts`, its steps, a step's `after` or `supplies`, or a variant's steps
  keeps every digest. Swapping two rules on one step changes that step's slot part; swapping two
  rules on different steps changes no part.

## Amendment 22 (2026-12-07): `define` reads the forms nodes of one check in one read

**Status**: Accepted 2026-12-07 (#7560). It does not change the status of the base ADR.

`define` checks each field a requirement or product names (A2.2), each place of a source order
(A2.6) and each document type a step type names (A8.1a) through `forms.neighbourhood`, one call per
name. Each call loads the whole forms graph of the namespace, so a `define` costs the number of names
it checks times the size of the namespace. Measured in process, with no embedding model, on a store
holding 100 forms of 74 lines each over 188 fields: a `define` whose steps produce 60 fields took
30.8 seconds, past the 30-second default request deadline (`KHIVE_REQUEST_READ_TIMEOUT_SECS`), and
one producing 10 took 3.7 seconds; with 40 forms loaded, 8.0 and 1.4 seconds. Every name one check
reads is read against the same forms graph, so the graph is loaded once per check.

### A22.1 `forms.neighbourhood` answers a list of nodes

`forms.neighbourhood` takes `nodes`, a list of 1 to 1,000 node names, each in any form `node`
takes, in place of `node`. A call that gives both, or neither, or an empty list or a longer one, is
refused as invalid input. With `nodes` it loads the forms graph once and answers
`{"depth", "replies"}`. `replies` has one entry per name, in the order given, and a name given twice
is answered at each place. An entry is `{"node", "reply"}`: the name as given, and the reply a call
with that name as `node` gives. Where that call would be refused for its name (no node by that name,
a malformed name), the entry is `{"node", "refused"}` with that refusal's message instead. Any other
failure (a `depth` out of range, a namespace the caller may not read, a storage error) refuses the
whole call as the one-name call is refused. The one-name form, `node`, is unchanged.

### A22.2 What `define` reads

In A2.2's last sentence, "one read per distinct field the document names" is replaced: `define`
reads the distinct fields the document names in one `forms.neighbourhood` call with `nodes`, as the
caller, and reads each field's value type from the `field` part of its entry's reply. A2.6's places
and A8.1a's document types are each read the same way, as `document_type:<id>`, one call for the
places of the source order and one for the document types the step types name. A check that names
more than 1,000 distinct nodes reads them in calls of 1,000. Each check reads its entries in the
order it read the one-name replies and decides each entry as it decided that reply, so its codes
(`unknown_field`, `value_type_mismatch`, `unknown_place`, `unknown_document_type`), its messages,
and which refusal a document with several faults receives do not change; a refused entry gives the
message the one-name call gave. A check that names no node makes no call. `define` then loads the
forms graph at most three times for these checks when each names at most 1,000 nodes, beside its one
`forms.terms` read (A1.1). What `define` accepts, refuses and publishes does not change.

The working graph write after publication (A2.10) reads the id of each field an edge of one target's
graph points to through `forms.neighbourhood` as well, one call per field. It now collects the
fields of the links it plans for one target and reads them in one call with `nodes`; a target that
plans no link to a field makes no call, and an entry that is refused or is not a field gives the
same outcome for that target as the one-name read gave.

`operation.frontier` and `operation.resolve` keep their one-name reads; this amendment does not
measure or change them.

### A22.3 Tests

- `forms.neighbourhood` with `nodes` gives, for each name, the reply or the refusal message a call
  with that name as `node` gives, in the order given, a repeated name at each place; `node` and
  `nodes` together, neither, an empty list and a list of 1,001 names are refused, and a `depth` out
  of range refuses the whole call.
- `define` with 60 produced fields beside 100 loaded forms of 74 lines each loads the forms graph at
  most three times for these checks, counted at the forms graph loader, where it loaded it once per
  name it checked before. The test prints the time `define` took as a measurement and does not assert it: a
  wall-clock bound fails on a loaded machine for reasons that are not this code.
- The existing `define` refusals for an unknown field, a non-canonical field name, a node that is not
  a field, a value type mismatch, an unknown place, a place naming a form revision and an unknown
  document type keep their codes and messages; a document with two of these faults is refused with
  the same one as before.

## Amendment 23 (2026-12-08): what a version 1 proposal holds, and how it is read from a group

**Status**: Accepted 2026-12-08 (#7594). It does not change the status of the base ADR.

Serves #7237 and A15.12 step 4. A15.6 builds a version 1 from a trace group and section 12 submits
it as a kg change set over the working type graph. Four things stand between that text and code.
kg `propose` refuses a change set with more than one step, the containment #423 put in place until
multi-step proposals apply in one unit (#6592), and a type's graph write is many creates and links.
`define` derives the working graph from published versions after it publishes (A2.10), so a version
1 has no graph to change before it is approved. The definition grammar has no member for sources,
which are item 6's and come later (A15.12), while A15.6 gives every line of a version 1 a source.
And A15.6 does not say how a step's lines are told apart, what a product's class is, or what the
slots and steps are called. This amendment says each.

### A23.1 The proposal record

For a version 1 this departs from section 12 and A15.6, which have `propose` submit "a kg change
set over the working type graph" that approval applies: kg takes a change set of one step until
#6592 is built, and a version 1 has no working graph before it is published. Once #6592 is built, a
version 1 proposal is a change set over the working graph as section 12 says, and this section is
replaced. A later version is not proposed under this amendment (A23.7).

`propose` submits a kg proposal whose change set is one `add_note` step. The note it would add holds
the candidate document in `define`'s grammar with `approvers`, the digest of that document, the
sources of A23.2, the measure, and what was counted: the goal, the trace key and its mode, n and N,
the digest of the set counted and the digest of the traces reply. The proposal's id is the kg
proposal's id, as A15.6 to A15.8 use it. A reader of the kg proposal sees that note: the candidate
document with its sources and measure, not a graph delta. Its title names the type and version 1,
and its description the goal, the trace key and n of N.

The candidate is read from the proposal's change set, which the kg event log keeps as submitted.
Before the proposal is applied in kg no note record exists, so no kg `update` or `delete` reaches
the candidate. After it is applied, the note is a record like any other, and an `update` or
`delete` of it changes that record and not the change set. `contract`, `conform` and `approve` read
the change set, never the note record. `approve` computes the digest of the candidate document it
reads there and refuses with `proposal_digest_mismatch`, writing nothing, when it differs from the
digest `propose` returned, which the proposal's row holds. No sequence of verbs reaches that
refusal today, as kg keeps the change set as submitted: the check guards the stored candidate,
and is tested at the function that compares the two digests.

Only `operation.approve` publishes. The approval that completes the last part (A15.7) writes, in one
transaction, its approval row and the definitions of the candidate through `define`'s path; the
published version records the proposal's id. As for every publish (A2.10), the working graph is
then derived from the published version in a write of its own, after that transaction commits, and
the publish stands whatever that write does. kg cannot yet review a proposal inside another pack's
transaction, so the kg proposal is settled by a kg `review` that approves it, sent after that
transaction commits. A crash between the two leaves the version published and the kg proposal open.
`operation.approve` on that proposal then finds, inside its transaction, the version published from
it, writes nothing of its own, derives the working graph again, sends the settling review and
answers with the published version; `contract` and `conform` over the proposal read the
published bytes. A kg `review` that approves the proposal before `operation.approve` publishes
applies the note and publishes nothing; `operation.approve` still publishes from the change set.

kg cannot sit in `approve`'s transaction either, so `approve` reads the proposal's kg status at the
call, as late as it can before that transaction. A proposal the status read gives as withdrawn or
rejected publishes no version and writes nothing in the type's graph: `approve` refuses it with
`proposal_closed`, and `contract` and `conform` over it still read the candidate, marked closed.
For a proposal kg no longer lists, the status is the decision kg's event log holds for it, as in
`propose`'s check below: one applied and then archived by kg's cleanup is not closed and still
publishes, one withdrawn or rejected is closed, and one whose log holds no decision is closed. A
withdrawal or rejection that commits after that read does not stop the publish, and one that lands
after the publishing transaction commits and before the settling review does not undo it. The
version stands, and `approve` on the proposal answers with that version, writes no row, derives the
working graph again as after a crash, and sends no review; the version's sources are still read
from the proposal's change set (A23.2), which the kg event log keeps whatever the proposal's state.

`propose` accepts a second version 1 proposal for a type while an earlier one is open: two groups
of one goal may each be proposed, and approval decides between them. Once one of them publishes,
every `approve` through another version 1 proposal for that type refuses `type_published` inside
its transaction and writes no approval row. The check and the approval row are in that one
transaction, so of two approvals that would complete both proposals at once, one publishes and the
other refuses. Of two approvals that complete the same proposal at once, one publishes and the
other finds, inside its transaction, the version published from that proposal, writes no row and
answers with it.

Section 12's "the same change against the same base" is, for a version 1, a proposal for the same
type in the same namespace from the same goal, trace key and mode whose candidate document has the
same digest; its evidence is the digest of the set counted. `propose` refuses `proposal_repeated`,
naming the earlier proposal, for every such proposal except one withdrawn and one rejected over a
set counted with another digest. So it refuses for one that is open, and for one kg approved or
applied: the type is not yet published, as `type_published` is refused first, and
`operation.approve` still publishes from it. A withdrawal records no judgment, so a proposal
withdrawn, by mistake or not, may be made again at once. A rejected one is made again once the
set counted changes, or under another type id.

`propose` submits the kg proposal, then writes the row of `operation_proposals` that names it in a
unit of its own: kg cannot write inside another pack's transaction. A proposal of this pack is a kg
proposal with that row: `contract` and `approve` refuse any other id as `proposal_unknown`, a kg
proposal made by hand with the same note included, and read the type, the version and the candidate
digest from the row. When the row is not written, `propose` withdraws the kg proposal it submitted
and fails with the row's error, so the same call can be made again at once. When the withdrawal
fails too, `propose` fails with both errors and names the kg proposal as still open. A crash
between the submission and the withdrawal leaves an open kg proposal with no row: it is no proposal
of this pack, the check above does not see it, and a kg `review` of it applies its note and
publishes nothing. The check reads the rows and kg's status of each. kg's cleanup archives applied
and rejected proposals, so for a proposal kg no longer lists the check reads the decision kg's event
log holds for it, which outlives the cleanup; one whose log holds no decision refuses as an open one
does. The check, the submission and the row are not one transaction, so two identical calls at
once can both pass the check and both propose.

### A23.2 Sources of a version 1

A version 1's sources are held in the proposal's change set, one entry per line, outside the
definition bytes: a slot by name, a step by name, a step's `after` entry, a step's requirement or
product by field, and the outcome. A21.2 keeps sources out of every part digest, so where they are
held changes no digest, and `define`'s accepted shape does not change. Each entry is the `observed`
source of A15.6, and where the forms graph states the line (a requiring line of the step's document
type, a field that document type states or asks, or for a product of class `read` the field the
document in the change states, A23.4) a `declared` source as well: the document type, the form and
revision, the item's page and label, and the form's source digest. The declared source of a `read`
product is that document's type and form, not the step's. Once the
version is published, its sources are read from the change set of the proposal its version records
(A23.1) until item 6 builds sources, so publishing loses none.

### A23.3 Names

A slot is named by its role, followed by `:` and the qualifier when it has one. A step is named by
its act type. Where two steps would share a name, each of them takes `@` and its document type, and
where they still share one, `@` and its role. A step whose element appears more than once in the
trace takes `#` and its place among those elements, after the rest.

The place is counted from 1, the element with fewer elements before it first. Of two such elements
the trace orders, the later has more, since every element before the earlier is before it too. Two
with as many are taken in order of the canonical form of their sorted lists of elements before, the
form the trace key digests (A15.4); the key fixes those lists for the whole group, so each operation
numbers these elements the same way. Two with the same elements before them are taken in order of
the canonical form of the elements after them, directly or not, in each operation. Where those are
the same too, the two steps differ only in their numbers, and either numbering gives the same lines. Where
operations of the group number them differently, a line one operation gives under its numbering and
another does not is a line seen in part of the group (A23.5). Names are read from the group alone,
so the same group gives the same names.

`define` accepts the three characters. `check_name` in `definition.rs` refuses a name that is
empty, has surrounding space or holds `/`, and nothing else, and it is the check `define` runs on
every slot name and every step name. A role, qualifier, act type or document type holding `/` gives
a name `define` refuses, and `propose` refuses that group with `define`'s `invalid_name` (A23.7).

### A23.4 Requires and produces, from a change

A15.6 reads a step's lines "from the facts and documents that share a `change` key with its act".
This section narrows that sentence: the facts in the change group of an act (A15.4, A20.1) give its
step's lines, and a document record in the change gives none. A document sets a product's class and
gives a line its `declared` source (A23.2). Its type is the element's own, or that of a document the
act issued, which its document type's requiring lines already say.

A fact whose field an asking line of the step's document type's current form asks is a requirement
of the step: the document asked for the value to be filled in. Every other fact of the change is a
product, with class `read` when a document record in the same change is of a type whose current
form states the field, and `stated` otherwise. `computed` is never read from a trace; a person
states it in a later proposal. A step with no document type has no asking lines, so each fact of
its change is a product.

Section 3's other members of a line are read this way. A requirement's value type is the field's
own, read from the `field` part of `forms.neighbourhood` as `define` reads it (A2.2), so a proposal
gives no `value_type_mismatch`. Its places are not part of the published bytes: A1.4 derives them
from `states` at each read, so the candidate carries none.

A fact about the operation gives a line about the operation, with no slot. A fact about an identity
gives a line about the slot of that identity's binding in the operation, matched by role and
qualifier as A15.6 matches slots, one line per slot where the identity is bound under more than
one. A fact about an identity with no binding in the operation, or bound only under a role no
element of the group carries, has no slot in version 1. It would be a line about neither the
operation nor a slot, which A2.10 refuses for a `produces` edge, so it gives no line. It is listed
in the reply and in the proposal's change set beside the lines of A23.5, with its field, the
identity's kind and its count, for a person.

A requirement read this way is met at its act's time. Its fact is in the act's own change, and a
change group is read as one unit (A15.4), so `conform` of the candidate counts it held when the act
was done and reports no unmet requirement for it.

Version 1 takes its order from the trace (A15.6), and A2.3 would add an edge from every step that
produces (field, slot) to every step that requires it. Where a product of step X and a requirement
of step Y would give an edge from X to Y and the trace does not place X's element before Y's,
directly or not, the group did not show that order. When the trace leaves the two unordered, the
edge would order them, against A15.6's sentence that steps the trace leaves unordered are unordered
in version 1. When the trace has Y before X, the edge would close a cycle that `define` refuses as
`derived_cycle` although the group happened. In both cases `propose` leaves that product out of the
candidate and lists it beside the lines of A23.5, with the step that requires it and the reason
`order_not_observed`. The requirement stays, and its value is found at the places A1.4 derives. A
product whose derived edges all follow the trace stays. This narrows A15.6's sentence that A2.3's
derived edges are read as for any type: in a version 1 they are read where the trace gives the same
order. A later version's derived edges are A2.3's as written.

### A23.5 Lines seen in part of the group

A line goes into version 1 when every operation of the group gives it. A line that only some give
would make version 1 a fork, which A15.6 rules out. Such a line is listed in the reply and in the
proposal's change set with its count, k of n, for a person to add in a later proposal, and it is not
in the candidate document.

### A23.6 An untyped act read against a type

When an act on an operation opened with no type is placed on the steps of a version (A3.6, A15.8),
the act's `by` names a slot of that operation, the caller's name. It is read as the role and
qualifier of that operation's binding of the slot, and fits a step whose slot carries that role and
qualifier. An act that gives `role` alone fits a step whose slot carries that role with no
qualifier. The measure of A15.6 and `conform` read untyped acts this way.

### A23.7 Refusals

`propose` refuses, writing nothing:

- `trace_unknown` when no group of `traces` under the goal and the mode carries the key;
- `type_published` when the type has a published version in the namespace: a later version is
  proposed against the current one, by replay (section 12);
- `approver_part_missing`, naming every part, when `approvers` is absent: A21.1 requires a proposal
  to carry it and A15.6 gives no default;
- `proposal_repeated`, naming the earlier proposal (A23.1);
- and the refusals of A15.6 and A21.1, and those `define` gives the candidate document.

`approve` through a version 1 proposal (A15.12 step 5) refuses, writing nothing, `proposal_unknown`
for an id with no row (A23.1), `proposal_not_in_write_namespace` when the proposal is kept in
another namespace than the one the call writes, as an approval through a proposal is written where
the proposal is kept, `proposal_digest_mismatch`, `proposal_closed`, and `type_published` when
another proposal for the type has published (A23.1).

### A23.8 Tests

- A group of operations whose acts share a change with their facts gives a version 1 whose steps
  require the asked fields and produce the others, a produced field stated by a document of the same
  change being `read`. Each requirement carries the field's value type and no places. `conform` of
  the candidate over the group's own operations counts no departure for those requirements.
- A fact about the operation gives a line with no slot. A fact about an identity the operation does
  not bind is in no line and is listed with its field, kind and count.
- Step X produces f as `stated` and step Y's form asks f, in a group whose trace leaves X and Y
  unordered: the candidate leaves X's product of f out, lists it as `order_not_observed`, keeps Y's
  requirement, and `define`'s compile takes the two steps unordered. The same with the trace placing
  Y before X: the same product is left out and `define`'s compile refuses no cycle, where with the
  product kept it refuses `derived_cycle`. The control, where a requiring line of Y's document type
  names X's so the trace places X before Y, keeps the product.
- A line that one operation of the group lacks is not in the candidate and is listed with its count.
- Two acts of one act type on two document types are named by act type and document type; the
  control with one document type keeps the bare name.
- An element that appears twice is numbered by the elements before each, and two copies with the
  same elements before them by the elements after them. A slot named with `:` and steps named with
  `@` and `#` publish through `define` and its working graph write.
- A second version 1 proposal for a type is accepted while the first is open. After the first
  publishes, an approval of the second refuses `type_published` and writes no approval row.
- A proposal made again with the same type, goal, trace key, mode, candidate digest and set counted
  is refused `proposal_repeated` while the first is open and after it is rejected; after a
  withdrawal it is accepted.
- An act whose `by` names the caller's slot is placed on the step whose slot carries that binding's
  role and qualifier; the measure over all N counts no departure for the group's operations.
- Each refusal of A23.7 is given, and nothing is written: no kg proposal, no row, no ProposalCreated
  event and no definition.
- A field two operations spell in two cases gives one line, under its folded name.
- A kg proposal whose row is not written is withdrawn and the call fails; the same call then
  proposes. A rejection kg's cleanup archives still refuses the same set counted; a withdrawal is
  still listed after a cleanup and is made again; a withdrawal kg lists nowhere is read as a
  withdrawal from kg's event log and is made again.
- The proposal's change set, read back from kg, holds the candidate document and the sources the
  reply gave, and a digest equal to one computed apart from the pack over the candidate's canonical
  form; `contract` over the proposal gives the parts of that document.
- Step 5: a crash between the publishing transaction and the settling review, simulated by
  stopping before the review, leaves the version published and the kg proposal open; `approve` again
  settles it, derives the working graph again and writes no second version. A kg `review` that
  approves first applies the note and publishes nothing, and `approve` then publishes; after kg's
  cleanup archives that applied proposal it is still not closed and `approve` publishes, while a
  rejection the cleanup archives stays `proposal_closed`. A withdrawn
  proposal is refused as `proposal_closed`, and the type's working graph holds no node of it. A
  rejection that lands after the publishing transaction and before the settling review leaves the
  version published; `approve` answers with it, writes no row and sends no review, and its sources
  are still read from the change set. Two approvals completing one proposal at once publish it
  once: the other answers with the version, writing no row, with `approved` true. A kg proposal
  made by hand with the note `propose` writes, or with a malformed note, is refused
  `proposal_unknown` by `contract` and `approve`. A contract through a proposal lists the approvals
  of the namespace the proposal is kept in, before it publishes and after.

## Amendment 24 (2026-12-08): what `list` and `get` read

**Status**: Accepted 2026-12-08 (#7593). It does not change the status of the base ADR.

Serves #7235. A15.5 names `list`'s filters and the header `list` and `get` return. This amendment
says what each filter reads, what the header holds where A15.5 leaves it open, and how a page is
cut. It is numbered after Amendment 23, which step 4's pull request carries.

### A24.1 The header

`get` returns one header and `list` a page of them. A header is
`{operation_id, namespace, type, parent, opened_at, goals, latest}`:

- `namespace` is the namespace the operation is written in. `list` reads every namespace the call
  reads, so the header names it; A15.5's list of fields did not.
- `type` is null for an operation opened with no type, else `{namespace, id, version, digest}` as
  `open` returns it.
- `opened_at` is the time `open` stated (A15.1), else the time it was recorded.
- `goals` are the terms of the operation's goal records, those `open` was given and those a `goal`
  item added, in sequence, each once.
- `latest` is the latest observation in section 9's order (observed time, then sequence) that no
  record supersedes, whatever it is about, as `{word, means, observed_at}`, or null when the
  operation holds none. On an operation opened with no type, `means` is what the newest word list
  of the operation's namespace says the word means when the call is made: `reached`, `abandoned`,
  `sent_back` or `none`, and null when that list does not hold the word. A type's status words carry
  no meaning (section 6), so on a typed operation `means` is null. A later word list that gives a
  word another meaning changes what `list` and `get` say of an observation recorded before it; the
  word recorded does not change.

`get(id)` answers an id held by no operation, and one held by an operation in a namespace the call
does not read, with the same not found, as every read of one operation does.

### A24.2 What each filter reads

Every filter given must hold.

- `goal`: a goal record of that term.
- `opened_from` and `opened_to`, RFC 3339 times: `opened_from` <= `opened_at` < `opened_to`. An
  `opened_from` that is not earlier than `opened_to` is invalid input.
- `typed`: `true` selects operations opened with a type, `false` those opened with none.
- `identity`, `{kind, key}`: a binding record whose identity has that kind and key and that no
  record supersedes (`supersedes_sequence`, which only `import_records` writes). A fact or an
  observation about the identity does not select the operation.
- `trace`, with `voided`: the operations whose trace under `voided` (default `keep`) has that key.
  An operation `trace` refuses has no key, so none selects it. A key taken under the other mode
  selects nothing (A15.4), so a wrong mode gives an empty page rather than a refusal. `voided`
  without `trace` is invalid input.

A15.5's order of precedence is kept this way: the filters the store answers from its rows, `goal`,
the opened range, `typed` and `identity`, are applied in its query, and `trace`, which needs each
operation traced, after it. The store holds no index on `(namespace, opened_at)` and this amendment
adds none: `list` reads one namespace's operations in that order as `traces` does, and an index
waits for a measured need.

### A24.3 Pages

`page` is `{size?, after?}`. `size` runs from 1 to 200, default 50. Headers come in order of
`opened_at`, then `operation_id`. The reply is `{headers, next}`. `next` is null when no operation
past the page is left to read; otherwise it names the place the page ended, and `after` takes it to
read the next page. `next` names a place and not the filters: the same `after` under other filters
continues from the same place under those. `after` is read by its form, the opened time in
microseconds, `:` and an operation id: an `after` not of that form is invalid input, and one of that
form that `list` did not return reads from the place it names.

With `trace`, one page traces at most 10,000 operations, the cap `traces` reads under (A20.6). A
page that reaches that many before it holds `size` headers ends there with a `next`, so a page may
hold fewer headers than `size`, or none, and still give a `next`.

`open` takes a stated time, so an operation opened after a walk began may sort before the place the
walk has reached, and that walk does not reach it. A read of the range again from the start finds
it.

### A24.4 What they write

Nothing. The gate classifies both as reads.

### A24.5 Tests

- `get` on an operation opened with no type gives its goals in sequence, each once, its parent, its
  stated `opened_at`, and `latest` with the meaning the word list gives, and `list` gives the same
  header; on a typed operation `type` names the pinned version and `means` is null; an unknown id
  and an operation in a namespace the call does not read get the same not found, and `list` does
  not reach the second.
- `latest` is the observation observed last though it was recorded first; a newer word list that
  gives the word another meaning changes `means`, and one that drops the word gives null.
- `list` with each filter alone and with two together selects the operations the filter names; an
  identity bound only by a binding record that a later record supersedes is not selected, with a
  control imported the same way in which that record supersedes nothing.
- Pages of 2 over 5 operations, two of them opened at one time and split by the first page's end,
  give 2, 2 and 1 headers and then a null `next`, together the one-page list in its order; a
  `size` of 0 or 201, an `after` not of `next`'s form, an unknown `page` member, an
  `opened_from` not earlier than `opened_to` and `voided` without `trace` are invalid input.
- `trace` with a key from `traces` selects that group's operations, also one header a page past an
  operation of another key; the same key under the other mode selects none.

## Amendment 25 (2026-12-08): who holds an approving role

**Status**: Accepted 2026-12-09 (#7595). It does not change the status of the base ADR.

Serves #7237 point 11:

> **How an approval is written, and by whom for a version 1.** Section 11 defines the approval
> record and no verb writes one. Proposed: `operation.approve(type, version, part, part_digest)`
> writes one approval of one part. A type declares the roles that may approve each part; a version
> 1 built from traces declares none, so `operation.propose` takes them for that version. The
> approval record is built whole, as section 11 has it. The contract's vocabulary rendering and the
> list of disagreeing sources come later. A version not yet published is approved through its
> proposal: `approve` takes the id `propose` returned.

Section 11 stores a role on every approval row, A15.7 refuses an actor whose role the version does
not allow for the part, and A21.3 reads each row's role against the version's `approvers`. None of
them says how the pack knows which role a caller holds. A call carries an actor and the namespaces
it writes and reads, and no role, and the names in `approvers` are names a type chooses. This
amendment says where a caller's role is read from. The question is on #7237, with this answer
proposed. The issue does not ask for an approver list, so this amendment stays Proposed, and step 5
does not merge, until that question is answered.

### A25.1 The approver list

`define` takes a third namespace list beside the goal list and the word list (A15.2), one per
namespace and versioned as a source order is:

- `approver_list: {version, approvers: [{actor, roles: [...]}]}`. `actor` is an actor id as a
  call's token carries it. `roles` are the roles that actor holds in the namespace, each a name as
  a role in `approvers` is. A list that names one actor twice is refused `invalid_document`. An empty
  `approvers` is a list that gives no actor a role.

The same version loaded again with the same content is reported as already published, and a
different list under a held version is refused `version_conflict`, as for the other lists. The
newest version is the list in force. An earlier version is kept and nothing in this amendment reads
it.

Whoever may call `define` in a namespace may load its approver list, and so may give any actor any
role there, itself included. The pack adds no check of its own: who may call `define` is the gate's
to decide. The author rule (A21.3) still keeps an actor from approving a version it wrote, so a
namespace worked by one actor still needs a second actor to publish a version 1.

The list is kept in a table of its own. The namespace list table checks its list name against the
goal list and the word list, and a store that has created that table keeps its check.

### A25.2 What `approve` reads

`operation.approve` takes `role`, the role the caller approves in. `role` is required, and an
`approve` without it is invalid input. At the call it reads the newest approver list of the
namespace it writes, which is the namespace the approval row belongs to (A15.7), and refuses,
writing nothing:

- `no_approvers_listed` when that namespace publishes no approver list, or its newest list gives no
  actor a role;
- `role_not_held` when the newest list does not give the caller's actor that role;
- `role_not_allowed` when the roles A21.1 and A21.3 read for the part, from the version or from the
  proposal, do not include that role;
- `approver_is_author` as A21.3 says.

They are checked in that order, after the refusals of the proposal and of the part (A15.7, A23.7).
The row keeps the role given, the one the list gave the caller at the call.

### A25.3 A row after the list changes

Whether a row counts is read as A21.3 says, from the row's role, the version's `approvers` and the
version's author. The approver list is not read again. A row whose actor a later list no longer
gives that role still counts wherever its digest matches, its role is allowed and its actor is not
the author, and `contract` gives it under `approvals` as any other. Taking a role away stops that
actor approving from then on and leaves its earlier approvals standing. Withdrawing an approval is
outside A21.3 and outside this amendment.

### A25.4 Tests

- With no approver list in the namespace, and with a newest list whose `approvers` is empty, every
  `approve` is refused `no_approvers_listed` and nothing is written; the control, with the caller
  listed in an allowed role, is accepted.
- A caller the newest list does not give the role is refused `role_not_held`, and a caller it gives
  a role the part does not allow is refused `role_not_allowed`; nothing is written in either.
- The row keeps the role given. A later list that drops the actor's role leaves that row counted:
  `contract` gives it under `approvals` and the part reads approved. The same actor's next
  `approve` in that role is refused `role_not_held`.
- The same list version loaded again is reported already published, another list under that
  version is refused `version_conflict`, and a newer version is the one `approve` reads.
- The version's author, listed in an allowed role, is refused `approver_is_author`.
- An `approve` without `role` is invalid input, and nothing is written.

### A25.5 `contract` as a declared verb

A15.8 has `contract`, `approve` and `propose` look types and proposals up as `conform` does, in the
namespaces the call reads, and #7237 point 7 needs the namespace that approves to read a type
published in another namespace and to list its own approvals of it. Declaring `approve` alone
(A15.7) leaves the second half out: an undeclared `contract` called with a namespace named reads
that namespace alone, so a caller naming an office finds no type of the types namespace and cannot
list the office's approvals of it.

`operation.contract` is a declared verb under ADR-007. Called with a namespace named, it looks the
type or the proposal up in that namespace and the caller's default read set. For a published type it
lists the approvals of the namespace named. For a proposal it lists the approvals of the namespace
the proposal is kept in, where every approval through it is written (A23.7), whichever namespace
the call names. `approvals_namespace` names the namespace listed. It writes nothing. The limit of
#7237 point 10 holds: the declaration gives no caller a read it did not have, and a type in a
namespace outside the default read set is refused as not found, as before.

Tests:

- A caller naming the office, whose default read set holds the types namespace, reads a type of
  that namespace through `contract` and sees the office's approvals of it.
- A caller naming the office reads a proposal kept in the types namespace through `contract` and sees
  the types namespace's approvals of it; its `approve` through that proposal is refused
  `proposal_not_in_write_namespace`, and nothing is written.
- A caller naming the office whose default read set does not hold the types namespace is refused
  `type_not_found`, as before, and the refusal names nothing of the types namespace.
- ADR-007's arms (i), (iii) with no row written, (v), (viii) and (x) are run for `contract`. Arms
  (vi) and (ix) have no subject, as `contract` appends to no operation and writes nothing, and (vii)
  has none, as what it dispatches names its namespace. Arm (iv) waits as for the other declared
  verbs.

## Amendment 26 (2026-12-09): what conform reads an act against

**Status**: Accepted 2026-12-09 (#7597). It does not change the status of the base ADR.

Serves #7237 point 6, A15.12 step 6: `operation.conform` over one operation (A15.8). It adds one
parameter, declares the verb under ADR-007, and says what A3.6 and A23.6 leave open when an act is
read against a version other than the one its operation pins.

### A26.1 `type_namespace`

`conform` takes `type_namespace` beside `type` and `version`, as `contract` does: it narrows the
lookup to one namespace the call reads. Without it a type that two namespaces the call reads publish
is refused `ambiguous_type`, whose message tells the caller to name one as `type_namespace`. It is
not given with `proposal`, and is invalid input there.

`operation.conform` is a declared verb under ADR-007, as `contract` is. An operation cannot live in
a type's namespace (`instance_in_type_namespace`), so the operation and the type or proposal it is
read against are in two namespaces by construction, and an undeclared `conform` called with a
namespace named could never read both. Called with a namespace named, it reads the operation there
and looks the type or the proposal up in that namespace and the caller's default read set. A15.8's
rule still bounds the lookup: a type or proposal outside what the call reads is refused as `open`
refuses it, naming nothing of it. It writes nothing.

### A26.2 The slot an act is read on

Against the version its operation pins, an act is read on the steps it was recorded on, whether
the version is named or not. Its order is checked against the variant its recorded steps were placed
under, the one the selection gave over the records before it, even where the selection has since
changed. The variant is the one the records observed before the act select, in observed
order, so a record backdated before the act can change it. Against any other version, A23.6 reads an act's `by` as the role and qualifier of its slot:
the binding's on an operation opened with no type, the slot's own on a typed one. A version may hold
two slots that carry one role and qualifier, since `define` refuses only
two that also share a kind. A3.6 as written then fits the act on the steps of both.

That gives a wrong answer on a real shape. A version has slots `signer` (kind person, role
applicant) and `signer_org` (kind organisation, role applicant), and each performs a step of act
type `sign`. An operation whose slot binds a person as applicant records one `sign` act. Read by
A3.6 as written, both steps are done, and the organisation's step is done by a person.

So where more than one slot of the version carries the role and qualifier, the act is read on the
one whose kind is the kind of the identity bound in the act's slot (on a typed operation, its slot's
kind, else its binding's). Where no slot carries them, or the kind chooses none, the act fits no
step. A binding is read in the slot the same choice gives. Qualifiers are compared folded, as
`define` compares them. An act that gave `role` alone (A23.6, third sentence) is read the same way
with no qualifier: on the slot carrying that role and none, the kind of the act's identity choosing
between two.

On an operation opened with no type, an act naming a slot uses the choice shared by the bindings
of its identity, or by all the slot's bindings if it names no identity; if they do not all choose
the same slot, or there is no choice, it fits no step. Where a typed slot has no kind, the same
binding rule applies if its role and qualifier alone do not choose a slot.

The measure of A15.6 reads acts the same way, so a proposal's measure and `conform` of its
candidate agree. A version 1 has one slot per role and qualifier, so the kind never chooses there.
Two things change in that measure: an act that gave its role alone, which before fitted a slot
carrying the role with any qualifier, and an act whose slot no slot of the version carries, whose
`by` before kept the operation's own slot name.

### A26.3 What a read reports where `record` refuses

A read refuses no act. An act that fits no step, or whose every fitting step has an activating
condition, which `record` would refuse as `act_unplaced` or `act_ambiguous`, is the departure
`unplaced_act`: it is on no step.

### A26.4 The population form

Section 12's `conform` over a population (departures with counts, largest first, and no instance
content) is not part of step 6, which reads one operation and gives its counts. It stays with the
rest of item 8, which A15.12 orders after the untyped frontier and the rest of item 6.

Tests:

- An operation read against the version it pins, named or not, lists an act done before a step it
  comes after as `before_precondition`, and writes no row.
- An operation opened with no type and named alone is invalid input, as are `version` without
  `type`, `type` without `version`, and `type_namespace` without `type` or with `proposal`.
- Against the version above, a person's act is read on `signer` and an organisation's on
  `signer_org`, the other step missing in each; an act of a slot bound to a kind neither carries is
  `unplaced_act`.
- An act that gave its role alone is `unplaced_act` against a version whose only slot of the role
  has a qualifier, and is placed against one whose slot has none.
- An act whose only fitting step has an activating condition is `unplaced_act`.
- `conform` over a proposal gives the departures its measure gave for the operation, and the same
  over the version published from it, marked `published_from_proposal`.
- Declared under ADR-007: a call naming the office reads its operation against a type of the types
  namespace, writes nothing, and the Gate is told the call is declared; a caller whose default read
  set lacks the types namespace is refused the type and the proposal and shown nothing of either; a
  Gate refusing declared requests refuses the call; a type that two namespaces of the read set
  publish is `ambiguous_type`.

## Amendment 27 (2026-12-09): the typing record

**Status**: Accepted 2026-12-09 (#7637). It does not change the status of the base ADR.

Serves A15.12's order after step 6: the typing record of A15.9. A15.9 says what the record does.
This amendment says what the item carries, what `record` checks, and how each read and each later
write takes the records written before it.

### A27.1 The item

`{kind: typing, key, observed_at?, type, version, type_namespace?}`, alone in its call: a typing
item beside any other item is refused `typing_not_alone`, so no other record shares its change
group. `record` resolves the version as `contract` does, `type_namespace` narrowing the lookup to
one namespace the call reads, and stores `{namespace, type, version, digest}` of the version it
found. The version must be approved in the namespace the operation is written in, every part
counting as A21.3 and A25 count it there (`type_not_approved`). A version published in that
namespace is refused `instance_in_type_namespace`, as `open` refuses one.

An operation holds at most one typing record. A second, under another key, is refused
`operation_typed`, as is one on an operation opened with a type, before the version it names is
looked up, so an unpublished or unapproved version is refused the same way. The same key with the
same item is a replay, as for any item: on an operation already typed it is read from the typing
record the operation holds and not looked up again, so it replays when a lookup would now find
another version or two; the same key naming another type, version or namespace is
`caller_key_conflict`. The write checks, inside its unit, that the operation holds no typing
record, so of two calls racing to type one operation one writes and the other is refused.

The kind check of the records table has admitted `typing` since 0.25.0, so no table is rebuilt.

### A27.2 Reads

An operation with a typing record is typed for every read: `frontier`, `check`, `trace`,
`conform`, the `typed` filter of `list` and `traces`, and `resolve`, which refuses it
`operation_typed`. The typing record itself is in none of them. The header `get` and `list` give
names the bound version as `type`, with `typed_by`, the sequence of the typing record: the
operation row keeps the operation as opened, and the header says where its type came from. The operation is typed whatever
`as_of` and `basis` a read takes: a read as of a time before the typing record reads it on the bound
version too, so the record's `observed_at` changes no read's type. Before and after are the order
records were written in. The records after it are read as a typed operation's are.
The records before it are read on the bound version as A26.2 reads an operation opened with no type
against a version:

- A binding is read in the slot of the version that carries its role and qualifier, the bound
  identity's kind choosing between two. A binding no slot carries is left out of `frontier` and
  `check`.
- An observation is kept when its word is a status word of the version, without its `about`.
  Any other observation is left out of `frontier` and `check`.
- An act is placed by A3.6's fit rule on the records written before it, read as this list reads
  them, in the order they were written, as a write places an act on the records already held. A
  record written after the typing record is none of them, however early it was observed. One that
  fits no step, or whose every fitting step has an activating condition, is left out of `frontier`
  and `check`, and `conform` lists it as `unplaced_act` (A26.3).
- Facts, documents and goals are read as recorded.

`trace` reads an act before the typing record as an act of an operation opened with no type (its
`act_type` and role) and an act after it from its steps' step types.

`conform` with no version named reads the bound version, and that version is pinned: the records
after the typing record keep the steps they were recorded on. The typing record is not counted
against the 4096 records `conform` reads at most.

### A27.3 Writes after it

From the typing record on, `record` takes a typed operation's items: an act names its step or is
placed by act type, a binding names a slot of the version and gives no role. A binding written
before the typing record counts as bound to the slot it is read in, so an act of a step asked of
that slot is not refused `act_slot_unbound`.

An item whose key the operation already holds is a retry, typing record and earlier records
included: the write replays it, or refuses it `caller_key_conflict` when it is another item, and
it is not checked again against the type the operation took since it was written. A call that read
the operation with no type is refused `operation_typed` in its unit, with nothing written, when a
typing record was written after its read: its items were checked as an untyped operation's.

### A27.4 `conform` with a proposal

`type` and `version` given beside `proposal` are invalid input, as `type_namespace` is (A26.1): a
proposal names its version, and a call that names two versions is refused rather than read against
one of them. `conform` refused them before this amendment; it records that rule and adds no
refusal.

### A27.5 Not covered

- `export_records` with `type` selects the operations that pin the type when opened. An operation
  typed by a typing record is exported by `ids`, its typing record among its records.

### A27.6 Import

`import_records` checks a typing record as `record` checks the item, against the namespace the
call writes, and writes nothing when it refuses. The version it names is checked as an operation's
opened type is (A10.5): published in a namespace the call reads (`definition_missing`), at the
digest the record holds (`definition_mismatch`), and not in the namespace the call writes
(`instance_in_type_namespace`). It must be approved in the namespace the call writes
(`type_not_approved`), since an approval counts only where it is written: a version approved
where the operation was exported from is not approved where it is imported. An operation opened
with a type that holds a typing record, and an operation holding two, are `operation_typed`. The
other records of the document are checked as A10.5 says, against no type.

A document with more than one fault is answered by the first of these that applies, so it gives
one code every time: `operation_typed`, for any operation of the document, before anything else
of it; then `instance_in_type_namespace` for any operation while the namespace the call writes
publishes types (A10.5); then the pin of each operation in document order, its opened type or
its typing record (an operation has at most one once `operation_typed` has passed), checked for
`instance_in_type_namespace`, then `definition_missing`, then `definition_mismatch`; then
`type_not_approved`, in document order. For one version this is the order A10.5 already checks an
opened type in, so the two pins answer alike; it differs from `record` in one place, which looks
the version up before it compares namespaces, and a version both missing and named in the
namespace written is `instance_in_type_namespace` here. One refusal writes nothing of any
operation of the document.

Tests:

- An operation opened with no type, holding a clerk's binding and an act, takes a typing record of
  an approved version; the same item again is a replay. `frontier` gives the earlier act's step
  done; `list` gives the operation as typed and no longer as opened with no type, and the header
  `get` and `list` give names the bound version with `typed_by`.
- After it, an act naming its step is recorded with no new binding, and a binding giving a role is
  refused; `conform` with no version named reads the bound version, pinned, with no
  `unplaced_act`; `trace` gives both acts.
- An earlier act of an act type no step of the version has is `unplaced_act` in `conform`, and the
  other earlier act's step is done.
- A version not approved in the operation's namespace is `type_not_approved`; a typing item beside
  an act is `typing_not_alone`; a second typing record under another key, and one on an operation
  opened with a type, are `operation_typed`.
- `conform` with `proposal` and `type`, or `proposal` and `version`, is invalid input.
- Earlier items retried after the typing record, a role-giving binding and an act by act type,
  are replayed; another item under one of their keys is `caller_key_conflict`.
- A write that read the operation with no type, when a typing record lands before its unit opens,
  is `operation_typed` with nothing written, and `frontier` reads as before it.
- On a type with a variant selected by `prepare` done, an earlier act of the variant's step is not
  placed on an act of `prepare` written after the typing record and observed before it.
- A second typing key naming an unpublished version, or a type nobody publishes, is
  `operation_typed`; the typing record retried after the office publishes a version of the same
  name replays, and its key naming another version is `caller_key_conflict`.
- `conform` reads 4096 records and the typing record; one record more is refused.
- An operation typed by a typing record, exported and imported into a store whose office has not
  approved the version, is `type_not_approved`; the record with another digest is
  `definition_mismatch`; with a second typing record, or on an operation opened with a type, it is
  `operation_typed`. Imported into the namespace that publishes the type, it is
  `instance_in_type_namespace`, and with a second typing record `operation_typed`. Its typing
  record naming a type nobody publishes, ahead of an operation opened with a type at another
  digest, is `definition_missing`, and behind it `definition_mismatch`. Once the office approves
  the version, a document holding that operation and a second whose typing record has another
  digest is `definition_mismatch` and writes neither; the two as exported are then written, and
  `frontier` reads the first against the bound version.

## Amendment 28 (2026-12-09): the identity that produced a rule's observation

**Status**: Proposed. It does not change the status of the base ADR.

An observation item of `operation.record` may carry `by: {kind, key}` naming the identity that
produced the observation, as asserted by the caller recording it. Both `kind` and `key` are
required. This identity is stored on the observation and is not derived from the recording actor;
its existing `identity` names the subject, and `producer` remains free text. `recorded_by`
continues to identify the actor whose call wrote the record (A11.1).

An observation term may name a producer slot: `{observation: {word, slot?, by?}}`. `slot`
continues to name the subject; `by` names a declared slot of the operation type. A term with
`by` holds only when the observation carries `by` and that identity's reference equals the
identity bound to the slot when the frontier is read. An identity bound after the observation
was recorded therefore satisfies the term. The producer is matched on `kind` and `key` as a pair.
An observation without `by`, or an unbound slot,
cannot meet it. A repeating `by` slot is permitted when it is the slot the step or requirement
is asked per; it then names that unit's identity. An unknown `by` slot is refused by `define` as
`unknown_slot`, naming the field.

A term without `by` continues to accept a matching observation regardless of producer identity.
Omitting `by` adds no member to a compiled term, so the bytes and digest of a previously stored
type remain unchanged. A hold can use an `unless` term with `by` naming its owner's slot. An
observation whose asserted `by` names another identity does not lift the hold; one whose `by`
names the bound owner does. The same restriction applies in `when`, named conditions and other
uses of an observation term.

An observation recorded before a typing record keeps its `by`: reading the operation as typed drops only
what the observation is about (A27.2). A release recorded while the operation was untyped with `by`
asserting the owner therefore lifts a hold restricted to the owner's slot once the operation is typed.

## Amendment 29 (2026-12-09): trace element bound

**Status**: Proposed 2026-12-09. It does not change the status of the base ADR.

A trace orders at most 1024 elements; a larger trace is refused as `trace_too_many_elements`, naming the count and the bound.
The trace element bound is the one exception to A20.6's statement that an operation the token reads gives `trace` no other reason to refuse.
The bound is on the elements a trace would hold, counted before any is built. The records of the
operation are still read to count them. The bound limits the ordering work and the number of
elements in the reply, not the read of a long history of facts, nor the field names beside each
element or the left_out list.

## Amendment 30 (2026-12-09): boolean and list fields

**Status**: Proposed 2026-12-09. It does not change the status of the base ADR.

The requirement type equality in A2.2 includes the `boolean` and `list` form field types. A
step can require a boolean field as `boolean` and a list field as `list`. A declared fact for
those fields can take JSON types `boolean` and `array` respectively. As in A4.1, the declared
JSON type is checked against the recorded value and is not checked against the form field type
at definition time. The behavior of the five earlier field types is unchanged.

## Amendment 31 (2026-12-09): recovery of a published proposal keeps the approver checks

**Status**: Accepted 2026-12-09 (#7595). It does not change the status of the base ADR.

An `operation.approve` that finds a version already published from its proposal must pass the
checks in A21.3 and A25.2 before it may return the published version, derive the working graph
again, or send the settling review.

Tests: on a proposal already published, an `approve` by its proposer, by an actor the newest list
does not give the role, and in a role the part does not allow is refused as before publication,
with no row written, no working graph write and no settling review; an `approve` by a listed actor
in an allowed role still returns the published version.

## Amendment 32 (2026-12-09): a frontier and check without a type

**Status**: Accepted 2026-12-09 (#7623). It does not change the status of the base ADR. This amendment serves #7236. It defines a read of recorded work opened without a type. It changes no stored operation, Forms record, definition, digest or schema.

### A32.1 Accepted baseline

A15.10 remains accepted unchanged, including requiring-line traversal to any depth and a depth on each item. Its text is:

> After the chain. `frontier` on an untyped operation reads the forms its document records name (by
> `form`, or every form of the type when none is named) and the forms the call names. For each it
> gives `value_missing` and `document_missing` as A8.3 and Amendment 12 give them, with the
> operation's facts as answers, from the revision loaded last. A missing document's supplier is its
> issuer class, with the identity bound under a role that carries it when there is one. Several
> document types that state a missing field come in the namespace's `source_order`, then those it
> does not list, in name order, as A1.4 point 3 orders places, and the frontier names the
> `source_order` version it read. From each document type it adds, it follows that type's requiring
> lines, read exactly as A8.3 reads a line under a step, to any depth, with a visited guard, and each
> item gives the depth it was reached at. The typed frontier is unchanged: a type that wants the
> second hop names an issue step on that document type (A8.3, A14.1).

A15.11 governs current form revisions. This amendment supplies the following decisions for those reads; it does not amend the quoted text.

### A32.2 Scope and history

`operation.frontier` and `operation.check` accept an operation opened without a type. Typed operations retain their existing behavior for existing inputs. Neither read changes operation or Forms domain records; normal read-dispatch audit records may be written. A goal names no form.

The frontier's initial forms are the union of forms named by applying document records and forms named in the call. For a document type with any applying document that names no form, the initial set contains every form of that type. Multiple named forms are a union. A document's stored form and revision remain historical content; they do not pin the Forms revision read.

`operation.frontier` takes optional `forms`, an array of form IDs. Omission or an empty array adds no roots. It refuses `forms` on a typed frontier as `invalid_input`. A member is a form ID, not a `form_id@revision` selector; invalid members and revision selectors are refused as `invalid_input`, naming the member. `forms.subjects(form=...)` resolves the current revision in the operation's namespace, as the caller. An absent form gives the Forms read's refusal; a denied or malformed Forms response is an error.

As in section 9, observed basis applies records observed at or before `as_of` in observed-time, sequence order; recorded basis applies records recorded at or before it in sequence order. Without `as_of`, the cut is the read time and the reply's `as_of` is null. Equal observed times use sequence. An in-cut observation that sends back a document makes that document ineligible to satisfy or wait on a requiring line; its record still contributes its named form as a root. An observation outside the cut has no effect on it. Frontier has no `voided` parameter.

The cut selects operation records. Forms are read at the time of the read, not at the operation cutoff. The current revision is the one with greatest stored creation time, ties broken by the greater revision string in byte order, with an absent revision below a present one (A15.11). A current revision that dropped a line does not fall back to an older revision. A failed current-revision read is an error.

### A32.3 Forms, values and suppliers

Each form is checked at its current revision in the operation namespace under the caller's identity. `forms.check` decides which lines its rules ask and supplies the missing findings and requiring lines. Required, `at_least_one_row` and `one_of` lines, optional and unstated lines, rule-excluded lines, and waiting lines follow A12 and A13. An unmet `one_of` group gives one `document_missing` item per group and subject, with its alternative member types in printed order; one qualifying member meets that subject’s group. Each member remains an alternative during traversal.

Applying bindings supply slot, identity kind, role and qualifier to A15.3's untyped subject resolution. Each untyped slot repeats. A subject matching entries of different slot names remains unresolved; no type-level decision is read or made. Binding order under the selected basis supplies rows. The latest applying fact for a field and bound identity answers that identity's row; an operation-wide fact answers a line about no subject, not each subject's line.

Each asked missing value gives `value_missing` with `field`, `line` (`form`, current `revision`, `items`, `necessity`, and applicable `row`, `group` and `state`), `subject`, resolved `slot`, applicable `identity`, `steps: []`, and `supplier`. It omits the type-specific `fact_declared` member. The supplier is the slot and applicable identity of `known_to`, otherwise `filled_by`; an unresolved supplier subject is `{subject}`, and a line with neither has null supplier.

A missing `one_of` value group is one item per Forms group, even when its printed alternatives name different subjects; its top-level `field` is null and its `subject` is the shared subject when every alternative has one in common, else null. Its `alternatives` are in printed order and each names its own subject, nullable field and value, supplier, printed-line provenance, `places` and `stated_in_part`. A value-only printed item has `field: null`; the field is not inferred from the value's wording. An answer to any member satisfies the group. If every alternative waits on its subject, the group gives no item and is counted once by the first printed reason. If any alternative is eligible, the item retains every alternative, gives no waiting count and is grouped only under eligible suppliers. Each alternative gives `waiting: null` when eligible, otherwise `{reason}` naming the corresponding `lines_waiting` reason. Top-level `slot` and `supplier` are null when the alternatives differ. Supplier groups are deduplicated after the `by` projection; `via` follows supplier because an untyped operation has no carrier.

The item also gives `places` and `stated_in_part` arrays, empty when there are none, in A1.4's existing place and part shapes. They carry the available form, current revision and subject provenance; the current stating read supplies no exact printed-line identifier. Places whose document types occur in the operation namespace's `source_order` come first in that order; unlisted types follow in name order. A broader field's stating line appears in `stated_in_part`, ordered first by parent depth (nearest first), then by source order within each depth. The reply names the source-order version and every current form revision consulted, including one that dropped a former place. Source order ranks alternatives; it does not require all of them.

An asked requiring line with no applying, eligible document of its required type gives `document_missing` in the typed line or group shape, with `steps: []` and the required type's issuer class as supplier. An absent role-to-issuer mapping supplies no identity and does not suppress this item.

A present, eligible untyped document of the required type cannot yet be checked against a role carrying its issuer class: untyped bindings do not store that mapping. The line is counted under `lines_waiting.issuer_unresolved`; it is neither met nor `document_missing`, and its type is not recursed from that line. The top-level `issuer_unresolved` array has one entry per such present document and affected line, carrying `sequence`, `issued_by`, `recorded_by`, the required `issuer_class`, and the form, revision, line, subject and group provenance, with authorized values only; `lines_waiting.issuer_unresolved` counts the affected lines or one-of groups. A one-of group with an unresolved present document waits rather than being reported missing. It is not described as `unattested` or as a wrong issuer. This behavior stands until a later amendment establishes the mapping and its plurality rules. A typed operation continues to use its declared slot `issuer_classes` and A11.3 unchanged.

### A32.4 Recursion, grouping and limits

Initial-form items have `depth: 0`. Each hop from an added document type to a type required by its current forms increases depth by one. At every depth, a type whose applying document records all name forms is read through those named forms alone, including forms named by returned records. If any applying record of the type names no form, or no record of the type applies, every current form of that type is read. The visited key is document type ID. A type added as `document_missing` is followed; a met or issuer-unresolved line adds no type to traverse. A single-line `document_missing` item is keyed by document type, requiring line and subject. A `one_of` item is keyed by group and subject and lists its member document types as alternatives; the traversal follows each member type separately without making them all required.

Every item carries its shortest `depth` and `paths`, the IDs of only its own incoming provenance edges. The reply carries one top-level `graph` of distinct edges. Each edge has an ID, a source naming a root form or parent item, a target naming a result item, and provenance naming the requiring line and alternative where applicable. Edge IDs are stable within one reply only. The sum of the lengths of top-level items' `paths` equals the number of graph edges; readers follow incoming edges backward to reconstruct routes. A later route to an already expanded type and a cycle-closing edge are retained without expanding that type again. The traversal has no default depth bound.

`group_by="supplier"` groups items by supplier, including one group per distinct supplier of a one-of group's eligible members. `by` groups by a resolved slot where present. `via` uses the non-carrier grouping because an untyped operation declares no carrier. Unresolved subjects are not assigned to the opener. Distinct kind/key identity pairs remain distinct even where their colon-joined text is equal.

The whole read accepts at most 1,000 explicit form IDs, assesses at most 1,000 distinct form revisions, visits at most 1,000 distinct document types, and retains at most 10,000 distinct provenance edges. Exceeding a limit refuses the whole read as `untyped_frontier_too_large`, naming the limit and observed count; no partial result is returned.

### A32.5 Reply and Forms uncertainty

The untyped reply gives `operation_id`, `namespace`, `type: null`, `parent`, `opened_by`, `opened_at`, `recorded_at`, `as_of`, `basis`, `records_applied`, `items`, `groups`, `graph`, line counters, `source_order`, and `form_revisions`. The `as_of` cut selects operation records; `form_revisions` identifies the Forms revisions read at the time of the call. `complete` and `outcome_step` are null, `steps` is empty, and `acts` is absent: no published outcome or type steps were assessed. This list is the canonical reply. Agent presentation applies its ADR-045 compaction: it drops null members (here `type`, `complete` and `outcome_step`) and empty strings and arrays below the top level, and keeps the top-level `items`, `groups`, `graph`, `steps` and `form_revisions` even when they are empty.

`assessment` gives `type: "not_assessed"` and `forms: "assessed"` only when the Forms checks have no unresolved or unchecked portions; otherwise it gives `forms: "incomplete"`. `forms_uncertainty` identifies affected forms and authorized counts and reasons for `rules_unchecked`, `constraints_unchecked`, `unresolved_answers`, and `unplaced_answers`, without exposing hidden answer values. An empty form set or item list does not establish completion. Missing required response members or malformed values are errors. Existing `lines_not_asked`, `lines_waiting` and `lines_not_owed` retain their A12 and A13 meanings, with `issuer_unresolved` added for the waiting case above.

### A32.6 Untyped check

`operation.check` reports `field_not_loaded` for each applying fact whose field the Forms pack does not hold, in selected history order, with `kind`, `field`, and the fact's key, sequence, observed time and recorder. It reads as the caller in the operation namespace. The field lookup reads `forms.neighbourhood`: its null result gives `field_not_loaded`, and a different node type gives the existing error naming the field. Permission denial, storage failure and malformed replies remain errors, not findings. In particular, a same-name form and field must not cause a false `field_not_loaded` finding.

The untyped reply gives `operation_id`, `namespace`, `type: null`, `as_of`, `basis`, `records_applied`, `findings`, and `type_checks: "not_assessed"`. The type's `fact_before_step` check is not assessed without a type. Empty findings do not establish conformance or completion. `operation.check` takes no `forms` parameter under this amendment.

### A32.7 Refusals and acceptance

Missing `operation`, invalid `as_of`, `basis`, `group_by` or `forms` give `invalid_input`. An absent operation and one outside the caller's visible namespaces give the same `not_found` refusal. A punctuation-only field whose name is shadowed by a non-field node, or an exact field lookup whose truncated candidates cannot determine a unique result, is refused as `untyped_frontier_field_unresolved`, naming the field and cause; a truncated refusal names the candidate count. A required document type not returned by Forms in the operation namespace gives `unknown_document_type`. Explicit missing forms retain the Forms refusal. Denials, malformed responses and storage errors are not converted to empty results or missing-field findings. `operation.bind`, `operation.trace`, `operation.traces`, and typed checks retain their existing admission and refusals.

Acceptance covers:

- Empty and goal-only work; named-only, record-named and unnamed-document form roots and their union; current revisions, including nonlexical load order, ties and a removed stating line.
- Required, optional, unstated, rule-disabled, waiting and one-of lines; distinct identities, binding rows and latest applying facts; source-order ranking and broader-field places, including a nearer unlisted parent ahead of a farther listed parent.
- Missing document with no role mapping; a present document reported as `issuer_unresolved` with its sequence, issuer, recorder and required issuer class, never as met or missing and never traversed from that line.
- Observed and recorded cutoff boundaries, including a future-observed record already recorded before the recorded cutoff; an in-cut sent-back document that neither satisfies nor waits, gives a missing item when no other eligible document exists, and still contributes its form root, and an out-of-cut return that has no effect.
- A three-or-more-hop chain, a late diamond reaching an already-expanded type, a cycle, multiple paths to one item, distinct subject and line provenance, a `one_of` group for each subject, a met or issuer-unresolved document, and one-of alternatives; mutation controls that remove the visited guard or require every alternative fail.
- Unknown and loaded fields, including a same-name form and field; denied and malformed Forms replies; incomplete Forms checks; absent versus hidden operations; typed regressions; and each whole-read limit at and over its boundary.

## Amendment 33 (2026-12-09): an outside system's history words

**Status**: Proposed 2026-12-09. It does not change the status of the base ADR.

Serves #6904. A1.5 ends by saying that an outside system's declaration maps its own
wording to an act type and a party class, or to a status word, and to nothing else. It does not say
how that mapping is declared, read or changed. This amendment says so. It adds no node kind and no
table, and it adds no rule to how `record` places an act.

### A33.1 The declaration

A system's declaration (A1.4 point 2: a `forms.load` document whose `document_type` is marked
`system: true`) may give `history_words`, a list of rows. Each row has `wording`, the text the
system prints in its history, and exactly one target:

- an act: `act_type` and `role`, where `role` is a role of the namespace's role list (A1.1), by
  name or alias. The role is the party class.
- a status word: `status_word`.

Two wordings are the same when they are equal after folding case and collapsing each run of white
space to one space, the folding A1.1 uses for qualifiers. Matching is that equality and nothing
looser.

### A33.2 What `forms.load` refuses

The load is refused whole, nothing of the declaration is written, and the refusal names every row
at fault:

- `history_words` on a document not marked as a system;
- a wording given twice, after folding;
- a row with both targets or with neither, and an act target that gives `act_type` without `role`
  or `role` without `act_type`;
- a role that is not in the role list.

The forms pack does not hold act types or status words: the operation pack loads those lists
(section 8). The forms pack keeps them as given. An act type or a status word the operation pack
does not know is refused where it is used, by `record`, as `record` refuses one today.

### A33.3 One wording, one target

A wording has one target. A system that prints one word for two different acts is not declared
with two rows: the caller tells the two apart before it records, and names the step. A wording the
declaration does not hold reads `unmapped`. The read never guesses and never returns the nearest
wording.

### A33.4 Revisions

The history words are part of the system's revision, as lines are part of a form's. A new revision
replaces the whole list for every later read, and the read names the revision it answered from.
Records already written do not move. An act recorded by act type keeps `placed: {act_type, by |
role}` as submitted (A3.6) and never held the wording, so a changed mapping changes no record and no
replay count.

### A33.5 The read

`forms.history_words(system, wording?)` reads the current revision of a system's declaration in the
namespaces the caller reads:

- with `wording`: the target and the system revision, or `unmapped` and the system revision;
- without `wording`: every row of the current revision in the order of its folded wording, and the
  system revision.

A name that is not a loaded system is refused as the forms pack refuses an unknown form. The read
writes nothing: it adds no row, log line or event payload that holds the wording asked for. A
mapped wording stays where A33.1 put it, in the declaration's own row, and the read makes no other
copy of it.

### A33.6 Who applies it

The caller reads the target, then submits the act to `record` by `act_type` and `role` (A3.6), or
records an observation with the status word (A3.1). `record` takes no wording and does not read the
declaration. After the mapping, an act is placed by A3.6 as written.

### A33.7 Tests

- A1.5's arm, entered through the mapping. The portal's declaration maps "signed, by the applicant
  side" to (sign, applicant). The read returns that target, and `record` with it places the act on
  the unconditional one of the two signing steps for that side and reports the choice.
- The same wording in other letter case and with doubled spaces returns the same target. A wording
  not declared returns `unmapped`. A declaration that gives one wording twice is refused, and
  nothing of it loads.
- A row with both targets, a row with neither, a role not in the role list, and `history_words` on
  a document not marked as a system are each refused, naming the row.
- A later revision that maps the wording to another act type: the read names the new revision and
  the new target, and an act recorded before it keeps its `placed`, its steps and the frontier it
  gave.
- For a mapped wording and for one not declared, the rows, log lines and event payloads that hold
  the wording asked for are the same after the read as before it: for the mapped wording, the
  declaration's row and nothing else.

## Amendment 34 (2026-12-09): entry by text

**Status**: Accepted 2026-12-10 (#7691). It does not change the status of the base ADR.

Serves section 15 of this record and is build order item 13: `enter` is still built last. It adds no
node kind, no table and no member to an operation type's published bytes.

It corrects two statements of section 15. Section 15 says a purpose leads to the operation types and
the forms that declare it. Operation types declare no purpose: purposes are a term list of the forms
pack (A1.1), and a form names the purposes it serves. So a purpose leads to the forms that name it,
and an operation type is reached through the forms it touches. Section 15 also says text resolves
to a purpose through its names in vocabularies. A purpose is a term, and a term's other names are
its aliases (A1.1): text resolves to a purpose through its name and its aliases.

### A34.1 What a type touches

A type touches a form when a step type that the type's current published version holds names the
form's document type in `document_type`, read at the form's current revision. `documents_required`
is a boolean on such a step and names no document type of its own, and the lines a form requires do
not widen the forms a type touches. A step that requires or produces a field a form states does not make its type touch that
form: a form that states a common field would make every type a candidate, and the rank would mean
nothing. A type whose steps name no document type touches no form, and `enter` does not return it.

### A34.2 The call

`operation.enter(text?, purpose?, limit?)` takes `text`, `purpose`, or both. A call with neither is
refused as `invalid_input`.

### A34.3 How a type becomes a candidate

Two ways, and no third:

- By purpose. The matched purposes are the one `purpose` names and any purpose whose name or alias
  (A1.1) equals `text`, compared after the folding of A33.1. A type is a candidate when it touches a
  form that names a matched purpose.
- By form. `text` is passed to `forms.resolve`. A type is a candidate when it touches a form that
  `forms.resolve` returns.

Text is not matched against type names, step names or descriptions, and this verb runs no embedding
search of its own.

### A34.4 Order

Candidates come in three groups, and each candidate is placed in the first group it meets:

1. reached through a form that names a matched purpose and that `forms.resolve` also returned for
   the text;
2. reached through a form that names a matched purpose;
3. reached through a form that `forms.resolve` returned.

Inside the first and third groups a candidate is ordered by the best position `forms.resolve` gave
any form that places it in its group. Inside the second group there is nothing to order by.

### A34.5 Ties

Each candidate carries a `rank`. Candidates the rules above cannot separate share one rank and are
listed in canonical name order, and the next candidate takes the next number. The reply never
presents a tie as an order: a caller that sees two candidates at rank 1 knows the graph did not
decide between them.

### A34.6 Why

Each candidate gives the type and the version read, its rank, and how it matched: each matched
purpose, and whether it was named by `purpose` or matched the text by its name or by an alias; and
each form `forms.resolve` returned that the type touches, with the position `forms.resolve` gave it.
It also gives every form the type touches, with the form's current revision and the document type
through which the type touches it.

### A34.7 Visibility

`enter` reads the type level only: operation types, purposes and forms in the namespaces the
caller's token reads, and the current published version of each type. `forms.resolve` is called as
the caller. `enter` never reads an operation, a record or a fact, so nothing private can rank or
appear. A type or form the caller cannot see is not counted, not hinted at and not in any total.

### A34.8 No match, and the limit

An empty candidate list, with what the text resolved to (`purposes` and `forms`, each possibly
empty), is a successful reply. Only a malformed call is an error, so "nothing fits" and "the read
failed" cannot be confused.

`limit` runs from 1 to 200, the cap on `operation.list`'s page size (A24.3), and defaults to 20. The reply never holds
more than `limit` candidates. The reply gives the
total number of candidates before the limit. When a tie group crosses the limit, the reply returns
the first members of that group in canonical name order up to the limit, and says so: the rank of
the cut group, its size, and how many of it were returned.

### A34.9 Nothing stored

The text is held in no row, log line or event payload. The audit event for the call carries the
verb and the counts. `enter` writes nothing, and the gate classifies it as a read.

### A34.10 Tests

- A purpose two types reach, each through a form that names it, with text equal to the purpose's
  alias: both are returned at rank 1 in name order, and each says the purpose matched by its alias.
- Text that `forms.resolve` answers with form A first and form B second, one type touching each:
  A's type is at rank 1 and B's type at rank 2.
- A type reached through a form that names the purpose and was also returned by `forms.resolve`
  ranks above a type reached through a form that names the purpose only.
- A type in a namespace the token cannot read is absent, and the total does not count it.
- Text that resolves to nothing gives an empty list and no error. A call with neither `text` nor
  `purpose` is refused.
- A type that only requires a field a form states, and names no document type, is not a candidate
  for text that resolves to that form.
- A tie group that crosses the limit is cut at the limit, the reply names the group's rank and size
  and how many of it were returned, and the total counts every candidate.
- After the call, a search of the event plane for the text finds nothing.

## Amendment 35 (2026-12-10): the issuer of a document on untyped work

**Status**: Accepted 2026-12-10 (#7648). It does not change the status of the base ADR. This amendment
replaces A32.3's issuer-unresolved rule for an operation opened without a type. ADR-223 Amendment 10
declares which issuer classes a Forms role carries. No operation record or payload changes.

### A35.1 The roles that carry a class

ADR-223 A10.1 owns the declaration rule: which roles carry a class, how a class is compared, and
which forms contribute to the classes a caller sees. This amendment reads that mapping as the caller,
through `forms.terms` in the operation's namespace, and does not restate it. For a frontier read,
current means A32.2's current revision, not the revision at the operation's history cutoff. A form
the caller cannot read is neither named nor counted in the reply, and a failed or malformed Forms
read is an error, not an empty mapping.

The eligible issuers for a class are the identities of applying bindings under any role carrying
that class. Identity equality is the kind and key of section 9; a label or optional entity id does
not change it. A binding's role is resolved as a Forms role under the existing term-name and alias
rules.

### A35.2 A requiring line and its supplier

For an asked requiring line whose document type has an issuer class that at least one readable role
carries, A11.3 applies using the eligible identities of all such roles. Any applying eligible document
of that type whose `issued_by` equals one of those identities meets the line. If none matches, the
line gives `document_missing`; its `unattested` lists each applying document of that type that does
not match, with `sequence`, `issued_by` and `recorded_by`, including a null `issued_by`; when there
is no such document, `unattested` is absent. A matched line gives no missing item or unattested
list. A later binding can make an earlier document meet the line without changing either record.
A11.3's limits apply unchanged: `issued_by` is the caller's statement of who issued the document,
and `recorded_by` names the actor who stated it, so a match is not proof that the issuer made it.

For a missing document whose class has readable carrying roles, the item's `supplier` is
`{issuer_class, roles}`, where `roles` lists each carrying role as `{role, identities}` in role name
order, one entry per role however many carry the class. `identities` holds the distinct applying
bound identities under that role, compared by kind and key and in binding order under the selected
history basis. A carrying role with no applying binding is listed with `identities: []`. An
identity bound under more than one carrying role is listed under each. `group_by="supplier"` puts
the item in one group per listed role; this does not choose one role or assert that all roles must
supply a document.

If no readable role carries the issuer class, any applying eligible document of that type meets the
line, as in A11.3's unmapped fallback. If none exists, the line gives `document_missing`, with the
issuer class as supplier. A document type with no issuer class likewise is met by any applying
eligible document of that type; without one it gives `document_missing`. Neither fallback asserts
that an issuer was checked against a binding.

### A35.3 Reporting an unmapped class

The untyped frontier gives a top-level `issuer_unmapped` array beside `issuer_unresolved`, including
when empty. For each asked requiring line whose document type has an issuer class that no readable
role carries, it gives one entry naming `issuer_class`, `document_type`, `form`, current `revision`,
`line`, and `subject` and `group` where present. It gives the entry whether an applying document
meets the line or the line is missing, so an answer met through the fallback can be distinguished
from one whose issuer was checked. A line with no issuer class gives no entry. The entry names only
readable provenance and does not disclose a hidden form or role. Agent presentation keeps the
top-level array when empty.

For the cases in A35.2 there is no remaining `issuer_unresolved` wait: a document is met or the
line gives `document_missing`. The canonical reply retains `issuer_unresolved: []` and
`lines_waiting.issuer_unresolved: 0` for those cases; Agent presentation may compact the empty
`issuer_unresolved` array under A32.5. A denied, failed or malformed Forms read is an error rather
than an unresolved entry. `issuer_unmapped` is added only to the untyped frontier. Untyped
`operation.check` assesses no document line: under A32 its findings are `field_not_loaded` alone,
with `type_checks: "not_assessed"`, so it has no issuer to report and its reply is unchanged. Typed
A11.3 is unchanged.

### A35.4 Groups, traversal and time

A `one_of` group is met by a member met under A9.8 and A11.3 as amended above. An unmet group
gives the A32.3 item with its alternatives; each missing member is followed under A32.4. A met
member adds no document type to traverse. A32's ordering, graph provenance, cycle guard and
whole-read limits remain unchanged.

The selected `as_of` and `basis` cut selects bindings, documents and observations as A32.2 states.
The role-to-class declarations are read from current Forms at the time of the call. Once a typing
record governs the read under A27, the typed version's slot `issuer_classes` and A11.3 govern it;
the untyped role mapping is not read. Existing operation records, caller keys, payloads and their
digests are unchanged.

### A35.5 Acceptance

- Through the public Forms and Operation calls, one role carries two classes, two roles carry one
  class, and a role name without classes carries none. A missing document names every carrying role
  with its bound identities; an unbound carrying role is named with an empty identity list. Repeated
  identities are compared by kind and key, not label or entity id.
- A matching issuer meets the line; wrong and null issuers give `document_missing` with their
  authorized `unattested` evidence. A matching document beside a wrong one meets the line. A later
  binding makes an earlier matching document meet it without rewriting the document.
- A class no readable role carries takes the fallback and appears once per asked line in
  `issuer_unmapped`, including when met. A type with no issuer class takes the fallback without an
  unmapped entry. A role declared only on an unreadable form does not affect the answer and is not
  disclosed; an explicit failed or malformed Forms response is an error.
- Observed and recorded cutoff boundaries select bindings and documents; a current Forms revision
  can change the mapping on a later read. A typed operation continues to use its type's slot classes.
  A one-of mixture, a recursive chain and a cycle retain A32's item, edge, depth and limit rules.
- Canonical and default Agent replies expose `issuer_unmapped`, including an empty array; the
  canonical `issuer_unresolved` list and count are empty and zero for these cases. Typed replies
  are unchanged. Removing the issuer identity comparison, including an unreadable role, or dropping
  the new member must each make its corresponding assertion fail.

## Amendment 36 (2026-12-10): an unmapped issuer class on typed work

**Status**: Accepted 2026-12-10 (#7656). It does not change the status of the base ADR. This
amendment gives the typed frontier A35.3's `issuer_unmapped` member, with the slots of the type
version the operation is typed with in place of Forms roles. For this one member it replaces
A35.3's "`issuer_unmapped` is added only to the untyped frontier" and A35.5's "Typed replies are
unchanged": the typed frontier reply gains `issuer_unmapped`, and nothing else in a typed reply
changes. No operation record, definition, payload or digest changes.

### A36.1 The member on a typed read

The typed frontier gives a top-level `issuer_unmapped` array, including when empty. For each asked
requiring line whose document type has an issuer class that no slot of the operation's type version
carries, it gives one entry with A35.3's fields: `issuer_class`, `document_type`, `form`,
`revision`, `line`, and `subject` and `group` where present, where `revision` is the revision the
read took the line from. As on the untyped read, there is one entry per asked line, in the order the
lines are read. The entry is given whether an applying document meets the line through A11.3's
rule for a class no slot holds or the line is missing, so a line met without an issuer check can be
told from one whose issuer was checked.

A document type with no issuer class gives no entry, as in A35.3: such a type declares nothing to
check. A slot that carries the class but is unbound is not unmapped. A11.3 already gives the line
as `document_missing` naming that slot, with records that do not meet it listed as `unattested`.
A `one_of` group gives entries per member line, as A35.3 counts asked lines, and no entry for the
group as a whole.

### A36.2 What does not change

A11.3's rule for meeting a line, the lines held back under A9.2 and the `document_missing` items are
unchanged; the member reports, and decides nothing. `operation.check` is unchanged and gains no
`issuer_unmapped`. Agent presentation keeps the array when empty, as A35.3 has it for the untyped
read.

### A36.3 Acceptance

- A typed frontier whose line's document type has an issuer class no slot carries gives one
  `issuer_unmapped` entry for that line when a record meets it and when it is missing.
- A type with a slot carrying the class gives no entry, bound or unbound; while the slot is unbound
  the line stays `document_missing` naming the slot.
- A document type with no issuer class gives no entry. A `one_of` group gives one entry per member
  line that qualifies.
- Canonical and default Agent replies carry the array, empty when no line qualifies, and
  `operation.check` replies are unchanged.
- Removing the member from the typed read must make the acceptance assertions fail.

## Amendment 37 (2026-12-10): a later version, its measure, and a fork read from traces

**Status**: Accepted 2026-12-10 (#7691). It does not change the status of the base ADR.

This amendment serves two points of #7237 that Amendments 15 and 23 leave open. Point 4:

> A first version has no fork. A fork enters by a later proposal with its measure: first on a
> choice field's option, then on a fact being present or a slot being bound.

Point 8, of every version after the first:

> Every later version replays the current and the changed version as section 12 says.

Section 12 gives `operation.propose(type, change, population?)`, A15.6 builds a version 1 from one
trace group, and A23.7 refuses every later version (`type_published`). This amendment says what a
later proposal takes, what it stores, how its measure is read, how a fork is written as A5.2's
variants, and when `propose` reads a fork from two or more trace groups. It changes no published
type, no part or digest of A21, and no version 1 proposal.

### A37.1 Three calls

`propose` takes one of three sets of arguments, told apart by which are given. A call that mixes
members of two sets is refused as invalid input, naming them.

1. A version 1 from one trace group: `type`, `goal`, `trace`, `voided`, `approvers` (A15.6, A23).
   Unchanged.
2. A later version from a change: `type`, `change`, `base_version?`, `population?`, `label?`.
3. A later version with a fork read from traces: `type`, `goal`, `traces` (two or more keys from
   `operation.traces` under that goal), `voided`, `approvers`, `base_version?`, `population?`,
   `label?`.

Calls 2 and 3 are refused with `type_not_published` when the write namespace holds no published
version of `type`. `base_version` defaults to the newest published version there, and one that is
not the newest is refused with `base_version_stale`. The proposed version is `base_version + 1`.

### A37.2 The change is the whole type

In call 2, `change` is the whole operation type in `define`'s grammar, `approvers` included, with
`id` equal to `type`. Its `version` is left out or is `base_version + 1`, and any other is refused
with `invalid_version`. A change whose compiled type differs from the base version in nothing but
`version` is refused with `no_change`.

A patch is not taken. Slots, steps and the names in `after`, `requires` and `produces` are sets, in
which a position means nothing, and every reader of a proposal (`contract`, `conform`, `approve`)
would have to apply the patch to the base again before it could read the type.

`approvers` follows A21.1 unchanged. The member names every part of the proposed version; a part
the base version has is approved by the roles the base version allows for it, and an added part by
the roles the member gives. Part digests are A21.2's, computed from the compiled proposed version,
so a part whose content does not change keeps its digest and its approvals (section 11). A21.2
already carries, in a slot part, the variants that decide whether its steps are asked, so adding or
changing a variant asks again for every slot part whose steps it reaches and for no other. This
amendment adds no part and changes what no digest covers.

A part the base version has and the proposed version does not is removed, and its removal is
approved by the roles the base version allows for it, as a part the base version keeps is.
`contract` on the proposal lists the removed parts in a member of their own, `removed`, each with
its base part digest, outside the digest of the whole and every part digest of the proposed
version. `approve` takes a removed part's name, and its approval is matched by that base part
digest, so an approval of one proposal's removal does not count for a later proposal against a
different base digest. Its approval row names the part as `removed:<part>`, so an approval of the
part itself is not one of its removal. The proposal publishes only on the call after which every
part of the proposed version and every removed part counts an approval. The proposal's `approvers`
member names only the parts of the proposed version, so `approver_part_unknown` still refuses a
member that names a removed part. So no later version drops a requirement, a slot's steps or the
outcome without a role allowed to approve that part.

### A37.3 What a later proposal stores

The proposal is A23.1's: one kg proposal whose change set is one `add_note` step, read from the
change set as A23.1 reads it, and the `operation_proposals` row that names it, until #6592 lets a
change set over the working graph apply in one unit. Besides what A23.1 lists, its note holds:

- `base_version`, and `base_digest`, the digest of the base version's definition;
- `diff`: each part of the base or the proposed version marked `unchanged`, `changed`, `added` or
  `removed` by comparing the two part digests, with the slots, steps, rules, requirements and
  variants added, removed or changed under it named;
- the measure of A37.5, in place of A15.6's count.

In call 3 every line the fork adds carries an `observed` source naming its trace key and n of N, and
a `declared` source where the form graph states it (A23.2). Lines of the base version keep theirs.

`operation_proposals` gains `base_version` and `base_digest`, null for a version 1. Section 12's
"the same change against the same base" is, for a later version, a proposal for the same type in
the same namespace with the same base version and the same candidate digest. Its evidence is the
evidence digest of A37.5, and `propose` refuses `proposal_repeated` as A23.1 refuses it for a
version 1.

`approve` checks, inside its transaction, that the base version is still the newest published
version of the type in the write namespace, and refuses `base_version_stale`, writing no row, when it
is not. So of two later proposals from one base, the first to complete publishes and the other
refuses. Publishing, the working graph write and the settling review are as A23.1 has them.

### A37.4 A fork written as variants

A fork is A5.2's `variants`, and nothing is added to the type. A step on every branch is named by no
variant. A branch's own steps are named by its variant, and a branch with no step of its own names
none. A step after the fork names in `after` each branch step it follows, and A5.2 satisfies an
`after` that names a step outside the selected variant. A slot bound on some branches only is
`required: false`.

The three selectors of point 4 are terms of a variant's `when`:

1. A choice field's option is section 4's fact term with `equals`:
   `{"fact": {"field", "slot"?, "equals": <option>}}`. It is missing while the field has no value,
   so selection stops at `variant_undecided`, and a value no variant names gives `variant_none`
   (A5.2).
2. A fact being present is the fact term with `present`:
   `{"fact": {"field", "slot"?, "present": true | false}}`. It exists and needs nothing new. A3.2
   makes a `present` term never missing, so it holds or fails at every as-of time, and on a slot
   with nothing bound the fact is absent, so `present: false` holds there.
3. A slot being bound is a new term, `{"slot": {"name": <slot>, "bound": true | false}}`. With
   `bound: true` it holds when the slot has at least one binding at the as-of time, and with
   `bound: false` when it has none; otherwise it fails. Like `present` it is never missing. A
   history holds the bindings made and no record that one was not made, so a term that stayed
   missing until a binding arrived would hold a `bound: false` branch at `variant_undecided` for
   good.

A term on a repeating slot stays refused in `when` (`fact_term_outside_expansion`, A5.2), with one
exception: the slot term may name a repeating slot. Whether a repeating slot has any binding is one
answer for the operation, which is what A5.2's rule protects. The slot term joins section 4's list
and is read wherever a term is read. When it holds by absence it cites no record, as section 4 says
of every term that holds by absence. A selecting `when` made only of terms that cite no record gives
`since: null` (A5.2).

### A37.5 The measure

`propose` compiles the base version and the proposed version without publishing either and reads
both over one population:

- `population`, when given, a list of operation ids, read in the namespaces the caller may already
  read (section 10; `propose` is a declared verb as A15.6 says);
- otherwise every readable operation typed to `type`, and in call 3 every readable operation of
  `goal` as well.

An empty population is refused with `population_empty`. The evidence digest is the digest of the
population's (operation id, highest record sequence) pairs, sorted, with `label` and, in call 3, the
sorted trace keys and the mode, so a record added to any operation of the population changes it.
Each operation is read once and both versions are measured on that one read: the highest record
sequence in its digest entry is taken in the same statement as its records (A41.3), and its trace
key is read from the same records, so a record appended during the call is in the digest entry,
both readings and the trace key, or in none of them.

Each operation is read against each version by `conform` (A15.8). It conforms to a version when
`conform` gives no departure and, for a version with variants, a variant is selected. When `label` is
given, section 12's replay also runs against each version, and a version any of whose predicates
reads the label kind is refused with `label_in_predicate`, naming the term. Many populations record
acts, documents and status words and no label, so the conform reading always runs and the label
reading runs only when a label is named.

The measure gives counts only, as section 12 has it:

- for each version: the operations that conform and those that depart, and the departures by kind
  and step, largest first; for a version with variants, per variant the operations that select it
  and how many of them conform, and the counts left undecided and with none selected; and, with
  `label`, section 12's counts;
- the comparison: operations that conform to both versions, to the proposed one only, to the base
  one only, and to neither, and `not_measured`, the operations either version could not measure
  (A38.5), five counts that add up to the population; an operation in `not_measured` is in none of
  the other four, so `proposed_only` never counts an operation the base version did not measure;
- for those that conform to neither: counts by trace key, largest first, and for a proposed version
  with variants, counts by `variant_none`, `variant_undecided` and a selected variant that departs.

No operation is left out, and none stops the proposal. The two readings are the two scoreboard rows
section 12 attaches to a proposal: `propose` carries them in the note (A37.3) and writes no
scoreboard row of its own (section 10's row is `replay`'s). Reading writes nothing else: no record,
variant record, typing record, definition, graph node or approval. A refusal at any point writes
nothing.

The measure reads `conform` over a population, which section 12 defines and A26.4 leaves to item 8.
So the code for this amendment lands after that read.

### A37.6 Reading a fork from traces

In call 3, `propose` reads the readable operations of each given trace key under `goal` and `voided`
(A15.4) as A15.6 reads one group, and names steps by A23.3 over all the groups together, so one element has
one step name in every group. A key under which no operation is found is refused with
`trace_unknown`.

The groups fork when all of the following hold, and the call is refused with the code named when
one does not:

- at least two groups hold different sets of steps; when every group holds the same set, the call
  is refused with `divergence_order_only` if their orders differ and with `no_branch_divergence` if
  they do not;
- at least one step is held by every group, not only by each pair of groups
  (`no_common_structure`);
- the `after` order of all groups taken together has no cycle (`divergence_order_only`);
- slots and the outcome meet A15.6 over all groups taken together (`slot_kind_mixed`,
  `slot_unresolved`, `no_outcome`, `outcome_mixed`), and a step found in several groups is done by
  one slot (`slot_unresolved`);
- the base version has no variants (`variants_already_present`): a type with variants changes
  through call 2;
- each group holds at least 3 operations (`fork_population_too_small`, naming the key and its
  count).

An operation's fork point is its first element on a step that not every group holds. For an
operation of a group that holds only the shared steps, it is the first element on a shared step that
another group orders after one of its own steps, or the end of the history when there is none. A
selector is read only from what was recorded before the fork point, so no branch is selected by a
fact its own steps produce. The label kind, when named, is never a selector.

Candidates are tried in this order, and the first kind that gives any candidate is used:

1. A choice field, one whose values the form graph lists (A17.1): every operation of a group gives
   it one value before its fork point, every operation of the group gives the same value, and no two
   groups give the same value. This serves two or more groups, one variant per group.
2. A fact being present, for two groups only: every operation of one group has the fact before its
   fork point, and no operation of the other has it at any time.
3. A slot being bound, for two groups only: every operation of one group binds the slot before its
   fork point, and no operation of the other binds it at any time.

"At any time" in 2 and 3 covers the whole history, so the selected variant does not change part way
through an operation of the other group. A kind that gives no candidate passes to the next. When
none gives one, the call is refused with `no_selector_found`. When the kind used gives two or more,
it is refused with `selector_ambiguous`, naming each, and the caller writes the type it means
through call 2. No share below every-and-none is taken, and no tie is broken by order.

Variants are named from their selector: `<field>:<value>`, `with_<field>` and `without_<field>`, or
`with_<slot>` and `without_<slot>`, with `<slot>:` before a field about a slot. A name that A23.3
refuses is refused with `invalid_name`. The proposed version is the base version with each group's
new slots and steps added as A15.6 builds them (A23.4 and A23.5 read within each group), the slots
that not every group binds made `required: false`, and the variants added. Its `approvers` are the
call's, under A21.1.

### A37.7 What stays out

- A fork read onto a type that already has variants, two forks at once, a branch over more than one
  value of a choice field, a selector made of several terms, and alternatives in `when` (A5.2).
- A requirement asked under one variant only (A5.2), computed fields (A23.4), and rules that
  activate or skip, which a fork does not become.
- Publishing or typing without an approval (A15.7, A15.9).

### A37.8 Refusals

Each writes nothing.

| Code                        | Call            | When                                                                                              |
| --------------------------- | --------------- | ------------------------------------------------------------------------------------------------- |
| `type_not_published`        | 2, 3            | No published version of `type` in the write namespace.                                            |
| `base_version_stale`        | 2, 3, `approve` | The base version is not the newest published one, at `propose` or inside `approve`'s transaction. |
| `invalid_version`           | 2               | `change` gives a version other than `base_version + 1`.                                           |
| `no_change`                 | 2               | The compiled change differs from the base version in `version` alone.                             |
| `population_empty`          | 2, 3            | The population holds no readable operation.                                                       |
| `label_in_predicate`        | 2, 3            | A predicate of either version reads the label kind.                                               |
| `proposal_repeated`         | 2, 3            | A37.3, as A23.1.                                                                                  |
| `trace_unknown`             | 3               | A key under which no operation is found.                                                          |
| `variants_already_present`  | 3               | The base version has variants.                                                                    |
| `fork_population_too_small` | 3               | A group holds fewer than 3 operations.                                                            |
| `no_branch_divergence`      | 3               | Every group holds the same steps in the same order.                                               |
| `divergence_order_only`     | 3               | The same steps in different orders, or a cycle in the joined order.                               |
| `no_common_structure`       | 3               | The groups share no step.                                                                         |
| `no_selector_found`         | 3               | No candidate of any kind.                                                                         |
| `selector_ambiguous`        | 3               | Two or more candidates of the kind used, each named.                                              |

Calls 2 and 3 also give the refusals of A15.6, A21.1 and A23.7 that apply, and those `define` gives
the proposed version; `define` refuses a slot term naming no slot with `unknown_slot`.

### A37.9 Acceptance

- Call 2 with a whole type stores the base version and digest, the diff by part and the measure,
  and its part digests equal those `define` gives the same type.
- Approving only the changed parts publishes the proposed version: unchanged parts count the base
  version's approvals.
- A proposal that removes a requirement does not publish until a role the base version allows for
  that requirement approves its removal; approvals of every part of the proposed version alone
  leave it unpublished.
- A variant added under one slot's steps moves that slot's part digest and no other.
- A second proposal from the same base is refused `base_version_stale` inside `approve` once the
  first publishes, and writes no row; a stale `base_version` at `propose` is refused the same way.
- `no_change`, `type_not_published` and `invalid_version` write nothing.
- The same call twice is `proposal_repeated` while the first is open, and is taken again after a
  record is added to an operation of the population.
- An `equals` selector gives `variant_undecided` before the field has a value, selects on each
  option, and gives `variant_none` on a value no variant names.
- A `present: false` and a `bound: false` variant are selected with `since: null` before the fact
  or binding exists, and the other variant is selected once it does.
- A slot term on a repeating slot is accepted; a fact term on one in `when` stays
  `fact_term_outside_expansion`.
- A step after the fork that names both branch steps in `after` waits on the selected branch's
  step only.
- With a choice field, a present fact and a bound slot all separating two groups, the choice field
  is used; without the choice field, the fact; with neither, the slot.
- Three groups with three values of one choice field give three variants; three groups without one
  are `no_selector_found`.
- A fact recorded at or after the fork point is not a candidate.
- Two candidates of the kind used are `selector_ambiguous`, both named, and nothing is written.
- A group of 2 operations, a split short of every-and-none, groups in different orders only,
  groups with no shared step and a base with variants are each refused with their code.
- The measure's five comparison counts add up to the population, those conforming to neither are
  counted by trace key, and no operation id or value appears in it.
- With `label`, section 12's counts are given for each version, and a version reading the label
  kind is refused.
- The same measure twice gives the same counts, and a refused call writes no row in any table.
- An operation in a namespace the caller cannot read is not in the population.

## Amendment 38 (2026-12-10): item 8, what replay compares and what conform counts

**Status**: Accepted 2026-12-10 (#7691). It does not change the status of the base ADR.

Build order item 8 is `replay`, its scoreboard row and `conform` over a population, for #6893 rows
10, 11 and 16. Sections 10 and 12 say what they return and where the row lands. They leave open what
a label is, what the frontier is compared with, which terms read the label, what the row holds, and
the shape of `conform` over a population. This amendment decides each. A38.6 states how `conform`
reports an act recorded before a step it comes after, which the code already does and no text said.

### A38.1 What a label is

#6893 section 3.1 calls a label "an observation kind a deployment chooses to trust as ground truth,
for example 'the desk said it was waiting on X'", and the trial it reports scored "moments where it
named the party really being waited on". So a label's value names a party, and the replay compares
it with the party the frontier says is owed.

Decided: `label` names a check the replayed version declares (A3.1). Each of its results is a
status word that names a slot of that version, or the word `none`, meaning nothing is owed. `replay`
refuses a `label` the version does not declare as a check (`label_not_check`) and a result that
names neither a slot nor `none` (`label_result_not_slot`, naming the word). A moment is one result
of that check about the operation, in section 9's order; a result about an identity is not a moment.
The value stays a word of a declared list, so no count carries instance content. Section 12's
"label observation" is, in this record's terms, a result of the declared check: an observation that
names its check.

Rejected: an observation whose `identity` names the party. Grouping by label value would then have
to turn an identity into a slot through the bindings at that moment, and an identity bound in two
slots, or in none, gives no single value.

### A38.2 What the frontier is compared with

Decided: at each moment, the frontier of the replayed version as of the moment's observed time
(section 9), read as `conform` reads an operation against a version it may not pin (A15.8, A26.2).
Forms are read at their current revision, as A15.11 and A17.1 read them; the replay states this
limit in its help. The owed set is the `by` slot of every `act_owed` item. The moment:

- agrees when the label names a slot in the owed set or the `via` slot of an `act_owed` item, or is
  `none` and the owed set is empty;
- agrees exactly when the owed set is exactly the label's slot, or is empty for `none`;
- otherwise misses, and is counted under the pair (label word, owed set as sorted slot names).

Counts per label value are its moments, agreed and agreed exactly. `via` counts for agreement and
not for agreement exactly, because #6893 section 1.4 reports both descriptions of one wait as true:
the signer owes the act, and the people chasing it say the institution carrying it is waited on.

### A38.3 Which terms read the label

Section 12 refuses "a definition any of whose predicates reads the label kind, naming the term".

Decided: `replay` refuses with `label_in_predicate`, naming the term and where it is (a step's
`activated_by` or `unless`, a rule's `when` or `unless`, a requirement's `holds`, a variant's
`when`, a named condition), a check term naming the label check and an observation term whose word
is a result of the label check. The observation term matches observations by word alone and does not
tell a check result from a plain observation, so without the second refusal a type could read the
label through it.

Rejected: refusing only the check term. It leaves the observation term as a way round the rule.

### A38.4 The scoreboard row

Section 10 has `replay` write one row to the type namespace: counts, the population digest, the
definition digest and the date.

Decided: an append-only pack table, `operation_scoreboards`, with no update or delete, holding
the type, the version, the definition digest, the label, the population digest, the counts as their
canonical form with its digest, the observed time of the call and `recorded_by` (A11.1). The
population digest is the digest of the sorted (operation id, highest record sequence) pairs, so a
record added to any operation changes it. `replay` returns the row it wrote. No verb reads the table
in this item, and `propose` (A37.5) carries its own two readings in its proposal note and writes no
row to this table.

### A38.5 The population, and `conform` over it

Section 12 gives `replay` a list of operations and `conform` over a population; A26.4 left the
second to this item.

Decided:

- `replay` takes `operations`, a list of 1 to 10,000 operation ids without repeats, and refuses a
  longer list with `replay_too_large`, naming the bound. An id the call cannot read is refused as
  not found, and nothing is written: a count never covers fewer operations than were named.
- `conform` takes `operations` in place of `operation`, with `type` and `version` (or `proposal`) as
  A15.8 has them, under the same bound and the same refusal. It returns each departure kind with its
  count, largest first, then by kind; for each kind its counts by step; the number of operations
  read; and no operation id, identity or value. It writes nothing, as `conform` never does. `replay`
  gives the same departure counts beside its label counts, so its row carries them.
- A kind's count is the number of operations read with at least one departure of that kind, and a
  kind's count at a step is the number of operations with that kind at that step, so every count is
  at most the number of operations read and reads as a share of it. `replay`'s row carries the same
  counts.
- `conform` over a list of one operation is the verb as A15.8 already has it: an id the call cannot
  read is refused as not found, so the call returns nothing the caller could not read from that
  operation itself, and no minimum population is set.
- An operation with more records than one conform read takes is counted under `not_measured` with
  the reason, never left out of the total. The build states the bound it reads.

Both are declared verbs under ADR-007, as section 10 says of `replay`: the call writes the type
namespace (for `replay`, its row) and reads the operation namespaces of its read set.

### A38.6 An act before the step it needs

Section 12's departure kinds are `unplaced_act`, `before_precondition`, `done_while_held`,
`requirement_unmet_when_done` and `required_step_missing`. An act recorded before a step it comes
after is one departure, `before_precondition`, naming that step. That step then counts as done,
inferred from the act (A3.5), so it is not also `required_step_missing`.

### A38.7 Acceptance

- #6893 row 10: replay over ten operations with label results gives counts only, the same on a
  second run, and writes one row each time with the same population and counts digests.
- #6893 row 11: a type with a check term on the label, and one with an observation term on a label
  result word, are each refused with `label_in_predicate` naming the term, and nothing is written.
- #6893 row 16: `conform` over a population gives departures with counts, largest first, and no
  operation id, identity or value.
- A label naming a `via` slot agrees and does not agree exactly; `none` with an empty owed set
  agrees exactly.
- A label that is no declared check, and a result naming no slot, are refused with their codes.
- An unreadable operation id refuses the call, and no row is written.
- A record added to one operation of the population changes the population digest.
- An act recorded before the step it comes after gives one `before_precondition` and no
  `required_step_missing` for that step.
- One operation with two unplaced acts adds 1 to `unplaced_act`, and 1 at each step where it has
  one.

## Amendment 39 (2026-12-10): item 6, sources of three kinds and the disagreement list

**Status**: Accepted 2026-12-10 (#7691). It does not change the status of the base ADR.

Build order item 6, as A15.12 leaves it, is sources of three kinds, the disagreement list and
`check(mode="sources")`, for #6893 row 7 and #6894 rows 10 and 11. Section 8 says what a source
holds and what the check lists. It leaves open where sources are kept, how a line is addressed, how
a source is written, what necessity a statement gives, which members a declared source needs, and
the reply. This amendment decides each.

### A39.1 Where sources are kept

Decided: an append-only pack table, `operation_sources`, with no update or delete, one row per
source: the namespace, the type id and version, the line's address (A39.2) as canonical JSON, the
source's kind, its entry as canonical JSON with the entry's digest, `recorded_at` and `recorded_by`
(A11.1). A row names a version the namespace publishes. Sources are outside the definition bytes,
so no version digest and no part digest moves (A21.2), and a version-only republish keeps every
approval.

`approve`, when it publishes a version 1 from a proposal (A23.1), copies the proposal's sources
(A23.2) into the table in the same unit. A version 1 published from a proposal before this item has
them copied once by the first `define` that gives that version, as `already_published` or in
`sources` (A39.4); an entry already held for that line is not copied again. A copied entry keeps
the members the proposal wrote, and A23.2's "until item 6 builds sources" ends.

No read verb writes, so until that `define` the copy has not happened. A version is copied when the
table holds at least one row for it. For a version 1 published from a proposal and not yet copied,
the check (A39.5) reads the proposal's sources in the table's place and says so; every other
version's sources are read from the table alone.

### A39.2 Line addresses

A line is addressed as A23.2 addresses it, plus a type requirement and a rule:

- `{"slot": S}`, a slot;
- `{"step": N}`, a step and the step type it pins;
- `{"step": N, "after": M}`, an entry of the step's `after`, which is how the definition names a
  precondition (section 4);
- `{"step": N, "requires": F, "slot"?: S}` and `{"step": N, "produces": F, "slot"?: S, "class": C}`,
  a requirement or a product of the step, with the field in the spelling `define` stores (A2.5);
- `{"requirement": R}`, a type requirement (A3.2) by name;
- `{"step": N, "rule": I}`, a rule. Section 4's rule record has no name, so a rule is addressed by
  its step and its position, from 1, among that step's rules in the version's order;
- `{"outcome": N}`, the outcome step.

A precondition across operations (item 11) is addressed when item 11 adds it to the grammar. A
source on an address the version does not hold is refused with `source_line_unknown`, naming the
address.

### A39.3 The three kinds

Each entry carries exactly one of `declared`, `observed` and `stated`. A `necessity`, where an entry
gives one, is `required`, `optional` or `never`.

- `declared`: `document_type`, `form` and `revision` (optional), `page` (optional), `label` and
  `quote`, of which at least one is given, `source_digest`, required, and `necessity` (optional).
  `define` does not resolve any of these against the forms pack.
- `observed`: `producer` (`traces` or `replay`), `n` and `of` (whole numbers, `of` at least 1 and
  `n` at most `of`), `counted_at`, `set_digest`, the producer's own members (for `traces` those A15.6
  names; for `replay` the window and `replay_digest`), and `supersedes` (optional): the digest of an
  observed entry the table holds for the same line, which stays readable. Any other `supersedes` is
  refused with `source_supersedes_unknown`.
- `stated`: `who` (an opaque reference), `when`, `in_answer_to`, `confidence` and `necessity`
  (optional). `confidence` is a term of the namespace's newest confidence list, or the entry is
  refused with `unknown_confidence`, as it is when the namespace publishes none.

The confidence list is loaded as section 8 decides: `define` takes `confidence_list`,
`{version, terms}`, the terms ordered from strongest to weakest, at least one, none twice after
folding. It is kept in a table of its own, `operation_confidence_lists`, as the approver list is
(A25.1), because the namespace list table checks its list name against the goal and word lists, and
versioned as the goal list and the word list are (A15.2); the newest version is in force.

### A39.4 How sources are written

`define` takes a top-level `sources`: a list of entries, each with `type`, `version`, `line` and one
kind. The version is one the call publishes or one the namespace holds, or the entry is refused
with `source_version_unknown`. A `define` of a held version with the same digest, reported
`already_published`, still appends its sources. An entry equal to one already held for that line
(the same entry digest) is not appended again, so the same document or bundle defined twice leaves
the same table, and the reply gives `sources_appended` and `sources_already_held` as counts. A line
with no source is not refused.

Sources are type-side rows, as slot decisions are, so a bundle carries them and the records
document does not (A10.2, A10.5). A10.1 gains a fifth path kind, `sources/<id>/<version>.json`,
holding `{type, version, entries}`, each entry a `line` and one kind. `export` writes one such file
for each version with sources, its entries in the order the table took them, as canonical text
(A10.3), so `define` then `export` returns the same paths and bytes, and a second `define` of that
export appends nothing.

Each refusal writes nothing.

### A39.5 The check

From this item on, `operation.check` takes exactly one of `operation` and `type` (A9.7).
`check(type, version?, mode="sources", threshold)` reads the version where `contract` reads it, the
newest published version when `version` is not given. `mode` is required with `type` and `sources`
is its only value; `threshold` is required, a number from 0 to 1. Either refusal is
`invalid_params`. The reply gives `type`, `version`, `threshold`, `sources_from` (`table`, or
`proposal` for a version 1 not yet copied, A39.1, whose lines then carry the proposal's sources) and:

- `lines`: every address the version holds, in the order of A39.2, each with its sources, a
  superseded observed source marked with the digest that supersedes it;
- `disagreements`: each line where at least two kinds give a necessity and those necessities are
  not all the same, as `{line, declared, observed, stated, sources}`: `declared` the necessities its
  declared sources print, `observed` each compared observed source with `n`, `of`, `share`, `band`
  and its provenance (`producer`, `counted_at`, `set_digest` and the producer's digest), and
  `stated` each statement's confidence and necessity;
- `unsourced`: the lines with no source, apart from the disagreements.

An observed source's band is `never` when `n` is 0, `required` when `n / of` is at least the
threshold, and `optional` otherwise. A superseded observed source, a declared source without a
necessity and a statement without one are listed with the line and take no part in the comparison.
A line with one kind only is not a disagreement.

### A39.6 The contract carries the sources

Section 11 has `contract` return the sources of every line, and #6893 row 7 asks that every line
carry a source. Decided: `contract`'s reply gains `sources`, every address the version holds in
the order of A39.2, each with its sources read where `check` reads them (A39.5): from the table, or
from the proposal for a version 1 not yet copied (A39.1), named by `sources_from` as `check` names
it, a superseded observed source marked with the digest that supersedes it. A `contract` given a
proposal reads that proposal's sources. The `sources` member is outside the digest of the whole and
every part digest (A21.2), so appending a source moves no digest and no approval.

Section 11's "It is computed from the published bytes, so one version always yields the same
bytes" is amended to: the digested structure is computed from the published bytes; the `sources`
member is read from the table and changes only when a source is appended. A15.7's parts and
digests are computed as before.

### A39.7 Acceptance

- #6893 row 7: a type defined with a source on every line gives no `unsourced` line;
  `contract(T, 1)` called twice gives identical bytes and one digest per part, and every line
  carries its sources; one source then appended to a line changes that line's sources in the
  `contract` reply and no digest.
- #6894 row 10: a line declared `required` whose observed share is under the threshold is listed
  under `disagreements` with the declared necessity and the observed `n`, `of`, `share` and band.
- #6894 row 11: a replay-backed observed source that supersedes a traces-backed one leaves both
  under `lines`, the first marked superseded, and only the second is compared.
- A line with only declared sources, or only statements, is not a disagreement; a statement
  without a necessity is listed and not compared.
- The same bundle defined twice gives the same table, the second reply appending 0; `export` then
  `define` round-trips the sources files byte for byte.
- `approve` publishing a version 1 copies its proposal's sources; a `define` that gives a version 1
  published before this item copies them once, and a second such `define` copies nothing.
- Before that `define`, `check` on such a version reads `sources_from: "proposal"`, lists each line
  the proposal sourced with its proposal sources and none of them under `unsourced`; after it, the
  same call reads `sources_from: "table"` with the same `lines`, `disagreements` and `unsourced`.
- Each refusal is refused with its code and writes nothing: an address the version does not hold, a
  confidence not in the list, a `supersedes` naming no held observed entry, an entry with two kinds
  or none, a version neither published nor held, a threshold outside 0 to 1, and a call with both
  `operation` and `type`.

## Amendment 41 (2026-12-11): the work one `conform` or `replay` call does

**Status**: Accepted 2026-12-11 (#7715). It does not change the status of the base ADR.

A38.5 bounds a call at 10,000 operations and one conform read at 4,096 records, and A38.2 has
`replay` read the frontier once per moment. Nothing bounds the call as a whole: `conform` over a
population may read 10,000 times 4,096 records, and `replay` reads one frontier per moment, each
over a prefix of up to 4,096 records, with no bound on the moments. This amendment bounds both verbs
by one budget, says what the reply and the row carry past it, and says from which read the
population digest is taken.

### A41.1 One budget, in records read

Decided: a call charges every record it reads to a budget of B records. For `conform`, each record of each operation it
measures counts once; for `replay`, each record of each prefix a moment's frontier is read over
counts once more. A moment's prefix is every record observed at or before the moment's time,
whatever its sequence, so a record observed at that time is read whether it was recorded before the
label result or after it. A record is charged whatever the operation comes to: the read that finds
an operation past `record_limit` (A38.5) takes 4,097 records and charges them, an operation counted
under `work_limit` charges the records read, and one measured charges as above. Once a read would
take the call past B, the call reads no further records (A41.2), so a call reads at most B records
and the one read that crosses it, at most 4,097 records more; for `replay` that operation is not
measured, so its prefixes are not read. B is a constant of the build, at least the 4,097 records
one read of an operation takes, so a `conform` call naming one operation is never cut by
`call_limit`. B is set from a measurement written in the pull request that builds it (one conform read and
one frontier read per moment, on a fixture of operations with hundreds of records and tens of label
results), and the help of both verbs states it. When the moments of the first operation alone pass
B, `replay` measures no operation, counts every operation under `not_measured`, and still writes its
row.

Rejected: a bound on moments for `replay` alone. A moment's cost grows with its prefix, so a count
of moments does not bound the reads, and `conform` would stay unbounded.

### A41.2 Past the budget

Decided: a call reads operations in the order of their ids. The first operation whose reads would
take the call past B (A41.1) is not measured, nor any after it, and no later operation's records
are read; each is counted under `not_measured` with the reason `call_limit`, beside `record_limit`
(A38.5) and `work_limit`, and stays in the number of operations named. The counts are those a call over the measured operations alone gives. The reply, and for
`replay` the stored row, carry the number of operations measured and the number not measured by
reason, so a row over a cut population is never read as one over the whole. `replay` still writes
its row, holding these counts, so a second run over the same population writes the same row
(A38.7). The cut follows id order, so which operations it leaves out is arbitrary with respect to
time. A caller reaches the operations left out by naming them in a second call.

Rejected: refusing the whole call, as the untyped frontier read refuses past its limits. A
population grows by records, so a type once replayable would stop being replayable at all, and no
row would record how far it was measured.

### A41.3 The population digest

Decided: an operation's highest record sequence in the population digest (A38.4) is taken from the
records its measurement reads, in the same read, so a record appended during the call is in both
the digest and the counts or in neither. An operation counted under `not_measured` enters the
digest with its highest sequence read alone, in one bounded read per operation that is not charged
to B; none of its records is counted, so no count can disagree with it. `propose` in change mode
(A37.5) takes each operation's highest sequence the same way, once, and measures both versions on
that one read.

### A41.4 Limits

B does not bound everything a call reads. These limits are stated, not removed:

- `propose` in change mode (A37) reads the label moments of each operation it measures, and those
  frontier reads are outside B, which bounds `conform` and `replay` alone.
- B charges the records each moment's frontier is read over and not the fixed cost of a frontier
  read; a moment's prefix holds its own label result and every earlier one, so at most about
  130,000 moments fit B across 10,000 operations, and at the measured 13.4 microseconds per moment
  that fixed cost stays under about 2 s per call.

### A41.5 Acceptance

- `conform` over a population past B measures operations in id order up to B, counts the rest under
  `not_measured` with `call_limit`, and its departure counts equal a call over the measured
  operations alone.
- `conform` over one operation of at most 4,096 records is never cut by `call_limit`.
- `conform` over a population of operations past `record_limit` is cut by `call_limit` after
  B / 4,097 of them and counts the rest under `call_limit`, not `record_limit`.
- An operation counted under `work_limit` draws the records read from B.
- `replay` past B writes its row with the same split; a second run writes the same population and
  counts digests.
- A `replay` row with `call_limit` above 0 shows it in the stored row, not only in the reply.
- `replay` whose first operation's moments alone pass B writes a row with no operation measured
  and every operation under `not_measured`.
- A record appended to an operation during a call is in both its digest entry and the counts, or in
  neither, for `conform`, `replay` and `propose` in change mode.
- The help of both verbs states B.
- A label result and an act at one observed time give the same score whichever was recorded first.

## Amendment 42 (2026-12-11): the lines of a subject decided `not_this_type`

**Status**: Accepted 2026-12-11 (#7771). It does not change the status of the base ADR.

Serves #7758 point 6:

> `operation.decide(..., not_this_type)` leaves the subject's lines waiting. On one form, after
> every subject without a slot was decided `not_this_type`, the frontier's
> `lines_waiting.subject_unresolved` kept its count. A12.4 counts a line there when "its subject
> resolves to no slot, or is undecided", and does not say what a `not_this_type` decision does to
> that subject's lines. Ask: say it in A12.4. The reading a caller expects is that those lines are
> not asked, under a reason of their own.

### A42.1 A third reason a line is not asked

A12.4 gains a case, read after `optional_slot_unbound` and before the cases of `lines_waiting`:

- `not_this_type`: its subject was decided `not_this_type` for the type by `operation.decide`,
  and the decision is in force. A decision is in force while `operation.resolve` reads it for the
  subject; a later decision naming the subject with a slot replaces it (the newest decision for a
  subject governs).

The subject has no part in an operation of the type, so its lines are not asked. They give no item
and no `document_missing`, hold no unit back, and are no member of their `one_of` group. They are
counted in `lines_not_asked.not_this_type`, whatever the line's necessity. A `one_of` group whose
every member is left out this way neither waits nor is owed; a group with another member is owed
through that member as A13.2 states.

`subject_unresolved` now reads: its subject resolves to no slot and is not decided
`not_this_type`, or is undecided.

Untyped work reads no decisions, since decisions are kept beside a type (A15.3), so the case never
applies there. The untyped frontier gives `not_this_type` as 0, so both replies carry the same
keys.

### A42.2 What changes in earlier text

- A12.4: "gives no item in five cases", which A13.3 made "seven cases", now reads "eight cases".
- The frontier's `lines_not_asked` holds three counts: `rule`, `optional_slot_unbound` and
  `not_this_type`.

### A42.3 Acceptance

- After `decide` with `not_this_type` on a subject that resolves to no slot, its lines leave
  `lines_waiting.subject_unresolved` and are counted in `lines_not_asked.not_this_type`, and a
  line of another subject that shares their label is still owed.
- A later `decide` naming the same subject with a slot moves its lines out of
  `lines_not_asked.not_this_type`, and they are owed again.
- A `one_of` member whose subject is decided `not_this_type` does not make its group wait; the
  group is owed through its other member.
- A `one_of` group whose every member's subject is decided `not_this_type` does not wait and gives
  no `document_missing`.

## Amendment 43 (2026-12-11): the facts in force, read as the frontier reads them

**Status**: Accepted 2026-12-11 (#7772). It does not change the status of the base ADR.

Serves #7758 point 8:

> **No read gives an operation's current facts** (read A24.1: the header `get` returns holds none;
> tried: `operation.get`). A caller reads `operation.export_records` and keeps the latest per
> identity and field itself, which repeats the order section 9 defines. Ask:
> `operation.facts(operation, as_of?)`, or a member of `get`, giving for each identity and field
> the fact in force with its record and change key.

### A43.1 The verb

`operation.facts(operation, as_of?, basis?)` reads one operation the call reads and writes nothing.
It is a verb of its own; the header `get` gives (A24.1) is unchanged.

The facts it gives are the facts the frontier reads. For each field and subject (an identity, or the
operation when a fact names none) the fact in force is the last fact record of that field and
subject in the order records apply as of `as_of` under `basis` (section 9). The frontier of an
operation of a type reads facts through this one fold, for its steps, its rules and the answers it
gives a form, and `operation.facts` reads them through the same fold, so the two cannot name
different records in force. On an operation typed by a typing record the records are read as A15.9
reads them, which keeps facts as recorded.

A field is reported as recorded. Two names of one field, an alias and its canonical name, are not
folded together: each gives a fact of its own. On an operation opened with no type the frontier
answers a form with the names of one field read as that field, a read of the forms pack that
`operation.facts` does not make; there the two can differ, and only where a field was recorded
under two of its names.

### A43.2 What a fact gives

- `field`, `identity` (null for a fact about the operation) and `value`.
- `sequence`: the record's identity within the operation. With the operation id it names the
  record.
- `key`: the caller key the record was written under.
- `change`: the change key the record carries (A15.3), or null when it carries none.
- `observed_at` and `recorded_by`.
- `superseded_by`: the sequence of the first record applied as of the read whose
  `supersedes_sequence` names this fact's record, or null when none does.

Facts are ordered by field, then the fact about the operation before facts about identities, then
by identity kind and key. The reply also gives `operation_id`, `namespace`, `type`, `as_of`,
`basis` and `records_applied`, as `check` does.

### A43.3 A superseded record

Only `operation.import_records` writes `supersedes_sequence`. The frontier's fold does not read it:
a fact whose record a later record supersedes is still the fact in force. `operation.facts` keeps
that fold exactly and shows the supersession in `superseded_by`, so what a caller reads never
departs from what the frontier applies. Whether the frontier, `check` and `conform` should leave a
superseded record out is #7770.

### A43.4 Declaration and access

`operation.facts` is not a declared verb under ADR-007; declaring it is a change of its own, with
the ADR-007 arms run. The gate classifies it `Read` (`domain-effects-v61`). It reads the records
through the statement the frontier reads them through, and the change key from the stored bytes as
`operation.trace` does.

### A43.5 Acceptance

- The last fact of a field and subject is in force; a fact about an identity is a fact apart from
  the operation's fact of the same field.
- `as_of` before the second fact of a field gives the first.
- `basis: recorded` reads a back-dated record in stored order, where `observed` reads it in
  observed order.
- On an operation opened with no type, `type` is null and only fact records give facts, in field
  order.
- An operation the call does not read is not found.
- A superseded record's fact is still in force and gives the sequence of the record that
  supersedes it; with no superseding record it gives null.

## Amendment 44 (2026-12-12): the form revisions a version reads, acts on one document, and the version in force

**Status**: Accepted 2026-12-12 (#7794). It does not change the status of the base ADR.

Serves #7758 points 1, 4 and 5. Point 1:

> **A later form revision changes what an approved type version asks, and nothing on the version
> shows it** (tried). [...] Ask, one of two: (a) a version keeps the form revisions read when each
> part was approved, `contract` returns them beside the current ones, and
> `check(type, mode="sources")` lists a declared source whose revision is no longer current; or (b)
> the lines of a later revision are not asked under a version approved before it, until a later
> version (A37) is approved. Which is meant?

Both are meant, and one mechanism gives both: a version pins, in its published bytes, the revision
of every form it reads (A44.1). The part digests cover the pins (A44.2), so the roles that approved
a part approved the lines of the revisions it pins, and `contract` and `check` show each pin beside
the current revision (A44.4), which is (a). The typed frontier and `check` read the pinned revision
(A44.3), so the lines of a revision loaded later are not asked under that version until a version
pinning it is approved, which is (b).

Point 4:

> **A trace puts no order between acts on one document** (tried; read A15.4). [...] Question: is
> that order meant to be written by hand in a later version (A37, the change call), or should acts
> on one document be ordered by observed time when every operation of the group agrees, with n of N
> as the observed source of each `after`?

The second (A44.5). Point 5:

> **A version has no date from which it applies, and `open` takes a version its approvers have not
> approved** [...] Question: is choosing the version for a piece of work, by date and by approval,
> left to the caller? [...] If no: an `effective_from` on a version, `open(as_of=...)` that takes the
> newest approved version in force at that time, and a refusal or a flag when a named version is
> not approved. Since A37 a later version is published by its last approval; is `define` of a later
> version meant to stay a way around approval?

It is not left to the caller, and `define` of a later version stops being a way around approval
(A44.6).

### A44.1 The pin

The published bytes of an operation type version gain `form_revisions`: one entry
`{form, revision, document_type}` for each form the version reads, sorted by form. The forms a
version reads are the forms of every document type a step of the version names, listed as the
frontier lists them (A12.1) at the call that publishes or proposes the version. A form revision is
named by its form id and its revision string, which `forms.load` requires of every revision
(ADR-223). `document_type` is the document type that revision is of at the call that pins it, so
the pins of a step are read from the published bytes by the step's document type, with no read of
the forms pack.

Which revision each entry pins:

- A version 1, by `define` or by `propose` (A15.6), pins the current revision of each form
  (A15.11 as ADR-223 Amendment 11 replaces it) at that call.
- A later version, by `define` or by `propose` against a base version (A37.2), keeps the pin the
  version it follows holds for each form both read: the newest published version for `define`,
  the base version for `propose`. A form that version does not pin, including every form when it
  was published before this amendment, is pinned at its current revision.
- The call's `form_revisions` member, a list of `{form, revision}`, moves the pin of each form it
  names to that revision, older or newer than the current one, and takes the entry's
  `document_type` from that revision. It refuses, writing nothing, an
  entry whose form the version does not read or whose revision the forms pack does not hold for
  that form (`form_revision_unknown`, naming every such entry).

A version published by the approval that completes its proposal keeps the pins of the proposal's
compiled bytes; nothing is read again at approval, so the approvers approve the revisions the
proposal showed them. A document type with no form at the call pins nothing for it, and a form
loaded for that document type later is not read under the version.

A version published before this amendment has no `form_revisions` and is not rewritten. It reads
the current revision of each form as before, so a revision loaded later can still change what it
asks; this lasts until the type's next version, which pins. `contract` and `check` list its forms
as unpinned (A44.4).

### A44.2 The part digests cover the pins

A21.2's slot part gains, for each step it performs, the pins whose `document_type` is that step's
document type, each as `{form, revision, document_type}`, sorted by form. A requirement part and the outcome part carry no pin:
the lines a form asks are asked under a step, and a requirement reads the fields of steps by name
(A21.2). The digest of the whole (section 11) covers `form_revisions`.

So a version that moves one form's pin asks again for the slot parts whose steps are on a document
type of that form, and for no other part. A later version that names no `form_revisions` keeps every
pin of the version it follows, so a version-only republish keeps every part digest and every
approval, as A21.2 promises, after any number of form revisions loaded in between.

This is a limit once per type: the first version published after this amendment of a type whose
versions pin nothing changes the digest of every slot part whose steps are on a document type with
a form, because those parts carried no pin before, and those parts are asked again once.

### A44.3 What reads the pin

The typed frontier (A12.1), `check(operation)`, and `conform` and `replay` through them, read each
form a version pins at its pinned revision: `forms.subjects` with `revision`, `forms.neighbourhood`
with the node `form_id@revision`, and `forms.check` with `form_id@revision` in `forms`. Places
(A1.4, A15.11) take a pinned form's stating lines from its pinned revision and every other form's
from its current revision. A pinned revision the forms pack no longer returns refuses the read,
naming the form and the revision; the read never falls back to another revision. The untyped
frontier (A15.10) reads current revisions as before. The `form_revisions` reply member (A15.11)
names the revision each read consulted, the pinned one where there is a pin.

### A44.4 contract and check show the pins

`contract` gives `form_revisions`: for each pin, `form`, `revision`, `current` (the form's current
revision at the read) and `superseded` (whether the two differ). A version pinned at a revision older
than the current one, because the call named it, reads as superseded from its publication. A
version with no pins gives `form_revisions` as null and `unpinned_forms`, the forms its steps'
document types have at the read.

Three members share the name `form_revisions` and name one list of pins: as a call gives it, as a
version stores it, and as `contract` reads it. The call member of `define` and `propose` is a list
of `{form, revision}` (A44.1); the published member in a version's bytes is a list of
`{form, revision, document_type}` (A44.1); the `contract` reply member is a list of
`{form, revision, current, superseded}`, as above.

`check(type, mode="sources")` (A39.5) gains `form_revision_superseded`: each pin whose revision is
not current, with the current revision, and each `declared` source (A39.3) whose `form` the
version pins and whose `revision` is not that pin, with the line it is a source of. It gains
`unpinned_forms` as `contract` gives them. Neither list is a disagreement, and neither changes
`disagreements` or `unsourced`.

`contract` also gives the version's `effective_from` and whether it is `in_force` (A44.6).

### A44.5 Acts on one document

Two acts are on one document when both name the same document record by `document`. An act that
names only a `document_type` is on no document for this purpose. Whether an act on a typed
operation should name its document is a separate question (#7780).

A15.4's order and trace key are unchanged, so every trace key taken before this amendment selects
the same group. `operation.trace` gives beside each element `on_document_before`: the elements
whose acts are on the same document as its act and were observed strictly earlier, by
`observed_at` and never `recorded_at`. Two acts observed at the same time are unordered.

`operation.traces` gives per group `on_document_order`: each pair of elements (earlier, later) such
that the group has at least two operations, each of the two elements occurs exactly once in every
operation of the group, their acts are on one document in every operation, and in every operation
the earlier element's act is observed strictly before the later one's. One operation that
disagrees, observes them at the same time, or puts them on two documents removes the pair. Each
pair gives n of N as `traces` counts its group (A15.4).

`propose` for a version 1 (A15.6) reads `on_document_order` beside the trace order: a step's `after`
also names the steps of the elements a pair places before its element with no such element between
them. The `after` line carries the observed source A15.6 gives every line, with the pairs it read.
An order the form graph already gives is not stated twice. Acts on different documents stay
ordered only as A15.4 orders them.

### A44.6 The version in force

`define` and `propose` take `effective_from`, an RFC 3339 time, for the version they publish or
propose; with none it is the time the version is published. It is kept with the version outside
every part digest and outside the digest of the whole, so a version-only republish that names a
new `effective_from` keeps every approval. A version published before this amendment is effective
from its publication time.

Whoever may `define` or `propose` the version sets `effective_from`, and nobody else. Because the
date is outside every digest, the approvers do not approve it: an approval covers what a version
asks, not the date from which it applies. A version's `effective_from` is set once, at the call
that publishes or proposes it: a `define` of a held version naming another `effective_from` is
refused `version_conflict`, writing nothing. To change when work starts on those bytes, publish a
later version; a version-only republish keeps every approval (A21.2). No date makes an earlier
version taken ahead of a later one in force, since `open` selects by version (below). `contract`
takes `as_of`, defaulting to the call's time, and gives `effective_from`, `effective_from_set`
(`{by, at}`: the actor the version records as its publisher, the proposer for a version an approval
published, and the time it was published) and `in_force`, whether the version is in force at that
`as_of`, with the `as_of` it read.

A version is in force at a time T when it is approved (A21.3, read at the call) and its
`effective_from` is at or before T, or when it names no approvers and is in force without approval
as said below. `open(type, as_of?)` with no `version` opens the greatest version in force at
`as_of`. `effective_from` decides only when a version starts: it never puts an earlier version ahead
of a later one that is in force. `as_of` defaults to
the time of the call. `observed_at` stays the operation's own time (A15.1) and never picks the
version: an `open` that states a past `observed_at` and no `as_of` takes the version in force now.
`open` records the `as_of` it read beside the version it took, and every later read and replay of
the operation uses that version. With no version in force at `as_of`, `open`
is refused, writing nothing (`no_version_in_force`, naming the newest published version and whether
it is approved).

`open(type, version)` naming a version that is not approved is refused, writing nothing
(`version_unapproved`), unless the call gives `unapproved: true`; then it opens, and the operation's
header records `opened_unapproved: true`, which `get` and `list` give. Naming an approved version
opens it whatever its `effective_from`. Naming a version that names no approvers and would be in
force without approval at some time opens it with no `unapproved`, and the header records
`opened_unapproved: true`. An operation stays on the version it was opened under when a
later version takes effect (section 9). The typing record (A15.9) still binds only an approved
version.

A `define` of a later version is no longer a way around approval. It still publishes the version, so
a bundle defined into a store (A10) and exported again gives the same bytes. Such a version counts
an approval for a part only when the approval's role is allowed by its own `approvers` (A21.3) and,
for a part the newest approved earlier version has, by that version, as a proposal for it would need
(A21.1). An approval held for an earlier version counts for a part of version N, with no `approve`
call on N, along two paths only. The first is the version N follows: for a part with the same
digest, N counts the approvals that version counted, whether or not that version is approved. The
second is the newest approved version below N, read the same way. So a part N keeps unchanged from
the version it follows keeps that version's approvals even when that version is not approved, as
A21.4 and A37.9 need, and an unapproved version between N and the newest approved version below it
does not cut the second path. A digest last held by an older version and changed since is asked
again: neither path reaches it, so a version that brings back an older version's bytes after an
approved version changed that part is not approved until that part is approved again. A version that
brings back the bytes of the newest approved version below it after an unapproved version changed
them asks nothing new, since the unapproved version never became the approved state. A21.2's
version-only republish still keeps every approval, since the version it follows has the same
digests. Until it is approved it is in force nowhere, `open` takes it only by name with
`unapproved: true`, and it gives no roles to the next proposal: A21.1's roles for a later proposal
are read from the newest version that is approved or was published by an approval. This replaces
A21.3's last sentence.

A version that names no `approvers` is never approved (A21.1). It is in force without approval at T
when its `effective_from` is at or before T and no earlier version of the type names approvers:
`open` with no `version` takes it as it takes an approved version, with no `unapproved`, and the
header records `opened_unapproved: true`. So a type defined with no `approvers` opens as it did, and
its operations show that no approval stood behind them. Once a version of the type names approvers,
every later version is in force only when approved: a later version naming no approvers is in force
nowhere, so a `define` that leaves out `approvers` is not a way around approval either. A version
that names approvers and is not approved is never taken by `open` with no `version`.

This changes `open` for existing callers on a type whose versions name approvers: with no `version`
it took the latest published version, and now takes the greatest version in force. The CHANGELOG
carries this as an upgrade note, and the help of `open`, `define`, `propose` and `contract` says it.

Approvals are rows of their own (A21.3), and no bundle path holds one (A10.1), so neither `export`
nor a bundle carries them. A bundle defined into an empty store publishes every version it gives,
and there each version is approved only by the approvals that store holds. A version that names
approvers is then in force nowhere until its parts are approved again in that store: `open` with no
`version` is refused `no_version_in_force`, and `open` naming it with `unapproved: true` opens it. A
type none of whose versions names approvers opens as it did in the store it came from. This is a
limit: moving a store's types by bundle does not move their approvals (#7779).

### A44.7 Declaration and access

No verb is added. `open`, `define`, `propose`, `contract`, `check`, `trace` and `traces` gain the
members above and keep their classification. The pinned reads go through the forms verbs the
frontier already calls, in the namespace that publishes the type (A12.1).

### A44.8 Acceptance

Point 1:

- Republish: load form F revision 1 under document type D; define type T version 1 with a step on D
  and approve every part. Load F revision 2 with one more required line. Define version 2 identical
  to version 1, naming no `form_revisions`: it pins F at revision 1, every part digest equals
  version 1's, `contract(T, 2)` gives `approved: true` with no `approve` call, and an operation
  opened under version 2 gets no `value_missing` for the new line.
- Moving one pin: version 3 is version 2 with `form_revisions` naming F revision 2, on a type with a
  second step on a document type of another form. Only the slot parts whose steps are on D change
  digest and lose their approvals; the other parts keep theirs, and an operation opened under
  version 3 by name with `unapproved: true` gets `value_missing` for the new line.
- An operation opened under version 1 after revision 2 is loaded gets no `value_missing` for the
  new line. `contract(T, 1)` gives F pinned at revision 1, current revision 2, `superseded: true`,
  and `check(T, version=1, mode="sources")` lists it under `form_revision_superseded`.
- A version named at an older revision reads `superseded: true` from its publication.
- `form_revisions` naming a revision the forms pack does not hold, or a form the version does not
  read, is refused `form_revision_unknown` and writes nothing.
- A version published before this amendment reads current revisions: an operation under it gets
  `value_missing` for revision 2's new line, and `contract` and `check` list F under
  `unpinned_forms`.

Point 4:

- Two or more operations of one group, each with prepare, sign and submit on one document observed
  in that order: `traces` gives the pairs (prepare, sign), (sign, submit) and (prepare, submit) with
  n of N, and the version 1 proposed from the group has sign after prepare and submit after sign.
  The group's trace key is the one taken before this amendment.
- One operation of the group observing sign before prepare, or both at the same time, or on two
  documents: no pair for those two elements.
- A group of one operation gives no pair.
- A record back-dated by `observed_at` is ordered by its observed time, not by when it was recorded.

Point 5:

- Version 1 approved, effective from T1; version 2 approved, effective from T2 later than T1.
  `open` with `as_of` between them opens version 1, and at or after T2 opens version 2.
- An operation opened under version 1 stays on version 1 after T2.
- `open` with no `version` and no `as_of` takes version 1; version 2 is then published and approved
  with an `effective_from` before the call that reads it: `replay` of the operation still gives
  version 1, and the operation's header gives the `as_of` the open read.
- A type defined now naming no approvers, opened with `observed_at` in 2001 and no `as_of`, opens
  with `opened_unapproved: true`; the same `open` with `as_of` in 2001 is refused
  `no_version_in_force`, writing nothing.
- `as_of` before T1 is refused `no_version_in_force`, writing nothing.
- `open` naming an unapproved version is refused `version_unapproved`, writing nothing; with
  `unapproved: true` it opens, and `get` gives `opened_unapproved: true`.
- A `define` of version 3 naming roles of its own is not in force and gives no roles to the next
  proposal until approved under version 2's roles for the parts version 2 has.
- A version-only republish, a new version number naming a new `effective_from`, keeps every
  approval, and `contract` gives `effective_from_set` with the actor and time of that republish.
- Versions 1 and 2 approved, T1 before T2: a `define` of version 1 again with an `effective_from`
  after T2 is refused `version_conflict`, writing nothing, and `open` with no `version` after that
  time still takes version 2.
- Version 3 defined with version 1's bytes after version 2 changed a part: version 3 is not approved
  until that part is approved again, and `open` with no `version` takes version 2.
- Version 3 identical to version 2 (version-only): approved with no `approve` call.
- `contract` gives `effective_from` and `in_force` with the `as_of` it read: false before T1 and
  true from T1 for version 1.
- A type none of whose versions names approvers: `open` with no `version` and no `unapproved` opens
  the version in force, and `get` gives `opened_unapproved: true`. After a version naming approvers
  is published and not yet approved, `open` with no `version` still takes the earlier version and
  never the unapproved one; once it is approved and in force, `open` takes it. A version naming no
  approvers defined after it is in force nowhere.
- A bundle exported from a store where a type's version is approved, defined into an empty store:
  `contract` gives `approved: false`, `open` with no `version` is refused `no_version_in_force`, and
  `open` naming the version with `unapproved: true` opens it. A type with no approvers, moved the
  same way, opens with no flag.

## Amendment 45 (2026-12-12): settling a departure, a field recorded with two values, and the inputs an operation still lacks

**Status**: Accepted 2026-12-12 (#7796). It does not change the status of the base ADR.

Serves #7758 points 2, 3 and 7. Point 2:

> **A departure cannot be settled** (tried). [...] Section 12 calls them historical departures and
> A38.6 lists the kinds; neither gives them an end. Ask: a record item that names one departure (its
> kind and the act's key) with a result, a reason and who decided. `conform` keeps listing it,
> marked settled, and counts it apart from the open ones.

A45.1 to A45.3. Point 3:

> **Two recorded values for one field of one identity differ, and nothing reports it** (tried).
> [...] Ask: a `check` finding that lists the identity, the field and each differing value with its
> change key and the document of that change; and a sentence on whether recording order or the
> newest `source_order` decides the value in force.

A45.4. Point 7:

> **No read lists every outside input an operation still lacks** (tried; read A2.4). [...] Ask: an
> option on `frontier`, or a verb, that lists for the whole pinned version every required field no
> step produces and no record holds, with its slot, supplier and places, and the step that will need
> it.

A45.5.

### A45.1 The settlement record

`record` gains a `settlement` item:

```
{kind: "settlement", key, observed_at?, change?,
 departure: {kind, step?, act?, identity?, rule?},
 result: "accepted" | "not_accepted",
 reason,
 decided_by: {slot, identity?}}
```

- `departure` names one departure as `conform` gives it (section 12, A38.6). `kind` is one of the
  five departure kinds. `act` is the caller key of the act record the departure is about, and is
  required for every kind but `required_step_missing`, which has no act and takes none. `step` is
  required for every kind but `unplaced_act`, which has no step and takes none. `identity` names the
  identity of a step on a repeating slot. `rule` is taken only with `done_while_held` and is the
  `rule` member that departure gives, compared as canonical JSON, since one act can depart under
  two hold rules.
- `result` is `accepted` (the departure is allowed to stand) or `not_accepted` (it was reviewed and
  is not allowed). Either one settles the departure; neither changes what it records.
- `reason` is a non-empty string.
- `decided_by` names the slot whose holder decided, and the identity on a repeating slot. The
  record's `recorded_by` (A11.1) is kept beside it, as on every record.

A settlement is written only on an operation of a type, and is refused on an operation opened with
no type (`settlement_untyped`), since nothing there names a step or a slot. It is checked against
the version the operation pins, and refused, writing nothing, for a step the version does not give
(`unknown_step`), a slot it does not give (`unknown_slot`), an `act` key no act record of the
operation carries (`unknown_record`), or a member the departure's kind does not take, which is
invalid.

The write does not check that the departure exists: whether it does depends on the version a
`conform` call reads and on records written later, so it is decided at the read (A45.2). Two
settlements naming one departure are both kept, and the last in the order records apply (section 9)
is in force.

A settlement is not a fact and not an act. The frontier, `check`, `replay` and `trace` do not read
it, so a settled departure changes nothing the frontier asks or blocks; a hold stays a hold.

### A45.2 What `conform` gives

`conform` of one operation reads the settlements applied as of the call. A departure matches a
settlement when every member the settlement names is equal to the departure's, the act being
compared by its key. A matched departure gains
`settled: {sequence, key, result, reason, decided_by, observed_at, recorded_by}` from the settlement
in force for it; an unmatched one gains `settled: null`. The departure is listed either way, as the
ask says: it stays a departure of the history.

A settlement that matches no departure of the version read is listed under
`unmatched_settlements`, with its sequence, key and the departure it names. That happens when the
call names another version than the one the operation pins, or when a later record moved the
departure (an act now placed, a requirement met).

`counts` gives, for each kind and step, `count` as today and four more members: `accepted` and
`not_accepted`, the departures whose settlement in force gives that result; `settled`, their sum;
and `open`, the departures with no settlement. `settled` and `open` sum to `count`. A departure
reviewed and not accepted is counted apart, since it is the one a reader looks for. `conform` over a
list of operations (A38.5) does the same in its counts and gives no operation id, identity or value,
as A38.7 requires. A settlement is a record, so it moves the population digest.

`operation.export_records` and `operation.import_records` carry a settlement as they carry every
record kind.

### A45.3 The record table

The record kind list in `operation_records` gains `settlement`, and one sequence carries it through
export and import. On SQLite that is the pack's declared table rebuild at boot (ADR-028 Amendment
A7), as A15.3 made it for `goal`, running only while the stored table lacks the new kind. On
Postgres a new migration replaces the kind constraint of the records table. On each store a test
boots the previous release's statements on a scratch store, records through them, then boots this
version on the same store and records a settlement.

### A45.4 The finding `values_differ`

`check` of an operation gives one `values_differ` finding for each field and subject (an identity,
or the operation when a fact names none) for which the fact records applied as of the call hold two
or more distinct values, compared as canonical JSON. A field is compared as recorded, two names of
one field apart, as A43.1 reads it. The finding is:

```
{kind: "values_differ", field, identity,
 values: [{value, in_force, sequence, key, change, observed_at, recorded_by,
           superseded_by, documents: [{act, step, document, document_type}]}]}
```

- `values` holds one entry per compared fact record of that field and subject, in the order records
  apply. The entry for the fact `operation.facts` gives (A43.1) has `in_force: true`. Every other
  entry has `in_force: false`. When the fact in force is a placeholder, every listed entry has
  `in_force: false`. Recording a placeholder requires A18.1 write support.
- `superseded_by` is as A43.2 gives it.
- `documents` lists the acts in the fact's change group (A20.1), including acts recorded after the
  fact in that group. Each entry gives the act's key, its step on a typed operation, the document
  record it names (A15.3 or A46.5) or null, and the document type from the act, the document or
  the step, in that order. On a typed operation an act recorded before typing (A15.9) that names a
  document gives that document's recorded type, and gives its step's type only when it names no
  document or the document has no recorded type. An act placed on several steps gives one entry per step, in placement order.
  An untyped act gives a null step. A fact with no change key or no act in its group gives an empty list.
- A fact with the `placeholder` flag (A18.1) is not compared and is not listed.

On an operation of a type the finding gives the document record an act names when it names one
(A46.5), and the act's step and document type alone when it names none. This closes most of the
limit against point 3 of #7758, which asks for the document each value came from: what remains is
two values recorded from two documents of one document type by acts that name no document record,
which are told apart only by their change and their act (#7780).

The value in force is the last fact in the order records apply (section 9), and only that order
decides it. `source_order` (A2.6) orders the places a missing input may be found in and decides no
recorded value; a caller that wants a document's value to prevail records it again, or settles
which is right by a later fact. The finding reports the disagreement and changes nothing the
frontier reads (A7.4).

The finding is given on an operation opened with no type as well. A35.3's sentence that the
findings of an untyped `check` are `field_not_loaded` alone changes to: `field_not_loaded` and
`values_differ`.

### A45.5 `operation.inputs`

`operation.inputs(operation, as_of?, basis?)` reads one operation of a type and writes nothing. On
an operation opened with no type it is refused (`inputs_untyped`), since no step says what it
needs.

It gives one item for each input of section A2.4 that some step still to be done needs and that is
not to be had inside the operation. A step is still to be done when it is asked and not done: a
step outside the selected variant is not asked (A5.2) and needs nothing; while the variant is
undecided the steps of every variant are read, and each item names the variants whose steps need
it. An input is not to be had inside the operation when no fact holds it, read through the fold
`operation.facts` reads (A43.1), and no step that is still to be done produces it. A producer that
is done and left no fact does not count, as A2.4 says.

```
{field, json_type, slot, identity, bound, by, supplier, places, stated_in_part, produced_by,
 needed_by: [{step, identity, reached, variants}]}
```

- `field`, `json_type`, `by`, `supplier`, `places`, `stated_in_part` and `produced_by` are as
  `input_missing` gives them (A2.4, A1.4).
- `slot` and `identity` name the subject. On a repeating slot the item is expanded per bound
  identity, as A2.4 expands it. A slot with nothing bound gives one item with `identity: null` and
  `bound: false`, since the identities it will need are not known yet.
- `needed_by` lists each step still to be done that reads the input. `reached` is true when the
  frontier gives that step's `input_missing` for it now, so an item every one of whose steps is
  `reached` is the frontier's own `input_missing`, and the others are the inputs it would name
  later.

Items are ordered by field, then the operation before identities, then by identity kind and key.
The reply also gives `operation_id`, `namespace`, `type`, `as_of`, `basis` and `records_applied`, as
`operation.facts` does.

The reply also gives `lines`, the form lines still to be filled. For each document type a step still
to be done names, the verb calls `forms.check` once for each form of that document type, at the
revision the version pins (A44.3), or the current revision where it pins none, with the answers
A12.2 gives from the facts held as of the read. Each `missing` finding gives one entry:

```
{form, revision, line, document_type, about, steps: [{step, identity, reached}]}
```

`about` is the line's subject (A12.1). `steps` lists the steps still to be done that name the
document type, and `reached` is true when the frontier gives that line's `value_missing` now. A line
is listed only when a form's rules ask it under the facts held now: a line a rule asks only after a
later answer is not listed until that answer is recorded, and a line A12.4 leaves out of the
frontier is left out here. Entries are ordered by document type, form, revision and line.

`operation.inputs` is not a declared verb under ADR-007; declaring it is a change of its own. The
gate classifies it `Read`.

### A45.6 Acceptance

- A `done_while_held` departure, after a settlement naming its kind, step, act and rule with
  `accepted`, is listed by `conform` with `settled` from that settlement, and `counts` gives it
  under `accepted` and `settled`, not `open`.
- A second settlement of that departure with `not_accepted` is the one in force, and `counts`
  moves it to `not_accepted`.
- A settlement naming an act of no departure is listed under `unmatched_settlements`.
- `conform` over a list of operations counts settled and open departures and gives no operation id.
- A settlement on an untyped operation is refused with `settlement_untyped`; one naming a step,
  slot, act or rule the version does not give is refused with its code, and nothing is written.
- The frontier of an operation is the same before and after a settlement.
- A settlement written on each store survives export and import, and on SQLite and Postgres a store
  opened at the earlier version takes a settlement after upgrade.
- `permit_fee` recorded as 120 in one change with an act and as 150 in a later change with an act
  gives one `values_differ` listing both values, each with its change key and its act's document
  type, the later one `in_force`; publishing a `source_order` does not change which is in force.
- One value recorded twice gives no finding; a placeholder fact is not compared; an untyped
  operation gives the finding too.
- `operation.inputs` on an operation with three steps, each reading a supplied field no step
  produces and no fact holds, lists the three before the first step is done, with only the first
  `reached`; after a fact for the second is recorded, it lists two.
- An input a step still to be done produces is not listed; one whose producer is done and left no
  fact is.
- A repeating slot with two bound identities gives two items; with none bound, one item with
  `bound: false`.
- A step outside the selected variant needs nothing; while the variant is undecided, a variant
  step's input names that variant.
- A required line of a form on the document type of the third step is listed under `lines` before
  the first step is done, with that step not `reached`, at the version's pinned revision; after a
  fact answers it, it is not listed.
- A line a rule asks only when a yes/no answer is no is not listed while that answer is not
  recorded, and is listed once it is recorded as no.
- On an operation of a type, a `values_differ` entry gives the document record an act names when it
  names one (A46.5), and the act's step and document type alone when it names none.

## Amendment 46 (2026-12-12): a type named by a name it is known as, a step asked per a second slot, the members no part covers, a replaced occupant, the document an act is on, and comparing a fact

**Status**: Accepted 2026-12-12 (#7796). It does not change the status of the base ADR.

Serves #7784 items 2, 3, 4, 10, 12, 15, 16 and 17, and states the lines that items 5, 6, 8, 9, 11
and 13 change. Item 17 is answered here and builds nothing.

### A46.1 A type named by a name it is known as

`operation.open` and `operation.resolve` take `known_as: {vocabulary, name}` in place of `type`.
A call that gives both, or a `known_as` with a member missing or empty, is refused `type_shape`,
writing nothing. The lookup is an exact match of the pair against the `known_as` entries of every
type published in the namespaces the call reads, with no fold of case or space and no term list.
Each type is read at its version in force at the time of the call (A44.6), or at its newest
published version when no version of it is in force, so a new type can still be found to approve
it. A later version defined and not approved is in force nowhere, so its `known_as` names nothing
until it is approved: defining a version is no way around approval by name. The lookup over those
versions gives:

- One type matches: the call goes on as if it had named that type's id.
- No type matches: `type_not_found`, naming the vocabulary and the name.
- Two or more types match: `known_as_ambiguous`, naming each matching type's namespace and id,
  writing nothing.

A name never becomes an id. The operation's header, its records and every reply name the type by
its namespace and id, and nothing stores the pair. For a type, section 7's "resolving a name is a
key lookup" is this lookup.

### A46.2 A step asked once per identity of a second slot

A3.5 and A5.1 hold: a unit is read from a step's `by` slot, and no unit is asked per two slots.
Section 3's sentence "A step declared on a repeating slot is expanded per bound identity of that
slot, and per pair when it names two repeating slots" is read as: a step is expanded per bound
identity of its `by` slot when that slot repeats, or of its `per` slot when it names one, and never
per pair.

A step takes `per: <slot>`, naming one repeating slot other than its `by`. The step is then asked
once for each identity bound to the `per` slot, each unit owed by the one identity its `by` slot
holds, and a frontier item carries the `per` identity it was expanded for as it carries a repeating
`by` identity. `define` refuses, writing nothing:

- a `per` that names no slot (`unknown_slot`);
- a `per` slot that does not repeat (`per_not_repeating`);
- a `per` that names the step's own `by` slot, and a `per` on a step whose `by` slot repeats
  (`step_per_shape`, naming the step).

An act for such a step names the identity it is for in `for`. `record` refuses, writing nothing, an
act on a step with `per` that gives no `for` (`act_for_missing`), one whose `for` is not bound to
the `per` slot as of the act's observed time (`act_for_unbound`), and an act on a step without `per`
that gives `for` (`act_for_unexpected`). `per` is part of the step in the slot part's content
(A21.2) and is left out of a step's definition bytes when not given, so the digest of a type that
uses none does not change.

The clerk updates each permit: slots `clerk` (holds one) and `permit` (repeats), step
`clerk-updates-permit` with `by: clerk` and `per: permit`. With permits `p1` and `p2` bound, the
frontier asks two units of the step, each owed by the clerk, one for `p1` and one for `p2`. An act
by the clerk with `for: p1` makes the first done and leaves the second owed.

### A46.3 The members no part covers

A21.1's parts gain one, `members`. Its content is every member of the type's definition that no
other part covers: among them `reopens`, a declared fact that no rule, variant or requirement reads,
and a status word nothing reads. Its digest is taken as A21.2 takes every part's, from the name
`members` and that content. A member that a later amendment adds to the type and no other part
covers is in `members` by this rule.

`approved: true` needs `members` approved, as it needs every other part (A21.3). There is no
grandfathering: a version published before this amendment has a `members` part, no approval held
covers it, and so the version reads `approved: false` and, when it names approvers, is in force
nowhere (A44.6) until `members` is approved. `contract` lists each part of a version that no
approval covers as `{part, digest, roles}`, `roles` naming who may approve it (A21.1), so the call
that clears it, `approve(type, version, part, part_digest)`, can be written from that entry alone.
This is the first line of the upgrade notes of the release that carries it.

### A46.4 Replacing the occupant of a slot that holds one

A binding item takes `supersedes: <sequence>`, naming the binding record it replaces, on a slot
that holds one identity. The new record binds its identity, and the record it names stops applying
from the new record's observed time in section 9's order. `record` writes the new record's
`supersedes_sequence` from `supersedes`, so an export carries it as `import_records` already takes
it (A24.2), and the frontier, `get` and `list` read the slot as held by the new identity. Units the
old occupant owed and did not do are owed by the new one from then; acts the old occupant recorded
stay. `record` refuses, writing nothing:

- `supersedes` on a repeating slot (`supersedes_on_repeating_slot`);
- a sequence that is not a binding record of the same slot of this operation, or one that a record
  already supersedes (`supersedes_not_current`).

A binding of another identity to a slot that holds one, with no `supersedes`, is refused
`slot_holds_one` as before.

### A46.5 The document record an act is on

A20.3's default stays: an act on a typed operation names no `document_type`, and its step gives it.
An act on a typed operation may name `document: <sequence>`, a `document` record of the same
operation whose `document_type` is the step type's document type. `record` refuses one naming no
document record of the operation (`act_document_unknown`) or a record of another document type
(`act_document_type_mismatch`), writing nothing.

A `document` item takes `supersedes: <sequence>`, naming an earlier document record of the same
document type on the operation; `record` refuses any other sequence (`supersedes_not_current`). An
act that named the superseded record no longer makes its unit done from the superseding record's
observed time, so the step is owed again. An act that named no document is not affected, and A44.5
reads two acts naming one record by `document` as on one document.

### A46.6 Why a `hold` or `require` rule does not fire

A read only: what the frontier asks, holds and owes does not change. For an asked unit whose step
has an active `hold` or `require` rule that does not fire for it, the frontier item gives

`not_firing: [{rule, kind, alternatives: [{index, absent: [{field, slot?}]}]}]`

with `rule`, `index` and `absent` read as A14.2 reads them for an `activate` rule and `kind` the
rule's kind. A rule is listed only when at least one of its alternatives has a non-empty `absent`,
so the list names the rules a fact not yet recorded could make fire. A caller that treats an
unknown fact as a stop reads it; the unit stays owed.

### A46.7 Comparing a fact

A fact term takes, in place of `equals` or `one_of`, one of `at_least`, `at_most`, `greater_than`
and `less_than`. Its value is a literal or `{field, slot?}` naming another fact. The term is taken
only on a field whose declared value type (A4.1) is number or date, and the other field, when one
is named, must have the same value type. `define` refuses, writing nothing, such a term on a field
of another value type, text and choice among them (`comparison_value_type`), and a literal that is
not a number for a number field or a date (ADR-223 Amendment 15) for a date field
(`comparison_literal`). Numbers compare as numbers and dates as calendar days. A term whose fact,
or the named field's fact, is absent does not hold, and `absent` lists it as A14.2 and A46.6 do.
Section 4's "two facts compared under the field's comparison" is this term with a `{field}` value.

### A46.8 Elapsed time

Elapsed time stays outside the type. A type states order (`after` and the edges A2.3 derives) and
the age a requirement may have (`max_age`). A least or greatest time between two steps is the
caller's to compute from the times every record carries; no term or step member is added.

### A46.9 Lines the operation fixes change

- A1.2: a slot that declares a kind takes an identity of that kind alone. Both kinds are read in
  the term lists of the namespace that publishes the type, so an alias of the slot's kind is taken
  and a kind no list holds is refused (`slot_kind_mismatch`, naming the slot, its kind and the kind
  offered). A slot that declares no kind takes any identity. `import_records` keeps a binding as
  written, so a binding held before this amendment stays.
- A8.2: `digest` is `<algorithm>:<hex>`, the algorithm one of `sha256`, `sha384`, `sha512` and
  `blake3`, the hex lowercase and of that algorithm's length. Any other text is refused
  `digest_shape`, naming the accepted algorithms.
- A15.6: a version 1 proposed from traces declares in `status_words` every word an operation of the
  group observed.
- A24.1: the header, with the members A44 gives it, gains `records`, the number of records the
  operation holds, of every kind, and `last_recorded_at`, the latest recorded time among them, null
  when it holds none.
- A24.2: `list` takes `type`, the operations opened with that type id or typed by a typing record
  naming it, and `parent`, the operations opened under that operation; `traces` takes `identity`,
  as `list` does. Each filter is applied in the store's query, so `traces` counts its limit after
  it.
- A refusal an operation verb gives arrives with kind `invalid_input` and its code in `code`,
  whether it is found before the write or inside the transaction that writes the records.

### A46.10 Acceptance

- `known_as`: a type T published with `known_as: [{vocabulary: "agency", name: "permit"}]` opens by
  that pair, and the header names T's id. The pair in another vocabulary is `type_not_found`. A
  second type in another namespace the call reads, with the same pair, makes the call
  `known_as_ambiguous`, naming both namespaces, with nothing written. `type` and `known_as`
  together are `type_shape`. T version 1, approved, has `known_as` (agency, permit); version 2,
  defined and not approved, has (agency, licence) in its place: (agency, permit) opens T at
  version 1, and (agency, licence) is `type_not_found`.
- `per`: the clerk case above. A `per` naming `by`, a `per` on a step whose `by` repeats, and a
  `per` slot that does not repeat are each refused at `define`. An act with no `for`, with a `for`
  not bound to `permit`, and with `for` on a step without `per` are each refused, writing nothing.
- `members`: type T version 3 approved in full; three later versions published by an actor on no
  approver list, one removing a declared fact nothing reads, one removing `reopens`, one pointing
  `reopens` at another step. Each reads `approved: false`, the five other part digests equal
  version 3's, and `contract` lists `members` with its digest and roles. A version published
  before this amendment reads `approved: false` until `members` is approved.
- Hand-off: slot `clerk` holds one, `c1` bound at sequence 3; a binding of `c2` with
  `supersedes: 3` makes the frontier owe the clerk's open units to `c2`, an act by `c1` recorded
  earlier stays done, and the export carries `supersedes_sequence: 3`. The same item on a
  repeating slot is refused `supersedes_on_repeating_slot`, writing nothing.
- Document: a sign act naming document record 5 is done; a document record superseding 5 makes
  the sign step owed again; an act naming no document is unaffected; an act naming a record of
  another document type is refused.
- `not_firing`: a `hold` rule whose `when` reads an unrecorded yes/no fact lists the rule with the
  field under `absent`; recording the fact as false removes the entry; the unit is owed in each
  case.
- Comparison: `amount at_least 1000` holds at 1000 and not at 999; `due_on less_than
  {field: "filed_on"}` compares as days; the term on a text field or a choice field is refused
  `comparison_value_type`; with `amount` absent the term does not hold and is listed under
  `absent`.
