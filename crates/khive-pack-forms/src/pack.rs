//! The forms pack: its declaration, its verbs and their dispatch.

use async_trait::async_trait;
use khive_runtime::{KhiveRuntime, NamespaceToken, PackRuntime, RuntimeError, VerbRegistry};
use khive_types::{
    EdgeEndpointRule, EntityTypeDef, HandlerDef, IdResolutionMode, Pack, ParamDef, VerbCategory,
    Visibility,
};
use serde_json::Value;

use crate::handlers::{self, Ctx};
use crate::vocab::{FORMS_EDGE_RULES, FORMS_ENTITY_TYPES};

const fn param(
    name: &'static str,
    param_type: &'static str,
    required: bool,
    description: &'static str,
) -> ParamDef {
    ParamDef {
        name,
        param_type,
        required,
        description,
        resolution_mode: IdResolutionMode::NotApplicable,
    }
}

const DOCUMENT: ParamDef = param(
    "document",
    "object",
    true,
    "One form revision: {form_id, revision, title, printed_number?, printed_edition?, source: {url, sha256}, document_type?: {id, name, origin | system: true, issuer_class?}, issuer?: {name, jurisdiction}, terms?: {kinds?, roles?, relations?, purposes?, counting_qualifiers?: [name | {name, definition?, aliases?}], channels?: [name | {name, definition?, aliases?}], carrying_relations?: [relation name]}, purposes?: [purpose], subjects?: [{id, kind, role, qualifier?, repeats?, relations?: [{relation, to}]}], fields?: [{name, definition, value_type, aliases?, known_as?: [{vocabulary, name}], narrows?, values?: [{name, definition}], exclusive?, comparison?, roles?: [role]}], sections?: [{label, order, sections?}], items?: [{label, description?, page, order, item_kind, relation?, filled_by, document_type?, about?, known_to?, state?, repeats?, necessity?, group?, selects?, section?, field?, value?, widget?, links_to?, computed_from?}], rules?: [{text, page, necessity?, depends_on?: [{field, value?}], enables?: [{section | item | subject | form}]}], relations?: [{relation, form, revision?}], constraints?: [{must, lines: [{subject?, field, state?}, {subject?, field, state?}], text?}]}. printed_number and printed_edition are the exact text printed on the form, distinct from form_id and revision. constraints.lines names two items. An item description is the exact text the form prints at that item. item_kind is text, choice, signature or attachment; relation is asks (the default), states, requires or computes: a states item carries no filled_by, necessity or known_to, a requires item is an attachment whose document_type is the id of a loaded document type, and a computes item is a text or choice item about a declared subject that binds one field resolving now and names computed_from, 1 to 16 {subject, field} carried by asks, states or computes lines of the same revision, with no filled_by, necessity, group, known_to, document_type or selects, no collision with another line and no cycle; the pack records what a computed line follows from and computes no value; origin is applicant, third_party or work, and a document with no document_type gets one minted from form_id; value_type is text, date, amount, identifier, choice, boolean or list; necessity is required, optional, one_of (with group), at_least_one_row or not_stated (explicitly unknown and non-owed; omission/null keep existing defaults); relation is competes_with, composed_with, precedes or depends_on, toward a form already loaded; comparison is exact, folded, digits or key; must is match or differ; known_to is a declared subject, or {relation} for the subject the item's own subject names under that relation. A role term object may give issuer_classes as a list of issuer class strings; the declaration belongs to this form revision. forms.terms reports, for each role, the union from current readable form revisions. A term named by a name or alias of a term already loaded in its list is that term, and the document's further wordings of it become its aliases; a term whose wordings name two loaded terms of one list is refused. A subject's kind, role, counting qualifier and relations, and a form's purposes, are matched under the canonical names. counting_qualifiers are the qualifiers that only count (first, second, additional); channels are the ways a form may be submitted (paper, an electronic signature, a portal), which a grouped rule premise names as a {channel} leaf; carrying_relations names relations of terms.relations or already loaded, by which one subject carries another. A rule premise on a boolean field gives value as JSON true or false, in depends_on and in when alike, and holds only on that answer; a text value names a choice value of a choice field.",
);
const ITEM_ID: ParamDef = param(
    "item",
    "string",
    true,
    "Id of an item that has no field yet, as forms.add_item returned it.",
);

