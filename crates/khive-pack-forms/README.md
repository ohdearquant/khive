# khive-pack-forms

A typed graph of printed forms for khive. It stores who issues a form, what kind of document each revision is, the form's sections and items, the field each item means, the allowed values of a choice field and the rules printed on the form, and keeps one field per meaning however many forms print it and however they word it.

The input to `forms.load` is a document description supplied by the caller, with a form id,
revision and source URL and digest. It does not read a PDF or visit an entry screen. A screen can
be described with the same items, sections and optional widget metadata; the caller supplies its
revision and source evidence just as for a printed document.

The document may also give `printed_number` and `printed_edition`, each as text, for the number
and edition printed on that form revision. These are kept exactly as supplied, including leading
zeroes, punctuation, whitespace and empty strings; they do not replace the `form_id` or
`revision`. Form views show them when present, and export and replay preserve them. Either may
be omitted or null; non-string values are refused. An export with these properties alone keeps
the `khive.forms/1` format.

The pack is linked into the server and selected by name (`--pack forms`, beside `kg`).

## Verbs

| Verb                  | What it does                                                                                                                                                                                                                 |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `forms.load`          | Load one form from a document in one transaction.                                                                                                                                                                            |
| `forms.add_item`      | Add an item to a loaded form and report which fields its label matches.                                                                                                                                                      |
| `forms.same`          | Record that an item means an existing field, or a new one.                                                                                                                                                                   |
| `forms.split`         | Record that one label names two things: rename, add, and a general field over both.                                                                                                                                          |
| `forms.fields`        | Find all fields named by a wording, optionally limited to one form or to fields on no readable form. Large unscoped replies list form scopes; scoped replies over the byte budget are refused. Use `format=json` for exact spellings. |
| `forms.resolve`       | Find the field a wording means, from the exact wording down to its initials and its words; a shared wording resolves as ambiguous, and a miss names the nearest fields. With `form`, only the labels that form prints count. |
| `forms.neighbourhood` | Read one node with its typed edges.                                                                                                                                                                                          |
| `forms.terms`         | List the loaded kinds, roles, relations, purposes and counting qualifiers, each with its definition and aliases, and whether a relation carries.                                                                             |
| `forms.subjects`      | List the subjects one form revision declares; unless one is named, the current revision: greatest stored creation time, ties broken by the greater revision string.                                                          |
| `forms.check`         | Check a set of forms and answers against the printed rules.                                                                                                                                                                  |
| `forms.lint`          | List nodes that break the store's invariants.                                                                                                                                                                                |
| `forms.export`        | Export the forms graph keyed by content.                                                                                                                                                                                     |
| `forms.replay`        | Write an export into another namespace.                                                                                                                                                                                      |

A replay too large for one write is written in units, with a marker in the namespace until it
finishes or is abandoned. While the marker is present, every other forms verb refuses with
`forms_replay_in_progress`, naming the document's digest, the state and the unit counts. Each
forms write also checks for the marker in its own transaction, so a write that started before the
replay's first unit cannot commit while the marker is present. A refusal at this later check
reports `forms_replay_in_progress` without marker details, since the marker may change after the
transaction rolls back. Replay of the same document resumes the remaining units; `abandon: true`
removes its written units and marker.

For a replay written in units, `forms.replay` with `abandon: true` removes the written units in
reverse order. Each unit's node deletion reads the keys currently held by its nodes, including
keys changed since the replay wrote them; keys held by other nodes do not add to that read.

## Types and edges

To add an option for an existing choice, pass `value: {field, value}` to `forms.add_item`,
with the field name and the name of one of its values. The field must be bound to an item
on that form revision, and the value must belong to that field. An unknown field or value, or a
value belonging to another field, refuses the request without writing. Pass `value` on its own,
without `field` or `same_as`. The item view and export carry the binding as they do for a loaded option.
Omitting `value` preserves the existing behavior. A non-choice item bound to a value is kept
with a warning, as in `forms.load`.

A field's `value_type` is `text`, `date`, `amount`, `identifier`, `choice`, `boolean` or
`list`. `forms.check` accepts JSON booleans for boolean fields and JSON arrays for list fields,
including `false` and empty arrays. Choice values remain exclusive to choice fields.
Nested arrays and objects in a list compare structurally and do not compare equal to text containing
their JSON representation. On a line with `selects`, only text and number members of a list name
subjects, and an empty list counts as an answer.

