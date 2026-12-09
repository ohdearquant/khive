//! Forms-derived frontier reads for an operation opened without a type.

use super::*;
use crate::resolve::{resolve_bindings, BoundSlot};

pub(super) const LIMIT: usize = 1_000;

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

pub(super) fn checked_subjects(form: &str, views: &[Value]) -> Result<Vec<Subject>, RuntimeError> {
    views
        .iter()
        .map(|view| {
            let optional_text = |key: &str| {
                view.get(key)
                    .is_none_or(|value| value.is_null() || value.is_string())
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
            if !optional_text("kind")
                || !optional_text("role")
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

impl OperationPack {
    pub(super) async fn frontier_untyped(
        &self,
        params: &Params,
        operation: &str,
        namespace: &str,
        as_of: Option<i64>,
        basis: &str,
        by_recorded: bool,
        group_by: GroupBy,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let named = explicit_forms(params)?;
        let mut reader = self.runtime.sql().reader().await?;
        let row = reader
            .query_row(stmt(
                include_str!("../sql/operation-get.sql"),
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
        for document_type in types {
            let reply = document_type_node(registry, token, Some(namespace), &document_type)
                .await?
                .ok_or_else(|| {
                    params.refused(Refusal::new(
                        "unknown_document_type",
                        format!("document type {document_type} is not loaded in {namespace}"),
                    ))
                })?;
            let forms = reply["node"]["forms"].as_array().ok_or_else(|| {
                RuntimeError::Internal(format!("document type {document_type} gave no forms list"))
            })?;
            for form in forms {
                let form_id = form["form_id"].as_str().ok_or_else(|| {
                    RuntimeError::Internal(format!(
                        "document type {document_type} gave a form with no ID"
                    ))
                })?;
                if reads_form(&named_by_type, &document_type, form_id) {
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
        if roots.len() > LIMIT {
            return Err(params.refused(Refusal::new(
                "untyped_frontier_too_large",
                format!("{} forms to assess; the limit is {LIMIT}", roots.len()),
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
            Some(checked_terms(
                &forms_read(
                    registry,
                    token,
                    "forms.terms",
                    json!({"namespace": namespace}),
                )
                .await?,
            )?)
        };
        // A fact may use a field alias or another spelling. Resolve each applying
        // field once so later facts for the same field and identity supersede earlier
        // ones before forms.check receives its answers. Unknown names remain names:
        // forms.check will report them as unresolved answers.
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
                let reply = forms_reads::field_lines(registry, token, namespace, field).await?;
                if !reply.is_null() {
                    let id = reply["node"]["id"]
                        .as_str()
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| {
                            RuntimeError::Internal(format!(
                                "forms.neighbourhood of field {field:?} gave no node ID"
                            ))
                        })?;
                    let name = reply["node"]["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .ok_or_else(|| {
                            RuntimeError::Internal(format!(
                                "forms.neighbourhood of field {field:?} gave no node name"
                            ))
                        })?;
                    field_ids.insert(field.to_owned(), (id.to_owned(), name.to_owned()));
                }
            }
        }
        for (form_id, document_types) in roots {
            let declared = forms_read(
                registry,
                token,
                "forms.subjects",
                json!({"form": form_id, "namespace": namespace}),
            )
            .await?;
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
                    requiring.issuer_classes.insert(
                        document_type.clone(),
                        node["node"]["issuer_class"].as_str().map(str::to_owned),
                    );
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
            requiring.lines.insert(form_id.clone(), lines);
            revisions.push(json!({"form": form_id, "revision": revision}));
            requiring.checks.push(check);
        }
        let mut view = crate::frontier::untyped::evaluate_untyped(&requiring, &records, group_by)
            .map_err(RuntimeError::Internal)?;
        let known_forms: BTreeSet<String> = revisions
            .iter()
            .filter_map(|value| value["form"].as_str().map(str::to_owned))
            .collect();
        let (source_order, place_revisions) = self
            .untyped_places(
                params,
                namespace,
                &records,
                &named,
                &known_forms,
                &mut view,
                registry,
                token,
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

    #[test]
    fn malformed_subject_relations_are_not_silently_dropped() {
        assert!(checked_subjects("F", &[json!({"id":"applicant", "kind":"person", "role":"applicant", "relations":[{"relation":"owns", "to":"asset"}]})]).is_ok());
        for bad in [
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
}