pub(crate) static FORMS_HANDLERS: [HandlerDef; 13] = [
    HandlerDef {
        name: "forms.load",
        description: "Load one form revision from one document in one transaction: the form, its issuer, sections, items, the fields and choice values the items mean, printed rules, and relations to other forms. A form_issuer -contains-> form edge means issued-by, distinguished from part-of by the node types. Repeated premises or conclusions write one edge per target. A rule directly enabling an item may give it a necessity from the same values as an item; one_of needs the item's group. A rule takes legacy depends_on or when={any:[{all:[{field,value?,subject?},...]}]}, not both: 1..16 nonempty alternatives and at most 128 leaf occurrences. Optional subject names a subject of the rule's own revision; scoped depends_on uses the same leaf bound. Omitted or null subject preserves unscoped behavior. Any unresolved leaf keeps the whole rule unchecked, including when another branch holds. A grouped leaf may instead be {channel}, naming a channel of the term lists and nothing else; it writes no premise edge, and holds when forms.check names that channel. A rule item conclusion accepts a unique label or {label, order}, selecting exactly that printed item in this form revision. The label uses the existing case/punctuation/spacing normalization; order uses the existing number or integer-text parser, refuses a JSON number with a fractional part, and matches the exact content key without normalizing 7.0 to 7. This restriction applies only to the object selector; loaded item orders may still have fractional parts. Unknown or missing selector members, no match and an ambiguous label refuse the whole load. This object selector is not accepted by links_to. A choice item bound to a non-choice field, or a non-choice item bound to a choice field or value, is kept with a warning. A relation to a form not loaded yet waits on this form (relations_pending, read back by forms.neighbourhood) and is written when that form loads (counted as relations_completed); one that names no revision is written by the first revision loaded. A symmetric relation both documents state is written once. A relation to the form itself, or to a form id with several loaded revisions and no revision named, is not kept, with a warning. Loading the same form_id and revision again from the same source (by its sha256) changes nothing; from a source with another sha256 it is refused (form_revision_source_mismatch) and writes nothing, as a changed document is loaded under a new revision. A live field with the same name, definition and value type is reused, and keeps any alias the document gives it that no other live field answers to (counted as aliases_added; the others come back as warnings); a live field of that name with another meaning leaves the items asking for it without a field, with a warning, to be decided with forms.same or forms.split; a printed rule whose premise names such a field is kept, marked as waiting on it. An exclusive choice field holds at most 48 values, and a reused exclusive field's new values exclude its existing ones. A form may declare subjects, the parties and things its items are about: each has an id unique in the form, a kind and a role from the term lists (loaded by any document under terms and kept), an optional qualifier and row count (repeats), and named relations to other subjects of the form. On such a form every item that asks for a field names the declared subject it is about (about) and the declared subject who writes it (filled_by), and is required unless it states another necessity; an item naming an undeclared subject refuses the whole document. state tells apart two items on one subject and field (a former and a new value), repeats gives an item its own row count, and selects lists the subjects an item's value may name. A rule may enable a subject, so that its items are asked only when the rule's premise holds. A field may name in narrows one broader field of its own value type, loaded or listed earlier in the document: every answer to it is also an answer to the broader one. It is kept as a contains edge from the broader field, which stays an ordinary field; giving it again changes nothing. A narrows that names the field itself, a general wording, a field of another value type, a field the document leaves undecided or no loaded field, that would close a cycle, or that is given for a field already narrowing another refuses the whole document. forms.check and forms.resolve do not follow it. A field may list in roles the roles, from the term lists, of the subjects its items may be about: an item binding it that is about no subject, or whose subject holds another role, refuses the whole document as field_role_refused, naming the item, the field and the role, and forms.add_item with same_as or value and forms.same refuse such an item the same way. A field with no roles binds an item about any subject. A reused field keeps its roles, and a document that gives it other roles is refused; only forms.load takes roles. Rule origin is printed by default. A learned rule has origin learned, omits page, and supplies 1–16 distinct nonempty evidence references of at most 2048 UTF-8 bytes each. These references are retained as opaque evidence; they are not fetched or verified. Learned text identity is unique within the form revision, and learned rules stay advisory.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[DOCUMENT],
    },
    HandlerDef {
        name: "forms.add_item",
        description: "Add one printed item to a loaded form and say which field it means. With value={field,value}, the item means that value of an existing field already bound to an item on the form revision; an unknown value or a value of another field is refused. Pass only one of value, field and same_as. With same_as the item means that field and its label becomes an alias of it. With field, a live field already named or aliased by the proposed name comes back as status match, so the caller decides same (forms.same) or different (forms.split); when no field has that name, the up to three nearest fields of the same value type come back as status no_match, sharing a word or not, and the proposed field is created only when no field of that type exists (status new_field). In match and no_match the item is added without a field. Every field proposal is retained as proposed_field in the reply and item views, before alias filtering, and survives explicit same or split decisions as historical evidence.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("form", "string", true, "The form: its id, its form_id, or form_id@revision."),
            param("item", "object", true, "The printed item: {label, description?, page, order, item_kind, relation?, filled_by, about?, known_to?, state?, repeats?, necessity?, group?, selects?, section?, widget?, computed_from?}, checked against the subjects its form declares as in forms.load. description is the exact text the form prints at the item. A computes item takes same_as, and each of its sources is already carried by a line of the revision."),
            param("field", "object", false, "The proposed field: {name, definition, value_type, aliases?, values?, exclusive?, comparison?}; its complete validated proposal is retained on the item."),
            param("value", "object", false, "Bind an option item to an existing value: {field, value}. The value must belong to the field, and another item of this form revision must already mean the field or one of its values. Cannot be combined with field or same_as."),
            param("same_as", "string", false, "The id or name of the field this item means."),
        ],
    },
    HandlerDef {
        name: "forms.same",
        description: "Give an item that has no field its field: an existing one (field) or a new one (new_field). The item's label, and each further wording in aliases, becomes an alias of the field unless another field already answers to it; the reply names the label as alias_added and the further wordings as aliases_added. The decision is logged on the field. A rule of the item's form waiting on the wording the item named takes its premise on that field, and the reply lists, as rules_settled, the rules left with none waiting.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            ITEM_ID,
            param("field", "string", false, "The id or name of the field the item means."),
            param("new_field", "object", false, "A field to create for the item: {name, definition, value_type, aliases?, values?}."),
            param("aliases", "array of string", false, "Further wordings of the field, such as a short form or initials, to add as its aliases."),
        ],
    },
    HandlerDef {
        name: "forms.split",
        description: "Record, in one transaction, that an item's wording names a different field than the live field of that name. The live field is renamed existing_name and keeps its items; a new field new_name is created for the item; the shared wording becomes a general field containing both, so resolving it returns both, flagged ambiguous. Item labels never change, and the renamed field keeps its former name. The decision is logged. A rule of the item's form waiting on the wording the item named takes its premise on new_name, as with forms.same.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("field", "string", true, "The live field the item's wording names: its id or name."),
            ITEM_ID,
            param("existing_name", "string", true, "The new canonical name of the live field."),
            param("new_name", "string", true, "The canonical name of the field created for the item."),
            param("new_definition", "string", true, "One-sentence definition of the field created for the item."),
            param("existing_definition", "string", false, "A sharper definition for the live field; its current one is kept when absent."),
            param("general_definition", "string", false, "Definition of the general field. Default: Any of: <existing_name>; <new_name>."),
        ],
    },
    HandlerDef {
        name: "forms.fields",
        description: "Find every field named by this exact wording, ignoring case, punctuation and spacing. Returns each field once with its full id, name and matching spellings. A form limits the answer to fields bound by its items; without_form finds fields bound by no readable form. An unscoped answer over 1,000 fields or 1,048,576 encoded bytes lists form scopes instead, with at most 1,000 form rows and a final without_form row; scopes_truncated counts omitted form rows. A scoped answer over the byte budget is refused. Table presentation escapes and may shorten cells; use format=json for exact spellings.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("text", "string", true, "The nonblank field name or alias to find."),
            param("form", "string", false, "Only fields bound on this form: its full id, form_id or form_id@revision."),
            param("without_form", "boolean", false, "Only fields bound on no readable form; cannot be combined with form when true."),
        ],
    },
    HandlerDef {
        name: "forms.resolve",
        description: "Resolve text to fields, choice values and forms through canonical names, aliases and the printed labels of the items that mean them, rung by rung. exact: the wording folded for case, spacing and punctuation, a label also with its leading line marker (\"5\", \"1b\", \"(c)\") dropped. normalised: the same with possessives folded into their word. initials: one word spelling the first letters of a name or alias. words: every meaningful word of the text is a word of a name, alias or label, in any order, with words such as of and the dropped and plain endings stemmed (signed and signature match). semantic, only when min_rung names it: fields by the similarity of their wordings under the configured embedding model, a wording counting only at min_similarity or above; it embeds every wording of every field no lexical rung found on each call, and the reply's semantic part names the floor and how many texts it embedded. Each hit says how it matched (matched_by: name, alias, label, form_id, title, normalised, initials, words or semantic), the wording that matched, and the forms that print it; a value matched through an option's label cites that option. Hits of every type come back in one list ordered by rank, a stronger rung always first, then by coverage or similarity, then name; total counts the hits before limit. A wording that names several fields at its best rung returns each of them, flagged ambiguous; a general field returns its narrower fields. A text nothing matches comes back with near, the nearest fields by shared words, or a note that no field shares a word with it. With form, a printed label counts only when that form prints it: names and aliases count as without it, each hit's forms list only that form, a form hit can only be that form, and the reply's form names it. The same graph always gives the same answer.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("text", "string", true, "The wording to resolve."),
            param("form", "string", false, "Resolve in the context of one form: its id, its form_id, or form_id@revision. A form that is not loaded is refused."),
            param("types", "array of string", false, "Only these hit types: field, field_value, form."),
            param("limit", "integer", false, "Most hits returned: 1 to 100, default 10."),
            param("min_rung", "string", false, "The weakest rung tried: exact, normalised, initials, words (the default) or semantic."),
            param("min_similarity", "number", false, "The least similarity a semantic match needs: above 0 and at most 1, default 0.5. What a similarity means depends on the embedding model, so set it for yours."),
        ],
    },
    HandlerDef {
        name: "forms.neighbourhood",
        description: "Show what surrounds a form, a field or any forms node: the typed nodes and edges within depth, each with its source. A form also gets its sections and items in printed order, where a section under two parents shows its contents at its first appearance and is named again with repeat: true and no contents at each later one, its rules and its related forms by relation; a field gets every item that asks for it, whom each line on a form with subjects asks it of, the general wordings that may mean it (general), the field it narrows (broader), the fields it contains (narrower) and its values. A form also lists the subjects it declares; a subject gets the fields its lines ask for; a term gets every subject that names it, with its form and the fields asked of it. A field also lists under stated_by every line that states it, each with its document type, whether that type is a system, its form and revision, and the subject and role it states it of. A document type, named document_type:<id>, gets whether it is a system, the forms it contains, and under requires one row per requiring line of the revision of each of its forms loaded last, each with its form, revision, line (the line's id), item, the document type it requires, its necessity, about (its subject) when it has one and, on a one_of line, its group. Give nodes, a list of 1 to 1,000 names, instead of node to read them all against one load of the forms graph: the reply is {depth, replies}, one entry per name in the order given, each {node, reply} with the reply node would give, or {node, refused} with the message node would be refused with when no node has that name. Any other refusal refuses the whole call.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("node", "string", false, "A node id, a form (form_id or form_id@revision; a form_id loaded at several revisions is refused, naming them), a field name, or a term as kind:<name>, role:<name> or relation:<name>, or a document type as document_type:<id>. Give node or nodes, not both."),
            param("nodes", "array of string", false, "1 to 1,000 names, each in any form node takes, answered in order against one load of the forms graph."),
            param("depth", "integer", false, "Edges to follow outward: 1 to 3, default 1."),
        ],
    },
    HandlerDef {
        name: "forms.terms",
        description: "List the namespace's term lists, as forms.load takes them: kinds, roles, relations, purposes, counting_qualifiers and channels. Each term comes with its definition, its aliases, and whether it is a relation by which one subject carries another (carries). Each role also gives issuer_classes, the union of its declarations in current readable form revisions. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "forms.subjects",
        description: "List the subjects one form revision declares, each with its kind, role, qualifier, row count and relations under their canonical term names. Without a revision, the current revision: the one with the greatest stored creation time, ties broken by the greater revision string in byte order, a missing revision string ranking below a present one. The reply names the revision it read and every revision of the form in that order. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("form", "string", true, "A form_id, or form_id@revision."),
            param("revision", "string", false, "The revision to read; default the current one: greatest stored creation time, with ties broken by the greater revision string in byte order."),
        ],
    },
    HandlerDef {
        name: "forms.check",
        description: "Check a set of forms, and optional answers, against the forms' own rules. Findings: two competing forms both present; a form that must be attached is absent; a printed rule whose premise holds and whose section, item or form is not filled; an answer outside its field's values; two exclusive values given together. Each finding cites its form and, for a rule, the page that prints it. An answer given as a list entry names the subject it is for (and the form, when two checked forms declare that subject), the row of a repeating line and the state of the line, and fills only the lines of that subject, row and state; an answer of the object form fills the lines about no subject, and comes back unplaced where the checked forms ask its field only of subjects. A line with a necessity that no answer fills is a missing finding, row by row for a required line, once for a repeating line that needs at least one row, once for a group of which one line is needed; a group sharing one already-required answer slot adds no duplicate finding. A line is one item on one form revision, identified by its UUID and printed label. When a line is asked, the strongest necessity on a holding rule directly enabling it applies; if none gives one, the line's own necessity applies. The order is required, at_least_one_row, one_of, not_stated, optional. A line a rule enables is not asked, and not missing, while the rule's premise does not hold (counted in lines_not_asked). An answer whose lines are all not asked comes back in answers_not_asked and holds no premise. Scoped premises read only accepted answers of their own subject and form revision, across accepted rows and states; they do not create asking lines. Grouped alternatives hold when any conjunction holds, but any unresolved leaf keeps the whole rule unchecked. Grouped rule explanations give when; pending_groups identifies each unresolved wording, one-based group and optional subject. A required line bound to no field yet is a line_without_field finding. A missing finding reports its effective obligation in necessity: required, at_least_one_row or one_of. It names who writes the line (filled_by) and who already holds it (known_to). Two lines a constraint holds to match or to differ, whose answers break it, are a constraint_unmet finding naming both lines; a constraint that cannot be compared, such as a key comparison with an answer that gives no key, comes back in constraints_unchecked. A line whose value selects a subject takes only the subjects it lists. Answers that name no single field are listed apart, answers that fit no subject or no line of it come back in unplaced_answers with the reason, and rules still waiting on a field to be decided in rules_unchecked. consistent is true only when there are no findings and none of those lists has an entry. requiring lists each line of the checked forms that requires a document attached, with its form, revision, line (the line's id), item, document_type, necessity, about (its subject) when it has one and group, and asked: whether the answers ask for it, by the same rules that ask the lines above. It is a listing, it gives no finding, consistent does not read it, and lines_not_asked does not count it. learned_rules lists the checked forms' learned rules with their id, form, text, origin, evidence and checked:false. Their predicates are not evaluated, they gate no line, and they do not add missing or rule_unmet findings or change consistent, including when their vocabulary is unresolved. A line that computes its field is never asked and gives no missing finding: an answer for it comes back unplaced with the reason; computed_lines lists each computing line in force with its computed_from, evaluated:false and missing_sources, the sources not available in this call (an asked source with no accepted answer, or a computed source out of force or with a missing source of its own); a rule with a premise on a computed line (a premise that names no subject waits on the computed line of any subject) is listed in rules_unchecked with reason computed_premise and computed, and a constraint naming one in constraints_unchecked. A computing line whose stored computed_from cannot be read refuses the check, naming it. channel names the channel the forms are submitted through; a channel leaf holds when it names that channel, and the reply gives the channel's canonical name. With no channel, a rule with a channel leaf is not evaluated: it fires nothing and is listed in rules_unchecked with reason channel_not_given and channels, the channels its premise names, and such an entry with nothing else pending leaves consistent as it is. A rule that also waits on a wording keeps reason channel_not_given, keeps its wordings in pending and makes consistent false. A rule with a premise on a computed line gives reason computed_premise on every call, channel given or not, with channels beside it when the call names none.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("forms", "array of string", true, "The forms in the set: ids, form_ids or form_id@revision."),
            param("answers", "object or array of object", false, "Field name or id to its answer (text, a number, a boolean for a boolean field, or a list of values), or a list of {subject?, form?, field, row?, state?, value, key?}; key is what a field that compares by key compares the answer by."),
            param("channel", "string", false, "The channel the forms are submitted through: a channel of the term lists, by its name or an alias. Null or absent names none."),
        ],
    },
    HandlerDef {
        name: "forms.lint",
        description: "List what breaks the forms invariants: items with no field, items that mean more than one field or value or a value without being a choice, fields with no definition, fields no item points at directly and no printed rule uses (marked when their values are printed as options), wordings shared by several fields, values no option or printed rule points at, rules with no premise or no conclusion (a rule whose premises are channel leaves alone has a premise), missing required properties, nodes with no source, and form revisions whose computed lines are malformed, name an undeclared subject or a source no line carries, collide with another line or close a cycle, or keep a computed_from on a line that does not compute its field (computed_lines). A computing line needs no filled_by. A learned rule needs its owning form and bounded evidence, and has no printed source page; lint checks that shape without validating the referenced evidence.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "forms.export",
        description: "Export the namespace's forms graph as one document: nodes by content key, edges between keys, and the log of decisions about what wordings mean. forms.replay of the document into an empty namespace rebuilds the same graph. Premises that compare a true or false answer select khive.forms/7. Otherwise channel terms or channel premises select khive.forms/6. Otherwise computing lines select khive.forms/5, each source field written as its content key. Otherwise role issuer class declarations, including an empty list, select khive.forms/4. Otherwise boolean or list fields select khive.forms/3; rule necessity, explicit not_stated necessity, scoped/grouped premises or learned rules select khive.forms/2; legacy-only data retains khive.forms/1. Refused, naming the nodes, when a node cannot be written under its own key: two nodes sharing a key, or a node lacking the properties its key is made of.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[],
    },
    HandlerDef {
        name: "forms.replay",
        description: "Rebuild a forms.export document in this namespace, its decision log included. Reads khive.forms/1 through khive.forms/7; rule necessity, explicit not_stated, scoped/grouped premises and learned rules are refused in version 1, boolean and list fields are refused in versions 1 and 2, role issuer class declarations are refused in versions 1 through 3, and computing lines and computed_from are refused in versions 1 through 4, and channel terms and channel premises are refused in versions 1 through 5, and premises that compare a true or false answer are refused in versions 1 through 6; a channel premise must name a channel term of the document by that term's own name, and a premise that compares a true or false answer must target a boolean field. Necessity/relation/group, premise shape/bounds/subject-ownership/edge-agreement, learned origin/evidence/ownership and the computed-line checks of forms.load on every revision complete before writing; pending wording remains pending. Refused, with nothing written, when any node of the document is already present. A document that fits in one forms write is written in one transaction. A larger one is written in units, in order (its nodes with their key claims, then its edges, then its log entries with their links), each unit one transaction, with a marker of the replay in the namespace from the first unit until the last: while it is there every other forms verb on the namespace refuses with forms_replay_in_progress, naming the document's digest and how many units are written, and a forms.replay of another document refuses the same way. A forms.replay of the same document, its members in any order, resumes the replay where it stopped, and refuses with forms_replay_diverged, writing nothing, if the namespace no longer holds exactly the rows of the units written. A run that loses a unit to a concurrent write ends with forms_write_contended, and the next run resumes. The reply of a replay in units names how many units it wrote. A document with one row larger than a unit is refused with forms_replay_row_too_large before anything is written. With abandon, the same document removes its replay instead, deleting the rows of the written units, last written first, one unit per write, and the marker with the last.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("document", "object", true, "A document forms.export returned."),
            param("abandon", "boolean", false, "Remove the replay in progress of this document: delete the rows of its written units, last written first, one unit per write, and its marker with the last. The marker reads abandoning from the first write, and a replay of the document without abandon refuses until the abandon finishes; a stopped abandon is finished by the same call. Refused with forms_replay_not_in_progress when the namespace holds no replay, and with forms_replay_in_progress when it holds a replay of another document. false is a plain replay."),
        ],
    },
];

