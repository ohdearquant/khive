//! Short guarded metadata transactions. No embedding or authority call in a writer.

use std::any::Any;

use khive_db::pending_index::{
    self, PendingEntityIndex, PendingIndexLive, PendingIndexRefresh, PendingIndexTargetKind,
};
use khive_storage::{AtomicUnitOp, StorageError};
use uuid::Uuid;

use super::super::entity_pending_index::PendingIndexMutation;
use super::EntityIndexRecoveryLimits;
use crate::{KhiveRuntime, RuntimeError, RuntimeResult};

fn outcome<T: Send + 'static>(value: Box<dyn Any + Send>) -> RuntimeResult<T> {
    value
        .downcast::<T>()
        .map(|value| *value)
        .map_err(|_| RuntimeError::Internal("invalid entity index recovery outcome".into()))
}

pub(super) async fn refresh(
    runtime: &KhiveRuntime,
    observed: PendingEntityIndex,
    live: PendingIndexLive,
    max_bytes: usize,
) -> RuntimeResult<PendingIndexRefresh> {
    let op: AtomicUnitOp = Box::new(move |writer| {
        Box::pin(async move {
            let result =
                pending_index::refresh(writer, &observed, &live, Uuid::new_v4(), max_bytes).await?;
            Ok(Box::new(result) as Box<dyn Any + Send>)
        })
    });
    outcome(runtime.sql().atomic_unit(op).await?)
}

pub(super) async fn retire(
    runtime: &KhiveRuntime,
    observed: PendingEntityIndex,
    live: Option<PendingIndexLive>,
) -> RuntimeResult<bool> {
    let op: AtomicUnitOp = Box::new(move |writer| {
        Box::pin(async move {
            let retired = pending_index::retire_inactive(writer, &observed, live.as_ref()).await?;
            Ok(Box::new(retired) as Box<dyn Any + Send>)
        })
    });
    outcome(runtime.sql().atomic_unit(op).await?)
}

pub(super) async fn still_due(
    runtime: &KhiveRuntime,
    observed: &PendingEntityIndex,
    target: &PendingIndexTargetKind,
    now: i64,
    max_bytes: usize,
) -> RuntimeResult<PendingIndexMutation> {
    match pending_index::read_observed(runtime.sql().reader().await?.as_mut(), observed, max_bytes)
        .await?
    {
        pending_index::PendingIndexRead::Current(current)
            if current.namespace == observed.namespace
                && current.source_version == observed.source_version
                && current.targets.iter().any(|entry| {
                    entry.kind == *target && !entry.done && entry.next_eligible_at <= now
                }) =>
        {
            Ok(PendingIndexMutation::Applied)
        }
        pending_index::PendingIndexRead::Current(_)
        | pending_index::PendingIndexRead::Superseded => Ok(PendingIndexMutation::Superseded),
        pending_index::PendingIndexRead::Oversized { .. } => Ok(PendingIndexMutation::Oversized),
    }
}

pub(super) async fn failure(
    runtime: &KhiveRuntime,
    observed: &PendingEntityIndex,
    target: &PendingIndexTargetKind,
    category: &'static str,
    now: i64,
    limits: EntityIndexRecoveryLimits,
    authorized_namespace: khive_types::Namespace,
) -> RuntimeResult<PendingIndexMutation> {
    let observed = observed.clone();
    let target = target.clone();
    let op: AtomicUnitOp = Box::new(move |writer| {
        Box::pin(async move {
            let Some(live) = pending_index::read_live(writer, observed.entity_id).await? else {
                return Ok(Box::new(PendingIndexMutation::Superseded) as Box<dyn Any + Send>);
            };
            if live.inactive
                || live.namespace != authorized_namespace.as_str()
                || live.namespace != observed.namespace
                || live.source_version != observed.source_version
            {
                return Ok(Box::new(PendingIndexMutation::Superseded) as Box<dyn Any + Send>);
            }

            let current = match pending_index::read_observed(
                writer,
                &observed,
                limits.max_prepared_bytes / 4,
            )
            .await?
            {
                pending_index::PendingIndexRead::Current(current) => current,
                pending_index::PendingIndexRead::Superseded => {
                    return Ok(Box::new(PendingIndexMutation::Superseded) as Box<dyn Any + Send>)
                }
                pending_index::PendingIndexRead::Oversized { .. } => {
                    return Ok(Box::new(PendingIndexMutation::Oversized) as Box<dyn Any + Send>)
                }
            };
            if current.generation != observed.generation
                || current.namespace != observed.namespace
                || current.source_version != observed.source_version
                || !pending_index::live_matches(writer, &current).await?
            {
                return Ok(Box::new(PendingIndexMutation::Superseded) as Box<dyn Any + Send>);
            }
            let Some(entry) = current
                .targets
                .iter()
                .find(|entry| entry.kind == target && !entry.done)
            else {
                return Ok(Box::new(PendingIndexMutation::Superseded) as Box<dyn Any + Send>);
            };
            let initial = i64::try_from(limits.retry_initial.as_micros())
                .map_err(|_| StorageError::Internal("invalid retry interval".into()))?;
            let cap = i64::try_from(limits.retry_max.as_micros())
                .map_err(|_| StorageError::Internal("invalid retry interval".into()))?;
            let multiplier = if entry.attempts >= 63 {
                i64::MAX
            } else {
                1_i64 << entry.attempts
            };
            let delay = initial.saturating_mul(multiplier).min(cap);
            let next = now.checked_add(delay).ok_or_else(|| {
                StorageError::Internal("entity index retry timestamp overflow".into())
            })?;
            let recorded = pending_index::record_failure(
                writer,
                current.entity_id,
                current.generation,
                &target,
                category,
                next,
            )
            .await?;
            Ok(Box::new(if recorded {
                PendingIndexMutation::Applied
            } else {
                PendingIndexMutation::Superseded
            }) as Box<dyn Any + Send>)
        })
    });
    outcome(runtime.sql().atomic_unit(op).await?)
}
