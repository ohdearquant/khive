//! KG export / import — portable JSON archive for namespace-scoped knowledge graphs.
//!
//! Embeddings are excluded (regenerable from text + model). Edges are collected by
//! querying all entity IDs in the namespace first, then fetching incident edges.

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use khive_storage::entity::EntityAlias;
use khive_storage::types::{EdgeFilter, LinkId, PageRequest};
use khive_storage::{EdgeRelation, EntityFilter};
use khive_types::{EntityKind, ImportKindPolicy};
use std::str::FromStr;

use crate::error::{RuntimeError, RuntimeResult};
use crate::runtime::{KhiveRuntime, NamespaceToken};

mod conflicts;
pub use conflicts::{
    ImportConflictMode, ImportConflictSummary, ImportOptions, ImportPolicySkipCause,
    ImportPolicySkippedEdge,
};
mod names;
pub use names::{
    import_key_conflict, validate_archive_key_uniqueness, validate_entity_names, HeldEntityKey,
};

/// Parse an optional archive timestamp, using `fallback` only when absent.
///
/// Present values must be RFC3339 and are converted to UTC. Invalid values keep
/// their parser error with the original timestamp as context.
pub fn parse_archive_timestamp(
    value: Option<&str>,
    fallback: DateTime<Utc>,
) -> anyhow::Result<DateTime<Utc>> {
    let Some(raw) = value else {
        return Ok(fallback);
    };
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .with_context(|| format!("timestamp {raw:?} must be RFC3339"))
}

// ── Archive types ─────────────────────────────────────────────────────────────

/// Portable JSON archive of a namespace-scoped knowledge graph.
///
/// The `format` field is always `"khive-kg"`. The `version` field identifies
/// the serialization schema; parsers should reject unknown versions.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KgArchive {
    pub format: String,
    pub version: String,
    pub namespace: String,
    pub exported_at: DateTime<Utc>,
    pub entities: Vec<ExportedEntity>,
    pub edges: Vec<ExportedEdge>,
}

/// An entity record in the portable archive.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportedEntity {
    pub id: Uuid,
    /// Pack-owned kind string (e.g. `"concept"`, `"person"`).
    pub kind: String,
    /// Pack-governed subtype token (e.g. `"paper"`, `"snapshot"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_type: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Value>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// The caller keys the entity holds, as plain strings under its own
    /// kind, sorted (ADR-221 section 4). Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// The entity's aliases with the origin that wrote each, sorted by
    /// alias. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<EntityAlias>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A directed edge record in the portable archive.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportedEdge {
    /// Stable edge identity across export/import cycles.
    ///
    /// Old archives (pre-0.2) omit this field. `serde(default)` assigns a fresh
    /// UUID on import so backward-compatible archives are accepted as-is.
    #[serde(default = "Uuid::new_v4")]
    pub edge_id: Uuid,
    pub source: Uuid,
    pub target: Uuid,
    /// One of the canonical edge relations (closed enum).
    pub relation: EdgeRelation,
    pub weight: f64,
    /// Portable edge metadata, named `properties` in the ADR-020 wire shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Value>,
    /// Edge creation time. Older archives may omit it; those imports use the
    /// time at which the archive is decoded.
    #[serde(
        default = "default_import_timestamp",
        deserialize_with = "deserialize_import_timestamp"
    )]
    pub created_at: DateTime<Utc>,
    /// Edge last-update time. Kept independent from `created_at` so imported
    /// provenance is not collapsed during a round trip.
    #[serde(
        default = "default_import_timestamp",
        deserialize_with = "deserialize_import_timestamp"
    )]
    pub updated_at: DateTime<Utc>,
}

fn default_import_timestamp() -> DateTime<Utc> {
    Utc::now()
}

fn deserialize_import_timestamp<'de, D>(deserializer: D) -> Result<DateTime<Utc>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    DateTime::parse_from_rfc3339(&raw)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|error| serde::de::Error::custom(format!("timestamp must be RFC3339: {error}")))
}

/// Why an archive edge was skipped during a successful import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportEdgeSkipCause {
    /// The source entity was not found during the initial endpoint check.
    MissingSource,
    /// The source exists, but the target entity was not found.
    MissingTarget,
    /// The later endpoint-contract check returned InvalidInput or NotFound.
    EndpointContract,
}

/// One skipped archive edge, retaining its identity and endpoint-contract error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSkippedEdge {
    pub edge_id: Uuid,
    pub source: Uuid,
    pub target: Uuid,
    pub relation: EdgeRelation,
    pub cause: ImportEdgeSkipCause,
    /// The original RuntimeError display text for EndpointContract only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Outcome of a successful import operation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportSummary {
    pub entities_imported: usize,
    pub edges_imported: usize,
    /// Number of edges skipped for missing endpoints or endpoint-contract refusal.
    ///
    /// Newly successful imports set this to skipped_edges.len(). Historical
    /// summaries can retain a non-zero count without individual details.
    pub edges_skipped: usize,
    /// Every skipped entry in archive order, including duplicates. Missing-source
    /// takes precedence when both endpoints are absent. Empty lists are omitted
    /// from JSON to preserve the previous zero-skip summary shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_edges: Vec<ImportSkippedEdge>,
    /// Aggregate actual outcomes from reindexing imported entities. Source
    /// text remains complete in the entity store and FTS when this is non-zero.
    #[serde(default)]
    pub embedding_truncation: crate::retrieval::EmbeddingTruncationReport,
}

/// Pure preflight result. Unknown kinds are distinct and in first-record order.
/// Preflight emits no warnings and opens no destination store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportValidation {
    pub unknown_entity_kinds: Vec<String>,
}

// ── KhiveRuntime impl ─────────────────────────────────────────────────────────

