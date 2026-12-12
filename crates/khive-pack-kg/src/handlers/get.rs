//! `get` verb handler.

use std::str::FromStr;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;
use uuid::Uuid;

use khive_runtime::presentation::{project_row_fields, validate_projection_fields};
use khive_runtime::{
    hex_prefix_to_uuid_pattern, KhiveRuntime, MailboxView, NamespaceToken, Resolved, RuntimeError,
    VerbRegistry,
};
use khive_storage::event::Event;
use khive_storage::types::{SqlRow, SqlStatement, SqlValue};
use khive_types::{EventKind, KhiveError};

use super::common::{
    deser, flatten_get_result, normalize_entity_timestamps, normalize_event_timestamps,
    parse_event_kind, parse_event_outcome, parse_event_substrate, parse_note_content,
    remap_note_status, resolve_uuid_unfiltered, resolve_uuid_unfiltered_including_deleted, to_json,
    GetParams,
};
use super::redirect::{followed_entity, reject_live_redirect};
use crate::sql::sql;
use crate::KgPack;

const ENTITY_FIELDS: &[&str] = &[
    "id",
    "kind",
    "namespace",
    "created_at",
    "updated_at",
    "deleted_at",
    "name",
    "properties",
    "tags",
    "version",
    "attachments",
    "entity_type",
    "description",
    "merged_into",
    "merge_event_id",
    "content_ref",
    "aliases",
    "redirected_from",
];
const NOTE_FIELDS: &[&str] = &[
    "id",
    "kind",
    "namespace",
    "created_at",
    "updated_at",
    "deleted_at",
    "name",
    "properties",
    "tags",
    "version",
    "attachments",
    "content",
    "display_name",
    "status",
    "lifecycle",
    "salience",
    "decay_factor",
    "expires_at",
    "key",
];
const EDGE_FIELDS: &[&str] = &[
    "id",
    "kind",
    "namespace",
    "created_at",
    "updated_at",
    "deleted_at",
    "source_id",
    "target_id",
    "relation",
    "weight",
    "metadata",
    "target_backend",
    "annotations",
];

impl GetParams {
    fn prepare_projection(&mut self) -> Result<(), RuntimeError> {
        let Some(fields) = self.fields.as_mut() else {
            return Ok(());
        };
        if self.parse_content || !self.hydrate.is_empty() {
            return Err(RuntimeError::InvalidInput(
                "get: fields excludes parse_content=true and nonempty hydrate".into(),
            ));
        }
        if fields.is_empty() || fields.iter().collect::<HashSet<_>>().len() != fields.len() {
            return Err(RuntimeError::InvalidInput(
                "get: fields must be a nonempty list of unique names".into(),
            ));
        }
        for required in ["id", "kind"] {
            if !fields.iter().any(|field| field == required) {
                fields.push(required.into());
            }
        }
        Ok(())
    }

    // The resolver selects the allowlist. Never infer it from a caller-controlled
    // kind or project a row before applying the normal visibility checks.
    fn project(&self, record: Value, allowed: &[&str]) -> Result<Value, RuntimeError> {
        let Some(fields) = self.fields.as_deref() else {
            return Ok(record);
        };
        if allowed.is_empty() {
            return Err(RuntimeError::InvalidInput(
                "get: fields is supported only for entities, notes and edges".into(),
            ));
        }
        validate_projection_fields("get", Some(fields), allowed)?;
        Ok(project_row_fields(record, Some(fields), &[]))
    }
}

fn reject_nonrecord_hydration(roles: &[String]) -> Result<(), RuntimeError> {
    if let Some(role) = roles.first() {
        return Err(RuntimeError::InvalidInput(format!(
            "unknown attachment role {role:?}: attachments require an entity or note"
        )));
    }
    Ok(())
}

