//! `operation.trace` and `operation.traces` (ADR-222 A15.4, Amendment 20). Both read and
//! write nothing.

use serde_json::json;

use super::forms_reads::{document_type_node, field_lines, stated_by};
use super::{
    col_bytes, col_i64, col_text, format_time, forms_named, forms_read, outline_items,
    parse_read_identity, reads_form, stmt, text, Applied, BTreeMap, BTreeSet, HashMap, Identity,
    NamespaceToken, OperationPack, Params, Payload, Refusal, RuntimeError, SqlRow, SqlValue,
    Target, Value, VerbRegistry,
};
use crate::trace::{self, Element, Filter, Read, TraceRecord, TypedSteps, Voided};

/// The most operations one `traces` read groups.
pub(super) const MAX_TRACED_OPERATIONS: usize = 10_000;
const TRACE_RECORD_BATCH_SIZE: usize = 64;

#[cfg(test)]
tokio::task_local! {
    static TRACE_RECORD_READS: std::cell::Cell<usize>;
}

#[cfg(test)]
fn count_record_read() {
    let _ = TRACE_RECORD_READS.try_with(|count| count.set(count.get() + 1));
}

/// An operation's trace: its elements, every element before each one, the pairs its key is
/// taken over, and the key.
pub(super) struct Traced {
    pub(super) read: Read,
    pub(super) before: Vec<BTreeSet<usize>>,
    before_rows: Vec<Vec<u64>>,
    pub(super) pairs: Vec<(Element, Vec<Element>, usize)>,
    pub(super) key: String,
}

fn typed_steps(target: &Target) -> Option<TypedSteps<'_>> {
    match target {
        Target::Typed(loaded) => Some(TypedSteps {
            definition: &loaded.definition,
            step_types: &loaded.step_types,
            from: loaded.typed_by.as_ref().map(|typed_by| typed_by.sequence),
        }),
        Target::Untyped { .. } => None,
    }
}

/// Where an operation's document types are read: the namespace that publishes its type, or its
/// own for an operation opened with no type.
pub(super) fn forms_namespace(target: &Target) -> &str {
    match target {
        Target::Typed(loaded) => &loaded.type_namespace,
        Target::Untyped { namespace, .. } => namespace,
    }
}

pub(super) fn read_voided(params: &Params) -> Result<Voided, RuntimeError> {
    Voided::parse(params.opt_str("voided")?.as_deref()).map_err(|message| params.invalid(message))
}

/// A form's current revision (A15.11) as a trace reads it: the revision, the fields its asking
/// lines name, its printed items by id, and the digest of its source.
#[derive(Clone)]
pub(super) struct FormRead {
    pub(super) revision: Option<Value>,
    pub(super) asked: Vec<String>,
    pub(super) items: HashMap<String, Value>,
    pub(super) sha256: Option<String>,
}

/// The forms each document type of an operation is read through (A15.3), from the document
/// records it holds.
pub(super) fn named_forms(records: &[TraceRecord]) -> BTreeMap<String, BTreeSet<String>> {
    let applied: Vec<Applied> = records
        .iter()
        .filter(|record| matches!(record.payload, Payload::Document { .. }))
        .map(|record| Applied {
            sequence: record.sequence,
            observed_us: record.observed_us,
            key: record.key.clone(),
            recorded_by: None,
            payload: record.payload.clone(),
        })
        .collect();
    forms_named(&applied)
}

/// The lines of the forms pack a trace reads, kept across the operations of one call. Each is
/// read as the caller, in the namespace that holds the document types.
#[derive(Default)]
pub(super) struct Lines {
    /// A document type's node, or none when the forms pack holds no document type by the id.
    nodes: HashMap<(String, String), Option<Value>>,
    /// A form's current revision (A15.11), the fields its asking lines name and its items.
    forms: HashMap<(String, String), FormRead>,
    /// The lines that state a field.
    stating: HashMap<(String, String), Vec<Value>>,
}

impl Lines {
    pub(super) async fn node(
        &mut self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        namespace: &str,
        id: &str,
    ) -> Result<Option<Value>, RuntimeError> {
        let key = (namespace.to_owned(), id.to_owned());
        if let Some(held) = self.nodes.get(&key) {
            return Ok(held.clone());
        }
        let read = document_type_node(registry, token, Some(namespace), id).await?;
        self.nodes.insert(key, read.clone());
        Ok(read)
    }

