//! The `project` selector on the graph verbs (ADR-226 Decision 3).
//!
//! A request carrying `project` on a project-capable verb is answered by that
//! project's own registry, which serves the kg pack over the project's store
//! file. The main store never answers it, except the code reads, which read
//! the registered code map, and `project` on any other verb is refused rather
//! than ignored. Until reader and contributor bindings exist,
//! every project request is a maintainer request: the caller's actor must be
//! listed in the entry's `maintainers`.
//!
//! `search` alone also takes `projects=[...]`, two to eight names. Each named
//! project's registry answers on its own and the ranked lists are fused by
//! rank; scores from different files are never compared, because text ranks
//! carry per-file term statistics. Each fused hit names its `project`.

use std::collections::BTreeMap;
use std::sync::Arc;

use khive_db::ConnectionPool;
use khive_runtime::{KhiveRuntime, RegisteredProject, RequestIdentity, VerbRegistry};
use khive_storage::note::NoteStatusSelector;
use serde_json::{json, Map, Value};

use super::batch_types::DispatchFailure;
use super::dispatch_helpers::dispatch_registry_search_inner;
use super::search_diagnostics::{
    op_success_from_registry_result, validated_search_text_mode, OpSuccess, SearchDegradation,
};

#[cfg(all(test, unix))]
#[path = "project_selector_tests.rs"]
mod tests;

/// Reads a project answers.
pub const PROJECT_READ_VERBS: &[&str] = &[
    "get",
    "list",
    "search",
    "resolve",
    "neighbors",
    "traverse",
    "context",
    "code.list",
    "code.search",
    "code.deps",
];

/// Proposal verbs a project answers.
pub const PROJECT_PROPOSAL_VERBS: &[&str] = &["propose", "withdraw", "review"];

/// Graph writes a project answers; maintainer only.
pub const PROJECT_WRITE_VERBS: &[&str] = &[
    "create",
    "update",
    "link",
    "delete",
    "restore",
    "merge",
    "apply_changeset",
];

/// The most names `search` takes in `projects`.
pub const MAX_SEARCH_PROJECTS: usize = 8;

const MIN_SEARCH_PROJECTS: usize = 2;
const CODE_VERBS: &[&str] = &["code.list", "code.search", "code.deps"];
const PACK_OWNED_KEYS: &[&str] = &["layer", "inbox_state"];
/// Attachment rows in a project store would be invisible to the main store's
/// blob sweep, so a request under `project` carries none.
const ATTACHMENT_KEYS: &[&str] = &["attachment", "attachments"];
const KEY_CHECKED_VERBS: &[&str] = &["create", "update", "propose", "apply_changeset"];
const CURATED_LAYER: &str = "curated";
/// Reciprocal-rank constant: a hit at rank `r` (from 1) contributes
/// `1 / (RANK_FUSION_K + r)`.
const RANK_FUSION_K: f64 = 60.0;

/// Whether `verb` takes the `project` selector.
pub fn is_project_capable(verb: &str) -> bool {
    project_capable_verbs().any(|listed| listed == verb)
}

fn project_capable_verbs() -> impl Iterator<Item = &'static str> {
    PROJECT_READ_VERBS
        .iter()
        .chain(PROJECT_PROPOSAL_VERBS)
        .chain(PROJECT_WRITE_VERBS)
        .copied()
}

fn project_capable_verbs_text() -> String {
    project_capable_verbs().collect::<Vec<_>>().join(", ")
}

/// One registered project as the server serves it: the validated entry, the
/// runtime over its store file, and a registry holding the kg pack over that
/// runtime alone.
pub struct ProjectInstall {
    project: RegisteredProject,
    runtime: Arc<KhiveRuntime>,
    registry: VerbRegistry,
}

impl ProjectInstall {
    /// Pair an entry with the runtime and registry built over its store.
    pub fn new(
        project: RegisteredProject,
        runtime: Arc<KhiveRuntime>,
        registry: VerbRegistry,
    ) -> Self {
        Self {
            project,
            runtime,
            registry,
        }
    }

