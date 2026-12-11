//! ADR-044 A7: authoritative same-pool entity eligibility for exact search.

use std::collections::BTreeSet;
use std::time::Instant;

use khive_storage::{
    StorageCapability, StorageError, StorageResult, VectorMetadataFilter, VectorSearchRequest,
};
use khive_types::SubstrateKind;

use super::SqliteVecStore;

/// `None` at the call site means unfiltered. Within an active filter, `None`
/// means an unrestricted selector and `Some("[]")` means a disjoint selection.
pub(super) struct EntityFilter {
    namespace: String,
    kinds: Option<String>,
    types: Option<String>,
    namespace_allowed: bool,
}

pub(super) struct Population {
    pub ids_json: String,
    pub physical_vectors: u64,
    pub eligible_entities: u64,
    pub eligible_vectors: u64,
    pub eligibility_micros: u128,
}

pub(super) struct Metrics {
    pub physical_vectors: u64,
    pub eligible_entities: u64,
    pub eligible_vectors: u64,
    pub eligibility_micros: u128,
    pub dimensions: usize,
    pub started: Instant,
    pub search_started: Instant,
}

impl Metrics {
    pub fn emit(&self, attempts: u32, fallback: &str, outcome: &str) {
        tracing::trace!(
            target: "khive_db::stores::vectors::entity_filter",
            physical_vectors = self.physical_vectors,
            eligible_entities = self.eligible_entities,
            eligible_vectors = self.eligible_vectors,
            dimensions = self.dimensions,
            knn_attempts = attempts,
            scalar_fallback = fallback,
            eligibility_micros = self.eligibility_micros as u64,
            search_micros = self.search_started.elapsed().as_micros() as u64,
            total_micros = self.started.elapsed().as_micros() as u64,
            outcome,
            "entity-filtered exact vector search finished"
        );
    }
}

fn unsupported(message: &str) -> StorageError {
    StorageError::Unsupported {
        capability: StorageCapability::Vectors,
        operation: "vec_search".into(),
        message: message.into(),
    }
}

fn intersection(left: &[String], right: &[String]) -> StorageResult<Option<String>> {
    let values: Option<BTreeSet<&str>> = match (left.is_empty(), right.is_empty()) {
        (true, true) => None,
        (false, true) => Some(left.iter().map(String::as_str).collect()),
        (true, false) => Some(right.iter().map(String::as_str).collect()),
        (false, false) => {
            let right: BTreeSet<_> = right.iter().map(String::as_str).collect();
            Some(
                left.iter()
                    .map(String::as_str)
                    .filter(|name| right.contains(name))
                    .collect(),
            )
        }
    };
    values
        .map(|values| {
            serde_json::to_string(&values).map_err(|error| {
                StorageError::driver(StorageCapability::Vectors, "vec_search", error)
            })
        })
        .transpose()
}

impl EntityFilter {
    pub fn prepare(
        store: &SqliteVecStore,
        request: &VectorSearchRequest,
        explicit: &VectorMetadataFilter,
    ) -> StorageResult<Option<Self>> {
        let empty = VectorMetadataFilter::default();
        let carried = request.filter.as_ref().unwrap_or(&empty);
        if carried.is_empty() && explicit.is_empty() {
            return Ok(None);
        }
        // Validate both original sources before binding checks or intersection.
        // Unsupported predicates cannot disappear into an empty intersection.
        for source in [carried, explicit] {
            if source.is_empty() {
                continue;
            }
            if request.kind != Some(SubstrateKind::Entity) {
                return Err(unsupported(
                    "entity filtering requires an Entity search request",
                ));
            }
            if source
                .kinds
                .iter()
                .any(|kind| *kind != SubstrateKind::Entity)
            {
                return Err(unsupported(
                    "entity filtering does not support non-Entity substrate predicates",
                ));
            }
            if !source.property_filters.is_empty() {
                return Err(unsupported(
                    "entity filtering does not support property predicates",
                ));
            }
        }
        if !store.entity_source_bound {
            return Err(unsupported(
                "entity filtering requires the backend's same-pool entity-source binding",
            ));
        }
        let namespace = request
            .namespace
            .as_ref()
            .unwrap_or(&store.namespace)
            .clone();
        let namespace_allowed = [carried, explicit]
            .iter()
            .all(|source| source.namespaces.is_empty() || source.namespaces.contains(&namespace));
        Ok(Some(Self {
            namespace,
            kinds: intersection(&carried.entity_kinds, &explicit.entity_kinds)?,
            types: intersection(&carried.entity_types, &explicit.entity_types)?,
            namespace_allowed,
        }))
    }

