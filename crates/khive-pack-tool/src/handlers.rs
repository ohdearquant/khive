//! Verb handlers for the tool pack.

use std::collections::HashMap;

use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::{
    micros_to_iso, operations::EntityClaimSpec, EntityPatch, KhiveRuntime, NamespaceToken,
    RequestIdentity, RuntimeError, VerbRegistry,
};
use khive_storage::types::Direction;
use khive_storage::{
    Entity, EntityFilter, SqlStatement, SqlValue, StorageCapability, StorageError,
};
use khive_types::pack::pack_registry_tag;
use khive_types::{EdgeRelation, VerbCategory, Visibility};

use crate::policy::{
    self, actor_label, now_micros, opt_u32, Decision, DecisionCaller, DecisionInvocation,
};
use crate::vocab::{
    CAPABILITY_TAG, DECISIONS, KINDS, REGISTRY_ENTITY_KIND, REGISTRY_TAG, SIDE_EFFECTS,
    TRUST_ORIGINS,
};
use crate::RegistryPin;

mod body_read;
mod call;
mod correct_source;
mod restore;
mod skills;
mod unregister;
pub(crate) use body_read::read;
pub(crate) use call::call;
pub(crate) use correct_source::correct_source;
pub(crate) use restore::restore;
pub(crate) use unregister::unregister;

#[cfg(test)]
tokio::task_local! {
    static BEFORE_CLAIM: std::sync::Arc<tokio::sync::Barrier>;
    static AFTER_CLAIM: std::sync::Arc<tokio::sync::Barrier>;
    static BEFORE_REGISTRATION_UPDATE: (
        std::sync::Arc<tokio::sync::Barrier>,
        std::sync::Arc<tokio::sync::Notify>,
    );
    static BEFORE_REGISTRATION_REINDEX: (
        std::sync::Arc<tokio::sync::Barrier>,
        std::sync::Arc<tokio::sync::Notify>,
    );
    static BEFORE_SOURCE_CORRECTION: (
        std::sync::Arc<tokio::sync::Barrier>,
        std::sync::Arc<tokio::sync::Notify>,
    );
    /// Orders registrations held at the claim seam: a registration with the
    /// first notice waits for it before it claims, and one with the second
    /// gives it after its own claim, so a chosen caller claims first.
    static CLAIM_TURN: (
        Option<std::sync::Arc<tokio::sync::Notify>>,
        Option<std::sync::Arc<tokio::sync::Notify>>,
    );
}

#[cfg(test)]
async fn pause_before_claim() {
    if let Ok(barrier) = BEFORE_CLAIM.try_with(std::sync::Arc::clone) {
        barrier.wait().await;
    }
}

// ── parameter helpers ────────────────────────────────────────────────────────

fn opt_str(params: &Value, key: &str) -> Result<Option<String>, RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Err(RuntimeError::InvalidInput(format!(
            "{key} must be a non-empty string when provided"
        ))),
        Some(Value::String(s)) => Ok(Some(s.trim().to_string())),
        Some(other) => {
            let rendered = other.to_string();
            let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, &rendered);
            Err(RuntimeError::InvalidInput(format!(
                "{key} must be a string; got {shown}"
            )))
        }
    }
}

fn req_str(params: &Value, key: &str) -> Result<String, RuntimeError> {
    opt_str(params, key)?.ok_or_else(|| RuntimeError::InvalidInput(format!("{key} is required")))
}

fn opt_i64(params: &Value, key: &str) -> Result<Option<i64>, RuntimeError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| RuntimeError::InvalidInput(format!("{key} must be an integer"))),
    }
}

fn opt_str_list(params: &Value, key: &str) -> Result<Vec<String>, RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    match params.get(key) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        let rendered = v.to_string();
                        let shown =
                            mask_for_redaction_surface(RedactionSurface::GateProbe, &rendered);
                        RuntimeError::InvalidInput(format!(
                            "{key} must be an array of non-empty strings; got {shown}"
                        ))
                    })
            })
            .collect(),
        Some(other) => {
            let rendered = other.to_string();
            let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, &rendered);
            Err(RuntimeError::InvalidInput(format!(
                "{key} must be an array of strings; got {shown}"
            )))
        }
    }
}

fn one_of(value: &str, allowed: &[&str], what: &str) -> Result<(), RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    if allowed.contains(&value) {
        Ok(())
    } else {
        let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, value);
        Err(RuntimeError::InvalidInput(format!(
            "{what} must be one of {}; got {shown:?}",
            allowed.join(", ")
        )))
    }
}

// ── entity helpers ───────────────────────────────────────────────────────────

fn entity_uuid(e: &Entity) -> Uuid {
    e.id
}

fn props_json(e: &Entity) -> Value {
    e.properties.clone().unwrap_or(Value::Null)
}

fn prop_str(props: &Value, key: &str) -> Option<String> {
    props.get(key).and_then(Value::as_str).map(str::to_string)
}

fn summary(e: &Entity) -> Value {
    let props = props_json(e);
    let id = entity_uuid(e).to_string();
    json!({
        "id": id[..8].to_string(),
        "full_id": id,
        "name": e.name,
        "kind": e.entity_type,
        "description": e.description,
        "source": prop_str(&props, "source"),
        "side_effect": prop_str(&props, "side_effect"),
        "trust": prop_str(&props, "trust"),
        "network": props.get("network").cloned().unwrap_or(Value::Null),
        "executable_digest": props.get("executable_digest").cloned().unwrap_or(Value::Null),
        "tags": e.tags,
    })
}

fn full(e: &Entity) -> Value {
    let mut v = summary(e);
    let props = props_json(e);
    v["schema"] = props.get("schema").cloned().unwrap_or(Value::Null);
    v["properties"] = props;
    v["created_at"] = json!(micros_to_iso(e.created_at));
    v["updated_at"] = json!(micros_to_iso(e.updated_at));
    v
}

async fn body_metadata(
    rt: &KhiveRuntime,
    id: Uuid,
) -> Result<Option<khive_storage::Attachment>, RuntimeError> {
    if rt.backend_id().as_str() != "main" {
        return Ok(None);
    }
    Ok(rt.core().attachments()?.get_attachment(id, "body").await?)
}

async fn publish_body(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    id: Uuid,
    bytes: Vec<u8>,
    media_type: Option<String>,
) -> Result<(khive_storage::Attachment, bool), RuntimeError> {
    if rt.backend_id().as_str() != "main" {
        return Err(RuntimeError::InvalidInput(
            "registry bodies require the main backend".into(),
        ));
    }
    rt.core()
        .publish_record_attachment(token, id, "body".into(), bytes, media_type)
        .await
}

/// The side effect a decision on this registration uses: the stricter of the
/// row's `side_effect` and its target's own class (ADR-180 Amendment 9 item 3).
fn decision_side_effect(rt: &KhiveRuntime, e: &Entity) -> Option<String> {
    let props = props_json(e);
    policy::effective_side_effect(
        &rt.config().mounts,
        prop_str(&props, "source").as_deref(),
        &e.name,
        prop_str(&props, "side_effect").as_deref(),
    )
}

fn registry_filter(kind: Option<&str>) -> EntityFilter {
    EntityFilter {
        kinds: vec![REGISTRY_ENTITY_KIND.into()],
        entity_types: kind
            .map(|value| vec![value.to_string()])
            .unwrap_or_default(),
        tags_any: vec![REGISTRY_TAG.into()],
        ..Default::default()
    }
}

async fn find_by_name(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    name: &str,
) -> Result<Option<Entity>, RuntimeError> {
    let own_namespace = token.with_namespace(token.namespace().clone());
    find_visible_by_name(rt, &own_namespace, name).await
}