impl KgPack {
    /// `get(kind=<entity kind>, key=...)`: the live entity holding the key
    /// in the caller's primary namespace (ADR-221 section 1).
    #[allow(clippy::too_many_arguments)]
    async fn get_entity_by_key(
        &self,
        graph_token: &NamespaceToken,
        registry: &VerbRegistry,
        params: &Value,
        p: &GetParams,
        key: &str,
        specific: Option<String>,
        entity_type: Option<String>,
    ) -> Result<Value, RuntimeError> {
        if p.note_kind.is_some() {
            return Err(RuntimeError::InvalidInput(
                "note_kind applies only to a note key lookup".into(),
            ));
        }
        if entity_type.is_some() {
            return Err(RuntimeError::InvalidInput(
                "an entity key is scoped to its base kind, not its entity_type: pass the base kind"
                    .into(),
            ));
        }
        let Some(kind) = specific else {
            return Err(RuntimeError::InvalidInput(
                "an entity key lookup needs a specific entity kind".into(),
            ));
        };
        let entity = self
            .runtime
            .get_entity_by_key(graph_token, &kind, key)
            .await?
            .ok_or_else(|| RuntimeError::from(KhiveError::not_found("entity key", key)))?;
        // The request named a key; the gate judges the read by the id it
        // resolved to, as a redirected read is judged by its target.
        let mut effective_args = params.clone();
        if let Some(args) = effective_args.as_object_mut() {
            args.remove("key");
            args.remove("kind");
            args.insert("id".into(), Value::String(entity.id.to_string()));
        }
        registry
            .authorize_effective_kg_read(graph_token, "get", effective_args, entity.id)
            .await?;
        let record = flatten_get_result("entity", normalize_entity_timestamps(to_json(&entity)?))?;
        p.project(
            self.get_with_attachments(entity.id, record, &p.hydrate)
                .await?,
            ENTITY_FIELDS,
        )
    }

