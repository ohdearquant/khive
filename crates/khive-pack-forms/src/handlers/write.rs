//! The forms write verbs. Each stages its whole change and commits it in one
//! transaction, so a refused or failed write leaves nothing behind.

use std::collections::{HashMap, HashSet};

use khive_runtime::{entity_key_conflict, RuntimeError};
use khive_storage::Entity;
use khive_types::{Details, EdgeRelation, KhiveError};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::lines::{
    check_subjects, constraint_specs, constraints_prop, declared_in, declared_on, line_props,
    refuse_role, roles_text, subject_props, subject_specs, term_specs, KnownTerms,
};
use super::params::{self, Args};
use super::views::{field_reply, nearest};
use super::{computed, rule_origin, Ctx};

#[path = "write_item_selector.rs"]
mod item_selectors;
#[path = "write_proposed_field.rs"]
mod proposed;
#[path = "replay_necessity.rs"]
pub(super) mod replay_necessity;
#[path = "write_replay_stage.rs"]
mod replay_stage;
#[path = "write_replay_units.rs"]
mod replay_units;
#[path = "write_premises.rs"]
mod rule_premises;
#[path = "write_sections.rs"]
mod sections;
#[path = "write_attempts.rs"]
mod write_attempts;
use crate::store::{
    aliases, document_type_entity_key, document_type_key, field_name_key, form_key,
    form_revision_entity_key, invalid, is_general, is_system, issuer_entity_key, known_as_of,
    known_as_value, label, lost_error, pending_premise, pending_premises, prop, prop_text, props,
    quoted_names, scalar, strings, type_of, wording_key, wordings, DocumentReads, Graph, Writes,
    FORM_KEY_SEPARATOR, GRAPH_RELATIONS,
};
use crate::text::normalize;
use crate::vocab::{
    self, COMPARISONS, DOCUMENT_TYPE, FIELD, FIELD_VALUE, FORM, FORM_ISSUER, FORM_ITEM, FORM_RULE,
    FORM_SECTION, FORM_SUBJECT, FORM_TERM, ITEM_KINDS, LINE_RELATIONS, ORIGINS, TERM_LISTS,
    VALUE_TYPES,
};
use replay_stage::stage_replay;
pub(crate) use replay_units::refuse_while_replaying;
use replay_units::{ReplayIds, ReplayLimits};
use sections::stage_sections;
use write_attempts::{attempts, attempts_reading};

/// The format tag of an export document, checked by replay.
pub(crate) const FORMAT: &str = "khive.forms/1";
/// The note kind that records a decision about what a wording means.
pub(crate) const DECISION: &str = "decision";
/// The properties a decision note carries; export and replay keep exactly these.
pub(crate) const LOG_KEYS: [&str; 7] = [
    "verb",
    "field",
    "wording",
    "form",
    "shared_name",
    "existing_name",
    "new_name",
];

/// The most values an exclusive choice field holds. Each pair of its values is
/// linked, so the bound keeps one load's links (48 values: 1,128) well inside
/// one transaction.
pub(crate) const MAX_EXCLUSIVE_VALUES: usize = 48;

/// An entity other than the field being written that holds the claim on a
/// wording.
struct Holder {
    entity: Entity,
    /// Whether it answers to the wording. One that does not is a field that
    /// keeps the claim on a former name.
    answers: bool,
}

/// The entity other than `field` that holds the claim on `wording`. A field
/// that answers to the wording but did not in `graph`, the namespace as this
/// write read it, was given the wording after that read: the write lost to it
/// and reads again. A holder that already answered to it as read, or that is
/// no field, answers the same on any read, so it is returned.
async fn wording_holder(
    ctx: &Ctx<'_>,
    graph: &Graph,
    wording: &str,
    field: Option<Uuid>,
) -> Result<Option<Holder>, RuntimeError> {
    let key = wording_key(wording);
    let folded = normalize(wording);
    let holder = ctx
        .runtime
        .get_entity_by_key(ctx.token, "concept", &key)
        .await?
        .filter(|holder| Some(holder.id) != field);
    let Some(entity) = holder else {
        return Ok(None);
    };
    if !wordings(&entity).contains(&folded) {
        return Ok(Some(Holder {
            entity,
            answers: false,
        }));
    }
    let as_read = graph
        .get(entity.id)
        .is_some_and(|read| wordings(read).contains(&folded));
    if as_read || type_of(&entity) != FIELD {
        return Ok(Some(Holder {
            entity,
            answers: true,
        }));
    }
    Err(lost_error(
        &key,
        "a field that answers to the wording holds its claim",
    ))
}

fn holder_name(graph: &Graph, holder: &Entity) -> String {
    graph
        .get(holder.id)
        .map_or_else(|| holder.name.clone(), |field| field.name.clone())
}

/// The warning for an alias of `field` that `holder` keeps.
fn alias_held_warning(graph: &Graph, alias: &str, holder: &Holder, field: &str) -> String {
    let name = holder_name(graph, &holder.entity);
    if holder.answers {
        format!(
            "\"{alias}\" already names \"{name}\", so it was not added as an alias of \"{field}\""
        )
    } else {
        format!("\"{alias}\" was a name of field \"{name}\", so it was not added as an alias of \"{field}\"")
    }
}

/// Refuse `name` for a field other than `field` when another entity holds its
/// claim: one that answers to it, or a field that keeps a former name, which
/// is not given to another.
async fn refuse_former_name(
    ctx: &Ctx<'_>,
    graph: &Graph,
    name: &str,
    field: Option<Uuid>,
) -> Result<(), RuntimeError> {
    match wording_holder(ctx, graph, name, field).await? {
        Some(holder) if holder.answers => Err(invalid(format!(
            "field_name_taken: \"{name}\" already names \"{}\"",
            holder_name(graph, &holder.entity)
        ))),
        Some(holder) => Err(invalid(format!(
            "field_name_taken: \"{name}\" was a name of field \"{}\", which keeps it",
            holder_name(graph, &holder.entity)
        ))),
        None => Ok(()),
    }
}

/// Drop each alias of a new field whose claim another field keeps, with a
/// warning, as an alias a live field answers to is dropped.
async fn drop_claimed_aliases(
    ctx: &Ctx<'_>,
    graph: &Graph,
    spec: &mut FieldSpec,
    warnings: &mut Vec<String>,
) -> Result<(), RuntimeError> {
    let name = normalize(&spec.name);
    let mut kept = Vec::new();
    for alias in std::mem::take(&mut spec.aliases) {
        if normalize(&alias) != name {
            if let Some(holder) = wording_holder(ctx, graph, &alias, None).await? {
                warnings.push(alias_held_warning(graph, &alias, &holder, &spec.name));
                continue;
            }
        }
        kept.push(alias);
    }
    spec.aliases = kept;
    Ok(())
}

/// Stage a new field's claims on its name and each of its aliases.
fn claim_field_wordings(writes: &mut Writes, field: Uuid, spec: &FieldSpec) {
    let mut seen = HashSet::new();
    for wording in std::iter::once(&spec.name).chain(&spec.aliases) {
        let folded = normalize(wording);
        if !folded.is_empty() && seen.insert(folded) {
            writes.add_key(field, wording_key(wording));
        }
    }
}

fn map<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

struct FieldSpec {
    name: String,
    definition: String,
    value_type: String,
    aliases: Vec<String>,
    values: Vec<(String, String)>,
    exclusive: bool,
    /// How the field's answers compare when a constraint holds two lines to
    /// match or differ; `exact` when not stated.
    comparison: Option<String>,
    /// The field's names in vocabularies, as (vocabulary, name).
    known_as: Vec<(String, String)>,
    /// The broader field every answer to this one also answers (ADR-223 A1.1).
    narrows: Option<String>,
    /// The roles of the subjects a line binding the field may be about; empty
    /// when a line about any subject may bind it.
    roles: Vec<String>,
}

/// The operation pack's node types (ADR-222 section 2). A vocabulary may not
/// be named after one (A2.5): the operation pack's names in a vocabulary are
/// keyed `operation/<vocabulary>/...` beside its nodes' `operation/<node type>/...`.
const RESERVED_VOCABULARIES: [&str; 14] = [
    "operation_type",
    "variant",
    "slot",
    "step_type",
    "requirement",
    "rule",
    "named_condition",
    "gap_code",
    "act_type",
    "status_word",
    "purpose",
    "confidence",
    "vocabulary",
    "frontier_kind",
];

fn known_as_spec(obj: &Args, field: &str) -> Result<Vec<(String, String)>, RuntimeError> {
    let mut known_as: Vec<(String, String)> = Vec::new();
    for entry in params::list(obj, "known_as")? {
        let entry = params::entry(entry, "known_as")?;
        let vocabulary = params::text(entry, "vocabulary")?;
        let name = params::text(entry, "name")?;
        // The key joins vocabulary and name with '/field/', so a '/' in the vocabulary
        // could make two pairs one key.
        if vocabulary.contains('/') {
            return Err(invalid(format!(
                "field \"{field}\" names vocabulary \"{vocabulary}\", which contains '/'; a vocabulary name has no '/'"
            )));
        }
        if RESERVED_VOCABULARIES
            .iter()
            .any(|reserved| normalize(reserved) == normalize(&vocabulary))
        {
            return Err(invalid(format!(
                "reserved_vocabulary: field \"{field}\" names vocabulary \"{vocabulary}\", which is an operation node type; name the vocabulary otherwise"
            )));
        }
        let key = field_name_key(&vocabulary, &name);
        if !known_as.iter().any(|(v, n)| field_name_key(v, n) == key) {
            known_as.push((vocabulary, name));
        }
    }
    Ok(known_as)
}

/// Refuse a name in a vocabulary that another field holds, in the store or
/// earlier in this document, and stage the key of each name `field` does not
/// hold yet (ADR-222 A2.5). `claimed` maps each key the document gives to the
/// field it gives it to.
async fn claim_known_as(
    ctx: &Ctx<'_>,
    graph: &Graph,
    writes: &mut Writes,
    claimed: &mut HashMap<String, String>,
    field: Uuid,
    field_name: &str,
    names: &[(String, String)],
) -> Result<(), RuntimeError> {
    for (vocabulary, name) in names {
        let key = field_name_key(vocabulary, name);
        if let Some(other) = claimed.insert(key.clone(), field_name.to_owned()) {
            return Err(invalid(format!(
                "the document gives \"{name}\" in vocabulary \"{vocabulary}\" to fields \"{other}\" and \"{field_name}\"; a name in a vocabulary names one field"
            )));
        }
        match ctx
            .runtime
            .get_entity_by_key(ctx.token, "concept", &key)
            .await?
        {
            Some(holder) if holder.id == field => {}
            Some(holder) => {
                let held_by = graph
                    .get(holder.id)
                    .map_or_else(|| holder.name.clone(), |f| f.name.clone());
                return Err(invalid(format!(
                    "field \"{field_name}\" is known in vocabulary \"{vocabulary}\" as \"{name}\", which already names field \"{held_by}\""
                )));
            }
            None => writes.add_key(field, key),
        }
    }
    Ok(())
}

/// Only forms.load takes a field's names in vocabularies.
fn refuse_known_as(spec: &FieldSpec) -> Result<(), RuntimeError> {
    if spec.known_as.is_empty() {
        Ok(())
    } else {
        Err(invalid(format!(
            "field \"{}\" gives known_as, which forms.load takes; load the field in a form document",
            spec.name
        )))
    }
}

/// Only forms.load takes the roles a field is declared for.
fn refuse_roles(spec: &FieldSpec) -> Result<(), RuntimeError> {
    if spec.roles.is_empty() {
        Ok(())
    } else {
        Err(invalid(format!(
            "field \"{}\" gives roles, which forms.load takes; load the field in a form document",
            spec.name
        )))
    }
}

/// The roles a loaded field is declared for; empty when it is declared for none.
fn roles_of(field: &Entity) -> Vec<String> {
    strings(prop(field, "roles"))
}

/// Write each role a document declares a field for under the role's canonical
/// name, refusing a role that is not a loaded role or that the field lists twice.
fn canonical_roles(spec: &mut FieldSpec, known: &KnownTerms) -> Result<(), RuntimeError> {
    let mut seen = HashSet::new();
    for role in spec.roles.iter_mut() {
        let Some(name) = known.get(&("role".to_owned(), normalize(role))) else {
            return Err(invalid(format!(
                "field \"{}\" is declared for the role \"{role}\", which is not a loaded role; list it under terms",
                spec.name
            )));
        };
        if !seen.insert(normalize(name)) {
            return Err(invalid(format!(
                "field \"{}\" lists the role \"{role}\" twice",
                spec.name
            )));
        }
        *role = name.clone();
    }
    Ok(())
}

/// Whether two lists of roles hold the same roles, in any order.
fn same_roles(a: &[String], b: &[String]) -> bool {
    let fold =
        |roles: &[String]| -> HashSet<String> { roles.iter().map(|r| normalize(r)).collect() };
    fold(a) == fold(b)
}

/// Only forms.load takes the field a field narrows.
fn refuse_narrows(spec: &FieldSpec) -> Result<(), RuntimeError> {
    if spec.narrows.is_none() {
        Ok(())
    } else {
        Err(invalid(format!(
            "field \"{}\" gives narrows, which forms.load takes; load the field in a form document",
            spec.name
        )))
    }
}

