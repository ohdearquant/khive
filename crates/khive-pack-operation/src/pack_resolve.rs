//! The slot decisions and form places read beside a type, and operation.resolve and
//! operation.decide (ADR-222 Amendment 1, A1.3).

use serde_json::json;

use super::forms_reads::{field_lines, stated_by, subject_ids};
use super::{
    boxed, check_type_namespace_readable, checked_definition, col_bytes, col_i64, col_opt_text,
    col_text, corrupt, digest, fold, format_time, forms_read, now_us, query_stmt, reads_form,
    resolve, text, type_not_found, unit_value, visible_namespaces_json, AtomicUnitOp, BTreeMap,
    BTreeSet, Decision, Entry, Found, HashMap, Loaded, NamespaceToken, OperationPack,
    OperationType, Params, Payload, Places, Query, Refusal, RuntimeError, SourceOrder, SqlValue,
    StorageResult, Subject, Target, Terms, Value, VerbRegistry,
};
use crate::resolve::{resolve_bindings, BoundSlot};

/// A form's `forms.subjects` reply (the current revision unless one is named), the
/// namespace's terms, and the subjects the reply declares, as operation.resolve reads them.
async fn form_subjects(
    registry: &VerbRegistry,
    token: &NamespaceToken,
    form: &str,
    revision: Option<&str>,
) -> Result<(Value, Terms, Vec<Subject>), RuntimeError> {
    let mut args = json!({ "form": form });
    if let Some(revision) = revision {
        args["revision"] = json!(revision);
    }
    let declared = forms_read(registry, token, "forms.subjects", args).await?;
    let terms = Terms::from_reply(&forms_read(registry, token, "forms.terms", json!({})).await?);
    let subjects = declared["subjects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Subject::from_view)
        .collect();
    Ok((declared, terms, subjects))
}

impl OperationPack {
    /// The slot decisions kept beside a type for one form, oldest first.
    pub(super) async fn decisions_for(
        &self,
        namespace: &str,
        type_id: &str,
        form_id: &str,
    ) -> Result<Vec<Decision>, RuntimeError> {
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::DecisionsFor,
                self.dialect(),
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
    pub(super) async fn read_places(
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
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::SourceOrderNewest,
                self.dialect(),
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

        // Consult the current revision of every candidate form, even when that revision
        // dropped the sought line. Choosing the newest *stating* line would resurrect it.
        // Reuse forms.subjects' stored-creation-time selector and its exact subject reply.
        let forms: BTreeSet<String> = stated
            .values()
            .flatten()
            .filter_map(|row| row["form"].as_str().map(str::to_owned))
            .collect();
        let mut current = BTreeMap::new();
        for form in forms {
            let declared = forms_read(
                registry,
                token,
                "forms.subjects",
                json!({ "form": form, "namespace": forms_namespace }),
            )
            .await?;
            if declared["form"]["form_id"].as_str() != Some(form.as_str())
                || !declared["form"]
                    .get("revision")
                    .is_some_and(|revision| revision.is_string() || revision.is_null())
                || !declared["subjects"].is_array()
            {
                return Err(RuntimeError::Internal(format!(
                    "forms.subjects returned a malformed current revision for {form} in {forms_namespace}"
                )));
            }
            current.insert(form, declared);
        }
        for lines in stated.values_mut() {
            lines.retain(|row| {
                row["form"]
                    .as_str()
                    .and_then(|form| current.get(form))
                    .is_some_and(|declared| row.get("revision") == declared["form"].get("revision"))
            });
        }

        // Which slot each subject of each current form revision fills. Keep every lookup
        // in form_revisions, including a current revision that contributes no place.
        let terms = if current.is_empty() {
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
        let mut slot_of: HashMap<String, HashMap<String, Option<String>>> = HashMap::new();
        for (form, declared) in &current {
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
            slot_of.insert(form.clone(), slots);
        }

        // A line answers a requirement about the operation whoever it is about, and a
        // requirement about a slot when its subject fills that slot.
        let fills = |row: &Value, slot: &Option<String>| -> bool {
            let Some(slot) = slot else {
                return true;
            };
            let (Some(form), Some(subject)) = (row["form"].as_str(), row["subject"].as_str())
            else {
                return false;
            };
            slot_of
                .get(form)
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
        let read = current
            .into_iter()
            .map(|(form, declared)| json!({"form": form, "revision": declared["form"]["revision"]}))
            .collect();
        Ok((places, order_view, read))
    }

    pub(super) async fn resolve(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        if let Some(operation) = params.opt_str("operation")? {
            for other in ["type", "version", "type_namespace"] {
                if params.opt_value(other).is_some() {
                    return Err(params.invalid(format!(
                        "operation and {other} are not given together: operation names an operation opened with no type"
                    )));
                }
            }
            return self
                .resolve_untyped(params, &operation, registry, token)
                .await;
        }
        let type_id = params.opt_str("type")?.ok_or_else(|| {
            params.invalid("type is required, or operation for an operation opened with no type")
        })?;
        let version = params.opt_i64("version")?;
        if version.is_some_and(|v| v < 1) {
            return Err(params.invalid("version must be 1 or more"));
        }
        let type_namespace = params.opt_str("type_namespace")?;
        check_type_namespace_readable(&params, token, type_namespace.as_deref())?;
        let form = params.str("form")?;
        let revision = params.opt_str("revision")?;
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::DefinitionFind,
                self.dialect(),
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

        let (declared, terms, subjects) =
            form_subjects(registry, token, &form, revision.as_deref()).await?;
        let form_id = declared["form"]["form_id"]
            .as_str()
            .ok_or_else(|| RuntimeError::Internal("forms.subjects named no form_id".to_owned()))?
            .to_owned();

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

    /// operation.resolve on an operation opened with no type: the rungs against the bindings
    /// it holds now, in place of a type's slots (ADR-222 A15.3).
    async fn resolve_untyped(
        &self,
        params: Params,
        operation: &str,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let form = params.str("form")?;
        let revision = params.opt_str("revision")?;
        let (operation_id, namespace) = match self.load_target(operation, token).await? {
            Target::Untyped {
                operation_id,
                namespace,
            } => (operation_id, namespace),
            Target::Typed(loaded) => {
                return Err(params.refused(Refusal::new(
                    "operation_typed",
                    format!(
                        "operation {operation} is typed by {} v{}, published in {}; resolve by that type, giving type, version and type_namespace",
                        loaded.definition.id, loaded.definition.version, loaded.type_namespace
                    ),
                )));
            }
        };
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::BindingsForAppend,
                self.dialect(),
                vec![text(&operation_id)],
            ))
            .await?;
        drop(reader);
        let mut bindings = Vec::new();
        for row in rows {
            let payload: Payload = serde_json::from_slice(&col_bytes(&row, "payload_bytes")?)
                .map_err(|e| {
                    RuntimeError::Internal(format!("operation {operation_id}: record payload: {e}"))
                })?;
            if let Payload::Binding {
                slot,
                identity,
                role: Some(role),
                qualifier,
            } = payload
            {
                bindings.push(BoundSlot {
                    slot,
                    kind: identity.kind,
                    role,
                    qualifier,
                });
            }
        }
        let (declared, terms, subjects) =
            form_subjects(registry, token, &form, revision.as_deref()).await?;
        let resolution = resolve_bindings(&bindings, &terms, &subjects);
        Ok(json!({
            "operation": {"id": operation_id, "namespace": namespace},
            "form": declared["form"],
            "subjects": resolution.subjects,
            "lapsed": resolution.lapsed,
            "decisions_read": 0,
            "bindings_read": bindings.len(),
        }))
    }

    pub(super) async fn decide(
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
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::DefinitionFind,
                self.dialect(),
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
        let dialect = self.dialect();
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let earlier = writer
                    .query_all(query_stmt(
                        Query::DecisionsFor,
                        dialect,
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
                    .execute(query_stmt(
                        Query::DecisionInsert,
                        dialect,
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
        let out = self.sql.atomic_unit(op).await?;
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
