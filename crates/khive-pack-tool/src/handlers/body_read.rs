//! Read the body of a registry object.

use serde_json::{json, Value};

use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};

use super::{
    actor_label, body_metadata, decision_side_effect, opt_i64, policy, req_str, resolve_tool,
    RegistryPin,
};

pub(crate) async fn read(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let reference = req_str(&params, "tool")?;
    let actor = actor_label(token);
    let start = opt_i64(&params, "start_line")?.unwrap_or(1);
    let end = opt_i64(&params, "end_line")?;
    if start < 1 || end.is_some_and(|end| end < start) {
        return Err(RuntimeError::InvalidInput(
            "line numbers must be positive and end_line must not precede start_line".into(),
        ));
    }
    let entity = resolve_tool(rt, token, &reference).await?;
    let registration = RegistryPin::from_entity(&entity)?;
    let decision = policy::decide(
        rt,
        token.namespace().as_str(),
        &actor,
        &entity.name,
        decision_side_effect(rt, &entity).as_deref(),
        Some(&registration),
    )
    .await?;
    if decision.decision != "allow" {
        return Err(RuntimeError::InvalidInput(format!(
            "tool.read refused {:?}: decision {}",
            entity.name,
            decision.to_json()
        )));
    }
    let attachment = body_metadata(rt, entity.id)
        .await?
        .ok_or_else(|| RuntimeError::NotFound(format!("body for {:?}", entity.name)))?;
    let core = rt.core();
    let size = core
        .require_blob_store()?
        .size(&attachment.content_ref)
        .await?
        .ok_or_else(|| RuntimeError::NotFound(format!("body blob {}", attachment.content_ref)))?;
    if size > khive_storage::MAX_BLOB_WHOLE_BYTES {
        return Err(RuntimeError::InvalidInput(
            "body exceeds the blob size limit".into(),
        ));
    }
    if attachment.size_bytes.is_some_and(|stored| stored != size) {
        return Err(RuntimeError::InvalidInput(
            "body has inconsistent stored size".into(),
        ));
    }
    let verified = core
        .require_blob_hydrator()?
        .hydrate_verified(&attachment.content_ref, size)
        .await?;
    let text = std::str::from_utf8(verified.bytes())
        .map_err(|_| RuntimeError::InvalidInput("body must be valid UTF-8".into()))?;
    let selected: String = text
        .split_inclusive('\n')
        .enumerate()
        .filter(|(i, _)| {
            (*i as u64 + 1) >= start as u64 && end.is_none_or(|end| (*i as u64 + 1) <= end as u64)
        })
        .map(|(_, line)| line)
        .collect();
    Ok(json!({
        "ok": true,
        "tool": entity.name,
        "body": selected,
        "content_ref": attachment.content_ref,
        "media_type": attachment.media_type,
        "size_bytes": size,
    }))
}