/// The field `spec`'s `narrows` names, checked as ADR-223 A1.2 asks, or `None` when `field`
/// already narrows it. `fields` holds the fields listed earlier in the document by folded
/// wording, `value_types` the value type of each field the document loads, and `staged` the
/// narrows the document has staged so far, from the narrower field to the broader one.
fn narrows_target(
    graph: &Graph,
    fields: &HashMap<String, Slot>,
    value_types: &HashMap<Uuid, String>,
    staged: &HashMap<Uuid, Uuid>,
    spec: &FieldSpec,
    field: Uuid,
    target: &str,
) -> Result<Option<Uuid>, RuntimeError> {
    let name = &spec.name;
    let refused = |why: String| invalid(format!("field \"{name}\" narrows \"{target}\", {why}"));
    let itself = || refused("which is the field itself; a field narrows another field".to_owned());
    if normalize(target) == normalize(name) {
        return Err(itself());
    }
    let broader = match fields.get(&normalize(target)) {
        Some(Some((id, _))) => *id,
        Some(None) => return Err(refused(
            "which this document leaves undecided; decide it with forms.same or forms.split first"
                .to_owned(),
        )),
        None => match graph.owners(target, None).as_slice() {
            [] => {
                return Err(refused(
                    "which is neither loaded nor listed earlier in the document".to_owned(),
                ))
            }
            [one] if is_general(one) => {
                return Err(refused(
                    "which is a general wording; a field narrows an ordinary field".to_owned(),
                ))
            }
            [one] => one.id,
            many => {
                return Err(refused(format!(
                    "which names several fields ({}); a field narrows one field",
                    quoted_names(many)
                )))
            }
        },
    };
    if broader == field {
        return Err(itself());
    }
    let held = value_types
        .get(&broader)
        .cloned()
        .or_else(|| graph.get(broader).and_then(|f| prop_text(f, "value_type")));
    if held.as_deref() != Some(spec.value_type.as_str()) {
        return Err(refused(format!(
            "whose value_type is {}, not {}; a field narrows a field of its own value type",
            held.as_deref().unwrap_or("unknown"),
            spec.value_type
        )));
    }
    let broader_of = |at: Uuid| staged.get(&at).copied().or_else(|| graph.broader_of(at));
    if let Some(current) = broader_of(field) {
        if current == broader {
            return Ok(None);
        }
        let current = graph
            .get(current)
            .map_or_else(|| current.to_string(), |f| f.name.clone());
        return Err(invalid(format!(
            "field \"{name}\" already narrows \"{current}\"; a field narrows at most one field"
        )));
    }
    // A narrows that would close a cycle is refused, so a walk up the chain ends.
    let mut seen = HashSet::new();
    let mut next = Some(broader);
    while let Some(at) = next {
        if at == field {
            return Err(refused("which would close a cycle of narrows".to_owned()));
        }
        if !seen.insert(at) {
            break;
        }
        next = broader_of(at);
    }
    Ok(Some(broader))
}

fn field_spec(obj: &Args) -> Result<FieldSpec, RuntimeError> {
    let name = params::text(obj, "name")?;
    let value_type = params::one_of(params::text(obj, "value_type")?, "value_type", &VALUE_TYPES)?;
    let mut values = Vec::new();
    for value in params::list(obj, "values")? {
        let value = params::entry(value, "value")?;
        values.push((
            params::text(value, "name")?,
            params::text(value, "definition")?,
        ));
    }
    if !values.is_empty() && value_type != "choice" {
        return Err(invalid(format!(
            "field \"{name}\" lists values, so its value_type must be choice"
        )));
    }
    let exclusive = obj
        .get("exclusive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    refuse_exclusive_size(&name, exclusive, values.len())?;
    Ok(FieldSpec {
        known_as: known_as_spec(obj, &name)?,
        narrows: params::opt_text(obj, "narrows")?,
        roles: params::string_list(obj, "roles")?,
        definition: params::text(obj, "definition")?,
        aliases: params::string_list(obj, "aliases")?,
        comparison: params::opt_text(obj, "comparison")?
            .map(|c| params::one_of(c, "comparison", &COMPARISONS))
            .transpose()?,
        exclusive,
        name,
        value_type,
        values,
    })
}

/// An exclusive field links every pair of its values, so its size is bounded
/// before the pairs are staged.
fn refuse_exclusive_size(name: &str, exclusive: bool, count: usize) -> Result<(), RuntimeError> {
    if exclusive && count > MAX_EXCLUSIVE_VALUES {
        return Err(invalid(format!(
            "field \"{name}\" is exclusive and has {count} values; an exclusive field holds at most {MAX_EXCLUSIVE_VALUES}, since each pair of its values is linked"
        )));
    }
    Ok(())
}

/// Whether any two of these values already exclude each other.
fn competing(graph: &Graph, values: &[Uuid]) -> bool {
    values.iter().any(|value| {
        graph
            .either(*value, EdgeRelation::CompetesWith)
            .iter()
            .any(|other| values.contains(other))
    })
}

/// The canonical name first, then each further wording once.
fn alias_list(name: &str, extra: &[String]) -> Vec<String> {
    let mut out = vec![name.to_owned()];
    let mut seen = vec![normalize(name)];
    for alias in extra {
        let folded = normalize(alias);
        if !folded.is_empty() && !seen.contains(&folded) {
            seen.push(folded);
            out.push(alias.clone());
        }
    }
    out
}

/// Drop each alias another live field already answers to, with a warning.
fn keep_free_aliases(graph: &Graph, spec: &mut FieldSpec, warnings: &mut Vec<String>) {
    let name = spec.name.clone();
    spec.aliases.retain(|alias| {
        let owners = graph.owners(alias, None);
        if owners.is_empty() || normalize(alias) == normalize(&name) {
            true
        } else {
            warnings.push(format!(
                "\"{alias}\" already names {}, so it was not added as an alias of \"{name}\"",
                quoted_names(&owners)
            ));
            false
        }
    });
}

/// Whether `alias` is free to become an alias of `field`: no other live field
/// answers to it. Warns when it is not.
fn free_alias(graph: &Graph, field: &Entity, alias: &str, warnings: &mut Vec<String>) -> bool {
    let others = graph.owners(alias, Some(field.id));
    if others.is_empty() {
        return true;
    }
    warnings.push(format!(
        "\"{alias}\" already names {}, so it was not added as an alias of \"{}\"",
        quoted_names(&others),
        field.name
    ));
    false
}

/// The aliases a document gives a field it reuses that the field does not
/// answer to yet. An alias another live field answers to is warned about and
/// dropped from the document, so no item of it reaches the field through it.
fn new_aliases(
    graph: &Graph,
    field: &Entity,
    spec: &mut FieldSpec,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let mut known = wordings(field);
    let mut added = Vec::new();
    spec.aliases.retain(|alias| {
        let folded = normalize(alias);
        if folded.is_empty() || known.contains(&folded) {
            return true;
        }
        if !free_alias(graph, field, alias, warnings) {
            return false;
        }
        known.push(folded);
        added.push(alias.clone());
        true
    });
    added
}

/// Stage a new field with its values; returns its id and its values by folded name.
fn stage_field(
    writes: &mut Writes,
    spec: &FieldSpec,
) -> Result<(Uuid, HashMap<String, Uuid>), RuntimeError> {
    let mut properties = map([
        ("definition", json!(spec.definition)),
        ("value_type", json!(spec.value_type)),
        ("aliases", json!(alias_list(&spec.name, &spec.aliases))),
    ]);
    if let Some(comparison) = &spec.comparison {
        properties.insert("comparison".to_owned(), json!(comparison));
    }
    if !spec.known_as.is_empty() {
        properties.insert("known_as".to_owned(), known_as_value(&spec.known_as));
    }
    if !spec.roles.is_empty() {
        properties.insert("roles".to_owned(), json!(spec.roles));
    }
    let field = writes.create_entity(FIELD, &spec.name, None, properties)?;
    let mut values = HashMap::new();
    let mut ordered = Vec::new();
    for (index, (name, definition)) in spec.values.iter().enumerate() {
        let folded = normalize(name);
        if values.contains_key(&folded) {
            return Err(invalid(format!(
                "field \"{}\" lists the value \"{name}\" twice",
                spec.name
            )));
        }
        let value = writes.create_entity(
            FIELD_VALUE,
            name,
            None,
            map([
                ("definition", json!(definition)),
                ("order", json!(index + 1)),
            ]),
        )?;
        writes.link(field, EdgeRelation::Contains, value);
        values.insert(folded, value);
        ordered.push(value);
    }
    if spec.exclusive {
        for (i, first) in ordered.iter().enumerate() {
            for second in &ordered[i + 1..] {
                writes.link(*first, EdgeRelation::CompetesWith, *second);
            }
        }
    }
    Ok((field, values))
}

struct ItemSpec {
    label: String,
    description: Option<String>,
    page: Value,
    order: Value,
    item_kind: String,
    /// What the line does with its field: asks, states or requires.
    relation: String,
    /// Who writes the line; a stating line has nobody.
    filled_by: Option<String>,
    /// The id of the document type a requires line takes.
    requires: Option<String>,
    section: Option<String>,
    widget: Option<Value>,
}

fn item_spec(obj: &Args) -> Result<ItemSpec, RuntimeError> {
    let description = match obj.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(invalid("description must be a string")),
    };
    let widget = match obj.get("widget") {
        None | Some(Value::Null) => None,
        Some(widget @ Value::Object(_)) => Some(widget.clone()),
        Some(_) => return Err(invalid("widget must be an object such as {name, rect}")),
    };
    let label = params::text(obj, "label")?;
    let item_kind = params::one_of(params::text(obj, "item_kind")?, "item_kind", &ITEM_KINDS)?;
    let relation = params::one_of(
        params::opt_text(obj, "relation")?.unwrap_or_else(|| "asks".to_owned()),
        "relation",
        &LINE_RELATIONS,
    )?;
    let requires = params::opt_text(obj, "document_type")?;
    let given = |key: &str| obj.get(key).is_some_and(|v| !v.is_null());
    match relation.as_str() {
        "states" => {
            // A stating line is a value every document of the type carries:
            // nobody fills it in and nothing makes it necessary, so a document
            // that says otherwise is refused rather than read past.
            for (key, why) in [
                ("filled_by", "no subject fills it in"),
                ("necessity", "it has no necessity"),
                ("group", "it belongs to no one_of group"),
                (
                    "known_to",
                    "no subject holds its value apart from the document",
                ),
                ("document_type", "it takes no attached document"),
            ] {
                if given(key) {
                    return Err(invalid(format!(
                        "item \"{label}\" states its field, so {why}; drop {key}"
                    )));
                }
            }
            if !vocab::item_needs_field(&item_kind) {
                return Err(invalid(format!(
                    "item \"{label}\" states a field, so it is a text, choice or signature item, not {item_kind}"
                )));
            }
        }
        "computes" => {
            // A computing line follows from other lines of its revision: nobody
            // fills it in, so it is never asked (ADR-223 A12.2).
            for (key, why) in [
                ("filled_by", "no subject fills it in"),
                ("necessity", "it has no necessity"),
                ("group", "it belongs to no one_of group"),
                (
                    "known_to",
                    "no subject holds its value apart from the document",
                ),
                ("document_type", "it takes no attached document"),
                ("selects", "it is never answered, so it selects nothing"),
            ] {
                if given(key) {
                    return Err(invalid(format!(
                        "item \"{label}\" computes its field, so {why}; drop {key}"
                    )));
                }
            }
            if item_kind != "text" && item_kind != "choice" {
                return Err(invalid(format!(
                    "item \"{label}\" computes a field, so it is a text or choice item, not {item_kind}"
                )));
            }
        }
        "requires" => {
            if item_kind != "attachment" {
                return Err(invalid(format!(
                    "item \"{label}\" requires an attached document, so its item_kind is attachment"
                )));
            }
            if requires.is_none() {
                return Err(invalid(format!(
                    "item \"{label}\" requires an attached document; name its type (document_type)"
                )));
            }
        }
        _ => {
            if requires.is_some() {
                return Err(invalid(format!(
                    "item \"{label}\" names a document type, which only a requires line takes"
                )));
            }
        }
    }
    let filled_by = match relation.as_str() {
        "states" | "computes" => None,
        _ => Some(params::text(obj, "filled_by")?),
    };
    Ok(ItemSpec {
        label,
        description,
        page: params::number(obj, "page")?,
        order: params::number(obj, "order")?,
        item_kind,
        relation,
        filled_by,
        requires,
        section: params::opt_text(obj, "section")?,
        widget,
    })
}

/// A requires line takes a document of a loaded type other than its own
/// form's. Refusing an unloaded target means two types that require each
/// other cannot both load.
fn check_requires(graph: &Graph, spec: &ItemSpec, own_type: &str) -> Result<(), RuntimeError> {
    let Some(target) = &spec.requires else {
        return Ok(());
    };
    if target == own_type {
        return Err(invalid(format!(
            "item \"{}\" requires a document of its own form's type \"{target}\"; a document is not attached to itself",
            spec.label
        )));
    }
    if graph.document_type_by_id(target).is_none() {
        return Err(invalid(format!(
            "item \"{}\" requires a document of type \"{target}\", which is not loaded; load a document of that type first",
            spec.label
        )));
    }
    Ok(())
}

