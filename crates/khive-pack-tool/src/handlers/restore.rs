//! Restoring one retired registry row (ADR-180 Amendment 13 item 2).

use super::correct_source::require_verb_grant;
use super::unregister::resolve_owned;
use super::*;

const VERB: &str = "tool.restore";

fn restored_event(
    token: &NamespaceToken,
    entity: &Entity,
    retired_at: i64,
    restored_at: i64,
) -> Result<khive_storage::Event, RuntimeError> {
    let event = khive_runtime::EventAttribution::from_token(token).stamp(
        khive_storage::Event::new(
            token.namespace().as_str(),
            VERB,
            khive_types::EventKind::ToolRegistrationRestored,
            khive_types::SubstrateKind::Event,
            "",
        )
        .with_target(entity.id),
    );
    khive_runtime::secret_gate::check_at(&event.actor, VERB, "actor")?;
    let payload = khive_types::ToolRegistrationRestoredPayload {
        actor: event.actor.clone(),
        id: entity.id.to_string(),
        retired_at,
        restored_at,
    };
    Ok(event.with_payload(json!(payload)))
}

fn rows(rows: &[policy::ReportedRow]) -> Value {
    Value::Array(
        rows.iter()
            .map(|row| match &row.decision {
                // Policy rows carry no scope column; scope is reported as null.
                Some(decision) => json!({
                    "id": row.id, "actor": row.actor, "decision": decision, "scope": Value::Null,
                }),
                None => json!({"id": row.id, "actor": row.actor}),
            })
            .collect(),
    )
}

pub(crate) async fn restore(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    let object = params
        .as_object()
        .ok_or_else(|| RuntimeError::InvalidInput("parameters must be an object".into()))?;
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "tool" | "namespace"))
    {
        let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, key);
        return Err(RuntimeError::InvalidInput(format!(
            "{VERB} accepts only tool and namespace; refused argument {shown:?}"
        )));
    }
    let reference = req_str(&params, "tool")?;
    opt_str(&params, "namespace")?;
    let (decision, _) = require_verb_grant(rt, token, VERB).await?;
    // The restore's write unit does not spend a counted grant's use yet, so a
    // counted grant does not admit it: admitting would allow restores past the
    // count.
    if let Some(uses_left) = decision.uses_left {
        let id = decision.grant_id.clone().unwrap_or_default();
        return Err(RuntimeError::Khive(
            khive_types::KhiveError::unauthorized(format!(
                "{VERB} is not admitted by a counted grant; grant {id} has uses_left {uses_left}; request an uncounted grant with tool.request"
            ))
            .with_details(khive_types::Details::new_owned([
                ("decision", decision.decision),
                ("source", decision.source),
                ("id", id),
            ])),
        ));
    }

    let entity = resolve_owned(rt, token, &reference).await?;
    let id = entity.id;
    let Some(retired_at) = entity.deleted_at else {
        return Ok(json!({
            "id": id, "full_id": id, "restored": false,
            "policies_not_reinstated": [], "grants_not_reinstated": [],
            "grants_invalidated": [], "policies_in_force": [],
            "post_commit_degradations": [],
        }));
    };
    let ns = token.namespace().as_str();
    let live = {
        let mut reader = rt.sql().reader().await?;
        crate::pin::registration_snapshot(reader.as_mut(), ns, &[ns.to_string()], &entity.name)
            .await?
    };
    if let Some(live) = live {
        return Err(RuntimeError::InvalidInput(format!(
            "registry row {} holds the name {:?} in this namespace; the retired row {id} stays retired",
            live.id, live.name
        )));
    }

    let restored_at = now_micros().max(entity.updated_at.checked_add(1).ok_or_else(|| {
        RuntimeError::InvalidInput("registry restore timestamp is exhausted".into())
    })?);
    let invalidated = policy::restore_invalidated_grants(rt, ns, &entity.name).await?;
    let invalidated_ids: Vec<String> = invalidated.iter().map(|row| row.id.clone()).collect();
    let companions = policy::restore_invalidation_statements(
        ns,
        id,
        &entity.name,
        &invalidated_ids,
        restored_at,
    )?;
    let event = restored_event(token, &entity, retired_at, restored_at)?;
    let (restored, report) = rt
        .restore_tool_registry_entity_with_unit_writes(
            token,
            &entity,
            restored_at,
            vec![event],
            companions,
        )
        .await?;

    let mut degradations: Vec<Value> = report
        .post_commit_degradations
        .iter()
        .map(|degradation| json!(degradation))
        .collect();
    degradations.extend(report.indexing.unfinished.iter().map(
        |failure| json!({"stage": "entity_index_unfinished", "error": json!(failure).to_string()}),
    ));
    // The restore has committed; a failed read of what it left alone is reported, never raised.
    let (not_policies, not_grants, in_force) =
        match policy::restore_report(rt, ns, id, &restored.name, retired_at).await {
            Ok(listed) => (
                rows(&listed.policies_not_reinstated),
                rows(&listed.grants_not_reinstated),
                rows(&listed.policies_in_force),
            ),
            Err(error) => {
                degradations.push(json!({"stage": "restore_report", "error": error.to_string()}));
                (Value::Null, Value::Null, Value::Null)
            }
        };
    Ok(json!({
        "id": id, "full_id": id, "restored": true,
        "policies_not_reinstated": not_policies,
        "grants_not_reinstated": not_grants,
        "grants_invalidated": rows(&invalidated),
        "policies_in_force": in_force,
        "post_commit_degradations": degradations,
    }))
}