async fn same_name_tombstone(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    name: &str,
    kind: &str,
    entity_type: Option<&str>,
    identity_tag: &str,
) -> Result<Option<Uuid>, RuntimeError> {
    let mut reader = rt.sql().reader().await?;
    let row = reader
        .query_row(SqlStatement {
            sql: "SELECT id FROM entities \
                  WHERE namespace = ?1 AND kind = ?2 \
                    AND (?3 IS NULL OR entity_type = ?3) AND deleted_at IS NOT NULL \
                    AND CAST(lower(name) AS BLOB) = ?4 \
                    AND EXISTS (SELECT 1 FROM json_each(entities.tags) \
                                WHERE lower(json_each.value) = ?5) \
                  ORDER BY created_at DESC, id ASC LIMIT 1"
                .into(),
            params: vec![
                SqlValue::Text(token.namespace().as_str().into()),
                SqlValue::Text(kind.into()),
                entity_type.map_or(SqlValue::Null, |value| SqlValue::Text(value.into())),
                SqlValue::Blob(name.to_ascii_lowercase().into_bytes()),
                SqlValue::Text(identity_tag.into()),
            ],
            label: Some("tool_same_name_tombstone".into()),
        })
        .await?;
    match row.as_ref().and_then(|row| row.get("id")) {
        None => Ok(None),
        Some(SqlValue::Text(id)) => Uuid::parse_str(id)
            .map(Some)
            .map_err(|_| RuntimeError::Internal("invalid registry tombstone UUID".into())),
        Some(_) => Err(RuntimeError::Internal(
            "invalid registry tombstone identity".into(),
        )),
    }
}

async fn find_visible_by_name(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    name: &str,
) -> Result<Option<Entity>, RuntimeError> {
    let Some(snapshot) = crate::pin::visible_registration(rt, token, name).await? else {
        return Ok(None);
    };
    Ok(Some(rt.get_entity(token, snapshot.id).await?))
}

async fn resolve_tool(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    reference: &str,
) -> Result<Entity, RuntimeError> {
    if let Ok(id) = Uuid::parse_str(reference) {
        if let Ok(e) = rt.get_entity(token, id).await {
            return require_registry_row(e, reference);
        }
    }
    if reference.len() >= 8 && reference.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        if let Ok(Some(id)) = rt.resolve_prefix(token, reference).await {
            if let Ok(e) = rt.get_entity(token, id).await {
                return require_registry_row(e, reference);
            }
        }
    }
    find_visible_by_name(rt, token, reference)
        .await?
        .ok_or_else(|| RuntimeError::NotFound(format!("tool {reference:?} is not registered")))
}

fn require_registry_row(entity: Entity, reference: &str) -> Result<Entity, RuntimeError> {
    if entity.kind == REGISTRY_ENTITY_KIND
        && entity
            .tags
            .iter()
            .any(|tag| pack_registry_tag(tag) == Some(REGISTRY_TAG))
    {
        Ok(entity)
    } else {
        Err(RuntimeError::NotFound(format!(
            "tool {reference:?} is not registered"
        )))
    }
}

/// Resolve a registry object by uuid, id prefix or name for another pack
/// (the exec pack binds a tool label to its registered binary this way).
pub async fn resolve_registered(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    reference: &str,
) -> Result<Entity, RuntimeError> {
    resolve_tool(rt, token, reference).await
}

async fn ensure_capability(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    name: &str,
) -> Result<Entity, RuntimeError> {
    let own_namespace = token.with_namespace(token.namespace().clone());
    let existing = rt
        .list_entities_filtered(
            &own_namespace,
            EntityFilter {
                kinds: vec!["concept".into()],
                entity_types: vec!["capability".into()],
                tags_any: vec![CAPABILITY_TAG.into()],
                names_ci: vec![name.into()],
                ..Default::default()
            },
            1,
            0,
        )
        .await?;
    if let Some(e) = existing.into_iter().next() {
        rt.ensure_claimed_entity_create_event(token, &e).await?;
        rt.reindex_claimed_entity(token, &e).await?;
        return Ok(e);
    }
    if let Some(id) = same_name_tombstone(
        rt,
        token,
        name,
        "concept",
        Some("capability"),
        CAPABILITY_TAG,
    )
    .await?
    {
        return Err(RuntimeError::InvalidInput(format!(
            "capability name {name:?} is soft-deleted at entity {id}; restore it explicitly"
        )));
    }
    #[cfg(test)]
    pause_before_claim().await;
    let id = derived_registry_id("capability", token.namespace().as_str(), name);
    let (entity, _) = rt
        .claim_entity_if_absent(
            token,
            EntityClaimSpec {
                id,
                kind: "concept".into(),
                entity_type: Some("capability".into()),
                name: name.into(),
                description: None,
                properties: None,
                tags: vec![CAPABILITY_TAG.into()],
                identity_tag: CAPABILITY_TAG.into(),
            },
        )
        .await?;
    Ok(entity)
}

fn derived_registry_id(seed: &str, namespace: &str, name: &str) -> Uuid {
    let pack_seed = Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("khive:tool-registry:{seed}:v1").as_bytes(),
    );
    let mut key = Vec::with_capacity(8 + namespace.len() + name.len());
    key.extend_from_slice(&(namespace.len() as u64).to_be_bytes());
    key.extend_from_slice(namespace.as_bytes());
    key.extend_from_slice(name.to_ascii_lowercase().as_bytes());
    Uuid::new_v5(&pack_seed, &key)
}

fn is_duplicate_implements_error(error: &RuntimeError) -> bool {
    matches!(
        error,
        RuntimeError::Storage(StorageError::AlreadyExists {
            capability: StorageCapability::Graph,
            resource: "edge",
            ..
        })
    )
}

async fn link_implements(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    tool_id: Uuid,
    capability_id: Uuid,
) -> Result<(), RuntimeError> {
    match rt
        .link(
            token,
            tool_id,
            capability_id,
            EdgeRelation::Implements,
            1.0,
            None,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if is_duplicate_implements_error(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

async fn capabilities_of(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    tool_id: Uuid,
) -> Result<Vec<Value>, RuntimeError> {
    let hits = rt
        .neighbors(
            token,
            tool_id,
            Direction::Out,
            Some(100),
            Some(vec![EdgeRelation::Implements]),
        )
        .await?;
    Ok(hits
        .into_iter()
        .map(|h| json!({ "id": h.node_id.to_string(), "name": h.name }))
        .collect())
}

// ── register / ingest ────────────────────────────────────────────────────────

struct RegisterSpec {
    name: String,
    kind: String,
    description: Option<String>,
    schema: Option<Value>,
    source: Option<String>,
    side_effect: String,
    trust: String,
    capabilities: Vec<String>,
    tags: Vec<String>,
    declaration: Option<Declaration>,
}

/// A networked registration's two declarations (ADR-181 Amendments 13 and 14).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Declaration {
    network: String,
    executable_digest: String,
}

const OUTBOUND: &str = "outbound";

/// 64 lowercase hexadecimal characters: the form of a receipt's
/// `tool_binary_digest`.
fn is_digest_text(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn refuse_declaration(message: String) -> Result<Option<Declaration>, RuntimeError> {
    Err(RuntimeError::InvalidInput(message))
}

/// Reads `network` and `executable_digest` from a registration request. A
/// passed key counts even when its value is null. Either one without the
/// other is refused, and so is any value but `"outbound"` and 64 lowercase
/// hexadecimal characters.
fn passed_declaration(
    network: Option<&Value>,
    executable_digest: Option<&Value>,
) -> Result<Option<Declaration>, RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    let network = match (network, executable_digest) {
        (None, None) => return Ok(None),
        (None, Some(_)) => {
            return refuse_declaration(
                "executable_digest is accepted only with network: \"outbound\"".into(),
            )
        }
        (Some(network), _) => network,
    };
    if network.as_str() != Some(OUTBOUND) {
        let rendered = network.to_string();
        let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, &rendered);
        return refuse_declaration(format!("network must be \"outbound\"; got {shown}"));
    }
    let Some(digest) = executable_digest else {
        return refuse_declaration(
            "network requires executable_digest, the BLAKE3 digest of the registered file as 64 lowercase hexadecimal characters".into(),
        );
    };
    match digest.as_str() {
        Some(text) if is_digest_text(text) => Ok(Some(Declaration {
            network: OUTBOUND.into(),
            executable_digest: text.into(),
        })),
        Some(text) => {
            let count = text.chars().count();
            let why = if count == 64 {
                "a character outside 0-9 and a-f".to_string()
            } else {
                format!("{count} characters")
            };
            refuse_declaration(format!(
                "executable_digest must be 64 lowercase hexadecimal characters; got {why}"
            ))
        }
        None => refuse_declaration(format!(
            "executable_digest must be a string of 64 lowercase hexadecimal characters; got {}",
            json_kind(digest)
        )),
    }
}

/// A declaration is accepted only on an `exec:` registration.
fn declaration_source(source: Option<&str>) -> Result<(), RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    match source {
        Some(source) if source.starts_with("exec:") => Ok(()),
        Some(source) => Err(RuntimeError::InvalidInput(format!(
            "network is accepted only on an exec: source; the source is {:?}",
            mask_for_redaction_surface(RedactionSurface::GateProbe, source)
        ))),
        None => Err(RuntimeError::InvalidInput(
            "network is accepted only on an exec: source; the registration has no source".into(),
        )),
    }
}

