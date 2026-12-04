//! GTD prepare (kept in kkernel; see the parent module doc for the crate-direction
//! rationale): turns the `khive-pack-gtd` decide step into an atomic plan.

use khive_runtime::gtd_audit::{
    gtd_batch_anchor_statements, prepare_gtd_write, GtdBatchMember, GtdWrite,
};
use khive_storage::SqlStatement;

use super::*;

#[derive(Clone, Copy)]
pub(super) struct GtdBatchContext {
    pub member: GtdBatchMember,
    pub needs_anchor: bool,
}

fn lifecycle_statements(
    token: &NamespaceToken,
    note: &khive_storage::Note,
    update: SqlStatement,
    write: GtdWrite,
    batch: Option<GtdBatchContext>,
) -> anyhow::Result<Vec<PlanStatement>> {
    let mut statements = vec![PlanStatement {
        statement: update,
        guard: Some(AffectedRowGuard::exactly(1)),
    }];
    if let Some(batch) = batch {
        let anchor = if batch.needs_anchor {
            gtd_batch_anchor_statements(token, batch.member.batch_event_id)?
        } else {
            Vec::new()
        };
        let event = prepare_gtd_write(token, &note.namespace, note.id, write, Some(batch.member))?;
        statements.extend(anchor.into_iter().chain(event.statements).map(|statement| {
            PlanStatement {
                statement,
                guard: Some(AffectedRowGuard::exactly(1)),
            }
        }));
    }
    Ok(statements)
}

fn require_str<'a>(args: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    args.as_object()
        .and_then(|o| o.get(key))
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("missing required field {key:?}"))
}

/// Decide-step wiring for `gtd.transition` (ADR-099 B3 r6 second pass): both
/// this function and `khive-pack-gtd`'s `handle_transition` call
/// `khive_pack_gtd::handlers::duplicate::prepare_transition`, which wraps
/// `prepare_transition` — the ONE place the
/// normalize/validate/secret-gate/load/idempotent-check/lifecycle-guard
/// decision logic lives — and adds the optional duplicate judgment. This
/// function's only job is turning that decision
/// into an `AtomicOpPlan`: the idempotent no-op case produces a guarded
/// mutation-free assertion, and the write case turns the decided patch into a
/// `PlanStatement` via `khive_pack_gtd::handlers::duplicate::transition_statement`
/// — the same DML builder canonical's `atomic_gtd_transition` calls.
#[cfg(test)]
pub(super) async fn prepare_gtd_transition(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    args: &Value,
) -> anyhow::Result<AtomicOpPlan> {
    prepare_gtd_transition_in_batch(runtime, token, args, None).await
}

pub(super) async fn prepare_gtd_transition_in_batch(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    args: &Value,
    batch: Option<GtdBatchContext>,
) -> anyhow::Result<AtomicOpPlan> {
    let raw_id = require_str(args, "id")?;
    let raw_status = require_str(args, "status")?;
    let note_arg = args
        .as_object()
        .and_then(|o| o.get("note"))
        .and_then(|v| v.as_str());

    let ignore_dependencies = args
        .get("ignore_dependencies")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (decision, duplicate_of) = khive_pack_gtd::handlers::duplicate::prepare_transition(
        runtime,
        token,
        raw_id,
        raw_status,
        khive_pack_gtd::handlers::TransitionEdit {
            note: note_arg,
            revisit_at: args.get("revisit_at"),
        },
        khive_pack_gtd::handlers::DependencyOptions {
            ignore_dependencies,
        },
        args.get("duplicate_of").and_then(Value::as_str),
        args.get("expected_version").and_then(Value::as_i64),
    )
    .await
    .map_err(anyhow::Error::new)?;

    match decision {
        khive_pack_gtd::handlers::TransitionDecision::NoOp { note, current, .. } => {
            let statement = khive_pack_gtd::handlers::duplicate::noop_assertion_statement(
                &note,
                &current,
                duplicate_of,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;
            Ok(AtomicOpPlan::GtdTransition(GtdTransitionPlan::new(
                note.id,
                vec![PlanStatement {
                    statement,
                    guard: Some(AffectedRowGuard::exactly(1)),
                }],
                true,
                PostCommitEffect::None,
            )))
        }
        khive_pack_gtd::handlers::TransitionDecision::Write {
            note,
            current,
            target,
            props,
            updated_at,
            transition_note,
        } => {
            let statement = khive_pack_gtd::handlers::duplicate::transition_statement(
                &note,
                &current,
                &target,
                &props,
                updated_at,
                duplicate_of,
            )
            .map_err(|e| anyhow::anyhow!("{e}"))?;

            let statements = lifecycle_statements(
                token,
                &note,
                statement,
                GtdWrite::Transition {
                    from_status: current.clone(),
                    to_status: target.clone(),
                },
                batch,
            )?;
            Ok(AtomicOpPlan::GtdTransition(GtdTransitionPlan::new(
                note.id,
                statements,
                false,
                PostCommitEffect::GtdAudit {
                    task_id: note.id,
                    from_status: current,
                    to_status: target,
                    note: transition_note,
                    namespace: token.namespace().as_str().to_string(),
                },
            )))
        }
    }
}

/// Decide-step wiring for `gtd.complete` — same pattern as
/// [`prepare_gtd_transition`] above: `khive_pack_gtd::handlers::duplicate::
/// prepare_complete` is the single decide step both this function and
/// `handle_complete` call.
#[cfg(test)]
pub(super) async fn prepare_gtd_complete(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    args: &Value,
) -> anyhow::Result<AtomicOpPlan> {
    prepare_gtd_complete_in_batch(runtime, token, args, None).await
}

pub(super) async fn prepare_gtd_complete_in_batch(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    args: &Value,
    batch: Option<GtdBatchContext>,
) -> anyhow::Result<AtomicOpPlan> {
    let raw_id = require_str(args, "id")?;
    let status_arg = args
        .as_object()
        .and_then(|o| o.get("status"))
        .and_then(|v| v.as_str());
    let result_arg = args
        .as_object()
        .and_then(|o| o.get("result"))
        .and_then(|v| v.as_str());

    let ignore_dependencies = args
        .get("ignore_dependencies")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (decision, duplicate_of) = khive_pack_gtd::handlers::duplicate::prepare_complete(
        runtime,
        token,
        raw_id,
        status_arg,
        result_arg,
        khive_pack_gtd::handlers::DependencyOptions {
            ignore_dependencies,
        },
        args.get("duplicate_of").and_then(Value::as_str),
    )
    .await
    .map_err(anyhow::Error::new)?;

    let statement = khive_pack_gtd::handlers::duplicate::transition_statement(
        &decision.note,
        &decision.current,
        decision.target,
        &decision.props,
        decision.updated_at,
        duplicate_of,
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;

    let statements = lifecycle_statements(
        token,
        &decision.note,
        statement,
        GtdWrite::Completion {
            from_status: decision.current.clone(),
            to_status: decision.target.to_owned(),
        },
        batch,
    )?;
    Ok(AtomicOpPlan::GtdComplete(GtdCompletePlan::new(
        decision.note.id,
        statements,
        PostCommitEffect::GtdAudit {
            task_id: decision.note.id,
            from_status: decision.current,
            to_status: decision.target.to_string(),
            note: None,
            namespace: token.namespace().as_str().to_string(),
        },
    )))
}
