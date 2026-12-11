//! Forms-derived frontier reads for an operation opened without a type.

use super::*;
use crate::frontier::untyped_provenance::{GraphError, ProvenanceGraph};
use crate::resolve::{resolve_bindings, BoundSlot};
use std::collections::VecDeque;

pub(super) const LIMIT: usize = 1_000;

/// Forms compares field wordings as lowercase alphanumeric words.
fn field_wording(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            word.chars()
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolve the field exactly as Forms does, using caller-authorized Forms reads. A name hit
/// outranks aliases; printed-label hits do not identify a field. Ambiguous or unknown fields
/// remain unresolved for forms.check. UUID reads cannot be shadowed by a same-name form.
pub(super) async fn resolve_field(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    namespace: &str,
    wording: &str,
) -> Result<Option<(String, String)>, RuntimeError> {
    // Forms trims answer fields before checking whether they are IDs.
    let id_wording = wording.trim();
    if let Ok(requested_id) = uuid::Uuid::parse_str(id_wording) {
        return match forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({"node":id_wording,"namespace":namespace}),
        )
        .await
        {
            Ok(reply) => {
                let id = reply["node"]["id"]
                    .as_str()
                    .and_then(|id| uuid::Uuid::parse_str(id).ok())
                    .filter(|id| *id == requested_id)
                    .ok_or_else(|| {
                        RuntimeError::Internal(format!(
                            "forms.neighbourhood of {wording:?} gave the wrong field id"
                        ))
                    })?;
                let kind = reply["node"]["type"].as_str().ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "forms.neighbourhood of {wording:?} gave no node type"
                    ))
                })?;
                if kind != "field" {
                    return Ok(None);
                }
                let name = reply["node"]["name"].as_str().ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "forms.neighbourhood of {wording:?} gave no field name"
                    ))
                })?;
                Ok(Some((id.to_string(), name.to_owned())))
            }
            Err(RuntimeError::InvalidInput(message))
                if message == format!("no forms node has id {id_wording}") =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        };
    }
    let folded = field_wording(wording);
    if folded.is_empty() {
        return match forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({"node":wording,"namespace":namespace}),
        )
        .await
        {
            Ok(reply) if reply["node"]["type"] == "field" => {
                let id = reply["node"]["id"]
                    .as_str()
                    .and_then(|id| uuid::Uuid::parse_str(id).ok())
                    .ok_or_else(|| {
                        RuntimeError::Internal(format!(
                            "forms.neighbourhood of {wording:?} gave no valid field id"
                        ))
                    })?;
                let name = reply["node"]["name"].as_str().ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "forms.neighbourhood of {wording:?} gave no field name"
                    ))
                })?;
                Ok(Some((id.to_string(), name.to_owned())))
            }
            Ok(reply) if reply["node"]["type"].is_string() => {
                Err(field_unresolved(wording, "shadowed by a non-field node"))
            }
            Ok(_) => Err(RuntimeError::Internal(format!(
                "forms.neighbourhood of {wording:?} gave no node type"
            ))),
            Err(RuntimeError::InvalidInput(message))
                if message == format!("no form, field or term is named \"{wording}\"") =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        };
    }
    let reply = forms_read(registry, token, "forms.resolve", json!({"text":wording,"types":["field"],"min_rung":"exact","limit":100,"namespace":namespace})).await?;
    let hits = reply["hits"]
        .as_array()
        .ok_or_else(|| RuntimeError::Internal("forms.resolve gave no hits list".to_owned()))?;
    let total = reply["total"]
        .as_u64()
        .ok_or_else(|| RuntimeError::Internal("forms.resolve gave no total".to_owned()))?;
    let boundary = hits
        .last()
        .map(|hit| {
            hit["rank"]
                .as_u64()
                .ok_or_else(|| RuntimeError::Internal("forms.resolve field has no rank".to_owned()))
        })
        .transpose()?;
    let mut candidates: BTreeMap<String, Value> = BTreeMap::new();
    for hit in hits {
        let id = hit["id"]
            .as_str()
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .ok_or_else(|| {
                RuntimeError::Internal("forms.resolve field has no valid id".to_owned())
            })?;
        if hit["type"] != "field" || hit["rank"].as_u64().is_none() {
            return Err(RuntimeError::Internal(
                "forms.resolve returned a malformed field hit".to_owned(),
            ));
        }
        candidates.insert(id.to_string(), hit.clone());
    }
    let general = reply["general"]
        .as_array()
        .ok_or_else(|| RuntimeError::Internal("forms.resolve gave no general list".to_owned()))?;
    for field in general {
        let id = field["id"]
            .as_str()
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .ok_or_else(|| {
                RuntimeError::Internal("forms.resolve general field has no valid id".to_owned())
            })?;
        let node = forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({"node":id.to_string(),"namespace":namespace}),
        )
        .await?;
        if node["node"]["type"] != "field"
            || node["node"]["id"]
                .as_str()
                .and_then(|held| uuid::Uuid::parse_str(held).ok())
                != Some(id)
        {
            return Err(RuntimeError::Internal(format!(
                "forms.neighbourhood of {id} gave a different node"
            )));
        }
        candidates.insert(id.to_string(), node["field"].clone());
    }
    let mut names = Vec::new();
    let mut owners = Vec::new();
    for (id, field) in candidates {
        let name = field["name"]
            .as_str()
            .ok_or_else(|| RuntimeError::Internal("forms field has no name".to_owned()))?;
        let aliases = field["aliases"]
            .as_array()
            .ok_or_else(|| RuntimeError::Internal("forms field has no aliases list".to_owned()))?;
        if !aliases.iter().all(Value::is_string) {
            return Err(RuntimeError::Internal(
                "forms field has malformed aliases".to_owned(),
            ));
        }
        let named = field_wording(name) == folded;
        let aliased = aliases
            .iter()
            .filter_map(Value::as_str)
            .any(|alias| field_wording(alias) == folded);
        if named {
            names.push((id.clone(), name.to_owned()));
        }
        if named || aliased {
            owners.push((id, name.to_owned()));
        }
    }
    // Name matches rank before aliases, which rank before printed labels. A
    // truncated page ending among labels still proves all names and aliases;
    // a page ending among aliases proves all canonical names. General fields
    // are returned separately and checked above even when their children fill
    // the hit page. Only refuse when truncation can change the chosen field.
    ensure_candidate_completeness(wording, total, hits.len(), boundary, names.len())?;
    if names.len() == 1 {
        return Ok(names.pop());
    }
    if owners.len() == 1 {
        return Ok(owners.pop());
    }
    Ok(None)
}

