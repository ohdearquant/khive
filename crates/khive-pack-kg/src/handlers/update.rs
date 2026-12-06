//! `update` and `delete` verb handlers.

use serde_json::Value;
use uuid::Uuid;

use khive_runtime::{
    EdgePatch, EntityAliasChange, EntityPatch, NamespaceToken, RuntimeError, VerbRegistry,
};

use khive_storage::Entity;
use khive_types::pack::pack_registry_tag;
use khive_types::KhiveError;

use super::common::{
    description_patch, deser, ensure_entity_subtype, immutable_event_error,
    normalize_entity_timestamps, pack_private_record_error, parse_relation, remap_note_status,
    resolve_kind_spec, resolve_uuid_unfiltered, resolve_uuid_unfiltered_including_deleted,
    string_value, to_json, validate_entity_type, DeleteParams, KindSpec, RestoreParams,
    UpdateParams,
};
use crate::KgPack;

/// Refuse a write to a row a pack owns through its own registry.
///
/// The row's fields are policy inputs, not metadata: the tool registry's
/// `source` names the binary a granted name resolves to, and `side_effect` is
/// read at run time and handed to the policy decision. The check reads the
/// row's CURRENT tags, so a patch that would strip the tag first is refused by
/// the same rule rather than becoming the way around it.
pub(super) fn refuse_pack_registry_row(entity: &Entity, verb: &str) -> Result<(), RuntimeError> {
    let Some(tag) = entity.tags.iter().find_map(|tag| pack_registry_tag(tag)) else {
        return Ok(());
    };
    Err(RuntimeError::InvalidInput(format!(
        "{verb} refuses {}: it is a registry row tagged {tag:?}, whose fields are policy inputs; \
         the owning pack's own verbs are its only writer, and changing what a registered name \
         means requires registering a new name",
        entity.id
    )))
}

// Field applicability guard, authoritative field sets per substrate — see
// docs/api/note-crud-fields.md#reject_inapplicable_fields-handlersupdaters. MUST be updated
// whenever UpdateParams or a patch struct changes.
fn reject_inapplicable_fields(spec: &KindSpec, p: &UpdateParams) -> Result<(), RuntimeError> {
    if matches!(spec, KindSpec::Edge) && p.expected_version.is_some() {
        return Err(RuntimeError::InvalidInput(
            "expected_version applies only to entities and notes".into(),
        ));
    }
    if !matches!(spec, KindSpec::Note { .. }) && (p.fence.is_some() || p.embed.is_some()) {
        return Err(RuntimeError::InvalidInput(
            "fence and embed apply only to notes".into(),
        ));
    }
    let (bad_field, valid): (Option<&str>, &str) = match spec {
        KindSpec::Entity { .. } => {
            let bad = if p.content.is_some() {
                Some("content")
            } else if p.salience.is_some() {
                Some("salience")
            } else if p.decay_factor.is_some() {
                Some("decay_factor")
            } else if p.relation.is_some() {
                Some("relation")
            } else if p.weight.is_some() {
                Some("weight")
            } else {
                None
            };
            (
                bad,
                "name, description, tags, properties, entity_type, add_aliases, remove_aliases, keep_old_name",
            )
        }
        KindSpec::Note { .. } => {
            let bad = if p.description.is_some() {
                Some("description")
            } else if p.add_aliases.is_some() {
                Some("add_aliases")
            } else if p.remove_aliases.is_some() {
                Some("remove_aliases")
            } else if p.keep_old_name.is_some() {
                Some("keep_old_name")
            } else if p.relation.is_some() {
                Some("relation")
            } else if p.weight.is_some() {
                Some("weight")
            } else if p.entity_type.is_some() {
                Some("entity_type")
            } else {
                None
            };
            (
                bad,
                "name, content, salience, decay_factor, properties, tags",
            )
        }
        KindSpec::Edge => {
            let bad = if p.name.is_some() {
                Some("name")
            } else if p.description.is_some() {
                Some("description")
            } else if p.content.is_some() {
                Some("content")
            } else if p.tags.is_some() {
                Some("tags")
            } else if p.add_aliases.is_some() {
                Some("add_aliases")
            } else if p.remove_aliases.is_some() {
                Some("remove_aliases")
            } else if p.keep_old_name.is_some() {
                Some("keep_old_name")
            } else if p.salience.is_some() {
                Some("salience")
            } else if p.decay_factor.is_some() {
                Some("decay_factor")
            } else if p.entity_type.is_some() {
                Some("entity_type")
            } else {
                None
            };
            (bad, "relation, weight, properties")
        }
        // Event/Proposal are rejected by the match arms below; no field check needed.
        KindSpec::Event | KindSpec::Proposal => return Ok(()),
    };
    if let Some(field) = bad_field {
        let substrate = match spec {
            KindSpec::Entity { .. } => "an entity",
            KindSpec::Note { .. } => "a note",
            KindSpec::Edge => "an edge",
            _ => unreachable!(),
        };
        return Err(RuntimeError::InvalidInput(format!(
            "field '{field}' is not valid for {substrate}; valid fields: {valid}"
        )));
    }
    Ok(())
}

