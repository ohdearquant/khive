//! [`GraphStore`] on Postgres. Writes, reads, queries, counts and traversal are served on the
//! pooled handle; reads inside a write unit refuse by name until the change that serves them.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use khive_storage::types::{
    EdgeEndpointBaseCounts, EdgeUpsertDisposition, EdgeUpsertRefusal, EdgeUpsertRequest,
    EdgeUpsertResult, GuardedEdgeUpsertOutcome, GuardedWriteOutcome, MissingEndpoints,
};
use khive_storage::usage::{count as count_usage, UsageUnit};
use khive_storage::{
    BatchWriteSummary, DeleteMode, DirectedNeighborHit, Direction, Edge, EdgeFilter, EdgeRelation,
    EdgeSeekPage, EdgeSortField, GraphPath, GraphStore, LinkId, NeighborCursor, NeighborHit,
    NeighborQuery, Page, PageRequest, PathNode, SeekCursor, SeekPage, SortDirection, SortOrder,
    StorageCapability, StorageError, StorageResult, TraversalExecutionBudget, TraversalOptions,
    TraversalRequest,
};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::stores::{unserved, PgTx, PostgresStores};
use crate::write_unit::PgWriteUnit;

const CAPABILITY: StorageCapability = StorageCapability::Graph;

const EDGE_COLUMNS: &str = "ge.namespace, ge.id, ge.source_id, ge.target_id, ge.relation, \
                            ge.weight, ge.created_at, ge.updated_at, ge.deleted_at, \
                            ge.metadata, ge.target_backend";

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
}

/// A stored value that does not decode as its column's type.
fn undecodable(
    operation: &'static str,
    column: &str,
    error: impl std::fmt::Display,
) -> StorageError {
    StorageError::driver(
        CAPABILITY,
        operation,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("graph_edges.{column}: {error}"),
        ),
    )
}

fn parse_uuid(operation: &'static str, column: &str, text: &str) -> StorageResult<Uuid> {
    Uuid::parse_str(text).map_err(|error| undecodable(operation, column, error))
}

fn parse_relation(operation: &'static str, text: &str) -> StorageResult<EdgeRelation> {
    text.parse::<EdgeRelation>()
        .map_err(|error| undecodable(operation, "relation", error))
}

fn micros_to_datetime(micros: i64) -> DateTime<Utc> {
    Utc.timestamp_micros(micros)
        .single()
        .unwrap_or_else(Utc::now)
}

/// One edge from a row of [`EDGE_COLUMNS`].
fn read_edge(row: &Row, operation: &'static str) -> StorageResult<Edge> {
    let get = failed(operation);
    let namespace: String = row.try_get(0).map_err(&get)?;
    let id: String = row.try_get(1).map_err(&get)?;
    let source_id: String = row.try_get(2).map_err(&get)?;
    let target_id: String = row.try_get(3).map_err(&get)?;
    let relation: String = row.try_get(4).map_err(&get)?;
    let weight: f64 = row.try_get(5).map_err(&get)?;
    let created_at: i64 = row.try_get(6).map_err(&get)?;
    let updated_at: i64 = row.try_get(7).map_err(&get)?;
    let deleted_at: Option<i64> = row.try_get(8).map_err(&get)?;
    let metadata: Option<String> = row.try_get(9).map_err(&get)?;
    let target_backend: Option<String> = row.try_get(10).map_err(&get)?;

    Ok(Edge {
        id: parse_uuid(operation, "id", &id)?.into(),
        namespace,
        source_id: parse_uuid(operation, "source_id", &source_id)?,
        target_id: parse_uuid(operation, "target_id", &target_id)?,
        relation: parse_relation(operation, &relation)?,
        weight,
        created_at: micros_to_datetime(created_at),
        updated_at: micros_to_datetime(updated_at),
        deleted_at: deleted_at.map(micros_to_datetime),
        metadata: metadata
            .map(|text| {
                serde_json::from_str(&text)
                    .map_err(|error| undecodable(operation, "metadata", error))
            })
            .transpose()?,
        target_backend,
    })
}

enum Param {
    Text(String),
    TextArray(Vec<String>),
    Int8(i64),
    Float8(f64),
}

impl Param {
    fn as_typed(&self) -> (&(dyn ToSql + Sync), Type) {
        match self {
            Self::Text(v) => (v, Type::TEXT),
            Self::TextArray(v) => (v, Type::TEXT_ARRAY),
            Self::Int8(v) => (v, Type::INT8),
            Self::Float8(v) => (v, Type::FLOAT8),
        }
    }
}

fn push_param(params: &mut Vec<Param>, param: Param) -> String {
    params.push(param);
    format!("${}", params.len())
}

fn edge_sort_col(field: &EdgeSortField) -> &'static str {
    match field {
        EdgeSortField::CreatedAt => "ge.created_at",
        EdgeSortField::Weight => "ge.weight",
        EdgeSortField::Relation => "ge.relation",
    }
}

/// Deterministic `ORDER BY` for edge queries. Always appends `ge.id` following the last sort
/// field's direction (`DESC` for the empty default) so equal sort keys keep a total order.
fn edge_order_clause(sort: &[SortOrder<EdgeSortField>]) -> String {
    if sort.is_empty() {
        return " ORDER BY ge.created_at DESC, ge.id DESC".to_owned();
    }
    let mut parts: Vec<String> = sort
        .iter()
        .map(|order| {
            let dir = match order.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            format!("{} {dir}", edge_sort_col(&order.field))
        })
        .collect();
    let dir = match sort.last().map(|order| &order.direction) {
        Some(SortDirection::Asc) => "ASC",
        _ => "DESC",
    };
    parts.push(format!("ge.id {dir}"));
    format!(" ORDER BY {}", parts.join(", "))
}

#[derive(Clone, Copy)]
enum NamespaceScope<'a> {
    All,
    One(&'a str),
    Many(&'a [String]),
}

impl NamespaceScope<'_> {
    fn is_empty(self) -> bool {
        matches!(self, Self::Many([]))
    }
}

fn build_edge_filter_clause(
    namespaces: NamespaceScope<'_>,
    filter: &EdgeFilter,
    params: &mut Vec<Param>,
) -> String {
    let mut conditions = Vec::new();
    match namespaces {
        NamespaceScope::All => {}
        NamespaceScope::One(namespace) => {
            let p = push_param(params, Param::Text(namespace.to_owned()));
            conditions.push(format!("ge.namespace = {p}"));
        }
        NamespaceScope::Many(namespaces) => {
            let p = push_param(params, Param::TextArray(namespaces.to_vec()));
            conditions.push(format!("ge.namespace = ANY({p})"));
        }
    }
    conditions.push("ge.deleted_at IS NULL".to_owned());

    if !filter.ids.is_empty() {
        let ids: Vec<String> = filter
            .ids
            .iter()
            .map(|id| Uuid::from(*id).to_string())
            .collect();
        let p = push_param(params, Param::TextArray(ids));
        conditions.push(format!("ge.id = ANY({p})"));
    }
    if !filter.source_ids.is_empty() {
        let ids: Vec<String> = filter.source_ids.iter().map(Uuid::to_string).collect();
        let p = push_param(params, Param::TextArray(ids));
        conditions.push(format!("ge.source_id = ANY({p})"));
    }
    if !filter.target_ids.is_empty() {
        let ids: Vec<String> = filter.target_ids.iter().map(Uuid::to_string).collect();
        let p = push_param(params, Param::TextArray(ids));
        conditions.push(format!("ge.target_id = ANY({p})"));
    }
    if !filter.relations.is_empty() {
        let rels: Vec<String> = filter.relations.iter().map(ToString::to_string).collect();
        let p = push_param(params, Param::TextArray(rels));
        conditions.push(format!("ge.relation = ANY({p})"));
    }
    if let Some(min_w) = filter.min_weight {
        let p = push_param(params, Param::Float8(min_w));
        conditions.push(format!("ge.weight >= {p}"));
    }
    if let Some(max_w) = filter.max_weight {
        let p = push_param(params, Param::Float8(max_w));
        conditions.push(format!("ge.weight <= {p}"));
    }
    if let Some(ref time_range) = filter.created_at {
        if let Some(start) = time_range.start {
            let p = push_param(params, Param::Int8(start.timestamp_micros()));
            conditions.push(format!("ge.created_at >= {p}"));
        }
        if let Some(end) = time_range.end {
            let p = push_param(params, Param::Int8(end.timestamp_micros()));
            conditions.push(format!("ge.created_at < {p}"));
        }
    }

    format!(" WHERE {}", conditions.join(" AND "))
}

fn fold_endpoint_base_row(counts: &mut EdgeEndpointBaseCounts, source: &str, target: &str, n: u64) {
    let slot = match (source, target) {
        ("entity", "entity") => &mut counts.entity_entity,
        ("entity", "note") => &mut counts.entity_note,
        ("note", "entity") => &mut counts.note_entity,
        ("note", "note") => &mut counts.note_note,
        _ => &mut counts.unresolved,
    };
    *slot = slot.saturating_add(n);
}

fn page_offset_i64(operation: &'static str, page: &PageRequest) -> StorageResult<i64> {
    i64::try_from(page.offset).map_err(|_| StorageError::InvalidInput {
        capability: CAPABILITY,
        operation: operation.into(),
        message: format!(
            "PageRequest: offset must be <= i64::MAX, got {}",
            page.offset
        ),
    })
}

fn traversal_timeout_error(budget: &TraversalExecutionBudget) -> StorageError {
    StorageError::Timeout {
        operation: format!(
            "traverse ({}ms execution budget)",
            budget.max_duration().as_millis()
        )
        .into(),
    }
}

fn traversal_work_error(budget: &TraversalExecutionBudget) -> StorageError {
    StorageError::InvalidInput {
        capability: CAPABILITY,
        operation: "traverse".into(),
        message: format!(
            "traversal work budget exceeded after {} adjacency rows; \
             narrow roots, depth, relations, or result limit",
            budget.work_limit()
        ),
    }
}

