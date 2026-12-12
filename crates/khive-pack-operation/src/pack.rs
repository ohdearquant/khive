use std::any::Any;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use serde_json::{json, Map, Value};

use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRuntime, RequestIdentity, RuntimeError, VerbRegistry,
};
use khive_storage::{
    AtomicUnitOp, SqlRow, SqlStatement, SqlValue, SqlWriter, StorageError, StorageResult,
};
use khive_types::{
    HandlerDef, IdResolutionMode, Pack, PackSchemaPlan, ParamDef, VerbCategory, Visibility,
};

use crate::definition::{
    compile_document, declared_subjects, digest, fold, named_fields, step_type_refs,
    write_canonical_field_names, ApproverList, Available, Compiled, Document, FactField, GoalList,
    OperationType, Refusal, SourceOrder, StepType, Stored, WordList, WordMeans,
};
use crate::frontier::{
    check_operation, document_types_sought, evaluate, form_answers, forms_named, missing_sought,
    place_act, read_check_reply, reads_form, subjects_revision, ActPlacement, Applied, FormCheck,
    Found, GroupBy, Identity, IdentityKey, Payload, Placed, Placement, Places, Requiring,
    RequiringLine,
};
use crate::resolve::{resolve, Decision, Subject, Terms};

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

const OPERATION: ParamDef = param(
    "operation",
    "string",
    true,
    "The operation id that operation.open returned.",
);
const OBSERVED_AT: ParamDef = param(
    "observed_at",
    "string",
    false,
    "RFC 3339 time the thing happened; default the time it is recorded.",
);
const AS_OF: ParamDef = param("as_of", "string", false, "RFC 3339 time; default now.");
const BASIS: ParamDef = param(
    "basis",
    "string",
    false,
    "observed (default): records whose observed time is at or before as_of, in observed order; recorded: records stored at or before as_of, in stored order.",
);

const VOIDED: ParamDef = param(
    "voided",
    "string",
    false,
    "keep (default): the act and document records an observation sent back stay in the trace; drop: they are left out before the order is read. A trace key taken under one mode selects nothing under the other.",
);

