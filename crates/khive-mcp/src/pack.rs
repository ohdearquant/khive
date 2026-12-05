//! Pack registration helpers for `khive-mcp`.
//!
//! Force-references one public symbol per pack crate so the linker includes their
//! `inventory::submit!` constructors in the final binary. To add a new pack: add
//! the crate as a dependency and add a `pub use` line referencing any public type.

pub use khive_runtime::{KhiveRuntime, PackRegistry, VerbRegistryBuilder};

// Force-link pack crates so their `inventory::submit!` constructors are
// included by the linker. These are the only direct references to the pack
// crate types inside `khive-mcp`. A pack that is an optional feature (agent,
// telemetry, web, moodboard) takes a `#[cfg(feature = ...)]` on its line.
#[cfg(feature = "pack-agent")]
#[doc(hidden)]
pub use khive_pack_agent::AgentPack as _AgentPack;
#[doc(hidden)]
pub use khive_pack_blob::BlobPack as _BlobPack;
#[doc(hidden)]
pub use khive_pack_brain::BrainPack as _BrainPack;
#[doc(hidden)]
pub use khive_pack_charter::CharterPack as _CharterPack;
#[doc(hidden)]
pub use khive_pack_code::CodePack as _CodePack;
#[doc(hidden)]
pub use khive_pack_comm::CommPack as _CommPack;
#[doc(hidden)]
pub use khive_pack_exec::ExecPack as _ExecPack;
#[doc(hidden)]
pub use khive_pack_forms::FormsPack as _FormsPack;
#[doc(hidden)]
pub use khive_pack_git::GitPack as _GitPack;
#[doc(hidden)]
pub use khive_pack_gtd::GtdPack as _GtdPack;
#[doc(hidden)]
pub use khive_pack_kg::KgPack as _KgPack;
#[doc(hidden)]
pub use khive_pack_knowledge::KnowledgePack as _KnowledgePack;
#[doc(hidden)]
pub use khive_pack_memory::MemoryPack as _MemoryPack;
#[cfg(feature = "pack-moodboard")]
#[doc(hidden)]
pub use khive_pack_moodboard::MoodboardPack as _MoodboardPack;
#[doc(hidden)]
pub use khive_pack_operation::OperationPack as _OperationPack;
#[doc(hidden)]
pub use khive_pack_projects::ProjectsPack as _ProjectsPack;
#[doc(hidden)]
pub use khive_pack_schedule::SchedulePack as _SchedulePack;
#[doc(hidden)]
pub use khive_pack_session::SessionPack as _SessionPack;
#[cfg(feature = "pack-telemetry")]
#[doc(hidden)]
pub use khive_pack_telemetry::TelemetryPack as _TelemetryPack;
#[doc(hidden)]
pub use khive_pack_tool::ToolPack as _ToolPack;
#[cfg(feature = "pack-web")]
#[doc(hidden)]
pub use khive_pack_web::WebPack as _WebPack;
#[doc(hidden)]
pub use khive_pack_workspace::WorkspacePack as _WorkspacePack;
