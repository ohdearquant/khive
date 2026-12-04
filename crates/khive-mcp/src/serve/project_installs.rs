//! Per-project installs (ADR-226 Decisions 1 and 3).
//!
//! Each registered project gets its own runtime over its own store file and a
//! registry holding the kg pack over that runtime alone, with the store brought
//! to the current schema here. The store is opened against the file identity
//! the registry recorded at load, and every pool acquisition checks that
//! identity again, so a file swapped in under the path is refused rather than
//! served. A project whose install fails is logged and left unserved, as a
//! rejected registry entry is; the server still boots.

use std::collections::HashMap;
use std::sync::Arc;

use khive_db::StorageBackend;
use khive_runtime::{
    BackendId, KhiveConfig, KhiveRuntime, PackRegistry, ProjectRegistry, RegisteredProject,
    RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};

use crate::server::{ProjectInstall, ProjectServing};

/// The packs a project install serves. The code verbs under `project` read the
/// entry's code map through the main registry, so no code pack is installed
/// over a project store.
const PROJECT_PACKS: &[&str] = &["kg"];

/// Load `khive_cfg`'s project registry against `main` and build one install
/// per registered project. `None` when the config registers no project.
pub(crate) fn project_serving_for(
    khive_cfg: &KhiveConfig,
    main: &KhiveRuntime,
) -> Option<Arc<ProjectServing>> {
    // Loading creates absent store files and installing opens each store as
    // a writer: work for the process that owns the stores, never for a client
    // that forwards to it.
    if super::is_forwarding_client() {
        return None;
    }
    let registry = ProjectRegistry::load_for_runtime(
        main,
        khive_cfg.project_root.as_deref(),
        &khive_cfg.projects,
    );
    if registry.is_empty() {
        return None;
    }
    let mut installs = Vec::with_capacity(registry.len());
    let mut unserved = Vec::new();
    for project in registry.iter() {
        match project_install_staged(project.clone(), main) {
            Ok(install) => installs.push(install),
            Err((stage, error)) => {
                tracing::warn!(
                    project = project.name(),
                    stage,
                    error = %format!("{error:#}"),
                    "project is registered but its install failed; it is not served"
                );
                unserved.push((project.name().to_string(), stage));
            }
        }
    }
    Some(Arc::new(
        ProjectServing::new(installs).with_unserved(unserved),
    ))
}

/// Build one project's install: its runtime, its kg registry, and its store at
/// the current schema. The runtime takes `main`'s configuration except for the
/// backend, the pack set and, for an entry that states `embed = false`, the
/// embedding models.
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
    let runtime = KhiveRuntime::try_from_backend(Arc::clone(&backend), config)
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