/// A document type as a document declares it. A system is an outside
/// system's record schema: it has no origin, since nobody brings it in, and
/// its lines only state.
struct TypeSpec {
    id: String,
    name: String,
    origin: Option<String>,
    system: bool,
    issuer_class: Option<String>,
}

fn type_spec(doc: &Args) -> Result<Option<TypeSpec>, RuntimeError> {
    let Some(obj) = params::object(doc, "document_type")? else {
        return Ok(None);
    };
    let id = params::text(obj, "id")?;
    let system = match obj.get("system") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(system)) => *system,
        Some(_) => return Err(invalid("document_type.system must be true or false")),
    };
    let origin = params::opt_text(obj, "origin")?;
    let origin = match (system, origin) {
        (true, Some(_)) => {
            return Err(invalid(format!(
                "document type \"{id}\" is a system, so it has no origin; drop origin"
            )))
        }
        (true, None) => None,
        (false, None) => {
            return Err(invalid(format!(
                "document type \"{id}\" needs an origin, one of {}, or system: true",
                ORIGINS.join(", ")
            )))
        }
        (false, Some(origin)) => Some(params::one_of(origin, "origin", &ORIGINS)?),
    };
    Ok(Some(TypeSpec {
        name: params::text(obj, "name")?,
        issuer_class: params::opt_text(obj, "issuer_class")?,
        id,
        origin,
        system,
    }))
}

fn type_props(spec: &TypeSpec) -> Map<String, Value> {
    let mut props = map([("document_type_id", json!(spec.id))]);
    match &spec.origin {
        Some(origin) => props.insert("origin".to_owned(), json!(origin)),
        None => props.insert("system".to_owned(), json!(true)),
    };
    if let Some(issuer_class) = &spec.issuer_class {
        props.insert("issuer_class".to_owned(), json!(issuer_class));
    }
    props
}

/// A system's record only states what it holds: nobody fills a line of it in
/// and it attaches nothing.
fn check_system_line(spec: &ItemSpec, system: Option<&str>) -> Result<(), RuntimeError> {
    match system {
        Some(own_type) if spec.relation != "states" => Err(invalid(format!(
            "item \"{}\" {} its field, but document type \"{own_type}\" is a system, whose lines only state",
            spec.label, spec.relation
        ))),
        _ => Ok(()),
    }
}

fn is_minted(document_type: &Entity) -> bool {
    prop(document_type, "minted").and_then(Value::as_bool) == Some(true)
}

fn item_key(form_key: &str, spec: &ItemSpec) -> String {
    item_selectors::key(form_key, &spec.order, &spec.label)
}

fn item_props(spec: &ItemSpec, form_key: &str) -> Map<String, Value> {
    let mut props = map([
        ("label", json!(spec.label)),
        ("page", spec.page.clone()),
        ("order", spec.order.clone()),
        ("item_kind", json!(spec.item_kind)),
        ("form_key", json!(form_key)),
    ]);
    if let Some(filled_by) = &spec.filled_by {
        props.insert("filled_by".to_owned(), json!(filled_by));
    }
    if spec.relation != "asks" {
        props.insert("relation".to_owned(), json!(spec.relation));
    }
    if let Some(requires) = &spec.requires {
        props.insert("document_type".to_owned(), json!(requires));
    }
    if let Some(widget) = &spec.widget {
        props.insert("widget".to_owned(), widget.clone());
    }
    props
}

fn graph_values(graph: &Graph, field: Uuid) -> HashMap<String, Uuid> {
    graph
        .values_of_field(field)
        .into_iter()
        .filter_map(|value| graph.get(value).map(|e| (normalize(&e.name), value)))
        .collect()
}

fn relation_named(name: &str) -> Result<EdgeRelation, RuntimeError> {
    GRAPH_RELATIONS
        .iter()
        .copied()
        .find(|relation| relation.as_str() == name)
        .ok_or_else(|| invalid(format!("\"{name}\" is not a forms relation")))
}

/// The relations a document states between forms: the only ones a form keeps pending.
const FORM_RELATIONS: [&str; 4] = ["competes_with", "composed_with", "precedes", "depends_on"];

/// Refuse a form node's `relations_pending` unless every entry is what `forms.load` keeps:
/// a relation between forms and the form it waits for.
fn check_replay_pending(key: &str, pending: &Value) -> Result<(), RuntimeError> {
    let entries = pending.as_array().ok_or_else(|| {
        invalid(format!(
            "node {key} has relations_pending that is not a list"
        ))
    })?;
    for entry in entries {
        let relation = entry.get("relation").and_then(Value::as_str);
        let form = entry.get("form").and_then(Value::as_str);
        match (relation, form) {
            (Some(relation), Some(form))
                if FORM_RELATIONS.contains(&relation) && !form.trim().is_empty() => {}
            _ => {
                return Err(invalid(format!(
                    "node {key} has a pending relation forms.load would not keep: {entry}; each names one of {} and the form it waits for",
                    FORM_RELATIONS.join(", ")
                )))
            }
        }
    }
    Ok(())
}

/// Whether `spec`, written `form_id` or `form_id@revision` as a relation names its target,
/// names the form revision `form_id`@`revision`. The same reading as `Graph::find_form`.
fn names_form(spec: &str, form_id: &str, revision: &str) -> bool {
    match spec.rsplit_once(FORM_KEY_SEPARATOR) {
        Some((id, rev)) => id == form_id && rev == revision,
        None => spec == form_id,
    }
}

/// Whether a relation's target can wait for a later load: it is written as a form id, names no
/// loaded form and is not the form this load writes.
fn waits_for_load(graph: &Graph, target: &str, form_id: &str, revision: &str) -> bool {
    Uuid::parse_str(target).is_err()
        && !names_form(target, form_id, revision)
        && !graph.of_type(FORM).into_iter().any(|form| {
            match (prop_text(form, "form_id"), prop_text(form, "revision")) {
                (Some(id), Some(rev)) => names_form(target, &id, &rev),
                _ => false,
            }
        })
}

#[derive(Default)]
struct Counts {
    forms: usize,
    document_types: usize,
    issuers: usize,
    sections: usize,
    items: usize,
    fields: usize,
    fields_reused: usize,
    aliases_added: usize,
    values: usize,
    rules: usize,
    relations: usize,
    relations_pending: usize,
    relations_completed: usize,
    subjects: usize,
    terms: usize,
}

impl Counts {
    fn to_json(&self) -> Value {
        json!({
            "forms": self.forms,
            "document_types": self.document_types,
            "issuers": self.issuers,
            "sections": self.sections,
            "items": self.items,
            "fields": self.fields,
            "fields_reused": self.fields_reused,
            "aliases_added": self.aliases_added,
            "values": self.values,
            "rules": self.rules,
            "relations": self.relations,
            "relations_pending": self.relations_pending,
            "relations_completed": self.relations_completed,
            "subjects": self.subjects,
            "terms": self.terms,
        })
    }
}

/// A document field: ready with its id and values, or blocked by a live field
/// of the same name and another meaning.
type Slot = Option<(Uuid, HashMap<String, Uuid>)>;

fn document_field(
    fields: &HashMap<String, Slot>,
    graph: &Graph,
    name: &str,
) -> Result<Slot, RuntimeError> {
    if let Some(slot) = fields.get(&normalize(name)) {
        return Ok(slot.clone());
    }
    let owners = graph.owners(name, None);
    match owners.as_slice() {
        [one] if !is_general(one) => Ok(Some((one.id, graph_values(graph, one.id)))),
        [] => Err(invalid(format!(
            "field \"{name}\" is neither listed in the document nor loaded"
        ))),
        _ => Err(invalid(format!(
            "\"{name}\" may mean more than one field ({}); list the field in the document, or add the item with forms.add_item and decide",
            quoted_names(&owners)
        ))),
    }
}

fn already_loaded(form: &Entity, key: &str) -> Value {
    json!({
        "loaded": false,
        "form": {"id": form.id.to_string(), "key": key},
        "counts": Counts::default().to_json(),
        "items": [],
        "warnings": [format!("{key} is already loaded; nothing changed")],
    })
}

/// The answer to a load of a revision that is already loaded. The same
/// document, by its source digest, answers [`already_loaded`]. A document
/// whose digest differs is another document under the same form id and
/// revision, and is refused as `form_revision_source_mismatch`: the loaded
/// revision is kept as it is and nothing is written. Digests are compared
/// without regard to the case of their hex digits, and a loaded revision that
/// records no digest answers as before.
fn loaded_revision(form: &Entity, key: &str, source_sha256: &str) -> Result<Value, RuntimeError> {
    match prop_text(form, "source_sha256") {
        Some(loaded) if !loaded.eq_ignore_ascii_case(source_sha256) => Err(KhiveError::conflict(
            format!(
                "form_revision_source_mismatch: {key} is loaded from a source with sha256 {loaded}, \
                 and this document gives {source_sha256}; nothing was written. A changed document \
                 is loaded under a new revision"
            ),
        )
        .with_details(Details::new_owned(vec![
            ("reason", "form_revision_source_mismatch".to_owned()),
            ("form", key.to_owned()),
            ("form_entity_id", form.id.to_string()),
            ("loaded_sha256", loaded),
            ("given_sha256", source_sha256.to_owned()),
        ]))
        .into()),
        _ => Ok(already_loaded(form, key)),
    }
}

/// forms.load: one form revision from one document, all or nothing.
pub(crate) async fn load(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    let reads = document_reads(&params);
    attempts_reading(ctx, Some(&reads), |graph| {
        load_from(ctx, params.clone(), graph)
    })
    .await
}

/// What forms.load reads for `params`: every text of its document, and the document types
/// the document names, its own and each one a line requires. A document the load goes on to
/// refuse is read the same way.
fn document_reads(params: &Value) -> DocumentReads {
    let Some(document) = params.get("document") else {
        return DocumentReads::new(&Value::Null, Vec::new());
    };
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    let own = text(document.get("document_type").and_then(|t| t.get("id")))
        .or_else(|| text(document.get("form_id")));
    let required = document
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| text(item.get("document_type")));
    let mut document_types: Vec<String> = own.into_iter().chain(required).collect();
    document_types.sort();
    document_types.dedup();
    DocumentReads::new(document, document_types)
}