/// On an existing row a passed declaration must equal the stored one, an
/// absent stored key counting as a value (ADR-181 Amendment 14 item 2). It
/// runs on every return of an existing row, before any write or capability
/// link.
fn compare_declaration(existing: &Entity, passed: &Declaration) -> Result<(), RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    let stored = |key: &str| {
        existing
            .properties
            .as_ref()
            .and_then(|properties| properties.get(key))
    };
    for (key, value) in [
        ("network", passed.network.as_str()),
        ("executable_digest", passed.executable_digest.as_str()),
    ] {
        match stored(key) {
            Some(Value::String(text)) if text == value => {}
            None => {
                return Err(RuntimeError::InvalidInput(format!(
                    "{key} differs from the stored registration {:?}, which has no {key}; a networked registration is a new name",
                    existing.name
                )))
            }
            Some(other) => {
                let rendered = other.to_string();
                return Err(RuntimeError::InvalidInput(format!(
                    "{key} differs from the stored registration {:?}: the stored {key} is {}",
                    existing.name,
                    mask_for_redaction_surface(RedactionSurface::GateProbe, &rendered)
                )));
            }
        }
    }
    Ok(())
}

/// Checks a passed declaration against a row that already holds the name,
/// whether it was found or another registration claimed it first. It runs
/// before any write, patch or capability link of this registration.
fn existing_declaration(spec: &RegisterSpec, existing: &Entity) -> Result<(), RuntimeError> {
    let Some(declaration) = &spec.declaration else {
        return Ok(());
    };
    let stored_source = existing
        .properties
        .as_ref()
        .and_then(|properties| properties.get("source"))
        .and_then(Value::as_str);
    declaration_source(spec.source.as_deref().or(stored_source))?;
    compare_declaration(existing, declaration)
}

fn registration_changed_event(
    token: &NamespaceToken,
    existing: &Entity,
    patch: &EntityPatch,
    verb: &str,
) -> Result<Option<khive_storage::Event>, RuntimeError> {
    let before = RegistryPin::from_entity(existing)?;
    let mut inputs = crate::pin::registry_policy_inputs(existing);
    for key in ["source", "side_effect", "trust", "schema"] {
        if let Some(value) = patch
            .properties
            .as_ref()
            .and_then(|properties| properties.get(key))
        {
            inputs[key] = value.clone();
        }
    }
    let bytes = khive_types::canonical_json_bytes(&inputs)
        .map_err(|error| RuntimeError::InvalidInput(format!("tool definition: {error}")))?;
    let after = RegistryPin::from_canonical_bytes(existing.id, bytes);
    if before.canonical_bytes() == after.canonical_bytes() {
        return Ok(None);
    }
    let event = khive_runtime::EventAttribution::from_token(token).stamp(
        khive_storage::Event::new(
            token.namespace().as_str(),
            verb,
            khive_types::EventKind::ToolRegistrationChanged,
            khive_types::SubstrateKind::Event,
            "",
        )
        .with_target(existing.id),
    );
    khive_runtime::secret_gate::check_at(&event.actor, verb, "actor")?;
    let payload = khive_types::ToolRegistrationChangedPayload {
        actor: event.actor.clone(),
        id: existing.id.to_string(),
        digest_before: before.definition_digest().to_string(),
        digest_after: after.definition_digest().to_string(),
    };
    Ok(Some(event.with_payload(json!(payload))))
}

fn validate_registration_correction(
    existing: &Entity,
    patch: &EntityPatch,
) -> Result<(), RuntimeError> {
    let mut corrected = existing
        .properties
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(Value::Object(properties)) = &patch.properties {
        for (key, value) in properties {
            corrected.insert(key.clone(), value.clone());
        }
    }
    let stored = |key| {
        existing
            .properties
            .as_ref()
            .and_then(|properties| properties.get(key))
    };
    let source_changed = corrected.get("source") != stored("source");
    let kind_changed = patch
        .entity_type
        .as_ref()
        .is_some_and(|kind| kind != &existing.entity_type);
    if source_changed || kind_changed {
        let changed = match (source_changed, kind_changed) {
            (true, true) => "source and kind",
            (true, false) => "source",
            _ => "kind",
        };
        let in_place = if source_changed {
            ", or correct the source in place with tool.correct_source"
        } else {
            ""
        };
        return Err(RuntimeError::InvalidInput(format!(
            "cannot change {changed} on an existing registration; register a different source or kind under a new name{in_place}"
        )));
    }
    for (field, order) in [("side_effect", SIDE_EFFECTS), ("trust", TRUST_ORIGINS)] {
        let Some(passed) = patch
            .properties
            .as_ref()
            .and_then(|properties| properties.get(field))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let previous = stored(field);
        if let (Some(before), Some(after)) = (
            previous
                .and_then(Value::as_str)
                .and_then(|previous| order.iter().position(|value| *value == previous)),
            order.iter().position(|value| *value == passed),
        ) {
            if after < before {
                let previous = order[before];
                return Err(RuntimeError::InvalidInput(format!(
                    "cannot loosen {field}: stored {previous:?}, passed {passed:?}"
                )));
            }
        } else if (field == "side_effect" && passed == "read")
            || (field == "trust" && passed != "external")
        {
            let state = match previous {
                None => "absent",
                Some(Value::Null) => "null",
                Some(Value::String(_)) => "unrecognized",
                Some(_) => "non-string",
            };
            let remedy = if field == "side_effect" {
                "use write, egress or irreversible"
            } else {
                "use external"
            };
            return Err(RuntimeError::InvalidInput(format!(
                "cannot set {field} to {passed:?}: stored {field} is {state}; {remedy}"
            )));
        }
    }
    Ok(())
}

/// The correctable fields a `tool.register` call supplied with a non-null
/// value. Only a supplied field is compared against an existing row.
#[derive(Clone, Copy)]
struct SuppliedFields {
    description: bool,
    kind: bool,
    schema: bool,
    source: bool,
    side_effect: bool,
    trust: bool,
}

