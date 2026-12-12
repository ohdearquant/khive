//! operation.export_records and operation.import_records (ADR-222 A10.5): the records of
//! operations carried as one document out of one store and into another.

use serde_json::json;

use super::{
    col_bytes, col_i64, col_opt_i64, col_opt_text, col_text, corrupt, digest, refuse, stmt, text,
    validate_identity_kind, AtomicUnitOp, BTreeSet, Map, NamespaceToken, OperationPack, Params,
    Payload, Refusal, RuntimeError, SqlRow, SqlValue, StorageResult, Value,
};
use crate::definition::canonical_json;

/// The name of the records document's format (ADR-222 A10.5).
pub(crate) const RECORDS_FORMAT: &str = "khive.operation.records.v1";

/// Operations one records document holds, on export and on import.
pub(crate) const MAX_DOCUMENT_OPERATIONS: usize = 10_000;

/// Records one records document holds, on export and on import.
pub(crate) const MAX_DOCUMENT_RECORDS: usize = 10_000;

/// Payload bytes one records document holds, on export and on import.
pub(crate) const MAX_DOCUMENT_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

const DOCUMENT_KEYS: &[&str] = &["format", "operations"];
const OPERATION_KEYS: &[&str] = &[
    "operation_id",
    "definition",
    "parent_operation_id",
    "opened_by",
    "opened_at_us",
    "recorded_at_us",
    "opened_unapproved",
    "opened_as_of_us",
    "records",
];
const DEFINITION_KEYS: &[&str] = &["namespace", "id", "version", "digest"];
const RECORD_KEYS: &[&str] = &[
    "sequence",
    "kind",
    "caller_key",
    "payload",
    "payload_digest",
    "observed_at_us",
    "recorded_at_us",
    "supersedes_sequence",
    "recorded_by",
];

/// The type an imported operation pins.
struct PinnedDefinition {
    namespace: String,
    id: String,
    version: i64,
    digest: String,
}

/// One record of a records document, read and checked.
struct ImportedRecord {
    sequence: i64,
    kind: String,
    caller_key: String,
    bytes: Vec<u8>,
    payload_digest: String,
    observed_at_us: i64,
    recorded_at_us: i64,
    supersedes_sequence: Option<i64>,
    recorded_by: Option<String>,
}

/// A collision outside the read scope is returned only before the unit writes anything.
enum ImportOutcome {
    Written,
    NotFound(String),
}

/// One operation of a records document, read and checked.
struct ImportedOperation {
    operation_id: String,
    definition: Option<PinnedDefinition>,
    parent: Option<String>,
    opened_by: String,
    opened_at_us: i64,
    recorded_at_us: Option<i64>,
    opened_unapproved: Option<bool>,
    opened_as_of_us: Option<i64>,
    records: Vec<ImportedRecord>,
}

fn invalid_document(params: &Params, message: impl Into<String>) -> RuntimeError {
    params.refused(Refusal::new("invalid_document", message))
}

fn integrity(params: &Params, operation: &str, sequence: usize, message: &str) -> RuntimeError {
    params.refused(Refusal::new(
        "record_integrity",
        format!("operation {operation}, record {sequence}: {message}"),
    ))
}

fn import_too_large(params: &Params, holds: String) -> RuntimeError {
    params.refused(Refusal::new(
        "import_too_large",
        format!(
            "the document holds {holds}; one import takes at most {MAX_DOCUMENT_OPERATIONS} operations, {MAX_DOCUMENT_RECORDS} records and {MAX_DOCUMENT_PAYLOAD_BYTES} bytes of payload"
        ),
    ))
}

fn export_too_large(params: &Params, holds: String) -> RuntimeError {
    params.refused(Refusal::new(
        "export_too_large",
        format!(
            "the document would hold {holds}; one export holds at most {MAX_DOCUMENT_OPERATIONS} operations, {MAX_DOCUMENT_RECORDS} records and {MAX_DOCUMENT_PAYLOAD_BYTES} bytes of payload, so name fewer operations by ids or type"
        ),
    ))
}

/// Refuses a key the format does not have, so a build that predates a key refuses a document
/// carrying it instead of dropping what it holds (ADR-222 A10.5, A10.7).
fn known_keys(
    params: &Params,
    what: &str,
    object: &Map<String, Value>,
    known: &[&str],
) -> Result<(), RuntimeError> {
    match object.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(invalid_document(
            params,
            format!("{what} has the key {key:?}, which {RECORDS_FORMAT} does not have"),
        )),
        None => Ok(()),
    }
}

