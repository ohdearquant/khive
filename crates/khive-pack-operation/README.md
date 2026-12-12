# khive-pack-operation

Operation graphs for khive. An operation type is published once, as data: its slots (who or
what takes part, one identity or many), its steps (which slot acts, after which steps, whether
every identity of a repeating slot must act or one is enough) and the rules that activate, skip, hold or require a
step on recorded facts and on other steps. Each step is published as its own step type, and the
operation type pins each one by digest.
Versions, including step-type pins and the source order, take JSON integers, while rule conditions
keep `1` and `1.0` distinct in the definition digest.

`operation.define` accepts at most 1024 entries in each goal list and word list. Both the
submitted list and its compiled form must fit in 262144 bytes as compact JSON. A list over
either limit is refused and the call publishes nothing.

These fields describe the type published by `operation.define`.

- `outcome: true` belongs on exactly one entry of `steps`. It defaults to `false`. The frontier
  reads the operation as complete when that outcome step is done.
- A step's `act` names its act type, such as `sign`. It defaults to the inline step's `name`.
  A standalone step type defaults `act` to its `name`, which itself defaults to its `id`.
  A pinned step inherits the act from its published step type.
- `steps` lists declarations. Explicit `after` prerequisites and dependencies derived from
  `requires`, `produces` and `supplies` determine step order. `define` refuses cycles.
- A rule's `status` is `proposed`, `active` or `retired`, defaulting to `active`. Only active rules
  are evaluated. Its `owner` is an opaque reference to the person responsible. `hold` requires an
  owner and names it in the frontier's `held_by`. Other actions may omit it.
- An observation term in a rule's `when` or `unless` may name a producer slot with `by`:
  `{observation: {word, slot?, by?}}`. An observation item may carry `by: {kind, key}` naming
  the identity that produced it, as asserted by the caller recording the observation. This is not
  derived from the recording actor. The term holds only if that identity matches the identity bound
  to the slot when the frontier is read, even if the binding was recorded later. An unbound slot
  or an observation without `by` does not meet it. A repeating `by` slot must be the slot the step
  or requirement is asked per; it then names that unit's identity. Without `by`, the term is
  unrestricted by producer identity. `slot` still names the subject of the observation, and
  `producer` remains free text. An undeclared `by` slot is refused as `unknown_slot`.
- Type-level `requirements` contain `{name, level, resolved_by, per?, holds, max_age?}`.
  `level` is `hard`, `soft` or `advisory`. `resolved_by` names the resolving slot. `per` names a
  repeating slot and asks the requirement once per bound identity. `holds` is one conjunction.
  `max_age` maps fact field names to durations such as `P30D`, using days, hours, minutes and
  seconds. These produce `requirement_unmet`, `requirement_unknown` or `fact_stale` findings.
  A requirement reports these findings; a rule with `action: "require"` names it in
  `requirement` to hold back its step. Omitting that rule's `when` makes it apply whenever
  `unless` does not hold. A step's separate `requires` entries describe input values as
  `{field, slot?, value_type}`; products also name fields, as `{field, slot?, class}`.
  The `value_type` must match the loaded field, including `boolean` and `list`.
- A `hold` rule has `{step, action: "hold", owner, when, unless?}`. An observation that meets
  `unless` lifts the hold. The frontier reports the held act as `act_blocked` with `held_by`
  naming the owner. A held act can still be recorded and counts; conformance lists it as
  `done_while_held`.

An operation is opened in the caller's namespace against one pinned type version, never in the
namespace that holds the type. It grows only by appended records (bindings, facts and acts),
each with the time it was observed and the time it was recorded. Records are never changed or
removed, and a caller key makes a retry land once. One `operation.record` call takes at most
1000 items, and a fact's value at most 8192 bytes as JSON; a call over either limit is refused
(`too_many_items`, `fact_value_too_large`) and records nothing.

