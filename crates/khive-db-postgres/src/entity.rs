//! [`EntityStore`] on Postgres. Reads by id and write operations are served; read queries and
//! counts refuse by name until the change that serves them.

use async_trait::async_trait;
use khive_storage::{
    BatchWriteSummary, DeleteMode, Entity, EntityAlias, EntityAliasOrigin, EntityFilter,
    EntityStore, Page, PageRequest, StorageCapability, StorageError, StorageResult,
};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Row};
use uuid::Uuid;

use crate::pg_error::classify_batch_pg_error;
use crate::stores::{unserved, PgTx, PostgresStores};
use crate::write_unit::PgWriteUnit;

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
fn entity_columns(quoted_schema: &str) -> String {
    format!(
        "e.id, e.namespace, e.kind, e.entity_type, e.name, e.description, e.properties, \
         e.tags, e.created_at, e.updated_at, e.deleted_at, e.merged_into, e.merge_event_id, \
         e.content_ref, e.version, \
         COALESCE((SELECT json_agg(json_build_array(a.alias, a.origin))::text \
         FROM {aliases} a WHERE a.namespace = e.namespace AND a.entity_id = e.id), '[]')",
        aliases = PostgresStores::table_for(quoted_schema, "entity_aliases")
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

async fn execute_entity_upsert(
    client: &Client,
    quoted_schema: &str,
    entity: &Entity,
) -> Result<(), tokio_postgres::Error> {
    let sql = format!(
        "INSERT INTO {entities} AS e \
           (id, namespace, kind, entity_type, name, description, properties, tags, \
            created_at, updated_at, deleted_at, merged_into, merge_event_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
         ON CONFLICT (id) DO UPDATE SET \
           namespace = excluded.namespace, \
           kind = excluded.kind, \
           entity_type = excluded.entity_type, \
           name = excluded.name, \
           description = excluded.description, \
           properties = excluded.properties, \
           tags = excluded.tags, \
           created_at = excluded.created_at, \
           updated_at = excluded.updated_at, \
           deleted_at = excluded.deleted_at, \
           merged_into = excluded.merged_into, \
           merge_event_id = excluded.merge_event_id, \
           version = e.version + 1",
        entities = PostgresStores::table_for(quoted_schema, "entities")
    );
    let id = entity.id.to_string();
    let properties = entity
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let tags = serde_json::to_string(&entity.tags).unwrap_or_else(|_| "[]".to_owned());
    let merged_into = entity.merged_into.map(|value| value.to_string());
    let merge_event_id = entity.merge_event_id.map(|value| value.to_string());
    client
        .query_typed(
            &sql,
            &[
                (&id, Type::TEXT),
                (&entity.namespace, Type::TEXT),
                (&entity.kind, Type::TEXT),
                (&entity.entity_type, Type::TEXT),
                (&entity.name, Type::TEXT),
                (&entity.description, Type::TEXT),
                (&properties, Type::TEXT),
                (&tags, Type::TEXT),
                (&entity.created_at, Type::INT8),
                (&entity.updated_at, Type::INT8),
                (&entity.deleted_at, Type::INT8),
                (&merged_into, Type::TEXT),
                (&merge_event_id, Type::TEXT),
            ],
        )
        .await?;
    Ok(())
}

async fn upsert_entity_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    entity: &Entity,
) -> StorageResult<()> {
    execute_entity_upsert(tx.client(), quoted_schema, entity)
        .await
        .map_err(failed("upsert_entity"))
}

async fn insert_entity_if_absent_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    entity: &Entity,
) -> StorageResult<bool> {
    let sql = format!(
        "INSERT INTO {entities} \
           (id, namespace, kind, entity_type, name, description, properties, tags, \
            created_at, updated_at, deleted_at, merged_into, merge_event_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13) \
         ON CONFLICT DO NOTHING \
         RETURNING 1",
        entities = PostgresStores::table_for(quoted_schema, "entities")
    );
    let id = entity.id.to_string();
    let properties = entity
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let tags = serde_json::to_string(&entity.tags).unwrap_or_else(|_| "[]".to_owned());
    let merged_into = entity.merged_into.map(|value| value.to_string());
    let merge_event_id = entity.merge_event_id.map(|value| value.to_string());
    let rows = tx
        .query_typed(
            &sql,
            &[
                (&id, Type::TEXT),
                (&entity.namespace, Type::TEXT),
                (&entity.kind, Type::TEXT),
                (&entity.entity_type, Type::TEXT),
                (&entity.name, Type::TEXT),
                (&entity.description, Type::TEXT),
                (&properties, Type::TEXT),
                (&tags, Type::TEXT),
                (&entity.created_at, Type::INT8),
                (&entity.updated_at, Type::INT8),
                (&entity.deleted_at, Type::INT8),
                (&merged_into, Type::TEXT),
                (&merge_event_id, Type::TEXT),
            ],
        )
        .await
        .map_err(failed("insert_entity_if_absent"))?;
    Ok(!rows.is_empty())
}

