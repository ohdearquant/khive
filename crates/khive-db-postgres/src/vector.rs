//! [`VectorStore`] and [`VectorStoreFactory`] on Postgres using pgvector (ADR-228).
//!
//! Each `(model_key, dimensions)` pair owns one schema-qualified table created lazily on the
//! first write inside a transaction, carrying a fixed `vector(N)` column and an HNSW cosine
//! distance index (`vector_cosine_ops`). Keeping one table per `(model_key, dimensions)` lets
//! several embedding models of different widths coexist inside one logical Postgres schema while
//! keeping the fixed dimension pgvector requires for HNSW indexing.
//!
//! Default searches through [`VectorStore::search`], [`VectorStore::search_with_filter`], and
//! [`VectorStore::search_batch`] are exact: they keep index scans enabled so the btree index on
//! `(namespace, embedding_model, kind, subject_id)` still narrows candidate rows, while ordering
//! by `((embedding <=> $query) + 0) ASC, subject_id ASC` so the planner cannot serve the order
//! from the approximate HNSW index. Scores are computed from the plain `embedding <=> $query`
//! distance. The HNSW index remains maintained and is available through the explicit opt-in
//! approximate methods [`PostgresVectorStore::search_approximate_hnsw`] and
//! [`PostgresVectorStore::search_approximate_hnsw_with_filter`], which order by the bare
//! `embedding <=> $query` expression.
//!
//! Cosine distance (`<=>`, range `[0.0, 2.0]`) is converted through
//! [`khive_score::try_cosine_score_with_f32_tolerance`] into a [`DeterministicScore`] in
//! `[-1.0, 1.0]` where higher is closer (`1.0` identical, `0.0` orthogonal, `-1.0` opposite),
//! matching the SQLite backend's score convention and `(score DESC, subject_id ASC)` tie order.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use khive_score::{cmp_desc_then_id, try_cosine_score_with_f32_tolerance, DeterministicScore};
use khive_storage::types::VectorProvenance;
use khive_storage::{
    encode_f32_native, now_micros, BatchWriteErrorClass, BatchWriteRetryability, BatchWriteSummary,
    ContentRef, IndexRebuildScope, StorageCapability, StorageError, StorageResult, SubstrateKind,
    VectorIndexKind, VectorMetadataFilter, VectorRecord, VectorScanEntry, VectorScanPage,
    VectorScanRequest, VectorSearchHit, VectorSearchRequest, VectorStore, VectorStoreCapabilities,
    VectorStoreFactory, VectorStoreInfo,
};
use postgres_types::ToSql;
use sha2::{Digest, Sha256};
use tokio_postgres::types::Type;
use tokio_postgres::{Row, Transaction};
use uuid::Uuid;

use crate::schema::quote_ident;
use crate::store::check_writable;
use crate::stores::PostgresStores;

const CAPABILITY: StorageCapability = StorageCapability::Vectors;

/// Maximum vector width pgvector supports on an HNSW index over `vector(N)`.
pub(crate) const MAX_HNSW_DIMENSIONS: usize = 2000;

/// Maximum Postgres identifier length in bytes (`NAMEDATALEN - 1`).
const MAX_PG_IDENT_BYTES: usize = 63;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

fn invalid_input(operation: &'static str, message: impl Into<String>) -> StorageError {
    StorageError::InvalidInput {
        capability: CAPABILITY,
        operation: operation.into(),
        message: message.into(),
    }
}

fn unsupported(operation: &'static str, message: impl Into<String>) -> StorageError {
    StorageError::Unsupported {
        capability: CAPABILITY,
        operation: operation.into(),
        message: message.into(),
    }
}

fn undecodable(operation: &'static str, column: &str, error: impl fmt::Display) -> StorageError {
    StorageError::driver(
        CAPABILITY,
        operation,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("vectors.{column}: {error}"),
        ),
    )
}

fn parse_uuid(operation: &'static str, column: &str, text: &str) -> StorageResult<Uuid> {
    Uuid::parse_str(text).map_err(|error| undecodable(operation, column, error))
}

fn non_finite_index(data: &[f32]) -> Option<usize> {
    data.iter().position(|v| !v.is_finite())
}

fn non_finite_vector_error(operation: &'static str, idx: usize, value: f32) -> StorageError {
    invalid_input(
        operation,
        format!(
            "non-finite value at index {idx}: {value} \
             (NaN/Inf values corrupt distance computations)"
        ),
    )
}

/// Reject case aliases before deriving the physical table and index names.
fn validate_model_key(model_key: &str) -> StorageResult<()> {
    if model_key.is_empty()
        || !model_key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(invalid_input(
            "vectors_for_namespace",
            format!(
                "invalid model_key '{model_key}': must be non-empty and contain only \
                 lowercase ASCII letters, digits and underscores"
            ),
        ));
    }
    Ok(())
}

fn validate_embedding_model(embedding_model: &str) -> StorageResult<()> {
    if embedding_model.is_empty() {
        return Err(invalid_input(
            "vectors_for_namespace",
            "embedding_model must be non-empty",
        ));
    }
    Ok(())
}

fn validate_dimensions(model_key: &str, dimensions: usize) -> StorageResult<()> {
    if dimensions == 0 {
        return Err(invalid_input(
            "vectors_for_namespace",
            format!("model '{model_key}' has invalid vector dimensions 0: must be at least 1"),
        ));
    }
    if dimensions > MAX_HNSW_DIMENSIONS {
        return Err(unsupported(
            "vectors_for_namespace",
            format!(
                "model '{model_key}' requested {dimensions} dimensions, which exceeds the \
                 pgvector HNSW limit of {MAX_HNSW_DIMENSIONS}"
            ),
        ));
    }
    Ok(())
}

fn validate_namespace(namespace: &str) -> StorageResult<String> {
    let trimmed = namespace.trim();
    if trimmed.is_empty() {
        return Err(invalid_input(
            "vectors_for_namespace",
            "vector store namespace must be non-empty",
        ));
    }
    Ok(trimmed.to_owned())
}

fn short_hex_hash(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    format!("{:x}", digest)[..16].to_owned()
}

/// Deterministic lowercase Postgres table name for `(model_key, dimensions)`, bounded to 63 bytes.
pub(crate) fn vector_table_name(model_key: &str, dimensions: usize) -> String {
    let direct = format!("vec_{model_key}_{dimensions}");
    if direct.len() <= MAX_PG_IDENT_BYTES {
        return direct;
    }
    let dims = dimensions.to_string();
    let hash = short_hex_hash(&format!("{model_key}:{dimensions}"));
    // "vec_" (4) + prefix + "_" (1) + hash (16) + "_" (1) + dims
    let fixed = 4 + 1 + hash.len() + 1 + dims.len();
    let prefix_len = MAX_PG_IDENT_BYTES
        .saturating_sub(fixed)
        .min(model_key.len());
    format!("vec_{}_{hash}_{dims}", &model_key[..prefix_len])
}

/// Deterministic lowercase Postgres index name for `(table_name, suffix)`, bounded to 63 bytes.
pub(crate) fn vector_index_name(table_name: &str, suffix: &str) -> String {
    let direct = format!("idx_{table_name}_{suffix}");
    if direct.len() <= MAX_PG_IDENT_BYTES {
        return direct;
    }
    let hash = short_hex_hash(&format!("{table_name}:{suffix}"));
    // "idx_" (4) + prefix + "_" (1) + hash (16) + "_" (1) + suffix
    let fixed = 4 + 1 + hash.len() + 1 + suffix.len();
    let prefix_len = MAX_PG_IDENT_BYTES
        .saturating_sub(fixed)
        .min(table_name.len());
    format!("idx_{}_{hash}_{suffix}", &table_name[..prefix_len])
}

