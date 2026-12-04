use std::any::Any;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use async_trait::async_trait;
use serde_json::{json, Map, Value};

use khive_runtime::{
    KhiveRuntime, NamespaceToken, PackRuntime, RequestIdentity, RuntimeError, VerbRegistry,
};
use khive_storage::{
    AtomicUnitOp, SqlRow, SqlStatement, SqlValue, SqlWriter, StorageCapability, StorageError,
    StorageResult,
};
use khive_types::{
    HandlerDef, IdResolutionMode, Pack, PackSchemaPlan, ParamDef, VerbCategory, Visibility,
};

use crate::definition::{
    compile_document, declared_subjects, digest, fold, named_fields, step_type_refs,
    write_canonical_field_names, Available, Compiled, Document, FactField, GoalList, OperationType,
    Refusal, SourceOrder, StepType, Stored, WordList, WordMeans,
};
use crate::frontier::{
    check_operation, document_types_sought, evaluate, form_answers, forms_named, missing_sought,
    place_act, read_check_reply, reads_form, subjects_revision, Applied, FormCheck, Found, GroupBy,
    Identity, Payload, Placed, Placement, Places, Requiring, RequiringLine,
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

pub(crate) static OPERATION_HANDLERS: [HandlerDef; 8] = [
    HandlerDef {
        name: "operation.define",
        description: "Publish operation types in the caller's namespace: slots, steps (who acts, after which steps, how many of a repeating slot), and rules that ask or skip a step on facts and on other steps. Step types may also be published on their own and pinned by a step of a type. Each step given inside a type is published as its own step type, and every step type a type uses is pinned by digest. A step that requires a value another step produces comes after it. A requirement, product or supply names a field by its canonical name in any case or spacing, and the canonical name is what is stored; a supply from a step type pinned from the namespace names the product as that type stores it, and in another case or spacing it is refused as unknown_supply unless the document names the field in a requirement or product too. A slot is given by a kind and a role with an optional qualifier, by a relation to another slot of the type, or by neither; a kind, role or relation a slot names must be a term of the namespace (forms.terms) by name or alias. Publishing the same type again is a no-op; a different type under a published version is refused. A document may also publish the namespace's source order: the document types a value is read from, in the deployment's order, each a form loaded in the namespace and named once. It may also publish the namespace's goal list, the terms operation.open takes as goals, and its word list, the status words of operations opened with no type, each word with what it means (reached, abandoned, sent_back or none); each list is one per namespace and versioned like a source order, a term or word named twice in one list, case and spacing aside, is refused as duplicate_goal or duplicate_word, and a different list under a published version as version_conflict. After the publish commits, the working type graph of every id the document names, those already published included, is derived again from the published versions and written as kg nodes and edges linked to the forms pack's fields; `graph` in the reply names each id's outcome, written, unchanged or failed with the reason, and the publish stands whatever it is. A name another node holds in a vocabulary is refused as key_conflict, and a published version defined again with other names is refused as version_conflict. A type may declare the facts it takes (facts): each a loaded field, about the operation or a slot, with the JSON type of its value; such a type is refused when a rule, requirement or step reads or writes a fact it does not declare (unknown_fact_field), and a field declared twice about one subject is refused as duplicate_fact. A field name matches exactly as declared. A facts entry may give after, the steps of the type the fact is recorded after, which operation.check reads; a step the type does not declare is refused as unknown_step, and an empty list or a step named twice as invalid_document. A step or step type may give document_type, the forms-pack document type it acts on. That type must already be loaded in the publishing namespace, because document types load before the operation types that name them; otherwise the publish is refused as unknown_document_type and nothing is written. One that gives document_type may also give documents_required: true, and then a unit of it with no act is held back while a requiring line of that type gives document_missing; documents_required without document_type is refused as invalid_document. A pinned step gives neither (pinned_step_shape). A slot may give issuer_classes, the issuer classes whose documents the identity bound to it issues. An empty list is refused as invalid_document, and a class given by two slots, or twice by one, as duplicate_issuer_class.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[param(
            "document",
            "object",
            true,
            "{step_types?: [{id, version, by, name?, act?, quantifier?, requires?, produces?, document_type?, documents_required?, known_as?}], operation_types?: [{id, version, known_as?, slots: [{name, repeats?, required?, kind?, role?, qualifier?, defined_by?: {relation, slot}, issuer_classes?: [class, ...], known_as?}], steps: [{name, by, act?, after?, quantifier? all_of|at_least_one, activated_by?, unless?, outcome?, requires?, produces?, supplies?, document_type?, documents_required?, known_as?} or {name, step_type: {id, version}, after?, activated_by?, unless?, outcome?, supplies?}], rules?: [{step, action activate|skip, when, unless?, status?, owner?, citation?}], facts?: [{field, slot?, json_type string|number|boolean|object|array, after?: [step, ...]}]}], source_order?: {version, places: [form_id, ...]}, goal_list?: {version, goals: [{term, known_as?}]}, word_list?: {version, words: [{word, means reached|abandoned|sent_back|none}]}}, with at least one of the five. A requirement is {field, slot?, value_type}; a product is {field, slot?, class read|computed|stated}; a supply {from, field, as} takes the value step from produces as field and gives it to this step's requirement as. A condition list is alternatives of terms, each {fact: {field, slot?, present|equals|one_of}} or {step: {name, done}}. A source order is one per namespace, versioned like a type. known_as is [{vocabulary, name}], the names the node is known by in other vocabularies; a pinned step takes none.",
        )],
    },
    HandlerDef {
        name: "operation.open",
        description: "Open an operation in the caller's namespace: of a published type, pinned to one type version, with any slot bindings known now, or with no type. An operation opened with no type takes no bindings here (kind_not_available): operation.record binds them, each naming its role. bind, frontier and check refuse such an operation until they read operations with no type. goals names terms of the goal list of the namespace the operation is written in (operation.define, goal_list), each recorded on the operation as a goal; a term not in that list, or any goal where that namespace publishes no goal list, is refused as unknown_goal and nothing is written. observed_at states when the operation was opened and applies to every binding and goal given with it. The reply gives opened_at, that time or else the time of the call, and recorded_at, the time the store wrote the operation. The type must be published in another namespace, one the call reads. The call reads the namespaces the caller reads with no namespace named (reads_default_set), and a call that names a namespace reads that one beside them and writes only there. Example: operation.define with namespace filing-types publishes joint-filing; operation.open with type joint-filing and namespace office-2, from an actor whose visible namespaces include filing-types, opens it in office-2, and with no namespace named in that actor's default namespace. A type published under the id in more than one namespace the call reads is refused as ambiguous_type, naming them; name one as type_namespace. A type_namespace the call does not read is refused as type_namespace_not_visible, and a type found in none of the namespaces the call reads as type_not_found, naming the namespaces searched.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            param("type", "string", false, "Operation type id; with none the operation is opened with no type."),
            param("version", "integer", false, "Type version; default the latest published. Given only with type."),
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
        description: "Append bindings, facts, acts, observations and documents to an operation in the caller's namespace. A call that names a namespace writes only there and reads the namespaces the caller reads with no namespace named beside it (reads_default_set); the operation must be in the namespace written (operation_not_in_write_namespace). Each item carries a caller key: the same key with the same item is recorded once, the same key with a different item is refused. Records are never changed or removed. One call takes at most 1000 items, a fact's value at most 8192 bytes as JSON, and an observation's about at most 64 record keys of at most 512 bytes each (about_too_large); a call over any limit is refused and records nothing. On a type that declares its facts, a fact about an undeclared field or subject is refused as unknown_fact_field and a value of another JSON type as fact_json_type_mismatch, and nothing of the call is written; a fact about an identity is matched to the slots it is bound to, earlier bindings of the same call included. A document names a document type loaded in the forms pack of the namespace the operation's type is published in; any other is refused as unknown_document_type and nothing of the call is written. Each entry of recorded names recorded_by: the caller for a new record, and for a replayed key the actor whose call first wrote it, or null for a record written before the pack kept it. No item gives it. A goal is read against the goal list of the namespace written (unknown_goal). On an operation opened with no type, read in the namespace written: a binding names the role of its identity, and role and identity kind must be terms its forms pack has loaded (unknown_role, unknown_kind); a slot holds any number of identities; an observation's word comes from its word list (unknown_word), and a word that means sent_back may name in about the act or document records of the operation it sends back (unknown_record); a fact is taken on any field; a document type is read in its forms pack. An act there gives act_type and one of by, a slot bound on the operation (act_slot_unbound), and role, a loaded role, and may name the document it was done on by document, the key of a document record of the operation (unknown_record), or by document_type, a loaded type; it is placed on no step, and step there is invalid input, as are variants and checks. A binding on a typed operation takes no role or qualifier, and an observation there no about. On a typed operation an act gives step, or act_type with one of by and role: it is placed on every step of the type, and of its resolved variant or of no variant while that is undecided, whose step type's act is act_type and whose by is that slot or a slot carrying that role, leaving out any step an active activate rule conditions; when every such step has one it is refused as act_ambiguous, when none fits as act_unplaced, and each placed step must take the act as an act naming it would be taken. The act's entry in recorded names the steps it was placed on; a replay names those of the first write and places nothing again. Placement reads the records the operation holds before the write; when a record is written to the operation between that read and the write, the call is refused as act_placement_stale and writes nothing, and the same call made again places on what the operation then holds. On a type that declares variants, a call carrying an act given by act type carries no other new record but goals, since a record of the same call could select the variant the act is placed by (act_placement_mixed): record those first. Items that carry change carry the same one in one call, and it is kept on each record.",
        visibility: Visibility::Verb,
        category: VerbCategory::Commissive,
        params: &[
            OPERATION,
            param(
                "items",
                "array",
                true,
                "Items, each {kind, key, observed_at?} with: binding {slot, identity, role?, qualifier?}, role required and qualifier optional on an operation opened with no type and both refused on a typed one; fact {field, value, identity?}; act {step, identity?} or {act_type, by | role, identity?, document?, document_type?}, the second placed on the fitting steps of a typed operation and naming its document only on an operation opened with no type, where identity is required when a step's slot repeats, and a named identity must be bound to that slot whenever the slot holds one; observation {word, producer, identity?, check?, text?, about?}, which needs observed_at, names one of the type's status words and, with check, one of that check's results, or on an operation opened with no type a word of the word list, with about (at most 64 record keys, each at most 512 bytes) only for a word that means sent_back; document {document_type, reference, digest, issued_by?, issued_on?, form?, revision?}, the document of that type the operation holds, with the identity that issued it, the day it was issued, and the form of its type it was made on with that form's revision, a revision given only with its form and both refused when the type holds no such form (form_not_in_type); goal {goal}, a term of the goal list. Any item may carry change, a key naming the change it belongs to, the same in every item of the call that gives one.",
            ),
        ],
    },
    HandlerDef {
        name: "operation.frontier",
        description: "What an operation owes as of a time: each act owed now and who supplies it, each act blocked and the steps it waits on, or, on a step that gives documents_required, the requiring lines of its document type that give document_missing (documents_unmet, each {document_type, line, supplier}; such a hold refuses no act), each input a step requires that no record holds (input_missing, with the places that state it in the namespace's source order and then by name, and the places that state its parent field as stated_in_part), each required slot nobody has bound, each requirement unmet (with the records it cites) or unknown (with what it looks for), each fact older than its requirement's max_age (fact_stale, with the steps that read it again), and each document a form requires that no document record meets (document_missing: a requiring line of the form revision loaded last whose necessity is required, at_least_one_row, or one_of with no member of its group met, a one_of group being one item whose line carries group and members, the group's asked lines in printed order, each {item, document_type, supplier}, and whose document_type, line item and supplier are the first member's, the steps that act on that form's document type and lead to it, and the supplier, the slot whose issuer_classes hold the required type's issuer class, else that class; an owed act of a step that issues the missing type, owed by the same supplier, is carried as issued_by_step on every item of that type and supplier, in place of its own item, on the member's entry for a group; when a slot holds the type's issuer class, only a record whose issued_by is bound to that slot meets the line, none while it is unbound, and the records of the type that do not are listed as unattested, each {sequence, issued_by, recorded_by}, a field absent when there is none), and each value a form line asks that no fact gives (value_missing: a line required, at_least_one_row or one_of on a revision of those forms, checked once with forms.check against the operation's latest facts, a fact answering the subject whose slot holds its identity at that identity's row; {field, line {form, revision, items, necessity, row?, group?, state?}, subject, slot, identity?, steps, supplier}, the supplier being the slot the line's known_to subject fills or, for a line with no known_to, its filled_by subject's, {subject} naming that subject when it fills no slot, and null for a line with neither, with fact_declared false when the type's facts do not take that field for that slot), grouped by supplier, a group's item under each member's supplier, a blocked act under the suppliers of the steps it waits on and of its documents_unmet; each step's status, blocked when every asked unit without an act is held back by documents_unmet, with the acts a status word voided; and the steps not asked with the rule that skipped them, or, for a unit no activate rule fires for, why: each active activate rule of its step with each alternative of its when and the fact terms of that alternative that do not hold because no fact is held for the unit (rules: [{rule, alternatives: [{index, absent: [{field, slot?}]}]}], an alternative missing no fact kept with absent empty). A form line the form's rules do not ask, or whose subject's slot is unbound or unresolved, gives neither value_missing nor document_missing and is counted once in lines_not_asked {rule, optional_slot_unbound} or lines_waiting {slot_unbound, subject_unresolved, line_without_field, row_unbound}, a one_of group whose every asked member waits being counted once, under its first printed member; an asked requiring line that owes no document, optional or with no necessity, gives no item and, while no document record meets it, is counted in lines_not_owed {optional, no_necessity}; a required slot left unbound that such a line waits on gives one slot_unbound item holding the steps that lead to the form. Names the source order version and the form revisions it read. A document type whose every document record names a form is read through the forms those records name alone. A document type it must read that the forms pack does not return where the type is published is refused (unknown_document_type). Gives the operation's opened_at and recorded_at, the time the store wrote it, null for an operation opened before the store kept that time. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            OPERATION,
            AS_OF,
            BASIS,
            param("group_by", "string", false, "supplier (default): one group per identity or opener; by: one group per slot."),
        ],
    },
    HandlerDef {
        name: "operation.check",
        description: "What is out of order in an operation's records as of a time, as a list of findings told apart by kind. One kind is built: fact_before_step, for a fact recorded before an act of a step that the type's facts entry for that field names in after. The fact is compared with each asked unit of the step, or only with its own identity's unit when the fact is about an identity bound to the slot the step is asked per; a unit a rule skips or does not activate is not compared. The order is observed time and then sequence, or sequence alone under basis recorded. A unit with no earlier act that no observation voided gives one finding, naming the unit's earliest such act, or null when it has none. The finding's fact, and its act when it has one, name recorded_by, the actor whose call recorded it, or null for a record written before the pack kept it. The frontier reads no finding. The form over a type (type=) is not built. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[OPERATION, AS_OF, BASIS],
    },
    HandlerDef {
        name: "operation.resolve",
        description: "Say which slot of a published operation type each subject of a loaded form fills, and how it was found: by a recorded decision (decision), by the subject's kind, role and qualifier (role), by a relation to a subject that fills the slot another slot is defined by (relation), or by a carrying relation to a subject that has a slot (carried, with the slot of that subject). A subject offered more than one slot, or reaching a slot that does not repeat along with another subject, is undecided with its candidates; a subject nothing reaches is no_slot. A decision whose slot the type version no longer has, or whose subject the form revision no longer declares, is named as lapsed. Reads the type (the latest version unless one is given), the form's subjects (the revision loaded last unless one is given), the namespace's terms and the decisions kept beside the type. Writes nothing.",
        visibility: Visibility::Verb,
        category: VerbCategory::Assertive,
        params: &[
            param("type", "string", true, "Operation type id."),
            param("version", "integer", false, "Type version; default the latest published."),
            param("type_namespace", "string", false, "Namespace holding the type, when more than one namespace the call reads publishes the id. It must be one the call reads (type_namespace_not_visible otherwise); a type found in none of them is refused as type_not_found."),
            param("form", "string", true, "A form_id, or form_id@revision."),
            param("revision", "string", false, "Form revision; default the one loaded last."),
        ],
    },
    HandlerDef {
        name: "operation.decide",
        description: "Record that subjects of a form fill one slot of an operation type, or that they are not of this type, with the reason. The type must be published in the caller's namespace, and the decision is kept beside it. A subject the form's revision loaded last does not declare, or a slot the type's latest version does not have, is refused with nothing written. For each subject it names, a decision supersedes the earlier decisions naming that subject for this type and form; it keeps applying to later type versions and form revisions while its subject and its slot still exist. Decisions are never changed or removed.",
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
    /// Called with a namespace named, open and record write that namespace and read the
    /// caller's default read set beside it (ADR-007, declared verbs): an operation opened in one
    /// namespace pins a type published in another. Neither dispatches a verb with no namespace
    /// of its own; record reads a document type in the namespace that publishes the operation's
    /// type, naming it.
    const DEFAULT_READ_VERBS: &'static [&'static str] = &["operation.open", "operation.record"];
    const SCHEMA_PLAN: Option<PackSchemaPlan> = Some(PackSchemaPlan {
        pack: Self::NAME,
        statements: crate::schema::OPERATION_SCHEMA_STATEMENTS,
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
            "operation.open" => self.open(params, token).await,
            "operation.bind" => self.bind(params, token).await,
            "operation.record" => self.record(params, registry, token).await,
            "operation.frontier" => self.frontier(params, registry, token).await,
            "operation.check" => self.check(params, token).await,
            "operation.resolve" => self.resolve(params, registry, token).await,
            "operation.decide" => self.decide(params, registry, token).await,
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
        self.invalid(refusal)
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

/// A refusal raised inside a unit rolls the unit back; it surfaces as the storage refusal.
fn refuse(verb: &str, refusal: Refusal) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: Cow::Owned(verb.to_owned()),
        message: format!("{verb}: {refusal}"),
    }
}

