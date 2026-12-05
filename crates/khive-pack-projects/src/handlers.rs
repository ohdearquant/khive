//! `projects.list` and `projects.describe`.
//!
//! Both read the projects the server recorded on the main runtime at boot.
//! A caller is held to each entry's `maintainers`, as the `project` selector
//! holds it, until reader bindings exist.

use std::time::{SystemTime, UNIX_EPOCH};

use khive_runtime::{
    micros_to_iso, KhiveRuntime, NamespaceToken, ProjectInstall, ProjectServing, ProjectVisibility,
    RegisteredProject, RuntimeError,
};
use khive_storage::note::{FilterOp, NoteFilter, NoteStatusSelector, PropertyFilter};
use khive_storage::types::{PageRequest, SqlValue};
use khive_storage::EntityFilter;
use serde_json::{json, Map, Value};

/// The layers a project store's records carry in their `layer` property.
const LAYERS: [&str; 3] = ["curated", "machine", "inbox"];
/// The note kinds an inbox note takes.
const INBOX_KINDS: [&str; 3] = ["friction", "observation", "question"];
const INBOX_LAYER: &str = "inbox";

/// `projects.list`: every registered project the caller maintains, served or
/// not, in name order.
pub(crate) fn list(main: &KhiveRuntime, token: &NamespaceToken) -> Result<Value, RuntimeError> {
    let actor = token.actor().id.as_str();
    let mut projects = Vec::new();
    if let Some(serving) = main.project_serving() {
        for install in serving.installs() {
            let project = install.project();
            if !project.is_maintainer(actor) {
                continue;
            }
            let mut entry = entry_fields(project);
            entry.insert("served".into(), json!(true));
            entry.insert("schema_version".into(), json!(schema_version(install)?));
            projects.push(entry);
        }
        for (project, stage) in serving.unserved() {
            if !project.is_maintainer(actor) {
                continue;
            }
            let mut entry = entry_fields(project);
            entry.insert("served".into(), json!(false));
            entry.insert("unserved_stage".into(), json!(stage));
            projects.push(entry);
        }
    }
    projects.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    Ok(json!({ "count": projects.len(), "projects": projects }))
}

/// `projects.describe(project)`: what one project store holds.
pub(crate) async fn describe(
    main: &KhiveRuntime,
    token: &NamespaceToken,
    params: &Value,
) -> Result<Value, RuntimeError> {
    let name = params
        .get("project")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            RuntimeError::InvalidInput(
                "projects.describe requires project, a registered project name".into(),
            )
        })?;
    let install = admitted(main.project_serving().map(AsRef::as_ref), token, name)?;
    let runtime = install.runtime();
    let primary = token.namespace().as_str();
    let namespaces: Vec<String> = token
        .visible_namespaces()
        .iter()
        .map(|namespace| namespace.as_str().to_owned())
        .collect();

    let entity_store = runtime.entities(token)?;
    let entity_filter = || EntityFilter {
        namespaces: namespaces.clone(),
        ..EntityFilter::default()
    };
    let entity_total = entity_store
        .count_entities(primary, entity_filter())
        .await?;
    let mut entity_layers = Vec::with_capacity(LAYERS.len());
    for layer in LAYERS {
        let filter = entity_filter().property_eq("$.layer", SqlValue::Text(layer.into()));
        entity_layers.push(entity_store.count_entities(primary, filter).await?);
    }

    // One snapshot: the note total, each layer, and the open inbox notes per
    // kind and in all. Layer counts take every lifecycle status, because the
    // machine layer is stored archived.
    let note_filter =
        |status: NoteStatusSelector, layer: Option<&str>, kind: Option<&str>| NoteFilter {
            kind: kind.map(str::to_owned),
            note_status: Some(status),
            property_filters: layer
                .map(|layer| {
                    vec![PropertyFilter {
                        json_path: "$.layer".into(),
                        op: FilterOp::Eq,
                        value: SqlValue::Text(layer.into()),
                    }]
                })
                .unwrap_or_default(),
            namespaces: namespaces.clone(),
            ..NoteFilter::default()
        };
    let open_inbox = note_filter(NoteStatusSelector::Active, Some(INBOX_LAYER), None);
    let mut filters = vec![note_filter(NoteStatusSelector::Any, None, None)];
    filters.extend(
        LAYERS
            .iter()
            .map(|layer| note_filter(NoteStatusSelector::Any, Some(layer), None)),
    );
    filters.extend(
        INBOX_KINDS
            .iter()
            .map(|kind| note_filter(NoteStatusSelector::Active, Some(INBOX_LAYER), Some(kind))),
    );
    filters.push(open_inbox.clone());
    let note_store = runtime.notes(token)?;
    let counts = note_store
        .count_notes_filtered_in_snapshot(primary, &filters)
        .await?;
    if counts.len() != filters.len() {
        return Err(RuntimeError::Internal(format!(
            "project {name:?}: {} note counts came back for {} filters",
            counts.len(),
            filters.len()
        )));
    }
    let note_total = counts[0];
    let note_layers = &counts[1..=LAYERS.len()];
    let inbox_by_kind = &counts[LAYERS.len() + 1..LAYERS.len() + 1 + INBOX_KINDS.len()];
    let open_total = counts[counts.len() - 1];

    // The oldest open inbox note is the last row of the default newest-first
    // order. A note added or triaged between the count and this read can
    // leave the row absent; the age is then reported as unknown.
    let oldest = if open_total == 0 {
        None
    } else {
        note_store
            .query_notes_filtered_count_free(
                primary,
                &open_inbox,
                PageRequest {
                    offset: open_total - 1,
                    limit: 1,
                },
            )
            .await?
            .items
            .into_iter()
            .next()
    };
    let (oldest_created_at, oldest_age_seconds) = match oldest {
        Some(note) => (
            json!(micros_to_iso(note.created_at)),
            json!(now_micros().saturating_sub(note.created_at).max(0) / 1_000_000),
        ),
        None => (Value::Null, Value::Null),
    };

    let mut open_proposals = 0u64;
    for namespace in &namespaces {
        open_proposals += khive_pack_kg::count_open_proposals(runtime, namespace).await?;
    }

    let mut entry = entry_fields(install.project());
    entry.insert("schema_version".into(), json!(schema_version(install)?));
    entry.insert("namespaces".into(), json!(namespaces));
    entry.insert(
        "entities".into(),
        layer_counts(entity_total, &entity_layers),
    );
    entry.insert("notes".into(), layer_counts(note_total, note_layers));
    entry.insert("open_proposals".into(), json!(open_proposals));
    let by_kind: Map<String, Value> = INBOX_KINDS
        .iter()
        .zip(inbox_by_kind)
        .map(|(kind, count)| ((*kind).to_string(), json!(count)))
        .collect();
    entry.insert(
        "open_inbox".into(),
        json!({
            "total": open_total,
            "by_kind": by_kind,
            "oldest_created_at": oldest_created_at,
            "oldest_age_seconds": oldest_age_seconds,
        }),
    );
    Ok(Value::Object(entry))
}

