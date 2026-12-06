//! Bounded, domain-store recovery reads and caller-owned transaction guards.
use super::{decode, invalid, refresh_for_live_revision, remove, replace, PendingEntityIndex};
use khive_storage::{SqlReader, SqlStatement, SqlValue, SqlWriter, StorageResult};
use uuid::Uuid;

const FIRST: &str = include_str!("../../sql/pending-entity-index-page-first.sql");
const AFTER: &str = include_str!("../../sql/pending-entity-index-page-after.sql");
const DUE: &str = include_str!("../../sql/pending-entity-index-read-due.sql");
const LIVE: &str = include_str!("../../sql/pending-entity-index-read-live.sql");
const OBSERVED_SIZE: &str = include_str!("../../sql/pending-entity-index-observed-size.sql");
const OBSERVED: &str = include_str!("../../sql/pending-entity-index-read-observed.sql");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingIndexCursor {
    pub first_pending_at: i64,
    pub entity_id: Uuid,
}

#[derive(Clone, Copy, Debug)]
pub struct PendingIndexPageLimits {
    pub max_examined: usize,
    /// Maximum stored text bytes plus two eight-byte integer fields inspected
    /// by due predicates in this page. Oversized bodies are never decoded.
    pub max_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingIndexOversized {
    pub cursor: PendingIndexCursor,
    pub generation: Uuid,
    pub bytes: usize,
}

#[derive(Clone, Debug)]
pub struct PendingIndexPage {
    pub records: Vec<PendingEntityIndex>,
    /// Continue even after an empty page. None ends this sweep, not the backlog.
    pub next: Option<PendingIndexCursor>,
    /// Metadata candidates examined, including deferred and oversized rows.
    pub examined: usize,
    /// Bytes admitted to due-predicate evaluation, including ineligible rows.
    pub bytes: usize,
    /// Durable work left intact; report as blocked and continue past it.
    pub oversized: Vec<PendingIndexOversized>,
}

/// Read one bounded keyset page from the already authorized domain store.
/// Recorded namespaces are evidence only; authorize the live namespace later.
/// A page is not a snapshot across calls. Generation/size changes defer a row to
/// the next sweep. Carry continuation across bounded passes to prevent starvation.
/// The caller supplies the read deadline through the existing SQL request scope.
/// At most one metadata query plus max_examined indexed point reads are issued.
pub async fn due_page<R: SqlReader + ?Sized>(
    reader: &mut R,
    due_at: i64,
    after: Option<&PendingIndexCursor>,
    limits: PendingIndexPageLimits,
) -> StorageResult<PendingIndexPage> {
    if limits.max_examined == 0 || limits.max_bytes == 0 {
        return Err(invalid("page limits must be positive"));
    }
    let count = i64::try_from(limits.max_examined).map_err(invalid)?;
    i64::try_from(limits.max_bytes).map_err(invalid)?;
    let statement = match after {
        None => SqlStatement::new(FIRST, vec![SqlValue::Integer(count)]),
        Some(cursor) => SqlStatement::new(
            AFTER,
            vec![
                SqlValue::Integer(cursor.first_pending_at),
                SqlValue::Text(cursor.entity_id.to_string()),
                SqlValue::Integer(count),
            ],
        ),
    };
    let rows = reader
        .query_all(statement.labelled("pending-entity-index-page"))
        .await?;
    let mut page = PendingIndexPage {
        records: Vec::new(),
        next: None,
        examined: rows.len(),
        bytes: 0,
        oversized: Vec::new(),
    };
    let full = rows.len() == limits.max_examined;
    let mut last = after.copied();
    for row in rows {
        let cursor = PendingIndexCursor {
            first_pending_at: row.i64("first_pending_at").map_err(invalid)?,
            entity_id: Uuid::parse_str(row.text("entity_id").map_err(invalid)?).map_err(invalid)?,
        };
        let generation =
            Uuid::parse_str(row.text("generation").map_err(invalid)?).map_err(invalid)?;
        let bytes = usize::try_from(row.i64("record_bytes").map_err(invalid)?).map_err(invalid)?;
        if bytes > limits.max_bytes {
            page.oversized.push(PendingIndexOversized {
                cursor,
                generation,
                bytes,
            });
            last = Some(cursor);
            continue;
        }
        if bytes > limits.max_bytes - page.bytes {
            page.next = last;
            return Ok(page);
        }
        page.bytes += bytes;
        if let Some(row) = reader
            .query_row(
                SqlStatement::new(
                    DUE,
                    vec![
                        SqlValue::Text(cursor.entity_id.to_string()),
                        SqlValue::Text(generation.to_string()),
                        SqlValue::Integer(i64::try_from(bytes).map_err(invalid)?),
                        SqlValue::Integer(due_at),
                    ],
                )
                .labelled("pending-entity-index-read-due"),
            )
            .await?
        {
            let record = decode(row)?;
            if record
                .targets
                .iter()
                .any(|target| !target.done && target.next_eligible_at <= due_at)
            {
                page.records.push(record);
            }
        }
        last = Some(cursor);
    }
    if full {
        page.next = last;
    }
    Ok(page)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingIndexLive {
    pub namespace: String,
    pub source_version: i64,
    pub inactive: bool,
}

/// Resolve the real row by global id in this domain store, including inactive rows.
/// An error is never translated into absence or authority to retire work.
pub async fn read_live<R: SqlReader + ?Sized>(
    reader: &mut R,
    entity_id: Uuid,
) -> StorageResult<Option<PendingIndexLive>> {
    reader
        .query_row(
            SqlStatement::new(LIVE, vec![SqlValue::Text(entity_id.to_string())])
                .labelled("pending-entity-index-read-live"),
        )
        .await?
        .map(|row| {
            Ok(PendingIndexLive {
                namespace: row.text("namespace").map_err(invalid)?.to_owned(),
                source_version: row.i64("version").map_err(invalid)?,
                inactive: row.i64("inactive").map_err(invalid)? != 0,
            })
        })
        .transpose()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingIndexRead {
    Current(PendingEntityIndex),
    Superseded,
    Oversized { bytes: usize },
}

/// Hydrate only the observed generation within the caller's body budget.
/// Retry metadata may have grown since the page was read. This exact-generation
/// metadata probe avoids loading a replacement generation before refusing it.
/// A caller using the result for writes must own the surrounding transaction.
pub async fn read_observed<R: SqlReader + ?Sized>(
    reader: &mut R,
    observed: &PendingEntityIndex,
    max_bytes: usize,
) -> StorageResult<PendingIndexRead> {
    if max_bytes == 0 {
        return Err(invalid("read budget must be positive"));
    }
    i64::try_from(max_bytes).map_err(invalid)?;
    let mut params = vec![
        SqlValue::Text(observed.entity_id.to_string()),
        SqlValue::Text(observed.generation.to_string()),
    ];
    let Some(metadata) = reader
        .query_row(
            SqlStatement::new(OBSERVED_SIZE, params.clone())
                .labelled("pending-entity-index-observed-size"),
        )
        .await?
    else {
        return Ok(PendingIndexRead::Superseded);
    };
    let bytes = usize::try_from(metadata.i64("record_bytes").map_err(invalid)?).map_err(invalid)?;
    if bytes > max_bytes {
        return Ok(PendingIndexRead::Oversized { bytes });
    }
    params.push(SqlValue::Integer(i64::try_from(bytes).map_err(invalid)?));
    match reader
        .query_row(
            SqlStatement::new(OBSERVED, params).labelled("pending-entity-index-read-observed"),
        )
        .await?
    {
        Some(row) => Ok(PendingIndexRead::Current(decode(row)?)),
        None => Ok(PendingIndexRead::Superseded),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingIndexRefresh {
    Current(PendingEntityIndex),
    Refreshed(PendingEntityIndex),
    Superseded,
    Oversized { bytes: usize },
}

/// Within the caller's atomic writer unit, recheck both the observed generation
/// and the live metadata whose namespace the caller authorized. Preserve the
/// latest retry state if another attempt updated it in the same generation.
pub async fn refresh(
    writer: &mut dyn SqlWriter,
    observed: &PendingEntityIndex,
    authorized_live: &PendingIndexLive,
    new_generation: Uuid,
    max_bytes: usize,
) -> StorageResult<PendingIndexRefresh> {
    let current = match read_observed(writer, observed, max_bytes).await? {
        PendingIndexRead::Current(record) => record,
        PendingIndexRead::Superseded => return Ok(PendingIndexRefresh::Superseded),
        PendingIndexRead::Oversized { bytes } => {
            return Ok(PendingIndexRefresh::Oversized { bytes })
        }
    };
    if authorized_live.inactive
        || read_live(writer, observed.entity_id).await?.as_ref() != Some(authorized_live)
    {
        return Ok(PendingIndexRefresh::Superseded);
    }
    if current.namespace == authorized_live.namespace
        && current.source_version == authorized_live.source_version
    {
        return Ok(PendingIndexRefresh::Current(current));
    }
    let refreshed = refresh_for_live_revision(
        &current,
        &authorized_live.namespace,
        authorized_live.source_version,
        new_generation,
    )?;
    if replace(writer, current.generation, &refreshed).await? {
        Ok(PendingIndexRefresh::Refreshed(refreshed))
    } else {
        Ok(PendingIndexRefresh::Superseded)
    }
}

/// Retire only the observed generation after rechecking missing/inactive source
/// state in this same writer transaction. A changed live namespace must first be
/// independently authorized; never follow a merge redirect.
pub async fn retire_inactive(
    writer: &mut dyn SqlWriter,
    observed: &PendingEntityIndex,
    authorized_live: Option<&PendingIndexLive>,
) -> StorageResult<bool> {
    if authorized_live.is_some_and(|live| !live.inactive)
        || read_live(writer, observed.entity_id).await?.as_ref() != authorized_live
    {
        return Ok(false);
    }
    remove(writer, observed.entity_id, observed.generation).await
}

#[cfg(test)]
mod tests;