fn build_traverse_cte_sql(
    edges_table: &str,
    opts: &TraversalOptions,
    has_namespace: bool,
    has_relations: bool,
    has_min_weight: bool,
) -> String {
    let mut edge_filters = vec!["e.deleted_at IS NULL".to_owned()];
    let mut next_param = 4usize;
    if has_namespace {
        edge_filters.push(format!("e.namespace = ${next_param}"));
        next_param += 1;
    }
    if has_relations {
        edge_filters.push(format!("e.relation = ANY(${next_param})"));
        next_param += 1;
    }
    if has_min_weight {
        edge_filters.push(format!("e.weight >= ${next_param}"));
    }
    let filter_sql = edge_filters.join(" AND ");
    let out_arm = format!(
        "SELECT e.target_id AS next_node, e.id AS edge_id, e.weight \
         FROM {edges_table} AS e \
         WHERE e.source_id = walk.node_id AND {filter_sql}"
    );
    let in_arm = format!(
        "SELECT e.source_id AS next_node, e.id AS edge_id, e.weight \
         FROM {edges_table} AS e \
         WHERE e.target_id = walk.node_id AND {filter_sql}"
    );
    let adjacency = match opts.direction {
        Direction::Out => out_arm,
        Direction::In => in_arm,
        Direction::Both => format!("{out_arm} UNION ALL {in_arm}"),
    };
    format!(
        "WITH RECURSIVE walk(node_id, via_edge, depth, total_weight, path) AS ( \
             SELECT $1::text COLLATE \"C\", \
                    NULL::text COLLATE \"C\", \
                    0::bigint, \
                    0.0::double precision, \
                    ARRAY[$1::text COLLATE \"C\"] \
             UNION ALL \
             SELECT adj.next_node, \
                    adj.edge_id, \
                    walk.depth + 1, \
                    walk.total_weight + adj.weight, \
                    walk.path || adj.next_node \
             FROM walk \
             JOIN LATERAL ({adjacency}) AS adj ON true \
             WHERE walk.depth < $2 \
               AND NOT (adj.next_node = ANY(walk.path)) \
         ) \
         SELECT node_id, via_edge, depth, total_weight \
         FROM walk \
         WHERE depth > 0 \
         LIMIT $3"
    )
}

fn resurrection_required_error(operation: &'static str, edge_id: &str) -> StorageError {
    StorageError::Conflict {
        capability: CAPABILITY,
        operation: operation.into(),
        message: format!("edge {edge_id} is soft-deleted; explicit resurrection is required"),
    }
}

fn is_edge_id_unique_violation(error: &tokio_postgres::Error) -> bool {
    error.as_db_error().is_some_and(|db| {
        *db.code() == SqlState::UNIQUE_VIOLATION
            && matches!(
                db.constraint(),
                Some("graph_edges_pkey" | "idx_graph_edges_id_unique")
            )
    })
}

async fn execute_edge_upsert(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    edge: &Edge,
) -> StorageResult<()> {
    let edges = PostgresStores::table_for(quoted_schema, "graph_edges");
    let id = Uuid::from(edge.id).to_string();
    let (source_id, target_id) = edge
        .relation
        .canonical_endpoints(edge.source_id, edge.target_id);
    let source_id = source_id.to_string();
    let target_id = target_id.to_string();
    let relation = edge.relation.to_string();
    let created_at = edge.created_at.timestamp_micros();
    let updated_at = edge.updated_at.timestamp_micros();
    let deleted_at = edge.deleted_at.map(|value| value.timestamp_micros());
    let metadata = edge
        .metadata
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());

    let by_id_sql = format!(
        "SELECT id, deleted_at FROM {edges} \
         WHERE namespace = $1 AND id = $2 \
         FOR UPDATE"
    );
    let update_sql = format!(
        "UPDATE {edges} SET \
           source_id = $3, target_id = $4, relation = $5, weight = $6, \
           updated_at = $7, metadata = $8, target_backend = $9 \
         WHERE namespace = $1 AND id = $2 AND deleted_at IS NULL \
         RETURNING 1"
    );
    let insert_sql = format!(
        "INSERT INTO {edges} AS e \
           (namespace, id, source_id, target_id, relation, weight, \
            created_at, updated_at, deleted_at, metadata, target_backend) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (namespace, source_id, target_id, relation) DO UPDATE SET \
           weight = excluded.weight, \
           updated_at = excluded.updated_at, \
           deleted_at = e.deleted_at, \
           metadata = excluded.metadata, \
           target_backend = excluded.target_backend \
         WHERE e.deleted_at IS NULL \
         RETURNING id"
    );

    let mut last_id_conflict: Option<tokio_postgres::Error> = None;
    for _ in 0..4 {
        let by_id = tx
            .query_typed(
                &by_id_sql,
                &[(&edge.namespace, Type::TEXT), (&id, Type::TEXT)],
            )
            .await
            .map_err(failed(operation))?;
        if let Some(row) = by_id.first() {
            let existing_id: String = row.try_get(0).map_err(failed(operation))?;
            let existing_deleted: Option<i64> = row.try_get(1).map_err(failed(operation))?;
            if existing_deleted.is_some() {
                return Err(resurrection_required_error(operation, &existing_id));
            }
            tx.query_typed(
                &update_sql,
                &[
                    (&edge.namespace, Type::TEXT),
                    (&id, Type::TEXT),
                    (&source_id, Type::TEXT),
                    (&target_id, Type::TEXT),
                    (&relation, Type::TEXT),
                    (&edge.weight, Type::FLOAT8),
                    (&updated_at, Type::INT8),
                    (&metadata, Type::TEXT),
                    (&edge.target_backend, Type::TEXT),
                ],
            )
            .await
            .map_err(failed(operation))?;
            return Ok(());
        }
        if let Some(previous) = last_id_conflict.take() {
            // If an earlier conflict hit idx_graph_edges_id_unique and no row exists in this
            // namespace, the id belongs to another namespace; propagate the unique error.
            if previous
                .as_db_error()
                .is_some_and(|db| db.constraint() == Some("idx_graph_edges_id_unique"))
            {
                return Err(failed(operation)(previous));
            }
        }

        let savepoint = tx
            .savepoint("edge_upsert_insert")
            .await
            .map_err(failed(operation))?;
        match savepoint
            .query_typed(
                &insert_sql,
                &[
                    (&edge.namespace, Type::TEXT),
                    (&id, Type::TEXT),
                    (&source_id, Type::TEXT),
                    (&target_id, Type::TEXT),
                    (&relation, Type::TEXT),
                    (&edge.weight, Type::FLOAT8),
                    (&created_at, Type::INT8),
                    (&updated_at, Type::INT8),
                    (&deleted_at, Type::INT8),
                    (&metadata, Type::TEXT),
                    (&edge.target_backend, Type::TEXT),
                ],
            )
            .await
        {
            Ok(written) => {
                savepoint.commit().await.map_err(failed(operation))?;
                if written.is_empty() {
                    let tomb_sql = format!(
                        "SELECT id FROM {edges} \
                         WHERE namespace = $1 AND source_id = $2 AND target_id = $3 \
                           AND relation = $4"
                    );
                    let rows = tx
                        .query_typed(
                            &tomb_sql,
                            &[
                                (&edge.namespace, Type::TEXT),
                                (&source_id, Type::TEXT),
                                (&target_id, Type::TEXT),
                                (&relation, Type::TEXT),
                            ],
                        )
                        .await
                        .map_err(failed(operation))?;
                    let existing_id = rows
                        .first()
                        .map(|row| row.try_get::<_, String>(0))
                        .transpose()
                        .map_err(failed(operation))?
                        .unwrap_or(id);
                    return Err(resurrection_required_error(operation, &existing_id));
                }
                return Ok(());
            }
            Err(error) if is_edge_id_unique_violation(&error) => {
                savepoint.rollback().await.map_err(failed(operation))?;
                last_id_conflict = Some(error);
            }
            Err(error) => {
                let _ = savepoint.rollback().await;
                return Err(failed(operation)(error));
            }
        }
    }
    Err(failed(operation)(
        last_id_conflict.expect("retry loop exhausted after edge id conflict"),
    ))
}

async fn insert_edge_if_absent_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    edge: &Edge,
) -> StorageResult<bool> {
    const OP: &str = "insert_edge_if_absent";
    let (source_id, target_id) = edge
        .relation
        .canonical_endpoints(edge.source_id, edge.target_id);
    let id = Uuid::from(edge.id).to_string();
    let source_id = source_id.to_string();
    let target_id = target_id.to_string();
    let relation = edge.relation.to_string();
    let created_at = edge.created_at.timestamp_micros();
    let updated_at = edge.updated_at.timestamp_micros();
    let deleted_at = edge.deleted_at.map(|value| value.timestamp_micros());
    let metadata = edge
        .metadata
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let sql = format!(
        "INSERT INTO {edges} \
           (namespace, id, source_id, target_id, relation, weight, \
            created_at, updated_at, deleted_at, metadata, target_backend) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT DO NOTHING \
         RETURNING 1",
        edges = PostgresStores::table_for(quoted_schema, "graph_edges")
    );
    let rows = tx
        .query_typed(
            &sql,
            &[
                (&edge.namespace, Type::TEXT),
                (&id, Type::TEXT),
                (&source_id, Type::TEXT),
                (&target_id, Type::TEXT),
                (&relation, Type::TEXT),
                (&edge.weight, Type::FLOAT8),
                (&created_at, Type::INT8),
                (&updated_at, Type::INT8),
                (&deleted_at, Type::INT8),
                (&metadata, Type::TEXT),
                (&edge.target_backend, Type::TEXT),
            ],
        )
        .await
        .map_err(failed(OP))?;
    Ok(!rows.is_empty())
}

/// Whether `id` names a live edge endpoint: an undeleted entity or note, an event, or an
/// undeleted edge, the same substrates the SQLite store's endpoint guard accepts. The row found
/// is held `FOR SHARE` until the transaction ends, so a concurrent delete of the endpoint waits
/// for this write rather than leaving the new edge dangling.
async fn endpoint_is_live_in_tx(
    tx: &PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    id: Uuid,
) -> StorageResult<bool> {
    let id = id.to_string();
    for (table, live_only) in [
        ("entities", true),
        ("notes", true),
        ("events", false),
        ("graph_edges", true),
    ] {
        let table = PostgresStores::table_for(quoted_schema, table);
        let live = if live_only {
            " AND deleted_at IS NULL"
        } else {
            ""
        };
        let sql = format!("SELECT 1 FROM {table} WHERE id = $1{live} FOR SHARE");
        let rows = tx
            .query_typed(&sql, &[(&id, Type::TEXT)])
            .await
            .map_err(failed(operation))?;
        if !rows.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The edge row with `edge`'s natural key (`id_only` false) or with its id (`id_only` true) in
/// `edge`'s namespace, deleted or not, locked `FOR UPDATE`. `edge`'s endpoints must already be
/// canonical.
async fn edge_for_update_in_tx(
    tx: &PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    edge: &Edge,
    id_only: bool,
) -> StorageResult<Option<Edge>> {
    let edges = PostgresStores::table_for(quoted_schema, "graph_edges");
    let rows = if id_only {
        let id = Uuid::from(edge.id).to_string();
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {edges} ge \
             WHERE ge.namespace = $1 AND ge.id = $2 FOR UPDATE"
        );
        tx.query_typed(&sql, &[(&edge.namespace, Type::TEXT), (&id, Type::TEXT)])
            .await
    } else {
        let source_id = edge.source_id.to_string();
        let target_id = edge.target_id.to_string();
        let relation = edge.relation.to_string();
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {edges} ge \
             WHERE ge.namespace = $1 AND ge.source_id = $2 AND ge.target_id = $3 \
               AND ge.relation = $4 FOR UPDATE"
        );
        tx.query_typed(
            &sql,
            &[
                (&edge.namespace, Type::TEXT),
                (&source_id, Type::TEXT),
                (&target_id, Type::TEXT),
                (&relation, Type::TEXT),
            ],
        )
        .await
    }
    .map_err(failed(operation))?;
    rows.first()
        .map(|row| read_edge(row, operation))
        .transpose()
}