impl KgPack {
    pub(crate) async fn infer_kind_from_uuid(
        &self,
        token: &NamespaceToken,
        id: Uuid,
        id_str: &str,
    ) -> Result<KindSpec, RuntimeError> {
        use khive_runtime::Resolved;
        // PR-A1: by-ID substrate inference must NOT gate on caller namespace.
        // UUID v4 is globally unique — resolve without visible-set or primary-ns check.
        match self.runtime.resolve_by_id(token, id).await? {
            Some(Resolved::Entity(_)) => Ok(KindSpec::Entity {
                specific: None,
                entity_type: None,
            }),
            Some(Resolved::Note(_)) => Ok(KindSpec::Note { specific: None }),
            _ => {
                if self.runtime.get_edge(token, id).await?.is_some() {
                    Ok(KindSpec::Edge)
                } else {
                    Err(RuntimeError::NotFound(id_str.to_string()))
                }
            }
        }
    }

    async fn infer_kind_from_uuid_including_deleted(
        &self,
        token: &NamespaceToken,
        id: Uuid,
        id_str: &str,
    ) -> Result<KindSpec, RuntimeError> {
        use khive_runtime::Resolved;
        // PR-A1: hard-delete path must also locate foreign records.
        match self
            .runtime
            .resolve_by_id_including_deleted(token, id)
            .await?
        {
            Some(Resolved::Entity(_)) => Ok(KindSpec::Entity {
                specific: None,
                entity_type: None,
            }),
            Some(Resolved::Note(_)) => Ok(KindSpec::Note { specific: None }),
            _ => {
                if self
                    .runtime
                    .get_edge_including_deleted(token, id)
                    .await?
                    .is_some()
                {
                    Ok(KindSpec::Edge)
                } else {
                    Err(RuntimeError::NotFound(id_str.to_string()))
                }
            }
        }
    }

    /// `update` and `delete` with `kind` and `key` in place of `id` (ADR-221
    /// section 1). The live entity holding the key in the caller's primary
    /// namespace becomes the target, and the gate judges the call again by
    /// that id, as a keyed `get` is judged. A deleted entity holds no key, so
    /// a tombstone is reached by id only.
    async fn target_entity_key(
        &self,
        token: &NamespaceToken,
        verb: &str,
        params: &mut Value,
        registry: &VerbRegistry,
    ) -> Result<(), RuntimeError> {
        let Some(args) = params.as_object_mut() else {
            return Ok(());
        };
        let Some(key) = args.remove("key") else {
            return Ok(());
        };
        if args.contains_key("id") {
            return Err(RuntimeError::InvalidInput(
                "id and key are mutually exclusive".into(),
            ));
        }
        let Value::String(key) = key else {
            return Err(RuntimeError::InvalidInput("key must be a string".into()));
        };
        let needs_kind = || {
            RuntimeError::InvalidInput(format!(
                "{verb} by key needs kind set to the base entity kind the key is scoped to"
            ))
        };
        let Some(Value::String(kind)) = args.get("kind") else {
            return Err(needs_kind());
        };
        let KindSpec::Entity {
            specific: Some(kind),
            entity_type: None,
        } = resolve_kind_spec(kind, registry)?
        else {
            return Err(needs_kind());
        };
        let entity = self
            .runtime
            .get_entity_by_key(token, &kind, &key)
            .await?
            .ok_or_else(|| RuntimeError::from(KhiveError::not_found("entity key", &key)))?;
        args.insert("id".into(), Value::String(entity.id.to_string()));
        registry
            .authorize_effective_kg_read(token, verb, params.clone(), entity.id)
            .await
    }