pub(crate) static OPERATION_HANDLERS: [HandlerDef; 20] = [
    HandlerDef {
        name: "operation.define",
        description: "Publish operation types in the caller's namespace: slots, steps (who acts, after which steps, how many of a repeating slot), type-level requirements, and rules that activate, skip, hold or require a step on facts and on other steps. Step types may also be published on their own and pinned by a step of a type. Each step given inside a type is published as its own step type, and every step type a type uses is pinned by digest. Exactly one step of a type must set outcome to true. It defaults to false. Its completion is the type's outcome. act names the act type, such as sign. On an inline step it defaults to the step name, and on a standalone step type to its name (or id when name is omitted). The steps array lists declarations. Explicit after and value-flow dependencies determine their order. A rule's status is proposed, active (default) or retired. Only active rules are evaluated. owner is an opaque reference to the person responsible, required for hold and optional for other actions. A hold rule has {step, action: hold, owner, when, unless?}; its frontier item names the owner in held_by, and an observation that meets unless lifts the hold. A held act is still recorded when written and conformance measurement lists it as done_while_held: a hold is not a refusal. An observation term in when or unless may give by, a declared slot: it holds only for an observation whose by identity, asserted by the caller recording it and not derived from the recording actor, has the same reference as an identity bound to that slot when the frontier is read. A later binding can therefore satisfy the term. An unbound slot or an observation with no by cannot meet it. Without by the term does not restrict the producing identity. An undeclared by slot is refused as unknown_slot. A require rule has {step, action: require, requirement, when?, unless?}; requirement names a type-level requirement, and omitting when makes it apply whenever unless does not hold. Each entry of the type's requirements gives name, level hard|soft|advisory, resolved_by slot, optional repeating per slot, holds as one conjunction, and optional max_age mapping fact fields to durations such as P30D. A requirement only reports unmet, unknown or stale findings; a firing require rule naming it holds a step back when it has such findings. For a conditional input, given loaded fields expedited and approval, an office slot and an issue step, use requirements: [{name: \"approval present\", level: hard, resolved_by: office, holds: [{fact: {field: approval, equals: true}}]}] and rules: [{step: issue, action: require, requirement: \"approval present\", when: [[{fact: {field: expedited, equals: true}}]]}]. With office bound, when expedited is true and approval is absent, the frontier shows act_blocked with required_by, not input_missing. A step that requires a value another step produces comes after it. Step requirements and products take fields. A step input, product or supply names a field by its canonical name in any case or spacing, and the canonical name is what is stored; a supply from a step type pinned from the namespace names the product as that type stores it, and in another case or spacing it is refused as unknown_supply unless the document names the field in a requirement or product too. A field a type names that the namespace's forms pack does not hold is refused as unknown_field. A field is declared in one of two ways: forms.load a document that lists it under fields and has an item stating it (document_type {id, name, system: true} for a record a system keeps) or asking for it (a document type with an origin for a line a person fills in), or forms.add_item an item proposing it on a form already loaded, then forms.same with new_field when the reply is no_match. For example, forms.load {document: {form_id: \"permit-register\", revision: \"1\", title: \"Permit register\", source: {url, sha256}, document_type: {id: \"permit-register\", name: \"Permit register\", system: true}, fields: [{name: \"permits issued\", definition: \"How many permits the office has issued\", value_type: \"amount\"}], items: [{label: \"Permits issued\", page: 1, order: 1, item_kind: \"text\", relation: \"states\", field: \"permits issued\"}]}} declares the field, and then operation.define {document: {operation_types: [{id: \"permit-count\", version: 1, slots: [{name: \"office\"}], steps: [{name: \"count\", by: \"office\", produces: [{field: \"permits issued\", class: \"read\"}], outcome: true}]}]}} publishes, where before the load it is refused as unknown_field. A slot is given by a kind and a role with an optional qualifier, by a relation to another slot of the type, or by neither; a kind, role or relation a slot names must be a term of the namespace (forms.terms) by name or alias. Publishing the same type again is a no-op; a different type under a published version is refused. A document may also publish the namespace's source order: the document types a value is read from, in the deployment's order, each a form loaded in the namespace and named once. It may also publish the namespace's goal list, the terms operation.open takes as goals, and its word list, the status words of operations opened with no type, each word with what it means (reached, abandoned, sent_back or none); each list is one per namespace and versioned like a source order, a term or word named twice in one list, case and spacing aside, is refused as duplicate_goal or duplicate_word, and a different list under a published version as version_conflict. It may also publish the namespace's approver list, the roles each actor holds there for operation.approve, versioned the same way; a list that names one actor twice is refused as invalid_document. After the publish commits, the working type graph of every id the document names, those already published included, is derived again from the published versions and written as kg nodes and edges linked to the forms pack's fields; `graph` in the reply names each id's outcome, written, unchanged or failed with the reason, and the publish stands whatever it is. A name another node holds in a vocabulary is refused as key_conflict, and a published version defined again with other names is refused as version_conflict. A type may declare the facts it takes (facts): each a loaded field, about the operation or a slot, with the JSON type of its value; such a type is refused when a rule, requirement or step reads or writes a fact it does not declare (unknown_fact_field), and a field declared twice about one subject is refused as duplicate_fact. A field name matches exactly as declared. A facts entry may give after, the steps of the type the fact is recorded after, which operation.check reads; a step the type does not declare is refused as unknown_step, and an empty list or a step named twice as invalid_document. A step or step type may give document_type, the forms-pack document type it acts on. That type must already be loaded in the publishing namespace, because document types load before the operation types that name them; otherwise the publish is refused as unknown_document_type and nothing is written. One that gives document_type may also give documents_required: true, and then a unit of it with no act is held back while a requiring line of that type gives document_missing; documents_required without document_type is refused as invalid_document. Other documents a step needs before it acts are declared as requires items on a form of the step's document_type rather than in step requires or produces, which take fields only; a form may declare several required document types, and documents_required: true holds the step back until each is met. To order a document produced earlier, declare an earlier step with that document_type and order the consuming step after it with after. A pinned step gives neither (pinned_step_shape). A goal list or word list holds at most 1024 entries and 262144 bytes of JSON, measured in both its submitted and compiled forms; over-limit lists are refused before publication. A step type may give via, the non-repeating slot whose system carries its act; a pinned step gives no via of its own (pinned_step_shape). An undeclared via slot is refused as unknown_slot and a repeating carrier as via_repeats. Frontier step items report that carrier, including its identity when bound. A slot may give issuer_classes, the issuer classes whose documents the identity bound to it issues. An empty list is refused as invalid_document, and a class given by two slots, or twice by one, as duplicate_issuer_class. A step type or inline step may give gap_codes, each {code, field, slot?, party}, whose field and optional slot select one of its requires entries, and an operation type may give gap_codes, each {code, requirement, state, party}, with state unknown, unmet or stale, to code its requirements' gaps. A selector that names no requires entry is refused as unknown_input, an undeclared requirement as unknown_requirement, and another state as unsupported_gap_state. The party names a slot of the type, and one the type does not declare is refused as unknown_slot. A code may cover several selectors when every occurrence names the same party; two codes on one selector, or one code with two parties, are refused as duplicate_gap_code. A pinned step inherits its step type's codes and gives none of its own (pinned_step_shape). operation.frontier marks each gap it reports with the matching code (gap and uncoded in its description). effective_from gives each operation type version the call publishes the time from which it may be in force (operation.open); with none it is the time of the call, and a version published before the store kept it is effective from its publication. It is set once, by the call that publishes the version: defining a published version again with another effective_from is refused as version_conflict, and to start the same content at another time a later version is published, which keeps every approval when only its version differs. It is kept outside every digest, so the approvers do not approve it. A version defined after an approved version of the type is in force nowhere until its parts are approved, an approval counting for a part only when its role is allowed by the version and, for a part the newest approved earlier version has, by that version, and an approval held for an earlier version counting only when the version it follows, or the newest approved earlier version, read that approval for a part with the same digest, so bytes an older version held and a later one changed are approved again; until then open takes it only by name with unapproved, and it gives no roles to the next proposal.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[param(
            "document",
            "object",
            true,
            "{step_types?: [{id, version, by, via?, name?, act?, quantifier?, requires?, gap_codes?, produces?, document_type?, documents_required?, known_as?}], operation_types?: [{id, version, known_as?, slots: [{name, repeats?, required?, kind?, role?, qualifier?, defined_by?: {relation, slot}, issuer_classes?: [class, ...], known_as?}], steps: [{name, by, via?, act?, after?, quantifier? all_of|at_least_one, activated_by?, unless?, outcome?, requires?, gap_codes?, produces?, supplies?, document_type?, documents_required?, known_as?} or {name, step_type: {id, version}, after?, activated_by?, unless?, outcome?, supplies?}], rules?: [{step, action activate|skip|hold|require, requirement?, when?, unless?, status? proposed|active|retired, owner?, citation?}], status_words?: [word, ...], checks?: [{name, results: [word, ...]}], variants?: [{name, when, steps: [step, ...]}], requirements?: [{name, level hard|soft|advisory, resolved_by, per?, holds, max_age?: {field: duration}}], facts?: [{field, slot?, json_type string|number|boolean|object|array, after?: [step, ...]}], conditions?: [{name, holds, note?}], reopens?: {word: [step, ...]}, gap_codes?: [{code, requirement, state unknown|unmet|stale, party}]}], source_order?: {version, places: [document_type_or_system, ...]}, goal_list?: {version, goals: [{term, known_as?}]}, word_list?: {version, words: [{word, means reached|abandoned|sent_back|none}]}, approver_list?: {version, approvers: [{actor, roles: [role, ...]}]}}, with at least one of the six. Exactly one step of each type must set outcome: true; its completion is the type's outcome. A type's status_words declare the words its observations may carry. Each check declares a name and its possible results, all listed in status_words; a check result is a recorded observation. Each variant declares a name, when as one conjunction of terms, and the steps of the type it includes; steps no variant names are common to all variants. For operations opened without a type, word_list gives the status words and what each means: reached, abandoned, sent_back or none. A step input in requires is {field, slot?, value_type}; a product is {field, slot?, class read|computed|stated}; a supply {from, field, as} takes the value step from produces as field and gives it to this step's requirement as. A step's gap_codes entry is {code, field, slot?, party}, its field and slot those of one of its requires entries; a type's is {code, requirement, state, party}. A condition list is alternatives of terms, each {fact: {field, slot?, present|equals|one_of}}, {step: {name, done}}, {observation: {word, slot?, by?}}, {check: {name, slot?, result|one_of}}, {slot: {name, bound}} or {condition: {name}}. A type's conditions declare those names, each {name, holds, note?} with holds one conjunction of terms; a name declared twice is refused as duplicate_condition. reopens maps a word of the type's status_words to the steps an observation of that word makes owed again; a word outside status_words is refused as unknown_status_word and a step the type does not declare as unknown_step. A source order is one per namespace, versioned like a type. known_as is [{vocabulary, name}], the names the node is known by in other vocabularies; a pinned step takes none. A member that does not fit is refused as invalid_document naming its path, such as operation_types[0].steps: invalid type: map, expected a sequence. Example: {\"operation_types\": [{\"id\": \"permit\", \"version\": 1, \"slots\": [{\"name\": \"applicant\"}, {\"name\": \"clerk\"}], \"steps\": [{\"name\": \"apply\", \"by\": \"applicant\"}, {\"name\": \"approve\", \"by\": \"clerk\", \"after\": [\"apply\"], \"outcome\": true}]}]}",
        ), param("effective_from", "string", false, "RFC 3339 time from which each operation type version the call publishes may be in force; default the time of the call.")],
    },
    HandlerDef {
        name: "operation.open",
        description: "Open an operation in the caller's namespace: of a published type, pinned to one type version, with any slot bindings known now, or with no type. An operation opened with no type takes no bindings here (kind_not_available): operation.record binds them, each naming its role. operation.frontier reads its recorded and named forms; operation.check reports facts on fields Forms has not loaded, without assessing type checks. operation.bind still requires a published type. operation.trace and operation.traces can read its records. goals names terms of the goal list of the namespace the operation is written in (operation.define, goal_list), each recorded on the operation as a goal; a term not in that list, or any goal where that namespace publishes no goal list, is refused as unknown_goal and nothing is written. observed_at states when the operation was opened and applies to every binding and goal given with it. The reply gives opened_at, that time or else the time of the call, and recorded_at, the time the store wrote the operation. The type must be published in another namespace, one the call reads, and no operation, typed or not, is opened in a namespace that publishes any operation definition; either is refused as instance_in_type_namespace and nothing is written. The call reads the namespaces the caller reads with no namespace named (reads_default_set), and a call that names a namespace reads that one beside them and writes only there. Example: operation.define with namespace filing-types publishes joint-filing; operation.open with type joint-filing and namespace office-2, from an actor whose visible namespaces include filing-types, opens it in office-2, and with no namespace named in that actor's default namespace. A type published under the id in more than one namespace the call reads is refused as ambiguous_type, naming them; name one as type_namespace. A type_namespace the call does not read is refused as type_namespace_not_visible, and a type found in none of the namespaces the call reads as type_not_found, naming the namespaces searched. With no version, open takes the version in force at as_of, the time of the call unless as_of is given; observed_at never picks the version, so an operation back-dated to its own day names as_of to open the version in force then. A version is in force at a time when its effective_from is at or before it and it is approved (operation.contract, read against the approvals of the namespace the call writes), or when it names no approvers and no earlier version of the type names approvers. Of those it takes the greatest version: effective_from decides only when a version starts, never which of two versions in force is taken; with none, the call is refused as no_version_in_force, naming the newest published version and whether it is approved, and nothing is written. This changes open for a type whose versions name approvers: with no version it took the latest published version and now takes the greatest version in force. Naming a version that is approved opens it whatever its effective_from; naming one that names no approvers where no earlier version does opens it too; naming any other version is refused as version_unapproved unless unapproved is true. The reply and the operation's header (operation.get, operation.list) give opened_unapproved, true when no approval stood behind the version opened, null for an operation opened with no type; with no version named the reply and the header also give as_of, the time the version in force was read at. Every later read of the operation uses the version it was opened under.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("type", "string", false, "Operation type id; with none the operation is opened with no type."),
            param("version", "integer", false, "Type version; default the version in force at as_of. Given only with type."),
            param("as_of", "string", false, "RFC 3339 time at which the version in force is read; default the time of the call, whatever observed_at says. Given only with type and no version."),
            param("unapproved", "boolean", false, "With version: true opens a version no approval stands behind, which is otherwise refused as version_unapproved. Default false."),
            param("type_namespace", "string", false, "Namespace holding the type, when more than one namespace the call reads publishes the id. It must be one the call reads (type_namespace_not_visible otherwise); naming it narrows the search and does not widen what the call reads. Given only with type."),
            param("bindings", "object", false, "Slot name to an identity {kind, key, label?, entity_id?}, or to a list of them for a repeating slot. Not taken yet on an operation opened with no type (kind_not_available)."),
            param("parent", "string", false, "An operation in the caller's namespace this one is part of."),
            param("observed_at", "string", false, "RFC 3339 time the operation was opened, as the caller states it; it applies to the operation and to every binding and goal given with it. Default the time it is recorded."),
            param("goals", "array of string", false, "Terms of the goal list of the namespace the operation is written in, each recorded as a goal of the operation; a term not in that list, or any goal where the namespace publishes no goal list, is refused as unknown_goal. One open names at most 64 goals; more are refused as too_many_goals."),
        ],
    },
    HandlerDef {
        name: "operation.bind",
        description: "Record that an identity fills a slot of an operation. A slot of one identity takes one; binding the same identity again is a replay. The reply names recorded_by, the actor whose call first wrote the binding, or null for a binding written before the pack kept it. An operation opened with no type is refused: operation.record binds there, naming the role.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            OPERATION,
            param("slot", "string", true, "Slot name the type declares."),
            param("identity", "object", true, "{kind, key, label?, entity_id?}; two identities are the same when kind and key are."),
            param("key", "string", false, "Caller key for a retry; default derived from the binding."),
            OBSERVED_AT,
        ],
    },
    HandlerDef {
        name: "operation.record",
        description: "Append bindings, facts, acts, observations and documents to an operation in the caller's namespace. A call that names a namespace writes only there and reads the namespaces the caller reads with no namespace named beside it (reads_default_set); the operation must be in the namespace written (operation_not_in_write_namespace). Each item carries a caller key: the same key with the same item is recorded once, the same key with a different item is refused. Records are never changed or removed. One call takes at most 1000 items, a fact's value at most 8192 bytes as JSON, and an observation's about at most 64 record keys of at most 512 bytes each (about_too_large); a call over any limit is refused and records nothing. On a type that declares its facts, a fact about an undeclared field or subject is refused as unknown_fact_field and a value of another JSON type as fact_json_type_mismatch, and nothing of the call is written; a fact about an identity is matched to the slots it is bound to, earlier bindings of the same call included. A document names a document type loaded in the forms pack of the namespace the operation's type is published in; any other is refused as unknown_document_type and nothing of the call is written. The caller recording an observation may assert its producing identity in by as {kind, key}; it is compared with the slot binding and is not derived from the recording actor. It is independent of identity, the identity the observation is about, and producer, free text. Each entry of recorded names recorded_by: the caller for a new record, and for a replayed key the actor whose call first wrote it, or null for a record written before the pack kept it. No item gives it. A goal is read against the goal list of the namespace written (unknown_goal). On an operation opened with no type, read in the namespace written: a binding names the role of its identity, and role and identity kind must be terms its forms pack has loaded (unknown_role, unknown_kind); a slot holds any number of identities; an observation's word comes from its word list (unknown_word), and a word that means sent_back may name in about the act or document records of the operation it sends back (unknown_record); a fact is taken on any field; a document type is read in its forms pack. An act there gives act_type and one of by, a slot bound on the operation (act_slot_unbound), and role, a loaded role, and may name the document it was done on by document, the key of a document record of the operation (unknown_record), or by document_type, a loaded type; it is placed on no step, and step there is invalid input, as are variants and checks. A binding on a typed operation takes no role or qualifier, and an observation there no about. On a typed operation an act gives step, or act_type with one of by and role: it is placed on every step of the type, and of its resolved variant or of no variant while that is undecided, whose step type's act is act_type and whose by is that slot or a slot carrying that role, leaving out any step an active activate rule conditions; when every such step has one it is refused as act_ambiguous, when none fits as act_unplaced, and each placed step must take the act as an act naming it would be taken. The act's entry in recorded names the steps it was placed on; a replay names those of the first write and places nothing again. Placement reads the records the operation holds before the write; when a record is written to the operation between that read and the write, the call is refused as act_placement_stale and writes nothing, and the same call made again places on what the operation then holds. On a type that declares variants, a call carrying an act given by act type carries no other new record but goals, since a record of the same call could select the variant the act is placed by (act_placement_mixed): record those first. An act naming its step can share a call with facts; only an act given by act type is refused as act_placement_mixed. Items that carry change carry the same one in one call, and it is kept on each record. A typing item, alone in its call, binds an operation opened with no type to a published version approved in the namespace written: from it on the operation takes a typed operation's items and is read against that version, the records before it placed on the version at each read and never rewritten, an earlier act that fits no step left as history that conform lists. A version not approved there is refused as type_not_approved, a typing item beside any other item as typing_not_alone, and a second typing record, or one on an operation opened with a type, as operation_typed.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            OPERATION,
            param(
                "items",
                "array",
                true,
                "Items, each {kind, key, observed_at?} with: binding {slot, identity, role?, qualifier?}, role required and qualifier optional on an operation opened with no type and both refused on a typed one; fact {field, value, identity?}; act {step, identity?} or {act_type, by | role, identity?, document?, document_type?}, the second placed on the fitting steps of a typed operation and naming its document only on an operation opened with no type, where identity is required when a step's slot repeats, and a named identity must be bound to that slot whenever the slot holds one; observation {word, producer, identity?, by?: {kind, key}, check?, text?, about?}, which needs observed_at, names one of the type's status words and, with check, one of that check's results, or on an operation opened with no type a word of the word list, with about (at most 64 record keys, each at most 512 bytes) only for a word that means sent_back; document {document_type, reference, digest, issued_by?, issued_on?, form?, revision?}, the document of that type the operation holds, its digest written <algorithm>:<hex> with the algorithm sha256, sha384, sha512 or blake3 and the hex its full output, both in lowercase (another shape is refused digest_shape), with the identity that issued it, the day it was issued, and the form of its type it was made on with that form's revision, a revision given only with its form and both refused when the type holds no such form (form_not_in_type); goal {goal}, a term of the goal list; typing {type, version, type_namespace?}, the published version an operation opened with no type is read against from then on, alone in its call. Any item may carry change, a key naming the change it belongs to, the same in every item of the call that gives one.",
            ),
        ],
    },
    HandlerDef {
        name: "operation.frontier",
        description: "What an operation owes as of a time: each act owed now and who supplies it, each act blocked and the steps it waits on, or, on a step that gives documents_required, the requiring lines of its document type that give document_missing (documents_unmet, each {document_type, line, supplier}; such a hold refuses no act), each input a step requires that no record holds (input_missing, with the places that state it in the namespace's source order and then by name, and the places that state its parent field as stated_in_part; both lists use only each form's current revision, selected by greatest stored creation time with ties broken by the greater revision string in byte order, and removing a line can remove a place without falling back to an older revision; as_of and basis do not select historical Forms revisions), each required slot nobody has bound, each requirement unmet (with the records it cites) or unknown (with what it looks for), each fact older than its requirement's max_age (fact_stale, with the steps that read it again), and each document a form requires that no document record meets (document_missing: a requiring line of the current form revision (greatest stored creation time, with ties broken by the greater revision string in byte order) whose necessity is required, at_least_one_row, or one_of with no member of its group met, a one_of group being one item whose line carries group and members, the group's asked lines in printed order, each {item, document_type, supplier}, and whose document_type, line item and supplier are the first member's, the steps that act on that form's document type and lead to it, and the supplier, the slot whose issuer_classes hold the required type's issuer class, else that class; an owed act of a step that issues the missing type, owed by the same supplier, is carried as issued_by_step on every item of that type and supplier, in place of its own item, on the member's entry for a group; when a slot holds the type's issuer class, only a record whose issued_by is bound to that slot meets the line, none while it is unbound, and the records of the type that do not are listed as unattested, each {sequence, issued_by, recorded_by}, a field absent when there is none), and each value a form line asks that no fact gives (value_missing: a line required, at_least_one_row or one_of on a revision of those forms, checked once with forms.check against the operation's latest facts, a fact answering the subject whose slot holds its identity at that identity's row; {field, line {form, revision, items, necessity, row?, group?, state?}, subject, slot, identity?, steps, supplier}, the supplier being the slot the line's known_to subject fills or, for a line with no known_to, its filled_by subject's, {subject} naming that subject when it fills no slot, and null for a line with neither, with fact_declared false when the type's facts do not take that field for that slot), grouped by supplier, a group's item under each member's supplier, a blocked act under the suppliers of the steps it waits on and of its documents_unmet; each step's status, blocked when every asked unit without an act is held back by documents_unmet, with the acts a status word voided; and the steps not asked with the rule that skipped them, or, for a unit no activate rule fires for, why: each active activate rule of its step with each alternative of its when and the fact terms of that alternative that do not hold because no fact is held for the unit (rules: [{rule, alternatives: [{index, absent: [{field, slot?}]}]}], an alternative missing no fact kept with absent empty). A requirement of any level (hard, soft or advisory) only reports findings and does not block steps or completion on its own; a firing rule with action require naming that requirement holds its step back when the requirement has findings. A firing rule with action hold holds its step back with the rule's owner in held_by until its unless holds. A hold is not a refusal: an act written while held is still recorded, conformance measurement lists it as done_while_held, and complete reflects whether the outcome step is done. A step whose product is already held as a fact is still waited on, because the recorded act (or inference from a later act) is the proof that the step was done, not the fact; there is no option to count a step done from held facts alone. A form line the form's rules do not ask, whose subject is decided not_this_type, or whose subject's slot is unbound or unresolved, gives neither value_missing nor document_missing and is counted once in lines_not_asked {rule, optional_slot_unbound, not_this_type} or lines_waiting {slot_unbound, subject_unresolved, line_without_field, row_unbound}, a one_of group whose every asked member waits being counted once, under its first printed member; an asked requiring line that owes no document, optional or with no necessity, gives no item and, while no document record meets it, is counted in lines_not_owed {optional, no_necessity}; a required slot left unbound that such a line waits on gives one slot_unbound item holding the steps that lead to the form. Names the source order version and the form revisions it read. A document type whose every document record names a form is read through the forms those records name alone. A document type it must read that the forms pack does not return where the type is published is refused (unknown_document_type). Gives the operation's opened_at and recorded_at, the time the store wrote it, null for an operation opened before the store kept that time. Each step also gives units in the first-applying-binding order of the selected time basis, with identity when bound and asked for each unit. An asked unit with its own applying non-void act gives basis recorded and sequence. An own live act always wins. Otherwise a later live act can infer it: basis inferred and inferred_from {step, identity?, sequence}, with no own sequence member. Inference follows after and derived_after through skipped or nonactivated intermediates, which stay not asked. A singleton source reaches all earlier asked units; a repeating source reaches its own identity in the same repeating slot and singleton predecessors. The earliest eligible source in the selected read basis supplies evidence. Void sources give none; a reopened target requires later evidence. Units with no completion carry no basis or evidence members; inference writes no act and adds no synthetic void-history row. A declared carrier appears on every unit and existing void row as via {slot, identity?}. The top-level acts counts asked done units by recorded and inferred basis, not records or units that are not asked. For a typed operation, issuer_unmapped names each asked requiring line whose document type has an issuer class no slot of the type carries, whether a document meets the line or it is missing. A type without an issuer class gives no entry, and a slot that carries the class is mapped even when unbound. For an operation opened with no type, frontier checks the current revisions of forms named by its applying document records and the additional forms named in forms. It reports missing values and required documents. When a required document type has an issuer class mapped to roles in the current forms, the document meets the line when its issued_by identity matches an identity bound to one of those roles; other recorded documents are listed as unattested. When no role maps the class, any document of the required type meets the line and issuer_unmapped names the line and class. A document type without an issuer class also accepts any document of that type. complete and outcome_step are null, steps is empty and assessment says type not_assessed. operation.check also reports facts on unloaded fields for an operation opened with no type. When the type or a step type it uses gives gap_codes (operation.define), each input_missing, requirement_unknown, requirement_unmet and fact_stale item, those under a blocked act's required_by included, gives gap {code, party} from the matching code, or gap null when none matches, and uncoded counts the top-level items whose gap is null; a type with no codes gives neither member. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            OPERATION,
            AS_OF,
            BASIS,
            param("group_by", "string", false, "supplier (default): one group per identity or opener; by: one group per slot; via: group a step item under its carrier, otherwise under its supplier."),
            param("forms", "array", false, "Additional form IDs to assess on an operation opened with no type, at their current revisions."),
        ],
    },
    HandlerDef {
        name: "operation.check",
        description: "What is out of order in an operation's records as of a time, as a list of findings told apart by kind. For an operation of a published type, one kind is built: fact_before_step, for a fact recorded before an act of a step that the type's facts entry for that field names in after. An inferred unit is compared through the applying source record named by inferred_from. The fact is compared with each asked unit of the step, or only with its own identity's unit when the fact is about an identity bound to the slot the step is asked per; a unit a rule skips or does not activate is not compared. The order is observed time and then sequence, or sequence alone under basis recorded. A unit with no earlier act that no observation voided gives one finding, naming the unit's earliest such act, or null when it has none. The finding's fact, and its act when it has one, name recorded_by, the actor whose call recorded it, or null for a record written before the pack kept it. For an operation opened with no type, field_not_loaded names each applying fact whose field Forms does not hold in the operation namespace; type_checks is not_assessed, and an empty list does not establish conformance or completion. The frontier reads no finding. The form over a type (type=) is not built. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[OPERATION, AS_OF, BASIS],
    },
    HandlerDef {
        name: "operation.resolve",
        description: "Say which slot of a published operation type each subject of a loaded form fills, and how it was found: by a recorded decision (decision), by the subject's kind, role and qualifier (role), by a relation to a subject that fills the slot another slot is defined by (relation), or by a carrying relation to a subject that has a slot (carried, with the slot of that subject). A subject offered more than one slot, or reaching a slot that does not repeat along with another subject, is undecided with its candidates; a subject nothing reaches is no_slot. A decision whose slot the type version no longer has, or whose subject the form revision no longer declares, is named as lapsed. Reads the type (the latest version unless one is given), the form's subjects (the current revision unless one is given: greatest stored creation time, with ties broken by the greater revision string in byte order), the namespace's terms and the decisions kept beside the type. Given operation in place of type, for an operation opened with no type, the slots are that operation's bindings as it holds them now: each distinct slot name, identity kind, role and qualifier among them is a slot, every slot takes any number of subjects, the relation rung places nothing since no binding defines its slot by a relation, and no decision is read (decisions_read is 0); a subject whose kind, role and qualifier equal those of slots of different names is undecided between them. An operation opened with a type is refused as operation_typed. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("type", "string", false, "Operation type id; give this or operation."),
            param("operation", "string", false, "The id of an operation opened with no type, in place of type, version and type_namespace."),
            param("version", "integer", false, "Type version; default the latest published."),
            param("type_namespace", "string", false, "Namespace holding the type, when more than one namespace the call reads publishes the id. It must be one the call reads (type_namespace_not_visible otherwise); a type found in none of them is refused as type_not_found."),
            param("form", "string", true, "A form_id, or form_id@revision."),
            param("revision", "string", false, "Form revision; default the current one: greatest stored creation time, with ties broken by the greater revision string in byte order."),
        ],
    },
    HandlerDef {
        name: "operation.decide",
        description: "Record that subjects of a form fill one slot of an operation type, or that they are not of this type, with the reason. The type must be published in the caller's namespace, and the decision is kept beside it. A subject the form's current revision (greatest stored creation time, with ties broken by the greater revision string in byte order) does not declare, or a slot the type's latest version does not have, is refused with nothing written. For each subject it names, a decision supersedes the earlier decisions naming that subject for this type and form; it keeps applying to later type versions and form revisions while its subject and its slot still exist. Decisions are never changed or removed.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("type", "string", true, "Operation type id, published in the caller's namespace."),
            param("form", "string", true, "The form_id whose subjects are decided."),
            param("subjects", "array of string", true, "Subject ids the form declares."),
            param("slot", "string", false, "The slot they fill; give this or not_this_type."),
            param("not_this_type", "boolean", false, "true: the subjects fill no slot of this type."),
            param("reason", "string", true, "Why, in a sentence a later reader can check."),
        ],
    },
    HandlerDef {
        name: "operation.export_records",
        description: "Export operations and their records as one records document, format khive.operation.records.v1, which operation.import_records loads into another store. ids names operations, each in a namespace the call reads; type names an operation type id, every version, and exports the operations of the namespace the call writes that pin it; with neither, every operation of that namespace; ids and type are not given together. An id that names no operation the call reads is refused as not_found, naming only the id. Given type, or neither, in a namespace that publishes operation definitions, the call is refused as instance_in_type_namespace: operation.open and operation.import_records write no operation into a namespace that publishes types, so name the operations by ids from the namespace they are opened in. The document gives each operation, ordered by open time and then id, with operation_id, definition ({namespace, id, version, digest} of the pinned type, or null for an operation opened with no type), parent_operation_id, opened_by, opened_at_us and recorded_at_us (null for an operation opened before the store kept that time), and its records by sequence, each {sequence, kind, caller_key, payload, payload_digest, observed_at_us, recorded_at_us, supersedes_sequence, recorded_by}, payload being the record as stored and recorded_by null for a record written before the pack kept it. Slot decisions are not in the document. A document over 10000 operations, 10000 records or 4194304 bytes of payload is refused as export_too_large, naming the counts reached before the first bound was exceeded; name fewer operations. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("ids", "array of string", false, "Operation ids to export, each in a namespace the call reads; give this or type, or neither for every operation of the namespace the call writes."),
            param("type", "string", false, "Operation type id: the operations of the namespace the call writes that pin any version of it."),
        ],
    },
    HandlerDef {
        name: "operation.import_records",
        description: "Write a records document that operation.export_records returned into the namespace the call writes, in one unit, and return the ids of the operations written in document order, with the count of records. Records are not checked again against the pinned type, a typing record aside, and nothing is stamped again: the operations and records keep the document's opened_by, recorded_by and times, so a read as of any time gives the answer it gave in the store the document came from. The call's audit event names the importing actor. Each refusal writes nothing: an unknown format, a key the format does not have, including an unknown member of a record payload, or an operation given twice (invalid_document); an operation id already held in a namespace the call reads (operation_present), or held outside that read scope (not_found, naming only the supplied id); a pinned type, the type an operation was opened with or the version its typing record names, that no namespace the call reads publishes as an operation type (definition_missing), or publishes under another digest (definition_mismatch); a pinned type published in the namespace the call writes, or any operation, typed or not, while that namespace publishes any operation definition (instance_in_type_namespace); an operation opened with a type that holds a typing record, or an operation holding two typing records (operation_typed); a version a typing record names that is not approved in the namespace the call writes, since an approval counts only where it is written (type_not_approved); a parent that is neither earlier in the document nor an operation of the namespace written (unknown_parent); a record whose sequences do not run 1, 2, 3 and so on, whose caller key an earlier record of its operation holds, whose kind is not its payload's, whose supersedes_sequence is not lower than its own, whose payload_digest is not one operation.record computes from its payload, or whose payload_digest is the one over no stated observed time while its observed_at_us is not its recorded_at_us (record_integrity, naming the operation and record). operation.record digests an item as submitted, with the observed time the item states or with none, and stores the time of the call when it states none; so the digest is accepted over the observed time the record carries or over none, and over the payload without its steps when the payload carries placed, an act given by act type keeping the steps it was placed on beside the digest of the item as submitted. Of the type checks, operation_typed is answered first for any operation of the document, then instance_in_type_namespace, definition_missing and definition_mismatch for each operation's pin in document order, then type_not_approved. A document over 10000 operations, 10000 records or 4194304 bytes of payload is refused as import_too_large: operations and records are counted before any record is read, and payload as records are read, before the digest of each. A call that names a namespace writes only there and reads the namespaces the caller reads with no namespace named beside it (reads_default_set), where it finds the pinned types.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[param(
            "document",
            "object",
            true,
            "A records document, {format: \"khive.operation.records.v1\", operations: [...]}, as operation.export_records returns it.",
        )],
    },
    HandlerDef {
        name: "operation.trace",
        description: "The trace of an operation the call reads: its elements, a partial order between them, and the trace key. An element is (act_type, document_type, role), each possibly null. Each act gives one: on an operation opened with no type, its act_type, the document type of the document record its document names or else its document_type, and its role, the role it gives or else the role of the bindings of its by slot recorded up to the end of its change group; on a typed operation, read from the step type of each step it was placed on, the step type's act, its document_type and the role of the step's by slot (null for a slot given by a relation). A document record no act names gives (null, its document type, the role of the bindings its issued_by identity fills). An element comes before another when it was observed strictly earlier and the later element's document type needs the earlier one's: a requiring line of the later type's forms names it, or an asking line of those forms asks a field it states in its current revision, directly or through the lines of the types met, with a visited guard holding the later type from the start; then closed under transitivity. An element with a null document type is unordered with every other. A change group is the run of records, consecutive in sequence, that carry one change key and one recorded time, or a record alone when it carries none; fields_before names the fields of every fact read before the group's first record (observed time, then sequence) and fields_after those and the group's facts. Each element gives its record's sequence and observed_at, directly_before (the positions in elements of the elements directly before it), on_document_before (the positions in elements of the elements whose acts name by document the same document record as its act and were observed strictly earlier; acts observed at the same time are unordered, an element whose act names no document record has none, and the key never reads this order), fields_before and fields_after, never a value, act_type_key (operation/act_type/<name>, a key the working graph writes no node under today) and document_type_key (forms/document_type/<id>), each null where the element's is null. The key is the digest of the canonical form of voided and the sorted pairs (element, sorted elements before it); it does not separate two orders in which every element has the same elements before it. The reply also gives reordered, true when a record states an observed time earlier than that of a record written before it, and sent_back (under keep) or left_out (under drop), the sequences of the records an observation's about names. Refused, naming the first refusing record in observed order and then sequence: trace_step_unknown (an act of a step the pinned version does not give, or an imported act placed on no step), trace_act_type_ambiguous, trace_document_type_ambiguous (steps of one act giving different act types or document types) and trace_role_ambiguous (more than one role, null counted as a value of its own). A trace over 1024 elements is refused as trace_too_many_elements, naming the count and the bound. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[OPERATION, VOIDED],
    },
    HandlerDef {
        name: "operation.traces",
        description: "Group the operations the call reads by trace key, each traced as operation.trace traces it. The filter matches an operation holding a goal record of goal, a document record of document_type or an act naming it (by its document_type, through the document its document names, or through a step type on a typed operation), and an act of act_type (given by it, or through a step type), typed or opened with no type as typed says; under voided=drop it matches only the records the trace keeps. N, matched, counts every operation the filter matches. Each group gives key, n (its operations) of N, its elements in the key's order, each with before (every element before it, directly or not), act_type_key, document_type_key and the field names before and after it with how many of the group's operations had each, reordered (how many of its operations hold a record whose stated time is earlier than that of a record written before it), and under keep sent_back (how many of its operations had a record sent back) or under drop left_out (how many records it left out), and on_document_order: each pair {earlier, later, n, of} of elements that occur exactly once in every operation of the group, whose acts name one document record by document in every operation, and whose earlier act was observed strictly before the later one in every operation, empty for a group of one operation. Groups come by n, the larger first, then by key. Beside them, refused gives one row per matched operation trace refuses, {operation, code}, ordered by operation id, so the groups' n and the refused rows add up to N. A trace key does not separate two orders in which every element has the same elements before it. typed, goal and identity ({kind, key}: a binding record of that identity that no record supersedes) narrow the operations read, and a read of more than 10000 operations of the typed, goal and identity given, counted before document_type and act_type are applied, is refused as traces_too_large. Returns no identity and writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("goal", "string", false, "A goal term: the operations holding a goal record of it."),
            param("document_type", "string", false, "A document type id: the operations holding a document of it or an act on it."),
            param("act_type", "string", false, "An act type: the operations holding an act of it."),
            param("typed", "boolean", false, "true: operations of a published type only; false: operations opened with no type only."),
            param("identity", "object", false, "{kind, key}: the operations where a binding record binds it."),
            VOIDED,
        ],
    },
    HandlerDef {
        name: "operation.list",
        description: "Headers of the operations the call reads, each as operation.get gives one, a page at a time, in order of opened_at, then operation id. Every filter given must hold: goal (a goal record of that term), opened_from and opened_to (opened_from <= opened_at < opened_to, opened_from earlier than opened_to), typed (true: of a type, opened with one or typed by a typing record; false: neither), type (a type id: opened with that type, or typed by a typing record naming it), parent (an operation id: opened with that parent), identity ({kind, key}: a binding record of that identity that no record supersedes; a fact or observation about it does not select) and trace (a key from operation.traces: the operations whose trace under voided has that key; an operation trace refuses is not selected, and a key taken under the other mode selects nothing). goal, the opened range, typed, type, parent and identity are applied in the store's query, trace after it. page is {size?, after?}: size from 1 to 200, default 50; after, the next a previous page returned. The reply is {headers, next}: next is null when no operation past the page is left to read. With trace one page traces at most 10000 operations and ends there with a next, so a page may hold fewer headers than size, or none, and still give a next. next names a place, not the filters. An operation opened later with a stated time before a walk's place is not reached by that walk. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("goal", "string", false, "A goal term: the operations holding a goal record of it."),
            param("opened_from", "string", false, "RFC 3339: the operations opened at or after it."),
            param("opened_to", "string", false, "RFC 3339: the operations opened before it."),
            param("typed", "boolean", false, "true: operations of a published type only; false: operations opened with no type only."),
            param("trace", "string", false, "A trace key from operation.traces: the operations whose trace has it."),
            param("voided", "string", false, "With trace only: the mode the key was taken in, keep (default) or drop."),
            param("identity", "object", false, "{kind, key}: the operations where a binding record binds it."),
            param("type", "string", false, "A type id: the operations opened with that type or typed by a typing record naming it."),
            param("parent", "string", false, "An operation id: the operations opened with that parent."),
            param("page", "object", false, "{size?, after?}: size 1 to 200, default 50; after, the next a previous page returned."),
        ],
    },
    HandlerDef {
        name: "operation.get",
        description: "One operation's header: {operation_id, namespace, type ({namespace, id, version, digest}, with typed_by, the sequence of the typing record, on an operation opened with no type and typed by one; null for an operation of no type), parent, opened_at (the time open stated, else the time it was recorded), opened_unapproved (true when no approval stood behind the version open took, false when one did, null for an operation of no type or one opened before the store kept it), as_of (the time open read the version in force at, null when open named the version), goals (the terms of its goal records in sequence, each once), latest, records (the number of records it holds, of every kind), last_recorded_at (the latest recorded time of its records, null when it holds none)}. A record written adds one to records, so a caller that re-reads only the operations that changed compares records and last_recorded_at. latest is the latest observation in observed time, then sequence, that no record supersedes, whatever it is about, as {word, means, observed_at, by?}, with the producing identity in by when stated, or null when the operation holds none. means is what the newest word list of the operation's namespace says the word means when the call is made (reached, abandoned, sent_back or none), null where that list does not hold the word, and null on a typed operation, whose status words carry no meaning. An operation in a namespace the call does not read is not found. Records are read with operation.trace or operation.export_records. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[param("id", "string", true, "The operation id that operation.open returned.")],
    },
    HandlerDef {
        name: "operation.propose",
        description: "Propose version 1 of an operation type, read from one trace group, for a type the namespace the call writes does not publish. goal is a goal term; trace is a key operation.traces gave under that goal and voided (keep, the default, or drop). The version holds one slot per role and qualifier among the group's bindings whose role an element carries, named role or role:qualifier, of the kind those bindings share (slot_kind_mixed otherwise), repeating where an operation binds two identities there and required where every operation binds it; one step per element with an act type, named by its act type, then @ and its document type where two steps would share a name, then @ and its role, and # with its place where its element appears more than once, done by the slot its acts take in every operation (slot_unresolved otherwise), after the steps the trace places directly before it and, from a group of two or more operations, after the step of each element its on_document_order places before the step's element with no element of those pairs between them, unless the trace already places it before (that line's source carries the pairs it read as on_document_order); as requirements, the facts in its act's change group whose fields an asking line of its document type's current form asks, each with the field's value type, and as products the other facts of that change, read when a document of the same change is of a type whose current form states the field and stated otherwise; and the outcome, the step of each operation's last act before its first observation whose word means reached in the newest word list of its namespace (no_outcome, outcome_mixed). A line only some operations give is left out of the version and listed in partial with its count; a fact about an identity no slot holds is listed in unbound; a product whose edge to a step requiring it the trace does not show is left out and listed in order_not_observed. approvers names the roles that may approve each part: slot:<name> for each slot that performs a step, and outcome; without it the call is refused as approver_part_missing. The candidate passes define's checks and is published nowhere. Its measure reads every operation the goal matches against the candidate, an act on an operation opened with no type by the role and qualifier of the binding its by names. The call submits a kg proposal whose change set adds one note holding the candidate, its digest, the sources of every line (the traces read that counted it, and the form line that states it where one does), the lines left out, the measure and what was counted, and returns that note's content with proposal, the kg proposal's id. Refused, writing nothing: type_published, trace_unknown (no group under the goal and mode has the key), proposal_repeated (a proposal of the same candidate from the same goal, trace and mode is open, or was rejected when the same operations were counted), and each refusal define gives the candidate. Given change in place of goal, trace, voided and approvers (a call mixing the two sets is invalid input), it proposes version base_version + 1 of a type the namespace the call writes publishes: change is the whole type, and a part the base version has is approved by the roles allowed for it by the newest version at or before the base version that is approved or was published by an approval, or by the base version where there is none; a part that version does not have is approved by the roles the change gives it. It reads the base version and the proposed one over the population and stores, besides the candidate and its digest, base_version, base_digest, diff (each part of either version unchanged, changed, added or removed by its part digest, with what changed under it named) and measure: for each version the operations that conform (no departure and, with variants, a variant selected) and those that depart, conform's counts, per variant the operations selecting it and those of them conforming, and with label replay's counts; and the operations conforming to both, the proposed one only, the base one only and neither, with those conforming to neither counted by trace key, and not_measured, those either version could not measure, which are in none of the other four. Each operation is read once and both versions are measured on that read. No operation id or value is in the measure. Refused, writing nothing: type_not_published, base_version_stale (base_version is not the newest published version), invalid_version, no_change (the change differs from the base version in its version alone), population_empty, label_in_predicate, and proposal_repeated (a proposal of the same candidate against the same base version is open, or was rejected when the same operations, at the same records, were counted). It reads operations in the namespaces the call reads and writes only the namespace the call writes. effective_from, for either form, is kept with the proposal and becomes the effective_from of the version operation.approve publishes from it; with none, that version is effective from its publication (operation.open takes the greatest version in force). An approval held for an earlier version counts for a part of the proposed version only when the version it follows, or the newest approved version below it, read that approval for a part with the same digest.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("goal", "string", false, "A version 1: a goal term, the operations holding a goal record of it."),
            param("trace", "string", false, "A version 1: a trace key operation.traces gave under the goal and voided."),
            VOIDED,
            param("type", "string", true, "The id of the operation type proposed. For a version 1 the namespace the call writes must not publish it; for a change it must."),
            param("approvers", "object", false, "A version 1: the roles that may approve each part, {\"slot:<name>\": [roles], \"outcome\": [roles]}."),
            param("change", "object", false, "A later version: the whole operation type in define's grammar, approvers included, with id equal to type and version left out or base_version + 1."),
            param("base_version", "integer", false, "With change: the version changed, the newest the namespace the call writes publishes (the default)."),
            param("population", "array", false, "With change: the operation ids measured, in the namespaces the call reads; default every one typed to type."),
            param("label", "string", false, "With change: a check of both versions whose result is compared at each moment, as operation.replay compares it."),
            param("effective_from", "string", false, "RFC 3339 time from which the version published from this proposal may be in force; default the time it is published."),
        ],
    },
    HandlerDef {
        name: "operation.contract",
        description: "The parts of an operation type version and the approvals that count for each. Given type and version, the published version, looked up in the namespaces the call reads as operation.open looks a type up (type_namespace narrows the search); given proposal, the candidate of a version 1 proposal operation.propose returned, read from the kg change set and never from a note record, or, once a version has been published from it, that version's published bytes. Each part gives part, content, digest and approvers (the roles that may approve it), approvals (the rows of the namespace the call writes whose part digest is the part's, whose role the version allows for the part and whose actor is not the version's author) and approvals_not_allowed (the other rows with that digest, each with reason role or author). Each approval gives actor, role, version (the version it was made under), proposal and approved_at. author is the actor that published the version by operation.define, the proposer of a proposal, or null for a version published before the store kept it. approved is true when every part has an approval that counts. Given proposal, proposal gives its id, its kg status, closed (withdrawn, rejected or no longer listed), proposer and candidate_digest, and the approvals are those of the namespace the proposal is kept in. A proposal that is not an operation proposal in a namespace the call reads, a kg proposal without the row operation.propose writes included, is refused as proposal_unknown, and a type or version given beside it that is not the one it proposes as proposal_type_mismatch. Called with a namespace named, it reads the caller's default read set beside that namespace and, for a type, lists the approvals of the namespace named; approvals_namespace names the namespace listed. For a type, effective_from is the time from which the version may be in force, effective_from_set is {by, at}, the actor the version records as its publisher and when it was published, the call that set effective_from, and in_force is whether it is in force at as_of, given with the as_of read: in force when effective_from is at or before as_of and the version is approved, or when it names no approvers and no earlier version of the type does. A version defined after an approved one counts an approval for a part only when the role is also allowed for that part by the newest approved earlier version that has it, and an approval held for an earlier version only when the version it follows, or the newest approved version below it, read that approval for a part with the same digest. A proposal gives the effective_from it was proposed with, or null. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("type", "string", false, "Operation type id; give this with version, or proposal."),
            param("version", "integer", false, "Type version; required with type."),
            param("type_namespace", "string", false, "Namespace holding the type, when more than one namespace the call reads publishes the id. Given only with type."),
            param("proposal", "string", false, "The proposal id operation.propose returned, in place of type and version."),
            param("as_of", "string", false, "With type: RFC 3339 time at which in_force is read; default the time of the call."),
        ],
    },
    HandlerDef {
        name: "operation.approve",
        description: "Approve one part of an operation type version in a role. part and part_digest are a part and its digest as operation.contract gives them. A published version is named by type and version and approved in the namespace the call writes, which may read it from another namespace of the call's default read set; a version not yet published is approved through its version 1 proposal, named by proposal (proposal_required otherwise), in the namespace the proposal is kept in (proposal_not_in_write_namespace otherwise). Refused, writing nothing, in this order: for a proposal, proposal_unknown (no operation proposal row names it), proposal_not_in_write_namespace, proposal_type_mismatch, proposal_digest_mismatch (the candidate in the change set is not the one the row holds), and each refusal operation.define gives the candidate; part_unknown and part_digest_mismatch; for a proposal no version was published from, proposal_closed (withdrawn or rejected in kg, as read at the call) and type_published when the type has a published version in that namespace; no_approvers_listed when that namespace publishes no approver list (operation.define, approver_list) or its newest list gives no actor a role; role_not_held when that list does not give the caller the role; role_not_allowed when the version, or for a proposal its approvers, does not allow the role for the part; approver_is_author for the actor that published the version by operation.define or the proposer of the proposal. The row keeps the namespace, type, version, part, part digest, actor, role, proposal and time; the same row again is written once and answered with already_approved. A row counts for every version whose part keeps the digest, as operation.contract reads it. Through a proposal, the approval after which every part of the candidate has an approval that counts publishes the candidate through operation.define's path in the same unit, recorded as published by the proposer from that proposal, writes its working type graph as define does (graph), and then sends the kg review that approves the proposal (review: {sent, error?}); the publish stands whatever the review does. approve on a proposal a version was published from, found in the same unit, writes nothing, answers with that version (already_published), writes its working type graph again (graph), and sends the review only while the kg proposal is open. approved in the reply is whether every part now has an approval that counts.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("type", "string", true, "Operation type id."),
            param("version", "integer", true, "Type version."),
            param("part", "string", true, "A part operation.contract gives: slot:<name>, requirement:<name> or outcome."),
            param("part_digest", "string", true, "The part's digest as operation.contract gives it."),
            param("role", "string", true, "The role the caller approves in, one the namespace's newest approver list gives it."),
            param("proposal", "string", false, "The proposal id operation.propose returned; required for a version not yet published."),
            param("type_namespace", "string", false, "Namespace holding a published type, when more than one namespace the call reads publishes the id. Not given with proposal."),
        ],
    },
    HandlerDef {
        name: "operation.conform",
        description: "How one operation's history departs from a version of a type. With operation alone, the version the operation pins (an operation opened with no type is refused as invalid input); with type and version, a published version looked up in the namespaces the call reads as operation.contract looks it up (type_namespace narrows the search); with proposal, the candidate of a version 1 proposal operation.propose returned, read from the kg change set whether the proposal is open or closed, or the version published from it once there is one. On the version the operation pins (pinned is true) acts are read on the steps they were recorded on. Against any other version each act is placed by its act type and the slot of that version carrying the role and qualifier of the slot that did it, the bound identity's kind choosing where two slots carry them; an act that gave its role alone takes the slot carrying that role with no qualifier. An act that fits no step, or only steps with an activating condition, is listed as unplaced_act. departures lists, each with the record's sequence, observed_at_us and recorded_by and the identity where there is one: unplaced_act, before_precondition (a step done while steps it comes after were not done or its inputs were missing, named in after and inputs), done_while_held (a step done while a hold rule held it, naming the rule), requirement_unmet_when_done (a step done while a requirement a require rule names was unmet) and required_step_missing (an asked step with no act, by identity where the slot binds one). counts gives the number of each kind, largest first. type gives the namespace, id, version and digest read, and for a proposal the proposal as operation.contract gives it. Refused as invalid input past 4096 applying records or the measure's work limit. Given operations in place of operation, a list of 1 to 10,000 operation ids none repeated, with type and version or proposal, it reads each against that version and gives counts only: operations (the number named), measured, counts (each departure kind with the number of operations holding at least one, largest first and then by kind, and steps, the number of those operations with that kind at each step, largest first and then by step), not_measured (the operations past the record limit, reason record_limit, the work limit, reason work_limit, or the call's budget, reason call_limit, each counted and never left out of operations) and record_limit; no operation id, identity or value. A call over a list reads at most 1,048,576 records and the one read that crosses that budget, each record it reads of an operation counted once whatever the operation comes to: the operations are read in the order of their ids, and the first whose read takes the call past that budget is not measured, nor any after it, so the counts are those of a call over the measured operations alone. An id the call does not read is not found, and a longer list is refused as replay_too_large. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("operation", "string", false, "The operation id that operation.open returned; give this or operations."),
            param("operations", "array of string", false, "1 to 10,000 operation ids, none repeated, read against the version named by type and version or proposal; the reply gives counts only."),
            param("type", "string", false, "Operation type id; give this with version to read the operation against a published version."),
            param("version", "integer", false, "Type version; required with type."),
            param("type_namespace", "string", false, "Namespace holding the type, when more than one namespace the call reads publishes the id. Given only with type."),
            param("proposal", "string", false, "The proposal id operation.propose returned, in place of type and version."),
        ],
    },
    HandlerDef {
        name: "operation.replay",
        description: "Replay a published version of a type over a list of operations and score a label against the frontier. type and version name a version the namespace the call writes publishes; label names a check that version declares, each of whose results is a slot of the version or none, meaning nothing is owed. operations is a list of 1 to 10,000 operation ids, none repeated, read in the namespaces the call reads. A moment is one result of the label check about an operation, not about an identity. At each moment the frontier of the version is read as of the moment's observed time, as operation.conform reads an operation against a version it may not pin; forms are read at their current revision, not the revision current at the moment. The owed set is the by slot of every act_owed item. A moment agrees when its label is in the owed set or names the via slot of an act_owed item, or is none and nothing is owed; it agrees exactly when the owed set is the label's slot alone, or empty for none; otherwise it misses, counted under the label and the owed set. The call writes one scoreboard row to the namespace it writes and returns it: id, namespace, type (namespace, id, version and digest), label, population_digest (the digest of the operation ids, sorted, each with its highest record sequence, so a record added to any operation changes it), counts, counts_digest (the digest of the canonical form of counts), observed_at and recorded_by. A call reads at most 1,048,576 records and the one read that crosses that budget: each record it reads of an operation counts once, whatever the operation comes to, and each record of each moment's prefix (the records observed at or before the moment's time, whatever their sequence) once more; the operations are measured in the order of their ids, and the first that would take the call past that budget is counted under call_limit, as is every one after it, its highest record sequence still in population_digest. counts holds operations, measured, not_measured (record_limit, work_limit or call_limit, each counted and never left out of operations), record_limit, departures (as operation.conform gives them over a list) and label: moments, agreed, agreed_exactly, labels (each label value with its moments, agreed and agreed_exactly) and misses (label, owed and count, the largest first). It holds no operation id, identity or value. Refused, writing nothing: label_not_check, label_result_not_slot, label_in_predicate (a check term naming the label, or an observation term whose word is a result of the label check, in a rule, a requirement, a variant or a condition, naming the term and where it is), replay_too_large past 10,000 ids, and an id the call does not read, as not found. No verb reads the scoreboard rows.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("type", "string", true, "Operation type id, published in the namespace the call writes."),
            param("version", "integer", true, "Type version."),
            param("operations", "array of string", true, "1 to 10,000 operation ids, none repeated."),
            param("label", "string", true, "A check the version declares, each of whose results is a slot of the version or none."),
        ],
    },
    facts::HANDLER,
];