async fn upsert_entities_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    entities: &[Entity],
) -> StorageResult<BatchWriteSummary> {
    let attempted = entities.len() as u64;
    let mut summary = BatchWriteSummary {
        attempted,
        ..BatchWriteSummary::default()
    };
    for (index, entity) in entities.iter().enumerate() {
        let savepoint = tx
            .savepoint("entity_batch_item")
            .await
            .map_err(failed("upsert_entities"))?;
        match execute_entity_upsert(savepoint.client(), quoted_schema, entity).await {
            Ok(()) => {
                savepoint
                    .commit()
                    .await
                    .map_err(failed("upsert_entities"))?;
                summary.affected = summary.affected.saturating_add(1);
            }
            Err(error) => {
                let (class, retryability) = classify_batch_pg_error(&error);
                let message = error.to_string();
                savepoint
                    .rollback()
                    .await
                    .map_err(failed("upsert_entities"))?;
                summary.record_failure(
                    index,
                    Some(entity.id.to_string()),
                    class,
                    retryability,
                    message,
                );
            }
        }
    }
    Ok(summary)
}

async fn replace_entity_if_unchanged_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    entity: &Entity,
    expected_updated_at: i64,
    expected_deleted_at: Option<i64>,
) -> StorageResult<bool> {
    let sql = format!(
        "UPDATE {entities} SET \
           namespace = $1, kind = $2, entity_type = $3, name = $4, description = $5, \
           properties = $6, tags = $7, updated_at = $8, deleted_at = $9, \
           merged_into = $10, merge_event_id = $11, version = version + 1 \
         WHERE id = $12 AND updated_at = $13 AND deleted_at IS NOT DISTINCT FROM $14 \
           AND $8 > updated_at AND version = $15 \
         RETURNING 1",
        entities = PostgresStores::table_for(quoted_schema, "entities")
    );
    let id = entity.id.to_string();
    let properties = entity
        .properties
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_default());
    let tags = serde_json::to_string(&entity.tags).unwrap_or_else(|_| "[]".to_owned());
    let merged_into = entity.merged_into.map(|value| value.to_string());
    let merge_event_id = entity.merge_event_id.map(|value| value.to_string());
    let rows = tx
        .query_typed(
            &sql,
            &[
                (&entity.namespace, Type::TEXT),
                (&entity.kind, Type::TEXT),
                (&entity.entity_type, Type::TEXT),
                (&entity.name, Type::TEXT),
                (&entity.description, Type::TEXT),
                (&properties, Type::TEXT),
                (&tags, Type::TEXT),
                (&entity.updated_at, Type::INT8),
                (&entity.deleted_at, Type::INT8),
                (&merged_into, Type::TEXT),
                (&merge_event_id, Type::TEXT),
                (&id, Type::TEXT),
                (&expected_updated_at, Type::INT8),
                (&expected_deleted_at, Type::INT8),
                (&entity.version, Type::INT8),
            ],
        )
        .await
        .map_err(failed("replace_entity_if_unchanged"))?;
    Ok(!rows.is_empty())
}