/// forms.load against `graph`, what the load reads of the namespace before the write. A
/// concurrent load may commit after that read; the revision claim then
/// decides which load wrote.
async fn load_from(ctx: &Ctx<'_>, params: Value, graph: Graph) -> Result<Value, RuntimeError> {
    let reads = document_reads(&params);
    let args = params::args(params)?;
    let doc = params::object(&args, "document")?.ok_or_else(|| invalid("document is required"))?;
    let form_id = params::text(doc, "form_id")?;
    let revision = params::text(doc, "revision")?;
    let title = params::text(doc, "title")?;
    params::validate_printed_identifiers(doc)?;
    let source = params::object(doc, "source")?
        .ok_or_else(|| invalid("source is required: {url, sha256}"))?;
    let source_url = params::text(source, "url")?;
    let source_sha256 = params::text(source, "sha256")?;
    // The separator joins a form id to its revision in a form key and in every
    // `form_id@revision` a caller writes, so an id or a revision holding one would read as
    // another pair.
    for (name, value) in [("form_id", &form_id), ("revision", &revision)] {
        if value.contains(FORM_KEY_SEPARATOR) {
            return Err(invalid(format!(
                "form_key_separator: {name} \"{value}\" contains '{FORM_KEY_SEPARATOR}', which joins a form id to its revision"
            )));
        }
    }
    let key = form_key(&form_id, &revision);

    if let Some(existing) = graph.form_by_key(&key) {
        // Another document under a loaded revision is refused before anything is written.
        let answer = loaded_revision(existing, &key, &source_sha256)?;
        // A revision loaded before forms claimed its key holds no claim, so a
        // concurrent load could still write it twice. This load stakes the
        // claim on it; a claim the form already holds writes nothing, and one
        // another form holds leaves the answer as it is.
        let revision_key = form_revision_entity_key(&key)?;
        let mut writes = Writes::new(ctx.token);
        writes.add_key(existing.id, revision_key.clone());
        graph.answered_from_reads()?;
        match writes
            .commit_tracking_key(
                ctx.runtime,
                ctx.registry,
                ctx.token,
                Some((existing.id, revision_key.as_str())),
            )
            .await
        {
            Ok(_) => {}
            Err(failure) if failure.tracked_key_held => {}
            Err(failure) => return Err(failure.error),
        }
        return Ok(answer);
    }

    let mut writes = Writes::new(ctx.token);
    let mut counts = Counts::default();
    let mut warnings = Vec::new();

    // What the form is for and what it holds its lines to are kept on the
    // form; both are checked below, before anything is written.
    let purposes = params::string_list(doc, "purposes")?;
    let constraints = constraint_specs(doc)?;
    let (terms, carrying) = term_specs(doc)?;
    let known_roles = graph.terms("role");
    let mut role_issuer_classes = Vec::new();
    for term in terms.iter().filter(|term| term.issuer_classes_declared) {
        let mut owners: Vec<&str> = term
            .wordings()
            .iter()
            .filter_map(|wording| known_roles.get(wording).map(|role| role.name.as_str()))
            .collect();
        owners.sort_unstable();
        owners.dedup();
        if owners.len() > 1 {
            return Err(invalid(format!(
                "terms: \"{}\" and its aliases name more than one loaded role: {}",
                term.name,
                owners.join(", ")
            )));
        }
        role_issuer_classes.push(json!({
            "role": owners.first().copied().unwrap_or(term.name.as_str()),
            "issuer_classes": &term.issuer_classes,
        }));
    }
    let mut form_properties = map([
        ("form_id", json!(form_id)),
        ("revision", json!(revision)),
        ("title", json!(title)),
        ("source_url", json!(source_url)),
        ("source_sha256", json!(source_sha256)),
    ]);
    if !role_issuer_classes.is_empty() {
        form_properties.insert("role_issuer_classes".to_owned(), json!(role_issuer_classes));
    }
    for key in ["printed_number", "printed_edition"] {
        if let Some(value) = doc.get(key).filter(|value| value.is_string()) {
            form_properties.insert(key.to_owned(), value.clone());
        }
    }
    if !purposes.is_empty() {
        form_properties.insert("purposes".to_owned(), json!(purposes));
    }
    if !constraints.is_empty() {
        form_properties.insert("constraints".to_owned(), constraints_prop(&constraints));
    }
    // A relation to a form that is not loaded yet waits on this form, under
    // `relations_pending`, and is written when that form loads. Each
    // relation keeps its place in the warnings.
    let mut relations = Vec::new();
    let mut pending_relations = Vec::new();
    for relation in params::list(doc, "relations")? {
        let obj = params::entry(relation, "relation")?;
        let name = params::one_of(params::text(obj, "relation")?, "relation", &FORM_RELATIONS)?;
        let target = match params::opt_text(obj, "revision")? {
            Some(revision) => format!(
                "{}{FORM_KEY_SEPARATOR}{revision}",
                params::text(obj, "form")?
            ),
            None => params::text(obj, "form")?,
        };
        let relation_kind = relation_named(&name)?;
        let planned = match graph.find_form(&target) {
            Ok(other) => Ok(other.id),
            Err(_) if waits_for_load(&graph, &target, &form_id, &revision) => {
                pending_relations.push(json!({"relation": name, "form": target}));
                Err(format!(
                    "the {name} relation to {target} waits until {target} is loaded, and is written then"
                ))
            }
            Err(error) => Err(format!(
                "the {name} relation to {target} was not recorded: {error}"
            )),
        };
        relations.push((relation_kind, planned));
    }
    if !pending_relations.is_empty() {
        form_properties.insert("relations_pending".to_owned(), json!(pending_relations));
    }
    let form = writes.create_entity(FORM, &title, None, form_properties)?;
    let revision_key = form_revision_entity_key(&key)?;
    writes.add_key(form, revision_key.clone());
    counts.forms = 1;

    // Every revision belongs to a document type. A document that names none
    // gets one minted from its form id and title, marked as minted so that a
    // guessed origin never reads as a declared one; a later document that
    // declares the type replaces the guess.
    let declared_type = type_spec(doc)?;
    let own_type = declared_type
        .as_ref()
        .map(|t| t.id.clone())
        .unwrap_or_else(|| form_id.clone());
    let (document_type, minted) = match (graph.document_type_by_id(&own_type), &declared_type) {
        (Some(existing), Some(spec)) if is_minted(existing) => {
            if spec.system {
                // The forms of a minted type were loaded as forms to fill in.
                return Err(invalid(format!(
                    "document type \"{own_type}\" was minted for a form already loaded, so it cannot be declared a system"
                )));
            }
            writes.update_entity(existing, Some(&spec.name), None, Some(type_props(spec)))?;
            (existing.id, false)
        }
        (Some(existing), Some(spec)) => {
            let origin = prop_text(existing, "origin");
            let issuer_class = prop_text(existing, "issuer_class");
            if normalize(&existing.name) != normalize(&spec.name)
                // A system is the type with no origin, so this also
                // compares the mark.
                || origin != spec.origin
                || issuer_class != spec.issuer_class
            {
                let origin_of = |origin: Option<&str>, system: bool| match (origin, system) {
                    (_, true) => "system".to_owned(),
                    (Some(origin), false) => format!("origin {origin}"),
                    (None, false) => "origin none".to_owned(),
                };
                return Err(invalid(format!(
                    "document type \"{own_type}\" is loaded as \"{}\" ({}, issuer class {}); the document declares \"{}\" ({}, issuer class {})",
                    existing.name,
                    origin_of(origin.as_deref(), is_system(existing)),
                    issuer_class.as_deref().unwrap_or("none"),
                    spec.name,
                    origin_of(spec.origin.as_deref(), spec.system),
                    spec.issuer_class.as_deref().unwrap_or("none")
                )));
            }
            (existing.id, false)
        }
        (Some(existing), None) => (existing.id, is_minted(existing)),
        (None, Some(spec)) => {
            counts.document_types = 1;
            let id = writes.create_entity(DOCUMENT_TYPE, &spec.name, None, type_props(spec))?;
            // A new type claims its id: a concurrent load that also found none
            // loses the claim, reads again and links its form to this one.
            writes.add_key(id, document_type_entity_key(&own_type));
            (id, false)
        }
        (None, None) => {
            counts.document_types = 1;
            let id = writes.create_entity(
                DOCUMENT_TYPE,
                &title,
                None,
                map([
                    ("document_type_id", json!(own_type)),
                    ("origin", json!("applicant")),
                    ("minted", json!(true)),
                ]),
            )?;
            writes.add_key(id, document_type_entity_key(&own_type));
            (id, true)
        }
    };
    writes.link(document_type, EdgeRelation::Contains, form);
    let own_system = match (graph.document_type_by_id(&own_type), &declared_type) {
        (_, Some(spec)) => spec.system,
        (Some(existing), None) => is_system(existing),
        (None, None) => false,
    };

    if let Some(issuer) = params::object(doc, "issuer")? {
        let name = params::text(issuer, "name")?;
        let jurisdiction = params::text(issuer, "jurisdiction")?;
        let existing = graph
            .of_type(FORM_ISSUER)
            .into_iter()
            .find(|i| normalize(&i.name) == normalize(&name))
            .map(|i| i.id);
        let issuer = match existing {
            Some(id) => id,
            None => {
                counts.issuers += 1;
                let id = writes.create_entity(
                    FORM_ISSUER,
                    &name,
                    None,
                    map([("jurisdiction", json!(jurisdiction))]),
                )?;
                // As a new document type claims its id, a new issuer claims its name.
                writes.add_key(id, issuer_entity_key(&name));
                id
            }
        };
        writes.link(issuer, EdgeRelation::Contains, form);
    }

    // The term lists first, so the subjects below can name what they load.
    let mut known: KnownTerms = HashMap::new();
    for (_, list) in TERM_LISTS {
        for (wording, term) in graph.terms(list) {
            known.insert((list.to_owned(), wording), term.name.clone());
        }
    }
    let carrying_folded: HashSet<String> = carrying.iter().map(|n| normalize(n)).collect();
    // Loaded terms this document gives a new alias to or marks as carrying,
    // with the properties they are to hold.
    let mut grown: HashMap<Uuid, Map<String, Value>> = HashMap::new();
    for term in &terms {
        let list = term.list.to_owned();
        let mut owners: Vec<String> = term
            .wordings()
            .iter()
            .filter_map(|w| known.get(&(list.clone(), w.clone())).cloned())
            .collect();
        owners.sort();
        owners.dedup();
        if owners.len() > 1 {
            return Err(invalid(format!(
                "terms: \"{}\" and its aliases name more than one loaded {list}: {}",
                term.name,
                owners.join(", ")
            )));
        }
        let wordings: Vec<&String> = std::iter::once(&term.name).chain(&term.aliases).collect();
        match owners.pop() {
            None => {
                let mut properties = map([("list", json!(term.list))]);
                if let Some(definition) = &term.definition {
                    properties.insert("definition".to_owned(), json!(definition));
                }
                if !term.aliases.is_empty() {
                    properties.insert("aliases".to_owned(), json!(term.aliases));
                }
                if term.list == "relation"
                    && term.wordings().iter().any(|w| carrying_folded.contains(w))
                {
                    properties.insert("carries".to_owned(), json!(true));
                }
                writes.create_entity(FORM_TERM, &term.name, None, properties)?;
                counts.terms += 1;
                for wording in wordings {
                    known.insert((list.clone(), normalize(wording)), term.name.clone());
                }
            }
            Some(canonical) => {
                // Terms named twice in one document are refused above, so the
                // owner is a term loaded before this document.
                let terms_of_list = graph.terms(term.list);
                let existing = terms_of_list
                    .get(&normalize(&canonical))
                    .ok_or_else(|| invalid(format!("the {list} \"{canonical}\" is not loaded")))?;
                let fresh: Vec<String> = wordings
                    .into_iter()
                    .filter(|w| !known.contains_key(&(list.clone(), normalize(w))))
                    .cloned()
                    .collect();
                if !fresh.is_empty() {
                    let properties = grown.entry(existing.id).or_insert_with(|| props(existing));
                    let mut held = strings(properties.get("aliases"));
                    for wording in &fresh {
                        known.insert((list.clone(), normalize(wording)), canonical.clone());
                        held.push(wording.clone());
                    }
                    properties.insert("aliases".to_owned(), json!(held));
                }
            }
        }
    }
    for name in &carrying {
        let Some(canonical) = known
            .get(&("relation".to_owned(), normalize(name)))
            .cloned()
        else {
            return Err(invalid(format!(
                "terms.carrying_relations names \"{name}\", which is not a loaded relation; list it under terms.relations"
            )));
        };
        let relations = graph.terms("relation");
        if let Some(existing) = relations.get(&normalize(&canonical)) {
            if prop(existing, "carries").and_then(Value::as_bool) != Some(true) {
                grown
                    .entry(existing.id)
                    .or_insert_with(|| props(existing))
                    .insert("carries".to_owned(), json!(true));
            }
        }
    }
    for (id, properties) in grown {
        if let Some(before) = graph.get(id) {
            writes.update_entity(before, None, None, Some(properties))?;
        }
    }
    // A purpose named twice, by one wording or by two wordings of one term, is
    // refused.
    let mut named = HashSet::new();
    for purpose in &purposes {
        let canonical = known.get(&("purpose".to_owned(), normalize(purpose)));
        if !named.insert(normalize(
            canonical.map_or(purpose.as_str(), String::as_str),
        )) {
            return Err(invalid(format!(
                "the document names the purpose \"{purpose}\" twice"
            )));
        }
        if canonical.is_none() {
            return Err(invalid(format!(
                "the form is for \"{purpose}\", which is not a loaded purpose; list it under terms"
            )));
        }
    }
    let mut subjects = subject_specs(doc)?;
    check_subjects(&mut subjects, &known)?;
    let mut subject_ids: HashMap<String, Uuid> = HashMap::new();
    for spec in &subjects {
        let id = writes.create_entity(FORM_SUBJECT, &spec.id, None, subject_props(spec, &key))?;
        writes.link(form, EdgeRelation::Contains, id);
        subject_ids.insert(normalize(&spec.id), id);
        counts.subjects += 1;
    }
    let declared = declared_in(&subjects);

    let mut fields: HashMap<String, Slot> = HashMap::new();
    // How each field of the document compares its answers.
    let mut comparisons: HashMap<Uuid, String> = HashMap::new();
    // Each wording of a field left undecided, to the name the document gives it.
    let mut blocked: HashMap<String, String> = HashMap::new();
    // Each name in a vocabulary the document gives, to the field it names.
    let mut claimed: HashMap<String, String> = HashMap::new();
    // The value type of each field the document loads, and each narrows it stages, from
    // the narrower field to the broader one.
    let mut value_types: HashMap<Uuid, String> = HashMap::new();
    let mut staged_narrows: HashMap<Uuid, Uuid> = HashMap::new();
    // The roles each field the document loads is declared for.
    let mut field_roles: HashMap<Uuid, Vec<String>> = HashMap::new();
    for field in params::list(doc, "fields")? {
        let mut spec = field_spec(params::entry(field, "field")?)?;
        canonical_roles(&mut spec, &known)?;
        let folded = normalize(&spec.name);
        if fields.contains_key(&folded) {
            return Err(invalid(format!(
                "the document lists field \"{}\" twice, or as another field's alias",
                spec.name
            )));
        }
        let owners = graph.owners(&spec.name, None);
        let slot = match owners.as_slice() {
            [] => {
                refuse_former_name(ctx, &graph, &spec.name, None).await?;
                keep_free_aliases(&graph, &mut spec, &mut warnings);
                drop_claimed_aliases(ctx, &graph, &mut spec, &mut warnings).await?;
                let (id, values) = stage_field(&mut writes, &spec)?;
                claim_field_wordings(&mut writes, id, &spec);
                claim_known_as(
                    ctx,
                    &graph,
                    &mut writes,
                    &mut claimed,
                    id,
                    &spec.name,
                    &spec.known_as,
                )
                .await?;
                counts.fields += 1;
                counts.values += values.len();
                field_roles.insert(id, spec.roles.clone());
                comparisons.insert(
                    id,
                    spec.comparison
                        .clone()
                        .unwrap_or_else(|| "exact".to_owned()),
                );
                Some((id, values))
            }
            [existing]
                if !is_general(existing)
                    && crate::store::definition(existing).map(|d| normalize(&d))
                        == Some(normalize(&spec.definition))
                    && prop_text(existing, "value_type").as_deref()
                        == Some(spec.value_type.as_str()) =>
            {
                counts.fields_reused += 1;
                // A reused field compares one way for every form that prints it,
                // and a field loaded with no comparison compares exactly: a later
                // document never changes what an earlier form's constraint means.
                let held = prop_text(existing, "comparison").unwrap_or_else(|| "exact".to_owned());
                if let Some(stated) = &spec.comparison {
                    if *stated != held {
                        return Err(invalid(format!(
                            "field \"{}\" compares its answers by \"{held}\"; the document says \"{stated}\"",
                            spec.name
                        )));
                    }
                }
                // A reused field keeps the roles it was loaded with, and a field
                // loaded with none takes a line about any subject: a later
                // document never refuses a line an earlier form prints. A
                // document that names no roles keeps the field's.
                let held_roles = roles_of(existing);
                if !spec.roles.is_empty() && !same_roles(&spec.roles, &held_roles) {
                    return Err(invalid(format!(
                        "field \"{}\" is declared for {}; the document says {}",
                        spec.name,
                        roles_text(&held_roles),
                        roles_text(&spec.roles)
                    )));
                }
                field_roles.insert(existing.id, held_roles);
                // A later revision may print a shorter wording of a field it
                // reuses; the field keeps it.
                let mut added_aliases = new_aliases(&graph, existing, &mut spec, &mut warnings);
                let mut kept_elsewhere = Vec::new();
                for alias in &added_aliases {
                    if let Some(holder) =
                        wording_holder(ctx, &graph, alias, Some(existing.id)).await?
                    {
                        warnings.push(alias_held_warning(&graph, alias, &holder, &existing.name));
                        kept_elsewhere.push(normalize(alias));
                    }
                }
                added_aliases.retain(|alias| !kept_elsewhere.contains(&normalize(alias)));
                spec.aliases
                    .retain(|alias| !kept_elsewhere.contains(&normalize(alias)));
                for alias in &added_aliases {
                    writes.add_key(existing.id, wording_key(alias));
                }
                let mut properties = props(existing);
                let mut changed = false;
                if !added_aliases.is_empty() {
                    let mut list = aliases(existing);
                    list.extend(added_aliases.iter().cloned());
                    properties.insert("aliases".to_owned(), json!(list));
                    counts.aliases_added += added_aliases.len();
                    changed = true;
                }
                // A later document may give a reused field further names in
                // vocabularies; the field keeps those it held.
                let mut names = known_as_of(existing);
                let before = names.len();
                for (vocabulary, name) in &spec.known_as {
                    let key = field_name_key(vocabulary, name);
                    if !names.iter().any(|(v, n)| field_name_key(v, n) == key) {
                        names.push((vocabulary.clone(), name.clone()));
                    }
                }
                if names.len() > before {
                    properties.insert("known_as".to_owned(), known_as_value(&names));
                    changed = true;
                }
                claim_known_as(
                    ctx,
                    &graph,
                    &mut writes,
                    &mut claimed,
                    existing.id,
                    &existing.name,
                    &spec.known_as,
                )
                .await?;
                if changed {
                    writes.update_entity(existing, None, None, Some(properties))?;
                }
                comparisons.insert(existing.id, held);
                let mut values = graph_values(&graph, existing.id);
                let old: Vec<Uuid> = values.values().copied().collect();
                let mut added = Vec::new();
                let mut next = values.len();
                for (name, definition) in &spec.values {
                    if values.contains_key(&normalize(name)) {
                        continue;
                    }
                    next += 1;
                    let value = writes.create_entity(
                        FIELD_VALUE,
                        name,
                        None,
                        map([("definition", json!(definition)), ("order", json!(next))]),
                    )?;
                    writes.link(existing.id, EdgeRelation::Contains, value);
                    values.insert(normalize(name), value);
                    added.push(value);
                    counts.values += 1;
                }
                // A field whose values exclude each other keeps doing so for the
                // values this document adds.
                if !added.is_empty() && (spec.exclusive || competing(&graph, &old)) {
                    refuse_exclusive_size(&spec.name, true, old.len() + added.len())?;
                    for (i, first) in added.iter().enumerate() {
                        for second in old.iter().chain(&added[i + 1..]) {
                            writes.link(*first, EdgeRelation::CompetesWith, *second);
                        }
                    }
                }
                Some((existing.id, values))
            }
            _ => {
                warnings.push(format!(
                    "field \"{}\" is already named by {} with another meaning; the items that ask for it were loaded without a field. Decide each with forms.same or forms.split",
                    spec.name,
                    quoted_names(&owners)
                ));
                if !spec.known_as.is_empty() {
                    warnings.push(format!(
                        "field \"{}\" was not loaded, so its names in vocabularies were not recorded; load them with the field once it is decided",
                        spec.name
                    ));
                }
                if !spec.roles.is_empty() {
                    warnings.push(format!(
                        "field \"{}\" was not loaded, so the roles it is declared for were not recorded; load them with the field once it is decided",
                        spec.name
                    ));
                }
                None
            }
        };
        if let Some((id, _)) = &slot {
            value_types.insert(*id, spec.value_type.clone());
        }
        if let Some(target) = &spec.narrows {
            match &slot {
                Some((id, _)) => {
                    if let Some(broader) = narrows_target(
                        &graph,
                        &fields,
                        &value_types,
                        &staged_narrows,
                        &spec,
                        *id,
                        target,
                    )? {
                        writes.link(broader, EdgeRelation::Contains, *id);
                        staged_narrows.insert(*id, broader);
                    }
                }
                None => warnings.push(format!(
                    "field \"{}\" was not loaded, so the field it narrows was not recorded; load narrows with the field once it is decided",
                    spec.name
                )),
            }
        }
        if slot.is_none() {
            blocked.insert(folded.clone(), spec.name.clone());
            for alias in &spec.aliases {
                blocked.insert(normalize(alias), spec.name.clone());
            }
        }
        for alias in &spec.aliases {
            let folded_alias = normalize(alias);
            if folded_alias != folded {
                if fields.contains_key(&folded_alias) {
                    return Err(invalid(format!(
                        "the document gives \"{alias}\" to more than one field"
                    )));
                }
                fields.insert(folded_alias, slot.clone());
            }
        }
        fields.insert(folded, slot);
    }

    let mut sections = HashMap::new();
    stage_sections(
        &mut writes,
        &key,
        form,
        params::list(doc, "sections")?,
        &mut sections,
        &mut counts,
    )?;

    let mut item_keys = HashSet::new();
    // Each printed line that asks for a field: its folded subject, its field
    // and its folded state, for the constraints below.
    let mut printed: Vec<(Option<String>, Uuid, Option<String>)> = Vec::new();
    let mut items = item_selectors::Items::default();
    let mut item_rule_properties = HashMap::new();
    let mut pending_links = Vec::new();
    let mut item_replies = Vec::new();
    // Every line of the revision, for the computed-line checks after the loop.
    let mut revision_lines: Vec<computed::Line> = Vec::new();
    for item in params::list(doc, "items")? {
        let obj = params::entry(item, "item")?;
        let spec = item_spec(obj)?;
        check_requires(&graph, &spec, &own_type)?;
        check_system_line(&spec, own_system.then_some(own_type.as_str()))?;
        if !item_keys.insert(item_key(&key, &spec)) {
            return Err(invalid(format!(
                "the document lists item \"{}\" at order {} twice",
                spec.label,
                scalar(&spec.order).unwrap_or_default()
            )));
        }
        let parent = match &spec.section {
            None => form,
            Some(section) => *sections.get(&normalize(section)).ok_or_else(|| {
                invalid(format!(
                    "item \"{}\" names section \"{section}\", which the document does not list",
                    spec.label
                ))
            })?,
        };
        let field_name = params::opt_text(obj, "field")?;
        let value_name = params::opt_text(obj, "value")?;
        if field_name.is_none() && value_name.is_some() {
            return Err(invalid(format!(
                "item \"{}\" names a value; name its field too",
                spec.label
            )));
        }
        let slot = match &field_name {
            Some(name) => Some(document_field(&fields, &graph, name)?),
            None => None,
        };
        let mut item_properties = item_props(&spec, &key);
        item_properties.extend(line_props(
            obj,
            &spec.label,
            &spec.item_kind,
            &spec.relation,
            spec.filled_by.as_deref(),
            &declared,
        )?);
        if spec.relation == computed::COMPUTES {
            if value_name.is_some() {
                return Err(invalid(format!(
                    "item \"{}\" computes its field, so it binds the field and not one of its values; drop value",
                    spec.label
                )));
            }
            if !matches!(slot, Some(Some(_))) {
                return Err(invalid(format!(
                    "computed_line_unbound: item \"{}\" computes its field, so it names a field that resolves now to one field",
                    spec.label
                )));
            }
        }
        let sources = computed::parse(obj, &spec.label, &spec.relation, &declared, |wording| {
            match document_field(&fields, &graph, wording)? {
                Some((field, _)) => Ok((
                    field,
                    graph
                        .get(field)
                        .map(|f| f.name.clone())
                        .unwrap_or_else(|| wording.to_owned()),
                )),
                None => Err(invalid(format!(
                    "item \"{}\" computes from field \"{wording}\", which waits for forms.same or forms.split; a source resolves now to one field",
                    spec.label
                ))),
            }
        })?;
        if !sources.is_empty() {
            item_properties.insert(
                "computed_from".to_owned(),
                Value::Array(sources.iter().map(computed::Source::stored).collect()),
            );
        }
        revision_lines.push(computed::Line {
            label: spec.label.clone(),
            relation: spec.relation.clone(),
            about: item_properties
                .get("about")
                .and_then(Value::as_str)
                .map(str::to_owned),
            field: match &slot {
                Some(Some((field, _))) => Some(*field),
                _ => None,
            },
            field_name: field_name.clone(),
            computed_from: sources,
        });
        if let (Some(name), Some(Some((field, _)))) = (&field_name, &slot) {
            let roles = match field_roles.get(field) {
                Some(roles) => roles.clone(),
                None => graph.get(*field).map(roles_of).unwrap_or_default(),
            };
            refuse_role(
                &declared,
                &spec.label,
                item_properties.get("about").and_then(Value::as_str),
                name,
                &roles,
            )?;
        }
        if let (Some(name), Some(None)) = (&field_name, &slot) {
            // The wording waits for forms.same or forms.split, and so do the
            // rules of this form that take it as a premise.
            let waiting = blocked
                .get(&normalize(name))
                .cloned()
                .unwrap_or_else(|| name.clone());
            if normalize(name) != normalize(&waiting) {
                item_properties.insert("matched_field_wording".to_owned(), json!(name));
            }
            item_properties.insert("field_pending".to_owned(), json!(waiting));
        }
        // A constraint holds lines someone fills in; a stating line is not one.
        if let (Some(Some((field, _))), false) = (&slot, spec.relation == "states") {
            let folded = |key: &str| {
                item_properties
                    .get(key)
                    .and_then(Value::as_str)
                    .map(normalize)
            };
            printed.push((folded("about"), *field, folded("state")));
        }
        let accepts_necessity = spec.relation != "states"
            && spec.relation != computed::COMPUTES
            && (vocab::item_needs_field(&spec.item_kind) || spec.relation == "requires");
        let has_group = item_properties.contains_key("group");
        let id = writes.create_entity(
            FORM_ITEM,
            &spec.label,
            spec.description.as_deref(),
            item_properties,
        )?;
        item_rule_properties.insert(id, (accepts_necessity, has_group));
        writes.link(parent, EdgeRelation::Contains, id);
        counts.items += 1;

        let mut bound = Value::Null;
        match (field_name, slot) {
            (Some(field_name), Some(slot)) => {
                if let Some((field, values)) = slot {
                    let value_type = value_types
                        .get(&field)
                        .cloned()
                        .or_else(|| graph.get(field).and_then(|f| prop_text(f, "value_type")));
                    if (spec.item_kind == "choice" && value_type.as_deref() != Some("choice"))
                        || (spec.item_kind != "choice"
                            && (value_type.as_deref() == Some("choice") || value_name.is_some()))
                    {
                        warnings.push(format!(
                            "item \"{}\" has kind \"{}\" but binds {} of field \"{field_name}\" with value_type \"{}\"",
                            spec.label,
                            spec.item_kind,
                            if value_name.is_some() { "a choice value" } else { "the value" },
                            value_type.as_deref().unwrap_or("unknown")
                        ));
                    }
                    match value_name {
                        Some(value_name) => {
                            let value = values.get(&normalize(&value_name)).ok_or_else(|| {
                                invalid(format!(
                                    "item \"{}\" names value \"{value_name}\", which field \"{field_name}\" does not list; name one of the field's values (forms.neighbourhood shows a loaded field's values), or list the field under document.fields with \"{value_name}\" among its values",
                                    spec.label
                                ))
                            })?;
                            writes.link(id, EdgeRelation::VariantOf, *value);
                            bound = json!({"field": field_name, "value": value_name});
                        }
                        None => {
                            writes.link(id, EdgeRelation::VariantOf, field);
                            bound = json!(field_name);
                        }
                    }
                }
            }
            (Some(_), None) => {}
            (None, _) => {
                if vocab::item_needs_field(&spec.item_kind) {
                    warnings.push(format!(
                        "item \"{}\" names no field; forms.lint lists it until it is bound",
                        spec.label
                    ));
                }
            }
        }
        if let Some(target) = params::opt_text(obj, "links_to")? {
            pending_links.push((id, spec.label.clone(), target));
        }
        items.insert(item_key(&key, &spec), &spec.label, id);
        item_replies.push(json!({"id": id.to_string(), "label": spec.label, "field": bound}));
    }
    for (source, source_label, target) in pending_links {
        let target = items.label(&key, &target).map_err(|e| {
            invalid(format!(
                "item \"{source_label}\" links to a missing item: {e}"
            ))
        })?;
        writes.link(source, EdgeRelation::LinksTo, target);
    }
    computed::check_revision(&revision_lines)?;

    // Each end of a constraint is a line the form prints, and both ends
    // compare their answers one way.
    for constraint in &constraints {
        let mut compared: Vec<(String, String)> = Vec::new();
        for end in &constraint.ends {
            let what = end.describe();
            let Some((field, _)) = document_field(&fields, &graph, &end.field)? else {
                return Err(invalid(format!(
                    "a constraint names the line {what}, whose field waits for forms.same or forms.split"
                )));
            };
            let subject = match &end.subject {
                Some(id) if declared.contains_key(&normalize(id)) => Some(normalize(id)),
                Some(id) => {
                    return Err(invalid(format!(
                        "a constraint names the line {what}, and the form does not declare \"{id}\""
                    )));
                }
                None if !declared.is_empty() => {
                    return Err(invalid(format!(
                        "a constraint names the line {what} without a subject; its form declares subjects, so each line of a constraint names one"
                    )));
                }
                None => None,
            };
            let state = end.state.as_deref().map(normalize);
            if !printed
                .iter()
                .any(|(about, f, s)| *about == subject && *f == field && *s == state)
            {
                return Err(invalid(format!(
                    "a constraint names the line {what}, which the form does not print"
                )));
            }
            let comparison = comparisons
                .get(&field)
                .cloned()
                .or_else(|| graph.get(field).and_then(|f| prop_text(f, "comparison")))
                .unwrap_or_else(|| "exact".to_owned());
            compared.push((what, comparison));
        }
        if compared[0].1 != compared[1].1 {
            return Err(invalid(format!(
                "a constraint compares {} by \"{}\" and {} by \"{}\"; both lines of a constraint compare one way",
                compared[0].0, compared[0].1, compared[1].0, compared[1].1
            )));
        }
    }

    let mut learned_names = HashSet::new();
    for rule in params::list(doc, "rules")? {
        let obj = params::entry(rule, "rule")?;
        let text = params::text(obj, "text")?;
        let provenance = rule_origin::load(obj)?;
        if provenance.get("origin").and_then(Value::as_str) == Some("learned")
            && !learned_names.insert(normalize(&text))
        {
            return Err(invalid(format!("duplicate learned rule text: {text}")));
        }
        let built = rule_premises::build(
            obj,
            &text,
            &fields,
            &graph,
            &blocked,
            &declared,
            &known,
            &mut warnings,
        )?;
        let necessity = params::opt_text(obj, "necessity")?
            .map(|n| params::one_of(n, "necessity", &vocab::NECESSITIES))
            .transpose()?;
        let mut rule_properties = map([("text", json!(text)), ("form_key", json!(key))]);
        if let Some(necessity) = &necessity {
            rule_properties.insert("necessity".to_owned(), json!(necessity));
        }
        rule_properties.extend(provenance);
        if !built.pending.is_empty() {
            rule_properties.insert("premises_pending".to_owned(), json!(built.pending));
        }
        if let Some(groups) = built.groups {
            rule_properties.insert("premise_groups".to_owned(), groups);
        }
        let id = writes.create_entity(FORM_RULE, &text, None, rule_properties)?;
        counts.rules += 1;
        let mut linked = HashSet::new();
        for target in built.targets {
            if linked.insert(target) {
                writes.link(id, EdgeRelation::DependsOn, target);
            }
        }
        linked.clear();
        let mut enables_item = false;
        for conclusion in params::list(obj, "enables")? {
            let conclusion = params::entry(conclusion, "conclusion")?;
            let target = if let Some(section) = params::opt_text(conclusion, "section")? {
                *sections.get(&normalize(&section)).ok_or_else(|| {
                    invalid(format!(
                        "rule \"{text}\" names section \"{section}\", which the document does not list"
                    ))
                })?
            } else if let Some(item) = conclusion.get("item").filter(|value| !value.is_null()) {
                items.select(&key, item)?
            } else if let Some(subject) = params::opt_text(conclusion, "subject")? {
                *subject_ids.get(&normalize(&subject)).ok_or_else(|| {
                    invalid(format!(
                        "rule \"{text}\" names subject \"{subject}\", which the document does not declare"
                    ))
                })?
            } else if let Some(other) = params::opt_text(conclusion, "form")? {
                if normalize(&other) == normalize(&form_id) || other == key {
                    form
                } else {
                    graph.find_form(&other)?.id
                }
            } else {
                return Err(invalid(format!(
                    "each conclusion of rule \"{text}\" names a section, an item, a subject or a form"
                )));
            };
            if let Some((accepts_necessity, has_group)) = item_rule_properties.get(&target) {
                enables_item = true;
                if necessity.is_some() && !accepts_necessity {
                    return Err(invalid(format!(
                        "rule \"{text}\" gives a necessity to a line that has none"
                    )));
                }
                if necessity.as_deref() == Some("one_of") && !has_group {
                    return Err(invalid(format!(
                        "rule \"{text}\" gives one_of to a line without a group"
                    )));
                }
            }
            if linked.insert(target) {
                writes.link(id, EdgeRelation::Enables, target);
            }
        }
        if necessity.is_some() && !enables_item {
            return Err(invalid(format!(
                "rule \"{text}\" gives a necessity but enables no line"
            )));
        }
    }

    let mut linked = Vec::new();
    for (relation, planned) in relations {
        match planned {
            Ok(other) => {
                writes.link(form, relation, other);
                linked.push((relation, other));
                counts.relations += 1;
            }
            Err(warning) => warnings.push(warning),
        }
    }
    counts.relations_pending = pending_relations.len();

    // The relations other forms wait on for this one are written now. A
    // symmetric relation this document already states between the two is not
    // written twice.
    let mut relations_completed = Vec::new();
    for holder in graph.of_type(FORM) {
        let waiting = prop(holder, "relations_pending")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if waiting.is_empty() {
            continue;
        }
        let mut left = Vec::new();
        for entry in &waiting {
            let (Some(name), Some(spec)) = (entry["relation"].as_str(), entry["form"].as_str())
            else {
                left.push(entry.clone());
                continue;
            };
            if !names_form(spec, &form_id, &revision) {
                left.push(entry.clone());
                continue;
            }
            if !FORM_RELATIONS.contains(&name) {
                warnings.push(format!(
                    "the {name} relation {} holds for this form is not a relation between forms, and stays pending",
                    graph
                        .key(holder.id)
                        .unwrap_or_else(|| holder.id.to_string())
                ));
                left.push(entry.clone());
                continue;
            }
            let relation = relation_named(name)?;
            if !(relation.is_symmetric() && linked.contains(&(relation, holder.id))) {
                writes.link(holder.id, relation, form);
            }
            relations_completed.push(json!({
                "form": graph.key(holder.id),
                "relation": name,
            }));
        }
        if left.len() < waiting.len() {
            let mut properties = props(holder);
            if left.is_empty() {
                properties.remove("relations_pending");
            } else {
                properties.insert("relations_pending".to_owned(), json!(left));
            }
            writes.update_entity(holder, None, None, Some(properties))?;
        }
    }
    counts.relations_completed = relations_completed.len();

    graph.answered_from_reads()?;
    let committed = match writes
        .commit_tracking_key(
            ctx.runtime,
            ctx.registry,
            ctx.token,
            Some((form, revision_key.as_str())),
        )
        .await
    {
        Ok(committed) => committed,
        Err(failure) if failure.tracked_key_held => {
            let latest = Graph::load_for_document(ctx.runtime, ctx.token, &reads).await?;
            if let Some(winner) = latest.form_by_key(&key).filter(|form| {
                prop_text(form, "form_id").as_deref() == Some(form_id.as_str())
                    && prop_text(form, "revision").as_deref() == Some(revision.as_str())
            }) {
                return loaded_revision(winner, &key, &source_sha256);
            }
            let existing_id = if ctx
                .registry
                .allows_entity_key_disclosure(ctx.token, "concept")
            {
                ctx.runtime
                    .get_entity_by_key(ctx.token, "concept", &revision_key)
                    .await?
                    .map(|entity| entity.id)
            } else {
                None
            };
            return Err(entity_key_conflict(&revision_key, existing_id));
        }
        Err(failure) => return Err(failure.error),
    };
    warnings.extend(committed.index_warning);
    Ok(json!({
        "loaded": true,
        "form": {"id": form.to_string(), "key": key},
        "document_type": {
            "id": document_type.to_string(),
            "key": document_type_key(&own_type),
            "minted": minted,
        },
        "counts": counts.to_json(),
        "items": item_replies,
        "relations_completed": relations_completed,
        "warnings": warnings,
    }))
}