    pub(crate) async fn handle_get(
        &self,
        token: &NamespaceToken,
        graph_token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<Value, RuntimeError> {
        let mut p: GetParams = deser(params.clone())?;
        p.prepare_projection()?;
        let mailbox = self
            .runtime
            .authorize_mailbox_view(token, "get", None, &params)?;
        if let Some(key) = &p.key {
            if p.id.is_some() || p.include_deleted == Some(true) {
                return Err(RuntimeError::InvalidInput(
                    "key lookup excludes id and include_deleted=true".into(),
                ));
            }
            let specific = match p.kind.as_deref() {
                None => None,
                Some(kind) => match super::common::resolve_kind_spec(kind, registry)? {
                    super::common::KindSpec::Note { specific } => specific,
                    super::common::KindSpec::Entity {
                        specific,
                        entity_type,
                    } => {
                        return self
                            .get_entity_by_key(
                                graph_token,
                                registry,
                                &params,
                                &p,
                                key,
                                specific,
                                entity_type,
                            )
                            .await;
                    }
                    _ => {
                        return Err(RuntimeError::InvalidInput(
                            "key lookup applies only to notes and entities".into(),
                        ))
                    }
                },
            };
            let kind = super::common::reconcile_specific(
                specific,
                p.note_kind.as_deref(),
                |kind| super::common::canonical_note_kind(kind, registry),
                "note_kind",
            )?;
            let note = self
                .runtime
                .get_note_by_key_in_scope(
                    token,
                    key,
                    kind.as_deref(),
                    false,
                    Some(&mailbox.note_scope(token)),
                )
                .await?;
            let record = flatten_get_result(
                "note",
                parse_note_content(
                    remap_note_status(normalize_entity_timestamps(to_json(&note)?)),
                    p.parse_content,
                )?,
            )?;
            return p.project(
                self.get_with_attachments(note.id, record, &p.hydrate)
                    .await?,
                NOTE_FIELDS,
            );
        }
        if p.kind.is_some() || p.note_kind.is_some() {
            return Err(RuntimeError::InvalidInput(
                "kind and note_kind require key lookup".into(),
            ));
        }
        let id_ref = p.id.as_deref().ok_or_else(|| {
            RuntimeError::InvalidInput("get requires exactly one of id or key".into())
        })?;

        // By-ID resolution (including the hex-prefix form) is namespace-agnostic
        // (ADR-007 Rev 6 / #391 §3) — the Gate is the authz seam, not this lookup.
        // Live rows resolve first so ambiguity semantics are unchanged; the
        // including-deleted fallback lets a short prefix reach soft-deleted
        // rows, including merge tombstones that carry a redirect.
        let resolved_id = if let Ok(id) = Uuid::parse_str(id_ref) {
            Some(id)
        } else if id_ref.len() >= 8 && id_ref.chars().all(|c| c.is_ascii_hexdigit()) {
            match resolve_get_prefix(&self.runtime, registry, token, &mailbox, id_ref, false)
                .await?
            {
                Some(id) => Some(id),
                None => {
                    resolve_get_prefix(&self.runtime, registry, token, &mailbox, id_ref, true)
                        .await?
                }
            }
        } else {
            resolve_id_through_arms(id_ref, &self.runtime, graph_token, token).await?
        };
        let id = match resolved_id {
            Some(id) => id,
            None => {
                if let Some(payload_val) = self.try_get_proposal_payload(token, id_ref).await? {
                    reject_nonrecord_hydration(&p.hydrate)?;
                    return p.project(payload_val, &[]);
                }
                return Err(RuntimeError::NotFound(id_ref.to_string()));
            }
        };

        let include_deleted = p.include_deleted.unwrap_or(false);

        // Search fan-out can return a KG record from another configured pack
        // backend. Resolve only this read across that inventory; the runtime's
        // local mutation APIs and pack-private resolver arms stay unchanged.
        let live = registry
            .resolve_kg_read_by_id(&self.runtime, token, id, false)
            .await?;
        let resolved = if live.is_none() && include_deleted {
            registry
                .resolve_kg_read_by_id(&self.runtime, token, id, true)
                .await?
                .filter(|record| match record {
                    Resolved::Entity(entity) => {
                        entity.namespace == graph_token.namespace().as_str()
                    }
                    Resolved::Note(note) => note.namespace == token.namespace().as_str(),
                    _ => false,
                })
        } else {
            live
        };
        match resolved {
            Some(Resolved::Entity(entity)) => {
                reject_live_redirect(&entity)?;
                let record =
                    flatten_get_result("entity", normalize_entity_timestamps(to_json(&entity)?))?;
                return p.project(
                    self.get_with_attachments(entity.id, record, &p.hydrate)
                        .await?,
                    ENTITY_FIELDS,
                );
            }
            Some(Resolved::Note(note)) => {
                if !mailbox.permits_message_note(token, &note) {
                    return Err(RuntimeError::NotFound(id_ref.to_string()));
                }
                let record = flatten_get_result(
                    "note",
                    parse_note_content(
                        remap_note_status(normalize_entity_timestamps(to_json(&note)?)),
                        p.parse_content,
                    )?,
                )?;
                return p.project(
                    self.get_with_attachments(note.id, record, &p.hydrate)
                        .await?,
                    NOTE_FIELDS,
                );
            }
            _ => {}
        }

        if !include_deleted {
            if let Some((entity, redirected_from)) =
                followed_entity(&self.runtime, registry, graph_token, id).await?
            {
                let mut value = normalize_entity_timestamps(to_json(&entity)?);
                if !redirected_from.is_empty() {
                    let mut effective_args = params.clone();
                    effective_args["id"] = Value::String(entity.id.to_string());
                    registry
                        .authorize_effective_kg_read(graph_token, "get", effective_args, entity.id)
                        .await?;
                    value["redirected_from"] = to_json(&redirected_from)?;
                }
                let record = flatten_get_result("entity", value)?;
                return p.project(
                    self.get_with_attachments(entity.id, record, &p.hydrate)
                        .await?,
                    ENTITY_FIELDS,
                );
            }
        }

        // PR-A1: by-ID get returns the note regardless of namespace (UUID v4 is globally unique).
        // Visible-set gating removed here; list/search keep their namespace filter (PR-B scope).
        if let Some(note) = self
            .runtime
            .notes_async(token)
            .await?
            .get_note(id)
            .await
            .map_err(RuntimeError::Storage)?
        {
            if !mailbox.permits_message_note(token, &note) {
                return Err(RuntimeError::NotFound(id_ref.to_string()));
            }
            let note_val = normalize_entity_timestamps(to_json(&note)?);
            let remapped = remap_note_status(note_val);
            let record =
                flatten_get_result("note", parse_note_content(remapped, p.parse_content)?)?;
            return p.project(
                self.get_with_attachments(note.id, record, &p.hydrate)
                    .await?,
                NOTE_FIELDS,
            );
        }
        if include_deleted {
            if let Some(deleted) = self
                .runtime
                .get_note_including_deleted(token, id)
                .await?
                .filter(|deleted| {
                    deleted.namespace == token.namespace().as_str()
                        && mailbox.permits_message_note(token, deleted)
                })
            {
                let note_val = normalize_entity_timestamps(to_json(&deleted)?);
                let remapped = remap_note_status(note_val);
                let record =
                    flatten_get_result("note", parse_note_content(remapped, p.parse_content)?)?;
                return p.project(
                    self.get_with_attachments(deleted.id, record, &p.hydrate)
                        .await?,
                    NOTE_FIELDS,
                );
            }
        }

        // PR-A1: by-ID edge get returns the edge regardless of namespace.
        reject_nonrecord_hydration(&p.hydrate)?;
        if let Some(edge) = self.runtime.get_edge(token, id).await? {
            if !super::message_scope::message_endpoint_permitted(
                &self.runtime,
                registry,
                token,
                &mailbox,
                edge.source_id,
            )
            .await?
                || !super::message_scope::message_endpoint_permitted(
                    &self.runtime,
                    registry,
                    token,
                    &mailbox,
                    edge.target_id,
                )
                .await?
            {
                return Err(RuntimeError::NotFound(id_ref.to_string()));
            }
            let mut edge_val = to_json(&edge)?;
            let annotations = self
                .fetch_edge_annotations(token, registry, &mailbox, id)
                .await?;
            if let Some(obj) = edge_val.as_object_mut() {
                obj.insert("annotations".to_string(), Value::Array(annotations));
            }
            return p.project(flatten_get_result("edge", edge_val)?, EDGE_FIELDS);
        }
        if include_deleted {
            if let Some(deleted) = self
                .runtime
                .get_edge_including_deleted(token, id)
                .await?
                .filter(|deleted| deleted.namespace == token.namespace().as_str())
            {
                if !super::message_scope::message_endpoint_permitted(
                    &self.runtime,
                    registry,
                    token,
                    &mailbox,
                    deleted.source_id,
                )
                .await?
                    || !super::message_scope::message_endpoint_permitted(
                        &self.runtime,
                        registry,
                        token,
                        &mailbox,
                        deleted.target_id,
                    )
                    .await?
                {
                    return Err(RuntimeError::NotFound(id_ref.to_string()));
                }
                let mut edge_val = to_json(&deleted)?;
                let annotations = self
                    .fetch_edge_annotations(token, registry, &mailbox, id)
                    .await?;
                if let Some(obj) = edge_val.as_object_mut() {
                    obj.insert("annotations".to_string(), Value::Array(annotations));
                }
                return p.project(flatten_get_result("edge", edge_val)?, EDGE_FIELDS);
            }
        }

        if let Some(event) = self.get_event_unfiltered_by_id(token, id).await? {
            return p.project(
                flatten_get_result("event", normalize_event_timestamps(to_json(&event)?))?,
                &[],
            );
        }

        // Pack-resolver probe: ask each registered resolver for pack-private records
        // (e.g. knowledge_atoms, knowledge_domains) that the standard substrates cannot see.
        for (_pack_name, resolver) in registry.resolvers() {
            if let Some(Resolved::PackRecord { kind, data, .. }) =
                resolver.resolve_by_id(id).await?
            {
                return p.project(flatten_get_result(&kind, data)?, &[]);
            }
        }

        if let Some(payload_val) = self.try_get_proposal_payload(token, id_ref).await? {
            return p.project(payload_val, &[]);
        }

        Err(RuntimeError::NotFound(id_ref.to_string()))
    }

    /// Annotating notes for an edge (#803): the `annotates` convention only
    /// writes a note→edge graph edge — `get(edge_id)` previously returned the
    /// bare edge without hydrating the annotating notes' bodies in its
    /// response. The edge is the record the caller named; the annotating notes
    /// are records it did not name, so they are a multi-record read and only
    /// notes in the caller's read scope are listed (ADR-007 Rule 3b), as
    /// message annotations are filtered by the mailbox view. The full note
    /// bodies are hydrated, since a neighbor hit alone carries only a name/kind
    /// summary, not the annotation content.
    async fn fetch_edge_annotations(
        &self,
        token: &NamespaceToken,
        registry: &VerbRegistry,
        mailbox: &MailboxView,
        edge_id: Uuid,
    ) -> Result<Vec<Value>, RuntimeError> {
        let hits = self
            .runtime
            .annotation_neighbors_by_target_id(edge_id)
            .await?;
        if hits.is_empty() {
            return Ok(Vec::new());
        }

        let note_ids: Vec<Uuid> = hits.iter().map(|h| h.node_id).collect();
        let notes = self
            .runtime
            .notes_async(token)
            .await?
            .get_notes_batch(&note_ids)
            .await
            .map_err(RuntimeError::Storage)?;
        let mut note_map: HashMap<Uuid, _> = notes.into_iter().map(|n| (n.id, n)).collect();
        for note_id in note_ids {
            if let std::collections::hash_map::Entry::Vacant(entry) = note_map.entry(note_id) {
                if let Some(Resolved::Note(note)) = registry
                    .resolve_kg_read_by_id(&self.runtime, token, note_id, false)
                    .await?
                {
                    entry.insert(note);
                }
            }
        }

        let visible = token.visible_namespaces();
        let mut out = Vec::with_capacity(hits.len());
        for hit in hits {
            let Some(note) = note_map.get(&hit.node_id) else {
                continue;
            };
            if !visible.iter().any(|ns| ns.as_str() == note.namespace) {
                continue;
            }
            if !mailbox.permits_message_note(token, note) {
                continue;
            }
            let mut note_val = remap_note_status(normalize_entity_timestamps(to_json(note)?));
            if let Some(obj) = note_val.as_object_mut() {
                obj.insert(
                    "annotation_edge_id".to_string(),
                    Value::String(hit.edge_id.to_string()),
                );
            }
            out.push(note_val);
        }
        Ok(out)
    }

    /// Fetch an event by ID without a namespace predicate (ADR-007 Rev 6 pattern).
    /// Only for by-ID `get`; event `list`/`query` surfaces must keep namespace scoping.
    ///
    /// When the events-daemon split (ADR-170) is active, the audit-batch
    /// lane's rows live only in the sidecar events database, so a miss on
    /// the legacy `events` table falls through to a read-only lookup there;
    /// otherwise a sidecar-only event would be reported as not found.
    async fn get_event_unfiltered_by_id(
        &self,
        token: &NamespaceToken,
        id: Uuid,
    ) -> Result<Option<Event>, RuntimeError> {
        // A bound core store reads an event by id in any namespace and holds every event row.
        if self.runtime.core_store_binding().is_some() {
            return Ok(self.runtime.events(token)?.get_event(id).await?);
        }
        if let Some(event) = self
            .get_event_unfiltered_via(self.runtime.sql(), id)
            .await?
        {
            return Ok(Some(event));
        }
        let Some(sidecar) = self.runtime.events_sidecar_sql_read_only()? else {
            return Ok(None);
        };
        self.get_event_unfiltered_via(sidecar, id).await
    }

    /// One unfiltered by-ID event lookup against a specific SQL store (the
    /// legacy backend or the events-split sidecar; both carry the same
    /// `events` schema).
    async fn get_event_unfiltered_via(
        &self,
        sql: Arc<dyn khive_storage::SqlAccess>,
        id: Uuid,
    ) -> Result<Option<Event>, RuntimeError> {
        let mut reader = sql.reader().await.map_err(RuntimeError::Storage)?;
        let row = reader
            .query_row(SqlStatement {
                sql: sql!("events_find_by_id").to_string(),
                params: vec![SqlValue::Text(id.to_string())],
                label: Some("events.get_unfiltered_by_id".into()),
            })
            .await
            .map_err(RuntimeError::Storage)?;

        let Some(row) = row else {
            return Ok(None);
        };

        Ok(Some(Event {
            id: parse_uuid_column(&row, "id")?,
            namespace: row
                .text("namespace")
                .map(str::to_owned)
                .map_err(|_| event_column_error(&row, "namespace"))?,
            verb: row
                .text("verb")
                .map(str::to_owned)
                .map_err(|_| event_column_error(&row, "verb"))?,
            substrate: parse_event_substrate(
                &row.text("substrate")
                    .map(str::to_owned)
                    .map_err(|_| event_column_error(&row, "substrate"))?,
            )
            .map_err(|_| RuntimeError::Internal("stored event substrate is invalid".into()))?,
            actor: row
                .text("actor")
                .map(str::to_owned)
                .map_err(|_| event_column_error(&row, "actor"))?,
            kind: parse_event_kind(
                &row.text("kind")
                    .map(str::to_owned)
                    .map_err(|_| event_column_error(&row, "kind"))?,
            )
            .map_err(|_| RuntimeError::Internal("stored event kind is invalid".into()))?,
            outcome: parse_event_outcome(
                &row.text("outcome")
                    .map(str::to_owned)
                    .map_err(|_| event_column_error(&row, "outcome"))?,
            )
            .map_err(|_| RuntimeError::Internal("stored event outcome is invalid".into()))?,
            payload: serde_json::from_str(
                &row.text("payload")
                    .map(str::to_owned)
                    .map_err(|_| event_column_error(&row, "payload"))?,
            )
            .map_err(|e| {
                RuntimeError::Internal(format!("stored event payload is invalid JSON: {e}"))
            })?,
            payload_schema_version: u32::try_from(
                row.i64("payload_schema_version")
                    .map_err(|_| event_column_error(&row, "payload_schema_version"))?,
            )
            .map_err(|_| {
                RuntimeError::Internal("stored event payload_schema_version is invalid".into())
            })?,
            profile_state_version: row
                .opt_i64_or_absent("profile_state_version")
                .map_err(|_| event_column_error(&row, "profile_state_version"))?
                .map(|v| {
                    u64::try_from(v).map_err(|_| {
                        RuntimeError::Internal(
                            "stored event profile_state_version is invalid".into(),
                        )
                    })
                })
                .transpose()?,
            duration_us: row
                .i64("duration_us")
                .map_err(|_| event_column_error(&row, "duration_us"))?,
            target_id: sql_optional_uuid(&row, "target_id")?,
            session_id: sql_optional_uuid(&row, "session_id")?,
            aggregate_kind: row
                .opt_text_or_absent("aggregate_kind")
                .map(|value| value.map(str::to_owned))
                .map_err(|_| event_column_error(&row, "aggregate_kind"))?,
            aggregate_id: sql_optional_uuid(&row, "aggregate_id")?,
            created_at: row
                .i64("created_at")
                .map_err(|_| event_column_error(&row, "created_at"))?,
            op_index: row
                .opt_i64_or_absent("op_index")
                .map_err(|_| event_column_error(&row, "op_index"))?
                .map(|value| {
                    u32::try_from(value).map_err(|_| {
                        RuntimeError::Internal("stored event op_index is invalid".into())
                    })
                })
                .transpose()?,
            ref_resolution: row
                .opt_text_or_absent("ref_resolution")
                .map(|value| value.map(str::to_owned))
                .map_err(|_| event_column_error(&row, "ref_resolution"))?
                .map(|value| {
                    value.parse().map_err(|_| {
                        RuntimeError::Internal("stored event ref_resolution is invalid".into())
                    })
                })
                .transpose()?,
        }))
    }

    pub(crate) async fn try_get_proposal_payload(
        &self,
        token: &NamespaceToken,
        raw_id: &str,
    ) -> Result<Option<Value>, RuntimeError> {
        // Proposals live in a kg table of the runtime's own SQLite store. A bound core store
        // has no such table and serves no verb that writes one, so it holds no proposal.
        if self.runtime.core_store_binding().is_some() {
            return Ok(None);
        }
        let ns = token.namespace().as_str().to_owned();

        let (sql_str, params) = if let Ok(id) = Uuid::from_str(raw_id) {
            (
                sql!("proposals_find_by_id").to_string(),
                vec![SqlValue::Text(id.to_string()), SqlValue::Text(ns)],
            )
        } else if raw_id.len() >= 8 && raw_id.chars().all(|c| c.is_ascii_hexdigit()) {
            let pattern = format!("{}%", hex_prefix_to_uuid_pattern(raw_id));
            (
                sql!("proposals_find_by_prefix").to_string(),
                vec![SqlValue::Text(pattern), SqlValue::Text(ns)],
            )
        } else {
            return Ok(None);
        };

        let sql = self.runtime.sql();
        let rows = {
            let mut reader = match sql.reader().await {
                Ok(r) => r,
                Err(e) => return Err(RuntimeError::Storage(e)),
            };
            match reader
                .query_all(SqlStatement {
                    sql: sql_str,
                    params,
                    label: Some("proposals_open.resolve_for_get".into()),
                })
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    if e.to_string().contains("no such table") {
                        return Ok(None);
                    }
                    return Err(RuntimeError::Storage(e));
                }
            }
        };