    /// All SQL runs in the caller's one read snapshot. JSON aggregation avoids
    /// one bind parameter per ID and stays inside SQLite's cancellation scope.
    /// Physical presence deliberately has no vector namespace/model/field
    /// predicate: those independent predicates belong to the returned query.
    /// Presence is read from sqlite-vec's `{table}_rowids` map, the table its
    /// text-ID-to-rowid mapping consults, through that map's unique `id`
    /// index. Reading the same set by scanning the virtual table and joining
    /// it costs several milliseconds more per search at 12,000 rows. The map is
    /// sqlite-vec's own shadow table, not a contract: its shape was read from
    /// sqlite-vec 0.1.9 as `{table}_rowids(rowid INTEGER PRIMARY KEY
    /// AUTOINCREMENT, id TEXT UNIQUE NOT NULL, chunk_id INTEGER, chunk_offset
    /// INTEGER)`, and a test compares this stage with a scan of the virtual
    /// table on the same store, so a changed shadow schema fails there.
    pub fn population(
        &self,
        conn: &rusqlite::Connection,
        table: &str,
    ) -> rusqlite::Result<Population> {
        let started = Instant::now();
        let sql = format!(
            "WITH eligible AS MATERIALIZED (\
                SELECT id FROM entities WHERE namespace = ?1 AND deleted_at IS NULL \
                AND (?2 IS NULL OR kind IN (SELECT value FROM json_each(?2))) \
                AND (?3 IS NULL OR entity_type IN (SELECT value FROM json_each(?3))) \
                AND ?4\
             ), \
             matched AS MATERIALIZED (\
                SELECT id FROM eligible WHERE id IN (SELECT id FROM {table}_rowids) \
                ORDER BY id\
             ) \
             SELECT (SELECT COUNT(*) FROM {table}_rowids), \
                    (SELECT COUNT(*) FROM eligible), \
                    (SELECT COUNT(*) FROM matched), \
                    (SELECT json_group_array(id) FROM matched)"
        );
        conn.query_row(
            &sql,
            rusqlite::params![
                &self.namespace,
                self.kinds.as_deref(),
                self.types.as_deref(),
                self.namespace_allowed,
            ],
            |row| {
                // SQLite counts are signed integers; a negative one is refused.
                let count = |index: usize| -> rusqlite::Result<u64> {
                    let value: i64 = row.get(index)?;
                    u64::try_from(value).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            index,
                            rusqlite::types::Type::Integer,
                            Box::new(e),
                        )
                    })
                };
                Ok(Population {
                    physical_vectors: count(0)?,
                    eligible_entities: count(1)?,
                    eligible_vectors: count(2)?,
                    ids_json: row.get(3)?,
                    eligibility_micros: started.elapsed().as_micros(),
                })
            },
        )
    }
}

/// The unfiltered clause is returned byte-for-byte. Both filtered MATCH and
/// scalar SQL consume this same single primary-key IN restriction.
pub(super) fn row_clause(existing: &str, active: bool) -> String {
    if active {
        format!("{existing} AND subject_id IN (SELECT value FROM json_each(?6))")
    } else {
        existing.to_owned()
    }
}