fn unit_value(result: Box<dyn Any + Send>, verb: &str) -> Result<Value, RuntimeError> {
    result
        .downcast::<Value>()
        .map(|value| *value)
        .map_err(|_| RuntimeError::Internal(format!("{verb}: invalid transaction outcome")))
}

fn boxed(value: Value) -> Box<dyn Any + Send> {
    Box::new(value)
}

fn visible_namespaces_json(token: &NamespaceToken) -> String {
    json!(token.visible_namespace_strs()).to_string()
}

/// What a call that names a namespace reads, and the way across two namespaces (ADR-222 section
/// 10, ADR-007 declared verbs). Both refusals of an operation type lookup end with it.
const ACROSS_NAMESPACES: &str = "operation.open reads the namespaces the caller reads with no namespace named, and with a namespace named that one too, writing only there; operation.resolve called with a namespace named reads that namespace alone. So publish the type with its namespace named, and open its operations as an actor whose visible namespaces include the type's namespace.";

/// Refuses a `type_namespace` the call does not read before anything is read, so the reply says
/// nothing about what that namespace holds.
fn check_type_namespace_readable(
    params: &Params,
    token: &NamespaceToken,
    type_namespace: Option<&str>,
) -> Result<(), RuntimeError> {
    let Some(type_namespace) = type_namespace else {
        return Ok(());
    };
    let visible = token.visible_namespace_strs();
    if visible.contains(&type_namespace) {
        return Ok(());
    }
    Err(params.refused(Refusal::new(
        "type_namespace_not_visible",
        format!(
            "{type_namespace} is not a namespace this call reads ({}), so no type is looked up there. {ACROSS_NAMESPACES}",
            visible.join(", ")
        ),
    )))
}