        if rows.len() != 1 {
            return Ok(None);
        }

        let full_uuid_str = rows[0]
            .text_or_none("proposal_id")
            .map(str::to_owned)
            .ok_or_else(|| {
                RuntimeError::Internal("proposal_id column missing from proposals_open row".into())
            })?;

        let proposal_uuid = Uuid::from_str(&full_uuid_str).map_err(|e| {
            RuntimeError::Internal(format!("stored proposal_id is not a valid UUID: {e}"))
        })?;

        let event_store = self.runtime.events(token)?;
        let page = event_store
            .query_events(
                khive_storage::EventFilter {
                    kinds: vec![EventKind::ProposalCreated],
                    payload_proposal_id: Some(proposal_uuid),
                    ..Default::default()
                },
                khive_storage::types::PageRequest {
                    offset: 0,
                    limit: 1,
                },
            )
            .await
            .map_err(RuntimeError::Storage)?;

        let event = match page.items.into_iter().next() {
            Some(e) => e,
            None => {
                return Err(RuntimeError::Internal(format!(
                    "ProposalCreated event not found for proposal_id {proposal_uuid}"
                )));
            }
        };

        let payload_str = event.payload.to_string();
        let payload: khive_types::ProposalCreatedPayload = serde_json::from_str(&payload_str)
            .map_err(|e| {
                RuntimeError::Internal(format!(
                    "failed to deserialize ProposalCreated payload: {e}"
                ))
            })?;