fn object_of<'a>(
    params: &Params,
    what: &str,
    value: &'a Value,
) -> Result<&'a Map<String, Value>, RuntimeError> {
    value
        .as_object()
        .ok_or_else(|| invalid_document(params, format!("{what} must be an object")))
}

fn text_of(
    params: &Params,
    what: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<String, RuntimeError> {
    match object.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value.clone()),
        _ => Err(invalid_document(
            params,
            format!("{what}.{key} must be a non-empty string"),
        )),
    }
}

fn opt_text_of(
    params: &Params,
    what: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, RuntimeError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => text_of(params, what, object, key).map(Some),
    }
}

fn integer_of(
    params: &Params,
    what: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<i64, RuntimeError> {
    match object.get(key).and_then(Value::as_i64) {
        Some(value) if value >= 0 => Ok(value),
        _ => Err(invalid_document(
            params,
            format!("{what}.{key} must be an integer of 0 or more"),
        )),
    }
}

fn opt_integer_of(
    params: &Params,
    what: &str,
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<i64>, RuntimeError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => integer_of(params, what, object, key).map(Some),
    }
}

/// The digests `operation.record` can have given a record with this payload and observed time.
/// The digest is computed over the item as submitted: an act given by act type is stored with
/// the steps it was placed on, which the submitted item did not carry. It is computed over the
/// observed time the item stated, or over none when it stated none, in which case the stored
/// observed time is the time it was recorded.
fn record_digests(payload: &Value, observed_at_us: i64) -> serde_json::Result<[String; 2]> {
    let mut submitted = payload.clone();
    if let Value::Object(fields) = &mut submitted {
        if fields.contains_key("placed") {
            fields.remove("steps");
        }
    }
    let envelope = |observed: Value| -> serde_json::Result<String> {
        let envelope = Value::Object(Map::from_iter([
            ("payload".to_owned(), submitted.clone()),
            ("observed_at_us".to_owned(), observed),
        ]));
        Ok(digest(canonical_json(&envelope)?.as_bytes()))
    };
    Ok([
        envelope(Value::from(observed_at_us))?,
        envelope(Value::Null)?,
    ])
}

/// Keep the stored format closed without changing how older stored payloads are read.
/// `change` is deliberately outside Payload; optional fields retain their exact representation,
/// and a fact's value is opaque JSON rather than another record-shaped object.
fn known_payload_keys(
    params: &Params,
    what: &str,
    payload: &Value,
    parsed: &Payload,
) -> Result<(), RuntimeError> {
    let fields: &[&str] = match parsed {
        Payload::Binding { .. } => &["slot", "identity", "role", "qualifier"],
        Payload::Fact { .. } => &["field", "value", "identity"],
        Payload::Act { .. } => &[
            "step",
            "steps",
            "identity",
            "placed",
            "document",
            "document_type",
        ],
        Payload::Variant { .. } => &["variant"],
        Payload::Observation { .. } => &[
            "word", "producer", "identity", "by", "check", "text", "about",
        ],
        Payload::Document { .. } => &[
            "document_type",
            "reference",
            "digest",
            "issued_by",
            "issued_on",
            "form",
            "revision",
        ],
        Payload::Goal { .. } => &["goal"],
        Payload::Typing { .. } => &["namespace", "type", "version", "digest"],
    };
    let object = object_of(params, what, payload)?;
    match object
        .keys()
        .find(|key| !matches!(key.as_str(), "kind" | "change") && !fields.contains(&key.as_str()))
    {
        Some(key) => Err(invalid_document(
            params,
            format!(
                "{what} has the key {key:?}, which a {} payload does not have in {RECORDS_FORMAT}",
                parsed.kind()
            ),
        )),
        None => Ok(()),
    }
}

fn parse_definition(
    params: &Params,
    what: &str,
    value: Option<&Value>,
) -> Result<Option<PinnedDefinition>, RuntimeError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let what = format!("{what}.definition");
    let object = object_of(params, &what, value)?;
    known_keys(params, &what, object, DEFINITION_KEYS)?;
    let version = integer_of(params, &what, object, "version")?;
    if version < 1 {
        return Err(invalid_document(
            params,
            format!("{what}.version must be 1 or more"),
        ));
    }
    Ok(Some(PinnedDefinition {
        namespace: text_of(params, &what, object, "namespace")?,
        id: text_of(params, &what, object, "id")?,
        version,
        digest: text_of(params, &what, object, "digest")?,
    }))
}