fn item_of<'g>(graph: &'g Graph, spec: &str) -> Result<&'g Entity, RuntimeError> {
    Uuid::parse_str(spec)
        .ok()
        .and_then(|id| graph.get(id))
        .filter(|e| type_of(e) == FORM_ITEM)
        .ok_or_else(|| {
            invalid(format!(
                "no form item has id {spec}; pass the id forms.add_item returned"
            ))
        })
}

fn refuse_bound(graph: &Graph, item: &Entity) -> Result<(), RuntimeError> {
    match graph
        .out(item.id, EdgeRelation::VariantOf)
        .first()
        .and_then(|id| graph.get(*id))
    {
        Some(target) => Err(invalid(format!(
            "item_already_bound: item \"{}\" already means \"{}\"",
            label(item),
            target.name
        ))),
        None => Ok(()),
    }
}

fn refuse_general(graph: &Graph, field: &Entity) -> Result<(), RuntimeError> {
    if !is_general(field) {
        return Ok(());
    }
    let children: Vec<&Entity> = graph
        .children_of_field(field.id)
        .into_iter()
        .filter_map(|c| graph.get(c))
        .collect();
    Err(invalid(format!(
        "field_is_general: \"{}\" is a general wording that may mean {}; name one of them",
        field.name,
        quoted_names(&children)
    )))
}