/// Operation graphs: published operation types, operations recorded against them, and the
/// frontier of what each operation owes.
pub struct OperationPack {
    runtime: KhiveRuntime,
}

impl Pack for OperationPack {
    const NAME: &'static str = "operation";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &OPERATION_HANDLERS;
    const EDGE_RULES: &'static [khive_types::EdgeEndpointRule] =
        &crate::graph::OPERATION_EDGE_RULES;
    const ENTITY_TYPES: &'static [khive_types::EntityTypeDef] =
        &crate::graph::OPERATION_ENTITY_TYPES;
    /// Slots name their kinds, roles and relations from the forms pack's term lists, and
    /// resolve reads a form's subjects there. The working type graph is written as kg nodes
    /// and edges that link to the forms pack's fields.
    const REQUIRES: &'static [&'static str] = &["kg", "forms"];
    /// Called with a namespace named, open, record and import_records write that namespace and
    /// read the caller's default read set beside it (ADR-007, declared verbs): an operation opened
    /// or imported in one namespace pins a type published in another. Of these, record alone
    /// dispatches a verb with no namespace of its own (forms.terms), and that read runs in the
    /// verb's scope; record also reads a document type in the namespace that publishes the
    /// operation's type, naming it. import_records copies no field it reads into the namespace it
    /// writes: every value it writes is the document's. propose reads the operations of a goal in
    /// the default read set and writes a proposal of a type in the namespace named (ADR-222 A15.6).
    /// approve writes its approval row in the namespace named and reads there a type published in
    /// another namespace of the default read set (A15.7). contract writes nothing and, the same
    /// way, reads a type of the default read set and lists the approvals of the namespace named,
    /// or for a proposal those of the namespace it is kept in (A25.5). conform writes nothing and
    /// reads an operation of the namespace named against a type or proposal of the default read set
    /// (A26.1). replay writes its scoreboard row in the namespace named, which publishes the type
    /// it replays, and reads operations of the default read set (A38.5). bind, check, frontier, list, resolve, trace and traces also read the caller's
    /// default set for pinned definitions, while an explicitly named namespace still selects
    /// the operation or list entries read there. resolve's forms.subjects and forms.terms reads
    /// name no namespace and run in the verb's scope, as record's does, and so do the Forms reads
    /// propose makes of the type it proposes and approve makes of a proposal's candidate and,
    /// when that approval publishes, of the fields the type's graph links to.
    const DEFAULT_READ_VERBS: &'static [&'static str] = &[
        "operation.approve",
        "operation.bind",
        "operation.check",
        "operation.conform",
        "operation.contract",
        "operation.frontier",
        "operation.import_records",
        "operation.list",
        "operation.open",
        "operation.propose",
        "operation.record",
        "operation.replay",
        "operation.resolve",
        "operation.trace",
        "operation.traces",
    ];
    const SCHEMA_PLAN: Option<PackSchemaPlan> = Some(PackSchemaPlan {
        pack: Self::NAME,
        statements: crate::schema::OPERATION_SCHEMA_STATEMENTS,
        postgres: crate::schema::OPERATION_POSTGRES_MIGRATIONS,
    });
    const SCHEMA_COLUMN_ADDITIONS: &'static [khive_types::PackColumnAddition] =
        crate::schema::OPERATION_COLUMN_ADDITIONS;
    const SCHEMA_TABLE_REPLACEMENTS: &'static [khive_types::PackTableReplacement] =
        crate::schema::OPERATION_TABLE_REPLACEMENTS;
}

