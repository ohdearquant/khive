//! Memory-owned durable corpus epoch and debounced invalidation.

use khive_runtime::{KhiveRuntime, RuntimeError};
use khive_storage::types::SqlValue;
use khive_storage::SqlAccess;

use crate::queries::{self, Query};

use super::{bump_generation, AnnKey, SharedAnn};

/// Debounce interval for the cross-process durable-epoch query.
#[cfg(not(test))]
const DURABLE_EPOCH_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(test)]
const DURABLE_EPOCH_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(0);

/// Mark a cached graph stale when its debounced durable epoch has advanced.
///
/// See `crates/khive-pack-memory/docs/api/ann-lifecycle.md`.
pub(crate) async fn maybe_check_durable_epoch(rt: &KhiveRuntime, ann: &SharedAnn, key: &AnnKey) {
    {
        let mut last = ann
            .last_epoch_check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        let due = last
            .get(key)
            .is_none_or(|t| now.duration_since(*t) >= DURABLE_EPOCH_CHECK_INTERVAL);
        if !due {
            return;
        }
        last.insert(key.clone(), now);
    }

    let installed_baseline = ann.indexes.read().await.get(key).map(|b| b.epoch_baseline);
    let Some(baseline) = installed_baseline else {
        // Nothing installed yet — a genuine cache miss already routes through
        // the normal build path, which reads the durable epoch itself.
        return;
    };
    let durable = durable_epoch(rt).await;
    if durable > baseline {
        tracing::debug!(
            target: "khive_pack_memory::ann",
            model = %key.model,
            baseline,
            durable,
            "memory ANN durable epoch advanced; marking cached entry stale"
        );
        bump_generation(ann, key).await;
    }
}

/// Pack-owned DDL for the durable ANN corpus epoch table.
pub(crate) const MEMORY_SCHEMA_PLAN_STMTS: [&str; 1] =
    [::khive_runtime::sql!("memory_ann_epoch_create")];

/// Pack-owned Postgres migrations for the durable ANN corpus epoch table.
pub(crate) const MEMORY_POSTGRES_MIGRATIONS: [khive_types::PackPostgresMigration; 1] =
    [khive_types::PackPostgresMigration {
        version: 1,
        name: "memory_ann_epoch",
        text: include_str!("../../sql/postgres/001-memory-ann-epoch.pgsql"),
    }];

/// Idempotently create the durable epoch table; never called from the hot read path.
pub(crate) async fn ensure_epoch_schema(rt: &KhiveRuntime) -> Result<(), RuntimeError> {
    let sql = rt.sql();
    ensure_epoch_schema_on(sql.as_ref()).await
}

/// Idempotently create the durable epoch table directly on `sql`.
pub(crate) async fn ensure_epoch_schema_on(sql: &dyn SqlAccess) -> Result<(), RuntimeError> {
    let dialect = sql.dialect();
    let mut w = sql.writer().await?;
    w.execute_script(queries::select(Query::MemoryAnnEpochCreate, dialect).into_owned())
        .await?;
    Ok(())
}

/// Read the durable corpus epoch, returning zero when unavailable or absent.
pub(crate) async fn durable_epoch(rt: &KhiveRuntime) -> u64 {
    let sql = rt.sql();
    durable_epoch_on(sql.as_ref()).await
}

/// Read the durable corpus epoch directly on `sql`, returning zero when unavailable or absent.
pub(crate) async fn durable_epoch_on(sql: &dyn SqlAccess) -> u64 {
    let dialect = sql.dialect();
    let Ok(mut reader) = sql.reader().await else {
        return 0;
    };
    let Ok(rows) = reader
        .query_all(
            queries::statement(Query::MemoryAnnEpochSelect, dialect, vec![])
                .labelled("memory_ann_durable_epoch_read"),
        )
        .await
    else {
        return 0;
    };
    match rows.first().and_then(|r| r.get("epoch")) {
        Some(SqlValue::Integer(n)) if *n >= 0 => *n as u64,
        _ => 0,
    }
}

/// Increment and return the durable epoch after persisted snapshot invalidation.
pub(crate) async fn bump_durable_epoch(rt: &KhiveRuntime) -> Result<u64, RuntimeError> {
    let sql = rt.sql();
    bump_durable_epoch_on(sql.as_ref()).await
}

/// Increment and return the durable epoch directly on `sql`.
pub(crate) async fn bump_durable_epoch_on(sql: &dyn SqlAccess) -> Result<u64, RuntimeError> {
    let dialect = sql.dialect();
    let mut w = sql.writer().await?;
    w.execute(
        queries::statement(Query::MemoryAnnEpochIncrement, dialect, vec![])
            .labelled("memory_ann_durable_epoch_bump"),
    )
    .await?;
    drop(w);
    Ok(durable_epoch_on(sql).await)
}
