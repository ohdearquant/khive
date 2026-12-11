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
use tokio_postgres::Transaction;
use uuid::Uuid;

use crate::stores::{unserved, PostgresStores};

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

impl PostgresStores {
    async fn execute_edge_upsert(
        &self,
        transaction: &mut Transaction<'_>,
        operation: &'static str,
        edge: &Edge,
    ) -> StorageResult<()> {
        let edges = self.table("graph_edges");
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
            let by_id = transaction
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
                transaction
                    .query_typed(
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

            let savepoint = transaction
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
                        let rows = transaction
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
}

#[async_trait]
impl GraphStore for PostgresStores {
    async fn upsert_edge(&self, edge: Edge) -> StorageResult<()> {
        const OP: &str = "upsert_edge";
        let mut store = self.store().await;
        let mut transaction = store.write_transaction(OP).await?;
        self.execute_edge_upsert(&mut transaction, OP, &edge)
            .await?;
        transaction.commit().await.map_err(failed(OP))?;
        Ok(())
    }

    async fn insert_edge_if_absent(&self, edge: Edge) -> StorageResult<bool> {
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
            edges = self.table("graph_edges")
        );
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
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
        transaction.commit().await.map_err(failed(OP))?;
        Ok(!rows.is_empty())
    }

    async fn replace_edge_if_unchanged(
        &self,
        edge: Edge,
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
            edges = self.table("graph_edges")
        );
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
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
        transaction.commit().await.map_err(failed(OP))?;
        Ok(!rows.is_empty())
    }

    async fn upsert_edges(&self, edges: Vec<Edge>) -> StorageResult<BatchWriteSummary> {
        const OP: &str = "upsert_edges";
        let attempted = edges.len() as u64;
        let mut affected = 0u64;
        let mut store = self.store().await;
        let mut transaction = store.write_transaction(OP).await?;
        for edge in &edges {
            self.execute_edge_upsert(&mut transaction, OP, edge).await?;
            affected += 1;
        }
        transaction.commit().await.map_err(failed(OP))?;
        Ok(BatchWriteSummary {
            attempted,
            affected,
            ..BatchWriteSummary::default()
        })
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
        let id = Uuid::from(id).to_string();
        let mut store = self.store().await;
        let rows = match mode {
            DeleteMode::Soft => {
                let now = khive_storage::now_micros();
                let sql = format!(
                    "UPDATE {edges} SET deleted_at = $2, updated_at = $2 \
                     WHERE id = $1 AND deleted_at IS NULL \
                     RETURNING 1",
                    edges = self.table("graph_edges")
                );
                let transaction = store.write_transaction(OP).await?;
                let rows = transaction
                    .query_typed(&sql, &[(&id, Type::TEXT), (&now, Type::INT8)])
                    .await
                    .map_err(failed(OP))?;
                transaction.commit().await.map_err(failed(OP))?;
                rows
            }
            DeleteMode::Hard => {
                let sql = format!(
                    "DELETE FROM {edges} WHERE id = $1 RETURNING 1",
                    edges = self.table("graph_edges")
                );
                let transaction = store.write_transaction(OP).await?;
                let rows = transaction
                    .query_typed(&sql, &[(&id, Type::TEXT)])
                    .await
                    .map_err(failed(OP))?;
                transaction.commit().await.map_err(failed(OP))?;
                rows
            }
        };
        Ok(!rows.is_empty())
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
        let node_id = node_id.to_string();
        let sql = format!(
            "WITH deleted AS ( \
               DELETE FROM {edges} \
               WHERE source_id = $1 OR target_id = $1 \
               RETURNING 1 \
             ) \
             SELECT count(*)::bigint FROM deleted",
            edges = self.table("graph_edges")
        );
        let mut store = self.store().await;
        let transaction = store.write_transaction(OP).await?;
        let rows = transaction
            .query_typed(&sql, &[(&node_id, Type::TEXT)])
            .await
            .map_err(failed(OP))?;
        let deleted: i64 = rows
            .first()
            .map(|row| row.try_get(0))
            .transpose()
            .map_err(failed(OP))?
            .unwrap_or(0);
        transaction.commit().await.map_err(failed(OP))?;
        Ok(deleted as u64)
    }
}