An export containing a `boolean` or `list` field uses `khive.forms/3`. Replay accepts this
format and refuses either field type under an earlier marker, so older readers cannot silently
replay fields whose answers they do not understand. Exports with only the earlier types retain
their existing format selection. All readers of a shared store must support these types before
they are loaded.

When `forms.add_item` receives `field`, the reply and item detail keep the complete validated
proposal as `proposed_field`: name, definition, value type, aliases, choice values and their
definitions, exclusive (default false), and comparison when supplied. Empty lists are kept as
`[]`. This is historical evidence captured before alias conflicts are filtered; it survives
`forms.same` and `forms.split` even when the item is bound to a different field. An unresolved
proposal claims no field name or alias and does not create or bind a field implicitly. Requests
using `same_as` and historical items without a proposal omit the property. Export/replay preserve
it without UUID remapping and retain the `khive.forms/1` format for this passive extension;
malformed proposal metadata refuses replay before any write.

All ten types are `concept` entities: `form_issuer`, `document_type`, `form`, `form_section`, `form_item`, `field`, `field_value`, `form_rule`, `form_subject` and `form_term`. The pack adds typed endpoint rules for `contains`, `variant_of`, `links_to`, `competes_with`, `composed_with`, `precedes`, `depends_on` and `enables` between them; `depends_on`, `precedes` and `links_to` between concepts are open only for these pairs. A `form_issuer -contains-> form` edge means issued-by, distinguished from part-of by the node types. Forms are grouped by issuer, document type and subject, and `entity_type` tells forms rows apart.

A document may relate its form to other forms (`relations`: a relation and a form id, with an optional revision). A relation to a form that is loaded is written as an edge. One to a form not loaded yet is kept on the form as `relations_pending`, which `forms.neighbourhood` shows, and is written when that form loads; the load that writes it counts it as `relations_completed`. A pending relation that names no revision is written by the first revision of that form loaded, and later revisions leave it alone. A symmetric relation that both documents state is written once. A relation to the form itself, or to a form id that has several loaded revisions with none named, is not kept and comes back as a warning.

## Document types

Every form revision belongs to a document type, which contains it. A document may declare its type (`document_type`: `id`, `name`, `origin` of `applicant`, `third_party` or `work`, and an optional `issuer_class`). A form that declares none gets a type minted from its form id and title, with origin `applicant` and marked `minted`; a later revision that declares the type under that id replaces the guess, and a declaration that disagrees with a declared type is refused. `forms.lint` lists minted types and forms that no type contains, and neither keeps the graph from being clean.

`origin` identifies which side produces the document: `applicant` for the applying side,
`third_party` for an outside issuer, and `work` for a document produced by the work itself. It is
document-type metadata; it does not record that a particular document has been produced.

An item says what it does with its field (`relation`): it `asks` for it (the default), `states` it, or `requires` an attached document. A stating line is a value every document of the type carries printed on it; it names its subject and field and nothing else, `forms.check` never asks it, and an answer keyed to it comes back unplaced. A requiring line is an `attachment` item naming the id of the type it takes (`document_type`), with a writer and a necessity like an asking line; the type must already be loaded and must not be the form's own, so two types that require each other cannot both load. `forms.check` does not yet report a requiring line, because no answer attaches a document. The decisions are recorded in [ADR-223](../../docs/adr/ADR-223-forms-document-types.md).

An outside system that holds values about a subject, such as a permit portal, is declared the way a document type is, with `system: true` in place of an `origin`: its record is loaded once as a form whose subjects and stating lines say which fields it holds for whom. Every line of a system's record states its field; a document that gives one an asking or requiring line is refused at `forms.load` and at `forms.add_item`, a declaration with both `system` and `origin`, or with neither, is refused, and a type minted for a form already loaded is never declared a system. The mark comes from [ADR-222](../../docs/adr/ADR-222-operation-graph.md) Amendment 1, A1.4 point 2.

## Subjects and lines

