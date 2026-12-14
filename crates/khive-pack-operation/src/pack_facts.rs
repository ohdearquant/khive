//! Facts in force and differing values drawn from the same operation history (ADR-222 A43, A45.4).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

use super::{
    col_bytes, col_i64, col_opt_i64, col_opt_text, col_text, format_time, now_us, read_basis, stmt,
    text, typed_view, Applied, HandlerDef, HashMap, NamespaceToken, OperationPack, Params, Payload,
    RuntimeError, Target, Value, VerbCategory, Visibility, AS_OF, BASIS, OPERATION,
};
use crate::definition::canonical_json;
use crate::frontier::{facts_in_force, Identity};

pub(super) const HANDLER: HandlerDef = HandlerDef {
    name: "operation.facts",
    description: "The facts an operation the call reads holds as of a time, read through the fold operation.frontier reads facts through on an operation of a type: for each field and each identity a fact is about, or the operation when it names none, the last fact record in the order records apply (observed time and then sequence, or sequence alone under basis recorded). A field is reported as recorded: an alias of a field and its canonical name are not folded together, and each gives its own fact. On an operation opened with no type the frontier answers a form with the names of one field read as that field; operation.facts reads no form and reports each name as recorded. Each fact gives field, identity (null for a fact about the operation), value, sequence (the record's identity within the operation), key (the record's caller key), change (the change key the record carries, null for none), observed_at, recorded_by (the actor whose call recorded it, null for a record written before the pack kept it) and superseded_by: the sequence of the first record applied as of the read whose supersedes_sequence names the fact's record, or null when none does. A fact whose record is superseded is still the fact in force, as the frontier reads it. Facts are ordered by field, then a fact about the operation before facts about identities, then by identity kind and key. On an operation typed by a typing record the records are read as the frontier reads them (A15.9), which keeps facts as recorded. Gives operation_id, namespace, type (null for an operation opened with no type), as_of, basis, records_applied and facts. Writes nothing.",
    visibility: Visibility::Verb,
    category: VerbCategory::Assertive,
    params: &[OPERATION, AS_OF, BASIS],
};

pub(super) struct RecordMeta {
    supersedes: Option<i64>,
    change: Option<String>,
    group: i64,
    placeholder: bool,
    original_document: Option<String>,
}

#[derive(Default, Deserialize)]
struct FactContext {
    change: Option<String>,
    #[serde(default)]
    placeholder: bool,
}