fn decision_note(
    writes: &mut Writes,
    content: &str,
    properties: Map<String, Value>,
    annotates: Uuid,
) -> Result<(), RuntimeError> {
    let note = writes.create_note(DECISION, content, properties)?;
    writes.link(note, EdgeRelation::Annotates, annotates);
    Ok(())
}

/// What binding an item to a field added as aliases: the item's label, and
/// the further wordings the caller gave.
type AliasesAdded = (Option<String>, Vec<String>);

/// The printed item a decision binds: its id, its label and its form's key.
struct Printed<'a> {
    id: Uuid,
    label: &'a str,
    form: &'a str,
}

/// Bind an item to a field it means the same as: the edge, the label and any
/// further wordings as aliases when no other field answers to them, in one
/// update, and a logged decision.
async fn bind_same(
    ctx: &Ctx<'_>,
    graph: &Graph,
    writes: &mut Writes,
    printed: Printed<'_>,
    field: &Entity,
    further: &[String],
    warnings: &mut Vec<String>,
) -> Result<AliasesAdded, RuntimeError> {
    let Printed {
        id: item,
        label: item_label,
        form,
    } = printed;
    writes.link(item, EdgeRelation::VariantOf, field.id);
    let mut list = aliases(field);
    let mut known = wordings(field);
    let mut added = None;
    let mut more = Vec::new();
    for (wording, is_label) in std::iter::once((item_label, true))
        .chain(further.iter().map(|alias| (alias.as_str(), false)))
    {
        let folded = normalize(wording);
        if folded.is_empty()
            || known.contains(&folded)
            || !free_alias(graph, field, wording, warnings)
        {
            continue;
        }
        if let Some(holder) = wording_holder(ctx, graph, wording, Some(field.id)).await? {
            warnings.push(alias_held_warning(graph, wording, &holder, &field.name));
            continue;
        }
        writes.add_key(field.id, wording_key(wording));
        known.push(folded);
        list.push(wording.to_owned());
        if is_label {
            added = Some(wording.to_owned());
        } else {
            more.push(wording.to_owned());
        }
    }
    if added.is_some() || !more.is_empty() {
        let mut properties = props(field);
        properties.insert("aliases".to_owned(), json!(list));
        writes.update_entity(field, None, None, Some(properties))?;
    }
    decision_note(
        writes,
        &format!(
            "The item \"{item_label}\" on {form} means the field \"{}\".",
            field.name
        ),
        map([
            ("verb", json!("forms.same")),
            ("field", json!(field.name)),
            ("wording", json!(item_label)),
            ("form", json!(form)),
        ]),
        field.id,
    )?;
    Ok((added, more))
}

