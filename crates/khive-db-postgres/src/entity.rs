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

    /// One offset page of the entities `filter` selects, newest first. The total is counted in
    /// the same snapshot unless the page is count-free, a names_ci lookup, or a complete id
    /// lookup, as on SQLite.
    async fn entity_page(
        &self,
        namespace: &str,
        filter: EntityFilter,
        page: PageRequest,
        count_free: bool,
    ) -> StorageResult<Page<Entity>> {
        use crate::entity_query::{entity_where, is_complete_id_lookup, offset, validate_paths};
        use crate::params::Params;

        let operation = if count_free {
            "query_entities_count_free"
        } else {
            "query_entities"
        };
        validate_paths(&filter, operation)?;
        let offset = offset(&page, operation)?;
        let entities = self.table("entities");
        let skip_total =
            count_free || !filter.names_ci.is_empty() || is_complete_id_lookup(&filter, &page);

        let mut count_params = Params::default();
        let count_sql = (!skip_total).then(|| {
            format!(
                "SELECT count(*) FROM {entities} e{}",
                entity_where(
                    &self.table("entities"),
                    &self.table("entity_aliases"),
                    namespace,
                    &filter,
                    &mut count_params
                )
            )
        });

        let mut params = Params::default();
        let where_sql = entity_where(
            &self.table("entities"),
            &self.table("entity_aliases"),
            namespace,
            &filter,
            &mut params,
        );
        // An exact ASCII-case-insensitive match of a name prefix leads its page, so a page
        // limit never hides the record a caller resolved by name.
        let order_by = match &filter.name_prefix {
            Some(prefix) => format!(
                "CASE WHEN lower(e.name) = {} THEN 0 ELSE 1 END, e.created_at DESC, e.id DESC",
                params.text(prefix.to_ascii_lowercase())
            ),
            None => "e.created_at DESC, e.id DESC".to_owned(),
        };
        let limit = params.int(i64::from(page.limit));
        let offset = params.int(offset);
        let columns = entity_columns(self);
        let page_sql = if filter.names_ci.is_empty() {
            format!(
                "SELECT {columns} FROM {entities} e{where_sql} \
                 ORDER BY {order_by} LIMIT {limit} OFFSET {offset}"
            )
        } else {
            // One entity per folded name, the newest, before the page is cut.
            format!(
                "SELECT {columns} FROM {entities} e JOIN (\
                 SELECT DISTINCT ON (lower(e.name)) e.id FROM {entities} e{where_sql} \
                 ORDER BY lower(e.name), e.created_at DESC, e.id DESC) picked \
                 ON picked.id = e.id ORDER BY {order_by} LIMIT {limit} OFFSET {offset}"
            )
        };

        let mut statements = Vec::with_capacity(2);
        if let Some(count_sql) = &count_sql {
            statements.push((count_sql.as_str(), &count_params));
        }
        statements.push((page_sql.as_str(), &params));
        let mut results = self
            .read_statements(CAPABILITY, operation, &statements)
            .await?;
        let rows = results.pop().unwrap_or_default();
        let total = match results.pop() {
            Some(count) => Some(read_count(&count, operation)?),
            None => None,
        };
        let items = rows
            .iter()
            .map(|row| read_entity(row, operation))
            .collect::<StorageResult<Vec<_>>>()?;
        Ok(Page { items, total })
    }
}

