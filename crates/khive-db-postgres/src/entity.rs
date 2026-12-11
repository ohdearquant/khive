//! [`EntityStore`] on Postgres. Reads by id are served; every other operation refuses by name
//! until the change that serves it.

use async_trait::async_trait;
use khive_storage::{
    BatchWriteSummary, DeleteMode, Entity, EntityAlias, EntityAliasOrigin, EntityFilter,
    EntityStore, Page, PageRequest, StorageCapability, StorageError, StorageResult,
};
use tokio_postgres::types::Type;
use tokio_postgres::Row;
use uuid::Uuid;

use crate::stores::{unserved, PostgresStores};

const CAPABILITY: StorageCapability = StorageCapability::Entities;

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
            format!("entities.{column}: {error}"),
        ),
    )
}

fn parse_uuid(operation: &'static str, column: &str, text: &str) -> StorageResult<Uuid> {
    Uuid::parse_str(text).map_err(|error| undecodable(operation, column, error))
}

/// The columns an entity read selects from the entities table under the alias `e`, in the
/// order [`read_entity`] takes them. The aliases come last, as one JSON array of
/// `[alias, origin]` pairs.
fn entity_columns(stores: &PostgresStores) -> String {
    format!(
        "e.id, e.namespace, e.kind, e.entity_type, e.name, e.description, e.properties, \
         e.tags, e.created_at, e.updated_at, e.deleted_at, e.merged_into, e.merge_event_id, \
         e.content_ref, e.version, \
         COALESCE((SELECT json_agg(json_build_array(a.alias, a.origin))::text \
         FROM {aliases} a WHERE a.namespace = e.namespace AND a.entity_id = e.id), '[]')",
        aliases = stores.table("entity_aliases")
    )
}

fn read_aliases(operation: &'static str, text: &str) -> StorageResult<Vec<EntityAlias>> {
    let pairs: Vec<(String, String)> =
        serde_json::from_str(text).map_err(|error| undecodable(operation, "aliases", error))?;
    let mut aliases = pairs
        .into_iter()
        .map(|(alias, stored)| match EntityAliasOrigin::parse(&stored) {
            Some(origin) => Ok(EntityAlias { alias, origin }),
            None => Err(undecodable(
                operation,
                "aliases",
                format!("unknown origin {stored:?}"),
            )),
        })
        .collect::<StorageResult<Vec<_>>>()?;
    aliases.sort();
    Ok(aliases)
}

/// One entity from a row of [`entity_columns`].
fn read_entity(row: &Row, operation: &'static str) -> StorageResult<Entity> {
    let get = failed(operation);
    let id: String = row.try_get(0).map_err(&get)?;
    let properties: Option<String> = row.try_get(6).map_err(&get)?;
    let tags: String = row.try_get(7).map_err(&get)?;
    let merged_into: Option<String> = row.try_get(11).map_err(&get)?;
    let merge_event_id: Option<String> = row.try_get(12).map_err(&get)?;
    let aliases: String = row.try_get(15).map_err(&get)?;
    Ok(Entity {
        id: parse_uuid(operation, "id", &id)?,
        namespace: row.try_get(1).map_err(&get)?,
        kind: row.try_get(2).map_err(&get)?,
        entity_type: row.try_get(3).map_err(&get)?,
        name: row.try_get(4).map_err(&get)?,
        description: row.try_get(5).map_err(&get)?,
        properties: properties
            .map(|text| {
                serde_json::from_str(&text)
                    .map_err(|error| undecodable(operation, "properties", error))
            })
            .transpose()?,
        tags: serde_json::from_str(&tags).map_err(|error| undecodable(operation, "tags", error))?,
        created_at: row.try_get(8).map_err(&get)?,
        updated_at: row.try_get(9).map_err(&get)?,
        version: row.try_get(14).map_err(&get)?,
        deleted_at: row.try_get(10).map_err(&get)?,
        merged_into: merged_into
            .as_deref()
            .map(|text| parse_uuid(operation, "merged_into", text))
            .transpose()?,
        merge_event_id: merge_event_id
            .as_deref()
            .map(|text| parse_uuid(operation, "merge_event_id", text))
            .transpose()?,
        content_ref: row.try_get(13).map_err(&get)?,
        aliases: read_aliases(operation, &aliases)?,
    })
}

impl PostgresStores {
    /// The entity `id` names, live only or whatever its deletion state.
    async fn entity_by_id(
        &self,
        operation: &'static str,
        id: Uuid,
        live_only: bool,
    ) -> StorageResult<Option<Entity>> {
        let sql = format!(
            "SELECT {} FROM {} e WHERE e.id = $1{}",
            entity_columns(self),
            self.table("entities"),
            if live_only {
                " AND e.deleted_at IS NULL"
            } else {
                ""
            }
        );
        let id = id.to_string();
        let mut store = self.store().await;
        let transaction = store.read_transaction().await?;
        let rows = transaction
            .query_typed(&sql, &[(&id, Type::TEXT)])
            .await
            .map_err(failed(operation))?;
        let entity = rows
            .first()
            .map(|row| read_entity(row, operation))
            .transpose()?;
        transaction.commit().await.map_err(failed(operation))?;
        Ok(entity)
    }
}

#[async_trait]
impl EntityStore for PostgresStores {
    async fn upsert_entity(&self, _entity: Entity) -> StorageResult<()> {
        Err(unserved(CAPABILITY, "upsert_entity"))
    }

    async fn upsert_entities(&self, _entities: Vec<Entity>) -> StorageResult<BatchWriteSummary> {
        Err(unserved(CAPABILITY, "upsert_entities"))
    }

    async fn get_entity(&self, id: Uuid) -> StorageResult<Option<Entity>> {
        self.entity_by_id("get_entity", id, true).await
    }

    async fn delete_entity(&self, _id: Uuid, _mode: DeleteMode) -> StorageResult<bool> {
        Err(unserved(CAPABILITY, "delete_entity"))
    }

    async fn query_entities(
        &self,
        _namespace: &str,
        _filter: EntityFilter,
        _page: PageRequest,
    ) -> StorageResult<Page<Entity>> {
        Err(unserved(CAPABILITY, "query_entities"))
    }

    async fn count_entities(&self, _namespace: &str, _filter: EntityFilter) -> StorageResult<u64> {
        Err(unserved(CAPABILITY, "count_entities"))
    }

    async fn get_entity_including_deleted(&self, id: Uuid) -> StorageResult<Option<Entity>> {
        self.entity_by_id("get_entity_including_deleted", id, false)
            .await
    }
}
