//! Pack registration helpers for `khive-mcp`.
//!
//! Force-references one public symbol per pack crate so the linker includes their
//! `inventory::submit!` constructors in the final binary. To add a new pack: add
//! the crate as a dependency and add a `pub use` line referencing any public type.

pub use khive_runtime::{KhiveRuntime, PackRegistry, VerbRegistryBuilder};

// Force-link pack crates so their `inventory::submit!` constructors are
// included by the linker. Optional pack anchors follow their Cargo features.
#[cfg(feature = "pack-agent")]
#[doc(hidden)]
pub use khive_pack_agent::AgentPack as _AgentPack;
#[cfg(feature = "pack-blob")]
#[doc(hidden)]
pub use khive_pack_blob::BlobPack as _BlobPack;
#[cfg(feature = "pack-brain")]
#[doc(hidden)]
pub use khive_pack_brain::BrainPack as _BrainPack;
#[cfg(feature = "pack-charter")]
#[doc(hidden)]
pub use khive_pack_charter::CharterPack as _CharterPack;
#[cfg(feature = "pack-code")]
#[doc(hidden)]
pub use khive_pack_code::CodePack as _CodePack;
#[cfg(feature = "pack-comm")]
#[doc(hidden)]
pub use khive_pack_comm::CommPack as _CommPack;
#[cfg(feature = "pack-exec")]
#[doc(hidden)]
pub use khive_pack_exec::ExecPack as _ExecPack;
#[cfg(feature = "pack-forms")]
#[doc(hidden)]
pub use khive_pack_forms::FormsPack as _FormsPack;
#[cfg(feature = "pack-git")]
#[doc(hidden)]
pub use khive_pack_git::GitPack as _GitPack;
#[cfg(feature = "pack-gtd")]
#[doc(hidden)]
pub use khive_pack_gtd::GtdPack as _GtdPack;
#[doc(hidden)]
pub use khive_pack_kg::KgPack as _KgPack;
#[cfg(feature = "pack-knowledge")]
#[doc(hidden)]
pub use khive_pack_knowledge::KnowledgePack as _KnowledgePack;
#[cfg(feature = "pack-memory")]
#[doc(hidden)]
pub use khive_pack_memory::MemoryPack as _MemoryPack;
#[cfg(feature = "pack-moodboard")]
#[doc(hidden)]
pub use khive_pack_moodboard::MoodboardPack as _MoodboardPack;
#[cfg(feature = "pack-operation")]
#[doc(hidden)]
pub use khive_pack_operation::OperationPack as _OperationPack;
#[cfg(feature = "pack-projects")]
#[doc(hidden)]
pub use khive_pack_projects::ProjectsPack as _ProjectsPack;
#[cfg(feature = "pack-schedule")]
#[doc(hidden)]
pub use khive_pack_schedule::SchedulePack as _SchedulePack;
#[cfg(feature = "pack-session")]
#[doc(hidden)]
pub use khive_pack_session::SessionPack as _SessionPack;
#[cfg(feature = "pack-telemetry")]
#[doc(hidden)]
pub use khive_pack_telemetry::TelemetryPack as _TelemetryPack;
#[cfg(feature = "pack-tool")]
#[doc(hidden)]
pub use khive_pack_tool::ToolPack as _ToolPack;
#[cfg(feature = "pack-web")]
#[doc(hidden)]
pub use khive_pack_web::WebPack as _WebPack;
#[cfg(feature = "pack-workspace")]
#[doc(hidden)]
pub use khive_pack_workspace::WorkspacePack as _WorkspacePack;