An operation type may declare the facts it takes (`facts: [{field, slot?, json_type}]`): a loaded
field by its canonical name, about the operation or about the identity bound to a slot, and the
JSON type of its value (`string`, `number`, `boolean`, `object` or `array`). `operation.record`
then refuses a fact about any other field or subject (`unknown_fact_field`) and a value of
another JSON type, `null` included (`fact_json_type_mismatch`), and writes nothing of the call.
`operation.define` refuses such a type when its rules, requirements or steps read or write a fact
it does not declare. A field name matches exactly as declared. A type without `facts` takes a
fact about any field.

A `boolean` form field can be declared as a `boolean` fact, and a `list` form field as an
`array` fact. The declared JSON type is checked against recorded values; it is not checked
against the form field's value type when the type is defined.

`operation.frontier` reads, as of a time, every act owed now and who supplies it, every act
blocked and what it waits on, and every required slot nobody has bound yet, grouped by
supplier. A step every rule skips is bypassed, and the steps after it wait on what it waited on.
An act on a step whose required slot nobody has bound is refused as `act_slot_unbound`; a
binding earlier in the same call counts.
An applying, non-void act is proof that its step was done; there is no option to demand a second
confirmation. On a type with variants, an act naming its `step` can share a record call with
facts. A new act given by act type cannot share a call with another new record except goals
(`act_placement_mixed`).

A step type, or an inline step, may name `via`, the non-repeating slot whose system carries
its act. A pinned step inherits its step type's carrier and cannot override it
(`pinned_step_shape`). An undeclared carrier is refused as `unknown_slot`, and a repeating one
as `via_repeats`. Each `act_owed`, `act_blocked` and `input_missing` item of the step carries
`via: {slot, identity?}`; the identity is present only when bound. `group_by="via"` groups those
items under the carrier, keeping the usual supplier grouping for items without one. The default
supplier grouping and `group_by="by"` are unchanged. An act record takes no `via` field. The
same carrier appears on each `steps[].units` entry and on each existing void-history row.

`steps[].units` follows the identities' first applying binding under the read's basis:
observed time then sequence, or recorded sequence. Repeated bindings do not move a unit.
Each entry gives `identity` when bound and `asked`. An asked unit with its own applying,
non-void act gives `basis: "recorded"` and that act's `sequence`. Otherwise a later live act
may make it done with `basis: "inferred"` and `inferred_from: {step, identity?, sequence}`;
an inferred unit has no own `sequence` member. An own live act always wins, even when the
inference source applied earlier. A unit with neither has no basis or evidence members.
The top-level `acts: {recorded, inferred}` counts asked done units, not records. A skipped or
nonactivated unit carries no basis even when a record names it. Existing `not_asked` and
recorded void-history rows retain their meaning; formerly inferred units gain no synthetic
void history.

Inference follows `after` and `derived_after` through every intervening step of the selected
variant, including skipped or nonactivated steps. Such intermediate units remain not asked.
A later unit asked once infers every earlier asked unit, including every identity in a repeating
slot. A repeating unit infers only earlier units of its own identity in the same slot and
units asked once. Evidence comes from the earliest eligible live source act under the read's
basis. A void source provides no evidence; a reopening of an earlier unit requires evidence
after that observation. No inferred act is written, no Fact value is manufactured, and unknown
requirements remain unknown. `operation.check` compares a Fact against the source record when
its required earlier unit is inferred.

An operation type may declare `variants: [{name, when, steps}]`. A selector's `when` is one
conjunction; the first holding selector chooses the variant. A selector missing a field or check
without a failing term stops selection with `variant_undecided`; all failing selectors give
`variant_none`. The frontier
asks the common steps and the selected variant's steps. While selection is unresolved, a common
step after a variant step waits on the variant item. Once a variant is selected, predecessors
excluded by that choice do not block later steps. Requirements apply under every variant.

A `variant` record names `{variant: "name"}` alongside its `kind`, caller `key` and optional
`observed_at`, and pins that choice until a later pin. An unknown name is refused with
`unknown_variant`. Acts outside the selected variant are retained and count once a choice includes
their step. The frontier's `variant` reports its `name`, selection `by`, `since` and cited
`records`. Selector fields resolve through the Forms vocabulary, including named conditions, and
missing fields list their known places. Types without variants preserve their definition digests
and frontier shape.