/// A20.1 groups are runs in the stored sequence, before the time cut or the basis sort.
struct ChangeGroup {
    first: i64,
    last: i64,
    recorded: i64,
    key: String,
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
        let mut run: Option<ChangeGroup> = None;
        for row in &rows {
            let observed = col_i64(row, "observed_at_us")?;
            let recorded = col_i64(row, "recorded_at_us")?;
            let time = if by_recorded { recorded } else { observed };
            if time > as_of && run.is_none() {
                continue;
            }
            let sequence = col_i64(row, "sequence")?;
            let bytes = col_bytes(row, "payload_bytes")?;
            let FactContext {
                change,
                placeholder,
            } = if read_change {
                match serde_json::from_slice(&bytes) {
                    Ok(context) => context,
                    // An unreadable future item cannot establish continuity or fail this read.
                    Err(_) if time > as_of => FactContext::default(),
                    Err(error) => return Err(malformed(error)),
                }
            } else {
                FactContext::default()
            };
            // An intervening item observed later can continue or break a run. Its contents
            // never enter the applied records or their documents.
            let group = match (&mut run, &change) {
                (Some(held), Some(key))
                    if held.last.checked_add(1) == Some(sequence)
                        && held.recorded == recorded
                        && held.key == *key =>
                {
                    held.last = sequence;
                    held.first
                }
                _ => {
                    run = change
                        .as_ref()
                        .filter(|_| time <= as_of)
                        .map(|key| ChangeGroup {
                            first: sequence,
                            last: sequence,
                            recorded,
                            key: key.clone(),
                        });
                    sequence
                }
            };
            if time > as_of {
                continue;
            }
            let payload: Payload = serde_json::from_slice(&bytes).map_err(malformed)?;
            // A15.9 places an earlier act on typed steps and clears its document reference.
            let original_document = match &payload {
                Payload::Act { document, .. } if change.is_some() => document.clone(),
                _ => None,
            };
            records.push((
                time,
                Applied {
                    sequence,
                    observed_us: observed,
                    key: col_text(row, "caller_key")?,
                    recorded_by: col_opt_text(row, "recorded_by")?,
                    payload,
                },
                RecordMeta {
                    supersedes: col_opt_i64(row, "supersedes_sequence")?,
                    change,
                    group,
                    placeholder,
                    original_document,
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

    pub(super) async fn fact_history(
        &self,
        params: &Params,
        token: &NamespaceToken,
    ) -> Result<FactHistory, RuntimeError> {
        let operation_id = params.str("operation")?;
        let as_of = params.time("as_of")?;
        let (basis, by_recorded) = read_basis(params)?;
        let target = self.load_target(&operation_id, token).await?;
        let records = self
            .records_for_id(
                target.operation_id(),
                as_of.unwrap_or_else(now_us),
                by_recorded,
                true,
            )
            .await?;
        let mut metadata = HashMap::with_capacity(records.len());
        let mut superseded_by = HashMap::new();
        let mut applied = Vec::with_capacity(records.len());
        for (record, meta) in records {
            if let Some(supersedes) = meta.supersedes {
                superseded_by.entry(supersedes).or_insert(record.sequence);
            }
            metadata.insert(record.sequence, meta);
            applied.push(record);
        }
        if let Target::Typed(loaded) = &target {
            applied = typed_view(loaded, applied).map_err(|message| {
                RuntimeError::Internal(format!("operation {operation_id}: {message}"))
            })?;
        }
        Ok(FactHistory {
            target,
            applied,
            metadata,
            superseded_by,
            as_of,
            basis,
        })
    }

    pub(super) async fn facts(
        &self,
        params: Params,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let history = self.fact_history(&params, token).await?;
        let mut in_force: Vec<_> = facts_in_force(&history.applied).into_iter().collect();
        in_force.sort_by(|(left, _), (right, _)| left.cmp(right));
        let facts = in_force
            .into_iter()
            .filter_map(|(_, record)| {
                let Payload::Fact {
                    field,
                    value,
                    identity,
                } = &record.payload
                else {
                    return None;
                };
                let mut fact = history.fact_row(record, value);
                fact["field"] = json!(field);
                fact["identity"] = json!(identity);
                Some(fact)
            })
            .collect();
        let mut reply = history.reply();
        reply["facts"] = Value::Array(facts);
        Ok(reply)
    }
}

pub(super) struct FactHistory {
    pub(super) target: Target,
    pub(super) applied: Vec<Applied>,
    pub(super) basis: String,
    as_of: Option<i64>,
    metadata: HashMap<i64, RecordMeta>,
    superseded_by: HashMap<i64, i64>,
}

impl FactHistory {
    pub(super) fn reply(&self) -> Value {
        json!({
            "operation_id": self.target.operation_id(),
            "namespace": self.target.namespace(),
            "type": match &self.target {
                Target::Typed(loaded) => loaded.type_view(),
                Target::Untyped { .. } => Value::Null,
            },
            "as_of": self.as_of.map(format_time).unwrap_or(Value::Null),
            "basis": self.basis,
            "records_applied": self.applied.len(),
        })
    }

    fn fact_row(&self, record: &Applied, value: &Value) -> Value {
        json!({
            "value": value,
            "sequence": record.sequence,
            "key": record.key,
            "change": self.metadata[&record.sequence].change,
            "observed_at": format_time(record.observed_us),
            "recorded_by": record.recorded_by,
            "superseded_by": self.superseded_by.get(&record.sequence),
        })
    }

    pub(super) fn differing_values(&self) -> Result<Vec<Value>, RuntimeError> {
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for record in &self.applied {
            if let Payload::Fact {
                field,
                value,
                identity,
            } = &record.payload
            {
                if self.metadata[&record.sequence].placeholder {
                    continue;
                }
                let subject = (field.clone(), identity.as_ref().map(Identity::identity_key));
                groups.entry(subject).or_default().push((record, value));
            }
        }
        let in_force = facts_in_force(&self.applied);
        let mut documents = None;
        let mut findings = Vec::new();
        for (subject, records) in groups {
            let [(_, first), rest @ ..] = records.as_slice() else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let encode = |value: &Value| {
                canonical_json(value).map_err(|error| {
                    RuntimeError::Internal(format!(
                        "operation {}: fact value: {error}",
                        self.target.operation_id()
                    ))
                })
            };
            let first = encode(first)?;
            let mut differs = false;
            for (_, value) in rest {
                if encode(value)? != first {
                    differs = true;
                    break;
                }
            }
            if !differs {
                continue;
            }
            let winner = in_force[&subject];
            let Payload::Fact {
                field, identity, ..
            } = &winner.payload
            else {
                continue;
            };
            let documents = documents.get_or_insert_with(|| self.documents_by_change());
            let values: Vec<_> = records
                .into_iter()
                .map(|(record, value)| {
                    let mut row = self.fact_row(record, value);
                    row["in_force"] = json!(record.sequence == winner.sequence);
                    let group = self.metadata[&record.sequence].group;
                    row["documents"] =
                        Value::Array(documents.get(&group).cloned().unwrap_or_default());
                    row
                })
                .collect();
            findings.push(json!({
                "kind": "values_differ", "field": field, "identity": identity, "values": values
            }));
        }
        Ok(findings)
    }

    fn documents_by_change(&self) -> HashMap<i64, Vec<Value>> {
        let types: HashMap<_, _> = self
            .applied
            .iter()
            .filter_map(|record| match &record.payload {
                Payload::Document { document_type, .. } => {
                    Some((record.key.as_str(), document_type.as_str()))
                }
                _ => None,
            })
            .collect();
        let mut by_group: HashMap<_, Vec<_>> = HashMap::new();
        for record in &self.applied {
            let Payload::Act {
                document,
                document_type,
                ..
            } = &record.payload
            else {
                continue;
            };
            let meta = &self.metadata[&record.sequence];
            if meta.change.is_none() {
                continue;
            }
            let entries = by_group.entry(meta.group).or_default();
            let document = document.as_deref().or(meta.original_document.as_deref());
            let entry = |step: Option<&str>, kind: Option<&str>| {
                json!({
                    "act": record.key, "step": step, "document": document, "document_type": kind
                })
            };
            match &self.target {
                Target::Typed(loaded) => {
                    // A45.4 order: the act's own type, then the named document's recorded type,
                    // then the step's. An act recorded before typing (A15.9) can name a document
                    // whose type differs from the one its step declares.
                    let recorded = document_type
                        .as_deref()
                        .or_else(|| document.and_then(|key| types.get(key).copied()));
                    for step in record.payload.act_steps() {
                        let kind = recorded.or_else(|| {
                            loaded
                                .step_types
                                .get(step)
                                .and_then(|t| t.document_type.as_deref())
                        });
                        entries.push(entry(Some(step), kind));
                    }
                }
                Target::Untyped { .. } => {
                    let kind = document
                        .and_then(|key| types.get(key).copied())
                        .or(document_type.as_deref());
                    entries.push(entry(None, kind));
                }
            }
        }
        by_group
    }
}