A **line** is one item on one revision of a form, such as a question, an option or an attachment
slot. Its label names it; an optional `description` holds the exact text the form prints at it,
and its field is the meaning of the answer. `forms.load` and `forms.add_item` accept the
description, item views show it when present, and export and replay preserve it. Two lines
can share a label or field and still differ by form, subject, state or printed position. In the
`requiring` output of `forms.check`, `line` is the item's UUID and `item` is its label. A `missing`
finding lists the items one answer would fill under `lines`.

A field is role-free: `legal name`, never "the applicant's legal name". Whose value a line asks for is a subject the form revision declares: a party or a thing, with a kind and a role from term lists the caller loads (`terms` in the document), an optional qualifier, an optional row count (`repeats`, from 1 to 100) and named relations to other subjects of the same form. A subject belongs to its revision and is never merged with another form's.

`forms.neighbourhood` on a field lists under `stated_by` every line that states the field, each with its document type, whether that type is a system, its form and revision, and the subject and role it states it of. `document_type:<id>` names a document type as a node; the reply gives its system mark, origin, issuer class and the forms it contains, and lists under `requires` one row per requiring line of the revision of each of those forms loaded last (`form`, `revision`, `item`, `document_type`, `necessity`, and `group` on a `one_of` line).

`forms.neighbourhood` also takes `nodes`, a list of 1 to 1,000 names, in place of `node`. It loads the forms graph once and answers `{depth, replies}`: one entry per name in the order given, each `{node, reply}` with the reply a call with that `node` gives, or `{node, refused}` with the message such a call is refused with when no node has that name. A caller that reads many nodes of one namespace makes one load instead of one per name.

A field may be known by other names in vocabularies (`known_as: [{vocabulary, name}]` on a field of `forms.load`). Each name is held as the key `forms/<vocabulary>/field/<name>` on the field, written with the load, so one name in one vocabulary names one field: a second field given it is refused, while the same name in another vocabulary is accepted. A vocabulary may not be named after an operation node type (`reserved_vocabulary`). Export and replay keep the names.

A term may carry aliases (`{name, definition?, aliases?}`). A name or an alias resolves to its term, so a later document that names a loaded term by any of its wordings means that term and adds its further wordings as aliases; a term whose wordings name two loaded terms of one list is refused. Subjects are stored under the canonical names. Two more lists sit beside kinds, roles and relations: `counting_qualifiers`, the qualifiers that only count ("first", "second", "additional"), compared after folding case and spaces; and `carrying_relations`, the relations by which one subject carries another ("belongs to"), each a relation listed in the same document or loaded before it. `forms.neighbourhood` on a term shows its aliases and whether it carries.

On a form that declares subjects, each item that asks for a field says which subject it is `about` and which subject writes it (`filled_by`); `forms.load` refuses an item that names an undeclared subject. An item may also carry a `state` (a former and a new value of one field), its own `repeats`, a `necessity` (`required`, the default on such a form, `optional`, `one_of` a named `group`, or `at_least_one_row`), and `selects`, the subjects its value may name. A printed rule may enable a subject as well as a section or an item.

A field may be declared for roles (`roles: [role]` on a field of `forms.load`, each a loaded role). A line that binds such a field must be about a subject holding one of those roles: a line about a subject with another role, or about no subject, is refused as `field_role_refused`, naming the line, the field and the role, by `forms.load`, by `forms.add_item` with `same_as` or `value`, and by `forms.same`. A field with no roles binds a line about any subject. A reused field keeps the roles it was loaded with and refuses a document that gives it others, and only `forms.load` takes `roles`. `forms.split` leaves the field it splits declared for its roles; the field it creates for the moved line is declared for no role.

An item may say which subject already holds its value apart from the one who writes it (`known_to`): a declared subject, or `{"relation": ...}` for the subject its own subject names under that relation, so a line about an account held at a receiving party is known to that party. A form may declare the purposes it serves (`purposes`), each a term from the `purposes` list; the purpose term lists its forms in `forms.neighbourhood`.

A form may hold two of its lines to match or to differ (`constraints`: `must` is `match` or `differ`, `lines` names two lines by subject, field and state, `text` is optional). Each field compares its answers one way (`comparison`): `exact`, `folded` (case and spacing ignored), `digits` (only the digits count, and a pair where an answer holds no digit is not compared), or `key`, where each answer carries a caller-supplied `key`. A field that states no comparison compares exactly. `forms.load` refuses a constraint whose lines are not printed on the form or compare differently, and a field reused with another comparison than the one it was loaded with, no comparison counting as `exact`, so a later form never changes what an earlier form's constraint means.