A step type, or an inline step, may name its missing-input codes with
`gap_codes: [{code, field, slot?, party}]`. The field and optional slot select one of its
`requires` entries. An operation type may code its requirement gaps with
`gap_codes: [{code, requirement, state, party}]`, where state is `unknown`, `unmet` or `stale`.
The party is a declared slot. A code may cover several selectors if every occurrence names the
same party; two codes on one selector, or one code with two parties, are refused as
`duplicate_gap_code`. A pinned step inherits its codes and cannot override them.
When any code is declared, `input_missing`, `requirement_unknown`, `requirement_unmet` and
`fact_stale` items carry `gap: {code, party}` when matched or `gap: null` otherwise, and
`uncoded` counts unmatched items. Types with no codes keep their existing reply shape and
stored definition digests.

`operation.check` reads, as of a time, what is out of order in an operation's records. A facts
entry may name `after: [step, ...]`, the steps of the type its fact is recorded after. A fact
recorded before an act of such a step is a `fact_before_step` finding, which names the fact, the
step and the step's earliest act not voided, or `null` when it has none. The fact is compared with
each asked unit of the step, or only with its own identity's unit when it is about an identity
bound to the slot the step is asked per; a unit a rule skips or does not activate is not
compared. `operation.define` refuses a step in `after` that the type does not declare
(`unknown_step`), and an empty list or a step named twice (`invalid_document`). The frontier
reports no finding.

A step or step type may name the document type it acts on (`document_type`), and a slot may name
the issuer classes whose documents the identity bound to it issues (`issuer_classes`).
`operation.define` refuses a document type the forms pack has not loaded in the publishing
namespace (`unknown_document_type`), because document types load before the operation types that
name them. It also refuses an empty `issuer_classes` (`invalid_document`) and a class given twice,
by two slots or by one (`duplicate_issuer_class`). `operation.record` takes a `document` record
(`document_type`, `reference`, `digest`, `issued_by?`, `issued_on?`) and refuses a document type
that is not loaded where the operation's type is published. When a step that acts on a document
type is owed, blocked or held and has no act, the frontier reads the requiring lines of that
type's forms, each from the current form revision: the one with the greatest stored creation
time, with ties broken by the greater revision string in byte order. A missing revision string
ranks below a present one. Reloading an existing revision does not change its stored creation
time or make it current. The frontier reports `document_missing` for each line that owes a
document as `forms.check` reads its necessity (`required`, `at_least_one_row`,
or `one_of` when no line of its group on that form revision is met) and that no document record
of the required type meets as of the time asked; an `optional` line owes nothing, and the item
names the group of a `one_of` line. A document type the frontier must read that the forms pack
does not return where the type is published is refused (`unknown_document_type`), as
`operation.record` refuses it. The item names the
line, the steps that lead to it, and the supplier: the slot whose `issuer_classes` hold the
required type's issuer class, with its first bound identity, or else the class alone. An owed act
of a step that issues the missing type, owed by the same supplier, is carried in the item as
`issued_by_step` and is not listed again. Once the outcome step is done, no document item is
reported.

When a slot holds the issuer class of the required type, a document record meets the line only
when its `issued_by` is an identity bound to that slot as of the time asked; while the slot is
unbound nothing meets it, and a record already held meets it from the first read at which the slot
is bound to the identity it names. Records of the type that do not meet the line are listed on its
`document_missing` item as `unattested`, one `{sequence, issued_by, recorded_by}` each in sequence
order, and the field is absent when there is none; the item is otherwise unchanged, so a step held back for the line stays held back. A
`one_of` line is met through its group only by a line met this way. `issued_by` is still the
caller's statement: the pack does not link an actor to the identity bound to a slot.