        let mut result = serde_json::to_value(&payload).map_err(|e| {
            RuntimeError::Internal(format!(
                "failed to re-serialize ProposalCreatedPayload: {e}"
            ))
        })?;

        if let serde_json::Value::Object(ref mut map) = result {
            if let Some(v) = map.remove("proposal_id") {
                map.insert("id".to_string(), v);
            }
            map.insert(
                "kind".to_string(),
                serde_json::Value::String("proposal".to_string()),
            );
        }

        Ok(Some(result))
    }
}

/// Scope prefix candidates before a resolver can return their IDs. The
/// lower resolver bounds its ambiguity sample, so a sample containing a
/// message cannot establish uniqueness after mailbox filtering.
async fn resolve_get_prefix(
    runtime: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    mailbox: &MailboxView,
    prefix: &str,
    include_deleted: bool,
) -> Result<Option<Uuid>, RuntimeError> {
    let mut ambiguous = false;
    let candidates = match registry
        .resolve_kg_read_prefix(runtime, token, prefix, include_deleted)
        .await
    {
        Ok(Some(id)) => vec![id],
        Ok(None) => return Ok(None),
        Err(RuntimeError::AmbiguousPrefix { matches, .. }) => {
            ambiguous = true;
            matches
        }
        Err(error) => return Err(error),
    };
    let mut visible = Vec::with_capacity(candidates.len());
    for id in candidates {
        let record = registry
            .resolve_kg_read_by_id(runtime, token, id, include_deleted)
            .await?;
        if let Some(Resolved::Note(note)) = record {
            if ambiguous && note.kind == "message" {
                return Err(RuntimeError::InvalidInput(
                    "get: message prefixes matching multiple records require a full UUID; use comm.inbox to find messages".into(),
                ));
            }
            if !mailbox.permits_message_note(token, &note) {
                continue;
            }
        } else if record.is_none() {
            if let Some(edge) = runtime.get_edge_including_deleted(token, id).await? {
                if !super::message_scope::message_endpoint_permitted(
                    runtime,
                    registry,
                    token,
                    mailbox,
                    edge.source_id,
                )
                .await?
                    || !super::message_scope::message_endpoint_permitted(
                        runtime,
                        registry,
                        token,
                        mailbox,
                        edge.target_id,
                    )
                    .await?
                {
                    if ambiguous {
                        return Err(RuntimeError::InvalidInput(
                        "get: this prefix requires a full UUID; use comm.inbox to find messages".into(),
                    ));
                    }
                    continue;
                }
            }
        }
        visible.push(id);
    }
    match visible.len() {
        0 => Ok(None),
        1 => Ok(visible.pop()),
        _ => Err(RuntimeError::AmbiguousPrefix {
            prefix: prefix.to_string(),
            matches: visible,
        }),
    }
}