/// Apply `edge`'s payload to the locked row `previous` that holds its natural key, keeping that
/// row's id and creation time. A tombstone is restored only when `resurrect` is set.
async fn replace_observed_edge_in_tx(
    tx: &PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    edge: &Edge,
    previous: Edge,
    resurrect: bool,
) -> StorageResult<GuardedEdgeUpsertOutcome> {
    if previous.deleted_at.is_some() && !resurrect {
        return Ok(GuardedEdgeUpsertOutcome::Refused(
            EdgeUpsertRefusal::ResurrectionRequired { edge: previous },
        ));
    }
    let edges = PostgresStores::table_for(quoted_schema, "graph_edges");
    let sql = format!(
        "UPDATE {edges} AS ge SET \
           weight = $3, updated_at = $4, deleted_at = NULL, metadata = $5, target_backend = $6 \
         WHERE ge.namespace = $1 AND ge.id = $2 \
         RETURNING {EDGE_COLUMNS}"
    );
    let id = Uuid::from(previous.id).to_string();
    let updated_at = edge.updated_at.timestamp_micros();
    let metadata = edge
        .metadata
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let rows = tx
        .query_typed(
            &sql,
            &[
                (&previous.namespace, Type::TEXT),
                (&id, Type::TEXT),
                (&edge.weight, Type::FLOAT8),
                (&updated_at, Type::INT8),
                (&metadata, Type::TEXT),
                (&edge.target_backend, Type::TEXT),
            ],
        )
        .await
        .map_err(failed(operation))?;
    let row = rows.first().ok_or_else(|| StorageError::Conflict {
        capability: CAPABILITY,
        operation: operation.into(),
        message: format!("edge {id} left its locked row before the update"),
    })?;
    let disposition = if previous.deleted_at.is_some() {
        EdgeUpsertDisposition::Resurrected
    } else {
        EdgeUpsertDisposition::Updated
    };
    Ok(GuardedEdgeUpsertOutcome::Written(EdgeUpsertResult {
        edge: read_edge(row, operation)?,
        disposition,
        previous: Some(previous),
    }))
}

/// Move the locked row `existing`, which holds `edge`'s id under another natural key, onto
/// `edge`'s natural key, as the SQLite store's `ON CONFLICT (namespace, id)` arm does: the row
/// keeps its id and creation time and takes `edge`'s endpoints, relation and payload. No edge held
/// the new natural key, so the outcome is `Created` with no preimage, the outcome the SQLite store
/// reports. A tombstone is moved only when `resurrect` is set; otherwise the call fails, as it does
/// on SQLite. A concurrent insert of the same natural key fails this update on the natural-key
/// constraint, and the call returns that error.
async fn move_observed_edge_in_tx(
    tx: &PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    edge: &Edge,
    existing: Edge,
    resurrect: bool,
) -> StorageResult<GuardedEdgeUpsertOutcome> {
    if existing.deleted_at.is_some() && !resurrect {
        return Err(StorageError::Conflict {
            capability: CAPABILITY,
            operation: operation.into(),
            message: format!(
                "edge id {} names a deleted edge under another natural key and resurrect is not set",
                edge.id
            ),
        });
    }
    let edges = PostgresStores::table_for(quoted_schema, "graph_edges");
    let sql = format!(
        "UPDATE {edges} AS ge SET \
           source_id = $3, target_id = $4, relation = $5, weight = $6, updated_at = $7, \
           deleted_at = NULL, metadata = $8, target_backend = $9 \
         WHERE ge.namespace = $1 AND ge.id = $2 \
         RETURNING {EDGE_COLUMNS}"
    );
    let id = Uuid::from(existing.id).to_string();
    let source_id = edge.source_id.to_string();
    let target_id = edge.target_id.to_string();
    let relation = edge.relation.to_string();
    let updated_at = edge.updated_at.timestamp_micros();
    let metadata = edge
        .metadata
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let rows = tx
        .query_typed(
            &sql,
            &[
                (&existing.namespace, Type::TEXT),
                (&id, Type::TEXT),
                (&source_id, Type::TEXT),
                (&target_id, Type::TEXT),
                (&relation, Type::TEXT),
                (&edge.weight, Type::FLOAT8),
                (&updated_at, Type::INT8),
                (&metadata, Type::TEXT),
                (&edge.target_backend, Type::TEXT),
            ],
        )
        .await
        .map_err(failed(operation))?;
    let row = rows.first().ok_or_else(|| StorageError::Conflict {
        capability: CAPABILITY,
        operation: operation.into(),
        message: format!("edge {id} left its locked row before the move"),
    })?;
    Ok(GuardedEdgeUpsertOutcome::Written(EdgeUpsertResult {
        edge: read_edge(row, operation)?,
        disposition: EdgeUpsertDisposition::Created,
        previous: None,
    }))
}

/// One observed edge upsert inside the caller's write transaction, with the outcome the SQLite
/// store reports: an endpoint refusal (when `guard_endpoints`), a refusal to restore a tombstone
/// without `resurrect`, or the written row with its disposition and preimage.
///
/// A natural-key row is replaced in place. With none, the edge is inserted; an insert that loses
/// a race to a concurrent insert of the same natural key reads that row on the next pass and
/// replaces it. An edge id that already names an edge under another natural key moves that edge
/// onto the new one, as the SQLite store does.
async fn observed_edge_upsert_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    request: &EdgeUpsertRequest,
    guard_endpoints: bool,
) -> StorageResult<GuardedEdgeUpsertOutcome> {
    let mut edge = request.edge.clone();
    let (source_id, target_id) = edge
        .relation
        .canonical_endpoints(edge.source_id, edge.target_id);
    edge.source_id = source_id;
    edge.target_id = target_id;

    if guard_endpoints {
        let missing = MissingEndpoints {
            source: !endpoint_is_live_in_tx(tx, quoted_schema, operation, source_id).await?,
            target: !endpoint_is_live_in_tx(tx, quoted_schema, operation, target_id).await?,
        };
        if missing.any() {
            return Ok(GuardedEdgeUpsertOutcome::Refused(
                EdgeUpsertRefusal::MissingEndpoints(missing),
            ));
        }
    }

    for _ in 0..4 {
        if let Some(previous) =
            edge_for_update_in_tx(tx, quoted_schema, operation, &edge, false).await?
        {
            return replace_observed_edge_in_tx(
                tx,
                quoted_schema,
                operation,
                &edge,
                previous,
                request.resurrect,
            )
            .await;
        }
        if insert_edge_if_absent_in_tx(tx, quoted_schema, &edge).await? {
            let written = edge_for_update_in_tx(tx, quoted_schema, operation, &edge, false)
                .await?
                .ok_or_else(|| StorageError::Conflict {
                    capability: CAPABILITY,
                    operation: operation.into(),
                    message: format!("edge {} was inserted but cannot be read back", edge.id),
                })?;
            return Ok(GuardedEdgeUpsertOutcome::Written(EdgeUpsertResult {
                edge: written,
                disposition: EdgeUpsertDisposition::Created,
                previous: None,
            }));
        }
        if let Some(existing) =
            edge_for_update_in_tx(tx, quoted_schema, operation, &edge, true).await?
        {
            return move_observed_edge_in_tx(
                tx,
                quoted_schema,
                operation,
                &edge,
                existing,
                request.resurrect,
            )
            .await;
        }
    }
    Err(StorageError::Conflict {
        capability: CAPABILITY,
        operation: operation.into(),
        message: format!(
            "edge {} conflicted with another edge on every attempt; its id may be in use in \
             another namespace",
            edge.id
        ),
    })
}

async fn replace_edge_if_unchanged_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    edge: &Edge,
    expected_updated_at: DateTime<Utc>,
    expected_deleted_at: Option<DateTime<Utc>>,
) -> StorageResult<bool> {
    const OP: &str = "replace_edge_if_unchanged";
    let (source_id, target_id) = edge
        .relation
        .canonical_endpoints(edge.source_id, edge.target_id);
    let id = Uuid::from(edge.id).to_string();
    let source_id = source_id.to_string();
    let target_id = target_id.to_string();
    let relation = edge.relation.to_string();
    let updated_at = edge.updated_at.timestamp_micros();
    let deleted_at = edge.deleted_at.map(|value| value.timestamp_micros());
    let metadata = edge
        .metadata
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let expected_updated_at = expected_updated_at.timestamp_micros();
    let expected_deleted_at = expected_deleted_at.map(|value| value.timestamp_micros());
    let sql = format!(
        "UPDATE {edges} SET \
           namespace = $1, source_id = $2, target_id = $3, relation = $4, weight = $5, \
           updated_at = $6, deleted_at = $7, metadata = $8, target_backend = $9 \
         WHERE id = $10 AND updated_at = $11 AND deleted_at IS NOT DISTINCT FROM $12 \
           AND $6 > updated_at \
         RETURNING 1",
        edges = PostgresStores::table_for(quoted_schema, "graph_edges")
    );
    let rows = tx
        .query_typed(
            &sql,
            &[
                (&edge.namespace, Type::TEXT),
                (&source_id, Type::TEXT),
                (&target_id, Type::TEXT),
                (&relation, Type::TEXT),
                (&edge.weight, Type::FLOAT8),
                (&updated_at, Type::INT8),
                (&deleted_at, Type::INT8),
                (&metadata, Type::TEXT),
                (&edge.target_backend, Type::TEXT),
                (&id, Type::TEXT),
                (&expected_updated_at, Type::INT8),
                (&expected_deleted_at, Type::INT8),
            ],
        )
        .await
        .map_err(failed(OP))?;
    Ok(!rows.is_empty())
}

