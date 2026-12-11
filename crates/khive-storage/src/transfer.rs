//! Backend-neutral preservation-mode NDJSON transfer format and parity reporting
//! for the six core tables (ADR-228 R11).
//!
//! Every row of the six core tables (`entities`, `entity_keys`, `entity_aliases`,
//! `graph_edges`, `notes`, `events` with their `event_observations`) is represented
//! as one JSON object per line terminated by `\n`, tagged by `"kind"`:
//! `"entity"`, `"key"`, `"alias"`, `"edge"`, `"note"`, or `"event"`.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::StorageCapability;
use crate::error::StorageError;
use crate::types::StorageResult;

/// Operation name reported on NDJSON export failures.
pub const EXPORT_NDJSON_OP: &str = "export_ndjson";
/// Operation name reported on NDJSON import failures.
pub const IMPORT_NDJSON_OP: &str = "import_ndjson";
/// Operation name reported on parity report failures.
pub const PARITY_REPORT_OP: &str = "parity_report";

/// Counts of records loaded by an NDJSON import.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferSummary {
    pub entities: u64,
    pub keys: u64,
    pub aliases: u64,
    pub edges: u64,
    pub notes: u64,
    pub events: u64,
    pub event_observations: u64,
}

/// One line of the preservation-mode NDJSON transfer stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferRecord {
    Entity(EntityRecord),
    Key(KeyRecord),
    Alias(AliasRecord),
    Edge(EdgeRecord),
    Note(NoteRecord),
    Event(EventRecord),
}

/// Serialized row from `entities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityRecord {
    pub id: String,
    pub namespace: String,
    pub entity_kind: String,
    pub entity_type: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub properties: Option<Value>,
    pub tags: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub version: i64,
    pub deleted_at: Option<i64>,
    pub merged_into: Option<String>,
    pub merge_event_id: Option<String>,
    pub content_ref: Option<String>,
}

/// Serialized row from `entity_keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyRecord {
    pub namespace: String,
    pub entity_kind: String,
    pub key: String,
    pub entity_id: String,
    pub created_at: i64,
    pub released_at: Option<i64>,
}

/// Serialized row from `entity_aliases`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliasRecord {
    pub namespace: String,
    pub entity_id: String,
    pub alias: String,
    pub origin: String,
    pub created_at: i64,
}

/// Serialized row from `graph_edges`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeRecord {
    pub namespace: String,
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub relation: String,
    pub weight: f64,
    pub created_at: i64,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
    pub metadata: Option<Value>,
    pub target_backend: Option<String>,
}

/// Serialized row from `notes`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteRecord {
    pub id: String,
    pub namespace: String,
    pub note_kind: String,
    pub status: String,
    pub name: Option<String>,
    pub content: String,
    pub salience: Option<f64>,
    pub decay_factor: Option<f64>,
    pub expires_at: Option<i64>,
    pub properties: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
    pub key: Option<String>,
    pub version: i64,
    pub strict_due_key: Option<String>,
    pub due_source: Option<String>,
}

/// Serialized observation row attached to an [`EventRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventObservationRecord {
    pub entity_id: String,
    pub referent_kind: String,
    pub role: String,
    pub position: i64,
}

/// Serialized row from `events` with its embedded `event_observations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventRecord {
    pub id: String,
    pub namespace: String,
    pub verb: String,
    pub substrate: String,
    pub actor: String,
    pub event_kind: String,
    pub outcome: String,
    pub payload: Value,
    pub payload_schema_version: i64,
    pub profile_state_version: Option<i64>,
    pub duration_us: i64,
    pub target_id: Option<String>,
    pub session_id: Option<String>,
    pub aggregate_kind: Option<String>,
    pub aggregate_id: Option<String>,
    pub created_at: i64,
    pub op_index: Option<i64>,
    pub ref_resolution: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observations: Vec<EventObservationRecord>,
}

/// Validated, partitioned records parsed from an NDJSON transfer stream.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedTransfer {
    pub entities: Vec<EntityRecord>,
    pub keys: Vec<KeyRecord>,
    pub aliases: Vec<AliasRecord>,
    pub edges: Vec<EdgeRecord>,
    pub notes: Vec<(NoteRecord, Option<Vec<u8>>)>,
    pub events: Vec<EventRecord>,
}