    /// The validated registry entry.
    pub fn project(&self) -> &RegisteredProject {
        &self.project
    }

    /// The runtime over the project's store file.
    pub fn runtime(&self) -> &Arc<KhiveRuntime> {
        &self.runtime
    }

    /// The registry that answers requests naming this project.
    pub fn registry(&self) -> &VerbRegistry {
        &self.registry
    }
}

/// Every project a server serves, by name.
#[derive(Default)]
pub struct ProjectServing {
    installs: BTreeMap<String, ProjectInstall>,
    /// Registered projects whose install failed, with the stage that failed.
    unserved: BTreeMap<String, &'static str>,
}

impl ProjectServing {
    /// Index installs by project name. Names are unique because the registry
    /// rejects duplicates at load.
    pub fn new(installs: impl IntoIterator<Item = ProjectInstall>) -> Self {
        Self {
            installs: installs
                .into_iter()
                .map(|install| (install.project.name().to_string(), install))
                .collect(),
            unserved: BTreeMap::new(),
        }
    }

    /// Record registered projects that are not served, each with the install
    /// stage that failed, so a request naming one is answered as such.
    pub fn with_unserved(
        mut self,
        unserved: impl IntoIterator<Item = (String, &'static str)>,
    ) -> Self {
        self.unserved.extend(unserved);
        self
    }

    /// The install stage that failed for a registered project that is not
    /// served.
    pub fn unserved_stage(&self, name: &str) -> Option<&'static str> {
        self.unserved.get(name).copied()
    }

    /// The install serving `name`, if one is registered.
    pub fn get(&self, name: &str) -> Option<&ProjectInstall> {
        self.installs.get(name)
    }

    /// Registered project names in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.installs.keys().map(String::as_str)
    }

    /// Number of served projects.
    pub fn len(&self) -> usize {
        self.installs.len()
    }

    /// Whether no project is served.
    pub fn is_empty(&self) -> bool {
        self.installs.is_empty()
    }

    /// The pool of every served project store that is file-backed and
    /// writable, for the WAL checkpoint task and the session sweep.
    pub fn checkpoint_pools(&self) -> Vec<Arc<ConnectionPool>> {
        self.installs
            .values()
            .filter_map(|install| {
                let backend = install.runtime().backend();
                (backend.is_file_backed() && !backend.is_read_only()).then(|| backend.pool_arc())
            })
            .collect()
    }
}

/// Route a request that names `project` or `projects`.
///
/// `None` when the request names neither, or when the verb declares a
/// `project` parameter of its own (`git.digest` takes an anchor id there):
/// the main store answers as before. Otherwise the selector answers or
/// refuses, and the main registry is reached only for the code verbs, which
/// read the entry's registered code map.
pub(super) async fn dispatch_via_project(
    serving: Option<&ProjectServing>,
    main_registry: &VerbRegistry,
    tool: &str,
    args: &Value,
    identity: Option<&RequestIdentity>,
) -> Option<Result<OpSuccess, DispatchFailure>> {
    let fields = args.as_object()?;
    let has_project = fields.contains_key("project");
    let has_projects = fields.contains_key("projects");
    if !has_project && !has_projects {
        return None;
    }
    // help=true describes the verb; the registry answers it without a store.
    if fields.get("help").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    if !is_project_capable(tool) && declares_own_project_param(main_registry, tool) {
        return None;
    }
    Some(route(serving, main_registry, tool, fields, identity).await)
}

fn declares_own_project_param(registry: &VerbRegistry, tool: &str) -> bool {
    registry
        .all_verbs_with_names()
        .into_iter()
        .any(|(_, def)| def.name == tool && def.params.iter().any(|param| param.name == "project"))
}