/// The entity `id` names, live only or whatever its deletion state.
async fn entity_by_id_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    operation: &'static str,
    id: Uuid,
    live_only: bool,
) -> StorageResult<Option<Entity>> {
    let sql = format!(
        "SELECT {} FROM {} e WHERE e.id = $1{}",
        entity_columns(quoted_schema),
        PostgresStores::table_for(quoted_schema, "entities"),
        if live_only {
            " AND e.deleted_at IS NULL"
        } else {
            ""
        }
    );
    let id = id.to_string();
    let rows = tx
        .query_typed(&sql, &[(&id, Type::TEXT)])
        .await
        .map_err(failed(operation))?;
    rows.first()
        .map(|row| read_entity(row, operation))
        .transpose()
}

async fn delete_entity_in_tx(
    tx: &mut PgTx<'_>,
    quoted_schema: &str,
    id: Uuid,
    mode: DeleteMode,
) -> StorageResult<bool> {
    const OP: &str = "delete_entity";
    let id = id.to_string();
    let rows = match mode {
        DeleteMode::Soft => {
            let now = khive_storage::now_micros();
            let sql = format!(
                "UPDATE {entities} SET deleted_at = $1, version = version + 1 \
                 WHERE id = $2 AND deleted_at IS NULL \
                 RETURNING 1",
                entities = PostgresStores::table_for(quoted_schema, "entities")
            );
            tx.query_typed(&sql, &[(&now, Type::INT8), (&id, Type::TEXT)])
                .await
                .map_err(failed(OP))?
        }
        DeleteMode::Hard => {
            let sql = format!(
                "DELETE FROM {entities} WHERE id = $1 RETURNING 1",
                entities = PostgresStores::table_for(quoted_schema, "entities")
            );
            tx.query_typed(&sql, &[(&id, Type::TEXT)])
                .await
                .map_err(failed(OP))?
        }
    };
    Ok(!rows.is_empty())
}

#[async_trait]
impl EntityStore for PostgresStores {
    async fn upsert_entity(&self, entity: Entity) -> StorageResult<()> {
        let mut store = self.store_for_write("upsert_entity").await?;
        let transaction = store.begin_write_transaction("upsert_entity").await?;
        let mut tx = PgTx::new(transaction.client());
        upsert_entity_in_tx(&mut tx, self.quoted_schema(), &entity).await?;
        transaction
            .commit()
            .await
            .map_err(failed("upsert_entity"))?;
        Ok(())
    }

    async fn insert_entity_if_absent(&self, entity: Entity) -> StorageResult<bool> {
        let mut store = self.store_for_write("insert_entity_if_absent").await?;
        let transaction = store
            .begin_write_transaction("insert_entity_if_absent")
            .await?;
        let mut tx = PgTx::new(transaction.client());
        let inserted =
            insert_entity_if_absent_in_tx(&mut tx, self.quoted_schema(), &entity).await?;
        transaction
            .commit()
            .await
            .map_err(failed("insert_entity_if_absent"))?;
        Ok(inserted)
    }

    async fn upsert_entities(&self, entities: Vec<Entity>) -> StorageResult<BatchWriteSummary> {
        let mut store = self.store_for_write("upsert_entities").await?;
        let transaction = store.begin_write_transaction("upsert_entities").await?;
        let mut tx = PgTx::new(transaction.client());
        let summary = upsert_entities_in_tx(&mut tx, self.quoted_schema(), &entities).await?;
        transaction
            .commit()
            .await
            .map_err(failed("upsert_entities"))?;
        Ok(summary)
    }

