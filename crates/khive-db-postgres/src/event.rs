//! [`EventStore`] on Postgres. Every operation refuses by name until the change that serves it.

use async_trait::async_trait;
use khive_storage::{
    BatchWriteSummary, Event, EventFilter, EventStore, Page, PageRequest, StorageCapability,
    StorageResult,
};
use uuid::Uuid;

use crate::stores::{unserved, PostgresStores};

const CAPABILITY: StorageCapability = StorageCapability::Events;

#[async_trait]
impl EventStore for PostgresStores {
    async fn append_event(&self, _event: Event) -> StorageResult<()> {
        Err(unserved(CAPABILITY, "append_event"))
    }

    async fn append_events(&self, _events: Vec<Event>) -> StorageResult<BatchWriteSummary> {
        Err(unserved(CAPABILITY, "append_events"))
    }

    async fn get_event(&self, _id: Uuid) -> StorageResult<Option<Event>> {
        Err(unserved(CAPABILITY, "get_event"))
    }

    async fn query_events(
        &self,
        _filter: EventFilter,
        _page: PageRequest,
    ) -> StorageResult<Page<Event>> {
        Err(unserved(CAPABILITY, "query_events"))
    }

    async fn count_events(&self, _filter: EventFilter) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_events"))
    }
}