async fn upsert_edges_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    edges: &[Edge],
) -> StorageResult<BatchWriteSummary> {
    const OP: &str = "upsert_edges";
    let attempted = edges.len() as u64;
    let mut affected = 0u64;
    for edge in edges {
        execute_edge_upsert(tx, quoted_schema, OP, edge).await?;
        affected += 1;
    }
    Ok(BatchWriteSummary {
        attempted,
        affected,
        ..BatchWriteSummary::default()
    })
}

async fn delete_edge_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    id: LinkId,
    mode: DeleteMode,
) -> StorageResult<bool> {
    const OP: &str = "delete_edge";
    let id = Uuid::from(id).to_string();
    let rows = match mode {
        DeleteMode::Soft => {
            let now = khive_storage::now_micros();
            let sql = format!(
                "UPDATE {edges} SET deleted_at = $2, updated_at = $2 \
                 WHERE id = $1 AND deleted_at IS NULL \
                 RETURNING 1",
                edges = PostgresStores::table_for(quoted_schema, "graph_edges")
            );
            tx.query_typed(&sql, &[(&id, Type::TEXT), (&now, Type::INT8)])
                .await
                .map_err(failed(OP))?
        }
        DeleteMode::Hard => {
            let sql = format!(
                "DELETE FROM {edges} WHERE id = $1 RETURNING 1",
                edges = PostgresStores::table_for(quoted_schema, "graph_edges")
            );
            tx.query_typed(&sql, &[(&id, Type::TEXT)])
                .await
                .map_err(failed(OP))?
        }
    };
    Ok(!rows.is_empty())
}

async fn purge_incident_edges_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    node_id: Uuid,
) -> StorageResult<u64> {
    const OP: &str = "purge_incident_edges";
    let node_id = node_id.to_string();
    let sql = format!(
        "WITH deleted AS ( \
           DELETE FROM {edges} \
           WHERE source_id = $1 OR target_id = $1 \
           RETURNING 1 \
         ) \
         SELECT count(*)::bigint FROM deleted",
        edges = PostgresStores::table_for(quoted_schema, "graph_edges")
    );
    let rows = tx
        .query_typed(&sql, &[(&node_id, Type::TEXT)])
        .await
        .map_err(failed(OP))?;
    let deleted: i64 = rows
        .first()
        .map(|row| row.try_get(0))
        .transpose()
        .map_err(failed(OP))?
        .unwrap_or(0);
    Ok(deleted as u64)
}

