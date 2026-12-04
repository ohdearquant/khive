//! Shared task-create normalization/validation.
//!
//! Single source of truth for both `gtd.assign` (`GtdPack::handle_assign`) and
//! the generic `create(kind="note", note_kind="task")` path (`TaskHook`).
//! Before #625/#626 these two paths independently re-derived status/priority
//! validation, dependency-target resolution, and context-entity handling and
//! had drifted: only `gtd.assign` populated `context_entity_id`/`annotates`.
//! Routing both through [`prepare_task_create`] and [`link_depends_on_edges`]
//! closes that gap without changing either verb's public parameter or
//! response shape.

use serde_json::{json, Value};
use uuid::Uuid;

use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{KhiveRuntime, NamespaceToken, Resolved, RuntimeError};
use khive_storage::EdgeRelation;

use crate::handlers::{parse_due, resolve_context_entity_id, resolve_uuid};
use crate::schema::{
    is_terminal, is_valid_priority, is_valid_status, normalize_status, priority_to_salience,
};

/// Task-create fields, already extracted from either `gtd.assign`'s top-level
/// params or the generic create path's args. `properties` carries the
/// generic path's nested-properties object, or the properties a `gtd.assign`
/// caller supplied less the fields it takes as parameters — [`prepare_task_create`] falls
/// back to recognized nested GTD fields when their top-level form is absent,
/// so `create(kind="note", note_kind="task",
/// properties={"priority": "p1"})` keeps working without a second type policy.
#[derive(Debug, Default)]
pub(crate) struct TaskCreateInput {
    pub(crate) title: String,
    pub(crate) description: Option<String>,
    pub(crate) assignee: Option<String>,
    pub(crate) priority: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) revisit_at: Option<String>,
    pub(crate) due: Option<String>,
    /// IANA zone the date-only `due` is anchored in. Absent means the server's
    /// configured display timezone, which is one process-wide value serving every
    /// caller, so it cannot be right for two callers in different zones at once.
    pub(crate) timezone: Option<String>,
    pub(crate) start: Option<String>,
    pub(crate) end: Option<String>,
    pub(crate) depends_on: Option<Vec<String>>,
    pub(crate) context_entity_id: Option<String>,
    pub(crate) tags: Option<Value>,
    pub(crate) properties: Value,
}

fn optional_string_field(
    container: &Value,
    key: &str,
    display_name: &str,
) -> Result<Option<String>, RuntimeError> {
    match container.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(other) => Err(RuntimeError::InvalidInput(format!(
            "{display_name} must be a string or null; got {}",
            mask_for_redaction_surface(RedactionSurface::GateProbe, &other.to_string())
        ))),
    }
}

