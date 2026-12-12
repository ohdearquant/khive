//! Read-only candidate compilation and the internal A15.12 step-4 measure.

use serde_json::json;

use super::{
    check_document_types, check_places, check_terms, check_value_types, col_bytes, col_i64,
    col_opt_i64, col_opt_text, col_text, compile_document, digest, named_fields, read_fields,
    step_type_refs, stmt, text, write_canonical_field_names, Applied, Available, BTreeMap,
    Document, HashMap, NamespaceToken, OperationPack, OperationType, Params, RuntimeError, SqlRow,
    SqlValue, StepType, Value, VerbRegistry,
};

/// The most applying records one conform read of an operation takes.
pub(super) const CONFORM_RECORD_LIMIT: usize = 4096;

#[cfg(test)]
tokio::task_local! {
    /// A test's pause in `records_and_highest` after the statement that reads the records: the
    /// first is told when the statement has run, and the read waits for the second, so a test can
    /// append a record between that statement and the rest of the call.
    pub(super) static AFTER_RECORDS_READ: (
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    );
}

#[cfg(test)]
async fn paused_after_records_read() {
    if let Ok((reached, release)) =
        AFTER_RECORDS_READ.try_with(|(reached, release)| (reached.clone(), release.clone()))
    {
        reached.notify_one();
        release.notified().await;
    }
}

/// The one operation type of a compiled candidate, with the step type of each of its steps read
/// against its pin.
pub(super) fn measured_type(
    params: &Params,
    document: &Document,
    held: &Available,
) -> Result<(OperationType, HashMap<String, StepType>), RuntimeError> {
    if document.operation_types.len() != 1 {
        return Err(params.invalid("a measure requires exactly one operation type"));
    }
    let compiled = &document.operation_types[0];
    let mut step_types = HashMap::new();
    for step in &compiled.definition.steps {
        let pin = &step.step_type;
        let local = compiled
            .step_types
            .iter()
            .chain(&document.step_types)
            .find(|stored| stored.id == pin.id && stored.version == pin.version);
        let step_type = if let Some(stored) = local {
            if stored.digest != pin.digest || digest(&stored.bytes) != pin.digest {
                return Err(RuntimeError::Internal(
                    "candidate step type digest does not match its pin".into(),
                ));
            }
            serde_json::from_slice::<StepType>(&stored.bytes)
                .map_err(|error| RuntimeError::Internal(format!("candidate step type: {error}")))?
        } else {
            let (step_type, _) = held
                .get(&(pin.id.clone(), pin.version))
                .filter(|(_, digest)| *digest == pin.digest)
                .ok_or_else(|| {
                    RuntimeError::Internal("candidate pinned step type is missing".into())
                })?;
            step_type.clone()
        };
        step_types.insert(step.name.clone(), step_type);
    }
    Ok((compiled.definition.clone(), step_types))
}

/// The measure of one operation's records against a compiled candidate, within the work bound.
pub(super) fn measure_applied(
    params: &Params,
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    applied: &[Applied],
) -> Result<Value, RuntimeError> {
    crate::frontier::check_work(definition, applied, false)
        .map_err(|message| params.invalid(message))?;
    crate::frontier::measure(definition, step_types, applied).map_err(RuntimeError::Internal)
}

/// Measure a pinned version using the placements recorded on that version.
pub(super) fn measure_pinned_applied(
    params: &Params,
    definition: &OperationType,
    step_types: &HashMap<String, StepType>,
    applied: &[Applied],
) -> Result<Value, RuntimeError> {
    crate::frontier::check_work(definition, applied, true)
        .map_err(|message| params.invalid(message))?;
    crate::frontier::measure_pinned(definition, step_types, applied).map_err(RuntimeError::Internal)
}

impl OperationPack {
    /// Measure one visible operation against an unpublished candidate in the caller's namespace.
    ///
    /// `document` has the existing `operation.define` grammar and exactly one operation type.
    /// The ordinary definition checks and pinned step-type digest checks run without publishing
    /// definitions, changing a working graph, or appending records. `as_of_us` cuts observed
    /// history; ties retain sequence order. The JSON result is an internal measure, not a
    /// registered MCP verb or the future proposal/published-type selector interface.
    pub async fn measure_conformance(
        &self,
        operation: &str,
        document: &Value,
        as_of_us: i64,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        // Authorize the record read before inspecting a candidate or its referenced fields.
        let target = self
            .load_target_with_scope(operation, token, super::OperationSelection::ReadSet)
            .await?;
        let params = Params::new("operation.measure_conformance", json!({}))?;
        let (document, held) = self
            .compile_for_read(&params, document.clone(), registry, token)
            .await?;
        let (definition, step_types) = measured_type(&params, &document, &held)?;
        let applied = self
            .measure_records(target.operation_id(), as_of_us, &params)
            .await?;
        measure_applied(&params, &definition, &step_types, &applied)
    }

