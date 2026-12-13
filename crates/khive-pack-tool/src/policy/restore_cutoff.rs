use khive_runtime::{KhiveRuntime, RuntimeError, UnitCheck, UnitCheckDecision};
use khive_storage::{Entity, SqlRow, SqlStatement, SqlValue};
use uuid::Uuid;

fn statement(id: Uuid) -> SqlStatement {
    SqlStatement::new(
        khive_runtime::sql!("restore-grant-cutoff"),
        vec![SqlValue::Text(id.to_string())],
    )
    .labelled("tool-restore-grant-cutoff")
}

fn conflict() -> RuntimeError {
    RuntimeError::Khive(khive_types::KhiveError::conflict(
        "registry restore grant cutoff changed; retry with fresh state",
    ))
}

fn latest(row: Option<&SqlRow>, id: Uuid) -> Result<Option<i64>, RuntimeError> {
    let row = row.ok_or_else(conflict)?;
    super::timestamp(row, "registry cutoff", &id.to_string(), "latest_decided_at")
}

pub(crate) async fn timestamp(
    rt: &KhiveRuntime,
    entity: &Entity,
    now: i64,
) -> Result<i64, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    let row = reader.query_row(statement(entity.id)).await?;
    let next_revision = entity.updated_at.checked_add(1).ok_or_else(|| {
        RuntimeError::InvalidInput("registry restore timestamp is exhausted".into())
    })?;
    let mut restored_at = now.max(next_revision);
    if let Some(decided_at) = latest(row.as_ref(), entity.id)? {
        restored_at = restored_at.max(decided_at.checked_add(1).ok_or_else(|| {
            RuntimeError::InvalidInput("registry grant decision timestamp is exhausted".into())
        })?);
    }
    Ok(restored_at)
}

pub(crate) fn check(id: Uuid, restored_at: i64) -> UnitCheck<()> {
    UnitCheck {
        label: "tool-restore-grant-cutoff",
        read: Box::new(move |_| statement(id)),
        decide: Box::new(move |row| {
            if latest(row.as_ref(), id)?.is_some_and(|decided_at| decided_at >= restored_at) {
                return Err(conflict());
            }
            Ok(UnitCheckDecision {
                update: None,
                value: (),
            })
        }),
    }
}