fn registration_patch(
    existing: &Entity,
    spec: &RegisterSpec,
    supplied: SuppliedFields,
) -> EntityPatch {
    let mut patch = EntityPatch::default();
    if supplied.description && existing.description != spec.description {
        patch.description = Some(spec.description.clone());
    }
    let kind_changed = supplied.kind && existing.entity_type.as_deref() != Some(spec.kind.as_str());
    if kind_changed {
        patch.entity_type = Some(Some(spec.kind.clone()));
    }
    let mut properties = serde_json::Map::new();
    for (key, present, value) in [
        ("schema", supplied.schema, spec.schema.clone()),
        (
            "source",
            supplied.source,
            spec.source.as_ref().map(|value| json!(value)),
        ),
        (
            "side_effect",
            supplied.side_effect,
            Some(json!(spec.side_effect)),
        ),
        ("trust", supplied.trust, Some(json!(spec.trust))),
    ] {
        if present {
            if let Some(value) = value {
                if existing
                    .properties
                    .as_ref()
                    .and_then(|props| props.get(key))
                    != Some(&value)
                {
                    properties.insert(key.into(), value);
                }
            }
        }
    }
    if !properties.is_empty() {
        patch.properties = Some(Value::Object(properties));
    }
    let mut tags = existing.tags.clone();
    for tag in &spec.tags {
        if !tags.contains(tag) {
            tags.push(tag.clone());
        }
    }
    if kind_changed {
        tags.retain(|tag| !KINDS.contains(&tag.as_str()) || tag == &spec.kind);
        if !tags.contains(&spec.kind) {
            tags.push(spec.kind.clone());
        }
    }
    if tags != existing.tags {
        patch.tags = Some(tags);
    }
    patch
}

async fn register_one(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    spec: RegisterSpec,
) -> Result<(Entity, bool, Vec<Value>), RuntimeError> {
    let (entity, created, _, capabilities) = register_with_updates(rt, token, spec, None).await?;
    Ok((entity, created, capabilities))
}

async fn register_with_updates(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    spec: RegisterSpec,
    supplied: Option<SuppliedFields>,
) -> Result<(Entity, bool, bool, Vec<Value>), RuntimeError> {
    one_of(&spec.kind, KINDS, "kind")?;
    one_of(&spec.side_effect, SIDE_EFFECTS, "side_effect")?;
    one_of(&spec.trust, TRUST_ORIGINS, "trust")?;

    let (mut entity, created) = match find_by_name(rt, token, &spec.name).await? {
        Some(existing) => {
            existing_declaration(&spec, &existing)?;
            #[cfg(test)]
            if let Ok((ready, resume)) = BEFORE_REGISTRATION_REINDEX.try_with(Clone::clone) {
                ready.wait().await;
                resume.notified().await;
            }
            rt.ensure_claimed_entity_create_event(token, &existing)
                .await?;
            rt.reindex_claimed_entity(token, &existing).await?;
            (existing, false)
        }
        None => {
            if let Some(id) = same_name_tombstone(
                rt,
                token,
                &spec.name,
                REGISTRY_ENTITY_KIND,
                None,
                REGISTRY_TAG,
            )
            .await?
            {
                return Err(RuntimeError::InvalidInput(format!(
                    "registry name {:?} is soft-deleted at entity {id}; the name stays retired; register a new name",
                    spec.name
                )));
            }
            if spec.declaration.is_some() {
                declaration_source(spec.source.as_deref())?;
            }
            #[cfg(test)]
            pause_before_claim().await;
            let mut props = serde_json::Map::new();
            props.insert("side_effect".into(), json!(spec.side_effect));
            props.insert("trust".into(), json!(spec.trust));
            props.insert("registered_at".into(), json!(micros_to_iso(now_micros())));
            if let Some(source) = &spec.source {
                props.insert("source".into(), json!(source));
            }
            if let Some(schema) = &spec.schema {
                props.insert("schema".into(), schema.clone());
            }
            if let Some(declaration) = &spec.declaration {
                props.insert("network".into(), json!(declaration.network));
                props.insert(
                    "executable_digest".into(),
                    json!(declaration.executable_digest),
                );
            }
            let mut tags = vec![REGISTRY_TAG.to_string(), spec.kind.clone()];
            for t in &spec.tags {
                if !tags.contains(t) {
                    tags.push(t.clone());
                }
            }
            let id = derived_registry_id("object", token.namespace().as_str(), &spec.name);
            #[cfg(test)]
            if let Ok((Some(turn), _)) = CLAIM_TURN.try_with(Clone::clone) {
                turn.notified().await;
            }
            let (entity, created) = rt
                .claim_entity_if_absent(
                    token,
                    EntityClaimSpec {
                        id,
                        kind: REGISTRY_ENTITY_KIND.into(),
                        entity_type: Some(spec.kind.clone()),
                        name: spec.name.clone(),
                        description: spec.description.clone(),
                        properties: Some(Value::Object(props)),
                        tags,
                        identity_tag: REGISTRY_TAG.into(),
                    },
                )
                .await?;
            #[cfg(test)]
            if let Ok((_, Some(next))) = CLAIM_TURN.try_with(Clone::clone) {
                next.notify_one();
            }
            #[cfg(test)]
            if let Ok(barrier) = AFTER_CLAIM.try_with(std::sync::Arc::clone) {
                barrier.wait().await;
            }
            if !created {
                existing_declaration(&spec, &entity)?;
            }
            (entity, created)
        }
    };

    let mut updated = false;
    if !created {
        if let Some(supplied) = supplied {
            let patch = registration_patch(&entity, &spec, supplied);
            if patch.description.is_some()
                || patch.entity_type.is_some()
                || patch.properties.is_some()
                || patch.tags.is_some()
            {
                validate_registration_correction(&entity, &patch)?;
                let required_event =
                    registration_changed_event(token, &entity, &patch, "tool.register")?;
                #[cfg(test)]
                if let Ok((ready, resume)) = BEFORE_REGISTRATION_UPDATE.try_with(Clone::clone) {
                    ready.wait().await;
                    resume.notified().await;
                }
                entity = match required_event {
                    Some(event) => {
                        rt.update_entity_if_unchanged_with_required_event(
                            token,
                            &entity,
                            patch,
                            &[],
                            event,
                        )
                        .await?
                    }
                    None => {
                        rt.update_entity_if_unchanged(token, &entity, patch, &[])
                            .await?
                    }
                };
                updated = true;
            }
        }
    }

    let tool_id = entity_uuid(&entity);
    let mut caps = Vec::new();
    for name in &spec.capabilities {
        let cap = ensure_capability(rt, token, name).await?;
        let cap_id = entity_uuid(&cap);
        link_implements(rt, token, tool_id, cap_id).await?;
        caps.push(json!({ "id": cap_id.to_string(), "name": cap.name }));
    }
    Ok((entity, created, updated, caps))
}