/// One of the six core tables covered by the preservation-mode NDJSON format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferTable {
    Entities,
    EntityKeys,
    EntityAliases,
    GraphEdges,
    Notes,
    Events,
}

impl TransferTable {
    /// All six core tables in canonical transfer order.
    pub const ALL: [Self; 6] = [
        Self::Entities,
        Self::EntityKeys,
        Self::EntityAliases,
        Self::GraphEdges,
        Self::Notes,
        Self::Events,
    ];

    /// Canonical SQL table name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Entities => "entities",
            Self::EntityKeys => "entity_keys",
            Self::EntityAliases => "entity_aliases",
            Self::GraphEdges => "graph_edges",
            Self::Notes => "notes",
            Self::Events => "events",
        }
    }
}

/// Row count and canonical content hash for one `(namespace, table)` partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableParity {
    pub row_count: u64,
    /// Lowercase hex BLAKE3 digest over the canonical NDJSON line of each row
    /// in defined order, each terminated by `\n`.
    pub content_hash: String,
}

/// Per-namespace, per-table row counts and canonical content hashes across
/// the six core tables, independent of storage backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityReport {
    pub namespaces: BTreeMap<String, BTreeMap<TransferTable, TableParity>>,
}

impl ParityReport {
    /// Look up the parity entry for one `(namespace, table)` pair.
    pub fn table(&self, namespace: &str, table: TransferTable) -> Option<&TableParity> {
        self.namespaces.get(namespace)?.get(&table)
    }

    /// Return every `(namespace, table)` pair where `self` and `other` differ,
    /// ordered by namespace and then table.
    pub fn differences(&self, other: &Self) -> Vec<(String, TransferTable)> {
        let namespaces: BTreeSet<&str> = self
            .namespaces
            .keys()
            .chain(other.namespaces.keys())
            .map(String::as_str)
            .collect();
        let mut diffs = Vec::new();
        for ns in namespaces {
            for table in TransferTable::ALL {
                if self.table(ns, table) != other.table(ns, table) {
                    diffs.push((ns.to_owned(), table));
                }
            }
        }
        diffs
    }
}

/// Preservation-mode NDJSON transfer and parity reporting over the six core tables.
#[async_trait]
pub trait TransferStore: Send + Sync {
    /// Export every entity, key, alias, edge, note, and event (with observations)
    /// as deterministic newline-delimited JSON.
    async fn export_ndjson(&self) -> StorageResult<String>;

    /// Import an NDJSON stream produced by [`Self::export_ndjson`] into an empty
    /// store atomically. Refuses a non-empty store before inserting any row.
    async fn import_ndjson(&self, ndjson: &str) -> StorageResult<TransferSummary>;

    /// Compute the per-namespace, per-table parity report over the six core tables.
    async fn parity_report(&self) -> StorageResult<ParityReport> {
        let ndjson = self.export_ndjson().await?;
        parity_report_from_ndjson(&ndjson)
    }
}

/// Compute a backend-neutral [`ParityReport`] for any store implementing [`TransferStore`].
pub async fn parity_report<S: TransferStore + ?Sized>(store: &S) -> StorageResult<ParityReport> {
    store.parity_report().await
}

/// Encode raw bytes as lowercase hexadecimal.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Decode an even-length hexadecimal string into raw bytes.
pub fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    let (pairs, remainder) = text.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("hex string must have even length".to_owned());
    }
    let mut out = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("invalid hex byte 0x{byte:02x}")),
    }
}

fn invalid_input(operation: &'static str, message: impl Into<String>) -> StorageError {
    StorageError::InvalidInput {
        capability: StorageCapability::Sql,
        operation: operation.into(),
        message: message.into(),
    }
}

/// Serialize one [`TransferRecord`] to its canonical single-line JSON representation
/// (without trailing newline).
pub fn serialize_record_line(record: &TransferRecord) -> StorageResult<String> {
    serde_json::to_string(record).map_err(|error| {
        StorageError::driver(
            StorageCapability::Sql,
            EXPORT_NDJSON_OP,
            std::io::Error::new(std::io::ErrorKind::InvalidData, error),
        )
    })
}

/// Append one canonical NDJSON line terminated by `\n` to `out`.
pub fn push_record_line(out: &mut String, record: &TransferRecord) -> StorageResult<()> {
    let line = serialize_record_line(record)?;
    out.push_str(&line);
    out.push('\n');
    Ok(())
}