`forms.check` takes answers keyed by subject, field, row and state, fills only the lines they belong to, and reports each line a necessity leaves open as a `missing` finding. Each `missing` finding reports its effective obligation in `necessity`: `required`, `at_least_one_row` or `one_of`. An answer that names no subject fills only lines about none; where the checked forms ask for its field only of subjects, it comes back unplaced. A line whose subject, section or item is enabled by a rule whose premise does not hold is not asked, and counted apart. An answer that fills only lines that are not asked comes back under `answers_not_asked` and holds no premise, so it brings nothing else into play. This holds for forms loaded without subjects as well: an answer to a line that a printed rule brings into play, given while the rule's premise does not hold, makes the check inconsistent. A required line that is bound to no field yet is reported as `line_without_field`. A constraint whose two lines are answered and asked, and whose answers break it, is reported as `constraint_unmet` naming both lines; one that cannot be compared, such as a `key` comparison with an answer that gives no key, comes back under `constraints_unchecked`. A `missing` finding names who writes the line and who already holds it. Answers that fit no subject or line come back with the reason.

A rule conclusion may select a printed item by an unambiguous label (`{"item":"Name"}`), or by
label and order (`{"item":{"label":"Name","order":7}}`) when the label repeats. Both identify
items only in the rule's own form revision. The object has exactly `label` and `order`, both
required and non-null; labels use the existing case, punctuation and spacing normalization.
Selector order uses the existing JSON-number or i64 integer-text parser, then refuses a JSON
number with a fractional part. Zero and negative orders remain accepted, and matching keeps
the exact item key: integer `7` does not match `7.0`. An item's own loaded order may still have
a fractional part, such as `7.5`; this restriction applies only to the object selector.
An unknown member, missing item or ambiguous string label refuses the whole load. The selected
item remains the ordinary `enables` target, shown by its ID and key in neighbourhood edges and
by its label and order in the form outline. Export/replay preserves the target key with fresh
UUIDs and retains `khive.forms/1` for this selector alone. `links_to` keeps its string grammar.

Two limits hold for now. A `one_of` group counts a choice line by its field, so the options of one choice cannot sit in different groups. A line repeats at most 100 times, because a check reports each unfilled row.

A required question and its options in a `one_of` group report one missing answer when all the
group's lines share that answer slot. A group spanning different fields remains a separate
requirement. A rule can repeat a premise or conclusion without creating duplicate edges.
`forms.lint` recognizes a field or choice value referenced by a printed rule as sourced by that
rule, even when no item asks for it. `forms.load` warns when a choice item binds a non-choice field,
or when a non-choice item binds a choice field or value; it keeps the supplied item for inspection.

The accepted necessities are `required`, `optional`, `one_of`, `at_least_one_row` and
`not_stated`. Explicit `not_stated` preserves the source's silence about necessity: it creates
no necessity-derived missing finding and owes no attached document. It remains answerable
and subject to printed rule gates. A stating line still carries no necessity, and only
`one_of` carries a group. Omitting necessity or passing null defaults a written line to
`required` when its form declares subjects; on a form with no subjects, it remains absent.

A printed rule may carry a `necessity` for the items it directly enables. For each asked
item, the strongest necessity on a holding printed rule that directly enables it takes
effect; if none of those rules carries one, the item's own necessity applies. The order is
`required`, `at_least_one_row`, `one_of`, `not_stated`, then `optional`, strongest first.
An item with enabling rules but no holding rule is not asked and gives no missing finding.
A rule carrying a necessity must directly enable at least one asking or requiring item. Its
`one_of` necessity uses the enabled item's existing group. A rule enabling a section or subject
gates its lines as before; its necessity applies to directly enabled items. An item governed by
an active rule necessity is reported through its effective necessity, rather than as an unfilled
rule conclusion. The `requiring` list reports the effective necessity for an asked requiring line.