    /// Bounded observed-cut reader for this staged measure only. Ordinary frontier/check reads
    /// keep their existing loader and limits. The extra row detects overflow without truncation.
    /// A typing record binds the history to a type and is no record of the history (A15.9): the
    /// read leaves it out, so it is not counted against the limit.
    pub(super) async fn measure_records(
        &self,
        operation_id: &str,
        as_of_us: i64,
        params: &Params,
    ) -> Result<Vec<Applied>, RuntimeError> {
        self.bounded_measure_records(operation_id, as_of_us)
            .await?
            .ok_or_else(|| {
                params.invalid(format!(
                    "conformance record limit exceeded: at most {CONFORM_RECORD_LIMIT} applying records"
                ))
            })
    }

    /// The records `measure_records` reads, or none when there are more than
    /// [`CONFORM_RECORD_LIMIT`]: a population read counts such an operation as not measured.
    pub(super) async fn bounded_measure_records(
        &self,
        operation_id: &str,
        as_of_us: i64,
    ) -> Result<Option<Vec<Applied>>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/conformance-records.sql"),
                vec![
                    text(operation_id),
                    SqlValue::Integer(as_of_us),
                    SqlValue::Integer((CONFORM_RECORD_LIMIT + 1) as i64),
                ],
            ))
            .await?;
        if rows.len() > CONFORM_RECORD_LIMIT {
            return Ok(None);
        }
        rows.iter()
            .map(|row| applied_row(operation_id, row))
            .collect::<Result<Vec<Applied>, RuntimeError>>()
            .map(Some)
    }

    /// The records `bounded_measure_records` reads with no observed cut, beside the operation's
    /// highest record sequence, typing records counted, taken in the same statement (A41.3): a
    /// record appended while a call runs is in both or in neither. Past [`CONFORM_RECORD_LIMIT`]
    /// the records are none and the sequence is still given.
    pub(super) async fn records_and_highest(
        &self,
        operation_id: &str,
    ) -> Result<(Option<Vec<Applied>>, i64), RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/conformance-records-highest.sql"),
                vec![
                    text(operation_id),
                    SqlValue::Integer((CONFORM_RECORD_LIMIT + 1) as i64),
                ],
            ))
            .await?;
        drop(reader);
        #[cfg(test)]
        paused_after_records_read().await;
        let mut highest = 0;
        let mut applied = Vec::with_capacity(rows.len());
        for row in &rows {
            highest = col_i64(row, "highest")?;
            // An operation holding no record the read takes gives one row with the sequence alone.
            if col_opt_i64(row, "sequence")?.is_some() {
                applied.push(applied_row(operation_id, row)?);
            }
        }
        if applied.len() > CONFORM_RECORD_LIMIT {
            return Ok((None, highest));
        }
        Ok((Some(applied), highest))
    }

    /// The exact pre-publication checks shared with `define`. All external operations here are
    /// reads: Forms field/term/place/type lookup, held step-type lookup and graph name lookup.
    /// Publication and graph writes remain solely in `define` after this helper returns.
    pub(super) async fn compile_for_read(
        &self,
        params: &Params,
        mut source: Value,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<(Document, Available), RuntimeError> {
        let fields = read_fields(params, &named_fields(&source), registry, token).await?;
        let canonical: BTreeMap<String, String> = fields
            .iter()
            .map(|(folded, (name, _))| (folded.clone(), name.clone()))
            .collect();
        write_canonical_field_names(&mut source, &canonical);
        let held = self
            .published_step_types(token.namespace().as_str(), &step_type_refs(&source))
            .await?;
        let document =
            compile_document(&source, &held).map_err(|refusal| params.refused(refusal))?;
        check_terms(params, &document.operation_types, registry, token).await?;
        check_value_types(params, &document, &fields)?;
        check_places(params, &document, registry, token).await?;
        check_document_types(params, &document, registry, token).await?;
        crate::graph_write::check_document(&self.runtime, token, &document)
            .await?
            .map_err(|refusal| params.refused(refusal))?;
        Ok((document, held))
    }
}

/// One record row as a conform read takes it.
fn applied_row(operation_id: &str, row: &SqlRow) -> Result<Applied, RuntimeError> {
    let payload = serde_json::from_slice(&col_bytes(row, "payload_bytes")?).map_err(|error| {
        RuntimeError::Internal(format!("operation {operation_id}: record payload: {error}"))
    })?;
    Ok(Applied {
        sequence: col_i64(row, "sequence")?,
        observed_us: col_i64(row, "observed_at_us")?,
        key: col_text(row, "caller_key")?,
        recorded_by: col_opt_text(row, "recorded_by")?,
        payload,
    })
}
