//! The shared project-preparation boundary after a layout's store boot and admission.

use std::sync::Arc;

use khive_runtime::{KhiveConfig, KhiveRuntime, ProjectServing};

/// Both layouts call this after their existing store repair/admission, before constructing the
/// serving server. The runtime owns the resulting serving; constructors read it automatically.
/// A repeat is refused before any registry load, project open, or anchor write.
pub(super) async fn prepare_projects_for_server(
    config: &KhiveConfig,
    runtime: &KhiveRuntime,
) -> anyhow::Result<()> {
    if super::is_forwarding_client() {
        return Ok(());
    }
    if runtime.project_serving().is_some() {
        anyhow::bail!("the projects this server serves are already recorded on this runtime; they are set once at boot");
    }
    let serving = super::project_installs::project_serving_for(config, runtime).await?;
    if serving.is_none() && !config.projects.is_empty() {
        // Every entry may have been rejected and logged by the registry. Record completion
        // without treating those per-entry refusals as a new whole-server boot failure.
        runtime.set_project_serving(Arc::new(ProjectServing::default()))?;
    }
    Ok(())
}