fn ensure_candidate_completeness(
    wording: &str,
    total: u64,
    returned: usize,
    boundary: Option<u64>,
    names: usize,
) -> Result<(), RuntimeError> {
    if total <= returned as u64 {
        return Ok(());
    }
    let rank = boundary.ok_or_else(|| {
        RuntimeError::Internal("forms.resolve truncated an empty page".to_owned())
    })?;
    let proven = names > 1 || (names == 1 && rank > 0) || (names == 0 && rank > 1);
    if !proven {
        return Err(field_unresolved(
            wording,
            &format!("truncated: {total} candidates"),
        ));
    }
    Ok(())
}

fn field_unresolved(wording: &str, cause: &str) -> RuntimeError {
    RuntimeError::InvalidInput(format!(
        "operation.frontier: {}",
        Refusal::new(
            "untyped_frontier_field_unresolved",
            format!("field {wording:?}: {cause}")
        )
    ))
}

/// Reject a partial vocabulary rather than silently resolving against guessed terms.
pub(super) fn checked_terms(reply: &Value) -> Result<Terms, RuntimeError> {
    for key in ["kinds", "roles", "relations", "counting_qualifiers"] {
        let entries = reply["terms"][key]
            .as_array()
            .ok_or_else(|| RuntimeError::Internal(format!("forms.terms gave no {key} list")))?;
        for term in entries {
            let valid = term["name"]
                .as_str()
                .is_some_and(|name| !name.trim().is_empty())
                && term["aliases"]
                    .as_array()
                    .is_some_and(|aliases| aliases.iter().all(Value::is_string))
                && term["carries"].is_boolean()
                && term
                    .get("definition")
                    .is_some_and(|definition| definition.is_null() || definition.is_string());
            if !valid {
                return Err(RuntimeError::Internal(format!(
                    "forms.terms gave a malformed {key} term"
                )));
            }
        }
    }
    Ok(Terms::from_reply(reply))
}