/// An item that waited on a wording is decided: the rules of its form that
/// waited on the same wording take their premise on the field it now means.
/// Returns the rules left with no premise waiting.
fn settle_pending(
    graph: &Graph,
    writes: &mut Writes,
    item: &Entity,
    verb: &str,
    field: Uuid,
    values: &HashMap<String, Uuid>,
    warnings: &mut Vec<String>,
) -> Result<Vec<String>, RuntimeError> {
    let waiting = prop_text(item, "field_pending");
    // The item is written every time it is bound, with its preimage, so of
    // two writes that bind one item from the same read the second rolls back.
    let mut properties = props(item);
    properties.remove("matched_field_wording");
    properties.remove("field_pending");
    properties.insert("bound_by".to_owned(), json!(verb));
    writes.update_entity(item, None, None, Some(properties))?;
    let Some(wording) = waiting else {
        return Ok(Vec::new());
    };

    let form = prop_text(item, "form_key");
    let folded = normalize(&wording);
    let mut settled = Vec::new();
    for rule in graph.of_type(FORM_RULE) {
        if prop_text(rule, "form_key") != form {
            continue;
        }
        if prop(rule, "premise_groups").is_some() {
            if let Some(text) =
                rule_premises::settle(graph, writes, rule, &folded, field, values, warnings)?
            {
                settled.push(text);
            }
            continue;
        }
        let pending = pending_premises(rule);
        if !pending.iter().any(|(w, _)| normalize(w) == folded) {
            continue;
        }
        let text = prop_text(rule, "text").unwrap_or_else(|| rule.name.clone());
        let mut left = Vec::new();
        let mut linked: HashSet<Uuid> = graph
            .out(rule.id, EdgeRelation::DependsOn)
            .into_iter()
            .collect();
        for (name, value) in pending {
            if normalize(&name) != folded {
                left.push(pending_premise(&name, value.as_deref()));
                continue;
            }
            let target = match value {
                None => Some(field),
                Some(value_name) => match values.get(&normalize(&value_name)) {
                    Some(value) => Some(*value),
                    None => {
                        warnings.push(format!(
                            "rule \"{text}\" names value \"{value_name}\" of \"{name}\", which the field it now means does not list; the rule stays unchecked"
                        ));
                        left.push(pending_premise(&name, Some(&value_name)));
                        None
                    }
                },
            };
            if let Some(target) = target {
                if linked.insert(target) {
                    writes.link(rule.id, EdgeRelation::DependsOn, target);
                }
            }
        }
        let mut rule_properties = props(rule);
        if left.is_empty() {
            rule_properties.remove("premises_pending");
            settled.push(text);
        } else {
            rule_properties.insert("premises_pending".to_owned(), json!(left));
        }
        writes.update_entity(rule, None, None, Some(rule_properties))?;
    }
    Ok(settled)
}

/// forms.add_item: one printed item on a loaded form, and what it means.
pub(crate) async fn add_item(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    attempts(ctx, |graph| add_item_from(ctx, params.clone(), graph)).await
}

/// forms.add_item against `graph`, the namespace as read before the write.
async fn add_item_from(ctx: &Ctx<'_>, params: Value, graph: Graph) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let form_spec = params::text(&args, "form")?;
    let item_obj = params::object(&args, "item")?.ok_or_else(|| invalid("item is required"))?;
    let spec = item_spec(item_obj)?;
    let field = params::object(&args, "field")?;
    let value_binding = params::object(&args, "value")?;
    let same_as = params::opt_text(&args, "same_as")?;
    if value_binding.is_some() && (field.is_some() || same_as.is_some()) {
        return Err(invalid("pass value with its field, not field or same_as"));
    }
    if field.is_some() && same_as.is_some() {
        return Err(invalid("pass field or same_as, not both"));
    }
    if spec.relation == computed::COMPUTES && same_as.is_none() {
        return Err(invalid(format!(
            "item \"{}\" computes its field, so it binds a loaded field now: pass same_as, not field or value",
            spec.label
        )));
    }
    if field.is_none()
        && same_as.is_none()
        && value_binding.is_none()
        && vocab::item_needs_field(&spec.item_kind)
    {
        return Err(invalid(format!(
            "a {} item means a field: pass field with the proposed field, or same_as",
            spec.item_kind
        )));
    }

    let form = graph.find_form(&form_spec)?;
    let key = graph
        .key(form.id)
        .ok_or_else(|| invalid(format!("form {form_spec} lacks its form_id or revision")))?;
    let wanted = item_key(&key, &spec);
    if let Some(existing) = graph
        .of_type(FORM_ITEM)
        .into_iter()
        .find(|i| graph.key(i.id).as_deref() == Some(wanted.as_str()))
    {
        return Err(invalid(format!(
            "item \"{}\" at order {} is already on {key} with id {}",
            spec.label,
            scalar(&spec.order).unwrap_or_default(),
            existing.id
        )));
    }
    let parent = match &spec.section {
        None => form.id,
        Some(section) => graph
            .of_type(FORM_SECTION)
            .into_iter()
            .find(|s| {
                prop_text(s, "form_key").as_deref() == Some(key.as_str())
                    && normalize(&label(s)) == normalize(section)
            })
            .map(|s| s.id)
            .ok_or_else(|| invalid(format!("{key} has no section \"{section}\"")))?,
    };

    let value_target = if let Some(binding) = value_binding {
        let field_name = params::text(binding, "field")?;
        let value_name = params::text(binding, "value")?;
        let field = graph.find_field(&field_name)?;
        refuse_general(&graph, field)?;
        let on_form = graph.of_type(FORM_ITEM).into_iter().any(|item| {
            prop_text(item, "form_key").as_deref() == Some(key.as_str())
                && graph
                    .out(item.id, EdgeRelation::VariantOf)
                    .into_iter()
                    .any(|target| {
                        target == field.id
                            || (graph.is(target, FIELD_VALUE)
                                && graph.parent_field(target) == Some(field.id))
                    })
        });
        if !on_form {
            return Err(invalid(format!("field \"{field_name}\" is not on {key}")));
        }
        let value = graph
            .values_of_field(field.id)
            .into_iter()
            .filter_map(|id| graph.get(id))
            .find(|v| normalize(&v.name) == normalize(&value_name))
            .ok_or_else(|| {
                invalid(format!(
                    "value \"{value_name}\" does not belong to field \"{field_name}\""
                ))
            })?;
        Some((field, value))
    } else {
        None
    };

    let own_type = graph
        .document_type_of(form.id)
        .and_then(|t| prop_text(t, "document_type_id"))
        .or_else(|| prop_text(form, "form_id"))
        .unwrap_or_default();
    let own_system = graph.document_type_of(form.id).is_some_and(is_system);
    check_requires(&graph, &spec, &own_type)?;
    check_system_line(&spec, own_system.then_some(own_type.as_str()))?;
    let declared = declared_on(&graph.subjects_of(&key));
    let mut properties = item_props(&spec, &key);
    properties.extend(line_props(
        item_obj,
        &spec.label,
        &spec.item_kind,
        &spec.relation,
        spec.filled_by.as_deref(),
        &declared,
    )?);
    let about = properties
        .get("about")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let sources = computed::parse(
        item_obj,
        &spec.label,
        &spec.relation,
        &declared,
        |wording| {
            let field = graph.find_field(wording)?;
            Ok((field.id, field.name.clone()))
        },
    )?;
    // The computed-line checks run over the revision with the new line on it
    // whenever the revision has a computing line or the new line is one.
    let mut revision_lines = computed::stored_lines(&graph, &key)?;
    if spec.relation == computed::COMPUTES
        || revision_lines
            .iter()
            .any(|l| l.relation == computed::COMPUTES)
    {
        let bound = match (&value_target, same_as.as_deref()) {
            (Some((field, _)), _) => Some(*field),
            (None, Some(target)) => Some(graph.find_field(target)?),
            (None, None) => None,
        };
        revision_lines.push(computed::Line {
            label: spec.label.clone(),
            relation: spec.relation.clone(),
            about: about.clone(),
            field: bound.map(|f| f.id),
            field_name: bound.map(|f| f.name.clone()),
            computed_from: sources.clone(),
        });
        computed::check_revision(&revision_lines)?;
    }
    if !sources.is_empty() {
        properties.insert(
            "computed_from".to_owned(),
            Value::Array(sources.iter().map(computed::Source::stored).collect()),
        );
    }

    let proposed_field = if let Some(field) = field {
        let proposed = field_spec(field)?;
        refuse_known_as(&proposed)?;
        refuse_narrows(&proposed)?;
        refuse_roles(&proposed)?;
        properties.insert("proposed_field".to_owned(), proposed::capture(&proposed));
        let owners = graph.owners(&proposed.name, None);
        if !owners.is_empty() {
            properties.insert("matched_field_wording".to_owned(), json!(proposed.name));
        }
        Some((proposed, owners))
    } else {
        None
    };
    let mut writes = Writes::new(ctx.token);
    let mut warnings = Vec::new();
    let item = writes.create_entity(
        FORM_ITEM,
        &spec.label,
        spec.description.as_deref(),
        properties,
    )?;
    writes.link(parent, EdgeRelation::Contains, item);

    let mut reply = json!({
        "item": {"id": item.to_string(), "label": spec.label, "form": key},
    });
    if let Some((field, value)) = value_target {
        refuse_role(
            &declared,
            &spec.label,
            about.as_deref(),
            &field.name,
            &roles_of(field),
        )?;
        if spec.item_kind != "choice" {
            warnings.push(format!(
                "item \"{}\" has kind \"{}\" but binds a choice value of field \"{}\" with value_type \"{}\"",
                spec.label,
                spec.item_kind,
                field.name,
                prop_text(field, "value_type").as_deref().unwrap_or("unknown")
            ));
        }
        writes.link(item, EdgeRelation::VariantOf, value.id);
        reply["field"] = json!({"id": field.id.to_string(), "name": field.name});
        reply["value"] = json!({"id": value.id.to_string(), "name": value.name});
        reply["status"] = json!("bound");
    } else if let Some(target) = same_as {
        let field = graph.find_field(&target)?;
        refuse_general(&graph, field)?;
        refuse_role(
            &declared,
            &spec.label,
            about.as_deref(),
            &field.name,
            &roles_of(field),
        )?;
        let (added, _) = bind_same(
            ctx,
            &graph,
            &mut writes,
            Printed {
                id: item,
                label: &spec.label,
                form: &key,
            },
            field,
            &[],
            &mut warnings,
        )
        .await?;
        reply["status"] = json!("same");
        reply["field"] = json!({"id": field.id.to_string(), "name": field.name});
        reply["alias_added"] = json!(added);
    } else if let Some((mut proposed, owners)) = proposed_field {
        reply["proposed_field"] = proposed::capture(&proposed);
        if !owners.is_empty() {
            reply["status"] = json!("match");
            reply["proposed"] = json!(proposed.name);
            reply["candidates"] =
                Value::Array(owners.iter().map(|f| field_reply(&graph, f)).collect());
            reply["next"] = json!("The item was added without a field. If it means what a candidate means, call forms.same with the item and that field; if it means something else, call forms.split with that field, the item and two new names.");
        } else {
            let near = nearest(
                &graph,
                &proposed.name,
                &proposed.definition,
                &proposed.value_type,
            );
            if near.is_empty() {
                refuse_former_name(ctx, &graph, &proposed.name, None).await?;
                keep_free_aliases(&graph, &mut proposed, &mut warnings);
                drop_claimed_aliases(ctx, &graph, &mut proposed, &mut warnings).await?;
                let (id, _) = stage_field(&mut writes, &proposed)?;
                claim_field_wordings(&mut writes, id, &proposed);
                writes.link(item, EdgeRelation::VariantOf, id);
                reply["status"] = json!("new_field");
                reply["field"] = json!({"id": id.to_string(), "name": proposed.name});
            } else {
                reply["status"] = json!("no_match");
                reply["proposed"] = json!(proposed.name);
                reply["nearest"] = Value::Array(near);
                reply["next"] = json!("The item was added without a field. Call forms.same with the item and one of the nearest fields, or with new_field to create the proposed field.");
            }
        }
    } else {
        reply["status"] = json!("no_field_needed");
    }

    let committed = writes.commit(ctx.runtime, ctx.registry, ctx.token).await?;
    warnings.extend(committed.index_warning);
    reply["warnings"] = json!(warnings);
    Ok(reply)
}

/// forms.same: an unbound item means an existing field, or a new one.
pub(crate) async fn same(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    attempts(ctx, |graph| same_from(ctx, params.clone(), graph)).await
}