/// Classifies a resolver-arm error as absence (the arm found no single id, so the next
/// arm is still worth trying) versus failure (the lookup itself could not be performed,
/// so it must reach the caller as-is instead of being swallowed into a false not-found).
///
/// The absence list is deliberately short rather than exhaustive over what the resolvers can
/// return, because the classification is failure-by-default: an unenumerated variant is treated
/// as a failure and propagates. That is the safe direction — a new variant can at worst be
/// reported rather than silently converted into a missing record.
///
/// Of what the resolvers produce today, `resolve_name_async` (in `common.rs`) itself constructs
/// `Storage`/`NotFound`/`Ambiguous`, and also propagates whatever `runtime.entities(token)?`
/// yields, so it is not the sole author of its own error type. The only `InvalidInput` the
/// prefix-resolution path constructs is a prefix-miss. Everything else — `Storage`,
/// `Internal`, `Ambiguous`, `AmbiguousPrefix` — is a failure and reaches the caller as itself.
///
/// Both ambiguity variants are failures, for the same reason: no later arm can resolve an
/// ambiguity an earlier arm reported. `dispatch.rs` binds `graph_token = token`, so arms one
/// and two issue the identical query, and arm three only widens the search to soft-deleted
/// records — widening can add candidates but never remove the ones that made the name
/// ambiguous. Falling through therefore cannot find anything; it only converts a real,
/// reportable collision into a misleading not-found. Prefix resolution reaches the same
/// place by a different route: `resolve_prefix_unfiltered` passes no namespace predicate at
/// all, so it is namespace-agnostic by construction.
fn is_resolution_absence(err: &RuntimeError) -> bool {
    matches!(
        err,
        RuntimeError::NotFound(_) | RuntimeError::InvalidInput(_)
    )
}