async fn route(
    serving: Option<&ProjectServing>,
    main_registry: &VerbRegistry,
    tool: &str,
    fields: &Map<String, Value>,
    identity: Option<&RequestIdentity>,
) -> Result<OpSuccess, DispatchFailure> {
    if fields.contains_key("projects") {
        if tool != "search" {
            return Err(DispatchFailure::invalid_params(
                tool,
                format!("projects is taken by search alone, not by {tool}"),
            ));
        }
        if fields.contains_key("project") {
            return Err(DispatchFailure::invalid_params(
                tool,
                "pass project or projects, not both",
            ));
        }
        return fused_search(serving, main_registry, fields, identity).await;
    }
    if !is_project_capable(tool) {
        return Err(DispatchFailure::invalid_params(
            tool,
            format!(
                "project is not taken by {tool}; the verbs that take project are: {}",
                project_capable_verbs_text()
            ),
        ));
    }
    let install = admitted_install(serving, main_registry, tool, &fields["project"], identity)?;
    if KEY_CHECKED_VERBS.contains(&tool) {
        refuse_pack_owned_keys(tool, fields)?;
    }
    refuse_attachments(tool, fields)?;
    let mut args = fields.clone();
    args.remove("project");
    match tool {
        "create" => stamp_create(tool, &mut args)?,
        "apply_changeset" => stamp_changeset(tool, &mut args)?,
        _ => {}
    }
    if CODE_VERBS.contains(&tool) {
        return code_map_read(main_registry, tool, install, args, identity).await;
    }
    dispatch_on_registry(
        install.registry(),
        tool,
        Value::Object(args),
        identity,
        install.runtime().vector_arm_selected(),
    )
    .await
}

/// Resolve one project name and hold the caller to its maintainers.
fn admitted_install<'a>(
    serving: Option<&'a ProjectServing>,
    main_registry: &VerbRegistry,
    tool: &str,
    name: &Value,
    identity: Option<&RequestIdentity>,
) -> Result<&'a ProjectInstall, DispatchFailure> {
    let Some(name) = name.as_str() else {
        return Err(DispatchFailure::invalid_params(
            tool,
            "project must be a registered project name",
        ));
    };
    let Some(install) = serving.and_then(|serving| serving.get(name)) else {
        if let Some(stage) = serving.and_then(|serving| serving.unserved_stage(name)) {
            return Err(DispatchFailure::before_dispatch(
                tool,
                json!(format!(
                    "project {name:?} is registered, not served: its install failed at {stage}; \
                     the server log carries the error"
                )),
            ));
        }
        return Err(DispatchFailure::invalid_params(
            tool,
            format!("unknown project {name:?}"),
        ));
    };
    // The gate's rule: a request's identity decides even when it names no
    // actor; with no identity, the server's own actor stands.
    let actor = match identity {
        Some(identity) => identity.actor_id.as_deref(),
        None => main_registry.actor_id(),
    }
    .unwrap_or("local");
    if !install.project().is_maintainer(actor) {
        return Err(DispatchFailure::before_dispatch(
            tool,
            json!(format!(
                "permission denied for verb {tool:?}: project {name:?} is served to its \
                 maintainers on this channel, and {actor:?} does not hold the maintainer role"
            )),
        ));
    }
    Ok(install)
}

/// `layer` and `inbox_state` are written by the projects pack alone, so a
/// caller naming either in any properties object is refused.
fn refuse_pack_owned_keys(tool: &str, fields: &Map<String, Value>) -> Result<(), DispatchFailure> {
    let mut found = None;
    for (name, value) in fields {
        if name == "delta" {
            if let Some(delta) = value.as_str() {
                for line in delta.lines() {
                    if let Ok(op) = serde_json::from_str::<Value>(line) {
                        found = found.or_else(|| pack_owned_key_in(&op));
                    }
                }
            }
        } else if name == "properties" {
            found = found.or_else(|| pack_owned_key_in_properties(value));
        } else {
            found = found.or_else(|| pack_owned_key_in(value));
        }
    }
    match found {
        Some(key) => Err(DispatchFailure::invalid_params(
            tool,
            format!(
                "{key} is written by the projects pack and is refused in a caller's properties"
            ),
        )),
        None => Ok(()),
    }
}