/// forms.same against `graph`, the namespace as read before the write.
async fn same_from(ctx: &Ctx<'_>, params: Value, graph: Graph) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let item_spec_text = params::text(&args, "item")?;
    let field = params::opt_text(&args, "field")?;
    let new_field = params::object(&args, "new_field")?;
    let further = params::string_list(&args, "aliases")?;
    if field.is_some() == new_field.is_some() {
        return Err(invalid("pass exactly one of field and new_field"));
    }

    let item = item_of(&graph, &item_spec_text)?;
    refuse_bound(&graph, item)?;
    let form = prop_text(item, "form_key").unwrap_or_default();
    let item_label = label(item);

    let mut writes = Writes::new(ctx.token);
    let mut warnings = Vec::new();
    let mut reply = json!({"status": "bound", "item": {"id": item.id.to_string(), "label": item_label, "form": form}});
    let mut settled = Vec::new();
    if let Some(field) = field {
        let field = graph.find_field(&field)?;
        refuse_general(&graph, field)?;
        refuse_role(
            &declared_on(&graph.subjects_of(&form)),
            &item_label,
            prop_text(item, "about").as_deref(),
            &field.name,
            &roles_of(field),
        )?;
        // The item write goes first: a concurrent call that bound the item
        // changed it, so this write loses on the item before it would repeat
        // that call's edge.
        settled = settle_pending(
            &graph,
            &mut writes,
            item,
            "forms.same",
            field.id,
            &graph_values(&graph, field.id),
            &mut warnings,
        )?;
        let (added, more) = bind_same(
            ctx,
            &graph,
            &mut writes,
            Printed {
                id: item.id,
                label: &item_label,
                form: &form,
            },
            field,
            &further,
            &mut warnings,
        )
        .await?;
        reply["field"] = json!({"id": field.id.to_string(), "name": field.name});
        reply["alias_added"] = json!(added);
        reply["aliases_added"] = json!(more);
    } else if let Some(new_field) = new_field {
        let mut proposed = field_spec(new_field)?;
        refuse_known_as(&proposed)?;
        refuse_narrows(&proposed)?;
        refuse_roles(&proposed)?;
        proposed.aliases.extend(further);
        let owners = graph.owners(&proposed.name, None);
        if !owners.is_empty() {
            return Err(invalid(format!(
                "field_name_taken: \"{}\" already names {}; pass field to bind to it, or use forms.split",
                proposed.name,
                quoted_names(&owners)
            )));
        }
        refuse_former_name(ctx, &graph, &proposed.name, None).await?;
        keep_free_aliases(&graph, &mut proposed, &mut warnings);
        drop_claimed_aliases(ctx, &graph, &mut proposed, &mut warnings).await?;
        let (id, values) = stage_field(&mut writes, &proposed)?;
        claim_field_wordings(&mut writes, id, &proposed);
        writes.link(item.id, EdgeRelation::VariantOf, id);
        settled = settle_pending(
            &graph,
            &mut writes,
            item,
            "forms.same",
            id,
            &values,
            &mut warnings,
        )?;
        decision_note(
            &mut writes,
            &format!(
                "The item \"{item_label}\" on {form} means the new field \"{}\".",
                proposed.name
            ),
            map([
                ("verb", json!("forms.same")),
                ("field", json!(proposed.name)),
                ("wording", json!(item_label)),
                ("form", json!(form)),
            ]),
            id,
        )?;
        reply["field"] = json!({"id": id.to_string(), "name": proposed.name});
        reply["aliases"] = json!(alias_list(&proposed.name, &proposed.aliases));
    }
    reply["rules_settled"] = json!(settled);

    let committed = writes.commit(ctx.runtime, ctx.registry, ctx.token).await?;
    warnings.extend(committed.index_warning);
    reply["warnings"] = json!(warnings);
    Ok(reply)
}

/// forms.split: the item's wording names a different field than the live
/// field of that name. One transaction, logged.
pub(crate) async fn split(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    attempts(ctx, |graph| split_from(ctx, params.clone(), graph)).await
}

/// forms.split against `graph`, the namespace as read before the write.
async fn split_from(ctx: &Ctx<'_>, params: Value, graph: Graph) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let field_spec_text = params::text(&args, "field")?;
    let item_spec_text = params::text(&args, "item")?;
    let existing_name = params::text(&args, "existing_name")?;
    let new_name = params::text(&args, "new_name")?;
    let new_definition = params::text(&args, "new_definition")?;
    let existing_definition = params::opt_text(&args, "existing_definition")?;
    let general_definition = params::opt_text(&args, "general_definition")?;

    let field = graph.find_field(&field_spec_text)?;
    refuse_general(&graph, field)?;
    let item = item_of(&graph, &item_spec_text)?;
    refuse_bound(&graph, item)?;

    // A field selector can be a UUID or the canonical name even when the
    // item's proposal matched an alias. Older unbound items may only carry
    // the pending wording or their printed label.
    let held_wordings = alias_list(&field.name, &aliases(field));
    let shared = [
        prop_text(item, "matched_field_wording"),
        prop_text(item, "field_pending"),
        Some(label(item)),
        Some(field_spec_text),
    ]
    .into_iter()
    .flatten()
    .find_map(|wording| {
        let folded = normalize(&wording);
        held_wordings
            .iter()
            .find(|held| normalize(held) == folded)
            .cloned()
    })
    .unwrap_or_else(|| field.name.clone());
    let shared_folded = normalize(&shared);
    let existing_folded = normalize(&existing_name);
    let new_folded = normalize(&new_name);
    if existing_folded == new_folded {
        return Err(invalid("existing_name and new_name must differ"));
    }
    if existing_folded == shared_folded || new_folded == shared_folded {
        return Err(invalid(format!(
            "the new names must differ from the shared wording \"{shared}\""
        )));
    }
    for (name, except) in [(&existing_name, Some(field.id)), (&new_name, None)] {
        let owners = graph.owners(name, except);
        if !owners.is_empty() {
            return Err(invalid(format!(
                "field_name_taken: \"{name}\" already names {}",
                quoted_names(&owners)
            )));
        }
        refuse_former_name(ctx, &graph, name, except).await?;
    }
    let others = graph.owners(&shared, Some(field.id));
    if !others.is_empty() {
        return Err(invalid(format!(
            "shared_wording_ambiguous: \"{shared}\" also names {}; resolve that first",
            quoted_names(&others)
        )));
    }
    let value_type = prop_text(field, "value_type").unwrap_or_else(|| "text".to_owned());
    let form = prop_text(item, "form_key").unwrap_or_default();
    let item_label = label(item);

    let mut writes = Writes::new(ctx.token);

    let mut properties = props(field);
    let mut kept = vec![existing_name.clone()];
    for alias in aliases(field) {
        let folded = normalize(&alias);
        if folded != shared_folded
            && folded != existing_folded
            && !kept.iter().any(|k| normalize(k) == folded)
        {
            kept.push(alias);
        }
    }
    properties.insert("aliases".to_owned(), json!(kept));
    let mut former = strings(properties.get("former_names"));
    let old_name = normalize(&field.name);
    if old_name != shared_folded && old_name != existing_folded {
        former.push(field.name.clone());
    }
    former.push(shared.clone());
    properties.insert("former_names".to_owned(), json!(former));
    if let Some(definition) = &existing_definition {
        properties.insert("definition".to_owned(), json!(definition));
    }
    writes.update_entity(field, Some(&existing_name), None, Some(properties))?;
    // A name with no word in it folds to nothing and claims nothing, as for a
    // new field.
    if !existing_folded.is_empty() {
        writes.add_key(field.id, wording_key(&existing_name));
    }

    let (narrow, _) = stage_field(
        &mut writes,
        &FieldSpec {
            name: new_name.clone(),
            definition: new_definition,
            value_type: value_type.clone(),
            aliases: Vec::new(),
            values: Vec::new(),
            exclusive: false,
            comparison: prop_text(field, "comparison"),
            known_as: Vec::new(),
            narrows: None,
            roles: Vec::new(),
        },
    )?;
    writes.link(item.id, EdgeRelation::VariantOf, narrow);
    if !new_folded.is_empty() {
        writes.add_key(narrow, wording_key(&new_name));
    }
    let mut warnings = Vec::new();
    let settled = settle_pending(
        &graph,
        &mut writes,
        item,
        "forms.split",
        narrow,
        &HashMap::new(),
        &mut warnings,
    )?;

    let general = writes.create_entity(
        FIELD,
        &shared,
        None,
        map([
            (
                "definition",
                json!(general_definition
                    .unwrap_or_else(|| format!("Any of: {existing_name}; {new_name}."))),
            ),
            ("value_type", json!(value_type)),
            ("aliases", json!([shared])),
            ("general", json!(true)),
            ("means", json!([field.id.to_string(), narrow.to_string()])),
        ]),
    )?;
    writes.link(general, EdgeRelation::Contains, field.id);
    writes.link(general, EdgeRelation::Contains, narrow);

    decision_note(
        &mut writes,
        &format!(
            "The wording \"{shared}\" names two fields: the items that already meant it now mean \"{existing_name}\", and the item \"{item_label}\" on {form} means \"{new_name}\"."
        ),
        map([
            ("verb", json!("forms.split")),
            ("shared_name", json!(shared)),
            ("existing_name", json!(existing_name)),
            ("new_name", json!(new_name)),
            ("form", json!(form)),
        ]),
        general,
    )?;

    let committed = writes.commit(ctx.runtime, ctx.registry, ctx.token).await?;
    warnings.extend(committed.index_warning);
    Ok(json!({
        "rules_settled": settled,
        "status": "split",
        "general": {"id": general.to_string(), "name": shared},
        "existing": {"id": field.id.to_string(), "name": existing_name},
        "new": {"id": narrow.to_string(), "name": new_name},
        "item": {"id": item.id.to_string(), "label": item_label, "form": form},
        "warnings": warnings,
    }))
}

/// forms.replay: rebuild an exported graph, in one transaction when it fits in one forms write
/// and in units otherwise (ADR-223 Amendment 3).
pub(crate) async fn replay(ctx: &Ctx<'_>, params: Value) -> Result<Value, RuntimeError> {
    replay_within(ctx, params, ReplayLimits::default()).await
}

/// forms.replay with its units cut, and the run stopped, as `limits` says.
async fn replay_within(
    ctx: &Ctx<'_>,
    params: Value,
    limits: ReplayLimits,
) -> Result<Value, RuntimeError> {
    attempts(ctx, |graph| {
        replay_units_from(ctx, params.clone(), graph, limits)
    })
    .await
}

/// forms.replay against `graph`, the namespace as read before the write.
#[cfg(test)]
async fn replay_from(ctx: &Ctx<'_>, params: Value, graph: Graph) -> Result<Value, RuntimeError> {
    replay_units_from(ctx, params, graph, ReplayLimits::default()).await
}

/// forms.replay against `graph`: validate the whole document, then write it as one write, start
/// a replay of several units, resume the one the namespace's marker names, or, with `abandon`,
/// remove it.
async fn replay_units_from(
    ctx: &Ctx<'_>,
    params: Value,
    graph: Graph,
    limits: ReplayLimits,
) -> Result<Value, RuntimeError> {
    let args = params::args(params)?;
    let abandon = replay_units::abandon_requested(&args)?;
    let doc = params::object(&args, "document")?.ok_or_else(|| invalid("document is required"))?;
    replay_necessity::check(doc)?;
    super::replay_premises::check(doc)?;
    super::replay_computed::check(doc)?;
    rule_origin::replay(doc)?;
    let digest = replay_units::digest(doc)?;
    match replay_units::marker(ctx).await? {
        Some(marker) if abandon && marker.abandons(&digest) => {
            let replay = marker.replay_id();
            let staged = stage_replay(ctx.token, doc, &graph, &ReplayIds::Derived(replay))?;
            replay_units::abandon(ctx, staged, &digest, &marker, limits).await
        }
        None if abandon => Err(replay_units::not_in_progress(&digest)),
        Some(marker) if !abandon && marker.resumes(&digest) => {
            let replay = marker.replay_id();
            let staged = stage_replay(ctx.token, doc, &graph, &ReplayIds::Derived(replay))?;
            replay_units::resume(ctx, staged, &digest, replay, marker.written(), limits).await
        }
        Some(marker) => Err(replay_units::in_progress(&marker)),
        None => {
            let staged = stage_replay(ctx.token, doc, &graph, &ReplayIds::Drawn)?;
            if replay_units::units(&staged.rows, limits.unit_capacity()).len() == 1 {
                let mut writes = Writes::new(ctx.token);
                for row in staged.rows {
                    writes.append(row.writes);
                }
                let committed = writes
                    .commit_replay(ctx.runtime, ctx.registry, ctx.token)
                    .await?;
                return Ok(json!({
                    "replayed": true,
                    "counts": staged.counts,
                    "warnings": committed.index_warning.into_iter().collect::<Vec<_>>(),
                }));
            }
            replay_units::refuse_oversized_rows(&staged.rows, limits)?;
            let replay = Uuid::new_v4();
            let staged = stage_replay(ctx.token, doc, &graph, &ReplayIds::Derived(replay))?;
            replay_units::write_units(ctx, staged, &digest, replay, 0, limits).await
        }
    }
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "replay_measurement_tests.rs"]
mod replay_measurement_tests;