    pub(crate) async fn handle_update(
        &self,
        token: &NamespaceToken,
        mut params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        self.target_entity_key(token, "update", &mut params, registry)
            .await?;
        let p: UpdateParams = deser(params.clone())?;
        super::common::require_object_param(p.properties.as_ref(), "properties")?;
        // ADR-221 section 2: every alias is validated and secret-gated before
        // the target is read.
        let aliases = EntityAliasChange::update(
            p.add_aliases.as_deref().unwrap_or_default(),
            p.remove_aliases.as_deref().unwrap_or_default(),
        )?
        .keeping_old_name(p.keep_old_name.unwrap_or(true));
        if p.entity_kind.is_some() {
            return Err(RuntimeError::InvalidInput(
                "entity_kind is immutable; to change kind, delete then re-create the entity, or use merge() if this is a deduplication correction".into(),
            ));
        }
        let explicit_spec: Option<KindSpec> = if let Some(k) = p.kind.as_deref() {
            Some(resolve_kind_spec(k, registry)?)
        } else {
            None
        };
        // By-ID resolution (including the hex-prefix form) is namespace-agnostic
        // (ADR-007 Rev 6 / #391 §3) — the Gate is the authz seam, not this lookup.
        let id = resolve_uuid_unfiltered(&p.id, &self.runtime, token).await?;
        let spec: KindSpec = match explicit_spec {
            Some(s) => s,
            None => match self.infer_kind_from_uuid(token, id, &p.id).await {
                Ok(s) => s,
                Err(RuntimeError::NotFound(_)) => {
                    // Check if a pack resolver claims this UUID; if so, update is deferred.
                    for (pack_name, resolver) in registry.resolvers() {
                        if resolver.resolve_by_id(id).await?.is_some() {
                            return Err(pack_private_record_error(
                                "update of pack-private records is not yet supported",
                                pack_name,
                                resolver.as_ref(),
                            ));
                        }
                    }
                    return Err(RuntimeError::NotFound(p.id.clone()));
                }
                Err(e) => return Err(e),
            },
        };

        reject_inapplicable_fields(&spec, &p)?;

        match spec {
            KindSpec::Entity {
                specific,
                entity_type: required_entity_type,
            } => {
                let entity = self.runtime.get_entity(token, id).await?;
                refuse_pack_registry_row(&entity, "update")?;
                if let Some(tag) = p
                    .tags
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find_map(|tag| pack_registry_tag(tag))
                {
                    return Err(RuntimeError::InvalidInput(format!(
                        "update refuses registry tag {tag:?}: registry rows are written only by the owning pack"
                    )));
                }
                if let Some(k) = specific.as_ref() {
                    if entity.kind != *k {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind mismatch: {} exists with kind '{}', not '{}'",
                            p.id, entity.kind, k
                        )));
                    }
                }
                ensure_entity_subtype(
                    id,
                    entity.entity_type.as_deref(),
                    required_entity_type.as_deref(),
                )?;
                // ADR-014 tri-state: `Some(None)` is an explicit clear and
                // bypasses the vocabulary check (runtime applies it);
                // `Some(Some(raw))` validates + normalizes; `None` unchanged.
                let entity_type = match &p.entity_type {
                    Some(None) => Some(None),
                    Some(Some(raw)) => Some(validate_entity_type(
                        &entity.kind,
                        Some(raw.as_str()),
                        registry,
                    )?),
                    None => None,
                };
                if let Some(expected) = required_entity_type.as_deref() {
                    if entity_type
                        .as_ref()
                        .is_some_and(|value| value.as_deref() != Some(expected))
                    {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind={expected:?} contradicts the requested entity_type update"
                        )));
                    }
                }
                let patch = EntityPatch {
                    name: string_value(p.name, "name")?,
                    description: description_patch(p.description)?,
                    properties: p.properties,
                    tags: p.tags,
                    entity_type,
                };
                let (entity, report) = self
                    .runtime
                    .update_entity_with_aliases_and_index_report(
                        token,
                        id,
                        patch,
                        &aliases,
                        p.expected_version,
                    )
                    .await?;
                let mut response = normalize_entity_timestamps(to_json(&entity)?);
                super::create::add_aliases_not_stored(
                    &mut response,
                    report.aliases.not_stored.clone(),
                );
                if !report.aliases.not_removed.is_empty() {
                    response["aliases_not_removed"] = to_json(&report.aliases.not_removed)?;
                }
                super::create::add_embedding_truncation_warning(
                    &mut response,
                    report.embedding.any_truncated(),
                );
                response["indexing"] = to_json(&report.indexing)?;
                if !report.post_commit_degradations.is_empty() {
                    response["post_commit_degradations"] =
                        to_json(&report.post_commit_degradations)?;
                }
                Ok(response)
            }
            KindSpec::Edge => {
                let relation = p.relation.as_deref().map(parse_relation).transpose()?;
                let patch = EdgePatch {
                    relation,
                    weight: p.weight,
                    properties: p.properties,
                };
                to_json(&self.runtime.update_edge(token, id, patch).await?)
            }
            KindSpec::Note { specific } => {
                let note = self
                    .runtime
                    .notes_async(token)
                    .await?
                    .get_note(id)
                    .await
                    .map_err(RuntimeError::Storage)?;
                let Some(note) = note else {
                    return Err(RuntimeError::NotFound(format!("note {}", p.id)));
                };
                if let Some(kind) = specific.as_ref() {
                    if note.kind != *kind {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind mismatch: {} exists with kind '{}', not '{}'",
                            p.id, note.kind, kind
                        )));
                    }
                }
                if note.kind == "scheduled_event" {
                    return Err(RuntimeError::InvalidInput(
                        "scheduled_event notes are not editable via `update` — their creator \
                         identity and action payload are a trust boundary for replay dispatch; \
                         use `schedule.cancel` to remove a pending one"
                            .into(),
                    ));
                }
                let update_policy = registry
                    .prepare_note_update_policy(&self.runtime, token, &note, &mut params)
                    .await?;
                let p: UpdateParams = deser(params.clone())?;
                super::common::require_object_param(p.properties.as_ref(), "properties")?;
                // The shared plan consumes an exact UUID; retain canonical
                // dispatch's earlier name/short-ID resolution.
                params["id"] = serde_json::json!(id);
                let original_version = note.version;
                let (note, report) = self
                    .runtime
                    .update_note_from_snapshot_with_kind_effects(
                        token,
                        note,
                        &params,
                        update_policy,
                        registry,
                    )
                    .await?;
                let mut response = remap_note_status(normalize_entity_timestamps(to_json(&note)?));
                if note.version == original_version {
                    response["unchanged"] = serde_json::json!(true);
                }
                super::create::add_embedding_truncation_warning(
                    &mut response,
                    report.any_truncated(),
                );
                Ok(response)
            }
            KindSpec::Event => Err(immutable_event_error()),
            KindSpec::Proposal => Err(RuntimeError::InvalidInput(
                "proposal events are immutable — use `withdraw` to rescind a proposal".into(),
            )),
        }
    }

    pub(crate) async fn handle_delete(
        &self,
        token: &NamespaceToken,
        mut params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        self.target_entity_key(token, "delete", &mut params, registry)
            .await?;
        let p: DeleteParams = deser(params)?;
        let hard = p.hard.unwrap_or(false);
        let explicit_spec: Option<KindSpec> = if let Some(k) = p.kind.as_deref() {
            Some(resolve_kind_spec(k, registry)?)
        } else {
            None
        };
        // By-ID resolution (including the hex-prefix form) is namespace-agnostic
        // (ADR-007 Rev 6 / #391 §3) — the Gate is the authz seam, not this lookup.
        let id = if let Ok(id) = Uuid::parse_str(&p.id) {
            id
        } else if p.id.len() >= 8 && p.id.chars().all(|c| c.is_ascii_hexdigit()) {
            registry
                .resolve_kg_read_prefix(&self.runtime, token, &p.id, hard)
                .await?
                .ok_or_else(|| RuntimeError::NotFound(p.id.clone()))?
        } else if hard {
            resolve_uuid_unfiltered_including_deleted(&p.id, &self.runtime, token).await?
        } else {
            resolve_uuid_unfiltered(&p.id, &self.runtime, token).await?
        };
        let owner = registry
            .resolve_entity_delete_runtime(&self.runtime, token, id)
            .await?;
        let target = KgPack::new(owner.unwrap_or_else(|| self.runtime.clone()));
        let spec: Option<KindSpec> = match explicit_spec {
            Some(s) => Some(s),
            None => {
                let infer_result = if hard {
                    target
                        .infer_kind_from_uuid_including_deleted(token, id, &p.id)
                        .await
                } else {
                    target.infer_kind_from_uuid(token, id, &p.id).await
                };
                match infer_result {
                    Ok(s) => Some(s),
                    Err(RuntimeError::NotFound(_)) => {
                        // Second-chance: probe pack resolvers for pack-private records.
                        for (_pack_name, resolver) in registry.resolvers() {
                            let maybe = if hard {
                                resolver.resolve_by_id_including_deleted(id).await?
                            } else {
                                resolver.resolve_by_id(id).await?
                            };
                            if maybe.is_some() {
                                return resolver.delete_by_id(id, hard).await;
                            }
                        }
                        if hard
                            && registry
                                .cleanup_deleted_entity_attachments(&target.runtime, token, id)
                                .await?
                        {
                            // The row is already absent, so this retry only
                            // reports the attachment cleanup it performed.
                            return Ok(serde_json::json!({
                                "deleted": false, "id": id.to_string(), "kind": "entity",
                                "attachment_cleanup": true,
                            }));
                        }
                        return Err(RuntimeError::NotFound(p.id.clone()));
                    }
                    Err(e) => return Err(e),
                }
            }
        };

        // Unwrap is safe: None branch above always returns early.
        let spec = spec.unwrap();

        match spec {
            KindSpec::Entity {
                specific,
                entity_type,
            } => {
                // Read the row before deciding: a registry row is refused here
                // whether or not the caller named a kind, so the guard cannot
                // be stepped around by omitting one.
                let entity = if hard {
                    match target
                        .runtime
                        .get_entity_including_deleted(token, id)
                        .await?
                    {
                        Some(entity) => entity,
                        None => {
                            // Keep `deleted` false: this call only removes
                            // attachments left after the entity row is gone.
                            if registry
                                .cleanup_deleted_entity_attachments(&target.runtime, token, id)
                                .await?
                            {
                                return Ok(serde_json::json!({
                                    "deleted": false, "id": id.to_string(), "kind": "entity",
                                    "attachment_cleanup": true,
                                }));
                            }
                            return Err(RuntimeError::NotFound(format!("entity {}", p.id)));
                        }
                    }
                } else {
                    target.runtime.get_entity(token, id).await?
                };
                refuse_pack_registry_row(&entity, "delete")?;
                if let Some(ref expected) = specific {
                    if entity.kind != *expected {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind mismatch: {} exists with kind '{}', not '{}'",
                            p.id, entity.kind, expected
                        )));
                    }
                }
                ensure_entity_subtype(id, entity.entity_type.as_deref(), entity_type.as_deref())?;
                // Report the kind the row carries, not the one the caller typed. The row
                // was read a few lines up to enforce the mismatch guard, so this costs
                // nothing, and a caller who deleted by a bare id or a hex prefix learns
                // what it actually removed.
                let resolved_kind = entity.kind.clone();
                let (deleted, degradations) = target
                    .runtime
                    .delete_entity_with_post_commit_report(token, id, hard)
                    .await?;
                if !deleted {
                    return Err(RuntimeError::NotFound(format!("entity {}", p.id)));
                }
                let core = target.runtime.core();
                if hard && target.runtime.backend_id() != core.backend_id() {
                    registry
                        .cleanup_deleted_entity_attachments(&target.runtime, token, id)
                        .await?;
                }
                let mut response = to_json(
                    &serde_json::json!({ "deleted": deleted, "id": id.to_string(), "kind": resolved_kind }),
                )?;
                if !degradations.is_empty() {
                    response["post_commit_degradations"] = serde_json::json!(degradations);
                }
                Ok(response)
            }
            KindSpec::Note { specific } => {
                // Read the row whether or not the caller named a kind. It used to be read
                // only to enforce the mismatch guard, which meant the response could
                // report a kind only when the caller had already supplied one.
                let label = specific.as_deref().unwrap_or("note");
                let note = if hard {
                    target
                        .runtime
                        .get_note_including_deleted(token, id)
                        .await?
                        .ok_or_else(|| RuntimeError::NotFound(format!("{} {}", label, p.id)))?
                } else {
                    target
                        .runtime
                        .notes_async(token)
                        .await?
                        .get_note(id)
                        .await
                        .map_err(RuntimeError::Storage)?
                        .ok_or_else(|| RuntimeError::NotFound(format!("{} {}", label, p.id)))?
                };
                if let Some(ref expected) = specific {
                    if note.kind != *expected {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind mismatch: {} exists with kind '{}', not '{}'",
                            p.id, note.kind, expected
                        )));
                    }
                }
                registry
                    .validate_note_delete_hook(&target.runtime, token, &note, hard)
                    .await?;
                let resolved_kind = note.kind.clone();
                let (deleted, degradations) = target
                    .runtime
                    .delete_note_with_post_commit_report(token, id, hard)
                    .await?;
                if !deleted {
                    return Err(RuntimeError::NotFound(format!("note {}", p.id)));
                }
                let mut response = to_json(
                    &serde_json::json!({ "deleted": deleted, "id": id.to_string(), "kind": resolved_kind }),
                )?;
                if !degradations.is_empty() {
                    response["post_commit_degradations"] = serde_json::json!(degradations);
                }
                Ok(response)
            }
            KindSpec::Edge => {
                let deleted = target.runtime.delete_edge(token, id, hard).await?;
                to_json(
                    &serde_json::json!({ "deleted": deleted, "id": id.to_string(), "kind": "edge" }),
                )
            }
            KindSpec::Event => Err(immutable_event_error()),
            KindSpec::Proposal => Err(RuntimeError::InvalidInput(
                "proposal events are immutable — use `withdraw` to rescind a proposal".into(),
            )),
        }
    }

    pub(crate) async fn handle_restore(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        let p: RestoreParams = deser(params)?;
        let explicit_spec = p
            .kind
            .as_deref()
            .map(|kind| resolve_kind_spec(kind, registry))
            .transpose()?;
        let id = resolve_uuid_unfiltered_including_deleted(&p.id, &self.runtime, token).await?;
        let spec = match explicit_spec {
            Some(spec) => spec,
            None => {
                self.infer_kind_from_uuid_including_deleted(token, id, &p.id)
                    .await?
            }
        };

        match spec {
            KindSpec::Entity {
                specific,
                entity_type,
            } => {
                let existing = self
                    .runtime
                    .get_entity_including_deleted(token, id)
                    .await?
                    .ok_or_else(|| RuntimeError::NotFound(p.id.clone()))?;
                // Ownership before the kind hint: the by-id read has no
                // namespace term, so comparing a hint first would disclose a
                // foreign tombstone's kind. A foreign row gets the same answer
                // the hint-less path gives it.
                if existing.namespace != token.namespace().as_str() {
                    return Err(foreign_restore_target(&p.id));
                }
                refuse_pack_registry_row(&existing, "restore")?;
                if let Some(expected) = specific.as_ref() {
                    if existing.kind != *expected {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind mismatch: {} exists with kind '{}', not '{}'",
                            p.id, existing.kind, expected
                        )));
                    }
                }
                ensure_entity_subtype(id, existing.entity_type.as_deref(), entity_type.as_deref())?;
                // A taken key names its holder only where the caller may
                // list that kind, as a keyed create's key_conflict does.
                let disclose = |kind: &str| registry.allows_entity_key_disclosure(token, kind);
                let Some((entity, restored)) = self
                    .runtime
                    .restore_entity_with_key_disclosure(token, id, &disclose)
                    .await?
                else {
                    return Err(foreign_restore_target(&p.id));
                };
                let mut response = normalize_entity_timestamps(to_json(&entity)?);
                response["restored"] = serde_json::json!(restored);
                Ok(response)
            }
            KindSpec::Note { specific } => {
                let existing = self
                    .runtime
                    .get_note_including_deleted(token, id)
                    .await?
                    .ok_or_else(|| RuntimeError::NotFound(p.id.clone()))?;
                if existing.namespace != token.namespace().as_str() {
                    return Err(foreign_restore_target(&p.id));
                }
                if let Some(expected) = specific.as_ref() {
                    if existing.kind != *expected {
                        return Err(RuntimeError::InvalidInput(format!(
                            "kind mismatch: {} exists with kind '{}', not '{}'",
                            p.id, existing.kind, expected
                        )));
                    }
                }
                let Some((note, restored)) = self.runtime.restore_note(token, id).await? else {
                    return Err(foreign_restore_target(&p.id));
                };
                let mut response = remap_note_status(normalize_entity_timestamps(to_json(&note)?));
                response["restored"] = serde_json::json!(restored);
                Ok(response)
            }
            KindSpec::Edge => {
                let existing = self
                    .runtime
                    .get_edge_including_deleted(token, id)
                    .await?
                    .ok_or_else(|| RuntimeError::NotFound(p.id.clone()))?;
                let Some((edge, restored)) = self.runtime.restore_edge(token, id).await? else {
                    return Err(foreign_restore_target(&p.id));
                };
                let mut response = to_json(&edge)?;
                response["kind"] = serde_json::json!("edge");
                response["restored"] = serde_json::json!(restored);
                if existing.deleted_at.is_some() && restored {
                    response["deleted_at"] = Value::Null;
                }
                Ok(response)
            }
            KindSpec::Event => Err(immutable_event_error()),
            KindSpec::Proposal => Err(RuntimeError::InvalidInput(
                "proposal events are immutable — restore is not supported".into(),
            )),
        }
    }
}

/// The one answer a restore gives for an id that is not a tombstone the
/// caller owns: absent, live elsewhere, or a foreign tombstone all read the
/// same, so the kind hint cannot be used as an existence or kind oracle.
fn foreign_restore_target(id: &str) -> RuntimeError {
    RuntimeError::NotFound(format!(
        "restore requires a tombstone in the caller's namespace: {id}"
    ))
}

#[cfg(test)]
#[path = "update_pending_index_tests.rs"]
mod pending_index_tests;