/// Transaction-scoped advisory lock key for creating one `(schema, table_name)` vector table.
fn vector_table_advisory_key(schema: &str, table_name: &str) -> i64 {
    let digest =
        Sha256::digest(format!("khive-db-postgres/vector-table/{schema}/{table_name}").as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(bytes)
}

/// Convert pgvector cosine distance (`<=>`, in `[0.0, 2.0]`) to the canonical score contract
/// (`[-1.0, 1.0]`, higher is closer).
pub(crate) fn pg_cosine_score(
    distance: f64,
    operation: &'static str,
) -> StorageResult<DeterministicScore> {
    try_cosine_score_with_f32_tolerance(distance).map_err(|error| {
        StorageError::driver(
            CAPABILITY,
            operation,
            std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()),
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchExecutionMode {
    Exact,
    ApproximateHnsw,
}

/// A pgvector-backed [`VectorStore`] bound to one `(model_key, embedding_model, dimensions, namespace)`.
#[derive(Clone)]
pub struct PostgresVectorStore {
    stores: PostgresStores,
    model_key: String,
    embedding_model: String,
    dimensions: usize,
    namespace: String,
    table_name: String,
    meta_index_name: String,
    hnsw_index_name: String,
}

impl fmt::Debug for PostgresVectorStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresVectorStore")
            .field("identity", &self.stores.identity())
            .field("model_key", &self.model_key)
            .field("embedding_model", &self.embedding_model)
            .field("dimensions", &self.dimensions)
            .field("namespace", &self.namespace)
            .field("table_name", &self.table_name)
            .finish()
    }
}

impl PostgresStores {
    /// Open a pgvector-backed [`PostgresVectorStore`] scoped to one embedding model, width and
    /// default namespace. The model key must match `[a-z0-9_]+`. The table and HNSW index
    /// are created lazily on first write inside a transaction.
    pub fn vector_store(
        &self,
        model_key: &str,
        embedding_model: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<PostgresVectorStore> {
        validate_model_key(model_key)?;
        validate_embedding_model(embedding_model)?;
        validate_dimensions(model_key, dimensions)?;
        let namespace = validate_namespace(namespace)?;
        let table_name = vector_table_name(model_key, dimensions);
        let meta_index_name = vector_index_name(&table_name, "meta");
        let hnsw_index_name = vector_index_name(&table_name, "hnsw");
        Ok(PostgresVectorStore {
            stores: self.clone(),
            model_key: model_key.to_owned(),
            embedding_model: embedding_model.to_owned(),
            dimensions,
            namespace,
            table_name,
            meta_index_name,
            hnsw_index_name,
        })
    }
}

impl VectorStoreFactory for PostgresStores {
    fn open(
        &self,
        model_key: &str,
        embedding_model: &str,
        dimensions: usize,
        namespace: &str,
    ) -> StorageResult<Arc<dyn VectorStore>> {
        let store = self.vector_store(model_key, embedding_model, dimensions, namespace)?;
        Ok(Arc::new(store))
    }
}

struct VectorRowRef<'a> {
    subject_id: Uuid,
    namespace: &'a str,
    kind: &'a str,
    field: &'a str,
    embedding_model: &'a str,
    embedding: &'a [f32],
    text_fingerprint: Option<&'a ContentRef>,
    updated_at: Option<&'a DateTime<Utc>>,
}

struct PreparedEntityFilter {
    entity_kinds: Option<Vec<String>>,
    entity_types: Option<Vec<String>>,
}

struct PreparedSearch {
    query_embedding: Vec<f32>,
    top_k: u32,
    namespace: String,
    embedding_model: String,
    kind_filter: Option<String>,
    exclude_knowledge_atoms: bool,
    namespace_allowed: bool,
    entity_filter: Option<PreparedEntityFilter>,
}

fn intersect_string_lists(left: &[String], right: &[String]) -> Option<Vec<String>> {
    let values: Option<BTreeSet<&str>> = match (left.is_empty(), right.is_empty()) {
        (true, true) => None,
        (false, true) => Some(left.iter().map(String::as_str).collect()),
        (true, false) => Some(right.iter().map(String::as_str).collect()),
        (false, false) => {
            let right_set: BTreeSet<&str> = right.iter().map(String::as_str).collect();
            Some(
                left.iter()
                    .map(String::as_str)
                    .filter(|name| right_set.contains(name))
                    .collect(),
            )
        }
    };
    values.map(|set| set.into_iter().map(str::to_owned).collect())
}

fn prepare_entity_filter(
    request: &VectorSearchRequest,
    explicit: &VectorMetadataFilter,
    effective_namespace: &str,
) -> StorageResult<(bool, Option<PreparedEntityFilter>)> {
    let empty = VectorMetadataFilter::default();
    let carried = request.filter.as_ref().unwrap_or(&empty);
    if carried.is_empty() && explicit.is_empty() {
        return Ok((true, None));
    }
    // Validate both original filter sources before intersecting restrictions so unsupported
    // predicates cannot disappear into an empty intersection.
    for source in [carried, explicit] {
        if source.is_empty() {
            continue;
        }
        if request.kind != Some(SubstrateKind::Entity) {
            return Err(unsupported(
                "vec_search",
                "entity filtering requires an Entity search request",
            ));
        }
        if source
            .kinds
            .iter()
            .any(|kind| *kind != SubstrateKind::Entity)
        {
            return Err(unsupported(
                "vec_search",
                "entity filtering does not support non-Entity substrate predicates",
            ));
        }
        if !source.property_filters.is_empty() {
            return Err(unsupported(
                "vec_search",
                "entity filtering does not support property predicates",
            ));
        }
    }
    let namespace_allowed = [carried, explicit].iter().all(|source| {
        source.namespaces.is_empty() || source.namespaces.iter().any(|ns| ns == effective_namespace)
    });
    Ok((
        namespace_allowed,
        Some(PreparedEntityFilter {
            entity_kinds: intersect_string_lists(&carried.entity_kinds, &explicit.entity_kinds),
            entity_types: intersect_string_lists(&carried.entity_types, &explicit.entity_types),
        }),
    ))
}

/// Create the pgvector extension when this database lacks it, inside the caller's write
/// transaction and under a transaction-scoped advisory lock so concurrent first writers do not
/// race. A role without the privilege, or a server without pgvector installed, refuses the
/// write with a message naming the extension and what an administrator must do. Read paths
/// never call this: a read with no registered vector table returns no hits instead.
const ENSURE_VECTOR_EXTENSION_SQL: &str = r#"DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'vector') THEN
        PERFORM pg_catalog.pg_advisory_xact_lock(7283910451234567890);
        IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'vector') THEN
            BEGIN
                CREATE EXTENSION IF NOT EXISTS vector;
            EXCEPTION
                WHEN insufficient_privilege THEN
                    RAISE EXCEPTION 'the pgvector extension ("vector") is absent and role "%" lacks privilege to create it; have a database administrator run CREATE EXTENSION vector', current_user
                        USING ERRCODE = '42501';
                WHEN undefined_file OR feature_not_supported THEN
                    RAISE EXCEPTION 'the pgvector extension ("vector") is not installed on this Postgres server; install pgvector before writing vectors'
                        USING ERRCODE = '58P01';
            END;
        END IF;
    END IF;
END
$$"#;

async fn ensure_vector_extension(
    transaction: &Transaction<'_>,
    operation: &'static str,
) -> StorageResult<()> {
    transaction
        .batch_execute(ENSURE_VECTOR_EXTENSION_SQL)
        .await
        .map_err(failed(operation))
}

async fn vector_extension_schema(
    transaction: &Transaction<'_>,
    operation: &'static str,
) -> StorageResult<String> {
    let rows = transaction
        .query_typed(
            "SELECT n.nspname \
             FROM pg_catalog.pg_extension e \
             JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace \
             WHERE e.extname = 'vector'",
            &[],
        )
        .await
        .map_err(failed(operation))?;
    let Some(row) = rows.first() else {
        return Err(StorageError::driver(
            CAPABILITY,
            operation,
            std::io::Error::other(
                "the pgvector extension (\"vector\") is not installed in this database",
            ),
        ));
    };
    let schema: String = row.try_get(0).map_err(failed(operation))?;
    Ok(quote_ident(&schema))
}

async fn table_exists(
    transaction: &Transaction<'_>,
    qualified_table: &str,
    operation: &'static str,
) -> StorageResult<bool> {
    let rows = transaction
        .query_typed(
            "SELECT to_regclass($1) IS NOT NULL",
            &[(&qualified_table, Type::TEXT)],
        )
        .await
        .map_err(failed(operation))?;
    match rows.first() {
        Some(row) => row.try_get::<_, bool>(0).map_err(failed(operation)),
        None => Ok(false),
    }
}

/// Enable transaction-local strict iterative scanning when pgvector 0.8+ is installed so
/// opt-in filtered HNSW queries continue expanding past filtered-out rows without leaving
/// session state.
async fn enable_strict_iterative_scan(
    transaction: &Transaction<'_>,
    operation: &'static str,
) -> StorageResult<()> {
    transaction
        .query_typed(
            "SELECT set_config('hnsw.iterative_scan', 'strict_order', true) \
             FROM pg_catalog.pg_settings \
             WHERE name = 'hnsw.iterative_scan'",
            &[],
        )
        .await
        .map_err(failed(operation))?;
    Ok(())
}

async fn configure_search_tx(
    transaction: &Transaction<'_>,
    mode: SearchExecutionMode,
    operation: &'static str,
) -> StorageResult<()> {
    match mode {
        SearchExecutionMode::Exact => Ok(()),
        SearchExecutionMode::ApproximateHnsw => {
            enable_strict_iterative_scan(transaction, operation).await
        }
    }
}

fn classify_batch_pg_error(
    error: &tokio_postgres::Error,
) -> (BatchWriteErrorClass, BatchWriteRetryability) {
    if let Some(code) = error.code() {
        let state = code.code();
        if state.starts_with("40") {
            return (
                BatchWriteErrorClass::Serialization,
                BatchWriteRetryability::Transient,
            );
        }
        if state == "55P03" || state == "53300" {
            return (
                BatchWriteErrorClass::Busy,
                BatchWriteRetryability::Transient,
            );
        }
        if state.starts_with("23") {
            return (
                BatchWriteErrorClass::Constraint,
                BatchWriteRetryability::Permanent,
            );
        }
        if state.starts_with("22") {
            return (
                BatchWriteErrorClass::InvalidInput,
                BatchWriteRetryability::Permanent,
            );
        }
    }
    (
        BatchWriteErrorClass::Driver,
        BatchWriteRetryability::Unknown,
    )
}

fn decode_provenance_row(row: &Row, operation: &'static str) -> StorageResult<VectorProvenance> {
    let get = failed(operation);
    let embedding_model: String = row.try_get(1).map_err(&get)?;
    let field: String = row.try_get(2).map_err(&get)?;
    let live_embedding: Vec<f32> = row.try_get(3).map_err(&get)?;
    let stored_digest: Option<String> = row.try_get(4).map_err(&get)?;
    let live_digest = blake3::hash(&encode_f32_native(&live_embedding))
        .to_hex()
        .to_string();
    if stored_digest.as_deref() != Some(live_digest.as_str()) {
        return Ok(VectorProvenance {
            embedding_model,
            field,
            text_fingerprint: None,
            updated_at: None,
        });
    }
    let fingerprint: Option<String> = row.try_get(5).map_err(&get)?;
    let text_fingerprint = fingerprint
        .map(|raw| {
            ContentRef::from_hex(raw)
                .map_err(|message| undecodable(operation, "text_fingerprint", message))
        })
        .transpose()?;
    let timestamp: Option<String> = row.try_get(6).map_err(&get)?;
    let updated_at = timestamp
        .map(|raw| {
            DateTime::parse_from_rfc3339(&raw)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(|error| undecodable(operation, "updated_at", error))
        })
        .transpose()?;
    Ok(VectorProvenance {
        embedding_model,
        field,
        text_fingerprint,
        updated_at,
    })
}

impl PostgresVectorStore {
    /// The physical table name (unqualified) for this `(model_key, dimensions)` binding.
    pub fn table_name(&self) -> &str {
        &self.table_name
    }

    /// The btree metadata index name (unqualified) for this `(model_key, dimensions)` binding.
    pub fn meta_index_name(&self) -> &str {
        &self.meta_index_name
    }

    /// The HNSW index name (unqualified) for this `(model_key, dimensions)` binding.
    pub fn hnsw_index_name(&self) -> &str {
        &self.hnsw_index_name
    }

    fn qualified_table(&self) -> String {
        self.stores.table(&self.table_name)
    }

    fn qualified_provenance(&self) -> String {
        self.stores.table("vector_provenance")
    }

    fn qualified_registry(&self) -> String {
        self.stores.table("vector_tables")
    }

    fn dims_i32(&self) -> i32 {
        self.dimensions as i32
    }

    /// Ensure the per-`(model_key, dimensions)` table and its indexes exist inside the active
    /// write transaction, returning the quoted schema where pgvector is installed. The first
    /// write for a binding also creates the pgvector extension when the database lacks it.
    async fn ensure_table_in_tx(
        &self,
        transaction: &Transaction<'_>,
        schema: &str,
        operation: &'static str,
    ) -> StorageResult<String> {
        let qualified = self.qualified_table();
        if table_exists(transaction, &qualified, operation).await? {
            return vector_extension_schema(transaction, operation).await;
        }
        ensure_vector_extension(transaction, operation).await?;
        let vec_schema = vector_extension_schema(transaction, operation).await?;

        let lock_key = vector_table_advisory_key(schema, &self.table_name);
        transaction
            .query_typed(
                "SELECT pg_advisory_xact_lock($1)",
                &[(&lock_key, Type::INT8)],
            )
            .await
            .map_err(failed(operation))?;

        if table_exists(transaction, &qualified, operation).await? {
            return Ok(vec_schema);
        }

        let dims = self.dimensions;
        let ddl = format!(
            "CREATE TABLE IF NOT EXISTS {qualified} (\
                 subject_id      TEXT COLLATE \"C\" PRIMARY KEY, \
                 namespace       TEXT COLLATE \"C\" NOT NULL, \
                 kind            TEXT COLLATE \"C\" NOT NULL, \
                 field           TEXT COLLATE \"C\" NOT NULL, \
                 embedding_model TEXT COLLATE \"C\" NOT NULL, \
                 dimensions      INTEGER NOT NULL CHECK (dimensions = {dims}), \
                 embedding       {vec_schema}.vector({dims}) NOT NULL\
             );\
             CREATE INDEX IF NOT EXISTS {meta_idx} \
                 ON {qualified} (namespace, embedding_model, kind, subject_id);\
             CREATE INDEX IF NOT EXISTS {hnsw_idx} \
                 ON {qualified} \
                 USING hnsw (embedding {vec_schema}.vector_cosine_ops);",
            meta_idx = quote_ident(&self.meta_index_name),
            hnsw_idx = quote_ident(&self.hnsw_index_name),
        );
        transaction
            .batch_execute(&ddl)
            .await
            .map_err(failed(operation))?;

        let dims_i32 = self.dims_i32();
        let created_at = now_micros();
        let registry = self.qualified_registry();
        transaction
            .query_typed(
                &format!(
                    "INSERT INTO {registry} (model_key, dimensions, table_name, created_at) \
                     VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (model_key, dimensions) DO NOTHING"
                ),
                &[
                    (&self.model_key, Type::TEXT),
                    (&dims_i32, Type::INT4),
                    (&self.table_name, Type::TEXT),
                    (&created_at, Type::INT8),
                ],
            )
            .await
            .map_err(failed(operation))?;

        Ok(vec_schema)
    }

    async fn upsert_row_in_tx(
        &self,
        transaction: &Transaction<'_>,
        vec_schema: &str,
        row: VectorRowRef<'_>,
    ) -> Result<(), tokio_postgres::Error> {
        let qualified = self.qualified_table();
        let subject_id = row.subject_id.to_string();
        let dims_i32 = self.dims_i32();
        let embedding_slice: &[f32] = row.embedding;
        let upsert_sql = format!(
            "INSERT INTO {qualified} \
                 (subject_id, namespace, kind, field, embedding_model, dimensions, embedding) \
             VALUES ($1, $2, $3, $4, $5, $6, $7::real[]::{vec_schema}.vector) \
             ON CONFLICT (subject_id) DO UPDATE SET \
                 namespace = EXCLUDED.namespace, \
                 kind = EXCLUDED.kind, \
                 field = EXCLUDED.field, \
                 embedding_model = EXCLUDED.embedding_model, \
                 dimensions = EXCLUDED.dimensions, \
                 embedding = EXCLUDED.embedding"
        );
        transaction
            .query_typed(
                &upsert_sql,
                &[
                    (&subject_id, Type::TEXT),
                    (&row.namespace, Type::TEXT),
                    (&row.kind, Type::TEXT),
                    (&row.field, Type::TEXT),
                    (&row.embedding_model, Type::TEXT),
                    (&dims_i32, Type::INT4),
                    (&embedding_slice, Type::FLOAT4_ARRAY),
                ],
            )
            .await?;

        let embedding_digest = blake3::hash(&encode_f32_native(row.embedding))
            .to_hex()
            .to_string();
        let text_fingerprint: Option<&str> = row.text_fingerprint.map(ContentRef::as_str);
        let updated_at: Option<String> = row.updated_at.map(DateTime::to_rfc3339);
        let provenance_table = self.qualified_provenance();
        let prov_sql = format!(
            "INSERT INTO {provenance_table} \
                 (model_key, dimensions, subject_id, namespace, embedding_digest, text_fingerprint, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (model_key, dimensions, subject_id) DO UPDATE SET \
                 namespace = EXCLUDED.namespace, \
                 embedding_digest = EXCLUDED.embedding_digest, \
                 text_fingerprint = EXCLUDED.text_fingerprint, \
                 updated_at = EXCLUDED.updated_at"
        );
        transaction
            .query_typed(
                &prov_sql,
                &[
                    (&self.model_key, Type::TEXT),
                    (&dims_i32, Type::INT4),
                    (&subject_id, Type::TEXT),
                    (&row.namespace, Type::TEXT),
                    (&embedding_digest, Type::TEXT),
                    (&text_fingerprint, Type::TEXT),
                    (&updated_at, Type::TEXT),
                ],
            )
            .await?;
        Ok(())
    }

    async fn upsert_single(
        &self,
        subject_id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
        operation: &'static str,
    ) -> StorageResult<()> {
        if vectors.len() != 1 {
            return Err(unsupported(
                operation,
                "pgvector store supports exactly one vector per record",
            ));
        }
        let embedding = vectors.into_iter().next().expect("len checked");
        if embedding.len() != self.dimensions {
            return Err(invalid_input(
                operation,
                format!(
                    "wrong vector dimension: expected {}, got {}",
                    self.dimensions,
                    embedding.len()
                ),
            ));
        }
        if let Some(idx) = non_finite_index(&embedding) {
            return Err(non_finite_vector_error(operation, idx, embedding[idx]));
        }

        let kind_str = kind.to_string();
        let mut store = self.stores.store_for_write(operation).await?;
        let schema = store.schema().to_owned();
        let transaction = store.begin_write_transaction(operation).await?;
        let vec_schema = self
            .ensure_table_in_tx(transaction.as_transaction(), &schema, operation)
            .await?;
        self.upsert_row_in_tx(
            transaction.as_transaction(),
            &vec_schema,
            VectorRowRef {
                subject_id,
                namespace,
                kind: &kind_str,
                field,
                embedding_model: &self.embedding_model,
                embedding: &embedding,
                text_fingerprint: None,
                updated_at: None,
            },
        )
        .await
        .map_err(failed(operation))?;
        transaction.commit().await.map_err(failed(operation))?;
        Ok(())
    }

    fn prepare_search(
        &self,
        request: &VectorSearchRequest,
        explicit: &VectorMetadataFilter,
    ) -> StorageResult<PreparedSearch> {
        let namespace = request
            .namespace
            .clone()
            .unwrap_or_else(|| self.namespace.clone());
        let (namespace_allowed, entity_filter) =
            prepare_entity_filter(request, explicit, &namespace)?;

        if request.query_vectors.len() != 1 {
            return Err(unsupported(
                "vec_search",
                "pgvector store supports exactly one query vector per search",
            ));
        }
        let query_embedding = request.query_vectors[0].clone();
        if query_embedding.len() != self.dimensions {
            return Err(invalid_input(
                "vec_search",
                format!(
                    "query has {} dims, expected {}",
                    query_embedding.len(),
                    self.dimensions
                ),
            ));
        }
        if let Some(idx) = non_finite_index(&query_embedding) {
            return Err(non_finite_vector_error(
                "vec_search",
                idx,
                query_embedding[idx],
            ));
        }

        let exclude_knowledge_atoms = request.kind == Some(SubstrateKind::Entity)
            && request
                .backend_hints
                .as_ref()
                .and_then(|hints| hints.get("exclude_knowledge_atoms"))
                .is_some_and(|hint| hint.as_bool() == Some(true));
        let embedding_model = request
            .embedding_model
            .clone()
            .unwrap_or_else(|| self.embedding_model.clone());

        Ok(PreparedSearch {
            query_embedding,
            top_k: request.top_k,
            namespace,
            embedding_model,
            kind_filter: request.kind.map(|k| k.to_string()),
            exclude_knowledge_atoms,
            namespace_allowed,
            entity_filter,
        })
    }

    fn is_trivially_empty(prepared: &PreparedSearch) -> bool {
        if prepared.top_k == 0 || !prepared.namespace_allowed {
            return true;
        }
        if let Some(ef) = &prepared.entity_filter {
            if ef.entity_kinds.as_ref().is_some_and(Vec::is_empty)
                || ef.entity_types.as_ref().is_some_and(Vec::is_empty)
            {
                return true;
            }
        }
        false
    }

    fn build_search_query<'a>(
        &self,
        prepared: &'a PreparedSearch,
        query_slice: &'a &'a [f32],
        limit: &'a i64,
        vec_schema: &str,
        mode: SearchExecutionMode,
    ) -> (String, Vec<(&'a (dyn ToSql + Sync), Type)>) {
        let qualified = self.qualified_table();
        let dist_expr =
            format!("(v.embedding OPERATOR({vec_schema}.<=>) ($1::real[]::{vec_schema}.vector))");

        let mut sql = format!("SELECT v.subject_id, {dist_expr} AS distance FROM {qualified} v");
        if prepared.entity_filter.is_some() {
            let entities = self.stores.table("entities");
            sql.push_str(&format!(
                " INNER JOIN {entities} e \
                  ON e.id = v.subject_id \
                 AND e.namespace = v.namespace \
                 AND e.deleted_at IS NULL"
            ));
        }

        let mut params: Vec<(&'a (dyn ToSql + Sync), Type)> = vec![
            (query_slice, Type::FLOAT4_ARRAY),
            (&prepared.namespace, Type::TEXT),
            (&prepared.embedding_model, Type::TEXT),
        ];
        sql.push_str(" WHERE v.namespace = $2 AND v.embedding_model = $3");

        if let Some(ref kind) = prepared.kind_filter {
            params.push((kind, Type::TEXT));
            sql.push_str(&format!(" AND v.kind = ${}", params.len()));
        }
        if prepared.exclude_knowledge_atoms {
            sql.push_str(" AND v.field <> 'knowledge.atom'");
        }
        if let Some(ef) = &prepared.entity_filter {
            if let Some(ref kinds) = ef.entity_kinds {
                params.push((kinds, Type::TEXT_ARRAY));
                sql.push_str(&format!(" AND e.kind = ANY(${})", params.len()));
            }
            if let Some(ref types) = ef.entity_types {
                params.push((types, Type::TEXT_ARRAY));
                sql.push_str(&format!(" AND e.entity_type = ANY(${})", params.len()));
            }
        }

        let order_expr = match mode {
            SearchExecutionMode::Exact => format!("({dist_expr} + 0)"),
            SearchExecutionMode::ApproximateHnsw => dist_expr,
        };
        params.push((limit, Type::INT8));
        sql.push_str(&format!(
            " ORDER BY {order_expr} ASC, v.subject_id ASC LIMIT ${}",
            params.len()
        ));
        (sql, params)
    }

    async fn execute_prepared_search(
        &self,
        transaction: &Transaction<'_>,
        prepared: &PreparedSearch,
        vec_schema: &str,
        mode: SearchExecutionMode,
        operation: &'static str,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        if Self::is_trivially_empty(prepared) {
            return Ok(Vec::new());
        }

        let query_slice: &[f32] = &prepared.query_embedding;
        let limit = i64::from(prepared.top_k);
        let (sql, params) =
            self.build_search_query(prepared, &query_slice, &limit, vec_schema, mode);

        let rows = transaction
            .query_typed(&sql, &params)
            .await
            .map_err(failed(operation))?;

        let mut hits = Vec::with_capacity(rows.len());
        for row in rows {
            let id_str: String = row.try_get(0).map_err(failed(operation))?;
            let distance: f64 = row.try_get(1).map_err(failed(operation))?;
            let subject_id = parse_uuid(operation, "subject_id", &id_str)?;
            let score = pg_cosine_score(distance, operation)?;
            hits.push(VectorSearchHit {
                subject_id,
                score,
                rank: 0,
            });
        }
        hits.sort_by(|a, b| cmp_desc_then_id(a.score, &a.subject_id, b.score, &b.subject_id));
        for (i, hit) in hits.iter_mut().enumerate() {
            hit.rank = (i + 1) as u32;
        }
        Ok(hits)
    }

    async fn run_search(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
        mode: SearchExecutionMode,
        operation: &'static str,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        let prepared = self.prepare_search(request, filter)?;
        let qualified = self.qualified_table();

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, operation).await? {
            transaction.commit().await.map_err(failed(operation))?;
            return Ok(Vec::new());
        }
        let vec_schema = vector_extension_schema(transaction.as_transaction(), operation).await?;
        configure_search_tx(transaction.as_transaction(), mode, operation).await?;
        let hits = self
            .execute_prepared_search(
                transaction.as_transaction(),
                &prepared,
                &vec_schema,
                mode,
                operation,
            )
            .await?;
        transaction.commit().await.map_err(failed(operation))?;
        Ok(hits)
    }

    async fn explain_search_with_mode(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
        mode: SearchExecutionMode,
        operation: &'static str,
    ) -> StorageResult<String> {
        let prepared = self.prepare_search(request, filter)?;
        let qualified = self.qualified_table();

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, operation).await? {
            transaction.commit().await.map_err(failed(operation))?;
            return Ok(String::new());
        }
        if Self::is_trivially_empty(&prepared) {
            transaction.commit().await.map_err(failed(operation))?;
            return Ok(String::new());
        }
        let vec_schema = vector_extension_schema(transaction.as_transaction(), operation).await?;
        configure_search_tx(transaction.as_transaction(), mode, operation).await?;

        let query_slice: &[f32] = &prepared.query_embedding;
        let limit = i64::from(prepared.top_k);
        let (sql, params) =
            self.build_search_query(&prepared, &query_slice, &limit, &vec_schema, mode);
        let explain_sql = format!("EXPLAIN (FORMAT TEXT) {sql}");
        let rows = transaction
            .query_typed(&explain_sql, &params)
            .await
            .map_err(failed(operation))?;
        let mut lines = Vec::with_capacity(rows.len());
        for row in rows {
            let line: String = row.try_get(0).map_err(failed(operation))?;
            lines.push(line);
        }
        transaction.commit().await.map_err(failed(operation))?;
        Ok(lines.join("\n"))
    }

    /// Run an explicit, opt-in approximate nearest-neighbour search using the table's HNSW index.
    ///
    /// Unlike [`VectorStore::search`], which orders by `((embedding <=> $query) + 0)` so the
    /// planner cannot use the approximate HNSW index while keeping btree metadata indexes enabled,
    /// this method orders by the bare `embedding <=> $query` expression so the planner can serve
    /// the query from the HNSW cosine index. Recall is approximate and filtered queries may miss
    /// true nearest neighbours or return fewer than `top_k` hits.
    pub async fn search_approximate_hnsw(
        &self,
        request: VectorSearchRequest,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        self.search_approximate_hnsw_with_filter(&request, &VectorMetadataFilter::default())
            .await
    }

    /// Run an explicit, opt-in approximate nearest-neighbour search with metadata filtering using
    /// the table's HNSW index.
    pub async fn search_approximate_hnsw_with_filter(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        self.run_search(
            request,
            filter,
            SearchExecutionMode::ApproximateHnsw,
            "vec_search_approximate_hnsw",
        )
        .await
    }

    /// Return the Postgres `EXPLAIN (FORMAT TEXT)` plan for the default exact search query,
    /// executed with the same query shape as [`VectorStore::search`].
    pub async fn explain_search(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
    ) -> StorageResult<String> {
        self.explain_search_with_mode(
            request,
            filter,
            SearchExecutionMode::Exact,
            "vec_explain_search",
        )
        .await
    }

    /// Return the Postgres `EXPLAIN (FORMAT TEXT)` plan for the opt-in approximate HNSW search
    /// query, executed inside the same transaction-local configuration as
    /// [`Self::search_approximate_hnsw`].
    pub async fn explain_approximate_hnsw_search(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
    ) -> StorageResult<String> {
        self.explain_search_with_mode(
            request,
            filter,
            SearchExecutionMode::ApproximateHnsw,
            "vec_explain_approximate_hnsw",
        )
        .await
    }
}

