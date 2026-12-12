//! Reads of the forms pack and the checks operation.define makes against what it has loaded.

use serde_json::json;

use super::{
    col_text, corrupt, fold, form_answers, read_check_reply, reads_form, resolve,
    subjects_revision, Applied, BTreeMap, BTreeSet, Compiled, Document, FormCheck, HashMap,
    Identity, Loaded, NamespaceToken, OperationPack, OperationType, Params, Payload, Prepared,
    Refusal, RequestIdentity, Requiring, RequiringLine, RuntimeError, SqlRow, StepType,
    StorageResult, Subject, Terms, Value, VerbRegistry,
};

/// A read of the forms pack, made as the caller. Inside a declared verb called with a namespace
/// (ADR-007), a read that names no namespace runs in the verb's scope: it writes the namespace
/// the verb writes, reads the set the verb reads, and is reported to the gate as declared.
pub(crate) async fn forms_read(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    verb: &str,
    args: Value,
) -> Result<Value, RuntimeError> {
    if token.declared_default_read() {
        Box::pin(registry.dispatch_in_scope(verb, args, token)).await
    } else {
        Box::pin(registry.dispatch_with_identity(
            verb,
            args,
            Some(RequestIdentity::from_token(token)),
        ))
        .await
    }
}

/// The most names one `forms.neighbourhood` call takes (ADR-222 A22.1).
const NODES_PER_READ: usize = 1_000;

/// What `forms.neighbourhood` answers for each of `names`, read with `nodes` (ADR-222 A22.1) in
/// `namespace` when given and else in the caller's, as the caller, in calls of at most 1,000
/// names: in the order given, each name's reply, or the refusal a call with that name as `node`
/// gives. A call refused as a whole stands as the refusal of the first name it carried, and the
/// list ends there, where reading those names one at a time would have stopped.
pub(crate) async fn neighbourhoods(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: Option<&str>,
    names: &[String],
) -> Vec<Result<Value, RuntimeError>> {
    let mut read = Vec::with_capacity(names.len());
    for chunk in names.chunks(NODES_PER_READ) {
        let mut args = json!({ "nodes": chunk });
        if let Some(namespace) = namespace {
            args["namespace"] = json!(namespace);
        }
        let mut reply = match forms_read(registry, token, "forms.neighbourhood", args).await {
            Ok(reply) => reply,
            Err(error) => {
                read.push(Err(error));
                return read;
            }
        };
        let entries = match reply["replies"].take() {
            Value::Array(entries) if entries.len() == chunk.len() => entries,
            entries => {
                read.push(Err(RuntimeError::Internal(format!(
                    "forms.neighbourhood answered {} entries for {} names",
                    entries.as_array().map_or(0, Vec::len),
                    chunk.len()
                ))));
                return read;
            }
        };
        for (name, mut entry) in chunk.iter().zip(entries) {
            if entry["node"].as_str() != Some(name.as_str()) {
                read.push(Err(RuntimeError::Internal(format!(
                    "forms.neighbourhood answered {} where \"{name}\" was asked",
                    entry["node"]
                ))));
                return read;
            }
            let refused = entry["refused"].as_str().map(str::to_owned);
            read.push(match (entry.get_mut("reply").map(Value::take), refused) {
                (Some(reply), None) => Ok(reply),
                (None, Some(message)) => Err(RuntimeError::InvalidInput(message)),
                _ => Err(RuntimeError::Internal(format!(
                    "forms.neighbourhood answered \"{name}\" with neither one reply nor one refusal"
                ))),
            });
        }
    }
    read
}

/// The error for a name `neighbourhoods` gave no entry, which happens only after an entry that
/// every caller stops at.
fn unanswered(name: &str) -> RuntimeError {
    RuntimeError::Internal(format!("forms.neighbourhood gave no answer for \"{name}\""))
}

/// A document type's `forms.neighbourhood` reply, read in `namespace` when given and else in
/// the caller's, or none when the forms pack holds no document type by that id there. Every
/// caller refuses on none, so a type it cannot read is never taken as one with no lines; a reply
/// that is not a document type node is an error. Only the forms pack's own answer for a type it
/// holds no node of means none: any other refusal of the read (a malformed namespace, a namespace
/// the caller may not read) is returned as an error naming it, never reported as not loaded.
pub(super) async fn document_type_node(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: Option<&str>,
    id: &str,
) -> Result<Option<Value>, RuntimeError> {
    let mut args = json!({ "node": format!("document_type:{id}") });
    if let Some(namespace) = namespace {
        args["namespace"] = json!(namespace);
    }
    document_type_read(
        forms_read(registry, token, "forms.neighbourhood", args).await,
        namespace,
        id,
    )
}

