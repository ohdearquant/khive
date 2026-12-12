//! [`GraphStore`] on Postgres. Core write operations are served; read, query and traversal
//! operations refuse by name until the change that serves them.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use khive_storage::{
    BatchWriteSummary, DeleteMode, Edge, EdgeFilter, EdgeRelation, EdgeSeekPage, EdgeSortField,
    GraphPath, GraphStore, LinkId, NeighborHit, NeighborQuery, Page, PageRequest, SortOrder,
    StorageCapability, StorageError, StorageResult, TraversalRequest,
};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use uuid::Uuid;

use crate::stores::{unserved, PgTx, PostgresStores};
use crate::write_unit::PgWriteUnit;

const CAPABILITY: StorageCapability = StorageCapability::Graph;

fn failed(operation: &'static str) -> impl Fn(tokio_postgres::Error) -> StorageError {
    move |error| StorageError::driver(CAPABILITY, operation, error)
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