#[async_trait]
impl VectorStore for PostgresVectorStore {
    async fn insert(
        &self,
        subject_id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        self.upsert_single(subject_id, kind, namespace, field, vectors, "vec_insert")
            .await
    }

    async fn update(
        &self,
        subject_id: Uuid,
        kind: SubstrateKind,
        namespace: &str,
        field: &str,
        vectors: Vec<Vec<f32>>,
    ) -> StorageResult<()> {
        self.upsert_single(subject_id, kind, namespace, field, vectors, "vec_update")
            .await
    }

    async fn insert_batch(&self, records: Vec<VectorRecord>) -> StorageResult<BatchWriteSummary> {
        let attempted = records.len() as u64;
        let mut summary = BatchWriteSummary {
            attempted,
            ..BatchWriteSummary::default()
        };

        let mut store = self.stores.store_for_write("vec_insert_batch").await?;
        let schema = store.schema().to_owned();
        let transaction = store.begin_write_transaction("vec_insert_batch").await?;
        let mut ensured_vec_schema: Option<String> = None;

        for (index, record) in records.iter().enumerate() {
            let item_id = Some(record.subject_id.to_string());
            if record.vectors.len() != 1 {
                summary.record_failure(
                    index,
                    item_id,
                    BatchWriteErrorClass::InvalidInput,
                    BatchWriteRetryability::Permanent,
                    format!("expected 1 vector per record, got {}", record.vectors.len()),
                );
                continue;
            }
            let embedding = &record.vectors[0];
            if embedding.len() != self.dimensions {
                summary.record_failure(
                    index,
                    item_id,
                    BatchWriteErrorClass::InvalidInput,
                    BatchWriteRetryability::Permanent,
                    format!(
                        "wrong vector dimension: expected {}, got {}",
                        self.dimensions,
                        embedding.len()
                    ),
                );
                continue;
            }
            if non_finite_index(embedding).is_some() {
                summary.record_failure(
                    index,
                    item_id,
                    BatchWriteErrorClass::InvalidInput,
                    BatchWriteRetryability::Permanent,
                    "embedding contains non-finite values (NaN or Inf)",
                );
                continue;
            }

            if ensured_vec_schema.is_none() {
                ensured_vec_schema = Some(
                    self.ensure_table_in_tx(
                        transaction.as_transaction(),
                        &schema,
                        "vec_insert_batch",
                    )
                    .await?,
                );
            }
            let vec_schema = ensured_vec_schema.as_deref().expect("ensured above");
            let kind_str = record.kind.to_string();

            transaction
                .batch_execute("SAVEPOINT vec_batch_record")
                .await
                .map_err(failed("vec_insert_batch"))?;

            let outcome = self
                .upsert_row_in_tx(
                    transaction.as_transaction(),
                    vec_schema,
                    VectorRowRef {
                        subject_id: record.subject_id,
                        namespace: &record.namespace,
                        kind: &kind_str,
                        field: &record.field,
                        embedding_model: &self.embedding_model,
                        embedding,
                        text_fingerprint: record.text_fingerprint.as_ref(),
                        updated_at: Some(&record.updated_at),
                    },
                )
                .await;

            match outcome {
                Ok(()) => {
                    transaction
                        .batch_execute("RELEASE SAVEPOINT vec_batch_record")
                        .await
                        .map_err(failed("vec_insert_batch"))?;
                    summary.affected = summary.affected.saturating_add(1);
                }
                Err(error) => {
                    let _ = transaction
                        .batch_execute(
                            "ROLLBACK TO SAVEPOINT vec_batch_record; \
                             RELEASE SAVEPOINT vec_batch_record",
                        )
                        .await;
                    let (class, retryability) = classify_batch_pg_error(&error);
                    summary.record_failure(index, item_id, class, retryability, error.to_string());
                }
            }
        }

        transaction
            .commit()
            .await
            .map_err(failed("vec_insert_batch"))?;
        Ok(summary)
    }