pub(crate) async fn register(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let body = match params.get("body") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_bytes().to_vec()),
        Some(_) => return Err(RuntimeError::InvalidInput("body must be a string".into())),
    };
    let body_ref = opt_str(&params, "body_ref")?;
    if body.is_some() && body_ref.is_some() {
        return Err(RuntimeError::InvalidInput(
            "body and body_ref cannot be supplied together".into(),
        ));
    }
    let media_type = opt_str(&params, "media_type")?;
    if media_type.is_some() && body.is_none() && body_ref.is_none() {
        return Err(RuntimeError::InvalidInput(
            "media_type requires body or body_ref".into(),
        ));
    }
    let body = if let Some(reference) = body_ref {
        let reference = khive_storage::ContentRef::from_hex(reference).map_err(|_| {
            RuntimeError::InvalidInput("body_ref must be a valid content reference".into())
        })?;
        let core = rt.core();
        let size = core
            .require_blob_store()?
            .size(&reference)
            .await?
            .ok_or_else(|| RuntimeError::NotFound(format!("body blob {reference}")))?;
        if size > khive_storage::MAX_BLOB_WHOLE_BYTES {
            return Err(RuntimeError::InvalidInput(
                "body exceeds the blob size limit".into(),
            ));
        }
        let verified = core
            .require_blob_hydrator()?
            .hydrate_verified(&reference, size)
            .await?;
        Some(verified.bytes().to_vec())
    } else {
        body
    };
    if let Some(bytes) = &body {
        if rt.backend_id().as_str() != "main" {
            return Err(RuntimeError::InvalidInput(
                "registry bodies require the main backend".into(),
            ));
        }
        rt.core().require_blob_store()?;
        if bytes.len() as u64 > khive_storage::MAX_BLOB_WHOLE_BYTES {
            return Err(RuntimeError::InvalidInput(
                "body exceeds the blob size limit".into(),
            ));
        }
        std::str::from_utf8(bytes)
            .map_err(|_| RuntimeError::InvalidInput("body must be valid UTF-8".into()))?;
    }
    let schema = match params.get("schema") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(_) => {
            return Err(RuntimeError::InvalidInput(
                "schema must be an object".into(),
            ))
        }
    };
    let spec = RegisterSpec {
        name: req_str(&params, "name")?,
        kind: opt_str(&params, "kind")?.unwrap_or_else(|| "tool".into()),
        description: opt_str(&params, "description")?,
        schema,
        source: opt_str(&params, "source")?,
        side_effect: opt_str(&params, "side_effect")?.unwrap_or_else(|| "write".into()),
        trust: opt_str(&params, "trust")?.unwrap_or_else(|| "external".into()),
        capabilities: opt_str_list(&params, "capabilities")?,
        tags: opt_str_list(&params, "tags")?,
        declaration: passed_declaration(params.get("network"), params.get("executable_digest"))?,
    };
    let given = |value: Option<&Value>| value.is_some_and(|value| !value.is_null());
    let supplied = SuppliedFields {
        description: given(params.get("description")),
        kind: given(params.get("kind")),
        schema: given(params.get("schema")),
        source: given(params.get("source")),
        side_effect: given(params.get("side_effect")),
        trust: given(params.get("trust")),
    };
    let (entity, created, updated, capabilities) =
        register_with_updates(rt, token, spec, Some(supplied)).await?;
    let mut body_attachment = None;
    let mut body_changed = false;
    if let Some(bytes) = body {
        let media_type = Some(media_type.unwrap_or_else(|| "text/plain".into()));
        let previous = body_metadata(rt, entity.id).await?;
        let digest = khive_storage::ContentRef::from_digest_bytes(blake3::hash(&bytes).as_bytes());
        let changed = previous
            .as_ref()
            .is_none_or(|old| old.content_ref != digest || old.media_type != media_type);
        let (attachment, _) = publish_body(rt, token, entity.id, bytes, media_type).await?;
        body_changed = changed;
        body_attachment = Some(attachment);
    }
    Ok(json!({
        "ok": true,
        "created": created,
        "updated": updated,
        "unchanged": !created && !updated,
        "tool": summary(&entity),
        "capabilities": capabilities,
        "body_changed": body_changed,
        "body": body_attachment.map(|a| json!({"content_ref": a.content_ref, "media_type": a.media_type, "size_bytes": a.size_bytes})),
    }))
}

pub(crate) async fn ingest(
    rt: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let source = req_str(&params, "source")?;
    let trust = opt_str(&params, "trust")?;
    let mut registered = 0usize;
    let mut existing = 0usize;
    let mut names: Vec<String> = Vec::new();

    match source.as_str() {
        "khive" => {
            let handlers: Vec<(String, String, String, VerbCategory)> = registry
                .all_handlers_with_names()
                .into_iter()
                .filter(|(_, def)| matches!(def.visibility, Visibility::Verb))
                .map(|(pack, def)| {
                    (
                        pack.to_string(),
                        def.name.to_string(),
                        def.description.to_string(),
                        def.category,
                    )
                })
                .collect();
            for (pack, name, description, category) in handlers {
                let side_effect = match category {
                    VerbCategory::Assertive => "read",
                    _ => "write",
                };
                let spec = RegisterSpec {
                    name: name.clone(),
                    kind: "verb".into(),
                    description: Some(description),
                    schema: None,
                    source: Some(format!("khive:{pack}")),
                    side_effect: side_effect.into(),
                    trust: trust.clone().unwrap_or_else(|| "first_party".into()),
                    capabilities: vec![pack.clone()],
                    tags: vec![pack],
                    declaration: None,
                };
                let (_, created, _) = register_one(rt, token, spec).await?;
                if created {
                    registered += 1;
                    names.push(name);
                } else {
                    existing += 1;
                }
            }
        }
        "mcp" => {
            let server = req_str(&params, "server")?;
            let tools = params
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    RuntimeError::InvalidInput("tools must be an array of tool objects".into())
                })?
                .clone();
            for tool in tools {
                let name = req_str(&tool, "name")?;
                let spec = RegisterSpec {
                    name: name.clone(),
                    kind: "tool".into(),
                    description: opt_str(&tool, "description")?,
                    schema: match tool.get("inputSchema").or_else(|| tool.get("schema")) {
                        None | Some(Value::Null) => None,
                        Some(v @ Value::Object(_)) => Some(v.clone()),
                        Some(_) => {
                            return Err(RuntimeError::InvalidInput(format!(
                                "schema must be an object for tool {name:?}"
                            )))
                        }
                    },
                    source: Some(format!("mcp:{server}")),
                    side_effect: opt_str(&tool, "side_effect")?.unwrap_or_else(|| "write".into()),
                    trust: trust.clone().unwrap_or_else(|| "external".into()),
                    capabilities: opt_str_list(&tool, "capabilities")?,
                    tags: vec![format!("mcp:{server}")],
                    declaration: None,
                };
                let (_, created, _) = register_one(rt, token, spec).await?;
                if created {
                    registered += 1;
                    names.push(name);
                } else {
                    existing += 1;
                }
            }
        }
        other if other.starts_with("skills:") => {
            let (new_count, existing_count, new_names) =
                skills::ingest(rt, token, other, trust.as_deref()).await?;
            registered += new_count;
            existing += existing_count;
            names.extend(new_names);
        }
        other => {
            return Err(RuntimeError::InvalidInput(format!(
                "source must be khive, mcp or skills:<dir>; got {other:?}"
            )))
        }
    }

    Ok(json!({
        "ok": true,
        "source": source,
        "registered": registered,
        "existing": existing,
        "names": names,
    }))
}

// ── discovery ────────────────────────────────────────────────────────────────