fn refuse_attachments(tool: &str, fields: &Map<String, Value>) -> Result<(), DispatchFailure> {
    let in_items = fields
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object);
    let found = std::iter::once(fields).chain(in_items).find_map(|record| {
        ATTACHMENT_KEYS
            .iter()
            .find(|key| record.contains_key(**key))
    });
    match found {
        Some(key) => Err(DispatchFailure::invalid_params(
            tool,
            format!("{key} is not taken with project; a project store holds no attachments"),
        )),
        None => Ok(()),
    }
}

fn pack_owned_key_in(value: &Value) -> Option<&'static str> {
    match value {
        Value::Object(map) => map.iter().find_map(|(name, inner)| {
            if name == "properties" {
                pack_owned_key_in_properties(inner).or_else(|| pack_owned_key_in(inner))
            } else {
                pack_owned_key_in(inner)
            }
        }),
        Value::Array(items) => items.iter().find_map(pack_owned_key_in),
        _ => None,
    }
}

fn pack_owned_key_in_properties(value: &Value) -> Option<&'static str> {
    let parsed;
    let map = match value {
        Value::Object(map) => map,
        Value::String(text) => {
            parsed = serde_json::from_str::<Value>(text).ok()?;
            parsed.as_object()?
        }
        _ => return None,
    };
    PACK_OWNED_KEYS
        .iter()
        .copied()
        .find(|key| map.contains_key(*key))
}

/// A maintainer `create` lands in the curated layer: the singleton record and
/// each bulk item. A record whose `properties` is not an object, an `items`
/// that is not a list, and an item that is not an object are refused here, so
/// no create reaches the store without its layer.
fn stamp_create(tool: &str, args: &mut Map<String, Value>) -> Result<(), DispatchFailure> {
    match args.get_mut("items") {
        None | Some(Value::Null) => stamp_properties(tool, args),
        Some(Value::Array(items)) => {
            for (index, item) in items.iter_mut().enumerate() {
                let Value::Object(item) = item else {
                    return Err(DispatchFailure::invalid_params(
                        tool,
                        format!("items[{index}] is not an object"),
                    ));
                };
                stamp_properties(tool, item)?;
            }
            Ok(())
        }
        Some(_) => Err(DispatchFailure::invalid_params(
            tool,
            "items must be a list of records",
        )),
    }
}

fn stamp_properties(tool: &str, record: &mut Map<String, Value>) -> Result<(), DispatchFailure> {
    let mut properties = match record.remove("properties") {
        Some(Value::Object(map)) => map,
        Some(Value::String(text)) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            _ => return Err(properties_not_an_object(tool)),
        },
        Some(Value::Null) | None => Map::new(),
        Some(_) => return Err(properties_not_an_object(tool)),
    };
    properties.insert("layer".to_string(), json!(CURATED_LAYER));
    record.insert("properties".to_string(), Value::Object(properties));
    Ok(())
}

fn properties_not_an_object(tool: &str) -> DispatchFailure {
    DispatchFailure::invalid_params(
        tool,
        "properties must be an object under project, so the record can carry its layer",
    )
}