impl OperationPack {
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self { runtime }
    }
}

struct OperationPackFactory;

impl khive_runtime::PackFactory for OperationPackFactory {
    khive_runtime::pack_factory_metadata!(OperationPack);

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn PackRuntime> {
        Box::new(OperationPack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&OperationPackFactory) }

#[async_trait]
impl PackRuntime for OperationPack {
    khive_runtime::pack_runtime_metadata!();

    async fn dispatch(
        &self,
        verb: &str,
        params: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let params = Params::new(verb, params)?;
        match verb {
            "operation.define" => self.define(params, registry, token).await,
            "operation.open" => self.open(params, registry, token).await,
            "operation.bind" => self.bind(params, registry, token).await,
            "operation.record" => self.record(params, registry, token).await,
            "operation.frontier" => self.frontier(params, registry, token).await,
            "operation.check" => self.check(params, registry, token).await,
            "operation.resolve" => self.resolve(params, registry, token).await,
            "operation.decide" => self.decide(params, registry, token).await,
            "operation.export_records" => self.export_records(params, token).await,
            "operation.import_records" => self.import_records(params, token).await,
            "operation.trace" => self.trace(params, registry, token).await,
            "operation.traces" => self.traces(params, registry, token).await,
            "operation.list" => self.list(params, registry, token).await,
            "operation.get" => self.get(params, token).await,
            "operation.propose" => self.propose(params, registry, token).await,
            "operation.contract" => self.contract(params, registry, token).await,
            "operation.approve" => self.approve(params, registry, token).await,
            "operation.conform" => self.conform(params, registry, token).await,
            "operation.replay" => self.replay(params, registry, token).await,
            "operation.facts" => self.facts(params, token).await,
            _ => Err(RuntimeError::InvalidInput(format!(
                "operation pack does not handle verb {verb:?}"
            ))),
        }
    }
}

struct Params {
    verb: String,
    map: Map<String, Value>,
}

impl Params {
    fn new(verb: &str, params: Value) -> Result<Self, RuntimeError> {
        let map = match params {
            Value::Object(map) => map,
            Value::Null => Map::new(),
            _ => {
                return Err(RuntimeError::InvalidInput(format!(
                    "{verb}: parameters must be an object"
                )))
            }
        };
        if let Some(handler) = OPERATION_HANDLERS
            .iter()
            .find(|handler| handler.name == verb)
        {
            if let Some(name) = map.keys().find(|name| {
                !handler
                    .params
                    .iter()
                    .any(|param| param.name == name.as_str())
            }) {
                return Err(RuntimeError::InvalidInput(format!(
                    "{verb}: unknown parameter {name:?}"
                )));
            }
        }
        Ok(Self {
            verb: verb.to_owned(),
            map,
        })
    }

    fn invalid(&self, message: impl std::fmt::Display) -> RuntimeError {
        RuntimeError::InvalidInput(format!("{}: {message}", self.verb))
    }

    fn refused(&self, refusal: Refusal) -> RuntimeError {
        refusal_error(&self.verb, refusal)
    }

    fn opt_str(&self, name: &str) -> Result<Option<String>, RuntimeError> {
        match self.map.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
            Some(Value::String(_)) => Err(self.invalid(format!("{name} must not be empty"))),
            Some(_) => Err(self.invalid(format!("{name} must be a string"))),
        }
    }

    fn str(&self, name: &str) -> Result<String, RuntimeError> {
        self.opt_str(name)?
            .ok_or_else(|| self.invalid(format!("{name} is required")))
    }

    fn opt_i64(&self, name: &str) -> Result<Option<i64>, RuntimeError> {
        match self.map.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_i64()
                .map(Some)
                .ok_or_else(|| self.invalid(format!("{name} must be an integer"))),
        }
    }

    fn opt_value(&self, name: &str) -> Option<&Value> {
        match self.map.get(name) {
            None | Some(Value::Null) => None,
            Some(value) => Some(value),
        }
    }

    fn object(&self, name: &str) -> Result<Map<String, Value>, RuntimeError> {
        match self.opt_value(name) {
            Some(Value::Object(map)) => Ok(map.clone()),
            Some(_) => Err(self.invalid(format!("{name} must be an object"))),
            None => Err(self.invalid(format!("{name} is required"))),
        }
    }

    fn time(&self, name: &str) -> Result<Option<i64>, RuntimeError> {
        self.opt_str(name)?
            .map(|raw| {
                parse_time(&raw).map_err(|message| self.invalid(format!("{name}: {message}")))
            })
            .transpose()
    }
}

/// The read's basis (section 9) and whether it orders by sequence alone.
fn read_basis(params: &Params) -> Result<(String, bool), RuntimeError> {
    let basis = params
        .opt_str("basis")?
        .unwrap_or_else(|| "observed".to_owned());
    let by_recorded = match basis.as_str() {
        "observed" => false,
        "recorded" => true,
        other => {
            return Err(params.invalid(format!("basis must be observed or recorded, got {other:?}")))
        }
    };
    Ok((basis, by_recorded))
}

/// A successful Forms field read must identify the same field in both views.
fn validate_check_field(reply: &Value, field: &str, namespace: &str) -> Result<(), RuntimeError> {
    if reply.is_null() {
        return Ok(());
    }
    let id = |value: &Value| {
        value
            .as_str()
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
    };
    let held = id(&reply["node"]["id"]);
    let view = id(&reply["field"]["id"]);
    let name = reply["node"]["name"].as_str();
    if reply["node"]["type"] != "field"
        || held.is_none()
        || held != view
        || name.is_none()
        || name != reply["field"]["name"].as_str()
        || !reply["field"]["aliases"]
            .as_array()
            .is_some_and(|aliases| aliases.iter().all(Value::is_string))
    {
        return Err(RuntimeError::Internal(format!(
            "forms.neighbourhood of field {field:?} in {namespace} gave a malformed field"
        )));
    }
    Ok(())
}

fn parse_time(raw: &str) -> Result<i64, String> {
    let time = chrono::DateTime::parse_from_rfc3339(raw)
        .map_err(|e| format!("not an RFC 3339 time ({e})"))?;
    let micros = time.timestamp_micros();
    if micros < 0 {
        return Err("times before 1970 are not recorded".to_owned());
    }
    Ok(micros)
}

pub(crate) fn format_time(micros: i64) -> Value {
    chrono::DateTime::<chrono::Utc>::from_timestamp_micros(micros)
        .map(|time| json!(time.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)))
        .unwrap_or(Value::Null)
}

fn now_us() -> i64 {
    chrono::Utc::now().timestamp_micros()
}

pub(crate) fn stmt(sql: &str, params: Vec<SqlValue>) -> SqlStatement {
    SqlStatement::new(sql, params)
}

pub(crate) fn text(value: &str) -> SqlValue {
    SqlValue::Text(value.to_owned())
}

fn corrupt(message: impl Into<String>) -> StorageError {
    StorageError::Internal(format!("operation: {}", message.into()))
}

pub(crate) fn col_text(row: &SqlRow, name: &str) -> StorageResult<String> {
    row.text(name)
        .map(str::to_owned)
        .map_err(|e| corrupt(format!("column {name}: {e}")))
}

pub(crate) fn col_opt_text(row: &SqlRow, name: &str) -> StorageResult<Option<String>> {
    row.opt_text(name)
        .map(|value| value.map(str::to_owned))
        .map_err(|e| corrupt(format!("column {name}: {e}")))
}

pub(crate) fn col_i64(row: &SqlRow, name: &str) -> StorageResult<i64> {
    row.i64(name)
        .map_err(|e| corrupt(format!("column {name}: {e}")))
}

fn col_opt_i64(row: &SqlRow, name: &str) -> StorageResult<Option<i64>> {
    row.opt_i64(name)
        .map_err(|e| corrupt(format!("column {name}: {e}")))
}

fn col_bytes(row: &SqlRow, name: &str) -> StorageResult<Vec<u8>> {
    match row.get(name) {
        Some(SqlValue::Blob(bytes)) => Ok(bytes.clone()),
        _ => Err(corrupt(format!("column {name} is not bytes"))),
    }
}

#[path = "pack_refusal.rs"]
mod refusals;
use refusals::{refusal_error, refuse};

fn unit_value(result: Box<dyn Any + Send>, verb: &str) -> Result<Value, RuntimeError> {
    result
        .downcast::<Value>()
        .map(|value| *value)
        .map_err(|_| RuntimeError::Internal(format!("{verb}: invalid transaction outcome")))
}

fn boxed(value: Value) -> Box<dyn Any + Send> {
    Box::new(value)
}

#[path = "pack_read_scope.rs"]
mod read_scope;
use read_scope::{
    check_type_namespace_readable, operation_namespaces, type_not_found, visible_namespaces_json,
    OperationSelection,
};

fn validate_identity_kind(
    params: &Params,
    what: &str,
    identity: &Identity,
) -> Result<(), RuntimeError> {
    if identity.kind.contains(':') {
        return Err(params.invalid(format!("{what}: identity kind must not contain ':'")));
    }
    Ok(())
}

// Read filters must still identify records written before the kind restriction was introduced.
fn parse_read_identity(
    params: &Params,
    what: &str,
    value: &Value,
) -> Result<Identity, RuntimeError> {
    let identity: Identity = serde_json::from_value(value.clone()).map_err(|e| {
        params.invalid(format!(
            "{what}: identity must be {{kind, key, label?, entity_id?}} ({e})"
        ))
    })?;
    if identity.kind.trim().is_empty() || identity.key.trim().is_empty() {
        return Err(params.invalid(format!("{what}: identity kind and key must not be empty")));
    }
    Ok(identity)
}

fn parse_identity(params: &Params, what: &str, value: &Value) -> Result<Identity, RuntimeError> {
    let identity = parse_read_identity(params, what, value)?;
    validate_identity_kind(params, what, &identity)?;
    Ok(identity)
}

