//! `operation.facts` (ADR-222 Amendment 43): the facts an operation holds as of a time, read
//! through the fold the frontier of an operation of a type reads them through. Writes nothing.

use serde::Deserialize;
use serde_json::json;

use super::{
    col_bytes, col_i64, col_opt_i64, col_opt_text, col_text, format_time, now_us, read_basis, stmt,
    text, typed_view, Applied, HandlerDef, HashMap, NamespaceToken, OperationPack, Params, Payload,
    RuntimeError, Target, Value, VerbCategory, Visibility, AS_OF, BASIS, OPERATION,
};
use crate::frontier::facts_in_force;

pub(super) const HANDLER: HandlerDef = HandlerDef {
    name: "operation.facts",
    description: "The facts an operation the call reads holds as of a time, read through the fold operation.frontier reads facts through on an operation of a type: for each field and each identity a fact is about, or the operation when it names none, the last fact record in the order records apply (observed time and then sequence, or sequence alone under basis recorded). A field is reported as recorded: an alias of a field and its canonical name are not folded together, and each gives its own fact. On an operation opened with no type the frontier answers a form with the names of one field read as that field; operation.facts reads no form and reports each name as recorded. Each fact gives field, identity (null for a fact about the operation), value, sequence (the record's identity within the operation), key (the record's caller key), change (the change key the record carries, null for none), observed_at, recorded_by (the actor whose call recorded it, null for a record written before the pack kept it) and superseded_by: the sequence of the first record applied as of the read whose supersedes_sequence names the fact's record, or null when none does. A fact whose record is superseded is still the fact in force, as the frontier reads it. Facts are ordered by field, then a fact about the operation before facts about identities, then by identity kind and key. On an operation typed by a typing record the records are read as the frontier reads them (A15.9), which keeps facts as recorded. Gives operation_id, namespace, type (null for an operation opened with no type), as_of, basis, records_applied and facts. Writes nothing.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[OPERATION, AS_OF, BASIS],
};

/// What a read takes of a record beside the record itself: the sequence of the record it
/// supersedes, and the change key it carries when the read asks for it.
pub(super) struct RecordMeta {
    pub(super) supersedes: Option<i64>,
    pub(super) change: Option<String>,
}

/// The change key a record's stored bytes carry beside its payload (A15.3).
#[derive(Deserialize)]
struct ChangeKey {
    change: Option<String>,
}

impl OperationPack {
    /// An operation's records cut to `as_of` and in section 9's order: observed time and then
    /// sequence, or sequence alone when `by_recorded`. Each comes with the sequence of the record
    /// it supersedes, when it names one, and with its change key when `read_change`.
    pub(super) async fn records_for_id(
        &self,
        operation_id: &str,
        as_of: i64,
        by_recorded: bool,
        read_change: bool,
    ) -> Result<Vec<(Applied, RecordMeta)>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        #[cfg(test)]
        crate::placement_work_tests::record_list_read();
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/records-for-operation.sql"),
                vec![text(operation_id)],
            ))
            .await?;
        drop(reader);
        let malformed = |e: serde_json::Error| {
            RuntimeError::Internal(format!("operation {operation_id}: record payload: {e}"))
        };
        let mut records: Vec<(i64, Applied, RecordMeta)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let observed = col_i64(row, "observed_at_us")?;
            let recorded = col_i64(row, "recorded_at_us")?;
            let time = if by_recorded { recorded } else { observed };
            if time > as_of {
                continue;
            }
            let bytes = col_bytes(row, "payload_bytes")?;
            let payload: Payload = serde_json::from_slice(&bytes).map_err(malformed)?;
            let change = if read_change {
                serde_json::from_slice::<ChangeKey>(&bytes)
                    .map_err(malformed)?
                    .change
            } else {
                None
            };
            records.push((
                time,
                Applied {
                    sequence: col_i64(row, "sequence")?,
                    observed_us: observed,
                    key: col_text(row, "caller_key")?,
                    recorded_by: col_opt_text(row, "recorded_by")?,
                    payload,
                },
                RecordMeta {
                    supersedes: col_opt_i64(row, "supersedes_sequence")?,
                    change,
                },
            ));
        }
        records.sort_by_key(|(time, record, _)| {
            if by_recorded {
                (record.sequence, 0)
            } else {
                (*time, record.sequence)
            }
        });
        Ok(records
            .into_iter()
            .map(|(_, record, meta)| (record, meta))
            .collect())
    }

    pub(super) async fn facts(
        &self,
        params: Params,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation_id = params.str("operation")?;
        let as_of = params.time("as_of")?;
        let (basis, by_recorded) = read_basis(&params)?;
        let target = self.load_target(&operation_id, token).await?;
        let records = self
            .records_for_id(
                target.operation_id(),
                as_of.unwrap_or_else(now_us),
                by_recorded,
                true,
            )
            .await?;
        // Each record's change key, and the first applied record, in the order records apply,
        // that names each superseded one.
        let mut changes: HashMap<i64, Option<String>> = HashMap::with_capacity(records.len());
        let mut superseded_by: HashMap<i64, i64> = HashMap::new();
        let mut applied: Vec<Applied> = Vec::with_capacity(records.len());
        for (record, meta) in records {
            if let Some(supersedes) = meta.supersedes {
                superseded_by.entry(supersedes).or_insert(record.sequence);
            }
            changes.insert(record.sequence, meta.change);
            applied.push(record);
        }
        let (applied, type_view) = match &target {
            Target::Typed(loaded) => {
                let applied = typed_view(loaded, applied).map_err(|message| {
                    RuntimeError::Internal(format!("operation {}: {message}", loaded.operation_id))
                })?;
                (applied, loaded.type_view())
            }
            Target::Untyped { .. } => (applied, Value::Null),
        };
        let mut in_force: Vec<_> = facts_in_force(&applied).into_iter().collect();
        in_force.sort_by(|(left, _), (right, _)| left.cmp(right));
        let facts: Vec<Value> = in_force
            .into_iter()
            .filter_map(|(_, record)| match &record.payload {
                Payload::Fact {
                    field,
                    value,
                    identity,
                } => Some(json!({
                    "field": field,
                    "identity": identity,
                    "value": value,
                    "sequence": record.sequence,
                    "key": record.key,
                    "change": changes.get(&record.sequence).cloned().flatten(),
                    "observed_at": format_time(record.observed_us),
                    "recorded_by": record.recorded_by,
                    "superseded_by": superseded_by.get(&record.sequence),
                })),
                _ => None,
            })
            .collect();
        Ok(json!({
            "operation_id": target.operation_id(),
            "namespace": target.namespace(),
            "type": type_view,
            "as_of": as_of.map(format_time).unwrap_or(Value::Null),
            "basis": basis,
            "records_applied": applied.len(),
            "facts": facts,
        }))
    }
}