pub(crate) async fn suggest(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let query = req_str(&params, "query")?;
    let limit = opt_u32(&params, "limit", 10, 50)?;
    let kind = opt_str(&params, "kind")?;
    if let Some(k) = &kind {
        one_of(k, KINDS, "kind")?;
    }
    let actor = opt_str(&params, "actor")?.unwrap_or_else(|| actor_label(token));
    let ns = token.namespace().as_str().to_string();

    let query_vector = rt.embed_query(&query).await.ok();
    let registry_tags = vec![REGISTRY_TAG.to_string()];
    let direct = rt
        .hybrid_search(
            token,
            &query,
            query_vector.clone(),
            limit.saturating_mul(2),
            Some(REGISTRY_ENTITY_KIND),
            kind.as_deref(),
            &registry_tags,
            None,
        )
        .await?;

    // (score, capability names the hit was reached through)
    let mut scored: HashMap<Uuid, (f64, Vec<String>)> = HashMap::new();
    for hit in &direct {
        let score = hit.score.to_f64();
        let entry = scored.entry(hit.entity_id).or_insert((0.0, vec![]));
        if score > entry.0 {
            entry.0 = score;
        }
    }

    let capability_tags = vec![CAPABILITY_TAG.to_string()];
    let concepts = rt
        .hybrid_search(
            token,
            &query,
            query_vector,
            5,
            Some("concept"),
            Some("capability"),
            &capability_tags,
            None,
        )
        .await
        .unwrap_or_default();
    let mut via: Vec<Value> = Vec::new();
    for concept in &concepts {
        let cap_name = concept.title.clone().unwrap_or_default();
        let implementers = rt
            .neighbors(
                token,
                concept.entity_id,
                Direction::In,
                Some(50),
                Some(vec![EdgeRelation::Implements]),
            )
            .await
            .unwrap_or_default();
        via.push(json!({
            "id": concept.entity_id.to_string(),
            "name": cap_name,
            "score": concept.score.to_f64(),
            "implementers": implementers.len(),
        }));
        let derived = concept.score.to_f64() * 0.9;
        for hit in implementers {
            let entry = scored.entry(hit.node_id).or_insert((0.0, vec![]));
            if derived > entry.0 {
                entry.0 = derived;
            }
            if !entry.1.contains(&cap_name) {
                entry.1.push(cap_name.clone());
            }
        }
    }

    let mut ranked: Vec<(Uuid, f64, Vec<String>)> = scored
        .into_iter()
        .map(|(id, (score, caps))| (id, score, caps))
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let mut results = Vec::new();
    for (id, score, caps) in ranked {
        if results.len() >= limit as usize {
            break;
        }
        let Ok(entity) = rt.get_entity(token, id).await else {
            continue;
        };
        if !entity.tags.iter().any(|t| t == REGISTRY_TAG) {
            continue;
        }
        if let Some(k) = &kind {
            if entity.entity_type.as_deref() != Some(k.as_str()) {
                continue;
            }
        }
        let registration = RegistryPin::from_entity(&entity)?;
        let decision = policy::decide(
            rt,
            &ns,
            &actor,
            &entity.name,
            decision_side_effect(rt, &entity).as_deref(),
            Some(&registration),
        )
        .await?;
        let mut item = summary(&entity);
        let body = body_metadata(rt, entity.id).await?;
        item["has_body"] = json!(body.is_some());
        item["body_size"] = json!(body.and_then(|attachment| attachment.size_bytes));
        item["score"] = json!(score);
        item["via"] = json!(caps);
        item["decision"] = decision.to_json();
        results.push(item);
    }

    Ok(json!({
        "ok": true,
        "query": query,
        "actor": actor,
        "count": results.len(),
        "results": results,
        "capabilities": via,
    }))
}

pub(crate) async fn describe(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let reference = req_str(&params, "tool")?;
    let actor = opt_str(&params, "actor")?.unwrap_or_else(|| actor_label(token));
    let ns = token.namespace().as_str().to_string();
    let entity = resolve_tool(rt, token, &reference).await?;
    let capabilities = capabilities_of(rt, token, entity_uuid(&entity)).await?;
    let registration = RegistryPin::from_entity(&entity)?;
    let decision = policy::decide(
        rt,
        &ns,
        &actor,
        &entity.name,
        decision_side_effect(rt, &entity).as_deref(),
        Some(&registration),
    )
    .await?;
    let mut v = full(&entity);
    let body = body_metadata(rt, entity.id).await?;
    v["has_body"] = json!(body.is_some());
    v["body_size"] = json!(body.and_then(|attachment| attachment.size_bytes));
    v["capabilities"] = json!(capabilities);
    v["decision"] = decision.to_json();
    v["actor"] = json!(actor);
    Ok(json!({ "ok": true, "tool": v }))
}

pub(crate) async fn list(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let kind = opt_str(&params, "kind")?;
    if let Some(k) = &kind {
        one_of(k, KINDS, "kind")?;
    }
    let limit = opt_u32(&params, "limit", 100, 1000)?;
    let source = opt_str(&params, "source")?;
    let source_prefix = opt_str(&params, "source_prefix")?;
    if source.is_some() && source_prefix.is_some() {
        return Err(RuntimeError::InvalidInput(
            "pass source or source_prefix, not both".into(),
        ));
    }
    let include_decision = match params.get("include_decision") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            return Err(RuntimeError::InvalidInput(
                "include_decision must be a boolean".into(),
            ))
        }
    };
    let actor = opt_str(&params, "actor")?;
    if actor.is_some() && !include_decision {
        return Err(RuntimeError::InvalidInput(
            "actor applies only with include_decision=true".into(),
        ));
    }
    let actor = include_decision.then(|| actor.unwrap_or_else(|| actor_label(token)));
    let mut filter = registry_filter(kind.as_deref());
    if let Some(source) = source {
        filter = filter.property_eq("$.source", SqlValue::Text(source));
    }
    if let Some(prefix) = source_prefix {
        filter = filter.property_prefix("$.source", prefix);
    }
    let (cursor_mode, after): (bool, Option<Uuid>) = match params.get("after") {
        None | Some(Value::Null) => (false, None),
        Some(Value::String(raw)) if raw.is_empty() => (true, None),
        Some(Value::String(raw)) => {
            let after = Uuid::parse_str(raw).map_err(|error| {
                RuntimeError::InvalidInput(format!(
                    "after must be the full UUID returned by next_after: {error}"
                ))
            })?;
            (true, Some(after))
        }
        Some(_) => {
            return Err(RuntimeError::InvalidInput(
                "after must be a UUID string or an empty string to start".into(),
            ));
        }
    };
    if cursor_mode {
        let (entities, next_after) = rt
            .list_entities_after_filtered(token, filter, after, limit)
            .await?;
        let tools = list_rows(rt, token, &entities, actor.as_deref()).await?;
        let mut out = json!({
            "ok": true,
            "count": tools.len(),
            "limit": limit,
            "tools": tools,
            "next_after": next_after,
        });
        if let Some(actor) = actor {
            out["actor"] = json!(actor);
        }
        return Ok(out);
    }
    let offset = match params.get("offset") {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_u64()
            .map(|n| n.min(u32::MAX as u64) as u32)
            .ok_or_else(|| {
                RuntimeError::InvalidInput("offset must be a non-negative integer".into())
            })?,
    };
    let entities = rt
        .list_entities_filtered(token, filter, limit, offset)
        .await?;
    let tools = list_rows(rt, token, &entities, actor.as_deref()).await?;
    let mut out = json!({
        "ok": true,
        "count": tools.len(),
        "limit": limit,
        "offset": offset,
        "tools": tools,
    });
    if let Some(actor) = actor {
        out["actor"] = json!(actor);
    }
    Ok(out)
}

/// Summary rows for `tool.list`; with an actor, each row also carries the
/// policy decision `tool.describe` reports for that actor (no receipt).
async fn list_rows(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    entities: &[Entity],
    actor: Option<&str>,
) -> Result<Vec<Value>, RuntimeError> {
    let ns = token.namespace().as_str().to_string();
    let mut rows = Vec::with_capacity(entities.len());
    for entity in entities {
        let mut row = summary(entity);
        if let Some(actor) = actor {
            let registration = RegistryPin::from_entity(entity)?;
            let decision = policy::decide(
                rt,
                &ns,
                actor,
                &entity.name,
                decision_side_effect(rt, entity).as_deref(),
                Some(&registration),
            )
            .await?;
            row["decision"] = decision.to_json();
        }
        rows.push(row);
    }
    Ok(rows)
}

// ── policy and grants ────────────────────────────────────────────────────────

/// Whether a decision is persisted as an event or only computed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Receipt {
    Record,
    Skip,
}