/// Parse and validate a complete preservation-mode NDJSON stream before any write.
pub fn parse_ndjson(ndjson: &str) -> StorageResult<ParsedTransfer> {
    parse_ndjson_for(ndjson, IMPORT_NDJSON_OP)
}

fn parse_ndjson_for(ndjson: &str, operation: &'static str) -> StorageResult<ParsedTransfer> {
    let mut parsed = ParsedTransfer::default();
    for (idx, line) in ndjson.lines().enumerate() {
        let line_no = idx + 1;
        let record: TransferRecord = serde_json::from_str(line)
            .map_err(|error| invalid_input(operation, format!("line {line_no}: {error}")))?;
        match record {
            TransferRecord::Entity(entity) => {
                if entity.version < 1 {
                    return Err(invalid_input(
                        operation,
                        format!(
                            "line {line_no}: entity {} version must be >= 1, got {}",
                            entity.id, entity.version
                        ),
                    ));
                }
                parsed.entities.push(entity);
            }
            TransferRecord::Key(key) => parsed.keys.push(key),
            TransferRecord::Alias(alias) => parsed.aliases.push(alias),
            TransferRecord::Edge(edge) => parsed.edges.push(edge),
            TransferRecord::Note(note) => {
                let due_bytes = note
                    .strict_due_key
                    .as_deref()
                    .map(decode_hex)
                    .transpose()
                    .map_err(|error| {
                        invalid_input(
                            operation,
                            format!("line {line_no}: invalid strict_due_key: {error}"),
                        )
                    })?;
                parsed.notes.push((note, due_bytes));
            }
            TransferRecord::Event(event) => parsed.events.push(event),
        }
    }
    Ok(parsed)
}

/// Compute a [`ParityReport`] from an NDJSON stream by canonicalizing each table's
/// rows within each namespace in defined order and hashing their canonical NDJSON lines.
pub fn parity_report_from_ndjson(ndjson: &str) -> StorageResult<ParityReport> {
    let parsed = parse_ndjson_for(ndjson, PARITY_REPORT_OP)?;
    parity_report_from_parsed(&parsed)
}