    /// A form's current revision, the one `forms.subjects` returns with none named, the fields
    /// the asking lines of that revision name, its items and its source digest.
    pub(super) async fn form(
        &mut self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        namespace: &str,
        form: &str,
    ) -> Result<FormRead, RuntimeError> {
        let key = (namespace.to_owned(), form.to_owned());
        if let Some(held) = self.forms.get(&key) {
            return Ok(held.clone());
        }
        let declared = forms_read(
            registry,
            token,
            "forms.subjects",
            json!({ "form": form, "namespace": namespace }),
        )
        .await?;
        let revision = declared["form"].get("revision").cloned();
        if !revision
            .as_ref()
            .is_some_and(|revision| revision.is_string() || revision.is_null())
        {
            return Err(RuntimeError::Internal(format!(
                "forms.subjects returned a malformed current revision for {form} in {namespace}"
            )));
        }
        let node = match revision.as_ref().and_then(Value::as_str) {
            Some(revision) => format!("{form}@{revision}"),
            None => form.to_owned(),
        };
        let reply = forms_read(
            registry,
            token,
            "forms.neighbourhood",
            json!({ "node": node, "namespace": namespace }),
        )
        .await?;
        let mut items = HashMap::new();
        let mut printed = HashMap::new();
        outline_items(&reply["outline"], &mut items, &mut printed);
        // A line with no relation asks (the forms pack's default).
        let fields: BTreeSet<String> = items
            .values()
            .filter(|item| item["relation"].as_str().unwrap_or("asks") == "asks")
            .filter_map(|item| item["field"].as_str().map(str::to_owned))
            .collect();
        let read = FormRead {
            revision,
            asked: fields.into_iter().collect(),
            items,
            sha256: reply["node"]["source"]["sha256"]
                .as_str()
                .map(str::to_owned),
        };
        self.forms.insert(key, read.clone());
        Ok(read)
    }

    /// The document types whose forms state `field` in their current revision, through the forms
    /// the operation reads each type by.
    async fn stating(
        &mut self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        namespace: &str,
        field: &str,
        named: &BTreeMap<String, BTreeSet<String>>,
    ) -> Result<Vec<String>, RuntimeError> {
        Ok(self
            .stating_forms(registry, token, namespace, field, named)
            .await?
            .into_iter()
            .map(|(document_type, _)| document_type)
            .collect())
    }

    /// Each document type whose forms state `field` in their current revision, with the form
    /// that states it, through the forms the operation reads each type by.
    pub(super) async fn stating_forms(
        &mut self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        namespace: &str,
        field: &str,
        named: &BTreeMap<String, BTreeSet<String>>,
    ) -> Result<Vec<(String, String)>, RuntimeError> {
        let key = (namespace.to_owned(), field.to_owned());
        let rows = match self.stating.get(&key) {
            Some(rows) => rows.clone(),
            None => {
                let rows = stated_by(&field_lines(registry, token, namespace, field).await?);
                self.stating.insert(key, rows.clone());
                rows
            }
        };
        let mut types = Vec::new();
        for row in rows {
            let (Some(document_type), Some(form)) =
                (row["document_type"].as_str(), row["form"].as_str())
            else {
                continue;
            };
            if !reads_form(named, document_type, form) {
                continue;
            }
            let read = self.form(registry, token, namespace, form).await?;
            if row.get("revision") == read.revision.as_ref() {
                types.push((document_type.to_owned(), form.to_owned()));
            }
        }
        Ok(types)
    }