/// A definition row read back and checked against the digest it is pinned by.
pub(crate) fn checked_definition(row: &SqlRow, kind: &str, pinned: &str) -> StorageResult<Vec<u8>> {
    let bytes = col_bytes(row, "definition_bytes")?;
    let held_kind = col_text(row, "kind")?;
    let held_digest = col_text(row, "digest")?;
    if held_kind != kind || held_digest != pinned || digest(&bytes) != pinned {
        return Err(corrupt(format!(
            "definition_digest_mismatch: {} v{} does not match the digest it is pinned by",
            col_text(row, "definition_id")?,
            col_i64(row, "version")?
        )));
    }
    Ok(bytes)
}

/// The operation type an `open` with a type pins: where it is published, its id, the digest it
/// is held under and its definition.
struct Pinned {
    namespace: String,
    id: String,
    digest: String,
    definition: OperationType,
}

/// The most goals one `open` names.
const MAX_OPEN_GOALS: usize = 64;

/// The `goals` of an `open`: at most [`MAX_OPEN_GOALS`] non-empty strings, each kept once in the
/// order given.
fn read_goals(params: &Params) -> Result<Vec<String>, RuntimeError> {
    let Some(given) = params.opt_value("goals") else {
        return Ok(Vec::new());
    };
    let Some(items) = given.as_array() else {
        return Err(params.invalid("goals must be an array of strings"));
    };
    if items.len() > MAX_OPEN_GOALS {
        return Err(params.refused(Refusal::new(
            "too_many_goals",
            format!(
                "operation.open was given {} goals; one open names at most {MAX_OPEN_GOALS}",
                items.len()
            ),
        )));
    }
    let mut goals: Vec<String> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(goal) = item.as_str().filter(|goal| !goal.trim().is_empty()) else {
            return Err(params.invalid(format!("goals[{index}] must be a non-empty string")));
        };
        if !goals.iter().any(|held| held == goal) {
            goals.push(goal.to_owned());
        }
    }
    Ok(goals)
}

struct Loaded {
    operation_id: String,
    namespace: String,
    opened_by: String,
    opened_at_us: i64,
    /// When the store wrote the operation; none for one an earlier build opened.
    recorded_at_us: Option<i64>,
    parent: Option<String>,
    type_namespace: String,
    type_digest: String,
    definition: OperationType,
    step_types: HashMap<String, StepType>,
    /// The typing record an operation opened with no type took its type from (A15.9); none for
    /// an operation opened with a type.
    typed_by: Option<TypedBy>,
}

/// The record that typed an operation opened with no type: its sequence and its caller key.
struct TypedBy {
    sequence: i64,
    key: String,
}

/// An operation as a write reads it: one of a published type, or one opened with no type
/// (ADR-222 A15).
enum Target {
    Typed(Box<Loaded>),
    Untyped {
        operation_id: String,
        namespace: String,
    },
}

impl Target {
    fn operation_id(&self) -> &str {
        match self {
            Target::Typed(loaded) => &loaded.operation_id,
            Target::Untyped { operation_id, .. } => operation_id,
        }
    }

    fn namespace(&self) -> &str {
        match self {
            Target::Typed(loaded) => &loaded.namespace,
            Target::Untyped { namespace, .. } => namespace,
        }
    }
}

/// Refuse a write to an operation recorded in a namespace other than the caller's.
fn check_write_namespace(
    params: &Params,
    target: &Target,
    token: &NamespaceToken,
) -> Result<(), RuntimeError> {
    let namespace = token.namespace().as_str();
    if target.namespace() != namespace {
        return Err(params.refused(Refusal::new(
            "operation_not_in_write_namespace",
            format!(
                "operation {} is recorded in {}, not in {namespace}",
                target.operation_id(),
                target.namespace()
            ),
        )));
    }
    Ok(())
}

impl Loaded {
    fn type_view(&self) -> Value {
        json!({
            "namespace": self.type_namespace,
            "id": self.definition.id,
            "version": self.definition.version,
            "digest": self.type_digest,
        })
    }
}

#[path = "pack_record_items.rs"]
mod record_items;
use record_items::{
    check_item, check_untyped_item, parse_item, prepare, Prepared, MAX_RECORD_ITEMS,
};

#[path = "pack_forms.rs"]
mod forms_reads;
#[path = "pack_untyped.rs"]
mod untyped_frontier;
#[path = "pack_untyped_places.rs"]
mod untyped_places;
// Statements the two files above read. They import this module's names with a glob, under which
// the static SQL census cannot tell `include_str!` from a shadowing import, so the statements
// are loaded here.
const OPERATION_GET_SQL: &str = include_str!("../sql/operation-get.sql");
const SOURCE_ORDER_NEWEST_SQL: &str = include_str!("../sql/source-order-newest.sql");
use forms_reads::{
    bound, check_document_types, check_places, check_slot_kinds, check_terms, check_value_types,
    document_type_node, outline_items, read_fields, read_requiring, summary,
};
pub(crate) use forms_reads::{forms_read, neighbourhoods};

#[path = "pack_store.rs"]
mod store_rows;
use store_rows::{
    held_approver_list, held_effective_from, held_namespace_list, held_order, held_same,
    insert_approver_list, insert_definition, insert_namespace_list, insert_record,
    insert_source_order, newest_approver_list, newest_goal_list, newest_word_list, stored_summary,
    Publisher,
};

#[path = "pack_resolve.rs"]
mod resolving;

#[path = "pack_records.rs"]
mod records;

#[path = "pack_conformance.rs"]
mod conformance;

#[path = "pack_contract_projection.rs"]
mod contract_projection;

#[path = "pack_trace.rs"]
mod traces;

#[path = "pack_list.rs"]
mod listing;

#[path = "pack_propose.rs"]
mod proposing;

#[path = "pack_approval.rs"]
mod approving;

#[path = "pack_in_force.rs"]
mod in_force;
use in_force::Pick;

#[path = "pack_conform.rs"]
mod conforming;

#[path = "pack_replay.rs"]
mod replaying;

#[path = "pack_propose_change.rs"]
mod changing;

#[path = "pack_typing.rs"]
mod typing;
use typing::{retried_typing, typed_view, EarlierBindings};
#[path = "pack_facts.rs"]
mod facts;

