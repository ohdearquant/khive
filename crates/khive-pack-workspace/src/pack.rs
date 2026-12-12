//! Workspace pack registration and runtime adapter.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use khive_runtime::pack::PackRuntime;
use khive_runtime::{KhiveRuntime, KindHook, NamespaceToken, RuntimeError, VerbRegistry};
use khive_types::{EdgeEndpointRule, HandlerDef, Pack};

use crate::hook::WorkspaceHook;
use crate::service::WorkspaceMirrorHost;
use crate::vocab::{ENTITY_KINDS, WORKSPACE_EDGE_RULES};

/// Vocabulary-only workspace pack with five membership rules and no verbs.
///
/// See `crates/khive-pack-workspace/docs/api/workspace-registration.md`.
pub struct WorkspacePack {
    mirror: Arc<WorkspaceMirrorHost>,
}

impl Pack for WorkspacePack {
    const NAME: &'static str = "workspace";
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = ENTITY_KINDS;
    const HANDLERS: &'static [HandlerDef] = &[];
    const EDGE_RULES: &'static [EdgeEndpointRule] = &WORKSPACE_EDGE_RULES;
    const REQUIRES: &'static [&'static str] = &["kg", "git", "gtd", "session"];
    const SCHEMA_PLAN: Option<khive_types::PackSchemaPlan> = Some(khive_types::PackSchemaPlan {
        pack: "workspace",
        statements: &["CREATE TABLE IF NOT EXISTS workspace_mirror_cursor (
            path TEXT PRIMARY KEY,
            last_mtime INTEGER,
            last_hash TEXT,
            last_synced_at INTEGER
        )"],
        postgres: &[],
    });
}

impl WorkspacePack {
    /// Bind the vocabulary-only workspace pack to `runtime`.
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self {
            mirror: Arc::new(WorkspaceMirrorHost::new(runtime)),
        }
    }
}

struct WorkspacePackFactory;

impl khive_runtime::PackFactory for WorkspacePackFactory {
    khive_runtime::pack_factory_metadata!(WorkspacePack);

    fn intentionally_verbless(&self) -> bool {
        true
    }

    fn create(&self, runtime: KhiveRuntime) -> Box<dyn khive_runtime::PackRuntime> {
        Box::new(WorkspacePack::new(runtime))
    }
}

inventory::submit! { khive_runtime::PackRegistration(&WorkspacePackFactory) }

#[async_trait]
impl PackRuntime for WorkspacePack {
    khive_runtime::pack_runtime_metadata!();

    fn host_state(&self) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        Some(self.mirror.clone())
    }

    fn kind_hook(&self, kind: &str) -> Option<Arc<dyn KindHook>> {
        match kind {
            "workspace" => Some(Arc::new(WorkspaceHook)),
            _ => None,
        }
    }

    async fn dispatch(
        &self,
        verb: &str,
        _params: Value,
        _registry: &VerbRegistry,
        _token: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        Err(RuntimeError::InvalidInput(format!(
            "workspace pack does not handle verb {verb:?}; v0 exposes no verbs, use the \
             generic create/link KG verbs"
        )))
    }
}