/// An operation type found in none of the namespaces searched. It names only those namespaces,
/// all of which the call reads.
fn type_not_found(
    params: &Params,
    token: &NamespaceToken,
    type_id: &str,
    version: Option<i64>,
    type_namespace: Option<&str>,
) -> RuntimeError {
    let searched = match type_namespace {
        Some(type_namespace) => type_namespace.to_owned(),
        None => token.visible_namespace_strs().join(", "),
    };
    let version = version.map(|v| format!(" version {v}")).unwrap_or_default();
    params.refused(Refusal::new(
        "type_not_found",
        format!(
            "no operation type {type_id}{version} is published in {searched}; a type in a namespace this call does not read is not found either. {ACROSS_NAMESPACES}"
        ),
    ))
}

fn parse_identity(params: &Params, what: &str, value: &Value) -> Result<Identity, RuntimeError> {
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

impl OperationPack {
    async fn define(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let mut source = Value::Object(params.object("document")?);
        let namespace = token.namespace().as_str().to_owned();
        let fields = read_fields(&params, &named_fields(&source), registry, token).await?;
        let canonical: BTreeMap<String, String> = fields
            .iter()
            .map(|(folded, (name, _))| (folded.clone(), name.clone()))
            .collect();
        write_canonical_field_names(&mut source, &canonical);
        let held = self
            .published_step_types(&namespace, &step_type_refs(&source))
            .await?;
        let document =
            compile_document(&source, &held).map_err(|refusal| params.refused(refusal))?;
        check_terms(&params, &document.operation_types, registry, token).await?;
        check_value_types(&params, &document, &fields)?;
        check_places(&params, &document, registry, token).await?;
        check_document_types(&params, &document, registry, token).await?;
        crate::graph_write::check_document(&self.runtime, token, &document)
            .await?
            .map_err(|refusal| params.refused(refusal))?;
        let targets = crate::graph_write::targets(&document);
        let now = now_us();
        let verb = params.verb.clone();
        let unit_verb = verb.clone();
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let mut step_types_published = Vec::new();
                let mut step_types_already = Vec::new();
                for stored in &document.step_types {
                    if held_same(&mut *writer, &unit_verb, &namespace, stored).await? {
                        step_types_already.push(stored_summary(stored));
                        continue;
                    }
                    insert_definition(&mut *writer, &namespace, stored, now).await?;
                    step_types_published.push(stored_summary(stored));
                }
                let mut published = Vec::new();
                let mut already = Vec::new();
                for type_ in &document.operation_types {
                    if held_same(&mut *writer, &unit_verb, &namespace, &type_.operation_type)
                        .await?
                    {
                        already.push(summary(type_));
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
                        insert_definition(&mut *writer, &namespace, stored, now).await?;
                    }
                    published.push(summary(type_));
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
        let out = self.runtime.sql().atomic_unit(op).await?;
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

    async fn open(&self, params: Params, token: &NamespaceToken) -> Result<Value, RuntimeError> {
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
        let namespace = token.namespace().as_str().to_owned();
        let pinned = match &type_id {
            Some(type_id) => Some(
                self.pin_type(
                    &params,
                    token,
                    type_id,
                    version,
                    type_namespace.as_deref(),
                    &namespace,
                )
                .await?,
            ),
            None => None,
        };
        let mut reader = self.runtime.sql().reader().await?;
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
                    if seen.insert(identity.reference()) {
                        bindings.push((slot_name.clone(), identity));
                    }
                }
            }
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
        let out = self.runtime.sql().atomic_unit(op).await?;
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
        Ok(json!({
            "operation_id": operation_id,
            "namespace": namespace,
            "type": type_view,
            "parent": parent,
            "opened_by": opened_by,
            "opened_at": format_time(opened_at_us),
            "recorded_at": format_time(now),
            "slots": slots,
            "goals": goals,
            "goal_list": goal_list,
        }))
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
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-find.sql"),
                vec![
                    text(type_id),
                    text(&visible_namespaces_json(token)),
                    SqlValue::from_opt_text(type_namespace),
                    SqlValue::from_opt_i64(version),
                ],
            ))
            .await?;
        drop(reader);
        let Some(row) = rows.first() else {
            return Err(type_not_found(
                params,
                token,
                type_id,
                version,
                type_namespace,
            ));
        };
        let namespaces: BTreeSet<String> = rows
            .iter()
            .map(|row| col_text(row, "namespace"))
            .collect::<StorageResult<_>>()?;
        if namespaces.len() > 1 {
            return Err(params.refused(Refusal::new(
                "ambiguous_type",
                format!(
                    "{type_id} is published in {}; name one as type_namespace",
                    namespaces.into_iter().collect::<Vec<_>>().join(", ")
                ),
            )));
        }
        let definition_namespace = col_text(row, "namespace")?;
        if definition_namespace == namespace {
            return Err(params.refused(Refusal::new(
                "instance_in_type_namespace",
                format!(
                    "{type_id} is published in {namespace}; open its operations from another namespace"
                ),
            )));
        }
        let type_digest = col_text(row, "digest")?;
        let bytes = checked_definition(row, "operation_type", &type_digest)?;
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

    async fn bind(&self, params: Params, token: &NamespaceToken) -> Result<Value, RuntimeError> {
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
        if let Target::Untyped { .. } = self.load_target(&operation_id, token).await? {
            return Err(params.invalid(format!(
                "operation {operation_id} was opened with no type; bind with operation.record, a binding item that names the role of its identity"
            )));
        }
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
        let target = self.load_target(&operation_id, token).await?;
        // The forms pack and the lists are read in the caller's namespace, so the operation must
        // be written there before anything is read for it.
        check_write_namespace(&params, &target, token)?;
        for item in &prepared {
            match &target {
                Target::Typed(loaded) => check_item(&params, loaded, item)?,
                Target::Untyped { .. } => check_untyped_item(&params, item)?,
            }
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
        self.append(&params, &operation_id, prepared, token, placed_at)
            .await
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
        let applied = self.applied(loaded, None, false).await?;
        // On a type that declares variants, placement reads the variant the operation's records
        // select, and the records of this call are not among them: a pin, a fact, a check
        // result, a binding or an act of the same call could select another. A type with no
        // variants places by its steps alone. An item the operation already holds was read.
        if !loaded.definition.variants.is_empty() {
            let fresh: Vec<&Prepared> = prepared
                .iter()
                .filter(|item| !applied.iter().any(|record| record.key == item.key))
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
        let mut placed_any = false;
        for item in prepared.iter_mut() {
            let Payload::Act {
                placed: Some(placed),
                ..
            } = &item.payload
            else {
                continue;
            };
            if applied.iter().any(|record| record.key == item.key) {
                continue;
            }
            let done_by = match (&placed.by, &placed.role) {
                (Some(by), _) => format!("by slot {by}"),
                (None, Some(role)) => format!("by role {role}"),
                (None, None) => String::new(),
            };
            let placement = place_act(&loaded.definition, &loaded.step_types, &applied, placed)
                .map_err(|message| {
                    RuntimeError::Internal(format!("operation {}: {message}", loaded.operation_id))
                })?;
            let on = match placement {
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
    async fn load(
        &self,
        operation_id: &str,
        token: &NamespaceToken,
    ) -> Result<Loaded, RuntimeError> {
        match self.load_target(operation_id, token).await? {
            Target::Typed(loaded) => Ok(*loaded),
            Target::Untyped { .. } => Err(RuntimeError::InvalidInput(format!(
                "operation {operation_id} was opened with no type, and this verb reads an operation of a published type only"
            ))),
        }
    }

    /// The operation with its pinned type, or the operation opened with no type.
    async fn load_target(
        &self,
        operation_id: &str,
        token: &NamespaceToken,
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
        if !token.visible_namespace_strs().contains(&namespace.as_str()) {
            return Err(not_found());
        }
        let (Some(type_namespace), Some(type_id), Some(type_version), Some(type_digest)) = (
            col_opt_text(&row, "definition_namespace")?,
            col_opt_text(&row, "definition_id")?,
            col_opt_i64(&row, "definition_version")?,
            col_opt_text(&row, "definition_digest")?,
        ) else {
            return Ok(Target::Untyped {
                operation_id: col_text(&row, "operation_id")?,
                namespace,
            });
        };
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
        let namespace = token.namespace().as_str().to_owned();
        let mut keys = BTreeSet::new();
        for item in &items {
            if !keys.insert(item.key.clone()) {
                return Err(params.refused(Refusal::new(
                    "duplicate_key",
                    format!("key {} appears twice in one request", item.key),
                )));
            }
            match &target {
                Target::Typed(loaded) => check_item(params, loaded, item)?,
                Target::Untyped { .. } => check_untyped_item(params, item)?,
            }
        }
        // An operation opened with no type has no declared slots, steps or facts: a slot named
        // by the caller holds any number of identities (ADR-222 A15.3).
        let typed = matches!(target, Target::Typed(_));
        let (slots, act_slots, required, facts, type_id) = match &target {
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
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let rows = writer
                    .query_all(stmt(
                        include_str!("../sql/bindings-for-append.sql"),
                        vec![text(&unit_id)],
                    ))
                    .await?;
                let mut bound: HashMap<String, Vec<String>> = HashMap::new();
                for row in rows {
                    let payload: Payload =
                        serde_json::from_slice(&col_bytes(&row, "payload_bytes")?)
                            .map_err(|e| corrupt(format!("record payload: {e}")))?;
                    if let Payload::Binding { slot, identity, .. } = payload {
                        bound.entry(slot).or_default().push(identity.reference());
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
                    match &item.payload {
                        Payload::Binding { slot, identity, .. } => {
                            let reference = identity.reference();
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
                                    let reference = identity.reference();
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
                                    let reference = identity.reference();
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
                                let reference = identity.reference();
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
        let out = self.runtime.sql().atomic_unit(op).await?;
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
            Some(other) => {
                return Err(
                    params.invalid(format!("group_by must be supplier or by, got {other:?}"))
                )
            }
        };
        let loaded = self.load(&operation_id, token).await?;
        let applied = self.applied(&loaded, as_of, by_recorded).await?;
        let as_of_us = as_of.unwrap_or_else(now_us);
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
        let mut read: BTreeSet<(String, String)> = form_revisions
            .iter()
            .filter_map(|row| {
                Some((
                    row["form"].as_str()?.to_owned(),
                    row["revision"].as_str()?.to_owned(),
                ))
            })
            .collect();
        read.extend(requiring_read);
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

    /// The findings of one operation's records as of a time (ADR-222 A7.2). Reads only the
    /// pack's tables.
    async fn check(&self, params: Params, token: &NamespaceToken) -> Result<Value, RuntimeError> {
        let operation_id = params.str("operation")?;
        let as_of = params.time("as_of")?;
        let (basis, by_recorded) = read_basis(&params)?;
        let loaded = self.load(&operation_id, token).await?;
        let applied = self.applied(&loaded, as_of, by_recorded).await?;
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
    /// sequence, or sequence alone when `by_recorded`.
    async fn applied(
        &self,
        loaded: &Loaded,
        as_of: Option<i64>,
        by_recorded: bool,
    ) -> Result<Vec<Applied>, RuntimeError> {
        let operation_id = &loaded.operation_id;
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/records-for-operation.sql"),
                vec![text(operation_id)],
            ))
            .await?;
        drop(reader);
        let mut records: Vec<(i64, Applied)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let observed = col_i64(row, "observed_at_us")?;
            let recorded = col_i64(row, "recorded_at_us")?;
            let time = if by_recorded { recorded } else { observed };
            if as_of.is_some_and(|as_of| time > as_of) {
                continue;
            }
            let payload: Payload = serde_json::from_slice(&col_bytes(row, "payload_bytes")?)
                .map_err(|e| {
                    RuntimeError::Internal(format!("operation {operation_id}: record payload: {e}"))
                })?;
            records.push((
                time,
                Applied {
                    sequence: col_i64(row, "sequence")?,
                    observed_us: observed,
                    key: col_text(row, "caller_key")?,
                    recorded_by: col_opt_text(row, "recorded_by")?,
                    payload,
                },
            ));
        }
        records.sort_by_key(|(time, record)| {
            if by_recorded {
                (record.sequence, 0)
            } else {
                (*time, record.sequence)
            }
        });
        Ok(records.into_iter().map(|(_, record)| record).collect())
    }

    /// One `forms.check` per form of the document types the frontier reads (ADR-222 A12.1): the
    /// revision of each form loaded last, checked alone with the answers of A12.2, in the
    /// namespace that publishes the type. Returns what the frontier reads of each reply, with
    /// the slot each subject of the revision resolves to by A1.3 and its printed items, and the
    /// revisions checked.
    async fn check_forms(
        &self,
        loaded: &Loaded,
        applied: &[Applied],
        forms_of: &BTreeMap<String, BTreeSet<String>>,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<(Vec<FormCheck>, BTreeSet<(String, String)>), RuntimeError> {
        let mut types_of: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for (document_type, forms) in forms_of {
            for form in forms {
                types_of
                    .entry(form.as_str())
                    .or_default()
                    .insert(document_type.clone());
            }
        }
        let mut checks = Vec::new();
        let mut read = BTreeSet::new();
        if types_of.is_empty() {
            return Ok((checks, read));
        }
        let namespace = loaded.type_namespace.as_str();
        let terms = Terms::from_reply(
            &forms_read(
                registry,
                token,
                "forms.terms",
                json!({ "namespace": namespace }),
            )
            .await?,
        );
        for (form_id, document_types) in types_of {
            let declared = forms_read(
                registry,
                token,
                "forms.subjects",
                json!({ "form": form_id, "namespace": namespace }),
            )
            .await?;
            let (id, revision) =
                subjects_revision(form_id, &declared).map_err(RuntimeError::Internal)?;
            let views: Vec<Value> = declared["subjects"].as_array().cloned().unwrap_or_default();
            let subjects: Vec<Subject> = views.iter().filter_map(Subject::from_view).collect();
            let decisions = self
                .decisions_for(namespace, &loaded.definition.id, form_id)
                .await?;
            let resolution = resolve(&loaded.definition, &terms, &subjects, &decisions);
            let node = forms_read(
                registry,
                token,
                "forms.neighbourhood",
                json!({ "node": id, "namespace": namespace }),
            )
            .await?;
            let mut items = HashMap::new();
            let mut printed = HashMap::new();
            outline_items(&node["outline"], &mut items, &mut printed);
            let mut check = FormCheck {
                form: form_id.to_owned(),
                revision: revision.to_owned(),
                document_types,
                slots: resolution
                    .subjects
                    .iter()
                    .filter_map(|view| {
                        Some((
                            view["subject"].as_str()?.to_owned(),
                            view["slot"].as_str().map(str::to_owned),
                        ))
                    })
                    .collect(),
                repeats: views
                    .iter()
                    .filter_map(|view| {
                        Some((view["id"].as_str()?.to_owned(), view["repeats"].as_u64()?))
                    })
                    .collect(),
                items,
                printed,
                ..FormCheck::default()
            };
            let answers = form_answers(&loaded.definition, applied, &check, id);
            let reply = forms_read(
                registry,
                token,
                "forms.check",
                json!({ "forms": [id], "answers": answers, "namespace": namespace }),
            )
            .await?;
            read_check_reply(&mut check, &reply).map_err(RuntimeError::Internal)?;
            read.insert((form_id.to_owned(), revision.to_owned()));
            checks.push(check);
        }
        Ok((checks, read))
    }

    /// The slot decisions kept beside a type for one form, oldest first.
    async fn decisions_for(
        &self,
        namespace: &str,
        type_id: &str,
        form_id: &str,
    ) -> Result<Vec<Decision>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/decisions-for.sql"),
                vec![text(namespace), text(type_id), text(form_id)],
            ))
            .await?;
        drop(reader);
        let decisions = rows
            .iter()
            .map(|row| {
                Ok(Decision {
                    id: col_text(row, "decision_id")?,
                    subjects: subject_ids(row)?,
                    slot: col_opt_text(row, "slot")?,
                })
            })
            .collect::<StorageResult<_>>()?;
        Ok(decisions)
    }

    /// Where each input the frontier finds missing can be found (ADR-222 A1.4), all read in the
    /// namespace that publishes the type: its newest source order, the lines that state each
    /// sought field and its parent fields in the forms pack, and the slot each subject of those
    /// lines fills by A1.3. Nothing is read when nothing is sought. Returns
    /// the places by (field, slot), the source order read and the form revisions read.
    async fn read_places(
        &self,
        loaded: &Loaded,
        sought: BTreeSet<(String, Option<String>)>,
        named_forms: &BTreeMap<String, BTreeSet<String>>,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<(Places, Value, Vec<Value>), RuntimeError> {
        if sought.is_empty() {
            return Ok((Places::new(), Value::Null, Vec::new()));
        }
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/source-order-newest.sql"),
                vec![text(&loaded.type_namespace)],
            ))
            .await?;
        drop(reader);
        let (order, order_view) = match rows.first() {
            Some(row) => {
                let held = col_text(row, "digest")?;
                let bytes = col_bytes(row, "order_bytes")?;
                if digest(&bytes) != held {
                    return Err(corrupt(format!(
                        "source_order v{} does not match its digest",
                        col_i64(row, "version")?
                    ))
                    .into());
                }
                let order: SourceOrder = serde_json::from_slice(&bytes)
                    .map_err(|e| RuntimeError::Internal(format!("source order: {e}")))?;
                let view = json!({
                    "namespace": loaded.type_namespace,
                    "version": order.version,
                    "digest": held,
                });
                (order.places, view)
            }
            None => (Vec::new(), Value::Null),
        };

        // The forms are read where the type is published, beside its source order.
        let forms_namespace = loaded.type_namespace.as_str();
        // Each sought field's lines, and the fields it narrows up the chain, nearest first,
        // each with its lines. The forms pack refuses a cycle of narrows; the walk also stops
        // at a field it has seen.
        let mut stated: HashMap<String, Vec<Value>> = HashMap::new();
        let mut broader: HashMap<String, Option<String>> = HashMap::new();
        let mut parents: HashMap<String, Vec<String>> = HashMap::new();
        for field in sought.iter().map(|(field, _)| field) {
            if parents.contains_key(field) {
                continue;
            }
            let mut chain: Vec<String> = Vec::new();
            let mut at = field.clone();
            loop {
                if let Entry::Vacant(entry) = broader.entry(at.clone()) {
                    let reply = field_lines(registry, token, forms_namespace, &at).await?;
                    entry.insert(
                        reply["broader"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .next(),
                    );
                    // A line on a form its type's documents do not name is not a place
                    // (A15.3).
                    let lines = stated_by(&reply)
                        .into_iter()
                        .filter(|row| {
                            row["document_type"]
                                .as_str()
                                .zip(row["form"].as_str())
                                .is_none_or(|(document_type, form)| {
                                    reads_form(named_forms, document_type, form)
                                })
                        })
                        .collect();
                    stated.insert(at.clone(), lines);
                }
                match broader.get(&at).cloned().flatten() {
                    Some(up) if up != *field && !chain.contains(&up) => {
                        chain.push(up.clone());
                        at = up;
                    }
                    _ => break,
                }
            }
            parents.insert(field.clone(), chain);
        }

        // Which slot each subject of each form revision read fills.
        let revisions: BTreeSet<(String, String)> = stated
            .values()
            .flatten()
            .filter_map(|row| {
                Some((
                    row["form"].as_str()?.to_owned(),
                    row["revision"].as_str()?.to_owned(),
                ))
            })
            .collect();
        let terms = if revisions.is_empty() {
            Terms::default()
        } else {
            Terms::from_reply(
                &forms_read(
                    registry,
                    token,
                    "forms.terms",
                    json!({ "namespace": forms_namespace }),
                )
                .await?,
            )
        };
        let mut decisions: HashMap<String, Vec<Decision>> = HashMap::new();
        let mut slot_of: HashMap<(String, String), HashMap<String, Option<String>>> =
            HashMap::new();
        for (form, revision) in &revisions {
            let declared = forms_read(
                registry,
                token,
                "forms.subjects",
                json!({ "form": form, "revision": revision, "namespace": forms_namespace }),
            )
            .await?;
            let subjects: Vec<Subject> = declared["subjects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Subject::from_view)
                .collect();
            if !decisions.contains_key(form) {
                let held = self
                    .decisions_for(&loaded.type_namespace, &loaded.definition.id, form)
                    .await?;
                decisions.insert(form.clone(), held);
            }
            let resolution = resolve(
                &loaded.definition,
                &terms,
                &subjects,
                decisions.get(form).map(Vec::as_slice).unwrap_or_default(),
            );
            let slots = resolution
                .subjects
                .iter()
                .filter_map(|view| {
                    Some((
                        fold(view["subject"].as_str()?),
                        view["slot"].as_str().map(str::to_owned),
                    ))
                })
                .collect();
            slot_of.insert((form.clone(), revision.clone()), slots);
        }

        // A line answers a requirement about the operation whoever it is about, and a
        // requirement about a slot when its subject fills that slot.
        let fills = |row: &Value, slot: &Option<String>| -> bool {
            let Some(slot) = slot else {
                return true;
            };
            let (Some(form), Some(revision), Some(subject)) = (
                row["form"].as_str(),
                row["revision"].as_str(),
                row["subject"].as_str(),
            ) else {
                return false;
            };
            slot_of
                .get(&(form.to_owned(), revision.to_owned()))
                .and_then(|slots| slots.get(&fold(subject)))
                .is_some_and(|filled| filled.as_deref() == Some(slot.as_str()))
        };
        // The source order's places first, in its order, then the rest by name.
        let rank = |document_type: &str| -> (usize, String) {
            (
                order
                    .iter()
                    .position(|place| place == document_type)
                    .unwrap_or(order.len()),
                document_type.to_owned(),
            )
        };
        let line = |row: &Value| json!({"form": row["form"], "revision": row["revision"], "subject": row["subject"]});
        let mut places = Places::new();
        for (field, slot) in sought {
            let mut by_place: BTreeMap<(usize, String), (bool, Vec<Value>)> = BTreeMap::new();
            for row in stated.get(&field).into_iter().flatten() {
                let Some(document_type) = row["document_type"].as_str() else {
                    continue;
                };
                if !fills(row, &slot) {
                    continue;
                }
                by_place
                    .entry(rank(document_type))
                    .or_insert_with(|| (row["system"].as_bool() == Some(true), Vec::new()))
                    .1
                    .push(line(row));
            }
            let found_places = by_place
                .into_iter()
                .map(|((_, document_type), (system, lines))| {
                    json!({"document_type": document_type, "system": system, "lines": lines})
                })
                .collect();
            // The nearest broader field first, then the next one up; within one, the source
            // order's places first. A depth names one field of the chain.
            let mut in_part: Vec<(usize, (usize, String), Value)> = Vec::new();
            for (depth, parent) in parents.get(&field).into_iter().flatten().enumerate() {
                for row in stated.get(parent).into_iter().flatten() {
                    let Some(document_type) = row["document_type"].as_str() else {
                        continue;
                    };
                    if !fills(row, &slot) {
                        continue;
                    }
                    let mut part = line(row);
                    part["stated"] = json!(parent);
                    part["required"] = json!(field);
                    part["document_type"] = json!(document_type);
                    part["system"] = json!(row["system"].as_bool() == Some(true));
                    in_part.push((depth, rank(document_type), part));
                }
            }
            in_part.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            places.insert(
                (field, slot),
                Found {
                    places: found_places,
                    stated_in_part: in_part.into_iter().map(|(_, _, part)| part).collect(),
                },
            );
        }
        let read = revisions
            .into_iter()
            .map(|(form, revision)| json!({"form": form, "revision": revision}))
            .collect();
        Ok((places, order_view, read))
    }

    async fn resolve(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let type_id = params.str("type")?;
        let version = params.opt_i64("version")?;
        if version.is_some_and(|v| v < 1) {
            return Err(params.invalid("version must be 1 or more"));
        }
        let type_namespace = params.opt_str("type_namespace")?;
        check_type_namespace_readable(&params, token, type_namespace.as_deref())?;
        let form = params.str("form")?;
        let revision = params.opt_str("revision")?;
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-find.sql"),
                vec![
                    text(&type_id),
                    text(&visible_namespaces_json(token)),
                    SqlValue::from_opt_text(type_namespace.as_deref()),
                    SqlValue::from_opt_i64(version),
                ],
            ))
            .await?;
        drop(reader);
        let Some(row) = rows.first() else {
            return Err(type_not_found(
                &params,
                token,
                &type_id,
                version,
                type_namespace.as_deref(),
            ));
        };
        let namespaces: BTreeSet<String> = rows
            .iter()
            .map(|row| col_text(row, "namespace"))
            .collect::<StorageResult<_>>()?;
        if namespaces.len() > 1 {
            return Err(params.refused(Refusal::new(
                "ambiguous_type",
                format!(
                    "{type_id} is published in {}; name one as type_namespace",
                    namespaces.into_iter().collect::<Vec<_>>().join(", ")
                ),
            )));
        }
        let definition_namespace = col_text(row, "namespace")?;
        let type_digest = col_text(row, "digest")?;
        let bytes = checked_definition(row, "operation_type", &type_digest)?;
        let definition: OperationType = serde_json::from_slice(&bytes)
            .map_err(|e| RuntimeError::Internal(format!("operation type {type_id}: {e}")))?;

        let mut args = json!({ "form": form });
        if let Some(revision) = &revision {
            args["revision"] = json!(revision);
        }
        let declared = forms_read(registry, token, "forms.subjects", args).await?;
        let terms =
            Terms::from_reply(&forms_read(registry, token, "forms.terms", json!({})).await?);
        let form_id = declared["form"]["form_id"]
            .as_str()
            .ok_or_else(|| RuntimeError::Internal("forms.subjects named no form_id".to_owned()))?
            .to_owned();
        let subjects: Vec<Subject> = declared["subjects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Subject::from_view)
            .collect();

        let decisions = self
            .decisions_for(&definition_namespace, &type_id, &form_id)
            .await?;
        let resolution = resolve(&definition, &terms, &subjects, &decisions);
        Ok(json!({
            "type": {
                "namespace": definition_namespace,
                "id": definition.id,
                "version": definition.version,
                "digest": type_digest,
            },
            "form": declared["form"],
            "subjects": resolution.subjects,
            "lapsed": resolution.lapsed,
            "decisions_read": decisions.len(),
        }))
    }

    async fn decide(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let type_id = params.str("type")?;
        let form = params.str("form")?;
        let reason = params.str("reason")?;
        let given: Vec<String> = match params.opt_value("subjects") {
            Some(Value::Array(items)) if !items.is_empty() => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| params.invalid("subjects is a list of subject ids"))
                })
                .collect::<Result<_, _>>()?,
            _ => return Err(params.invalid("subjects is required: a list of subject ids")),
        };
        let slot = params.opt_str("slot")?;
        let not_this_type = match params.opt_value("not_this_type") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(params.invalid("not_this_type must be true or false")),
        };
        if slot.is_some() == not_this_type {
            return Err(params.invalid("give exactly one of slot and not_this_type"));
        }
        let namespace = token.namespace().as_str().to_owned();
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-find.sql"),
                vec![
                    text(&type_id),
                    text(&json!([namespace]).to_string()),
                    text(&namespace),
                    SqlValue::Null,
                ],
            ))
            .await?;
        drop(reader);
        let Some(row) = rows.first() else {
            return Err(params.refused(Refusal::new(
                "unknown_type",
                format!(
                    "{type_id} is not published in {namespace}; a decision is kept beside its type"
                ),
            )));
        };
        let type_digest = col_text(row, "digest")?;
        let bytes = checked_definition(row, "operation_type", &type_digest)?;
        let definition: OperationType = serde_json::from_slice(&bytes)
            .map_err(|e| RuntimeError::Internal(format!("operation type {type_id}: {e}")))?;
        if let Some(slot) = &slot {
            if definition.slot(slot).is_none() {
                return Err(params.refused(Refusal::new(
                    "unknown_slot",
                    format!("{type_id} v{} has no slot {slot}", definition.version),
                )));
            }
        }

        let declared =
            forms_read(registry, token, "forms.subjects", json!({ "form": form })).await?;
        let form_id = declared["form"]["form_id"]
            .as_str()
            .ok_or_else(|| RuntimeError::Internal("forms.subjects named no form_id".to_owned()))?
            .to_owned();
        let form_revision = declared["form"]["revision"]
            .as_str()
            .ok_or_else(|| RuntimeError::Internal("forms.subjects named no revision".to_owned()))?
            .to_owned();
        let ids: Vec<String> = declared["subjects"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect();
        let mut subjects: Vec<String> = Vec::new();
        for wanted in &given {
            let Some(id) = ids.iter().find(|id| fold(id) == fold(wanted)) else {
                return Err(params.refused(Refusal::new(
                    "unknown_subject",
                    format!("{form_id}@{form_revision} declares no subject {wanted}"),
                )));
            };
            if !subjects.contains(id) {
                subjects.push(id.clone());
            }
        }

        let decision_id = uuid::Uuid::now_v7().to_string();
        let decided_by = token.actor().id.clone();
        let now = now_us();
        let verb = params.verb.clone();
        let (unit_ns, unit_id, unit_type, unit_form) = (
            namespace.clone(),
            decision_id.clone(),
            type_id.clone(),
            form_id.clone(),
        );
        let (unit_subjects, unit_slot, unit_reason, unit_by) = (
            subjects.clone(),
            slot.clone(),
            reason.clone(),
            decided_by.clone(),
        );
        let (unit_version, unit_revision) = (definition.version, form_revision.clone());
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let earlier = writer
                    .query_all(stmt(
                        include_str!("../sql/decisions-for.sql"),
                        vec![text(&unit_ns), text(&unit_type), text(&unit_form)],
                    ))
                    .await?;
                let mut supersedes = Vec::new();
                for row in &earlier {
                    let named = subject_ids(row)?;
                    if named
                        .iter()
                        .any(|n| unit_subjects.iter().any(|s| fold(s) == fold(n)))
                    {
                        supersedes.push(col_text(row, "decision_id")?);
                    }
                }
                writer
                    .execute(stmt(
                        include_str!("../sql/decision-insert.sql"),
                        vec![
                            text(&unit_ns),
                            text(&unit_id),
                            text(&unit_type),
                            text(&unit_form),
                            text(&json!(unit_subjects).to_string()),
                            SqlValue::Integer(unit_version),
                            text(&unit_revision),
                            SqlValue::from_opt_text(unit_slot.as_deref()),
                            text(&unit_reason),
                            text(&unit_by),
                            SqlValue::Integer(now),
                            text(&json!(supersedes).to_string()),
                        ],
                    ))
                    .await?;
                Ok(boxed(json!(supersedes)))
            })
        });
        let out = self.runtime.sql().atomic_unit(op).await?;
        let supersedes = unit_value(out, &verb)?;
        Ok(json!({
            "decision": {
                "id": decision_id,
                "namespace": namespace,
                "type": {"id": type_id, "version": definition.version},
                "form": {"form_id": form_id, "revision": form_revision},
                "subjects": subjects,
                "slot": slot,
                "not_this_type": not_this_type,
                "reason": reason,
                "decided_by": decided_by,
                "decided_at": format_time(now),
                "supersedes": supersedes,
            }
        }))
    }
}