An export containing explicit `not_stated` uses `khive.forms/2`, or version 3 when it also
contains a boolean or list field. Replay accepts both formats,
validates necessities and relation/group restrictions before writing, and refuses a version-1
document carrying explicit `not_stated`. Legacy-only exports remain `khive.forms/1`.
The Operation frontier counts otherwise-unmet non-owed requiring lines under
`lines_not_owed.no_necessity`, preserving the precedence of disabled rules, optional unbound
slots and documents already meeting the line. All serving Forms readers and the Operation
consumer must support the stored extension before callers create it.

Rules keep the existing `depends_on` conjunction and can instead use positive alternatives:

```json
{
  "text": "Give supporting details",
  "page": 1,
  "when": {
    "any": [
      { "all": [{ "field": "Employment", "value": "Employed", "subject": "applicant" }] },
      {
        "all": [
          { "field": "Income", "subject": "applicant" },
          { "field": "Savings", "subject": "applicant" }
        ]
      }
    ]
  },
  "enables": [{ "item": "Supporting details" }]
}
```

Use one premise form per rule. `when` accepts 1–16 nonempty alternatives and at most 128 leaf
occurrences in total, including duplicates. It accepts no nested operators, negation, row or
state selector. Optional `subject` also works on a legacy `depends_on` leaf and must name a
subject declared by that rule's own form revision. Subject-scoped conjunctions have the same
128-leaf limit. Omitted/null subject keeps the existing unscoped meaning; unchanged legacy
conjunctions keep their existing bounds and empty-list behavior.

A scoped leaf reads any usable, accepted row/state answer for that subject on that revision.
An answer for another subject or revision, an unplaced answer, and an answer removed by the
rule-gating fixed point cannot satisfy it. Existing answer-placement rules still apply: a
scoped premise does not create an asking line for a rule-only field. Any unresolved field or
value anywhere keeps the entire rule in `rules_unchecked`, including when another alternative
would hold. `forms.same` and `forms.split` preserve grouping and subject scope while resolving
pending wording. Rule detail includes `when`; unchecked explanations include `pending_groups`,
with one-based group numbers and the pending leaf's optional subject.

`forms.check` validates grouped rules only on the requested form revisions. A malformed rule
or missing premise target on another form does not prevent the check; selecting that form
still refuses.

Scoped/grouped rules export as `khive.forms/2`, or version 3 when the export contains a boolean
or list field. Replay remaps targets to fresh local IDs and
validates each leaf, its owning subject and exact agreement with premise edges before writing.
A version-1 marker on these semantics refuses. Every binary serving that store must be upgraded before the first rule using these features is loaded.

Export and replay use the same semantic-format guard. A rule carrying `premise_groups`,
`when`, learned origin, `evidence` or `necessity`, or an item carrying `not_stated`, requires version 2.
Property presence includes null or malformed values; the version marker never replaces the
feature's own validation. Legacy-only documents and passive `proposed_field` evidence keep
version 1. Upgrade every reader before loading a rule necessity: an older reader that already
accepts version 2 may ignore this property.

## Learned rule evidence

Rules default to `origin:"printed"`, retaining their printed page, identity and checking behavior.
A rule with `origin:"learned"` omits `page` and supplies `evidence`: 1–16 distinct nonempty
strings, each at most 2048 UTF-8 bytes. These are opaque caller references, retained in order;
loading them neither fetches nor verifies them. Learned text is unique after normalization
within its form revision. Printed rules cannot carry learned evidence.

Learned rules are advisory. `forms.check` lists them as
`learned_rules: [{id, form, text, origin:"learned", evidence, checked:false}]` for the forms
being checked. It does not evaluate their predicates, gate their conclusions, emit unmet-rule
findings for them, or include them in `consistent`, even when their vocabulary is unresolved.
The array is empty when no checked form owns a learned rule. A later explicit contract is
required to give a learned rule authority.

Rule and node views show learned evidence without a fabricated page. Lint requires learned
evidence and an owning form, checking only their source shape. Semantic exports use
`khive.forms/2`, or version 3 when the export contains a boolean or list field; replay preserves
fresh local identities, provenance and advisory behavior,
and refuses learned semantics under a version-1 marker. Legacy printed rows without origin
remain printed without a backfill. Every binary serving that store must be upgraded before
the first rule using these features is loaded.

The optional [printed-form replay measurement](docs/replay-measurement.md) records validation
and complete fresh-store replay timings before any performance changes. It is ignored by the
ordinary test run and requires an explicit owner run; no benchmark result is bundled.
