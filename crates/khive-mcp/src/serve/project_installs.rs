//! Per-project installs (ADR-226 Decisions 1 and 3).
//!
//! Each registered project gets its own runtime over its own store file and a
//! registry holding the kg pack over that runtime alone, with the store brought
//! to the current schema here. The store is opened against the file identity
//! the registry recorded at load, and every pool acquisition checks that
//! identity again, so a file swapped in under the path is refused rather than
//! served. A project whose install fails is logged and left unserved, as a
//! rejected registry entry is; the server still boots. Writing the project's
//! own entity, below, is not part of the install: a failure there is logged
//! and the project is served.
//!
//! Each served project's store holds one `project` entity in the curated
//! layer, and the main store holds one `project` entity per registered
//! project, carrying its name and repository slug and nothing read from the
//! project store. Both are found by kind and name, or created at boot. The
//! server never deletes either: an entry removed from the configuration
//! leaves its main-store entity as it was, and the entry added back finds it
//! again.
//!
//! Nor does the server bring one back. An anchor a maintainer deleted stays
//! deleted: the boot finds the deleted row under the id it derives, leaves
//! it as it is, and serves the project. Restoring the entity brings it back;
//! an anchor purged outright is created again at the next boot. Two live
//! `project` entities whose names match this project's, ignoring case, are
//! left as they are: the boot neither picks one nor writes a third, and
//! serves the project.

use std::collections::HashMap;
use std::sync::Arc;