/// The single count a `SELECT count(*)` returns.
fn read_count(rows: &[Row], operation: &'static str) -> StorageResult<u64> {
    let count: i64 = match rows.first() {
        Some(row) => row.try_get(0).map_err(failed(operation))?,
        None => 0,
    };
    u64::try_from(count).map_err(|error| undecodable(operation, "count", error))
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
        namespace: &str,
        filter: EntityFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Entity>> {
        self.entity_page(namespace, filter, page, false).await
    }

    async fn query_entities_count_free(
        &self,
        namespace: &str,
        filter: EntityFilter,
        page: PageRequest,
    ) -> StorageResult<Page<Entity>> {
        self.entity_page(namespace, filter, page, true).await
    }

    async fn count_entities(&self, namespace: &str, filter: EntityFilter) -> StorageResult<u64> {
        use crate::entity_query::{entity_where, validate_paths};
        use crate::params::Params;

        const OPERATION: &str = "count_entities";
        validate_paths(&filter, OPERATION)?;
        let mut params = Params::default();
        let sql = format!(
            "SELECT count(*) FROM {} e{}",
            self.table("entities"),
            entity_where(
                &self.table("entities"),
                &self.table("entity_aliases"),
                namespace,
                &filter,
                &mut params
            )
        );
        let results = self
            .read_statements(CAPABILITY, OPERATION, &[(sql.as_str(), &params)])
            .await?;
        read_count(results.first().map_or(&[][..], Vec::as_slice), OPERATION)
    }

    async fn query_entities_after(
        &self,
        namespace: &str,
        filter: EntityFilter,
        after: Option<khive_storage::SeekCursor>,
        limit: u32,
    ) -> StorageResult<khive_storage::SeekPage<Entity>> {
        use crate::entity_query::{entity_where, invalid, validate_paths};
        use crate::params::Params;

        const OPERATION: &str = "query_entities_after";
        validate_paths(&filter, OPERATION)?;
        if limit == 0 {
            return Ok(khive_storage::SeekPage::default());
        }
        if !filter.names_ci.is_empty() {
            return Err(invalid(
                OPERATION,
                "names_ci candidate folding is not compatible with seek pagination".into(),
            ));
        }
        let mut params = Params::default();
        let mut where_sql = entity_where(
            &self.table("entities"),
            &self.table("entity_aliases"),
            namespace,
            &filter,
            &mut params,
        );
        if let Some(cursor) = after {
            where_sql.push_str(&format!(" AND s.seq > {}", params.int(cursor.sequence)));
        }
        let probe = params.int(i64::from(limit) + 1);
        let sql = format!(
            "SELECT {}, s.seq FROM {} s JOIN {} e ON e.id = s.entity_id{where_sql} \
             ORDER BY s.seq ASC LIMIT {probe}",
            entity_columns(self),
            self.table("entities_seq"),
            self.table("entities"),
        );
        let results = self
            .read_statements(CAPABILITY, OPERATION, &[(sql.as_str(), &params)])
            .await?;
        let mut entries = results
            .first()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|row| {
                let sequence: i64 = row.try_get(16).map_err(failed(OPERATION))?;
                Ok((read_entity(row, OPERATION)?, sequence))
            })
            .collect::<StorageResult<Vec<_>>>()?;
        let limit = limit as usize;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_after = if has_more {
            entries
                .last()
                .map(|(entity, sequence)| khive_storage::SeekCursor {
                    sequence: *sequence,
                    id: entity.id,
                })
        } else {
            None
        };
        Ok(khive_storage::SeekPage {
            items: entries.into_iter().map(|(entity, _)| entity).collect(),
            next_after,
        })
    }

    async fn entity_sequence(&self, id: Uuid) -> StorageResult<Option<i64>> {
        use crate::params::Params;

        const OPERATION: &str = "entity_sequence";
        let mut params = Params::default();
        let sql = format!(
            "SELECT seq FROM {} WHERE entity_id = {}",
            self.table("entities_seq"),
            params.text(id.to_string())
        );
        let results = self
            .read_statements(CAPABILITY, OPERATION, &[(sql.as_str(), &params)])
            .await?;
        results
            .first()
            .and_then(|rows| rows.first())
            .map(|row| row.try_get(0).map_err(failed(OPERATION)))
            .transpose()
    }

    async fn count_entities_by_type(
        &self,
        namespaces: &[String],
    ) -> StorageResult<Option<khive_storage::entity::EntityTypeCounts>> {
        use crate::params::Params;

        const OPERATION: &str = "count_entities_by_type";
        let mut params = Params::default();
        let sql = format!(
            "SELECT entity_type, count(*) FROM {} \
             WHERE deleted_at IS NULL AND namespace = ANY({}) GROUP BY entity_type",
            self.table("entities"),
            params.texts(namespaces.to_vec())
        );
        let results = self
            .read_statements(CAPABILITY, OPERATION, &[(sql.as_str(), &params)])
            .await?;
        results
            .first()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|row| {
                let entity_type: Option<String> = row.try_get(0).map_err(failed(OPERATION))?;
                let count: i64 = row.try_get(1).map_err(failed(OPERATION))?;
                let count =
                    u64::try_from(count).map_err(|error| undecodable(OPERATION, "count", error))?;
                Ok((entity_type, count))
            })
            .collect::<StorageResult<Vec<_>>>()
            .map(Some)
    }

    async fn get_entity_by_key(
        &self,
        namespace: &str,
        kind: &str,
        key: &str,
    ) -> StorageResult<Option<Entity>> {
        use crate::params::Params;

        const OPERATION: &str = "get_entity_by_key";
        let mut params = Params::default();
        let sql = format!(
            "SELECT {} FROM {} k JOIN {} e ON e.id = k.entity_id \
             WHERE k.namespace = {} AND k.kind = {} AND k.key = {} \
             AND k.released_at IS NULL AND e.deleted_at IS NULL",
            entity_columns(self),
            self.table("entity_keys"),
            self.table("entities"),
            params.text(namespace),
            params.text(kind),
            params.text(key),
        );
        let results = self
            .read_statements(CAPABILITY, OPERATION, &[(sql.as_str(), &params)])
            .await?;
        results
            .first()
            .and_then(|rows| rows.first())
            .map(|row| read_entity(row, OPERATION))
            .transpose()
    }

    async fn taken_entity_keys(
        &self,
        id: Uuid,
    ) -> StorageResult<Vec<khive_storage::EntityKeyHolder>> {
        use crate::params::Params;

        const OPERATION: &str = "taken_entity_keys";
        let mut params = Params::default();
        let keys = self.table("entity_keys");
        let sql = format!(
            "SELECT mine.kind, mine.key, held.entity_id FROM {keys} mine \
             JOIN {keys} held ON held.namespace = mine.namespace AND held.kind = mine.kind \
             AND held.key = mine.key AND held.released_at IS NULL \
             AND held.entity_id <> mine.entity_id \
             WHERE mine.entity_id = {} AND mine.released_at IS NOT NULL \
             ORDER BY mine.kind, mine.key",
            params.text(id.to_string())
        );
        let results = self
            .read_statements(CAPABILITY, OPERATION, &[(sql.as_str(), &params)])
            .await?;
        results
            .first()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|row| {
                let holder: String = row.try_get(2).map_err(failed(OPERATION))?;
                Ok(khive_storage::EntityKeyHolder {
                    kind: row.try_get(0).map_err(failed(OPERATION))?,
                    key: row.try_get(1).map_err(failed(OPERATION))?,
                    holder_id: parse_uuid(OPERATION, "entity_id", &holder)?,
                })
            })
            .collect()
    }

    async fn get_entity_including_deleted(&self, id: Uuid) -> StorageResult<Option<Entity>> {
        self.entity_by_id("get_entity_including_deleted", id, false)
            .await
    }
}