/// Each `create` operation of a maintainer change-set lands in the curated
/// layer. The envelope line and every other operation are kept as written.
fn stamp_changeset(tool: &str, args: &mut Map<String, Value>) -> Result<(), DispatchFailure> {
    let Some(Value::String(delta)) = args.get("delta") else {
        return Ok(());
    };
    let mut lines = Vec::new();
    for (index, line) in delta.lines().enumerate() {
        if index == 0 {
            lines.push(line.to_string());
            continue;
        }
        let mut op: Value = serde_json::from_str(line).map_err(|error| {
            DispatchFailure::invalid_params(
                tool,
                format!("delta line {} is not one JSON object: {error}", index + 1),
            )
        })?;
        if op.get("op").and_then(Value::as_str) == Some("create") {
            let Some(Value::Object(target)) = op.get_mut("target") else {
                return Err(DispatchFailure::invalid_params(
                    tool,
                    format!(
                        "delta line {}: a create's target must be an object",
                        index + 1
                    ),
                ));
            };
            let properties = target
                .entry("properties")
                .or_insert_with(|| Value::Object(Map::new()));
            if properties.is_null() {
                *properties = Value::Object(Map::new());
            }
            let Value::Object(properties) = properties else {
                return Err(DispatchFailure::invalid_params(
                    tool,
                    format!(
                        "delta line {}: a create's target.properties must be an object under \
                         project, so the record can carry its layer",
                        index + 1
                    ),
                ));
            };
            properties.insert("layer".to_string(), json!(CURATED_LAYER));
        }
        lines.push(op.to_string());
    }
    let mut stamped = lines.join("\n");
    if delta.ends_with('\n') {
        stamped.push('\n');
    }
    args.insert("delta".to_string(), Value::String(stamped));
    Ok(())
}

/// The code verbs under `project` read the entry's registered code map, and
/// no other: a caller's `map` is refused, and an entry naming no map refuses.
async fn code_map_read(
    main_registry: &VerbRegistry,
    tool: &str,
    install: &ProjectInstall,
    mut args: Map<String, Value>,
    identity: Option<&RequestIdentity>,
) -> Result<OpSuccess, DispatchFailure> {
    if args.contains_key("map") {
        return Err(DispatchFailure::invalid_params(
            tool,
            "map is not taken with project; the project's own code_map is read",
        ));
    }
    let Some(map) = install.project().code_map() else {
        return Err(DispatchFailure::invalid_params(
            tool,
            format!("project {:?} names no code_map", install.project().name()),
        ));
    };
    args.insert("map".to_string(), json!(map));
    dispatch_on_registry(main_registry, tool, Value::Object(args), identity, false).await
}

/// Dispatch on one registry the way the server dispatches on its own: search
/// through the scoped search entry point, everything else through the
/// registry, both wrapped as the server wraps them.
async fn dispatch_on_registry(
    registry: &VerbRegistry,
    tool: &str,
    args: Value,
    identity: Option<&RequestIdentity>,
    vector_selected: bool,
) -> Result<OpSuccess, DispatchFailure> {
    let is_help = args.get("help").and_then(Value::as_bool).unwrap_or(false);
    if tool == "search" && !is_help {
        if let Some(result) =
            dispatch_registry_search_inner(registry, tool, &args, identity, vector_selected).await
        {
            return result;
        }
    }
    let search_args = (tool == "search" && !is_help).then(|| args.clone());
    match registry
        .dispatch_with_disposition(tool, args, identity.cloned())
        .await
    {
        Ok(result) => {
            let text_mode = match search_args.as_ref() {
                Some(args) => validated_search_text_mode(args, registry).map_err(|error| {
                    DispatchFailure::before_dispatch(tool, json!(error.to_string()))
                })?,
                None => "all_terms",
            };
            Ok(op_success_from_registry_result(
                tool,
                is_help,
                result,
                vector_selected,
                text_mode,
            ))
        }
        Err(error) => Err(DispatchFailure::from_dispatch(tool, error)),
    }
}

