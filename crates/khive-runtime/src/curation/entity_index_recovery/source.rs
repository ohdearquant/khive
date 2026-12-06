//! Narrow source projection: no redirect, attachment read or unbounded hydration.

use khive_db::pending_index::{PendingEntityIndex, PendingIndexTargetKind};
use khive_storage::{Entity, SqlRow, SqlStatement, SqlValue};

use super::Pass;
use crate::{RuntimeError, RuntimeResult};

fn invalid() -> RuntimeError {
    // Do not expose stored content, aliases, properties or parser error text.
    RuntimeError::InvalidInput("invalid entity index recovery source".into())
}

enum Source {
    Current(Box<Entity>),
    Changed,
    Oversized,
}

impl Pass<'_> {
    pub(super) async fn prepare(
        &mut self,
        record: &PendingEntityIndex,
        target: &PendingIndexTargetKind,
    ) -> Result<Option<Vec<SqlStatement>>, (&'static str, RuntimeError)> {
        // A quarter remains reserved for the pending page. Allowance per source
        // byte accounts for JSON nodes, aliases, document copies and SQL values;
        // dimension admission happens before calling a provider. These bounds do
        // not constrain memory inside an externally supplied embedding provider.
        let vector_allowance = match target {
            PendingIndexTargetKind::Fts => 0,
            PendingIndexTargetKind::Vector { dimensions, .. } if dimensions.len() == 1 => {
                dimensions[0]
                    .checked_mul(64)
                    .ok_or(("prepared_bytes", invalid()))?
            }
            PendingIndexTargetKind::Vector { .. } => return Err(("blocked_dimensions", invalid())),
        };
        let available = (self.limits.max_prepared_bytes / 2)
            .checked_sub(vector_allowance)
            .and_then(|value| value.checked_sub(2048))
            .filter(|value| *value > 0)
            .ok_or(("prepared_bytes", invalid()))?;
        let source_limit = available / 64;
        let entity = match self
            .read_source(record, source_limit)
            .await
            .map_err(|error| {
                let category = if matches!(error.refusal_source(), RuntimeError::InvalidInput(_)) {
                    "invalid_source"
                } else {
                    "source_read"
                };
                (category, error)
            })? {
            Source::Current(entity) => entity,
            Source::Changed => return Ok(None),
            Source::Oversized => return Err(("prepared_bytes", invalid())),
        };
        if self.stopped() {
            return Err(("stopped", invalid()));
        }
        // FTS does not depend on any model registry. A broken model must not
        // prevent a healthy text target from completing.
        let snapshot = match target {
            PendingIndexTargetKind::Fts => Vec::new(),
            PendingIndexTargetKind::Vector { .. } => self
                .runtime
                .entity_index_model_snapshot()
                .map_err(|error| ("model_snapshot", error))?,
        };
        let statements = self
            .runtime
            .prepare_recovery_entity_target(
                &entity,
                target,
                &snapshot,
                &mut crate::retrieval::EmbeddingTruncationReport::default(),
            )
            .await?;
        let mut counter = LimitedBytes {
            count: 0,
            limit: self.limits.max_prepared_bytes / 2,
        };
        serde_json::to_writer(&mut counter, &statements)
            .map_err(|_| ("prepared_bytes", invalid()))?;
        Ok(Some(statements))
    }

    async fn read_source(
        &self,
        record: &PendingEntityIndex,
        max_bytes: usize,
    ) -> RuntimeResult<Source> {
        let fields = ["kind", "name", "description", "properties", "tags"];
        let size = fields
            .iter()
            .map(|field| format!("coalesce(octet_length(entities.{field}),0)"))
            .collect::<Vec<_>>()
            .join("+");
        // JSON escaping is at most six bytes per alias byte. Count each alias's
        // fixed row/JSON overhead before constructing its JSON aggregation.
        let size = format!("{size} + coalesce((SELECT sum(6 * (octet_length(a.alias) + octet_length(a.origin)) + 128) FROM entity_aliases a WHERE a.entity_id=entities.id AND a.namespace=entities.namespace),0)");
        let projection = fields
            .iter()
            .map(|field| {
                format!("CASE WHEN admitted.bytes<=?4 THEN entities.{field} END AS {field}")
            })
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "WITH admitted AS MATERIALIZED (SELECT id, ({size}) AS bytes FROM entities WHERE id=?1 AND namespace=?2 AND version=?3 AND deleted_at IS NULL AND merged_into IS NULL) \
             SELECT admitted.bytes, {projection}, entities.created_at, entities.updated_at, \
             CASE WHEN admitted.bytes<=?4 THEN {} END AS aliases \
             FROM admitted JOIN entities ON entities.id=admitted.id",
            khive_db::stores::entity::ENTITY_ALIASES_COLUMN,
        );
        let row = self
            .runtime
            .sql()
            .reader()
            .await?
            .query_row(
                SqlStatement::new(
                    sql,
                    vec![
                        SqlValue::Text(record.entity_id.to_string()),
                        SqlValue::Text(record.namespace.clone()),
                        SqlValue::Integer(record.source_version),
                        SqlValue::Integer(i64::try_from(max_bytes).map_err(|_| invalid())?),
                    ],
                )
                .labelled("entity-index-recovery-source"),
            )
            .await?;
        let Some(row) = row else {
            return Ok(Source::Changed);
        };
        let bytes =
            usize::try_from(row.i64("bytes").map_err(|_| invalid())?).map_err(|_| invalid())?;
        if bytes > max_bytes {
            return Ok(Source::Oversized);
        }
        decode(record, row).map(|entity| Source::Current(Box::new(entity)))
    }
}

fn decode(record: &PendingEntityIndex, row: SqlRow) -> RuntimeResult<Entity> {
    let mut entity = Entity::minimal(
        record.entity_id,
        &record.namespace,
        row.text("kind").map_err(|_| invalid())?,
        row.text("name").map_err(|_| invalid())?,
        row.i64("created_at").map_err(|_| invalid())?,
        row.i64("updated_at").map_err(|_| invalid())?,
    );
    entity.version = record.source_version;
    entity.description = row
        .opt_text("description")
        .map_err(|_| invalid())?
        .map(str::to_owned);
    entity.properties = row
        .opt_text("properties")
        .map_err(|_| invalid())?
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| invalid())?;
    entity.tags =
        serde_json::from_str(row.text("tags").map_err(|_| invalid())?).map_err(|_| invalid())?;
    entity.aliases =
        khive_db::stores::entity::parse_entity_aliases(row.text("aliases").map_err(|_| invalid())?)
            .map_err(|_| invalid())?;
    Ok(entity)
}

struct LimitedBytes {
    count: usize,
    limit: usize,
}

impl std::io::Write for LimitedBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.count) {
            return Err(std::io::Error::other("prepared entity index byte budget"));
        }
        self.count += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