/// Forms read into a typed graph: issuers, forms, sections, items, the fields
/// and values items mean, and printed rules.
pub struct FormsPack {
    runtime: KhiveRuntime,
}

impl Pack for FormsPack {
    const NAME: &'static str = "forms";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &FORMS_HANDLERS;
    const EDGE_RULES: &'static [EdgeEndpointRule] = &FORMS_EDGE_RULES;
    const ENTITY_TYPES: &'static [EntityTypeDef] = &FORMS_ENTITY_TYPES;
    const REQUIRES: &'static [&'static str] = &["kg"];
}

impl FormsPack {
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self { runtime }
    }
}

struct FormsPackFactory;

impl khive_runtime::PackFactory for FormsPackFactory {
    khive_runtime::pack_factory_metadata!(FormsPack);

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn PackRuntime> {
        Box::new(FormsPack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&FormsPackFactory) }

#[async_trait]
impl PackRuntime for FormsPack {
    khive_runtime::pack_runtime_metadata!();

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let handler = FORMS_HANDLERS
            .iter()
            .find(|handler| handler.name == verb)
            .ok_or_else(|| {
                RuntimeError::InvalidInput(format!("forms pack does not handle verb {verb:?}"))
            })?;
        if let Value::Object(map) = &params {
            if let Some(name) = map
                .keys()
                .find(|name| !handler.params.iter().any(|p| p.name == name.as_str()))
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "{verb} takes no parameter {name:?}; it takes {}",
                    handler
                        .params
                        .iter()
                        .map(|p| p.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        let ctx = Ctx {
            runtime: &self.runtime,
            registry,
            token,
        };
        // While a replay of several units is in progress the namespace is half written, so
        // every verb but the one that finishes it refuses (ADR-223 Amendment 3).
        if verb != "forms.replay" {
            handlers::refuse_while_replaying(&ctx).await?;
        }
        match verb {
            "forms.load" => handlers::load(&ctx, params).await,
            "forms.add_item" => handlers::add_item(&ctx, params).await,
            "forms.same" => handlers::same(&ctx, params).await,
            "forms.split" => handlers::split(&ctx, params).await,
            "forms.fields" => handlers::fields(&ctx, params).await,
            "forms.resolve" => handlers::resolve(&ctx, params).await,
            "forms.neighbourhood" => handlers::neighbourhood(&ctx, params).await,
            "forms.terms" => handlers::terms(&ctx, params).await,
            "forms.subjects" => handlers::subjects(&ctx, params).await,
            "forms.check" => handlers::check(&ctx, params).await,
            "forms.lint" => handlers::lint(&ctx, params).await,
            "forms.export" => handlers::export(&ctx, params).await,
            "forms.replay" => handlers::replay(&ctx, params).await,
            _ => Err(RuntimeError::InvalidInput(format!(
                "forms pack does not handle verb {verb:?}"
            ))),
        }
    }
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
