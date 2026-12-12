# ADR-223: Forms Document Types

- **Status:** Accepted 2026-11-28 (#6939)
- **Date:** 2026-11-27
- **Grounding commit:** `838beb7e5ab97299416b44e3cae7eab18e78244a`
- **Serves:** issue [#6892](https://github.com/ohdearquant/khive/issues/6892) section 3 (part 2 of
  the forms work: document types)
- **Relates to:** [ADR-222](ADR-222-operation-graph.md) (section 14, question 2: the document type
  lives in the forms pack as the parent of `form`, in its own forms pull request),
  [ADR-221](ADR-221-entity-keys-and-aliases.md) (the content key a node is found by)

It does not change the status of any other record.

## Context and scope

Issue #6892 section 3 asks the forms pack to say what kind of document each form revision is,
where documents of that kind come from, which values a document of a kind carries printed on it,
and which documents a form asks to have attached. ADR-222 section 14 placed the document type in
the forms pack and left the rest to the forms pack, whose decisions it does not take (its context
section). This record decides how a document type is stored, what `forms.load` takes, and what
`forms.check` and `forms.lint` do with it.

Facts at the grounding commit:

1. Every forms node is a `concept` entity told apart by `entity_type` and found by a content key
   computed from its properties (`Graph::key` in `crates/khive-pack-forms/src/store.rs`). Export
   and replay walk the pack's list of types and that key, so a new type in both is exported and
   replayed with no other change.
2. A form item carries an `item_kind`. `forms.check` asks only items whose kind asks for a field,
   so an `attachment` item is never asked and no answer attaches a document.
3. `contains` is an existing relation with endpoint rules in the pack: a `form_issuer` contains its
   forms.

## Decision

### 1. A document type node

A tenth forms type, `document_type`, is a `concept` entity stored as the form node is, with
`document_type_id`, a name, an `origin` (`applicant`, `third_party` or `work`) or, in its place,
`system: true`, and an optional `issuer_class`. Its key is `document_type:<document_type_id>`, so a namespace holds one per id. A
document type contains its form revisions by the existing `contains` relation, under one added
endpoint rule (`document_type` contains `form`); no relation is added. A revision stays a `form`
node whatever its type, because renaming a stored type would break loaded stores.

### 2. Load declares the type or mints one

`forms.load` takes an optional `document_type` object, `{id, name, origin, issuer_class?}` or
`{id, name, system: true, issuer_class?}`. A declaration carries an origin, or `system: true` in its
place, as ADR-222 Amendment 1 A1.4 point 2 decides. A system type has no origin, and its lines only
state: a load or `forms.add_item` that gives a form of a system an asking or requiring line is
refused. A type minted for a loaded form is never declared a system, because its forms were loaded
as forms to fill in.

- When it is absent, the load mints a type whose id is the form id, whose name is the title, whose
  origin is `applicant`, and which carries `minted: true`. The origin is a guess, and the mark keeps
  the guess from reading as a declaration. A later revision of the same form id reuses the type.
- A declaration whose id names a minted type replaces the guess: the name, origin and issuer class
  become the declared ones and the mark is dropped.
- A declaration whose id names a declared type must agree with it in name (compared case- and
  space-folded), origin and issuer class. Otherwise the load is refused, and the message gives both
  sides. A load is one transaction, so a refused load writes nothing.

The mark is a property of the node, so export and replay carry it.

### 3. What a line does with its field

An item gains `relation`: `asks` (the default, and every item loaded before this record), `states`
or `requires`.

- A stating line is a value every document of the type carries printed on it, such as the
  holder's name on an identity card. It names the subject it is `about` and its field, and nothing
  more: a stating line that gives `filled_by`, `necessity`, `group`, `known_to` or `document_type`
  is refused at load, never read past, and so is one whose item kind asks for no field.
  `forms.check` never asks a stating line, and an answer keyed to one comes back unplaced with a
  reason that names the line as stating.
- A requiring line is an `attachment` item that names, in `document_type`, the id of the type of
  document it takes. It keeps `filled_by` and `necessity` as an asking line does, both validated at
  load. The type it names must already be loaded and must not be its own form's type (the declared
  type, or the form id when none is declared); otherwise the load is refused. Two types that
  require each other therefore cannot both load. That is chosen: a cycle of required attachments
  has no first document to load.
- An asking line that names a document type is refused.

`forms.check` reports nothing for a requiring line yet, because no answer attaches a document, so a
silent check on one is not a satisfied one. The missing and satisfied findings for it land with
#6892 part 3, where an instance can attach a document.

### 4. Lint

`forms.lint` lists `minted_document_types`, each with its id, and `forms_without_document_type`,
the form revisions no type contains (loaded before this record). Both list what was guessed or not
yet said, not what is broken, so neither counts against `clean`. `missing_source` treats a document
type as it treats an issuer: it is sourced when it contains a form. `missing_required` asks a
document type for its id and its origin, and asks a system for its id alone.

### 5. Left out

Mapping a field of one document type to another waits for ADR-222's build order item 5. The read
of which types state a field for a subject is ADR-222's (Amendment 2, A2.8), not this record's. No
confidence is stored on a type or a line.

## Migration

None. A store keeps its forms as they are. A form revision loaded before this record has no type;
`forms.add_item` treats it as its own type by its form id, and lint lists it.

## Acceptance

`crates/khive-pack-forms/tests/document_types.rs`, on a fixture with one type, an identity document
of origin `third_party`, whose form states the holder's legal name and date of birth and which an
application form requires attached:

- A declared type contains its revision by `contains`, and the export shows that edge.
- `forms.check` never asks the stating lines, and an answer keyed to one comes back unplaced with
  the stating reason; the same field asked on the application is placed.
- The requiring line keeps `filled_by` and `necessity` (required by default), and `forms.check`
  reports nothing for it.
- Refused at load, writing nothing: a requiring line naming a type not loaded, or its own form's
  type, declared or by form id; a stating line with `filled_by`, `necessity` or `document_type`; an
  asking line with a document type; a requiring line that is not an attachment; an unknown origin.
- A form that declares no type gets a minted one, which lint lists while `clean` stays true; a
  later revision that declares the type replaces it, with no second type node.
- A declaration that differs from the loaded type is refused and writes nothing; one that agrees
  reuses the type.
- A system declared with `system: true` has no origin, lint reads it clean, and an asking or
  requiring line on one of its forms is refused at load and at `forms.add_item`; a declaration with
  both `system: true` and an origin, or with neither, is refused, and so is declaring a minted type
  a system.
- Export then replay into an empty namespace gives identical nodes and edges, and the minted mark
  survives. An export with its types removed replays, and lint lists its forms.

## Not checked

- How #6892 part 3 represents an attached document, and so the shape of the answer that satisfies a
  requiring line.

## Amendment 1 (2026-11-28): a field narrows a broader field

ADR-222 A1.4 point 4 reads a field's parents to list the places that state a value in part. Today
the only field that contains another is a general wording that `forms.split` writes, so a parent
is always an ambiguous wording, never a broader field. This amendment lets a load declare a
broader field.

Facts at main `e0aaf4785e7fa4fe35980ee9bdf653ea22256be2`:

1. The pack already allows `contains` from a field to a field
   (`crates/khive-pack-forms/src/vocab.rs`). `forms.split` is its only writer, and the containing
   field it writes carries `general: true`.
2. `forms.neighbourhood` on a field lists, under `general`, every field that contains it, general
   or not, and under `narrower` every field it contains.
3. `forms.resolve` expands only a general field into the fields it contains; a match on any
   other field returns that field alone.
4. `forms.same` binds an item to one field, existing or new. It never makes two fields one.

### A1.1 What it declares

A `forms.load` field entry takes an optional `narrows`, the name of one field: every answer to
this field is also an answer to the named one, as a legal name is a name. It is stored as the
existing `contains` edge from the broader field to this one; no relation, property or node type
is added. The broader field stays an ordinary field: it can be asked, and it keeps its items,
values and comparison. A field narrows at most one field, and may be narrowed by many.

Inside the forms pack the edge is declared and read back, and nothing more. `forms.check` does
not take an answer to the narrower field as answering an item that asks the broader one, and
`forms.resolve` does not follow it. The only reader that draws the inference is ADR-222's
`stated_in_part` (A1.5).

### A1.2 What is refused

The load is refused and writes nothing when `narrows`:

- names a field that is neither loaded nor listed earlier in the same document;
- names the field itself;
- names a general wording;
- names a field of another value type, so that an answer to the narrower field is always a
  well-typed answer for the broader one;
- would close a cycle of narrows. The refusal is what keeps a walk up the chain (A1.5) finite;
- is given for a field that already narrows a different field.

Giving the same `narrows` again changes nothing, and a loaded field that narrows nothing may gain
one. `forms.add_item` and `forms.same` do not take `narrows` and refuse it, as they refuse
`known_as`. A choice field's values are not mapped to the broader field's values; that waits for
ADR-222's build order item 5, as section 5 says.

### A1.3 How a narrows goes away

This amendment gives no way to remove or change a narrows through a forms verb: once written, a
load can only repeat it. A wrong one is fixed by deleting the edge with the generic
`delete(id=<edge id>, kind="edge", hard=true)`. The forms pack does not guard it: `delete` on an
edge goes straight to the runtime's edge delete (`crates/khive-pack-kg/src/handlers/update.rs`).
The delete is hard because an edge is unique per source, target and relation, so a soft-deleted
row would still hold the pair. After it, the field narrows nothing, and a later load may give it
a narrows again, the same one included.

`forms.same` leaves the edge alone, because it never makes two fields one (fact 4). Binding an
item to a field moves no edge of the field; `new_field` creates a field that narrows nothing.
`forms.split` also leaves the edges alone: the renamed field keeps its narrows edges, and the new
field narrows nothing.

### A1.4 What forms.neighbourhood reads from it

On a field, `general` lists only the general wordings that contain it, so a broader field is
never reported as an ambiguous wording. A new `broader` lists the ordinary field it narrows, none
or one. `narrower` keeps its meaning: the fields this one contains, which for an ordinary field
are the fields that narrow it.

### A1.5 Who reads it

ADR-222's `stated_in_part` (A1.4 point 4) reads `broader` in place of `general`, and walks it up
the chain: with `legal name` narrowing `name` and `name` narrowing `label`, a line stating
`label` is listed for a required `legal name`, as is a line stating `name`. Each listed line names
the field it states. The nearest broader field comes first, then the next one up. The walk ends
because A1.2 refuses a cycle. That change, with its test moved from a hand-written edge to a
loaded `narrows`, lands in the same pull request as this amendment's forms code.

### A1.6 Lint, migration and the change log

A field that another field narrows counts as sourced, as a general field does. It stays in
`fields_without_items` when no item asks it, because that is still true.

No migration. A store whose field-to-field `contains` edges all come from `forms.split` reads the
same. In a store where an ordinary field was made to contain a field by hand before this
amendment, `forms.neighbourhood` lists the containing field under `broader` and no longer under
`general`. The change log entry says that `general` loses those entries, and the verb's
description says what `broader` holds.

### A1.7 Acceptance

`crates/khive-pack-forms/tests/narrows.rs`:

- Loading `name`, then `legal name` with `narrows: name`, writes one `contains` edge, and the
  export shows it. `forms.neighbourhood` on `legal name` gives `broader` `[name]` and `general`
  `[]`; on `name` it gives `narrower` `[legal name]`. Resolving `name` returns `name` alone.
- `forms.check` on a form that asks `name`, answered only with a `legal name` value, reports
  `name` unanswered.
- Each refusal in A1.2 writes nothing: a field not loaded, a field listed later in the same
  document, the field itself, a general wording, another value type, a cycle of two fields, a
  second different narrows. The same narrows given again changes nothing.
- After a hard `delete` of the edge, `legal name` has no `broader`, and a load may give it
  `narrows: name` again.
