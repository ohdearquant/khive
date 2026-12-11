//! [`NoteStore`] on Postgres. Every operation refuses by name until the change that serves it.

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

    async fn get_note(&self, _id: Uuid) -> StorageResult<Option<Note>> {
        Err(unserved(CAPABILITY, "get_note"))
    }

    async fn get_note_including_deleted(&self, _id: Uuid) -> StorageResult<Option<Note>> {
        Err(unserved(CAPABILITY, "get_note_including_deleted"))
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
        _namespace: &str,
        _kind: Option<&str>,
        _page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        Err(unserved(CAPABILITY, "query_notes"))
    }

    async fn query_notes_filtered(
        &self,
        _namespace: &str,
        _filter: &NoteFilter,
        _page: PageRequest,
    ) -> StorageResult<Page<Note>> {
        Err(unserved(CAPABILITY, "query_notes_filtered"))
    }

    async fn query_notes_filtered_bounded(
        &self,
        _namespace: &str,
        _filter: &NoteFilter,
        _max_rows: u32,
    ) -> StorageResult<Vec<Note>> {
        Err(unserved(CAPABILITY, "query_notes_filtered_bounded"))
    }

    async fn count_notes(&self, _namespace: &str, _kind: Option<&str>) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_notes"))
    }

    async fn try_insert_note(&self, _note: Note) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "try_insert_note"))
    }
}