/// The decision for `actor` on `reference`. `args_digest` is the digest of
/// the call being asked about, `None` when no call is described (ADR-180
/// Amendment 14 item 3).
async fn decision_for(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    reference: &str,
    actor: &str,
    args_digest: Option<&str>,
    receipt: Receipt,
) -> Result<(String, bool, Decision), RuntimeError> {
    let ns = token.namespace().as_str().to_string();
    match resolve_tool(rt, token, reference).await {
        Ok(entity) => {
            let registration = RegistryPin::from_entity(&entity)?;
            let side_effect = decision_side_effect(rt, &entity);
            let d = if receipt == Receipt::Record {
                policy::decide_with_receipt(
                    rt,
                    DecisionInvocation {
                        token,
                        actor,
                        tool: &entity.name,
                        registered: true,
                        caller: DecisionCaller::ToolCheck,
                        args_digest,
                    },
                    side_effect.as_deref(),
                    Some(&registration),
                )
                .await?
            } else {
                policy::decide_for_call(
                    rt,
                    &ns,
                    actor,
                    &entity.name,
                    side_effect.as_deref(),
                    Some(&registration),
                    args_digest,
                )
                .await?
            };
            Ok((entity.name.clone(), true, d))
        }
        Err(RuntimeError::NotFound(_)) => {
            let d = if receipt == Receipt::Record {
                policy::decide_with_receipt(
                    rt,
                    DecisionInvocation {
                        token,
                        actor,
                        tool: reference,
                        registered: false,
                        caller: DecisionCaller::ToolCheck,
                        args_digest,
                    },
                    None,
                    None,
                )
                .await?
            } else {
                policy::decide_for_call(rt, &ns, actor, reference, None, None, args_digest).await?
            };
            Ok((reference.to_string(), false, d))
        }
        Err(e) => Err(e),
    }
}

/// The call a `tool.check` or `tool.request` describes in `args`, or `None`
/// when `args` is absent or null (ADR-180 Amendment 14 items 2 and 3).
fn described_call(args: Option<&Value>, verb: &str) -> Result<Option<Value>, RuntimeError> {
    match args {
        None | Some(Value::Null) => Ok(None),
        Some(args @ Value::Object(_)) => Ok(Some(args.clone())),
        Some(_) => Err(RuntimeError::InvalidInput(format!(
            "{verb}: args must be a JSON object"
        ))),
    }
}

/// The largest canonical argument text a request stores (ADR-180 Amendment
/// 14 item 2). Nothing is shortened: larger arguments are refused.
pub(crate) const STORED_CALL_LIMIT_BYTES: usize = 65536;

/// Check that `args` can be held as the request's one call, and return the
/// call to store: its digest and canonical arguments. Refused, with the reason
/// named, for a tool `tool.call` does not run, for arguments over
/// [`STORED_CALL_LIMIT_BYTES`] canonical bytes, and for a value the credential
/// screen flags, named by its path and never by its value.
async fn call_to_store(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    reference: &str,
    args: &Value,
) -> Result<policy::StoredCall, RuntimeError> {
    const VERB: &str = "tool.request";
    let source = match resolve_tool(rt, token, reference).await {
        Ok(entity) => prop_str(&props_json(&entity), "source"),
        Err(RuntimeError::NotFound(_)) => {
            return Err(RuntimeError::InvalidInput(format!(
                "{VERB}: args are held only for a registered tool that tool.call runs; \
                 {reference:?} is not registered"
            )))
        }
        Err(error) => return Err(error),
    };
    let scheme = source
        .as_deref()
        .and_then(|source| source.split_once(':'))
        .map(|(scheme, _)| scheme);
    if !matches!(scheme, Some("khive" | "mcp")) {
        let shown = source.as_deref().unwrap_or("");
        let hint = if scheme == Some("exec") {
            "; an exec: row runs through exec.run"
        } else {
            ""
        };
        return Err(khive_types::KhiveError::invalid_input(format!(
            "{VERB}: args are held only for a tool tool.call runs, a row whose source is \
             khive:<pack> or mcp:<server>; {reference:?} has source {shown:?}{hint}"
        ))
        .with_details(khive_types::Details::new_owned([
            ("code", "args_not_callable".to_string()),
            ("source", shown.to_string()),
            ("callable_sources", "khive:, mcp:".to_string()),
        ]))
        .into());
    }
    // The held call runs in this request's namespace, as tool.call(tool, args)
    // requires, so a call naming another one is not held.
    if let Some(nested) = args.get("namespace") {
        if nested.as_str() != Some(token.namespace().as_str()) {
            return Err(RuntimeError::InvalidInput(format!(
                "{VERB}: args.namespace must be absent or name this request's namespace {:?}",
                token.namespace().as_str()
            )));
        }
    }
    let canonical = policy::canonical_call_args(args)?;
    if canonical.len() > STORED_CALL_LIMIT_BYTES {
        return Err(khive_types::KhiveError::invalid_input(format!(
            "{VERB}: args are {} canonical bytes, over the limit of {STORED_CALL_LIMIT_BYTES}; \
             nothing is shortened",
            canonical.len()
        ))
        .with_details(khive_types::Details::new_owned([
            ("code", "args_too_large".to_string()),
            ("limit_bytes", STORED_CALL_LIMIT_BYTES.to_string()),
            ("size_bytes", canonical.len().to_string()),
        ]))
        .into());
    }
    khive_runtime::secret_gate::check_json_path_at(args, VERB, "args")?;
    let call_args = String::from_utf8(canonical.clone())
        .map_err(|error| RuntimeError::Internal(format!("canonical args are not text: {error}")))?;
    Ok(policy::StoredCall {
        args_digest: policy::call_args_digest(&canonical),
        call_args,
    })
}

pub(crate) async fn check(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let reference = req_str(&params, "tool")?;
    let actor = opt_str(&params, "actor")?.unwrap_or_else(|| actor_label(token));
    let args_digest = described_call(params.get("args"), "tool.check")?
        .map(|args| policy::args_digest(&args))
        .transpose()?;
    let (name, registered, decision) = decision_for(
        rt,
        token,
        &reference,
        &actor,
        args_digest.as_deref(),
        Receipt::Record,
    )
    .await?;
    let mut v = decision.to_json();
    v["ok"] = json!(true);
    v["tool"] = json!(name);
    v["actor"] = json!(actor);
    v["registered"] = json!(registered);
    Ok(v)
}

pub(crate) async fn request(
    rt: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let reference = req_str(&params, "tool")?;
    let actor = opt_str(&params, "actor")?.unwrap_or_else(|| actor_label(token));
    let scope = opt_str(&params, "scope")?;
    let reason = opt_str(&params, "reason")?;
    let notify = opt_str(&params, "notify")?;
    let ns = token.namespace().as_str().to_string();
    // A request that carries args holds that one call (ADR-180 Amendment 14
    // item 2); a refused call stores nothing.
    let call = match described_call(params.get("args"), "tool.request")? {
        Some(args) => Some(call_to_store(rt, token, &reference, &args).await?),
        None => None,
    };
    let args_digest = call.as_ref().map(|call| call.args_digest.clone());

    let (name, registered, decision) = decision_for(
        rt,
        token,
        &reference,
        &actor,
        args_digest.as_deref(),
        Receipt::Skip,
    )
    .await?;
    // The caller asked for this call to be held, so a request with args
    // inserts a row even when the decision already allows.
    if decision.decision == "allow" && call.is_none() {
        let mut v = decision.to_json();
        v["ok"] = json!(true);
        v["tool"] = json!(name);
        v["actor"] = json!(actor);
        v["registered"] = json!(registered);
        v["request_id"] = Value::Null;
        return Ok(v);
    }

    let row = policy::insert_grant_request(
        rt,
        &ns,
        &actor,
        &name,
        scope.as_deref(),
        reason.as_deref(),
        call,
    )
    .await?;

    let mut notified = false;
    if let Some(to) = notify {
        if registry.has_verb("comm.send") {
            // The mail names the held call by its digest, never its arguments;
            // the approver reads them with tool.requests.
            let held = match row.args_digest.as_deref() {
                Some(digest) => format!(
                    " It holds one call, args digest {digest}; read the arguments with tool.requests."
                ),
                None => String::new(),
            };
            let content = format!(
                "Tool-use approval requested: actor {actor} asks for {name} (request {}).{held} Reason: {}. Scope: {}. Decide with tool.grant(id=\"{}\") or tool.deny(id=\"{}\").",
                &row.id[..8],
                reason.as_deref().unwrap_or("none given"),
                scope.as_deref().unwrap_or("unspecified"),
                &row.id[..8],
                &row.id[..8],
            );
            notified = registry
                .dispatch_with_identity(
                    "comm.send",
                    json!({
                        "namespace": token.namespace().as_str(),
                        "to": to,
                        "subject": format!("tool.request: {actor} asks for {name}"),
                        "content": content,
                        "tags": ["tool-request", format!("tool:{name}")],
                    }),
                    Some(RequestIdentity::from_token(token)),
                )
                .await
                .is_ok();
        }
    }

    let mut v = decision.to_json();
    v["ok"] = json!(true);
    v["tool"] = json!(name);
    v["actor"] = json!(actor);
    v["registered"] = json!(registered);
    v["request_id"] = json!(row.id);
    v["status"] = json!(row.status);
    v["notified"] = json!(notified);
    if let Some(digest) = row.args_digest.as_deref() {
        v["args_digest"] = json!(digest);
    }
    Ok(v)
}