fn checked_issuer_roles(
    reply: &Value,
) -> Result<Vec<crate::frontier::untyped::IssuerRole>, RuntimeError> {
    let roles = reply["terms"]["roles"]
        .as_array()
        .ok_or_else(|| RuntimeError::Internal("forms.terms gave no roles list".to_owned()))?;
    roles
        .iter()
        .map(|role| {
            let classes = role["issuer_classes"].as_array().ok_or_else(|| {
                RuntimeError::Internal("forms.terms gave a role without issuer_classes".to_owned())
            })?;
            let classes = classes
                .iter()
                .map(|class| {
                    class
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            RuntimeError::Internal(
                                "forms.terms gave a malformed issuer class".to_owned(),
                            )
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(crate::frontier::untyped::IssuerRole {
                name: role["name"]
                    .as_str()
                    .ok_or_else(|| {
                        RuntimeError::Internal("forms.terms gave a malformed role".to_owned())
                    })?
                    .to_owned(),
                aliases: role["aliases"]
                    .as_array()
                    .ok_or_else(|| {
                        RuntimeError::Internal("forms.terms gave malformed role aliases".to_owned())
                    })?
                    .iter()
                    .map(|alias| {
                        alias.as_str().map(str::to_owned).ok_or_else(|| {
                            RuntimeError::Internal(
                                "forms.terms gave a malformed role alias".to_owned(),
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                classes,
            })
        })
        .collect()
}

pub(super) fn checked_subjects(form: &str, views: &[Value]) -> Result<Vec<Subject>, RuntimeError> {
    views
        .iter()
        .map(|view| {
            let optional_text = |key: &str| {
                view.get(key)
                    .is_none_or(|value| value.is_null() || value.is_string())
            };
            let required_text = |key: &str| {
                view.get(key)
                    .is_some_and(|value| value.is_null() || value.is_string())
            };
            let relations = view.get("relations").is_none_or(|value| {
                value.as_array().is_some_and(|entries| {
                    entries.iter().all(|entry| {
                        entry["relation"].as_str().is_some() && entry["to"].as_str().is_some()
                    })
                })
            });
            let repeats = view
                .get("repeats")
                .is_none_or(|value| value.as_u64().is_some_and(|n| n > 0));
            if !required_text("kind")
                || !required_text("role")
                || !optional_text("qualifier")
                || !relations
                || !repeats
            {
                return Err(RuntimeError::Internal(format!(
                    "forms.subjects of {form} gave a malformed subject"
                )));
            }
            Subject::from_view(view).ok_or_else(|| {
                RuntimeError::Internal(format!("forms.subjects of {form} gave a malformed subject"))
            })
        })
        .collect()
}

fn explicit_forms(params: &Params) -> Result<Vec<String>, RuntimeError> {
    let Some(value) = params.opt_value("forms") else {
        return Ok(Vec::new());
    };
    let forms = value
        .as_array()
        .ok_or_else(|| params.invalid("forms must be an array of form IDs"))?;
    if forms.len() > LIMIT {
        return Err(params.refused(Refusal::new(
            "untyped_frontier_too_large",
            format!("forms has {} entries; the limit is {LIMIT}", forms.len()),
        )));
    }
    forms
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .filter(|s| !s.trim().is_empty() && !s.contains('@'))
                .map(str::to_owned)
                .ok_or_else(|| {
                    params.invalid(format!(
                        "forms[{index}] must be a non-empty form ID without a revision"
                    ))
                })
        })
        .collect()
}

pub(super) struct UntypedFrontierContext<'a> {
    pub(super) params: &'a Params,
    pub(super) operation: &'a str,
    pub(super) namespace: &'a str,
    pub(super) as_of: Option<i64>,
    pub(super) basis: &'a str,
    pub(super) by_recorded: bool,
    pub(super) group_by: GroupBy,
    pub(super) registry: &'a VerbRegistry,
    pub(super) token: &'a NamespaceToken,
}

/// Structural JSON keys avoid collisions between user-controlled IDs and identities.
fn root_node(form: &str) -> String {
    format!("root:{}", json!(form))
}

fn item_node(item: &Value) -> Result<String, RuntimeError> {
    let kind = item["kind"]
        .as_str()
        .ok_or_else(|| RuntimeError::Internal("frontier item has no kind".to_owned()))?;
    let line = &item["line"];
    let form = line["form"]
        .as_str()
        .ok_or_else(|| RuntimeError::Internal("frontier item has no form".to_owned()))?;
    let revision = line["revision"]
        .as_str()
        .ok_or_else(|| RuntimeError::Internal("frontier item has no revision".to_owned()))?;
    let key = match (kind, line["group"].as_str()) {
        ("document_missing", Some(group)) => {
            json!(["document_group", form, revision, group, item["subject"]])
        }
        ("document_missing", None) => json!([
            "document",
            form,
            revision,
            line["id"],
            item["subject"],
            item["document_type"]
        ]),
        ("value_missing", Some(group)) => json!(["value_group", form, revision, group]),
        ("value_missing", None) => json!([
            "value",
            form,
            revision,
            line["items"],
            item["subject"],
            line["row"],
            item["field"],
            item["identity"]
        ]),
        _ => {
            return Err(RuntimeError::Internal(format!(
                "unexpected untyped frontier item {kind}"
            )))
        }
    };
    Ok(format!("item:{key}"))
}

fn graph_refusal(params: &Params, error: GraphError) -> RuntimeError {
    match error {
        GraphError::TooManyEdges { observed, limit } => params.refused(Refusal::new(
            "untyped_frontier_too_large",
            format!("{observed} provenance edges; the limit is {limit}"),
        )),
        GraphError::InvalidCost(cost) => {
            RuntimeError::Internal(format!("invalid provenance depth cost {cost}"))
        }
    }
}

#[derive(Clone, PartialEq)]
struct FormOrigin {
    source: String,
    cost: u8,
    via: Value,
}

fn link_origin(
    params: &Params,
    graph: &mut ProvenanceGraph,
    origin: &FormOrigin,
    item: &Value,
) -> Result<(), RuntimeError> {
    let target = item_node(item)?;
    let line = &item["line"];
    let lines: Vec<Value> = line["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|line| line["id"].clone())
        .collect();
    let provenance = json!({"via":origin.via, "item":{"kind":item["kind"], "form":line["form"], "revision":line["revision"], "line":line["id"], "lines":lines, "group":line["group"], "subject":item["subject"]}});
    graph
        .add_edge(&origin.source, &target, origin.cost, provenance)
        .map_err(|error| graph_refusal(params, error))
}

/// Missing one-of members remain alternatives but each member type is followed.
fn missing_members(item: &Value) -> Result<Vec<(String, Value)>, RuntimeError> {
    if item["kind"] != "document_missing" {
        return Ok(Vec::new());
    }
    let line = &item["line"];
    let member = |value: &Value, grouped: bool| -> Result<(String, Value), RuntimeError> {
        let document_type = if grouped {
            value["document_type"].as_str()
        } else {
            item["document_type"].as_str()
        }
        .ok_or_else(|| {
            RuntimeError::Internal("missing document item has no document type".to_owned())
        })?;
        let id = value["id"].as_str().ok_or_else(|| {
            RuntimeError::Internal("missing document item has no line id".to_owned())
        })?;
        Ok((
            document_type.to_owned(),
            json!({"form":line["form"],"revision":line["revision"],"line":id,"subject":item["subject"],"group":line["group"],"alternative":grouped,"document_type":document_type}),
        ))
    };
    if let Some(members) = line["members"].as_array() {
        members.iter().map(|value| member(value, true)).collect()
    } else {
        Ok(vec![member(line, false)?])
    }
}

/// The graph owns each edge once; item copies give only their own incoming IDs.
fn attach_provenance(view: &mut Value, graph: &ProvenanceGraph) -> Result<(), RuntimeError> {
    fn attach(
        item: &mut Value,
        graph: &crate::frontier::untyped_provenance::FinishedProvenance,
    ) -> Result<(), RuntimeError> {
        let id = item_node(item)?;
        let depth = graph
            .depth(&id)
            .ok_or_else(|| RuntimeError::Internal(format!("item {id} has no provenance root")))?;
        item["id"] = json!(id);
        item["depth"] = json!(depth);
        item["paths"] = json!(graph.incoming(&id));
        Ok(())
    }
    let finished = graph.finish();
    let mut seen = BTreeSet::new();
    let mut incoming_count = 0;
    let items = view["items"]
        .as_array_mut()
        .ok_or_else(|| RuntimeError::Internal("frontier has no items list".to_owned()))?;
    for item in items {
        let id = item_node(item)?;
        if !seen.insert(id.clone()) {
            return Err(RuntimeError::Internal(format!(
                "duplicate frontier item {id}"
            )));
        }
        attach(item, &finished)?;
        incoming_count += item["paths"].as_array().map_or(0, Vec::len);
    }
    if incoming_count != finished.graph().len() {
        return Err(RuntimeError::Internal(
            "frontier graph does not have one target item per edge".to_owned(),
        ));
    }
    for edge in finished.graph() {
        let source = edge["source"].as_str().ok_or_else(|| {
            RuntimeError::Internal("frontier graph edge has no source".to_owned())
        })?;
        let target = edge["target"].as_str().ok_or_else(|| {
            RuntimeError::Internal("frontier graph edge has no target".to_owned())
        })?;
        if !seen.contains(target) || (source.starts_with("item:") && !seen.contains(source)) {
            return Err(RuntimeError::Internal(
                "frontier graph references an absent item".to_owned(),
            ));
        }
    }
    let groups = view["groups"]
        .as_array_mut()
        .ok_or_else(|| RuntimeError::Internal("frontier has no groups list".to_owned()))?;
    for group in groups {
        let items = group["items"]
            .as_array_mut()
            .ok_or_else(|| RuntimeError::Internal("frontier group has no items list".to_owned()))?;
        for item in items {
            attach(item, &finished)?;
        }
    }
    view["graph"] = json!(finished.graph());
    Ok(())
}

impl OperationPack {
    pub(super) async fn frontier_untyped(
        &self,
        context: UntypedFrontierContext<'_>,
    ) -> Result<Value, RuntimeError> {
        let UntypedFrontierContext {
            params,
            operation,
            namespace,
            as_of,
            basis,
            by_recorded,
            group_by,
            registry,
            token,
        } = context;
        let named = explicit_forms(params)?;
        let mut reader = self.sql.reader().await?;
        let row = reader
            .query_row(query_stmt(
                Query::OperationGet,
                self.dialect(),
                vec![text(operation)],
            ))
            .await?
            .ok_or_else(|| RuntimeError::NotFound(format!("operation {operation}")))?;
        drop(reader);
        let records = self
            .applied_for_id(operation, as_of.unwrap_or_else(now_us), by_recorded)
            .await?;
        let named_by_type = forms_named(&records);
        let types: BTreeSet<String> = records
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Document { document_type, .. } => Some(document_type.clone()),
                _ => None,
            })
            .collect();
        let mut visited_types = types.clone();
        if visited_types.len() > LIMIT {
            return Err(params.refused(Refusal::new(
                "untyped_frontier_too_large",
                format!(
                    "{} document types visited; the limit is {LIMIT}",
                    visited_types.len()
                ),
            )));
        }
        let mut roots: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut type_nodes: HashMap<String, Value> = HashMap::new();
        let mut declared_forms: HashMap<String, Value> = HashMap::new();
        let mut known_forms: BTreeSet<String> = BTreeSet::new();
        for document_type in types {
            let reply = document_type_node(registry, token, Some(namespace), &document_type)
                .await?
                .ok_or_else(|| {
                    params.refused(Refusal::new(
                        "unknown_document_type",
                        format!("document type {document_type} is not loaded in {namespace}"),
                    ))
                })?;
            type_nodes.insert(document_type.clone(), reply.clone());
            let forms = reply["node"]["forms"].as_array().ok_or_else(|| {
                RuntimeError::Internal(format!("document type {document_type} gave no forms list"))
            })?;
            for form in forms {
                let form_id = form["form_id"].as_str().ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "document type {document_type} gave a form with no ID"
                    ))
                })?;
                let listed_revision = form["revision"].as_str().ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "document type {document_type} gave a form with no revision"
                    ))
                })?;
                if reads_form(&named_by_type, &document_type, form_id) {
                    if known_forms.insert(form_id.to_owned()) && known_forms.len() > LIMIT {
                        return Err(params.refused(Refusal::new(
                            "untyped_frontier_too_large",
                            format!(
                                "{} form revisions consulted; the limit is {LIMIT}",
                                known_forms.len()
                            ),
                        )));
                    }
                    let declared = match declared_forms.get(form_id) {
                        Some(declared) => declared.clone(),
                        None => {
                            let declared = forms_read(
                                registry,
                                token,
                                "forms.subjects",
                                json!({"form":form_id,"namespace":namespace}),
                            )
                            .await?;
                            declared_forms.insert(form_id.to_owned(), declared.clone());
                            declared
                        }
                    };
                    let (_, revision) =
                        subjects_revision(form_id, &declared).map_err(RuntimeError::Internal)?;
                    if revision != listed_revision {
                        continue;
                    }
                    roots
                        .entry(form_id.to_owned())
                        .or_default()
                        .insert(document_type.clone());
                }
            }
        }
        // Every named record contributes a form, including when another record of its
        // type names none. A later form read reports a missing form instead of dropping it.
        for record in &records {
            if let Payload::Document {
                document_type,
                form: Some(form),
                ..
            } = &record.payload
            {
                roots
                    .entry(form.clone())
                    .or_default()
                    .insert(document_type.clone());
            }
        }
        for form in &named {
            roots.entry(form.clone()).or_default();
        }
        known_forms.extend(roots.keys().cloned());
        if known_forms.len() > LIMIT {
            return Err(params.refused(Refusal::new(
                "untyped_frontier_too_large",
                format!(
                    "{} forms to assess; the limit is {LIMIT}",
                    known_forms.len()
                ),
            )));
        }
        let bindings: Vec<BoundSlot> = records
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Binding {
                    slot,
                    identity,
                    role: Some(role),
                    qualifier,
                } => Some(BoundSlot {
                    slot: slot.clone(),
                    kind: identity.kind.clone(),
                    role: role.clone(),
                    qualifier: qualifier.clone(),
                }),
                _ => None,
            })
            .collect();
        let mut requiring = Requiring::default();
        let mut revisions = Vec::new();
        let mut uncertainty = Vec::new();
        let terms = if roots.is_empty() {
            None
        } else {
            let reply = forms_read(
                registry,
                token,
                "forms.terms",
                json!({"namespace": namespace}),
            )
            .await?;
            let terms = checked_terms(&reply)?;
            requiring.issuer_roles = checked_issuer_roles(&reply)?;
            Some(terms)
        };
        let mut field_ids = HashMap::new();
        if !roots.is_empty() {
            let fields: BTreeSet<&str> = records
                .iter()
                .filter_map(|record| match &record.payload {
                    Payload::Fact { field, .. } => Some(field.as_str()),
                    _ => None,
                })
                .collect();
            for field in fields {
                if let Some((id, name)) = resolve_field(registry, token, namespace, field).await? {
                    field_ids.insert(field.to_owned(), (id, name));
                }
            }
        }
        let mut provenance = ProvenanceGraph::new();
        let mut queue: VecDeque<(String, BTreeSet<String>)> = roots.into_iter().collect();
        let mut origins: HashMap<String, Vec<FormOrigin>> = HashMap::new();
        for (form, _) in &queue {
            let source = root_node(form);
            provenance.add_root(&source);
            origins.insert(
                form.clone(),
                vec![FormOrigin {
                    source,
                    cost: 0,
                    via: json!({"kind":"root", "form":form}),
                }],
            );
        }
        let mut form_items: HashMap<String, Vec<Value>> = HashMap::new();
        let mut assessed = BTreeSet::new();
        let mut expanded_types: HashMap<String, Vec<(String, String)>> = HashMap::new();
        while let Some((form_id, document_types)) = queue.pop_front() {
            if !assessed.insert(form_id.clone()) {
                continue;
            }
            let declared = match declared_forms.get(&form_id) {
                Some(declared) => declared.clone(),
                None => {
                    let declared = forms_read(
                        registry,
                        token,
                        "forms.subjects",
                        json!({"form": form_id, "namespace": namespace}),
                    )
                    .await?;
                    declared_forms.insert(form_id.clone(), declared.clone());
                    declared
                }
            };
            let (id, revision) =
                subjects_revision(&form_id, &declared).map_err(RuntimeError::Internal)?;
            let views = declared["subjects"].as_array().ok_or_else(|| {
                RuntimeError::Internal(format!("forms.subjects of {form_id} gave no subjects list"))
            })?;
            let subjects = checked_subjects(&form_id, views)?;
            let resolution = resolve_bindings(
                &bindings,
                terms.as_ref().expect("terms read for roots"),
                &subjects,
            );
            let node = forms_read(
                registry,
                token,
                "forms.neighbourhood",
                json!({"node": id, "namespace": namespace}),
            )
            .await?;
            let mut items = HashMap::new();
            let mut printed = HashMap::new();
            if !node["outline"].is_array() {
                return Err(RuntimeError::Internal(format!(
                    "forms.neighbourhood of {form_id} gave no outline"
                )));
            }
            outline_items(&node["outline"], &mut items, &mut printed);
            let mut check = FormCheck {
                form: form_id.clone(),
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
            let reply = forms_read(registry, token, "forms.check", json!({"forms": [id], "answers": crate::frontier::untyped::form_answers_untyped(&records, &check, id, &field_ids), "namespace": namespace})).await?;
            read_check_reply(&mut check, &reply).map_err(RuntimeError::Internal)?;
            for key in [
                "rules_unchecked",
                "constraints_unchecked",
                "unresolved_answers",
                "unplaced_answers",
            ] {
                let entries = reply[key].as_array().ok_or_else(|| {
                    RuntimeError::Internal(format!("forms.check of {form_id} gave no {key} list"))
                })?;
                if !entries.is_empty() {
                    check
                        .uncertainty
                        .push(json!({"kind": key, "count": entries.len()}));
                }
            }
            if !check.uncertainty.is_empty() {
                uncertainty.push(
                    json!({"form": form_id, "revision": revision, "reasons": check.uncertainty}),
                );
            }
            let mut lines = Vec::new();
            for value in &check.requiring {
                let required = |key: &str| {
                    value[key].as_str().map(str::to_owned).ok_or_else(|| {
                        RuntimeError::Internal(format!(
                            "forms.check of {form_id} requiring line has no {key}"
                        ))
                    })
                };
                let document_type = required("document_type")?;
                if !requiring.issuer_classes.contains_key(&document_type) {
                    visited_types.insert(document_type.clone());
                    if visited_types.len() > LIMIT {
                        return Err(params.refused(Refusal::new(
                            "untyped_frontier_too_large",
                            format!(
                                "{} document types visited; the limit is {LIMIT}",
                                visited_types.len()
                            ),
                        )));
                    }
                    let node = document_type_node(registry, token, Some(namespace), &document_type)
                        .await?
                        .ok_or_else(|| {
                            params.refused(Refusal::new(
                                "unknown_document_type",
                                format!(
                                    "document type {document_type} is not loaded in {namespace}"
                                ),
                            ))
                        })?;
                    let issuer_class = match node["node"].get("issuer_class") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(value)) if !value.trim().is_empty() => {
                            Some(value.clone())
                        }
                        _ => {
                            return Err(RuntimeError::Internal(format!(
                                "document type {document_type} has a malformed issuer class"
                            )))
                        }
                    };
                    requiring
                        .issuer_classes
                        .insert(document_type.clone(), issuer_class);
                    type_nodes.insert(document_type.clone(), node);
                }
                lines.push(RequiringLine {
                    form: required("form")?,
                    revision: required("revision")?,
                    line: required("line")?,
                    item: required("item")?,
                    document_type,
                    necessity: value["necessity"].as_str().map(str::to_owned),
                    group: value["group"].as_str().map(str::to_owned),
                });
            }
            // Evaluate this form alone to discover only eligible missing document types.
            // The final assessment is recomputed once from all cached checks, preserving
            // counters and grouping without duplicating a shared form.
            let mut local = Requiring::default();
            local.lines.insert(form_id.clone(), lines.clone());
            local.issuer_classes = requiring.issuer_classes.clone();
            local.issuer_roles = requiring.issuer_roles.clone();
            local.checks.push(check.clone());
            let local_view =
                crate::frontier::untyped::evaluate_untyped(&local, &records, GroupBy::Supplier)
                    .map_err(RuntimeError::Internal)?;
            let local_items = local_view["items"]
                .as_array()
                .ok_or_else(|| RuntimeError::Internal("frontier has no items list".to_owned()))?
                .clone();
            for item in &local_items {
                for origin in origins.get(&form_id).into_iter().flatten() {
                    link_origin(params, &mut provenance, origin, item)?;
                }
            }
            // Cache before expanding: a cycle can immediately add another incoming
            // edge to this same form's already-assessed items.
            form_items.insert(form_id.clone(), local_items.clone());
            for item in &local_items {
                let parent = item_node(item)?;
                for (document_type, requirement) in missing_members(item)? {
                    let children = if let Some(children) = expanded_types.get(&document_type) {
                        children.clone()
                    } else {
                        let node = type_nodes.get(&document_type).ok_or_else(|| {
                            RuntimeError::Internal(format!(
                                "missing document type node {document_type}"
                            ))
                        })?;
                        let forms = node["node"]["forms"].as_array().ok_or_else(|| {
                            RuntimeError::Internal(format!(
                                "document type {document_type} gave no forms list"
                            ))
                        })?;
                        let mut children = BTreeMap::new();
                        for form in forms {
                            let child = form["form_id"]
                                .as_str()
                                .ok_or_else(|| {
                                    RuntimeError::Internal(format!(
                                        "document type {document_type} gave a form with no ID"
                                    ))
                                })?
                                .to_owned();
                            let listed_revision = form["revision"].as_str().ok_or_else(|| {
                                RuntimeError::Internal(format!(
                                    "document type {document_type} gave a form with no revision"
                                ))
                            })?;
                            if !reads_form(&named_by_type, &document_type, &child) {
                                continue;
                            }
                            if known_forms.insert(child.clone()) && known_forms.len() > LIMIT {
                                return Err(params.refused(Refusal::new(
                                    "untyped_frontier_too_large",
                                    format!(
                                        "{} form revisions assessed; the limit is {LIMIT}",
                                        known_forms.len()
                                    ),
                                )));
                            }
                            let declared = match declared_forms.get(&child) {
                                Some(declared) => declared.clone(),
                                None => {
                                    let declared = forms_read(
                                        registry,
                                        token,
                                        "forms.subjects",
                                        json!({"form":child,"namespace":namespace}),
                                    )
                                    .await?;
                                    declared_forms.insert(child.clone(), declared.clone());
                                    declared
                                }
                            };
                            let (_, revision) = subjects_revision(&child, &declared)
                                .map_err(RuntimeError::Internal)?;
                            // The type read includes historical revisions. Only the
                            // current revision's type membership permits recursion.
                            if revision == listed_revision {
                                children.insert(child, revision.to_owned());
                            }
                        }
                        let children: Vec<_> = children.into_iter().collect();
                        expanded_types.insert(document_type.clone(), children.clone());
                        children
                    };
                    for (child, child_revision) in children {
                        let origin = FormOrigin {
                            source: parent.clone(),
                            cost: 1,
                            via: json!({"kind":"requires", "requirement":requirement, "form":child, "revision":child_revision}),
                        };
                        let held = origins.entry(child.clone()).or_default();
                        if held.contains(&origin) {
                            continue;
                        }
                        held.push(origin.clone());
                        if let Some(items) = form_items.get(&child) {
                            for item in items {
                                link_origin(params, &mut provenance, &origin, item)?;
                            }
                        } else if !assessed.contains(&child) {
                            queue.push_back((child, BTreeSet::from([document_type.clone()])));
                        }
                    }
                }
            }
            requiring.lines.insert(form_id.clone(), lines);
            revisions.push(json!({"form": form_id, "revision": revision}));
            requiring.checks.push(check);
        }
        let mut view = crate::frontier::untyped::evaluate_untyped(&requiring, &records, group_by)
            .map_err(RuntimeError::Internal)?;
        attach_provenance(&mut view, &provenance)?;
        for (form, declared) in &declared_forms {
            let (_, revision) =
                subjects_revision(form, declared).map_err(RuntimeError::Internal)?;
            revisions.push(json!({"form": form, "revision": revision}));
        }
        let (source_order, place_revisions) = self
            .untyped_places(
                &super::untyped_places::UntypedPlacesContext {
                    params,
                    namespace,
                    records: &records,
                    explicit_forms: &named,
                    known_forms: &known_forms,
                    registry,
                    token,
                },
                &mut view,
            )
            .await?;
        let mut all_revisions: BTreeSet<(String, Option<String>)> = BTreeSet::new();
        for value in revisions.iter().chain(&place_revisions) {
            let form = value["form"].as_str().ok_or_else(|| {
                RuntimeError::Internal("a consulted form revision has no form ID".to_owned())
            })?;
            let revision = match &value["revision"] {
                Value::Null => None,
                Value::String(revision) => Some(revision.clone()),
                _ => {
                    return Err(RuntimeError::Internal(format!(
                        "a consulted form revision for {form} is malformed"
                    )))
                }
            };
            all_revisions.insert((form.to_owned(), revision));
        }
        if all_revisions.len() > LIMIT {
            return Err(params.refused(Refusal::new(
                "untyped_frontier_too_large",
                format!(
                    "{} form revisions consulted; the limit is {LIMIT}",
                    all_revisions.len()
                ),
            )));
        }
        let revisions: Vec<Value> = all_revisions
            .into_iter()
            .map(|(form, revision)| json!({"form": form, "revision": revision}))
            .collect();
        if let Value::Object(map) = &mut view {
            map.insert("assessment".into(), json!({"forms": if uncertainty.is_empty() { "assessed" } else { "incomplete" }, "type": "not_assessed"}));
            map.insert("forms_uncertainty".into(), json!(uncertainty));
            map.insert("operation_id".into(), json!(operation));
            map.insert("namespace".into(), json!(namespace));
            map.insert("type".into(), Value::Null);
            map.insert(
                "parent".into(),
                json!(col_opt_text(&row, "parent_operation_id")?),
            );
            map.insert("opened_by".into(), json!(col_text(&row, "opened_by")?));
            map.insert(
                "opened_at".into(),
                format_time(col_i64(&row, "opened_at_us")?),
            );
            map.insert(
                "recorded_at".into(),
                col_opt_i64(&row, "recorded_at_us")?
                    .map(format_time)
                    .unwrap_or(Value::Null),
            );
            map.insert(
                "as_of".into(),
                as_of.map(format_time).unwrap_or(Value::Null),
            );
            map.insert("basis".into(), json!(basis));
            map.insert("records_applied".into(), json!(records.len()));
            map.insert("source_order".into(), source_order);
            map.insert("form_revisions".into(), json!(revisions));
        }
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn exact_field_names_survive_form_collisions_and_many_label_hits() {
        use khive_pack_forms as _;
        use khive_pack_kg as _;
        use khive_runtime::{
            KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistryBuilder,
        };
        use khive_types::{Namespace, Pack};
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("reader".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("reader".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        let mut fields = vec![
            json!({"name":"needle", "definition":"Chosen field", "value_type":"text", "aliases":["target field"]}),
        ];
        let mut items = vec![
            json!({"label":"Primary", "page":1, "order":1, "item_kind":"text", "relation":"states", "field":"needle"}),
        ];
        for n in 0..101 {
            let field = format!("decoy-{n}");
            fields.push(json!({"name":field, "definition":format!("Unrelated field {n}"), "value_type":"text"}));
            items.push(json!({"label":"needle", "page":1, "order":n+2, "item_kind":"text", "relation":"states", "field":field}));
        }
        items.push(json!({"label":"label only", "page":1, "order":200, "item_kind":"text", "relation":"states", "field":"decoy-0"}));
        registry
            .dispatch_with_identity(
                "forms.load",
                json!({"document":{
                    "form_id":"needle", "revision":"1", "title":"Same name form",
                    "source":{"url":"https://forms.example/needle.pdf", "sha256":"a".repeat(64)},
                    "document_type":{"id":"needle-form", "name":"Needle form", "system":true},
                    "fields":fields, "items":items
                }}),
                Some(RequestIdentity {
                    namespace: "local".into(),
                    actor_id: Some("reader".into()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap();
        let token = runtime
            .authorize(Namespace::parse("local").unwrap())
            .unwrap();
        let canonical = resolve_field(&registry, &token, "local", "needle")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(canonical.1, "needle");
        assert_eq!(
            resolve_field(&registry, &token, "local", "TARGET---FIELD")
                .await
                .unwrap(),
            Some(canonical.clone())
        );
        assert!(resolve_field(&registry, &token, "local", "label only")
            .await
            .unwrap()
            .is_none());
        let alternate = canonical.0.to_uppercase().replace('-', "");
        assert_eq!(
            resolve_field(&registry, &token, "local", &alternate)
                .await
                .unwrap(),
            Some(canonical)
        );
        assert!(resolve_field(
            &registry,
            &token,
            "local",
            "11111111-1111-4111-8111-111111111111"
        )
        .await
        .unwrap()
        .is_none());
        let identity = RequestIdentity {
            namespace: "local".into(),
            actor_id: Some("reader".into()),
            ..Default::default()
        };
        registry.dispatch_with_identity("forms.load", json!({"document":{
            "form_id":"punctuation", "revision":"1", "title":"Punctuation field",
            "source":{"url":"https://forms.example/punctuation.pdf", "sha256":"b".repeat(64)},
            "document_type":{"id":"punctuation-form", "name":"Punctuation form", "system":true},
            "fields":[{"name":"---", "definition":"A punctuation field", "value_type":"text"}],
            "items":[{"label":"Symbol", "page":1, "order":1, "item_kind":"text", "relation":"states", "field":"---"}]
        }}), Some(identity.clone())).await.unwrap();
        let punctuation = resolve_field(&registry, &token, "local", "...")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(punctuation.1, "---");
        registry.dispatch_with_identity("forms.load", json!({"document":{
            "form_id":"...", "revision":"1", "title":"Shadowing form",
            "source":{"url":"https://forms.example/shadow.pdf", "sha256":"c".repeat(64)},
            "document_type":{"id":"shadow-form", "name":"Shadow form", "system":true}, "items":[]
        }}), Some(identity)).await.unwrap();
        let refused = resolve_field(&registry, &token, "local", "...")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("untyped_frontier_field_unresolved") && refused.contains("shadowed"),
            "{refused}"
        );
    }

    #[test]
    fn truncated_field_candidates_refuse_only_when_the_choice_is_unproved() {
        assert!(ensure_candidate_completeness("field", 101, 100, Some(3), 1).is_ok());
        assert!(ensure_candidate_completeness("field", 101, 100, Some(1), 1).is_ok());
        let error = ensure_candidate_completeness("field", 101, 100, Some(0), 1)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("untyped_frontier_field_unresolved")
                && error.contains("truncated")
                && error.contains("101"),
            "{error}"
        );
    }

    #[test]
    fn malformed_subject_relations_are_not_silently_dropped() {
        assert!(checked_subjects("F", &[json!({"id":"applicant", "kind":"person", "role":"applicant", "relations":[{"relation":"owns", "to":"asset"}]})]).is_ok());
        for bad in [
            json!({"id":"applicant", "role":"applicant"}),
            json!({"id":"applicant", "kind":"person"}),
            json!({"id":"applicant", "kind":"person", "role":"applicant", "relations":[{"relation":"owns"}]}),
            json!({"id":"applicant", "kind":"person", "role":"applicant", "relations":"owns"}),
            json!({"id":"applicant", "kind":"person", "role":"applicant", "repeats":0}),
        ] {
            assert!(checked_subjects("F", &[bad]).is_err());
        }
    }

    #[test]
    fn malformed_terms_are_refused_instead_of_guessed() {
        let empty =
            json!({"terms":{"kinds":[],"roles":[],"relations":[],"counting_qualifiers":[]}});
        assert!(checked_terms(&empty).is_ok());
        for bad in [
            json!({"terms":{"kinds":[],"roles":[],"relations":[]}}),
            json!({"terms":{"kinds":[],"roles":[{"name":"applicant"}],"relations":[],"counting_qualifiers":[]}}),
            json!({"terms":{"kinds":[],"roles":[{"name":"applicant","aliases":[7],"carries":false,"definition":null}],"relations":[],"counting_qualifiers":[]}}),
        ] {
            assert!(checked_terms(&bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn malformed_issuer_classes_are_not_treated_as_unmapped() {
        let role = |classes: Value| json!({"terms":{"roles":[{"name":"agency", "aliases":[], "issuer_classes":classes}]}});
        assert!(checked_issuer_roles(&role(json!(["Registry"]))).is_ok());
        for classes in [json!(null), json!("Registry"), json!([42]), json!([""])] {
            assert!(checked_issuer_roles(&role(classes)).is_err());
        }
        assert!(checked_issuer_roles(
            &json!({"terms":{"roles":[{"name":"agency", "aliases":[]}]}})
        )
        .is_err());
    }
}
