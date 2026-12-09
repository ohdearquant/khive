//! kkernel — khive admin/management library.

mod sql;

#[cfg(all(test, feature = "pack-memory"))]
mod daemon_recall_stack_tests;
#[cfg(all(test, feature = "pack-memory"))]
#[path = "../../khive-runtime/tests/support/receipt_credentials.rs"]
mod receipt_credentials;
#[cfg(test)]
mod test_process;

mod atomic_apply;
pub mod blob;
pub mod cli;
pub mod code_audit;
pub mod code_ingest;
pub mod compose;
pub mod coordinator;
pub mod db_move_namespace;
pub mod dbpath;
pub mod engine;
pub mod entity_type_backfill;
pub mod events_prune;
pub mod exec;
#[cfg(feature = "pack-git")]
pub mod git_annotation_repair;
#[cfg(feature = "pack-git")]
pub mod git_dedup;
#[cfg(feature = "pack-git")]
pub mod git_ingest;
pub mod import_notes;
pub mod kg;
pub mod memory_edge_namespace_move;
pub mod mount;
pub mod pack_introspect;
pub mod reindex;
#[cfg(feature = "repo-showcase")]
pub mod repo;
mod supervisor;
pub mod sync;
pub mod vector;

// `pending_events` (the scheduled-event drain) now lives in `khive-mcp`
// (`khive_mcp::pending_events`), not here — the daemon-resident tick (ADR-106)
// needs to call it from `khive-mcp::serve`, which cannot depend back on
// `kkernel`. `kkernel exec --pending-events` (`exec.rs`) calls the moved
// module directly.

// Force the pack crates into the binary so their `inventory::submit!` blocks
// run at startup. Cargo deps alone are not enough — the linker drops
// crates whose symbols aren't referenced, and `inventory` registration is one
// such dropped symbol. The simplest way to keep them is to reference a marker
// type that the binary sees. We don't expose these in the public API; the
// `#[allow(unused_imports)]` makes the intent explicit.
//
// To add a new first-party pack: (1) add its crate as a `[dependency]` in
// `kkernel/Cargo.toml`, (2) add a `use` line below referencing any public type
// — this is the force-link anchor that prevents linker dead-stripping. A pack
// that is an optional feature (agent, telemetry, web, formal, moodboard) takes a
// `#[cfg(feature = ...)]` on its line, matching its `optional = true` dependency.
#[doc(hidden)]
#[allow(unused_imports)]
mod _pack_links {
    #[cfg(feature = "pack-agent")]
    use khive_pack_agent::AgentPack as _;
    #[cfg(feature = "pack-blob")]
    use khive_pack_blob::BlobPack as _;
    #[cfg(feature = "pack-brain")]
    use khive_pack_brain::BrainPack as _;
    #[cfg(feature = "pack-charter")]
    use khive_pack_charter::CharterPack as _;
    #[cfg(feature = "pack-code")]
    use khive_pack_code::CodePack as _;
    #[cfg(feature = "pack-comm")]
    use khive_pack_comm::CommPack as _;
    #[cfg(feature = "pack-exec")]
    use khive_pack_exec::ExecPack as _;
    #[cfg(feature = "pack-formal")]
    use khive_pack_formal::FormalPack as _;
    #[cfg(feature = "pack-forms")]
    use khive_pack_forms::FormsPack as _;
    #[cfg(feature = "pack-git")]
    use khive_pack_git::GitPack as _;
    #[cfg(feature = "pack-gtd")]
    use khive_pack_gtd::GtdPack as _;
    use khive_pack_kg::KgPack as _;
    #[cfg(feature = "pack-knowledge")]
    use khive_pack_knowledge::KnowledgePack as _;
    #[cfg(feature = "pack-memory")]
    use khive_pack_memory::MemoryPack as _;
    #[cfg(feature = "pack-moodboard")]
    use khive_pack_moodboard::MoodboardPack as _;
    #[cfg(feature = "pack-operation")]
    use khive_pack_operation::OperationPack as _;
    #[cfg(feature = "pack-projects")]
    use khive_pack_projects::ProjectsPack as _;
    #[cfg(feature = "pack-schedule")]
    use khive_pack_schedule::SchedulePack as _;
    #[cfg(feature = "pack-session")]
    use khive_pack_session::SessionPack as _;
    #[cfg(feature = "pack-telemetry")]
    use khive_pack_telemetry::TelemetryPack as _;
    #[cfg(feature = "pack-tool")]
    use khive_pack_tool::ToolPack as _;
    #[cfg(feature = "pack-web")]
    use khive_pack_web::WebPack as _;
    #[cfg(feature = "pack-workspace")]
    use khive_pack_workspace::WorkspacePack as _;
}
