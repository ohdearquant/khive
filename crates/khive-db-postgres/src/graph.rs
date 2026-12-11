//! [`GraphStore`] on Postgres. Every operation refuses by name until the change that serves it.

use async_trait::async_trait;
use khive_storage::{
    BatchWriteSummary, DeleteMode, Edge, EdgeFilter, EdgeRelation, EdgeSeekPage, EdgeSortField,
    GraphPath, GraphStore, LinkId, NeighborHit, NeighborQuery, Page, PageRequest, SortOrder,
    StorageCapability, StorageResult, TraversalRequest,
};
use uuid::Uuid;

use crate::stores::{unserved, PostgresStores};

const CAPABILITY: StorageCapability = StorageCapability::Graph;

#[async_trait]
impl GraphStore for PostgresStores {
    async fn upsert_edge(&self, _edge: Edge) -> StorageResult<()> {
        Err(unserved(CAPABILITY, "upsert_edge"))
    }

    async fn upsert_edges(&self, _edges: Vec<Edge>) -> StorageResult<BatchWriteSummary> {
        Err(unserved(CAPABILITY, "upsert_edges"))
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

    async fn delete_edge(&self, _id: LinkId, _mode: DeleteMode) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "delete_edge"))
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

    async fn purge_incident_edges(&self, _node_id: Uuid) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "purge_incident_edges"))
    }
}