/// Compute a [`ParityReport`] from an already-parsed transfer payload.
///
/// Each `(namespace, table)` partition is sorted into its canonical transfer order:
/// - `entities`: `id ASC`
/// - `entity_keys`: `(entity_id, entity_kind, key) ASC`
/// - `entity_aliases`: `(entity_id, alias) ASC`
/// - `graph_edges`: `id ASC`
/// - `notes`: `id ASC`
/// - `events`: `(created_at, id) ASC`, with `observations` sorted by `(role, position) ASC`
pub fn parity_report_from_parsed(parsed: &ParsedTransfer) -> StorageResult<ParityReport> {
    let mut all_namespaces: BTreeSet<&str> = BTreeSet::new();
    let mut entities_by_ns: BTreeMap<&str, Vec<&EntityRecord>> = BTreeMap::new();
    let mut keys_by_ns: BTreeMap<&str, Vec<&KeyRecord>> = BTreeMap::new();
    let mut aliases_by_ns: BTreeMap<&str, Vec<&AliasRecord>> = BTreeMap::new();
    let mut edges_by_ns: BTreeMap<&str, Vec<&EdgeRecord>> = BTreeMap::new();
    let mut notes_by_ns: BTreeMap<&str, Vec<&NoteRecord>> = BTreeMap::new();
    let mut events_by_ns: BTreeMap<&str, Vec<&EventRecord>> = BTreeMap::new();

    for entity in &parsed.entities {
        all_namespaces.insert(entity.namespace.as_str());
        entities_by_ns
            .entry(entity.namespace.as_str())
            .or_default()
            .push(entity);
    }
    for key in &parsed.keys {
        all_namespaces.insert(key.namespace.as_str());
        keys_by_ns
            .entry(key.namespace.as_str())
            .or_default()
            .push(key);
    }
    for alias in &parsed.aliases {
        all_namespaces.insert(alias.namespace.as_str());
        aliases_by_ns
            .entry(alias.namespace.as_str())
            .or_default()
            .push(alias);
    }
    for edge in &parsed.edges {
        all_namespaces.insert(edge.namespace.as_str());
        edges_by_ns
            .entry(edge.namespace.as_str())
            .or_default()
            .push(edge);
    }
    for (note, _) in &parsed.notes {
        all_namespaces.insert(note.namespace.as_str());
        notes_by_ns
            .entry(note.namespace.as_str())
            .or_default()
            .push(note);
    }
    for event in &parsed.events {
        all_namespaces.insert(event.namespace.as_str());
        events_by_ns
            .entry(event.namespace.as_str())
            .or_default()
            .push(event);
    }

    let empty_hash = blake3::Hasher::new().finalize().to_hex().to_string();
    let mut namespaces = BTreeMap::new();

    for ns in all_namespaces {
        let mut tables = BTreeMap::new();

        // 1. Entities: ORDER BY id ASC
        let entities_parity = if let Some(mut rows) = entities_by_ns.remove(ns) {
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            hash_records(
                rows.into_iter()
                    .map(|row| TransferRecord::Entity(row.clone())),
            )?
        } else {
            TableParity {
                row_count: 0,
                content_hash: empty_hash.clone(),
            }
        };
        tables.insert(TransferTable::Entities, entities_parity);

        // 2. Entity keys: ORDER BY namespace ASC, entity_id ASC, kind ASC, key ASC
        let keys_parity = if let Some(mut rows) = keys_by_ns.remove(ns) {
            rows.sort_by(|a, b| {
                a.entity_id
                    .cmp(&b.entity_id)
                    .then_with(|| a.entity_kind.cmp(&b.entity_kind))
                    .then_with(|| a.key.cmp(&b.key))
            });
            hash_records(rows.into_iter().map(|row| TransferRecord::Key(row.clone())))?
        } else {
            TableParity {
                row_count: 0,
                content_hash: empty_hash.clone(),
            }
        };
        tables.insert(TransferTable::EntityKeys, keys_parity);

        // 3. Entity aliases: ORDER BY namespace ASC, entity_id ASC, alias ASC
        let aliases_parity = if let Some(mut rows) = aliases_by_ns.remove(ns) {
            rows.sort_by(|a, b| {
                a.entity_id
                    .cmp(&b.entity_id)
                    .then_with(|| a.alias.cmp(&b.alias))
            });
            hash_records(
                rows.into_iter()
                    .map(|row| TransferRecord::Alias(row.clone())),
            )?
        } else {
            TableParity {
                row_count: 0,
                content_hash: empty_hash.clone(),
            }
        };
        tables.insert(TransferTable::EntityAliases, aliases_parity);

        // 4. Graph edges: ORDER BY namespace ASC, id ASC
        let edges_parity = if let Some(mut rows) = edges_by_ns.remove(ns) {
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            hash_records(
                rows.into_iter()
                    .map(|row| TransferRecord::Edge(row.clone())),
            )?
        } else {
            TableParity {
                row_count: 0,
                content_hash: empty_hash.clone(),
            }
        };
        tables.insert(TransferTable::GraphEdges, edges_parity);

        // 5. Notes: ORDER BY id ASC
        let notes_parity = if let Some(mut rows) = notes_by_ns.remove(ns) {
            rows.sort_by(|a, b| a.id.cmp(&b.id));
            hash_records(
                rows.into_iter()
                    .map(|row| TransferRecord::Note(row.clone())),
            )?
        } else {
            TableParity {
                row_count: 0,
                content_hash: empty_hash.clone(),
            }
        };
        tables.insert(TransferTable::Notes, notes_parity);

        // 6. Events: ORDER BY created_at ASC, id ASC (observations by role ASC, position ASC)
        let events_parity = if let Some(mut rows) = events_by_ns.remove(ns) {
            rows.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            hash_records(rows.into_iter().map(|row| {
                let mut event = row.clone();
                event.observations.sort_by(|a, b| {
                    a.role
                        .cmp(&b.role)
                        .then_with(|| a.position.cmp(&b.position))
                });
                TransferRecord::Event(event)
            }))?
        } else {
            TableParity {
                row_count: 0,
                content_hash: empty_hash.clone(),
            }
        };
        tables.insert(TransferTable::Events, events_parity);

        namespaces.insert(ns.to_owned(), tables);
    }

    Ok(ParityReport { namespaces })
}

