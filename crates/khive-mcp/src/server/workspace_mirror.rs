//! Workspace mirror lifetime is owned by the persistent daemon's post-bind callback.

use super::KhiveMcpServer;

impl KhiveMcpServer {
    pub(crate) fn start_workspace_mirror(&self) {
        let Some(host) = self
            .registry
            .pack_host_state::<khive_pack_workspace::WorkspaceMirrorHost>("workspace")
        else {
            return;
        };
        let service = match host.prepare() {
            Ok(Some(service)) => service,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(
                    error = %khive_runtime::secret_gate::bounded_masked_log_text(&error.to_string()),
                    "workspace mirror not started"
                );
                return;
            }
        };
        let registry = self.registry.clone();
        let shutdown = khive_runtime::daemon_shutdown_token();
        khive_runtime::track_named_background_task("workspace_mirror", async move {
            service.run(registry, shutdown.cancelled_owned()).await;
        });
    }
}