    /// What `start` needs (A15.4, A20.4): each document type one of its requiring lines names,
    /// and each other document type that states a field one of its forms asks, and then what
    /// those need in turn. The visited guard holds `start` from the beginning, so a type never
    /// needs itself. A document type the forms pack does not hold has no lines to read.
    async fn needs(
        &mut self,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        namespace: &str,
        named: &BTreeMap<String, BTreeSet<String>>,
        start: &str,
    ) -> Result<BTreeSet<String>, RuntimeError> {
        let mut visited = BTreeSet::from([start.to_owned()]);
        let mut needs = BTreeSet::new();
        let mut queue = vec![start.to_owned()];
        while let Some(at) = queue.pop() {
            let Some(node) = self.node(registry, token, namespace, &at).await? else {
                continue;
            };
            let mut met: Vec<String> = node["node"]["requires"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| {
                    row["form"]
                        .as_str()
                        .is_some_and(|form| reads_form(named, &at, form))
                })
                .filter_map(|row| row["document_type"].as_str().map(str::to_owned))
                .collect();
            let forms: Vec<String> = node["node"]["forms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|form| form["form_id"].as_str().map(str::to_owned))
                .filter(|form| reads_form(named, &at, form))
                .collect();
            for form in forms {
                let read = self.form(registry, token, namespace, &form).await?;
                for field in read.asked {
                    met.extend(
                        self.stating(registry, token, namespace, &field, named)
                            .await?,
                    );
                }
            }
            for document_type in met {
                if visited.insert(document_type.clone()) {
                    needs.insert(document_type.clone());
                    queue.push(document_type);
                }
            }
        }
        Ok(needs)
    }
}

/// What a `traces` read selects: the mode, and the goal, filter, typed and identity that narrow
/// it.
pub(super) struct Selection {
    pub(super) voided: Voided,
    pub(super) goal: Option<String>,
    pub(super) filter: Filter,
    pub(super) typed: Option<bool>,
    /// The operations where a binding record no record supersedes binds this identity.
    pub(super) identity: Option<Identity>,
}

/// An operation of the group a `traces` read keeps: how it is read, its records and its trace.
pub(super) struct Kept {
    pub(super) target: Target,
    pub(super) records: Vec<TraceRecord>,
    pub(super) traced: Traced,
}

/// What a `traces` read gives: the reply, the operations the filter matched in order of opened
/// time and then id, and the operations of the kept group in that order.
pub(super) struct TracesRead {
    pub(super) reply: Value,
    pub(super) matched: Vec<String>,
    pub(super) kept: Vec<Kept>,
}

/// One group of `traces`: the operations of one trace key.
struct Group {
    pairs: Vec<(Element, Vec<Element>, usize)>,
    operations: usize,
    sent_back: usize,
    left_out: usize,
    reordered: usize,
    fields_before: Vec<BTreeMap<String, usize>>,
    fields_after: Vec<BTreeMap<String, usize>>,
    /// The on-document pairs every operation counted so far gives (A44.5).
    on_document: Option<BTreeSet<(Element, Element)>>,
}

impl Group {
    fn new(traced: &Traced) -> Self {
        Self {
            pairs: traced.pairs.clone(),
            operations: 0,
            sent_back: 0,
            left_out: 0,
            reordered: 0,
            fields_before: vec![BTreeMap::new(); traced.pairs.len()],
            fields_after: vec![BTreeMap::new(); traced.pairs.len()],
            on_document: None,
        }
    }

    /// `on_document_order` (A44.5): the pairs (earlier, later) every operation of the group
    /// gives, each with n of N as the group counts, and none for a group of one operation.
    fn on_document_order(&self, of: usize) -> Value {
        let pairs = match &self.on_document {
            Some(pairs) if self.operations >= 2 => pairs.iter().collect(),
            _ => Vec::new(),
        };
        Value::Array(
            pairs
                .into_iter()
                .map(|(earlier, later)| {
                    json!({
                        "earlier": trace::element_view(earlier),
                        "later": trace::element_view(later),
                        "n": self.operations,
                        "of": of,
                    })
                })
                .collect(),
        )
    }