fn parse_record(
    params: &Params,
    operation_id: &str,
    index: usize,
    value: &Value,
    keys: &mut BTreeSet<String>,
    payload_bytes: &mut usize,
) -> Result<ImportedRecord, RuntimeError> {
    let what = format!("operation {operation_id} records[{index}]");
    let object = object_of(params, &what, value)?;
    known_keys(params, &what, object, RECORD_KEYS)?;
    let position = index + 1;
    let sequence = integer_of(params, &what, object, "sequence")?;
    if sequence != position as i64 {
        return Err(integrity(
            params,
            operation_id,
            position,
            &format!(
                "its sequence is {sequence}; the records of an operation run 1, 2, 3 and so on"
            ),
        ));
    }
    let kind = text_of(params, &what, object, "kind")?;
    let caller_key = text_of(params, &what, object, "caller_key")?;
    if !keys.insert(caller_key.clone()) {
        return Err(integrity(
            params,
            operation_id,
            position,
            &format!("caller key {caller_key:?} is held by an earlier record of the operation"),
        ));
    }
    let payload = object
        .get("payload")
        .ok_or_else(|| invalid_document(params, format!("{what}.payload is required")))?;
    let parsed: Payload = serde_json::from_value(payload.clone()).map_err(|e| {
        invalid_document(
            params,
            format!("{what}.payload is not a record payload ({e})"),
        )
    })?;
    if parsed.kind() != kind {
        return Err(integrity(
            params,
            operation_id,
            position,
            &format!("its kind is {kind} and its payload is a {}", parsed.kind()),
        ));
    }
    known_payload_keys(params, &format!("{what}.payload"), payload, &parsed)?;
    let (identity, member) = match &parsed {
        Payload::Binding { identity, .. } => (Some(identity), "identity"),
        Payload::Fact { identity, .. }
        | Payload::Act { identity, .. }
        | Payload::Observation { identity, .. } => (identity.as_ref(), "identity"),
        Payload::Document { issued_by, .. } => (issued_by.as_ref(), "issued_by"),
        Payload::Variant { .. } | Payload::Goal { .. } | Payload::Typing { .. } => {
            (None, "identity")
        }
    };
    if let Some(identity) = identity {
        validate_identity_kind(params, &format!("{what}.payload.{member}"), identity)?;
    }
    if let Payload::Observation { by: Some(by), .. } = &parsed {
        validate_identity_kind(params, &format!("{what}.payload.by"), by)?;
    }
    let encode_error = |e: serde_json::Error| params.invalid(format!("{what}: {e}"));
    let bytes = canonical_json(payload).map_err(encode_error)?.into_bytes();
    // Counted before the digest, so a document over the payload bound costs no further digest.
    *payload_bytes += bytes.len();
    if *payload_bytes > MAX_DOCUMENT_PAYLOAD_BYTES {
        return Err(import_too_large(
            params,
            format!("more than {MAX_DOCUMENT_PAYLOAD_BYTES} bytes of payload by operation {operation_id}, record {position}"),
        ));
    }
    let observed_at_us = integer_of(params, &what, object, "observed_at_us")?;
    let recorded_at_us = integer_of(params, &what, object, "recorded_at_us")?;
    let supersedes_sequence = opt_integer_of(params, &what, object, "supersedes_sequence")?;
    if supersedes_sequence.is_some_and(|earlier| earlier < 1 || earlier >= sequence) {
        return Err(integrity(
            params,
            operation_id,
            position,
            "supersedes_sequence must name an earlier record",
        ));
    }
    let payload_digest = text_of(params, &what, object, "payload_digest")?;
    let [stated, unstated] = record_digests(payload, observed_at_us).map_err(encode_error)?;
    if payload_digest != stated && payload_digest != unstated {
        return Err(integrity(
            params,
            operation_id,
            position,
            "payload_digest is not the digest operation.record computes from its payload and observed time",
        ));
    }
    // operation.record stores the time of the call as both times when the item states none.
    if payload_digest != stated && observed_at_us != recorded_at_us {
        return Err(integrity(
            params,
            operation_id,
            position,
            "its digest is over no stated observed time, so it was observed when it was recorded, and its observed_at_us is not its recorded_at_us",
        ));
    }
    Ok(ImportedRecord {
        sequence,
        kind,
        caller_key,
        bytes,
        payload_digest,
        observed_at_us,
        recorded_at_us,
        supersedes_sequence,
        recorded_by: opt_text_of(params, &what, object, "recorded_by")?,
    })
}