/// A read of the forms pack, made as the caller.
pub(crate) async fn forms_read(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    verb: &str,
    args: Value,
) -> Result<Value, RuntimeError> {
    Box::pin(registry.dispatch_with_identity(verb, args, Some(RequestIdentity::from_token(token))))
        .await
}

/// A document type's `forms.neighbourhood` reply, read in `namespace` when given and else in
/// the caller's, or none when the forms pack holds no document type by that id there. Every
/// caller refuses on none, so a type it cannot read is never taken as one with no lines; a reply
/// that is not a document type node is an error. Only the forms pack's own answer for a type it
/// holds no node of means none: any other refusal of the read (a malformed namespace, a namespace
/// the caller may not read) is returned as an error naming it, never reported as not loaded.
async fn document_type_node(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: Option<&str>,
    id: &str,
) -> Result<Option<Value>, RuntimeError> {
    let mut args = json!({ "node": format!("document_type:{id}") });
    if let Some(namespace) = namespace {
        args["namespace"] = json!(namespace);
    }
    match forms_read(registry, token, "forms.neighbourhood", args).await {
        Ok(reply) if reply["node"]["type"].as_str() == Some("document_type") => Ok(Some(reply)),
        Ok(reply) => Err(RuntimeError::Internal(format!(
            "forms.neighbourhood on document_type:{id} answered a node of type {}",
            reply["node"]["type"]
        ))),
        Err(RuntimeError::InvalidInput(message)) if message == not_loaded(id) => Ok(None),
        Err(RuntimeError::InvalidInput(message)) => Err(RuntimeError::Internal(format!(
            "forms.neighbourhood refused the read of document_type:{id}{}: {message}",
            namespace
                .map(|namespace| format!(" in {namespace}"))
                .unwrap_or_default()
        ))),
        Err(error) => Err(error),
    }
}