fn hash_records(records: impl Iterator<Item = TransferRecord>) -> StorageResult<TableParity> {
    let mut hasher = blake3::Hasher::new();
    let mut row_count = 0u64;
    for record in records {
        let line = serialize_record_line(&record)?;
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
        row_count += 1;
    }
    Ok(TableParity {
        row_count,
        content_hash: hasher.finalize().to_hex().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_codec_round_trips_and_rejects_bad_input() {
        let bytes = [0x00, 0x0f, 0x80, 0xa5, 0xff];
        let encoded = encode_hex(&bytes);
        assert_eq!(encoded, "000f80a5ff");
        assert_eq!(decode_hex(&encoded).unwrap(), bytes);
        assert!(decode_hex("abc").is_err());
        assert!(decode_hex("zz").is_err());
    }

    #[test]
    fn each_record_serializes_with_a_unique_kind_tag() {
        let samples = sample_records();
        let mut ndjson = String::new();
        for record in &samples {
            push_record_line(&mut ndjson, record).unwrap();
        }
        let expected_kinds = ["entity", "key", "alias", "edge", "note", "event"];
        for (line, expected_kind) in ndjson.lines().zip(expected_kinds) {
            let value: Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["kind"], expected_kind);
        }
        let parsed = parse_ndjson(&ndjson).unwrap();
        assert_eq!(parsed.entities.len(), 1);
        assert_eq!(parsed.keys.len(), 1);
        assert_eq!(parsed.aliases.len(), 1);
        assert_eq!(parsed.edges.len(), 1);
        assert_eq!(parsed.notes.len(), 1);
        assert_eq!(parsed.events.len(), 1);
        assert_eq!(parsed.events[0].observations.len(), 1);
    }

    #[test]
    fn wire_format_matches_frozen_sample_byte_for_byte() {
        // Exact wire format emitted by the original Postgres exporter for a
        // representative 6-record document covering every table and tag.
        const EXPECTED_NDJSON: &str = concat!(
            r#"{"kind":"entity","id":"e1","namespace":"ns","entity_kind":"concept","entity_type":"term","name":"Alpha","description":null,"properties":{"a":1},"tags":["t"],"created_at":1,"updated_at":2,"version":3,"deleted_at":null,"merged_into":null,"merge_event_id":null,"content_ref":null}"#,
            "\n",
            r#"{"kind":"key","namespace":"ns","entity_kind":"concept","key":"k1","entity_id":"e1","created_at":1,"released_at":null}"#,
            "\n",
            r#"{"kind":"alias","namespace":"ns","entity_id":"e1","alias":"A","origin":"caller","created_at":1}"#,
            "\n",
            r#"{"kind":"edge","namespace":"ns","id":"g1","source_id":"e1","target_id":"e2","relation":"supports","weight":0.75,"created_at":1,"updated_at":2,"deleted_at":null,"metadata":null,"target_backend":null}"#,
            "\n",
            r#"{"kind":"note","id":"n1","namespace":"ns","note_kind":"observation","status":"active","name":null,"content":"hello","salience":0.5,"decay_factor":null,"expires_at":null,"properties":null,"created_at":1,"updated_at":2,"deleted_at":null,"key":"nk","version":2,"strict_due_key":"0001","due_source":null}"#,
            "\n",
            r#"{"kind":"event","id":"ev1","namespace":"ns","verb":"create","substrate":"entity","actor":"actor","event_kind":"entity_created","outcome":"success","payload":{"ok":true},"payload_schema_version":1,"profile_state_version":null,"duration_us":10,"target_id":"e1","session_id":null,"aggregate_kind":null,"aggregate_id":null,"created_at":5,"op_index":0,"ref_resolution":"literal","observations":[{"entity_id":"e1","referent_kind":"entity","role":"target","position":0}]}"#,
            "\n",
        );

        let mut actual = String::new();
        for record in &sample_records() {
            push_record_line(&mut actual, record).unwrap();
        }
        assert_eq!(actual, EXPECTED_NDJSON);

        // Round-tripping through parse_ndjson and re-serializing preserves every byte.
        let parsed = parse_ndjson(&actual).unwrap();
        let mut reserialized = String::new();
        for entity in parsed.entities {
            push_record_line(&mut reserialized, &TransferRecord::Entity(entity)).unwrap();
        }
        for key in parsed.keys {
            push_record_line(&mut reserialized, &TransferRecord::Key(key)).unwrap();
        }
        for alias in parsed.aliases {
            push_record_line(&mut reserialized, &TransferRecord::Alias(alias)).unwrap();
        }
        for edge in parsed.edges {
            push_record_line(&mut reserialized, &TransferRecord::Edge(edge)).unwrap();
        }
        for (note, _) in parsed.notes {
            push_record_line(&mut reserialized, &TransferRecord::Note(note)).unwrap();
        }
        for event in parsed.events {
            push_record_line(&mut reserialized, &TransferRecord::Event(event)).unwrap();
        }
        assert_eq!(reserialized, EXPECTED_NDJSON);
    }

    #[test]
    fn wire_format_matches_postgres_round_trip_sample_byte_for_byte() {
        // Frozen 12-line sample mirroring the Postgres round-trip test fixture
        // (live v4 entity with nested properties and content_ref, soft-deleted v2
        // entity, live + released keys, caller + rename aliases, live + deleted
        // edges with metadata and target_backend, live + deleted notes with
        // strict_due_key and due_source, events with observations and attribution).
        const EXPECTED: &str = concat!(
            r#"{"kind":"entity","id":"00000000-0000-4000-8000-000000000001","namespace":"ns","entity_kind":"concept","entity_type":"term","name":"Alpha v3","description":"live entity","properties":{"flag":true,"nested":{"x":1}},"tags":["tag-a","tag-b"],"created_at":100,"updated_at":250,"version":4,"deleted_at":null,"merged_into":null,"merge_event_id":null,"content_ref":"sha256:abc"}"#,
            "\n",
            r#"{"kind":"entity","id":"00000000-0000-4000-8000-000000000002","namespace":"ns","entity_kind":"concept","entity_type":null,"name":"Gone","description":null,"properties":null,"tags":[],"created_at":10,"updated_at":20,"version":2,"deleted_at":300,"merged_into":null,"merge_event_id":null,"content_ref":null}"#,
            "\n",
            r#"{"kind":"key","namespace":"ns","entity_kind":"concept","key":"k-live","entity_id":"00000000-0000-4000-8000-000000000001","created_at":101,"released_at":null}"#,
            "\n",
            r#"{"kind":"key","namespace":"ns","entity_kind":"concept","key":"k-dead","entity_id":"00000000-0000-4000-8000-000000000002","created_at":11,"released_at":300}"#,
            "\n",
            r#"{"kind":"alias","namespace":"ns","entity_id":"00000000-0000-4000-8000-000000000001","alias":"Alpha","origin":"rename","created_at":201}"#,
            "\n",
            r#"{"kind":"alias","namespace":"ns","entity_id":"00000000-0000-4000-8000-000000000001","alias":"alpha","origin":"caller","created_at":102}"#,
            "\n",
            r#"{"kind":"edge","namespace":"ns","id":"00000000-0000-4000-8000-000000000011","source_id":"00000000-0000-4000-8000-000000000001","target_id":"00000000-0000-4000-8000-000000000021","relation":"supports","weight":0.625,"created_at":700,"updated_at":750,"deleted_at":null,"metadata":{"source":"graph"},"target_backend":"primary"}"#,
            "\n",
            r#"{"kind":"edge","namespace":"ns","id":"00000000-0000-4000-8000-000000000012","source_id":"00000000-0000-4000-8000-000000000002","target_id":"00000000-0000-4000-8000-000000000022","relation":"derived_from","weight":0.5,"created_at":700,"updated_at":700,"deleted_at":760,"metadata":null,"target_backend":null}"#,
            "\n",
            r#"{"kind":"note","id":"00000000-0000-4000-8000-000000000021","namespace":"ns","note_kind":"observation","status":"active","name":"Obs","content":"live note","salience":0.875,"decay_factor":0.25,"expires_at":9999,"properties":{"kind":"demo","next_attempt_at":"2026-12-11T12:30:00Z","reviewed":true},"created_at":500,"updated_at":520,"deleted_at":null,"key":"nk-1","version":2,"strict_due_key":"80000000693ab95800000000","due_source":"2026-12-11T12:30:00Z"}"#,
            "\n",
            r#"{"kind":"note","id":"00000000-0000-4000-8000-000000000022","namespace":"ns","note_kind":"observation","status":"active","name":null,"content":"deleted note","salience":null,"decay_factor":null,"expires_at":null,"properties":null,"created_at":600,"updated_at":600,"deleted_at":650,"key":null,"version":2,"strict_due_key":null,"due_source":null}"#,
            "\n",
            r#"{"kind":"event","id":"00000000-0000-4000-8000-000000000031","namespace":"ns","verb":"create","substrate":"entity","actor":"tester","event_kind":"entity_created","outcome":"success","payload":{"name":"Alpha"},"payload_schema_version":1,"profile_state_version":null,"duration_us":0,"target_id":"00000000-0000-4000-8000-000000000001","session_id":null,"aggregate_kind":null,"aggregate_id":null,"created_at":800,"op_index":0,"ref_resolution":"literal","observations":[{"entity_id":"00000000-0000-4000-8000-000000000001","referent_kind":"entity","role":"target","position":0}]}"#,
            "\n",
            r#"{"kind":"event","id":"00000000-0000-4000-8000-000000000032","namespace":"ns","verb":"link","substrate":"entity","actor":"tester","event_kind":"link_created","outcome":"success","payload":{"source_id":"00000000-0000-4000-8000-000000000001","source_kind":"entity","target_id":"00000000-0000-4000-8000-000000000021","target_kind":"note"},"payload_schema_version":1,"profile_state_version":3,"duration_us":0,"target_id":"00000000-0000-4000-8000-000000000011","session_id":"00000000-0000-4000-8000-000000000099","aggregate_kind":"kg","aggregate_id":"00000000-0000-4000-8000-000000000001","created_at":810,"op_index":null,"ref_resolution":null,"observations":[{"entity_id":"00000000-0000-4000-8000-000000000001","referent_kind":"entity","role":"candidate","position":0},{"entity_id":"00000000-0000-4000-8000-000000000021","referent_kind":"note","role":"candidate","position":1},{"entity_id":"00000000-0000-4000-8000-000000000011","referent_kind":"edge","role":"target","position":0}]}"#,
            "\n",
        );

        let parsed = parse_ndjson(EXPECTED).expect("parse frozen sample");
        let mut out = String::new();
        for entity in parsed.entities {
            push_record_line(&mut out, &TransferRecord::Entity(entity)).unwrap();
        }
        for key in parsed.keys {
            push_record_line(&mut out, &TransferRecord::Key(key)).unwrap();
        }
        for alias in parsed.aliases {
            push_record_line(&mut out, &TransferRecord::Alias(alias)).unwrap();
        }
        for edge in parsed.edges {
            push_record_line(&mut out, &TransferRecord::Edge(edge)).unwrap();
        }
        for (note, _) in parsed.notes {
            push_record_line(&mut out, &TransferRecord::Note(note)).unwrap();
        }
        for event in parsed.events {
            push_record_line(&mut out, &TransferRecord::Event(event)).unwrap();
        }
        assert_eq!(out, EXPECTED);
    }

    #[test]
    fn parse_ndjson_refuses_bad_lines_unknown_fields_and_invalid_entity_versions() {
        assert!(parse_ndjson("").is_ok());
        assert!(matches!(
            parse_ndjson("{not json}\n"),
            Err(StorageError::InvalidInput { operation, .. }) if operation == IMPORT_NDJSON_OP
        ));
        let unknown_field = serde_json::json!({
            "kind": "alias",
            "namespace": "ns",
            "entity_id": "e1",
            "alias": "A",
            "origin": "caller",
            "created_at": 1,
            "extra_unexpected": true
        });
        assert!(matches!(
            parse_ndjson(&format!("{unknown_field}\n")),
            Err(StorageError::InvalidInput { message, .. }) if message.contains("unknown field")
        ));
        let bad_version = serde_json::json!({
            "kind": "entity",
            "id": "e1",
            "namespace": "ns",
            "entity_kind": "concept",
            "entity_type": null,
            "name": "Bad",
            "description": null,
            "properties": null,
            "tags": [],
            "created_at": 1,
            "updated_at": 1,
            "version": 0,
            "deleted_at": null,
            "merged_into": null,
            "merge_event_id": null,
            "content_ref": null
        });
        assert!(matches!(
            parse_ndjson(&format!("{bad_version}\n")),
            Err(StorageError::InvalidInput { message, .. }) if message.contains("version")
        ));
    }

    #[test]
    fn parity_report_is_order_independent_and_isolates_single_field_changes() {
        let mut records = sample_records();
        records.push(TransferRecord::Entity(EntityRecord {
            id: "e2".into(),
            namespace: "other".into(),
            entity_kind: "concept".into(),
            entity_type: None,
            name: "Beta".into(),
            description: None,
            properties: None,
            tags: Vec::new(),
            created_at: 10,
            updated_at: 10,
            version: 1,
            deleted_at: None,
            merged_into: None,
            merge_event_id: None,
            content_ref: None,
        }));

        let mut forward = String::new();
        for record in &records {
            push_record_line(&mut forward, record).unwrap();
        }
        let mut reversed = String::new();
        for record in records.iter().rev() {
            push_record_line(&mut reversed, record).unwrap();
        }

        let report_a = parity_report_from_ndjson(&forward).unwrap();
        let report_b = parity_report_from_ndjson(&reversed).unwrap();
        assert_eq!(report_a, report_b);
        assert!(report_a.differences(&report_b).is_empty());
        assert_eq!(
            report_a
                .table("ns", TransferTable::Notes)
                .unwrap()
                .row_count,
            1
        );
        assert_eq!(
            report_a
                .table("other", TransferTable::Notes)
                .unwrap()
                .row_count,
            0
        );

        // Mutate one field in one note in namespace "ns".
        let mut mutated = records.clone();
        if let TransferRecord::Note(note) = &mut mutated[4] {
            note.content = "changed".into();
        }
        let mut mutated_ndjson = String::new();
        for record in &mutated {
            push_record_line(&mut mutated_ndjson, record).unwrap();
        }
        let report_mutated = parity_report_from_ndjson(&mutated_ndjson).unwrap();
        assert_eq!(
            report_a.differences(&report_mutated),
            vec![("ns".to_owned(), TransferTable::Notes)]
        );
    }

    fn sample_records() -> Vec<TransferRecord> {
        vec![
            TransferRecord::Entity(EntityRecord {
                id: "e1".into(),
                namespace: "ns".into(),
                entity_kind: "concept".into(),
                entity_type: Some("term".into()),
                name: "Alpha".into(),
                description: None,
                properties: Some(serde_json::json!({"a": 1})),
                tags: vec!["t".into()],
                created_at: 1,
                updated_at: 2,
                version: 3,
                deleted_at: None,
                merged_into: None,
                merge_event_id: None,
                content_ref: None,
            }),
            TransferRecord::Key(KeyRecord {
                namespace: "ns".into(),
                entity_kind: "concept".into(),
                key: "k1".into(),
                entity_id: "e1".into(),
                created_at: 1,
                released_at: None,
            }),
            TransferRecord::Alias(AliasRecord {
                namespace: "ns".into(),
                entity_id: "e1".into(),
                alias: "A".into(),
                origin: "caller".into(),
                created_at: 1,
            }),
            TransferRecord::Edge(EdgeRecord {
                namespace: "ns".into(),
                id: "g1".into(),
                source_id: "e1".into(),
                target_id: "e2".into(),
                relation: "supports".into(),
                weight: 0.75,
                created_at: 1,
                updated_at: 2,
                deleted_at: None,
                metadata: None,
                target_backend: None,
            }),
            TransferRecord::Note(NoteRecord {
                id: "n1".into(),
                namespace: "ns".into(),
                note_kind: "observation".into(),
                status: "active".into(),
                name: None,
                content: "hello".into(),
                salience: Some(0.5),
                decay_factor: None,
                expires_at: None,
                properties: None,
                created_at: 1,
                updated_at: 2,
                deleted_at: None,
                key: Some("nk".into()),
                version: 2,
                strict_due_key: Some("0001".into()),
                due_source: None,
            }),
            TransferRecord::Event(EventRecord {
                id: "ev1".into(),
                namespace: "ns".into(),
                verb: "create".into(),
                substrate: "entity".into(),
                actor: "actor".into(),
                event_kind: "entity_created".into(),
                outcome: "success".into(),
                payload: serde_json::json!({"ok": true}),
                payload_schema_version: 1,
                profile_state_version: None,
                duration_us: 10,
                target_id: Some("e1".into()),
                session_id: None,
                aggregate_kind: None,
                aggregate_id: None,
                created_at: 5,
                op_index: Some(0),
                ref_resolution: Some("literal".into()),
                observations: vec![EventObservationRecord {
                    entity_id: "e1".into(),
                    referent_kind: "entity".into(),
                    role: "target".into(),
                    position: 0,
                }],
            }),
        ]
    }
}