/// Run `get`'s three-arm id-resolution fallback chain, distinguishing "every arm reported
/// absence" (`Ok(None)`) from "an arm could not perform its lookup" (`Err`).
async fn resolve_id_through_arms(
    raw_id: &str,
    runtime: &KhiveRuntime,
    graph_token: &NamespaceToken,
    token: &NamespaceToken,
) -> Result<Option<Uuid>, RuntimeError> {
    match resolve_uuid_unfiltered(raw_id, runtime, graph_token).await {
        Ok(id) => return Ok(Some(id)),
        Err(e) if !is_resolution_absence(&e) => return Err(e),
        Err(_) => {}
    }
    match resolve_uuid_unfiltered(raw_id, runtime, token).await {
        Ok(id) => return Ok(Some(id)),
        Err(e) if !is_resolution_absence(&e) => return Err(e),
        Err(_) => {}
    }
    match resolve_uuid_unfiltered_including_deleted(raw_id, runtime, graph_token).await {
        Ok(id) => Ok(Some(id)),
        Err(e) if !is_resolution_absence(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

fn parse_uuid_column(row: &SqlRow, name: &str) -> Result<Uuid, RuntimeError> {
    row.uuid(name).map_err(|_| event_column_error(row, name))
}

fn sql_optional_uuid(row: &SqlRow, name: &str) -> Result<Option<Uuid>, RuntimeError> {
    if row.get(name).is_none() {
        return Ok(None);
    }
    row.opt_uuid(name)
        .map_err(|_| event_column_error(row, name))
}

fn event_column_error(row: &SqlRow, name: &str) -> RuntimeError {
    match row.get(name) {
        Some(other) => {
            RuntimeError::Internal(format!("events.{name} has unexpected SQL value {other:?}"))
        }
        None => RuntimeError::Internal(format!("events row missing {name}")),
    }
}

#[cfg(test)]
#[path = "get_column_tests.rs"]
mod column_tests;

#[cfg(test)]
#[path = "get_annotation_scope_tests.rs"]
mod annotation_scope_tests;