/// The refusal `forms.neighbourhood` gives when it holds no document type node by `id` in the
/// namespace read (khive-pack-forms `find_node`).
fn not_loaded(id: &str) -> String {
    format!("no document type \"{id}\" is loaded")
}

/// The requiring lines of each document type in `sought`, read in `namespace` where the type is
/// published, with the issuer class of each document type those lines require and the form
/// revisions whose lines were read (ADR-222 A8.3), and the forms of each sought type, which
/// the frontier checks (A12.1). Nothing is read when nothing is sought. A
/// type the forms pack does not return there is refused (`unknown_document_type`), as record
/// refuses it, so the frontier never reports an unreadable type as one that requires nothing.
async fn read_requiring(
    params: &Params,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    type_id: &str,
    sought: &BTreeSet<String>,
    named_forms: &BTreeMap<String, BTreeSet<String>>,
) -> Result<
    (
        Requiring,
        BTreeSet<(String, String)>,
        BTreeMap<String, BTreeSet<String>>,
    ),
    RuntimeError,
> {
    let unreadable = |document_type: &str| {
        params.refused(Refusal::new(
            "unknown_document_type",
            format!(
                "document type \"{document_type}\" is not loaded in the forms pack of {namespace}, where {type_id} is published, so the documents it requires cannot be listed; load it with forms.load"
            ),
        ))
    };
    let mut requiring = Requiring::default();
    let mut read = BTreeSet::new();
    let mut forms_of: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for document_type in sought {
        let reply = document_type_node(registry, token, Some(namespace), document_type)
            .await?
            .ok_or_else(|| unreadable(document_type))?;
        forms_of.insert(
            document_type.clone(),
            reply["node"]["forms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|form| form["form_id"].as_str().map(str::to_owned))
                .filter(|form| reads_form(named_forms, document_type, form))
                .collect(),
        );
        let mut lines = Vec::new();
        for row in reply["node"]["requires"].as_array().into_iter().flatten() {
            let (Some(form), Some(revision), Some(line), Some(item), Some(required)) = (
                row["form"].as_str(),
                row["revision"].as_str(),
                row["line"].as_str(),
                row["item"].as_str(),
                row["document_type"].as_str(),
            ) else {
                // A row the frontier cannot key would drop a requiring line unseen.
                return Err(RuntimeError::Internal(format!(
                    "document type {document_type} listed a requiring line without its form, revision, line, item or document type: {row}"
                )));
            };
            if !reads_form(named_forms, document_type, form) {
                continue;
            }
            read.insert((form.to_owned(), revision.to_owned()));
            lines.push(RequiringLine {
                form: form.to_owned(),
                revision: revision.to_owned(),
                line: line.to_owned(),
                item: item.to_owned(),
                document_type: required.to_owned(),
                necessity: row["necessity"].as_str().map(str::to_owned),
                group: row["group"].as_str().map(str::to_owned),
            });
        }
        requiring.lines.insert(document_type.clone(), lines);
    }
    let required: BTreeSet<String> = requiring
        .lines
        .values()
        .flatten()
        .map(|line| line.document_type.clone())
        .collect();
    for document_type in required {
        let reply = document_type_node(registry, token, Some(namespace), &document_type)
            .await?
            .ok_or_else(|| unreadable(&document_type))?;
        let issuer_class = reply["node"]["issuer_class"].as_str().map(str::to_owned);
        requiring.issuer_classes.insert(document_type, issuer_class);
    }
    Ok((requiring, read, forms_of))
}

/// Every printed item of a form's outline by id, however deep its sections nest, and each
/// one's place in printed order, the order the outline lists them in.
fn outline_items(
    outline: &Value,
    items: &mut HashMap<String, Value>,
    printed: &mut HashMap<String, usize>,
) {
    for entry in outline.as_array().into_iter().flatten() {
        if entry.get("section").is_some() {
            outline_items(&entry["contents"], items, printed);
        } else if let Some(id) = entry["id"].as_str() {
            let place = printed.len();
            printed.entry(id.to_owned()).or_insert(place);
            items.insert(id.to_owned(), entry.clone());
        }
    }
}

/// A field's `forms.neighbourhood` reply, read in `namespace`, or null when the forms pack holds
/// no form, field or term by that name there. Only the forms pack's own answer for a name it
/// holds no node of means null, so a field it cannot read is never taken as one no line states;
/// a reply that is not a field node is an error, and any other refusal of the read (a malformed
/// namespace, a namespace the caller may not read) is returned as an error naming the field and
/// the namespace.
async fn field_lines(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    field: &str,
) -> Result<Value, RuntimeError> {
    match forms_read(
        registry,
        token,
        "forms.neighbourhood",
        json!({ "node": field, "namespace": namespace }),
    )
    .await
    {
        Ok(reply) if reply["node"]["type"].as_str() == Some("field") => Ok(reply),
        Ok(reply) => Err(RuntimeError::Internal(format!(
            "forms.neighbourhood on field \"{field}\" in {namespace} answered a node of type {}",
            reply["node"]["type"]
        ))),
        Err(RuntimeError::InvalidInput(message)) if message == not_named(field.trim()) => {
            Ok(Value::Null)
        }
        Err(RuntimeError::InvalidInput(message)) => Err(RuntimeError::Internal(format!(
            "forms.neighbourhood refused the read of field \"{field}\" in {namespace}: {message}"
        ))),
        Err(error) => Err(error),
    }
}

/// The refusal `forms.neighbourhood` gives when it holds no form, field or term by `name` in
/// the namespace read (khive-pack-forms `find_node`).
fn not_named(name: &str) -> String {
    format!("no form, field or term is named \"{name}\"")
}

/// The lines a field reply says state the field (ADR-222 A2.8).
fn stated_by(reply: &Value) -> Vec<Value> {
    reply["stated_by"].as_array().cloned().unwrap_or_default()
}

/// Refuse a type whose slot names a kind, role or relation that is not a term of the
/// namespace by name or alias. The terms are read only when a slot names one.
async fn check_terms(
    params: &Params,
    compiled: &[Compiled],
    registry: &VerbRegistry,
    token: &NamespaceToken,
) -> Result<(), RuntimeError> {
    let mut named: Vec<(&str, &str, &str, &str)> = Vec::new();
    for type_ in compiled {
        for slot in &type_.definition.slots {
            for (list, term) in [
                ("kind", slot.kind.as_deref()),
                ("role", slot.role.as_deref()),
                (
                    "relation",
                    slot.defined_by.as_ref().map(|d| d.relation.as_str()),
                ),
            ] {
                if let Some(term) = term {
                    named.push((&type_.definition.id, &slot.name, list, term));
                }
            }
        }
    }
    if named.is_empty() {
        return Ok(());
    }
    let terms = Terms::from_reply(&forms_read(registry, token, "forms.terms", json!({})).await?);
    match named.iter().find(|(_, _, list, term)| !terms.knows(list, term)) {
        Some((type_id, slot, list, term)) => Err(params.refused(Refusal::new(
            "unknown_term",
            format!(
                "{type_id}: slot {slot} names the {list} \"{term}\", which is not a {list} of this namespace by name or alias; load it with forms.load"
            ),
        ))),
        None => Ok(()),
    }
}

fn subject_ids(row: &SqlRow) -> StorageResult<Vec<String>> {
    serde_json::from_str(&col_text(row, "subject_ids")?)
        .map_err(|e| corrupt(format!("column subject_ids: {e}")))
}

fn summary(type_: &Compiled) -> Value {
    json!({
        "id": type_.operation_type.id,
        "version": type_.operation_type.version,
        "digest": type_.operation_type.digest,
        "steps": type_
            .step_types
            .iter()
            .map(|step| json!({"id": step.id, "version": step.version, "digest": step.digest}))
            .collect::<Vec<_>>(),
    })
}

/// Refuse a requirement or product that names a field the forms pack does not hold, or names
/// it by anything but its canonical name in some case and spacing. Each distinct name is read
/// once, through `forms.neighbourhood`. Returns each field by its folded name: its canonical
/// name and its value type.
async fn read_fields(
    params: &Params,
    named: &BTreeSet<String>,
    registry: &VerbRegistry,
    token: &NamespaceToken,
) -> Result<BTreeMap<String, (String, String)>, RuntimeError> {
    let mut fields = BTreeMap::new();
    for field in named {
        let unknown = |why: &str| {
            params.refused(Refusal::new(
                "unknown_field",
                format!("field \"{field}\" {why}; load it with forms.load"),
            ))
        };
        let reply = match forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({ "node": field }),
        )
        .await
        {
            Ok(reply) => reply,
            Err(RuntimeError::InvalidInput(message)) => {
                return Err(unknown(&format!(
                    "is not a field of this namespace (forms.neighbourhood: {message})"
                )))
            }
            Err(error) => return Err(error),
        };
        if reply["node"]["type"].as_str() != Some("field") {
            return Err(unknown("names a forms node that is not a field"));
        }
        let canonical = reply["field"]["name"].as_str().unwrap_or_default();
        if fold(canonical) != fold(field) {
            return Err(unknown(&format!(
                "is not a canonical field name (it answers to \"{canonical}\")"
            )));
        }
        let value_type = reply["field"]["value_type"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        fields.insert(fold(canonical), (canonical.to_owned(), value_type));
    }
    Ok(fields)
}

/// Refuse a requirement whose value type is not its field's (ADR-222 A2.2), the fields being
/// those `read_fields` returned. A step type pinned from the namespace was checked when it was
/// published.
fn check_value_types(
    params: &Params,
    document: &Document,
    fields: &BTreeMap<String, (String, String)>,
) -> Result<(), RuntimeError> {
    for stored in document.step_types.iter().chain(
        document
            .operation_types
            .iter()
            .flat_map(|type_| type_.step_types.iter()),
    ) {
        let step_type: StepType = serde_json::from_slice(&stored.bytes)
            .map_err(|e| RuntimeError::Internal(format!("step type {}: {e}", stored.id)))?;
        for need in &step_type.requires {
            let held = fields
                .get(&fold(&need.field))
                .map(|(_, value_type)| value_type.as_str())
                .unwrap_or_default();
            if held != need.value_type {
                return Err(params.refused(Refusal::new(
                    "value_type_mismatch",
                    format!(
                        "{}: step {} requires {} as {}, but the field holds {held}",
                        step_type.id, step_type.name, need.field, need.value_type
                    ),
                )));
            }
        }
    }
    Ok(())
}

/// Refuse a source order that names a place the forms pack has not loaded (ADR-222 A2.6). A
/// place is a document type or system, named by its id; each is read once, through
/// `forms.neighbourhood` as `document_type:<id>`, as the caller.
async fn check_places(
    params: &Params,
    document: &Document,
    registry: &VerbRegistry,
    token: &NamespaceToken,
) -> Result<(), RuntimeError> {
    let Some((_, order)) = &document.source_order else {
        return Ok(());
    };
    for place in &order.places {
        let unknown = |why: &str| {
            params.refused(Refusal::new(
                "unknown_place",
                format!("place \"{place}\" {why}; load it with forms.load"),
            ))
        };
        if place.contains('@') {
            return Err(unknown(
                "names a form revision, and a place is a document type",
            ));
        }
        let reply = match forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({ "node": format!("document_type:{place}") }),
        )
        .await
        {
            Ok(reply) => reply,
            Err(RuntimeError::InvalidInput(message)) => {
                return Err(unknown(&format!(
                    "is not a document type of this namespace (forms.neighbourhood: {message})"
                )))
            }
            Err(error) => return Err(error),
        };
        if reply["node"]["type"].as_str() != Some("document_type") {
            return Err(unknown("names a forms node that is not a document type"));
        }
    }
    Ok(())
}