A step or step type that names a document type may also give `documents_required: true`;
`operation.define` refuses it without `document_type` (`invalid_document`), and a pinned step
gives neither (`pinned_step_shape`). A unit of such a step with no act is held back while any
requiring line of its type gives `document_missing`: the frontier lists it as `act_blocked` with
`documents_unmet`, one `{document_type, line, supplier}` per such line, and groups it under each of
those suppliers as well as under the suppliers of the steps it waits on. The step's status is
`blocked` when every asked unit without an act is held back. The hold refuses nothing: an act
recorded on a held unit counts.
To order an earlier step that produces a required document, give that step the document's
`document_type` and name the step in the later step's `after`.

Every record keeps `recorded_by`, the actor whose call wrote it, in `operation_record_actors`, a
table beside `operation_records` that refuses an update, a delete and a second row for one record.
It is outside the payload and its digest, so a replay of a caller key by another actor writes
nothing and names the first actor. The reply of `operation.bind` and each entry of `recorded` in
the reply of `operation.record` give it, and a `fact_before_step` finding gives it in `fact` and in
`act`. A record written before the pack kept actors has none, and every read gives it as `null`.
Who may record is unchanged: `recorded_by` attributes a record and refuses nothing.

A slot may name the kind and role of what fills it, with an optional qualifier, or be defined by
a relation to another slot (`defined_by: {relation, slot}`), such as the party that owns what is
in slot `parcel`. Kinds, roles and relations are the forms pack's terms: the operation pack is
selected beside `forms` and `kg`, and `operation.define` refuses a slot whose kind, role or
relation the publishing namespace has not loaded.

A rule's fact term reads a fact about the operation when it omits `slot`. A term naming the step's
own slot reads the identity for that step instance. For any other named slot, it reads the first
distinct identity bound to the slot in the history used for this frontier. `operation.define`
refuses a fact term on a different repeating slot (`fact_term_outside_expansion`). The default
history order is observation time, then record sequence. With `basis="recorded"`, history uses
record sequence. An unbound slot has no fact, so an absence test can succeed. Fact field names
match the written record's `field` exactly.

`operation.resolve` says which slot of a type each subject of a loaded form fills, and how it was
found. In order: a recorded decision; the subject's kind and role, where a subject with no
qualifier takes the slot with none, a qualifier equal to a slot's takes that slot, and a counting
qualifier no slot carries takes the slot with none; a relation to a subject that fills the slot
another slot is defined by; and a carrying relation to a subject that has a slot, which gives
that subject's slot. A subject offered more than one slot, or reaching a slot that does not
repeat beside another subject, is `undecided` with its candidates, and a subject nothing reaches
is `no_slot`. The latest type version and the current form revision are read unless others
are named. The current form revision is selected by greatest stored creation time, with ties
broken by the greater revision string in byte order. On an operation opened with no type,
`operation` is given in place of `type`, and the
slots are the operation's bindings: each distinct slot name, kind, role and qualifier among them,
every one repeating, with nothing placed by relation and no decision read.

`operation.decide` records, with a reason, that subjects of a form fill one slot or are not of
the type. A decision is kept beside the type, in the namespace that publishes it, and is never
changed or removed; a later decision naming a subject supersedes the earlier ones for that
subject. It keeps applying to later type versions and form revisions while its subject and its
slot exist. When its slot is gone, the subject is offered what the other rungs would offer and
the decision is named as lapsed; when its subject is gone, the decision is listed under `lapsed`.

`operation.export_records` writes operations and their records as one document: every operation
of the caller's namespace, or those named by `ids`, or those of one `type`. `operation.import_records`
writes such a document into another store in one transaction, keeping every time and actor the
document gives, after checking each record's digest against its payload and that the store
publishes each pinned type under the same digest. A record whose item stated no observed time is
told apart by its digest, so it becomes an item again without one. Exports are bounded to 10,000
operations, 10,000 records and 4 MiB of payload; namespace and type selection stop reading
operation rows at the first overflow witness and refuse instead of returning a partial document.

