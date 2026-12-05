//! The projects pack: what each project store this server serves holds.
//!
//! The server builds one install per registered project at boot and records
//! them once on the main runtime (ADR-226 Decision 3); this pack reads that
//! record. Until bindings exist every verb here is a maintainer verb: a caller
//! sees only the projects whose `maintainers` list it.

mod handlers;
mod pack;

use khive_runtime::KhiveRuntime;
use khive_types::{HandlerDef, Pack};

/// Canonical pack name, shared by the factory and `PackFactory::name()`.
pub(crate) const PACK_NAME: &str = "projects";

/// The projects pack, bound to the main runtime.
pub struct ProjectsPack {
    runtime: KhiveRuntime,
}

impl Pack for ProjectsPack {
    const NAME: &'static str = PACK_NAME;
    const NOTE_KINDS: &'static [&'static str] = &[];
    const ENTITY_KINDS: &'static [&'static str] = &[];
    const HANDLERS: &'static [HandlerDef] = &pack::PROJECTS_HANDLERS;
    const REQUIRES: &'static [&'static str] = &["kg"];
}

impl ProjectsPack {
    /// Bind the pack to the main runtime, where the server records the
    /// projects it serves.
    pub fn new(runtime: KhiveRuntime) -> Self {
        Self { runtime }
    }

    pub(crate) fn runtime(&self) -> &KhiveRuntime {
        &self.runtime
    }
}