/// Refuse a step type, or a step given inside a type, whose document type the forms pack has
/// not loaded in the publishing namespace (ADR-222 A8.1a). Each type is read once, through
/// `forms.neighbourhood` as `document_type:<id>`, as the caller.
async fn check_document_types(
    params: &Params,
    document: &Document,
    registry: &VerbRegistry,
    token: &NamespaceToken,
) -> Result<(), RuntimeError> {
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for stored in document.step_types.iter().chain(
        document
            .operation_types
            .iter()
            .flat_map(|type_| type_.step_types.iter()),
    ) {
        let step_type: StepType = serde_json::from_slice(&stored.bytes)
            .map_err(|e| RuntimeError::Internal(format!("step type {}: {e}", stored.id)))?;
        if let Some(document_type) = step_type.document_type {
            named
                .entry(document_type)
                .or_insert_with(|| stored.id.clone());
        }
    }
    for (document_type, step_type) in &named {
        if document_type_node(registry, token, None, document_type)
            .await?
            .is_none()
        {
            return Err(params.refused(Refusal::new(
                "unknown_document_type",
                format!(
                    "step type {step_type} names the document type \"{document_type}\", which the forms pack has not loaded in this namespace; document types load before the operation types that name them, so load it with forms.load first"
                ),
            )));
        }
    }
    Ok(())
}