    /// Counts an operation of the group. Its pairs are the group's in the same order, since the
    /// key is taken over them; equal pairs are read in the order of their elements.
    fn add(&mut self, traced: &Traced) {
        self.operations += 1;
        self.sent_back += usize::from(!traced.read.sent_back.is_empty());
        self.left_out += traced.read.sent_back.len();
        self.reordered += usize::from(traced.read.reordered);
        let on_document = trace::on_document_pairs(&traced.read.elements);
        self.on_document = Some(match self.on_document.take() {
            None => on_document,
            Some(held) => held.intersection(&on_document).cloned().collect(),
        });
        for (slot, (_, _, index)) in traced.pairs.iter().enumerate() {
            let element = &traced.read.elements[*index];
            for field in &element.fields_before {
                *self.fields_before[slot].entry(field.clone()).or_default() += 1;
            }
            for field in &element.fields_after {
                *self.fields_after[slot].entry(field.clone()).or_default() += 1;
            }
        }
    }
}

impl OperationPack {
    /// An operation's records in sequence, each with the change key its bytes carry.
    pub(super) async fn trace_records(
        &self,
        operation_id: &str,
    ) -> Result<Vec<TraceRecord>, RuntimeError> {
        let mut reader = self.runtime.sql().reader().await?;
        #[cfg(test)]
        count_record_read();
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/records-for-operation.sql"),
                vec![text(operation_id)],
            ))
            .await?;
        drop(reader);
        Self::decode_trace_records(operation_id, &rows)
    }

    fn decode_trace_records(
        operation_id: &str,
        rows: &[SqlRow],
    ) -> Result<Vec<TraceRecord>, RuntimeError> {
        let malformed = |error: serde_json::Error| {
            RuntimeError::Internal(format!("operation {operation_id}: record payload: {error}"))
        };
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let raw: Value =
                serde_json::from_slice(&col_bytes(row, "payload_bytes")?).map_err(malformed)?;
            let change = raw.get("change").and_then(Value::as_str).map(str::to_owned);
            let payload: Payload = serde_json::from_value(raw).map_err(malformed)?;
            // A typing record types the history and is no element of it (A15.9).
            if matches!(payload, Payload::Typing { .. }) {
                continue;
            }
            records.push(TraceRecord {
                sequence: col_i64(row, "sequence")?,
                observed_us: col_i64(row, "observed_at_us")?,
                recorded_us: col_i64(row, "recorded_at_us")?,
                key: col_text(row, "caller_key")?,
                change,
                payload,
            });
        }
        Ok(records)
    }

    /// Read one nonempty batch in sequence order within each operation.
    async fn trace_record_rows(
        &self,
        operations: &[(i64, String)],
    ) -> Result<HashMap<String, Vec<SqlRow>>, RuntimeError> {
        debug_assert!(!operations.is_empty() && operations.len() <= TRACE_RECORD_BATCH_SIZE);
        let mut grouped: HashMap<String, Vec<SqlRow>> = HashMap::new();
        let mut reader = self.runtime.sql().reader().await?;
        let ids: Vec<&str> = operations.iter().map(|(_, id)| id.as_str()).collect();
        let ids = serde_json::to_string(&ids)
            .map_err(|error| RuntimeError::Internal(format!("trace operation ids: {error}")))?;
        #[cfg(test)]
        count_record_read();
        let rows = reader
            .query_all(stmt(
                include_str!("../sql/records-for-operations.sql"),
                vec![text(&ids)],
            ))
            .await?;
        for row in rows {
            let operation = col_text(&row, "operation_id")?;
            grouped.entry(operation).or_default().push(row);
        }
        Ok(grouped)
    }

    /// An operation's trace, or the refusal `trace` gives for it.
    pub(super) async fn traced(
        &self,
        target: &Target,
        records: &[TraceRecord],
        voided: Voided,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        lines: &mut Lines,
    ) -> Result<Result<Traced, Refusal>, RuntimeError> {
        let typed = typed_steps(target);
        let read = match trace::read(target.operation_id(), records, typed.as_ref(), voided) {
            Ok(read) => read,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if let Err(refusal) = trace::check_element_count(read.elements.len()) {
            return Ok(Err(refusal));
        }
        let named = named_forms(records);
        let namespace = forms_namespace(target);
        let document_types: BTreeSet<String> = read
            .elements
            .iter()
            .filter_map(|element| element.element.1.clone())
            .collect();
        let mut needs = BTreeMap::new();
        for document_type in document_types {
            let needed = lines
                .needs(registry, token, namespace, &named, &document_type)
                .await?;
            needs.insert(document_type, needed);
        }
        let (before, _, before_rows) = match trace::before(&read.elements, &needs) {
            Ok(before) => before,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let pairs = trace::pairs(&read.elements, &before);
        let key = trace::key(voided, &pairs)
            .map_err(|error| RuntimeError::Internal(format!("trace key: {error}")))?;
        Ok(Ok(Traced {
            read,
            before,
            before_rows,
            pairs,
            key,
        }))
    }

    pub(super) async fn trace(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let operation = params.str("operation")?;
        let voided = read_voided(&params)?;
        let target = self.load_target(&operation, token).await?;
        let records = self.trace_records(target.operation_id()).await?;
        let mut lines = Lines::default();
        let traced = self
            .traced(&target, &records, voided, registry, token, &mut lines)
            .await?
            .map_err(|refusal| params.refused(refusal))?;
        let direct = trace::direct(&traced.before_rows);
        let on_document = trace::on_document_before(&traced.read.elements);
        let elements: Vec<Value> = traced
            .read
            .elements
            .iter()
            .zip(&direct)
            .zip(&on_document)
            .map(|((element, direct), on_document)| {
                let mut view = trace::element_view(&element.element);
                view["sequence"] = json!(element.sequence);
                view["observed_at"] = format_time(element.observed_us);
                view["directly_before"] = json!(direct);
                view["on_document_before"] = json!(on_document);
                view["fields_before"] = json!(element.fields_before);
                view["fields_after"] = json!(element.fields_after);
                view
            })
            .collect();
        let mut reply = json!({
            "operation": target.operation_id(),
            "voided": voided.as_str(),
            "key": traced.key,
            "elements": elements,
            "reordered": traced.read.reordered,
        });
        let sent_back = match voided {
            Voided::Keep => "sent_back",
            Voided::Drop => "left_out",
        };
        reply[sent_back] = json!(traced.read.sent_back);
        Ok(reply)
    }

    pub(super) async fn traces(
        &self,
        params: Params,
        registry: &VerbRegistry,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let selection = Selection {
            voided: read_voided(&params)?,
            goal: params.opt_str("goal")?,
            filter: Filter {
                document_type: params.opt_str("document_type")?,
                act_type: params.opt_str("act_type")?,
            },
            typed: match params.opt_value("typed") {
                None => None,
                Some(Value::Bool(typed)) => Some(*typed),
                Some(_) => return Err(params.invalid("typed must be a boolean")),
            },
            identity: params
                .opt_value("identity")
                .map(|identity| parse_read_identity(&params, "identity", identity))
                .transpose()?,
        };
        let mut lines = Lines::default();
        Ok(self
            .traces_read(&params, &selection, registry, token, &mut lines, None)
            .await?
            .reply)
    }

    /// What `traces` reads under `selection`, with the operations of the group whose key is
    /// `keep` kept beside the reply.
    pub(super) async fn traces_read(
        &self,
        params: &Params,
        selection: &Selection,
        registry: &VerbRegistry,
        token: &NamespaceToken,
        lines: &mut Lines,
        keep: Option<&str>,
    ) -> Result<TracesRead, RuntimeError> {
        let Selection {
            voided,
            goal,
            filter,
            typed,
            identity,
        } = selection;
        let voided = *voided;
        // typed, goal and identity narrow the operations in the query, so the cap counts what is left;
        // document_type and act_type are read from the records, through the pinned step types
        // on a typed operation, after the operations are read (A20.6).
        let mut operations: Vec<(i64, String)> = Vec::new();
        let mut reader = self.runtime.sql().reader().await?;
        let selection = if params.verb == "operation.propose" {
            super::OperationSelection::ReadSet
        } else {
            super::OperationSelection::Named
        };
        let namespaces = selection.namespaces(token);
        for namespace in namespaces {
            let rows = reader
                .query_all(stmt(
                    include_str!("../sql/operations-to-trace.sql"),
                    vec![
                        text(namespace),
                        typed.map_or(SqlValue::Null, |typed| SqlValue::Integer(i64::from(typed))),
                        goal.as_deref().map_or(SqlValue::Null, text),
                        identity
                            .as_ref()
                            .map_or(SqlValue::Null, |identity| text(&identity.kind)),
                        identity
                            .as_ref()
                            .map_or(SqlValue::Null, |identity| text(&identity.key)),
                        SqlValue::Integer((MAX_TRACED_OPERATIONS + 1) as i64),
                    ],
                ))
                .await?;
            for row in &rows {
                operations.push((
                    col_i64(row, "opened_at_us")?,
                    col_text(row, "operation_id")?,
                ));
            }
            if operations.len() > MAX_TRACED_OPERATIONS {
                return Err(params.refused(Refusal::new(
                    "traces_too_large",
                    format!(
                        "the namespaces this call reads hold more than {MAX_TRACED_OPERATIONS} operations of the typed, goal and identity given; read fewer namespaces, or name typed, goal or identity"
                    ),
                )));
            }
        }
        drop(reader);
        operations.sort();
        let mut matched_ids: Vec<String> = Vec::new();
        let mut kept: Vec<Kept> = Vec::new();
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        let mut refused: Vec<(String, &'static str)> = Vec::new();
        for chunk in operations.chunks(TRACE_RECORD_BATCH_SIZE) {
            let mut record_rows = self.trace_record_rows(chunk).await?;
            for (_, operation) in chunk {
                let target = self
                    .load_target_with_scope(operation, token, selection)
                    .await?;
                let rows = record_rows.remove(operation).unwrap_or_default();
                let records = Self::decode_trace_records(operation, &rows)?;
                if !trace::matches(filter, &records, typed_steps(&target).as_ref(), voided) {
                    continue;
                }
                matched_ids.push(operation.clone());
                match self
                    .traced(&target, &records, voided, registry, token, lines)
                    .await?
                {
                    Ok(traced) => {
                        groups
                            .entry(traced.key.clone())
                            .or_insert_with(|| Group::new(&traced))
                            .add(&traced);
                        if keep == Some(traced.key.as_str()) {
                            kept.push(Kept {
                                target,
                                records,
                                traced,
                            });
                        }
                    }
                    Err(refusal) => refused.push((operation.clone(), refusal.code)),
                }
            }
        }
        let matched = matched_ids.len();
        refused.sort();

        let mut groups: Vec<(String, Group)> = groups.into_iter().collect();
        groups.sort_by(|(a_key, a), (b_key, b)| {
            b.operations
                .cmp(&a.operations)
                .then_with(|| a_key.cmp(b_key))
        });
        let groups: Vec<Value> = groups
            .into_iter()
            .map(|(key, group)| {
                let elements: Vec<Value> = group
                    .pairs
                    .iter()
                    .enumerate()
                    .map(|(slot, (element, before, _))| {
                        let mut view = trace::element_view(element);
                        view["before"] =
                            Value::Array(before.iter().map(trace::element_view).collect());
                        view["fields_before"] = json!(group.fields_before[slot]);
                        view["fields_after"] = json!(group.fields_after[slot]);
                        view
                    })
                    .collect();
                let mut view = json!({
                    "key": key,
                    "n": group.operations,
                    "of": matched,
                    "elements": elements,
                    "on_document_order": group.on_document_order(matched),
                    "reordered": group.reordered,
                });
                match voided {
                    Voided::Keep => view["sent_back"] = json!(group.sent_back),
                    Voided::Drop => view["left_out"] = json!(group.left_out),
                }
                view
            })
            .collect();
        let reply = json!({
            "voided": voided.as_str(),
            "matched": matched,
            "groups": groups,
            "refused": refused
                .into_iter()
                .map(|(operation, code)| json!({ "operation": operation, "code": code }))
                .collect::<Vec<_>>(),
        });
        Ok(TracesRead {
            reply,
            matched: matched_ids,
            kept,
        })
    }
}

#[cfg(test)]
mod batch_tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use khive_runtime::{
        KhiveRuntime, Namespace, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry,
        VerbRegistryBuilder,
    };
    use khive_types::Pack;
    use serde_json::{json, Value};

    use khive_pack_forms as _;
    use khive_pack_kg as _;

    use super::{
        trace, Group, Lines, OperationPack, Voided, TRACE_RECORD_BATCH_SIZE, TRACE_RECORD_READS,
    };

    fn identity() -> RequestIdentity {
        RequestIdentity {
            namespace: "local".to_owned(),
            actor_id: Some("clerk".to_owned()),
            ..Default::default()
        }
    }

    async fn call(registry: &VerbRegistry, verb: &str, args: Value) -> Value {
        registry
            .dispatch_with_identity(verb, args, Some(identity()))
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn scalar_reply(
        runtime: &KhiveRuntime,
        registry: &VerbRegistry,
        ids: &[String],
    ) -> Value {
        let pack = OperationPack::new(runtime.clone());
        let token = runtime.authorize(Namespace::local()).expect("token");
        let mut lines = Lines::default();
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        let mut refused = Vec::new();
        for operation in ids {
            let target = pack.load_target(operation, &token).await.expect("target");
            let records = pack.trace_records(operation).await.expect("records");
            match pack
                .traced(
                    &target,
                    &records,
                    Voided::Keep,
                    registry,
                    &token,
                    &mut lines,
                )
                .await
                .expect("traced")
            {
                Ok(traced) => groups
                    .entry(traced.key.clone())
                    .or_insert_with(|| Group::new(&traced))
                    .add(&traced),
                Err(refusal) => refused.push((operation.clone(), refusal.code)),
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by(|(a_key, a), (b_key, b)| {
            b.operations
                .cmp(&a.operations)
                .then_with(|| a_key.cmp(b_key))
        });
        let groups: Vec<Value> = groups
            .into_iter()
            .map(|(key, group)| {
                let elements: Vec<Value> = group
                    .pairs
                    .iter()
                    .enumerate()
                    .map(|(slot, (element, before, _))| {
                        let mut view = trace::element_view(element);
                        view["before"] =
                            json!(before.iter().map(trace::element_view).collect::<Vec<_>>());
                        view["fields_before"] = json!(group.fields_before[slot]);
                        view["fields_after"] = json!(group.fields_after[slot]);
                        view
                    })
                    .collect();
                json!({
                    "key": key, "n": group.operations, "of": ids.len(), "elements": elements,
                    "on_document_order": group.on_document_order(ids.len()),
                    "reordered": group.reordered, "sent_back": group.sent_back,
                })
            })
            .collect();
        refused.sort();
        json!({
            "voided": "keep", "matched": ids.len(), "groups": groups,
            "refused": refused.into_iter().map(|(operation, code)|
                json!({"operation": operation, "code": code})).collect::<Vec<_>>(),
        })
    }

    #[tokio::test]
    async fn traces_batches_record_reads_and_matches_scalar_at_chunk_boundary() {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("clerk".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schemas");
        runtime.install_edge_rules(registry.all_edge_rules());

        call(&registry, "forms.load", json!({"document": {
            "form_id": "TRACE", "revision": "1", "title": "Trace fixture",
            "source": {"url": "https://forms.example/trace.pdf", "sha256": "5".repeat(64)},
            "document_type": {"id": "trace", "name": "Trace", "origin": "applicant"},
            "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
            "terms": {"kinds": ["person"], "roles": ["applicant", "preparer"]},
            "fields": [{"name": "parcel", "definition": "Parcel number.", "value_type": "text"}],
            "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
                "relation": "states", "about": "applicant", "field": "parcel"}]
        }})).await;

        let mut ids = Vec::new();
        for _ in 0..=TRACE_RECORD_BATCH_SIZE {
            let opened = call(&registry, "operation.open", json!({})).await;
            ids.push(opened["operation_id"].as_str().expect("id").to_owned());
        }
        call(&registry, "operation.record", json!({"operation": ids[0], "items": [
            {"kind": "fact", "key": "f", "field": "parcel", "value": "42", "observed_at": "2030-01-01T00:00:00Z"},
            {"kind": "act", "key": "a", "act_type": "submit", "role": "applicant", "observed_at": "2030-01-02T00:00:00Z"}
        ]})).await;
        call(&registry, "operation.record", json!({"operation": ids[1], "items": [
            {"kind": "binding", "key": "b1", "slot": "applicant", "identity": {"kind": "person", "key": "a"}, "role": "applicant", "observed_at": "2030-01-01T00:00:00Z"},
            {"kind": "binding", "key": "b2", "slot": "applicant", "identity": {"kind": "person", "key": "b"}, "role": "preparer", "observed_at": "2030-01-01T00:00:00Z"},
            {"kind": "act", "key": "a", "act_type": "submit", "by": "applicant", "observed_at": "2030-01-02T00:00:00Z"}
        ]})).await;
        let (batched, batch_count) = TRACE_RECORD_READS
            .scope(Cell::new(0), async {
                let result = call(&registry, "operation.traces", json!({})).await;
                (result, TRACE_RECORD_READS.with(Cell::get))
            })
            .await;
        let (scalar, scalar_count) = TRACE_RECORD_READS
            .scope(Cell::new(0), async {
                let result = scalar_reply(&runtime, &registry, &ids).await;
                (result, TRACE_RECORD_READS.with(Cell::get))
            })
            .await;
        assert_eq!(batched, scalar);
        assert_eq!(batched["matched"], json!(TRACE_RECORD_BATCH_SIZE + 1));
        assert_eq!(batched["refused"].as_array().expect("refusals").len(), 1);
        assert_eq!(batch_count, 2);
        assert_eq!(scalar_count, TRACE_RECORD_BATCH_SIZE + 1);
    }
}