Import refuses unknown members of each record payload, while preserving known optional fields,
`change` and the opaque JSON inside a fact's value. It does not run current record admission
again. An existing operation id in a namespace the caller reads is refused as `operation_present`;
a collision outside that read scope receives `not_found`, naming only the supplied id. Operation
ids remain globally unique, and import never replaces a held operation.

`operation.trace` orders at most 1024 elements. A trace with more is refused as
`trace_too_many_elements`, naming the count and the bound.

| Verb                       | Writes                                            |
| -------------------------- | ------------------------------------------------- |
| `operation.define`         | operation types and their step types              |
| `operation.open`           | an operation and the bindings known when it opens |
| `operation.bind`           | one binding                                       |
| `operation.record`         | bindings, facts, acts and documents               |
| `operation.frontier`       | nothing                                           |
| `operation.check`          | nothing                                           |
| `operation.resolve`        | nothing                                           |
| `operation.decide`         | one decision                                      |
| `operation.export_records` | nothing                                           |
| `operation.import_records` | operations and their records                      |
| `operation.trace`          | nothing                                           |
| `operation.traces`         | nothing                                           |
| `operation.list`           | nothing                                           |
| `operation.get`            | nothing                                           |
| `operation.propose`        | a kg proposal and one row of its proposal index   |
| `operation.contract`       | nothing                                           |
| `operation.approve`        | one approval; the last of a proposal publishes it |
| `operation.conform`        | nothing                                           |
| `operation.replay`         | one scoreboard row                                |
| `operation.facts`          | nothing                                           |

## Rust history measure

`OperationPack::measure_conformance(operation, document, as_of_us, registry, token)` measures
one caller-visible operation against an unpublished candidate in the caller's namespace. The
candidate uses the existing `operation.define` document grammar and must contain exactly one
operation type. Definition checks, Forms reference checks and pinned step-type digest checks
run as usual; the measure publishes no definition, changes no working graph and appends no record.

The observed-time cut uses sequence order to break ties. Acts given by act type are placed
again against the candidate's selected variant at that full read, ignoring their old stored
step list. Historical comparisons then read only records before each act, using that selected
candidate variant. The result's `departures` identify unplaced acts, unsatisfied predecessors
or inputs, acts done while held, applicable unmet requirements, and final required steps with
neither recorded nor inferred completion. Historical items retain their actual sequence,
observed time and recorder (null for legacy records with no recorder). An untyped sent-back observation's explicit `about` keys void exactly the named acts once
both the observation and target are in the cut, including when the observation is backdated;
other acts with different keys remain live. Historical departures still inspect the actual acts.
A document hold does not produce a departure.

The staged measure refuses more than 4096 applying records or more than 1,000,000 estimated
replay work units, including checked-arithmetic overflow, before returning any report. It never
truncates a history. Work counts two full reads plus each act's strict prefix, with a second
common-history prefix pass when selecting among variants, weighted by steps, rules, requirements
and expanded condition leaves. These are internal implementation limits,
with no configurable verb parameters.

This is the internal Rust component for a proposal's measure. It registers no MCP verb and
has no published-type, proposal selector or population aggregation interface; those callers
remain separate work. Its JSON result is not a published `operation.conform` response contract.

## Rust published projection

`OperationPack::project_contract(type_id, version, type_namespace, token)` reads a published
operation type at the exact positive version given. It searches only caller-visible namespaces;
a type found in more than one requires an explicit visible namespace. The caller may project a
type published in its own namespace. Opening an operation there remains refused.

The projection retains all compiled operation members, including slots, requirements, rules,
conditions and variants. Its steps follow explicit and derived predecessors, with declaration
order breaking ties; each step reference includes its complete pinned step definition, including
its carrier. The result names the outcome and publication namespace and retains the original
operation-definition digest. That digest covers the stored definition, not the expanded view.

The read verifies definition and step pins without an operation instance or a live Forms lookup.
Later publications and working-graph edits do not change a pinned projection. It writes nothing.
This is a Rust component with an internal JSON representation. The registered `operation.contract`
verb reads a published version through it and adds each part's digest and approvals; a proposal's
candidate is read from the kg change set instead.