    async fn provenance(&self, subject_id: Uuid) -> StorageResult<Option<VectorProvenance>> {
        let qualified = self.qualified_table();
        let provenance_table = self.qualified_provenance();
        let subject_str = subject_id.to_string();
        let dims_i32 = self.dims_i32();

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, "vec_provenance").await? {
            transaction
                .commit()
                .await
                .map_err(failed("vec_provenance"))?;
            return Ok(None);
        }

        let sql = format!(
            "SELECT v.subject_id, v.embedding_model, v.field, v.embedding::real[], \
                    p.embedding_digest, p.text_fingerprint, p.updated_at \
             FROM {qualified} v \
             LEFT JOIN {provenance_table} p \
               ON p.model_key = $1 \
              AND p.dimensions = $2 \
              AND p.subject_id = v.subject_id \
              AND p.namespace = v.namespace \
             WHERE v.subject_id = $3 AND v.namespace = $4"
        );
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&self.model_key, Type::TEXT),
                    (&dims_i32, Type::INT4),
                    (&subject_str, Type::TEXT),
                    (&self.namespace, Type::TEXT),
                ],
            )
            .await
            .map_err(failed("vec_provenance"))?;
        let found = rows
            .first()
            .map(|row| decode_provenance_row(row, "vec_provenance"))
            .transpose()?;
        transaction
            .commit()
            .await
            .map_err(failed("vec_provenance"))?;
        Ok(found)
    }

    async fn provenance_batch(
        &self,
        ids: &[Uuid],
    ) -> StorageResult<HashMap<Uuid, VectorProvenance>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut seen = HashSet::with_capacity(ids.len());
        let unique_ids: Vec<String> = ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .map(|id| id.to_string())
            .collect();

        let qualified = self.qualified_table();
        let provenance_table = self.qualified_provenance();
        let dims_i32 = self.dims_i32();

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(
            transaction.as_transaction(),
            &qualified,
            "vec_provenance_batch",
        )
        .await?
        {
            transaction
                .commit()
                .await
                .map_err(failed("vec_provenance_batch"))?;
            return Ok(HashMap::new());
        }

        let sql = format!(
            "SELECT v.subject_id, v.embedding_model, v.field, v.embedding::real[], \
                    p.embedding_digest, p.text_fingerprint, p.updated_at \
             FROM {qualified} v \
             LEFT JOIN {provenance_table} p \
               ON p.model_key = $1 \
              AND p.dimensions = $2 \
              AND p.subject_id = v.subject_id \
              AND p.namespace = v.namespace \
             WHERE v.subject_id = ANY($3) AND v.namespace = $4"
        );
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&self.model_key, Type::TEXT),
                    (&dims_i32, Type::INT4),
                    (&unique_ids, Type::TEXT_ARRAY),
                    (&self.namespace, Type::TEXT),
                ],
            )
            .await
            .map_err(failed("vec_provenance_batch"))?;

        let mut found = HashMap::with_capacity(rows.len());
        for row in rows {
            let id_str: String = row.try_get(0).map_err(failed("vec_provenance_batch"))?;
            let id = parse_uuid("vec_provenance_batch", "subject_id", &id_str)?;
            let provenance = decode_provenance_row(&row, "vec_provenance_batch")?;
            found.insert(id, provenance);
        }
        transaction
            .commit()
            .await
            .map_err(failed("vec_provenance_batch"))?;
        Ok(found)
    }

    async fn delete(&self, subject_id: Uuid) -> StorageResult<bool> {
        let qualified = self.qualified_table();
        let provenance_table = self.qualified_provenance();
        let subject_str = subject_id.to_string();
        let dims_i32 = self.dims_i32();

        let mut store = self.stores.store_for_write("vec_delete").await?;
        let transaction = store.begin_write_transaction("vec_delete").await?;
        if !table_exists(transaction.as_transaction(), &qualified, "vec_delete").await? {
            transaction.commit().await.map_err(failed("vec_delete"))?;
            return Ok(false);
        }

        let deleted_rows = transaction
            .query_typed(
                &format!(
                    "DELETE FROM {qualified} WHERE subject_id = $1 AND namespace = $2 RETURNING 1"
                ),
                &[(&subject_str, Type::TEXT), (&self.namespace, Type::TEXT)],
            )
            .await
            .map_err(failed("vec_delete"))?;
        let deleted = !deleted_rows.is_empty();
        if deleted {
            transaction
                .query_typed(
                    &format!(
                        "DELETE FROM {provenance_table} \
                         WHERE model_key = $1 AND dimensions = $2 AND subject_id = $3"
                    ),
                    &[
                        (&self.model_key, Type::TEXT),
                        (&dims_i32, Type::INT4),
                        (&subject_str, Type::TEXT),
                    ],
                )
                .await
                .map_err(failed("vec_delete"))?;
        }
        transaction.commit().await.map_err(failed("vec_delete"))?;
        Ok(deleted)
    }

    async fn delete_subjects(&self, ids: &[Uuid]) -> StorageResult<u64> {
        check_writable(self.stores.mode(), "vec_delete_subjects")?;
        if ids.is_empty() {
            return Ok(0);
        }

        let qualified = self.qualified_table();
        let provenance_table = self.qualified_provenance();
        let dims_i32 = self.dims_i32();
        let id_strings: Vec<String> = ids.iter().map(Uuid::to_string).collect();

        let mut store = self.stores.store_for_write("vec_delete_subjects").await?;
        let transaction = store.begin_write_transaction("vec_delete_subjects").await?;
        if !table_exists(
            transaction.as_transaction(),
            &qualified,
            "vec_delete_subjects",
        )
        .await?
        {
            transaction
                .commit()
                .await
                .map_err(failed("vec_delete_subjects"))?;
            return Ok(0);
        }

        let deleted_rows = transaction
            .query_typed(
                &format!("DELETE FROM {qualified} WHERE subject_id = ANY($1) RETURNING 1"),
                &[(&id_strings, Type::TEXT_ARRAY)],
            )
            .await
            .map_err(failed("vec_delete_subjects"))?;
        transaction
            .query_typed(
                &format!(
                    "DELETE FROM {provenance_table} \
                     WHERE model_key = $1 AND dimensions = $2 AND subject_id = ANY($3)"
                ),
                &[
                    (&self.model_key, Type::TEXT),
                    (&dims_i32, Type::INT4),
                    (&id_strings, Type::TEXT_ARRAY),
                ],
            )
            .await
            .map_err(failed("vec_delete_subjects"))?;
        transaction
            .commit()
            .await
            .map_err(failed("vec_delete_subjects"))?;
        Ok(deleted_rows.len() as u64)
    }

    async fn count(&self) -> StorageResult<u64> {
        let qualified = self.qualified_table();
        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, "vec_count").await? {
            transaction.commit().await.map_err(failed("vec_count"))?;
            return Ok(0);
        }

        let rows = transaction
            .query_typed(
                &format!("SELECT COUNT(*) FROM {qualified} WHERE namespace = $1"),
                &[(&self.namespace, Type::TEXT)],
            )
            .await
            .map_err(failed("vec_count"))?;
        let count: i64 = rows[0].try_get(0).map_err(failed("vec_count"))?;
        transaction.commit().await.map_err(failed("vec_count"))?;
        Ok(count as u64)
    }

    async fn search(&self, request: VectorSearchRequest) -> StorageResult<Vec<VectorSearchHit>> {
        self.search_with_filter(&request, &VectorMetadataFilter::default())
            .await
    }

    async fn search_with_filter(
        &self,
        request: &VectorSearchRequest,
        filter: &VectorMetadataFilter,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        self.run_search(request, filter, SearchExecutionMode::Exact, "vec_search")
            .await
    }

    async fn search_batch(
        &self,
        requests: &[VectorSearchRequest],
    ) -> StorageResult<Vec<StorageResult<Vec<VectorSearchHit>>>> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let empty = VectorMetadataFilter::default();
        let prepared: Vec<StorageResult<PreparedSearch>> = requests
            .iter()
            .map(|request| self.prepare_search(request, &empty))
            .collect();

        let qualified = self.qualified_table();
        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let present =
            table_exists(transaction.as_transaction(), &qualified, "vec_search_batch").await?;
        if !present {
            transaction
                .commit()
                .await
                .map_err(failed("vec_search_batch"))?;
            return Ok(prepared
                .into_iter()
                .map(|item| item.map(|_| Vec::new()))
                .collect());
        }

        let vec_schema =
            vector_extension_schema(transaction.as_transaction(), "vec_search_batch").await?;

        let mut results = Vec::with_capacity(prepared.len());
        for item in prepared {
            match item {
                Err(error) => results.push(Err(error)),
                Ok(query) => {
                    transaction
                        .batch_execute("SAVEPOINT vec_batch_search")
                        .await
                        .map_err(failed("vec_search_batch"))?;
                    match self
                        .execute_prepared_search(
                            transaction.as_transaction(),
                            &query,
                            &vec_schema,
                            SearchExecutionMode::Exact,
                            "vec_search_batch",
                        )
                        .await
                    {
                        Ok(hits) => {
                            transaction
                                .batch_execute("RELEASE SAVEPOINT vec_batch_search")
                                .await
                                .map_err(failed("vec_search_batch"))?;
                            results.push(Ok(hits));
                        }
                        Err(error) => {
                            let _ = transaction
                                .batch_execute(
                                    "ROLLBACK TO SAVEPOINT vec_batch_search; \
                                     RELEASE SAVEPOINT vec_batch_search",
                                )
                                .await;
                            results.push(Err(error));
                        }
                    }
                }
            }
        }

        transaction
            .commit()
            .await
            .map_err(failed("vec_search_batch"))?;
        Ok(results)
    }

    async fn score_candidates(
        &self,
        query_embedding: &[f32],
        candidate_ids: &[Uuid],
        kind: Option<SubstrateKind>,
    ) -> StorageResult<Vec<VectorSearchHit>> {
        if query_embedding.len() != self.dimensions {
            return Err(invalid_input(
                "score_candidates",
                format!(
                    "query has {} dims, expected {}",
                    query_embedding.len(),
                    self.dimensions
                ),
            ));
        }
        if candidate_ids.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(idx) = non_finite_index(query_embedding) {
            return Err(non_finite_vector_error(
                "score_candidates",
                idx,
                query_embedding[idx],
            ));
        }

        let mut unique_ids = candidate_ids.to_vec();
        unique_ids.sort_unstable();
        unique_ids.dedup();
        let id_strings: Vec<String> = unique_ids.iter().map(Uuid::to_string).collect();
        let kind_filter: Option<String> = kind.map(|k| k.to_string());

        let qualified = self.qualified_table();
        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, "score_candidates").await? {
            transaction
                .commit()
                .await
                .map_err(failed("score_candidates"))?;
            return Ok(Vec::new());
        }

        let vec_schema =
            vector_extension_schema(transaction.as_transaction(), "score_candidates").await?;
        let sql = format!(
            "SELECT subject_id, \
                    (embedding OPERATOR({vec_schema}.<=>) ($1::real[]::{vec_schema}.vector)) AS distance \
             FROM {qualified} \
             WHERE namespace = $2 \
               AND embedding_model = $3 \
               AND subject_id = ANY($4) \
               AND ($5::text IS NULL OR kind = $5)"
        );
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&query_embedding, Type::FLOAT4_ARRAY),
                    (&self.namespace, Type::TEXT),
                    (&self.embedding_model, Type::TEXT),
                    (&id_strings, Type::TEXT_ARRAY),
                    (&kind_filter, Type::TEXT),
                ],
            )
            .await
            .map_err(failed("score_candidates"))?;
        transaction
            .commit()
            .await
            .map_err(failed("score_candidates"))?;

        let mut hits = Vec::with_capacity(rows.len());
        for row in rows {
            let id_str: String = row.try_get(0).map_err(failed("score_candidates"))?;
            let distance: f64 = row.try_get(1).map_err(failed("score_candidates"))?;
            let subject_id = parse_uuid("score_candidates", "subject_id", &id_str)?;
            let score = pg_cosine_score(distance, "score_candidates")?;
            hits.push(VectorSearchHit {
                subject_id,
                score,
                rank: 0,
            });
        }
        hits.sort_by(|a, b| cmp_desc_then_id(a.score, &a.subject_id, b.score, &b.subject_id));
        for (i, hit) in hits.iter_mut().enumerate() {
            hit.rank = (i + 1) as u32;
        }
        Ok(hits)
    }

    async fn batch_exists(&self, ids: &[Uuid], namespace: &str) -> StorageResult<HashSet<Uuid>> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let qualified = self.qualified_table();
        let id_strings: Vec<String> = ids.iter().map(Uuid::to_string).collect();

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, "vec_batch_exists").await? {
            transaction
                .commit()
                .await
                .map_err(failed("vec_batch_exists"))?;
            return Ok(HashSet::new());
        }

        let sql = format!(
            "SELECT subject_id FROM {qualified} \
             WHERE namespace = $1 AND embedding_model = $2 AND subject_id = ANY($3)"
        );
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&namespace, Type::TEXT),
                    (&self.embedding_model, Type::TEXT),
                    (&id_strings, Type::TEXT_ARRAY),
                ],
            )
            .await
            .map_err(failed("vec_batch_exists"))?;
        transaction
            .commit()
            .await
            .map_err(failed("vec_batch_exists"))?;

        let mut found = HashSet::with_capacity(rows.len());
        for row in rows {
            let id_str: String = row.try_get(0).map_err(failed("vec_batch_exists"))?;
            if let Ok(uuid) = Uuid::parse_str(&id_str) {
                found.insert(uuid);
            }
        }
        Ok(found)
    }

    async fn get_vectors(
        &self,
        ids: &[Uuid],
        namespace: &str,
        field: &str,
    ) -> StorageResult<HashMap<Uuid, Vec<f32>>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let qualified = self.qualified_table();
        let id_strings: Vec<String> = ids.iter().map(Uuid::to_string).collect();

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, "vec_get_vectors").await? {
            transaction
                .commit()
                .await
                .map_err(failed("vec_get_vectors"))?;
            return Ok(HashMap::new());
        }

        let sql = format!(
            "SELECT subject_id, embedding::real[] \
             FROM {qualified} \
             WHERE subject_id = ANY($1) \
               AND namespace = $2 \
               AND field = $3 \
               AND embedding_model = $4"
        );
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&id_strings, Type::TEXT_ARRAY),
                    (&namespace, Type::TEXT),
                    (&field, Type::TEXT),
                    (&self.embedding_model, Type::TEXT),
                ],
            )
            .await
            .map_err(failed("vec_get_vectors"))?;
        transaction
            .commit()
            .await
            .map_err(failed("vec_get_vectors"))?;

        let mut found = HashMap::with_capacity(rows.len());
        for row in rows {
            let id_str: String = row.try_get(0).map_err(failed("vec_get_vectors"))?;
            let subject_id = parse_uuid("vec_get_vectors", "subject_id", &id_str)?;
            let vector: Vec<f32> = row.try_get(1).map_err(failed("vec_get_vectors"))?;
            if vector.len() != self.dimensions {
                return Err(undecodable(
                    "vec_get_vectors",
                    "embedding",
                    format!(
                        "stored vector has {} dimensions, expected {}",
                        vector.len(),
                        self.dimensions
                    ),
                ));
            }
            found.insert(subject_id, vector);
        }
        Ok(found)
    }

    async fn scan_vectors(&self, request: VectorScanRequest) -> StorageResult<VectorScanPage> {
        let qualified = self.qualified_table();
        let kind: Option<String> = request.kind.map(|k| k.to_string());
        let after: Option<String> = request.after.map(|id| id.to_string());
        let probe_limit = i64::from(request.limit.get()) + 1;

        let mut store = self.stores.store().await?;
        let transaction = store.begin_read_transaction().await?;
        if !table_exists(transaction.as_transaction(), &qualified, "vec_scan_vectors").await? {
            transaction
                .commit()
                .await
                .map_err(failed("vec_scan_vectors"))?;
            return Ok(VectorScanPage {
                items: Vec::new(),
                next_after: None,
            });
        }

        let sql = format!(
            "SELECT subject_id, embedding::real[] \
             FROM {qualified} \
             WHERE namespace = $1 \
               AND embedding_model = $2 \
               AND field = $3 \
               AND ($4::text IS NULL OR kind = $4) \
               AND ($5::text IS NULL OR subject_id > $5) \
             ORDER BY subject_id ASC \
             LIMIT $6"
        );
        let rows = transaction
            .query_typed(
                &sql,
                &[
                    (&request.namespace, Type::TEXT),
                    (&request.embedding_model, Type::TEXT),
                    (&request.field, Type::TEXT),
                    (&kind, Type::TEXT),
                    (&after, Type::TEXT),
                    (&probe_limit, Type::INT8),
                ],
            )
            .await
            .map_err(failed("vec_scan_vectors"))?;
        transaction
            .commit()
            .await
            .map_err(failed("vec_scan_vectors"))?;

        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let spelling: String = row.try_get(0).map_err(failed("vec_scan_vectors"))?;
            let subject_id = parse_uuid("vec_scan_vectors", "subject_id", &spelling)?;
            if subject_id.to_string() != spelling {
                return Err(undecodable(
                    "vec_scan_vectors",
                    "subject_id",
                    "stored vector subject_id is not canonical",
                ));
            }
            let vector: Vec<f32> = row.try_get(1).map_err(failed("vec_scan_vectors"))?;
            if vector.len() != self.dimensions {
                return Err(undecodable(
                    "vec_scan_vectors",
                    "embedding",
                    format!(
                        "stored vector has {} dimensions, expected {}",
                        vector.len(),
                        self.dimensions
                    ),
                ));
            }
            items.push(VectorScanEntry {
                subject_id,
                vectors: vec![vector],
            });
        }

        let next_after = if items.len() as u64 > u64::from(request.limit.get()) {
            items.pop();
            items.last().map(|item| item.subject_id)
        } else {
            None
        };
        Ok(VectorScanPage { items, next_after })
    }

    async fn info(&self) -> StorageResult<VectorStoreInfo> {
        let count = self.count().await?;
        Ok(VectorStoreInfo {
            model_name: self.model_key.clone(),
            dimensions: self.dimensions,
            index_kind: VectorIndexKind::Hnsw,
            entry_count: count,
            needs_rebuild: false,
            last_rebuild_at: None,
        })
    }

    async fn rebuild(&self, _scope: IndexRebuildScope) -> StorageResult<VectorStoreInfo> {
        let qualified = self.qualified_table();
        let qualified_hnsw = self.stores.table(&quote_ident(&self.hnsw_index_name));
        {
            let mut store = self.stores.store_for_write("vec_rebuild").await?;
            let transaction = store.begin_write_transaction("vec_rebuild").await?;
            if table_exists(transaction.as_transaction(), &qualified, "vec_rebuild").await? {
                transaction
                    .batch_execute(&format!("REINDEX INDEX {qualified_hnsw}"))
                    .await
                    .map_err(failed("vec_rebuild"))?;
            }
            transaction.commit().await.map_err(failed("vec_rebuild"))?;
        }
        self.info().await
    }

    fn capabilities(&self) -> &'static VectorStoreCapabilities {
        static PGVECTOR_CAPABILITIES: OnceLock<VectorStoreCapabilities> = OnceLock::new();
        PGVECTOR_CAPABILITIES.get_or_init(|| VectorStoreCapabilities {
            supports_filter: false,
            supports_entity_filter: true,
            supports_batch_search: true,
            supports_quantization: false,
            supports_update: true,
            supports_orphan_sweep: false,
            supports_multi_field: false,
            supports_vector_read: true,
            max_dimensions: Some(MAX_HNSW_DIMENSIONS as u32),
            index_kinds: vec![VectorIndexKind::Hnsw],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_and_index_names_are_lowercase_and_fit_postgres_identifier_limit() {
        assert_eq!(vector_table_name("minilm", 384), "vec_minilm_384");
        assert_eq!(
            vector_index_name("vec_minilm_384", "hnsw"),
            "idx_vec_minilm_384_hnsw"
        );
        let long_key = "a".repeat(80);
        let table = vector_table_name(&long_key, 1536);
        assert!(table.len() <= MAX_PG_IDENT_BYTES, "{table}");
        assert!(table.starts_with("vec_"));
        assert!(table.ends_with("_1536"));
        let hnsw = vector_index_name(&table, "hnsw");
        let meta = vector_index_name(&table, "meta");
        assert!(hnsw.len() <= MAX_PG_IDENT_BYTES, "{hnsw}");
        assert!(meta.len() <= MAX_PG_IDENT_BYTES, "{meta}");
        assert_ne!(hnsw, meta);
        assert_ne!(
            vector_table_name(&long_key, 1536),
            vector_table_name(&format!("{}b", "a".repeat(79)), 1536)
        );
    }

    #[test]
    fn vector_model_keys_refuse_uppercase_without_folding() {
        assert!(matches!(
            validate_model_key("MiniLM"),
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                operation,
                message,
            }) if operation == "vectors_for_namespace" &&
                message == "invalid model_key 'MiniLM': must be non-empty and contain only lowercase ASCII letters, digits and underscores"
        ));
        validate_model_key("minilm").unwrap();
    }

    #[test]
    fn model_dimension_and_namespace_validation_rejects_bad_inputs() {
        assert!(validate_model_key("good_key_1").is_ok());
        for bad in ["", "bad-key", "has space", "a.b"] {
            assert!(validate_model_key(bad).is_err(), "{bad:?}");
        }
        assert!(validate_embedding_model("bge-small").is_ok());
        assert!(validate_embedding_model("").is_err());
        assert!(validate_dimensions("m_ok", 1).is_ok());
        assert!(validate_dimensions("m_ok", MAX_HNSW_DIMENSIONS).is_ok());
        assert!(matches!(
            validate_dimensions("m_zero", 0),
            Err(StorageError::InvalidInput {
                capability: StorageCapability::Vectors,
                operation,
                message,
            }) if operation == "vectors_for_namespace" && message.contains('0')
        ));
        match validate_dimensions("m_large", MAX_HNSW_DIMENSIONS + 1) {
            Err(StorageError::Unsupported {
                capability: StorageCapability::Vectors,
                operation,
                message,
            }) => {
                assert_eq!(operation, "vectors_for_namespace");
                assert!(message.contains("m_large"), "{message}");
                assert!(message.contains("2001"), "{message}");
                assert!(message.contains("2000"), "{message}");
            }
            other => panic!("expected Unsupported refusal for dims > 2000, got {other:?}"),
        }
        assert_eq!(validate_namespace("  ns_a  ").unwrap(), "ns_a");
        assert!(validate_namespace("   ").is_err());
    }

    #[test]
    fn cosine_score_maps_distance_higher_is_closer_and_rejects_invalid() {
        assert_eq!(
            pg_cosine_score(0.0, "vec_search").unwrap(),
            DeterministicScore::from_f64(1.0)
        );
        assert_eq!(
            pg_cosine_score(1.0, "vec_search").unwrap(),
            DeterministicScore::from_f64(0.0)
        );
        assert_eq!(
            pg_cosine_score(2.0, "vec_search").unwrap(),
            DeterministicScore::from_f64(-1.0)
        );
        assert!(pg_cosine_score(f64::NAN, "vec_search").is_err());
        assert!(pg_cosine_score(f64::INFINITY, "vec_search").is_err());
        assert!(pg_cosine_score(-0.1, "vec_search").is_err());
        assert!(pg_cosine_score(2.1, "vec_search").is_err());
    }

    #[test]
    fn entity_filter_validation_and_intersection_match_sqlite_rules() {
        let mut req = VectorSearchRequest {
            query_vectors: vec![vec![1.0, 0.0, 0.0]],
            top_k: 5,
            namespace: Some("local".into()),
            kind: Some(SubstrateKind::Entity),
            embedding_model: None,
            filter: Some(VectorMetadataFilter {
                namespaces: vec!["local".into(), "shared".into()],
                entity_kinds: vec!["concept".into(), "person".into()],
                entity_types: vec!["term".into()],
                ..Default::default()
            }),
            backend_hints: None,
        };
        let explicit = VectorMetadataFilter {
            namespaces: vec!["local".into()],
            entity_kinds: vec!["concept".into()],
            ..Default::default()
        };
        let (allowed, filter) = prepare_entity_filter(&req, &explicit, "local").unwrap();
        assert!(allowed);
        let filter = filter.unwrap();
        assert_eq!(filter.entity_kinds, Some(vec!["concept".to_owned()]));
        assert_eq!(filter.entity_types, Some(vec!["term".to_owned()]));

        // Non-entity search with a non-empty filter refuses.
        req.kind = Some(SubstrateKind::Note);
        assert!(matches!(
            prepare_entity_filter(&req, &VectorMetadataFilter::default(), "local"),
            Err(StorageError::Unsupported { .. })
        ));
    }
}