impl OperationPack {
    async fn define(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let source = Value::Object(params.object("document")?);
        let namespace = token.namespace().as_str().to_owned();
        let (document, _) = self
            .compile_for_read(&params, source, registry, token)
            .await?;
        let targets = crate::graph_write::targets(&document);
        let now = now_us();
        // The time each operation type this call publishes takes effect from (ADR-222 A44.6).
        let effective_from_us = params.time("effective_from")?;
        let effective_from = format_time(effective_from_us.unwrap_or(now));
        let verb = params.verb.clone();
        let unit_verb = verb.clone();
        // The actor whose call publishes a version is its author (ADR-222 A21.3).
        let published_by = token.actor().id.clone();
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let publisher = Publisher {
                    by: &published_by,
                    proposal: None,
                    effective_from_us,
                };
                let mut step_types_published = Vec::new();
                let mut step_types_already = Vec::new();
                for stored in &document.step_types {
                    if held_same(&mut *writer, &unit_verb, &namespace, stored).await? {
                        step_types_already.push(stored_summary(stored));
                        continue;
                    }
                    insert_definition(&mut *writer, &namespace, stored, now, &publisher).await?;
                    step_types_published.push(stored_summary(stored));
                }
                let mut published = Vec::new();
                let mut already = Vec::new();
                for type_ in &document.operation_types {
                    let held = &type_.operation_type;
                    if held_same(&mut *writer, &unit_verb, &namespace, held).await? {
                        let mut entry = summary(type_);
                        entry["effective_from"] = held_effective_from(
                            &mut *writer,
                            &unit_verb,
                            &namespace,
                            held,
                            effective_from_us,
                        )
                        .await?;
                        already.push(entry);
                        continue;
                    }
                    for stored in type_
                        .step_types
                        .iter()
                        .chain(std::iter::once(&type_.operation_type))
                    {
                        if stored.kind == "step_type"
                            && held_same(&mut *writer, &unit_verb, &namespace, stored).await?
                        {
                            continue;
                        }
                        insert_definition(&mut *writer, &namespace, stored, now, &publisher)
                            .await?;
                    }
                    let mut entry = summary(type_);
                    entry["effective_from"] = effective_from.clone();
                    published.push(entry);
                }
                let mut order_published = Value::Null;
                let mut order_already = Value::Null;
                if let Some((stored, _)) = &document.source_order {
                    let summary = json!({"version": stored.version, "digest": stored.digest});
                    if held_order(&mut *writer, &unit_verb, &namespace, stored).await? {
                        order_already = summary;
                    } else {
                        insert_source_order(&mut *writer, &namespace, stored, now).await?;
                        order_published = summary;
                    }
                }
                // The goal list and the word list are published as the source order is.
                let mut lists = Map::new();
                for (list, stored) in [
                    ("goal_list", document.goal_list.as_ref().map(|(s, _)| s)),
                    ("word_list", document.word_list.as_ref().map(|(s, _)| s)),
                ] {
                    let (mut list_published, mut list_already) = (Value::Null, Value::Null);
                    if let Some(stored) = stored {
                        let summary = json!({"version": stored.version, "digest": stored.digest});
                        if held_namespace_list(&mut *writer, &unit_verb, &namespace, stored).await?
                        {
                            list_already = summary;
                        } else {
                            insert_namespace_list(&mut *writer, &namespace, stored, now).await?;
                            list_published = summary;
                        }
                    }
                    lists.insert(format!("{list}_published"), list_published);
                    lists.insert(format!("{list}_already_published"), list_already);
                }
                // The approver list has a table of its own (ADR-222 A25.1) and publishes the same way.
                let (mut approvers_published, mut approvers_already) = (Value::Null, Value::Null);
                if let Some((stored, _)) = &document.approver_list {
                    let summary = json!({"version": stored.version, "digest": stored.digest});
                    if held_approver_list(&mut *writer, &unit_verb, &namespace, stored).await? {
                        approvers_already = summary;
                    } else {
                        insert_approver_list(&mut *writer, &namespace, stored, now).await?;
                        approvers_published = summary;
                    }
                }
                lists.insert("approver_list_published".into(), approvers_published);
                lists.insert("approver_list_already_published".into(), approvers_already);
                let mut reply = json!({
                    "namespace": namespace,
                    "published": published,
                    "already_published": already,
                    "step_types_published": step_types_published,
                    "step_types_already_published": step_types_already,
                    "source_order_published": order_published,
                    "source_order_already_published": order_already,
                });
                if let Value::Object(map) = &mut reply {
                    map.extend(lists);
                }
                Ok(boxed(reply))
            })
        });
        let out = self.run_unit(op).await?;
        let mut reply = unit_value(out, &verb)?;
        // The publish has committed and stands whatever the graph write does (A2.10).
        reply["graph"] = Value::Array(
            crate::graph_write::write_graphs(&self.runtime, registry, token, &targets).await,
        );
        Ok(reply)
    }

    /// The step types a document names by id and version that are already published in
    /// `namespace`, each read back against its own digest. A row of another kind is left out,
    /// so a pin to it is refused as `unknown_step_type`.
    async fn published_step_types(
        &self,
        namespace: &str,
        refs: &BTreeSet<(String, i64)>,
    ) -> Result<Available, RuntimeError> {
        let mut available = Available::new();
        if refs.is_empty() {
            return Ok(available);
        }
        let mut reader = self.runtime.sql().reader().await?;
        for (id, version) in refs {
            let Some(row) = reader
                .query_row(stmt(
                    include_str!("../sql/definition-get.sql"),
                    vec![text(namespace), text(id), SqlValue::Integer(*version)],
                ))
                .await?
            else {
                continue;
            };
            if col_text(&row, "kind")? != "step_type" {
                continue;
            }
            let held = col_text(&row, "digest")?;
            let bytes = checked_definition(&row, "step_type", &held)?;
            let step_type: StepType = serde_json::from_slice(&bytes)
                .map_err(|e| RuntimeError::Internal(format!("step type {id} v{version}: {e}")))?;
            available.insert((id.clone(), *version), (step_type, held));
        }
        Ok(available)
    }

    async fn open(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let type_id = params.opt_str("type")?;
        let version = params.opt_i64("version")?;
        if version.is_some_and(|v| v < 1) {
            return Err(params.invalid("version must be 1 or more"));
        }
        let type_namespace = params.opt_str("type_namespace")?;
        // An operation opened with no type is untyped (ADR-222 A15.1); a version or a type
        // namespace means nothing without a type.
        if type_id.is_none() && (version.is_some() || type_namespace.is_some()) {
            return Err(params.invalid("version and type_namespace are given only with type"));
        }
        check_type_namespace_readable(&params, token, type_namespace.as_deref())?;
        let parent = params.opt_str("parent")?;
        let observed_at_us = params.time("observed_at")?;
        let goals = read_goals(&params)?;
        // The version in force (ADR-222 A44.6): with no version named, as_of picks the version in
        // force then; a named version no approval stands behind opens only with unapproved.
        let as_of_us = params.time("as_of")?;
        let unapproved = match params.opt_value("unapproved") {
            None => None,
            Some(Value::Bool(flag)) => Some(*flag),
            Some(_) => return Err(params.invalid("unapproved must be true or false")),
        };
        if type_id.is_none() && (as_of_us.is_some() || unapproved.is_some()) {
            return Err(params.invalid("as_of and unapproved are given only with type"));
        }
        if version.is_some() && as_of_us.is_some() {
            return Err(params.invalid(
                "as_of is given only with no version; a named version opens whatever its effective_from",
            ));
        }
        if version.is_none() && unapproved.is_some() {
            return Err(params.invalid("unapproved is given only with version"));
        }
        let namespace = token.namespace().as_str().to_owned();
        let mut read_as_of = None;
        let mut opened_unapproved = None;
        let pinned = match &type_id {
            Some(type_id) => {
                let found = self
                    .pin_type(
                        &params,
                        token,
                        type_id,
                        version,
                        type_namespace.as_deref(),
                        &namespace,
                    )
                    .await?;
                let pick = match version {
                    Some(version) => Pick::Named {
                        version,
                        unapproved: unapproved.unwrap_or(false),
                    },
                    None => {
                        // observed_at is the caller's account of when the work happened and
                        // never picks the version.
                        let at = as_of_us.unwrap_or_else(now_us);
                        read_as_of = Some(at);
                        Pick::InForceAt(at)
                    }
                };
                let chosen = self
                    .choose_version(&params, token, type_id, &found.namespace, pick)
                    .await?;
                opened_unapproved = Some(chosen.unapproved);
                if chosen.version == found.definition.version {
                    Some(found)
                } else {
                    Some(
                        self.pin_type(
                            &params,
                            token,
                            type_id,
                            Some(chosen.version),
                            Some(&found.namespace),
                            &namespace,
                        )
                        .await?,
                    )
                }
            }
            None => None,
        };
        let mut reader = self.runtime.sql().reader().await?;
        // A typed open in the namespace holding its type is refused in pin_type. Any other open
        // is refused in a namespace that publishes a definition, typed or not: a namespace that
        // publishes types holds no operation (ADR-222 A15.1, Amendment 19).
        if reader
            .query_row(stmt(
                include_str!("../sql/definition-any.sql"),
                vec![text(&namespace)],
            ))
            .await?
            .is_some()
        {
            let message = match &pinned {
                None => format!(
                    "{namespace} publishes operation definitions; open an operation with no type in another namespace"
                ),
                Some(pinned) => format!(
                    "{namespace} publishes operation definitions, and a namespace that publishes types holds no operation; open this operation of {} from {} in a namespace that publishes no types",
                    pinned.id, pinned.namespace
                ),
            };
            return Err(params.refused(Refusal::new("instance_in_type_namespace", message)));
        }
        if let Some(parent) = &parent {
            let held = reader
                .query_row(stmt(
                    include_str!("../sql/operation-get.sql"),
                    vec![text(parent)],
                ))
                .await?;
            let visible = token.visible_namespace_strs();
            match held {
                Some(row) if col_text(&row, "namespace")? == namespace => {}
                Some(row) if visible.contains(&col_text(&row, "namespace")?.as_str()) => {
                    return Err(params.refused(Refusal::new(
                        "parent_in_other_namespace",
                        format!("parent {parent} is not in {namespace}"),
                    )))
                }
                _ => return Err(RuntimeError::NotFound(format!("operation {parent}"))),
            }
        }
        drop(reader);

        let mut bindings: Vec<(String, Identity)> = Vec::new();
        if let Some(given) = params.opt_value("bindings") {
            let Some(given) = given.as_object() else {
                return Err(params.invalid("bindings must be an object"));
            };
            // An untyped operation's binding names a role in place of a slot of a type
            // (ADR-222 A15.3), and open does not take that form yet.
            let Some(pinned) = &pinned else {
                return Err(params.refused(Refusal::new(
                    "kind_not_available",
                    "bindings on an operation opened with no type are not taken by open; open it with no bindings and bind with operation.record, naming the role",
                )));
            };
            for (slot_name, value) in given {
                let Some(slot) = pinned.definition.slot(slot_name) else {
                    return Err(params.refused(Refusal::new(
                        "unknown_slot",
                        format!("{} declares no slot {slot_name}", pinned.id),
                    )));
                };
                let listed: Vec<&Value> = match value {
                    Value::Array(items) => items.iter().collect(),
                    one => vec![one],
                };
                if listed.len() > 1 && !slot.repeats {
                    return Err(params.refused(Refusal::new(
                        "slot_holds_one",
                        format!(
                            "slot {slot_name} holds one identity, {} were given",
                            listed.len()
                        ),
                    )));
                }
                let mut seen = BTreeSet::new();
                for item in listed {
                    let identity = parse_identity(&params, &format!("bindings.{slot_name}"), item)?;
                    if seen.insert(identity.identity_key()) {
                        bindings.push((slot_name.clone(), identity));
                    }
                }
            }
        }
        if let Some(pinned) = &pinned {
            let given: Vec<(&str, &Identity)> = bindings
                .iter()
                .map(|(slot, identity)| (slot.as_str(), identity))
                .collect();
            check_slot_kinds(
                &params,
                registry,
                token,
                &pinned.namespace,
                &pinned.definition,
                &given,
            )
            .await?;
        }

        // The goals are terms of the goal list of the namespace the operation is written in
        // (ADR-222 A15.1), read before the unit opens.
        let goal_list = if goals.is_empty() {
            None
        } else {
            Some(self.check_goals(&params, &namespace, &goals).await?)
        };

        let operation_id = uuid::Uuid::now_v7().to_string();
        let opened_by = token.actor().id.clone();
        let now = now_us();
        // The stated time applies to the operation and to every record given with it; the
        // operation keeps the time the store wrote it beside that.
        let opened_at_us = observed_at_us.unwrap_or(now);
        let bindings_prepared = bindings
            .iter()
            .enumerate()
            .map(|(index, (slot, identity))| {
                prepare(
                    &params,
                    Payload::Binding {
                        slot: slot.clone(),
                        identity: identity.clone(),
                        role: None,
                        qualifier: None,
                    },
                    format!("open:{slot}:{index}"),
                    observed_at_us,
                    None,
                )
            });
        // A goal's key starts otherwise than a binding's, so no slot name can take it.
        let goals_prepared = goals.iter().enumerate().map(|(index, goal)| {
            prepare(
                &params,
                Payload::Goal { goal: goal.clone() },
                format!("open-goal:{index}"),
                observed_at_us,
                None,
            )
        });
        let records: Vec<Prepared> = bindings_prepared
            .chain(goals_prepared)
            .collect::<Result<_, _>>()?;
        let verb = params.verb.clone();
        let (unit_id, unit_ns, unit_parent, unit_opened_by) = (
            operation_id.clone(),
            namespace.clone(),
            parent.clone(),
            opened_by.clone(),
        );
        let unit_pinned = pinned.as_ref().map(|pinned| {
            (
                pinned.namespace.clone(),
                pinned.id.clone(),
                pinned.definition.version,
                pinned.digest.clone(),
            )
        });
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let (def_ns, def_id, def_version, def_digest) = match &unit_pinned {
                    Some((ns, id, version, digest)) => (
                        SqlValue::Text(ns.clone()),
                        SqlValue::Text(id.clone()),
                        SqlValue::Integer(*version),
                        SqlValue::Text(digest.clone()),
                    ),
                    None => (
                        SqlValue::Null,
                        SqlValue::Null,
                        SqlValue::Null,
                        SqlValue::Null,
                    ),
                };
                writer
                    .execute(stmt(
                        include_str!("../sql/operation-insert.sql"),
                        vec![
                            text(&unit_id),
                            text(&unit_ns),
                            def_ns,
                            def_id,
                            def_version,
                            def_digest,
                            SqlValue::from_opt_text(unit_parent.as_deref()),
                            text(&unit_opened_by),
                            SqlValue::Integer(opened_at_us),
                            SqlValue::Integer(now),
                            SqlValue::from_opt_i64(opened_unapproved.map(i64::from)),
                            SqlValue::from_opt_i64(read_as_of),
                        ],
                    ))
                    .await?;
                for (index, record) in records.iter().enumerate() {
                    insert_record(
                        &mut *writer,
                        &unit_id,
                        &unit_ns,
                        index as i64 + 1,
                        record,
                        now,
                        &unit_opened_by,
                    )
                    .await?;
                }
                Ok(boxed(Value::Null))
            })
        });
        let out = self.run_unit(op).await?;
        unit_value(out, &verb)?;

        let slots: Vec<Value> = pinned
            .iter()
            .flat_map(|pinned| pinned.definition.slots.iter())
            .map(|slot| {
                let bound: Vec<&Identity> = bindings
                    .iter()
                    .filter(|(name, _)| *name == slot.name)
                    .map(|(_, identity)| identity)
                    .collect();
                json!({
                    "name": slot.name,
                    "repeats": slot.repeats,
                    "required": slot.required,
                    "bound": bound,
                })
            })
            .collect();
        let type_view = pinned.as_ref().map(|pinned| {
            json!({
                "namespace": pinned.namespace,
                "id": pinned.definition.id,
                "version": pinned.definition.version,
                "digest": pinned.digest,
            })
        });
        let mut reply = json!({
            "operation_id": operation_id,
            "namespace": namespace,
            "type": type_view,
            "parent": parent,
            "opened_by": opened_by,
            "opened_at": format_time(opened_at_us),
            "recorded_at": format_time(now),
            "opened_unapproved": opened_unapproved,
            "slots": slots,
            "goals": goals,
            "goal_list": goal_list,
        });
        if let Some(at) = read_as_of {
            reply["as_of"] = format_time(at);
        }
        Ok(reply)
    }

    /// The operation type `open` pins: found in the namespaces the call reads, or in
    /// `type_namespace` when one is named, and never in the namespace the operation is written
    /// in.
    async fn pin_type(
        &self,
        params: &Params,
        token: &NamespaceToken,
        type_id: &str,
        version: Option<i64>,
        type_namespace: Option<&str>,
        namespace: &str,
    ) -> Result<Pinned, RuntimeError> {
        let row = self
            .find_published_type(params, token, type_id, version, type_namespace)
            .await?;
        let definition_namespace = col_text(&row, "namespace")?;
        if definition_namespace == namespace {
            return Err(params.refused(Refusal::new(
                "instance_in_type_namespace",
                format!(
                    "{type_id} is published in {namespace}; open its operations from another namespace"
                ),
            )));
        }
        let type_digest = col_text(&row, "digest")?;
        let bytes = checked_definition(&row, "operation_type", &type_digest)?;
        let definition: OperationType = serde_json::from_slice(&bytes)
            .map_err(|e| RuntimeError::Internal(format!("operation type {type_id}: {e}")))?;
        Ok(Pinned {
            namespace: definition_namespace,
            id: type_id.to_owned(),
            digest: type_digest,
            definition,
        })
    }

    /// Each goal must be a term of the newest goal list of `namespace`, the namespace the
    /// operation is written in; a namespace that publishes none refuses every goal. Returns the
    /// list read, as `{namespace, version, digest}`.
    async fn check_goals(
        &self,
        params: &Params,
        namespace: &str,
        goals: &[String],
    ) -> Result<Value, RuntimeError> {
        let Some((held, list)) = newest_goal_list(&self.runtime, namespace).await? else {
            return Err(params.refused(Refusal::new(
                "unknown_goal",
                format!(
                    "goal \"{}\" is not in a goal list: {namespace} publishes none; publish one with operation.define (goal_list)",
                    goals[0]
                ),
            )));
        };
        for goal in goals {
            if list.goals.iter().any(|held| held.term == *goal) {
                continue;
            }
            let reason = match list.goals.iter().find(|held| fold(&held.term) == fold(goal)) {
                Some(held) => format!(
                    "goal \"{goal}\" is not in the goal list of {namespace} (v{}); the listed term is \"{}\"",
                    list.version, held.term
                ),
                None => format!(
                    "goal \"{goal}\" is not in the goal list of {namespace} (v{})",
                    list.version
                ),
            };
            return Err(params.refused(Refusal::new("unknown_goal", reason)));
        }
        Ok(json!({"namespace": namespace, "version": list.version, "digest": held}))
    }

    async fn bind(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation_id = params.str("operation")?;
        let slot = params.str("slot")?;
        let identity_value = params
            .opt_value("identity")
            .cloned()
            .ok_or_else(|| params.invalid("identity is required"))?;
        let identity = parse_identity(&params, "identity", &identity_value)?;
        let observed_at_us = params.time("observed_at")?;
        // An operation opened with no type binds through `record`, with the role of the
        // identity (ADR-222 A15.3); `bind` takes no role.
        let Target::Typed(loaded) = self.load_target(&operation_id, token).await? else {
            return Err(params.invalid(format!(
                "operation {operation_id} was opened with no type; bind with operation.record, a binding item that names the role of its identity"
            )));
        };
        let payload = Payload::Binding {
            slot,
            identity,
            role: None,
            qualifier: None,
        };
        let mut item = prepare(&params, payload, String::new(), observed_at_us, None)?;
        item.key = match params.opt_str("key")? {
            Some(key) => key,
            None => format!("bind:{}", item.digest),
        };
        // A binding the operation holds under this key is a retry, replayed as written (A15.9).
        let given = std::slice::from_ref(&item);
        if self.held_keys(&operation_id, given).await?.is_empty() {
            check_slot_kinds(
                &params,
                registry,
                token,
                &loaded.type_namespace,
                &loaded.definition,
                &bound(given),
            )
            .await?;
        }
        let mut out = self
            .append(&params, &operation_id, vec![item], token, None)
            .await?;
        let recorded = out["recorded"][0].take();
        Ok(json!({
            "operation_id": out["operation_id"].take(),
            "key": recorded["key"],
            "sequence": recorded["sequence"],
            "replayed": recorded["replayed"],
            "recorded_by": recorded["recorded_by"],
        }))
    }

    async fn record(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation_id = params.str("operation")?;
        let items = match params.opt_value("items") {
            Some(Value::Array(items)) if !items.is_empty() => items,
            Some(Value::Array(_)) => return Err(params.invalid("items must not be empty")),
            Some(_) => return Err(params.invalid("items must be an array")),
            None => return Err(params.invalid("items is required")),
        };
        if items.len() > MAX_RECORD_ITEMS {
            return Err(params.refused(Refusal::new(
                "too_many_items",
                format!(
                    "operation.record was given {} items; one call takes at most {MAX_RECORD_ITEMS}",
                    items.len()
                ),
            )));
        }
        let mut prepared = items
            .iter()
            .enumerate()
            .map(|(index, value)| parse_item(&params, index, value))
            .collect::<Result<Vec<_>, _>>()?;
        // The items of one call that carry a change key carry the same one (A15.3).
        let mut changes = prepared.iter().filter_map(|item| item.change.as_deref());
        if let Some(first) = changes.next() {
            if let Some(other) = changes.find(|change| *change != first) {
                return Err(params.invalid(format!(
                    "every item of one call carries the same change key, and this call gives {first:?} and {other:?}"
                )));
            }
        }
        // A typing item is recorded in a call of its own (A15.9): an item beside it would be read
        // against the operation with no type or with the type, by which side of it it fell.
        let typing = prepared
            .iter()
            .any(|item| matches!(item.payload, Payload::Typing { .. }));
        if typing && prepared.len() > 1 {
            return Err(params.refused(Refusal::new(
                "typing_not_alone",
                "a typing item is recorded alone, in a call of its own",
            )));
        }
        let target = self
            .load_target_with_scope(&operation_id, token, OperationSelection::ReadSet)
            .await?;
        // The forms pack and the lists are read in the caller's namespace, so the operation must
        // be written there before anything is read for it.
        check_write_namespace(&params, &target, token)?;
        if typing {
            let item = prepared.remove(0);
            prepared.push(match &target {
                // A typed operation takes no typing record but a retry of its own, which is read
                // from that record and not looked up (A15.9).
                Target::Typed(loaded) => retried_typing(&params, loaded, item)?,
                Target::Untyped { .. } => {
                    self.resolve_typing(&params, &target, item, token).await?
                }
            });
        }
        // An item whose key the operation holds is a retry, which the write replays or refuses
        // as a different item by its digest. It is not checked again against what the operation
        // has become since it was written, a type bound by a typing record included (A15.9).
        let held = self.held_keys(&operation_id, &prepared).await?;
        let mut retried = Vec::new();
        let mut order = Vec::new();
        let mut fresh = Vec::new();
        for (index, item) in prepared.into_iter().enumerate() {
            if held.contains(&item.key) {
                retried.push((index, item));
            } else {
                order.push(index);
                fresh.push(item);
            }
        }
        let mut prepared = fresh;
        for item in &prepared {
            match &target {
                Target::Typed(loaded) => check_item(&params, loaded, item)?,
                Target::Untyped { .. } => check_untyped_item(&params, item)?,
            }
        }
        if let Target::Typed(loaded) = &target {
            check_slot_kinds(
                &params,
                registry,
                token,
                &loaded.type_namespace,
                &loaded.definition,
                &bound(&prepared),
            )
            .await?;
        }
        let placed_at = match &target {
            Target::Typed(loaded) => self.place_acts(&params, loaded, &mut prepared).await?,
            Target::Untyped { .. } => None,
        };
        if let Target::Untyped { namespace, .. } = &target {
            self.check_untyped(&params, namespace, &prepared, registry, token)
                .await?;
        }
        let goals: Vec<String> = prepared
            .iter()
            .filter_map(|item| match &item.payload {
                Payload::Goal { goal } => Some(goal.clone()),
                _ => None,
            })
            .collect();
        if !goals.is_empty() {
            self.check_goals(&params, target.namespace(), &goals)
                .await?;
        }
        self.check_documents(&params, &target, &prepared, registry, token)
            .await?;
        let mut items: Vec<(usize, Prepared)> = order.into_iter().zip(prepared).collect();
        items.extend(retried);
        items.sort_unstable_by_key(|(index, _)| *index);
        let items = items.into_iter().map(|(_, item)| item).collect();
        self.append_to(&params, &target, items, token, placed_at)
            .await
    }

    /// The keys of `items` the operation already holds.
    async fn held_keys(
        &self,
        operation_id: &str,
        items: &[Prepared],
    ) -> Result<HashSet<String>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let mut held = HashSet::new();
        for item in items {
            let row = reader
                .query_row(stmt(
                    include_str!("../sql/record-by-key.sql"),
                    vec![text(operation_id), text(&item.key)],
                ))
                .await?;
            if row.is_some() {
                held.insert(item.key.clone());
            }
        }
        Ok(held)
    }

    /// Place each act given by act type on the steps of a typed operation (ADR-222 A3.6), reading
    /// the records written before this call. The act's bytes name the steps it was placed on,
    /// and its digest stays that of the item as submitted, so a retry of the same item matches
    /// it and replays the first placement. An act whose key the operation already holds is not
    /// placed again: the write replays it or refuses it as a different item.
    ///
    /// Returns the operation's next record sequence as read before the records placement read,
    /// when any act was placed. The write refuses the call when the operation's next sequence is
    /// another by then, since a record written in between may change the steps an act fits.
    async fn place_acts(
        &self,
        params: &Params,
        loaded: &Loaded,
        prepared: &mut [Prepared],
    ) -> Result<Option<i64>, RuntimeError> {
        if !prepared.iter().any(|item| {
            matches!(
                &item.payload,
                Payload::Act {
                    placed: Some(_),
                    ..
                }
            )
        }) {
            return Ok(None);
        }
        // Read before the records, so a record written between the two reads makes the write
        // refuse the call rather than go unseen.
        let mut reader = self.runtime.sql().reader().await?;
        let Some(SqlValue::Integer(next)) = reader
            .query_scalar(stmt(
                include_str!("../sql/next-record-sequence.sql"),
                vec![text(&loaded.operation_id)],
            ))
            .await?
        else {
            return Err(RuntimeError::Internal(format!(
                "operation {}: expected an integer record sequence",
                loaded.operation_id
            )));
        };
        drop(reader);
        // Every record the operation holds, observed later than now included: placement reads
        // what was written before this call, the replay check below matches keys, and the
        // write's stale check counts sequences, none of which a read time cuts.
        let applied = self.applied(loaded, i64::MAX, false).await?;
        let held_keys: HashSet<&str> = applied.iter().map(|record| record.key.as_str()).collect();
        // On a type that declares variants, placement reads the variant the operation's records
        // select, and the records of this call are not among them: a pin, a fact, a check
        // result, a binding or an act of the same call could select another. A type with no
        // variants places by its steps alone. An item the operation already holds was read.
        if !loaded.definition.variants.is_empty() {
            let fresh: Vec<&Prepared> = prepared
                .iter()
                .filter(|item| !held_keys.contains(item.key.as_str()))
                .collect();
            let act = fresh.iter().find(|item| {
                matches!(
                    &item.payload,
                    Payload::Act {
                        placed: Some(_),
                        ..
                    }
                )
            });
            if let Some(act) = act {
                if let Some(other) = fresh.iter().find(|item| {
                    item.key != act.key && !matches!(&item.payload, Payload::Goal { .. })
                }) {
                    return Err(params.refused(Refusal::new(
                        "act_placement_mixed",
                        format!(
                            "{}: an act given by act type is placed on the records the operation already holds, and {} declares variants those records select; {} ({}) is new in this call: record it first, then the act",
                            act.key,
                            loaded.definition.id,
                            other.key,
                            other.payload.kind()
                        ),
                    )));
                }
            }
        }
        // Keep the one-act entry point shared with other readers. A batch builds the same
        // placement snapshot once instead of replaying the complete history for every act.
        let fresh_acts = prepared
            .iter()
            .filter(|item| {
                !held_keys.contains(item.key.as_str())
                    && matches!(
                        &item.payload,
                        Payload::Act {
                            placed: Some(_),
                            ..
                        }
                    )
            })
            .count();
        let placement = if fresh_acts > 1 {
            Some(
                ActPlacement::new(&loaded.definition, &loaded.step_types, &applied).map_err(
                    |message| {
                        RuntimeError::Internal(format!(
                            "operation {}: {message}",
                            loaded.operation_id
                        ))
                    },
                )?,
            )
        } else {
            None
        };
        let mut placed_any = false;
        for item in prepared.iter_mut() {
            let Payload::Act {
                placed: Some(placed),
                ..
            } = &item.payload
            else {
                continue;
            };
            if held_keys.contains(item.key.as_str()) {
                continue;
            }
            let done_by = match (&placed.by, &placed.role) {
                (Some(by), _) => format!("by slot {by}"),
                (None, Some(role)) => format!("by role {role}"),
                (None, None) => String::new(),
            };
            let on = match &placement {
                Some(placement) => placement.place(placed),
                None => place_act(&loaded.definition, &loaded.step_types, &applied, placed)
                    .map_err(|message| {
                        RuntimeError::Internal(format!(
                            "operation {}: {message}",
                            loaded.operation_id
                        ))
                    })?,
            };
            let on = match on {
                Placement::On(on) => on,
                Placement::Ambiguous(candidates) => {
                    return Err(params.refused(Refusal::new(
                        "act_ambiguous",
                        format!(
                            "{}: act type {} {done_by} fits steps {} of {}, and each is asked only when an activate rule fires; record the act by step",
                            item.key,
                            placed.act_type,
                            candidates.join(", "),
                            loaded.definition.id
                        ),
                    )))
                }
                Placement::Unplaced => {
                    return Err(params.refused(Refusal::new(
                        "act_unplaced",
                        format!(
                            "{}: no step of {} asked now has act type {} {done_by}",
                            item.key, loaded.definition.id, placed.act_type
                        ),
                    )))
                }
            };
            let mut payload = item.payload.clone();
            if let Payload::Act { steps, .. } = &mut payload {
                *steps = on;
            }
            let submitted = item.digest.clone();
            let mut placed_item = prepare(
                params,
                payload,
                item.key.clone(),
                item.observed_at_us,
                item.change.clone(),
            )?;
            placed_item.digest = submitted;
            // Each placed step must take the act as an act naming it would be taken.
            check_item(params, loaded, &placed_item)?;
            *item = placed_item;
            placed_any = true;
        }
        Ok(placed_any.then_some(next))
    }

    /// Read the items of an operation opened with no type against the forms pack's roles and
    /// kinds and the word list of `namespace`, the namespace the operation is written in
    /// (ADR-222 A15.3). Each is read once.
    async fn check_untyped(
        &self,
        params: &Params,
        namespace: &str,
        items: &[Prepared],
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<(), RuntimeError> {
        // A binding names the role and kind of its identity; an act given by role names that
        // role, and the kind of the identity it names.
        let bindings: Vec<(&str, Option<&str>, Option<&str>)> = items
            .iter()
            .filter_map(|item| match &item.payload {
                Payload::Binding {
                    identity,
                    role: Some(role),
                    ..
                } => Some((
                    item.key.as_str(),
                    Some(role.as_str()),
                    Some(identity.kind.as_str()),
                )),
                Payload::Act {
                    identity, placed, ..
                } => Some((
                    item.key.as_str(),
                    placed.as_ref().and_then(|placed| placed.role.as_deref()),
                    identity.as_ref().map(|identity| identity.kind.as_str()),
                )),
                _ => None,
            })
            .filter(|(_, role, kind)| role.is_some() || kind.is_some())
            .collect();
        if !bindings.is_empty() {
            let terms =
                Terms::from_reply(&forms_read(registry, token, "forms.terms", json!({})).await?);
            for (key, role, kind) in bindings {
                if let Some(role) = role.filter(|role| !terms.knows("role", role)) {
                    return Err(params.refused(Refusal::new(
                        "unknown_role",
                        format!(
                            "{key}: \"{role}\" is not a role of {namespace} by name or alias; load it with forms.load"
                        ),
                    )));
                }
                if let Some(kind) = kind.filter(|kind| !terms.knows("kind", kind)) {
                    return Err(params.refused(Refusal::new(
                        "unknown_kind",
                        format!(
                            "{key}: \"{kind}\" is not a kind of {namespace} by name or alias; load it with forms.load"
                        ),
                    )));
                }
            }
        }
        let observations: Vec<(&str, &str, bool)> = items
            .iter()
            .filter_map(|item| match &item.payload {
                Payload::Observation { word, about, .. } => {
                    Some((item.key.as_str(), word.as_str(), about.is_some()))
                }
                _ => None,
            })
            .collect();
        let Some(&(first_key, first_word, _)) = observations.first() else {
            return Ok(());
        };
        let Some((_, list)) = newest_word_list(&self.runtime, namespace).await? else {
            return Err(params.refused(Refusal::new(
                "unknown_word",
                format!(
                    "{first_key}: word \"{first_word}\" is not in a word list: {namespace} publishes none; publish one with operation.define (word_list)"
                ),
            )));
        };
        for (key, word, about) in observations {
            let Some(held) = list.words.iter().find(|held| held.word == word) else {
                let reason = match list.words.iter().find(|held| fold(&held.word) == fold(word)) {
                    Some(held) => format!(
                        "{key}: word \"{word}\" is not in the word list of {namespace} (v{}); the listed word is \"{}\"",
                        list.version, held.word
                    ),
                    None => format!(
                        "{key}: word \"{word}\" is not in the word list of {namespace} (v{})",
                        list.version
                    ),
                };
                return Err(params.refused(Refusal::new("unknown_word", reason)));
            };
            if about && held.means != WordMeans::SentBack {
                let means = match held.means {
                    WordMeans::Reached => "reached",
                    WordMeans::Abandoned => "abandoned",
                    WordMeans::SentBack => "sent_back",
                    WordMeans::Nothing => "none",
                };
                return Err(params.invalid(format!(
                    "{key}: about is taken only with a word that means sent_back, and \"{word}\" means {means} in the word list of {namespace}"
                )));
            }
        }
        Ok(())
    }

    /// Refuse a `document` item whose type the forms pack has not loaded where the operation's
    /// type is published (ADR-222 A8.2), or, for an operation opened with no type, where the
    /// operation is written (A15.3), before anything is written. Each type is read once.
    async fn check_documents(
        &self,
        params: &Params,
        target: &Target,
        items: &[Prepared],
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<(), RuntimeError> {
        let mut named: BTreeMap<&str, &str> = BTreeMap::new();
        // The documents that name their form: (type, caller key, form, revision).
        let mut on_form: Vec<(&str, &str, &str, Option<&str>)> = Vec::new();
        for item in items {
            // An act on an operation opened with no type may name the type of the document it
            // was done on, read as a document record's type is (A15.3).
            if let Payload::Act {
                document_type: Some(document_type),
                ..
            } = &item.payload
            {
                named
                    .entry(document_type.as_str())
                    .or_insert(item.key.as_str());
            }
            if let Payload::Document {
                document_type,
                form,
                revision,
                ..
            } = &item.payload
            {
                named
                    .entry(document_type.as_str())
                    .or_insert(item.key.as_str());
                if let Some(form) = form {
                    on_form.push((
                        document_type.as_str(),
                        item.key.as_str(),
                        form.as_str(),
                        revision.as_deref(),
                    ));
                }
            }
        }
        if named.is_empty() {
            return Ok(());
        }
        let read_in = match target {
            Target::Typed(loaded) => Some(loaded.type_namespace.as_str()),
            Target::Untyped { .. } => None,
        };
        for (document_type, key) in named {
            if let Some(reply) = document_type_node(registry, token, read_in, document_type).await?
            {
                // A document that names its form names one the type contains, at the revision
                // it gives (ADR-222 A15.3).
                let held: Vec<(&str, &str)> = reply["node"]["forms"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|cited| {
                        Some((cited["form_id"].as_str()?, cited["revision"].as_str()?))
                    })
                    .collect();
                for (_, item_key, form, revision) in on_form
                    .iter()
                    .filter(|(named_type, ..)| *named_type == document_type)
                {
                    if held.iter().any(|(form_id, held_revision)| {
                        form_id == form
                            && revision.is_none_or(|revision| revision == *held_revision)
                    }) {
                        continue;
                    }
                    let named_form = match revision {
                        Some(revision) => format!("revision {revision} of form {form}"),
                        None => format!("form {form}"),
                    };
                    let contained = held
                        .iter()
                        .map(|(form_id, held_revision)| format!("{form_id} ({held_revision})"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(params.refused(Refusal::new(
                        "form_not_in_type",
                        format!(
                            "{item_key}: document type \"{document_type}\" contains no {named_form}; it contains {contained}"
                        ),
                    )));
                }
                continue;
            }
            let reason = match target {
                Target::Typed(loaded) => format!(
                    "{key}: document type \"{document_type}\" is not loaded in the forms pack of {}, where {} is published; load it with forms.load",
                    loaded.type_namespace, loaded.definition.id
                ),
                Target::Untyped {
                    operation_id,
                    namespace,
                } => format!(
                    "{key}: document type \"{document_type}\" is not loaded in the forms pack of {namespace}, where operation {operation_id} is written; load it with forms.load"
                ),
            };
            return Err(params.refused(Refusal::new("unknown_document_type", reason)));
        }
        Ok(())
    }

    /// The operation, read for a verb that reads an operation of a published type only.
    #[cfg(test)]
    async fn load(
        &self,
        operation_id: &str,
        token: &NamespaceToken,
    ) -> Result<Loaded, RuntimeError> {
        match self.load_target(operation_id, token).await? {
            Target::Typed(loaded) => Ok(*loaded),
            Target::Untyped { .. } => Err(RuntimeError::InvalidInput(format!(
                "operation {operation_id} was opened with no type, and this verb reads an operation of a published type only; use operation.trace or operation.traces to read its records"
            ))),
        }
    }

    /// The operation with its pinned type, or the operation opened with no type.
    async fn load_target(
        &self,
        operation_id: &str,
        token: &NamespaceToken,
    ) -> Result<Target, RuntimeError> {
        self.load_target_with_scope(operation_id, token, OperationSelection::Named)
            .await
    }

    async fn load_target_with_scope(
        &self,
        operation_id: &str,
        token: &NamespaceToken,
        selection: OperationSelection,
    ) -> Result<Target, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let not_found = || RuntimeError::NotFound(format!("operation {operation_id}"));
        let Some(row) = reader
            .query_row(stmt(
                include_str!("../sql/operation-get.sql"),
                vec![text(operation_id)],
            ))
            .await?
        else {
            return Err(not_found());
        };
        let namespace = col_text(&row, "namespace")?;
        let visible = selection.namespaces(token);
        if !visible.contains(&namespace.as_str()) {
            return Err(not_found());
        }
        let (type_namespace, type_id, type_version, type_digest, typed_by) = match (
            col_opt_text(&row, "definition_namespace")?,
            col_opt_text(&row, "definition_id")?,
            col_opt_i64(&row, "definition_version")?,
            col_opt_text(&row, "definition_digest")?,
        ) {
            (Some(type_namespace), Some(type_id), Some(type_version), Some(type_digest)) => {
                (type_namespace, type_id, type_version, type_digest, None)
            }
            // An operation opened with no type takes the version its typing record names, from
            // that record on (A15.9). The operation row is never changed.
            _ => {
                let typing = reader
                    .query_all(stmt(
                        include_str!("../sql/typing-for-operation.sql"),
                        vec![text(operation_id)],
                    ))
                    .await?;
                let Some(held) = typing.first() else {
                    return Ok(Target::Untyped {
                        operation_id: col_text(&row, "operation_id")?,
                        namespace,
                    });
                };
                if typing.len() > 1 {
                    return Err(RuntimeError::Internal(format!(
                        "operation {operation_id} holds more than one typing record"
                    )));
                }
                let payload: Payload = serde_json::from_slice(&col_bytes(held, "payload_bytes")?)
                    .map_err(|e| {
                    RuntimeError::Internal(format!("operation {operation_id}: typing record: {e}"))
                })?;
                let Payload::Typing {
                    namespace: type_namespace,
                    type_id,
                    version,
                    digest,
                } = payload
                else {
                    return Err(RuntimeError::Internal(format!(
                        "operation {operation_id}: a typing record holds a {} payload",
                        payload.kind()
                    )));
                };
                let typed_by = TypedBy {
                    sequence: col_i64(held, "sequence")?,
                    key: col_text(held, "caller_key")?,
                };
                (type_namespace, type_id, version, digest, Some(typed_by))
            }
        };
        if !token
            .visible_namespace_strs()
            .contains(&type_namespace.as_str())
        {
            return Err(RuntimeError::InvalidInput(
                Refusal::new(
                    "definition_missing",
                    format!(
                        "operation {operation_id}: pinned definition is not available in the namespaces this call reads"
                    ),
                )
                .to_string(),
            ));
        }
        let get = |id: &str, version: i64| {
            stmt(
                include_str!("../sql/definition-get.sql"),
                vec![text(&type_namespace), text(id), SqlValue::Integer(version)],
            )
        };
        let Some(type_row) = reader.query_row(get(&type_id, type_version)).await? else {
            return Err(RuntimeError::Internal(format!(
                "operation {operation_id}: pinned type {type_id} v{type_version} is missing"
            )));
        };
        let bytes = checked_definition(&type_row, "operation_type", &type_digest)?;
        let definition: OperationType = serde_json::from_slice(&bytes)
            .map_err(|e| RuntimeError::Internal(format!("operation type {type_id}: {e}")))?;
        let mut step_types = HashMap::new();
        for step in &definition.steps {
            let pinned = &step.step_type;
            let Some(step_row) = reader.query_row(get(&pinned.id, pinned.version)).await? else {
                return Err(RuntimeError::Internal(format!(
                    "operation {operation_id}: pinned step type {} v{} is missing",
                    pinned.id, pinned.version
                )));
            };
            let bytes = checked_definition(&step_row, "step_type", &pinned.digest)?;
            let step_type: StepType = serde_json::from_slice(&bytes)
                .map_err(|e| RuntimeError::Internal(format!("step type {}: {e}", pinned.id)))?;
            step_types.insert(step.name.clone(), step_type);
        }
        Ok(Target::Typed(Box::new(Loaded {
            operation_id: col_text(&row, "operation_id")?,
            namespace,
            opened_by: col_text(&row, "opened_by")?,
            opened_at_us: col_i64(&row, "opened_at_us")?,
            recorded_at_us: col_opt_i64(&row, "recorded_at_us")?,
            parent: col_opt_text(&row, "parent_operation_id")?,
            type_namespace,
            type_digest,
            definition,
            step_types,
            typed_by,
        })))
    }

    async fn append(
        &self,
        params: &Params,
        operation_id: &str,
        items: Vec<Prepared>,
        token: &NamespaceToken,
        placed_at: Option<i64>,
    ) -> Result<Value, RuntimeError> {
        let target = self.load_target(operation_id, token).await?;
        check_write_namespace(params, &target, token)?;
        for item in &items {
            match &target {
                Target::Typed(loaded) => check_item(params, loaded, item)?,
                Target::Untyped { .. } => check_untyped_item(params, item)?,
            }
        }
        self.append_to(params, &target, items, token, placed_at)
            .await
    }

    /// Write `items`, checked against `target`, in one unit. An operation read with no type may
    /// be typed by a typing record before the unit opens: the unit then refuses a fresh item,
    /// since it was checked as an item of an operation with no type (A15.9).
    async fn append_to(
        &self,
        params: &Params,
        target: &Target,
        items: Vec<Prepared>,
        token: &NamespaceToken,
        placed_at: Option<i64>,
    ) -> Result<Value, RuntimeError> {
        let namespace = token.namespace().as_str().to_owned();
        let mut keys = BTreeSet::new();
        for item in &items {
            if !keys.insert(item.key.clone()) {
                return Err(params.refused(Refusal::new(
                    "duplicate_key",
                    format!("key {} appears twice in one request", item.key),
                )));
            }
        }
        // An operation opened with no type has no declared slots, steps or facts: a slot named
        // by the caller holds any number of identities (ADR-222 A15.3).
        let typed = matches!(target, Target::Typed(_));
        let (slots, act_slots, required, facts, type_id) = match target {
            Target::Typed(loaded) => (
                loaded
                    .definition
                    .slots
                    .iter()
                    .map(|slot| (slot.name.clone(), slot.repeats))
                    .collect::<HashMap<String, bool>>(),
                loaded
                    .step_types
                    .iter()
                    .map(|(name, step_type)| (name.clone(), step_type.by.clone()))
                    .collect::<HashMap<String, String>>(),
                loaded
                    .definition
                    .slots
                    .iter()
                    .filter(|slot| slot.required)
                    .map(|slot| slot.name.clone())
                    .collect::<BTreeSet<String>>(),
                loaded.definition.facts.clone(),
                loaded.definition.id.clone(),
            ),
            Target::Untyped { .. } => (
                HashMap::new(),
                HashMap::new(),
                BTreeSet::new(),
                None,
                String::new(),
            ),
        };
        let verb = params.verb.clone();
        let unit_verb = verb.clone();
        let unit_id = target.operation_id().to_owned();
        let recorded_by = token.actor().id.clone();
        let now = now_us();
        // On an operation typed by a typing record, a binding written before it is read on the
        // version's slot that carries its role (A15.9).
        let retyped = EarlierBindings::of(target);
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let rows = writer
                    .query_all(stmt(
                        include_str!("../sql/bindings-for-append.sql"),
                        vec![text(&unit_id)],
                    ))
                    .await?;
                let mut bound: HashMap<String, Vec<IdentityKey>> = HashMap::new();
                let mut earlier = Vec::new();
                let mut later = Vec::new();
                for row in rows {
                    let payload: Payload =
                        serde_json::from_slice(&col_bytes(&row, "payload_bytes")?)
                            .map_err(|e| corrupt(format!("record payload: {e}")))?;
                    let sequence = col_i64(&row, "sequence")?;
                    match &retyped {
                        Some(retyped) if retyped.before(sequence) => earlier.push(Applied {
                            sequence,
                            observed_us: 0,
                            key: String::new(),
                            recorded_by: None,
                            payload,
                        }),
                        _ => later.push(payload),
                    }
                }
                let earlier = retyped
                    .as_ref()
                    .map(|retyped| retyped.slots(earlier))
                    .unwrap_or_default();
                for (slot, reference) in earlier {
                    bound.entry(slot).or_default().push(reference);
                }
                for payload in later {
                    if let Payload::Binding { slot, identity, .. } = payload {
                        bound.entry(slot).or_default().push(identity.identity_key());
                    }
                }
                let Some(SqlValue::Integer(mut next)) = writer
                    .query_scalar(stmt(
                        include_str!("../sql/next-record-sequence.sql"),
                        vec![text(&unit_id)],
                    ))
                    .await?
                else {
                    return Err(corrupt("expected an integer record sequence"));
                };
                // Acts given by act type were placed on the records read before this unit
                // opened; a record written since may change the steps they fit (A3.6).
                if placed_at.is_some_and(|read| read != next) {
                    return Err(refuse(
                        &unit_verb,
                        Refusal::new(
                            "act_placement_stale",
                            format!("operation {unit_id} gained records after this call placed its acts by act type, so nothing was written; make the call again to place them on what it holds now"),
                        ),
                    ));
                }
                let mut recorded = Vec::with_capacity(items.len());
                let mut typed_since: Option<bool> = None;
                for item in &items {
                    let held = writer
                        .query_row(stmt(
                            include_str!("../sql/record-by-key.sql"),
                            vec![text(&unit_id), text(&item.key)],
                        ))
                        .await?;
                    if let Some(row) = held {
                        if col_text(&row, "payload_digest")? != item.digest {
                            return Err(refuse(
                                &unit_verb,
                                Refusal::new(
                                    "caller_key_conflict",
                                    format!("key {} already records a different item", item.key),
                                ),
                            ));
                        }
                        // A replay keeps the actor of the first write, null for a row written
                        // before actors were kept (A11.1), and an act given by act type names
                        // the steps it was placed on then (A3.6).
                        let mut replay = json!({
                            "key": item.key,
                            "sequence": col_i64(&row, "sequence")?,
                            "replayed": true,
                            "recorded_by": col_opt_text(&row, "recorded_by")?,
                        });
                        if matches!(
                            item.payload,
                            Payload::Act {
                                placed: Some(_),
                                ..
                            }
                        ) {
                            let first: Payload =
                                serde_json::from_slice(&col_bytes(&row, "payload_bytes")?)
                                    .map_err(|e| corrupt(format!("record payload: {e}")))?;
                            if let Payload::Act { steps, .. } = first {
                                if !steps.is_empty() {
                                    replay["steps"] = json!(steps);
                                }
                            }
                        }
                        recorded.push(replay);
                        continue;
                    }
                    // A typing record written since the call read the operation with no type
                    // types it from that record on; an item checked without the type is not
                    // written after it. A typing item is refused by its own arm below.
                    if !typed && !matches!(item.payload, Payload::Typing { .. }) {
                        let since = match typed_since {
                            Some(since) => since,
                            None => {
                                let held = writer
                                    .query_all(stmt(
                                        include_str!("../sql/typing-for-operation.sql"),
                                        vec![text(&unit_id)],
                                    ))
                                    .await?;
                                *typed_since.insert(!held.is_empty())
                            }
                        };
                        if since {
                            return Err(refuse(
                                &unit_verb,
                                Refusal::new(
                                    "operation_typed",
                                    format!("operation {unit_id} was typed by a typing record after this call read it with no type, so nothing was written; make the call again to record against the type"),
                                ),
                            ));
                        }
                    }
                    match &item.payload {
                        Payload::Binding { slot, identity, .. } => {
                            let reference = identity.identity_key();
                            let held = bound.entry(slot.clone()).or_default();
                            if held.contains(&reference) {
                                return Err(refuse(
                                    &unit_verb,
                                    Refusal::new(
                                        "identity_already_bound",
                                        format!("{reference} is already bound to slot {slot}"),
                                    ),
                                ));
                            }
                            if typed
                                && !slots.get(slot).copied().unwrap_or(false)
                                && !held.is_empty()
                            {
                                return Err(refuse(
                                    &unit_verb,
                                    Refusal::new(
                                        "slot_holds_one",
                                        format!("slot {slot} already holds {}", held[0]),
                                    ),
                                ));
                            }
                            held.push(reference);
                        }
                        Payload::Act {
                            identity,
                            placed,
                            document,
                            ..
                        } if !typed => {
                            // An act on an operation opened with no type is done by a slot bound
                            // on it, by the identity it names when it names one, and on a
                            // document record of it (A15.3).
                            if let Some(Placed { by: Some(by), .. }) = placed {
                                let held = bound.get(by).map_or(&[][..], Vec::as_slice);
                                if held.is_empty() {
                                    return Err(refuse(
                                        &unit_verb,
                                        Refusal::new(
                                            "act_slot_unbound",
                                            format!("{}: by names slot {by}, which nobody is bound to on operation {unit_id}", item.key),
                                        ),
                                    ));
                                }
                                if let Some(identity) = identity {
                                    let reference = identity.identity_key();
                                    if !held.contains(&reference) {
                                        return Err(refuse(
                                            &unit_verb,
                                            Refusal::new(
                                                "act_identity_unbound",
                                                format!("{reference} is not bound to slot {by}, which the act of {} names", item.key),
                                            ),
                                        ));
                                    }
                                }
                            }
                            if let Some(document) = document {
                                let kind = match writer
                                    .query_row(stmt(
                                        include_str!("../sql/record-by-key.sql"),
                                        vec![text(&unit_id), text(document)],
                                    ))
                                    .await?
                                {
                                    Some(row) => Some(col_text(&row, "kind")?),
                                    None => None,
                                };
                                if kind.as_deref() != Some("document") {
                                    return Err(refuse(
                                        &unit_verb,
                                        Refusal::new(
                                            "unknown_record",
                                            format!(
                                                "{}: document names {document}, which is no document record of operation {unit_id}",
                                                item.key
                                            ),
                                        ),
                                    ));
                                }
                            }
                        }
                        Payload::Act { identity, .. } => {
                            // An act placed on several steps is checked against each (A3.6).
                            for step in item.payload.act_steps() {
                                let by = act_slots.get(step).cloned().unwrap_or_default();
                                let held = bound.get(&by).map_or(&[][..], Vec::as_slice);
                                // A step asked of a required slot waits for that slot to be
                                // bound, so its act waits too. A binding earlier in this call
                                // counts.
                                if held.is_empty() && required.contains(&by) {
                                    return Err(refuse(
                                        &unit_verb,
                                        Refusal::new(
                                            "act_slot_unbound",
                                            format!("{}: step {step} is asked of slot {by}, which nobody is bound to yet", item.key),
                                        ),
                                    ));
                                }
                                if let Some(identity) = identity {
                                    let reference = identity.identity_key();
                                    // A repeating slot is asked of each identity bound there; a
                                    // slot of one identity is asked of the identity bound there,
                                    // once one is.
                                    let repeats = slots.get(&by).copied().unwrap_or(false);
                                    if (repeats || !held.is_empty()) && !held.contains(&reference) {
                                        return Err(refuse(
                                            &unit_verb,
                                            Refusal::new(
                                                "act_identity_unbound",
                                                format!("{reference} is not bound to slot {by}, which step {step} is asked of"),
                                            ),
                                        ));
                                    }
                                }
                            }
                        }
                        Payload::Fact {
                            field,
                            value,
                            identity: Some(identity),
                        } => {
                            if let Some(facts) = &facts {
                                let reference = identity.identity_key();
                                let matched: Vec<&FactField> = facts
                                    .iter()
                                    .filter(|fact| {
                                        fact.field == *field
                                            && fact.slot.as_ref().is_some_and(|slot| {
                                                bound
                                                    .get(slot)
                                                    .is_some_and(|held| held.contains(&reference))
                                            })
                                    })
                                    .collect();
                                if matched.is_empty() {
                                    return Err(refuse(
                                        &unit_verb,
                                        Refusal::new(
                                            "unknown_fact_field",
                                            format!(
                                                "{}: {reference} is not bound to a slot {type_id} declares {field} about; it declares it about {}",
                                                item.key,
                                                declared_subjects(facts, field)
                                            ),
                                        ),
                                    ));
                                }
                                for fact in matched {
                                    fact.check_value(&item.key, value)
                                        .map_err(|refusal| refuse(&unit_verb, refusal))?;
                                }
                            }
                        }
                        // An observation sends back act or document records of this operation,
                        // written before it or earlier in this call (A15.3).
                        Payload::Observation {
                            about: Some(about), ..
                        } => {
                            for named in about {
                                let kind = match writer
                                    .query_row(stmt(
                                        include_str!("../sql/record-by-key.sql"),
                                        vec![text(&unit_id), text(named)],
                                    ))
                                    .await?
                                {
                                    Some(row) => Some(col_text(&row, "kind")?),
                                    None => None,
                                };
                                if !matches!(kind.as_deref(), Some("act" | "document")) {
                                    return Err(refuse(
                                        &unit_verb,
                                        Refusal::new(
                                            "unknown_record",
                                            format!(
                                                "{}: about names {named}, which is no act or document record of operation {unit_id}",
                                                item.key
                                            ),
                                        ),
                                    ));
                                }
                            }
                        }
                        // An operation holds one typing record (A15.9); one written since this
                        // call read the operation refuses this one.
                        Payload::Typing { .. } => {
                            let held = writer
                                .query_all(stmt(
                                    include_str!("../sql/typing-for-operation.sql"),
                                    vec![text(&unit_id)],
                                ))
                                .await?;
                            if !held.is_empty() {
                                return Err(refuse(
                                    &unit_verb,
                                    Refusal::new(
                                        "operation_typed",
                                        format!("operation {unit_id} is already typed by another typing record, so {} was not written", item.key),
                                    ),
                                ));
                            }
                        }
                        Payload::Fact { .. }
                        | Payload::Variant { .. }
                        | Payload::Observation { .. }
                        | Payload::Document { .. }
                        | Payload::Goal { .. } => {}
                    }
                    insert_record(
                        &mut *writer,
                        &unit_id,
                        &namespace,
                        next,
                        item,
                        now,
                        &recorded_by,
                    )
                    .await?;
                    let mut entry = json!({
                        "key": item.key,
                        "sequence": next,
                        "replayed": false,
                        "recorded_by": recorded_by,
                    });
                    // An act given by act type names the steps it was placed on (A3.6).
                    if let Payload::Act {
                        placed: Some(_),
                        steps,
                        ..
                    } = &item.payload
                    {
                        if !steps.is_empty() {
                            entry["steps"] = json!(steps);
                        }
                    }
                    recorded.push(entry);
                    next += 1;
                }
                Ok(boxed(
                    json!({"operation_id": unit_id, "recorded": recorded}),
                ))
            })
        });
        let out = self.run_unit(op).await?;
        unit_value(out, &verb)
    }

    async fn frontier(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation_id = params.str("operation")?;
        let as_of = params.time("as_of")?;
        let (basis, by_recorded) = read_basis(&params)?;
        let group_by = match params.opt_str("group_by")?.as_deref() {
            None | Some("supplier") => GroupBy::Supplier,
            Some("by") => GroupBy::By,
            Some("via") => GroupBy::Via,
            Some(other) => {
                return Err(params.invalid(format!(
                    "group_by must be supplier, by or via, got {other:?}"
                )))
            }
        };
        let loaded = match self.load_target(&operation_id, token).await? {
            Target::Typed(loaded) => {
                if params.opt_value("forms").is_some() {
                    return Err(params
                        .invalid("forms is only accepted for an operation opened with no type"));
                }
                *loaded
            }
            Target::Untyped {
                operation_id,
                namespace,
            } => {
                return self
                    .frontier_untyped(untyped_frontier::UntypedFrontierContext {
                        params: &params,
                        operation: &operation_id,
                        namespace: &namespace,
                        as_of,
                        basis: &basis,
                        by_recorded,
                        group_by,
                        registry,
                        token,
                    })
                    .await;
            }
        };
        let as_of_us = as_of.unwrap_or_else(now_us);
        let applied = self.applied(&loaded, as_of_us, by_recorded).await?;
        // The forms pack is read for requiring lines only when a step that names a document
        // type is still open (ADR-222 A8.3).
        let sought_types = document_types_sought(&loaded.definition, &loaded.step_types, &applied)
            .map_err(|message| {
                RuntimeError::Internal(format!("operation {operation_id}: {message}"))
            })?;
        // A type whose documents name their form is read through that form alone (A15.3).
        let named_forms = forms_named(&applied);
        let (mut requiring, mut requiring_read, forms_of) = read_requiring(
            &params,
            registry,
            token,
            &loaded.type_namespace,
            &loaded.definition.id,
            &sought_types,
            &named_forms,
        )
        .await?;
        // Each form of those document types is checked once with the operation's facts, and
        // its reply decides which of its lines are asked (ADR-222 A12.1).
        let (checks, checked) = self
            .check_forms(&loaded, &applied, &forms_of, registry, token)
            .await?;
        requiring.checks = checks;
        requiring_read.extend(checked);
        let evaluate_with = |places: &Places| {
            evaluate(
                &loaded.definition,
                &loaded.step_types,
                places,
                &requiring,
                &applied,
                &loaded.opened_by,
                group_by,
                as_of_us,
            )
            .map_err(|message| {
                RuntimeError::Internal(format!("operation {operation_id}: {message}"))
            })
        };
        // The forms pack is read only for the inputs the records leave missing. With none
        // missing nothing is read, and the view evaluated without places is the answer.
        let unplaced = evaluate_with(&Places::new())?;
        let missing = missing_sought(&unplaced);
        let (places, source_order, form_revisions) = self
            .read_places(&loaded, missing, &named_forms, registry, token)
            .await?;
        let mut view = if places.is_empty() {
            unplaced
        } else {
            evaluate_with(&places)?
        };
        let mut read: BTreeSet<(String, Option<String>)> = form_revisions
            .iter()
            .filter_map(|row| {
                Some((
                    row["form"].as_str()?.to_owned(),
                    row["revision"].as_str().map(str::to_owned),
                ))
            })
            .collect();
        read.extend(
            requiring_read
                .into_iter()
                .map(|(form, revision)| (form, Some(revision))),
        );
        let form_revisions: Vec<Value> = read
            .into_iter()
            .map(|(form, revision)| json!({"form": form, "revision": revision}))
            .collect();
        if let Value::Object(map) = &mut view {
            map.insert("operation_id".to_owned(), json!(loaded.operation_id));
            map.insert("namespace".to_owned(), json!(loaded.namespace));
            map.insert("type".to_owned(), loaded.type_view());
            map.insert("parent".to_owned(), json!(loaded.parent));
            map.insert("opened_by".to_owned(), json!(loaded.opened_by));
            map.insert("opened_at".to_owned(), format_time(loaded.opened_at_us));
            map.insert(
                "recorded_at".to_owned(),
                loaded
                    .recorded_at_us
                    .map(format_time)
                    .unwrap_or(Value::Null),
            );
            map.insert(
                "as_of".to_owned(),
                as_of.map(format_time).unwrap_or(Value::Null),
            );
            map.insert("basis".to_owned(), json!(basis));
            map.insert("records_applied".to_owned(), json!(applied.len()));
            map.insert("source_order".to_owned(), source_order);
            map.insert("form_revisions".to_owned(), json!(form_revisions));
        }
        Ok(view)
    }

    /// The findings of one operation's records as of a time (ADR-222 A7.2, A32.6).
    async fn check(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation_id = params.str("operation")?;
        let as_of = params.time("as_of")?;
        let (basis, by_recorded) = read_basis(&params)?;
        let loaded = match self.load_target(&operation_id, token).await? {
            Target::Typed(loaded) => *loaded,
            Target::Untyped {
                operation_id,
                namespace,
            } => {
                let applied = self
                    .applied_for_id(&operation_id, as_of.unwrap_or_else(now_us), by_recorded)
                    .await?;
                let mut findings = Vec::new();
                for record in &applied {
                    if let Payload::Fact { field, .. } = &record.payload {
                        let reply =
                            forms_reads::untyped_field_lines(registry, token, &namespace, field)
                                .await?;
                        validate_check_field(&reply, field, &namespace)?;
                        if reply.is_null() {
                            findings.push(json!({
                                "kind": "field_not_loaded",
                                "field": field,
                                "fact": {
                                    "key": record.key,
                                    "sequence": record.sequence,
                                    "observed_at": format_time(record.observed_us),
                                    "recorded_by": record.recorded_by,
                                },
                            }));
                        }
                    }
                }
                return Ok(json!({
                    "operation_id": operation_id,
                    "namespace": namespace,
                    "type": null,
                    "as_of": as_of.map(format_time).unwrap_or(Value::Null),
                    "basis": basis,
                    "records_applied": applied.len(),
                    "findings": findings,
                    "type_checks": "not_assessed",
                }));
            }
        };
        let applied = self
            .applied(&loaded, as_of.unwrap_or_else(now_us), by_recorded)
            .await?;
        let findings = check_operation(&loaded.definition, &loaded.step_types, &applied, &basis)
            .map_err(|message| {
                RuntimeError::Internal(format!("operation {operation_id}: {message}"))
            })?;
        Ok(json!({
            "operation_id": loaded.operation_id,
            "namespace": loaded.namespace,
            "type": loaded.type_view(),
            "as_of": as_of.map(format_time).unwrap_or(Value::Null),
            "basis": basis,
            "records_applied": applied.len(),
            "findings": findings,
        }))
    }

    /// An operation's records cut to `as_of` and in section 9's order: observed time and then
    /// sequence, or sequence alone when `by_recorded`. A read that names no as-of time is cut
    /// at the time of the read, so a record observed later is not applied yet.
    async fn applied(
        &self,
        loaded: &Loaded,
        as_of: i64,
        by_recorded: bool,
    ) -> Result<Vec<Applied>, RuntimeError> {
        let records = self
            .applied_for_id(&loaded.operation_id, as_of, by_recorded)
            .await?;
        // An operation typed by a typing record reads its earlier records on the bound version
        // (A15.9).
        typed_view(loaded, records).map_err(|message| {
            RuntimeError::Internal(format!("operation {}: {message}", loaded.operation_id))
        })
    }

    async fn applied_for_id(
        &self,
        operation_id: &str,
        as_of: i64,
        by_recorded: bool,
    ) -> Result<Vec<Applied>, RuntimeError> {
        let records = self
            .records_for_id(operation_id, as_of, by_recorded, false)
            .await?;
        Ok(records.into_iter().map(|(record, _)| record).collect())
    }
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pack_budget_tests.rs"]
mod budget_tests;