/// Reads a records document and checks everything that needs no store: its keys, each
/// record's sequence, digest and earlier record, and the bound.
fn parse_document(
    params: &Params,
    document: &Map<String, Value>,
) -> Result<Vec<ImportedOperation>, RuntimeError> {
    known_keys(params, "document", document, DOCUMENT_KEYS)?;
    match document.get("format") {
        Some(Value::String(format)) if format == RECORDS_FORMAT => {}
        Some(Value::String(format)) => {
            return Err(invalid_document(
                params,
                format!("format {format:?} is not one this build reads; it reads {RECORDS_FORMAT}"),
            ))
        }
        _ => {
            return Err(invalid_document(
                params,
                format!("document.format must be {RECORDS_FORMAT:?}"),
            ))
        }
    }
    let Some(Value::Array(entries)) = document.get("operations") else {
        return Err(invalid_document(
            params,
            "document.operations must be an array",
        ));
    };
    // Counted before any record is read, so an oversized document costs no digest.
    if entries.len() > MAX_DOCUMENT_OPERATIONS {
        return Err(import_too_large(
            params,
            format!("{} operations", entries.len()),
        ));
    }
    let records: usize = entries
        .iter()
        .filter_map(|entry| entry.get("records").and_then(Value::as_array))
        .map(Vec::len)
        .sum();
    if records > MAX_DOCUMENT_RECORDS {
        return Err(import_too_large(params, format!("{records} records")));
    }
    let mut operations: Vec<ImportedOperation> = Vec::with_capacity(entries.len());
    let mut ids = BTreeSet::new();
    let mut payload_bytes = 0usize;
    for (index, entry) in entries.iter().enumerate() {
        let what = format!("operations[{index}]");
        let object = object_of(params, &what, entry)?;
        known_keys(params, &what, object, OPERATION_KEYS)?;
        let operation_id = text_of(params, &what, object, "operation_id")?;
        if !ids.insert(operation_id.clone()) {
            return Err(invalid_document(
                params,
                format!("operation {operation_id} is given twice"),
            ));
        }
        let Some(Value::Array(items)) = object.get("records") else {
            return Err(invalid_document(
                params,
                format!("{what}.records must be an array"),
            ));
        };
        let mut keys = BTreeSet::new();
        let parsed = items
            .iter()
            .enumerate()
            .map(|(position, item)| {
                parse_record(
                    params,
                    &operation_id,
                    position,
                    item,
                    &mut keys,
                    &mut payload_bytes,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let definition = parse_definition(params, &what, object.get("definition"))?;
        let opened_unapproved = match object.get("opened_unapproved") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(flag)) if definition.is_some() => Some(*flag),
            Some(Value::Bool(_)) => {
                return Err(invalid_document(
                    params,
                    format!("{what}.opened_unapproved is given only on an operation of a type"),
                ))
            }
            Some(_) => {
                return Err(invalid_document(
                    params,
                    format!("{what}.opened_unapproved must be true, false or null"),
                ))
            }
        };
        let opened_as_of_us = opt_integer_of(params, &what, object, "opened_as_of_us")?;
        if opened_as_of_us.is_some() && definition.is_none() {
            return Err(invalid_document(
                params,
                format!("{what}.opened_as_of_us is given only on an operation of a type"),
            ));
        }
        operations.push(ImportedOperation {
            definition,
            opened_unapproved,
            opened_as_of_us,
            parent: opt_text_of(params, &what, object, "parent_operation_id")?,
            opened_by: text_of(params, &what, object, "opened_by")?,
            opened_at_us: integer_of(params, &what, object, "opened_at_us")?,
            recorded_at_us: opt_integer_of(params, &what, object, "recorded_at_us")?,
            records: parsed,
            operation_id,
        });
    }
    Ok(operations)
}

/// One record row as the records document carries it.
fn record_entry(operation_id: &str, row: &SqlRow) -> StorageResult<Value> {
    let bytes = col_bytes(row, "payload_bytes")?;
    let payload: Value = serde_json::from_slice(&bytes).map_err(|e| {
        corrupt(format!(
            "operation {operation_id}: a record payload is not JSON ({e})"
        ))
    })?;
    Ok(json!({
        "sequence": col_i64(row, "sequence")?,
        "kind": col_text(row, "kind")?,
        "caller_key": col_text(row, "caller_key")?,
        "payload": payload,
        "payload_digest": col_text(row, "payload_digest")?,
        "observed_at_us": col_i64(row, "observed_at_us")?,
        "recorded_at_us": col_i64(row, "recorded_at_us")?,
        "supersedes_sequence": col_opt_i64(row, "supersedes_sequence")?,
        "recorded_by": col_opt_text(row, "recorded_by")?,
    }))
}

fn instance_in_type_namespace(params: &Params, message: String) -> RuntimeError {
    params.refused(Refusal::new("instance_in_type_namespace", message))
}

impl OperationPack {
    /// operation.export_records (ADR-222 A10.5).
    pub(super) async fn export_records(
        &self,
        params: Params,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let ids = match params.opt_value("ids") {
            None => None,
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .map(|item| match item.as_str() {
                        Some(id) if !id.is_empty() => Ok(id.to_owned()),
                        _ => Err(params.invalid("ids must be an array of non-empty strings")),
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            Some(_) => return Err(params.invalid("ids must be an array of non-empty strings")),
        };
        let type_id = params.opt_str("type")?;
        if ids.is_some() && type_id.is_some() {
            return Err(params.invalid(
                "ids and type are not given together; name the operations by one of them",
            ));
        }
        let namespace = token.namespace().as_str().to_owned();
        let mut reader = self.runtime.sql().reader().await?;
        let mut rows = match (ids, type_id) {
            (Some(ids), _) => {
                let unique: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
                if unique.len() > MAX_DOCUMENT_OPERATIONS {
                    return Err(export_too_large(
                        &params,
                        format!("{} operations", unique.len()),
                    ));
                }
                let visible = token.visible_namespace_strs();
                let mut seen = BTreeSet::new();
                let mut rows = Vec::new();
                for id in ids {
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    let row = reader
                        .query_row(stmt(
                            include_str!("../sql/operation-get.sql"),
                            vec![text(&id)],
                        ))
                        .await?;
                    match row {
                        Some(row) if visible.contains(&col_text(&row, "namespace")?.as_str()) => {
                            rows.push(row)
                        }
                        _ => return Err(RuntimeError::NotFound(format!("operation {id}"))),
                    }
                }
                rows
            }
            (None, Some(type_id)) => {
                let published = reader
                    .query_row(stmt(
                        include_str!("../sql/definition-versions.sql"),
                        vec![text(&namespace), text(&type_id)],
                    ))
                    .await?;
                if published.is_some() {
                    return Err(instance_in_type_namespace(
                        &params,
                        format!("{type_id} is published in {namespace}, the namespace this call writes, and a namespace that publishes types holds no operation of them; export the operations from the namespace they are opened in"),
                    ));
                }
                reader
                    .query_all(stmt(
                        include_str!("../sql/operations-of-type.sql"),
                        vec![
                            text(&namespace),
                            text(&type_id),
                            SqlValue::Integer((MAX_DOCUMENT_OPERATIONS + 1) as i64),
                        ],
                    ))
                    .await?
            }
            (None, None) => {
                let publishes = reader
                    .query_row(stmt(
                        include_str!("../sql/definition-any.sql"),
                        vec![text(&namespace)],
                    ))
                    .await?;
                if publishes.is_some() {
                    return Err(instance_in_type_namespace(
                        &params,
                        format!("{namespace}, the namespace this call writes, publishes operation definitions; name its operations by ids or type"),
                    ));
                }
                reader
                    .query_all(stmt(
                        include_str!("../sql/operations-in-namespace.sql"),
                        vec![
                            text(&namespace),
                            SqlValue::Integer((MAX_DOCUMENT_OPERATIONS + 1) as i64),
                        ],
                    ))
                    .await?
            }
        };
        let mut keyed = Vec::with_capacity(rows.len());
        for row in rows.drain(..) {
            keyed.push((
                col_i64(&row, "opened_at_us")?,
                col_text(&row, "operation_id")?,
                row,
            ));
        }
        keyed.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        if keyed.len() > MAX_DOCUMENT_OPERATIONS {
            return Err(export_too_large(
                &params,
                format!("at least {} operations", keyed.len()),
            ));
        }

        // Stops at the first operation that takes the totals over a bound.
        let (mut records, mut payload_bytes) = (0usize, 0usize);
        for (_, operation_id, _) in &keyed {
            let Some(totals) = reader
                .query_row(stmt(
                    include_str!("../sql/record-totals.sql"),
                    vec![text(operation_id)],
                ))
                .await?
            else {
                continue;
            };
            records += usize::try_from(col_i64(&totals, "records")?).unwrap_or(usize::MAX);
            payload_bytes = payload_bytes.saturating_add(
                usize::try_from(col_i64(&totals, "payload_bytes")?).unwrap_or(usize::MAX),
            );
            if records > MAX_DOCUMENT_RECORDS || payload_bytes > MAX_DOCUMENT_PAYLOAD_BYTES {
                return Err(export_too_large(
                    &params,
                    format!("at least {records} records and {payload_bytes} bytes of payload"),
                ));
            }
        }

        let mut operations = Vec::with_capacity(keyed.len());
        for (opened_at_us, operation_id, row) in &keyed {
            let definition = match (
                col_opt_text(row, "definition_namespace")?,
                col_opt_text(row, "definition_id")?,
                col_opt_i64(row, "definition_version")?,
                col_opt_text(row, "definition_digest")?,
            ) {
                (Some(namespace), Some(id), Some(version), Some(digest)) => {
                    json!({"namespace": namespace, "id": id, "version": version, "digest": digest})
                }
                _ => Value::Null,
            };
            let held = reader
                .query_all(stmt(
                    include_str!("../sql/records-for-operation.sql"),
                    vec![text(operation_id)],
                ))
                .await?;
            let records = held
                .iter()
                .map(|record| record_entry(operation_id, record))
                .collect::<StorageResult<Vec<_>>>()?;
            let mut entry = json!({
                "operation_id": operation_id,
                "definition": definition,
                "parent_operation_id": col_opt_text(row, "parent_operation_id")?,
                "opened_by": col_text(row, "opened_by")?,
                "opened_at_us": opened_at_us,
                "recorded_at_us": col_opt_i64(row, "recorded_at_us")?,
                "records": records,
            });
            // Given only where the store holds it, so a document of operations opened with no
            // type, or opened before it was kept, reads as it did and imports into an earlier
            // build.
            if let Some(flag) = col_opt_i64(row, "opened_unapproved")? {
                entry["opened_unapproved"] = json!(flag != 0);
            }
            if let Some(at) = col_opt_i64(row, "opened_as_of_us")? {
                entry["opened_as_of_us"] = json!(at);
            }
            operations.push(entry);
        }
        Ok(json!({"format": RECORDS_FORMAT, "operations": operations}))
    }

    /// operation.import_records (ADR-222 A10.5). Writes nothing when it refuses.
    pub(super) async fn import_records(
        &self,
        params: Params,
        token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let document = params.object("document")?;
        let operations = parse_document(&params, &document)?;
        let namespace = token.namespace().as_str().to_owned();
        let visible: BTreeSet<String> = token
            .visible_namespace_strs()
            .into_iter()
            .map(str::to_owned)
            .collect();
        // A typing record pins the version it names as an operation opened with a type pins its
        // type, and is checked as operation.record checks the item, against the namespace this
        // call writes (ADR-222 A27.5, A27.6): it is the only typing of an operation opened with no
        // type, which is checked before anything else of the document.
        let mut typed: Vec<(&str, PinnedDefinition)> = Vec::new();
        for operation in &operations {
            let mut typings = operation
                .records
                .iter()
                .filter(|record| record.kind == "typing");
            let Some(record) = typings.next() else {
                continue;
            };
            let other = if operation.definition.is_some() {
                Some("was opened with a type")
            } else if typings.next().is_some() {
                Some("holds another typing record")
            } else {
                None
            };
            if let Some(other) = other {
                return Err(params.refused(Refusal::new(
                    "operation_typed",
                    format!(
                        "operation {} holds a typing record and {other}; an operation is typed once",
                        operation.operation_id
                    ),
                )));
            }
            let payload: Payload = serde_json::from_slice(&record.bytes).map_err(|e| {
                RuntimeError::Internal(format!(
                    "operation {}: typing record: {e}",
                    operation.operation_id
                ))
            })?;
            let Payload::Typing {
                namespace: type_namespace,
                type_id,
                version,
                digest,
            } = payload
            else {
                return Err(RuntimeError::Internal(format!(
                    "operation {}: a typing record holds a {} payload",
                    operation.operation_id,
                    payload.kind()
                )));
            };
            typed.push((
                operation.operation_id.as_str(),
                PinnedDefinition {
                    namespace: type_namespace,
                    id: type_id,
                    version,
                    digest,
                },
            ));
        }
        let mut reader = self.runtime.sql().reader().await?;
        // A namespace that publishes types holds no operation, typed or not (ADR-222 A10.5,
        // Amendment 19).
        let publishes = reader
            .query_row(stmt(
                include_str!("../sql/definition-any.sql"),
                vec![text(&namespace)],
            ))
            .await?
            .is_some();
        if publishes {
            if let Some(untyped) = operations
                .iter()
                .find(|operation| operation.definition.is_none())
            {
                return Err(instance_in_type_namespace(
                    &params,
                    format!("operation {} has no type, and {namespace}, the namespace this call writes, publishes operation definitions; import it into a namespace that publishes no types", untyped.operation_id),
                ));
            }
        }
        // Each operation pins at most one version, its opened type or its typing record, and the
        // pins are checked in document order (ADR-222 A27.6).
        let mut typings = typed.iter().peekable();
        let pins = operations
            .iter()
            .filter_map(|operation| match &operation.definition {
                Some(pinned) => Some((operation.operation_id.as_str(), pinned)),
                None => typings
                    .next_if(|(operation_id, _)| *operation_id == operation.operation_id)
                    .map(|(operation_id, pinned)| (*operation_id, pinned)),
            });
        for (operation_id, pinned) in pins {
            let name = format!("{} v{}", pinned.id, pinned.version);
            if pinned.namespace == namespace {
                return Err(instance_in_type_namespace(
                    &params,
                    format!("operation {operation_id} pins {name}, published in {namespace}, the namespace this call writes; import it into a namespace that publishes no types"),
                ));
            }
            if publishes {
                return Err(instance_in_type_namespace(
                    &params,
                    format!("operation {operation_id} pins {name}, published in {}, and {namespace}, the namespace this call writes, publishes operation definitions; import it into a namespace that publishes no types", pinned.namespace),
                ));
            }
            let held = if visible.contains(pinned.namespace.as_str()) {
                reader
                    .query_row(stmt(
                        include_str!("../sql/definition-get.sql"),
                        vec![
                            text(&pinned.namespace),
                            text(&pinned.id),
                            SqlValue::Integer(pinned.version),
                        ],
                    ))
                    .await?
            } else {
                None
            };
            let held = match held {
                Some(row) if col_text(&row, "kind")? == "operation_type" => row,
                _ => {
                    return Err(params.refused(Refusal::new(
                        "definition_missing",
                        format!("operation {operation_id} pins the operation type {name} of {}, which no namespace this call reads publishes; define it first", pinned.namespace),
                    )))
                }
            };
            let held_digest = col_text(&held, "digest")?;
            if held_digest != pinned.digest {
                return Err(params.refused(Refusal::new(
                    "definition_mismatch",
                    format!("operation {operation_id} pins {name} of {} at {}, and the store publishes it at {held_digest}", pinned.namespace, pinned.digest),
                )));
            }
        }
        drop(reader);
        // The version a typing record names must be approved in the namespace this call writes,
        // as operation.record requires of the item (ADR-222 A27.1).
        for (operation_id, pinned) in &typed {
            let contract = self
                .published_contract(
                    &params,
                    token,
                    &pinned.id,
                    pinned.version,
                    Some(&pinned.namespace),
                    &namespace,
                )
                .await?;
            if contract["approved"] != json!(true) {
                return Err(params.refused(Refusal::new(
                    "type_not_approved",
                    format!(
                        "operation {operation_id} is typed by {} v{} of {}, which is not approved in {namespace}: each of its parts needs an approval that counts there (operation.contract)",
                        pinned.id, pinned.version, pinned.namespace
                    ),
                )));
            }
        }
        // An operation that says an approval stood behind the version it was opened on is taken
        // only where that version is approved, as operation.open reads it: a claim of false the
        // store this call writes cannot show is refused, and true or none is taken as written.
        let mut approved: BTreeSet<(&str, &str, i64)> = BTreeSet::new();
        for operation in &operations {
            let (Some(pinned), Some(false)) = (&operation.definition, operation.opened_unapproved)
            else {
                continue;
            };
            let key = (
                pinned.namespace.as_str(),
                pinned.id.as_str(),
                pinned.version,
            );
            if approved.contains(&key) {
                continue;
            }
            let states = self
                .version_states(&params, token, &pinned.id, &pinned.namespace, &namespace)
                .await?;
            let index = super::in_force::state_index(&states, &pinned.id, pinned.version)?;
            if !states[index].approved {
                return Err(params.refused(Refusal::new(
                    "opened_unapproved_unproven",
                    format!(
                        "operation {} says an approval stood behind {} v{} of {} when it was opened, and that version is not approved in {namespace} (operation.contract); give opened_unapproved true, or import it after the version is approved there",
                        operation.operation_id, pinned.id, pinned.version, pinned.namespace
                    ),
                )));
            }
            approved.insert(key);
        }

        let verb = params.verb.clone();
        let ids: Vec<String> = operations
            .iter()
            .map(|operation| operation.operation_id.clone())
            .collect();
        let records: usize = operations
            .iter()
            .map(|operation| operation.records.len())
            .sum();
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let get = |id: &str| stmt(include_str!("../sql/operation-get.sql"), vec![text(id)]);
                // Check every global id before the first insert. A hidden collision returns
                // the same NotFound as export, without committing an earlier imported row.
                // Global identity stays unique; a genuinely new id can still be imported.
                for operation in &operations {
                    let id = operation.operation_id.as_str();
                    if let Some(row) = writer.query_row(get(id)).await? {
                        if !visible.contains(&col_text(&row, "namespace")?) {
                            return Ok(Box::new(ImportOutcome::NotFound(id.to_owned()))
                                as Box<dyn std::any::Any + Send>);
                        }
                        return Err(refuse(
                            &verb,
                            Refusal::new(
                                "operation_present",
                                format!("operation {id} is already in the store"),
                            ),
                        ));
                    }
                }
                let mut written: BTreeSet<&str> = BTreeSet::new();
                for operation in &operations {
                    let id = operation.operation_id.as_str();
                    if let Some(parent) = &operation.parent {
                        let present = written.contains(parent.as_str())
                            || match writer.query_row(get(parent)).await? {
                                Some(row) => col_text(&row, "namespace")? == namespace,
                                None => false,
                            };
                        if !present {
                            return Err(refuse(
                                &verb,
                                Refusal::new(
                                    "unknown_parent",
                                    format!("operation {id} has the parent {parent}, which is neither earlier in the document nor an operation of {namespace}"),
                                ),
                            ));
                        }
                    }
                    let (def_ns, def_id, def_version, def_digest) = match &operation.definition {
                        Some(pinned) => (
                            text(&pinned.namespace),
                            text(&pinned.id),
                            SqlValue::Integer(pinned.version),
                            text(&pinned.digest),
                        ),
                        None => (
                            SqlValue::Null,
                            SqlValue::Null,
                            SqlValue::Null,
                            SqlValue::Null,
                        ),
                    };
                    writer
                        .execute(stmt(
                            include_str!("../sql/operation-insert.sql"),
                            vec![
                                text(id),
                                text(&namespace),
                                def_ns,
                                def_id,
                                def_version,
                                def_digest,
                                SqlValue::from_opt_text(operation.parent.as_deref()),
                                text(&operation.opened_by),
                                SqlValue::Integer(operation.opened_at_us),
                                SqlValue::from_opt_i64(operation.recorded_at_us),
                                SqlValue::from_opt_i64(operation.opened_unapproved.map(i64::from)),
                                SqlValue::from_opt_i64(operation.opened_as_of_us),
                            ],
                        ))
                        .await?;
                    for record in &operation.records {
                        writer
                            .execute(stmt(
                                include_str!("../sql/record-import.sql"),
                                vec![
                                    text(id),
                                    SqlValue::Integer(record.sequence),
                                    text(&namespace),
                                    text(&record.kind),
                                    text(&record.caller_key),
                                    text(&record.payload_digest),
                                    SqlValue::Blob(record.bytes.clone()),
                                    SqlValue::Integer(record.observed_at_us),
                                    SqlValue::Integer(record.recorded_at_us),
                                    SqlValue::from_opt_i64(record.supersedes_sequence),
                                ],
                            ))
                            .await?;
                        if let Some(recorded_by) = &record.recorded_by {
                            writer
                                .execute(stmt(
                                    include_str!("../sql/record-actor-insert.sql"),
                                    vec![
                                        text(id),
                                        SqlValue::Integer(record.sequence),
                                        text(&namespace),
                                        text(recorded_by),
                                    ],
                                ))
                                .await?;
                        }
                    }
                    written.insert(id);
                }
                Ok(Box::new(ImportOutcome::Written) as Box<dyn std::any::Any + Send>)
            })
        });
        let out = self.run_unit(op).await?;
        match *out.downcast::<ImportOutcome>().map_err(|_| {
            RuntimeError::Internal(format!("{}: invalid transaction outcome", params.verb))
        })? {
            ImportOutcome::Written => Ok(json!({"operations": ids, "records": records})),
            ImportOutcome::NotFound(id) => Err(RuntimeError::NotFound(format!("operation {id}"))),
        }
    }
}