async fn insert_source_order(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    stored: &Stored,
    now: i64,
) -> StorageResult<()> {
    writer
        .execute(stmt(
            include_str!("../sql/source-order-insert.sql"),
            vec![
                text(namespace),
                SqlValue::Integer(stored.version),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    Ok(())
}

/// True when the namespace already holds this source order version with the same digest; a
/// different order under a held version is refused.
async fn held_order(
    writer: &mut dyn SqlWriter,
    verb: &str,
    namespace: &str,
    stored: &Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(stmt(
            include_str!("../sql/source-order-get.sql"),
            vec![text(namespace), SqlValue::Integer(stored.version)],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "source_order v{} is published with a different order ({held_digest}); publish a new version",
                    stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

async fn insert_namespace_list(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    stored: &Stored,
    now: i64,
) -> StorageResult<()> {
    writer
        .execute(stmt(
            include_str!("../sql/namespace-list-insert.sql"),
            vec![
                text(namespace),
                text(stored.kind),
                SqlValue::Integer(stored.version),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    Ok(())
}

/// True when the namespace already holds this version of the goal list or word list with the
/// same digest; a different list under a held version is refused.
async fn held_namespace_list(
    writer: &mut dyn SqlWriter,
    verb: &str,
    namespace: &str,
    stored: &Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(stmt(
            include_str!("../sql/namespace-list-get.sql"),
            vec![
                text(namespace),
                text(stored.kind),
                SqlValue::Integer(stored.version),
            ],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "{} v{} is published with a different list ({held_digest}); publish a new version",
                    stored.kind, stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

/// The newest goal list `namespace` publishes, read back against its digest, or none.
async fn newest_goal_list(
    runtime: &KhiveRuntime,
    namespace: &str,
) -> Result<Option<(String, GoalList)>, RuntimeError> {
    newest_namespace_list(runtime, namespace, "goal_list").await
}

/// The newest word list `namespace` publishes, read back against its digest, or none.
async fn newest_word_list(
    runtime: &KhiveRuntime,
    namespace: &str,
) -> Result<Option<(String, WordList)>, RuntimeError> {
    newest_namespace_list(runtime, namespace, "word_list").await
}

/// The newest version of `list` that `namespace` publishes, read back against its digest, or
/// none.
async fn newest_namespace_list<T: serde::de::DeserializeOwned>(
    runtime: &KhiveRuntime,
    namespace: &str,
    list: &str,
) -> Result<Option<(String, T)>, RuntimeError> {
    let mut reader = runtime.sql().reader().await?;
    let Some(row) = reader
        .query_row(stmt(
            include_str!("../sql/namespace-list-newest.sql"),
            vec![text(namespace), text(list)],
        ))
        .await?
    else {
        return Ok(None);
    };
    let held = col_text(&row, "digest")?;
    let bytes = col_bytes(&row, "list_bytes")?;
    if digest(&bytes) != held {
        return Err(corrupt(format!(
            "{list} v{} of {namespace} does not match its digest",
            col_i64(&row, "version")?
        ))
        .into());
    }
    let value: T = serde_json::from_slice(&bytes)
        .map_err(|e| RuntimeError::Internal(format!("{list} of {namespace}: {e}")))?;
    Ok(Some((held, value)))
}

fn stored_summary(stored: &Stored) -> Value {
    json!({"id": stored.id, "version": stored.version, "digest": stored.digest})
}

async fn insert_definition(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    stored: &Stored,
    now: i64,
) -> StorageResult<()> {
    writer
        .execute(stmt(
            include_str!("../sql/definition-insert.sql"),
            vec![
                text(namespace),
                text(&stored.id),
                SqlValue::Integer(stored.version),
                text(stored.kind),
                text(&stored.digest),
                SqlValue::Blob(stored.bytes.clone()),
                text(&stored.source),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    Ok(())
}

/// True when the definition is already stored with the same digest; a different digest under
/// the same id and version is refused.
async fn held_same(
    writer: &mut dyn SqlWriter,
    verb: &str,
    namespace: &str,
    stored: &crate::definition::Stored,
) -> StorageResult<bool> {
    let held = writer
        .query_row(stmt(
            include_str!("../sql/definition-get.sql"),
            vec![
                text(namespace),
                text(&stored.id),
                SqlValue::Integer(stored.version),
            ],
        ))
        .await?;
    let Some(row) = held else {
        return Ok(false);
    };
    if col_text(&row, "kind")? != stored.kind {
        return Err(refuse(
            verb,
            Refusal::new(
                "kind_conflict",
                format!("{} is published in {namespace} as another kind", stored.id),
            ),
        ));
    }
    let held_digest = col_text(&row, "digest")?;
    if held_digest != stored.digest {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "{} v{} is published with a different definition ({held_digest}); publish a new version",
                    stored.id, stored.version
                ),
            ),
        ));
    }
    // Names in vocabularies are not in the published bytes, so the same digest can come with
    // other names. A version keeps the names it was published with (A2.10).
    let held_source = col_opt_text(&row, "source_bytes")?.unwrap_or_default();
    if source_names(stored.kind, &stored.source) != source_names(stored.kind, &held_source) {
        return Err(refuse(
            verb,
            Refusal::new(
                "version_conflict",
                format!(
                    "{} v{} is published with other names in vocabularies; publish a new version to name it otherwise",
                    stored.id, stored.version
                ),
            ),
        ));
    }
    Ok(true)
}

fn source_names(kind: &str, source: &str) -> Vec<crate::graph::NameSpec> {
    serde_json::from_str::<Value>(source)
        .map(|source| crate::graph::names_in_source(kind, &source))
        .unwrap_or_default()
}

/// Writes a record and the actor whose call wrote it (ADR-222 A11.1), in the caller's unit.
async fn insert_record(
    writer: &mut dyn SqlWriter,
    operation_id: &str,
    namespace: &str,
    sequence: i64,
    record: &Prepared,
    now: i64,
    recorded_by: &str,
) -> StorageResult<()> {
    writer
        .execute(stmt(
            include_str!("../sql/record-insert.sql"),
            vec![
                text(operation_id),
                SqlValue::Integer(sequence),
                text(namespace),
                text(record.payload.kind()),
                text(&record.key),
                text(&record.digest),
                SqlValue::Blob(record.bytes.clone()),
                SqlValue::Integer(record.observed_at_us.unwrap_or(now)),
                SqlValue::Integer(now),
            ],
        ))
        .await?;
    writer
        .execute(stmt(
            include_str!("../sql/record-actor-insert.sql"),
            vec![
                text(operation_id),
                SqlValue::Integer(sequence),
                text(namespace),
                text(recorded_by),
            ],
        ))
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;
