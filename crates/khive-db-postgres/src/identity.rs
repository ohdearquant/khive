//! Reads of records named only by their id: which entity or note rows a set of ids names, and
//! which ids a text range holds. A runtime with no SQL over these stores screens neighbor ids
//! and resolves short id prefixes through them. Neither read applies the handle's namespace
//! scope unless asked: a record's id names it in every namespace.

use khive_storage::{StorageCapability, StorageError, StorageResult};
use uuid::Uuid;

use crate::params::Params;
use crate::stores::PostgresStores;

/// One entity or note row read by its id alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdRecord {
    pub id: Uuid,
    /// The entity's kind; `None` for a note.
    pub entity_kind: Option<String>,
    pub namespace: String,
    pub deleted: bool,
}

fn undecodable(
    operation: &'static str,
    column: &str,
    error: impl std::fmt::Display,
) -> StorageError {
    StorageError::driver(
        StorageCapability::Entities,
        operation,
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{column}: {error}"),
        ),
    )
}

impl PostgresStores {
    /// The entity and note rows `ids` names, live or deleted, in any namespace. An id with no
    /// row is left out; the order is unspecified.
    pub async fn records_by_id(&self, ids: &[Uuid]) -> StorageResult<Vec<IdRecord>> {
        const OPERATION: &str = "records_by_id";
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = Params::default();
        let id_list = params.texts(ids.iter().map(Uuid::to_string).collect());
        let sql = format!(
            "SELECT e.id, e.kind, e.namespace, e.deleted_at IS NOT NULL \
             FROM {entities} e WHERE e.id = ANY({id_list}) \
             UNION ALL \
             SELECT n.id, NULL::text, n.namespace, n.deleted_at IS NOT NULL \
             FROM {notes} n WHERE n.id = ANY({id_list})",
            entities = self.table("entities"),
            notes = self.table("notes"),
        );
        let results = self
            .read_statements(StorageCapability::Entities, OPERATION, &[(&sql, &params)])
            .await?;
        let failed = |error| StorageError::driver(StorageCapability::Entities, OPERATION, error);
        let mut records = Vec::new();
        for row in results.iter().flatten() {
            let id: String = row.try_get(0).map_err(failed)?;
            records.push(IdRecord {
                id: Uuid::parse_str(&id).map_err(|error| undecodable(OPERATION, "id", error))?,
                entity_kind: row.try_get(1).map_err(failed)?,
                namespace: row.try_get(2).map_err(failed)?,
                deleted: row.try_get(3).map_err(failed)?,
            });
        }
        Ok(records)
    }

    /// Ids of entities, notes, events and edges in the text range `[lower, upper)`, without
    /// repeats, at most two from each table, read in one snapshot. `namespaces` limits the read
    /// when given; deleted entities and notes count only with `include_deleted`. Two or more ids
    /// mean the range is ambiguous.
    pub async fn ids_in_range(
        &self,
        namespaces: Option<&[String]>,
        lower: &str,
        upper: &str,
        include_deleted: bool,
    ) -> StorageResult<Vec<String>> {
        const OPERATION: &str = "ids_in_range";
        let mut params = Params::default();
        let lower = params.text(lower);
        let upper = params.text(upper);
        let namespace_clause = namespaces
            .map(|namespaces| {
                format!(
                    " AND namespace = ANY({})",
                    params.texts(namespaces.to_vec())
                )
            })
            .unwrap_or_default();
        let arms: Vec<String> = [
            ("entities", true),
            ("notes", true),
            ("events", false),
            ("graph_edges", false),
        ]
        .iter()
        .map(|(table, has_deleted_at)| {
            let deleted_clause = if *has_deleted_at && !include_deleted {
                " AND deleted_at IS NULL"
            } else {
                ""
            };
            format!(
                "(SELECT id FROM {} \
                 WHERE id COLLATE \"C\" >= {lower} AND id COLLATE \"C\" < {upper}\
                 {namespace_clause}{deleted_clause} \
                 ORDER BY id COLLATE \"C\" LIMIT 2)",
                self.table(table)
            )
        })
        .collect();
        let sql = arms.join(" UNION ");
        let results = self
            .read_statements(StorageCapability::Entities, OPERATION, &[(&sql, &params)])
            .await?;
        let failed = |error| StorageError::driver(StorageCapability::Entities, OPERATION, error);
        let mut ids: Vec<String> = Vec::new();
        for row in results.iter().flatten() {
            ids.push(row.try_get(0).map_err(failed)?);
        }
        ids.sort();
        ids.dedup();
        Ok(ids)
    }
}