fn optional_string_array_field(
    container: &Value,
    key: &str,
    display_name: &str,
) -> Result<Option<Vec<String>>, RuntimeError> {
    match container.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value.as_str().map(str::to_string).ok_or_else(|| {
                    RuntimeError::InvalidInput(format!(
                        "{display_name} must be an array of strings"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(RuntimeError::InvalidInput(format!(
            "{display_name} must be an array of strings"
        ))),
    }
}

impl TaskCreateInput {
    /// Build an input from the generic `create` verb's raw args, honoring
    /// the same `title`/`name` fallback `TaskHook::prepare_create` used.
    pub(crate) fn from_create_args(args: &Value) -> Result<Self, RuntimeError> {
        // Parse both spellings even when one wins so a malformed present value
        // is never hidden by fallback normalization. JSON null means optional
        // absence, therefore `title=null, name="fallback"` uses `name`.
        let title = optional_string_field(args, "title", "title")?;
        let name = optional_string_field(args, "name", "name")?;
        let title = title.or(name).ok_or_else(|| {
            RuntimeError::InvalidInput(
                "kind=note + note_kind=task requires string 'title' or 'name'".into(),
            )
        })?;

        let mut properties = match args.get("properties") {
            None | Some(Value::Null) => json!({}),
            Some(Value::Object(_)) => args["properties"].clone(),
            Some(other) => {
                return Err(RuntimeError::InvalidInput(format!(
                    "properties must be an object or null; got {}",
                    mask_for_redaction_surface(RedactionSurface::GateProbe, &other.to_string())
                )))
            }
        };

        // Validate both calling conventions even when a top-level value wins.
        // Otherwise a malformed nested GTD field remains stored and can surface
        // later after the caller was told the create succeeded.
        let description = optional_string_field(args, "description", "description")?.or(
            optional_string_field(&properties, "description", "properties.description")?,
        );
        let assignee = optional_string_field(args, "assignee", "assignee")?.or(
            optional_string_field(&properties, "assignee", "properties.assignee")?,
        );
        let priority = optional_string_field(args, "priority", "priority")?.or(
            optional_string_field(&properties, "priority", "properties.priority")?,
        );
        let status = optional_string_field(args, "status", "status")?.or(optional_string_field(
            &properties,
            "status",
            "properties.status",
        )?);
        let revisit_at = optional_string_field(&properties, "revisit_at", "properties.revisit_at")?;
        let due = optional_string_field(args, "due", "due")?.or(optional_string_field(
            &properties,
            "due",
            "properties.due",
        )?);
        let timezone = optional_string_field(args, "timezone", "timezone")?.or(
            optional_string_field(&properties, "timezone", "properties.timezone")?,
        );
        let start = optional_string_field(args, "start", "start")?.or(optional_string_field(
            &properties,
            "start",
            "properties.start",
        )?);
        let end = optional_string_field(args, "end", "end")?.or(optional_string_field(
            &properties,
            "end",
            "properties.end",
        )?);
        let depends_on = optional_string_array_field(args, "depends_on", "depends_on")?.or(
            optional_string_array_field(&properties, "depends_on", "properties.depends_on")?,
        );
        let context_entity_id =
            optional_string_field(args, "context_entity_id", "context_entity_id")?.or(
                optional_string_field(
                    &properties,
                    "context_entity_id",
                    "properties.context_entity_id",
                )?,
            );
        let tags = optional_string_array_field(args, "tags", "tags")?.or(
            optional_string_array_field(&properties, "tags", "properties.tags")?,
        );

        // JSON null has the same optional-field meaning as absence at the typed
        // `gtd.assign` boundary. Do not retain null mirrors in the stored task
        // property bag when the generic create path uses that spelling.
        if let Some(object) = properties.as_object_mut() {
            for key in [
                "description",
                "assignee",
                "priority",
                "status",
                "revisit_at",
                "due",
                "timezone",
                "start",
                "end",
                "depends_on",
                "context_entity_id",
                "tags",
            ] {
                if object.get(key).is_some_and(Value::is_null) {
                    object.remove(key);
                }
            }
        }

        Ok(Self {
            title,
            description,
            assignee,
            priority,
            status,
            revisit_at,
            due,
            timezone,
            start,
            end,
            depends_on,
            context_entity_id,
            tags: tags.map(|values| json!(values)),
            properties,
        })
    }
}

/// Fully normalized/validated task ready to persist as a note.
pub(crate) struct PreparedTaskCreate {
    pub(crate) title: String,
    pub(crate) content: String,
    pub(crate) salience: f64,
    pub(crate) properties: Value,
    pub(crate) annotates: Vec<Uuid>,
    revisit_at: Option<chrono::DateTime<chrono::FixedOffset>>,
}

impl PreparedTaskCreate {
    pub(crate) fn matches_replay(&self, note: &khive_storage::note::Note) -> bool {
        note.content == self.content
            && crate::revisit::matches_date(
                note.properties
                    .as_ref()
                    .and_then(|p| p.get(crate::revisit::PROPERTY)),
                self.revisit_at,
            )
    }

    /// Write the prepared fields back into the generic create path's args in
    /// the shape `khive-pack-kg`'s `create` handler expects (`name`,
    /// `content`, `salience`, `properties`, top-level `annotates`).
    pub(crate) fn apply_to_create_args(&self, args: &mut Value) -> Result<(), RuntimeError> {
        let root = args
            .as_object_mut()
            .ok_or_else(|| RuntimeError::Internal("create args must be a JSON object".into()))?;
        root.insert("name".into(), json!(self.title));
        root.insert("content".into(), json!(self.content));
        root.insert("salience".into(), json!(self.salience));
        root.insert("properties".into(), self.properties.clone());
        if !self.annotates.is_empty() {
            // Merge with any caller-supplied `annotates` rather than replacing
            // it: the generic create path already accepts a top-level
            // `annotates` array resolved later by the kg `create` handler
            // (`resolve_uuid_unfiltered`, which also accepts hex prefixes and
            // entity names — not just full UUIDs). Only entries that already
            // parse as a full UUID can be deduped against the context-derived
            // targets here; anything else is passed through untouched for
            // that later resolution.
            let mut seen = std::collections::HashSet::new();
            let mut merged = Vec::new();
            if let Some(existing) = root.get("annotates").filter(|value| !value.is_null()) {
                let arr = existing.as_array().ok_or_else(|| {
                    RuntimeError::InvalidInput("annotates must be an array of strings".into())
                })?;
                for entry in arr {
                    let raw = entry.as_str().ok_or_else(|| {
                        RuntimeError::InvalidInput("annotates entries must be strings".into())
                    })?;
                    match Uuid::parse_str(raw) {
                        Ok(uuid) => {
                            if seen.insert(uuid) {
                                merged.push(uuid.as_hyphenated().to_string());
                            }
                        }
                        Err(_) => merged.push(raw.to_string()),
                    }
                }
            }
            for uuid in &self.annotates {
                if seen.insert(*uuid) {
                    merged.push(uuid.as_hyphenated().to_string());
                }
            }
            root.insert("annotates".into(), json!(merged));
        }
        Ok(())
    }
}

/// Validate and normalize a task-create request: status/priority checks,
/// `depends_on` target resolution (task-note + primary-namespace
/// pre-validation, so neither path ever leaves an orphaned task whose
/// post-write link is rejected), and `context_entity_id` resolution
/// (fail-closed before the write, and recorded as an `annotates` edge target
/// so both paths produce the same task→context edge).
pub(crate) async fn prepare_task_create(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    input: TaskCreateInput,
) -> Result<PreparedTaskCreate, RuntimeError> {
    if input.title.trim().is_empty() {
        return Err(RuntimeError::InvalidInput("title must not be empty".into()));
    }

    let status_in = input.status.as_deref().unwrap_or("inbox");
    let status = normalize_status(status_in);
    if !is_valid_status(status) {
        return Err(RuntimeError::InvalidInput(format!(
            "invalid status {:?} — valid: inbox, next, waiting, someday, active, done, cancelled \
             (aliases: in_progress, todo, blocked, later, finished)",
            mask_for_redaction_surface(RedactionSurface::GateProbe, status_in)
        )));
    }
    if is_terminal(status) {
        return Err(RuntimeError::InvalidInput(format!(
            "cannot create task in terminal state {status:?}; \
             use one of: inbox, next, waiting, someday, active"
        )));
    }
    let revisit_at = input
        .revisit_at
        .as_deref()
        .map(crate::revisit::parse_date)
        .transpose()?;
    if revisit_at.is_some() {
        crate::revisit::require_parked(status)?;
    }

    let mut props = input.properties;
    if !props.is_object() {
        props = json!({});
    }
    let obj = props
        .as_object_mut()
        .expect("props is object after replacement");
    // Only a cancellation can record a duplicate judgment, so a new task never carries one.
    if obj.contains_key("duplicate_of") {
        return Err(RuntimeError::InvalidInput(
            "properties.duplicate_of cannot be set when creating a task; record a duplicate \
             by cancelling the task with gtd.transition or gtd.complete and a duplicate_of \
             argument"
                .into(),
        ));
    }

    let priority = input.priority.clone().or_else(|| {
        obj.get("priority")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if let Some(ref p) = priority {
        if !is_valid_priority(p) {
            return Err(RuntimeError::InvalidInput(format!(
                "invalid priority {:?} — valid: p0, p1, p2, p3",
                mask_for_redaction_surface(RedactionSurface::GateProbe, p)
            )));
        }
    }
    let salience = priority.as_deref().map(priority_to_salience).unwrap_or(0.5);
    let priority_value = priority
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "p2".to_string());

    let depends_on_source = input
        .depends_on
        .clone()
        .map(|deps| json!(deps))
        .or_else(|| obj.get("depends_on").cloned());
    let depends_on_present = depends_on_source.is_some();
    let mut resolved_deps: Vec<String> = Vec::new();
    if let Some(value) = depends_on_source {
        let arr = value.as_array().ok_or_else(|| {
            RuntimeError::InvalidInput("depends_on must be an array of strings".into())
        })?;
        for entry in arr {
            let raw = entry.as_str().ok_or_else(|| {
                RuntimeError::InvalidInput("depends_on entries must be strings".into())
            })?;
            let uuid = resolve_uuid(raw, runtime, token).await?;
            // Mutation rule: depends_on targets must be in the PRIMARY namespace.
            // A visible-only (foreign) task is NotFound here — callers must own
            // both sides of a dependency edge. NotFound (not Forbidden) per
            // ADR-007:215-219. Pre-validated before any storage write so a bad
            // target never leaves an orphaned task behind (after_create /
            // link_depends_on_edges are best-effort and don't propagate).
            match runtime.resolve_primary(token, uuid).await? {
                Some(Resolved::Note(n)) if n.kind == "task" => {}
                Some(Resolved::Note(n)) => {
                    return Err(RuntimeError::InvalidInput(format!(
                        "depends_on target {uuid} must be a task note for relation depends_on \
                         (got note kind {:?}); the GTD pack edge rule is task→task only",
                        n.kind
                    )));
                }
                Some(_) => {
                    return Err(RuntimeError::InvalidInput(format!(
                        "depends_on target {uuid} must be a task note for relation depends_on \
                         (got non-note substrate); the GTD pack edge rule is task→task only"
                    )));
                }
                None => {
                    return Err(RuntimeError::NotFound(format!(
                        "depends_on target {uuid} not found in namespace"
                    )));
                }
            }
            resolved_deps.push(uuid.as_hyphenated().to_string());
        }
    }

    let mut annotates = Vec::new();
    let context_entity_source = input.context_entity_id.clone().or_else(|| {
        obj.get("context_entity_id")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    if let Some(raw) = context_entity_source {
        let context_uuid = resolve_context_entity_id(&raw, runtime, token).await?;
        obj.insert(
            "context_entity_id".into(),
            json!(context_uuid.as_hyphenated().to_string()),
        );
        annotates.push(context_uuid);
    }

    obj.insert("status".into(), json!(status.to_string()));
    crate::revisit::set_date(obj, revisit_at);
    obj.insert("priority".into(), json!(priority_value));
    if let Some(ref desc) = input.description {
        obj.insert("description".into(), json!(desc));
    }
    if let Some(ref assignee) = input.assignee {
        obj.insert("assignee".into(), json!(assignee));
    }
    let zone = match input.timezone.as_deref() {
        None => runtime.config().display_timezone,
        Some(name) => name.parse::<chrono_tz::Tz>().map_err(|_| {
            RuntimeError::InvalidInput(format!(
                "timezone must be an IANA zone name (e.g. \"America/New_York\"); got {:?}",
                mask_for_redaction_surface(RedactionSurface::GateProbe, name)
            ))
        })?,
    };
    // Validate the retained nested alias after the selected zone so its
    // existing refusal diagnostic remains unchanged, even without a deadline.
    if let Some(value) = obj.get("timezone").filter(|value| !value.is_null()) {
        let name = value.as_str().ok_or_else(|| {
            RuntimeError::InvalidInput(format!(
                "properties.timezone must be a string or null; got {}",
                mask_for_redaction_surface(RedactionSurface::GateProbe, &value.to_string())
            ))
        })?;
        name.parse::<chrono_tz::Tz>().map_err(|_| {
            RuntimeError::InvalidInput(format!(
                "properties.timezone must be an IANA zone name (e.g. \"America/New_York\"); got {:?}",
                mask_for_redaction_surface(RedactionSurface::GateProbe, name)
            ))
        })?;
    }
    obj.remove("timezone");
    if let Some(ref due) = input.due {
        // The zone a deadline is anchored in is a property of whose deadline it is,
        // and the runtime does not know whose. The configured display timezone is a
        // fact about the host, which is the wrong shape for a process serving many
        // callers, so the caller may name the zone and the answer echoes which one
        // was used: without the echo a defaulted anchor and a caller-supplied one
        // are byte-identical in the record and the ambiguity just moves to the reader.
        obj.insert("due".into(), json!(parse_due(due, zone)?));
        obj.insert("due_timezone".into(), json!(zone.name()));
    }
    if let Some(ref start) = input.start {
        obj.insert("start".into(), json!(start));
    }
    if let Some(ref end) = input.end {
        obj.insert("end".into(), json!(end));
    }
    if depends_on_present {
        if resolved_deps.is_empty() {
            obj.remove("depends_on");
        } else {
            obj.insert("depends_on".into(), json!(resolved_deps));
        }
    }
    if let Some(tags) = input.tags.clone() {
        obj.insert("tags".into(), tags);
    }

    let content = input
        .description
        .clone()
        .unwrap_or_else(|| input.title.clone());
    Ok(PreparedTaskCreate {
        title: input.title,
        content,
        salience,
        properties: props,
        annotates,
        revisit_at,
    })
}

/// Post-write `depends_on` edge creation, shared by `GtdPack::handle_assign`
/// and `TaskHook::after_create`. Best-effort: failures are logged, not
/// propagated — the task note is already committed by the time this runs, so
/// surfacing a link failure to the caller would misleadingly report a task
/// that's already on disk as failed.
pub(crate) async fn link_depends_on_edges(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    task_id: Uuid,
    properties: &Value,
    log_context: &'static str,
) {
    let Some(arr) = properties.get("depends_on").and_then(Value::as_array) else {
        return;
    };
    for entry in arr {
        let Some(raw) = entry.as_str() else { continue };
        let target = match Uuid::parse_str(raw) {
            Ok(u) => u,
            Err(_) => {
                tracing::warn!(
                    target = raw,
                    "{log_context}: depends_on entry is not a UUID"
                );
                continue;
            }
        };
        if let Err(e) = runtime
            .link(token, task_id, target, EdgeRelation::DependsOn, 1.0, None)
            .await
        {
            tracing::warn!(
                from = %task_id,
                to = %target,
                error = %e,
                "{log_context}: depends_on edge failed after task write (non-fatal)"
            );
        }
    }
}