use khive_db::StorageBackend;
use khive_runtime::operations::EntityClaimSpec;
use khive_runtime::{
    BackendId, KhiveConfig, KhiveRuntime, PackRegistry, ProjectInstall, ProjectRegistry,
    ProjectServing, RegisteredProject, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::PageRequest;
use khive_storage::EntityFilter;
use serde_json::{json, Value};
use uuid::Uuid;

/// The packs a project install serves. The code verbs under `project` read the
/// entry's code map through the main registry, so no code pack is installed
/// over a project store.
const PROJECT_PACKS: &[&str] = &["kg"];

/// The entity kind that stands for a project in a store.
const PROJECT_KIND: &str = "project";
/// The tag on a project entity the server created.
const ANCHOR_TAG: &str = "project-anchor";

/// Load `khive_cfg`'s project registry against `main`, build one install per
/// registered project, and record them on `main` once, where the server and
/// the projects pack read them. `None` when the config registers no project.
///
/// Each caller fills the runtime it has just built, and a new runtime starts
/// with an empty record, so a rebuilt server or another server in the same
/// process fills its own.
pub(crate) async fn project_serving_for(
    khive_cfg: &KhiveConfig,
    main: &KhiveRuntime,
) -> anyhow::Result<Option<Arc<ProjectServing>>> {
    // Loading creates absent store files and installing opens each store as
    // a writer: work for the process that owns the stores, never for a client
    // that forwards to it.
    if super::is_forwarding_client() {
        return Ok(None);
    }
    let registry = ProjectRegistry::load_for_runtime(
        main,
        khive_cfg.project_root.as_deref(),
        &khive_cfg.projects,
    );
    if registry.is_empty() {
        return Ok(None);
    }
    let mut installs = Vec::with_capacity(registry.len());
    let mut unserved = Vec::new();
    for project in registry.iter() {
        match project_install_staged(project.clone(), main) {
            Ok(install) => {
                // The anchor is a record about the project, not a condition
                // of serving it: a store the boot cannot anchor, such as one
                // holding two project entities of this name, is still served.
                if let Err(error) = anchor_in_project(&install).await {
                    tracing::warn!(
                        project = project.name(),
                        error = %format!("{error:#}"),
                        "the project store's own entity for this project was not written; the project is still served"
                    );
                }
                installs.push(install);
            }
            Err((stage, error)) => {
                tracing::warn!(
                    project = project.name(),
                    stage,
                    error = %format!("{error:#}"),
                    "project is registered but its install failed; it is not served"
                );
                unserved.push((project.clone(), stage));
            }
        }
        if let Err(error) = anchor_in_main(main, project).await {
            tracing::warn!(
                project = project.name(),
                error = %format!("{error:#}"),
                "the main store's entity for this project was not written"
            );
        }
    }
    let serving = Arc::new(ProjectServing::new(installs).with_unserved(unserved));
    main.set_project_serving(Arc::clone(&serving))
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(Some(serving))
}

/// The project's own entity, in its store's curated layer.
async fn anchor_in_project(install: &ProjectInstall) -> anyhow::Result<()> {
    let project = install.project();
    find_or_create_project_entity(
        install.runtime(),
        project.name(),
        json!({"layer": "curated", "repo": project.repo()}),
    )
    .await
}

/// The main store's entity for a registered project: its name and
/// repository slug, nothing read from the project store.
async fn anchor_in_main(main: &KhiveRuntime, project: &RegisteredProject) -> anyhow::Result<()> {
    find_or_create_project_entity(main, project.name(), json!({"repo": project.repo()})).await
}

/// Find the live `project` entity named `name` in `runtime`'s default
/// namespace, or create it with `properties`. A read-only store is only
/// read. Two live entities of that kind and name are refused rather than
/// one picked.
pub(crate) async fn find_or_create_project_entity(
    runtime: &KhiveRuntime,
    name: &str,
    properties: Value,
) -> anyhow::Result<()> {
    let token = runtime.authorize(runtime.config().default_namespace.clone())?;
    let namespace = token.namespace().as_str().to_string();
    // `names_ci` answers one row per name, so it never shows a second entity
    // of the same name. A name prefix lists every row the name begins,
    // ASCII-case-insensitively, with the exact matches first, so two
    // entities of this name are both on a page of two.
    let found: Vec<_> = runtime
        .entities(&token)?
        .query_entities_count_free(
            &namespace,
            EntityFilter {
                kinds: vec![PROJECT_KIND.into()],
                name_prefix: Some(name.into()),
                namespaces: vec![namespace.clone()],
                ..EntityFilter::default()
            },
            PageRequest {
                offset: 0,
                limit: 2,
            },
        )
        .await?
        .items
        .into_iter()
        .filter(|entity| entity.name.eq_ignore_ascii_case(name))
        .collect();
    match found.as_slice() {
        [] => {}
        [_] => return Ok(()),
        [first, second, ..] => anyhow::bail!(
            "two live {PROJECT_KIND} entities are named {name:?} in {namespace:?}: {} {:?} and {} {:?}",
            first.id,
            first.name,
            second.id,
            second.name
        ),
    }
    if runtime.is_read_only() {
        return Ok(());
    }
    let seed = Uuid::new_v5(&Uuid::NAMESPACE_URL, b"khive:project-anchor:v1");
    let id = Uuid::new_v5(&seed, format!("{namespace}\u{0}{name}").as_bytes());
    // A deleted anchor stays deleted: the claim would refuse it, and the
    // project is served without it.
    if runtime
        .get_entity_including_deleted(&token, id)
        .await?
        .is_some_and(|entity| entity.deleted_at.is_some())
    {
        return Ok(());
    }
    runtime
        .claim_entity_if_absent(
            &token,
            EntityClaimSpec {
                id,
                kind: PROJECT_KIND.into(),
                entity_type: None,
                name: name.into(),
                description: None,
                properties: Some(properties),
                tags: vec![ANCHOR_TAG.into()],
                identity_tag: ANCHOR_TAG.into(),
            },
        )
        .await?;
    Ok(())
}

/// Build one project's install: its runtime, its kg registry, and its store at
/// the current schema. The runtime takes `main`'s configuration except for the
/// backend, the pack set and, for an entry that states `embed = false`, the
/// embedding models. Enabled installs share the main runtime's model instances;
/// their vector stores and core-routed graph remain in the project backend.
pub fn project_install(
    project: RegisteredProject,
    main: &KhiveRuntime,
) -> anyhow::Result<ProjectInstall> {
    project_install_staged(project, main).map_err(|(_, error)| error)
}

/// [`project_install`], with the stage that failed: the selector names it to a
/// caller who asks for a project that is registered but not served, and the
/// server log carries the error beside it.
fn project_install_staged(
    project: RegisteredProject,
    main: &KhiveRuntime,
) -> Result<ProjectInstall, (&'static str, anyhow::Error)> {
    let mut config = main.config().clone();
    config.backend_id =
        BackendId::parse(format!("project:{}", project.name())).map_err(at("backend id"))?;
    config.packs = PROJECT_PACKS
        .iter()
        .map(|pack| (*pack).to_string())
        .collect();
    config.db_path = Some(project.path().to_path_buf());
    if !project.embed() {
        config.disable_embedding_models();
    }
    let backend =
        open_project_store(&project, &mut config, main.is_read_only()).map_err(at("store open"))?;
    // A store the registry created is empty: bring it to the current core
    // schema. A read-only store must already be current.
    backend.prepare_core_schema().map_err(|error| {
        (
            "core schema",
            anyhow::anyhow!("project core schema: {error}"),
        )
    })?;
    let backend = Arc::new(backend);
    // The project store is its own graph: the kg pack's core-routed records
    // (ADR-073) land in it, never in the main store. Attachment rows would be
    // invisible to the main store's blob sweep, so the selector refuses
    // attachment arguments under `project`.
    let runtime = if project.embed() {
        KhiveRuntime::try_from_backend_with_shared_embedders(Arc::clone(&backend), config, main)
    } else {
        KhiveRuntime::try_from_backend(Arc::clone(&backend), config)
    }
    .map_err(at("runtime"))?
    .with_core_backend(backend);
    let registry = kg_registry_over(&runtime).map_err(at("kg registry"))?;
    Ok(ProjectInstall::new(project, Arc::new(runtime), registry))
}

fn at<E: Into<anyhow::Error>>(
    stage: &'static str,
) -> impl FnOnce(E) -> (&'static str, anyhow::Error) {
    move |error| (stage, error.into())
}

/// A registry holding the project packs over `runtime` alone, with
/// `runtime`'s store brought to the current schema.
pub(crate) fn kg_registry_over(runtime: &KhiveRuntime) -> anyhow::Result<VerbRegistry> {
    let mut builder = VerbRegistryBuilder::new();
    builder.with_gate(runtime.config().gate.clone());
    builder.with_default_namespace(runtime.config().default_namespace.as_str());
    builder.with_visible_namespaces(runtime.config().visible_namespaces.clone());
    builder.with_owned_namespaces(runtime.config().owned_namespaces.clone());
    builder.with_actor_id(runtime.config().actor_id.clone());
    if runtime.is_read_only() {
        builder.with_read_only_audit_store();
    } else {
        builder.with_runtime_event_store(runtime)?;
    }
    let packs: Vec<String> = PROJECT_PACKS
        .iter()
        .map(|pack| (*pack).to_string())
        .collect();
    PackRegistry::register_packs_with_runtimes(&packs, &HashMap::new(), runtime, &mut builder)
        .map_err(|error| anyhow::anyhow!("project pack registration: {error}"))?;
    let registry = builder
        .build()
        .map_err(|error| anyhow::anyhow!("project registry build: {error}"))?;
    registry
        .apply_schema_plans_with_map(&HashMap::new(), runtime.backend())
        .map_err(|error| anyhow::anyhow!("project schema: {error}"))?;
    Ok(registry)
}

/// Open the project's store as the file the registry recorded, and no other.
#[cfg(any(unix, windows))]
fn open_project_store(
    project: &RegisteredProject,
    config: &mut RuntimeConfig,
    read_only: bool,
) -> anyhow::Result<StorageBackend> {
    let wal_ceiling = config.resolve_wal_ceiling_policy(read_only)?;
    let backend = if read_only {
        StorageBackend::sqlite_with_claimed_file_identity(
            project.path(),
            None,
            wal_ceiling,
            true,
            project.identity(),
        )?
    } else {
        let disk_guard = config.resolve_disk_guard_policy(false)?.ok_or_else(|| {
            anyhow::anyhow!("a writable project store needs a resolved disk policy")
        })?;
        let volume_lock_dir = khive_db::require_volume_lock_dir(config.volume_lock_dir.clone())?;
        StorageBackend::sqlite_with_claimed_file_identity_and_policies(
            project.path(),
            None,
            wal_ceiling,
            project.identity(),
            disk_guard,
            volume_lock_dir,
        )?
    };
    Ok(backend)
}

/// This platform records no file identity, so the registry admits no project
/// and nothing reaches here.
#[cfg(not(any(unix, windows)))]
fn open_project_store(
    project: &RegisteredProject,
    _config: &mut RuntimeConfig,
    _read_only: bool,
) -> anyhow::Result<StorageBackend> {
    anyhow::bail!(
        "project {:?}: this platform records no file identity",
        project.name()
    )
}