impl PostgresStores {
    fn ambient_namespace_scope(&self) -> NamespaceScope<'_> {
        match self.namespace() {
            Some(namespace) => NamespaceScope::One(namespace),
            None => NamespaceScope::All,
        }
    }

    async fn read_rows(
        &self,
        operation: &'static str,
        sql: &str,
        params: &[Param],
    ) -> StorageResult<Vec<Row>> {
        let typed: Vec<(&(dyn ToSql + Sync), Type)> = params.iter().map(Param::as_typed).collect();
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let rows = transaction
            .query_typed(sql, &typed)
            .await
            .map_err(failed(operation))?;
        transaction.commit().await.map_err(failed(operation))?;
        Ok(rows)
    }

    async fn edge_by_id(
        &self,
        operation: &'static str,
        id: LinkId,
        live_only: bool,
    ) -> StorageResult<Option<Edge>> {
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {} AS ge WHERE ge.id = $1{}",
            self.table("graph_edges"),
            if live_only {
                " AND ge.deleted_at IS NULL"
            } else {
                ""
            }
        );
        let params = [Param::Text(Uuid::from(id).to_string())];
        let rows = self.read_rows(operation, &sql, &params).await?;
        rows.first()
            .map(|row| read_edge(row, operation))
            .transpose()
    }

    fn live_endpoints_condition(&self, alias: &str) -> String {
        let entities = self.table("entities");
        let notes = self.table("notes");
        format!(
            "NOT EXISTS (SELECT 1 FROM {entities} le \
             WHERE le.id = {alias}.source_id AND le.deleted_at IS NOT NULL) \
             AND NOT EXISTS (SELECT 1 FROM {entities} le \
             WHERE le.id = {alias}.target_id AND le.deleted_at IS NOT NULL) \
             AND NOT EXISTS (SELECT 1 FROM {notes} ln \
             WHERE ln.id = {alias}.source_id AND ln.deleted_at IS NOT NULL) \
             AND NOT EXISTS (SELECT 1 FROM {notes} ln \
             WHERE ln.id = {alias}.target_id AND ln.deleted_at IS NOT NULL)"
        )
    }

    fn endpoint_base_case(&self, alias: &str, column: &str) -> String {
        let entities = self.table("entities");
        let notes = self.table("notes");
        format!(
            "CASE WHEN EXISTS (SELECT 1 FROM {entities} be WHERE be.id = {alias}.{column}) \
             THEN 'entity' \
             WHEN EXISTS (SELECT 1 FROM {notes} bn WHERE bn.id = {alias}.{column}) \
             THEN 'note' ELSE 'none' END"
        )
    }

    async fn query_edges_scoped(
        &self,
        operation: &'static str,
        namespaces: NamespaceScope<'_>,
        filter: EdgeFilter,
        sort: Vec<SortOrder<EdgeSortField>>,
        page: PageRequest,
    ) -> StorageResult<Page<Edge>> {
        let offset_i64 = page_offset_i64(operation, &page)?;
        if namespaces.is_empty() {
            return Ok(Page {
                items: Vec::new(),
                total: None,
            });
        }
        let mut params = Vec::new();
        let where_clause = build_edge_filter_clause(namespaces, &filter, &mut params);
        let order_clause = edge_order_clause(&sort);
        let limit_p = push_param(&mut params, Param::Int8(i64::from(page.limit)));
        let offset_p = push_param(&mut params, Param::Int8(offset_i64));
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {} AS ge{where_clause}{order_clause} \
             LIMIT {limit_p} OFFSET {offset_p}",
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let items = rows
            .iter()
            .map(|row| read_edge(row, operation))
            .collect::<StorageResult<Vec<_>>>()?;
        Ok(Page { items, total: None })
    }

    async fn count_edges_scoped(
        &self,
        operation: &'static str,
        namespaces: NamespaceScope<'_>,
        filter: EdgeFilter,
    ) -> StorageResult<u64> {
        if namespaces.is_empty() {
            return Ok(0);
        }
        let mut params = Vec::new();
        let where_clause = build_edge_filter_clause(namespaces, &filter, &mut params);
        let live = self.live_endpoints_condition("ge");
        let sql = format!(
            "SELECT COUNT(*) FROM {} AS ge{where_clause} AND {live}",
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let count: i64 = rows[0].try_get(0).map_err(failed(operation))?;
        Ok(count as u64)
    }

    async fn count_edges_by_relation_scoped(
        &self,
        operation: &'static str,
        namespaces: NamespaceScope<'_>,
    ) -> StorageResult<Vec<(EdgeRelation, u64)>> {
        if namespaces.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = Vec::new();
        let where_clause =
            build_edge_filter_clause(namespaces, &EdgeFilter::default(), &mut params);
        let live = self.live_endpoints_condition("ge");
        let sql = format!(
            "SELECT ge.relation, COUNT(*) FROM {} AS ge{where_clause} AND {live} \
             GROUP BY ge.relation",
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let relation_str: String = row.try_get(0).map_err(failed(operation))?;
            let count: i64 = row.try_get(1).map_err(failed(operation))?;
            out.push((parse_relation(operation, &relation_str)?, count as u64));
        }
        Ok(out)
    }

    async fn count_edges_by_endpoint_base_scoped(
        &self,
        operation: &'static str,
        namespaces: NamespaceScope<'_>,
    ) -> StorageResult<EdgeEndpointBaseCounts> {
        if namespaces.is_empty() {
            return Ok(EdgeEndpointBaseCounts::default());
        }
        let mut params = Vec::new();
        let where_clause =
            build_edge_filter_clause(namespaces, &EdgeFilter::default(), &mut params);
        let live = self.live_endpoints_condition("ge");
        let source_case = self.endpoint_base_case("ge", "source_id");
        let target_case = self.endpoint_base_case("ge", "target_id");
        let sql = format!(
            "SELECT {source_case} AS source_base, {target_case} AS target_base, COUNT(*) \
             FROM {} AS ge{where_clause} AND {live} \
             GROUP BY 1, 2",
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let mut counts = EdgeEndpointBaseCounts::default();
        for row in &rows {
            let source: String = row.try_get(0).map_err(failed(operation))?;
            let target: String = row.try_get(1).map_err(failed(operation))?;
            let count: i64 = row.try_get(2).map_err(failed(operation))?;
            fold_endpoint_base_row(&mut counts, &source, &target, count as u64);
        }
        Ok(counts)
    }

    fn build_neighbor_extra_clause(
        &self,
        query: &NeighborQuery,
        after: Option<&NeighborCursor>,
        neighbor_kinds: Option<&[String]>,
        params: &mut Vec<Param>,
    ) -> (String, String) {
        let mut conditions = Vec::new();
        if let Some(ref rels) = query.relations {
            if !rels.is_empty() {
                let rel_strs: Vec<String> = rels.iter().map(ToString::to_string).collect();
                let p = push_param(params, Param::TextArray(rel_strs));
                conditions.push(format!("hits.relation = ANY({p})"));
            }
        }
        if let Some(min_w) = query.min_weight {
            let p = push_param(params, Param::Float8(min_w));
            conditions.push(format!("hits.weight >= {p}"));
        }
        if let Some(cursor) = after {
            let w_p = push_param(params, Param::Float8(cursor.weight));
            let n_p = push_param(params, Param::Text(cursor.node_id.to_string()));
            let e_p = push_param(params, Param::Text(cursor.edge_id.to_string()));
            conditions.push(format!(
                "(hits.weight < {w_p} OR (hits.weight = {w_p} AND hits.node_id > {n_p}) \
                 OR (hits.weight = {w_p} AND hits.node_id = {n_p} AND hits.edge_id > {e_p}))"
            ));
        }
        if let Some(kinds) = neighbor_kinds.filter(|kinds| !kinds.is_empty()) {
            let k_p = push_param(params, Param::TextArray(kinds.to_vec()));
            let entities = self.table("entities");
            let notes = self.table("notes");
            conditions.push(format!(
                "(EXISTS (SELECT 1 FROM {entities} AS ne \
                          WHERE ne.id = hits.node_id AND ne.namespace = hits.namespace \
                            AND ne.deleted_at IS NULL AND ne.kind = ANY({k_p})) \
                  OR EXISTS (SELECT 1 FROM {notes} AS nn \
                             WHERE nn.id = hits.node_id AND nn.namespace = hits.namespace \
                               AND nn.deleted_at IS NULL AND nn.kind = ANY({k_p})))"
            ));
        }

        let where_extra = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let limit_clause = if let Some(limit) = query.limit {
            let p = push_param(params, Param::Int8(i64::from(limit)));
            format!(" LIMIT {p}")
        } else {
            String::new()
        };
        (where_extra, limit_clause)
    }

    async fn query_neighbors_page(
        &self,
        operation: &'static str,
        node_id: Uuid,
        query: NeighborQuery,
        after: Option<NeighborCursor>,
        neighbor_kinds: Option<Vec<String>>,
    ) -> StorageResult<Vec<NeighborHit>> {
        let edges = self.table("graph_edges");
        let mut params = vec![Param::Text(node_id.to_string())];
        let ns_filter = if let Some(namespace) = self.namespace() {
            let p = push_param(&mut params, Param::Text(namespace.to_owned()));
            format!("namespace = {p} AND ")
        } else {
            String::new()
        };
        let base_out = format!(
            "SELECT target_id AS node_id, id AS edge_id, relation, weight, namespace \
             FROM {edges} WHERE {ns_filter}source_id = $1 AND deleted_at IS NULL"
        );
        let base_in = format!(
            "SELECT source_id AS node_id, id AS edge_id, relation, weight, namespace \
             FROM {edges} WHERE {ns_filter}target_id = $1 AND deleted_at IS NULL"
        );
        let inner = match query.direction {
            Direction::Out => base_out,
            Direction::In => base_in,
            Direction::Both => format!("{base_out} UNION ALL {base_in}"),
        };
        let (where_extra, limit_clause) = self.build_neighbor_extra_clause(
            &query,
            after.as_ref(),
            neighbor_kinds.as_deref(),
            &mut params,
        );
        let sql = format!(
            "SELECT hits.node_id, hits.edge_id, hits.relation, hits.weight \
             FROM ({inner}) AS hits{where_extra} \
             ORDER BY hits.weight DESC, hits.node_id ASC, hits.edge_id ASC{limit_clause}"
        );

        let rows = self.read_rows(operation, &sql, &params).await?;
        count_usage(UsageUnit::DbRoundTrips, 1);
        let mut hits = Vec::with_capacity(rows.len());
        for row in &rows {
            count_usage(UsageUnit::GraphHops, 1);
            let nid_str: String = row.try_get(0).map_err(failed(operation))?;
            let eid_str: String = row.try_get(1).map_err(failed(operation))?;
            let relation_str: String = row.try_get(2).map_err(failed(operation))?;
            let weight: f64 = row.try_get(3).map_err(failed(operation))?;
            hits.push(NeighborHit {
                node_id: parse_uuid(operation, "node_id", &nid_str)?,
                edge_id: parse_uuid(operation, "edge_id", &eid_str)?,
                relation: parse_relation(operation, &relation_str)?,
                weight,
                name: None,
                kind: None,
                entity_type: None,
            });
        }
        Ok(hits)
    }

    async fn query_latest_annotating_note(
        &self,
        operation: &'static str,
        node_id: Uuid,
        kind: &str,
        tag: &str,
        property: Option<(&str, &str)>,
    ) -> StorageResult<Option<(Uuid, i64)>> {
        let edges = self.table("graph_edges");
        let notes = self.table("notes");
        let mut params = vec![
            Param::Text(node_id.to_string()),
            Param::Text(kind.to_owned()),
            Param::Text(tag.to_owned()),
        ];
        let ns_clause = if let Some(namespace) = self.namespace() {
            let p = push_param(&mut params, Param::Text(namespace.to_owned()));
            format!(" AND e.namespace = {p}")
        } else {
            String::new()
        };
        let property_clause = if let Some((key, value)) = property {
            let k_p = push_param(&mut params, Param::Text(key.to_owned()));
            let v_p = push_param(&mut params, Param::Text(value.to_owned()));
            format!(
                " AND jsonb_typeof(n.properties::jsonb) = 'object' \
                  AND jsonb_typeof((n.properties::jsonb) -> {k_p}) = 'string' \
                  AND (((n.properties::jsonb) ->> {k_p}) COLLATE \"C\" = {v_p} COLLATE \"C\")"
            )
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT n.id, n.created_at \
             FROM {edges} AS e \
             JOIN {notes} AS n ON n.id = e.source_id \
             WHERE e.target_id = $1 \
               AND e.relation = 'annotates' \
               AND e.deleted_at IS NULL{ns_clause} \
               AND n.deleted_at IS NULL \
               AND n.kind = $2 \
               AND n.properties IS NOT NULL \
               AND jsonb_typeof((n.properties::jsonb) -> 'tags') = 'array' \
               AND EXISTS ( \
                   SELECT 1 \
                   FROM jsonb_array_elements((n.properties::jsonb) -> 'tags') AS tag(elem) \
                   WHERE jsonb_typeof(tag.elem) = 'string' \
                     AND ((tag.elem #>> '{{}}') COLLATE \"C\" = $3 COLLATE \"C\") \
               ){property_clause} \
             ORDER BY n.created_at DESC, n.id ASC \
             LIMIT 1"
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        rows.first()
            .map(|row| {
                let id: String = row.try_get(0).map_err(failed(operation))?;
                let created_at: i64 = row.try_get(1).map_err(failed(operation))?;
                Ok((parse_uuid(operation, "id", &id)?, created_at))
            })
            .transpose()
    }
}

#[async_trait]
impl GraphStore for PostgresStores {
    async fn upsert_edge(&self, edge: Edge) -> StorageResult<()> {
        const OP: &str = "upsert_edge";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        execute_edge_upsert(&mut tx, self.quoted_schema(), OP, &edge).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(())
    }

    async fn insert_edge_if_absent(&self, edge: Edge) -> StorageResult<bool> {
        const OP: &str = "insert_edge_if_absent";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let inserted = insert_edge_if_absent_in_tx(&mut tx, self.quoted_schema(), &edge).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(inserted)
    }

    async fn replace_edge_if_unchanged(
        &self,
        edge: Edge,
        expected_updated_at: DateTime<Utc>,
        expected_deleted_at: Option<DateTime<Utc>>,
    ) -> StorageResult<bool> {
        const OP: &str = "replace_edge_if_unchanged";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let replaced = replace_edge_if_unchanged_in_tx(
            &mut tx,
            self.quoted_schema(),
            &edge,
            expected_updated_at,
            expected_deleted_at,
        )
        .await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(replaced)
    }

    async fn upsert_edges(&self, edges: Vec<Edge>) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "upsert_edges";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let summary = upsert_edges_in_tx(&mut tx, self.quoted_schema(), &edges).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(summary)
    }

    async fn upsert_edge_guarded(&self, edge: Edge) -> StorageResult<GuardedWriteOutcome> {
        const OP: &str = "upsert_edge_guarded";
        match self
            .upsert_edge_guarded_observed(EdgeUpsertRequest {
                edge,
                resurrect: false,
            })
            .await?
        {
            GuardedEdgeUpsertOutcome::Written(_) => Ok(GuardedWriteOutcome::Written),
            GuardedEdgeUpsertOutcome::Refused(EdgeUpsertRefusal::MissingEndpoints(missing)) => {
                Ok(GuardedWriteOutcome::Refused(missing))
            }
            GuardedEdgeUpsertOutcome::Refused(EdgeUpsertRefusal::ResurrectionRequired {
                edge: existing,
            }) => {
                let existing_id = Uuid::from(existing.id).to_string();
                Err(resurrection_required_error(OP, &existing_id))
            }
        }
    }

    async fn upsert_edge_guarded_observed(
        &self,
        request: EdgeUpsertRequest,
    ) -> StorageResult<GuardedEdgeUpsertOutcome> {
        const OP: &str = "upsert_edge_guarded_observed";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let outcome =
            observed_edge_upsert_in_tx(&mut tx, self.quoted_schema(), OP, &request, true).await?;
        // A refusal wrote nothing; committing it only releases the locks its checks took.
        transaction.commit().await.map_err(failed(OP))?;
        Ok(outcome)
    }

    async fn get_edge(&self, id: LinkId) -> StorageResult<Option<Edge>> {
        self.edge_by_id("get_edge", id, true).await
    }

    async fn get_edge_including_deleted(&self, id: LinkId) -> StorageResult<Option<Edge>> {
        self.edge_by_id("get_edge_including_deleted", id, false)
            .await
    }

    async fn get_edge_by_natural_key_including_deleted(
        &self,
        namespace: &str,
        source_id: Uuid,
        target_id: Uuid,
        relation: EdgeRelation,
    ) -> StorageResult<Option<Edge>> {
        let operation = "get_edge_by_natural_key_including_deleted";
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {} AS ge \
             WHERE ge.namespace = $1 AND ge.source_id = $2 \
               AND ge.target_id = $3 AND ge.relation = $4",
            self.table("graph_edges")
        );
        let params = [
            Param::Text(namespace.to_owned()),
            Param::Text(source_id.to_string()),
            Param::Text(target_id.to_string()),
            Param::Text(relation.to_string()),
        ];
        let rows = self.read_rows(operation, &sql, &params).await?;
        rows.first()
            .map(|row| read_edge(row, operation))
            .transpose()
    }

    async fn get_edges(&self, ids: &[LinkId]) -> StorageResult<Vec<Edge>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let operation = "get_edges";
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {} AS ge \
             WHERE ge.id = ANY($1) AND ge.deleted_at IS NULL",
            self.table("graph_edges")
        );
        let id_strs: Vec<String> = ids.iter().map(|id| Uuid::from(*id).to_string()).collect();
        let rows = self
            .read_rows(operation, &sql, &[Param::TextArray(id_strs)])
            .await?;
        rows.iter().map(|row| read_edge(row, operation)).collect()
    }

    async fn get_edge_read_outcomes(
        &self,
        ids: &[LinkId],
    ) -> StorageResult<Vec<StorageResult<Option<Edge>>>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let operation = "get_edge_read_outcomes";
        let sql = format!(
            "SELECT {EDGE_COLUMNS}, requested.ord \
             FROM unnest($1::text[]) WITH ORDINALITY AS requested(id, ord) \
             LEFT JOIN {} AS ge \
               ON ge.id = requested.id AND ge.deleted_at IS NULL \
             ORDER BY requested.ord ASC",
            self.table("graph_edges")
        );
        let id_strs: Vec<String> = ids.iter().map(|id| Uuid::from(*id).to_string()).collect();
        let rows = self
            .read_rows(operation, &sql, &[Param::TextArray(id_strs)])
            .await?;
        let mut outcomes = Vec::with_capacity(ids.len());
        for row in &rows {
            let ordinal: i64 = row.try_get(11).map_err(failed(operation))?;
            if ordinal != (outcomes.len() + 1) as i64 {
                return Err(StorageError::Internal(format!(
                    "get_edge_read_outcomes: unexpected ordinal {ordinal}"
                )));
            }
            let present: Option<String> = row.try_get(1).map_err(failed(operation))?;
            let outcome = match present {
                None => Ok(None),
                Some(_) => read_edge(row, "get_edge").map(Some),
            };
            outcomes.push(outcome);
        }
        if outcomes.len() != ids.len() {
            return Err(StorageError::Internal(format!(
                "get_edge_read_outcomes: expected {} rows, got {}",
                ids.len(),
                outcomes.len()
            )));
        }
        Ok(outcomes)
    }

    async fn edge_sequence(&self, id: Uuid) -> StorageResult<Option<i64>> {
        let operation = "edge_sequence";
        let sql = format!(
            "SELECT seq FROM {} WHERE edge_id = $1",
            self.table("graph_edges_seq")
        );
        let rows = self
            .read_rows(operation, &sql, &[Param::Text(id.to_string())])
            .await?;
        rows.first()
            .map(|row| row.try_get::<_, i64>(0).map_err(failed(operation)))
            .transpose()
    }

    async fn edge_sequences(&self, ids: &[Uuid]) -> StorageResult<Vec<(Uuid, i64)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let operation = "edge_sequences";
        let sql = format!(
            "SELECT edge_id, seq FROM {} WHERE edge_id = ANY($1)",
            self.table("graph_edges_seq")
        );
        let id_strs: Vec<String> = ids.iter().map(Uuid::to_string).collect();
        let rows = self
            .read_rows(operation, &sql, &[Param::TextArray(id_strs)])
            .await?;
        let mut resolved = Vec::with_capacity(rows.len());
        for row in &rows {
            let id_str: String = row.try_get(0).map_err(failed(operation))?;
            let seq: i64 = row.try_get(1).map_err(failed(operation))?;
            resolved.push((parse_uuid(operation, "edge_id", &id_str)?, seq));
        }
        Ok(resolved)
    }

    async fn delete_edge(&self, id: LinkId, mode: DeleteMode) -> StorageResult<bool> {
        const OP: &str = "delete_edge";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let deleted = delete_edge_in_tx(&mut tx, self.quoted_schema(), id, mode).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(deleted)
    }

    async fn query_edges(
        &self,
        filter: EdgeFilter,
        sort: Vec<SortOrder<EdgeSortField>>,
        page: PageRequest,
    ) -> StorageResult<Page<Edge>> {
        self.query_edges_scoped(
            "query_edges",
            self.ambient_namespace_scope(),
            filter,
            sort,
            page,
        )
        .await
    }

    async fn query_edges_in_namespaces(
        &self,
        namespaces: &[String],
        filter: EdgeFilter,
        sort: Vec<SortOrder<EdgeSortField>>,
        page: PageRequest,
    ) -> StorageResult<Page<Edge>> {
        self.query_edges_scoped(
            "query_edges_in_namespaces",
            NamespaceScope::Many(namespaces),
            filter,
            sort,
            page,
        )
        .await
    }

    async fn count_edges(&self, filter: EdgeFilter) -> StorageResult<u64> {
        self.count_edges_scoped("count_edges", self.ambient_namespace_scope(), filter)
            .await
    }

    async fn count_edges_in_namespaces(
        &self,
        namespaces: &[String],
        filter: EdgeFilter,
    ) -> StorageResult<u64> {
        self.count_edges_scoped(
            "count_edges_in_namespaces",
            NamespaceScope::Many(namespaces),
            filter,
        )
        .await
    }

    async fn count_hidden_incoming_memory_edges(
        &self,
        target_ids: &[String],
        relations: Option<&[String]>,
        visible_namespaces: &[String],
    ) -> StorageResult<Vec<(String, String, u64)>> {
        if target_ids.is_empty() || relations.is_some_and(<[String]>::is_empty) {
            return Ok(Vec::new());
        }
        let operation = "count_hidden_incoming_memory_edges";
        let notes = self.table("notes");
        let live = self.live_endpoints_condition("ge");
        let mut params = vec![
            Param::TextArray(visible_namespaces.to_vec()),
            Param::TextArray(target_ids.to_vec()),
        ];
        let relation_clause = if let Some(relations) = relations {
            let p = push_param(&mut params, Param::TextArray(relations.to_vec()));
            format!(" AND ge.relation = ANY({p})")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT ge.target_id, ge.relation, COUNT(*) \
             FROM {} AS ge \
             WHERE ge.deleted_at IS NULL \
               AND NOT (ge.namespace = ANY($1)) \
               AND ge.target_id = ANY($2) \
               AND EXISTS (SELECT 1 FROM {notes} n WHERE n.id = ge.source_id AND n.kind = 'memory') \
               AND EXISTS (SELECT 1 FROM {notes} n WHERE n.id = ge.target_id AND n.kind = 'memory')\
               {relation_clause} \
               AND {live} \
             GROUP BY ge.target_id, ge.relation",
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let mut counts = Vec::with_capacity(rows.len());
        for row in &rows {
            let target_id: String = row.try_get(0).map_err(failed(operation))?;
            let relation: String = row.try_get(1).map_err(failed(operation))?;
            let count: i64 = row.try_get(2).map_err(failed(operation))?;
            counts.push((target_id, relation, count as u64));
        }
        Ok(counts)
    }

    async fn count_edges_by_relation(&self) -> StorageResult<Vec<(EdgeRelation, u64)>> {
        self.count_edges_by_relation_scoped(
            "count_edges_by_relation",
            self.ambient_namespace_scope(),
        )
        .await
    }

    async fn count_edges_by_relation_in_namespaces(
        &self,
        namespaces: &[String],
    ) -> StorageResult<Vec<(EdgeRelation, u64)>> {
        self.count_edges_by_relation_scoped(
            "count_edges_by_relation_in_namespaces",
            NamespaceScope::Many(namespaces),
        )
        .await
    }

    async fn count_edges_by_endpoint_base(&self) -> StorageResult<EdgeEndpointBaseCounts> {
        self.count_edges_by_endpoint_base_scoped(
            "count_edges_by_endpoint_base",
            self.ambient_namespace_scope(),
        )
        .await
    }

    async fn count_edges_by_endpoint_base_in_namespaces(
        &self,
        namespaces: &[String],
    ) -> StorageResult<EdgeEndpointBaseCounts> {
        self.count_edges_by_endpoint_base_scoped(
            "count_edges_by_endpoint_base_in_namespaces",
            NamespaceScope::Many(namespaces),
        )
        .await
    }

    async fn count_edges_by_relation_and_endpoint_base_in_namespaces(
        &self,
        namespaces: &[String],
    ) -> StorageResult<Vec<(EdgeRelation, EdgeEndpointBaseCounts)>> {
        if namespaces.is_empty() {
            return Ok(Vec::new());
        }
        let operation = "count_edges_by_relation_and_endpoint_base_in_namespaces";
        let entities = self.table("entities");
        let notes = self.table("notes");
        let sql = format!(
            "SELECT e.relation, \
             CASE WHEN se.id IS NOT NULL THEN 'entity' \
                  WHEN sn.id IS NOT NULL THEN 'note' ELSE 'none' END AS source_base, \
             CASE WHEN te.id IS NOT NULL THEN 'entity' \
                  WHEN tn.id IS NOT NULL THEN 'note' ELSE 'none' END AS target_base, \
             COUNT(*) \
             FROM (SELECT relation, source_id, target_id \
                   FROM {} \
                   WHERE namespace = ANY($1) AND deleted_at IS NULL) e \
             LEFT JOIN {entities} se ON se.id = e.source_id \
             LEFT JOIN {notes} sn ON sn.id = e.source_id \
             LEFT JOIN {entities} te ON te.id = e.target_id \
             LEFT JOIN {notes} tn ON tn.id = e.target_id \
             WHERE se.deleted_at IS NULL AND sn.deleted_at IS NULL \
               AND te.deleted_at IS NULL AND tn.deleted_at IS NULL \
             GROUP BY 1, 2, 3",
            self.table("graph_edges")
        );
        let rows = self
            .read_rows(operation, &sql, &[Param::TextArray(namespaces.to_vec())])
            .await?;
        let mut totals: HashMap<EdgeRelation, EdgeEndpointBaseCounts> = HashMap::new();
        for row in &rows {
            let relation_str: String = row.try_get(0).map_err(failed(operation))?;
            let source: String = row.try_get(1).map_err(failed(operation))?;
            let target: String = row.try_get(2).map_err(failed(operation))?;
            let count: i64 = row.try_get(3).map_err(failed(operation))?;
            let relation = parse_relation(operation, &relation_str)?;
            fold_endpoint_base_row(
                totals.entry(relation).or_default(),
                &source,
                &target,
                count as u64,
            );
        }
        Ok(totals.into_iter().collect())
    }

    async fn query_edges_after(
        &self,
        filter: EdgeFilter,
        after: Option<Uuid>,
        limit: u32,
    ) -> StorageResult<EdgeSeekPage> {
        let operation = "query_edges_after";
        let limit_usize = limit as usize;
        let probe_limit = i64::from(limit) + 1;
        let mut params = Vec::new();
        let mut where_clause =
            build_edge_filter_clause(self.ambient_namespace_scope(), &filter, &mut params);
        if let Some(cursor) = after {
            let p = push_param(&mut params, Param::Text(cursor.to_string()));
            where_clause.push_str(&format!(" AND ge.id > {p}"));
        }
        let limit_p = push_param(&mut params, Param::Int8(probe_limit));
        let sql = format!(
            "SELECT {EDGE_COLUMNS} FROM {} AS ge{where_clause} \
             ORDER BY ge.id ASC LIMIT {limit_p}",
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let mut items = rows
            .iter()
            .map(|row| read_edge(row, operation))
            .collect::<StorageResult<Vec<_>>>()?;
        let has_more = items.len() > limit_usize;
        if has_more {
            items.truncate(limit_usize);
        }
        let next_after = if has_more {
            items.last().map(|edge| Uuid::from(edge.id))
        } else {
            None
        };
        Ok(EdgeSeekPage { items, next_after })
    }

    async fn query_edges_sequence_after(
        &self,
        filter: EdgeFilter,
        after: Option<SeekCursor>,
        limit: u32,
    ) -> StorageResult<SeekPage<Edge>> {
        if limit == 0 {
            return Ok(SeekPage::default());
        }
        let operation = "query_edges_sequence_after";
        let limit_usize = limit as usize;
        let probe_limit = i64::from(limit) + 1;
        let mut params = Vec::new();
        let mut where_clause =
            build_edge_filter_clause(self.ambient_namespace_scope(), &filter, &mut params);
        if let Some(cursor) = after {
            let p = push_param(&mut params, Param::Int8(cursor.sequence));
            where_clause.push_str(&format!(" AND s.seq > {p}"));
        }
        let limit_p = push_param(&mut params, Param::Int8(probe_limit));
        let sql = format!(
            "SELECT {EDGE_COLUMNS}, s.seq \
             FROM {} AS s \
             JOIN {} AS ge ON ge.id = s.edge_id{where_clause} \
             ORDER BY s.seq ASC LIMIT {limit_p}",
            self.table("graph_edges_seq"),
            self.table("graph_edges")
        );
        let rows = self.read_rows(operation, &sql, &params).await?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in &rows {
            let edge = read_edge(row, operation)?;
            let sequence: i64 = row.try_get(11).map_err(failed(operation))?;
            entries.push((edge, sequence));
        }
        let has_more = entries.len() > limit_usize;
        if has_more {
            entries.truncate(limit_usize);
        }
        let next_after = if has_more {
            entries.last().map(|(edge, sequence)| SeekCursor {
                sequence: *sequence,
                id: Uuid::from(edge.id),
            })
        } else {
            None
        };
        let items = entries.into_iter().map(|(edge, _)| edge).collect();
        Ok(SeekPage { items, next_after })
    }

    async fn neighbors(
        &self,
        node_id: Uuid,
        query: NeighborQuery,
    ) -> StorageResult<Vec<NeighborHit>> {
        self.query_neighbors_page("neighbors", node_id, query, None, None)
            .await
    }

    async fn neighbors_page(
        &self,
        node_id: Uuid,
        query: NeighborQuery,
        after: Option<NeighborCursor>,
        neighbor_kinds: Option<Vec<String>>,
    ) -> StorageResult<Vec<NeighborHit>> {
        self.query_neighbors_page("neighbors_page", node_id, query, after, neighbor_kinds)
            .await
    }

    async fn neighbors_both_directions(
        &self,
        node_id: Uuid,
        query: NeighborQuery,
    ) -> StorageResult<Vec<DirectedNeighborHit>> {
        let operation = "neighbors_both_directions";
        let edges = self.table("graph_edges");
        let mut params = vec![Param::Text(node_id.to_string())];
        let ns_filter = if let Some(namespace) = self.namespace() {
            let p = push_param(&mut params, Param::Text(namespace.to_owned()));
            format!("namespace = {p} AND ")
        } else {
            String::new()
        };
        let base_out = format!(
            "SELECT target_id AS node_id, id AS edge_id, relation, weight, 'out'::text AS dir \
             FROM {edges} WHERE {ns_filter}source_id = $1 AND deleted_at IS NULL"
        );
        let base_in = format!(
            "SELECT source_id AS node_id, id AS edge_id, relation, weight, 'in'::text AS dir \
             FROM {edges} WHERE {ns_filter}target_id = $1 AND deleted_at IS NULL"
        );
        let (where_extra, limit_clause) =
            self.build_neighbor_extra_clause(&query, None, None, &mut params);
        let sql = format!(
            "SELECT hits.node_id, hits.edge_id, hits.relation, hits.weight, hits.dir \
             FROM ({base_out} UNION ALL {base_in}) AS hits{where_extra} \
             ORDER BY hits.weight DESC, hits.node_id ASC, \
                      CASE hits.dir WHEN 'out' THEN 0 ELSE 1 END ASC, hits.edge_id ASC{limit_clause}"
        );

        let rows = self.read_rows(operation, &sql, &params).await?;
        count_usage(UsageUnit::DbRoundTrips, 1);
        let mut hits = Vec::with_capacity(rows.len());
        for row in &rows {
            count_usage(UsageUnit::GraphHops, 1);
            let nid_str: String = row.try_get(0).map_err(failed(operation))?;
            let eid_str: String = row.try_get(1).map_err(failed(operation))?;
            let relation_str: String = row.try_get(2).map_err(failed(operation))?;
            let weight: f64 = row.try_get(3).map_err(failed(operation))?;
            let dir_str: String = row.try_get(4).map_err(failed(operation))?;
            let direction = if dir_str == "out" {
                Direction::Out
            } else {
                Direction::In
            };
            hits.push(DirectedNeighborHit {
                hit: NeighborHit {
                    node_id: parse_uuid(operation, "node_id", &nid_str)?,
                    edge_id: parse_uuid(operation, "edge_id", &eid_str)?,
                    relation: parse_relation(operation, &relation_str)?,
                    weight,
                    name: None,
                    kind: None,
                    entity_type: None,
                },
                direction,
            });
        }
        Ok(hits)
    }

    async fn batch_neighbors(
        &self,
        sources: &[Uuid],
        query: NeighborQuery,
    ) -> StorageResult<Vec<(Uuid, NeighborHit)>> {
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let operation = "batch_neighbors";
        let mut seen_sources = HashSet::with_capacity(sources.len());
        let unique_sources: Vec<Uuid> = sources
            .iter()
            .copied()
            .filter(|source| seen_sources.insert(*source))
            .collect();
        let source_strs: Vec<String> = unique_sources.iter().map(Uuid::to_string).collect();

        let mut params = vec![Param::TextArray(source_strs)];
        let mut extra_conditions = Vec::new();
        if let Some(namespace) = self.namespace() {
            let p = push_param(&mut params, Param::Text(namespace.to_owned()));
            extra_conditions.push(format!("edges.namespace = {p}"));
        }
        if let Some(ref rels) = query.relations {
            if !rels.is_empty() {
                let rel_strs: Vec<String> = rels.iter().map(ToString::to_string).collect();
                let p = push_param(&mut params, Param::TextArray(rel_strs));
                extra_conditions.push(format!("edges.relation = ANY({p})"));
            }
        }
        if let Some(min_w) = query.min_weight {
            let p = push_param(&mut params, Param::Float8(min_w));
            extra_conditions.push(format!("edges.weight >= {p}"));
        }
        let where_extra = if extra_conditions.is_empty() {
            String::new()
        } else {
            format!(" AND {}", extra_conditions.join(" AND "))
        };

        let edges = self.table("graph_edges");
        let build_arm = |direction_out: bool| -> String {
            let (filter_col, node_col) = if direction_out {
                ("source_id", "target_id")
            } else {
                ("target_id", "source_id")
            };
            format!(
                "SELECT requested.origin_id, edges.{node_col} AS node_id, \
                        edges.id AS edge_id, edges.relation, edges.weight \
                 FROM requested \
                 JOIN {edges} AS edges ON edges.{filter_col} = requested.origin_id \
                 WHERE edges.deleted_at IS NULL{where_extra}"
            )
        };
        let combined_inner = match query.direction {
            Direction::Out => build_arm(true),
            Direction::In => build_arm(false),
            Direction::Both => format!("{} UNION ALL {}", build_arm(true), build_arm(false)),
        };

        let sql = if let Some(limit) = query.limit {
            let lim_p = push_param(&mut params, Param::Int8(i64::from(limit)));
            format!(
                "WITH requested(origin_id) AS (SELECT unnest($1::text[])) \
                 SELECT origin_id, node_id, edge_id, relation, weight \
                 FROM ( \
                     SELECT origin_id, node_id, edge_id, relation, weight, \
                            ROW_NUMBER() OVER ( \
                                PARTITION BY origin_id \
                                ORDER BY weight DESC, node_id ASC, edge_id ASC \
                            ) AS rn \
                     FROM ({combined_inner}) AS combined \
                 ) AS ranked \
                 WHERE rn <= {lim_p}"
            )
        } else {
            format!(
                "WITH requested(origin_id) AS (SELECT unnest($1::text[])) \
                 SELECT origin_id, node_id, edge_id, relation, weight \
                 FROM ({combined_inner}) AS combined"
            )
        };

        let rows = self.read_rows(operation, &sql, &params).await?;
        count_usage(UsageUnit::DbRoundTrips, 1);

        let requested: HashSet<Uuid> = unique_sources.iter().copied().collect();
        let mut grouped: HashMap<Uuid, Vec<NeighborHit>> =
            HashMap::with_capacity(unique_sources.len());
        for row in &rows {
            count_usage(UsageUnit::GraphHops, 1);
            let origin_str: String = row.try_get(0).map_err(failed(operation))?;
            let nid_str: String = row.try_get(1).map_err(failed(operation))?;
            let eid_str: String = row.try_get(2).map_err(failed(operation))?;
            let relation_str: String = row.try_get(3).map_err(failed(operation))?;
            let weight: f64 = row.try_get(4).map_err(failed(operation))?;
            let origin = parse_uuid(operation, "origin_id", &origin_str)?;
            if !requested.contains(&origin) {
                return Err(StorageError::Internal(format!(
                    "batch_neighbors returned unrequested origin {origin}"
                )));
            }
            grouped.entry(origin).or_default().push(NeighborHit {
                node_id: parse_uuid(operation, "node_id", &nid_str)?,
                edge_id: parse_uuid(operation, "edge_id", &eid_str)?,
                relation: parse_relation(operation, &relation_str)?,
                weight,
                name: None,
                kind: None,
                entity_type: None,
            });
        }

        for hits in grouped.values_mut() {
            hits.sort_by(|a, b| {
                b.weight
                    .partial_cmp(&a.weight)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.node_id.cmp(&b.node_id))
                    .then(a.edge_id.cmp(&b.edge_id))
            });
        }

        let mut ordered = Vec::new();
        for &source in sources {
            if let Some(hits) = grouped.get(&source) {
                ordered.extend(hits.iter().cloned().map(|hit| (source, hit)));
            }
        }
        Ok(ordered)
    }

    async fn latest_annotating_note(
        &self,
        node_id: Uuid,
        kind: &str,
        tag: &str,
    ) -> StorageResult<Option<(Uuid, i64)>> {
        self.query_latest_annotating_note("latest_annotating_note", node_id, kind, tag, None)
            .await
    }

    async fn latest_annotating_note_with_property(
        &self,
        node_id: Uuid,
        kind: &str,
        tag: &str,
        property_key: &str,
        property_value: &str,
    ) -> StorageResult<Option<(Uuid, i64)>> {
        self.query_latest_annotating_note(
            "latest_annotating_note_with_property",
            node_id,
            kind,
            tag,
            Some((property_key, property_value)),
        )
        .await
    }

    async fn traverse(&self, request: TraversalRequest) -> StorageResult<Vec<GraphPath>> {
        let operation = "traverse";
        request
            .validate()
            .map_err(|message| StorageError::InvalidInput {
                capability: CAPABILITY,
                operation: operation.into(),
                message,
            })?;
        if request.roots.is_empty() {
            return Ok(Vec::new());
        }

        let budget = request.execution_budget;
        let outer_context = khive_storage::capture_request_read_context();
        if outer_context.stop_reason().is_some() {
            return Err(StorageError::Timeout {
                operation: operation.into(),
            });
        }
        if budget.is_expired() {
            return Err(traversal_timeout_error(&budget));
        }

        let mut distinct_roots = HashSet::with_capacity(request.roots.len());
        let roots: Vec<Uuid> = request
            .roots
            .iter()
            .copied()
            .filter(|root| distinct_roots.insert(*root))
            .collect();
        let opts = request.options;
        let result_limit = opts.effective_limit() as usize;

        if opts.max_depth == 0 || result_limit == 0 {
            if !request.include_roots {
                return Ok(Vec::new());
            }
            return Ok(roots
                .into_iter()
                .map(|root_id| GraphPath {
                    root_id,
                    nodes: vec![PathNode {
                        node_id: root_id,
                        via_edge: None,
                        depth: 0,
                        weight: 0.0,
                        name: None,
                        kind: None,
                        properties: None,
                    }],
                    total_weight: 0.0,
                })
                .collect());
        }

        let relation_strs: Option<Vec<String>> = opts
            .relations
            .as_ref()
            .filter(|rels| !rels.is_empty())
            .map(|rels| rels.iter().map(ToString::to_string).collect());
        let scope_namespace = self.namespace();
        let sql = build_traverse_cte_sql(
            &self.table("graph_edges"),
            &opts,
            scope_namespace.is_some(),
            relation_strs.is_some(),
            opts.min_weight.is_some(),
        );

        let mut counted_queries = 0u64;
        let mut counted_rows = 0u64;

        let outcome: StorageResult<Vec<GraphPath>> = async {
            let mut store = self.store().await?;
            let transaction = store.begin_read_transaction().await?;
            let mut all_paths = Vec::with_capacity(roots.len());

            for root_id in roots {
                if outer_context.stop_reason().is_some() {
                    return Err(StorageError::Timeout {
                        operation: operation.into(),
                    });
                }
                if budget.is_expired() {
                    return Err(traversal_timeout_error(&budget));
                }
                let remaining_ms = budget.remaining_duration().as_millis();
                if remaining_ms == 0 {
                    return Err(traversal_timeout_error(&budget));
                }
                let timeout_ms = remaining_ms.min(i64::MAX as u128).to_string();
                transaction
                    .query_typed(
                        "SELECT set_config('statement_timeout', $1, true)",
                        &[(&timeout_ms, Type::TEXT)],
                    )
                    .await
                    .map_err(failed(operation))?;

                let row_cap = budget.remaining_work().saturating_add(1);
                let mut params = vec![
                    Param::Text(root_id.to_string()),
                    Param::Int8(opts.max_depth as i64),
                    Param::Int8(i64::try_from(row_cap).unwrap_or(i64::MAX)),
                ];
                if let Some(namespace) = scope_namespace {
                    params.push(Param::Text(namespace.to_owned()));
                }
                if let Some(ref rels) = relation_strs {
                    params.push(Param::TextArray(rels.clone()));
                }
                if let Some(min_w) = opts.min_weight {
                    params.push(Param::Float8(min_w));
                }
                let typed: Vec<(&(dyn ToSql + Sync), Type)> =
                    params.iter().map(Param::as_typed).collect();

                counted_queries += 1;
                let rows = transaction
                    .query_typed(&sql, &typed)
                    .await
                    .map_err(|error| {
                        if error.code() == Some(&SqlState::QUERY_CANCELED) {
                            traversal_timeout_error(&budget)
                        } else {
                            failed(operation)(error)
                        }
                    })?;

                let mut seen = HashSet::new();
                seen.insert(root_id);
                let mut nodes =
                    Vec::with_capacity(result_limit + usize::from(request.include_roots));
                if request.include_roots {
                    nodes.push(PathNode {
                        node_id: root_id,
                        via_edge: None,
                        depth: 0,
                        weight: 0.0,
                        name: None,
                        kind: None,
                        properties: None,
                    });
                }
                let mut non_root_count = 0usize;

                for row in &rows {
                    counted_rows += 1;
                    if outer_context.stop_reason().is_some() {
                        return Err(StorageError::Timeout {
                            operation: operation.into(),
                        });
                    }
                    if budget.is_expired() {
                        return Err(traversal_timeout_error(&budget));
                    }
                    if !budget.try_consume_row() {
                        return Err(traversal_work_error(&budget));
                    }
                    let node_str: String = row.try_get(0).map_err(failed(operation))?;
                    let edge_str: String = row.try_get(1).map_err(failed(operation))?;
                    let depth_i64: i64 = row.try_get(2).map_err(failed(operation))?;
                    let total_weight: f64 = row.try_get(3).map_err(failed(operation))?;

                    let node_id = parse_uuid(operation, "node_id", &node_str)?;
                    if !seen.insert(node_id) {
                        continue;
                    }
                    let via_edge = parse_uuid(operation, "via_edge", &edge_str)?;
                    let depth = usize::try_from(depth_i64)
                        .map_err(|error| undecodable(operation, "depth", error))?;
                    nodes.push(PathNode {
                        node_id,
                        via_edge: Some(via_edge),
                        depth,
                        weight: total_weight,
                        name: None,
                        kind: None,
                        properties: None,
                    });
                    non_root_count += 1;
                    if non_root_count == result_limit {
                        break;
                    }
                }

                if !nodes.is_empty() {
                    let total_weight = nodes.iter().map(|node| node.weight).fold(0.0_f64, f64::max);
                    all_paths.push(GraphPath {
                        root_id,
                        nodes,
                        total_weight,
                    });
                }
            }

            transaction.commit().await.map_err(failed(operation))?;
            Ok(all_paths)
        }
        .await;

        count_usage(UsageUnit::DbRoundTrips, counted_queries);
        count_usage(UsageUnit::GraphHops, counted_rows);
        outcome
    }

    async fn purge_incident_edges(&self, node_id: Uuid) -> StorageResult<u64> {
        const OP: &str = "purge_incident_edges";
        let mut store = self.store_for_write(OP).await?;
        let transaction = store.begin_write_transaction(OP).await?;
        let mut tx = PgTx::new(transaction.client());
        let deleted = purge_incident_edges_in_tx(&mut tx, self.quoted_schema(), node_id).await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(deleted)
    }
}