/// `search` over two to eight projects: each project's registry answers on its
/// own, and the ranked lists are fused by reciprocal rank.
async fn fused_search(
    serving: Option<&ProjectServing>,
    main_registry: &VerbRegistry,
    fields: &Map<String, Value>,
    identity: Option<&RequestIdentity>,
) -> Result<OpSuccess, DispatchFailure> {
    let tool = "search";
    let Some(Value::Array(names)) = fields.get("projects") else {
        return Err(DispatchFailure::invalid_params(
            tool,
            "projects must be a list of registered project names",
        ));
    };
    if names.len() < MIN_SEARCH_PROJECTS || names.len() > MAX_SEARCH_PROJECTS {
        return Err(DispatchFailure::invalid_params(
            tool,
            format!(
                "projects takes {MIN_SEARCH_PROJECTS} to {MAX_SEARCH_PROJECTS} names; {} were given",
                names.len()
            ),
        ));
    }
    if fields.get("offset").is_some_and(|offset| !offset.is_null()) {
        return Err(DispatchFailure::invalid_params(
            tool,
            "offset is not taken with projects: each project would skip it before the fusion, \
             so a second page would not continue the first; raise limit instead",
        ));
    }
    let mut installs: Vec<&ProjectInstall> = Vec::with_capacity(names.len());
    for name in names {
        let install = admitted_install(serving, main_registry, tool, name, identity)?;
        if installs
            .iter()
            .any(|seen| seen.project().name() == install.project().name())
        {
            return Err(DispatchFailure::invalid_params(
                tool,
                format!(
                    "project {:?} is named twice in projects",
                    install.project().name()
                ),
            ));
        }
        installs.push(install);
    }
    let mut args = fields.clone();
    args.remove("projects");
    let mut lists = Vec::with_capacity(installs.len());
    let mut disclosure: Option<(NoteStatusSelector, u64)> = None;
    for install in &installs {
        let answered = dispatch_on_registry(
            install.registry(),
            tool,
            Value::Object(args.clone()),
            identity,
            install.runtime().vector_arm_selected(),
        )
        .await?;
        // Every project answers the same validated request, so the selector
        // agrees; the dropped counts add up, as the coordinator's do.
        if let Some((selector, dropped)) = answered.note_status_disclosure {
            let total = disclosure.map_or(0, |(_, seen)| seen);
            disclosure = Some((selector, total.saturating_add(dropped)));
        }
        let Value::Array(hits) = answered.result else {
            return Err(DispatchFailure::before_dispatch(
                tool,
                json!(format!(
                    "search on project {:?} did not answer with a list of hits",
                    install.project().name()
                )),
            ));
        };
        lists.push((install.project().name(), hits));
    }
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|limit| usize::try_from(limit).ok())
        // No limit: every hit each project returned under its own default.
        .unwrap_or_else(|| lists.iter().map(|(_, hits)| hits.len()).sum());
    let fused = Value::Array(fuse_by_rank(lists, limit));
    let text_mode = validated_search_text_mode(&Value::Object(args), main_registry)
        .map_err(|error| DispatchFailure::before_dispatch(tool, json!(error.to_string())))?;
    let vector_selected = installs
        .iter()
        .any(|install| install.runtime().vector_arm_selected());
    Ok(OpSuccess {
        degradation: SearchDegradation::complete(&fused, vector_selected).with_text_mode(text_mode),
        result: fused,
        note_status_disclosure: disclosure,
    })
}

/// Reciprocal-rank fusion over per-project hit lists. Each hit keeps its own
/// fields and gains `project`. Ties keep the order of `projects`, then rank.
fn fuse_by_rank(lists: Vec<(&str, Vec<Value>)>, limit: usize) -> Vec<Value> {
    let mut scored: Vec<(f64, usize, usize, Value)> = Vec::new();
    for (list_index, (project, hits)) in lists.into_iter().enumerate() {
        for (rank, mut hit) in hits.into_iter().enumerate() {
            if let Value::Object(fields) = &mut hit {
                fields.insert("project".to_string(), json!(project));
            }
            let rank_from_one = rank as f64 + 1.0;
            scored.push((1.0 / (RANK_FUSION_K + rank_from_one), rank, list_index, hit));
        }
    }
    scored.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, _, hit)| hit)
        .collect()
}
