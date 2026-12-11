//! [`NoteStore`] on Postgres. Reads are served; every write refuses by name until the change
//! that serves it.

use async_trait::async_trait;
use khive_storage::{
    BatchWriteSummary, DeleteMode, Note, NoteFilter, NoteStore, Page, PageRequest,
    StorageCapability, StorageResult,
};
use serde_json::Value;
use uuid::Uuid;

use crate::stores::{unserved, PostgresStores};

const CAPABILITY: StorageCapability = StorageCapability::Notes;

#[async_trait]
impl NoteStore for PostgresStores {
    async fn upsert_note(&self, _note: Note) -> StorageResult<()> {
        Err(unserved(CAPABILITY, "upsert_note"))
    }

    async fn upsert_notes(&self, _notes: Vec<Note>) -> StorageResult<BatchWriteSummary> {
        Err(unserved(CAPABILITY, "upsert_notes"))
    }

    async fn get_note(&self, id: Uuid) -> StorageResult<Option<Note>> {
        Ok(self.notes_by_id("get_note", &[id], true).await?.pop())
    }

    async fn get_note_including_deleted(&self, id: Uuid) -> StorageResult<Option<Note>> {
        Ok(self
            .notes_by_id("get_note_including_deleted", &[id], false)
            .await?
            .pop())
    }

    async fn delete_note(&self, _id: Uuid, _mode: DeleteMode) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "delete_note"))
    }

    async fn update_note_properties(
        &self,
        _id: Uuid,
        _properties: Option<Value>,
        _updated_at: i64,
    ) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "update_note_properties"))
    }

    async fn set_note_property(
        &self,
        _id: Uuid,
        _key: &str,
        _value: Value,
        _updated_at: i64,
    ) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "set_note_property"))
    }

    async fn try_patch_note_property(
        &self,
        _id: Uuid,
        _namespace: &str,
        _filter: &NoteFilter,
        _json_path: &str,
        _value: Value,
        _updated_at: i64,
    ) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "try_patch_note_property"))
    }

    async fn query_notes(
        &self,
        namespace: &str,
        kind: Option<&str>,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        let filter = NoteFilter {
            kind: kind.map(str::to_owned),
            ..Default::default()
        };
        self.note_page(
            "query_notes",
            namespace,
            &filter,
            page,
            crate::note_query::NoteRead::Counted,
        )
        .await
    }

    async fn query_notes_count_free(
        &self,
        namespace: &str,
        kind: Option<&str>,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        let filter = NoteFilter {
            kind: kind.map(str::to_owned),
            ..Default::default()
        };
        self.note_page(
            "query_notes_count_free",
            namespace,
            &filter,
            page,
            crate::note_query::NoteRead::CountFree,
        )
        .await
    }

    async fn query_notes_filtered(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        self.note_page(
            "query_notes_filtered",
            namespace,
            filter,
            page,
            crate::note_query::NoteRead::Counted,
        )
        .await
    }

    async fn query_notes_filtered_count_free(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        self.note_page(
            "query_notes_filtered_count_free",
            namespace,
            filter,
            page,
            crate::note_query::NoteRead::CountFree,
        )
        .await
    }

    async fn count_notes_filtered_in_snapshot(
        &self,
        namespace: &str,
        filters: &[NoteFilter],
    ) -> StorageResult<Vec<u64>> {
        self.note_counts("count_notes_filtered_in_snapshot", namespace, filters, None)
            .await
    }

    async fn count_notes_filtered_bounded_in_snapshot(
        &self,
        namespace: &str,
        filters: &[NoteFilter],
        cap: u32,
    ) -> StorageResult<Vec<khive_storage::BoundedCount>> {
        self.bounded_note_counts(namespace, filters, cap).await
    }

    async fn note_sequence(&self, id: Uuid) -> StorageResult<Option<i64>> {
        self.note_sequence_of(id).await
    }

    async fn query_notes_filtered_after(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        after: Option<khive_storage::SeekCursor>,
        limit: u32,
    ) -> StorageResult<khive_storage::SeekPage<Note>> {
        self.notes_after_sequence(namespace, filter, after, limit)
            .await
    }

    async fn query_notes_filtered_bounded(
        &self,
        namespace: &str,
        filter: &NoteFilter,
        max_rows: u32,
    ) -> StorageResult<Vec<Note>> {
        self.notes_bounded(namespace, filter, max_rows).await
    }

    async fn count_notes(&self, namespace: &str, kind: Option<&str>) -> StorageResult<u64> {
        self.live_note_count("count_notes", namespace, Vec::new(), kind)
            .await
    }

    async fn count_notes_in_namespaces(
        &self,
        namespaces: &[String],
        kind: Option<&str>,
    ) -> StorageResult<u64> {
        if namespaces.is_empty() {
            return Ok(0);
        }
        self.live_note_count("count_notes_in_namespaces", "", namespaces.to_vec(), kind)
            .await
    }

    async fn count_notes_by_kind(
        &self,
        namespaces: &[String],
        annotates: Option<Uuid>,
    ) -> StorageResult<Option<Vec<(String, u64)>>> {
        Ok(Some(self.note_counts_by_kind(namespaces, annotates).await?))
    }

    async fn get_live_notes_by_key(
        &self,
        namespace: &str,
        key: &str,
        kind: Option<&str>,
    ) -> StorageResult<Vec<Note>> {
        self.live_notes_by_key(namespace, key, kind).await
    }

    async fn get_notes_batch(&self, ids: &[Uuid]) -> StorageResult<Vec<Note>> {
        self.notes_by_id("get_notes_batch", ids, true).await
    }

    async fn get_notes_batch_including_deleted(&self, ids: &[Uuid]) -> StorageResult<Vec<Note>> {
        self.notes_by_id("get_notes_batch_including_deleted", ids, false)
            .await
    }

    async fn get_note_visibility_batch(
        &self,
        ids: &[Uuid],
    ) -> StorageResult<Vec<khive_storage::NoteVisibility>> {
        self.note_visibility(ids).await
    }

    async fn try_insert_note(&self, _note: Note) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "try_insert_note"))
    }
}