pub(crate) async fn grant(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let id = req_str(&params, "id")?;
    let note = opt_str(&params, "note")?;
    let expires_in_s = opt_i64(&params, "expires_in_s")?;
    // A counted grant allows that many calls; zero or a negative count would
    // store a grant that never allows, so it is refused.
    let uses = match opt_i64(&params, "uses")? {
        Some(uses) if uses < 1 => {
            return Err(RuntimeError::InvalidInput(
                "uses must be a positive integer".to_string(),
            ))
        }
        uses => uses,
    };
    decide_request(rt, token, &id, note, "granted", expires_in_s, uses).await
}

pub(crate) async fn deny(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let id = req_str(&params, "id")?;
    let note = opt_str(&params, "note")?;
    decide_request(rt, token, &id, note, "denied", None, None).await
}

pub(crate) async fn revoke(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let id = req_str(&params, "id")?;
    let note = opt_str(&params, "note")?;
    decide_request(rt, token, &id, note, "revoked", None, None).await
}

/// Move one grant request to `status`. Only a grant carries an expiry and a
/// count of uses.
async fn decide_request(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    id: &str,
    note: Option<String>,
    status: &str,
    expires_in_s: Option<i64>,
    uses: Option<i64>,
) -> Result<Value, RuntimeError> {
    let ns = token.namespace().as_str().to_string();
    let current = policy::get_grant(rt, &ns, id).await?;
    let decider = actor_label(token);
    policy::validate_transition(&current, status, &decider)?;
    let expires_at = expires_in_s
        .map(|seconds| {
            let duration = seconds.max(0).checked_mul(1_000_000).ok_or_else(|| {
                RuntimeError::InvalidInput("expires_in_s is too large".to_string())
            })?;
            now_micros()
                .checked_add(duration)
                .ok_or_else(|| RuntimeError::InvalidInput("expires_in_s is too large".to_string()))
        })
        .transpose()?;
    let row = policy::set_grant_status(
        rt,
        token,
        &current,
        status,
        &decider,
        expires_at,
        uses,
        note.as_deref(),
    )
    .await?;
    Ok(json!({ "ok": true, "grant": row.to_json() }))
}

pub(crate) async fn requests(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let status = opt_str(&params, "status")?;
    if let Some(s) = &status {
        one_of(s, crate::vocab::GRANT_STATUSES, "status")?;
    }
    let actor = opt_str(&params, "actor")?;
    let tool = opt_str(&params, "tool")?;
    let limit = opt_u32(&params, "limit", 50, 500)?;
    let ns = token.namespace().as_str().to_string();
    let rows = policy::list_grants(
        rt,
        &ns,
        status.as_deref(),
        actor.as_deref(),
        tool.as_deref(),
        limit,
    )
    .await?;
    Ok(json!({
        "ok": true,
        "count": rows.len(),
        "requests": rows.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
    }))
}

pub(crate) async fn set_policy(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let actor = req_str(&params, "actor")?;
    let tool = req_str(&params, "tool")?;
    let decision = req_str(&params, "decision")?;
    one_of(&decision, DECISIONS, "decision")?;
    let note = opt_str(&params, "note")?;
    let ns = token.namespace().as_str().to_string();
    let replaces = opt_str(&params, "replaces")?;
    let row = policy::upsert_policy(
        rt,
        &ns,
        policy::PolicyWrite {
            actor: &actor,
            tool: &tool,
            decision: &decision,
            note: note.as_deref(),
            replaces: replaces.as_deref(),
            author: &actor_label(token),
        },
    )
    .await?;
    Ok(json!({ "ok": true, "policy": row.to_json() }))
}

pub(crate) async fn delete_policy(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let actor = req_str(&params, "actor")?;
    let tool = req_str(&params, "tool")?;
    let row = policy::delete_policy(
        rt,
        token.namespace().as_str(),
        &actor,
        &tool,
        &actor_label(token),
    )
    .await?;
    Ok(json!({"ok": true, "policy": row.to_json()}))
}

pub(crate) async fn policies(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    let actor = opt_str(&params, "actor")?;
    let policy_id = opt_str(&params, "policy_id")?;
    let limit = opt_u32(&params, "limit", 100, 1000)?;
    let ns = token.namespace().as_str().to_string();
    let after = match params.get("after") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(raw.trim().to_string()),
        Some(_) => {
            return Err(RuntimeError::InvalidInput(
                "after must be the policy id returned as next_after, or an empty string to start"
                    .into(),
            ));
        }
    };
    if let Some(after) = after {
        if policy_id.is_some() {
            return Err(RuntimeError::InvalidInput(
                "after pages the listing and policy_id reads one row; pass one of them".into(),
            ));
        }
        let after = (!after.is_empty()).then_some(after);
        let (rows, next_after) =
            policy::list_policies_after(rt, &ns, actor.as_deref(), after.as_deref(), limit).await?;
        return Ok(json!({
            "ok": true,
            "count": rows.len(),
            "limit": limit,
            "policies": rows.iter().map(|p| p.to_json()).collect::<Vec<_>>(),
            "next_after": next_after,
        }));
    }
    let rows =
        policy::list_policies(rt, &ns, actor.as_deref(), policy_id.as_deref(), limit).await?;
    Ok(json!({
        "ok": true,
        "count": rows.len(),
        "policies": rows.iter().map(|p| p.to_json()).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
#[path = "parameter_helpers_tests.rs"]
mod parameter_helpers_tests;

#[cfg(test)]
#[path = "call_tests.rs"]
mod call_tests;
#[cfg(test)]
#[path = "claim_tests.rs"]
mod claim_tests;
#[cfg(test)]
#[path = "decision_receipt_tests.rs"]
mod decision_receipt_tests;
#[cfg(test)]
#[path = "resume_tests.rs"]
mod resume_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use khive_runtime::GuardedWriteFailure;

    #[test]
    fn missing_endpoint_refusal_is_not_a_duplicate_implements_edge() {
        let missing = RuntimeError::GuardedWriteFailed(GuardedWriteFailure {
            entry_index: None,
            missing_source: None,
            missing_target: Some(Uuid::new_v4()),
        });
        assert!(missing.to_string().contains("exist"));
        assert!(!is_duplicate_implements_error(&missing));

        let duplicate = RuntimeError::Storage(StorageError::AlreadyExists {
            capability: StorageCapability::Graph,
            resource: "edge",
            key: "same implements triple".into(),
        });
        assert!(is_duplicate_implements_error(&duplicate));
        let unrelated = RuntimeError::Storage(StorageError::AlreadyExists {
            capability: StorageCapability::Entities,
            resource: "entity",
            key: "unrelated".into(),
        });
        assert!(!is_duplicate_implements_error(&unrelated));
    }
}