/// What one read of `document_type:<id>` means, as `document_type_node` takes it: the node,
/// none when the forms pack holds no document type by that id, or an error.
fn document_type_read(
    read: Result<Value, RuntimeError>,
    namespace: Option<&str>,
    id: &str,
) -> Result<Option<Value>, RuntimeError> {
    match read {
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
pub(super) fn not_loaded(id: &str) -> String {
    format!("no document type \"{id}\" is loaded")
}

/// The requiring lines of each document type in `sought`, read in `namespace` where the type is
/// published, with the issuer class of each document type those lines require and the form
/// revisions whose lines were read (ADR-222 A8.3), and the forms of each sought type, which
/// the frontier checks (A12.1). Nothing is read when nothing is sought. A
/// type the forms pack does not return there is refused (`unknown_document_type`), as record
/// refuses it, so the frontier never reports an unreadable type as one that requires nothing.
pub(super) async fn read_requiring(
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
pub(super) fn outline_items(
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
/// the namespace. An id the forms pack holds no node with is such a refusal: trace and the typed
/// reads keep it (ADR-222 A32.7).
pub(super) async fn field_lines(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    field: &str,
) -> Result<Value, RuntimeError> {
    read_field(registry, token, namespace, field, false).await
}

/// [`field_lines`] for the check of an operation opened with no type (ADR-222 A32.6): an id the
/// forms pack holds no node with is also a field it does not hold, and reads as null, as an
/// absent name does.
pub(super) async fn untyped_field_lines(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    field: &str,
) -> Result<Value, RuntimeError> {
    read_field(registry, token, namespace, field, true).await
}

async fn read_field(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    field: &str,
    absent_id_is_unheld: bool,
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
        Err(RuntimeError::InvalidInput(message))
            if message == not_named(field.trim())
                || (absent_id_is_unheld && message == no_node_with_id(field.trim())) =>
        {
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
pub(super) fn not_named(name: &str) -> String {
    format!("no form, field or term is named \"{name}\"")
}

/// The refusal `forms.neighbourhood` gives when it holds no node with the id `id` in the
/// namespace read (khive-pack-forms `find_node`).
fn no_node_with_id(id: &str) -> String {
    format!("no forms node has id {id}")
}

/// The lines a field reply says state the field (ADR-222 A2.8).
pub(super) fn stated_by(reply: &Value) -> Vec<Value> {
    reply["stated_by"].as_array().cloned().unwrap_or_default()
}

/// Refuse a type whose slot names a kind, role or relation that is not a term of the
/// namespace by name or alias. The terms are read only when a slot names one.
pub(super) async fn check_terms(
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

pub(super) fn subject_ids(row: &SqlRow) -> StorageResult<Vec<String>> {
    serde_json::from_str(&col_text(row, "subject_ids")?)
        .map_err(|e| corrupt(format!("column subject_ids: {e}")))
}

pub(super) fn summary(type_: &Compiled) -> Value {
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

/// What a refusal of a field the forms pack does not hold says to do: the two ways a field
/// is declared. The operation.define help says the same.
const DECLARE_A_FIELD: &str = "a field is declared in one of two ways: forms.load a document \
    that lists it under fields and has an item stating it (document_type {id, name, system: \
    true} for a record a system keeps) or asking for it (a document type with an origin for a \
    line a person fills in), or forms.add_item an item proposing it on a form already loaded, \
    then forms.same with new_field when the reply is no_match";

/// Refuse a requirement or product that names a field the forms pack does not hold, or names
/// it by anything but its canonical name in some case and spacing. The distinct names are read
/// in one `forms.neighbourhood` call (ADR-222 A22.2) and decided in order, each as its own read
/// was decided. A blank name is read alone, in its place: a `nodes` list holding one is refused
/// as a whole, which would refuse it with another message and in the place of the list's first
/// name. Returns each field by its folded name: its canonical name and its value type.
pub(super) async fn read_fields(
    params: &Params,
    named: &BTreeSet<String>,
    registry: &VerbRegistry,
    token: &NamespaceToken,
) -> Result<BTreeMap<String, (String, String)>, RuntimeError> {
    let mut fields = BTreeMap::new();
    let names: Vec<String> = named
        .iter()
        .filter(|name| !name.trim().is_empty())
        .cloned()
        .collect();
    let mut read = if names.is_empty() {
        Vec::new()
    } else {
        neighbourhoods(registry, token, None, &names).await
    }
    .into_iter();
    for field in named {
        let unknown = |why: &str| {
            params.refused(Refusal::new(
                "unknown_field",
                format!("field \"{field}\" {why}; load it with forms.load"),
            ))
        };
        let answer = if field.trim().is_empty() {
            forms_read(
                registry,
                token,
                "forms.neighbourhood",
                json!({ "node": field }),
            )
            .await
        } else {
            read.next().unwrap_or_else(|| Err(unanswered(field)))
        };
        let reply = match answer {
            Ok(reply) => reply,
            Err(RuntimeError::InvalidInput(message)) => {
                return Err(params.refused(Refusal::new(
                    "unknown_field",
                    format!(
                        "field \"{field}\" is not a field of this namespace \
                         (forms.neighbourhood: {message}); {DECLARE_A_FIELD}"
                    ),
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
pub(super) fn check_value_types(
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
/// place is a document type or system, named by its id; the places are read in one
/// `forms.neighbourhood` call as `document_type:<id>`, as the caller (ADR-222 A22.2), and
/// decided in order, each as its own read was decided.
pub(super) async fn check_places(
    params: &Params,
    document: &Document,
    registry: &VerbRegistry,
    token: &NamespaceToken,
) -> Result<(), RuntimeError> {
    let Some((_, order)) = &document.source_order else {
        return Ok(());
    };
    let names: Vec<String> = order
        .places
        .iter()
        .filter(|place| !place.contains('@'))
        .map(|place| format!("document_type:{place}"))
        .collect();
    let mut read = if names.is_empty() {
        Vec::new()
    } else {
        neighbourhoods(registry, token, None, &names).await
    }
    .into_iter();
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
        let reply = match read.next().unwrap_or_else(|| Err(unanswered(place))) {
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
/// not loaded in the publishing namespace (ADR-222 A8.1a). The types are read in one
/// `forms.neighbourhood` call as `document_type:<id>`, as the caller (ADR-222 A22.2), and
/// decided in order, each as its own read was decided.
pub(super) async fn check_document_types(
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
    if named.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = named
        .keys()
        .map(|document_type| format!("document_type:{document_type}"))
        .collect();
    let mut read = neighbourhoods(registry, token, None, &names)
        .await
        .into_iter();
    for (document_type, step_type) in &named {
        let reply = read
            .next()
            .unwrap_or_else(|| Err(unanswered(document_type)));
        if document_type_read(reply, None, document_type)?.is_none() {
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

impl OperationPack {
    /// One `forms.check` per form of the document types the frontier reads (ADR-222 A12.1): the
    /// current revision of each form, checked alone with the answers of A12.2, in the
    /// namespace that publishes the type. Returns what the frontier reads of each reply, with
    /// the slot each subject of the revision resolves to by A1.3 and its printed items, and the
    /// revisions checked.
    pub(super) async fn check_forms(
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
                not_this_type: resolution
                    .subjects
                    .iter()
                    .filter(|view| view["not_this_type"] == true)
                    .filter_map(|view| Some(view["subject"].as_str()?.to_owned()))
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
}

/// The bindings among `items`, each as its slot and its identity.
pub(super) fn bound(items: &[Prepared]) -> Vec<(&str, &Identity)> {
    items
        .iter()
        .filter_map(|item| match &item.payload {
            Payload::Binding { slot, identity, .. } => Some((slot.as_str(), identity)),
            _ => None,
        })
        .collect()
}

/// Refuses, as `slot_kind_mismatch`, a binding whose identity is of another kind than its slot
/// declares. Both kinds are read in the term lists of the namespace that publishes the type, so
/// an alias of a kind names that kind. A slot that declares no kind takes an identity of any kind,
/// and a slot the type does not declare is left to the check that refuses it by name. The term
/// lists are read only when a binding names a slot that declares a kind. open, bind and record
/// come here; import_records does not, so a binding it loads is kept as written.
pub(super) async fn check_slot_kinds(
    params: &Params,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    type_namespace: &str,
    definition: &OperationType,
    bindings: &[(&str, &Identity)],
) -> Result<(), RuntimeError> {
    let declared: Vec<(&str, &str, &Identity)> = bindings
        .iter()
        .filter_map(|(slot, identity)| {
            Some((*slot, definition.slot(slot)?.kind.as_deref()?, *identity))
        })
        .collect();
    if declared.is_empty() {
        return Ok(());
    }
    let reply = forms_read(
        registry,
        token,
        "forms.terms",
        json!({ "namespace": type_namespace }),
    )
    .await?;
    let terms = Terms::from_reply(&reply);
    for (slot, kind, identity) in declared {
        if terms.canonical("kind", kind) != terms.canonical("kind", &identity.kind) {
            return Err(params.refused(Refusal::new(
                "slot_kind_mismatch",
                format!(
                    "slot {slot} of {} is of kind {kind}, and the identity offered, {}, is of kind {}",
                    definition.id, identity.key, identity.kind
                ),
            )));
        }
    }
    Ok(())
}