impl KhiveRuntime {
    /// Export all entities and edges in a namespace to a portable JSON archive.
    ///
    /// Edge collection: all entity IDs in the namespace are gathered first;
    /// `query_edges` is then called with those IDs as `source_ids`. This
    /// captures every edge whose source entity belongs to the namespace.
    pub async fn export_kg(&self, token: &NamespaceToken) -> RuntimeResult<KgArchive> {
        let ns = token.namespace().as_str().to_owned();

        let entity_page = self
            .entities(token)?
            .query_entities(
                &ns,
                EntityFilter::default(),
                PageRequest {
                    offset: 0,
                    limit: u32::MAX,
                },
            )
            .await?;

        // ADR-221 section 4: each entity carries the keys it holds, as plain
        // strings under its own kind, and its aliases with their origins.
        let mut namespace_keys = self.namespace_keys(token).await?;
        let entities: Vec<ExportedEntity> = entity_page
            .items
            .into_iter()
            .map(|e| {
                let created_at =
                    DateTime::from_timestamp_micros(e.created_at).unwrap_or_else(Utc::now);
                let updated_at =
                    DateTime::from_timestamp_micros(e.updated_at).unwrap_or_else(Utc::now);
                let mut keys = Vec::new();
                for row in namespace_keys.rows.remove(&e.id).unwrap_or_default() {
                    if !row.held {
                        continue;
                    }
                    if row.kind != e.kind {
                        return Err(RuntimeError::Internal(format!(
                            "entity {} holds a key under kind {:?}, not its own kind {:?}; \
                             the archive cannot carry it",
                            e.id, row.kind, e.kind
                        )));
                    }
                    keys.push(row.key);
                }
                keys.sort();
                let mut aliases = e.aliases;
                aliases.sort();
                Ok(ExportedEntity {
                    id: e.id,
                    kind: e.kind.to_string(),
                    entity_type: e.entity_type,
                    name: e.name,
                    description: e.description,
                    properties: e.properties,
                    tags: e.tags,
                    keys,
                    aliases,
                    created_at,
                    updated_at,
                })
            })
            .collect::<RuntimeResult<_>>()?;

        let source_ids: Vec<Uuid> = entities.iter().map(|e| e.id).collect();
        let edges = if source_ids.is_empty() {
            Vec::new()
        } else {
            let filter = EdgeFilter {
                source_ids: source_ids.clone(),
                ..Default::default()
            };
            let edge_page = self
                .graph(token)?
                .query_edges(
                    filter,
                    Vec::new(),
                    PageRequest {
                        offset: 0,
                        limit: u32::MAX,
                    },
                )
                .await?;

            let id_set: HashSet<Uuid> = source_ids.into_iter().collect();
            edge_page
                .items
                .into_iter()
                .filter(|e| id_set.contains(&e.source_id))
                .map(|e| ExportedEdge {
                    edge_id: e.id.into(),
                    source: e.source_id,
                    target: e.target_id,
                    relation: e.relation,
                    weight: e.weight,
                    properties: e.metadata,
                    created_at: e.created_at,
                    updated_at: e.updated_at,
                })
                .collect()
        };

        Ok(KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: ns,
            exported_at: Utc::now(),
            entities,
            edges,
        })
    }

    /// Export to a JSON string (convenience wrapper around `export_kg`).
    pub async fn export_kg_json(&self, token: &NamespaceToken) -> RuntimeResult<String> {
        let archive = self.export_kg(token).await?;
        serde_json::to_string(&archive).map_err(|e| RuntimeError::InvalidInput(e.to_string()))
    }

    /// Import an archive into `target_namespace`.
    ///
    /// If `target_namespace` is `None`, the archive's own namespace is used.
    ///
    /// - Entities: upserted by ID; existing records are overwritten. A stored
    ///   entity keeps its keys and aliases and gains the archive's; a key
    ///   another live entity holds refuses the import before any write.
    /// - Edges: upserted; existing records are overwritten.
    /// - Validation: `format != "khive-kg"` or unsupported version → `InvalidInput`.
    ///   Invalid edge relations are caught at JSON deserialization time.
    pub async fn import_kg(
        &self,
        archive: &KgArchive,
        token: &NamespaceToken,
    ) -> RuntimeResult<ImportSummary> {
        self.import_kg_with_policy(archive, token, ImportKindPolicy::Strict)
            .await
    }

    /// Validate the complete archive without destination access or warnings.
    pub fn validate_kg_import(
        &self,
        archive: &KgArchive,
        policy: ImportKindPolicy,
    ) -> RuntimeResult<ImportValidation> {
        if archive.format != "khive-kg" {
            return Err(RuntimeError::InvalidInput(format!(
                "unsupported archive format {:?}; expected \"khive-kg\"",
                archive.format
            )));
        }
        if archive.version != "0.1" {
            return Err(RuntimeError::InvalidInput(format!(
                "unsupported archive version {:?}; supported: \"0.1\"",
                archive.version
            )));
        }

        // Complete deterministic validation before opening a store or issuing
        // the first write. Endpoint existence and namespace checks remain at
        // write time because they depend on mutable target state.
        let kinds = self.import_entity_kind_registry()?;
        let mut validation = ImportValidation::default();
        let mut seen_unknown = HashSet::new();
        for (index, entity) in archive.entities.iter().enumerate() {
            if entity.kind.trim().is_empty() {
                return Err(RuntimeError::InvalidInput(format!(
                    "archive entity {index} kind must be non-blank"
                )));
            }
            let base_kind = EntityKind::from_str(&entity.kind).is_ok();
            let normalized = entity.kind.trim().to_ascii_lowercase();
            let known =
                kinds.iter().any(|kind| kind == &entity.kind) || (kinds.is_empty() && base_kind);
            if !known {
                // A recognized alias/case variant is not an unknown kind. Keep
                // archive exact-vocabulary validation; adapters normalize first.
                let recognized = base_kind
                    || kinds
                        .iter()
                        .any(|kind| kind.eq_ignore_ascii_case(&normalized));
                if policy == ImportKindPolicy::Strict || recognized {
                    let valid = if kinds.is_empty() {
                        EntityKind::ALL
                            .iter()
                            .map(|kind| kind.name())
                            .collect::<Vec<_>>()
                            .join(", ")
                    } else {
                        kinds.join(", ")
                    };
                    return Err(RuntimeError::InvalidInput(format!(
                        "archive entity {index} ({}) has unknown entity kind {:?} (or non-canonical spelling); valid: {valid}",
                        entity.id, entity.kind
                    )));
                }
                if seen_unknown.insert(entity.kind.clone()) {
                    validation.unknown_entity_kinds.push(entity.kind.clone());
                }
            }
            // Archive content is caller-controlled input: the runtime-owned
            // `khive:secret_gate` property key is reservation-only on import,
            // exactly as on every other properties-bearing write path
            // (ADR-115 Amendment 1 §3). Import never consumes exemptions.
            crate::secret_gate::reject_reserved_secret_gate_property(entity.properties.as_ref())?;
            if entity.name.trim().is_empty() {
                return Err(RuntimeError::InvalidInput(format!(
                    "archive entity {index} ({}) name must be non-blank",
                    entity.id
                )));
            }
            validate_entity_names(entity.id, &entity.name, &entity.keys, &entity.aliases)?;
        }
        validate_archive_key_uniqueness(
            archive
                .entities
                .iter()
                .map(|entity| (entity.id, entity.kind.as_str(), entity.keys.as_slice())),
        )?;
        for (index, edge) in archive.edges.iter().enumerate() {
            let record = format!("edge[{index}]");
            crate::operations::validate_edge_weight(edge.weight)?;
            // Edge properties are caller-controlled input: the runtime-owned
            // `khive:secret_gate` key is reservation-only on import, and edge
            // metadata is in ADR-115 Amendment 1 §3's unchanged blocking-scanner
            // class, so credential-shaped values are rejected here as well.
            crate::secret_gate::reject_reserved_secret_gate_property(edge.properties.as_ref())?;
            if let Some(p) = edge.properties.as_ref() {
                crate::secret_gate::check_json_at(p, &record, "properties")?;
            }
        }

        Ok(validation)
    }

    /// Import with explicit admission for unknown entity kinds only.
    /// Every other deterministic check precedes writes; operational store/index
    /// failures retain the existing import behavior and are not transactional.
    pub async fn import_kg_with_policy(
        &self,
        archive: &KgArchive,
        token: &NamespaceToken,
        policy: ImportKindPolicy,
    ) -> RuntimeResult<ImportSummary> {
        let validation = self.validate_kg_import(archive, policy)?;
        for kind in validation.unknown_entity_kinds {
            tracing::warn!(target: "khive.import.schema",
                kind = %crate::secret_gate::bounded_masked_log_text(&kind),
                "preserving unknown entity kind during explicit import");
        }
        let ns = token.namespace().as_str().to_owned();

        let store = self.entities(token)?;
        // ADR-221 section 4: before the first write, every archive key is
        // free or already held by the entity carrying it, and no archive
        // entity changes the kind of a stored entity whose rows hold keys.
        let namespace_keys = self.namespace_keys(token).await?;
        for ee in &archive.entities {
            for key in &ee.keys {
                let holder = namespace_keys.holders.get(&(ee.kind.clone(), key.clone()));
                if holder.is_some_and(|holder| *holder != ee.id) {
                    return Err(import_key_conflict(ee.id, &ee.kind, key));
                }
            }
            if namespace_keys
                .rows
                .get(&ee.id)
                .is_some_and(|rows| rows.iter().any(|row| row.kind != ee.kind))
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "archive entity {} changes the kind of an entity that holds keys",
                    ee.id
                )));
            }
        }
        let mut entities_imported = 0usize;
        let mut embedding_truncation = crate::retrieval::EmbeddingTruncationReport::default();
        for page in archive
            .entities
            .chunks(crate::retrieval::EMBEDDING_BATCH_PAGE_SIZE)
        {
            let mut entities = Vec::with_capacity(page.len());
            for ee in page {
                let mut entity = khive_storage::entity::Entity {
                    entity_type: ee.entity_type.clone(),
                    description: ee.description.clone(),
                    properties: ee.properties.clone(),
                    tags: ee.tags.clone(),
                    ..khive_storage::entity::Entity::minimal(
                        ee.id,
                        ns.clone(),
                        ee.kind.clone(),
                        ee.name.clone(),
                        ee.created_at.timestamp_micros(),
                        ee.updated_at.timestamp_micros(),
                    )
                };
                // A stored row keeps its aliases and keys; the archive's are
                // added to them (ADR-221 section 4).
                if let Some(stored) = store
                    .get_entity(ee.id)
                    .await?
                    .filter(|stored| stored.namespace == ns)
                {
                    entity.aliases = stored.aliases;
                }
                let named = namespace_keys.named_by(ee.id, &ee.kind);
                let writes = names::archive_name_writes(&mut entity, &ee.keys, &ee.aliases, &named);
                entities.push((entity, writes));
            }
            let texts: Vec<String> = entities
                .iter()
                .map(|(entity, _)| crate::curation::entity_embedding_text(entity))
                .collect();
            let mut embeddings: Vec<HashMap<String, crate::retrieval::DocumentEmbeddingOutcome>> =
                (0..entities.len()).map(|_| HashMap::new()).collect();
            for model_name in self.registered_embedding_model_names() {
                match self
                    .embed_document_batch_with_model_outcomes_for_token(token, &model_name, &texts)
                    .await
                {
                    Ok(outcomes) => {
                        for (slot, outcome) in embeddings.iter_mut().zip(outcomes) {
                            slot.insert(model_name.clone(), outcome);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            model = %model_name,
                            error = %error,
                            "import_kg: batch embed failed; retrying records individually"
                        );
                    }
                }
            }
            for ((entity, writes), outcomes) in entities.into_iter().zip(embeddings) {
                if writes.statements.is_empty() {
                    store.upsert_entity(entity.clone()).await?;
                } else {
                    self.upsert_archive_entity(&entity, writes).await?;
                }
                // Publish each record through the same guarded FTS/vector writer
                // as an ordinary reindex, including its best-effort model failures.
                embedding_truncation.merge(
                    self.reindex_entity_with_precomputed(token, &entity, outcomes)
                        .await?,
                );
                entities_imported += 1;
            }
        }

        // Untrusted archives may reference entities absent from the target namespace;
        // check both endpoints and skip edges with a missing source or target to avoid
        // dangling references in the graph store.
        let graph = self.graph(token)?;
        let mut edges_imported = 0usize;
        let mut skipped_edges = Vec::new();
        for ee in &archive.edges {
            let source_ok = match self.get_entity(token, ee.source).await {
                Ok(_) => true,
                Err(RuntimeError::NotFound(_)) => false,
                Err(e) => return Err(e),
            };
            if !source_ok {
                tracing::warn!(
                    source = %ee.source,
                    target = %ee.target,
                    relation = ?ee.relation,
                    "import_kg: skipping edge — source entity not found in namespace {ns:?}"
                );
                skipped_edges.push(ImportSkippedEdge {
                    edge_id: ee.edge_id,
                    source: ee.source,
                    target: ee.target,
                    relation: ee.relation,
                    cause: ImportEdgeSkipCause::MissingSource,
                    error: None,
                });
                continue;
            }
            let target_ok = match self.get_entity(token, ee.target).await {
                Ok(_) => true,
                Err(RuntimeError::NotFound(_)) => false,
                Err(e) => return Err(e),
            };
            if !target_ok {
                tracing::warn!(
                    source = %ee.source,
                    target = %ee.target,
                    relation = ?ee.relation,
                    "import_kg: skipping edge — target entity not found in namespace {ns:?}"
                );
                skipped_edges.push(ImportSkippedEdge {
                    edge_id: ee.edge_id,
                    source: ee.source,
                    target: ee.target,
                    relation: ee.relation,
                    cause: ImportEdgeSkipCause::MissingTarget,
                    error: None,
                });
                continue;
            }
            // Only a contract verdict (InvalidInput) or an endpoint-resolution
            // miss (NotFound) is a property of the edge being imported; any
            // other error is an operational failure of the check itself and
            // must abort the import rather than silently discard a valid edge.
            match self
                .validate_edge_relation_endpoints(token, ee.source, ee.target, ee.relation)
                .await
            {
                Ok(_) => {}
                Err(e @ (RuntimeError::InvalidInput(_) | RuntimeError::NotFound(_))) => {
                    tracing::warn!(
                        source = %ee.source,
                        target = %ee.target,
                        relation = ?ee.relation,
                        error = %e,
                        "import_kg: skipping edge — endpoint contract violation in namespace {ns:?}"
                    );
                    skipped_edges.push(ImportSkippedEdge {
                        edge_id: ee.edge_id,
                        source: ee.source,
                        target: ee.target,
                        relation: ee.relation,
                        cause: ImportEdgeSkipCause::EndpointContract,
                        error: Some(e.to_string()),
                    });
                    continue;
                }
                Err(e) => return Err(e),
            }
            let edge = khive_storage::types::Edge {
                id: LinkId::from(ee.edge_id),
                namespace: ns.clone(),
                source_id: ee.source,
                target_id: ee.target,
                relation: ee.relation,
                weight: ee.weight,
                created_at: ee.created_at,
                updated_at: ee.updated_at,
                deleted_at: None,
                metadata: ee.properties.clone(),
                target_backend: None,
            };
            graph.upsert_edge(edge).await?;
            edges_imported += 1;
        }

        Ok(ImportSummary {
            entities_imported,
            edges_imported,
            edges_skipped: skipped_edges.len(),
            skipped_edges,
            embedding_truncation,
        })
    }

    /// Import from a JSON string (convenience wrapper around `import_kg`).
    pub async fn import_kg_json(
        &self,
        json: &str,
        token: &NamespaceToken,
    ) -> RuntimeResult<ImportSummary> {
        self.import_kg_json_with_policy(json, token, ImportKindPolicy::Strict)
            .await
    }

    /// Decode and import JSON with explicit unknown-entity-kind admission.
    /// Closed edge relations still fail during deserialization.
    pub async fn import_kg_json_with_policy(
        &self,
        json: &str,
        token: &NamespaceToken,
        policy: ImportKindPolicy,
    ) -> RuntimeResult<ImportSummary> {
        let archive: KgArchive =
            serde_json::from_str(json).map_err(|e| RuntimeError::InvalidInput(e.to_string()))?;
        self.import_kg_with_policy(&archive, token, policy).await
    }
}

