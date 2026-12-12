//! Published definition and contract part projection for Rust callers.

use serde_json::json;

use super::{
    check_type_namespace_readable, checked_definition, col_i64, col_text, stmt, text,
    type_not_found, visible_namespaces_json, BTreeMap, BTreeSet, NamespaceToken, OperationPack,
    OperationType, Params, Refusal, RuntimeError, SqlRow, SqlValue, StepType, StorageResult, Value,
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
        let mut published = decode_type(&row, type_id, version)?;
        let mut reader = self.runtime.sql().reader().await?;
        for index in &published.order {
            let pin = &published.definition.steps[*index].step_type;
            count_definition_read();
            let row = reader
                .query_row(stmt(
                    include_str!("../sql/definition-get.sql"),
                    vec![
                        text(&published.namespace),
                        text(&pin.id),
                        SqlValue::Integer(pin.version),
                    ],
                ))
                .await?
                .ok_or_else(|| missing_pin(&pin.id, pin.version))?;
            let (name, body) = pinned_step(&published.definition, *index, &row)?;
            published.step_types.insert(name, body);
        }
        drop(reader);
        Ok(published)
    }

    /// Every published version of `type_id` in `publishing`, oldest first, each with its row and
    /// read as `published_type` reads it alone. It is two reads whatever the number of versions:
    /// one of the versions and one of the step types they pin.
    pub(super) async fn published_versions(
        &self,
        params: &Params,
        token: &NamespaceToken,
        type_id: &str,
        publishing: &str,
    ) -> Result<Vec<(SqlRow, Published)>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        count_definition_read();
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-states.sql"),
                vec![text(publishing), text(type_id)],
            ))
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        check_type_namespace_readable(params, token, Some(publishing))?;
        let mut versions = Vec::with_capacity(rows.len());
        let mut pinned: BTreeSet<&str> = BTreeSet::new();
        for row in rows {
            let version = col_i64(&row, "version")?;
            let published = decode_type(&row, type_id, version)?;
            versions.push((row, published));
        }
        for (_, published) in &versions {
            pinned.extend(
                published
                    .definition
                    .steps
                    .iter()
                    .map(|step| step.step_type.id.as_str()),
            );
        }
        let pinned = serde_json::to_string(&pinned)
            .map_err(|error| projection_error(format!("pinned step types: {error}")))?;
        count_definition_read();
        let step_rows = reader
            .query_all(stmt(
                include_str!("../sql/definition-pinned-steps.sql"),
                vec![text(publishing), text(&pinned)],
            ))
            .await?;
        drop(reader);
        let mut held: BTreeMap<(String, i64), &SqlRow> = BTreeMap::new();
        for row in &step_rows {
            held.insert(
                (col_text(row, "definition_id")?, col_i64(row, "version")?),
                row,
            );
        }
        for (_, published) in &mut versions {
            let Published {
                definition,
                step_types,
                order,
                ..
            } = published;
            for index in order.iter() {
                let pin = &definition.steps[*index].step_type;
                let row = held
                    .get(&(pin.id.clone(), pin.version))
                    .ok_or_else(|| missing_pin(&pin.id, pin.version))?;
                let (name, body) = pinned_step(definition, *index, row)?;
                step_types.insert(name, body);
            }
        }
        Ok(versions)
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
        let mut reader = self.runtime.sql().reader().await?;
        count_definition_read();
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

#[cfg(test)]
tokio::task_local! {
    /// The queries of the definitions table a type read makes, counted in tests.
    pub(super) static DEFINITION_READS: std::cell::Cell<usize>;
}

fn count_definition_read() {
    #[cfg(test)]
    let _ = DEFINITION_READS.try_with(|count| count.set(count.get() + 1));
}

fn missing_pin(id: &str, version: i64) -> RuntimeError {
    projection_error(format!("pinned step type {id} v{version} is missing"))
}

/// A published operation type row, checked against its digest, id and version, with its steps'
/// order and no step type read yet.
fn decode_type(row: &SqlRow, type_id: &str, version: i64) -> Result<Published, RuntimeError> {
    let namespace = col_text(row, "namespace")?;
    let digest = col_text(row, "digest")?;
    let bytes = checked_definition(row, "operation_type", &digest)?;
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
    Ok(Published {
        namespace,
        digest,
        definition,
        step_types: BTreeMap::new(),
        order,
    })
}

/// The step type step `index` of `definition` pins, read from its row and checked against the
/// pin and the definition's slots, with the step's name.
fn pinned_step(
    definition: &OperationType,
    index: usize,
    row: &SqlRow,
) -> Result<(String, StepType), RuntimeError> {
    let step = &definition.steps[index];
    let pin = &step.step_type;
    let bytes = checked_definition(row, "step_type", &pin.digest)?;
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
    Ok((step.name.clone(), body))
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