#[async_trait]
impl GraphStore for PgWriteUnit<'_> {
    async fn upsert_edge(&self, edge: Edge) -> StorageResult<()> {
        const OP: &str = "upsert_edge";
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx(OP)?;
        execute_edge_upsert(&mut tx, self.quoted_schema(), OP, &edge).await
    }

    async fn insert_edge_if_absent(&self, edge: Edge) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("insert_edge_if_absent")?;
        insert_edge_if_absent_in_tx(&mut tx, self.quoted_schema(), &edge).await
    }

    /// The guarded observed upsert on this unit's transaction, with the endpoint guard on. A
    /// refusal writes nothing; the caller decides whether the unit commits or rolls back.
    async fn upsert_edge_guarded_observed(
        &self,
        request: EdgeUpsertRequest,
    ) -> StorageResult<GuardedEdgeUpsertOutcome> {
        const OP: &str = "upsert_edge_guarded_observed";
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx(OP)?;
        observed_edge_upsert_in_tx(&mut tx, self.quoted_schema(), OP, &request, true).await
    }

    async fn replace_edge_if_unchanged(
        &self,
        edge: Edge,
        expected_updated_at: DateTime<Utc>,
        expected_deleted_at: Option<DateTime<Utc>>,
    ) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("replace_edge_if_unchanged")?;
        replace_edge_if_unchanged_in_tx(
            &mut tx,
            self.quoted_schema(),
            &edge,
            expected_updated_at,
            expected_deleted_at,
        )
        .await
    }

    async fn upsert_edges(&self, edges: Vec<Edge>) -> StorageResult<BatchWriteSummary> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("upsert_edges")?;
        upsert_edges_in_tx(&mut tx, self.quoted_schema(), &edges).await
    }

    async fn get_edge(&self, _id: LinkId) -> StorageResult<Option<Edge>> {
        Err(unserved(CAPABILITY, "get_edge"))
    }

    async fn get_edge_including_deleted(&self, _id: LinkId) -> StorageResult<Option<Edge>> {
        Err(unserved(CAPABILITY, "get_edge_including_deleted"))
    }

    async fn get_edge_by_natural_key_including_deleted(
        &self,
        _namespace: &str,
        _source_id: Uuid,
        _target_id: Uuid,
        _relation: EdgeRelation,
    ) -> StorageResult<Option<Edge>> {
        Err(unserved(
            CAPABILITY,
            "get_edge_by_natural_key_including_deleted",
        ))
    }

    async fn delete_edge(&self, id: LinkId, mode: DeleteMode) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("delete_edge")?;
        delete_edge_in_tx(&mut tx, self.quoted_schema(), id, mode).await
    }

    async fn query_edges(
        &self,
        _filter: EdgeFilter,
        _sort: Vec<SortOrder<EdgeSortField>>,
        _page: PageRequest,
    ) -> StorageResult<Page<Edge>> {
        Err(unserved(CAPABILITY, "query_edges"))
    }

    async fn count_edges(&self, _filter: EdgeFilter) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_edges"))
    }

    async fn count_edges_by_relation(&self) -> StorageResult<Vec<(EdgeRelation, u64)>> {
        Err(unserved(CAPABILITY, "count_edges_by_relation"))
    }

    async fn query_edges_after(
        &self,
        _filter: EdgeFilter,
        _after: Option<Uuid>,
        _limit: u32,
    ) -> StorageResult<EdgeSeekPage> {
        Err(unserved(CAPABILITY, "query_edges_after"))
    }

    async fn neighbors(
        &self,
        _node_id: Uuid,
        _query: NeighborQuery,
    ) -> StorageResult<Vec<NeighborHit>> {
        Err(unserved(CAPABILITY, "neighbors"))
    }

    async fn traverse(&self, _request: TraversalRequest) -> StorageResult<Vec<GraphPath>> {
        Err(unserved(CAPABILITY, "traverse"))
    }

    async fn purge_incident_edges(&self, node_id: Uuid) -> StorageResult<u64> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("purge_incident_edges")?;
        purge_incident_edges_in_tx(&mut tx, self.quoted_schema(), node_id).await
    }
}