#[cfg(test)]
#[path = "portability_import_policy_tests.rs"]
mod import_policy_tests;

// ── Tests ─────────────────────────────────────────────────────────────────────

// Kept inline: these tests exercise round-trip invariants over private encoding
// helpers that would otherwise need to be made pub to test from tests/.
#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::*;
    use crate::runtime::{KhiveRuntime, NamespaceToken};
    use crate::{EmbedderProvider, Namespace};
    use async_trait::async_trait;
    use khive_storage::EdgeRelation;
    use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService, MAX_TEXT_BYTES};

    const IMPORT_TEST_MODEL: &str = "all-minilm-l6-v2";
    const IMPORT_BATCH_MODEL: &str = "import-batch-model";
    const IMPORT_BATCH_MODEL_TWO: &str = "import-batch-model-two";

    struct CountingImportService {
        calls: Arc<AtomicUsize>,
        reject_poison: bool,
    }

    #[async_trait]
    impl EmbeddingService for CountingImportService {
        async fn embed(
            &self,
            texts: &[String],
            _model: EmbeddingModel,
        ) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.reject_poison
                && (texts.len() > 1 || texts.iter().any(|text| text.contains("poison")))
            {
                return Err(EmbedError::InferenceFailed("poison input".into()));
            }
            Ok(texts
                .iter()
                .map(|text| {
                    vec![
                        text.len() as f32,
                        text.bytes().map(u32::from).sum::<u32>() as f32,
                        text.as_bytes().first().copied().unwrap_or_default() as f32,
                        text.as_bytes().last().copied().unwrap_or_default() as f32,
                    ]
                })
                .collect())
        }

        fn supports_model(&self, _model: EmbeddingModel) -> bool {
            true
        }

        fn name(&self) -> &'static str {
            "import-batch-counting-service"
        }
    }

    struct CountingImportProvider {
        name: &'static str,
        calls: Arc<AtomicUsize>,
        reject_poison: bool,
    }

    #[async_trait]
    impl EmbedderProvider for CountingImportProvider {
        fn name(&self) -> &str {
            self.name
        }

        fn dimensions(&self) -> usize {
            4
        }

        async fn build(&self) -> std::result::Result<Arc<dyn EmbeddingService>, RuntimeError> {
            Ok(Arc::new(CountingImportService {
                calls: Arc::clone(&self.calls),
                reject_poison: self.reject_poison,
            }))
        }
    }

    fn batch_archive(names: impl IntoIterator<Item = String>) -> KgArchive {
        KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: names
                .into_iter()
                .map(|name| ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: Uuid::new_v4(),
                    kind: "concept".to_string(),
                    entity_type: None,
                    name,
                    description: Some("batch body".to_string()),
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                })
                .collect(),
            edges: vec![],
        }
    }

    struct ImportEmbeddingService;

    #[async_trait]
    impl EmbeddingService for ImportEmbeddingService {
        async fn embed(
            &self,
            texts: &[String],
            _model: EmbeddingModel,
        ) -> std::result::Result<Vec<Vec<f32>>, EmbedError> {
            let dimensions = EmbeddingModel::AllMiniLmL6V2.dimensions();
            Ok(texts.iter().map(|_| vec![1.0; dimensions]).collect())
        }

        fn supports_model(&self, _model: EmbeddingModel) -> bool {
            true
        }

        fn name(&self) -> &'static str {
            "kg-import-truncation-test"
        }
    }

    struct ImportEmbeddingProvider;

    #[async_trait]
    impl EmbedderProvider for ImportEmbeddingProvider {
        fn name(&self) -> &str {
            IMPORT_TEST_MODEL
        }

        fn dimensions(&self) -> usize {
            EmbeddingModel::AllMiniLmL6V2.dimensions()
        }

        async fn build(&self) -> std::result::Result<Arc<dyn EmbeddingService>, RuntimeError> {
            Ok(Arc::new(ImportEmbeddingService))
        }
    }

    async fn make_rt() -> KhiveRuntime {
        KhiveRuntime::memory().expect("in-memory runtime")
    }

    fn make_rt_with_embedder() -> KhiveRuntime {
        let runtime = KhiveRuntime::memory().expect("in-memory runtime");
        runtime.register_embedder(ImportEmbeddingProvider);
        runtime
    }

    #[test]
    fn archive_timestamp_falls_back_only_when_absent_and_converts_offsets_to_utc() {
        let fallback = DateTime::parse_from_rfc3339("2020-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(parse_archive_timestamp(None, fallback).unwrap(), fallback);

        let utc = parse_archive_timestamp(Some("2024-05-06T07:08:09Z"), fallback).unwrap();
        assert_eq!(utc.to_rfc3339(), "2024-05-06T07:08:09+00:00");

        let offset = parse_archive_timestamp(Some("2024-05-06T09:08:09+02:00"), fallback).unwrap();
        assert_eq!(offset, utc);

        let err = parse_archive_timestamp(Some("2024-05-06 07:08:09"), fallback).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("\"2024-05-06 07:08:09\""), "{text}");
        assert!(text.contains("must be RFC3339"), "{text}");
        assert!(
            err.chain().count() > 1,
            "parser source error is kept: {text}"
        );
    }

    #[tokio::test]
    async fn import_batches_provider_calls_and_matches_per_record_reindex_vectors() {
        let token = NamespaceToken::local();
        let archive = batch_archive((0..257).map(|index| format!("Batch entity {index}")));
        let ids: Vec<Uuid> = archive.entities.iter().map(|entity| entity.id).collect();
        let calls = Arc::new(AtomicUsize::new(0));
        let runtime = KhiveRuntime::memory().unwrap();
        runtime.register_embedder(CountingImportProvider {
            name: IMPORT_BATCH_MODEL,
            calls: Arc::clone(&calls),
            reject_poison: false,
        });
        let usage = crate::usage::UsageContext::new();
        let summary = crate::usage::scope(usage.clone(), runtime.import_kg(&archive, &token))
            .await
            .unwrap();
        assert_eq!(summary.entities_imported, ids.len());
        assert_eq!(usage.snapshot()["embed_calls"], ids.len() as u64);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "257 records need two provider batches"
        );

        let singles = KhiveRuntime::memory().unwrap();
        let singleton_calls = Arc::new(AtomicUsize::new(0));
        singles.register_embedder(CountingImportProvider {
            name: IMPORT_BATCH_MODEL,
            calls: Arc::clone(&singleton_calls),
            reject_poison: false,
        });
        for id in &ids {
            let entity = runtime.get_entity(&token, *id).await.unwrap();
            singles
                .entities(&token)
                .unwrap()
                .upsert_entity(entity.clone())
                .await
                .unwrap();
            singles.reindex_entity(&token, &entity).await.unwrap();
        }
        assert_eq!(singleton_calls.load(Ordering::SeqCst), ids.len());
        let batched_vectors = runtime
            .vectors_for_model(&token, IMPORT_BATCH_MODEL)
            .unwrap()
            .get_vectors(&ids, "local", "entity.body")
            .await
            .unwrap();
        let singleton_vectors = singles
            .vectors_for_model(&token, IMPORT_BATCH_MODEL)
            .unwrap()
            .get_vectors(&ids, "local", "entity.body")
            .await
            .unwrap();
        assert_eq!(batched_vectors.len(), ids.len());
        assert_eq!(batched_vectors, singleton_vectors);
    }

    #[tokio::test]
    async fn import_batches_each_registered_model_once_per_page() {
        let token = NamespaceToken::local();
        let archive = batch_archive(["alpha", "beta", "gamma"].map(str::to_string));
        let calls_a = Arc::new(AtomicUsize::new(0));
        let calls_b = Arc::new(AtomicUsize::new(0));
        let runtime = KhiveRuntime::memory().unwrap();
        for (name, calls) in [
            (IMPORT_BATCH_MODEL, Arc::clone(&calls_a)),
            (IMPORT_BATCH_MODEL_TWO, Arc::clone(&calls_b)),
        ] {
            runtime.register_embedder(CountingImportProvider {
                name,
                calls,
                reject_poison: false,
            });
        }
        runtime.import_kg(&archive, &token).await.unwrap();
        assert_eq!(calls_a.load(Ordering::SeqCst), 1);
        assert_eq!(calls_b.load(Ordering::SeqCst), 1);
        let ids: Vec<Uuid> = archive.entities.iter().map(|entity| entity.id).collect();
        for model in [IMPORT_BATCH_MODEL, IMPORT_BATCH_MODEL_TWO] {
            assert_eq!(
                runtime
                    .vectors_for_model(&token, model)
                    .unwrap()
                    .get_vectors(&ids, "local", "entity.body")
                    .await
                    .unwrap()
                    .len(),
                ids.len()
            );
        }
    }

    #[tokio::test]
    async fn import_failed_batch_isolates_poison_without_duplicate_vector_writes() {
        use khive_storage::types::{SqlStatement, SqlValue};

        let token = NamespaceToken::local();
        let archive = batch_archive(["good one", "poison", "good two"].map(str::to_string));
        let ids: Vec<Uuid> = archive.entities.iter().map(|entity| entity.id).collect();
        let calls = Arc::new(AtomicUsize::new(0));
        let runtime = KhiveRuntime::memory().unwrap();
        runtime.register_embedder(CountingImportProvider {
            name: IMPORT_BATCH_MODEL,
            calls: Arc::clone(&calls),
            reject_poison: true,
        });
        let summary = runtime.import_kg(&archive, &token).await.unwrap();
        assert_eq!(summary.entities_imported, 3);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "one failed page plus three singleton retries"
        );
        let vectors = runtime
            .vectors_for_model(&token, IMPORT_BATCH_MODEL)
            .unwrap()
            .get_vectors(&ids, "local", "entity.body")
            .await
            .unwrap();
        assert_eq!(vectors.len(), 2);
        assert!(!vectors.contains_key(&ids[1]));
        let mut reader = runtime.sql().reader().await.unwrap();
        let rows = reader
            .query_all(SqlStatement {
                sql: "SELECT COUNT(*) FROM ann_write_log WHERE embedding_model = ?1 AND op = 'upsert'".into(),
                params: vec![SqlValue::Text(IMPORT_BATCH_MODEL.into())],
                label: Some("import-batch-upsert-count".into()),
            })
            .await
            .unwrap();
        assert!(matches!(&rows[0].columns[0].value, SqlValue::Integer(2)));
        let provenance = reader
            .query_scalar(SqlStatement {
                sql: "SELECT COUNT(*) FROM vector_provenance WHERE model_key = ?1".into(),
                params: vec![SqlValue::Text(crate::config::sanitize_key(
                    IMPORT_BATCH_MODEL,
                ))],
                label: Some("import-batch-provenance-count".into()),
            })
            .await
            .unwrap();
        assert!(matches!(provenance, Some(SqlValue::Integer(0))));
    }

    #[tokio::test]
    async fn import_summary_reports_actual_embedding_truncation() {
        let runtime = make_rt_with_embedder();
        let token = NamespaceToken::local();
        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![ExportedEntity {
                keys: Vec::new(),
                aliases: Vec::new(),
                id: Uuid::new_v4(),
                kind: "concept".to_string(),
                entity_type: None,
                name: "Imported long entity".to_string(),
                description: Some("x".repeat(MAX_TEXT_BYTES + 1)),
                properties: None,
                tags: vec![],
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
            edges: vec![],
        };

        let summary = runtime
            .import_kg(&archive, &token)
            .await
            .expect("import with bounded embedding input");

        assert_eq!(summary.entities_imported, 1);
        assert_eq!(summary.embedding_truncation.truncated, 1);
        assert!(summary.embedding_truncation.discarded_bytes > 0);
        let wire = serde_json::to_value(&summary).expect("serialize import summary");
        assert_eq!(wire["embedding_truncation"]["truncated"], 1);
    }

    #[tokio::test]
    async fn import_rejects_whitespace_name_before_any_entity_write() {
        let runtime = make_rt().await;
        let token = NamespaceToken::local();
        let valid_id = Uuid::new_v4();
        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: valid_id,
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: "Must not be written".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: Uuid::new_v4(),
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: " \t\n ".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
            ],
            edges: vec![],
        };

        let err = runtime
            .import_kg(&archive, &token)
            .await
            .expect_err("whitespace-only entity names must fail the whole import");
        assert!(
            err.to_string().contains("non-blank"),
            "error must explain the name invariant: {err}"
        );
        assert!(
            runtime.get_entity(&token, valid_id).await.is_err(),
            "deterministic validation must finish before the first entity write"
        );
    }

    /// 1. Roundtrip: 3 entities + 2 edges survive export → import on a fresh runtime.
    #[tokio::test]
    async fn roundtrip_entities_and_edges() {
        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let e1 = src
            .create_entity(
                &tok,
                "concept",
                None,
                "FlashAttention",
                Some("fast attention"),
                None,
                vec![],
            )
            .await
            .unwrap();
        let e2 = src
            .create_entity(
                &tok,
                "concept",
                None,
                "FlashAttention-2",
                None,
                None,
                vec![],
            )
            .await
            .unwrap();
        let e3 = src
            .create_entity(
                &tok,
                "person",
                None,
                "Tri Dao",
                None,
                None,
                vec!["author".into()],
            )
            .await
            .unwrap();
        src.link(&tok, e2.id, e1.id, EdgeRelation::Extends, 1.0, None)
            .await
            .unwrap();
        src.link(&tok, e1.id, e3.id, EdgeRelation::IntroducedBy, 0.9, None)
            .await
            .unwrap();

        let archive = src.export_kg(&tok).await.unwrap();
        assert_eq!(archive.entities.len(), 3);
        assert_eq!(archive.edges.len(), 2);
        assert_eq!(archive.format, "khive-kg");
        assert_eq!(archive.version, "0.1");

        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 3);
        assert_eq!(summary.edges_imported, 2);

        let got = dst.get_entity(&tok, e1.id).await.unwrap();
        assert_eq!(got.name, "FlashAttention");
        assert_eq!(got.description.as_deref(), Some("fast attention"));
    }

    /// 2. JSON roundtrip: export_kg_json → import_kg_json produces equivalent state.
    #[tokio::test]
    async fn json_roundtrip() {
        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let e1 = src
            .create_entity(
                &tok,
                "concept",
                None,
                "LoRA",
                Some("low-rank adaptation"),
                Some(serde_json::json!({"year": "2021"})),
                vec!["fine-tuning".into()],
            )
            .await
            .unwrap();
        let e2 = src
            .create_entity(&tok, "concept", None, "QLoRA", None, None, vec![])
            .await
            .unwrap();
        src.link(&tok, e2.id, e1.id, EdgeRelation::VariantOf, 0.9, None)
            .await
            .unwrap();

        let json_str = src.export_kg_json(&tok).await.unwrap();
        assert!(json_str.contains("khive-kg"));

        let dst = make_rt().await;
        let summary = dst.import_kg_json(&json_str, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 2);
        assert_eq!(summary.edges_imported, 1);

        let got = dst.get_entity(&tok, e1.id).await.unwrap();
        assert_eq!(got.tags, vec!["fine-tuning"]);
    }

    /// 3. Namespace targeting: export from namespace "a", import into namespace "b" on a
    ///    fresh runtime — entities land in "b", and the source runtime's "a" is unaffected.
    ///
    ///    Note: source and destination are separate runtimes (separate in-memory DBs).
    ///    Same-DB cross-namespace copy is not a portability use case — portability is about
    ///    moving graphs between instances, not between namespaces within one instance.
    #[tokio::test]
    async fn namespace_targeting() {
        let src = make_rt().await;
        let tok_a = NamespaceToken::for_namespace(Namespace::parse("a").unwrap());
        let tok_b = NamespaceToken::for_namespace(Namespace::parse("b").unwrap());
        src.create_entity(&tok_a, "concept", None, "Sinkhorn", None, None, vec![])
            .await
            .unwrap();

        let archive = src.export_kg(&tok_a).await.unwrap();
        assert_eq!(archive.namespace, "a");

        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok_b).await.unwrap();
        assert_eq!(summary.entities_imported, 1);

        let in_b = dst.list_entities(&tok_b, None, None, 100, 0).await.unwrap();
        assert_eq!(in_b.len(), 1);
        assert_eq!(in_b[0].name, "Sinkhorn");

        let in_a = src.list_entities(&tok_a, None, None, 100, 0).await.unwrap();
        assert_eq!(in_a.len(), 1);

        let dst_a = dst.list_entities(&tok_a, None, None, 100, 0).await.unwrap();
        assert_eq!(dst_a.len(), 0);
    }

    /// 4. Format validation: wrong `format` field → InvalidInput.
    #[tokio::test]
    async fn format_validation_rejects_wrong_format() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let bad = KgArchive {
            format: "wrong".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![],
            edges: vec![],
        };
        let err = rt.import_kg(&bad, &tok).await.unwrap_err();
        assert!(matches!(err, RuntimeError::InvalidInput(_)));
    }

    /// 5. Unsupported archive version → InvalidInput.
    #[tokio::test]
    async fn import_unsupported_archive_version_returns_error() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let bad = KgArchive {
            format: "khive-kg".to_string(),
            version: "999.0".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![],
            edges: vec![],
        };
        let err = rt.import_kg(&bad, &tok).await.unwrap_err();
        assert!(
            matches!(err, RuntimeError::InvalidInput(_)),
            "expected InvalidInput, got {err:?}"
        );
        if let RuntimeError::InvalidInput(msg) = err {
            assert!(
                msg.contains("999.0"),
                "error message should mention the unsupported version, got: {msg:?}"
            );
        }
    }

    /// ADR-115 Amendment 1 §3: an archive entity carrying the reserved
    /// `khive:secret_gate` property key must be rejected before any upsert —
    /// import is a caller-controlled write path and stays reservation-only.
    #[tokio::test]
    async fn import_entity_with_reserved_secret_gate_property_is_rejected() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![ExportedEntity {
                keys: Vec::new(),
                aliases: Vec::new(),
                id: Uuid::new_v4(),
                kind: "concept".to_string(),
                entity_type: None,
                name: "ReservedKeyImport".to_string(),
                description: None,
                properties: Some(serde_json::json!({
                    "khive:secret_gate": "exempted:content-sha256-manifest-v1"
                })),
                tags: vec![],
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
            edges: vec![],
        };

        let err = rt.import_kg(&archive, &tok).await.unwrap_err();
        assert!(
            matches!(err, RuntimeError::InvalidInput(ref msg) if msg.contains("khive:secret_gate") && msg.contains("runtime-owned")),
            "expected a reservation rejection, got {err:?}"
        );

        let entities = rt.list_entities(&tok, None, None, 100, 0).await.unwrap();
        assert!(
            !entities.iter().any(|e| e.name == "ReservedKeyImport"),
            "rejected archive import must not create the entity"
        );
    }

    /// ADR-115 Amendment 1 section 3 on the keyed import route: an archive
    /// entity that carries keys and aliases is written with them in one
    /// transaction, and the reserved property is refused before that write.
    #[tokio::test]
    async fn keyed_import_entity_with_reserved_secret_gate_property_is_rejected() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![ExportedEntity {
                keys: vec!["reserved-keyed-import".to_string()],
                aliases: Vec::new(),
                id: Uuid::new_v4(),
                kind: "concept".to_string(),
                entity_type: None,
                name: "ReservedKeyedImport".to_string(),
                description: None,
                properties: Some(serde_json::json!({
                    "khive:secret_gate": "exempted:content-sha256-manifest-v1"
                })),
                tags: vec![],
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
            edges: vec![],
        };

        let err = rt.import_kg(&archive, &tok).await.unwrap_err();
        assert!(
            matches!(err, RuntimeError::InvalidInput(ref msg) if msg.contains("khive:secret_gate") && msg.contains("runtime-owned")),
            "expected a reservation rejection, got {err:?}"
        );

        let entities = rt.list_entities(&tok, None, None, 100, 0).await.unwrap();
        assert!(
            !entities.iter().any(|e| e.name == "ReservedKeyedImport"),
            "rejected keyed archive import must not create the entity"
        );
    }

    /// ADR-115 Amendment 1 §3: an archive edge carrying the reserved
    /// `khive:secret_gate` property key is rejected in the same deterministic
    /// pre-write pass as entities — edge metadata is a properties-bearing
    /// write path.
    #[tokio::test]
    async fn import_edge_with_reserved_secret_gate_property_is_rejected() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let mk = |id: Uuid, name: &str| ExportedEntity {
            keys: Vec::new(),
            aliases: Vec::new(),
            id,
            kind: "concept".to_string(),
            entity_type: None,
            name: name.to_string(),
            description: None,
            properties: None,
            tags: vec![],
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![mk(a, "EdgeGateA"), mk(b, "EdgeGateB")],
            edges: vec![ExportedEdge {
                edge_id: Uuid::new_v4(),
                source: a,
                target: b,
                relation: EdgeRelation::Extends,
                weight: 0.5,
                properties: Some(serde_json::json!({
                    "khive:secret_gate": "exempted:content-sha256-manifest-v1"
                })),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
        };

        let err = rt.import_kg(&archive, &tok).await.unwrap_err();
        assert!(
            matches!(err, RuntimeError::InvalidInput(ref msg) if msg.contains("khive:secret_gate") && msg.contains("runtime-owned")),
            "expected a reservation rejection, got {err:?}"
        );

        // The rejection happens before any write, so the archive's entities
        // must not have been created either.
        let entities = rt.list_entities(&tok, None, None, 100, 0).await.unwrap();
        assert!(
            !entities.iter().any(|e| e.name == "EdgeGateA"),
            "rejected archive import must not create any records"
        );
    }

    /// ADR-115 Amendment 1 §3: edge metadata is in the unchanged
    /// blocking-scanner class, so a credential-shaped value in edge
    /// properties fails the import in the same pre-write pass.
    #[tokio::test]
    async fn import_edge_with_credential_shaped_property_is_rejected() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let mk = |id: Uuid, name: &str| ExportedEntity {
            keys: Vec::new(),
            aliases: Vec::new(),
            id,
            kind: "concept".to_string(),
            entity_type: None,
            name: name.to_string(),
            description: None,
            properties: None,
            tags: vec![],
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![mk(a, "EdgeScanA"), mk(b, "EdgeScanB")],
            edges: vec![ExportedEdge {
                edge_id: Uuid::new_v4(),
                source: a,
                target: b,
                relation: EdgeRelation::Extends,
                weight: 0.5,
                properties: Some(serde_json::json!({
                    "api_key": "AKIAFAKEKEY1234567890"
                })),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
        };

        let err = rt.import_kg(&archive, &tok).await.unwrap_err();
        assert!(
            matches!(err, RuntimeError::SecretDetected(_)),
            "expected the blocking scanner to reject the value, got {err:?}"
        );

        let entities = rt.list_entities(&tok, None, None, 100, 0).await.unwrap();
        assert!(
            !entities.iter().any(|e| e.name == "EdgeScanA"),
            "rejected archive import must not create any records"
        );
    }

    /// 6. Invalid relation in archive → InvalidInput.
    #[test]
    fn invalid_relation_rejected_at_deserialize() {
        let json = r#"{
            "format":"khive-kg","version":"0.1","namespace":"local",
            "exported_at":"2026-01-01T00:00:00Z",
            "entities":[],
            "edges":[{"edge_id":"00000000-0000-0000-0000-000000000099",
                       "source":"00000000-0000-0000-0000-000000000001",
                       "target":"00000000-0000-0000-0000-000000000002",
                       "relation":"related_to","weight":0.5}]
        }"#;
        let result: Result<KgArchive, _> = serde_json::from_str(json);
        assert!(
            result.is_err(),
            "non-canonical relation should fail to deserialize"
        );
    }

    // ── Dangling-edge validation tests ────────────────────────────────────────

    /// 6. Edge with dangling source (source UUID not in entity table) is skipped.
    ///
    /// The archive has one entity + one edge whose source is a phantom UUID.
    /// Import succeeds, entities_imported=1, edges_imported=0, edges_skipped=1.
    #[tokio::test]
    async fn import_edge_with_dangling_source_is_skipped() {
        let phantom_source = Uuid::parse_str("deadbeef-dead-4ead-dead-deadbeefcafe").unwrap();

        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let real = rt
            .create_entity(&tok, "concept", None, "Real", None, None, vec![])
            .await
            .unwrap();

        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![ExportedEntity {
                keys: Vec::new(),
                aliases: Vec::new(),
                id: real.id,
                kind: "concept".to_string(),
                entity_type: None,
                name: "Real".to_string(),
                description: None,
                properties: None,
                tags: vec![],
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
            edges: vec![ExportedEdge {
                edge_id: Uuid::new_v4(),
                source: phantom_source,
                target: real.id,
                relation: EdgeRelation::Extends,
                weight: 1.0,
                properties: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
        };

        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 1);
        assert_eq!(
            summary.edges_imported, 0,
            "dangling source must not be imported"
        );
        assert_eq!(
            summary.edges_skipped, 1,
            "dangling source must be counted as skipped"
        );
    }

    /// 7. Edge with dangling target (target UUID not in entity table) is skipped.
    ///
    /// The archive has one entity + one edge whose target is a phantom UUID.
    /// Import succeeds, entities_imported=1, edges_imported=0, edges_skipped=1.
    #[tokio::test]
    async fn import_edge_with_dangling_target_is_skipped() {
        let phantom_target = Uuid::parse_str("cafebabe-cafe-4abe-cafe-cafebabecafe").unwrap();

        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let real = rt
            .create_entity(&tok, "concept", None, "Source", None, None, vec![])
            .await
            .unwrap();

        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![ExportedEntity {
                keys: Vec::new(),
                aliases: Vec::new(),
                id: real.id,
                kind: "concept".to_string(),
                entity_type: None,
                name: "Source".to_string(),
                description: None,
                properties: None,
                tags: vec![],
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
            edges: vec![ExportedEdge {
                edge_id: Uuid::new_v4(),
                source: real.id,
                target: phantom_target,
                relation: EdgeRelation::DependsOn,
                weight: 0.8,
                properties: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
        };

        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 1);
        assert_eq!(
            summary.edges_imported, 0,
            "dangling target must not be imported"
        );
        assert_eq!(
            summary.edges_skipped, 1,
            "dangling target must be counted as skipped"
        );
    }

    /// 8. Mixed batch: some valid edges and some dangling edges — correct counts reported.
    ///
    /// Archive has 3 entities, 2 valid edges, and 1 dangling edge (phantom target).
    /// Import succeeds with edges_imported=2, edges_skipped=1.
    #[tokio::test]
    async fn import_mixed_edges_reports_correct_counts() {
        let phantom = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();

        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let a = src
            .create_entity(&tok, "concept", None, "A", None, None, vec![])
            .await
            .unwrap();
        let b = src
            .create_entity(&tok, "concept", None, "B", None, None, vec![])
            .await
            .unwrap();
        let c = src
            .create_entity(&tok, "concept", None, "C", None, None, vec![])
            .await
            .unwrap();

        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: a.id,
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: "A".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: b.id,
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: "B".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: c.id,
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: "C".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
            ],
            edges: vec![
                ExportedEdge {
                    edge_id: Uuid::new_v4(),
                    source: a.id,
                    target: b.id,
                    relation: EdgeRelation::Extends,
                    weight: 1.0,
                    properties: None,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                ExportedEdge {
                    edge_id: Uuid::new_v4(),
                    source: b.id,
                    target: c.id,
                    // #1235: concept->concept is not in depends_on's endpoint
                    // contract; use variant_of (concept->concept is valid) so
                    // this fixture exercises "one dangling edge skipped" only,
                    // not an endpoint-contract violation this test isn't about.
                    relation: EdgeRelation::VariantOf,
                    weight: 0.9,
                    properties: None,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                ExportedEdge {
                    edge_id: Uuid::new_v4(),
                    source: a.id,
                    target: phantom,
                    relation: EdgeRelation::Enables,
                    weight: 0.5,
                    properties: None,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
            ],
        };

        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 3);
        assert_eq!(
            summary.edges_imported, 2,
            "only valid edges must be imported"
        );
        assert_eq!(
            summary.edges_skipped, 1,
            "one dangling edge must be reported"
        );
    }

    /// 9. All-valid edges produce edges_skipped=0 (no regression on the happy path).
    #[tokio::test]
    async fn import_all_valid_edges_reports_zero_skipped() {
        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let e1 = src
            .create_entity(&tok, "concept", None, "E1", None, None, vec![])
            .await
            .unwrap();
        let e2 = src
            .create_entity(&tok, "concept", None, "E2", None, None, vec![])
            .await
            .unwrap();
        src.link(&tok, e1.id, e2.id, EdgeRelation::VariantOf, 0.7, None)
            .await
            .unwrap();

        let archive = src.export_kg(&tok).await.unwrap();
        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.edges_imported, 1);
        assert_eq!(
            summary.edges_skipped, 0,
            "no edges should be skipped when all endpoints exist"
        );
    }

    /// #1235: an edge whose (source kind, relation, target kind) triple violates the
    /// endpoint contract (here: `precedes` between two `concept` entities — `precedes`
    /// is restricted to document/dataset/artifact/service/project pairs) must be
    /// skipped by import the same way a dangling endpoint is, not written straight
    /// through with `graph.upsert_edge`.
    #[tokio::test]
    async fn import_edge_violating_endpoint_contract_is_skipped() {
        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let e1 = src
            .create_entity(&tok, "concept", None, "E1", None, None, vec![])
            .await
            .unwrap();
        let e2 = src
            .create_entity(&tok, "concept", None, "E2", None, None, vec![])
            .await
            .unwrap();

        let archive = KgArchive {
            format: "khive-kg".to_string(),
            version: "0.1".to_string(),
            namespace: "local".to_string(),
            exported_at: Utc::now(),
            entities: vec![
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: e1.id,
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: "E1".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                ExportedEntity {
                    keys: Vec::new(),
                    aliases: Vec::new(),
                    id: e2.id,
                    kind: "concept".to_string(),
                    entity_type: None,
                    name: "E2".to_string(),
                    description: None,
                    properties: None,
                    tags: vec![],
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
            ],
            edges: vec![ExportedEdge {
                edge_id: Uuid::new_v4(),
                source: e1.id,
                target: e2.id,
                relation: EdgeRelation::Precedes,
                weight: 1.0,
                properties: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            }],
        };

        let dst = make_rt().await;
        let summary = dst.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 2);
        assert_eq!(
            summary.edges_imported, 0,
            "an endpoint-contract-violating edge must not be imported"
        );
        assert_eq!(
            summary.edges_skipped, 1,
            "an endpoint-contract-violating edge must be counted as skipped"
        );
        assert!(
            dst.neighbors(
                &tok,
                e1.id,
                khive_storage::types::Direction::Out,
                None,
                None
            )
            .await
            .unwrap()
            .is_empty(),
            "the contract-violating edge must not exist in the destination graph"
        );
    }

    // ── edge_id contract tests ────────────────────────────────────────────────

    /// 10. export_kg sets edge_id in the archive to the LinkId returned by link.
    #[tokio::test]
    async fn export_kg_preserves_edge_id() {
        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let a = rt
            .create_entity(&tok, "concept", None, "Alpha", None, None, vec![])
            .await
            .unwrap();
        let b = rt
            .create_entity(&tok, "concept", None, "Beta", None, None, vec![])
            .await
            .unwrap();
        let stored_edge = rt
            .link(&tok, a.id, b.id, EdgeRelation::Extends, 1.0, None)
            .await
            .unwrap();
        let stored_id: Uuid = stored_edge.id.into();

        let archive = rt.export_kg(&tok).await.unwrap();
        assert_eq!(archive.edges.len(), 1);
        assert_eq!(
            archive.edges[0].edge_id, stored_id,
            "exported edge_id must equal the LinkId returned by link"
        );
    }

    /// 11. import_kg writes the archive edge identity and timestamps exactly.
    #[tokio::test]
    async fn import_kg_persists_edge_id_and_timestamps() {
        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let a = src
            .create_entity(&tok, "concept", None, "Alpha", None, None, vec![])
            .await
            .unwrap();
        let b = src
            .create_entity(&tok, "concept", None, "Beta", None, None, vec![])
            .await
            .unwrap();
        let stored_edge = src
            .link(&tok, a.id, b.id, EdgeRelation::Extends, 1.0, None)
            .await
            .unwrap();
        let original_id: Uuid = stored_edge.id.into();

        let expected_created = chrono::DateTime::parse_from_rfc3339("2026-03-03T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let expected_updated = chrono::DateTime::parse_from_rfc3339("2026-04-04T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut archive = src.export_kg(&tok).await.unwrap();
        archive.edges[0].created_at = expected_created;
        archive.edges[0].updated_at = expected_updated;
        archive.edges[0].properties = Some(serde_json::json!({"confidence": 0.95}));
        let dst = make_rt().await;
        dst.import_kg(&archive, &tok).await.unwrap();

        let imported_edge = dst.get_edge(&tok, original_id).await.unwrap();
        assert!(
            imported_edge.is_some(),
            "imported edge must be retrievable by the original edge_id"
        );
        let imported_edge = imported_edge.unwrap();
        assert_eq!(
            Uuid::from(imported_edge.id),
            original_id,
            "stored edge id must equal the archive edge_id"
        );
        assert_eq!(
            imported_edge.created_at, expected_created,
            "present edge created_at must not be replaced with import time"
        );
        assert_eq!(
            imported_edge.updated_at, expected_updated,
            "present edge updated_at must not be replaced with created_at or import time"
        );
        assert_eq!(
            imported_edge.metadata,
            Some(serde_json::json!({"confidence": 0.95})),
            "edge properties must persist as storage metadata"
        );

        let reexported = dst.export_kg(&tok).await.unwrap();
        assert_eq!(
            reexported.edges[0].properties,
            Some(serde_json::json!({"confidence": 0.95})),
            "edge metadata must re-export as portable properties"
        );
    }

    /// 12. Old archive (no edge_id field) deserializes, imports, and re-exports with the
    ///     same generated UUID — proving the generated ID survives the full round trip.
    ///
    ///     The fixture includes two entities so the edge is not skipped during import.
    #[tokio::test]
    async fn old_archive_missing_edge_id_round_trips() {
        let src_id = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let tgt_id = Uuid::parse_str("00000000-0000-0000-0000-000000000002").unwrap();

        // Simulate a pre-0.2 archive JSON where the edge lacks an edge_id field.
        let json = format!(
            r#"{{
                "format": "khive-kg",
                "version": "0.1",
                "namespace": "local",
                "exported_at": "2026-01-01T00:00:00Z",
                "entities": [
                    {{"id":"{src_id}","kind":"concept","name":"SrcNode","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}},
                    {{"id":"{tgt_id}","kind":"concept","name":"TgtNode","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z"}}
                ],
                "edges": [
                    {{
                        "source": "{src_id}",
                        "target": "{tgt_id}",
                        "relation": "extends",
                        "weight": 0.9
                    }}
                ]
            }}"#
        );

        // serde(default) must assign a fresh non-nil UUID when edge_id is absent.
        let archive: KgArchive = serde_json::from_str(&json)
            .expect("old archive without edge_id must deserialize successfully");
        assert_eq!(archive.edges.len(), 1);
        let generated_id = archive.edges[0].edge_id;
        assert_ne!(
            generated_id,
            Uuid::nil(),
            "missing edge_id in old archive must get a fresh non-nil UUID"
        );

        let rt = make_rt().await;
        let tok = NamespaceToken::local();
        let summary = rt.import_kg(&archive, &tok).await.unwrap();
        assert_eq!(summary.entities_imported, 2);
        assert_eq!(
            summary.edges_imported, 1,
            "edge must be imported when both endpoints exist"
        );

        let stored = rt.get_edge(&tok, generated_id).await.unwrap();
        assert!(
            stored.is_some(),
            "imported edge must be retrievable by the generated edge_id"
        );
        assert_eq!(
            Uuid::from(stored.unwrap().id),
            generated_id,
            "stored edge id must equal the generated edge_id"
        );

        let re_archive = rt.export_kg(&tok).await.unwrap();
        assert_eq!(re_archive.edges.len(), 1);
        assert_eq!(
            re_archive.edges[0].edge_id, generated_id,
            "re-exported edge_id must equal the ID generated on first import"
        );
    }

    /// 13. Explicit export → import → export equality: the edge_id is unchanged across
    ///     a full round trip when the source archive already contains an edge_id.
    ///
    ///     Verifies by (source, target, relation) key that re-export emits the original ID.
    #[tokio::test]
    async fn export_import_export_edge_id_equality() {
        let src = make_rt().await;
        let tok = NamespaceToken::local();
        let a = src
            .create_entity(&tok, "concept", None, "NodeA", None, None, vec![])
            .await
            .unwrap();
        let b = src
            .create_entity(&tok, "concept", None, "NodeB", None, None, vec![])
            .await
            .unwrap();
        let stored = src
            .link(&tok, a.id, b.id, EdgeRelation::Extends, 1.0, None)
            .await
            .unwrap();
        let original_edge_id: Uuid = stored.id.into();

        let archive1 = src.export_kg(&tok).await.unwrap();
        assert_eq!(archive1.edges.len(), 1);
        assert_eq!(
            archive1.edges[0].edge_id, original_edge_id,
            "first export must carry the stored edge_id"
        );

        let dst = make_rt().await;
        dst.import_kg(&archive1, &tok).await.unwrap();

        let archive2 = dst.export_kg(&tok).await.unwrap();
        assert_eq!(archive2.edges.len(), 1);

        let re_edge = archive2
            .edges
            .iter()
            .find(|e| e.source == a.id && e.target == b.id && e.relation == EdgeRelation::Extends)
            .expect(
                "re-exported archive must contain the original edge by (source,target,relation)",
            );
        assert_eq!(
            re_edge.edge_id, original_edge_id,
            "edge_id must be identical across export → import → export"
        );
    }

    // Skipped-edge details retain archive identity, order and the original refusal.
    fn skip_report_entity(id: Uuid, name: &str) -> ExportedEntity {
        let timestamp = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        ExportedEntity {
            keys: Vec::new(),
            aliases: Vec::new(),
            id,
            kind: "document".into(),
            entity_type: None,
            name: name.into(),
            description: None,
            properties: None,
            tags: vec![],
            created_at: timestamp,
            updated_at: timestamp,
        }
    }

    fn skip_report_edge(
        id: u128,
        source: Uuid,
        target: Uuid,
        relation: EdgeRelation,
    ) -> ExportedEdge {
        let timestamp = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        ExportedEdge {
            edge_id: Uuid::from_u128(id),
            source,
            target,
            relation,
            weight: 0.7,
            properties: None,
            created_at: timestamp,
            updated_at: timestamp,
        }
    }

    fn skip_report_archive(entities: Vec<ExportedEntity>, edges: Vec<ExportedEdge>) -> KgArchive {
        KgArchive {
            format: "khive-kg".into(),
            version: "0.1".into(),
            namespace: "local".into(),
            exported_at: Utc::now(),
            entities,
            edges,
        }
    }

    #[tokio::test]
    async fn skipped_edge_details_cover_three_causes_and_retain_the_valid_edge() {
        let runtime = make_rt().await;
        let token = NamespaceToken::local();
        let source = Uuid::from_u128(1);
        let target = Uuid::from_u128(2);
        let absent = Uuid::from_u128(3);
        let mut valid = skip_report_edge(101, source, target, EdgeRelation::LinksTo);
        valid.properties = Some(serde_json::json!({"retained": true}));
        let archive = skip_report_archive(
            vec![
                skip_report_entity(source, "Source"),
                skip_report_entity(target, "Target"),
            ],
            vec![
                skip_report_edge(100, absent, source, EdgeRelation::LinksTo),
                valid.clone(),
                skip_report_edge(102, source, absent, EdgeRelation::DependsOn),
                skip_report_edge(103, source, target, EdgeRelation::Annotates),
            ],
        );
        let summary = runtime.import_kg(&archive, &token).await.unwrap();
        let expected = vec![
            ImportSkippedEdge {
                edge_id: Uuid::from_u128(100),
                source: absent,
                target: source,
                relation: EdgeRelation::LinksTo,
                cause: ImportEdgeSkipCause::MissingSource,
                error: None,
            },
            ImportSkippedEdge {
                edge_id: Uuid::from_u128(102),
                source,
                target: absent,
                relation: EdgeRelation::DependsOn,
                cause: ImportEdgeSkipCause::MissingTarget,
                error: None,
            },
            ImportSkippedEdge {
                edge_id: Uuid::from_u128(103),
                source,
                target,
                relation: EdgeRelation::Annotates,
                cause: ImportEdgeSkipCause::EndpointContract,
                error: Some(format!(
                    "invalid input: annotates source {source} must be a note"
                )),
            },
        ];
        assert_eq!(summary.entities_imported, 2);
        assert_eq!(summary.edges_imported, 1);
        assert_eq!(summary.edges_skipped, 3);
        assert_eq!(summary.skipped_edges, expected);
        let wire = serde_json::to_value(&summary).unwrap();
        assert_eq!(
            wire["skipped_edges"],
            serde_json::json!([
                {"edge_id":Uuid::from_u128(100),"source":absent,"target":source,
                 "relation":"links_to","cause":"missing_source"},
                {"edge_id":Uuid::from_u128(102),"source":source,"target":absent,
                 "relation":"depends_on","cause":"missing_target"},
                {"edge_id":Uuid::from_u128(103),"source":source,"target":target,
                 "relation":"annotates","cause":"endpoint_contract",
                 "error":format!("invalid input: annotates source {source} must be a note")}
            ])
        );
        let decoded: ImportSummary = serde_json::from_value(wire).unwrap();
        assert_eq!(decoded.skipped_edges, expected);
        assert_eq!(decoded.edges_skipped, 3);
        for id in [100, 102, 103] {
            assert!(runtime
                .get_edge(&token, Uuid::from_u128(id))
                .await
                .unwrap()
                .is_none());
        }
        let stored = runtime
            .get_edge(&token, valid.edge_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Uuid::from(stored.id), valid.edge_id);
        assert_eq!(stored.source_id, source);
        assert_eq!(stored.target_id, target);
        assert_eq!(stored.relation, EdgeRelation::LinksTo);
        assert_eq!(stored.metadata, valid.properties);
        assert_eq!(stored.created_at, valid.created_at);
        assert_eq!(stored.updated_at, valid.updated_at);
        let exported = runtime.export_kg(&token).await.unwrap();
        assert_eq!(exported.edges.len(), 1);
        assert_eq!(exported.edges[0].edge_id, valid.edge_id);
    }

    #[tokio::test]
    async fn skipped_edge_details_preserve_duplicates_order_and_both_missing_precedence() {
        let runtime = make_rt().await;
        let token = NamespaceToken::local();
        let present = Uuid::from_u128(1);
        let absent = Uuid::from_u128(3);
        let other_absent = Uuid::from_u128(4);
        let repeated = skip_report_edge(111, absent, present, EdgeRelation::LinksTo);
        let archive = skip_report_archive(
            vec![skip_report_entity(present, "Present")],
            vec![
                skip_report_edge(110, present, absent, EdgeRelation::DependsOn),
                repeated.clone(),
                skip_report_edge(112, absent, present, EdgeRelation::LinksTo),
                repeated,
                skip_report_edge(113, absent, other_absent, EdgeRelation::Extends),
            ],
        );
        let summary = runtime.import_kg(&archive, &token).await.unwrap();
        assert_eq!(summary.edges_imported, 0);
        assert_eq!(summary.edges_skipped, 5);
        assert_eq!(
            summary.skipped_edges,
            vec![
                ImportSkippedEdge {
                    edge_id: Uuid::from_u128(110),
                    source: present,
                    target: absent,
                    relation: EdgeRelation::DependsOn,
                    cause: ImportEdgeSkipCause::MissingTarget,
                    error: None,
                },
                ImportSkippedEdge {
                    edge_id: Uuid::from_u128(111),
                    source: absent,
                    target: present,
                    relation: EdgeRelation::LinksTo,
                    cause: ImportEdgeSkipCause::MissingSource,
                    error: None,
                },
                ImportSkippedEdge {
                    edge_id: Uuid::from_u128(112),
                    source: absent,
                    target: present,
                    relation: EdgeRelation::LinksTo,
                    cause: ImportEdgeSkipCause::MissingSource,
                    error: None,
                },
                ImportSkippedEdge {
                    edge_id: Uuid::from_u128(111),
                    source: absent,
                    target: present,
                    relation: EdgeRelation::LinksTo,
                    cause: ImportEdgeSkipCause::MissingSource,
                    error: None,
                },
                ImportSkippedEdge {
                    edge_id: Uuid::from_u128(113),
                    source: absent,
                    target: other_absent,
                    relation: EdgeRelation::Extends,
                    cause: ImportEdgeSkipCause::MissingSource,
                    error: None,
                },
            ]
        );
        assert!(runtime.export_kg(&token).await.unwrap().edges.is_empty());
    }

    #[tokio::test]
    async fn successful_imports_without_skips_keep_the_previous_json_shape() {
        let token = NamespaceToken::local();
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        for (archive, entities, edges) in [
            (skip_report_archive(vec![], vec![]), 0, 0),
            (
                skip_report_archive(
                    vec![skip_report_entity(a, "A"), skip_report_entity(b, "B")],
                    vec![skip_report_edge(101, a, b, EdgeRelation::LinksTo)],
                ),
                2,
                1,
            ),
        ] {
            let runtime = make_rt().await;
            let summary = runtime.import_kg(&archive, &token).await.unwrap();
            assert!(summary.skipped_edges.is_empty());
            assert_eq!(summary.edges_skipped, 0);
            assert_eq!(
                serde_json::to_value(&summary).unwrap(),
                serde_json::json!({
                    "entities_imported":entities,"edges_imported":edges,"edges_skipped":0,
                    "embedding_truncation":{"truncated":0,"discarded_bytes":0}
                })
            );
        }
    }

    #[test]
    fn historical_summary_counts_do_not_invent_skipped_edge_details() {
        for count in [0, 2] {
            let old = serde_json::json!({
                "entities_imported":1,"edges_imported":0,"edges_skipped":count
            });
            let summary: ImportSummary = serde_json::from_value(old).unwrap();
            assert_eq!(summary.edges_skipped, count);
            assert!(summary.skipped_edges.is_empty());
            assert_eq!(
                serde_json::to_value(summary).unwrap(),
                serde_json::json!({
                    "entities_imported":1,"edges_imported":0,"edges_skipped":count,
                    "embedding_truncation":{"truncated":0,"discarded_bytes":0}
                })
            );
        }
    }

    #[test]
    fn skipped_edge_cause_spellings_are_closed_and_error_is_preserved_verbatim() {
        let wire = serde_json::json!({
            "edge_id":"00000000-0000-0000-0000-000000000103",
            "source":"00000000-0000-0000-0000-000000000001",
            "target":"00000000-0000-0000-0000-000000000002",
            "relation":"annotates","cause":"endpoint_contract",
            "error":"not found: link target changed during endpoint validation"
        });
        let detail: ImportSkippedEdge = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(detail.cause, ImportEdgeSkipCause::EndpointContract);
        assert_eq!(
            detail.error.as_deref(),
            Some("not found: link target changed during endpoint validation")
        );
        assert_eq!(serde_json::to_value(detail).unwrap(), wire);
        let mut invalid = wire;
        invalid["cause"] = serde_json::json!("storage_failure");
        assert!(serde_json::from_value::<ImportSkippedEdge>(invalid).is_err());
    }
}