- A split field keeps its narrows edge; `forms.same` with `new_field` writes a field with no
  `broader`.
- Lint counts `name` sourced. Export, then replay into an empty namespace, gives identical nodes
  and edges.

In the operation pack: `stated_in_part` passes on a loaded narrows with no hand-written edge. With
three fields `legal name`, `name` and `label` chained, a line stating `label` is listed for
`legal name` after a line stating `name`. A general wording that contains `legal name` adds
nothing to `stated_in_part`.

## Amendment 2 (2026-12-04): Forms rule selectors, premises, necessity and provenance

**Status**: Accepted 2026-12-04 (#7239) for A2.1–A2.7, with A2.4 limited to subject scope. A2.9 remains Proposed. It does not change the status of the base ADR or Amendment 1.

**Grounding commit**: `5c3fac4332042f75f4d8bf63581f173e7b4c8ad6`.

Serves the six remaining Forms items of [#7239](https://github.com/ohdearquant/khive/issues/7239):
F1, F2, F3, F6, F7 and F13. F4, F5, F8, F9 and the F10–F12 documentation are already on main
through [#7249](https://github.com/ohdearquant/khive/pull/7249) and are not reopened here.

Each numbered feature clause records its own acceptance. A2.4 accepts subject scope only;
the rule-only answer-placement addition and its acceptance cases are separately Proposed in
A2.9. The accepted shared representation in A2.7 does not authorize A2.9.

The current code requires a unique label for an item named by a rule, evaluates an unscoped
conjunction of field/value premises, admits four necessities, retains no complete submitted
field proposal, and gives every rule a printed page. These clauses specify the additional
behavior and preserve the old behavior wherever no extension is used.

### A2.1 F6 — explicit unstated necessity

**Status**: Accepted 2026-12-04 (#7239).

**Wire.** Add the exact string `"not_stated"` to necessity for asking and requiring lines in `forms.load` and `forms.add_item`. Store it explicitly and return it unchanged in line/item views and export. No new top-level response member is needed.

```json
{ "relation": "asks", "necessity": "not_stated" }
```

This is a fragment of the existing item object; all its other required fields remain required. Explicit `not_stated` suppresses the `required` default even when the form declares subjects. Omission and null preserve today's defaults. It means the source makes no assertion about whether the line must be filled; it does not mean the source explicitly permits omission.

An asking line remains answerable and subject to rule gating, but its necessity generates no `missing` finding. A requiring line owes no document: no `document_missing`, hold or `unattested`. If otherwise asked and unmet, count it under the existing `lines_not_owed.no_necessity`; preserve A13.1's precedence for not-asked and already-met lines. Do not count it under `optional`. States still reject every supplied necessity. A `group` still requires `one_of`; `not_stated` cannot carry one.

**Persistence/replay.** Keep `necessity:"not_stated"`, not absence. Replay validates the expanded enum and relation/group restrictions before writing. Semantic exports use A2.7's version guard. This clause extends ADR-222 A13.1: its `no_necessity` bucket includes an explicit `not_stated` as well as an absent necessity; `optional` remains a separate bucket. No other A13.1 ordering changes.

At the grounding commit, `asked_requiring` in `crates/khive-pack-operation/src/frontier.rs` maps absence to `LeftOutBy::NoNecessity`, maps `optional` separately, and skips every unknown string. Its consumer must therefore recognize `not_stated` explicitly. Preserve its precedence: a line with `asked:false` counts as not asked by a rule; an optional unbound slot counts as `optional_slot_unbound`; otherwise a non-owed line counts in `no_necessity` only while `type_met` is false. A document already meeting the line produces no non-owed count. A required unbound slot does not make a non-owed line owe a document. This decision applies to the existing `lines_not_owed` response; it adds no frontier response member.

**Acceptance.** Load/add asking and requiring cases with and without subjects; assert exact stored/read-back value. Controls for omitted and null necessity must retain existing defaults. An unanswered asking case produces no necessity-derived missing finding. An unmet requiring case increments `no_necessity` once, with no owed item; an optional control increments only `optional`. A rule-disabled case and a satisfied document case retain the existing precedence. States and grouped `not_stated` refuse atomically. Export/replay retains the explicit distinction.

**Decision:** the explicit-unknown/non-owed meaning and its mapping into the existing `no_necessity` bucket are accepted. Current omission/default behavior is unchanged.

### A2.2 F7 — retain the proposed field

**Status**: Accepted 2026-12-04 (#7239).

**Wire.** The request shape stays unchanged. When `forms.add_item` receives `field`, persist its validated, canonical proposal as the item's `proposed_field`. Capture it before name/alias collision filtering or creation. Add `proposed_field` to the reply and item detail views for all three outcomes: `match`, `no_match`, `new_field`. Keep the existing `proposed` name and other response members. Omit the new member when no field proposal was supplied, including `same_as` requests and historical items without one.

```json
{
  "proposed_field": {
    "name": "Telephone",
    "definition": "A number at which the applicant can be reached",
    "value_type": "identifier",
    "aliases": ["Contact number"],
    "values": [],
    "exclusive": false
  }
}
```

Canonical object members are `name`, `definition`, `value_type`, `aliases`, `values`, `exclusive`, and optional `comparison`. Names/definitions use today's validated text; alias and value order is retained. Values remain `{name,definition}` objects. Omitted lists become `[]`, omitted exclusive becomes `false`, and comparison is included only when supplied, preserving its existing implicit-exact default. The comparison enum remains `exact|folded|digits|key`; value types remain `text|date|amount|identifier|choice`. Existing validation stays: non-choice fields cannot declare values, exclusive choices have at most 48 values, and `known_as`, `narrows` and `roles` remain unsupported here. Do not broaden or tighten unrelated parser coercions in this slice.

**Meaning and persistence.** This is the submitted proposal, not the currently bound field or a new independently actionable proposal record. It survives `forms.same` and `forms.split` unchanged, including when resolution picks a different existing field. Existing `variant_of` edges and binding metadata report the actual decision. It claims no field names/aliases while unbound. Resolution remains explicit through today's `forms.same(field=...)`, `forms.same(new_field=...)` or split contract; retaining a proposal never auto-creates or auto-binds a field. Existing decision logs still record the binding action.

Export/replay copies the canonical property and validates its shape before writing; it contains no local UUIDs and requires no remapping. Old items remain without the property; do not reconstruct a proposal from their current bound field. F7 alone can retain the current export format because this property is passive evidence, subject to the semantic-extension rule below.

**Acceptance.** Exercise match, no-match and immediate creation with definitions, aliases, value definitions and comparison; stored and returned proposal must agree. For a filtered alias, the proposal retains what was submitted while the actual field reports only accepted aliases. Resolve one case to a different existing field and another to a new field; original proposal survives and binding edges remain correct. No extra field/key claim appears in unresolved cases. Two racing resolutions retain today's single guarded winner. Replay preserves the proposal, refuses malformed proposal metadata before any write, and does not synthesize it on a legacy item.

**Decision:** item-level historical storage and the additive response member are accepted. Existing explicit binding and field-validation rules stay in force.

### A2.3 F1 — select repeated labels within a revision

**Status**: Accepted 2026-12-04 (#7239).

**Wire.** In a rule conclusion, retain `{"item":"label"}` and add exactly this alternative:

```json
{ "item": { "label": "Name", "order": 7 } }
```

The selector object has exactly `label` and `order`, both required. Resolve it only in the rule's own loaded form revision using the existing item-key construction. `order` uses the existing parser: JSON number, or an integer text spelling parsed as i64; no new positive-integer restriction or approximate numeric comparison. In the selector, a JSON number with a fractional part, such as `7.5`, refuses with invalid parameters; this restricts the selector only and leaves the order an item may be loaded with unchanged. Fold the label with the existing normalization. Unknown members, null/missing members, no match, or ambiguous legacy string selector refuse with invalid parameters before committing the load. Do not extend this object grammar to unrelated selectors such as `links_to`.

**Persistence/replay.** Store the same `enables` edge as today. No selector property, caller item ID or new UUID contract. Replies and neighbourhood edges identify the actual selected item; display label together with its order when explaining this selector. Existing content-key endpoint export/replay suffices, so F1 alone does not need a new format.

**Acceptance.** Two items with the same folded label at different orders: object selects exactly one, legacy label refuses, missing order refuses. Equal labels/orders still fail load uniqueness. Repeat the same label/order in another revision and prove it cannot be selected by this rule. Export/replay assigns fresh UUIDs but preserves the exact target key. An existing unambiguous string selector remains unchanged.

**Decision:** the existing order-plus-label identity is accepted as the new selector. Stored edge identity and atomic load behavior are unchanged.

### A2.4 F2 — a premise names whose fact it reads

**Status**: Accepted 2026-12-04 (#7239), subject scope only.

**Wire.** Add optional `subject` to a premise leaf:

```json
{ "field": "Employment status", "value": "Employed", "subject": "applicant" }
```

An omitted or null subject retains today's unscoped meaning. A supplied subject is a nonempty string identifying a subject declared by the rule's own form revision, using existing subject normalization. Unknown/ambiguous subject refuses the whole load; it is not a field pending-resolution case. Do not accept a subject UUID, another form, a role, `state`, `row`, or another predicate operator in this slice. The new leaf's scope is exactly `(own form revision, declared subject)`; it matches any accepted answer row/state in that scope. No implicit claim is made that those rows or states are interchangeable for a future more-specific predicate.

Without `value`, any usable accepted answer for that field in this scope satisfies the leaf. With `value`, an accepted choice must resolve to that field-value target in the same scope. An unplaced answer, an answer on a line removed by the existing rule-gating fixed point, an answer for another subject, or the same subject identifier on another revision never satisfies it. Omitted subject preserves the existing global premise behavior for compatibility.

Preserve current vocabulary validation: a value missing from a known field refuses load; it does not become pending. An unresolved field wording may retain its optional value wording until that field is decided, as today.

**Persistence/replay.** Use A2.7's shared grouped representation even for a single conjunction. Persist the canonical subject identifier with the leaf; its form scope comes from the rule's owning revision, not a mutable global entity. Resolve pending field/value wording without losing subject scope. Expose each premise's scope in rule detail/check explanations; a flat list of field names is insufficient. Semantic export version 2 is required.

**Acceptance.** Applicant and sponsor give opposite choices for the same field; each scoped rule sees only its subject. A second revision declaring the same subject ID must not leak into the first. Include state/row answers to prove the stated any-accepted-row/state meaning, and an unplaced/disabled answer control. Legacy unscoped rules retain existing results. Roundtrip with fresh UUIDs preserves scope. Answer placement retains its existing rules; A2.9 is not part of this acceptance.

**Decision:** subject-only scope and its any-accepted-row/state meaning are accepted. The rule-evidence answer exception is separately Proposed in A2.9. Cross-form/role/row/state predicate selectors are deferred.

### A2.5 F3 — bounded alternatives

**Status**: Accepted 2026-12-04 (#7239).

**Wire.** Keep legacy `depends_on`. Add mutually exclusive `when`, with this exact two-level grammar:

```json
{
  "when": {
    "any": [
      { "all": [{ "field": "Employment status", "value": "Employed", "subject": "applicant" }] },
      {
        "all": [
          { "field": "Income", "subject": "applicant" },
          { "field": "Savings", "subject": "applicant" }
        ]
      }
    ]
  }
}
```

`when` has only `any`; each alternative has only `all`; leaves are F2's `{field,value?,subject?}`. Require 1–16 alternatives, each nonempty, at most 128 leaves total. Counts include duplicate occurrences before deduplication. Refuse empty arrays, nested operators, unknown keys, both premise forms, null `when`, and out-of-bound input before writes. No NOT, comparison, text execution or recursive AST. Existing legacy empty/omitted `depends_on` behavior stays unchanged; it is not redefined by the new grammar.

An alternative holds iff all its leaves hold; the rule holds iff any alternative holds. Known fields without usable answers give false. **If any leaf's field/value remains unresolved anywhere, the entire rule remains `rules_unchecked`, as today**; a true branch does not hide undecided vocabulary. Once resolved, use the existing positive fixed-point process to eliminate answers on unasked lines. Deduplication may avoid duplicate graph edges, but must never merge distinct subject scopes or flatten the alternatives into a conjunction.

**Acceptance.** Full A/B truth table for `A OR B`; `(A AND B) OR C` differentiates grouping; different subjects cannot be collapsed. Duplicate leaves preserve results and create no duplicate edges. Reject every grammar/bounds failure atomically. A true known branch plus unresolved other branch stays unchecked; after explicit resolution it evaluates correctly. Pending resolution preserves grouping and scope, including repeated targets. Include a rule-disabled answer case to test the actual fixed point, and a legacy conjunction control. Roundtrip to new UUIDs preserves results; corrupt/missing target keys and edge/property disagreement refuse without partial writes.

**Decision:** this DNF-shaped positive grammar, its numeric limits and conservative whole-rule pending behavior are accepted. Existing legacy conjunction and target gating remain unchanged when the new grammar is omitted.

### A2.6 F13 — printed and learned provenance

**Status**: Accepted 2026-12-04 (#7239).

**Contract.** Add `origin:"printed"|"learned"` to rule entries; omitted origin means printed for existing callers. Learned `text` takes the existing rule text validation, a nonempty string after trimming; rule text has no length bound of its own today, and this clause adds none. Printed rules keep required page and today's identity/evaluation. Learned rules carry nonempty `evidence`, an array of 1–16 distinct nonempty strings, each at most 2048 UTF-8 bytes. References are opaque caller-supplied locators, retained in order; they are not fetched, authorized or asserted to be independently verified by this verb. Learned rules omit page and cannot claim one. Unknown origin, learned with page, missing/empty evidence, duplicate evidence or printed with learned evidence refuses the whole load.

```json
{
  "origin": "learned",
  "text": "Applicants in these cases commonly need a supporting letter",
  "evidence": ["operation-record:example-locator"],
  "depends_on": [{ "field": "Employment status", "value": "Employed" }],
  "enables": [{ "item": { "label": "Supporting letter", "order": 12 } }]
}
```

The evidence example is opaque text, not a newly registered URI scheme. Its item selector uses A2.3; this clause can also be used with the existing string selector without accepting A2.3. All existing field/conclusion validation remains. Learned rule identity is `<form-key>/learned-rule:<normalized-text>`; normalized-text collisions within that form refuse instead of merging evidence. Printed keys stay unchanged. This uses existing text identity and does not introduce a caller ID, separate learning verb or separate record type.

**Authority: learned rules are advisory only.** They participate in graph navigation and source/provenance reporting but not asking gates, required/missing findings, or the `consistent` result. They are also absent from the operation frontier: they never appear in ADR-222 A14.2's `not_activated` entries, which name an operation type's `activate` rules, and since they gate no line they never add to the `rule` count of the frontier's `lines_not_asked`. `forms.check` adds a `learned_rules` array of `{id,form,text,origin:"learned",evidence,checked:false}` for checked forms. The array is empty when none exist. The `forms.check` help lists `learned_rules` and explains its `checked:false` meaning. Do not evaluate advisory predicates and imply that they were validated. Rule detail still reports their conditions/conclusions, including unresolved wording. Do not create approval/status/confidence fields or an automatic promotion flow in this slice. Making learned rules operative would be a separate explicit contract decision.

**Persistence/replay and reporting.** Store origin and evidence; learned nodes have no source_page. Change required-property lint conditionally and require both an owning form and learned evidence for their source shape. A successful shape check does not certify the evidence. Node/rule detail and check messages say learned and show evidence, never “page … states.” Legacy rules lacking origin retain printed behavior on read without backfilling provenance. Preserve learned identity/origin/evidence and advisory behavior through replay; do not silently cast learned rules as printed. This uses semantic export version 2.

**Acceptance.** Legacy printed behavior and keys are unchanged. A learned rule with a true premise and unfilled conclusion does not activate a gate, emit rule_unmet or change consistent; it appears in learned_rules with checked:false. A printed control does affect checking. Learned evidence survives views/export/replay; no fabricated page appears. Invalid combinations and duplicate learned identity refuse atomically. Lint accepts valid learned source shape and detects absent ownership/evidence without asserting reference validity. A replayed learned rule stays advisory.

**Decision:** learned provenance, the evidence shape and advisory-only authority are accepted. Making learned rules operative requires a later explicit clause; it is not inferred from the word “learned.”

### A2.7 Shared persistence, compatibility and atomicity

**Status**: Accepted 2026-12-04.

A2.4 and A2.5 share the accepted representation below. A2.5's leaves with `subject` use
A2.4's accepted subject scope; unscoped leaves retain their existing meaning. The shared
representation and version marker also cover A2.6. They do not authorize A2.9.

**Shared stored representation for F2/F3.** Add `premise_groups`, an ordered nonempty array of nonempty arrays. Every bound leaf has `target` (a field-or-value UUID) and optional `subject` (canonical subject identifier); every unresolved leaf instead has `pending:{field,value?}` and optional subject. Exactly one of target/pending is present. F2's conjunction is one group. A rule that carries `premise_groups`, which is any rule given `when` or a `depends_on` with a leaf naming a subject, is held to the same 128-total-leaf bound; no new bound is imposed on a legacy `depends_on` whose leaves name no subject. Preserve legacy rules without this property and read their current edge/pending representation. The union of bound targets still appears once each as `depends_on` graph edges for navigation/lint; `premise_groups` is authoritative for evaluation when present. The existing `premises_pending` property may remain a derived compatibility summary, never the authority for grouped/scoped rules.

`forms.same`/`forms.split` resolve matching pending leaves in place, retaining group order, subject and unresolved leaves. All affected metadata and graph edges commit together using the existing guarded path. Rule detail adds `when` in the public leaf grammar; existing flat `premises` remains a navigation summary only. Check output for an unchecked rule identifies pending wording and affected subject/group so it cannot claim a simpler rule was evaluated.

Export maps every bound target to its content key; replay maps those keys to fresh UUIDs. Validate leaf shape, bounds, field/value type, declared subject ownership, and exact equality of the bound-target union with exported premise edges before writing. Reject unresolved references and mismatched edge metadata, not silently repair them. Pending wordings remain pending and are not auto-resolved by replay. Which marker such a document carries is decided by the version paragraph that follows and tested by **Acceptance of the shared guard** at the end of this clause.

F1 and F7 can be implemented independently as selector/passive-evidence changes. F6, F2/F3 and F13 change meaning that an older reader would misinterpret. The semantic format is `khive.forms/2`: a new exporter emits version 2 whenever the document contains explicit not_stated, scoped/grouped premises or learned origin; otherwise it may keep version 1. A new replay accepts version 1 only for legacy semantics (plus passive F7), and version 2 with the new validation. It must refuse a version-1 payload containing any new semantic feature, preventing a caller from bypassing the marker by editing it. Those features, as a payload carries them, are a rule property `premise_groups` (whose leaves may carry `subject`), a rule property `when`, a rule `origin` of `learned`, a rule property `evidence`, and an item `necessity` of `not_stated`; a version-1 payload carrying any of them refuses. Existing old replay already refuses an unknown format; no silent downgrade/export-as-1 option for semantic extensions.

An export marker protects replay, not concurrent older code reading the same live database. Deployment must ensure every serving Forms reader and the operation frontier consumer supports stored extensions before creating them. No automatic database rewrite is proposed for old rows.

The release notes of the first version writing these rule features must carry this upgrade line: every binary serving that store is upgraded before the first rule using them is loaded.

All new validation runs before the existing single write transaction; refused loads/replays/adds leave no partial nodes, keys or edges. Current namespace authorization, guarded binding and field ownership rules remain. Keep production Rust files within the repository's 3000-line cap, using bounded modules for predicate parsing and evaluation. Acceptance is behavior-focused and includes operation integration for F6; the implementation must pass native acceptance tests before it is considered complete.

**Acceptance of the shared guard.** A legacy-only document and an F7-only document may keep
`khive.forms/1` and retain their prior behavior. An F7-only document can keep version 1 because
`proposed_field` is passive evidence that a build without F7 carries unchanged: the version-1
replay stores an item's properties as given and the version-1 export writes them back, so such a
document replayed and exported by an older build keeps the proposal whole, and that build acts on
nothing in it. F7's acceptance includes that round trip. A document using explicit `not_stated`, a
scoped/grouped premise or learned origin exports as `khive.forms/2`; replay preserves the
feature and its meaning with fresh local UUIDs. Changing that document's marker to version 1
refuses before any write. A replay that does not implement version 2 refuses its marker rather
than reading it as version 1. A failed load, add, resolution or replay leaves no partial nodes,
keys or edges. These controls are required for whichever semantic features are accepted.

### A2.8 Decision checklist and implementation order

The accepted clauses and the one remaining proposal are distinct:

| Clause     | Status                       | Decision                                                                                                                                   | Dependency                                                                             |
| ---------- | ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------- |
| A2.1 / F6  | Accepted                     | Admit explicit `not_stated`, preserve omission/null defaults, and count unmet requiring lines in `no_necessity`.                           | A2.7 semantic format and reader compatibility; the operation consumer changes in A2.1. |
| A2.2 / F7  | Accepted                     | Keep the complete validated proposal as passive item evidence, with the additive response/view property and explicit resolution unchanged. | A2.7 atomicity and passive-property replay; no new rule grammar.                       |
| A2.3 / F1  | Accepted                     | Select a repeated item label by its existing order-plus-label identity within one revision.                                                | Existing endpoint-key replay and A2.7 atomicity.                                       |
| A2.4 / F2  | Accepted, subject scope only | Scope a premise to its own revision and declared subject.                                                                                  | A2.7 grouped representation and semantic compatibility.                                |
| A2.5 / F3  | Accepted                     | Add 1–16 positive alternatives, at most 128 leaves, and whole-rule pending refusal to evaluate.                                            | A2.7 grouped representation and semantic compatibility; A2.4 for scoped leaves.        |
| A2.6 / F13 | Accepted                     | Distinguish printed and learned provenance, retain bounded evidence, and keep learned rules advisory only.                                 | A2.7 semantic compatibility; another feature clause only when its syntax is used.      |
| A2.7       | Accepted                     | Preserve grouped/scoped semantics, replay version guards and atomicity.                                                                    | Every serving reader must support stored extensions before use.                        |
| A2.9       | Proposed                     | Permit the narrow rule-only answer-placement exception.                                                                                    | A real form demonstrating the need and a separate acceptance decision.                 |

Land this documentation before code. Each code unit is separate and reviewed at its tip:
F7, the no-behavior operation frontier split, F6, F1, F2+F3 together on their shared
representation, then F13. F13 remains advisory; no accepted clause makes it operative. The
frontier split moves code out of `crates/khive-pack-operation/src/frontier.rs` into sibling
modules so that F6's change to its consumer keeps that file under the 3000-line cap; it changes
no behavior and no response.

### A2.9 Rule-only answer placement

**Status**: Proposed.

**Necessary answer-placement addition.** If a keyed answer names a declared subject but no asking line for that field in that subject/form, allow it as rule evidence only when an owned rule explicitly reads this exact subject and field. It creates no printed line or missing requirement. It must omit state and omit row or use row 1. Preserve ambiguity refusal unless the answer names its form. A stating line for that field still refuses the answer under accepted ADR-223; this addition must not turn stating lines into questions. If asking lines do exist, their current state/row and asked/not-asked checks remain authoritative.

**Acceptance cases, held with this proposal.** Include a scoped rule-only field with no printed item, successful keyed evidence, an unrelated field refusal, ambiguous-form refusal and a stating-line refusal.

This clause returns for a decision with the real form that needs it. A2.4's accepted subject scope does not change answer placement or authorize this exception.

## Amendment 3 (2026-12-08): a replay too large for one write

Status: Accepted 2026-12-08 (#7581). Refs #7558.

### Context

`forms.replay` writes a whole export as one atomic unit, and A2.7 says a failed replay leaves no
partial nodes, keys or edges. ADR-099 Amendment 9 caps one forms write at 16,000 operations, about
1.9 s of writer hold. Replay stages one operation per node, per key claim, per edge, per log note
and per note link, so an export past that size cannot be replayed at all, however it is retried.

Replay also refuses a namespace that already holds a field (`replay_namespace_holds_fields`). If a
replay were split into several writes and stopped after the first, that refusal would block the
only way to finish it.

A resumed replay has to find what an earlier write of it stored. Content keys cannot do that for
every kind the export carries. Every node of an export lists a content key, and replay checks it
against `node_content_key` (`crates/khive-pack-forms/src/store.rs:295-337`) for the ten forms types:
issuer, form, section, item, field, field value, rule, subject, term and document type. Two kinds
are not found by key once stored:

- a field value's key is made from the name of the field that contains it
  (`store.rs:313-317`), which `Graph::key` reads through the field's `contains` edge
  (`store.rs:810-818`). Edges are planned after nodes, so a unit boundary can store a value
  before its edge, and until then the value has no key;
- a log entry is a note written by `Writes::create_note` with an id drawn at random and no key
  (`store.rs:1162-1182`). Edges, too, get random ids (`Writes::link`, `store.rs:1184-1186`) and
  no key.

So a resumed replay finds its rows by id, and the ids of a replay of more than one unit are derived,
not drawn.

### Decision

1. **Units.** Before any write, replay validates the whole document exactly as today (format
   version, necessity, premises, origin, content keys, shared wordings, clashes, fields only into a
   namespace that holds none). It then plans the document into units from the document alone: its
   nodes in the order the document lists them, then its edges in that order, then its log entries,
   cut into consecutive units of at most the forms maximum less the operations the marker below
   takes. A node's key claims go in its node's unit, and a log entry's `annotates` links go in its
   entry's unit. The same document always gives the same units. A document that fits in one unit
   is replayed as one write, as today, with random ids and no marker.
2. **The digest.** The digest of a document is the lowercase hexadecimal SHA-256 of
   `khive_types::canonical_json_bytes` of the document value (`crates/khive-types/src/canonical_json.rs:25`):
   object members sorted recursively by key, array order kept, no insignificant whitespace, string
   escapes and number form as `serde_json` writes them. Two runs given the same document value get
   the same bytes.
3. **The marker.** A replay of more than one unit writes, in the same transaction as its first
   unit, one marker entity in the namespace, of the forms type `forms_replay`, with an id drawn at
   random (the replay id), holding the digest, the number of units, the number written and a state
   (`replaying`), and claiming the keys `forms/replay/<digest>` and `forms/replay`. The second key
   is one per namespace, so of two replays that start at once, each having read no marker, only one
   first unit commits; the other loses that key and writes nothing. Every later unit raises the
   count in the same transaction as its writes, guarded by the marker's revision, so two runs of
   one replay cannot both write a unit. The last unit deletes the marker in its transaction. A namespace holds
   a replay in progress exactly while it holds a marker.
4. **Ids.** In a replay of more than one unit, every row the replay writes gets the id made of the
   first 16 bytes of SHA-256 over the ASCII string `khive-forms-replay-v1`, a zero byte, the 16 bytes
   of the replay id, and then: for a node, `node:` and its content key as the document lists it; for
   an edge, `edge:` and its index in the document's edge list; for a log entry, `log:` and its index
   in the log; for a log entry's link, `log-link:`, the entry's index, `:` and the link's index. The
   version bits are set to 8 and the variant bits to RFC 9562's. Every reference inside the document
   (an edge's ends, a `means`, a premise target, a log link) names the id of the node it points to,
   made the same way, so a later unit names a node an earlier unit wrote without reading it.
5. **What a reader sees between units.** While a marker is present, every forms verb on the
   namespace except `forms.replay` refuses with `forms_replay_in_progress` and writes nothing. The
   check at dispatch names the digest, the state and how many of how many units are written. That
   covers the read verbs (`forms.neighbourhood`, `forms.lint`, `forms.export`, `forms.terms`, `forms.subjects`,
   `forms.check`, `forms.resolve`), every write verb, and the operation pack's reads of forms,
   which go through those verbs. A reader therefore never answers from a half-written namespace
   through the forms pack. The kg pack's own verbs still read the rows written so far; they carry
   no forms meaning. Each non-replay forms write also checks for the namespace's `forms/replay`
   key in its write transaction: a write that passed the earlier check cannot commit while the
   marker is present. A refusal at this later check reports `forms_replay_in_progress` without
   marker details, since the marker may change after the transaction rolls back.
6. **A second run.** `forms.replay` of a document whose digest equals the marker's, with the marker
   in state `replaying`, resumes it: it validates the whole document again, reads the replay id
   from the marker, makes the ids of Decision 4, and refuses with `forms_replay_diverged`, writing
   nothing, if a row of a written unit is missing, has another type, or a row of an unwritten unit
   is already present. Otherwise it writes the remaining units in order, each with its marker
   update. It writes no unit twice: a unit and its count commit together, so the count says exactly
   which units are in the store. The holds-fields refusal counts only fields outside the written
   units. A replay of another document into a namespace with a marker refuses with
   `forms_replay_in_progress` and writes nothing.
7. **A way out.** `forms.replay` of the same document with `abandon: true` removes the replay: it
   sets the marker's state to `abandoning` in its first write, then deletes the rows of the written
   units (nodes, key claims, edges, log entries and their links) in units of the same size, last
   written first, lowering the count on the marker in each, and deletes the marker in the last one.
   It refuses a document whose digest is not the marker's, and it needs no `forms_replay_diverged`
   check: it deletes those of the derived ids that are present. A stopped abandon is finished by
   the same call; a resume without `abandon` refuses while the state is `abandoning`. With no
   replay in progress, `abandon: true` refuses with `forms_replay_not_in_progress` and writes
   nothing. If the
   document is lost, the marker and the rows written so far are removed through the kg pack by hand
   (the marker's properties name the digest and the counts); the refusal is not permanent.

### Alternatives considered

- _One transaction with a larger maximum._ Rejected: the writer hold grows with the export, and an
  export past any fixed maximum still cannot be replayed.
- _Units with no marker, and replay skipping what is already present._ Rejected: a reader cannot
  tell a half-done replay from a populated namespace, and the holds-fields refusal cannot either.
- _Units by form._ Rejected: fields, values, subjects and document types are shared between forms,
  and one form can itself pass the maximum.
- _Find earlier units by content key._ Rejected: field values, edges and log entries have no key a
  resumed run can read (Context).
- _Ids derived from the digest alone._ Rejected: an abandoned replay leaves deleted rows, and a
  second replay of the same document would reuse their ids. The replay id makes each replay's ids
  its own.

### Consequences

- A2.7's sentence that a failed replay leaves no partial nodes holds per unit: a failed unit
  writes nothing, and the units before it stay, marked as a replay in progress, until the replay
  finishes or is abandoned.
- `forms_replay` is a forms type no export lists and no other verb writes.
- A replay of one unit is unchanged, ids included.

Acceptance:

1. A document of three units replays in three writes; after it, the namespace holds no marker and
   exports equal to the document.
2. The same document with the run stopped after unit one: the marker reads one of three; every
   forms read verb refuses `forms_replay_in_progress`; a load refuses and writes nothing; a replay
   of another document refuses; an operation verb that reads forms refuses and names the replay. A
   second run of the same document writes units two and three and no row twice, and the export
   equals the document.
3. Resume across a unit boundary, one arm per kind: for each of the ten node types, for an edge and
   for a log entry with its link, a document whose boundary falls just after a row of that kind
   and before a row that references it; stopped after the first unit, the second run finishes and
   the export equals the document. The field value arm puts the value and its `contains` edge in
   different units.
4. Stopped after unit one, then one node of unit one deleted through the kg pack: the second run
   refuses `forms_replay_diverged` and writes nothing.
5. Abandon: stopped after unit one, `abandon: true` with the same document; the namespace then
   exports as it did before the replay, holds no marker, and a load succeeds. An abandon stopped
   halfway is finished by the same call, and a resume without `abandon` refuses in between.
6. Digest: the same document with its object members in another order gets the same digest and
   resumes the same replay.
7. Control: a document of one unit writes no marker and replays as today, including the
   holds-fields refusal on a namespace that holds a field.
8. Two runs of the same document at once: no unit is written twice, and each run either finishes
   the replay or ends refused as a lost write, with the namespace equal to the document after the
   one that finishes.

## Amendment 4 (2026-12-09): printed number and edition

Status: Accepted 2026-12-09. Refs #7587.

The form's printed number and edition identify the paper form and can differ from the `form_id`
and `revision` used to identify its loaded revision. A `forms.load` document may give either as
`printed_number` and `printed_edition`. Each is text, retained exactly as supplied, including
whitespace and empty strings. An omitted or null member is absent; a non-string value is refused.

The properties belong to the form revision and appear in its views when present. Export keeps
them as form properties and replay restores them unchanged. Replay refuses a non-null, non-text
value for either property. These optional properties alone do not change the export format from
`khive.forms/1`. A revision loaded without them reads as before; the existing rule for loading an
already loaded revision is unchanged.

## Amendment 5 (2026-12-09): an option added to a loaded form names its value

Status: Accepted 2026-12-09. Refs #7586.

`forms.add_item` accepts `value: {field, value}` to bind an option item to an existing
choice value. The named field must be bound to an item on that form revision, and the value
must belong to that field. A request with an unknown field or value, or a value belonging to
another field, is refused without writing. `value` is given without `field` or `same_as`. The item
view and export carry the binding as they do for a loaded option. A non-choice item bound to a value is
kept with a warning, and the field's role restriction applies as it does at load. The existing
omitted-value behavior is unchanged.

## Amendment 6 (2026-12-09): necessity for a printed case

**Status**: Accepted 2026-12-09 (#7588). This does not change the status of the base ADR or earlier
amendments.

A printed rule may give an optional `necessity`, using the same values as a line. It applies
to each item the rule directly enables. When a line is asked, the strongest necessity supplied
by a holding printed rule that directly enables it applies; if no such rule supplies one,
the line's own necessity applies. The strength order is `required`, `at_least_one_row`,
`one_of`, `not_stated`, then `optional`. A rule's `one_of` uses the item's existing group;
the line's existing group validation remains in force. Rules that enable a section or subject
continue to gate its lines, and their necessity applies to items they directly enable.
Learned rules remain advisory.

A line with enabling rules but no holding rule is not asked and gives no missing finding.
An unconditional line keeps its own necessity. A requiring line's effective necessity is
reported in `forms.check` when it is asked. Each asking line `missing` finding reports the
effective necessity of the obligation in its `necessity` field. Export and replay preserve the
rule property; a document carrying it uses `khive.forms/2`, and replay refuses it under version 1.

Acceptance: a line required by its case is missing when the case holds and gives no missing
finding when it does not; an unconditional line keeps its existing behavior; when two holding
rules give different necessities to one line, the stronger applies. Export and replay retain
the necessity and its behavior.

## Amendment 7 (2026-12-09): the words printed at an item

**Status**: Accepted 2026-12-09 (#7608). It does not change the status of the base ADR.

An item may carry an optional `description` containing the exact text the form prints at it.
`forms.load` and `forms.add_item` accept it on the item. Store it on the `form_item` entity,
show it in item views when present, and preserve it through export and replay. An item without
a description keeps its existing view shape. A line is an item on a form revision; the existing
`constraints.lines` input key remains unchanged.

The export format stays unchanged: descriptions already use a node field in both formats.
Earlier replay implementations trim descriptions and refuse empty or whitespace-only text, so
they cannot preserve every item description written under this amendment.

## Amendment 8 (2026-12-09): boolean and list fields

**Status**: Accepted 2026-12-09 (#7609, #7622). It does not change the status of the base ADR.

Fields also accept `value_type` of `boolean` and `list`, in addition to the five types in
A2.2. `forms.check` accepts JSON booleans and arrays respectively as answers for these fields.
A false boolean and an empty array are answers. A value of any other JSON type given for a
boolean or list field is not an answer: it is listed under `unresolved_answers` with the reason,
and the line reads as unanswered. Choice values remain available only to `choice` fields. Field views retain
the declared type, and export and replay preserve it.
Typed comparison applies only to answers on boolean and list fields. In a list, text items use
the field's comparison and other items keep their type. Key comparisons compare the supplied keys
while preserving the answer's type on these fields. Under `digits`, an answer with no digit
anywhere is unchecked. An empty list is empty while a list containing the text `[]` is not.
Nested arrays and objects compare structurally and do not compare equal to text containing their
JSON representation. On a line with `selects`, only text and number members of a list name subjects,
and an empty list counts as an answer.

An export containing either new field type uses `khive.forms/3`. Replay accepts version 3
alongside versions 1 and 2, and refuses either new field type under an earlier marker. Older
replay copies field properties without validating the value type, while older checking does not
interpret these answers the same way. Version 3 therefore prevents an older reader from silently
accepting the new semantics. Version 3 also carries the version 2 features described in A2.7;
documents without these field types or proposals of them retain the existing version selection.
An export with a proposed field of either new type also uses version 3. All readers of a
shared store must support the new types before they are loaded.

## Amendment 9 (2026-12-10): complete exact lookup of fields by name

**Status**: Accepted 2026-12-10 (#7646). Refs #7632. It does not change the status of the base ADR or
earlier amendments.

`forms.resolve` mixes field hits with labels and other kinds, returns at most 100 hits with no way
to read the rest, and treats a `form` context as ranking rather than as a limit. It refuses text
with no letter or digit, although `forms.load` accepts a field named only with punctuation. A
caller that needs every field a wording names has no read that gives the whole set.

### A9.1 The verb

`forms.fields` is a read verb of the forms pack. It takes `text`, and at most one of `form` and
`without_form`, and returns fields only. `without_form: false` is the same as leaving it out. `forms.resolve`, `forms.check`, `forms.neighbourhood` and
the field lookup of ADR-222 Amendment 32 are unchanged; moving any of them onto this verb is a
separate decision.

### A9.2 What matches

A field matches when `text` names it by its canonical name or by one of its `aliases`, compared
the way field wordings are compared today: lowercase letters and digits, words joined by single
spaces (`normalize` in `crates/khive-pack-forms/src/text.rs`). A field appears once however many
of its wordings match. Each hit carries:

- `full_id`, the field's full UUID, present under every presentation beside any shortened `id`;
- `name`, its canonical name;
- `matched_by`, `name` when the canonical name matches and `alias` otherwise;
- `matched`, every stored spelling of the field that matched, exactly as stored, the name first
  and then aliases in stored order. The name stored again as an alias is one spelling.

Text that parses as a UUID is read as wording, never as an id. Text that is empty after trimming
whitespace, or not a string, is refused. A general field is returned as itself, without the
fields it contains. Item labels, choice value names and near matches are not candidates.

### A9.3 Wordings with no letter or digit

Text with no letter or digit, and not blank, matches every field with a nonblank name or alias that
also has no letter or digit. This is one equivalence, the comparison forms already applies when it
finds one field by its canonical name (`find_field` in `crates/khive-pack-forms/src/store.rs`), here
extended to aliases, so `"..."` finds a field named `"---"`. Because each hit lists the spellings it matched, a
caller that wants one exact spelling filters the reply itself. A stored alias that is blank never
matches.

### A9.4 Scope

`form` takes a full form UUID, a `form_id` or `form_id@revision`, resolved by the rule forms
already uses (`find_form`): a `form_id` loaded at several revisions is refused, naming them. A form
the caller cannot read is refused exactly as a form that is not loaded.

With `form`, a field is in scope when an item reached from that form's UUID by `contains` edges,
through its sections, binds it by `variant_of`, or binds one of its choice values. Asking and
stating items both count; a field a printed rule names but no item binds does not. Only the named
form's own graph counts: another form with the same `form_id@revision` in another namespace adds
nothing.

Every step of that path is one the caller reads: each section, the binding item, each `contains`
and `variant_of` edge, and the choice value. A field the caller reads that is bound only through a
section, item, edge or choice value the caller does not read is not in that form's scope, is not
counted in that form's row under A9.5, and nothing in any reply shows that the binding exists.

With `without_form: true`, a field is in scope when it is in scope, under the two paragraphs above,
for no form the caller reads. Such a field can exist for a caller: what ties a field to a form is
an item's `variant_of` edge, and the field can sit in a namespace the caller reads while the item
that binds it sits in one the caller does not read. This record does not depend on whether the
forms verbs alone ever write a field with no item at all. So every matching field the caller reads
is in scope for at least one readable form or for `without_form`, and never for neither.

### A9.5 Completeness

Every reply holds `complete`, a boolean.

A complete reply (`complete: true`) holds `count`, the number of matching fields in scope, and
`fields`, all of them, ordered by the compared form of the canonical name and then by `full_id`.
`count` is the signal for an empty reply, so an empty `fields` left out by a presentation loses
nothing.

The encoded `fields` array is bounded to 1 MiB (1,048,576 bytes): the length in bytes of its
compact JSON encoding, including array brackets and commas. A reply at the budget is accepted;
one byte over is past it.

- A call with `form` or `without_form` returns a complete reply when its encoded fields fit the
  budget. Past it, the call is refused as `forms_fields_budget_exceeded`, naming the number of
  matching fields (`total`) and the byte budget, rather than failing at the transport frame.
- A call with neither returns a complete reply when it holds at most 1000 fields and its encoded
  fields fit the budget. Past either bound it returns no fields. That reply holds `complete: false`,
  `total`, an integer, the number of matching fields the call would have returned, and `scopes`, an
  array of objects:
  - one for each readable form with at least one matching field in scope under A9.4:
    `{"form": <full form UUID, string>, "form_key": <"form_id@revision", string>, "count":
    <integer, at least 1>}`, ordered by `form_key` and then by `form`;
  - last, exactly one `{"without_form": true, "count": <integer>}`, present even when its count is 0.

  The form rows are the longest ordered prefix that fits both 1000 rows and 1 MiB (1,048,576 bytes)
  for the compact JSON encoding of the entire `scopes` array, including its brackets and commas.
  The `without_form` row is always kept and does not count toward the 1000 form-row cap, but does
  count toward the byte budget. When any form rows are omitted, `scopes_truncated` gives their
  number. If the first form row alone cannot fit with the `without_form` row, no form rows are
  returned. The reply holds no `fields` and no `count`. A field on several forms is counted in each
  of their rows, so the counts can sum past `total`. The caller can read the fields in each listed
  scope by a scoped call; a truncated scope list does not name the omitted forms. There is no cursor.

The unscoped reply past either bound is an answered read, not an error. A runtime error carries at most eight
string pairs of detail (`Details` in `crates/khive-types/src/khive_error.rs`), which cannot hold
the rows; an answered reply carries them through the MCP request surface like any read result,
the way a search answered by some of its backends returns `status: "partial"` rather than
failing. A caller that reads `fields` without checking `complete` finds neither `fields` nor
`count`, never a set that looks empty.

Counts, rows and replies cover only what the caller reads, under A9.4: a form, section, item,
edge or field outside the read set is never named or counted.

### A9.6 Registration

The verb is registered as a read of the forms pack, with help that states the bounds and the
reply past them. Table presentation escapes and may shorten a cell; use `format=json` to read exact
spellings. Published verb totals that count forms verbs grow by one.

### A9.7 Acceptance

1. A field whose name is also stored as its first alias gives one hit, `matched_by: name`, one
   spelling. A field found by an alias gives `matched_by: alias`. Two fields sharing a wording
   both appear. A field matched by its name and an alias lists both spellings.
2. Fields named `"..."` and `"---"` both answer `"..."`, each with its own spelling, and a field
   whose only punctuation wording is a Unicode mark answers too. Empty and whitespace-only text is
   refused. A blank stored alias never matches.
3. A form loaded at two revisions: the `form_id` alone is refused naming both, and each
   `form_id@revision` returns only its own fields. Two forms with the same `form_id@revision` in
   two namespaces: each UUID returns only its own fields. A field bound only through a choice
   value is in scope. A missing form and an unreadable form are refused with the same text.
   In a readable form, a field bound only by an item the caller does not read, and a field bound
   by a readable item reached only through a section or `contains` edge the caller does not
   read, is not in that form's scope or row; when the caller reads the field, it answers
   `without_form: true`.
4. Through the MCP request surface, under the default presentation: 1000 matches without scope
   return `complete: true` and all of them. 1001 matches spread over at least two forms and over
   fields no readable form holds return `complete: false`, `total: 1001`, no `fields`, and in
   `scopes` one row per form with its full UUID, `form_key` and count, then the `without_form`
   row; the scoped calls those rows name, together with the `without_form` call, return fields
   whose `full_id`s, taken as a set, number `total`. When every matching field is on a readable
   form, the `without_form` row is present with `count: 0`.
5. Text shaped like a UUID is read as wording. Two fields whose UUIDs share their first eight
   characters keep distinct `full_id`s under the default presentation, and a reply with no match
   reads as `count: 0` under it.
6. `forms.resolve`, `forms.check`, `forms.neighbourhood` and the ADR-222 frontier keep their
   current behavior, their existing tests passing unchanged.
7. An unscoped fields array at the byte budget is complete; one byte over is incomplete with
   `total` and `scopes`. Scoped calls at the budget are complete, and one byte over are refused
   as `forms_fields_budget_exceeded`, naming the total and budget. Removing the fields byte check
   makes the over-budget unscoped control fail.
8. An incomplete reply with 1000 matching form rows keeps them all and the `without_form` row;
   one with 1001 keeps the first 1000 and reports `scopes_truncated: 1`. An overlong first form
   key that cannot fit in the encoded scopes budget leaves no form rows and reports all omitted,
   still keeping `without_form`. Removing the scopes row cap makes the 1001-form control fail;
   removing the scopes byte check makes the overlong-key control fail.
9. JSON under default and agent presentation keeps each `full_id` and each `matched` spelling
   byte-exact, including timestamp-shaped text and colliding eight-character UUID prefixes. Table
   presentation carries `full_id` and `matched`; its cells may be escaped or shortened.

## Amendment 10 (2026-12-10): issuer classes carried by a role

**Status**: Accepted 2026-12-10 (#7648). It does not change the status of the base ADR. This amendment
adds issuer classes to Forms role declarations for ADR-222 Amendment 35.

### A10.1 The declaration

An entry of `terms.roles` may be a name, as today, or an object with `name` and optional
`issuer_classes`, alongside the existing optional `definition` and `aliases`. `issuer_classes` is
an array of issuer-class strings. The strings are compared exactly as ADR-223 stores a document
type's `issuer_class`; they are not role names or aliases. A role may carry several classes, and a
class may be carried by several roles. A plain role name contributes no class. Existing term-name,
alias and duplicate-wording validation remains in force.

The declaration belongs to the Forms role term and the form revision that declares it. For a
caller, a role's classes are the union of the declarations on current revisions of the forms that
caller can read in the namespace. A plain declaration does not remove a class another current,
readable form declares. An unreadable form contributes no class; a failed or malformed read is an
error. `forms.terms` returns each role's visible `issuer_classes` so the untyped Operation frontier
can read the mapping as the caller. It does not expose which hidden form declared a role or class.

### A10.2 Persistence and compatibility

`forms.load` retains the role's classes with the form revision that gives them; an export and replay
preserve those declarations and their form-revision association. An export holding any role with
`issuer_classes` uses `khive.forms/4` (and so, under Amendment 11, does any export holding a form),
as Amendment 8 selects `khive.forms/3` for the field types it adds; an export holding none keeps the format it selects today. `khive.forms/4` carries
everything `khive.forms/3` and `khive.forms/2` carry, and an export uses the highest format that any
feature it holds requires, as it does today between versions 2 and 3: an export holding both a
boolean or list field and a role with `issuer_classes` is `khive.forms/4`. `forms.replay` reads
`khive.forms/4` and refuses `issuer_classes` in versions 1 to 3, so no reader of an older format
loads a document carrying the declarations and drops them. A later current revision that no
longer declares a class no longer contributes it, without rewriting the earlier revision. A role
loaded as a plain name, or an existing role with no class declaration, carries no class from that
declaration. Existing role aliases and the treatment of terms without `issuer_classes` are
unchanged. No Operation binding, document or history payload is changed.

### A10.3 Acceptance

- Load one role with several classes, and two roles carrying one class; `forms.terms` returns the
  visible union. A plain role, and a role object without `issuer_classes`, contribute none.
- Two current readable forms may contribute classes to one role. A later current revision that
  drops a class removes that form's contribution; another readable current form can keep it. A form
  the caller cannot read contributes nothing and is not disclosed. Failed and malformed reads are
  errors, not empty declarations.
- Export and replay preserve the class declarations and their revision association. Existing
  no-class documents, aliases and term validation keep their prior behavior. ADR-222 A35.5 tests
  the resulting issuer matching, fallback and history cuts through the public calls.

## Amendment 11 (2026-12-10): which revision of a form is current

**Status**: Accepted 2026-12-10 (#7674). It does not change the status of the base ADR. This
amendment replaces the current-revision rule of ADR-222 A15.11 for every reader of that rule, and amends A10.2's format
rule. Serves #7649.

### A11.1 Context

The current revision of a form is the one with the greatest stored creation time, ties broken by
the greater revision string in byte order, a missing revision string ranking below a present one
(ADR-222 A15.11). `forms.export` writes no creation time and lists its nodes in content-key order,
and `forms.replay` writes them in that order. A form's key ends in its revision string, so after a
replay the revision whose key sorts last is current, whether the writes are ordered in time or share
one creation time and fall to the revision-string tie rule. That can be another revision than the
one current in the store the export came from. Every reader of the current revision then reads another revision: `forms.subjects`
without a revision, `places` and `stated_in_part` (ADR-222 A15.11), requiring lines read under a
step (ADR-222 A8.3), the untyped frontier (ADR-222 A32.2), the issuer of a document on untyped work
(ADR-222 A35) and a role's issuer classes (A10.1).

### A11.2 The order

Each stored form revision carries `load_order`, a positive integer, counted among the stored
revisions of the same form ID in its namespace. `forms.load` of a revision that is not yet stored
gives it one more than the greatest `load_order` among the stored revisions of that form ID in the
namespace it writes, or 1 when there is none, read and written in the load's own write transaction.
A load that finds the revision already stored writes nothing and leaves its `load_order`, and so the
current revision, unchanged, as A15.11 has it today. `load_order` is a property of the form node. It
is not part of the form's content key, and no verb other than `forms.load` and `forms.replay`
writes it.

### A11.3 One comparator

The current revision of a form is the one with the greatest `load_order`. Where two revisions of
the form share it, the greater revision string in byte order is current, and a revision with no
revision string ranks below one that has one. A revision with no `load_order` ranks as 0. Stored
creation time no longer takes part, and no time a caller supplies does. Every reader named in A11.1
reads the current revision by this comparator, and replay restores the order it compares, so one
rule decides the current revision in the store a document came from and in the store it is
replayed into.

`load_order` is counted per namespace, so it orders the revisions of one namespace only. A read
whose read set holds the same form ID in more than one namespace (`forms.subjects` loads every
namespace the call reads and selects by form ID; since #7673 a declared verb's nested read takes the
named namespace beside the default read set) first takes, in each namespace, the revision this
comparator makes current there. Among those, the one with the greatest stored creation time is
current, then the greater revision string in byte order, then the namespace name in byte order. For
a store never replayed this is today's answer: in each namespace the migration of A11.4 numbers the
revisions in creation-time order, so each namespace's revision is its newest, and the newest of those
is the newest overall. Comparing `load_order` across namespaces would compare two unrelated counts.

### A11.4 Revisions stored before this amendment

A migration, run once when a store first opens with this amendment's code, gives `load_order` to
every stored form revision, per namespace and form ID, numbering the revisions 1, 2 and on in the
order of A15.11's rule (creation time, then revision string, a missing revision string first). It
replaces any `load_order` a revision already carries. Before this amendment no build reads the
property, and the only way a revision can carry one is a replay by such a build of a document that
holds it (A11.6), which stored it unread while that build read the current revision by creation
time. Keeping such a value could change the current revision, and could repeat a number the
migration gives a revision without one. The current revision of every form is the same after the
migration as before it. The migration writes no other property and no other node.

### A11.5 Export and replay

`forms.export` writes each form node's `load_order` with its other properties. A document holding a
form node with `load_order` uses `khive.forms/4`; this amends A10.2, under which a role with
`issuer_classes` alone selects version 4. Since every stored revision carries `load_order` after
A11.4, every export holding a form is `khive.forms/4`, and an export holding none keeps the format it
selects today.

Before any write, `forms.replay` checks, for each form ID in the document, that every form node of
that ID carries `load_order` or none does, that each value given is a positive integer, and that no
two revisions of the form ID give the same value. A document that fails any of these is refused as
`invalid_input`, naming the form ID, and nothing is written. Replay stores the values as given,
subject to the raise below. Where the form nodes of a form ID carry none, in a version 4 document or
in any document of versions 1 to 3, replay gives that form ID's revisions `load_order` 1, 2 and on
in ascending byte order of the revision string, a missing revision string first: the order today's
replay leaves current.

Whenever the namespace written holds a revision of the form ID that this replay did not write,
every value of that form ID, given or assigned, is raised by the greatest `load_order` stored for
it. The replayed revisions keep their order among themselves and follow the stored ones, as loads of
them would (A11.2), and the latest replayed revision is current, as it is today by creation time.
Revisions this replay wrote in an earlier unit (Amendment 3) are its own, not stored ones. A replayed
revision whose content key is already stored is refused as already present, so replay never writes a
second copy of a stored revision.
`forms.replay` refuses `load_order` in versions 1 to 3, as A10.2 refuses `issuer_classes` there. A
replay of more than one unit (Amendment 3) writes each node's `load_order` with the node, so a
resumed replay ends with the same order.

### A11.6 Compatibility

No `khive.forms/4` document could be written outside a test before the code of ADR-222 A35 and
A10 merged (#7657): the version 4 marker and its selection arrived there, and release 0.28.0 was
cut before it. A build of `main` from that merge to this amendment's code writes version 4 for role
issuer classes with no `load_order`; A11.5's rule for a version 4 document without it replays such a
document. A build in that window that replays a version 4 document carrying `load_order` stores the
property and reads the current revision by creation time, so a release cut between the two merges
would read such documents that way. No Operation record, binding or history payload changes.

A build without this amendment's code, release 0.28.0 included, refuses every export holding a
form that a build with it writes: such an export is always `khive.forms/4` (A11.5), and an older
replay refuses a format marker it does not implement (A2.7). Before this amendment that held only
for exports carrying role issuer classes. It is the cost of carrying the order instead of dropping
it on export.

### A11.7 Acceptance

- Load revisions `2`, `10` and `1` of one form, in that order. `forms.subjects` without a revision
  names `1`. Export, replay into an empty namespace: `forms.subjects` names `1`, and every revision
  has the `load_order` it had. Control: with replay ignoring `load_order`, the replayed store names
  `2`, the revision whose key sorts last.
- Reloading a stored revision writes nothing and changes neither its `load_order` nor the current
  revision.
- After the migration, a store whose revisions were loaded before it reads the same current revision
  for every form, including revisions that share a creation time and a revision with no revision
  string.
- A store where a build without this code replayed revisions `1`, `2` and `3` carrying
  `load_order` 2, 3 and 1: there `3` is current, by creation time or, where the three share one, by
  revision string. After the migration they carry 1, 2 and 3 in that order and `3` is still current.
  Control: a migration that keeps the stored values names `2`. With revision `4` then loaded by that
  build, carrying none, `4` carries 4 after the migration and is current, and no two revisions of
  the form share a value.
- Replay refuses, writing nothing: two revisions of a form ID with the same `load_order`; a zero, a
  negative, a fractional or a non-number value; a form ID whose nodes carry it on some revisions and
  not others; `load_order` in a version 1, 2 or 3 document.
- A version 3 document and a version 4 document without `load_order` replay with the order of
  ascending revision string.
- On the replayed store, `places`, requiring lines under a step, the untyped frontier, the issuer of
  a document on untyped work and a role's issuer classes read the same revision as on the source.
- A replay of three units, stopped after the first and resumed, ends with the same `load_order` on
  every revision as a replay of one unit.
- One form ID in two namespaces of one read set: revisions `1` then `2` loaded in the first, later
  revision `3` loaded once in the second. A read over both names `3`, the newer of the two
  namespaces' current revisions. Control: comparing `load_order` across namespaces names `2`.
- A namespace holding revision `1` of a form: replaying a document with revisions `2` and `3` of
  that form (`load_order` 1 and 2) stores them with 2 and 3, and `3` is current. The same with a
  document carrying no `load_order`: the assigned 1 and 2 are raised to 2 and 3. Both hold as well
  when the namespace holds a field and the document carries none.

## Amendment 12 (2026-12-10): computed lines

**Status**: Accepted 2026-12-10 (#7691). It does not change the status of the base ADR or of any accepted
amendment.

### A12.1 Context

#6892 section 2.2 point 16 asks for a computed line: "its value follows from another (subject,
field). An age band from a date of birth." The pack records what a form prints and checks answers
against it; it computes no value (#6892 section 0: "It performs nothing and decides nothing"). This
amendment declares which lines a computed line follows from, what `forms.load` and `forms.add_item`
check and refuse, and what `forms.check`, `forms.lint`, the read verbs, export and replay do with
it. How a value is computed is left out: there is no expression and no evaluation.

### A12.2 The declaration

A line gains the relation `computes`, beside `asks`, `states` and `requires`, and the member
`computed_from`:

```json
{
  "label": "Age band",
  "page": 1,
  "order": 5,
  "item_kind": "choice",
  "about": "applicant",
  "field": "Age band",
  "relation": "computes",
  "computed_from": [{ "subject": "applicant", "field": "Date of birth" }]
}
```

- `computed_from` is a list of 1 to 16 objects, each with exactly two non-empty string members:
  `subject`, a subject the same revision declares, and `field`, a field wording or name resolved as
  a line's own `field` is. There is no `state` and no `row` member: a source names a subject and a
  field, as a rule premise does (A2.4).
- A computing line names its `about` subject and binds one field, as every line with a field does,
  and `refuse_role` checks the subject's role against the field's roles. Its `item_kind` is `text`
  or `choice`.
- Like a stating line, a computing line is never asked: it takes no `filled_by`, `necessity`,
  `group`, `known_to`, `document_type` or `selects`.
- `computed_from` is stored as a property of the item, in declared order, each `field` as the bound
  field's id. The item keeps its `variant_of` edge to its own field. No entity type, edge relation or
  edge rule is added.

### A12.3 What load and add_item check

`forms.load` and `forms.add_item` run one validator over a computing line, before the write
transaction; a refusal writes nothing. It refuses:

- `relation: "computes"` without `computed_from`, with an empty list or with more than 16 entries;
  `computed_from` on a line of any other relation; an entry that is not an object, has a missing,
  blank or unknown member, or repeats a (subject, field) of the same list after the subject is
  folded and the field resolved;
- a computing line on a revision that declares no subjects, or on a form of a `system` document
  type, whose lines only state;
- a computing line with `item_kind` `signature` or `attachment`, a field that resolves to a field
  value, or any member a stating line refuses (above);
- a computing line whose own field or any source field does not resolve now to one field: an
  unresolved or pending wording is refused, not deferred;
- a source (subject, field) that no `asks`, `states` or `computes` line of the same revision carries
  for that subject and field, including one carried only on another revision or only by a
  `requires` line; for `forms.add_item` the source line must already be on the revision;
- a (subject, field) carried by a computing line and by any other line of the same revision, so a
  computed value is never also asked;
- a cycle among the revision's computing lines, a line computed from itself included, naming the
  lines of the cycle. Two lines computed from one shared source are not a cycle.

### A12.4 What check reports

- A computing line is never asked: it gives no `missing` finding and does not make `consistent`
  false.
- An answer keyed to a computing line's (subject, field) is not placed. It comes back unplaced with
  the reason that the line is computed from its sources, as an answer keyed to a stating line does,
  and it satisfies no rule premise.
- The reply gains `computed_lines`, empty when no checked form has a computing line in force. Each
  entry is `{item, form, label, about, field, computed_from, evaluated, missing_sources}`, with
  `computed_from` in declared order and field names in place of ids. `evaluated` is always `false`:
  `forms.check` gives no value for a computed line. `missing_sources` lists the entries of
  `computed_from` that are not available in this call. An asking source is available when it has an
  accepted answer, and a stating source always is. A computing source is available when it is in
  force and its own `missing_sources` is empty; that says its inputs are present, and no call gives
  its value (A12.7). So a computing line's `missing_sources` names its direct sources only: in a
  chain it names the computing source that waits, not the asked answer that source waits on. A computing line
  that rule gating takes out of force is not listed.
- A computing line never makes a source line required. A source that is required and unanswered is
  reported missing by its own line.
- A printed rule with a premise on a computed (subject, field) loads, and `forms.check` does not
  evaluate it: it is listed under `rules_unchecked` with the entry shape that list has, `{rule,
  form, page, pending, message, when?, pending_groups?}`, where `pending` is empty, plus `reason:
  "computed_premise"` and `computed`, the premises' (subject, field) pairs. The message says the rule
  waits on a computed line no call evaluates. A constraint that names a computed line gives no
  finding and is listed under `constraints_unchecked` with its reason.

### A12.5 Reads, lint and the operation pack

- Item and form reads give `relation: "computes"` and `computed_from` with field names, and none of
  the members a computing line refuses. `forms.fields` lists a computed line's field as it lists any
  line's.
- `forms.lint` does not ask a computing line for `filled_by`. It reports a stored `computed_from`
  that is malformed, names a missing subject, field or source line, collides with another line or
  closes a cycle, and sets `clean` to false.
- `khive-pack-operation` reads a computing line as neither asking nor requiring.

### A12.6 Stored revisions, upgrade and format

- No migration. A revision loaded before this amendment has no computing line and reads, checks,
  lints and exports as before, with `computed_lines` empty. `forms.add_item` may add a computing
  line to such a revision under A12.3.
- An export format marks a document, not a live store: a build that predates this amendment reads a
  computing line as an asking line. Every serving forms and operation reader of a store is upgraded
  before the first computing line is loaded into it, and the release notes of the first release that
  carries computed lines say so.
- An export that holds a computing line selects `khive.forms/5`, which carries everything
  `khive.forms/1` to `khive.forms/4` carry. A document with no computing line keeps the format it
  selects today. Export writes each `computed_from` field as its content key and replay maps it to
  the replayed field's id, as premises are mapped. Replay reads `khive.forms/5`, refuses a computing
  line or a `computed_from` in any earlier format, and runs A12.3's validator on every revision
  before it writes, refusing the whole document on the first failure.

### A12.7 What stays out

No expression, no evaluation and no computed value on any reply. No source on another form or
another revision: that is form-to-form mapping, #6892 section 6 point 5. No `state` or `row` in a
source. No computed fact on an operation, which ADR-222 keeps out of its record.

### A12.8 Acceptance

On a revision declaring subject `applicant`, an asking line `Date of birth` and a computing line
`Age band` from (applicant, Date of birth):

- It loads; the item read gives `relation: "computes"` and `computed_from` with the field name, and
  no `filled_by` or `necessity`.
- A revision with `A` asked, `B` and `C` computed from `A` and `D` computed from `B` and `C` loads,
  and so does a computing line whose source is a stating line.
- Each refusal of A12.3 is refused and writes nothing, through `forms.load` and through
  `forms.add_item`, among them a self-cycle, a two-line cycle and a three-line cycle.
- With no answers, `Date of birth` is missing, `Age band` is not, and `computed_lines` lists `Age
  band` with `evaluated: false` and `missing_sources` naming (applicant, Date of birth). Answering
  it empties `missing_sources`, through the chain in the four-line revision as well. In that
  revision with `A` unanswered, `B` and `C` each list `A` and `D` lists `B` and `C`; with `A`
  answered, all four lists are empty and every entry still reads `evaluated: false`.
- An answer for (applicant, Age band) comes back unplaced with its reason and satisfies no premise.
- A rule with a premise on `Age band` is listed under `rules_unchecked` with `reason:
  "computed_premise"`, not evaluated as false.
- A computing line in a section rule gating removes is absent from `computed_lines`.
- `forms.lint` reads the revision clean, and flags a stored `computed_from` naming a missing field.
- A revision with no computing line exports in the format it exports in today. The fixture exports
  as `khive.forms/5` with content keys and no local ids, replays into an empty namespace with the
  same reads and the same `forms.check` reply, and the same document marked `khive.forms/4` is
  refused before any write.

## Amendment 13 (2026-12-10): channel premises

**Status**: Accepted 2026-12-10 (#7691). It does not change the status of the base ADR or of any accepted
amendment.

### A13.1 Context

#6892 section 2.2 point 17: "The same form's requirements differ on paper, by electronic signature
and through a portal. A rule's premise can name the channel, as it can name a field value." This
amendment lets a rule premise name a submission channel, lets `forms.check` say which channel a
check is for, and says what a rule with a channel premise does when the call names none. It is a
forms pack change only; the operation pack does not read channels under it. The operation pack
passes no channel to `forms.check`, so a revision with a channel rule gives a `channel_not_given`
entry in every check the operation pack makes: the untyped frontier (ADR-222 A32.2) counts it in
`forms_uncertainty` and reads the forms assessment as `incomplete`, and neither frontier asks the
lines such a rule would enable. The entry holds no step and no act. Carrying the channel to
`forms.check` is a separate change.

### A13.2 The channel list

`channels` is a term list the caller loads, as `purposes` is (A1.1): `forms.load` takes it beside
`kinds`, `roles`, `relations`, `counting_qualifiers` and `purposes`, and each channel is stored as a
form term of list `channel`. The list is open: a deployment loads `paper`, `electronic signature`,
`portal` or any other channel it needs, with no code change. Channel names are compared after the
folding every term list uses.

### A13.3 The channel leaf

A premise leaf may be `{"channel": "<term>"}`, in `depends_on` and in `when.any[].all[]` alike,
beside A2.4's field leaves:

```json
{
  "when": {
    "any": [
      { "all": [{ "channel": "paper" }] },
      {
        "all": [
          { "channel": "electronic signature" },
          { "field": "Applicant is under 18", "value": "Yes", "subject": "applicant" }
        ]
      }
    ]
  }
}
```

- A leaf names a channel or a field, never both; a channel leaf takes no `value` and no `subject`,
  because the channel belongs to the submission and not to a subject.
- The channel must be a term of the `channel` list, stored or loaded in the same call. An unknown
  channel refuses the load; it never waits as a pending wording does.
- A rule with a channel leaf is stored as grouped premises under A2.5's bounds (at most 16 groups
  and 128 leaves, channel and field leaves counted together). The leaf is stored in the rule's
  `premise_groups` and adds no edge: no `depends_on` edge points at a term.
- Two different channels in one `all` group are accepted as written. Such a group never holds,
  and `forms.check` reads it that way.
- A learned rule (A2.6) may carry channel leaves and stays advisory in `learned_rules`.
- Reads of a rule give each channel leaf as `{"channel": "<term>"}` in its group.

### A13.4 The channel of a check

`forms.check` takes an optional `channel`. Absent or null, the call names no channel. Given, it must
be a term of the `channel` list in the call's read set, or the call is refused as invalid input.
The channel is a parameter of the call only: no form, document type or rule stores a default, the
check never guesses one, and nothing writes it. It is not an answer key, and an answer that carries
`channel` is refused as any unknown answer key is. When given, the reply names it. The channel is
the caller's statement, as every answer is: `forms.check` attests nothing about how a document was
submitted.

With a channel given, a channel leaf holds when it names that channel, and rules are evaluated as
A2.5 evaluates them.

### A13.5 A rule with a channel premise and no channel

When the call names no channel, a rule in force with at least one channel leaf is neither met nor
failed, whatever its other groups hold: like a rule with an unresolved wording under A2.5, it fires
nothing, asks nothing through its targets and gives no finding. Unlike such a rule, its entry
leaves `consistent` as it is when it waits on nothing else (`pending` empty); an entry that also
waits on a wording makes `consistent` false, as A2.5's does. It is listed under `rules_unchecked` with the entry shape that list has, `{rule, form, page,
pending, message, when?, pending_groups?}`, plus `reason: "channel_not_given"` and `channels`, the
channels its leaves name in order of first appearance. `pending` keeps any wordings the rule also
waits on. Rules without a channel leaf are evaluated as before. A learned rule stays in
`learned_rules` whether or not a channel is given.

A rule with a channel leaf and a premise on a computed line (A12.4) is listed under
`rules_unchecked` with `reason: "computed_premise"` on every call, channel given or not, because no
channel makes it evaluable; when the call names no channel, its entry also carries `channels`.

### A13.6 Revisions loaded before this amendment

No migration. A rule loaded before this amendment has no channel leaf, so it applies on every
channel. A check of such a revision gives the reply it gives today, with or without a channel.

### A13.7 Refusals

Each refusal writes nothing.

- `forms.load` refuses a leaf with `channel` beside `field`, `value` or `subject`; a `channel` that
  is not a non-empty string; a channel that is not a term of the `channel` list; and a rule over
  A2.5's bounds.
- `forms.check` refuses a `channel` that is not null or a non-empty string, or that is not a term
  of the list.
- `forms.replay` refuses a channel term or a channel leaf in a format before the one below, a
  channel leaf that names no channel term of the document, and a rule whose `depends_on` edges do
  not equal its bound field leaves (a rule with only channel leaves has none).

### A13.8 Format and upgrade

An export that holds a channel term or a channel leaf selects `khive.forms/6`, which carries
everything the earlier formats carry, A12's `khive.forms/5` included. A document with neither keeps
the format it selects today. Export and replay keep channel leaves as written; they name a term, not
a node id. A stored premise leaf rejects unknown members, so a build that predates this amendment
fails to read a rule with a channel leaf: every serving reader of a store is upgraded before the
first channel leaf is loaded into it, and the release notes of the first release that carries
channel premises say so.

### A13.9 Acceptance

On a revision declaring subject `applicant` and an asking choice line `Applicant is under 18` with
values `Yes` and `No`:

- A load with `channels: ["paper", "electronic signature", "portal"]` and the rule of A13.3 stores
  the terms and the rule; the rule's read gives both groups with the channel leaves, and the rule
  has `depends_on` edges to its field leaves' targets only.
- With `channel: "paper"`, the rule fires and its section is asked. With `channel: "portal"` and
  the answer `Yes` for (applicant, Applicant is under 18), it does not fire. With
  `channel: "electronic signature"` and that answer, it fires.
- With no channel, the rule is under `rules_unchecked` with `reason: "channel_not_given"` and
  `channels: ["paper", "electronic signature"]`, its section is not asked, and `consistent` is
  unaffected; a rule with no channel leaf on the same form is evaluated.
- A rule with a channel leaf and a premise on a computed line (A12) is under `rules_unchecked` with
  `reason: "computed_premise"` both with `channel: "paper"` and with no channel, and its entry
  carries `channels` only when the call names none.
- A group naming `paper` and `portal` loads, and never holds.
- Each refusal of A13.7 is refused and writes nothing, among them an unknown channel at load, an
  unknown channel at check and a channel inside an answer.
- A revision with no channel leaf checks the same with and without a channel. The fixture exports
  as `khive.forms/6`, replays into an empty namespace with the same `forms.check` replies, and the
  same document marked `khive.forms/5` is refused before any write.

## Amendment 14 (2026-12-11): a premise on a yes/no answer

**Status**: Accepted 2026-12-11 (#7766). It does not change the status of the base ADR or of any
accepted amendment.

### A14.1 Context

Amendment 8 gives fields the `boolean` type and keeps choice values to `choice` fields. A premise
leaf names a field alone (any usable answer holds) or a field and one of its choice values (A2.4).
A leaf on a boolean field therefore cannot say which answer it needs: `{"field": F, "value":
"false"}` is refused because the field lists no value `false`, and a JSON `false` is refused because
a premise value must be a non-empty string. A line asked only when a yes/no answer is no cannot be
written as a rule; the workaround is a two-value choice field in place of the boolean one. This
amendment lets a leaf compare a boolean field's answer.

### A14.2 The leaf

A premise leaf on a field whose `value_type` is `boolean` may give `value` as a JSON boolean, in
`depends_on` and in `when.any[].all[]` alike, with or without `subject`:

```json
{
  "when": {
    "any": [{ "all": [{ "field": "Has a co-applicant", "value": false, "subject": "applicant" }] }]
  }
}
```

- The leaf holds when an accepted answer for that field in the leaf's scope (A2.4) is the JSON
  boolean equal to `value`. A false leaf needs a false answer: an unanswered field, a field whose
  answer is listed under `unresolved_answers` (Amendment 8), and a true answer all leave it false.
  The fixed point of A2.5 applies as it does to every other leaf.
- A leaf on a boolean field with no `value` keeps A2.4's meaning: any usable answer holds it, a
  false answer included.
- A JSON boolean `value` on a field of any other type refuses the load, and so does a text `value`
  on a boolean field; the message names the other form.
- A rule with a boolean leaf is stored as grouped premises under A2.5's bounds. The leaf keeps the
  `depends_on` edge to its field that a field leaf has, and stores the compared answer beside its
  target.
- A leaf whose field wording is unresolved waits as A2.5's leaves do and keeps its boolean. When
  the wording is decided as a boolean field the leaf binds; when it is decided as a field of another
  type the load gives a warning and the rule stays unchecked, as an unlisted value does today.
- A learned rule (A2.6) may carry boolean leaves and stays advisory. A rule with a boolean leaf on a
  computed line is listed under `rules_unchecked` with `reason: "computed_premise"`, as A12.4 lists
  any rule over a computed line.
- Reads of a rule give the leaf as `{"field": F, "value": true|false, "subject"?}`.

### A14.3 Revisions loaded before this amendment

No migration. No stored leaf compares a boolean answer, so every existing rule checks as before.

### A14.4 Format and upgrade

An export that holds a boolean leaf selects `khive.forms/7`, which carries everything the earlier
formats carry, A13's `khive.forms/6` included. A document without one keeps the format it selects
today. `forms.replay` refuses a boolean leaf in a format before 7, a boolean leaf on a field of
another type, and a rule whose `depends_on` edges do not equal its bound field leaves. A stored
premise leaf rejects unknown members, so a build that predates this amendment fails to read a rule
with a boolean leaf: every serving reader of a store is upgraded before the first such rule is
loaded into it, and the release notes of the first release that carries it say so.

### A14.5 Acceptance

On a revision declaring subject `applicant`, a boolean field `Has a co-applicant` and a section
`Co-applicant details` enabled by the rule of A14.2:

- The load stores the rule with one `depends_on` edge to the field; its read gives the leaf with
  `value: false`.
- Answer `false` for (applicant, Has a co-applicant): the rule holds and the section is asked.
  Answer `true`: it does not. No answer: it does not, and the rule is not unchecked. The answer
  `"false"` as text: it is listed under `unresolved_answers` and the rule does not hold.
- A `true` leaf holds on a true answer only. A leaf with no `value` holds on either answer.
- A `when.any` with one alternative holding the false leaf and one holding the true leaf holds on
  either answer and does not hold when the field has no answer.
- Each refusal of A14.2 and A14.4 writes nothing, among them a JSON boolean on a choice field and the
  text `"false"` on a boolean field.
- A leaf on an unresolved wording binds when the wording is decided as a boolean field, and gives
  the warning and stays unchecked when it is decided as a text field.
- The fixture exports as `khive.forms/7` and replays into an empty namespace with the same
  `forms.check` replies; the same document marked `khive.forms/6` is refused before any write.

## Amendment 15 (2026-12-12): a date answer, a source digest, a form named by its id, and an unknown member

**Status**: Accepted 2026-12-12 (#7796). It does not change the status of the base ADR or of any accepted
amendment.

Serves #7784 items 13, 14, 18 and 19 (a).

### A15.1 A date

A date is an ISO 8601 calendar date written `YYYY-MM-DD` in the proleptic Gregorian calendar: a
four-digit year, a month from `01` to `12`, and a day that the month has in that year. Nothing
else is a date: no time, no zone, no space before or after. `forms.check` lists an answer to a
`date` field that is not a date under `unresolved_answers`, with "a date field takes a date written
YYYY-MM-DD", as Amendment 8 lists a boolean answer that is not `true` or `false`, and the line
reads as not answered. A list answer is a date answer when it holds at least one entry and every
entry is a date.

### A15.2 A source digest

A revision's `source.sha256` is the SHA-256 digest of its source as 64 hexadecimal digits, in upper
or lower case alike. `forms.load` refuses any other text, an algorithm prefix such as `sha256:`
among them, quoting the value and writing nothing. A revision loaded before this amendment keeps
what it holds. The field keeps its name and its one algorithm: the `<algorithm>:<hex>` shape of
ADR-222 Amendment 46 is the digest of an operation's document record, not this one.

### A15.3 A form named by its id

`forms.neighbourhood` given a form's id, in `node` or in an entry of `nodes`, answers for that form
when the namespace holds one revision of it. When it holds more than one, the call is refused
naming every revision held, as `forms.fields` refuses it, and the id is never read as a field or a
term spelled the same; the caller names one revision as `<id>@<revision>`.

### A15.4 An unknown member

`forms.load` refuses a document with a top-level member outside the format, naming the member and
writing nothing. The format's members are `form_id`, `revision`, `title`, `printed_number`,
`printed_edition`, `source`, `document_type`, `issuer`, `terms`, `purposes`, `subjects`, `fields`,
`sections`, `items`, `rules`, `relations` and `constraints`.

### A15.5 Acceptance

- `2026-02-30` is listed under `unresolved_answers`; `2024-02-29` is taken; `2026-12-12T00:00:00Z`
  is listed; `2026-12-12` with a space before it, and with a space after it, is listed.
- A `source.sha256` of `abc`, of 63 digits and of `sha256:` before 64 digits are each refused,
  quoting the value and writing nothing; 64 digits load in lower case and in upper case.
- With one revision of F loaded, `neighbourhood(node="F")` answers; with three, it is refused
  naming revisions 1, 2 and 3 and is not read as a field named F, and `F@2` answers.
- A document with a top-level member `notes` is refused, naming `notes`, with nothing written.

## Amendment 16 (2026-12-12): comparing two revisions of one form

**Status**: Accepted 2026-12-12 (#7875). It does not change the status of the base ADR or of any
accepted amendment.

Serves #7784 item 19 (b) and #7842.

`forms.compare(form, from_revision, to_revision, groups?)` is a read. The first three inputs are
required nonblank strings. `form` is the form id. Each revision is its exact stored revision string,
including when both are the same. The call reads the forms graph once in the caller's scope. Each
pair (form id, revision) must name exactly one visible form and both must be in the same namespace.
Refuse a missing or ambiguous match or a pair in different namespaces. An unreadable revision is
indistinguishable from a missing one. Never list alternatives or infer a latest revision.

Omitting `groups` requests every group this version compares. When supplied, `groups` must be a
nonempty list of distinct names drawn from the four supported groups below. Refuse an unknown,
unavailable or repeated group by name and refuse a malformed list. Do not compute an unrequested
group's differences, charge them to a requested group, or use them to refuse an otherwise bounded
result. All selected groups still use the same graph.

The reply gives the form id and both revision strings, `compared`, and `not_compared`. Each group
occurs once, either as a member of `compared` with arrays `added`, `removed`, `changed` and
`ambiguous`, or by name in `not_compared`. That list includes every supported group the caller
omitted as well as every unavailable group. An empty difference describes only the compared groups.
The first version compares four groups.

- `fields` records the canonical fields and choices used on the revision's items. Compare membership
  by field key and, for a choice, its field and value key. These are uses of shared definitions. Two
  revisions read today cannot recover earlier edits to a shared definition.
- `printed_requirements` records items that require a document, stated necessity and groups on
  items, and printed rules with their text, page, necessity, premises and conclusions. Keep the
  grouping of alternatives and the direction of every reference. A rule stored before origins were
  named is printed under the existing compatibility rule.
- `selectors` records every printed item by order and folded label with its exact label, page,
  section membership, and the effective order and parentage of sections. Preserve distinct
  occurrences. Include item selection and the targets selected by printed rules. A changed target or
  section order must be visible.
- `asking_lines` records items whose relation is `asks`, including its default. Retain the printed
  wording and kind, the bound field or choice, about, state, filled_by, known_to and its relation,
  repetitions, necessity, group and proposed field when present.

The first version lists `form_metadata` (title, printed identifiers, issuer, source and document
type), `field_definitions` (definitions, aliases, types, roles, vocabulary names and narrowing),
`subjects` (including relations and issuer classes), `terms`, `stating_lines`, `computed_lines`,
`learned_rules` (including evidence), `document_types`, and `provenance` (load and edit history) in
`not_compared`. Listing a reference to one of these objects does not compare that object.

Use the content keys of the forms export with the owning revision prefix removed from local keys and
references to the root represented by the same root symbol. Preserve typed values. Disregard storage
ids, insertion order and export bookkeeping. Sort groups, keys and unordered collections
deterministically, retaining multiplicity. A key on one side gives a row with the key and its value.
A key on both sides with different values gives the key, `before` and `after`. A changed key is a
removal and an addition. Never guess a pairing by similar wording. Nonunique keys retain every
candidate from each side in one ambiguous row. A missing required reference or malformed stored
value refuses the comparison.

Each selected group has the same limit of 1,000 difference rows and 1,048,576 bytes of compact JSON
for its four arrays together as one object. A row is one entry in any of the four arrays. If a group
exceeds either limit, refuse the whole call, naming the group, its total difference row count, the
exceeded limit and the measured size in that unit. When several exceed a limit, report the first by
group name, checking the row limit first. Never truncate a group or return other groups on failure.
Apply the existing graph read limits. The call writes no forms, operations or approvals.

Acceptance uses a fresh-store export and replay producing the same comparison and an identical
revision producing no differences. Swapping the order of sections changes selectors. Two lines
labelled Name at orders 7 and 8 survive independently when only one target changes. A hidden second
revision produces precisely the missing-revision refusal. Check a changed necessity, a changed
printed premise, both sides of each size limit, an unknown argument and the complete list of
excluded groups. When selectors exceed the limit, the default call refuses with their name and count
and no partial result. A call for fields alone succeeds with selectors in `not_compared`. Reversing
the requested group order leaves the reply unchanged.