/// Resolve one project name and hold the caller to its maintainers, with the
/// refusals the `project` selector gives.
fn admitted<'a>(
    serving: Option<&'a ProjectServing>,
    token: &NamespaceToken,
    name: &str,
) -> Result<&'a ProjectInstall, RuntimeError> {
    let Some(install) = serving.and_then(|serving| serving.get(name)) else {
        if let Some(stage) = serving.and_then(|serving| serving.unserved_stage(name)) {
            return Err(RuntimeError::InvalidInput(format!(
                "project {name:?} is registered, not served: its install failed at {stage}; the \
                 server log carries the error"
            )));
        }
        return Err(RuntimeError::InvalidInput(format!(
            "unknown project {name:?}"
        )));
    };
    let actor = token.actor().id.as_str();
    if !install.project().is_maintainer(actor) {
        return Err(RuntimeError::permission_denied(
            "projects.describe",
            format!(
                "project {name:?} is served to its maintainers on this channel, and {actor:?} \
                 does not hold the maintainer role"
            ),
        ));
    }
    Ok(install)
}

fn entry_fields(project: &RegisteredProject) -> Map<String, Value> {
    let visibility = match project.visibility() {
        ProjectVisibility::Public => "public",
        ProjectVisibility::Private => "private",
    };
    let mut entry = Map::new();
    entry.insert("name".into(), json!(project.name()));
    entry.insert("repo".into(), json!(project.repo()));
    entry.insert("visibility".into(), json!(visibility));
    entry
}

fn schema_version(install: &ProjectInstall) -> Result<u32, RuntimeError> {
    install
        .runtime()
        .backend()
        .schema_version()
        .map_err(|error| {
            RuntimeError::Internal(format!(
                "project {:?}: schema version: {error}",
                install.project().name()
            ))
        })
}

/// Counts per layer, and the records that carry none of the three.
fn layer_counts(total: u64, layers: &[u64]) -> Value {
    let mut counts = Map::new();
    counts.insert("total".into(), json!(total));
    for (layer, count) in LAYERS.iter().zip(layers) {
        counts.insert((*layer).to_string(), json!(count));
    }
    counts.insert(
        "unlayered".into(),
        json!(total.saturating_sub(layers.iter().sum())),
    );
    Value::Object(counts)
}

fn now_micros() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_micros()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