    async fn replace_entity_if_unchanged(
        &self,
        entity: Entity,
        expected_updated_at: i64,
        expected_deleted_at: Option<i64>,
    ) -> StorageResult<bool> {
        let mut store = self.store_for_write("replace_entity_if_unchanged").await?;
        let transaction = store
            .begin_write_transaction("replace_entity_if_unchanged")
            .await?;
        let mut tx = PgTx::new(transaction.client());
        let replaced = replace_entity_if_unchanged_in_tx(
            &mut tx,
            self.quoted_schema(),
            &entity,
            expected_updated_at,
            expected_deleted_at,
        )
        .await?;
        transaction
            .commit()
            .await
            .map_err(failed("replace_entity_if_unchanged"))?;
        Ok(replaced)
    }

    async fn get_entity(&self, id: Uuid) -> StorageResult<Option<Entity>> {
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let mut tx = PgTx::new(transaction.client());
        let entity =
            entity_by_id_in_tx(&mut tx, self.quoted_schema(), "get_entity", id, true).await?;
        transaction.commit().await.map_err(failed("get_entity"))?;
        Ok(entity)
    }

    async fn delete_entity(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool> {
        let mut store = self.store_for_write("delete_entity").await?;
        let transaction = store.begin_write_transaction("delete_entity").await?;
        let mut tx = PgTx::new(transaction.client());
        let deleted = delete_entity_in_tx(&mut tx, self.quoted_schema(), id, mode).await?;
        transaction
            .commit()
            .await
            .map_err(failed("delete_entity"))?;
        Ok(deleted)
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
        let mut store = self.store().await?;
        let transaction = store.begin_read_transaction().await?;
        let mut tx = PgTx::new(transaction.client());
        let entity = entity_by_id_in_tx(
            &mut tx,
            self.quoted_schema(),
            "get_entity_including_deleted",
            id,
            false,
        )
        .await?;
        transaction
            .commit()
            .await
            .map_err(failed("get_entity_including_deleted"))?;
        Ok(entity)
    }
}

#[async_trait]
impl EntityStore for PgWriteUnit<'_> {
    async fn upsert_entity(&self, entity: Entity) -> StorageResult<()> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("upsert_entity")?;
        upsert_entity_in_tx(&mut tx, self.quoted_schema(), &entity).await
    }

    async fn insert_entity_if_absent(&self, entity: Entity) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("insert_entity_if_absent")?;
        insert_entity_if_absent_in_tx(&mut tx, self.quoted_schema(), &entity).await
    }

    async fn upsert_entities(&self, entities: Vec<Entity>) -> StorageResult<BatchWriteSummary> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("upsert_entities")?;
        upsert_entities_in_tx(&mut tx, self.quoted_schema(), &entities).await
    }

    async fn replace_entity_if_unchanged(
        &self,
        entity: Entity,
        expected_updated_at: i64,
        expected_deleted_at: Option<i64>,
    ) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("replace_entity_if_unchanged")?;
        replace_entity_if_unchanged_in_tx(
            &mut tx,
            self.quoted_schema(),
            &entity,
            expected_updated_at,
            expected_deleted_at,
        )
        .await
    }

    async fn get_entity(&self, id: Uuid) -> StorageResult<Option<Entity>> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("get_entity")?;
        entity_by_id_in_tx(&mut tx, self.quoted_schema(), "get_entity", id, true).await
    }

    async fn delete_entity(&self, id: Uuid, mode: DeleteMode) -> StorageResult<bool> {
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("delete_entity")?;
        delete_entity_in_tx(&mut tx, self.quoted_schema(), id, mode).await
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
        let mut guard = self.lock_tx().await;
        let mut tx = guard.tx("get_entity_including_deleted")?;
        entity_by_id_in_tx(
            &mut tx,
            self.quoted_schema(),
            "get_entity_including_deleted",
            id,
            false,
        )
        .await
    }
}
