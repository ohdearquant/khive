//! Published definition and contract part projection for Rust callers.

use serde_json::json;

use super::{
    check_type_namespace_readable, checked_definition, col_text, query_stmt, text, type_not_found,
    visible_namespaces_json, BTreeMap, BTreeSet, NamespaceToken, OperationPack, OperationType,
    Params, Query, Refusal, RuntimeError, SqlRow, SqlValue, StepType, StorageResult, Value,
};

impl OperationPack {
    /// Project one caller-visible published type without reading instances or live Forms data.
    ///
    /// The internal JSON retains every compiled operation member and expands each step reference
    /// with its complete pinned `definition`. Steps follow explicit and derived predecessors,
    /// with declaration order breaking ties. The top-level `digest` is the kept
    /// operation-definition digest. Each part carries its own digest and declared approvers.
    pub async fn project_contract(
        &self,
        type_id: &str,
        version: i64,
        type_namespace: Option<&str>,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let params = Params::new(
            "operation.project_contract",
            json!({"type":type_id,"type_namespace":type_namespace}),
        )?;
        let type_id = params.str("type")?;
        let type_namespace = params.opt_str("type_namespace")?;
        self.contract_view(&params, &type_id, version, type_namespace.as_deref(), token)
            .await
    }

    /// The projection `project_contract` and `operation.contract` give, its refusals named by the
    /// calling verb.
    pub(super) async fn contract_view(
        &self,
        params: &Params,
        type_id: &str,
        version: i64,
        type_namespace: Option<&str>,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let Published {
            namespace,
            digest: held_digest,
            definition,
            step_types,
            order,
        } = self
            .published_type(params, type_id, version, type_namespace, token)
            .await?;
        let mut expanded = Vec::with_capacity(order.len());
        for index in order {
            let step = &definition.steps[index];
            let body = step_types
                .get(&step.name)
                .ok_or_else(|| projection_error(format!("step {} has no step type", step.name)))?;
            let mut value =
                serde_json::to_value(step).map_err(|error| projection_error(error.to_string()))?;
            let body =
                serde_json::to_value(body).map_err(|error| projection_error(error.to_string()))?;
            value
                .as_object_mut()
                .ok_or_else(|| projection_error("invalid step reference"))?
                .insert("definition".into(), body);
            expanded.push(value);
        }
        let outcomes: Vec<_> = definition
            .steps
            .iter()
            .filter(|step| step.outcome)
            .collect();
        if outcomes.len() != 1 {
            return Err(projection_error(
                "published type must have exactly one outcome",
            ));
        }
        let mut value = serde_json::to_value(&definition)
            .map_err(|error| projection_error(error.to_string()))?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| projection_error("invalid operation definition"))?;
        object.insert("steps".into(), Value::Array(expanded));
        object.insert("namespace".into(), json!(namespace));
        object.insert("digest".into(), json!(held_digest));
        object.insert("outcome".into(), json!(outcomes[0].name));
        let parts = crate::definition::contract_parts::project(&definition, &step_types)
            .map_err(projection_error)?;
        object.insert("parts".into(), Value::Array(parts));
        Ok(value)
    }

    /// One caller-visible published version with the step type each of its steps pins, its
    /// refusals named by the calling verb. `contract` projects it and `conform` reads an
    /// operation against it (ADR-222 A15.8).
    pub(super) async fn published_type(
        &self,
        params: &Params,
        type_id: &str,
        version: i64,
        type_namespace: Option<&str>,
        token: &NamespaceToken,
    ) -> Result<Published, RuntimeError> {
        if version < 1 {
            return Err(params.invalid("version must be 1 or more"));
        }
        check_type_namespace_readable(params, token, type_namespace)?;
        let row = self
            .find_published_type(params, token, type_id, Some(version), type_namespace)
            .await?;
        let namespace = col_text(&row, "namespace")?;
        let digest = col_text(&row, "digest")?;
        let bytes = checked_definition(&row, "operation_type", &digest)?;
        let definition: OperationType = serde_json::from_slice(&bytes)
            .map_err(|error| projection_error(format!("operation type {type_id}: {error}")))?;
        if definition.kind != "operation_type"
            || definition.id != type_id
            || definition.version != version
        {
            return Err(projection_error(
                "operation definition identity does not match its row",
            ));
        }
        let order = ordered_steps(&definition)?;
        let dialect = self.dialect();
        let mut reader = self.sql.reader().await?;
        let mut step_types = BTreeMap::new();
        for index in &order {
            let step = &definition.steps[*index];
            let pin = &step.step_type;
            let row = reader
                .query_row(query_stmt(
                    Query::DefinitionGet,
                    dialect,
                    vec![
                        text(&namespace),
                        text(&pin.id),
                        SqlValue::Integer(pin.version),
                    ],
                ))
                .await?
                .ok_or_else(|| {
                    projection_error(format!(
                        "pinned step type {} v{} is missing",
                        pin.id, pin.version
                    ))
                })?;
            let bytes = checked_definition(&row, "step_type", &pin.digest)?;
            let body: StepType = serde_json::from_slice(&bytes)
                .map_err(|error| projection_error(format!("step type {}: {error}", pin.id)))?;
            if body.kind != "step_type" || body.id != pin.id || body.version != pin.version {
                return Err(projection_error(format!(
                    "step {} identity does not match its pin",
                    step.name
                )));
            }
            if definition.slot(&body.by).is_none() {
                return Err(projection_error(format!(
                    "step {} names unknown slot {}",
                    step.name, body.by
                )));
            }
            step_types.insert(step.name.clone(), body);
        }
        drop(reader);
        Ok(Published {
            namespace,
            digest,
            definition,
            step_types,
            order,
        })
    }

    // The open-only write-namespace refusal remains in pin_type, before decoding the row.
    pub(super) async fn find_published_type(
        &self,
        params: &Params,
        token: &NamespaceToken,
        type_id: &str,
        version: Option<i64>,
        type_namespace: Option<&str>,
    ) -> Result<SqlRow, RuntimeError> {
        let mut reader = self.sql.reader().await?;
        let rows = reader
            .query_all(query_stmt(
                Query::DefinitionFind,
                self.dialect(),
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
        Ok(row.clone())
    }
}

/// A published version as `published_type` reads it: the namespace that publishes it, its kept
/// digest, its definition, the step type of each step by step name, and its steps' order.
pub(super) struct Published {
    pub(super) namespace: String,
    pub(super) digest: String,
    pub(super) definition: OperationType,
    pub(super) step_types: BTreeMap<String, StepType>,
    order: Vec<usize>,
}

fn projection_error(message: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Internal(format!("operation projection: {message}"))
}

fn ordered_steps(definition: &OperationType) -> Result<Vec<usize>, RuntimeError> {
    if definition.steps.is_empty() || definition.steps.len() > crate::definition::MAX_STEPS {
        return Err(projection_error(
            "published step count is outside compiler bounds",
        ));
    }
    let mut positions = BTreeMap::new();
    for (index, step) in definition.steps.iter().enumerate() {
        if positions.insert(step.name.as_str(), index).is_some() {
            return Err(projection_error(format!("duplicate step {}", step.name)));
        }
    }
    let mut predecessors = Vec::with_capacity(definition.steps.len());
    for step in &definition.steps {
        let mut indices = BTreeSet::new();
        for name in step.after.iter().chain(&step.derived_after) {
            let index = positions.get(name.as_str()).ok_or_else(|| {
                projection_error(format!(
                    "step {} names unknown predecessor {name}",
                    step.name
                ))
            })?;
            indices.insert(*index);
        }
        predecessors.push(indices);
    }
    let mut emitted = vec![false; definition.steps.len()];
    let mut order = Vec::with_capacity(definition.steps.len());
    while order.len() < definition.steps.len() {
        let index = (0..definition.steps.len())
            .find(|index| {
                !emitted[*index] && predecessors[*index].iter().all(|before| emitted[*before])
            })
            .ok_or_else(|| projection_error("published step order contains a cycle"))?;
        emitted[index] = true;
        order.push(index);
    }
    Ok(order)
}
